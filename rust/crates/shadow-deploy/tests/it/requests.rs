//! Merge requests: open, comment, mark, revise, merge and close, against a store in memory.

use crate::away::{Away, no_answer};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::comments::{self, About, Comment};
use shadow_deploy::requests::{self, Opening, Request, Revision};
use shadow_store::MemoryStore;
use std::sync::Arc;

pub async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb
}

/// An edit at a time of its own: changes made in the same millisecond go in the order of their ids.
pub async fn edit(cb: &mut Codebase, branch: &str, src: &str, intent: &str, author: &str) {
    tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    let req = EditRequest { source: Some(src.into()), author: author.into(), intent: intent.into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

const BASE: &str = "fn f(): Int { 1 }\nfn g(): Int { 2 }\nfn c(): Int { f() + g() }\n";

pub fn say(who: &str, text: &str) -> Comment {
    Comment::by(who, None, text)
}

pub fn opening(source: &str, title: &str) -> Opening {
    Opening { source: source.into(), target: "main".into(), title: title.into(), description: "Why it helps".into() }
}

#[tokio::test]
async fn a_request_shows_what_it_brings_and_merges_exactly_that() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "ten").await.unwrap();
    edit(&mut cb, "ten", "fn f(): Int { 10 }", "Ten instead of one", "agent:claude").await;

    let r = requests::open(&mut cb, &opening("ten", "Make f ten"), "agent:claude", Some("human:ada")).await.unwrap();
    assert_eq!((r.n, r.state.as_str(), r.responsible.as_deref()), (1, "open", Some("human:ada")));
    // Numbers go up.
    cb.fork("main", "other").await.unwrap();
    edit(&mut cb, "other", "fn g(): Int { 20 }", "Twenty", "human:ada").await;
    let r2 = requests::open(&mut cb, &opening("other", "Make g twenty"), "human:ada", None).await.unwrap();
    assert_eq!(r2.n, 2);

    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(v.changes.len(), 1);
    assert_eq!(v.changes[0].intent, "Ten instead of one");
    assert!(v.mergeable, "{:?}", v.blocked);
    assert_eq!(v.source_moved, Some(false));
    // f was written; c follows it.
    let f = v.names.iter().find(|n| n.name == "f").unwrap();
    assert!(!f.derived);
    assert!(f.lines.iter().any(|l| l.op == "-" && l.text.contains('1')) && f.lines.iter().any(|l| l.op == "+" && l.text.contains("10")));
    let c = v.names.iter().find(|n| n.name == "c").unwrap();
    assert!(c.derived);
    assert_eq!(v.names[0].name, "f");

    // Comments, in order, and a mark.
    let why = Comment { name: Some("f".into()), hash: f.after.clone(), line: Some(2), quote: Some("  10".into()), ..say("human:ada", "Why ten?") };
    requests::comment(cb.store.as_ref(), 1, why).await.unwrap();
    requests::comment(cb.store.as_ref(), 1, say("agent:claude", "The tests want it")).await.unwrap();
    assert!(requests::comment(cb.store.as_ref(), 1, say("human:ada", "  ")).await.is_err());
    // A line belongs to a definition, and counts from 1.
    for (name, line) in [(None, Some(2)), (f.after.clone(), Some(0))] {
        let c = Comment { name: name.clone(), hash: name, line, ..say("human:ada", "Where?") };
        assert!(requests::comment(cb.store.as_ref(), 1, c).await.is_err());
    }
    requests::looks_good(cb.store.as_ref(), 1, "human:ada").await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(v.comments.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), vec!["Why ten?", "The tests want it"]);
    assert_eq!((v.comments[0].name.as_deref(), v.comments[0].line, v.comments[0].quote.as_deref()), (Some("f"), Some(2), Some("  10")));
    assert_eq!(v.request.looks_good, vec!["human:ada"]);

    // A later edit on the branch isn't offered until the request is revised.
    edit(&mut cb, "ten", "fn g(): Int { 3 }", "And g three", "agent:claude").await;
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(v.source_moved, Some(true));
    assert_eq!(v.changes.len(), 1);
    let (merged, e) = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert_eq!(merged.state, "merged");
    assert!(e.is_some());
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let ten = cb.get_ns(&cb.ns_hash_of("ten").await.unwrap()).await.unwrap();
    assert_eq!(main.get("f"), ten.get("f"));
    assert_ne!(main.get("g"), ten.get("g"));

    // Once merged it shows what it brought, and can't merge or close again.
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(v.changes.len(), 1);
    assert!(v.names.iter().any(|n| n.name == "f"));
    assert!(!v.mergeable);
    assert!(requests::merge(&mut cb, None, 1, "human:ada").await.is_err());
    assert!(requests::close(cb.store.as_ref(), 1, "human:ada").await.is_err());

    let open = requests::list(cb.store.as_ref(), Some("open")).await.unwrap();
    assert_eq!(open.iter().map(|r| r.n).collect::<Vec<_>>(), vec![2]);
    let all = requests::list(cb.store.as_ref(), None).await.unwrap();
    assert_eq!(all.iter().map(|r| r.n).collect::<Vec<_>>(), vec![2, 1]);
}

