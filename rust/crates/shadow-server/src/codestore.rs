//! The CodeStore effect: a Shadowlang code store's service (objects, environments, trust,
//! watch, packs, passkey pages), served from a program's routes. The program keeps its own
//! people and decides who is asking and which store a request is for; the bytes and the store's
//! own rules (its write checks, environment operations and passkey checks) stay with the store
//! service, which crate shadow-codestore provides (plugged in by `shadow serve --code-store`).
//! This crate only defines the plug and the values.
//!
//! `CodeStore.serve(req, store, path, caller)` answers a Response. A body the service has
//! whole (an object, JSON, a page) is in the Response's body. A stream (the watch stream) can't
//! be a value: the handler keeps it, the Response carries a one-time id under `passthrough`,
//! and the server sends the kept stream when the handler's answer is that Response.

use bytes::Bytes;
use futures::future::BoxFuture;
use http_body_util::combinators::BoxBody;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Error, rt_error};
use shadow_runtime::http::PASSED_ON;
use shadow_runtime::memory;
use shadow_runtime::value::Value;
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Mutex;
use std::time::{Duration, Instant};

pub type Body = BoxBody<Bytes, Infallible>;

/// Request bodies for an environment granted CodeStore may be this large (a store's batch
/// writes and objects), as the store service itself allows.
pub const MAX_CODE_STORE_BODY: usize = 8 * 1024 * 1024;

/// The Request field (not visible to programs) that holds a body's bytes when they are not text,
/// so CodeStore.serve sends a binary body (a pack) on as it came.
pub const RAW_BODY: &str = "rawBody";

/// A response body the service has whole, up to this size, goes into the Response value.
const MAX_WHOLE: u64 = 32 * 1024 * 1024;

/// How long a kept stream waits for its handler to answer with it.
const STREAM_TTL: Duration = Duration::from_secs(60);

/// The kinds of store (`CodeStoreRef.kind`).
pub const KIND_CODE: &str = "code";
/// A library registry: releases, code, docs and publisher keys, written by whoever `names` lists.
pub const KIND_REGISTRY: &str = "registry";

/// A bucket of a store's own (`CodeStoreBucket`), as `CodeStore.bucket` checked it: its key
/// sealed under the server's master key, bound to the store (its `state`) and the address.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeStoreBucket {
    pub address: String,
    /// The last four characters of the access key id, so people can tell which key is set.
    pub key_hint: String,
    /// The sealed key; empty once it was removed, which keeps the store offline.
    pub sealed: String,
}

/// A store, as the program knows it (`CodeStoreRef`).
#[derive(Clone, Debug, Default)]
pub struct CodeStoreRef {
    /// Its objects' key prefix in the server's bucket (`p/<id>/`). Empty: no such store,
    /// answered the way a real one's pages and errors are.
    pub location: String,
    /// Where its sealed keys and settings are kept in the server's control state (`projects/<id>/files`).
    pub state: String,
    /// `code` or `registry`.
    pub kind: String,
    /// What messages and logs call it.
    pub name: String,
    /// Whose usage it counts toward. A registry with an owner holds only `<owner>/` libraries.
    pub owner: String,
    /// The path it is reached at, below the server's public URL: its links and passkey pages.
    pub url: String,
    /// Who may be named `human:<name>` in it; for a registry, whose libraries the caller may publish.
    pub names: Vec<String>,
    /// How many watch streams its owner may hold open at once.
    pub max_streams: i64,
    /// A bucket of its own, where its objects are kept instead of at `location` in the server's.
    pub bucket: Option<CodeStoreBucket>,
}

/// Who is asking (`CodeStoreCaller`).
#[derive(Clone, Debug, Default)]
pub struct CodeStoreCaller {
    pub principal: String,
    pub scopes: Vec<String>,
    /// None: every environment.
    pub envs: Option<Vec<String>>,
    pub by: Option<String>,
    /// The token's digest; None for a signed-in person.
    pub token: Option<String>,
}

/// One request for a store.
#[derive(Clone, Debug, Default)]
pub struct CodeStoreRequest {
    pub method: String,
    /// The path below the store (/v1/o/<key>, /setup, ..), with the request's query.
    pub path: String,
    pub headers: Vec<(String, String)>,
    /// The body as it came, even when it is not text (a pack).
    pub body: Vec<u8>,
    /// None: a store that doesn't exist, answered the way a real one's pages and errors are.
    pub store: Option<CodeStoreRef>,
    pub caller: Option<CodeStoreCaller>,
    /// The address it came from (`Request.clientIp`).
    pub client_ip: String,
}

