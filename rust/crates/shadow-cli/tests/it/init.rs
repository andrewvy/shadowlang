//! `shadow init`: what a new project starts with.

use crate::agents::shadow;
use serde_json::{Value, json};
use std::process::Command;

const APP: &str = include_str!("../../data/app.shd");

#[test]
fn a_new_project_serves_a_page_right_away() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    let made = "✓ Made a project in this folder\n  app.shd     a page to start from\n  AGENTS.md   tells coding agents how to work here\n\nNext: shadow dev\n";
    assert_eq!(shadow(w, &["init"]), made);
    assert_eq!(std::fs::read_to_string(w.join("app.shd")).unwrap(), APP);
    let saved = shadow(w, &["save", "app.shd"]);
    assert!(saved.contains("+ router, home, greet") && !saved.contains("warning"), "{saved}");
    let promoted = shadow(w, &["promote"]);
    assert!(promoted.ends_with("\n  + GET /\n  1 test passes\n"), "{promoted}");
    let web: Value = serde_json::from_str(&shadow(w, &["env", "create", "web", "--json"])).unwrap();
    assert_eq!(web["config"]["routes"], json!({ "ROUTER": "router" }));

    // What somebody took away stays away.
    std::fs::remove_file(w.join("app.shd")).unwrap();
    assert_eq!(shadow(w, &["init"]), "There is a project in this folder already\n");
    assert!(!w.join("app.shd").exists());
}

#[test]
fn a_folder_with_code_starts_with_that() {
    let files = |setup: &str, args: &[&str]| -> Value {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join(setup), "fn one(): Int { 1 }").unwrap();
        let said: Value = serde_json::from_str(&shadow(dir.path(), &[&["init", "--json", "--no-dev"], args].concat())).unwrap();
        for file in ["app.shd", "AGENTS.md", "CLAUDE.md"] {
            assert_eq!(dir.path().join(file).exists(), said["files"].as_array().unwrap().contains(&json!(file)), "{file}: {said}");
        }
        said["files"].clone()
    };
    assert_eq!(files("src/notes.txt", &[]), json!(["app.shd", "AGENTS.md", "CLAUDE.md"]));
    assert_eq!(files("src/site.shd", &[]), json!(["AGENTS.md", "CLAUDE.md"]));
    assert_eq!(files("src/notes.txt", &["--no-app", "--no-agents"]), json!([]));
}

#[test]
fn a_store_that_is_somewhere_else_leaves_the_folder_alone() {
    let (work, home) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let store = home.path().join("notes");
    let o = Command::new(env!("CARGO_BIN_EXE_shadow")).args(["init", "--no-dev"]).current_dir(work.path()).env("SHADOW_HOME", &store).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&o.stdout), format!("✓ Made a project in {}\n\nNext: shadow dev\n", store.display()));
    assert_eq!(std::fs::read_dir(work.path()).unwrap().count(), 0);
}

#[test]
fn the_guide_shows_that_page() {
    let guide = include_str!("../../../../../docs/getting-started.md");
    assert!(guide.contains(&format!("```shadow\n{}```\n", APP.split_once("\n\n").unwrap().1)));
}
