//! A small stand-in for a Hub's store API, for tests and benchmarks: `/v1/info`, `/v1/o`,
//! `/v1/list`, `/v1/batch`, and with `packs` on the pack endpoints of docs/storage.md ("Hub pack
//! endpoints") over shadow_store::packhost::PackHost. Without `packs` it answers like a Hub
//! that predates them (404 on /v1/packs, nothing about packs in /v1/info). Every request can
//! wait a set time first, and is counted. Shared through #[path] by shadow-store's tests and
//! shadow-bench.
#![allow(dead_code)]

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use serde_json::{Value, json};
use shadow_store::packhost::{Limits, PackHost, reserved};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Body = Full<Bytes>;

#[derive(Clone, Default)]
pub struct FakeHubOptions {
    /// Offer the pack endpoints (the bucket is made format 2 at start).
    pub packs: bool,
    pub latency: Duration,
    pub limits: Option<Limits>,
}

#[derive(Clone)]
struct Shared {
    bucket: Arc<MemoryStore>,
    host: Arc<PackHost>,
    view: Arc<dyn ObjectStore>,
    packs: bool,
    latency: Duration,
    failing: Arc<Mutex<Option<(u16, String)>>>,
    counts: Arc<Mutex<BTreeMap<String, u64>>>,
    bytes: Arc<[AtomicU64; 2]>,
}

