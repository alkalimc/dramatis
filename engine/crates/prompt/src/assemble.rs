//! What goes into a session's bytes: the opening blocks and every appended harness text.
//!
//! Everything here is a pure function of its inputs, so the same world state always
//! yields the same bytes. Corpus and prompt text passes through [`Names::sub`] on the
//! way in; the user's own words never do.

use std::collections::HashSet;

use folio::Unit;
use index::{Hit, Item, Level, SearchResponse, Source};
use world::fact::Fact;
use world::trust::Tone;
use world::{FactKind, Outcome, Owner};

use crate::Frontend;
use crate::persona::{HostLayers, Persona};
use crate::text::{Names, Wording};

/// The corpus-level pieces every block is built from.
pub struct Ctx<'a> {
    pub wording: &'a Wording,
    pub names: &'a Names,
    /// The pack's scene marker, `(open, close)`.
    pub scene: (&'a str, &'a str),
}

impl Ctx<'_> {
    fn fill(&self, key: &str, fields: &[(&str, &str)]) -> String {
        self.wording.fill(key, self.names, fields)
    }
}

/// The part of a person's instructions that applies when no tools, citations,
/// proposals or hand-offs are available. The stored prefix stays intact.
pub fn speech_only(ctx: &Ctx<'_>) -> String {
    speech_parts(ctx, "harness.rules").join("\n\n")
}

fn speech_parts(ctx: &Ctx<'_>, rules: &str) -> Vec<String> {
    let mut parts = vec![ctx.fill(rules, &[])];
    // The user's words go in as written, so the line is filled, never substituted into.
    if let Some(about) = ctx.names.about() {
        parts.push(ctx.fill("harness.about", &[("about", about)]));
    }
    parts.push(ctx.fill(
        if rules == "harness.rules.host" {
            "harness.output.host"
        } else {
            "harness.output"
        },
        &[("open", ctx.scene.0), ("close", ctx.scene.1)],
    ));
    parts
}

/// Block A: the global static text, identical for every person of this user. A group's
/// log adds how a member hands the turn on.
pub fn block_a(ctx: &Ctx<'_>, group: bool, proposing: bool) -> String {
    block_a_with(ctx, "harness.rules", group, proposing)
}

/// [`block_a`] with the key of the world's rules: the people meet the user in person, while
/// the host is reached through the terminal.
fn block_a_with(ctx: &Ctx<'_>, rules: &str, group: bool, proposing: bool) -> String {
    let mut parts = speech_parts(ctx, rules);
    parts.push(ctx.fill("harness.grounding", &[]));
    parts.push(ctx.fill("harness.citation", &[]));
    // Only a person quotes; the host's own turns have no such line.
    if rules == "harness.rules" {
        let mark = closing_marks(ctx.wording, false, true).reply;
        let example = format!("{mark} #msg7");
        parts.push(ctx.fill(
            "harness.reply",
            &[("mark", mark), ("tag", "[#msg7]"), ("example", &example)],
        ));
    }
    if group {
        parts.push(ctx.fill("harness.next", &[("mark", hand_off_mark(ctx.wording))]));
    }
    if proposing {
        let marks = closing_marks(ctx.wording, false, false);
        parts.push(ctx.fill(
            "harness.propose",
            &[("find", marks.find), ("group", marks.group)],
        ));
    }
    if !group && rules == "harness.rules" {
        let mark = closing_marks(ctx.wording, false, true).say;
        parts.push(ctx.fill("harness.say", &[("say", mark)]));
    }
    parts.join("\n\n")
}

/// What the host's usage guide covers, in the order it is written.
const GUIDE_TOPICS: [&str; 10] = [
    "channels",
    "group",
    "forward",
    "resend",
    "sources",
    "name",
    "intensity",
    "saves",
    "memories",
    "forget",
];

/// How the host explains the front end the user is on: one line per operation, worded by
/// the corpus, for that front end only.
pub fn guide(ctx: &Ctx<'_>, frontend: Frontend) -> String {
    let which = frontend.key();
    let mut lines = vec![ctx.fill(&format!("harness.guide.{which}"), &[])];
    lines.extend(
        GUIDE_TOPICS
            .iter()
            .map(|t| ctx.fill(&format!("harness.guide.{which}.{t}"), &[])),
    );
    lines.push(ctx.fill("harness.guide.limits", &[]));
    lines.push(ctx.fill("harness.guide.promise", &[]));
    lines.push(ctx.fill("harness.guide.recent", &[]));
    lines.push(ctx.fill("harness.guide.post", &[]));
    lines.push(ctx.fill("harness.guide.birthdays", &[]));
    // What the user was told at the first meeting, so the host can tell it again.
    let intro = ctx.fill(&format!("host.intro.{which}"), &[]);
    lines.push(ctx.fill("harness.guide.intro", &[("intro", &intro)]));
    lines.join("\n")
}

/// Block A of the host's own session: the same, then both of its layers and the usage
/// manner and usage guide. Only this block ever carries the meta layer, the manner or
/// the guide.
pub fn block_a_host(
    ctx: &Ctx<'_>,
    host_name: &str,
    layers: &HostLayers,
    frontend: Frontend,
) -> String {
    let mut parts = vec![
        block_a_with(ctx, "harness.rules.host", false, false),
        heading(ctx, host_name),
    ];
    for layer in [&layers.in_world, &layers.meta] {
        if !layer.trim().is_empty() {
            parts.push(ctx.names.sub(layer.trim()).into_owned());
        }
    }
    parts.push(ctx.fill("harness.host.manner", &[]));
    parts.push(guide(ctx, frontend));
    parts.join("\n\n")
}

fn heading(ctx: &Ctx<'_>, name: &str) -> String {
    ctx.fill("harness.persona", &[("name", name)])
}

/// Someone whose persona a person session carries.
pub enum Member<'a> {
    Person {
        name: &'a str,
        persona: &'a Persona,
    },
    /// The host in someone else's log: its in-world layer only.
    Host {
        name: &'a str,
        in_world: &'a str,
    },
}

/// One member's persona section. Also what a late joiner's entry carries.
pub fn persona_section(ctx: &Ctx<'_>, member: &Member<'_>) -> String {
    match member {
        Member::Person { name, persona } => {
            let mut parts = vec![heading(ctx, name)];
            for body in [&persona.system, &persona.tone] {
                if !body.trim().is_empty() {
                    parts.push(ctx.names.sub(body.trim()).into_owned());
                }
            }
            if !persona.lines.trim().is_empty() {
                let lines = ctx.names.sub(persona.lines.trim()).into_owned();
                parts.push(format!(
                    "{}\n{lines}",
                    ctx.fill("harness.lines", &[("name", name)])
                ));
            }
            parts.join("\n")
        }
        Member::Host { name, in_world } => {
            let mut parts = vec![heading(ctx, name)];
            if !in_world.trim().is_empty() {
                parts.push(ctx.names.sub(in_world.trim()).into_owned());
            }
            parts.join("\n")
        }
    }
}

/// The marker a member's section starts with: how a log is checked for his persona.
pub fn persona_marker(ctx: &Ctx<'_>, name: &str) -> String {
    heading(ctx, name)
}

