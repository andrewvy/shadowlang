//! The codebase: definitions by hash,
//! namespaces, branches, and hash-guarded edits with dependency propagation.
//!
//! Reads are async (the store may be a bucket); once a namespace and its
//! dependency closure are loaded, name resolution, checking and hashing run
//! synchronously over the in-memory definitions. Content-addressed writes are
//! held back and sent together by `flush`, always before a branch pointer moves.

mod batch;
mod behind;
pub mod changes;
mod checked;
pub mod docs;
mod edit;
mod env;
pub mod fix;
mod friends;
mod gone;
mod impls;
pub mod index;
mod names;
mod offer;
mod pins;
pub mod places;
pub mod prompt;
mod queries;
pub mod rehash;
pub mod release;
mod reread;
mod rules;
pub mod shared;
mod shelf;
mod sorts;
mod taken;
mod unnamed;

pub use changes::{
    Answer, BranchSet, Candidate, Change, ChangeList, ChangeRecord, Conflict, Graph, Held, Move, Preview, Say, SetInfo, Side, Together, Undo, Wrong,
};
pub use docs::{
    BuiltDocs, DocCtx, DocEntry, DocLink, DocMap, DocObj, DocPart, DocsPtr, DocsSaved, Documented, Example, FoundDoc, LinkTo, lib_alias, with_visibility,
};
pub use edit::{EditRequest, EditResult, Edited, Hole, LibChange, PatchObj, PatchOp, SourceFile, Todo};
pub use env::{Env, EnvBase, NsNames, Pend, PendTable, Pending, PendingTables, table_type};
pub use friends::{Friends, Opaque};
pub use gone::{GONE_REF, Gone};
pub use impls::LeftBehind;
pub use index::Kind;
pub use names::{Called, Naming, TableNames, Written, WrittenNames, grant_form, hash_in};
pub use offer::{DocsMove, DocsOffer};
pub use queries::{HISTORY_WALK, Listed, Logged, NameHistory, NameVersion, Tests, bundle_key};
pub use release::CheckPins;
pub use reread::{Mismatch, Misread, printable};
pub use rules::TablesUsed;
pub use shelf::Shelf;

use checked::{CHECKED, read_from};
use indexmap::{IndexMap, IndexSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::ast::{DEF_FORM, Def, ExprKind, Label, LibDef, StoredDef, TermDef, Type, TypeDef};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::hash::{current_version, split_hash, utf16_cmp};
use shadow_core::{hash_of, nested, short_hash};
use shadow_lang::core::{direct_deps, is_builtin_typedef, unknown_builtin, walk_expr};
use shadow_lang::typecheck::check_goes_on;
use shadow_store::ObjectStore;
use shadow_store::recent::{Share, Shared};
use std::any::Any;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

/// A namespace: names to hashes, in insertion order (stored namespaces are sorted), who may
/// look inside its opaque types (see [`friends`]), and what its code calls the hashes it refers
/// to where the names leave that open (see [`names`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NsMap {
    /// Copies of a namespace share them until one of the copies changes.
    names: Arc<IndexMap<String, String>>,
    friends: Friends,
    written: Written,
    /// Where a library's docs are read against its namespace ([`docs::docs_ns`]): the alias
    /// its own names are there under as well.
    alias: Option<String>,
    /// What some of its names are read as ([`NsMap::reading`]).
    read_as: Vec<(String, String)>,
}

impl NsMap {
    pub fn new() -> NsMap {
        NsMap::default()
    }

    /// The namespace as it is, only that its code is read with another name for each of these, the
    /// second one: so it goes on once somebody has decided on a conflict of theirs.
    pub fn reading(self, read_as: &[(String, String)]) -> NsMap {
        NsMap { read_as: read_as.to_vec(), ..self }
    }

    /// What its code calls the hashes it refers to, where the names leave that open. Nearly
    /// every namespace has none.
    pub fn written(&self) -> &Written {
        &self.written
    }

    pub(crate) fn set_written(&mut self, written: Written) {
        self.written = written;
    }

    /// The namespace as a library release has it. What its code calls things is left out: that
    /// matters to whoever edits it, and nobody edits a release.
    pub fn for_release(&self) -> NsMap {
        NsMap { names: self.names.clone(), friends: self.friends.clone(), ..NsMap::default() }
    }

    /// A digest of all that it says, and the order it says it in.
    pub fn digest(&self) -> String {
        let all = serde_json::to_vec(&(&*self.names, &self.friends, &self.written, &self.alias, &self.read_as));
        shadow_core::hash::digest_bytes(&all.expect("text always writes"))
    }

    /// About how much memory its names take.
    pub fn bytes(&self) -> usize {
        self.names.iter().map(|(n, h)| 2 * (n.len() + h.len() + 6)).sum()
    }

    /// Every name that holds `hash`: definitions with the same body share one.
    pub fn names_of<'a>(&'a self, hash: &str) -> Vec<&'a String> {
        self.names.iter().filter(|(_, h)| *h == hash).map(|(n, _)| n).collect()
    }

    /// The name `name` is shown by: the one that it is read as, or under the library's alias where
    /// this is what its docs are read against, else itself.
    pub(crate) fn shown<'a>(&'a self, name: &'a str) -> &'a str {
        if let Some((_, to)) = self.read_as.iter().find(|(was, _)| was == name) {
            return to;
        }
        let under = self.alias.as_ref().and_then(|a| self.names.get_key_value(&format!("{a}.{name}")));
        under.map_or(name, |(n, _)| n)
    }
}

impl std::ops::Deref for NsMap {
    type Target = IndexMap<String, String>;
    fn deref(&self) -> &IndexMap<String, String> {
        &self.names
    }
}