/// What serves CodeStore: crate shadow-codestore's store service, or a stand-in in tests.
pub trait CodeStoreHost: Send + Sync {
    /// Make a store's own keys (its signing key, link secret and setup token), sealed. Answers the setup token.
    fn create(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<String, String>>;
    /// Delete a store for good: its keys, files and objects (a store kept in a bucket of its
    /// own leaves the objects there). Answers how many objects went.
    fn drop_store(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<i64, String>>;
    fn serve(&self, r: CodeStoreRequest) -> BoxFuture<'static, hyper::Response<Body>>;
    /// What the store's owner has stored in the server's bucket, and whether this store keeps
    /// its objects in a bucket of its own instead.
    fn usage(&self, store: CodeStoreRef) -> BoxFuture<'static, Result<CodeStoreUsage, String>>;
    /// Check a bucket for the store to keep its objects in (or a new key for the one it has) and
    /// seal its key. The answer when it can't be used is an error Response for the caller.
    fn bucket(&self, b: CodeStoreBucketRequest) -> BoxFuture<'static, Result<CodeStoreBucket, hyper::Response<Body>>>;
}

/// `CodeStore.bucket`'s arguments.
#[derive(Clone, Debug, Default)]
pub struct CodeStoreBucketRequest {
    pub store: CodeStoreRef,
    pub address: String,
    pub access_key_id: String,
    pub secret_access_key: String,
    /// Addresses other stores keep their objects at: this one may not overlap any of them.
    pub taken: Vec<String>,
}

/// What `CodeStore.usage` answers (`CodeStoreUsage`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CodeStoreUsage {
    pub stored_bytes: i64,
    pub own_bucket: bool,
}

/// Streams handed out as `passthrough` ids, until the server sends them (or they go stale).
#[derive(Default)]
pub struct Streams(Mutex<HashMap<String, (crate::server::Body, Instant)>>);

impl Streams {
    pub(crate) fn keep(&self, body: crate::server::Body) -> String {
        let id = hex::encode(rand::random::<[u8; 16]>());
        let mut m = self.0.lock().unwrap();
        m.retain(|_, (_, at)| at.elapsed() < STREAM_TTL);
        m.insert(id.clone(), (body, Instant::now()));
        id
    }

    pub(crate) fn take(&self, id: &str) -> Option<crate::server::Body> {
        self.0.lock().unwrap().remove(id).map(|(b, _)| b)
    }
}

fn text(v: Option<&Value>) -> String {
    v.and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

fn int(v: Option<&Value>) -> i64 {
    v.and_then(|v| v.as_int()).unwrap_or_default()
}

fn texts(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_list()).unwrap_or_default().iter().filter_map(|x| x.as_str().map(str::to_string)).collect()
}

fn pairs(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Obj(f)) => f.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.to_string(), s.to_string()))).collect(),
        Some(Value::Rec(f)) => f.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.clone(), s.to_string()))).collect(),
        _ => vec![],
    }
}

/// A `CodeStoreRef` value as the host's store; None when its location is empty (no such store).
pub fn store_of(p: Option<&Value>) -> Option<CodeStoreRef> {
    p.filter(|p| !text(p.field("location")).is_empty()).map(|p| CodeStoreRef {
        location: text(p.field("location")),
        state: text(p.field("state")),
        kind: text(p.field("kind")),
        name: text(p.field("name")),
        owner: text(p.field("owner")),
        url: text(p.field("url")),
        names: texts(p.field("names")),
        max_streams: int(p.field("maxStreams")),
        bucket: match p.field("bucket") {
            Some(Value::Ctor(c)) if &*c.c == "Some" => {
                c.a.first().map(|b| CodeStoreBucket { address: text(b.field("address")), key_hint: text(b.field("keyHint")), sealed: text(b.field("sealed")) })
            }
            _ => None,
        },
    })
}

/// A `CodeStoreBucket` value.
pub fn bucket_value(b: &CodeStoreBucket) -> Value {
    let mut f = shadow_runtime::value::Fields::new();
    f.insert("address".into(), Value::text(b.address.clone()));
    f.insert("keyHint".into(), Value::text(b.key_hint.clone()));
    f.insert("sealed".into(), Value::text(b.sealed.clone()));
    Value::rec(f)
}

/// `CodeStore.bucket`'s arguments as a request for the host.
pub fn bucket_request_of(args: &[Value]) -> Result<CodeStoreBucketRequest, Error> {
    let store = store_of(args.first()).ok_or_else(|| rt_error("runtime", "CodeStore.bucket needs a store with a location"))?;
    Ok(CodeStoreBucketRequest {
        store,
        address: text(args.get(1)),
        access_key_id: text(args.get(2)),
        secret_access_key: text(args.get(3)),
        taken: texts(args.get(4)),
    })
}

