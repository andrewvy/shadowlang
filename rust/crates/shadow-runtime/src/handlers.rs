//! Effect handlers the runtime ships with, and definitions loaded from a codebase.

use crate::atomic::Transaction;
use crate::eval::{Defs, EffectHandler, Error, rt_error};
use crate::tables::{MemTables, block_on};
use crate::value::*;
use shadow_codebase::Codebase;
use shadow_core::ast::Def;
use shadow_core::hash::utf16_cmp;
use shadow_core::log::{Level, Line, OWN_FIELDS};
use shadow_store::MemoryStore;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

/// Definitions from a codebase: what is loaded is read under a shared lock, anything
/// else is fetched from the codebase's store.
pub struct CodebaseDefs(pub RwLock<Codebase>);

impl CodebaseDefs {
    pub fn new(cb: Codebase) -> Arc<CodebaseDefs> {
        Arc::new(CodebaseDefs(RwLock::new(cb)))
    }
}

impl Defs for CodebaseDefs {
    fn get(&self, h: &str) -> Result<Arc<Def>, Error> {
        if let Some(d) = self.0.read().unwrap().try_def(h) {
            return Ok(d);
        }
        let mut cb = self.0.write().unwrap();
        block_on(cb.get_def(h))
    }
    fn asset_bytes(&self, sha: &str) -> Result<Option<Vec<u8>>, Error> {
        let store = self.0.read().unwrap().store.clone();
        read_asset(store.as_ref(), sha)
    }
    fn shape_tags(&self, t: &shadow_core::ast::Type) -> Vec<String> {
        if let Some(known) = shadow_codebase::rehash::known_shape_tags(t) {
            return known;
        }
        let store = self.0.read().unwrap().store.clone();
        block_on(shadow_codebase::rehash::shape_tags(store, t))
    }
}

/// A source asset's bytes from a code store, checked against their hash. An error says that they
/// couldn't be read ([`is_unread`]).
pub fn read_asset(store: &dyn shadow_store::ObjectStore, sha: &str) -> Result<Option<Vec<u8>>, Error> {
    let key = shadow_core::asset::asset_key(sha);
    let found = block_on(store.get(&key)).map_err(|e| rt_error(UNREAD, e.to_string()))?;
    found.map(|o| shadow_core::asset::read_asset_body(&key, &o.body).map(|a| a.1).map_err(|e| rt_error(UNREAD, e))).transpose()
}

const UNREAD: &str = "store";

/// Whether code failed because something it needs couldn't be read. That says nothing about the code.
pub fn is_unread(e: &Error) -> bool {
    e.code == UNREAD
}

/// The handler `shadow test` runs tests with: an in-memory Db and tables, a clock
/// stopped at 0, seeded random numbers, and no outside world.
/// Definitions loaded ahead of time. Evaluation never waits on the store: a missing hash is an error.
/// Source assets are still read from the code store they came from.
pub struct FrozenDefs(pub HashMap<String, Arc<Def>>, pub Option<Arc<dyn shadow_store::ObjectStore>>);

impl FrozenDefs {
    pub fn of(cb: &Codebase) -> Arc<FrozenDefs> {
        Arc::new(FrozenDefs(cb.defs_snapshot(), Some(cb.store.clone())))
    }
}

impl Defs for FrozenDefs {
    fn get(&self, h: &str) -> Result<Arc<Def>, Error> {
        self.0.get(h).cloned().ok_or_else(|| crate::eval::rt_error("missing", format!("definition {} is not loaded", shadow_core::short_hash(h))))
    }
    fn asset_bytes(&self, sha: &str) -> Result<Option<Vec<u8>>, Error> {
        self.1.as_deref().map_or(Ok(None), |store| read_asset(store, sha))
    }
    fn shape_tags(&self, t: &shadow_core::ast::Type) -> Vec<String> {
        if let Some(known) = shadow_codebase::rehash::known_shape_tags(t) {
            return known;
        }
        match &self.1 {
            Some(store) => block_on(shadow_codebase::rehash::shape_tags(store.clone(), t)),
            None => vec![],
        }
    }
}

