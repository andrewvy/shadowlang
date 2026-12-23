//! The store service behind the CodeStore effect: many projects' guarded stores in one process
//! (or across machines sharing a bucket), for a Hub written in Shadowlang.
//!
//! The Shadowlang Hub keeps accounts, organizations, projects and tokens, decides who is asking,
//! and hands each request under /p/<org>/<project>/ to [StoreHost::serve]. Here, each project is
//! served by a [ProjectService] of its own while this machine holds its lease. The control state
//! (each project's sealed files and usage) is in the store directory, or in the
//! shared bucket under c/ when there is one, so any machine can take a project over.

use crate::behind::Behind;
use crate::coherent::LEASE_KEY;
use crate::control::{Control, ControlOptions};
use crate::limits::{Meter, Plan, UsageRecord};
use crate::ownbucket::{BucketKey, OwnBucket, buckets_overlap, canonical_bucket, check_bucket_address, load_master_key, open_key, open_own_bucket, seal_key};
use crate::prefixed::PrefixedStore;
use crate::releaseview::RegistryOf;
use crate::service::{Body, Log, ProjectService, ReqBody, ServeStoreOptions, TokenRecord, full, json_res, page};
use bytes::Bytes;
use futures::future::{BoxFuture, FutureExt, Shared, join_all};
use http_body_util::BodyExt;
use hyper::body::Frame;
use hyper::{Request, Response, StatusCode};
use indexmap::IndexMap;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_deploy::util::{b64url, iso_now, now_ms};
use shadow_server::codestore::{CodeStoreBucket, CodeStoreBucketRequest, CodeStoreRef, KIND_CODE, KIND_REGISTRY};
use shadow_store::{DirStore, ObjectStore};
use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

type Fail = Box<ShadowError>;
type R<T> = std::result::Result<T, Fail>;

fn err(code: &str, m: impl Into<String>) -> Fail {
    Box::new(ShadowError::simple(code, m))
}

fn store_fail(e: shadow_store::StoreError) -> Fail {
    err("store", e.to_string())
}

fn re(cell: &'static OnceLock<Regex>, p: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(p).expect("a valid pattern"))
}

static SLUG: OnceLock<Regex> = OnceLock::new();
fn slug_ok(s: &str) -> bool {
    re(&SLUG, r"^[a-z0-9][a-z0-9-]{0,38}$").is_match(s)
}
/// Names no organization can have, because the Hub uses them in its own paths (/r/public is the public registry).
const RESERVED_ORGS: [&str; 8] = ["public", "hub", "admin", "api", "www", "static", "p", "r"];
/// What a running service or a bucket check leaves in a store that holds no project data yet.
fn service_key(k: &str) -> bool {
    k == "hub/lease" || k.starts_with("_shadow-check/")
}
static MACHINE: OnceLock<Regex> = OnceLock::new();
fn machine_ok(s: &str) -> bool {
    re(&MACHINE, r"^[A-Za-z0-9_-]{1,64}$").is_match(s)
}
fn random_b64(n: usize) -> String {
    let b: Vec<u8> = (0..n).map(|_| rand::random::<u8>()).collect();
    b64url(&b)
}
fn random_hex(n: usize) -> String {
    let b: Vec<u8> = (0..n).map(|_| rand::random::<u8>()).collect();
    hex::encode(b)
}

pub fn project_dir(dir: &Path, id: &str) -> PathBuf {
    dir.join("projects").join(id)
}

/// Delete every object in a store, a few at a time. Answers how many there were.
async fn delete_all(store: Arc<dyn ObjectStore>) -> R<u64> {
    use futures::StreamExt;
    let keys = store.list("").await.map_err(store_fail)?;
    let n = keys.len() as u64;
    let results: Vec<_> = futures::stream::iter(keys)
        .map(|k| {
            let s = store.clone();
            async move { s.delete(&k).await }
        })
        .buffer_unordered(16)
        .collect()
        .await;
    for r in results {
        r.map_err(store_fail)?;
    }
    Ok(n)
}

// ---------- records ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ProjectRecord {
    /// 128 random bits, hex. The project's prefix in a shared bucket is p/<id>/. Never changes.
    pub id: String,
    pub org: String,
    pub name: String,
    pub created: String,
    /// The org's own bucket for this project, when it brought one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bucket: Option<OwnBucket>,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
