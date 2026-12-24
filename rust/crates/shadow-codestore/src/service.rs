//! One project's service: its store, guard, environments, tokens and passkey pages.

use crate::behind::{Behind, whole};
use crate::coherent::{CoherentOptions, CoherentStore, UNAVAILABLE};
use crate::guard::{GuardOptions, GuardedStore};
use crate::releaseview::{RegistryOf, is_pending};
use crate::routed::RoutedStore;
use crate::servers::Servers;
use bytes::Bytes;
use futures::StreamExt;
use http_body_util::{BodyExt, Full, Limited, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response, StatusCode};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use shadow_codebase::{Codebase, Held};
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::hash::{hash_of, short_hash};
use shadow_core::text::counted;
use shadow_deploy::comments::{self, About, Comment, Verdict, is_machine};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, Review, SetConfig};
use shadow_deploy::gc::{GcOptions, collect_garbage};
use shadow_deploy::propose::not_waiting;
use shadow_deploy::records::Approval;
use shadow_deploy::renew::{as_of_now, same_change};
use shadow_deploy::requests;
use shadow_deploy::review::{format_review, screen};
use shadow_deploy::trust::change_id;
use shadow_deploy::util::{b64url, handle, iso_now, now_ms};
use shadow_deploy::webauthn::{Assertion, FLAG_UV, Registration, WebAuthnCredential, known_credential, parse_auth_data, verify_registration};
use shadow_deploy::{
    Keyring, NS_APPROVE, NS_MERGE, NS_TRUST, SignedEntry, TrustKey, TrustPolicy, adopt_next_hub_key, append_trust, approved_with, env_allows, load_hub_key,
    load_next_hub_key, webauthn_challenge,
};
use shadow_store::http::SERVING;
use shadow_store::packhost::{Limits as PackLimits, PackHost, reserved};
use shadow_store::recent::Share;
use shadow_store::room::{MOST, Place, Room, takes};
use shadow_store::{DirStore, ObjectStore, StoreError};
use std::collections::HashMap;
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

pub type Body = BoxBody<Bytes, Infallible>;
pub use shadow_core::log::Log;
pub(crate) type Fail = Box<ShadowError>;
pub(crate) type R<T> = std::result::Result<T, Fail>;

pub(crate) fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

pub(crate) fn store_fail(e: StoreError) -> Fail {
    match e {
        StoreError::Guard(m) => err("guard", m),
        StoreError::Auth(m) => err("auth", m),
        StoreError::Store(m) if m == UNAVAILABLE => err("unavailable", m),
        e => err("store", e.to_string()),
    }
}

// ---------- tokens ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct TokenRecord {
    pub id: String,
    pub hash: String,
    pub principal: String,
    pub scopes: Vec<String>,
    /// The environments this token may touch. Absent: all of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envs: Option<Vec<String>>,
    pub created: String,
    /// Who made the token: the person answerable for what it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
}