/// Block B: every member, in the given order.
pub fn block_b(ctx: &Ctx<'_>, members: &[Member<'_>]) -> String {
    members
        .iter()
        .map(|m| persona_section(ctx, m))
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// What block C opens with.
pub struct Opening<'a> {
    /// Each person's tone band with the user.
    pub tones: Vec<(&'a str, Tone)>,
    pub topic: Option<&'a str>,
    /// Memories the readers may all see, oldest first; `shared` when several read them.
    pub memories: &'a [Fact],
    /// The day each memory was written, as the corpus's calendar names it, in step with
    /// `memories`; empty when the days are not shown.
    pub memory_days: Vec<String>,
    /// The day each plan among `memories` is due, as the corpus's calendar names it, in
    /// step with `memories` (`None` for every other class).
    pub memory_dues: Vec<Option<String>>,
    pub memory_owner: Option<&'a str>,
    pub summary: Option<&'a str>,
    /// The first and last moment the summary covers, as the corpus's calendar names them;
    /// `None` when they are not known.
    pub summary_span: Option<(String, String)>,
    /// `(author, text)` of the last messages, oldest first.
    pub recent: &'a [(String, String)],
    /// When each recent message was said, as `(date, weekday, time)` in the corpus's
    /// calendar, in step with `recent`; empty when the moments are not shown.
    pub recent_at: Vec<(String, String, String)>,
    /// The groups the person of a direct chat is in, when there are any.
    pub groups: Option<Groups<'a>>,
    /// In a group: whether the host is a member. `None` elsewhere.
    pub host_here: Option<bool>,
    /// In a group: who is in it besides the user, the host included. Empty elsewhere.
    pub here: Vec<String>,
}

/// A person's groups, as block C lists them.
pub struct Groups<'a> {
    pub person: &'a str,
    pub list: &'a [GroupBrief],
}

/// One group a person is in: the title the user gave it, its other members and its purpose.
pub struct GroupBrief {
    pub title: Option<String>,
    pub others: String,
    pub purpose: Option<String>,
}

/// The note after a plan in the memory block: its due day and who is to do it, or its
/// due day and that it is done.
fn plan_note(ctx: &Ctx<'_>, f: &Fact, due: &str) -> String {
    if f.outcome == Some(Outcome::Done) {
        return ctx.fill("harness.memory.plan.done", &[("due", due)]);
    }
    let owner = match f.owner.unwrap_or(Owner::Both) {
        Owner::User => ctx.fill("harness.plan.owner.user", &[]),
        Owner::Person => ctx.fill("harness.plan.owner.person", &[]),
        Owner::Both => ctx.fill("harness.plan.owner.both", &[]),
    };
    ctx.fill("harness.memory.plan", &[("due", due), ("owner", &owner)])
}

pub fn memory_id(fact: &Fact) -> String {
    format!("m{}", fact.id)
}

/// Use the same dates and attribution on an opening and a later recollection.
pub fn memory_line(ctx: &Ctx<'_>, f: &Fact, day: Option<&str>, due: Option<&str>) -> String {
    let line = format!("[#{}] {}", memory_id(f), ctx.names.sub(f.text.trim()));
    // An event says when it happened, anything else when it was written down.
    let key = if f.kind == FactKind::Event {
        "harness.memory.event"
    } else {
        "harness.memory.day"
    };
    let line = match day {
        Some(day) => format!("{line}{}", ctx.fill(key, &[("day", day)])),
        None => line,
    };
    // A plan says when it is due and who is to do it, or that it is done.
    match due {
        Some(due) => format!("{line}{}", plan_note(ctx, f, due)),
        None => line,
    }
}

/// Block C.
pub fn block_c(ctx: &Ctx<'_>, o: &Opening<'_>) -> String {
    let mut parts = Vec::new();
    for (name, tone) in &o.tones {
        parts.push(ctx.fill(
            &format!("harness.tone.{}", tone.as_str()),
            &[("name", name)],
        ));
    }
    if let Some(t) = o.topic.filter(|t| !t.trim().is_empty()) {
        parts.push(ctx.fill("harness.topic", &[("topic", t.trim())]));
    }
    if !o.here.is_empty() {
        let list = o.here.join(ctx.wording.get("list.separator"));
        parts.push(ctx.fill("harness.here", &[("list", &list)]));
    }
    match o.host_here {
        Some(true) => parts.push(ctx.fill("harness.host_here", &[])),
        Some(false) => parts.push(ctx.fill("harness.host_away", &[])),
        None => {}
    }
    if let Some(g) = o.groups.as_ref().filter(|g| !g.list.is_empty()) {
        let lines: Vec<String> = g
            .list
            .iter()
            .map(|b| {
                let others = ctx.names.sub(&b.others);
                let mut line = match &b.title {
                    Some(title) => ctx.fill(
                        "harness.groups.line_named",
                        &[("title", &ctx.names.sub(title)), ("others", &others)],
                    ),
                    None => ctx.fill("harness.groups.line", &[("others", &others)]),
                };
                if let Some(purpose) = &b.purpose {
                    line.push_str(&ctx.fill(
                        "harness.groups.about",
                        &[("purpose", &ctx.names.sub(purpose))],
                    ));
                }
                line
            })
            .collect();
        parts.push(ctx.fill(
            "harness.groups",
            &[("name", g.person), ("list", &lines.join("\n"))],
        ));
    }
    if !o.memories.is_empty() {
        let head = match o.memory_owner {
            Some(name) => ctx.fill("harness.memories", &[("name", name)]),
            None => ctx.fill("harness.memories.shared", &[]),
        };
        let lines: Vec<String> = o
            .memories
            .iter()
            .enumerate()
            .map(|(i, f)| {
                memory_line(
                    ctx,
                    f,
                    o.memory_days.get(i).map(String::as_str),
                    o.memory_dues.get(i).and_then(Option::as_deref),
                )
            })
            .collect();
        parts.push(format!("{head}\n{}", lines.join("\n")));
    }
    if let Some(s) = o.summary.filter(|s| !s.trim().is_empty()) {
        parts.push(match &o.summary_span {
            Some((from, to)) => ctx.fill(
                "harness.summary.span",
                &[("from", from), ("to", to), ("summary", s.trim())],
            ),
            None => ctx.fill("harness.summary", &[("summary", s.trim())]),
        });
    }
    if !o.recent.is_empty() {
        // Each line follows a marker of when it was said, so a turn after a roll still knows.
        let lines: Vec<String> = o
            .recent
            .iter()
            .enumerate()
            .map(|(i, (who, text))| match o.recent_at.get(i) {
                Some((date, weekday, time)) => format!(
                    "{}\n{who}: {text}",
                    ctx.fill(
                        "harness.recent.at",
                        &[("date", date), ("weekday", weekday), ("time", time)]
                    )
                ),
                None => format!("{who}: {text}"),
            })
            .collect();
        parts.push(format!(
            "{}\n{}",
            ctx.fill("harness.recent", &[]),
            lines.join("\n")
        ));
    }
    parts.join("\n\n")
}

/// Retrieved material as it enters a turn: new units in full, repeats as `[#id]`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Material {
    pub text: String,
    /// Ids sent in full here, units and memories alike.
    pub new: Vec<String>,
    /// Every id shown, in order, repeats included: what a reply may cite.
    pub shown: Vec<String>,
    pub level: Option<Level>,
}

fn unit_block(ctx: &Ctx<'_>, u: &Unit) -> String {
    let head = if u.header.trim().is_empty() {
        u.title.trim()
    } else {
        u.header.trim()
    };
    let body = ctx.names.sub(u.text.trim());
    if head.is_empty() {
        format!("[#{}]\n{body}", u.id)
    } else {
        format!("[#{}] {}\n{body}", u.id, ctx.names.sub(head))
    }
}

/// The line that marks passages as possibly unrelated.
pub fn low_note(ctx: &Ctx<'_>) -> String {
    ctx.fill("harness.low_match", &[])
}

/// Maximum rendered bytes for all passages when full hits do not fit. A preview
/// occupies one line, so the session still permits a later full read.
#[derive(Clone, Copy)]
pub struct PassageBudget<'a> {
    pub bytes: usize,
    pub terms: &'a [String],
}

