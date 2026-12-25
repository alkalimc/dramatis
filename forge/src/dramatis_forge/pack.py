"""The engine/pack seam.

One rule decides where code goes: **the engine owns mechanism, the pack owns
rules.** If a line of code contains a wiki template name, a character name, a
game term, or a site URL, it belongs to a pack.

The seam is deliberately thin — declarative rule objects plus a handful of
parser callables, registered through one module-level `PACK`. There is no plugin
base-class hierarchy: with one pack in existence that would be fiction dressed as
architecture. What is load-bearing is that the *shape* of the contract is fixed,
so a second pack has something to conform to.

A pack that satisfies this contract gets, for free: rate-limited harvesting with
resumable fetch and an incremental watermark, the record vocabulary and its
storage, the guards, the identity framework, chunking, FTS pre-tokenisation, folio
packing, the benchmark builders, generated reports and sampling.
"""

from __future__ import annotations

from . import host

import importlib
import re
from collections.abc import Callable, Collection, Iterable, Mapping, Sequence
from dataclasses import dataclass, field
from pathlib import Path
from typing import TYPE_CHECKING, Any, Protocol

from .guards import HIGH, LOW, Finding
from .text import TEXT

if TYPE_CHECKING:  # pragma: no cover - typing only
    from .records import Record
    from .wikitext import Cleaner
    from .wiki import Wiki


# --------------------------------------------------------------------------- #
# Harvesting
# --------------------------------------------------------------------------- #


class SeedEnumerator(Protocol):
    """Enumerates the titles of one seed set.

    Receives the live wiki client and whatever the pack already put in `ctx`
    (typically structured-table rows fetched once and shared between seed sets).
    """

    def __call__(self, wiki: Wiki, ctx: HarvestContext) -> Iterable[str]: ...


@dataclass
class HarvestContext:
    """Scratch space shared by a pack's seed enumerators within one `scope` run.

    Exists so that seed sets can share an expensive query: two sets derived from the
    same structured table cost one round trip, not two.
    """

    tables: dict[str, list[dict]] = field(default_factory=dict)
    #: What an enumerator noticed while enumerating, carried into the scope's findings.
    findings: list[Finding] = field(default_factory=list)

    def rows(self, table: str) -> list[dict]:
        return self.tables.get(table, [])


@dataclass(frozen=True)
class SeedSet:
    """A closed, reproducibly countable set of page titles.

    Its expected size is not declared here. It is *measured* and accepted with
    `baseline accept`, and guard G1 compares every later run against the accepted
    file: growth is normal and reported, shrinkage is suspicious and reported louder.

    `fetch = False` marks a set whose *titles* are the payload; alias sets are the
    case. Enumerating redirects costs a paged list query; fetching bodies that contain
    nothing but a redirect directive costs far more and yields nothing.
    """

    key: str
    label: str
    source: str
    #: How to enumerate. Omit when `fixed` is given: a hand-listed set does not need
    #: a function, and expressing it as one hides the fact that it is a constant —
    #: which in turn means it cannot be re-applied without a network round trip.
    enumerate: SeedEnumerator | None = None
    #: A literal membership list. Declarative, so `scope` can apply it offline.
    fixed: tuple[str, ...] | None = None
    fetch: bool = True
    #: Titles in this set are not corpus material — they populate the roster,
    #: the alias dictionary, or a benchmark. Keeps `report` honest about the
    #: difference between "archived" and "used".
    corpus: bool = True
    #: Marks a set whose titles are naming relations to be resolved during
    #: `scope` rather than parsed during `normalize`. `"redirect"` resolves
    #: alias → target; `"disambig"` resolves word → candidate entities. Declaring
    #: it here rather than special-casing a seed key by name keeps the harvest
    #: stage free of any knowledge of which set is which.
    alias_kind: str | None = None
    #: Feeds the person roster: identity resolution reads exactly these titles.
    roster: bool = False
    #: Membership is discovered during `fetch` (see `Followup`), not enumerable in
    #: advance. `scope` neither queries nor clears these sets, so re-scoping does not
    #: forget what fetching found.
    discovered: bool = False

    def __post_init__(self) -> None:
        if self.enumerate is None and self.fixed is None and not self.discovered:
            raise ValueError(
                f"seed set {self.key!r} has no enumerator, no fixed list and is not "
                "marked discovered — nothing could ever populate it"
            )

    def titles(self, wiki: Wiki, ctx: HarvestContext) -> Iterable[str]:
        if self.fixed is not None:
            return self.fixed
        if self.enumerate is None:
            return ()
        return self.enumerate(wiki, ctx)


# --------------------------------------------------------------------------- #
# Normalisation
# --------------------------------------------------------------------------- #


