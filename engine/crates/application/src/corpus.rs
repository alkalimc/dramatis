//! The opened `.folio`, with what the app reads on every screen cached at load.
//!
//! Two connections: a plain [`Folio`] for lookups, and the retrieval [`Index`], built on
//! first use (or by [`Corpus::warm`] in the background) because its segmenter takes
//! longer to set up than the whole first screen may.

use prompt::persona::{HOST, Personas};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use folio::{Folio, Manifest};
use index::Index;
use md5::{Digest, Md5};

use api::error::{ApiError, ApiResult};
use api::views::CorpusState;

/// Built at corpus time: the first-run card, `[{person_id, reason}]`.
const COLDSTART_SLOT: &str = "coldstart";
/// Co-appearing people kept per person; screens show fewer, after dropping the disabled.
const COMPANIONS_KEPT: usize = 8;

/// One roster entry as screens need it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Person {
    forms: Vec<String>,
    pub id: String,
    pub display: String,
    pub primary_page: String,
    pub birthday: Option<world::MonthDay>,
    pub persona_confidence: f64,
    pub pronoun: Option<api::types::Pronoun>,
}

/// A selected corpus or its refusal. The engine and every lazy reader
/// share this selection, even if the file at its path later changes.
pub struct Selection {
    pub(crate) corpus: Option<Arc<Corpus>>,
    pub(crate) state: CorpusState,
}

impl Selection {
    pub fn open(path: Option<&Path>, retrieve: index::params::Retrieve, prompts: &Path) -> Self {
        let Some(path) = path else {
            return Self {
                corpus: None,
                state: CorpusState::Missing,
            };
        };
        match Corpus::open(path, retrieve, prompts) {
            Ok(c) => Self {
                state: CorpusState::Loaded { name: c.name() },
                corpus: Some(c.into()),
            },
            Err(e) => Self {
                corpus: None,
                state: refusal(&e),
            },
        }
    }

    /// The agent opens its own pinned reader and shares the effective persona
    /// selection across save switches. Only the composition root needs this.
    pub fn agent_source(
        &self,
    ) -> Option<impl Fn() -> ApiResult<(Index, Arc<Personas>)> + Send + Sync + use<>> {
        self.corpus
            .clone()
            .map(|corpus| move || Ok((corpus.agent_index()?, corpus.personas.clone())))
    }
}

#[derive(PartialEq)]
struct BuildStamp {
    file: FileStamp,
    wal: Option<FileStamp>,
}

impl BuildStamp {
    fn read(path: &Path) -> Option<Self> {
        let file = FileStamp::read(path)?;
        let mut log = path.canonicalize().ok()?.into_os_string();
        log.push("-wal");
        let wal = FileStamp::read(Path::new(&log)).filter(|w| w.bytes != 0);
        Some(Self { file, wal })
    }
}

#[derive(PartialEq)]
struct FileStamp {
    bytes: u64,
    modified: Option<std::time::SystemTime>,
    created: Option<std::time::SystemTime>,
    #[cfg(unix)]
    identity: (u64, u64),
}

impl FileStamp {
    fn read(path: &Path) -> Option<Self> {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        let m = path.metadata().ok()?;
        Some(Self {
            bytes: m.len(),
            modified: m.modified().ok(),
            created: m.created().ok(),
            #[cfg(unix)]
            identity: (m.dev(), m.ino()),
        })
    }
}

const REOPEN: &str = "The corpus file changed. Reopen the corpus before continuing.";

#[derive(Clone, serde::Deserialize)]
pub(crate) struct Portrait {
    pub url: String,
    pub crop: Option<[u32; 3]>,
}

impl Portrait {
    fn plain(url: String) -> Self {
        Self { url, crop: None }
    }
}