impl PassageBudget<'_> {
    fn preview(self, block: &str, start: usize) -> Option<String> {
        let (head, body) = block.split_at(start);
        // A distinct inline marker keeps these previews recognisable in
        // the replayed log, even when the original passage has no title.
        let (label, heading) = head.trim_end().rsplit_once("[#")?;
        let (id, title) = heading.split_once(']')?;
        let head = format!("{label}[#{id}] [excerpt]{title}");
        // Keep the reference and its title intact. The caller can drop a
        // lower-ranked block and retry if even its heading does not fit.
        let room = self
            .bytes
            .checked_sub(head.len() + 1 + 2 * '…'.len_utf8())?;
        if room < 16 {
            return None;
        }
        let start = index::passage_start(body, self.terms, room / 4);
        let mut out = format!("{head} ");
        if start > 0 {
            out.push('…');
        }
        let tail = &body[start..];
        let space = self.bytes - out.len();
        let cut = tail.len() > space;
        let end = if cut {
            tail.floor_char_boundary(space - '…'.len_utf8())
        } else {
            tail.len()
        };
        out.push_str(&tail[..end].replace(['\n', '\r'], " "));
        if cut {
            out.push('…');
        }
        Some(out)
    }
}

/// Render a search response. `seen` is what the session already carries; ids sent here
/// are added to it. At low confidence only the best `low_hits` passages go out, without
/// neighbours; the first such turn of a segment (`note_low`) says they may be unrelated,
/// and the segment keeps that line, so later turns do not repeat it. When nothing came
/// back, only the plain statement of that.
pub fn material(
    ctx: &Ctx<'_>,
    resp: &SearchResponse,
    seen: &mut HashSet<String>,
    low_hits: usize,
    note_low: bool,
    speaker: Option<&str>,
    budget: Option<PassageBudget<'_>>,
) -> Material {
    let level = resp.confidence.level;
    let low = level == Level::Low;
    if resp.hits.is_empty() && resp.excluded.is_empty() {
        return Material {
            text: ctx.fill("harness.nothing_found", &[]),
            level: Some(level),
            ..Material::default()
        };
    }
    let mut out = Material {
        level: Some(level),
        ..Material::default()
    };
    let mut blocks = Vec::new();
    if low && note_low {
        blocks.push(low_note(ctx));
    }
    let mut passages = Vec::new();
    let mut push_unit = |u: &Unit,
                         label: Option<&str>,
                         out: &mut Material,
                         blocks: &mut Vec<String>,
                         seen: &mut HashSet<String>| {
        out.shown.push(u.id.clone());
        if seen.contains(&u.id) {
            blocks.push(format!("[#{}]", u.id));
            return;
        }
        let block = unit_block(ctx, u);
        let block = match (speaker, label) {
            (Some(name), Some(key)) => format!("{}\n{block}", ctx.fill(key, &[("name", name)])),
            _ => block,
        };
        if budget.is_some() {
            let start = block.len() - ctx.names.sub(u.text.trim()).len();
            passages.push((blocks.len(), start, u.id.clone()));
        }
        seen.insert(u.id.clone());
        out.new.push(u.id.clone());
        blocks.push(block);
    };
    // Excluded ids ranked inside the window come first: they are the best matches.
    for id in &resp.excluded {
        out.shown.push(id.clone());
        blocks.push(format!("[#{id}]"));
    }
    let shown = if low { low_hits } else { resp.hits.len() };
    for Hit {
        item,
        neighbours,
        source,
        ..
    } in resp.hits.iter().take(shown)
    {
        match item {
            Item::Unit(u) => {
                let label = source.as_ref().map(|s| match s {
                    Source::Own => "harness.source.own",
                    Source::Lived => "harness.source.lived",
                    Source::InScope => "harness.source.scope",
                    Source::OutOfScope => "harness.source.other",
                    Source::Memory => "harness.source.memory",
                });
                push_unit(u, label, &mut out, &mut blocks, seen);
                for n in neighbours.iter().filter(|_| !low) {
                    push_unit(
                        n,
                        Some("harness.source.context"),
                        &mut out,
                        &mut blocks,
                        seen,
                    );
                }
            }
            Item::Memory { id, text } => {
                out.shown.push(id.clone());
                if seen.insert(id.clone()) {
                    out.new.push(id.clone());
                    blocks.push(format!(
                        "{}\n[#{id}] {}",
                        ctx.fill("harness.source.memory", &[]),
                        ctx.names.sub(text.trim())
                    ));
                } else {
                    blocks.push(format!("[#{id}]"));
                }
            }
        }
    }
    if let Some(budget) = budget {
        // Count actual rendered bytes. Settle short passages in full first,
        // then share the remaining space between the longer ones.
        let mut fixed =
            blocks.iter().map(String::len).sum::<usize>() + blocks.len().saturating_sub(1) * 2;
        for &(i, _, _) in &passages {
            fixed -= blocks[i].len();
        }
        let mut left = budget.bytes.saturating_sub(fixed);
        passages.sort_by_key(|&(i, _, _)| blocks[i].len());
        let mut count = passages.len();
        for (i, start, id) in passages {
            let bytes = left / count;
            if blocks[i].len() > bytes
                && let Some(short) = (PassageBudget { bytes, ..budget }).preview(&blocks[i], start)
            {
                blocks[i] = short;
                seen.remove(&id);
                out.new.retain(|s| s != &id);
            }
            left = left.saturating_sub(blocks[i].len());
            count -= 1;
        }
    }
    out.text = blocks.join("\n\n");
    out
}

/// Units fetched by id (an opening's seed material), deduplicated like a search.
pub fn units(ctx: &Ctx<'_>, units: &[Unit], seen: &mut HashSet<String>) -> Material {
    let mut out = Material::default();
    let mut blocks = Vec::new();
    for u in units {
        out.shown.push(u.id.clone());
        if seen.insert(u.id.clone()) {
            out.new.push(u.id.clone());
            blocks.push(unit_block(ctx, u));
        } else {
            blocks.push(format!("[#{}]", u.id));
        }
    }
    out.text = blocks.join("\n\n");
    out
}

/// The start of a message as a quote shows it: the first line that is speech (not a scene
/// line, not a citation line), cut to `max` characters with an ellipsis.
pub fn snippet(text: &str, scene: (&str, &str), max: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| {
            !l.is_empty()
                && !api::cites::is_cite_line(l)
                && api::cites::scene_inner(l, scene.0, scene.1).is_none()
        })
        .unwrap_or_default();
    let line = api::cites::strip(line);
    if line.chars().count() <= max {
        return line;
    }
    let cut: String = line.chars().take(max).collect();
    format!("{}\u{2026}", cut.trim_end())
}

/// A user entry: the user's words (verbatim) or harness lines, then the attachment.
pub fn entry(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|p| p.trim_end())
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}

/// The marker a group reply's closing hand-off line starts with (`harness.next_mark`).
fn hand_off_mark(wording: &Wording) -> &str {
    wording.get("harness.next_mark").trim()
}

/// The marks a reply's closing lines start with. An empty mark is off.
#[derive(Debug, Clone, Copy, Default)]
pub struct Marks<'a> {
    /// A group reply's hand-off line (`harness.next_mark`).
    pub hand_off: &'a str,
    /// A proposal to find someone (`harness.find_mark`), written where tools are emulated.
    pub find: &'a str,
    /// A proposal for a group (`harness.group_mark`).
    pub group: &'a str,
    /// A line to post in a group the person is in (`harness.say_mark`), written in a
    /// direct chat where tools are emulated.
    pub say: &'a str,
    /// The earlier message of the user this reply answers (`harness.reply_mark`).
    pub reply: &'a str,
}

