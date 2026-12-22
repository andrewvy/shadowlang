//! A flag that a command doesn't take is refused before the command does anything. It used to be
//! ignored, so `shadow promote --env prod` promoted dev.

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
