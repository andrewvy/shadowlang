//! The store side of Hub pack endpoints: what PackHost accepts, and everything it refuses.

use serde_json::{Value, json};
use shadow_core::hash::hash_of;
use shadow_store::nsdelta::{self, Names, Parts};
use shadow_store::pack::{Dictionary, builtin_dictionary, write_pack};
use shadow_store::packed::{INDEX_KEY, PackIndex, upgrade};
use shadow_store::packhost::{Limits, PackHost, reserved};
use shadow_store::room::{MOST, Room, takes};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Patches that hash to their keys (any JSON value is a patch to the check).
fn patches(tag: &str, n: usize) -> Vec<(String, String)> {
    (0..n)
        .map(|i| {
            let v = json!({ "v": 1, "ops": [{ "op": "add", "name": format!("{tag}{i}") }] });
            (format!("patches/{}", hash_of(&v)), v.to_string())
        })
        .collect()
}

fn names(pairs: &[(&str, &str)]) -> Names {
    let mut n: Names = pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    n.sort_by(|a, b| shadow_core::hash::utf16_cmp(&a.0, &b.0));
    n
}

fn ns_hash(n: &Names) -> String {
    let m: serde_json::Map<String, Value> = n.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    hash_of(&json!({ "ns": m }))
}

fn pack_of(items: &[(String, String)]) -> Vec<u8> {
    let objects: Vec<(String, Vec<u8>)> = items.iter().map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
    write_pack(&objects, Some(&builtin_dictionary())).unwrap()
}

async fn host() -> (Arc<MemoryStore>, PackHost) {
    let mem = Arc::new(MemoryStore::new());
    let h = PackHost::new(mem.clone());
    h.enable().await.unwrap();
    (mem, h)
}

async fn anyone(_: String, _: String) -> Result<(), String> {
    Ok(())
}

async fn index(s: &dyn ObjectStore) -> PackIndex {
    serde_json::from_str(&s.get(INDEX_KEY).await.unwrap().unwrap().body).unwrap()
}

#[tokio::test]
async fn a_good_pack_is_stored_in_a_pack_of_the_hosts_own() {
    let (mem, h) = host().await;
    let items = patches("a", 20);
    let sent = pack_of(&items);
    let r = h.accept(sent.clone(), anyone).await.unwrap();
    assert_eq!((r.objects, r.written), (20, 20));
    let name = r.pack.clone().unwrap();
    assert!(index(mem.as_ref()).await.packs.contains_key(&name));
    assert_eq!(r.index.as_deref(), Some(mem.get(INDEX_KEY).await.unwrap().unwrap().etag.as_str()));
    // Served from the pack, through the format 2 view and whole.
    assert_eq!(h.store().get(&items[7].0).await.unwrap().unwrap().body, items[7].1);
    assert!(h.pack(&name).await.unwrap().is_some());
    assert!(mem.get(&items[7].0).await.unwrap().is_none(), "not loose");
    // The same objects again write nothing.
    let again = h.accept(sent, anyone).await.unwrap();
    assert_eq!((again.pack, again.written), (None, 0));
}

#[tokio::test]
async fn what_the_host_offers() {
    let mem = Arc::new(MemoryStore::new());
    let h = PackHost::new(mem.clone());
    assert_eq!(h.support().await.unwrap(), None, "format 1 offers nothing");
    let refused = h.accept(pack_of(&patches("a", 1)), anyone).await.unwrap_err();
    assert_eq!((refused.status, refused.code), (409, "format"));
    h.enable().await.unwrap();
    let s = h.support().await.unwrap().unwrap();
    assert_eq!(s.v, 1);
    assert!(s.dicts.contains(&builtin_dictionary().id));
    assert_eq!((s.max_bytes, s.max_objects), (Limits::default().max_bytes, Limits::default().max_objects));
    assert!(h.dictionary(&builtin_dictionary().id).await.unwrap().is_some());
    assert!(h.pack("../index").await.unwrap().is_none());
    for k in ["meta/format", "packs/index", "packs/abc", "dicts/abc"] {
        assert!(reserved(k), "{k}");
    }
    assert!(!reserved("defs/x") && !reserved("refs/ns/main"));
}