/// For code that can do nothing but compute ([`crate::Runtime::pure`]).
pub struct NoEffects;

impl EffectHandler for NoEffects {
    fn perform(&self, op: &str, _args: &[Value]) -> Result<Value, Error> {
        Err(rt_error("runtime", format!("migrations and rules of a table cannot use effects (called {op})")))
    }
}

/// The handler promote makes static recipes with: outputs it makes are kept in memory (they go
/// into the evidence) and their files under `cache/outputs/<sha>` in the code store; outputs the
/// version served now already made are taken from its evidence.
pub struct StaticHandler {
    store: Arc<dyn shadow_store::ObjectStore>,
    made: Mutex<HashMap<String, Value>>,
    before: HashMap<String, serde_json::Value>,
}

/// Where promote keeps a file a static recipe made: outside history, collectable.
pub fn cache_output_key(sha: &str) -> String {
    format!("cache/outputs/{sha}")
}

impl StaticHandler {
    pub fn new(store: Arc<dyn shadow_store::ObjectStore>, before: HashMap<String, serde_json::Value>) -> StaticHandler {
        StaticHandler { store, made: Mutex::new(HashMap::new()), before }
    }
}

impl EffectHandler for StaticHandler {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let s = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let hex = || s(0).trim_start_matches("sh2_").to_string();
        match op {
            "Derive.lookup" => {
                if let Some(v) = self.made.lock().unwrap().get(&hex()) {
                    return Ok(Value::opt(Some(v.clone())));
                }
                // Reuse an earlier version's output only if its file is still kept.
                let old = self.before.get(&hex()).and_then(|j| from_json(j).ok());
                let kept = match &old {
                    Some(Value::Asset(a)) => block_on(self.store.get(&cache_output_key(&a.meta.sha256))).ok().flatten().is_some(),
                    Some(_) => true,
                    None => false,
                };
                Ok(Value::opt(old.filter(|_| kept)))
            }
            "Derive.keep" => {
                let v = args.get(1).cloned().unwrap_or_default();
                Ok(self.made.lock().unwrap().entry(hex()).or_insert(v).clone())
            }
            "Derive.write" => {
                let Some(Value::Bytes(b)) = args.first() else { return Err(rt_error("runtime", "Derive.write needs bytes")) };
                let key = cache_output_key(&shadow_core::asset::sha256_hex(b));
                // When it was made, so gc spares it until the promote that made it names it.
                let mut body: serde_json::Value = serde_json::from_str(&shadow_core::asset::asset_body(&s(1), b)).unwrap_or_default();
                body["made"] = serde_json::json!(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0));
                let body = body.to_string();
                block_on(self.store.put_if_absent(&key, &body)).map_err(|e| rt_error("store", e.to_string()))?;
                Ok(Value::Unit)
            }
            "Derive.read" => {
                let key = cache_output_key(&s(0));
                let o = block_on(self.store.get(&key)).map_err(|e| rt_error("store", e.to_string()))?;
                Ok(Value::opt(match o {
                    Some(o) => Some(Value::Bytes(Arc::new(shadow_core::asset::read_asset_body(&key, &o.body).map_err(|e| rt_error("store", e))?.1))),
                    None => None,
                }))
            }
            _ => Err(rt_error("runtime", format!("{op} does not run while promote makes static recipes"))),
        }
    }
}

/// Most bytes one `Random.bytes(n)` call gives: plenty for keys, tokens and challenges.
pub const MAX_RANDOM_BYTES: i64 = 65536;

