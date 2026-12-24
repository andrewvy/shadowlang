//! A client (PackedStore over HttpStore) against a Hub with pack endpoints and against one
//! without (tests/common/fakehub.rs implements both sides of docs/storage.md's contract).

use crate::fakehub;

use fakehub::{FakeHubOptions, READ_TOKEN, fake_hub};
use serde_json::{Value, json};
use shadow_core::hash::hash_of;
use shadow_store::http::HttpStore;
use shadow_store::nsdelta::{self, Names, Parts};
use shadow_store::pack::{Pack, builtin_dictionary, content_name, write_pack};
use shadow_store::packed::{FORMAT_KEY, INDEX_KEY, PackedStore};
use shadow_store::packhost::Limits;
use shadow_store::{ObjectStore, StoreError};
use std::sync::Arc;

fn patches(tag: &str, n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let v = json!({ "v": 1, "ops": [{ "op": "add", "name": format!("{tag}{i}") }] });
            (format!("patches/{}", hash_of(&v)), v.to_string())
        })
        .collect()
}

fn http(url: &str, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(url, Some(token.into()), true).unwrap())
}

fn client(url: &str) -> PackedStore {
    PackedStore::new(http(url, "writer"))
}

fn ns_object(n: &Names) -> (String, String) {
    let m: serde_json::Map<String, Value> = n.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    (format!("ns/{}", hash_of(&json!({ "ns": m }))), nsdelta::render_full(n, &Parts::new()))
}

