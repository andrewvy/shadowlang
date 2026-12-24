//! Opening a local workspace: a store directory, a key directory and config.json.

use crate::flags::quoted;
use serde_json::{Map, Value, json};
use shadow_codebase::Codebase;
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::log::Log;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::keys::expand_home;
use shadow_deploy::util::handle;
use shadow_deploy::{Keyring, Sign, SshKeygenSigner};
use shadow_store::bucket::{is_bucket_url, open_bucket};
use shadow_store::cache::{CachedStore, cache_dir_for};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use shadow_tools::folder;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub type Error = Box<ShadowError>;
pub type R<T> = Result<T, Error>;

pub fn err(code: &str, message: impl Into<String>) -> Error {
    Box::new(ShadowError::simple(code, message))
}

pub fn err_help(code: &str, message: impl Into<String>, id: &str, help: &[&str]) -> Error {
    Box::new(ShadowError::new(code, message, None, Map::new(), DiagParts::default().id(id).help(help.iter().map(|h| Help::msg(*h)).collect())))
}

/// The environment `shadow init` creates, and the one commands use when none is named.
pub const DEV_ENV: &str = "dev";

pub struct Workspace {
    pub root: PathBuf,
    pub store: Arc<dyn ObjectStore>,
    /// The Hub, when the store is one (for approval and setup links).
    pub hub: Option<Arc<HttpStore>>,
    pub envs: Environments,
    pub identity: String,
    /// config.json as read, kept whole so fields this build does not know survive a write.
    pub config: Map<String, Value>,
}

impl Workspace {
    /// The branch that this folder works on: what a command is about when it names none.
    pub fn branch(&self) -> &str {
        folder::branch(&self.config)
    }
}

