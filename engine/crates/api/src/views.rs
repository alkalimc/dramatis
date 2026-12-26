//! Read-side shapes the screens render, and the few request shapes commands take.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use specta::Type;

use crate::endpoints::{Profile, Role, Roles};
use crate::types::{
    Author, ChannelId, Citation, Confidence, FactId, MediaFile, MessageId, Mode, PersonId,
    PersonRef, Target, Tier, Timestamp,
};

// ---- app ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct AppStatus {
    pub form: AppForm,
    pub corpus: CorpusState,
    /// The first-run questions (name, birthday, bio, all optional) have not been seen on
    /// this save: show them.
    pub needs_setup: bool,
    /// The open save is encrypted and not unlocked: only `unlock` (or switching to another
    /// save) works until then.
    pub locked: bool,
    /// The open save's file was replaced, renamed, deleted or encrypted by another window
    /// or process, so this one stopped using it: only `switch_save` to the same name
    /// (reopen) or another save works until then.
    pub changed_elsewhere: bool,
    /// The save this process has open. `None`: none (first run, the last one is gone, or
    /// the user logged out), so the save picker shows.
    pub save: Option<String>,
    /// The save recorded as the last one used when it no longer exists (renamed or deleted
    /// elsewhere), so the picker can say so.
    pub missing_save: Option<String>,
    /// The home directory, where endpoints, parameters and the corpus link live.
    pub home_dir: String,
    /// The folder the saves are files in.
    pub saves_dir: String,
}

/// Who made the app and which build this is, from the build itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct AppInfo {
    pub version: String,
    pub author: String,
    /// The author's own page.
    pub author_url: Option<String>,
    pub repository: String,
    pub license: String,
    /// Who built the open corpus, when it says so.
    pub corpus_credits: Option<CorpusCredits>,
    /// The open corpus's pack release, when it gives one.
    pub corpus_version: Option<String>,
}

/// A corpus's credit line, from its manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct CorpusCredits {
    pub by: Option<String>,
    /// The person's own page: an https address, or nothing.
    pub url: Option<String>,
    /// The project's page when it is not this app's: an https address, or nothing.
    pub project: Option<String>,
    pub licence: Option<String>,
}

impl AppInfo {
    pub fn current() -> Self {
        // Cargo's `authors` entry reads `name (page)`.
        let raw = env!("CARGO_PKG_AUTHORS");
        let (author, author_url) = match raw.split_once(" (") {
            Some((name, rest)) => (name, rest.strip_suffix(')')),
            None => (raw, None),
        };
        Self {
            version: crate::VERSION.into(),
            author: author.into(),
            author_url: author_url.map(Into::into),
            repository: crate::REPOSITORY.into(),
            license: env!("CARGO_PKG_LICENSE").into(),
            corpus_credits: None,
            corpus_version: None,
        }
    }
}

/// What the last check for a newer release found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct UpdateStatus {
    pub current: String,
    /// The newest release's version; `None` before the first successful check.
    pub latest: Option<String>,
    /// Its release page.
    pub url: Option<String>,
    /// `latest` is higher than `current`.
    pub newer: bool,
    pub checked_at: Option<Timestamp>,
    /// Whether the app checks by itself, at most once a day.
    pub auto: bool,
    /// Whether the user has answered the question about checking by themselves.
    pub asked: bool,
}

/// Stable codes let each client render its own wording, with a fallback for new codes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PluginIssue {
    pub code: String,
    pub subject: String,
    pub required: String,
    pub actual: Option<String>,
}

/// A client interaction can only target an existing card or the current audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PluginInput {
    pub kind: String,
    pub id: String,
}

/// Declarative presentation. No scripts, raw HTML or external asset URLs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PluginCard {
    pub id: String,
    pub plugin: String,
    pub slot: String,
    pub channel: Option<String>,
    pub anchor: Option<String>,
    pub title: String,
    pub text: String,
    pub image: Option<String>,
    pub action: Option<String>,
    pub visibility: Option<String>,
}