impl std::ops::DerefMut for NsMap {
    fn deref_mut(&mut self) -> &mut IndexMap<String, String> {
        Arc::make_mut(&mut self.names)
    }
}

impl From<IndexMap<String, String>> for NsMap {
    fn from(names: IndexMap<String, String>) -> NsMap {
        NsMap { names: names.into(), ..NsMap::default() }
    }
}

impl<const N: usize> From<[(String, String); N]> for NsMap {
    fn from(names: [(String, String); N]) -> NsMap {
        IndexMap::from(names).into()
    }
}

impl FromIterator<(String, String)> for NsMap {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(names: I) -> NsMap {
        IndexMap::from_iter(names).into()
    }
}

impl IntoIterator for NsMap {
    type Item = (String, String);
    type IntoIter = indexmap::map::IntoIter<String, String>;
    fn into_iter(self) -> Self::IntoIter {
        Arc::unwrap_or_clone(self.names).into_iter()
    }
}

impl<'a> IntoIterator for &'a NsMap {
    type Item = (&'a String, &'a String);
    type IntoIter = indexmap::map::Iter<'a, String, String>;
    fn into_iter(self) -> Self::IntoIter {
        self.names.iter()
    }
}

pub type CbResult<T> = Result<T, Box<ShadowError>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchPtr {
    pub v: u32,
    pub ns: String,
    pub head: Option<String>,
    pub seq: u64,
}

#[derive(Serialize, Deserialize)]
struct StoredNs {
    v: u32,
    names: IndexMap<String, String>,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    friends: Friends,
    #[serde(default, skip_serializing_if = "IndexMap::is_empty")]
    written: Written,
    /// Parts that a newer version of Shadowlang keeps there.
    #[serde(flatten)]
    newer: IndexMap<String, Value>,
}

impl StoredNs {
    /// What the namespace's key is the hash of.
    fn hashed(&self) -> Value {
        let known = [("friends", json!(self.friends)), ("written", json!(self.written))].map(|(k, v)| (k.to_string(), v));
        shadow_core::verify::namespace_value(json!(self.names), known.into_iter().chain(self.newer.clone()))
    }
}

pub(crate) fn err(code: &str, message: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple(code, message))
}

pub(crate) fn err_with(code: &str, message: impl Into<String>, detail: Map<String, Value>, parts: DiagParts) -> Box<ShadowError> {
    Box::new(ShadowError::new(code, message, None, detail, parts))
}

/// See [`ShadowError::newer`].
pub(crate) fn newer(what: impl std::fmt::Display) -> Box<ShadowError> {
    Box::new(ShadowError::newer(what))
}

pub(crate) fn store_err(e: shadow_store::StoreError) -> Box<ShadowError> {
    let code = match &e {
        shadow_store::StoreError::Auth(_) => "auth",
        shadow_store::StoreError::Guard(_) => "guard",
        shadow_store::StoreError::Config(_) => "config",
        shadow_store::StoreError::Store(_) => "store",
    };
    err(code, e.to_string())
}

/// Whether this is about the store, which failed or refused, and says nothing of what is in it.
pub fn is_store_err(e: &ShadowError) -> bool {
    matches!(e.code.as_str(), "auth" | "guard" | "config" | "store")
}

/// What a function makes of arguments that were meant for another one ([`Codebase::takes`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// The same: they have the types that it takes, and labels no higher than those it says.
    Same,
    /// They have the types that it takes. But one of them has a label, and here none or a lesser
    /// one: only the function that gets a value says what label that has.
    Unlabelled,
    Other,
}

/// What was read. None: it can't be, such as code that is not in the store any more, and whoever
/// asked goes on without it. An error: the store failed or refused ([`is_store_err`]), so nobody
/// may go on as if it weren't there.
pub fn readable<T>(read: CbResult<T>) -> CbResult<Option<T>> {
    match read {
        Ok(read) => Ok(Some(read)),
        Err(e) if is_store_err(&e) => Err(e),
        Err(_) => Ok(None),
    }
}

