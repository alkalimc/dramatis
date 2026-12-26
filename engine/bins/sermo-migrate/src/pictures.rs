//! Old saves named pictures on the author's computer. Resolve only a single
//! file name inside the directory supplied to this conversion.

use std::path::Path;

use anyhow::{Context, Result, ensure};
use rusqlite::OptionalExtension;
use world::{Connection, MessageId};

fn basename(old: &str) -> Option<&str> {
    // A save can come from either Windows or Unix. Never join a drive prefix,
    // a stream name, or a parent component to the trusted directory.
    let mut parts = old.rsplit(['/', '\\']);
    let name = parts.next()?;
    if name.is_empty()
        || name.ends_with(['.', ' '])
        || name.contains([':', '\0'])
        || parts.any(|p| p == "..")
    {
        return None;
    }
    Some(name)
}

/// Count the messages repaired, including ones that share the same picture.
/// Unreadable or invalid files leave the original reference available to retry.
pub fn import(conn: &Connection, dir: &Path) -> Result<u64> {
    let root = dir
        .symlink_metadata()
        .context("checking the picture directory")?;
    ensure!(
        root.is_dir(),
        "expected a picture directory, not a file or link"
    );
    // Finish the read before writing. Keep at most one attachment and one
    // bounded picture in memory, even for very long histories.
    let mut next = conn.prepare(
        "SELECT id, attachment, json_extract(attachment, '$.file')
         FROM message
         WHERE id > ?1 AND CASE WHEN json_valid(attachment) THEN
            json_type(attachment, '$.file') = 'text'
            AND coalesce(json_type(attachment, '$.picture'), 'null') = 'null'
         END ORDER BY id LIMIT 1",
    )?;
    let mut after = MessageId(i64::MIN);
    let mut imported = 0;
    while let Some((id, original, legacy)) = next
        .query_row([after], |r| {
            Ok((r.get(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .optional()?
    {
        after = id;
        let Some(name) = basename(&legacy) else {
            continue;
        };
        let path = dir.join(name);
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        // Only replace the old reference after the bounded decoder has
        // accepted the picture. Preserve the original bytes for animations.
        let Ok((mime, bytes)) = media::picture::read(&path) else {
            continue;
        };
        attach(conn, id, &original, mime, &bytes)?;
        imported += 1;
    }
    Ok(imported)
}

fn attach(
    conn: &Connection,
    id: MessageId,
    original: &str,
    mime: &str,
    bytes: &[u8],
) -> world::Result<()> {
    world::atomic(conn, |conn| {
        let hash = world::picture::put(conn, mime, bytes)?;
        // Patch the original JSON. Decoding and reserializing a client view
        // would discard unknown fields, including nested citation metadata.
        let changed = conn.execute(
            "UPDATE message
             SET attachment = json_set(attachment, '$.picture', ?3,
                 '$.file', NULL, '$.picture_lost', json('false'))
             WHERE id = ?1 AND attachment = ?2",
            (id, original, hash),
        )?;
        if changed != 1 {
            return Err(world::Error::Invalid(format!(
                "message {id} changed during picture import"
            )));
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::fs;
    use world::{Actor, World, channel, message, picture};

    fn png() -> Vec<u8> {
        // A complete 1×1 PNG, including pixel data and checksums.
        media::base64_decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=").unwrap()
    }

    fn append(conn: &Connection, value: &Value) -> MessageId {
        let ch = channel::host(conn).unwrap();
        message::append(conn, ch, &Actor::User, "sent", None, Some(value), 1).unwrap()
    }

    fn metadata(conn: &Connection, id: MessageId) -> Value {
        message::get(conn, id).unwrap().attachment.unwrap()
    }

    #[test]
    fn only_basenames_in_the_selected_directory_and_original_metadata_survive() {
        let conn = World::in_memory().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("trusted");
        fs::create_dir(&dir).unwrap();
        let outside = root.path().join("图.jpg");
        fs::write(&outside, b"GIF89aoutside").unwrap();
        fs::write(dir.join("图.jpg"), png()).unwrap();
        let original = json!({
            "file": outside,
            "picture_lost": true,
            "future": {"enabled": true},
            "cites": [{"page": "p", "future": {"nested": [1, 2]}}]
        });
        let first = append(&conn, &original);
        let second = append(&conn, &json!({"file": r"C:\old\图.jpg", "picture": null}));
        let stored = json!({"file": "图.jpg", "picture": "already-stored"});
        let existing = append(&conn, &stored);

        assert_eq!(import(&conn, &dir).unwrap(), 2);
        assert_eq!(import(&conn, &dir).unwrap(), 0);
        let new = metadata(&conn, first);
        assert!(new["file"].is_null());
        assert_eq!(new["picture_lost"], false);
        assert_eq!(new["future"], original["future"]);
        assert_eq!(new["cites"], original["cites"]);
        assert_eq!(metadata(&conn, second)["picture"], new["picture"]);
        assert_eq!(metadata(&conn, existing), stored);
        assert_eq!(picture::usage(&conn).unwrap().0, 1);
        let hash = new["picture"].as_str().unwrap();
        assert_eq!(
            picture::get(&conn, hash).unwrap(),
            Some(("image/png".into(), png()))
        );
    }

    #[test]
    fn missing_invalid_and_oversized_files_are_retryable() {
        let conn = World::in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let old = json!({"file":"missing.png", "future": [{"other":1}]});
        let id = append(&conn, &old);
        let path = dir.path().join("missing.png");
        assert_eq!(import(&conn, dir.path()).unwrap(), 0);
        for bad in [b"".as_slice(), b"not a picture", b"\x89PNG", &png()[..42]] {
            fs::write(&path, bad).unwrap();
            assert_eq!(import(&conn, dir.path()).unwrap(), 0);
            assert_eq!(metadata(&conn, id), old);
            assert_eq!(picture::usage(&conn).unwrap(), (0, 0));
        }
        fs::write(&path, png()).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(media::UPLOAD_MAX as u64 + 1)
            .unwrap();
        assert_eq!(import(&conn, dir.path()).unwrap(), 0);
        assert_eq!(metadata(&conn, id), old);
        assert_eq!(picture::usage(&conn).unwrap().0, 0);
        fs::write(&path, png()).unwrap();
        assert_eq!(import(&conn, dir.path()).unwrap(), 1);
        let updated = metadata(&conn, id);
        assert_eq!(updated["future"], old["future"]);
        assert!(updated["file"].is_null());
        assert_eq!(
            picture::get(&conn, updated["picture"].as_str().unwrap()).unwrap(),
            Some(("image/png".into(), png()))
        );
        assert_eq!(import(&conn, dir.path()).unwrap(), 0);
    }

    #[test]
    fn no_traversal_or_symbolic_links() {
        let conn = World::in_memory().unwrap();
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("trusted");
        fs::create_dir(&dir).unwrap();
        fs::write(root.path().join("private.png"), png()).unwrap();
        fs::write(dir.join("other.png"), png()).unwrap();
        for path in [
            "../private.png",
            r"..\private.png",
            "../other.png",
            "C:other.png",
            "..",
            "other.png/",
        ] {
            append(&conn, &json!({"file":path}));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink("../private.png", dir.join("link.png")).unwrap();
            append(&conn, &json!({"file":"link.png"}));
            let linked = root.path().join("linked");
            symlink(&dir, &linked).unwrap();
            assert!(import(&conn, &linked).is_err());
        }
        assert_eq!(import(&conn, &dir).unwrap(), 0);
        assert_eq!(picture::usage(&conn).unwrap().0, 0);
    }

    #[test]
    fn a_changed_attachment_or_failed_write_rolls_back_the_blob() {
        let conn = World::in_memory().unwrap();
        let old = json!({"file":"a.png"});
        let id = append(&conn, &old);
        let edited = json!({"file":"a.png", "new": {"fields": [3]}});
        message::set_attachment(&conn, id, &edited).unwrap();
        assert!(attach(&conn, id, &old.to_string(), "image/png", &png()).is_err());
        assert_eq!(metadata(&conn, id), edited);
        assert_eq!(picture::usage(&conn).unwrap().0, 0);
        conn.execute_batch(
            "CREATE TRIGGER refuse BEFORE UPDATE OF attachment ON message
             BEGIN SELECT RAISE(ABORT, 'busy'); END;",
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.png"), png()).unwrap();
        assert!(import(&conn, dir.path()).is_err());
        assert_eq!(metadata(&conn, id), edited);
        assert_eq!(picture::usage(&conn).unwrap().0, 0);
        conn.execute_batch("DROP TRIGGER refuse").unwrap();
        assert_eq!(import(&conn, dir.path()).unwrap(), 1);
        assert_eq!(metadata(&conn, id)["new"], edited["new"]);
    }
}
