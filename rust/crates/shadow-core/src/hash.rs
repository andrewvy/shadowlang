//! Canonical serialization and content hashing.
//!
//! A content hash is a version prefix plus hex digits of a digest over the
//! canonical JSON of a value. The prefix names the algorithm, so a reader
//! always knows how to check a hash and a store can hold more than one
//! version while it migrates (see [`VERSIONS`]):
//!
//! - `sh2_` + all 64 hex digits of SHA-256. Written by default.
//! - `sh1_` + the first 32 hex digits of SHA-256. Read and checked only;
//!   128 bits leave about 2^64 work to find a collision.
//!
//! Canonical JSON is what `canonical()` writes: object keys sorted by UTF-16 code units, no
//! whitespace, strings and numbers exactly as `JSON.stringify` writes them, except that a whole
//! number of up to 64 bits keeps all its digits. For values without whole numbers past 2^53 this
//! is RFC 8785 (JCS).

use serde_json::Value;
use sha2::{Digest, Sha256};
use std::cmp::Ordering;
use std::fmt::Write as _;

/// What a hash version may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// New hashes may be written with it.
    Write,
    /// Hashes already stored are checked and read, but new ones are not written
    /// unless the process is told to (`SHADOW_HASH_VERSION`), e.g. by tests
    /// replaying fixtures recorded with it.
    Read,
    /// Refused everywhere: for an algorithm that is broken.
    Refused,
}

/// One row of the registry of content-hash versions.
#[derive(Debug, PartialEq, Eq)]
pub struct HashVersion {
    /// The prefix before `_`: `sh1`, `sh2`.
    pub name: &'static str,
    /// The digest, for people: `sha256`.
    pub alg: &'static str,
    /// How many hex digits of the digest a hash keeps.
    pub hex_len: usize,
    pub status: Status,
}

/// Every content-hash version this build knows. A new algorithm is a new row
/// (plus `shadow store rehash` to move stores to it).
pub const VERSIONS: &[HashVersion] = &[
    HashVersion { name: "sh1", alg: "sha256", hex_len: 32, status: Status::Read },
    HashVersion { name: "sh2", alg: "sha256", hex_len: 64, status: Status::Write },
];

/// The version new hashes are written with by default.
pub const DEFAULT_VERSION: &str = "sh2";

/// The version this process writes; `SHADOW_HASH_VERSION` can pick another
/// known, non-refused one (tests replaying sh1 fixtures; old stores).
pub fn write_version() -> &'static HashVersion {
    let i = WRITE.load(std::sync::atomic::Ordering::Relaxed);
    if i != UNSET {
        return &VERSIONS[i as usize];
    }
    let name = std::env::var("SHADOW_HASH_VERSION").ok().filter(|s| !s.is_empty());
    let name = name.as_deref().unwrap_or(DEFAULT_VERSION);
    let i = index_of(name)
        .filter(|&i| VERSIONS[i].status != Status::Refused)
        .unwrap_or_else(|| panic!("SHADOW_HASH_VERSION={name}: not a hash version this build writes (known: {})", writable_names()));
    WRITE.store(i as u8, std::sync::atomic::Ordering::Relaxed);
    &VERSIONS[i]
}

/// Name of the version this process writes: `sh2`.
pub fn current_version() -> &'static str {
    write_version().name
}

