//! Image recipes' native primitives: decode, crop, resize and encode. Pixels are far too slow
//! to push through Shadowlang (about a microsecond and 20 fuel steps each), so recipes call these,
//! and the library around them (sizes, crops, `<picture>`) stays in Shadowlang.
//!
//! Decoding and encoding perform `Derive`, so they only run where waiting on a recipe may: in a
//! recipe's work, a job or a schedule. Resizing and encoding carry a version in their names
//! (`Image.resize@1`, `Image.encode@1`), hashed into every caller, so a better codec gives new
//! recipe keys instead of changing what an old key names.

use crate::eval::{R, fail};
use crate::value::*;
use image::{DynamicImage, ImageEncoder, RgbaImage};
use std::io::Cursor;
use std::sync::Arc;

/// The most pixels one image may hold, decoded or made: 40 megapixels.
pub const MAX_PIXELS: u64 = 40_000_000;
/// The longest side an image may have.
pub const MAX_SIDE: u32 = 16_384;

fn check_size(w: u32, h: u32) -> Result<(), String> {
    if w == 0 || h == 0 {
        return Err("an image needs at least one pixel each way".into());
    }
    if w > MAX_SIDE || h > MAX_SIDE || (w as u64) * (h as u64) > MAX_PIXELS {
        return Err(format!("{w}x{h} is larger than images may be ({MAX_SIDE} pixels a side, {} megapixels)", MAX_PIXELS / 1_000_000));
    }
    Ok(())
}

/// Decode JPEG, PNG, GIF (its first frame) or WebP, turned upright as its EXIF says.
pub fn decode(bytes: &[u8]) -> Result<RgbaImage, String> {
    use image::ImageDecoder;
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_PIXELS * 8);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().map_err(|e| format!("not an image this runtime reads: {e}"))?;
    let (w, h) = decoder.dimensions();
    check_size(w, h)?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("the image does not decode: {e}"))?;
    img.apply_orientation(orientation);
    Ok(img.to_rgba8())
}

/// Encode as AVIF, JPEG or PNG. Only pixels are written: no metadata from the source survives.
pub fn encode(img: &RgbaImage, format: &str, quality: i64) -> Result<Vec<u8>, String> {
    if !(1..=100).contains(&quality) {
        return Err(format!("quality must be 1 to 100 (got {quality})"));
    }
    let (w, h) = img.dimensions();
    let mut out = Vec::new();
    match format {
        // WebAssembly has no AVIF encoder: rav1e is slow there and as large as the rest together.
        #[cfg(target_family = "wasm")]
        "avif" => return Err("this build of Shadowlang encodes no AVIF".into()),
        #[cfg(not(target_family = "wasm"))]
        "avif" => {
            let px: Vec<ravif::RGBA8> = img.as_raw().as_chunks::<4>().0.iter().map(|&[r, g, b, a]| ravif::RGBA8::new(r, g, b, a)).collect();
            let enc = ravif::Encoder::new().with_quality(quality as f32).with_alpha_quality(quality as f32).with_speed(6).with_num_threads(Some(1));
            let done = enc.encode_rgba(ravif::Img::new(px.as_slice(), w as usize, h as usize)).map_err(|e| e.to_string())?;
            out = done.avif_file;
        }
        "jpeg" => {
            let rgb = DynamicImage::ImageRgba8(img.clone()).to_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality as u8)
                .write_image(rgb.as_raw(), w, h, image::ExtendedColorType::Rgb8)
                .map_err(|e| e.to_string())?;
        }
        "png" => {
            image::codecs::png::PngEncoder::new(&mut out).write_image(img.as_raw(), w, h, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
        }
        other => return Err(format!("images are encoded as \"avif\", \"jpeg\" or \"png\" (got {})", quote(other))),
    }
    Ok(out)
}

fn pixels(v: &Value) -> R<&Arc<RgbaImage>> {
    match v {
        Value::Pixels(p) => Ok(p),
        _ => fail("runtime", "expected decoded pixels"),
    }
}

fn int(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_int()).unwrap_or(0)
}

fn side(n: i64, what: &str) -> R<u32> {
    if n < 1 || n > MAX_SIDE as i64 {
        return fail("runtime", format!("{what} must be 1 to {MAX_SIDE} (got {n})"));
    }
    Ok(n as u32)
}

/// The pure primitives: sizes, crop and resize.
pub(crate) fn call(name: &str, a: &[Value]) -> Option<R<Value>> {
    Some((|| -> R<Value> {
        match name {
            "Image.width" => Ok(Value::Int(pixels(a.first().unwrap_or(&Value::Unit))?.width() as i64)),
            "Image.height" => Ok(Value::Int(pixels(a.first().unwrap_or(&Value::Unit))?.height() as i64)),
            "Image.crop" => {
                // The box is clamped to the image, so a crop never reads outside it.
                let p = pixels(a.first().unwrap_or(&Value::Unit))?;
                let (iw, ih) = (p.width() as i64, p.height() as i64);
                let x = int(a.get(1)).clamp(0, iw - 1);
                let y = int(a.get(2)).clamp(0, ih - 1);
                let w = int(a.get(3)).clamp(1, iw - x);
                let h = int(a.get(4)).clamp(1, ih - y);
                let out = image::imageops::crop_imm(&**p, x as u32, y as u32, w as u32, h as u32).to_image();
                Ok(Value::Pixels(Arc::new(out)))
            }
            "Image.resize@1" => {
                let p = pixels(a.first().unwrap_or(&Value::Unit))?;
                let (w, h) = (side(int(a.get(1)), "the width")?, side(int(a.get(2)), "the height")?);
                if let Err(e) = check_size(w, h) {
                    return fail("runtime", e);
                }
                let out = image::imageops::resize(&**p, w, h, image::imageops::FilterType::Lanczos3);
                Ok(Value::Pixels(Arc::new(out)))
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

/// Whether `name` is one of the pure image primitives.
pub(crate) fn is_pure(name: &str) -> bool {
    matches!(name, "Image.width" | "Image.height" | "Image.crop" | "Image.resize@1")
}

/// Fuel for work on `n` pixels: one step per thousand, so a recipe's fuel still bounds it.
pub(crate) fn fuel_for(n: u64) -> usize {
    (n / 1000) as usize
}
