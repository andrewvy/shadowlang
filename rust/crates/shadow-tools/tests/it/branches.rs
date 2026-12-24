//! The files of a project when it goes from one branch to another.

use crate::saved::{FILE, Folder, World, names, to, world};
use shadow_codebase::EditRequest;
use shadow_tools::saved::{Bring, File, Options, Outcome, Pull, Pulling, Replace, covers, pull, save, unsaved};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

const APP: &str = r#"// The app.
type Todo = { title: Text, late: Bool }

/// All of them.
fn home(): Html { <main>{todos.row(Todo { title: "a", late: false })}</main> }

// How one looks.
fn todos.row(t: Todo): Html { <p>{t.title}</p> }

fn todos.count(ts: List<Todo>): Int { List.length(ts) }
"#;

const CART: &str = "// The cart.\nfn cart.add(n: Int): Int { n + 1 }\n\nfn cart.left(n: Int): Int { n - 1 }\n";

type Files = BTreeMap<String, String>;

fn files(of: &[(&str, &str)]) -> Files {
    of.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect()
}

fn all(files: &Files) -> Vec<File<'_>> {
    let guide = |path: &str| path.strip_suffix(".md").map(|p| p.rsplit('/').next().unwrap().to_string());
    files.iter().map(|(path, text)| File { path, label: path, text, assets: &[], guide: guide(path).map(|g| &*g.leak()) }).collect()
}

async fn saved(w: &mut World, from: &Folder, files: &Files, branch: &str) {
    from.write(&all(files));
    let o = Options { author: &from.who, all: true, ..to(branch) };
    save(&mut w.envs, &from.notes, &all(files), &o).await.unwrap();
}

/// What the files of a branch are on another one, noted as its own, and what no file can have.
async fn over(w: &mut World, of: &Folder, files: &Files, from: &str, branch: &str) -> (Files, Vec<String>) {
    let how = Pulling { branch, from: Some(from), me: &of.who, bring: Bring::New, mark: None };
    let done = pull(&mut w.envs, &of.notes, &all(files), &how).await.unwrap();
    assert!(done.files.iter().all(|f| f.both.is_empty()));
    let behind = done.behind.iter().map(|(name, old)| format!("{name}: {}", old.join(", "))).collect();
    let now = written(files, &done);
    done.keep(&of.notes, &files.keys().map(String::as_str).collect::<Vec<_>>(), branch);
    (now, behind)
}

/// The files with what a pull has for them.
fn written(files: &Files, done: &Pull) -> Files {
    let its = files.iter().zip(&done.files).filter(|(_, got)| !got.gone);
    let its = its.map(|((path, text), got)| (path.clone(), got.text.clone().unwrap_or_else(|| text.clone())));
    its.chain(done.made.iter().map(|(f, _)| (f.path.clone(), f.text.clone()))).collect()
}

/// What of these files their branch doesn't have, `path: names` for each with something.
async fn left(w: &mut World, of: &Folder, files: &Files, branch: &str) -> Vec<String> {
    let unsaved = unsaved(&mut w.envs, &of.notes, &all(files), branch, &of.who).await.unwrap();
    let said = |(path, names): (&String, Option<Vec<String>>)| match names {
        Some(names) => (!names.is_empty()).then(|| format!("{path}: {}", names.join(", "))),
        None => Some(format!("{path}: ?")),
    };
    files.keys().zip(unsaved).filter_map(said).collect()
}