impl TokenRecord {
    /// The person answerable for a caller: whoever made its token, else the token's own principal.
    pub fn responsible(&self) -> &str {
        self.by.as_deref().unwrap_or(&self.principal)
    }
    pub(crate) fn has(&self, s: &str) -> bool {
        self.scopes.iter().any(|x| x == s)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerConfig {
    pub v: u8,
    pub trust_root: Option<String>,
    pub tokens: Vec<TokenRecord>,
    /// Secret for page links (HMAC). Never leaves the server.
    pub link_secret: String,
}

fn random_b64(n: usize) -> String {
    let b: Vec<u8> = (0..n).map(|_| rand::random::<u8>()).collect();
    b64url(&b)
}

pub fn server_config_path(dir: &Path) -> PathBuf {
    dir.join("server.json")
}

/// The settings of the store at `dir`, new ones if it has none yet. A file that can't be read is an
/// error: taken as none, the store would forget its tokens and who may approve changes to it.
fn load_server_config(dir: &Path) -> R<ServerConfig> {
    let file = server_config_path(dir);
    let damaged = |e: String| err("io", format!("could not read {}, which holds this store's tokens and trust root: {e}", file.display()));
    match std::fs::read_to_string(&file) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| damaged(e.to_string())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(ServerConfig { v: 1, trust_root: None, tokens: vec![], link_secret: random_b64(32) }),
        Err(e) => Err(damaged(e.to_string())),
    }
}

fn save_server_config(dir: &Path, c: &ServerConfig) -> R<()> {
    std::fs::create_dir_all(dir).map_err(|e| err("io", format!("could not make {}: {e}", dir.display())))?;
    shadow_deploy::keys::write_private(&server_config_path(dir), &serde_json::to_string_pretty(c).unwrap_or_default())
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

pub const SCOPES: [&str; 4] = ["read", "write", "runtime", "admin"];

fn env_name_ok(e: &str) -> bool {
    !e.is_empty() && e.bytes().all(|c| c.is_ascii_alphanumeric() || b"_.-".contains(&c))
}

/// Create a token. Only its hash is stored; the token is returned once.
pub fn add_token(dir: &Path, principal: &str, scopes: &[String], envs: Option<Vec<String>>) -> R<String> {
    let mut c = load_server_config(dir)?;
    let token = format!("shd_{}", random_b64(24));
    if let Some(es) = &envs {
        for e in es {
            if !env_name_ok(e) {
                return Err(err("usage", format!("bad environment name {e}")));
            }
        }
    }
    c.tokens.push(TokenRecord {
        id: hex::encode(rand::random::<[u8; 4]>()),
        hash: sha256_hex(&token),
        principal: principal.into(),
        scopes: scopes.to_vec(),
        envs,
        created: iso_now(),
        by: None,
    });
    save_server_config(dir, &c)?;
    Ok(token)
}

/// Remove every token issued to a principal. Returns the hashes removed.
pub fn revoke_tokens(dir: &Path, principal: &str) -> R<Vec<String>> {
    let mut c = load_server_config(dir)?;
    let gone: Vec<String> = c.tokens.iter().filter(|t| t.principal == principal).map(|t| t.hash.clone()).collect();
    if !gone.is_empty() {
        c.tokens.retain(|t| t.principal != principal);
        save_server_config(dir, &c)?;
    }
    Ok(gone)
}

fn scope_allows(t: &TokenRecord, method: &str, key: Option<&str>) -> bool {
    if let Some(k) = key
        && !env_allows(t.envs.as_deref(), k)
    {
        return false;
    }
    if t.has("admin") || t.has("write") {
        return true;
    }
    if method == "GET" {
        return t.has("read") || t.has("runtime");
    }
    if method == "DELETE" {
        return false;
    }
    if t.has("runtime")
        && let Some(k) = key
    {
        return k.starts_with("data/") || k.starts_with("outbox/");
    }
    false
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// encodeURIComponent: shadow-store's, the one every client uses.
pub use shadow_store::http::encode_component;

fn decode_component(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().to_string()
}

// ---------- options ----------

/// Checked before a write reaches the store (a registry's rules on Shadow Hub).
pub type WriteCheck = Arc<dyn Fn(TokenRecord, String, String) -> futures::future::BoxFuture<'static, R<()>> + Send + Sync>;
pub type TokenTest = Arc<dyn Fn(&TokenRecord) -> bool + Send + Sync>;
pub type NameTest = Arc<dyn Fn(String) -> futures::future::BoxFuture<'static, bool> + Send + Sync>;

#[derive(Clone, Default)]
pub struct ServeStoreOptions {
    pub dir: PathBuf,
    pub port: u16,
    pub host: Option<String>,
    /// The address people use to reach this service. Its host is the passkey relying party.
    pub public_url: Option<String>,
    /// Serve HTTP/2 over TLS (and HTTP/1.1 on the same port) with this certificate and key (PEM files). Both, or neither.
    pub tls_cert: Option<String>,
    pub tls_key: Option<String>,
    pub trust_root: Option<String>,
    /// Where the objects live. Default: <dir>/objects.
    pub objects_dir: Option<PathBuf>,
    /// Keep the objects in another store instead, such as a bucket. The service then guards the bucket.
    pub objects: Option<Arc<dyn ObjectStore>>,
    /// Remember the bucket in memory while holding its lease (default true).
    pub no_memory: bool,
    /// Run shadow gc on every environment this often.
    pub gc_every_ms: Option<u64>,
    /// Buckets of their own for some environments.
    pub env_objects: Vec<(String, Arc<dyn ObjectStore>)>,
    /// Offer clients packs (format 2, "Hub pack endpoints" in docs/storage.md): make the store
    /// format 2 at start if it is not yet, and serve `/v1/packs` and `/v1/dicts`. Without it the
    /// store is still read through its packs (a store upgraded elsewhere loses nothing), but
    /// clients are not told, and keep writing loose objects.
    pub packs: bool,
    /// What one pack a client sends may be (default PackLimits::default()).
    pub pack_limits: Option<PackLimits>,
    /// The memory for what people send, which several services can share.
    pub room: Room,
    /// Write the first admin token to <dir>/admin-token instead of returning it.
    pub admin_token_file: bool,
    pub no_admin_token: bool,
    pub test_budget_ms: Option<i64>,
    pub write_check: Option<WriteCheck>,
    /// This store is a library registry: releases can be proposed to it and approved (releaseview.rs).
    pub registry: Option<RegistryOf>,
    pub lease_id: Option<String>,
    pub setup_token: Option<String>,
    /// Whether an admin token may write the trust root itself. Default true.
    pub no_root_by_token: bool,
    pub setup_link_for: Option<TokenTest>,
    /// Whether an admin token may name any principal to record a change under. Default true.
    pub no_free_signer: bool,
    pub human_principal: Option<NameTest>,
    pub log: Option<Log>,
}

// ---------- the service ----------

struct Issued {
    payload: Value,
    ns: String,
    expires: i64,
    extra: Value,
}

const ISSUED_MAX: usize = 2_000;

pub struct ProjectService {
    o: ServeStoreOptions,
    log: Log,
    base: Arc<dyn Fn() -> String + Send + Sync>,
    cfg: Mutex<ServerConfig>,
    leases: Vec<Arc<CoherentStore>>,
    fs_store: Arc<dyn ObjectStore>,
    /// The shared store's packs: what reads go through, and the pack endpoints.
    packs: Arc<PackHost>,
    pub(crate) guarded: Arc<GuardedStore>,
    setup_guard: Arc<GuardedStore>,
    pub(crate) envs: tokio::sync::Mutex<Environments>,
    /// The reader for `GET /v1/code/*`, made on first use. Never `envs`: that one is held through whole promotions.
    pub(crate) code: tokio::sync::Mutex<Option<Environments>>,
    /// Held while the tests of a request run (requestview.rs): whoever waits for it finds the results.
    pub(crate) tests: tokio::sync::Mutex<()>,
    /// Answers of `GET /v1/code/*` at a library release, kept because a release never changes (codeview.rs).
    pub(crate) code_answers: Share<Arc<String>>,
    pub(crate) servers: Servers,
    writes: tokio::sync::broadcast::Sender<String>,
    stop: tokio::sync::watch::Sender<bool>,
    issued: Mutex<IndexMap<String, Issued>>,
    setup: Mutex<Option<String>>,
    pub admin_token: Option<String>,
    gc_task: Mutex<Option<tokio::task::JoinHandle<()>>>,
}

fn re(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).expect("a valid pattern"))
}

/// How many writes a server that follows an environment can be behind with. Every running project
/// keeps room for them, so not many: one that falls further behind reads everything again.
const NOTICES: usize = 256;

/// Tell a server that follows `env` of every write to its pointer and its event topics.
async fn tell_writes(
    env: String,
    mut writes: tokio::sync::broadcast::Receiver<String>,
    mut stop: tokio::sync::watch::Receiver<bool>,
    tx: tokio::sync::mpsc::Sender<Bytes>,
) {
    if tx.send(Bytes::from_static(b": watching\n\n")).await.is_err() {
        return;
    }
    let mut beat = tokio::time::interval(Duration::from_secs(15));
    beat.tick().await;
    let pointer = format!("refs/env/{env}");
    let events = format!("data/{env}/events/");
    let told = |key: &str| format!("data: {}\n\n", json!({ "key": key }));
    loop {
        let news = tokio::select! {
            k = writes.recv() => match k {
                Ok(key) if key == pointer || key.starts_with(&events) => told(&key),
                Ok(_) => continue,
                // What it missed may have been for this environment.
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => told(&pointer) + &told(&events),
                Err(_) => break,
            },
            _ = beat.tick() => ": ping\n\n".into(),
            _ = tx.closed() => break,
            _ = stop.changed() => break,
        };
        if tx.send(news.into()).await.is_err() {
            break;
        }
    }
}

static NAMED: OnceLock<Regex> = OnceLock::new();
pub(crate) fn named(p: &str) -> bool {
    re(&NAMED, r"^(human|agent):[A-Za-z0-9_.@-]+$").is_match(p)
}
static HUMAN: OnceLock<Regex> = OnceLock::new();
fn human_name(p: &str) -> bool {
    re(&HUMAN, r"^human:[A-Za-z0-9_.@-]+$").is_match(p)
}

/// Agents and runtimes never act as the people who set a store up, whatever scopes their tokens carry.
fn machine_principal(t: &TokenRecord) -> bool {
    is_machine(&t.principal)
}

impl ProjectService {
    /// The service for one store. `base()` is the address its pages and links live at.
    pub async fn new(o: ServeStoreOptions, base: Arc<dyn Fn() -> String + Send + Sync>) -> R<Arc<ProjectService>> {
        let log = o.log.clone().unwrap_or_else(Log::stderr);
        std::fs::create_dir_all(&o.dir).map_err(|e| err("io", format!("could not make {}: {e}", o.dir.display())))?;
        let mut cfg = load_server_config(&o.dir)?;
        if o.trust_root.is_some() {
            cfg.trust_root = o.trust_root.clone();
        }
        let mut admin_token = None;
        if cfg.tokens.is_empty() && !o.no_admin_token {
            save_server_config(&o.dir, &cfg)?;
            let t = add_token(&o.dir, "admin", &["admin".to_string()], None)?;
            if o.admin_token_file {
                // On a hosted machine the log is shared: the token goes to a file only someone with a shell there can read.
                shadow_deploy::keys::write_private(&o.dir.join("admin-token"), &format!("{t}\n"))?;
            } else {
                admin_token = Some(t);
            }
            cfg = ServerConfig { trust_root: cfg.trust_root.clone(), ..load_server_config(&o.dir)? };
        }
        save_server_config(&o.dir, &cfg)?;

        // A bucket the hub alone writes is remembered in memory while it holds the bucket's lease.
        let mut leases: Vec<Arc<CoherentStore>> = vec![];
        let mut remembered = |b: Arc<dyn ObjectStore>| -> Arc<dyn ObjectStore> {
            if o.no_memory {
                return b;
            }
            let c = CoherentStore::new(b, CoherentOptions { id: o.lease_id.clone(), log: Some(log.clone()), ..Default::default() });
            leases.push(c.clone());
            c
        };
        let shared = o.objects.clone().map(&mut remembered);
        let per_env: HashMap<String, Arc<dyn ObjectStore>> = o.env_objects.iter().map(|(e, b)| (e.clone(), remembered(b.clone()))).collect();
        for c in &leases {
            if !c.start().await {
                log.warn("standing by: another hub holds a bucket lease. Reads are served; writes wait until it is free");
            }
        }
        let objects_base: Arc<dyn ObjectStore> = match shared {
            Some(s) => s,
            None => {
                let d = o.objects_dir.clone().unwrap_or_else(|| o.dir.join("objects"));
                Arc::new(DirStore::open(&d).map_err(|e| err("io", e.to_string()))?)
            }
        };
        // Every read and write goes through the packs: packed objects come out of them, and with
        // `packs` on clients send their code as packs, which the host checks and writes itself.
        let mut host = PackHost::new(objects_base.clone()).with_room(o.room.clone());
        if let Some(l) = o.pack_limits.clone() {
            host = host.with_limits(l);
        }
        let packs = Arc::new(host);
        if o.packs {
            if leases.iter().all(|c| c.leader()) {
                match packs.enable().await {
                    Ok(Some(r)) => {
                        log.info(format!("store is now format 2: packed {} into {}", counted(r.objects, "object"), r.pack.as_deref().unwrap_or("no pack")))
                    }
                    Ok(None) => {}
                    // Clients keep writing loose objects; the next start tries again.
                    Err(e) => log.warn(format!("could not make the store format 2, serving loose objects: {e}")),
                }
            } else {
                log.info("packs: another hub holds the bucket lease, so it makes the store format 2");
            }
        }
        let code_view = packs.store();
        let fs_store: Arc<dyn ObjectStore> =
            if per_env.is_empty() { code_view.clone() } else { Arc::new(RoutedStore { shared: code_view.clone(), by_env: per_env.clone() }) };
        // An environment given its own bucket must not still have its records in the shared one.
        for (env, b) in &per_env {
            let k = format!("refs/env/{env}");
            if objects_base.get(&k).await.ok().flatten().is_some() && b.get(&k).await.ok().flatten().is_none() {
                log.warn(format!(
                    "{env} has its own bucket now, but its records are still in the shared one. Copy data/{env}/, refs/env/{env}, pending/{env}/, approvals/{env}/ and outbox/{env}/ across before using it"
                ));
            }
        }
        // Servers following an environment hear about every write to its pointer and event topics.
        let (writes, _) = tokio::sync::broadcast::channel::<String>(NOTICES);
        let w2 = writes.clone();
        let on_write: crate::guard::OnWrite = Arc::new(move |k: &str| {
            // Nothing else: a merge can write more code at once than the channel holds.
            if k.starts_with("refs/env/") || k.starts_with("data/") {
                let _ = w2.send(k.to_string());
            }
        });
        let dir = o.dir.clone();
        let log2 = log.clone();
        let on_pin: crate::guard::OnPin = Arc::new(move |root: &str| {
            let saved = load_server_config(&dir).and_then(|c| save_server_config(&dir, &ServerConfig { trust_root: Some(root.into()), ..c }));
            match saved {
                Ok(()) => log2.info(format!("pinned trust root {root}")),
                Err(e) => log2.warn(format!("pinned trust root {root}, until this restarts: {}", e.message())),
            }
        });
        // The hub key signs every environment record written here; servers check it.
        let hub = Arc::new(load_hub_key(&o.dir)?);
        // An Ed25519-only hub key (a project made before hybrid keys) has a hybrid successor ready:
        // the hub moves to it when the project's trust log names it (`shadow trust hub --next`).
        let next_hub = load_next_hub_key(&o.dir)?.map(Arc::new);
        let (dir, log3) = (o.dir.clone(), log.clone());
        let on_hub_key: crate::guard::OnPin = Arc::new(move |public: &str| match adopt_next_hub_key(&dir) {
            Ok(()) => log3.info(format!("hub key is now {public}: the trust log names it")),
            Err(e) => log3.error(format!("moved to hub key {public}, but could not keep it: {}", e.message())),
        });
        let state_file = Some(o.dir.join("hub-state.json"));
        let gopts = GuardOptions {
            trust_root: cfg.trust_root.clone(),
            on_pin: Some(on_pin),
            hub: Some(hub.clone()),
            next_hub,
            on_hub_key: Some(on_hub_key),
            state_file,
            on_write: Some(on_write),
            stamps: true,
            registry: o.registry.clone(),
            ..Default::default()
        };
        let guarded = Arc::new(GuardedStore::new(fs_store.clone(), gopts.clone()));
        // A second guard for the setup token: it may create the root, and nothing else differs.
        let setup_guard = Arc::new(GuardedStore::new(fs_store.clone(), GuardOptions { allow_trust_init: true, shared: Some(guarded.shared()), ..gopts }));
        // Only on the first start: later, an unsigned record can only have come from outside.
        if hub.created {
            match guarded.adopt_records().await {
                Ok(a) if !a.is_empty() => log.info(format!("signed {} with the hub key: {}", counted(a.len(), "existing environment record"), a.join(", "))),
                Ok(_) => {}
                Err(e) => log.warn(format!("could not sign existing environment records yet: {e}")),
            }
        }
        // A move to the next key that the trust log already names (made on another machine, or
        // before a restart) takes effect now, before anything is served.
        match guarded.settle_hub_key().await {
            Ok(a) if !a.is_empty() => log.info(format!("signed {} with the new hub key: {}", counted(a.len(), "environment record"), a.join(", "))),
            Ok(_) => {}
            Err(e) => log.warn(format!("could not move to the next hub key yet: {e}")),
        }
        let gstore: Arc<dyn ObjectStore> = guarded.clone();
        let mut cb = Codebase::new(gstore.clone());
        cb.check_pins_with(shadow_libs::wrong_pins);
        let keys = Keyring::new(o.dir.join("service-keys"), gstore)?;
        let envs =
            Environments::new(cb, keys, EnvOptions { trust_root: cfg.trust_root.clone(), hub_key: None, remote: None, test_budget_ms: o.test_budget_ms });
        let setup = if cfg.trust_root.is_none() && fs_store.get("trust/000000").await.map_err(store_fail)?.is_none() {
            Some(o.setup_token.clone().unwrap_or_else(|| random_b64(18)))
        } else {
            None
        };
        let (stop, _) = tokio::sync::watch::channel(false);
        let svc = Arc::new(ProjectService {
            log,
            base,
            cfg: Mutex::new(cfg),
            leases,
            fs_store,
            packs,
            guarded,
            setup_guard,
            envs: tokio::sync::Mutex::new(envs),
            code: tokio::sync::Mutex::new(None),
            tests: Default::default(),
            code_answers: Share::of(&crate::codeview::ANSWERS),
            servers: Default::default(),
            writes,
            stop,
            issued: Mutex::new(IndexMap::new()),
            setup: Mutex::new(setup),
            admin_token,
            gc_task: Mutex::new(None),
            o,
        });
        // Scheduled upkeep: only the lease holder runs it, so two hubs never collect at once.
        if let Some(every) = svc.o.gc_every_ms {
            let me = Arc::downgrade(&svc);
            let t = tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_millis(every.max(1)));
                tick.tick().await;
                loop {
                    tick.tick().await;
                    let Some(s) = me.upgrade() else { break };
                    s.gc_round().await;
                }
            });
            *svc.gc_task.lock().unwrap() = Some(t);
        }
        Ok(svc)
    }

    async fn gc_round(&self) {
        if !self.leader() {
            return;
        }
        // Packs: merge small ones, and delete what was replaced more than a day ago (the loose
        // copies an upgrade left, folded packs), so a client holding an older index still reads.
        if self.o.packs {
            match self.packs.repack(24 * 3_600_000).await {
                Ok(r) if r.packs_deleted + r.loose_deleted > 0 => self.log.info(format!(
                    "repack: {} in one pack; deleted {} and {}",
                    counted(r.objects, "object"),
                    counted(r.packs_deleted, "pack"),
                    counted(r.loose_deleted, "loose object")
                )),
                Ok(_) => {}
                Err(e) => self.log.warn(format!("repack failed: {e}")),
            }
        }
        let mut envs = self.envs.lock().await;
        for env in envs.list().await.unwrap_or_default() {
            match collect_garbage(&mut envs, &env, &GcOptions::default()).await {
                Ok(r) => {
                    let n: usize = r.topics.iter().map(|t| t.removed).sum();
                    if n > 0 || !r.files.removed.is_empty() {
                        self.log.info(format!("gc {env}: removed {} and {}", counted(n, "old event"), counted(r.files.removed.len(), "file")));
                    }
                }
                Err(e) => self.log.warn(format!("gc {env} failed: {}", e.message())),
            }
        }
    }

    /// The key this store's environment records are signed with now.
    pub fn hub_key(&self) -> String {
        self.guarded.hub().map(|h| h.public.clone()).unwrap_or_default()
    }

    /// Whether this service holds its buckets' leases (always, without memory).
    pub fn leader(&self) -> bool {
        self.leases.iter().all(|c| c.leader())
    }

    /// A reader of this store's code and environment records with a cache of its own (codeview.rs).
    pub(crate) fn code_reader(&self) -> R<Environments> {
        let store: Arc<dyn ObjectStore> = self.guarded.clone();
        let keys = Keyring::new(self.o.dir.join("service-keys"), store.clone())?;
        let mut cb = Codebase::new(store);
        cb.check_pins_with(shadow_libs::wrong_pins);
        Ok(Environments::new(cb, keys, EnvOptions { trust_root: self.guarded.pinned_root(), hub_key: None, remote: None, test_budget_ms: None }))
    }

    pub fn setup_token(&self) -> Option<String> {
        self.setup.lock().unwrap().clone()
    }

    pub async fn close(&self) {
        if let Some(t) = self.gc_task.lock().unwrap().take() {
            t.abort();
        }
        let _ = self.stop.send(true);
        for c in &self.leases {
            c.stop().await;
        }
    }

    pub(crate) fn rp_id(&self) -> String {
        url::Url::parse(&(self.base)()).ok().and_then(|u| u.host_str().map(str::to_string)).unwrap_or_else(|| "localhost".into())
    }

    pub(crate) fn origins(&self) -> Vec<String> {
        url::Url::parse(&(self.base)()).map(|u| vec![u.origin().ascii_serialization()]).unwrap_or_default()
    }

    fn token_for(&self, auth: Option<&str>) -> Option<TokenRecord> {
        let t = auth?.strip_prefix("Bearer ")?;
        let want = sha256_hex(t);
        load_server_config(&self.o.dir).ok()?.tokens.into_iter().find(|r| ct_eq(want.as_bytes(), r.hash.as_bytes()))
    }

    fn link_key(&self, purpose: &str) -> String {
        let secret = self.cfg.lock().unwrap().link_secret.clone();
        let d = Sha256::digest(format!("{secret}\n{purpose}").as_bytes());
        b64url(&d)[..32].to_string()
    }

    fn link_ok(&self, purpose: &str, k: Option<&str>) -> bool {
        k.is_some_and(|k| k.len() == 32 && ct_eq(k.as_bytes(), self.link_key(purpose).as_bytes()))
    }

    /// The key of a link where someone adds a passkey as `principal`. It says who asked for the link, so
    /// that those who approve the passkey are told.
    fn enroll_key(&self, principal: &str, by: &str) -> String {
        format!("{}.{}", self.link_key(&format!("enroll/{principal}/{by}")), b64url(by.as_bytes()))
    }

    /// Who asked for the link with this key, which has to be for `principal`.
    fn enroll_link_by(&self, principal: &str, k: Option<&str>) -> R<String> {
        let by = k.and_then(|k| k.split_once('.')).and_then(|(key, by)| {
            let by = String::from_utf8(shadow_deploy::util::b64_decode_lenient(by)).ok()?;
            self.link_ok(&format!("enroll/{principal}/{by}"), Some(key)).then_some(by)
        });
        by.ok_or_else(|| err("auth", "this link is not valid"))
    }

    fn issue_set(&self, ch: String, v: Issued) {
        let mut m = self.issued.lock().unwrap();
        if m.len() >= ISSUED_MAX {
            let now = now_ms();
            m.retain(|_, x| x.expires >= now);
            // Still full: the oldest challenges go first.
            while m.len() >= ISSUED_MAX {
                m.shift_remove_index(0);
            }
        }
        m.insert(ch, v);
    }

    pub(crate) fn issue(&self, payload: Value, ns: &str, extra: Value) -> String {
        let ch = b64url(&webauthn_challenge(&payload, ns));
        self.issue_set(ch.clone(), Issued { payload, ns: ns.into(), expires: now_ms() + 10 * 60_000, extra });
        ch
    }

    /// The payload a page's challenge was made for, once: its assertion answers a challenge of
    /// `ns` that was issued here, is not older than ten minutes and is for what `about` says.
    pub(crate) fn answered(&self, a: &Assertion, ns: &str, about: impl Fn(&Value) -> bool) -> R<Value> {
        let ch = challenge_of(&a.client_data_json)?;
        let mut m = self.issued.lock().unwrap();
        match m.get(&ch) {
            Some(i) if i.ns == ns && i.expires >= now_ms() && about(&i.extra) => {}
            _ => return Err(err("auth", "unknown or expired challenge; reload the page")),
        }
        m.shift_remove(&ch).map(|i| i.payload).ok_or_else(|| err("auth", "unknown or expired challenge; reload the page"))
    }

    /// The store as this service keeps it, past the guard: for what no client may write.
    pub(crate) fn objects(&self) -> Arc<dyn ObjectStore> {
        self.fs_store.clone()
    }

    pub(crate) fn guarded_store(&self) -> Arc<GuardedStore> {
        self.guarded.clone()
    }

    pub(crate) fn say(&self, m: &str) {
        self.log.info(m)
    }

    fn store_for(&self, tok: &TokenRecord) -> &Arc<GuardedStore> {
        if !self.o.no_root_by_token && tok.has("admin") && !machine_principal(tok) { &self.setup_guard } else { &self.guarded }
    }

    /// Handle a request at path `p`. `as_` is a caller a Hub already authenticated, used instead of the request's token.
    /// The body can be a connection's (hyper's `Incoming`) or one made in memory (the CodeStore effect).
    pub async fn handle<B: ReqBody>(self: &Arc<Self>, req: Request<B>, p: &str, as_: Option<TokenRecord>) -> Response<Body> {
        let reads = req.method() == "GET";
        let answer = Box::pin(self.route(req, p, as_));
        // What was changed stays changed, whatever can't be read after it.
        let answer = if reads { whole(answer).await } else { answer.await };
        answer.unwrap_or_else(|e| fail(&e))
    }

    async fn route<B: ReqBody>(self: &Arc<Self>, req: Request<B>, p: &str, as_: Option<TokenRecord>) -> R<Response<Body>> {
        let method = req.method().as_str().to_string();
        let query: HashMap<String, String> = req.uri().query().map(|q| url::form_urlencoded::parse(q.as_bytes()).into_owned().collect()).unwrap_or_default();
        let hdr = |k: &str| req.headers().get(k).and_then(|v| v.to_str().ok()).map(str::to_string);
        // ----- store API -----
        if p == "/v1/info" {
            let mut info = json!({ "guarded": true, "trustRoot": self.guarded.pinned_root(), "hubKey": self.guarded.hub().map(|h| h.public.clone()), "nextHubKey": self.guarded.next_hub().map(|h| h.public.clone()), "version": 1, "rpId": self.rp_id() });
            // Clients use the pack endpoints only when this says so (and the store is format 2).
            if self.o.packs
                && let Some(s) = self.packs.support().await.map_err(store_fail)?
            {
                info["packs"] = serde_json::to_value(s).map_err(|e| err("internal", e.to_string()))?;
            }
            return Ok(json_res(200, &info));
        }
        if p.starts_with("/v1/") {
            let Some(tok) = as_.or_else(|| self.token_for(hdr("authorization").as_deref())) else {
                return Ok(json_res(401, &json!({ "error": { "code": "auth", "message": "missing or unknown token" } })));
            };
            if p.starts_with("/v1/deploy/") && method == "GET" {
                return crate::deployview::handle(self, &tok, p, &query).await;
            }
            if p.starts_with("/v1/deploy/") && method == "POST" {
                return crate::deployview::say(&self.guarded, &tok, p, &self.sent(req).await?).await;
            }
            if ["/v1/requests", "/v1/compare"].iter().any(|r| p == *r || p.starts_with(&format!("{r}/"))) {
                let body = if method == "POST" { Some(self.sent(req).await?) } else { None };
                if let Some(r) = crate::requestview::handle(self, &tok, &method, p, &query, body.as_deref().unwrap_or_default()).await? {
                    return Ok(r);
                }
                return Ok(json_res(405, &json!({ "error": { "code": "usage", "message": format!("{method} {p} isn't supported") } })));
            }
            if p.starts_with("/v1/releases/")
                && let Some(of) = &self.o.registry
            {
                let body = if method == "POST" { Some(self.sent(req).await?) } else { None };
                if let Some(r) = crate::releaseview::handle(self, of, &tok, &method, p, body.as_deref().unwrap_or_default()).await? {
                    return Ok(r);
                }
                return Ok(json_res(405, &json!({ "error": { "code": "usage", "message": format!("{method} {p} isn't supported") } })));
            }
            if self.o.packs && (p == "/v1/packs" || p.starts_with("/v1/packs/") || p.starts_with("/v1/dicts/")) {
                return self.pack_route(req, &tok, &method, p, &query).await;
            }
            if let Some(rest) = p.strip_prefix("/v1/o/") {
                let key = rest.split('/').map(decode_component).collect::<Vec<_>>().join("/");
                if !scope_allows(&tok, &method, Some(&key)) {
                    return Ok(json_res(403, &json!({ "error": { "code": "guard", "message": format!("token {} may not {method} {key}", tok.principal) } })));
                }
                if method != "GET" {
                    check_ours(&key)?;
                }
                if is_pending(&key) {
                    return Ok(empty(404));
                }
                if method == "GET" {
                    let Some(got) = self.guarded.get(&key).await.map_err(store_fail)? else { return Ok(empty(404)) };
                    if let Some(env) = key.strip_prefix("refs/env/") {
                        self.servers.note(env, &tok.principal, hdr(SERVING).as_deref(), req.extensions().get());
                    }
                    let mut r = Response::new(full(got.body));
                    *r.status_mut() = StatusCode::OK;
                    set(&mut r, "etag", &format!("\"{}\"", got.etag));
                    set(&mut r, "content-type", "application/octet-stream");
                    return Ok(r);
                }
                if method == "PUT" {
                    let inm = hdr("if-none-match");
                    let im = hdr("if-match").map(|v| v.replace('"', ""));
                    let body = self.sent(req).await?;
                    if let Some(wc) = &self.o.write_check {
                        wc(tok.clone(), key.clone(), body.to_string()).await?;
                    }
                    check_change_author(&tok, &key, &body)?;
                    self.check_voice(&tok, &key, &body).await?;
                    self.check_branch_move(&tok, &key, &body).await?;
                    let store = self.store_for(&tok);
                    let etag = match (inm.as_deref(), im) {
                        // Create-only, as a compare-and-swap against "nothing there", so the store hands back the new tag.
                        (Some("*"), None) => None,
                        (_, None) => return Ok(json_res(428, &json!({ "error": { "code": "usage", "message": "PUT needs If-None-Match: * or If-Match" } }))),
                        (_, Some(im)) => Some(im),
                    };
                    let tag = store.put_if_match_as(&key, &body, etag.as_deref(), Some(tok.responsible())).await.map_err(store_fail)?;
                    return Ok(match tag {
                        Some(t) => json_res(200, &json!({ "etag": t })),
                        None => empty(412),
                    });
                }
                if method == "DELETE" {
                    // Nobody deletes through the store API: upkeep jobs the hub runs itself do.
                    return Err(err("guard", format!("{key}: clients can't delete. Old events and files are removed by 'shadow gc', which runs on the hub")));
                }
            }
            if p == "/v1/list" && method == "GET" {
                if !scope_allows(&tok, "GET", None) {
                    return Ok(json_res(403, &json!({ "error": { "code": "guard", "message": "no read scope" } })));
                }
                let prefix = query.get("prefix").cloned().unwrap_or_default();
                let mut keys = self.guarded.list(&prefix).await.map_err(store_fail)?;
                keys.retain(|k| !is_pending(k));
                // A token limited to some environments sees only their keys, and code and the trust log.
                let keys: Vec<String> = match &tok.envs {
                    Some(e) => keys.into_iter().filter(|k| env_allows(Some(e), k)).collect(),
                    None => keys,
                };
                return Ok(json_res(200, &json!(keys)));
            }
            if p.starts_with("/v1/code/") && method == "GET" {
                if !scope_allows(&tok, "GET", None) {
                    return Ok(json_res(403, &json!({ "error": { "code": "guard", "message": "no read scope" } })));
                }
                return crate::codeview::handle(self, &tok, p, &query).await;
            }
            if p == "/v1/watch" && method == "GET" {
                let env = query.get("env").cloned().unwrap_or_default();
                if !env_name_ok(&env) {
                    return Err(err("usage", "watch needs ?env=<environment>"));
                }
                if !scope_allows(&tok, "GET", Some(&format!("refs/env/{env}"))) {
                    return Err(err("guard", format!("token {} may not watch {env}", tok.principal)));
                }
                return Ok(self.watch(env));
            }
            if p == "/v1/batch" && method == "POST" {
                // Create-only writes, checked one by one exactly as single PUTs are.
                let (text, _kept) = self.text(req).await?;
                let batch = serde_json::from_str::<Batch>(&text).ok().filter(|b| b.puts.len() <= 1000);
                let puts = batch.ok_or_else(|| err("usage", "batch needs puts: [{key, body}], at most 1000"))?.puts;
                for Put { key: k, body } in &puts {
                    if !scope_allows(&tok, "PUT", Some(k)) {
                        return Err(err("guard", format!("token {} may not PUT {k}", tok.principal)));
                    }
                    check_ours(k)?;
                    let _reads = self.room_to_read(body).await?;
                    if let Some(wc) = &self.o.write_check {
                        wc(tok.clone(), k.clone(), body.clone()).await?;
                    }
                    check_change_author(&tok, k, body)?;
                    self.check_voice(&tok, k, body).await?;
                    self.check_branch_move(&tok, k, body).await?;
                }
                let store = self.store_for(&tok).clone();
                let who = tok.responsible().to_string();
                let results: Vec<R<bool>> = futures::stream::iter(puts.into_iter().map(|Put { key, body }| {
                    let (me, store, who) = (self.clone(), store.clone(), who.clone());
                    async move {
                        let _reads = me.room_to_read(&body).await?;
                        store.put_if_absent_as(&key, &body, Some(&who)).await.map_err(store_fail)
                    }
                }))
                .buffered(16)
                .collect()
                .await;
                let written = results.into_iter().collect::<R<Vec<bool>>>()?;
                return Ok(json_res(200, &json!({ "written": written })));
            }
            static ENV_OP: OnceLock<Regex> = OnceLock::new();
            if method == "POST"
                && let Some(m) =
                    re(&ENV_OP, r"^/v1/envs/([A-Za-z0-9_.-]+)/(create|configure|promote|rollback|rollback-to|finish|rehash|gc|delete)$").captures(p)
            {
                let (env, op) = (m[1].to_string(), m[2].to_string());
                let body = self.sent(req).await?;
                return self.env_op(&tok, &env, &op, &body).await;
            }
            if p == "/v1/link" && method == "POST" {
                let body = self.sent(req).await?;
                let b: Value = serde_json::from_str(&body).map_err(|e| err("usage", e.to_string()))?;
                return self.link(&tok, &b).await;
            }
            if p.starts_with("/v1/branches/")
                && method == "POST"
                && self.o.registry.is_none()
                && let Some(r) = crate::branchview::handle(self, &tok, p, &self.sent(req).await?).await?
            {
                return Ok(r);
            }
            return Ok(json_res(404, &json!({ "error": { "code": "missing", "message": format!("no such endpoint {p}") } })));
        }

        // ----- pages (WebAuthn) -----
        if method == "GET"
            && (p == "/setup"
                || p.starts_with("/approve/")
                || p.starts_with("/approve-merge/")
                || p.starts_with("/approve-trust/")
                || p.starts_with("/enroll/"))
        {
            return Ok(page());
        }
        if p.starts_with("/ui/") && method == "POST" {
            let b: Value = serde_json::from_str(&read_body(req, MAX_FORM).await?).map_err(|e| err("usage", e.to_string()))?;
            if let Some(r) = self.ui(p, &b).await? {
                return Ok(r);
            }
        }
        Ok(json_res(404, &json!({ "error": { "code": "missing", "message": format!("no such page {p}") } })))
    }

    /// What `req` sent, and room for that.
    async fn text<B: ReqBody>(&self, req: Request<B>) -> R<(String, Place)> {
        let text = read_body(req, MAX_BODY).await?;
        let kept = self.o.room.keep(text.len()).await;
        Ok((text, kept))
    }

    async fn room_to_read(&self, json: &str) -> R<Place> {
        let takes = takes(json);
        if takes > MOST {
            return Err(err("too_large", "this holds too many values to be read at once"));
        }
        Ok(self.o.room.read(takes).await)
    }

    /// What `req` sent, with room for that and for what it is once it is read.
    async fn sent<B: ReqBody>(&self, req: Request<B>) -> R<Sent> {
        let (text, kept) = self.text(req).await?;
        let read = self.room_to_read(&text).await?;
        Ok(Sent { text, _places: [kept, read] })
    }

    /// The pack endpoints ("Hub pack endpoints" in docs/storage.md): `POST /v1/packs` to upload
    /// code as one pack, `GET /v1/packs/index`, `/v1/packs/<name>` and `/v1/dicts/<name>` to read.
    async fn pack_route<B: ReqBody>(&self, req: Request<B>, tok: &TokenRecord, method: &str, p: &str, query: &HashMap<String, String>) -> R<Response<Body>> {
        if method == "POST" && p == "/v1/packs" {
            // Only the lease holder writes; a standby's write would be refused by the bucket's memory anyway.
            if !self.leader() {
                return Err(err("unavailable", UNAVAILABLE));
            }
            let max = self.packs.limits.max_bytes;
            let Ok(body) = Limited::new(req.into_body(), max).collect().await else {
                return Ok(json_res(413, &json!({ "error": { "code": "too_large", "message": format!("a pack may be at most {max} bytes") } })));
            };
            // Each object is checked as a create-only PUT of it by this caller would be: the token's
            // scope and environments, the registry's rules, and the guard's own (content hashes).
            let store = self.store_for(tok).clone();
            let who = tok.responsible().to_string();
            let (tok, wc) = (tok.clone(), self.o.write_check.clone());
            let allow = move |k: String, b: String| {
                let (store, tok, wc) = (store.clone(), tok.clone(), wc.clone());
                async move {
                    if !scope_allows(&tok, "PUT", Some(&k)) {
                        return Err(format!("token {} may not PUT {k}", tok.principal));
                    }
                    if let Some(wc) = &wc {
                        wc(tok.clone(), k.clone(), b.clone()).await.map_err(|e| e.message())?;
                    }
                    check_change_author(&tok, &k, &b).map_err(|e| e.message())?;
                    store.check(&k, &b, None, true, Some(tok.responsible())).await.map_err(|e| match e {
                        StoreError::Guard(m) => m,
                        e => e.to_string(),
                    })
                }
            };
            return Ok(match self.packs.accept(body.to_bytes().to_vec(), allow).await {
                Ok(a) => {
                    if a.written > 0 {
                        self.log.info(format!("{who} wrote {} in pack {}", counted(a.written, "object"), a.pack.as_deref().unwrap_or("-")));
                    }
                    json_res(200, &serde_json::to_value(a).map_err(|e| err("internal", e.to_string()))?)
                }
                Err(r) if r.code == "store" && r.message.contains(UNAVAILABLE) => fail(&err("unavailable", UNAVAILABLE)),
                Err(r) if r.code == "store" => fail(&err("store", r.message)),
                Err(r) => json_res(r.status, &json!({ "error": { "code": r.code, "message": r.message } })),
            });
        }
        if method != "GET" && method != "HEAD" {
            return Ok(json_res(405, &json!({ "error": { "code": "usage", "message": format!("{method} {p} isn't supported") } })));
        }
        if !scope_allows(tok, "GET", None) {
            return Ok(json_res(403, &json!({ "error": { "code": "guard", "message": "no read scope" } })));
        }
        if p == "/v1/packs/index" {
            let Some(ix) = self.packs.index().await.map_err(store_fail)? else { return Ok(empty(404)) };
            let seen = req.headers().get("if-none-match").and_then(|v| v.to_str().ok()).map(|v| v.replace('"', ""));
            let mut r = if seen.as_deref() == Some(ix.etag.as_str()) {
                empty(304)
            } else {
                let version = query.get("v").and_then(|v| v.parse().ok()).unwrap_or(1);
                Response::new(full(self.packs.index_for(version, ix.body).await.map_err(store_fail)?))
            };
            set(&mut r, "etag", &format!("\"{}\"", ix.etag));
            set(&mut r, "content-type", "application/json");
            set(&mut r, "cache-control", "no-cache");
            return Ok(r);
        }
        let got = match (p.strip_prefix("/v1/packs/"), p.strip_prefix("/v1/dicts/")) {
            (Some(name), _) => self.packs.pack(name).await,
            (_, Some(name)) => self.packs.dictionary(name).await,
            _ => Ok(None),
        };
        // Named by their own bytes: what a name answers never changes.
        Ok(match got.map_err(store_fail)? {
            Some(b) => {
                let mut r = Response::new(full(b));
                set(&mut r, "content-type", "application/octet-stream");
                set(&mut r, "cache-control", "private, max-age=31536000, immutable");
                r
            }
            None => empty(404),
        })
    }

    fn watch(&self, env: String) -> Response<Body> {
        let (tx, rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        tokio::spawn(tell_writes(env, self.writes.subscribe(), self.stop.subscribe(), tx));
        let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(Frame::data(b)), rx)) });
        let mut r = Response::new(BodyExt::boxed(StreamBody::new(stream)));
        set(&mut r, "content-type", "text/event-stream");
        set(&mut r, "cache-control", "no-store");
        set(&mut r, "x-accel-buffering", "no");
        r
    }

    /// One of the operations on an environment. What else waited for it goes on from there.
    async fn env_op(&self, tok: &TokenRecord, env: &str, op: &str, body: &str) -> R<Response<Body>> {
        let mut envs = self.envs.lock().await;
        let was = envs.get(env).await.ok().flatten();
        let r = self.change_env(&mut envs, tok, env, op, body).await;
        if let (Some((was, _)), Ok(_)) = (was, &r) {
            envs.renew_waiting(&was).await;
        }
        r
    }

    async fn change_env(&self, envs: &mut Environments, tok: &TokenRecord, env: &str, op: &str, body: &str) -> R<Response<Body>> {
        if let Some(es) = &tok.envs
            && !es.iter().any(|e| e == env)
        {
            return Err(err("guard", format!("token {} is not for {env}", tok.principal)));
        }
        if !tok.has("write") && !tok.has("admin") {
            return Err(err("guard", format!("token {} may not change environments", tok.principal)));
        }
        let b: Value = if body.is_empty() { json!({}) } else { serde_json::from_str(body).map_err(|e| err("usage", e.to_string()))? };
        // Deleting an environment can't be undone with a rollback: admin tokens only.
        if op == "delete" && !tok.has("admin") {
            return Err(err("guard", format!("token {} may not delete environments: that needs an admin token", tok.principal)));
        }
        // Upkeep jobs: they run here, next to the bucket, and are the only way anything is deleted.
        if op == "gc" {
            let num = |k: &str| b.get(k).and_then(Value::as_f64).filter(|v| *v >= 0.0);
            let r = collect_garbage(
                envs,
                env,
                &GcOptions {
                    events_older_than_ms: num("eventsOlderThanMs"),
                    files_grace_ms: num("filesGraceMs"),
                    dry_run: truthy(&b["dryRun"]),
                    ..Default::default()
                },
            )
            .await?;
            return Ok(json_res(200, &json!(r)));
        }
        // Deleting signs nothing: the log names who asked.
        if op == "delete" {
            let who = tok.responsible().to_string();
            let rec = envs.remove(env, &who, truthy(&b["force"])).await?;
            self.log.info(format!("{who} deleted environment {env} (its record {})", rec.seq));
            return Ok(json_res(200, &json!({ "record": rec.to_value() })));
        }
        // The record names the token's principal, or the agent at work in that person's terminal. An
        // admin token that names nobody may act for the principal the client names.
        let says = b.get("signer").and_then(Value::as_str);
        let chosen = says.filter(|c| tok.has("admin") && (!self.o.no_free_signer || c.starts_with("agent:")));
        let signer = if named(&tok.principal) { Some(crate::requestview::acting(tok, says.unwrap_or_default())) } else { chosen.map(str::to_string) };
        let Some(signer) = signer else { return Err(err("guard", format!("token {} names no agent:<name> or human:<name> to sign as", tok.principal))) };
        let parse = |v: &Value| -> R<SetConfig> {
            let de = |k: &str| v.get(k).filter(|x| !x.is_null()).cloned();
            Ok(SetConfig {
                routes: de("routes").map(serde_json::from_value).transpose().map_err(|e| err("usage", format!("bad routes: {e}")))?,
                grants: de("grants").map(serde_json::from_value).transpose().map_err(|e| err("usage", format!("bad grants: {e}")))?,
                policy: de("policy").map(serde_json::from_value).transpose().map_err(|e| err("usage", format!("bad policy: {e}")))?,
                // Secrets, settings and limits.
                extra: de("extra").map(serde_json::from_value).transpose().map_err(|e| err("usage", format!("bad extra: {e}")))?.unwrap_or_default(),
            })
        };
        if op == "create" {
            let mut first = parse(b.get("config").unwrap_or(&json!({})))?;
            // Its routes, what they may do and their limits from another environment, but for those it names.
            if let Some(other) = b.get("like").and_then(Value::as_str) {
                if !tok.envs.as_ref().is_none_or(|es| es.iter().any(|e| e == other)) {
                    return Err(err("guard", format!("token {} is not for {other}", tok.principal)));
                }
                let same = envs.like(other).await?;
                first.routes = first.routes.or(same.routes);
                first.grants = first.grants.or(same.grants);
                first.extra = same.extra.into_iter().chain(first.extra).collect();
            }
            let rec = envs.create_with(env, first, &signer).await?;
            return Ok(json_res(200, &json!({ "record": rec.to_value() })));
        }
        let who = tok.responsible().to_string();
        // `shadow store rehash` through the Hub: the move is computed here, next to the store.
        if op == "rehash" {
            let store: Arc<dyn ObjectStore> = self.guarded.clone();
            // The version the client is moving the environment to (older clients don't say: then this
            // Hub's own). A Hub that still writes sh1 itself can move projects to sh2.
            let to = match b.get("to").and_then(Value::as_str) {
                Some(n) => shadow_core::hash::version(n)
                    .filter(|v| v.status != shadow_core::hash::Status::Refused)
                    .ok_or_else(|| err("usage", format!("rehash to {n}: not a hash version this Hub writes")))?,
                None => shadow_core::hash::write_version(),
            };
            let mut rh = shadow_codebase::rehash::Rehash::new(store, to, truthy(&b["dryRun"]));
            let m = envs.rehash(env, &mut rh, &signer).await?;
            let moved = m.map(|m| json!({ "from": m.from, "to": m.to, "record": m.record.map(|r| r.to_value()) }));
            return Ok(json_res(200, &json!({ "moved": moved })));
        }
        if op == "configure" {
            let change = b.get("change").cloned().unwrap_or(json!({}));
            let rec = envs.reconfigure(env, parse(&change)?, &signer, Some(&who)).await?;
            return Ok(json_res(200, &json!({ "record": rec.to_value() })));
        }
        if op == "finish" {
            let Some(id) = b.get("request").and_then(Value::as_str) else { return Err(err("usage", "finish needs a request")) };
            let kind = envs.pending(env, id).await?.map(|r| r.kind);
            let rec = envs.finish(env, id, &signer, Some(&who)).await?;
            return Ok(json_res(200, &json!({ "record": rec.to_value(), "kind": kind })));
        }
        if op == "rollback" || op == "rollback-to" {
            let to = b.get("to").and_then(Value::as_str);
            if to.is_none() && op == "rollback-to" {
                return Err(err("usage", "rollback-to needs to: the version to go back to"));
            }
            let rec = envs.rollback(env, to, &signer, Some(&who)).await?;
            return Ok(json_res(200, &json!({ "record": rec.to_value() })));
        }

        let Some(ns) = b.get("ns").and_then(Value::as_str) else { return Err(err("usage", "promote needs ns")) };
        let list = |k: &str| b[k].as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_string)).collect()).unwrap_or_default();
        let held = b.get("held").map(Vec::<Held>::deserialize).transpose().map_err(|e| err("usage", format!("held: {e}")))?.unwrap_or_default();
        let p = envs
            .promote(
                env,
                ns,
                &signer,
                PromoteOptions {
                    fresh: truthy(&b["fresh"]),
                    one_way: truthy(&b["oneWay"]),
                    responsible: Some(who),
                    drop_pending: list("dropPending"),
                    grant: list("grant"),
                    held,
                    // Nobody's draft reaches an environment that others use.
                    draft: None,
                },
            )
            .await?;
        Ok(json_res(200, &json!({ "record": p.record.to_value(), "evidence": p.evidence, "evidenceHash": p.evidence_hash })))
    }

    /// What people say about a merge request, a promotion or a trust change is theirs: an
    /// agent's or a runtime's token can't say it for them, take it back or reopen what they
    /// rejected. (`check_change_author` keeps their name off its comments.) That something was
    /// carried out is nobody's to say.
    async fn check_voice(&self, tok: &TokenRecord, key: &str, body: &str) -> R<()> {
        let on = comments::place(key);
        let verdict = on.as_ref().and_then(|_| serde_json::from_str::<Comment>(body).ok()?.verdict);
        if verdict.is_some_and(Verdict::is_note) {
            return Err(err("guard", "what became of a request is noted by the store that did it"));
        }
        if !machine_principal(tok) {
            return Ok(());
        }
        let store: &dyn ObjectStore = self.guarded.as_ref();
        let why = if let Some((about, _)) = on {
            let was = if verdict == Some(Verdict::Reopened) { comments::rejection(store, &about).await? } else { None };
            was.and_then(|was| comments::may_not_reopen(&was, &tok.principal))
        } else if let Some(n) = requests::number_of_key(key) {
            let old = requests::get(store, n).await?.map(|(r, _)| r);
            serde_json::from_str::<requests::Request>(body).ok().and_then(|new| requests::speaks_for_people(old.as_ref(), &new))
        } else if key.starts_with("pendingtrust/") {
            // Its key is its entry's hash, so one that is there already only gets signatures.
            let by = serde_json::from_str::<Value>(body).ok().and_then(|v| v["entry"]["by"].as_str().map(str::to_string));
            match by {
                Some(by) if is_machine(&by) => None,
                by if store.get(key).await.map_err(store_fail)?.is_none() => Some(not_an_agents(tok, key, "trust change", by.as_deref().unwrap_or("nobody"))),
                _ => None,
            }
        } else {
            None
        };
        why.map_or(Ok(()), |why| Err(err("guard", why)))
    }

    /// A branch the trust log gives a rule moves through the store API only as that rule
    /// allows: never by an agent's or a runtime's token, and by a person's only when nothing
    /// landing needs an approval. Requests that people approved merge through
    /// `/v1/requests/<n>/merge`, which checks the approvals and writes the pointer itself.
    ///
    /// A branch's docs pointer (`refs/docs/<branch>`) follows its code: its doc map holds the
    /// branch's docs and its `pub` names, what a release of it exports. On a branch with a rule,
    /// an agent's or a runtime's token can't move it; docs reach the branch with a request that
    /// offers them.
    async fn check_branch_move(&self, tok: &TokenRecord, key: &str, body: &str) -> R<()> {
        if let Some(branch) = key.strip_prefix(shadow_codebase::docs::DOCS_REF) {
            if !machine_principal(tok) {
                return Ok(());
            }
            let mut envs = self.envs.lock().await;
            let Some(trust) = envs.trust().await? else { return Ok(()) };
            if trust.branch_rule(branch).is_none() {
                return Ok(());
            }
            return Err(err(
                "guard",
                format!(
                    "{branch}'s docs and `pub` names change only through an approved request: write them on your branch, then shadow request open <your branch> --into {branch}"
                ),
            ));
        }
        let Some(branch) = key.strip_prefix("refs/ns/") else { return Ok(()) };
        let mut envs = self.envs.lock().await;
        let Some(trust) = envs.trust().await? else { return Ok(()) };
        let Some(rule) = trust.branch_rule(branch).cloned() else { return Ok(()) };
        let ask = format!("open a request instead: shadow request open <your branch> --into {branch}");
        if machine_principal(tok) {
            return Err(err("guard", format!("{branch} takes changes from {} only through an approved request; {ask}", tok.principal)));
        }
        let new: shadow_codebase::BranchPtr = serde_json::from_str(body).map_err(|_| err("guard", format!("{key}: not a branch pointer")))?;
        let old: Option<shadow_codebase::BranchPtr> = match self.guarded.get(key).await.map_err(store_fail)? {
            Some(o) => Some(serde_json::from_str(&o.body).map_err(|_| err("guard", format!("{key} holds something that isn't a branch pointer")))?),
            None => None,
        };
        let landing = envs.cb.landing(old.as_ref(), &new).await?;
        if rule.applies(landing.iter().map(|c| c.author.as_str())) {
            let why = match landing.iter().find(|c| is_machine(&c.author)) {
                Some(c) => format!("change {} by {} needs an approved request to land on {branch}", short_hash(&c.id), c.author),
                None => format!("{branch} takes every change through an approved request"),
            };
            return Err(err("guard", format!("{why}; {ask}")));
        }
        Ok(())
    }

    async fn link(&self, tok: &TokenRecord, b: &Value) -> R<Response<Body>> {
        let s = |k: &str| b.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        let kind = s("kind");
        let base = (self.base)();
        if kind == "approve" {
            let (env, id) = (s("env"), s("id"));
            if let Some(es) = &tok.envs
                && !es.contains(&env)
            {
                return Err(err("guard", format!("token {} is not for {env}", tok.principal)));
            }
            let url = format!("{base}/approve/{}/{}#k={}", encode_component(&env), encode_component(&id), self.link_key(&format!("approve/{env}/{id}")));
            return Ok(json_res(200, &json!({ "url": url })));
        }
        if kind == "merge" {
            let n = b.get("n").and_then(Value::as_u64).filter(|n| *n > 0).ok_or_else(|| err("usage", "a merge approval link needs a request number"))?;
            let url = format!("{base}/approve-merge/{n}#k={}", self.link_key(&format!("merge/{n}")));
            return Ok(json_res(200, &json!({ "url": url })));
        }
        if kind == "trust" {
            // A pending trust change (`shadow trust pending`): whoever proposed it, an agent too, may
            // ask for the link; only an enrolled approver's passkey can sign there.
            let id = s("id");
            if !pending_trust_id_ok(&id) {
                return Err(err("usage", "a trust approval link needs a pending trust change's id: shadow trust pending"));
            }
            if self.fs_store.get(&format!("pendingtrust/{id}")).await.map_err(store_fail)?.is_none() {
                return Err(not_waiting(&id));
            }
            let url = format!("{base}/approve-trust/{id}#k={}", self.link_key(&format!("trust/{id}")));
            return Ok(json_res(200, &json!({ "url": url })));
        }
        if kind == "enroll" {
            // An enroll link lets whoever opens it register a key under that name, so read and runtime tokens can't make one.
            if !tok.has("write") && !tok.has("admin") {
                return Err(err("guard", format!("token {} may not ask for enroll links", tok.principal)));
            }
            let principal = s("principal");
            if !human_name(&principal) {
                return Err(err("usage", "enroll links are for human principals"));
            }
            if let Some(f) = &self.o.human_principal
                && !f(principal.clone()).await
            {
                return Err(err("usage", format!("{principal} is not a member here: keys are enrolled under members' Shadow Hub handles")));
            }
            let url = format!("{base}/enroll/{}#k={}", encode_component(&principal), self.enroll_key(&principal, &tok.principal));
            return Ok(json_res(200, &json!({ "url": url })));
        }
        if kind == "setup" {
            if !tok.has("admin") {
                return Err(err("guard", "only an admin token can ask for the setup link"));
            }
            // Whoever opens the setup link decides who counts as human here: never an agent or a runtime.
            if machine_principal(tok) || self.o.setup_link_for.as_ref().is_some_and(|f| !f(tok)) {
                return Err(err("guard", "the setup link goes only to the person who set this store up; agents and runtimes can't ask for it"));
            }
            let Some(st) = self.setup_token() else { return Err(err("exists", "this service already has a trust root")) };
            return Ok(json_res(200, &json!({ "url": format!("{base}/setup#k={st}") })));
        }
        Err(err("usage", "unknown link kind"))
    }

    /// Whether a passkey may be enrolled under this name: a person's, and on a Hub a member's.
    async fn check_person(&self, principal: &str) -> R<()> {
        if !human_name(principal) {
            return Err(err("usage", "name yourself like human:you"));
        }
        if let Some(f) = &self.o.human_principal
            && !f(principal.to_string()).await
        {
            return Err(err("usage", format!("{principal} is not a member here: use human:<your Shadow Hub handle>")));
        }
        Ok(())
    }

    /// The trust entry that names this passkey (the root, or an enrolment) and the request for its
    /// signature: the new key proves possession by signing the entry.
    async fn propose_passkey(&self, is_setup: bool, principal: &str, by: &str, cred: WebAuthnCredential, label: Option<&Value>) -> R<Response<Body>> {
        let label: String = label
            .map(|v| match v {
                Value::String(s) => s.clone(),
                Value::Null => "passkey".into(),
                v => v.to_string(),
            })
            .unwrap_or_else(|| "passkey".into())
            .chars()
            .take(60)
            .collect();
        let key = TrustKey {
            key_id: format!("webauthn:{}", cred.credential_id),
            principal: principal.to_string(),
            kind: "human".into(),
            ssh: None,
            pq: None,
            webauthn: Some(cred.clone()),
            presence: "required".into(),
            scopes: None,
            expires: None,
            label: Some(label),
        };
        let entry = if is_setup {
            json!({ "v": 1, "seq": 0, "prev": null, "time": iso_now(), "by": by, "op": "root", "keys": [key], "policy": TrustPolicy::default(), "dev": false, "branches": shadow_deploy::default_branch_rules() })
        } else {
            let trust = self.envs.lock().await.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
            let mut op = Map::new();
            op.insert("op".into(), json!("enroll"));
            op.insert("key".into(), json!(key));
            trust.next(op, by)
        };
        let challenge = self.issue(entry.clone(), NS_TRUST, json!({ "entry": entry, "newKey": key.key_id }));
        Ok(json_res(200, &json!({ "entry": entry, "request": get_options(&self.rp_id(), &challenge, &[cred.credential_id]) })))
    }

    async fn ui(&self, p: &str, b: &Value) -> R<Option<Response<Body>>> {
        let k = b.get("k").and_then(Value::as_str);
        let principal = b.get("principal").and_then(Value::as_str).unwrap_or_default().to_string();
        let setup_ok = |k: Option<&str>| self.setup_token().is_some_and(|t| Some(t.as_str()) == k);
        // Who asks for a passkey to count: whoever sets the store up, or asked for the link.
        let asks = |is_setup: bool| match is_setup {
            true if setup_ok(k) => Ok(principal.clone()),
            true => Err(err("auth", "this link is not valid")),
            false => self.enroll_link_by(&principal, k),
        };
        if p == "/ui/setup/begin" {
            if !setup_ok(k) {
                return Err(err("auth", "this link is not valid"));
            }
            self.check_person(&principal).await?;
            let challenge = random_b64(32);
            self.issue_set(
                challenge.clone(),
                Issued { payload: Value::Null, ns: "register".into(), expires: now_ms() + 600_000, extra: json!({ "principal": principal }) },
            );
            return Ok(Some(json_res(200, &create_options(&self.rp_id(), &principal, &(self.base)(), &challenge, &[], None))));
        }
        if p == "/ui/setup/register" || p == "/ui/enroll/register" {
            let is_setup = p == "/ui/setup/register";
            let by = asks(is_setup)?;
            let reg: Registration = serde_json::from_value(b["registration"].clone()).map_err(|e| err("usage", format!("bad registration: {e}")))?;
            let ch = challenge_of(&reg.client_data_json)?;
            let ok = {
                let m = self.issued.lock().unwrap();
                m.get(&ch).is_some_and(|i| i.ns == "register" && i.extra["principal"].as_str() == Some(principal.as_str()) && i.expires >= now_ms())
            };
            if !ok {
                return Err(err("auth", "unknown or expired challenge"));
            }
            self.issued.lock().unwrap().shift_remove(&ch);
            let raw = shadow_deploy::util::b64_decode_lenient(&ch);
            let (cred, flags) = verify_registration(&reg, &raw, &self.rp_id(), &self.origins()).map_err(|e| err("auth", e))?;
            if flags & FLAG_UV == 0 {
                return Err(err("auth", NOT_VERIFIED));
            }
            return Ok(Some(self.propose_passkey(is_setup, &principal, &by, cred, b.get("label")).await?));
        }
        if p == "/ui/setup/use" || p == "/ui/enroll/use" {
            // A passkey the person has already, such as the one they sign in to this Hub with. Nothing
            // is registered, so no passkey manager replaces one passkey with another. Its public key is
            // the word of whoever holds the link, as a registration's is; its signature proves the rest.
            let is_setup = p == "/ui/setup/use";
            let by = asks(is_setup)?;
            self.check_person(&principal).await?;
            let given = |k: &str| b["passkey"].get(k).and_then(Value::as_str).unwrap_or_default();
            let cose = shadow_deploy::util::b64_decode_lenient(given("publicKey"));
            let cred = known_credential(given("credentialId"), &cose, &self.rp_id(), &self.origins()).map_err(|e| err("usage", format!("bad passkey: {e}")))?;
            return Ok(Some(self.propose_passkey(is_setup, &principal, &by, cred, b.get("label")).await?));
        }
        if p == "/ui/trust/sign" {
            // A signature over a pending trust entry: the new key's own, or an existing human's.
            let a: Assertion = serde_json::from_value(b["assertion"].clone()).map_err(|e| err("usage", format!("bad assertion: {e}")))?;
            let ch = challenge_of(&a.client_data_json)?;
            let entry = {
                let m = self.issued.lock().unwrap();
                match m.get(&ch) {
                    // Challenges the approval page issued go through /ui/approve-trust, which checks the signer.
                    Some(i) if i.ns == NS_TRUST && i.extra.get("pending").is_none() && i.expires >= now_ms() => i.extra["entry"].clone(),
                    _ => return Err(err("auth", "unknown or expired challenge")),
                }
            };
            let verified = parse_auth_data(&shadow_deploy::util::b64_decode_lenient(&a.authenticator_data)).is_ok_and(|d| d.flags & FLAG_UV != 0);
            if !verified {
                return Err(err("auth", NOT_VERIFIED));
            }
            let key_id = format!("webauthn:{}", a.credential_id);
            let id = &hash_of(&entry)[4..28];
            let pending_key = format!("pendingtrust/{id}");
            let cur = self.fs_store.get(&pending_key).await.map_err(store_fail)?;
            let mut se: SignedEntry = match &cur {
                Some(c) => serde_json::from_str(&c.body).map_err(|e| err("trust", e.to_string()))?,
                None => SignedEntry { entry: entry.clone(), sigs: vec![] },
            };
            se.sigs.retain(|s| s.get("keyId").and_then(Value::as_str) != Some(key_id.as_str()));
            se.sigs.push(json!({ "keyId": key_id, "format": "webauthn", "authenticatorData": a.authenticator_data, "clientDataJSON": a.client_data_json, "signature": a.signature }));
            let body = serde_json::to_string(&se).unwrap_or_default();
            self.fs_store.put_if_match(&pending_key, &body, cur.as_ref().map(|c| c.etag.as_str())).await.map_err(store_fail)?;
            // Try to land it.
            let landed: R<String> = async {
                if entry["op"] == "root" {
                    self.setup_guard.put_if_absent_as("trust/000000", &body, None).await.map_err(store_fail)?;
                    *self.setup.lock().unwrap() = None;
                    return Ok(format!("Trust root created. Root {} is pinned by this service.", short_hash(&hash_of(&entry))));
                }
                let trust = self.envs.lock().await.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
                let mut t =
                    shadow_deploy::Trust::load(self.guarded.as_ref(), trust_root(&trust).as_deref()).await?.ok_or_else(|| err("trust", "no trust root yet"))?;
                let store: &dyn ObjectStore = self.guarded.as_ref();
                append_trust(store, &mut t, se.clone()).await?;
                Ok(format!("Enrolled {}.", entry["key"]["principal"].as_str().unwrap_or_default()))
            }
            .await;
            return match landed {
                Ok(message) => Ok(Some(json_res(200, &json!({ "done": true, "message": message })))),
                Err(e) => {
                    static NEEDS: OnceLock<Regex> = OnceLock::new();
                    if re(&NEEDS, r"needs \d+ human signature|must sign its own").is_match(&e.message()) {
                        let trust = self.envs.lock().await.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
                        let humans = trust.passkeys(&trust.signed_so_far(&entry, &se.sigs));
                        if humans.is_empty() {
                            return Ok(Some(json_res(
                                200,
                                &json!({ "done": false, "pending": id, "message": format!("Saved. It still needs a signature from an enrolled human using a security key: shadow approve {id}") }),
                            )));
                        }
                        let challenge = self.issue(entry.clone(), NS_TRUST, json!({ "entry": entry }));
                        return Ok(Some(json_res(
                            200,
                            &json!({ "done": false, "pending": id, "message": "Now an enrolled human approves adding this key.", "request": get_options(&self.rp_id(), &challenge, &humans) }),
                        )));
                    }
                    Err(e)
                }
            };
        }
        if p.starts_with("/ui/review-trust/") || p.starts_with("/ui/approve-trust/") {
            // A pending trust change (pendingtrust/<id>, made by `shadow trust hub|env|branch|revoke|...`
            // when it needs a person's signature): review shows it plainly and issues a challenge over
            // exactly that entry; approve checks the passkey is an enrolled approver's, with user
            // verification, adds its signature and lands the entry once enough people signed. The trust
            // log's own rules (Trust::apply) decide, as they do for `shadow trust sign`. The link stays
            // good while something else comes first: it leads to what the change goes on as, and a rule is
            // signed with what its environment serves by now (`as_of_now`). `signs` in the body refuses
            // that when it isn't what the caller's page showed.
            let link = p.rsplit('/').next().unwrap_or_default().to_string();
            if !pending_trust_id_ok(&link) || !self.link_ok(&format!("trust/{link}"), k) {
                return Err(err("auth", "this link is not valid"));
            }
            let linked = About::Trust(link);
            let id = comments::newest(self.guarded.as_ref(), &linked).await?.id();
            let pending_key = format!("pendingtrust/{id}");
            let trust = self.envs.lock().await.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
            let cur = self.fs_store.get(&pending_key).await.map_err(store_fail)?.ok_or_else(|| not_waiting(&id))?;
            let mut se: SignedEntry = serde_json::from_str(&cur.body).map_err(|e| err("trust", format!("{pending_key} is not readable: {e}")))?;
            let e = as_of_now(self.guarded.as_ref(), &se.entry).await?;
            let same = e == se.entry;
            let prev = e.get("prev").and_then(Value::as_str).unwrap_or_default();
            let follows =
                e.get("seq").and_then(Value::as_i64) == Some(trust.seq + 1) && trust.log.last().is_some_and(|l| shadow_core::hash::hashes_to(prev, &l.entry));
            if !follows {
                let landed = trust.log.iter().any(|l| same_change(&l.entry, &e));
                return Err(match landed {
                    true => err("exists", format!("trust change {id} is already in the trust log")),
                    false => comments::outdated(self.guarded.as_ref(), &About::Trust(id)).await,
                });
            }
            comments::refuse_over(self.guarded.as_ref(), &About::Trust(id.clone())).await?;
            shadow_deploy::trust::known_entry(&e)?;
            let signs = if same { id.clone() } else { change_id(&e) };
            if b.get("signs").and_then(Value::as_str).is_some_and(|s| s != signs) {
                return Err(if linked.id() == id { moved(&id, e["env"].as_str()) } else { comments::outdated(self.guarded.as_ref(), &linked).await });
            }
            let mut lines = trust.describe_change(&e);
            // Signatures that were for what its environment served before don't count.
            let signed_by = trust.signed_so_far(&e, &se.sigs);
            let needs = trust.policy.threshold;
            if p.starts_with("/ui/review-trust/") {
                lines.extend(approved_with(&mut self.envs.lock().await.cb, &trust, &e).await?);
                let creds = trust.passkeys(&signed_by);
                let challenge = self.issue(e.clone(), NS_TRUST, json!({ "entry": e, "pending": id }));
                return Ok(Some(json_res(
                    200,
                    &json!({
                        "id": id,
                        "signs": signs,
                        "seq": e.get("seq"),
                        "op": e.get("op"),
                        "by": e.get("by"),
                        "time": e.get("time"),
                        "summary": lines.first(),
                        "lines": lines.get(1..).unwrap_or_default(),
                        "screen": trust_screen(&id, &e, &lines, &signed_by, needs),
                        "entry": e,
                        "signedBy": signed_by,
                        "needs": needs,
                        "request": get_options(&self.rp_id(), &challenge, &creds),
                        "canPasskey": !creds.is_empty(),
                        "cli": format!("shadow approve {id}"),
                    }),
                )));
            }
            let a: Assertion = serde_json::from_value(b["assertion"].clone()).map_err(|e| err("usage", format!("bad assertion: {e}")))?;
            let ch = challenge_of(&a.client_data_json)?;
            let signed_entry = {
                let m = self.issued.lock().unwrap();
                match m.get(&ch) {
                    Some(i) if i.ns == NS_TRUST && i.extra["pending"].is_string() && i.expires >= now_ms() => i.payload.clone(),
                    _ => return Err(err("auth", "unknown or expired challenge; reload the page")),
                }
            };
            self.issued.lock().unwrap().shift_remove(&ch);
            // The entry must still be the one the person saw.
            if signed_entry != e {
                return Err(moved(&id, e["env"].as_str().filter(|_| signed_entry["prev"] == e["prev"])));
            }
            let key_id = format!("webauthn:{}", a.credential_id);
            let Some(key) = trust.keys.get(&key_id).filter(|x| x.kind == "human") else {
                return Err(err("auth", "this passkey is not enrolled as an approver here"));
            };
            let principal = key.principal.clone();
            let sig = json!({ "keyId": key_id, "format": "webauthn", "authenticatorData": a.authenticator_data, "clientDataJSON": a.client_data_json, "signature": a.signature });
            let c = trust.check(&e, NS_TRUST, &sig, Some(now_ms()));
            if !c.ok {
                return Err(err("auth", format!("the passkey's signature does not verify: {}", c.error.unwrap_or_default())));
            }
            if !c.verified {
                return Err(err("auth", "the passkey did not verify you (no PIN or biometric check)"));
            }
            if !c.human {
                return Err(err("auth", "the passkey's signature has no presence flag, so it doesn't count as a person's"));
            }
            if same {
                se.sigs.retain(|s| s.get("keyId").and_then(Value::as_str) != Some(key_id.as_str()));
                se.sigs.push(sig);
                let body = serde_json::to_string(&se).unwrap_or_default();
                if self.fs_store.put_if_match(&pending_key, &body, Some(cur.etag.as_str())).await.map_err(store_fail)?.is_none() {
                    return Err(err("raced", "someone signed at the same time; reload the page and approve again"));
                }
            } else {
                se = SignedEntry { entry: e.clone(), sigs: vec![sig] };
            }
            let summary = lines.first().cloned().unwrap_or_default();
            let seq = trust.seq + 1;
            let mut t =
                shadow_deploy::Trust::load(self.guarded.as_ref(), trust_root(&trust).as_deref()).await?.ok_or_else(|| err("trust", "no trust root yet"))?;
            return match append_trust(self.guarded.as_ref(), &mut t, se.clone()).await {
                Ok(()) => Ok(Some(json_res(
                    200,
                    &json!({ "done": true, "by": principal, "summary": summary, "seq": seq, "message": format!("Approved by {}: {}.", handle(&principal), trust.after(&e)) }),
                ))),
                Err(x) => {
                    static NEEDS: OnceLock<Regex> = OnceLock::new();
                    if !re(&NEEDS, r"needs \d+ human signature|must sign its own").is_match(&x.message()) {
                        return Err(x);
                    }
                    if !same {
                        // It waits for the others as this one.
                        let body = serde_json::to_string(&se).unwrap_or_default();
                        self.guarded.put_if_absent(&format!("pendingtrust/{signs}"), &body).await.map_err(store_fail)?;
                    }
                    let now_signed = trust.signed_so_far(&e, &se.sigs);
                    let more = (needs - now_signed.len() as i64).max(0);
                    let message = if more > 0 {
                        format!(
                            "Approved by {principal}. It needs {more} more approver{} before it lands: another approver opens this page, or signs with: shadow approve {signs}",
                            if more == 1 { "" } else { "s" }
                        )
                    } else {
                        format!("Approved by {principal}. It can't land yet: {}", x.message())
                    };
                    Ok(Some(json_res(
                        200,
                        &json!({ "done": false, "by": principal, "summary": summary, "signedBy": now_signed, "needs": needs, "message": message }),
                    )))
                }
            };
        }
        if p.starts_with("/ui/review-merge/") || p.starts_with("/ui/approve-merge/") {
            let n = p.rsplit('/').next().and_then(|x| requests::number_of_key(&format!("requests/{x}"))).ok_or_else(|| err("missing", "no such request"))?;
            if !self.link_ok(&format!("merge/{n}"), k) {
                return Err(err("auth", "this link is not valid"));
            }
            let mut envs = self.envs.lock().await;
            let trust = envs.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
            let v = requests::view(&mut envs.cb, Some(&trust), n).await?;
            let Some(state) = v.approval.clone() else {
                return Err(err(
                    "usage",
                    format!(
                        "request #{n} needs no approval: {}",
                        if v.request.state == "open" {
                            format!("{} has no rule for these changes", v.request.target)
                        } else {
                            format!("it is {}", v.request.state)
                        }
                    ),
                ));
            };
            if p.starts_with("/ui/review-merge/") {
                let creds = trust.passkeys(&[]);
                let payload = requests::approval_payload(&v.request, &v.changes);
                let challenge = self.issue(payload, NS_MERGE, json!({ "n": n }));
                return Ok(Some(json_res(
                    200,
                    &json!({ "screen": requests::review_text(&v), "title": v.request.title, "target": v.request.target, "approvedBy": state.approved_by, "request": get_options(&self.rp_id(), &challenge, &creds), "canPasskey": !creds.is_empty(), "cli": format!("shadow request approve {n}") }),
                )));
            }
            let a: Assertion = serde_json::from_value(b["assertion"].clone()).map_err(|e| err("usage", format!("bad assertion: {e}")))?;
            let ch = challenge_of(&a.client_data_json)?;
            let payload = {
                let m = self.issued.lock().unwrap();
                match m.get(&ch) {
                    Some(i) if i.ns == NS_MERGE && i.extra["n"].as_u64() == Some(n) && i.expires >= now_ms() => i.payload.clone(),
                    _ => return Err(err("auth", "unknown or expired challenge; reload the page")),
                }
            };
            self.issued.lock().unwrap().shift_remove(&ch);
            // The request must still offer what the person saw, and bring nothing else.
            if payload["evidence"].as_str() != Some(requests::evidence(&v.request).as_str())
                || v.request.state != "open"
                || !requests::names_all(&payload, &v.changes)
            {
                return Err(err("stale", "the request changed while the page was open; reload it"));
            }
            let Some(key) = trust.keys.get(&format!("webauthn:{}", a.credential_id)) else { return Err(err("auth", "this passkey is not enrolled")) };
            let principal = key.principal.clone();
            let sig = json!({ "keyId": key.key_id, "format": "webauthn", "authenticatorData": a.authenticator_data, "clientDataJSON": a.client_data_json, "signature": a.signature });
            let approval = Approval { principal: principal.clone(), payload, sig };
            requests::submit_approval(self.guarded.as_ref(), &trust, &approval).await?;
            return Ok(Some(json_res(
                200,
                &json!({ "ok": true, "message": format!("Approved by {principal}. Request #{n} can merge into {} once its approvals are enough: shadow request merge {n}", v.request.target) }),
            )));
        }
        if p.starts_with("/ui/review/") || p.starts_with("/ui/approve/") {
            let parts: Vec<String> = p.split('/').map(decode_component).collect();
            let (env, id) = (parts.get(3).cloned().unwrap_or_default(), parts.get(4).cloned().unwrap_or_default());
            if !self.link_ok(&format!("approve/{env}/{id}"), k) {
                return Err(err("auth", "this link is not valid"));
            }
            let mut envs = self.envs.lock().await;
            if p.starts_with("/ui/review/") {
                let review = envs.review(&env, &id).await?;
                let trust = envs.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
                let creds = trust.passkeys(&[]);
                let payload = Environments::approval_payload(&review, trust.policy.approval_ttl_minutes);
                let challenge = self.issue(payload, NS_APPROVE, json!({ "env": env, "id": id }));
                return Ok(Some(json_res(
                    200,
                    &json!({ "screen": format_review(&review), "matches": review.matches, "request": get_options(&self.rp_id(), &challenge, &creds), "canPasskey": !creds.is_empty(), "cli": format!("shadow approve {id}") }),
                )));
            }
            let a: Assertion = serde_json::from_value(b["assertion"].clone()).map_err(|e| err("usage", format!("bad assertion: {e}")))?;
            let ch = challenge_of(&a.client_data_json)?;
            let payload = {
                let m = self.issued.lock().unwrap();
                match m.get(&ch) {
                    Some(i)
                        if i.ns == NS_APPROVE
                            && i.extra["env"].as_str() == Some(env.as_str())
                            && i.extra["id"].as_str() == Some(id.as_str())
                            && i.expires >= now_ms() =>
                    {
                        i.payload.clone()
                    }
                    _ => return Err(err("auth", "unknown or expired challenge; reload the page")),
                }
            };
            self.issued.lock().unwrap().shift_remove(&ch);
            // Rebuild once more: the request must still be the one the human saw.
            let review: Review = envs.review(&env, &id).await?;
            if !review.matches || payload["evidence"].as_str() != Some(review.core.as_str()) {
                return Err(err("stale", "the evidence changed while the page was open; reload it"));
            }
            let trust = envs.trust().await?.ok_or_else(|| err("trust", "no trust root yet"))?;
            let Some(key) = trust.keys.get(&format!("webauthn:{}", a.credential_id)) else { return Err(err("auth", "this passkey is not enrolled")) };
            let principal = key.principal.clone();
            let sig = json!({ "keyId": key.key_id, "format": "webauthn", "authenticatorData": a.authenticator_data, "clientDataJSON": a.client_data_json, "signature": a.signature });
            envs.submit_approval(Approval { principal: principal.clone(), payload, sig }).await?;
            return Ok(Some(json_res(
                200,
                &json!({ "ok": true, "message": format!("Approved by {principal}. The requester can now finish: shadow promote {env}") }),
            )));
        }
        if p == "/ui/enroll/begin" {
            self.enroll_link_by(&principal, k)?;
            let challenge = random_b64(32);
            self.issue_set(
                challenge.clone(),
                Issued { payload: Value::Null, ns: "register".into(), expires: now_ms() + 600_000, extra: json!({ "principal": principal }) },
            );
            let trust = self.envs.lock().await.trust().await?;
            let allowed = trust.as_ref().and_then(|t| t.policy.algorithms.as_ref()).and_then(|a| a.human.clone());
            let has: Vec<String> = trust
                .iter()
                .flat_map(|t| t.keys.values())
                .filter(|x| x.principal == principal)
                .filter_map(|x| x.webauthn.as_ref().map(|w| w.credential_id.clone()))
                .collect();
            return Ok(Some(json_res(200, &create_options(&self.rp_id(), &principal, &(self.base)(), &challenge, &has, allowed.as_deref()))));
        }
        Ok(None)
    }
}

