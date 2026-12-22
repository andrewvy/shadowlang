//! Libraries: signed releases pinned by hash, the
//! standard library built from the toolchain's own source, and verification of
//! everything a release brings in.

use indexmap::IndexMap;
use regex::Regex;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest, EditResult, LibChange, NsMap};
use shadow_core::ast::{Def, ExprKind, LibDef};
use shadow_core::error::ShadowError;
use shadow_core::hash::{canonical, hash_of, short_hash};
use shadow_core::strip::strip_names;
use shadow_deploy::sigs::{self, parse_public};
use shadow_deploy::trust::signed_bytes;
use shadow_deploy::trust::{Signature, parse_signature};
use shadow_lang::core::{direct_deps, grant_covers, granted_effects, library_table, map_expr, table_eff, table_library, walk_expr};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

pub mod blessed;
pub mod manage;
pub mod shared;
pub use manage::*;
pub use shared::*;

pub const NS_RELEASE: &str = "shadowlang-release";
pub const NS_HANDOFF: &str = "shadowlang-handoff";
pub const STD_NAME: &str = "shadowlang/std";
pub const STD_ALIAS: &str = "std";

pub type Error = Box<ShadowError>;
pub type Result<T> = std::result::Result<T, Error>;

pub fn lib_error(id: &str, message: impl Into<String>, help: &[&str], notes: &[&str]) -> Error {
    let mut e = ShadowError::simple("lib", message);
    e.id = Some(id.into());
    for h in help {
        e.help.push(shadow_core::error::Help::msg(*h));
    }
    for n in notes {
        e.notes.push(n.to_string());
    }
    Box::new(e)
}

fn store_err(e: impl std::fmt::Display) -> Error {
    Box::new(ShadowError::simple("store", e.to_string()))
}

fn re(p: &str) -> Regex {
    Regex::new(p).unwrap()
}

pub fn check_lib_name(name: &str) -> Result<()> {
    if !re(r"^[a-z0-9][a-z0-9-]*/[a-z0-9][a-z0-9-]*$").is_match(name) {
        return Err(lib_error("S0801", format!("`{name}` is not a library name"), &["library names are owner/name in lowercase, such as `acme/text`"], &[]));
    }
    Ok(())
}

pub fn check_alias(a: &str) -> Result<()> {
    if !re(r"^[a-z][A-Za-z0-9_]*$").is_match(a) {
        return Err(lib_error("S0801", format!("`{a}` cannot be an alias"), &["an alias is one lowercase word, such as `text`; pass `--as <alias>`"], &[]));
    }
    Ok(())
}

pub fn default_alias(name: &str) -> String {
    shadow_codebase::lib_alias(name)
}

pub fn is_internal(name: &str) -> bool {
    name.split('.').any(|p| p == "internal")
}

/// A release record, kept as the JSON it was read as so its hash is exact.
#[derive(Clone, Debug)]
pub struct Release(pub Value);

