//! The conversion itself, apart from the command line so a test can run it.
//!
//! One path for every source: copy the file, bring its layout to the current one (the
//! ladder, or the rebuild for the request family), apply this release's rules for what a
//! save holds, check the result against the original's row counts, and only then give the
//! new file its name. The original is never opened for writing.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use crate::snapshot::{self, Snapshot};
use anyhow::{Context, anyhow};
use projection::compatibility;
use rusqlite::Connection;
use world::World;
use world::staging::StagedDatabase;

use crate::bridge::{self, Converted};
use crate::ladder::{self, Family, Source};
use crate::memory::{self, Memory};
use crate::rules::{self, Dropped};

/// Why a conversion did not finish. A wrong password is told apart so it can be asked again.
#[derive(Debug)]
pub enum Failure {
    Locked,
    Other(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Failure {
    fn from(e: E) -> Self {
        Self::Other(e.into())
    }
}

fn world_failure(e: world::Error) -> Failure {
    match e {
        world::Error::Locked => Failure::Locked,
        other => Failure::Other(anyhow!(other)),
    }
}

/// A validated corpus binding, optional for format-only conversion.
#[derive(Debug, Clone)]
pub struct Pack(pub compatibility::VersionStamp);

impl Pack {
    pub fn from_folio(path: &Path) -> anyhow::Result<Self> {
        let folio = folio::Folio::open(path).with_context(|| format!("{}", path.display()))?;
        compatibility::check_chat(folio.manifest())?;
        Ok(Self(compatibility::running(Some(folio.manifest()))))
    }
}

/// What a conversion kept, converted and dropped.
#[derive(Debug)]
pub struct Report {
    pub source: Source,
    /// The steps the layout needed (empty when it was current).
    pub steps: Vec<String>,
    /// Rows per table: before, after.
    pub kept: BTreeMap<String, (i64, i64)>,
    pub converted: Converted,
    /// How the memories were sorted into classes, and what went with the daily events.
    pub memory: Memory,
    pub dropped: Dropped,
    /// Openings and sessions of removed kinds (request family only).
    pub seeds_dropped: i64,
    pub sessions_dropped: i64,
    pub pack_given: bool,
    pub dry_run: bool,
    pub pictures: Option<u64>,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let verb = if self.dry_run { "would" } else { "did" };
        writeln!(
            f,
            "{} {}",
            if self.dry_run {
                "dry run:"
            } else {
                "converted:"
            },
            self.source
        )?;
        if self.steps.is_empty() {
            writeln!(f, "layout: already schema {}", world::SCHEMA_VERSION)?;
        } else {
            writeln!(
                f,
                "layout -> schema {} ({verb} apply):",
                world::SCHEMA_VERSION
            )?;
            for step in &self.steps {
                writeln!(f, "  {step}")?;
            }
        }
        for (table, (before, after)) in &self.kept {
            if before == after {
                writeln!(f, "keep    {after:>7} {table}")?;
            } else {
                writeln!(f, "keep    {after:>7} {table} (of {before})")?;
            }
        }
        if self.converted.conclusions > 0 {
            writeln!(
                f,
                "convert {:>7} conclusion memories -> plain memories",
                self.converted.conclusions
            )?;
        }
        if let Some(count) = self.pictures {
            writeln!(f, "import  {count:>7} legacy pictures")?;
        }
        let m = &self.memory;
        if m.plans > 0 {
            writeln!(
                f,
                "convert {:>7} commitments -> plans (owner both; {} brought up -> raised)",
                m.plans, m.plans_raised
            )?;
        }
        if m.events_from_commitments > 0 {
            writeln!(
                f,
                "convert {:>7} commitments with no due time -> events",
                m.events_from_commitments
            )?;
        }
        if m.facts_kept + m.events_from_facts > 0 {
            writeln!(
                f,
                "convert {:>7} facts -> facts (about the user), {} -> events (about no one in particular)",
                m.facts_kept, m.events_from_facts
            )?;
        }
        if m.hurts > 0 {
            writeln!(f, "keep    {:>7} hurts as they are", m.hurts)?;
        }
        if self.converted.asks > 0 {
            writeln!(
                f,
                "convert {:>7} meter rows ask -> direct",
                self.converted.asks
            )?;
        }
        writeln!(
            f,
            "drop    {:>7} model log segments, {} entries (prompt material)",
            self.dropped.log_segments, self.dropped.log_entries
        )?;
        if m.daily_events + m.event_facts + m.event_seeds > 0 {
            writeln!(
                f,
                "drop    {:>7} daily events, {} world facts that told of them, {} openings of the removed kind event",
                m.daily_events, m.event_facts, m.event_seeds
            )?;
        }
        if self.seeds_dropped + self.sessions_dropped > 0 {
            writeln!(
                f,
                "drop    {:>7} openings and {} sessions of removed kinds",
                self.seeds_dropped, self.sessions_dropped
            )?;
        }
        if !self.dropped.settings.is_empty() {
            writeln!(
                f,
                "drop    retired settings: {}",
                self.dropped.settings.join(", ")
            )?;
        }
        writeln!(
            f,
            "record  app version {}{}",
            world::meta::APP_VERSION,
            if self.pack_given {
                ", pack name and version"
            } else {
                " (no --folio: the pack is recorded when the app first opens it)"
            }
        )?;
        write!(
            f,
            "size {} -> {} bytes",
            self.bytes_before, self.bytes_after
        )
    }
}

/// Tables whose row counts change on purpose, so they are not compared for equality.
const CHANGES: &[&str] = &[
    "log_segment",
    "log_entry",
    "settings",
    "save_meta",
    "seed",
    "session",
];

pub fn backup_of(save: &Path) -> PathBuf {
    snapshot::side(save, ".bak")
}

fn counts(conn: &Connection) -> rusqlite::Result<BTreeMap<String, i64>> {
    let mut out = BTreeMap::new();
    for name in rules::tables(conn)? {
        let quoted = name.replace('"', "\"\"");
        let n: i64 = conn.query_row(&format!("SELECT count(*) FROM \"{quoted}\""), [], |r| {
            r.get(0)
        })?;
        out.insert(name, n);
    }
    Ok(out)
}

/// What the file is: refuses what is not a world database and what a newer app wrote.
fn inspect(conn: &Connection) -> Result<Source, Failure> {
    let schema: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    let quick: String = conn
        .pragma_query_value(None, "quick_check", |r| r.get(0))
        .map_err(|_| anyhow!("not a database"))?;
    if quick != "ok" {
        return Err(anyhow!("the database is damaged: {quick}").into());
    }
    let have = rules::tables(conn)?;
    if schema < 1
        || !world::CORE_TABLES
            .iter()
            .all(|t| have.iter().any(|h| h == t))
    {
        return Err(anyhow!("not a world database").into());
    }
    if schema > world::SCHEMA_VERSION {
        return Err(anyhow!(
            "the save has schema {schema}, newer than this tool knows ({}): it was made by a newer app, use a newer sermo-migrate",
            world::SCHEMA_VERSION
        )
        .into());
    }
    Ok(Source {
        schema,
        family: if schema <= ladder::REQUEST_BRIDGE_TO {
            ladder::family(conn)?
        } else {
            Family::Ladder
        },
    })
}

fn run(
    src: &Path,
    part: &Path,
    key: Option<&str>,
    pack: Option<&Pack>,
    dry_run: bool,
    pictures: Option<&Path>,
) -> Result<Report, Failure> {
    let mut conn = world::cipher::connect_existing(part, key).map_err(world_failure)?;
    // One file at rest, as the app keeps it; a leftover write-ahead log is folded in.
    let mode: String =
        conn.pragma_update_and_check(None, "journal_mode", "DELETE", |row| row.get(0))?;
    if !mode.eq_ignore_ascii_case("delete") {
        return Err(anyhow!("could not fold the journal into the converted save").into());
    }
    let source = inspect(&conn)?;
    let before = counts(&conn)?;
    let steps = ladder::pending(&source);
    let mut report = Report {
        source,
        steps: if source.family == Family::Ladder && source.schema == world::SCHEMA_VERSION {
            Vec::new()
        } else {
            steps
        },
        kept: BTreeMap::new(),
        converted: Converted::default(),
        memory: Memory::default(),
        dropped: Dropped::default(),
        seeds_dropped: 0,
        sessions_dropped: 0,
        pack_given: pack.is_some(),
        dry_run,
        pictures: None,
        bytes_before: std::fs::metadata(src)?.len(),
        bytes_after: 0,
    };

    conn.pragma_update(None, "temp_store", "MEMORY")?;
    let optional = crate::extensions::capture(&conn, source)?;
    match source.family {
        Family::Ladder => {
            conn.pragma_update(None, "foreign_keys", true)?;
            ladder::climb_to(&mut conn, source.schema, ladder::REQUEST_BRIDGE_TO)?;
        }
        Family::Request => report.converted = bridge::rebuild(&mut conn)?,
    }
    // Step 10 sorts memories into classes; what it will do is counted first.
    let at: i64 = conn.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if at == ladder::REQUEST_BRIDGE_TO {
        report.memory = memory::survey(&conn)?;
    }
    conn.pragma_update(None, "foreign_keys", true)?;
    ladder::climb(&mut conn, at)?;
    conn.pragma_update(None, "foreign_keys", true)?;
    crate::extensions::restore(&conn, optional)?;
    report.dropped = rules::apply(&conn)?;
    // Step 11 and the legacy bridge have already removed the cache tables.
    report.dropped.log_segments = before.get("log_segment").copied().unwrap_or_default();
    report.dropped.log_entries = before.get("log_entry").copied().unwrap_or_default();
    let saved = compatibility::stamp_view(world::meta::read(&conn).map_err(world_failure)?);
    let binding = pack
        .map(|p| compatibility::binding(&saved, &p.0))
        .transpose()
        .map_err(|reason| anyhow!("incompatible corpus for this save ({reason:?})"))?
        .flatten();
    world::meta::write_opened(&conn, world::meta::APP_VERSION, binding).map_err(world_failure)?;

    // Every row the player's content lives in came across; only what was meant to go went.
    let after = counts(&conn)?;
    for (table, &was) in &before {
        let Some(&now) = after.get(table) else {
            continue;
        };
        let expected = match table.as_str() {
            "settings" => was - report.dropped.settings.len() as i64,
            "fact" => was - report.memory.event_facts,
            "seed" | "session" if source.family == Family::Request => {
                if table == "seed" {
                    report.seeds_dropped = was - now
                } else {
                    report.sessions_dropped = was - now
                }
                now
            }
            "seed" => was - report.memory.event_seeds,
            "session" => was,
            t if CHANGES.contains(&t) => continue,
            _ => was,
        };
        if now != expected {
            return Err(
                anyhow!("{table} changed size during the conversion: {was} -> {now}").into(),
            );
        }
    }
    for (table, &now) in &after {
        let was = before.get(table).copied().unwrap_or(0);
        if !CHANGES.contains(&table.as_str())
            || table == "settings"
            || table == "seed"
            || table == "session"
        {
            report.kept.insert(table.clone(), (was, now));
        }
    }
    report.pictures = pictures
        .map(|dir| crate::pictures::import(&conn, dir))
        .transpose()?;
    let broken: i64 = conn.query_row("SELECT count(*) FROM pragma_foreign_key_check", [], |r| {
        r.get(0)
    })?;
    if broken > 0 {
        return Err(
            anyhow!("{broken} rows point at rows that are not there after the conversion").into(),
        );
    }
    conn.execute_batch("VACUUM")?;
    let quick: String = conn.pragma_query_value(None, "quick_check", |r| r.get(0))?;
    if quick != "ok" {
        return Err(anyhow!("the converted save failed its integrity check: {quick}").into());
    }
    drop(conn);
    // Opened again as the app will, and found as it should be.
    world::check_file(part, key).map_err(world_failure)?;
    let w = World::open_with(part, key).map_err(world_failure)?;
    world::meta::probe(&w).map_err(world_failure)?;
    drop(w);
    report.bytes_after = std::fs::metadata(part)?.len();
    Ok(report)
}

/// Close every connection to the copy before publishing it. The only
/// in-place path holds the same reservation as a client rewrite throughout.
pub fn migrate(
    src: &Path,
    dest: &Path,
    key: Option<&str>,
    pack: Option<&Pack>,
    dry_run: bool,
    in_place: bool,
    pictures: Option<&Path>,
) -> Result<Report, Failure> {
    let lock = if in_place {
        if dry_run || dest != src {
            return Err(anyhow!("in-place conversion requires the original path").into());
        }
        Some(save_store::migration::InPlace::reserve(src)?)
    } else {
        if !dry_run {
            snapshot::vacant(dest)?;
        }
        None
    };
    let stage = StagedDatabase::new(dest)?;
    let original = Snapshot::copy(src, stage.path())?;
    let report = run(src, stage.path(), key, pack, dry_run, pictures)?;
    if let Some(lock) = lock {
        original.verify(src)?;
        lock.publish(stage)?;
    } else if !dry_run {
        snapshot::vacant(dest)?;
        stage.publish_new()?;
    }
    Ok(report)
}
