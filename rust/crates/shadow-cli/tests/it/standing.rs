//! `shadow log`, `shadow env ls` and `shadow branches`: where each stands beside `main`, with
//! versions by their names.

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

/// What it printed, with `V` for a version, and two spaces between columns: they are as wide as
/// the versions' names.
fn listed(work: &Path, args: &[&str]) -> Vec<String> {
    let version = regex::Regex::new("[a-z]+-[a-z]+ [0-9a-f]{6}").unwrap();
    let columns = regex::Regex::new("  +").unwrap();
    ok(work, args).lines().map(|l| columns.replace_all(&version.replace(l, "V"), "  ").into_owned()).collect()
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
        ["dev  V  agent/next, 1 ahead, 1 behind  Say goodbye", "prod  V  main, 1 behind  Greet people", "staging  nothing yet"]
    );
    assert_eq!(ok(w, &["env"]), ok(w, &["env", "ls"]));
    let long = "A greeting that goes on for longer than anyone would want t…";
    assert_eq!(listed(w, &["branches"]), [format!("* main  V  {long}"), "  agent/next  V  1 ahead, 1 behind  Say goodbye".into()]);
    assert_eq!(
        listed(w, &["env", "ls", "--on", "agent/next"]),
        ["dev  V  agent/next, up to date  Say goodbye", "prod  V  agent/next, 1 behind  Greet people", "staging  nothing yet"]
    );
    let shown = ok(w, &["env", "show", "prod"]);
    assert!(shown.lines().next().is_some_and(|l| l.starts_with("prod  ") && l.ends_with("  main, 1 behind  Greet people")), "{shown}");

    let all: Value = serde_json::from_str(&ok(w, &["env", "ls", "--json"])).unwrap();
    let ns = all[1]["ns"].as_str().unwrap();
    assert!(ns.starts_with("sh2_"));
    assert_eq!(
        all[1],
        json!({ "env": "prod", "ns": ns, "strict": false, "branch": "main", "branchDeleted": false, "ahead": 0, "behind": 1, "change": "Greet people" })
    );
    assert_eq!((&all[2]["env"], &all[2]["ns"], &all[2]["behind"]), (&json!("staging"), &Value::Null, &Value::Null));
    let all: Value = serde_json::from_str(&ok(w, &["branches", "--json"])).unwrap();
    assert_eq!((&all[1]["branch"], &all[1]["ahead"], &all[1]["behind"]), (&json!("agent/next"), &json!(1), &json!(1)));

    // A branch that isn't there has nothing beside it.
    let e = run(w, &["env", "ls", "--on", "agent/nxt"]);
    assert!(!e.status.success() && String::from_utf8_lossy(&e.stderr).contains("no branch named 'agent/nxt'"));

    // Once main has what the branch did, the list says so, and the version runs there already.
    ok(w, &["merge", "agent/next", "main"]);
    assert_eq!(listed(w, &["branches"])[1..], ["  merged: agent/next", "  shadow branch rm --merged deletes it"]);
    assert_eq!(listed(w, &["branches", "--all"])[1], "  agent/next  V  main has all of it  Say goodbye");
    ok(w, &["promote", "prod"]);
    assert_eq!(listed(w, &["promote", "prod"]), ["prod is on V already: nothing to promote"]);
}

