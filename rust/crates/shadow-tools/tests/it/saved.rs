//! Whole files that several people save to one branch: what others changed stays, what both
//! changed is refused, and a pull brings it into the file.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::error::ShadowError;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_store::{MemoryStore, ObjectStore};
use shadow_tools::saved::{Became, Bring, Change, Draft, Edit, File, Notes, Options, Outcome, Pull, Pulling, Replace, draft, pull, save};
use std::path::PathBuf;
use std::sync::Arc;

pub const FILE: &str = r#"/// Greets.
pub fn hello(name: Text): Text { "Hello, ${name}!" }

fn greets(names: List<Text>): List<Text> { List.map(names, hello) }

fn home(): Text { hello("you") }

fn old(): Int { 1 }
"#;

pub struct World {
    pub envs: Environments,
    dir: tempfile::TempDir,
}

/// A folder that somebody saves files from.
pub struct Folder {
    pub who: String,
    pub notes: Notes,
    at: PathBuf,
}

impl Folder {
    /// These files are in it.
    pub fn write(&self, files: &[File<'_>]) {
        for f in files {
            let at = self.at.join(f.path);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(at, f.text).unwrap();
        }
    }

    pub fn remove(&self, path: &str) {
        std::fs::remove_file(self.at.join(path)).unwrap();
    }
}

pub async fn world() -> World {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    World { envs: Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default()), dir }
}

pub type Tried<T> = Result<T, Box<ShadowError>>;

impl World {
    pub fn folder(&self, who: &str) -> Folder {
        let at = self.dir.path().join(who);
        std::fs::create_dir_all(at.join(".shadow")).unwrap();
        Folder { who: format!("human:{who}"), notes: Notes::new(&at.join(".shadow"), ""), at }
    }

    pub async fn try_save(&mut self, from: &Folder, path: &str, text: &str, more: Options<'_>) -> Tried<Outcome> {
        let assets = [("logo.svg".to_string(), text.split("<!--").nth(1).unwrap_or_default().as_bytes().to_vec())];
        let assets = if text.contains("asset ") { &assets[..] } else { &[] };
        let file = File { path, label: path, text, assets, guide: path.strip_suffix(".md") };
        from.write(&[file]);
        let o = Options { author: &from.who, ..more };
        save(&mut self.envs, &from.notes, &[file], &o).await
    }

    pub async fn save(&mut self, from: &Folder, path: &str, text: &str) -> Outcome {
        self.try_save(from, path, text, to("main")).await.unwrap()
    }

    pub async fn refused(&mut self, from: &Folder, path: &str, text: &str) -> Box<ShadowError> {
        self.try_save(from, path, text, to("main")).await.err().unwrap_or_else(|| panic!("{path} was saved"))
    }

    /// What these files get of main. Nothing is noted yet.
    pub async fn pulled(&mut self, from: &Folder, files: &[File<'_>], bring: Bring) -> Pull {
        pull(&mut self.envs, &from.notes, files, &Pulling { branch: "main", from: None, me: &from.who, bring, mark: None }).await.unwrap()
    }

    pub async fn pull(&mut self, from: &Folder, path: &str, text: &str) -> (String, Vec<Change>, Vec<Change>) {
        let files = [File { path, label: path, text, assets: &[], guide: path.strip_suffix(".md") }];
        let first = self.pulled(from, &files, Bring::Changes).await.files.remove(0);
        // Once more, to note it: what a pull says is the same until its file is written.
        let again = self.pulled(from, &files, Bring::Changes).await;
        assert_eq!(again.files[0].text, first.text);
        again.keep(&from.notes, &[path], "main");
        (first.text.unwrap_or_else(|| text.into()), first.took, first.both)
    }

    async fn draft(&mut self, from: &Folder, path: &str, text: &str) -> Draft {
        let file = File { path, label: path, text, assets: &[], guide: None };
        draft(&mut self.envs, &from.notes, file, "main", &from.who).await.unwrap()
    }

    /// The source of a name on main, None if it isn't there.
    pub async fn source(&mut self, name: &str) -> Option<String> {
        let cb = &mut self.envs.cb;
        let main = cb.ns_hash_of("main").await.unwrap();
        let ns = cb.get_ns(&main).await.unwrap();
        let map = cb.doc_map("main").await.unwrap();
        cb.load_ns(&ns).await.unwrap();
        let hash = ns.get(name)?;
        let text = cb.written(&cb.naming(&ns), name, hash, &[]).unwrap();
        let (docs, members) = cb.doc_source(&ns, &map, name).await.unwrap().unwrap_or_default();
        Some(shadow_docs::with_docs(&text, &docs, &members))
    }

    pub async fn has(&mut self, name: &str, what: &str) -> bool {
        self.source(name).await.is_some_and(|s| s.contains(what))
    }

    pub async fn edit(&mut self, who: &str, req: EditRequest) {
        self.envs.cb.edit("main", &EditRequest { author: who.into(), ..req }).await.unwrap();
    }
}

pub fn to(branch: &str) -> Options<'_> {
    Options { branch, here: "main", base: None, author: "", intent: "", lints: Default::default(), replace: Replace::Nothing, all: false }
}

pub fn names(changes: &[Change]) -> Vec<&str> {
    changes.iter().map(|c| c.name.as_str()).collect()
}

pub fn conflicts(e: &ShadowError) -> Vec<&str> {
    e.detail["conflicts"].as_array().unwrap().iter().map(|c| c["name"].as_str().unwrap()).collect()
}

