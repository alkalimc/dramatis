//! Tool execution. Every constraint is enforced here, where the call runs, never by
//! varying what the model is offered: the harness fills `as_person` and audiences,
//! disabled people and people without a persona are never candidates, `wrapup` exists
//! only in the harness's wrap-up turn, and the host's
//! mode and memory changes need the user's own turn.

use api::tools::{self, HostCall, SharedCall, TargetKind};
use api::views::{ChannelKind, ChannelRef, ToolAction};
use index::{Filters, SearchRequest};
use world::fact::{self, Audience, NewFact, Subject};
use world::wrapup::{Args, Hurt, Memory, MemoryKind, PlanReport, PlanState};
use world::{Actor, ChannelId, FactKind, Origin, PersonId, bond, channel};

use crate::agent::{Agent, Event};
use crate::assemble;
use crate::error::{Error, Result};
use crate::session::{LogKind, Turn};
use crate::text::Names;
use crate::view;
use world::quota::CallKind;

/// Most conversations `list_channels` returns: enough to find one, few enough to offer
/// as buttons.
const LISTED_CHANNELS_MAX: usize = 12;

/// Most reminders the host may have waiting at once.
const PROMISES_MAX: usize = 20;

/// Most messages `recent` returns, and the most characters of them together.
const RECENT_MESSAGES: u32 = 8;
const RECENT_CHARS: usize = 1500;

/// Most colleagues a person may point the user to in one suggestion.
const SUGGESTED_FIND_MAX: usize = 3;

/// Longest purpose a group proposal carries, in characters; more is cut.
const PURPOSE_MAX: usize = 60;

/// A purpose as one short line: the first line, trimmed, cut to [`PURPOSE_MAX`].
pub(crate) fn clean_purpose(purpose: Option<&str>) -> Option<String> {
    let line = purpose?.lines().map(str::trim).find(|l| !l.is_empty())?;
    Some(
        line.chars()
            .take(PURPOSE_MAX)
            .collect::<String>()
            .trim_end()
            .to_owned(),
    )
}

/// A refused call: its text goes back to the model as the tool's output.
struct Refusal(String);

type Outcome = std::result::Result<String, Refusal>;

impl Agent {
    /// Run one tool call and return what the model reads back.
    pub(crate) async fn dispatch(
        &self,
        turn: &mut Turn,
        name: &str,
        arguments: &str,
    ) -> Result<String> {
        let seg = self.current_segment(turn.channel)?;
        let names = self.segment_names(seg)?;
        let kind = self.turn_kind(turn)?;
        // Enforce the visibility rules even for unsolicited native calls to hidden tools.
        if turn.speech_only()
            || (turn.wrapup && name != "wrapup")
            || (kind == LogKind::Host
                && crate::request::private_host_tool(name)
                && !channel::get(&self.db(), turn.channel)?.is_host_channel())
        {
            return Ok(self.say(&names, "harness.error.unavailable", &[]));
        }
        // Plugin hook `tool`: a tool a plugin added is run by the plugin.
        if plugin_api::is_tool_name(name) {
            return self
                .plugin_dispatch(turn, kind, name, arguments, &names)
                .await;
        }
        let out = match kind {
            LogKind::Person => match SharedCall::parse(name, arguments) {
                Ok(c) => self.shared(turn, c, &names, seg)?,
                Err(e) => Err(self.refuse(&names, "harness.error.arguments", &e.to_string())),
            },
            LogKind::Host => match HostCall::parse(name, arguments) {
                Ok(c) => self.host(turn, c, &names, seg)?,
                Err(e) => Err(self.refuse(&names, "harness.error.arguments", &e.to_string())),
            },
        };
        Ok(match out {
            Ok(s) | Err(Refusal(s)) => s,
        })
    }

    fn refuse_with(&self, names: &Names, key: &str, fields: &[(&str, &str)]) -> Refusal {
        Refusal(self.corpus.wording.fill(key, names, fields))
    }

    fn refuse(&self, names: &Names, key: &str, detail: &str) -> Refusal {
        Refusal(
            self.corpus
                .wording
                .fill(key, names, &[("detail", detail), ("id", detail)]),
        )
    }

    fn say(&self, names: &Names, key: &str, fields: &[(&str, &str)]) -> String {
        self.corpus.wording.fill(key, names, fields)
    }

    /// A world error the model caused (a wrong target, too many turns) is its tool
    /// output; anything else aborts the turn.
    fn world_refusal(&self, names: &Names, e: world::Error) -> Result<Refusal> {
        match e {
            world::Error::Sqlite(_) | world::Error::Json(_) | world::Error::Io(_) => {
                Err(Error::World(e))
            }
            world::Error::Disabled(_) | world::Error::NotFound { .. } => {
                Ok(self.refuse(names, "harness.error.unavailable", ""))
            }
            other => Ok(self.refuse(names, "harness.error.refused", &other.to_string())),
        }
    }

    /// People who may be offered to a model: persona holders who are not disabled.
    pub(crate) fn offerable(&self, conn: &world::Connection) -> Result<Vec<String>> {
        let off = bond::disabled(conn)?;
        Ok(self
            .corpus
            .personas
            .persons()
            .filter(|p| !off.iter().any(|d| d.as_str() == *p))
            .map(str::to_owned)
            .collect())
    }

    /// Err unless the person may be triggered: not disabled, and with a persona.
    pub(crate) fn available(&self, conn: &world::Connection, p: &PersonId) -> Result<()> {
        if !self.has_persona(p.as_str()) {
            return Err(Error::NoPersona(p.clone()));
        }
        bond::ensure_available(conn, p)?;
        Ok(())
    }