impl<'a> Marks<'a> {
    pub fn list(&self) -> Vec<&'a str> {
        [self.hand_off, self.find, self.group, self.say, self.reply]
            .into_iter()
            .filter(|m| !m.is_empty())
            .collect()
    }
}

/// The marks for a turn: the hand-off mark in a group, the proposal marks, in a direct
/// chat the say mark, and on a person's turn (`person`) the reply mark. They are recognised
/// whether or not this turn's endpoint emulates tools, since a log opened on one may be
/// continued on another and a line written is never speech.
pub fn closing_marks(wording: &Wording, group: bool, person: bool) -> Marks<'_> {
    Marks {
        reply: if person {
            wording.get("harness.reply_mark").trim()
        } else {
            ""
        },
        hand_off: if group { hand_off_mark(wording) } else { "" },
        find: wording.get("harness.find_mark").trim(),
        group: wording.get("harness.group_mark").trim(),
        say: if group {
            ""
        } else {
            wording.get("harness.say_mark").trim()
        },
    }
}

/// A mark's character as models write it: the full-width colon and bar stand for the
/// half-width ones.
fn mark_char(c: char) -> char {
    match c {
        '\u{ff1a}' => ':',
        '\u{ff5c}' => '|',
        c => c,
    }
}

/// How a line starts against a mark, tolerating the spaces a model adds or drops around
/// the arrow and the colon, and a full-width colon or bar for a half-width one.
enum Lead<'a> {
    /// The line starts with the whole mark; what follows it.
    Full(&'a str),
    /// The line ends before the mark does: it may still become one.
    Partial,
    No,
}

fn lead<'a>(line: &'a str, mark: &str) -> Lead<'a> {
    let mut want = mark.chars().filter(|c| !c.is_whitespace()).map(mark_char);
    let mut chars = line.char_indices().peekable();
    let mut next = want.next();
    while let Some(w) = next {
        match chars.next() {
            None => return Lead::Partial,
            Some((_, c)) if c.is_whitespace() => continue,
            Some((_, c)) if mark_char(c) == w => next = want.next(),
            Some(_) => return Lead::No,
        }
    }
    Lead::Full(&line[chars.peek().map_or(line.len(), |(i, _)| *i)..])
}

/// What follows `mark` at the start of a line, if the line starts with it.
fn after_mark<'a>(line: &'a str, mark: &str) -> Option<&'a str> {
    match lead(line.trim_start(), mark) {
        Lead::Full(rest) => Some(rest),
        _ => None,
    }
}

/// Whether a line starts with `mark`, tolerating the same variations as a closing line.
pub(crate) fn starts_with_mark(line: &str, mark: &str) -> bool {
    after_mark(line, mark).is_some()
}

/// A reply without its last closing line that starts with `mark`, and what follows the
/// mark. The line is the last non-empty one, or comes just before closing lines of
/// citation marks and `others` only (a model that writes the closing lines in another
/// order); those stay. A marker anywhere else is speech and stays.
fn split_line(text: &str, mark: &str, others: &[&str]) -> (String, Option<String>) {
    if mark.is_empty() {
        return (text.to_owned(), None);
    }
    let lines: Vec<&str> = text.trim_end().lines().collect();
    let mut i = lines.len();
    while i > 0
        && (lines[i - 1].trim().is_empty()
            || api::cites::is_cite_line(lines[i - 1])
            || others
                .iter()
                .any(|o| !o.is_empty() && after_mark(lines[i - 1], o).is_some()))
    {
        i -= 1;
    }
    let Some(rest) = i.checked_sub(1).and_then(|k| after_mark(lines[k], mark)) else {
        return (text.to_owned(), None);
    };
    let head = lines[..i - 1].join("\n");
    let tail = lines[i..].join("\n");
    let kept = match (head.trim_end(), tail.trim()) {
        (h, "") => h.to_owned(),
        ("", c) => c.to_owned(),
        (h, c) => format!("{h}\n{c}"),
    };
    (kept, Some(rest.to_owned()))
}

/// Names separated by commas (ASCII or full-width), enumeration commas or semicolons.
pub fn split_names(list: &str) -> Vec<String> {
    list.split([',', '\u{ff0c}', '\u{3001}', ';', '\u{ff1b}'])
        .map(|n| n.trim().trim_matches(['"', '\'', '`']).trim())
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .collect()
}

/// A reply split into its speech and its closing lines.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Closing {
    pub text: String,
    pub hand_off: Vec<String>,
    /// The colleagues a proposal points the user to.
    pub find: Option<Vec<String>>,
    /// What going to them is for, when the find line gives it after the names.
    pub find_purpose: Option<String>,
    /// The members named by a group proposal.
    pub group: Option<Vec<String>>,
    /// Why the group is proposed, when the line gives a reason after the names.
    pub purpose: Option<String>,
    /// A line to post in a group: which group, as the person wrote it, and the words.
    pub say: Option<(String, String)>,
    /// The message of the user this reply quotes, as the reply's last line named it.
    pub reply: Option<world::MessageId>,
}

/// The tag that ends a user entry in a log: the id a person quotes the message by. It has
/// its own prefix because `m` ids already name memories.
pub fn message_tag(id: world::MessageId) -> String {
    format!("[#msg{}]", id.0)
}

/// The message id in a reply line's text after its mark: the first run of digits, as in
/// `#msg12`, `msg12` or `12`.
pub fn reply_id(rest: &str) -> Option<world::MessageId> {
    let digits: String = rest
        .trim_start_matches(|c: char| !c.is_ascii_digit())
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits.parse().ok().map(world::MessageId)
}

/// Separators between a group line's names and its purpose: ASCII or full-width bar.
const PURPOSE_BARS: [char; 2] = ['|', '\u{ff5c}'];

/// A find or group line's text after its mark, split into the names and the purpose. A
/// line with no bar, or nothing after it, has no purpose.
fn split_purpose(rest: &str) -> (Vec<String>, Option<String>) {
    let (names, purpose) = match rest.split_once(PURPOSE_BARS) {
        Some((n, p)) => (n, Some(p.trim().to_owned()).filter(|p| !p.is_empty())),
        None => (rest, None),
    };
    (split_names(names), purpose)
}

/// Split off the closing lines `marks` name. A proposal line with nothing after its mark
/// is not one: it stays in the text.
pub fn split_closing(text: &str, marks: Marks<'_>) -> Closing {
    let all = marks.list();
    let others = |m: &str| all.iter().copied().filter(|o| *o != m).collect::<Vec<_>>();
    let mut out = Closing {
        text: text.to_owned(),
        ..Closing::default()
    };
    let (kept, rest) = split_line(&out.text, marks.hand_off, &others(marks.hand_off));
    if let Some(rest) = rest {
        out.text = kept;
        out.hand_off = split_names(&rest);
    }
    // A line that names someone is a closing line and leaves the text, whether or not
    // anyone on it can be offered afterwards (they may all be in the group already).
    let (kept, rest) = split_line(&out.text, marks.find, &others(marks.find));
    if let Some((names, purpose)) = rest
        .map(|r| split_purpose(&r))
        .filter(|(n, _)| !n.is_empty())
    {
        out.text = kept;
        out.find = Some(names);
        out.find_purpose = purpose;
    }
    let (kept, rest) = split_line(&out.text, marks.group, &others(marks.group));
    if let Some((names, purpose)) = rest
        .map(|r| split_purpose(&r))
        .filter(|(n, _)| !n.is_empty())
    {
        out.text = kept;
        out.group = Some(names);
        out.purpose = purpose;
    }
    let (kept, rest) = split_line(&out.text, marks.say, &others(marks.say));
    if let Some((group, words)) = rest
        .as_deref()
        .and_then(|r| r.split_once(PURPOSE_BARS))
        .map(|(g, w)| (g.trim().to_owned(), w.trim().to_owned()))
        .filter(|(g, w)| !g.is_empty() && !w.is_empty())
    {
        out.text = kept;
        out.say = Some((group, words));
    }
    let (kept, rest) = split_line(&out.text, marks.reply, &others(marks.reply));
    if let Some(id) = rest.as_deref().and_then(reply_id) {
        out.text = kept;
        out.reply = Some(id);
    }
    out
}