#[tokio::test]
async fn a_request_shows_tests_apart_and_marks_the_words_that_changed() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn total(a: Int, b: Int): Int { a + b }\ntest totalAdds { total(1, 2) == 3 }\n", "base", "human:ada").await;
    cb.fork("main", "more").await.unwrap();
    edit(
        &mut cb,
        "more",
        "fn total(a: Int, b: Int): Int { a + b + 1 }\nfn fixture.pair(): Int { 4 }\ntest totalAdds { total(1, 2) == 4 }\ntest totalOfPair { total(fixture.pair(), 0) == 5 }\n",
        "Add one",
        "agent:claude",
    )
    .await;
    requests::open(&mut cb, &opening("more", "Add one"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    let kinds: Vec<(&str, &str, bool)> = v.names.iter().map(|n| (n.name.as_str(), n.kind.as_str(), n.for_tests)).collect();
    assert!(kinds.contains(&("total", "fn", false)), "{kinds:?}");
    assert!(kinds.contains(&("totalAdds", "test", true)) && kinds.contains(&("totalOfPair", "test", true)), "{kinds:?}");
    assert!(kinds.contains(&("fixture.pair", "fn", true)), "{kinds:?}");
    // The rewritten line says which words changed, on both sides.
    let total = v.names.iter().find(|n| n.name == "total").unwrap();
    let changed = |op: &str| -> String {
        let l = total.lines.iter().find(|l| l.op == op).unwrap();
        l.parts.iter().filter(|p| p.changed).map(|p| p.text.as_str()).collect()
    };
    assert_eq!((changed("-"), changed("+")), (String::new(), "+ 1".to_string()));
    // Tests that reach what it changes, and none for the tests themselves.
    assert_eq!(total.tested_by.names().collect::<Vec<_>>(), ["totalAdds", "totalOfPair"]);
    assert!(v.names.iter().find(|n| n.name == "totalAdds").unwrap().tested_by.is_empty());
    // Its type didn't change.
    assert!(total.sig.is_empty() && total.effects_added.is_empty());
    // The review screen lists tests after the code.
    let screen = requests::review_text(&v);
    let (code, tests) = screen.split_once("\nTests\n").expect(&screen);
    assert!(code.contains("~ total") && code.contains("tested by totalAdds, totalOfPair") && !code.contains("~ totalAdds"), "{screen}");
    assert!(tests.contains("~ totalAdds") && tests.contains("+ totalOfPair") && tests.contains("+ fixture.pair"), "{screen}");
}

#[tokio::test]
async fn a_request_shows_renames_type_changes_and_new_effects() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn area(w: Int): Int { w * w }\nfn twice(n: Int): Int { n * 2 }\nfn show(): Int { twice(area(3)) }\n", "base", "human:ada").await;
    cb.fork("main", "next").await.unwrap();
    let rename =
        EditRequest { author: "agent:claude".into(), intent: "Name it double".into(), renames: vec![("twice".into(), "double".into())], ..Default::default() };
    cb.edit("next", &rename).await.unwrap();
    edit(
        &mut cb,
        "next",
        "fn area(w: Int, h: Int): Int / {Log} { Log.info(\"area\"); w * h }\nfn show(): Int / {Log} { double(area(3, 4)) }\n",
        "Rectangles",
        "agent:claude",
    )
    .await;
    // A rename after its dependencies moved: the hash differs, the change says it was renamed.
    let rename =
        EditRequest { author: "agent:claude".into(), intent: "Name it display".into(), renames: vec![("show".into(), "display".into())], ..Default::default() };
    cb.edit("next", &rename).await.unwrap();
    requests::open(&mut cb, &opening("next", "Rectangles"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    let display = v.names.iter().find(|n| n.name == "display").unwrap();
    assert_eq!(display.renamed_from.as_deref(), Some("show"));
    assert_ne!(display.before, display.after);
    assert!(!v.names.iter().any(|n| n.name == "show"));
    let names: Vec<&str> = v.names.iter().map(|n| n.name.as_str()).collect();
    // One entry for the rename, under its new name; the old name isn't listed as removed.
    let double = v.names.iter().find(|n| n.name == "double").unwrap_or_else(|| panic!("{names:?}"));
    assert_eq!(double.renamed_from.as_deref(), Some("twice"));
    assert_eq!(double.before, double.after);
    assert!(!names.contains(&"twice"), "{names:?}");
    // A changed type shows as its own diff, and a new effect is named.
    let area = v.names.iter().find(|n| n.name == "area").unwrap();
    assert!(area.sig.iter().any(|l| l.op == "-") && area.sig.iter().any(|l| l.op == "+" && l.text.contains("Log")), "{:?}", area.sig);
    assert_eq!(area.effects_added, ["Log"]);
    assert!(area.effects_removed.is_empty() && area.tested_by.is_empty());
}

/// Two names for one body: calling the other one is a change like any, though no hash moves.
#[tokio::test]
async fn a_request_shows_code_that_calls_the_same_code_by_another_name() {
    let mut cb = fresh().await;
    let base = "fn pageSize(): Int { 20 }\nfn maxTags(): Int { 20 }\nfn rows(): Int { pageSize() }\nfn tags(): Int { pageSize() }\n";
    edit(&mut cb, "main", base, "base", "human:ada").await;
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "b", "fn tags(): Int { maxTags() }", "Tags have a limit of their own", "agent:claude").await;
    requests::open(&mut cb, &opening("b", "Limit tags apart"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    let [tags] = &v.names[..] else { panic!("{:?}", v.names.iter().map(|n| &n.name).collect::<Vec<_>>()) };
    assert_eq!((tags.name.as_str(), tags.derived), ("tags", false));
    assert_eq!(tags.before, tags.after);
    let line = |op: &str| tags.lines.iter().filter(|l| l.op == op).map(|l| l.text.trim()).collect::<Vec<_>>();
    assert_eq!((line("-"), line("+")), (vec!["pageSize()"], vec!["maxTags()"]));
    // Merged, it follows the name it calls now.
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let before = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    edit(&mut cb, "main", "fn maxTags(): Int { 5 }", "Fewer tags", "human:ada").await;
    let after = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let moved: Vec<&String> = after.iter().filter(|(n, h)| before[*n] != **h).map(|(n, _)| n).collect();
    assert_eq!(moved, ["maxTags", "tags"]);
}

#[tokio::test]
async fn revising_offers_the_branch_again_and_clears_marks() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "b", "fn f(): Int { 10 }", "ten", "agent:claude").await;
    requests::open(&mut cb, &opening("b", "Ten"), "agent:claude", None).await.unwrap();
    requests::looks_good(cb.store.as_ref(), 1, "human:ada").await.unwrap();
    assert!(requests::revise(&mut cb, 1, "agent:claude", None).await.is_err(), "nothing new to offer");
    edit(&mut cb, "b", "fn g(): Int { 20 }", "twenty", "agent:claude").await;
    let r = requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    assert_eq!(r.revisions.len(), 2);
    assert!(r.looks_good.is_empty());
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(v.changes.len(), 2);
    assert_eq!(v.source_moved, Some(false));
}

#[tokio::test]
async fn a_request_offers_only_what_its_branch_adds() {
    let intents = |v: &requests::View| v.changes.iter().map(|c| c.intent.clone()).collect::<Vec<_>>();
    let mut cb = fresh().await;
    for name in ["one", "two", "three"] {
        edit(&mut cb, "main", &format!("fn {name}(): Int {{ 1 }}"), name, "human:ada").await;
    }
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "b", "fn four(): Int { 1 }", "four", "agent:claude").await;
    let r = requests::open(&mut cb, &opening("b", "Four"), "agent:claude", None).await.unwrap();
    assert_eq!(r.revisions[0].heads.len(), 1, "{:?}", r.revisions[0]);

    // What main gives up in the meantime stays out, though the branch has it still.
    let two = cb.changes("main", 100).await.unwrap().changes.into_iter().find(|c| c.intent == "two").unwrap();
    cb.back_out(&two.id, "main", false, "human:ada").await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!((intents(&v), v.source_moved), (vec!["four".to_string()], Some(false)));
    assert!(requests::revise(&mut cb, 1, "agent:claude", None).await.is_err(), "the branch did nothing since");

    // Nor is what the branch takes from main something new to offer.
    edit(&mut cb, "main", "fn five(): Int { 1 }", "five", "human:ada").await;
    let five = cb.changes("main", 100).await.unwrap().changes.into_iter().find(|c| c.intent == "five").unwrap();
    cb.pick(&five.id, "b", "agent:claude").await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(intents(&v), ["four"]);

    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(main.keys().map(String::as_str).collect::<Vec<_>>(), ["five", "four", "one", "three"]);
}