#[tokio::test]
async fn a_hub_without_packs_gets_the_calls_it_always_got() {
    let hub = fake_hub(FakeHubOptions::default()).await;
    let c = client(&hub.url);
    let mut items = patches("a", 30);
    items.push(("refs/ns/main".into(), r#"{"ns":"x"}"#.into()));
    assert_eq!(c.put_many(&items).await.unwrap(), vec![true; 31]);
    assert_eq!(c.format().await.unwrap(), 1);
    assert_eq!(hub.count("POST /v1/batch"), 1);
    assert_eq!(hub.count("GET /v1/info"), 1, "{:?}", hub.counts());
    assert_eq!(hub.total(), 2, "nothing else: {:?}", hub.counts());
    assert_eq!(hub.bucket.get(&items[3].0).await.unwrap().unwrap().body, items[3].1, "loose");
    // A fresh reader reads loose, one object at a time, and asks for no packs.
    hub.reset();
    let fresh = client(&hub.url);
    for (k, b) in &items[..30] {
        assert_eq!(&fresh.get(k).await.unwrap().unwrap().body, b);
    }
    assert_eq!(hub.count("GET /v1/o"), 30);
    assert!(hub.counts().keys().all(|k| !k.contains("packs")), "{:?}", hub.counts());
    // HttpStore on its own says format 1 and has no index, without asking.
    let h = http(&hub.url, "writer");
    assert!(h.get(FORMAT_KEY).await.unwrap().is_none());
    assert!(h.get(INDEX_KEY).await.unwrap().is_none());
    assert!(h.pack_support().await.unwrap().is_none());
    assert!(h.get_bytes("packs/0000000000000000000000000000000000000000000000000000000000000000").await.is_err());
}

#[tokio::test]
async fn with_packs_an_upload_is_one_pack_and_a_cold_read_is_three_requests() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let c = client(&hub.url);
    let mut items = patches("a", 30);
    items.push(("refs/ns/main".into(), r#"{"ns":"x"}"#.into()));
    assert_eq!(c.put_many(&items).await.unwrap(), vec![true; 31]);
    assert_eq!(c.format().await.unwrap(), 2);
    assert_eq!(hub.count("POST /v1/packs"), 1, "{:?}", hub.counts());
    assert_eq!(hub.count("POST /v1/batch"), 1, "the pointer goes as before");
    assert!(hub.bucket.get(&items[3].0).await.unwrap().is_none(), "not loose");
    assert_eq!(hub.bucket.list("packs/").await.unwrap().len(), 2, "one pack and the index");
    // Cold: the index, then the pack, and every object from it.
    hub.reset();
    let fresh = client(&hub.url);
    for (k, b) in &items[..30] {
        assert_eq!(&fresh.get(k).await.unwrap().unwrap().body, b);
    }
    assert_eq!(hub.count("GET /v1/info"), 1);
    assert_eq!(hub.count("GET /v1/packs/index"), 1);
    assert_eq!(hub.count("GET /v1/packs"), 1);
    assert_eq!(hub.count("GET /v1/o"), 0, "{:?}", hub.counts());
    // Another client's pack: found by reading the index again, unchanged ones answered 304.
    let other = client(&hub.url);
    let more = patches("b", 5);
    other.put_many(&more).await.unwrap();
    assert_eq!(fresh.get(&more[2].0).await.unwrap().unwrap().body, more[2].1);
    let h = http(&hub.url, "writer");
    h.get(INDEX_KEY).await.unwrap().unwrap();
    hub.reset();
    h.get(INDEX_KEY).await.unwrap().unwrap();
    assert_eq!(hub.count("304 GET /v1/packs/index"), 1, "{:?}", hub.counts());
}

#[tokio::test]
async fn the_hub_refuses_what_the_caller_may_not_write_and_what_does_not_hash() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let reader = PackedStore::new(http(&hub.url, READ_TOKEN));
    let e = reader.put_many(&patches("a", 3)).await.unwrap_err();
    assert!(matches!(e, StoreError::Guard(ref m) if m.contains("may not PUT")), "{e}");
    let h = http(&hub.url, "writer");
    let mut bad = patches("b", 3);
    bad[1].1 = r#"{"v":1,"ops":[],"changed":true}"#.into();
    let objects: Vec<(String, Vec<u8>)> = bad.iter().map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
    let e = h.put_pack(&write_pack(&objects, Some(&builtin_dictionary())).unwrap()).await.unwrap_err();
    assert!(e.to_string().contains("422") && e.to_string().contains("not to its key"), "{e}");
    assert!(hub.bucket.list("packs/").await.unwrap().iter().all(|k| k == "packs/index"), "nothing written");
    // The plain object calls refuse the keys only the Hub writes.
    assert!(h.put_if_match(INDEX_KEY, "{}", None).await.is_err());
}

#[tokio::test]
async fn namespaces_go_up_as_changes_and_come_back_whole() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let c = client(&hub.url);
    let mut n: Names = (0..40).map(|i| (format!("name{i:02}"), format!("h{i}"))).collect();
    let first = ns_object(&n);
    c.put_many(std::slice::from_ref(&first)).await.unwrap();
    let mut keys = vec![first.0.clone()];
    for i in 0..5 {
        n[i].1 = format!("changed{i}");
        let o = ns_object(&n);
        keys.push(o.0.clone());
        c.put_many(&[o]).await.unwrap();
    }
    // Stored as changes in the Hub's packs.
    let mut changes = 0;
    for k in hub.bucket.list("packs/").await.unwrap().iter().filter(|k| *k != "packs/index") {
        let p = Pack::parse(hub.bucket.get_bytes(k).await.unwrap().unwrap()).unwrap();
        for (key, b) in p.all(Some(&builtin_dictionary())).unwrap() {
            if key.starts_with("ns/") && String::from_utf8(b).unwrap().starts_with(r#"{"v":2"#) {
                changes += 1;
            }
        }
    }
    assert_eq!(changes, 5);
    let fresh = client(&hub.url);
    let last = fresh.get(keys.last().unwrap()).await.unwrap().unwrap().body;
    assert_eq!(last, nsdelta::render_full(&n, &Parts::new()));
    shadow_core::verify::check_object(keys.last().unwrap(), &last).unwrap();
}

#[tokio::test]
async fn big_uploads_go_in_packs_within_the_hubs_limits() {
    let limits = Limits { max_objects: 10, ..Default::default() };
    let hub = fake_hub(FakeHubOptions { packs: true, limits: Some(limits), ..Default::default() }).await;
    let c = client(&hub.url);
    let items = patches("a", 25);
    c.put_many(&items).await.unwrap();
    assert_eq!(hub.count("POST /v1/packs"), 4, "{:?}", hub.counts());
    let fresh = client(&hub.url);
    for (k, b) in &items {
        assert_eq!(&fresh.get(k).await.unwrap().unwrap().body, b);
    }
}

#[tokio::test]
async fn a_client_does_not_repack_a_hubs_store() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let e = client(&hub.url).repack(0).await.unwrap_err();
    assert!(e.to_string().contains("not by a client"), "{e}");
}

/// The Hub's client side, watched: the namespaces of every pack sent, and (`old_hub`) a pack
/// with a namespace sent as a change refused as a Hub before this fix refused one whose chain
/// it counted past nsdelta::MAX_CHAIN.
struct Watched {
    inner: Arc<dyn ObjectStore>,
    old_hub: bool,
    sent: std::sync::Mutex<Vec<(String, String)>>,
    refused: std::sync::atomic::AtomicUsize,
}

impl Watched {
    fn new(inner: Arc<dyn ObjectStore>, old_hub: bool) -> Arc<Watched> {
        Arc::new(Watched { inner, old_hub, sent: Default::default(), refused: Default::default() })
    }

