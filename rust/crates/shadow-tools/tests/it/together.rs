//! Several files that are saved as one change: they may need each other, and either all of them
//! are there afterwards or none.

use crate::saved::{Folder, Tried, World, conflicts, names, to, world};
use shadow_codebase::EditRequest;
use shadow_core::error::ShadowError;
use shadow_tools::saved::{File, Options, Outcome, Replace, by_file, save};

const PARTS: &str = "fn waiting(names: List<Text>): Text { Text.join(names, \", \") }

fn count(names: List<Text>): Int { List.length(names) }
";

const PAGE: &str = r#"fn page(): Text { waiting(["one"]) }

fn title(): Text { Int.toText(count(["one"])) }
"#;

impl World {
    async fn try_all(&mut self, from: &Folder, files: &[(&str, &str)], more: Options<'_>) -> Tried<Outcome> {
        let of = files.iter().map(|(path, text)| File { path, label: path, text, assets: &[], guide: path.strip_suffix(".md") });
        let of: Vec<File> = of.collect();
        from.write(&of);
        save(&mut self.envs, &from.notes, &of, &Options { author: &from.who, ..more }).await
    }

    async fn all(&mut self, from: &Folder, files: &[(&str, &str)]) -> Outcome {
        self.try_all(from, files, to("main")).await.unwrap()
    }

    /// Why these aren't saved, and that nothing of them is.
    async fn none(&mut self, from: &Folder, files: &[(&str, &str)]) -> Box<ShadowError> {
        let was = self.envs.cb.ns_hash_of("main").await.unwrap();
        let e = self.try_all(from, files, to("main")).await.err().expect("nothing was wrong");
        assert_eq!(self.envs.cb.ns_hash_of("main").await.unwrap(), was);
        e
    }

    async fn versions(&mut self) -> usize {
        self.envs.cb.log("main", 50).await.unwrap().len()
    }
}

/// Where the errors are: `S0201 a.shd:1:4`.
fn places(e: &ShadowError) -> Vec<String> {
    let one = |e: &ShadowError, file: Option<&str>| {
        let pos = e.pos.map(|p| format!(":{}:{}", p.line, p.col)).unwrap_or_default();
        format!("{} {}{pos}", e.id.as_deref().unwrap_or("-"), file.unwrap_or("-"))
    };
    match e.detail.get("errors").and_then(|v| v.as_array()) {
        Some(all) => all.iter().map(|x| one(&ShadowError::from_json(x), x["file"].as_str())).collect(),
        None => vec![one(e, e.file.as_deref())],
    }
}

#[tokio::test]
async fn files_that_need_each_other_are_one_change() {
    let mut w = world().await;
    let ada = w.folder("ada");
    let (a, b) = ("fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }\n", "fn odd(n: Int): Bool { n != 0 && even(n - 1) }\n");
    let e = w.none(&ada, &[("a.shd", a)]).await;
    assert_eq!(places(&e), ["S0201 a.shd:1:51"]);
    let was = w.versions().await;
    let done = w.all(&ada, &[("a.shd", a), ("b.shd", b), ("intro.md", "# Numbers\n\nSee [`even`].\n")]).await;
    assert_eq!((done.edit.ops.len(), done.edit.docs.as_slice()), (2, &["guide intro".to_string()][..]));
    assert_eq!(w.versions().await, was + 1);
    // Each file is known as it was saved.
    let again = w.all(&ada, &[("b.shd", b), ("intro.md", "# Numbers\n\nSee [`even`].\n"), ("a.shd", a)]).await;
    assert!(again.edit.noop && again.left.is_empty() && again.gone.is_empty());
    assert!(w.save(&ada, "b.shd", b).await.edit.noop);
}

