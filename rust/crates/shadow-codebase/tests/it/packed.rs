//! A codebase over a format 2 store: definitions and namespaces in packs, namespaces stored
//! as changes, and every hash checked exactly as for loose objects.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::pack::{Pack, builtin_dictionary};
use shadow_store::packed::{INDEX_KEY, PackIndex, packed, upgrade};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

/// Every namespace body as stored in the packs.
async fn stored_namespaces(mem: &MemoryStore) -> Vec<(String, String)> {
    let ix: PackIndex = serde_json::from_str(&mem.get(INDEX_KEY).await.unwrap().unwrap().body).unwrap();
    let d = builtin_dictionary();
    let mut out = vec![];
    for id in ix.packs.keys() {
        let p = Pack::parse(mem.get_bytes(&format!("packs/{id}")).await.unwrap().unwrap()).unwrap();
        for (k, b) in p.all(Some(&d)).unwrap() {
            if k.starts_with("ns/") {
                out.push((k, String::from_utf8(b).unwrap()));
            }
        }
    }
    out
}

#[tokio::test]
async fn edits_store_namespaces_as_changes_and_every_one_reads_back_whole() {
    let mem = Arc::new(MemoryStore::new());
    upgrade(mem.clone()).await.unwrap();
    let mut cb = Codebase::new(packed(mem.clone()));
    cb.init().await.unwrap();
    let mut results = vec![];
    for i in 0..40 {
        let source = format!("fn f{i}(): Int {{ {i} }}\nfn g(): Int {{ {i} }}\n");
        let r =
            cb.edit("main", &EditRequest { source: Some(source), author: "agent:a".into(), intent: format!("edit {i}"), ..Default::default() }).await.unwrap();
        results.push(r.result);
    }
    let stored = stored_namespaces(&mem).await;
    let changes = stored.iter().filter(|(_, b)| b.starts_with(r#"{"v":2"#)).count();
    assert!(changes >= 30, "{changes} of {} namespaces stored as changes", stored.len());
    assert!(stored.iter().any(|(_, b)| b.starts_with(r#"{"v":1"#)), "a chain starts from a whole one");

    // Another process reads every namespace whole and checks its hash (get_ns refuses one that
    // does not hash to its key).
    let fresh_store = packed(mem.clone());
    let mut fresh = Codebase::new(fresh_store.clone());
    for (i, h) in results.iter().enumerate() {
        let ns = fresh.get_ns(h).await.unwrap();
        assert_eq!(ns.len(), i + 2, "f0..f{i} and g");
        // As anyone copying objects sees it: the whole namespace, as the codebase wrote it.
        let body = fresh_store.get(&format!("ns/{h}")).await.unwrap().unwrap().body;
        assert!(body.starts_with(r#"{"v":1,"names":{"#), "{body}");
    }
    let main = fresh.ns_hash_of("main").await.unwrap();
    let ns = fresh.get_ns(&main).await.unwrap();
    fresh.load_ns(&ns).await.unwrap();
    assert_eq!(fresh.ls(&ns).await.unwrap().len(), 41);
}

#[tokio::test]
async fn a_format_1_store_keeps_whole_namespaces() {
    let mem = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(packed(mem.clone()));
    cb.init().await.unwrap();
    for i in 0..3 {
        cb.edit(
            "main",
            &EditRequest { source: Some(format!("fn f{i}(): Int {{ {i} }}\n")), author: "agent:a".into(), intent: "e".into(), ..Default::default() },
        )
        .await
        .unwrap();
    }
    for k in mem.list("ns/").await.unwrap() {
        assert!(mem.get(&k).await.unwrap().unwrap().body.starts_with(r#"{"v":1"#));
    }
    assert!(mem.list("packs/").await.unwrap().is_empty());
}