impl Release {
    pub fn hash(&self) -> String {
        hash_of(&self.0)
    }
    pub fn name(&self) -> &str {
        self.0["name"].as_str().unwrap_or_default()
    }
    pub fn version(&self) -> &str {
        self.0["version"].as_str().unwrap_or_default()
    }
    pub fn ns(&self) -> &str {
        self.0["ns"].as_str().unwrap_or_default()
    }
    pub fn exports(&self) -> BTreeMap<String, String> {
        self.0["exports"].as_object().map(|o| o.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string())).collect()).unwrap_or_default()
    }
    /// alias -> (name, version, release)
    pub fn deps(&self) -> BTreeMap<String, (String, String, String)> {
        self.0["deps"]
            .as_object()
            .map(|o| {
                o.iter()
                    .map(|(k, d)| {
                        (
                            k.clone(),
                            (
                                d["name"].as_str().unwrap_or_default().into(),
                                d["version"].as_str().unwrap_or_default().into(),
                                d["release"].as_str().unwrap_or_default().into(),
                            ),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
    pub fn is_toolchain(&self) -> bool {
        self.0["publisher"].get("toolchain").is_some()
    }
    pub fn publisher(&self) -> String {
        if self.is_toolchain() { "toolchain".into() } else { self.0["publisher"]["keyId"].as_str().unwrap_or_default().into() }
    }
    /// What the library is for, in a line: its README's first paragraph when it was published.
    pub fn summary(&self) -> &str {
        self.0["summary"].as_str().unwrap_or_default()
    }
    /// The release notes' doc hash, when the publisher wrote some.
    pub fn notes(&self) -> Option<&str> {
        self.0["notes"].as_str()
    }
}

/// Is the release signed by the key it names (or built by the toolchain, unsigned)? Ok(human) if so.
pub fn check_release_signature(signed: &Value) -> std::result::Result<bool, String> {
    let r = &signed["release"];
    if r["v"] != json!(1) || !r["name"].is_string() || !r["version"].is_string() {
        return Err("not a release record".into());
    }
    let sig = signed.get("sig").filter(|s| !s.is_null());
    if r["publisher"].get("toolchain").is_some() {
        return if sig.is_some() { Err("a toolchain release carries no signature".into()) } else { Ok(false) };
    }
    let Some(sig) = sig else { return Err("the release is not signed".into()) };
    let sig = parse_signature(sig).map_err(|e| format!("the release signature does not parse: {e}"))?;
    if matches!(sig, Signature::Webauthn { .. }) {
        return Err("a release is signed by a publisher's key, not a passkey".into());
    }
    let pubk = parse_public(r["publisher"]["publicKey"].as_str().unwrap_or_default()).map_err(|e| format!("the publisher key does not parse: {e}"))?;
    let key_id = r["publisher"]["keyId"].as_str().unwrap_or_default();
    if pubk.key_id != key_id || sig.key_id() != pubk.key_id {
        return Err("the release names a different key than the one that signed it".into());
    }
    let c = sigs::verify(&pubk, &sig, &signed_bytes(r), NS_RELEASE).map_err(|e| format!("the signature does not verify: {e}"))?;
    if let Some(h) = r.get("handoff") {
        check_handoff(r["name"].as_str().unwrap_or_default(), key_id, h)?;
    }
    Ok(pubk.hardware && c.present)
}

pub fn check_handoff(name: &str, to: &str, handoff: &Value) -> std::result::Result<(), String> {
    let from = &handoff["from"];
    let pubk = parse_public(from["publicKey"].as_str().unwrap_or_default()).map_err(|e| format!("the handoff key does not parse: {e}"))?;
    let sig = parse_signature(&handoff["sig"]).map_err(|e| format!("the handoff signature does not parse: {e}"))?;
    if from["keyId"].as_str() != Some(pubk.key_id.as_str()) || sig.key_id() != pubk.key_id || matches!(sig, Signature::Webauthn { .. }) {
        return Err("the handoff names a different key than the one that signed it".into());
    }
    sigs::verify(&pubk, &sig, &signed_bytes(&json!({ "name": name, "to": to })), NS_HANDOFF)
        .map(|_| ())
        .map_err(|e| format!("the handoff signature does not verify: {e}"))
}

fn key_of(h: &str) -> &str {
    match h.rfind('.') {
        Some(i) => &h[..i],
        None => h,
    }
}

/// Every definition these roots reach, by hash (cycle members as `<key>.<i>`).
pub async fn closure_of(cb: &mut Codebase, roots: &[String]) -> Result<BTreeSet<String>> {
    cb.preload(roots.iter()).await?;
    let mut seen = BTreeSet::new();
    let mut todo: Vec<String> = roots.to_vec();
    while let Some(h) = todo.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let Some(d) = cb.try_def(&h) else { continue };
        let (terms, types) = direct_deps(&d);
        todo.extend(terms);
        todo.extend(types);
        if h.contains('.')
            && let Some(t) = d.as_term()
        {
            let comp = key_of(&h).to_string();
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::CRef { i, .. } = &e.k {
                    todo.push(format!("{comp}.{i}"));
                }
            });
        }
    }
    Ok(seen)
}

pub async fn load_release(store: &dyn ObjectStore, h: &str) -> Result<Value> {
    let Some(o) = store.get(&format!("releases/{h}")).await.map_err(store_err)? else {
        return Err(lib_error("S0906", format!("release {} is not in the store", short_hash(h)), &[], &[]));
    };
    let v: Value = serde_json::from_str(&o.body).map_err(|_| lib_error("S0902", format!("release {} is not a release record", short_hash(h)), &[], &[]))?;
    if !shadow_core::hash::hashes_to(h, &v["release"]) {
        return Err(lib_error(
            "S0902",
            format!("release {} does not hash to its key; refusing it", short_hash(h)),
            &[],
            &["someone changed the record after it was published"],
        ));
    }
    Ok(v)
}

/// A release and the ones before it that are in the store, newest first: (version, release
/// hash, exports by name). `complete` when the walk reached the library's first release.
pub struct Chain {
    pub releases: Vec<(String, String, serde_json::Map<String, Value>)>,
    pub complete: bool,
}

pub async fn release_chain(store: &dyn ObjectStore, from: &str, max: usize) -> Chain {
    let mut releases = vec![];
    let mut at = Some(from.to_string());
    while let Some(h) = at.take() {
        if releases.len() >= max {
            return Chain { releases, complete: false };
        }
        let Ok(v) = load_release(store, &h).await else { return Chain { releases, complete: false } };
        let r = &v["release"];
        let exports = r["exports"].as_object().cloned().unwrap_or_default();
        releases.push((r["version"].as_str().unwrap_or_default().to_string(), h, exports));
        at = r["previous"].as_str().map(str::to_string);
    }
    Chain { releases, complete: true }
}

impl Chain {
    /// The first version that had `export`, when the chain goes back to the start.
    pub fn since(&self, export: &str) -> Option<String> {
        if !self.complete {
            return None;
        }
        self.releases.iter().rev().find(|r| r.2.contains_key(export)).map(|r| r.0.clone())
    }
    /// Versions where `export` got a new definition (a changed signature, effects or body).
    pub fn changed_in(&self, export: &str) -> Vec<String> {
        let mut out = vec![];
        for w in self.releases.windows(2) {
            let (new, old) = (&w[0], &w[1]);
            if let (Some(a), Some(b)) = (new.2.get(export), old.2.get(export))
                && a != b
            {
                out.push(new.0.clone());
            }
        }
        out
    }
}

/// The store keys a release needs: its record, namespace, definitions, and the same for its
/// dependencies. `cb` reads the store the release is in; it is shared down the dependencies, so a
/// definition that a library and its dependency both reach is read and checked once.
fn release_objects<'a>(cb: &'a mut Codebase, h: String, out: &'a mut BTreeSet<String>) -> futures_lite::BoxFut<'a, Result<()>> {
    Box::pin(async move {
        if !out.insert(format!("releases/{h}")) {
            return Ok(());
        }
        let signed = load_release(cb.store.as_ref(), &h).await?;
        let r = Release(signed["release"].clone());
        out.insert(format!("ns/{}", r.ns()));
        let ns = cb.get_ns(r.ns()).await?;
        let roots: Vec<String> = ns.values().cloned().collect();
        let mut defs = closure_of(cb, &roots).await?;
        if let Some(n) = r.notes() {
            out.insert(format!("docs/{n}"));
            let o = cb.get_doc(n).await?;
            let examples: Vec<String> = o.part.examples.iter().filter_map(|e| e.def.clone()).collect();
            defs.extend(closure_of(cb, &examples).await?);
        }
        if let Some(d) = r.0["docs"].as_str() {
            let (objects, examples) = cb.doc_objects(d).await?;
            out.extend(objects.into_iter().map(|(k, _)| k));
            defs.extend(closure_of(cb, &examples).await?);
        }
        for x in defs {
            if x == "Result" || x == "Ordering" || shadow_lang::core::is_builtin_typedef(&x) {
                continue;
            }
            out.insert(format!("defs/{}", key_of(&x)));
        }
        for (_, (_, _, rel)) in r.deps() {
            release_objects(cb, rel, out).await?;
        }
        Ok(())
    })
}

mod futures_lite {
    pub type BoxFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;
    pub type LocalFut<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + 'a>>;
}

/// Bring a release (and everything it needs) from a registry into a codebase's store.
pub async fn fetch_release(from: Arc<dyn ObjectStore>, into: &dyn ObjectStore, h: &str) -> Result<()> {
    fetch_release_with(&mut Codebase::new(from), into, h).await
}

/// fetch_release from the store `cb` reads, using what `cb` has loaded already (a codebase
/// publishing its own branch has loaded most of what the release needs).
pub async fn fetch_release_with(cb: &mut Codebase, into: &dyn ObjectStore, h: &str) -> Result<()> {
    let items = objects_of_release(cb, h).await?;
    put_objects(into, &items).await
}

/// A release's store objects (see release_objects), as (key, body).
async fn objects_of_release(cb: &mut Codebase, h: &str) -> Result<Vec<(String, String)>> {
    let mut keys = BTreeSet::new();
    release_objects(cb, h.to_string(), &mut keys).await?;
    let from = cb.store.clone();
    let mut items = Vec::new();
    for k in keys {
        let Some(o) = from.get(&k).await.map_err(store_err)? else {
            return Err(lib_error("S0906", format!("the registry is missing {k}"), &[], &["a release must ship every object it points at"]));
        };
        items.push((k, o.body));
    }
    Ok(items)
}

async fn put_objects(into: &dyn ObjectStore, items: &[(String, String)]) -> Result<()> {
    // A store across a network takes create-only writes in batches.
    if !items.is_empty() {
        into.put_many(items).await.map_err(store_err)?;
    }
    Ok(())
}

// ---------- the standard library ----------

/// The standard library's source, in this crate's std/ folder. The file names are the edits'
/// intents and the order is the edits' order: both go into its hashes, so neither may change
/// without a new release of std.
pub const STD_SOURCES: &[(&str, &str)] = &[
    ("01-basics.shd", include_str!("../std/01-basics.shd")),
    ("02-list.shd", include_str!("../std/02-list.shd")),
    ("03-text.shd", include_str!("../std/03-text.shd")),
    ("04-map.shd", include_str!("../std/04-map.shd")),
    ("05-validate.shd", include_str!("../std/05-validate.shd")),
    ("06-url.shd", include_str!("../std/06-url.shd")),
    ("07-dec.shd", include_str!("../std/07-dec.shd")),
    ("08-time.shd", include_str!("../std/08-time.shd")),
    ("09-bytes.shd", include_str!("../std/09-bytes.shd")),
    ("10-cbor.shd", include_str!("../std/10-cbor.shd")),
    ("11-crypto.shd", include_str!("../std/11-crypto.shd")),
    ("12-password.shd", include_str!("../std/12-password.shd")),
];

/// Releases of std that earlier toolchains shipped, by hash (sh1 and sh2 builds): a codebase that
/// pinned one still verifies, and `shadow lib upgrade std` moves it to this toolchain's std. Their
/// source is not shipped: the hash names the release record, which names its namespace and every
/// export by hash, and the pinned definitions are in the codebase's own store. corpus/std/0.1.0
/// keeps the source of the first for the test that these hashes are what it builds to, and
/// corpus/projects/ a project saved with a later one.
pub const KNOWN_STD: &[(&str, &str)] = &[
    ("0.1.0", "sh1_2d5344ed9b237f5fd8f3c1a208e209b6"),
    ("0.1.0", "sh2_cc29b45cf1b409c062d3d83791ffc289434decd034f5a731f48ecda6bf83948c"),
    // 0.2.0 had std.Text.chars and std.Bytes.readUint, which 0.3.0 left to the builtins.
    ("0.2.0", "sh1_21443da1dba0c12a91f96a813ddf1ff0"),
    ("0.2.0", "sh2_e34b798a3957e826c5fbc99c5abbbd179df2b173fb7120799759a3dc8e2211f1"),
    // 0.3.0's opaque types had no JSON of their own: `Json.from` wrote what is inside them.
    ("0.3.0", "sh1_4aa4eb33931224d34b01bd43fa01d491"),
    ("0.3.0", "sh2_8573199606bbf0762f2faec3a89a82f24db5e8068c6f199d8dbcf76d6dcfcbe4"),
    // 0.4.0's opaque types had no `Eq` of their own: `==` compared what is inside them.
    ("0.4.0", "sh1_4ba976bfd648ee7652bd592caa6ffd0b"),
    ("0.4.0", "sh2_6c2b64bcc119ed90226af9e38af75c612bee5e880eb255035bfb83b1f7b21353"),
    ("0.5.0", "sh1_8b50fc31377d57d2664cef69d98386b6"),
    ("0.5.0", "sh2_2eb57874d4dc07003ce24c9ae156d5b99895012ed5a183a2db7a34ae07ba1d8e"),
];

/// The standard library's version, which is the toolchain's version. It is part of std's release
/// record, so changing it changes std's release hash.
pub const STD_VERSION: &str = "0.6.0";

/// The toolchain's version, which is the standard library's version.
pub fn std_version() -> String {
    STD_VERSION.to_string()
}

pub struct StdRelease {
    pub hash: String,
    pub release: Release,
    pub store: Arc<dyn ObjectStore>,
    /// The source it was built from, for building its docs when something reads them.
    sources: Vec<(String, String)>,
    docs: tokio::sync::OnceCell<Arc<StdDocs>>,
    /// The store objects a codebase needs to pin it (what fetch_release copies).
    objects: tokio::sync::OnceCell<Arc<Vec<(String, String)>>>,
}

/// std's docs, built from the same source as its code. They are not in the release record
/// (so std's hash stays what stores pin): the toolchain vouches for them, as for the code.
pub struct StdDocs {
    /// The doc map's hash.
    pub map: String,
    pub objects: Vec<(String, Value)>,
    /// The definitions the doc examples were stored as, as (key, stored JSON).
    pub defs: Vec<(String, String)>,
}

impl StdRelease {
    /// Copy this std into a codebase's store, so a branch can pin it.
    pub async fn fetch_into(&self, into: &dyn ObjectStore) -> Result<()> {
        put_objects(into, &self.objects().await?).await
    }

    async fn objects(&self) -> Result<Arc<Vec<(String, String)>>> {
        self.objects.get_or_try_init(|| async { objects_of_release(&mut Codebase::new(self.store.clone()), &self.hash).await.map(Arc::new) }).await.cloned()
    }

    /// std's docs, built (and their examples checked) the first time they are asked for.
    pub async fn docs(&self) -> Result<Arc<StdDocs>> {
        self.docs
            .get_or_try_init(|| async {
                let sources = self.sources.clone();
                let ns = self.release.ns().to_string();
                on_big_stack("std-docs", move || build_std_docs(sources, ns)).await.map(Arc::new)
            })
            .await
            .cloned()
    }
}

/// Run a build on a thread of its own with room on its stack: building std runs the checker
/// over all of it (and over every doc example), and callers may be on small-stack threads (a
/// server's evaluation threads).
async fn on_big_stack<T: Send + 'static, F: std::future::Future<Output = Result<T>>>(name: &str, f: impl FnOnce() -> F + Send + 'static) -> Result<T> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(256 << 20)
        .spawn(move || {
            let r = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(rt) => rt.block_on(f()),
                Err(e) => Err(lib_error("S0906", format!("no runtime to build std: {e}"), &[], &[])),
            };
            let _ = tx.send(r);
        })
        .map_err(|e| lib_error("S0906", format!("no thread to build std: {e}"), &[], &[]))?;
    rx.await.map_err(|_| lib_error("S0906", "building std stopped part way", &[], &[]))?
}

