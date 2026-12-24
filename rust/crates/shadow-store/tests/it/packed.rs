//! Format 2 stores: objects in packs behind the ObjectStore every consumer uses.

use shadow_store::check::check_store;
use shadow_store::latency::LatencyStore;
use shadow_store::pack::content_name;
use shadow_store::packed::{FORMAT_KEY, INDEX_KEY, MERGE_AT, PackIndex, PackedStore, read_format, upgrade};
use shadow_store::{DirStore, MemoryStore, ObjectStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use std::time::Duration;

fn objects(tag: &str, n: usize) -> Vec<(String, String)> {
    (0..n).map(|i| (format!("defs/{tag}{i:04}"), format!(r#"{{"v":1,"def":{{"kind":"fn","n":"{tag}{i}"}}}}"#))).collect()
}

async fn index(s: &dyn ObjectStore) -> PackIndex {
    serde_json::from_str(&s.get(INDEX_KEY).await.unwrap().unwrap().body).unwrap()
}

/// A memory store, the counting layer over it, and a PackedStore over that.
fn layered() -> (Arc<MemoryStore>, Arc<LatencyStore>, PackedStore) {
    let mem = Arc::new(MemoryStore::new());
    let net = Arc::new(LatencyStore::new(mem.clone(), Duration::ZERO));
    let packed = PackedStore::new(net.clone());
    (mem, net, packed)
}

#[tokio::test]
async fn a_format_1_store_is_left_as_it_is() {
    let (mem, _, s) = layered();
    let items = objects("a", 3);
    assert_eq!(s.put_many(&items).await.unwrap(), vec![true; 3]);
    assert_eq!(mem.get("defs/a0001").await.unwrap().unwrap().body, items[1].1);
    assert!(mem.list("packs/").await.unwrap().is_empty());
    assert_eq!(s.format().await.unwrap(), 1);
    assert!(check_store(&s, 8, true).await.iter().all(|c| c.ok));
}

#[tokio::test]
async fn upgrade_packs_loose_objects_and_reads_come_from_the_pack() {
    let mem = Arc::new(MemoryStore::new());
    let items = objects("a", 40);
    mem.put_many(&items).await.unwrap();
    mem.put_if_absent("refs/ns/main", "{}").await.unwrap();
    let r = upgrade(mem.clone()).await.unwrap().expect("upgraded");
    assert_eq!((r.objects, r.loose_packed, r.packs_before), (40, 40, 0));
    assert_eq!(read_format(mem.as_ref()).await.unwrap(), 2);
    assert!(upgrade(mem.clone()).await.unwrap().is_none(), "twice changes nothing");
    let ix = index(mem.as_ref()).await;
    assert_eq!(ix.packs.len(), 1);
    assert_eq!(ix.retired.len(), 1, "the loose copies wait for the grace period");

    // Reading through a fresh process: two requests for the whole codebase (format and index
    // together, then the pack), whatever is asked.
    let net = Arc::new(LatencyStore::new(mem.clone(), Duration::ZERO));
    let s = PackedStore::new(net.clone());
    for (k, b) in &items {
        assert_eq!(&s.get(k).await.unwrap().unwrap().body, b);
    }
    assert_eq!(net.counts().gets, 3, "meta/format, packs/index, the pack");
    assert_eq!(s.get("defs/none").await.unwrap(), None);
    // The pack is named by its bytes, and the dictionary it needs was uploaded once.
    let id = ix.packs.keys().next().unwrap().clone();
    assert_eq!(content_name(&mem.get_bytes(&format!("packs/{id}")).await.unwrap().unwrap()), id);
    assert_eq!(ix.dicts.len(), 1);
    assert!(mem.get_bytes(&format!("dicts/{}", ix.dicts.iter().next().unwrap())).await.unwrap().is_some());
    // Everything else reads as before.
    assert_eq!(s.get("refs/ns/main").await.unwrap().unwrap().body, "{}");
    let listed = s.list("defs/").await.unwrap();
    assert_eq!(listed.len(), 40);
}

#[tokio::test]
async fn put_many_writes_one_pack_and_the_index() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let net = Arc::new(LatencyStore::new(mem.clone(), Duration::ZERO));
    let s = PackedStore::new(net.clone());
    let mut items = objects("b", 30);
    items.push(("refs/ns/x".into(), "ptr".into()));
    items.push(items[0].clone());
    net.reset();
    let w = s.put_many(&items).await.unwrap();
    assert_eq!(&w[..30], &[true; 30]);
    assert!(w[30], "a pointer is written loose");
    assert!(!w[31], "a key twice in one batch is written once");
    // The pack, the index (the dictionary went up with the upgrade), the loose pointer.
    assert_eq!(net.counts().puts, 3);
    net.reset();
    s.put_many(&objects("b2", 3)).await.unwrap();
    assert_eq!(net.counts().puts, 2, "the pack and the index");
    assert_eq!(mem.get("refs/ns/x").await.unwrap().unwrap().body, "ptr");
    assert!(mem.get("defs/b0000").await.unwrap().is_none(), "not loose");
    // Written again: already there.
    assert_eq!(s.put_many(&items[..2]).await.unwrap(), vec![false, false]);
    assert!(!s.put_if_absent("defs/b0003", "other").await.unwrap());
    // Another process reads it all.
    let other = PackedStore::new(mem.clone());
    assert_eq!(other.get("defs/b0007").await.unwrap().unwrap().body, items[7].1);
}

#[tokio::test]
async fn writers_racing_on_the_index_both_land_and_a_stale_reader_catches_up() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let (a, b, reader) = (PackedStore::new(mem.clone()), PackedStore::new(mem.clone()), PackedStore::new(mem.clone()));
    // The reader reads the index before either write.
    assert_eq!(reader.get("defs/c0000").await.unwrap(), None);
    a.format().await.unwrap();
    b.format().await.unwrap();
    let (c, d) = (objects("c", 5), objects("d", 5));
    let (ra, rb) = tokio::join!(a.put_many(&c), b.put_many(&d));
    ra.unwrap();
    rb.unwrap();
    assert_eq!(index(mem.as_ref()).await.packs.len(), 2, "the second compare-and-swap read the index again");
    for (k, body) in objects("c", 5).into_iter().chain(objects("d", 5)) {
        assert_eq!(reader.get(&k).await.unwrap().unwrap().body, body, "{k}");
    }
    // Both had these, and neither knew: they are in two packs, and loose as well.
    let both = objects("e", 2);
    let (ra, rb) = tokio::join!(a.put_many(&both), b.put_many(&both));
    assert_eq!((ra.unwrap(), rb.unwrap()), (vec![true; 2], vec![true; 2]));
    mem.put_many(&both).await.unwrap();
    let fresh = PackedStore::new(mem.clone());
    assert_eq!(fresh.list("defs/e").await.unwrap(), ["defs/e0000", "defs/e0001"]);
    assert_eq!(fresh.list("defs/").await.unwrap().len(), 12);
    assert!(fresh.list("refs/").await.unwrap().is_empty());
}

#[tokio::test]
async fn small_packs_are_folded_together() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let s = PackedStore::new(mem.clone());
    for i in 0..MERGE_AT {
        s.put_many(&objects(&format!("e{i}"), 3)).await.unwrap();
    }
    assert_eq!(index(mem.as_ref()).await.packs.len(), MERGE_AT);
    s.put_many(&objects("f", 3)).await.unwrap();
    let ix = index(mem.as_ref()).await;
    assert_eq!(ix.packs.len(), 1, "the ninth write folded in the eight small packs");
    assert_eq!(ix.retired.last().unwrap().packs.len(), MERGE_AT);
    let fresh = PackedStore::new(mem.clone());
    for i in 0..MERGE_AT {
        for (k, b) in objects(&format!("e{i}"), 3) {
            assert_eq!(fresh.get(&k).await.unwrap().unwrap().body, b);
        }
    }
}

#[tokio::test]
async fn repack_merges_then_deletes_after_the_grace_period() {
    let mem = Arc::new(MemoryStore::new());
    mem.put_many(&objects("g", 10)).await.unwrap();
    upgrade(mem.clone()).await.unwrap();
    let s = PackedStore::new(mem.clone());
    s.put_many(&objects("h", 10)).await.unwrap();
    // Written by an older build after the upgrade: loose.
    mem.put_if_absent("defs/old", "old").await.unwrap();
    let r = s.repack(3_600_000).await.unwrap();
    assert_eq!((r.packs_before, r.objects, r.packs_deleted, r.loose_deleted), (2, 21, 0, 0));
    assert_eq!(index(mem.as_ref()).await.packs.len(), 1);
    assert!(mem.get("defs/g0000").await.unwrap().is_some(), "still inside the grace period");
    // With no grace left, what was retired goes; everything still reads.
    let r = s.repack(0).await.unwrap();
    assert!(r.pack.is_none(), "nothing left to pack");
    assert_eq!(r.loose_deleted, 11);
    assert_eq!(r.packs_deleted, 2);
    assert_eq!(r.waiting, 0);
    assert!(mem.list("defs/").await.unwrap().is_empty());
    assert_eq!(mem.list("packs/").await.unwrap().len(), 2, "one pack and the index");
    let fresh = PackedStore::new(mem.clone());
    for (k, b) in objects("g", 10).into_iter().chain(objects("h", 10)) {
        assert_eq!(fresh.get(&k).await.unwrap().unwrap().body, b);
    }
    assert_eq!(fresh.get("defs/old").await.unwrap().unwrap().body, "old");
}

/// Two processes that wrote the same definition at the same time each have it in their pack.
#[tokio::test]
async fn an_object_that_two_packs_hold_is_repacked_once() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let (a, b) = (PackedStore::new(mem.clone()), PackedStore::new(mem.clone()));
    let (ra, rb) = (a.format().await.unwrap(), b.format().await.unwrap());
    assert_eq!((ra, rb), (2, 2), "both know the index");
    for (s, own) in [(&a, "a"), (&b, "b")] {
        s.put_many(&[objects("both", 2), objects(own, 1)].concat()).await.unwrap();
    }
    assert_eq!(index(mem.as_ref()).await.packs.len(), 2);
    let r = b.repack(0).await.unwrap();
    assert_eq!((r.packs_before, r.objects), (2, 4));
    assert_eq!(PackedStore::new(mem.clone()).list("defs/").await.unwrap().len(), 4);
}

