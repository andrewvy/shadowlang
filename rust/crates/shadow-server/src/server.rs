//! HTTP runtime. A node holds no deployment: it
//! follows the environment pointer, picks the entry hash for the route, and runs it.
//! A request is pinned to the version it started on, so a promote in the middle of
//! a request changes nothing for that request.
//!
//! The pointer is kept in memory. Each request starts a read of it in the background
//! (one at a time), a timer reads it every second, and a push reads it at once (a
//! promote made by this process, or POST /.well-known/shadow/refresh). Before a
//! request's first write (any effect other than a read), the server makes sure the
//! pointer has not moved since the request arrived; if it did, nothing has been
//! written yet and the request starts again on the new version.
//!
//! Each request's evaluation runs in a coroutine on an evaluation thread
//! (crate::pool): waiting on the store or the network holds no thread.

use crate::defs::ServerDefs;
use crate::dev::{DEV_PATH, Dev};
use crate::events::{Delivered, EventHub, HOLE_MS};
use crate::files::Saved;
use crate::handler::{LiveHandler, Log, Uploads, files_in, now_ms, rand36};
use crate::kept::KeptStore;
use crate::live::{LiveIo, LiveSession, Step, SubChange};
use crate::own::{Own, sentence};
use crate::pool::Pool;
use crate::wire::{BODY_METHODS, LiveSpec, MAX_BODY, MAX_UPLOAD, StreamSpec, parse_multipart, render, render_as};
use bytes::Bytes;
use futures::future::{BoxFuture, FutureExt, Shared};
use futures::{SinkExt, StreamExt};
use http_body_util::{BodyExt, Full, StreamBody, combinators::BoxBody};
use hyper::body::{Frame, Incoming};
use hyper::header::{HeaderName, HeaderValue};
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::{TokioExecutor, TokioIo};
use shadow_codebase::places::{Told, lines, to_json};
use shadow_codebase::{Codebase, is_store_err};
use shadow_core::ast::{Def, ExprKind, Type};
use shadow_core::hash::short_hash;
use shadow_core::log::{Level, Line};
use shadow_core::nested;
use shadow_core::text::counted;
use shadow_db::{Database, SqlTables, told};
use shadow_deploy::env::Environments;
use shadow_deploy::gc::FileParts;
use shadow_deploy::look::Look;
use shadow_deploy::records::EnvRecord;
use shadow_lang::core::walk_type;
use shadow_runtime::atomic::Transaction;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{
    BACKGROUND_FUEL, BUSY, Deadline, Defs, EffectHandler, Error, READ_OPS, REQUEST_MS, Runtime, RuntimeOptions, TIMEOUT, request_of, rt_error,
};
use shadow_runtime::html::live_page;
use shadow_runtime::http::{Answers, answers, error_code, error_to_response, http_error, make_request, says_nothing, type_tag_of};
use shadow_runtime::multipart;
use shadow_runtime::receive::{self, Incoming as BodySource, Part};
use shadow_runtime::router::{RouteSettings, Routing, not_now, timed_out};
use shadow_runtime::rules;
use shadow_runtime::value::{Fields, Value, parse_int};
use shadow_store::ObjectStore;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::convert::Infallible;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role, WebSocketConfig, frame::coding::CloseCode};

pub const REFRESH_PATH: &str = "/.well-known/shadow/refresh";
/// GET: what this server serves, and whether it can reach the Hub.
pub const HEALTH_PATH: &str = "/.well-known/shadow/health";
/// How long the write of a request waits while this server makes the tables ready for a newer
/// version. When another server does, the Postgres driver's transactions wait as long.
const WRITE_WAITS: Duration = Duration::from_secs(20);
/// How the log begins to say why the server stays on a version though there is a newer one.
pub const NOT_NEWEST: &str = "not serving the newest version";

/// How many recipes that pages link may wait to be made.
const RECIPES_WAITING: usize = 1000;
/// How long one that failed isn't tried again, whoever asks: as long as a page keeps what it shows
/// in its place.
const RECIPE_REST: Duration = Duration::from_secs(60);
pub(crate) const RESTART: &str = "restart";

pub struct ServeOptions {
    /// The address to listen on.
    pub host: String,
    pub port: u16,
    /// How often to look for events published on other machines.
    pub poll_ms: u64,
    /// Most open event streams and sockets at once.
    pub max_streams: usize,
    /// How often to read the pointer again in the background.
    pub pointer_ms: u64,
    /// Evaluation threads (0: one per CPU).
    pub eval_threads: usize,
    /// Pull and keep: the store passed to `serve` is this one, and each verified record is kept in the app's own store.
    pub kept: Option<Arc<KeptStore>>,
    /// Keep typed tables in this SQL database (a driver's connection) instead of the
    /// store. Before serving a version, the server migrates its tables there in one
    /// transaction (shadow-db). The server opens the engine itself, so migrations load
    /// code the way requests do.
    pub db: Option<Box<dyn Database>>,
    /// The Hub the store is served by: it tells this server the moment the pointer moves or an
    /// event is published (GET /v1/watch). The timers stay as a safety net.
    pub watch: Option<Arc<shadow_store::http::HttpStore>>,
    /// Serve HTTP/2 over TLS with this certificate, and HTTP/1.1 on the same port.
    pub tls: Option<Tls>,
    /// Keep cookies Secure even for plain-HTTP requests to a loopback address: for a server
    /// that only a proxy on this machine reaches (the Hub's own pages), where the browser's
    /// side of the connection is HTTPS.
    pub always_secure_cookies: bool,
    /// The header a proxy in front of this server puts the caller's address in (on Fly:
    /// fly-client-ip). `Request.clientIp` reads it, and only it; without one, the socket's peer.
    pub client_ip_header: Option<String>,
    /// Operator settings `Config.get` answers (`shadow serve --config name=value`, SHADOW_CONFIG_*).
    pub config: shadow_runtime::handlers::Config,
    /// How often this server looks for schedule runs and jobs that other servers left it (0: it
    /// runs none). Those it knows of itself it starts when they are due.
    pub background_ms: u64,
    /// Most schedule runs and jobs this server runs at once.
    pub background_concurrency: usize,
    /// What serves the `CodeStore` effect (`shadow serve --code-store`): crate shadow-codestore's store service.
    pub code_store: Option<Arc<dyn crate::codestore::CodeStoreHost>>,
    /// What the `Objects` effect reads and writes (`shadow serve --objects <bucket or folder>`).
    pub objects: Option<Arc<dyn shadow_store::ObjectStore>>,
    /// Where the `Seal` effect's master key comes from (SHADOW_MASTER_KEY, --master-key-file).
    pub master_key: Option<shadow_runtime::seal::MasterKey>,
    /// This environment's private key (an X-Wing seed, base64), which opens the secrets its
    /// record names (SHADOW_ENV_KEY).
    pub env_key: Option<String>,
    /// The file that has it, when `env_key` doesn't. It is read each time there are secrets to
    /// open, so a key that comes later needs no restart.
    pub env_key_file: Option<PathBuf>,
    /// The most memory the code of one request, live view step or job may hold
    /// (`shadow serve --request-memory`); None for no limit. Counted only in a program whose
    /// allocator is `shadow_runtime::memory::Counting`, as `shadow` is.
    pub request_memory: Option<usize>,
    /// How long a request may run where no `Layer.timeout` says otherwise, in ms.
    pub request_ms: i64,
    /// Whether a page that says what went wrong also says why, to a browser on this machine: for an
    /// environment that somebody develops in.
    pub explain: bool,
    /// Whether open pages are loaded again when another version is served, and show what is wrong
    /// with the newest one: for whoever is writing it.
    pub follow: bool,
    /// The Hub that is told what this server serves.
    pub tells: Option<crate::tells::Tells>,
}

impl Default for ServeOptions {
    fn default() -> Self {
        ServeOptions {
            host: "0.0.0.0".into(),
            port: 8080,
            poll_ms: 500,
            max_streams: 1000,
            pointer_ms: 1000,
            eval_threads: 0,
            kept: None,
            db: None,
            watch: None,
            tls: None,
            always_secure_cookies: false,
            client_ip_header: None,
            config: Default::default(),
            background_ms: 1000,
            background_concurrency: 16,
            code_store: None,
            objects: None,
            master_key: None,
            env_key: None,
            env_key_file: None,
            request_memory: Some(shadow_runtime::memory::DEFAULT_LIMIT),
            request_ms: REQUEST_MS,
            explain: false,
            follow: false,
            tells: None,
        }
    }
}

/// The pointer as last read and verified.
#[derive(Clone)]
pub struct Held {
    pub etag: String,
    pub rec: Arc<EnvRecord>,
}

pub(crate) type Read = Result<Option<Held>, String>;
pub(crate) type ReadFut = Shared<BoxFuture<'static, Read>>;

pub(crate) struct State {
    pub(crate) env: String,
    pub(crate) store: Arc<dyn ObjectStore>,
    pub(crate) envs: tokio::sync::Mutex<Environments>,
    pub(crate) defs: ServerDefs,
    pub(crate) handler: Arc<LiveHandler>,
    pub(crate) hub: Arc<EventHub>,
    pub(crate) uploads: Arc<Uploads>,
    pub(crate) pool: Arc<Pool>,
    pub(crate) log: Log,
    pub(crate) held: watch::Sender<Option<Held>>,
    pub(crate) check: Mutex<Option<(Instant, ReadFut)>>,
    pub(crate) pushed: Mutex<Option<Shared<BoxFuture<'static, ()>>>>,
    pub(crate) open: AtomicUsize,
    pub(crate) max_streams: usize,
    pub(crate) stop: watch::Sender<bool>,
    pub(crate) rt: tokio::runtime::Handle,
    pub(crate) kept: Option<Arc<KeptStore>>,
    pub(crate) tables: Option<Arc<SqlTables>>,
    /// Held while tables go to another version's shapes, until that version serves.
    migrating: tokio::sync::Mutex<()>,
    /// Where that is done, away from requests: a database in a file keeps the thread that waits for
    /// it. The connections that are opened there live as long as this does.
    aside: OnceLock<Arc<Pool>>,
    /// Whether that takes long.
    slow: watch::Sender<bool>,
    pub(crate) migration_failed: Mutex<Option<MigrationFailed>>,
    /// The etag of the newest record, while this server is too old for what that asks of it.
    too_old: Mutex<Option<String>>,
    pub(crate) always_secure_cookies: bool,
    client_ip_header: Option<String>,
    pub(crate) assets: crate::assets::AssetCache,
    /// Recipes this server has noted as linked (so each is written once), and those it is making.
    pub(crate) linked: Mutex<HashSet<String>>,
    pub(crate) realizing: Mutex<HashSet<String>>,
    /// Long-lived things kept open between requests, such as a driver's connection pool, by key
    /// (shadow_runtime::resources): shared by every version served that uses the same one.
    pub(crate) resources: Arc<shadow_runtime::resources::Resources>,
    env_key: Option<String>,
    env_key_file: Option<PathBuf>,
    request_memory: Option<usize>,
    request_ms: i64,
    explain: bool,
    dev: Option<Dev>,
    /// The secrets that last failed to open, by their fingerprint, and why. That is logged once.
    secrets_failed: Mutex<Option<(String, String)>>,
    /// The record as last read, which this server may not serve (yet): its etag and its number.
    newest: Mutex<Option<(String, Option<i64>)>>,
    /// The address it listens on, once it does.
    pub(crate) listens: OnceLock<SocketAddr>,
}

/// A version whose tables could not be made what it needs.
pub(crate) struct MigrationFailed {
    /// Its record.
    etag: String,
    /// When to try once more. With a new record that is at once.
    again: Instant,
    /// Why, as this server's log says it, and for others.
    message: String,
    told: Option<String>,
}

/// How long a server waits at least before it tries once more to make a version's tables.
const MIGRATION_RETRY: Duration = Duration::from_secs(10);
/// The same as a part of what the last try took: a try can keep requests from writing.
const MIGRATION_REST: u32 = 20;
/// How long making a version's tables takes before the store is told that a server is at it, and
/// requests go on with the version before.
const MIGRATION_LONG: Duration = Duration::from_secs(1);

fn same_version(a: &EnvRecord, b: &EnvRecord) -> bool {
    a.ns == b.ns && a.entries.iter().eq(b.entries.iter())
}

pub(crate) fn error_id() -> String {
    let iso = shadow_deploy::util::iso(now_ms());
    let digits: String = iso.chars().filter(|c| !matches!(c, '-' | ':' | '.' | 'T' | 'Z')).take(14).collect();
    format!("{digits}-{}", rand36())
}

impl State {
    pub(crate) fn current(&self) -> Option<Held> {
        self.held.borrow().clone()
    }

    /// Load a version's code before any request runs on it, and what its promote made for it. Fails only when
    /// a newer version of Shadowlang made that code, and this server can't run it.
    async fn warm(&self, rec: &EnvRecord) -> Result<(), Error> {
        if rec.ns.is_none() {
            return Ok(());
        }
        let entries: Vec<String> = rec.entries.values().cloned().collect();
        let warmed = match self.defs.warm(&entries).await {
            Err(e) if e.code == "newer" => return Err(e),
            r => r,
        };
        // The outputs promote made for the version's static recipes: noted, and their files read
        // ahead of requests like the assets.
        let mut envs = self.envs.lock().await;
        let (outputs, recipes) = match envs.outputs(rec).await {
            Ok(outputs) => (outputs, vec![]),
            Err(e) => {
                self.log.warn(format!("this server makes the files itself that the promote made for its pages: {}", e.message()));
                let recipes = envs.recipes_of(rec).await;
                (vec![], recipes.map_err(|e| self.log.warn(format!("finding out which those are failed: {}", e.message()))).unwrap_or_default())
            }
        };
        drop(envs);
        let files = {
            let mut made = self.handler.made.write().unwrap();
            made.recipes.extend(recipes.into_iter().map(|d| (d.hex().to_string(), d)));
            made.add(&outputs)
        };
        for sha in files {
            if let Err(e) = self.store.get(&shadow_runtime::handlers::cache_output_key(&sha)).await {
                self.log.warn(format!("reading output {} ahead of requests failed ({e})", &sha[..12.min(sha.len())]));
            }
        }
        // Read every asset the version declares, so pull and keep holds them before the swap.
        for sha in self.defs.asset_shas() {
            if let Err(e) = self.store.get(&shadow_core::asset::asset_key(&sha)).await {
                self.log.warn(format!("reading asset {} ahead of requests failed ({e})", &sha[..12]));
            }
        }
        match warmed {
            Ok(true) => {}
            Ok(false) => {
                // An older promote wrote none: write it, so the next machine to start loads fast.
                let defs = self.defs.clone();
                self.rt.spawn(async move {
                    let _ = defs.put_bundle(&entries).await;
                });
            }
            Err(e) => self.log.warn(format!(
                "loading code for {} ahead of requests failed ({}); it loads as requests need it",
                short_hash(rec.ns.as_deref().unwrap_or_default()),
                e.text
            )),
        }
        Ok(())
    }

