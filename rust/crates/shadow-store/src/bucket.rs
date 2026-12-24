//! A store in an object storage bucket: Amazon S3, Cloudflare R2, Google Cloud
//! Storage, Tigris (Fly.io), or anything that speaks the S3 API with
//! conditional writes.
//!
//!   put_if_absent  PUT with If-None-Match: *        (GCS: x-goog-if-generation-match: 0)
//!   put_if_match   PUT with If-Match: "<etag>"      (GCS: x-goog-if-generation-match: <generation>)
//!   get            GET; the ETag (GCS: the generation) is what the next CAS compares
//!   list           ListObjectsV2, every page
//!   delete         HEAD then DELETE (only garbage collection deletes)
//!
//! Credentials come only from the environment, never from the address.

use crate::http::begins;
use crate::sigv4::{self, Credentials, EMPTY_SHA};
use crate::{ObjectStore, PUT_MANY_IN_FLIGHT, Result, StoreError, StoreInfo};
use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use shadow_core::StoredObject;
use shadow_core::key::is_plain;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::Url;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    S3,
    Gcs,
}

#[derive(Debug, Clone)]
pub struct BucketOptions {
    /// Endpoint origin, such as https://s3.us-east-1.amazonaws.com or http://127.0.0.1:9000.
    pub endpoint: String,
    pub bucket: String,
    /// Key prefix inside the bucket: empty or ending in "/".
    pub prefix: String,
    pub region: String,
    pub flavor: Flavor,
    /// https://<bucket>.<host>/key instead of https://<host>/<bucket>/key.
    pub virtual_host: bool,
    pub credentials: Credentials,
    /// Attempts for a request that failed with a network error, 429 or 5xx.
    pub retries: u32,
    /// Which addresses the endpoint may be at, where somebody else chose it. None: any.
    pub reach: Option<fn(IpAddr) -> bool>,
}

/// Looks an endpoint's name up and gives the addresses it may be at. The connection goes to one of
/// those, so a name that is looked up anew leads nowhere else.
struct Within(fn(IpAddr) -> bool);

