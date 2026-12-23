//! Source assets (docs/assets.md): files declared with `asset name = "path"` and kept in
//! the code store by the sha256 of their bytes.
//!
//! The store holds `assets/<hex sha256>` as JSON, `{"media": "image/png", "b64": "..."}`, so
//! every store (a folder, a bucket, the Hub) can hold it, and the Hub checks it like any
//! content-addressed object: the bytes must hash to the key.
//!
//! The kind and media type of binary files come from their bytes, never from the file name.
//! Text kinds (CSS, JavaScript) can't be told apart by their bytes, so those come from the
//! extension, and must be UTF-8.

use crate::ast::AssetMeta;
use base64::Engine;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// The largest source asset (decided 2026-12-19): bigger media belongs in data or a bucket.
pub const MAX_ASSET: usize = 25 * 1024 * 1024;

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

/// Where an asset's bytes live in the code store.
pub fn asset_key(sha: &str) -> String {
    format!("assets/{sha}")
}

/// The stored object for an asset's bytes.
pub fn asset_body(media: &str, bytes: &[u8]) -> String {
    json!({ "media": media, "b64": base64::engine::general_purpose::STANDARD.encode(bytes) }).to_string()
}

/// The bytes and media type of a stored asset object, checked against its key.
pub fn read_asset_body(key: &str, body: &str) -> Result<(String, Vec<u8>), String> {
    let v: Value = serde_json::from_str(body).map_err(|_| format!("{key}: not an asset"))?;
    let media = v.get("media").and_then(Value::as_str).ok_or_else(|| format!("{key}: not an asset"))?;
    let b64 = v.get("b64").and_then(Value::as_str).ok_or_else(|| format!("{key}: not an asset"))?;
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| format!("{key}: not an asset"))?;
    if bytes.len() > MAX_ASSET {
        return Err(format!("{key}: an asset may be at most {} MiB", MAX_ASSET / (1024 * 1024)));
    }
    // `assets/<sha>` in a code store, `data/<env>/outputs/<sha>` for what a recipe made.
    let tail = key.rsplit_once('/').map_or("", |(_, t)| t);
    if sha256_hex(&bytes) != tail {
        return Err(format!("{key}: bytes do not hash to the key"));
    }
    Ok((media.to_string(), bytes))
}

/// The file extension a URL for this media type ends with.
pub fn ext_for(media: &str) -> &'static str {
    match media {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/gif" => "gif",
        "image/webp" => "webp",
        "image/avif" => "avif",
        "image/svg+xml" => "svg",
        "image/x-icon" => "ico",
        "text/css" => "css",
        "text/javascript" => "js",
        "font/woff2" => "woff2",
        "font/woff" => "woff",
        "font/ttf" => "ttf",
        "font/otf" => "otf",
        "application/json" => "json",
        "text/plain" => "txt",
        "application/pdf" => "pdf",
        "application/wasm" => "wasm",
        _ => "bin",
    }
}

fn be16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]) as u32)
}
fn le16(b: &[u8], at: usize) -> Option<u32> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]) as u32)
}
fn le24(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes([*b.get(at)?, *b.get(at + 1)?, *b.get(at + 2)?, 0]))
}
fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes([*b.get(at)?, *b.get(at + 1)?, *b.get(at + 2)?, *b.get(at + 3)?]))
}

/// Width and height from a JPEG's first frame header.
fn jpeg_size(b: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2;
    while i + 4 <= b.len() {
        if b[i] != 0xFF {
            return None;
        }
        let m = b[i + 1];
        if m == 0xFF {
            i += 1;
            continue;
        }
        if m == 0xD8 || m == 0x01 || (0xD0..=0xD7).contains(&m) {
            i += 2;
            continue;
        }
        let len = be16(b, i + 2)? as usize;
        // SOF0..SOF15, except DHT (C4), JPG (C8) and DAC (CC).
        if (0xC0..=0xCF).contains(&m) && m != 0xC4 && m != 0xC8 && m != 0xCC {
            return Some((be16(b, i + 7)?, be16(b, i + 5)?));
        }
        i += 2 + len;
    }
    None
}

fn webp_size(b: &[u8]) -> Option<(u32, u32)> {
    match b.get(12..16)? {
        b"VP8 " => Some((le16(b, 26)? & 0x3FFF, le16(b, 28)? & 0x3FFF)),
        b"VP8L" => {
            let bits = u32::from_le_bytes([*b.get(21)?, *b.get(22)?, *b.get(23)?, *b.get(24)?]);
            Some(((bits & 0x3FFF) + 1, ((bits >> 14) & 0x3FFF) + 1))
        }
        b"VP8X" => Some((le24(b, 24)? + 1, le24(b, 27)? + 1)),
        _ => None,
    }
}