pub fn env_var(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

/// Where a project of the current folder is kept, whether there is one or not.
pub fn root_here() -> PathBuf {
    match std::env::var_os("SHADOW_HOME") {
        Some(h) => PathBuf::from(h),
        None => std::env::current_dir().unwrap_or_default().join(".shadow"),
    }
}

/// Where the project that a command is about is kept: the current folder's, or that of the nearest
/// folder above it which has one. Without one, where the current folder would keep it.
pub fn workspace_root() -> PathBuf {
    let here = root_here();
    if std::env::var_os("SHADOW_HOME").is_some() || here.exists() {
        return here;
    }
    root_above().filter(|root| is_mine(root)).unwrap_or(here)
}

/// The project of the nearest folder above this one that has one. The home folder and what is above
/// it don't count: every folder in it would be part of a project that was made there by mistake.
pub fn root_above() -> Option<PathBuf> {
    let here = std::env::current_dir().and_then(std::fs::canonicalize).ok()?;
    let home = home().and_then(|home| std::fs::canonicalize(home).ok());
    let inside = here.ancestors().take_while(|dir| home.as_deref() != Some(dir));
    inside.skip(1).map(|dir| dir.join(".shadow")).find(|root| root.join("store").exists() || root.join("config.json").exists())
}

pub fn home() -> Option<PathBuf> {
    env_var("HOME").or_else(|| env_var("USERPROFILE")).map(PathBuf::from)
}

/// Whether this user made it. What someone else put above this folder says which store and whose
/// code the commands in here work with, so it is not taken for the user's own project.
#[cfg(unix)]
pub fn is_mine(root: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: geteuid takes nothing and always succeeds.
    std::fs::metadata(root).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
}

/// Windows lets everyone make folders at the top of a drive, so only the home folder's are sure.
#[cfg(not(unix))]
pub fn is_mine(root: &Path) -> bool {
    let home = home().and_then(|home| std::fs::canonicalize(home).ok());
    home.is_some_and(|home| std::fs::canonicalize(root).is_ok_and(|root| root.starts_with(home)))
}

/// The folder whose project is kept in `root`, as a sentence begins with it.
pub fn folder_of(root: &Path) -> String {
    let dir = if root.ends_with(".shadow") { root.parent().unwrap_or(root) } else { root };
    let here = std::env::current_dir().and_then(std::fs::canonicalize).ok();
    if here.is_some() && here == std::fs::canonicalize(dir).ok() { "This folder".into() } else { dir.display().to_string() }
}

/// There is no project to work with.
pub fn no_project() -> Error {
    const MAKE: &str = "make one here with `shadow init`";
    const WHY: &str = if cfg!(unix) { "another user made it" } else { "it is outside your home folder" };
    if let Some(home) = std::env::var_os("SHADOW_HOME") {
        let says = format!("there is no project in {}, which SHADOW_HOME names", Path::new(&home).display());
        return err_help("missing", says, "S0504", &["make one there with `shadow init`"]);
    }
    match root_above() {
        Some(root) => {
            let anyway = format!("to use it all the same, set SHADOW_HOME={}", root.display());
            err_help("missing", format!("{} has a project, but {WHY}", folder_of(&root)), "S0504", &[&anyway, MAKE])
        }
        None => err_help("missing", "there is no project in this folder or one above it", "S0504", &[MAKE]),
    }
}

pub fn read_config(root: &Path) -> Map<String, Value> {
    std::fs::read_to_string(root.join("config.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| match v {
            Value::Object(m) => Some(m),
            _ => None,
        })
        .unwrap_or_default()
}

pub fn write_config(root: &Path, c: &Map<String, Value>) -> R<()> {
    std::fs::create_dir_all(root).map_err(|e| err("io", format!("{}: {e}", root.display())))?;
    let text = serde_json::to_string_pretty(c).unwrap_or_default() + "\n";
    put(&root.join("config.json"), text.as_bytes())
}

/// Have a file say this, at once: nobody reads half of it meanwhile.
pub fn put(path: &Path, bytes: &[u8]) -> R<()> {
    let part = path.with_extension(format!("{}.part", std::process::id()));
    let done = std::fs::write(&part, bytes).and_then(|()| std::fs::rename(&part, path));
    done.map_err(|e| {
        let _ = std::fs::remove_file(&part);
        err("io", format!("{}: {e}", path.display()))
    })
}

/// Have the folder whose workspace is `root` work on a branch from now on.
pub fn work_on(root: &Path, branch: &str) -> R<()> {
    let mut config = read_config(root);
    folder::set_branch(&mut config, branch);
    write_config(root, &config)
}

fn cfg_str<'a>(c: &'a Map<String, Value>, k: &str) -> Option<&'a str> {
    c.get(k).and_then(Value::as_str)
}

pub fn store_token(root: &Path, url: &str) -> Option<String> {
    env_var("SHADOW_STORE_TOKEN")
        .or_else(|| std::fs::read_to_string(root.join("store-token")).ok().map(|t| t.trim().to_string()).filter(|t| !t.is_empty()))
        // A Shadow Hub project, signed in with `shadow hub login`: act as yourself, with your org role.
        .or_else(|| crate::hubaccount::hub_token_for(url, "p"))
}

pub enum Opened {
    Plain(Arc<dyn ObjectStore>),
    Hub(Arc<HttpStore>),
}

pub fn open_store(root: &Path, url: Option<&str>) -> R<Opened> {
    match url {
        None => {
            let dir = root.join("store");
            Ok(Opened::Plain(Arc::new(DirStore::open(&dir).map_err(|e| err("store", format!("{}: {e}", dir.display())))?)))
        }
        Some(u) if is_bucket_url(u) => {
            let vars: HashMap<String, String> = std::env::vars().collect();
            Ok(Opened::Plain(Arc::new(open_bucket(u, &vars).map_err(|e| err("store", e.to_string()))?)))
        }
        Some(u) => {
            let allow = env_var("SHADOW_ALLOW_HTTP").as_deref() == Some("1");
            Ok(Opened::Hub(Arc::new(HttpStore::new(u, store_token(root, u), allow).map_err(|e| err("config", e.to_string()))?)))
        }
    }
}

pub fn open_workspace(root: Option<PathBuf>, identity: Option<&str>) -> R<Workspace> {
    open_workspace_with(root, identity, Data::Beside, Ok)
}

