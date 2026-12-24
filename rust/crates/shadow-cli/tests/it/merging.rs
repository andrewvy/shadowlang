//! `shadow merge`, `pick` and `back-out` in the folder that works on the branch: its files have what
//! came, and both versions of what somebody has to decide on. Saving them settles it.

use crate::edit_files::{fails, ok, run_in, workspace};
use crate::switch::{answer, project, read, write};
use serde_json::{Value, json};
use std::path::Path;

const APP: &str = r#"// What we say to people.

/// Says hello.
fn hello(name: Text): Text {
  "Hello, ${name}!"
}

fn bye(name: Text): Text {
  // Everybody by their first name.
  "Bye, ${name}!"
}

test hello.works {
  hello("Ada") == "Hello, Ada!"
}
"#;

/// Two branches that say another goodbye each. The folder is on main.
fn two_byes() -> tempfile::TempDir {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "kinder"]);
    write(w, "app.shd", &APP.replace("\"Bye, ", "\"Take care, "));
    ok(w, &["save", "--intent", "Say goodbye kindly"]);
    ok(w, &["switch", "main"]);
    write(w, "app.shd", &APP.replace("\"Bye, ", "\"See you, "));
    ok(w, &["save", "--intent", "Less final"]);
    dir
}

/// `bye` with both, in the order that they stand in.
fn marked((mine, my): (&str, &str), (theirs, their): (&str, &str)) -> String {
    let line = "  \"Bye, ${name}!\"\n";
    let says = |bye: &str| line.replace("Bye", bye);
    APP.replace(line, &format!("<<<<<<< {mine}\n{}||||||| before\n{line}=======\n{}>>>>>>> {theirs}\n", says(my), says(their)))
}