/// A pending trust change's id: 24 hex digits of its entry's hash (`shadow trust pending`).
fn pending_trust_id_ok(id: &str) -> bool {
    id.len() == 24 && id.bytes().all(|c| c.is_ascii_hexdigit())
}

/// The approval page's text for a pending trust change: what it does, who proposed it, who signed.
fn trust_screen(id: &str, e: &Value, lines: &[String], signed_by: &[String], needs: i64) -> String {
    let text = |k: &str| e.get(k).and_then(Value::as_str).unwrap_or("?").to_string();
    let mut out = vec![lines.first().cloned().unwrap_or_default(), String::new()];
    out.extend(lines.iter().skip(1).cloned());
    out.push(String::new());
    out.push(format!(
        "Trust entry {} ({}), proposed by {} at {}. Pending change {id}.",
        e.get("seq").map(Value::to_string).unwrap_or_default(),
        text("op"),
        text("by"),
        text("time")
    ));
    out.push(if signed_by.is_empty() {
        format!("Nobody has approved it yet. It needs {needs} approver{}.", if needs == 1 { "" } else { "s" })
    } else {
        format!("Approved so far by {} ({} of {needs}).", signed_by.join(", "), signed_by.len())
    });
    out.push(String::new());
    out.push("The exact entry you sign:".into());
    out.extend(serde_json::to_string_pretty(e).unwrap_or_default().lines().map(str::to_string));
    screen(&out)
}