    /// Search as the speaker would: his knowledge, the memories he may see here, the
    /// session's ids set aside. The host searches as the maintainer face.
    pub(crate) fn retrieve(
        &self,
        channel: ChannelId,
        speaker: &Actor,
        query: &str,
        persons: Vec<String>,
        seen: &std::collections::HashSet<String>,
    ) -> Result<index::SearchResponse> {
        let (as_person, memories) = {
            let conn = self.db();
            let as_person = channel::as_person(&conn, channel, speaker)?;
            let memories = fact::visible_to(&conn, as_person.as_ref(), channel)?;
            (as_person, memories)
        };
        let ids: Vec<String> = memories.iter().map(assemble::memory_id).collect();
        let pairs: Vec<(&str, &str)> = ids
            .iter()
            .zip(&memories)
            .map(|(id, f)| (id.as_str(), f.text.as_str()))
            .collect();
        let mut exclude: Vec<String> = seen.iter().cloned().collect();
        exclude.sort();
        let req = SearchRequest {
            query: query.to_owned(),
            filters: Filters {
                persons,
                ..Filters::default()
            },
            as_person: as_person.map(|p| p.0),
            exclude,
            ..SearchRequest::default()
        };
        Ok(self.ix().search_with_memories(&req, &pairs)?)
    }

    fn shared(
        &self,
        turn: &mut Turn,
        call: SharedCall,
        names: &Names,
        seg: world::SegmentId,
    ) -> Result<Outcome> {
        let Some(me) = turn.speaker.person().cloned() else {
            return Ok(Err(self.refuse(names, "harness.error.unavailable", "")));
        };
        if turn.wrapup && !matches!(call, SharedCall::Wrapup(_)) {
            return Ok(Err(self.refuse(names, "harness.error.wrapup_only", "")));
        }
        match call {
            SharedCall::Search(s) => Ok(Ok(self.search_results(turn, s, names)?)),
            SharedCall::GetChunk(g) => self.get_chunk(turn, g, names, seg),
            SharedCall::RequestJoin(r) => self.request_join(turn, &me, r, names),
            SharedCall::AskHost(a) => self.ask_host(turn, &me, a, names),
            SharedCall::Wrapup(w) => {
                if !turn.wrapup {
                    return Ok(Err(self.refuse(names, "harness.error.wrapup_only", "")));
                }
                turn.wrapped = Some(wrapup_args(w));
                turn.closed = true;
                Ok(Ok(self.say(names, "harness.done", &[])))
            }
        }
    }

    /// One passage in full, with neighbours; the same for a person and for the host, and
    /// never a memory.
    fn get_chunk(
        &self,
        turn: &mut Turn,
        mut g: tools::GetChunk,
        names: &Names,
        seg: world::SegmentId,
    ) -> Result<Outcome> {
        let raw = g.id.trim();
        g.id = raw
            .strip_prefix("[#")
            .and_then(|s| s.strip_suffix(']'))
            .or_else(|| raw.strip_prefix('#'))
            .unwrap_or(raw)
            .to_owned();
        self.show_action(
            turn,
            ToolAction::GetChunk {
                chunk_id: g.id.clone(),
            },
        )?;
        let n = i64::from(g.neighbours.unwrap_or(0).min(3));
        let Some((unit, around)) = self.ix().get(&g.id, n)? else {
            return Ok(Err(self.refuse(names, "harness.error.not_found", &g.id)));
        };
        let off = bond::disabled(&self.db())?;
        let gone = |u: &folio::Unit| {
            !u.persons.is_empty()
                && u.persons
                    .iter()
                    .all(|p| off.iter().any(|d| d.as_str() == p))
        };
        if gone(&unit) {
            return Ok(Err(self.refuse(names, "harness.error.not_found", &g.id)));
        }
        // A projection can omit a body still present in the log.
        let seen = if turn.compacted {
            Default::default()
        } else {
            self.seen(seg)?
        };
        let mut all: Vec<folio::Unit> = around.into_iter().filter(|u| !gone(u)).collect();
        let at = all
            .iter()
            .position(|u| u.span_from > unit.span_from)
            .unwrap_or(all.len());
        all.insert(at, unit);
        turn.shown.extend(all.iter().map(|u| u.id.clone()));
        Ok(Ok(crate::discovery::opened(names, &g.id, &all, &seen)))
    }

    fn request_join(
        &self,
        turn: &mut Turn,
        me: &PersonId,
        r: tools::RequestJoin,
        names: &Names,
    ) -> Result<Outcome> {
        let offer = self.offerable(&self.db())?;
        let here = channel::get(&self.db(), turn.channel)?.persons();
        if !turn.prompted() {
            return Ok(Err(self.refuse(names, "harness.error.unavailable", "")));
        }
        let candidate = match (&r.person, &r.topic) {
            (Some(p), _) => Some(p.clone()).filter(|p| offer.contains(p)),
            (None, Some(topic)) => {
                let scope: Vec<String> = offer
                    .iter()
                    .filter(|p| !here.iter().any(|h| h.as_str() == p.as_str()))
                    .cloned()
                    .collect();
                self.ix()
                    .ranked(topic, Some(&scope), &[], &self.config.find_people)?
                    .persons
                    .into_iter()
                    // Weak evidence is no reason to pull someone in.
                    .find(|m| m.level != index::Level::Low)
                    .map(|m| m.person)
            }
            (None, None) => None,
        };
        let person_ref = match &candidate {
            Some(p) => Some(view::person_ref(self.ix().folio(), p)?),
            None => None,
        };
        self.show_action(
            turn,
            ToolAction::RequestJoin {
                person: person_ref,
                topic: r.topic.clone(),
            },
        )?;
        let Some(candidate) = candidate.map(|p| PersonId::from(p.as_str())) else {
            return Ok(Err(self.refuse(names, "harness.error.unavailable", "")));
        };
        if turn.joined.is_some() || &candidate == me || here.contains(&candidate) {
            return Ok(Err(self.refuse(names, "harness.error.unavailable", "")));
        }
        let joined =
            world::session::request_join(&self.db(), turn.channel, me, &candidate, self.now().ms);
        match joined {
            Ok(j) => {
                let name = self.display(candidate.as_str())?;
                turn.joined = Some(j);
                self.changed(vec![api::events::WorldChange::Channel {
                    id: view::channel_id(turn.channel),
                }]);
                Ok(Ok(self.say(names, "harness.joined", &[("name", &name)])))
            }
            Err(e) => Ok(Err(self.world_refusal(names, e)?)),
        }
    }

