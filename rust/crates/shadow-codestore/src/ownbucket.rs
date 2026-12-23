//! Bring your own bucket: an organization keeps a
//! Shadow Hub project in a bucket of its own. The Hub holds the bucket's key,
//! sealed with AES-256-GCM under its master key, bound to the project and the
//! bucket (additional data "shadowlang-own-bucket\n<projectId>\n<canonical address>"),
//! and refuses addresses that would reach its own network.

use crate::control::{R, err, open_with, seal_with};
use aes_gcm::{Aes256Gcm, KeyInit};
use regex::Regex;
use serde::{Deserialize, Serialize};
use shadow_core::log::Log;
use shadow_deploy::util::{b64, b64_decode_lenient};
use shadow_store::bucket::{BucketStore, open_bucket};
use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::sync::LazyLock;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OwnBucket {
    /// The address as the org gave it, credentials never included.
    pub address: String,
    /// The last four characters of the access key id, so people can tell which key is set.
    pub key_hint: String,
    /// base64(iv | tag | ciphertext) of {accessKeyId, secretAccessKey}; None (null) once the org removed the key.
    pub sealed: Option<String>,
    pub set: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BucketKey {
    pub access_key_id: String,
    pub secret_access_key: String,
}

/// The Hub's master key: SHADOW_HUB_MASTER_KEY (32 bytes, base64), else <dir>/master.key made on first use.
pub fn load_master_key(dir: &Path, env: &HashMap<String, String>, log: Option<&Log>) -> R<Vec<u8>> {
    if let Some(from_env) = env.get("SHADOW_HUB_MASTER_KEY").filter(|v| !v.is_empty()) {
        let k = b64_decode_lenient(from_env);
        if k.len() != 32 {
            return Err(err("config", "SHADOW_HUB_MASTER_KEY must be 32 bytes, base64 (openssl rand -base64 32)"));
        }
        return Ok(k);
    }
    let f = dir.join("master.key");
    let io = |e: std::io::Error| err("store", format!("{}: {e}", f.display()));
    if !f.exists() {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut file = o.open(&f).map_err(io)?;
        std::io::Write::write_all(&mut file, format!("{}\n", b64(&rand::random::<[u8; 32]>())).as_bytes()).map_err(io)?;
        if let Some(l) = log {
            l.warn(format!("made {}: on a hosted Hub, keep the master key in SHADOW_HUB_MASTER_KEY instead, away from the data it protects", f.display()));
        }
    }
    let k = b64_decode_lenient(std::fs::read_to_string(&f).map_err(io)?.trim());
    if k.len() != 32 {
        return Err(err("config", format!("{} is not a 32-byte key", f.display())));
    }
    Ok(k)
}

fn cipher(master: &[u8]) -> R<Aes256Gcm> {
    Aes256Gcm::new_from_slice(master).map_err(|_| err("config", "the Hub's master key must be 32 bytes"))
}

fn aad(project_id: &str, address: &str) -> R<Vec<u8>> {
    Ok(format!("shadowlang-own-bucket\n{project_id}\n{}", try_canonical_bucket(address)?).into_bytes())
}

pub fn seal_key(master: &[u8], project_id: &str, address: &str, key: &BucketKey) -> R<String> {
    let c = cipher(master)?;
    let plain = serde_json::to_string(key).map_err(|e| err("internal", e.to_string()))?;
    Ok(seal_with(&c, &aad(project_id, address)?, plain.as_bytes()))
}

pub fn open_key(master: &[u8], project_id: &str, address: &str, sealed: &str) -> R<BucketKey> {
    if b64_decode_lenient(sealed).len() < 29 {
        return Err(err("internal", "sealed bucket key is damaged"));
    }
    let c = cipher(master)?;
    let a = aad(project_id, address)?;
    let bad =
        || err("internal", "this project's bucket key does not open with the Hub's master key (wrong master key, or the key was moved from another project)");
    let plain = open_with(&c, &a, sealed).ok_or_else(bad)?;
    serde_json::from_slice::<BucketKey>(&plain).map_err(|_| bad())
}

/// Open the bucket with exactly this key, nothing from the Hub's own environment.
pub fn open_own_bucket(address: &str, key: &BucketKey) -> R<BucketStore> {
    let env =
        HashMap::from([("AWS_ACCESS_KEY_ID".to_string(), key.access_key_id.clone()), ("AWS_SECRET_ACCESS_KEY".to_string(), key.secret_access_key.clone())]);
    open_bucket(address, &env).map_err(crate::control::store_err)
}

struct Parsed {
    scheme: String,
    host: String,
    bucket_path: String,
    endpoint: Option<String>,
}

static ADDRESS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)^(s3|r2|gs|tigris)://([^/?#]+)(/[^?#]*)?(\?[^#]*)?$").unwrap());
static R2_HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9]{1,64}$").unwrap());
static HOST: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9][a-z0-9._-]{0,62}$").unwrap());
static REGION: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^[a-z0-9-]{1,32}$").unwrap());

