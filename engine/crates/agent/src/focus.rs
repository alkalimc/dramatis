//! Decide when to attach material automatically. A search the speaker requests
//! explicitly still gets the index's full result window.
use std::collections::HashSet;

use crate::assemble::{self, Ctx, Material};
use crate::text::Wording;
use index::{Item, Level, SearchResponse};

const PRIMARY: usize = 3;
const NEIGHBOURS: usize = 2;
pub(crate) const BYTES: usize = 4_000;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
    Conversation,
    Followup,
    Topic,
}

fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| !c.is_alphanumeric())
}

/// Remove a vocative only when separated from the question. Keep the user's own
/// wording intact in the conversation and when their words are an actual query.
pub(crate) fn addressed<'a>(s: &'a str, name: &str) -> &'a str {
    let s = trim(s);
    if let Some((first, rest)) = s.split_at_checked(name.len())
        && first.eq_ignore_ascii_case(name)
        && !rest.starts_with(char::is_alphanumeric)
    {
        return trim(rest);
    }
    if let Some((rest, last)) = s.split_at_checked(s.len().saturating_sub(name.len()))
        && last.eq_ignore_ascii_case(name)
        && !rest.ends_with(char::is_alphanumeric)
    {
        return trim(rest);
    }
    s
}

fn cues<'a>(w: &'a Wording, key: &'static str) -> impl Iterator<Item = &'a str> {
    w.get(key)
        .split('|')
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub(crate) fn contains(text: &str, phrase: &str) -> bool {
    text.match_indices(phrase).any(|(i, _)| {
        !phrase.is_ascii()
            || (!text[..i].ends_with(|c: char| c.is_ascii_alphanumeric())
                && !text[i + phrase.len()..].starts_with(|c: char| c.is_ascii_alphanumeric()))
    })
}

pub(crate) fn matches(w: &Wording, key: &'static str, text: &str) -> bool {
    cues(w, key).any(|cue| contains(text, cue))
}

/// Existing packs use space-separated past cues. A multi-word English phrase
/// should not turn every occurrence of "about" or "your" into a personal question.
pub(crate) fn past(w: &Wording, text: &str) -> bool {
    let raw = w.get("harness.past_cues").trim();
    if raw.is_empty() {
        return false;
    }
    let text = text.to_lowercase();
    if raw.is_ascii() || raw.contains('|') {
        cues(w, "harness.past_cues").any(|cue| contains(&text, cue))
    } else {
        raw.split_whitespace().any(|cue| text.contains(cue))
    }
}

/// The speaker becomes the new subject, while the earlier topic supplies
/// the attributes. Other follow-ups keep the original subject.
pub(crate) fn about_speaker(w: &Wording, text: &str) -> bool {
    let text = trim(text).to_lowercase();
    cues(w, "harness.personal_followup").any(|cue| cue == text)
}

pub(crate) fn intent(w: &Wording, text: &str) -> Intent {
    let text = trim(text).to_lowercase().replace('\u{2019}', "'");
    let exact = |key| cues(w, key).any(|cue| text == cue);
    let mentions = |key| cues(w, key).any(|cue| contains(&text, cue));
    let smalltalk = |part: &str| cues(w, "harness.smalltalk").any(|cue| cue == trim(part));
    let greeting = text
        .split([',', '!', '?', '，', '！', '？', '。'])
        .filter(|part| !trim(part).is_empty())
        .all(smalltalk);
    if text.is_empty() || greeting || exact("harness.switch") {
        Intent::Conversation
    } else if exact("harness.followup") || exact("harness.personal_followup") {
        Intent::Followup
    } else if past(w, &text) || mentions("harness.lookup") {
        Intent::Topic
    } else if mentions("harness.company") || mentions("harness.preference") {
        Intent::Conversation
    } else {
        Intent::Topic
    }
}

/// When the user explicitly changes the subject, keep earlier words in the
/// conversation but leave them out of the search. For a lookup after a personal
/// aside, use the clause containing the request.
pub(crate) fn topic<'a>(w: &Wording, text: &'a str) -> &'a str {
    let lower = text.to_ascii_lowercase();
    let boundary = cues(w, "harness.switch")
        .filter_map(|cue| lower.rfind(cue).map(|i| i + cue.len()))
        .max();
    if let Some(end) = boundary {
        let tail = trim(&text[end..]);
        if !tail.is_empty() {
            return tail;
        }
    }
    if let Some(start) = cues(w, "harness.lookup")
        .filter_map(|cue| lower.rfind(cue))
        .max()
        && let Some(i) = text[..start].rfind(['.', '!', '?', '。', '！', '？'])
    {
        return trim(&text[i..]);
    }
    text
}

