//! `shadow edit a.shd b.shd ...`: one edit per file, in order, in one process, ending where
//! running `shadow edit` once per file ends. The first file that fails stops it, and the files
//! before it stay saved. What somebody else changed since a file was saved stays too, and `shadow
//! pull` brings it into the file.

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

pub fn ok(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(o.status.success(), "shadow {}: {}{}", args.join(" "), String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    String::from_utf8_lossy(&o.stdout).into()
}

pub fn fails(work: &Path, args: &[&str]) -> String {
    let o = run(work, args);
    assert!(!o.status.success(), "shadow {} should fail: {}", args.join(" "), String::from_utf8_lossy(&o.stdout));
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

pub fn workspace(files: &[(&str, &str)]) -> tempfile::TempDir {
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
    assert!(ok(many.path(), &["test", "quadruples"]).contains("✓ quadruples"));
}

#[test]
fn the_first_failing_file_stops_the_rest() {
    let w = workspace(&[("a.shd", "fn one(): Int { 1 }\n"), ("bad.shd", "fn two(): Int { nope }\n"), ("c.shd", "fn three(): Int { 3 }\n")]);
    let out = fails(w.path(), &["edit", "a.shd", "bad.shd", "c.shd"]);
    assert!(out.contains("bad.shd"), "the error names the file: {out}");
    let ls = ok(w.path(), &["ls"]);
    assert!(ls.starts_with("one "), "a.shd stays saved: {ls}");
    assert!(!ls.contains("three "), "c.shd is not edited: {ls}");
    let out = fails(w.path(), &["edit", "a.shd", "c.shd", "--intent", "both"]);
    assert!(out.contains("several files"), "{out}");
}

#[test]
fn an_edit_can_go_on_to_promote() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init"]);
    std::fs::write(w.join("a.shd"), "fn hi(): Text { \"hi\" }\ntest greets { hi() == \"hi\" }\n").unwrap();
    let out = ok(w, &["edit", "a.shd", "--promote"]);
    assert!(out.contains("+ hi") && out.contains("✓ dev is now ") && out.contains("  1 test passes\n"), "{out}");
    assert!(out.contains("\n  ! dev has no routes yet: nothing says which function answers which address\n    help: add `fn router(): Router "), "{out}");
    // A failing test keeps the edit and stops the promote.
    std::fs::write(w.join("a.shd"), "fn hi(): Text { \"ho\" }\n").unwrap();
    ok(w, &["env", "create", "prod"]);
    let out = fails(w, &["edit", "a.shd", "--promote=prod"]);
    assert!(out.contains("~ hi") && out.contains(" can't go to prod yet\n  ✗ 1 test fails\n      greets: `hi() == \"hi\"` is false\n"), "{out}");
}

#[test]
fn promote_says_what_each_route_does_that_it_did_not() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-dev"]);
    let pages: String = (0..14).map(|i| format!("fn page{i}(_r: Request): Response {{ Response.text(200, \"{i}\") }}\n")).collect();
    let routes: Vec<String> = (0..14).map(|i| format!("Route.get(\"/p{i}\", page{i})")).collect();
    std::fs::write(w.join("a.shd"), format!("{pages}fn site(): Router {{ Router.routes([{}]) }}\n", routes.join(", "))).unwrap();
    ok(w, &["edit", "a.shd"]);
    ok(w, &["env", "create", "prod", "--grant", "Log", "--router", "site"]);
    ok(w, &["promote", "prod"]);
    std::fs::write(w.join("b.shd"), "fn page3(_r: Request): Response / {Log} { Log.info(\"three\"); Response.text(200, \"3\") }\n").unwrap();
    let out = ok(w, &["edit", "b.shd", "--promote=prod"]);
    assert!(out.ends_with("\n  + Change page3\n\n  ~ GET /p3  now uses Log\n  no tests\n"), "{out}");
}

/// Somebody else's edit on main, from no file of this folder.
fn ada(work: &Path, source: &str, intent: &str) {
    use std::io::Write;
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(["edit", "-", "--intent", intent]).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("SHADOW_AS", "human:ada");
    let mut c = c.stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::null()).spawn().unwrap();
    c.stdin.take().unwrap().write_all(source.as_bytes()).unwrap();
    assert!(c.wait().unwrap().success());
}

const APP: &str =
    "fn hello(name: Text): Text { \"Hello, ${name}!\" }\n\nfn home(): Text { hello(\"you\") }\n\nfn count(): Int { 1 }\n\nfn foot(): Text { \"Bye\" }\n";

