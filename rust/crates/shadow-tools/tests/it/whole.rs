//! A branch written out as files: all of it, in a form that saves as what it was.

use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_store::MemoryStore;
use shadow_tools::saved::{File, Notes, Options, Replace, Whole, save, whole};
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::Arc;

const APP: &str = r##"/// What there is to do, and by when.
doc todos

/// A thing to do.
type Todo = {
  /// What it is.
  #[was("name")] title: Text,
  done: Bool,
}

trait Show<a> { fn show(x: a): Text }

asset ui.logo = "logo.svg"

origin mail = "https://api.mail.example"

table todos: Table<Text, Todo>

/// The pages.
fn router(): Router { Router.routes([Route.get("/", home), Route.post("/add", todos.add)]) }

fn home(): Html / {Db} { <main><img src={ui.logo}/>{List.map(Table.rows(todos), fn(t) => <p>{Show.show(t)}</p>)}</main> }

/// Adds one.
fn todos.add(
  /// Its `title` is in the form.
  req: Request,
): Response { Response.redirect("/") }

impl Show<Todo> { fn show(t: Todo): Text { if t.done { "done" } else { greet(t.title) } } }

fn greet(name: Text): Text { "Hello, ${name}!" }

test greet.works { greet("Ada") == "Hello, Ada!" }

pub fn todos.count(all: List<Todo>): Int { List.length(all) }

test todos.count.works { todos.count([fixture.todo()]) == 1 }

fn fixture.todo(): Todo { Todo { title: "Water the plants", done: false } }
"##;

const LOGO: &[u8] = b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"1\" height=\"1\"></svg>";

async fn environments(dir: &Path) -> Environments {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    Environments::new(cb, Keyring::new(dir.join("keys"), store).unwrap(), EnvOptions::default())
}

fn edit(source: &str) -> EditRequest {
    EditRequest { source: Some(source.into()), assets: vec![("logo.svg".into(), LOGO.to_vec())], author: "human:ada".into(), ..Default::default() }
}

fn paths(w: &Whole) -> Vec<&str> {
    w.files.iter().map(|f| f.path.as_str()).collect()
}

#[tokio::test]
async fn the_files_of_a_branch_are_all_of_it() {
    let dir = tempfile::tempdir().unwrap();
    let mut envs = environments(dir.path()).await;
    let guides = [("README".to_string(), "# To do\n\nWhat is left.".to_string()), ("set-up".to_string(), "# Set up".to_string())];
    let done = envs.cb.edit("main", &EditRequest { guides: guides.into_iter().collect(), ..edit(APP) }).await.unwrap();
    let w = whole(&mut envs, "main", "chores").await.unwrap();
    assert_eq!(paths(&w), ["app.shd", "README.md", "docs/set-up.md"]);
    let app = &w.files[0];
    let names = ["mail", "ui.logo", "Show", "Todo", "Show.Todo", "todos", "router", "home", "greet", "greet.works", "todos.add"];
    assert_eq!(app.names, [&names[..], &["todos.count", "todos.count.works", "fixture.todo"]].concat());
    assert!(app.text.starts_with("/// What there is to do, and by when.\ndoc todos\n\norigin mail = "), "{}", app.text);
    assert!(app.text.contains("\nasset ui.logo = \"logo.svg\"\n") && app.assets == [("logo.svg".to_string(), LOGO.to_vec())]);
    assert!(app.text.contains("#[was(\"name\")] title: Text") && app.text.contains("  /// Its `title` is in the form.\n  req: Request,"), "{}", app.text);
    assert_eq!((&*w.files[1].text, &*w.files[2].text), ("# To do\n\nWhat is left.\n", "# Set up\n"));

    // They say the same as the branch, for somebody who starts a project with them.
    let mut other = environments(dir.path()).await;
    let theirs: Vec<(String, String)> = w.files[1..].iter().zip(["README", "set-up"]).map(|(f, guide)| (guide.into(), f.text.clone())).collect();
    let again = other.cb.edit("main", &EditRequest { guides: theirs.into_iter().collect(), ..edit(&app.text) }).await.unwrap();
    assert_eq!((again.result, again.doc_map), (done.result, done.doc_map));
}

