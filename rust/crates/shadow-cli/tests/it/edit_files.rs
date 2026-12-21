//! `shadow edit a.shd b.shd ...`: one edit per file, in order, in one process, ending where
//! running `shadow edit` once per file ends. The first file that fails stops it, and the files
//! before it stay saved.

use std::path::Path;
use std::process::{Command, Output};

fn run(work: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work)
        .env("SHADOW_HOME", work.join(".shadow"))
        .env("SHADOW_CACHE_DIR", work.join("cache"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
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

fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init", "--no-dev"]);
    for (name, text) in files {
        std::fs::write(dir.path().join(name), text).unwrap();
    }
    dir
}

const FILES: &[(&str, &str)] = &[
    ("a.shd", "fn double(n: Int): Int { n * 2 }\n"),
    ("b.shd", "fn quad(n: Int): Int { double(double(n)) }\ntest quadruples { quad(1) == 4 }\n"),
    ("guide.md", "# Doubling\n\n`quad` is `double` twice.\n"),
    ("c.shd", "fn double(n: Int): Int { n + n }\n"),
];

#[test]
fn several_files_edit_as_one_edit_each() {
    let one = workspace(FILES);
    for (f, _) in FILES {
        ok(one.path(), &["edit", f]);
    }
    let many = workspace(FILES);
    ok(many.path(), &["edit", "a.shd", "b.shd", "guide.md", "c.shd"]);
    assert_eq!(ok(one.path(), &["ls", "--all"]), ok(many.path(), &["ls", "--all"]));
    assert_eq!(ok(one.path(), &["doc", "--list"]), ok(many.path(), &["doc", "--list"]));
    let ns = |w: &Path| -> String {
        let r: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(w.join(".shadow/store/refs/ns/main")).unwrap()).unwrap();
        r["ns"].as_str().unwrap().to_string()
    };
    assert_eq!(ns(one.path()), ns(many.path()));
    // One patch per code file, as one by one.
    let patches = |w: &Path| -> Vec<String> {
        let log: Vec<serde_json::Value> = serde_json::from_str(&ok(w, &["log", "--json"])).unwrap();
        log.iter().map(|l| l["patch"]["intent"].as_str().unwrap_or_default().to_string()).collect()
    };
    assert_eq!(patches(one.path()), patches(many.path()));
    assert!(patches(many.path()).len() >= 3);
    assert!(ok(many.path(), &["test"]).contains("quadruples"));
}

#[test]
fn the_first_failing_file_stops_the_rest() {
    let w = workspace(&[("a.shd", "fn one(): Int { 1 }\n"), ("bad.shd", "fn two(): Int { nope }\n"), ("c.shd", "fn three(): Int { 3 }\n")]);
    let out = fails(w.path(), &["edit", "a.shd", "bad.shd", "c.shd"]);
    assert!(out.contains("bad.shd"), "the error names the file: {out}");
    let ls = ok(w.path(), &["ls"]);
    assert!(ls.contains(" one"), "a.shd stays saved: {ls}");
    assert!(!ls.contains(" three"), "c.shd is not edited: {ls}");
    let out = fails(w.path(), &["edit", "a.shd", "c.shd", "--intent", "both"]);
    assert!(out.contains("several files"), "{out}");
}