async fn build_std_docs(sources: Vec<(String, String)>, ns: String) -> Result<StdDocs> {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await?;
    for (file, text) in &sources {
        let req = EditRequest {
            source: Some(text.clone()),
            author: "toolchain".into(),
            intent: file.clone(),
            lists_in_types: STD_LISTS_IN_TYPES,
            ..Default::default()
        };
        cb.edit("main", &req).await?;
    }
    let built = cb.get_ns(&cb.ns_hash_of("main").await?).await?;
    if cb.put_ns(&built.for_release()) != ns {
        return Err(lib_error("S0902", "std's docs were built from other code than std", &[], &[]));
    }
    let map = cb.docs_ptr("main").await?.map(|(p, _)| p.map).unwrap_or_else(|| cb.put_doc_map(&Default::default()));
    cb.flush().await?;
    let (objects, examples) = cb.doc_objects(&map).await?;
    let mut defs = vec![];
    for x in closure_of(&mut cb, &examples).await? {
        if x == "Result" || x == "Ordering" || shadow_lang::core::is_builtin_typedef(&x) {
            continue;
        }
        let k = format!("defs/{}", key_of(&x));
        if let Some(o) = store.get(&k).await.map_err(store_err)? {
            defs.push((k, o.body));
        }
    }
    Ok(StdDocs { map, objects, defs })
}