#[tokio::test]
async fn an_object_that_does_not_hash_to_its_key_refuses_the_whole_pack() {
    let (mem, h) = host().await;
    let mut items = patches("a", 5);
    items[3].1 = json!({ "v": 1, "ops": [], "evil": true }).to_string();
    let before = index(mem.as_ref()).await;
    let e = h.accept(pack_of(&items), anyone).await.unwrap_err();
    assert_eq!((e.status, e.code), (422, "hash"), "{e}");
    assert_eq!(index(mem.as_ref()).await, before, "nothing written");
    assert!(h.store().get(&items[0].0).await.unwrap().is_none());
}

#[tokio::test]
async fn only_code_keys_in_a_pack() {
    let (_, h) = host().await;
    for bad in ["refs/ns/main", "data/notes/1", "trust/000001", "packs/index"] {
        let mut items = patches("a", 2);
        items.push((bad.into(), "{}".into()));
        let e = h.accept(pack_of(&items), anyone).await.unwrap_err();
        assert_eq!((e.status, e.code), (400, "usage"), "{bad}: {e}");
    }
    let e = h.accept(b"not a pack at all".to_vec(), anyone).await.unwrap_err();
    assert_eq!((e.status, e.code), (400, "usage"));
}

#[tokio::test]
async fn the_callers_rule_sees_every_key_and_can_refuse() {
    let (mem, h) = host().await;
    let items = patches("a", 6);
    let seen = Arc::new(Mutex::new(vec![]));
    let banned = items[4].0.clone();
    let s2 = seen.clone();
    let e = h
        .accept(pack_of(&items), move |k: String, _b: String| {
            let seen = s2.clone();
            let banned = banned.clone();
            async move {
                seen.lock().unwrap().push(k.clone());
                if k == banned { Err(format!("token t may not PUT {k}")) } else { Ok(()) }
            }
        })
        .await
        .unwrap_err();
    assert_eq!((e.status, e.code), (403, "guard"));
    assert!(e.message.contains("may not PUT"));
    assert!(index(mem.as_ref()).await.packs.is_empty(), "nothing written");
    let r = h.accept(pack_of(&items), |k: String, _| {
        let seen = seen.clone();
        async move {
            seen.lock().unwrap().push(k);
            Ok(())
        }
    });
    r.await.unwrap();
    let seen = seen.lock().unwrap();
    assert!(items.iter().all(|(k, _)| seen.contains(k)));
}

#[tokio::test]
async fn limits() {
    let mem = Arc::new(MemoryStore::new());
    let h = PackHost::new(mem.clone()).with_limits(Limits { max_bytes: 4096, max_objects: 10, max_raw: 300 });
    h.enable().await.unwrap();
    let too_many = h.accept(pack_of(&patches("a", 11)), anyone).await.unwrap_err();
    assert_eq!((too_many.status, too_many.code), (413, "too_large"));
    let too_raw = h.accept(pack_of(&patches("b", 10)), anyone).await.unwrap_err();
    assert_eq!(too_raw.status, 413, "{too_raw}");
    assert!(too_raw.message.contains("decompressed"));
    let big: Vec<(String, String)> = (0..8)
        .map(|i| {
            let v = json!({ "v": 1, "noise": (0..200).map(|j| format!("{:x}", (i * 7919 + j) * 2654435761u64 % 1000003)).collect::<Vec<_>>() });
            (format!("patches/{}", hash_of(&v)), v.to_string())
        })
        .collect();
    let too_big = h.accept(pack_of(&big), anyone).await.unwrap_err();
    assert_eq!(too_big.status, 413);
    assert!(too_big.message.contains("bytes; this one is"), "{too_big}");
}