#[tokio::test]
async fn a_save_leaves_what_others_changed_since() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    let hers = FILE.replace("Hello", "Hi").replace("\nfn old(): Int { 1 }\n", "");
    w.save(&ada, "app.shd", FILE).await;
    w.save(&ada, "app.shd", &hers).await;
    w.edit("human:ada", EditRequest { deletes: vec!["old".into()], intent: "Remove old".into(), ..Default::default() }).await;

    // morgan's file is from before that, and has a change of its own.
    let mine = FILE.replace(r#"hello("you")"#, r#"hello("all of you")"#);
    let done = w.save(&morgan, "app.shd", &mine).await;
    assert_eq!(names(&done.left), ["hello", "old"]);
    assert_eq!((&done.left[0].became, &done.left[1].became), (&Became::Changed, &Became::Deleted));
    assert_eq!(done.left[1].by.as_ref().map(|(who, what, _)| (who.as_str(), what.as_str())), Some(("human:ada", "Remove old")));
    assert!(w.has("hello", "Hi, ").await && w.has("home", "all of you").await && w.source("old").await.is_none());

    // It is said again as long as the file doesn't have it, and then there is nothing to save.
    let again = w.save(&morgan, "app.shd", &mine).await;
    assert!(again.edit.noop && names(&again.left) == ["hello", "old"]);

    let (text, took, both) = w.pull(&morgan, "app.shd", &mine).await;
    assert_eq!((names(&took), both.len()), (vec!["hello", "old"], 0));
    assert!(text.starts_with("/// Greets.\npub fn hello(name: Text): Text {\n  \"Hi, ${name}!\"\n}\n\nfn greets("), "{text}");
    assert!(text.ends_with("fn home(): Text { hello(\"all of you\") }\n"), "{text}");
    let after = w.save(&morgan, "app.shd", &text).await;
    assert!(after.edit.noop && after.left.is_empty());
}

#[tokio::test]
async fn docs_are_not_read_again_by_saving_the_file_they_are_in() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", FILE).await;
    let louder = "pub fn hello(name: Text): Text { \"Hello, ${name}!!\" }";
    w.edit("human:ada", EditRequest { source: Some(louder.into()), ..Default::default() }).await;
    async fn old_docs(w: &mut World) -> bool {
        let cb = &mut w.envs.cb;
        let main = cb.ns_hash_of("main").await.unwrap();
        let hash = cb.get_ns(&main).await.unwrap().get("hello").cloned();
        cb.doc_map("main").await.unwrap().names["hello"].for_ != hash
    }
    let (text, took, _) = w.pull(&morgan, "app.shd", FILE).await;
    assert!(names(&took) == ["hello"] && text.contains("!!") && old_docs(&mut w).await);

    // Nobody has looked at `hello` yet, whatever else changes in the file.
    let same = w.save(&morgan, "app.shd", &text).await;
    assert!(same.edit.noop && same.edit.docs.is_empty() && same.left.is_empty(), "{:?}", same.edit.docs);
    let text = text.replace("hello(\"you\")", "hello(\"all\")");
    assert_eq!(w.save(&morgan, "app.shd", &text).await.edit.docs, [""; 0]);
    assert!(w.has("home", "all").await && old_docs(&mut w).await);

    // Who has says so, or changes it.
    let read = Options { replace: Replace::These(vec!["hello".into()]), ..to("main") };
    assert_eq!(w.try_save(&morgan, "app.shd", &text, read).await.unwrap().edit.docs, ["hello"]);
    assert!(!old_docs(&mut w).await);
}

#[tokio::test]
async fn what_both_changed_is_refused_until_the_file_has_both() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&ada, "app.shd", FILE).await;
    let hers = FILE.replace("Hello", "Hi").replace("Int { 1 }", "Int { 2 }");
    w.save(&ada, "app.shd", &hers).await;

    let mine = FILE.replace("Hello, ${name}!", "Hello, dear ${name}").replace(r#"hello("you")"#, r#"hello("all")"#);
    let e = w.refused(&morgan, "app.shd", &mine).await;
    assert_eq!((e.code.as_str(), e.text.as_str(), conflicts(&e)), ("stale", "`hello` was changed here and on main", vec!["hello"]));
    assert_eq!(e.span.map(|s| (s.start.line, s.start.col)), Some((2, 8)));
    assert!(e.notes[0].starts_with("on main: \"") && e.notes[0].contains("by ada, just now"), "{:?}", e.notes);
    assert!(e.notes[1].contains("      /// Greets.\n      pub fn hello(name: Text): Text {\n        \"Hi, ${name}!\"\n      }"), "{:?}", e.notes);
    // Nothing of it was saved.
    assert!(w.has("hello", "Hi, ").await && !w.has("home", "all").await);

    let both = Options { replace: Replace::Both, ..to("main") };
    let done = w.try_save(&morgan, "app.shd", &mine, both).await.unwrap();
    assert_eq!(names(&done.left), ["old"], "only what both changed is replaced");
    assert!(w.has("hello", "Hello, dear").await && w.has("home", "all").await && w.has("old", "2").await);

    // Names are saved as the file says, whoever changed them.
    let this = Options { replace: Replace::These(vec!["old".into()]), ..to("main") };
    assert!(w.try_save(&morgan, "app.shd", &mine, this).await.unwrap().left.is_empty());
    assert!(w.has("old", "1").await);

    // Several at once are all named.
    let (hers, ..) = w.pull(&ada, "app.shd", &hers).await;
    w.save(&ada, "app.shd", &hers.replace("Hello, dear", "Hey").replace("  1\n", "  3\n")).await;
    let e = w.refused(&morgan, "app.shd", &mine.replace("dear", "dearest").replace("Int { 1 }", "Int { 4 }")).await;
    assert_eq!((e.text.as_str(), conflicts(&e)), ("2 definitions were changed here and on main, so nothing was saved", vec!["hello", "old"]));
    assert_eq!(e.detail["errors"].as_array().map(Vec::len), Some(2));
}