/// A process that runs for longer than the grace period knows packs that are deleted by now.
#[tokio::test]
async fn a_write_after_a_repack_folds_the_packs_there_are() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let (long, other) = (PackedStore::new(mem.clone()), PackedStore::new(mem.clone()));
    for i in 0..MERGE_AT {
        other.put_many(&objects(&format!("j{i}"), 2)).await.unwrap();
    }
    long.format().await.unwrap();
    other.repack(0).await.unwrap();
    long.put_many(&objects("k", 2)).await.unwrap();
    assert_eq!(PackedStore::new(mem.clone()).list("defs/").await.unwrap().len(), 2 * MERGE_AT + 2);
}

#[tokio::test]
async fn a_pack_that_does_not_match_its_name_is_refused() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    PackedStore::new(mem.clone()).put_many(&objects("i", 3)).await.unwrap();
    let id = index(mem.as_ref()).await.packs.keys().next().unwrap().clone();
    let key = format!("packs/{id}");
    let mut bytes = mem.get_bytes(&key).await.unwrap().unwrap();
    mem.delete(&key).await.unwrap();
    let n = bytes.len();
    bytes[n / 2] ^= 1;
    mem.put_bytes_if_absent(&key, &bytes).await.unwrap();
    let err = PackedStore::new(mem.clone()).get("defs/i0000").await.unwrap_err();
    assert!(err.to_string().contains("does not hash to its name"), "{err}");
}

