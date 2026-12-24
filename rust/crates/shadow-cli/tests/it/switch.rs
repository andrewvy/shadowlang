//! `shadow switch`: a project's folder works on another branch from then on. Its files go along,
//! and what they say that nobody has saved is never lost to it.

use crate::edit_files::{fails, ok, run_in, workspace};
use crate::join::World;
use serde_json::{Value, json};
use std::path::Path;

const APP: &str = "fn hello(name: Text): Text {
  \"Hello, ${name}!\"
}

test hello.works {
  hello(\"Ada\") == \"Hello, Ada!\"
}
";
const TWO: &str = "fn cart.count(items: List<Text>): Int {
  List.length(items)
}
";

/// A project whose files are on main.
pub fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = workspace(&[]);
    std::fs::remove_file(dir.path().join("app.shd")).unwrap();
    for (name, text) in files {
        write(dir.path(), name, text);
    }
    ok(dir.path(), &["save", "--intent", "Start"]);
    dir
}

pub fn write(work: &Path, file: &str, text: &str) {
    let at = work.join(file);
    std::fs::create_dir_all(at.parent().unwrap()).unwrap();
    std::fs::write(at, text).unwrap();
}

/// What a file says. Empty: it isn't there.
pub fn read(work: &Path, file: &str) -> String {
    std::fs::read_to_string(work.join(file)).unwrap_or_default()
}

/// The first line of an answer without the version that it names, and the others.
fn lines(said: &str) -> Vec<&str> {
    said.lines().enumerate().map(|(i, l)| if i == 0 { l.split(", at ").next().unwrap() } else { l }).collect()
}

pub fn answer(work: &Path, args: &[&str]) -> Value {
    serde_json::from_str(&ok(work, &[args, &["--json"]].concat())).unwrap()
}

#[test]
fn each_branch_has_its_files_and_what_is_not_saved_in_them() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let louder = APP.replace("Hello, ${name}!", "HELLO, ${name}!").replace("Hello, Ada!", "HELLO, Ada!");
    write(w, "app.shd", &louder);
    write(w, "cart.shd", TWO);

    // What isn't saved comes along to a new branch, and no file changes.
    let said = ok(w, &["switch", "louder"]);
    let made = ["✓ Made louder from main", "  hello, hello.works, cart.count aren't saved yet, and came along"];
    assert_eq!(lines(&said), [&made[..], &["  shadow request open offers what you save on it to main"]].concat());
    assert_eq!((read(w, "app.shd"), read(w, "cart.shd")), (louder.clone(), TWO.into()));

    // It isn't on the branch that they came from.
    let said = ok(w, &["switch", "main"]);
    let gone = ["✓ You work on main now", "  ~ app.shd", "  - cart.shd", "  ! hello, hello.works, cart.count aren't saved. They stay with louder"];
    assert_eq!(lines(&said), gone);
    assert_eq!((read(w, "app.shd"), w.join("cart.shd").exists()), (APP.into(), false));
    assert_eq!(ok(w, &["save"]), "main has all of app.shd already\n");

    let said = ok(w, &["switch", "louder"]);
    let back = ["✓ You work on louder now", "  ~ app.shd", "  + cart.shd", "  hello, hello.works, cart.count aren't saved to louder yet"];
    assert_eq!(lines(&said), back);
    assert_eq!((read(w, "app.shd"), read(w, "cart.shd")), (louder, TWO.into()));

    // Every command is about it, unless it names another one.
    assert!(ok(w, &["save", "--intent", "Shout"]).starts_with("✓ louder is now "));
    assert_eq!((ok(w, &["run", "hello", "Bo"]), ok(w, &["run", "hello", "Bo", "--on", "main"])), ("HELLO, Bo!\n".into(), "Hello, Bo!\n".into()));
    let (here, main) = (answer(w, &["log"]), answer(w, &["log", "main"]));
    assert_eq!((&here[0]["intent"], &main[0]["intent"]), (&json!("Shout"), &json!("Start")));
    let shown = ok(w, &["branches"]);
    assert!(shown.starts_with("  main    ") && shown.contains("\n* louder  ") && shown.ends_with("  1 ahead  Shout\n"), "{shown}");
    assert_eq!(ok(w, &["switch"]), shown);
    ok(w, &["fork", "louder.more"]);
    assert_eq!(ok(w, &["run", "hello", "Bo", "--on", "louder.more"]), "HELLO, Bo!\n");
}