#[tokio::test]
async fn an_old_copy_in_a_folder_that_never_saved_it_is_refused() {
    let mut w = world().await;
    let (morgan, ada, kim) = (w.folder("morgan"), w.folder("ada"), w.folder("kim"));
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&morgan, "app.shd", &FILE.replace("Hello", "Hi")).await;

    // Written in another way, it is still what main had before.
    let copy = FILE.replace("names: List<Text>", " names : List< Text >") + "\nfn new(): Int { 5 }\n";
    let e = w.refused(&ada, "app.shd", &copy).await;
    assert_eq!((e.text.as_str(), conflicts(&e)), ("app.shd is older than main, so nothing was saved", vec!["hello"]));
    assert!(e.detail["conflicts"][0]["expected"].is_string() && w.source("new").await.is_none());
    let (text, took, _) = w.pull(&ada, "app.shd", &copy).await;
    assert_eq!(names(&took), ["hello"]);
    assert!(!w.save(&ada, "app.shd", &text).await.edit.noop && w.has("hello", "Hi, ").await && w.has("new", "5").await);

    // Going back on purpose, as after a revert in git.
    let back = Options { replace: Replace::Both, ..to("main") };
    assert!(w.try_save(&kim, "app.shd", FILE, back).await.unwrap().replaced.is_empty());
    assert!(w.has("hello", "Hello, ").await);
}

#[tokio::test]
async fn a_copy_with_its_lines_broken_elsewhere_is_still_a_copy() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    // Too long for a line, so what the branch has prints with a line and a comma for each.
    let all = |first: &str| {
        let others = "hello(\"everyone else in the house\"), hello(\"everyone in the garden\"), hello(\"the moon\")";
        format!("{FILE}\nfn all(): List<Text> {{ [hello(\"{first}\"), {others}] }}\n")
    };
    w.save(&morgan, "app.shd", &all("you")).await;
    assert!(w.has("all", "[\n    hello(\"you\"),\n").await, "{:?}", w.source("all").await);
    w.save(&morgan, "app.shd", &all("Kim")).await;
    let broken = all("you").replace("[hello", "[\n  hello").replace("hello(\"the moon\")", "hello(\"the moon\"),\n");
    for copy in [all("you"), broken] {
        let e = w.refused(&ada, "app.shd", &copy).await;
        assert_eq!((e.text.as_str(), conflicts(&e)), ("app.shd is older than main, so nothing was saved", vec!["all"]), "{copy}");
    }
}

#[tokio::test]
async fn a_changed_copy_says_whose_change_it_replaces_unless_that_was_seen() {
    let mut w = world().await;
    let (morgan, ada, kim) = (w.folder("morgan"), w.folder("ada"), w.folder("kim"));
    w.save(&morgan, "app.shd", FILE).await;
    // Of the same change as the rest of the file, so ada has seen it.
    let done = w.save(&ada, "app.shd", &FILE.replace("Hello", "Hi")).await;
    assert!(done.replaced.is_empty() && done.left.is_empty());
    // kim's is not what any version had, and it is not known whether kim saw ada's.
    let done = w.save(&kim, "app.shd", &FILE.replace("Hello", "Hey")).await;
    assert_eq!(names(&done.replaced), ["hello"]);
    // From then on it is known what kim started from.
    w.edit("human:ada", EditRequest { source: Some("fn hello(name: Text): Text { \"Howdy, ${name}!\" }".into()), ..Default::default() }).await;
    let e = w.refused(&kim, "app.shd", &FILE.replace("Hello", "Heya")).await;
    assert_eq!(conflicts(&e), ["hello"]);
}

const PARTS: &str = "fn waiting(names: List<Text>): Text { Text.join(names, \", \") }\n";

const PAGE: &str = r#"type View = { open: List<Text> }

fn body(v: View): Text { waiting(v.open) }

fn page(): Text { body(View { open: ["one"] }) }
"#;

