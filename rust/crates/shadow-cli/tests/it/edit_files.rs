//! `shadow save a.shd b.shd ..`, and `shadow save` alone for all files of the project: one change,
//! in which files may need each other and which is saved as a whole or not at all. What somebody
//! else changed since a file was saved stays, and `shadow pull` brings it into the file.

use std::path::Path;
use std::process::{Command, Output};

fn run(work: &Path, args: &[&str]) -> Output {
    run_in(work, "", args)
}

/// In a folder inside the project.
pub fn run_in(work: &Path, folder: &str, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_shadow"))
        .args(args)
        .current_dir(work.join(folder))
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

/// What the changes on main are called, the newest first.
fn titles(work: &Path) -> Vec<String> {
    let log: Vec<serde_json::Value> = serde_json::from_str(&ok(work, &["log", "--json"])).unwrap();
    log.iter().map(|l| l["intent"].as_str().unwrap().to_string()).collect()
}

#[test]
fn files_that_need_each_other_are_one_change() {
    let dir = workspace(&[
        ("a.shd", "fn half(n: Int): Int { n / two() }\n\ntest halves { quarter(8) == 2 }\n"),
        ("b.shd", "fn two(): Int { 2 }\n\nfn quarter(n: Int): Int { half(half(n)) }\n"),
        ("guide.md", "# Halving\n\n[quarter] is [half] twice.\n"),
    ]);
    let w = dir.path();
    let before = titles(w);
    let out = ok(w, &["save", "a.shd", "b.shd", "guide.md", "--intent", "Halve numbers"]);
    assert!(out.starts_with("✓ main is now ") && out.contains("  + half, halves, two, quarter\n"), "{out}");
    let after = [vec!["Halve numbers".to_string()], before].concat();
    assert_eq!(titles(w), after);
    assert_eq!((ok(w, &["test", "halves"]), ok(w, &["doc", "--list"])), ("✓ halves\n".into(), "guide guide\n".into()));
    assert_eq!(ok(w, &["save", "guide.md", "b.shd", "a.shd", "./a.shd"]), "main has all of guide.md, b.shd, a.shd already\n");

    // An error says which file it is in, and nothing is saved.
    std::fs::write(w.join("a.shd"), "fn half(n: Int): Int { n / 2 }\n").unwrap();
    std::fs::write(w.join("b.shd"), "fn quarter(n: Int): Int { half(half(n)) }\n\nfn third(n: Int): Int { n / three }\n").unwrap();
    let out = fails(w, &["save", "a.shd", "b.shd"]);
    assert!(
        out.contains("error[S0201]: unknown name `three`") && out.contains("\n --> b.shd:3:29  (in `third`)\n") && out.contains("\n3 | fn third("),
        "{out}"
    );
    let e: serde_json::Value = serde_json::from_str(&fails(w, &["save", "a.shd", "b.shd", "--json"])).unwrap();
    assert_eq!((&e["error"]["file"], &e["error"]["span"]["start"]["line"]), (&"b.shd".into(), &3.into()));
    assert_eq!(titles(w), after);

    // A name that is in both, too.
    std::fs::write(w.join("b.shd"), "\nfn half(n: Int): Int { n - n / 2 }\n").unwrap();
    let out = fails(w, &["save", "a.shd", "b.shd"]);
    assert!(out.contains("`half` is defined in two files\n --> b.shd:2:1\n") && out.contains("first defined here: a.shd:1:1"), "{out}");
}

#[test]
fn a_save_alone_is_for_all_files_of_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-dev", "--no-app"]);
    let out = fails(w, &["save"]);
    assert!(out.contains("there are no .shd files here yet") && out.contains("`shadow pull` writes the code that main has into files"), "{out}");
    for (file, text) in [
        ("app.shd", "fn home(): Text { greet(\"you\") }\n"),
        ("lib/greet.shd", "fn greet(who: Text): Text { \"Hello, ${who}!\" }\n"),
        ("docs/start.md", "# Start\n\nCall [home].\n"),
        ("notes.md", "Nobody saves this one: [no.such.thing]\n"),
        ("other/.shadow/config.json", "{}"),
        ("other/app.shd", "fn home(): Text { \"another project\" }\n"),
    ] {
        std::fs::create_dir_all(w.join(file).parent().unwrap()).unwrap();
        std::fs::write(w.join(file), text).unwrap();
    }
    let out = ok(w, &["save"]);
    assert!(out.starts_with("✓ main is now ") && out.ends_with("\n  + home, greet\n"), "{out}");
    assert_eq!(ok(w, &["save"]), "main has all of your files already\n");

    // A guide goes along once it was saved, a scratch file never does.
    ok(w, &["save", "docs/start.md"]);
    std::fs::write(w.join("docs/start.md"), "# Start\n\nCall [greet].\n").unwrap();
    ok(w, &["scratch", "greet", "--out", "edit.shd"]);
    let scratch = std::fs::read_to_string(w.join("edit.shd")).unwrap();
    std::fs::write(w.join("edit.shd"), scratch.replace("Hello", "Bye")).unwrap();
    let out = run_in(w, "lib", &["save"]).stdout;
    assert!(String::from_utf8_lossy(&out).contains("guide start"), "{}", String::from_utf8_lossy(&out));
    assert!(ok(w, &["view", "greet"]).contains("Hello") && ok(w, &["doc", "start"]).contains("greet"));
    let out = fails(w, &["save", "app.shd", "edit.shd"]);
    assert!(out.contains("edit.shd is a scratch file, which is saved by itself: `shadow save edit.shd`"), "{out}");
    let out = fails(w, &["save", "app.shd", "-"]);
    assert!(out.contains("`-` can't be saved with files"), "{out}");
}