pub(crate) fn obj(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

/// The storage key of a hash: a cycle member `<comp>.<i>` lives in `<comp>`.
pub(crate) fn key_of(h: &str) -> &str {
    match h.rfind('.') {
        Some(i) => &h[..i],
        None => h,
    }
}

/// The content key a stored definition must live under (in the version this process writes).
pub fn def_key(o: &StoredDef) -> String {
    def_key_with(shadow_core::hash::write_version(), o)
}

/// [`def_key`] in a given hash version.
pub fn def_key_with(v: &shadow_core::hash::HashVersion, o: &StoredDef) -> String {
    let value = match o {
        StoredDef::Members { members, .. } => {
            let ms: Vec<Value> = members.iter().map(|m| shadow_core::strip_names_owned(serde_json::to_value(m).expect("def json"))).collect();
            json!({ "members": ms })
        }
        StoredDef::One { def, .. } => shadow_core::strip_names_owned(serde_json::to_value(def).expect("def json")),
    };
    shadow_core::hash::try_hash_with(v, &value).expect("definitions always hash")
}

/// Does a stored definition hash to its key, in the hash version its key names (a store may
/// hold older ones)?
fn hashes_to_key(key: &str, o: &StoredDef) -> bool {
    matches!(shadow_core::hash::checkable_version(key), Ok(v) if def_key_with(v, o) == key)
}

/// A stored definition read for loading, parsed and checked.
enum Checked {
    Ok(Arc<StoredDef>),
    Missing,
    /// Not a definition, or not the one its key names.
    Bad,
    /// Nests too deep to read, and why.
    Deep(String),
    /// Made by a newer version of Shadowlang, and what it has that this one doesn't know
    /// ([`ShadowError::newer`]).
    Newer(String),
}

/// The definition, or why it can't be used.
fn usable(key: &str, checked: Checked) -> CbResult<Arc<StoredDef>> {
    let h = short_hash(key);
    Err(match checked {
        Checked::Ok(o) => return Ok(o),
        Checked::Missing => err("missing", format!("definition {h} is not in the store")),
        Checked::Bad => err("integrity", format!("definition {h} in the store does not hash to its key; refusing to load it")),
        Checked::Deep(why) => err("integrity", format!("definition {h} in the store can't be read: {why}")),
        Checked::Newer(what) => newer(format!("definition {h} {what}")),
    })
}

fn check_one(key: &str, body: Option<&str>) -> Checked {
    let Some(body) = body else { return Checked::Missing };
    let from = read_from(body);
    if let Some(o) = CHECKED.lock().unwrap().get(key, from) {
        return Checked::Ok(o);
    }
    if let Some(o) = read_def(key, body) {
        if let Some(why) = made_later(&o) {
            return Checked::Newer(why);
        }
        let o = Arc::new(o);
        CHECKED.lock().unwrap().put(key, from, &o);
        return Checked::Ok(o);
    }
    if let Some(why) = nested::too_deep(body) {
        return Checked::Deep(why);
    }
    if split_hash(key).is_none() {
        return Checked::Newer("has a kind of hash that".into());
    }
    let form = nested::read(body, |v: Value| v["v"].as_u64()).ok().flatten();
    // Or it is what its key names, but this version left a part out as it read it.
    if form > Some(DEF_FORM.into()) || shadow_core::verify::check_object(&format!("defs/{key}"), body).is_ok() {
        return Checked::Newer("is stored in a form that".into());
    }
    Checked::Bad
}

/// What a definition has that only a newer version of Shadowlang knows.
fn made_later(o: &StoredDef) -> Option<String> {
    let (v, defs) = match o {
        StoredDef::Members { v, members } => (v, members.as_slice()),
        StoredDef::One { v, def } => (v, std::slice::from_ref(def)),
    };
    if *v > DEF_FORM {
        return Some("is stored in a form that".into());
    }
    defs.iter().find_map(unknown_builtin).map(|name| format!("uses `{name}`, which"))
}

/// The definition that `body` holds, if it is the one `key` names.
fn read_def(key: &str, body: &str) -> Option<StoredDef> {
    nested::read(body, |o: StoredDef| hashes_to_key(key, &o).then_some(o)).ok().flatten()
}

/// The namespace that `body` holds, if it is the one with this hash.
fn read_ns(h: &str, body: &str) -> CbResult<NsMap> {
    if split_hash(h).is_none() {
        return Err(newer(format!("namespace {} has a kind of hash that", short_hash(h))));
    }
    let bad = || err("integrity", format!("namespace {} in the store does not hash to its key; refusing to load it", short_hash(h)));
    let s: StoredNs = serde_json::from_str(body).map_err(|_| bad())?;
    if !shadow_core::hash::hashes_to(h, &s.hashed()) {
        return Err(bad());
    }
    if let Some(part) = s.newer.keys().next() {
        return Err(newer(format!("namespace {} keeps `{part}`, which", short_hash(h))));
    }
    Ok(NsMap { names: s.names.into(), friends: s.friends, written: s.written, ..NsMap::default() })
}

/// Below this many definitions, checking on other threads costs more than it saves.
const PARALLEL_CHECK_MIN: usize = 32;

/// Parse and check definitions, in order, spread over the machine's cores.
fn check_all(bodies: Vec<(String, Option<String>)>) -> Vec<(String, Checked)> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(16);
    if bodies.len() < PARALLEL_CHECK_MIN || threads < 2 {
        return bodies
            .into_iter()
            .map(|(k, b)| {
                let c = check_one(&k, b.as_deref());
                (k, c)
            })
            .collect();
    }
    let per = bodies.len().div_ceil(threads);
    let mut chunks: Vec<Vec<(String, Option<String>)>> = Vec::with_capacity(threads);
    let mut it = bodies.into_iter();
    loop {
        let c: Vec<_> = it.by_ref().take(per).collect();
        if c.is_empty() {
            break;
        }
        chunks.push(c);
    }
    std::thread::scope(|s| {
        let handles: Vec<_> = chunks
            .into_iter()
            .map(|c| {
                std::thread::Builder::new()
                    .name("check".into())
                    .stack_size(nested::STACK)
                    .spawn_scoped(s, move || {
                        c.into_iter()
                            .map(|(k, b)| {
                                let checked = check_one(&k, b.as_deref());
                                (k, checked)
                            })
                            .collect::<Vec<_>>()
                    })
                    .expect("starting a checking thread")
            })
            .collect();
        handles.into_iter().flat_map(|h| h.join().expect("checking definitions")).collect()
    })
}

/// The built-in types as definitions: every codebase has them from the start.
static BUILT_IN_TYPES: LazyLock<Vec<(String, Arc<Def>)>> =
    LazyLock::new(|| shadow_lang::core::typedefs_by_key().map(|(h, d)| (h.to_string(), Arc::new(Def::Type(d.clone())))).collect());

/// Those of them that code refers to by a hash, as they are stored.
static STORED_TYPES: LazyLock<Vec<(String, Arc<StoredDef>)>> =
    LazyLock::new(|| shadow_lang::core::pairs().map(|(h, d)| (h.to_string(), Arc::new(StoredDef::One { v: 1, def: Def::Type(d.clone()) }))).collect());

/// Those that these objects refer to and don't bring. Every codebase knows them, so nothing else
/// finds out that a store has yet to get them.
fn types_for(objects: &[(String, String)]) -> Vec<(String, String)> {
    let written_now = |h: &str| split_hash(h).is_some_and(|(v, _)| v.name == current_version());
    let mut out = vec![];
    for (h, d) in STORED_TYPES.iter().filter(|(h, _)| written_now(h)) {
        let key = format!("defs/{h}");
        if objects.iter().any(|(k, json)| k.starts_with("defs/") && json.contains(h)) && objects.iter().all(|(k, _)| *k != key) {
            out.push((key, serde_json::to_string(d).expect("def json")));
        }
    }
    out
}

