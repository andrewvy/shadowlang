//! Format 2 stores: definitions, namespaces and patches kept in packs (shadow_store::pack),
//! behind the same ObjectStore every consumer already uses (see docs/storage.md).
//!
//! `PackedStore` wraps a store. While the store says format 1 (no `meta/format`, the default)
//! it changes nothing and passes every call through. Once `shadow store upgrade` has written
//! `meta/format` = 2:
//!
//!   put_many   writes the content-addressed objects among its items (defs/, ns/, patches/) as
//!              one pack, `packs/<sha256 of its bytes>` (create-only), then adds the pack to the
//!              store-wide index `packs/index` (shadow_store::index) by compare-and-swap, retrying
//!              on a conflict. Both are written before it returns, so a branch pointer moved after
//!              a flush still never names an object that is not there.
//!   get        reads the index once per process, and its lists once a key is not in the index
//!              itself, and fetches a pack whole when one of its objects is needed. The packs used
//!              last stay in memory. A key not in the index is read loose, and a key found nowhere
//!              makes it read the index again (another writer may have added a pack since).
//!   list       the keys of the index and the loose keys together.
//!
//! The store's two write rules hold: objects are created once (a pack, a loose object, a
//! dictionary), and the only thing that changes is the index, by compare-and-swap. Loose
//! objects stay readable forever, so a store written by an older build, or half upgraded,
//! reads the same. Every pack is checked against its name before use, and the codebase still
//! checks every definition and namespace against its key when it accepts one.

use crate::cache::content_named;
use crate::index::{Draft, Loaded, Older};
pub use crate::index::{PackEntry, PackIndex, Retired};
use crate::keylist::{self, KeyList};
use crate::nsdelta::{self, Names, Stored};
use crate::pack::{self, Dictionary, Pack, builtin_dictionary, content_name, has_content_name};
use crate::recent::{Recent, number};
use crate::{ObjectStore, PackSupport, Result, StoreError, StoreInfo};
use async_trait::async_trait;
use futures::{StreamExt, TryStreamExt};
use serde::Serialize;
use shadow_core::{StoredObject, etag_of};
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::sync::{Arc, LazyLock, Mutex, Weak};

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
/// Do changes put the packs of an index into lists? Not yet: a store that a newer build gave lists
/// keeps them, but builds before them read every other one.
const LISTS: bool = false;
/// Reads at once when packing loose objects.
const PARALLEL_READS: usize = 16;
/// Namespaces kept as candidate bases for the next one written.
const KNOWN_NAMESPACES: usize = 8;
/// The links to a whole namespace of one read whole from a store that may keep it as a change
/// (a Hub's loose read): as many as allowed, so it is never a base (nsdelta::encode).
const UNKNOWN_DEPTH: usize = nsdelta::MAX_CHAIN;
/// Packs that this process keeps in memory, in bytes: those of all its stores together. One
/// that is bigger than the half of it stays as well, but not many others beside it.
const PACKS_BYTES: usize = 64 * 1024 * 1024;
/// Namespaces that this process keeps in memory, in bytes, in the same way.
pub(crate) const NAMES_BYTES: usize = 16 * 1024 * 1024;

/// By the store's number and the pack's name.
type Packs = Recent<(u64, String), Arc<Pack>>;
static PACKS: LazyLock<Mutex<Packs>> = LazyLock::new(|| Mutex::new(Recent::new(PACKS_BYTES)));
/// By the number of the store's [`Known`] and the namespace's hash: its names, and the links to a
/// whole one.
type Namespaces = Recent<(u64, String), (Arc<Names>, usize)>;
static NAMES: LazyLock<Mutex<Namespaces>> = LazyLock::new(|| Mutex::new(Recent::new(NAMES_BYTES)));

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

/// The namespaces a store read or wrote lately, newest first. Their names are in NAMES.
struct Known {
    number: u64,
    hashes: VecDeque<String>,
}

impl Default for Known {
    fn default() -> Known {
        Known { number: number(), hashes: VecDeque::new() }
    }
}

