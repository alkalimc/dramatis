//! Publish a complete SQLite database from a private directory on the same filesystem.
//! Each writer owns its database and side files, including on early return.

use std::io;
use std::path::{Path, PathBuf};

/// Close every SQLite connection to the staged database before publishing it.
pub struct StagedDatabase<'a> {
    destination: &'a Path,
    path: PathBuf,
    _directory: tempfile::TempDir,
}

impl<'a> StagedDatabase<'a> {
    pub fn new(destination: &'a Path) -> io::Result<Self> {
        let parent = destination
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let directory = tempfile::Builder::new()
            .prefix(".sermo-")
            .tempdir_in(parent)?;
        Ok(Self {
            destination,
            path: directory.path().join("world.sqlite"),
            _directory: directory,
        })
    }

    /// The name this private copy is allowed to take.
    pub fn destination(&self) -> &Path {
        self.destination
    }

    /// Initially absent, as required by SQLCipher export.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Fail if another writer claimed this name while the database was being built.
    pub fn publish_new(self) -> io::Result<()> {
        tempfile::TempPath::try_from_path(self.path)?
            .persist_noclobber(self.destination)
            .map_err(|e| e.error)
    }

    /// Replace an existing file for an explicit export or an exclusive rewrite.
    pub fn replace(self) -> io::Result<()> {
        std::fs::rename(self.path, self.destination)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn concurrent_publishers_cannot_overwrite_the_winner() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("save.sqlite");
        let barrier = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            let publish = |bytes: &'static [u8]| {
                let part = StagedDatabase::new(&dest).unwrap();
                fs::write(part.path(), bytes).unwrap();
                barrier.wait();
                part.publish_new().map(|()| bytes)
            };
            let first = scope.spawn(move || publish(b"first"));
            let second = publish(b"second");
            let (winner, loser) = match (first.join().unwrap(), second) {
                (Ok(w), Err(e)) | (Err(e), Ok(w)) => (w, e),
                other => panic!("expected exactly one publisher to win, got {other:?}"),
            };
            assert_eq!(loser.kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&dest).unwrap(), winner);
        });
        assert_eq!(dir.path().read_dir().unwrap().count(), 1);
    }

    #[test]
    fn failed_publication_removes_database_and_journal() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("existing-directory");
        fs::create_dir(&dest).unwrap();
        let part = StagedDatabase::new(&dest).unwrap();
        let path = part.path().to_owned();
        fs::write(&path, "data").unwrap();
        fs::write(path.with_extension("sqlite-wal"), "wal").unwrap();
        assert!(part.replace().is_err());
        assert!(!path.parent().unwrap().exists());
        assert!(dest.is_dir());
    }
}
