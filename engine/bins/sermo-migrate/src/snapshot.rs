//! Never open the original with SQLite. Even a read of an old WAL database
//! can create side files or replay a journal. Compare the durable files with
//! the private copy, and check again before an in-place replacement.
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};

pub fn side(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    name.into()
}

pub fn vacant(path: &Path) -> Result<()> {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let name = side(path, suffix);
        match name.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
            Ok(_) => bail!("{} already exists", name.display()),
        }
    }
    Ok(())
}

#[derive(PartialEq)]
pub struct Snapshot([Option<[u8; 32]>; 3]);

impl Snapshot {
    fn capture(src: &Path, dest: Option<&Path>) -> Result<Self> {
        let mut revisions = [None; 3];
        let mut buf = vec![0; 64 * 1024];
        // SQLite recreates its shared memory index from the WAL.
        for (slot, suffix) in revisions.iter_mut().zip(["", "-wal", "-journal"]) {
            let source = side(src, suffix);
            let metadata = match source.symlink_metadata() {
                Err(e) if !suffix.is_empty() && e.kind() == ErrorKind::NotFound => continue,
                other => other.with_context(|| format!("reading {}", source.display()))?,
            };
            if !metadata.is_file() {
                bail!("{} is not a regular file", source.display());
            }
            let mut input = File::open(&source)?.take(metadata.len().saturating_add(1));
            let mut output = dest
                .map(|p| File::create_new(side(p, suffix)))
                .transpose()?;
            let mut hash = Sha256::new();
            loop {
                let n = input.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                hash.update(&buf[..n]);
                if let Some(out) = output.as_mut() {
                    out.write_all(&buf[..n])?;
                }
            }
            if input.limit() != 1 {
                bail!("source changed while copying {}", source.display());
            }
            *slot = Some(hash.finalize().into());
        }
        Ok(Self(revisions))
    }

    pub fn copy(src: &Path, part: &Path) -> Result<Self> {
        let original = Self::capture(src, Some(part))?;
        original.verify(src)?;
        Ok(original)
    }

    pub fn verify(&self, src: &Path) -> Result<()> {
        if *self != Self::capture(src, None)? {
            bail!("save changed during conversion, close all clients and retry");
        }
        Ok(())
    }
}
