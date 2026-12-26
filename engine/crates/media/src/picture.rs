//! Shrinking an attached picture: endpoints cap the size of a request, and a pasted
//! screenshot as base64 easily passes it.

use std::io::Cursor;

use image::codecs::jpeg::JpegEncoder;
use image::imageops::FilterType;
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage};

use crate::base64_encode;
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

/// Stop reducing the longest side here, even if still over budget.
const FLOOR: u32 = 128;

/// Scale the picture to `params.max_side` and re-encode until its padded base64
/// text fits `max_bytes` or the longest side reaches 128 pixels. Pictures already
/// within both limits and pictures that cannot be read pass through unchanged.
pub fn prepare(image: Image, params: &Picture, max_bytes: Option<u32>) -> Image {
    let budget = max_bytes.map_or(usize::MAX, |n| n as usize);
    let keep_until = (image.data_base64.len() <= budget).then_some(params.max_side);
    let Some(decoded) =
        crate::base64_decode(&image.data_base64).and_then(|bytes| decode(&bytes, keep_until))
    else {
        return image;
    };
    drop(image);
    let original = DynamicImage::ImageRgb8(flatten(decoded));
    let longest = original.width().max(original.height());
    // JPEG stores each dimension in two bytes.
    let mut side = longest.min(params.max_side.clamp(FLOOR, u32::from(u16::MAX)));
    let mut quality = params.quality.clamp(1, 100);
    // Each group of up to three JPEG bytes needs four padded base64 characters.
    let jpeg_budget = budget / 4 * 3;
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
            if jpeg.len() <= jpeg_budget || side <= FLOOR {
                return Image {
                    mime: "image/jpeg".into(),
                    data_base64: base64_encode(&jpeg),
                };
            }
            if quality <= 40 {
                break;
            }
            quality -= 20;
        }
        side = (side * 3 / 4).max(FLOOR);
    }
}

fn decode(bytes: &[u8], keep_until: Option<u32>) -> Option<DynamicImage> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    if !matches!(reader.format()?, ImageFormat::Png | ImageFormat::Jpeg) {
        return None;
    }
    // A decompression bomb is a reason to send the picture untouched, not to allocate.
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(256 << 20);
    reader.limits(limits.clone());
    let mut decoder = reader.into_decoder().ok()?;
    // Only the header is needed to pass through a picture within both limits.
    let (width, height) = decoder.dimensions();
    if width == 0 || height == 0 || keep_until.is_some_and(|side| width.max(height) <= side) {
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
        let img = decode(&bytes, None).unwrap();
        (img.width(), img.height())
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
        let bytes = crate::base64_decode(&img.data_base64).unwrap();
        assert!(decode(&bytes, Some(16)).is_none());
        assert!(decode(&bytes, Some(15)).is_some());
        assert_eq!(prepare(img.clone(), &Picture::default(), None), img);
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
        );
        let exact = expected.data_base64.len() as u32;
        assert_eq!(prepare(img.clone(), &params, Some(exact)), expected);
        let smaller = prepare(img, &params, Some(exact - 1));
        assert_eq!(size(&smaller), (256, 128));
        assert!(smaller.data_base64.len() < exact as usize);
    }

    #[test]
    fn impossible_budget_stops_at_the_original_aspect_ratio_and_floor() {
        let img = noisy(384, 192);
        let expected = prepare(
            img.clone(),
            &Picture {
                max_side: FLOOR,
                quality: 40,
            },
            None,
        );
        let out = prepare(img, &Picture::default(), Some(0));
        assert_eq!(size(&out), (FLOOR, FLOOR / 2));
        assert_eq!(out, expected);
    }

    #[test]
    fn large_pictures_are_scaled_to_the_longest_side() {
        let out = prepare(noisy(1400, 700), &Picture::default(), None);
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
        );
        let budget = expected.data_base64.len() as u32;
        assert!(img.data_base64.len() > budget as usize);
        assert_eq!(prepare(img, &params, Some(budget)), expected);
    }

    #[test]
    fn the_byte_budget_is_kept() {
        let img = noisy(1200, 900);
        assert!(img.data_base64.len() > 128_000);
        let out = prepare(img, &Picture::default(), Some(60_000));
        assert!(out.data_base64.len() <= 60_000, "{}", out.data_base64.len());
        assert_eq!(out.mime, "image/jpeg");
    }

    #[test]
    fn unreadable_pictures_pass_through() {
        let img = Image {
            mime: "image/png".into(),
            data_base64: base64_encode(b"not a picture"),
        };
        assert_eq!(prepare(img.clone(), &Picture::default(), Some(10)), img);
        let mut malformed = noisy(16, 16);
        malformed.data_base64.push_str("=junk");
        assert_eq!(
            prepare(malformed.clone(), &Picture::default(), Some(10)),
            malformed
        );
    }
}
