//! A local stand-in for an S3-compatible bucket, for tests: no cloud, no real credentials. It checks AWS Signature Version 4 on every
//! request from the bytes it received, and implements what Shadowlang uses: GET, HEAD, PUT with
//! If-None-Match: * / If-Match (or GCS's x-goog-if-generation-match), DELETE, and paged
//! ListObjectsV2. Faults can be injected: error statuses, and writes that land but whose
//! response is lost. Shared through #[path] by shadow-store's and shadow-cli's tests.
#![allow(dead_code)]

use bytes::Bytes;
use hmac::{Hmac, Mac};
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

pub const FAKE_KEY_ID: &str = "AKIDFAKEFORTESTS";
pub const FAKE_SECRET: &str = "fake/secret/for/tests/only";

#[derive(Clone, Debug)]
pub struct Obj {
    pub body: Vec<u8>,
    pub etag: String,
    pub generation: u64,
}

pub type Objects = Arc<Mutex<BTreeMap<String, Obj>>>;

/// How the fake behaves: S3 (ETag conditions) or GCS (generation conditions), and how many
/// keys a list page holds.
#[derive(Clone, Copy, Debug, Default)]
pub struct FakeOptions {
    pub gcs: bool,
    pub page_size: Option<usize>,
}

/// Faults to inject: answer the next `fail.1` requests with status `fail.0`; apply the next
/// `lose` writes but drop the connection instead of answering, and answer the request after
/// that with status `then`.
#[derive(Default)]
struct Faults {
    fail: Option<(u16, u32)>,
    lose: u32,
    then: Option<u16>,
    /// Wait this long before answering each request, like a bucket across a network.
    latency_ms: u64,
    /// Requests being answered now, and the most there have been at once.
    in_flight: usize,
    max_in_flight: usize,
}

#[derive(Clone)]
struct Shared {
    objects: Objects,
    generation: Arc<Mutex<u64>>,
    faults: Arc<Mutex<Faults>>,
    o: FakeOptions,
}

pub struct FakeBucket {
    pub url: String,
    /// "bucket/key"
    pub objects: Objects,
    faults: Arc<Mutex<Faults>>,
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeBucket {
    pub async fn close(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }

    /// Answer the next `n` requests with this status before touching anything.
    pub fn fail_next(&self, status: u16, n: u32) {
        self.faults.lock().unwrap().fail = Some((status, n));
    }

    /// Apply the next `n` writes, then drop the connection instead of answering.
    pub fn lose_next_response(&self, n: u32) {
        self.faults.lock().unwrap().lose = n;
    }

    /// The same for one write, and answer the next request with this status.
    pub fn lose_next_response_then(&self, status: u16) {
        self.lose_next_response(1);
        self.faults.lock().unwrap().then = Some(status);
    }

    /// Wait `ms` before answering every request from now on.
    pub fn set_latency(&self, ms: u64) {
        self.faults.lock().unwrap().latency_ms = ms;
    }

    /// The most requests that were being answered at the same moment.
    pub fn max_in_flight(&self) -> usize {
        self.faults.lock().unwrap().max_in_flight
    }
}

/// Counts a request as in flight until dropped.
struct InFlight(Arc<Mutex<Faults>>);

impl InFlight {
    fn start(f: &Arc<Mutex<Faults>>) -> (InFlight, u64) {
        let mut g = f.lock().unwrap();
        g.in_flight += 1;
        g.max_in_flight = g.max_in_flight.max(g.in_flight);
        (InFlight(f.clone()), g.latency_ms)
    }
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.0.lock().unwrap().in_flight -= 1;
    }
}