@dataclass
class PageContext:
    """Everything a page parser is allowed to see.

    Parsers get no store handle and no wiki client on purpose: normalisation must
    be a pure function of already-fetched text, so that changing a rule means
    re-running `normalize` (minutes, offline) rather than re-harvesting (hours,
    over someone else's bandwidth).
    """

    title: str
    wikitext: str
    revid: int | None
    seed: str
    clean: Cleaner
    #: Structured side-channel the harvest stage captured (structured-table rows),
    #: keyed by table name then page title.
    tables: Mapping[str, Mapping[str, list[dict]]]
    _warnings: list[tuple[str, str]] = field(default_factory=list)
    #: Set by `empty()`. A parser that yields nothing and says why is reporting a
    #: fact; one that yields nothing silently is a failure. Guard G3 reads exactly
    #: this distinction, which is why it cannot be inferred by the engine.
    expected_empty: str | None = None

    def empty(self, reason: str) -> None:
        self.expected_empty = reason

    def warn(self, detail: str, *, high: bool = False) -> None:
        """Record a guard-G2 observation: a construct the rules did not predict.

        Severity is a judgement about *whether content may have been lost*, not
        about how odd the construct looks. Low-severity warnings are counted and
        summarised; high-severity ones are printed and fail the release gate.
        """
        self._warnings.append((HIGH if high else LOW, detail))

    def rows(self, table: str, title: str | None = None) -> list[dict]:
        return list(self.tables.get(table, {}).get(title or self.title, []))

    def row(self, table: str, title: str | None = None) -> dict:
        rows = self.rows(table, title)
        return rows[0] if rows else {}

    def drain_warnings(self) -> list[tuple[str, str]]:
        out, self._warnings[:] = list(self._warnings), []
        return out


class PageParser(Protocol):
    """Turns one page into records. May yield nothing; that is guard G3's business."""

    def __call__(self, ctx: PageContext) -> Iterable[Record]: ...


@dataclass(frozen=True)
class Followup:
    """A page whose body lives somewhere else, discovered only after fetching it.

    Enumeration is closed over what the site *declares*, and this is the one real
    hole in that: a page can transclude its content from a subpage that belongs to
    no seed set. Seen in practice: pages whose entire text is
    elsewhere. Without this hook they parse to zero records and land in guard G3
    as an unexplained failure — the guard catches it, but nothing fixes it.

    `discover` sees one fetched page and returns extra titles to fetch, which are
    registered under `seed` so later stages can find them.
    """

    of_seed: str
    seed: str
    discover: Callable[[str, str], Iterable[str]]
    label: str = ""


@dataclass(frozen=True)
class Route:
    """Dispatch rule: which parser handles which pages.

    Matching is by seed set first because seed membership is *defined* by the
    site, whereas title patterns are guessed. `title` / `title_prefix` narrow
    within a seed set for hand-picked index pages, where each page genuinely
    needs its own reader.
    """

    seed: str
    parser: PageParser
    title: str | None = None
    title_prefix: str | None = None
    label: str = ""
    #: Least share of a page's visible letters (`Cleaner.visible`) its records must
    #: carry, or guard G3 reports the page with its ratio. 0 disables the check. Set
    #: per route because what a page may legitimately leave out (gameplay tables,
    #: real-world commentary, other languages) differs by layout.
    min_yield: float = 0.0
    #: The page yields names (aliases, glossary terms) and no units. It is still a source of
    #: the corpus, so attribution lists it.
    names: bool = False

    def matches(self, seed: str, title: str) -> bool:
        if seed != self.seed:
            return False
        if self.title is not None:
            return title == self.title
        if self.title_prefix is not None:
            return title.startswith(self.title_prefix)
        return True

    @property
    def specificity(self) -> int:
        """Exact title beats prefix beats bare seed, so route order is not load-bearing."""
        if self.title is not None:
            return 2
        if self.title_prefix is not None:
            return 1
        return 0


# --------------------------------------------------------------------------- #
# Inline markup
# --------------------------------------------------------------------------- #


@dataclass(frozen=True)
class ContentSpec:
    """A template that *carries body text* rather than decorating it.

    Falling back to "keep the last positional parameter" — the right default for
    decoration templates — silently destroys these, and the material they carry is
    typically among the most valuable in a corpus.

    `prefix` parameters are joined and prepended (see `InlineRules.qualifier_sep`): a
    summary is far more retrievable with its qualifier attached than without.
    """

    positional: tuple[int, ...] = ()
    named: tuple[str, ...] = ()
    prefix: tuple[int, ...] = ()