struct TokenList {
    tokens: Vec<TokenRecord>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Files {
    files: IndexMap<String, String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Sealed {
    sealed: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct TokenIndex {
    project: String,
}

/// A Hub's control state: in the shared bucket when there is one, else in <dir>/control.
/// The master key is read (or made) the first time something is sealed or opened.
pub fn open_control(dir: &Path, objects: Option<Arc<dyn ObjectStore>>, master_key: Option<Vec<u8>>, poll_ms: Option<u64>, log: Option<Log>) -> R<Arc<Control>> {
    let cell: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(master_key));
    let d = dir.to_path_buf();
    let l = log.clone();
    let master = Arc::new(move || -> R<Vec<u8>> {
        let mut m = cell.lock().unwrap();
        if let Some(k) = m.as_ref() {
            return Ok(k.clone());
        }
        let vars: HashMap<String, String> = std::env::vars().collect();
        let lf = l.clone();
        let k = load_master_key(&d, &vars, lf.as_ref().map(|f| f.as_ref() as &dyn Fn(&str)))?;
        *m = Some(k.clone());
        Ok(k)
    });
    Control::open(dir, objects, ControlOptions { master_key: Some(master), poll_ms, log })
}

/// What a project's own bucket key is sealed for: the store's `state`.
fn bucket_binding(id: &str) -> String {
    format!("projects/{id}/files")
}

pub fn parse_slug(slug: &str) -> R<(String, String)> {
    let parts: Vec<&str> = slug.split('/').collect();
    if parts.len() != 2 || !slug_ok(parts[0]) || !slug_ok(parts[1]) {
        return Err(err("usage", format!("a project is named <org>/<project>, lower case letters, digits and dashes: {slug}")));
    }
    Ok((parts[0].to_string(), parts[1].to_string()))
}

// ---------- each project's (and registry's) own files, sealed in the control state ----------

fn new_service_files() -> R<IndexMap<String, String>> {
    let pem = shadow_deploy::keys::write_pem_key(&shadow_deploy::keys::generate_key())?;
    let server = json!({ "v": 1, "trustRoot": null, "tokens": [], "linkSecret": random_b64(32) });
    let mut f = IndexMap::new();
    f.insert("server.json".into(), serde_json::to_string_pretty(&server).unwrap_or_default());
    f.insert("hub-key.pem".into(), pem);
    // A project made now signs its records with a hybrid key (Ed25519 and ML-DSA-65), unless new
    // keys are Ed25519 only (SHADOW_KEY_ALG=ed25519, for frozen fixtures).
    if shadow_deploy::keys::new_key_alg()? != "ed25519" {
        f.insert(shadow_deploy::hub::HUB_PQ_FILE.into(), shadow_deploy::hub::new_pq_seed_text());
    }
    f.insert("setup-token".into(), random_b64(18));
    Ok(f)
}

fn sealed_files(ctl: &Control, key: &str, files: &IndexMap<String, String>) -> R<Sealed> {
    Ok(Sealed { sealed: ctl.seal(key, &Files { files: files.clone() })? })
}

/// Files a service writes and other machines need: everything but its objects and the setup token (kept as made).
fn tracked(rel: &str) -> bool {
    !rel.starts_with("objects/") && rel != "setup-token" && rel != "admin-token" && !rel.ends_with(".tmp")
}

fn read_tree(dir: &Path) -> IndexMap<String, String> {
    fn walk(dir: &Path, base: &Path, out: &mut IndexMap<String, String>) {
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        let mut entries: Vec<_> = rd.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let full = e.path();
            let rel = full
                .strip_prefix(base)
                .map(|r| r.components().map(|c| c.as_os_str().to_string_lossy().to_string()).collect::<Vec<_>>().join("/"))
                .unwrap_or_default();
            let Ok(ft) = e.file_type() else { continue };
            if !tracked(&format!("{rel}{}", if ft.is_dir() { "/" } else { "" })) {
                continue;
            }
            if ft.is_dir() {
                walk(&full, base, out);
            } else if ft.is_file()
                && let Ok(t) = std::fs::read_to_string(&full)
            {
                out.insert(rel, t);
            }
        }
    }
    let mut out = IndexMap::new();
    walk(dir, dir, &mut out);
    out
}

fn write_tree(dir: &Path, files: &IndexMap<String, String>) -> R<()> {
    for (rel, body) in files {
        if !tracked(rel) {
            continue;
        }
        if rel.split('/').any(|s| s.is_empty() || s == "." || s == "..") {
            return Err(err("internal", format!("bad file name in project files: {rel}")));
        }
        let mut f = dir.to_path_buf();
        for s in rel.split('/') {
            f.push(s);
        }
        if let Some(p) = f.parent() {
            std::fs::create_dir_all(p).map_err(|e| err("io", format!("{}: {e}", p.display())))?;
        }
        shadow_deploy::keys::write_private(&f, body)?;
    }
    Ok(())
}

fn snapshot(files: &IndexMap<String, String>) -> String {
    let mut v: Vec<(&String, &String)> = files.iter().collect();
    v.sort_by(|a, b| a.0.cmp(b.0));
    serde_json::to_string(&v).unwrap_or_default()
}

pub struct Imported {
    pub project: ProjectRecord,
    pub objects: usize,
    pub tokens: usize,
}

/// Bring a store that a single-project Hub served into this Hub as a project, keeping its
/// objects, Hub key, high-water marks and tokens. The old Hub must be stopped first.
pub async fn import_project(
    ctl: &Control,
    slug: &str,
    from_dir: &Path,
    from: Arc<dyn ObjectStore>,
    objects: Arc<dyn ObjectStore>,
    force: bool,
    log: &dyn Fn(&str),
) -> R<Imported> {
    let (org, name) = parse_slug(slug)?;
    if RESERVED_ORGS.contains(&org.as_str()) {
        return Err(err("usage", format!("{org} is a reserved name")));
    }
    let mut files = read_tree(from_dir);
    let (Some(server_text), true) = (files.get("server.json").cloned(), files.contains_key("hub-key.pem")) else {
        return Err(err("usage", format!("{} isn't a Hub's directory: it needs server.json and hub-key.pem", from_dir.display())));
    };
    let mut server: serde_json::Map<String, Value> = serde_json::from_str(&server_text).map_err(|e| err("usage", format!("server.json: {e}")))?;
    let tokens: Vec<TokenRecord> = server
        .get("tokens")
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| err("usage", format!("server.json tokens: {e}")))?
        .unwrap_or_default();
    server.insert("tokens".into(), json!([]));
    files.insert("server.json".into(), serde_json::to_string_pretty(&server).unwrap_or_default());
    // A fresh setup token: the old one may have been shown in the old Hub's logs.
    files.insert("setup-token".into(), random_b64(18));
    // A running old Hub would keep writing to the old store while it is copied.
    if let Some(lease) = from.get(LEASE_KEY).await.map_err(store_fail)?
        && !force
    {
        let until = serde_json::from_str::<Value>(&lease.body).ok().and_then(|v| v.get("until").and_then(Value::as_f64)).unwrap_or(0.0) as i64;
        if until > now_ms() {
            return Err(err(
                "guard",
                format!(
                    "the old Hub still holds its lease (until {}): stop it first, so nothing writes while its store is copied",
                    shadow_deploy::util::iso(until)
                ),
            ));
        }
    }
    let id = random_hex(16);
    let into = PrefixedStore::new(objects, &format!("p/{id}/"));
    let keys: Vec<String> = from.list("").await.map_err(store_fail)?.into_iter().filter(|k| !service_key(k)).collect();
    let mut copied = 0usize;
    for k in &keys {
        let Some(obj) = from.get(k).await.map_err(store_fail)? else { continue };
        if !into.put_if_absent(k, &obj.body).await.map_err(store_fail)? {
            let have = into.get(k).await.map_err(store_fail)?;
            if have.map(|h| h.body) != Some(obj.body) {
                return Err(err("conflict", format!("{k} already exists in the new project with other contents")));
            }
        }
        copied += 1;
        if copied.is_multiple_of(500) {
            log(&format!("copied {copied} of {} objects", keys.len()));
        }
    }
    log(&format!("copied {copied} objects"));
    let fkey = format!("projects/{id}/files");
    if !ctl.create(&fkey, &sealed_files(ctl, &fkey, &files)?, false).await? {
        return Err(err("internal", "project id collision; try again"));
    }
    let t2 = tokens.clone();
    ctl.update::<TokenList, _>(&format!("projects/{id}/tokens"), move |_| Ok(Some(TokenList { tokens: t2.clone() })), true).await?;
    for t in &tokens {
        ctl.create(&format!("tokens/{}", t.hash), &TokenIndex { project: id.clone() }, true).await?;
    }
    // The program in front lists it, and refuses a name already taken.
    let project = ProjectRecord { id, org, name, created: iso_now(), bucket: None };
    Ok(Imported { project, objects: copied, tokens: tokens.len() })
}

// ---------- the store service ----------

pub type UsageSink = Arc<dyn Fn(&UsageRecord) + Send + Sync>;

#[derive(Clone, Default)]
pub struct HubOptions {
    pub dir: PathBuf,
    pub public_url: Option<String>,
    /// The shared bucket. Without it, each project keeps its objects in its own directory, and one machine serves.
    pub objects: Option<Arc<dyn ObjectStore>>,
    pub no_memory: bool,
    pub gc_every_ms: Option<u64>,
    /// Offer projects' clients packs: each project's store is made format 2 when it starts here
    /// (ServeStoreOptions::packs). Registries keep loose objects.
    pub packs: bool,
    pub test_budget_ms: Option<i64>,
    pub usage_every_ms: Option<u64>,
    pub on_usage: Option<UsageSink>,
    /// The key that seals organizations' bucket keys and projects' files. Default: SHADOW_HUB_MASTER_KEY, else <dir>/master.key.
    pub master_key: Option<Vec<u8>>,
    /// For tests and private deployments only: let own buckets use http:// and private addresses.
    pub own_buckets_allow_http: bool,
    pub own_buckets_allow_private: bool,
    /// This machine's name in leases, which fly-replay routes to. Default: FLY_MACHINE_ID, else random.
    pub machine_id: Option<String>,
    pub poll_ms: Option<u64>,
    /// Stop serving a project that no request has used for this long (default 10 minutes).
    pub idle_ms: Option<i64>,
    /// How many projects may stay loaded. Past that, those that no request uses are stopped, the
    /// one used longest ago first (default: one for each 8 MiB of the machine's memory).
    pub max_loaded: Option<usize>,
    pub log: Option<Log>,
}

/// The memory to reckon with for each project that stays loaded. A small one takes less than 1 MiB,
/// one with thousands of definitions 10 to 20.
const LOADED_BYTES: u64 = 8 << 20;

/// How many projects stay loaded on a machine that doesn't say how much memory it has.
const LOADED: usize = 1024;

/// How much memory this machine has, or its container may use, where the system says (Linux).
fn machine_memory() -> Option<u64> {
    let read = |f: &str| std::fs::read_to_string(f).ok();
    let kib = read("/proc/meminfo")?.lines().find_map(|l| l.strip_prefix("MemTotal:")?.split_whitespace().next()?.parse::<u64>().ok())?;
    let limit = read("/sys/fs/cgroup/memory.max").or_else(|| read("/sys/fs/cgroup/memory/memory.limit_in_bytes"));
    let limit = limit.and_then(|l| l.trim().parse::<u64>().ok()).unwrap_or(u64::MAX);
    Some(limit.min(kib << 10))
}

/// One project or registry served on this machine while it holds its lease.
struct Running {
    sid: String,
    sig: String,
    dir: PathBuf,
    files_key: String,
    last_used: AtomicI64,
    /// Where that comes among all uses of all projects: a millisecond has room for several.
    last_use: AtomicU64,
    /// How many requests use it ([InUse]).
    users: AtomicUsize,
    svc: Shared<BoxFuture<'static, Result<Arc<ProjectService>, ShadowError>>>,
    state: tokio::sync::Mutex<FilesState>,
    /// Set once it is stopping; ready when it has stopped.
    stopped: OnceLock<Shared<BoxFuture<'static, ()>>>,
}

impl Running {
    fn used(&self) {
        static USES: AtomicU64 = AtomicU64::new(0);
        self.last_used.store(now_ms(), Ordering::SeqCst);
        self.last_use.store(USES.fetch_add(1, Ordering::SeqCst), Ordering::SeqCst);
    }
}

/// A project that a request uses, until its answer is sent: a watch stream's is for as long as
/// somebody listens. It isn't stopped meanwhile to make room for others.
struct InUse(Arc<Running>);

impl InUse {
    /// Called under the lock of [Hub::running], as is the question whether a project has users.
    fn new(r: &Arc<Running>) -> InUse {
        r.users.fetch_add(1, Ordering::SeqCst);
        r.used();
        InUse(r.clone())
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        self.0.used();
        self.0.users.fetch_sub(1, Ordering::SeqCst);
    }
}

