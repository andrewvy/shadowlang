//! What a process holds for all of its codebases: one that has a library on a shelf finds its
//! code and docs there, whatever store it works in.

use shadow_codebase::{Codebase, EditRequest, Shelf};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const SRC: &str = "/// Twice `n`:\n///\n/// ```\n/// twice(2)\n/// ```\nfn twice(n: Int): Int { n * 2 }";
const RELEASE: &str = "sh2_release";

async fn with_src(store: &Arc<MemoryStore>) -> Codebase {
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(SRC.into()), author: "agent:a".into(), intent: "edit".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
    cb
}

/// A codebase's definitions and namespaces, as stored.
async fn code_in(store: &MemoryStore) -> Vec<(String, String)> {
    let mut out = vec![];
    for k in [store.list("defs/").await.unwrap(), store.list("ns/").await.unwrap()].concat() {
        let body = store.get(&k).await.unwrap().unwrap().body;
        out.push((k, body));
    }
    out
}

/// The code and docs of SRC on a shelf, and its namespace.
async fn shelf() -> (Arc<Shelf>, String) {
    let store = Arc::new(MemoryStore::new());
    let mut cb = with_src(&store).await;
    let map = cb.docs_ptr("main").await.unwrap().unwrap().0.map;
    let mut shelf = Shelf::default();
    shelf.put_code(&code_in(&store).await).unwrap();
    shelf.put_docs(&[RELEASE], &map, cb.doc_objects(&map).await.unwrap().0).unwrap();
    (Arc::new(shelf), cb.ns_hash_of("main").await.unwrap())
}

#[tokio::test]
async fn code_and_docs_are_found_there_and_not_written() {
    let (shelf, ns) = shelf().await;
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    assert_eq!(cb.get_ns(&ns).await.unwrap_err().code, "missing");
    assert!(cb.lib_doc_map(RELEASE).await.unwrap().is_none());
    cb.use_shelf(&shelf);
    let ns = cb.get_ns(&ns).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    assert!(cb.def(&ns["twice"]).as_term().is_some());
    let map = cb.lib_doc_map(RELEASE).await.unwrap().expect("also after the store had none");
    let doc = cb.get_doc(&map.names["twice"].doc).await.unwrap();
    assert!(doc.part.md.starts_with("Twice `n`"), "{}", doc.part.md);
    // What its example was stored as.
    let example = doc.part.examples[0].def.clone().expect("a value to show");
    cb.preload([&example]).await.unwrap();
    cb.flush().await.unwrap();
    assert_eq!(store.list("").await.unwrap(), Vec::<String>::new());
}

#[tokio::test]
async fn a_doc_like_one_there_is_saved_all_the_same() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.use_shelf(&shelf().await.0);
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(SRC.into()), author: "agent:a".into(), intent: "edit".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap();

    let mut cb = Codebase::new(store);
    let map = cb.doc_map("main").await.unwrap();
    assert!(cb.get_doc(&map.names["twice"].doc).await.is_ok());
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert!(cb.load_ns(&ns).await.is_ok());
}

#[tokio::test]
async fn nothing_gets_there_under_another_key() {
    let store = Arc::new(MemoryStore::new());
    let mut cb = with_src(&store).await;
    let code = code_in(&store).await;
    for kind in ["defs/", "ns/"] {
        let of: Vec<_> = code.iter().filter(|(k, _)| k.starts_with(kind)).collect();
        assert!(of.len() > 1, "{kind}");
        assert_eq!(Shelf::default().put_code(&[(of[0].0.clone(), of[1].1.clone())]).unwrap_err().code, "integrity", "{kind}");
    }
    let map = cb.docs_ptr("main").await.unwrap().unwrap().0.map;
    let (mut docs, _) = cb.doc_objects(&map).await.unwrap();
    assert_eq!(Shelf::default().put_docs(&[RELEASE], &map, docs.split_off(1)).unwrap_err().code, "missing", "the map itself");
    docs[0].1["v"] = 2.into();
    assert_eq!(Shelf::default().put_docs(&[RELEASE], &map, docs).unwrap_err().code, "integrity");
}