/// One plugin folder, as the settings list shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct PluginInfo {
    /// The folder's name, which is the plugin's.
    pub name: String,
    pub version: String,
    pub description: String,
    /// Hook names declared by the plugin.
    pub hooks: Vec<String>,
    /// The tools it adds, by the names the model sees.
    pub tools: Vec<String>,
    pub enabled: bool,
    /// An unmet dependency for this corpus or app. The stored switch is unchanged.
    pub inactive: Option<PluginIssue>,
    pub requested: Vec<String>,
    pub granted: Vec<String>,
    /// Why the manifest cannot be used; such a plugin cannot be turned on.
    pub problem: Option<String>,
    /// The last failure of a running plugin, or that it was stopped after repeated ones.
    pub status: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum AppForm {
    /// No chat endpoint, or no network: roster and search only.
    Library,
    /// Host channel and the waiting panel.
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum CorpusState {
    Missing,
    Loaded {
        name: String,
    },
    /// Refused: unknown format version. The user needs a newer app.
    UnsupportedVersion {
        format_version: u32,
    },
    /// Refused: the corpus requires a reader feature this build lacks.
    MissingRequirement {
        requirement: String,
    },
    /// Refused: a required part is absent (a table, a column, the format version). `part`
    /// names it, e.g. `chunks_fts` or `chunks.page`.
    Incomplete {
        part: String,
    },
}

/// Which words the interface speaks. The person's choice, kept in the home, so the app and
/// the terminal agree. Model-facing text is not affected: characters keep speaking the
/// corpus's language.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum InterfaceLanguage {
    /// The corpus's own wording (its language).
    #[default]
    Corpus,
    /// The built-in English defaults; only the corpus's names and its model-facing text stay.
    English,
}

/// Where the app keeps its files (the home directory) and where that came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct HomeLocation {
    /// The folder in use now.
    pub path: String,
    /// `~/.sermo` spelled out, to offer a way back.
    pub default_path: String,
    pub source: HomeSource,
    /// The folder the user chose that could not be used, when that is why `path` is the
    /// default.
    pub unavailable: Option<String>,
    /// Whether the app can change it (not when `$SERMO_HOME` or `--home` fixes it).
    pub can_change: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum HomeSource {
    Default,
    Chosen,
    /// Fixed from outside the app.
    Fixed,
}

/// What happens to the files already kept when the home moves. The old folder is never
/// deleted either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum HomeData {
    /// Copy saves, endpoints, settings, pictures and the corpus to the new folder first.
    /// The new folder must hold none of them yet.
    Copy,
    /// Use the new folder as it is: empty to start fresh, or with an earlier copy in it.
    Empty,
}

/// How connections leave this machine.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum NetworkMode {
    /// No proxy, whatever the environment or the system says.
    Direct,
    /// The proxy environment variables and, on macOS and Windows, the system settings.
    #[default]
    System,
    /// The proxy below.
    Manual,
}

/// The network choice. Read for model calls, update checks and picture downloads alike.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(default)]
pub struct NetworkSetting {
    pub mode: NetworkMode,
    /// `http://`, `https://`, `socks5://` or `socks5h://` and an address, with no login in
    /// it (the login has its own fields).
    pub proxy: String,
    pub username: String,
    /// Hosts, domains (`.corp`), addresses and networks that skip the proxy, comma
    /// separated.
    pub no_proxy: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct NetworkView {
    pub setting: NetworkSetting,
    /// A proxy password is in the keychain. It is never returned.
    pub has_password: bool,
}

/// Why an endpoint test failed, in the words a person acts on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum TestFailure {
    /// The key is missing or refused.
    Key,
    /// Nothing answered there, or what answered is not a model endpoint.
    Address,
    /// The endpoint does not know the model.
    Model,
    /// No answer in time.
    Timeout,
    /// Anything else: a rate limit, a server error.
    Other,
}

/// The outcome of one short test message. A failed test is a result, not an error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct EndpointTest {
    pub ok: bool,
    /// From sending to the whole reply (or the failure), in milliseconds.
    pub latency_ms: u32,
    /// The first words of the reply; empty when the model answered with nothing to show
    /// (a reasoning model can spend the small budget thinking) or the test failed.
    pub reply: String,
    pub failure: Option<TestFailure>,
    /// The endpoint's own text for a failure; never a key.
    pub detail: String,
}

/// Interface wording from the corpus. Model instructions and tool descriptions
/// stay in the engine. Missing keys fall back to the UI's neutral defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Wording {
    pub entries: BTreeMap<String, String>,
    pub scene_marker: SceneMarker,
}

/// A line wrapped in these is scene description, rendered apart from speech.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SceneMarker {
    pub open: String,
    pub close: String,
}

impl Default for SceneMarker {
    fn default() -> Self {
        Self {
            open: "*".into(),
            close: "*".into(),
        }
    }
}

// ---- clock ----