#[test]
fn a_save_keeps_what_others_changed_and_a_pull_brings_it() {
    let dir = workspace(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["save", "app.shd"]);
    ada(w, "fn hello(name: Text): Text { \"Hi, ${name}!\" }\nfn foot(): Text { \"So long\" }", "Say hi");
    std::fs::write(w.join("app.shd"), APP.replace("{ 1 }", "{ 2 }")).unwrap();
    let out = ok(w, &["save", "app.shd"]);
    let says = "  ~ count\n  ! hello and foot are newer on main and stay as they are there: \"Say hi\" by ada, just now\n    shadow pull app.shd brings this into the file\n";
    assert!(out.starts_with("✓ main is now ") && out.ends_with(says), "{out}");
    let data: serde_json::Value = serde_json::from_str(&ok(w, &["save", "app.shd", "--json"])).unwrap();
    assert_eq!((&data["noop"], &data["left"][0]["name"], &data["left"][0]["author"]), (&true.into(), &"hello".into(), &"human:ada".into()));

    // Both changed `hello`.
    std::fs::write(w.join("app.shd"), APP.replace("{ 1 }", "{ 2 }").replace("Hello", "Hey")).unwrap();
    let out = fails(w, &["save", "app.shd"]);
    let says = "error[S0501]: `hello` was changed here and on main\n --> app.shd:1:4\n";
    assert!(out.starts_with(says) && out.contains("  = note: on main: \"Say hi\" by ada, just now\n"), "{out}");
    assert!(out.contains("help: put both changes into app.shd, then `shadow save app.shd --replace`"), "{out}");
    let data: serde_json::Value = serde_json::from_str(&fails(w, &["save", "app.shd", "--json"])).unwrap();
    assert_eq!((&data["error"]["conflicts"][0]["name"], &data["error"]["file"]), (&"hello".into(), &"app.shd".into()));

    // The rest comes into the file, from whatever folder it is named.
    std::fs::create_dir(w.join("docs")).unwrap();
    let pull = Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(["pull", "../app.shd"])
        .current_dir(w.join("docs"))
        .env("SHADOW_HOME", w.join(".shadow"))
        .env("NO_COLOR", "1")
        .output()
        .unwrap();
    let out = String::from_utf8(pull.stdout).unwrap();
    assert_eq!(pull.status.code(), Some(1), "something is left to do: {out}");
    assert!(out.starts_with("✓ ../app.shd has what changed on main\n  ~ foot  Say hi  ada  just now\n  ! `hello` was changed here and on main: "), "{out}");
    let text = std::fs::read_to_string(w.join("app.shd")).unwrap();
    assert!(text.contains("\"So long\"") && text.contains("\"Hey, ${name}!\"") && text.contains("fn count(): Int { 2 }"), "{text}");
    let out = fails(w, &["save", "app.shd", "--replace=helo"]);
    assert!(out.contains("--replace: app.shd has no `helo`") && out.contains("a similar name is there: `hello`"), "{out}");
    assert!(ok(w, &["save", "app.shd", "--replace=hello"]).ends_with("  ~ hello\n    used by home\n"));
    assert_eq!(ok(w, &["pull"]), "app.shd is up to date with main\n");
}

#[test]
fn a_file_with_nothing_to_save_is_said_in_a_word() {
    let dir = workspace(&[("a.shd", "fn one(): Int { 1 }\n"), ("b.shd", "fn two(): Int { 2 }\n"), ("c.shd", "fn three(): Int { 3 }\n")]);
    let w = dir.path();
    let nothing = fails(w, &["pull"]);
    assert!(nothing.contains("no file here was saved to main yet") && nothing.contains("name the files: `shadow pull app.shd`"), "{nothing}");
    let all = ["save", "a.shd", "b.shd", "c.shd"];
    ok(w, &all);
    std::fs::write(w.join("b.shd"), "fn two(): Int { 1 + 1 }\n").unwrap();
    let out = ok(w, &all);
    assert!(out.ends_with("  ~ two\nmain has all of a.shd, c.shd already\n") && out.lines().count() == 3, "{out}");
    assert_eq!(ok(w, &all), "main has all of a.shd, b.shd, c.shd already\n");
    assert_eq!(ok(w, &["pull"]), "3 files are up to date with main\n");
    // Taken out of its file, a definition is still on main.
    std::fs::write(w.join("a.shd"), "fn one(): Int { 1 }\nfn four(): Int { 4 }\nfn five(): Int { 5 }\n").unwrap();
    ok(w, &["save", "a.shd"]);
    std::fs::write(w.join("a.shd"), "fn one(): Int { 1 }\n").unwrap();
    let out = ok(w, &["save", "a.shd"]);
    assert_eq!(out, "main has all of a.shd already\n  ! four, five are no longer in a.shd, and still on main\n    shadow delete four five removes them\n");
    // Another change in the same file is no loss of the one before.
    std::fs::write(w.join("b.shd"), "fn six(): Int { 6 }\n").unwrap();
    assert!(ok(w, &["save", "b.shd"]).ends_with("  + six\n"));
}