fn utf8(bytes: &[u8], what: &str) -> Result<(), String> {
    std::str::from_utf8(bytes).map(|_| ()).map_err(|_| format!("a {what} asset must be UTF-8 text"))
}

/// What a file is, from its bytes (and, for text kinds, its extension).
pub fn sniff(path: &str, bytes: &[u8]) -> Result<AssetMeta, String> {
    if bytes.len() > MAX_ASSET {
        return Err(format!(
            "{path} is {} MiB; an asset may be at most {} MiB (keep bigger media in data or a bucket)",
            bytes.len() / (1024 * 1024),
            MAX_ASSET / (1024 * 1024)
        ));
    }
    let ext = path.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let image = |media: &str, size: Option<(u32, u32)>| ("Image", media.to_string(), size);
    let (kind, media, size): (&str, String, Option<(u32, u32)>) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        image("image/png", be32(bytes, 16).zip(be32(bytes, 20)))
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        image("image/jpeg", jpeg_size(bytes))
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        image("image/gif", le16(bytes, 6).zip(le16(bytes, 8)))
    } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        image("image/webp", webp_size(bytes))
    } else if bytes.get(4..12) == Some(b"ftypavif") || bytes.get(4..12) == Some(b"ftypavis") {
        image("image/avif", avif_size(bytes))
    } else if bytes.starts_with(&[0, 0, 1, 0]) {
        image("image/x-icon", None)
    } else if bytes.starts_with(b"wOF2") {
        ("Font", "font/woff2".into(), None)
    } else if bytes.starts_with(b"wOFF") {
        ("Font", "font/woff".into(), None)
    } else if bytes.starts_with(&[0, 1, 0, 0]) || bytes.starts_with(b"true") {
        ("Font", "font/ttf".into(), None)
    } else if bytes.starts_with(b"OTTO") {
        ("Font", "font/otf".into(), None)
    } else if bytes.starts_with(b"%PDF-") {
        ("File", "application/pdf".into(), None)
    } else if bytes.starts_with(b"\0asm") {
        ("File", "application/wasm".into(), None)
    } else {
        match ext.as_str() {
            "css" => {
                utf8(bytes, "CSS")?;
                ("Css", "text/css".into(), None)
            }
            "js" | "mjs" => {
                utf8(bytes, "JavaScript")?;
                ("Js", "text/javascript".into(), None)
            }
            "svg" => {
                utf8(bytes, "SVG")?;
                let t = String::from_utf8_lossy(bytes);
                if !t.contains("<svg") {
                    return Err(format!("{path} has no <svg> element"));
                }
                ("Image", "image/svg+xml".into(), None)
            }
            "json" => {
                utf8(bytes, "JSON")?;
                ("File", "application/json".into(), None)
            }
            "txt" | "md" => {
                utf8(bytes, "text")?;
                ("File", "text/plain".into(), None)
            }
            _ => ("File", "application/octet-stream".into(), None),
        }
    };
    Ok(AssetMeta { sha256: sha256_hex(bytes), kind: kind.into(), media, size: bytes.len() as u64, width: size.map(|s| s.0), height: size.map(|s| s.1) })
}

/// An AVIF's size, from its image spatial extents (`ispe`) property.
fn avif_size(b: &[u8]) -> Option<(u32, u32)> {
    let at = b.windows(4).position(|w| w == b"ispe")?;
    let u = |i: usize| b.get(i..i + 4).map(|x| u32::from_be_bytes([x[0], x[1], x[2], x[3]]));
    Some((u(at + 8)?, u(at + 12)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_size_and_kind() {
        let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
        b.extend_from_slice(&640u32.to_be_bytes());
        b.extend_from_slice(&480u32.to_be_bytes());
        let m = sniff("logo.whatever", &b).unwrap();
        assert_eq!((m.kind.as_str(), m.media.as_str(), m.width, m.height), ("Image", "image/png", Some(640), Some(480)));
    }

    #[test]
    fn text_kinds_by_extension() {
        assert_eq!(sniff("site.css", b"a{color:red}").unwrap().kind, "Css");
        assert_eq!(sniff("map.js", b"export {}").unwrap().kind, "Js");
        assert!(sniff("bad.css", &[0xFF, 0xFE, 0x00]).is_err());
        assert_eq!(sniff("notes.bin", &[1, 2, 3]).unwrap().media, "application/octet-stream");
    }

    #[test]
    fn body_round_trip_checks_hash() {
        let bytes = b"hello";
        let key = asset_key(&sha256_hex(bytes));
        let body = asset_body("text/plain", bytes);
        assert_eq!(read_asset_body(&key, &body).unwrap().1, bytes);
        assert!(read_asset_body("assets/00", &body).is_err());
    }
}