    /// Why this server stays on what it serves though its environment has a newer record: it needs
    /// an `update`, or it couldn't change its `tables` or open the `secrets`.
    pub(crate) fn stays(&self) -> Option<&'static str> {
        let (newest, _) = self.newest.lock().unwrap().clone()?;
        if self.current().is_some_and(|h| h.etag == newest) {
            None
        } else if self.too_old.lock().unwrap().as_ref() == Some(&newest) {
            Some("update")
        } else if self.migration_failed.lock().unwrap().as_ref().is_some_and(|f| f.etag == newest) {
            Some("tables")
        } else {
            self.secrets_failed.lock().unwrap().as_ref().map(|_| "secrets")
        }
    }

    /// The same in words, if there is more to say about it.
    pub(crate) fn why(&self) -> Option<String> {
        // Before the lock below: `stays` takes it too.
        if self.stays() != Some("tables") {
            return None;
        }
        self.migration_failed.lock().unwrap().as_ref()?.told.clone()
    }

    /// The same for whoever is at this machine, who may read all of it.
    fn held_back(&self) -> Option<String> {
        Some(match self.stays()? {
            "tables" => self.migration_failed.lock().unwrap().as_ref()?.message.clone(),
            "secrets" => self.secrets_failed.lock().unwrap().as_ref()?.1.clone(),
            _ => "it needs a newer version of Shadowlang".into(),
        })
    }

    /// The number of the newest record that it has read.
    pub(crate) fn newest(&self) -> Option<i64> {
        self.newest.lock().unwrap().as_ref()?.1
    }

    /// This is the newest record. Only its number is read here: the rest may ask for a newer server.
    fn note_newest(&self, etag: &str, record: &str) {
        #[derive(serde::Deserialize)]
        struct Numbered {
            seq: i64,
        }
        let mut newest = self.newest.lock().unwrap();
        if newest.as_ref().is_none_or(|(had, _)| had != etag) {
            *newest = Some((etag.into(), serde_json::from_str(record).ok().map(|r: Numbered| r.seq)));
        }
    }

    /// The key that opens the environment's secrets: the one it was started with, or what is in
    /// its file by now.
    fn private_key(&self) -> shadow_deploy::Result<Option<String>> {
        let Some(file) = self.env_key_file.as_ref().filter(|_| self.env_key.is_none()) else { return Ok(self.env_key.clone()) };
        match std::fs::read_to_string(file) {
            Ok(key) => Ok(Some(key.trim().to_string()).filter(|k| !k.is_empty())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(shadow_deploy::err("io", format!("can't read {}: {e}", file.display()))),
        }
    }

    /// This server is too old for the record with this etag, so it stays on what it serves.
    fn too_old(&self, etag: &str, why: &Error) -> Read {
        *self.too_old.lock().unwrap() = Some(etag.to_string());
        let on = self.current().and_then(|h| h.rec.ns.clone()).map_or("nothing".into(), |n| short_hash(&n));
        self.log.error(format!("{NOT_NEWEST}: {}; the server stays on {on} until it is updated", why.text));
        Ok(self.current())
    }

    /// Migrate on swap: bring the SQL tables to the version's shapes before any request
    /// runs on it. If that fails, nothing changed in the database and the server keeps
    /// the version it serves, until it tries again or the pointer moves.
    async fn prepare_tables(&self, etag: &str, rec: &EnvRecord) -> bool {
        let (Some(tables), Some(ns)) = (self.tables.clone(), rec.ns.clone()) else { return true };
        if self.migration_failed.lock().unwrap().as_ref().is_some_and(|f| f.etag == etag && Instant::now() < f.again) {
            self.serve_before(etag, rec).await;
            return false;
        }
        let on = || self.current().and_then(|h| h.rec.ns.clone()).map(|n| short_hash(&n));
        let t0 = Instant::now();
        let entries = self.defs.with_named_tables(&ns, &rec.entries).await;
        let (at, to, before, after) = (tables.clone(), ns.clone(), rec.history.clone(), rec.rolled_back.clone());
        let work = move || entries.and_then(|e| at.prepare(&e, &to, &before, &after));
        let mut work = std::pin::pin!(self.aside.get_or_init(|| Pool::new(1)).run(work));
        let r = match tokio::time::timeout(MIGRATION_LONG, &mut work).await {
            Ok(r) => r,
            Err(_) => {
                self.serve_before(etag, rec).await;
                let until = on().map(|on| format!(", and the server stays on {on} until then")).unwrap_or_default();
                self.log.info(format!("making the tables ready for {} takes a while{until}", short_hash(&ns)));
                self.slow.send_replace(true);
                let to = ns.clone();
                let _ = self.pool.run(move || tables.takes_long(&to)).await;
                let r = work.await;
                self.slow.send_replace(false);
                r
            }
        };
        match r.unwrap_or_else(|e| Err(rt_error("runtime", e))) {
            Ok(steps) => {
                for s in steps.iter().filter(|s| s.action != "kept") {
                    if let Some(says) = &s.says {
                        let because = s.because.as_ref().map(|e| format!(" ({e})")).unwrap_or_default();
                        self.log.write(Line::new(Level::Info, format!("table {}: {says}{because}", s.table)).with("table", &*s.table));
                        continue;
                    }
                    let rows = s.rows.map(|n| {
                        let mut out = format!(" ({n} row{}", if n == 1 { "" } else { "s" });
                        if s.restored > 0 {
                            out += &format!(", {} with kept fields given back", s.restored);
                        }
                        if s.kept > 0 {
                            out += &format!(", {} with fields kept for the way back", s.kept);
                        }
                        out + ")"
                    });
                    let did = match (s.action, &s.from) {
                        ("rewritten", _) => "rewritten with the columns of this build".into(),
                        (action, Some(from)) => format!("{action} from {} to {}", short_hash(from), short_hash(&s.to)),
                        (action, None) => format!("{action} as {}", short_hash(&s.to)),
                    };
                    let made = format!("table {} {did}{} for {}", s.table, rows.unwrap_or_default(), short_hash(&ns));
                    self.log.write(Line::new(Level::Info, made).with("table", &*s.table));
                }
                *self.migration_failed.lock().unwrap() = None;
                true
            }
            Err(e) => {
                let at = self.defs.places(&ns, &e).await;
                let message = format!("{}{}", e.message(), below(&at));
                self.serve_before(etag, rec).await;
                let mut f = self.migration_failed.lock().unwrap();
                if f.as_ref().is_none_or(|f| f.etag != etag || f.message != message) {
                    let stays = on().unwrap_or_else(|| "nothing".into());
                    let version = short_hash(&ns);
                    let why =
                        format!("not serving {version}: migrating its tables failed, so nothing changed and the server stays on {stays}: {}", e.message());
                    self.log.write(traced(Line::new(Level::Error, why), &e, &at));
                }
                let again = Instant::now() + MIGRATION_RETRY.max(t0.elapsed() * MIGRATION_REST);
                *f = Some(MigrationFailed { etag: etag.into(), again, message, told: told(&e) });
                false
            }
        }
    }

    /// A server that has only started has no version to stay on while the tables can't be made
    /// ready for this one, or not yet. The one that they are at does, if the environment came
    /// from there: whatever ran last on them served that.
    async fn serve_before(&self, etag: &str, rec: &EnvRecord) {
        let (None, Some(tables)) = (self.current(), self.tables.clone()) else { return };
        let Ok(Ok(Some(at))) = self.pool.run(move || tables.version()).await else { return };
        let was = match self.envs.lock().await.before(rec, &at).await {
            Ok(Some(was)) => was,
            Ok(None) => return,
            Err(e) => return self.log.warn(format!("{} can't be served meanwhile: {}", short_hash(&at), e.message())),
        };
        if self.warm(&was).await.is_ok() && self.open_secrets(&was).await {
            // It is no record of its own, so whoever reads the pointer next finds another.
            if let Ok(was) = self.with_its_settings(was).await {
                self.hold(Held { etag: format!("before {etag}"), rec: Arc::new(was) });
            }
        }
    }

    /// The record with the settings that its own router gives its routes. What it says itself is for people to look at: they
    /// approve its code, and that alone. Err if the store didn't answer.
    async fn with_its_settings(&self, mut rec: EnvRecord) -> Result<EnvRecord, String> {
        rec.route_settings = None;
        if let Some(router) = rec.entries.get(shadow_runtime::router::ROUTER).cloned() {
            let defs = self.defs.clone();
            let routes = self.pool.run(move || shadow_runtime::router::routes_by(Arc::new(defs), &router)).await?;
            match routes {
                Ok(routes) => rec.route_settings = Some(routes.into_iter().filter(|r| !r.settings.is_empty()).map(|r| (r.key, r.settings)).collect()),
                Err(e) if is_store_err(&e) => return Err(e.message()),
                Err(e) => self.log.error(format!("its routes go without their settings, as its router can't be read: {}", e.message())),
            }
        }
        Ok(rec)
    }

    /// Serve this, unless a newer one is by now.
    fn hold(&self, new: Held) {
        self.held.send_if_modified(|h| match h {
            Some(x) if new.rec.seq < x.rec.seq => false,
            _ => {
                *h = Some(new);
                true
            }
        });
    }

    /// Open the secrets that the record names, before it is served. A secret that can't be fetched,
    /// checked or opened keeps the last good version serving, as a failed migration does.
    async fn open_secrets(&self, rec: &EnvRecord) -> bool {
        let fp = shadow_deploy::secrets::SecretSet::fingerprint_of(rec);
        if self.handler.secrets.read().unwrap().fingerprint == fp {
            return true;
        }
        match shadow_deploy::secrets::SecretSet::load(self.store.as_ref(), &self.env, rec, || self.private_key()).await {
            Ok(set) => {
                if !set.names().is_empty() {
                    self.log.info(format!("opened {}: {}", counted(set.names().len(), "secret"), set.names().join(", ")));
                }
                *self.handler.secrets.write().unwrap() = Arc::new(set);
                *self.secrets_failed.lock().unwrap() = None;
                true
            }
            Err(e) => {
                let mut f = self.secrets_failed.lock().unwrap();
                if f.as_ref().is_none_or(|(failed, _)| *failed != fp) {
                    let on = self.current().and_then(|h| h.rec.ns.clone()).map_or("nothing".into(), |ns| short_hash(&ns));
                    self.log.error(format!("{NOT_NEWEST}: {}; the server stays on {on}", e.message()));
                    *f = Some((fp, e.message()));
                }
                false
            }
        }
    }

    async fn read_inner(&self) -> Read {
        let key = format!("refs/env/{}", self.env);
        let Some(o) = self.store.get(&key).await.map_err(|e| e.to_string())? else { return Ok(None) };
        self.note_newest(&o.etag, &o.body);
        let cur = self.current();
        if cur.as_ref().is_some_and(|h| h.etag == o.etag) || self.too_old.lock().unwrap().as_ref() == Some(&o.etag) {
            return Ok(cur);
        }
        // Verified: signature, and approvals for strict environments.
        let got = match self.envs.lock().await.get(&self.env).await {
            Err(e) if e.code == "newer" => return self.too_old(&o.etag, &e),
            r => r.map_err(|e| e.text.clone())?,
        };
        let Some((mut rec, etag)) = got else { return Ok(None) };
        // Two reads can overlap; never go back to an older record.
        if let Some(h) = &cur
            && rec.seq < h.rec.seq
        {
            return Ok(cur);
        }
        let _one;
        // It can be the version served, after one whose tables could not be made.
        let failed = self.migration_failed.lock().unwrap().is_some();
        if failed || cur.as_ref().is_none_or(|h| !same_version(&h.rec, &rec)) {
            if let Err(e) = self.warm(&rec).await {
                return self.too_old(&etag, &e);
            }
            rec = self.with_its_settings(rec).await?;
            // Reads that come during a long migration wait for it here, not on a database lock
            // that gives up on them, and find the version served.
            _one = self.migrating.lock().await;
            if let Some(h) = self.current()
                && rec.seq <= h.rec.seq
            {
                return Ok(Some(h));
            }
            if !self.prepare_tables(&etag, &rec).await {
                return Ok(self.current());
            }
        } else if let Some(h) = cur {
            rec.route_settings = h.rec.route_settings.clone();
        }
        if !self.open_secrets(&rec).await {
            return Ok(self.current());
        }
        if let Some(k) = &self.kept
            && etag == o.etag
            && let Err(e) = k.keep_record(&self.env, &o.body).await
        {
            self.log.warn(format!("keeping the record in the app's own store failed: {e}"));
        }
        *self.too_old.lock().unwrap() = None;
        *self.secrets_failed.lock().unwrap() = None;
        self.hold(Held { etag, rec: Arc::new(rec) });
        Ok(self.current())
    }

    fn read_pointer(self: &Arc<Self>) -> ReadFut {
        let started = Instant::now();
        let me = self.clone();
        let task = self.rt.spawn(async move { me.read_inner().await });
        let fut: ReadFut = async move { task.await.unwrap_or_else(|e| Err(e.to_string())) }.boxed().shared();
        *self.check.lock().unwrap() = Some((started, fut.clone()));
        let me = Arc::downgrade(self);
        let done = fut.clone();
        self.rt.spawn(async move {
            let _ = done.clone().await;
            if let Some(me) = me.upgrade() {
                let mut c = me.check.lock().unwrap();
                if c.as_ref().is_some_and(|(_, f)| f.ptr_eq(&done)) {
                    *c = None;
                }
            }
        });
        fut
    }

    /// The pointer as of a read that began at or after `since`.
    pub(crate) fn pointer_since(self: &Arc<Self>, since: Instant) -> ReadFut {
        if let Some((started, f)) = self.check.lock().unwrap().as_ref()
            && *started >= since
        {
            return f.clone();
        }
        self.read_pointer()
    }

    /// The pointer has just moved: requests that arrive while it is read again wait for it, but not
    /// for tables that take long to change.
    fn push(self: &Arc<Self>) -> ReadFut {
        let p = self.pointer_since(Instant::now());
        let (read, mut slow) = (p.clone(), self.slow.subscribe());
        let done = async move {
            tokio::select! {
                _ = read => {}
                _ = slow.wait_for(|slow| *slow) => {}
            }
        };
        let done = done.boxed().shared();
        *self.pushed.lock().unwrap() = Some(done.clone());
        let me = Arc::downgrade(self);
        self.rt.spawn(async move {
            done.clone().await;
            if let Some(me) = me.upgrade() {
                let mut c = me.pushed.lock().unwrap();
                if c.as_ref().is_some_and(|f| f.ptr_eq(&done)) {
                    *c = None;
                }
            }
        });
        p
    }
}

// ---------- routes ----------

#[derive(Clone)]
pub struct Match {
    pub route: String,
    pub hash: String,
    pub args: Vec<String>,
    pub params: Vec<(String, String)>,
    /// A HEAD answered by the path's GET route: the body is not sent.
    pub head: bool,
    /// What `Router.limit`, `Router.cors` and `Router.images` say of the route.
    pub settings: RouteSettings,
}

/// The route a request reaches, by the table's rules (`shadow_runtime::router::route_request`):
/// the most specific route for the method, `ANY`, a `HEAD` answered by `GET`; else, when the
/// path has no route for the method, None (the server answers `405` or `OPTIONS` itself); else
/// the `FALLBACK` entry, if there is one.
pub fn match_route(rec: &EnvRecord, method: &str, pathname: &str) -> Option<Match> {
    found(rec, &routing(rec, method, pathname))
}

fn routing(rec: &EnvRecord, method: &str, pathname: &str) -> Routing {
    shadow_runtime::router::route_request(rec.entries.keys().map(String::as_str), method, pathname)
}

fn found(rec: &EnvRecord, r: &Routing) -> Option<Match> {
    match r {
        Routing::Route(m) => Some(Match {
            route: m.key.clone(),
            hash: rec.entries.get(&m.key)?.clone(),
            args: m.args.clone(),
            params: m.params.clone(),
            head: m.head,
            settings: settings_of(rec, &m.key),
        }),
        Routing::Fallback => {
            let key = shadow_runtime::router::FALLBACK;
            let hash = rec.entries.get(key)?;
            Some(Match { route: key.to_string(), hash: hash.clone(), args: vec![], params: vec![], head: false, settings: settings_of(rec, key) })
        }
        _ => None,
    }
}

fn settings_of(rec: &EnvRecord, key: &str) -> RouteSettings {
    rec.route_settings.as_ref().and_then(|m| m.get(key)).cloned().unwrap_or_default()
}

/// A preflight for a route with a CORS policy: the policy answers it, before any code runs.
fn preflight(rec: &EnvRecord, method: &str, path: &str, headers: &[(String, String)], base: Vec<(String, String)>) -> Option<Outcome> {
    let (origin, asked) = shadow_runtime::router::preflight_of(method, header(headers, "origin"), header(headers, "access-control-request-method"))?;
    let Routing::Route(m) = routing(rec, asked, path) else { return None };
    let policy = settings_of(rec, &m.key).cors?;
    let a = render(&policy.preflight(origin, asked, header(headers, "access-control-request-headers"))).ok()?;
    let mut hs = a.headers;
    hs.extend(base);
    Some(Outcome::Plain { status: a.status, headers: hs, body: Bytes::new() })
}

/// The outcome as it is sent to a page on `origin`: with the headers that its route's settings add to and change.
fn with_settings(mut o: Outcome, settings: &RouteSettings, origin: Option<&str>) -> Outcome {
    let headers = match &mut o {
        Outcome::Plain { headers, .. } | Outcome::Body { headers, .. } | Outcome::Stream { headers, .. } => headers,
        Outcome::Own(own) => &mut own.headers,
    };
    settings.sent(headers, origin);
    o
}

/// The server's own answer for a request no route takes: `405` with `Allow`, `204` for
/// `OPTIONS`, or the `404`.
fn unrouted(rec: &EnvRecord, r: &Routing, method: &str, path: &str, base: Vec<(String, String)>) -> Outcome {
    let v = shadow_runtime::router::method_answer(r, method, path).unwrap_or_else(|| shadow_runtime::router::no_route(method, path));
    let mut own = match v.ok().and_then(|v| render(&v).ok()) {
        Some(a) => Own::new(a.status, a.headers, a.body.into()),
        None => Own::error(404, "no route", vec![]),
    };
    own.headers.extend(base);
    own.routes = rec.entries.keys().filter(|k| k.contains(' ') && !shadow_runtime::schedule::is_schedule_key(k)).cloned().collect();
    own.routes.sort_by(|a, b| a.split(' ').rev().cmp(b.split(' ').rev()));
    let run = match rec.config.routes.get(shadow_runtime::router::ROUTER) {
        Some(router) => format!("shadow view {router}"),
        None => format!("shadow env set {} --route \"{method} {path}=<function>\"", rec.env),
    };
    own.explained(&format!("No route takes {method} {path}"), "", &run).into()
}