/// How much of the streamed text is safe to show: everything except trailing closing
/// lines that are, or may still turn out to be, one of `marks`. A marker line followed
/// by more speech was never a closing line and is released.
pub fn shown_len(pending: &str, marks: &[&str]) -> usize {
    let marks: Vec<&str> = marks.iter().copied().filter(|m| !m.is_empty()).collect();
    if marks.is_empty() {
        return pending.len();
    }
    let body = pending.trim_end();
    // A space after the arrow is still the line being written; only a newline ends it.
    let unfinished = !pending.ends_with(['\n', '\r']);
    let mut hold = None;
    let mut end = body.len();
    let mut last = true;
    loop {
        let start = body[..end].rfind('\n').map_or(0, |i| i + 1);
        let line = body[start..end].trim();
        let marked = marks.iter().any(|m| matches!(lead(line, m), Lead::Full(_)))
            || (last
                && unfinished
                && !line.is_empty()
                && marks.iter().any(|m| matches!(lead(line, m), Lead::Partial)));
        if marked {
            hold = Some(start);
        } else if !(line.is_empty()
            || api::cites::is_cite_line(line)
            || (last && line.starts_with('[') && !line.contains(']')))
        {
            break;
        }
        if start == 0 {
            break;
        }
        end = start - 1;
        last = false;
    }
    hold.unwrap_or(pending.len())
}

/// Whether a reply is an endpoint's canned boilerplate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    Is,
    /// Not yet, but more text could make it so.
    Maybe,
    No,
}

/// ASCII words from which a reply with no CJK text counts as boilerplate: a short "OK."
/// or a name alone stays a reply.
const BOILERPLATE_WORDS: usize = 3;

/// Longest reply, in characters, that is judged; a longer one is a real answer and
/// streams without being held.
const BOILERPLATE_CHARS: usize = 200;

/// Some endpoints answer with a canned error in English, worded differently each time.
/// In a corpus written in CJK text the persona never replies without any, so a whole
/// reply with no CJK character and at least `BOILERPLATE_WORDS` ASCII words is that
/// boilerplate. In any other corpus nothing can be told apart, so nothing is refused.
pub fn refusal(reply: &str, cjk: bool) -> Refusal {
    let text = reply.trim();
    if !cjk || text.chars().count() > BOILERPLATE_CHARS || text.chars().any(is_cjk) {
        return Refusal::No;
    }
    let words = text
        .split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_ascii_alphabetic()))
        .count();
    if words >= BOILERPLATE_WORDS {
        Refusal::Is
    } else {
        Refusal::Maybe
    }
}

/// Character ranges used when inferring a corpus's language and detecting refusals.
pub fn is_cjk(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{9fff}' | '\u{ff00}'..='\u{ffef}')
}

const FENCE: &str = "```tool_call";

/// The call an emulating endpoint wrote as text: `tool_call` on a line of its own
/// (usually behind a code fence, whose opening some endpoints drop), then a JSON object
/// `{"name": .., "arguments": ..}`. Returns the name, the arguments as JSON text and
/// the words before the block.
pub fn text_call(raw: &str) -> Option<(String, String, String)> {
    let at = raw.find("tool_call")?;
    let before = raw[..at].trim_end_matches('`');
    if !(before.is_empty() || before.ends_with('\n')) {
        return None;
    }
    let tail = raw[at + "tool_call".len()..].trim();
    let json = tail.strip_suffix("```").unwrap_or(tail).trim();
    let value: serde_json::Value = serde_json::from_str(json).ok()?;
    if value.as_object()?.len() != 2 {
        return None;
    }
    let name = value.get("name")?.as_str()?.to_owned();
    let args = match value.get("arguments")? {
        serde_json::Value::String(s) => serde_json::from_str::<serde_json::Value>(s).ok()?,
        v => v.clone(),
    };
    let args = args.as_object().map(|_| args.to_string())?;
    Some((name, args, before.trim_end().to_owned()))
}

/// A reply as the user may see it: emulated tool-call blocks the endpoint failed to parse
/// are dropped. A closed block goes whole. An unclosed one is usually a call whose
/// arguments carry the words themselves, so its opening line and the `"text": "` lead-in
/// go and the words stay. A line holding only an empty scene marker is dropped too.
pub fn visible_text(raw: &str, scene: (&str, &str)) -> String {
    let mut out = String::new();
    let mut rest = raw;
    while let Some(i) = rest.find(FENCE) {
        out.push_str(&rest[..i]);
        let after = &rest[i + FENCE.len()..];
        if let Some(end) = after.find("```") {
            rest = &after[end + 3..];
            continue;
        }
        let after = after.trim_start();
        let line_end = after.find('\n').unwrap_or(after.len());
        let first = &after[..line_end];
        const LEAD: &str = "\"text\"";
        let kept = match first.find(LEAD) {
            Some(k) => {
                let tail = first[k + LEAD.len()..].trim_start();
                let tail = tail.strip_prefix(':').unwrap_or(tail).trim_start();
                let tail = tail.strip_prefix('"').unwrap_or(tail);
                format!("{tail}{}", &after[line_end..])
            }
            None => after[line_end..].to_owned(),
        };
        out.push_str(&kept);
        rest = "";
    }
    out.push_str(rest);
    let out = drop_abandoned_draft(&out, scene);
    let lines: Vec<&str> = out.lines().collect();
    let mut kept: Vec<&str> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if is_markup_line(line) || is_empty_scene(line, scene) {
            continue;
        }
        if let Some((name, closed)) = opening_tag_line(line) {
            if closed {
                continue;
            }
            // A block goes through its closing line; with none, it is left as written
            // rather than swallowing the rest of the reply.
            let close = format!("</{name}>");
            if let Some(n) = lines[i..].iter().position(|l| l.trim() == close) {
                i += n + 1;
                continue;
            }
        }
        kept.push(line);
    }
    kept.join("\n").trim().to_owned()
}

/// A line that opens a UI element a proxy passes through, such as
/// `<ElicitationsGroup message="…">`: a tag whose name starts with an ASCII capital.
/// Returns the name, and whether the element also closes on this line
/// (`<Name …>…</Name>`). Lowercase tags and prose that merely contains `<` do not match.
fn opening_tag_line(line: &str) -> Option<(&str, bool)> {
    let t = line.trim();
    let body = t.strip_prefix('<')?;
    if !body.starts_with(|c: char| c.is_ascii_uppercase()) {
        return None;
    }
    let name_end = body
        .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
        .unwrap_or(body.len());
    let name = &body[..name_end];
    let after = &body[name_end..];
    if !(after.is_empty() || after.starts_with(char::is_whitespace) || after.starts_with('>')) {
        return None;
    }
    let close = format!("</{name}>");
    if t.ends_with(&close) {
        return Some((name, true));
    }
    // Otherwise the whole line is the one opening tag.
    (t.ends_with('>') && !t.ends_with("/>") && !after.contains('<')).then_some((name, false))
}