pub struct Corpus {
    file_stamp: BuildStamp,
    pub(crate) manifest: Manifest,
    pub(crate) plugin_pack: plugin_api::PackInfo,
    path: PathBuf,
    folio: Mutex<Folio>,
    retrieve: index::params::Retrieve,
    index: OnceLock<Result<Mutex<Index>, String>>,
    persons: Vec<Person>,
    by_id: HashMap<String, usize>,
    companions: HashMap<String, Vec<String>>,
    personas: Arc<Personas>,
    coldstart: Vec<(String, String)>,
    revision_url_pattern: String,
    avatar_url_pattern: String,
    portraits: HashMap<String, Portrait>,
    player_avatar_pattern: String,
    host_avatar_pattern: String,
}

impl std::fmt::Debug for Corpus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Corpus").field("path", &self.path).finish()
    }
}

/// How a refused or unreadable corpus shows on the status screen.
pub fn refusal(e: &folio::Error) -> CorpusState {
    match e {
        folio::Error::UnknownFormat { found, .. } => CorpusState::UnsupportedVersion {
            format_version: u32::try_from(*found).unwrap_or(0),
        },
        folio::Error::UnmetRequirement { requirement } => CorpusState::MissingRequirement {
            requirement: requirement.clone(),
        },
        // A required part is absent: say which.
        e if e.missing_part().is_some() => CorpusState::Incomplete {
            part: e.missing_part().unwrap_or_default(),
        },
        // Absent or unreadable: nothing to show but the open prompt.
        _ => CorpusState::Missing,
    }
}

/// A path as typed: a leading `~/` is the home directory, surrounding spaces and quotes go.
fn typed_path(text: &str) -> std::path::PathBuf {
    crate::home::expand_tilde(text.trim().trim_matches(['"', '\'']))
}

/// The file a user named as their corpus, checked: it exists and is a corpus this version
/// reads. The errors are `NotFound` and `Invalid` with field `corpus` (unreadable),
/// `corpus_version` (another format), `corpus_requirement` (needs a reader feature this
/// build lacks) or `corpus_incomplete` (a required table, column or key is absent).
pub fn choose(typed: &str) -> ApiResult<PathBuf> {
    let invalid = |field: &str| ApiError::Invalid {
        field: field.into(),
    };
    let path = typed_path(typed);
    if !path.is_file() {
        return Err(ApiError::NotFound);
    }
    let path = path.canonicalize().map_err(|e| ApiError::Io {
        detail: e.to_string(),
    })?;
    match Folio::open(&path).and_then(|f| projection::compatibility::check_chat(f.manifest())) {
        Ok(()) => Ok(path),
        Err(folio::Error::UnknownFormat { .. }) => Err(invalid("corpus_version")),
        Err(folio::Error::UnmetRequirement { .. }) => Err(invalid("corpus_requirement")),
        Err(e) if e.missing_part().is_some() => Err(invalid("corpus_incomplete")),
        Err(_) => Err(invalid("corpus")),
    }
}

