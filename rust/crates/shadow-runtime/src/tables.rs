//! Typed tables kept in an object store.
//!
//! Layout under an environment's data prefix:
//!   t/<table>/<key>                  {"k": key, "h": shapeTag, "v": value}, or "\u0000" once deleted
//!   tmeta/<table>/shape/<tag>        a shape some row was written with
//!   tmeta/<table>/edge/<from>.<to>   {"fn": hash}: a migration the data has seen
//! A row written in another shape is migrated on read, along the shortest chain of
//! the table's pure migrations (lazy migration).

use crate::eval::{Defs, EffectHandler, Error, Runtime, RuntimeOptions, rt_error, rt_error_with};
use crate::value::*;
use indexmap::IndexMap;
use shadow_core::ast::{Def, TableDef, Type};
use shadow_core::hash::{hash_of, sha256_hex, short_hash};
use shadow_store::ObjectStore;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::{Arc, Mutex};

const TOMB: &str = "\u{0}";
/// Rows whose last version a server remembers (see `seen`).
const SEEN_MAX: usize = 10_000;
const SEEN_BODY_MAX: usize = 64 * 1024;

/// Wait for a future from synchronous code: on a runtime's blocking thread, or with no runtime at all.
/// With none, a small runtime of its own drives it, so sockets and timers work there too.
pub fn block_on<F: Future>(f: F) -> F::Output {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(|| h.block_on(f)),
        Ok(_) => futures::executor::block_on(f),
        Err(_) => fallback().block_on(f),
    }
}

fn fallback() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("shadow-block-on")
            .enable_all()
            .build()
            .expect("a runtime for waiting outside one")
    })
}

/// The tag a row shape is stored under: a plain named type's hash, otherwise the hash of the type.
/// Reads one `Table.getMany` keeps waiting on the store at once.
const GET_MANY_AT_ONCE: usize = 16;