#[tokio::test]
async fn a_new_branch_knows_the_files_from_the_one_that_it_comes_from() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    let mut its = files(&[("app.shd", FILE)]);
    saved(&mut w, &morgan, &its, "main").await;
    let louder = Some("/// Greets.\npub fn hello(name: Text): Text { \"Hello, ${name}!!\" }".into());
    w.edit("human:ada", EditRequest { source: louder, deletes: vec!["old".into()], ..Default::default() }).await;
    // One of that name was there before.
    morgan.notes.renew("next", Some("main"));
    w.envs.cb.fork("main", "next").await.unwrap();
    morgan.notes.renew("next", Some("main"));
    // As on main, what others did stays, and what only the file has goes there.
    let mine = FILE.replace("hello(\"you\")", "hello(\"all\")") + "\ntype Row = { a: Int, b: Int }\n\nfn none(r: Row): Row { Row { ..r, a: 0 } }\n";
    its.insert("app.shd".into(), mine);
    assert_eq!(left(&mut w, &morgan, &its, "next").await, ["app.shd: home, Row, none"]);
    let o = || Options { author: &morgan.who, ..to("next") };
    let done = save(&mut w.envs, &morgan.notes, &all(&its), &o()).await.unwrap();
    assert_eq!(names(&done.left), ["hello", "old"]);
    assert!(save(&mut w.envs, &morgan.notes, &all(&its), &o()).await.unwrap().edit.noop && left(&mut w, &morgan, &its, "next").await.is_empty());
    let how = Pulling { branch: "next", from: None, me: &morgan.who, bring: Bring::New, mark: None };
    let got = pull(&mut w.envs, &morgan.notes, &all(&its), &how).await.unwrap();
    assert_eq!((names(&got.files[0].took), got.files[0].both.len(), got.made.len()), (vec!["hello", "old"], 0, 0));
    its = written(&its, &got);
    got.keep(&morgan.notes, &["app.shd"], "next");

    // Merged, main has all that the file has, however the file writes it.
    let me = &morgan.who;
    assert!(!covers(&mut w.envs, &morgan.notes, &all(&its), "main", &morgan.notes, me).await.unwrap());
    w.envs.cb.merge("next", "main", "human:ada").await.unwrap();
    assert!(covers(&mut w.envs, &morgan.notes, &all(&its), "main", &morgan.notes, me).await.unwrap());
    let now = over(&mut w, &morgan, &its, "next", "main").await.0;
    assert_eq!(now, its);
    // So whoever changes one of these there has the newer one.
    w.edit("human:ada", EditRequest { source: Some("fn none(r: Row): Row { Row { ..r, a: 1 } }".into()), ..Default::default() }).await;
    let how = Pulling { branch: "main", ..how };
    let got = pull(&mut w.envs, &morgan.notes, &all(&its), &how).await.unwrap();
    assert_eq!((names(&got.files[0].took), got.files[0].both.len()), (vec!["none"], 0));
}

#[tokio::test]
async fn files_stay_only_if_nothing_of_the_other_branch_is_missing() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    let its = files(&[("app.shd", APP), ("shop/cart.shd", CART)]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "less").await.unwrap();
    morgan.notes.renew("less", Some("main"));
    let less = files(&[("app.shd", APP)]);
    let all_of = async |w: &mut World| covers(&mut w.envs, &morgan.notes, &all(&less), "main", &morgan.notes, &morgan.who).await.unwrap();
    let delete = EditRequest { deletes: vec!["cart.add".into(), "cart.left".into()], author: morgan.who.clone(), ..Default::default() };
    w.envs.cb.edit("less", &delete).await.unwrap();
    assert!(!all_of(&mut w).await);
    w.envs.cb.merge("less", "main", "human:ada").await.unwrap();
    assert!(all_of(&mut w).await);
    // One that can't be read has nobody knows what.
    let broken = files(&[("app.shd", "fn (")]);
    assert!(!covers(&mut w.envs, &morgan.notes, &all(&broken), "main", &morgan.notes, &morgan.who).await.unwrap());
}

