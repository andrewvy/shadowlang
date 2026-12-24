//! The index of a store that keeps its code in packs: which pack has each object, and what a
//! repack may delete (see "The index" in docs/storage.md).
//!
//! `packs/index` is the one object of format 2 that changes. Every command reads it and every
//! write replaces it, so it stays small however much a store holds:
//!
//!   packs    the newest packs, with their keys. Once those have more than INDEX_KEYS, some go
//!            into a list;
//!   lists    all the others are in lists (shadow_store::keylist), which never change. A pack
//!            that is full has a place there for good, and a small one with many keys has a list
//!            of its own until it is folded into another. MERGE_AT lists of about the same length
//!            become one, so there are never many, and a key is written again only each time its
//!            list grows eightfold;
//!   retired  what others took the place of. Once that is more than MOST_RETIRED names they go
//!            into a record ([`Older`]), which names the record before it.
//!
//! An index without lists and records is version 1, which every build reads that knows packs.

use crate::keylist::{Key, KeyList};
use crate::pack::content_name;
use crate::packed::{INDEX_KEY, MERGE_AT, SMALL_PACK};
use crate::{Result, StoreError};
use futures::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::future::Future;
use std::sync::Arc;
use tokio::sync::OnceCell;

/// The version of an index with lists.
pub const VERSION: u32 = 2;
/// How many keys the index has itself at most: about 20 KB of them.
const INDEX_KEYS: usize = 256;
/// How many names of retired objects the index has at most.
const MOST_RETIRED: usize = 256;
/// Lists read at once.
const PARALLEL_READS: usize = 16;

/// `packs/index`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct PackIndex {
    pub v: u32,
    /// Dictionaries uploaded as `dicts/<sha256>`, so a writer uploads each once.
    #[serde(default)]
    pub dicts: BTreeSet<String>,
    /// The packs that are in no list.
    #[serde(default)]
    pub packs: BTreeMap<String, PackEntry>,
    /// The lists that have the others, each stored as `packs/<sha256>`.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub lists: BTreeSet<String>,
    /// Packs and loose objects whose contents are in a live pack, and lists whose packs are in
    /// another, to delete once the grace period has passed (`shadow store repack`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub retired: Vec<Retired>,
    /// The record of what was retired before that, stored as `packs/<sha256>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<String>,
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
    pub lists: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub loose: Vec<String>,
}

impl Retired {
    fn names(&self) -> usize {
        self.packs.len() + self.lists.len() + self.loose.len()
    }
}

/// What was retired before the sets in the index. It never changes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Older {
    pub v: u32,
    pub retired: Vec<Retired>,
    /// The record before this one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub older: Option<String>,
}

impl Older {
    pub fn parse(bytes: &[u8]) -> Result<Older> {
        let r: Older = serde_json::from_slice(bytes).map_err(|e| StoreError::Store(format!("not a record of retired packs: {e}")))?;
        if r.v != 1 {
            return Err(StoreError::Store(format!("a record of retired packs has version {}, newer than this build reads; update shadow", r.v)));
        }
        Ok(r)
    }
}

impl PackIndex {
    pub fn parse(body: &str) -> Result<PackIndex> {
        let ix: PackIndex = serde_json::from_str(body).map_err(|e| StoreError::Store(format!("{INDEX_KEY} is not a pack index: {e}")))?;
        if !(1..=VERSION).contains(&ix.v) {
            return Err(StoreError::Store(format!("{INDEX_KEY} is version {}, newer than this build reads; update shadow", ix.v)));
        }
        Ok(ix)
    }
}

/// A list by its name.
type Named = (String, Arc<KeyList>);

