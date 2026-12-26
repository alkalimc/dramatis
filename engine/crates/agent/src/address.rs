//! Who a group message speaks to, asked of the model once per message when the cheap
//! rules cannot tell: one small request outside the group's log (so its cached prefix is
//! untouched), sent whole with a response schema. An unusable answer means "no answer"
//! and the caller falls back to the plain rule.

use llm::{Message, Request, SystemBlock};
use serde_json::{Value, json};
use world::{Actor, ChannelId, MessageId, PersonId, message};

use crate::agent::Agent;
use crate::error::Result;
use crate::flows::Posted;
use crate::session::LogKind;
use crate::wrapup_json;

/// What the model said about the audience.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Audience {
    Everyone,
    Some(Vec<PersonId>),
}

/// Marker the model uses for the whole group.
const ALL: &str = "all";

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "addressed": {
                "type": "array",
                "items": {"type": "string"},
                "description": "ids of the members the message speaks to, or [\"all\"] for everyone"
            }
        },
        "required": ["addressed"],
        "additionalProperties": false
    })
}

/// The audience in a reply (a JSON object, possibly fenced): `all`, or the listed ids
/// that are members. Unknown ids are dropped; nothing usable is `None`.
pub(crate) fn parse(reply: &str, members: &[PersonId]) -> Option<Audience> {
    let doc = wrapup_json::unfence(reply.trim());
    let list = serde_json::from_str::<Value>(doc).ok()?;
    let list = list.get("addressed")?.as_array()?;
    let mut ids = Vec::new();
    for v in list.iter().filter_map(Value::as_str) {
        if v.eq_ignore_ascii_case(ALL) {
            return Some(Audience::Everyone);
        }
        if let Some(m) = members.iter().find(|m| m.as_str() == v)
            && !ids.contains(m)
        {
            ids.push(m.clone());
        }
    }
    (!ids.is_empty()).then_some(Audience::Some(ids))
}

/// The member a name in a hand-off line stands for: a display name or id (case aside),
/// else an alias that names exactly one member.
pub(crate) fn member_named(
    name: &str,
    members: &[(PersonId, String)],
    by_alias: impl Fn(&str) -> Result<Vec<String>>,
) -> Result<Option<PersonId>> {
    if let Some((p, _)) = members
        .iter()
        .find(|(p, d)| d.eq_ignore_ascii_case(name) || p.as_str().eq_ignore_ascii_case(name))
    {
        return Ok(Some(p.clone()));
    }
    let aliased = by_alias(name)?;
    let hit: Vec<&PersonId> = members
        .iter()
        .map(|(p, _)| p)
        .filter(|p| aliased.iter().any(|a| a == p.as_str()))
        .collect();
    Ok(match hit[..] {
        [one] => Some(one.clone()),
        _ => None,
    })
}

/// Case and width are insignificant when addressing someone. Keep all offsets
/// relative to this normalized string so a Unicode case mapping is harmless.
fn folded(s: &str) -> String {
    s.chars()
        .map(|c| {
            if ('！'..='～').contains(&c) {
                char::from_u32(c as u32 - 0xfee0).unwrap_or(c)
            } else {
                c
            }
        })
        .flat_map(char::to_lowercase)
        .collect()
}

fn word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// The first match at a position owns its whole span, longest name first.
/// Explicit mentions override all ordinary mentions, including the host.
fn mentions(text: &str, names: &[(Actor, String)]) -> (Vec<Actor>, bool) {
    let text = folded(text);
    let mut matches = Vec::new();
    for (actor, name) in names {
        let name = folded(name.trim());
        let Some(first) = name.chars().next() else {
            continue;
        };
        let last = name.chars().next_back().unwrap_or(first);
        for (start, _) in text.match_indices(&name) {
            let end = start + name.len();
            let before = &text[..start];
            let left = before.chars().next_back();
            let right = text[end..].chars().next();
            // Do not match "bo" inside "about", or @bo inside @bobby.
            if (word(first) && left.is_some_and(word)) || (word(last) && right.is_some_and(word)) {
                continue;
            }
            let marker = before.trim_end().strip_suffix('@');
            if let Some(prefix) = marker
                && prefix.chars().next_back().is_some_and(word)
                && !prefix
                    .rsplit_once('@')
                    .is_some_and(|(_, previous)| !previous.contains(char::is_whitespace))
            {
                continue; // An email address.
            }
            if marker.is_none()
                && name.chars().count() == 1
                && (left.is_some_and(char::is_alphanumeric)
                    || right.is_some_and(char::is_alphanumeric))
            {
                continue;
            }
            matches.push((start, end, actor, marker.is_some()));
        }
    }
    let explicit = matches.iter().any(|m| m.3);
    matches.retain(|m| m.3 == explicit);
    matches.sort_by_key(|&(start, end, _, _)| (start, std::cmp::Reverse(end)));
    let mut names = Vec::new();
    let mut covered = 0;
    for (start, end, actor, _) in matches {
        if start < covered {
            continue;
        }
        covered = end;
        if !names.contains(actor) {
            names.push(actor.clone());
        }
    }
    (names, explicit)
}