/// What a command says that leaves something to its reader.
fn left(work: &Path, args: &[&str]) -> String {
    let o = run_in(work, ".", args);
    let (out, err) = (String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    assert_eq!((o.status.code(), &*err), (Some(1), ""), "shadow {}: {out}", args.join(" "));
    out.into_owned()
}

/// The version of a branch.
fn version(work: &Path, branch: &str) -> String {
    ok(work, &["log", branch]).lines().next().unwrap().to_string()
}

fn held(work: &Path) -> Value {
    answer(work, &["changes"])["held"].clone()
}

/// The id of a branch's last change.
fn newest(work: &Path, branch: &str) -> String {
    answer(work, &["changes", branch, "--limit", "1"])["changes"][0]["id"].as_str().unwrap().to_string()
}

fn last(work: &Path) -> Value {
    answer(work, &["log"])[0]["intent"].clone()
}

#[test]
fn a_conflict_stands_in_the_file_until_somebody_has_decided() {
    let dir = two_byes();
    let w = dir.path();
    let said = "! 1 conflict, marked in app.shd:
  app.shd:10  bye  kinder: \"Say goodbye kindly\" by you

Next: write it as it should be, then shadow save
";
    assert_eq!(left(w, &["merge", "kinder"]), said);
    let both = marked(("main: \"Less final\" by you", "See you"), ("kinder: \"Say goodbye kindly\" by you", "Take care"));
    assert_eq!(read(w, "app.shd"), both);

    // Until then nothing is saved, and nothing else comes.
    let at = version(w, "main");
    let e = fails(w, &["save"]);
    let says = "error[S0114]: this conflict is still open\n  --> app.shd:10:1\n";
    assert!(e.starts_with(says) && !e.contains("as it was"), "{e}");
    let e = fails(w, &["merge", "kinder"]);
    assert!(e.starts_with(says) && e.contains("  = note: main is as it was\n"), "{e}");
    assert_eq!((version(w, "main"), read(w, "app.shd")), (at, both));

    write(w, "app.shd", &APP.replace("\"Bye, ${name}!\"", "\"See you, ${name}, take care!\""));
    let said = ok(w, &["save"]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n  ~ bye\n"), "{said}");
    assert_eq!((held(w), last(w)), (json!([]), json!("Resolve the conflict in bye")));
    assert_eq!(ok(w, &["run", "bye", "Ada"]), "See you, Ada, take care!\n");
    assert_eq!(ok(w, &["pull"]), "app.shd is up to date with main\n");
}

#[test]
fn it_is_told_to_programs() {
    let dir = two_byes();
    let w = dir.path();
    let o = run_in(w, ".", &["merge", "kinder", "--json"]);
    let v: Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!((o.status.code(), &v["held"][0]["name"]), (Some(1), &json!("bye")));
    let mut marked = v["files"][0]["marked"][0].clone();
    for side in marked["sides"].as_array_mut().unwrap() {
        assert!(side.as_object_mut().unwrap().remove("time").unwrap().is_string());
    }
    let side = |of: &str, intent: &str| json!({ "of": of, "gone": false, "author": "human:local", "intent": intent });
    let sides = [side("main", "Less final"), side("kinder", "Say goodbye kindly")];
    assert_eq!(marked, json!({ "name": "bye", "line": 10, "spots": 1, "open": true, "sides": sides }));
}

/// What was written meanwhile uses it by its older name, and comes with the new one.
#[test]
fn one_that_the_branch_renamed_keeps_its_name_in_all_files() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    let (leave, close) = ("\nfn leave(): Text {\n  bye(\"Ada\")\n}\n", "fn close(): Text {\n  bye(\"until tomorrow\")\n}\n");
    let app = APP.to_string() + leave;
    write(w, "app.shd", &app);
    ok(w, &["save"]);
    ok(w, &["switch", "kinder"]);
    ok(w, &["rename", "bye", "farewell"]);
    ok(w, &["pull"]);
    let mine = read(w, "app.shd").replace("\"Bye, ", "\"Take care, ");
    write(w, "app.shd", &mine);
    ok(w, &["save", "--intent", "Say goodbye kindly"]);
    ok(w, &["switch", "main"]);
    write(w, "app.shd", &app.replace("\"Bye, ", "\"See you, ").replace("bye(\"Ada\")", "bye(\"Ada and all\")"));
    write(w, "shop.shd", close);
    ok(w, &["save", "--intent", "Less final"]);
    ok(w, &["switch", "kinder"]);

    let said = left(w, &["merge", "main"]);
    assert!(said.contains("\n  app.shd:10  farewell  main: \"Less final\" by you\n"), "{said}");
    let both = marked(("kinder: \"Say goodbye kindly\" by you", "Take care"), ("main: \"Less final\" by you", "See you")) + leave;
    let renamed = |text: &str| text.replace("bye(", "farewell(");
    let both = both.replace("\"Ada\")\n}", "\"Ada and all\")\n}") + "\n" + close;
    assert_eq!(read(w, "app.shd"), renamed(&both));

    write(w, "app.shd", &(mine.replace("farewell(\"Ada\")", "farewell(\"Ada and all\")") + "\n" + &renamed(close)));
    ok(w, &["save"]);
    assert_eq!((held(w), last(w)), (json!([]), json!("Resolve the conflict in farewell")));
    assert_eq!(ok(w, &["run", "leave"]), "Take care, Ada and all!\n");
    assert!(!ok(w, &["ls"]).lines().any(|l| l.starts_with("bye ")));
    assert_eq!(ok(w, &["pull"]), "app.shd is up to date with kinder\n");
}

/// It goes on under its new name where it stands, with what somebody changed in it meanwhile.
#[test]
fn one_that_main_renamed_stays_in_the_files() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "kinder"]);
    ok(w, &["pull"]);
    let renamed_on_main = |from: &str, to: &str| {
        ok(w, &["switch", "main"]);
        ok(w, &["rename", from, to]);
        ok(w, &["pull"]);
        ok(w, &["switch", "kinder"]);
    };
    renamed_on_main("bye", "farewell");
    ok(w, &["merge", "main"]);
    assert_eq!(read(w, "app.shd"), APP.replace("bye(", "farewell("));
    assert_eq!(ok(w, &["pull"]), "app.shd is up to date with kinder\n");

    renamed_on_main("farewell", "goodbye");
    let mine = |bye: &str| APP.replace("bye(", bye).replace("\"Bye, ", "\"Take care, ");
    write(w, "app.shd", &mine("farewell("));
    let said = ok(w, &["merge", "main"]);
    assert!(said.ends_with("\n✓ kept both changes to goodbye\n"), "{said}");
    assert_eq!(read(w, "app.shd"), mine("goodbye("));
    ok(w, &["save"]);
    assert_eq!(ok(w, &["run", "goodbye", "Ada"]), "Take care, Ada!\n");
}