    /// A person asks the host to arrange something. Only a suggestion: it becomes an action
    /// line the front end offers as a choice, and nothing is created or opened until the
    /// user takes it. One per reply; colleagues from the roster only. The person names who
    /// is offered: nobody is searched for, so the choices are the ones the reply means.
    fn ask_host(
        &self,
        turn: &mut Turn,
        me: &PersonId,
        a: tools::AskHost,
        names: &Names,
    ) -> Result<Outcome> {
        let spoken = turn.actions.iter().any(|x| {
            matches!(
                x,
                ToolAction::FindPeople { .. }
                    | ToolAction::InviteToGroup { .. }
                    | ToolAction::CreateGroup { .. }
            )
        });
        if spoken {
            return Ok(Err(self.refuse(names, "harness.error.once", "")));
        }
        // Unprompted offers stop in the quiet band, like unprompted speech. A suggestion in
        // the reply to the user's own message is not unprompted.
        if !turn.prompted() && !self.decide(CallKind::Opening)?.allowed() {
            return Ok(Err(self.refuse(names, "harness.error.quiet", "")));
        }
        let offer = self.offerable(&self.db())?;
        // In a group, the people already there are never offered again: a find becomes an
        // invitation into this group, and a group of nobody new is not offered at all.
        let (here, host_in) = {
            let ch = channel::get(&self.db(), turn.channel)?;
            (
                (ch.kind == world::ChannelKind::Group).then(|| ch.persons()),
                ch.has(&Actor::Host),
            )
        };
        match (a.find, a.group) {
            (Some(listed), None) => {
                let scope: Vec<String> = offer
                    .iter()
                    .filter(|p| p.as_str() != me.as_str())
                    .filter(|p| {
                        here.as_ref()
                            .is_none_or(|h| !h.iter().any(|m| m.as_str() == p.as_str()))
                    })
                    .cloned()
                    .collect();
                // A name nobody on the roster answers to is left out; the rest stay offered.
                let mut found: Vec<PersonId> = Vec::new();
                for n in &listed {
                    if let Some(p) = self.person_named(n.trim(), &scope)?
                        && !found.contains(&p)
                    {
                        found.push(p);
                    }
                }
                found.truncate(SUGGESTED_FIND_MAX);
                // In a group, the host's name asks for the host to be invited into it.
                let host_named = here.is_some() && listed.iter().any(|n| self.is_host_name(n));
                if host_named && host_in && found.is_empty() {
                    return Ok(Err(self.refuse(names, "harness.error.nobody_new", "")));
                }
                let host_ref = (host_named && !host_in).then(|| api::types::PersonRef {
                    id: api::types::PersonId::from(api::types::HOST_MEMBER),
                    name: self.corpus.host_name.clone(),
                    pronoun: None,
                });
                if found.is_empty() && host_ref.is_none() {
                    return Ok(Err(self.no_find(
                        names,
                        &listed,
                        me,
                        &offer,
                        here.as_deref(),
                    )?));
                }
                let mut persons = found
                    .iter()
                    .map(|p| view::person_ref(self.ix().folio(), p.as_str()))
                    .collect::<Result<Vec<_>>>()?;
                persons.extend(host_ref);
                let action = if here.is_some() {
                    ToolAction::InviteToGroup {
                        channel: view::channel_id(turn.channel),
                        persons,
                    }
                } else {
                    ToolAction::FindPeople {
                        topic: clean_purpose(a.purpose.as_deref()).unwrap_or_default(),
                        persons,
                    }
                };
                self.show_action(turn, action)?;
            }
            (None, Some(group)) => {
                let mut members = vec![me.clone()];
                for id in group {
                    let id = PersonId::from(id.trim());
                    if !members.contains(&id) {
                        members.push(id);
                    }
                }
                let nothing_new = here
                    .as_ref()
                    .is_some_and(|h| members.iter().all(|m| h.contains(m)));
                if members.len() < 2 {
                    return Ok(Err(self.refuse(names, "harness.error.self", "")));
                }
                if let Some(m) = members
                    .iter()
                    .find(|m| !offer.iter().any(|o| o == m.as_str()))
                {
                    return Ok(Err(self.not_offered(names, m.as_str())));
                }
                if nothing_new {
                    return Ok(Err(self.refuse(names, "harness.error.nobody_new", "")));
                }
                let refs = members
                    .iter()
                    .map(|m| view::person_ref(self.ix().folio(), m.as_str()))
                    .collect::<Result<Vec<_>>>()?;
                self.show_action(
                    turn,
                    ToolAction::CreateGroup {
                        members: refs,
                        channel: None,
                        purpose: clean_purpose(a.purpose.as_deref()),
                    },
                )?;
            }
            _ => {
                return Ok(Err(self.refuse(
                    names,
                    "harness.error.arguments",
                    "find or group",
                )));
            }
        }
        Ok(Ok(self.say(names, "harness.suggested", &[])))
    }

    /// Whether a name is the host's: its name or an alias the corpus gives, case aside.
    pub(crate) fn is_host_name(&self, name: &str) -> bool {
        let name = name.trim().to_lowercase();
        !name.is_empty()
            && std::iter::once(self.corpus.host_name.as_str())
                .chain(self.corpus.wording.get("host.alias").split('|'))
                .map(|n| n.trim().to_lowercase())
                .any(|n| n == name)
    }

    /// Why a find named nobody who can be offered: yourself, people already in this group,
    /// people who cannot be reached, or names that match nobody.
    fn no_find(
        &self,
        names: &Names,
        listed: &[String],
        me: &PersonId,
        offer: &[String],
        here: Option<&[PersonId]>,
    ) -> Result<Refusal> {
        let everyone = self.roster()?;
        let (mut itself, mut present, mut away) = (false, false, false);
        for n in listed {
            if let Some(p) = self.person_named(n.trim(), &everyone)? {
                itself |= &p == me;
                present |= here.is_some_and(|h| h.contains(&p));
                away |= !offer.iter().any(|o| o == p.as_str());
            }
        }
        let key = if itself {
            "harness.error.self"
        } else if present {
            "harness.error.nobody_new"
        } else if away {
            "harness.error.disabled"
        } else {
            return Ok(self.refuse(names, "harness.error.no_match", &listed.join(", ")));
        };
        Ok(self.refuse(names, key, ""))
    }

