//! A store behind a Hub: the same
//! primitives over HTTP(S) with a bearer token. Environment changes go to the Hub
//! as single calls (`env_call`), so the Hub builds evidence next to the bucket.
//!
//! A Hub that offers packs says so in `/v1/info` (`packs`, see "Hub pack endpoints" in
//! docs/storage.md). Then this store reads as a format 2 store to the PackedStore over it:
//! `meta/format` is 2, `packs/index` and `packs/<name>` come from the pack endpoints, and
//! `put_pack` sends a pack the Hub checks, stores and indexes. A Hub that says nothing gets
//! exactly the calls it always got.
//!
//! An answer counts once it is there to its end. One that broke off, as when the Hub's machine is
//! replaced while it answers, is no answer: what an object is taken to hold may be kept for good.

pub use crate::encode_component;
use crate::packed::{FORMAT, FORMAT_KEY, INDEX_KEY};
use crate::{ObjectStore, PackAccepted, PackSupport, Result, StoreError, StoreInfo};
use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};
use shadow_core::StoredObject;
use shadow_core::error::Help;
use std::sync::Mutex;
use std::time::Duration;

pub struct HttpStore {
    pub url: String,
    token: Option<String>,
    client: reqwest::Client,
    /// The Hub machine that answered last (Shadow Hub on several machines): asked for first, so
    /// requests needn't be sent on with fly-replay, which can't carry bodies over 1 MB. Only a
    /// preference: when that machine is gone (a deploy that recreated it), any other may answer.
    machine: Mutex<Option<String>>,
    /// `/v1/info`, read once.
    info: tokio::sync::OnceCell<Value>,
    /// The pack index last read, for a conditional read next time.
    index: Mutex<Option<StoredObject>>,
    /// What a server says of itself (see `say`).
    says: std::sync::OnceLock<Says>,
}

type Says = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// How long it may take until a Hub takes a call.
const CONNECTS: Duration = Duration::from_secs(10);

/// The header a server says what it serves in, whenever it reads its environment's record: JSON
/// with the `host` it runs on, the version (`ns`) and the number (`seq`) of the record that has it,
/// `at` which address, whether its rows are `shared` with other servers, the `newest` record it has
/// read, and why it `stays` without that one.
pub const SERVING: &str = "x-shadow-serving";

fn enc_key(key: &str) -> String {
    key.split('/').map(encode_component).collect::<Vec<_>>().join("/")
}

/// How the text of a failed answer begins: enough to say what went wrong, where a proxy sent a
/// whole page.
pub(crate) fn begins(text: &str) -> &str {
    text.char_indices().nth(200).map_or(text, |(end, _)| &text[..end])
}