/// Everybody starts from main, so whoever works on a branch settles it there.
#[test]
fn a_branch_leaves_no_conflict_on_main() {
    let dir = two_byes();
    let w = dir.path();
    let (theirs, at) = (newest(w, "kinder"), version(w, "main"));
    let says = |what: &str, help: &str| format!("error[S0502]: {what} and main both changed bye, so main is as it was\nhelp: `{help}\n");
    let through = "shadow merge main` writes both versions into your files. Once they are saved, `shadow merge kinder` goes through";
    // From a branch that has nothing to do with it.
    ok(w, &["switch", "other"]);
    let e = fails(w, &["merge", "kinder", "main"]);
    assert!(e.starts_with(&says("kinder", &format!("shadow switch kinder`, then `{through}"))), "{e}");
    let e = fails(w, &["pick", &theirs, "--into", "main"]);
    assert!(e.starts_with(&says("that change", &format!("shadow switch main`, then `shadow pick {theirs}` writes both versions into your files"))), "{e}");
    ok(w, &["switch", "kinder"]);
    let e = fails(w, &["merge", "kinder"]);
    assert!(e.starts_with(&says("kinder", through)), "{e}");
    assert_eq!(version(w, "main"), at);

    let said = left(w, &["merge", "main"]);
    assert!(said.contains("\n  app.shd:10  bye  main: \"Less final\" by you\n"), "{said}");
    assert_eq!(read(w, "app.shd"), marked(("kinder: \"Say goodbye kindly\" by you", "Take care"), ("main: \"Less final\" by you", "See you")));
    write(w, "app.shd", &APP.replace("\"Bye, ", "\"Until then, "));
    ok(w, &["save"]);
    let said = ok(w, &["merge", "kinder"]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n  ~ bye\n\nNext: shadow switch main\n"), "{said}");
    assert_eq!(ok(w, &["run", "bye", "Ada", "--on", "main"]), "Until then, Ada!\n");
}

#[test]
fn a_file_that_cannot_be_read_holds_it_up() {
    let dir = two_byes();
    let w = dir.path();
    let at = version(w, "main");
    write(w, "new.shd", "fn half(");
    let e = fails(w, &["merge", "kinder"]);
    assert!(e.starts_with("error[S01") && e.contains("--> new.shd:1:") && e.contains("  = note: main is as it was\n"), "{e}");
    write(w, "new.shd", "fn one(): Int { 1 }\n\nfn one(): Int { 2 }\n");
    let e = fails(w, &["merge", "kinder"]);
    assert!(e.contains("new.shd") && e.contains("  = note: main is as it was\n"), "{e}");
    assert_eq!((version(w, "main"), held(w)), (at, json!([])));
}

/// What isn't saved yet is one of the sides: next to it, or together with it in one text.
#[test]
fn what_is_not_saved_stays_beside_what_came() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "kinder"]);
    let theirs = APP
        .replace("\"Bye, ", "\"Take care, ")
        .replace("/// Says hello.\n", "/// Greets somebody.\n")
        .replace("\"Hello, ${name}!\"\n", "Text.join([\"Hello\", name], \", \") ++ \"!\"\n");
    write(w, "app.shd", &theirs);
    ok(w, &["save", "--intent", "Say it better", "--as", "human:ada"]);
    ok(w, &["switch", "main"]);
    let mine =
        APP.replace("\"Bye, ", "\"See you, ").replace("hello(name: Text)", "hello(name: Text, _more: Int)").replace("hello(\"Ada\")", "hello(\"Ada\", 1)");
    write(w, "app.shd", &mine);
    let said = left(w, &["merge", "kinder"]);
    let says = "\n✓ kept both changes to hello\n
