//! Saves on disk: `$SERMO_HOME/saves/<name>.sqlite`, one world each. Everything here
//! works on files and knows nothing of which save a process has open; the engine adds
//! that rule (the open save is not deleted, and a switch needs the agent idle).

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use world::clock::Now;
use world::staging::StagedDatabase;

use crate::home::Home;
use crate::lock::{Catalog, Exclusive, SaveLock};
use crate::update;
use api::error::{ApiError, ApiResult};
use api::views::{SaveInfo, SaveState, VersionChange, VersionStamp};
use projection::convert::{self, world_err};

/// Longest save name, in characters.
const NAME_MAX: usize = 48;

fn io(e: impl std::fmt::Display) -> ApiError {
    ApiError::Io {
        detail: e.to_string(),
    }
}

fn invalid(field: &str) -> ApiError {
    ApiError::Invalid {
        field: field.into(),
    }
}

/// A name that is safe as a file name on every platform and reads as a name: no path
/// separators, no leading dot or edge spaces, no control characters.
pub fn valid_name(name: &str) -> bool {
    let n = name.chars().count();
    (1..=NAME_MAX).contains(&n)
        && name == name.trim()
        && !name.starts_with('.')
        && !name
            .chars()
            .any(|c| c.is_control() || "/\\:*?\"<>|".contains(c))
}

fn check_name(name: &str) -> ApiResult<()> {
    if valid_name(name) {
        Ok(())
    } else {
        Err(invalid("name"))
    }
}

/// The save called `name`, which must exist.
pub fn path_of(home: &Home, name: &str) -> ApiResult<PathBuf> {
    check_name(name)?;
    let path = home.save_path(name);
    if path.is_file() {
        Ok(path)
    } else {
        Err(ApiError::NotFound)
    }
}

/// Whether a save of this name exists, ignoring case: two saves differing only by case
/// would be one on a case-insensitive file system.
fn taken(home: &Home, name: &str) -> bool {
    let want = name.to_lowercase();
    names(home).iter().any(|n| n.to_lowercase() == want)
}

fn names(home: &Home) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(home.saves()) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            let name = e.file_name().into_string().ok()?;
            let stem = name.strip_suffix(".sqlite")?;
            (valid_name(stem) && e.path().is_file()).then(|| stem.to_owned())
        })
        .collect()
}

/// Count only a save's own database and exact SQLite sidecars. A backup
/// such as a.sqlite.bak or an orphaned journal does not name a playable save.
fn save_bytes(path: &Path) -> u64 {
    SAVE_FILES
        .into_iter()
        .filter_map(|suffix| sidecar(path, suffix).symlink_metadata().ok())
        .filter(std::fs::Metadata::is_file)
        .map(|file| file.len())
        .sum()
}

/// Per-save disk usage in bytes, largest first. Resolve names with the
/// picker rules so a name containing ".sqlite" is kept in full.
pub fn sizes(home: &Home) -> Vec<(String, u64)> {
    let mut sizes: Vec<_> = names(home)
        .into_iter()
        .map(|name| {
            let bytes = save_bytes(&home.save_path(&name));
            (name, bytes)
        })
        .collect();
    sizes.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    sizes
}