#[tokio::test]
async fn a_file_brings_what_stayed_on_an_older_version_to_the_one_of_now() {
    let mut w = world().await;
    let ada = w.folder("ada");
    w.save(&ada, "parts.shd", PARTS).await;
    w.save(&ada, "page.shd", PAGE).await;
    let done = w.save(&ada, "parts.shd", "fn waiting(n: Int): Text { Int.toText(n) }\n").await;
    assert_eq!(done.edit.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["body"]);

    // `body` reads as before. Nobody changed it, so it isn't newer on main.
    let page = PAGE.replace("open: List<Text>", "open: Int").replace(r#"["one"]"#, "1");
    let tried = w.draft(&ada, "page.shd", &page).await;
    assert!(tried.news && tried.left.is_empty());
    let done = w.save(&ada, "page.shd", &page).await;
    assert!(done.left.is_empty() && done.edit.todos.is_empty());
    assert!(w.has("body", "waiting(v.open)").await && w.has("page", "open: 1").await);
}

#[tokio::test]
async fn what_stayed_on_an_older_version_goes_on_so_where_it_does_not_fit() {
    let mut w = world().await;
    let (ada, kim) = (w.folder("ada"), w.folder("kim"));
    w.save(&ada, "parts.shd", PARTS).await;
    w.save(&ada, "page.shd", PAGE).await;
    w.save(&ada, "parts.shd", "fn waiting(n: Int): Text { Int.toText(n) }\n").await;
    let left = |done: &Outcome| done.edit.todos.iter().map(|t| (t.name.clone(), t.error.clone())).collect::<Vec<_>>();
    let body = [("body".to_string(), "mismatched types, expected `Int`, found `List<Text>` (line 3, col 34)".to_string())];

    // Something else in the file changed, also in a folder that never saved it. And nothing did.
    for (who, word) in [(&ada, "two"), (&kim, "three"), (&kim, "three")] {
        let done = w.save(who, "page.shd", &PAGE.replace("one", word)).await;
        assert_eq!(left(&done), body);
        assert!(done.left.is_empty() && w.has("body", "#").await && w.has("page", word).await);
    }
    // What has to be changed is what doesn't fit, also where that is seen only elsewhere.
    let e = w.refused(&kim, "page.shd", &PAGE.replace("List<Text>", "Option<Text>").replace("[\"one\"]", "None")).await;
    assert!(e.text.contains("- body: ") && !e.text.contains("- page: "), "{}", e.text);
    let e = w.refused(&kim, "page.shd", &PAGE.replace("waiting(v.open)", "waiting(v.open) ++ \".\"")).await;
    assert!(e.text.contains("- body: mismatched types: expected `Int`, found `List<Text>`"), "{}", e.text);
    let page = PAGE.replace("waiting(v.open)", "waiting(List.length(v.open))");
    assert!(left(&w.save(&kim, "page.shd", &page).await).is_empty());
}

#[tokio::test]
async fn a_pull_leaves_what_no_file_can_say() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    for who in [&morgan, &ada] {
        w.save(who, "parts.shd", PARTS).await;
        w.save(who, "page.shd", PAGE).await;
    }
    w.save(&ada, "page.shd", &PAGE.replace("waiting(v.open)", "\"Open: \" ++ waiting(v.open)")).await;
    w.save(&ada, "parts.shd", "fn waiting(n: Int): Text { Int.toText(n) }\n").await;
    assert!(w.has("body", "\"Open: \" ++ #").await);

    let (text, took, both) = w.pull(&morgan, "page.shd", PAGE).await;
    assert_eq!((text.as_str(), names(&took), names(&both)), (PAGE, vec![], vec!["body"]));
    assert_eq!(both[0].became, Became::Behind(vec!["waiting".into()]));
    assert_eq!(both[0].both("main"), "`body` is newer on main, where it still uses an older waiting");
    // It stays newer there.
    let done = w.save(&morgan, "page.shd", &PAGE.replace("one", "two")).await;
    assert_eq!(names(&done.left), ["body"]);
    assert!(w.has("body", "\"Open: \" ++ #").await && w.has("page", "two").await);
}

#[tokio::test]
async fn a_renamed_definition_does_not_come_back_under_its_old_name() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", FILE).await;
    w.edit("human:ada", EditRequest { renames: vec![("hello".into(), "greet".into())], ..Default::default() }).await;
    let done = w.save(&morgan, "app.shd", &FILE.replace("Int { 1 }", "Int { 2 }")).await;
    assert_eq!(done.left[0].became, Became::Renamed("greet".into()));
    assert!(w.source("hello").await.is_none() && w.has("old", "2").await && w.has("home", "greet(").await);

    // Changed here as well: refused under the old name, saved under the new one.
    let mine = FILE.replace("Hello", "Hi").replace("Int { 1 }", "Int { 2 }");
    let e = w.refused(&morgan, "app.shd", &mine).await;
    assert_eq!(e.text, "`hello` was changed here, and is called `greet` on main now");
    let done = w.save(&morgan, "app.shd", &mine.replace("hello", "greet")).await;
    assert!(done.left.is_empty() && done.gone.is_empty() && w.has("greet", "Hi, ").await);

    // A copy from before it, in a folder that never saved it: with what uses it, which nobody
    // changed.
    let ada = w.folder("ada");
    let e = w.refused(&ada, "app.shd", FILE).await;
    assert_eq!(conflicts(&e), ["hello", "greets", "home", "old"]);
    let (text, took, both) = w.pull(&ada, "app.shd", FILE).await;
    assert_eq!((names(&took), both.len()), (vec!["hello", "greets", "home", "old"], 0));
    assert_eq!((&took[0].became, took[1].by.is_none()), (&Became::Renamed("greet".into()), true));
    assert!(text.contains("pub fn greet(name: Text)") && !text.contains("hello"), "{text}");
    assert!(w.save(&ada, "app.shd", &text).await.edit.noop);
}

