//! The store of a project, as `shadow store` sees it (docs/storage.md).

use crate::agents::shadow;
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