impl Agent {
    /// A valid @ list wins over the quoted author, then ordinary mentions.
    /// The bool indicates a fixed order that bypasses the model classifier.
    pub(crate) fn group_addressees(
        &self,
        posted: &Posted,
        members: &[PersonId],
        has_host: bool,
    ) -> Result<(Vec<Actor>, bool)> {
        let mut names = Vec::new();
        for p in members {
            names.push((Actor::Person(p.clone()), self.display(p.as_str())?));
            names.push((Actor::Person(p.clone()), p.0.clone()));
        }
        if has_host {
            names.push((Actor::Host, self.corpus.host_name.clone()));
            names.extend(
                self.corpus
                    .wording
                    .get("host.alias")
                    .split('|')
                    .map(|s| (Actor::Host, s.to_owned())),
            );
        }
        let (targets, explicit) = mentions(&posted.text, &names);
        if !explicit
            && let Some(id) = posted.reply_to
            && let Ok(quoted) = message::get(&self.db(), id)
            && quoted.channel == posted.channel
            && names.iter().any(|(a, _)| a == &quoted.author)
        {
            return Ok((vec![quoted.author], true));
        }
        Ok((targets, explicit))
    }

    pub(crate) fn is_named(&self, text: &str, person: &PersonId) -> Result<bool> {
        let actor = Actor::Person(person.clone());
        let names = [
            (actor.clone(), self.display(person.as_str())?),
            (actor, person.0.clone()),
        ];
        Ok(!mentions(text, &names).0.is_empty())
    }

