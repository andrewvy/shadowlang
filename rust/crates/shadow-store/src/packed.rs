//! Format 2 stores: definitions, namespaces and patches kept in packs (shadow_store::pack),
//! behind the same ObjectStore every consumer already uses (see docs/storage.md).
//!
//! `PackedStore` wraps a store. While the store says format 1 (no `meta/format`, the default)
//! it changes nothing and passes every call through. Once `shadow store upgrade` has written
//! `meta/format` = 2:
//!
//!   put_many   writes the content-addressed objects among its items (defs/, ns/, patches/) as
//!              one pack, `packs/<sha256 of its bytes>` (create-only), then adds the pack to the
//!              store-wide index `packs/index` by compare-and-swap, retrying on a conflict.
//!              Both are written before it returns, so a branch pointer moved after a flush
//!              still never names an object that is not there.
//!   get        reads the index once per process, fetches a pack whole the first time any of
//!              its objects is needed and keeps it in memory; a key not in the index is read
//!              loose, and a key found nowhere makes it read the index again (another writer
//!              may have added a pack since).
//!   list       the keys of the index and the loose keys together.
//!
//! The store's two write rules hold: objects are created once (a pack, a loose object, a
//! dictionary), and the only thing that changes is the index, by compare-and-swap. Loose
//! objects stay readable forever, so a store written by an older build, or half upgraded,
//! reads the same. Every pack is checked against its name before use, and the codebase still
//! checks every definition and namespace against its key when it accepts one.

use crate::cache::content_named;
use crate::nsdelta::{self, Names, Stored};
use crate::pack::{self, Dictionary, Pack, builtin_dictionary, content_name, has_content_name};
use crate::{ObjectStore, PackSupport, Result, StoreError, StoreInfo};
use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use shadow_core::{StoredObject, etag_of};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

/// The store's format: absent means 1 (loose objects only).
pub const FORMAT_KEY: &str = "meta/format";
/// The format this build writes packs in.
pub const FORMAT: u32 = 2;
/// Which pack holds each packed object.
pub const INDEX_KEY: &str = "packs/index";
/// Content-addressed objects kept in packs. Everything else is always loose.
pub const PACKED: [&str; 3] = ["defs/", "ns/", "patches/"];
/// Writing a pack folds in this many small packs once there are at least this many.
pub const MERGE_AT: usize = 8;
/// A pack smaller than this (bytes as stored) is small.
pub const SMALL_PACK: u64 = 512 * 1024;
/// Reads at once when packing loose objects.
const PARALLEL_READS: usize = 16;
/// Namespaces kept as candidate bases for the next one written.
const KNOWN_NAMESPACES: usize = 8;
/// The links to a whole namespace of one read whole from a store that may keep it as a change
/// (a Hub's loose read): as many as allowed, so it is never a base (nsdelta::encode).
const UNKNOWN_DEPTH: usize = nsdelta::MAX_CHAIN;

