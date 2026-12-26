//! The bounded local media cache: avatars and read-aloud audio under `$SERMO_HOME/media/`.
//!
//! Nothing here is ever archived or distributed; every file can be fetched or synthesised
//! again, so eviction is plain least-recently-used by modification time, which a hit
//! refreshes.

mod cache;
pub mod picture;

pub use cache::{CacheGroup, CacheKey, MediaCache, store_upload, upload_path};

use base64::prelude::{BASE64_STANDARD, BASE64_STANDARD_NO_PAD, Engine as _};
use sha2::{Digest, Sha256};

/// A short stable file stem for a cache key.
pub fn stem(parts: &[&str]) -> String {
    let mut h = Sha256::new();
    for p in parts {
        // Lengths keep adjacent fields distinct even if a voice or text
        // contains a NUL. Only the digest is exposed in the file name.
        h.update((p.len() as u64).to_be_bytes());
        h.update(p.as_bytes());
    }
    h.finalize()[..12]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Cheap signature check used before decoding. A signature alone is insufficient.
fn image_ext(bytes: &[u8]) -> Option<&'static str> {
    match bytes {
        [0x89, b'P', b'N', b'G', ..] => Some("png"),
        [0xFF, 0xD8, 0xFF, ..] => Some("jpg"),
        [b'G', b'I', b'F', b'8', ..] => Some("gif"),
        [
            b'R',
            b'I',
            b'F',
            b'F',
            _,
            _,
            _,
            _,
            b'W',
            b'E',
            b'B',
            b'P',
            ..,
        ] => Some("webp"),
        _ => None,
    }
}

/// The MIME type for an extension returned by [`picture::validated_extension`].
pub fn image_mime(ext: &str) -> &'static str {
    match ext {
        "png" => "image/png",
        "jpg" => "image/jpeg",
        "gif" => "image/gif",
        _ => "image/webp",
    }
}

/// Largest picture a user may set; the UI downsizes first, so this only stops abuse.
pub const UPLOAD_MAX: usize = 8 << 20;

/// Standard base64 with padding.
pub fn base64_encode(bytes: &[u8]) -> String {
    BASE64_STANDARD.encode(bytes)
}

/// Standard base64 with optional padding. Ignore spaces, tabs and line breaks,
/// but reject partial or misplaced padding, trailing data and nonzero spare bits.
pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    let decode = |bytes: &[u8]| {
        if bytes.ends_with(b"=") {
            BASE64_STANDARD.decode(bytes).ok()
        } else {
            BASE64_STANDARD_NO_PAD.decode(bytes).ok()
        }
    };
    // Most images have no line breaks. Try them without a second scan or copy.
    decode(text.as_bytes()).or_else(|| {
        let whitespace = |b| matches!(b, b' ' | b'\n' | b'\r' | b'\t');
        if !text.bytes().any(whitespace) {
            return None;
        }
        let compact = text.bytes().filter(|&b| !whitespace(b)).collect::<Vec<_>>();
        decode(&compact)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips() {
        for sample in [&b""[..], b"h", b"hi", b"hel", b"hello", &[0, 255, 254, 1]] {
            assert_eq!(base64_decode(&base64_encode(sample)).unwrap(), sample);
        }
        assert_eq!(base64_encode(b"hi"), "aGk=");
        assert_eq!(base64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(base64_decode("aGk").unwrap(), b"hi");
        assert_eq!(base64_decode("aG\nVsbG8=").unwrap(), b"hello");
        assert_eq!(base64_decode(" / w\t=\r=\n").unwrap(), [255]);
        assert_eq!(base64_decode("/w").unwrap(), [255]);
        assert_eq!(base64_decode("+/8=").unwrap(), [251, 255]);
        assert_eq!(base64_decode("").unwrap(), b"");
    }

    #[test]
    fn malformed_base64_cannot_be_silently_truncated() {
        for invalid in [
            "a*b",
            "A",
            "AAAAA",
            "=",
            "====",
            "A===",
            "AA=",
            "AA===",
            "AAAA=",
            "A=AA",
            "AA=A",
            "AA==\nAA==",
            "aGk=!",
            "AB",
            "AB==",
            "AAB",
            "AAB=",
            "_w==",
            "AA\0",
            "AA\u{c}",
        ] {
            assert!(base64_decode(invalid).is_none(), "accepted {invalid:?}");
        }
    }

    #[test]
    fn images_by_magic_and_stable_stems() {
        assert_eq!(image_ext(b"\x89PNG\r\n"), Some("png"));
        assert_eq!(image_ext(b"<!DOCTYPE html>"), None);
        assert_eq!(stem(&["a", "b"]), stem(&["a", "b"]));
        assert_ne!(stem(&["ab", ""]), stem(&["a", "b"]));
        assert_ne!(stem(&["a\0b", "c"]), stem(&["a", "b\0c"]));
        assert_eq!(stem(&["x"]).len(), 24);
    }
}
