//! Fixtures are saves as the releases wrote them, built from the steps kept in this crate.

use std::path::{Path, PathBuf};

use rusqlite::Connection;
use world::World;

use crate::convert::{Failure, Pack, Report, backup_of, migrate};
use crate::ladder::{self, Family, REQUEST_FAMILY, STEPS};

fn convert(
    src: &Path,
    dest: &Path,
    key: Option<&str>,
    pack: Option<&Pack>,
    dry_run: bool,
) -> Result<Report, Failure> {
    migrate(src, dest, key, pack, dry_run, false, None)
}

struct Dir(PathBuf);

impl Dir {
    fn new(tag: &str) -> Self {
        let d = std::env::temp_dir().join(format!("sermo-migrate-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        Self(d)
    }
    fn path(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn files(&self) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn pack() -> Pack {
    Pack(projection::compatibility::VersionStamp {
        pack: Some("demo".into()),
        pack_version: Some("1.1.0".into()),
        pack_range: Some(">=1.0.0, <2.0.0".into()),
        pack_fingerprint: Some("build-one".into()),
        ..Default::default()
    })
}

/// A save as the ladder family wrote it at `schema`: rows in every table that layout has,
/// prompt material in the model log, and a settings key no release reads.
fn ladder_save(path: &Path, schema: i64, password: Option<&str>) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    for step in STEPS.iter().filter(|s| s.to <= schema) {
        conn.execute_batch(step.sql).unwrap();
    }
    conn.pragma_update(None, "user_version", schema).unwrap();
    conn.execute_batch(
        "INSERT INTO channel(id, kind, origin) VALUES (1, 'direct', 'user');
         INSERT INTO channel_participant VALUES (1, 'ann');
         INSERT INTO bond(a, b, trust, mode) VALUES ('user', 'ann', 120, 'enabled');
         INSERT INTO message(id, channel, author, text, at) VALUES
             (1, 1, 'user', 'hello there', 100),
             (2, 1, 'ann', 'hi, good to see you', 101),
             (3, 1, 'user', 'tea later?', 200);
         INSERT INTO fact(author, audience_kind, audience_ref, kind, text, created_at)
             VALUES ('ann', 'participants', '1', 'fact', 'likes jasmine tea', 150);
         INSERT INTO meter(at, shape, model, uncached, cached, output, points)
             VALUES (1, 'direct', 'm', 10, 0, 5, 1.5);
         INSERT INTO settings VALUES ('user.name', '\"Rhea\"'), ('intensity', '\"high\"'),
             ('voice.ann', '\"v1\"'), ('prompt.tone', '\"a long tone text\"');
         ",
    )
    .unwrap();
    if schema < 11 {
        conn.execute_batch(
        "INSERT INTO log_segment(id, channel, seq, prefix_a, prefix_b, prefix_c, shape, opened_at)
             VALUES (1, 1, 0, CAST('RULES TEXT' AS BLOB), CAST('PERSONA' AS BLOB),
                     CAST('tone line' AS BLOB), '{\"user\":\"Rhea\"}', 50),
                    (2, 1, 1, CAST('RULES TEXT' AS BLOB), CAST('PERSONA' AS BLOB),
                     CAST('Earlier talk: tea' AS BLOB), '{}', 120);
         UPDATE channel SET log_segment = 2 WHERE id = 1;
         INSERT INTO log_entry VALUES (2, 0, 'user', CAST('harness: clock line' AS BLOB), 130),
                                      (2, 1, 'assistant', CAST('reply bytes' AS BLOB), 131);",
    )
    .unwrap();
    }
    if schema >= 2 {
        conn.execute_batch(
            "INSERT INTO seed(person, kind, ref, created_at) VALUES ('ann', 'words', '2', 160);
             INSERT INTO session(channel, person, cause, opened_at, last_at)
                 VALUES (1, 'ann', 'addressed', 1, 1);",
        )
        .unwrap();
    }
    if schema >= 5 {
        conn.execute_batch("INSERT INTO user_avatar VALUES (1, 'image/png', x'89504e47');")
            .unwrap();
    }
    if schema >= 6 {
        conn.execute_batch("INSERT INTO picture VALUES ('h', 'image/png', x'89504e47');")
            .unwrap();
    }
    if (7..10).contains(&schema) {
        conn.execute_batch(
            "INSERT INTO daily_event(day, at, title, text) VALUES ('2026-03-01', 5, 'Rain', 'It rained.');",
        )
        .unwrap();
    }
    if schema >= 8 {
        conn.execute_batch(
            "INSERT INTO channel_summary(channel,at,text) VALUES (1, 120, 'they spoke about tea');
             INSERT INTO save_meta VALUES ('app_version', '1.1.1'), ('pack', 'demo'),
                 ('pack_version', '1.0.0'), ('stray', 'x');",
        )
        .unwrap();
    }
    drop(conn);
    if let Some(k) = password {
        world::cipher::encrypt(path, k).unwrap();
    }
}

/// A save as 1.0.0 to 1.0.3 wrote it: the request model, with its own kinds.
fn request_save(path: &Path, password: Option<&str>) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    for sql in REQUEST_FAMILY {
        conn.execute_batch(sql).unwrap();
    }
    conn.pragma_update(None, "user_version", 9).unwrap();
    conn.execute_batch(
        "INSERT INTO channel(id, kind, origin) VALUES (1, 'direct', 'user');
         INSERT INTO channel_participant VALUES (1, 'ann');
         INSERT INTO bond(a, b, trust, mode) VALUES ('user', 'ann', 120, 'enabled');
         INSERT INTO message(id, channel, author, text, at) VALUES
             (1, 1, 'user', 'hello there', 100), (2, 1, 'ann', 'hi', 101);
         INSERT INTO task(id, question, turns_left, assignee) VALUES (1, 'find the tea', 3, 'ann');
         INSERT INTO fact(id, author, audience_kind, audience_ref, kind, about_kind, about_ref, text, created_at)
             VALUES (1, 'ann', 'participants', '1', 'fact', NULL, NULL, 'likes jasmine tea', 150),
                    (2, 'ann', 'participants', '1', 'conclusion', 'task', '1', 'the tea is in the cellar', 160);
         INSERT INTO seed(person, kind, ref, created_at) VALUES
             ('ann', 'words', '2', 160), ('ann', 'conclusion', '2', 161), ('ann', 'pinned', '1', 162);
         INSERT INTO session(channel, person, cause, opened_at, last_at, closed_at) VALUES
             (1, 'ann', 'addressed', 1, 1, 2), (1, 'ann', 'ask', 3, 3, 4);
         INSERT INTO meter(at, shape, model, uncached, cached, output, points) VALUES
             (1, 'direct', 'm', 10, 0, 5, 1.5), (2, 'ask', 'm', 4, 0, 1, 0.5);
         INSERT INTO settings VALUES ('user.name', '\"Rhea\"'), ('old.thing', '1');
         INSERT INTO log_segment(id, channel, seq, prefix_a, prefix_b, prefix_c, shape, opened_at)
             VALUES (1, 1, 0, CAST('R' AS BLOB), CAST('P' AS BLOB), CAST('C' AS BLOB), '{}', 50);
         UPDATE channel SET log_segment = 1 WHERE id = 1;
         INSERT INTO log_entry VALUES (1, 0, 'user', CAST('line' AS BLOB), 130);",
    )
    .unwrap();
    drop(conn);
    if let Some(k) = password {
        world::cipher::encrypt(path, k).unwrap();
    }
}

fn count(w: &Connection, table: &str) -> i64 {
    w.query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
        .unwrap()
}

fn texts(path: &Path, key: Option<&str>) -> Vec<String> {
    let w = World::open_with(path, key).unwrap();
    let mut stmt = w.prepare("SELECT text FROM message ORDER BY id").unwrap();
    stmt.query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect()
}

/// What every converted save must be, whichever release wrote it.
fn assert_current(out: &Path, key: Option<&str>) -> World {
    world::check_file(out, key).unwrap();
    let w = World::open_with(out, key).unwrap();
    assert_eq!(
        w.query_row(
            "SELECT count(*) FROM main.sqlite_schema WHERE name IN ('log_segment', 'log_entry')",
            [],
            |r| r.get::<_, i64>(0)
        )
        .unwrap(),
        0
    );
    assert!(w.prepare("SELECT log_segment FROM main.channel").is_err());
    assert!(
        world::log::current_id(&w, world::ChannelId(1))
            .unwrap()
            .is_none()
    );
    let stamp = world::meta::read(&w).unwrap();
    assert_eq!(stamp.schema, world::SCHEMA_VERSION);
    assert_eq!(stamp.app.as_deref(), Some(world::meta::APP_VERSION));
    w
}

#[test]
fn every_ladder_schema_is_brought_current_keeping_the_chat_and_dropping_the_prompt() {
    for schema in 1..=world::SCHEMA_VERSION {
        let d = Dir::new(&format!("ladder{schema}"));
        let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
        ladder_save(&src, schema, None);
        let original = std::fs::read(&src).unwrap();

        let report = convert(&src, &out, None, Some(&pack()), false).unwrap();
        assert_eq!(
            std::fs::read(&src).unwrap(),
            original,
            "original untouched, schema {schema}"
        );
        assert_eq!(
            d.files(),
            ["new.sqlite", "old.sqlite"],
            "no side files, schema {schema}"
        );
        assert_eq!(
            (report.source.schema, report.source.family),
            (schema, Family::Ladder)
        );
        assert_eq!(
            (report.dropped.log_segments, report.dropped.log_entries),
            if schema < 11 { (2, 2) } else { (0, 0) }
        );
        let bytes = std::fs::read(&out).unwrap();
        for marker in [
            "RULES TEXT",
            "PERSONA",
            "harness: clock line",
            "reply bytes",
        ] {
            assert!(
                !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
                "{schema} retained {marker}"
            );
        }
        assert_eq!(report.dropped.settings, ["prompt.tone"]);

        let w = assert_current(&out, None);
        assert_eq!(
            texts(&out, None),
            ["hello there", "hi, good to see you", "tea later?"],
            "schema {schema}"
        );
        for table in ["fact", "bond", "meter", "channel", "channel_participant"] {
            assert_eq!(count(&w, table), 1, "{table} from {schema}");
        }
        assert_eq!(
            count(&w, "settings"),
            3,
            "name, intensity and the voice stay"
        );
        let trust = world::bond::user_bond(&w, &world::PersonId::from("ann")).unwrap();
        assert_eq!((trust.trust, trust.trust_exact), (120, 120.0));
        if schema >= 2 {
            assert_eq!((count(&w, "seed"), count(&w, "session")), (1, 1));
        }
        // The daily events are gone from the layout, with their row.
        assert!(
            !crate::rules::tables(&w)
                .unwrap()
                .iter()
                .any(|t| t == "daily_event")
        );
        for (from, table) in [(5, "user_avatar"), (6, "picture"), (8, "channel_summary")] {
            if schema >= from {
                assert_eq!(count(&w, table), 1, "{table} from {schema}");
            }
        }
        let stamp = world::meta::read(&w).unwrap();
        assert_eq!(
            (stamp.pack.as_deref(), stamp.pack_version.as_deref()),
            (Some("demo"), Some("1.1.0"))
        );
        assert_eq!(stamp.pack_range.as_deref(), Some(">=1.0.0, <2.0.0"));
        assert_eq!(stamp.pack_fingerprint.as_deref(), Some("build-one"));
        if schema >= 8 {
            assert_eq!(
                w.query_row("SELECT value FROM save_meta WHERE key='stray'", [], |r| {
                    r.get::<_, String>(0)
                })
                .unwrap(),
                "x"
            );
        }
        // The summary a roll-over wrote is content and stays.
        if schema >= 8 {
            let s = world::log::last_summary(&w, world::ChannelId(1))
                .unwrap()
                .unwrap();
            assert_eq!(s.text, "they spoke about tea");
        }
        assert!(report.bytes_after > 0);
    }
}

#[test]
fn a_save_without_a_pack_records_the_app_only() {
    let d = Dir::new("nopack");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    ladder_save(&src, 7, None);
    convert(&src, &out, None, None, false).unwrap();
    let stamp = world::meta::peek(&out, None).unwrap();
    assert_eq!((stamp.app.is_some(), stamp.pack), (true, None));
}

#[test]
fn the_request_family_is_rebuilt_into_the_current_layout() {
    let d = Dir::new("request");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    request_save(&src, None);
    let original = std::fs::read(&src).unwrap();
    let report = convert(&src, &out, None, None, false).unwrap();
    assert_eq!(std::fs::read(&src).unwrap(), original);
    assert_eq!(report.source.family, Family::Request);
    assert_eq!(
        (report.converted.conclusions, report.converted.asks),
        (1, 1)
    );
    assert_eq!((report.seeds_dropped, report.sessions_dropped), (2, 1));
    assert!(report.dropped.settings.is_empty());

    let w = assert_current(&out, None);
    assert_eq!(
        world::settings::get::<i64>(&w, "old.thing").unwrap(),
        Some(1)
    );
    assert_eq!(texts(&out, None), ["hello there", "hi"]);
    assert_eq!(count(&w, "fact"), 2);
    let conclusion: (String, String) = w
        .query_row("SELECT kind, subject FROM fact WHERE id = 2", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    // A conclusion was a plain memory of the person's, about no one: an event now.
    assert_eq!(conclusion, ("event".into(), "none".into()));
    assert_eq!(
        (count(&w, "seed"), count(&w, "session"), count(&w, "meter")),
        (1, 1, 2)
    );
    let shapes: i64 = w
        .query_row("SELECT count(*) FROM meter WHERE shape = 'ask'", [], |r| {
            r.get(0)
        })
        .unwrap();
    assert_eq!(shapes, 0);
    let tables = crate::rules::tables(&w).unwrap();
    assert!(
        !tables.iter().any(|t| t == "task" || t.starts_with("old_")),
        "{tables:?}"
    );
    // The rebuilt file is the current layout, so the ladder family test and this agree.
    assert_eq!(ladder::family(&w).unwrap(), Family::Ladder);
}

#[test]
fn encrypted_saves_need_their_password_and_stay_encrypted_under_it() {
    for (name, build) in [
        (
            "ladder",
            (|p: &Path, k: Option<&str>| ladder_save(p, 7, k)) as fn(&Path, Option<&str>),
        ),
        ("ladder9", |p, k| ladder_save(p, 9, k)),
        ("request", |p, k| request_save(p, k)),
    ] {
        let d = Dir::new(&format!("cipher-{name}"));
        let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
        build(&src, Some("secret"));
        let original = std::fs::read(&src).unwrap();

        assert!(matches!(
            convert(&src, &out, Some("wrong"), None, false),
            Err(Failure::Locked)
        ));
        assert!(matches!(
            convert(&src, &out, None, None, false),
            Err(Failure::Locked)
        ));
        assert_eq!(
            d.files(),
            ["old.sqlite"],
            "a refused password leaves nothing"
        );

        convert(&src, &out, Some("secret"), Some(&pack()), false).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), original);
        assert!(world::cipher::is_encrypted(&out));
        assert!(matches!(
            world::check_file(&out, None),
            Err(world::Error::Locked)
        ));
        assert_current(&out, Some("secret"));
        assert_eq!(
            texts(&out, Some("secret")).len(),
            if name == "request" { 2 } else { 3 }
        );
    }
}

#[test]
fn a_dry_run_reports_what_a_real_run_does_and_keeps_nothing() {
    for build in [(|p: &Path| ladder_save(p, 7, None)) as fn(&Path), |p| {
        request_save(p, None)
    }] {
        let d = Dir::new("dry");
        let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
        build(&src);
        let original = std::fs::read(&src).unwrap();
        let dry = convert(&src, &out, None, None, true).unwrap();
        assert_eq!(d.files(), ["old.sqlite"]);
        assert_eq!(std::fs::read(&src).unwrap(), original);
        let real = convert(&src, &out, None, None, false).unwrap();
        assert_eq!(
            dry.to_string()
                .replace("dry run:", "converted:")
                .replace("would", "did"),
            real.to_string()
        );
        let text = dry.to_string();
        assert!(
            text.starts_with("dry run:") && text.contains("model log segments"),
            "{text}"
        );
    }
}

#[test]
fn a_current_save_needs_no_layout_step() {
    let d = Dir::new("current");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    ladder_save(&src, world::SCHEMA_VERSION, None);
    let report = convert(&src, &out, None, None, false).unwrap();
    assert!(report.steps.is_empty());
    assert!(report.to_string().contains("already schema"));
    assert_current(&out, None);
}

#[test]
fn a_failure_leaves_nothing_behind_and_an_existing_target_is_not_replaced() {
    let d = Dir::new("fail");
    let junk = d.path("junk.sqlite");
    std::fs::write(&junk, b"not a database at all").unwrap();
    let out = d.path("out.sqlite");
    assert!(convert(&junk, &out, None, None, false).is_err());
    assert_eq!(d.files(), ["junk.sqlite"]);

    // A database that is not a world, and an empty one.
    let other = d.path("other.sqlite");
    Connection::open(&other)
        .unwrap()
        .execute_batch("CREATE TABLE t(x); PRAGMA user_version = 3;")
        .unwrap();
    assert!(
        convert(&other, &out, None, None, false)
            .unwrap_err_text()
            .contains("not a world")
    );
    assert!(!out.exists());

    let src = d.path("old.sqlite");
    ladder_save(&src, 7, None);
    std::fs::write(&out, b"mine").unwrap();
    assert!(convert(&src, &out, None, None, false).is_err());
    assert_eq!(std::fs::read(&out).unwrap(), b"mine");
}

trait ErrText {
    fn unwrap_err_text(self) -> String;
}

impl<T> ErrText for Result<T, Failure> {
    fn unwrap_err_text(self) -> String {
        match self {
            Err(Failure::Other(e)) => format!("{e:#}"),
            Err(Failure::Locked) => "locked".into(),
            Ok(_) => panic!("expected a failure"),
        }
    }
}

#[test]
fn a_save_from_a_newer_schema_is_refused() {
    let d = Dir::new("newer");
    let src = d.path("future.sqlite");
    ladder_save(&src, world::SCHEMA_VERSION, None);
    Connection::open(&src)
        .unwrap()
        .pragma_update(None, "user_version", world::SCHEMA_VERSION + 1)
        .unwrap();
    let why = convert(&src, &d.path("o.sqlite"), None, None, false).unwrap_err_text();
    assert!(why.contains("newer"), "{why}");
    assert_eq!(d.files(), ["future.sqlite"]);
}

#[test]
fn a_conversion_that_fails_midway_changes_nothing() {
    // A step that cannot apply (a clashing column) fails the run and leaves no output.
    let d = Dir::new("midway");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    ladder_save(&src, 3, None);
    Connection::open(&src)
        .unwrap()
        .execute_batch("ALTER TABLE channel ADD COLUMN avatar TEXT;")
        .unwrap();
    assert!(convert(&src, &out, None, None, false).is_err());
    assert_eq!(d.files(), ["old.sqlite"]);
}

#[test]
fn in_place_keeps_the_original_as_a_backup() {
    let d = Dir::new("inplace");
    let src = d.path("default.sqlite");
    ladder_save(&src, 7, None);
    let original = std::fs::read(&src).unwrap();
    migrate(&src, &src, None, Some(&pack()), false, true, None).unwrap();
    assert_eq!(std::fs::read(backup_of(&src)).unwrap(), original);
    assert_eq!(
        world::meta::peek(&src, None).unwrap().schema,
        world::SCHEMA_VERSION
    );
    let current = std::fs::read(&src).unwrap();
    assert!(migrate(&src, &src, None, None, false, true, None).is_err());
    assert_eq!(std::fs::read(&src).unwrap(), current);
    assert_eq!(std::fs::read(backup_of(&src)).unwrap(), original);
}

#[test]
fn the_help_carries_the_keep_convert_drop_table() {
    use clap::CommandFactory;
    let help = crate::Args::command().render_long_help().to_string();
    for word in [
        "Kept as they are",
        "Converted",
        "Dropped",
        "log_segment",
        "--dry-run",
        "--in-place",
    ] {
        assert!(help.contains(word), "{word}");
    }
}

/// One row of the converted `fact` table.
#[derive(Debug, PartialEq)]
struct Row {
    kind: String,
    subject: String,
    owner: Option<String>,
    due: Option<i64>,
    delivered: i64,
    outcome: Option<String>,
}

fn fact_row(w: &Connection, id: i64) -> Option<Row> {
    w.query_row(
        "SELECT kind, subject, owner, due, delivered, outcome FROM fact WHERE id = ?1",
        [id],
        |r| {
            Ok(Row {
                kind: r.get(0)?,
                subject: r.get(1)?,
                owner: r.get(2)?,
                due: r.get(3)?,
                delivered: r.get(4)?,
                outcome: r.get(5)?,
            })
        },
    )
    .ok()
}

/// Memories as 1.1.x wrote them: every case the last step has a rule for.
fn memory_rows(path: &Path) {
    let conn = Connection::open(path).unwrap();
    conn.pragma_update(None, "foreign_keys", true).unwrap();
    conn.execute_batch(
        "DELETE FROM daily_event;
         DELETE FROM fact;
         INSERT INTO fact(id, author, audience_kind, audience_ref, kind, about_kind, about_ref,
                          due, delivered, outcome, text, created_at, trust_delta, expires) VALUES
         (1, 'ann', 'participants', '1', 'commitment', NULL, NULL, 1000, 1, 'kept', 'brought up', 1, NULL, NULL),
         (2, 'ann', 'participants', '1', 'commitment', NULL, NULL, 2000, 0, NULL, 'waiting', 2, NULL, NULL),
         (3, 'ann', 'participants', '1', 'commitment', NULL, NULL, 3000, 1, 'lapsed', 'lapsed one', 3, NULL, NULL),
         (4, 'ann', 'participants', '1', 'commitment', NULL, NULL, NULL, 1, 'kept', 'done in the talk', 4, NULL, NULL),
         (5, 'ann', 'participants', '1', 'fact', 'user', NULL, NULL, 0, NULL, 'likes tea', 5, NULL, NULL),
         (6, 'ann', 'participants', '1', 'fact', NULL, NULL, NULL, 0, NULL, 'no subject', 6, NULL, NULL),
         (7, 'user', 'world', NULL, 'fact', NULL, NULL, NULL, 0, NULL, 'user wrote it', 7, NULL, NULL),
         (8, 'user', 'participants', '1', 'hurt', 'person', 'ann', NULL, 0, NULL, 'rude', 8, -15.0, NULL),
         (9, 'host', 'world', NULL, 'fact', NULL, NULL, NULL, 0, NULL, 'event, swept soon', 9, NULL, 5000),
         (10, 'host', 'world', NULL, 'fact', NULL, NULL, NULL, 0, NULL, 'event, linked', 10, NULL, NULL),
         (11, 'ann', 'participants', '1', 'fact', 'citation', '{\"page\":\"x\"}', NULL, 0, NULL, 'cited', 11, NULL, NULL),
         (12, 'ann', 'participants', '1', 'fact', 'person', 'bo', NULL, 0, NULL, 'about bo', 12, NULL, NULL),
         (13, 'ann', 'participants', '1', 'commitment', NULL, NULL, 4000, 1, NULL, 'delivered, no outcome', 13, NULL, NULL);
         INSERT INTO daily_event(id, day, at, title, text, fact) VALUES
             (1, '2026-03-02', 9, 'Tea', 'Tea on the deck.', 10),
             (2, '2026-03-03', 9, 'Rain', 'It rained.', NULL);
         INSERT INTO seed(person, kind, ref, created_at) VALUES
             ('ann', 'commitment', '1', 1), ('ann', 'event', '9', 2), ('ann', 'memory', '5', 3);
         INSERT INTO session(channel, person, cause, opened_at, last_at) VALUES
             (1, 'ann', 'commitment', 5, 6);
         INSERT INTO settings VALUES ('events.per_day', '2'), ('events.tried', '99');",
    )
    .unwrap();
}

#[test]
fn memories_are_sorted_into_classes_and_the_daily_events_go() {
    for schema in [7, 9] {
        let d = Dir::new(&format!("memories{schema}"));
        let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
        ladder_save(&src, schema, None);
        memory_rows(&src);
        let report = convert(&src, &out, None, None, false).unwrap();
        let m = &report.memory;
        assert_eq!(
            (m.plans, m.plans_raised, m.events_from_commitments),
            (4, 2, 1),
            "schema {schema}"
        );
        // 5 and 7 stay facts; 6, 11 and 12 become events.
        assert_eq!((m.facts_kept, m.events_from_facts, m.hurts), (2, 3, 1));
        assert_eq!((m.event_facts, m.daily_events, m.event_seeds), (2, 2, 1));
        assert_eq!(
            report.dropped.settings,
            ["events.per_day", "events.tried", "prompt.tone"]
        );

        let w = assert_current(&out, None);
        let row = |kind: &str,
                   subject: &str,
                   owner: Option<&str>,
                   due: Option<i64>,
                   delivered: i64,
                   outcome: Option<&str>| Row {
            kind: kind.into(),
            subject: subject.into(),
            owner: owner.map(Into::into),
            due,
            delivered,
            outcome: outcome.map(String::from),
        };
        let want = [
            (
                1,
                row("plan", "none", Some("both"), Some(1000), 1, Some("raised")),
            ),
            (2, row("plan", "none", Some("both"), Some(2000), 0, None)),
            (
                3,
                row("plan", "none", Some("both"), Some(3000), 1, Some("lapsed")),
            ),
            (4, row("event", "none", None, None, 1, None)),
            (5, row("fact", "user", None, None, 0, None)),
            (6, row("event", "none", None, None, 0, None)),
            (7, row("fact", "user", None, None, 0, None)),
            (8, row("hurt", "person:ann", None, None, 0, None)),
            (11, row("event", "none", None, None, 0, None)),
            (12, row("event", "person:bo", None, None, 0, None)),
            (
                13,
                row("plan", "none", Some("both"), Some(4000), 1, Some("raised")),
            ),
        ];
        for (id, expected) in want {
            assert_eq!(
                fact_row(&w, id),
                Some(expected),
                "fact {id}, schema {schema}"
            );
        }
        // The world facts that told of a daily event are gone, and nothing points at them.
        assert!(fact_row(&w, 9).is_none() && fact_row(&w, 10).is_none());
        // A hurt keeps the trust it took, so deleting it still gives that back.
        let delta: f64 = w
            .query_row("SELECT trust_delta FROM fact WHERE id = 8", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(delta, -15.0);
        // Openings and sessions say plan; the event opening is gone.
        let kinds: Vec<String> = w
            .prepare("SELECT kind FROM seed ORDER BY kind")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect();
        assert_eq!(kinds, ["memory", "plan", "words"]);
        let cause: String = w
            .query_row(
                "SELECT cause FROM session WHERE person = 'ann' AND cause <> 'addressed'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(cause, "plan");
        assert!(
            !crate::rules::tables(&w)
                .unwrap()
                .iter()
                .any(|t| t == "daily_event")
        );

        // The app reads what came across: the plans are what it raises and asks about.
        let open: Vec<i64> = world::fact::all(&w, false)
            .unwrap()
            .into_iter()
            .filter(world::fact::is_open)
            .map(|f| f.id.0)
            .collect();
        assert_eq!(open, [1, 2, 13]);
        let due: Vec<i64> = world::fact::due_plans(&w, 10_000)
            .unwrap()
            .into_iter()
            .map(|f| f.id.0)
            .collect();
        assert_eq!(due, [2]);

        // The report says all of it.
        let text = report.to_string();
        for line in [
            "4 commitments -> plans (owner both; 2 brought up -> raised)",
            "1 commitments with no due time -> events",
            "2 daily events, 2 world facts that told of them, 1 openings of the removed kind event",
        ] {
            assert!(text.contains(line), "{line}\n{text}");
        }
    }
}

#[test]
fn a_save_already_at_the_current_schema_is_not_sorted_again() {
    let d = Dir::new("sorted");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    ladder_save(&src, world::SCHEMA_VERSION, None);
    let report = convert(&src, &out, None, None, false).unwrap();
    assert_eq!(report.memory, crate::memory::Memory::default());
    let w = assert_current(&out, None);
    // The fixture's fact was written by a person about no one; the step did not run on it.
    assert_eq!(fact_row(&w, 1).unwrap().kind, "fact");
}

#[test]
fn migration_preserves_dependencies_and_cannot_rebind_a_named_save() {
    let d = Dir::new("binding");
    let (src, out) = (d.path("old.sqlite"), d.path("new.sqlite"));
    ladder_save(&src, 9, None);
    let conn = rusqlite::Connection::open(&src).unwrap();
    conn.execute_batch("INSERT INTO save_meta VALUES ('pack_range', '>=1.0.0, <2.0.0'), ('pack_fingerprint', 'old');").unwrap();
    drop(conn);
    let mut other = pack();
    other.0.pack = Some("foreign".into());
    assert!(convert(&src, &out, None, Some(&other), false).is_err());
    assert!(!out.exists());
    convert(&src, &out, None, None, false).unwrap();
    let stamp = world::meta::peek(&out, None).unwrap();
    assert_eq!(stamp.pack_range.as_deref(), Some(">=1.0.0, <2.0.0"));
    assert_eq!(stamp.pack_fingerprint.as_deref(), Some("old"));
}

#[test]
fn unknown_plugin_preferences_survive_migration_without_any_plugin() {
    let d = Dir::new("plugin");
    let src = d.path("src.sqlite");
    let out = d.path("out.sqlite");
    ladder_save(&src, world::SCHEMA_VERSION, None);
    let db = World::open_existing(&src, None).unwrap();
    world::plugin_state::replace(
        &db,
        "uninstalled",
        &serde_json::Value::Null,
        99,
        &serde_json::json!({"v":42}),
    )
    .unwrap();
    drop(db);
    convert(&src, &out, None, None, false).unwrap();
    let migrated = World::open_existing(&out, None).unwrap();
    assert_eq!(
        world::plugin_state::read(&migrated, "uninstalled").unwrap(),
        serde_json::json!({"version":99,"data":{"v":42}})
    );
}

#[test]
fn optional_fields_survive_migration_and_export() {
    let d = Dir::new("extensions");
    let src = d.path("before.sqlite");
    let out = d.path("current.sqlite");
    let copy = d.path("export.sqlite");
    ladder_save(&src, 10, None);
    let db = Connection::open(&src).unwrap();
    db.execute_batch(r#"
        ALTER TABLE channel ADD COLUMN unread TEXT DEFAULT 'future';
        ALTER TABLE channel ADD COLUMN participant TEXT DEFAULT 'unrelated';
        ALTER TABLE message ADD COLUMN future TEXT;
        UPDATE message SET future='kept', attachment='{"new_flag":{"k":true},"picture":"h"}' WHERE id=1;
        INSERT INTO settings VALUES ('future.preference','{"v":17}');
        INSERT INTO save_meta VALUES ('future.metadata','preserved');
        CREATE TABLE future_detail(id INTEGER PRIMARY KEY, extra TEXT);
        INSERT INTO future_detail VALUES(1, 'test');
    "#).unwrap();
    drop(db);
    convert(&src, &out, None, None, false).unwrap();
    let w = World::open_existing(&out, None).unwrap();
    world::settings::set_user_name(&w, Some("new name")).unwrap();
    world::meta::write(&w, "1.3.0", None).unwrap();
    world::copy_file(&out, &copy, None).unwrap();
    let c = World::open_existing(&copy, None).unwrap();
    let select = |sql| c.query_row(sql, [], |r| r.get::<_, String>(0)).unwrap();
    assert_eq!(select("SELECT future FROM message WHERE id=1"), "kept");
    assert_eq!(
        select("SELECT value FROM save_meta WHERE key='future.metadata'"),
        "preserved"
    );
    assert_eq!(select("SELECT extra FROM future_detail"), "test");
    assert_eq!(
        select("SELECT value FROM settings WHERE key='future.preference'"),
        r#"{"v":17}"#
    );
    let summary = world::channel::summaries(&c).unwrap().pop().unwrap();
    assert_eq!(summary.unread, 1);
    assert_eq!(summary.channel.person().unwrap().as_str(), "ann");
    let m = world::message::get(&c, world::MessageId(1)).unwrap();
    assert_eq!(m.attachment.unwrap()["new_flag"]["k"], true);
}

#[test]
fn legacy_rebuilds_preserve_optional_columns_by_key() {
    for family in [Family::Ladder, Family::Request] {
        let dir = Dir::new(&format!("extra-{family:?}"));
        let src = dir.path("old.sqlite");
        let out = dir.path("new.sqlite");
        match family {
            Family::Request => request_save(&src, None),
            Family::Ladder => ladder_save(&src, 9, None),
        }
        let db = Connection::open(&src).unwrap();
        db.execute_batch(
            r#"
            CREATE TABLE extra_info(id INTEGER PRIMARY KEY);
            CREATE INDEX extra_idx ON extra_info(id);
            INSERT INTO extra_info VALUES(42);
            ALTER TABLE fact ADD COLUMN "extra""note" TEXT;
            UPDATE fact SET "extra""note"='note' WHERE id=1;
            ALTER TABLE seed ADD COLUMN optional BLOB;
            UPDATE seed SET optional=x'00ab' WHERE id=1;
            ALTER TABLE session ADD COLUMN ext INTEGER;
            UPDATE session SET ext=73 WHERE id=1;
            ALTER TABLE bond ADD COLUMN future REAL;
            UPDATE bond SET future=1.2;
        "#,
        )
        .unwrap();
        drop(db);
        convert(&src, &out, None, None, false).unwrap();
        let db = assert_current(&out, None);
        assert_eq!(
            db.query_row(r#"SELECT "extra""note" FROM fact WHERE id=1"#, [], |r| {
                r.get::<_, String>(0)
            })
            .unwrap(),
            "note"
        );
        assert_eq!(
            db.query_row("SELECT optional FROM seed WHERE id=1", [], |r| r
                .get::<_, Vec<u8>>(0))
                .unwrap(),
            vec![0, 0xab]
        );
        assert_eq!(
            db.query_row("SELECT ext FROM session WHERE id=1", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            73
        );
        assert_eq!(
            db.query_row("SELECT future FROM bond", [], |r| r.get::<_, f64>(0))
                .unwrap(),
            1.2
        );
        assert_eq!(
            db.query_row("SELECT id FROM extra_info INDEXED BY extra_idx", [], |r| {
                r.get::<_, i64>(0)
            })
            .unwrap(),
            42
        );
    }
}

#[test]
fn old_withdrawals_retire_only_context_that_could_restate_them() {
    use world::{ChannelId, log, message};
    let dir = Dir::new("withdrawals");
    let (src, out) = (dir.path("old.sqlite"), dir.path("new.sqlite"));
    ladder_save(&src, 10, None);
    Connection::open(&src)
        .unwrap()
        .execute_batch(
            "UPDATE fact SET retracted=1;
         INSERT INTO channel(id,kind,origin) VALUES (2,'direct','user'),(3,'group','user');
         INSERT INTO channel_participant VALUES (2,'bo'), (3,'ann'), (3,'bo');
         INSERT INTO message(channel,author,text,at) VALUES
             (2,'bo','unrelated',10),(3,'ann','stale',10);
         INSERT INTO channel_summary(channel,at,text) VALUES
             (2,11,'unrelated'),(3,11,'stale');",
        )
        .unwrap();
    convert(&src, &out, None, None, false).unwrap();
    let w = assert_current(&out, None);
    for ch in [ChannelId(1), ChannelId(3)] {
        assert!(log::last_summary(&w, ch).unwrap().is_none());
        assert!(
            message::context_history(&w, ch, None, 5)
                .unwrap()
                .is_empty()
        );
        assert!(!message::history(&w, ch, None, 5).unwrap().is_empty());
    }
    assert!(log::last_summary(&w, ChannelId(2)).unwrap().is_some());
    assert_eq!(
        message::context_history(&w, ChannelId(2), None, 5)
            .unwrap()
            .len(),
        1
    );
}

#[test]
fn existing_sidecars_and_legacy_staging_names_are_never_recycled() {
    let d = Dir::new("occupied");
    let src = d.path("old.sqlite");
    let out = d.path("new.sqlite");
    let part = crate::snapshot::side(&out, &format!(".part-{}", std::process::id()));
    std::fs::write(&part, b"existing staging file").unwrap();
    ladder_save(&src, 7, None);
    for suffix in ["-wal", "-shm", "-journal"] {
        let path = crate::snapshot::side(&out, suffix);
        std::fs::write(&path, b"existing").unwrap();
        convert(&src, &out, None, None, true).unwrap();
        assert!(convert(&src, &out, None, None, false).is_err());
        assert!(!out.exists());
        assert_eq!(std::fs::read(&path).unwrap(), b"existing");
        std::fs::remove_file(path).unwrap();
    }
    convert(&src, &out, None, None, false).unwrap();
    assert_eq!(std::fs::read(&part).unwrap(), b"existing staging file");
}

#[test]
fn clients_prevent_replacement_and_changed_snapshots_are_detected() {
    let d = Dir::new("reserved");
    let src = d.path("old.sqlite");
    ladder_save(&src, 7, None);
    let before = std::fs::read(&src).unwrap();
    let lock = save_store::lock::SaveLock::shared(&src).unwrap();
    assert!(migrate(&src, &src, None, None, false, true, None).is_err());
    assert!(!backup_of(&src).exists());
    assert_eq!(std::fs::read(&src).unwrap(), before);
    drop(lock);
    let snap = crate::snapshot::Snapshot::copy(&src, &d.path("snap")).unwrap();
    std::fs::write(crate::snapshot::side(&src, "-journal"), b"changed").unwrap();
    assert!(snap.verify(&src).is_err());
}

#[test]
fn committed_wal_rows_are_copied_for_plain_and_encrypted_saves() {
    for key in [None, Some("temporary")] {
        let d = Dir::new("wal");
        let src = d.path("old.sqlite");
        let out = d.path("new.sqlite");
        ladder_save(&src, 7, key);
        let db = world::cipher::connect_existing(&src, key).unwrap();
        db.execute_batch(
            "PRAGMA journal_mode=WAL; INSERT INTO settings VALUES ('future.wal','true'); INSERT INTO message(id,channel,author,text,at) VALUES(4,1,'ann','WAL-only reply',300);",
        )
        .unwrap();
        let before = std::fs::read(&src).unwrap();
        let wal = crate::snapshot::side(&src, "-wal");
        let original = std::fs::read(&wal).unwrap();
        assert!(!original.is_empty());
        convert(&src, &out, key, None, false).unwrap();
        assert_eq!(std::fs::read(&src).unwrap(), before);
        assert_eq!(std::fs::read(&wal).unwrap(), original);
        let opened = World::open_existing(&out, key).unwrap();
        assert_eq!(
            world::message::get(&opened, world::MessageId(4))
                .unwrap()
                .text,
            "WAL-only reply"
        );
        assert_eq!(
            world::settings::get::<bool>(&opened, "future.wal").unwrap(),
            Some(true)
        );
    }
}