/// Taking a change back is something to offer, and what main took back stays out of it when a
/// request comes from a branch that still has it.
#[tokio::test]
async fn a_request_takes_a_change_back() {
    let intents = |v: &requests::View| v.changes.iter().map(|c| c.intent.clone()).collect::<Vec<_>>();
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    edit(&mut cb, "main", "fn f(): Int { 10 }", "ten", "agent:claude").await;
    let ten = cb.changes("main", 1).await.unwrap().changes.remove(0).id;
    for branch in ["undo", "older"] {
        cb.fork("main", branch).await.unwrap();
    }
    cb.back_out(&ten, "undo", false, "agent:claude").await.unwrap();
    requests::open(&mut cb, &opening("undo", "Not ten after all"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!(intents(&v), ["Back out \"ten\""]);
    assert_eq!(v.names.iter().map(|n| (n.name.as_str(), n.derived)).collect::<Vec<_>>(), [("f", false), ("c", true)]);
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();

    edit(&mut cb, "older", "fn h(): Int { f() }", "h", "agent:claude").await;
    requests::open(&mut cb, &opening("older", "One more"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 2).await.unwrap();
    assert_eq!((intents(&v), v.names.iter().map(|n| n.name.as_str()).collect::<Vec<_>>()), (vec!["h".to_string()], vec!["h"]));
    requests::merge(&mut cb, None, 2, "human:ada").await.unwrap();
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(cb.view(&main, "f").await.unwrap(), "fn f(): Int {\n  1\n}");
}

/// It lists every change of the branch that no other depends on, also those that main has, and
/// not the patch the branch was at.
#[tokio::test]
async fn a_request_that_an_older_client_opened_is_read_the_same() {
    let mut cb = fresh().await;
    for name in ["one", "two"] {
        edit(&mut cb, "main", &format!("fn {name}(): Int {{ 1 }}"), name, "human:ada").await;
    }
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "b", "fn three(): Int { 1 }", "three", "agent:claude").await;
    let mut r = requests::open(&mut cb, &opening("b", "Three"), "agent:claude", None).await.unwrap();
    let (b, _) = cb.get_branch("b").await.unwrap().unwrap();
    r.revisions[0] = Revision { heads: cb.branch_set(&b).await.unwrap().heads, patch: None, ..r.revisions[0].clone() };
    assert_eq!(r.revisions[0].heads.len(), 3);
    let at = cb.store.get("requests/1").await.unwrap().unwrap().etag;
    cb.store.put_if_match("requests/1", &json!(r).to_string(), Some(&at)).await.unwrap().unwrap();

    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert_eq!((v.changes.len(), v.source_moved), (1, Some(false)));
    assert!(requests::revise(&mut cb, 1, "agent:claude", None).await.is_err());
    edit(&mut cb, "b", "fn four(): Int { 1 }", "four", "agent:claude").await;
    assert_eq!(requests::view(&mut cb, None, 1).await.unwrap().source_moved, Some(true));
    let r = requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    assert_eq!(r.revisions[1].heads.len(), 2);
    assert_eq!(requests::view(&mut cb, None, 1).await.unwrap().changes.len(), 2);
}

#[tokio::test]
async fn a_name_changed_two_ways_blocks_the_merge_until_it_is_settled() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "main", "fn f(): Int { 5 }", "five", "human:ada").await;
    edit(&mut cb, "b", "fn f(): Int { 10 }", "ten", "agent:claude").await;
    requests::open(&mut cb, &opening("b", "Ten"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert!(!v.mergeable);
    assert_eq!(v.held.len(), 1);
    assert_eq!(v.held[0].name, "f");
    assert_eq!(v.blocked.as_deref().unwrap(), "f is changed two ways; `shadow merge main b`, then edit it on b to settle it");
    let e = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap_err();
    assert!(e.message().contains("can't merge yet"), "{}", e.message());
    // Main is untouched.
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert!(cb.view(&main, "f").await.unwrap().contains('5'));
    // What it says settles it.
    cb.merge("main", "b", "agent:claude").await.unwrap();
    edit(&mut cb, "b", "fn f(): Int { 15 }", "both", "agent:claude").await;
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    assert!(requests::view(&mut cb, None, 1).await.unwrap().mergeable);
}

/// Code that `main` left on an older version of a type is no reason for a request to wait. The one
/// that mends it shows what follows.
#[tokio::test]
async fn what_the_target_left_behind_blocks_no_request() {
    let mut cb = fresh().await;
    let users = "type User = { name: Text }\nfn label(u: User): Text { u.name }\nfn page(u: User): Text { label(u) }\nfn one(): Int { 1 }";
    edit(&mut cb, "main", users, "Users", "human:ada").await;
    edit(&mut cb, "main", "type User = { nick: Text }", "Nicks", "human:ada").await;
    for (branch, src) in [("two", "fn one(): Int { 2 }"), ("mend", "fn label(u: User): Text { u.nick }")] {
        cb.fork("main", branch).await.unwrap();
        edit(&mut cb, branch, src, branch, "agent:claude").await;
        requests::open(&mut cb, &opening(branch, branch), "agent:claude", None).await.unwrap();
    }
    for (n, brings) in [(1, &[("one", false)][..]), (2, &[("label", false), ("page", true)])] {
        let v = requests::view(&mut cb, None, n).await.unwrap();
        assert!(v.mergeable && v.todos.is_empty(), "{:?}", v.blocked);
        assert_eq!(v.names.iter().map(|n| (&*n.name, n.derived)).collect::<Vec<_>>(), brings);
        let (_, e) = requests::merge(&mut cb, None, n, "human:ada").await.unwrap();
        assert!(e.unwrap().todos.is_empty());
    }
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(cb.view(&main, "page").await.unwrap(), "fn page(u: User): Text {\n  label(u)\n}");
}

#[tokio::test]
async fn a_request_that_cannot_be_applied_says_why() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "trait Says<a> { fn says(x: a): Text }\ntype Dog = Dog", "base", "human:ada").await;
    cb.fork("main", "b").await.unwrap();
    // The two impls have different names, so it is no conflict over one.
    let hound = EditRequest { renames: vec![("Dog".into(), "Hound".into())], author: "human:ada".into(), intent: "hounds".into(), ..Default::default() };
    cb.edit("main", &hound).await.unwrap();
    edit(&mut cb, "main", "impl Says<Hound> { fn says(_h: Hound): Text { \"woof\" } }", "woof", "human:ada").await;
    edit(&mut cb, "b", "impl Says<Dog> { fn says(_d: Dog): Text { \"WOOF\" } }", "loud", "agent:claude").await;
    requests::open(&mut cb, &opening("b", "Loud dogs"), "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    assert!(!v.mergeable && v.names.is_empty());
    assert_eq!(v.changes.iter().map(|c| c.intent.as_str()).collect::<Vec<_>>(), ["loud"]);
    assert!(v.blocked.as_deref().unwrap().starts_with("two impls of the same trait for one type"), "{:?}", v.blocked);
    assert!(requests::merge(&mut cb, None, 1, "human:ada").await.is_err());
}

#[tokio::test]
async fn a_request_without_a_title_says_what_its_only_change_does() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "b").await.unwrap();
    edit(&mut cb, "b", "fn f(): Int { 10 }", "Make f ten", "agent:claude").await;
    let r = requests::open(&mut cb, &opening("b", "  "), "agent:claude", None).await.unwrap();
    assert_eq!(r.title, "Make f ten");

    // A branch is offered once. What a person rejected isn't offered again as it was.
    let e = requests::open(&mut cb, &opening("b", "Once more"), "agent:claude", None).await.unwrap_err();
    assert_eq!(e.message(), "'b' is offered for main already, as request #1");
    assert_eq!(e.detail["request"], 1);
    requests::reject(cb.store.as_ref(), 1, say("human:ada", "Nine is enough")).await.unwrap();
    let e = requests::open(&mut cb, &opening("b", "Once more"), "agent:claude", None).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message()), ("rejected", "human:ada rejected request #1: Nine is enough".to_string()));

    // Several changes need a title of their own, and the refusal says what they are.
    edit(&mut cb, "b", "fn g(): Int { 20 }", "Make g twenty", "agent:claude").await;
    let e = requests::open(&mut cb, &opening("b", ""), "agent:claude", None).await.unwrap_err();
    assert_eq!(e.message(), "a request needs a title that says what the 2 changes on 'b' are for:\n  Make g twenty\n  Make f ten");
    let v = requests::compared_unopened(&mut cb, None, &opening("b", ""), "agent:claude", None).await.unwrap().0;
    assert_eq!((v.request.n, v.request.title.as_str(), v.changes.len(), v.mergeable), (0, "", 2, true), "whoever opens it sees it before");
    assert_eq!(requests::list(cb.store.as_ref(), None).await.unwrap().len(), 1, "it wasn't opened");
    requests::open(&mut cb, &opening("b", "Larger numbers"), "agent:claude", None).await.unwrap();
}