pub struct PackedStore {
    pub inner: Arc<dyn ObjectStore>,
    /// Tells its packs from other stores' in PACKS.
    number: u64,
    state: tokio::sync::Mutex<Option<Arc<Loaded>>>,
    /// One writer at a time from this process (others are kept apart by compare-and-swap).
    writing: tokio::sync::Mutex<()>,
    /// The packs read so far, while something keeps them in memory (PACKS, or a reader). Whoever
    /// reads one holds its lock, so others who need it wait for that read.
    packs: Mutex<HashMap<String, Arc<tokio::sync::Mutex<Weak<Pack>>>>>,
    dicts: Mutex<HashMap<String, Arc<Dictionary>>>,
    known: Mutex<Known>,
    lists: bool,
}

/// Nothing can ask for what this store had in memory any more.
impl Drop for PackedStore {
    fn drop(&mut self) {
        PACKS.lock().unwrap().retain(|(store, _)| *store != self.number);
        self.forget_namespaces();
    }
}

/// Read the store's format: 1 if it has no marker.
pub async fn read_format(store: &dyn ObjectStore) -> Result<u32> {
    match store.get(FORMAT_KEY).await? {
        None => Ok(1),
        Some(o) => o.body.trim().parse().map_err(|_| StoreError::Store(format!("{FORMAT_KEY} is not a format number: {:?}", o.body.trim()))),
    }
}

impl PackedStore {
    pub fn new(inner: Arc<dyn ObjectStore>) -> PackedStore {
        PackedStore {
            inner,
            number: number(),
            state: tokio::sync::Mutex::new(None),
            writing: tokio::sync::Mutex::new(()),
            packs: Mutex::default(),
            dicts: Mutex::default(),
            known: Mutex::default(),
            lists: LISTS,
        }
    }

    /// Changes put the packs of the index into lists, or leave an index without lists as it is.
    pub fn with_lists(mut self, lists: bool) -> PackedStore {
        self.lists = lists;
        self
    }

    /// The format and the index, once it takes the place of `last`.
    async fn read_state(&self, last: Option<&Loaded>) -> Result<Loaded> {
        let (format, index) = futures::join!(read_format(self.inner.as_ref()), self.inner.get(INDEX_KEY));
        let format = format?;
        if format > FORMAT {
            return Err(StoreError::Store(format!("this store is format {format}, newer than this build reads ({FORMAT}); update shadow")));
        }
        let (index, etag) = match index? {
            Some(o) => (PackIndex::parse(&o.body)?, Some(o.etag)),
            None => (PackIndex { v: 1, ..Default::default() }, None),
        };
        Ok(Loaded::new(format, index, etag, last.map(Loaded::known).unwrap_or_default()))
    }

    async fn state(&self) -> Result<Arc<Loaded>> {
        let mut s = self.state.lock().await;
        if let Some(l) = &*s {
            return Ok(l.clone());
        }
        Ok(self.set(&mut s, self.read_state(None).await?))
    }

    /// This is the index now.
    fn set(&self, state: &mut Option<Arc<Loaded>>, l: Loaded) -> Arc<Loaded> {
        self.let_go(l.index.retired.iter().flat_map(|r| &r.packs).collect());
        state.insert(Arc::new(l)).clone()
    }

    /// Packs whose objects are in another by now need no memory.
    fn let_go(&self, gone: HashSet<&String>) {
        self.packs.lock().unwrap().retain(|id, _| !gone.contains(id));
        PACKS.lock().unwrap().retain(|(store, id)| *store != self.number || !gone.contains(id));
    }

    /// The index with all of its lists, so that it knows every key.
    async fn whole(&self) -> Result<Arc<Loaded>> {
        let st = self.state().await?;
        if self.read_lists(&st).await?.is_ok() {
            return Ok(st);
        }
        let st = self.reload(&st).await?;
        self.read_lists(&st).await??;
        Ok(st)
    }

    /// Read the lists of an index, unless they are in memory.
    async fn read_lists(&self, st: &Loaded) -> Result<std::result::Result<(), Gone>> {
        let read = async |name: String| match self.named("list", &name).await? {
            Some(bytes) => KeyList::parse(bytes).map(Some).map_err(perr),
            None => Ok(None),
        };
        Ok(match st.read_lists(read).await? {
            None => Ok(()),
            Some(gone) => Err(Gone(format!("list {gone}"))),
        })
    }