pub fn row_tag(t: &Type) -> String {
    match t {
        Type::Named { h, args } if args.as_ref().is_none_or(|a| a.is_empty()) => h.clone(),
        other => hash_of(&serde_json::to_value(other).unwrap_or_default()),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Edge {
    pub from: String,
    pub to: String,
    pub fn_: String,
}

/// The `fn` of an edge between two tags of one shape: rows pass along it unchanged.
pub const IDENTITY: &str = "=";

/// The migration edges a table definition declares: `up` from each old shape, `down` back to it.
/// Also identity edges into each of its shapes from the other tags that name it: aliases
/// written by `shadow store rehash`, and the tag of an unnamed type with no hashes inside
/// (`Text`, `List<Text>`) in the other hash versions. [`table_edges`] adds the other versions'
/// tags of every shape, which take the code store to work out.
pub fn def_edges(d: &TableDef) -> Vec<Edge> {
    let mut out = Vec::new();
    for m in d.from.iter().flatten() {
        out.push(Edge { from: row_tag(&m.from), to: row_tag(&m.to), fn_: m.up.clone() });
        if let Some(down) = &m.down {
            out.push(Edge { from: row_tag(&m.to), to: row_tag(&m.from), fn_: down.clone() });
        }
    }
    for (old, new) in d.aliases.iter().flatten() {
        out.push(Edge { from: old.clone(), to: new.clone(), fn_: IDENTITY.into() });
    }
    let shapes = std::iter::once(&d.row).chain(d.from.iter().flatten().flat_map(|m| [&m.from, &m.to]));
    for t in shapes {
        let tag = row_tag(t);
        for other in other_version_tags(t) {
            if other != tag && !out.iter().any(|e| e.from == other && e.to == tag) {
                out.push(Edge { from: other, to: tag.clone(), fn_: IDENTITY.into() });
            }
        }
    }
    out
}

/// Every row shape a table definition names: its row and each migration's two ends.
pub fn def_shapes(d: &TableDef) -> impl Iterator<Item = &Type> {
    std::iter::once(&d.row).chain(d.from.iter().flatten().flat_map(|m| [&m.from, &m.to]))
}

/// Identity edges into `d`'s shapes from their tags in other hash versions.
fn version_edges(d: &TableDef, out: &mut Vec<Edge>, tags_of: &mut dyn FnMut(&Type) -> Vec<String>) {
    for t in def_shapes(d) {
        let tag = row_tag(t);
        for other in tags_of(t) {
            if other != tag && !out.iter().any(|e| e.from == other && e.to == tag) {
                out.push(Edge { from: other, to: tag.clone(), fn_: IDENTITY.into() });
            }
        }
    }
}

/// [`def_edges`], plus identity edges from each shape's tags in the other hash versions this
/// build reads, as `defs` works them out from the code store ([`Defs::shape_tags`]): so code
/// loaded fresh in sh2 reads the rows the same code wrote when it was loaded in sh1.
pub fn table_edges(defs: &dyn Defs, d: &TableDef) -> Vec<Edge> {
    let mut out = def_edges(d);
    version_edges(d, &mut out, &mut |t| defs.shape_tags(t));
    out
}

/// [`table_edges`] from async code, with the code store at hand.
pub async fn table_edges_in(code: &Arc<dyn ObjectStore>, d: &TableDef) -> Vec<Edge> {
    let mut found = Vec::new();
    for t in def_shapes(d) {
        found.push(shadow_codebase::rehash::shape_tags(code.clone(), t).await);
    }
    let mut out = def_edges(d);
    let mut it = found.into_iter();
    version_edges(d, &mut out, &mut |_| it.next().unwrap_or_default());
    out
}

/// An unnamed row type's tag in every other hash version this build reads.
fn other_version_tags(t: &Type) -> Vec<String> {
    if matches!(t, Type::Named { args, .. } if args.as_ref().is_none_or(|a| a.is_empty())) {
        return vec![];
    }
    let json = serde_json::to_value(t).unwrap_or_default();
    let cur = shadow_core::hash::write_version();
    shadow_core::hash::VERSIONS
        .iter()
        .filter(|v| v.name != cur.name && v.status != shadow_core::hash::Status::Refused)
        .filter_map(|v| shadow_core::hash::try_hash_with(v, &json).ok())
        .collect()
}

/// Shortest chain of migrations from one shape to another, or None.
pub fn find_path(edges: &[Edge], from: &str, to: &str) -> Option<Vec<Edge>> {
    if from == to {
        return Some(vec![]);
    }
    let mut prev: HashMap<String, Edge> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::from([from.to_string()]);
    let mut queue: VecDeque<String> = VecDeque::from([from.to_string()]);
    while let Some(at) = queue.pop_front() {
        for e in edges {
            if e.from != at || seen.contains(&e.to) {
                continue;
            }
            seen.insert(e.to.clone());
            prev.insert(e.to.clone(), e.clone());
            if e.to == to {
                let mut path = Vec::new();
                let mut n = to.to_string();
                while n != from {
                    let e = prev[&n].clone();
                    n = e.from.clone();
                    path.insert(0, e);
                }
                return Some(path);
            }
            queue.push_back(e.to.clone());
        }
    }
    None
}

/// File-safe, case-safe key names: lowercase ASCII stays, everything else is %-escaped.
pub fn key_name(k: &Value) -> Option<String> {
    match k {
        Value::Int(n) => Some(format!("i{n}")),
        Value::Text(s) => {
            let mut enc = String::new();
            for c in s.chars() {
                if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '_' | '.' | '~' | '-') {
                    enc.push(c);
                } else if c.is_ascii_alphanumeric() || matches!(c, '!' | '*' | '\'' | '(' | ')') {
                    // encodeURIComponent leaves these alone; escape them by hand
                    enc.push_str(&format!("%{:02x}", c as u32));
                } else {
                    let mut buf = [0u8; 4];
                    for b in c.encode_utf8(&mut buf).bytes() {
                        enc.push_str(&format!("%{b:02x}"));
                    }
                }
            }
            // Long keys would break file-name limits on some stores; the body keeps the real key.
            Some(if enc.len() <= 120 { format!("k{enc}") } else { format!("h{}", &sha256_hex(s)[..40]) })
        }
        _ => None,
    }
}

pub fn table_dir(prefix: &str, name: &str) -> String {
    format!("{prefix}t/{name}/")
}

pub fn meta_dir(prefix: &str, name: &str) -> String {
    format!("{prefix}tmeta/{name}/")
}

// Store calls from synchronous evaluation: they suspend the request's coroutine, or block outside one.
// The futures own what they use, since the coroutine's caller awaits them.
pub(crate) fn co_get(store: &Arc<dyn ObjectStore>, key: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
    let (s, k) = (store.clone(), key.to_string());
    crate::co::co_await(async move { s.get(&k).await })
}

pub(crate) fn co_list(store: &Arc<dyn ObjectStore>, prefix: &str) -> shadow_store::Result<Vec<String>> {
    let (s, k) = (store.clone(), prefix.to_string());
    crate::co::co_await(async move { s.list(&k).await })
}

pub(crate) fn co_put_if_absent(store: &Arc<dyn ObjectStore>, key: &str, body: &str) -> shadow_store::Result<bool> {
    let (s, k, b) = (store.clone(), key.to_string(), body.to_string());
    crate::co::co_await(async move { s.put_if_absent(&k, &b).await })
}

pub(crate) fn co_put_if_match(store: &Arc<dyn ObjectStore>, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
    let (s, k, b, e) = (store.clone(), key.to_string(), body.to_string(), etag.map(str::to_string));
    crate::co::co_await(async move { s.put_if_match(&k, &b, e.as_deref()).await })
}

fn store_err(e: impl std::fmt::Display) -> Error {
    rt_error("store", e.to_string())
}

pub fn stored_edges(store: &Arc<dyn ObjectStore>, prefix: &str, name: &str) -> Result<Vec<Edge>, Error> {
    let dir = format!("{}edge/", meta_dir(prefix, name));
    let mut out = Vec::new();
    for k in co_list(store, &dir).map_err(store_err)? {
        let rest = &k[dir.len()..];
        let mut parts = rest.split('.');
        let (Some(from), Some(to)) = (parts.next(), parts.next()) else { continue };
        if from.is_empty() || to.is_empty() {
            continue;
        }
        let Some(o) = co_get(store, &k).map_err(store_err)? else { continue };
        // a damaged edge is ignored; reads that needed it fail with a clear error
        if let Ok(j) = serde_json::from_str::<serde_json::Value>(&o.body)
            && let Some(f) = j.get("fn").and_then(|f| f.as_str())
            && shadow_core::hash::has_hash_prefix(f)
        {
            out.push(Edge { from: from.into(), to: to.into(), fn_: f.into() });
        }
    }
    Ok(out)
}

/// Record a table definition's migrations next to its data, so any later version can use them.
pub fn record_edges(store: &Arc<dyn ObjectStore>, prefix: &str, d: &TableDef) -> Result<(), Error> {
    for e in def_edges(d).into_iter().filter(|e| e.fn_ != IDENTITY) {
        let body = format!("{{\"fn\":{}}}", quote(&e.fn_));
        co_put_if_absent(store, &format!("{}edge/{}.{}", meta_dir(prefix, &d.name), e.from, e.to), &body).map_err(store_err)?;
    }
    Ok(())
}

fn storable(v: &Value, wher: &str) -> Result<(), Error> {
    match v {
        // Rows are JSON with JavaScript's numbers: an Int past 2^53 would come back as a fraction and the row could no longer be read.
        Value::Int(n) if n.unsigned_abs() > (1u64 << 53) - 1 => {
            Err(rt_error("runtime", format!("{wher}: {n} is too large to store in a table (Ints in tables are at most 2^53 - 1 either way)")))
        }
        Value::Unit | Value::Bool(_) | Value::Int(_) | Value::Text(_) | Value::Json(_) | Value::Bytes(_) => Ok(()),
        Value::List(xs) => xs.iter().try_for_each(|x| storable(x, wher)),
        Value::Rec(f) => f.values().try_for_each(|x| storable(x, wher)),
        Value::Ctor(c) => c.a.iter().try_for_each(|x| storable(x, wher)),
        other => {
            let what = match other {
                Value::Clo(_) | Value::Fn(_) | Value::Builtin(_) => "function".to_string(),
                Value::Obj(_) => other.tag().unwrap_or("undefined").to_string(),
                o => to_json(o).get("$").and_then(|t| t.as_str()).unwrap_or("undefined").to_string(),
            };
            Err(rt_error("runtime", format!("{wher}: a {what} cannot be stored in a table")))
        }
    }
}

/// A row `shadow migrate` could not rewrite.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct MigrateFailure {
    pub key: String,
    pub error: String,
}