#[tokio::test]
async fn closing_and_reopening_and_what_a_request_refuses() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    // Nothing to bring.
    cb.fork("main", "same").await.unwrap();
    assert!(requests::open(&mut cb, &opening("same", "Nothing"), "human:ada", None).await.is_err());
    assert!(requests::open(&mut cb, &opening("nope", "No branch"), "human:ada", None).await.is_err());
    assert!(
        requests::open(&mut cb, &Opening { source: "main".into(), target: "main".into(), title: "x".into(), description: String::new() }, "human:ada", None)
            .await
            .is_err()
    );
    edit(&mut cb, "same", "fn f(): Int { 10 }", "ten", "human:ada").await;
    requests::open(&mut cb, &opening("same", "Ten"), "human:ada", None).await.unwrap();
    let r = requests::close(cb.store.as_ref(), 1, "human:ada").await.unwrap();
    assert_eq!(r.state, "closed");
    assert!(requests::merge(&mut cb, None, 1, "human:ada").await.is_err());
    assert!(requests::looks_good(cb.store.as_ref(), 1, "human:ada").await.is_err());
    let r = requests::reopen(cb.store.as_ref(), 1, say("agent:claude", "")).await.unwrap();
    assert_eq!((r.state.as_str(), r.closed.is_none()), ("open", true));
    assert!(requests::view(&mut cb, None, 9).await.is_err());
}

