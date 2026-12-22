//! A store behind a Hub: the same
//! primitives over HTTP(S) with a bearer token. Environment changes go to the Hub
//! as single calls (`env_call`), so the Hub builds evidence next to the bucket.
//!
//! A Hub that offers packs says so in `/v1/info` (`packs`, see "Hub pack endpoints" in
//! docs/storage.md). Then this store reads as a format 2 store to the PackedStore over it:
//! `meta/format` is 2, `packs/index` and `packs/<name>` come from the pack endpoints, and
//! `put_pack` sends a pack the Hub checks, stores and indexes. A Hub that says nothing gets
//! exactly the calls it always got.

use crate::packed::{FORMAT, FORMAT_KEY, INDEX_KEY};
use crate::{ObjectStore, PackAccepted, PackSupport, Result, StoreError, StoreInfo};
use async_trait::async_trait;
use serde_json::{Value, json};
use shadow_core::StoredObject;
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

/// The header a server says what it serves in, whenever it reads its environment's record: JSON
/// with the `host` it runs on, the version (`ns`) and the number (`seq`) of the record that has it,
/// `at` which address, whether its rows are `shared` with other servers, the `newest` record it has
/// read, and why it `stays` without that one.
pub const SERVING: &str = "x-shadow-serving";

/// Percent-encode like JavaScript's encodeURIComponent.
pub fn encode_component(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn enc_key(key: &str) -> String {
    key.split('/').map(encode_component).collect::<Vec<_>>().join("/")
}

fn error_message(text: &str) -> String {
    serde_json::from_str::<Value>(text)
        .ok()
        .and_then(|j| j.pointer("/error/message").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| text.to_string())
}

/// What a Hub said when it refused an environment change: its error code, message and detail.
#[derive(Debug, Clone)]
pub struct HubError {
    pub code: String,
    pub message: String,
    pub detail: serde_json::Map<String, Value>,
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
        let client = reqwest::Client::builder().build().map_err(|e| StoreError::Config(e.to_string()))?;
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

    async fn req(&self, method: reqwest::Method, path: &str, body: Option<Vec<u8>>, headers: &[(&str, String)]) -> Result<reqwest::Response> {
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
                    return Err(StoreError::Store(format!("{} {path}: {e}", method)));
                }
            };
            let status = r.status().as_u16();
            // Over the store's request rate (a Hub's limits): wait as long as it asks, a few times,
            // so a long install or publish slows down instead of failing halfway.
            if status == 429 && slowed < 6 {
                let wait: f64 = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(1.0);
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
                let wait: f64 = r.headers().get("retry-after").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0.0);
                if status == 503 && wait > 0.0 && wait <= 2.0 {
                    tokio::time::sleep(Duration::from_secs_f64(wait)).await;
                    continue;
                }
            }
            break r;
        };
        if let Some(m) = r.headers().get("shadow-machine").and_then(|v| v.to_str().ok())
            && !m.is_empty()
            && m.len() <= 64
            && m.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
        {
            *self.machine.lock().unwrap() = Some(m.to_string());
        }
        let status = r.status().as_u16();
        if status == 401 || status == 403 {
            let t = r.text().await.unwrap_or_default();
            let msg = error_message(&t);
            return Err(if status == 401 { StoreError::Auth(msg) } else { StoreError::Guard(msg) });
        }
        Ok(r)
    }

    async fn text(r: reqwest::Response) -> String {
        r.text().await.unwrap_or_default()
    }

    /// `/v1/info` as the Hub answered it first.
    async fn info(&self) -> Result<&Value> {
        self.info
            .get_or_try_init(|| async {
                let r = self.req(reqwest::Method::GET, "/v1/info", None, &[]).await?;
                Ok::<Value, StoreError>(serde_json::from_str(&Self::text(r).await).unwrap_or(Value::Null))
            })
            .await
    }

    /// `GET /v1/packs/index`, conditional on the copy read last.
    async fn pack_index(&self) -> Result<Option<StoredObject>> {
        let last = self.index.lock().unwrap().clone();
        let cond: Vec<(&str, String)> = last.iter().map(|l| ("if-none-match", format!("\"{}\"", l.etag))).collect();
        let r = self.req(reqwest::Method::GET, "/v1/packs/index", None, &cond).await?;
        let status = r.status().as_u16();
        match status {
            304 if last.is_some() => Ok(last),
            404 => Ok(None),
            200..300 => {
                let etag = r.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or("").replace('"', "");
                let o = StoredObject { body: Self::text(r).await, etag };
                *self.index.lock().unwrap() = Some(o.clone());
                Ok(Some(o))
            }
            _ => Err(StoreError::Store(format!("GET {INDEX_KEY}: HTTP {status} {}", error_message(&Self::text(r).await)))),
        }
    }

    /// Have the Hub change an environment. Err(Ok(HubError)) when the Hub refused with a code.
    pub async fn env_call(&self, env: &str, op: &str, body: &Value) -> std::result::Result<Value, std::result::Result<HubError, StoreError>> {
        self.post_json(&format!("/v1/envs/{}/{op}", encode_component(env)), body, &format!("{op} {env}")).await
    }

    /// POST a JSON body to one of the Hub's calls (`path` from /v1/), and read its answer.
    pub async fn post_json(&self, path: &str, body: &Value, what: &str) -> std::result::Result<Value, std::result::Result<HubError, StoreError>> {
        self.json(reqwest::Method::POST, path, Some(body), what).await
    }

    /// GET one of the Hub's calls (`path` from /v1/, with its query), and read its answer.
    pub async fn get_json(&self, path: &str) -> std::result::Result<Value, std::result::Result<HubError, StoreError>> {
        self.json(reqwest::Method::GET, path, None, path).await
    }

    async fn json(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&Value>,
        what: &str,
    ) -> std::result::Result<Value, std::result::Result<HubError, StoreError>> {
        let headers: Vec<(&str, String)> = body.iter().map(|_| ("content-type", "application/json".into())).collect();
        let r = self.req(method, path, body.map(|b| b.to_string().into_bytes()), &headers).await.map_err(Err)?;
        let status = r.status();
        let t = Self::text(r).await;
        let j: Option<Value> = serde_json::from_str(&t).ok();
        if !status.is_success() {
            let e = j.as_ref().and_then(|j| j.get("error"));
            return Err(Ok(HubError {
                code: e.and_then(|e| e.get("code")).and_then(Value::as_str).unwrap_or("store").to_string(),
                message: e
                    .and_then(|e| e.get("message"))
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("{what}: HTTP {} {t}", status.as_u16())),
                detail: e.and_then(|e| e.get("detail")).and_then(Value::as_object).cloned().unwrap_or_default(),
            }));
        }
        Ok(j.unwrap_or(Value::Null))
    }

    async fn link(&self, body: Value) -> Result<String> {
        let r = self.req(reqwest::Method::POST, "/v1/link", Some(body.to_string().into_bytes()), &[("content-type", "application/json".into())]).await?;
        let status = r.status().as_u16();
        let t = Self::text(r).await;
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("could not get a link: HTTP {status} {t}")));
        }
        serde_json::from_str::<Value>(&t)
            .ok()
            .and_then(|j| j.get("url").and_then(Value::as_str).map(str::to_string))
            .ok_or_else(|| StoreError::Store("the Hub sent no link".into()))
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
        let status = r.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("GET {key}: HTTP {status}")));
        }
        let etag = r.headers().get("etag").and_then(|v| v.to_str().ok()).unwrap_or("").replace('"', "");
        Ok(Some(StoredObject { body: Self::text(r).await, etag }))
    }

    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        let r = self.req(reqwest::Method::PUT, &format!("/v1/o/{}", enc_key(key)), Some(body.as_bytes().to_vec()), &[("if-none-match", "*".into())]).await?;
        let status = r.status().as_u16();
        if status == 412 {
            return Ok(false);
        }
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("PUT {key}: HTTP {status} {}", Self::text(r).await)));
        }
        Ok(true)
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        let cond = match etag {
            None => ("if-none-match", "*".to_string()),
            Some(e) => ("if-match", format!("\"{e}\"")),
        };
        let r = self.req(reqwest::Method::PUT, &format!("/v1/o/{}", enc_key(key)), Some(body.as_bytes().to_vec()), &[cond]).await?;
        let status = r.status().as_u16();
        if status == 412 {
            return Ok(None);
        }
        let t = Self::text(r).await;
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("PUT {key}: HTTP {status} {t}")));
        }
        Ok(serde_json::from_str::<Value>(&t).ok().and_then(|j| j.get("etag").and_then(Value::as_str).map(str::to_string)))
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let r = self.req(reqwest::Method::GET, &format!("/v1/list?prefix={}", encode_component(prefix)), None, &[]).await?;
        let status = r.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("LIST {prefix}: HTTP {status}")));
        }
        serde_json::from_str(&Self::text(r).await).map_err(|e| StoreError::Store(format!("LIST {prefix}: {e}")))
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
        let status = r.status().as_u16();
        if status == 404 {
            return Ok(None);
        }
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("GET {key}: HTTP {status}")));
        }
        let b = r.bytes().await.map_err(|e| StoreError::Store(format!("GET {key}: {e}")))?;
        Ok(Some(b.to_vec()))
    }

    async fn pack_support(&self) -> Result<Option<PackSupport>> {
        let p = self.info().await?.get("packs").cloned().and_then(|p| serde_json::from_value::<PackSupport>(p).ok());
        Ok(p.filter(|p| p.v == 1))
    }

    /// `POST /v1/packs`: the Hub checks the pack, stores it and lists it in its index.
    async fn put_pack(&self, pack: &[u8]) -> Result<PackAccepted> {
        let r = self.req(reqwest::Method::POST, "/v1/packs", Some(pack.to_vec()), &[("content-type", "application/octet-stream".into())]).await?;
        let status = r.status().as_u16();
        let t = Self::text(r).await;
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("pack upload: HTTP {status} {}", error_message(&t))));
        }
        serde_json::from_str(&t).map_err(|e| StoreError::Store(format!("pack upload: bad answer ({e})")))
    }

    async fn describe(&self) -> Result<StoreInfo> {
        let r = self.req(reqwest::Method::GET, "/v1/info", None, &[]).await?;
        let j: Value = serde_json::from_str(&Self::text(r).await).unwrap_or(Value::Null);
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
            let status = r.status().as_u16();
            let t = Self::text(r).await;
            if !(200..300).contains(&status) {
                return Err(StoreError::Store(format!("batch write: HTTP {status} {}", error_message(&t))));
            }
            let written = serde_json::from_str::<Value>(&t)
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
        let status = r.status().as_u16();
        if status == 404 {
            return Ok(false);
        }
        if !(200..300).contains(&status) {
            return Err(StoreError::Store(format!("DELETE {key}: HTTP {status} {}", Self::text(r).await)));
        }
        Ok(true)
    }
}