fn ms(t: SystemTime) -> Option<i64> {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

/// A path as a shell takes it, quoted only when it has to be.
fn shell_word(path: &Path) -> String {
    let text = path.display().to_string();
    let plain = !text.is_empty()
        && text.chars().all(|c| {
            c.is_ascii_alphanumeric() || "_-./:@%+=,~".contains(c) || (cfg!(windows) && c == '\\')
        });
    if plain {
        text
    } else if cfg!(windows) {
        format!("\"{text}\"")
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

/// The exact command that brings the save at `path` up to this build's format. The tool
/// keeps the original beside it as `<file>.bak`.
pub fn migrate_command(path: &Path) -> String {
    format!("sermo-migrate {} --in-place", shell_word(path))
}

/// A world error met while opening the save at `path`: the refusals of a save in another
/// format name the command to run.
pub fn open_err(path: &Path, e: world::Error) -> ApiError {
    match e {
        world::Error::Old { .. } => ApiError::NeedsMigration {
            command: migrate_command(path),
        },
        other => world_err(other),
    }
}

/// What a file says about itself, and whether this build can open it. `key`: the password
/// entered for it, if any.
pub fn inspect(path: &Path, key: Option<&str>) -> (Option<VersionStamp>, SaveState) {
    use world::meta::Fit;
    match world::meta::peek(path, key) {
        Ok(stamp) => {
            let state = match stamp.fit() {
                Fit::Empty | Fit::Current => SaveState::Ready,
                Fit::Old => SaveState::NeedsMigration,
                Fit::Newer => SaveState::Newer,
            };
            (Some(stamp_view(stamp)), state)
        }
        Err(world::Error::Locked) if world::cipher::is_encrypted(path) => (None, SaveState::Locked),
        Err(_) => (None, SaveState::Unreadable),
    }
}

/// Every save, the most recently played first. A write-ahead log newer than the file
/// counts: a save last opened by an older build keeps its play there until a checkpoint.
/// `password` gives the password entered for a save, which lets an encrypted one be read.
pub fn list(
    home: &Home,
    current: &str,
    now: Now,
    password: impl Fn(&str) -> Option<String>,
) -> Vec<SaveInfo> {
    let mut rows: Vec<(Option<i64>, SaveInfo)> = names(home)
        .into_iter()
        .map(|name| {
            let path = home.save_path(&name);
            let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
            let wal = sidecar(&path, "-wal");
            let at = [modified(&path), modified(&wal)]
                .into_iter()
                .flatten()
                .max()
                .and_then(ms);
            let size = save_bytes(&path);
            let encrypted = world::cipher::is_encrypted(&path);
            let key = password(&name).filter(|_| encrypted);
            let (stamp, state) = inspect(&path, key.as_deref());
            let info = SaveInfo {
                current: name == current,
                encrypted,
                size_kb: u32::try_from(size.div_ceil(1024)).unwrap_or(u32::MAX),
                played_at: at.map(|a| convert::ts(a, now.offset_min)),
                command: (state == SaveState::NeedsMigration).then(|| migrate_command(&path)),
                name,
                stamp,
                state,
            };
            (at, info)
        })
        .collect();
    rows.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
    rows.into_iter().map(|(_, info)| info).collect()
}

/// How the versions a save recorded differ from the running ones. A file with no schema
/// yet (empty) has nothing to differ. A save of another schema is told by that alone. The
/// pack is compared only when a corpus is open.
pub fn changes(saved: &VersionStamp, running: &VersionStamp) -> Vec<VersionChange> {
    let mut out = Vec::new();
    if saved.schema == 0 {
        return out;
    }
    // A save of another format cannot be loaded, so its versions are not the question.
    if saved.schema < running.schema {
        return vec![VersionChange::NeedsMigration];
    }
    if saved.schema > running.schema {
        return vec![VersionChange::NewerSchema];
    }
    match (saved.app.as_deref(), running.app.as_deref()) {
        (None, _) => out.push(VersionChange::Unrecorded),
        (Some(then), Some(now)) if then != now => out.push(if update::is_newer(then, now) {
            VersionChange::NewerApp
        } else if update::is_newer(now, then) {
            VersionChange::OlderApp
        } else {
            VersionChange::OtherApp
        }),
        _ => {}
    }
    if let Some(conflict) = projection::compatibility::pack_conflict(saved, running) {
        out.push(conflict);
    } else if saved.pack.is_some() && saved.pack == running.pack {
        if saved.pack_version != running.pack_version {
            out.push(VersionChange::OtherPackVersion);
        } else if let (Some(old), Some(new)) = (&saved.pack_fingerprint, &running.pack_fingerprint)
            && old != new
        {
            out.push(VersionChange::OtherPackBuild);
        }
    }
    out
}

pub use projection::compatibility::stamp_view;

pub(crate) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut file = path.as_os_str().to_owned();
    file.push(suffix);
    file.into()
}

fn read_save(home: &Home, name: &str) -> ApiResult<(PathBuf, SaveLock)> {
    check_name(name)?;
    let path = path_of(home, name)?;
    let read = SaveLock::shared(&path)?;
    Ok((path_of(home, name)?, read))
}

fn remove_journals(path: &Path) -> ApiResult<()> {
    for suffix in SAVE_FILES.into_iter().filter(|s| !s.is_empty()) {
        match std::fs::remove_file(sidecar(path, suffix)) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(io(e)),
        }
    }
    Ok(())
}

/// The early name check is a convenience. Publication decides which writer wins.
fn publish_new(
    home: &Home,
    name: &str,
    build: impl FnOnce(&Path) -> ApiResult<()>,
) -> ApiResult<()> {
    let destination = home.save_path(name);
    let part = StagedDatabase::new(&destination).map_err(io)?;
    build(part.path())?;
    let catalog = Catalog::reserve(&destination)?;
    if taken(home, name) {
        return Err(ApiError::Exists);
    }
    let _lock = SaveLock::exclusive(&destination, &catalog)?;
    remove_journals(&destination)?;
    part.publish_new().map_err(|e| match e.kind() {
        std::io::ErrorKind::AlreadyExists => ApiError::Exists,
        _ => io(e),
    })
}

/// An empty save.
pub fn create(home: &Home, name: &str) -> ApiResult<()> {
    check_name(name)?;
    if taken(home, name) {
        return Err(ApiError::Exists);
    }
    publish_new(home, name, |part| {
        world::World::open(part).map(drop).map_err(world_err)
    })
}

/// A consistent copy of `from` as a new save `to`, under the same `key` (its password).
pub fn copy(home: &Home, from: &str, to: &str, key: Option<&str>) -> ApiResult<()> {
    let (src, _read) = read_save(home, from)?;
    check_name(to)?;
    if taken(home, to) {
        return Err(ApiError::Exists);
    }
    publish_new(home, to, |part| {
        world::copy_file(&src, part, key).map_err(world_err)
    })
}

/// A consistent copy of the save `name` of `home` as the save of the same name in `dest`,
/// under the same `key`. `dest` must not have it.
pub fn copy_into(home: &Home, name: &str, dest: &Home, key: Option<&str>) -> ApiResult<()> {
    let (src, _read) = read_save(home, name)?;
    if taken(dest, name) {
        return Err(ApiError::Exists);
    }
    std::fs::create_dir_all(dest.saves()).map_err(io)?;
    publish_new(dest, name, |part| {
        world::copy_file(&src, part, key).map_err(world_err)
    })
}

/// The names of the saves in `home`.
pub fn all_names(home: &Home) -> Vec<String> {
    names(home)
}

/// Exclusive permission to modify one existing save. A successful rename moves
/// the permission to the new name. Deleting or downgrading consumes it.
///
/// ```compile_fail,E0382
/// fn reuse(lease: save_store::saves::LockedSave<'_>) {
///     let _shared = lease.downgrade().unwrap();
///     lease.delete().unwrap();
/// }
/// ```
pub struct LockedSave<'a> {
    home: &'a Home,
    name: String,
    lock: Exclusive,
    catalog: Catalog,
}

