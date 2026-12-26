//! Telling other processes that a save is open. Each process with a save open holds a
//! shared advisory lock on `<save>.lock`; a step that rewrites, moves or deletes the file
//! takes the lock exclusively first, which fails while any other process holds it. The lock
//! is on a file beside the save, not on the save, because those steps replace the save's
//! file and a lock on the old one would mean nothing to anyone.

use std::fs::{File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};

use api::error::{ApiError, ApiResult};

/// Which file a path pointed at when it was opened.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ident {
    dev: u64,
    ino: u64,
}

#[cfg(unix)]
fn ident(path: &Path) -> Option<Ident> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::metadata(path).ok()?;
    Some(Ident {
        dev: m.dev(),
        ino: m.ino(),
    })
}

#[cfg(windows)]
#[allow(
    unsafe_code,
    reason = "stable Windows metadata lacks the volume and file index"
)]
fn ident(path: &Path) -> Option<Ident> {
    use std::os::windows::fs::OpenOptionsExt;
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    // No access asked: only attributes are read, so SQLite's sharing mode is no obstacle.
    let file = OpenOptions::new().access_mode(0).open(path).ok()?;
    // SAFETY: an all-zero struct of integers is valid, and the handle is open for the call.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return None;
    }
    Some(Ident {
        dev: u64::from(info.dwVolumeSerialNumber),
        ino: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
    })
}

#[cfg(not(any(unix, windows)))]
fn ident(path: &Path) -> Option<Ident> {
    // No file identity to compare: the file's age stands in, which still sees a swap.
    let m = std::fs::metadata(path).ok()?;
    let age = m
        .created()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?;
    Some(Ident {
        dev: 0,
        ino: age.as_nanos() as u64,
    })
}

/// The lock file of the save at `save`.
pub fn lock_path(save: &Path) -> PathBuf {
    save.with_added_extension("lock")
}

/// A child starting concurrently may temporarily inherit an open descriptor
/// before exec. Explicit unlock releases the reservation immediately even when
/// the descriptor in this process is not the last reference.
#[derive(Debug)]
struct Lease(File);

impl Drop for Lease {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

/// A lock held on one save; dropping it lets go.
#[derive(Debug)]
pub struct SaveLock {
    file: Lease,
    save: PathBuf,
    /// The file the save's path pointed at when the save was opened.
    opened: Option<Ident>,
}

fn open(save: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path(save))
}

fn io(error: io::Error) -> ApiError {
    ApiError::Io {
        detail: error.to_string(),
    }
}

fn lock_error(error: TryLockError) -> ApiError {
    match error {
        TryLockError::WouldBlock => ApiError::OpenElsewhere,
        TryLockError::Error(error) => io(error),
    }
}

/// This stable file protects the interval between opening and locking a sidecar,
/// lock conversions, and the old and new names during a reversible rename.
/// Readers release it as soon as their own shared sidecar lock is established.
pub(crate) struct Catalog {
    _file: Lease,
}

impl Catalog {
    fn file(save: &Path) -> ApiResult<File> {
        open(&save.with_file_name(".catalog")).map_err(io)
    }

    pub(crate) fn reserve(save: &Path) -> ApiResult<Self> {
        let file = Self::file(save)?;
        file.try_lock().map_err(lock_error)?;
        Ok(Self { _file: Lease(file) })
    }
}

impl SaveLock {
    pub fn shared(save: &Path) -> ApiResult<Self> {
        let catalog = Catalog::file(save)?;
        catalog.try_lock_shared().map_err(lock_error)?;
        let _catalog = Lease(catalog);
        Self::shared_under_reservation(save)
    }

    fn shared_under_reservation(save: &Path) -> ApiResult<Self> {
        let file = open(save).map_err(io)?;
        file.try_lock_shared().map_err(lock_error)?;
        Ok(Self::new(file, save))
    }

    /// Be the only process with the save open, or fail with [`ApiError::OpenElsewhere`].
    /// The caller lets go of its own shared lock first, as a process conflicts with itself.
    pub(crate) fn exclusive(save: &Path, _catalog: &Catalog) -> ApiResult<Exclusive> {
        let file = open(save).map_err(io)?;
        file.try_lock().map_err(lock_error)?;
        Ok(Exclusive(Self::new(file, save)))
    }

    /// Release only the shared lock for this path. Restore the original file
    /// identity on a refused upgrade, so a concurrent swap is never masked.
    pub(crate) fn upgrade(
        save: &Path,
        held: &mut Option<Self>,
        catalog: &Catalog,
    ) -> ApiResult<Exclusive> {
        let lock = held.as_ref().ok_or(ApiError::OpenElsewhere)?;
        if lock.save != save || lock.moved() {
            return Err(ApiError::OpenElsewhere);
        }
        let opened = lock.opened;
        held.take();
        let exclusive = Self::exclusive(save, catalog).and_then(|lock| {
            if opened != lock.0.opened {
                return Err(ApiError::OpenElsewhere);
            }
            Ok(lock)
        });
        if exclusive.is_err() {
            let mut restored = Self::shared_under_reservation(save)?;
            restored.opened = opened;
            *held = Some(restored);
        }
        exclusive
    }