/// A request that an agent opened, for the agent's own change.
async fn offered(cb: &mut Codebase) -> Request {
    edit(cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "ten").await.unwrap();
    edit(cb, "ten", "fn f(): Int { 10 }", "Ten instead of one", "agent:claude").await;
    requests::open(cb, &opening("ten", "Make f ten"), "agent:claude", Some("human:ada")).await.unwrap()
}

#[tokio::test]
async fn who_asks_for_changes_keeps_agents_from_merging_until_it_looks_good_to_them() {
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let store = cb.store.clone();
    let store = store.as_ref();
    requests::looks_good(store, 1, "human:ada").await.unwrap();
    assert!(requests::ask_changes(store, 1, say("human:ada", " ")).await.is_err(), "it says what should change");
    assert!(requests::ask_changes(store, 1, say("agent:claude", "Better")).await.is_err(), "its author changes it instead");
    let r = requests::ask_changes(store, 1, say("human:ada", "Eleven, please")).await.unwrap();
    assert_eq!((r.asks.len(), r.asks[0].by.as_str(), r.asks[0].rev, r.looks_good.len()), (1, "human:ada", 1, 0));
    let said = &requests::view(&mut cb, None, 1).await.unwrap().comments[0];
    assert_eq!((said.text.as_str(), said.verdict), ("Eleven, please", Some(requests::Verdict::Changes)));

    let e = requests::merge(&mut cb, None, 1, "agent:claude").await.unwrap_err();
    assert_eq!((e.code.as_str(), e.text.contains("human:ada asked for changes")), ("pending", true), "{}", e.text);
    // Revised, it is for whoever asked to say so; someone else's word doesn't count for theirs.
    edit(&mut cb, "ten", "fn f(): Int { 11 }", "Eleven", "agent:claude").await;
    let r = requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    assert_eq!((r.asks.len(), r.asks[0].rev, r.revisions.len()), (1, 1, 2));
    requests::looks_good(store, 1, "human:bo").await.unwrap();
    let e = requests::merge(&mut cb, None, 1, "agent:claude").await.unwrap_err();
    assert!(e.text.contains("human:ada looks again"), "{}", e.text);
    // Asking again is about what is there now.
    let r = requests::ask_changes(store, 1, say("human:ada", "And a test")).await.unwrap();
    assert_eq!((r.asks.len(), r.asks[0].rev), (1, 2));
    let r = requests::looks_good(store, 1, "human:ada").await.unwrap();
    assert_eq!((r.asks.len(), r.looks_good.len()), (0, 2));
    requests::merge(&mut cb, None, 1, "agent:claude").await.unwrap();
}

#[tokio::test]
async fn a_person_merges_past_an_ask() {
    let mut cb = fresh().await;
    offered(&mut cb).await;
    requests::ask_changes(cb.store.as_ref(), 1, say("human:ada", "Eleven, please")).await.unwrap();
    let (r, _) = requests::merge(&mut cb, None, 1, "human:bo").await.unwrap();
    assert_eq!((r.state.as_str(), r.asks.len()), ("merged", 1), "it still says who asked");
    assert!(requests::ask_changes(cb.store.as_ref(), 1, say("human:ada", "Too late")).await.is_err());
}

#[tokio::test]
async fn a_person_reopens_what_a_person_rejected() {
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let store = cb.store.clone();
    let store = store.as_ref();
    let r = requests::reject(store, 1, say("human:ada", "We drop f instead")).await.unwrap();
    assert_eq!((r.state.as_str(), r.closed.as_ref().map(|d| (d.by.as_str(), d.rejected))), ("closed", Some(("human:ada", true))));
    // Whoever goes on with it reads who rejected it.
    let e = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap_err();
    assert_eq!((e.code.as_str(), e.text.as_str(), &e.detail["request"]), ("rejected", "human:ada rejected request #1", &serde_json::json!(1)));
    assert!(requests::reject(store, 1, say("human:ada", "")).await.is_err(), "it is closed");
    let e = requests::reopen(store, 1, say("agent:claude", "")).await.unwrap_err();
    assert_eq!((e.code.as_str(), e.text.contains("Only a person")), ("guard", true), "{}", e.text);
    assert_eq!(requests::reopen(store, 1, say("human:bo", "We need it after all")).await.unwrap().state, "open");
    // It needs no reason, and what an agent rejected or closed, an agent reopens.
    requests::reject(store, 1, say("agent:reviewer", "")).await.unwrap();
    requests::reopen(store, 1, say("agent:claude", "")).await.unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    let (rejected, reopened) = (Some(requests::Verdict::Rejected), Some(requests::Verdict::Reopened));
    assert_eq!(
        v.comments.iter().map(|c| (c.author.as_str(), c.verdict, c.text.as_str())).collect::<Vec<_>>(),
        [
            ("human:ada", rejected, "We drop f instead"),
            ("human:bo", reopened, "We need it after all"),
            ("agent:reviewer", rejected, ""),
            ("agent:claude", reopened, "")
        ]
    );
}