#[derive(Default)]
struct FilesState {
    etag: String,
    last: String,
    setup_token: Option<String>,
    /// It has stopped: the folder is for whoever starts next, who may be writing in it.
    closed: bool,
}

enum Route {
    Svc(Arc<ProjectService>, InUse),
    Replay(String),
    /// No machine serves it right now, and another is about to: the client asks again.
    Moving,
}

type Made = BoxFuture<'static, R<ServeStoreOptions>>;

pub struct Hub {
    o: HubOptions,
    log: Log,
    ctl: Arc<Control>,
    multi: bool,
    pub machine_id: String,
    public_url: Arc<Mutex<String>>,
    /// What is stopping stays here until it has stopped.
    running: Mutex<HashMap<String, Arc<Running>>>,
    max_loaded: usize,
    /// Set, under `running`'s lock, once this machine is stopping: nothing starts here again.
    closing: AtomicBool,
    lease_cache: Mutex<HashMap<String, (Option<String>, i64)>>,
    meter: Meter,
    open_streams: Arc<Mutex<HashMap<String, usize>>>,
    timers: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    master: Arc<dyn Fn() -> R<Vec<u8>> + Send + Sync>,
    /// For a Hub whose people are kept elsewhere ([StoreHost]): each project's members' handles,
    /// as the caller last said, which decide who counts as human:<handle> in it.
    members: Arc<Mutex<HashMap<String, Arc<HashSet<String>>>>>,
}

// ---------- the store service alone, for a Hub kept by another program ----------

/// A project as a Hub's tests know it, and the [CodeStoreRef] the program in front of a
/// [StoreHost] hands over for it ([StoreProject::store]).
#[derive(Clone, Debug, Default)]
pub struct StoreProject {
    /// The 32-hex id its objects live under (p/<id>/) and its files are sealed for.
    pub id: String,
    pub org: String,
    pub name: String,
    /// The org's plan: its stream limit applies here.
    pub plan: Plan,
    /// Handles of the org's members: who may be named human:<handle> in the project.
    pub members: Vec<String>,
}

impl StoreProject {
    /// The project's store, as the program in front names it.
    pub fn store(&self) -> CodeStoreRef {
        CodeStoreRef {
            location: format!("p/{}/", self.id),
            state: format!("projects/{}/files", self.id),
            kind: KIND_CODE.into(),
            name: format!("{}/{}", self.org, self.name),
            owner: self.org.clone(),
            url: format!("/p/{}/{}", self.org, self.name),
            names: self.members.clone(),
            max_streams: self.plan.streams as i64,
            bucket: None,
        }
    }
}

/// Who is asking, as the program in front decided it.
#[derive(Clone, Debug, Default)]
pub struct StoreCaller {
    pub principal: String,
    pub scopes: Vec<String>,
    /// None: every environment.
    pub envs: Option<Vec<String>>,
    /// Who made the token, and so answers for it (human:<handle> or operator).
    pub by: Option<String>,
    /// The token's digest, or None for a signed-in person.
    pub token: Option<String>,
}

/// The store service behind the CodeStore effect: each store's sealed files, lease, guard,
/// environments, watch stream and pages, the stream limit and usage. Accounts, organizations,
/// projects and tokens are kept by the program in front (such as Shadow Hub), which
/// says who is asking and which store ([CodeStoreRef]) a request is for.
pub struct StoreHost {
    hub: Arc<Hub>,
}

/// The project id of a code store's ref: its objects are under p/<id>/ and its files at
/// projects/<id>/files, the only places the Hub's stores have ever been kept.
fn project_id(store: &CodeStoreRef) -> R<String> {
    let id = store.location.strip_prefix("p/").and_then(|x| x.strip_suffix('/')).unwrap_or_default();
    if id.len() != 32 || !id.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)) || store.state != format!("projects/{id}/files") {
        return Err(err(
            "usage",
            format!(
                "a store is kept at p/<id>/ with its files at projects/<id>/files, <id> being 32 lower case hex digits: {} and {}",
                store.location, store.state
            ),
        ));
    }
    Ok(id.to_string())
}

/// Which registry a registry store's ref names: None the public one (owner ""), Some(org) an
/// org's, which holds only that org's libraries.
fn registry_of(store: &CodeStoreRef) -> R<Option<String>> {
    let org = (!store.owner.is_empty()).then(|| store.owner.clone());
    let (location, state) = match &org {
        Some(o) if slug_ok(o) => (format!("r/org/{o}/"), format!("registries/org-{o}/files")),
        Some(o) => return Err(err("usage", format!("a registry's owner is lower case letters, digits and dashes: {o}"))),
        None => ("r/public/".to_string(), "registries/public/files".to_string()),
    };
    if store.location != location || store.state != state {
        return Err(err("usage", format!("this registry is kept at {location} with its files at {state}, not {} and {}", store.location, store.state)));
    }
    Ok(org)
}

/// A store's url is a path below the server's public URL: its pages put it in links.
fn url_ok(url: &str) -> R<()> {
    if !url.starts_with('/')
        || url.contains("//")
        || url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\'' | '<' | '>' | '\\' | '?' | '#'))
    {
        return Err(err("usage", format!("a store's url is a path below the server's public URL, starting with /: {url:?}")));
    }
    Ok(())
}

/// The project's name, from a code store's `name` (<org>/<name>).
fn project_name(store: &CodeStoreRef) -> String {
    store.name.rsplit('/').next().unwrap_or_default().to_string()
}

impl StoreHost {
    /// `o.public_url` is where people reach the Hub (links and the passkey relying party).
    /// Nothing listens: requests come through [StoreHost::serve].
    pub async fn open(o: HubOptions) -> R<StoreHost> {
        let (hub, _, _) = open_hub(&o).await?;
        Ok(StoreHost { hub })
    }

    pub fn machine_id(&self) -> &str {
        &self.hub.machine_id
    }

    /// Make a store's own Hub key, link secret and setup token, sealed in the control state,
    /// before the store is listed anywhere. Answers the setup token (the trust root's link).
    pub async fn create(&self, store: &CodeStoreRef) -> R<String> {
        if store.kind != KIND_CODE {
            return Err(err("usage", format!("only a code store is made this way, not a {} store", store.kind)));
        }
        let id = project_id(store)?;
        let key = format!("projects/{id}/files");
        let files = new_service_files()?;
        let setup = files.get("setup-token").cloned().unwrap_or_default();
        if !self.hub.ctl.create(&key, &sealed_files(&self.hub.ctl, &key, &files)?, false).await? {
            return Err(err("exists", "a store is already kept there"));
        }
        Ok(setup)
    }

    /// What the store's owner has stored in the Hub's bucket, on every machine (as last read,
    /// at most 10 s old), and whether the store keeps its objects in a bucket of its own instead.
    /// The program in front decides what a plan allows (and refuses writes past it).
    pub async fn usage(&self, store: &CodeStoreRef) -> R<(i64, bool)> {
        project_id(store)?;
        Ok((self.hub.meter.stored_bytes(&store.owner).await?, store.bucket.is_some()))
    }

    /// One request for a store: `sub` is the rest of the path (with its query), such as
    /// /v1/o/<key> or /setup. `store` None answers as for a store that doesn't exist. `caller` is
    /// needed for /v1/ paths.
    ///
    /// A library registry (kind `registry`) is served the same way: the program has decided who
    /// may read and write it (the Shadowlang Hub's /r/:name door), and the store's `names` are
    /// the owners the caller may publish libraries for, which the registry's write check uses.
    pub async fn serve<B: ReqBody>(&self, req: Request<B>, store: Option<&CodeStoreRef>, sub: &str, caller: Option<StoreCaller>) -> Response<Body> {
        match self.serve_kind(req, store, sub, caller).await {
            Ok(r) => r,
            Err(e) => hub_fail(&e),
        }
    }