fn hmac(k: &[u8], s: &str) -> Vec<u8> {
    let mut m = Hmac::<Sha256>::new_from_slice(k).unwrap();
    m.update(s.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sha_hex(b: &[u8]) -> String {
    hex::encode(Sha256::digest(b))
}

/// encodeURIComponent, with !'()* encoded too.
fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn dec(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().to_string()
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn header(req: &hyper::http::request::Parts, k: &str) -> Option<String> {
    req.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string)
}

fn parse_amz(d: &str) -> Option<u64> {
    // YYYYMMDDTHHMMSSZ
    if d.len() != 16 {
        return None;
    }
    let n = |a: usize, b: usize| d.get(a..b).and_then(|x| x.parse::<i64>().ok());
    let (y, mo, da, h, mi, s) = (n(0, 4)?, n(4, 6)?, n(6, 8)?, n(9, 11)?, n(11, 13)?, n(13, 15)?);
    // Days from civil (Howard Hinnant).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (mo + 9) % 12;
    let doy = (153 * mp + 2) / 5 + da - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some((days * 86_400 + h * 3600 + mi * 60 + s) as u64)
}

fn verify(req: &hyper::http::request::Parts, body: &[u8], region: &str) -> Option<String> {
    let auth = header(req, "authorization").unwrap_or_default();
    let re = regex::Regex::new(r"^AWS4-HMAC-SHA256 Credential=([^/]+)/(\d{8})/([^/]+)/s3/aws4_request, SignedHeaders=([a-z0-9;-]+), Signature=([0-9a-f]{64})$")
        .unwrap();
    let Some(m) = re.captures(&auth) else { return Some("missing or malformed authorization".into()) };
    let (id, day, reg, signed_headers, sig) = (&m[1], &m[2], &m[3], &m[4], &m[5]);
    if id != FAKE_KEY_ID {
        return Some("unknown access key".into());
    }
    if reg != region {
        return Some(format!("wrong region {reg}"));
    }
    let date = header(req, "x-amz-date").unwrap_or_default();
    if !date.starts_with(day) {
        return Some("date does not match the credential scope".into());
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    match parse_amz(&date) {
        Some(t) if t.abs_diff(now) < 15 * 60 => {}
        _ => return Some("request time too skewed".into()),
    }
    let payload = header(req, "x-amz-content-sha256").unwrap_or_default();
    if payload != sha_hex(body) {
        return Some("payload hash does not match the body".into());
    }
    let names: Vec<&str> = signed_headers.split(';').collect();
    for n in ["host", "x-amz-date", "x-amz-content-sha256"] {
        if !names.contains(&n) {
            return Some(format!("{n} must be signed"));
        }
    }
    // Conditions must be signed, or a proxy could strip them.
    for n in ["if-match", "if-none-match", "x-goog-if-generation-match"] {
        if req.headers.contains_key(n) && !names.contains(&n) {
            return Some(format!("{n} must be signed"));
        }
    }
    let raw = req.uri.path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    let (path_part, query) = match raw.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (raw.clone(), String::new()),
    };
    let mut params: Vec<(String, String)> = if query.is_empty() {
        vec![]
    } else {
        query
            .split('&')
            .map(|p| {
                let (k, v) = p.split_once('=').unwrap_or((p, ""));
                (enc(&dec(k)), enc(&dec(&v.replace('+', "%20"))))
            })
            .collect()
    };
    params.sort();
    let canon_path: Vec<String> = path_part.split('/').map(|seg| enc(&dec(seg))).collect();
    let ws = regex::Regex::new(r"\s+").unwrap();
    let hdrs: String = names.iter().map(|n| format!("{n}:{}\n", ws.replace_all(header(req, n).unwrap_or_default().trim(), " "))).collect();
    let q: Vec<String> = params.iter().map(|(k, v)| format!("{k}={v}")).collect();
    let canonical = [req.method.as_str(), &canon_path.join("/"), &q.join("&"), &hdrs, signed_headers, &payload].join("\n");
    let scope = format!("{day}/{reg}/s3/aws4_request");
    let to_sign = ["AWS4-HMAC-SHA256", &date, &scope, &sha_hex(canonical.as_bytes())].join("\n");
    let key = hmac(&hmac(&hmac(&hmac(format!("AWS4{FAKE_SECRET}").as_bytes(), day), reg), "s3"), "aws4_request");
    let want = hex::encode(hmac(&key, &to_sign));
    if want == sig { None } else { Some("signature does not match".into()) }
}

type Body = Full<Bytes>;

fn reply(status: u16, headers: &[(&str, String)], text: impl Into<Bytes>, head: bool) -> Response<Body> {
    let text: Bytes = text.into();
    let mut b = Response::builder().status(status).header("content-length", text.len().to_string());
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    b.body(Full::new(if head { Bytes::new() } else { text })).unwrap()
}

fn error(status: u16, code: &str, message: &str) -> Response<Body> {
    reply(
        status,
        &[("content-type", "application/xml".into())],
        format!(r#"<?xml version="1.0"?><Error><Code>{code}</Code><Message>{}</Message></Error>"#, esc(message)),
        false,
    )
}

/// A dropped connection: the service fails, so hyper closes it without an answer.
#[derive(Debug)]
struct Lost;

impl std::fmt::Display for Lost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("response lost on purpose")
    }
}

impl std::error::Error for Lost {}

async fn handle(req: Request<Incoming>, sh: Shared) -> Result<Response<Body>, Lost> {
    let (parts, body) = req.into_parts();
    let body = body.collect().await.map(|b| b.to_bytes().to_vec()).unwrap_or_default();
    let (_in_flight, latency_ms) = InFlight::start(&sh.faults);
    if latency_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(latency_ms)).await;
    }
    {
        let mut f = sh.faults.lock().unwrap();
        if let Some((status, n)) = f.fail.as_mut()
            && *n > 0
        {
            *n -= 1;
            let status = *status;
            return Ok(error(
                status,
                if status == 409 { "ConditionalRequestConflict" } else { "InternalError" },
                if status == 409 { "ConditionalRequestConflict" } else { "InternalError" },
            ));
        }
    }
    if let Some(bad) = verify(&parts, &body, "us-east-1") {
        return Ok(error(403, "SignatureDoesNotMatch", &bad));
    }
    let (objects, generation, gcs) = (sh.objects.clone(), sh.generation.clone(), sh.o.gcs);
    let tag_headers = |o: &Obj| -> Vec<(&str, String)> {
        let mut h = vec![("etag", format!("\"{}\"", o.etag))];
        if gcs {
            h.push(("x-goog-generation", o.generation.to_string()));
        }
        h
    };
    let path = parts.uri.path().to_string();
    let mut segs = path.split('/').skip(1);
    let bucket = dec(segs.next().unwrap_or(""));
    if bucket.is_empty() {
        return Ok(error(400, "InvalidBucketName", "InvalidBucketName"));
    }
    let key = dec(&segs.collect::<Vec<_>>().join("/"));
    let id = format!("{bucket}/{key}");
    let q: Vec<(String, String)> = url::form_urlencoded::parse(parts.uri.query().unwrap_or("").as_bytes()).into_owned().collect();
    let qp = |k: &str| q.iter().find(|(a, _)| a == k).map(|(_, v)| v.clone());
    let method = parts.method.as_str().to_string();
    let head = method == "HEAD";
    if method == "GET" && key.is_empty() && qp("list-type").as_deref() == Some("2") {
        let prefix = format!("{bucket}/{}", qp("prefix").unwrap_or_default());
        // The token is the last key of the page before, so what is deleted meanwhile shifts nothing.
        let after = qp("continuation-token").unwrap_or_default();
        let all: Vec<String> = objects.lock().unwrap().keys().filter(|k| k.starts_with(&prefix) && **k > after).cloned().collect();
        let page: Vec<&String> = all.iter().take(sh.o.page_size.unwrap_or(1000)).collect();
        let more = page.len() < all.len();
        let mut xml = format!(r#"<?xml version="1.0" encoding="UTF-8"?><ListBucketResult><Name>{}</Name><KeyCount>{}</KeyCount>"#, esc(&bucket), page.len());
        for k in &page {
            xml.push_str(&format!("<Contents><Key>{}</Key></Contents>", esc(&k[bucket.len() + 1..])));
        }
        xml.push_str(&format!("<IsTruncated>{more}</IsTruncated>"));
        if more {
            xml.push_str(&format!("<NextContinuationToken>{}</NextContinuationToken>", esc(page[page.len() - 1])));
        }
        xml.push_str("</ListBucketResult>");
        return Ok(reply(200, &[("content-type", "application/xml".into())], xml, false));
    }
    let cur = objects.lock().unwrap().get(&id).cloned();
    Ok(match method.as_str() {
        "GET" | "HEAD" => match cur {
            None => error(404, "NoSuchKey", "NoSuchKey"),
            Some(o) => reply(200, &tag_headers(&o), o.body.clone(), head),
        },
        "PUT" => {
            // Check and write under one lock, as one event-loop turn does in a single-threaded server.
            let mut all = objects.lock().unwrap();
            let cur = all.get(&id);
            if gcs {
                if let Some(want) = header(&parts, "x-goog-if-generation-match")
                    && want != cur.map_or(0, |c| c.generation).to_string()
                {
                    return Ok(error(412, "PreconditionFailed", "PreconditionFailed"));
                }
            } else {
                if header(&parts, "if-none-match").as_deref() == Some("*") && cur.is_some() {
                    return Ok(error(412, "PreconditionFailed", "PreconditionFailed"));
                }
                if let Some(im) = header(&parts, "if-match") {
                    let Some(c) = cur else { return Ok(error(404, "NoSuchKey", "NoSuchKey")) };
                    if im.replace('"', "") != c.etag {
                        return Ok(error(412, "PreconditionFailed", "PreconditionFailed"));
                    }
                }
            }
            let g = {
                let mut g = generation.lock().unwrap();
                *g += 1;
                *g
            };
            let obj = Obj { etag: sha_hex(&body)[..32].to_string(), body, generation: g };
            let headers = tag_headers(&obj);
            all.insert(id, obj);
            drop(all);
            {
                let mut f = sh.faults.lock().unwrap();
                if f.lose > 0 {
                    f.lose -= 1;
                    f.fail = f.then.take().map(|status| (status, 1));
                    return Err(Lost);
                }
            }
            reply(200, &headers, "", false)
        }
        "DELETE" => {
            objects.lock().unwrap().remove(&id);
            reply(204, &[], "", false)
        }
        _ => error(405, "MethodNotAllowed", "MethodNotAllowed"),
    })
}

/// An S3 fake with one page of up to 1000 keys per list.
pub async fn fake_bucket() -> FakeBucket {
    fake_bucket_with(FakeOptions::default()).await
}

pub async fn fake_bucket_with(o: FakeOptions) -> FakeBucket {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let objects: Objects = Arc::new(Mutex::new(BTreeMap::new()));
    let faults = Arc::new(Mutex::new(Faults::default()));
    let sh = Shared { objects: objects.clone(), generation: Arc::new(Mutex::new(1000u64)), faults: faults.clone(), o };
    let (stop, mut rx) = tokio::sync::watch::channel(false);
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                r = listener.accept() => {
                    let Ok((stream, _)) = r else { continue };
                    let sh = sh.clone();
                    let svc = hyper::service::service_fn(move |req: Request<Incoming>| handle(req, sh.clone()));
                    tokio::spawn(async move {
                        let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), svc).await;
                    });
                }
                _ = rx.changed() => break,
            }
        }
    });
    FakeBucket { url: format!("http://127.0.0.1:{port}"), objects, faults, stop, task }
}