    /// Who a reply's hand-off line gives the turn to, in the order named: members of the
    /// group who may speak (a persona, not disabled), each once. The user, the host,
    /// strangers and anyone in `skip` are left out.
    pub(crate) fn hand_off_targets(
        &self,
        channel: ChannelId,
        names: &[String],
        skip: &[PersonId],
    ) -> Result<Vec<PersonId>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let present = {
            let conn = self.db();
            let ch = world::channel::get(&conn, channel)?;
            world::bond::filter_disabled(&conn, ch.persons())?
        };
        let mut members = Vec::new();
        for p in self.corpus.personas.filter(present) {
            let display = self.display(p.as_str())?;
            members.push((p, display));
        }
        let ix = self.ix();
        let by_alias = |n: &str| Ok(ix.folio().persons_for_alias(n)?);
        let mut out: Vec<PersonId> = Vec::new();
        for n in names {
            if let Some(p) = member_named(n, &members, by_alias)?
                && !skip.contains(&p)
                && !out.contains(&p)
            {
                out.push(p);
            }
        }
        Ok(out)
    }

    /// Ask who `text` speaks to among `members`, given the lines before it. `None` when
    /// the call fails or the answer names nobody; the user's turn never depends on it.
    pub(crate) async fn audience(
        &self,
        channel: ChannelId,
        before: MessageId,
        text: &str,
        members: &[PersonId],
    ) -> Result<Option<Audience>> {
        let names = self.names_now(&self.db())?;
        let who = |a: &Actor| -> Result<String> {
            Ok(match a {
                Actor::Person(p) => self.display(p.as_str())?,
                Actor::User => names.user().to_owned(),
                Actor::Host => self.corpus.host_name.clone(),
            })
        };
        let mut roster = Vec::new();
        for m in members {
            roster.push(format!("{}: {}", m, self.display(m.as_str())?));
        }
        let lines = self.config.agent.group.classify_lines;
        let recent = message::history(&self.db(), channel, Some(before), lines)?;
        let mut shown = Vec::new();
        for m in recent {
            if !projection::meta::MessageMeta::of(m.attachment.as_ref()).service {
                shown.push(format!(
                    "{}: {}",
                    who(&m.author)?,
                    self.history_text(&names, &m)?
                ));
            }
        }
        let schema = schema();
        let shape = wrapup_json::example(&schema);
        let instruction = self.corpus.wording.fill(
            "harness.address",
            &names,
            &[
                ("members", &roster.join("\n")),
                ("recent", &shown.join("\n")),
                ("message", text),
                ("shape", &shape),
            ],
        );
        let (role, ep) = self.role_for(LogKind::Person)?;
        let req = Request {
            system: vec![SystemBlock {
                text: instruction,
                cache_mark: false,
            }],
            messages: vec![Message::user(text)],
            output_schema: (!role.model.emulated_tools()).then_some(schema),
            ..Request::default()
        };
        // Whole reply or nothing: a failure here only costs the refinement.
        let Ok(reply) = self.llm.complete(&ep, &req).await else {
            return Ok(None);
        };
        let model = self.shape_for(&role, LogKind::Person, &names).model;
        crate::meter::record(
            &self.db(),
            self.now().ms,
            world::Shape::Group,
            Some(channel),
            &model,
            reply.usage,
            role.prices(),
            role.cache_write_ratio(),
            role.per_request(),
            &self.config.world.cost,
            &self.config.agent.cost,
        )?;
        self.emit_quota()?;
        Ok(parse(&reply.text(), members))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(v: &[&str]) -> Vec<PersonId> {
        v.iter().map(|s| PersonId::from(*s)).collect()
    }

    #[test]
    fn hand_off_names_resolve_to_members_only() {
        let m = vec![
            (PersonId::from("p1"), "Ann".to_owned()),
            (PersonId::from("p2"), "Bo".to_owned()),
        ];
        let alias = |n: &str| match n {
            "Annie" => Ok(vec!["p1".to_owned()]),
            "Both" => Ok(vec!["p1".to_owned(), "p2".to_owned()]),
            _ => Ok(Vec::new()),
        };
        assert_eq!(
            member_named("ann", &m, alias).unwrap(),
            Some(PersonId::from("p1"))
        );
        assert_eq!(
            member_named("P2", &m, alias).unwrap(),
            Some(PersonId::from("p2"))
        );
        assert_eq!(
            member_named("Annie", &m, alias).unwrap(),
            Some(PersonId::from("p1"))
        );
        assert_eq!(member_named("Both", &m, alias).unwrap(), None);
        assert_eq!(member_named("Cy", &m, alias).unwrap(), None);
    }

    #[test]
    fn mentions_respect_boundaries_width_overlap_and_order() {
        let short = Actor::Person("s".into());
        let long = Actor::Person("l".into());
        let bo = Actor::Person("bo".into());
        let names = [
            (short.clone(), "星".to_owned()),
            (long.clone(), "星海".to_owned()),
            (bo.clone(), "Bo".to_owned()),
        ];
        assert_eq!(
            mentions("说说星光 about boomerang mail@bo.net", &names),
            (vec![], false)
        );
        assert_eq!(mentions("我问星海", &names), (vec![long.clone()], false));
        assert_eq!(
            mentions("bo, ＠星海 @星 @星海", &names),
            (vec![long, short.clone()], true)
        );
        assert_eq!(mentions("@ＢＯ@星", &names), (vec![bo, short], true));
    }

    #[test]
    fn replies_are_read_strictly() {
        let m = ids(&["a", "b", "c"]);
        let all = Some(Audience::Everyone);
        assert_eq!(parse(r#"{"addressed": ["all"]}"#, &m), all);
        assert_eq!(parse("```json\n{\"addressed\": [\"ALL\"]}\n```", &m), all);
        assert_eq!(
            parse(r#"{"addressed": ["b", "x", "b"]}"#, &m),
            Some(Audience::Some(ids(&["b"])))
        );
        assert_eq!(parse(r#"{"addressed": ["c", "all"]}"#, &m), all);
        assert_eq!(parse(r#"{"addressed": []}"#, &m), None);
        assert_eq!(parse(r#"{"addressed": ["x"]}"#, &m), None);
        assert_eq!(parse(r#"{"who": ["a"]}"#, &m), None);
        assert_eq!(parse("everyone", &m), None);
    }
}