@dataclass(frozen=True)
class InlineRules:
    """A closed conversion table for inline markup, plus the promise to complain.

    The table cannot be complete — a live wiki grows templates. What makes it
    safe is that anything outside it is *reported* (guard G2) rather than guessed
    at quietly. Every entry below was added in response to a warning, not in
    anticipation of one.
    """

    #: Remove entirely, contents and all: real-world sourcing notes, wiki
    #: meta-apparatus, media, navigation.
    drop: frozenset[str] = frozenset()
    #: Replace with one positional parameter's text. -1 = last, 0 = first.
    text_param: Mapping[str, int] = field(default_factory=dict)
    #: Replace with assembled body text (see ContentSpec).
    content: Mapping[str, ContentSpec] = field(default_factory=dict)
    #: Replace with a fixed string, e.g. the player-name macro. A callable receives the
    #: template's named parameters and returns the replacement, for a template whose
    #: rendering depends on them (an optional prefix, say).
    literal: Mapping[str, str | Callable[[Mapping[str, str]], str]] = field(
        default_factory=dict)
    #: Plain-text substitutions applied after the template pass: engine-level macros
    #: that are not templates at all, so no template rule can reach them.
    macros: tuple[tuple[Any, str], ...] = ()
    #: Section headings whose subtree is dropped wherever it appears.
    drop_sections: frozenset[str] = frozenset()
    #: Page-title prefixes that are wiki meta-space rather than world content.
    meta_pages: tuple[str, ...] = ()
    #: Namespace prefixes whose `[[Prefix:…]]` links are organisation, not text, and are
    #: removed whole. Sites localise namespace names; a pack adds its own spellings.
    link_namespaces: tuple[str, ...] = ("Category", "File", "Image")
    #: Regex for the shape of an engine-level macro (see `macros`). Anything still
    #: matching after substitution is reported as unknown. Empty disables the check.
    macro_shape: str = ""
    #: Extra tag names stripped (tags only, contents kept), beyond the generic HTML set.
    strip_tags: tuple[str, ...] = ()
    #: CSS class of a tab pane `<div id="name" class="…">`, if the site uses tabs.
    tab_class: str = ""
    #: Heading path given to prose that precedes the first heading.
    lead_section: str = "lead"
    #: Joins a content template's qualifier to its body; also joins a definition-list term
    #: to its definition.
    qualifier_sep: str = ": "
    #: Joins the several definitions of one term of a definition list.
    list_sep: str = ", "
    #: Regular-expression character class of the corpus language's letters, for
    #: measuring yield (`Cleaner.visible`). Empty counts every letter, which on a page
    #: carrying other languages or file names measures the wrong thing.
    letters: str = ""


# --------------------------------------------------------------------------- #
# Identity
# --------------------------------------------------------------------------- #


@dataclass(frozen=True)
class IdentityEvidence:
    """Facts about the corpus a pack may weigh when deciding which pages leave the roster."""

    #: Speaker label -> number of lines spoken under it.
    spoken: Mapping[str, int] = field(default_factory=dict)
    #: Redirect alias -> target page.
    redirects: Mapping[str, str] = field(default_factory=dict)


@dataclass(frozen=True)
class IdentityRules:
    """How page identity maps to person identity.

    A page is not a person. Handling that is the pack's job because the *signal*
    is site-specific (which template declares the relation), while the *model*
    (Person owning ordered Forms) is the engine's.

    `resolve` must only use signals the site declares explicitly. Inferred
    identity — name similarity, edit distance, shared prefixes — is forbidden by
    contract, not by taste: an inferred join has no authoritative source to
    reconcile against, so a wrong one is undetectable forever.
    """

    #: (page title -> wikitext, roster titles) -> {page: (canonical, form_kind)}
    resolve: Callable[[Mapping[str, str], frozenset[str]], Mapping[str, tuple[str, str]]]
    #: Ordering hint for a person's forms; lower sorts first. Form kinds other than
    #: `canonical` are opaque strings the pack chooses; the framework never interprets them.
    form_order: Mapping[str, int] = field(default_factory=dict)
    #: Which facet holds the name a reader should see, when it differs from the page
    #: title. Empty means the title is the display name.
    #:
    #: The engine cannot know this key: what a person is *called* is a site's editorial
    #: convention, and the field naming it is written in the site's language. Falling
    #: back to the page title is always correct, just sometimes less specific.
    display_facet: str = ""
    #: Roster pages that are not people in their own right (a game-mode copy of a character,
    #: a placeholder class) and leave the roster after resolution, with every form that
    #: resolved to them. `(pages, roster titles, evidence) -> titles`. A page the story
    #: gives lines to is a person even when the site files it as a mode copy, which is why
    #: the evidence is passed in rather than judged from the page alone.
    excluded: Callable[
        [Mapping[str, str], frozenset[str], IdentityEvidence], Collection[str]] | None = None
    #: Wikitext of a roster page -> the key its portrait id carries in story scripts, or
    #: None. The story reader derives the same key from each script's portrait names, so a
    #: speaker label that is not a page title can still be traced to a person.
    portrait_key: Callable[[str], str | None] | None = None
    #: A looser form of a portrait key (the key with its less reliable part dropped), used
    #: only for labels that are not page titles when the exact key matches no page: a script
    #: and a page can spell the same portrait id differently.
    portrait_loose: Callable[[str], str | None] | None = None


@dataclass(frozen=True)
class PersonSource:
    """What a person's own dossier pages say, merged over their forms, canonical first.

    The single input every roster hook receives. Merged rather than per page because the
    hooks answer questions about the person (when is her birthday, where is she from), and
    a second form's page usually repeats or fills in the first.
    """

    person_id: str
    facets: Mapping[str, str] = field(default_factory=dict)
    sections: tuple[Mapping[str, str], ...] = ()
    items: Mapping[str, Any] = field(default_factory=dict)
    #: Each form's own facets, canonical first: for a hook that must look past a merged
    #: value the canonical page leaves unsaid.
    forms: tuple[Mapping[str, str], ...] = ()


def _no_birthday(_person: PersonSource) -> str | None:
    return None


def _no_terms(_person: PersonSource) -> Iterable[str]:
    return ()


def _no_faction(_person: PersonSource) -> str:
    return ""