#[test]
fn what_programs_read_says_which_file_it_is_about() {
    let dir = workspace(&[("a.shd", "fn one(): Int { 1 }\n\nfn two(): Int { 2 }\n\nfn four(): Int { 4 }\n"), ("b.shd", "fn three(): Int { 3 }\n")]);
    let w = dir.path();
    let json = |args: &[&str]| -> serde_json::Value { serde_json::from_str(&ok(w, args)).unwrap() };
    let saved = json(&["save", "a.shd", "b.shd", "--json"]);
    assert_eq!((saved["ops"].as_array().unwrap().len(), &saved["noop"]), (4, &false.into()));
    let version = saved["result"].as_str().unwrap().to_string();
    ada(w, "fn three(): Int { 1 + 2 }", "Add it up");
    std::fs::write(w.join("a.shd"), "fn one(): Int { let x = 1; 1 }\n\nfn four(): Int { 4 }\n").unwrap();
    for args in [&["save", "--json"][..], &["save", "a.shd", "b.shd", "--base", &version, "--json"]] {
        let saved = json(args);
        let left = &saved["left"];
        assert_eq!((left.as_array().unwrap().len(), &left[0]["name"], &left[0]["file"]), (1, &"three".into(), &"b.shd".into()), "{saved}");
        if !saved["noop"].as_bool().unwrap() {
            assert_eq!((&saved["warnings"][0]["lint"], &saved["warnings"][0]["file"]), (&"unused_variable".into(), &"a.shd".into()), "{saved}");
            assert_eq!(saved["gone"], serde_json::json!([{ "name": "two", "file": "a.shd" }]));
        }
    }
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
    let help = "help: `shadow pull app.shd` writes both versions into app.shd, for you to decide\nhelp: to keep what app.shd has, leave it so: `shadow save app.shd --replace`\n";
    assert!(out.contains(help), "{out}");
    let data: serde_json::Value = serde_json::from_str(&fails(w, &["save", "app.shd", "--json"])).unwrap();
    assert_eq!((&data["error"]["conflicts"][0]["name"], &data["error"]["file"]), (&"hello".into(), &"app.shd".into()));

    // The rest comes into the file, and both versions of that one, from whatever folder it is named.
    std::fs::create_dir(w.join("docs")).unwrap();
    let pull = run_in(w, "docs", &["pull", "../app.shd"]);
    let out = String::from_utf8(pull.stdout).unwrap();
    let says = "✓ ../app.shd has what changed on main
  ~ foot  Say hi  ada  just now

! 1 conflict, marked in ../app.shd:
  ../app.shd:2  hello  main: \"Say hi\" by ada

Next: write it as it should be, then shadow save ../app.shd
";
    assert_eq!((pull.status.code(), &*out), (Some(1), says), "something is left to do");
    let text = std::fs::read_to_string(w.join("app.shd")).unwrap();
    let hello = "fn hello(name: Text): Text {
<<<<<<< ../app.shd
  \"Hey, ${name}!\"
||||||| before
  \"Hello, ${name}!\"
=======
  \"Hi, ${name}!\"
>>>>>>> main: \"Say hi\" by ada
}
";
    assert!(text.starts_with(hello) && text.contains("\"So long\"") && text.contains("fn count(): Int { 2 }"), "{text}");
    std::fs::write(w.join("app.shd"), text.replace(hello, "fn hello(name: Text): Text { \"Hey, ${name}!\" }\n")).unwrap();
    assert!(ok(w, &["save", "app.shd"]).ends_with("  ~ hello\n    used by home\n"));
    assert_eq!(ok(w, &["pull"]), "app.shd is up to date with main\n");

    // Who knows already that theirs is the one says so.
    ada(w, "fn hello(name: Text): Text { \"Hello, ${name}.\" }", "Say it calmly");
    std::fs::write(w.join("app.shd"), text.replace(hello, "fn hello(name: Text): Text { \"Hey, you!\" }\n")).unwrap();
    assert!(fails(w, &["save", "app.shd"]).contains("\n  = note: on main: \"Say it calmly\" by ada, just now\n"));
    let out = fails(w, &["save", "app.shd", "--replace=helo"]);
    assert!(out.contains("--replace: app.shd has no `helo`") && out.contains("a similar name is there: `hello`"), "{out}");
    let out = ok(w, &["save", "app.shd", "--replace=hello"]);
    assert!(out.contains("\n  ~ hello\n    used by home\n"), "{out}");
    assert_eq!(ok(w, &["run", "hello", "Ada"]), "Hey, you!\n");
}