    fn new(file: File, save: &Path) -> Self {
        Self {
            file: Lease(file),
            save: save.to_owned(),
            opened: ident(save),
        }
    }

    /// The file at the save's path is not the one that was opened.
    pub fn moved(&self) -> bool {
        ident(&self.save) != self.opened
    }
}

/// Only this type can be downgraded or retire a sidecar.
#[derive(Debug)]
pub(crate) struct Exclusive(SaveLock);

impl Exclusive {
    pub(crate) fn moved(&self) -> bool {
        self.0.moved()
    }

    pub(crate) fn downgrade(self) -> ApiResult<SaveLock> {
        let mut lock = self.0;
        // Remember our own rewrite before releasing the lock. A writer that
        // replaces it during the gap must still be detected by moved().
        lock.opened = ident(&lock.save);
        lock.file.0.unlock().map_err(io)?;
        lock.file.0.lock_shared().map_err(io)?;
        Ok(lock)
    }

    pub(crate) fn rename_in_place(&mut self, path: PathBuf) {
        self.0.save = path;
    }

    pub(crate) fn retire(self) {
        // Never unlink a sidecar after surrendering the exclusive lock.
        let _ = std::fs::remove_file(lock_path(&self.0.save));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exclusive(save: &Path) -> ApiResult<Exclusive> {
        SaveLock::exclusive(save, &Catalog::reserve(save)?)
    }

    #[test]
    fn simultaneous_upgrades_never_surrender_both_reader_locks() {
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("test.sqlite");
        std::fs::write(&save, "one").unwrap();
        let mut first = Some(SaveLock::shared(&save).unwrap());
        let second = SaveLock::shared(&save).unwrap();
        let catalog = Catalog::reserve(&save).unwrap();
        assert!(Catalog::reserve(&save).is_err());
        assert!(SaveLock::upgrade(&save, &mut first, &catalog).is_err());
        assert!(!first.as_ref().unwrap().moved());
        drop(second);
        assert!(SaveLock::exclusive(&save, &catalog).is_err());
        let writer = SaveLock::upgrade(&save, &mut first, &catalog).unwrap();
        assert!(first.is_none());
        drop(writer.downgrade().unwrap());
        assert!(SaveLock::upgrade(&save, &mut first, &catalog).is_err());
    }

    #[test]
    fn exclusive_is_visible_to_other_processes() {
        const KEY: &str = "SERMO_LOCK_TEST_PATH";
        if let Some(save) = std::env::var_os(KEY) {
            let save = Path::new(&save);
            assert_eq!(SaveLock::shared(save).unwrap_err(), ApiError::OpenElsewhere);
            assert_eq!(exclusive(save).unwrap_err(), ApiError::OpenElsewhere);
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let save = dir.path().join("test.sqlite");
        let _held = exclusive(&save).unwrap();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "lock::tests::exclusive_is_visible_to_other_processes",
            ])
            .env(KEY, save)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[cfg(unix)]
    #[test]
    fn non_unicode_save_paths_have_distinct_locks() {
        use std::os::unix::ffi::OsStrExt;
        let path = |name| Path::new(std::ffi::OsStr::from_bytes(name));
        assert_ne!(
            lock_path(path(b"\xff.sqlite")),
            lock_path(path(b"\xfe.sqlite"))
        );
    }

    #[test]
    fn exclusive_waits_for_every_shared_holder() {
        let dir = std::env::temp_dir().join(format!("sermo-lock-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let save = dir.join("a.sqlite");
        std::fs::write(&save, b"x").unwrap();
        let one = SaveLock::shared(&save).unwrap();
        let two = SaveLock::shared(&save).unwrap();
        assert_eq!(exclusive(&save).unwrap_err(), ApiError::OpenElsewhere);
        drop(one);
        assert!(exclusive(&save).is_err());
        drop(two);
        let all = exclusive(&save).unwrap();
        assert_eq!(
            SaveLock::shared(&save).unwrap_err(),
            ApiError::OpenElsewhere
        );
        let held = all.downgrade().unwrap();
        assert!(!held.moved());
        std::fs::write(&save, b"longer").unwrap();
        assert!(!held.moved());
        std::fs::write(dir.join("b"), b"y").unwrap();
        std::fs::rename(dir.join("b"), &save).unwrap();
        assert!(held.moved());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