/// Pick the version this process writes from now on.
pub fn set_write_version(name: &str) -> Result<(), String> {
    let i = index_of(name)
        .filter(|&i| VERSIONS[i].status != Status::Refused)
        .ok_or_else(|| format!("{name}: not a hash version this build writes (known: {})", writable_names()))?;
    WRITE.store(i as u8, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

const UNSET: u8 = u8::MAX;
static WRITE: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(UNSET);

fn index_of(name: &str) -> Option<usize> {
    VERSIONS.iter().position(|v| v.name == name)
}

fn writable_names() -> String {
    VERSIONS.iter().filter(|v| v.status != Status::Refused).map(|v| v.name).collect::<Vec<_>>().join(", ")
}

/// A version by name.
pub fn version(name: &str) -> Option<&'static HashVersion> {
    index_of(name).map(|i| &VERSIONS[i])
}

/// Split `sh2_<hex>[.N]` into its version and the rest after `_`, for any
/// known version (refused ones included, so callers can say why they refuse).
pub fn split_hash(h: &str) -> Option<(&'static HashVersion, &str)> {
    let (name, rest) = h.split_once('_')?;
    Some((version(name)?, rest))
}

/// The hex digits of a hash, without its version prefix or member suffix.
pub fn hash_hex(h: &str) -> Option<&str> {
    let (_, rest) = split_hash(h)?;
    Some(rest.split_once('.').map_or(rest, |(hex, _)| hex))
}

/// Whether `s` starts like a content hash of a known version (`sh1_`, `sh2_`).
/// For deciding whether user input means a hash; use [`is_hash`] to check one.
pub fn has_hash_prefix(s: &str) -> bool {
    s.split_once('_').is_some_and(|(n, _)| index_of(n).is_some())
}

/// Whether `s` is a well-formed content hash: a known version, exactly its
/// number of lowercase hex digits, and an optional component member `.N`.
pub fn is_hash(s: &str) -> bool {
    let Some((v, rest)) = split_hash(s) else { return false };
    let (hex_part, member) = match rest.split_once('.') {
        Some((h, m)) => (h, Some(m)),
        None => (rest, None),
    };
    hex_part.len() == v.hex_len && is_lower_hex(hex_part) && member.is_none_or(|m| !m.is_empty() && m.bytes().all(|b| b.is_ascii_digit()))
}

/// A known version prefix followed by lowercase hex digits (any non-zero
/// count, no member suffix): how a hash inside an effect atom such as
/// `Http<sh2_..>` is recognised.
pub fn is_hash_like(s: &str) -> bool {
    split_hash(s).is_some_and(|(_, hex)| !hex.is_empty() && is_lower_hex(hex))
}

fn is_lower_hex(s: &str) -> bool {
    s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The version a hash claims, if it may be checked: refuses unknown and
/// refused versions.
pub fn checkable_version(h: &str) -> Result<&'static HashVersion, String> {
    match split_hash(h) {
        Some((v, _)) if v.status == Status::Refused => Err(format!("{}: hash version {} is no longer accepted", short_hash(h), v.name)),
        Some((v, _)) => Ok(v),
        None => Err(format!("{h}: not a content hash this build knows")),
    }
}

/// The version of every hash in `hashes`, if they all share one.
/// `Err` lists the versions found when they are mixed.
pub fn common_version<'a>(hashes: impl IntoIterator<Item = &'a str>) -> Result<Option<&'static str>, Vec<&'static str>> {
    let mut seen: Vec<&'static str> = Vec::new();
    for h in hashes {
        if let Some((v, _)) = split_hash(h)
            && !seen.contains(&v.name)
        {
            seen.push(v.name);
        }
    }
    match seen.len() {
        0 => Ok(None),
        1 => Ok(Some(seen[0])),
        _ => {
            seen.sort();
            Err(seen)
        }
    }
}

/// Deterministic JSON: object keys sorted, no whitespace.
pub fn canonical(value: &Value) -> String {
    let mut out = String::with_capacity(1024);
    write_canonical(value, &mut out);
    out
}

fn write_canonical(value: &Value, out: &mut String) {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => write_number(n, out),
        Value::String(s) => write_string(s, out),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out);
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut entries: Vec<(&String, &Value)> = map.iter().collect();
            entries.sort_unstable_by(|a, b| utf16_cmp(a.0, b.0));
            out.push('{');
            for (i, (k, v)) in entries.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_canonical(v, out);
            }
            out.push('}');
        }
    }
}

/// Order strings the way JavaScript's default sort does: by UTF-16 code units.
pub fn utf16_cmp(a: &str, b: &str) -> Ordering {
    // ASCII sorts the same by bytes as by UTF-16 code units (most keys and names are ASCII).
    if a.is_ascii() && b.is_ascii() {
        return a.as_bytes().cmp(b.as_bytes());
    }
    a.encode_utf16().cmp(b.encode_utf16())
}