#[test]
fn two_changes_to_one_function_are_saved_together() {
    let cost = "fn cost(n: Int): Int {\n  let each = 3;\n  let post = 4;\n  n * each + post\n}\n";
    let dir = workspace(&[("app.shd", cost)]);
    let w = dir.path();
    ok(w, &["save", "app.shd"]);
    ada(w, &cost.replace("each = 3", "each = 30"), "Dearer");
    let mine = cost.replace("post = 4", "post = 40");
    std::fs::write(w.join("app.shd"), &mine).unwrap();
    let says = "! app.shd: `cost` was changed here and on main: \"Dearer\" by ada, just now\n  shadow save app.shd keeps both changes\n";
    assert_eq!(ok(w, &["pull"]), says);
    assert_eq!(std::fs::read_to_string(w.join("app.shd")).unwrap(), mine);
    let out = ok(w, &["save", "app.shd"]);
    let says = "  ~ cost\n  ! cost was changed on main too, which has both changes now: \"Dearer\" by ada, just now\n    shadow pull app.shd brings this into the file\n";
    assert!(out.ends_with(says), "{out}");
    assert!(ok(w, &["pull"]).starts_with("✓ app.shd has what changed on main\n  ~ cost"));
    let both = mine.replace("each = 3", "each = 30");
    assert_eq!(std::fs::read_to_string(w.join("app.shd")).unwrap(), both);
    assert_eq!(ok(w, &["save"]), "main has all of app.shd already\n");

    // Or first in the file, which is named for that.
    ada(w, &both.replace("each = 30", "each = 35"), "Dearer still");
    std::fs::write(w.join("app.shd"), both.replace("post = 40", "post = 45")).unwrap();
    assert_eq!(ok(w, &["pull", "app.shd"]), "✓ kept both changes to cost\n");
    let both = both.replace("each = 30", "each = 35").replace("post = 40", "post = 45");
    assert_eq!(std::fs::read_to_string(w.join("app.shd")).unwrap(), both);
    assert!(ok(w, &["save"]).ends_with("\n  ~ cost\n"));
}