pub(crate) fn sig_params(d: &Def) -> Option<&[Type]> {
    match d.as_term()?.sig {
        Type::Fn { ref params, .. } => Some(params),
        _ => None,
    }
}

/// Does this entry take the whole Request (one parameter of type Request)?
fn takes_request(d: &Def) -> bool {
    sig_params(d).is_some_and(|p| p.len() == 1 && type_tag_of(&p[0]) == "Request")
}

/// Does this entry read the request's body itself, as it arrives (it performs `Receive`)?
fn reads_body(d: &Def) -> bool {
    takes_request(d) && matches!(d.as_term().map(|t| &t.sig), Some(Type::Fn { eff, .. }) if receive::receives(eff))
}

// ---------- answers ----------

pub(crate) type Body = BoxBody<Bytes, Infallible>;

pub enum Outcome {
    Plain {
        status: u16,
        headers: Vec<(String, String)>,
        body: Bytes,
    },
    /// What the server says itself: a page, for a browser that asks for one.
    Own(Box<Own>),
    /// A body CodeStore kept for this answer (a project's watch stream).
    Body {
        status: u16,
        headers: Vec<(String, String)>,
        body: Body,
    },
    Stream {
        spec: StreamSpec,
        headers: Vec<(String, String)>,
        rec: Arc<EnvRecord>,
        route: String,
        /// The request's body, for a route that reads it itself: what it answers with may still read it.
        incoming: Option<Arc<Arriving>>,
    },
}

fn refused(status: u16, message: &str, headers: Vec<(String, String)>) -> Outcome {
    Own::error(status, message, headers).into()
}

pub(crate) fn h(k: &str, v: impl Into<String>) -> (String, String) {
    (k.to_string(), v.into())
}

pub(crate) fn full(b: impl Into<Bytes>) -> Body {
    Full::new(b.into()).boxed()
}

pub(crate) fn response(status: u16, headers: &[(String, String)], body: Body) -> Response<Body> {
    let mut r = Response::new(body);
    *r.status_mut() = StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let hm = r.headers_mut();
    for (k, v) in headers {
        if let (Ok(n), Ok(v)) = (HeaderName::from_bytes(k.as_bytes()), HeaderValue::from_str(v)) {
            hm.append(n, v);
        }
    }
    // Browsers take a body for what its content type says, never for what it looks like.
    if !hm.contains_key("x-content-type-options") {
        hm.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    }
    r
}

/// An error for a program, where no browser asks for a page.
fn error_response(status: u16, message: &str) -> Response<Body> {
    let own = Own::error(status, message, vec![]);
    response(status, &own.headers, full(own.body))
}

/// A request as `answer` needs it; the body is read only once a route matched.
pub struct Req {
    pub method: String,
    pub uri: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Incoming>,
    /// The caller's address (see `client_ip`).
    pub client_ip: String,
}

fn lower_headers(hm: &hyper::HeaderMap) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for (k, v) in hm {
        let v = String::from_utf8_lossy(v.as_bytes()).to_string();
        match out.iter_mut().find(|(n, _)| n == k.as_str()) {
            Some(e) => {
                e.1.push_str(", ");
                e.1.push_str(&v);
            }
            None => out.push((k.as_str().to_string(), v)),
        }
    }
    out
}

pub(crate) fn header<'a>(hs: &'a [(String, String)], k: &str) -> Option<&'a str> {
    hs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

/// How much of a body that is too large the server still reads (and drops) before it
/// answers 413. Closing a connection with unread data resets it (at once on Windows),
/// and the client then never sees the answer.
const DRAIN_CAP: usize = 16 * 1024 * 1024;

async fn read_body(body: Option<Incoming>, headers: &[(String, String)], limit: usize) -> Option<Vec<u8>> {
    let declared: f64 = header(headers, "content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
    let Some(mut body) = body else { return if declared > limit as f64 { None } else { Some(vec![]) } };
    if declared > limit as f64 {
        drain(&mut body, 0).await;
        return None;
    }
    let mut out = Vec::new();
    while let Some(frame) = body.frame().await {
        let Ok(frame) = frame else { return Some(out) };
        if let Some(d) = frame.data_ref() {
            if out.len() + d.len() > limit {
                let seen = out.len() + d.len();
                drop(out);
                drain(&mut body, seen).await;
                return None;
            }
            out.extend_from_slice(d);
        }
    }
    Some(out)
}

/// Read and drop the rest of a body, up to DRAIN_CAP bytes in all, for at most a few seconds.
async fn drain(body: &mut Incoming, mut seen: usize) {
    let _ = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while seen <= DRAIN_CAP {
            match body.frame().await {
                Some(Ok(f)) => seen += f.data_ref().map_or(0, |d| d.len()),
                _ => break,
            }
        }
    })
    .await;
}

/// How long a client may take to send the next part of a body that is read as it arrives.
const PART_WAIT: Duration = Duration::from_secs(30);

/// The body of a request whose route reads it itself, straight from the connection.
pub struct Arriving {
    /// The body and how much of it came; None once it ended or was refused.
    rest: tokio::sync::Mutex<Option<(Incoming, usize)>>,
    begun: AtomicBool,
    limit: usize,
    rt: tokio::runtime::Handle,
    /// A client can take its time over a body, so it counts as an open stream.
    _open: OpenGuard,
}

impl Arriving {
    async fn part(&self) -> Part {
        let mut rest = self.rest.lock().await;
        let Some((body, seen)) = rest.as_mut() else { return Part::End };
        loop {
            let refused = match tokio::time::timeout(PART_WAIT, body.frame()).await {
                Ok(None) => {
                    *rest = None;
                    return Part::End;
                }
                Ok(Some(Ok(f))) => match f.into_data() {
                    Ok(d) if d.is_empty() => continue,
                    Ok(d) => {
                        *seen += d.len();
                        if *seen <= self.limit {
                            return Part::Bytes(d.to_vec());
                        }
                        return Part::Refused(413, format!("request body larger than {} bytes", self.limit));
                    }
                    Err(_) => continue,
                },
                Ok(Some(Err(_))) => Part::Refused(400, "the request's body broke off before its end".into()),
                Err(_) => Part::Refused(408, format!("no more of the request's body came for {} seconds", PART_WAIT.as_secs())),
            };
            *rest = None;
            return refused;
        }
    }
}

impl Drop for Arriving {
    fn drop(&mut self) {
        // What the program left unread (see DRAIN_CAP).
        if let Some((mut body, _)) = self.rest.get_mut().take() {
            self.rt.spawn(async move { drain(&mut body, 0).await });
        }
    }
}

impl BodySource for Arriving {
    fn begin(&self) -> Result<bool, Error> {
        Ok(!self.begun.swap(true, Ordering::Relaxed))
    }
    fn next(self: Arc<Self>) -> Result<Part, Error> {
        Ok(co_await(async move { self.part().await }))
    }
}

/// The same body while the route runs: a request that reads some of its body can't start again on
/// a new version, so the pointer check comes first.
struct GatedBody {
    gated: Arc<Gated>,
    body: Arc<Arriving>,
}

impl BodySource for GatedBody {
    fn begin(&self) -> Result<bool, Error> {
        self.gated.check("Request.readStream")?;
        self.body.begin()
    }
    fn next(self: Arc<Self>) -> Result<Part, Error> {
        self.body.clone().next()
    }
}

pub(crate) fn path_and_query(uri: &str) -> (String, String) {
    let base = url::Url::parse("http://x").expect("base url");
    match base.join(uri) {
        Ok(u) => (u.path().to_string(), u.query().map(|q| format!("?{q}")).unwrap_or_default()),
        Err(_) => (uri.to_string(), String::new()),
    }
}

/// Holds uploaded bytes for the length of a request.
struct Held2(Arc<Uploads>, Vec<String>);
impl Drop for Held2 {
    fn drop(&mut self) {
        for s in &self.1 {
            self.0.release(s);
        }
    }
}

/// The effect handler of one request: before its first write, has the pointer moved since it arrived?
pub(crate) struct Gated {
    pub(crate) st: Arc<State>,
    pub(crate) pinned: String,
    pub(crate) arrived: Instant,
    pub(crate) attempt: u32,
    pub(crate) fresh: Mutex<Option<ReadFut>>,
    pub(crate) checked: AtomicBool,
    pub(crate) moved: Mutex<Option<Held>>,
    /// How long a write waits for the check, which goes on for as long as the tables of a newer
    /// version take to make ready. None: as long as that is.
    pub(crate) waits: Option<Duration>,
}

impl EffectHandler for Gated {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        self.check(op)?;
        self.st.handler.perform(op, args)
    }
    fn perform_keyed(&self, op: &str, args: &[Value], key: &str) -> Result<Value, Error> {
        self.check(op)?;
        self.st.handler.perform_keyed(op, args, key)
    }
    fn jobs_with_tables(&self) -> bool {
        self.st.handler.jobs_with_tables()
    }
    fn jobs_went_in(&self) {
        self.st.handler.jobs_went_in();
    }
    /// A transaction may write, so it waits for the check, and before it begins: once it has,
    /// moving to a new version waits for it.
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        self.check("Table.atomic")?;
        self.st.handler.clone().begin(tries, row)
    }
}

impl Gated {
    fn check(&self, op: &str) -> Result<(), Error> {
        // Effects that only read go ahead; everything else waits for the pointer check.
        // (`RateLimit.take` changes only the server's own counters, never the store.)
        if !self.checked.load(Ordering::Relaxed) && !READ_OPS.contains(&op) {
            let f = self.fresh.lock().unwrap().get_or_insert_with(|| self.st.pointer_since(self.arrived)).clone();
            let now = match self.waits {
                Some(most) => co_await(tokio::time::timeout(most, f))
                    .map_err(|_| rt_error(BUSY, "the server is still making the tables ready for a newer version, so this wrote nothing"))?,
                None => co_await(f),
            };
            if let Some(now) = now.map_err(|e| rt_error("store", e))?
                && now.etag != self.pinned
                && self.attempt < 3
            {
                *self.moved.lock().unwrap() = Some(now);
                return Err(rt_error(RESTART, "the environment moved to a new version before this request wrote anything"));
            }
            self.checked.store(true, Ordering::Relaxed);
        }
        Ok(())
    }
}

/// What one evaluation decided.
enum EvalOut {
    Done(Outcome),
    File { status: u16, headers: Vec<(String, String)>, sha: String },
    Restart(Held),
}

/// A submitted form: its fields as name and value, and its uploaded files.
type Form = (Vec<(String, String)>, Vec<Value>);

/// What a request sent, ready for its route.
#[derive(Default)]
struct Sent {
    /// These are as in [Job].
    text: String,
    raw: Option<Arc<Vec<u8>>>,
    bytes: Option<Arc<Vec<u8>>>,
    form: Option<Form>,
    incoming: Option<Arc<Arriving>>,
    _held: Option<Held2>,
}

struct Job {
    st: Arc<State>,
    pin: Held,
    m: Match,
    method: String,
    uri: String,
    headers: Vec<(String, String)>,
    client_ip: String,
    body: String,
    /// The body's bytes when they are not text, for CodeStore to send on as they came (a pack).
    raw: Option<Arc<Vec<u8>>>,
    /// The body's bytes as they came (not for a multipart form), for `Request.bodyBytes`.
    bytes: Option<Arc<Vec<u8>>>,
    form: Option<Form>,
    /// The body, for a route that reads it itself; the fields above are empty then.
    incoming: Option<Arc<Arriving>>,
    upgrade: bool,
    arrived: Instant,
    attempt: u32,
    fresh: Option<ReadFut>,
}

/// Whether an environment serves code itself (`CodeStore`).
fn holds_code(rec: &EnvRecord) -> bool {
    rec.config.grants.iter().any(|g| g == "CodeStore")
}

fn grants(rec: &EnvRecord) -> HashSet<String> {
    rec.config.grants.iter().cloned().collect()
}

/// A runtime for a request, socket or live view: never granted `Derive`, so no request waits on
/// a transform (pages link recipes; jobs and schedules wait on them). It may perform `Receive`,
/// which has something to read only here.
pub(crate) fn runtime(st: &State, handler: Arc<dyn EffectHandler>, rec: &EnvRecord) -> Runtime {
    let mut granted = grants(rec);
    granted.retain(|g| g != "Derive" && !g.starts_with("Derive<"));
    granted.insert(receive::RECEIVE.into());
    Runtime::new(Arc::new(st.defs.clone()) as Arc<dyn Defs>, RuntimeOptions { handler, granted: Some(granted), fuel: None })
        .keeping_time()
        .memory_limit(st.request_memory)
}

/// A runtime for a job or a scheduled run: the environment's grants as they are.
pub(crate) fn background_runtime(st: &State, handler: Arc<dyn EffectHandler>, rec: &EnvRecord) -> Runtime {
    Runtime::new(Arc::new(st.defs.clone()) as Arc<dyn Defs>, RuntimeOptions { handler, granted: Some(grants(rec)), fuel: Some(BACKGROUND_FUEL) })
        .keeping_time()
        .memory_limit(st.request_memory)
}

/// Where a run failed ([`ServerDefs::places`]), below what is said of the error.
fn below(at: &[Told]) -> String {
    lines(at).iter().map(|l| format!("\n  {l}")).collect()
}

/// A line of the log about `e`, with where in the code the run failed and which request it was.
pub(crate) fn traced(line: Line, e: &Error, at: &[Told]) -> Line {
    let line = request_of(e).into_iter().fold(line, |line, id| line.with("request", id));
    if at.is_empty() { line } else { Line { below: lines(at), ..line.with("at", to_json(at)) } }
}

/// What the log says of `what` in version `ns` that failed under the id that its answer names. `hash`
/// is the function that ran.
pub(crate) fn failure(what: impl Into<String>, id: &str, ns: &str, hash: Option<&str>, e: &Error, at: &[Told]) -> Line {
    let line = Line::failed(what, id, &e.text).with("version", Look::default().version(ns));
    let line = match hash {
        Some(h) => line.with("def", short_hash(h)),
        None => line,
    };
    traced(line, e, at)
}

/// The same for the developer who reads `text` in the browser.
fn with_places(text: &str, at: &[Told]) -> String {
    if at.is_empty() { text.into() } else { format!("{text}\n\n{}", lines(at).join("\n")) }
}

/// The command that shows the developer of the route that `hash` serves the code where it failed,
/// or else the route's own.
fn view_command(st: &State, ns: &str, hash: &str, at: &[Told]) -> String {
    if !st.explain {
        return String::new();
    }
    if let Some(place) = at.iter().find(|place| place.own) {
        return format!("shadow view {}", place.def);
    }
    let (defs, ns, h) = (st.defs.clone(), ns.to_string(), hash.to_string());
    let name = co_await(async move { defs.name(&ns, &h).await });
    format!("shadow view {}", name.unwrap_or_else(|| format!("\"{}\"", short_hash(hash))))
}

fn fail_500(st: &State, ns: &str, m: &Match, e: &Error, base: &[(String, String)]) -> Outcome {
    // The message stays in the server log under an id; clients get the id and no internals.
    let id = error_id();
    let at = co_await(st.defs.places(ns, e));
    st.log.write(failure(&m.route, &id, ns, Some(&m.hash), e, &at).with("route", m.route.as_str()));
    let mut hs = base.to_vec();
    hs.push(h("x-shadow-error", id.clone()));
    let own = Own::error(500, &format!("internal error (error {id})"), hs);
    own.explained(&format!("{} failed", m.route), &with_places(&e.text, &at), &view_command(st, ns, &m.hash, &at)).into()
}