/// A line that is a scene marker with nothing inside it.
fn is_empty_scene(line: &str, (open, close): (&str, &str)) -> bool {
    !open.is_empty()
        && line
            .trim()
            .strip_prefix(open)
            .and_then(|t| t.strip_suffix(close))
            .is_some_and(|inner| inner.trim().is_empty())
}

/// Marks that end a sentence: a scene line after one of these is a new beat, not a
/// restart.
const SENTENCE_END: &[char] = &[
    '.', '!', '?', ';', '~', '"', ')', '\u{3002}', '\u{ff01}', '\u{ff1f}', '\u{ff1b}', '\u{2026}',
    '\u{ff5e}', '\u{201d}', '\u{300d}', '\u{300f}', '\u{ff09}',
];

/// How far a scene line reaches: it opens the text, closes on the same line, and a
/// blank line (or the end) follows, as an opening does. Returns the length through the
/// closing mark.
fn scene_line_len(s: &str, (open, close): (&str, &str)) -> Option<usize> {
    let inner = s.strip_prefix(open)?;
    let end = inner.find(close)?;
    if inner[..end].contains('\n') {
        return None;
    }
    let rest = &inner[end + close.len()..];
    let mut lines = rest.splitn(3, '\n');
    let tail_blank = lines.next()?.trim().is_empty();
    let next_blank = lines.next().is_none_or(|l| l.trim().is_empty());
    (tail_blank && next_blank).then_some(open.len() + end + close.len())
}

/// A model sometimes drops a draft mid-sentence and starts the reply over, with a fresh
/// scene line glued to the cut-off words. When the reply opened with a scene line and
/// such a scene line (alone on its line, followed by a blank line) follows words that do
/// not end a sentence, everything before the restart goes. A scene mark after a full
/// stop, one with words after it, or a reply whose only scene line is mid-line is left
/// alone.
fn drop_abandoned_draft<'a>(text: &'a str, scene: (&str, &str)) -> &'a str {
    let (open, close) = scene;
    let text = text.trim_start();
    if open.is_empty() || close.is_empty() || scene_line_len(text, scene).is_none() {
        return text;
    }
    let restart = text.rmatch_indices(open).map(|(i, _)| i).find(|&i| {
        let before = text[..i].trim_end_matches([' ', '\t']);
        i > 0
            && !before.is_empty()
            && !before.ends_with('\n')
            && !before.ends_with(SENTENCE_END)
            && scene_line_len(&text[i..], scene).is_some()
    });
    restart.map_or(text, |i| &text[i..])
}

/// A line that is one self-closing markup tag, such as a chat app's follow-up suggestion
/// (`<FollowUp label="…"/>`) a proxy passes through. Never speech.
fn is_markup_line(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('<')
        && t.ends_with("/>")
        && t[1..]
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic())
}

/// The full id a cited id stands for: itself, or the one known id that ends in it after
/// its kind prefix (a model may write `[#hash]` for `[#kind:hash]`).
pub fn resolve_id<'a>(id: &str, known: impl IntoIterator<Item = &'a String>) -> Option<String> {
    let mut hit = None;
    for k in known {
        if k == id {
            return Some(k.clone());
        }
        if k.rsplit_once(':').is_some_and(|(_, tail)| tail == id) {
            if hit.is_some() {
                return None;
            }
            hit = Some(k.clone());
        }
    }
    hit
}

#[cfg(test)]
mod tests {
    fn split_hand_off(text: &str, hand_off: &str) -> (String, Vec<String>) {
        let closing = split_closing(
            text,
            Marks {
                hand_off,
                ..Marks::default()
            },
        );
        (closing.text, closing.hand_off)
    }

    #[test]
    fn a_closing_hand_off_line_is_split_off() {
        let m = "\u{2192}";
        let (t, n) = split_hand_off("Hi.\n\u{2192} Ann, Bo\n", m);
        assert_eq!(
            (t.as_str(), n),
            ("Hi.", vec!["Ann".to_owned(), "Bo".to_owned()])
        );
        let (t, n) = split_hand_off("\u{2192} \u{201c}x\u{201d}", m);
        assert!(t.is_empty() && n == ["\u{201c}x\u{201d}"]);
        // Not the last line, or no marker: speech.
        let kept = "a \u{2192} b\n\u{2192} Ann\nmore";
        assert_eq!(split_hand_off(kept, m), (kept.to_owned(), vec![]));
        assert_eq!(split_hand_off("plain", m).1, Vec::<String>::new());
        assert_eq!(split_hand_off("x\n\u{2192}", m), ("x".to_owned(), vec![]));
        assert_eq!(split_hand_off("x\n-> Ann", "").1.len(), 0);
        // Written before the citation line: still the hand-off, and the marks stay.
        let (t, n) = split_hand_off("Hi.\n\n\u{2192} Ann\n[#u1, #u2]\n", m);
        assert_eq!((t.as_str(), n), ("Hi.\n[#u1, #u2]", vec!["Ann".to_owned()]));
        let speech = "Hi.\n\u{2192} Ann\n[#u1] and more";
        assert_eq!(split_hand_off(speech, m).1, Vec::<String>::new());
    }

    #[test]
    fn closing_proposal_lines_are_split_off() {
        let w = Wording::new(&BTreeMap::new());
        let marks = closing_marks(&w, true, false);
        let (find, group, hand) = (marks.find, marks.group, marks.hand_off);
        let c = split_closing(&format!("Hi.\n{find} forge steel\n"), marks);
        assert_eq!(c.text, "Hi.");
        assert_eq!(c.find, Some(vec!["forge steel".to_owned()]));
        let c = split_closing(&format!("Hi.\n{find} Ann, Bo | a party"), marks);
        assert_eq!(c.find, Some(vec!["Ann".to_owned(), "Bo".to_owned()]));
        assert_eq!(c.find_purpose.as_deref(), Some("a party"));
        let c = split_closing(&format!("Hi.\n{group} Ann, Bo"), marks);
        assert_eq!(c.group, Some(vec!["Ann".to_owned(), "Bo".to_owned()]));
        assert_eq!(c.purpose, None);
        // A reason after a bar, ASCII or full-width; a bar with nothing after it is none.
        for (line, purpose) in [
            ("Ann, Bo | plan a party", Some("plan a party")),
            (
                "Ann, Bo \u{ff5c}plan a party, soon ",
                Some("plan a party, soon"),
            ),
            ("Ann, Bo |", None),
        ] {
            let c = split_closing(&format!("Hi.\n{group} {line}"), marks);
            assert_eq!(c.text, "Hi.");
            assert_eq!(c.group, Some(vec!["Ann".to_owned(), "Bo".to_owned()]));
            assert_eq!(c.purpose.as_deref(), purpose);
        }
        // A bar before any name is no group line.
        let c = split_closing(&format!("Hi.\n{group} | party"), marks);
        assert_eq!(c.group, None);
        // Both closing lines, either order, and a citation line: all leave, the marks stay.
        for body in [
            format!("Hi.\n{hand} Ann\n{find} x\n[#u1]"),
            format!("Hi.\n{find} x\n{hand} Ann"),
        ] {
            let c = split_closing(&body, marks);
            assert_eq!(c.hand_off, vec!["Ann".to_owned()]);
            assert_eq!(c.find, Some(vec!["x".to_owned()]));
            assert!(c.text.starts_with("Hi."));
            assert!(!c.text.contains(find) && !c.text.contains(hand));
        }
        // Empty, mid-text or unmarked: speech.
        for body in [
            format!("Hi.\n{find}"),
            format!("Hi.\n{group} , "),
            format!("{find} x\nmore"),
            "plain".to_owned(),
        ] {
            let c = split_closing(&body, marks);
            assert_eq!(
                (c.text.as_str(), c.find, c.group),
                (body.as_str(), None, None)
            );
        }
        // The find line is recognised in a direct chat too; the say line only there.
        let direct = closing_marks(&w, false, false);
        assert_eq!(
            split_closing(&format!("a\n{find} x"), direct).find,
            Some(vec!["x".to_owned()])
        );
        assert!(direct.hand_off.is_empty() && marks.say.is_empty() && !direct.say.is_empty());
    }