def _first_line(person: PersonSource) -> str:
    for section in person.sections:
        text = str(section.get("text", "")).strip()
        if text:
            return text.splitlines()[0].strip()
    return ""


@dataclass(frozen=True)
class RosterRules:
    """Per-person static fields the builder derives from dossier material.

    Each is a question only the pack can answer, because the answer is written in the
    site's vocabulary: which field holds a birthday and how it is spelled, which facets
    name a person's domain, what counts as their affiliation. The defaults answer
    "nothing known", which is always a correct answer, just an uninformative one.
    """

    #: `MM-DD`, or None when the source gives none or withholds it.
    birthday: Callable[[PersonSource], str | None] = _no_birthday
    #: Terms that place an encyclopaedia hit inside this person's domain (the topical
    #: part of knowledge scope).
    topic_terms: Callable[[PersonSource], Iterable[str]] = _no_terms
    #: Affiliation used to spread the first-run recommendations; empty means unknown.
    faction: Callable[[PersonSource], str] = _no_faction
    #: One line from the person's material that says who they are, shown beside a
    #: first-run recommendation. Must be quoted from the material, never composed.
    reason: Callable[[PersonSource], str] = _first_line


@dataclass(frozen=True)
class FindingNote:
    """Why a low-severity guard finding is expected, stated once, by a person.

    A low finding nobody has explained is a high finding nobody has noticed yet, so the
    report counts the ones no note explains (`guards.unattributed`). `pattern` is a regular
    expression searched in the finding's detail; `reason` is what a reviewer concluded.
    """

    guard: str
    pattern: str
    reason: str
    #: Optional regular expression the finding's page must match (full match), for a
    #: judgement about particular pages rather than a kind of finding.
    page: str = ""

    def explains(self, guard: str, detail: str, page: str | None = None) -> bool:
        if guard != self.guard or re.search(self.pattern, detail) is None:
            return False
        return not self.page or re.fullmatch(self.page, page or "") is not None


# --------------------------------------------------------------------------- #
# Chunking
# --------------------------------------------------------------------------- #


@dataclass(frozen=True)
class ChunkTemplate:
    """One retrieval-unit shape.

    Typed units are not just tidiness: prose, dialogue scripts, attribute tables and
    index tables differ widely in semantic density, and pooling them into one vector
    space degrades queries on both sides. The type label rides along on every chunk so
    the index can calibrate scores per type and report metrics per bucket.

    `shape` names the builder that constructs the units (`lore`, `dialogue`, `voice`,
    `profile`, `letter`); it defaults to `name`. The folio records the mapping, so
    anything reading units by shape asks the corpus rather than assuming a name.
    """

    name: str
    #: Which record kinds feed this template.
    sources: tuple[str, ...]
    #: Soft character budget. Chunks over it are split at a natural boundary.
    max_chars: int = 900
    #: Sequence templates only: target unit length in records, and the hard cap
    #: while seeking a natural boundary.
    target: int = 0
    max_span: int = 0
    #: Absorb a trailing stub shorter than `target // 2` into the previous unit,
    #: rather than emitting a fragment that embeds as noise.
    absorb_tail: bool = True
    #: Sequence templates only: a unit ends before a scene change only once it holds this
    #: many characters as well as half its records; six short lines are not a scene.
    cut_min_chars: int = 0
    shape: str = ""

    @property
    def builder(self) -> str:
        return self.shape or self.name