#[test]
fn a_file_with_nothing_to_save_is_said_in_a_word() {
    let dir = workspace(&[("a.shd", "fn one(): Int { 1 }\n"), ("b.shd", "fn two(): Int { 2 }\n"), ("c.shd", "fn three(): Int { 3 }\n")]);
    let w = dir.path();
    let all = ["save", "a.shd", "b.shd", "c.shd"];
    ok(w, &all);
    std::fs::write(w.join("b.shd"), "fn two(): Int { 1 + 1 }\n").unwrap();
    let out = ok(w, &all);
    assert!(out.ends_with("\n  ~ two\n") && out.lines().count() == 2, "{out}");
    assert_eq!(ok(w, &all), "main has all of a.shd, b.shd, c.shd already\n");
    assert_eq!(ok(w, &["pull"]), "4 files are up to date with main\n");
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

#[test]
fn what_leaves_the_files_stays_on_the_branch_until_it_is_deleted() {
    let old = "fn old.one(): Int { 1 }\n\nfn old.two(): Int { old.one() + 1 }\n\n/// About these.\ndoc old.all\n";
    let dir = workspace(&[("old.shd", old)]);
    let w = dir.path();
    std::fs::create_dir(w.join("docs")).unwrap();
    std::fs::write(w.join("docs/intro.md"), "# Hello\n").unwrap();
    ok(w, &["save", "docs/intro.md", "old.shd", "app.shd"]);
    // An app of one's own in the place of the first page, and two files less.
    std::fs::write(w.join("app.shd"), "fn router(): Router { Router.routes([Route.get(\"/\", home)]) }\n\nfn home(): Html { <p>Mine</p> }\n").unwrap();
    for file in ["old.shd", "docs/intro.md"] {
        std::fs::remove_file(w.join(file)).unwrap();
    }
    let told = "  ! greet, greet.works are no longer in app.shd, and still on main
    shadow delete greet greet.works removes them
  ! docs/intro.md, old.shd are gone, and guide intro, old.one and 2 more are still on main
    shadow delete docs/intro.md old.shd removes them, shadow pull --all brings them back
";
    let out = ok(w, &["save"]);
    assert!(out.ends_with(&format!("\n  ~ home\n    used by router\n{told}")), "{out}");
    assert_eq!(ok(w, &["save"]), "main has all of app.shd already\n");

    let out = fails(w, &["delete", "old.one"]);
    let says = "error[S0503]: `old.one` is still used, so nothing was deleted\n  = note: old.two uses `old.one`\nhelp: change `old.two` first, or delete it at the same time: `shadow delete old.one old.two`\n";
    assert!(out.starts_with(says), "{out}");
    assert!(fails(w, &["delete", "app.shd"]).starts_with("error: app.shd is still there\nhelp: `shadow delete app.shd` takes what it had off main once "));
    assert!(fails(w, &["delete", "older.shd"]).starts_with("error[S0504]: older.shd was never saved to main here\n"));
    let out = run_in(w, "docs", &["delete", "../old.shd", "intro.md"]);
    let out = String::from_utf8(out.stdout).unwrap();
    assert!(out.ends_with("\n  - old.one, old.two\n  - docs of old.all\n  - guide intro\n") && out.lines().count() == 4, "{out}");
    assert_eq!(ok(w, &["delete", "old.shd"]), "main has nothing of old.shd any more\n");

    // For programs, and brought back.
    std::fs::write(w.join("b.shd"), "fn b(): Int { 1 }\n").unwrap();
    ok(w, &["save"]);
    std::fs::remove_file(w.join("b.shd")).unwrap();
    let data: serde_json::Value = serde_json::from_str(&ok(w, &["save", "--json"])).unwrap();
    assert_eq!(data["gone"], serde_json::json!([{ "name": "b", "file": "b.shd" }]));
    let out = ok(w, &["pull", "--all"]);
    assert!(out.contains("\n  + b  ") && out.contains("\n  + greet, greet.works  "), "{out}");
}