/// The releases of std so far say who may look inside an opaque type in the type itself. So a type
/// whose list changes is another type, and rows that hold one have to migrate: leave the lists as
/// they are, and write what is new by way of the functions on them.
const STD_LISTS_IN_TYPES: bool = true;

static STD: OnceLock<tokio::sync::OnceCell<Arc<StdRelease>>> = OnceLock::new();

/// Build one release of std from its source files.
pub async fn build_std(sources: &[(&str, &str)], version: &str) -> Result<Arc<StdRelease>> {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await?;
    for (file, text) in sources {
        let req = EditRequest {
            source: Some((*text).into()),
            author: "toolchain".into(),
            intent: (*file).into(),
            skip_docs: true,
            lists_in_types: STD_LISTS_IN_TYPES,
            ..Default::default()
        };
        cb.edit("main", &req).await?;
    }
    let ns = cb.get_ns(&cb.ns_hash_of("main").await?).await?.for_release();
    let ns_hash = cb.put_ns(&ns);
    cb.flush().await?;
    cb.load_ns(&ns).await?;
    // std's own source marks its exports with `pub`; the sources of older releases predate it.
    let public = cb.doc_map("main").await?.public;
    let exports = exports_of(&cb, &ns, (!public.is_empty()).then_some(&public))?;
    let release = json!({ "v": 1, "name": STD_NAME, "version": version, "ns": ns_hash, "exports": exports, "deps": {}, "previous": null, "publisher": { "toolchain": format!("shadowlang {version}") } });
    let release = Release(release);
    let hash = release.hash();
    store.put_if_absent(&format!("releases/{hash}"), &json!({ "release": release.0 }).to_string()).await.map_err(store_err)?;
    let sources = sources.iter().map(|(f, t)| (f.to_string(), t.to_string())).collect();
    Ok(Arc::new(StdRelease { hash, release, store, sources, docs: Default::default(), objects: Default::default() }))
}

/// Build the standard library from the source shipped with this toolchain. Hashes are
/// deterministic, so every machine with the same toolchain gets the same release.
///
/// `SHADOW_STD_SOURCE=<dir>` builds it from that folder's .shd files instead (in name order,
/// the folder's name as its version), for checks against outputs recorded with an older std
/// (the frozen corpus keeps 0.1.0's source in corpus/std/0.1.0).
pub async fn std_release() -> Result<Arc<StdRelease>> {
    let cell = STD.get_or_init(tokio::sync::OnceCell::new);
    cell.get_or_try_init(|| async {
        let Some(dir) = std::env::var_os("SHADOW_STD_SOURCE").filter(|d| !d.is_empty()) else {
            let cache = STD_CACHE_DIR.get().cloned().flatten();
            if let Some(c) = &cache
                && let Some(std) = std_from_cache(c).await
            {
                return Ok(std);
            }
            let std = on_big_stack("std", || async { build_std(STD_SOURCES, STD_VERSION).await }).await?;
            if let Some(c) = &cache {
                save_std_cache(c, &std).await;
            }
            return Ok(std);
        };
        let dir = std::path::PathBuf::from(dir);
        let bad = |e: String| lib_error("S0906", format!("SHADOW_STD_SOURCE {}: {e}", dir.display()), &[], &[]);
        let version = dir.file_name().and_then(|n| n.to_str()).map(str::to_string).ok_or_else(|| bad("no version in the folder's name".into()))?;
        let mut files: Vec<(String, String)> = Vec::new();
        for e in std::fs::read_dir(&dir).map_err(|e| bad(e.to_string()))? {
            let p = e.map_err(|e| bad(e.to_string()))?.path();
            if p.extension().is_some_and(|x| x == "shd") {
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
                files.push((name, std::fs::read_to_string(&p).map_err(|e| bad(e.to_string()))?));
            }
        }
        files.sort();
        on_big_stack("std", move || async move {
            let sources: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
            build_std(&sources, &version).await
        })
        .await
    })
    .await
    .cloned()
}

/// The release of std this toolchain builds from STD_SOURCES, in each hash version it writes,
/// so a pin can be checked against it without building std (which parses, checks and hashes
/// every std file: a large part of `shadow lib add` or `lib publish`). tests/known_std.rs
/// builds std and checks these.
pub const TOOLCHAIN_STD: &[(&str, &str)] =
    &[("sh1", "sh1_7bd703e1b51193d482b4216aa9863dc0"), ("sh2", "sh2_6fa2bcf9755e601c18a7565333344527f00786f32ebcda1211c1b8477c1bab70")];

/// The hash of the std this toolchain builds, when it is known without building it (not with
/// SHADOW_STD_SOURCE, which builds std from another folder).
fn toolchain_std_hash() -> Option<&'static str> {
    if std::env::var_os("SHADOW_STD_SOURCE").is_some_and(|d| !d.is_empty()) {
        return None;
    }
    let v = shadow_core::hash::write_version().name;
    TOOLCHAIN_STD.iter().find(|(n, _)| *n == v).map(|(_, h)| *h)
}