/// What an operation of `Log` says, as a line of a log.
pub fn logged(op: &str, args: &[Value]) -> Option<Line> {
    let how = op.strip_prefix("Log.")?;
    let level = match how.strip_suffix("With").unwrap_or(how) {
        "warn" => Level::Warn,
        "error" => Level::Error,
        _ => Level::Info,
    };
    let line = Line { by_app: true, ..Line::new(level, args.first()?.as_str()?) };
    Some(match args.get(1) {
        Some(Value::Json(fields)) => line.with(OWN_FIELDS, (**fields).clone()),
        _ => line,
    })
}

/// How many bytes `Random.bytes` was asked for, checked the same way by every handler.
pub fn random_bytes_count(args: &[Value]) -> Result<usize, Error> {
    match args.first().and_then(|v| v.as_int()) {
        Some(n) if (0..=MAX_RANDOM_BYTES).contains(&n) => Ok(n as usize),
        Some(n) => Err(rt_error("runtime", format!("Random.bytes takes 0 to {MAX_RANDOM_BYTES} bytes, not {n}"))),
        None => Err(rt_error("runtime", "Random.bytes takes a number of bytes")),
    }
}

/// Operator settings for `Config.get`: fixed for the life of a process, read through the granted
/// `Config` effect so evaluation stays a function of its inputs and its effects.
pub type Config = Arc<std::collections::BTreeMap<String, String>>;

/// Is this a name `Config.get` can be asked for: letters, digits, `_`, `.` and `-`, up to 128.
pub fn config_name_ok(n: &str) -> bool {
    !n.is_empty() && n.len() <= 128 && n.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
}

/// Operator settings from `SHADOW_CONFIG_<name>=value` variables and `name=value` flags, the flags
/// winning. Names keep their case (`SHADOW_CONFIG_publicUrl`).
pub fn config_from(vars: impl IntoIterator<Item = (String, String)>, flags: &[String]) -> Result<Config, String> {
    let mut out = std::collections::BTreeMap::new();
    for (k, v) in vars {
        if let Some(n) = k.strip_prefix("SHADOW_CONFIG_")
            && config_name_ok(n)
        {
            out.insert(n.to_string(), v);
        }
    }
    for f in flags {
        let Some((k, v)) = f.split_once('=') else { return Err(format!("--config takes name=value, not {f}")) };
        if !config_name_ok(k) {
            return Err(format!("config name {k:?}: letters, digits, _ . and - only"));
        }
        out.insert(k.to_string(), v.to_string());
    }
    Ok(Arc::new(out))
}

/// `Config.get(name)` against a set of settings.
pub fn config_get(config: &Config, args: &[Value]) -> Result<Value, Error> {
    let name = args.first().and_then(|v| v.as_str()).unwrap_or_default();
    if !config_name_ok(name) {
        return Err(rt_error("runtime", format!("Config.get: bad name {}: letters, digits, _ . and - only, up to 128", quote(name))));
    }
    Ok(Value::opt(config.get(name).map(Value::text)))
}

/// Token buckets for `RateLimit.take(key, perMinute, burst)`. The server keeps them, not the
/// program, so evaluation stays pure: a bucket holds `burst` tokens and refills at `perMinute`;
/// a take uses one and answers 0, or answers the whole seconds until one is there (and uses none).
/// Buckets live in memory, per server and environment; a restart forgets them.
#[derive(Default)]
pub struct RateLimits {
    buckets: Mutex<HashMap<String, (f64, i64)>>,
}

/// Longest key, in bytes, and most of perMinute or burst.
pub const MAX_RATE_KEY: usize = 512;
pub const MAX_RATE: i64 = 1_000_000;