/// Write a number as JSON: a whole number of up to 64 bits in full, any other as `JSON.stringify`
/// does. A double and a whole number get the same text only when the text is the shortest one for
/// that double, so what JavaScript wrote for a double hashes as it did.
pub fn write_number(n: &serde_json::Number, out: &mut String) {
    let _ = match (n.as_i64(), n.as_u64()) {
        (Some(i), _) => write!(out, "{i}"),
        (_, Some(u)) => write!(out, "{u}"),
        _ => return write_f64(n.as_f64().unwrap_or(f64::NAN), out),
    };
}

/// Format a finite double as `Number.prototype.toString` does (`-0` prints as `0`).
pub fn write_f64(f: f64, out: &mut String) {
    if f == 0.0 {
        out.push('0');
    } else if f.is_finite() {
        let mut buf = ryu_js::Buffer::new();
        out.push_str(buf.format_finite(f));
    } else {
        // JSON.stringify writes null for NaN and the infinities; hashOf refuses them earlier.
        out.push_str("null");
    }
}

/// Write a string literal as `JSON.stringify` does.
pub fn write_string(s: &str, out: &mut String) {
    out.push('"');
    // Most strings need no escapes: copy them whole.
    if !s.bytes().any(|b| b == b'"' || b == b'\\' || b < 0x20) {
        out.push_str(s);
        out.push('"');
        return;
    }
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn sha256_hex(text: &str) -> String {
    hex::encode(Sha256::digest(text.as_bytes()))
}

/// Whether a value can be hashed: JavaScript's `canonical()` refuses non-finite numbers.
fn check_finite(value: &Value) -> Result<(), HashError> {
    match value {
        Value::Number(n) if n.as_f64().is_some_and(|f| !f.is_finite()) => Err(HashError::NonFinite),
        Value::Array(items) => items.iter().try_for_each(check_finite),
        Value::Object(map) => map.values().try_for_each(check_finite),
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HashError {
    NonFinite,
}

impl std::fmt::Display for HashError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            HashError::NonFinite => f.write_str("non-finite number cannot be hashed"),
        }
    }
}

impl std::error::Error for HashError {}

/// Whether `value` hashes to `h` in the version `h` names. Use this, not
/// `hash_of(value) == h`, to check a hash that is already stored or pinned:
/// it may have been written in an older version.
pub fn hashes_to(h: &str, value: &Value) -> bool {
    match checkable_version(h) {
        Ok(v) => try_hash_with(v, value).is_ok_and(|x| x == h),
        Err(_) => false,
    }
}

/// The version for an object derived from other hashes (a namespace, a
/// bundle): theirs when they share one, so an sh1 namespace stays
/// self-consistent until it is rehashed; otherwise the write version.
pub fn version_for<'a>(hashes: impl IntoIterator<Item = &'a str>) -> &'static HashVersion {
    match common_version(hashes) {
        Ok(Some(name)) => version(name).filter(|v| v.status != Status::Refused).unwrap_or_else(write_version),
        _ => write_version(),
    }
}

/// A versioned content hash in the version this process writes (`sh2_` + 64 hex digits).
pub fn hash_of(value: &Value) -> String {
    try_hash_of(value).expect("non-finite number cannot be hashed")
}

pub fn try_hash_of(value: &Value) -> Result<String, HashError> {
    try_hash_with(write_version(), value)
}

/// A content hash in a given version, e.g. to check a stored object by the
/// version its key names.
pub fn try_hash_with(v: &HashVersion, value: &Value) -> Result<String, HashError> {
    check_finite(value)?;
    Ok(digest_with(v, canonical(value).as_bytes()))
}

/// A versioned digest of raw bytes (pack files, blobs): same registry, same
/// prefix, so these move to a new algorithm with everything else.
pub fn digest_bytes(bytes: &[u8]) -> String {
    digest_with(write_version(), bytes)
}