#[tokio::test]
async fn an_object_with_too_many_values_is_refused_before_it_is_read() {
    let (_, h) = host().await;
    let lists = format!("[{}0]", "[0],".repeat(700_000));
    assert!(lists.len() < 3_000_000 && takes(&lists) > MOST);
    let e = h.accept(pack_of(&[(patches("a", 1).remove(0).0, lists)]), anyone).await.unwrap_err();
    assert_eq!((e.status, e.code), (413, "too_large"), "{e}");
}

#[tokio::test]
async fn a_large_pack_waits_for_room() {
    let (room, mem) = (Room::default(), Arc::new(MemoryStore::new()));
    let h = PackHost::new(mem).with_room(room.clone());
    h.enable().await.unwrap();
    let v = json!({ "v": 1, "text": "x".repeat(300_000) });
    let large = pack_of(&[(format!("patches/{}", hash_of(&v)), v.to_string())]);
    let all = room.keep(MOST).await;
    let waits = tokio::time::timeout(Duration::from_millis(50), h.accept(large.clone(), anyone));
    assert!(waits.await.is_err());
    h.accept(pack_of(&patches("a", 5)), anyone).await.unwrap();
    drop(all);
    assert_eq!(h.accept(large, anyone).await.unwrap().written, 1);
}

#[tokio::test]
async fn a_dictionary_the_host_does_not_offer() {
    let (_, h) = host().await;
    let items = patches("a", 3);
    let other = Dictionary::new(b"some other dictionary, made of plain bytes ".repeat(40));
    let objects: Vec<(String, Vec<u8>)> = items.iter().map(|(k, b)| (k.clone(), b.clone().into_bytes())).collect();
    let e = h.accept(write_pack(&objects, Some(&other)).unwrap(), anyone).await.unwrap_err();
    assert_eq!((e.status, e.code), (422, "hash"));
    assert!(e.message.contains("dictionary"));
    // Without a dictionary is fine.
    assert_eq!(h.accept(write_pack(&objects, None).unwrap(), anyone).await.unwrap().written, 3);
}

#[tokio::test]
async fn namespaces_stored_as_changes_are_checked_in_full() {
    let (mem, h) = host().await;
    let n1 = names(&[("a", "h1"), ("b", "h2"), ("c", "h3"), ("d", "h4")]);
    let h1 = ns_hash(&n1);
    // The base goes up whole; later ones as changes from it, from the store and in one pack.
    h.accept(pack_of(&[(format!("ns/{h1}"), nsdelta::render_full(&n1, &Parts::new()))]), anyone).await.unwrap();
    let n2 = nsdelta::apply(&n1, &names(&[("e", "h5")]), &["d".to_string()]);
    let h2 = ns_hash(&n2);
    let n3 = nsdelta::apply(&n2, &names(&[("b", "h9")]), &[]);
    let h3 = ns_hash(&n3);
    let c2 = nsdelta::render_change(&h1, &names(&[("e", "h5")]), &["d".to_string()], &Parts::new());
    let c3 = nsdelta::render_change(&h2, &names(&[("b", "h9")]), &[], &Parts::new());
    let r = h.accept(pack_of(&[(format!("ns/{h2}"), c2.clone()), (format!("ns/{h3}"), c3)]), anyone).await.unwrap();
    assert_eq!(r.written, 2);
    assert_eq!(h.store().get(&format!("ns/{h3}")).await.unwrap().unwrap().body, nsdelta::render_full(&n3, &Parts::new()));
    // A fresh reader of the bucket rebuilds them too.
    let fresh = PackHost::new(mem.clone());
    assert_eq!(fresh.store().get(&format!("ns/{h2}")).await.unwrap().unwrap().body, nsdelta::render_full(&n2, &Parts::new()));

    // A change whose result is not its key.
    let n4 = nsdelta::apply(&n3, &names(&[("z", "h0")]), &[]);
    let lie = nsdelta::render_change(&h3, &names(&[("z", "other")]), &[], &Parts::new());
    let e = h.accept(pack_of(&[(format!("ns/{}", ns_hash(&n4)), lie)]), anyone).await.unwrap_err();
    assert_eq!((e.status, e.code), (422, "hash"), "{e}");
    // A change from a namespace nobody has.
    let orphan = nsdelta::render_change("sh9_nothing", &names(&[("z", "h0")]), &[], &Parts::new());
    let e = h.accept(pack_of(&[(format!("ns/{}", ns_hash(&n4)), orphan)]), anyone).await.unwrap_err();
    assert_eq!(e.status, 422);
    assert!(e.message.contains("not in the store"), "{e}");
}