/// `shadow log` has each environment beside the newest change that it has, and what one has of its
/// own on a line beside.
#[test]
fn the_log_has_the_environments_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-agents"]);
    let save = |code: &str, extra: &[&str]| {
        std::fs::write(w.join("app.shd"), code).unwrap();
        ok(w, &[&["save", "app.shd"], extra].concat())
    };
    let said = save("fn home(): Text { \"Hi\" }", &["--intent", "Greet people"]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n  + home\n") && said.lines().count() == 2, "{said}");
    ok(w, &["env", "create", "prod", "--route", "GET /=home"]);
    ok(w, &["promote", "prod"]);
    ok(w, &["fork", "agent/next"]);
    save("fn bye(): Text { \"Bye\" }", &["--on", "agent/next", "--intent", "Say goodbye"]);
    ok(w, &["promote", "dev", "--from", "agent/next"]);
    save("fn home(): Text { \"Hello\" }", &["--intent", "Greet warmly"]);
    let when = regex::Regex::new(r"just now|\d+ min ago").unwrap();
    let log = |args: &[&str]| listed(w, args).iter().map(|l| when.replace(l, "T").into_owned()).collect::<Vec<_>>();
    let start = format!("  ○  Add shadowlang/std {}  you  T  V", shadow_libs::std_version());
    let own = "dev  │ ●  Say goodbye  agent/next, 1 ahead  you  T  V";
    assert_eq!(log(&["log"]), ["main  ○  Greet warmly  you  T  V", own, "prod  ●  Greet people  you  T  V", &start]);
    // What the environments are on is there however few changes are asked for, and so is how many were left out.
    ok(w, &["promote", "prod"]);
    save("fn home(): Text { \"Hey\" }", &["--intent", "Greet shortly"]);
    save("fn home(): Text { \"Hello!\" }", &["--intent", "Greet loudly"]);
    let want =
        ["main  ○  Greet loudly  you  T  V", "  ┆  1 more", "prod  ●  Greet warmly  you  T  V", own, "  ○  Greet people  you  T  V", "older ones: --limit 2"];
    assert_eq!(log(&["log", "--limit", "1"]), want);
    // Another branch's own.
    assert_eq!(log(&["log", "agent/next"])[..2], ["agent/next, dev  ●  Say goodbye  you  T  V", "prod  │ ●  Greet warmly  main, 1 ahead  you  T  V"]);
    assert_eq!(log(&["log", "agent/next"]), log(&["log", "--on", "agent/next"]));
}

/// A version goes by its name, by the digits after that, and by a branch or an environment that has
/// it, wherever a command takes one. A change goes by the version that it made too.
#[test]
fn versions_are_typed_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-agents"]);
    let save = |code: &str, extra: &[&str]| -> (String, String) {
        std::fs::write(w.join("app.shd"), code).unwrap();
        let said = ok(w, &[&["save", "app.shd"], extra].concat());
        let (name, digits) = said.lines().next().unwrap().split_once(" is now ").unwrap().1.split_once(' ').unwrap();
        (name.into(), digits.into())
    };
    let (hi, hi_digits) = save("fn home(): Text { \"Hi\" }", &["--intent", "Greet people"]);
    ok(w, &["env", "create", "prod", "--route", "GET /=home"]);
    ok(w, &["promote", "prod", "--from", &hi]);
    ok(w, &["fork", "agent/next"]);
    let (bye, _) = save("fn bye(): Text { \"Bye\" }", &["--on", "agent/next", "--intent", "Say goodbye"]);
    let (hello, hello_digits) = save("fn home(): Text { \"Hello\" }", &["--intent", "Greet warmly"]);

    assert_eq!(ok(w, &["diff", &hi, "main"]), "~ home\n");
    assert_eq!(ok(w, &["diff", "prod", &hello_digits]), "~ home\n");
    assert_eq!(ok(w, &["diff", &hi_digits, "prod"]), format!("{hi_digits} and prod have the same code\n"));
    assert!(ok(w, &["view", "home", "--on", &hi]).contains("\"Hi\""));

    let on = |env: &str| ok(w, &["env", "show", env]).lines().next().unwrap().split_whitespace().nth(1).unwrap().to_string();
    ok(w, &["promote", "prod", "--from", &hello_digits]);
    assert_eq!(on("prod"), hello);
    let back = ok(w, &["rollback", "prod", "--to", &hi]);
    assert_eq!(back, format!("✓ prod is back on {hi} {hi_digits}\n  - Greet warmly\n"));
    ok(w, &["forward", "prod", "--to", &hello_digits]);
    assert_eq!(on("prod"), hello);

    // The change that made it.
    let out = ok(w, &["back-out", &hello]);
    assert_eq!(out, format!("✓ main is now {hi} {hi_digits}\n  ~ home\n✓ app.shd has it too\n"));
    let picked = ok(w, &["pick", &bye]);
    assert!(picked.starts_with("✓ main is now ") && picked.ends_with("\n  + bye\n✓ app.shd has it too\n"), "{picked}");

    // What nothing here is called.
    for asked in [&["diff", "main", "keen-nobody"][..], &["promote", "prod", "--from", "keen-nobody"], &["rollback", "prod", "--to", "keen-nobody"]] {
        let e = run(w, asked);
        assert!(!e.status.success() && String::from_utf8_lossy(&e.stderr).contains("keen-nobody"), "{}", String::from_utf8_lossy(&e.stderr));
    }
}
