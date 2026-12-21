//! Bytes: raw binary data. Written out as
//! `{$:"bytes", b: <base64>}`, so table rows can hold them as plain JSON.

use crate::eval::{R, fail};
use crate::value::*;
use base64::Engine;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
use std::sync::Arc;

/// Largest Bytes value a program can build.
pub const MAX_BYTES: usize = 16 * 1024 * 1024;

pub fn bytes_value(b: Vec<u8>) -> R<Value> {
    if b.len() > MAX_BYTES {
        return fail("runtime", format!("Bytes larger than {MAX_BYTES} bytes"));
    }
    Ok(Value::Bytes(Arc::new(b)))
}

fn bytes_of(v: &Value) -> R<&[u8]> {
    match v {
        Value::Bytes(b) => Ok(b),
        _ => fail("runtime", "expected Bytes"),
    }
}

/// Clamp a slice bound the way List and Text do.
fn clamp(n: i64, len: usize) -> usize {
    n.clamp(0, len as i64) as usize
}

/// Node's forgiving base64 decoder: padding optional, stray trailing bits ignored.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &base64::alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent).with_decode_allow_trailing_bits(true),
);

pub(crate) fn call(name: &str, a: &[Value]) -> Option<R<Value>> {
    if !name.starts_with("Bytes.") {
        return None;
    }
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    let int = |i: usize| a.get(i).and_then(|v| v.as_int()).unwrap_or(0);
    Some((|| -> R<Value> {
        match name {
            "Bytes.fromText" => bytes_value(arg(0).as_str().unwrap_or_default().as_bytes().to_vec()),
            "Bytes.toText" => {
                let b = bytes_of(&a[0])?;
                // TextDecoder drops a leading byte order mark.
                let b = b.strip_prefix(&[0xEF, 0xBB, 0xBF][..]).unwrap_or(b);
                Ok(Value::opt(std::str::from_utf8(b).ok().map(Value::text)))
            }
            "Bytes.size" => Ok(Value::Int(bytes_of(&a[0])?.len() as i64)),
            "Bytes.get" => {
                let b = bytes_of(&a[0])?;
                let n = int(1);
                Ok(Value::opt((n >= 0 && (n as usize) < b.len()).then(|| Value::Int(b[n as usize] as i64))))
            }
            "Bytes.slice" => {
                let b = bytes_of(&a[0])?;
                let f = clamp(int(1), b.len());
                let t = f.max(clamp(int(2), b.len()));
                bytes_value(b[f..t].to_vec())
            }
            "Bytes.concat" => {
                let mut x = bytes_of(&a[0])?.to_vec();
                x.extend_from_slice(bytes_of(&a[1])?);
                bytes_value(x)
            }
            "Bytes.fromList" => {
                let l = arg(0);
                let l = l.as_list().unwrap_or_default();
                if l.len() > MAX_BYTES {
                    return Ok(Value::none());
                }
                let mut out = Vec::with_capacity(l.len());
                for x in l {
                    match x {
                        Value::Int(n) if (0..=255).contains(n) => out.push(*n as u8),
                        _ => return Ok(Value::none()),
                    }
                }
                Ok(Value::some(bytes_value(out)?))
            }
            "Bytes.toList" => Ok(Value::list(bytes_of(&a[0])?.iter().map(|b| Value::Int(*b as i64)).collect())),
            "Bytes.base64" => Ok(Value::text(base64::engine::general_purpose::STANDARD.encode(bytes_of(&a[0])?))),
            "Bytes.fromBase64" => {
                let s: String = arg(0).as_str().unwrap_or_default().chars().filter(|c| !js_space(*c)).collect();
                let body = s.trim_end_matches('=');
                let pad = s.len() - body.len();
                let ok = pad <= 2 && body.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'_' | b'-'));
                if !ok || s.len() % 4 == 1 {
                    return Ok(Value::none());
                }
                let std: String = body
                    .chars()
                    .map(|c| {
                        if c == '-' {
                            '+'
                        } else if c == '_' {
                            '/'
                        } else {
                            c
                        }
                    })
                    .collect();
                // Node decodes whole groups and drops a lone trailing character.
                let usable = if std.len() % 4 == 1 { &std[..std.len() - 1] } else { &std[..] };
                match LENIENT.decode(usable) {
                    Ok(buf) if buf.len() <= MAX_BYTES => Ok(Value::some(bytes_value(buf)?)),
                    _ => Ok(Value::none()),
                }
            }
            "Bytes.hex" => Ok(Value::text(hex::encode(bytes_of(&a[0])?))),
            // Big-endian integers, as network protocols write them: 1, 2, 4 or 8 bytes.
            "Bytes.readInt" | "Bytes.readUint" => {
                let b = bytes_of(&a[0])?;
                let (at, size) = (int(1), int(2));
                if !matches!(size, 1 | 2 | 4 | 8) || at < 0 || (at as usize).saturating_add(size as usize) > b.len() {
                    return Ok(Value::none());
                }
                let s = &b[at as usize..at as usize + size as usize];
                let u = s.iter().fold(0u64, |acc, x| (acc << 8) | *x as u64);
                let n = if name == "Bytes.readInt" {
                    // Sign-extend from the top bit of the field.
                    let shift = 64 - 8 * size as u32;
                    Some(((u << shift) as i64) >> shift)
                } else {
                    i64::try_from(u).ok()
                };
                Ok(Value::opt(n.map(Value::Int)))
            }
            "Bytes.ofInt" | "Bytes.ofUint" => {
                let (n, size) = (int(0), int(1));
                if !matches!(size, 1 | 2 | 4 | 8) {
                    return Ok(Value::none());
                }
                let bits = 8 * size as u32;
                let fits = if name == "Bytes.ofInt" {
                    bits == 64 || (-(1i64 << (bits - 1))..(1i64 << (bits - 1))).contains(&n)
                } else {
                    n >= 0 && (bits == 64 || n < (1i64 << bits))
                };
                if !fits {
                    return Ok(Value::none());
                }
                Ok(Value::some(bytes_value(n.to_be_bytes()[8 - size as usize..].to_vec())?))
            }
            "Bytes.join" => {
                let l = arg(0);
                let parts = l.as_list().unwrap_or_default();
                let mut total = 0usize;
                for p in parts {
                    total = total.saturating_add(bytes_of(p)?.len());
                }
                if total > MAX_BYTES {
                    return fail("runtime", format!("Bytes larger than {MAX_BYTES} bytes"));
                }
                let mut out = Vec::with_capacity(total);
                for p in parts {
                    out.extend_from_slice(bytes_of(p)?);
                }
                bytes_value(out)
            }
            "Bytes.find" => {
                let (b, needle) = (bytes_of(&a[0])?, bytes_of(&a[1])?);
                let from = clamp(int(2), b.len());
                let at = if needle.is_empty() { Some(from) } else { b[from..].windows(needle.len()).position(|w| w == needle).map(|i| i + from) };
                Ok(Value::opt(at.map(|i| Value::Int(i as i64))))
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}