/// What a namespace keeps beside its names (what its code was written with, who may look inside
/// its opaque types) goes along with a change, and is checked with it.
#[tokio::test]
async fn a_change_keeps_what_goes_with_the_names() {
    let (mem, h) = host().await;
    let n1 = names(&[("a", "h1"), ("b", "h1"), ("c", "h3"), ("d", "h4")]);
    h.accept(pack_of(&[(format!("ns/{}", ns_hash(&n1)), nsdelta::render_full(&n1, &Parts::new()))]), anyone).await.unwrap();
    let add = names(&[("c", "h5")]);
    let n2 = nsdelta::apply(&n1, &add, &[]);
    let parts = |friend: &str, written: &str| match json!({ "friends": { "Email": [friend] }, "written": { "c": { "h1": written } } }) {
        Value::Object(p) => p,
        _ => unreachable!(),
    };
    let kept = parts("a", "b");
    let obj: serde_json::Map<String, Value> = n2.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
    let h2 = shadow_core::hash_of(&shadow_core::verify::namespace_value(Value::Object(obj), kept.clone()));
    let change = |p: &Parts| nsdelta::render_change(&ns_hash(&n1), &add, &[], p);
    for other in [Parts::new(), parts("a", "a"), parts("b", "b")] {
        let e = h.accept(pack_of(&[(format!("ns/{h2}"), change(&other))]), anyone).await.unwrap_err();
        assert_eq!((e.status, e.code), (422, "hash"), "{e}");
    }
    h.accept(pack_of(&[(format!("ns/{h2}"), change(&kept))]), anyone).await.unwrap();
    let whole = nsdelta::render_full(&n2, &kept);
    for host in [h, PackHost::new(mem.clone())] {
        assert_eq!(host.store().get(&format!("ns/{h2}")).await.unwrap().unwrap().body, whole);
    }
    // The next change builds on its names, and takes nothing else along.
    let h = PackHost::new(mem.clone());
    let more = names(&[("e", "h6")]);
    let n3 = nsdelta::apply(&n2, &more, &[]);
    h.accept(pack_of(&[(format!("ns/{}", ns_hash(&n3)), nsdelta::render_change(&h2, &more, &[], &Parts::new()))]), anyone).await.unwrap();
    assert_eq!(h.store().get(&format!("ns/{}", ns_hash(&n3))).await.unwrap().unwrap().body, nsdelta::render_full(&n3, &Parts::new()));
}

#[tokio::test]
async fn a_chain_of_changes_inside_one_pack_is_bounded() {
    let (_, h) = host().await;
    // A loop of changes, each the other's base.
    let a = nsdelta::render_change("x2", &names(&[("a", "1")]), &[], &Parts::new());
    let b = nsdelta::render_change("x1", &names(&[("b", "1")]), &[], &Parts::new());
    let e = h.accept(pack_of(&[("ns/x1".into(), a), ("ns/x2".into(), b)]), anyone).await.unwrap_err();
    assert_eq!(e.status, 422, "{e}");
}

#[tokio::test]
async fn small_packs_fold_on_the_hosts_side() {
    let (mem, h) = host().await;
    for i in 0..9 {
        h.accept(pack_of(&patches(&format!("p{i}x"), 3)), anyone).await.unwrap();
    }
    let ix = index(mem.as_ref()).await;
    assert!(ix.packs.len() < 9, "{} packs", ix.packs.len());
    assert!(!ix.retired.is_empty());
    for i in 0..9 {
        assert!(h.store().get(&patches(&format!("p{i}x"), 3)[2].0).await.unwrap().is_some());
    }
    let r = h.repack(0).await.unwrap();
    assert_eq!(index(mem.as_ref()).await.packs.len(), 1);
    assert!(r.packs_deleted > 0);
}