@dataclass(frozen=True)
class ChunkPolicy:
    templates: tuple[ChunkTemplate, ...]
    #: Header line prepended to a chunk's embedded text, per template. Retrieval
    #: quality depends on the unit carrying its own context; a bare dialogue
    #: window with no scene or speaker is close to unsearchable.
    headers: Mapping[str, str] = field(default_factory=dict)
    #: Words the renderer needs and cannot invent.
    #:
    #: Chunk bodies are not raw records: a subtitle needs marking as a subtitle, a
    #: branch point needs naming whoever is choosing, a scene with no group needs a
    #: word for "story". Each of those is a *word*, in the site's language, chosen for
    #: the fiction — so the framework cannot supply it, for the same reason it cannot
    #: supply a header format.
    #:
    #: Missing keys fall back to `LABELS`, which is deliberately English and generic:
    #: an unconfigured pack should produce something legible and obviously unlocalised,
    #: not a word in some language that happens to be baked into a mechanism repository.
    labels: Mapping[str, str] = field(default_factory=dict)
    #: Record values the renderer has to *recognise*, as opposed to emit.
    #:
    #: Separate from `labels` because the direction is opposite: a label is output text,
    #: whereas these are the strings a pack's own parsers wrote into the archive. Reusing
    #: one mapping for both would tie "what we call a subtitle" to "what the parser calls
    #: one", and those are free to differ.
    kinds: Mapping[str, str] = field(default_factory=dict)
    #: Where an over-long unit may be cut, most preferred first. Punctuation is a property
    #: of the corpus language, so the defaults are ASCII and a pack supplies its own.
    breaks: tuple[str, ...] = ("\n\n", "\n", ". ", "! ", "? ", "; ", ", ", " ")
    #: Punctuation the renderer writes between parts of a unit; keys as in `SEPARATORS`.
    separators: Mapping[str, str] = field(default_factory=dict)
    #: Regex for the part of a scene's page title that only splits one story across
    #: pages (a "before battle" or "after battle" page). Dropped from the header only:
    #: the page, citation and span keep the full title.
    page_part: str = ""
    #: `(regex, replacement)` pairs applied to a scene's page title after `page_part` for its
    #: header name: a variant page becomes a named variant, a record filed by a path gets
    #: a plain name when the source gives it no title of its own.
    scene_rewrites: tuple[tuple[str, str], ...] = ()
    #: `(regex, replacement)` pairs rewriting a voice line's title (or its trigger's words) as
    #: it appears in a header: the source names its slots in the words of the game's own
    #: menus, which no one in the fiction says. The first pattern that matches wins; text no
    #: pattern matches is kept. An empty replacement leaves the slot nameless (the `voice`
    #: label stands in).
    voice_words: tuple[tuple[str, str], ...] = ()
    #: Trigger keys or titles whose lines make no unit: a slot that carries the work's own name.
    voice_skip: tuple[str, ...] = ()
    #: Titles of dossier sections that are the work's mechanics (stat ratings), not prose
    #: about the person; they make no unit.
    section_skip: tuple[str, ...] = ()
    #: The same rewriting for the names of dossier sections and items in a header.
    section_words: tuple[tuple[str, str], ...] = ()
    #: Pages of a lore template whose header names the page by the last segment of its
    #: title, as `(regex, replacement)` pairs: the first that matches rewrites the title.
    #: What the wiki calls the page (a namespace, a section of the site) is not a topic.
    lore_pages: tuple[tuple[str, str], ...] = ()
    #: Regexes for heading-path segments a header leaves out: letter buckets, bare numbers,
    #: template names. They place an entry on the wiki's page, not in the world.
    lore_path_drop: tuple[str, ...] = ()
    #: `(page regex, depth)`: how a lore page's records neighbour each other. Records of a
    #: page are one run by default, so a hit widens to the entries beside it. Pages that are
    #: lists (entries in alphabetical order, tips) have no such order: depth 0 gives every
    #: record a run of its own. A page that tells several things in turn gets depth `n`: the
    #: records sharing their first `n` headings are one run.
    lore_spans: tuple[tuple[str, int], ...] = ()
    #: Regexes over a lore page's title with a named group `subject`: the page is about the
    #: person it names, so every record on it is that person's own material (when the name
    #: is a roster page or a unique redirect or real-name alias; no other inference).
    lore_subject_pages: tuple[str, ...] = ()
    #: Regexes over a lore page's title for pages that list one entry per person, headed by
    #: the person's name: a record's subject is the last segment of its heading path.
    lore_leaf_pages: tuple[str, ...] = ()
    #: Regexes no header may match: words of the work's interface. A match is a failure of
    #: the rules above, found on the units that shipped.
    header_taboo: tuple[str, ...] = ()
    #: Identity-card fields left out of the card text: attributes of the work's mechanics
    #: rather than of the person. They stay on the person's facets for display.
    card_omit: tuple[str, ...] = ()
    #: `(section title, section text, fields shown on the person's card) -> remainder`: for a
    #: dossier section that restates the card field by field, the text left once the fields
    #: the card already shows are taken out ("" when nothing is left); None for any other
    #: section. A remainder is the section's own unit, so a fact is stated once.
    card_restated: Callable[[str, str, Mapping[str, str]], str | None] | None = None
    #: Speaker labels that stand for someone not named yet. They belong to nobody: the
    #: same label is a different person each time, and a portrait only shows who was on screen.
    generic_speakers: tuple[str, ...] = ()
    #: Speaker label -> page title of the person it stands for, settled by reading the
    #: story where the site gives no name and the portraits are too few to tell (a person
    #: who wakes in another's body and speaks under that name with a question mark). Wins
    #: over every inferred table; a page-title label still wins over it.
    speaker_persons: Mapping[str, str] = field(default_factory=dict)
    #: Regex over a scene id with a named group `owner` for scenes that belong to one
    #: person (a record of their own); the owner missing from their own scene is a failure
    #: of attribution, not a fact about the story. Empty disables the check.
    owner_scene: str = ""
    #: A dossier item whose identical text appears on at least this many persons is a
    #: stock text of the work, not theirs: stored once, owned by nobody. 0 turns it off.
    shared_min: int = 0

    def lore_subject(self, page: str, path: tuple[str, ...]) -> str | None:
        """The name a lore record is about, if the page declares one."""
        for rx in self.lore_subject_pages:
            if m := re.search(rx, page):
                return m.group("subject")
        if path and any(re.search(rx, page) for rx in self.lore_leaf_pages):
            return path[-1]
        return None

    def label(self, key: str) -> str:
        return self.labels.get(key) or LABELS[key]

    def kind(self, key: str) -> str:
        return self.kinds.get(key) or KINDS[key]

    def sep(self, key: str) -> str:
        return self.separators.get(key) or SEPARATORS[key]

    def mark(self, word: str) -> str:
        """An inline marker such as a caption tag, rendered with the pack's brackets."""
        return self.sep("mark").format(word)

    def scene_name(self, page: str) -> str:
        """A scene's page title as a header shows it, without its page-part suffix."""
        name = re.sub(self.page_part, "", page).strip() or page if self.page_part else page
        for pattern, replacement in self.scene_rewrites:
            name = re.sub(pattern, replacement, name)
        return name

    @staticmethod
    def _reworded(rules: tuple[tuple[str, str], ...], text: str) -> str:
        for pattern, replacement in rules:
            if re.search(pattern, text):
                return re.sub(pattern, replacement, text).strip()
        return text

    def voice_name(self, title: str) -> str:
        """What a header calls a voice line: its title reworded, else the `voice` label.
        The trigger key is never used: the engine's word is no help to retrieval, and a
        model may say it aloud."""
        return self._reworded(self.voice_words, title) or self.label("voice")

    def lore_crumbs(self, page: str, path: tuple[str, ...]) -> list[str]:
        """A lore unit's header parts: its topic, then the headings below it, in-world only."""
        top = self._reworded(self.lore_pages, page)
        drop = re.compile("|".join(self.lore_path_drop)) if self.lore_path_drop else None
        out = [top] if top else []
        for seg in path:
            if drop is not None and drop.search(seg):
                continue
            if seg and (not out or out[-1] != seg):
                out.append(seg)
        return out

    def lore_run(self, page: str, path: tuple[str, ...], seq: int) -> str:
        """The run a lore record belongs to (the `span_of` of its unit)."""
        for pattern, depth in self.lore_spans:
            if re.search(pattern, page):
                return f"{page}#{seq}" if depth == 0 else f"{page}#{'/'.join(path[:depth])}"
        return page

    def section_name(self, name: str) -> str:
        """A dossier section or item as a header names it."""
        return self._reworded(self.section_words, name)

    def shaped(self, shape: str) -> tuple[str, ...]:
        """Names of the templates built by one builder."""
        return tuple(t.name for t in self.templates if t.builder == shape)