static STD_CACHE_DIR: OnceLock<Option<std::path::PathBuf>> = OnceLock::new();

/// Keep the std this toolchain builds in `dir` (a user-wide cache folder), so that `init` and
/// `lib add std` in a new workspace copy it instead of building it from source again. Set it
/// once, before the first std_release(); without it std is built in every process that needs it.
pub fn set_std_cache_dir(dir: Option<std::path::PathBuf>) {
    let _ = STD_CACHE_DIR.set(dir);
}

/// The cache file for the std that STD_SOURCES builds in this process's hash version. The name
/// covers the source, so an edited std/ folder is built from source, never read from a cache.
fn std_cache_file(dir: &std::path::Path) -> std::path::PathBuf {
    let mut text = format!("{}\n{}\n", shadow_core::hash::write_version().name, STD_VERSION);
    for (f, t) in STD_SOURCES {
        text.push_str(&format!("{f}\n{}\n{t}\n", t.len()));
    }
    let key = shadow_core::hash::sha256_hex(&text);
    dir.join("std").join(format!("{}.json", &key[..32.min(key.len())]))
}

/// The std kept by save_std_cache, if it is this toolchain's std: its release must be the one
/// TOOLCHAIN_STD names, and every definition and namespace in it must hash to its key (each is
/// checked here, so pinning it later finds them checked). Anything else is ignored, and std is
/// built from source as without a cache.
pub async fn std_from_cache(dir: &std::path::Path) -> Option<Arc<StdRelease>> {
    let want = toolchain_std_hash()?;
    let text = std::fs::read_to_string(std_cache_file(dir)).ok()?;
    let v: Value = serde_json::from_str(&text).ok()?;
    if v["v"] != 1 || v["release"].as_str() != Some(want) {
        return None;
    }
    let items: Vec<(String, String)> = serde_json::from_value(v["objects"].clone()).ok()?;
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    put_objects(store.as_ref(), &items).await.ok()?;
    let signed = load_release(store.as_ref(), want).await.ok()?;
    let release = Release(signed["release"].clone());
    let mut cb = Codebase::new(store.clone());
    let ns = cb.get_ns(release.ns()).await.ok()?;
    cb.load_ns(&ns).await.ok()?;
    let ns_key = format!("ns/{}", release.ns());
    let rel_key = format!("releases/{want}");
    let known = |k: &str| k == ns_key || k == rel_key || k.strip_prefix("defs/").is_some_and(|d| cb.stored_object(d).is_some());
    if !items.iter().all(|(k, _)| known(k)) {
        return None;
    }
    let sources = STD_SOURCES.iter().map(|(f, t)| (f.to_string(), t.to_string())).collect();
    let objects = tokio::sync::OnceCell::new_with(Some(Arc::new(items)));
    Some(Arc::new(StdRelease { hash: want.to_string(), release, store, sources, docs: Default::default(), objects }))
}