impl reqwest::dns::Resolve for Within {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let (host, may) = (name.as_str().to_string(), self.0);
        Box::pin(async move {
            let found: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0)).await?.filter(|a| may(a.ip())).collect();
            if found.is_empty() {
                return Err(out_of_reach(&host).into());
            }
            Ok(Box::new(found.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// Why a request got no answer, with the cause that the HTTP client's own text leaves out.
fn why(e: reqwest::Error) -> String {
    let mut cause: &dyn std::error::Error = &e;
    while let Some(c) = cause.source() {
        cause = c;
    }
    let (said, cause) = (e.to_string(), cause.to_string());
    if said.contains(&cause) { said } else { format!("{said}: {cause}") }
}

fn out_of_reach(host: &str) -> String {
    format!("{host} is not at an address that this store may reach")
}

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
/// The most a bucket may answer with; anything bigger is hostile or broken.
pub const MAX_RESPONSE_BYTES: usize = 64 * 1024 * 1024;
/// What a key takes in a list beside its letters, in bytes.
const KEY: usize = 40;

pub struct BucketStore {
    pub opts: BucketOptions,
    client: reqwest::Client,
}

struct Resp {
    status: u16,
    headers: reqwest::header::HeaderMap,
    body: Vec<u8>,
}

impl Resp {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
    fn header(&self, name: &str) -> Option<String> {
        self.headers.get(name).and_then(|v| v.to_str().ok()).map(str::to_string)
    }
}

fn xml_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';') else {
            out.push_str(tail);
            return out;
        };
        let ent = &tail[1..end];
        let decoded = match ent {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "amp" => Some('&'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32),
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The text of every `<tag>...</tag>` in a document, in order.
fn xml_all(xml: &str, tag: &str) -> Vec<String> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut out = Vec::new();
    let mut rest = xml;
    while let Some(i) = rest.find(&open) {
        let after = &rest[i + open.len()..];
        let Some(j) = after.find(&close) else { break };
        out.push(xml_text(&after[..j]));
        rest = &after[j + close.len()..];
    }
    out
}

fn jitter() -> f64 {
    let n = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
    0.5 + f64::from(n % 1000) / 1000.0
}

impl BucketStore {
    pub fn new(mut opts: BucketOptions) -> Result<Self> {
        if !opts.prefix.is_empty() {
            opts.prefix = format!("{}/", opts.prefix.trim_start_matches('/').trim_end_matches('/'));
        }
        let u = Url::parse(&opts.endpoint).map_err(|e| StoreError::Config(format!("bad endpoint {}: {e}", opts.endpoint)))?;
        let host = u.host_str().unwrap_or("");
        let loopback = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
        if u.scheme() != "https" && !loopback && std::env::var("SHADOW_ALLOW_HTTP").as_deref() != Ok("1") {
            return Err(StoreError::Config(format!(
                "refusing to send signed store traffic over plain HTTP to {}; use https (or set SHADOW_ALLOW_HTTP=1 on a trusted network)",
                sigv4::url_host(&u)
            )));
        }
        // The host is part of every signature, so another one that a redirect names could only refuse.
        let mut b = reqwest::Client::builder().timeout(REQUEST_TIMEOUT).pool_max_idle_per_host(64).redirect(reqwest::redirect::Policy::none());
        if loopback {
            b = b.no_proxy();
        }
        if let Some(may) = opts.reach {
            // A name is looked up at each connection, an address isn't.
            if host.trim_matches(['[', ']']).parse().is_ok_and(|ip| !may(ip)) {
                return Err(StoreError::Config(out_of_reach(host)));
            }
            b = b.dns_resolver(Arc::new(Within(may)));
        }
        let client = b.build().map_err(|e| StoreError::Config(e.to_string()))?;
        Ok(BucketStore { opts, client })
    }

    /// Where this store lives, without credentials.
    pub fn url(&self) -> String {
        let o = &self.opts;
        match o.flavor {
            Flavor::Gcs => format!("gs://{}/{}", o.bucket, o.prefix),
            Flavor::S3 => format!("s3://{}/{} ({})", o.bucket, o.prefix, o.endpoint),
        }
    }

    fn object_url(&self, key: Option<&str>) -> Url {
        let o = &self.opts;
        let mut u = Url::parse(&o.endpoint).expect("checked in new()");
        let path = key.map(|k| sigv4::uri_encode(&format!("{}{k}", o.prefix), true)).unwrap_or_default();
        if o.virtual_host {
            let host = format!("{}.{}", o.bucket, u.host_str().unwrap_or(""));
            let _ = u.set_host(Some(&host));
            u.set_path(&format!("/{path}"));
        } else {
            u.set_path(&format!("/{}/{path}", sigv4::uri_encode(&o.bucket, false)));
        }
        u
    }

    async fn send(&self, method: &str, url: &Url, body: Option<&[u8]>, extra: &[(String, String)]) -> std::result::Result<Resp, String> {
        let payload_hash = body.map(sigv4::sha256_hex).unwrap_or_else(|| EMPTY_SHA.to_string());
        let mut hs: Vec<(String, String)> = extra.to_vec();
        if body.is_some() {
            hs.push(("content-type".into(), "application/octet-stream".into()));
        }
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let signed = sigv4::sign(&sigv4::SignInput {
            method,
            url,
            headers: &hs,
            payload_hash: &payload_hash,
            region: &self.opts.region,
            service: "s3",
            credentials: &self.opts.credentials,
            unix_secs: now,
        });
        let m = reqwest::Method::from_bytes(method.as_bytes()).map_err(|e| e.to_string())?;
        let mut req = self.client.request(m, url.as_str());
        for (k, v) in &signed {
            req = req.header(k, v);
        }
        if let Some(b) = body {
            req = req.body(b.to_vec());
        }
        let mut res = req.send().await.map_err(why)?;
        if res.content_length().is_some_and(|n| n as usize > MAX_RESPONSE_BYTES) {
            return Err(format!("the bucket answered with more than {MAX_RESPONSE_BYTES} bytes"));
        }
        let status = res.status().as_u16();
        let headers = res.headers().clone();
        let mut buf = Vec::new();
        while let Some(chunk) = res.chunk().await.map_err(why)? {
            buf.extend_from_slice(&chunk);
            if buf.len() > MAX_RESPONSE_BYTES {
                return Err(format!("the bucket answered with more than {MAX_RESPONSE_BYTES} bytes"));
            }
        }
        Ok(Resp { status, headers, body: buf })
    }

    /// Send, retrying network errors, 429 and 5xx with backoff. Returns the response and whether it was retried.
    async fn request(&self, method: &str, url: &Url, body: Option<&[u8]>, extra: &[(String, String)]) -> Result<(Resp, bool)> {
        let tries = self.opts.retries.max(1);
        let mut last = String::new();
        for i in 0..tries {
            if i > 0 {
                let ms = (25u64 << i).min(2000) as f64 * jitter();
                tokio::time::sleep(Duration::from_millis(ms as u64)).await;
            }
            match self.send(method, url, body, extra).await {
                Ok(r) if r.status == 429 || r.status >= 500 => {
                    let t = r.text();
                    last = format!("{method} {}: HTTP {} {}", url.path(), r.status, begins(&t));
                }
                Ok(r) => return Ok((r, i > 0)),
                Err(e) => last = format!("{method} {}: {e}", url.path()),
            }
        }
        Err(StoreError::Store(last))
    }

    fn fail(r: &Resp, what: &str) -> StoreError {
        let text = r.text();
        let code = xml_all(&text, "Code").into_iter().next();
        let msg = xml_all(&text, "Message").into_iter().next();
        let msg = msg.map(|m| format!(": {m}")).unwrap_or_default();
        if r.status == 401 || r.status == 403 {
            return StoreError::Auth(format!("{what}: the bucket refused the credentials ({}{msg})", code.unwrap_or_else(|| r.status.to_string())));
        }
        StoreError::Store(format!("{what}: HTTP {}{}{msg}", r.status, code.map(|c| format!(" {c}")).unwrap_or_default()))
    }

    fn tag_of(&self, r: &Resp) -> String {
        match self.opts.flavor {
            Flavor::Gcs => r.header("x-goog-generation").unwrap_or_default(),
            Flavor::S3 => r.header("etag").unwrap_or_default().trim_start_matches("W/").replace('"', ""),
        }
    }

    fn condition(&self, etag: Option<&str>) -> Vec<(String, String)> {
        match (self.opts.flavor, etag) {
            (Flavor::Gcs, None) => vec![("x-goog-if-generation-match".into(), "0".into())],
            (Flavor::Gcs, Some(t)) => vec![("x-goog-if-generation-match".into(), t.into())],
            (Flavor::S3, None) => vec![("if-none-match".into(), "*".into())],
            (Flavor::S3, Some(t)) => vec![("if-match".into(), format!("\"{t}\""))],
        }
    }

    /// A conditional PUT. Returns the new tag, or None when the condition failed.
    /// When a retry follows a lost response, the first attempt may have landed: a
    /// failed condition then counts as success if the object now holds exactly our body.
    async fn conditional_put(&self, key: &str, body: &[u8], etag: Option<&str>) -> Result<Option<String>> {
        if !is_plain(key) {
            return Err(StoreError::Store(format!("bad key {key:?}")));
        }
        let url = self.object_url(Some(key));
        let cond = self.condition(etag);
        let mut attempt = 0u32;
        let mut retried = false;
        loop {
            let (r, again) = self.request("PUT", &url, Some(body), &cond).await?;
            retried |= again;
            if r.ok() {
                let tag = self.tag_of(&r);
                if !tag.is_empty() {
                    return Ok(Some(tag));
                }
                return Ok(Some(self.fetch(key).await?.map(|(_, tag)| tag).unwrap_or_default()));
            }
            // 409: another conditional write to this key was in flight (S3), which may be our own
            // first attempt. Try again.
            if r.status == 409 && attempt < 8 {
                let ms = 10.0 * f64::from(1u32 << attempt) * (jitter() - 0.5);
                tokio::time::sleep(Duration::from_millis(ms as u64)).await;
                attempt += 1;
                continue;
            }
            // 412: the condition failed. 404 with If-Match: the object is gone, which also fails it.
            if r.status == 412 || r.status == 409 || (r.status == 404 && etag.is_some()) {
                if retried
                    && let Some((now, tag)) = self.fetch(key).await?
                    && now == body
                {
                    return Ok(Some(tag));
                }
                return Ok(None);
            }
            return Err(Self::fail(&r, &format!("PUT {key}")));
        }
    }
}

impl BucketStore {
    /// GET: the body's bytes and its tag, None if there is no such object. There is none for what
    /// is no key: as an address it could lead to another object, or out of the prefix.
    async fn fetch(&self, key: &str) -> Result<Option<(Vec<u8>, String)>> {
        if !is_plain(key) {
            return Ok(None);
        }
        let (r, _) = self.request("GET", &self.object_url(Some(key)), None, &[]).await?;
        if r.status == 404 {
            return Ok(None);
        }
        if !r.ok() {
            return Err(Self::fail(&r, &format!("GET {key}")));
        }
        let etag = self.tag_of(&r);
        Ok(Some((r.body, etag)))
    }
}

#[async_trait]
impl ObjectStore for BucketStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        let Some((body, etag)) = self.fetch(key).await? else { return Ok(None) };
        let body = String::from_utf8(body).map_err(|_| StoreError::Store(format!("GET {key}: not UTF-8")))?;
        Ok(Some(StoredObject { body, etag }))
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.fetch(key).await?.map(|(b, _)| b))
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        Ok(self.conditional_put(key, body.as_bytes(), None).await?.is_some())
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        Ok(self.conditional_put(key, body, None).await?.is_some())
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.conditional_put(key, body.as_bytes(), etag).await
    }

    /// The create-only writes, `PUT_MANY_IN_FLIGHT` at a time instead of one after another: each
    /// is its own conditional PUT, so their order does not matter to the bucket. Results come
    /// back in the order of `items`; the first error (in that order) ends the batch, and writes
    /// still in flight are abandoned, each landed or not like any write whose answer never came.
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        // Made up front (a future does nothing until polled): a lazy map here is not `Send`
        // for every lifetime, which `async_trait` needs.
        let puts: Vec<_> = items.iter().map(|(k, b)| self.put_if_absent(k, b)).collect();
        futures::stream::iter(puts).buffered(PUT_MANY_IN_FLIGHT).try_collect().await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let (mut out, mut size) = (Vec::new(), 0);
        let mut token: Option<String> = None;
        loop {
            let mut u = self.object_url(None);
            {
                let mut q = u.query_pairs_mut();
                q.append_pair("list-type", "2");
                q.append_pair("prefix", &format!("{}{prefix}", self.opts.prefix));
                if let Some(t) = &token {
                    q.append_pair("continuation-token", t);
                }
            }
            let (r, _) = self.request("GET", &u, None, &[]).await?;
            if !r.ok() {
                return Err(Self::fail(&r, &format!("LIST {prefix}")));
            }
            let xml = r.text();
            for k in xml_all(&xml, "Key") {
                if let Some(k) = k.strip_prefix(&self.opts.prefix).filter(|k| k.starts_with(prefix)) {
                    size += k.len() + KEY;
                    out.push(k.to_string());
                }
            }
            // Who chose the bucket may have made one whose list never ends.
            if self.opts.reach.is_some() && size > MAX_RESPONSE_BYTES {
                return Err(StoreError::Store(format!("LIST {prefix}: the bucket's keys take more than {MAX_RESPONSE_BYTES} bytes")));
            }
            let truncated = xml_all(&xml, "IsTruncated").first().is_some_and(|t| t.trim().eq_ignore_ascii_case("true"));
            token = if truncated { xml_all(&xml, "NextContinuationToken").into_iter().next().filter(|t| !t.is_empty()) } else { None };
            if token.is_none() {
                break;
            }
        }
        out.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        Ok(out)
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        if !is_plain(key) {
            return Ok(false);
        }
        let url = self.object_url(Some(key));
        // S3 and R2 answer 204 whether or not the key existed, so look first; GC is the only caller.
        let (there, _) = self.request("HEAD", &url, None, &[]).await?;
        if there.status == 404 {
            return Ok(false);
        }
        let (r, _) = self.request("DELETE", &url, None, &[]).await?;
        if r.status == 404 {
            return Ok(false);
        }
        if !r.ok() {
            return Err(Self::fail(&r, &format!("DELETE {key}")));
        }
        Ok(true)
    }

    async fn describe(&self) -> Result<StoreInfo> {
        Ok(StoreInfo { guarded: false, url: Some(self.url()), ..Default::default() })
    }
}