/// The answer to a request whose run failed: `503 timeout` if it ran out of the time a request
/// has, as a `Layer.timeout` answers, else 500.
fn failed(st: &State, rt: &Runtime, ns: &str, m: &Match, e: &Error, base: &[(String, String)]) -> Outcome {
    // As `Layer.requestId` has it on what a handler answers.
    let base: Vec<_> = base.iter().cloned().chain(request_of(e).map(|id| h("x-request-id", id))).collect();
    let base = &base[..];
    if e.code == TIMEOUT && rt.late() {
        rt.set_deadline(None);
        if let Ok(r) = timed_out(rt, st.request_ms, 0)
            && let Ok(r) = render(&r)
        {
            let at = co_await(st.defs.places(ns, e));
            let stopped = format!("{} took longer than {} ms and was stopped (Layer.timeout sets another limit)", m.route, st.request_ms);
            st.log.write(traced(Line::new(Level::Warn, stopped).with("route", m.route.as_str()), e, &at));
            // It says when to try again if it had only read until then.
            let stays = if header(&r.headers, "retry-after").is_some() { "" } else { " What it had changed by then stays changed." };
            let mut headers = base.to_vec();
            headers.extend(r.headers);
            let says = Some(format!("This took too long and was stopped.{stays}"));
            let own = Own { says, ..Own::new(r.status, headers, r.body.into()) };
            let title = format!("{} took longer than {} ms", m.route, st.request_ms);
            let text = with_places("Layer.timeout sets another limit.", &at);
            return own.explained(&title, &text, &view_command(st, ns, &m.hash, &at)).into();
        }
    }
    if e.code == BUSY
        && let Ok(r) = not_now(rt, error_code(503), "the app could not write just now, and this request was stopped", 0)
        && let Ok(r) = render(&r)
    {
        let at = co_await(st.defs.places(ns, e));
        let busy = format!("{} could not write and was answered with 503: {}", m.route, e.text);
        st.log.write(traced(Line::new(Level::Warn, busy).with("route", m.route.as_str()), e, &at));
        let stays = if header(&r.headers, "retry-after").is_some() { "Try again in a moment." } else { "What it had changed by then stays changed." };
        let headers = base.iter().cloned().chain(r.headers).collect();
        let own = Own { says: Some(format!("This could not be saved just now. {stays}")), ..Own::new(503, headers, r.body.into()) };
        return own.explained(&format!("{} could not write", m.route), &with_places(&e.text, &at), &view_command(st, ns, &m.hash, &at)).into();
    }
    if let Some(message) = rules::for_client(e)
        && let Ok(answer) = error_to_response(&http_error(409, &message))
        && let Ok(r) = render(&answer)
    {
        // What was sent doesn't go with what is there, which is for its sender to know.
        let headers = base.iter().cloned().chain(r.headers).collect();
        let own = Own { says: Some(sentence(&message)), ..Own::new(409, headers, r.body.into()) };
        let at = if st.explain { co_await(st.defs.places(ns, e)) } else { Arc::default() };
        let text = format!("{}\n\nTo answer this in your own words, make the change inside `db.attempt`.", with_places(&e.text, &at));
        return own.explained(&format!("{} was refused", m.route), &text, &view_command(st, ns, &m.hash, &at)).into();
    }
    fail_500(st, ns, m, e, base)
}

/// Run the route for one request and decide the answer (in an evaluation coroutine).
fn evaluate(j: Job) -> EvalOut {
    let st = j.st.clone();
    let rec = j.pin.rec.clone();
    let ns = rec.ns.clone().unwrap_or_default();
    let base = vec![h("x-shadow-env", st.env.clone()), h("x-shadow-ns", short_hash(&ns)), h("x-shadow-hash", short_hash(&j.m.hash))];
    let mut request = make_request(&j.method, &j.uri, &j.body, j.headers.clone(), j.m.params.clone());
    if let Value::Obj(f) = &request {
        let mut f: Fields = (**f).clone();
        f.insert("clientIp".into(), Value::text(&j.client_ip));
        if let Some(raw) = &j.raw {
            f.insert(crate::codestore::RAW_BODY.into(), Value::Bytes(raw.clone()));
        }
        if let Some(b) = j.bytes.as_ref().filter(|b| !b.is_empty()) {
            f.insert(shadow_runtime::http::BODY_BYTES.into(), Value::Bytes(b.clone()));
        }
        request = Value::obj(f);
    }
    if let Some((fields, files)) = &j.form
        && let Value::Obj(f) = &request
    {
        let mut f: Fields = (**f).clone();
        let mut form = Fields::new();
        for (k, v) in fields {
            form.insert(k.as_str().into(), Value::text(v));
        }
        f.insert("form".into(), Value::obj(form));
        f.insert("files".into(), Value::list(files.clone()));
        request = Value::obj(f);
    }
    if j.incoming.is_some() {
        request = receive::to_stream(&request, "");
    }
    let d = match st.defs.get(&j.m.hash) {
        Ok(d) => d,
        Err(e) => return EvalOut::Done(fail_500(&st, &ns, &j.m, &e, &base)),
    };
    let whole = takes_request(&d);
    let mut args: Vec<Value> = if whole {
        vec![request.clone()]
    } else {
        let mut a: Vec<Value> = j.m.args.iter().map(Value::text).collect();
        if BODY_METHODS.contains(&j.method.as_str()) {
            a.push(request.field("body").cloned().unwrap_or_default());
        }
        a
    };
    if !whole && let Some(sig) = sig_params(&d) {
        // Int path parameters: parsed here, 400 if the text is not a whole number.
        let mut wrong = vec![];
        for i in 0..j.m.args.len() {
            if sig.get(i).map(type_tag_of).as_deref() != Some("Int") {
                continue;
            }
            match parse_int(&j.m.args[i]) {
                Some(n) => args[i] = Value::Int(n),
                None => wrong.push(format!("{} must be a whole number", j.m.params.get(i).map_or("", |p| &p.0))),
            }
        }
        if !wrong.is_empty() {
            return EvalOut::Done(refused(400, &wrong.join("; "), base));
        }
    }
    let gated = Arc::new(Gated {
        st: st.clone(),
        pinned: j.pin.etag.clone(),
        arrived: j.arrived,
        attempt: j.attempt,
        fresh: Mutex::new(j.fresh.clone()),
        checked: AtomicBool::new(false),
        moved: Mutex::new(None),
        waits: Some(WRITE_WAITS.min(Duration::from_millis(st.request_ms.max(0) as u64))),
    });
    let rt = runtime(&st, gated.clone(), &rec);
    rt.set_deadline(Some(Deadline { at: Instant::now() + Duration::from_millis(st.request_ms.max(0) as u64), default: true }));
    rt.set_incoming(j.incoming.clone().map(|body| Arc::new(GatedBody { gated: gated.clone(), body }) as Arc<dyn BodySource>));
    let out = match rt.call(&j.m.hash, args) {
        Ok(v) => v,
        Err(e) => {
            if e.code == RESTART
                && let Some(now) = gated.moved.lock().unwrap().take()
            {
                return EvalOut::Restart(now);
            }
            return EvalOut::Done(failed(&st, &rt, &ns, &j.m, &e, &base));
        }
    };
    // A Result or HttpError the handler declared answers by its type: Err is the error's answer.
    let rule = match d.as_term().map(|t| &t.sig) {
        Some(Type::Fn { ret, .. }) => answers(ret),
        _ => Answers::ByValue,
    };
    note_linked(&st, &rt);
    let r = match render_as(&out, rule) {
        Ok(r) => r,
        Err(e) => return EvalOut::Done(fail_500(&st, &ns, &j.m, &e, &base)),
    };
    let mut headers = base.clone();
    headers.extend(r.headers.iter().cloned());
    match r.stream {
        Some(StreamSpec::Live(spec)) if !j.upgrade => {
            // A live view's first answer is a plain page: init and view once, in this request.
            let page = rt.for_request(header(&headers, "x-request-id"), || {
                let model = rt.call_value(&spec.init, vec![])?;
                let page = rt.call_value(&spec.view, vec![model])?;
                live_page(&spec.title, page.field("n").unwrap_or(&Value::Unit)).map_err(|c| match c {
                    shadow_runtime::eval::Ctl::Err(e) => e,
                    _ => rt_error("runtime", "a handler ended outside its handle"),
                })
            });
            note_linked(&st, &rt);
            match page {
                Ok(p) => EvalOut::Done(Outcome::Plain { status: 200, headers, body: Bytes::from(p) }),
                Err(e) => EvalOut::Done(failed(&st, &rt, &ns, &j.m, &e, &base)),
            }
        }
        Some(StreamSpec::Socket { .. }) if !j.upgrade => {
            let mut hs = base;
            hs.push(h("upgrade", "websocket"));
            EvalOut::Done(refused(426, "this route answers WebSocket connections", hs))
        }
        Some(StreamSpec::Events { .. }) if j.upgrade => EvalOut::Done(refused(400, "this route answers server-sent events, not WebSockets", base)),
        Some(StreamSpec::Body { .. }) if j.upgrade => EvalOut::Done(refused(400, "this route answers a streamed body, not WebSockets", base)),
        Some(StreamSpec::Body { body, .. }) => {
            let spec = StreamSpec::Body { status: r.status, body };
            EvalOut::Done(Outcome::Stream { spec, headers, rec, route: j.m.route.clone(), incoming: j.incoming.clone() })
        }
        Some(spec) => EvalOut::Done(Outcome::Stream { spec, headers, rec, route: j.m.route.clone(), incoming: None }),
        None if j.upgrade => EvalOut::Done(refused(400, "this route does not answer WebSocket connections", base)),
        None => match (r.file, r.passthrough.and_then(|id| st.handler.streams.take(&id))) {
            (_, Some(body)) => EvalOut::Done(Outcome::Body { status: r.status, headers, body }),
            (Some(sha), None) => EvalOut::File { status: r.status, headers, sha },
            (None, None) if says_nothing(r.status, &r.body) => {
                let run = view_command(&st, &ns, &j.m.hash, &[]);
                EvalOut::Done(Own::new(r.status, headers, r.body.into()).explained(&format!("{} answered None", j.m.route), "", &run).into())
            }
            (None, None) => {
                let body = match r.bytes {
                    Some(b) => Bytes::from(b.to_vec()),
                    None => Bytes::from(r.body),
                };
                EvalOut::Done(Outcome::Plain { status: r.status, headers, body })
            }
        },
    }
}

/// Note the recipes a page linked, once per server, so each one's URL can be made on first ask.
/// Only recipes the app itself linked are ever made from a URL.
fn note_linked(st: &Arc<State>, rt: &Runtime) {
    let linked = rt.take_linked();
    let new: Vec<_> = {
        let mut seen = st.linked.lock().unwrap();
        linked.into_iter().filter(|d| seen.insert(d.key.clone())).collect()
    };
    if new.is_empty() {
        return;
    }
    let (store, env) = (st.store.clone(), st.env.clone());
    let wrote = co_await(async move {
        for d in new {
            let body = serde_json::json!({ "work": d.work, "input": shadow_runtime::value::to_json(&d.input) }).to_string();
            store.put_if_absent(&crate::handler::recipe_key(&env, d.hex()), &body).await?;
        }
        Ok::<_, shadow_store::StoreError>(())
    });
    if let Err(e) = wrote {
        st.log.warn(format!("could not note a linked recipe: {e}"));
    }
}

impl State {
    /// What the served code or its promote says of the file whose bytes hash to `sha`.
    fn named(&self, sha: &str) -> Option<crate::assets::Named> {
        let declared = self.defs.asset_media(sha).map(|media| crate::assets::Named { key: shadow_core::asset::asset_key(sha), media });
        let made = || self.handler.made.read().unwrap().files.get(sha).cloned();
        declared.or_else(|| Some(crate::assets::Named { key: shadow_runtime::handlers::cache_output_key(sha), media: made()? }))
    }

    /// `GET /_shadow/d/<key>`, or `/_shadow/i/<key>` for an island's script: a recipe's output, served for good once it is made. Before then the
    /// page gets the source image for a minute while the output is made, so no request waits.
    async fn derived(self: &Arc<Self>, hex: &str, script: bool, rec: &Arc<EnvRecord>, head: bool) -> Result<Outcome, String> {
        let env = self.env.clone();
        let not_found = || refused(404, "no such recipe", vec![h("x-shadow-env", env.as_str())]);
        let read = |o: Option<shadow_core::StoredObject>| o.and_then(|o| nested::from_str::<serde_json::Value>(&o.body).ok());
        let made = self.handler.made.read().unwrap().outputs.get(hex).cloned();
        let made = match made {
            Some(j) => Some(j),
            // Only what promote or this server made says which script an island has.
            None if script => None,
            None => read(self.store.get(&crate::handler::derived_key(&env, hex)).await.map_err(|e| e.to_string())?),
        };
        if let Some(j) = made {
            let Ok(Value::Asset(a)) = shadow_runtime::value::from_json(&j) else { return Ok(not_found()) };
            if script != (a.h == shadow_runtime::island::ASSET) {
                return Ok(not_found());
            }
            let sha = a.meta.sha256.clone();
            let ext = shadow_core::asset::ext_for(&a.meta.media);
            return Ok(match self.assets.serve(self.store.as_ref(), &sha, ext, || self.named(&sha), &env).await? {
                crate::assets::Served::Found { media, body } => {
                    let body = if head { Bytes::new() } else { body };
                    Outcome::Plain { status: 200, headers: crate::assets::headers(&media), body }
                }
                crate::assets::Served::NotFound => not_found(),
            });
        }
        let always = self.handler.made.read().unwrap().recipes.get(hex).cloned();
        let mut rec = rec.clone();
        let d = match always {
            // Made as a promote makes it, whatever the environment grants.
            Some(d) => {
                Arc::make_mut(&mut rec).config.grants.push("Derive".into());
                d
            }
            None => {
                let noted = self.store.get(&crate::handler::recipe_key(&env, hex)).await.map_err(|e| e.to_string())?;
                let Some(j) = read(noted) else { return Ok(not_found()) };
                let input = shadow_runtime::value::from_json(&j["input"])?;
                Arc::new(shadow_runtime::value::DerivedVal::new(j["work"].as_str().unwrap_or_default().to_string(), input)?)
            }
        };
        if d.hex() != hex || script != (d.work == shadow_runtime::island::WORK) {
            return Ok(not_found());
        }
        // What a page shows until the output is made.
        let fallback = files_in(&d.input).into_iter().next();
        self.realize_later(d.clone(), rec);
        // An upload has no URL of its own: show its bytes here for now, if they are an image.
        if let Some(a) = fallback.as_ref().filter(|a| a.h == "file") {
            let saved = crate::files::read(self.store.as_ref(), &env, &a.meta.sha256, MAX_UPLOAD as i64).await.unwrap_or_default();
            let bytes = saved.filter(|b| shadow_core::asset::sha256_hex(b) == a.meta.sha256);
            let sniffed = bytes.as_ref().and_then(|b| shadow_core::asset::sniff("upload", b).ok()).filter(|m| m.kind == "Image" && m.media != "image/svg+xml");
            return Ok(match (bytes, sniffed) {
                (Some(b), Some(m)) => {
                    let mut hs = crate::assets::headers(&m.media);
                    hs.retain(|(k, _)| k != "cache-control");
                    hs.push(h("cache-control", "public, max-age=60"));
                    Outcome::Plain { status: 200, headers: hs, body: if head { Bytes::new() } else { Bytes::from(b) } }
                }
                _ => refused(503, "not made yet", vec![h("retry-after", "2"), h("cache-control", "no-store")]),
            });
        }
        Ok(match fallback {
            Some(a) => Outcome::Plain { status: 307, headers: vec![h("location", a.url()), h("cache-control", "public, max-age=60")], body: Bytes::new() },
            None => refused(503, "not made yet", vec![h("retry-after", "2"), h("cache-control", "no-store")]),
        })
    }

    /// Make a recipe in the background, once at a time per key, as a job would. While many wait for
    /// their turn already, one more is made when it is asked for later.
    fn realize_later(self: &Arc<Self>, d: Arc<shadow_runtime::value::DerivedVal>, rec: Arc<EnvRecord>) {
        {
            let mut making = self.realizing.lock().unwrap();
            if making.len() >= RECIPES_WAITING || !making.insert(d.key.clone()) {
                return;
            }
        }
        let st = self.clone();
        let ns = rec.ns.clone().unwrap_or_default();
        tokio::spawn(async move {
            let (st2, key) = (st.clone(), d.key.clone());
            let r = st.pool.run(move || background_runtime(&st2, st2.handler.clone(), &rec).realize(&d).map(|_| ())).await;
            let what = format!("recipe {}", short_hash(&key));
            let failed = match r {
                Ok(Ok(())) => None,
                Ok(Err(e)) => Some(failure(&what, &error_id(), &ns, None, &e, &st.defs.places(&ns, &e).await)),
                Err(e) => Some(Line::failed(&what, &error_id(), e)),
            };
            if let Some(line) = failed {
                st.log.write(line.with("recipe", short_hash(&key)));
                tokio::time::sleep(RECIPE_REST).await;
            }
            st.realizing.lock().unwrap().remove(&key);
        });
    }