/// Keep a std built from STD_SOURCES for std_from_cache, if it is the std TOOLCHAIN_STD names
/// (a std/ folder being edited builds to another hash, and is not kept). Best effort: a cache
/// that cannot be written only means building std again next time.
pub async fn save_std_cache(dir: &std::path::Path, std: &StdRelease) {
    if toolchain_std_hash() != Some(std.hash.as_str()) {
        return;
    }
    let Ok(items) = std.objects().await else { return };
    let file = std_cache_file(dir);
    let body = json!({ "v": 1, "release": std.hash, "objects": &*items }).to_string();
    let Some(parent) = file.parent() else { return };
    if std::fs::create_dir_all(parent).is_err() {
        return;
    }
    let tmp = parent.join(format!(".{}.{}.tmp", std::process::id(), file.file_name().and_then(|n| n.to_str()).unwrap_or("std")));
    if std::fs::write(&tmp, body).is_ok() && std::fs::rename(&tmp, &file).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

/// Is this a release of std that a toolchain built: this toolchain's, or one in KNOWN_STD?
pub async fn is_toolchain_std(hash: &str) -> Result<bool> {
    if KNOWN_STD.iter().any(|(_, h)| *h == hash) {
        return Ok(true);
    }
    if let Some(h) = toolchain_std_hash() {
        return Ok(h == hash);
    }
    Ok(std_release().await?.hash == hash)
}

/// Is this the version of a std that an earlier toolchain built?
pub fn is_earlier_std(version: &str) -> bool {
    toolchain_std_hash().is_some() && version != STD_VERSION
}

/// Give a codebase the docs of the standard library this toolchain builds, so names under a
/// std pin (`std.List.take`) show them. A branch that pins an earlier std sees them too: that
/// one's docs were in the toolchain that built it, and most of its code is still the same.
pub async fn use_toolchain_docs(cb: &mut Codebase) -> Result<()> {
    let std = std_release().await?;
    if !cb.has_lib_docs(&std.hash) {
        let d = std.docs().await?;
        cb.set_lib_docs(&std.hash, &d.map, &d.objects)?;
        cb.adopt(&d.defs)?;
        for (_, earlier) in KNOWN_STD {
            cb.share_lib_docs(&std.hash, earlier);
        }
    }
    Ok(())
}

/// Give a codebase the standard library this toolchain builds, code and docs, to read without
/// pinning it. Nothing is written to its store.
pub async fn use_toolchain_std(cb: &mut Codebase) -> Result<Arc<StdRelease>> {
    let std = std_release().await?;
    if !cb.has_ns(std.release.ns()) {
        cb.adopt(&std.objects().await?)?;
    }
    use_toolchain_docs(cb).await?;
    Ok(std)
}

/// What a branch would export as a library: its names written `pub` (`public`), or, for a
/// branch written before `pub` existed (`None`: the sources of older std releases), every name
/// without an `internal` segment. Tests and pins are never exported.
pub fn exports_of(cb: &Codebase, ns: &NsMap, public: Option<&BTreeSet<String>>) -> Result<serde_json::Map<String, Value>> {
    let pins = shadow_codebase::libs_of(ns, cb);
    let mut names: Vec<(&String, &String)> = ns.iter().collect();
    names.sort_by(|a, b| a.0.cmp(b.0));
    let mut out = serde_json::Map::new();
    for (n, h) in names {
        if pins.keys().any(|a| n == a || n.starts_with(&format!("{a}."))) {
            continue;
        }
        let d = cb.def(h);
        // An impl without a name goes with its library: every codebase that pins it gets it.
        let unnamed_impl = d.as_term().is_some_and(|t| t.impl_.as_ref().is_some_and(|i| !i.named));
        let exported = match public {
            Some(p) => p.contains(n) || unnamed_impl,
            None => !is_internal(n),
        };
        if !exported {
            continue;
        }
        match &*d {
            Def::Test(_) | Def::Lib(_) => continue,
            _ => {}
        }
        out.insert(n.clone(), Value::String(h.clone()));
    }
    if public.is_some() {
        // An impl without a name is exported when callers can name what it is for.
        loop {
            let hidden: Vec<String> = out
                .iter()
                .filter(|(_, h)| h.as_str().is_some_and(|h| cb.def(h).as_term().is_some_and(|t| t.impl_.as_ref().is_some_and(|i| !i.named))))
                .filter(|(n, _)| !private_types(cb, ns, &out, n).is_empty())
                .map(|(n, _)| n.clone())
                .collect();
            if hidden.is_empty() {
                break;
            }
            for n in hidden {
                out.remove(&n);
            }
        }
        check_public_api(cb, ns, &out)?;
    }
    Ok(out)
}

/// The library's own types an export's type mentions that it does not export.
/// The types an export shows its callers: a function's signature, a type's fields and
/// constructor arguments (an opaque type shows none), what is sent with a signal, or a table's
/// key and rows.
pub fn api_types(d: &Def) -> Vec<shadow_core::ast::Type> {
    let mut types = vec![];
    match d {
        Def::Fn(t) | Def::Test(t) => types.push(t.sig.clone()),
        Def::Type(t) if t.opaque.is_none() => {
            for (_, ft) in t.record.iter().flatten() {
                types.push(ft.clone());
            }
            for (_, args) in t.variants.iter().flatten() {
                types.extend(args.iter().cloned());
            }
            types.extend(t.signal.clone());
        }
        Def::Table(t) => types.extend([t.key.clone(), t.row.clone()]),
        _ => {}
    }
    types
}

fn private_types(cb: &Codebase, ns: &NsMap, exports: &serde_json::Map<String, Value>, n: &str) -> Vec<String> {
    let pins = shadow_codebase::libs_of(ns, cb);
    let own: HashMap<&str, &str> =
        ns.iter().filter(|(n, _)| !pins.keys().any(|a| *n == a || n.starts_with(&format!("{a}.")))).map(|(n, h)| (h.as_str(), n.as_str())).collect();
    let exported: BTreeSet<&str> = exports.values().filter_map(|v| v.as_str()).collect();
    let Some(h) = exports.get(n).and_then(|v| v.as_str()) else { return vec![] };
    let mut private: Vec<String> = vec![];
    for t in &api_types(&cb.def(h)) {
        shadow_lang::core::walk_type(t, &mut |x| {
            if let shadow_core::ast::Type::Named { h: th, .. } = x
                && let Some(tn) = own.get(th.as_str())
                && !exported.contains(th.as_str())
                && !private.iter().any(|p| p == tn)
            {
                private.push(tn.to_string());
            }
        });
    }
    private
}

/// S0914: an export's type may only mention types its library exports too (or a dependency's,
/// or builtins). Otherwise callers hold values of a type they cannot name. An opaque type's
/// insides are its own business.
pub fn check_public_api(cb: &Codebase, ns: &NsMap, exports: &serde_json::Map<String, Value>) -> Result<()> {
    for n in exports.keys() {
        let private = private_types(cb, ns, exports, n);
        if let Some(first) = private.first() {
            let mut e = lib_error(
                "S0914",
                format!("`{n}` is exported, but its type mentions `{first}`, which is not"),
                &[&format!("make `{first}` public too (`pub type {first} ...`), or keep `{n}` private")],
                &["callers of an export must be able to name every type it takes and returns"],
            );
            e.detail.insert("private".into(), json!(private));
            return Err(e);
        }
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct Verified {
    pub hash: String,
    pub release: Release,
    pub publisher: String,
    pub human: bool,
    pub footprint: Vec<String>,
    pub sealed: BTreeMap<String, String>,
    /// The tables its exports use, its own and its dependencies': the name each was made with,
    /// and its hash.
    pub tables: BTreeMap<String, String>,
    pub closure: BTreeSet<String>,
}

/// An effect as environments grant it: `Http<origin hash>` becomes `Http<https://its.url>`.
pub fn grant_form(cb: &Codebase, e: &str) -> String {
    if let Some((base, h)) = shadow_lang::core::origin_eff(e)
        && shadow_core::hash::has_hash_prefix(h)
        && let Some(Def::Type(t)) = cb.try_def(h).as_deref()
        && let Some(o) = &t.origin
    {
        return format!("{base}<{o}>");
    }
    e.to_string()
}

/// What a release performs: the granted effects of the code its exports reach, as `--allow` takes
/// them (`Net<https://api.example.com>`).
pub async fn performs(cb: &mut Codebase, r: &Release) -> Result<Vec<String>> {
    let roots: Vec<String> = r.exports().into_values().collect();
    let mut out = BTreeSet::new();
    for x in &closure_of(cb, &roots).await? {
        if let Some(d) = cb.try_def(x)
            && let Some(t) = d.as_term()
            && let shadow_core::ast::Type::Fn { eff, .. } = &t.sig
        {
            for e in granted_effects(eff) {
                out.insert(grant_form(cb, &e));
            }
        }
    }
    Ok(out.into_iter().collect())
}

/// Verify a release already in the codebase's store: its signature (or, for the standard
/// library, that this toolchain builds the same bytes), its exports and dependency pins, no
/// tables but its own, and every definition it brings in re-checked to the same bytes.
pub async fn verify_release(cb: &mut Codebase, h: &str, memo: &mut HashMap<String, Verified>) -> Result<Verified> {
    read_release(cb, h, memo, true).await
}

/// A release that was verified before, when it was pinned here or published. Its definitions are
/// not checked again: a checker that has become stricter since must not keep a codebase from
/// moving on to the next release.
pub async fn verified_before(cb: &mut Codebase, h: &str) -> Result<Verified> {
    read_release(cb, h, &mut HashMap::new(), false).await
}

fn read_release<'a>(cb: &'a mut Codebase, h: &'a str, memo: &'a mut HashMap<String, Verified>, recheck: bool) -> futures_lite::LocalFut<'a, Result<Verified>> {
    Box::pin(async move {
        if let Some(v) = memo.get(h) {
            return Ok(v.clone());
        }
        let signed = load_release(cb.store.as_ref(), h).await?;
        let r = Release(signed["release"].clone());
        let who = format!("{} {}", r.name(), r.version());
        let human = check_release_signature(&signed)
            .map_err(|e| lib_error("S0902", format!("{who}: {e}"), &["do not install it; ask the publisher where it came from"], &[]))?;
        if r.is_toolchain() && !is_toolchain_std(h).await? {
            let std = std_release().await?;
            return Err(lib_error(
                "S0902",
                format!("{who} says it was built by the toolchain, but this toolchain builds {} as {}, not {}", r.name(), short_hash(&std.hash), short_hash(h)),
                &["a library built against another toolchain's standard library needs a new release built with this one"],
                &[],
            ));
        }
        let ns = cb.get_ns(r.ns()).await?;
        cb.load_ns(&ns).await?;
        let pins = shadow_codebase::libs_of(&ns, cb);
        for (n, eh) in r.exports() {
            if ns.get(&n) != Some(&eh) {
                return Err(lib_error("S0903", format!("{who}: export `{n}` is not in the library's namespace"), &[], &[]));
            }
            let d = cb.def(&eh);
            if matches!(&*d, Def::Lib(_) | Def::Test(_)) {
                return Err(lib_error("S0903", format!("{who}: `{n}` is a {} and cannot be exported", def_kind(&d)), &[], &[]));
            }
            if pins.keys().any(|a| n.starts_with(&format!("{a}."))) {
                return Err(lib_error("S0903", format!("{who}: `{n}` belongs to one of its dependencies"), &[], &[]));
            }
        }
        let deps_rec = r.deps();
        let mut pin_keys: Vec<&String> = pins.keys().collect();
        pin_keys.sort();
        if deps_rec.keys().collect::<Vec<_>>() != pin_keys {
            return Err(lib_error("S0903", format!("{who}: the record's dependencies do not match the pins in its namespace"), &[], &[]));
        }
        let mut deps: Vec<Verified> = Vec::new();
        for (alias, (dname, dver, drel)) in &deps_rec {
            let pin = &pins[alias];
            if &pin.release != drel || &pin.name != dname || &pin.version != dver {
                return Err(lib_error("S0903", format!("{who}: its pin `{alias}` does not match its record"), &[], &[]));
            }
            let v = read_release(cb, drel, memo, recheck).await?;
            if v.release.exports() != pin.exports {
                return Err(lib_error(
                    "S0903",
                    format!("{who}: its pin `{alias}` mounts other names than {} {} exports", v.release.name(), v.release.version()),
                    &[],
                    &[],
                ));
            }
            for (n, eh) in v.release.exports() {
                if ns.get(&format!("{alias}.{n}")) != Some(&eh) {
                    return Err(lib_error("S0903", format!("{who}: `{alias}.{n}` is not mounted as {dname} exports it"), &[], &[]));
                }
            }
            deps.push(v);
        }
        let roots: Vec<String> = ns.values().cloned().collect();
        let closure = closure_of(cb, &roots).await?;
        let from_deps: BTreeSet<String> = deps.iter().flat_map(|v| v.closure.iter().cloned()).collect();
        let owned: Vec<String> = closure.iter().filter(|x| !from_deps.contains(*x)).cloned().collect();
        let mut sealed: BTreeMap<String, String> = BTreeMap::new();
        for (x, owner) in deps.iter().flat_map(|v| &v.sealed) {
            if let Some(other) = sealed.insert(x.clone(), owner.clone()).filter(|o| o != owner) {
                return Err(lib_error(
                    "S0903",
                    format!("{who}: {other} and {owner}, which it depends on, both own the opaque type {}", short_hash(x)),
                    &["do not install it"],
                    &[],
                ));
            }
        }
        for x in &owned {
            if let Some(Def::Table(t)) = cb.try_def(x).as_deref()
                && table_library(&t.name).is_none_or(|(lib, _)| lib != r.name())
            {
                return Err(lib_error(
                    "S0909",
                    format!("{who}: it declares the table `{}`, which is not one of its own (`{}`)", t.name, library_table(r.name(), "*")),
                    &["do not install it"],
                    &["a library's tables carry its name, so it can't reach the rows of an app or of another library"],
                ));
            }
        }
        // Re-check every term it owns, in its own namespace, and require the same bytes back.
        // Not for the std this toolchain builds: its hash says it is exactly what this
        // toolchain's own checker made (TOOLCHAIN_STD; tests/toolchain_std.rs keeps it right),
        // so checking it again gives the same bytes, and it is on the path of every `init`,
        // `lib add` and `lib publish`. An earlier std is what the checker of its time made, which
        // may have let more through than this one.
        let own_std = toolchain_std_hash() == Some(h) || KNOWN_STD.iter().any(|(_, k)| *k == h);
        let owned_checked: &[String] = if own_std || !recheck { &[] } else { &owned };
        let pending = Default::default();
        let tables = IndexMap::new();
        let env = shadow_codebase::Env::new(cb, &ns, &pending, &tables).with_sealed(sealed.iter().map(|(k, v)| (k.clone(), v.clone())));
        let names = shadow_codebase::NsNames::new(cb, &ns, &[]);
        for x in owned_checked {
            let Some(d) = cb.try_def(x) else { continue };
            let Some(t) = d.as_term() else { continue };
            let name = shadow_lang::print::Names::term(&names, x).unwrap_or_else(|| short_hash(x));
            let comp = x.contains('.').then(|| key_of(x).to_string());
            let is_test = matches!(&*d, Def::Test(_));
            let mut again = match shadow_lang::typecheck::check_term(&name, &shadow_lang::core::by_hash(x, t), is_test, &env) {
                Ok(r) => r.def,
                Err(e) => {
                    let mut refused = lib_error(
                        "S0903",
                        format!("{who}: `{name}` does not check: {}", e.text),
                        &["do not install it"],
                        &[
                            "the stored definition says one thing and its code another: it was not built by Shadowlang, was changed after, or is from an older Shadowlang that allowed this, and needs a new release",
                        ],
                    );
                    refused.detail.insert("definition".into(), json!(name));
                    return Err(refused);
                }
            };
            // Stored code refers to everything by hash, what the checker looked up by name
            // (the `impl`s it chose) included, and to its own cycle by position.
            let prefix = comp.map(|c| format!("{c}."));
            again.body = map_expr(again.body, &mut |mut e| {
                if let ExprKind::BRef { name, d } = &e.k
                    && let Some(h) = ns.get(name)
                {
                    e.k = ExprKind::Ref { h: h.clone(), d: d.clone() };
                }
                if let ExprKind::Ref { h, d } = &e.k
                    && let Some(rest) = prefix.as_ref().and_then(|p| h.strip_prefix(p.as_str()))
                    && let Ok(i) = rest.parse::<i64>()
                {
                    e.k = ExprKind::CRef { i, d: d.clone() };
                }
                e
            });
            let wrap =
                |t: &shadow_core::ast::TermDef| serde_json::to_value(if is_test { Def::Test(t.clone()) } else { Def::Fn(t.clone()) }).unwrap_or_default();
            if canonical(&strip_names(&wrap(&again))) != canonical(&strip_names(&wrap(t))) {
                return Err(lib_error(
                    "S0903",
                    format!("{who}: `{name}` checks, but not to what was published: its stored signature, labels or trait dictionaries differ from its code"),
                    &["do not install it"],
                    &["Shadowlang re-checks every definition a library brings in, so a stored type cannot hide an effect"],
                ));
            }
        }
        drop(env);
        for x in &owned {
            if let Some(Def::Type(t)) = cb.try_def(x).as_deref()
                && t.opaque.is_some()
            {
                sealed.insert(x.clone(), r.name().to_string());
            }
        }
        let footprint = performs(cb, &r).await?;
        let export_roots: Vec<String> = r.exports().into_values().collect();
        let mut tables = BTreeMap::new();
        for x in &closure_of(cb, &export_roots).await? {
            if let Some(Def::Table(t)) = cb.try_def(x).as_deref()
                && let Some(other) = tables.insert(t.name.clone(), x.clone())
            {
                return Err(lib_error(
                    "S0909",
                    format!("{who}: its code uses two versions of the table `{}`, {} and {}", t.name, short_hash(&other), short_hash(x)),
                    &["pin one version of the library that keeps it"],
                    &[],
                ));
            }
        }
        let v = Verified { hash: h.to_string(), publisher: r.publisher(), release: r, human, footprint, sealed, tables, closure };
        memo.insert(h.to_string(), v.clone());
        Ok(v)
    })
}

fn def_kind(d: &Def) -> &'static str {
    match d {
        Def::Fn(_) => "fn",
        Def::Test(_) => "test",
        Def::Lib(_) => "lib",
        Def::Table(_) => "table",
        _ => "type",
    }
}