/// The index as it was read or written, with the etag that the next compare-and-swap compares.
pub(crate) struct Loaded {
    pub format: u32,
    /// Without its packs, whose keys are most of it: a store keeps this for as long as it is open.
    pub index: PackIndex,
    pub etag: Option<String>,
    /// The packs that the index has itself.
    own: KeyList,
    /// Lists that were in memory already.
    known: Vec<Named>,
    /// All lists, once something asked for a key that `own` doesn't have. The longest first: that
    /// is where a key most likely is.
    lists: OnceCell<Vec<Named>>,
}

impl Loaded {
    pub fn new(format: u32, mut index: PackIndex, etag: Option<String>, mut known: Vec<Named>) -> Loaded {
        let packs = std::mem::take(&mut index.packs);
        let own = KeyList::of(packs.iter().map(|(name, p)| (name.as_str(), p.size, p.keys.as_slice())));
        known.retain(|(name, _)| index.lists.contains(name));
        let whole = known.len() == index.lists.len();
        let lists = OnceCell::new_with(whole.then(|| longest_first(std::mem::take(&mut known))));
        Loaded { format, index, etag, own, known, lists }
    }

    /// Read the lists that aren't in memory. Answers the name of one that is gone, if one is:
    /// another writer has replaced it since this index was read.
    pub async fn read_lists<F>(&self, read: impl Fn(String) -> F) -> Result<Option<String>>
    where
        F: Future<Output = Result<Option<KeyList>>>,
    {
        // Where there is no list, there is either its name or what went wrong.
        type Without = std::result::Result<String, StoreError>;
        let one = async |name: &String| match self.known.iter().find(|(known, _)| known == name) {
            Some(known) => Ok(known.clone()),
            None => match read(name.clone()).await {
                Ok(Some(l)) => Ok((name.clone(), Arc::new(l))),
                Ok(None) => Err(Ok(name.clone())),
                Err(e) => Err(Err(e)),
            },
        };
        let all = async || {
            let reads = futures::stream::iter(self.index.lists.iter().map(one));
            Ok::<_, Without>(longest_first(reads.buffer_unordered(PARALLEL_READS).try_collect().await?))
        };
        match self.lists.get_or_try_init(all).await {
            Ok(_) => Ok(None),
            Err(without) => without.map(Some),
        }
    }

    /// The packs of the index itself, and the lists once they are in memory. All that is below
    /// goes by those.
    fn parts(&self) -> impl Iterator<Item = &KeyList> {
        std::iter::once(&self.own).chain(self.lists.get().into_iter().flatten().map(|(_, l)| &**l))
    }

    /// The pack that has this object.
    pub fn pack_of(&self, key: &str) -> Option<&str> {
        let key = Key::of(key);
        self.parts().find_map(|l| l.pack_of(&key))
    }

    pub fn has(&self, key: &str) -> bool {
        self.pack_of(key).is_some()
    }

    /// The keys that start like this. One that two packs hold may be there twice.
    pub fn starting(&self, prefix: &str) -> Vec<String> {
        self.parts().flat_map(|l| l.starting(prefix)).map(|(key, _)| key).collect()
    }

    /// The names of the packs, and their bytes as stored.
    pub fn packs(&self) -> impl Iterator<Item = &(String, u64)> {
        self.parts().flat_map(|l| l.packs())
    }

    /// The lists in memory, for the index that comes after this one.
    pub fn known(&self) -> Vec<Named> {
        self.lists.get().unwrap_or(&self.known).clone()
    }

    /// The index as version 1 has it: every pack with its keys, and no lists.
    pub fn in_full(&self) -> PackIndex {
        PackIndex { v: 1, packs: self.parts().flat_map(entries).collect(), lists: BTreeSet::new(), older: None, ..self.index.clone() }
    }
}

fn longest_first(mut lists: Vec<Named>) -> Vec<Named> {
    lists.sort_by_key(|(_, l)| std::cmp::Reverse(l.len()));
    lists
}