    #[test]
    fn closing_marks_match_with_or_without_spaces_and_either_width() {
        // The pack's marks, written the way the owner's model wrote them.
        let marks = Marks {
            hand_off: "\u{2192}",
            find: "\u{21d2} \u{627e}\u{4eba}\u{ff1a}",
            group: "\u{21d2} \u{62c9}\u{7fa4}\u{ff1a}",
            say: "",
            reply: "",
        };
        let owner = "\u{21d2}\u{627e}\u{4eba}\u{ff1a}A,B\u{ff5c}plan the menu";
        let c = split_closing(&format!("Hi.\n{owner}"), marks);
        assert_eq!(c.text, "Hi.");
        assert_eq!(c.find, Some(vec!["A".to_owned(), "B".to_owned()]));
        assert_eq!(c.find_purpose.as_deref(), Some("plan the menu"));
        for line in [
            "\u{21d2} \u{627e}\u{4eba}: A, B | plan the menu",
            "\u{21d2}  \u{627e}\u{4eba} \u{ff1a} A,B \u{ff5c} plan the menu",
            "\u{21d2}\u{627e}\u{4eba}:A,B|plan the menu",
        ] {
            let c = split_closing(&format!("Hi.\n{line}"), marks);
            assert_eq!(c.text, "Hi.", "{line}");
            assert_eq!(c.find.as_ref().map(Vec::len), Some(2), "{line}");
            assert_eq!(c.find_purpose.as_deref(), Some("plan the menu"), "{line}");
        }
        // The hand-off arrow too, spaced or not.
        let (t, n) = split_hand_off("Hi.\n\u{2192}Ann, Bo", "\u{2192}");
        assert_eq!((t.as_str(), n.len()), ("Hi.", 2));
        // The stream holds the line back whichever way it is being written.
        let list = marks.list();
        let body = format!("Hello\n{owner}");
        assert_eq!(shown_len(&body, &list), 6);
        assert_eq!(shown_len("Hello\n\u{21d2}\u{627e}", &list), 6);
        assert_eq!(shown_len("Hello\n\u{21d2} ", &list), 6);
        // Other text is released.
        assert_eq!(shown_len("Hello\n\u{21d2}x", &list), 10);
    }

    #[test]
    fn the_stream_holds_back_proposal_lines_too() {
        let w = Wording::new(&BTreeMap::new());
        let marks = closing_marks(&w, true, false).list();
        let (find, hand) = (marks[1], marks[0]);
        let body = format!("Hello\n{hand} Ann\n{find} x");
        assert_eq!(shown_len(&body, &marks), 6);
        assert_eq!(shown_len(&format!("Hello\n{}", &find[..3]), &marks), 6);
        let more = format!("{body}\nmore");
        assert_eq!(shown_len(&more, &marks), more.len());
    }

    #[test]
    fn the_stream_holds_back_only_a_possible_hand_off_line() {
        let m = "\u{2192}";
        let at = |s: &str| shown_len(s, &[m]);
        assert_eq!(at("Hello"), 5);
        assert_eq!(at("Hello\n"), 6);
        assert_eq!(at("Hello\n\u{2192}"), 6);
        assert_eq!(at("Hello\n\u{2192} An"), 6);
        assert_eq!(at("Hello\n\u{2192} Ann\n"), 6);
        assert_eq!(
            at("Hello\n\u{2192} Ann\nmore"),
            "Hello\n\u{2192} Ann\nmore".len()
        );
        assert_eq!(at("\u{2192} Ann"), 0);
        // A citation line after the marker line keeps the marker line held.
        assert_eq!(at("Hello\n\u{2192} Ann\n[#u1]"), 6);
        assert_eq!(at("Hello\n\u{2192} Ann\n[#u"), 6);
        assert_eq!(at("Hello\n[#u1]"), "Hello\n[#u1]".len());
        // A multi-character marker is held while it could still complete.
        assert_eq!(shown_len("Hi\n=", &["=>"]), 3);
        assert_eq!(shown_len("Hi\n=x", &["=>"]), 5);
    }

    use super::*;

    fn visible(raw: &str) -> String {
        visible_text(raw, ("(", ")"))
    }
    use std::collections::BTreeMap;

    const FW: (&str, &str) = ("\u{ff08}", "\u{ff09}");

    #[test]
    fn a_restarted_opening_drops_the_abandoned_draft() {
        // Full-width marks, a cut-off sentence, then the scene line again.
        let raw = "\u{ff08}takes the report\u{2026}\u{ff09}\n\nThe small drift in this figure \
                   suggests you did not come at night only to check numbers and hear me\
                   \u{ff08}takes the report from the visitor and leafs through it\u{ff09}\n\n\
                   Sit down, friend.";
        assert_eq!(
            visible_text(raw, FW),
            "\u{ff08}takes the report from the visitor and leafs through it\u{ff09}\n\nSit down, friend."
        );
        assert_eq!(
            visible("(waves)\n\nWell, I was about to say(waves again)\n\nHello."),
            "(waves again)\n\nHello."
        );
    }

    #[test]
    fn a_scene_line_that_is_not_a_restart_is_kept() {
        // After a full stop it is a new beat.
        let a = "(nods)\n\nFine. (smiles)\n\nGo on.";
        assert_eq!(visible(a), a);
        // The only scene line comes mid-line: nothing to restart.
        let b = "I was about to say(smiles)\n\nGo on.";
        assert_eq!(visible(b), b);
        // Words follow the mark: an aside, not a new draft.
        let c = "(nods)\n\nWell, I was(smiles) about to say it.";
        assert_eq!(visible(c), c);
        // Ordinary parentheses are not scene marks.
        let d = "(nods)\n\nIt was fine (mostly) and then(more) I left.";
        assert_eq!(
            visible(d),
            "(nods)\n\nIt was fine (mostly) and then(more) I left."
        );
        // A mark at the start of a later line is not mid-line.
        let e = "(nods)\n\nWell, I was\n(smiles)\n\nGo on.";
        assert_eq!(visible(e), e);
    }

    #[test]
    fn a_reply_without_cjk_text_in_a_cjk_corpus_is_boilerplate() {
        // However the endpoint words it.
        for canned in [
            "I\u{2019}m having a hard time fulfilling your request.",
            "I seem to be encountering an error. Can I try something else for you?",
            "I encountered an error doing what you asked. Could you try again?",
            "Something went wrong with that one",
        ] {
            assert_eq!(refusal(canned, true), Refusal::Is, "{canned}");
        }
        // Short replies and names stay replies, though more text could still change that.
        assert_eq!(refusal("OK.", true), Refusal::Maybe);
        assert_eq!(refusal("Alice Smith", true), Refusal::Maybe);
        assert_eq!(refusal("", true), Refusal::Maybe);
        // Any CJK character, anywhere, makes it a reply.
        assert_eq!(
            refusal("I can't help with that. \u{4f60}\u{597d}", true),
            Refusal::No
        );
        assert_eq!(refusal("\u{597d}\u{7684}", true), Refusal::No);
        // A long reply is not judged.
        let long = format!("I can't help with that. {}", "x".repeat(200));
        assert_eq!(refusal(&long, true), Refusal::No);
        // Digits and symbols are not words.
        assert_eq!(refusal("12 34 56 !!", true), Refusal::Maybe);
    }