/// How much of the namespaces that codebases read or made last is held for all of them, in bytes.
/// Parsed, one takes about twice as much as its text. Each version of a project has its own, with
/// all of the project's names.
const NAMESPACES_BYTES: usize = 32 << 20;

static NAMESPACES: LazyLock<Shared<NsMap>> = LazyLock::new(|| Shared::new(NAMESPACES_BYTES));

/// How much of what codebases worked out last ([`Codebase::known`]) is held for all of them, in
/// bytes.
const WORKED_OUT_BYTES: usize = 32 << 20;

static WORKED_OUT: LazyLock<Shared<Arc<dyn Any + Send + Sync>>> = LazyLock::new(|| Shared::new(WORKED_OUT_BYTES));

pub struct Codebase {
    pub store: Arc<dyn ObjectStore>,
    /// What the process holds for all codebases, to look for things before the store is asked.
    shelves: Vec<Arc<Shelf>>,
    defs: HashMap<String, Arc<Def>>,
    /// Stored objects by key, as read or written, for bundles.
    stored: HashMap<String, Arc<StoredDef>>,
    namespaces: Share<NsMap>,
    worked_out: Share<Arc<dyn Any + Send + Sync>>,
    /// Content-addressed writes not sent yet.
    unsent: Vec<(String, String)>,
    /// The library that the branch being edited is (`shadow lib name`): its tables are made under
    /// that name.
    library: Option<String>,
    /// Doc objects and doc maps by key, as read or written.
    doc_cache: HashMap<String, Value>,
    /// Library doc maps by release hash (None: the release has no docs).
    lib_docs: HashMap<String, Option<Arc<docs::DocMap>>>,
    /// Kinds and direct dependencies of definitions not necessarily loaded (see `index`).
    info: HashMap<String, Arc<index::Info>>,
    /// Where namespace indexes are kept; None: every edit loads its whole namespace.
    index_dir: Option<PathBuf>,
    /// Loaded definitions whose types are all loaded too (`load_shallow`).
    typed: HashSet<String>,
    /// Loaded definitions whose whole closure is loaded too (`preload`). Nothing is ever
    /// unloaded, so what is here needs no second look.
    whole: HashSet<String>,
    /// Definitions that an error would say more of, had they been loaded.
    unread: Mutex<IndexSet<String>>,
    /// What holds pins against their releases.
    check_pins: Option<CheckPins>,
    /// The time that changes are made at. Clocks differ, and one can give two changes the same
    /// time, so nothing but the order of independent changes goes by it.
    pub clock: fn() -> String,
}

impl Codebase {
    pub fn new(store: Arc<dyn ObjectStore>) -> Codebase {
        let mut cb = Codebase {
            store,
            shelves: Vec::new(),
            defs: HashMap::new(),
            stored: HashMap::new(),
            namespaces: Share::of(&NAMESPACES),
            worked_out: Share::of(&WORKED_OUT),
            unsent: Vec::new(),
            library: None,
            doc_cache: HashMap::new(),
            lib_docs: HashMap::new(),
            info: HashMap::new(),
            index_dir: None,
            typed: HashSet::new(),
            whole: HashSet::new(),
            unread: Mutex::default(),
            check_pins: None,
            clock: edit::iso_now,
        };
        cb.defs.extend(BUILT_IN_TYPES.iter().cloned());
        cb.stored.extend(STORED_TYPES.iter().cloned());
        cb
    }

