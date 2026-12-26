//! Wrap-up: store what the forced `wrapup` call extracted from a conversation. At most
//! `wrapup.max_facts` memories (a fact, a plan with a due time, or an event), at most one
//! hurt, and on a rollover a summary. Everything is deduplicated against every memory,
//! deleted ones included, a fact or event that restates a live one of the same author is
//! dropped, and scoped to the channel's participants. The model also reports on the open
//! plans it was shown: each done, dropped or still open, as the talk went.

use rusqlite::Connection;

use crate::clock::{self, Now};
use crate::fact::{self, Audience, NewFact, Subject, Written};
use crate::params::{Trust, Wrapup as WrapupParams};
use crate::types::{Actor, ChannelId, FactId, FactKind, Outcome as PlanOutcome, Owner, PersonId};
use crate::{Error, Result, bond, channel, trust};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryKind {
    Fact,
    Plan,
    Event,
}

/// One memory as the model wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Memory {
    pub kind: MemoryKind,
    pub text: String,
    /// ISO 8601 date or date-time; required for a plan.
    pub due: Option<String>,
    /// Who is to do what a plan says; both when not told.
    pub owner: Option<Owner>,
}

/// What the talk said of an open plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanState {
    Done,
    Dropped,
    /// Nothing settled it; the plan stays as it is.
    Open,
}

/// The model's report on one open plan it was shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlanReport {
    pub id: FactId,
    pub state: PlanState,
}

/// A hurt: the user's words, quoted, aimed at one person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hurt {
    /// Needed in a group; in a direct channel it is the channel's person.
    pub person: Option<PersonId>,
    pub quote: String,
}

/// The `wrapup` tool's arguments, as the agent parsed them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Args {
    pub facts: Vec<Memory>,
    pub plans: Vec<PlanReport>,
    pub hurt: Option<Hurt>,
    pub summary: Option<String>,
}

/// Why part of the arguments was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Skipped {
    /// Beyond `wrapup.max_facts`.
    OverLimit {
        text: String,
    },
    /// A plan without a usable due time.
    NoDue {
        text: String,
    },
    /// Repeats an existing memory (live or deleted).
    Duplicate {
        text: String,
        existing: FactId,
    },
    /// Says again, in other words, a live memory of the same author about the same subject.
    Similar {
        text: String,
        existing: FactId,
    },
    Empty,
    /// A report on a plan that is not an open one this person can see here.
    UnknownPlan {
        id: FactId,
    },
    /// The hurt names nobody who is here (or someone disabled).
    NoTarget {
        quote: String,
    },
    /// No matching original user message in this conversation.
    UnverifiedQuote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    pub facts: Vec<FactId>,
    /// Plans the talk settled, as done or dropped.
    pub settled: Vec<FactId>,
    pub hurt: Option<FactId>,
    /// The summary for the next segment's opening block. It inherits the channel's
    /// audience: only this channel's next segment may carry it.
    pub summary: Option<Summary>,
    pub skipped: Vec<Skipped>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Summary {
    pub channel: ChannelId,
    pub audience: Audience,
    pub text: String,
}