#: Fallbacks for `ChunkPolicy.labels`. The key set is the contract; the values are
#: placeholders a pack is expected to replace.
LABELS: Mapping[str, str] = {
    "subtitle": "subtitle",      # marks a caption line inside a dialogue unit
    "options": "possible replies",  # marks the player's branch options in a dialogue unit
    "reply": "the player said",  # marks a choice with one option: the line is certain
    "story": "story",            # a scene whose group and type are both absent
    "voice": "voice",            # a voice line with no title and no known trigger
    "letter": "letter",          # a letter with no title
    "unsigned": "(unsigned)",    # a letter with no sender
    "card": "identity card",     # the merged-fields unit of a person's dossier
    "other_forms": "other forms",  # label for the list of a person's other pages
    "source": "source",          # provenance line appended to a lore unit
    "shared": "shared",          # header owner of a stock text that belongs to no one
    "branch": "if the player chose",  # opens a stretch that follows one reply of a choice
    "merge": "story continues",       # closes it: the lines after are on every path
}

#: Fallbacks for `ChunkPolicy.kinds`. A pack whose parsers use different strings must
#: say so, or these branches quietly never fire — which is why they are named here
#: rather than inlined at the comparison.
KINDS: Mapping[str, str] = {
    "speech": "speech",      # `lines.kind` for a line spoken by a named speaker
    "subtitle": "subtitle",  # `lines.kind` for a caption rather than a spoken line
    "memoir": "memoir",      # the dossier item key whose `intro` is worth a unit
}

#: Fallbacks for `ChunkPolicy.separators`.
SEPARATORS: Mapping[str, str] = {
    "label": ": ",     # between a label (speaker, field name) and its text
    "list": ", ",      # between items of an inline list
    "mark": "[{}] ",   # around an inline marker word; `{}` is the word
    "form": " ({})",   # a person's name followed by the name of one of their forms
    "quote": '"{}"',   # quotes around a reply the player could choose
}


# --------------------------------------------------------------------------- #
# The pack itself
# --------------------------------------------------------------------------- #


@dataclass(frozen=True)
class CoverageRow:
    """One line of the coverage report: a section of the source, and what we did with it.

    The report exists to make the *excluded* half legible. A report that lists only what
    was taken cannot answer "did we miss something", which is the only question anyone
    actually asks of it — so every exclusion carries its reason, and the reasons are
    reviewable by someone who has never read the code.

    `measure` is how to count it: a seed key, or a SQL scalar. Left empty for sections we
    do not archive, which is how the report stays honest about the difference between
    "zero" and "not applicable".
    """

    section: str
    disposition: str  # archived | partial | excluded
    reason: str
    measure: str | None = None


@dataclass(frozen=True)
class FigureSpec:
    """One quantity a document is allowed to cite.

    Packs own this because *which* quantities are load-bearing depends on what the corpus
    is. The framework only knows how to read a key out of a manifest, run a named derived
    query, compare against a target, and report. It is told nothing about what the
    numbers mean.
    """

    key: str
    #: Where the value comes from: `manifest:<field>`, `folio:<field>` or `derived:<name>`.
    source: str
    note: str = ""
    #: Optional sub-key: a member of a mapping-valued manifest field (e.g. a template
    #: name), or the parameter of a derived figure (e.g. a threshold, a form kind).
    member: str | None = None
    #: Optional acceptance condition, `<op> <number>` with op one of `< <= > >= == !=`.
    #: Evaluated against the measured value and shown as pass or fail in the report.
    target: str = ""