#[test]
fn after_a_merge_the_files_stay() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "cart"]);
    write(w, "cart.shd", TWO);
    ok(w, &["save", "--intent", "Count what is in it"]);
    let said = ok(w, &["merge", "cart"]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n\nNext: shadow switch main\n"), "{said}");
    assert_eq!(lines(&ok(w, &["switch", "main"])), ["✓ You work on main now", "  shadow branch rm cart deletes cart, main has all of it"]);
    assert_eq!((read(w, "app.shd"), read(w, "cart.shd")), (APP.into(), TWO.into()));
    assert_eq!((ok(w, &["save"]), ok(w, &["pull"])), ("main has all of your files already\n".into(), "2 files are up to date with main\n".into()));

    // A branch that goes on has what is new on it when one comes back.
    let more = TWO.replace("(items)", "(items) + 1");
    write(w, "cart.shd", &more);
    ok(w, &["save", "--intent", "One more"]);
    ok(w, &["merge", "main", "cart"]);
    let said = ok(w, &["switch", "cart"]);
    assert_eq!((lines(&said), read(w, "cart.shd")), (vec!["✓ You work on cart now"], more));
}

/// What others change on a branch meanwhile comes into the files when one is back on it. What both
/// changed stays as one has it, and is said.
#[test]
fn what_others_changed_comes_along() {
    let dir = project(&[("app.shd", APP), ("cart.shd", TWO)]);
    let w = dir.path();
    let mine = TWO.replace("List.length(items)", "List.length(items) * 1");
    write(w, "cart.shd", &mine);
    ok(w, &["switch", "side"]);
    write(w, "cart.shd", TWO);
    ok(w, &["switch", "main"]);
    write(w, "cart.shd", &mine);
    ok(w, &["switch", "side"]);

    let theirs = tempfile::tempdir().unwrap();
    write(theirs.path(), "x.shd", &format!("{}\nfn bye(): Text {{ \"Bye\" }}\n", APP.replace("Hello, ", "Good day, ")));
    write(theirs.path(), "y.shd", &TWO.replace("List.length(items)", "2"));
    for file in ["x.shd", "y.shd"] {
        ok(w, &["save", theirs.path().join(file).to_str().unwrap(), "--on", "main", "--as", "human:ada", "--intent", "Say it better"]);
    }
    let said = ok(w, &["switch", "main"]);
    let news = ["✓ You work on main now", "  ~ app.shd, cart.shd", "  cart.count isn't saved to main yet"];
    assert_eq!(lines(&said)[..3], news, "{said}");
    assert!(said.contains("✓ app.shd has what changed on main\n") && said.contains("! cart.shd: `cart.count` was changed here and on main"), "{said}");
    assert!(read(w, "app.shd").contains("Good day, ") && read(w, "app.shd").contains("fn bye()"), "{}", read(w, "app.shd"));
    assert_eq!(read(w, "cart.shd"), mine);
    assert!(fails(w, &["save"]).contains("error[S0501]: `cart.count` was changed here and on main"));
}