impl Corpus {
    /// Open and apply the load rules (`Folio::open` refuses an unknown format version and
    /// an unmet requirement). `prompts_dir` holds optional local prompt overrides.
    pub(crate) fn open(
        path: &Path,
        retrieve: index::params::Retrieve,
        prompts_dir: &Path,
    ) -> Result<Self, folio::Error> {
        let before = BuildStamp::read(path);
        let folio = Folio::open_snapshot(path)?;
        let manifest = folio.manifest().clone();
        projection::compatibility::check_chat(&manifest)?;

        let mut persons = Vec::new();
        for (p, facets) in folio.persons_with_facets()? {
            persons.push(Person {
                pronoun: api::types::Pronoun::of(&manifest.wording, &facets),
                birthday: p.birthday.as_deref().and_then(world::MonthDay::parse),
                id: p.person_id,
                forms: p.forms.into_iter().map(|f| f.page).collect(),
                display: p.display,
                primary_page: p.primary_page,
                persona_confidence: p.persona_confidence,
            });
        }
        let by_id: HashMap<_, _> = persons
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id.clone(), i))
            .collect();

        let companions = folio.companions(COMPANIONS_KEPT)?;
        let mut overrides = read_overrides(prompts_dir);
        // Ignore stale files for people absent from this pack.
        overrides.retain(|id, _| id == HOST || by_id.contains_key(id));
        let personas = Arc::new(Personas::with_overrides(&folio, overrides)?);

        let coldstart = folio
            .prompt(HOST, COLDSTART_SLOT)?
            .and_then(|body| serde_json::from_str::<Vec<Pick>>(&body).ok())
            .unwrap_or_default()
            .into_iter()
            .map(|p| (p.person_id, p.reason))
            .collect();
        let revision_url_pattern = folio
            .manifest_string("revision_url_pattern")?
            .unwrap_or_default();
        let avatar_url_pattern = folio
            .manifest_string("avatar_url_pattern")?
            .unwrap_or_default();
        let player_avatar_pattern = folio
            .manifest_string("player_avatar_url")?
            .unwrap_or_default();
        let host_avatar_pattern = folio
            .manifest_string("host_avatar_url")?
            .unwrap_or_default();

        let extensions = folio.extensions().unwrap_or_default();
        let mut portraits = HashMap::new();
        if let Some(ext) = extensions
            .get("sermo-avatars")
            .filter(|e| e.version.get() == 1)
        {
            for (id, record) in &ext.persons {
                if let Ok(portrait) = serde_json::from_value::<Portrait>(record.clone().into())
                    && by_id.contains_key(id)
                    && portrait.url.starts_with("https://")
                    && !portrait
                        .url
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                    && portrait
                        .crop
                        .is_none_or(|[_, _, side]| (1..=2048).contains(&side))
                {
                    portraits.insert(id.clone(), portrait);
                }
            }
        }
        let extensions = extensions
            .into_iter()
            .map(|(k, e)| (k, e.version.get()))
            .collect();
        let file_stamp = before
            .filter(|stamp| BuildStamp::read(path).as_ref() == Some(stamp))
            .ok_or_else(|| folio::Error::UnmetRequirement {
                requirement: REOPEN.into(),
            })?;
        Ok(Self {
            file_stamp,
            plugin_pack: plugin_api::PackInfo {
                name: manifest.pack.clone(),
                version: manifest.pack_version.clone(),
                extensions,
            },
            manifest,
            path: path.to_path_buf(),
            folio: Mutex::new(folio),
            retrieve,
            index: OnceLock::new(),
            persons,
            by_id,
            companions,
            personas,
            coldstart,
            revision_url_pattern,
            avatar_url_pattern,
            portraits,
            player_avatar_pattern,
            host_avatar_pattern,
        })
    }

    /// The name the status line shows: the pack, else the file name.
    pub(crate) fn name(&self) -> String {
        if self.manifest.pack.is_empty() {
            self.path
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default()
        } else {
            self.manifest.pack.clone()
        }
    }

    /// Every roster entry, ordered by id.
    pub(crate) fn persons(&self) -> &[Person] {
        &self.persons
    }

    /// Everyone with a persona, by id.
    pub(crate) fn persona_ids(&self) -> Vec<String> {
        self.personas.persons().map(str::to_owned).collect()
    }

    pub(crate) fn person(&self, id: &str) -> Option<&Person> {
        self.by_id.get(id).map(|&i| &self.persons[i])
    }

    /// Alternate names are already parsed during the one roster scan.
    pub fn forms(&self, id: &str) -> &[String] {
        self.person(id).map_or(&[], |p| &p.forms)
    }

    pub fn aliases(&self) -> ApiResult<Vec<(String, String)>> {
        self.with_folio(Folio::aliases_for_persons)
    }

    pub fn persons_for_alias(&self, name: &str) -> ApiResult<Vec<String>> {
        self.with_folio(|f| f.persons_for_alias(name))
    }

    /// Event sinks can label a citation without warming the retrieval index.
    pub fn citation_label(&self, id: &str) -> ApiResult<Option<String>> {
        Ok(self
            .with_folio(|f| f.unit_by_id(id))?
            .map(|u| {
                if u.header.is_empty() {
                    u.title
                } else {
                    u.header
                }
            })
            .filter(|s| !s.is_empty()))
    }

    pub fn host_name(&self) -> &str {
        self.manifest
            .wording
            .get("host.name")
            .map_or("host", String::as_str)
    }

    pub fn scene_marker(&self) -> &(String, String) {
        &self.manifest.scene_marker
    }

    /// Display name, falling back to the id for someone the roster does not know.
    pub fn display(&self, id: &str) -> String {
        self.person(id)
            .map(|p| p.display.clone())
            .unwrap_or_else(|| id.to_owned())
    }

    /// Whether the person has a synthesised persona: without one nobody can speak as them.
    pub(crate) fn has_persona(&self, id: &str) -> bool {
        self.personas.has_persona(id)
    }

    /// Co-appearing people, most shared scenes first.
    pub(crate) fn companions(&self, id: &str) -> &[String] {
        self.companions.get(id).map(Vec::as_slice).unwrap_or(&[])
    }

    /// The built first-run picks, `(person_id, reason)`, in their built order.
    pub(crate) fn coldstart(&self) -> &[(String, String)] {
        &self.coldstart
    }

    pub(crate) fn system_prompt(&self, id: &str) -> ApiResult<Option<String>> {
        self.with_folio(|folio| self.personas.system(folio, id))
    }

    /// Link to one stored revision of a page; empty when the corpus has no pattern.
    pub(crate) fn revision_url(&self, page: &str, revid: u32) -> String {
        if self.revision_url_pattern.is_empty() {
            return String::new();
        }
        self.revision_url_pattern
            .replace("{revid}", &revid.to_string())
            .replace("{page}", &page.replace(' ', "_"))
    }

    /// Use a direct portrait when provided, otherwise expand the optional manifest
    /// `avatar_url_pattern`. `{page}` stands for the page title (spaces
    /// as underscores). MediaWiki upload hosts store a file under a path built from the md5
    /// of its name, so `{md5_1}` and `{md5_2}` stand for the first one and two hex digits of
    /// that hash, taken over the last path segment once `{page}` is filled in. The segment is
    /// percent-encoded after hashing.
    pub(crate) fn portrait(&self, person: &Person) -> Option<Portrait> {
        self.portraits.get(&person.id).cloned().or_else(|| {
            (!self.avatar_url_pattern.is_empty()).then(|| {
                Portrait::plain(expand_avatar(
                    &self.avatar_url_pattern,
                    &person.primary_page,
                ))
            })
        })
    }

    /// Where the player's default picture lives, from the optional manifest key
    /// `player_avatar_url`: a full URL in the same form as `avatar_url_pattern` (the hash
    /// placeholders work; there is no page title). `None` without one.
    pub(crate) fn player_portrait(&self) -> Option<Portrait> {
        (!self.player_avatar_pattern.is_empty())
            .then(|| Portrait::plain(expand_avatar(&self.player_avatar_pattern, "")))
    }

    /// Where the host's picture lives, from the optional manifest key `host_avatar_url`, in
    /// the same form as `player_avatar_url`. `None` without one.
    pub(crate) fn host_portrait(&self) -> Option<Portrait> {
        (!self.host_avatar_pattern.is_empty())
            .then(|| Portrait::plain(expand_avatar(&self.host_avatar_pattern, "")))
    }

    /// The first line of a person's profile text, if the corpus has a profile unit for them.
    pub(crate) fn summary(&self, id: &str) -> ApiResult<Option<String>> {
        let templates: Vec<&str> = self
            .manifest
            .template_shapes
            .iter()
            .filter(|(_, shape)| shape.as_str() == "profile")
            .map(|(t, _)| t.as_str())
            .collect();
        self.with_folio(|f| {
            let text = f.first_text(id, &templates)?;
            Ok(text.and_then(|t| {
                t.lines()
                    .map(str::trim)
                    .find(|l| !l.is_empty())
                    .map(str::to_owned)
            }))
        })
    }

    pub(crate) fn with_folio<R>(&self, f: impl FnOnce(&Folio) -> folio::Result<R>) -> ApiResult<R> {
        let folio = self.folio.lock().unwrap_or_else(|e| e.into_inner());
        f(&folio).map_err(io)
    }

    /// Both the library and the lazy agent open from this selection.
    /// Check the file on both sides of open, including legacy builds with no fingerprint.
    fn open_index(&self, params: index::params::Retrieve) -> Result<Index, String> {
        let unchanged = || BuildStamp::read(&self.path).as_ref() == Some(&self.file_stamp);
        if !unchanged() {
            return Err(REOPEN.into());
        }
        let folio = Folio::open_snapshot(&self.path).map_err(|e| e.to_string())?;
        let m = folio.manifest();
        if !unchanged()
            || m.pack != self.manifest.pack
            || m.pack_version != self.manifest.pack_version
            || m.build_fingerprint != self.manifest.build_fingerprint
        {
            return Err(REOPEN.into());
        }
        projection::compatibility::check_chat(m).map_err(|e| e.to_string())?;
        Index::new(folio, params).map_err(|e| e.to_string())
    }

    fn agent_index(&self) -> ApiResult<Index> {
        self.open_index(self.retrieve.clone())
            .map_err(|detail| ApiError::Io { detail })
    }

    /// Run against the retrieval index, building it first if nobody has yet.
    pub(crate) fn with_index<R>(&self, f: impl FnOnce(&Index) -> index::Result<R>) -> ApiResult<R> {
        let slot = self.index.get_or_init(|| {
            // Lists render hits only. The reader asks for context via get(id, around).
            let mut params = self.retrieve.clone();
            params.neighbours = 0;
            self.open_index(params).map(|index| {
                index.warm_in_background();
                Mutex::new(index)
            })
        });
        let index = slot.as_ref().map_err(|detail| ApiError::Io {
            detail: detail.clone(),
        })?;
        let index = index.lock().unwrap_or_else(|e| e.into_inner());
        f(&index).map_err(|e| ApiError::Io {
            detail: e.to_string(),
        })
    }

    /// Build the index now, so the first search does not wait for it.
    pub(crate) fn warm(&self) {
        let _ = self.with_index(|_| Ok(()));
    }
}