@dataclass(frozen=True)
class DocAudit:
    """How `report figures --check` reads a document tree. All of it is house style.

    `id_prefixes` are the letters of cross-reference ids (`X12`) a document set uses; every
    one referenced must be defined somewhere in the tree. `planned_keys` are figure keys a
    document may cite before anything computes them (`*` matches one segment); any other
    backticked key under the root of a computed figure is reported as unknown.
    """

    id_prefixes: tuple[str, ...] = ()
    planned_keys: tuple[str, ...] = ()


@dataclass(frozen=True)
class Holiday:
    """A day the corpus marks (folio manifest `holidays`, optional). The pack lists real
    dates for the years it covers; the engine never works out a lunar date."""

    #: `YYYY-MM-DD`, the local date.
    date: str
    name: str
    #: At most a clause on what the day is.
    note: str = ""
    #: Also announced the day before.
    major: bool = False

    def as_json(self) -> dict[str, object]:
        out: dict[str, object] = {"date": self.date, "name": self.name}
        if self.note:
            out["note"] = self.note
        if self.major:
            out["major"] = True
        return out


@dataclass(frozen=True)
class Publication:
    """Who made a published corpus and how to reach them. Declared once; the notice files
    and the folio's `credits` read it."""

    issue_url: str = ""
    contact_email: str = ""
    #: Who built the corpus, as it should be credited.
    credit_by: str = ""
    #: Where that person can be found (their own page, not the project's).
    credit_url: str = ""
    #: The project the corpus was built with (its source and its issues).
    project_url: str = host.PROJECT_URL
    #: The terms the project's own part of the corpus is released under.
    licence: str = ""

    def credits(self) -> dict[str, str]:
        """The folio's `credits`: only the fields that are set."""
        return {k: v for k, v in (("by", self.credit_by), ("url", self.credit_url),
                                  ("project", self.project_url), ("licence", self.licence)) if v}


@dataclass(frozen=True)
class WikiConfig:
    api: str
    #: Sent in User-Agent. A contactable maintainer is the minimum courtesy owed
    #: to a volunteer-run site we are about to make thousands of requests to.
    contact: str
    #: Human-readable page URL, `{page}` substituted. Stored in the folio so a reader
    #: can offer "see the original" without the framework knowing any site.
    source_url: str = ""
    #: Page-history URL, `{page}` substituted. Attribution for collectively edited pages
    #: points here rather than at a single revision, because a page history is what
    #: actually credits every contributor.
    history_url: str = ""
    #: One exact revision, `{revid}` substituted.
    revision_url: str = ""
    #: Where a person's avatar image lives, `{page}` substituted with the person's page
    #: title (spaces as underscores). Stored in the folio like the other patterns; empty
    #: means no avatars. MediaWiki upload hosts keep a file under a path built from the md5
    #: of its name, so `{md5_1}` and `{md5_2}` stand for the first one and two hex digits
    #: of that hash, taken over the last path segment after `{page}` is filled in, e.g.
    #: `https://media.example/{md5_1}/{md5_2}/avatar_{page}.png`. The engine percent-encodes
    #: the segment, so write it unencoded.
    avatar_url: str = ""
    #: The player's own default picture: a full URL in the same form as `avatar_url`
    #: (the hash placeholders work, there is no `{page}`). Empty means the player has none.
    #: Stored in the folio as `player_avatar_url`.
    player_avatar_url: str = ""
    #: The host's picture: a full URL in the same form as `player_avatar_url`. Empty means
    #: the host keeps a plain letter. Stored in the folio as `host_avatar_url`.
    host_avatar_url: str = ""
    rate: float = 8.0
    #: Namespaces whose changes can matter for incremental update.
    watch_namespaces: tuple[int, ...] = (0,)