/// Where the apps' data is that isn't in a table: files, events, jobs and the like.
#[derive(Clone, Copy, PartialEq)]
pub enum Data {
    /// With the code, if that is in this folder too. Else beside the databases, in `.shadow/data`.
    Beside,
    /// In a store of its own that somebody named, which the workspace's is wrapped to use.
    Named,
}

/// The app's own data store (SHADOW_DATA or --data): a bucket address or a folder.
pub fn open_data_store(address: &str) -> R<Arc<dyn ObjectStore>> {
    if is_bucket_url(address) {
        let vars: HashMap<String, String> = std::env::vars().collect();
        return Ok(Arc::new(open_bucket(address, &vars).map_err(|e| err("store", e.to_string()))?));
    }
    if address.contains("://") {
        return Err(err("config", format!("the data store must be a bucket or a folder, not {address}")));
    }
    let dir = shadow_deploy::keys::expand_home(address);
    Ok(Arc::new(DirStore::open(&dir).map_err(|e| err("store", format!("{}: {e}", dir.display())))?))
}

/// The data store behind a lease (`--data-lease`): while this process holds `hub/lease` in it, it
/// is the store's only writer, so what it has read or written stays true and is answered from
/// memory (crate shadow-codestore's CoherentStore, as the Hub keeps each project's store). Without
/// the lease (another server holds it) reads go to the store and writes are refused until it is free.
pub async fn lease_data_store(store: Arc<dyn ObjectStore>, log: &Log) -> Arc<shadow_codestore::coherent::CoherentStore> {
    let id = env_var("FLY_MACHINE_ID").filter(|x| !x.is_empty());
    let o = shadow_codestore::coherent::CoherentOptions { id, log: Some(log.clone()), ..Default::default() };
    let c = shadow_codestore::coherent::CoherentStore::new(store, o);
    if !c.start().await {
        log.warn("another server holds the data store's lease: reads go to the store, writes wait until it is free");
    }
    c
}

/// The workspace's code is in its own folder on this disk (no SHADOW_STORE, no `store` in its
/// config), not in a Hub or bucket across a network.
pub fn code_is_local(root: Option<&Path>) -> bool {
    let root = root.map(Path::to_path_buf).unwrap_or_else(workspace_root);
    env_var("SHADOW_STORE").is_none() && cfg_str(&read_config(&root), "store").is_none()
}

/// Like open_workspace, with the code's store wrapped by `wrap` (used to serve through a kept copy).
pub fn open_workspace_with(
    root: Option<PathBuf>,
    identity: Option<&str>,
    data: Data,
    wrap: impl FnOnce(Arc<dyn ObjectStore>) -> R<Arc<dyn ObjectStore>>,
) -> R<Workspace> {
    let root = root.unwrap_or_else(workspace_root);
    let config = read_config(&root);
    open_configured(root, config, identity, data, wrap)
}