/// [`digest_bytes`] in a given version, to check a name some other version wrote.
pub fn digest_with(v: &HashVersion, bytes: &[u8]) -> String {
    let digest = match v.alg {
        "sha256" => hex::encode(Sha256::digest(bytes)),
        other => unreachable!("hash algorithm {other} is in the registry but has no implementation"),
    };
    format!("{}_{}", v.name, &digest[..v.hex_len])
}

/// `sh2_0123456789ab...` -> `#0123456789` (component members keep their `.N`).
pub fn short_hash(h: &str) -> String {
    let Some((_, rest)) = split_hash(h) else { return h.to_string() };
    let (hex_part, member) = match rest.find('.') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    let member_ok = member.is_empty() || (member.len() > 1 && member[1..].bytes().all(|b| b.is_ascii_digit()));
    if hex_part.len() >= 10 && hex_part.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) && member_ok {
        format!("#{}{}", &hex_part[..10], member)
    } else {
        h.to_string()
    }
}

/// The etag stores give a body: its MD5 in hex.
pub fn etag_of(body: &str) -> String {
    use md5::Md5;
    hex::encode(Md5::digest(body.as_bytes()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn sorts_keys_by_utf16() {
        // U+FFFF sorts after U+1F600 in UTF-16 (the emoji is a surrogate pair starting 0xD83D).
        let v = json!({"\u{ffff}": 1, "😀": 2, "a": 3});
        assert_eq!(canonical(&v), "{\"a\":3,\"😀\":2,\"\u{ffff}\":1}");
    }

    #[test]
    fn numbers_print_like_javascript() {
        let v: Value = serde_json::from_str("[1e21, 1e-7, 0.1, -0.0, 100, 1.5]").unwrap();
        assert_eq!(canonical(&v), "[1e+21,1e-7,0.1,0,100,1.5]");
    }

    #[test]
    fn whole_numbers_keep_every_digit() {
        let ints = "[9007199254740993,1152921504606846976,9223372036854775807,-9223372036854775808,18446744073709551615]";
        assert_eq!(canonical(&serde_json::from_str(ints).unwrap()), ints);
        // A double has the text that JavaScript gives it, as in the stores that JavaScript and earlier builds wrote.
        let doubles = serde_json::from_str("[9007199254740992.0, 1152921504606846976.0, 4.349885019473731e16]").unwrap();
        assert_eq!(canonical(&doubles), "[9007199254740992,1152921504606847000,43498850194737310]");
    }

    #[test]
    fn short_hashes() {
        assert_eq!(short_hash("sh2_0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef"), "#0123456789");
        assert_eq!(short_hash("sh1_0123456789abcdef0123456789abcdef"), "#0123456789");
        assert_eq!(short_hash("sh1_0123456789abcdef0123456789abcdef.2"), "#0123456789.2");
        assert_eq!(short_hash("main"), "main");
    }

    #[test]
    fn versions() {
        let v = json!({"a": 1});
        let full = sha256_hex(&canonical(&v));
        assert_eq!(try_hash_with(version("sh2").unwrap(), &v).unwrap(), format!("sh2_{full}"));
        assert_eq!(try_hash_with(version("sh1").unwrap(), &v).unwrap(), format!("sh1_{}", &full[..32]));
        assert!(is_hash(&format!("sh2_{full}")));
        assert!(is_hash(&format!("sh2_{full}.3")));
        assert!(!is_hash(&format!("sh2_{}", &full[..32])));
        assert!(is_hash(&format!("sh1_{}", &full[..32])));
        assert!(!is_hash(&format!("sh9_{full}")));
        assert!(!is_hash(&format!("sh2_{full}.")));
        assert_eq!(hash_hex(&format!("sh2_{full}.3")), Some(full.as_str()));
        assert_eq!(common_version(["sh1_ab", "sh1_cd"]), Ok(Some("sh1")));
        assert_eq!(common_version(["sh2_ab", "sh1_cd", "main"]), Err(vec!["sh1", "sh2"]));
        assert_eq!(common_version(["main"]), Ok(None));
        assert!(checkable_version("sh1_ab").is_ok());
        assert!(checkable_version("xx_ab").is_err());
        assert!(set_write_version("sh9").is_err());
    }
}
