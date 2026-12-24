//! A flag or a word that a command has no use for is refused before the command does anything. They
//! used to be ignored, so `shadow promote --env prod` promoted dev.

use std::path::Path;
use std::process::Command;

/// Whether it worked, and what it said.
fn run(work: &Path, args: &[&str]) -> (bool, String) {
    let o =
        Command::new(env!("CARGO_BIN_EXE_shadow")).args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("NO_COLOR", "1").output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn ok(work: &Path, args: &[&str]) -> String {
    let (worked, said) = run(work, args);
    assert!(worked, "shadow {}: {said}", args.join(" "));
    said
}

fn refused(work: &Path, args: &[&str], why: &[&str]) {
    let (worked, said) = run(work, args);
    assert!(!worked && why.iter().all(|w| said.contains(w)), "shadow {}: {said}", args.join(" "));
}

#[test]
fn a_command_with_a_flag_it_does_not_take_changes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    std::fs::write(work.join("app.shd"), "fn hello(name: Text): Text { \"hi \" ++ name }\n").unwrap();
    ok(work, &["init"]);
    ok(work, &["env", "create", "prod"]);
    ok(work, &["fork", "main", "greeting"]);

    refused(work, &["edit", "app.shd", "--branch", "greeting"], &["`shadow edit` has no flag `--branch`", "here it is `--on greeting`"]);
    assert!(!ok(work, &["ls"]).contains("hello") && !ok(work, &["ls", "--on", "greeting"]).contains("hello"));
    ok(work, &["edit", "app.shd", "--on", "greeting"]);

    let serves = |env: &str| ok(work, &["env", "show", env]);
    let before = (serves("dev"), serves("prod"));
    refused(work, &["promote", "--env", "prod", "--from", "greeting"], &["`shadow promote` has no flag `--env`", "`shadow promote prod`"]);
    assert_eq!((serves("dev"), serves("prod")), before);
    ok(work, &["promote", "prod", "--from", "greeting"]);
    assert_ne!(serves("prod"), before.1);

    // A flag without its value would have been taken for the word "true".
    refused(work, &["edit", "app.shd", "--on"], &["`--on` needs a value"]);
}

#[test]
fn a_command_says_which_words_it_takes() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    ok(work, &["env", "create", "prod"]);
    let before = (ok(work, &["log"]), ok(work, &["env", "show", "prod"]));
    for (args, why) in [
        (&["promote", "prod", "wide"][..], &["`shadow promote` has no use for `wide`", "shadow promote [env]", "here it is `--from wide`"][..]),
        (&["promote", "prod", "--to", "wide"], &["`shadow promote` has no flag `--to`", "here it is `--from wide`"]),
        (&["env", "rm", "prod", "dev"], &["`shadow env rm` has no use for `dev`", "shadow env rm <env>"]),
        (&["env", "rm", "prod", "--grant", "Db"], &["`shadow env rm` has no flag `--grant`", "`shadow env create` and `shadow env set` have it"]),
        (&["rename", "greet"], &["`shadow rename` needs `<new>`", "shadow rename <old> <new>"]),
        (&["log", "main", "five"], &["`shadow log` has no use for `five`"]),
        (&["log", "--limit", "five"], &["--limit takes a number, not five"]),
        (&["scratch"], &["say which definitions", "`shadow scratch greet --out work.shd`"]),
        (&["lib", "ad", "std"], &["there is no `shadow lib ad`", "there is `shadow lib add`"]),
        (&["hub", "projct"], &["there is no `shadow hub projct`", "there is `shadow hub project`"]),
        (&["hub", "org"], &["`shadow hub org` needs `create`, `show` or `delete`", "shadow hub org create <name>"]),
        (&["promte", "prod"], &["unknown command `promte`", "`shadow promote`"]),
    ] {
        refused(work, args, why);
    }
    assert_eq!((ok(work, &["log"]), ok(work, &["env", "show", "prod"])), before);
}

#[test]
fn a_route_that_no_request_would_reach_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    for (route, why) in [
        ("GET /users/{id}=show", r#"--route 'GET /users/{id}=show': the path "/users/{id}": a value in a path is written as :name, so write "/users/:id""#),
        ("GET users=show", r#"the path "users" must start with /"#),
        ("/users=show", r#"a route says its method: write "GET /users""#),
        ("GTE /users=show", "GTE is no method that a route can have"),
        ("GET /users", r#"--route 'GET /users' names no function: write it as in --route "GET /users=api.hello""#),
        ("GET /users=", "names no function"),
    ] {
        refused(work, &["env", "create", "prod", "--route", route], &[why]);
        refused(work, &["env", "set", "dev", "--route", route], &[why]);
    }
    refused(work, &["env", "show", "prod"], &["no environment prod"]);
    // Small letters and blanks make no difference.
    let made = ok(work, &["env", "create", "prod", "--route", " get  /users/:id = show"]);
    assert!(made.contains("GET /users/:id  show"), "{made}");
    ok(work, &["env", "set", "prod", "--unroute", "get /users/:id"]);
    assert!(!ok(work, &["env", "show", "prod"]).contains("/users"));
}

#[test]
fn a_message_and_a_target_are_said_as_elsewhere() {
    let tmp = tempfile::tempdir().unwrap();
    let work = tmp.path();
    ok(work, &["init"]);
    let code = "fn bow(): Text { \"o\" }\nfn wave(name: Text): Text { \"o/ \" ++ name }\nfn waveTwice(name: Text): Text { wave(wave(name)) }\n";
    std::fs::write(work.join("wave.shd"), code).unwrap();
    ok(work, &["fork", "main", "waving"]);
    ok(work, &["save", "wave.shd", "--on", "waving", "-m", "Wave at people"]);
    assert!(ok(work, &["log", "waving"]).contains("Wave at people"));

    refused(work, &["merge", "waving", "wide", "--into", "main"], &["a merge goes into one branch, and here are two: wide and main"]);
    ok(work, &["merge", "waving", "--into", "main"]);
    assert!(ok(work, &["ls"]).contains("wave"));

    // Names, and what uses a name, go into one file.
    let file = |args: &[&str]| ok(work, &[&["scratch"], args].concat());
    let both = file(&["bow", "--callers", "wave"]);
    assert!(["//@ bow ", "//@ wave ", "//@ waveTwice "].iter().all(|n| both.matches(n).count() == 1), "{both}");
    assert!(both.contains("// pulled in: bow; wave and everything that uses it"), "{both}");
}

#[test]
fn help_goes_down_to_a_subcommand() {
    let tmp = tempfile::tempdir().unwrap();
    let help = |args: &[&str]| ok(tmp.path(), args);
    let set = help(&["help", "env", "set"]);
    assert!(set.contains("shadow env set <env>") && !set.contains("shadow env rm"), "{set}");
    assert_eq!(set, help(&["env", "set", "--help"]));
    assert!(help(&["lib", "publish", "--help"]).contains("--notes"));
}