    /// Everyone on the roster, with or without a persona, switched off or not.
    fn roster(&self) -> Result<Vec<String>> {
        Ok(self
            .ix()
            .folio()
            .persons()?
            .into_iter()
            .map(|p| p.person_id)
            .collect())
    }

    /// Why a roster id cannot be offered: on the roster but without a persona or switched
    /// off, or nobody on the roster.
    fn not_offered(&self, names: &Names, id: &str) -> Refusal {
        let known = self.ix().folio().person(id).ok().flatten().is_some();
        if known || self.has_persona(id) {
            self.refuse(names, "harness.error.disabled", id)
        } else {
            self.refuse(names, "harness.error.no_match", id)
        }
    }

    /// A person's closing proposal line (where tools are emulated) takes the path of the
    /// `ask_host` call, with its limits; a refused one is dropped, since nothing answers
    /// the person. Names in a line are the roster's display names, ids or aliases.
    pub(crate) fn propose(&self, turn: &mut Turn, closing: assemble::Closing) -> Result<()> {
        let assemble::Closing {
            find,
            find_purpose,
            group,
            purpose,
            ..
        } = closing;
        let Some(me) = turn.speaker.person().cloned() else {
            return Ok(());
        };
        let seg = self.current_segment(turn.channel)?;
        let names = self.segment_names(seg)?;
        let group = match group {
            Some(listed) => {
                let mut roster = Vec::new();
                for p in self.offerable(&self.db())? {
                    let display = self.display(&p)?;
                    roster.push((PersonId::from(p.as_str()), display));
                }
                let ix = self.ix();
                let by_alias = |n: &str| Ok(ix.folio().persons_for_alias(n)?);
                let mut ids = Vec::new();
                for n in &listed {
                    // A name nobody answers to stays as written, which refuses the group.
                    ids.push(match crate::address::member_named(n, &roster, by_alias)? {
                        Some(p) => p.as_str().to_owned(),
                        None => n.clone(),
                    });
                }
                Some(ids)
            }
            None => None,
        };
        // Two lines are two calls; the second meets the one-per-reply limit.
        for ask in [
            tools::AskHost {
                find,
                group: None,
                purpose: find_purpose,
            },
            tools::AskHost {
                find: None,
                group,
                purpose,
            },
        ] {
            if ask.find.is_some() || ask.group.is_some() {
                let _ = self.ask_host(turn, &me, ask, &names)?;
            }
        }
        Ok(())
    }

    /// Keep a reply's line for a group for after the turn: the group it means, among the
    /// live ones the speaker is in. Written as the group's name, its purpose, or its other
    /// members. The name or complete membership must identify exactly one group.
    pub(crate) fn plan_say(&self, turn: &mut Turn, group: &str, words: &str) -> Result<()> {
        let Some(me) = turn.speaker.person().cloned() else {
            return Ok(());
        };
        if !(turn.shape == world::Shape::Direct || turn.promise) || turn.say.is_some() {
            return Ok(());
        }
        let groups: Vec<_> = channel::groups_of(&self.db(), &me)?
            .into_iter()
            .filter(|g| g.mode != world::Mode::Disabled)
            .collect();
        let want = group.trim();
        let mut matches: Vec<_> = groups
            .iter()
            .filter(|g| {
                !want.is_empty()
                    && [g.name.as_deref(), g.topic.as_deref()]
                        .into_iter()
                        .flatten()
                        .any(|t| t.trim() == want)
            })
            .map(|g| g.id)
            .collect();
        if matches.is_empty() {
            let roster = self.roster()?;
            let mut asked = Vec::new();
            for n in assemble::split_names(want) {
                let Some(p) = self.person_named(&n, &roster)? else {
                    self.diagnose(turn, "unknown member in a say line", group);
                    return Ok(());
                };
                if p != me && !asked.contains(&p) {
                    asked.push(p);
                }
            }
            matches.extend(
                groups
                    .iter()
                    .filter(|g| {
                        let others: Vec<PersonId> =
                            g.persons().into_iter().filter(|p| *p != me).collect();
                        !asked.is_empty()
                            && others.len() == asked.len()
                            && others.iter().all(|p| asked.contains(p))
                    })
                    .map(|g| g.id),
            );
        }
        let hit = match matches.as_slice() {
            [id] => Some(*id),
            _ => None,
        };
        match hit {
            Some(id) => turn.say = Some((id, words.chars().take(crate::flows::SAY_MAX).collect())),
            None => self.diagnose(turn, "no group for a say line", group),
        }
        Ok(())
    }

    /// The offerable person a name, id or alias stands for, if exactly one.
    fn person_named(&self, name: &str, offer: &[String]) -> Result<Option<PersonId>> {
        if name.is_empty() {
            return Ok(None);
        }
        let mut roster = Vec::new();
        for p in offer {
            roster.push((PersonId::from(p.as_str()), self.display(p)?));
        }
        let ix = self.ix();
        let by_alias = |n: &str| Ok(ix.folio().persons_for_alias(n)?);
        crate::address::member_named(name, &roster, by_alias)
    }

    /// Show the user a way to open a chat with one person. Nothing is made until it is
    /// taken, and the result says so, so the host does not claim more.
    fn talk_offer(&self, turn: &mut Turn, person: &str, names: &Names) -> Result<Outcome> {
        let who = view::person_ref(self.ix().folio(), person)?;
        let name = who.name.clone();
        self.show_action(
            turn,
            ToolAction::FindPeople {
                topic: String::new(),
                persons: vec![who],
            },
        )?;
        Ok(Ok(self.say(
            names,
            "harness.talk_offered",
            &[("name", &name), ("id", person)],
        )))
    }