/// What `shadow migrate` did to one table.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MigrateResult {
    pub table: String,
    /// The shape rows now have.
    pub row: String,
    pub rows: usize,
    pub rewritten: usize,
    pub failed: Vec<MigrateFailure>,
    /// Live rows per shape after the run.
    pub shapes: IndexMap<String, usize>,
    /// Shape markers removed because no row has that shape any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pruned: Option<Vec<String>>,
    /// The version served before this one cannot read the new shape: rollback is blocked once rows are rewritten.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub one_way: Option<bool>,
}

/// `String(k)` of a stored key.
fn key_text(k: &serde_json::Value) -> String {
    match k {
        serde_json::Value::String(s) => s.clone(),
        other => stringify(other),
    }
}

#[derive(Clone)]
enum SeenBody {
    /// Too big to keep.
    TooBig,
    Absent,
    Body(String),
}

#[derive(Clone)]
struct Seen {
    etag: Option<String>,
    body: SeenBody,
    /// This version's key and value in a row shape (by tag), once decoded: the same version
    /// read again is not decoded again.
    decoded: Option<Arc<(String, Value, Value)>>,
}

struct State {
    /// Table hashes whose shape and edges this handler has recorded.
    known: HashSet<String>,
    edge_cache: HashMap<String, Vec<Edge>>,
    /// The last version of each row this process read or wrote. Only ever used as the
    /// condition of a compare-and-swap.
    seen: IndexMap<String, Seen>,
}