    #[test]
    fn nothing_is_boilerplate_in_a_corpus_that_is_not_cjk() {
        assert_eq!(
            refusal("I seem to be encountering an error.", false),
            Refusal::No
        );
    }

    #[test]
    fn a_text_call_needs_its_marker_on_a_line_of_its_own() {
        let (name, args, lead) = text_call(
            "Noted.\n```tool_call\n{\"name\": \"wrapup\", \"arguments\": {\"a\": 1}}\n```",
        )
        .unwrap();
        assert_eq!(
            (name.as_str(), args.as_str(), lead.as_str()),
            ("wrapup", "{\"a\":1}", "Noted.")
        );
        assert!(text_call("use a tool_call {\"name\": \"x\"}").is_none());
        assert!(text_call("```tool_call\n{broken").is_none());
    }

    #[test]
    fn tool_call_blocks_are_not_shown() {
        assert_eq!(
            visible("hi\n```tool_call\n{\"name\": \"search\"}\n```\nbye"),
            "hi\n\nbye"
        );
        assert_eq!(
            visible("```tool_call\n{\"name\": \"report\", \"arguments\": {\"text\": \"words\nmore"),
            "words\nmore"
        );
        assert_eq!(visible("plain"), "plain");
        assert_eq!(
            visible("Yes.\n<FollowUp label=\"more\" query=\"q\"/>\nGo."),
            "Yes.\nGo."
        );
        assert_eq!(visible("a < b and c/>"), "a < b and c/>");
    }

    #[test]
    fn an_empty_scene_line_is_dropped() {
        assert_eq!(visible("(  )\nHello.\n()\n(waves)"), "Hello.\n(waves)");
        assert_eq!(visible_text("a\n\u{2a}\u{2a}\nb", ("*", "*")), "a\nb");
        assert_eq!(visible_text("a ()\nb", ("(", ")")), "a ()\nb");
    }

    #[test]
    fn multi_line_ui_elements_are_dropped() {
        let raw = "Next.\n<ElicitationsGroup message=\"\u{63a5}\u{4e0b}\u{6765}\u{ff1f}\">\n</ElicitationsGroup>\nDone.";
        assert_eq!(visible(raw), "Next.\nDone.");
        let nested = "A\n<Group title=\"t\">\n  <Choice label=\"x\"/>\n  <Choice label=\"y\">go</Choice>\n</Group>\nB";
        assert_eq!(visible(nested), "A\nB");
        assert_eq!(visible("A\n<Note kind=\"k\">text</Note>\nB"), "A\nB");
        assert_eq!(visible("A\n  <Group>\n  </Group>  "), "A");
    }

    #[test]
    fn ordinary_angle_brackets_and_lowercase_tags_stay() {
        for keep in [
            "if a < b then <c> stays",
            "<Name> is a placeholder in the text",
            "<div>\nhtml\n</div>",
            "<b>bold</b>",
            "x <Group> y",
            "<Group>\nunclosed block stays",
            "<Groupie>\nnot closed by </Group>",
        ] {
            assert_eq!(visible(keep), keep, "{keep}");
        }
    }

    #[test]
    fn a_block_is_not_closed_by_another_name() {
        assert_eq!(visible("<A>\n</B>\nrest"), "<A>\n</B>\nrest");
    }

    #[test]
    fn a_bare_hash_resolves_to_the_one_id_that_ends_in_it() {
        let known = ["dialogue:ab12".to_string(), "voice:cd34".to_string()];
        assert_eq!(resolve_id("ab12", &known).as_deref(), Some("dialogue:ab12"));
        assert_eq!(
            resolve_id("voice:cd34", &known).as_deref(),
            Some("voice:cd34")
        );
        assert_eq!(resolve_id("ef56", &known), None);
        let twice = ["a:x1".to_string(), "b:x1".to_string()];
        assert_eq!(resolve_id("x1", &twice), None);
    }

    #[test]
    fn host_meta_only_in_its_own_block() {
        let w = Wording::new(&BTreeMap::new());
        let n = Names::new("<U>", Some("Rhea"), &w);
        let ctx = Ctx {
            wording: &w,
            names: &n,
            scene: ("*", "*"),
        };
        let layers = HostLayers {
            in_world: "IN <U>".into(),
            meta: "META".into(),
        };
        let a = block_a_host(&ctx, "H", &layers, Frontend::Terminal);
        assert!(a.contains("IN Rhea") && a.contains("META"));
        let b = persona_section(
            &ctx,
            &Member::Host {
                name: "H",
                in_world: &layers.in_world,
            },
        );
        assert!(b.contains("IN Rhea") && !b.contains("META"));
        assert_eq!(entry(&["hi", "", "  ", "ctx"]), "hi\n\nctx");
    }

    #[test]
    fn the_guide_is_the_hosts_and_covers_only_its_front_end() {
        let w = Wording::new(&BTreeMap::new());
        let n = Names::new("<U>", Some("Rhea"), &w);
        let ctx = Ctx {
            wording: &w,
            names: &n,
            scene: ("*", "*"),
        };
        let layers = HostLayers {
            in_world: String::new(),
            meta: String::new(),
        };
        let terminal = block_a_host(&ctx, "H", &layers, Frontend::Terminal);
        let app = block_a_host(&ctx, "H", &layers, Frontend::App);
        assert!(terminal.contains("/talk") && !terminal.contains("Roster"));
        assert!(app.contains("Roster") && !app.contains("/talk"));
        // Both say what the host may claim: only what its tools did.
        for text in [&terminal, &app] {
            assert!(
                text.contains("no queue") && text.contains("chase"),
                "{text}"
            );
        }
        // No key falls back to its own name: every line is worded.
        assert!(!terminal.contains("harness.guide") && !app.contains("harness.guide"));
        // Neither a person's persona section nor block A for persons carries it.
        let person = Persona {
            system: "SYS".into(),
            tone: String::new(),
            lines: String::new(),
        };
        let section = persona_section(
            &ctx,
            &Member::Person {
                name: "P",
                persona: &person,
            },
        );
        for text in [
            section,
            block_a(&ctx, false, false),
            block_a(&ctx, true, false),
        ] {
            assert!(
                !text.contains("/talk") && !text.contains("Roster"),
                "{text}"
            );
        }
    }

    #[test]
    fn the_bio_goes_in_block_a_as_typed_and_only_when_there_is_one() {
        let w = Wording::new(&BTreeMap::new());
        let ctx_for = |names: &Names| {
            block_a(
                &Ctx {
                    wording: &w,
                    names,
                    scene: ("*", "*"),
                },
                false,
                false,
            )
        };
        let none = Names::new("<U>", Some("Rhea"), &w);
        assert!(!ctx_for(&none).contains("about themselves"));
        let blank = Names::new("<U>", Some("Rhea"), &w).with_about(Some("  "));
        assert_eq!(ctx_for(&blank), ctx_for(&none));
        // Its own braces and the placeholder are not substituted into.
        let set = Names::new("<U>", Some("Rhea"), &w).with_about(Some("Calls me {user} <U>"));
        let a = ctx_for(&set);
        assert!(
            a.contains("Rhea says this about themselves: Calls me {user} <U>"),
            "{a}"
        );
        // After the rules, before the output format: a stable place in the cached block.
        let about = a.find("says this about themselves").unwrap();
        assert!(about > a.find("is here in person").unwrap());
        assert!(about < a.find("speech").unwrap());
    }
}
