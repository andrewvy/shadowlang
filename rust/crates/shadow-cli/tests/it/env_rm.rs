//! `shadow env rm <env>`: deletes an environment's pointer, so `env ls` no longer
//! lists it. One whose changes need approvals is refused, and so is one that serves code unless --force.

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

fn envs(work: &Path) -> Vec<String> {
    let all: Vec<serde_json::Value> = serde_json::from_str(&ok(work, &["env", "ls", "--json"])).unwrap();
    all.iter().map(|e| e["env"].as_str().unwrap().to_string()).collect()
}

#[test]
fn env_rm_deletes_environments() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("app.shd"), "fn hello(name: Text): Text { \"hi \" ++ name }\n").unwrap();
    ok(work, &["init"]);
    ok(work, &["edit", "app.shd", "--intent", "hello"]);
    ok(work, &["env", "create", "scratch"]);
    ok(work, &["env", "create", "staging", "--route", "GET /hello/:name=hello"]);
    ok(work, &["promote", "staging"]);
    assert!(envs(work).contains(&"scratch".to_string()));

    // An empty environment goes at once.
    let out = ok(work, &["env", "rm", "scratch"]);
    assert!(out.starts_with("✓ Deleted scratch\n"), "{out}");
    assert!(!envs(work).contains(&"scratch".to_string()));
    let e = fails(work, &["env", "show", "scratch"]);
    assert!(e.contains("no environment scratch"), "{e}");

    // One that serves code needs --force.
    let e = fails(work, &["env", "rm", "staging"]);
    assert!(e.contains("staging serves") && e.contains("--force"), "{e}");
    assert!(envs(work).contains(&"staging".to_string()));
    let out = ok(work, &["env", "delete", "staging", "--force", "--json"]);
    let rec: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(rec["env"], "staging");
    assert!(!envs(work).contains(&"staging".to_string()));

    // The name can be used again, from the start.
    ok(work, &["env", "create", "staging"]);
    let show = ok(work, &["env", "show", "staging"]);
    assert!(show.contains("staging  nothing yet"), "{show}");

    // Nothing there, or no name.
    let e = fails(work, &["env", "rm", "nope"]);
    assert!(e.contains("no environment nope"), "{e}");
    let e = fails(work, &["env", "rm"]);
    assert!(e.starts_with("error: say which environment\n"), "{e}");
}

#[test]
fn env_rm_refuses_environments_that_need_approvals() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["env", "create", "prod"]);
    ok(work, &["trust", "init", "--human", "human:morgan", "--dev"]);
    ok(work, &["trust", "env", "prod", "--approvals", "1"]);
    let e = fails(work, &["env", "rm", "prod", "--force"]);
    assert!(e.contains("changes to prod need approvals") && e.contains("`shadow env set prod --approvals 0`"), "{e}");
    assert!(envs(work).contains(&"prod".to_string()));
}