/// What someone saw isn't what they would sign by now: its environment changed, or something else
/// landed in the trust log.
fn moved(id: &str, env: Option<&str>) -> Fail {
    let mut detail = Map::new();
    detail.insert("trust".into(), json!(id));
    if let Some(env) = env {
        detail.insert("env".into(), json!(env));
    }
    let what = env.map_or("something else landed".into(), |env| format!("{env} changed"));
    Box::new(ShadowError::new("stale", format!("{what} while the page was open; reload it"), None, detail, DiagParts::default()))
}

fn trust_root(t: &shadow_deploy::Trust) -> Option<String> {
    Some(t.root.clone())
}

fn truthy(v: &Value) -> bool {
    match v {
        Value::Null => false,
        Value::Bool(b) => *b,
        Value::Number(n) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Value::String(s) => !s.is_empty(),
        _ => true,
    }
}

const NOT_VERIFIED: &str = "the passkey did not verify you (no PIN or biometric check)";

fn challenge_of(client_data_json: &str) -> R<String> {
    let raw = shadow_deploy::util::b64_decode_lenient(client_data_json);
    let v: Value = serde_json::from_slice(&raw).map_err(|_| err("auth", "unreadable client data"))?;
    v.get("challenge").and_then(Value::as_str).map(str::to_string).ok_or_else(|| err("auth", "unknown or expired challenge"))
}