#[tokio::test]
async fn a_name_that_was_given_away_can_be_declared_again() {
    // How a table gets rows of another shape: the type they have keeps it under another name.
    let get = "fn get(code: Text): Option<Link> / {Db} { Table.get(links, code) }\n";
    let v1 = format!("type Link = {{ url: Text }}\n\ntable links: Table<Text, Link>\n\n{get}");
    let up = "fn linkUp(l: LinkV1): Link { Link { url: l.url, hits: 0 } }\n\nfn linkDown(l: Link): LinkV1 { LinkV1 { url: l.url } }\n";
    let row = "type Link = { url: Text, hits: Int }\n";
    let v2 = format!("{row}\n{up}\ntable links: Table<Text, Link> {{ from LinkV1 up linkUp down linkDown }}\n\n{get}");
    for path in ["app.shd", "v2.shd"] {
        let mut w = world().await;
        let morgan = w.folder("morgan");
        w.save(&morgan, "app.shd", &v1).await;
        w.edit("human:ada", EditRequest { renames: vec![("Link".into(), "LinkV1".into())], ..Default::default() }).await;
        // A file that doesn't name it as it is called now may be from before.
        let without = v2.replace(up, "").replace(" { from LinkV1 up linkUp down linkDown }", "");
        let e = w.refused(&morgan, path, &without).await;
        assert_eq!(e.text, "`Link` was changed here, and is called `LinkV1` on main now");
        assert!(e.help[0].message.ends_with(&format!("or declare another `Link` with `shadow save {path} --replace`")), "{:?}", e.help);
        // What only names it goes along, though it reads as before.
        let (text, replace) = if path == "app.shd" { (&v2, Replace::Nothing) } else { (&without, Replace::Both) };
        let done = w.try_save(&morgan, path, text, Options { replace, ..to("main") }).await.unwrap();
        assert!(done.left.is_empty() && w.has("Link", "hits").await && !w.has("LinkV1", "hits").await && w.has("get", "Option<Link>").await);
        assert_eq!(w.has("links", "from LinkV1").await, path == "app.shd");
    }
    // Also where the file says both.
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", &v1).await;
    w.edit("human:ada", EditRequest { renames: vec![("Link".into(), "LinkV1".into())], ..Default::default() }).await;
    w.save(&morgan, "app.shd", &format!("type LinkV1 = {{ url: Text }}\n\n{v2}")).await;
    assert!(w.has("Link", "hits").await && !w.has("LinkV1", "hits").await && w.has("links", "from LinkV1").await);
}

#[tokio::test]
async fn a_file_that_uses_a_renamed_definition_follows() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    let page = "fn page(): Text { hello(\"page\") }\n";
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&morgan, "page.shd", page).await;
    w.edit("human:ada", EditRequest { renames: vec![("hello".into(), "greet".into())], ..Default::default() }).await;
    for who in [&morgan, &ada] {
        let (text, took, _) = w.pull(who, "page.shd", page).await;
        assert_eq!((names(&took), text.as_str()), (vec!["page"], "fn page(): Text {\n  greet(\"page\")\n}\n"));
    }
    // Without its new name, it can't be saved.
    let kim = w.folder("kim");
    let e = w.refused(&kim, "page.shd", page).await;
    assert_eq!((e.text.as_str(), e.help.len()), ("page.shd is older than main, so nothing was saved", 1), "{:?}", e.help);
}

#[tokio::test]
async fn a_name_that_somebody_gave_to_another_definition_means_that_one() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", FILE).await;
    w.edit("human:ada", EditRequest { renames: vec![("hello".into(), "greet".into())], ..Default::default() }).await;
    let another = "fn hello(): Text {\n  \"Hello\"\n}";
    w.edit("human:ada", EditRequest { source: Some(another.into()), ..Default::default() }).await;
    // What used it goes by its new name now, though all names that the file says are still there.
    let (text, took, both) = w.pull(&morgan, "app.shd", FILE).await;
    assert_eq!((names(&took), both.len()), (vec!["hello", "greets", "home"], 0));
    assert!(text.starts_with(another) && text.contains("List.map(names, greet)") && text.contains("greet(\"you\")"), "{text}");
    assert!(w.save(&morgan, "app.shd", &text).await.edit.noop);
}

/// A merge says of it that it is gone, and that there is another.
#[tokio::test]
async fn one_that_a_merge_renamed_stays_where_it_is() {
    const APP: &str = "fn hello(name: Text): Text {
  // By their first name.
  \"Hello, ${name}!\"
}

fn home(): Text {
  hello(\"you\")
}
";
    async fn pull_new(w: &mut World, from: &Folder, text: &str) -> (Option<String>, Vec<Became>) {
        let file = File { path: "app.shd", label: "app.shd", text, assets: &[], guide: None };
        let pull = w.pulled(from, &[file], Bring::New).await;
        let news = pull.files[0].took.iter().chain(&pull.files[0].new).filter(|c| c.by.is_some()).map(|c| c.became.clone()).collect();
        let text = pull.files[0].text.clone();
        pull.keep(&from.notes, &["app.shd"], "main");
        (text, news)
    }
    async fn rename(w: &mut World, branch: &str, from: &str, to: &str) {
        w.envs.cb.fork("main", branch).await.unwrap();
        let rename = EditRequest { author: "human:ada".into(), renames: vec![(from.into(), to.into())], ..Default::default() };
        w.envs.cb.edit(branch, &rename).await.unwrap();
        w.envs.cb.merge(branch, "main", "human:ada").await.unwrap();
    }
    let mut w = world().await;
    let (morgan, ada, kim, lee) = (w.folder("morgan"), w.folder("ada"), w.folder("kim"), w.folder("lee"));
    for who in [&morgan, &ada, &kim, &lee] {
        w.save(who, "app.shd", APP).await;
        assert_eq!(pull_new(&mut w, who, APP).await, (None, vec![]));
    }
    let greet = "fn greet(name: Text): Text {\n  \"Hello, ${name}!\"\n}\n";
    w.save(&kim, "more.shd", greet).await;
    w.edit("human:kim", EditRequest { deletes: vec!["greet".into()], ..Default::default() }).await;
    rename(&mut w, "warm", "hello", "greet").await;
    // One that only has the same code is new.
    w.edit("human:ada", EditRequest { source: Some(greet.replace("greet", "salute")), ..Default::default() }).await;

    let (text, news) = pull_new(&mut w, &morgan, APP).await;
    let text = text.unwrap();
    assert_eq!(text, APP.replace("hello(", "greet(") + "\n" + &greet.replace("greet", "salute"));
    assert_eq!(news, [Became::Renamed("greet".into()), Became::New]);
    assert!(w.save(&morgan, "app.shd", &text).await.edit.noop);

    // What somebody changed meanwhile goes on under that name too.
    let e = w.refused(&ada, "app.shd", &APP.replace("Hello", "Hi")).await;
    assert_eq!(e.text, "`hello` was changed here, and is called `greet` on main now");

    // It isn't there twice where another file has it already.
    let (text, took, _) = w.pull(&kim, "app.shd", APP).await;
    assert_eq!((took[0].name.as_str(), &took[0].became), ("hello", &Became::Deleted));
    assert_eq!(text, "fn home(): Text {\n  greet(\"you\")\n}\n");

    // It may have got one more name since, and other code.
    rename(&mut w, "warmer", "greet", "welcome").await;
    w.edit("human:ada", EditRequest { source: Some(greet.replace("greet", "welcome").replace("Hello", "Welcome")), ..Default::default() }).await;
    let (text, took, _) = w.pull(&lee, "app.shd", APP).await;
    assert_eq!(took[0].became, Became::Renamed("welcome".into()));
    assert_eq!(text, APP.replace("hello(", "welcome(").replace("Hello", "Welcome"));
}