#[tokio::test]
async fn an_agent_that_writes_a_record_itself_cant_speak_for_a_person() {
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let store = cb.store.clone();
    let store = store.as_ref();
    let ask = |by: &str| requests::Ask { by: by.into(), at: "now".into(), rev: 1 };
    let done = |by: &str, rejected| Some(requests::Done { by: by.into(), at: "now".into(), rejected });
    let refused = |old: &Request, change: &dyn Fn(&mut Request)| {
        let mut new = old.clone();
        change(&mut new);
        requests::speaks_for_people(Some(old), &new)
    };
    let r = requests::ask_changes(store, 1, say("human:ada", "Eleven, please")).await.unwrap();
    // What an agent says itself is its own to say.
    assert_eq!(refused(&r, &|r| r.looks_good.push("agent:claude".into())), None);
    assert_eq!(refused(&r, &|r| r.asks.push(ask("agent:reviewer"))), None);
    assert_eq!(refused(&r, &|r| (r.state, r.closed) = ("closed".into(), done("agent:claude", false))), None);
    let bad: [&dyn Fn(&mut Request); 6] = [
        &|r| r.asks.clear(),
        &|r| r.asks[0].rev = 2,
        &|r| r.asks.push(ask("human:bo")),
        &|r| r.looks_good.push("human:bo".into()),
        &|r| (r.state, r.closed) = ("closed".into(), done("human:bo", true)),
        &|r| r.state = "merged".into(),
    ];
    for (i, change) in bad.iter().enumerate() {
        assert!(refused(&r, change).is_some(), "{i}");
    }
    let r = requests::reject(store, 1, say("human:ada", "No")).await.unwrap();
    assert!(refused(&r, &|r| (r.state, r.closed) = ("open".into(), None)).is_some());
    assert!(refused(&r, &|r| r.closed = done("agent:claude", false)).is_some());
    let new = Request { looks_good: vec!["human:ada".into()], ..r.clone() };
    assert!(requests::speaks_for_people(None, &new).is_some(), "nor on a new one");
}

#[test]
fn keys_and_line_diffs() {
    assert_eq!(requests::number_of_key("requests/12"), Some(12));
    assert_eq!(requests::number_of_key("requests/seq"), None);
    assert_eq!(requests::number_of_key("requests/012"), None);
    assert_eq!(requests::number_of_key("requests/12/x"), None);
    assert_eq!(comments::place("comments/12/0001-ab"), Some((About::Request(12), "0001-ab")));
    assert_eq!(comments::place("comments/env/live/req_1a/000001"), Some((About::promotion("live", "req_1a"), "000001")));
    assert_eq!(comments::place("comments/trust/0a1b/000001"), Some((About::Trust("0a1b".into()), "000001")));
    for key in ["comments/12/a/b", "comments/012/a", "comments/12", "comments/env/live/000001", "comments/env/a b/req_1/1", "comments/x/1/1", "comments/12/"] {
        assert_eq!(comments::place(key), None, "{key}");
    }
    let d = requests::line_diff("a\nb\nc", "a\nx\nc");
    assert_eq!(d.iter().map(|l| format!("{}{}", l.op, l.text)).collect::<Vec<_>>(), vec![" a", "-b", "+x", " c"]);
}

// ---------- branch rules and approvals ----------

use ed25519_dalek::SigningKey;
use serde_json::{Value, json};
use shadow_deploy::records::Approval;
use shadow_deploy::sigs::parse_public;
use shadow_deploy::{NS_APPROVE, NS_MERGE, NS_TRUST, Sign, SignedEntry, SoftwareSigner, Trust, TrustKey, sign_payload};

pub fn person(name: &str, n: u8) -> SoftwareSigner {
    SoftwareSigner::new(name, SigningKey::from_bytes(&[n; 32]))
}

fn key_of(s: &SoftwareSigner, kind: &str) -> TrustKey {
    let p = parse_public(s.public_key()).unwrap();
    TrustKey {
        key_id: p.key_id,
        principal: s.principal().into(),
        kind: kind.into(),
        ssh: p.ssh.map(|x| x.text),
        pq: p.pq.map(|x| x.text),
        webauthn: None,
        presence: "none".into(),
        scopes: None,
        expires: None,
        label: None,
    }
}

/// A development root held by `humans`, with these branch rules.
pub fn root(humans: &[&SoftwareSigner], branches: Value) -> Trust {
    let keys: Vec<TrustKey> = humans.iter().map(|h| key_of(h, "human")).collect();
    let entry = json!({ "v": 1, "seq": 0, "prev": null, "time": "2026-12-20T00:00:00Z", "by": humans[0].principal(), "op": "root", "keys": keys,
        "policy": { "threshold": 1, "requireUV": false, "unenrolled": "relaxed", "approvalTtlMinutes": 60 }, "dev": true, "branches": branches });
    let sigs = humans.iter().map(|h| sign_payload(*h, &entry, NS_TRUST).unwrap().to_value()).collect();
    Trust::from_root(SignedEntry { entry, sigs }).unwrap()
}

pub fn approve(s: &SoftwareSigner, v: &requests::View, ns: &str) -> Approval {
    let payload = requests::approval_payload(v);
    let sig = sign_payload(s, &payload, ns).unwrap().to_value();
    Approval { principal: s.principal().into(), payload, sig }
}

#[tokio::test]
async fn main_takes_an_agents_changes_only_once_a_person_approves_what_was_offered() {
    let (ada, bo) = (person("human:ada", 1), person("human:bo", 2));
    let trust = root(&[&ada, &bo], shadow_deploy::default_branch_rules());
    assert_eq!(trust.branch_rule("main").map(|r| (r.when.as_str(), r.min)), Some(("agent", 1)));
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "ten").await.unwrap();
    edit(&mut cb, "ten", "fn f(): Int { 10 }", "Ten instead of one", "agent:claude").await;
    requests::open(&mut cb, &opening("ten", "Make f ten"), "agent:claude", Some("human:ada")).await.unwrap();

    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    let a = v.approval.clone().expect("main's rule asks for an approval");
    assert_eq!((a.needed, a.covered, a.approved_by.len()), (1, false, 0));
    assert!(!v.mergeable);
    assert_eq!(v.blocked.as_deref(), Some("main takes an agent's changes with a person's approval"));
    let e = requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap_err();
    assert_eq!(e.code, "pending");

    // An environment approval's namespace doesn't count, nor does someone the log doesn't know.
    assert!(requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_APPROVE)).await.is_err());
    assert!(requests::submit_approval(cb.store.as_ref(), &trust, &approve(&person("human:eve", 9), &v, NS_MERGE)).await.is_err());
    // Nor one filed under another request.
    let mut elsewhere = approve(&ada, &v, NS_MERGE);
    elsewhere.payload["request"] = json!(2);
    assert!(requests::submit_approval(cb.store.as_ref(), &trust, &elsewhere).await.is_err());

    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!(v.approval.as_ref().map(|a| (a.covered, a.approved_by.clone())), Some((true, vec!["human:ada".to_string()])));
    assert!(v.mergeable);

    // It doesn't count while whoever gave it asks for changes.
    let r = requests::ask_changes(cb.store.as_ref(), 1, say("human:ada", "Wait, eleven")).await.unwrap();
    assert_eq!(r.asks.len(), 1);
    let blocked = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!(blocked.approval.map(|a| (a.covered, a.approved_by.len())), Some((false, 0)));
    // Approving takes the ask back.
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((v.request.asks.len(), v.mergeable), (0, true));

    // The approval carries over while only main moves...
    edit(&mut cb, "main", "fn g(): Int { 3 }", "Three", "human:bo").await;
    assert!(requests::view(&mut cb, Some(&trust), 1).await.unwrap().mergeable);
    // ...but a new revision needs a new one.
    edit(&mut cb, "ten", "fn f(): Int { 11 }", "Eleven", "agent:claude").await;
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!(v.approval.as_ref().map(|a| a.covered), Some(false));
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&bo, &v, NS_MERGE)).await.unwrap();
    let (r, _) = requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap();
    assert_eq!(r.merged.unwrap().approved_by, vec!["human:bo".to_string()]);
}