/// JavaScript's String.prototype.trim (Rust's trim leaves U+FEFF).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn parse(address: &str) -> R<Parsed> {
    let usage = |m: String| err("usage", m);
    let a = js_trim(address);
    let Some(m) = ADDRESS.captures(a) else {
        return Err(usage("a bucket address looks like s3://bucket/prefix, r2://account/bucket/prefix, gs://bucket/prefix or tigris://bucket/prefix".into()));
    };
    let query = m.get(4).map(|q| &q.as_str()[1..]).unwrap_or("");
    let q: Vec<(String, String)> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    for (k, _) in &q {
        if k != "endpoint" && k != "region" {
            return Err(usage(format!("bucket addresses take ?endpoint= and ?region= only, not ?{k}=")));
        }
    }
    let segs: Vec<&str> = m.get(3).map(|p| p.as_str()).unwrap_or("").split('/').filter(|s| !s.is_empty()).collect();
    for s in &segs {
        if *s == "." || *s == ".." || s.chars().any(|c| c == '\\' || (c as u32) <= 0x1f) {
            return Err(usage("bucket prefixes can't contain . or .. segments, backslashes or control characters".into()));
        }
    }
    let scheme = m[1].to_lowercase();
    let host = m[2].to_lowercase();
    // The bucket (or R2 account) and the region end up in the host name the Hub connects to, so they
    // must be plain names: "?region=x@10.0.0.1/" would otherwise point the Hub anywhere, past the endpoint check.
    let ok = if scheme == "r2" { R2_HOST.is_match(&host) } else { HOST.is_match(&host) };
    if !ok || host.contains("..") {
        return Err(usage(format!("{} is not a bucket name (lower case letters, digits, dots and dashes)", &m[2])));
    }
    let get = |k: &str| q.iter().find(|(x, _)| x == k).map(|(_, v)| v.clone());
    if let Some(region) = get("region")
        && !REGION.is_match(&region)
    {
        return Err(usage("?region= is a region name, such as us-east-1 or auto".into()));
    }
    let endpoint = get("endpoint");
    if scheme != "s3" && endpoint.is_some() {
        return Err(usage("only s3:// addresses take ?endpoint=".into()));
    }
    Ok(Parsed { scheme, host, bucket_path: segs.join("/"), endpoint })
}

/// One spelling per place, for comparing addresses: scheme, endpoint, bucket and prefix, ending in "/".
pub fn try_canonical_bucket(address: &str) -> R<String> {
    let p = parse(address)?;
    let ep = match &p.endpoint {
        Some(e) => url::Url::parse(e).map_err(|_| err("usage", "?endpoint= must be a URL"))?.origin().ascii_serialization().to_lowercase(),
        None => String::new(),
    };
    let path = if p.bucket_path.is_empty() { String::new() } else { format!("{}/", p.bucket_path) };
    Ok(format!("{}|{ep}|{}/{path}", p.scheme, p.host))
}

/// As try_canonical_bucket, for addresses already checked; an address that doesn't parse stands for itself.
pub fn canonical_bucket(address: &str) -> String {
    try_canonical_bucket(address).unwrap_or_else(|_| address.to_string())
}