/// Options for navigator.credentials.create(). The algorithms offered come from the
/// project's trust policy (`allowed`: its human list; None: every passkey algorithm),
/// post-quantum first, so an authenticator that can make ML-DSA passkeys does.
///
/// A passkey manager keeps one passkey for each host and user id, and a new one takes the old
/// one's place. Many stores share a Hub's host, so the user id is this store's own (`base`, its
/// address): a passkey for one project never replaces another's, or the one that signs in there.
pub fn create_options(rp_id: &str, principal: &str, base: &str, challenge: &str, exclude: &[String], allowed: Option<&[String]>) -> Value {
    let project = url::Url::parse(base).map(|u| u.path().trim_matches('/').trim_start_matches("p/").to_string()).unwrap_or_default();
    let name = if project.is_empty() { principal.to_string() } else { format!("{principal} for {project}") };
    let user = b64url(&Sha256::digest(format!("{principal}\n{base}")));
    json!({
        "publicKey": {
            "rp": { "id": rp_id, "name": "Shadowlang" },
            "user": { "id": user, "name": name, "displayName": name },
            "challenge": challenge,
            "pubKeyCredParams": shadow_deploy::webauthn::algs::passkey_offer(allowed).iter().map(|alg| json!({ "type": "public-key", "alg": alg })).collect::<Vec<_>>(),
            "authenticatorSelection": { "userVerification": "required", "residentKey": "preferred" },
            "attestation": "none",
            "excludeCredentials": exclude.iter().map(|id| json!({ "type": "public-key", "id": id })).collect::<Vec<_>>(),
            "timeout": 120000,
        }
    })
}