    fn host(
        &self,
        turn: &mut Turn,
        call: HostCall,
        names: &Names,
        seg: world::SegmentId,
    ) -> Result<Outcome> {
        let now = self.now();
        match call {
            HostCall::Digest(_) => {
                self.show_action(turn, ToolAction::Digest)?;
                let d = self.world_digest(now)?;
                Ok(Ok(self.digest_text(&d, names)?))
            }
            HostCall::FindPeople(f) => {
                let offer = self.offerable(&self.db())?;
                // A name or alias that is exactly one person is that person, not a topic.
                if let Some(p) = self.person_named(f.topic.trim(), &offer)? {
                    return self.talk_offer(turn, p.as_str(), names);
                }
                let people =
                    self.ix()
                        .recommend(&f.topic, Some(&offer), &[], &self.config.find_people)?;
                let here = {
                    let ch = channel::get(&self.db(), turn.channel)?;
                    (ch.kind == world::ChannelKind::Group).then(|| ch.persons())
                };
                let persons = people
                    .persons
                    .iter()
                    .filter(|m| {
                        here.as_ref()
                            .is_none_or(|h| !h.iter().any(|p| p.as_str() == m.person))
                    })
                    .map(|m| view::person_ref(self.ix().folio(), &m.person))
                    .collect::<Result<Vec<_>>>()?;
                // Asked in a group, the people found are offered as invitations into it.
                let action = if here.is_some() {
                    ToolAction::InviteToGroup {
                        channel: view::channel_id(turn.channel),
                        persons,
                    }
                } else {
                    ToolAction::FindPeople {
                        topic: f.topic.clone(),
                        persons,
                    }
                };
                let nobody_new = matches!(&action, ToolAction::InviteToGroup { persons, .. } if persons.is_empty());
                if !nobody_new {
                    self.show_action(turn, action)?;
                }
                let mut results = Vec::new();
                let terms = self.ix().segmenter().segment_for_query(&f.topic);
                for m in &people.persons {
                    let mut row = crate::discovery::result(names, &m.reason, &terms);
                    row["person_id"] = serde_json::json!(m.person);
                    row["name"] = serde_json::json!(self.display(&m.person)?);
                    row["present"] = serde_json::json!(
                        here.as_ref()
                            .is_some_and(|members| members.iter().any(|p| p.as_str() == m.person))
                    );
                    turn.shown.push(m.reason.id.clone());
                    results.push(row);
                }
                Ok(Ok(
                    serde_json::json!({"type":"find_people","query":f.topic,"results":results})
                        .to_string(),
                ))
            }
            HostCall::CreateGroup(g) => {
                if !turn.authorized {
                    return Ok(Err(self.refuse(names, "harness.error.not_asked", "")));
                }
                let mut members: Vec<PersonId> = Vec::new();
                for m in &g.members {
                    let m = PersonId::from(m.as_str());
                    if !members.contains(&m) {
                        members.push(m);
                    }
                }
                // One person is a conversation, not a group: offer to talk instead.
                if let [only] = &members[..] {
                    if self.available(&self.db(), only).is_err() {
                        return Ok(Err(self.not_offered(names, only.as_str())));
                    }
                    return self.talk_offer(turn, only.as_str(), names);
                }
                for m in &members {
                    if self.available(&self.db(), m).is_err() {
                        return Ok(Err(self.not_offered(names, m.as_str())));
                    }
                }
                let refs = members
                    .iter()
                    .map(|m| view::person_ref(self.ix().folio(), m.as_str()))
                    .collect::<Result<Vec<_>>>()?;
                let purpose = clean_purpose(g.purpose.as_deref());
                // A live group with exactly these people, for this purpose or for none, is
                // the group: no second one.
                let existing = channel::find_group_with(&self.db(), &members, purpose.as_deref())?;
                if let Some(found) = existing {
                    self.show_action(
                        turn,
                        ToolAction::CreateGroup {
                            members: refs,
                            channel: Some(view::channel_id(found.id)),
                            purpose,
                        },
                    )?;
                    return Ok(Ok(self.say(
                        names,
                        "harness.group_reused",
                        &[("id", &found.id.to_string())],
                    )));
                }
                let created = channel::create_proposed_group(
                    &self.db(),
                    &members,
                    purpose.as_deref(),
                    Origin::User,
                );
                match created {
                    Ok(id) => {
                        if let Some(p) = &purpose {
                            self.group_opening(id, None, p)?;
                        }
                        self.show_action(
                            turn,
                            ToolAction::CreateGroup {
                                members: refs,
                                channel: Some(view::channel_id(id)),
                                purpose: purpose.clone(),
                            },
                        )?;
                        self.changed(vec![api::events::WorldChange::Channel {
                            id: view::channel_id(id),
                        }]);
                        Ok(Ok(self.say(
                            names,
                            "harness.group_created",
                            &[("id", &id.to_string())],
                        )))
                    }
                    Err(e) => Ok(Err(self.world_refusal(names, e)?)),
                }
            }
            HostCall::SetMode(s) => {
                if !turn.authorized {
                    return Ok(Err(self.refuse(names, "harness.error.not_asked", "")));
                }
                let mode = view::world_mode(s.mode);
                let target = match s.target_kind {
                    TargetKind::Person => {
                        let p = PersonId::from(s.target.as_str());
                        if let Err(e) = self.set_person_mode(&p, mode) {
                            return match e {
                                Error::World(w) => Ok(Err(self.world_refusal(names, w)?)),
                                Error::NoPersona(_) => {
                                    Ok(Err(self.refuse(names, "harness.error.unavailable", "")))
                                }
                                e => Err(e),
                            };
                        }
                        view::target_person(&p)
                    }
                    TargetKind::Group => {
                        let Ok(id) = s.target.trim().parse::<i64>().map(ChannelId) else {
                            return Ok(Err(self.refuse(
                                names,
                                "harness.error.not_found",
                                &s.target,
                            )));
                        };
                        if let Err(e) = channel::set_mode(&self.db(), id, mode) {
                            return Ok(Err(self.world_refusal(names, e)?));
                        }
                        view::target_channel(id)
                    }
                };
                self.show_action(
                    turn,
                    ToolAction::SetMode {
                        target: target.clone(),
                        mode: s.mode,
                    },
                )?;
                self.emit(Event::ModeChanged(api::events::ModeChanged {
                    target,
                    mode: s.mode,
                }));
                Ok(Ok(self.say(names, "harness.done", &[])))
            }
            HostCall::Search(s) => Ok(Ok(self.search_results(turn, s, names)?)),
            HostCall::GetChunk(g) => self.get_chunk(turn, g, names, seg),
            HostCall::Remember(r) => {
                if !turn.authorized {
                    return Ok(Err(self.refuse(names, "harness.error.not_asked", "")));
                }
                // A retrieved passage, old conversation or model paraphrase must
                // never become a world-visible statement attributed to the user.
                if !turn
                    .note_source
                    .as_deref()
                    .is_some_and(|s| s.contains(r.text.trim()))
                {
                    return Ok(Err(self.refuse(
                        names,
                        "harness.error.refused",
                        "expected_verbatim_text_from_current_user_message",
                    )));
                }
                // Written for the user, about the user, for everyone to recall.
                let new = NewFact::new(Actor::User, Audience::World, FactKind::Fact, r.text.trim())
                    .subject(Subject::User);
                if fact::normalize(&new.text).is_empty() {
                    return Ok(Err(self.refuse(names, "harness.error.refused", "empty")));
                }
                let written = fact::write(&self.db(), &new, now.ms)?;
                if let Some(refusal) = self.duplicate_receipt(written, names)? {
                    return Ok(Err(refusal));
                }
                let id = written.id();
                self.show_action(
                    turn,
                    ToolAction::Remember {
                        text: new.text.clone(),
                    },
                )?;
                self.changed(vec![api::events::WorldChange::Fact {
                    id: view::fact_id(id),
                }]);
                Ok(Ok(format!(
                    "{} [#{}]",
                    self.say(names, "harness.remembered", &[]),
                    assemble::memory_id(&fact::get(&self.db(), id)?)
                )))
            }
            HostCall::Promise(p) => self.promise(turn, p, names),
            HostCall::Recent(r) => self.read_recent(turn, r, names),
            HostCall::Post(p) => self.queue_post(turn, p, names),
            HostCall::Birthdays(b) => self.born_on(turn, b, names),
            HostCall::ListChannels(_) => {
                let (refs, lines) = self.channel_lines(names)?;
                self.show_action(turn, ToolAction::ListChannels { channels: refs })?;
                if lines.is_empty() {
                    return Ok(Ok(self.say(names, "harness.channels.none", &[])));
                }
                Ok(Ok(format!(
                    "{}\n{}",
                    self.say(names, "harness.channels", &[]),
                    lines.join("\n")
                )))
            }
        }
    }