! 1 conflict, marked in app.shd:
  app.shd:10  bye  kinder: \"Say it better\" by ada

Next: write it as it should be, then shadow save
";
    assert!(said.starts_with("✓ main is now ") && said.ends_with(says), "{said}");
    let both = marked(("app.shd", "See you"), ("kinder: \"Say it better\" by ada", "Take care"));
    let hello = "/// Greets somebody.\nfn hello(name: Text, _more: Int): Text {\n  Text.join([\"Hello\", name], \", \") ++ \"!\"\n}";
    let both = both.replace("/// Says hello.\nfn hello(name: Text): Text {\n  \"Hello, ${name}!\"\n}", hello).replace("hello(\"Ada\")", "hello(\"Ada\", 1)");
    assert_eq!(read(w, "app.shd"), both);
    // On main there is only one version of either.
    assert_eq!(held(w), json!([]));
    write(w, "app.shd", &both.replace(&both[both.find("<<<<<<<").unwrap()..both.find(" by ada\n").unwrap() + 8], "  \"Bye bye, ${name}!\"\n"));
    let said = ok(w, &["save"]);
    assert!(said.contains("\n  ~ hello, bye, hello.works\n"), "{said}");
}

#[test]
fn what_is_new_comes_into_files_too() {
    let cart = "fn cart.count(items: List<Text>): Int {\n  List.length(items)\n}\n";
    let dir = project(&[("app.shd", APP), ("cart.shd", cart), ("README.md", "# Words\n")]);
    let w = dir.path();
    ok(w, &["save", "README.md"]);
    ok(w, &["switch", "shop"]);
    write(w, "app.shd", &(APP.to_string() + "\nfn thanks(): Text {\n  \"Thank you\"\n}\n"));
    let shop: Vec<String> = (1..=5).map(|n| format!("fn shop.shelf{n}(): Text {{\n  \"Shelf {n}\"\n}}\n")).collect();
    write(w, "shop.shd", &shop.join("\n"));
    write(w, "README.md", "# Words\n\nAnd a shop.\n");
    ok(w, &["save", "--intent", "Open a shop"]);
    ok(w, &["save", "README.md"]);
    let app = read(w, "app.shd");
    ok(w, &["switch", "main"]);
    assert_eq!((read(w, "shop.shd"), read(w, "README.md")), (String::new(), "# Words\n".into()));
    let said = ok(w, &["merge", "shop"]);
    assert!(said.starts_with("✓ main is now ") && said.contains("\n✓ app.shd and README.md have it too, and shop.shd is new\n"), "{said}");
    assert_eq!([read(w, "app.shd"), read(w, "shop.shd"), read(w, "README.md")], [app, shop.join("\n"), "# Words\n\nAnd a shop.\n".into()]);
    assert_eq!((ok(w, &["save"]), ok(w, &["pull"])), ("main has all of your files already\n".into(), "4 files are up to date with main\n".into()));
}

