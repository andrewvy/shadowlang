//! AWS Signature Version 4.
//! S3, R2, Tigris and GCS's XML API (with HMAC keys) all accept it.

use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::Mutex;
use url::Url;

type HmacSha256 = Hmac<Sha256>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Credentials {
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

pub fn sha256_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

pub const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn hmac(key: &[u8], data: &str) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC takes any key length");
    m.update(data.as_bytes());
    m.finalize().into_bytes().to_vec()
}

/// The derived signing key changes once a day; derive it once, not per request.
fn signing_key(secret: &str, day: &str, region: &str, service: &str) -> Vec<u8> {
    static LAST: Mutex<Option<(String, String, Vec<u8>)>> = Mutex::new(None);
    let id = format!("{day}/{region}/{service}");
    let mut last = LAST.lock().unwrap();
    if let Some((i, s, k)) = last.as_ref()
        && *i == id
        && s == secret
    {
        return k.clone();
    }
    let k = hmac(&hmac(&hmac(&hmac(format!("AWS4{secret}").as_bytes(), day), region), service), "aws4_request");
    *last = Some((id, secret.to_string(), k.clone()));
    k
}

/// RFC 3986 encoding as SigV4 wants it: every byte but unreserved characters, '/' kept when asked.
pub fn uri_encode(s: &str, keep_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') || (keep_slash && b == b'/') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `YYYYMMDDTHHMMSSZ` for seconds since the Unix epoch.
pub fn amz_date(unix_secs: u64) -> String {
    let days = (unix_secs / 86_400) as i64;
    let rem = unix_secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z", rem / 3600, (rem / 60) % 60, rem % 60)
}

pub struct SignInput<'a> {
    pub method: &'a str,
    pub url: &'a Url,
    /// Extra headers to send and sign (names in any case).
    pub headers: &'a [(String, String)],
    pub payload_hash: &'a str,
    pub region: &'a str,
    pub service: &'a str,
    pub credentials: &'a Credentials,
    pub unix_secs: u64,
}

/// `host` as JavaScript's `URL.host` gives it: the port only when not the scheme's default.
pub fn url_host(u: &Url) -> String {
    let host = u.host_str().unwrap_or("");
    match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_string(),
    }
}

/// Sign one request. Returns the headers to send (lowercase names): the given
/// ones plus x-amz-date, x-amz-content-sha256, the session token if any, and
/// authorization. Every header given is signed; `host` is signed but not returned.
pub fn sign(i: &SignInput) -> BTreeMap<String, String> {
    let amz = amz_date(i.unix_secs);
    let day = &amz[..8];
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for (k, v) in i.headers {
        headers.insert(k.to_ascii_lowercase(), v.clone());
    }
    headers.insert("host".into(), url_host(i.url));
    headers.insert("x-amz-date".into(), amz.clone());
    headers.insert("x-amz-content-sha256".into(), i.payload_hash.to_string());
    if let Some(t) = &i.credentials.session_token {
        headers.insert("x-amz-security-token".into(), t.clone());
    }
    // BTreeMap orders the lowercase ASCII names as JavaScript's sort does.
    let canonical_headers: String = headers.iter().map(|(n, v)| format!("{n}:{}\n", v.split_whitespace().collect::<Vec<_>>().join(" "))).collect();
    let signed: Vec<&str> = headers.keys().map(String::as_str).collect();
    let signed = signed.join(";");
    let mut query: Vec<(String, String)> = i.url.query_pairs().map(|(k, v)| (uri_encode(&k, false), uri_encode(&v, false))).collect();
    query.sort();
    let query: Vec<String> = query.into_iter().map(|(k, v)| format!("{k}={v}")).collect();
    let path = if i.url.path().is_empty() { "/" } else { i.url.path() };
    // The path is already encoded once (S3 does not double-encode).
    let canonical = [i.method, path, &query.join("&"), &canonical_headers, &signed, i.payload_hash].join("\n");
    let scope = format!("{day}/{}/{}/aws4_request", i.region, i.service);
    let to_sign = ["AWS4-HMAC-SHA256", &amz, &scope, &sha256_hex(canonical.as_bytes())].join("\n");
    let key = signing_key(&i.credentials.secret_access_key, day, i.region, i.service);
    let signature = hex::encode(hmac(&key, &to_sign));
    headers.insert(
        "authorization".into(),
        format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={signed}, Signature={signature}", i.credentials.access_key_id),
    );
    headers.remove("host");
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(amz_date(0), "19700101T000000Z");
        assert_eq!(amz_date(1_797_667_750), "20261219T080910Z");
        assert_eq!(amz_date(951_782_400), "20000229T000000Z");
    }
}
