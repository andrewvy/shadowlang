//! Who may look inside an opaque type is kept beside the names, not in the type: letting
//! someone in changes no hash, whoever is taken off can't look inside any more, and changes that
//! let different definitions in go together.

use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap, PatchOp};
use shadow_core::ast::Def;
use shadow_store::MemoryStore;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

fn request(src: &str) -> EditRequest {
    EditRequest { source: (!src.is_empty()).then(|| src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

async fn edit_on(cb: &mut Codebase, branch: &str, src: &str) -> EditResult {
    cb.edit(branch, &request(src)).await.unwrap_or_else(|e| panic!("{src}: {}", e.to_json()))
}

async fn edit(cb: &mut Codebase, src: &str) -> EditResult {
    edit_on(cb, "main", src).await
}

async fn rename(cb: &mut Codebase, from: &str, to: &str) -> EditResult {
    cb.edit("main", &EditRequest { renames: vec![(from.into(), to.into())], ..request("") }).await.unwrap()
}

/// What an edit that is refused says: the error as JSON (message, label, notes, help).
async fn refused(cb: &mut Codebase, src: &str) -> String {
    cb.edit("main", &request(src)).await.err().unwrap_or_else(|| panic!("{src}: was accepted")).to_json().to_string()
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// Who may look inside `ty` on `branch`, as its source says it.
async fn list(cb: &mut Codebase, branch: &str, ty: &str) -> Vec<String> {
    let ns = ns_of(cb, branch).await;
    let text = cb.view(&ns, ty).await.unwrap();
    let names = text.split_once("} for ").map(|(_, names)| names.split(", ").map(str::to_string).collect());
    names.unwrap_or_default()
}

/// The list the type is stored with itself.
async fn stored(cb: &mut Codebase, ty: &str) -> Vec<String> {
    let ns = ns_of(cb, "main").await;
    match &*cb.get_def(&ns[ty]).await.unwrap() {
        Def::Type(t) => t.opaque.clone().unwrap(),
        _ => panic!("{ty} is no type"),
    }
}

/// An edit's ops, one a line, without hashes.
fn ops(r: &EditResult) -> Vec<String> {
    let line = |o: &PatchOp| match o {
        PatchOp::Open { .. } | PatchOp::Close { .. } => o.line(),
        o => o.line().split("  ").next().unwrap().to_string(),
    };
    r.ops.iter().map(line).collect()
}

/// The conflicts a branch holds, by name.
async fn held(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.held(branch).await.unwrap().into_iter().map(|h| h.name).collect()
}

/// Applying a branch's changes from nothing gives the namespace the branch has.
async fn adds_up(cb: &mut Codebase, branch: &str) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let made = cb.materialize(&heads).await.unwrap();
    let hash = cb.put_ns(&made);
    assert_eq!(hash, ptr.ns, "{made:?}\n{:?}", ns_of(cb, branch).await);
}

const EMAIL: &str = "opaque type Email = { raw: Text } for email.make, email.show
fn email.make(raw: Text): Email { Email { raw: raw } }
fn email.show(e: Email): Text { e.raw }
fn greet(e: Email): Text { \"to \" ++ email.show(e) }
";
const HOST: &str = "fn email.host(e: Email): Text { Text.trim(e.raw) }";

fn email(friends: &str) -> String {
    format!("opaque type Email = {{ raw: Text }} for {friends}")
}

#[tokio::test]
async fn letting_someone_in_changes_no_hash() {
    let mut cb = fresh().await;
    let r = edit(&mut cb, EMAIL).await;
    assert_eq!(ops(&r), ["+ Email", "+ email.make", "+ email.show", "+ greet"], "a new type's list is part of its source");
    assert!(stored(&mut cb, "Email").await.is_empty());
    let before = ns_of(&mut cb, "main").await;

    let r = edit(&mut cb, &format!("{}\n{HOST}", email("email.show, email.make, email.host"))).await;
    assert_eq!(ops(&r), ["+ email.host", "+ email.host may look inside Email"]);
    let after = ns_of(&mut cb, "main").await;
    for n in ["Email", "email.make", "email.show", "greet"] {
        assert_eq!(before[n], after[n], "{n}");
    }
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.host", "email.make", "email.show"]);
    assert_ne!(r.base, r.result, "the namespace says who may look inside");

    // The same list in another order, or twice, is the same list.
    let r = edit(&mut cb, &email("email.make, email.host, email.show, email.make")).await;
    assert!(r.noop, "{:?}", r.ops);
    // The log says it, and the change that did it.
    let log = cb.log("main", 1).await.unwrap();
    assert!(serde_json::to_string(&log).unwrap().contains(r#"{"op":"open","type":"Email","by":"email.host"}"#));
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn whoever_is_not_on_the_list_does_not_look_inside() {
    let mut cb = fresh().await;
    edit(&mut cb, EMAIL).await;
    let e = refused(&mut cb, HOST).await;
    assert!(e.contains("S0326") && e.contains("only `email.make` and `email.show` may"), "{e}");

    // Taken off while it still looks inside: the edit says who, and what to do about it.
    let e = refused(&mut cb, &email("email.make")).await;
    assert!(e.contains("S0326") && e.contains("`email.show` is no longer on the list of `Email`, but still looks inside it"), "{e}");
    assert!(e.contains("opaque type Email = ... for email.make, email.show"), "{e}");
    // In an edit that writes it again, the check says where.
    let e = refused(&mut cb, &format!("{}\nfn email.show(e: Email): Text {{ e.raw ++ \"\" }}", email("email.make"))).await;
    assert!(e.contains("S0326") && e.contains("\"def\":\"email.show\""), "{e}");
    // One that no longer does is taken off.
    let r = edit(&mut cb, &format!("{}\nfn email.show(e: Email): Text {{ \"hidden\" }}", email("email.make"))).await;
    assert_eq!(ops(&r), ["~ email.show", "↻ greet", "- email.show may no longer look inside Email"]);
    let e = refused(&mut cb, "fn email.show(e: Email): Text { e.raw }").await;
    assert!(e.contains("S0326"), "{e}");
    // One that never did is taken off as it is.
    edit(&mut cb, &email("email.make, greet")).await;
    let r = edit(&mut cb, &email("email.make")).await;
    assert_eq!(ops(&r), ["- greet may no longer look inside Email"]);
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn a_list_stays_with_its_type() {
    let mut cb = fresh().await;
    edit(&mut cb, EMAIL).await;
    // Renaming a definition renames it on the list, and is no news about the type.
    let r = rename(&mut cb, "email.show", "email.text").await;
    assert_eq!(ops(&r), ["→ email.show renamed to email.text"]);
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.text"]);
    edit(&mut cb, "fn email.text(e: Email): Text { e.raw ++ \"!\" }").await;
    // Renaming the type keeps its list.
    rename(&mut cb, "Email", "Address").await;
    assert_eq!(list(&mut cb, "main", "Address").await, ["email.make", "email.text"]);
    // Other fields: another hash, the same list.
    let r = edit(
        &mut cb,
        "opaque type Address = { raw: Text, at: Int } for email.make, email.text\nfn email.make(raw: Text): Address { Address { raw: raw, at: 1 } }",
    )
    .await;
    assert_eq!(ops(&r), ["~ Address", "~ email.make", "↻ email.text", "↻ greet"]);
    assert_eq!(list(&mut cb, "main", "Address").await, ["email.make", "email.text"]);
    adds_up(&mut cb, "main").await;
    // A new type under the old name is another one, with a list of its own.
    edit(&mut cb, "opaque type Email = { raw: Text } for nobody").await;
    assert_eq!(list(&mut cb, "main", "Address").await, ["email.make", "email.text"]);
    assert_eq!(list(&mut cb, "main", "Email").await, ["nobody"]);
    // Open to all, then gone: no list is left behind.
    edit(&mut cb, "type Address = { raw: Text, at: Int }").await;
    cb.edit("main", &EditRequest { deletes: vec!["Email".into()], ..request("") }).await.unwrap();
    assert!(ns_of(&mut cb, "main").await.friends().is_empty());
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn a_type_that_was_open_can_be_closed() {
    let mut cb = fresh().await;
    edit(&mut cb, "type Email = { raw: Text }\nfn email.make(raw: Text): Email { Email { raw: raw } }\nfn peek(e: Email): Text { e.raw }").await;
    let open = ns_of(&mut cb, "main").await["Email"].clone();
    let r = edit(&mut cb, &email("email.make")).await;
    assert_eq!(ops(&r), ["~ Email", "↻ email.make"]);
    // What looks inside stays with the open type, as a to-do.
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["peek"]);
    assert_ne!(ns_of(&mut cb, "main").await["Email"], open);
    let e = refused(&mut cb, "fn spy(e: Email): Text { e.raw }").await;
    assert!(e.contains("S0326") && e.contains("only `email.make` may"), "{e}");
    adds_up(&mut cb, "main").await;
    edit(&mut cb, "type Email = { raw: Text }").await;
    assert_eq!(ns_of(&mut cb, "main").await["Email"], open);
}

#[tokio::test]
async fn a_type_stored_with_its_list_stays_the_type_it_is() {
    let mut cb = fresh().await;
    cb.edit("main", &EditRequest { lists_in_types: true, ..request(EMAIL) }).await.unwrap();
    assert_eq!(stored(&mut cb, "Email").await, ["email.make", "email.show"]);
    let before = ns_of(&mut cb, "main").await;
    assert!(before.friends().is_empty());

    // Written again as it is: nothing changes. With another list: only the list does.
    assert!(edit(&mut cb, &email("email.make, email.show")).await.noop);
    let r = edit(&mut cb, &format!("{}\n{HOST}", email("email.make, email.show, email.host"))).await;
    assert_eq!(ops(&r), ["+ email.host", "+ email.host may look inside Email"]);
    let after = ns_of(&mut cb, "main").await;
    assert_eq!(before["Email"], after["Email"]);
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.host", "email.make", "email.show"]);
    // Back to the list it is stored with: the namespace has nothing to add.
    edit(&mut cb, &format!("{}\nfn email.host(e: Email): Text {{ email.show(e) }}", email("email.make, email.show"))).await;
    assert!(ns_of(&mut cb, "main").await.friends().is_empty());
    // Nobody at all is a list too.
    edit(&mut cb, "opaque type Email = { raw: Text }\nfn email.make(raw: Text): Text { raw }\nfn email.show(e: Email): Text { \"\" }").await;
    assert_eq!(list(&mut cb, "main", "Email").await, Vec::<String>::new());
    assert_eq!(ns_of(&mut cb, "main").await["Email"], before["Email"]);
    edit(&mut cb, EMAIL).await;

    // Other fields make it another version, which leaves its list to the namespace.
    let r =
        edit(&mut cb, "opaque type Email = { raw: Text, at: Int } for email.make, email.show\nfn email.make(raw: Text): Email { Email { raw: raw, at: 1 } }")
            .await;
    assert!(!ops(&r).iter().any(|o| o.contains("look inside")), "{:?}", ops(&r));
    assert!(stored(&mut cb, "Email").await.is_empty());
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.show"]);
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn changes_that_let_different_definitions_in_go_together() {
    let mut cb = fresh().await;
    edit(&mut cb, EMAIL).await;
    for b in ["a", "b"] {
        cb.fork("main", b).await.unwrap();
    }
    edit_on(&mut cb, "a", &format!("{}\n{HOST}", email("email.make, email.show, email.host"))).await;
    let size = "fn email.size(e: Email): Text { \"size of \" ++ e.raw }";
    let r = edit_on(&mut cb, "b", &format!("{}\n{size}", email("email.make, email.show, email.size"))).await;
    let let_in = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    cb.merge("a", "main", "agent:a").await.unwrap();
    let r = cb.merge("b", "main", "agent:a").await.unwrap();
    assert_eq!(ops(&r), ["+ email.size", "+ email.size may look inside Email"]);
    assert_eq!((r.todos.len(), held(&mut cb, "main").await.len()), (0, 0));
    let all = ["email.host", "email.make", "email.show", "email.size"];
    assert_eq!(list(&mut cb, "main", "Email").await, all);
    adds_up(&mut cb, "main").await;
    // The other way round gives the same namespace.
    cb.merge("a", "b", "agent:a").await.unwrap();
    assert_eq!(cb.ns_hash_of("b").await.unwrap(), cb.ns_hash_of("main").await.unwrap());

    // Backing the change out takes its definition off again.
    let r = cb.back_out(&let_in, "main", false, "agent:a").await.unwrap();
    assert_eq!(ops(&r), ["- email.size", "- email.size may no longer look inside Email"]);
    adds_up(&mut cb, "main").await;
}

const PEEK: &str = "fn email.peek(e: Email): Text { e.raw ++ \"?\" }";

/// `main` with `email.peek` on the list, which doesn't look inside yet, and two branches of it.
async fn peek_on_two_branches() -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, EMAIL).await;
    edit(&mut cb, &format!("{}\nfn email.peek(e: Email): Text {{ \"\" }}", email("email.make, email.show, email.peek"))).await;
    for b in ["a", "b"] {
        cb.fork("main", b).await.unwrap();
    }
    cb
}

#[tokio::test]
async fn taking_someone_off_and_an_edit_that_looks_inside_are_a_conflict() {
    // Whichever is made first, and whichever is merged first.
    for (made, first, second) in [("a", "a", "b"), ("a", "b", "a"), ("b", "a", "b"), ("b", "b", "a")] {
        let mut cb = peek_on_two_branches().await;
        for branch in [made, if made == "a" { "b" } else { "a" }] {
            edit_on(&mut cb, branch, &if branch == "a" { email("email.make, email.show") } else { PEEK.into() }).await;
        }
        cb.merge(first, "main", "agent:a").await.unwrap();
        assert!(held(&mut cb, "main").await.is_empty());
        cb.merge(second, "main", "agent:a").await.unwrap();
        assert_eq!(held(&mut cb, "main").await, ["email.peek"]);
        assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.show"]);
        adds_up(&mut cb, "main").await;

        // Written again, it has to do without; or it goes back on the list.
        assert!(refused(&mut cb, PEEK).await.contains("S0326"));
        if first == "a" {
            edit(&mut cb, "fn email.peek(e: Email): Text { email.show(e) }").await;
        } else {
            edit(&mut cb, &format!("{}\n{PEEK}", email("email.make, email.show, email.peek"))).await;
        }
        assert!(held(&mut cb, "main").await.is_empty());
        adds_up(&mut cb, "main").await;
    }
}

#[tokio::test]
async fn a_conflict_is_not_settled_by_taking_its_name_off_a_list() {
    for settled in ["a", "b", "both"] {
        let mut cb = peek_on_two_branches().await;
        edit_on(&mut cb, "a", "fn email.peek(e: Email): Text { \"a\" }").await;
        edit_on(&mut cb, "b", "fn email.peek(e: Email): Text { \"b\" }").await;
        cb.merge("a", "main", "agent:a").await.unwrap();
        cb.merge("b", "main", "agent:a").await.unwrap();
        assert_eq!(held(&mut cb, "main").await, ["email.peek"]);
        let e = refused(&mut cb, &email("email.make, email.show")).await;
        assert!(e.contains("`email.peek` cannot be taken off the list of `Email`: it is held as a conflict"), "{e}");
        edit(&mut cb, &format!("{}\nfn email.peek(e: Email): Text {{ \"{settled}\" }}", email("email.make, email.show"))).await;
        assert!(held(&mut cb, "main").await.is_empty());
        adds_up(&mut cb, "main").await;
    }
}

#[tokio::test]
async fn a_change_brings_along_what_lets_its_code_look_inside() {
    let mut cb = fresh().await;
    edit(&mut cb, EMAIL).await;
    edit(&mut cb, "fn email.peek(e: Email): Text { \"\" }").await;
    cb.fork("main", "work").await.unwrap();
    edit_on(&mut cb, "work", &email("email.make, email.show, email.peek")).await;
    let r = edit_on(&mut cb, "work", PEEK).await;
    let peek = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let r = cb.pick(&peek, "main", "agent:a").await.unwrap();
    assert_eq!(ops(&r), ["~ email.peek", "+ email.peek may look inside Email"]);
    adds_up(&mut cb, "main").await;
    // One that says who may look inside does not need what the definition holds.
    cb.fork("main", "more").await.unwrap();
    edit_on(&mut cb, "more", "fn unrelated(): Int { 1 }\nfn greet(e: Email): Text { \"dear \" ++ email.show(e) }").await;
    let r = edit_on(&mut cb, "more", &email("email.make, email.show, email.peek, greet")).await;
    let open = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let r = cb.pick(&open, "main", "agent:a").await.unwrap();
    assert_eq!(ops(&r), ["+ greet may look inside Email"]);
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn whoever_two_changes_let_in_is_taken_off_for_good() {
    let mut cb = peek_on_two_branches().await;
    for b in ["a", "b"] {
        edit_on(&mut cb, b, &email("email.make, email.show, email.peek, greet")).await;
        cb.merge(b, "main", "agent:a").await.unwrap();
    }
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.peek", "email.show", "greet"]);
    // Taking it off answers both changes, so nothing merged later lets it in again.
    edit(&mut cb, &email("email.make, email.show, email.peek")).await;
    for b in ["a", "b"] {
        edit_on(&mut cb, b, &format!("fn {b}(): Int {{ 1 }}")).await;
        let r = cb.merge(b, "main", "agent:a").await.unwrap();
        assert_eq!(ops(&r), [format!("+ {b}")]);
    }
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.peek", "email.show"]);
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn a_type_made_again_has_only_the_list_it_is_given() {
    let mut cb = peek_on_two_branches().await;
    let gone = ["Email", "email.make", "email.show", "email.peek", "greet"].map(String::from).to_vec();
    cb.edit("main", &EditRequest { deletes: gone, ..request("") }).await.unwrap();
    // Another branch lets one more look inside the type that is gone here.
    edit_on(&mut cb, "a", &email("email.make, email.show, email.peek, greet")).await;
    edit(
        &mut cb,
        "opaque type Email = { raw: Text } for email.make\nfn email.make(raw: Text): Email { Email { raw: raw } }\nfn email.show(e: Email): Text { \"\" }",
    )
    .await;
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make"]);
    adds_up(&mut cb, "main").await;
    cb.merge("a", "main", "agent:a").await.unwrap();
    assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "greet"]);
    adds_up(&mut cb, "main").await;
}

/// What somebody does on a branch.
#[derive(Clone, Copy, Debug)]
enum Does {
    /// Declares `Email` with this list, and `email.show` so that it does without.
    TakesOffShow(&'static str),
    /// Declares it with this list.
    Lists(&'static str),
    Renames(&'static str, &'static str),
}

async fn does(cb: &mut Codebase, branch: &str, what: &[Does]) {
    for x in what {
        match x {
            Does::TakesOffShow(on) => edit_on(cb, branch, &format!("{}\nfn email.show(e: Email): Text {{ \"hidden\" }}", email(on))).await,
            Does::Lists(on) => edit_on(cb, branch, &email(on)).await,
            Does::Renames(from, to) => cb.edit(branch, &EditRequest { renames: vec![(from.to_string(), to.to_string())], ..request("") }).await.unwrap(),
        };
    }
}

#[tokio::test]
async fn a_list_is_of_definitions_whatever_the_other_side_calls_them() {
    use Does::*;
    let (off, look) = (TakesOffShow("email.make"), Lists("email.make, email.show, email.peek"));
    let to_text = Renames("email.show", "email.text");
    let cases: &[(&[Does], &[Does], &[&str])] = &[
        // Whoever is let in is let in by its new name, and nobody by the old one.
        (&[look], &[Renames("email.peek", "email.look")], &["email.look", "email.make", "email.show"]),
        (&[look], &[Renames("email.peek", "email.a"), Renames("email.a", "email.b")], &["email.b", "email.make", "email.show"]),
        // Whoever is taken off stays off: a new name lets nobody in.
        (&[off], &[to_text], &["email.make"]),
        (&[off], &[to_text, Renames("email.text", "email.label")], &["email.make"]),
        (&[off], &[to_text, Lists("email.make, email.text, email.peek")], &["email.make", "email.peek"]),
        (&[off, Lists("email.make, email.show")], &[to_text], &["email.make", "email.text"]),
        // Something else has the name by now.
        (&[off], &[to_text, Renames("email.peek", "email.show")], &["email.make"]),
        (&[look], &[to_text, Renames("email.peek", "email.show")], &["email.make", "email.show", "email.text"]),
        // By each of two new names, it is the same one.
        (&[to_text], &[Renames("email.show", "email.label")], &["email.label", "email.make", "email.text"]),
    ];
    for (one, other, list_after) in cases {
        for (first, second) in [("a", "b"), ("b", "a")] {
            let mut cb = fresh().await;
            edit(&mut cb, &format!("{EMAIL}\nfn email.peek(e: Email): Text {{ \"\" }}")).await;
            for (branch, what) in [("a", one), ("b", other)] {
                cb.fork("main", branch).await.unwrap();
                does(&mut cb, branch, what).await;
            }
            cb.merge(first, "main", "agent:a").await.unwrap();
            let r = cb.merge(second, "main", "agent:a").await.unwrap();
            let case = format!("{one:?} and {other:?}, {first} first");
            assert_eq!(list(&mut cb, "main", "Email").await, *list_after, "{case}");
            assert_eq!((r.todos.len(), held(&mut cb, "main").await.len()), (0, 0), "{case}: {:?}", r.todos);
            adds_up(&mut cb, "main").await;
            // It stays so whatever comes from there later, and an edit has the last word.
            for (i, on) in [list_after, &["email.make"][..]].into_iter().enumerate() {
                if i == 1 && *list_after != on {
                    let quiet = list_after.iter().filter(|n| **n != "email.make").map(|n| format!("\nfn {n}(e: Email): Text {{ \"\" }}"));
                    edit(&mut cb, &(email("email.make") + &quiet.collect::<String>())).await;
                }
                for b in ["a", "b"] {
                    edit_on(&mut cb, b, &format!("fn {b}(): Int {{ {i} }}")).await;
                    cb.merge(b, "main", "agent:a").await.unwrap();
                    assert_eq!(list(&mut cb, "main", "Email").await, *on, "{case}");
                }
            }
            adds_up(&mut cb, "main").await;
        }
    }
}

#[tokio::test]
async fn a_type_that_becomes_opaque_lets_in_what_has_another_name_elsewhere() {
    let plain = EMAIL.replace("opaque type", "type").replace(" for email.make, email.show", "");
    for (first, second) in [("a", "b"), ("b", "a")] {
        let mut cb = fresh().await;
        edit(&mut cb, &plain).await;
        cb.fork("main", "a").await.unwrap();
        cb.fork("main", "b").await.unwrap();
        does(&mut cb, "a", &[Does::Lists("email.make, email.show")]).await;
        does(&mut cb, "b", &[Does::Renames("email.show", "email.text")]).await;
        cb.merge(first, "main", "agent:a").await.unwrap();
        let r = cb.merge(second, "main", "agent:a").await.unwrap();
        assert_eq!((r.todos.len(), held(&mut cb, "main").await.len()), (0, 0));
        assert_eq!(list(&mut cb, "main", "Email").await, ["email.make", "email.text"]);
        adds_up(&mut cb, "main").await;
    }
}

/// Random edits and deletions of a few definitions, of a type's fields and of who is on its list,
/// on two branches: merged either way round they give one namespace, in which only
/// definitions on the list look inside. Any other is held as a conflict, or left as a to-do.
#[tokio::test]
async fn merges_never_let_anyone_in_unseen() {
    const NAMES: [&str; 4] = ["f", "g", "h", "k"];
    let (mut conflicts, mut clean, mut open) = (0, 0, 0);
    for round in 0..60u64 {
        let mut seed = round + 1;
        let mut next = |n: u64| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) % n) as usize
        };
        let body = |n: &str, looks: bool, k: usize| format!("fn {n}(t: T): Int {{ {} + {k} }}\n", if looks { "t.n" } else { "0" });
        let ty = |wide: bool, on: &[String]| format!("opaque type T = {{ n: Int{} }} for {}\n", if wide { ", m: Int" } else { "" }, on.join(", "));
        let mk = |wide: bool| format!("fn mk(): T {{ T {{ n: 1{} }} }}\n", if wide { ", m: 2" } else { "" });
        let mut cb = fresh().await;
        edit(&mut cb, &format!("{}{}{}{}", ty(false, &["f".into(), "mk".into()]), mk(false), body("f", true, 0), body("g", false, 1))).await;
        cb.fork("main", "a").await.unwrap();
        cb.fork("main", "b").await.unwrap();
        for _ in 0..10 {
            let (branch, other) = if next(2) == 0 { ("a", "b") } else { ("b", "a") };
            let ns = ns_of(&mut cb, branch).await;
            let mut on = list(&mut cb, branch, "T").await;
            let wide = cb.view(&ns, "T").await.unwrap().contains("m: Int");
            let (here, free): (Vec<&str>, Vec<&str>) = NAMES.iter().partition(|n| ns.contains_key(**n));
            let n = here.get(next(here.len().max(1) as u64)).copied().unwrap_or("mk");
            let to = free.get(next(free.len().max(1) as u64)).copied();
            let mut req = request("");
            match next(8) {
                0 | 1 if n != "mk" => {
                    let listed = on.iter().any(|x| x == n);
                    on.retain(|x| x != n);
                    if !listed {
                        on.push(n.into());
                    }
                    let src = if next(2) == 0 || listed { body(n, !listed && next(2) == 0, next(3)) } else { String::new() };
                    req = request(&(ty(wide, &on) + &src));
                }
                2 | 3 if n != "mk" => req = request(&body(n, on.iter().any(|x| x == n) && next(3) > 0, next(3))),
                5 if n != "mk" => req.deletes = vec![n.into()],
                6 if to.is_some() => req = request(&body(to.unwrap(), on.iter().any(|x| x == to.unwrap()), next(3))),
                7 if next(2) == 0 => req = request(&(ty(!wide, &on) + &mk(!wide))),
                _ => {
                    cb.merge(other, branch, "agent:a").await.unwrap();
                    if held(&mut cb, branch).await.is_empty() {
                        continue;
                    }
                    break;
                }
            }
            // Refused where it would settle a conflict without a word, or where a to-do is in the way.
            let _ = cb.edit(branch, &req).await;
        }
        cb.fork("b", "ab").await.unwrap();
        cb.fork("a", "ba").await.unwrap();
        cb.merge("a", "ab", "agent:a").await.unwrap();
        cb.merge("b", "ba", "agent:a").await.unwrap();
        let on = list(&mut cb, "ab", "T").await;
        let held_there = held(&mut cb, "ab").await;
        assert_eq!((&on, &held_there), (&list(&mut cb, "ba", "T").await, &held(&mut cb, "ba").await), "round {round}");
        if held_there.is_empty() {
            assert_eq!(ns_of(&mut cb, "ab").await, ns_of(&mut cb, "ba").await, "round {round}");
            adds_up(&mut cb, "ab").await;
        }

        let ns = ns_of(&mut cb, "ab").await;
        for n in NAMES.iter().filter(|n| ns.contains_key(**n)) {
            let inside = cb.view(&ns, n).await.unwrap().contains("t.n");
            let seen = held_there.iter().any(|h| h == n);
            assert!(!inside || on.iter().any(|x| x == n) || seen, "round {round}: {n} looks inside, and only {on:?} may (held: {held_there:?})");
            open += usize::from(inside);
        }
        conflicts += held_there.len();
        clean += usize::from(held_there.is_empty());
    }
    assert!(conflicts > 5 && clean > 5 && open > 5, "{conflicts} conflicts, {clean} merges without, {open} that look inside");
}

/// A definition that may use `T`, in a version.
struct User {
    name: String,
    /// The number that it keeps whatever it is called.
    id: u64,
    /// Its code looks inside `T`.
    looks: bool,
    /// It is on the list of `T`.
    listed: bool,
}

async fn users(cb: &mut Codebase, branch: &str) -> Vec<User> {
    let (ns, on) = (ns_of(cb, branch).await, list(cb, branch, "T").await);
    let mut out = vec![];
    for name in ns.keys().filter(|n| n.starts_with("d.")).cloned() {
        let text = cb.view(&ns, &name).await.unwrap();
        let id = text.split(|c: char| !c.is_ascii_digit()).filter_map(|w| w.parse().ok()).find(|n| *n >= 1000).unwrap();
        out.push(User { id, looks: text.contains("t.n"), listed: on.contains(&name), name });
    }
    out
}

/// Two branches rename definitions, delete them, let them look inside a type and take them off, and
/// are merged now and then. A definition is on the list where one side let it in, and not where one
/// took it off and none let it in, whatever it is called by then. `LISTS_SEED=1000 LISTS_COUNT=500`
/// tries others.
#[tokio::test]
async fn a_new_name_lets_nobody_in() {
    let of = |v: &str, d: u64| std::env::var(v).map_or(d, |v| v.parse().unwrap());
    let (first, count) = (of("LISTS_SEED", 0), of("LISTS_COUNT", 80));
    let (mut clean, mut crossed, mut kept) = (0, 0, 0);
    for round in first..first + count {
        let mut seed = round + 7;
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((seed >> 33) % n as u64) as usize
        };
        let body = |n: &str, looks: bool, id: u64| format!("fn {n}(t: T): Int {{ {} + {id} }}\n", if looks { "t.n" } else { "0" });
        let ty = |on: Vec<&str>| format!("opaque type T = {{ n: Int }} for {}\n", on.join(", "));
        let mut cb = fresh().await;
        let (mut last_id, mut fresh_name) = (1003, 0);
        edit(&mut cb, &[ty(vec!["d.a", "d.b"]), body("d.a", true, 1000), body("d.b", true, 1001), body("d.c", false, 1002), body("d.d", false, 1003)].concat())
            .await;
        for b in ["a", "b"] {
            cb.fork("main", b).await.unwrap();
        }
        // What was said of whom, each with all that was known there of what others had said. And how much of
        // that each branch has.
        let mut said: Vec<(u64, bool, BTreeSet<usize>)> = vec![(1000, true, BTreeSet::new()), (1001, true, BTreeSet::new())];
        let mut has = BTreeMap::from([("a", BTreeSet::from([0, 1])), ("b", BTreeSet::from([0, 1]))]);
        // Those that got a name that not both know of. And those that somebody deleted, or that each
        // side called something else: of such, a copy may be left, which keeps what it needs.
        let (mut renamed, mut copied) = (BTreeSet::new(), BTreeSet::new());
        for step in 0..14 {
            let (branch, other) = if next(2) == 0 { ("a", "b") } else { ("b", "a") };
            let all = users(&mut cb, branch).await;
            let User { name: n, id, looks, listed } = &all[next(all.len())];
            let on = |with: Option<&str>| ty(all.iter().filter(|d| d.listed && d.name != *n).map(|d| d.name.as_str()).chain(with).collect());
            fresh_name += 1;
            let to = if next(3) == 0 { "d.a".to_string() } else { format!("d.x{fresh_name}") };
            let (what, says) = match next(if step == 13 { 1 } else { 9 }) {
                0 => {
                    let r = cb.merge(other, branch, "agent:a").await.unwrap();
                    if !held(&mut cb, branch).await.is_empty() {
                        break;
                    }
                    adds_up(&mut cb, branch).await;
                    let all = users(&mut cb, branch).await;
                    copied.extend(all.iter().map(|d| d.id).filter(|id| all.iter().filter(|d| d.id == *id).count() > 1));
                    let came: BTreeSet<usize> = has[other].difference(&has[branch]).copied().collect();
                    has.get_mut(branch).unwrap().extend(&came);
                    for User { name, id, looks, listed } in &all {
                        let of: Vec<usize> = has[branch].iter().copied().filter(|i| said[*i].0 == *id).collect();
                        let may = of.iter().any(|i| said[*i].1 && !of.iter().any(|o| said[*o].2.contains(i)));
                        let case = format!("round {round}, step {step}: {name} ({id}), {said:?}, {has:?}, {:?}", r.todos);
                        assert!(*listed == may || copied.contains(id), "{case}");
                        assert!(*listed || !looks || r.todos.iter().any(|t| t.name == *name), "{case}");
                        crossed += usize::from(of.iter().any(|i| came.contains(i)) && renamed.contains(id));
                        kept += usize::from(*listed && !may);
                    }
                    clean += 1;
                    if r.todos.is_empty() { continue } else { break }
                }
                1 | 2 if *listed => (request(&(on(None) + &body(n, false, *id))), Some(false)),
                3 if *listed => (EditRequest { deletes: vec![n.clone()], ..request(&on(None)) }, Some(false)),
                1..=3 => (request(&(on(Some(n)) + &body(n, next(2) == 0, *id))), Some(true)),
                4 => {
                    last_id += 1;
                    (request(&body(&format!("d.x{fresh_name}"), false, last_id)), None)
                }
                5 => (request(&body(n, *listed && !looks, *id)), None),
                _ if all.iter().all(|d| d.name != to) => {
                    renamed.insert(*id);
                    (EditRequest { renames: vec![(n.clone(), to)], ..request("") }, None)
                }
                _ => continue,
            };
            if cb.edit(branch, &what).await.is_ok() {
                copied.extend((!what.deletes.is_empty()).then_some(*id));
                if let Some(open) = says {
                    said.push((*id, open, has[branch].clone()));
                    has.get_mut(branch).unwrap().insert(said.len() - 1);
                }
            }
        }
    }
    assert!(clean > 60 && crossed > 60 && kept > 0, "{clean} merges, {crossed} times one said something of what had another name, {kept} copies kept theirs");
}