    /// Run the route for one request and decide the answer; nothing is written yet.
    async fn answer(self: &Arc<Self>, req: Req, upgrade: bool) -> Result<Outcome, String> {
        let arrived = Instant::now();
        let method = req.method.clone();
        // Requests that usually write start the pointer check now, so it is done by their first write.
        let mut fresh: Option<ReadFut> = if method == "GET" || method == "HEAD" || upgrade { None } else { Some(self.pointer_since(arrived)) };
        let pushed = self.pushed.lock().unwrap().clone();
        if let Some(p) = pushed {
            p.await;
        }
        // Read the pointer again in the background, so the next request sees a promote that just landed.
        if self.check.lock().unwrap().is_none() {
            drop(self.read_pointer());
        }
        let mut pin = match self.current() {
            Some(h) => Some(h),
            None => fresh.get_or_insert_with(|| self.pointer_since(arrived)).clone().await?,
        };
        let env = self.env.clone();
        let Some(mut held) = pin.take().filter(|p| p.rec.ns.is_some()) else {
            let failed = self.migration_failed.lock().unwrap().is_some();
            if self.dev.is_some() {
                let message = "there is nothing to show yet";
                return Ok(Own { says: Some(sentence(message)), ..Own::error(503, message, vec![]) }.into());
            }
            let msg = if self.too_old.lock().unwrap().is_some() {
                format!("{env} cannot serve yet: it needs a newer version of Shadowlang on this server (see the server log)")
            } else if failed {
                format!("{env} cannot serve yet: migrating its tables failed (see the server log)")
            } else {
                format!("{env} has nothing promoted yet")
            };
            let run = if failed { String::new() } else { format!("shadow promote {env}") };
            return Ok(Own::error(503, &msg, vec![]).explained(&msg, "", &run).into());
        };
        let (path, query) = path_and_query(&req.uri);
        if (method == "GET" || method == "HEAD")
            && let Some((sha, ext)) = crate::assets::parse(&path)
        {
            return Ok(match self.assets.serve(self.store.as_ref(), sha, ext, || self.named(sha), &env).await? {
                crate::assets::Served::Found { media, body } => {
                    let mut headers = crate::assets::headers(&media);
                    let coding = if media == "application/wasm" { header(&req.headers, "accept-encoding").and_then(coding_for) } else { None };
                    let packed = match coding {
                        Some(c) => self.assets.packed(sha, body.clone(), c).await.map(|b| (c, b)),
                        None => None,
                    };
                    let body = match packed {
                        Some((c, b)) => {
                            headers.extend([h("content-encoding", c), h("vary", "accept-encoding")]);
                            b
                        }
                        None => body,
                    };
                    let body = if method == "HEAD" { Bytes::new() } else { body };
                    Outcome::Plain { status: 200, headers, body }
                }
                crate::assets::Served::NotFound => refused(404, "no such asset", vec![h("x-shadow-env", env)]),
            });
        }
        if (method == "GET" || method == "HEAD") && path == shadow_runtime::html::ENGINE_PATH {
            let body = if method == "HEAD" { Bytes::new() } else { Bytes::from_static(shadow_runtime::html::ENGINE_JS.as_bytes()) };
            let mut headers = crate::assets::headers("text/javascript");
            // It is another one with another `shadow`.
            headers.retain(|(k, _)| k != "cache-control");
            headers.extend([h("cache-control", "no-cache"), h("content-security-policy", shadow_runtime::html::ENGINE_CSP)]);
            return Ok(Outcome::Plain { status: 200, headers, body });
        }
        if (method == "GET" || method == "HEAD")
            && let Some((hex, script)) = crate::assets::parse_derived(&path)
        {
            return self.derived(hex, script, &held.rec, method == "HEAD").await;
        }
        let uri = format!("{path}{query}");
        if let Some(o) = preflight(&held.rec, &method, &path, &req.headers, vec![h("x-shadow-env", env.clone())]) {
            return Ok(o);
        }
        let routed = routing(&held.rec, &method, &path);
        let Some(mut m) = found(&held.rec, &routed) else {
            let base = vec![h("x-shadow-env", env), h("x-shadow-ns", short_hash(held.rec.ns.as_deref().unwrap_or_default()))];
            return Ok(unrouted(&held.rec, &routed, &method, &path, base));
        };
        let mut sent = match self.load_body(req.body, &req.headers, &m, &held.rec).await {
            Ok(s) => s,
            Err(o) => return Ok(*o),
        };
        for attempt in 0.. {
            let job = Job {
                st: self.clone(),
                pin: held.clone(),
                m: m.clone(),
                method: method.clone(),
                uri: uri.clone(),
                headers: req.headers.clone(),
                client_ip: req.client_ip.clone(),
                body: sent.text.clone(),
                raw: sent.raw.clone(),
                bytes: sent.bytes.clone(),
                form: sent.form.clone(),
                incoming: sent.incoming.clone(),
                upgrade,
                arrived,
                attempt,
                fresh: fresh.clone(),
            };
            let t0 = Instant::now();
            let out = self
                .pool
                .run(move || {
                    let t1 = Instant::now();
                    let r = evaluate(job);
                    shadow_runtime::profile::add("server evaluate", t1.elapsed());
                    r
                })
                .await?;
            shadow_runtime::profile::add_global("server pool.run", t0.elapsed());
            shadow_runtime::profile::add_global("server answer until run", t0.duration_since(arrived));
            match out {
                EvalOut::Done(o) => return Ok(with_settings(o, &m.settings, header(&req.headers, "origin"))),
                EvalOut::File { status, headers, sha } => {
                    let o = match crate::files::find(self.store.as_ref(), &self.env, &sha).await? {
                        None => return Ok(refused(404, "no such file", headers.into_iter().filter(|(k, _)| k.starts_with("x-shadow-")).collect())),
                        Some(Saved::Whole(bytes)) => Outcome::Plain { status, headers, body: Bytes::from(bytes) },
                        Some(Saved::Parts(parts)) => self.send_parts(status, headers, &sha, parts, method == "HEAD"),
                    };
                    return Ok(with_settings(o, &m.settings, header(&req.headers, "origin")));
                }
                EvalOut::Restart(now) => {
                    held = now;
                    fresh = None; // a later write in the new run checks again
                    let ns = short_hash(held.rec.ns.as_deref().unwrap_or_default());
                    let routed = routing(&held.rec, &method, &path);
                    match found(&held.rec, &routed) {
                        Some(m2) if held.rec.ns.is_some() => {
                            m = m2;
                            // The new version may read the body itself where the old one didn't, or the
                            // other way round. None of it was read by a program yet.
                            sent = match self.reload_body(sent, &req.headers, &m, &held.rec).await {
                                Ok(s) => s,
                                Err(o) => return Ok(*o),
                            };
                        }
                        _ => {
                            let base = vec![h("x-shadow-env", self.env.clone()), h("x-shadow-ns", ns)];
                            return Ok(unrouted(&held.rec, &routed, &method, &path, base));
                        }
                    }
                }
            }
        }
        unreachable!()
    }

    /// The largest body a route takes.
    fn body_limit(&self, m: &Match, rec: &EnvRecord, multipart: bool) -> usize {
        match m.settings.body {
            Some(b) => b as usize,
            None if multipart => MAX_UPLOAD,
            // A store's objects and batches come through CodeStore whole.
            None if holds_code(rec) => crate::codestore::MAX_CODE_STORE_BODY,
            None => MAX_BODY,
        }
    }

    /// Read a request's body for its route, or leave it to the route if that reads it itself. Err
    /// is the answer to a body no route sees.
    async fn load_body(self: &Arc<Self>, body: Option<Incoming>, headers: &[(String, String)], m: &Match, rec: &EnvRecord) -> Result<Sent, Box<Outcome>> {
        let env = || vec![h("x-shadow-env", self.env.clone())];
        let multipart = multipart::is_form(header(headers, "content-type").unwrap_or_default());
        let limit = self.body_limit(m, rec, multipart);
        let too_large = || Box::new(refused(413, &format!("request body larger than {limit} bytes"), env()));
        // A definition that can't be loaded fails when it is run.
        if !self.defs.fetch(&m.hash).await.is_ok_and(|d| reads_body(&d)) {
            let raw = read_body(body, headers, limit).await.ok_or_else(too_large)?;
            return self.hold_body(raw, headers, rec).ok_or_else(|| Box::new(refused(400, "malformed multipart form", env())));
        }
        let declared: f64 = header(headers, "content-length").and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
        if declared > limit as f64 {
            let _ = read_body(body, headers, limit).await;
            return Err(too_large());
        }
        let Some(open) = open_one(self) else { return Err(Box::new(refused(503, "too many open streams", env()))) };
        let arriving = Arc::new(Arriving {
            rest: tokio::sync::Mutex::new(body.map(|b| (b, 0))),
            begun: AtomicBool::new(false),
            limit,
            rt: tokio::runtime::Handle::current(),
            _open: open,
        });
        Ok(Sent { incoming: Some(arriving), ..Sent::default() })
    }

    /// The same for the version a request starts again on. A body that is here already serves
    /// either kind of route; one that was left to the route may have to be read first now.
    async fn reload_body(self: &Arc<Self>, sent: Sent, headers: &[(String, String)], m: &Match, rec: &EnvRecord) -> Result<Sent, Box<Outcome>> {
        match &sent.incoming {
            Some(a) if !self.defs.fetch(&m.hash).await.is_ok_and(|d| reads_body(&d)) => {
                let body = a.rest.lock().await.take().map(|(b, _)| b);
                self.load_body(body, headers, m, rec).await
            }
            _ => Ok(sent),
        }
    }

    /// A body that was read whole, as the request holds it; None if it is a form that can't be read.
    fn hold_body(&self, raw: Vec<u8>, headers: &[(String, String)], rec: &EnvRecord) -> Option<Sent> {
        let ctype = header(headers, "content-type").unwrap_or_default();
        if multipart::is_form(ctype) {
            let parts = parse_multipart(&raw, ctype)?;
            let infos = parts.files.iter().map(|f| f.info()).collect();
            let mut held = Held2(self.uploads.clone(), vec![]);
            for f in parts.files {
                held.1.push(f.sha256.clone());
                self.uploads.hold(&f.sha256, f.bytes);
            }
            return Some(Sent { form: Some((parts.fields, infos)), _held: Some(held), ..Sent::default() });
        }
        let text = String::from_utf8_lossy(&raw).to_string();
        let binary = std::str::from_utf8(&raw).is_err();
        let bytes = Arc::new(raw);
        // Text can't carry a binary body (a pack sent to a store): CodeStore.serve takes these bytes instead.
        Some(Sent { text, raw: (binary && holds_code(rec)).then(|| bytes.clone()), bytes: Some(bytes), ..Sent::default() })
    }

    /// Answer with a file that is kept in parts, each read as the client takes the one before.
    fn send_parts(self: &Arc<Self>, status: u16, mut headers: Vec<(String, String)>, sha: &str, parts: FileParts, head: bool) -> Outcome {
        headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
        headers.push(h("content-length", parts.size.to_string()));
        if head {
            return Outcome::Body { status, headers, body: full(Bytes::new()) };
        }
        let (st, sha) = (self.clone(), sha.to_string());
        let failed = move |e: &str| st.log.warn(format!("sending file {} stopped: {e}", short_hash(&sha)));
        let body = crate::files::stream(self.store.clone(), self.env.clone(), parts, failed);
        Outcome::Body { status, headers, body: BodyExt::boxed(StreamBody::new(body.map(|b| Ok::<_, Infallible>(Frame::data(b))))) }
    }
}

// ---------- connections ----------

/// Counts an open stream or socket while it lives.
struct OpenGuard(Arc<State>);
impl Drop for OpenGuard {
    fn drop(&mut self) {
        self.0.open.fetch_sub(1, Ordering::Relaxed);
    }
}

fn open_one(st: &Arc<State>) -> Option<OpenGuard> {
    if st.open.fetch_add(1, Ordering::Relaxed) >= st.max_streams {
        st.open.fetch_sub(1, Ordering::Relaxed);
        return None;
    }
    Some(OpenGuard(st.clone()))
}

/// How a request reached this server: put in its extensions as it is accepted.
#[derive(Clone, Copy)]
struct Conn {
    tls: bool,
    /// This server's side of the connection.
    local: SocketAddr,
    /// The other side.
    peer: SocketAddr,
}

/// The caller's address for `Request.clientIp`: the configured proxy header when the request
/// carries it (the last address, if it holds a list: the one the nearest proxy added), else the
/// socket's peer. Any other header, such as X-Forwarded-For when none is configured, is ignored.
fn client_ip(st: &State, conn: Option<Conn>, headers: &[(String, String)]) -> String {
    if let Some(name) = &st.client_ip_header
        && let Some(v) = header(headers, name)
        && let Some(last) = v.rsplit(',').map(str::trim).find(|x| !x.is_empty())
    {
        return last.to_string();
    }
    conn.map(|c| c.peer.ip().to_canonical().to_string()).unwrap_or_default()
}

/// A Host header naming this machine: localhost (or a name under .localhost), 127.x.x.x or [::1].
fn loopback_host(host: &str) -> bool {
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or_default()
    } else {
        host.rsplit_once(':').map_or(host, |(h, p)| if p.bytes().all(|b| b.is_ascii_digit()) { h } else { host })
    };
    let name = name.to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return true;
    }
    name.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.to_canonical().is_loopback())
}

/// Cookies are Secure, except for a request that came over plain HTTP to a loopback address
/// (`shadow serve` on your own machine): browsers and HTTP clients drop Secure cookies sent
/// over http://, which made sign-in impossible to try locally. The connection, the Host it
/// names and the absence of proxy headers must all say so; anything else keeps Secure.
fn plain_loopback(st: &State, conn: Option<Conn>, headers: &[(String, String)]) -> bool {
    let Some(c) = conn else { return false };
    if st.always_secure_cookies || c.tls || !c.local.ip().to_canonical().is_loopback() {
        return false;
    }
    if ["forwarded", "x-forwarded-proto", "x-forwarded-for", "x-forwarded-host"].iter().any(|k| header(headers, k).is_some()) {
        return false;
    }
    header(headers, "host").is_some_and(loopback_host)
}

/// Drop the Secure attribute from every Set-Cookie.
fn without_secure(headers: Vec<(String, String)>) -> Vec<(String, String)> {
    headers
        .into_iter()
        .map(|(k, v)| {
            if k != "set-cookie" {
                return (k, v);
            }
            let v = v.split(';').filter(|a| !a.trim().eq_ignore_ascii_case("secure")).collect::<Vec<_>>().join(";");
            (k, v)
        })
        .collect()
}

async fn handle(st: Arc<State>, req: Request<Incoming>) -> Result<Response<Body>, Infallible> {
    let conn = req.extensions().get::<Conn>().copied();
    let method = req.method().as_str().to_string();
    let uri = req.uri().path_and_query().map(|p| p.as_str().to_string()).unwrap_or_else(|| "/".into());
    if method == "POST" && uri.split('?').next() == Some(REFRESH_PATH) {
        return Ok(refresh_now(&st).await);
    }
    if method == "GET" && uri.split('?').next() == Some(HEALTH_PATH) {
        return Ok(health(&st));
    }
    let mut headers = lower_headers(req.headers());
    let relax = plain_loopback(&st, conn, &headers);
    let explain = st.explain && relax;
    if let Some(dev) = st.dev.as_ref().filter(|_| uri.split('?').next() == Some(DEV_PATH)) {
        if method == "GET" {
            return Ok(crate::dev::answer(&st, dev, &uri, &headers, explain).await);
        }
        if method == "POST" {
            const LONGEST: usize = 64 * 1024;
            if let Some(report) = read_body(Some(req.into_body()), &headers, LONGEST).await.filter(|_| explain) {
                crate::dev::reported(&st, dev, &headers, &report);
            }
            return Ok(response(204, &[], full(Bytes::new())));
        }
    }
    let ip = client_ip(&st, conn, &headers);
    let wants_upgrade = header(&headers, "upgrade").is_some_and(|u| u.eq_ignore_ascii_case("websocket"));
    if wants_upgrade {
        return Ok(upgrade(st, req, method, uri, headers, ip).await);
    }
    let body = Some(req.into_body());
    let last_event = header(&headers, "last-event-id").map(String::from);
    let cookies = |hs: Vec<(String, String)>| if relax { without_secure(hs) } else { hs };
    let accept = header(&headers, "accept-encoding").map(String::from);
    // Who reads what the server says itself: a person, if a browser asks for a page.
    let page = shadow_runtime::router::prefers_html(header(&headers, "accept")).then(|| (method.clone(), path_and_query(&uri).0));
    // One made of this version, or a newer one, is loaded again when there is another.
    let dev = st.dev.as_ref().filter(|_| page.is_some() && method == "GET" && header(&headers, "x-live").is_none());
    let follows = dev.map(|dev| (dev, crate::dev::version(&st)));
    if follows.is_some() {
        // What the browser still has may be a page from before that doesn't.
        headers.retain(|(k, _)| k != "if-none-match" && k != "if-modified-since");
    }
    let said = |own: Own| {
        let own = match &page {
            Some((method, path)) if own.status >= 400 => match (own.page(method, path, explain), &follows) {
                (page, Some((dev, of))) => dev.follow_own(of, explain, page),
                (page, None) => page,
            },
            _ => own,
        };
        let (headers, body) = compress(own.status, cookies(own.headers), own.body, accept.as_deref());
        response(own.status, &headers, full(body))
    };
    match st.answer(Req { method, uri, headers, body, client_ip: ip }, false).await {
        Ok(Outcome::Plain { status, headers, body }) => {
            let (headers, body) = match &follows {
                Some((dev, of)) => dev.follow(of, explain, headers, body),
                None => (headers, body),
            };
            let (headers, body) = compress(status, cookies(headers), body, accept.as_deref());
            Ok(response(status, &headers, full(body)))
        }
        Ok(Outcome::Own(own)) => Ok(said(*own)),
        Ok(Outcome::Body { status, headers, body }) => Ok(response(status, &cookies(headers), body)),
        Ok(Outcome::Stream { spec: StreamSpec::Events { topics, named }, headers, .. }) => {
            Ok(serve_events(&st, topics, named, cookies(headers), last_event).unwrap_or_else(|own| said(*own)))
        }
        Ok(Outcome::Stream { spec: StreamSpec::Body { status, body }, headers, rec, route, incoming }) => {
            Ok(serve_body(&st, status, body, cookies(headers), rec, route, incoming).unwrap_or_else(|own| said(*own)))
        }
        Ok(Outcome::Stream { .. }) => Ok(said(Own::error(500, "internal error", vec![]))),
        Err(e) => {
            st.log.error(&e);
            Ok(said(Own::error(500, "internal error", vec![]).explained(&format!("{} can't answer", st.env), &e, "")))
        }
    }
}