/// `CodeStore.usage`'s answer as a `CodeStoreUsage` value.
pub fn usage_value(u: CodeStoreUsage) -> Value {
    let mut f = shadow_runtime::value::Fields::new();
    f.insert("ownBucket".into(), Value::Bool(u.own_bucket));
    f.insert("storedBytes".into(), Value::Int(u.stored_bytes));
    Value::rec(f)
}

/// `CodeStore.serve`'s arguments as a request for the host.
pub fn request_of(args: &[Value]) -> Result<CodeStoreRequest, Error> {
    let req = args.first().ok_or_else(|| rt_error("runtime", "CodeStore.serve needs a Request"))?;
    let store = store_of(args.get(1));
    let mut path = text(args.get(2));
    if !path.starts_with('/') {
        return Err(rt_error("runtime", format!("CodeStore.serve's path is the rest of the URL below the store, starting with /, not {path:?}")));
    }
    let query = pairs(req.field("query"));
    if !query.is_empty() {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &query {
            q.append_pair(k, v);
        }
        path = format!("{path}?{}", q.finish());
    }
    let caller = match args.get(3) {
        Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().map(|c| {
            let envs = texts(c.field("envs"));
            let by = text(c.field("by"));
            let token = text(c.field("token"));
            CodeStoreCaller {
                principal: text(c.field("principal")),
                scopes: texts(c.field("scopes")),
                envs: (!envs.is_empty()).then_some(envs),
                by: (!by.is_empty()).then_some(by),
                token: (!token.is_empty()).then_some(token),
            }
        }),
        _ => None,
    };
    // The bytes as sent, if the request still has the body the server read: its text is those
    // bytes made text (in NFC, as every Text is). A program that changed the body sends its text.
    let body = text(req.field("body"));
    let body = match req.field(RAW_BODY) {
        Some(Value::Bytes(b)) if Value::text(String::from_utf8_lossy(b)).as_str() == Some(body.as_str()) => b.to_vec(),
        _ => body.into_bytes(),
    };
    let client_ip = text(req.field("clientIp"));
    Ok(CodeStoreRequest { method: text(req.field("method")), path, headers: pairs(req.field("headers")), body, store, caller, client_ip })
}

/// Wait for the host. It keeps the stores it has open for every request, so what it takes isn't
/// the memory of the one that asks.
pub fn wait<T: 'static>(answer: BoxFuture<'static, T>) -> T {
    co_await(memory::apart(answer))
}

/// The host's answer as a Response value: its body inline when it is whole, else kept in `streams`.
pub async fn response_of(res: hyper::Response<Body>, streams: &Streams) -> Value {
    use http_body_util::BodyExt;
    use hyper::body::Body as _;
    let status = res.status().as_u16() as i64;
    let mut headers: Vec<(String, String)> = vec![];
    for (k, v) in res.headers() {
        headers.push((k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).to_string()));
    }
    let hs: Vec<(&str, String)> = headers.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let body = res.into_body();
    match body.size_hint().exact() {
        Some(n) if n <= MAX_WHOLE => {
            let bytes = body.collect().await.map(|c| c.to_bytes()).unwrap_or_default();
            memory::adopt(bytes.len());
            match std::str::from_utf8(&bytes) {
                Ok(t) => shadow_runtime::http::resp(status, hs, t, vec![(PASSED_ON, Value::Bool(true))]),
                // Not text (a pack, a dictionary): it can't be a Text body, so it goes out as it is.
                Err(_) => {
                    let id = streams.keep(crate::server::full(bytes));
                    shadow_runtime::http::resp(status, hs, "", vec![("passthrough", Value::text(id)), (PASSED_ON, Value::Bool(true))])
                }
            }
        }
        _ => {
            let id = streams.keep(body.map_err(|e| match e {}).boxed());
            shadow_runtime::http::resp(status, hs, "", vec![("passthrough", Value::text(id)), (PASSED_ON, Value::Bool(true))])
        }
    }
}

/// `CodeStore.drop`'s answer: Ok(objects deleted) or Err(why).
pub fn dropped(r: Result<i64, String>) -> Value {
    match r {
        Ok(n) => Value::ctor("Ok", vec![Value::Int(n)]),
        Err(e) => Value::ctor("Err", vec![Value::text(e)]),
    }
}

/// `CodeStore.create`'s answer: Ok(setup token) or Err(why).
pub fn created(r: Result<String, String>) -> Value {
    match r {
        Ok(t) => Value::ctor("Ok", vec![Value::text(t)]),
        Err(e) => Value::ctor("Err", vec![Value::text(e)]),
    }
}
