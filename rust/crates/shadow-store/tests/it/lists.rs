//! The lists of a store's index: the index stays small, and everyone finds every object, whoever
//! writes, repacks and deletes meanwhile.

use async_trait::async_trait;
use shadow_core::StoredObject;
use shadow_store::index::{Older, VERSION};
use shadow_store::keylist::{self, KeyList};
use shadow_store::latency::LatencyStore;
use shadow_store::pack::{self, Pack};
use shadow_store::packed::{INDEX_KEY, PACKED, PackIndex, PackedStore, SMALL_PACK, upgrade};
use shadow_store::{MemoryStore, ObjectStore, Result};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 33) % n as u64) as usize
    }

    fn text(&mut self, n: usize) -> String {
        const LETTERS: &[u8; 64] = b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ+-";
        (0..n).map(|_| char::from(LETTERS[self.below(64)])).collect()
    }

    fn key(&mut self) -> String {
        let hex = |rng: &mut Rng| (0..64).map(|_| char::from(b"0123456789abcdef"[rng.below(16)])).collect::<String>();
        match self.below(20) {
            0 => format!("defs/{}", self.text(9).replace('+', "_")),
            1 => format!("patches/sh2_{}", hex(self)),
            _ => format!("defs/sh2_{}", hex(self)),
        }
    }

    /// Objects of a few bytes.
    fn few(&mut self, n: usize) -> Vec<(String, String)> {
        (0..n).map(|_| (self.key(), self.text(20))).collect()
    }

    /// Objects that make a full pack.
    fn full(&mut self, n: usize) -> Vec<(String, String)> {
        let each = SMALL_PACK as usize * 3 / 2 / n;
        (0..n).map(|_| (self.key(), self.text(each))).collect()
    }
}

/// A store that takes a while for each request, so that those who use it at once get in each
/// other's way.
struct Slow {
    inner: Arc<MemoryStore>,
    rng: Mutex<Rng>,
}

impl Slow {
    async fn wait(&self) {
        let n = self.rng.lock().unwrap().below(5);
        for _ in 0..n {
            tokio::task::yield_now().await;
        }
    }
}