/// The header's clock. Derived from the local wall clock on every call, never stored.
///
/// The in-world year is the local year minus an offset that belongs to the corpus, not to
/// this code: it is read from the folio manifest key `clock.year_offset`, written by the
/// pack. Month and day are the local ones.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Clock {
    pub in_world: InWorldDate,
    /// Local time, `HH:MM`.
    pub local_time: String,
    /// The pack's holiday name for today, when its table has one (the major one first).
    pub holiday: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct InWorldDate {
    pub year: i32,
    pub month: u8,
    pub day: u8,
}

// ---- presence ----

/// The waiting panel: pure data, no model call.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
pub struct Digest {
    pub items: Vec<Waiting>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Waiting {
    pub person: PersonRef,
    /// Where a click goes.
    pub channel: ChannelId,
    pub activity: Activity,
}

/// Something a person did that the user has not seen, or that is due.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Activity {
    Messaged {
        at: Timestamp,
    },
    PlanDue {
        fact: FactId,
        text: String,
        due: Timestamp,
    },
    CameBy {
        at: Timestamp,
    },
    Birthday,
}

/// A person offered for something, with one line from the material that matched.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Candidate {
    pub person: PersonRef,
    pub mode: Mode,
    pub reason: String,
    pub citation: Option<Citation>,
}

// ---- roster ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
pub struct Roster {
    pub total: u32,
    pub enabled: u32,
    /// In display order; empty groups are omitted.
    pub groups: Vec<RosterGroup>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RosterGroup {
    pub band: RosterBand,
    pub rows: Vec<RosterRow>,
}

/// Grouping by trust and contact, never a number on the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RosterBand {
    Close,
    Acquainted,
    NeverTalked,
    Disabled,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RosterRow {
    pub person: PersonRef,
    pub mode: Mode,
    /// Whether the corpus has a persona for them. Without one they can be read about but
    /// not talked to, asked, forwarded to or put in a group.
    pub has_persona: bool,
    /// Whether the user has talked with them before, whatever their mode is now.
    pub talked: bool,
    pub recent: Option<Activity>,
    /// People they often appear with in the corpus.
    pub companions: Vec<PersonRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct PersonPage {
    pub person: PersonRef,
    /// One descriptive line from the corpus profile.
    pub summary: Option<String>,
    pub trust: u8,
    pub mode: Mode,
    /// See [`RosterRow::has_persona`].
    pub has_persona: bool,
    pub last_seen: Option<Timestamp>,
    pub companions: Vec<PersonRef>,
    /// Read-aloud voice; `None` = endpoint default.
    pub voice: Option<String>,
    pub channel: Option<ChannelId>,
}

// ---- channels ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Direct,
    Group,
    /// The host's own channel.
    Host,
    /// The user's favorites.
    Favorites,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    User,
    System,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ChannelSummary {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub origin: Origin,
    pub participants: Vec<PersonRef>,
    pub topic: Option<String>,
    /// The title the user gave it; `None`: derive one from the members.
    pub name: Option<String>,
    /// The picture the user gave it; `None`: compose one from the members' avatars.
    pub avatar: Option<MediaFile>,
    /// Out of the main list. Still fully working; a person's new message clears it.
    pub archived: bool,
    pub mode: Mode,
    pub last_at: Option<Timestamp>,
    /// Messages from the host or a person after the read cursor, which is saved with the
    /// world: the badge is this number.
    pub unread: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Message {
    /// Preserve the exact storage identity before projecting timestamps or
    /// clipping visible text. Only the in-process event listener uses this.
    #[serde(skip)]
    #[specta(skip)]
    pub anchor_fingerprint: String,
    pub id: MessageId,
    pub channel: ChannelId,
    pub author: Author,
    /// As written, scene lines included; the UI splits on the scene marker.
    pub text: String,
    /// Visible action lines, in call order.
    pub actions: Vec<ToolAction>,
    /// The picture the user attached, as a `data:` URL.
    pub attachment: Option<MediaFile>,
    /// A picture was attached but is gone; show a placeholder.
    pub picture_lost: bool,
    pub cites: Vec<Citation>,
    /// Low: render the thin-archive marker.
    pub confidence: Option<Confidence>,
    /// Who wrote the original, when this is a forwarded copy in a person's or the host's
    /// direct channel. Copies kept in the favorites carry no mark: they show their
    /// original author as the author.
    #[serde(default)]
    pub forwarded_from: Option<Author>,
    /// The earlier message in this channel this one answers.
    #[serde(default)]
    pub reply: Option<Quote>,
    /// In the favorites, when the saved message was first written; `at` is when it was
    /// saved.
    #[serde(default)]
    pub original_at: Option<Timestamp>,
    /// A line from the harness that gives context (why someone was found); shown as a
    /// quiet note between the bubbles, not as something the user said.
    #[serde(default)]
    pub service: bool,
    pub at: Timestamp,
}

/// What a reply quotes: the original's author and the start of its text. The original
/// may lie outside the loaded history, so the quote carries what it shows.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Quote {
    pub id: MessageId,
    pub author: Author,
    /// The original's text, cut to `QUOTE_CHARS`; scene lines are still in it.
    pub text: String,
    /// The original carried a picture.
    pub has_picture: bool,
}

/// Most characters of the original a [`Quote`] carries.
pub const QUOTE_CHARS: usize = 300;

/// Where a message is forwarded to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ForwardTo {
    /// The person's direct channel; they answer it.
    Person { id: PersonId },
    /// The host's channel; it answers.
    Host,
    /// The user's favorites: kept, nobody answers.
    Favorites,
}

/// An image the user attaches; sent to the model as a multimodal part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct ImagePart {
    /// `image/png`, `image/jpeg`, ...
    pub mime: String,
    pub data_base64: String,
}

