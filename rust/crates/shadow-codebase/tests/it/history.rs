//! `Codebase::name_history`: the versions of one name, newest first, following renames.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn edit(cb: &mut Codebase, source: Option<&str>, renames: &[(&str, &str)], intent: &str) {
    let req = EditRequest {
        source: source.map(str::to_string),
        renames: renames.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        author: "agent:a".into(),
        intent: intent.into(),
        ..Default::default()
    };
    cb.edit("main", &req).await.unwrap();
}

#[tokio::test]
async fn history_follows_edits_propagation_and_renames() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, Some("fn a(): Int { 1 }\nfn b(): Int { a() + 1 }"), &[], "first").await;
    edit(&mut cb, Some("fn a(): Int { 2 }"), &[], "change a").await;
    edit(&mut cb, None, &[("b", "c")], "rename b").await;

    let h = cb.name_history("main", "c", 50).await.unwrap();
    let ops: Vec<(&str, u32, &str)> = h.versions.iter().map(|v| (v.op.as_str(), v.v, v.name.as_str())).collect();
    assert_eq!(ops, vec![("rename", 2, "c"), ("propagate", 2, "b"), ("add", 1, "b")]);
    assert!(h.complete);
    assert_eq!(h.total, 3);
    assert_eq!(h.versions[0].renamed_from.as_deref(), Some("b"));
    assert_eq!(h.versions[0].intent, "rename b");
    assert_eq!(h.versions[1].from.as_deref(), Some(h.versions[2].hash.as_str()));
    assert_eq!(h.versions[0].hash, h.versions[1].hash, "a rename keeps the hash");

    let a = cb.name_history("main", "a", 50).await.unwrap();
    let ops: Vec<(&str, u32)> = a.versions.iter().map(|v| (v.op.as_str(), v.v)).collect();
    assert_eq!(ops, vec![("replace", 2), ("add", 1)]);
    assert_eq!(a.versions[0].intent, "change a");
    assert_eq!(a.versions[0].author, "agent:a");

    // The limit keeps the newest; numbering still counts from the oldest.
    let one = cb.name_history("main", "c", 1).await.unwrap();
    assert_eq!(one.versions.len(), 1);
    assert_eq!(one.versions[0].v, 2);
    assert_eq!(one.total, 3);

    // A name that was never there has no versions; a branch that isn't there is an error.
    assert!(cb.name_history("main", "nope", 50).await.unwrap().versions.is_empty());
    assert_eq!(cb.name_history("nobranch", "c", 50).await.unwrap_err().code, "missing");
}