impl<'a> LockedSave<'a> {
    pub fn acquire(home: &'a Home, name: &str) -> ApiResult<Self> {
        let path = path_of(home, name)?;
        let catalog = Catalog::reserve(&path)?;
        let lock = SaveLock::exclusive(&path, &catalog)?;
        Self::checked(home, name, lock, catalog)
    }

    pub fn upgrade(home: &'a Home, name: &str, held: &mut Option<SaveLock>) -> ApiResult<Self> {
        let path = path_of(home, name)?;
        let catalog = Catalog::reserve(&path)?;
        let lock = SaveLock::upgrade(&path, held, &catalog)?;
        Self::checked(home, name, lock, catalog)
    }

    fn checked(home: &'a Home, name: &str, lock: Exclusive, catalog: Catalog) -> ApiResult<Self> {
        // A different process may have moved the file before the lock was taken.
        path_of(home, name)?;
        Ok(Self {
            home,
            name: name.to_owned(),
            lock,
            catalog,
        })
    }

    pub fn path(&self) -> PathBuf {
        self.home.save_path(&self.name)
    }

    pub fn downgrade(self) -> ApiResult<SaveLock> {
        self.lock.downgrade()
    }

    pub fn rename(&mut self, to: &str) -> ApiResult<()> {
        check_name(to)?;
        if self.name == to {
            return Ok(());
        }
        let src = self.path();
        let dest = self.home.save_path(to);
        let want = to.to_lowercase();
        let other = names(self.home)
            .iter()
            .any(|n| n != &self.name && n.to_lowercase() == want);
        if other {
            return Err(ApiError::Exists);
        }
        // Case-only renames can already hold the destination's lock.
        let destination = if same_file(&src, &dest) {
            None
        } else {
            let next = SaveLock::exclusive(&dest, &self.catalog)?;
            if dest.exists() {
                return Err(ApiError::Exists);
            }
            Some(next)
        };
        move_group(&src, &dest, destination.is_none())?;
        if let Some(next) = destination {
            std::mem::replace(&mut self.lock, next).retire();
        } else {
            self.lock.rename_in_place(dest);
        }
        self.name = to.to_owned();
        Ok(())
    }