/// The Table.* operations over one store prefix. Tests use a fresh MemoryStore;
/// servers use the environment's store under `data/<env>/`.
pub struct Tables {
    store: Arc<dyn ObjectStore>,
    prefix: String,
    defs: Arc<dyn Defs>,
    state: Mutex<State>,
}

struct NoEffects;
impl EffectHandler for NoEffects {
    fn perform(&self, op: &str, _args: &[Value]) -> Result<Value, Error> {
        Err(rt_error("runtime", format!("migrations cannot use effects (called {op})")))
    }
}

impl Tables {
    pub fn new(store: Arc<dyn ObjectStore>, prefix: &str, defs: Arc<dyn Defs>) -> Tables {
        Tables {
            store,
            prefix: prefix.to_string(),
            defs,
            state: Mutex::new(State { known: HashSet::new(), edge_cache: HashMap::new(), seen: IndexMap::new() }),
        }
    }

    fn def(&self, t: &Value) -> Result<(TableDef, String, String), Error> {
        let Value::Fn(f) = t else { return Err(rt_error("runtime", "expected a table")) };
        let d = self.defs.get(&f.h)?;
        let Def::Table(td) = &*d else { return Err(rt_error("runtime", format!("{} is not a table", short_hash(&f.h)))) };
        let tag = row_tag(&td.row);
        Ok((td.clone(), f.h.clone(), tag))
    }

    fn path(&self, d: &TableDef, k: &Value) -> Result<String, Error> {
        let ok = match d.key {
            Type::Int => matches!(k, Value::Int(n) if n.unsigned_abs() < (1 << 53)),
            _ => matches!(k, Value::Text(_)),
        };
        if !ok {
            return Err(rt_error("runtime", format!("bad key for table {}", d.name)));
        }
        Ok(table_dir(&self.prefix, &d.name) + &key_name(k).unwrap_or_default())
    }

    fn pure(&self, f: &str, v: Value) -> Result<Value, Error> {
        let rt = Runtime::new(self.defs.clone(), RuntimeOptions { handler: Arc::new(NoEffects), granted: Some(HashSet::new()), fuel: Some(1_000_000) });
        rt.call(f, vec![v])
    }

    fn edges(&self, d: &TableDef, refresh: bool) -> Result<Vec<Edge>, Error> {
        let cached = self.state.lock().unwrap().edge_cache.get(&d.name).cloned();
        let stored = match cached {
            Some(e) if !refresh => e,
            _ => {
                let e = stored_edges(&self.store, &self.prefix, &d.name)?;
                self.state.lock().unwrap().edge_cache.insert(d.name.clone(), e.clone());
                e
            }
        };
        let mut all = table_edges(self.defs.as_ref(), d);
        all.extend(stored);
        Ok(all)
    }