    /// The bytes of a pack, a list or a record, which its name is made of.
    async fn named(&self, what: &str, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(bytes) = self.inner.get_bytes(&pack_key(name)).await? else { return Ok(None) };
        if !has_content_name(name, &bytes) {
            return Err(StoreError::Store(format!("{what} {name} in the store does not hash to its name; refusing it")));
        }
        Ok(Some(bytes))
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
        let l = self.read_state(Some(seen)).await?;
        Ok(self.set(&mut s, l))
    }

    /// The store's format, as this process read it.
    pub async fn format(&self) -> Result<u32> {
        Ok(self.state().await?.format)
    }

    /// The index in full, as this process read it: every pack with its keys, and all that waits to
    /// be deleted.
    pub async fn index(&self) -> Result<PackIndex> {
        let st = self.whole().await?;
        let (older, _) = self.older(&st.index).await?;
        let mut ix = st.in_full();
        ix.retired.splice(..0, older);
        Ok(ix)
    }

    /// This index for a build from before the lists, unless it has none.
    pub(crate) async fn in_full(&self, index: &str) -> Result<Option<PackIndex>> {
        let ix = PackIndex::parse(index)?;
        if ix.v == 1 {
            return Ok(None);
        }
        let ix = PackIndex { retired: vec![], older: None, ..ix };
        let st = Loaded::new(FORMAT, ix, None, self.state().await?.known());
        self.read_lists(&st).await??;
        Ok(Some(st.in_full()))
    }

    /// What was retired before the sets in this index, and the names of the records that say so.
    async fn older(&self, ix: &PackIndex) -> Result<(Vec<Retired>, Vec<String>)> {
        let (mut sets, mut records) = (vec![], vec![]);
        let mut next = ix.older.clone();
        while let Some(name) = next {
            // Only a repack deletes one, after what it says and those before it.
            let Some(bytes) = self.named("record", &name).await? else { break };
            let record = Older::parse(&bytes)?;
            sets.splice(..0, record.retired);
            records.push(name);
            next = record.older;
        }
        Ok((sets, records))
    }

    /// The dictionaries that the index lists.
    pub(crate) async fn dicts(&self) -> Result<Vec<String>> {
        Ok(self.state().await?.index.dicts.iter().cloned().collect())
    }