impl RateLimits {
    pub fn take(&self, args: &[Value], now_ms: i64) -> Result<Value, Error> {
        let key = args.first().and_then(|v| v.as_str()).unwrap_or_default();
        let int = |i: usize| args.get(i).and_then(|v| v.as_int()).unwrap_or(0);
        let (per_minute, burst) = (int(1), int(2));
        if key.len() > MAX_RATE_KEY {
            return Err(rt_error("runtime", format!("RateLimit.take: the key is {} bytes, more than {MAX_RATE_KEY}", key.len())));
        }
        if !(1..=MAX_RATE).contains(&per_minute) || !(1..=MAX_RATE).contains(&burst) {
            return Err(rt_error("runtime", format!("RateLimit.take: perMinute and burst are 1 to {MAX_RATE}, not {per_minute} and {burst}")));
        }
        let per_ms = per_minute as f64 / 60_000.0;
        let mut m = self.buckets.lock().unwrap();
        let (tokens, at) = m.remove(key).unwrap_or((burst as f64, now_ms));
        let mut tokens = (burst as f64).min(tokens + (now_ms - at).max(0) as f64 * per_ms);
        if m.len() >= 100_000 {
            m.clear(); // a flood of new keys can't grow this without end
        }
        let wait = if tokens >= 1.0 {
            tokens -= 1.0;
            0
        } else {
            ((1.0 - tokens) / per_ms / 1000.0).ceil().max(1.0) as i64
        };
        m.insert(key.to_string(), (tokens, now_ms));
        Ok(Value::Int(wait))
    }
}

pub struct TestHandler {
    config: Config,
    limits: RateLimits,
    db: Mutex<HashMap<String, String>>,
    seed: Mutex<f64>,
    bytes: Mutex<u64>,
    tables: Option<Arc<MemTables>>,
    once: Mutex<std::collections::HashSet<String>>,
    /// `Objects`: an empty store in memory for each run.
    objects: Arc<MemoryStore>,
    /// `Seal`: a fixed test key.
    seal: crate::seal::MasterKey,
    /// `Derive`: outputs made in this run, by key, and the bytes of the assets they made.
    derived: Mutex<HashMap<String, Value>>,
    outputs: Mutex<HashMap<String, Arc<Vec<u8>>>>,
    /// Streamed answers open now (`Http.open`), by id: what is left of each body.
    streams: Mutex<HashMap<i64, Vec<u8>>>,
}

/// What tests have for the value of an environment's secret, so that they can check the right key
/// goes to the right place.
fn placeholder(name: &str) -> Result<Vec<u8>, Error> {
    Ok(format!("<secret {name}>").into_bytes())
}

/// The master key tests seal with (never a real one).
pub const TEST_MASTER_KEY: [u8; 32] = [0x5e; 32];

impl TestHandler {
    pub fn new(defs: Option<Arc<dyn Defs>>) -> TestHandler {
        TestHandler {
            config: Config::default(),
            limits: RateLimits::default(),
            db: Mutex::new(HashMap::new()),
            seed: Mutex::new(1.0),
            bytes: Mutex::new(1),
            once: Mutex::new(Default::default()),
            objects: Arc::new(MemoryStore::new()),
            seal: crate::seal::MasterKey::fixed(TEST_MASTER_KEY),
            derived: Mutex::new(HashMap::new()),
            outputs: Mutex::new(HashMap::new()),
            streams: Mutex::new(HashMap::new()),
            tables: defs.map(|d| Arc::new(MemTables::new(d))),
        }
    }
}

impl TestHandler {
    /// `n` seeded bytes, drawn as `Random.bytes` draws them.
    fn seeded(&self, n: usize) -> Vec<u8> {
        let mut state = self.bytes.lock().unwrap();
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            // SplitMix64. The sequence of Random.int repeats after a few thousand numbers, so ids
            // made from it would too.
            *state = state.wrapping_add(0x9e37_79b9_7f4a_7c15);
            let mut z = *state;
            z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
            out.push((z ^ (z >> 31)) as u8);
        }
        out
    }

    /// The same, with operator settings for `Config.get` (none by default).
    pub fn with_config(mut self, config: Config) -> TestHandler {
        self.config = config;
        self
    }
}