#[tokio::test]
async fn a_change_to_one_that_got_another_name_makes_no_second_one() {
    let app = "fn hello(): Text {\n  \"Hello\"\n}\n\nfn home(): Text {\n  hello()\n}\n\nfn page(): Text {\n  \"page\"\n}\n";
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", app).await;
    w.save(&ada, "app.shd", app).await;
    w.edit("human:ada", EditRequest { renames: vec![("hello".into(), "greet".into())], ..Default::default() }).await;

    // The pull only leaves it as it is, and what calls it says the new name.
    let mine = app.replace("\"Hello\"", "\"Hi\"");
    let (text, _, both) = w.pull(&morgan, "app.shd", &mine).await;
    assert_eq!((names(&both), &text), (vec!["hello"], &mine.replace("  hello()", "  greet()")));
    for text in [text.replace("\"page\"", "greet()"), text] {
        let e = w.refused(&morgan, "app.shd", &text).await;
        assert_eq!(e.text, "`hello` was changed here, and is called `greet` on main now");
    }

    // What isn't saved yet says the new name as well, once the file has it.
    let mine = app.replace("\"page\"", "hello()");
    let (text, ..) = w.pull(&ada, "app.shd", &mine).await;
    assert_eq!(text, mine.replace("hello", "greet"));
    w.save(&ada, "app.shd", &text).await;
    assert!(w.has("page", "greet()").await);
}

#[tokio::test]
async fn a_new_definition_does_not_replace_another_of_that_name() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&ada, "tax.shd", "fn sum(n: Int): Int { n * 2 }\n").await;
    let e = w.refused(&morgan, "app.shd", &(FILE.to_string() + "\nfn sum(n: Int): Int { n + 1 }\n")).await;
    assert_eq!(e.text, "main has another `sum`");
    // The same one is no other.
    w.save(&morgan, "app.shd", &(FILE.to_string() + "\nfn sum(n: Int): Int {\n  n * 2\n}\n")).await;
}

#[tokio::test]
async fn work_on_a_branch_goes_on_after_a_merge() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.envs.cb.fork("main", "warm").await.unwrap();
    let mine = FILE.replace("Hello", "Dear");
    w.try_save(&morgan, "app.shd", &mine, to("warm")).await.unwrap();
    w.envs.cb.merge("warm", "main", "human:ada").await.unwrap();
    // Nobody but morgan changed it, so what the file has is no older than main.
    assert!(w.save(&morgan, "app.shd", &mine).await.edit.noop);
    let done = w.save(&morgan, "app.shd", &mine.replace("Dear", "Dearest")).await;
    assert!(done.left.is_empty() && done.replaced.is_empty() && w.has("hello", "Dearest").await);

    // What somebody else did after a merge is not taken back by the branch's file either.
    w.envs.cb.fork("main", "cold").await.unwrap();
    let mine = mine.replace("Dear", "Coldest");
    w.try_save(&morgan, "app.shd", &mine, to("cold")).await.unwrap();
    w.envs.cb.merge("cold", "main", "human:ada").await.unwrap();
    w.edit("human:ada", EditRequest { source: Some("fn hello(name: Text): Text { \"Hi, ${name}!\" }".into()), ..Default::default() }).await;
    assert_eq!(names(&w.save(&morgan, "app.shd", &mine).await.left), ["hello"]);
    let e = w.refused(&morgan, "app.shd", &mine.replace("Coldest", "Colder")).await;
    assert_eq!(conflicts(&e), ["hello"]);
    drop(ada);
}

#[tokio::test]
async fn a_definition_may_move_to_another_file() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    let (rest, old) = FILE.split_once("\nfn old()").unwrap();
    let old = format!("fn old(){old}");
    // Moved and changed at once: it is known where it comes from.
    assert!(w.save(&morgan, "old.shd", &old.replace('1', "7")).await.replaced.is_empty());
    assert!(w.save(&morgan, "app.shd", rest).await.gone.is_empty() && w.has("old", "7").await);
    // Taken out for good, it is named once, and stays on main.
    let done = w.save(&morgan, "app.shd", &rest.replace("\nfn home(): Text { hello(\"you\") }\n", "")).await;
    assert_eq!(done.gone, [(0, vec!["home".to_string()])]);
    let done = w.save(&morgan, "app.shd", &rest.replace("\nfn home(): Text { hello(\"you\") }\n", "\n")).await;
    assert!(done.gone.is_empty() && w.source("home").await.is_some());
    // Back in the file, after ada changed it: that is known too.
    w.edit("human:ada", EditRequest { source: Some("fn home(): Text { hello(\"ada\") }".into()), ..Default::default() }).await;
    assert_eq!(names(&w.save(&morgan, "app.shd", rest).await.left), ["home"]);
    drop(ada);
}