#[tokio::test]
async fn files_become_what_another_branch_has() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    let mut its = files(&[("app.shd", APP), ("shop/cart.shd", CART), ("only.shd", "fn only(): Int { 1 }\n"), ("docs/start.md", "# Start\n\nHere.\n")]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "share").await.unwrap();
    let ada = EditRequest {
        source: Some(
            "/// All of them, by title.\nfn home(): Html { <main>{todos.row(Todo { title: \"b\", late: true })}</main> }\n\nfn cart.total(n: Int): Int { cart.add(n) }\n\nfn about(): Html { <main>\"About\"</main> }".into(),
        ),
        deletes: vec!["only".into(), "cart.left".into()],
        guides: vec![("start".into(), "# Start\n\nThere.".into()), ("more".into(), "# More".into())],
        author: "human:ada".into(),
        ..Default::default()
    };
    w.envs.cb.edit("share", &ada).await.unwrap();
    // Nobody saved these, and one is gone from the files, though main has it.
    its.insert(
        "app.shd".into(),
        APP.replace("<p>{t.title}</p>", "<b>{t.title}</b>").replace("\nfn todos.count(ts: List<Todo>): Int { List.length(ts) }\n", ""),
    );
    its.insert("idea.shd".into(), "fn idea(): Int { 1 }\n".into());
    assert_eq!(left(&mut w, &morgan, &its, "main").await, ["app.shd: todos.row", "idea.shd: idea"]);

    let (share, behind) = over(&mut w, &morgan, &its, "main", "share").await;
    let paths: Vec<&str> = share.keys().map(String::as_str).collect();
    assert_eq!((paths, behind.len()), (vec!["app.shd", "docs/more.md", "docs/start.md", "shop/cart.shd"], 0));
    let app = r#"// The app.
type Todo = { title: Text, late: Bool }

/// All of them, by title.
fn home(): Html {
  <main>{todos.row(Todo { late: true, title: "b" })}</main>
}

// How one looks.
fn todos.row(t: Todo): Html {
  <p>{t.title}</p>
}

fn about(): Html {
  <main>"About"</main>
}
"#;
    assert_eq!(share["app.shd"], app);
    assert_eq!(share["shop/cart.shd"], "// The cart.\nfn cart.add(n: Int): Int { n + 1 }\n\nfn cart.total(n: Int): Int {\n  cart.add(n)\n}\n");
    assert_eq!(share["docs/start.md"], "# Start\n\nThere.\n");
    // They are as the branch has them, and nothing in them is news to it.
    morgan.remove("only.shd");
    morgan.write(&all(&share));
    assert!(left(&mut w, &morgan, &share, "share").await.is_empty());
    let done = save(&mut w.envs, &morgan.notes, &all(&share), &Options { author: &morgan.who, all: true, ..to("share") }).await.unwrap();
    assert!(done.edit.noop && done.left.is_empty() && done.gone.is_empty() && done.away.is_empty(), "{:?} {:?}", done.gone, done.away);

    // On the branch that they are on, files become what was saved.
    let (main, _) = over(&mut w, &morgan, &its, "main", "main").await;
    let as_saved =
        APP.replace("Html { <p>{t.title}</p> }", "Html {\n  <p>{t.title}</p>\n}").replace("\nfn todos.count(ts: List<Todo>): Int { List.length(ts) }\n", "");
    assert_eq!((main["app.shd"].as_str(), &main["shop/cart.shd"], main.len()), (as_saved.as_str(), &its["shop/cart.shd"], 4));
}

#[tokio::test]
async fn a_file_that_cant_be_read_is_written_as_the_branch_has_it() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    let mut its = files(&[("app.shd", APP), ("shop/cart.shd", CART), ("new.shd", "fn new(): Int { 1 }\n")]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "share").await.unwrap();
    let ada = EditRequest {
        source: Some("fn cart.add(n: Int): Int { n + 2 }".into()),
        deletes: vec!["new".into()],
        author: "human:ada".into(),
        ..Default::default()
    };
    w.envs.cb.edit("share", &ada).await.unwrap();
    its.insert("shop/cart.shd".into(), CART.replace("n - 1", "n -"));
    its.insert("new.shd".into(), "fn new(".into());
    its.insert("idea.shd".into(), "fn (".into());
    assert_eq!(left(&mut w, &morgan, &its, "main").await, ["idea.shd: ?", "new.shd: ?", "shop/cart.shd: ?"]);
    let (share, _) = over(&mut w, &morgan, &its, "main", "share").await;
    let cart = "fn cart.add(n: Int): Int {\n  n + 2\n}\n\nfn cart.left(n: Int): Int {\n  n - 1\n}\n";
    assert_eq!((share.len(), share["app.shd"].as_str(), share["shop/cart.shd"].as_str()), (2, APP, cart));
}