    /// Decode a stored row into the shape `d` expects, migrating it if it was written in another shape.
    fn decode(&self, d: &TableDef, tag: &str, body: &str) -> Result<(Value, Value), Error> {
        let o: serde_json::Value = serde_json::from_str(body).map_err(|e| rt_error("runtime", format!("table {}: a row is not JSON ({e})", d.name)))?;
        let k = from_json(o.get("k").unwrap_or(&serde_json::Value::Null)).map_err(|e| rt_error("runtime", e))?;
        let mut v = from_json(o.get("v").unwrap_or(&serde_json::Value::Null)).map_err(|e| rt_error("runtime", e))?;
        let h = o.get("h").and_then(|h| h.as_str()).unwrap_or_default();
        if h == tag {
            return Ok((k, v));
        }
        let path = match find_path(&self.edges(d, false)?, h, tag) {
            Some(p) => p,
            None => match find_path(&self.edges(d, true)?, h, tag) {
                Some(p) => p,
                None => {
                    let mut e = rt_error_with(
                        "migration",
                        format!("table {} holds a row written as {}, and no migration leads from it to {}", d.name, short_hash(h), short_hash(tag)),
                        &[("table", &d.name), ("from", h), ("to", tag)],
                    );
                    e.code = "migration".into();
                    return Err(e);
                }
            },
        };
        for e in path.iter().filter(|e| e.fn_ != IDENTITY) {
            v = self.pure(&e.fn_, v)?;
        }
        Ok((k, v))
    }

    fn encode(&self, d: &TableDef, h: &str, tag: &str, k: &Value, v: &Value) -> Result<String, Error> {
        storable(v, &format!("table {}", d.name))?;
        let known = self.state.lock().unwrap().known.contains(h);
        if !known {
            co_put_if_absent(&self.store, &format!("{}shape/{tag}", meta_dir(&self.prefix, &d.name)), "{}").map_err(store_err)?;
            record_edges(&self.store, &self.prefix, d)?;
            self.state.lock().unwrap().known.insert(h.to_string());
        }
        let mut m = serde_json::Map::new();
        m.insert("k".into(), to_json(k));
        m.insert("h".into(), serde_json::Value::String(tag.into()));
        m.insert("v".into(), to_json(v));
        Ok(stringify(&serde_json::Value::Object(m)))
    }

    fn remember(&self, key: &str, etag: Option<String>, body: Option<&str>) {
        let seen_body = || match body {
            None => SeenBody::Absent,
            Some(b) if b.len() > SEEN_BODY_MAX && utf16_len(b) > SEEN_BODY_MAX => SeenBody::TooBig,
            Some(b) => SeenBody::Body(b.to_string()),
        };
        let mut st = self.state.lock().unwrap();
        // Updated where it is (moving it to the end would shift every row after it, under the
        // lock every request takes); past SEEN_MAX the oldest quarter goes at once.
        if let Some(s) = st.seen.get_mut(key) {
            // The version already remembered (an etag names one version of a row's body).
            if etag.is_some() && s.etag == etag {
                return;
            }
            *s = Seen { etag, body: seen_body(), decoded: None };
            return;
        }
        st.seen.insert(key.to_string(), Seen { etag, body: seen_body(), decoded: None });
        if st.seen.len() > SEEN_MAX {
            st.seen.drain(..SEEN_MAX / 4);
        }
    }

    /// A row's key and value in the shape `tag`, from the version `etag` of `key` just read,
    /// decoded only if this version hasn't been before.
    fn decoded(&self, d: &TableDef, tag: &str, key: &str, etag: &str, body: &str) -> Result<(Value, Value), Error> {
        if let Some(s) = self.state.lock().unwrap().seen.get(key)
            && s.etag.as_deref() == Some(etag)
            && let Some(x) = &s.decoded
            && x.0 == tag
        {
            return Ok((x.1.clone(), x.2.clone()));
        }
        let (k, v) = self.decode(d, tag, body)?;
        if let Some(s) = self.state.lock().unwrap().seen.get_mut(key)
            && s.etag.as_deref() == Some(etag)
        {
            s.decoded = Some(Arc::new((tag.to_string(), k.clone(), v.clone())));
        }
        Ok((k, v))
    }

    fn seen(&self, key: &str) -> Option<Seen> {
        self.state.lock().unwrap().seen.get(key).cloned()
    }

    fn get(&self, key: &str) -> Result<Option<(String, String)>, Error> {
        let o = co_get(&self.store, key).map_err(store_err)?;
        self.remember(key, o.as_ref().map(|o| o.etag.clone()), o.as_ref().map(|o| o.body.as_str()));
        Ok(o.map(|o| (o.body, o.etag)))
    }