/// The workspace in `root` as `config` describes it, which need not be what is saved there yet
/// (`shadow hub use` works on a project before the folder is switched to it).
pub fn open_configured(
    root: PathBuf,
    config: Map<String, Value>,
    identity: Option<&str>,
    data: Data,
    wrap: impl FnOnce(Arc<dyn ObjectStore>) -> R<Arc<dyn ObjectStore>>,
) -> R<Workspace> {
    let url = env_var("SHADOW_STORE").or_else(|| cfg_str(&config, "store").map(str::to_string));
    let (store, hub): (Arc<dyn ObjectStore>, Option<Arc<HttpStore>>) = match open_store(&root, url.as_deref())? {
        Opened::Plain(s) => (s, None),
        Opened::Hub(h) => (h.clone(), Some(h)),
    };
    // A store across a network keeps a local copy of its immutable objects (shadow_store::cache).
    // `hub` stays the Hub itself (environment calls, watch); the codebase and environments read
    // through the cache, and a kept copy (`shadow serve --data`) wraps the cached store.
    let store: Arc<dyn ObjectStore> = match &url {
        Some(u) if env_var("SHADOW_NO_CACHE").as_deref() != Some("1") => Arc::new(CachedStore::new(store, cache_dir_for(&root, u))),
        _ => store,
    };
    // A bucket or folder may hold its code in packs (format 2, `shadow store upgrade`), and a Hub
    // may offer pack endpoints (its /v1/info says so); over the cache, so packs are kept on disk.
    let store: Arc<dyn ObjectStore> = shadow_store::packed::packed(store);
    let store = wrap(store)?;
    let store: Arc<dyn ObjectStore> = match data {
        Data::Beside if url.is_some() => {
            let folder = root.join("data");
            Arc::new(shadow_server::Apart::new(store, &folder).map_err(|e| err("store", format!("{}: {e}", folder.display())))?)
        }
        _ => store,
    };
    let mut cb = Codebase::new(store.clone());
    cb.check_pins_with(shadow_libs::wrong_pins);
    // Code on this disk: an edit reads the namespace index kept beside it and loads only what
    // it reaches (SHADOW_NO_INDEX=1 loads everything, as before).
    if url.is_none() && env_var("SHADOW_NO_INDEX").as_deref() != Some("1") {
        cb.set_index_dir(Some(root.join("cache").join("nsindex")));
    }
    let keys = Keyring::new(root.join("keys"), store.clone())?;
    let trust_root = env_var("SHADOW_TRUST_ROOT").or_else(|| cfg_str(&config, "trustRoot").map(str::to_string));
    let who = identity
        .map(str::to_string)
        .or_else(|| env_var("SHADOW_AS"))
        .or_else(|| cfg_str(&config, "identity").map(str::to_string))
        .unwrap_or_else(|| "human:local".into());
    let hub_key = env_var("SHADOW_HUB_KEY").or_else(|| cfg_str(&config, "hubKey").map(str::to_string));
    // Behind a Hub, environment changes are one call each, made next to the bucket.
    let remote: Option<Arc<dyn shadow_deploy::env::RemoteEnvs>> = match &hub {
        Some(h) if env_var("SHADOW_LOCAL_PROMOTE").as_deref() != Some("1") => Some(h.clone()),
        _ => None,
    };
    let opts = EnvOptions { trust_root, hub_key: hub_key.map(Some), remote, ..Default::default() };
    Ok(Workspace { root, store, hub, envs: Environments::new(cb, keys, opts), identity: who, config })
}

pub struct Init {
    pub ws: Workspace,
    /// Whether there was none before.
    pub new: bool,
    pub created_dev: bool,
}

/// Create a workspace: branch `main` with std pinned, a signing key, and a relaxed `dev`
/// environment that grants every reversible effect. Running it again changes nothing.
pub async fn init_workspace(root: Option<PathBuf>, dev_env: bool, std_lib: bool) -> R<Init> {
    let root = root.unwrap_or_else(workspace_root);
    std::fs::create_dir_all(&root).map_err(|e| err("io", format!("{}: {e}", root.display())))?;
    // A new workspace on this disk keeps its code in packs (format 2, docs/storage.md): a few
    // files instead of one per definition, which matters where opening a file is slow (Windows).
    // SHADOW_STORE_FORMAT=1 keeps loose objects, readable by builds before format 2.
    if code_is_local(Some(&root))
        && env_var("SHADOW_STORE_FORMAT").as_deref() != Some("1")
        && let Opened::Plain(store) = open_store(&root, None)?
        && store.get("refs/ns/main").await.map_err(|e| err("store", e.to_string()))?.is_none()
    {
        shadow_store::packed::upgrade(store).await.map_err(|e| err("store", e.to_string()))?;
    }
    let mut ws = open_workspace(Some(root), None)?;
    let (new, created_dev) = fill_workspace(&mut ws, dev_env, std_lib).await?;
    Ok(Init { ws, new, created_dev })
}

