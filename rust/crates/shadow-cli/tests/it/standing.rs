//! `shadow env ls` and `shadow branches`: where each stands beside `main`.

use serde_json::{Value, json};
use std::path::Path;
use std::process::{Command, Output};

fn run(work: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env_remove("SHADOW_HOME").env("NO_COLOR", "1").output().unwrap()
}

fn ok(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(o.status.success(), "shadow {}: {}", args.join(" "), String::from_utf8_lossy(&o.stderr));
    String::from_utf8(o.stdout).unwrap()
}

/// What it printed, without the versions, which are as wide as their names here.
fn listed(work: &Path, args: &[&str]) -> Vec<String> {
    let version = regex::Regex::new("#[0-9a-f]{10}").unwrap();
    ok(work, args).lines().map(|l| version.replace(l, "#").into_owned()).collect()
}

#[test]
fn environments_and_branches_say_how_far_behind_main_they_are() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-agents"]);
    let edit = |branch: &str, page: &str, says: &str, why: &str| {
        std::fs::write(w.join("app.shd"), format!("fn {page}(): Text {{ \"{says}\" }}\n")).unwrap();
        ok(w, &["edit", "app.shd", "--on", branch, "--intent", why]);
    };
    edit("main", "home", "Hi", "Greet people");
    ok(w, &["env", "create", "prod", "--route", "GET /=home"]);
    ok(w, &["env", "create", "staging", "--like", "prod"]);
    ok(w, &["promote", "prod"]);
    ok(w, &["fork", "main", "agent/next"]);
    edit("agent/next", "bye", "Bye", "Say goodbye");
    ok(w, &["promote", "dev", "--from", "agent/next"]);
    edit("main", "home", "Hello", "A greeting that goes on for longer than anyone would want to read in a list of environments");
    assert_eq!(
        listed(w, &["env", "ls"]),
        ["dev      #  agent/next, 1 ahead, 1 behind  Say goodbye", "prod     #  main, 1 behind                 Greet people", "staging  nothing yet"]
    );
    assert_eq!(ok(w, &["env"]), ok(w, &["env", "ls"]));
    let long = "A greeting that goes on for longer than anyone would want to…";
    assert_eq!(listed(w, &["branches"]), [format!("main        #                     {long}"), "agent/next  #  1 ahead, 1 behind  Say goodbye".into()]);
    assert_eq!(
        listed(w, &["env", "ls", "--on", "agent/next"]),
        ["dev      #  agent/next, up to date  Say goodbye", "prod     #  agent/next, 1 behind    Greet people", "staging  nothing yet"]
    );
    assert!(ok(w, &["env", "show", "prod"]).lines().nth(1) == Some("  main, 1 behind: Greet people"));

    let all: Value = serde_json::from_str(&ok(w, &["env", "ls", "--json"])).unwrap();
    let ns = all[1]["ns"].as_str().unwrap();
    assert!(ns.starts_with("sh2_"));
    assert_eq!(all[1], json!({ "env": "prod", "ns": ns, "strict": false, "branch": "main", "ahead": 0, "behind": 1, "change": "Greet people" }));
    assert_eq!((&all[2]["env"], &all[2]["ns"], &all[2]["behind"]), (&json!("staging"), &Value::Null, &Value::Null));
    let all: Value = serde_json::from_str(&ok(w, &["branches", "--json"])).unwrap();
    assert_eq!((&all[1]["branch"], &all[1]["ahead"], &all[1]["behind"]), (&json!("agent/next"), &json!(1), &json!(1)));

    // A branch that isn't there has nothing beside it.
    let e = run(w, &["env", "ls", "--on", "agent/nxt"]);
    assert!(!e.status.success() && String::from_utf8_lossy(&e.stderr).contains("no branch named 'agent/nxt'"));

    // Once main has what the branch did, the list says so, and the version runs there already.
    ok(w, &["merge", "agent/next", "main"]);
    assert_eq!(listed(w, &["branches"])[1], "agent/next  #  main has all of it  Say goodbye");
    ok(w, &["promote", "prod"]);
    let same = ok(w, &["promote", "prod"]);
    assert!(same.starts_with("prod serves #") && same.ends_with(" already: nothing to promote\n") && same.lines().count() == 1, "{same}");
}