    async fn serve_kind<B: ReqBody>(&self, req: Request<B>, store: Option<&CodeStoreRef>, sub: &str, caller: Option<StoreCaller>) -> R<Response<Body>> {
        let path = sub.split('?').next().unwrap_or(sub);
        let kind = store.map(|s| s.kind.as_str()).unwrap_or(KIND_CODE);
        if let Some(s) = store {
            url_ok(&s.url)?;
        }
        if let Some(s) = store
            && kind == KIND_REGISTRY
        {
            let org = registry_of(s)?;
            let Some(c) = caller else { return Ok(error_json(401, "auth", "missing or unknown token")) };
            let mut scopes = c.scopes;
            scopes.extend(s.names.iter().map(|o| format!("{PUBLISH}{o}")));
            let as_ = TokenRecord { id: "session".into(), hash: String::new(), principal: c.principal, scopes, envs: None, created: String::new(), by: None };
            return self.hub.registry_store_request(req, org, &s.url, path, as_).await;
        }
        if kind != KIND_CODE {
            return Err(err("usage", format!("no such kind of store: {kind}")));
        }
        // A project in its own bucket is served from there (the program keeps where, and the sealed key).
        let rec = match store {
            Some(s) => {
                let id = project_id(s)?;
                let bucket = s.bucket.as_ref().map(|b| OwnBucket {
                    address: b.address.clone(),
                    key_hint: b.key_hint.clone(),
                    sealed: (!b.sealed.is_empty()).then(|| b.sealed.clone()),
                    set: String::new(),
                });
                self.hub.members.lock().unwrap().insert(id.clone(), Arc::new(s.names.iter().cloned().collect()));
                Some(ProjectRecord { id, org: s.owner.clone(), name: project_name(s), created: String::new(), bucket })
            }
            None => None,
        };
        let as_ = caller.map(|c| {
            let (id, hash) = match c.token {
                Some(t) => (t.chars().take(8).collect(), t),
                None => ("session".to_string(), String::new()),
            };
            TokenRecord { id, hash, principal: c.principal, scopes: c.scopes, envs: c.envs, created: String::new(), by: c.by }
        });
        let limits = store.map(|s| (s.url.clone(), s.max_streams));
        self.hub.project_request(req, rec.as_ref(), path, as_, limits).await
    }

    /// Delete a project's store for good: its sealed files (Hub key, link secret, setup token,
    /// trust state), the tokens an imported single-project Hub brought, and every object under its prefix (p/<id>/ in the Hub's bucket, or its folder).
    /// A project kept in its org's own bucket leaves the objects there: the bucket is the org's,
    /// and the program in front forgets where it is and the key (hub.buckets). Answers how many objects were deleted.
    ///
    /// The program in front (the Shadowlang Hub) has decided the operator asked for this, and
    /// forgets the project's name and tokens itself. Safe to call again after a failure: each
    /// step skips what is already gone.
    ///
    /// An org's library registry is dropped the same way, when its org is deleted. The public
    /// registry never is.
    pub async fn drop_store(&self, store: &CodeStoreRef) -> R<u64> {
        if store.kind == KIND_REGISTRY {
            return match registry_of(store)? {
                Some(org) => self.drop_registry(&org).await,
                None => Err(err("guard", "the public registry is never deleted")),
            };
        }
        if store.kind != KIND_CODE {
            return Err(err("usage", format!("no such kind of store: {}", store.kind)));
        }
        let id = project_id(store)?;
        let id = id.as_str();
        let h = &self.hub;
        let sid = format!("p:{id}");
        // The sealed files go first: without them the project can't start again on any machine,
        // and a machine still serving it fails its next write-back and stops.
        let tokens_key = format!("projects/{id}/tokens");
        if let Some(list) = h.ctl.read::<TokenList>(&tokens_key).await? {
            for t in list.tokens {
                h.ctl.remove(&format!("tokens/{}", t.hash), false).await?;
            }
        }
        for k in h.ctl.list(&format!("projects/{id}/")).await? {
            h.ctl.remove(&k, false).await?;
        }
        h.stop_running(&sid).await;
        h.members.lock().unwrap().remove(id);
        h.lease_cache.lock().unwrap().remove(&sid);
        let mut deleted = 0u64;
        if store.bucket.is_none() {
            if let Some(o) = &h.o.objects {
                let store: Arc<dyn ObjectStore> = Arc::new(PrefixedStore::new(o.clone(), &format!("p/{id}/")));
                deleted += delete_all(store).await?;
            }
            let dir = project_dir(&h.o.dir, id);
            let objects = dir.join("objects");
            if h.o.objects.is_none() && objects.exists() {
                // Counted here; the folder goes as a whole below.
                deleted += DirStore::open(&objects).map_err(store_fail)?.list("").await.map_err(store_fail)?.len() as u64;
            }
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
            }
        } else {
            // Only this machine's working copy of the files: the objects stay in the org's bucket.
            let dir = project_dir(&h.o.dir, id);
            if dir.exists() {
                std::fs::remove_dir_all(&dir).map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
            }
        }
        // Tell other machines to drop what they cached of the files removed above.
        h.ctl.remove(&tokens_key, true).await?;
        (h.log)(&format!("deleted the store of project {id} ({deleted} objects)"));
        Ok(deleted)
    }

    /// Delete an org's library registry: its sealed files, its service, and every object under
    /// r/org/<org>/ (or its folder). Answers how many objects were deleted.
    async fn drop_registry(&self, org: &str) -> R<u64> {
        let h = &self.hub;
        let id = format!("org-{org}");
        let sid = format!("r:{id}");
        for k in h.ctl.list(&format!("registries/{id}/")).await? {
            h.ctl.remove(&k, false).await?;
        }
        h.stop_running(&sid).await;
        h.lease_cache.lock().unwrap().remove(&sid);
        let mut deleted = 0u64;
        let dir = self.hub.o.dir.join("registries").join(&id);
        match &h.o.objects {
            Some(o) => deleted += delete_all(Arc::new(PrefixedStore::new(o.clone(), &format!("r/org/{org}/")))).await?,
            None => {
                let objects = dir.join("objects");
                if objects.exists() {
                    deleted += DirStore::open(&objects).map_err(store_fail)?.list("").await.map_err(store_fail)?.len() as u64;
                }
            }
        }
        if dir.exists() {
            std::fs::remove_dir_all(&dir).map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
        }
        // Tell other machines to drop what they cached of the files removed above.
        h.ctl.remove(&format!("registries/{id}/files"), true).await?;
        (h.log)(&format!("deleted the library registry of org {org} ({deleted} objects)"));
        Ok(deleted)
    }

    /// `CodeStore.bucket`: a bucket of the store's own, checked and its key sealed for it; the
    /// error Response for the caller when it can't be used.
    pub async fn bucket(&self, r: CodeStoreBucketRequest) -> std::result::Result<CodeStoreBucket, Response<Body>> {
        if let Err(e) = url_ok(&r.store.url) {
            return Err(hub_fail(&e));
        }
        match self.hub.check_bucket(r).await {
            Ok(x) => x,
            Err(e) => Err(hub_fail(&e)),
        }
    }

    /// Stop every store this machine serves, writing their files back, and flush usage.
    pub async fn close(&self) {
        self.hub.close().await;
    }
}

/// How a registry caller's publishing owners ride along in its scopes (StoreHost only).
pub(crate) const PUBLISH: &str = "publish:";

/// The store service's state: control state, running services and their timers. Accounts and
/// organizations are another program's (such as Shadow Hub).
async fn open_hub(o: &HubOptions) -> R<(Arc<Hub>, Arc<Control>, Log)> {
    let log: Log = o.log.clone().unwrap_or_else(|| Arc::new(|m: &str| eprintln!("{m}")));
    let o = HubOptions { objects: o.objects.clone().map(|b| Behind::servers(b, log.clone())), ..o.clone() };
    std::fs::create_dir_all(&o.dir).map_err(|e| err("io", format!("{}: {e}", o.dir.display())))?;
    let machine_id =
        o.machine_id.clone().or_else(|| std::env::var("FLY_MACHINE_ID").ok().filter(|x| !x.is_empty())).unwrap_or_else(|| format!("m_{}", random_hex(6)));
    if !machine_ok(&machine_id) {
        return Err(err("config", format!("a machine id is letters, digits, - and _: {machine_id}")));
    }
    let ctl = open_control(&o.dir, o.objects.clone(), o.master_key.clone(), o.poll_ms, Some(log.clone()))?;
    ctl.start().await;
    // Projects can move between machines: they're served by whichever holds their lease.
    let multi = ctl.shared;
    if multi {
        if o.no_memory {
            return Err(err(
                "config",
                "a Hub with a bucket keeps each project's memory under a lease, which is how machines share projects: --no-memory isn't supported here",
            ));
        }
        // The same master key on every machine, or none of them starts.
        ctl.check_master_key().await?;
    }
    let public_url = Arc::new(Mutex::new(o.public_url.clone().unwrap_or_else(|| "http://localhost".into())));
    let meter = Meter::new(ctl.clone(), &machine_id, o.on_usage.clone());
    let d = o.dir.clone();
    let mk = o.master_key.clone();
    let l2 = log.clone();
    let master_cell: Arc<Mutex<Option<Vec<u8>>>> = Arc::new(Mutex::new(mk));
    let master: Arc<dyn Fn() -> R<Vec<u8>> + Send + Sync> = Arc::new(move || {
        let mut m = master_cell.lock().unwrap();
        if let Some(k) = m.as_ref() {
            return Ok(k.clone());
        }
        let vars: HashMap<String, String> = std::env::vars().collect();
        let lf = l2.clone();
        let k = load_master_key(&d, &vars, Some(&*lf as &dyn Fn(&str)))?;
        *m = Some(k.clone());
        Ok(k)
    });
    let hub = Arc::new(Hub {
        o: o.clone(),
        log: log.clone(),
        ctl: ctl.clone(),
        multi,
        machine_id: machine_id.clone(),
        public_url: public_url.clone(),
        running: Mutex::new(HashMap::new()),
        max_loaded: o.max_loaded.unwrap_or_else(|| machine_memory().map_or(LOADED, |m| (m / LOADED_BYTES) as usize)),
        closing: AtomicBool::new(false),
        lease_cache: Mutex::new(HashMap::new()),
        meter,
        open_streams: Arc::new(Mutex::new(HashMap::new())),
        timers: Mutex::new(vec![]),
        master,
        members: Arc::new(Mutex::new(HashMap::new())),
    });
    hub.start_timers();
    Ok((hub, ctl, log))
}