@dataclass(frozen=True)
class Pack:
    name: str
    #: The pack's own release, `major.minor.patch`; stamped into the folio as `pack_version`.
    version: str
    wiki: WikiConfig
    seeds: tuple[SeedSet, ...]
    routes: tuple[Route, ...]
    followups: tuple[Followup, ...]
    inline: InlineRules
    identity: IdentityRules
    chunking: ChunkPolicy
    #: Structured tables (the Cargo extension) to pull once during `scope`: table -> field spec.
    tables: Mapping[str, str] = field(default_factory=dict)
    #: Every user-facing string and in-world name the client renders, keyed like the
    #: client's i18n keys (folio manifest `wording`). Missing keys fall back to the
    #: client's neutral defaults.
    wording: Mapping[str, str] = field(default_factory=dict)
    #: (open, close) wrapping a reply line that describes action rather than speech
    #: (folio manifest `scene_marker`). The engine renders such lines apart from speech.
    scene_marker: tuple[str, str] = ("*", "*")
    #: In-world year = local year minus this (folio manifest `clock.year_offset`). Month
    #: and day are the local ones; the fiction's calendar is the pack's to state.
    year_offset: int = 0
    #: Days the context line may mention (folio manifest `holidays`, written only when
    #: non-empty). A corpus without them has no holidays.
    holidays: tuple[Holiday, ...] = ()
    #: Per-person static fields derived from dossier material. See `RosterRules`.
    roster: RosterRules = field(default_factory=RosterRules)
    #: Reviewed explanations for expected low-severity findings. See `FindingNote`.
    finding_notes: tuple[FindingNote, ...] = ()
    #: How the corpus writes the user's name wherever the source addresses the reader
    #: (folio manifest `user_placeholder`). Stored as is; the runtime substitutes it when
    #: it assembles text, never the builder.
    user_placeholder: str = "{user}"
    #: The source's own table of contents, annotated with what we took and why not.
    coverage: tuple[CoverageRow, ...] = ()
    #: page title -> alias kind, for pages whose entire output is dictionary entries
    #: rather than corpus records. Without this a working parser reports "produced
    #: nothing", because aliases carry no source page of their own.
    alias_pages: Mapping[str, str] = field(default_factory=dict)
    #: Quantities documents may cite. See `FigureSpec`.
    figures: tuple[FigureSpec, ...] = ()
    audit: DocAudit = field(default_factory=DocAudit)
    publication: Publication = field(default_factory=Publication)
    #: Human-facing text for every generated file, keyed as in `text.TEXT`. Missing keys
    #: fall back to the framework's neutral English.
    text: Mapping[str, str] = field(default_factory=dict)
    #: Query-side stopwords, written into the folio manifest for the engine. Which words
    #: carry no retrieval signal is a property of the corpus language.
    stopwords: tuple[str, ...] = ()
    #: Reference tokenizer for the `tokens.*` figures: `hf:<repo id>`, a `tokenizer.json`
    #: path relative to the pack directory, or a `tiktoken` encoding name. Empty disables them.
    tokenizer: str = ""

    def say(self, key: str, **fields: object) -> str:
        """Pack wording for `key`, else the framework default, formatted with `fields`."""
        template = self.text.get(key)
        if template is None:
            template = TEXT[key]
        return template.format(**fields) if fields else template

    @property
    def fetch_seeds(self) -> tuple[str, ...]:
        return tuple(s.key for s in self.seeds if s.fetch)

    @property
    def discovered_seeds(self) -> tuple[str, ...]:
        return tuple(s.key for s in self.seeds if s.discovered)

    @property
    def corpus_seeds(self) -> tuple[str, ...]:
        return tuple(s.key for s in self.seeds if s.fetch and s.corpus)

    @property
    def roster_seeds(self) -> tuple[str, ...]:
        return tuple(s.key for s in self.seeds if s.roster)

    def alias_seeds(self, kind: str) -> tuple[str, ...]:
        return tuple(s.key for s in self.seeds if s.alias_kind == kind)

    @property
    def seed_labels(self) -> dict[str, str]:
        return {s.key: s.source for s in self.seeds}

    def route_for(self, seed: str, title: str) -> Route | None:
        best: Route | None = None
        for r in self.routes:
            if r.matches(seed, title) and (best is None or r.specificity > best.specificity):
                best = r
        return best


# --------------------------------------------------------------------------- #
# Loading
# --------------------------------------------------------------------------- #

_SEARCH: Sequence[str] = ("packs.{name}", host.PACK_NAMESPACE + ".{name}", "{name}")


def pack_dir(name: str) -> Path:
    """Directory holding `packs.<name>`, for assets that sit next to the rules.

    Kept off `Pack` deliberately. `Pack` is declarative rules; giving it a filesystem
    path would make it describe where it was loaded from as well as what it says, and
    the rules are meant to be readable without reference to a checkout layout.

    What lives here is anything the code *reads* but a person *writes*: the attribution
    and notice templates, parser fixtures. That is the dividing line — a template is
    prose, but prose a generator consumes is an input to code, so it ships with the code
    rather than with prose documentation.
    """
    for pattern in _SEARCH:
        try:
            mod = importlib.import_module(pattern.format(name=name))
        except ModuleNotFoundError:
            continue
        spec = getattr(mod, "__file__", None)
        if spec:
            return Path(spec).parent
    raise ModuleNotFoundError(f"no pack named {name!r}")


def load_pack(name: str) -> Pack:
    """Import `packs.<name>` and return its module-level `PACK`.

    Import by convention rather than entry points: entry points require the pack
    to be an installed distribution, which forbids the thing packs are for —
    keeping one in a directory next to the engine and editing it.
    """
    tried: list[str] = []
    for pattern in _SEARCH:
        module = pattern.format(name=name)
        tried.append(module)
        try:
            mod = importlib.import_module(module)
        except ModuleNotFoundError as exc:
            if exc.name not in {module, module.split(".")[0]}:
                raise  # a real import error inside the pack; do not mask it
            continue
        pack = getattr(mod, "PACK", None)
        if not isinstance(pack, Pack):
            raise TypeError(f"{module} defines no module-level PACK: Pack")
        return pack
    raise ModuleNotFoundError(f"no pack named {name!r} (tried: {', '.join(tried)})")