pub fn get_options(rp_id: &str, challenge: &str, allow: &[String]) -> Value {
    json!({ "publicKey": { "rpId": rp_id, "challenge": challenge, "allowCredentials": allow.iter().map(|id| json!({ "type": "public-key", "id": id })).collect::<Vec<_>>(), "userVerification": "required", "timeout": 120000 } })
}

// ---------- answers ----------

pub fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).boxed()
}

fn set(r: &mut Response<Body>, k: &'static str, v: &str) {
    if let Ok(v) = hyper::header::HeaderValue::from_str(v) {
        r.headers_mut().insert(k, v);
    }
}

pub fn empty(status: u16) -> Response<Body> {
    let mut r = Response::new(full(Bytes::new()));
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    r
}

pub fn json_res(status: u16, v: &Value) -> Response<Body> {
    let mut r = Response::new(full(v.to_string()));
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    set(&mut r, "content-type", "application/json");
    set(&mut r, "cache-control", "no-store");
    r
}

/// An error as the Hub answers it: 403 for a guard, 401 for auth, 404 for missing, and 503 when its
/// storage failed and while standing by. A client waits out the latter: most often the lease comes
/// back at once.
pub fn fail(e: &ShadowError) -> Response<Body> {
    let status = match e.code.as_str() {
        "guard" => 403,
        "auth" => 401,
        "missing" => 404,
        "too_large" => 413,
        "store" | "unavailable" => 503,
        _ => 400,
    };
    let mut body = json!({ "code": e.code, "message": e.message() });
    if !e.detail.is_empty() {
        body["detail"] = Value::Object(e.detail.clone());
    }
    if !e.help.is_empty() {
        body["help"] = json!(e.help);
    }
    let mut r = json_res(status, &json!({ "error": body }));
    if e.message() == UNAVAILABLE {
        set(&mut r, "retry-after", "1");
    }
    r
}