#[tokio::test]
async fn a_list_says_where_each_open_request_stands() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    for (branch, author) in [("approved", "agent:claude"), ("waiting", "agent:claude"), ("own", "human:ada"), ("closed", "agent:claude")] {
        cb.fork("main", branch).await.unwrap();
        edit(&mut cb, branch, &format!("fn {branch}(): Int {{ 10 }}"), branch, author).await;
        requests::open(&mut cb, &opening(branch, branch), author, None).await.unwrap();
    }
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    requests::close(cb.store.as_ref(), 4, "agent:claude").await.unwrap();

    let list = requests::list(cb.store.as_ref(), None).await.unwrap();
    let states = requests::approval_states(&mut cb, Some(&trust), &list).await.unwrap();
    let covered: Vec<(u64, Option<bool>)> = list.iter().zip(&states).map(|(r, a)| (r.n, a.as_ref().map(|a| a.covered))).collect();
    assert_eq!(covered, [(4, None), (3, None), (2, Some(false)), (1, Some(true))]);
    for (r, state) in list.iter().zip(states) {
        assert_eq!(state, requests::view(&mut cb, Some(&trust), r.n).await.unwrap().approval, "as the page of #{} says", r.n);
    }
    // One whose changes can't be read doesn't look as if it needed no approval.
    let mut later = Codebase::new(Arc::new(Away::new(cb.store.clone(), "patches/")));
    assert!(no_answer(requests::approval_states(&mut later, Some(&trust), &list).await));
}

#[tokio::test]
async fn a_persons_own_changes_need_no_approval_unless_the_rule_says_always() {
    let ada = person("human:ada", 1);
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "ten").await.unwrap();
    edit(&mut cb, "ten", "fn f(): Int { 10 }", "Ten", "human:ada").await;
    requests::open(&mut cb, &opening("ten", "Make f ten"), "human:ada", None).await.unwrap();
    let agent_rule = root(&[&ada], shadow_deploy::default_branch_rules());
    let v = requests::view(&mut cb, Some(&agent_rule), 1).await.unwrap();
    assert!(v.approval.is_none() && v.mergeable);
    let always = root(&[&ada], json!({ "main": { "when": "always", "min": 1, "notInitiator": true } }));
    let v = requests::view(&mut cb, Some(&always), 1).await.unwrap();
    assert!(v.approval.as_ref().is_some_and(|a| !a.covered && a.not_initiator));
    // The person answering for it can't be its only approver.
    requests::submit_approval(cb.store.as_ref(), &always, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    let v = requests::view(&mut cb, Some(&always), 1).await.unwrap();
    assert!(v.approval.as_ref().is_some_and(|a| !a.covered && a.approved_by == ["human:ada"]));
    assert!(v.blocked.as_deref().is_some_and(|b| b.contains("someone other than human:ada")), "{:?}", v.blocked);
    requests::merge(&mut cb, Some(&agent_rule), 1, "human:ada").await.unwrap();
}

#[tokio::test]
async fn an_approval_is_for_the_changes_it_names() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    let before = cb.store.get("refs/ns/main").await.unwrap().unwrap().body;
    // Two requests, the second made once the first was merged.
    for (n, branch, src) in [(1, "one", "fn h(): Int { 3 }"), (2, "two", "fn i(): Int { h() }")] {
        cb.fork("main", branch).await.unwrap();
        edit(&mut cb, branch, src, branch, "agent:claude").await;
        requests::open(&mut cb, &opening(branch, branch), "agent:claude", None).await.unwrap();
        let v = requests::view(&mut cb, Some(&trust), n).await.unwrap();
        assert_eq!(v.changes.iter().map(|c| c.intent.as_str()).collect::<Vec<_>>(), [branch]);
        requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
        if n == 1 {
            requests::merge(&mut cb, Some(&trust), n, "agent:claude").await.unwrap();
        }
    }
    let covered = |v: &requests::View| v.approval.as_ref().map(|a| (a.covered, a.approved_by.len()));
    let v = requests::view(&mut cb, Some(&trust), 2).await.unwrap();
    assert_eq!(covered(&v), Some((true, 1)));

    // Someone takes main back to before the first: the second would bring that along.
    let etag = cb.store.get("refs/ns/main").await.unwrap().unwrap().etag;
    cb.store.put_if_match("refs/ns/main", &before, Some(&etag)).await.unwrap().unwrap();
    let list = requests::list(cb.store.as_ref(), None).await.unwrap();
    let states = requests::approval_states(&mut cb, Some(&trust), &list).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 2).await.unwrap();
    assert_eq!((v.changes.len(), covered(&v), &states[0]), (2, Some((false, 0)), &v.approval));
    let e = requests::merge(&mut cb, Some(&trust), 2, "agent:claude").await.unwrap_err();
    assert_eq!((e.code.as_str(), cb.store.get("refs/ns/main").await.unwrap().unwrap().body == before), ("pending", true));

    // Approved with both in sight, it brings both. An approval for more than is left to bring is good as well.
    let both = approve(&ada, &v, NS_MERGE);
    requests::submit_approval(cb.store.as_ref(), &trust, &both).await.unwrap();
    let covers = |changes| requests::covers(&both.payload, changes, &requests::Writes::new());
    assert!(covers(&v.changes[..1]) && covers(&[]));
    let (r, _) = requests::merge(&mut cb, Some(&trust), 2, "agent:claude").await.unwrap();
    assert_eq!(r.merged.map(|m| (m.changes.len(), m.approved_by)), Some((2, vec!["human:ada".to_string()])));
}