pub struct FakeHub {
    pub url: String,
    pub bucket: Arc<MemoryStore>,
    pub host: Arc<PackHost>,
    failing: Arc<Mutex<Option<(u16, String)>>>,
    counts: Arc<Mutex<BTreeMap<String, u64>>>,
    bytes: Arc<[AtomicU64; 2]>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeHub {
    /// Requests by "METHOD /v1/endpoint" (and "304 ..." for conditional reads answered unchanged).
    pub fn counts(&self) -> BTreeMap<String, u64> {
        self.counts.lock().unwrap().clone()
    }

    pub fn count(&self, what: &str) -> u64 {
        self.counts.lock().unwrap().get(what).copied().unwrap_or(0)
    }

    pub fn total(&self) -> u64 {
        self.counts.lock().unwrap().iter().filter(|(k, _)| !k.starts_with("304")).map(|(_, n)| n).sum()
    }

    /// Request and response body bytes since the last reset.
    pub fn bytes(&self) -> (u64, u64) {
        (self.bytes[0].load(Ordering::Relaxed), self.bytes[1].load(Ordering::Relaxed))
    }

    /// From now on every request but `/v1/info` gets this status and body.
    pub fn fail_with(&self, status: u16, body: &str) {
        *self.failing.lock().unwrap() = Some((status, body.into()));
    }

    pub fn reset(&self) {
        self.counts.lock().unwrap().clear();
        self.bytes[0].store(0, Ordering::Relaxed);
        self.bytes[1].store(0, Ordering::Relaxed);
    }
}

impl Drop for FakeHub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The token that may only read: the Hub's per-key rule refuses its writes.
pub const READ_TOKEN: &str = "reader";

fn reply(status: u16, headers: &[(&str, String)], body: impl Into<Bytes>) -> Response<Body> {
    let mut b = Response::builder().status(status);
    for (k, v) in headers {
        b = b.header(*k, v);
    }
    b.body(Full::new(body.into())).unwrap()
}

fn json_reply(status: u16, v: &Value) -> Response<Body> {
    reply(status, &[("content-type", "application/json".into())], v.to_string())
}

fn error(status: u16, code: &str, message: &str) -> Response<Body> {
    json_reply(status, &json!({ "error": { "code": code, "message": message } }))
}

fn decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

async fn handle(req: Request<Incoming>, sh: Shared) -> Result<Response<Body>, std::convert::Infallible> {
    if !sh.latency.is_zero() {
        let d = sh.latency;
        let _ = tokio::task::spawn_blocking(move || std::thread::sleep(d)).await;
    }
    let (parts, body) = req.into_parts();
    let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    sh.bytes[0].fetch_add(body.len() as u64, Ordering::Relaxed);
    let path = parts.uri.path().to_string();
    let method = parts.method.as_str().to_string();
    let endpoint = match path.strip_prefix("/v1/").map(|p| p.split('/').next().unwrap_or("")) {
        Some("packs") if path == "/v1/packs/index" => "/v1/packs/index".to_string(),
        Some(e) => format!("/v1/{e}"),
        None => path.clone(),
    };
    let hdr = |k: &str| parts.headers.get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
    let writer = hdr("authorization").as_deref() != Some(&format!("Bearer {READ_TOKEN}"));
    let r = route(&sh, &method, &path, &parts, body, writer, &hdr).await;
    let label = if r.status().as_u16() == 304 { format!("304 {method} {endpoint}") } else { format!("{method} {endpoint}") };
    *sh.counts.lock().unwrap().entry(label).or_default() += 1;
    sh.bytes[1].fetch_add(hyper::body::Body::size_hint(r.body()).exact().unwrap_or(0), Ordering::Relaxed);
    Ok(r)
}

async fn route(
    sh: &Shared,
    method: &str,
    path: &str,
    parts: &hyper::http::request::Parts,
    body: Bytes,
    writer: bool,
    hdr: &(dyn Fn(&str) -> Option<String> + Sync),
) -> Response<Body> {
    let fail = |e: shadow_store::StoreError| error(500, "store", &e.to_string());
    let query = |name: &str| url::form_urlencoded::parse(parts.uri.query()?.as_bytes()).find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    if path == "/v1/info" {
        let mut info = json!({ "guarded": true, "version": 1 });
        if sh.packs
            && let Ok(Some(s)) = sh.host.support().await
        {
            info["packs"] = serde_json::to_value(s).unwrap();
        }
        return json_reply(200, &info);
    }
    if let Some((status, said)) = sh.failing.lock().unwrap().clone() {
        return reply(status, &[], said);
    }
    if let Some(rest) = path.strip_prefix("/v1/o/") {
        let key = rest.split('/').map(decode).collect::<Vec<_>>().join("/");
        return match method {
            "GET" => match sh.view.get(&key).await {
                Ok(Some(o)) => reply(200, &[("etag", format!("\"{}\"", o.etag))], o.body),
                Ok(None) => reply(404, &[], ""),
                Err(e) => fail(e),
            },
            "PUT" => {
                if !writer || reserved(&key) {
                    return error(403, "guard", &format!("may not PUT {key}"));
                }
                let b = String::from_utf8_lossy(&body).into_owned();
                if let Err(e) = shadow_core::verify::check_object(&key, &b) {
                    return error(403, "guard", &e);
                }
                let etag = match (hdr("if-none-match").as_deref(), hdr("if-match")) {
                    (_, Some(m)) => Some(m.replace('"', "")),
                    (Some("*"), None) => None,
                    _ => return error(428, "usage", "PUT needs If-None-Match: * or If-Match"),
                };
                match sh.view.put_if_match(&key, &b, etag.as_deref()).await {
                    Ok(Some(t)) => json_reply(200, &json!({ "etag": t })),
                    Ok(None) => reply(412, &[], ""),
                    Err(e) => fail(e),
                }
            }
            _ => error(405, "usage", "no"),
        };
    }
    if path == "/v1/list" && method == "GET" {
        return match sh.view.list(&query("prefix").unwrap_or_default()).await {
            Ok(k) => json_reply(200, &json!(k)),
            Err(e) => fail(e),
        };
    }
    if path == "/v1/batch" && method == "POST" {
        let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let Some(puts) = v.get("puts").and_then(Value::as_array) else { return error(400, "usage", "batch needs puts") };
        let mut items = vec![];
        for p in puts {
            let (Some(k), Some(b)) = (p.get("key").and_then(Value::as_str), p.get("body").and_then(Value::as_str)) else {
                return error(400, "usage", "key and body");
            };
            if !writer || reserved(k) {
                return error(403, "guard", &format!("may not PUT {k}"));
            }
            if let Err(e) = shadow_core::verify::check_object(k, b) {
                return error(403, "guard", &e);
            }
            items.push((k.to_string(), b.to_string()));
        }
        let mut written = vec![];
        for (k, b) in &items {
            match sh.view.put_if_absent(k, b).await {
                Ok(w) => written.push(w),
                Err(e) => return fail(e),
            }
        }
        return json_reply(200, &json!({ "written": written }));
    }
    if sh.packs {
        if path == "/v1/packs" && method == "POST" {
            let allow = move |k: String, _b: String| async move { if writer { Ok(()) } else { Err(format!("token {READ_TOKEN} may not PUT {k}")) } };
            return match sh.host.accept(body.to_vec(), allow).await {
                Ok(a) => json_reply(200, &serde_json::to_value(a).unwrap()),
                Err(r) => error(r.status, r.code, &r.message),
            };
        }
        if path == "/v1/packs/index" && method == "GET" {
            let version = query("v").and_then(|v| v.parse().ok()).unwrap_or(1);
            return match sh.host.index().await {
                Ok(Some(o)) if hdr("if-none-match").map(|m| m.replace('"', "")) == Some(o.etag.clone()) => reply(304, &[], ""),
                Ok(Some(o)) => match sh.host.index_for(version, o.body).await {
                    Ok(body) => reply(200, &[("etag", format!("\"{}\"", o.etag)), ("content-type", "application/json".into())], body),
                    Err(e) => fail(e),
                },
                Ok(None) => reply(404, &[], ""),
                Err(e) => fail(e),
            };
        }
        let bytes = |r: shadow_store::Result<Option<Vec<u8>>>| match r {
            Ok(Some(b)) => {
                reply(200, &[("content-type", "application/octet-stream".into()), ("cache-control", "public, max-age=31536000, immutable".into())], b)
            }
            Ok(None) => reply(404, &[], ""),
            Err(e) => fail(e),
        };
        if let Some(name) = path.strip_prefix("/v1/packs/")
            && method == "GET"
        {
            return bytes(sh.host.pack(name).await);
        }
        if let Some(name) = path.strip_prefix("/v1/dicts/")
            && method == "GET"
        {
            return bytes(sh.host.dictionary(name).await);
        }
    }
    error(404, "missing", &format!("no such endpoint {path}"))
}

pub async fn fake_hub(o: FakeHubOptions) -> FakeHub {
    let bucket = Arc::new(MemoryStore::new());
    let mut host = PackHost::new(bucket.clone());
    if let Some(l) = o.limits.clone() {
        host = host.with_limits(l);
    }
    if o.packs {
        host.enable().await.unwrap();
    }
    let host = Arc::new(host);
    let view: Arc<dyn ObjectStore> = if o.packs { host.store() } else { bucket.clone() };
    let failing = Arc::new(Mutex::new(None));
    let counts = Arc::new(Mutex::new(BTreeMap::new()));
    let bytes = Arc::new([AtomicU64::new(0), AtomicU64::new(0)]);
    let sh = Shared {
        bucket: bucket.clone(),
        host: host.clone(),
        view,
        packs: o.packs,
        latency: o.latency,
        failing: failing.clone(),
        counts: counts.clone(),
        bytes: bytes.clone(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let task = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else { continue };
            let sh = sh.clone();
            let svc = hyper::service::service_fn(move |req: Request<Incoming>| handle(req, sh.clone()));
            tokio::spawn(async move {
                let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), svc).await;
            });
        }
    });
    FakeHub { url: format!("http://127.0.0.1:{port}"), bucket, host, failing, counts, bytes, task }
}
