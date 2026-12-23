//! A type or a table is what it was made as, under any name: renaming one and saving it again
//! changes nothing, and what is declared under its old name afterwards is another one. A
//! table's rows and an environment's grants go by the name it was made with.

use shadow_codebase::{Codebase, EditRequest, NsMap, PatchOp, TableNames};
use shadow_core::ast::{Def, Type};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

fn request(src: &str, renames: &[(&str, &str)]) -> EditRequest {
    EditRequest {
        source: (!src.is_empty()).then(|| src.into()),
        renames: renames.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        author: "agent:a".into(),
        intent: "x".into(),
        ..Default::default()
    }
}

async fn edit(cb: &mut Codebase, src: &str) -> shadow_codebase::EditResult {
    cb.edit("main", &request(src, &[])).await.unwrap_or_else(|e| panic!("{src}: {}", e.text))
}

async fn rename(cb: &mut Codebase, from: &str, to: &str) {
    cb.edit("main", &request("", &[(from, to)])).await.unwrap();
}

/// What an edit that is refused says: the error as JSON (message, label, notes, help).
async fn refused(cb: &mut Codebase, src: &str) -> String {
    cb.edit("main", &request(src, &[])).await.err().unwrap_or_else(|| panic!("{src}: was accepted")).to_json().to_string()
}