impl EffectHandler for TestHandler {
    fn begin(self: Arc<Self>, _tries: u32, _row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        match &self.tables {
            Some(t) => Ok(t.clone().begin()),
            None => Err(rt_error("runtime", "no table store for Table.atomic")),
        }
    }

    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op.starts_with("Table.") {
            let Some(t) = &self.tables else { return Err(rt_error("runtime", format!("no table store for {op}"))) };
            return t.perform(op, args);
        }
        if crate::objects::is_op(op) {
            return block_on(crate::objects::perform(self.objects.as_ref(), op, args));
        }
        if op.starts_with("Seal.") {
            return crate::seal::perform(&self.seal, op, args, || Ok(self.seeded(12).try_into().expect("12 bytes")));
        }
        if op == "Signing.newKey" {
            return crate::platform::new_key(self.seeded(32).try_into().expect("32 bytes"));
        }
        let s = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        Ok(match op {
            // Tests and `shadow run` make each recipe in process and keep it for the run.
            "Derive.lookup" => Value::opt(self.derived.lock().unwrap().get(&s(0)).cloned()),
            "Derive.write" => {
                if let Some(Value::Bytes(b)) = args.first() {
                    self.outputs.lock().unwrap().insert(shadow_core::asset::sha256_hex(b), b.clone());
                }
                Value::Unit
            }
            "Derive.read" => Value::opt(self.outputs.lock().unwrap().get(&s(0)).map(|b| Value::Bytes(b.clone()))),
            "Derive.keep" => self.derived.lock().unwrap().entry(s(0)).or_insert_with(|| args.get(1).cloned().unwrap_or_default()).clone(),
            "Db.get" => Value::opt(self.db.lock().unwrap().get(&s(0)).map(Value::text)),
            "Db.put" => {
                self.db.lock().unwrap().insert(s(0), s(1));
                Value::Unit
            }
            "Db.delete" => {
                self.db.lock().unwrap().remove(&s(0));
                Value::Unit
            }
            "Db.keys" => {
                let prefix = s(0);
                let mut keys: Vec<String> = self.db.lock().unwrap().keys().filter(|k| k.starts_with(&prefix)).cloned().collect();
                keys.sort_by(|a, b| utf16_cmp(a, b));
                Value::list(keys.into_iter().map(Value::text).collect())
            }
            // Tests hold no real secret ([placeholder]).
            "Secrets.get" => Value::env_secret(&s(0)),
            "Secrets.hmac" => {
                let key = crate::crypto::secret_bytes(args.get(1).unwrap_or(&Value::Unit), &placeholder)?;
                let data = match args.get(2) {
                    Some(Value::Bytes(b)) => b.to_vec(),
                    _ => vec![],
                };
                let alg = s(0);
                let mac = crate::crypto::secrets_hmac(&alg, &key, &data)
                    .ok_or_else(|| rt_error("runtime", format!("Secrets.hmac: {alg:?} is not an HMAC algorithm (sha1, sha256, sha384, sha512)")))?;
                Value::Bytes(Arc::new(mac))
            }
            "Secrets.hmacSha256" | "Secrets.matches" | "Secrets.reveal" => {
                let secret = args.first().unwrap_or(&Value::Unit);
                let key = crate::crypto::secret_bytes(secret, &placeholder)?;
                match op {
                    "Secrets.hmacSha256" => Value::text(hmac_sha256_hex(&key, s(1).as_bytes())),
                    "Secrets.matches" => Value::Bool(crate::platform::same_bytes(&key, s(1).as_bytes())),
                    _ if secret.env_secret_name().is_some() => Value::text(String::from_utf8_lossy(&key)),
                    // A key derived from one is bytes.
                    _ => Value::Bytes(Arc::new(key)),
                }
            }
            // Tests reach no other server: forward answers what it would have sent, as JSON, so
            // a test can check the headers a program passes on (and those it keeps back).
            "Http.forward" => {
                let req = args.get(1).cloned().unwrap_or_default();
                let field = |k: &str| req.field(k).map(to_wire_value).unwrap_or(serde_json::Value::Null);
                let body = serde_json::json!({
                    "forward": {
                        "origin": s(0),
                        "method": field("method"),
                        "path": field("path"),
                        "query": crate::http::query_json(&req),
                        "headers": field("headers"),
                        "body": text_body(&req),
                    }
                });
                crate::http::resp(200, vec![("content-type", "application/json".to_string())], &body.to_string(), vec![])
            }
            // Likewise read and send: they answer what they would have sent, with a secret as a
            // placeholder named for it, so a test can check what an API client sends without a server.
            "Http.read" | "Http.send" => {
                let word = if op == "Http.read" { "read" } else { "send" };
                Value::ctor(
                    "Ok",
                    vec![crate::http::resp(200, vec![("content-type", "application/json".to_string())], &sent_json(word, args).to_string(), vec![])],
                )
            }
            // A streamed answer: the same, as one part.
            "Http.open" => {
                let word = if s(3) == "read" { "read" } else { "send" };
                let mut open = self.streams.lock().unwrap();
                let id = open.keys().max().copied().unwrap_or(0) + 1;
                open.insert(id, sent_json(word, args).to_string().into_bytes());
                let mut f = Fields::new();
                f.insert("response".into(), crate::http::resp(200, vec![("content-type", "application/json".to_string())], "", vec![]));
                f.insert("stream".into(), Value::Int(id));
                Value::ctor("Ok", vec![Value::obj(f)])
            }
            "Http.next" => {
                let id = args.first().and_then(|v| v.as_int()).unwrap_or(0);
                match self.streams.lock().unwrap().get_mut(&id) {
                    Some(rest) if !rest.is_empty() => Value::Bytes(Arc::new(std::mem::take(rest))),
                    _ => Value::Unit,
                }
            }
            "Http.close" => {
                let id = args.first().and_then(|v| v.as_int()).unwrap_or(0);
                self.streams.lock().unwrap().remove(&id);
                Value::Unit
            }
            "Config.get" => config_get(&self.config, args)?,
            "Clock.now" => Value::Int(0),
            // Tests see a clock that stands still, so buckets never refill.
            "RateLimit.take" => self.limits.take(args, 0)?,
            "Random.int" => {
                // The arithmetic is in doubles (the product passes 2^53, so it rounds
                // as IEEE 754 does), which keeps seeded sequences stable.
                let mut seed = self.seed.lock().unwrap();
                *seed = (*seed * 1103515245.0 + 12345.0) % 2147483648.0;
                let n = args.first().and_then(|v| v.as_int()).unwrap_or(0).max(1) as f64;
                Value::Int((*seed % n) as i64)
            }
            "Random.bytes" => {
                // Seeded, so tests see the same bytes every run.
                Value::Bytes(Arc::new(self.seeded(random_bytes_count(args)?)))
            }
            // Tests queue jobs but never run them: a test checks what the request did.
            "Events.publish" | "Jobs.enqueue" | "Jobs.enqueueAt" => Value::Unit,
            // `shadow run` shows them once the function has ended.
            _ if op.starts_with("Log.") => Value::Unit,
            "Jobs.enqueueOnce" => Value::Bool(self.once.lock().unwrap().insert(s(0))),
            // Likewise workflows: started and signalled, never run. Called directly in a test, a
            // workflow's sleeps end at once and its waits time out.
            "Workflows.start" => Value::text("wf_test"),
            "Workflows.signal" => Value::Bool(true),
            "Durable.sleep" => Value::Unit,
            "Durable.wait" => Value::none(),
            // Tests have no code stores: serve answers what it was asked, as JSON, so a test can
            // check what the program passed; create makes nothing, drop deletes nothing.
            "CodeStore.serve" => {
                let req = args.first().cloned().unwrap_or_default();
                let store = args.get(1).cloned().unwrap_or_default();
                let caller = match args.get(3) {
                    Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().map(to_wire_value).unwrap_or(serde_json::Value::Null),
                    _ => serde_json::Value::Null,
                };
                let body = serde_json::json!({
                    "codeStore": {
                        "method": req.field("method").and_then(|v| v.as_str()).unwrap_or_default(),
                        "store": to_wire_value(&store),
                        "path": s(2),
                        "caller": caller,
                    }
                });
                crate::http::resp(200, vec![("content-type", "application/json".to_string())], &body.to_string(), vec![])
            }
            "CodeStore.create" => {
                let at = args.first().and_then(|r| r.field("location")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                Value::ctor("Ok", vec![Value::text(format!("setup-{at}"))])
            }
            // Any bucket will do, and its key is "sealed" in plain sight.
            "CodeStore.bucket" => {
                let key = s(2);
                let hint: String = key.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
                let mut f = crate::value::Fields::new();
                f.insert("address".into(), Value::text(s(1)));
                f.insert("keyHint".into(), Value::text(hint));
                f.insert("sealed".into(), Value::text(format!("sealed-test:{key}")));
                Value::ctor("Ok", vec![Value::rec(f)])
            }
            // Nothing stored, in the server's bucket.
            "CodeStore.usage" => {
                let mut f = crate::value::Fields::new();
                f.insert("ownBucket".into(), Value::Bool(false));
                f.insert("storedBytes".into(), Value::Int(0));
                Value::rec(f)
            }
            "CodeStore.drop" => Value::ctor("Ok", vec![Value::Int(0)]),
            "Files.save" => args.first().and_then(|r| r.field("sha256")).cloned().unwrap_or_default(),
            // The parts of a file that Files.receive saves: a test keeps none of them.
            "Files.begin" | "Files.part" | "Files.keep" | "Files.drop" => Value::Unit,
            _ => return Err(rt_error("runtime", format!("no test handler for {op}"))),
        })
    }
}