/// Make the lib definition that pins a verified release, refusing what the allowance does not cover.
pub fn make_pin(cb: &mut Codebase, v: &Verified, allow: &[String], require_human: bool, source: Option<&str>) -> Result<String> {
    if require_human && !v.human && v.publisher != "toolchain" {
        return Err(lib_error(
            "S0902",
            format!("{} {} was signed by {} without a security key's presence flag", v.release.name(), v.release.version(), v.publisher),
            &["ask the publisher to sign releases with a security key (ssh-keygen -t ed25519-sk)"],
            &[],
        ));
    }
    // Its own tables hold nothing until it writes to them.
    let own = |e: &str| table_eff(e).and_then(table_library).is_some_and(|(lib, _)| lib == v.release.name());
    let missing: Vec<&String> = v.footprint.iter().filter(|e| !own(e) && !grant_covers(allow.iter(), e)).collect();
    if !missing.is_empty() {
        // The order: what is allowed so far, then what is missing.
        let mut order: Vec<String> = vec![];
        for e in allow.iter().chain(missing.iter().copied()) {
            if !order.contains(e) {
                order.push(e.clone());
            }
        }
        let performs = format!(
            "its exported code performs {{{}}}{}",
            v.footprint.join(", "),
            if allow.is_empty() { String::new() } else { format!("; allowed so far: {{{}}}", allow.join(", ")) }
        );
        let mut e = lib_error(
            "S0904",
            format!(
                "{} {} performs effects this codebase has not allowed it: {}",
                v.release.name(),
                v.release.version(),
                missing.iter().map(|e| format!("`{e}`")).collect::<Vec<_>>().join(", ")
            ),
            &[&format!("if that is what you expect from it, allow it: `--allow \"{}\"`", order.join(","))],
            &[&performs, "libraries are pure unless allowed; environments must still grant whatever they do"],
        );
        e.label = Some("not allowed".into());
        e.detail.insert("footprint".into(), json!(v.footprint));
        e.detail.insert("missing".into(), json!(missing));
        return Err(e);
    }
    let mut allow: BTreeSet<String> = allow.iter().cloned().collect();
    if v.footprint.iter().any(|e| own(e)) {
        allow.insert(format!("Db<{}>", library_table(v.release.name(), "*")));
    }
    let pin = LibDef {
        name: v.release.name().into(),
        version: v.release.version().into(),
        release: v.hash.clone(),
        exports: v.release.exports(),
        allow: allow.into_iter().collect(),
        publisher: v.publisher.clone(),
        human: v.human,
        require_human,
        sealed: (!v.sealed.is_empty()).then(|| v.sealed.clone()),
        tables: (!v.tables.is_empty()).then(|| v.tables.clone()),
        source: source.map(str::to_string),
    };
    Ok(cb.put_lib(pin))
}