/// The packs of a list, each with its keys.
fn entries(list: &KeyList) -> BTreeMap<String, PackEntry> {
    let mut packs: BTreeMap<String, PackEntry> = list.packs().iter().map(|(name, size)| (name.clone(), PackEntry { size: *size, keys: vec![] })).collect();
    for (key, pack) in list.starting("") {
        if let Some(p) = packs.get_mut(pack) {
            p.keys.push(key);
        }
    }
    packs
}

/// The index while it changes.
pub(crate) struct Draft<'a> {
    was: &'a Loaded,
    pub index: PackIndex,
    lists: BTreeMap<String, Arc<KeyList>>,
    /// What this change takes the place of.
    pub retired: Retired,
}

/// A changed index, to be stored once its new lists are.
pub(crate) struct Changed {
    pub index: PackIndex,
    /// All its lists.
    pub lists: Vec<Named>,
    /// What it names that the store doesn't have yet: lists, and a record.
    pub objects: Vec<(String, Vec<u8>)>,
}

impl Draft<'_> {
    /// `was` has all its lists.
    pub fn of(was: &Loaded, now: i64) -> Draft<'_> {
        let index = PackIndex { packs: entries(&was.own), ..was.index.clone() };
        Draft { was, index, lists: was.known().into_iter().collect(), retired: Retired { at: now, ..Default::default() } }
    }

    /// Another pack has the objects of these.
    pub fn take_out(&mut self, packs: &[String]) {
        let gone: HashSet<String> = packs.iter().cloned().collect();
        self.retired.packs.extend(gone.iter().filter(|p| self.index.packs.remove(*p).is_some()).cloned());
        for (name, l) in std::mem::take(&mut self.lists) {
            let out: Vec<String> = l.packs().iter().map(|(pack, _)| pack).filter(|p| gone.contains(*p)).cloned().collect();
            if out.is_empty() {
                self.lists.insert(name, l);
            } else if out.len() < l.packs().len() {
                self.put(KeyList::merged([&*l], &gone));
            }
            self.retired.packs.extend(out);
        }
        self.retired.packs.sort();
    }

    fn put(&mut self, l: KeyList) {
        self.lists.insert(content_name(l.bytes()), Arc::new(l));
    }

    /// Move packs into a list.
    fn list(&mut self, packs: &[String]) {
        let packs: Vec<(&String, PackEntry)> = packs.iter().filter_map(|p| Some((p, self.index.packs.remove(p)?))).collect();
        if !packs.is_empty() {
            self.put(KeyList::of(packs.iter().map(|(name, p)| (name.as_str(), p.size, p.keys.as_slice()))));
        }
    }

    /// Keep the index small: packs go into lists, and many lists become one.
    fn settle(&mut self) {
        // A full pack is never folded into another, so it can stay in its list.
        let full: Vec<String> = self.index.packs.iter().filter(|(_, p)| p.size >= SMALL_PACK).map(|(name, _)| name.clone()).collect();
        self.list(&full);
        // The others go one by one, each into its own list: those that have the most keys, until few are left.
        while self.index.packs.values().map(|p| p.keys.len()).sum::<usize>() > INDEX_KEYS {
            let most = self.index.packs.iter().max_by_key(|(_, p)| p.keys.len()).map(|(name, _)| name.clone());
            self.list(most.as_slice());
        }
        while let Some(alike) = self.alike() {
            let alike: Vec<Arc<KeyList>> = alike.iter().filter_map(|name| self.lists.remove(name)).collect();
            self.put(KeyList::merged(alike.iter().map(|l| &**l), &HashSet::new()));
        }
    }

    /// Lists to make one of: those of about the same length (by powers of eight), once there are
    /// MERGE_AT. Not one with a small pack, which it loses soon.
    fn alike(&self) -> Option<Vec<String>> {
        let mut alike: BTreeMap<u32, Vec<String>> = BTreeMap::new();
        for (name, l) in self.lists.iter().filter(|(_, l)| l.packs().iter().all(|(_, size)| *size >= SMALL_PACK)) {
            alike.entry(l.len().max(1).ilog2() / 3).or_default().push(name.clone());
        }
        alike.into_values().find(|names| names.len() >= MERGE_AT)
    }

    /// The change is made. `lists`: may the index have lists, if it has none so far? `wrote`: what
    /// this change stored for an index that another writer then changed first.
    pub fn done(mut self, lists: bool, wrote: &BTreeSet<String>) -> Result<Changed> {
        let lists = lists || self.was.index.v > 1;
        if lists {
            self.settle();
        }
        let stored: BTreeSet<&String> = self.was.index.lists.iter().chain(wrote).collect();
        let new = self.lists.iter().filter(|(name, _)| !stored.contains(name));
        let mut objects: Vec<(String, Vec<u8>)> = new.map(|(name, l)| (name.clone(), l.bytes().to_vec())).collect();
        self.retired.lists = stored.into_iter().filter(|name| !self.lists.contains_key(*name)).cloned().collect();
        let mut index = self.index;
        if self.retired.names() > 0 {
            index.retired.push(self.retired);
        }
        if lists && index.retired.iter().map(Retired::names).sum::<usize>() > MOST_RETIRED {
            let record = Older { v: 1, retired: std::mem::take(&mut index.retired), older: index.older.take() };
            let bytes = serde_json::to_vec(&record).map_err(|e| StoreError::Store(e.to_string()))?;
            let name = content_name(&bytes);
            index.older = Some(name.clone());
            objects.push((name, bytes));
        }
        index.lists = self.lists.keys().cloned().collect();
        let first = index.lists.is_empty() && index.older.is_none() && index.retired.iter().all(|r| r.lists.is_empty());
        index.v = if first { 1 } else { VERSION };
        Ok(Changed { index, lists: self.lists.into_iter().collect(), objects })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(size: u64, keys: &[&str]) -> PackEntry {
        PackEntry { size, keys: keys.iter().map(|k| k.to_string()).collect() }
    }

    #[test]
    fn an_index_is_the_same_once_read() {
        let packs = BTreeMap::from([("p1".into(), entry(10, &["defs/a", "defs/c", "ns/x"])), ("p2".into(), entry(20, &["defs/b"]))]);
        let retired = vec![Retired { at: 7, packs: vec!["p0".into()], loose: vec!["defs/a".into()], ..Default::default() }];
        let ix = PackIndex { v: 1, dicts: BTreeSet::from(["d".into()]), packs, retired, ..Default::default() };
        let l = Loaded::new(2, ix.clone(), None, vec![]);
        assert_eq!(l.in_full(), ix);
        let packs = ["defs/a", "defs/b", "defs/c", "ns/x", "defs/", "defs/bb", "patches/a"].map(|k| l.pack_of(k));
        assert_eq!(packs, [Some("p1"), Some("p2"), Some("p1"), Some("p1"), None, None, None]);
        assert_eq!(l.packs().cloned().collect::<Vec<_>>(), [("p1".to_string(), 10), ("p2".to_string(), 20)]);
        assert_eq!(l.starting("defs/"), ["defs/a", "defs/b", "defs/c"]);
        // A change that changes nothing.
        let same = Draft::of(&l, 8).done(false, &BTreeSet::new()).unwrap();
        assert_eq!((same.index, same.lists.len(), same.objects.len()), (ix, 0, 0));
    }

    #[test]
    fn an_index_from_before_the_lists_reads_as_it_did() {
        let old = r#"{"v":1,"dicts":["d"],"packs":{"p":{"size":3,"keys":["defs/a"]}},"retired":[{"at":5,"packs":["q"]}]}"#;
        assert_eq!(serde_json::to_string(&PackIndex::parse(old).unwrap()).unwrap(), old);
        assert!(PackIndex::parse(r#"{"v":3}"#).unwrap_err().to_string().contains("version 3, newer than this build reads; update shadow"));
    }
}