    pub fn delete(self) -> ApiResult<()> {
        let path = self.path();
        std::fs::remove_file(&path).map_err(io)?;
        remove_journals(&path)?;
        self.lock.retire();
        Ok(())
    }
}

// Move the database last so its new name is visible only with its journals.
const SAVE_FILES: [&str; 4] = ["-wal", "-shm", "-journal", ""];

pub(crate) fn vacant(path: &Path) -> ApiResult<()> {
    for suffix in SAVE_FILES {
        match sidecar(path, suffix).symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (),
            Err(e) => return Err(io(e)),
            Ok(_) => return Err(ApiError::Exists),
        }
    }
    Ok(())
}

fn move_one(from: &Path, to: &Path, case_only: bool) -> ApiResult<()> {
    if case_only {
        if !same_file(from, to) {
            return Err(ApiError::Exists);
        }
        return std::fs::rename(from, to).map_err(io);
    }
    // Use the same exclusive rename as staged publication. A failed move
    // must NEVER let TempPath remove an existing save when it drops.
    let mut original = tempfile::TempPath::try_from_path(from).map_err(io)?;
    original.disable_cleanup(true);
    original
        .persist_noclobber(to)
        .map_err(|e| match e.error.kind() {
            std::io::ErrorKind::AlreadyExists => ApiError::Exists,
            _ => io(e.error),
        })?;
    Ok(())
}

pub(crate) fn move_files(src: &Path, dest: &Path) -> ApiResult<()> {
    move_group(src, dest, false)
}

fn move_group(src: &Path, dest: &Path, case_only: bool) -> ApiResult<()> {
    if !case_only {
        // Also reject orphaned journals absent from the source group.
        vacant(dest)?;
    }
    let mut moved = Vec::new();
    let result = SAVE_FILES.into_iter().try_for_each(|suffix| {
        let from = sidecar(src, suffix);
        let to = sidecar(dest, suffix);
        match from.symlink_metadata() {
            Err(e) if !suffix.is_empty() && e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(());
            }
            Err(e) => return Err(io(e)),
            Ok(m) if !m.is_file() => return Err(invalid("path")),
            Ok(_) => (),
        }
        move_one(&from, &to, case_only)?;
        moved.push((from, to));
        Ok(())
    });
    if let Err(error) = result {
        let mut failures = Vec::new();
        for (old, new) in moved.into_iter().rev() {
            if let Err(e) = move_one(&new, &old, case_only) {
                failures.push(format!("{} -> {} ({e})", new.display(), old.display()));
            }
        }
        if !failures.is_empty() {
            return Err(io(format!(
                "{error}. Could not restore {}",
                failures.join(", ")
            )));
        }
        return Err(error);
    }
    // A publisher may have claimed the old name, or a filesystem without
    // exclusive rename may have linked the destination without unlinking the
    // source. Keep the complete group together instead of returning a journal
    // to a different database.
    if !case_only && let Err(e) = vacant(src) {
        return Err(io(format!(
            "{} is not vacant after moving to {} ({e})",
            src.display(),
            dest.display()
        )));
    }
    Ok(())
}