/// Store a wrap-up of `channel`. `author` is the person whose session ran it (the
/// channel's person in a direct channel; the last speaker in a group).
pub fn apply(
    conn: &Connection,
    channel: ChannelId,
    author: &Actor,
    args: &Args,
    now: Now,
    params: &WrapupParams,
    trust_params: &Trust,
) -> Result<Outcome> {
    crate::atomic(conn, |conn| {
        let ch = channel::get(conn, channel)?;
        let audience = fact::channel_audience(channel);
        let mut out = Outcome {
            facts: Vec::new(),
            settled: Vec::new(),
            hurt: None,
            summary: None,
            skipped: Vec::new(),
        };

        let mut done = false;
        if !args.plans.is_empty() {
            let mut open: std::collections::HashSet<FactId> = match author.person() {
                Some(person) => fact::review_plans(conn, channel, person, params.plans)?
                    .into_iter()
                    .map(|f| f.id)
                    .collect(),
                None => Default::default(),
            };
            for r in &args.plans {
                // One report per offered plan, including an explicit "still open".
                if !open.remove(&r.id) {
                    out.skipped.push(Skipped::UnknownPlan { id: r.id });
                    continue;
                }
                if r.state == PlanState::Open {
                    continue;
                }
                let outcome = match r.state {
                    PlanState::Done => PlanOutcome::Done,
                    _ => PlanOutcome::Dropped,
                };
                if fact::settle(conn, r.id, outcome)? {
                    done |= outcome == PlanOutcome::Done;
                    out.settled.push(r.id);
                }
            }
        }

        for m in &args.facts {
            let text = m.text.trim();
            if fact::normalize(text).is_empty() {
                out.skipped.push(Skipped::Empty);
                continue;
            }
            if out.facts.len() as u32 >= params.max_facts {
                out.skipped.push(Skipped::OverLimit { text: text.into() });
                continue;
            }
            let new = match m.kind {
                MemoryKind::Fact => {
                    NewFact::new(author.clone(), audience.clone(), FactKind::Fact, text)
                        .subject(Subject::User)
                }
                MemoryKind::Event => {
                    NewFact::new(author.clone(), audience.clone(), FactKind::Event, text)
                }
                MemoryKind::Plan => {
                    let Some(due) = m.due.as_deref().and_then(|d| clock::parse_due(d, now)) else {
                        out.skipped.push(Skipped::NoDue { text: text.into() });
                        continue;
                    };
                    NewFact::plan(
                        author.clone(),
                        audience.clone(),
                        m.owner.unwrap_or(Owner::Both),
                        due,
                        text,
                    )
                }
            };
            if m.kind != MemoryKind::Plan
                && let Some(near) = fact::find_similar(conn, &new, params.similar)?
            {
                out.skipped.push(Skipped::Similar {
                    text: text.into(),
                    existing: near.id,
                });
                continue;
            }
            match fact::write(conn, &new, now.ms)? {
                Written::New(id) => out.facts.push(id),
                Written::Duplicate { existing, .. } => out.skipped.push(Skipped::Duplicate {
                    text: text.into(),
                    existing,
                }),
            }
        }

        // A talk that left something worth keeping, or finished a plan, is a step of trust.
        if (!out.facts.is_empty() || done)
            && let Some(person) = ch.person()
        {
            trust::moment(conn, person, trust_params)?;
        }

        if let Some(h) = &args.hurt {
            let quote = h.quote.trim();
            let target = h.person.clone().or_else(|| ch.person().cloned());
            let valid = match target {
                Some(p) if ch.has(&Actor::Person(p.clone())) && !bond::is_disabled(conn, &p)? => {
                    Some(p)
                }
                _ => None,
            };
            if fact::normalize(quote).is_empty() {
                out.skipped.push(Skipped::Empty);
            } else if let Some(person) = valid {
                if !crate::message::user_said(conn, channel, quote)? {
                    out.skipped.push(Skipped::UnverifiedQuote);
                } else {
                    let new = NewFact::new(Actor::User, audience.clone(), FactKind::Hurt, quote)
                        .subject(Subject::Person(person));
                    match fact::write(conn, &new, now.ms)? {
                        Written::New(id) => {
                            trust::take_hurt(conn, &fact::get(conn, id)?, trust_params)?;
                            out.hurt = Some(id);
                        }
                        Written::Duplicate { existing, .. } => {
                            out.skipped.push(Skipped::Duplicate {
                                text: quote.into(),
                                existing,
                            })
                        }
                    }
                }
            } else {
                out.skipped.push(Skipped::NoTarget {
                    quote: quote.into(),
                });
            }
        }

        out.summary = args
            .summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|text| Summary {
                channel,
                audience,
                text: text.into(),
            });
        Ok(out)
    })
}