/// One tool call as the UI shows it: typed, so each kind gets its own i18n line.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "tool", rename_all = "snake_case")]
pub enum ToolAction {
    Search {
        query: String,
    },
    GetChunk {
        chunk_id: String,
    },
    RequestJoin {
        person: Option<PersonRef>,
        topic: Option<String>,
    },
    Remember {
        text: String,
    },
    Wrapup,
    Digest,
    FindPeople {
        topic: String,
        /// Who was found, so a front end can offer to open their channels.
        #[serde(default)]
        persons: Vec<PersonRef>,
    },
    CreateGroup {
        members: Vec<PersonRef>,
        /// The new group, so a front end can offer to open it. Absent on older rows.
        #[serde(default)]
        channel: Option<ChannelId>,
        /// Why the group exists, in a few words. It becomes the group's topic.
        #[serde(default)]
        purpose: Option<String>,
    },
    /// A person's suggestion, made inside a group, to bring colleagues into that group.
    /// Nothing changes until the user takes one of them.
    InviteToGroup {
        channel: ChannelId,
        persons: Vec<PersonRef>,
    },
    SetMode {
        target: Target,
        mode: Mode,
    },
    /// The host set a reminder: the person brings it up when it falls due.
    Promise {
        person: PersonRef,
        text: String,
        /// The due time as the host wrote it.
        due: String,
    },
    /// The host read the last lines of a conversation.
    Recent,
    ListChannels {
        /// The conversations listed, so a front end can offer to open each.
        #[serde(default)]
        channels: Vec<ChannelRef>,
    },
}

/// A conversation named in a tool call.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ChannelRef {
    pub id: ChannelId,
    pub kind: ChannelKind,
    pub members: Vec<PersonRef>,
}

// ---- facts ----

/// The class of a memory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FactKind {
    /// A lasting circumstance of the user.
    Fact,
    /// An agreement with a due time.
    Plan,
    /// A concrete thing that happened between the two.
    Event,
    Hurt,
}

/// How a plan stands once it has left the waiting state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FactOutcome {
    /// It was brought up when due and is still open.
    Raised,
    /// It was carried out.
    Done,
    /// It was called off.
    Dropped,
    /// Its time passed before anyone could bring it up.
    Lapsed,
}

/// How the user can end a plan by hand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum PlanMark {
    Done,
    Dropped,
}

/// Who is to do what a plan says.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FactOwner {
    User,
    Person,
    Both,
}