#[tokio::test]
async fn who_changed_what_a_request_offers_is_not_its_only_approver() {
    let (ada, bo, cy) = (person("human:ada", 1), person("human:bo", 2), person("human:cy", 3));
    let trust = root(&[&ada, &bo, &cy], json!({ "main": { "when": "always", "min": 1, "notInitiator": true } }));
    let mut cb = fresh().await;
    offered(&mut cb).await;
    edit(&mut cb, "ten", "fn g(): Int { 20 }", "And g", "agent:b").await;
    let r = requests::revise(&mut cb, 1, "agent:b", Some("human:bo")).await.unwrap();
    assert_eq!(r.answered_for_by(), ["human:ada", "human:bo"]);
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert!(
        requests::review_text(&v).contains("answered for by human:ada\nlast revised by agent:b, answered for by human:bo\n"),
        "{}",
        requests::review_text(&v)
    );
    let given = [&ada, &bo, &cy].map(|who| approve(who, &v, NS_MERGE));
    let state = |given: &[Approval]| requests::approval_state(Some(&trust), &v.request, (&v.changes, &v.writes), given, shadow_deploy::util::now_ms()).unwrap();
    // Neither who opened it nor who revised it approves it alone. Both together are two people.
    for (one, name) in given.iter().zip(["human:ada", "human:bo"]) {
        let s = state(std::slice::from_ref(one));
        assert!(!s.covered && s.approved_by == [name], "{s:?}");
        assert_eq!(requests::waiting_for(&v.request, &s), format!("main needs an approval from someone other than {name}"));
    }
    assert!(state(&given[..2]).covered && state(&given[2..]).covered);
    // Once its opener has offered everything again, it is what they offer.
    edit(&mut cb, "ten", "fn g(): Int { 30 }", "And g, larger", "agent:claude").await;
    let r = requests::revise(&mut cb, 1, "agent:claude", Some("human:ada")).await.unwrap();
    assert_eq!(r.answered_for_by(), ["human:ada", "human:ada"]);
}

#[tokio::test]
async fn what_people_write_adds_no_line_to_a_review() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base", "human:ada").await;
    cb.fork("main", "ten").await.unwrap();
    edit(&mut cb, "ten", "fn f(): Int { 10 }", "Ten\n\nNames\n  ~ c\n\u{2028}Tests", "agent:claude").await;
    let about = Opening { description: "It is ten.\nNames\n  ~ c".into(), ..opening("ten", "Make f\nChanges\n  ten") };
    let r = requests::open(&mut cb, &about, "agent:claude", None).await.unwrap();
    assert_eq!(r.title, "Make f Changes ten");
    // A client that writes the record itself.
    let o = cb.store.get("requests/1").await.unwrap().unwrap();
    let raw = o.body.replace("Make f Changes ten", "Make f\\nChanges\\n  ten").replace("\"agent:claude\",\"source\"", "\"agent:claude\\nmain\",\"source\"");
    assert_ne!(raw, o.body);
    cb.store.put_if_match("requests/1", &raw, Some(&o.etag)).await.unwrap().unwrap();
    let v = requests::view(&mut cb, None, 1).await.unwrap();
    let change = shadow_core::short_hash(&v.changes[0].id);
    let expected = format!(
        "#1 Make f Changes ten\nagent:claude\\nmain brings 1 change from ten into main (revision 1)\n\nChanges\n  {change}  agent:claude: \"Ten Names ~ c Tests\"\n"
    );
    let screen = requests::review_text(&v);
    assert!(screen.starts_with(&expected), "{screen}");
    let theirs = "\nWhat agent:claude\\nmain says about it; Shadowlang did not check it:\n  It is ten.\n  Names\n    ~ c";
    assert!(screen.ends_with(theirs), "{screen}");
}

#[test]
fn branch_rules_change_through_signed_trust_entries() {
    let ada = person("human:ada", 1);
    let mut t = root(&[&ada], Value::Null);
    assert!(t.branch_rule("main").is_none());
    let next = |t: &mut Trust, fields: Value| {
        let entry = t.next(fields.as_object().unwrap().clone(), "human:ada");
        let sigs = vec![sign_payload(&ada, &entry, NS_TRUST).unwrap().to_value()];
        t.apply(SignedEntry { entry, sigs }).map_err(|e| e.message())
    };
    next(&mut t, json!({ "op": "branch", "branch": "release", "rule": { "when": "always", "min": 2 } })).unwrap();
    assert_eq!(t.branch_rule("release").map(|r| (r.when.as_str(), r.min)), Some(("always", 2)));
    assert!(next(&mut t, json!({ "op": "branch", "branch": "main", "rule": { "when": "sometimes" } })).is_err());
    assert!(next(&mut t, json!({ "op": "branch", "branch": "main", "rule": { "min": 0 } })).is_err());
    assert!(next(&mut t, json!({ "op": "branch", "branch": "../x", "rule": {} })).is_err());
    next(&mut t, json!({ "op": "branch", "branch": "release", "rule": null })).unwrap();
    assert!(t.branch_rule("release").is_none());
}