    fn cas(&self, key: &str, body: &str, etag: Option<&str>) -> Result<bool, Error> {
        let t = co_put_if_match(&self.store, key, body, etag).map_err(store_err)?;
        match t {
            Some(t) => {
                self.remember(key, Some(t), Some(body));
                Ok(true)
            }
            None => {
                self.state.lock().unwrap().seen.swap_remove(key);
                Ok(false)
            }
        }
    }

    fn read(&self, d: &TableDef, tag: &str, key: &str) -> Result<(Value, Option<String>), Error> {
        match self.get(key)? {
            None => Ok((Value::none(), None)),
            Some((b, etag)) if b == TOMB => Ok((Value::none(), Some(etag))),
            Some((b, etag)) => Ok((Value::some(self.decoded(d, tag, key, &etag, &b)?.1), Some(etag))),
        }
    }

    /// `Table.getMany`: the rows of these keys, in the keys' order, None where there is none.
    /// Up to GET_MANY_AT_ONCE reads wait on the store at once.
    fn read_many(&self, d: &TableDef, tag: &str, keys: &[Value]) -> Result<Value, Error> {
        let paths = keys.iter().map(|k| self.path(d, k)).collect::<Result<Vec<_>, _>>()?;
        let store = self.store.clone();
        let ps = paths.clone();
        let got: Vec<Option<shadow_core::StoredObject>> = crate::co::co_await(async move {
            use futures::stream::{StreamExt, TryStreamExt};
            futures::stream::iter(ps.iter().map(|p| store.get(p))).buffered(GET_MANY_AT_ONCE).try_collect().await
        })
        .map_err(store_err)?;
        let mut out = Vec::with_capacity(keys.len());
        for (key, o) in paths.iter().zip(got) {
            self.remember(key, o.as_ref().map(|o| o.etag.clone()), o.as_ref().map(|o| o.body.as_str()));
            out.push(match o {
                Some(o) if o.body != TOMB => Value::some(self.decoded(d, tag, key, &o.etag, &o.body)?.1),
                _ => Value::none(),
            });
        }
        Ok(Value::list(out))
    }

    /// Write `body` whatever is there now.
    fn force(&self, key: &str, body: &str) -> Result<(), Error> {
        // With no version seen here, guess the row is new (ids, fresh tokens): try to create it.
        let last = self.seen(key);
        if self.cas(key, body, last.as_ref().and_then(|l| l.etag.as_deref()))? {
            return Ok(());
        }
        loop {
            let cur = self.get(key)?;
            if self.cas(key, body, cur.as_ref().map(|c| c.1.as_str()))? {
                return Ok(());
            }
        }
    }

    fn live(&self, d: &TableDef, tag: &str) -> Result<Vec<(Value, Value)>, Error> {
        let keys = co_list(&self.store, &table_dir(&self.prefix, &d.name)).map_err(store_err)?;
        let mut out = Vec::new();
        for key in keys {
            if let Some((b, etag)) = self.get(&key)?
                && b != TOMB
            {
                out.push(self.decoded(d, tag, &key, &etag, &b)?);
            }
        }
        out.sort_by(|a, b| match (&a.0, &b.0) {
            (Value::Int(x), Value::Int(y)) => x.cmp(y),
            (Value::Text(x), Value::Text(y)) => crate::value::text_cmp(x, y),
            _ => std::cmp::Ordering::Equal,
        });
        Ok(out)
    }

    fn seen_value(&self, d: &TableDef, tag: &str, s: &Seen) -> Result<Option<Value>, Error> {
        Ok(match &s.body {
            SeenBody::TooBig => None,
            SeenBody::Absent => Some(Value::none()),
            SeenBody::Body(b) if b == TOMB => Some(Value::none()),
            SeenBody::Body(b) => Some(Value::some(self.decode(d, tag, b)?.1)),
        })
    }