/// Whether two paths are one file on disk (resolved paths agree, which on a
/// case-insensitive disk is how two spellings of a name meet).
fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

/// Write a consistent single-file copy of the save to `dest`, replacing a file there. An
/// encrypted save stays encrypted under the same password (`key`).
pub fn export(home: &Home, name: &str, dest: &Path, key: Option<&str>) -> ApiResult<()> {
    let (src, _read) = read_save(home, name)?;
    if dest.is_dir() || dest.file_name().is_none() {
        return Err(invalid("path"));
    }
    let parent = dest
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if std::fs::canonicalize(parent)
        .map_err(io)?
        .starts_with(std::fs::canonicalize(home.saves()).map_err(io)?)
        || same_file(&src, dest)
    {
        return Err(invalid("path"));
    }
    // An older format may still contain a complete request log. Never
    // publish that as a portable save. Preserve the existing destination.
    world::check_file(&src, key).map_err(|e| open_err(&src, e))?;
    let part = StagedDatabase::new(dest).map_err(io)?;
    world::copy_file(&src, part.path(), key).map_err(world_err)?;
    part.replace().map_err(io)
}

/// Bring a world database from `file` in as a new save; it must be at this build's schema.
/// `name` defaults to the file's name without its extension. An encrypted file needs its
/// `password` and keeps it. Returns the name used.
pub fn import(
    home: &Home,
    file: &Path,
    name: Option<&str>,
    password: Option<&str>,
) -> ApiResult<String> {
    let name = match name {
        Some(n) => n.to_owned(),
        None => file
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default()
            .to_owned(),
    };
    check_name(&name)?;
    if taken(home, &name) {
        return Err(ApiError::Exists);
    }
    if !file.is_file() {
        return Err(ApiError::NotFound);
    }
    world::check_file(file, password).map_err(|e| match e {
        world::Error::Invalid(_) => invalid("file"),
        world::Error::TooNew { .. } => ApiError::NewerSave,
        old @ world::Error::Old { .. } => open_err(file, old),
        // A file that is not even a database reads as locked: ask for the password, and a
        // wrong one then says so.
        other => world_err(other),
    })?;
    publish_new(home, &name, |part| {
        world::copy_file(file, part, password)
            .and_then(|()| world::check_file(part, password))
            .and_then(|()| world::World::open_with(part, password).map(drop))
            .map_err(world_err)
    })?;
    Ok(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(tag: &str) -> Home {
        let root = std::env::temp_dir().join(format!("sermo-saves-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = Home::new(root);
        home.create().unwrap();
        create(&home, "default").unwrap();
        home
    }

    fn done(home: &Home) {
        std::fs::remove_dir_all(home.root()).unwrap();
    }

    #[test]
    fn sizes_uses_the_final_extension_and_only_exact_sqlite_sidecars() {
        let h = home("sizes");
        let a = h.save_path("a");
        for (suffix, bytes) in [
            ("", 1),
            ("-wal", 2),
            ("-shm", 3),
            ("-journal", 4),
            (".bak", 99),
            ("-wal.bak", 99),
            (".part", 99),
        ] {
            std::fs::write(sidecar(&a, suffix), vec![0; bytes]).unwrap();
        }
        std::fs::write(h.save_path("a.sqlite"), [0; 11]).unwrap();
        std::fs::write(h.save_path("a.sqlite.copy"), [0; 11]).unwrap();
        std::fs::write(sidecar(&h.save_path("orphan"), "-wal"), [0; 99]).unwrap();
        std::fs::create_dir(h.save_path("directory")).unwrap();
        let mut usage = sizes(&h);
        usage.retain(|(name, _)| name != "default");
        assert_eq!(
            usage,
            [
                ("a.sqlite".into(), 11),
                ("a.sqlite.copy".into(), 11),
                ("a".into(), 10)
            ]
        );
        done(&h);
    }

    fn marker(home: &Home, name: &str, value: &str) {
        let w = world::World::open(home.save_path(name)).unwrap();
        w.execute(
            "INSERT OR REPLACE INTO settings VALUES ('user.name', ?1)",
            [format!("\"{value}\"")],
        )
        .unwrap();
    }

    fn marked(home: &Home, name: &str) -> Option<String> {
        let w = world::World::open(home.save_path(name)).unwrap();
        w.query_row(
            "SELECT value FROM settings WHERE key = 'user.name'",
            [],
            |r| r.get(0),
        )
        .ok()
    }

    fn at() -> Now {
        Now {
            ms: 0,
            offset_min: 0,
        }
    }

    fn stamp(app: Option<&str>, pack: Option<(&str, &str)>) -> VersionStamp {
        VersionStamp {
            app: app.map(Into::into),
            pack: pack.map(|p| p.0.into()),
            pack_version: pack.map(|p| p.1.into()),
            schema: 8,
            ..Default::default()
        }
    }

    #[test]
    fn versions_that_differ_are_named() {
        use VersionChange::*;
        let run = stamp(Some("1.2.0"), Some(("pk", "1.2.0")));
        assert!(changes(&run, &run).is_empty());
        assert_eq!(changes(&stamp(None, None), &run), [Unrecorded]);
        assert_eq!(
            changes(&stamp(Some("1.3.0"), Some(("pk", "1.2.0"))), &run),
            [NewerApp]
        );
        assert_eq!(
            changes(&stamp(Some("1.1.0"), Some(("pk", "1.2.0"))), &run),
            [OlderApp]
        );
        assert_eq!(
            changes(&stamp(Some("dev"), Some(("pk", "1.2.0"))), &run),
            [OtherApp]
        );
        assert_eq!(
            changes(&stamp(Some("1.2.0"), Some(("pk", "1.1.0"))), &run),
            [OtherPackVersion]
        );
        assert_eq!(
            changes(&stamp(Some("1.2.0"), Some(("zz", "1.2.0"))), &run),
            [OtherPack]
        );
        assert_eq!(
            changes(&stamp(Some("1.1.0"), Some(("zz", "9"))), &run),
            [OlderApp, OtherPack]
        );
        // No pack recorded yet, or no corpus open: nothing to compare there.
        assert!(changes(&stamp(Some("1.2.0"), None), &run).is_empty());
        assert!(changes(&run, &stamp(Some("1.2.0"), None)).is_empty());
        // A file with no schema is new, not different.
        let empty = VersionStamp::default();
        assert!(changes(&empty, &run).is_empty());
    }

    #[test]
    fn a_save_of_another_schema_is_told_by_that_alone() {
        let run = stamp(Some("1.2.0"), Some(("pk", "1.2.0")));
        let at = |schema| VersionStamp {
            schema,
            ..stamp(Some("0.1.0"), Some(("zz", "9")))
        };
        assert_eq!(changes(&at(7), &run), [VersionChange::NeedsMigration]);
        assert_eq!(changes(&at(9), &run), [VersionChange::NewerSchema]);
    }

    #[test]
    fn the_migration_command_names_the_tool_and_the_quoted_path() {
        let plain = migrate_command(Path::new("/h/saves/default.sqlite"));
        assert_eq!(plain, "sermo-migrate /h/saves/default.sqlite --in-place");
        let spaced = migrate_command(Path::new("/h/my saves/it's.sqlite"));
        if cfg!(windows) {
            assert!(spaced.contains('"'));
        } else {
            assert_eq!(
                spaced,
                "sermo-migrate '/h/my saves/it'\\''s.sqlite' --in-place"
            );
        }
    }

    #[test]
    fn names_are_file_safe() {
        for ok in ["default", "story 2", "café", "a.b", "x-y_z"] {
            assert!(valid_name(ok), "{ok}");
        }
        for bad in [
            "",
            " a",
            "a ",
            ".hidden",
            "a/b",
            "a\\b",
            "a:b",
            "a\nb",
            &"x".repeat(49),
        ] {
            assert!(!valid_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn exclusive_moves_keep_both_files_on_conflict() {
        let dir = tempfile::tempdir().unwrap();
        let from = dir.path().join("original");
        let to = dir.path().join("claimed");
        std::fs::write(&from, "old").unwrap();
        std::fs::write(&to, "other").unwrap();
        assert_eq!(move_one(&from, &to, false), Err(ApiError::Exists));
        assert_eq!(std::fs::read_to_string(&from).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&to).unwrap(), "other");
    }

    #[test]
    fn a_case_only_rename_never_overwrites_another_save() {
        let h = home("case");
        create(&h, "Beta").unwrap();
        // A second file differing only by case can exist only on a case-sensitive disk.
        let both = !h.save_path("beta").exists();
        if both {
            std::fs::copy(h.save_path("Beta"), h.save_path("beta")).unwrap();
        }
        marker(&h, "Beta", "first");
        if both {
            assert_eq!(
                LockedSave::acquire(&h, "Beta").unwrap().rename("beta"),
                Err(ApiError::Exists)
            );
            assert_ne!(marked(&h, "beta").as_deref(), Some("\"first\""));
        } else {
            // One file under two spellings: the rename is just a new spelling.
            LockedSave::acquire(&h, "Beta")
                .unwrap()
                .rename("beta")
                .unwrap();
            assert_eq!(marked(&h, "beta").as_deref(), Some("\"first\""));
        }
        done(&h);
    }

    #[test]
    fn publishing_to_a_claimed_name_preserves_the_existing_database() {
        let h = home("claimed");
        create(&h, "first").unwrap();
        marker(&h, "first", "original");
        let path = h.save_path("first");
        assert_eq!(export(&h, "first", &path, None), Err(invalid("path")));
        assert_eq!(
            publish_new(&h, "first", |p| std::fs::write(p, "other").map_err(io)),
            Err(ApiError::Exists)
        );
        assert_eq!(marked(&h, "first").as_deref(), Some("\"original\""));
    }

    #[test]
    fn rename_keeps_its_new_name_locked_until_downgrade() {
        let h = home("rename-lock");
        create(&h, "one").unwrap();
        let dest = h.save_path("two");
        let competing = SaveLock::shared(&dest).unwrap();
        let mut owner = LockedSave::acquire(&h, "one").unwrap();
        assert_eq!(owner.rename("two"), Err(ApiError::OpenElsewhere));
        assert!(h.save_path("one").is_file());
        drop(competing);
        owner.rename("two").unwrap();
        assert!(SaveLock::shared(&h.save_path("one")).is_err());
        assert_eq!(create(&h, "one"), Err(ApiError::OpenElsewhere));
        assert_eq!(
            SaveLock::shared(&dest).unwrap_err(),
            ApiError::OpenElsewhere
        );
        let shared = owner.downgrade().unwrap();
        assert!(!shared.moved());
        assert!(LockedSave::acquire(&h, "two").is_err());
        drop(shared);
        LockedSave::acquire(&h, "two").unwrap().delete().unwrap();
    }

    #[test]
    fn create_copy_rename_delete() {
        let h = home("ops");
        create(&h, "one").unwrap();
        assert_eq!(create(&h, "ONE"), Err(ApiError::Exists));
        assert_eq!(create(&h, "../x"), Err(invalid("name")));
        marker(&h, "one", "Doc");
        copy(&h, "one", "two", None).unwrap();
        assert_eq!(copy(&h, "one", "two", None), Err(ApiError::Exists));
        assert_eq!(copy(&h, "nope", "three", None), Err(ApiError::NotFound));
        assert_eq!(marked(&h, "two").as_deref(), Some("\"Doc\""));
        // The copy is its own world.
        marker(&h, "two", "Other");
        assert_eq!(marked(&h, "one").as_deref(), Some("\"Doc\""));

        LockedSave::acquire(&h, "two")
            .unwrap()
            .rename("second")
            .unwrap();
        assert_eq!(
            LockedSave::acquire(&h, "one").unwrap().rename("second"),
            Err(ApiError::Exists)
        );
        assert_eq!(path_of(&h, "two"), Err(ApiError::NotFound));
        assert_eq!(marked(&h, "second").as_deref(), Some("\"Other\""));
        LockedSave::acquire(&h, "one")
            .unwrap()
            .rename("One")
            .unwrap();

        let all: Vec<_> = list(&h, "One", at(), |_| None)
            .into_iter()
            .map(|s| (s.name, s.current))
            .collect();
        assert_eq!(all.len(), 3);
        assert!(all.contains(&("One".into(), true)));
        assert!(all.contains(&("default".into(), false)));

        LockedSave::acquire(&h, "second").unwrap().delete().unwrap();
        assert_eq!(
            LockedSave::acquire(&h, "second").err(),
            Some(ApiError::NotFound)
        );
        assert_eq!(list(&h, "One", at(), |_| None).len(), 2);
        done(&h);
    }

    #[test]
    fn exporting_an_unmigrated_save_cannot_distribute_old_requests() {
        let h = home("export-old");
        create(&h, "legacy").unwrap();
        let path = h.save_path("legacy");
        rusqlite::Connection::open(&path)
            .unwrap()
            .pragma_update(None, "user_version", 10)
            .unwrap();
        let out = h.root().join("out.sqlite");
        std::fs::write(&out, b"keep").unwrap();
        assert_eq!(
            export(&h, "legacy", &out, None),
            Err(ApiError::NeedsMigration {
                command: migrate_command(&path)
            })
        );
        assert_eq!(std::fs::read(out).unwrap(), b"keep");
        done(&h);
    }

    #[test]
    fn export_replaces_and_import_validates() {
        let h = home("io");
        create(&h, "one").unwrap();
        marker(&h, "one", "Doc");
        let out = h.root().join("out.sqlite");
        std::fs::write(&out, b"old").unwrap();
        export(&h, "one", &out, None).unwrap();
        assert!(!h.root().join("out.sqlite.part").exists());
        assert_eq!(export(&h, "one", h.root(), None), Err(invalid("path")));
        for dest in [h.save_path("other"), h.saves().join(".catalog.lock")] {
            assert_eq!(export(&h, "one", &dest, None), Err(invalid("path")));
        }
        #[cfg(unix)]
        {
            let alias = h.root().join("alias");
            std::os::unix::fs::symlink(h.saves(), &alias).unwrap();
            assert_eq!(
                export(&h, "one", &alias.join("other.sqlite"), None),
                Err(invalid("path"))
            );
        }

        assert_eq!(import(&h, &out, None, None).unwrap(), "out");
        assert_eq!(marked(&h, "out").as_deref(), Some("\"Doc\""));
        assert_eq!(import(&h, &out, Some("out"), None), Err(ApiError::Exists));
        assert_eq!(import(&h, &out, Some("renamed"), None).unwrap(), "renamed");

        let junk = h.root().join("junk.sqlite");
        std::fs::write(&junk, b"not a database").unwrap();
        assert_eq!(import(&h, &junk, None, None), Err(invalid("file")));
        assert_eq!(
            import(&h, &h.root().join("absent.db"), Some("x"), None),
            Err(ApiError::NotFound)
        );
        // A file of another format is not imported; an earlier release's is pointed at the tool.
        for (schema, want) in [
            (
                3,
                ApiError::NeedsMigration {
                    command: migrate_command(&out),
                },
            ),
            (world::SCHEMA_VERSION + 1, ApiError::NewerSave),
        ] {
            let c = rusqlite::Connection::open(&out).unwrap();
            c.pragma_update(None, "user_version", schema).unwrap();
            drop(c);
            assert_eq!(import(&h, &out, Some("odd"), None), Err(want));
        }
        assert!(!h.save_path("odd").exists());
        // Nothing half-built is left behind.
        let left: Vec<_> = std::fs::read_dir(h.saves())
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains("part"))
            .collect();
        assert!(left.is_empty(), "{left:?}");
        done(&h);
    }
}
