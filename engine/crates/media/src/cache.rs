//! Only managed files in the cache's three flat directories are replaceable.
//! Uploaded group portraits share the atomic writer but never participate in eviction.

use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::SystemTime;

use api::endpoints::Profile;
use sha2::{Digest, Sha256};

use crate::{UPLOAD_MAX, stem};

#[derive(Debug, Clone)]
pub struct MediaCache {
    root: PathBuf,
    limit: u64,
}

/// The two independently clearable parts of the cache. Group notification
/// composites are derived from avatars, so clearing portraits includes them.
#[derive(Debug, Clone, Copy)]
pub enum CacheGroup {
    Avatars,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Bucket {
    Avatar,
    Notice,
    Speech,
}

const IMAGES: &[&str] = &["png", "jpg", "gif", "webp"];

impl Bucket {
    fn directory(self) -> &'static str {
        match self {
            Self::Avatar => "avatar",
            Self::Notice => "notice",
            Self::Speech => "tts",
        }
    }

    fn extensions(self) -> &'static [&'static str] {
        match self {
            Self::Avatar => IMAGES,
            Self::Notice => &["png"],
            Self::Speech => &[
                "mp3", "wav", "ogg", "opus", "aac", "flac", "m4a", "webm", "pcm",
            ],
        }
    }
}

impl CacheGroup {
    fn buckets(self) -> &'static [Bucket] {
        match self {
            Self::Avatars => &[Bucket::Avatar, Bucket::Notice],
            Self::Audio => &[Bucket::Speech],
        }
    }
}

/// The cache owns both directory selection and the components of a file key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CacheKey {
    bucket: Bucket,
    stem: String,
}

impl CacheKey {
    pub fn avatar(url: &str) -> Self {
        Self {
            bucket: Bucket::Avatar,
            // Ignore files previously cached after checking only the signature.
            stem: stem(&["avatar-validated-v1", url]),
        }
    }

    pub fn avatar_square(url: &str, [x, y, side]: [u32; 3]) -> Self {
        Self {
            bucket: Bucket::Avatar,
            stem: stem(&["avatar-square-v1", url, &format!("{x},{y},{side}")]),
        }
    }

    pub fn speech(profile: &Profile, model: &str, voice: Option<&str>, text: &str) -> Self {
        Self {
            bucket: Bucket::Speech,
            stem: stem(&[
                "speech",
                &profile.name,
                &profile.base_url,
                model,
                if voice.is_some() { "voice" } else { "default" },
                voice.unwrap_or_default(),
                text,
            ]),
        }
    }

    /// The composer supplies the hash of the tiles and layout.
    pub fn notice(digest: &str) -> Option<Self> {
        is_digest(digest).then(|| Self {
            bucket: Bucket::Notice,
            stem: digest.into(),
        })
    }
}

fn is_digest(value: &str) -> bool {
    value.len() == 24 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

fn managed(name: &str, extensions: &[&str]) -> bool {
    name.split_once('.')
        .is_some_and(|(key, ext)| is_digest(key) && extensions.contains(&ext))
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn ensure_directory(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path)?;
    if !directory(path) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "expected a media directory, not a link",
        ));
    }
    Ok(())
}