/// A request's body as a test sees it: none if it is bytes.
fn text_body(req: &Value) -> &str {
    req.field("body").and_then(|b| b.as_str()).unwrap_or_default()
}

fn to_wire_value(v: &Value) -> serde_json::Value {
    match v {
        // A request's maps (query, headers): an object of texts.
        Value::Obj(f) if !f.contains_key("$") => {
            serde_json::Value::Object(f.iter().map(|(k, x)| (k.to_string(), serde_json::Value::String(x.as_str().unwrap_or_default().to_string()))).collect())
        }
        _ => crate::http::to_wire_json(v, 0).unwrap_or(serde_json::Value::Null),
    }
}

/// HMAC-SHA256 of `msg` under `key`, as lowercase hex.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    let mut m = <Hmac<sha2::Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(msg);
    hex::encode(m.finalize().into_bytes())
}

/// What a test's read or send would have sent, as `{"read": ..}` or `{"send": ..}`, with a
/// secret as a placeholder named for it, so a test can check what an API client sends without a server.
fn sent_json(word: &str, args: &[Value]) -> serde_json::Value {
    let req = args.get(1).cloned().unwrap_or_default();
    let field = |k: &str| req.field(k).map(to_wire_value).unwrap_or(serde_json::Value::Null);
    let mut sent = serde_json::json!({
        "origin": args.first().and_then(|v| v.as_str()).unwrap_or_default(),
        "method": field("method"),
        "path": field("path"),
        "query": crate::http::query_json(&req),
        "headers": field("headers"),
        "body": text_body(&req),
    });
    if let Some(Value::Bytes(b)) = req.field(crate::http::BODY_BYTES) {
        sent["bytes"] = serde_json::Value::from(b.len());
    }
    if let Some(a) = req.field("auth").filter(|a| !matches!(a, Value::Unit)) {
        sent["auth"] = serde_json::Value::String(crate::http::auth_shown(a));
    }
    if let Some(Value::Int(ms)) = req.field("timeout") {
        sent["timeout"] = serde_json::Value::from(*ms);
    }
    serde_json::json!({ word: sent })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_random_bytes_are_seeded_and_checked() {
        let draw = |n: i64| TestHandler::new(None).perform("Random.bytes", &[Value::Int(n)]);
        let a = draw(16).unwrap();
        assert!(matches!(&a, Value::Bytes(b) if b.len() == 16));
        assert_eq!(to_json(&a), to_json(&draw(16).unwrap()), "the same bytes on every run");
        // Ids made of a few bytes don't repeat, as they wouldn't outside a test.
        let h = TestHandler::new(None);
        let ids: std::collections::HashSet<String> = (0..1000).map(|_| to_json(&h.perform("Random.bytes", &[Value::Int(4)]).unwrap()).to_string()).collect();
        assert_eq!(ids.len(), 1000);
        assert!(draw(0).is_ok());
        assert!(draw(MAX_RANDOM_BYTES + 1).is_err());
        assert!(draw(-1).is_err());
    }

    #[test]
    fn a_test_sees_the_whole_query_that_would_be_sent() {
        let asked = crate::http::make_request("GET", "/items?id=1&id=2&q=a%20b", "", vec![], vec![]);
        let query = serde_json::json!({ "id": ["1", "2"], "q": "a b" });
        assert_eq!(sent_json("read", &[Value::text("https://api.example"), asked.clone()])["read"]["query"], query);
        let answer = TestHandler::new(None).perform("Http.forward", &[Value::text("https://api.example"), asked]).unwrap();
        let answer: serde_json::Value = serde_json::from_str(answer.field("body").unwrap().as_str().unwrap()).unwrap();
        assert_eq!(answer["forward"]["query"], query);
    }

    #[test]
    fn test_rate_limits_are_token_buckets() {
        let l = RateLimits::default();
        let take = |k: &str, per: i64, burst: i64, now: i64| l.take(&[Value::text(k), Value::Int(per), Value::Int(burst)], now).map(|v| v.as_int().unwrap());
        // A burst of 3, then a wait; 60 a minute is one a second.
        assert_eq!((take("ip:a", 60, 3, 0), take("ip:a", 60, 3, 0), take("ip:a", 60, 3, 0)), (Ok(0), Ok(0), Ok(0)));
        assert_eq!(take("ip:a", 60, 3, 0), Ok(1));
        assert_eq!(take("ip:b", 60, 3, 0), Ok(0), "each key has its own bucket");
        assert_eq!(take("ip:a", 60, 3, 999), Ok(1), "a refused take uses nothing");
        assert_eq!(take("ip:a", 60, 3, 1000), Ok(0));
        // 6 a minute: ten seconds a token.
        for _ in 0..2 {
            assert_eq!(take("slow", 6, 2, 0), Ok(0));
        }
        assert_eq!(take("slow", 6, 2, 0), Ok(10));
        assert_eq!(take("slow", 6, 2, 4000), Ok(6));
        // Refills stop at the burst.
        assert_eq!((0..4).map(|_| take("full", 60, 2, 1_000_000).unwrap()).collect::<Vec<_>>(), vec![0, 0, 1, 1]);
        assert!(take("x", 0, 1, 0).is_err());
        assert!(take("x", 1, MAX_RATE + 1, 0).is_err());
        assert!(take(&"k".repeat(MAX_RATE_KEY + 1), 1, 1, 0).is_err());
        // In tests the clock stands still.
        let h = TestHandler::new(None);
        let t = || h.perform("RateLimit.take", &[Value::text("k"), Value::Int(60), Value::Int(1)]).unwrap().as_int().unwrap();
        assert_eq!((t(), t()), (0, 1));
    }
}