/// Who can recall a fact. Shown on every row: the only place visibility surfaces.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Audience {
    World,
    Participants {
        channel: ChannelId,
        persons: Vec<PersonRef>,
    },
    /// One person's own observation (`self` in the world model).
    Own {
        person: PersonRef,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Subject {
    Person { id: PersonId },
    User,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct FactView {
    pub id: FactId,
    pub author: Author,
    pub audience: Audience,
    pub kind: FactKind,
    /// Who the memory is about; none for a memory about neither.
    pub subject: Option<Subject>,
    /// Who is to do what a plan says; none on every other class.
    pub owner: Option<FactOwner>,
    pub due: Option<Timestamp>,
    pub delivered: bool,
    /// How a plan stands once raised or ended; none while it waits.
    pub outcome: Option<FactOutcome>,
    pub text: String,
    pub retracted: bool,
    pub created_at: Timestamp,
}

/// The world drawer's filter chips.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum FactScope {
    #[default]
    All,
    World,
    Own,
    Plan,
    Hurt,
    Deleted,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct FactFilter {
    pub scope: FactScope,
    /// Only facts about, or recalled by, this person.
    pub person: Option<PersonId>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
pub struct FactList {
    pub total: u32,
    pub deleted: u32,
    pub items: Vec<FactView>,
}

// ---- corpus ----

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct Passage {
    pub citation: Citation,
    pub template: String,
    pub header: String,
    pub text: String,
    pub persons: Vec<PersonRef>,
    pub source_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct SearchResults {
    pub hits: Vec<Passage>,
    pub confidence: Confidence,
    /// The name the query was normalised to, so the UI can say what it searched for.
    pub understood_as: Option<String>,
}

/// A unit read in place: the unit and the units next to it in the same source, in order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct UnitView {
    pub unit: Passage,
    pub before: Vec<Passage>,
    pub after: Vec<Passage>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CitationStatus {
    /// The chunk id still exists.
    Current,
    /// The page changed; this is the best-overlapping passage of the new version.
    Updated,
    /// Nothing in the current corpus matches; only the stored links remain.
    Gone,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct CitationView {
    pub status: CitationStatus,
    pub passage: Option<Passage>,
    pub source_url: Option<String>,
    pub revision_url: Option<String>,
}

// ---- quota ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum QuotaBand {
    /// Below the quiet threshold: everything as usual.
    Open,
    /// Unprompted speech and interjections are off; user-initiated calls proceed.
    Quiet,
    /// No new calls until `release_at`.
    Exhausted,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct QuotaWindow {
    /// Fraction of the limit used, 0 and up.
    pub used: f64,
    /// When enough usage rolls out of the window to leave the current band.
    pub release_at: Option<Timestamp>,
}

/// The call shapes spending is broken down by.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum CallShape {
    Direct,
    Group,
    Opening,
    Host,
    Wrapup,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ShapeSpend {
    pub shape: CallShape,
    /// Calls in the window.
    pub calls: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct QuotaStatus {
    pub tier: Tier,
    pub band: QuotaBand,
    /// The rolling hour; `None` on the tier without a window.
    pub window: Option<QuotaWindow>,
    pub spent: Vec<ShapeSpend>,
    /// Most openings a day this tier allows.
    pub visits_per_day: u32,
}

// ---- settings ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct MonthDay {
    pub month: u8,
    pub day: u8,
}

/// Local wall-clock times, `HH:MM`; `from` after `to` spans midnight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct QuietHours {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct Settings {
    pub user_name: Option<String>,
    pub birthday: Option<MonthDay>,
    /// A few lines the user writes about themselves; characters are told them. At most
    /// `world::settings::BIO_MAX` characters.
    pub bio: Option<String>,
    /// `None`: no quiet hours. The engine fills the register default on first run.
    pub quiet_hours: Option<QuietHours>,
    pub notifications: bool,
}

impl Default for Settings {
    /// Notifications are on until the user turns them off.
    fn default() -> Self {
        Self {
            user_name: None,
            birthday: None,
            bio: None,
            quiet_hours: None,
            notifications: true,
        }
    }
}

// ---- saves ----

/// One save: a whole world (channels, memories, bonds, requests, usage). Endpoints, keys,
/// the corpus and the media cache are shared by every save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SaveInfo {
    pub name: String,
    pub size_kb: u32,
    /// When the file last changed; `None` when the file system does not say.
    pub played_at: Option<Timestamp>,
    /// The save this process has open.
    pub current: bool,
    /// Protected by a password.
    pub encrypted: bool,
    /// What the file says about itself (schema, app, pack), read without opening the save.
    /// `None` when it cannot be read: locked, or not a save.
    pub stamp: Option<VersionStamp>,
    pub state: SaveState,
    /// For a save that needs migration: the exact command to run.
    pub command: Option<String>,
}

/// Whether a save can be opened by this app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum SaveState {
    /// The save is in this app's format.
    Ready,
    /// Encrypted, and no password has been entered here: what it records is unreadable.
    Locked,
    /// An earlier release's format: `sermo-migrate` must bring it up first.
    NeedsMigration,
    /// A newer app's format.
    Newer,
    /// Not a readable save.
    Unreadable,
}

/// The versions a save was last opened with, or the ones running now. `None`: not
/// recorded (a save from before the record, or no corpus open to name a pack).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct VersionStamp {
    pub app: Option<String>,
    pub pack: Option<String>,
    pub pack_version: Option<String>,
    /// Pack releases whose saves can be exchanged. Missing on legacy files.
    pub pack_range: Option<String>,
    /// A change within a release is advisory, independent of file formats.
    pub pack_fingerprint: Option<String>,
    /// The save's database schema; this build's own for the running side.
    pub schema: u32,
}

/// How a save's versions differ from the running ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum VersionChange {
    /// The save has no record: it was last written by a build from before the record.
    Unrecorded,
    /// The save was last opened with a newer app than this one.
    NewerApp,
    /// The save was last opened with an older app.
    OlderApp,
    /// The app version is not comparable (not a version number).
    OtherApp,
    /// The save is in an earlier release's format: it must be migrated, not loaded.
    NeedsMigration,
    /// The save is in a newer app's format: it cannot be loaded.
    NewerSchema,
    /// The save was last opened with another corpus pack.
    OtherPack,
    /// The same pack, another release of it.
    OtherPackVersion,
    /// A declared compatibility range excludes the other release.
    PackOutOfRange,
    /// The pack release is unchanged but its content fingerprint differs.
    OtherPackBuild,
}