/// Independent processes can publish the same key concurrently. Reserve a
/// unique sibling atomically, then rename only after its contents are ready.
fn publish(path: &Path, bytes: &[u8]) -> io::Result<()> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let (tmp, mut file) = loop {
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let tmp = path.with_file_name(format!(".media-{}-{n}.part", std::process::id()));
        match File::create_new(&tmp) {
            Ok(file) => break (tmp, file),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    };
    let written = file.write_all(bytes);
    drop(file);
    let result = written.and_then(|()| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Store a validated upload with the content hash used by existing saves.
pub fn store_upload(dir: &Path, ext: &str, bytes: &[u8]) -> io::Result<String> {
    if !IMAGES.contains(&ext) || bytes.len() > UPLOAD_MAX {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let digest: String = Sha256::digest(bytes)[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("{digest}.{ext}");
    ensure_directory(dir)?;
    let path = dir.join(&name);
    match path.symlink_metadata() {
        Ok(m) if m.is_file() && m.len() == bytes.len() as u64 => (),
        Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => publish(&path, bytes)?,
        Err(e) => return Err(e),
    }
    Ok(name)
}

/// A name stored in a save is untrusted. Only local, bounded, regular uploads
/// in the same directory as the writer may be returned to a client.
pub fn upload_path(dir: &Path, name: &str) -> Option<PathBuf> {
    if !managed(name, IMAGES) || !directory(dir) {
        return None;
    }
    let path = dir.join(name);
    path.symlink_metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= UPLOAD_MAX as u64)
        .then_some(path)
}

type Entry = (PathBuf, u64, SystemTime);

impl MediaCache {
    pub fn new(root: impl Into<PathBuf>, limit_bytes: u64) -> Self {
        Self {
            root: root.into(),
            limit: limit_bytes,
        }
    }

    pub fn get(&self, key: &CacheKey) -> Option<PathBuf> {
        let dir = self.root.join(key.bucket.directory());
        if !directory(&self.root) || !directory(&dir) {
            return None;
        }
        let path = key
            .bucket
            .extensions()
            .iter()
            .map(|ext| dir.join(format!("{}.{ext}", key.stem)))
            .find(|p| p.symlink_metadata().is_ok_and(|m| m.is_file()))?;
        if let Ok(file) = File::options().append(true).open(&path) {
            let _ = file.set_modified(SystemTime::now());
        }
        Some(path)
    }

    pub fn put(&self, key: &CacheKey, ext: &str, bytes: &[u8]) -> io::Result<PathBuf> {
        if !key.bucket.extensions().contains(&ext) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        ensure_directory(&self.root)?;
        let dir = self.root.join(key.bucket.directory());
        ensure_directory(&dir)?;
        let path = dir.join(format!("{}.{ext}", key.stem));
        publish(&path, bytes)?;
        self.evict(&path);
        Ok(path)
    }

    pub fn usage(&self, group: CacheGroup) -> (u64, u32) {
        let files = self.files(group);
        (
            files.iter().map(|(_, len, _)| len).sum(),
            u32::try_from(files.len()).unwrap_or(u32::MAX),
        )
    }

    pub fn clear(&self, group: CacheGroup) -> u64 {
        self.files(group)
            .into_iter()
            .filter(|(path, _, _)| fs::remove_file(path).is_ok())
            .map(|(_, len, _)| len)
            .sum()
    }

    fn files(&self, group: CacheGroup) -> Vec<Entry> {
        let mut files = Vec::new();
        if !directory(&self.root) {
            return files;
        }
        for bucket in group.buckets() {
            let dir = self.root.join(bucket.directory());
            if !directory(&dir) {
                continue;
            }
            let Ok(entries) = fs::read_dir(&dir) else {
                continue;
            };
            for e in entries.filter_map(Result::ok) {
                if !e
                    .file_name()
                    .to_str()
                    .is_some_and(|name| managed(name, bucket.extensions()))
                {
                    continue;
                }
                let Ok(meta) = e.metadata() else { continue };
                if meta.is_file() {
                    let at = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                    files.push((e.path(), meta.len(), at));
                }
            }
        }
        files
    }

    fn evict(&self, keep: &Path) {
        let mut files = self.files(CacheGroup::Avatars);
        files.extend(self.files(CacheGroup::Audio));
        let mut total: u64 = files.iter().map(|(_, len, _)| len).sum();
        if total <= self.limit {
            return;
        }
        files.sort_by_key(|(_, _, at)| *at);
        for (path, len, _) in files {
            if total <= self.limit {
                break;
            }
            if path != keep && fs::remove_file(&path).is_ok() {
                total -= len;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cache(tag: &str, limit: u64) -> MediaCache {
        let root = std::env::temp_dir().join(format!("sermo-media-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        MediaCache::new(root, limit)
    }

    fn speech(text: &str) -> CacheKey {
        CacheKey {
            bucket: Bucket::Speech,
            stem: stem(&[text]),
        }
    }

    #[test]
    fn least_recently_used_goes_first_across_groups() {
        let cache = cache("lru", 25);
        let audio = speech("one");
        let file = cache.put(&audio, "mp3", &[1; 10]).unwrap();
        let avatar = cache
            .put(&CacheKey::avatar("two"), "png", &[2; 10])
            .unwrap();
        for (path, age) in [(&file, 120), (&avatar, 60)] {
            File::options()
                .append(true)
                .open(path)
                .unwrap()
                .set_modified(SystemTime::now() - Duration::from_secs(age))
                .unwrap();
        }
        assert_eq!(cache.get(&audio).unwrap(), file);
        let added = cache.put(&speech("three"), "mp3", &[3; 10]).unwrap();
        assert!(file.is_file() && added.is_file());
        assert!(!avatar.exists());
        assert_eq!(cache.usage(CacheGroup::Audio), (20, 2));
        fs::remove_dir_all(cache.root).unwrap();
    }

    #[test]
    fn only_managed_files_in_the_requested_group_are_counted_and_cleared() {
        let cache = cache("clear", 1024);
        let audio = cache.put(&speech("one"), "ogg", &[1; 10]).unwrap();
        let avatar = cache.put(&CacheKey::avatar("two"), "gif", &[2; 7]).unwrap();
        let notice = cache
            .put(
                &CacheKey::notice(&stem(&["tiles"])).unwrap(),
                "png",
                &[3; 5],
            )
            .unwrap();
        let dir = cache.root.join("avatar");
        fs::create_dir(dir.join("extra")).unwrap();
        let other = [
            dir.join("readme"),
            dir.join(".media-test.part"),
            dir.join("extra").join(avatar.file_name().unwrap()),
        ];
        for path in &other {
            fs::write(path, [0; 8]).unwrap();
        }
        assert_eq!(cache.usage(CacheGroup::Avatars), (12, 2));
        assert_eq!(cache.clear(CacheGroup::Avatars), 12);
        assert!(!avatar.exists() && !notice.exists());
        assert!(other.iter().all(|p| p.exists()) && audio.exists());
        assert_eq!(cache.clear(CacheGroup::Audio), 10);
        assert_eq!(cache.usage(CacheGroup::Audio), (0, 0));
        fs::remove_dir_all(cache.root).unwrap();
    }

    #[test]
    fn concurrent_publications_only_expose_whole_files() {
        let cache = cache("writers", 1024 * 1024);
        let key = CacheKey::avatar("same");
        let uploads = cache.root.join("uploads");
        let start = std::sync::Barrier::new(8);
        std::thread::scope(|scope| {
            for tag in 0..8 {
                let (cache, key, uploads, start) = (&cache, &key, &uploads, &start);
                scope.spawn(move || {
                    start.wait();
                    let path = cache.put(key, "png", &[tag; 32768]).unwrap();
                    let bytes = fs::read(path).unwrap();
                    assert_eq!(bytes.len(), 32768);
                    assert!(bytes.iter().all(|b| *b == bytes[0]));
                    let name = store_upload(uploads, "png", b"shared").unwrap();
                    let path = upload_path(uploads, &name).unwrap();
                    assert_eq!(fs::read(path).unwrap(), b"shared");
                });
            }
        });
        for dir in [cache.root.join("avatar"), uploads] {
            assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        }
        fs::remove_dir_all(cache.root).unwrap();
    }

    #[test]
    fn invalid_components_and_failed_publications_leave_no_files() {
        let cache = cache("components", 128);
        assert!(CacheKey::notice("../outside").is_none());
        let key = CacheKey::avatar("safe");
        assert!(cache.put(&key, "../x", b"x").is_err());
        assert!(store_upload(&cache.root, "png/../../bad", b"x").is_err());
        let dir = cache.root.join("avatar");
        fs::create_dir_all(dir.join(format!("{}.png", key.stem))).unwrap();
        assert!(cache.put(&key, "png", b"x").is_err());
        assert_eq!(fs::read_dir(dir).unwrap().count(), 1);
        fs::remove_dir_all(cache.root).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn links_do_not_redirect_cache_or_upload_access() {
        use std::os::unix::fs::symlink;
        let cache = cache("links", 1);
        let outside = cache.root.join("elsewhere");
        let dir = cache.root.join("avatar");
        let key = CacheKey::avatar("old");
        let name = format!("{}.png", key.stem);
        fs::create_dir_all(&outside).unwrap();
        let original = outside.join(&name);
        fs::write(&original, b"keep").unwrap();
        symlink(&outside, &dir).unwrap();
        assert!(cache.put(&key, "png", b"bad").is_err());
        assert!(store_upload(&dir, "png", b"bad").is_err());
        assert!(upload_path(&dir, &name).is_none());
        assert!(cache.get(&key).is_none());
        assert_eq!(cache.clear(CacheGroup::Avatars), 0);
        fs::remove_file(&dir).unwrap();
        fs::create_dir(&dir).unwrap();
        symlink(&original, dir.join(&name)).unwrap();
        assert!(upload_path(&dir, &name).is_none());
        assert!(upload_path(&dir, &format!("../elsewhere/{name}")).is_none());
        assert!(cache.get(&key).is_none());
        assert_eq!(cache.usage(CacheGroup::Avatars), (0, 0));
        assert_eq!(cache.clear(CacheGroup::Avatars), 0);
        assert_eq!(fs::read(original).unwrap(), b"keep");
        fs::remove_dir_all(cache.root).unwrap();
    }
}