fn set_header(r: &mut Response<Body>, k: &'static str, v: &str) {
    if let Ok(v) = hyper::header::HeaderValue::from_str(v) {
        r.headers_mut().insert(k, v);
    }
}

fn error_json(status: u16, code: &str, message: &str) -> Response<Body> {
    json_res(status, &json!({ "error": { "code": code, "message": message } }))
}

/// An error as Shadow Hub answers it.
fn hub_fail(e: &ShadowError) -> Response<Body> {
    let status = match e.code.as_str() {
        "auth" => 401,
        "missing" => 404,
        "exists" => 409,
        "guard" => 403,
        "limit" => 429,
        "store" | "unavailable" => 503,
        "internal" => 500,
        _ => 400,
    };
    let mut body = json!({ "code": e.code, "message": e.message() });
    if !e.detail.is_empty() {
        body["detail"] = Value::Object(e.detail.clone());
    }
    json_res(status, &json!({ "error": body }))
}

fn too_many(wait: u64, what: &str) -> Response<Body> {
    let mut r = error_json(429, "limit", &format!("{what}; try again in {wait} s"));
    set_header(&mut r, "retry-after", &wait.to_string());
    r
}

/// The answer while a project goes from one machine to another.
fn moving() -> Response<Body> {
    let mut r = error_json(503, "unavailable", "this project is moving between Hub machines; try again in a moment");
    set_header(&mut r, "retry-after", "1");
    r
}