#[tokio::test]
async fn enable_packs_what_the_bucket_already_had() {
    let mem = Arc::new(MemoryStore::new());
    let items = patches("old", 4);
    for (k, b) in &items {
        mem.put_if_absent(k, b).await.unwrap();
    }
    let h = PackHost::new(mem.clone());
    assert_eq!(h.store().get(&items[0].0).await.unwrap().unwrap().body, items[0].1, "format 1: loose");
    let r = h.enable().await.unwrap().unwrap();
    assert_eq!(r.objects, 4);
    assert!(h.support().await.unwrap().is_some());
    assert!(upgrade(mem.clone()).await.unwrap().is_none(), "already format 2");
}

#[tokio::test]
async fn a_namespace_the_store_has_is_counted_as_the_store_keeps_it() {
    let (_, h) = host().await;
    let n1 = names(&[("a", "h1"), ("b", "h2"), ("c", "h3"), ("d", "h4")]);
    let h1 = ns_hash(&n1);
    h.accept(pack_of(&[(format!("ns/{h1}"), nsdelta::render_full(&n1, &Parts::new()))]), anyone).await.unwrap();
    // Sent again as a change from itself (what a client once did): the store's copy stands.
    let own = nsdelta::render_change(&h1, &names(&[]), &[], &Parts::new());
    let r = h.accept(pack_of(&[(format!("ns/{h1}"), own)]), anyone).await.unwrap();
    assert_eq!(r.written, 0);
    assert_eq!(h.store().get(&format!("ns/{h1}")).await.unwrap().unwrap().body, nsdelta::render_full(&n1, &Parts::new()));
}

#[tokio::test]
async fn a_change_past_the_chain_limit_is_kept_whole() {
    let (mem, h) = host().await;
    let mut n: Names = names(&[("a", "0"), ("b", "0"), ("c", "0"), ("d", "0")]);
    let mut prev = ns_hash(&n);
    h.accept(pack_of(&[(format!("ns/{prev}"), nsdelta::render_full(&n, &Parts::new()))]), anyone).await.unwrap();
    let mut sent = vec![];
    for i in 1..=nsdelta::MAX_CHAIN + 2 {
        let add = names(&[("a", &i.to_string())]);
        let next = nsdelta::apply(&n, &add, &[]);
        let hn = ns_hash(&next);
        h.accept(pack_of(&[(format!("ns/{hn}"), nsdelta::render_change(&prev, &add, &[], &Parts::new()))]), anyone)
            .await
            .unwrap_or_else(|e| panic!("link {i}: {e}"));
        sent.push((format!("ns/{hn}"), next.clone()));
        (n, prev) = (next, hn);
    }
    // Every one reads back whole, from a fresh reader of the bucket too.
    let fresh = PackHost::new(mem.clone());
    for (k, names) in &sent {
        assert_eq!(fresh.store().get(k).await.unwrap().unwrap().body, nsdelta::render_full(names, &Parts::new()), "{k}");
    }
    // Links 1-32 are kept as sent; the 33rd whole, and the 34th a change from it again.
    let mut raw = std::collections::HashMap::new();
    for p in mem.list("packs/").await.unwrap().iter().filter(|k| *k != INDEX_KEY) {
        let pack = shadow_store::pack::Pack::parse(mem.get_bytes(p).await.unwrap().unwrap()).unwrap();
        raw.extend(pack.all(Some(&builtin_dictionary())).unwrap().into_iter().map(|(k, b)| (k, String::from_utf8(b).unwrap())));
    }
    let form = |i: usize| raw[&sent[i - 1].0][..6].to_string();
    assert_eq!(
        (form(nsdelta::MAX_CHAIN), form(nsdelta::MAX_CHAIN + 1), form(nsdelta::MAX_CHAIN + 2)),
        (r#"{"v":2"#.to_string(), r#"{"v":1"#.to_string(), r#"{"v":2"#.to_string())
    );
}