pub fn is_packed_key(key: &str) -> bool {
    PACKED.iter().any(|p| key.starts_with(p))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn pack_key(id: &str) -> String {
    format!("packs/{id}")
}

fn dict_key(id: &str) -> String {
    format!("dicts/{id}")
}

fn perr(e: pack::PackError) -> StoreError {
    StoreError::Store(e.to_string())
}

/// `packs/index`: every pack, the keys it holds, and what a repack left to delete later.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackIndex {
    pub v: u32,
    /// Dictionaries uploaded as `dicts/<sha256>`, so a writer uploads each once.
    #[serde(default)]
    pub dicts: BTreeSet<String>,
    #[serde(default)]
    pub packs: BTreeMap<String, PackEntry>,
    /// Packs and loose objects whose contents are in a live pack, to delete once the grace
    /// period has passed (`shadow store repack`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Retired>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackEntry {
    /// Bytes as stored.
    pub size: u64,
    pub keys: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Retired {
    /// When it was retired, ms since the epoch.
    pub at: i64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub packs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loose: Vec<String>,
}

/// The index as read, with the etag the next compare-and-swap compares.
struct Loaded {
    format: u32,
    index: PackIndex,
    etag: Option<String>,
    by_key: HashMap<String, String>,
}

impl Loaded {
    fn new(format: u32, index: PackIndex, etag: Option<String>) -> Loaded {
        let mut by_key = HashMap::new();
        for (id, p) in &index.packs {
            for k in &p.keys {
                by_key.entry(k.clone()).or_insert_with(|| id.clone());
            }
        }
        Loaded { format, index, etag, by_key }
    }
}

type PackCell = Arc<tokio::sync::OnceCell<Arc<Pack>>>;

pub struct PackedStore {
    pub inner: Arc<dyn ObjectStore>,
    state: tokio::sync::Mutex<Option<Arc<Loaded>>>,
    /// One writer at a time from this process (others are kept apart by compare-and-swap).
    writing: tokio::sync::Mutex<()>,
    packs: Mutex<HashMap<String, PackCell>>,
    dicts: Mutex<HashMap<String, Arc<Dictionary>>>,
    /// Namespaces read or written lately: (hash, names, links to a whole one).
    known: Mutex<std::collections::VecDeque<(String, Arc<Names>, usize)>>,
}

/// Read the store's format: 1 if it has no marker.
pub async fn read_format(store: &dyn ObjectStore) -> Result<u32> {
    match store.get(FORMAT_KEY).await? {
        None => Ok(1),
        Some(o) => o.body.trim().parse().map_err(|_| StoreError::Store(format!("{FORMAT_KEY} is not a format number: {:?}", o.body.trim()))),
    }
}

fn parse_index(body: &str) -> Result<PackIndex> {
    let ix: PackIndex = serde_json::from_str(body).map_err(|e| StoreError::Store(format!("{INDEX_KEY} is not a pack index: {e}")))?;
    if ix.v != 1 {
        return Err(StoreError::Store(format!("{INDEX_KEY} is version {}, newer than this build reads; update shadow", ix.v)));
    }
    Ok(ix)
}

impl PackedStore {
    pub fn new(inner: Arc<dyn ObjectStore>) -> PackedStore {
        PackedStore {
            inner,
            state: tokio::sync::Mutex::new(None),
            writing: tokio::sync::Mutex::new(()),
            packs: Mutex::default(),
            dicts: Mutex::default(),
            known: Mutex::default(),
        }
    }

    async fn read_state(&self) -> Result<Loaded> {
        let (format, index) = futures::join!(read_format(self.inner.as_ref()), self.inner.get(INDEX_KEY));
        let format = format?;
        if format > FORMAT {
            return Err(StoreError::Store(format!("this store is format {format}, newer than this build reads ({FORMAT}); update shadow")));
        }
        let (index, etag) = match index? {
            Some(o) => (parse_index(&o.body)?, Some(o.etag)),
            None => (PackIndex { v: 1, ..Default::default() }, None),
        };
        Ok(Loaded::new(format, index, etag))
    }

    async fn state(&self) -> Result<Arc<Loaded>> {
        let mut s = self.state.lock().await;
        if let Some(l) = &*s {
            return Ok(l.clone());
        }
        let l = Arc::new(self.read_state().await?);
        *s = Some(l.clone());
        Ok(l)
    }

    /// Run `f`, reading the format and index alongside it if this process has not yet: the
    /// first request of a command (its branch pointer, say) then costs no extra round trip.
    async fn alongside<T>(&self, f: impl std::future::Future<Output = T>) -> T {
        let loaded = self.state.try_lock().map(|s| s.is_some()).unwrap_or(true);
        if loaded {
            return f.await;
        }
        let (r, _) = futures::join!(f, self.state());
        r
    }

    /// Read the index again, unless another caller already did since `seen`.
    async fn reload(&self, seen: &Arc<Loaded>) -> Result<Arc<Loaded>> {
        let mut s = self.state.lock().await;
        if let Some(l) = &*s
            && !Arc::ptr_eq(l, seen)
        {
            return Ok(l.clone());
        }
        let l = Arc::new(self.read_state().await?);
        *s = Some(l.clone());
        Ok(l)
    }

    /// The store's format, as this process read it.
    pub async fn format(&self) -> Result<u32> {
        Ok(self.state().await?.format)
    }

    /// The index, as this process read it.
    pub async fn index(&self) -> Result<PackIndex> {
        Ok(self.state().await?.index.clone())
    }

    /// Does the index, as this process read it, list this key?
    pub(crate) async fn lists(&self, key: &str) -> Result<bool> {
        Ok(self.state().await?.by_key.contains_key(key))
    }

    /// The tag of the index as this process last read or wrote it.
    pub(crate) async fn index_etag(&self) -> Result<Option<String>> {
        Ok(self.state().await?.etag.clone())
    }

    /// Read the format and index again on next use (after `upgrade` changed them).
    pub(crate) async fn forget(&self) {
        *self.state.lock().await = None;
    }

    pub(crate) async fn dictionary(&self, id: &str) -> Result<Arc<Dictionary>> {
        let builtin = builtin_dictionary();
        if builtin.id == id {
            return Ok(builtin);
        }
        if let Some(d) = self.dicts.lock().unwrap().get(id) {
            return Ok(d.clone());
        }
        let Some(bytes) = self.inner.get_bytes(&dict_key(id)).await? else {
            return Err(StoreError::Store(format!("dictionary {id} is not in the store")));
        };
        if !has_content_name(id, &bytes) {
            return Err(StoreError::Store(format!("dictionary {id} in the store does not hash to its name; refusing it")));
        }
        let d = Arc::new(Dictionary::new(bytes));
        self.dicts.lock().unwrap().insert(id.to_string(), d.clone());
        Ok(d)
    }

    /// A pack, read and checked the first time it is needed. None if the store no longer has it.
    async fn pack(&self, id: &str) -> Result<Option<Arc<Pack>>> {
        let cell = self.packs.lock().unwrap().entry(id.to_string()).or_default().clone();
        let r = cell
            .get_or_try_init(|| async {
                let Some(bytes) = self.inner.get_bytes(&pack_key(id)).await? else { return Err(None) };
                if !has_content_name(id, &bytes) {
                    return Err(Some(StoreError::Store(format!("pack {id} in the store does not hash to its name; refusing it"))));
                }
                let p = tokio::task::spawn_blocking(move || Pack::parse(bytes))
                    .await
                    .map_err(|e| Some(StoreError::Store(e.to_string())))?
                    .map_err(|e| Some(perr(e)))?;
                Ok(Arc::new(p))
            })
            .await;
        match r {
            Ok(p) => Ok(Some(p.clone())),
            Err(None) => {
                self.packs.lock().unwrap().remove(id);
                Ok(None)
            }
            Err(Some(e)) => Err(e),
        }
    }

    async fn read_in_pack(&self, id: &str, key: &str) -> Result<Option<Vec<u8>>> {
        let Some(p) = self.pack(id).await? else { return Ok(None) };
        let dict = match p.dictionary() {
            Some(d) => Some(self.dictionary(d).await?),
            None => None,
        };
        p.get(key, dict.as_deref()).map_err(perr)
    }

    fn remember_ns(&self, h: &str, names: Arc<Names>, depth: usize) {
        let mut k = self.known.lock().unwrap();
        k.retain(|(x, _, _)| x != h);
        k.push_front((h.to_string(), names, depth));
        k.truncate(KNOWN_NAMESPACES);
    }

    /// A namespace's names, following the chain of changes it is stored as. None if absent.
    pub(crate) async fn read_ns(&self, h: &str) -> Result<Option<(Arc<Names>, usize)>> {
        if let Some((_, n, d)) = self.known.lock().unwrap().iter().find(|(x, _, _)| x == h) {
            return Ok(Some((n.clone(), *d)));
        }
        let mut changes = vec![];
        let mut cur = h.to_string();
        let (base, base_depth) = loop {
            let Some((raw, as_stored)) = self.get_packed(&format!("ns/{cur}")).await? else {
                if changes.is_empty() {
                    return Ok(None);
                }
                return Err(StoreError::Store(format!("namespace {h} is stored as a change from {cur}, which is not in the store")));
            };
            match nsdelta::parse(&raw) {
                Some(Stored::Full { names, .. }) => break (names, if as_stored { 0 } else { UNKNOWN_DEPTH }),
                Some(Stored::Change { base, add, remove, .. }) => {
                    changes.push((add, remove));
                    if changes.len() > 2 * nsdelta::MAX_CHAIN {
                        return Err(StoreError::Store(format!("namespace {h}: its chain of changes is too long")));
                    }
                    cur = base;
                }
                None => return Err(StoreError::Store(format!("ns/{cur} is not a namespace"))),
            }
        };
        let depth = base_depth + changes.len();
        let names = changes.into_iter().rev().fold(base, |n, (add, remove)| nsdelta::apply(&n, &add, &remove));
        let names = Arc::new(names);
        self.remember_ns(h, names.clone(), depth);
        Ok(Some((names, depth)))
    }

    /// A packed object as everyone sees it: a namespace stored as a change comes back whole.
    async fn get_object(&self, key: &str) -> Result<Option<String>> {
        let Some((raw, as_stored)) = self.get_packed(key).await? else { return Ok(None) };
        let Some(h) = key.strip_prefix("ns/") else { return Ok(Some(raw)) };
        match nsdelta::parse(&raw) {
            Some(Stored::Change { parts, .. }) => {
                let (names, _) = self.read_ns(h).await?.expect("read just now");
                Ok(Some(nsdelta::render_full(&names, &parts)))
            }
            Some(Stored::Full { names, .. }) => {
                self.remember_ns(h, Arc::new(names), if as_stored { 0 } else { UNKNOWN_DEPTH });
                Ok(Some(raw))
            }
            None => Ok(Some(raw)),
        }
    }

    /// How a namespace written in a pack is stored: as a change when that is worth it.
    fn encode_ns(&self, key: &str, body: String) -> String {
        let Some(h) = key.strip_prefix("ns/") else { return body };
        let Some(Stored::Full { names, parts }) = nsdelta::parse(&body) else { return body };
        let names = Arc::new(names);
        // Only if the reader gives back these very bytes.
        // Never as a change from itself: written again after a read (an edit that leaves the
        // names as they were), that would be a loop no store can rebuild.
        let bases: Vec<(String, Arc<Names>, usize)> = self.known.lock().unwrap().iter().filter(|(x, _, _)| x != h).cloned().collect();
        let change = (nsdelta::render_full(&names, &parts) == body).then(|| nsdelta::encode(&names, &parts, &bases)).flatten();
        match change {
            Some((change, depth)) => {
                self.remember_ns(h, names, depth);
                change
            }
            None => {
                self.remember_ns(h, names, 0);
                body
            }
        }
    }

    /// A packed object's body, from its pack or loose, and whether that is the body as the
    /// store keeps it. A store that takes packs itself (a Hub) answers a loose read of a
    /// namespace whole, though it may keep it as a change (and a local copy below this one
    /// holds namespaces whole as they were sent): such a body is not as stored.
    async fn get_packed(&self, key: &str) -> Result<Option<(String, bool)>> {
        let mut st = self.state().await?;
        for attempt in 0..2 {
            if let Some(id) = st.by_key.get(key).cloned()
                && let Some(b) = self.read_in_pack(&id, key).await?
            {
                return String::from_utf8(b).map(|b| Some((b, true))).map_err(|_| StoreError::Store(format!("{key} in pack {id} is not text")));
            }
            if let Some(body) = self.inner.get_body(key).await? {
                let as_stored = !key.starts_with("ns/") || self.inner.pack_support().await?.is_none();
                return Ok(Some((body, as_stored)));
            }
            // Not where this process's index said: another writer may have packed it (or a
            // repack moved it) since. Read the index again, once.
            if attempt == 0 && st.format >= FORMAT {
                st = self.reload(&st).await?;
            } else {
                break;
            }
        }
        Ok(None)
    }

    /// Write `objects` as a pack and add it to the index, folding in `fold` (packs whose
    /// objects are all among `objects`), which are retired. Returns the new pack's id.
    /// `fast`: a write's own pack (FAST_LEVEL); a repack packs densely.
    async fn write_pack(&self, objects: Vec<(String, Vec<u8>)>, fold: Vec<String>, retire_loose: Vec<String>, fast: bool) -> Result<String> {
        let dict = builtin_dictionary();
        let keys: Vec<String> = {
            let mut k: Vec<String> = objects.iter().map(|(k, _)| k.clone()).collect();
            k.sort();
            k
        };
        let d = dict.clone();
        let bytes = tokio::task::spawn_blocking(move || pack::write_pack_at(&objects, Some(&d), fast))
            .await
            .map_err(|e| StoreError::Store(e.to_string()))?
            .map_err(perr)?;
        let id = content_name(&bytes);
        let size = bytes.len() as u64;
        let st = self.state().await?;
        let dict_needed = !st.index.dicts.contains(&dict.id);
        let (pk, dk) = (pack_key(&id), dict_key(&dict.id));
        let (p, d) = futures::join!(self.inner.put_bytes_if_absent(&pk, &bytes), async {
            if dict_needed { self.inner.put_bytes_if_absent(&dk, &dict.bytes).await.map(|_| ()) } else { Ok(()) }
        });
        p?;
        d?;
        // Keep it: this process reads what it just wrote without asking the store again.
        let parsed = Arc::new(Pack::parse(bytes).map_err(perr)?);
        let cell: PackCell = Arc::new(tokio::sync::OnceCell::new_with(Some(parsed)));
        self.packs.lock().unwrap().insert(id.clone(), cell);
        let entry = PackEntry { size, keys };
        let at = now_ms();
        self.update_index(|ix| {
            ix.packs.insert(id.clone(), entry.clone());
            ix.dicts.insert(dict.id.clone());
            let gone: Vec<String> = fold.iter().filter(|f| ix.packs.remove(*f).is_some()).cloned().collect();
            if !gone.is_empty() || !retire_loose.is_empty() {
                ix.retired.push(Retired { at, packs: gone, loose: retire_loose.clone() });
            }
        })
        .await?;
        Ok(id)
    }

    /// Change the index by compare-and-swap, reading it again after a conflict.
    async fn update_index(&self, f: impl Fn(&mut PackIndex)) -> Result<()> {
        let mut st = self.state().await?;
        for _ in 0..50 {
            let mut ix = st.index.clone();
            f(&mut ix);
            let body = serde_json::to_string(&ix).map_err(|e| StoreError::Store(e.to_string()))?;
            if let Some(etag) = self.inner.put_if_match(INDEX_KEY, &body, st.etag.as_deref()).await? {
                *self.state.lock().await = Some(Arc::new(Loaded::new(st.format, ix, Some(etag))));
                return Ok(());
            }
            st = self.reload(&st).await?;
        }
        Err(StoreError::Store(format!("{INDEX_KEY} is too contended; try again")))
    }

    /// Write objects as a pack, folding in the small packs once there are enough of them.
    /// The caller holds `writing`.
    async fn pack_objects(&self, st: &Loaded, mut objects: Vec<(String, Vec<u8>)>) -> Result<String> {
        let fold = Self::small_packs(&st.index);
        if !fold.is_empty() {
            let mut have: HashSet<String> = objects.iter().map(|(k, _)| k.clone()).collect();
            for (k, b) in self.unpack(&fold).await? {
                if have.insert(k.clone()) {
                    objects.push((k, b));
                }
            }
        }
        self.write_pack(objects, fold, vec![], true).await
    }

    /// Store objects a store service accepted (shadow_store::packhost), bodies as they are to
    /// be kept: those not in the index yet go into one new pack. Returns it and how many.
    pub(crate) async fn add_objects(&self, objects: Vec<(String, Vec<u8>)>) -> Result<(Option<String>, usize)> {
        let _w = self.writing.lock().await;
        let st = self.state().await?;
        let mut seen = HashSet::new();
        let objects: Vec<(String, Vec<u8>)> = objects.into_iter().filter(|(k, _)| !st.by_key.contains_key(k) && seen.insert(k.clone())).collect();
        if objects.is_empty() {
            return Ok((None, 0));
        }
        let n = objects.len();
        Ok((Some(self.pack_objects(&st, objects).await?), n))
    }

    /// Hand objects to a store that takes packs (a Hub, `pack_support`): packs within its
    /// limits, in the order given. It checks them, folds and indexes them itself; this process
    /// finds them by reading the index again the first time it misses one. Packs before the
    /// first that holds a namespace go at once; from there on, one at a time in order, so a
    /// namespace sent as a change always finds its base (sent earlier in the same call) there.
    async fn send_packs(&self, objects: Vec<(String, Vec<u8>)>, s: &PackSupport) -> Result<()> {
        let builtin = builtin_dictionary();
        let dict = s.dicts.contains(&builtin.id).then_some(builtin);
        let mut todo = vec![objects];
        let mut packs: Vec<(Vec<u8>, bool)> = vec![];
        while let Some(mut group) = todo.pop() {
            if group.len() > s.max_objects.max(1) {
                let rest = group.split_off(group.len() / 2);
                todo.push(rest);
                todo.push(group);
                continue;
            }
            let d = dict.clone();
            let (mut group, bytes) = tokio::task::spawn_blocking(move || {
                let b = pack::write_pack(&group, d.as_deref());
                (group, b)
            })
            .await
            .map_err(|e| StoreError::Store(e.to_string()))?;
            let bytes = bytes.map_err(perr)?;
            if bytes.len() > s.max_bytes {
                if group.len() == 1 {
                    return Err(StoreError::Store(format!(
                        "{} is too big for the store's packs ({} bytes packed, at most {})",
                        group[0].0,
                        bytes.len(),
                        s.max_bytes
                    )));
                }
                let rest = group.split_off(group.len() / 2);
                todo.push(rest);
                todo.push(group);
                continue;
            }
            let has_ns = group.iter().any(|(k, _)| k.starts_with("ns/"));
            packs.push((bytes, has_ns));
        }
        let first_ns = packs.iter().position(|(_, ns)| *ns).unwrap_or(packs.len());
        futures::future::try_join_all(packs[..first_ns].iter().map(|(p, _)| self.inner.put_pack(p))).await?;
        for (p, _) in &packs[first_ns..] {
            self.inner.put_pack(p).await?;
        }
        Ok(())
    }

    /// put_many to a store that takes packs: code in packs, the rest as before, both at once.
    async fn put_many_to_host(&self, items: &[(String, String)], s: &PackSupport) -> Result<Vec<bool>> {
        let mut out = vec![false; items.len()];
        let mut others: Vec<(usize, (String, String))> = vec![];
        let mut code: Vec<&(String, String)> = vec![];
        let mut namespaces: Vec<&(String, String)> = vec![];
        let mut batch: HashSet<&str> = HashSet::new();
        // What the store's index already lists (as this process read it, if it has) is not sent
        // again: the store keeps its own copy, which may be a change in a chain this process
        // has not seen, so it is never remembered as a base either.
        let listed = self.state.try_lock().ok().and_then(|s| s.clone());
        for (i, item) in items.iter().enumerate() {
            let k = &item.0;
            if !is_packed_key(k) {
                others.push((i, item.clone()));
            } else if listed.as_ref().is_some_and(|st| st.by_key.contains_key(k)) {
                continue;
            } else if batch.insert(k) {
                if k.starts_with("ns/") {
                    namespaces.push(item)
                } else {
                    code.push(item)
                }
                out[i] = true;
            }
        }
        // Definitions and patches first, then namespaces in the order written (each one's base
        // is before it), so packs split at the store's limits arrive in an order it can check.
        let whole: Vec<(String, Vec<u8>)> = code.iter().chain(&namespaces).map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
        let encoded: Vec<(String, Vec<u8>)> = code
            .iter()
            .map(|(k, b)| (k.clone(), b.clone().into_bytes()))
            .chain(namespaces.iter().map(|(k, b)| (k.clone(), self.encode_ns(k, b.clone()).into_bytes())))
            .collect();
        let changes = encoded != whole;
        let rest: Vec<(String, String)> = others.iter().map(|(_, kb)| kb.clone()).collect();
        let (sent, put) = futures::join!(
            async {
                if encoded.is_empty() {
                    return Ok(());
                }
                match self.send_packs(encoded, s).await {
                    // The store counted a namespace's chain of changes longer than this process
                    // did (an older Hub refuses one past nsdelta::MAX_CHAIN; a newer one keeps it
                    // whole), or lacks a base: send every namespace whole instead.
                    Err(e) if changes && refused_change(&e) => {
                        self.known.lock().unwrap().clear();
                        self.send_packs(whole, s).await
                    }
                    r => r,
                }
            },
            async { if rest.is_empty() { Ok(vec![]) } else { self.inner.put_many(&rest).await } }
        );
        if let Err(e) = sent {
            self.known.lock().unwrap().clear();
            return Err(e);
        }
        // The objects went inside packs, past any local copy the store below keeps: keep them there.
        let packed: Vec<(String, String)> = items.iter().filter(|(k, _)| is_packed_key(k)).cloned().collect();
        self.inner.remember(&packed).await;
        for ((i, _), w) in others.iter().zip(put?) {
            out[*i] = w;
        }
        Ok(out)
    }

    /// Small packs to fold into the next one, once there are MERGE_AT of them.
    fn small_packs(ix: &PackIndex) -> Vec<String> {
        let small: Vec<String> = ix.packs.iter().filter(|(_, p)| p.size < SMALL_PACK).map(|(id, _)| id.clone()).collect();
        if small.len() >= MERGE_AT { small } else { vec![] }
    }

    /// Every object of these packs.
    async fn unpack(&self, ids: &[String]) -> Result<Vec<(String, Vec<u8>)>> {
        let mut out = vec![];
        let packs: Vec<_> = ids.iter().map(|id| self.pack(id)).collect();
        let packs: Vec<Option<Arc<Pack>>> = futures::stream::iter(packs).buffered(PARALLEL_READS).try_collect().await?;
        for (id, p) in ids.iter().zip(packs) {
            let Some(p) = p else { return Err(StoreError::Store(format!("pack {id} is in the index but not in the store"))) };
            let dict = match p.dictionary() {
                Some(d) => Some(self.dictionary(d).await?),
                None => None,
            };
            out.extend(p.all(dict.as_deref()).map_err(perr)?);
        }
        Ok(out)
    }

    /// Pack every loose object and every pack into one pack, and retire what it replaces;
    /// then delete what was retired more than `grace_ms` ago. Only in a format 2 store.
    pub async fn repack(&self, grace_ms: i64) -> Result<RepackReport> {
        if self.inner.pack_support().await?.is_some() {
            return Err(StoreError::Config("this store keeps its own packs: it is repacked where it runs, not by a client".into()));
        }
        let _w = self.writing.lock().await;
        let st = self.reload(&self.state().await?).await?;
        if st.format < FORMAT {
            return Err(StoreError::Config(format!("this store is format {}; `shadow store upgrade` it first", st.format)));
        }
        let mut report = RepackReport::default();
        // Loose objects not packed yet (the ones already packed wait in `retired`).
        let mut loose: Vec<String> = vec![];
        for p in PACKED {
            loose.extend(self.inner.list(p).await?.into_iter().filter(|k| is_packed_key(k) && !st.by_key.contains_key(k)));
        }
        let packs: Vec<String> = st.index.packs.keys().cloned().collect();
        if packs.len() > 1 || !loose.is_empty() {
            let mut objects = self.unpack(&packs).await?;
            let have: HashSet<String> = objects.iter().map(|(k, _)| k.clone()).collect();
            let missing: Vec<String> = loose.iter().filter(|k| !have.contains(*k)).cloned().collect();
            let reads: Vec<_> = missing.iter().map(|k| self.inner.get(k)).collect();
            let bodies: Vec<Option<StoredObject>> = futures::stream::iter(reads).buffered(PARALLEL_READS).try_collect().await?;
            for (k, o) in missing.into_iter().zip(bodies) {
                if let Some(o) = o {
                    objects.push((k, o.body.into_bytes()));
                }
            }
            report.objects = objects.len();
            report.packs_before = packs.len();
            report.loose_packed = loose.len();
            let id = self.write_pack(objects, packs, loose, false).await?;
            report.pack = Some(id);
        }
        // Delete what was retired long enough ago: a reader that still holds an older index
        // finds an object missing, reads the index again, and finds it in the live pack.
        let cutoff = now_ms() - grace_ms;
        let st = self.state().await?;
        let due: Vec<Retired> = st.index.retired.iter().filter(|r| r.at <= cutoff).cloned().collect();
        if !due.is_empty() {
            let live: HashSet<&String> = st.index.packs.keys().collect();
            for r in &due {
                for p in r.packs.iter().filter(|p| !live.contains(p)) {
                    if self.inner.delete(&pack_key(p)).await? {
                        report.packs_deleted += 1;
                    }
                }
                for k in r.loose.iter().filter(|k| st.by_key.contains_key(*k)) {
                    if self.inner.delete(k).await? {
                        report.loose_deleted += 1;
                    }
                }
            }
            self.update_index(|ix| ix.retired.retain(|r| r.at > cutoff)).await?;
        }
        report.waiting = self.state().await?.index.retired.len();
        Ok(report)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RepackReport {
    /// The pack written, if anything needed packing.
    pub pack: Option<String>,
    pub objects: usize,
    pub packs_before: usize,
    pub loose_packed: usize,
    pub packs_deleted: usize,
    pub loose_deleted: usize,
    /// Retired sets still inside the grace period.
    pub waiting: usize,
}

/// Turn a store into format 2: write the marker, then pack its loose objects (they stay until
/// a `repack` after the grace period). Returns the repack's report; nothing if it already was.
pub async fn upgrade(inner: Arc<dyn ObjectStore>) -> Result<Option<RepackReport>> {
    match read_format(inner.as_ref()).await? {
        f if f >= FORMAT => {
            if f > FORMAT {
                return Err(StoreError::Store(format!("this store is format {f}, newer than this build reads ({FORMAT}); update shadow")));
            }
            return Ok(None);
        }
        _ => {}
    }
    if inner.describe().await?.guarded {
        return Err(StoreError::Config("a Hub's store is upgraded on the Hub, not by a client".into()));
    }
    // Refuse stores that cannot hold packs before marking anything.
    inner.get_bytes(INDEX_KEY).await?;
    if inner.put_if_match(FORMAT_KEY, &format!("{FORMAT}\n"), None).await?.is_none() && read_format(inner.as_ref()).await? != FORMAT {
        return Err(StoreError::Store(format!("{FORMAT_KEY} changed while upgrading; run it again")));
    }
    // The dictionary goes up now, so the first pack written is two requests: itself and the index.
    let dict = builtin_dictionary();
    inner.put_bytes_if_absent(&dict_key(&dict.id), &dict.bytes).await?;
    let s = PackedStore::new(inner);
    s.update_index(|ix| {
        ix.dicts.insert(dict.id.clone());
    })
    .await?;
    Ok(Some(s.repack(i64::MAX).await?))
}

#[async_trait]
impl ObjectStore for PackedStore {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        if !is_packed_key(key) {
            return self.alongside(self.inner.get(key)).await;
        }
        Ok(self.get_object(key).await?.map(|body| StoredObject { etag: etag_of(&body), body }))
    }

    async fn get_body(&self, key: &str) -> Result<Option<String>> {
        if !is_packed_key(key) {
            return self.inner.get_body(key).await;
        }
        self.get_object(key).await
    }

    /// Objects not in a pack are read from the store below in one batch (a folder spreads them
    /// over threads, a bucket overlaps them). A loose namespace or patch, and a definition the
    /// store below lacks (packed since), as `get_body` finds it.
    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        let packed: HashSet<String> = match self.state().await {
            Ok(st) => keys.iter().filter(|k| st.by_key.contains_key(*k)).cloned().collect(),
            Err(_) => keys.iter().filter(|k| is_packed_key(k)).cloned().collect(),
        };
        let loose: Vec<String> = keys.iter().filter(|k| (k.starts_with("defs/") || !is_packed_key(k)) && !packed.contains(*k)).cloned().collect();
        let mut read: HashMap<String, Result<Option<String>>> = loose.iter().cloned().zip(self.inner.get_bodies(&loose).await).collect();
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            match read.remove(k) {
                Some(Ok(None)) if is_packed_key(k) => out.push(self.get_body(k).await),
                Some(r) => out.push(r),
                None => out.push(self.get_body(k).await),
            }
        }
        out
    }

    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        if !is_packed_key(key) {
            return self.inner.get_bytes(key).await;
        }
        Ok(self.get_object(key).await?.map(String::into_bytes))
    }

    /// A single object is written loose (a pack of one saves nothing); create-only still means
    /// once: a key already packed is not written again.
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        if is_packed_key(key) && self.state().await?.by_key.contains_key(key) {
            return Ok(false);
        }
        self.inner.put_if_absent(key, body).await
    }

    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.inner.put_bytes_if_absent(key, body).await
    }

    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        let mut keys = self.inner.list(prefix).await?;
        let st = self.state().await?;
        if !st.by_key.is_empty() {
            let seen: HashSet<String> = keys.iter().cloned().collect();
            keys.extend(st.by_key.keys().filter(|k| k.starts_with(prefix) && !seen.contains(*k)).cloned());
            keys.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
        }
        Ok(keys)
    }

    async fn describe(&self) -> Result<StoreInfo> {
        self.inner.describe().await
    }

    async fn put_many(&self, items: &[(String, String)]) -> Result<Vec<bool>> {
        // A store that takes packs dedupes and indexes them itself: no need to read its index.
        if let Some(s) = self.inner.pack_support().await? {
            return self.put_many_to_host(items, &s).await;
        }
        let st = self.state().await?;
        if st.format < FORMAT {
            return self.inner.put_many(items).await;
        }
        let _w = self.writing.lock().await;
        let st = self.state().await?;
        let mut out = vec![false; items.len()];
        let mut others: Vec<(usize, (String, String))> = vec![];
        let mut objects: Vec<(String, Vec<u8>)> = vec![];
        let mut batch: HashSet<&str> = HashSet::new();
        for (i, (k, b)) in items.iter().enumerate() {
            if !is_packed_key(k) {
                others.push((i, (k.clone(), b.clone())));
            } else if !st.by_key.contains_key(k) && batch.insert(k) {
                objects.push((k.clone(), self.encode_ns(k, b.clone()).into_bytes()));
                out[i] = true;
            }
        }
        if !objects.is_empty()
            && let Err(e) = self.pack_objects(&st, objects).await
        {
            // Namespaces remembered from this write may not have landed: never a base.
            self.known.lock().unwrap().clear();
            return Err(e);
        }
        if !others.is_empty() {
            let items: Vec<(String, String)> = others.iter().map(|(_, kb)| kb.clone()).collect();
            for ((i, _), w) in others.iter().zip(self.inner.put_many(&items).await?) {
                out[*i] = w;
            }
        }
        Ok(out)
    }

    async fn delete(&self, key: &str) -> Result<bool> {
        self.inner.delete(key).await
    }

    fn evict(&self, key: &str) -> bool {
        self.inner.evict(key)
    }

    async fn remember(&self, items: &[(String, String)]) {
        self.inner.remember(items).await
    }
}

/// Did a store that takes packs refuse one for a namespace sent as a change (its chain too long,
/// or its base missing)? Then the same namespaces sent whole are taken.
fn refused_change(e: &StoreError) -> bool {
    let m = e.to_string();
    m.contains("chain of changes") || m.contains("stored as a change from")
}

/// Wrap a store in a PackedStore: what every client opening a bucket or a directory store uses.
pub fn packed(store: Arc<dyn ObjectStore>) -> Arc<dyn ObjectStore> {
    Arc::new(PackedStore::new(store))
}

/// Is this a pack or a dictionary key (`packs/<name>`, `dicts/<name>`)?
pub fn is_pack_object(key: &str) -> bool {
    content_named(key).is_some()
}