#[tokio::test]
async fn an_error_names_its_file_and_nothing_is_saved() {
    let mut w = world().await;
    let ada = w.folder("ada");
    let page = PAGE.replace("count([\"one\"])", "count(1)");
    let e = w.none(&ada, &[("parts.shd", PARTS), ("page.shd", &page)]).await;
    assert_eq!(places(&e), ["S0302 page.shd:3:37"]);
    assert_eq!((e.file.as_deref(), e.source.as_deref()), (Some("page.shd"), Some(&*page)));
    // One in each.
    let parts = PARTS.replace("List.length(names)", "names");
    let e = w.none(&ada, &[("parts.shd", &parts), ("page.shd", &page)]).await;
    assert_eq!(places(&e), ["S0302 parts.shd:3:36", "S0302 page.shd:3:37"]);
    assert_eq!(e.files.iter().map(|(f, _)| f.as_str()).collect::<Vec<_>>(), ["parts.shd", "page.shd"]);
    let each = by_file(&e);
    assert_eq!(each.iter().map(|(f, e)| (f.as_deref(), places(e).len())).collect::<Vec<_>>(), [(Some("parts.shd"), 1), (Some("page.shd"), 1)]);
    // What doesn't parse, and what is there twice.
    let e = w.none(&ada, &[("parts.shd", PARTS), ("page.shd", "fn page(): Text {\n")]).await;
    assert_eq!(places(&e)[0].split(':').next(), Some("S0104 page.shd"));
    let e = w.none(&ada, &[("parts.shd", PARTS), ("page.shd", &format!("{PAGE}\nfn count(): Int {{ 1 }}\n"))]).await;
    assert_eq!(places(&e), ["S0205 page.shd:5:1"]);
    assert_eq!(e.notes, ["first defined here: parts.shd:3:1"]);
}

#[tokio::test]
async fn a_file_that_nobody_changed_has_to_go_along() {
    let mut w = world().await;
    let ada = w.folder("ada");
    let more = "fn far(): Text { \"away\" }\n";
    w.all(&ada, &[("parts.shd", PARTS), ("page.shd", PAGE), ("more.shd", more)]).await;
    let parts = PARTS.replace("count(names: List<Text>): Int { List.length(names) }", "count(n: Int): Int { n }");
    let e = w.none(&ada, &[("more.shd", more), ("page.shd", PAGE), ("parts.shd", &parts)]).await;
    assert_eq!(places(&e), ["S0302 page.shd:3:37"], "{}", e.text);
    // Alone, the file can't say what is wrong elsewhere: that is left as it is, and named.
    let page = PAGE.replace("count([\"one\"])", "count(1)");
    let done = w.all(&ada, &[("more.shd", more), ("page.shd", &page), ("parts.shd", &parts)]).await;
    assert!(done.edit.todos.is_empty() && w.has("title", "count(1)").await);
    let done = w.save(&ada, "parts.shd", PARTS).await;
    assert_eq!(done.edit.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["title"]);
    // What stayed behind like that may still do so, and comes along once it fits.
    let done = w.all(&ada, &[("parts.shd", PARTS), ("page.shd", &page), ("more.shd", &more.replace("away", "here"))]).await;
    assert_eq!(done.edit.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["title"]);
    let done = w.all(&ada, &[("parts.shd", &parts), ("page.shd", &page), ("more.shd", &more.replace("away", "here"))]).await;
    assert!(done.edit.todos.is_empty() && !w.has("title", "#").await);
}