/// Is this store address a bucket (s3://, r2://, gs://, tigris://)?
pub fn is_bucket_url(address: &str) -> bool {
    let a = address.to_ascii_lowercase();
    ["s3://", "r2://", "gs://", "tigris://"].iter().any(|p| a.starts_with(p))
}

fn is_tigris_host(host: &str) -> bool {
    let h = host.to_ascii_lowercase();
    ["t3.storage.dev", "storage.tigris.dev", "fly.storage.tigris.dev"].iter().any(|d| h == *d || h.ends_with(&format!(".{d}")))
}

/// Open a bucket from an address and environment variables:
///
///   s3://bucket/prefix?region=eu-west-1                 Amazon S3 (virtual-hosted)
///   s3://bucket/prefix?endpoint=http://127.0.0.1:9000   any S3-compatible server (path-style)
///   r2://<account id>/bucket/prefix                      Cloudflare R2
///   gs://bucket/prefix                                   Google Cloud Storage (HMAC keys)
///   tigris://bucket/prefix                               Tigris (https://t3.storage.dev), as on Fly.io
pub fn open_bucket(address: &str, env: &HashMap<String, String>) -> Result<BucketStore> {
    BucketStore::new(bucket_options(address, env)?)
}

/// What an address and environment variables say of a bucket, as [open_bucket] reads them.
pub fn bucket_options(address: &str, env: &HashMap<String, String>) -> Result<BucketOptions> {
    let bad = || StoreError::Config(format!("not a bucket address: {address} (expected s3://bucket/prefix, r2://account/bucket/prefix or gs://bucket/prefix)"));
    let a = address.trim();
    let (scheme, rest) = a.split_once("://").ok_or_else(bad)?;
    let scheme = scheme.to_ascii_lowercase();
    if !["s3", "r2", "gs", "tigris"].contains(&scheme.as_str()) || rest.contains('#') {
        return Err(bad());
    }
    let (before_q, query) = match rest.split_once('?') {
        Some((b, q)) => (b, q),
        None => (rest, ""),
    };
    let (authority, path) = match before_q.find('/') {
        Some(i) => (&before_q[..i], &before_q[i..]),
        None => (before_q, ""),
    };
    if authority.is_empty() {
        return Err(bad());
    }
    let q: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes()).into_owned().collect();
    if authority.contains('@') || q.contains_key("secret") || q.contains_key("key") {
        return Err(StoreError::Config("put bucket credentials in AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, not in the store address".into()));
    }
    let mut path = path.trim_start_matches('/').to_string();
    let get = |k: &str| env.get(k).filter(|v| !v.is_empty()).cloned();
    let (Some(access_key_id), Some(secret_access_key)) = (get("AWS_ACCESS_KEY_ID"), get("AWS_SECRET_ACCESS_KEY")) else {
        return Err(StoreError::Config(format!(
            "{address} needs credentials: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY (for R2, an R2 API token's keys; for GCS, HMAC keys)"
        )));
    };
    let credentials = Credentials { access_key_id, secret_access_key, session_token: get("AWS_SESSION_TOKEN") };
    let mut bucket = authority.to_string();
    let mut endpoint = q.get("endpoint").cloned();
    let mut region = q.get("region").cloned().or_else(|| get("AWS_REGION")).or_else(|| get("AWS_DEFAULT_REGION")).unwrap_or_else(|| "us-east-1".into());
    let mut flavor = Flavor::S3;
    let mut virtual_host = false;
    let auto = || q.get("region").cloned().unwrap_or_else(|| "auto".into());
    match scheme.as_str() {
        "r2" => {
            let mut parts = path.splitn(2, '/');
            let b = parts.next().unwrap_or("").to_string();
            if b.is_empty() {
                return Err(StoreError::Config("r2://<account id>/<bucket>/<prefix>".into()));
            }
            endpoint.get_or_insert_with(|| format!("https://{authority}.r2.cloudflarestorage.com"));
            path = parts.next().unwrap_or("").to_string();
            bucket = b;
            region = auto();
        }
        "gs" => {
            endpoint.get_or_insert_with(|| "https://storage.googleapis.com".into());
            region = auto();
            flavor = Flavor::Gcs;
        }
        "tigris" => {
            virtual_host = endpoint.is_none();
            endpoint.get_or_insert_with(|| "https://t3.storage.dev".into());
            region = auto();
        }
        _ => {
            if endpoint.is_none() {
                if let Some(e) = get("AWS_ENDPOINT_URL_S3").or_else(|| get("AWS_ENDPOINT_URL")) {
                    let host = Url::parse(&e).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_default();
                    if is_tigris_host(&host) {
                        region = auto();
                        virtual_host = true;
                    }
                    endpoint = Some(e);
                } else {
                    endpoint = Some(format!("https://s3.{region}.amazonaws.com"));
                    virtual_host = !bucket.contains('.');
                }
            }
        }
    }
    // The region is part of the default endpoint's host name: a plain name only.
    if region.is_empty() || region.len() > 32 || !region.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        let shown: String = format!("{region:?}").chars().take(40).collect();
        return Err(StoreError::Config(format!("not a region name: {shown}")));
    }
    let endpoint = endpoint.unwrap_or_default();
    Ok(BucketOptions { endpoint, bucket, prefix: path, region, flavor, virtual_host, credentials, retries: 4, reach: None })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xml_entities() {
        assert_eq!(xml_text("a&amp;b&lt;&#65;&#x42;&bogus;"), "a&b<AB&bogus;");
        assert_eq!(xml_all("<R><Key>a</Key><Key>b&amp;c</Key></R>", "Key"), vec!["a", "b&c"]);
    }

    #[test]
    fn addresses() {
        let env: HashMap<String, String> =
            [("AWS_ACCESS_KEY_ID", "id"), ("AWS_SECRET_ACCESS_KEY", "s")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
        let b = open_bucket("tigris://mybucket/shadow", &env).unwrap();
        assert_eq!(b.opts.endpoint, "https://t3.storage.dev");
        assert!(b.opts.virtual_host);
        assert_eq!(b.opts.prefix, "shadow/");
        assert_eq!(b.object_url(Some("defs/x")).as_str(), "https://mybucket.t3.storage.dev/shadow/defs/x");
        let r2 = open_bucket("r2://acct/bk/p", &env).unwrap();
        assert_eq!(r2.opts.endpoint, "https://acct.r2.cloudflarestorage.com");
        assert_eq!(r2.opts.bucket, "bk");
        assert_eq!(r2.opts.region, "auto");
        let s3 = open_bucket("s3://bk?region=eu-west-1", &env).unwrap();
        assert_eq!(s3.opts.endpoint, "https://s3.eu-west-1.amazonaws.com");
        assert!(open_bucket("s3://id:secret@bk", &env).is_err());
        assert!(open_bucket("s3://bk?region=evil.com/x", &env).is_err());
        assert!(open_bucket("s3://bk?endpoint=http://example.com", &env).is_err());
    }
}
