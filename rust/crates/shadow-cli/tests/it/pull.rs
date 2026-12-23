//! `shadow pull`: what others added to a branch comes into the files of a project, or into new
//! ones, and no file that is there is lost to it.

use crate::edit_files::{fails, ok, workspace};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::process::Command;

const APP: &str = "type Todo = { title: Text }

fn todos.row(t: Todo): Html { <p>{t.title}</p> }

fn router(): Router { Router.routes([Route.get(\"/\", home)]) }

fn home(): Html { <main>{todos.row(Todo { title: \"Milk\" })}</main> }
";

/// The notes about saved files that a project has.
fn notes(work: &Path) -> Vec<PathBuf> {
    std::fs::read_dir(work.join(".shadow/saved")).into_iter().flatten().map(|f| f.unwrap().path()).collect()
}

/// Files that somebody else saves, from a folder of their own.
fn ada(work: &Path, files: &[(&str, &str)], intent: &str) {
    let (own, before) = (tempfile::tempdir().unwrap(), notes(work));
    for (name, text) in files {
        std::fs::write(own.path().join(name), text).unwrap();
    }
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(["save", "--intent", intent]).args(files.iter().map(|(name, _)| name).filter(|name| !name.ends_with(".svg")));
    c.current_dir(own.path()).env("SHADOW_HOME", work.join(".shadow")).env("SHADOW_CACHE_DIR", work.join("cache")).env("SHADOW_AS", "human:ada");
    let o = c.env("NO_COLOR", "1").output().unwrap();
    assert!(o.status.success(), "{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
    // What is noted about them is not known here.
    notes(work).iter().filter(|f| !before.contains(f)).for_each(|f| std::fs::remove_file(f).unwrap());
}

fn read(work: &Path, file: &str) -> String {
    std::fs::read_to_string(work.join(file)).unwrap_or_default()
}

fn write(work: &Path, file: &str, text: &str) {
    std::fs::write(work.join(file), text).unwrap();
}

const SVG: &str = "<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>";

#[test]
fn what_is_new_comes_into_the_files() {
    let dir = workspace(&[("app.shd", APP)]);
    let w = dir.path();
    ok(w, &["save"]);
    let more = "/// How many there are.
fn todos.count(all: List<Todo>): Int { List.length(all) }

test todos.row.shows { Html.render(todos.row(Todo { title: \"a\" })) == \"<p>a</p>\" }

fn home(): Html { <main><h1>\"Todos\"</h1>{todos.row(Todo { title: \"Milk\" })}</main> }
";
    ada(w, &[("more.shd", more)], "Count them");
    ada(w, &[("brand.shd", "asset logo = \"logo.svg\"\n"), ("logo.svg", SVG), ("set-up.md", "# Set up\n"), ("README.md", "# Todos\n")], "Brand");

    let out = ok(w, &["pull"]);
    let says = "✓ app.shd has what changed on main
  ~ home                          Count them  ada  just now
  + logo                          Brand       ada  just now
  + todos.count, todos.row.shows  Count them  ada  just now
✓ README.md is new
✓ docs/set-up.md is new
";
    assert_eq!(out, says);
    let row = "fn todos.row(t: Todo): Html { <p>{t.title}</p> }

test todos.row.shows {
  Html.render(todos.row(Todo { title: \"a\" })) == \"<p>a</p>\"
}

fn router()";
    let app = read(w, "app.shd");
    assert!(app.starts_with("type Todo = { title: Text }\n") && app.contains(row), "{app}");
    assert!(app.ends_with("asset logo = \"logo.svg\"\n\n/// How many there are.\nfn todos.count(all: List<Todo>): Int {\n  List.length(all)\n}\n"), "{app}");
    assert_eq!((&*read(w, "logo.svg"), &*read(w, "docs/set-up.md")), (SVG, "# Set up\n"));
    assert_eq!(ok(w, &["pull"]), "3 files are up to date with main\n");
    assert_eq!(ok(w, &["save"]), "main has all of your files already\n");

    // For a program: only the files that something happened to.
    assert_eq!(serde_json::from_str::<Value>(&ok(w, &["pull", "--json"])).unwrap(), json!({ "branch": "main", "files": [] }));
    ada(w, &[("more.shd", "fn todos.none(): Int { 0 }\n")], "None");
    let data: Value = serde_json::from_str(&ok(w, &["pull", "--json"])).unwrap();
    assert_eq!(data["files"], json!([{ "file": "app.shd", "took": [], "both": [], "wrote": ["todos.none"] }]));

    // What both changed is told for its file, and doesn't hold up the rest.
    write(w, "app.shd", &read(w, "app.shd").replace("\"Todos\"", "\"Mine\""));
    ada(w, &[("more.shd", "fn home(): Html { <main>\"Theirs\"</main> }\n"), ("next.md", "# Next\n")], "Shorter");
    let out = fails(w, &["pull"]);
    let says = "! app.shd: `home` was changed here and on main: \"Shorter\" by ada, just now
  put both changes into app.shd (shadow view home shows what main has), then shadow save app.shd --replace
✓ docs/next.md is new
";
    assert_eq!(out, says);
}

#[test]
fn a_file_that_is_there_is_not_written_over() {
    let dir = workspace(&[("app.shd", APP), ("README.md", "# Mine\n"), ("logo.svg", "mine")]);
    let w = dir.path();
    ok(w, &["save"]);
    ada(w, &[("brand.shd", "asset logo = \"logo.svg\"\n"), ("logo.svg", SVG), ("README.md", "# Todos\n"), ("more.md", "# More\n")], "Brand");
    let out = fails(w, &["pull"]);
    assert!(out.contains("logo.svg is there already, and main has another one") && out.contains("move it somewhere else"), "{out}");
    assert_eq!((&*read(w, "app.shd"), &*read(w, "logo.svg"), w.join("docs").exists()), (APP, "mine", false));

    std::fs::rename(w.join("logo.svg"), w.join("old.svg")).unwrap();
    let out = ok(w, &["pull"]);
    assert!(out.ends_with("\n✓ docs/more.md is new\n  ! README.md was there already and stays. main has another one\n"), "{out}");
    assert_eq!((&*read(w, "README.md"), &*read(w, "logo.svg")), ("# Mine\n", SVG));
    // Told once.
    assert_eq!(ok(w, &["pull"]), "2 files are up to date with main\n");
}

#[test]
fn a_loose_file_of_a_large_project_stays_what_it_is() {
    let dir = tempfile::tempdir().unwrap();
    let w = dir.path();
    ok(w, &["init", "--no-dev", "--no-app"]);
    ada(w, &[("app.shd", APP)], "First");
    write(w, "count.shd", "fn todos.count(all: List<Todo>): Int { List.length(all) }\n");
    ok(w, &["save"]);
    let out = "count.shd is up to date with main\nmain has 4 definitions that no file here has\n  shadow pull --all writes them into files\n";
    assert_eq!(ok(w, &["pull"]), out);
    ada(w, &[("more.shd", "fn todos.none(): Int { 0 }\n")], "None");
    let data: Value = serde_json::from_str(&ok(w, &["pull", "--json"])).unwrap();
    assert_eq!((&data["files"], &data["inNoFile"]), (&json!([]), &json!({ "new": ["todos.none"], "all": 5 })));
    ada(w, &[("more.shd", "fn todos.all(): Int { 1 }\n")], "All");
    let out = "count.shd is up to date with main\nmain has 1 new definition, in no file here: todos.all\n  shadow pull --all writes it into a file, and 5 more that no file here has\n";
    assert_eq!(ok(w, &["pull"]), out);
    // A file that is named gets only what changed of what it has.
    assert_eq!(ok(w, &["pull", "count.shd"]), "count.shd is up to date with main\n");
    let out = fails(w, &["pull", "count.shd", "--all"]);
    assert!(out.contains("--all is for all files of the project: `shadow pull --all`"), "{out}");
    let out = ok(w, &["pull", "--all"]);
    assert!(out.starts_with("✓ count.shd has what is new on main\n") && out.contains("  + Todo, router, home, todos.row  "), "{out}");
    assert_eq!(ok(w, &["save"]), "main has all of count.shd already\n");
}
