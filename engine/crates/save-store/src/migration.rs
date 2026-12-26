//! Reserve a save for conversion and publish its replacement with a recoverable backup.

use std::path::{Path, PathBuf};

use api::error::{ApiError, ApiResult};
use world::staging::StagedDatabase;

use crate::lock::{Catalog, Exclusive, SaveLock};
use crate::saves::{move_files, sidecar, vacant};

/// Hold both locks from before the source snapshot until publication or rollback.
pub struct InPlace {
    source: PathBuf,
    backup: PathBuf,
    lock: Exclusive,
    _catalog: Catalog,
}

impl InPlace {
    pub fn reserve(src: &Path) -> ApiResult<Self> {
        if !src.is_file() {
            return Err(ApiError::NotFound);
        }
        let catalog = Catalog::reserve(src)?;
        let lock = SaveLock::exclusive(src, &catalog)?;
        if !src.is_file() || src.is_symlink() {
            return Err(ApiError::Invalid {
                field: "path".into(),
            });
        }
        let backup = sidecar(src, ".bak");
        vacant(&backup)?;
        Ok(Self {
            source: src.to_owned(),
            backup,
            lock,
            _catalog: catalog,
        })
    }

    /// Close and validate the converted database before passing it here.
    pub fn publish(self, staged: StagedDatabase<'_>) -> ApiResult<()> {
        if staged.destination() != self.source {
            return Err(ApiError::Invalid {
                field: "destination".into(),
            });
        }
        self.replace(|| staged.publish_new())
    }