async fn ns(cb: &mut Codebase) -> NsMap {
    let h = cb.ns_hash_of("main").await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

async fn view(cb: &mut Codebase, name: &str) -> String {
    let n = ns(cb).await;
    cb.view(&n, name).await.unwrap()
}

/// The name a type or table was made with.
fn made(cb: &Codebase, n: &NsMap, name: &str) -> String {
    match &*cb.def(&n[name]) {
        Def::Type(t) => t.name.clone(),
        Def::Table(t) => t.name.clone(),
        _ => panic!("{name} is a function"),
    }
}

/// The effects of a function as they are stored, and granted.
fn effects(cb: &Codebase, n: &NsMap, name: &str) -> Vec<String> {
    match &cb.def(&n[name]).as_term().unwrap().sig {
        Type::Fn { eff, .. } => eff.clone(),
        _ => vec![],
    }
}

const NOTES: &str = "type Note = { body: Text }\ntable notes: Table<Text, Note>\nfn all(): List<Note> / {Db<notes>} { Table.rows(notes) }\n";

#[tokio::test]
async fn a_renamed_definition_saves_again_as_itself() {
    let kinds = [
        ("Point", "type Point = { x: Int, y: Int }"),
        ("Shape", "type Shape = Circle(Int) | Square(Int)"),
        ("Fail2", "effect Fail2<x> { fn stop(why: x): Never }"),
        ("Loud", "trait Loud<a> { fn loud(x: a): Text }"),
        ("api", "origin api = \"https://api.example.com\""),
        ("approved", "signal approved: Bool"),
        ("counts", "table counts: Table<Text, Int>"),
        ("tree", "type tree = Leaf | Node(tree, Int, tree)"),
        ("Token", "opaque type Token = { raw: Text } for token.make\nfn token.make(raw: Text): Token { Token { raw: raw } }"),
    ];
    for (name, src) in kinds {
        let mut cb = fresh().await;
        edit(&mut cb, src).await;
        let before = ns(&mut cb).await[name].clone();
        let to = if ["origin", "signal", "table"].iter().any(|k| src.starts_with(k)) { "other" } else { "Other" };
        rename(&mut cb, name, to).await;
        let text = view(&mut cb, to).await;
        assert!(text.contains(to) && !text.contains(&format!("{name} ")), "{text}");
        let r = edit(&mut cb, &text).await;
        assert!(r.noop, "{name}: saving it as it is printed changed {:?}", r.ops);
        let n = ns(&mut cb).await;
        assert_eq!((n[to].as_str(), made(&cb, &n, to).as_str()), (before.as_str(), name));
        // Declared again under the first name, it is another one, however alike.
        edit(&mut cb, src).await;
        let n = ns(&mut cb).await;
        assert_ne!(n[name], n[to], "{name}");
        assert_eq!((made(&cb, &n, name), made(&cb, &n, to)), (format!("{name}~2"), name.to_string()));
        assert_eq!(view(&mut cb, name).await, text.replace(to, name), "code never shows the number");
    }
}

#[tokio::test]
async fn an_edit_changes_a_renamed_type_and_not_its_name() {
    let mut cb = fresh().await;
    edit(&mut cb, "type User = { id: Text }\nfn who(u: User): Text { u.id }\nfn shown(u: User): Text { Show.show(u) }").await;
    rename(&mut cb, "User", "Person").await;
    let r = edit(&mut cb, "type Person = { id: Text, age: Int }").await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let n = ns(&mut cb).await;
    assert_eq!(made(&cb, &n, "Person"), "User");
    assert!(view(&mut cb, "who").await.starts_with("fn who(u: Person): Text"));
    // A second User with the same fields: neither passes for the other.
    edit(&mut cb, "type User = { id: Text, age: Int }\nfn login(u: User): Text { u.id }").await;
    let e = refused(&mut cb, "fn mixed(p: Person): Text { login(p) }").await;
    assert!(e.contains("expected `User`, found `Person`") && !e.contains('~'), "{e}");
    // Errors call a type what the code does.
    let e = refused(&mut cb, "fn f(p: Person): Text { p.name }").await;
    assert!(e.contains("`Person` has no field `name`") && e.contains("`Person` has fields `age` and `id`") && !e.contains("User"), "{e}");
    // A third, and one made after the second was renamed too.
    rename(&mut cb, "User", "Account").await;
    edit(&mut cb, "type User = { id: Text, age: Int }").await;
    let n = ns(&mut cb).await;
    assert_eq!(["Person", "Account", "User"].map(|x| made(&cb, &n, x)), ["User", "User~2", "User~3"]);
}

#[tokio::test]
async fn an_old_shape_named_by_its_hash_stays_the_same_type() {
    // How a row type is versioned: change it in place, then name the shape it had.
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    let v1 = ns(&mut cb).await["Note"].clone();
    edit(&mut cb, "type Note = { body: Text, title: Text }").await;
    rename(&mut cb, &v1, "NoteV1").await;
    edit(&mut cb, "fn up(n: NoteV1): Note { Note { body: n.body, title: \"\" } }\nfn down(n: Note): NoteV1 { NoteV1 { body: n.body } }\ntable notes: Table<Text, Note> { from NoteV1 up up down down }").await;
    let n = ns(&mut cb).await;
    assert_eq!(n["NoteV1"], v1);
    assert_eq!(["NoteV1", "Note", "notes"].map(|x| made(&cb, &n, x)), ["Note", "Note", "notes"]);
    let text = [view(&mut cb, "NoteV1").await, view(&mut cb, "Note").await, view(&mut cb, "notes").await].join("\n");
    assert!(edit(&mut cb, &text).await.noop);
}

#[tokio::test]
async fn a_new_table_under_an_old_name_is_another_table() {
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    rename(&mut cb, "notes", "archive").await;
    assert_eq!(view(&mut cb, "all").await, "fn all(): List<Note> / {Db<archive>} {\n  Table.rows(archive)\n}");
    let r = edit(&mut cb, "table notes: Table<Text, Note>\nfn fresh(): List<Note> / {Db<notes>} { Table.rows(notes) }").await;
    assert!(r.ops.iter().all(|o| matches!(o, PatchOp::Add { .. })), "nothing else changed: {:?}", r.ops);
    let n = ns(&mut cb).await;
    assert_eq!(["archive", "notes"].map(|x| made(&cb, &n, x)), ["notes", "notes~2"]);
    assert_eq!(["all", "fresh"].map(|x| effects(&cb, &n, x)), [["Db<notes>"], ["Db<notes~2>"]]);
    assert_eq!(view(&mut cb, "fresh").await, "fn fresh(): List<Note> / {Db<notes>} {\n  Table.rows(notes)\n}");
    // Each reads and saves back as it is, one by one and all at once.
    let all = ["all", "fresh", "archive", "notes"];
    let mut text = String::new();
    for name in all {
        let t = view(&mut cb, name).await;
        assert!(edit(&mut cb, &t).await.noop, "{name}");
        text += &(t + "\n");
    }
    assert!(edit(&mut cb, &text).await.noop);
    // An effect that names one table doesn't cover the other.
    let e = refused(&mut cb, "fn both(): Int / {Db<notes>} { Table.count(notes) + Table.count(archive) }").await;
    assert!(e.contains("`Db<archive>`") && !e.contains('~'), "{e}");
    let names = TableNames::new(&cb, &n);
    assert_eq!(names.effect("Db<notes~2>"), "Db<notes>");
    assert_eq!((names.grant("Db<notes~2>"), names.grant("Db<notes>")), ("Db<notes~2> (the table `notes`)".into(), "Db<notes> (the table `archive`)".into()));
    assert_eq!((names.grant("Db"), names.grant("Http<https://a.example>")), ("Db".into(), "Http<https://a.example>".into()));
}

#[tokio::test]
async fn an_effect_names_a_table_as_the_code_calls_it() {
    let mut cb = fresh().await;
    edit(&mut cb, "type Note = { body: Text }\ntable app.notes: Table<Text, Note>").await;
    // By its full name, and through an import, in the same edit as the table or a later one.
    edit(&mut cb, "fn a(): Int / {Db<app.notes>} { Table.count(app.notes) }").await;
    edit(&mut cb, "use app.{notes}\nfn b(): Int / {Db<notes>} { Table.count(notes) }").await;
    edit(&mut cb, "table tags: Table<Text, Int>\nfn c(): Int / {Db<tags>} { Table.count(tags) }").await;
    rename(&mut cb, "app.notes", "app.memos").await;
    edit(&mut cb, "use app.{memos}\nfn d(): Int / {Db<memos>} { Table.count(memos) }").await;
    let n = ns(&mut cb).await;
    assert_eq!(["a", "b", "c", "d"].map(|x| effects(&cb, &n, x)), [["Db<app.notes>"], ["Db<app.notes>"], ["Db<tags>"], ["Db<app.notes>"]]);
    assert!(view(&mut cb, "b").await.starts_with("fn b(): Int / {Db<app.memos>}"));
    // The effects of a function type go the same way.
    edit(&mut cb, "fn twice(f: fn(Int) -> Int / {Db<app.memos>}): Int / {Db<app.memos>} { f(1) + f(2) }").await;
    assert!(view(&mut cb, "twice").await.contains("f: fn(Int) -> Int / {Db<app.memos>}"));

    let e = refused(&mut cb, "fn x(): Int / {Db<app.notes>} { 1 }").await;
    assert!(e.contains("S0405") && e.contains("`Db<app.notes>` names no table"), "{e}");
    assert!(e.contains("the table that was made as `app.notes` is called `app.memos` now: write `Db<app.memos>`"), "{e}");
    let e = refused(&mut cb, "fn x(): Int / {Db<tag>} { 1 }").await;
    assert!(e.contains("did you mean `Db<tags>`?"), "{e}");
    let e = refused(&mut cb, "fn x(): Int / {Db<Note>} { 1 }").await;
    assert!(e.contains("`Db<Note>` names no table"), "{e}");
}

#[tokio::test]
async fn an_unused_effect_is_shown_as_it_is_written() {
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    rename(&mut cb, "notes", "memos").await;
    let src = "fn n(): Int / {Clock, Db<memos>} { Table.count(memos) }\nfn m(): Int / {Clock, Db<memos>} { Clock.now() }\n";
    let r = edit(&mut cb, src).await;
    let texts: Vec<String> = r.warnings.iter().map(|w| w["message"].as_str().unwrap().to_string()).collect();
    assert!(texts.contains(&"`m` declares `Db<memos>` but never performs it".to_string()), "{texts:?}");
    // The edit it offers keeps the effects that are left as they are written.
    let edits: Vec<&str> = r.warnings.iter().filter_map(|w| w["help"][0]["edits"][0]["text"].as_str()).collect();
    assert!(edits.contains(&"/ {Db<memos>}") && edits.contains(&"/ {Clock}"), "{edits:?}");
}

#[tokio::test]
async fn a_table_has_one_name() {
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    let h = ns(&mut cb).await["notes"].clone();
    let e = cb.edit("main", &request("", &[(&h, "copy")])).await.unwrap_err().to_json().to_string();
    assert!(e.contains("it is the table `notes`, and a table has one name") && e.contains("`shadow rename notes copy`"), "{e}");
    // One nobody has a name for any more can get one back, with its rows.
    cb.edit("main", &EditRequest { deletes: vec!["all".into(), "notes".into()], ..request("", &[]) }).await.unwrap();
    rename(&mut cb, &h, "found").await;
    let n = ns(&mut cb).await;
    assert_eq!((n["found"].as_str(), made(&cb, &n, "found").as_str()), (h.as_str(), "notes"));
}

#[tokio::test]
async fn a_table_renamed_differently_on_two_branches_can_be_made_two() {
    // Merged, it has both names (promote refuses that, see the server's tests) until one of them
    // is saved again: that is a new table, and the other keeps the rows.
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    cb.fork("main", "side").await.unwrap();
    rename(&mut cb, "notes", "jots").await;
    edit(&mut cb, "fn yours(): Int / {Db<jots>} { Table.count(jots) }").await;
    cb.edit("side", &request("", &[("notes", "memos")])).await.unwrap();
    cb.edit("side", &request("fn mine(): Int / {Db<memos>} { Table.count(memos) }", &[])).await.unwrap();
    cb.merge("side", "main", "human:me").await.unwrap();
    let n = ns(&mut cb).await;
    assert_eq!(n["memos"], n["jots"]);
    assert_eq!(TableNames::new(&cb, &n).of("notes"), ["jots", "memos"]);
    assert!(view(&mut cb, "mine").await.contains("Table.count(memos)"));
    assert!(view(&mut cb, "yours").await.contains("Table.count(jots)"));
    // What both branches had from before calls it what it was renamed to first.
    assert!(view(&mut cb, "all").await.contains("jots"));
    let text = view(&mut cb, "jots").await;
    let r = edit(&mut cb, &format!("{text}\nfn yours(): Int / {{Db<jots>}} {{ Table.count(jots) }}")).await;
    let n = ns(&mut cb).await;
    assert_eq!(["memos", "jots"].map(|x| made(&cb, &n, x)), ["notes", "jots"]);
    assert_eq!(["mine", "yours"].map(|x| effects(&cb, &n, x)), [["Db<notes>"], ["Db<jots>"]]);
    // What else reads `jots` says which effect it lacks now, by the names of today.
    let left: Vec<String> = r.todos.iter().map(|t| format!("{}: {}", t.name, t.error)).collect();
    assert!(left.len() == 1 && left[0].starts_with("all: ") && left[0].contains("`Db<jots>`"), "{left:?}");
}

#[tokio::test]
async fn a_merge_calls_a_table_what_the_other_branch_renamed_it_to() {
    let mut cb = fresh().await;
    edit(&mut cb, NOTES).await;
    cb.fork("main", "side").await.unwrap();
    cb.edit("side", &request("fn size(): Int / {Db<notes>} { Table.count(notes) }", &[])).await.unwrap();
    rename(&mut cb, "notes", "memos").await;
    cb.merge("side", "main", "human:me").await.unwrap();
    assert_eq!(view(&mut cb, "size").await, "fn size(): Int / {Db<memos>} {\n  Table.count(memos)\n}");
}
