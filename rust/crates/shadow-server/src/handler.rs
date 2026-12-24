//! The effect handler of a served environment: the one place every granted effect call of a request goes
//! through. It is synchronous, like the evaluator; waiting on the store or the
//! network suspends only the request's coroutine (shadow_runtime::co).

use crate::events::EventHub;
use crate::files;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use rand::Rng;
use shadow_core::nested;
use shadow_db::SqlTables;
use shadow_runtime::atomic::Transaction;
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{Defs, EffectHandler, Error, rt_error};
use shadow_runtime::value::{AssetVal, DerivedVal, Value, from_json, text_cmp, to_json};
use shadow_store::ObjectStore;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};

pub use shadow_core::log::Log;
use shadow_core::log::{Level, Line};

/// What encodeURIComponent leaves alone, less `*` (Windows file names cannot hold it).
const COMPONENT: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'_').remove(b'.').remove(b'!').remove(b'~').remove(b'\'').remove(b'(').remove(b')');

/// What stands for a key of `Db` that is empty.
const NO_NAME: &str = "%";

pub fn encode_component(s: &str) -> String {
    utf8_percent_encode(s, COMPONENT).to_string()
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// Six base-36 characters, as `Math.random().toString(36).slice(2, 8)`.
pub fn rand36() -> String {
    const D: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut r = rand::thread_rng();
    (0..6).map(|_| D[r.gen_range(0..36)] as char).collect()
}

pub fn blob_key(env: &str, sha: &str) -> String {
    format!("data/{env}/blobs/{sha}")
}
/// Where the bytes a recipe made are kept (an asset body, by the bytes' sha-256).
pub fn output_key(env: &str, sha: &str) -> String {
    format!("data/{env}/outputs/{sha}")
}

/// Where a recipe linked in a page is noted, so its URL can be made on first ask.
pub fn recipe_key(env: &str, hex: &str) -> String {
    format!("data/{env}/recipes/{hex}")
}

/// Where a recipe's output is kept: by its key, so it is made once for the environment.
pub fn derived_key(env: &str, key: &str) -> String {
    format!("data/{env}/derived/{}", key.trim_start_matches("sh2_"))
}
pub fn file_meta_key(env: &str, sha: &str) -> String {
    format!("data/{env}/filemeta/{sha}")
}

/// Record that `sha` was saved now. Always moves the record, so a collector that read the old one notices.
pub async fn touch_file(store: &dyn ObjectStore, env: &str, sha: &str, now: i64) -> Result<(), String> {
    let key = file_meta_key(env, sha);
    for _ in 0..50 {
        let cur = store.get(&key).await.map_err(|e| e.to_string())?;
        let prev = cur
            .as_ref()
            .and_then(|c| serde_json::from_str::<serde_json::Value>(&c.body).ok())
            .and_then(|v| v.get("saved").and_then(|s| s.as_f64()))
            .map(|f| f as i64)
            .unwrap_or(0);
        // A strictly later time, so the body (and its tag) always changes.
        let body = serde_json::json!({ "saved": now.max(prev + 1) }).to_string();
        if store.put_if_match(&key, &body, cur.as_ref().map(|c| c.etag.as_str())).await.map_err(|e| e.to_string())?.is_some() {
            return Ok(());
        }
    }
    Ok(())
}

/// Bytes of files uploaded with requests in flight, by sha256, until Files.save keeps them.
#[derive(Default)]
pub struct Uploads(Mutex<HashMap<String, Held>>);

/// An upload's bytes and how many requests in flight hold it.
type Held = (Arc<Vec<u8>>, usize);

impl Uploads {
    pub fn hold(&self, sha: &str, bytes: Arc<Vec<u8>>) {
        let mut m = self.0.lock().unwrap();
        m.entry(sha.to_string()).or_insert_with(|| (bytes, 0)).1 += 1;
    }
    pub fn release(&self, sha: &str) {
        let mut m = self.0.lock().unwrap();
        if let Some(e) = m.get_mut(sha) {
            e.1 -= 1;
            if e.1 == 0 {
                m.remove(sha);
            }
        }
    }
    pub fn get(&self, sha: &str) -> Option<Arc<Vec<u8>>> {
        self.0.lock().unwrap().get(sha).map(|e| e.0.clone())
    }
}

/// The largest saved file a recipe reads (`Asset.fromFile`): it holds all of it.
const MAX_ASSET_FILE: i64 = 64 * 1024 * 1024;

/// The recipes that the pages of the versions served always link, by key.
#[derive(Default)]
pub struct Made {
    /// What promote made of them, and the scripts that this server made.
    pub outputs: HashMap<String, serde_json::Value>,
    /// What kind of file each is that promote made for one of them, by the hash of its bytes.
    pub files: HashMap<String, String>,
    /// Those that this server makes itself.
    pub recipes: HashMap<String, Arc<DerivedVal>>,
}

impl Made {
    /// Take in what the evidence of a promote has. Gives its files.
    pub fn add(&mut self, outputs: &[serde_json::Value]) -> Vec<String> {
        let mut files = vec![];
        for x in outputs {
            let (Some(key), Some(value)) = (x["key"].as_str(), x.get("value")) else { continue };
            for a in from_json(value).iter().flat_map(files_in) {
                files.push(a.meta.sha256.clone());
                self.files.insert(a.meta.sha256.clone(), a.meta.media.clone());
            }
            self.outputs.insert(key.to_string(), value.clone());
        }
        files
    }
}

/// The files in a value, in order: those in the inputs of its recipes too.
pub fn files_in(v: &Value) -> Vec<Arc<AssetVal>> {
    // Depth first, from a list: a value built by recursion nests deeply.
    let (mut next, mut out) = (vec![v], vec![]);
    while let Some(v) = next.pop() {
        match v {
            Value::Asset(a) => out.push(a.clone()),
            Value::Derived(d) => next.push(&d.input),
            Value::List(xs) => next.extend(xs.iter().rev()),
            Value::Ctor(c) => next.extend(c.a.iter().rev()),
            Value::Rec(r) => next.extend(r.values().collect::<Vec<_>>().into_iter().rev()),
            _ => {}
        }
    }
    out
}

pub struct LiveHandler {
    pub store: Arc<dyn ObjectStore>,
    pub env: String,
    defs: Arc<dyn Defs>,
    /// The signals that each workflow started here can wait for, by its hash.
    signals: Mutex<HashMap<String, BTreeSet<String>>>,
    /// Where typed tables live: a SQL database (shadow-db).
    pub sql: Option<Arc<SqlTables>>,
    pub events: Arc<EventHub>,
    pub uploads: Arc<Uploads>,
    pub log: Log,
    /// Operator settings for `Config.get`, fixed when the server starts.
    pub config: shadow_runtime::handlers::Config,
    /// `RateLimit.take`'s buckets, for this server's environment.
    limits: shadow_runtime::handlers::RateLimits,
    /// What serves `CodeStore` (`shadow serve --code-store`), and the streams it handed out.
    pub code_store: Option<Arc<dyn crate::codestore::CodeStoreHost>>,
    pub streams: Arc<crate::codestore::Streams>,
    /// What `Objects` reads and writes (`shadow serve --objects`), and `Seal`'s master key.
    pub objects: Option<Arc<dyn ObjectStore>>,
    pub master_key: Option<shadow_runtime::seal::MasterKey>,
    pub made: std::sync::RwLock<Made>,
    /// The environment's opened secrets, swapped in when its record names new ones.
    pub secrets: std::sync::RwLock<Arc<shadow_deploy::secrets::SecretSet>>,
    /// For `Http.read` and `Http.send` to an origin the environment names: never follows a
    /// redirect, so a key can't be carried to another origin by one.
    http_auth: reqwest::Client,
    /// The same with no limit on the whole exchange, for answers read as they stream.
    http_stream: reqwest::Client,
    /// Answers read as they stream (`Http.readStream`, `Http.sendStream`), by id, with how long
    /// each wait for a part may take.
    open: Mutex<HashMap<i64, OpenAnswer>>,
    next_open: std::sync::atomic::AtomicI64,
    /// Tells the background runner that this server queued a job or started a workflow.
    pub(crate) queued: Arc<tokio::sync::Notify>,
}

type OpenAnswer = Arc<tokio::sync::Mutex<(reqwest::Response, std::time::Duration)>>;

/// Streamed answers the server holds open at once, across requests.
pub const MAX_OPEN_ANSWERS: usize = 256;

fn store_err(e: impl std::fmt::Display) -> Error {
    rt_error("store", e.to_string())
}

impl LiveHandler {
    pub fn new(store: Arc<dyn ObjectStore>, env: &str, defs: Arc<dyn Defs>, events: Arc<EventHub>, uploads: Arc<Uploads>, log: Log) -> LiveHandler {
        LiveHandler {
            sql: None,
            store,
            env: env.to_string(),
            defs,
            signals: Default::default(),
            events,
            uploads,
            log: log.about("env", env),
            config: Default::default(),
            limits: Default::default(),
            code_store: None,
            streams: Default::default(),
            objects: None,
            master_key: None,
            made: Default::default(),
            secrets: Default::default(),
            http_auth: reqwest::Client::builder()
                .user_agent("shadowlang")
                .redirect(reqwest::redirect::Policy::none())
                .timeout(HTTP_TIMEOUT)
                .build()
                .expect("an HTTP client"),
            http_stream: reqwest::Client::builder()
                .user_agent("shadowlang")
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(std::time::Duration::from_secs(10))
                .build()
                .expect("an HTTP client"),
            open: Default::default(),
            next_open: std::sync::atomic::AtomicI64::new(1),
            queued: Default::default(),
        }
    }

    /// The `Secrets` operations (a request's credentials are in [LiveHandler::send]). An environment secret's value
    /// is used here and only for what it allows; a `Secret` the program holds itself (one it
    /// wrapped or opened with `Seal`) goes wherever the program sends it.
    fn secret_op(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        use shadow_deploy::secrets::{SIGNING, hmac_sha256_hex};
        let set = self.secrets.read().unwrap().clone();
        let text = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        // The bytes of a key, for this purpose (an origin, or signing).
        let key_for = |v: Option<&Value>, purpose: &str| -> Result<Vec<u8>, Error> {
            match v {
                Some(s) if s.env_secret_name().is_some() => {
                    set.use_for(s.env_secret_name().unwrap_or_default(), purpose).map(<[u8]>::to_vec).map_err(|r| rt_error("denied", r.to_string()))
                }
                Some(Value::Secret(x)) => Ok(x.as_str().unwrap_or_default().as_bytes().to_vec()),
                _ => Err(rt_error("runtime", format!("{op} takes a Secret<Text>"))),
            }
        };
        match op {
            "Secrets.get" => {
                let name = text(0);
                shadow_deploy::secrets::check_name(&name).map_err(|e| rt_error("runtime", e.text.clone()))?;
                if !set.names().contains(&name) {
                    return Err(rt_error(
                        "runtime",
                        format!("secret {name} is not set in {} (shadow secret set {} {name} --for <origin>)", self.env, self.env),
                    ));
                }
                Ok(Value::env_secret(&name))
            }
            "Secrets.hmac" => {
                let key = shadow_runtime::crypto::secret_bytes(args.get(1).unwrap_or(&Value::Unit), &|n| {
                    set.use_for(n, SIGNING).map(<[u8]>::to_vec).map_err(|r| rt_error("denied", r.to_string()))
                })?;
                let data = match args.get(2) {
                    Some(Value::Bytes(b)) => b.to_vec(),
                    _ => vec![],
                };
                let alg = text(0);
                shadow_runtime::crypto::secrets_hmac(&alg, &key, &data)
                    .map(|m| Value::Bytes(Arc::new(m)))
                    .ok_or_else(|| rt_error("runtime", format!("Secrets.hmac: {alg:?} is not an HMAC algorithm (sha1, sha256, sha384, sha512)")))
            }
            "Secrets.hmacSha256" => Ok(Value::text(hmac_sha256_hex(&key_for(args.first(), SIGNING)?, text(1).as_bytes()))),
            "Secrets.matches" => {
                let k = key_for(args.first(), SIGNING)?;
                Ok(Value::Bool(shadow_runtime::platform::same_bytes(&k, text(1).as_bytes())))
            }
            "Secrets.reveal" => {
                // declassify, which the environment granted on purpose (Declassify is irreversible).
                let value = |name: &str| match set.value(name) {
                    Some((v, _)) => Ok(v.to_vec()),
                    None => Err(rt_error("runtime", format!("secret {name} is not set in {}", self.env))),
                };
                let sealed = args.first().unwrap_or(&Value::Unit);
                match sealed.env_secret_name() {
                    Some(name) => Ok(Value::text(String::from_utf8_lossy(&value(name)?))),
                    None => Ok(Value::Bytes(Arc::new(shadow_runtime::crypto::secret_bytes(sealed, &value)?))),
                }
            }
            _ => Err(rt_error("runtime", format!("no secret operation {op}"))),
        }
    }

    /// Answer `Config.get` from these settings.
    pub fn with_config(mut self, config: shadow_runtime::handlers::Config) -> LiveHandler {
        self.config = config;
        self
    }

    /// Serve `CodeStore` with this.
    pub fn with_code_store(mut self, host: Option<Arc<dyn crate::codestore::CodeStoreHost>>) -> LiveHandler {
        self.code_store = host;
        self
    }

    /// Serve `Objects` from this store, and `Seal` with this master key.
    pub fn with_objects(mut self, objects: Option<Arc<dyn ObjectStore>>, master_key: Option<shadow_runtime::seal::MasterKey>) -> LiveHandler {
        self.objects = objects;
        self.master_key = master_key;
        self
    }

    fn code_store(&self) -> Result<Arc<dyn crate::codestore::CodeStoreHost>, Error> {
        self.code_store.clone().ok_or_else(|| rt_error("runtime", "CodeStore is not served here: start the server with shadow serve --code-store <dir>"))
    }

    /// Keep typed tables in this SQL database instead of the store.
    pub fn with_sql(mut self, sql: Option<Arc<SqlTables>>) -> LiveHandler {
        self.sql = sql;
        self
    }

    /// Where the store has what is under a key of `Db`. As a file, `.` and `..` would be folders
    /// and nothing at all no file, so those three have names that no other key becomes.
    fn key(&self, k: &str) -> String {
        let name = match k {
            "" => NO_NAME.into(),
            "." | ".." => k.replace('.', "%2E"),
            k => encode_component(k).replace('*', "%2A"),
        };
        format!("data/{}/kv/{name}", self.env)
    }

    fn put(&self, key: String, body: String) -> Result<(), Error> {
        let store = self.store.clone();
        co_await(async move {
            loop {
                let cur = store.get(&key).await?;
                if store.put_if_match(&key, &body, cur.as_ref().map(|c| c.etag.as_str())).await?.is_some() {
                    return Ok(());
                }
            }
        })
        .map_err(|e: shadow_store::StoreError| store_err(e))
    }
}

/// How long an `Http.read` or `Http.send` waits for the whole answer before it fails with
/// `TimedOut` (another wait: `Request.withTimeout`).
pub const HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
impl LiveHandler {
    /// Keep a file that a promote made with the app's data: the code store only has it while a version names it.
    fn keep_file(&self, a: &AssetVal) -> Result<(), Error> {
        let (own, made) = (output_key(&self.env, &a.meta.sha256), shadow_runtime::handlers::cache_output_key(&a.meta.sha256));
        let (store, media) = (self.store.clone(), a.meta.media.clone());
        let kept = async move {
            if store.get(&own).await.map_err(|e| e.to_string())?.is_none()
                && let Some(o) = store.get(&made).await.map_err(|e| e.to_string())?
            {
                let (_, bytes) = shadow_core::asset::read_asset_body(&made, &o.body)?;
                store.put_if_absent(&own, &shadow_core::asset::asset_body(&media, &bytes)).await.map_err(|e| e.to_string())?;
            }
            Ok(())
        };
        co_await(kept).map_err(|e: String| store_err(e))
    }

    /// `Http.read` and `Http.send`: [origin, request, public only]. The request's credentials
    /// (`Request.withAuth`) go onto the wire only if the secret is for this origin. A workflow's
    /// call carries its key as `Idempotency-Key` (unless the program set one), the same when it
    /// runs again after a crash.
    fn send(&self, op: &str, args: &[Value], key: Option<&str>) -> Result<Value, Error> {
        let (f, auth, shown) = self.outgoing(args, key)?;
        let client = if f.public_only { crate::forward::public_client().clone() } else { self.http_auth.clone() };
        co_await(async move { crate::forward::send(&client, f, auth).await })
            // The error never carries the request's headers or body.
            .map_err(|e| rt_error("runtime", format!("{op}{shown}: {e}")))
    }

    /// `Http.open`: send the request of a `Http.readStream` or `Http.sendStream` and hold its
    /// answer open; `Http.next` reads the next part, `Http.close` lets it go.
    fn open_answer(&self, args: &[Value]) -> Result<Value, Error> {
        let op = if args.get(3).and_then(|v| v.as_str()) == Some("read") { "Http.readStream" } else { "Http.sendStream" };
        if self.open.lock().unwrap().len() >= MAX_OPEN_ANSWERS {
            return Err(rt_error("runtime", format!("{op}: {MAX_OPEN_ANSWERS} streamed answers are open already")));
        }
        let (f, auth, shown) = self.outgoing(args, None)?;
        let wait = f.timeout.unwrap_or(HTTP_TIMEOUT);
        let client = if f.public_only { crate::forward::public_client().clone() } else { self.http_stream.clone() };
        let opened = co_await(async move { crate::forward::open(&client, f, auth).await }).map_err(|e| rt_error("runtime", format!("{op}{shown}: {e}")))?;
        let (up, head) = match opened {
            Ok(x) => x,
            Err(failed) => return Ok(failed),
        };
        let id = self.next_open.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.open.lock().unwrap().insert(id, Arc::new(tokio::sync::Mutex::new((up, wait))));
        let mut out = shadow_runtime::value::Fields::new();
        out.insert("response".into(), head);
        out.insert("stream".into(), Value::Int(id));
        Ok(Value::ctor("Ok", vec![Value::obj(out)]))
    }

    fn next_part(&self, args: &[Value]) -> Result<Value, Error> {
        let id = args.first().and_then(|v| v.as_int()).unwrap_or(0);
        let Some(a) = self.open.lock().unwrap().get(&id).cloned() else {
            return Err(rt_error("runtime", "the streamed answer is closed"));
        };
        Ok(co_await(async move {
            let mut g = a.lock().await;
            let wait = g.1;
            crate::forward::next(&mut g.0, wait).await
        }))
    }

    /// The request as it goes out, with credentials from the environment's secrets, and how an
    /// error names the secret.
    fn outgoing(&self, args: &[Value], key: Option<&str>) -> Result<(crate::forward::Forward, Option<crate::forward::WireAuth>, String), Error> {
        use crate::forward::WireAuth;
        let mut f = crate::forward::request_of(args);
        let origin = args.first().and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let req = args.get(1).cloned().unwrap_or_default();
        let mut auth = None;
        let mut shown = String::new();
        if let Some(a) = req.field("auth").filter(|a| !matches!(a, Value::Unit)) {
            let secret = a.field("secret");
            let name = secret.and_then(Value::env_secret_name).map(str::to_string);
            let value = match secret {
                Some(_) if name.is_some() => {
                    let set = self.secrets.read().unwrap().clone();
                    set.use_for(name.as_deref().unwrap_or_default(), &origin).map(<[u8]>::to_vec).map_err(|r| rt_error("denied", r.to_string()))?
                }
                Some(Value::Secret(x)) => x.as_str().unwrap_or_default().as_bytes().to_vec(),
                _ => return Err(rt_error("runtime", "Request.withAuth takes an Auth made from a Secret<Text>")),
            };
            let field = |k: &str| a.field(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
            let scheme = field("scheme");
            if scheme == "bearer" || scheme == "basic" {
                f.headers.retain(|(k, _)| !k.eq_ignore_ascii_case("authorization"));
            }
            auth = Some(match scheme.as_str() {
                "bearer" => WireAuth::Header("authorization".into(), [b"Bearer ".as_slice(), &value].concat()),
                "basic" => {
                    use base64::Engine;
                    let both = [field("name").as_bytes(), b":", &value].concat();
                    WireAuth::Header("authorization".into(), format!("Basic {}", base64::engine::general_purpose::STANDARD.encode(both)).into_bytes())
                }
                "header" => {
                    let n = field("name");
                    f.headers.retain(|(k, _)| !k.eq_ignore_ascii_case(&n));
                    WireAuth::Header(n, value)
                }
                _ => WireAuth::Query(field("name"), String::from_utf8_lossy(&value).to_string()),
            });
            shown = format!(" with secret {}", name.as_deref().unwrap_or("(the program's own)"));
        }
        if let Some(k) = key
            && !f.headers.iter().any(|(h, _)| h.eq_ignore_ascii_case("idempotency-key"))
        {
            f.headers.push(("idempotency-key".into(), k.to_string()));
        }
        Ok((f, auth, shown))
    }

    fn tables(&self, op: &str) -> Result<&Arc<SqlTables>, Error> {
        self.sql.as_ref().ok_or_else(|| rt_error("runtime", format!("{op}: this server keeps no tables (it was started with no database)")))
    }
}

impl EffectHandler for LiveHandler {
    fn jobs_with_tables(&self) -> bool {
        self.sql.is_some()
    }
    fn jobs_went_in(&self) {
        self.queued.notify_one();
    }
    fn begin(self: Arc<Self>, tries: u32, row: Option<[&Value; 2]>) -> Result<Box<dyn Transaction>, Error> {
        self.tables(if row.is_some() { "Table.update" } else { "Table.atomic" })?.clone().begin(tries, row)
    }
    fn perform_keyed(&self, op: &str, args: &[Value], key: &str) -> Result<Value, Error> {
        if op == "Http.send" {
            return self.send(op, args, Some(key));
        }
        self.perform(op, args)
    }

    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        let text = |i: usize| args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
        let int = |i: usize| args.get(i).and_then(|v| v.as_int()).unwrap_or_default();
        if op.starts_with("Table.") {
            return self.tables(op)?.perform(op, args);
        }
        if shadow_runtime::objects::is_op(op) {
            let Some(store) = self.objects.clone() else {
                return Err(rt_error(
                    "runtime",
                    "Objects is not served here: start the server with shadow serve --objects <bucket or folder> (or SHADOW_OBJECTS)",
                ));
            };
            let (op, args) = (op.to_string(), args.to_vec());
            return co_await(async move { shadow_runtime::objects::perform(store.as_ref(), &op, &args).await });
        }
        if op.starts_with("Seal.") {
            let key = self.master_key.clone().unwrap_or_else(|| shadow_runtime::seal::MasterKey::new(std::env::vars(), None));
            return shadow_runtime::seal::perform(&key, op, args, shadow_runtime::seal::random_iv);
        }
        match op {
            "Signing.newKey" => {
                use rand::RngCore;
                let mut seed = [0u8; 32];
                rand::rngs::OsRng.try_fill_bytes(&mut seed).map_err(|e| rt_error("runtime", format!("the system's random generator failed: {e}")))?;
                shadow_runtime::platform::new_key(seed)
            }
            "Db.get" => {
                let store = self.store.clone();
                let key = self.key(&text(0));
                let o = co_await(async move { store.get(&key).await }).map_err(store_err)?;
                Ok(match o {
                    Some(o) if o.body != "\u{0}" => Value::some(Value::text(o.body)),
                    _ => Value::none(),
                })
            }
            "Db.put" => self.put(self.key(&text(0)), text(1)).map(|_| Value::Unit),
            "Db.delete" => self.put(self.key(&text(0)), "\u{0}".into()).map(|_| Value::Unit),
            "Db.keys" => {
                let store = self.store.clone();
                let prefix = format!("data/{}/kv/", self.env);
                let want = text(0);
                let mut out: Vec<String> = co_await(async move {
                    let mut out = Vec::new();
                    for k in store.list(&prefix).await? {
                        let name = match &k[prefix.len()..] {
                            NO_NAME => String::new(),
                            name => percent_decode_str(name).decode_utf8_lossy().to_string(),
                        };
                        if !name.starts_with(&want) {
                            continue;
                        }
                        if let Some(o) = store.get(&k).await?
                            && o.body != "\u{0}"
                        {
                            out.push(name);
                        }
                    }
                    Ok::<_, shadow_store::StoreError>(out)
                })
                .map_err(store_err)?;
                out.sort_by(|a, b| text_cmp(a, b));
                Ok(Value::list(out.into_iter().map(Value::text).collect()))
            }
            "Http.forward" => {
                // The evaluator checked the grant for this origin; the request goes as it is.
                let f = crate::forward::request_of(args);
                let streams = self.streams.clone();
                Ok(co_await(async move { crate::forward::forward(f, &streams).await }).unwrap_or_else(|(answer, why)| {
                    self.log.warn(why);
                    answer
                }))
            }
            "Secrets.get" | "Secrets.hmac" | "Secrets.hmacSha256" | "Secrets.matches" | "Secrets.reveal" => self.secret_op(op, args),
            "Clock.now" => Ok(Value::Int(now_ms())),
            "Config.get" => shadow_runtime::handlers::config_get(&self.config, args),
            "RateLimit.take" => self.limits.take(args, now_ms()),
            "CodeStore.serve" => {
                let host = self.code_store()?;
                let r = crate::codestore::wait(host.serve(crate::codestore::request_of(args)?));
                let streams = self.streams.clone();
                Ok(co_await(async move { crate::codestore::response_of(r, &streams).await }))
            }
            "CodeStore.create" => {
                let host = self.code_store()?;
                let store = crate::codestore::store_of(args.first()).ok_or_else(|| rt_error("runtime", "CodeStore.create needs a store with a location"))?;
                Ok(crate::codestore::created(crate::codestore::wait(host.create(store))))
            }
            "CodeStore.bucket" => {
                let host = self.code_store()?;
                match crate::codestore::wait(host.bucket(crate::codestore::bucket_request_of(args)?)) {
                    Ok(b) => Ok(Value::ctor("Ok", vec![crate::codestore::bucket_value(&b)])),
                    Err(res) => {
                        let streams = self.streams.clone();
                        Ok(Value::ctor("Err", vec![co_await(async move { crate::codestore::response_of(res, &streams).await })]))
                    }
                }
            }
            "CodeStore.usage" => {
                let host = self.code_store()?;
                let store = crate::codestore::store_of(args.first()).ok_or_else(|| rt_error("runtime", "CodeStore.usage needs a store with a location"))?;
                let u = crate::codestore::wait(host.usage(store)).map_err(|e| rt_error("runtime", format!("CodeStore.usage: {e}")))?;
                Ok(crate::codestore::usage_value(u))
            }
            "CodeStore.drop" => {
                let host = self.code_store()?;
                let store = crate::codestore::store_of(args.first()).ok_or_else(|| rt_error("runtime", "CodeStore.drop needs a store with a location"))?;
                Ok(crate::codestore::dropped(crate::codestore::wait(host.drop_store(store))))
            }
            "Random.int" => {
                let n = args.first().and_then(|v| v.as_int()).unwrap_or(1).max(1);
                Ok(Value::Int(rand::thread_rng().gen_range(0..n)))
            }
            "Random.bytes" => {
                // From the operating system's secure generator, for keys, tokens and challenges.
                use rand::RngCore;
                let mut out = vec![0u8; shadow_runtime::handlers::random_bytes_count(args)?];
                rand::rngs::OsRng.try_fill_bytes(&mut out).map_err(|e| rt_error("runtime", format!("the system's random generator failed: {e}")))?;
                Ok(Value::Bytes(Arc::new(out)))
            }
            _ if op.starts_with("Log.") => {
                if let Some(line) = shadow_runtime::handlers::logged(op, args) {
                    self.log.write(match args.get(2).and_then(Value::as_str) {
                        Some(request) => line.with("request", request),
                        None => line,
                    });
                }
                Ok(Value::Unit)
            }
            "Events.publish" => {
                let hub = self.events.clone();
                let (topic, data) = (text(0), text(1));
                co_await(async move { hub.publish(&topic, &data).await }).map_err(|e| rt_error("runtime", e))?;
                Ok(Value::Unit)
            }
            "Files.save" => {
                let sha = args.first().and_then(|v| v.field("sha256")).and_then(|v| v.as_str()).unwrap_or_default().to_string();
                let (store, env, sha2) = (self.store.clone(), self.env.clone(), sha.clone());
                let Some(bytes) = self.uploads.get(&sha) else {
                    // Files.receive saved it already, or it came with another request.
                    if co_await(async move { files::is_saved(store.as_ref(), &env, &sha2).await }).map_err(|e| rt_error("store", e))? {
                        return Ok(Value::text(sha));
                    }
                    return Err(rt_error("runtime", "that upload is not part of this request any more; save files while handling the request that sent them"));
                };
                co_await(async move { files::put_whole(store.as_ref(), &env, &sha2, &bytes).await }).map_err(|e| rt_error("store", e))?;
                Ok(Value::text(sha))
            }
            // The parts of a file that Files.receive saves as it arrives (shadow_runtime::receive).
            "Files.begin" => Ok(Value::text(files::new_parts_id())),
            "Files.part" => {
                let Some(Value::Bytes(b)) = args.get(2).cloned() else { return Err(rt_error("runtime", "Files.part needs bytes")) };
                let (store, env, id, n) = (self.store.clone(), self.env.clone(), text(0), int(1));
                co_await(async move { files::put_part(store.as_ref(), &env, &id, n, &b).await }).map_err(|e| rt_error("store", e))?;
                Ok(Value::Unit)
            }
            "Files.keep" => {
                let (store, env, sha) = (self.store.clone(), self.env.clone(), text(0));
                let parts = shadow_deploy::gc::FileParts { id: text(2), count: int(3), size: int(4) };
                let whole = args.get(1).cloned();
                co_await(async move {
                    match whole {
                        Some(Value::Bytes(b)) => files::put_whole(store.as_ref(), &env, &sha, &b).await,
                        _ => files::put_list(store.as_ref(), &env, &sha, &parts).await,
                    }
                })
                .map_err(|e| rt_error("store", e))?;
                Ok(Value::Unit)
            }
            // Not waited for: the run may be ending.
            "Files.drop" => {
                let (store, env, id, count) = (self.store.clone(), self.env.clone(), text(0), int(1));
                if let Ok(rt) = tokio::runtime::Handle::try_current() {
                    rt.spawn(async move { files::drop_parts(store.as_ref(), &env, &id, count).await });
                }
                Ok(Value::Unit)
            }
            // Bytes a recipe made (Image.encode): kept by their hash, create-only.
            "Derive.write" => {
                let Some(Value::Bytes(b)) = args.first() else { return Err(rt_error("runtime", "Derive.write needs bytes")) };
                let media = text(1);
                let key = output_key(&self.env, &shadow_core::asset::sha256_hex(b));
                let body = shadow_core::asset::asset_body(&media, b);
                let store = self.store.clone();
                co_await(async move { store.put_if_absent(&key, &body).await }).map_err(store_err)?;
                Ok(Value::Unit)
            }
            // An asset's bytes for Image.decode: one a recipe made, or a source asset in the code store.
            "Derive.read" => {
                let sha = text(0);
                let keys = [output_key(&self.env, &sha), shadow_runtime::handlers::cache_output_key(&sha), shadow_core::asset::asset_key(&sha)];
                let (env, sha2) = (self.env.clone(), sha.clone());
                let store = self.store.clone();
                let found = co_await(async move {
                    for k in keys {
                        if let Some(o) = store.get(&k).await.map_err(|e| e.to_string())? {
                            return shadow_core::asset::read_asset_body(&k, &o.body).map(|a| Some(a.1)).map_err(|e| e.to_string());
                        }
                    }
                    // A saved upload (Asset.fromFile).
                    let saved = files::read(store.as_ref(), &env, &sha2, MAX_ASSET_FILE).await?;
                    if saved.as_ref().is_some_and(|b| shadow_core::asset::sha256_hex(b) != sha2) {
                        return Err(format!("file {sha2}: bytes do not hash to the key"));
                    }
                    Ok::<_, String>(saved)
                })
                .map_err(store_err)?;
                Ok(Value::opt(found.map(|b| Value::Bytes(Arc::new(b)))))
            }
            // Recipes' outputs, kept by key in the environment's data (create-only: the first wins).
            "Derive.lookup" | "Derive.keep" => {
                let made = if op == "Derive.lookup" { self.made.read().unwrap().outputs.get(text(0).trim_start_matches("sh2_")).cloned() } else { None };
                if let Some(v) = made.and_then(|j| from_json(&j).ok()) {
                    // Whoever asks can write it into the app's data, which then needs its files for longer than the code does.
                    for a in files_in(&v) {
                        self.keep_file(&a)?;
                    }
                    return Ok(Value::opt(Some(v)));
                }
                // Which script an island has is never read from the environment's data, where others may write.
                let script = |v: &Value| matches!(v, Value::Asset(a) if a.h == shadow_runtime::island::ASSET);
                if op == "Derive.keep"
                    && let Some(v) = args.get(1).filter(|v| script(v))
                {
                    self.made.write().unwrap().outputs.insert(text(0).trim_start_matches("sh2_").to_string(), to_json(v));
                    return Ok(v.clone());
                }
                let key = derived_key(&self.env, &text(0));
                let store = self.store.clone();
                let body = (op == "Derive.keep").then(|| shadow_runtime::value::to_json(args.get(1).unwrap_or(&Value::Unit)).to_string());
                let kept = co_await(async move {
                    if let Some(body) = &body
                        && store.put_if_absent(&key, body).await?
                    {
                        return Ok(Some(body.clone()));
                    }
                    Ok(store.get(&key).await?.map(|o| o.body))
                })
                .map_err(|e: shadow_store::StoreError| store_err(e))?;
                let v = match kept {
                    Some(b) => Some(nested::from_str(&b).map_err(store_err).and_then(|j| shadow_runtime::value::from_json(&j).map_err(store_err))?),
                    None => None,
                };
                let v = v.filter(|v| !script(v));
                Ok(if op == "Derive.keep" { v.unwrap_or_else(|| args.get(1).cloned().unwrap_or_default()) } else { Value::opt(v) })
            }
            "Jobs.enqueue" | "Jobs.enqueueAt" | "Jobs.enqueueOnce" => {
                use shadow_runtime::background::{JobEntry, MAX_JOB_ARG, enqueue};
                let (at, key, f, arg) = match op {
                    "Jobs.enqueue" => (None, None, args.first(), args.get(1)),
                    "Jobs.enqueueAt" => (args.first().and_then(|v| v.as_int()), None, args.get(1), args.get(2)),
                    _ => (None, Some(text(0)), args.get(1), args.get(2)),
                };
                let h = match f {
                    Some(Value::Fn(f)) if f.dicts.is_none() => f.h.clone(),
                    _ => return Err(rt_error("runtime", "a job must be a named function (S0406)")),
                };
                let arg = arg.map(to_json).unwrap_or(serde_json::Value::Null);
                if arg.to_string().len() > MAX_JOB_ARG {
                    return Err(rt_error(
                        "runtime",
                        format!("a job's argument is larger than {MAX_JOB_ARG} bytes as JSON; keep the data in a table and pass its key"),
                    ));
                }
                let now = now_ms();
                let entry = JobEntry { f: h, arg, at: at.unwrap_or(now), key, enqueued: now, hole: None };
                let store = self.store.clone();
                let env = self.env.clone();
                let r = co_await(async move { enqueue(store.as_ref(), &env, &entry).await }).map_err(store_err)?;
                self.queued.notify_one();
                Ok(if op == "Jobs.enqueueOnce" { Value::Bool(r.is_some()) } else { Value::Unit })
            }
            "Http.read" | "Http.send" => self.send(op, args, None),
            "Http.open" => self.open_answer(args),
            "Http.next" => self.next_part(args),
            "Http.close" => {
                let id = args.first().and_then(|v| v.as_int()).unwrap_or(0);
                self.open.lock().unwrap().remove(&id);
                Ok(Value::Unit)
            }
            "Workflows.start" => {
                use shadow_runtime::background::{FlowStart, MAX_JOB_ARG, start_flow};
                let h = match args.first() {
                    Some(Value::Fn(f)) if f.dicts.is_none() => f.h.clone(),
                    _ => return Err(rt_error("runtime", "a workflow must be a named function (S0406)")),
                };
                let arg = args.get(1).map(to_json).unwrap_or(serde_json::Value::Null);
                if arg.to_string().len() > MAX_JOB_ARG {
                    return Err(rt_error(
                        "runtime",
                        format!("a workflow's argument is larger than {MAX_JOB_ARG} bytes as JSON; keep the data in a table and pass its key"),
                    ));
                }
                let now = now_ms();
                let id = format!("wf_{now}_{}", rand36());
                let known = self.signals.lock().unwrap().get(&h).cloned();
                let signals = match known {
                    Some(s) => s,
                    None => {
                        let s = shadow_runtime::durable::signals_of(self.defs.as_ref(), &h)?;
                        self.signals.lock().unwrap().insert(h.clone(), s.clone());
                        s
                    }
                };
                let start = FlowStart { f: h, arg, started: now, signals, nests: true };
                let (store, env, id2) = (self.store.clone(), self.env.clone(), id.clone());
                co_await(async move { start_flow(store.as_ref(), &env, &id2, &start).await }).map_err(store_err)?;
                self.queued.notify_one();
                Ok(Value::text(id))
            }
            "Workflows.signal" => {
                use shadow_runtime::background::{Sent, run_id_ok, send_flow_signal};
                use shadow_runtime::durable::{signal_id, signal_parts};
                let id = text(0);
                let Some(signal) = args.get(1).and_then(signal_id).map(str::to_string) else {
                    return Err(rt_error("runtime", "Workflows.signal takes a signal"));
                };
                if !run_id_ok(&id) {
                    return Ok(Value::Bool(false));
                }
                let v = args.get(2).map(to_json).unwrap_or(serde_json::Value::Null);
                if v.to_string().len() > shadow_runtime::background::MAX_JOB_ARG {
                    return Err(rt_error("runtime", "a signal's value is larger than 256 KiB as JSON; keep the data in a table and send its key"));
                }
                let (store, env, id2, signal2) = (self.store.clone(), self.env.clone(), id.clone(), signal.clone());
                let sent = co_await(async move { send_flow_signal(store.as_ref(), &env, &id2, &signal2, &v, now_ms()).await }).map_err(store_err)?;
                self.queued.notify_one();
                if sent == Sent::NotForIt {
                    let (name, _) = signal_parts(&signal);
                    let refused = format!("workflow {id} can't take the signal {name}: in the code it started on, {name} isn't there or carries another type");
                    self.log.write(Line::new(Level::Warn, refused).with("workflow", id));
                }
                Ok(Value::Bool(sent == Sent::Yes))
            }
            _ => Err(rt_error("runtime", format!("no live handler for {op}"))),
        }
    }
}