/// Whether two addresses name the same objects or one sits inside the other (false if either doesn't parse).
pub fn buckets_overlap(a: &str, b: &str) -> bool {
    match (try_canonical_bucket(a), try_canonical_bucket(b)) {
        (Ok(x), Ok(y)) => x.starts_with(&y) || y.starts_with(&x),
        _ => false,
    }
}

const BLOCKED_V4: &[(Ipv4Addr, u32)] = &[
    (Ipv4Addr::new(0, 0, 0, 0), 8),
    (Ipv4Addr::new(10, 0, 0, 0), 8),
    (Ipv4Addr::new(100, 64, 0, 0), 10),
    (Ipv4Addr::new(127, 0, 0, 0), 8),
    (Ipv4Addr::new(169, 254, 0, 0), 16),
    (Ipv4Addr::new(172, 16, 0, 0), 12),
    (Ipv4Addr::new(192, 0, 0, 0), 24),
    (Ipv4Addr::new(192, 168, 0, 0), 16),
    (Ipv4Addr::new(198, 18, 0, 0), 15),
    (Ipv4Addr::new(224, 0, 0, 0), 3),
];

const BLOCKED_V6: &[(Ipv6Addr, u32)] = &[
    (Ipv6Addr::UNSPECIFIED, 128),
    (Ipv6Addr::LOCALHOST, 128),
    (Ipv6Addr::new(0xfc00, 0, 0, 0, 0, 0, 0, 0), 7),
    (Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 0), 10),
    (Ipv6Addr::new(0xff00, 0, 0, 0, 0, 0, 0, 0), 8),
    (Ipv6Addr::new(0x64, 0xff9b, 0, 0, 0, 0, 0, 0), 96),
];

fn in_v4(ip: Ipv4Addr) -> bool {
    let x = u32::from(ip);
    BLOCKED_V4.iter().any(|(net, bits)| {
        let mask = if *bits == 0 { 0 } else { u32::MAX << (32 - bits) };
        x & mask == u32::from(*net) & mask
    })
}

fn in_v6(ip: Ipv6Addr) -> bool {
    let x = u128::from(ip);
    BLOCKED_V6.iter().any(|(net, bits)| {
        let mask = if *bits == 0 { 0 } else { u128::MAX << (128 - bits) };
        x & mask == u128::from(*net) & mask
    })
}

/// Node's BlockList checks an IPv4-mapped IPv6 address (::ffff:a.b.c.d) against the IPv4 rules too.
fn is_blocked_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => in_v4(v4),
        IpAddr::V6(v6) => v6.to_ipv4_mapped().is_some_and(in_v4) || in_v6(v6),
    }
}

/// Refuse addresses that would have the Hub talk to its own network. Only s3:// takes an
/// endpoint of the org's choosing; the other schemes go to their provider's public host.
pub async fn check_bucket_address(address: &str, allow_private: bool, allow_http: bool) -> R<()> {
    let p = parse(address)?;
    let Some(endpoint) = p.endpoint else { return Ok(()) };
    let u = url::Url::parse(&endpoint).map_err(|_| err("usage", "?endpoint= must be a URL"))?;
    if !u.username().is_empty() || u.password().is_some() {
        return Err(err("usage", "put bucket credentials in the key fields, not in the endpoint"));
    }
    if u.scheme() != "https" && !(allow_http && u.scheme() == "http") {
        return Err(err("usage", "a bucket endpoint must use https"));
    }
    if allow_private {
        return Ok(());
    }
    let public = || err("usage", "a bucket endpoint must be a public address");
    let host = u.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
    if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".internal") || host.ends_with(".local") {
        return Err(public());
    }
    let addrs: Vec<IpAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![ip],
        Err(_) => match tokio::net::lookup_host((host.as_str(), 0)).await {
            Ok(it) => it.map(|a| a.ip()).collect(),
            Err(_) => return Err(err("usage", format!("can't find {host}"))),
        },
    };
    if addrs.is_empty() || addrs.into_iter().any(is_blocked_ip) {
        return Err(public());
    }
    Ok(())
}
