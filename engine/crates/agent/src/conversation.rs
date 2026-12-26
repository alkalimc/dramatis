//! Scope a response to what is already shared when the user describes
//! themselves, wants quiet company or asks what the participants agreed.
//! Re-evaluate only the current message, including on regeneration.
use crate::{
    Agent, Result, assemble,
    flows::original_user,
    focus::{self, matches},
    session::Turn,
    text::Wording,
};
use world::{Actor, MessageId, SegmentId, fact, message};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reply {
    Recall,
    Listen,
    Preference,
    Agreement,
}

fn classify(w: &Wording, current: &message::Message) -> Option<Reply> {
    if !original_user(current) {
        return None;
    }
    let text = current.text.to_ascii_lowercase().replace('’', "'");
    let has = |key| matches(w, key, &text);
    // Check an explicit action first. "Who" and "when" can also refer to
    // a private agreement, so general question words have lower priority.
    if has("harness.verify") || focus::past(w, &text) {
        return None;
    }
    if has("harness.recollect") {
        return Some(Reply::Recall);
    }
    if has("harness.lookup") {
        return None;
    }
    if has("harness.listen") {
        return Some(Reply::Listen);
    }
    if has("harness.preference") && !text.contains(['?', '？']) {
        return Some(Reply::Preference);
    }
    (has("harness.agreement") || (has("harness.future") && has("harness.together")))
        .then_some(Reply::Agreement)
}

#[derive(Clone, Copy)]
enum ProposedOwner {
    Person,
    User,
}

fn proposed_owner(w: &Wording, current: &message::Message) -> Option<ProposedOwner> {
    let text = current.text.to_ascii_lowercase().replace('’', "'");
    match (
        matches(w, "harness.delegate", &text),
        matches(w, "harness.volunteer", &text),
    ) {
        (true, false) => Some(ProposedOwner::Person),
        (false, true) => Some(ProposedOwner::User),
        _ => None,
    }
}

impl Agent {
    /// Reply guidance is transient. Give the wrap-up the roles behind an
    /// explicit proposal, never a decision about whether it was accepted.
    /// Limit evidence to the latest user turn actually in this direct log.
    pub(crate) fn recent_proposal(
        &self,
        seg: SegmentId,
        ch: world::ChannelId,
        user: &str,
    ) -> Result<Option<String>> {
        let Some(partner) = world::channel::get(&self.db(), ch)?.person().cloned() else {
            return Ok(None);
        };
        let Some(m) = message::history(&self.db(), ch, None, 8)?
            .into_iter()
            .rev()
            .find(|m| m.author == Actor::User)
        else {
            return Ok(None);
        };
        let w = &self.corpus.wording;
        if classify(w, &m) != Some(Reply::Agreement) {
            return Ok(None);
        }
        let Some(owner) = proposed_owner(w, &m) else {
            return Ok(None);
        };
        let tag = assemble::message_tag(m.id);
        if !self.log(seg)?.contains_user_message(&m) {
            return Ok(None);
        }
        let name = self.display(partner.as_str())?;
        let assignee = match owner {
            ProposedOwner::Person => serde_json::json!({"person": name}),
            ProposedOwner::User => serde_json::json!({"user": user}),
        };
        Ok(Some(
            serde_json::json!({
                "message": tag,
                "proposed_by": {"user": user},
                "proposed_owner": assignee,
            })
            .to_string(),
        ))
    }

    /// Bring back the instruction, never the last model's tool work, when
    /// generating a replacement for a reply. The log already has the notes.
    pub(crate) fn guide_reply(
        &self,
        seg: SegmentId,
        turn: &mut Turn,
        current: &message::Message,
    ) -> Result<bool> {
        if current.channel != turn.channel {
            return Ok(false);
        }
        let w = &self.corpus.wording;
        let Some(reply) = classify(w, current) else {
            return Ok(false);
        };
        let key = match reply {
            Reply::Recall => "harness.recall_line",
            Reply::Listen => "harness.listen_line",
            Reply::Preference => "harness.preference_line",
            Reply::Agreement
                if world::channel::get(&self.db(), turn.channel)?
                    .person()
                    .is_some() =>
            {
                match proposed_owner(w, current) {
                    Some(ProposedOwner::Person) => "harness.delegate_line",
                    Some(ProposedOwner::User) => "harness.volunteer_line",
                    None => "harness.agreement_line",
                }
            }
            Reply::Agreement => "harness.agreement_line",
        };
        let Some(person) = turn.speaker.person() else {
            return Ok(false);
        };
        let name = self.display(person.as_str())?;
        turn.guidance = Some(w.fill(key, &self.segment_names(seg)?, &[("name", &name)]));
        Ok(reply == Reply::Recall)
    }

    pub(crate) fn conversation_material(
        &self,
        seg: SegmentId,
        turn: &mut Turn,
        id: MessageId,
    ) -> Result<Option<Vec<String>>> {
        let current = message::get(&self.db(), id)?;
        if self.guide_reply(seg, turn, &current)? {
            return self.recall_notes(seg, turn, &current.text).map(Some);
        }
        Ok(turn.guidance.is_some().then(Vec::new))
    }

    /// Bring back an older shared detail when the player gives a useful cue.
    /// Never cross a conversation boundary or reuse a withdrawn memory.
    fn recall_notes(&self, seg: SegmentId, turn: &Turn, query: &str) -> Result<Vec<String>> {
        let Actor::Person(person) = &turn.speaker else {
            return Ok(Vec::new());
        };
        let names = self.segment_names(seg)?;
        let conn = self.db();
        let partner = world::channel::get(&conn, turn.channel)?.person().cloned();
        let notes = fact::visible_to(&conn, Some(person), turn.channel)?;
        drop(conn);
        let mut hits = Vec::new();
        for f in notes {
            if !matches!(f.kind, world::FactKind::Fact | world::FactKind::Event)
                || !fact::belongs_here(&f, turn.channel, partner.as_ref())
            {
                continue;
            }
            let score = fact::overlap_percent(&f.text, query);
            if score >= 10 {
                hits.push((score, f));
            }
        }
        if hits.is_empty() {
            return Ok(Vec::new());
        }
        hits.sort_unstable_by_key(|(score, f)| std::cmp::Reverse((*score, f.id)));
        let seen = self.seen(seg)?;
        Ok(hits
            .into_iter()
            .take(2)
            .filter(|(_, f)| !seen.contains(&assemble::memory_id(f)))
            .map(|(_, f)| {
                assemble::memory_line(
                    &self.ctx(&names),
                    &f,
                    Some(&self.day_label(f.created_at)),
                    None,
                )
            })
            .collect())
    }
}