fn error_message(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|j| j.pointer("/error/message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| begins(text).to_string())
}

/// The host of an address, as a person knows it: `hub.example.com`, `localhost:8080`.
pub fn host_of(url: &str) -> String {
    let at = url::Url::parse(url).ok().and_then(|u| Some((u.host_str()?.to_string(), u.port())));
    match at {
        Some((host, Some(port))) => format!("{host}:{port}"),
        Some((host, None)) => host,
        None => url.into(),
    }
}

/// Why a call to `url` got no answer, for the person who waits for it.
pub fn no_answer(url: &str, e: &reqwest::Error) -> String {
    let mut why: &(dyn std::error::Error + 'static) = e;
    let mut unknown = false;
    while let Some(next) = why.source() {
        why = next;
        unknown |= why.to_string().starts_with("dns error");
    }
    let refused = why.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::ConnectionRefused);
    let why = if e.is_timeout() {
        "it took too long to answer".into()
    } else if unknown {
        "this computer is offline, or there is no such address".into()
    } else if refused {
        "nothing answers there".into()
    } else {
        why.to_string()
    };
    format!("can't reach {}: {why}", host_of(url))
}

/// What a Hub said when it refused something: its error code, message and detail, and what helps.
#[derive(Debug, Clone)]
pub struct HubError {
    pub code: String,
    pub message: String,
    pub detail: serde_json::Map<String, Value>,
    /// An older Hub says none.
    pub help: Vec<Help>,
}

/// Why a call to a Hub came to nothing: what the Hub said, or that there was no answer.
pub type Refused = std::result::Result<Box<HubError>, StoreError>;

/// What a Hub answered.
struct Answer {
    status: u16,
    headers: reqwest::header::HeaderMap,
    /// An error: it broke off, and only the status is known.
    body: Result<Vec<u8>>,
    /// The call was sent more than once, so one before this may have done it already.
    again: bool,
}

impl Answer {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }

    fn retry_after(&self) -> Option<f64> {
        self.header("retry-after").and_then(|v| v.parse().ok())
    }

    /// Whether a Hub wrote it, and not what stands before one that is away or starts again.
    fn is_a_hubs(&self) -> bool {
        let said = self.body.as_ref().ok().and_then(|b| serde_json::from_slice::<Value>(b).ok());
        said.is_some_and(|j| j.get("error").is_some())
    }

    /// The object that a read got.
    fn object(self) -> Result<StoredObject> {
        let etag = self.header("etag").unwrap_or("").replace('"', "");
        Ok(StoredObject { body: self.text()?, etag })
    }

    fn text(self) -> Result<String> {
        Ok(String::from_utf8(self.body?).unwrap_or_else(|e| String::from_utf8_lossy(e.as_bytes()).into_owned()))
    }

    /// The answer to `what`, or an error with what the Hub said went wrong.
    fn done(self, what: &str) -> Result<Answer> {
        if self.ok() {
            return Ok(self);
        }
        let status = self.status;
        let said = error_message(&self.text().unwrap_or_default());
        Err(StoreError::Store(format!("{what}: HTTP {status} {said}").trim_end().to_string()))
    }
}

impl HttpStore {
    /// Refuses plain HTTP except to loopback and Fly's private network (WireGuard), unless
    /// SHADOW_ALLOW_HTTP=1.
    pub fn new(url: &str, token: Option<String>, allow_http: bool) -> Result<HttpStore> {
        let u = url::Url::parse(url).map_err(|e| StoreError::Config(format!("not a store address: {url} ({e})")))?;
        let host = u.host_str().unwrap_or("").trim_start_matches('[').trim_end_matches(']').to_string();
        let loopback = ["localhost", "127.0.0.1", "::1"].contains(&host.as_str());
        let private_net = host.ends_with(".internal") || host.ends_with(".flycast");
        if u.scheme() == "http" && !loopback && !private_net && !allow_http {
            let shown = match u.port() {
                Some(p) => format!("{host}:{p}"),
                None => host.clone(),
            };
            return Err(StoreError::Config(format!(
                "refusing to send store traffic and tokens over plain HTTP to {shown}; use https (or set SHADOW_ALLOW_HTTP=1 on a trusted network)"
            )));
        }
        if u.scheme() != "http" && u.scheme() != "https" {
            return Err(StoreError::Config(format!("not a store address: {url}")));
        }
        let client = reqwest::Client::builder().connect_timeout(CONNECTS).build().map_err(|e| StoreError::Config(e.to_string()))?;
        Ok(HttpStore {
            url: url.trim_end_matches('/').to_string(),
            token,
            client,
            machine: Mutex::new(None),
            info: tokio::sync::OnceCell::new(),
            index: Mutex::new(None),
            says: Default::default(),
        })
    }

    /// Say this in `SERVING` with every read of an environment's record from now on.
    pub fn say(&self, what: impl Fn() -> Option<String> + Send + Sync + 'static) {
        let _ = self.says.set(Box::new(what));
    }

    fn with_headers(&self, mut b: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if let Some(t) = &self.token {
            b = b.header("authorization", format!("Bearer {t}"));
        }
        if let Some(m) = self.machine.lock().unwrap().clone() {
            b = b.header("fly-prefer-instance-id", m);
        }
        b
    }