    /// Rewrite every row of a table in the shape `d` uses (`shadow migrate`). A row that
    /// changes while it is rewritten is read again; it never overwrites a concurrent write.
    pub fn migrate_all(&self, d: &TableDef, h: &str, dry_run: bool) -> Result<MigrateResult, Error> {
        let tag = row_tag(&d.row);
        let mut r = MigrateResult { table: d.name.clone(), row: tag.clone(), ..Default::default() };
        let dir = table_dir(&self.prefix, &d.name);
        for key in co_list(&self.store, &dir).map_err(store_err)? {
            let mut attempt = 0;
            loop {
                let Some(o) = co_get(&self.store, &key).map_err(store_err)? else { break };
                if o.body == TOMB {
                    break;
                }
                let Ok(stored) = serde_json::from_str::<serde_json::Value>(&o.body) else {
                    r.failed.push(MigrateFailure { key: key[dir.len()..].to_string(), error: "row is not JSON".into() });
                    break;
                };
                if attempt == 0 {
                    r.rows += 1;
                }
                let sh = stored.get("h").and_then(|x| x.as_str()).unwrap_or_default().to_string();
                if sh == tag {
                    *r.shapes.entry(tag.clone()).or_default() += 1;
                    break;
                }
                let body = self.decode(d, &tag, &o.body).and_then(|(k, v)| self.encode(d, h, &tag, &k, &v));
                let body = match body {
                    Ok(b) => b,
                    Err(e) => {
                        r.failed.push(MigrateFailure { key: key_text(stored.get("k").unwrap_or(&serde_json::Value::Null)), error: e.message() });
                        *r.shapes.entry(sh).or_default() += 1;
                        break;
                    }
                };
                if dry_run {
                    r.rewritten += 1;
                    *r.shapes.entry(tag.clone()).or_default() += 1;
                    break;
                }
                if co_put_if_match(&self.store, &key, &body, Some(&o.etag)).map_err(store_err)?.is_some() {
                    r.rewritten += 1;
                    *r.shapes.entry(tag.clone()).or_default() += 1;
                    break;
                }
                if attempt > 20 {
                    r.failed.push(MigrateFailure {
                        key: key_text(stored.get("k").unwrap_or(&serde_json::Value::Null)),
                        error: "kept changing while being migrated".into(),
                    });
                    break;
                }
                attempt += 1;
            }
        }
        Ok(r)
    }

    /// Db.write here: every change's check first, then each write as a compare-and-swap. A
    /// store has no transaction across keys, so a writer racing on the same rows between the
    /// checks and the last write leaves the batch half done; that is reported, never hidden.
    /// (Tables in a SQL database do the whole batch in one transaction.)
    fn write_all(&self, changes: &Value) -> Result<Value, Error> {
        let changes = changes.as_list().unwrap_or_default();
        let part = |c: &Value, i: usize| c.as_list().and_then(|l| l.get(i)).cloned().unwrap_or_default();
        for c in changes {
            let expect = part(c, 2);
            if !matches!(expect, Value::Unit) {
                let cur = self.perform("Table.get", &[part(c, 0), part(c, 1)])?;
                if !value_equals(&cur, &expect) {
                    return Ok(Value::Bool(false));
                }
            }
        }
        let mut done = 0;
        for c in changes {
            let (t, k, expect, then) = (part(c, 0), part(c, 1), part(c, 2), part(c, 3));
            if matches!(then, Value::Unit) {
                continue;
            }
            let ok = if matches!(expect, Value::Unit) {
                match &then {
                    Value::Ctor(n) if &*n.c == "Some" => self.perform("Table.put", &[t, k, n.a[0].clone()])?,
                    _ => self.perform("Table.delete", &[t, k])?,
                };
                true
            } else {
                self.perform("Table.swap", &[t, k, expect, then])?.truthy()
            };
            if !ok {
                if done == 0 {
                    return Ok(Value::Bool(false));
                }
                return Err(rt_error(
                    "conflict",
                    format!(
                        "another writer changed a row while Db.write was writing: {done} of its changes were written. Tables in a SQL database (shadow serve --db) write a batch all at once"
                    ),
                ));
            }
            done += 1;
        }
        Ok(Value::Bool(true))
    }