#[test]
fn guides_and_pictures_go_along() {
    const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    write(w, "README.md", "# Cart\n\nIt says hello.\n");
    ok(w, &["save", "README.md"]);
    ok(w, &["switch", "cart"]);
    write(w, "ui/logo.svg", SVG);
    write(w, "ui/logo.shd", "asset logo = \"logo.svg\"\n");
    write(w, "docs/cart.md", "# The cart\n");
    write(w, "README.md", "# Cart\n\nIt counts.\n");
    ok(w, &["save"]);
    ok(w, &["save", "README.md", "docs/cart.md"]);
    write(w, "notes.md", "Nobody's business\n");

    let said = ok(w, &["switch", "main"]);
    assert_eq!(lines(&said), ["✓ You work on main now", "  ~ README.md", "  - docs/cart.md, ui/logo.shd, ui/logo.svg"]);
    assert_eq!(read(w, "README.md"), "# Cart\n\nIt says hello.\n");
    assert!(!w.join("ui").exists() && !w.join("docs").exists() && w.join("notes.md").exists());

    let said = ok(w, &["switch", "cart"]);
    assert_eq!(lines(&said), ["✓ You work on cart now", "  ~ README.md", "  + docs/cart.md, ui/logo.shd, ui/logo.svg"]);
    assert_eq!((read(w, "ui/logo.svg"), read(w, "docs/cart.md")), (SVG.into(), "# The cart\n".into()));
}

/// All of the files change, or none.
#[test]
fn a_file_in_the_way_stops_it() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "cart"]);
    write(w, "app.shd", &APP.replace("Hello", "Hi"));
    write(w, "docs/cart.md", "# The cart\n");
    ok(w, &["save", "app.shd", "docs/cart.md"]);
    ok(w, &["switch", "main"]);
    write(w, "docs/cart.md", "My own notes\n");
    let said = fails(w, &["switch", "cart"]);
    assert!(said.starts_with("error: docs/cart.md is there already, and cart has another one\n"), "{said}");
    assert_eq!((read(w, "app.shd"), read(w, "docs/cart.md")), (APP.into(), "My own notes\n".into()));
    assert!(ok(w, &["branches"]).contains("* main "));
    // One that says the same isn't in the way.
    write(w, "docs/cart.md", "# The cart\n");
    assert_eq!(lines(&ok(w, &["switch", "cart"])), ["✓ You work on cart now", "  ~ app.shd"]);
}

/// Whatever command comes next puts right what a switch was cut off from.
#[test]
fn a_switch_that_was_cut_off_is_undone() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "cart"]);
    let mine = APP.replace("Hello", "Hi");
    write(w, "app.shd", &mine);
    write(w, "cart.shd", TWO);
    ok(w, &["switch", "main"]);

    // It was on its way from cart to main: app.shd is there already, and cart.shd is still to go.
    // Somebody has written new.shd since.
    let config = std::fs::read_to_string(w.join(".shadow/config.json")).unwrap();
    assert!(!config.contains("branch"), "{config}");
    let digest = shadow_core::asset::sha256_hex(APP.as_bytes());
    let going = json!({ "from": "cart", "to": { "app.shd": digest, "cart.shd": null, "new.shd": null } });
    write(w, ".shadow/files/switching.json", &going.to_string());
    write(w, "new.shd", "fn new(): Int { 1 }\n");
    let o = run_in(w, "", &["branches"]);
    let (said, told) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert!(o.status.success() && said.contains("* cart ") && told == "A switch was cut off here. The files are those of cart again.\n", "{said}{told}");
    assert_eq!((read(w, "app.shd"), read(w, "cart.shd"), read(w, "new.shd")), (mine, TWO.into(), "fn new(): Int { 1 }\n".into()));
    assert!(!w.join(".shadow/files/switching.json").exists());
    assert_eq!(lines(&ok(w, &["switch", "main"]))[1..3], ["  ~ app.shd", "  - cart.shd, new.shd"]);
}

#[test]
fn a_branch_that_is_gone_is_left_for_another() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "cart"]);
    write(w, "cart.shd", TWO);
    std::fs::remove_file(w.join(".shadow/store/refs/ns/cart")).unwrap();
    let said = fails(w, &["save"]);
    assert!(said.contains("this folder is on `cart`, and there is no such branch") && said.contains("help: `shadow switch main` goes to main"), "{said}");
    assert_eq!(fails(w, &["switch", "other"]).lines().next(), said.lines().next());
    let said = ok(w, &["switch", "main"]);
    assert_eq!(lines(&said), ["✓ You work on main now", "  - cart.shd", "  ! cart.count isn't saved. It stays with cart"]);

    // A new branch of that name starts with the files of this one. The others are kept.
    let said = ok(w, &["switch", "cart"]);
    let at = lines(&said)[1].strip_prefix("  ! cart.count of an older cart isn't saved: see ").unwrap().to_string();
    assert_eq!((read(w, &format!("{at}/cart.shd")), w.join("cart.shd").exists()), (TWO.into(), false));
}