impl Hub {
    fn start_timers(self: &Arc<Self>) {
        let mut timers = self.timers.lock().unwrap();
        // Projects nobody has asked for in a while are let go, so their leases are free for whichever machine is asked next.
        let every = (self.idle_ms() / 4).clamp(1_000, 30_000) as u64;
        let me = Arc::downgrade(self);
        timers.push(tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_millis(every));
            t.tick().await;
            loop {
                t.tick().await;
                let Some(h) = me.upgrade() else { break };
                h.make_room();
            }
        }));
        let me = Arc::downgrade(self);
        let every = self.o.usage_every_ms.unwrap_or(60_000).max(10);
        timers.push(tokio::spawn(async move {
            let mut t = tokio::time::interval(Duration::from_millis(every));
            t.tick().await;
            loop {
                t.tick().await;
                let Some(h) = me.upgrade() else { break };
                if let Err(e) = h.meter.flush().await {
                    (h.log)(&format!("usage: {}", e.message()));
                }
            }
        }));
    }

    async fn close(self: &Arc<Self>) {
        for t in self.timers.lock().unwrap().drain(..) {
            t.abort();
        }
        if let Err(e) = self.meter.flush().await {
            (self.log)(&format!("usage: {}", e.message()));
        }
        // A request still open here must not start a store again once it has stopped: that would take
        // its lease back, and no other machine could serve it until the lease ran out.
        let all: Vec<_> = {
            let map = self.running.lock().unwrap();
            self.closing.store(true, Ordering::SeqCst);
            map.values().map(|r| self.stop(r)).collect()
        };
        join_all(all).await;
        self.ctl.stop();
    }

    // ----- running services -----

    #[allow(clippy::too_many_arguments)]
    fn start_service(
        self: &Arc<Self>,
        sid: &str,
        dir: PathBuf,
        files_key: String,
        sig: String,
        make: Arc<dyn Fn(Option<String>) -> Made + Send + Sync>,
        page_base: Arc<dyn Fn() -> String + Send + Sync>,
    ) -> Arc<Running> {
        let ctl = self.ctl.clone();
        let machine = self.machine_id.clone();
        let (d2, fk2) = (dir.clone(), files_key.clone());
        let cell: Arc<OnceLock<Arc<Running>>> = Arc::new(OnceLock::new());
        let c2 = cell.clone();
        let svc = async move {
            let run = |e: Fail| (*e).clone();
            let Some((sealed, etag)) = ctl.fresh::<Sealed>(&fk2).await.map_err(run)? else {
                return Err(ShadowError::simple("internal", format!("{fk2} has no files in the control state")));
            };
            let files = ctl.unseal::<Files>(&fk2, &sealed.sealed).map_err(run)?.files;
            // Start from the control state's files, but keep a directory-backed project's objects:
            // they live only here.
            if let Ok(rd) = std::fs::read_dir(&d2) {
                for e in rd.flatten() {
                    if e.file_name() == "objects" {
                        continue;
                    }
                    let p = e.path();
                    let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
                }
            }
            std::fs::create_dir_all(&d2).map_err(|e| ShadowError::simple("io", format!("{}: {e}", d2.display())))?;
            write_tree(&d2, &files).map_err(run)?;
            let setup_token = files.get("setup-token").cloned();
            if let Some(r) = c2.get() {
                let mut st = r.state.lock().await;
                st.etag = etag;
                st.last = snapshot(&read_tree(&d2));
                st.setup_token = setup_token.clone();
            }
            let mut opts = make(setup_token).await.map_err(run)?;
            opts.dir = d2.clone();
            opts.lease_id = Some(machine);
            ProjectService::new(opts, page_base).await.map_err(run)
        }
        .boxed()
        .shared();
        let r = Arc::new(Running {
            sid: sid.to_string(),
            sig,
            dir,
            files_key,
            last_used: AtomicI64::new(now_ms()),
            last_use: AtomicU64::new(0),
            users: AtomicUsize::new(0),
            svc: svc.clone(),
            state: tokio::sync::Mutex::new(FilesState::default()),
            stopped: OnceLock::new(),
        });
        let _ = cell.set(r.clone());
        // Once started: write this machine's changes back every 2 s, only while it serves the project.
        let me = Arc::downgrade(self);
        let rw: Weak<Running> = Arc::downgrade(&r);
        tokio::spawn(async move {
            let mut serves = svc.await.is_ok();
            let mut tick = tokio::time::interval(Duration::from_secs(2));
            tick.tick().await;
            while serves {
                tick.tick().await;
                let (Some(h), Some(r)) = (me.upgrade(), rw.upgrade()) else { return };
                serves = h.save(&r).await;
            }
            if let (Some(h), Some(r)) = (me.upgrade(), rw.upgrade()) {
                h.stop(&r).await;
            }
        });
        r
    }

    /// The service of a project once it has started. One that can't start is gone by the time this
    /// answers, and the next request tries again.
    async fn started(self: &Arc<Self>, r: &Arc<Running>) -> R<Arc<ProjectService>> {
        let svc = r.svc.clone().await;
        if svc.is_err() {
            self.stop(r).await;
        }
        Ok(svc?)
    }

    /// [Hub::push] what has changed. Whether this machine still serves the project.
    async fn save(&self, r: &Running) -> bool {
        self.push(r, false).await.unwrap_or_else(|e| {
            (self.log)(&format!("{}: could not save its files: {}", r.sid, e.message()));
            true
        })
    }

    /// Write this machine's changes back, only while it serves the project. A failed
    /// compare-and-swap means another machine took it over.
    async fn push(&self, r: &Running, force: bool) -> R<bool> {
        let svc = r.svc.clone().await?;
        if self.multi && !svc.leader() {
            return Ok(false);
        }
        let mut st = r.state.lock().await;
        if st.closed {
            return Ok(false);
        }
        let now = read_tree(&r.dir);
        let snap = snapshot(&now);
        if snap == st.last && !force {
            return Ok(true);
        }
        let mut all = now;
        if let Some(t) = &st.setup_token {
            all.insert("setup-token".into(), t.clone());
        }
        let body = serde_json::to_string(&sealed_files(&self.ctl, &r.files_key, &all)?).unwrap_or_default();
        let tag = self.ctl.store.put_if_match(&r.files_key, &body, Some(&st.etag)).await.map_err(store_fail)?;
        let Some(tag) = tag else {
            (self.log)(&format!("{}: another machine has taken this over", r.sid));
            return Ok(false);
        };
        st.etag = tag;
        st.last = snap;
        Ok(true)
    }

    /// Stop serving a project: write its files back and give its lease up. Ready when that is done;
    /// it goes on whether or not somebody waits, and only once however many ask.
    fn stop(self: &Arc<Self>, r: &Arc<Running>) -> Shared<BoxFuture<'static, ()>> {
        let start = || {
            let (h, r) = (self.clone(), r.clone());
            let stopping = tokio::spawn({
                let (h, r) = (h.clone(), r.clone());
                async move {
                    // One that is starting still takes its lease.
                    let Ok(svc) = r.svc.clone().await else { return };
                    h.save(&r).await;
                    r.state.lock().await.closed = true;
                    svc.close().await;
                }
            });
            let stopped = async move {
                // However that ended, the project can start again.
                let _ = stopping.await;
                h.running.lock().unwrap().remove(&r.sid);
            };
            let stopped = stopped.boxed().shared();
            tokio::spawn(stopped.clone());
            stopped
        };
        r.stopped.get_or_init(start).clone()
    }

    /// Stop a project if it runs here.
    async fn stop_running(self: &Arc<Self>, sid: &str) {
        let stopped = self.running.lock().unwrap().get(sid).map(|r| self.stop(r));
        if let Some(stopped) = stopped {
            stopped.await;
        }
    }

    /// Stop projects that no request uses: those nobody has asked for in a while and, when more
    /// than the limit are loaded, the ones used longest ago.
    fn make_room(self: &Arc<Self>) {
        let map = self.running.lock().unwrap();
        let loaded: Vec<_> = map.values().filter(|r| r.stopped.get().is_none()).collect();
        let over = loaded.len().saturating_sub(self.max_loaded);
        let mut unused: Vec<_> = loaded.into_iter().filter(|r| r.users.load(Ordering::SeqCst) == 0).collect();
        unused.sort_by_key(|r| r.last_use.load(Ordering::SeqCst));
        let idle_since = now_ms() - self.idle_ms();
        for (i, r) in unused.iter().enumerate() {
            if i < over || r.last_used.load(Ordering::SeqCst) < idle_since {
                drop(self.stop(r));
            }
        }
    }

    fn idle_ms(&self) -> i64 {
        self.o.idle_ms.unwrap_or(600_000)
    }

    /// Another machine's live lease on a store, by its machine id.
    async fn holder_of(&self, sid: &str, store: &dyn ObjectStore) -> Option<String> {
        if let Some((h, at)) = self.lease_cache.lock().unwrap().get(sid).cloned()
            && now_ms() - at < 500
        {
            return h;
        }
        let mut holder = None;
        if let Ok(Some(cur)) = store.get(LEASE_KEY).await
            && let Ok(l) = serde_json::from_str::<Value>(&cur.body)
            && let (Some(h), Some(until)) = (l.get("holder").and_then(Value::as_str), l.get("until").and_then(Value::as_f64))
            && h != self.machine_id
            && until as i64 + 2_000 > now_ms()
        {
            holder = Some(h.to_string());
        }
        self.lease_cache.lock().unwrap().insert(sid.to_string(), (holder.clone(), now_ms()));
        holder
    }

    async fn route(
        self: &Arc<Self>,
        sid: &str,
        sig: &str,
        start: impl FnOnce() -> Arc<Running>,
        lease_store: impl Fn() -> R<Arc<dyn ObjectStore>>,
    ) -> R<Route> {
        let used = loop {
            let found = self.running.lock().unwrap().get(sid).map(InUse::new);
            if let Some(used) = found {
                if used.0.stopped.get().is_none() && used.0.sig == sig {
                    let svc = self.started(&used.0).await?;
                    if !self.multi || svc.leader() {
                        return Ok(Route::Svc(svc, used));
                    }
                }
                // It starts again only once it has stopped: both would write in its folder.
                self.stop(&used.0).await;
                continue;
            }
            if self.multi
                && let Some(h) = self.holder_of(sid, lease_store()?.as_ref()).await
            {
                return Ok(Route::Replay(h));
            }
            // Two requests may race here: the first one in starts the service, the other waits for it.
            let mut map = self.running.lock().unwrap();
            if map.contains_key(sid) {
                continue;
            }
            if self.closing.load(Ordering::SeqCst) {
                return Ok(Route::Moving);
            }
            let r = start();
            let used = InUse::new(&r);
            map.insert(sid.to_string(), r);
            break used;
        };
        let svc = self.started(&used.0).await?;
        if self.multi {
            if !svc.leader() {
                // Another machine won the race for the lease.
                self.stop(&used.0).await;
                self.lease_cache.lock().unwrap().remove(sid);
                let holder = self.holder_of(sid, lease_store()?.as_ref()).await;
                return Ok(holder.map_or(Route::Moving, Route::Replay));
            }
            // A machine that has just taken a project over rewrites its files, so the previous holder's next write fails and it stops.
            self.push(&used.0, true).await?;
        }
        self.make_room();
        Ok(Route::Svc(svc, used))
    }

    fn own_store(&self, p: &ProjectRecord) -> R<Arc<dyn ObjectStore>> {
        let b = p.bucket.as_ref().ok_or_else(|| err("internal", "no bucket"))?;
        let Some(sealed) = &b.sealed else {
            return Err(err("unavailable", format!("{}/{}'s bucket key was removed; an admin of {} can set one again", p.org, p.name, p.org)));
        };
        let key = open_key(&(self.master)()?, &bucket_binding(&p.id), &b.address, sealed)?;
        Ok(Behind::projects(Arc::new(open_own_bucket(&b.address, &key)?)))
    }

    fn project_store(&self, p: &ProjectRecord) -> R<Option<Arc<dyn ObjectStore>>> {
        if p.bucket.is_some() {
            return Ok(Some(self.own_store(p)?));
        }
        Ok(self.o.objects.clone().map(|o| Arc::new(PrefixedStore::new(o, &format!("p/{}/", p.id))) as Arc<dyn ObjectStore>))
    }

    async fn route_project(self: &Arc<Self>, p: &ProjectRecord, at: &str) -> R<Route> {
        let sid = format!("p:{}", p.id);
        let sig = serde_json::to_string(&p.bucket).unwrap_or_default();
        let me = self.clone();
        let p2 = p.clone();
        let make: Arc<dyn Fn(Option<String>) -> Made + Send + Sync> = Arc::new(move |setup_token: Option<String>| {
            let h = me.clone();
            let p = p2.clone();
            async move {
                // Addresses can change what they resolve to: check again each time the project starts.
                if let Some(b) = &p.bucket {
                    check_bucket_address(&b.address, h.o.own_buckets_allow_private, h.o.own_buckets_allow_http).await?;
                }
                let store = h.project_store(&p)?;
                let (members, pid) = (h.members.clone(), p.id.clone());
                let log = h.log.clone();
                let tag = format!("[{}/{}] ", p.org, p.name);
                Ok(ServeStoreOptions {
                    objects_dir: if store.is_some() { None } else { Some(project_dir(&h.o.dir, &p.id).join("objects")) },
                    objects: store,
                    no_memory: h.o.no_memory,
                    gc_every_ms: h.o.gc_every_ms,
                    packs: h.o.packs,
                    test_budget_ms: Some(h.o.test_budget_ms.unwrap_or(30_000)),
                    // Tokens are the Hub's (the control state), checked before a request reaches the project.
                    no_admin_token: true,
                    setup_token,
                    // The trust root is made on the setup page only, and the link goes to a signed-in person
                    // (or the operator's first admin token), never to a token an org minted for an agent or app.
                    no_root_by_token: true,
                    setup_link_for: Some(Arc::new(|t: &TokenRecord| t.id == "session" || t.principal == "admin")),
                    // Changes are recorded under the caller's own name (or an agent's), and keys are enrolled under members' handles.
                    no_free_signer: true,
                    human_principal: Some(Arc::new(move |principal: String| {
                        let known = members.lock().unwrap().get(&pid).cloned().unwrap_or_default();
                        async move { principal.strip_prefix("human:").is_some_and(|handle| known.contains(handle)) }.boxed()
                    })),
                    log: Some(Arc::new(move |m: &str| log(&format!("{tag}{m}")))),
                    ..Default::default()
                })
            }
            .boxed()
        });
        let url = self.public_url.clone();
        let at = at.to_string();
        let base: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(move || format!("{}{at}", url.lock().unwrap()));
        let dir = project_dir(&self.o.dir, &p.id);
        let files_key = format!("projects/{}/files", p.id);
        let me = self.clone();
        let (sid2, sig2) = (sid.clone(), sig.clone());
        let me2 = self.clone();
        let p3 = p.clone();
        self.route(
            &sid,
            &sig,
            move || me.start_service(&sid2, dir, files_key, sig2, make, base),
            move || me2.project_store(&p3)?.ok_or_else(|| err("internal", "no store")),
        )
        .await
    }

    /// Library registries: the public one at /r/public, and each organization's private one at /r/<org>.
    async fn route_registry(self: &Arc<Self>, org: Option<String>, at: &str) -> R<Route> {
        let id = match &org {
            Some(o) => format!("org-{o}"),
            None => "public".into(),
        };
        let files_key = format!("registries/{id}/files");
        if self.ctl.read::<Value>(&files_key).await?.is_none() {
            self.ctl.create(&files_key, &sealed_files(&self.ctl, &files_key, &new_service_files()?)?, false).await?;
        }
        let prefix = match &org {
            Some(o) => format!("r/org/{o}/"),
            None => "r/public/".into(),
        };
        let dir = self.o.dir.join("registries").join(&id);
        let me = self.clone();
        let (org2, prefix2, dir2) = (org.clone(), prefix.clone(), dir.clone());
        let make: Arc<dyn Fn(Option<String>) -> Made + Send + Sync> = Arc::new(move |_| {
            let h = me.clone();
            let org = org2.clone();
            let prefix = prefix2.clone();
            let dir = dir2.clone();
            async move {
                let log = h.log.clone();
                let tag = format!("[registry {}] ", org.clone().unwrap_or_else(|| "public".into()));
                let o3 = org.clone();
                Ok(ServeStoreOptions {
                    registry: Some(org.map_or(RegistryOf::Everyone, RegistryOf::Org)),
                    objects: h.o.objects.clone().map(|o| Arc::new(PrefixedStore::new(o, &prefix)) as Arc<dyn ObjectStore>),
                    objects_dir: if h.o.objects.is_some() { None } else { Some(dir.join("objects")) },
                    no_memory: h.o.no_memory,
                    no_admin_token: true,
                    write_check: Some(Arc::new(move |tok: TokenRecord, key: String, body: String| {
                        let org = o3.clone();
                        async move {
                            // The program that keeps the people said which orgs this caller publishes for.
                            let Some(_) = tok.principal.strip_prefix("human:") else {
                                return Err(err("guard", "publishing needs a signed-in person (shadow hub login)"));
                            };
                            let orgs: HashSet<String> = tok.scopes.iter().filter_map(|s| s.strip_prefix(PUBLISH)).map(str::to_string).collect();
                            registry_write_check(org.as_deref(), &key, &body, &orgs)
                        }
                        .boxed()
                    })),
                    log: Some(Arc::new(move |m: &str| log(&format!("{tag}{m}")))),
                    ..Default::default()
                })
            }
            .boxed()
        });
        let url = self.public_url.clone();
        let at = at.to_string();
        let base: Arc<dyn Fn() -> String + Send + Sync> = Arc::new(move || format!("{}{at}", url.lock().unwrap()));
        let sid = format!("r:{id}");
        let me = self.clone();
        let sid2 = sid.clone();
        let objects = self.o.objects.clone();
        self.route(
            &sid,
            "",
            move || me.start_service(&sid2, dir, files_key, String::new(), make, base),
            move || objects.clone().map(|o| Arc::new(PrefixedStore::new(o, &prefix)) as Arc<dyn ObjectStore>).ok_or_else(|| err("internal", "no bucket")),
        )
        .await
    }

    /// Send a request on to the machine that serves its project (Fly replays it there), or ask the client to retry.
    fn replay(&self, req_headers: &hyper::HeaderMap, holder: &str) -> Response<Body> {
        if req_headers.contains_key("fly-replay-src") || !machine_ok(holder) {
            return moving();
        }
        let mut r = error_json(409, "unavailable", &format!("this project is served by Hub machine {holder}"));
        set_header(&mut r, "fly-replay", &format!("instance={holder}"));
        r
    }

    // ----- requests -----

    /// A request for a project's store once the door is passed: `as_` is who is asking for /v1/
    /// paths, and `at` where the store is reached (its pages' links) and how many watch streams
    /// its owner may hold open, as the program in front gave them. A project that doesn't exist
    /// (None) gets pages and errors that look the same as a real one's.
    pub(crate) async fn project_request<B: ReqBody>(
        self: &Arc<Self>,
        req: Request<B>,
        project: Option<&ProjectRecord>,
        sub: &str,
        as_: Option<TokenRecord>,
        at: Option<(String, i64)>,
    ) -> R<Response<Body>> {
        let sub = sub.to_string();
        if !sub.starts_with("/v1/") && project.is_none() {
            // Pages look the same whether or not the project exists; their calls fail the way a bad link does.
            let m = req.method().clone();
            if m == hyper::Method::GET && (sub == "/setup" || sub.starts_with("/approve/") || sub.starts_with("/enroll/")) {
                return Ok(page());
            }
            if m == hyper::Method::POST && sub.starts_with("/ui/") {
                return Ok(error_json(401, "auth", "this link is not valid"));
            }
            let mut r = Response::new(full("not found\n"));
            *r.status_mut() = StatusCode::NOT_FOUND;
            set_header(&mut r, "content-type", "text/plain");
            return Ok(r);
        }
        let project = project.cloned().ok_or_else(|| err("missing", "no such project"))?;
        let (url, max_streams) = at.ok_or_else(|| err("internal", "a store's request came without where it is reached"))?;
        let inner = sub.clone();
        if !sub.starts_with("/v1/") {
            let r = self.route_project(&project, &url).await?;
            return Ok(match r {
                Route::Replay(h) => self.replay(req.headers(), &h),
                Route::Moving => moving(),
                Route::Svc(svc, used) => {
                    let mut res = svc.handle(req, &inner, as_).await;
                    if self.multi {
                        set_header(&mut res, "shadow-machine", &self.machine_id);
                    }
                    sending(res, used, None)
                }
            });
        }
        let as_ = as_.ok_or_else(|| err("auth", "missing or unknown token"))?;
        let org = project.org.clone();
        // Request rates and storage caps are the program in front's to apply; what is counted here (and the stream limit) is the store's.
        let write = req.method() != hyper::Method::GET && req.method() != hyper::Method::HEAD;
        // Storage in an org's own bucket is theirs to pay for; only the Hub's bucket counts toward the plan.
        let own = project.bucket.is_some();
        let r = self.route_project(&project, &url).await?;
        let (svc, used) = match r {
            Route::Replay(h) => return Ok(self.replay(req.headers(), &h)),
            Route::Moving => return Ok(moving()),
            Route::Svc(s, used) => (s, used),
        };
        self.meter.add(&org, if write { "writes" } else { "reads" }, 1);
        let in_bytes: i64 = req.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0);
        self.meter.add(&org, "bytesIn", in_bytes);
        let mut stream_slot = None;
        if inner == "/v1/watch" {
            let n = *self.open_streams.lock().unwrap().get(&org).unwrap_or(&0);
            if n as i64 >= max_streams {
                return Ok(too_many(30, &format!("{org} has {n} watch streams open, the most it may")));
            }
            self.open_streams.lock().unwrap().insert(org.clone(), n + 1);
            stream_slot = Some(StreamSlot { streams: self.open_streams.clone(), org: org.clone(), since: now_ms() });
        }
        static PROMOTE: OnceLock<Regex> = OnceLock::new();
        let t0 = re(&PROMOTE, r"^/v1/envs/[^/]+/promote$").is_match(&inner).then(now_ms);
        let mut res = svc.handle(req, &inner, Some(as_)).await;
        if self.multi {
            set_header(&mut res, "shadow-machine", &self.machine_id);
        }
        if let Some(t0) = t0 {
            self.meter.add(&org, "promoteMs", now_ms() - t0);
        }
        // Count what goes back out, once the body is sent (or dropped).
        let ok = res.status() == StatusCode::OK;
        let count = Counted { hub: Arc::downgrade(self), org, out: 0, stored: (write && !own && ok).then_some(in_bytes), slot: stream_slot };
        Ok(sending(res, used, Some(count)))
    }

    /// Check a bucket for a project to keep its objects in, or a new key for the bucket it is
    /// in, and seal the key for it. Only a new, empty project moves, and only to an empty
    /// bucket that overlaps none of `taken`, so no data is left behind or shared. The program
    /// keeps what this answers, and the project is served from there from its next request.
    async fn check_bucket(&self, r: CodeStoreBucketRequest) -> R<std::result::Result<CodeStoreBucket, Response<Body>>> {
        let id = project_id(&r.store)?;
        let address = r.address.trim().to_string();
        let key = BucketKey { access_key_id: r.access_key_id, secret_access_key: r.secret_access_key };
        if key.access_key_id.is_empty() || key.secret_access_key.is_empty() || key.access_key_id.len() > 256 || key.secret_access_key.len() > 1024 {
            return Err(err("usage", "give address, accessKeyId and secretAccessKey"));
        }
        check_bucket_address(&address, self.o.own_buckets_allow_private, self.o.own_buckets_allow_http).await?;
        let canon = canonical_bucket(&address);
        let current = r.store.bucket.as_ref();
        let rotating = current.is_some_and(|b| canonical_bucket(&b.address) == canon);
        if let Some(b) = current
            && !rotating
        {
            return Err(err("guard", format!("this project already lives in {}; moving it to another bucket isn't supported yet", b.address)));
        }
        let theirs = open_own_bucket(&address, &key)?;
        if !rotating {
            // Only a project with nothing in it yet moves, so no data is left behind in the Hub's bucket.
            let here: Arc<dyn ObjectStore> = match &self.o.objects {
                Some(o) => Arc::new(PrefixedStore::new(o.clone(), &r.store.location)),
                None => Arc::new(DirStore::open(project_dir(&self.o.dir, &id).join("objects")).map_err(store_fail)?),
            };
            if here.list("").await.map_err(store_fail)?.iter().any(|k| !service_key(k)) {
                return Err(err("guard", "this project already has data in the Hub's bucket; only a new, empty project can move to its own bucket"));
            }
        }
        let failed: Vec<_> = shadow_store::check::check_store(&theirs, 8, true).await.into_iter().filter(|x| !x.ok).collect();
        if !failed.is_empty() {
            let f: Vec<Value> = failed.iter().map(|x| json!({ "step": x.step, "detail": x.detail })).collect();
            return Ok(Err(json_res(
                400,
                &json!({ "error": { "code": "usage", "message": "the bucket failed the Hub's checks", "detail": { "failed": f } } }),
            )));
        }
        // After the checks (which need the key), so naming a bucket you can't open learns nothing.
        if r.taken.iter().any(|t| buckets_overlap(t, &address)) {
            return Err(err("exists", "another project already uses this bucket or a prefix overlapping it"));
        }
        if !rotating && theirs.list("").await.map_err(store_fail)?.iter().any(|k| !service_key(k)) {
            return Err(err("guard", "the bucket already has objects under that prefix; give an empty bucket or a new prefix"));
        }
        let hint: String = key.access_key_id.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
        let sealed = seal_key(&(self.master)()?, &bucket_binding(&id), &address, &key)?;
        (self.log)(&format!(
            "{} {}{}",
            if rotating { "a new key for" } else { "moved" },
            r.store.name,
            if rotating { "'s bucket" } else { " to its own bucket" }
        ));
        Ok(Ok(CodeStoreBucket { address, key_hint: hint, sealed }))
    }

    /// A registry request whose caller another program (the Shadowlang Hub) already decided.
    async fn registry_store_request<B: ReqBody>(
        self: &Arc<Self>,
        req: Request<B>,
        org: Option<String>,
        at: &str,
        sub: &str,
        as_: TokenRecord,
    ) -> R<Response<Body>> {
        let read = req.method() == hyper::Method::GET || req.method() == hyper::Method::HEAD;
        let (svc, used) = match self.route_registry(org.clone(), at).await? {
            Route::Replay(h) => return Ok(self.replay(req.headers(), &h)),
            Route::Moving => return Ok(moving()),
            Route::Svc(s, used) => (s, used),
        };
        self.meter.add(org.as_deref().unwrap_or("_public"), if read { "reads" } else { "writes" }, 1);
        let mut res = svc.handle(req, sub, Some(as_)).await;
        if self.multi {
            set_header(&mut res, "shadow-machine", &self.machine_id);
        }
        Ok(sending(res, used, None))
    }
}