/// The smallest body worth compressing.
const COMPRESS_MIN: usize = 1024;

/// Text, JSON, HTML, JavaScript, XML and SVG compress well; images, archives and streams don't
/// (they are compressed already, or sent as they happen).
fn compressible(content_type: &str) -> bool {
    let t = content_type.split(';').next().unwrap_or_default().trim().to_ascii_lowercase();
    (t.starts_with("text/") && t != "text/event-stream")
        || matches!(t.as_str(), "application/json" | "application/javascript" | "application/xml" | "image/svg+xml" | "application/manifest+json")
        || (t.starts_with("application/") && (t.ends_with("+json") || t.ends_with("+xml")))
}

/// The coding to answer with, from `Accept-Encoding`: brotli when the client takes it, else
/// gzip, else none. A coding with `q=0` is refused.
fn coding_for(accept: &str) -> Option<&'static str> {
    let mut br = false;
    let mut gzip = false;
    for part in accept.split(',') {
        let mut it = part.split(';');
        let name = it.next().unwrap_or_default().trim().to_ascii_lowercase();
        let q = it.find_map(|p| p.trim().strip_prefix("q=").map(|q| q.trim().parse::<f32>().unwrap_or(0.0))).unwrap_or(1.0);
        if q <= 0.0 {
            continue;
        }
        match name.as_str() {
            "br" => br = true,
            "gzip" | "x-gzip" => gzip = true,
            "*" => {
                br = true;
                gzip = true;
            }
            _ => {}
        }
    }
    if br {
        Some("br")
    } else if gzip {
        Some("gzip")
    } else {
        None
    }
}

/// `body` in brotli: quality 5 suits a page made for one request.
///
/// The encoder gets all of it at once, and the smallest window that holds it. Given the body in
/// pieces and its usual window, it first clears 8 MB for what may still come, which takes nearly
/// as long as compressing a page. The answer is as small either way.
pub(crate) fn brotli(body: &[u8], quality: i32) -> Option<Vec<u8>> {
    // Not under 18: up to 16 the encoder looks for matches in another, far slower way.
    let lgwin = (18..22).find(|w| body.len() <= (1 << w) - 16).unwrap_or(22);
    let params = brotli::enc::BrotliEncoderParams { quality, lgwin, ..Default::default() };
    let mut out = Vec::with_capacity(body.len() / 3);
    let (mut input, mut output) = (vec![0; body.len()], [0; 4096]);
    let alloc = brotli::enc::StandardAlloc::default();
    brotli::BrotliCompressCustomAlloc(&mut &body[..], &mut out, &mut input, &mut output, &params, alloc).ok()?;
    Some(out)
}

pub(crate) fn gzip(body: &[u8]) -> Option<Vec<u8>> {
    use std::io::Write;
    let mut enc = flate2::write::GzEncoder::new(Vec::with_capacity(body.len() / 3), flate2::Compression::new(6));
    enc.write_all(body).ok().and_then(|_| enc.finish().ok())
}

/// Compress an answer's body for a client that accepts it (decision D7: on for text of 1 KiB
/// or more, in the server, so no program needs to think about it). An `ETag` becomes weak,
/// since the bytes sent are no longer the body it names.
fn compress(status: u16, mut headers: Vec<(String, String)>, body: Bytes, accept: Option<&str>) -> (Vec<(String, String)>, Bytes) {
    let get = |hs: &[(String, String)], k: &str| hs.iter().find(|(n, _)| n.eq_ignore_ascii_case(k)).map(|(_, v)| v.clone());
    if body.len() < COMPRESS_MIN
        || matches!(status, 100..=199 | 204 | 206 | 304)
        || get(&headers, "content-encoding").is_some()
        || !get(&headers, "content-type").is_some_and(|t| compressible(&t))
    {
        return (headers, body);
    }
    headers.push(h("vary", "accept-encoding"));
    let Some(coding) = accept.and_then(coding_for) else { return (headers, body) };
    let out = match coding {
        "br" => brotli(&body, 5),
        _ => gzip(&body),
    };
    let Some(out) = out.filter(|o| o.len() < body.len()) else { return (headers, body) };
    for (k, v) in headers.iter_mut() {
        if k.eq_ignore_ascii_case("etag") && !v.starts_with("W/") {
            *v = format!("W/{v}");
        }
    }
    headers.retain(|(k, _)| !k.eq_ignore_ascii_case("content-length"));
    headers.push(h("content-encoding", coding));
    (headers, Bytes::from(out))
}

/// GET /.well-known/shadow/health: "serving #x", and with pull and keep, whether the Hub answers.
fn health(st: &Arc<State>) -> Response<Body> {
    let cur = st.current();
    let ns = cur.as_ref().and_then(|x| x.rec.ns.clone());
    let down = st.kept.as_ref().and_then(|k| k.hub_down_since());
    let mut status = match &ns {
        Some(n) => format!("serving {}", short_hash(n)),
        None => "serving nothing yet".to_string(),
    };
    if let Some(t) = down {
        status.push_str(&format!(", Hub unreachable since {}", shadow_deploy::util::iso(t)));
    }
    let stays = st.stays();
    status.push_str(match stays {
        Some("update") => ", needs an update to serve the newest version",
        Some("tables") => ", couldn't change its tables for the newest version",
        Some(_) => ", can't open the secrets of the newest version",
        None => "",
    });
    let body = serde_json::json!({
        "env": st.env,
        "ns": ns,
        "seq": cur.as_ref().map(|x| x.rec.seq),
        "stays": stays,
        "hub": if st.kept.is_none() { serde_json::Value::Null } else { serde_json::json!({ "reachable": down.is_none(), "downSince": down.map(shadow_deploy::util::iso) }) },
        "status": status,
    })
    .to_string()
        + "\n";
    let code = if cur.is_some() { 200 } else { 503 };
    response(code, &[h("content-type", "application/json"), h("cache-control", "no-store")], full(body))
}

/// POST /.well-known/shadow/refresh: read the pointer now. It only ever causes a verified re-read.
async fn refresh_now(st: &Arc<State>) -> Response<Body> {
    match st.push().await {
        Ok(cur) => {
            let mut body = serde_json::json!({ "env": st.env, "ns": cur.as_ref().and_then(|x| x.rec.ns.clone()), "seq": cur.as_ref().map(|x| x.rec.seq) });
            // Only whether a migration failed, never its message: that stays in the server log.
            if st.migration_failed.lock().unwrap().is_some() {
                body["migrationFailed"] = serde_json::Value::Bool(true);
            }
            if st.too_old.lock().unwrap().is_some() {
                body["serverTooOld"] = serde_json::Value::Bool(true);
            }
            let body = body.to_string() + "\n";
            response(200, &[h("content-type", "application/json"), h("cache-control", "no-store")], full(body))
        }
        Err(e) => {
            st.log.warn(format!("refresh failed: {e}"));
            error_response(502, "could not read the pointer")
        }
    }
}

/// Follow a topic for a client. One that can't be a topic's name is told in the log.
async fn follow(st: &State, topic: &str, tx: &mpsc::UnboundedSender<Delivered>, after: Option<i64>) -> Option<crate::events::Subscription> {
    let followed = st.hub.subscribe(topic, tx.clone(), after).await;
    followed.inspect_err(|e| st.log.warn(format!("following a topic failed: {e}"))).ok()
}

/// Server-sent events. Each event has an id, `topic@seq`, which a reconnecting browser sends
/// back. Events have no name (no `event:` line) unless the route asked for named ones, since
/// a browser's EventSource.onmessage only sees unnamed events. (Response.namedEvents names
/// them after their topic.)
fn serve_events(st: &Arc<State>, topics: Vec<String>, named: bool, headers: Vec<(String, String)>, last: Option<String>) -> Result<Response<Body>, Box<Own>> {
    let guard = open_one(st).ok_or_else(|| Box::new(Own::error(503, "too many open streams", vec![])))?;
    let (tx, rx) = mpsc::channel::<Bytes>(64);
    let st2 = st.clone();
    // Last-Event-ID is "topic@seq": resume that topic after seq.
    let last = last.and_then(|l| {
        let (t, s) = l.rsplit_once('@')?;
        if t.is_empty() || t.contains('@') || s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some((t.to_string(), s.parse::<i64>().ok()?))
    });
    tokio::spawn(async move {
        let _guard = guard;
        let (dtx, mut drx) = mpsc::unbounded_channel::<Delivered>();
        if tx.send(Bytes::from_static(b": open\n\n")).await.is_err() {
            return;
        }
        let mut subs = Vec::new();
        for topic in &topics {
            let after = last.as_ref().filter(|(t, _)| t == topic).map(|(_, s)| *s);
            subs.extend(follow(&st2, topic, &dtx, after).await);
        }
        let mut beat = tokio::time::interval(Duration::from_secs(15));
        beat.tick().await;
        let mut stop = st2.stop.subscribe();
        loop {
            tokio::select! {
                Some(e) = drx.recv() => {
                    let data: Vec<String> = e.data.split('\n').map(|l| format!("data: {}", l.strip_suffix('\r').unwrap_or(l))).collect();
                    let name = if named { format!("event: {}\n", e.topic) } else { String::new() };
                    let msg = format!("id: {}@{}\n{name}{}\n\n", e.topic, e.seq, data.join("\n"));
                    if tx.send(Bytes::from(msg)).await.is_err() { break; }
                }
                _ = beat.tick() => if tx.send(Bytes::from_static(b": ping\n\n")).await.is_err() { break; },
                _ = tx.closed() => break,
                _ = stopped(&mut stop) => break,
            }
        }
        drop(subs);
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(Frame::data(b)), rx)) });
    let mut hs: Vec<(String, String)> = headers.into_iter().filter(|(k, _)| k != "content-type").collect();
    hs.push(h("content-type", "text/event-stream; charset=utf-8"));
    hs.push(h("cache-control", "no-cache"));
    hs.push(h("x-accel-buffering", "no"));
    Ok(response(200, &hs, BodyExt::boxed(StreamBody::new(stream))))
}

/// A body the program writes as it goes (Response.stream). The status and headers go out at
/// once; the body runs in its own coroutine on an evaluation thread, and each part it writes
/// waits until the client has room for it. When the client goes away (or the server stops), the
/// body's next write fails and it stops there.
fn serve_body(
    st: &Arc<State>,
    status: u16,
    body: Value,
    headers: Vec<(String, String)>,
    rec: Arc<EnvRecord>,
    route: String,
    incoming: Option<Arc<Arriving>>,
) -> Result<Response<Body>, Box<Own>> {
    let guard = open_one(st).ok_or_else(|| Box::new(Own::error(503, "too many open streams", vec![])))?;
    let (tx, rx) = mpsc::channel::<Bytes>(16);
    let st2 = st.clone();
    let ns = rec.ns.clone().unwrap_or_default();
    let request = header(&headers, "x-request-id").map(String::from);
    tokio::spawn(async move {
        let _guard = guard;
        let st3 = st2.clone();
        let stop = st2.stop.subscribe();
        let r = st2
            .pool
            .run(move || {
                let sink: shadow_runtime::eval::Sink = Arc::new(move |part: Vec<u8>| {
                    let (tx, mut stop) = (tx.clone(), stop.clone());
                    co_await(async move {
                        tokio::select! {
                            r = tx.send(Bytes::from(part)) => r.map_err(|_| "the client went away".to_string()),
                            _ = stopped(&mut stop) => Err("the server is stopping".to_string()),
                        }
                    })
                });
                let rt = runtime(&st3, st3.handler.clone(), &rec);
                rt.set_incoming(incoming.map(|b| b as Arc<dyn BodySource>));
                rt.for_request(request.as_deref(), || rt.run_stream_body(&body, sink))
            })
            .await;
        match r {
            Ok(Ok(())) => {}
            Ok(Err(e)) if e.code == shadow_runtime::eval::CLIENT_GONE => {}
            Ok(Err(e)) => {
                let at = st2.defs.places(&ns, &e).await;
                st2.log.write(failure(format!("{route} streamed body"), &error_id(), &ns, None, &e, &at).with("route", route));
            }
            Err(e) => st2.log.write(Line::failed(format!("{route} streamed body"), &error_id(), e).with("route", route)),
        }
    });
    let stream = futures::stream::unfold(rx, |mut rx| async move { rx.recv().await.map(|b| (Ok::<_, Infallible>(Frame::data(b)), rx)) });
    Ok(response(status, &headers, BodyExt::boxed(StreamBody::new(stream))))
}

fn same_origin(origin: &str, host: Option<&str>) -> bool {
    let Ok(u) = url::Url::parse(origin) else { return false };
    let Some(hn) = u.host_str() else { return false };
    let mine = match u.port() {
        Some(p) => format!("{hn}:{p}"),
        None => hn.to_string(),
    };
    Some(mine.as_str()) == host
}

async fn upgrade(st: Arc<State>, mut req: Request<Incoming>, method: String, uri: String, headers: Vec<(String, String)>, client_ip: String) -> Response<Body> {
    let Some(key) = header(&headers, "sec-websocket-key").filter(|_| method == "GET").map(String::from) else {
        return error_response(400, "not a WebSocket upgrade");
    };
    // Browsers send cookies with cross-site WebSocket requests, so a page on another site could
    // act as the user. Only pages from this host may open a socket.
    if let Some(origin) = header(&headers, "origin")
        && !same_origin(origin, header(&headers, "host"))
    {
        return error_response(403, "WebSocket from another origin");
    }
    let Some(guard) = open_one(&st) else { return error_response(503, "too many open sockets") };
    let on_upgrade = hyper::upgrade::on(&mut req);
    let o = match st.answer(Req { method: method.clone(), uri: uri.clone(), headers: headers.clone(), body: None, client_ip: client_ip.clone() }, true).await {
        Ok(o) => o,
        Err(e) => {
            st.log.error(&e);
            return error_response(500, "internal error");
        }
    };
    let (spec, out_headers, rec, route) = match o {
        Outcome::Plain { status, headers, body } => return response(status, &headers, full(body)),
        Outcome::Own(own) => return response(own.status, &own.headers, full(own.body)),
        Outcome::Body { status, headers, body } => return response(status, &headers, body),
        Outcome::Stream { spec, headers, rec, route, .. } => (spec, headers, rec, route),
    };
    let mut hs = vec![
        h("upgrade", "websocket"),
        h("connection", "Upgrade"),
        h("sec-websocket-accept", tokio_tungstenite::tungstenite::handshake::derive_accept_key(key.as_bytes())),
    ];
    let policy = policy_of(&out_headers);
    hs.extend(out_headers.into_iter().filter(|(k, _)| k.starts_with("x-shadow-") || k == "set-cookie"));
    let st2 = st.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let Ok(up) = on_upgrade.await else { return };
        let cfg = WebSocketConfig { max_message_size: Some(16 * 1024 * 1024), max_frame_size: Some(16 * 1024 * 1024), ..Default::default() };
        let ws = WebSocketStream::from_raw_socket(TokioIo::new(up), Role::Server, Some(cfg)).await;
        match spec {
            StreamSpec::Live(spec) => serve_live(st2, ws, spec, policy, rec, route, Req { method, uri, headers, body: None, client_ip }).await,
            StreamSpec::Socket { topics, on_open, on_message, binary } => serve_socket(st2, ws, topics, on_open, on_message, binary, rec, route).await,
            StreamSpec::Events { .. } | StreamSpec::Body { .. } => {}
        }
    });
    let mut r = response(101, &hs, full(Bytes::new()));
    r.headers_mut().remove("x-content-type-options");
    r
}

type Ws = WebSocketStream<TokioIo<hyper::upgrade::Upgraded>>;

fn close_msg(code: u16, reason: &str) -> Message {
    Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: reason.to_string().into() }))
}

/// Split a socket: a writer task takes messages from a channel, so topic events and replies can be sent from anywhere.
fn split(ws: Ws) -> (mpsc::UnboundedSender<Message>, futures::stream::SplitStream<Ws>) {
    let (mut sink, stream) = ws.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<Message>();
    tokio::spawn(async move {
        while let Some(m) = rx.recv().await {
            let closing = matches!(m, Message::Close(_));
            if sink.send(m).await.is_err() || closing {
                break;
            }
        }
        let _ = sink.close().await;
    });
    (tx, stream)
}