/// What opening a save would change: its recorded versions next to the running ones.
/// `changes` is empty when they agree, and the save can be opened without asking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SaveCheck {
    pub name: String,
    pub saved: VersionStamp,
    pub running: VersionStamp,
    pub changes: Vec<VersionChange>,
    /// With `NeedsMigration`: the exact command that brings the save up to date.
    pub command: Option<String>,
}

// ---- storage ----

/// What takes room on disk, by kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum StorageKind {
    /// Every save file, pictures inside them included. Not clearable.
    Saves,
    /// Fetched portraits: fetched again when needed.
    Avatars,
    /// Read-aloud audio: synthesised again when needed.
    Audio,
    /// Pictures the user chose (their group pictures): cannot be fetched again. Not clearable.
    Uploads,
    /// The corpus file. Not clearable.
    Corpus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StorageCategory {
    pub kind: StorageKind,
    /// Kilobytes (1024 bytes), rounded up.
    pub kb: u32,
    pub files: u32,
    /// A cache that `clear_storage` may empty.
    pub clearable: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct SaveSize {
    pub name: String,
    pub kb: u32,
    pub current: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Type)]
pub struct StorageUsage {
    /// Everything below, once: the pictures inside the current save are part of `Saves`.
    pub total_kb: u32,
    pub categories: Vec<StorageCategory>,
    pub saves: Vec<SaveSize>,
    /// Pictures attached to messages in the current save, and the room they take.
    pub pictures: u32,
    pub picture_kb: u32,
    /// The size the avatar and audio caches are trimmed to (`media.cache_gb`).
    pub cache_limit_kb: u32,
}

// ---- endpoints ----

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Type)]
pub struct EndpointsView {
    pub profiles: Vec<ProfileView>,
    pub roles: Option<RolesView>,
    /// Model operations for setup and editing.
    pub presets: Vec<crate::endpoints::EndpointPreset>,
}

/// Only the roles clients can edit. Other assignments stay in the endpoint file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct RolesView {
    pub chat: Role,
    #[serde(default)]
    pub host: Option<Role>,
    #[serde(default)]
    pub tts: Option<Role>,
}

impl From<Roles> for RolesView {
    fn from(roles: Roles) -> Self {
        Self {
            chat: roles.chat,
            host: roles.host,
            tts: roles.tts,
        }
    }
}

/// The first-run form: one endpoint, the model the people talk with, optionally another for
/// the host, and the key. Written together or not at all.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct EndpointSetup {
    /// The profile's name; one that exists is updated.
    pub name: String,
    pub base_url: String,
    pub wire_api: crate::endpoints::WireApi,
    /// The model of the chat role.
    pub model: String,
    /// A different model for the host; `None`: the host uses the chat role.
    pub host_model: Option<String>,
    /// Goes to the keychain and nowhere else. `None`: leave the profile's key as it is.
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Type)]
pub struct ProfileView {
    pub profile: Profile,
    /// A key is in the keychain. The key itself never crosses this seam.
    pub has_key: bool,
    /// No role refers to this profile. Removal checks again at write time.
    pub can_remove: bool,
}

/// The roles the endpoints drawer can set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Type)]
#[serde(rename_all = "snake_case")]
pub enum RoleKind {
    Chat,
    /// The in-world assistant; absent, it uses the chat role.
    Host,
    Tts,
}