/// What a registry holds and who may write each part, for a caller who publishes for `orgs`
/// (member or above in each).
fn registry_write_check(org: Option<&str>, key: &str, body: &str, orgs: &HashSet<String>) -> R<()> {
    let can_publish = |owner: &str| orgs.contains(owner);
    if let Some(o) = org
        && !can_publish(o)
    {
        return Err(err("guard", format!("publishing to {o}'s registry needs member in {o}")));
    }
    // Code, namespaces, docs and doc maps (a release carries its docs) and publisher keys are
    // named by their hash; anyone who may publish may add them.
    if key.starts_with("defs/")
        || key.starts_with("ns/")
        || key.starts_with("docs/")
        || key.starts_with("docmaps/")
        || key.starts_with("keys/")
        || key.starts_with("assets/")
    {
        return Ok(());
    }
    static OWNER: OnceLock<Regex> = OnceLock::new();
    if key.starts_with("releases/") {
        let rel: Value = serde_json::from_str(body).map_err(|_| err("guard", format!("{key}: not a release")))?;
        let named = rel.pointer("/release/name").and_then(Value::as_str).is_some_and(|n| re(&OWNER, r"^([a-z0-9-]+)/[a-z0-9-]+$").is_match(n));
        if !named {
            return Err(err("guard", format!("{key}: a release on Shadow Hub is named <org>/<name>")));
        }
        return Ok(());
    }
    static PKG: OnceLock<Regex> = OnceLock::new();
    if let Some(m) = re(&PKG, r"^(?:pkgs/([a-z0-9-]+)/[a-z0-9-]+/(?:owner|versions/[^/]+)|handoffs/([a-z0-9-]+)/[a-z0-9-]+/[^/]+)$").captures(key) {
        let owner = m.get(1).or(m.get(2)).map(|x| x.as_str().to_string()).unwrap_or_default();
        if let Some(o) = org
            && owner != o
        {
            return Err(err("guard", format!("{o}'s registry holds only {o}/ libraries")));
        }
        if !can_publish(&owner) {
            return Err(err("guard", format!("only members of {owner} can publish {owner}/ libraries")));
        }
        return Ok(());
    }
    Err(err("guard", format!("{key}: a registry holds releases, code, docs and publisher keys only")))
}

