//! The store of a project, as `shadow store` sees it (docs/storage.md).

use crate::agents::shadow;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output};

fn verify(work: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow")).args(["store", "verify"]).current_dir(work).env_remove("SHADOW_HOME").output().unwrap()
}

#[test]
fn all_that_a_new_project_has_is_what_its_name_says() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    shadow(w, &["init"]);
    shadow(w, &["save", "app.shd"]);
    let said = shadow(w, &["store", "verify"]);
    assert!(said.ends_with(" objects, all match their keys\n"), "{said}");

    // The key that signs its changes has two parts. Without one of them it is another key.
    let key = std::fs::read_dir(w.join(".shadow/store/keys")).unwrap().next().unwrap().unwrap().path();
    let text = std::fs::read_to_string(&key).unwrap();
    std::fs::write(&key, text.lines().next().unwrap()).unwrap();
    let o = verify(w);
    let said = String::from_utf8(o.stderr).unwrap();
    assert!(!o.status.success() && said.contains("key fingerprint does not match its name") && said.contains("1 of "), "{said}");
}

/// A project with more names than the index of its store has itself: the others are in a list.
#[test]
fn a_project_with_many_names_has_a_list_of_its_packs() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    shadow(w, &["init", "--no-dev", "--no-std"]);
    let many: String = (0..400).map(|i| format!("fn number{i}(): Int {{ {i} }}\n")).collect();
    std::fs::write(w.join("many.shd"), many).unwrap();
    shadow(w, &["save", "many.shd"]);
    let packs = w.join(".shadow/store/packs");
    let index: Value = serde_json::from_str(&std::fs::read_to_string(packs.join("index")).unwrap()).unwrap();
    let list = packs.join(index["lists"][0].as_str().unwrap());
    assert_eq!(shadow(w, &["run", "number399"]), "399\n");
    let info = || serde_json::from_str::<Value>(&shadow(w, &["store", "info", "--json"])).unwrap();
    assert!(info()["packed"].as_u64().unwrap() > 400, "{}", info());

    // `verify` reads lists too, and says which one is damaged.
    shadow(w, &["store", "verify"]);
    let whole = std::fs::read(&list).unwrap();
    let mut damaged = whole.clone();
    damaged[500] ^= 1;
    std::fs::write(&list, damaged).unwrap();
    let o = verify(w);
    let said = String::from_utf8(o.stderr).unwrap();
    assert!(!o.status.success() && said.contains(index["lists"][0].as_str().unwrap()), "{said}");
    std::fs::write(&list, whole).unwrap();

    // Repacked, the whole store is one pack.
    shadow(w, &["store", "repack", "--grace", "0"]);
    assert_eq!((info()["packs"].as_u64(), info()["retired"].as_u64()), (Some(1), Some(0)), "{}", info());
    assert_eq!(shadow(w, &["run", "number0"]), "0\n");
}