    fn replace(self, publish: impl FnOnce() -> std::io::Result<()>) -> ApiResult<()> {
        if self.lock.moved() {
            return Err(ApiError::OpenElsewhere);
        }
        move_files(&self.source, &self.backup)?;
        if let Err(error) = publish() {
            // A competing destination must survive. In that case leave the
            // complete original at its backup path and identify it explicitly.
            if let Err(restore) = move_files(&self.backup, &self.source) {
                return Err(ApiError::Io {
                    detail: format!(
                        "{error}. Could not restore {} from {} ({restore})",
                        self.source.display(),
                        self.backup.display(),
                    ),
                });
            }
            return Err(match error.kind() {
                std::io::ErrorKind::AlreadyExists => ApiError::Exists,
                _ => ApiError::Io {
                    detail: error.to_string(),
                },
            });
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    const PARTS: [&str; 4] = ["-wal", "-shm", "-journal", ""];

    fn original(dir: &Path) -> PathBuf {
        let src = dir.join("save.sqlite");
        for suffix in PARTS {
            fs::write(sidecar(&src, suffix), format!("original{suffix}")).unwrap();
        }
        src
    }

    fn check_original(path: &Path) {
        for suffix in PARTS {
            assert_eq!(
                fs::read_to_string(sidecar(path, suffix)).unwrap(),
                format!("original{suffix}")
            );
        }
    }

    #[test]
    fn reservation_refuses_active_clients_and_holds_until_publication() {
        let dir = tempfile::tempdir().unwrap();
        let src = original(dir.path());
        let reader = SaveLock::shared(&src).unwrap();
        assert!(matches!(
            InPlace::reserve(&src),
            Err(ApiError::OpenElsewhere)
        ));
        drop(reader);
        let conversion = InPlace::reserve(&src).unwrap();
        assert_eq!(SaveLock::shared(&src).unwrap_err(), ApiError::OpenElsewhere);
        assert!(matches!(
            InPlace::reserve(&src),
            Err(ApiError::OpenElsewhere)
        ));
        let staged = StagedDatabase::new(&src).unwrap();
        fs::write(staged.path(), "new").unwrap();
        conversion.publish(staged).unwrap();
        let _reader = SaveLock::shared(&src).unwrap();
        assert_eq!(fs::read_to_string(&src).unwrap(), "new");
        for suffix in ["-wal", "-shm", "-journal"] {
            assert!(!sidecar(&src, suffix).exists());
        }
        check_original(&sidecar(&src, ".bak"));
    }

    #[test]
    fn a_late_backup_or_orphan_journal_is_never_replaced() {
        for suffix in PARTS {
            let dir = tempfile::tempdir().unwrap();
            let src = original(dir.path());
            let conversion = InPlace::reserve(&src).unwrap();
            let claimed = sidecar(&conversion.backup, suffix);
            fs::write(&claimed, "other").unwrap();
            let staged = StagedDatabase::new(&src).unwrap();
            fs::write(staged.path(), "new").unwrap();
            assert_eq!(conversion.publish(staged), Err(ApiError::Exists));
            assert_eq!(fs::read_to_string(&claimed).unwrap(), "other");
            check_original(&src);
            if !suffix.is_empty() {
                fs::remove_file(sidecar(&src, suffix)).unwrap();
            }
            assert!(matches!(InPlace::reserve(&src), Err(ApiError::Exists)));
        }
    }

    #[test]
    fn a_failure_at_any_step_puts_previous_journals_back() {
        for suffix in ["-wal", "-shm", "-journal"] {
            let dir = tempfile::tempdir().unwrap();
            let src = original(dir.path());
            let blocked = sidecar(&src, suffix);
            fs::remove_file(&blocked).unwrap();
            fs::create_dir(&blocked).unwrap();
            let conversion = InPlace::reserve(&src).unwrap();
            let stage = StagedDatabase::new(&src).unwrap();
            fs::write(stage.path(), "new").unwrap();
            assert!(conversion.publish(stage).is_err());
            assert!(blocked.is_dir());
            vacant(&sidecar(&src, ".bak")).unwrap();
            for part in PARTS.into_iter().filter(|p| *p != suffix) {
                assert_eq!(
                    fs::read_to_string(sidecar(&src, part)).unwrap(),
                    format!("original{part}")
                );
            }
        }
    }

    #[test]
    fn a_missing_staged_file_restores_the_whole_original() {
        let dir = tempfile::tempdir().unwrap();
        let src = original(dir.path());
        let conversion = InPlace::reserve(&src).unwrap();
        let staged = StagedDatabase::new(&src).unwrap();
        assert!(conversion.publish(staged).is_err());
        check_original(&src);
        vacant(&sidecar(&src, ".bak")).unwrap();
    }

    #[test]
    fn a_competing_publication_keeps_the_backup_and_reports_its_location() {
        let dir = tempfile::tempdir().unwrap();
        let src = original(dir.path());
        let conversion = InPlace::reserve(&src).unwrap();
        let backup = sidecar(&src, ".bak");
        let staged = StagedDatabase::new(&src).unwrap();
        fs::write(staged.path(), "new").unwrap();
        let error = conversion
            .replace(|| {
                fs::write(&src, "competing")?;
                staged.publish_new()
            })
            .unwrap_err();
        assert!(error.to_string().contains(&backup.display().to_string()));
        assert_eq!(fs::read_to_string(&src).unwrap(), "competing");
        check_original(&backup);
    }

    #[test]
    fn rejects_a_different_staged_destination_or_swapped_source() {
        let dir = tempfile::tempdir().unwrap();
        let src = original(dir.path());
        let other = dir.path().join("other.sqlite");
        let conversion = InPlace::reserve(&src).unwrap();
        let staged = StagedDatabase::new(&other).unwrap();
        fs::write(staged.path(), "new").unwrap();
        assert!(matches!(
            conversion.publish(staged),
            Err(ApiError::Invalid { .. })
        ));
        check_original(&src);
        assert!(!other.exists());
        let conversion = InPlace::reserve(&src).unwrap();
        fs::rename(&src, &other).unwrap();
        fs::write(&src, "replaced").unwrap();
        let staged = StagedDatabase::new(&src).unwrap();
        fs::write(staged.path(), "new").unwrap();
        assert_eq!(conversion.publish(staged), Err(ApiError::OpenElsewhere));
        assert_eq!(fs::read_to_string(&src).unwrap(), "replaced");
    }
}