#[tokio::test]
async fn what_a_branch_left_on_an_older_version_is_in_no_file_there() {
    let mut w = world().await;
    let morgan = w.folder("morgan");
    let its = files(&[("app.shd", APP), ("shop/cart.shd", CART)]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "share").await.unwrap();
    // What uses it doesn't fit it any more.
    let ada = EditRequest { source: Some("type Todo = { title: Text, by: Text }".into()), author: "human:ada".into(), ..Default::default() };
    assert_eq!(w.envs.cb.edit("share", &ada).await.unwrap().todos.len(), 1);
    let (share, behind) = over(&mut w, &morgan, &its, "main", "share").await;
    assert_eq!(behind, ["home: todos.row, Todo"]);
    assert!(share["app.shd"].starts_with("// The app.\ntype Todo = {") && !share["app.shd"].contains("fn home"), "{}", share["app.shd"]);
    // It is told once, and a save doesn't take it for gone.
    let done = save(&mut w.envs, &morgan.notes, &all(&share), &Options { author: &morgan.who, all: true, ..to("share") }).await.unwrap();
    assert!(done.edit.noop && done.gone.is_empty(), "{:?}", done.gone);
}

#[tokio::test]
async fn a_few_files_of_a_large_project_stay_a_few() {
    let mut w = world().await;
    let (ada, morgan) = (w.folder("ada"), w.folder("morgan"));
    saved(&mut w, &ada, &files(&[("app.shd", APP), ("shop/cart.shd", CART)]), "main").await;
    let its = files(&[("mine.shd", "fn mine(): Int { 1 }\n")]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "share").await.unwrap();
    let req = EditRequest { source: Some("fn mine(): Int { 2 }\n\nfn theirs(): Int { 3 }".into()), author: "human:ada".into(), ..Default::default() };
    w.envs.cb.edit("share", &req).await.unwrap();
    let how = Pulling { branch: "share", from: Some("main"), me: &morgan.who, bring: Bring::New, mark: None };
    let done = pull(&mut w.envs, &morgan.notes, &all(&its), &how).await.unwrap();
    assert_eq!((done.out.clone(), done.missing, done.made.len()), (vec!["theirs".to_string()], 7, 0));
    assert_eq!(written(&its, &done)["mine.shd"], "fn mine(): Int {\n  2\n}\n");
}

/// Every change is made later than those before it.
fn ticking() -> String {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let n = LAST.fetch_add(1, Ordering::Relaxed);
    format!("2026-01-01T00:{:02}:{:02}.000Z", n / 60 % 60, n % 60)
}

/// `share` after a merge of main, where both changed `old`: its files, brought up to date. The
/// branch goes on with the version of whoever was `first`, and its files have their own.
async fn both_changed(first: &str) -> (World, Folder, Files) {
    let mut w = world().await;
    w.envs.cb.clock = ticking;
    let morgan = w.folder("morgan");
    let mut its = files(&[("app.shd", FILE)]);
    saved(&mut w, &morgan, &its, "main").await;
    w.envs.cb.fork("main", "share").await.unwrap();
    morgan.notes.renew("share", Some("main"));
    let theirs = "fn old(): Int { 3 }\n\nfn home(): Text { hello(\"them\") }";
    its.insert("app.shd".into(), FILE.replace("{ 1 }", "{ 2 }"));
    if first == "main" {
        w.edit("human:ada", EditRequest { source: Some(theirs.into()), ..Default::default() }).await;
    }
    saved(&mut w, &morgan, &its, "share").await;
    if first != "main" {
        w.edit("human:ada", EditRequest { source: Some(theirs.into()), ..Default::default() }).await;
    }
    w.envs.cb.merge("main", "share", "human:morgan").await.unwrap();
    assert_eq!(uses(&mut w, "share").await, (if first == "main" { "3" } else { "2" }.into(), true));
    let took = up_to_date(&mut w, &morgan, &mut its).await;
    assert_eq!(took, ["home"]);
    assert!(its["app.shd"].contains("hello(\"them\")") && its["app.shd"].contains("{ 2 }"), "{}", its["app.shd"]);
    (w, morgan, its)
}

