//! Whoever saves a whole file changes what reads differently now. Everything else in it only
//! follows, as the callers do that the file doesn't have.

use shadow_codebase::{Codebase, EditRequest, EditResult, Move, PatchOp};
use shadow_store::MemoryStore;
use std::sync::Arc;

const APP: &str = "type Note = { who: Text, text: Text }
table notes: Table<Int, Note>

/// Greets by name.
fn hello(name: Text): Text { \"Hello, \" ++ name }

/// The page of one person.
fn page(name: Text): Html { <p>{hello(name)}</p> }
fn add(n: Note): Unit / {Db} { Table.put(notes, 1, n) }
fn pages(names: List<Text>): List<Html> { List.map(names, fn(n) => page(n)) }
test hello.greets { hello(\"Ada\") == \"Hello, Ada\" }
";

async fn with(src: &str) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    save(&mut cb, "main", src).await;
    cb
}

async fn save(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    let r = cb.edit(branch, &EditRequest { source: Some(src.into()), author: "human:ada".into(), ..Default::default() }).await.unwrap();
    // Whatever a save calls a change: all of them together are the branch.
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    let all = cb.materialize(&heads).await.unwrap();
    assert_eq!(cb.put_ns(&all), ptr.ns);
    r
}

/// The names an edit changed, and the ones that follow.
fn did(r: &EditResult) -> (Vec<&str>, Vec<&str>) {
    let (follows, changed): (Vec<&PatchOp>, Vec<&PatchOp>) = r.ops.iter().partition(|o| matches!(o, PatchOp::Propagate { .. }));
    let names = |ops: Vec<&PatchOp>| {
        let mut names: Vec<String> = ops.into_iter().flat_map(|o| o.names().into_iter().map(str::to_string).collect::<Vec<_>>()).collect();
        names.sort();
        names
    };
    let known = |names: Vec<String>| {
        ["Note", "add", "even", "hello", "hello.greets", "notes", "odd", "page", "pages", "show.note"]
            .into_iter()
            .filter(|n| names.iter().any(|x| x == n))
            .collect()
    };
    (known(names(changed)), known(names(follows)))
}

async fn said(cb: &mut Codebase, r: &EditResult) -> (String, Vec<String>) {
    let id = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let c = cb.get_change(&id).await.unwrap();
    let names = c.moves.iter().flat_map(|m| if let Move::Move { name, .. } = m { Some(name.clone()) } else { None }).collect();
    (c.intent.clone(), names)
}

/// The names that `main` holds as conflicts.
async fn held(cb: &mut Codebase) -> Vec<String> {
    cb.held("main").await.unwrap().into_iter().map(|h| h.name).collect()
}

#[tokio::test]
async fn a_saved_file_changes_only_what_reads_differently() {
    let mut cb = with(APP).await;
    let r = save(&mut cb, "main", &APP.replace("\"Hello, \" ++", "\"Hi, \" ++")).await;
    assert_eq!(did(&r), (vec!["hello"], vec!["hello.greets", "page", "pages"]));
    assert_eq!(said(&mut cb, &r).await, ("Change hello".into(), vec!["hello".into()]));
    // Its docs are the same as well.
    assert!(r.docs.is_empty(), "{:?}", r.docs);
    let r = save(&mut cb, "main", &APP.replace("Greets by name", "Greets a person").replace("\"Hello, \" ++", "\"Hi, \" ++")).await;
    assert_eq!((r.ops.len(), r.docs), (0, vec!["hello".to_string()]));

    // A type and what mentions it.
    let r = save(&mut cb, "main", &APP.replace("text: Text }", "text: Text, at: Option<Int> }").replace("\"Hello, \" ++", "\"Hi, \" ++")).await;
    assert_eq!(did(&r), (vec!["Note"], vec!["add", "notes"]));

    // Laid out in another way it is still the same.
    let r = save(&mut cb, "main", &APP.replace("text: Text }", "text: Text, at: Option<Int> }").replace("{hello(name)}", "{\n    hello( name )\n  }")).await;
    assert_eq!(did(&r), (vec!["hello"], vec!["hello.greets", "page", "pages"]));
}

#[tokio::test]
async fn two_people_who_save_the_same_file_only_conflict_where_both_changed_it() {
    let mut cb = with(APP).await;
    cb.fork("main", "fix").await.unwrap();
    save(&mut cb, "fix", &APP.replace("\"Hello, \" ++", "\"Hi, \" ++")).await;
    save(&mut cb, "main", &APP.replace("<p>{hello(name)}</p>", "<h1>{hello(name)}</h1>")).await;
    cb.merge("fix", "main", "human:ada").await.unwrap();
    assert!(held(&mut cb).await.is_empty());
    let at = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&at).await.unwrap();
    assert!(cb.view(&ns, "page").await.unwrap().contains("<h1>"));
    assert!(cb.view(&ns, "hello").await.unwrap().contains("Hi, "));
    // The other way round it is the same code.
    cb.merge("main", "fix", "human:ada").await.unwrap();
    assert_eq!(cb.ns_hash_of("fix").await.unwrap(), at);

    // Where both changed a function, a file saved for something else doesn't choose.
    cb.fork("main", "other").await.unwrap();
    let now = APP.replace("\"Hello, \" ++", "\"Hi, \" ++").replace("<p>{hello(name)}</p>", "<h1>{hello(name)}</h1>");
    save(&mut cb, "other", &now.replace("h1>", "h2>")).await;
    save(&mut cb, "main", &now.replace("h1>", "h3>")).await;
    cb.merge("other", "main", "human:ada").await.unwrap();
    assert_eq!(held(&mut cb).await, ["page"]);
    let here = {
        let at = cb.ns_hash_of("main").await.unwrap();
        let ns = cb.get_ns(&at).await.unwrap();
        if cb.view(&ns, "page").await.unwrap().contains("h2>") { now.replace("h1>", "h2>") } else { now.replace("h1>", "h3>") }
    };
    let r = save(&mut cb, "main", &here.replace("\"Hi, \" ++", "\"Hey, \" ++")).await;
    assert_eq!((did(&r).0, &r.held), (vec!["hello"], &vec!["page".to_string()]));
    assert_eq!(held(&mut cb).await, ["page"]);
    // One saved for nothing else does.
    save(&mut cb, "main", &here.replace("\"Hi, \" ++", "\"Hey, \" ++")).await;
    assert!(held(&mut cb).await.is_empty());
}

#[tokio::test]
async fn functions_that_call_each_other_change_as_one() {
    const TWO: &str = "fn even(n: Int): Bool { if n == 0 { true } else { odd(n - 1) } }\nfn odd(n: Int): Bool { if n == 0 { false } else { even(n - 1) } }\n";
    let mut cb = with(TWO).await;
    let r = save(&mut cb, "main", &TWO.replace("n == 0 { true }", "n <= 0 { true }")).await;
    assert_eq!(did(&r), (vec!["even"], vec!["odd"]));
    // Their hashes are made together, so the change has both.
    assert_eq!(said(&mut cb, &r).await, ("Change even".into(), vec!["even".into(), "odd".into()]));
}

#[tokio::test]
async fn code_that_goes_by_another_impl_now_follows_it() {
    let app = "type Note = { text: Text }\nfn show.note(n: Note): Text { Show.show(n) }\n";
    let mut cb = with(&format!("{app}impl Show<Note> {{ fn show(n: Note): Text {{ n.text }} }}\n")).await;
    let r = save(&mut cb, "main", &format!("{app}impl Show<Note> {{ fn show(n: Note): Text {{ \"- \" ++ n.text }} }}\n")).await;
    assert_eq!(did(&r).1, ["show.note"]);
}

#[tokio::test]
async fn a_name_that_means_something_else_now_is_a_change() {
    let mut cb = with(APP).await;
    // `page` reads the same, but the `hello` it was written with goes by another name.
    let source = "fn hello(name: Text): Text { \"Good evening, \" ++ name }\nfn page(name: Text): Html { <p>{hello(name)}</p> }\n";
    let req = EditRequest { source: Some(source.into()), renames: vec![("hello".into(), "hi".into())], author: "human:ada".into(), ..Default::default() };
    let r = cb.edit("main", &req).await.unwrap();
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Replace { name, .. } if name == "page")), "{:?}", r.ops);
}
