//! `shadow changes`, `shadow pick`, `shadow back-out`, and `shadow merge` as "add these
//! changes to that set": a conflict merges as a held value that blocks promotion
//! until an edit settles it.

use std::path::Path;
use std::process::{Command, Output};

fn run(work: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap()
}

fn ok(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

fn fails(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(!o.status.success(), "shadow {} should fail: {}", args.join(" "), String::from_utf8_lossy(&o.stdout));
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

fn json(work: &Path, args: &[&str]) -> serde_json::Value {
    let mut a = args.to_vec();
    a.push("--json");
    serde_json::from_str(&ok(work, &a)).unwrap()
}

/// From no file of the project, which has none.
fn edit(work: &Path, src: &str, extra: &[&str]) -> String {
    let beside = tempfile::tempdir().unwrap();
    let file = beside.path().join("e.shd");
    std::fs::write(&file, src).unwrap();
    ok(work, &[&["edit", file.to_str().unwrap()], extra].concat())
}

#[test]
fn changes_merge_pick_and_back_out_from_the_command_line() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init", "--no-std", "--no-app"]);
    edit(work, "fn hello(name: Text): Text { greet(name) }\nfn greet(name: Text): Text { \"hi \" ++ name }\nfn other(): Int { 1 }\n", &["--intent", "hello"]);
    ok(work, &["env", "create", "staging", "--route", "GET /hello/:name=hello"]);
    ok(work, &["fork", "main", "a"]);
    ok(work, &["fork", "main", "b"]);
    edit(work, "fn greet(name: Text): Text { \"hello \" ++ name }\n", &["--on", "a", "--intent", "warmer"]);
    edit(work, "fn greet(name: Text): Text { \"hey \" ++ name }\n", &["--on", "b", "--intent", "casual"]);
    edit(work, "fn other(): Int { 2 }\n", &["--on", "b", "--intent", "other two"]);

    let list = ok(work, &["changes", "b"]);
    assert!(list.contains("other two") && list.contains("casual") && list.contains("hello"), "{list}");
    assert!(list.contains("~ greet") && list.contains("+ hello"), "{list}");

    ok(work, &["merge", "a"]);
    // Both sides moved greet: the merge goes through and holds the conflict.
    let o = run(work, &["merge", "b"]);
    let out = String::from_utf8_lossy(&o.stdout);
    let both = "
  ~ other

! main and b both changed greet. What b did:

~ greet  casual, you just now
       1  fn greet(name: Text): Text {
  -    2    \"hi \" ++ name
  +    2    \"hey \" ++ name
       3  }

Next: save greet on main as it should be
";
    assert!(o.status.code() == Some(1) && out.starts_with("✓ main is now ") && out.ends_with(both), "{out}");
    let conflict = "! 1 conflict: both sides changed it\n    greet  \"warmer\" by you or \"casual\" by you\n  Save it as it should be to settle it.";
    assert!(ok(work, &["changes"]).contains(conflict));
    let m = json(work, &["changes"]);
    assert_eq!(m["held"][0]["name"], "greet");
    // Anything that reaches it cannot be promoted.
    let e = fails(work, &["promote", "staging"]);
    assert!(e.contains("`greet` has two versions, of the changes "), "{e}");
    // Settling it is an edit.
    edit(work, "fn greet(name: Text): Text { \"hello there \" ++ name }\n", &["--intent", "settle greet"]);
    assert!(json(work, &["changes"])["held"].as_array().unwrap().is_empty());
    ok(work, &["promote", "staging"]);

    // Pick one change from a into a fresh branch, then back it out.
    ok(work, &["fork", "main", "c"]);
    edit(work, "fn extra(): Int { other() + 1 }\n", &["--on", "c", "--intent", "extra"]);
    let changes = json(work, &["changes", "c", "--limit", "1"]);
    let id = changes["changes"][0]["id"].as_str().unwrap().to_string();
    assert_eq!(changes["changes"][0]["intent"], "extra");
    let before = json(work, &["ls"]);
    let out = ok(work, &["pick", &id, "--into", "main"]);
    assert!(out.contains("+ extra"), "{out}");
    let out = ok(work, &["back-out", &id]);
    assert!(out.contains("- extra"), "{out}");
    assert_eq!(json(work, &["ls"]), before);
    let e = fails(work, &["back-out", &id]);
    assert!(e.contains("is backed out of 'main' already: extra"), "{e}");
    let e = fails(work, &["pick"]);
    assert!(e.contains("needs `<change>`"), "{e}");
}