    /// Namespaces sent as changes: (key, base).
    fn changes(&self) -> Vec<(String, String)> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(k, b)| match nsdelta::parse(b) {
                Some(nsdelta::Stored::Change { base, .. }) => Some((k.clone(), base)),
                _ => None,
            })
            .collect()
    }
}

#[async_trait::async_trait]
impl ObjectStore for Watched {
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
        self.inner.get_bytes(key).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
    async fn put_many(&self, items: &[(String, String)]) -> shadow_store::Result<Vec<bool>> {
        self.inner.put_many(items).await
    }
    async fn pack_support(&self) -> shadow_store::Result<Option<shadow_store::PackSupport>> {
        self.inner.pack_support().await
    }
    async fn put_pack(&self, pack: &[u8]) -> shadow_store::Result<shadow_store::PackAccepted> {
        let p = Pack::parse(pack.to_vec()).unwrap();
        let ns: Vec<(String, String)> = p
            .all(Some(&builtin_dictionary()))
            .unwrap()
            .into_iter()
            .filter(|(k, _)| k.starts_with("ns/"))
            .map(|(k, b)| (k, String::from_utf8(b).unwrap()))
            .collect();
        let change = ns.iter().find(|(_, b)| b.starts_with(r#"{"v":2"#)).map(|(k, _)| k.clone());
        self.sent.lock().unwrap().extend(ns);
        if self.old_hub
            && let Some(k) = change
        {
            self.refused.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            return Err(StoreError::Store(format!("pack upload: HTTP 422 namespace {}: its chain of changes is longer than 32", &k[3..])));
        }
        self.inner.put_pack(pack).await
    }
}

/// A namespace of 40 names after `i` edits, each of which changed one name: one small change
/// from the one before.
fn nth_ns(i: usize) -> Names {
    (0..40).map(|j| (format!("name{j:02}"), format!("h{j}_{}", if i > j { (i - 1 - j) / 40 + 1 } else { 0 }))).collect()
}

/// The body the Hub's bucket keeps for a key, from its packs.
async fn stored(hub: &fakehub::FakeHub, key: &str) -> String {
    for k in hub.bucket.list("packs/").await.unwrap().iter().filter(|k| *k != "packs/index") {
        let p = Pack::parse(hub.bucket.get_bytes(k).await.unwrap().unwrap()).unwrap();
        if let Some(b) = p.get(key, Some(&builtin_dictionary())).unwrap() {
            return String::from_utf8(b).unwrap();
        }
    }
    panic!("{key} is in no pack");
}

/// Edits through the Hub past nsdelta::MAX_CHAIN, each from a fresh client over a local copy
/// (as `shadow edit` runs): each reads the branch's namespace, then writes the next.
#[tokio::test]
async fn more_edits_than_the_chain_limit_through_a_hub() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let cache = std::env::temp_dir().join(format!("shadow-hubpacks-many-{}", std::process::id()));
    let mut prev = ns_object(&nth_ns(0));
    client(&hub.url).put_many(std::slice::from_ref(&prev)).await.unwrap();
    let mut changes = 0;
    for i in 1..80 {
        let cached: Arc<dyn ObjectStore> = Arc::new(shadow_store::cache::CachedStore::new(http(&hub.url, "writer"), &cache));
        let w = Watched::new(cached, false);
        let c = PackedStore::new(w.clone());
        c.get(&prev.0).await.unwrap().unwrap();
        let next = ns_object(&nth_ns(i));
        c.put_many(std::slice::from_ref(&next)).await.unwrap_or_else(|e| panic!("edit {i}: {e}"));
        changes += w.changes().len();
        prev = next;
    }
    assert!(changes > 60, "most edits go up as changes: {changes}");
    let fresh = client(&hub.url);
    assert_eq!(fresh.get(&prev.0).await.unwrap().unwrap().body, prev.1);
    let _ = std::fs::remove_dir_all(&cache);
}

/// A client that read the Hub's index before others wrote a long chain reads the end of that
/// chain loose, whole: it does not know how long the chain is, so never sends a change from it.
#[tokio::test]
async fn a_namespace_read_whole_from_the_hub_is_never_a_base() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let first = ns_object(&nth_ns(0));
    client(&hub.url).put_many(std::slice::from_ref(&first)).await.unwrap();
    let w = Watched::new(http(&hub.url, "writer"), false);
    let stale = PackedStore::new(w.clone());
    stale.get(&first.0).await.unwrap().unwrap();
    // Another writer takes the chain to its limit.
    let writer = client(&hub.url);
    let mut last = first.clone();
    for i in 1..=nsdelta::MAX_CHAIN {
        last = ns_object(&nth_ns(i));
        writer.put_many(std::slice::from_ref(&last)).await.unwrap();
    }
    assert!(stored(&hub, &last.0).await.starts_with(r#"{"v":2"#), "the end of a full chain is a change");
    // Not in the index the stale client read: it comes loose and whole.
    assert_eq!(stale.get(&last.0).await.unwrap().unwrap().body, last.1);
    let next = ns_object(&nth_ns(nsdelta::MAX_CHAIN + 1));
    stale.put_many(std::slice::from_ref(&next)).await.unwrap();
    assert_eq!(w.changes(), vec![], "sent whole");
    assert!(stored(&hub, &next.0).await.starts_with(r#"{"v":1"#));
}

/// The Hub keeps whole a namespace whose chain, as it counts it, would pass the limit, instead
/// of refusing the edit: here the client sends again a namespace the Hub has at the end of a
/// full chain (it reads as new to the client), then a change from it.
#[tokio::test]
async fn the_hub_keeps_whole_a_change_past_the_chain_limit() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let writer = client(&hub.url);
    let mut last = ns_object(&nth_ns(0));
    writer.put_many(std::slice::from_ref(&last)).await.unwrap();
    for i in 1..=nsdelta::MAX_CHAIN {
        last = ns_object(&nth_ns(i));
        writer.put_many(std::slice::from_ref(&last)).await.unwrap();
    }
    let w = Watched::new(http(&hub.url, "writer"), false);
    let c = PackedStore::new(w.clone());
    let next = ns_object(&nth_ns(nsdelta::MAX_CHAIN + 1));
    c.put_many(&[last.clone(), next.clone()]).await.unwrap();
    assert_eq!(w.changes(), vec![(next.0.clone(), last.0[3..].to_string())], "the client counted a chain of one");
    assert!(stored(&hub, &next.0).await.starts_with(r#"{"v":1"#), "kept whole");
    // The next edit chains from it again.
    let after = ns_object(&nth_ns(nsdelta::MAX_CHAIN + 2));
    c.put_many(std::slice::from_ref(&after)).await.unwrap();
    assert!(stored(&hub, &after.0).await.starts_with(r#"{"v":2"#));
    assert_eq!(client(&hub.url).get(&after.0).await.unwrap().unwrap().body, after.1);
}

/// A Hub from before that refuses the change outright: the client sends its namespaces whole.
#[tokio::test]
async fn a_hub_that_refuses_a_change_gets_the_namespaces_whole() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let w = Watched::new(http(&hub.url, "writer"), true);
    let c = PackedStore::new(w.clone());
    let a = ns_object(&nth_ns(0));
    let mut items = patches("p", 3);
    items.push(a.clone());
    c.put_many(&items).await.unwrap();
    let b = ns_object(&nth_ns(1));
    c.put_many(std::slice::from_ref(&b)).await.unwrap();
    assert_eq!(w.refused.load(std::sync::atomic::Ordering::Relaxed), 1);
    assert!(stored(&hub, &b.0).await.starts_with(r#"{"v":1"#));
    assert_eq!(client(&hub.url).get(&b.0).await.unwrap().unwrap().body, b.1);
}

/// A namespace written again after it was read (an edit that leaves the names as they were) is
/// never sent as a change from itself, a loop the Hub refused as "its chain of changes is longer
/// than 32"; and one the Hub's index already lists is not sent at all.
#[tokio::test]
async fn a_namespace_written_again_is_not_a_change_from_itself() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let a = ns_object(&nth_ns(0));
    let w = Watched::new(http(&hub.url, "writer"), false);
    let c = PackedStore::new(w.clone());
    // Written, then written again by the same client (which has not read the Hub's index).
    c.put_many(std::slice::from_ref(&a)).await.unwrap();
    c.put_many(std::slice::from_ref(&a)).await.unwrap();
    assert_eq!(w.changes(), vec![]);
    assert_eq!(w.sent.lock().unwrap().len(), 2);
    // Read, then written again: the index lists it, so it does not go up.
    let w = Watched::new(http(&hub.url, "writer"), false);
    let c = PackedStore::new(w.clone());
    assert_eq!(c.get(&a.0).await.unwrap().unwrap().body, a.1);
    c.put_many(std::slice::from_ref(&a)).await.unwrap();
    assert_eq!(w.sent.lock().unwrap().len(), 0);
    let b = ns_object(&nth_ns(1));
    c.put_many(std::slice::from_ref(&b)).await.unwrap();
    assert_eq!(w.changes(), vec![(b.0.clone(), a.0[3..].to_string())]);
}

/// Whoever asks for keys goes on with what is after the prefix, so the answer has no others.
#[tokio::test]
async fn a_listing_has_only_keys_that_were_asked_for() {
    let hub = fake_hub(FakeHubOptions::default()).await;
    hub.fail_with(200, r#"["refs/ns/main", "refs", "", "defs/a", "refs/ns/idea"]"#);
    assert_eq!(http(&hub.url, "writer").list("refs/ns/").await.unwrap(), ["refs/ns/main", "refs/ns/idea"]);
}

/// Whichever call fails, its error has what the Hub said went wrong, and only the start of a page
/// that a proxy sent instead.
#[tokio::test]
async fn a_failed_call_says_what_went_wrong() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    let h = http(&hub.url, "writer");
    let failures = async || {
        let (key, body) = ("refs/ns/main", r#"{"ns":"x"}"#);
        [
            h.get(key).await.unwrap_err(),
            h.get(INDEX_KEY).await.unwrap_err(),
            h.get_bytes(&format!("packs/{}", content_name(b"pack"))).await.unwrap_err(),
            h.list("refs/").await.unwrap_err(),
            h.put_if_absent(key, body).await.unwrap_err(),
            h.put_if_match(key, body, Some("x")).await.unwrap_err(),
            h.put_many(&[(key.into(), body.into())]).await.unwrap_err(),
            h.put_pack(b"pack").await.unwrap_err(),
            h.delete(key).await.unwrap_err(),
        ]
        .map(|e| e.to_string())
    };
    hub.fail_with(500, r#"{"error":{"code":"store","message":"the bucket took too long"}}"#);
    for e in failures().await {
        assert!(e.ends_with(": HTTP 500 the bucket took too long"), "{e}");
    }
    hub.fail_with(500, &"é".repeat(5000));
    for e in failures().await {
        assert!(e.ends_with(&format!(": HTTP 500 {}", "é".repeat(200))) && e.len() < 600, "{e}");
    }
}

/// A Hub whose store's index has lists: its clients read those, and clients from before them get
/// the index that they know.
#[tokio::test]
async fn an_index_with_lists_is_read_by_new_clients_and_in_full_by_older_ones() {
    let hub = fake_hub(FakeHubOptions { packs: true, ..Default::default() }).await;
    client(&hub.url).put_many(&patches("a", 5)).await.unwrap();
    // A newer build of the Hub gave it lists.
    let items = patches("b", 700);
    let store = PackedStore::new(hub.bucket.clone()).with_lists(true);
    store.put_many(&items).await.unwrap();
    let stored = hub.bucket.get(INDEX_KEY).await.unwrap().unwrap();
    assert!(stored.body.contains(r#""lists":["#) && stored.body.matches("patches/").count() == 5, "{}", stored.body);

    // The Hub goes on with them, and so does a client.
    let more = patches("c", 5);
    let c = client(&hub.url);
    assert_eq!(c.put_many(&more).await.unwrap(), vec![true; 5]);
    hub.reset();
    let fresh = client(&hub.url);
    for (k, body) in &more {
        assert_eq!(fresh.get_body(k).await.unwrap().as_ref(), Some(body));
    }
    assert_eq!((hub.count("GET /v1/packs/index"), hub.count("GET /v1/packs")), (1, 1), "the newest pack is in the index itself");
    for (k, body) in &items {
        assert_eq!(fresh.get_body(k).await.unwrap().as_ref(), Some(body));
    }
    assert_eq!((hub.count("GET /v1/packs/index"), hub.count("GET /v1/packs")), (1, 3), "and a list and its pack");
    assert_eq!(fresh.list("patches/").await.unwrap().len(), 710);
    assert_eq!(fresh.put_many(&items[..3]).await.unwrap(), vec![false; 3], "already there");

    let ask = async |query: &str| {
        let r = reqwest::Client::new().get(format!("{}/v1/packs/index{query}", hub.url)).bearer_auth("writer").send().await.unwrap();
        let tag = r.headers()["etag"].to_str().unwrap().to_string();
        (tag, r.text().await.unwrap())
    };
    let (tag, new) = ask("?v=2").await;
    assert_eq!(new, hub.bucket.get(INDEX_KEY).await.unwrap().unwrap().body);
    let (same_tag, old) = ask("").await;
    assert_eq!(tag, same_tag);
    let old: Value = serde_json::from_str(&old).unwrap();
    assert_eq!((&old["v"], old.get("lists"), old.get("retired")), (&json!(1), None, None));
    let keys: usize = old["packs"].as_object().unwrap().values().map(|p| p["keys"].as_array().unwrap().len()).sum();
    assert_eq!(keys, 710);
}
