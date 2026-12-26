//! Shrinking an attached picture: endpoints cap the size of a request, and a pasted
//! screenshot as base64 easily passes it.

use std::io::{Cursor, Read};
use std::path::Path;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};

use crate::{UPLOAD_MAX, base64_decode, base64_encode, image_ext, image_mime};
use api::views::ImagePart as Image;
use serde::{Deserialize, Serialize};

/// `picture.*`: how an attached picture is shrunk before it is sent and stored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Picture {
    /// Longest side, pixels; larger pictures are scaled down to it.
    pub max_side: u32,
    /// JPEG quality, 1 to 100, of a re-encoded picture.
    pub quality: u8,
}

impl Default for Picture {
    fn default() -> Self {
        Self {
            max_side: 1024,
            quality: 80,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadError {
    Read,
    Empty,
    Large,
    Invalid,
}

/// A signature alone is not a picture. Decode the first frame under the
/// same limits for downloads, files and uploads. Reuse it if a message needs scaling.
fn checked(bytes: &[u8]) -> Result<(&'static str, DynamicImage), ReadError> {
    let ext = match bytes.len() {
        0 => return Err(ReadError::Empty),
        n if n > UPLOAD_MAX => return Err(ReadError::Large),
        _ => image_ext(bytes).ok_or(ReadError::Invalid)?,
    };
    let frame = decode(bytes).ok_or(ReadError::Invalid)?;
    Ok((ext, frame))
}

/// Return the extension only after decoding the first frame within the
/// picture limits. The caller can keep the original bytes, including animation.
pub fn validated_extension(bytes: &[u8]) -> Result<&'static str, ReadError> {
    checked(bytes).map(|(ext, _)| ext)
}

/// Crop a square before the UI and notifications apply their masks.
/// Decode with the usual limits and keep transparent edges.
pub fn avatar_square(bytes: &[u8], [x, y, side]: [u32; 3]) -> Result<Vec<u8>, ReadError> {
    let (_, image) = checked(bytes)?;
    if side == 0
        || side > 2048
        || side > image.width().saturating_sub(x)
        || side > image.height().saturating_sub(y)
    {
        return Err(ReadError::Invalid);
    }
    let mut out = Cursor::new(Vec::new());
    image
        .crop_imm(x, y, side, side)
        .write_to(&mut out, ImageFormat::Png)
        .map_err(|_| ReadError::Invalid)?;
    Ok(out.into_inner())
}

/// Read at most one byte beyond the limit even if a chosen file grows.
pub fn read(path: &Path) -> Result<(&'static str, Vec<u8>), ReadError> {
    let metadata = path.metadata().map_err(|_| ReadError::Read)?;
    if !metadata.is_file() {
        return Err(ReadError::Read);
    }
    if metadata.len() > UPLOAD_MAX as u64 {
        return Err(ReadError::Large);
    }
    let file = std::fs::File::open(path).map_err(|_| ReadError::Read)?;
    let mut bytes = Vec::with_capacity(metadata.len() as usize + 1);
    file.take(UPLOAD_MAX as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ReadError::Read)?;
    let ext = validated_extension(&bytes)?;
    Ok((image_mime(ext), bytes))
}

/// The extension comes from the bytes, regardless of the caller's MIME hint.
pub fn upload(image: &Image) -> Result<(&'static str, Vec<u8>), ReadError> {
    let bytes = upload_bytes(image)?;
    let ext = validated_extension(&bytes)?;
    Ok((ext, bytes))
}

fn upload_bytes(image: &Image) -> Result<Vec<u8>, ReadError> {
    // Allow wrapped lines, but never allocate for unbounded whitespace or data.
    if image.data_base64.len() > 2 * UPLOAD_MAX {
        return Err(ReadError::Large);
    }
    base64_decode(&image.data_base64).ok_or(ReadError::Invalid)
}

const FLOOR: u32 = 128;

/// Validate a message picture before posting. Preserve small pictures (including
/// animations) intact. If scaling is needed, use the first frame. The saved bytes
/// and the canonical padded base64 delivered to the model must always agree.
pub fn prepare(
    mut image: Image,
    params: &Picture,
    max_bytes: Option<u32>,
) -> Result<(Image, Vec<u8>), ReadError> {
    let budget = max_bytes.map_or(usize::MAX, |n| n as usize);
    let bytes = upload_bytes(&image)?;
    let (ext, decoded) = checked(&bytes)?;
    if decoded.width().max(decoded.height()) <= params.max_side
        && bytes.len().div_ceil(3) * 4 <= budget
    {
        image.mime = image_mime(ext).into();
        if image.data_base64.len() != bytes.len().div_ceil(3) * 4
            || image.data_base64.bytes().any(|b| b.is_ascii_whitespace())
        {
            image.data_base64 = base64_encode(&bytes);
        }
        return Ok((image, bytes));
    }
    drop((image, bytes));
    let original = DynamicImage::ImageRgb8(flatten(decoded));
    let longest = original.width().max(original.height());
    // JPEG stores each dimension in two bytes.
    let mut side = longest.min(params.max_side.clamp(1, u32::from(u16::MAX)));
    let mut quality = params.quality.clamp(1, 100);
    // Each group of up to three JPEG bytes needs four padded base64 characters.
    let jpeg_budget = (budget / 4 * 3).min(UPLOAD_MAX);
    let mut jpeg = Vec::new();
    loop {
        let scaled = (side < longest).then(|| original.resize(side, side, FilterType::Triangle));
        let rgb = scaled
            .as_ref()
            .unwrap_or(&original)
            .as_rgb8()
            .expect("resizing preserves RGB");
        // Keep the same pixels through quality retries. Always scale from the
        // original when reducing size so resampling errors cannot accumulate.
        loop {
            jpeg.clear();
            JpegEncoder::new_with_quality(&mut jpeg, quality)
                .encode_image(rgb)
                .expect("RGB with JPEG dimensions encodes to memory");
            if jpeg.len() <= jpeg_budget {
                return Ok((
                    Image {
                        mime: "image/jpeg".into(),
                        data_base64: base64_encode(&jpeg),
                    },
                    jpeg,
                ));
            }
            if quality <= 40 {
                break;
            }
            quality -= 20;
        }
        if side <= FLOOR {
            return Err(ReadError::Large);
        }
        side = (side * 3 / 4).max(FLOOR);
    }
}

fn decode(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(
        reader.format()?,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::Gif | ImageFormat::WebP
    ) {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || u64::from(width) * u64::from(height) > (32 << 20) {
        return None;
    }
    // Preserve ImageReader::decode's allocation check when reusing the decoder.
    limits.reserve(decoder.total_bytes()).ok()?;
    decoder.set_limits(limits).ok()?;
    DynamicImage::from_decoder(decoder).ok()
}

/// Transparent pixels become white: JPEG has no alpha, and black is unreadable.
fn flatten(img: DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.into_rgb8();
    }
    let rgba = img.into_rgba8();
    let (width, height) = rgba.dimensions();
    let mut data = rgba.into_raw();
    // Compact in place. Each write is at or behind the channel just read.
    let pixels = data.len() / 4;
    for i in 0..pixels {
        let alpha = u32::from(data[4 * i + 3]);
        for channel in 0..3 {
            let value = u32::from(data[4 * i + channel]);
            data[3 * i + channel] = ((value * alpha + 255 * (255 - alpha)) / 255) as u8;
        }
    }
    data.truncate(pixels * 3);
    RgbImage::from_raw(width, height, data).expect("three channels per pixel")
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbaImage};

    /// A noisy picture: compresses badly, like a photo or a busy screenshot.
    fn noisy(w: u32, h: u32) -> Image {
        let mut seed = 7u32;
        let img = RgbImage::from_fn(w, h, |_, _| {
            let mut next = || {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                (seed >> 24) as u8
            };
            Rgb([next(), next(), next()])
        });
        let mut png = Vec::new();
        img.write_to(&mut Cursor::new(&mut png), ImageFormat::Png)
            .unwrap();
        Image {
            mime: "image/png".into(),
            data_base64: base64_encode(&png),
        }
    }

    fn size(image: &Image) -> (u32, u32) {
        let bytes = crate::base64_decode(&image.data_base64).unwrap();
        let img = decode(&bytes).unwrap();
        (img.width(), img.height())
    }

    #[test]
    fn avatar_crop_preserves_alpha_and_rejects_out_of_bounds_squares() {
        let source = RgbaImage::from_fn(3, 5, |x, y| image::Rgba([x as u8, y as u8, 0, 77]));
        let mut bytes = Vec::new();
        source
            .write_to(&mut Cursor::new(&mut bytes), ImageFormat::Png)
            .unwrap();
        let png = avatar_square(&bytes, [1, 2, 2]).unwrap();
        let result = decode(&png).unwrap().to_rgba8();
        assert_eq!(result.dimensions(), (2, 2));
        assert_eq!(result.get_pixel(1, 1), source.get_pixel(2, 3));
        for square in [
            [0, 0, 0],
            [0, 4, 2],
            [2, 0, 2],
            [u32::MAX, 0, 1],
            [0, 0, u32::MAX],
        ] {
            assert_eq!(avatar_square(&bytes, square), Err(ReadError::Invalid));
        }
    }

    #[test]
    fn flatten_reuses_rgb_and_rgba_storage_and_composites_on_white() {
        let rgb = RgbImage::from_pixel(2, 1, Rgb([1, 2, 3]));
        let ptr = rgb.as_ptr();
        assert_eq!(flatten(rgb.into()).as_ptr(), ptr);

        let rgba =
            RgbaImage::from_raw(3, 1, vec![0, 0, 0, 0, 0, 127, 255, 128, 11, 12, 13, 255]).unwrap();
        let ptr = rgba.as_ptr();
        let flat = flatten(rgba.into());
        assert_eq!(flat.as_ptr(), ptr);
        assert_eq!(flat.into_raw(), [255, 255, 255, 127, 190, 255, 11, 12, 13]);
    }

    #[test]
    fn small_pictures_are_untouched() {
        let img = noisy(16, 16);
        let (sent, stored) = prepare(img.clone(), &Picture::default(), None).unwrap();
        assert_eq!(sent, img);
        assert_eq!(base64_encode(&stored), img.data_base64);
    }

    #[test]
    fn content_determines_mime_even_for_animated_formats() {
        for (format, mime) in [
            (ImageFormat::WebP, "image/webp"),
            (ImageFormat::Gif, "image/gif"),
        ] {
            let mut bytes = Vec::new();
            RgbaImage::new(16, 16)
                .write_to(&mut Cursor::new(&mut bytes), format)
                .unwrap();
            let img = Image {
                mime: "image/png".into(),
                data_base64: format!(" {} ", base64_encode(&bytes)),
            };
            let (sent, stored) = prepare(img, &Picture::default(), None).unwrap();
            assert_eq!(sent.mime, mime);
            assert_eq!(sent.data_base64, base64_encode(&bytes));
            assert_eq!(stored, bytes);
        }
    }

    #[test]
    fn checking_an_animation_preserves_all_original_frames() {
        let mut bytes = Vec::new();
        let frames = [0, 255]
            .map(|c| image::Frame::new(RgbaImage::from_pixel(2, 2, image::Rgba([c, 0, 0, 255]))));
        image::codecs::gif::GifEncoder::new(&mut bytes)
            .encode_frames(frames)
            .unwrap();
        let image = Image {
            mime: "image/png".into(),
            data_base64: base64_encode(&bytes),
        };
        let (ext, uploaded) = upload(&image).unwrap();
        assert_eq!(ext, "gif");
        assert_eq!(uploaded, bytes);
        let (sent, saved) = prepare(image, &Picture::default(), None).unwrap();
        assert_eq!(sent.mime, "image/gif");
        assert_eq!(saved, bytes);
    }

    #[test]
    fn signatures_and_truncated_pixel_data_are_not_valid_uploads() {
        let png = base64_decode(&noisy(4, 4).data_base64).unwrap();
        for bad in [
            b"\x89PNG".as_slice(),
            b"GIF89a",
            b"\xff\xd8\xff",
            b"RIFF\0\0\0\0WEBP",
            &png[..png.len() / 2],
        ] {
            assert!(image_ext(bad).is_some());
            assert_eq!(validated_extension(bad), Err(ReadError::Invalid));
            let image = Image {
                mime: "image/png".into(),
                data_base64: base64_encode(bad),
            };
            assert_eq!(upload(&image), Err(ReadError::Invalid));
            assert_eq!(
                prepare(image, &Picture::default(), None),
                Err(ReadError::Invalid)
            );
        }
    }

    #[test]
    fn quality_retries_preserve_pixels_and_count_padded_bytes() {
        let img = noisy(384, 192);
        let params = Picture {
            max_side: 256,
            quality: 80,
        };
        let expected = prepare(
            img.clone(),
            &Picture {
                quality: 60,
                ..params
            },
            None,
        )
        .unwrap()
        .0;
        let exact = expected.data_base64.len() as u32;
        assert_eq!(
            prepare(img.clone(), &params, Some(exact)).unwrap().0,
            expected
        );
        let smaller = prepare(img, &params, Some(exact - 1)).unwrap().0;
        assert_eq!(size(&smaller), (256, 128));
        assert!(smaller.data_base64.len() < exact as usize);
    }

    #[test]
    fn impossible_budget_never_sends_an_oversize_picture() {
        for size in [16, 384] {
            assert_eq!(
                prepare(noisy(size, size / 2), &Picture::default(), Some(1)),
                Err(ReadError::Large)
            );
        }
    }

    #[test]
    fn large_pictures_are_scaled_to_the_longest_side() {
        let out = prepare(noisy(1400, 700), &Picture::default(), None)
            .unwrap()
            .0;
        assert_eq!(out.mime, "image/jpeg");
        assert_eq!(size(&out), (1024, 512));
    }

    #[test]
    fn oversized_settings_cannot_overflow_jpeg_dimensions() {
        let img = noisy(65_536, 1);
        let params = Picture {
            max_side: u32::MAX,
            quality: 40,
        };
        let expected = prepare(
            img.clone(),
            &Picture {
                max_side: 65_535,
                ..params
            },
            None,
        )
        .unwrap()
        .0;
        let budget = expected.data_base64.len() as u32;
        assert!(img.data_base64.len() > budget as usize);
        assert_eq!(prepare(img, &params, Some(budget)).unwrap().0, expected);
    }

    #[test]
    fn the_byte_budget_is_kept() {
        let img = noisy(1200, 900);
        assert!(img.data_base64.len() > 128_000);
        let out = prepare(img, &Picture::default(), Some(60_000)).unwrap().0;
        assert!(out.data_base64.len() <= 60_000, "{}", out.data_base64.len());
        assert_eq!(out.mime, "image/jpeg");
    }

    #[test]
    fn unreadable_pictures_are_rejected() {
        let img = Image {
            mime: "image/png".into(),
            data_base64: base64_encode(b"not a picture"),
        };
        assert_eq!(
            prepare(img.clone(), &Picture::default(), Some(10)),
            Err(ReadError::Invalid)
        );
        let mut malformed = noisy(16, 16);
        malformed.data_base64.push_str("=junk");
        assert_eq!(
            prepare(malformed.clone(), &Picture::default(), Some(10)),
            Err(ReadError::Invalid)
        );
    }
}
