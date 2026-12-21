//! The golden corpus (rust/corpus, frozen): every vector and every stored
//! object must hash exactly as recorded.

use serde_json::Value;
use shadow_core::hash::{hash_of, split_hash, try_hash_with, version};
use shadow_core::{FsStore, canonical, check_object};
use std::path::PathBuf;

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

#[test]
fn vectors_match_the_corpus() {
    let text = std::fs::read_to_string(corpus().join("vectors.json")).unwrap();
    let vectors: Vec<(String, String, String)> = serde_json::from_str(&text).unwrap();
    assert!(vectors.len() > 30);
    for (json, want_canonical, want_hash) in vectors {
        let v: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(canonical(&v), want_canonical, "canonical of {json}");
        // The vectors were recorded as sh1; sh2 is the same SHA-256 digest at full length.
        let (recorded, _) = split_hash(&want_hash).unwrap();
        assert_eq!(try_hash_with(recorded, &v).unwrap(), want_hash, "hash of {json}");
        let sh2 = try_hash_with(version("sh2").unwrap(), &v).unwrap();
        assert_eq!(sh2.len(), 4 + 64);
        assert!(sh2[4..].starts_with(&want_hash[4..]), "sh2 of {json} extends its sh1");
        assert_eq!(hash_of(&v), sh2, "new hashes are sh2");
    }
}

#[test]
fn every_stored_object_hashes_to_its_key() {
    let stores = std::fs::read_dir(corpus().join("stores")).unwrap();
    let mut checked = 0;
    for s in stores.flatten() {
        let store = FsStore::open(s.path()).unwrap();
        for key in store.list("").unwrap() {
            let body = store.get(&key).unwrap().unwrap().body;
            if let Err(e) = check_object(&key, &body) {
                panic!("{}: {e}", s.path().display());
            }
            checked += 1;
        }
    }
    assert!(checked > 400, "only {checked} objects in the corpus");
}

/// Every stored definition (alone, in a cycle, or inside a bundle) must survive
/// a trip through the typed AST unchanged, or it would re-hash differently.
#[test]
fn stored_definitions_round_trip_through_the_typed_ast() {
    use shadow_core::ast::StoredDef;
    let mut checked = 0;
    for s in std::fs::read_dir(corpus().join("stores")).unwrap().flatten() {
        let store = FsStore::open(s.path()).unwrap();
        let mut stored: Vec<(String, Value)> = Vec::new();
        for key in store.list("defs/").unwrap() {
            let body = store.get(&key).unwrap().unwrap().body;
            stored.push((key, serde_json::from_str(&body).unwrap()));
        }
        for key in store.list("bundles/").unwrap() {
            let body: Value = serde_json::from_str(&store.get(&key).unwrap().unwrap().body).unwrap();
            for (h, d) in body["defs"].as_object().unwrap() {
                stored.push((format!("{key} {h}"), d.clone()));
            }
        }
        for (key, value) in stored {
            let typed: StoredDef = serde_json::from_value(value.clone()).unwrap_or_else(|e| panic!("{key}: {e}"));
            let back = serde_json::to_value(&typed).unwrap();
            assert_eq!(canonical(&back), canonical(&value), "{key} changed in a round trip");
            checked += 1;
        }
    }
    assert!(checked > 400, "only {checked} definitions");
}