#[tokio::test]
async fn one_definition_may_be_changed_from_a_new_file_each_time() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", FILE).await;
    for n in 1..9 {
        let done = w.save(&morgan, &format!("fix{n}.shd"), &format!("fn old(): Int {{ {n}0 }}\n")).await;
        assert!(!done.edit.noop && done.left.is_empty() && done.replaced.is_empty(), "fix{n}.shd");
    }
    // A file that has it from before is no base for others, whenever it was saved.
    let done = w.save(&morgan, "app.shd", &format!("{FILE}\nfn new(): Int {{ 5 }}\n")).await;
    assert_eq!((names(&done.left), w.has("old", "80").await), (vec!["old"], true));
    w.save(&morgan, "fix9.shd", "fn old(): Int { 90 }\n").await;
    // Whoever saves one of them again doesn't undo the later ones, but on purpose.
    let done = w.save(&morgan, "fix1.shd", "fn old(): Int { 10 }\n").await;
    assert_eq!((names(&done.left), done.back.as_deref()), (vec!["old"], Some("shadow save fix1.shd --replace=old")));
    let e = w.refused(&morgan, "app.shd", &FILE.replace("hello(\"you\")", "hello(1)")).await;
    assert!(e.help.iter().any(|h| h.message == "`shadow save app.shd --replace=old` goes back to what the file has"), "{:?}", e.help);
    let these = Options { replace: Replace::These(vec!["old".into()]), ..to("main") };
    w.try_save(&morgan, "fix1.shd", "fn old(): Int { 10 }\n", these).await.unwrap();
    assert!(w.has("old", "10").await);

    // What somebody else changed since is in the way of the next one.
    w.edit("human:ada", EditRequest { source: Some("fn old(): Int { 11 }".into()), ..Default::default() }).await;
    let e = w.refused(&morgan, "fix10.shd", "fn old(): Int { 100 }\n").await;
    assert_eq!(conflicts(&e), ["old"]);
    let done = w.save(&morgan, "fix1.shd", "fn old(): Int { 10 }\n").await;
    assert_eq!((names(&done.left), done.back), (vec!["old"], None), "undoing hers is no advice");
    let both = Options { replace: Replace::Both, ..to("main") };
    let done = w.try_save(&morgan, "fix1.shd", "fn old(): Int { 10 }\n", both).await.unwrap();
    assert!(done.back.is_some(), "it was asked for");
}

#[tokio::test]
async fn a_base_says_which_version_a_file_is_from() {
    let mut w = world().await;
    let (morgan, claude) = (w.folder("morgan"), w.folder("claude"));
    w.save(&morgan, "app.shd", FILE).await;
    let base = w.envs.cb.ns_hash_of("main").await.unwrap();
    w.save(&morgan, "app.shd", &FILE.replace("Hello", "Hi").replace("Int { 1 }", "Int { 2 }")).await;
    let from = |replace: Replace| Options { base: Some(&base), replace, ..to("main") };
    let mine = FILE.replace("Hello", "Hey");
    let e = w.try_save(&claude, "part.shd", &mine, from(Replace::Nothing)).await.err().unwrap();
    assert_eq!(conflicts(&e), ["hello"]);
    // What reads as it did then is not a change.
    let done = w.try_save(&claude, "part.shd", &FILE.replace("\"you\"", "\"all\""), from(Replace::Nothing)).await.unwrap();
    assert_eq!(names(&done.left), ["hello", "old"]);
    assert!(w.has("hello", "Hi, ").await && w.has("home", "all").await);
    assert!(w.try_save(&claude, "part.shd", &mine, from(Replace::These(vec!["hello".into()]))).await.is_ok() && w.has("hello", "Hey, ").await);
}

#[tokio::test]
async fn docs_pages_and_guides_are_compared_too() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    let file = FILE.to_string() + "\n/// About greetings.\ndoc greetings\n";
    w.save(&morgan, "app.shd", &file).await;
    w.save(&morgan, "intro.md", "# Hello\n").await;
    for (path, text) in [("app.shd", &file), ("intro.md", &"# Hello\n".to_string())] {
        w.save(&ada, path, text).await;
    }
    w.save(&ada, "app.shd", &file.replace("Greets.", "Greets somebody.").replace("About greetings", "All about greetings")).await;
    w.save(&ada, "intro.md", "# Hello there\n").await;

    let done = w.save(&morgan, "app.shd", &file.replace("Int { 1 }", "Int { 2 }")).await;
    assert_eq!((names(&done.left), done.left[0].docs_only), (vec!["hello", "doc greetings"], true));
    assert!(w.has("hello", "Greets somebody.").await);
    let done = w.save(&morgan, "intro.md", "# Hello\n").await;
    assert_eq!(names(&done.left), ["guide intro"]);
    let e = w.refused(&morgan, "intro.md", "# Hello, all\n").await;
    assert_eq!(e.text, "`intro.md` was changed here and on main");

    let (text, ..) = w.pull(&morgan, "app.shd", &file).await;
    assert!(text.starts_with("/// Greets somebody.\npub fn hello(") && text.ends_with("\n/// All about greetings.\ndoc greetings\n"), "{text}");
    assert_eq!(w.pull(&morgan, "intro.md", "# Hello\n").await.0, "# Hello there\n");
    assert!(w.save(&morgan, "app.shd", &text).await.left.is_empty());
}