const PAGE: &str = include_str!("page.html");

/// The passkey page (setup, enroll, approve). Its script reads everything else from the address.
pub fn page() -> Response<Body> {
    let mut r = Response::new(full(PAGE));
    set(&mut r, "content-type", "text/html; charset=utf-8");
    set(&mut r, "cache-control", "no-store");
    set(
        &mut r,
        "content-security-policy",
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; frame-ancestors 'none'",
    );
    set(&mut r, "x-frame-options", "DENY");
    set(&mut r, "referrer-policy", "no-referrer");
    r
}

/// The longest that a request may send, and a passkey page.
const MAX_BODY: usize = 8 * 1024 * 1024;
const MAX_FORM: usize = 64 * 1024;

/// What a request sent. It keeps its part of the room for that as long as somebody works with it.
struct Sent {
    text: String,
    _places: [Place; 2],
}

impl std::ops::Deref for Sent {
    type Target = str;
    fn deref(&self) -> &str {
        &self.text
    }
}

#[derive(Deserialize)]
struct Batch {
    puts: Vec<Put>,
}

#[derive(Deserialize)]
struct Put {
    key: String,
    body: String,
}

/// A request body the service can read: a connection's, or one made in memory.
pub trait ReqBody: hyper::body::Body<Data = Bytes, Error: Into<Box<dyn std::error::Error + Send + Sync>>> + Send + 'static {}
impl<B: hyper::body::Body<Data = Bytes, Error: Into<Box<dyn std::error::Error + Send + Sync>>> + Send + 'static> ReqBody for B {}