#[tokio::test]
async fn a_folder_with_them_has_saved_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut envs = environments(dir.path()).await;
    envs.cb.edit("main", &edit(APP)).await.unwrap();
    let w = whole(&mut envs, "main", "chores").await.unwrap();
    let (text, notes) = (w.files[0].text.clone(), Notes::new(dir.path(), ""));
    w.keep(&notes, "main");
    assert_eq!(notes.files("main"), ["app.shd"]);
    // Somebody else changes one thing, and the one who has the files another.
    envs.cb.edit("main", &edit("fn greet(name: Text): Text { \"Hi, ${name}!\" }\n\ntest greet.works { greet(\"Ada\") == \"Hi, Ada!\" }")).await.unwrap();
    let mine = text.replace("<main>", "<main><h1>\"To do\"</h1>");
    let assets = [("logo.svg".to_string(), LOGO.to_vec())];
    let file = File { path: "app.shd", label: "app.shd", text: &mine, assets: &assets, guide: None };
    let o = Options {
        branch: "main",
        here: "main",
        base: None,
        author: "human:grace",
        intent: "",
        lints: Default::default(),
        replace: Replace::Nothing,
        all: false,
    };
    let saved = save(&mut envs, &notes, &[file], &o).await.unwrap();
    assert_eq!(saved.left.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(), ["greet", "greet.works"]);
    assert_eq!(saved.edit.ops.iter().flat_map(|op| op.names()).collect::<BTreeSet<_>>(), BTreeSet::from(["home", "router"]));
}

#[tokio::test]
async fn a_project_that_is_no_app_has_a_file_of_its_own_name() {
    let dir = tempfile::tempdir().unwrap();
    let mut envs = environments(dir.path()).await;
    assert_eq!(paths(&whole(&mut envs, "main", "slugs").await.unwrap()), [""; 0]);
    envs.cb.edit("main", &edit("pub fn slug(t: Text): Text { t }")).await.unwrap();
    assert_eq!(paths(&whole(&mut envs, "main", "slugs").await.unwrap()), ["slugs.shd"]);
    let e = whole(&mut envs, "nope", "slugs").await.err().unwrap();
    assert_eq!((&*e.code, e.text.as_str()), ("missing", "no branch named 'nope'"));
}

#[tokio::test]
async fn assets_of_one_name_have_files_of_their_own() {
    let dir = tempfile::tempdir().unwrap();
    let mut envs = environments(dir.path()).await;
    let theirs = "asset shop.logo = \"other.svg\"\n\nasset ui.logo = \"logo.svg\"\n\nasset mail.logo = \"logo.svg\"";
    let other = LOGO.iter().map(|b| if *b == b'1' { b'2' } else { *b }).collect::<Vec<u8>>();
    let assets = vec![("logo.svg".to_string(), LOGO.to_vec()), ("other.svg".to_string(), other.clone())];
    envs.cb.edit("main", &EditRequest { assets, ..edit(theirs) }).await.unwrap();
    let w = whole(&mut envs, "main", "shop").await.unwrap();
    assert_eq!(w.files[0].text, "asset mail.logo = \"logo.svg\"\nasset shop.logo = \"shop-logo.svg\"\nasset ui.logo = \"logo.svg\"\n");
    assert_eq!(w.files[0].assets, [("logo.svg".to_string(), LOGO.to_vec()), ("shop-logo.svg".to_string(), other)]);
}

#[tokio::test]
async fn code_that_uses_an_older_version_is_in_no_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut envs = environments(dir.path()).await;
    let shop = "type Row = { cents: Int }\n\nfn sum(ns: List<Int>): Int { List.fold(ns, 0, fn(a, b) => a + b) }\n\n";
    let uses = "fn total(rows: List<Row>): Int { sum(List.map(rows, fn(r) => r.cents)) }\n\nfn cents(r: Row): Int { r.cents }\n\nfn zero(): Int { 0 }";
    envs.cb.edit("main", &edit(&format!("{shop}{uses}"))).await.unwrap();
    let r = envs.cb.edit("main", &edit("fn sum(ns: List<Int>, start: Int): Int { List.fold(ns, start, fn(a, b) => a + b) }")).await.unwrap();
    assert_eq!(r.todos.len(), 1);
    let r = envs.cb.edit("main", &edit("type Row = { price: Int }")).await.unwrap();

    let w = whole(&mut envs, "main", "shop").await.unwrap();
    let old = |names: &[&str]| names.iter().map(|n| n.to_string()).collect::<Vec<_>>();
    assert_eq!(w.behind, [("cents".to_string(), old(&["Row"])), ("total".to_string(), old(&["sum", "Row"]))]);
    assert_eq!(w.files[0].names, ["Row", "sum", "zero"]);
    // What the files say is on the branch already.
    assert_eq!(envs.cb.edit("main", &edit(&w.files[0].text)).await.unwrap().result, r.result);
}