/// What `old` gives on a branch, and whether that has another version of it too.
async fn uses(w: &mut World, branch: &str) -> (String, bool) {
    let cb = &mut w.envs.cb;
    let ns = cb.ns_hash_of(branch).await.unwrap();
    let ns = cb.get_ns(&ns).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let text = cb.written(&cb.naming(&ns), "old", &ns["old"], &[]).unwrap();
    let gives = text.lines().nth(1).unwrap().trim().to_string();
    (gives, cb.held(branch).await.unwrap().iter().any(|h| h.name == "old"))
}

/// Pull what `share` has, and give what that was.
async fn up_to_date(w: &mut World, of: &Folder, its: &mut Files) -> Vec<String> {
    let how = Pulling { branch: "share", from: None, me: &of.who, bring: Bring::New, mark: None };
    let done = pull(&mut w.envs, &of.notes, &all(its), &how).await.unwrap();
    let took = names(&done.files[0].took).iter().map(|n| n.to_string()).collect();
    *its = written(its, &done);
    done.keep(&of.notes, &["app.shd"], "share");
    of.write(&all(its));
    took
}

async fn save_all(w: &mut World, of: &Folder, its: &Files, replace: Replace) -> Outcome {
    of.write(&all(its));
    let o = Options { author: &of.who, all: true, replace, ..to("share") };
    save(&mut w.envs, &of.notes, &all(its), &o).await.unwrap()
}

#[tokio::test]
async fn saving_all_files_settles_nothing_that_nobody_looked_at() {
    for first in ["main", "share"] {
        let (mut w, morgan, mut its) = both_changed(first).await;
        let has = uses(&mut w, "share").await;
        for text in ["them", "everybody"] {
            its.insert("app.shd".into(), its["app.shd"].replace("them", text));
            let done = save_all(&mut w, &morgan, &its, Replace::Nothing).await;
            assert_eq!((done.edit.noop, done.edit.held, done.left.len()), (text == "them", vec!["old".to_string()], 0), "{first}");
            assert_eq!(uses(&mut w, "share").await, has, "{first}");
        }
        assert!(left(&mut w, &morgan, &its, "share").await.is_empty(), "{first}");
        // Neither do files that go to another branch take it along.
        let (main, _) = over(&mut w, &morgan, &its, "share", "main").await;
        assert!(main["app.shd"].contains("3"), "{first}: {}", main["app.shd"]);

        // Somebody else settles it: the file gets that, and doesn't take it back.
        w.envs.cb.edit("share", &EditRequest { source: Some("fn old(): Int { 3 }".into()), author: "human:ada".into(), ..Default::default() }).await.unwrap();
        assert_eq!(uses(&mut w, "share").await, ("3".into(), false), "{first}");
        let done = save_all(&mut w, &morgan, &its, Replace::Nothing).await;
        assert_eq!((done.edit.noop, names(&done.left)), (true, vec!["old"]), "{first}");
        assert_eq!(up_to_date(&mut w, &morgan, &mut its).await, ["old"], "{first}");
        assert!(save_all(&mut w, &morgan, &its, Replace::Nothing).await.edit.noop && its["app.shd"].contains("  3\n"), "{first}");
    }
}

#[tokio::test]
async fn a_conflict_is_settled_by_changing_it_or_naming_it_or_its_file() {
    for first in ["main", "share"] {
        let (mut w, morgan, mut its) = both_changed(first).await;
        its.insert("app.shd".into(), its["app.shd"].replace("{ 2 }", "{ 5 }"));
        save_all(&mut w, &morgan, &its, Replace::Nothing).await;
        assert_eq!(uses(&mut w, "share").await, ("5".into(), false), "{first}");

        for replace in [Replace::Both, Replace::These(vec!["old".into()])] {
            let (mut w, morgan, its) = both_changed(first).await;
            save_all(&mut w, &morgan, &its, replace).await;
            assert_eq!(uses(&mut w, "share").await, ("2".into(), false), "{first}");
        }

        let (mut w, morgan, its) = both_changed(first).await;
        let o = Options { author: &morgan.who, ..to("share") };
        save(&mut w.envs, &morgan.notes, &all(&its), &o).await.unwrap();
        assert_eq!(uses(&mut w, "share").await, ("2".into(), false), "{first}");
    }
}