#[tokio::test]
async fn stores_that_hold_only_text_are_not_upgraded() {
    struct TextOnly(MemoryStore);
    #[async_trait::async_trait]
    impl ObjectStore for TextOnly {
        async fn get(&self, key: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
            self.0.get(key).await
        }
        async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
            self.0.put_if_absent(key, body).await
        }
        async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
            self.0.put_if_match(key, body, etag).await
        }
        async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
            self.0.list(prefix).await
        }
    }
    let t = Arc::new(TextOnly(MemoryStore::new()));
    assert!(upgrade(t.clone()).await.is_err());
    assert!(t.get(FORMAT_KEY).await.unwrap().is_none(), "nothing was marked");
}

#[tokio::test]
async fn a_directory_store_at_format_2_passes_the_store_check() {
    let dir = std::env::temp_dir().join(format!(
        "shadow-packed-{}-{}",
        std::process::id(),
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()
    ));
    let d: Arc<dyn ObjectStore> = Arc::new(DirStore::open(&dir).unwrap());
    upgrade(d.clone()).await.unwrap();
    let s = PackedStore::new(d.clone());
    let steps = check_store(&s, 8, true).await;
    s.put_many(&objects("j", 50)).await.unwrap();
    let fresh = PackedStore::new(Arc::new(DirStore::open(&dir).unwrap()));
    assert_eq!(fresh.get("defs/j0049").await.unwrap().unwrap().body, objects("j", 50)[49].1);
    std::fs::remove_dir_all(&dir).ok();
    for st in steps {
        assert!(st.ok, "{}: {:?}", st.step, st.detail);
    }
}

