//! Image recipes' native primitives: decode, crop, resize and encode. Pixels are far too slow
//! to push through Shadowlang (about a microsecond and 20 fuel steps each), so recipes call these,
//! and the library around them (sizes, crops, `<picture>`) stays in Shadowlang.
//!
//! Decoding and encoding perform `Derive`, so they only run where waiting on a recipe may: in a
//! recipe's work, a job or a schedule. Resizing and encoding carry a version in their names
//! (`Image.resize@1`, `Image.encode@1`), hashed into every caller, so a better codec gives new
//! recipe keys instead of changing what an old key names.
//!
//! Work on a picture takes steps for its pixels, as other built-ins do for their data (cost.rs),
//! and a server does it beside the threads that answer requests (`turns::aside`).

use crate::eval::{R, Runtime, fail};
use crate::turns::aside;
use crate::value::*;
use image::{DynamicImage, ImageDecoder, ImageEncoder, ImageFormat, RgbaImage};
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

/// How much work something is, in units of about a nanosecond (cost.rs).
fn units(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}

fn area(p: &RgbaImage) -> u64 {
    p.width() as u64 * p.height() as u64
}

/// What `Image.decode@1` takes, by the size of the file and of the picture that its first bytes
/// announce.
pub(crate) fn work_of_decode(bytes: &[u8]) -> Result<usize, String> {
    let (w, h) = open(bytes)?.dimensions();
    let (byte, pixel) = match image::guess_format(bytes) {
        // A progressive one. Others take a third of it.
        Ok(ImageFormat::Jpeg) => (40, 10),
        Ok(ImageFormat::WebP) => (10, 30),
        _ => (10, 12),
    };
    Ok(units(bytes.len() as u64 * byte + w as u64 * h as u64 * pixel))
}

/// What `Image.crop` takes: a copy of the part.
pub(crate) fn work_of_crop(a: &[Value]) -> usize {
    let Some(Value::Pixels(p)) = a.first() else { return 0 };
    let side = |i: usize, most: u32| int(a.get(i)).clamp(0, most as i64) as u64;
    units(side(3, p.width()) * side(4, p.height()) * 2)
}

/// What `Image.resize@1` takes. It makes the new rows first, at the old width, and then the
/// columns. Each value is a sum over 6 pixels, or over 6 times as many as the picture shrinks.
pub(crate) fn work_of_resize(a: &[Value]) -> usize {
    let Some(Value::Pixels(p)) = a.first() else { return 0 };
    let (iw, ih) = (p.width() as u64, p.height() as u64);
    let side = |i: usize| int(a.get(i)).clamp(0, MAX_SIDE as i64) as u64;
    let (w, h) = (side(1), side(2));
    units(9 * (iw * ih.max(h) + h * iw.max(w)) + 16 * h * (iw + w))
}

/// What `Image.encode@1` takes. AVIF searches long for small files, longer for good ones.
pub(crate) fn work_of_encode(p: &RgbaImage, format: &str, quality: i64) -> usize {
    let q = quality.clamp(1, 100) as u64;
    let each = match format {
        "avif" => 1_500 + q * q * 7 / 10,
        "jpeg" => 32,
        _ => 12,
    };
    units(area(p) * each)
}

/// Decode JPEG, PNG, GIF (its first frame) or WebP, turned upright as its EXIF says.
pub fn decode(bytes: &[u8]) -> Result<RgbaImage, String> {
    let mut decoder = open(bytes)?;
    let orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).map_err(|e| format!("the image does not decode: {e}"))?;
    img.apply_orientation(orientation);
    Ok(img.to_rgba8())
}

/// Read a file as far as it says how large the picture is, which has to be one that may be made.
fn open(bytes: &[u8]) -> Result<impl ImageDecoder, String> {
    let mut reader = image::ImageReader::new(Cursor::new(bytes)).with_guessed_format().map_err(|e| e.to_string())?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(MAX_PIXELS * 8);
    reader.limits(limits);
    let decoder = reader.into_decoder().map_err(|e| format!("not an image this runtime reads: {e}"))?;
    let (w, h) = decoder.dimensions();
    check_size(w, h)?;
    Ok(decoder)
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
pub(crate) fn call(rt: &Runtime, name: &str, a: &[Value]) -> Option<R<Value>> {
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
                let p = p.clone();
                let work = move || image::imageops::crop_imm(&*p, x as u32, y as u32, w as u32, h as u32).to_image();
                Ok(Value::Pixels(Arc::new(aside(work_of_crop(a), rt.makes_recipe(), work, held))))
            }
            "Image.resize@1" => {
                let p = pixels(a.first().unwrap_or(&Value::Unit))?;
                let (w, h) = (side(int(a.get(1)), "the width")?, side(int(a.get(2)), "the height")?);
                // It has the new height and the old width in between.
                if let Err(e) = check_size(w, h).and_then(|()| check_size(p.width(), h)) {
                    return fail("runtime", e);
                }
                let p = p.clone();
                let work = move || image::imageops::resize(&*p, w, h, image::imageops::FilterType::Lanczos3);
                Ok(Value::Pixels(Arc::new(aside(work_of_resize(a), rt.makes_recipe(), work, held))))
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

/// The memory that a picture's pixels take.
pub(crate) fn held(p: &RgbaImage) -> usize {
    p.as_raw().capacity()
}

/// Whether `name` is one of the pure image primitives.
pub(crate) fn is_pure(name: &str) -> bool {
    matches!(name, "Image.width" | "Image.height" | "Image.crop" | "Image.resize@1")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost::STEP;

    #[test]
    fn a_picture_takes_the_steps_that_the_guide_says() {
        let p = RgbaImage::new(800, 600);
        let steps = |format: &str, quality: i64| work_of_encode(&p, format, quality) / STEP;
        assert_eq!([steps("avif", 60), steps("jpeg", 60), steps("png", 60)], [30_150_000, 240_000, 90_000]);
        assert!(steps("avif", 1) < steps("avif", 100) / 5);
        let to = |w: i64, h: i64| work_of_resize(&[Value::Pixels(Arc::new(p.clone())), Value::Int(w), Value::Int(h)]) / STEP;
        assert!(to(400, 300) < to(800, 600) && to(800, 600) < to(1600, 1200));
    }
}