#[test]
fn a_mistyped_name_makes_no_branch() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["fork", "feat/cart"]);
    for (typed, like) in [("mian", "main"), ("cart", "feat/cart"), ("feat/catr", "feat/cart"), ("feat/car", "feat/cart")] {
        let said = fails(w, &["switch", typed]);
        let help = format!("a branch with a similar name is there: `shadow switch {like}`");
        assert!(said.contains(&format!("there is no branch `{typed}`")) && said.contains(&help), "{said}");
    }
    ok(w, &["switch", "--new", "cart"]);
    for (args, says) in [
        (&["switch", "--new", "main"][..], "there is a branch main already"),
        (&["switch", "my cart"], "a branch can't be called `my cart`"),
        (&["switch", "../cart"], "a branch can't be called `../cart`"),
        (&["fork", "a//b"], "a branch can't be called `a//b`"),
        (&["switch", "--new"], "name the new branch"),
    ] {
        let said = fails(w, args);
        assert!(said.contains(says), "{args:?}: {said}");
    }
    assert!(fails(w, &["switch", "my cart"]).contains("`my-cart`"));
    // Two that somebody told apart by a number are two.
    ok(w, &["switch", "try-1"]);
    ok(w, &["switch", "try-2"]);
    assert!(ok(w, &["switch", "try-2"]).starts_with("You work on try-2 already, at "));
    assert_eq!(answer(w, &["branches"]).as_array().unwrap().len(), 5);
}

/// A script gets what changed, by file.
#[test]
fn a_script_gets_the_files() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    write(w, "cart.shd", TWO);
    let v = answer(w, &["switch", "cart"]);
    let unsaved = json!([{ "branch": "cart", "file": "cart.shd", "names": ["cart.count"] }]);
    assert_eq!((&v["branch"], &v["from"], &v["made"], &v["unsaved"]), (&json!("cart"), &json!("main"), &json!(true), &unsaved));
    let v = answer(w, &["switch", "main"]);
    assert_eq!((&v["changed"], &v["new"], &v["gone"], &v["unsaved"]), (&json!([]), &json!([]), &json!(["cart.shd"]), &unsaved));
    assert_eq!((&v["branch"], &v["made"], &v["files"]), (&json!("main"), &json!(false), &json!([])));
}