    /// Send a call and read its answer. A read whose answer breaks off is sent again.
    async fn req(&self, method: reqwest::Method, path: &str, body: Option<Vec<u8>>, headers: &[(&str, String)]) -> Result<Answer> {
        let mut attempt = 0;
        let mut slowed = 0;
        let r = loop {
            let mut b = self.with_headers(self.client.request(method.clone(), format!("{}{path}", self.url)));
            for (k, v) in headers {
                b = b.header(*k, v);
            }
            if let Some(body) = &body {
                b = b.body(body.clone());
            }
            let r = match b.send().await {
                Ok(r) => r,
                Err(e) => {
                    // The machine asked for may be failing: forget it and let Fly choose.
                    if attempt < 1 && self.machine.lock().unwrap().take().is_some() {
                        attempt += 1;
                        continue;
                    }
                    return Err(StoreError::Store(no_answer(&self.url, &e)));
                }
            };
            let (status, headers) = (r.status().as_u16(), r.headers().clone());
            let body = r.bytes().await.map(Vec::from).map_err(|e| StoreError::Store(format!("{method} {path}: the answer broke off: {e}")));
            if body.is_err() && method == reqwest::Method::GET && attempt < 3 {
                attempt += 1;
                self.machine.lock().unwrap().take();
                continue;
            }
            let r = Answer { status, headers, body, again: attempt > 0 };
            // Over the store's request rate (a Hub's limits): wait as long as it asks, a few times,
            // so a long install or publish slows down instead of failing halfway.
            if status == 429 && slowed < 6 {
                let wait = r.retry_after().unwrap_or(1.0);
                if wait <= 10.0 {
                    slowed += 1;
                    tokio::time::sleep(Duration::from_secs_f64(wait.max(0.2))).await;
                    continue;
                }
            }
            if (status == 502 || status == 503) && attempt < 3 {
                attempt += 1;
                if status == 502 && self.machine.lock().unwrap().take().is_some() {
                    continue;
                }
                let wait = r.retry_after().unwrap_or(0.0);
                if status == 503 && wait > 0.0 && wait <= 2.0 {
                    tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                    continue;
                }
            }
            break r;
        };
        if let Some(m) = r.header("shadow-machine")
            && !m.is_empty()
            && m.len() <= 64
            && m.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            *self.machine.lock().unwrap() = Some(m.to_string());
        }
        if matches!(r.status, 502..=504) && !r.is_a_hubs() {
            return Err(StoreError::Store(format!("{} isn't up right now (HTTP {}), try again in a moment", host_of(&self.url), r.status)));
        }
        if r.status == 401 || r.status == 403 {
            let refused = if r.status == 401 { StoreError::Auth } else { StoreError::Guard };
            return Err(refused(error_message(&r.text().unwrap_or_default())));
        }
        Ok(r)
    }

    /// `/v1/info` as the Hub answers it now.
    async fn ask_info(&self) -> Result<Value> {
        let r = self.req(reqwest::Method::GET, "/v1/info", None, &[]).await?.done("GET /v1/info")?;
        serde_json::from_str(&r.text()?).map_err(|e| StoreError::Store(format!("GET /v1/info: not the answer of a Hub ({e})")))
    }

    /// `/v1/info` as the Hub answered it first.
    async fn info(&self) -> Result<&Value> {
        self.info.get_or_try_init(|| self.ask_info()).await
    }

    /// `GET /v1/packs/index`, conditional on the copy read last. A Hub from before the lists
    /// takes no notice of the version, and has none.
    async fn pack_index(&self) -> Result<Option<StoredObject>> {
        let last = self.index.lock().unwrap().clone();
        let cond: Vec<(&str, String)> = last.iter().map(|l| ("if-none-match", format!("\"{}\"", l.etag))).collect();
        let r = self.req(reqwest::Method::GET, &format!("/v1/packs/index?v={}", crate::index::VERSION), None, &cond).await?;
        match r.status {
            304 if last.is_some() => Ok(last),
            404 => Ok(None),
            _ => {
                let o = r.done(&format!("GET {INDEX_KEY}"))?.object()?;
                *self.index.lock().unwrap() = Some(o.clone());
                Ok(Some(o))
            }
        }
    }

    /// A conditional write. Returns the new tag, or None when the condition failed.
    async fn write(&self, key: &str, body: &str, cond: (&str, String)) -> Result<Option<String>> {
        let r = self.req(reqwest::Method::PUT, &format!("/v1/o/{}", enc_key(key)), Some(body.as_bytes().to_vec()), &[cond]).await?;
        if r.status == 412 {
            // Sent twice, the first may have gone in, and its answer got lost.
            return if r.again { self.tag_if_it_holds(key, body).await } else { Ok(None) };
        }
        let r = r.done(&format!("PUT {key}"))?;
        let tag = r.text().ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).and_then(|j| j.get("etag").and_then(Value::as_str).map(str::to_string));
        match tag {
            Some(tag) => Ok(Some(tag)),
            // It is written. If something else stands there by now, no tag is right for the next write.
            None => Ok(Some(self.tag_if_it_holds(key, body).await?.unwrap_or_default())),
        }
    }

    async fn tag_if_it_holds(&self, key: &str, body: &str) -> Result<Option<String>> {
        Ok(self.get(key).await?.filter(|now| now.body == body).map(|now| now.etag))
    }

    /// Have the Hub change an environment. Err(Ok(..)) when the Hub refused with a code.
    pub async fn env_call(&self, env: &str, op: &str, body: &Value) -> std::result::Result<Value, Refused> {
        self.post_json(&format!("/v1/envs/{}/{op}", encode_component(env)), body, &format!("{op} {env}")).await
    }

    /// POST a JSON body to one of the Hub's calls (`path` from /v1/), and read its answer.
    pub async fn post_json(&self, path: &str, body: &Value, what: &str) -> std::result::Result<Value, Refused> {
        self.json(reqwest::Method::POST, path, Some(body), what).await
    }

    /// GET one of the Hub's calls (`path` from /v1/, with its query), and read its answer.
    pub async fn get_json(&self, path: &str) -> std::result::Result<Value, Refused> {
        self.json(reqwest::Method::GET, path, None, path).await
    }

    async fn json(&self, method: reqwest::Method, path: &str, body: Option<&Value>, what: &str) -> std::result::Result<Value, Refused> {
        let headers: Vec<(&str, String)> = body.iter().map(|_| ("content-type", "application/json".into())).collect();
        let r = self.req(method, path, body.map(|b| b.to_string().into_bytes()), &headers).await.map_err(Err)?;
        let (status, ok) = (r.status, r.ok());
        let t = r.text().map_err(Err)?;
        let j: Option<Value> = serde_json::from_str(&t).ok();
        if !ok {
            let e = j.as_ref().and_then(|j| j.get("error"));
            return Err(Ok(Box::new(HubError {
                code: e.and_then(|e| e.get("code")).and_then(Value::as_str).unwrap_or("store").to_string(),
                message: e
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{what}: HTTP {status} {}", begins(&t))),
                detail: e.and_then(|e| e.get("detail")).and_then(Value::as_object).cloned().unwrap_or_default(),
                help: e.and_then(|e| Vec::deserialize(e.get("help")?).ok()).unwrap_or_default(),
            })));
        }
        Ok(j.unwrap_or(Value::Null))
    }

    async fn link(&self, body: Value) -> Result<String> {
        let r = self.req(reqwest::Method::POST, "/v1/link", Some(body.to_string().into_bytes()), &[("content-type", "application/json".into())]).await?;
        serde_json::from_str::<Value>(&r.done("could not get a link")?.text()?)
            .ok()
            .and_then(|j| j.get("url").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| StoreError::Store("the Hub sent no link".into()))
    }

    /// A page of the project on the Hub, such as `/requests/7`. None if this is no project on one.
    pub fn page(&self, path: &str) -> Option<String> {
        let (hub, project) = self.url.split_once("/p/")?;
        Some(format!("{hub}/{}{path}", project.trim_end_matches('/')))
    }

    /// A link a human opens to approve a request.
    pub async fn approval_link(&self, env: &str, id: &str) -> Result<String> {
        self.link(json!({ "kind": "approve", "env": env, "id": id })).await
    }

    /// A link a human opens to approve merge request `n` with a passkey.
    pub async fn merge_approval_link(&self, n: u64) -> Result<String> {
        self.link(json!({ "kind": "merge", "n": n })).await
    }

    /// A link a human opens to approve a pending trust change (`pendingtrust/<id>`) with a passkey.
    pub async fn trust_approval_link(&self, id: &str) -> Result<String> {
        self.link(json!({ "kind": "trust", "id": id })).await
    }

    /// A link where a human adds a passkey for `principal` ("root" sets up the trust root).
    pub async fn enroll_link(&self, principal: &str, root: bool) -> Result<String> {
        self.link(json!({ "kind": if root { "setup" } else { "enroll" }, "principal": principal })).await
    }

    /// Follow writes to an environment's pointer and event topics (GET /v1/watch, server-sent
    /// events). Reconnects by itself, backing off up to 10 s; `on_open` runs on every
    /// (re)connect, since writes made while disconnected were not seen. Stops when the
    /// returned handle is dropped or aborted.
    pub fn watch(
        self: &std::sync::Arc<Self>,
        env: &str,
        on_key: impl Fn(&str) + Send + Sync + 'static,
        on_open: impl Fn() + Send + Sync + 'static,
    ) -> tokio::task::JoinHandle<()> {
        let me = self.clone();
        let url = format!("{}/v1/watch?env={}", self.url, encode_component(env));
        tokio::spawn(async move {
            let mut wait = 500u64;
            loop {
                let mut b = me.client.get(&url);
                if let Some(t) = &me.token {
                    b = b.header("authorization", format!("Bearer {t}"));
                }
                if let Ok(mut r) = b.send().await
                    && r.status().is_success()
                {
                    wait = 500;
                    on_open();
                    let mut buf = String::new();
                    while let Ok(Some(chunk)) = r.chunk().await {
                        buf.push_str(&String::from_utf8_lossy(&chunk));
                        while let Some(i) = buf.find("\n\n") {
                            let block: String = buf.drain(..i + 2).collect();
                            for line in block.lines() {
                                if let Some(data) = line.strip_prefix("data: ")
                                    && let Some(k) = serde_json::from_str::<Value>(data).ok().and_then(|j| {
                                        j.get("key").map(|k| match k {
                                            Value::String(s) => s.clone(),
                                            other => other.to_string(),
                                        })
                                    })
                                {
                                    on_key(&k);
                                }
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_millis(wait)).await;
                wait = (wait * 2).min(10_000);
            }
        })
    }
}

#[async_trait]
impl ObjectStore for HttpStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        // The Hub's format is what it offers, and its index comes from the pack endpoints.
        if key == FORMAT_KEY {
            return Ok(self.pack_support().await?.map(|_| {
                let body = format!("{FORMAT}\n");
                StoredObject { etag: shadow_core::etag_of(&body), body }
            }));
        }
        if key == INDEX_KEY {
            return if self.pack_support().await?.is_some() { self.pack_index().await } else { Ok(None) };
        }
        let says = self.says.get().filter(|_| key.starts_with("refs/env/")).and_then(|f| f());
        let says: Vec<_> = says.into_iter().map(|s| (SERVING, s)).collect();
        let r = self.req(reqwest::Method::GET, &format!("/v1/o/{}", enc_key(key)), None, &says).await?;
        if r.status == 404 {
            return Ok(None);
        }
        Ok(Some(r.done(&format!("GET {key}"))?.object()?))
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        Ok(self.write(key, body, ("if-none-match", "*".into())).await?.is_some())
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        let cond = match etag {
            None => ("if-none-match", "*".to_string()),
            Some(e) => ("if-match", format!("\"{e}\"")),
        };
        self.write(key, body, cond).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let r = self.req(reqwest::Method::GET, &format!("/v1/list?prefix={}", encode_component(prefix)), None, &[]).await?;
        let r = r.done(&format!("LIST {prefix}"))?;
        let mut keys: Vec<String> = serde_json::from_str(&r.text()?).map_err(|e| StoreError::Store(format!("LIST {prefix}: {e}")))?;
        // Whoever asks goes on with what comes after the prefix.
        keys.retain(|k| k.starts_with(prefix));
        Ok(keys)
    }

    /// Packs and dictionaries, from the pack endpoints of a Hub that offers them.
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        let path = match crate::cache::content_named(key) {
            Some(name) if self.pack_support().await?.is_some() => match key.split_once('/').map(|(d, _)| d) {
                Some("packs") => format!("/v1/packs/{name}"),
                _ => format!("/v1/dicts/{name}"),
            },
            _ => return Err(StoreError::Store(format!("{key}: this Hub serves only text objects"))),
        };
        let r = self.req(reqwest::Method::GET, &path, None, &[]).await?;
        if r.status == 404 {
            return Ok(None);
        }
        Ok(Some(r.done(&format!("GET {key}"))?.body?))
    }

    async fn pack_support(&self) -> Result<Option<PackSupport>> {
        let p = self.info().await?.get("packs").cloned().and_then(|p| serde_json::from_value::<PackSupport>(p).ok());
        Ok(p.filter(|p| p.v == 1))
    }

    /// `POST /v1/packs`: the Hub checks the pack, stores it and lists it in its index.
    async fn put_pack(&self, pack: &[u8]) -> Result<PackAccepted> {
        let r = self.req(reqwest::Method::POST, "/v1/packs", Some(pack.to_vec()), &[("content-type", "application/octet-stream".into())]).await?;
        serde_json::from_str(&r.done("pack upload")?.text()?).map_err(|e| StoreError::Store(format!("pack upload: bad answer ({e})")))
    }

    async fn describe(&self) -> Result<StoreInfo> {
        let j = self.ask_info().await?;
        let _ = self.info.set(j.clone());
        let s = |k: &str| j.get(k).and_then(Value::as_str).map(str::to_string);
        Ok(StoreInfo {
            guarded: j.get("guarded").and_then(Value::as_bool).unwrap_or(false),
            trust_root: s("trustRoot"),
            url: Some(self.url.clone()),
            hub_key: s("hubKey"),
            next_hub_key: s("nextHubKey"),
        })
    }

    /// Create-only writes in as few calls as fit: under 512 KiB and 1000 objects a call, so a
    /// Hub on several machines can always send one on.
    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        let mut out = Vec::with_capacity(items.len());
        let mut i = 0;
        while i < items.len() {
            let mut chunk = vec![];
            let mut size = 0usize;
            while i < items.len() && chunk.len() < 1000 && (chunk.is_empty() || size + items[i].1.encode_utf16().count() < 512 * 1024) {
                size += items[i].1.encode_utf16().count() + items[i].0.encode_utf16().count();
                chunk.push(json!({ "key": items[i].0, "body": items[i].1 }));
                i += 1;
            }
            let r = self
                .req(
                    reqwest::Method::POST,
                    "/v1/batch",
                    Some(json!({ "puts": chunk }).to_string().into_bytes()),
                    &[("content-type", "application/json".into())],
                )
                .await?;
            let written = serde_json::from_str::<Value>(&r.done("batch write")?.text()?)
                .ok()
                .and_then(|j| j.get("written").and_then(Value::as_array).cloned())
                .ok_or_else(|| StoreError::Store("batch write: bad answer".into()))?;
            out.extend(written.iter().map(|w| w.as_bool().unwrap_or(false)));
        }
        Ok(out)
    }

    /// Garbage collection only; the Hub allows it for app data and write or admin tokens.
    async fn delete(&self, key: &str) -> Result<bool> {
        let r = self.req(reqwest::Method::DELETE, &format!("/v1/o/{}", enc_key(key)), None, &[]).await?;
        if r.status == 404 {
            return Ok(false);
        }
        r.done(&format!("DELETE {key}"))?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_project_on_a_hub_has_pages() {
        let page = |url: &str| HttpStore::new(url, None, false).unwrap().page("/requests/7");
        assert_eq!(page("https://hub.example/p/ada/notes/").as_deref(), Some("https://hub.example/ada/notes/requests/7"));
        assert_eq!(page("https://store.example"), None);
    }
}