/// What a new codebase starts with, as far as this one lacks it: branch `main` with std pinned,
/// your key, and a relaxed `dev`. Returns whether it made `main` and whether it made `dev`.
pub async fn fill_workspace(ws: &mut Workspace, dev_env: bool, std_lib: bool) -> R<(bool, bool)> {
    let new = ws.envs.cb.get_branch("main").await?.is_none();
    if new {
        ws.envs.cb.init().await?;
        if std_lib {
            shadow_libs::add_std(&mut ws.envs.cb, "main", &ws.identity).await?;
        }
    }
    ws.envs.keys.ensure(&ws.identity).await?;
    let mut created_dev = false;
    if dev_env && ws.envs.get(DEV_ENV).await?.is_none() {
        // Every reversible effect, except ones newer than the Hubs a workspace may still talk to:
        // a Hub that doesn't know an effect refuses an environment granting it (grant those with
        // `shadow env set dev --grant ...`).
        let grants: Vec<String> = shadow_lang::core::tables()
            .effects
            .iter()
            .filter(|(n, e)| e.reversible && shadow_lang::core::grantable(n) && !NEWER_EFFECTS.contains(&n.as_str()))
            .map(|(n, _)| n.clone())
            .collect();
        let who = ws.identity.clone();
        ws.envs.create(DEV_ENV, None, Some(grants), None, &who).await?;
        let ns = ws.envs.cb.ns_hash_of("main").await?;
        ws.envs.promote(DEV_ENV, &ns, &who, PromoteOptions::default()).await?;
        created_dev = true;
    }
    Ok((new, created_dev))
}

/// Effects `init` does not grant `dev` by default (see above).
const NEWER_EFFECTS: &[&str] = &["Config", "RateLimit", "CodeStore", "Objects", "Seal", "Secrets", "Workflows", "Durable"];

/// Remember the trust root (and Hub key) the first time this workspace sees one. A server that ran
/// for months read its `config.json` long ago, so nothing else in the file is touched.
pub async fn remember_trust_root(ws: &mut Workspace) {
    let trust = ws.envs.trust().await.ok().flatten();
    let mut seen = Vec::new();
    if cfg_str(&ws.config, "hubKey").is_none()
        && env_var("SHADOW_HUB_KEY").is_none()
        && let Ok(Some(k)) = ws.envs.hub(trust.as_deref()).await
    {
        seen.push(("hubKey", json!(k)));
    }
    if cfg_str(&ws.config, "trustRoot").is_none()
        && env_var("SHADOW_TRUST_ROOT").is_none()
        && let Some(t) = trust
    {
        seen.push(("trustRoot", json!(t.root)));
    }
    if seen.is_empty() {
        return;
    }
    let mut now = read_config(&ws.root);
    for (k, v) in seen {
        let v = now.entry(k).or_insert(v).clone();
        ws.config.insert(k.into(), v);
    }
    let _ = write_config(&ws.root, &now);
}

pub fn human_keys(ws: &Workspace) -> Map<String, Value> {
    ws.config.get("humanKeys").and_then(Value::as_object).cloned().unwrap_or_default()
}

/// The signer for a human approval on this machine: a security key through ssh-keygen, from
/// --key or config.humanKeys; under a development trust root only, a software key.
pub async fn human_signer(ws: &mut Workspace, principal: &str, key_file: Option<&str>) -> R<Box<dyn Sign>> {
    let file = key_file.map(str::to_string).or_else(|| human_keys(ws).get(principal).and_then(Value::as_str).map(str::to_string));
    if let Some(f) = file {
        return Ok(Box::new(SshKeygenSigner::new(principal, &expand_home(&f).to_string_lossy())?));
    }
    let trust = ws.envs.trust().await?;
    if trust.is_some_and(|t| t.dev) && ws.envs.keys.has(principal) {
        return Ok(Box::new(ws.envs.keys.load(principal)?));
    }
    let who = quoted(principal.strip_prefix("human:").unwrap_or(principal));
    let help = [
        format!("`--key ~/.ssh/id_ed25519_sk` names it, and `shadow key use {who} ~/.ssh/id_ed25519_sk` does for good"),
        "a passkey approves on the page that the change is shown on".into(),
    ];
    Err(err_help("auth", format!("no security key of {} is known here", handle(principal)), "S0603", &[&help[0], &help[1]]))
}