    /// Does the index, as this process read it, have this key?
    pub(crate) async fn has(&self, key: &str) -> Result<bool> {
        Ok(self.state().await?.has(key) || self.whole().await?.has(key))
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

    /// A pack, read and checked unless it is in memory. None if the store no longer has it.
    async fn pack(&self, id: &str) -> Result<Option<Arc<Pack>>> {
        let place = self.packs.lock().unwrap().entry(id.to_string()).or_default().clone();
        let mut place = place.lock().await;
        let p = match place.upgrade() {
            Some(p) => p,
            None => {
                let Some(bytes) = self.named("pack", id).await? else { return Ok(None) };
                let p = tokio::task::spawn_blocking(move || Pack::parse(bytes)).await.map_err(|e| StoreError::Store(e.to_string()))?;
                let p = Arc::new(p.map_err(perr)?);
                *place = Arc::downgrade(&p);
                p
            }
        };
        self.keep_pack(id, &p);
        Ok(Some(p))
    }

    /// This pack is used now.
    fn keep_pack(&self, id: &str, p: &Arc<Pack>) {
        let id = (self.number, id.to_string());
        let mut packs = PACKS.lock().unwrap();
        if packs.get(&id).is_none() {
            packs.put(id, p.clone(), p.in_memory().min(PACKS_BYTES / 2));
        }
    }

    /// An object as a pack has it.
    async fn read_in_pack(&self, p: &Pack, key: &str) -> Result<Option<String>> {
        let dict = match p.dictionary() {
            Some(d) => Some(self.dictionary(d).await?),
            None => None,
        };
        let body = p.get(key, dict.as_deref()).map_err(perr)?;
        body.map(|b| String::from_utf8(b).map_err(|_| StoreError::Store(format!("{key} is not text")))).transpose()
    }

    fn remember_ns(&self, h: &str, names: Arc<Names>, depth: usize) {
        let mut known = self.known.lock().unwrap();
        known.hashes.retain(|x| x != h);
        known.hashes.push_front(h.to_string());
        known.hashes.truncate(KNOWN_NAMESPACES);
        let size = nsdelta::in_memory(&names).min(NAMES_BYTES / 2);
        NAMES.lock().unwrap().put((known.number, h.to_string()), (names, depth), size);
    }

    /// The namespaces that a new one may be stored as a change from, unless it is one of them:
    /// (hash, names, links to a whole one).
    fn bases(&self, h: &str) -> Vec<(String, Arc<Names>, usize)> {
        let known = self.known.lock().unwrap();
        let mut names = NAMES.lock().unwrap();
        let of = |x: &String| names.get(&(known.number, x.clone())).map(|(n, d)| (x.clone(), n.clone(), *d));
        known.hashes.iter().filter(|x| *x != h).filter_map(of).collect()
    }

    /// Namespaces remembered from a write that failed may not have landed: never a base.
    fn forget_namespaces(&self) {
        let old = std::mem::take(&mut *self.known.lock().unwrap());
        NAMES.lock().unwrap().retain(|(known, _)| *known != old.number);
    }

    /// A namespace's names, following the chain of changes it is stored as. None if absent.
    pub(crate) async fn read_ns(&self, h: &str) -> Result<Option<(Arc<Names>, usize)>> {
        let id = (self.known.lock().unwrap().number, h.to_string());
        if let Some((n, d)) = NAMES.lock().unwrap().get(&id) {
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
        let change = (nsdelta::render_full(&names, &parts) == body).then(|| nsdelta::encode(&names, &parts, &self.bases(h))).flatten();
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
            // The packs of the index itself are the newest ones, and often enough.
            let mut id = st.pack_of(key);
            if id.is_none() {
                match self.read_lists(&st).await? {
                    Err(gone) if attempt == 1 => return Err(gone.into()),
                    _ => id = st.pack_of(key),
                }
            }
            if let Some(id) = id
                && let Some(p) = self.pack(id).await?
                && let Some(body) = self.read_in_pack(&p, key).await?
            {
                return Ok(Some((body, true)));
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
        let entry = PackEntry { size: bytes.len() as u64, keys };
        let mut objects = vec![(pack_key(&id), &bytes[..])];
        if !self.state().await?.index.dicts.contains(&dict.id) {
            objects.push((dict_key(&dict.id), &dict.bytes));
        }
        self.update_index(objects, |ix| {
            ix.take_out(&fold);
            ix.index.packs.insert(id.clone(), entry.clone());
            ix.index.dicts.insert(dict.id.clone());
            ix.retired.loose = retire_loose.clone();
        })
        .await?;
        self.let_go(fold.iter().collect());
        // This process reads what it just wrote without asking the store again.
        let parsed = Arc::new(Pack::parse(bytes).map_err(perr)?);
        let place = Arc::new(tokio::sync::Mutex::new(Arc::downgrade(&parsed)));
        self.packs.lock().unwrap().insert(id.clone(), place);
        self.keep_pack(&id, &parsed);
        Ok(id)
    }

    /// Store `objects` (by key), and change the index by compare-and-swap, reading it again after
    /// a conflict. Lists that the change makes are stored before the index names them.
    async fn update_index(&self, mut objects: Vec<(String, &[u8])>, change: impl Fn(&mut Draft)) -> Result<()> {
        let mut wrote = BTreeSet::new();
        for _ in 0..50 {
            let st = self.whole().await?;
            let mut ix = Draft::of(&st, now_ms());
            change(&mut ix);
            let new = ix.done(self.lists, &wrote)?;
            objects.extend(new.objects.iter().map(|(name, bytes)| (pack_key(name), &bytes[..])));
            futures::future::try_join_all(objects.iter().map(|(k, b)| self.inner.put_bytes_if_absent(k, b))).await?;
            objects = vec![];
            let body = serde_json::to_string(&new.index).map_err(|e| StoreError::Store(e.to_string()))?;
            if let Some(etag) = self.inner.put_if_match(INDEX_KEY, &body, st.etag.as_deref()).await? {
                self.set(&mut *self.state.lock().await, Loaded::new(st.format, new.index, Some(etag), new.lists));
                return Ok(());
            }
            wrote.extend(new.objects.into_iter().map(|(name, _)| name));
            self.reload(&st).await?;
        }
        Err(StoreError::Store(format!("{INDEX_KEY} is too contended; try again")))
    }

    /// Write objects as a pack, folding in the small packs once there are enough of them.
    /// The caller holds `writing`.
    async fn pack_objects(&self, mut objects: Vec<(String, Vec<u8>)>) -> Result<String> {
        let (mut st, mut again) = (self.whole().await?, true);
        let (fold, folded) = loop {
            let fold = Self::small_packs(&st);
            match self.unpack(&fold).await? {
                Ok(folded) => break (fold, folded),
                // Others took its place since this process read the index.
                Err(_) if again => {
                    again = false;
                    self.reload(&st).await?;
                    st = self.whole().await?;
                }
                Err(gone) => return Err(gone.into()),
            }
        };
        let have: HashSet<String> = objects.iter().map(|(k, _)| k.clone()).collect();
        objects.extend(folded.into_iter().filter(|(k, _)| !have.contains(k)));
        self.write_pack(objects, fold, vec![], true).await
    }

    /// Store objects a store service accepted (shadow_store::packhost), bodies as they are to
    /// be kept: those not in the index yet go into one new pack. Returns it and how many.
    pub(crate) async fn add_objects(&self, objects: Vec<(String, Vec<u8>)>) -> Result<(Option<String>, usize)> {
        let _w = self.writing.lock().await;
        let st = self.whole().await?;
        let mut seen = HashSet::new();
        let objects: Vec<(String, Vec<u8>)> = objects.into_iter().filter(|(k, _)| !st.has(k) && seen.insert(k.clone())).collect();
        if objects.is_empty() {
            return Ok((None, 0));
        }
        let n = objects.len();
        Ok((Some(self.pack_objects(objects).await?), n))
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
            } else if listed.as_ref().is_some_and(|st| st.has(k)) {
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
                        self.forget_namespaces();
                        self.send_packs(whole, s).await
                    }
                    r => r,
                }
            },
            async { if rest.is_empty() { Ok(vec![]) } else { self.inner.put_many(&rest).await } }
        );
        if let Err(e) = sent {
            self.forget_namespaces();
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
    fn small_packs(st: &Loaded) -> Vec<String> {
        let small: Vec<String> = st.packs().filter(|(_, size)| *size < SMALL_PACK).map(|(id, _)| id.clone()).collect();
        if small.len() >= MERGE_AT { small } else { vec![] }
    }

    /// Every object of these packs, once: two processes that wrote the same one each have it in
    /// their pack.
    async fn unpack(&self, ids: &[String]) -> Result<std::result::Result<Vec<(String, Vec<u8>)>, Gone>> {
        let (mut out, mut seen) = (vec![], HashSet::new());
        let packs: Vec<_> = ids.iter().map(|id| self.pack(id)).collect();
        let packs: Vec<Option<Arc<Pack>>> = futures::stream::iter(packs).buffered(PARALLEL_READS).try_collect().await?;
        for (id, p) in ids.iter().zip(packs) {
            let Some(p) = p else { return Ok(Err(Gone(format!("pack {id}")))) };
            let dict = match p.dictionary() {
                Some(d) => Some(self.dictionary(d).await?),
                None => None,
            };
            out.extend(p.all(dict.as_deref()).map_err(perr)?.into_iter().filter(|(k, _)| seen.insert(k.clone())));
        }
        Ok(Ok(out))
    }

    /// Pack every loose object and every pack into one pack, and retire what it replaces;
    /// then delete what was retired more than `grace_ms` ago. Only in a format 2 store.
    pub async fn repack(&self, grace_ms: i64) -> Result<RepackReport> {
        if self.inner.pack_support().await?.is_some() {
            return Err(StoreError::Config("this store keeps its own packs: it is repacked where it runs, not by a client".into()));
        }
        let _w = self.writing.lock().await;
        self.reload(&self.state().await?).await?;
        let st = self.whole().await?;
        if st.format < FORMAT {
            return Err(StoreError::Config(format!("this store is format {}; `shadow store upgrade` it first", st.format)));
        }
        let mut report = RepackReport::default();
        // Loose objects not packed yet (the ones already packed wait in `retired`).
        let mut loose: Vec<String> = vec![];
        for p in PACKED {
            loose.extend(self.inner.list(p).await?.into_iter().filter(|k| is_packed_key(k) && !st.has(k)));
        }
        let packs: Vec<String> = st.packs().map(|(id, _)| id.clone()).collect();
        if packs.len() > 1 || !loose.is_empty() {
            let mut objects = self.unpack(&packs).await??;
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
        let st = self.whole().await?;
        let (older, records) = self.older(&st.index).await?;
        let due: Vec<&Retired> = older.iter().chain(&st.index.retired).filter(|r| r.at <= cutoff).collect();
        if !due.is_empty() {
            let live: HashSet<&String> = st.packs().map(|(id, _)| id).chain(&st.index.lists).chain(&records).collect();
            for r in &due {
                for p in r.packs.iter().filter(|p| !live.contains(p)) {
                    if self.inner.delete(&pack_key(p)).await? {
                        report.packs_deleted += 1;
                    }
                }
                for l in r.lists.iter().filter(|l| !live.contains(l)) {
                    self.inner.delete(&pack_key(l)).await?;
                }
                for k in r.loose.iter().filter(|k| st.has(k)) {
                    if self.inner.delete(k).await? {
                        report.loose_deleted += 1;
                    }
                }
            }
            self.update_index(vec![], |ix| {
                // Unless another writer has made a new record meanwhile: that one names these.
                if ix.index.older == st.index.older {
                    ix.index.older = None;
                    ix.index.retired.splice(..0, older.iter().cloned());
                }
                ix.index.retired.retain(|r| !due.contains(&r));
            })
            .await?;
        }
        let ix = &self.state().await?.index;
        let (older, still) = self.older(ix).await?;
        for r in records.iter().filter(|r| !still.contains(r)) {
            self.inner.delete(&pack_key(r)).await?;
        }
        report.waiting = older.len() + ix.retired.len();
        Ok(report)
    }
}

/// Something that an index names and the store doesn't have. Mostly others took its place since the
/// index was read, and the one of now doesn't name it.
struct Gone(String);

impl From<Gone> for StoreError {
    fn from(Gone(what): Gone) -> StoreError {
        StoreError::Store(format!("{what} is in the index but not in the store"))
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
    s.update_index(vec![], |ix| {
        ix.index.dicts.insert(dict.id.clone());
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
    /// over threads, a bucket overlaps them). Packs are read at the same time too, and each one's
    /// objects in the order they have in it, so a block is decompressed once. A loose namespace,
    /// and what the store below lacks (packed since), as `get_body` finds it.
    async fn get_bodies(&self, keys: &[String]) -> Vec<Result<Option<String>>> {
        let st = self.whole().await.ok();
        let packs: Vec<Option<&str>> = keys.iter().map(|k| st.as_ref().and_then(|st| st.pack_of(k))).collect();
        let loose: Vec<usize> = (0..keys.len()).filter(|i| st.is_some() && !keys[*i].starts_with("ns/") && packs[*i].is_none()).collect();
        let mut out: Vec<Option<Result<Option<String>>>> = keys.iter().map(|_| None).collect();
        let ask: Vec<String> = loose.iter().map(|i| keys[*i].clone()).collect();
        for (i, r) in loose.into_iter().zip(self.inner.get_bodies(&ask).await) {
            if !(matches!(r, Ok(None)) && is_packed_key(&keys[i])) {
                out[i] = Some(r);
            }
        }
        let mut rest: Vec<(Option<&str>, &String, usize)> = (0..keys.len()).filter(|i| out[*i].is_none()).map(|i| (packs[i], &keys[i], i)).collect();
        rest.sort();
        let mut reads = vec![];
        for together in rest.chunk_by(|a, b| a.0.is_some() && a.0 == b.0) {
            reads.push(async move {
                let pack = match together[0].0 {
                    Some(id) => match self.pack(id).await {
                        Ok(p) => p,
                        Err(e) => return together.iter().map(|(_, _, i)| (*i, Err(e.clone()))).collect(),
                    },
                    None => None,
                };
                let mut got = Vec::with_capacity(together.len());
                for (_, k, i) in together {
                    let here = match &pack {
                        Some(p) if !k.starts_with("ns/") => self.read_in_pack(p, k).await,
                        _ => Ok(None),
                    };
                    let body = match here {
                        Ok(None) => self.get_body(k).await,
                        here => here,
                    };
                    got.push((*i, body));
                }
                got
            });
        }
        let read: Vec<Vec<(usize, Result<Option<String>>)>> = futures::stream::iter(reads).buffer_unordered(PARALLEL_READS).collect().await;
        for (i, r) in read.into_iter().flatten() {
            out[i] = Some(r);
        }
        out.into_iter().map(|r| r.expect("read above")).collect()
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
        if is_packed_key(key) && self.has(key).await? {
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
        let loose = keys.len();
        keys.extend(self.whole().await?.starting(prefix));
        if keys.len() > loose {
            keys.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
            keys.dedup();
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
        let st = self.whole().await?;
        let mut out = vec![false; items.len()];
        let mut others: Vec<(usize, (String, String))> = vec![];
        let mut objects: Vec<(String, Vec<u8>)> = vec![];
        let mut batch: HashSet<&str> = HashSet::new();
        for (i, (k, b)) in items.iter().enumerate() {
            if !is_packed_key(k) {
                others.push((i, (k.clone(), b.clone())));
            } else if !st.has(k) && batch.insert(k) {
                objects.push((k.clone(), self.encode_ns(k, b.clone()).into_bytes()));
                out[i] = true;
            }
        }
        if !objects.is_empty()
            && let Err(e) = self.pack_objects(objects).await
        {
            self.forget_namespaces();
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

/// Is an object under such a key what it should be: does it hash to its name, and is it a
/// dictionary, or a pack, a list or a record that can be read?
pub fn check_pack_object(key: &str, bytes: Vec<u8>) -> std::result::Result<(), String> {
    if !content_named(key).is_some_and(|name| has_content_name(name, &bytes)) {
        return Err(format!("{key}: does not hash to its name"));
    }
    if key.starts_with("dicts/") {
        return Ok(());
    }
    let read = match bytes.first_chunk() {
        Some(pack::MAGIC) => Pack::parse(bytes).map(|_| ()).map_err(|e| e.to_string()),
        Some(keylist::MAGIC) => KeyList::parse(bytes).and_then(|l| l.check()).map_err(|e| e.to_string()),
        _ => Older::parse(&bytes).map(|_| ()).map_err(|e| e.to_string()),
    };
    read.map_err(|e| format!("{key}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::MemoryStore;

    fn objects(tag: &str) -> Vec<(String, String)> {
        (0..3).map(|i| (format!("defs/{tag}{i}"), format!("the definition {tag}{i}"))).collect()
    }

    /// The packs of a store that are in memory now.
    fn in_memory(s: &PackedStore) -> Vec<Weak<Pack>> {
        let places: Vec<_> = s.packs.lock().unwrap().values().cloned().collect();
        places.iter().map(|p| p.try_lock().unwrap().clone()).filter(|p| p.upgrade().is_some()).collect()
    }

    #[tokio::test]
    async fn packs_leave_memory_when_another_took_their_objects_in_and_with_their_store() {
        let mem = Arc::new(MemoryStore::new());
        upgrade(mem.clone()).await.unwrap();
        let (writer, reader) = (PackedStore::new(mem.clone()), PackedStore::new(mem.clone()));
        for i in 0..MERGE_AT {
            writer.put_many(&objects(&format!("a{i}-"))).await.unwrap();
        }
        assert_eq!(reader.get_body("defs/a0-1").await.unwrap().unwrap(), "the definition a0-1");
        let (written, read) = (in_memory(&writer), in_memory(&reader));
        assert_eq!((written.len(), read.len()), (MERGE_AT, 1));
        writer.put_many(&objects("b")).await.unwrap();
        assert!(written.iter().all(|p| p.upgrade().is_none()));
        assert_eq!(in_memory(&writer).len(), 1, "all of them are in this one");
        // Another process finds out when it misses something.
        assert!(read[0].upgrade().is_some());
        assert_eq!(reader.get_body("defs/b1").await.unwrap().unwrap(), "the definition b1");
        assert!(read[0].upgrade().is_none());
        let last = in_memory(&reader);
        assert_eq!(last.len(), 1);
        drop(reader);
        assert!(last[0].upgrade().is_none());
        assert_eq!(in_memory(&writer).len(), 1, "another store's stay");
    }
}