#[test]
fn one_change_comes_and_goes_with_the_files() {
    let dir = two_byes();
    let w = dir.path();
    let theirs = newest(w, "kinder");
    let said = ok(w, &["back-out", &newest(w, "main")]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n  ~ bye\n✓ app.shd has it too\n"), "{said}");
    assert_eq!(read(w, "app.shd"), APP);
    let said = ok(w, &["pick", &theirs]);
    assert!(said.ends_with("\n  ~ bye\n✓ app.shd has it too\n"), "{said}");
    assert_eq!(read(w, "app.shd"), APP.replace("\"Bye, ", "\"Take care, "));

    // Both changed it: no branch has the one that was picked.
    let dir = two_byes();
    let w = dir.path();
    let said = left(w, &["pick", &newest(w, "kinder")]);
    assert!(said.contains("\n  app.shd:10  bye  \"Say goodbye kindly\" by you\n"), "{said}");
    assert_eq!(read(w, "app.shd"), marked(("main: \"Less final\" by you", "See you"), ("\"Say goodbye kindly\" by you", "Take care")));
}

/// A merge into a branch that the folder isn't on changes no file. An answer says all, and how to
/// go on there.
#[test]
fn another_branch_is_settled_on_that_one() {
    let dir = two_byes();
    let w = dir.path();
    let files = read(w, "app.shd");
    let said = left(w, &["merge", "main", "kinder", "--as", "agent:claude"]);
    let says = "! kinder and main both changed bye. What main did:

~ bye  Less final, you just now
       1  fn bye(name: Text): Text {
  -    2    \"Bye, ${name}!\"
  +    2    \"See you, ${name}!\"
       3  }

Next:
  shadow switch kinder
  shadow pull app.shd
  write bye in app.shd as it should be
  shadow save app.shd
";
    assert_eq!(said.replace("by local just now", "you just now").replace("local just now", "you just now"), says);
    assert_eq!(read(w, "app.shd"), files);

    // Those steps, one after the other.
    let open = "
  ! bye still has two versions on kinder: \"Say goodbye kindly\" by you and \"Less final\" by you
    shadow pull app.shd writes both into the file, shadow save app.shd keeps the one that it has
";
    let said = ok(w, &["switch", "kinder"]);
    assert!(said.starts_with("✓ You work on kinder now") && said.ends_with(open), "{said}");
    let said = left(w, &["pull", "app.shd"]);
    assert_eq!(
        said,
        "! 1 conflict, marked in app.shd:\n  app.shd:10  bye  \"Less final\" by you\n\nNext: write it as it should be, then shadow save app.shd\n"
    );
    assert_eq!(read(w, "app.shd"), marked(("\"Say goodbye kindly\" by you", "Take care"), ("\"Less final\" by you", "See you")));
    write(w, "app.shd", &files);
    assert!(ok(w, &["save", "app.shd"]).ends_with("\n  ~ bye\n"));
    assert_eq!((held(w), last(w)), (json!([]), json!("Resolve the conflict in bye")));
    // main has it already.
    assert!(ok(w, &["merge", "kinder"]).starts_with("✓ main is now "));
}

/// The branch has it then, and the answer says why the files don't.
#[test]
fn a_file_in_the_way_is_told() {
    let dir = project(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["switch", "brand"]);
    write(w, "brand.shd", "asset logo = \"logo.svg\"\n");
    write(w, "logo.svg", "<svg/>");
    ok(w, &["save", "--intent", "Add a logo"]);
    ok(w, &["switch", "main"]);
    write(w, "logo.svg", "mine");
    let said = left(w, &["merge", "brand"]);
    let says = "
! Your files don't have it yet: logo.svg is there already, and main has another one
  Once that is put right, shadow pull brings it into them
";
    assert!(said.starts_with("✓ main is now ") && said.ends_with(says), "{said}");
    assert_eq!(read(w, "logo.svg"), "mine");
    std::fs::remove_file(w.join("logo.svg")).unwrap();
    ok(w, &["pull"]);
    assert_eq!(read(w, "logo.svg"), "<svg/>");
}

/// A folder without files of its own: what came is told as before.
#[test]
fn a_folder_without_files_is_told_what_came() {
    let dir = workspace(&[]);
    let w = dir.path();
    let _ = std::fs::remove_file(w.join("app.shd"));
    let save = |text: &str, on: &str| {
        let theirs = tempfile::tempdir().unwrap();
        write(theirs.path(), "x.shd", text);
        ok(w, &["save", theirs.path().join("x.shd").to_str().unwrap(), "--on", on, "--intent", "Say it"]);
    };
    save("fn hi(): Text { \"Hi\" }\n", "main");
    ok(w, &["fork", "louder"]);
    save("fn hi(): Text { \"HI\" }\n", "louder");
    let said = ok(w, &["merge", "louder"]);
    assert!(said.starts_with("✓ main is now ") && said.ends_with("\n  ~ hi\n"), "{said}");
    assert!(!w.join("app.shd").exists());
}