/// An open watch stream, counted against its org's plan until it closes.
struct StreamSlot {
    streams: Arc<Mutex<HashMap<String, usize>>>,
    org: String,
    since: i64,
}

/// Bytes sent back, metered when the body is done.
struct Counted {
    hub: Weak<Hub>,
    org: String,
    out: i64,
    stored: Option<i64>,
    slot: Option<StreamSlot>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        if let Some(s) = &self.slot {
            let mut m = s.streams.lock().unwrap();
            let n = m.get(&s.org).copied().unwrap_or(1);
            m.insert(s.org.clone(), n.saturating_sub(1));
        }
        let Some(h) = self.hub.upgrade() else { return };
        h.meter.add(&self.org, "bytesOut", self.out);
        if let Some(b) = self.stored {
            h.meter.store(&self.org, b);
        }
        if let Some(s) = &self.slot {
            h.meter.add(&self.org, "streamSeconds", ((now_ms() - s.since) as f64 / 1000.0).round() as i64);
        }
    }
}

/// An answer on its way out. Its project is in use, and its bytes are counted, until it is sent
/// (or dropped).
struct Sending {
    inner: Body,
    done: Option<(InUse, Option<Counted>)>,
}

fn sending(res: Response<Body>, used: InUse, count: Option<Counted>) -> Response<Body> {
    res.map(|inner| BodyExt::boxed(Sending { inner, done: Some((used, count)) }))
}

impl hyper::body::Body for Sending {
    type Data = Bytes;
    type Error = Infallible;
    fn poll_frame(mut self: std::pin::Pin<&mut Self>, cx: &mut std::task::Context<'_>) -> std::task::Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let p = std::pin::Pin::new(&mut self.inner).poll_frame(cx);
        if let std::task::Poll::Ready(Some(Ok(f))) = &p
            && let Some(d) = f.data_ref()
            && let Some((_, Some(c))) = self.done.as_mut()
        {
            c.out += d.len() as i64;
        }
        if let std::task::Poll::Ready(None) = &p {
            self.done.take();
        }
        p
    }
    fn is_end_stream(&self) -> bool {
        self.inner.is_end_stream()
    }
    fn size_hint(&self) -> hyper::body::SizeHint {
        self.inner.size_hint()
    }
}