    /// What was worked out before as the answer to `key`, if it is still in memory. A key says all
    /// that the answer depends on, by hash, so it is never out of date.
    pub fn known<T: Send + Sync + 'static>(&self, key: &str) -> Option<Arc<T>> {
        self.worked_out.get(key)?.downcast().ok()
    }

    /// Have [`Codebase::known`] find this, while there is room. `bytes`: about how much it takes.
    pub fn remember<T: Send + Sync + 'static>(&self, key: &str, it: Arc<T>, bytes: usize) {
        self.worked_out.put(key, it, key.len() + bytes);
    }

    // ---------- storage ----------

    pub async fn init(&mut self) -> CbResult<()> {
        let h = self.put_ns(&NsMap::new());
        self.flush().await?;
        let ptr = BranchPtr { v: 1, ns: h, head: None, seq: 0 };
        self.store.put_if_match("refs/ns/main", &serde_json::to_string(&ptr).unwrap(), None).await.map_err(store_err)?;
        Ok(())
    }

    /// A loaded definition. Panics if it was not preloaded (an internal error).
    pub fn def(&self, h: &str) -> Arc<Def> {
        match self.defs.get(h) {
            Some(d) => d.clone(),
            None => panic!("internal: {h} not preloaded"),
        }
    }

    pub fn try_def(&self, h: &str) -> Option<Arc<Def>> {
        self.defs.get(h).cloned()
    }

    pub(crate) fn term(&self, h: &str) -> Option<Arc<TermDef>> {
        self.defs.get(h)?.as_term().cloned()
    }

    pub fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        if let Def::Type(td) = &**self.defs.get(h)? { Some(td.clone()) } else { None }
    }

    /// The function `h`, for what an error says of it. One that isn't loaded is, before the edit
    /// is looked at again (`compute_edit_held`).
    pub(crate) fn term_for_error(&self, h: &str) -> Option<Arc<TermDef>> {
        let d = self.defs.get(h);
        if d.is_none()
            && let Ok(mut unread) = self.unread.lock()
        {
            unread.insert(h.to_string());
        }
        d?.as_term().cloned()
    }

    /// The stored object behind a storage key, as read or written here.
    pub fn stored_object(&self, key: &str) -> Option<&StoredDef> {
        self.stored.get(key).map(|o| &**o)
    }

    /// Keep a stored object read from somewhere other than `defs/` (a bundle), if it hashes to its key.
    pub fn accept_stored(&mut self, key: &str, o: StoredDef) -> bool {
        self.accept(key, o)
    }

    /// Every loaded definition, shared: a frozen view for evaluation that never touches the store.
    pub fn defs_snapshot(&self) -> HashMap<String, Arc<Def>> {
        self.defs.clone()
    }

    /// How many definitions this codebase holds in memory.
    pub fn cached(&self) -> usize {
        self.defs.len()
    }

    pub fn is_loaded(&self, h: &str) -> bool {
        self.defs.contains_key(h)
    }

    /// Keep a stored definition if it hashes to `key`, and this version has all it uses. Returns
    /// false (and keeps nothing) if not.
    fn accept(&mut self, key: &str, o: StoredDef) -> bool {
        if !hashes_to_key(key, &o) || made_later(&o).is_some() {
            return false;
        }
        self.keep(key, Arc::new(o));
        true
    }

    /// Keep a stored definition already checked against its key.
    fn keep(&mut self, key: &str, o: Arc<StoredDef>) {
        match &*o {
            StoredDef::Members { members, .. } => {
                for (i, m) in members.iter().enumerate() {
                    self.defs.insert(format!("{key}.{i}"), Arc::new(m.clone()));
                }
            }
            StoredDef::One { def, .. } => _ = self.defs.insert(key.to_string(), Arc::new(def.clone())),
        }
        self.stored.insert(key.to_string(), o);
    }

    /// Read these storage keys (not loaded yet) from the store, a few at a time, then parse and
    /// check them against their keys on every core (most of loading a large namespace).
    async fn fetch(&mut self, mut keys: Vec<String>) -> CbResult<()> {
        keys.retain(|k| match self.on_shelf(|s| s.defs.get(k)).cloned() {
            Some(o) => {
                self.keep(k, o);
                false
            }
            None => true,
        });
        let store_keys: Vec<String> = keys.iter().map(|k| format!("defs/{k}")).collect();
        let mut bodies: Vec<(String, Option<String>)> = Vec::with_capacity(keys.len());
        for (k, r) in keys.into_iter().zip(self.store.get_bodies(&store_keys).await) {
            bodies.push((k, r.map_err(store_err)?));
        }
        for (k, mut checked) in check_all(bodies) {
            // A local cached copy that fails its check is dropped and read again from the store.
            let key = format!("defs/{k}");
            if matches!(checked, Checked::Bad) && self.store.evict(&key) {
                checked = match check_one(&k, self.store.get_body(&key).await.map_err(store_err)?.as_deref()) {
                    Checked::Missing => Checked::Bad,
                    c => c,
                };
            }
            self.keep(&k, usable(&k, checked)?);
        }
        Ok(())
    }

    pub async fn get_def(&mut self, h: &str) -> CbResult<Arc<Def>> {
        if let Some(d) = self.defs.get(h) {
            return Ok(d.clone());
        }
        self.fetch(vec![key_of(h).to_string()]).await?;
        self.defs.get(h).cloned().ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))
    }

    /// Read these definitions together, without the ones they use ([`Codebase::preload`] reads
    /// those too).
    pub async fn load_defs(&mut self, hashes: Vec<String>) -> CbResult<()> {
        let missing: IndexSet<String> = hashes.iter().filter(|h| !self.defs.contains_key(*h)).map(|h| key_of(h).to_string()).collect();
        self.fetch(missing.into_iter().collect()).await
    }

    /// What the function `b` makes of arguments that were meant for `a`.
    pub async fn takes(&mut self, a: &str, b: &str) -> CbResult<Takes> {
        let (a, b) = (self.get_def(a).await?, self.get_def(b).await?);
        let (Def::Fn(a), Def::Fn(b)) = (&*a, &*b) else { return Ok(Takes::Other) };
        let (Type::Fn { params, .. }, Type::Fn { params: others, .. }) = (&a.sig, &b.sig) else { return Ok(Takes::Other) };
        if params != others {
            return Ok(Takes::Other);
        }
        let label = |t: &TermDef, i: usize| t.labels.as_ref().and_then(|l| *l.params.as_ref()?.get(i)?).unwrap_or(Label::Public);
        Ok(if (0..params.len()).all(|i| label(a, i) <= label(b, i)) { Takes::Same } else { Takes::Unlabelled })
    }

    /// Load the transitive dependency closure of these hashes into memory.
    pub async fn preload<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, hashes: I) -> CbResult<()> {
        let new: IndexSet<String> = hashes.into_iter().filter(|h| !self.whole.contains(h.as_ref())).map(|h| h.as_ref().to_string()).collect();
        let reached = self.load_reached(new, true).await?;
        self.whole.extend(reached);
        Ok(())
    }

    /// The storage keys of every definition these hashes reach, loading them as it goes.
    pub async fn storage_closure<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, hashes: I) -> CbResult<IndexSet<String>> {
        let seen = self.load_reached(hashes.into_iter().map(|h| h.as_ref().to_string()).collect(), false).await?;
        Ok(seen.iter().filter(|h| !is_builtin_typedef(h)).map(|h| key_of(h).to_string()).collect())
    }

    /// Every definition that these reach, and themselves: terms, types and tables.
    pub async fn reached<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, hashes: I) -> CbResult<IndexSet<String>> {
        self.load_reached(hashes.into_iter().map(|h| h.as_ref().to_string()).collect(), false).await
    }

    /// Every definition these hashes reach, loading them as it goes; `past` stops at definitions
    /// whose closure is loaded already, and leaves them out.
    async fn load_reached(&mut self, mut wave: IndexSet<String>, past: bool) -> CbResult<IndexSet<String>> {
        let mut seen: IndexSet<String> = IndexSet::new();
        while !wave.is_empty() {
            wave.retain(|h| !seen.contains(h) && !(past && self.whole.contains(h)));
            for h in &wave {
                seen.insert(h.clone());
            }
            let missing: IndexSet<String> = wave.iter().filter(|h| !self.defs.contains_key(h.as_str())).map(|h| key_of(h).to_string()).collect();
            self.fetch(missing.into_iter().collect()).await?;
            let mut next: IndexSet<String> = IndexSet::new();
            for h in &wave {
                let d = self.defs.get(h).cloned().ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))?;
                let (terms, types) = direct_deps(&d);
                next.extend(terms);
                next.extend(types);
                if h.contains('.')
                    && let Some(t) = d.as_term()
                {
                    let comp = key_of(h);
                    walk_expr(&t.body, &mut |e| {
                        if let ExprKind::CRef { i, .. } = &e.k {
                            next.insert(format!("{comp}.{i}"));
                        }
                    });
                }
            }
            wave = next;
        }
        Ok(seen)
    }

    /// Queue a create-only write of a content-addressed object.
    pub(crate) fn put_object(&mut self, key: String, body: String) {
        self.unsent.push((key, body));
    }

    /// Write everything held back.
    pub async fn flush(&mut self) -> CbResult<()> {
        let mut batch = std::mem::take(&mut self.unsent);
        if !batch.is_empty() {
            batch.extend(types_for(&batch));
            self.store.put_many(&batch).await.map_err(store_err)?;
        }
        Ok(())
    }

    pub(crate) fn put_def(&mut self, key: &str, obj: StoredDef) {
        let json = serde_json::to_string(&obj).expect("def json");
        self.put_def_json(key, obj, json);
    }

    fn put_def_json(&mut self, key: &str, obj: StoredDef, json: String) {
        self.put_object(format!("defs/{key}"), json);
        match &obj {
            StoredDef::Members { members, .. } => {
                for (i, m) in members.iter().enumerate() {
                    self.defs.insert(format!("{key}.{i}"), Arc::new(m.clone()));
                }
            }
            StoredDef::One { def, .. } => {
                if !self.defs.contains_key(key) {
                    self.defs.insert(key.to_string(), Arc::new(def.clone()));
                }
            }
        }
        self.stored.entry(key.to_string()).or_insert_with(|| Arc::new(obj));
    }

    /// [`Codebase::put_def`] for a function or test, or a cycle of them, that was just checked.
    /// `name` is refused if what it is stored as could not be read back.
    pub(crate) fn put_term(&mut self, name: &str, key: &str, obj: StoredDef) -> CbResult<()> {
        let json = serde_json::to_string(&obj).expect("def json");
        let levels = nested::nesting(&json);
        if levels > nested::MAX_DEFINITION {
            return Err(err_with(
                "check",
                format!("`{name}` nests {levels} levels deep as it is stored, and at most {} can be read back", nested::MAX_DEFINITION),
                [("name".to_string(), json!(name))].into_iter().collect(),
                DiagParts::default().id("S0109").help(vec![Help::msg("move part of its code into a function of its own")]),
            ));
        }
        self.put_def_json(key, obj, json);
        Ok(())
    }

    /// Store a definition built by the toolchain rather than written in a patch (the chain
    /// definition promote makes for a route behind guards or layers). Returns its hash; the
    /// write goes out with the next `flush`.
    pub fn put_built(&mut self, def: Def) -> String {
        let obj = StoredDef::One { v: 1, def };
        let h = def_key(&obj);
        self.put_def(&h, obj);
        h
    }

    /// Store a library pin. Returns its hash.
    pub fn put_lib(&mut self, d: LibDef) -> String {
        let def = Def::Lib(d.into());
        let h = hash_of(&serde_json::to_value(&def).unwrap());
        self.put_def(&h, StoredDef::One { v: 1, def });
        h
    }

    pub async fn get_ns(&mut self, h: &str) -> CbResult<NsMap> {
        if let Some(ns) = self.namespaces.get(h).or_else(|| self.on_shelf(|s| s.namespaces.get(h)).cloned()) {
            return Ok(ns);
        }
        let key = format!("ns/{h}");
        let body = match self.unsent.iter().find(|(k, _)| *k == key) {
            Some((_, body)) => Some(body.clone()),
            None => self.store.get_body(&key).await.map_err(store_err)?,
        };
        let Some(body) = body else { return Err(err("missing", format!("namespace {} is not in the store", short_hash(h)))) };
        let ns = read_ns(h, &body)?;
        self.namespaces.put(h, ns.clone(), 2 * body.len());
        Ok(ns)
    }

    /// Store a namespace (sorted by name). Returns its hash.
    pub fn put_ns(&mut self, ns: &NsMap) -> String {
        let NsMap { names, mut friends, mut written, .. } = ns.clone();
        let mut names = Arc::unwrap_or_clone(names);
        names.sort_by(|a, _, b, _| utf16_cmp(a, b));
        friends.sort_by(|a, _, b, _| utf16_cmp(a, b));
        written.sort_by(|a, _, b, _| utf16_cmp(a, b));
        // A namespace takes its definitions' hash version (see `version_for`).
        let v = shadow_core::hash::version_for(names.values().map(String::as_str));
        let s = StoredNs { v: 1, names, friends, written, newer: IndexMap::new() };
        let h = shadow_core::hash::try_hash_with(v, &s.hashed()).expect("names always hash");
        let body = serde_json::to_string(&s).unwrap();
        self.namespaces.put(&h, NsMap { names: s.names.into(), friends: s.friends, written: s.written, ..NsMap::default() }, 2 * body.len());
        self.put_object(format!("ns/{h}"), body);
        h
    }

    pub async fn get_branch(&self, name: &str) -> CbResult<Option<(BranchPtr, String)>> {
        let o = self.store.get(&format!("refs/ns/{name}")).await.map_err(store_err)?;
        match o.filter(|o| !gone::is_going(&o.body)) {
            None => Ok(None),
            Some(o) => {
                let unreadable = |e: serde_json::Error| err("integrity", format!("branch '{name}' is unreadable: {e}"));
                let v: Value = serde_json::from_str(&o.body).map_err(unreadable)?;
                ShadowError::check_form(&v, 1, format!("branch '{name}'"))?;
                Ok(Some((serde_json::from_value(v).map_err(unreadable)?, o.etag)))
            }
        }
    }

    pub async fn branches(&self) -> CbResult<Vec<String>> {
        Ok(self.store.list("refs/ns/").await.map_err(store_err)?.into_iter().map(|k| k["refs/ns/".len()..].to_string()).collect())
    }

    /// "main", "sandbox/agent-1", or a namespace hash.
    pub async fn ns_hash_of(&self, r: &str) -> CbResult<String> {
        if shadow_core::hash::has_hash_prefix(r) {
            return Ok(r.to_string());
        }
        match self.get_branch(r).await? {
            Some((p, _)) => Ok(p.ns),
            None => Err(err("missing", format!("no branch named '{r}'"))),
        }
    }

    /// Fork a branch in constant time: a new pointer to the same namespace hash.
    pub async fn fork(&mut self, from: &str, to: &str) -> CbResult<BranchPtr> {
        let Some((src, _)) = self.get_branch(from).await? else { return Err(err("missing", format!("no branch named '{from}'"))) };
        let ptr = BranchPtr { v: 1, ns: src.ns, head: src.head, seq: 0 };
        self.new_branch(to, &ptr).await?;
        self.fork_docs(from, to).await?;
        Ok(ptr)
    }

    pub async fn load_ns(&mut self, names: &NsMap) -> CbResult<()> {
        self.preload(names.values()).await
    }

    /// Load what an [`Env`] of `ns` looks at, other than the code that is checked.
    pub async fn load_for_checks(&mut self, ns: &NsMap) -> CbResult<()> {
        if !self.load_partial(ns, &[]).await? {
            self.load_ns(ns).await?;
        }
        Ok(())
    }

    /// Load what it takes to read these names in `ns`, stored as `ns_hash`: to print them
    /// ([`Codebase::written`]), and to tell which impl a text without a name means.
    pub async fn load_to_read(&mut self, ns_hash: &str, ns: &NsMap, names: &[String]) -> CbResult<()> {
        self.read_index(ns_hash, ns);
        if !self.load_partial(ns, names).await? {
            self.load_ns(ns).await?;
            self.write_index(ns_hash, ns)?;
        }
        Ok(())
    }

    /// Load what it takes to read `name` at `hash`, which an older version of it may have, as `ns`
    /// calls things. That is all of the namespace, unless its index is at hand
    /// ([`Codebase::load_to_read`]).
    pub(crate) async fn load_named(&mut self, ns: &NsMap, name: &str, hash: &str) -> CbResult<()> {
        if !self.load_partial(ns, &[name.to_string()]).await? {
            self.load_ns(ns).await?;
        }
        self.load_shallow([hash]).await
    }

    /// Load what an edit of `ns` needs when the index describes the namespace: every type,
    /// table, library pin and trait impl, the definitions behind `names`, and every type those
    /// use. False, with nothing loaded, when the index does not cover the namespace.
    pub(crate) async fn load_partial(&mut self, ns: &NsMap, names: &[String]) -> CbResult<bool> {
        if !self.covers(ns) {
            return Ok(false);
        }
        let mut want: Vec<String> = ns.values().filter(|h| self.kind_of(h).is_some_and(Kind::always_loaded)).cloned().collect();
        want.extend(names.iter().filter_map(|n| ns.get(n)).cloned());
        self.load_shallow(want).await?;
        Ok(true)
    }

    /// Load these definitions and every type they reach, but not the terms they call.
    pub async fn load_shallow<I: IntoIterator<Item = S>, S: AsRef<str>>(&mut self, hashes: I) -> CbResult<()> {
        let mut wave: IndexSet<String> = hashes.into_iter().map(|h| h.as_ref().to_string()).filter(|h| !self.typed.contains(h)).collect();
        while !wave.is_empty() {
            let missing: IndexSet<String> = wave.iter().filter(|h| !self.defs.contains_key(h.as_str())).map(|h| key_of(h).to_string()).collect();
            self.fetch(missing.into_iter().collect()).await?;
            let mut next: IndexSet<String> = IndexSet::new();
            for h in &wave {
                let d = self.defs.get(h).cloned().ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))?;
                self.typed.insert(h.clone());
                for t in direct_deps(&d).1 {
                    if !self.typed.contains(&t) && !wave.contains(&t) {
                        next.insert(t);
                    }
                }
            }
            wave = next;
        }
        Ok(())
    }

    /// Load what these definitions call directly, by hash or by a name in `ns` (and the types
    /// those use), to check them.
    pub(crate) async fn load_callees<'a, I: IntoIterator<Item = &'a TermDef>>(&mut self, ns: &NsMap, defs: I) -> CbResult<()> {
        let mut want: IndexSet<String> = IndexSet::new();
        for d in defs {
            walk_expr(&d.body, &mut |e| match &e.k {
                ExprKind::Ref { h, .. } => {
                    want.insert(h.clone());
                }
                ExprKind::BRef { name, .. } => want.extend(ns.get(name).cloned()),
                _ => {}
            });
            shadow_lang::core::walk_term_types(d, &mut |t| {
                if let shadow_core::ast::Type::Named { h, .. } = t
                    && !is_builtin_typedef(h)
                {
                    want.insert(h.clone());
                }
            });
        }
        self.load_shallow(&want).await
    }

    /// The signatures of what a definition calls are enough to check most. For some of `pending`
    /// and `also`, the checker follows the code into whatever it calls (`check_goes_on`). Load
    /// all of what these reach. What they call directly is loaded already.
    pub(crate) async fn load_reached_by(&mut self, ns: &NsMap, pending: &Pending, tables: &PendingTables, base: &EnvBase, also: &[&TermDef]) -> CbResult<()> {
        let env = Env::with_base(self, ns, pending, tables, base);
        let checked = pending.values().filter(|p| !p.test).map(|p| &*p.d).chain(also.iter().copied());
        let mut due: Vec<&TermDef> = checked.filter(|d| check_goes_on(d, &env)).collect();
        let (mut seen, mut want): (HashSet<&str>, IndexSet<String>) = Default::default();
        // The checker picks impls too, by type, which no name here says: the check goes on into
        // those it picked for a definition that another one of `pending` calls, and what a type's
        // own impl gives out counts where a value is answered or written as JSON.
        if !due.is_empty() {
            due.extend(pending.values().map(|p| &*p.d).filter(|d| d.impl_.is_some()));
            want.extend(base.impls().iter().filter(|(n, _)| !pending.contains_key(n)).map(|(_, h)| h.clone()));
        }
        while let Some(d) = due.pop() {
            walk_expr(&d.body, &mut |e| match &e.k {
                ExprKind::Ref { h, .. } => {
                    want.insert(h.clone());
                }
                ExprKind::BRef { name, .. } => match pending.get_key_value(name) {
                    Some((name, p)) if seen.insert(name) => due.push(&p.d),
                    Some(_) => {}
                    None => want.extend(ns.get(name).cloned()),
                },
                _ => {}
            });
        }
        self.preload(want).await
    }

    /// A stored definition by full hash or unique prefix (`#3fa2b1c0de` or `sh2_3fa2…`).
    /// A `#` prefix looks in every hash version the store may hold.
    pub async fn hash_by_prefix(&mut self, r: &str) -> CbResult<String> {
        let prefixes: Vec<String> = match r.strip_prefix('#') {
            Some(p) => {
                shadow_core::hash::VERSIONS.iter().filter(|v| v.status != shadow_core::hash::Status::Refused).map(|v| format!("{}_{p}", v.name)).collect()
            }
            None => vec![r.to_string()],
        };
        let mut keys: Vec<String> = Vec::new();
        for prefix in &prefixes {
            keys.extend(self.store.list(&format!("defs/{prefix}")).await.map_err(store_err)?.into_iter().map(|k| k["defs/".len()..].to_string()));
        }
        // Several versions of one definition (before and after `shadow store rehash`) are one.
        if keys.len() > 1 {
            let mut current = Vec::new();
            for k in &keys {
                match rehash::moved_to(self.store.as_ref(), k).await? {
                    Some(n) if keys.contains(&n) => {}
                    _ => current.push(k.clone()),
                }
            }
            keys = current;
        }
        if keys.len() != 1 {
            return Err(err(
                "missing",
                if keys.is_empty() { format!("no stored definition {r}") } else { format!("{r} matches {} definitions; give more of the hash", keys.len()) },
            ));
        }
        self.get_def(&keys[0]).await?;
        Ok(keys[0].clone())
    }

    pub async fn get_patch(&self, h: &str) -> CbResult<PatchObj> {
        let body = self.store.get_body(&format!("patches/{h}")).await.map_err(store_err)?;
        let Some(body) = body else { return Err(err("missing", format!("patch {} not found", short_hash(h)))) };
        let v: serde_json::Value = serde_json::from_str(&body).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(h))))?;
        if !shadow_core::hash::hashes_to(h, &v) {
            return Err(err("integrity", format!("patch {} in the store does not hash to its key; refusing to read it", short_hash(h))));
        }
        ShadowError::check_form(&v, 1, format!("patch {}", short_hash(h)))?;
        serde_json::from_value(v).map_err(|e| err("integrity", format!("patch {} is unreadable: {e}", short_hash(h))))
    }

    /// Names for printing: the first name of each hash in the namespace.
    pub fn names<'a>(&'a self, ns: &NsMap) -> NsNames<'a> {
        NsNames::new(self, ns, &[])
    }
}

/// The alias of the library a name belongs to: the alias itself (`std`) or a name mounted
/// under it (`std.List.take`). None for the codebase's own names.
pub fn lib_alias_of(ns: &NsMap, name: &str, cb: &Codebase) -> Option<String> {
    let parts: Vec<&str> = name.split('.').collect();
    for i in 1..=parts.len() {
        let alias = parts[..i].join(".");
        let Some(h) = ns.get(&alias) else { continue };
        if let Some(d) = cb.try_def(h)
            && matches!(*d, Def::Lib(_))
        {
            return Some(alias);
        }
    }
    None
}

/// The libraries a namespace pins: alias -> its lib definition. Definitions must be loaded.
pub fn libs_of(ns: &NsMap, cb: &Codebase) -> IndexMap<String, Arc<LibDef>> {
    let mut out = IndexMap::new();
    for (n, h) in ns {
        if n.contains('.') || !cb.is_lib_hash(h) {
            continue;
        }
        if let Def::Lib(l) = &*cb.def(h) {
            out.insert(n.clone(), l.clone());
        }
    }
    out
}