/// Refuses a client's write to a key that only the service writes.
///
/// Test results and doc example results come from its own runs. A request's page and a promote's
/// evidence read them, and a result is keyed only by the test's hash, so one a client wrote ("pass"
/// for a failing test) would be what an approver reads. Clients keep their own results in their
/// local cache instead. What a deleted branch had, and who deleted it, is as it was at that moment.
fn check_ours(key: &str) -> R<()> {
    let why = if reserved(key) {
        "only the Hub writes the store's format, packs and dictionaries; send code with POST /v1/packs or /v1/batch"
    } else if key.starts_with("testcache/") || key.starts_with("docresults/") {
        "only the Hub writes test and doc example results, from runs of its own"
    } else if key.starts_with(shadow_codebase::GONE_REF) {
        "only the Hub notes which branches were deleted; delete one with POST /v1/branches/delete"
    } else {
        return Ok(());
    };
    Err(err("guard", format!("{key}: {why}")))
}

/// A change (or a patch) names its author, and a branch rule decides by it: on `main`, a change
/// an agent wrote lands only through an approved request. The store can't stamp a change, whose
/// key is its content's hash, so a machine's token (an agent's or a runtime's) may write only
/// changes an agent wrote. A person's token may bring anyone's (their local agent's included):
/// that can only ask for more approval, never less.
fn check_change_author(tok: &TokenRecord, key: &str, body: &str) -> R<()> {
    let what = [("patches/", "change"), ("comments/", "comment")].iter().find(|(p, _)| key.starts_with(p)).map(|x| x.1);
    let Some(what) = what.filter(|_| machine_principal(tok)) else { return Ok(()) };
    let author = serde_json::from_str::<Value>(body).ok().and_then(|v| v.get("author").and_then(Value::as_str).map(str::to_string));
    match author {
        Some(a) if !a.starts_with("agent:") => Err(err("guard", not_an_agents(tok, key, what, &a))),
        _ => Ok(()),
    }
}

/// Why a machine's token can't write this in someone's name.
fn not_an_agents(tok: &TokenRecord, key: &str, what: &str, by: &str) -> String {
    format!(
        "{key}: token {} can't write a {what} by {by}: what an agent's token writes is an agent's. Set SHADOW_AS={} (or `identity` in the workspace config)",
        tok.principal, tok.principal
    )
}

async fn read_body<B: ReqBody>(req: Request<B>, max: usize) -> R<String> {
    let b = Limited::new(req.into_body(), max).collect().await.map_err(|_| err("usage", "request too large"))?;
    String::from_utf8(b.to_bytes().to_vec()).map_err(|_| err("usage", "the body is not UTF-8"))
}

// ---------- listening ----------

pub struct Listening {
    pub url: String,
    pub addr: std::net::SocketAddr,
    stop: tokio::sync::watch::Sender<bool>,
    done: tokio::task::JoinHandle<()>,
}

impl Listening {
    /// Stop accepting, and let open requests finish (at most 10 seconds).
    pub async fn close(self) {
        let _ = self.stop.send(true);
        let _ = self.done.await;
    }
}

/// The address a request came from, as the socket saw it.
#[derive(Clone, Copy, Debug)]
pub struct RemoteAddr(pub std::net::SocketAddr);

pub type Handler = Arc<dyn Fn(Request<Incoming>) -> futures::future::BoxFuture<'static, Response<Body>> + Send + Sync>;

/// Listen on a port. Returns the address it is reachable at.
pub async fn listen(port: u16, host: Option<&str>, public_url: Option<&str>, handler: Handler) -> std::io::Result<Listening> {
    listen_tls(port, host, public_url, None, None, handler).await
}

/// Listen on a port, with TLS when given a certificate and its key (PEM files): HTTP/2, and
/// HTTP/1.1 on the same port. With only one of the two, it serves plain HTTP. Returns the address it is reachable at.
pub async fn listen_tls(
    port: u16,
    host: Option<&str>,
    public_url: Option<&str>,
    tls_cert: Option<&str>,
    tls_key: Option<&str>,
    handler: Handler,
) -> std::io::Result<Listening> {
    let acceptor = match (tls_cert, tls_key) {
        (Some(c), Some(k)) => Some(shadow_server::server::Tls::read(c, k)?.acceptor()?),
        _ => None,
    };
    let host = host.unwrap_or("127.0.0.1").to_string();
    let listener = shadow_server::server::bind_listener(&host, port).await?;
    let addr = listener.local_addr()?;
    let scheme = if acceptor.is_some() { "https" } else { "http" };
    let url = public_url.map(str::to_string).unwrap_or_else(|| format!("{scheme}://{host}:{}", addr.port()).replace("127.0.0.1", "localhost"));
    let (stop, mut rx) = tokio::sync::watch::channel(false);
    let done = tokio::spawn(async move {
        let graceful = hyper_util::server::graceful::GracefulShutdown::new();
        let builder = hyper_util::server::conn::auto::Builder::new(hyper_util::rt::TokioExecutor::new());
        loop {
            tokio::select! {
                r = listener.accept() => {
                    let Ok((stream, remote)) = r else { continue };
                    let _ = stream.set_nodelay(true);
                    let h = handler.clone();
                    let tls = acceptor.is_some();
                    let svc = hyper::service::service_fn(move |mut req: Request<Incoming>| {
                        let h = h.clone();
                        req.extensions_mut().insert(RemoteAddr(remote));
                        if tls {
                            shadow_server::server::host_from_authority(&mut req);
                        }
                        async move { Ok::<_, Infallible>(h(req).await) }
                    });
                    if let Some(acc) = &acceptor {
                        // The handshake runs in the connection's own task, so a slow client holds up no one.
                        let (acc, builder, watcher) = (acc.clone(), builder.clone(), graceful.watcher());
                        tokio::spawn(async move {
                            let Ok(Ok(stream)) = tokio::time::timeout(shadow_server::server::TLS_HANDSHAKE, acc.accept(stream)).await else { return };
                            let conn = builder.serve_connection(hyper_util::rt::TokioIo::new(stream), svc).into_owned();
                            let _ = watcher.watch(conn).await;
                        });
                        continue;
                    }
                    let conn = builder.serve_connection(hyper_util::rt::TokioIo::new(stream), svc).into_owned();
                    let fut = graceful.watch(conn);
                    tokio::spawn(async move { let _ = fut.await; });
                }
                _ = rx.changed() => break,
            }
        }
        drop(listener);
        let _ = tokio::time::timeout(Duration::from_secs(10), graceful.shutdown()).await;
    });
    Ok(Listening { url: url.trim_end_matches('/').to_string(), addr, stop, done })
}

pub struct Served {
    pub svc: Arc<ProjectService>,
    pub listening: Listening,
    pub url: String,
    pub setup_url: Option<String>,
}

impl Served {
    pub async fn close(self) {
        self.svc.close().await;
        self.listening.close().await;
    }
}

/// A Hub serving one store: the store at <dir>/objects (or a bucket), its tokens and pages at the root.
pub async fn serve_store(mut o: ServeStoreOptions) -> R<Served> {
    let log = o.log.get_or_insert_with(Log::stderr).clone();
    o.objects = o.objects.map(|b| Behind::servers(b, log.clone()));
    o.env_objects = o.env_objects.into_iter().map(|(env, b)| (env, Behind::servers(b, log.clone()))).collect();
    let public = Arc::new(Mutex::new(o.public_url.clone().unwrap_or_else(|| "http://localhost".into())));
    let p2 = public.clone();
    let (port, host, public_url) = (o.port, o.host.clone(), o.public_url.clone());
    let (tls_cert, tls_key) = (o.tls_cert.clone(), o.tls_key.clone());
    // A certificate that can't be read or used is refused before anything starts.
    if let (Some(c), Some(k)) = (&tls_cert, &tls_key) {
        shadow_server::server::Tls::read(c, k).and_then(|t| t.acceptor()).map_err(|e| err("io", e.to_string()))?;
    }
    let svc = ProjectService::new(o, Arc::new(move || p2.lock().unwrap().clone())).await?;
    let s2 = svc.clone();
    let handler: Handler = Arc::new(move |req: Request<Incoming>| {
        let s = s2.clone();
        Box::pin(async move {
            let path = req.uri().path().to_string();
            s.handle(req, &path, None).await
        })
    });
    let listening = listen_tls(port, host.as_deref(), public_url.as_deref(), tls_cert.as_deref(), tls_key.as_deref(), handler)
        .await
        .map_err(|e| err("io", format!("could not listen on port {port}: {e}")))?;
    *public.lock().unwrap() = listening.url.clone();
    let url = listening.url.clone();
    let setup_url = svc.setup_token().map(|t| format!("{url}/setup#k={t}"));
    Ok(Served { svc, listening, url, setup_url })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_server_that_falls_behind_reads_everything_again() {
        let (writes, sub) = tokio::sync::broadcast::channel::<String>(2);
        let (stop, stopped) = tokio::sync::watch::channel(false);
        let (tx, mut rx) = tokio::sync::mpsc::channel::<Bytes>(64);
        for k in ["refs/env/prod", "data/prod/events/news/1", "data/dev/events/news/1", "refs/env/dev"] {
            writes.send(k.into()).unwrap();
        }
        let telling = tokio::spawn(tell_writes("prod".into(), sub, stopped, tx));
        assert_eq!(rx.recv().await.unwrap(), ": watching\n\n");
        assert_eq!(rx.recv().await.unwrap(), "data: {\"key\":\"refs/env/prod\"}\n\ndata: {\"key\":\"data/prod/events/\"}\n\n");
        writes.send("data/prod/events/news/2".into()).unwrap();
        assert_eq!(rx.recv().await.unwrap(), "data: {\"key\":\"data/prod/events/news/2\"}\n\n", "what is for dev is left out");
        stop.send(true).unwrap();
        telling.await.unwrap();
        assert!(rx.recv().await.is_none());
    }
}