#[tokio::test]
async fn what_others_changed_in_some_of_them_stays() {
    let mut w = world().await;
    let (ada, morgan) = (w.folder("ada"), w.folder("morgan"));
    let files = [("parts.shd", PARTS), ("page.shd", PAGE)];
    w.all(&ada, &files).await;
    w.all(&morgan, &files).await;
    let theirs = PARTS.replace("\", \"", "\" and \"");
    w.all(&morgan, &[("parts.shd", &theirs), ("page.shd", &PAGE.replace("[\"one\"])) }", "[\"two\"])) }"))]).await;
    let done = w.all(&ada, &[("parts.shd", &PARTS.replace("List.length(names)", "List.length(names) + 1")), ("page.shd", PAGE)]).await;
    assert_eq!(done.left.iter().map(|c| (c.file.as_str(), c.name.as_str())).collect::<Vec<_>>(), [("parts.shd", "waiting"), ("page.shd", "title")]);
    assert!(w.has("waiting", " and ").await && w.has("count", "+ 1").await && w.has("title", "\"two\"").await);

    // What both changed, in two files at once.
    let (parts, page) = (PARTS.replace("\", \"", "\"; \""), PAGE.replace("\"one\"", "\"1\""));
    let e = w.none(&ada, &[("parts.shd", &parts), ("page.shd", &page)]).await;
    assert_eq!((conflicts(&e), places(&e)), (vec!["waiting", "title"], vec!["S0501 parts.shd:1:4".into(), "S0501 page.shd:3:4".into()]));
    let help: Vec<&str> = e.help.iter().map(|h| h.message.as_str()).collect();
    let says = [
        "`shadow pull parts.shd page.shd` writes both versions into parts.shd and page.shd, for you to decide",
        "to keep what parts.shd and page.shd have, leave them so: `shadow save parts.shd page.shd --replace`",
    ];
    assert_eq!(help, says);
    let all = Options { all: true, ..to("main") };
    let e = w.try_all(&ada, &[("parts.shd", &parts), ("page.shd", &page)], all).await.err().unwrap();
    assert!(e.help[1].message.ends_with("leave them so: `shadow save --replace`"), "{:?}", e.help);
    let both = Options { replace: Replace::Both, ..to("main") };
    let done = w.try_all(&ada, &[("parts.shd", &parts), ("page.shd", &page)], both).await.unwrap();
    assert!(done.left.is_empty() && w.has("waiting", "; ").await && w.has("title", "\"1\"").await);
}

#[tokio::test]
async fn what_moves_from_one_to_another_is_not_gone() {
    let mut w = world().await;
    let ada = w.folder("ada");
    w.all(&ada, &[("parts.shd", PARTS), ("page.shd", PAGE)]).await;
    let (waiting, count) = PARTS.split_once("\n\n").unwrap();
    let done = w.all(&ada, &[("parts.shd", waiting), ("page.shd", &format!("{PAGE}\n{count}"))]).await;
    assert!(done.gone.is_empty() && done.edit.noop);
    // This one is, and it is the second file that had it.
    let done = w.all(&ada, &[("parts.shd", waiting), ("page.shd", PAGE)]).await;
    assert_eq!(done.gone, [(1, vec!["count".to_string()])]);
    let done = w.all(&ada, &[("parts.shd", waiting), ("page.shd", PAGE)]).await;
    assert!(done.gone.is_empty() && w.source("count").await.is_some());
}

#[tokio::test]
async fn a_warning_names_its_file() {
    let mut w = world().await;
    let ada = w.folder("ada");
    let unused = "fn far(): Int { let a = 1; 2 }\n";
    let done = w.all(&ada, &[("parts.shd", PARTS), ("far.shd", unused)]).await;
    let said = |done: &Outcome| done.edit.warnings.iter().map(|x| format!("{}:{}", x["file"].as_str().unwrap(), x["pos"]["line"])).collect::<Vec<_>>();
    assert_eq!(said(&done), ["far.shd:1"]);
    // It is said when its file is saved, not each time that others are.
    let done = w.all(&ada, &[("parts.shd", &PARTS.replace("\", \"", "\"; \"")), ("far.shd", unused)]).await;
    assert_eq!((said(&done), done.edit.noop), (vec![], false));
}

#[tokio::test]
async fn a_renamed_definition_is_named_in_its_file() {
    let mut w = world().await;
    let ada = w.folder("ada");
    w.all(&ada, &[("parts.shd", PARTS), ("page.shd", PAGE)]).await;
    w.edit("human:morgan", EditRequest { renames: vec![("count".into(), "tally".into())], ..Default::default() }).await;
    // Both files call it as before, and nobody changed anything.
    let done = w.all(&ada, &[("parts.shd", PARTS), ("page.shd", PAGE)]).await;
    assert_eq!((names(&done.left), done.left[0].file.as_str()), (vec!["count", "title"], "parts.shd"));
    assert!(done.edit.noop && w.source("count").await.is_none());
}