    pub fn perform(&self, op: &str, args: &[Value]) -> Result<Value, Error> {
        if op == "Table.write" {
            return self.write_all(args.first().unwrap_or(&Value::Unit));
        }
        let (d, h, tag) = self.def(args.first().unwrap_or(&Value::Unit))?;
        let k = args.get(1).cloned().unwrap_or_default();
        match op {
            "Table.get" => Ok(self.read(&d, &tag, &self.path(&d, &k)?)?.0),
            "Table.getMany" => match &k {
                Value::List(ks) => self.read_many(&d, &tag, ks),
                _ => Err(rt_error("runtime", "Table.getMany takes a list of keys")),
            },
            "Table.peek" => {
                // What this server last saw of the row, or unit: a guess for Table.update, never an answer.
                let Some(last) = self.seen(&self.path(&d, &k)?) else { return Ok(Value::Unit) };
                Ok(self.seen_value(&d, &tag, &last)?.unwrap_or(Value::Unit))
            }
            "Table.put" => {
                let key = self.path(&d, &k)?;
                let body = self.encode(&d, &h, &tag, &k, args.get(2).unwrap_or(&Value::Unit))?;
                self.force(&key, &body)?;
                Ok(Value::Unit)
            }
            "Table.insert" => {
                let key = self.path(&d, &k)?;
                let body = self.encode(&d, &h, &tag, &k, args.get(2).unwrap_or(&Value::Unit))?;
                // Usually the key is new: try to create it before reading anything.
                let last = self.seen(&key);
                let fresh = match &last {
                    None => true,
                    Some(l) => matches!(&l.body, SeenBody::Absent) || matches!(&l.body, SeenBody::Body(b) if b == TOMB),
                };
                if fresh && self.cas(&key, &body, last.as_ref().and_then(|l| l.etag.as_deref()))? {
                    return Ok(Value::Bool(true));
                }
                loop {
                    let o = self.get(&key)?;
                    if let Some((b, _)) = &o
                        && b != TOMB
                    {
                        return Ok(Value::Bool(false));
                    }
                    if self.cas(&key, &body, o.as_ref().map(|o| o.1.as_str()))? {
                        return Ok(Value::Bool(true));
                    }
                }
            }
            "Table.delete" => {
                let key = self.path(&d, &k)?;
                if let Some(l) = self.seen(&key)
                    && matches!(&l.body, SeenBody::Body(b) if b != TOMB)
                    && self.cas(&key, TOMB, l.etag.as_deref())?
                {
                    return Ok(Value::Unit);
                }
                if self.get(&key)?.is_some() {
                    self.force(&key, TOMB)?;
                }
                Ok(Value::Unit)
            }
            "Table.swap" => {
                let key = self.path(&d, &k)?;
                let expected = args.get(2).cloned().unwrap_or_default();
                let next = args.get(3).cloned().unwrap_or_default();
                let next_some = next.is_ctor("Some");
                let body = match &next {
                    Value::Ctor(c) if next_some => self.encode(&d, &h, &tag, &k, &c.a[0])?,
                    _ => TOMB.to_string(),
                };
                // Table.update reads the row and then swaps it: the version just read is usually still current.
                if let Some(last) = self.seen(&key)
                    && let Some(val) = self.seen_value(&d, &tag, &last)?
                    && value_equals(&val, &expected)
                    && (next_some || last.etag.is_some())
                    && self.cas(&key, &body, last.etag.as_deref())?
                {
                    return Ok(Value::Bool(true));
                }
                loop {
                    let (val, etag) = self.read(&d, &tag, &key)?;
                    if !value_equals(&val, &expected) {
                        return Ok(Value::Bool(false));
                    }
                    if !next_some && etag.is_none() {
                        return Ok(Value::Bool(true)); // nothing there, nothing wanted
                    }
                    if self.cas(&key, &body, etag.as_deref())? {
                        return Ok(Value::Bool(true));
                    }
                }
            }
            "Table.keys" => Ok(Value::list(self.live(&d, &tag)?.into_iter().map(|r| r.0).collect())),
            "Table.rows" => Ok(Value::list(self.live(&d, &tag)?.into_iter().map(|r| r.1).collect())),
            "Table.count" => Ok(Value::Int(self.live(&d, &tag)?.len() as i64)),
            "Table.query" | "Table.queryCount" => {
                let fields = crate::plan::row_fields(&*self.defs, &d.row)?;
                let plan = crate::plan::check(&crate::value::plain_json(&k), &|f| fields.get(f).copied(), crate::plan::key_kind(&d.key))?;
                let rows = self.live(&d, &tag)?;
                let get = |r: &(Value, Value), c: &crate::plan::Col| crate::plan::cell(&r.0, &r.1, c);
                if op == "Table.queryCount" {
                    return Ok(Value::Int(crate::plan::count(&plan, &rows, &get) as i64));
                }
                Ok(Value::list(crate::plan::run(&plan, rows, &get).into_iter().map(|(k, v)| crate::plan::table_row(k, v)).collect()))
            }
            _ => Err(rt_error("runtime", format!("unknown table operation {op}"))),
        }
    }
}