#[tokio::test]
async fn a_pull_writes_a_file_as_it_is_written() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    let file = "use std.List.sortBy\n\ntype Price = { cents: Int }\n\nimpl ToText<Price> { fn toText(p: Price): Text { \"${p.cents} ct\" } }\n";
    let file = file.replace("use std.List.sortBy\n\n", "").replace('\n', "\r\n");
    w.save(&morgan, "price.shd", &file).await;
    w.save(&ada, "price.shd", &file).await;
    w.save(&ada, "price.shd", &file.replace(" ct", " cents")).await;
    let (text, took, _) = w.pull(&morgan, "price.shd", &file).await;
    assert_eq!(names(&took), ["ToText.Price"]);
    assert_eq!(text, "type Price = { cents: Int }\r\n\r\nimpl ToText<Price> {\r\n  fn toText(p: Price): Text {\r\n    \"${p.cents} cents\"\r\n  }\r\n}\r\n");
}

#[tokio::test]
async fn an_asset_that_changed_comes_with_its_file() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    let file = |svg: &str| format!("asset logo = \"logo.svg\"\n\nfn one(): Int {{ 1 }}\n//<!--{svg}<!--\n");
    let (first, next) = (r#"<svg xmlns="http://www.w3.org/2000/svg"></svg>"#, r#"<svg xmlns="http://www.w3.org/2000/svg"><g/></svg>"#);
    w.save(&morgan, "app.shd", &file(first)).await;
    w.save(&ada, "app.shd", &file(first)).await;
    w.save(&ada, "app.shd", &file(next)).await;
    let done = w.save(&morgan, "app.shd", &file(first).replace("Int { 1 }", "Int { 2 }")).await;
    assert_eq!(names(&done.left), ["logo"]);

    let (text, assets) = (file(first), [("logo.svg".to_string(), first.as_bytes().to_vec())]);
    let it = File { path: "app.shd", label: "app.shd", text: &text, assets: &assets, guide: None };
    let pulled = w.pulled(&morgan, &[it], Bring::Changes).await.files.remove(0);
    assert_eq!((names(&pulled.took), pulled.assets), (vec!["logo"], vec![("logo.svg".to_string(), next.as_bytes().to_vec())]));
    assert_eq!(pulled.text, None, "it is called what it was");
}

#[tokio::test]
async fn a_note_about_a_version_that_is_gone_is_no_note() {
    let mut w = world().await;
    let (morgan, other) = (w.folder("morgan"), world().await);
    w.save(&morgan, "app.shd", FILE).await;
    // The same folder and address, with another store behind it.
    w.envs = other.envs;
    // Both edits in one millisecond.
    w.envs.cb.clock = || "2026-01-02T03:04:05.678Z".into();
    for word in ["Hey", "Hi"] {
        w.edit("human:ada", EditRequest { source: Some(FILE.replace("Hello", word)), ..Default::default() }).await;
    }
    assert_eq!(names(&w.save(&morgan, "app.shd", FILE).await.replaced), ["hello"]);
}

#[tokio::test]
async fn an_error_says_what_was_left_out() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&ada, "app.shd", FILE).await;
    w.save(&ada, "app.shd", &FILE.replace("(name: Text): Text { \"Hello", "(name: Text): Text { \"Hi")).await;
    let e = w.refused(&morgan, "app.shd", &FILE.replace("hello(\"you\")", "hello(1)")).await;
    // At its place in the whole file.
    assert_eq!(e.detail["errors"][0]["pos"]["line"], 6, "{:?}", e.detail);
    assert!(e.notes.iter().any(|n| n.starts_with("hello is newer on main and stays as it is there: ")), "{:?}", e.notes);
    assert!(e.help.iter().any(|h| h.message.starts_with("`shadow pull app.shd`")), "{:?}", e.help);
}

#[tokio::test]
async fn a_draft_has_the_newest_of_a_file_and_of_the_branch() {
    let mut w = world().await;
    let (ada, morgan) = (w.folder("ada"), w.folder("morgan"));
    // One that is on no branch yet is all new.
    let new = w.draft(&morgan, "app.shd", FILE).await;
    assert!(new.news && new.left.is_empty() && new.both.is_empty());
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&ada, "app.shd", FILE).await;
    let saved = w.draft(&morgan, "app.shd", &FILE.replace("{ 1 }", "{\n  1\n}")).await;
    assert!(!saved.news);
    assert_eq!(saved.says.keys().map(String::as_str).filter(|k| !k.contains(' ')).collect::<Vec<_>>(), ["hello", "greets", "home", "old"]);

    // Ada changes two definitions on main, and Morgan's file one of them and a third.
    w.save(&ada, "app.shd", &FILE.replace("Hello", "Hi").replace("\"you\"", "\"all\"")).await;
    let text = FILE.replace("\"you\"", "\"me\"").replace("{ 1 }", "{ 2 }");
    let d = w.draft(&morgan, "app.shd", &text).await;
    assert_eq!((names(&d.left), names(&d.both)), (vec!["hello"], vec!["home"]));
    let other = |k: &String| d.says[k] != saved.says[k];
    assert_eq!(d.says.keys().filter(|k| other(k)).collect::<Vec<_>>(), ["home", "old"]);
    // It isn't saved by that: what both changed is still to be settled.
    assert_eq!(conflicts(&*w.refused(&morgan, "app.shd", &text).await), ["home"]);
    let with = EditRequest { author: "human:morgan".into(), ..Default::default() };
    Edit::make(&[&d.edit], &mut w.envs.cb, "main", &with).await.unwrap();
    assert!(w.has("hello", "Hi").await && w.has("home", "\"me\"").await && w.has("old", "2").await);
}