/// Respect the index order. Keep the top few answers, then adjacent context
/// where the ranker requested it. A shared neighbour may belong to two hits.
pub(crate) fn material(
    ctx: &Ctx<'_>,
    mut resp: SearchResponse,
    seen: &HashSet<String>,
    low_hits: usize,
    note_low: bool,
    speaker: Option<&str>,
    budget: assemble::PassageBudget<'_>,
) -> Material {
    let low = resp.confidence.level == Level::Low;
    let limit = if low { low_hits.min(2) } else { PRIMARY };
    resp.excluded.truncate(limit);
    let mut texts = HashSet::new();
    resp.hits.retain(|hit| match &hit.item {
        Item::Unit(u) => texts.insert((u.persons.clone(), u.text.trim().to_owned())),
        Item::Memory { .. } => true,
    });
    resp.hits.truncate(limit);
    let mut left = if low { 0 } else { NEIGHBOURS };
    for hit in &mut resp.hits {
        hit.neighbours.retain(|n| {
            if left == 0 || !texts.insert((n.persons.clone(), n.text.trim().to_owned())) {
                return false;
            }
            left -= 1;
            true
        });
    }

    // Drop context before shortening a ranked passage. Keep whole memory
    // records and reserve space for repeat ids, labels, notes and separators.
    loop {
        let render = |resp: &SearchResponse, budget| {
            assemble::material(
                ctx,
                resp,
                &mut seen.clone(),
                limit,
                note_low,
                speaker,
                budget,
            )
        };
        let full = render(&resp, None);
        if full.text.len() <= budget.bytes {
            return full;
        }
        if resp
            .hits
            .iter_mut()
            .rev()
            .any(|h| h.neighbours.pop().is_some())
        {
            continue;
        }
        let short = render(&resp, Some(budget));
        if short.text.len() <= budget.bytes {
            return short;
        }
        if resp.hits.len() > 1 || resp.excluded.is_empty() {
            if resp.hits.pop().is_none() {
                return Material {
                    level: full.level,
                    ..Material::default()
                };
            }
        } else {
            resp.excluded.pop();
        }
    }
}

/// Keep the nearest deadline, a shared experience and a personal fact even
/// after a burst of new notes. Fill remaining slots by recency, preserving
/// the order in which memories were made. Visibility is checked upstream.
pub(crate) fn opening_memories(
    memories: &mut Vec<world::fact::Fact>,
    channel: world::ChannelId,
    partner: Option<&world::PersonId>,
    keep: usize,
) {
    use world::{FactKind, Outcome, fact};
    let local = |f: &fact::Fact| fact::belongs_here(f, channel, partner);
    memories.retain(|f| !fact::is_open(f) || local(f));
    if memories.len() <= keep {
        return;
    }
    let mut chosen = HashSet::new();
    let mut promises: Vec<_> = memories.iter().filter(|f| fact::is_open(f)).collect();
    promises.sort_unstable_by_key(|f| (f.due, f.id));
    let shared = memories
        .iter()
        .rev()
        .find(|f| local(f) && (f.kind == FactKind::Event || f.outcome == Some(Outcome::Done)));
    let preference = memories
        .iter()
        .rev()
        .find(|f| f.kind == FactKind::Fact && local(f));
    for item in promises
        .iter()
        .take(1)
        .copied()
        .chain(shared)
        .chain(preference)
        .chain(promises.iter().skip(1).take(1).copied())
        .chain(memories.iter().rev())
    {
        if chosen.len() == keep {
            break;
        }
        chosen.insert(item.id);
    }
    memories.retain(|f| chosen.contains(&f.id));
}
