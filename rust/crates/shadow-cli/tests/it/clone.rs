//! `shadow clone`: a project of a Hub in a folder of its own, with its code as files. And how other
//! folders get the files of their project: by `shadow hub use` and by `shadow pull`.

use crate::common::tmp;
use crate::edit_files::ok;
use crate::join::World;
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Output, Stdio};

const NOTES: &str = "/// A thing to remember.
type Note = { text: Text }

/// What one looks like in a list.
fn notes.line(n: Note): Text { \"- ${n.text}\" }

test notes.line.works { notes.line(Note { text: \"Milk\" }) == \"- Milk\" }
";

/// `shadow` in a folder that has no project yet, on a computer that is signed in to the Hub.
fn shadow(w: &World, folder: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(folder).env("SHADOW_HUB_SESSION", w.work.join("session.json")).env("SHADOW_CACHE_DIR", w.work.join("cache"));
    c.env("NO_COLOR", "1").stdin(Stdio::null());
    c
}

fn said(o: Output) -> (bool, String) {
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn there(folder: &Path) -> Vec<String> {
    let mut all: Vec<String> = std::fs::read_dir(folder).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
    all.sort();
    all
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_project_comes_as_a_folder_of_files() {
    let w = World::new().await;
    std::fs::create_dir(w.work.join("docs")).unwrap();
    std::fs::write(w.work.join("notes.shd"), NOTES).unwrap();
    std::fs::write(w.work.join("docs/usage.md"), "# Usage\n\nWrite it down.\n").unwrap();
    w.morgan(&["save", "notes.shd", "docs/usage.md"]);

    let at = tmp();
    let run = |folder: &Path, args: &[&str]| said(shadow(&w, folder, args).output().unwrap());
    let (well, out) = run(&at, &["clone", "ada/web"]);
    let says = "
  web.shd         Note, home, notes.line, notes.line.works
  docs/usage.md
  AGENTS.md       tells coding agents how to work here

Next: cd web
";
    let first = format!("✓ Cloned ada/web into web: 4 definitions on main, environments dev, prod and staging.\n  {}/ada/web\n", w.url);
    assert_eq!((well, out), (true, first + says));
    let web = at.join("web");
    assert_eq!(there(&web), [".shadow", "AGENTS.md", "CLAUDE.md", "docs", "web.shd"]);
    let code = std::fs::read_to_string(web.join("web.shd")).unwrap();
    assert!(code.starts_with("/// A thing to remember.\ntype Note = {\n  text: Text\n}\n\nfn home(): Text {"), "{code}");
    assert!(code.contains("\n\n/// What one looks like in a list.\nfn notes.line(n: Note): Text {\n  \"- ${n.text}\"\n}\n\ntest notes.line.works {"), "{code}");

    // It has them as if they had been saved from there.
    assert_eq!(run(&web, &["save", "web.shd", "docs/usage.md"]), (true, "main has all of web.shd, docs/usage.md already\n".into()));
    std::fs::write(web.join("web.shd"), code.replace("- $", "* $").replace("- Milk", "* Milk")).unwrap();
    let (well, out) = run(&web, &["save", "web.shd"]);
    assert!(well && out.contains("  ~ notes.line, notes.line.works\n"), "{out}");
    assert!(w.morgan(&["pull"]).starts_with("✓ notes.shd has what changed on main\n"));

    // Once is enough.
    let (well, out) = run(&at, &["clone", "ada/web"]);
    assert!(!well && out.contains("web has ada/web already") && out.contains("`shadow pull` in web brings what others changed into its files"), "{out}");

    // A script gets the names of its files.
    let (well, out) = run(&at, &["clone", "ada/web", "again", "--json"]);
    let data: Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"));
    assert_eq!((well, &data["folder"], &data["definitions"]), (true, &"again".into(), &4.into()));
    assert_eq!(data["files"], serde_json::json!(["web.shd", "docs/usage.md", "AGENTS.md", "CLAUDE.md"]));

    // A new folder that is given the project gets them too.
    let own = at.join("own");
    std::fs::create_dir(&own).unwrap();
    let (well, out) = run(&own, &["hub", "use", "ada/web"]);
    assert!(well && out.starts_with("✓ This folder now uses ada/web: 4 definitions on main") && out.contains("\n  web.shd "), "{out}");
    assert_eq!(there(&own), there(&web));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_clone_that_can_not_be_leaves_nothing() {
    let w = World::new().await;
    let at = tmp();
    std::fs::create_dir(at.join("full")).unwrap();
    std::fs::write(at.join("full/mine.txt"), "Mine").unwrap();
    let host = w.url.trim_start_matches("http://");
    let refused = |args: &[&str], more: &[(&str, &str)]| {
        let (well, out) = said(shadow(&w, &at, args).envs(more.iter().copied()).output().unwrap());
        assert!(!well, "{args:?}: {out}");
        assert_eq!(there(&at), ["full"], "{args:?}");
        out
    };
    let out = refused(&["clone", "ada/wep"], &[]);
    let says = format!("no project ada/wep on {host}, or not one you can see");
    assert!(out.contains(&says) && out.contains("you have one with a similar name: `shadow clone ada/web`"), "{out}");
    let out = refused(&["clone", "ada/web", "full"], &[]);
    assert!(out.contains("full is there already, a folder with something in it") && out.contains("`shadow clone ada/web <folder>`"), "{out}");
    let out = refused(&["clone", "ada/web", "--on", "nope"], &[]);
    assert!(out.contains("no branch named 'nope'"), "{out}");
    let out = refused(&["clone", "ada/web"], &[("SHADOW_HOME", "elsewhere")]);
    assert!(out.contains("SHADOW_HOME is set"), "{out}");
    let nobody = at.join("full/nobody.json");
    let out = refused(&["clone", &format!("{}/ada/web", w.url)], &[("SHADOW_HUB_SESSION", nobody.to_str().unwrap())]);
    assert!(out.contains(&format!("not signed in to {host}")) && out.contains("`shadow hub login http://"), "{out}");
    assert_eq!(there(&at.join("full")), ["mine.txt"]);
}

#[test]
fn a_pull_brings_all_of_the_code_where_there_is_none() {
    let w = tmp().join("notes");
    std::fs::create_dir(&w).unwrap();
    ok(&w, &["init", "--no-app", "--no-agents"]);
    std::fs::write(w.join("mine.shd"), NOTES).unwrap();
    ok(&w, &["save", "mine.shd"]);
    std::fs::remove_file(w.join("mine.shd")).unwrap();
    assert_eq!(ok(&w, &["pull"]), "✓ Wrote main's code to notes.shd\n  notes.shd   Note, notes.line, notes.line.works\n");
    assert_eq!(ok(&w, &["pull"]), "notes.shd is up to date with main\n");
}
