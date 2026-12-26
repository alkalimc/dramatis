//! Optional, inert story records. They never impersonate an author, create
//! memberships or change the history consumed by search, seeds and forwarding.
use crate::{ChannelId, Connection, Error, MessageId, Result, message, meta, settings};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Visibility {
    UserOnly,
    Channel,
    Selected,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Scene {
    pub version: u16,
    pub plugin: String,
    pub actor: String,
    pub name: String,
    pub text: String,
    pub visibility: Visibility,
    pub selected: Vec<String>,
    pub channel: i64,
    pub anchor: i64,
    pub fingerprint: String,
}

impl Scene {
    pub fn visible_to(&self, person: &str) -> bool {
        match self.visibility {
            Visibility::UserOnly => false,
            Visibility::Channel => true,
            Visibility::Selected => self.selected.iter().any(|id| id == person),
        }
    }
    fn key(&self) -> String {
        format!("scene.{}.{:020}.{}", self.channel, self.anchor, self.plugin)
    }
    fn valid(&self) -> bool {
        self.version == 1
            && self.channel > 0
            && self.anchor > 0
            && crate::plugin_state::reserved(&format!("plugin_state.{}", self.plugin))
            && !self.name.trim().is_empty()
            && self.name.chars().count() <= 48
            && !self.name.chars().any(char::is_control)
            && self.actor.len() <= 128
            && !self.text.trim().is_empty()
            && self.text.len() <= 4096
            && self.selected.len() <= 32
            && self.selected.iter().all(|id| id.len() <= 128)
    }
}

pub fn fingerprint(m: &message::Message) -> String {
    fingerprint_parts(m.author.as_str(), m.at, &m.text)
}

pub(crate) fn fingerprint_parts(author: &str, at: i64, text: &str) -> String {
    meta::fingerprint([author, &at.to_string(), text])
}
fn matches(db: &Connection, s: &Scene) -> bool {
    s.valid()
        && message::get(db, MessageId(s.anchor))
            .is_ok_and(|m| m.channel.0 == s.channel && fingerprint(&m) == s.fingerprint)
}

pub fn exists(db: &Connection, s: &Scene) -> Result<bool> {
    Ok(db.query_row(
        "SELECT EXISTS(SELECT 1 FROM settings WHERE key=?1)",
        [s.key()],
        |r| r.get(0),
    )?)
}

pub fn insert(db: &Connection, s: &Scene) -> Result<()> {
    crate::atomic(db, |db| {
        let key = s.key();
        if !matches(db, s) || exists(db, s)? {
            return Err(Error::Invalid("invalid or duplicate scene".into()));
        }
        settings::set(db, &key, s)
    })
}

/// Unknown records stay in the file. Never interpret them with a fallback
/// visibility or let a malformed record block an ordinary conversation.
pub fn recent(db: &Connection, ch: ChannelId, limit: u32) -> Result<Vec<Scene>> {
    let mut q=db.prepare("SELECT key,value FROM settings WHERE key GLOB ?1 AND length(CAST(value AS BLOB))<=32768 ORDER BY key DESC LIMIT ?2")?;
    let rows = q.query_map((format!("scene.{}.*", ch.0), limit.min(128)), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let mut scenes = Vec::new();
    for (key, text) in rows.flatten() {
        if let Ok(s) = serde_json::from_str::<Scene>(&text)
            && s.key() == key
            && matches(db, &s)
        {
            scenes.push(s);
        }
    }
    scenes.reverse();
    Ok(scenes)
}

pub(crate) fn prune(db: &Connection, ch: ChannelId, from: MessageId) -> Result<()> {
    db.execute(
        "DELETE FROM settings WHERE key GLOB ?1 AND key>=?2",
        (
            format!("scene.{}.*", ch.0),
            format!("scene.{}.{:020}.", ch.0, from.0),
        ),
    )?;
    Ok(())
}

pub(crate) fn take(db: &Connection, m: &message::Message) -> Result<Vec<(String, String)>> {
    let pattern = format!("scene.{}.{:020}.*", m.channel.0, m.id.0);
    let mut q = db.prepare("SELECT key,value FROM settings WHERE key GLOB ?1")?;
    let rows = q
        .query_map([&pattern], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    db.execute("DELETE FROM settings WHERE key GLOB ?1", [pattern])?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Actor, channel, rewind, testing::*};

    #[test]
    fn inert_records_survive_failed_regeneration_but_not_rewind() {
        let db = world();
        let ch = channel::direct(&db, &p("a")).unwrap();
        let user = message::append(&db, ch, &Actor::User, "start", None, None, 12).unwrap();
        let reply =
            message::append(&db, ch, &Actor::Person(p("a")), "yes", None, None, 13).unwrap();
        let mut s = Scene {
            version: 1,
            plugin: "voice".into(),
            actor: "guest".into(),
            name: "Guest".into(),
            text: "Aside".into(),
            channel: ch.0,
            anchor: reply.0,
            selected: vec!["a".into()],
            visibility: Visibility::Selected,
            fingerprint: fingerprint(&message::get(&db, reply).unwrap()),
        };
        insert(&db, &s).unwrap();
        assert!(settings::is_known(&s.key()));
        assert!(insert(&db, &s).is_err());
        assert!(s.visible_to("a") && !s.visible_to("b"));
        assert_eq!(message::history(&db, ch, None, 10).unwrap().len(), 2);
        let withdrawn = message::WithdrawnReply::take(&db, reply).unwrap();
        assert!(recent(&db, ch, 10).unwrap().is_empty());
        withdrawn.restore(&db).unwrap();
        assert_eq!(recent(&db, ch, 10).unwrap().len(), 1);
        s.version = 2;
        settings::set(&db, &s.key(), &s).unwrap();
        assert!(recent(&db, ch, 10).unwrap().is_empty());
        assert!(settings::get::<Scene>(&db, &s.key()).unwrap().is_some());
        rewind::rewind(&db, ch, user).unwrap();
        assert!(settings::get::<Scene>(&db, &s.key()).unwrap().is_none());
    }
}
