//! The user-wide std cache: what it keeps is exactly the std this toolchain builds, and a
//! cache file that says anything else is ignored.

use shadow_store::{MemoryStore, ObjectStore};
use std::path::Path;
use std::sync::Arc;

fn cache_file(dir: &Path) -> std::path::PathBuf {
    let files: Vec<_> = std::fs::read_dir(dir.join("std")).unwrap().map(|e| e.unwrap().path()).collect();
    assert_eq!(files.len(), 1, "one cache file: {files:?}");
    files[0].clone()
}

async fn objects(std: &shadow_libs::StdRelease) -> Vec<(String, String)> {
    let into = MemoryStore::new();
    std.fetch_into(&into).await.unwrap();
    let mut out = vec![];
    for k in into.list("").await.unwrap() {
        out.push((k.clone(), into.get(&k).await.unwrap().unwrap().body));
    }
    out
}

fn rewrite(file: &Path, f: impl FnOnce(&mut serde_json::Value)) {
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    f(&mut v);
    std::fs::write(file, v.to_string()).unwrap();
}

#[tokio::test]
async fn the_std_cache_gives_back_what_std_builds_and_nothing_else() {
    let built = shadow_libs::build_std(shadow_libs::STD_SOURCES, shadow_libs::STD_VERSION).await.unwrap();
    let dir = tempfile::tempdir().unwrap();
    assert!(shadow_libs::std_from_cache(dir.path()).await.is_none(), "nothing kept yet");
    shadow_libs::save_std_cache(dir.path(), &built).await;
    let file = cache_file(dir.path());
    let kept = std::fs::read_to_string(&file).unwrap();

    let cached = shadow_libs::std_from_cache(dir.path()).await.expect("the kept std reads back");
    assert_eq!(cached.hash, built.hash);
    assert_eq!(cached.release.0, built.release.0);
    let want = objects(&built).await;
    assert!(want.len() > 300, "std has its definitions: {}", want.len());
    assert_eq!(objects(&cached).await, want);
    // The cached std pins and verifies like the built one.
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = shadow_codebase::Codebase::new(store.clone());
    cached.fetch_into(store.as_ref()).await.unwrap();
    let v = shadow_libs::verify_release(&mut cb, &cached.hash, &mut Default::default()).await.unwrap();
    assert_eq!(v.release.name(), "shadowlang/std");

    // A definition that does not hash to its key: two definitions' texts swapped.
    rewrite(&file, |v| {
        let objs = v["objects"].as_array_mut().unwrap();
        let defs: Vec<usize> = (0..objs.len()).filter(|i| objs[*i][0].as_str().unwrap().starts_with("defs/")).take(2).collect();
        let (a, b) = (objs[defs[0]][1].clone(), objs[defs[1]][1].clone());
        objs[defs[0]][1] = b;
        objs[defs[1]][1] = a;
    });
    assert!(shadow_libs::std_from_cache(dir.path()).await.is_none(), "a changed definition is refused");

    // An object std does not need (it would be copied into every workspace).
    std::fs::write(&file, &kept).unwrap();
    rewrite(&file, |v| v["objects"].as_array_mut().unwrap().push(serde_json::json!(["refs/ns/main", "\"x\""])));
    assert!(shadow_libs::std_from_cache(dir.path()).await.is_none(), "an extra object is refused");

    // Another release than this toolchain's std.
    std::fs::write(&file, &kept).unwrap();
    rewrite(&file, |v| v["release"] = serde_json::json!("sh2_0000000000000000000000000000000000000000000000000000000000000000"));
    assert!(shadow_libs::std_from_cache(dir.path()).await.is_none(), "another release is refused");

    std::fs::write(&file, &kept).unwrap();
    assert!(shadow_libs::std_from_cache(dir.path()).await.is_some());
}
