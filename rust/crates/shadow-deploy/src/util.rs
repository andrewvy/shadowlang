//! Small helpers shared by the deploy modules: Node-compatible base64 and ISO times.

use base64::Engine;
use sha2::{Digest, Sha256};

/// "1 approval", "2 approvals".
pub fn count(n: i64, one: &str) -> String {
    if n == 1 { format!("1 {one}") } else { format!("{n} {one}s") }
}

/// "1 person", "2 people".
pub fn people(n: i64) -> String {
    if n == 1 { "1 person".into() } else { format!("{n} people") }
}

/// A person by their handle, anyone else by the whole principal: "morgan", "agent:claude".
pub fn handle(principal: &str) -> &str {
    principal.strip_prefix("human:").unwrap_or(principal)
}

pub fn sha256(b: &[u8]) -> [u8; 32] {
    Sha256::digest(b).into()
}

/// Decode base64 the way Node's `Buffer.from(s, "base64")` does: both alphabets,
/// whitespace and junk skipped, stop at the first `=`, a trailing partial group dropped.
pub fn b64_decode_lenient(s: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            b'=' => break,
            _ => continue,
        };
        acc = (acc << 6) | v as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    out
}

pub fn b64(b: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(b)
}

pub fn b64url(b: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// Milliseconds since the epoch for an ISO 8601 time, as `Date.parse` reads the
/// forms Shadowlang writes: `2026-12-19`, `2026-12-19T12:00:00.000Z`, with an
/// optional offset. None for anything else (JavaScript's Invalid Date).
pub fn parse_iso(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    let num = |a: usize, n: usize| -> Option<i64> {
        let t = s.get(a..a + n)?;
        if t.bytes().all(|c| c.is_ascii_digit()) { t.parse().ok() } else { None }
    };
    if b.len() < 10 || b[4] != b'-' || b[7] != b'-' {
        return None;
    }
    let (y, mo, d) = (num(0, 4)?, num(5, 2)?, num(8, 2)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    if b.len() == 10 {
        return Some(days * 86_400_000);
    }
    if b[10] != b'T' || b.len() < 16 || b[13] != b':' {
        return None;
    }
    let (h, mi) = (num(11, 2)?, num(14, 2)?);
    let mut i = 16;
    let mut sec = 0;
    let mut ms = 0i64;
    if b.get(i) == Some(&b':') {
        sec = num(i + 1, 2)?;
        i += 3;
        if b.get(i) == Some(&b'.') {
            let start = i + 1;
            let mut j = start;
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            if j == start {
                return None;
            }
            let frac = &s[start..j.min(start + 3)];
            ms = frac.parse::<i64>().ok()? * 10i64.pow(3 - frac.len() as u32);
            i = j;
        }
    }
    if h > 24 || mi > 59 || sec > 59 {
        return None;
    }
    let mut t = days * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1000 + ms;
    match b.get(i) {
        None => {} // JavaScript reads this as local time; servers run in UTC
        Some(b'Z') if i + 1 == b.len() => {}
        Some(&c @ (b'+' | b'-')) if b.len() == i + 6 && b[i + 3] == b':' => {
            let off = num(i + 1, 2)? * 60 + num(i + 4, 2)?;
            t -= if c == b'+' { off } else { -off } * 60_000;
        }
        _ => return None,
    }
    Some(t)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// The day of a time, in UTC: "21 January 2027".
pub fn day(ms: i64) -> String {
    const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    let t = iso(ms);
    let part = |a: usize, b: usize| t[a..b].parse::<usize>().unwrap_or(1);
    format!("{} {} {}", part(8, 10), MONTHS[(part(5, 7) - 1).min(11)], &t[..4])
}

/// `new Date(ms).toISOString()`.
pub fn iso(ms: i64) -> String {
    let (secs, milli) = (ms.div_euclid(1000), ms.rem_euclid(1000));
    let days = secs.div_euclid(86400);
    let rem = secs.rem_euclid(86400);
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { y + 1 } else { y };
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{milli:03}Z", rem / 3600, rem % 3600 / 60, rem % 60)
}

pub fn iso_now() -> String {
    iso(now_ms())
}

/// The field that a type which denies unknown ones could not read (`serde(deny_unknown_fields)`).
pub(crate) fn unknown_field(e: &serde_json::Error) -> Option<String> {
    Some(e.to_string().strip_prefix("unknown field `")?.split_once('`')?.0.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_iso("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso("2026-12-19T12:13:14.5Z"), Some(1_797_682_394_500));
        assert_eq!(iso(1_797_682_394_500), "2026-12-19T12:13:14.500Z");
        assert_eq!(parse_iso("2026-12-19"), Some(1_797_638_400_000));
        assert_eq!(parse_iso("2026-12-19T13:13:14.500+01:00"), Some(1_797_682_394_500));
        assert_eq!(parse_iso("nope"), None);
        assert_eq!(b64_decode_lenient("aGk=\n"), b"hi");
        assert_eq!(b64_decode_lenient("-_8"), vec![0xfb, 0xff]);
    }
}