#[tokio::test]
async fn many_objects_are_read_in_order_wherever_they_are() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let items = objects("m", 3);
    PackedStore::new(mem.clone()).put_many(&items).await.unwrap();
    for (k, b) in [("defs/loose", "a definition"), ("docs/a", "a doc"), ("docs/b", "another")] {
        mem.put_if_absent(k, b).await.unwrap();
    }
    let net = Arc::new(LatencyStore::new(mem, Duration::ZERO));
    let s = PackedStore::new(net.clone());
    s.format().await.unwrap();
    net.reset();
    let keys = ["docs/b", "defs/m0002", "docs/none", "defs/loose", "defs/m0000", "docs/a"].map(String::from);
    let read: Vec<Option<String>> = s.get_bodies(&keys).await.into_iter().map(|r| r.unwrap()).collect();
    let want = [Some("another"), Some(items[2].1.as_str()), None, Some("a definition"), Some(items[0].1.as_str()), Some("a doc")];
    assert_eq!(read, want.map(|w| w.map(String::from)));
    assert_eq!(net.counts().gets, 5, "the pack, and each loose object once");
}

/// A store whose packs take a while to come, or don't come at all.
#[derive(Default)]
struct SlowPacks {
    inner: MemoryStore,
    broken: AtomicBool,
    asked: AtomicUsize,
    now: AtomicUsize,
    /// The most that were asked for at the same time.
    most: AtomicUsize,
}

#[async_trait::async_trait]
impl ObjectStore for SlowPacks {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.inner.put_if_match(key, body, etag).await
    }
    async fn get_bytes(&self, key: &str) -> shadow_store::Result<Option<Vec<u8>>> {
        self.asked.fetch_add(1, SeqCst);
        self.most.fetch_max(self.now.fetch_add(1, SeqCst) + 1, SeqCst);
        tokio::time::sleep(Duration::from_millis(20)).await;
        self.now.fetch_sub(1, SeqCst);
        if self.broken.load(SeqCst) {
            return Err(shadow_store::StoreError::Store("the packs are gone".into()));
        }
        self.inner.get_bytes(key).await
    }
    async fn put_bytes_if_absent(&self, key: &str, body: &[u8]) -> shadow_store::Result<bool> {
        self.inner.put_bytes_if_absent(key, body).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
}

#[tokio::test]
async fn the_packs_of_a_batch_are_read_at_the_same_time() {
    let slow = Arc::new(SlowPacks::default());
    upgrade(slow.clone()).await.unwrap();
    let writer = PackedStore::new(slow.clone());
    let mut items = vec![];
    for i in 0..5 {
        let some = objects(&format!("n{i}-"), 3);
        writer.put_many(&some).await.unwrap();
        items.extend(some);
    }
    items.reverse();
    let keys: Vec<String> = items.iter().map(|(k, _)| k.clone()).collect();
    slow.asked.store(0, SeqCst);
    let s = PackedStore::new(slow.clone());
    let read: Vec<String> = s.get_bodies(&keys).await.into_iter().map(|r| r.unwrap().unwrap()).collect();
    assert!(read.iter().eq(items.iter().map(|(_, b)| b)));
    assert_eq!((slow.asked.load(SeqCst), slow.most.load(SeqCst)), (5, 5));
    // The same when several readers want one pack: they wait for one read of it.
    let (s, k) = (PackedStore::new(slow.clone()), &keys[0]);
    let (a, b, c) = tokio::join!(s.get_body(k), s.get_body(k), s.get_bodies(&keys[1..2]));
    assert!(a.unwrap().is_some() && b.unwrap().is_some() && c[0].as_ref().unwrap().is_some());
    assert_eq!(slow.asked.load(SeqCst), 6);
    // One that can't be read is asked for once, and each of its objects says why.
    slow.broken.store(true, SeqCst);
    let s = PackedStore::new(slow.clone());
    let read = s.get_bodies(&keys).await;
    assert!(read.iter().all(|r| r.as_ref().unwrap_err().to_string() == "the packs are gone"));
    assert_eq!(slow.asked.load(SeqCst), 11);
}