pub struct AddResult {
    pub alias: String,
    pub verified: Verified,
    pub edit: EditResult,
    /// Libraries pinned with it because its API uses their types.
    pub also: Vec<AlsoPinned>,
}

/// Pin a library on a branch. Only the standard library for now; registries come with `shadow lib`.
pub async fn add_std(cb: &mut Codebase, branch: &str, author: &str) -> Result<AddResult> {
    let std = std_release().await?;
    std.fetch_into(cb.store.as_ref()).await?;
    let alias = STD_ALIAS.to_string();
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    if let Some(h) = ns.get(&alias) {
        let d = cb.def(h);
        return Err(match &*d {
            Def::Lib(l) => lib_error(
                "S0910",
                format!("`{alias}` is already pinned to {} {}", l.name, l.version),
                &[&format!("to move to another release: `shadow lib upgrade {alias}`")],
                &[],
            ),
            _ => lib_error("S0910", format!("`{alias}` is already a name in this codebase"), &["pick another alias with `--as`"], &[]),
        });
    }
    let mut memo = HashMap::new();
    let v = verify_release(cb, &std.hash, &mut memo).await?;
    let def = make_pin(cb, &v, &[], false, None)?;
    let edit = cb
        .edit(
            branch,
            &EditRequest {
                libs: vec![LibChange { alias: alias.clone(), def: Some(def) }],
                author: author.into(),
                intent: format!("add library {alias}: {} {}", v.release.name(), v.release.version()),
                ..Default::default()
            },
        )
        .await?;
    Ok(AddResult { alias, verified: v, edit, also: vec![] })
}