fn io(e: folio::Error) -> ApiError {
    ApiError::Io {
        detail: e.to_string(),
    }
}

#[derive(serde::Deserialize)]
struct Pick {
    person_id: String,
    reason: String,
}

/// `prompts/<subject>.yaml` files, each a map of slot to body. An unreadable file is
/// skipped: an override is a convenience, never a reason not to start.
fn read_overrides(dir: &Path) -> HashMap<String, BTreeMap<String, String>> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return HashMap::new();
    };
    let mut out = HashMap::new();
    let mut files: Vec<_> = entries.filter_map(Result::ok).map(|e| e.path()).collect();
    // Deterministic even when both spellings exist. Prefer .yaml.
    files.sort_unstable_by(|a, b| b.cmp(a));
    for path in files {
        let yaml = path.extension().is_some_and(|x| x == "yaml" || x == "yml");
        let Some(subject) = path.file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if !yaml {
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_norway::from_str::<BTreeMap<String, String>>(&t).ok());
        match parsed {
            Some(slots) => {
                out.insert(subject.to_owned(), slots);
            }
            None => eprintln!(
                "sermo: ignoring unreadable prompt override {}",
                path.display()
            ),
        }
    }
    out
}

fn expand_avatar(pattern: &str, page: &str) -> String {
    let page = page.replace(' ', "_");
    let (head, name) = match pattern.rfind('/') {
        Some(i) => pattern.split_at(i + 1),
        None => ("", pattern),
    };
    let raw = name.replace("{page}", &page);
    let hex: String = Md5::digest(raw.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let head = head
        .replace("{page}", &page)
        .replace("{md5_1}", &hex[..1])
        .replace("{md5_2}", &hex[..2]);
    // The page title is encoded whole; the pack's own text only where it is not ASCII,
    // so a query or fragment it wrote stays intact.
    let name = name
        .split("{page}")
        .map(|lit| percent_encode(lit, |b| b.is_ascii() && b != b' '))
        .collect::<Vec<_>>()
        .join(&percent_encode(&page, |b| {
            b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~')
        }));
    format!("{head}{name}")
}

/// Percent-encode every byte `keep` rejects.
fn percent_encode(s: &str, keep: impl Fn(u8) -> bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if keep(b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::expand_avatar;

    #[test]
    fn plain_pattern_substitutes_the_page() {
        assert_eq!(
            expand_avatar("https://img.example/{page}.png", "Amy Lee"),
            "https://img.example/Amy_Lee.png"
        );
    }

    #[test]
    fn hashed_upload_path_uses_the_md5_of_the_file_name() {
        // Known vector: md5("abc") = 900150983cd24fb0d6963f7d28e17f72.
        assert_eq!(
            expand_avatar("https://m.example/{md5_1}/{md5_2}/{page}", "abc"),
            "https://m.example/9/90/abc"
        );
    }

    #[test]
    fn the_hash_covers_the_literal_prefix_and_the_name_is_encoded() {
        // The hash is taken over the raw name; encoding comes after.
        let url = expand_avatar(
            "https://m.example/{md5_1}/{md5_2}/\u{e9}_{page}.png",
            "a b&c",
        );
        assert!(url.ends_with("/%C3%A9_a_b%26c.png"), "{url}");
    }

    #[test]
    fn a_query_in_the_pattern_is_left_alone() {
        assert_eq!(
            expand_avatar("https://s.example/f?name={page}&w=1", "x y"),
            "https://s.example/f?name=x_y&w=1"
        );
    }
}

#[test]
fn replaced_file_cannot_supply_either_lazy_index() {
    let file = folio::fixture::Builder::new().finish();
    let new = folio::fixture::Builder::new()
        .manifest("pack_version", r#""1.5.0""#)
        .finish();
    let dir = file.path().parent().unwrap();
    let c = Corpus::open(file.path(), Default::default(), &dir.join("absent")).unwrap();
    let next = file.path().with_extension("next");
    std::fs::copy(new.path(), &next).unwrap();
    std::fs::rename(next, file.path()).unwrap();
    assert!(matches!(c.agent_index(), Err(ApiError::Io{detail}) if detail == REOPEN));
    assert!(matches!(c.with_index(|_| Ok(())), Err(ApiError::Io{detail}) if detail == REOPEN));
    let reopened = Corpus::open(file.path(), Default::default(), &dir.join("absent")).unwrap();
    assert_eq!(
        reopened
            .agent_index()
            .unwrap()
            .folio()
            .manifest()
            .pack_version,
        "1.5.0"
    );
}

#[test]
fn warmed_library_and_agent_hold_read_snapshots() {
    let file = folio::fixture::Builder::new().finish();
    let writer = rusqlite::Connection::open(file.path()).unwrap();
    writer.pragma_update(None, "journal_mode", "WAL").unwrap();
    let c = Corpus::open(
        file.path(),
        Default::default(),
        &file.path().with_extension("absent"),
    )
    .unwrap();
    c.warm();
    let agent = c.agent_index().unwrap();
    let value = |f: &Folio| f.manifest_string("pack").unwrap();
    let original = value(agent.folio());
    let cold = Corpus::open(
        file.path(),
        Default::default(),
        &file.path().with_extension("absent"),
    )
    .unwrap();
    // A commit that only touches the WAL, leaving the release and build ID intact.
    writer
        .execute("INSERT OR REPLACE INTO manifest VALUES ('custom', '1')", [])
        .unwrap();
    assert!(matches!(cold.agent_index(), Err(ApiError::Io { detail }) if detail == REOPEN));
    assert!(
        matches!(cold.with_index(|_| Ok(())), Err(ApiError::Io { detail }) if detail == REOPEN)
    );
    writer
        .execute(
            "UPDATE manifest SET value = ?1 WHERE key='pack'",
            [r#""replacement""#],
        )
        .unwrap();
    assert_eq!(c.with_folio(|f| Ok(value(f))).unwrap(), original);
    assert_eq!(
        c.with_index(|idx| Ok(value(idx.folio()))).unwrap(),
        original
    );
    assert_eq!(value(agent.folio()), original);
}