#[async_trait]
impl ObjectStore for Slow {
    async fn get(&self, key: &str) -> Result<Option<StoredObject>> {
        self.wait().await;
        self.inner.get(key).await
    }
    async fn get_bytes(&self, key: &str) -> Result<Option<Vec<u8>>> {
        self.wait().await;
        self.inner.get_bytes(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> Result<bool> {
        self.wait().await;
        self.inner.put_if_absent(key, body).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> Result<bool> {
        self.wait().await;
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> Result<Option<String>> {
        self.wait().await;
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> Result<Vec<String>> {
        self.wait().await;
        self.inner.list(prefix).await
    }
    async fn delete(&self, key: &str) -> Result<bool> {
        self.wait().await;
        self.inner.delete(key).await
    }
}

/// `packs/index` as it is stored.
async fn stored(s: &MemoryStore) -> PackIndex {
    PackIndex::parse(&s.get(INDEX_KEY).await.unwrap().unwrap().body).unwrap()
}

/// A new process finds these objects and no others, and each of what is under `packs/` is either
/// in use or waits to be deleted.
async fn holds(mem: &Arc<MemoryStore>, all: &BTreeMap<String, String>) {
    let s = PackedStore::new(mem.clone());
    let keys: Vec<String> = all.keys().cloned().collect();
    for (k, body) in keys.iter().zip(s.get_bodies(&keys).await) {
        assert_eq!(body.unwrap().as_ref(), all.get(k), "{k}");
    }
    let mut listed = vec![];
    for p in PACKED {
        listed.extend(s.list(p).await.unwrap());
    }
    listed.sort();
    assert_eq!(listed, keys);

    let (ix, full) = (stored(mem).await, s.index().await.unwrap());
    let mut used: BTreeSet<&String> = full.packs.keys().chain(&ix.lists).collect();
    assert_eq!(used.len(), full.packs.len() + ix.lists.len());
    used.extend(full.retired.iter().flat_map(|r| r.packs.iter().chain(&r.lists)));
    let mut listed_packs = ix.packs.len();
    for k in mem.list("packs/").await.unwrap().iter().filter(|k| *k != INDEX_KEY) {
        let (name, bytes) = (k.strip_prefix("packs/").unwrap(), mem.get_bytes(k).await.unwrap().unwrap());
        match bytes.first_chunk().unwrap() {
            pack::MAGIC => drop(Pack::parse(bytes).unwrap()),
            keylist::MAGIC => {
                let l = KeyList::parse(bytes).unwrap();
                l.check().unwrap();
                if ix.lists.contains(name) {
                    listed_packs += l.packs().len();
                }
            }
            // The records, one after another.
            _ => {
                Older::parse(&bytes).unwrap();
                continue;
            }
        }
        assert!(used.contains(&name.to_string()), "nobody will ever delete {name}");
    }
    assert_eq!(listed_packs, full.packs.len(), "each pack is in one place");
}

async fn format_2() -> Arc<MemoryStore> {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    mem
}

/// `LISTS_COUNT` histories from `LISTS_SEED` on.
#[tokio::test]
async fn whoever_writes_and_repacks_every_object_is_found() {
    let number = |name: &str, or: u64| std::env::var(name).map_or(or, |n| n.parse().unwrap());
    let from = number("LISTS_SEED", 1);
    for seed in from..from + number("LISTS_COUNT", 3) {
        let mut rng = Rng(seed);
        let mem = format_2().await;
        let slow = Arc::new(Slow { inner: mem.clone(), rng: Mutex::new(Rng(seed + 100)) });
        let process = || PackedStore::new(slow.clone());
        let mut all: BTreeMap<String, String> = BTreeMap::new();
        let mut processes: Vec<PackedStore> = (0..4).map(|_| process()).collect();
        for _ in 0..50 {
            let who = rng.below(processes.len());
            match rng.below(12) {
                0 => processes[who] = process(),
                1 => {
                    let grace = [0, 0, i64::MAX][rng.below(3)];
                    let r = processes[who].repack(grace).await.unwrap();
                    assert_eq!(r.waiting, processes[who].index().await.unwrap().retired.len());
                    assert!(grace > 0 || r.waiting == 0);
                }
                2 | 3 => {
                    let n = 1 + rng.below(100);
                    let items = rng.full(n);
                    assert!(processes[who].put_many(&items).await.unwrap().iter().all(|w| *w));
                    all.extend(items);
                }
                // Several at once, who also write some of the same.
                4..=6 => {
                    let n = 1 + rng.below(20);
                    let same = rng.few(n);
                    let items: Vec<Vec<(String, String)>> = processes
                        .iter()
                        .map(|_| {
                            let n = [1, 5, 300][rng.below(3)];
                            [rng.few(n), same.clone()].concat()
                        })
                        .collect();
                    let writes = processes.iter().zip(&items).map(|(p, items)| p.put_many(items));
                    futures::future::try_join_all(writes).await.unwrap();
                    all.extend(items.into_iter().flatten());
                }
                _ => {
                    let n = 1 + rng.below(8);
                    let items = rng.few(n);
                    processes[who].put_many(&items).await.unwrap();
                    all.extend(items);
                }
            }
            // One that may have read the index long ago.
            let reader = &processes[rng.below(processes.len())];
            for (k, body) in all.iter().skip(rng.below(all.len().max(1))).step_by(97).take(5) {
                assert_eq!(reader.get_body(k).await.unwrap().as_ref(), Some(body), "seed {seed}, {k}");
            }
            assert_eq!(reader.get_body(&rng.key()).await.unwrap(), None);
        }
        holds(&mem, &all).await;
    }
}

/// A process that has not read anything yet, and the requests that it makes.
fn fresh(mem: &Arc<MemoryStore>) -> (PackedStore, Arc<LatencyStore>) {
    let net = Arc::new(LatencyStore::new(mem.clone(), Duration::ZERO));
    (PackedStore::new(net.clone()), net)
}

#[tokio::test]
async fn the_index_stays_small_and_a_new_object_is_found_without_the_lists() {
    let mem = format_2().await;
    let s = PackedStore::new(mem.clone());
    let mut rng = Rng(5);
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    let first = rng.few(5);
    let mut last = first.clone();
    all.extend(last.clone());
    s.put_many(&last).await.unwrap();
    assert_eq!(stored(&mem).await.v, 1, "every build reads an index that needs no lists");
    // Edits, and now and then a whole library.
    for i in 0..300 {
        last = match i % 30 {
            29 => rng.full(600),
            _ => rng.few(5),
        };
        s.put_many(&last).await.unwrap();
        all.extend(last.clone());
        let size = mem.get(INDEX_KEY).await.unwrap().unwrap().body.len();
        assert!(size < 50_000, "{size} bytes after {i} changes");
    }
    let ix = stored(&mem).await;
    assert_eq!(ix.v, VERSION);
    assert!((1..=4).contains(&ix.lists.len()), "{} lists for 10 full packs and a small one", ix.lists.len());
    assert!(ix.older.is_some(), "the names of what was folded are in a record");
    assert!(s.index().await.unwrap().retired.iter().map(|r| r.packs.len()).sum::<usize>() > 250);
    holds(&mem, &all).await;

    last = rng.few(5);
    s.put_many(&last).await.unwrap();
    let (s, net) = fresh(&mem);
    s.get_body(&last[0].0).await.unwrap().unwrap();
    assert_eq!(net.counts().gets, 3, "the format, the index and the pack");
    s.get_body(&first[0].0).await.unwrap().unwrap();
    assert_eq!(net.counts().gets as usize, 3 + ix.lists.len() + 1, "the lists and another pack");
    s.get_body(&first[1].0).await.unwrap().unwrap();
    assert_eq!(net.counts().gets as usize, 3 + ix.lists.len() + 1);

    // Repacked, all of it is one pack, and nothing else is left.
    all.extend(last);
    let r = s.repack(0).await.unwrap();
    assert_eq!((r.packs_before, r.objects, r.waiting), (s.index().await.unwrap().packs.len() + r.packs_before - 1, all.len(), 0));
    assert_eq!(mem.list("packs/").await.unwrap().len(), 3, "the index, a list and a pack");
    holds(&mem, &all).await;
}

/// The store as a build from before the lists has it: every pack is in the index itself.
async fn without_lists(mem: &Arc<MemoryStore>) {
    let mut ix = PackedStore::new(mem.clone()).index().await.unwrap();
    ix.retired.iter_mut().for_each(|r| r.lists.clear());
    for k in mem.list("packs/").await.unwrap() {
        if k == INDEX_KEY || mem.get_bytes(&k).await.unwrap().unwrap().starts_with(keylist::MAGIC) {
            mem.delete(&k).await.unwrap();
        }
    }
    mem.put_if_absent(INDEX_KEY, &serde_json::to_string(&ix).unwrap()).await.unwrap();
}

#[tokio::test]
async fn an_index_without_lists_gets_them_with_the_next_change() {
    let mem = format_2().await;
    let old = PackedStore::new(mem.clone());
    let mut rng = Rng(9);
    let mut all: BTreeMap<String, String> = BTreeMap::new();
    for i in 0..12 {
        let items = if i % 4 == 0 { rng.full(300) } else { rng.few(100) };
        old.put_many(&items).await.unwrap();
        all.extend(items);
    }
    without_lists(&mem).await;
    let before = stored(&mem).await;
    assert_eq!((before.v, before.packs.len(), before.lists.len()), (1, 4, 0));
    holds(&mem, &all).await;
    // One that read the index before.
    let reader = PackedStore::new(mem.clone());
    reader.get_body(all.keys().next().unwrap()).await.unwrap();

    let new = rng.few(3);
    PackedStore::new(mem.clone()).put_many(&new).await.unwrap();
    all.extend(new.clone());
    let ix = stored(&mem).await;
    assert_eq!((ix.v, ix.packs.len(), ix.lists.len()), (VERSION, 1, 2), "a list for the full packs, one for the small pack with many keys");
    holds(&mem, &all).await;
    assert_eq!(reader.get_body(&new[0].0).await.unwrap().as_ref(), Some(&new[0].1));
}

#[tokio::test]
async fn a_list_that_is_damaged_or_gone_is_told() {
    let mem = format_2().await;
    let mut rng = Rng(11);
    let items = rng.few(400);
    PackedStore::new(mem.clone()).put_many(&items).await.unwrap();
    let key = format!("packs/{}", stored(&mem).await.lists.first().unwrap());
    let mut bytes = mem.get_bytes(&key).await.unwrap().unwrap();
    mem.delete(&key).await.unwrap();
    let fails = async || PackedStore::new(mem.clone()).get_body(&items[0].0).await.unwrap_err().to_string();
    let gone = fails().await;
    assert!(gone.contains("list sh2_") && gone.contains("is in the index but not in the store"), "{gone}");
    bytes[100] ^= 1;
    mem.put_bytes_if_absent(&key, &bytes).await.unwrap();
    let damaged = fails().await;
    assert!(damaged.contains("list sh2_") && damaged.contains("does not hash to its name"), "{damaged}");
}