    /// The user's conversations with something in them, newest first (the host's own
    /// channel left out): what the front ends offer and the lines the host reads.
    fn channel_lines(&self, names: &Names) -> Result<(Vec<ChannelRef>, Vec<String>)> {
        let mut refs = Vec::new();
        let mut lines = Vec::new();
        // The connection lock is released before the loop takes it again.
        let all = channel::list(&self.db())?;
        for ch in all {
            if refs.len() >= LISTED_CHANNELS_MAX {
                break;
            }
            let Some(last) = world::message::last(&self.db(), ch.id)? else {
                continue;
            };
            // The favorites are the user's own.
            if ch.is_host_channel() || ch.is_favorites() {
                continue;
            }
            let members = ch
                .persons()
                .iter()
                .map(|p| view::person_ref(self.ix().folio(), p.as_str()))
                .collect::<Result<Vec<_>>>()?;
            let title = ch.name.as_deref().map(str::trim).unwrap_or("");
            let (kind, key) = match ch.kind {
                world::ChannelKind::Direct => (ChannelKind::Direct, "harness.channels.direct"),
                // A group with a title of its own is told by it, so it can be named again.
                world::ChannelKind::Group if !title.is_empty() => {
                    (ChannelKind::Group, "harness.channels.group_named")
                }
                world::ChannelKind::Group => (ChannelKind::Group, "harness.channels.group"),
                world::ChannelKind::Favorites => continue,
            };
            let when = self.when(last.at);
            let who = members
                .iter()
                .map(|m| m.name.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(self.say(
                names,
                key,
                &[
                    ("id", &ch.id.to_string()),
                    ("title", title),
                    ("names", &who),
                    ("when", &when),
                ],
            ));
            refs.push(ChannelRef {
                id: view::channel_id(ch.id),
                kind,
                members,
            });
        }
        Ok((refs, lines))
    }

    /// An instant as the model reads it: the in-world date and the local time.
    fn when(&self, ms: i64) -> String {
        let at = self.now().at(ms);
        let d = world::clock::in_world_date(at, self.corpus.year_offset);
        format!(
            "{:04}-{:02}-{:02} {}",
            d.year,
            d.month,
            d.day,
            world::clock::local_time(at)
        )
    }

    /// Set a reminder: a plan. With a person it is brought up as their opening when it
    /// falls due, the same kind a wrap-up writes. Without one it is the host's own: when
    /// due the host takes a turn to act on it and tell the user. The due time is read in
    /// the calendar the model sees.
    fn promise(&self, turn: &mut Turn, p: tools::Promise, names: &Names) -> Result<Outcome> {
        if !turn.authorized {
            return Ok(Err(self.refuse(names, "harness.error.not_asked", "")));
        }
        let who = p.person.as_deref().map(str::trim).filter(|w| !w.is_empty());
        let mut person = None;
        if let Some(who) = who {
            let offer = self.offerable(&self.db())?;
            let everyone = self.roster()?;
            let Some(found) = self.person_named(who, &everyone)? else {
                return Ok(Err(self.refuse(names, "harness.error.no_match", who)));
            };
            if !offer.iter().any(|o| o == found.as_str()) {
                return Ok(Err(self.refuse(names, "harness.error.disabled", who)));
            }
            person = Some(found);
        }
        let now = self.now();
        let due = p.due.trim();
        let Some(at) = world::clock::parse_due_in_world(due, now, self.corpus.year_offset) else {
            return Ok(Err(self.refuse(names, "harness.error.due", due)));
        };
        if at <= now.ms {
            return Ok(Err(self.refuse(names, "harness.error.due_past", due)));
        }
        if fact::pending_promises(&self.db())? >= PROMISES_MAX {
            let max = PROMISES_MAX.to_string();
            return Ok(Err(self.refuse_with(
                names,
                "harness.error.promises_full",
                &[("max", &max)],
            )));
        }
        let text = p.text.trim();
        // The reminder is the user's to carry out, whoever brings it up.
        let new = match &person {
            Some(person) => NewFact::plan(
                Actor::User,
                Audience::Own(person.clone()),
                world::Owner::User,
                at,
                text,
            )
            .subject(Subject::Person(person.clone())),
            // Seen by nobody but the host: the host channel has no persons.
            None => NewFact::plan(
                Actor::Host,
                Audience::Participants(channel::host(&self.db())?),
                world::Owner::User,
                at,
                text,
            )
            .subject(Subject::User),
        };
        if fact::normalize(&new.text).is_empty() {
            return Ok(Err(self.refuse(names, "harness.error.refused", "empty")));
        }
        let written = fact::write(&self.db(), &new, now.ms)?;
        if let Some(refusal) = self.duplicate_receipt(written, names)? {
            return Ok(Err(refusal));
        }
        let said = match &person {
            Some(person) => {
                let person_ref = view::person_ref(self.ix().folio(), person.as_str())?;
                let name = person_ref.name.clone();
                self.show_action(
                    turn,
                    ToolAction::Promise {
                        person: person_ref,
                        text: new.text.clone(),
                        due: due.to_owned(),
                    },
                )?;
                self.say(names, "harness.promised", &[("name", &name), ("due", due)])
            }
            None => self.say(names, "harness.promised.own", &[("due", due)]),
        };
        if let fact::Written::New(id) = written {
            self.changed(vec![api::events::WorldChange::Fact {
                id: view::fact_id(id),
            }]);
        }
        Ok(Ok(said))
    }

    /// An idempotent retry must not announce a new write or resurrect a deleted fact.
    fn duplicate_receipt(&self, written: fact::Written, names: &Names) -> Result<Option<Refusal>> {
        let fact::Written::Duplicate {
            existing,
            retracted,
        } = written
        else {
            return Ok(None);
        };
        let detail = if retracted {
            "duplicate_retracted"
        } else {
            let f = fact::get(&self.db(), existing)?;
            if f.delivered || f.outcome.is_some() {
                "duplicate_closed"
            } else {
                "duplicate_active"
            }
        };
        Ok(Some(self.refuse(names, "harness.error.refused", detail)))
    }

    /// Post a message in a group the host is a member of. It is queued: the host's turn
    /// ends first, then the message goes out and the members answer.
    fn queue_post(&self, turn: &mut Turn, p: tools::Post, names: &Names) -> Result<Outcome> {
        if !turn.authorized && !turn.reminder {
            return Ok(Err(self.refuse(names, "harness.error.not_asked", "")));
        }
        let id = p.channel.trim();
        let Some(ch) = id
            .parse::<i64>()
            .ok()
            .and_then(|n| channel::get(&self.db(), ChannelId(n)).ok())
            .filter(|c| c.deleted_at.is_none() && c.kind == world::ChannelKind::Group)
        else {
            return Ok(Err(self.refuse(names, "harness.error.not_found", id)));
        };
        if !ch.is_open() || !ch.has(&Actor::Host) {
            return Ok(Err(self.refuse(names, "harness.error.not_member", id)));
        }
        if ch.id == turn.channel {
            return Ok(Err(self.refuse(names, "harness.error.post_here", "")));
        }
        let text = p.text.trim();
        if text.is_empty() {
            return Ok(Err(self.refuse(names, "harness.error.refused", "empty")));
        }
        // A reminder speaks on its own; that is held back like any unprompted speech.
        if !turn.authorized && !self.decide(CallKind::Opening)?.allowed() {
            return Ok(Err(self.refuse(names, "harness.error.quiet", "")));
        }
        let mut queue = self.posts.lock().unwrap_or_else(|e| e.into_inner());
        if queue.iter().any(|q| q.group == ch.id) {
            return Ok(Err(self.refuse(names, "harness.error.once", "")));
        }
        let report_back = p.report_back.unwrap_or(true);
        // The line it answers: an id `recent` showed, from this group.
        let reply_to = p
            .reply_to
            .as_deref()
            .and_then(assemble::reply_id)
            .filter(|m| world::message::get(&self.db(), *m).is_ok_and(|q| q.channel == ch.id));
        queue.push(crate::agent::HostPost {
            group: ch.id,
            reply_to,
            text: text.chars().take(crate::flows::SAY_MAX).collect(),
            report_back,
            prompted: turn.authorized,
        });
        drop(queue);
        let key = if report_back {
            "harness.posted.report"
        } else {
            "harness.posted"
        };
        Ok(Ok(self.say(names, key, &[("id", &ch.id.to_string())])))
    }

    /// Who has a birthday on a day, from the roster's birthdays.
    fn born_on(&self, turn: &mut Turn, b: tools::Birthdays, names: &Names) -> Result<Outcome> {
        let today = self.now().local_date().month_day();
        let day = match b.date.as_deref().map(str::trim).filter(|d| !d.is_empty()) {
            None => today,
            Some(d) => match world::clock::parse_day(d) {
                Some(day) => day,
                None => return Ok(Err(self.refuse(names, "harness.error.date", d))),
            },
        };
        let offer = self.offerable(&self.db())?;
        let mut persons = Vec::new();
        let mut lines = Vec::new();
        for (p, born) in self.birthdays()? {
            if born != day || !offer.iter().any(|o| o == p.as_str()) {
                continue;
            }
            lines.push(format!("- {} ({})", self.display(p.as_str())?, p));
            persons.push(view::person_ref(self.ix().folio(), p.as_str())?);
        }
        let when = day.to_string();
        self.show_action(
            turn,
            ToolAction::FindPeople {
                topic: when.clone(),
                persons,
            },
        )?;
        if lines.is_empty() {
            return Ok(Ok(self.say(
                names,
                "harness.birthdays.none",
                &[("date", &when)],
            )));
        }
        Ok(Ok(format!(
            "{}\n{}",
            self.say(names, "harness.birthdays", &[("date", &when)]),
            lines.join("\n")
        )))
    }

    /// The last lines of one conversation the user has, for the host to read: authors by
    /// display name, no service lines, nothing from memory, and a disabled person's
    /// lines left out as the other reads leave them out.
    fn read_recent(&self, turn: &mut Turn, r: tools::Recent, names: &Names) -> Result<Outcome> {
        let (id, found) = match (r.channel.as_deref(), r.person.as_deref()) {
            (Some(id), None) => (
                id.trim(),
                id.trim()
                    .parse::<i64>()
                    .ok()
                    .and_then(|n| channel::get(&self.db(), ChannelId(n)).ok()),
            ),
            (None, Some(who)) => {
                let who = who.trim();
                let found = match self.person_named(who, &self.roster()?)? {
                    Some(p) => {
                        let conn = self.db();
                        channel::find_direct_with(&conn, &p)?
                            .map(|c| channel::get(&conn, c))
                            .transpose()?
                    }
                    None => None,
                };
                (who, found)
            }
            _ => {
                return Ok(Err(self.refuse(
                    names,
                    "harness.error.arguments",
                    "channel or person",
                )));
            }
        };
        let Some(ch) = found.filter(|c| c.deleted_at.is_none() && !c.is_favorites()) else {
            return Ok(Err(self.refuse(names, "harness.error.not_found", id)));
        };
        if ch.is_host_channel() || ch.id == turn.channel {
            return Ok(Err(self.refuse(names, "harness.error.own_channel", "")));
        }
        self.show_action(turn, ToolAction::Recent)?;
        let (stored, off) = {
            let conn = self.db();
            (
                world::message::history(&conn, ch.id, None, RECENT_MESSAGES * 3)?,
                bond::disabled(&conn)?,
            )
        };
        let mut lines = Vec::new();
        for m in stored {
            if projection::meta::MessageMeta::of(m.attachment.as_ref()).service {
                continue;
            }
            let who = match &m.author {
                Actor::User => names.user().to_owned(),
                Actor::Host => self.corpus.wording.get("host.name").to_owned(),
                Actor::Person(p) if off.contains(p) => continue,
                Actor::Person(p) => self.display(p.as_str())?,
            };
            let text = self.history_text(names, &m)?;
            lines.push(self.say(
                names,
                "harness.read_recent.line",
                &[
                    ("when", &self.when(m.at)),
                    ("tag", &assemble::message_tag(m.id)),
                    ("name", &who),
                    ("text", &text),
                ],
            ));
        }
        let skip = lines.len().saturating_sub(RECENT_MESSAGES as usize);
        let mut kept: Vec<String> = lines.split_off(skip);
        // The newest lines matter most: shorten from the oldest end, and cut a single
        // line that alone is too long.
        while kept.len() > 1
            && kept.iter().map(|l| l.chars().count() + 1).sum::<usize>() > RECENT_CHARS
        {
            kept.remove(0);
        }
        if let Some(only) = kept.first_mut()
            && only.chars().count() > RECENT_CHARS
        {
            *only = only.chars().take(RECENT_CHARS).collect();
        }
        if kept.is_empty() {
            return Ok(Ok(self.say(names, "harness.read_recent.none", &[])));
        }
        Ok(Ok(format!(
            "{}\n{}",
            self.say(names, "harness.read_recent", &[]),
            kept.join("\n")
        )))
    }

    /// Change a person's mode. Enabling someone without a persona is refused: he could
    /// never be given a session.
    pub(crate) fn set_person_mode(&self, p: &PersonId, mode: world::Mode) -> Result<()> {
        if mode == world::Mode::Enabled && !self.has_persona(p.as_str()) {
            return Err(Error::NoPersona(p.clone()));
        }
        bond::set_mode(&self.db(), p, mode)?;
        Ok(())
    }
}

/// Search results never offer a disabled person's own units.
pub(crate) fn drop_disabled(resp: &mut index::SearchResponse, off: &[PersonId]) {
    if off.is_empty() {
        return;
    }
    let gone = |persons: &[String]| {
        !persons.is_empty()
            && persons
                .iter()
                .all(|p| off.iter().any(|d| d.as_str() == p.as_str()))
    };
    resp.hits
        .retain(|h| h.item.unit().is_none_or(|u| !gone(&u.persons)));
    for h in &mut resp.hits {
        h.neighbours.retain(|u| !gone(&u.persons));
    }
}

fn wrapup_args(w: tools::Wrapup) -> Args {
    Args {
        facts: w
            .facts
            .into_iter()
            .map(|f| Memory {
                kind: match f.kind {
                    tools::WrapupKind::Fact => MemoryKind::Fact,
                    tools::WrapupKind::Plan => MemoryKind::Plan,
                    tools::WrapupKind::Event => MemoryKind::Event,
                },
                text: f.text,
                due: f.due,
                owner: f.owner.map(|o| match o {
                    tools::PlanOwner::User => world::Owner::User,
                    tools::PlanOwner::Person => world::Owner::Person,
                    tools::PlanOwner::Both => world::Owner::Both,
                }),
            })
            .collect(),
        plans: w
            .plans
            .into_iter()
            .map(|r| PlanReport {
                id: world::FactId(i64::from(r.id)),
                state: match r.state {
                    tools::PlanState::Done => PlanState::Done,
                    tools::PlanState::Dropped => PlanState::Dropped,
                    tools::PlanState::Open => PlanState::Open,
                },
            })
            .collect(),
        hurt: w.hurt.map(|h| Hurt {
            person: h.person.map(|p| PersonId::from(p.as_str())),
            quote: h.quote,
        }),
        summary: w.summary,
    }
}