/// Only the branch changes for a store that several folders use.
#[test]
fn a_store_that_is_kept_elsewhere_has_no_files() {
    let (dir, own) = (project(&[("app.shd", APP)]), tempfile::tempdir().unwrap());
    let w = dir.path();
    std::fs::rename(w.join(".shadow"), w.join("store")).unwrap();
    write(own.path(), "cart.shd", TWO);
    let run = |args: &[&str]| {
        let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_shadow"));
        let o = c.args(args).current_dir(own.path()).env("SHADOW_HOME", w.join("store")).env("NO_COLOR", "1").output().unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    assert_eq!(lines(&run(&["switch", "cart"]))[0], "✓ Made cart from main");
    assert!(run(&["save", "cart.shd"]).starts_with("✓ cart is now "));
    assert_eq!(lines(&run(&["switch", "main"])), ["✓ You work on main now"]);
    assert_eq!(read(own.path(), "cart.shd"), TWO);
    assert!(run(&["save", "cart.shd"]).starts_with("✓ main is now "));
}

/// `dev` is where one tries out what one works on. What others use gets main.
#[test]
fn dev_gets_the_branch_and_what_others_use_gets_main() {
    let dir = project(&[("app.shd", "pub fn home(): Text { \"main\" }\n\nfn router(): Router { Router.routes([Route.get(\"/\", home)]) }\n")]);
    let w = dir.path();
    for env in ["dev", "prod"] {
        ok(w, &["env", "create", env, "--grant", "Log"]);
    }
    ok(w, &["switch", "cart"]);
    write(w, "app.shd", &read(w, "app.shd").replace("\"main\"", "\"cart\""));
    ok(w, &["save"]);
    ok(w, &["promote"]);
    ok(w, &["promote", "prod"]);
    let of = |branch: &str| answer(w, &["log", branch])[0]["result"].clone();
    let envs = answer(w, &["env", "ls"]);
    let serves = |env: &str| envs.as_array().unwrap().iter().find(|e| e["env"] == env).unwrap()["ns"].clone();
    assert_eq!((serves("dev"), serves("prod")), (of("cart"), of("main")));
    ok(w, &["promote", "prod", "--from", "cart"]);

    let registry = tempfile::tempdir().unwrap();
    let registry = registry.path().to_str().unwrap();
    for (version, on) in [("1.0.0", &[][..]), ("1.1.0", &["--on", "cart"])] {
        ok(w, &[&["lib", "publish", "acme/app", version, "--registry", registry], on].concat());
        ok(w, &["lib", "add", &format!("acme/app@{version}"), "--as", &format!("v{}", version.replace('.', "")), "--registry", registry]);
    }
    assert_eq!((ok(w, &["run", "v100.home"]), ok(w, &["run", "v110.home"])), ("main\n".into(), "cart\n".into()));
}

#[test]
fn a_request_offers_the_branch_that_one_is_on() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let said = fails(w, &["request", "open"]);
    assert!(said.contains("this folder is on main itself, so say which branch to offer"), "{said}");
    ok(w, &["switch", "cart"]);
    write(w, "cart.shd", TWO);
    ok(w, &["save", "--intent", "Count what is in it"]);
    write(w, "app.shd", &APP.replace("Hello", "Hi"));
    let said = ok(w, &["request", "open"]);
    let left = "  ! hello, hello.works aren't saved, and not in it: shadow save, then shadow request revise";
    assert_eq!(said.lines().collect::<Vec<_>>(), ["✓ Opened #1  Count what is in it", "  shadow request show", left]);
    // Words that aren't a branch are its title.
    ok(w, &["fork", "side"]);
    let v = answer(w, &["request", "open", "side", "Count", "them"]);
    assert_eq!((&v["source"], &v["title"]), (&json!("side"), &json!("Count them")));
    assert!(fails(w, &["request", "open", "sied"]).contains("sied"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_is_not_saved_goes_along_to_a_hub() {
    let hub = World::empty().await;
    let dir = project(&[("app.shd", APP), ("docs/plan.md", "# Plan\n\nSay hello.\n")]);
    let w = dir.path();
    ok(w, &["save", "docs/plan.md"]);
    ok(w, &["switch", "idea"]);
    let louder = APP.replace("Hello, ${name}!", "HELLO, ${name}!").replace("Hello, Ada!", "HELLO, Ada!");
    write(w, "app.shd", &louder);
    write(w, "docs/plan.md", "# Plan\n\nShout hello.\n");
    ok(w, &["switch", "main"]);
    let there = hub.shadow(&["hub", "use", "ada/web"]).current_dir(w).env("SHADOW_HOME", w.join(".shadow")).output().unwrap();
    let said = String::from_utf8_lossy(&there.stderr);
    assert!(there.status.success() && said.contains("their history and branch idea"), "{said}");

    let at_home = |args: &[&str]| {
        let o = hub.shadow(args).current_dir(w).env("SHADOW_HOME", w.join(".shadow")).output().unwrap();
        assert!(o.status.success(), "{args:?}: {}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8_lossy(&o.stdout).to_string()
    };
    assert_eq!(at_home(&["save"]), "main has all of your files already\n");
    let said = at_home(&["switch", "idea"]);
    let back = ["✓ You work on idea now", "  ~ app.shd, docs/plan.md", "  hello, hello.works, guide plan aren't saved to idea yet"];
    assert_eq!(lines(&said), back);
    assert_eq!((read(w, "app.shd"), read(w, "docs/plan.md")), (louder, "# Plan\n\nShout hello.\n".into()));
}