/// What a socket handler returned, as messages to send: a list of them, a single one, or Unit for none.
fn socket_messages(v: &Value, binary: bool) -> Vec<Message> {
    let items = match v {
        Value::Unit => vec![],
        Value::List(xs) => xs.iter().collect(),
        _ => vec![v],
    };
    items
        .into_iter()
        .filter_map(|r| {
            if !binary {
                return Some(Message::Text(r.as_str().unwrap_or_default().to_string()));
            }
            let Value::Ctor(c) = r else { return None };
            if r.is_ctor("BinaryMessage") {
                match c.a.first() {
                    Some(Value::Bytes(b)) => Some(Message::Binary(b.to_vec())),
                    _ => None,
                }
            } else {
                Some(Message::Text(c.a.first().and_then(|x| x.as_str()).unwrap_or_default().to_string()))
            }
        })
        .collect()
}

/// Run a socket's handler (onOpen or onMessage) on the version that accepted the socket, with
/// its grants and fuel, and send what it returns. A failure is logged under an id and closes the
/// socket with 1011; false then.
#[allow(clippy::too_many_arguments)]
async fn socket_step(
    st: &Arc<State>,
    rec: &Arc<EnvRecord>,
    route: &str,
    what: &str,
    f: &Value,
    args: Vec<Value>,
    binary: bool,
    out: &mpsc::UnboundedSender<Message>,
) -> bool {
    let (st2, f, rec2) = (st.clone(), f.clone(), rec.clone());
    let r = st
        .pool
        .run(move || {
            let rt = runtime(&st2, st2.handler.clone(), &rec2);
            rt.call_value(&f, args)
        })
        .await;
    match r {
        Ok(Ok(v)) => {
            for m in socket_messages(&v, binary) {
                let _ = out.send(m);
            }
            true
        }
        Ok(Err(e)) => {
            let id = error_id();
            let ns = rec.ns.as_deref().unwrap_or_default();
            let at = st.defs.places(ns, &e).await;
            st.log.write(failure(format!("{route} socket {what}"), &id, ns, None, &e, &at).with("route", route));
            let _ = out.send(close_msg(1011, &format!("internal error (error {id})")));
            false
        }
        Err(e) => {
            let id = error_id();
            st.log.write(Line::failed(format!("{route} socket {what}"), &id, e).with("route", route));
            let _ = out.send(close_msg(1011, &format!("internal error (error {id})")));
            false
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn serve_socket(
    st: Arc<State>,
    ws: Ws,
    topics: Vec<String>,
    on_open: Option<Value>,
    on_message: Value,
    binary: bool,
    rec: Arc<EnvRecord>,
    route: String,
) {
    let (out, mut input) = split(ws);
    let (dtx, mut drx) = mpsc::unbounded_channel::<Delivered>();
    let mut subs = Vec::new();
    for t in &topics {
        subs.extend(follow(&st, t, &dtx, None).await);
    }
    // onOpen runs once, before anything else is sent: topic events wait in the channel until it is done.
    if let Some(f) = &on_open
        && !socket_step(&st, &rec, &route, "open", f, vec![], binary, &out).await
    {
        return;
    }
    let out2 = out.clone();
    let fwd = tokio::spawn(async move {
        while let Some(e) = drx.recv().await {
            if out2.send(Message::Text(e.data)).is_err() {
                break;
            }
        }
    });
    let mut stop = st.stop.subscribe();
    // Messages run one at a time, in order, on the version that accepted the socket.
    loop {
        let arg = tokio::select! {
            m = input.next() => match m {
                Some(Ok(Message::Text(t))) => if binary { Value::ctor("TextMessage", vec![Value::text(t)]) } else { Value::text(t) },
                Some(Ok(Message::Binary(b))) => {
                    if !binary { let _ = out.send(close_msg(1003, "this socket takes text messages")); break; }
                    match shadow_runtime::bytes::bytes_value(b.to_vec()) {
                        Ok(v) => Value::ctor("BinaryMessage", vec![v]),
                        Err(_) => { let _ = out.send(close_msg(1009, "message too big")); break; }
                    }
                }
                Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                Some(Ok(_)) => continue,
            },
            _ = stopped(&mut stop) => { let _ = out.send(close_msg(1001, "server stopping")); break; }
        };
        if !socket_step(&st, &rec, &route, "message", &on_message, vec![arg], binary, &out).await {
            break;
        }
    }
    drop(subs);
    fwd.abort();
}

/// What a live session's step needs: a fresh runtime per call.
struct ServerIo {
    st: Arc<State>,
    rec: Arc<EnvRecord>,
    route: String,
    out: std::cell::RefCell<Vec<String>>,
}

impl LiveIo for ServerIo {
    fn apply(&self, f: &Value, args: Vec<Value>) -> Result<Value, Error> {
        runtime(&self.st, self.st.handler.clone(), &self.rec).call_value(f, args)
    }
    fn send(&self, text: String) {
        self.out.borrow_mut().push(text);
    }
    fn fail(&self, wher: &str, e: &Error) -> String {
        if let Some(message) = rules::for_client(e) {
            return sentence(&message);
        }
        let ns = self.rec.ns.as_deref().unwrap_or_default();
        let at = co_await(self.st.defs.places(ns, e));
        if e.code == BUSY {
            let busy = format!("{} live {wher} could not write: {}", self.route, e.text);
            self.st.log.write(traced(Line::new(Level::Warn, busy).with("route", self.route.as_str()), e, &at));
            return "This could not be saved just now. Try again in a moment.".into();
        }
        let id = error_id();
        self.st.log.write(failure(format!("{} live {wher}", self.route), &id, ns, None, e, &at).with("route", self.route.as_str()));
        format!("something went wrong (error {id})")
    }
    fn form(&self, fields: serde_json::Map<String, serde_json::Value>, dict: &Value) -> Result<Result<Value, String>, Error> {
        let f = dict.field("fromForm").cloned().unwrap_or_default();
        let r = self.apply(&f, vec![Value::json(serde_json::Value::Object(fields))])?;
        let Value::Ctor(c) = &r else { return Ok(Ok(Value::Unit)) };
        if &*c.c == "Err" {
            return Ok(Err(c.a.first().map(shadow_runtime::show_value).map(|s| s.trim_matches('"').to_string()).unwrap_or_default()));
        }
        Ok(Ok(c.a.first().cloned().unwrap_or_default()))
    }
}

/// The types a live view keeps between versions: update's model and message.
fn live_types(defs: &ServerDefs, update: &Value) -> Option<Vec<Type>> {
    match update.bare() {
        Value::Fn(f) => sig_params(&*defs.get(&f.h).ok()?).map(<[Type]>::to_vec),
        Value::Clo(c) => match &c.lam.get().k {
            ExprKind::Lam { params, .. } => Some(params.iter().map(|p| p.t.clone()).collect()),
            _ => None,
        },
        _ => None,
    }
}

/// Whether a new version's page can go on with the model of the version before, and with the
/// messages still on their way: `update` takes the same types. A helper that takes any model
/// (`fn page<m>(init: fn() -> m, ...)`) doesn't say which types those are. There the model stays
/// only when the new page is made of the same functions.
fn keeps_model(defs: &ServerDefs, was: &LiveSpec, now: &LiveSpec) -> bool {
    let (Some(before), Some(after)) = (live_types(defs, &was.update), live_types(defs, &now.update)) else { return false };
    let mut open = false;
    for t in &after {
        walk_type(t, &mut |t| open |= matches!(t, Type::Param { .. }));
    }
    let same = |a: &Value, b: &Value| shadow_runtime::value::same_function(a, b);
    let subs = || match (&was.subs, &now.subs) {
        (Some(a), Some(b)) => same(a, b),
        (_, now) => now.is_none(),
    };
    before == after && (!open || same(&was.update, &now.update) && same(&was.view, &now.view) && subs())
}

/// What a page may load and who may frame it, which a browser goes by until it loads the page again.
fn policy_of(headers: &[(String, String)]) -> Option<String> {
    header(headers, "content-security-policy").map(String::from)
}

async fn serve_live(st: Arc<State>, ws: Ws, spec: LiveSpec, policy: Option<String>, rec: Arc<EnvRecord>, route: String, again: Req) {
    let (out, mut input) = split(ws);
    let (dtx, mut drx) = mpsc::unbounded_channel::<Delivered>();
    let (ttx, mut trx) = mpsc::unbounded_channel::<String>();
    let mut topics: HashMap<String, crate::events::Subscription> = HashMap::new();
    let mut timers: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    let (ktx, mut krx) = mpsc::unbounded_channel::<(String, u64, Result<Value, Error>)>();
    let mut tasks: HashMap<String, tokio::task::JoinHandle<()>> = HashMap::new();
    let mut session = Some(LiveSession::new(spec));
    let mut rec = rec;
    let mut held_rx = st.held.subscribe();
    held_rx.mark_unchanged();
    let mut stop = st.stop.subscribe();

    // One step at a time, in order, in an evaluation coroutine.
    macro_rules! step {
        ($s:expr) => {{
            let (st2, rec2, route2) = (st.clone(), rec.clone(), route.clone());
            let mut sess = session.take().expect("a session between steps");
            let s = $s;
            match st
                .pool
                .run(move || {
                    let io = ServerIo { st: st2, rec: rec2, route: route2, out: Default::default() };
                    sess.run(&io, s);
                    let msgs = io.out.into_inner();
                    (sess, msgs)
                })
                .await
            {
                Ok((mut sess, msgs)) => {
                    for m in msgs {
                        let _ = out.send(Message::Text(m));
                    }
                    for c in std::mem::take(&mut sess.changes) {
                        match c {
                            SubChange::Topic { key, topic } => {
                                if let Some(s) = follow(&st, &topic, &dtx, None).await {
                                    topics.insert(key, s);
                                }
                            }
                            SubChange::Every { key, ms } => {
                                let (ttx, k) = (ttx.clone(), key.clone());
                                let t = tokio::spawn(async move {
                                    let mut iv = tokio::time::interval(Duration::from_millis(ms));
                                    iv.tick().await;
                                    loop {
                                        iv.tick().await;
                                        if ttx.send(k.clone()).is_err() {
                                            break;
                                        }
                                    }
                                });
                                if let Some(old) = timers.insert(key, t) {
                                    old.abort();
                                }
                            }
                            SubChange::Task { key, run, work } => {
                                // Its own coroutine, so the page keeps answering while it runs.
                                let (st3, rec3, route3, ktx, k) = (st.clone(), rec.clone(), route.clone(), ktx.clone(), key.clone());
                                let t = tokio::spawn(async move {
                                    let pool = st3.pool.clone();
                                    let out = pool.run(move || {
                                        let io = ServerIo { st: st3, rec: rec3, route: route3, out: Default::default() };
                                        io.apply(&work, vec![])
                                    });
                                    let out = match out.await {
                                        Ok(r) => r,
                                        Err(e) => Err(shadow_runtime::eval::rt_error("runtime", e)),
                                    };
                                    let _ = ktx.send((k, run, out));
                                });
                                if let Some(old) = tasks.insert(key, t) {
                                    old.abort();
                                }
                            }
                            SubChange::Stop { key } => {
                                topics.remove(&key);
                                if let Some(t) = timers.remove(&key) {
                                    t.abort();
                                }
                                if let Some(t) = tasks.remove(&key) {
                                    t.abort();
                                }
                            }
                        }
                    }
                    session = Some(sess);
                    true
                }
                Err(e) => {
                    st.log.write(Line::new(Level::Error, format!("{route} live view stopped: {e}")).with("route", route.as_str()));
                    let _ = out.send(close_msg(1011, "internal error"));
                    false
                }
            }
        }};
    }

    if step!(Step::Start) {
        loop {
            tokio::select! {
                m = input.next() => match m {
                    Some(Ok(Message::Text(t))) => { if !step!(Step::Receive(t)) { break; } }
                    Some(Ok(Message::Binary(_))) => { let _ = out.send(close_msg(1003, "a live view takes text messages")); break; }
                    Some(Ok(Message::Close(_))) | None | Some(Err(_)) => break,
                    Some(Ok(_)) => {}
                },
                Some(e) = drx.recv() => { if !step!(Step::Topic(format!("topic:{}", e.topic), e.data)) { break; } }
                Some(k) = trx.recv() => { if !step!(Step::Every(k)) { break; } }
                Some((k, run, out)) = krx.recv() => { if !step!(Step::Task(k, run, out)) { break; } }
                Ok(()) = held_rx.changed() => {
                    // A promote moves the view to the new version. If update still takes the same model and
                    // message types, and the page keeps its policy, the model carries over and the browser gets
                    // only what the new view changed. Otherwise the page reloads and starts again from init.
                    let next = held_rx.borrow_and_update().clone();
                    let Some(next) = next else { continue };
                    if next.rec.ns.is_none() || next.rec.ns == rec.ns { continue; }
                    let was = rec.clone();
                    rec = next.rec.clone();
                    let o2 = st.answer(Req { method: again.method.clone(), uri: again.uri.clone(), headers: again.headers.clone(), body: None, client_ip: again.client_ip.clone() }, true).await;
                    let same = |headers: &[(String, String)]| policy_of(headers) == policy;
                    let Some(spec2) = (match o2 {
                        Ok(Outcome::Stream { spec: StreamSpec::Live(spec2), headers, .. }) if same(&headers) => Some(spec2),
                        _ => None,
                    }) else {
                        let _ = out.send(Message::Text(r#"{"t":"reload"}"#.into()));
                        continue;
                    };
                    let before = session.as_ref().map(|s| s.spec.clone());
                    let (after, defs) = (spec2.clone(), st.defs.clone());
                    let keep = st.pool.run(move || before.is_some_and(|b| keeps_model(&defs, &b, &after))).await.unwrap_or(false);
                    if !keep {
                        let _ = out.send(Message::Text(r#"{"t":"reload"}"#.into()));
                        continue;
                    }
                    st.log.info(format!("{route} live view moved from {} to {}, keeping its model", short_hash(was.ns.as_deref().unwrap_or_default()), short_hash(next.rec.ns.as_deref().unwrap_or_default())));
                    if !step!(Step::Swap(spec2)) { break; }
                }
                _ = stopped(&mut stop) => { let _ = out.send(close_msg(1001, "server stopping")); break; }
            }
        }
    }
    if let Some(mut s) = session {
        s.close();
    }
    for (_, t) in timers.into_iter().chain(tasks) {
        t.abort();
    }
}

// ---------- TLS ----------

/// A certificate (chain) and its private key, both PEM: what --tls-cert and --tls-key name.
/// With one, a server speaks HTTP/2 over TLS, and HTTP/1.1 on the same port (ALPN h2, http/1.1).
#[derive(Clone)]
pub struct Tls {
    pub cert: Vec<u8>,
    pub key: Vec<u8>,
}

/// How long a client has to finish the TLS handshake.
pub const TLS_HANDSHAKE: Duration = Duration::from_secs(10);

impl Tls {
    /// Read the certificate and key files.
    pub fn read(cert: impl AsRef<std::path::Path>, key: impl AsRef<std::path::Path>) -> std::io::Result<Tls> {
        let read = |p: &std::path::Path| std::fs::read(p).map_err(|e| std::io::Error::new(e.kind(), format!("could not read {}: {e}", p.display())));
        Ok(Tls { cert: read(cert.as_ref())?, key: read(key.as_ref())? })
    }

    /// A TLS acceptor offering HTTP/2 first, then HTTP/1.1.
    pub fn acceptor(&self) -> std::io::Result<tokio_rustls::TlsAcceptor> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        let bad = |m: String| std::io::Error::new(std::io::ErrorKind::InvalidInput, m);
        let certs =
            CertificateDer::pem_slice_iter(&self.cert).collect::<Result<Vec<_>, _>>().map_err(|e| bad(format!("the TLS certificate is not PEM: {e}")))?;
        if certs.is_empty() {
            return Err(bad("the TLS certificate file holds no certificate (PEM)".into()));
        }
        let key = PrivateKeyDer::from_pem_slice(&self.key).map_err(|e| bad(format!("the TLS key file holds no private key (PEM): {e}")))?;
        // ring, as reqwest's rustls: no C toolchain to build. Deprecated only for lacking post-quantum key exchange.
        #[expect(deprecated, reason = "ring is deprecated only for lacking post-quantum key exchange")]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| bad(e.to_string()))?
            .with_no_client_auth()
            .with_single_cert(certs, key)
            .map_err(|e| bad(format!("the TLS certificate and key do not go together: {e}")))?;
        cfg.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
        Ok(tokio_rustls::TlsAcceptor::from(Arc::new(cfg)))
    }
}

/// HTTP/2 carries the host in :authority, which hyper keeps in the URI. Handlers read the
/// Host header, so set it from there when the client sent none.
pub fn host_from_authority<B>(req: &mut Request<B>) {
    if req.headers().contains_key(hyper::header::HOST) {
        return;
    }
    if let Some(a) = req.uri().authority().and_then(|a| HeaderValue::from_str(a.as_str()).ok()) {
        req.headers_mut().insert(hyper::header::HOST, a);
    }
}

// ---------- the server ----------

pub struct Server {
    pub addr: SocketAddr,
    st: Arc<State>,
    done: tokio::task::JoinHandle<()>,
}

impl Server {
    /// Stop serving: close open streams and sockets, then wait (up to 10 s) for open requests to finish.
    pub async fn stop(self) {
        let _ = self.st.stop.send(true);
        let _ = self.done.await;
    }

    /// The SQL engine this server keeps its tables in, if any.
    pub fn tables(&self) -> Option<Arc<SqlTables>> {
        self.st.tables.clone()
    }

    /// The version being served, as last read.
    pub fn serving(&self) -> Option<Held> {
        self.st.current()
    }

    /// Read the pointer now. Why the newest version isn't served after that, if it isn't.
    pub async fn refresh(&self) -> Result<Option<String>, String> {
        self.st.push().await?;
        Ok(self.st.held_back())
    }

    /// The rows in each table, counted up to `most`.
    pub async fn rows_up_to(&self, most: usize) -> Result<BTreeMap<String, usize>, String> {
        let Some(tables) = self.tables() else { return Ok(BTreeMap::new()) };
        self.st.pool.run(move || tables.rows_up_to(most)).await?.map_err(|e| e.message())
    }

    /// Why the newest code isn't what is served, for the pages that are open (with
    /// `ServeOptions::follow`). None: it is.
    pub fn says(&self, wrong: Option<&str>) {
        if let Some(dev) = &self.st.dev {
            dev.says(wrong);
        }
    }
}

/// Resolves once the server is stopping, even if the stop was sent before this was called.
pub(crate) async fn stopped(rx: &mut watch::Receiver<bool>) {
    let _ = rx.wait_for(|v| *v).await;
}

/// Serve `env` on a port. `cb` loads code (and is shared by nothing else); `envs` reads and verifies the pointer.
pub async fn serve(cb: Codebase, mut envs: Environments, env: &str, mut opts: ServeOptions, log: Log) -> std::io::Result<Server> {
    // Signatures, the trust log and records, for the builtins that check them.
    shadow_deploy::platform::install();
    // A certificate that can't be used is refused before anything starts.
    let acceptor = opts.tls.as_ref().map(Tls::acceptor).transpose()?;
    let store = cb.store.clone();
    let defs = ServerDefs::new(cb);
    // A database that holds another environment's tables is refused here, before listening.
    // With none given, the tables live in memory for as long as this server runs.
    let db = match opts.db.take() {
        Some(db) => db,
        None => shadow_db::open_database("sqlite::memory:", &[&shadow_db_sqlite::DRIVER], None, None).map_err(|e| std::io::Error::other(e.message()))?,
    };
    let tables = {
        let (d, st, name) = (defs.clone(), store.clone(), env.to_string());
        let t = tokio::task::spawn_blocking(move || SqlTables::open(db, Arc::new(d), &name, Some(st))).await.map_err(std::io::Error::other)?;
        Some(Arc::new(t.map_err(|e| std::io::Error::other(e.message()))?))
    };
    let hub = EventHub::new(store.clone(), env, opts.poll_ms, HOLE_MS);
    let uploads = Arc::new(Uploads::default());
    let handler = Arc::new(
        LiveHandler::new(store.clone(), env, Arc::new(defs.clone()), hub.clone(), uploads.clone(), log.clone())
            .with_sql(tables.clone())
            .with_config(opts.config.clone())
            .with_code_store(opts.code_store.clone())
            .with_objects(opts.objects.clone(), opts.master_key.clone()),
    );
    let (stop, _) = watch::channel(false);
    let (held, _) = watch::channel(None);
    let st: Arc<State> = Arc::new_cyclic(|weak: &Weak<State>| {
        let w = weak.clone();
        let name = env.to_string();
        // A promote made in this process: read the pointer at once.
        envs.on_write(move |e| {
            if e == name
                && let Some(st) = w.upgrade()
            {
                // push runs the read itself; its future is only for requests that wait on it.
                drop(st.push());
            }
        });
        State {
            env: env.to_string(),
            store,
            envs: tokio::sync::Mutex::new(envs),
            defs,
            handler,
            hub,
            uploads,
            pool: Pool::new(opts.eval_threads),
            log: log.about("env", env),
            held,
            check: Mutex::new(None),
            pushed: Mutex::new(None),
            open: AtomicUsize::new(0),
            max_streams: opts.max_streams,
            stop,
            rt: tokio::runtime::Handle::current(),
            kept: opts.kept.clone(),
            tables,
            migrating: tokio::sync::Mutex::new(()),
            aside: OnceLock::new(),
            slow: watch::Sender::new(false),
            migration_failed: Mutex::new(None),
            too_old: Mutex::new(None),
            always_secure_cookies: opts.always_secure_cookies,
            client_ip_header: opts.client_ip_header.as_ref().map(|h| h.to_ascii_lowercase()),
            assets: Default::default(),
            linked: Default::default(),
            realizing: Default::default(),
            resources: Arc::new(shadow_runtime::resources::Resources::new()),
            env_key: opts.env_key.clone(),
            env_key_file: opts.env_key_file.clone(),
            request_memory: opts.request_memory,
            request_ms: opts.request_ms,
            explain: opts.explain,
            dev: opts.follow.then(Dev::new),
            secrets_failed: Mutex::new(None),
            newest: Mutex::new(None),
            listens: OnceLock::new(),
        }
    });
    if let Some(t) = opts.tells.take() {
        crate::tells::start(&st, t, if acceptor.is_some() { "https" } else { "http" }).await;
    }
    // Read the pointer and load the served code before taking requests, so the first one is as
    // quick as any. If the tables take long, the version before serves until they are ready.
    let mut held = st.held.subscribe();
    tokio::select! {
        biased;
        r = st.read_pointer() => if let Err(e) = r {
            st.log.warn(format!("reading the pointer failed: {e}"));
        },
        _ = held.wait_for(Option::is_some) => {}
    }
    // Behind a hub: on (re)connecting, read everything again in case something was missed.
    if let Some(h) = &opts.watch {
        let (on_key, on_open) = (Arc::downgrade(&st), Arc::downgrade(&st));
        let pointer = format!("refs/env/{env}");
        let watching = h.watch(
            env,
            move |key| {
                let Some(st) = on_key.upgrade() else { return };
                if key == pointer {
                    drop(st.push());
                } else {
                    let hub = st.hub.clone();
                    st.rt.spawn(async move { hub.poll().await });
                }
            },
            move || {
                let Some(st) = on_open.upgrade() else { return };
                drop(st.push());
                let hub = st.hub.clone();
                st.rt.spawn(async move { hub.poll().await });
            },
        );
        let mut watch_stop = st.stop.subscribe();
        tokio::spawn(async move {
            stopped(&mut watch_stop).await;
            watching.abort();
        });
    }
    let timer_st = Arc::downgrade(&st);
    let mut timer_stop = st.stop.subscribe();
    let every = Duration::from_millis(opts.pointer_ms.max(10));
    tokio::spawn(async move {
        // While the pointer can't be read (the Hub is down), ask less and less often, up to every 30 s.
        let mut wait = every;
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = stopped(&mut timer_stop) => break,
            }
            let Some(st) = timer_st.upgrade() else { break };
            let f = st.read_pointer();
            let log = st.log.clone();
            drop(st);
            match f.await {
                Ok(_) => wait = every,
                Err(e) => {
                    if wait == every {
                        log.warn(format!("reading the pointer failed: {e}"));
                    }
                    wait = (wait * 2).min(Duration::from_secs(30)).max(every);
                }
            }
        }
    });
    // Schedules and jobs run here, in the app's own servers: never on the Hub.
    crate::background::spawn(&st, opts.background_ms, opts.background_concurrency);
    let listener = bind_listener(&opts.host, opts.port).await?;
    let addr = listener.local_addr()?;
    let _ = st.listens.set(addr);
    let st2 = st.clone();
    // Subscribe before spawning: a stop sent right after serve() returns must not be missed.
    let mut stop = st2.stop.subscribe();
    let done = tokio::spawn(async move {
        let graceful = hyper_util::server::graceful::GracefulShutdown::new();
        let builder = hyper_util::server::conn::auto::Builder::new(TokioExecutor::new());
        loop {
            tokio::select! {
                r = listener.accept() => {
                    let Ok((stream, peer)) = r else { continue };
                    let _ = stream.set_nodelay(true);
                    let st3 = st2.clone();
                    let local = stream.local_addr().unwrap_or(addr);
                    if let Some(acc) = &acceptor {
                        // The handshake runs in the connection's own task, so a slow client holds up no one.
                        let (acc, builder, watcher) = (acc.clone(), builder.clone(), graceful.watcher());
                        tokio::spawn(async move {
                            let Ok(Ok(tls)) = tokio::time::timeout(TLS_HANDSHAKE, acc.accept(stream)).await else { return };
                            let svc = hyper::service::service_fn(move |mut req: Request<Incoming>| {
                                host_from_authority(&mut req);
                                req.extensions_mut().insert(Conn { tls: true, local, peer });
                                handle(st3.clone(), req)
                            });
                            let conn = builder.serve_connection_with_upgrades(TokioIo::new(tls), svc).into_owned();
                            let _ = watcher.watch(conn).await;
                        });
                        continue;
                    }
                    let svc = hyper::service::service_fn(move |mut req: Request<Incoming>| {
                        req.extensions_mut().insert(Conn { tls: false, local, peer });
                        handle(st3.clone(), req)
                    });
                    let conn = builder.serve_connection_with_upgrades(TokioIo::new(stream), svc).into_owned();
                    let fut = graceful.watch(conn);
                    tokio::spawn(async move { let _ = fut.await; });
                }
                _ = stopped(&mut stop) => break,
            }
        }
        drop(listener);
        let _ = tokio::time::timeout(Duration::from_secs(10), graceful.shutdown()).await;
        // Drained: close what was kept open (driver code closes its connections, in a coroutine).
        let res = st2.resources.clone();
        let _ = tokio::time::timeout(Duration::from_secs(10), st2.pool.run(move || res.close_all())).await;
    });
    Ok(Server { addr, st, done })
}

/// Bind a listening socket. The default host `::` (every IPv6 and, on most systems, IPv4 address)
/// fails on machines without IPv6 ("Address family not supported by protocol"): there, listen on
/// every IPv4 address (0.0.0.0) instead. Any other host, and any other error, is left as it is.
pub async fn bind_listener(host: &str, port: u16) -> std::io::Result<tokio::net::TcpListener> {
    bind_with_fallback(host, port, |h, p| async move { tokio::net::TcpListener::bind((h.as_str(), p)).await }).await
}

/// `bind_listener` with the binding step passed in, so the fallback can be tested anywhere.
pub async fn bind_with_fallback<L, F, Fut>(host: &str, port: u16, bind: F) -> std::io::Result<L>
where
    F: Fn(String, u16) -> Fut,
    Fut: std::future::Future<Output = std::io::Result<L>>,
{
    let any6 = matches!(host, "::" | "[::]");
    let h = if host == "[::]" { "::".to_string() } else { host.to_string() };
    match bind(h, port).await {
        Err(e) if any6 && no_ipv6(&e) => bind("0.0.0.0".to_string(), port).await,
        r => r,
    }
}

/// The errors a machine without IPv6 gives for binding `::`.
pub fn no_ipv6(e: &std::io::Error) -> bool {
    // EAFNOSUPPORT: 97 on Linux, 47 on macOS and the BSDs, WSAEAFNOSUPPORT 10047 on Windows.
    matches!(e.raw_os_error(), Some(97) | Some(47) | Some(10047))
        || e.kind() == std::io::ErrorKind::AddrNotAvailable
        || e.kind() == std::io::ErrorKind::Unsupported
}

#[cfg(test)]
mod route_tests {
    use super::*;

    fn rec(routes: &[&str]) -> EnvRecord {
        let entries: serde_json::Map<String, serde_json::Value> =
            routes.iter().enumerate().map(|(i, r)| (r.to_string(), serde_json::json!(format!("h{i}")))).collect();
        serde_json::from_value(serde_json::json!({
            "v": 1, "env": "t", "seq": 1, "ns": "n", "entries": entries, "history": [], "evidence": null, "prev": null, "signer": "agent:t",
            "config": { "routes": {}, "grants": [], "policy": { "requireTests": false, "blockHoles": false } }
        }))
        .unwrap()
    }

    #[test]
    fn a_trailing_wildcard_takes_the_rest_of_the_path_and_loses_to_exact_routes() {
        let r = rec(&["GET /p/:org/:project/*rest", "GET /p/:org/:project", "GET /p/acme/web/v1/info", "PUT /p/:org/:project/*rest"]);
        let m = match_route(&r, "GET", "/p/acme/web/v1/o/data%2Fdev%2Fkv%2Fa").unwrap();
        assert_eq!(m.route, "GET /p/:org/:project/*rest");
        assert_eq!(m.params, vec![("org".into(), "acme".into()), ("project".into(), "web".into()), ("rest".into(), "v1/o/data/dev/kv/a".into())]);
        assert_eq!(m.args.len(), 3);
        // It needs at least one segment; exact routes win when both match.
        assert_eq!(match_route(&r, "GET", "/p/acme/web").unwrap().route, "GET /p/:org/:project");
        assert_eq!(match_route(&r, "GET", "/p/acme/web/").unwrap().route, "GET /p/:org/:project");
        assert_eq!(match_route(&r, "GET", "/p/acme/web/v1/info").unwrap().route, "GET /p/acme/web/v1/info");
        assert_eq!(match_route(&r, "PUT", "/p/a/b/c").unwrap().params[2], ("rest".to_string(), "c".to_string()));
        assert!(match_route(&r, "DELETE", "/p/a/b/c").is_none());
        assert!(match_route(&r, "GET", "/p/a/b/%E0%A4%A").is_none(), "a part that does not decode");
        assert!(shadow_runtime::http::route_signature_problem("GET /p/:org/:project/*rest", &["Text".into(), "Text".into(), "Text".into()]).is_none());
        assert!(shadow_runtime::http::route_signature_problem("GET /p/:org/*rest", &["Text".into(), "Int".into()]).is_some(), "the rest is Text");
    }

    #[test]
    fn any_answers_every_method_and_loses_to_the_methods_own_route_and_the_fallback_comes_last() {
        let r = rec(&["ANY /files/*path", "GET /files/*path", "ANY /x", "ROUTER", "FALLBACK"]);
        assert_eq!(match_route(&r, "GET", "/files/a/b").unwrap().route, "GET /files/*path");
        assert_eq!(match_route(&r, "DELETE", "/files/a/b").unwrap().route, "ANY /files/*path");
        assert_eq!(match_route(&r, "PATCH", "/x").unwrap().route, "ANY /x");
        let m = match_route(&r, "POST", "/nowhere").unwrap();
        assert_eq!((m.route.as_str(), m.hash.as_str()), ("FALLBACK", "h4"));
        assert!(match_route(&rec(&["ANY /x", "ROUTER"]), "GET", "/y").is_none(), "no fallback: no match");
        use shadow_runtime::http::route_signature_problem as sig;
        assert!(sig("ANY /x", &["Request".into()]).is_none());
        assert!(sig("ANY /x/:id", &["Text".into()]).unwrap().contains("ANY /x/:id answers any method, so its handler takes one Request"));
        assert!(sig("FALLBACK", &[]).unwrap().contains("takes one Request, or typed parameters such as Path<T>; this one takes nothing"));
        assert!(sig("ROUTER", &[]).is_none());
    }
}

#[cfg(test)]
mod compress_tests {
    #[test]
    fn a_page_is_as_small_in_a_window_that_fits_it() {
        // Text of words that come back now and then, near and far.
        let mut seed = 7u64;
        let mut text = String::new();
        while text.len() < 1 << 20 {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            text.push_str(&format!("<li class=\"row\">{}</li>", (seed >> 33) % 5000));
        }
        // Around the encoder's first block (64 KiB) and the smallest window.
        for n in [1, 1024, 65_535, 65_536, 65_537, (1 << 18) - 16, (1 << 18) - 15, 1 << 20] {
            let body = &text.as_bytes()[..n];
            let ours = super::brotli(body, 5).unwrap();
            let mut back = vec![];
            brotli::BrotliDecompress(&mut &ours[..], &mut back).unwrap();
            assert!(back == body, "{n} bytes come back as they were");
            let mut widest = vec![];
            let params = brotli::enc::BrotliEncoderParams { quality: 5, lgwin: 22, ..Default::default() };
            brotli::BrotliCompress(&mut &body[..], &mut widest, &params).unwrap();
            assert!(ours.len() <= widest.len(), "{n} bytes: {} and {}", ours.len(), widest.len());
        }
    }
}