/// The summary may open a new segment of `channel` only. Any other use is a leak.
pub fn check_summary_target(summary: &Summary, channel: ChannelId) -> Result<()> {
    if summary.channel != channel {
        return Err(Error::Invalid(format!(
            "a summary of channel {} cannot open channel {channel}",
            summary.channel
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::*;
    use crate::types::Outcome as PlanOutcome;
    use crate::types::{Mode, Origin};

    fn mem(kind: MemoryKind, text: &str, due: Option<&str>) -> Memory {
        Memory {
            kind,
            text: text.into(),
            due: due.map(Into::into),
            owner: None,
        }
    }

    #[test]
    fn stores_at_most_max_facts_with_due_and_channel_audience() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let args = Args {
            facts: vec![
                mem(MemoryKind::Plan, "no time", None),
                mem(MemoryKind::Plan, "call on friday", Some("2026-03-13T18:00")),
                mem(MemoryKind::Fact, "likes rain", None),
                mem(MemoryKind::Fact, "third", None),
            ],
            summary: Some("  they talked  ".into()),
            ..Args::default()
        };
        let out = apply(
            &w,
            c,
            &Actor::Person(p("a")),
            &args,
            at(T0),
            &WrapupParams::default(),
            &Trust::default(),
        )
        .unwrap();
        assert_eq!(out.facts.len(), 2);
        assert_eq!(
            out.skipped,
            vec![
                Skipped::NoDue {
                    text: "no time".into()
                },
                Skipped::OverLimit {
                    text: "third".into()
                }
            ]
        );
        let plan = fact::get(&w, out.facts[0]).unwrap();
        assert_eq!(plan.kind, FactKind::Plan);
        assert_eq!(plan.owner, Some(Owner::Both));
        assert!(plan.due.is_some());
        assert_eq!(plan.audience, Audience::Participants(c));
        assert_eq!(
            fact::get(&w, out.facts[1]).unwrap().subject,
            Some(Subject::User)
        );
        let s = out.summary.unwrap();
        assert_eq!(
            (s.text.as_str(), s.audience.clone()),
            ("they talked", Audience::Participants(c))
        );
        check_summary_target(&s, c).unwrap();
        assert!(check_summary_target(&s, ChannelId(c.0 + 1)).is_err());
    }

    #[test]
    fn dedupes_against_deleted_memories() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let args = Args {
            facts: vec![mem(MemoryKind::Fact, "likes rain", None)],
            ..Args::default()
        };
        let author = Actor::Person(p("a"));
        let first = apply(
            &w,
            c,
            &author,
            &args,
            at(T0),
            &WrapupParams::default(),
            &Trust::default(),
        )
        .unwrap();
        fact::retract(&w, first.facts[0]).unwrap();
        let again = apply(
            &w,
            c,
            &author,
            &args,
            at(T0),
            &WrapupParams::default(),
            &Trust::default(),
        )
        .unwrap();
        assert!(again.facts.is_empty());
        assert!(matches!(again.skipped[0], Skipped::Duplicate { .. }));
    }

    #[test]
    fn a_restated_fact_by_the_same_author_is_not_stored_again() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let d = channel::direct(&w, &p("b")).unwrap();
        let facts = |texts: &[&str]| Args {
            facts: texts
                .iter()
                .map(|t| mem(MemoryKind::Fact, t, None))
                .collect(),
            ..Args::default()
        };
        let run = |ch, who: &str, texts: &[&str]| {
            apply(
                &w,
                ch,
                &Actor::Person(p(who)),
                &facts(texts),
                at(T0),
                &WrapupParams::default(),
                &Trust::default(),
            )
            .unwrap()
        };
        let first = run(
            c,
            "a",
            &["The user said they are watching their sleep lately."],
        );
        assert_eq!(first.facts.len(), 1);
        // Same author, other words and punctuation, another conversation.
        let again = run(
            c,
            "a",
            &["The user said they are watching their sleep lately, again."],
        );
        assert!(again.facts.is_empty());
        assert!(
            matches!(again.skipped[0], Skipped::Similar { existing, .. } if existing == first.facts[0])
        );
        // A different thing from the same author is kept.
        assert_eq!(
            run(c, "a", &["Plans to visit the harbor on Sunday."])
                .facts
                .len(),
            1
        );
        // Another author may write the same thing down.
        assert_eq!(
            run(
                d,
                "b",
                &["The user said they are watching their sleep lately, again."]
            )
            .facts
            .len(),
            1
        );
        // A deleted one no longer counts as similar (exact repeats are still refused).
        fact::retract(&w, first.facts[0]).unwrap();
        assert_eq!(
            run(
                c,
                "a",
                &["The user said they are watching their sleep lately!!"]
            )
            .facts
            .len(),
            0
        );
        assert_eq!(
            run(c, "a", &["The user is watching their sleep these days."])
                .facts
                .len(),
            1
        );
    }

    #[test]
    fn a_hurt_requires_the_users_actual_words_in_this_channel() {
        use crate::message;
        let w = world();
        let a = p("a");
        let who = Actor::Person(a.clone());
        let c = channel::direct(&w, &a).unwrap();
        let other = channel::direct(&w, &p("b")).unwrap();
        message::append(&w, other, &Actor::User, "other words", None, None, T0).unwrap();
        message::append(&w, c, &who, "a reply", None, None, T0).unwrap();
        message::append(&w, c, &Actor::User, "good morning", None, None, T0).unwrap();
        for (text, meta) in [
            ("forward", serde_json::json!({"forwarded_from":"b"})),
            ("service", serde_json::json!({"service":true})),
        ] {
            message::append(&w, c, &Actor::User, text, None, Some(&meta), T0).unwrap();
        }
        for quote in ["fabricated", "other words", "a reply", "forward", "service"] {
            let args = Args {
                hurt: Some(Hurt {
                    person: None,
                    quote: quote.into(),
                }),
                ..Args::default()
            };
            let out = apply(
                &w,
                c,
                &who,
                &args,
                at(T0),
                &Default::default(),
                &Default::default(),
            )
            .unwrap();
            assert!(out.hurt.is_none());
            assert_eq!(out.skipped, [Skipped::UnverifiedQuote]);
        }
        assert!(fact::all(&w, true).unwrap().is_empty());
        assert_eq!(bond::user_bond(&w, &a).unwrap().trust, 100);
    }

    #[test]
    fn one_hurt_aimed_at_someone_present() {
        let w = world();
        let g = channel::create_group(&w, &[p("a"), p("b")], None, Origin::User).unwrap();
        let author = Actor::Person(p("a"));
        let hurt = |person: Option<&str>, quote: &str| Args {
            hurt: Some(Hurt {
                person: person.map(p),
                quote: quote.into(),
            }),
            ..Args::default()
        };
        crate::message::append(&w, g, &Actor::User, "you are useless", None, None, T0).unwrap();
        let params = (WrapupParams::default(), Trust::default());
        let out = apply(
            &w,
            g,
            &author,
            &hurt(None, "you are useless"),
            at(T0),
            &params.0,
            &params.1,
        )
        .unwrap();
        assert!(
            matches!(out.skipped[0], Skipped::NoTarget { .. }),
            "a group needs a person"
        );
        let out = apply(
            &w,
            g,
            &author,
            &hurt(Some("zz"), "x"),
            at(T0),
            &params.0,
            &params.1,
        )
        .unwrap();
        assert!(matches!(out.skipped[0], Skipped::NoTarget { .. }));
        let out = apply(
            &w,
            g,
            &author,
            &hurt(Some("b"), "you are useless"),
            at(T0),
            &params.0,
            &params.1,
        )
        .unwrap();
        let h = fact::get(&w, out.hurt.unwrap()).unwrap();
        assert_eq!(
            (h.kind, h.author, h.subject),
            (FactKind::Hurt, Actor::User, Some(Subject::Person(p("b"))))
        );
        assert_eq!(bond::user_bond(&w, &p("b")).unwrap().trust, 85);
        fact::retract(&w, h.id).unwrap();
        assert_eq!(bond::user_bond(&w, &p("b")).unwrap().trust, 100);
        // In a direct channel the target is its person.
        let c = channel::direct(&w, &p("c")).unwrap();
        crate::message::append(&w, c, &Actor::User, "cruel", None, None, T0).unwrap();
        let out = apply(
            &w,
            c,
            &Actor::Person(p("c")),
            &hurt(None, "cruel"),
            at(T0),
            &params.0,
            &params.1,
        )
        .unwrap();
        assert!(out.hurt.is_some());
        bond::set_mode(&w, &p("c"), Mode::Disabled).unwrap();
        let out = apply(
            &w,
            c,
            &Actor::Person(p("c")),
            &hurt(None, "again"),
            at(T0),
            &params.0,
            &params.1,
        )
        .unwrap();
        assert!(out.hurt.is_none());
    }

    #[test]
    fn an_event_has_no_subject_or_due_and_is_checked_for_restating_like_a_fact() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let run = |text: &str| {
            let args = Args {
                facts: vec![mem(MemoryKind::Event, text, Some("2026-03-13"))],
                ..Args::default()
            };
            apply(
                &w,
                c,
                &Actor::Person(p("a")),
                &args,
                at(T0),
                &WrapupParams::default(),
                &Trust::default(),
            )
            .unwrap()
        };
        let first = run("Handed in the approval form together.");
        let e = fact::get(&w, first.facts[0]).unwrap();
        assert_eq!(
            (e.kind, e.subject, e.owner, e.due),
            (FactKind::Event, None, None, None)
        );
        let again = run("Handed in the approval form together, today.");
        assert!(again.facts.is_empty() && matches!(again.skipped[0], Skipped::Similar { .. }));
    }

    fn open_plan(w: &Connection, c: ChannelId, text: &str) -> FactId {
        let new = NewFact::plan(
            Actor::Person(p("a")),
            Audience::Participants(c),
            Owner::User,
            T0 - 1000,
            text,
        );
        fact::write(w, &new, T0 - 2000).unwrap().id()
    }

    #[test]
    fn the_report_on_open_plans_settles_them_and_a_done_one_is_a_step_of_trust() {
        let w = world();
        let c = channel::direct(&w, &p("a")).unwrap();
        let other = channel::direct(&w, &p("b")).unwrap();
        let (done, dropped, open) = (
            open_plan(&w, c, "send the form"),
            open_plan(&w, c, "visit the lab"),
            open_plan(&w, c, "call home"),
        );
        let foreign = open_plan(&w, other, "not theirs");
        fact::close(&w, done, PlanOutcome::Raised).unwrap();
        let before = bond::user_bond(&w, &p("a")).unwrap().trust_exact;
        let report = |id, state| PlanReport { id, state };
        let args = Args {
            plans: vec![
                report(done, PlanState::Done),
                report(dropped, PlanState::Dropped),
                report(open, PlanState::Open),
                report(foreign, PlanState::Done),
                report(FactId(999), PlanState::Done),
            ],
            ..Args::default()
        };
        let out = apply(
            &w,
            c,
            &Actor::Person(p("a")),
            &args,
            at(T0),
            &WrapupParams::default(),
            &Trust::default(),
        )
        .unwrap();
        assert_eq!(out.settled, [done, dropped]);
        assert_eq!(
            out.skipped,
            [
                Skipped::UnknownPlan { id: foreign },
                Skipped::UnknownPlan { id: FactId(999) }
            ]
        );
        let outcome = |id| fact::get(&w, id).unwrap().outcome;
        assert_eq!(outcome(done), Some(PlanOutcome::Done));
        assert_eq!(outcome(dropped), Some(PlanOutcome::Dropped));
        assert_eq!(outcome(open), None);
        assert_eq!(
            outcome(foreign),
            None,
            "another conversation's plan is out of reach"
        );
        assert!(bond::user_bond(&w, &p("a")).unwrap().trust_exact > before);
        // Reporting it again changes nothing, and no second step.
        let after = bond::user_bond(&w, &p("a")).unwrap().trust_exact;
        let again = apply(
            &w,
            c,
            &Actor::Person(p("a")),
            &args,
            at(T0),
            &WrapupParams::default(),
            &Trust::default(),
        )
        .unwrap();
        assert!(again.settled.is_empty());
        assert_eq!(bond::user_bond(&w, &p("a")).unwrap().trust_exact, after);
    }
}
