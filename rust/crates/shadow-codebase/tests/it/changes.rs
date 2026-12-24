//! Change sets: changes that commute, callers derived when a set is applied, conflicts held as
//! values, pick and back-out, and stores written before change sets reading as chained changes.

use shadow_codebase::changes::commute;
use shadow_codebase::{Codebase, EditRequest, EditResult, Move, NsMap, PatchOp};
use shadow_core::ast::Def;
use shadow_lang::core::direct_deps;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::Path;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

async fn edit(cb: &mut Codebase, branch: &str, src: &str, intent: &str) -> EditResult {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: intent.into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap()
}

async fn rename(cb: &mut Codebase, branch: &str, from: &str, to: &str) {
    let req = EditRequest { renames: vec![(from.into(), to.into())], author: "agent:a".into(), intent: format!("call it {to}"), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

async fn delete(cb: &mut Codebase, branch: &str, name: &str) {
    let req = EditRequest { deletes: vec![name.into()], author: "agent:a".into(), intent: format!("no more {name}"), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

async fn ns(cb: &mut Codebase, branch: &str) -> (String, NsMap) {
    let h = cb.ns_hash_of(branch).await.unwrap();
    let m = cb.get_ns(&h).await.unwrap();
    (h, m)
}

/// The change an edit recorded.
async fn change_of(cb: &mut Codebase, r: &EditResult) -> String {
    cb.change_id(r.patch.as_deref().unwrap()).await.unwrap()
}

async fn heads(cb: &mut Codebase, branch: &str) -> Vec<String> {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    assert_eq!(heads, cb.branch_set(&ptr).await.unwrap().heads);
    heads
}

/// The hashes a definition refers to directly.
async fn refs(cb: &mut Codebase, h: &str) -> Vec<String> {
    let d = cb.get_def(h).await.unwrap();
    let (t, ty) = direct_deps(&d);
    t.into_iter().chain(ty).collect()
}

const BASE: &str = "fn f(): Int { 1 }\nfn g(): Int { 2 }\nfn c(): Int { f() + g() }\nfn k(): Int { 3 }\n";

#[tokio::test]
async fn an_edit_records_what_was_written_and_derives_the_rest() {
    let mut cb = fresh().await;
    let first = edit(&mut cb, "main", BASE, "base").await;
    let r = edit(&mut cb, "main", "fn f(): Int { 10 }", "ten").await;
    // The log patch still lists the caller it propagated to...
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Propagate { name, .. } if name == "c")));
    // ...but the change holds only what was written, and depends on the change that added f.
    let id = change_of(&mut cb, &r).await;
    let c = cb.get_change(&id).await.unwrap();
    assert!(!c.legacy);
    assert_eq!(c.moves.len(), 1);
    assert!(matches!(&c.moves[0], Move::Move { name, .. } if name == "f"));
    assert_eq!(c.deps, vec![change_of(&mut cb, &first).await]);
    assert_eq!(heads(&mut cb, "main").await, vec![id.clone()]);

    // Applying the set from nothing gives the branch's namespace, derived callers included.
    let (h, _) = ns(&mut cb, "main").await;
    let hs = heads(&mut cb, "main").await;
    let m = cb.materialize(&hs).await.unwrap();
    assert_eq!(cb.put_ns(&m), h);
}

#[tokio::test]
async fn disjoint_changes_give_the_same_namespace_in_every_order() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let edits = [("a", "fn f(): Int { 10 }"), ("b", "fn g(): Int { 20 }"), ("x", "fn x(): Int { k() * 2 }")];
    let mut ids = vec![];
    for (b, src) in edits {
        cb.fork("main", b).await.unwrap();
        let r = edit(&mut cb, b, src, b).await;
        ids.push(change_of(&mut cb, &r).await);
    }
    for i in 0..ids.len() {
        for j in 0..ids.len() {
            if i != j {
                let (a, b) = (cb.get_change(&ids[i]).await.unwrap(), cb.get_change(&ids[j]).await.unwrap());
                assert!(commute(&a, &b), "{i} and {j} touch different names");
            }
        }
    }
    let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
    let mut results = vec![];
    for (n, order) in orders.iter().enumerate() {
        let b = format!("perm{n}");
        cb.fork("main", &b).await.unwrap();
        for &i in order {
            let r = cb.pick(&ids[i], &b, "human:me").await.unwrap();
            assert!(!r.noop);
            assert!(cb.held(&b).await.unwrap().is_empty());
        }
        results.push(ns(&mut cb, &b).await.0);
    }
    assert!(results.iter().all(|r| *r == results[0]), "{results:?}");
    // ...and the same as applying the whole set from nothing.
    let hs = heads(&mut cb, "perm0").await;
    let m = cb.materialize(&hs).await.unwrap();
    assert_eq!(cb.put_ns(&m), results[0]);
    // The shared caller calls both new versions.
    let (_, m) = ns(&mut cb, "perm3").await;
    let c = refs(&mut cb, &m["c"]).await;
    assert!(c.contains(&m["f"]) && c.contains(&m["g"]), "c calls the new f and the new g");
}

#[tokio::test]
async fn two_edits_sharing_a_caller_merge_cleanly() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "feature").await.unwrap();
    edit(&mut cb, "main", "fn f(): Int { 10 }", "main edits f").await;
    edit(&mut cb, "feature", "fn g(): Int { 20 }", "feature edits g").await;
    // Both sides re-hashed c; before change sets this was a conflict on c.
    let r = cb.merge("feature", "main", "human:me").await.unwrap();
    assert!(!r.noop);
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Replace { name, .. } if name == "g")));
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Propagate { name, .. } if name == "c")), "{:?}", r.ops);
    assert!(cb.held("main").await.unwrap().is_empty());
    let (h, m) = ns(&mut cb, "main").await;
    let c = refs(&mut cb, &m["c"]).await;
    assert!(c.contains(&m["f"]) && c.contains(&m["g"]));
    // Merging the other way round gives the same namespace.
    cb.merge("main", "feature", "human:me").await.unwrap();
    assert_eq!(ns(&mut cb, "feature").await.0, h);
    // Nothing left to bring.
    assert!(cb.merge("feature", "main", "human:me").await.unwrap().noop);
}

#[tokio::test]
async fn a_merge_reports_only_the_callers_no_later_change_fixed() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn area(w: Int): Int { w * w }\nfn room(): Int { area(3) }\nfn hall(): Int { area(4) }\n", "base").await;
    cb.fork("main", "work").await.unwrap();
    // One edit breaks both callers, a later one fixes `room`.
    let broke = edit(&mut cb, "work", "fn area(w: Int, h: Int): Int { w * h }", "two sides").await;
    assert_eq!(broke.todos.len(), 2);
    edit(&mut cb, "work", "fn room(): Int { area(3, 5) }", "room has two sides").await;
    let offered = heads(&mut cb, "work").await;
    let left = |t: &[shadow_codebase::Todo]| t.iter().map(|t| t.name.clone()).collect::<Vec<_>>();
    assert_eq!(left(&cb.preview("main", &offered).await.unwrap().todos), ["hall"]);
    // With the other caller fixed too, nothing is left, and the merge says so.
    edit(&mut cb, "work", "fn hall(): Int { area(4, 6) }", "so has hall").await;
    let offered = heads(&mut cb, "work").await;
    assert!(cb.preview("main", &offered).await.unwrap().todos.is_empty());
    let merged = cb.merge("work", "main", "human:me").await.unwrap();
    assert!(merged.todos.is_empty(), "{:?}", merged.todos);
    assert_eq!(ns(&mut cb, "main").await.0, ns(&mut cb, "work").await.0);
}

#[tokio::test]
async fn a_merged_table_stays_on_rows_it_can_hold() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "type Login = { name: Text, key: Text }", "base").await;
    cb.fork("main", "work").await.unwrap();
    edit(&mut cb, "main", "type Login = { name: Text, key: Secret<Text> }", "the key is a secret").await;
    edit(&mut cb, "work", "table logins: Table<Text, Login>\nfn logged(n: Text): Bool / {Db} { Option.isSome(Table.get(logins, n)) }", "keep them").await;
    let (_, before) = ns(&mut cb, "work").await;
    for (from, into) in [("work", "main"), ("main", "work")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert!(matches!(&r.todos[..], [t] if t.name == "logins" && t.error.contains("Login holds a secret")), "{from}: {:?}", r.todos);
    }
    let (all, now) = ns(&mut cb, "main").await;
    assert_eq!(ns(&mut cb, "work").await.0, all);
    assert!(now["logins"] == before["logins"] && now["Login"] != before["Login"]);
}

#[tokio::test]
async fn a_merged_type_stays_on_one_it_fits() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "type Part = { x: Int }\nfn made(): Part { Part { x: 1 } }", "base").await;
    cb.fork("main", "work").await.unwrap();
    edit(&mut cb, "main", "type Part<a> = { x: a }", "parts of anything").await;
    let line = "type Line = { parts: List<Part> }\ntable lines: Table<Text, Line>\nfn line(): Line { Line { parts: [made()] } }";
    edit(&mut cb, "work", line, "a line of parts").await;
    let (_, before) = ns(&mut cb, "work").await;
    for (from, into, left) in [("work", "main", &["Line"][..]), ("main", "work", &["Line", "made"])] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), left, "{from}: {:?}", r.todos);
        assert!(r.todos.iter().all(|t| t.error == "`Part` takes 1 type argument, found 0"), "{from}: {:?}", r.todos);
    }
    let (all, now) = ns(&mut cb, "main").await;
    assert_eq!(ns(&mut cb, "work").await.0, all);
    assert!(["Line", "lines", "line", "made"].iter().all(|n| now[*n] == before[*n]) && now["Part"] != before["Part"]);
    // Once it says which part it means, what uses it follows.
    let r = edit(&mut cb, "main", "type Line = { parts: List<Part<Int>> }\nfn made(): Part<Int> { Part { x: 1 } }", "of numbers").await;
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let (_, last) = ns(&mut cb, "main").await;
    assert!(["Line", "lines", "line", "made"].iter().all(|n| last[*n] != before[*n]));
}

#[tokio::test]
async fn a_caller_broken_twice_is_reported_once() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn area(w: Int): Int { w * w }\nfn side(): Int { 3 }\nfn room(): Int { area(side()) }\n", "base").await;
    cb.fork("main", "work").await.unwrap();
    edit(&mut cb, "work", "fn area(w: Int, h: Int): Int { w * h }", "two sides").await;
    edit(&mut cb, "work", "fn side(): Text { \"3\" }", "a side is text").await;
    let offered = heads(&mut cb, "work").await;
    let p = cb.preview("main", &offered).await.unwrap();
    assert_eq!(p.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["room"]);
}

#[tokio::test]
async fn what_a_branch_left_behind_is_tried_again() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn area(w: Int): Int { w * w }\nfn room(): Int { area(3) }\n", "base").await;
    cb.fork("main", "work").await.unwrap();
    assert_eq!(edit(&mut cb, "work", "fn area(w: Int, h: Int): Int { w * h }", "two sides").await.todos.len(), 1);
    edit(&mut cb, "work", "fn area(w: Int): Int { w * 2 }", "one side after all").await;
    let r = cb.merge("work", "main", "human:me").await.unwrap();
    assert!(r.todos.is_empty(), "{:?}", r.todos);
    let m = ns(&mut cb, "main").await.1;
    assert_eq!(refs(&mut cb, &m["room"]).await, [m["area"].as_str()]);
}

#[tokio::test]
async fn a_caller_that_no_longer_checks_follows_what_it_can() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn area(w: Int): Int { w * w }\nfn side(): Int { 3 }\nfn room(): Int { area(side()) }\n", "base").await;
    cb.fork("main", "work").await.unwrap();
    let before = ns(&mut cb, "main").await.1;
    // On `work`, room has the new side by the time it is left behind.
    edit(&mut cb, "work", "fn side(): Int { 4 }", "longer").await;
    edit(&mut cb, "work", "fn area(w: Int, h: Int): Int { w * h }", "two sides").await;
    let r = cb.merge("work", "main", "human:me").await.unwrap();
    let after = ns(&mut cb, "main").await.1;
    assert!(matches!(&r.todos[..], [t] if t.name == "room" && t.hash == after["room"]), "{:?}", r.todos);
    let uses = refs(&mut cb, &after["room"]).await;
    assert!(uses.contains(&before["area"]) && uses.contains(&after["side"]) && uses.len() == 2, "{uses:?}");
    assert_eq!(after, ns(&mut cb, "work").await.1);
}

#[tokio::test]
async fn code_that_uses_what_another_branch_deleted_is_a_todo() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn tax(n: Int): Int { n / 5 }\nfn other(): Int { 1 }\n", "base").await;
    cb.fork("main", "less").await.unwrap();
    cb.fork("main", "more").await.unwrap();
    delete(&mut cb, "less", "tax").await;
    edit(&mut cb, "more", "fn total(n: Int): Int { n + tax(n) }", "total").await;
    for (from, into) in [("less", "more"), ("more", "less")] {
        let r = cb.merge(from, into, "human:me").await.unwrap();
        assert!(matches!(&r.todos[..], [t] if t.name == "total" && t.error.starts_with("uses `tax`, which is gone")), "{:?}", r.todos);
    }
    assert_eq!(ns(&mut cb, "less").await, ns(&mut cb, "more").await);
    // Later merges have nothing to do with it.
    cb.fork("main", "aside").await.unwrap();
    edit(&mut cb, "aside", "fn other(): Int { 2 }\nfn both(): Int { other() + 1 }", "aside").await;
    let r = cb.merge("aside", "more", "human:me").await.unwrap();
    assert!(r.todos.is_empty(), "{:?}", r.todos);
}

/// `bill` calls `price`, which a merge brings another name for, with all that was done to it since.
#[tokio::test]
async fn callers_follow_a_name_to_where_a_merge_leaves_it() {
    // What is left of `price` after the merge, whichever side brings what: a name to call, or none.
    async fn billed(cb: &mut Codebase) -> (String, bool) {
        for (from, into) in [("work", "main"), ("main", "work")] {
            cb.merge(from, into, "human:me").await.unwrap();
        }
        let (h, m) = ns(cb, "main").await;
        assert_eq!(ns(cb, "work").await.0, h);
        let calls = refs(cb, &m["bill"]).await;
        (cb.view(&m, "bill").await.unwrap(), m.values().any(|h| *h == calls[0]))
    }
    let base = "fn price(): Int { 1 }\nfn total(): Int { 2 }\n";
    let bill = "fn bill(): Int { price() }";

    // Written again under its new name.
    let mut cb = fresh().await;
    edit(&mut cb, "main", &format!("{base}{bill}"), "base").await;
    cb.fork("main", "work").await.unwrap();
    rename(&mut cb, "work", "price", "cost").await;
    edit(&mut cb, "work", "fn cost(): Int { 10 }", "more").await;
    assert_eq!(billed(&mut cb).await, ("fn bill(): Int {\n  cost()\n}".into(), true));

    // Deleted, and then its new name given to something else: it isn't that.
    let mut cb = fresh().await;
    edit(&mut cb, "main", base, "base").await;
    let price = ns(&mut cb, "main").await.1["price"].clone();
    cb.fork("main", "work").await.unwrap();
    edit(&mut cb, "main", bill, "a bill").await;
    rename(&mut cb, "work", "price", "cost").await;
    delete(&mut cb, "work", "cost").await;
    rename(&mut cb, "work", "total", "cost").await;
    assert_eq!(billed(&mut cb).await, (format!("fn bill(): Int {{\n  {}()\n}}", shadow_core::short_hash(&price)), false));

    // Renamed on both sides, and the name it follows deleted: there is still the other one.
    let mut cb = fresh().await;
    edit(&mut cb, "main", base, "base").await;
    cb.fork("main", "work").await.unwrap();
    edit(&mut cb, "work", bill, "a bill").await;
    rename(&mut cb, "main", "price", "cost").await;
    delete(&mut cb, "main", "cost").await;
    rename(&mut cb, "work", "price", "fee").await;
    edit(&mut cb, "work", "fn fee(): Int { 5 }", "a fee").await;
    assert_eq!(billed(&mut cb).await, ("fn bill(): Int {\n  fee()\n}".into(), true));
}

#[tokio::test]
async fn what_a_branch_would_bring_is_known_without_trying_the_merge() {
    async fn brings(cb: &mut Codebase, offered: &[String]) -> Vec<String> {
        let changes = cb.incoming("main", offered).await.unwrap();
        assert_eq!(changes, cb.preview("main", offered).await.unwrap().changes, "as a preview lists them");
        changes.into_iter().map(|c| c.intent).collect()
    }
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "work").await.unwrap();
    let ten = edit(&mut cb, "work", "fn f(): Int { 10 }", "ten").await;
    edit(&mut cb, "work", "fn g(): Int { f() }", "as many as f").await;
    let thirty = edit(&mut cb, "work", "fn k(): Int { 30 }", "thirty").await;
    let (ten, thirty) = (change_of(&mut cb, &ten).await, change_of(&mut cb, &thirty).await);
    let offered = heads(&mut cb, "work").await;
    assert_eq!(brings(&mut cb, &offered).await, ["ten", "as many as f", "thirty"]);
    // What main takes on its own is no longer brought, and what it does besides makes no difference.
    cb.pick(&ten, "main", "human:me").await.unwrap();
    edit(&mut cb, "main", "fn new(): Int { 5 }", "main moves").await;
    assert_eq!(brings(&mut cb, &offered).await, ["as many as f", "thirty"]);
    cb.merge("work", "main", "human:me").await.unwrap();
    assert!(brings(&mut cb, &offered).await.is_empty());
    // Nor is what main backed out since.
    cb.back_out(&thirty, "main", false, "human:me").await.unwrap();
    assert!(brings(&mut cb, &offered).await.is_empty());
    assert_eq!(cb.incoming("gone", &offered).await.unwrap_err().code, "missing");
}

#[tokio::test]
async fn a_same_name_edit_is_held_until_a_change_resolves_it() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "a").await.unwrap();
    cb.fork("main", "b").await.unwrap();
    let ra = edit(&mut cb, "a", "fn f(): Int { 10 }", "f is ten").await;
    let rb = edit(&mut cb, "b", "fn f(): Int { 20 }", "f is twenty").await;
    let (ida, idb) = (change_of(&mut cb, &ra).await, change_of(&mut cb, &rb).await);
    assert!(!commute(&cb.get_change(&ida).await.unwrap(), &cb.get_change(&idb).await.unwrap()));
    edit(&mut cb, "b", "fn k(): Int { 30 }", "k is thirty").await;

    cb.merge("a", "main", "human:me").await.unwrap();
    let r = cb.merge("b", "main", "human:me").await.unwrap();
    assert!(!r.noop, "the merge goes through");
    let held = cb.held("main").await.unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].name, "f");
    let cands: Vec<&str> = held[0].candidates.iter().map(|c| c.change.as_str()).collect();
    let (ca, cb_) = (cb.get_change(&ida).await.unwrap(), cb.get_change(&idb).await.unwrap());
    let mut first = [(ca.time.clone(), ida.as_str()), (cb_.time.clone(), idb.as_str())];
    first.sort();
    assert_eq!(cands, first.iter().map(|x| x.1).collect::<Vec<_>>(), "made first (then lower id), held first");
    // The namespace holds the first candidate; the rest of b arrived.
    let (_, m) = ns(&mut cb, "main").await;
    assert_eq!(Some(&m["f"]), held[0].candidates[0].hash.as_ref());
    let (_, mb) = ns(&mut cb, "b").await;
    assert_eq!(m["k"], mb["k"]);
    // Merging in the other order holds the same conflict and gives the same namespace.
    cb.fork("b", "b2").await.unwrap();
    cb.merge("a", "b2", "human:me").await.unwrap();
    assert_eq!(cb.held("b2").await.unwrap(), held);
    assert_eq!(ns(&mut cb, "b2").await.0, ns(&mut cb, "main").await.0);

    // A change that touches the name depends on both candidates and clears the conflict.
    let fix = edit(&mut cb, "main", "fn f(): Int { 15 }", "settle on fifteen").await;
    let idf = change_of(&mut cb, &fix).await;
    let c = cb.get_change(&idf).await.unwrap();
    assert!(c.deps.contains(&ida) && c.deps.contains(&idb), "{:?}", c.deps);
    assert!(cb.held("main").await.unwrap().is_empty());
    // The resolution travels: merged into b2, it clears the conflict there too.
    cb.merge("main", "b2", "human:me").await.unwrap();
    assert!(cb.held("b2").await.unwrap().is_empty());
    assert_eq!(ns(&mut cb, "b2").await.0, ns(&mut cb, "main").await.0);
}

/// Two branches that made these edits of `BASE`, both merged into a third one, `m`.
async fn conflicted(a: &str, b: &str) -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    for (branch, src) in [("a", a), ("b", b)] {
        cb.fork("main", branch).await.unwrap();
        match src.strip_prefix("- ") {
            Some(gone) => {
                let req = EditRequest { deletes: vec![gone.into()], source: Some("fn c(): Int { 2 }".into()), author: "agent:a".into(), ..Default::default() };
                cb.edit(branch, &req).await.unwrap();
            }
            None => {
                edit(&mut cb, branch, src, branch).await;
            }
        }
    }
    cb.fork("a", "m").await.unwrap();
    cb.merge("b", "m", "human:me").await.unwrap();
    cb
}

async fn held_names(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.held(branch).await.unwrap().into_iter().map(|h| h.name).collect()
}

/// What the branch's changes give, applied from nothing, is what it has.
async fn adds_up(cb: &mut Codebase, branch: &str) {
    let heads = heads(cb, branch).await;
    let made = cb.materialize(&heads).await.unwrap();
    assert_eq!(cb.put_ns(&made), ns(cb, branch).await.0);
}

#[tokio::test]
async fn a_conflict_can_be_settled_on_either_version() {
    let (ten, twenty) = ("fn f(): Int { 10 }", "fn f(): Int { 20 }");
    for keep in [ten, twenty] {
        let mut cb = conflicted(ten, twenty).await;
        assert_eq!(held_names(&mut cb, "m").await, ["f"]);
        let r = edit(&mut cb, "m", keep, "settle").await;
        assert!(!r.noop && r.held.is_empty() && r.unchanged.is_empty(), "{r:?}");
        assert!(held_names(&mut cb, "m").await.is_empty(), "settled on {keep}");
        let m = ns(&mut cb, "m").await.1;
        assert_eq!(cb.view(&m, "f").await.unwrap(), format!("fn f(): Int {{\n  {}\n}}", &keep[14..16]));
        adds_up(&mut cb, "m").await;
        // It is settled for everyone it reaches.
        for b in ["a", "b"] {
            cb.merge("m", b, "human:me").await.unwrap();
            assert!(held_names(&mut cb, b).await.is_empty());
            assert_eq!(ns(&mut cb, b).await.0, ns(&mut cb, "m").await.0);
        }
        // Saving it once more does nothing.
        assert!(edit(&mut cb, "m", keep, "again").await.noop);
    }
}

#[tokio::test]
async fn a_file_saved_for_something_else_settles_no_conflict() {
    let mut cb = conflicted("fn f(): Int { 10 }", "fn f(): Int { 20 }").await;
    let m = ns(&mut cb, "m").await.1;
    let f = cb.view(&m, "f").await.unwrap();
    let r = edit(&mut cb, "m", &format!("{f}\nfn k(): Int {{ 4 }}"), "k is four").await;
    assert_eq!((r.unchanged, r.held), (vec!["f".to_string()], vec!["f".to_string()]), "it says that f is still in conflict");
    let r = edit(&mut cb, "m", &format!("/// Four.\nfn k(): Int {{ 4 }}\n{f}"), "say so").await;
    assert_eq!((r.docs, r.held), (vec!["k".to_string()], vec!["f".to_string()]));
    assert_eq!(held_names(&mut cb, "m").await, ["f"]);
    let r = edit(&mut cb, "m", &f, "settle").await;
    assert!(r.held.is_empty());
    assert!(held_names(&mut cb, "m").await.is_empty());
    adds_up(&mut cb, "m").await;
}

#[tokio::test]
async fn a_conflict_with_a_deletion_can_be_settled_either_way() {
    for (a, b) in [("- f", "fn f(): Int { 20 }"), ("fn f(): Int { 20 }", "- f")] {
        for delete in [true, false] {
            let mut cb = conflicted(a, b).await;
            assert_eq!(held_names(&mut cb, "m").await, ["f"]);
            let req = EditRequest { author: "agent:a".into(), intent: "settle".into(), ..Default::default() };
            let req = if delete { EditRequest { deletes: vec!["f".into()], ..req } } else { EditRequest { source: Some("fn f(): Int { 20 }".into()), ..req } };
            cb.edit("m", &req).await.unwrap();
            assert!(held_names(&mut cb, "m").await.is_empty());
            assert_eq!(ns(&mut cb, "m").await.1.contains_key("f"), !delete);
            adds_up(&mut cb, "m").await;
        }
    }
}

#[tokio::test]
async fn renaming_a_name_in_conflict_settles_it_on_the_version_there() {
    let mut cb = conflicted("fn f(): Int { 10 }", "fn f(): Int { 20 }").await;
    let m = ns(&mut cb, "m").await.1;
    let req = EditRequest { renames: vec![("f".into(), "e".into())], author: "agent:a".into(), intent: "call it e".into(), ..Default::default() };
    let r = cb.edit("m", &req).await.unwrap();
    assert!(held_names(&mut cb, "m").await.is_empty());
    let after = ns(&mut cb, "m").await.1;
    assert_eq!(after["e"], m["f"]);
    assert_eq!(cb.view(&after, "c").await.unwrap(), "fn c(): Int {\n  e() + g()\n}");
    adds_up(&mut cb, "m").await;
    // Someone reading the change sees one move.
    let c = change_of(&mut cb, &r).await;
    assert_eq!(cb.get_change(&c).await.unwrap().told().count(), 1);
}

#[tokio::test]
async fn pick_brings_dependencies_and_back_out_respects_them() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let (before, _) = ns(&mut cb, "main").await;
    cb.fork("main", "dev").await.unwrap();
    let ra = edit(&mut cb, "dev", "fn helper(): Int { 7 }", "helper").await;
    let rb = edit(&mut cb, "dev", "fn user(): Int { helper() + k() }", "user").await;
    let (ida, idb) = (change_of(&mut cb, &ra).await, change_of(&mut cb, &rb).await);
    assert!(cb.get_change(&idb).await.unwrap().deps.contains(&ida), "user uses helper");

    // A change cannot sit in a set without what it depends on: picking user brings helper.
    let r = cb.pick(&idb, "main", "human:me").await.unwrap();
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Add { name, .. } if name == "helper")));
    let (_, m) = ns(&mut cb, "main").await;
    let (_, md) = ns(&mut cb, "dev").await;
    assert_eq!(m["user"], md["user"]);
    let list = cb.changes("main", 50).await.unwrap();
    let listed: Vec<&str> = list.changes.iter().map(|c| c.id.as_str()).collect();
    assert!(listed.contains(&ida.as_str()) && listed.contains(&idb.as_str()));
    // A short id works too.
    assert!(cb.pick(&shadow_core::short_hash(&idb), "main", "human:me").await.unwrap().noop);

    // Backing out helper alone would leave user without it.
    let e = cb.back_out(&ida, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.code, "dependents");
    assert!(e.message().contains("user"), "{}", e.message());
    cb.back_out(&ida, "main", true, "human:me").await.unwrap();
    assert_eq!(ns(&mut cb, "main").await.0, before);
}

#[tokio::test]
async fn backing_out_one_change_keeps_later_work() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "only").await.unwrap();
    edit(&mut cb, "main", "fn f(): Int { 10 }", "f").await;
    let rg = edit(&mut cb, "main", "fn g(): Int { 20 }", "g").await;
    edit(&mut cb, "main", "fn x(): Int { k() }", "x").await;
    let idg = change_of(&mut cb, &rg).await;
    let r = cb.back_out(&idg, "main", false, "human:me").await.unwrap();
    assert!(r.ops.iter().any(|o| matches!(o, PatchOp::Replace { name, .. } if name == "g")));
    let (h, m) = ns(&mut cb, "main").await;
    assert!(m.contains_key("x"));
    // The same as making only the other two edits.
    edit(&mut cb, "only", "fn f(): Int { 10 }", "f").await;
    edit(&mut cb, "only", "fn x(): Int { k() }", "x").await;
    assert_eq!(ns(&mut cb, "only").await.0, h);
    let e = cb.back_out(&idg, "main", false, "human:me").await.unwrap_err();
    assert!(e.message().contains("is backed out of 'main' already"), "{}", e.message());
    assert_eq!(cb.back_out(&idg, "only", false, "human:me").await.unwrap_err().code, "missing");
    // And applying all of it from nothing agrees.
    let hs = heads(&mut cb, "main").await;
    let m2 = cb.materialize(&hs).await.unwrap();
    assert_eq!(cb.put_ns(&m2), h);
}

#[tokio::test]
async fn types_and_their_users_are_derived_too() {
    let mut cb = fresh().await;
    edit(
        &mut cb,
        "main",
        "type P = { x: Int }\nfn mk(): P { P { x: 1 } }\nfn get(p: P): Int { p.x }\nfn use(): Int { get(mk()) }\nfn k(): Int { 3 }\n",
        "base",
    )
    .await;
    cb.fork("main", "t").await.unwrap();
    edit(&mut cb, "t", "type P = { x: Int, y: Int }\nfn mk(): P { P { x: 1, y: 2 } }", "P gets y").await;
    edit(&mut cb, "main", "fn k(): Int { 4 }", "k").await;
    cb.merge("t", "main", "human:me").await.unwrap();
    let (h, m) = ns(&mut cb, "main").await;
    let (_, mt) = ns(&mut cb, "t").await;
    assert_eq!(m["get"], mt["get"], "get was derived against the new P on both");
    let hs = heads(&mut cb, "main").await;
    let m2 = cb.materialize(&hs).await.unwrap();
    assert_eq!(cb.put_ns(&m2), h);
    assert!(matches!(&*cb.get_def(&m["P"]).await.unwrap(), Def::Type(_)));
}

/// A store from the frozen corpus, written before change sets.
async fn tutorial() -> Codebase {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/stores/tutorial");
    let store = MemoryStore::new();
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                let key = p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
                out.push((key, std::fs::read_to_string(&p).unwrap()));
            }
        }
    }
    let mut files = vec![];
    walk(&root, &root, &mut files);
    for (k, b) in files {
        if k.starts_with("refs/") {
            store.put_if_match(&k, &b, None).await.unwrap();
        } else {
            store.put_if_absent(&k, &b).await.unwrap();
        }
    }
    Codebase::new(Arc::new(store))
}

const TUTORIAL_NS: &str = "sh1_764b7f939a9fe2b2dbf9fa5f021230b9";

#[tokio::test]
async fn a_store_from_before_change_sets_reads_as_chained_changes() {
    let mut cb = tutorial().await;
    let (h, m) = ns(&mut cb, "main").await;
    assert_eq!(h, TUTORIAL_NS);
    cb.load_ns(&m).await.unwrap();
    let (ptr, _) = cb.get_branch("main").await.unwrap().unwrap();
    let set = cb.branch_set(&ptr).await.unwrap();
    assert_eq!(set.heads, vec![ptr.head.clone().unwrap()]);
    assert_eq!(set.heads, heads(&mut cb, "main").await);
    let g = cb.explore(&set.heads).await.unwrap();
    assert_eq!(g.nodes.len(), 16);
    let order = g.order(&g.closure(&set.heads));
    assert!(g.nodes.values().all(|c| c.legacy && c.deps.len() <= 1), "a chain");
    assert!(order.windows(2).all(|w| g.nodes[&w[1]].deps == vec![w[0].clone()]), "each depends on the one before");
    let list = cb.changes("main", 5).await.unwrap();
    assert_eq!(list.changes.len(), 5);
    assert!(list.more);
    assert_eq!(list.changes[0].id, set.heads[0]);

    // New work on top, merged and backed out again, leaves every hash as it was.
    cb.fork("main", "feature").await.unwrap();
    let r = edit(&mut cb, "feature", "fn tutorial.extra(): Int { 41 + 1 }", "extra").await;
    let id = change_of(&mut cb, &r).await;
    assert_eq!(cb.get_change(&id).await.unwrap().deps, set.heads, "depends on the chain it was made on");
    cb.merge("feature", "main", "human:me").await.unwrap();
    let (_, m2) = ns(&mut cb, "main").await;
    for (n, h) in &m {
        assert_eq!(m2.get(n), Some(h), "{n} keeps its hash");
    }
    assert!(m2.contains_key("tutorial.extra"));
    cb.back_out(&id, "main", false, "human:me").await.unwrap();
    assert_eq!(ns(&mut cb, "main").await.0, TUTORIAL_NS);
    // The log still reads the old patches.
    assert!(cb.log("main", 100).await.unwrap().len() >= 18);
}

#[tokio::test]
async fn a_legacy_patch_written_over_a_set_joins_it() {
    // A build without change sets writes a patch with no `set` over one that has it.
    let mut cb = fresh().await;
    let r1 = edit(&mut cb, "main", BASE, "base").await;
    let (ptr, etag) = cb.get_branch("main").await.unwrap().unwrap();
    let (_, m) = ns(&mut cb, "main").await;
    let r = cb.compute_edit(&m, &EditRequest { source: Some("fn k(): Int { 9 }".into()), ..Default::default() }).await.unwrap();
    let result = cb.put_ns(&r.ns);
    cb.flush().await.unwrap();
    let old = serde_json::json!({ "v": 1, "base": ptr.ns, "result": result, "parent": ptr.head, "author": "agent:old", "intent": "old build", "time": "2026-12-19T00:00:00.000Z", "ops": r.ops, "todos": [], "holes": [] });
    let ph = shadow_core::hash_of(&old);
    cb.store.put_if_absent(&format!("patches/{ph}"), &old.to_string()).await.unwrap();
    let next = serde_json::json!({ "v": 1, "ns": result, "head": ph, "seq": ptr.seq + 1 });
    cb.store.put_if_match("refs/ns/main", &next.to_string(), Some(&etag)).await.unwrap().unwrap();

    let first = change_of(&mut cb, &r1).await;
    assert_eq!(heads(&mut cb, "main").await, vec![ph.clone()]);
    let c = cb.get_change(&ph).await.unwrap();
    assert!(c.legacy);
    assert_eq!(c.deps, vec![first.clone()]);
    let r3 = edit(&mut cb, "main", "fn k(): Int { 10 }", "k again").await;
    let id3 = change_of(&mut cb, &r3).await;
    assert_eq!(cb.get_change(&id3).await.unwrap().deps, vec![ph.clone()]);
    let hs = heads(&mut cb, "main").await;
    let m3 = cb.materialize(&hs).await.unwrap();
    assert_eq!(cb.put_ns(&m3), ns(&mut cb, "main").await.0);
}

#[tokio::test]
async fn an_edit_answers_every_change_that_left_the_name_as_it_is() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    for b in ["a", "b"] {
        cb.fork("main", b).await.unwrap();
        edit(&mut cb, b, "fn k(): Int { 4 }", b).await;
        cb.merge(b, "main", "human:me").await.unwrap();
    }
    // Both wrote the same `k`; the next one replaces what both wrote.
    edit(&mut cb, "main", "fn k(): Int { 5 }", "five").await;
    edit(&mut cb, "b", "fn more(): Int { 1 }", "more").await;
    let r = cb.merge("b", "main", "human:me").await.unwrap();
    assert!(matches!(&r.ops[..], [PatchOp::Add { name, .. }] if name == "more"), "{:?}", r.ops);
    assert!(cb.held("main").await.unwrap().is_empty());
}

/// What the newest change of a branch is called.
async fn title(cb: &mut Codebase, branch: &str) -> String {
    cb.log(branch, 1).await.unwrap()[0].patch.intent.clone()
}

/// An edit without a message is called what it does. Its tests are named only when it has
/// nothing else, and callers that only follow along never are.
#[tokio::test]
async fn an_edit_without_a_message_says_what_it_does() {
    let mut cb = fresh().await;
    let mut titles = vec![];
    for src in [
        "fn price(): Int { 1 }",
        "fn total(): Int { price() * 2 }\nfn bill(): Int { total() }\ntest bill.adds { bill() == 2 }",
        "fn price(): Int { 3 }\nfn fee(): Int { 5 }",
        "test fee.is_five { fee() == 5 }",
    ] {
        edit(&mut cb, "main", src, "").await;
        titles.push(title(&mut cb, "main").await);
    }
    assert_eq!(titles, ["Add price", "Add total and bill", "Add fee, change price", "Add fee.is_five"]);

    let req =
        EditRequest { renames: vec![("fee".into(), "surcharge".into())], deletes: vec!["fee.is_five".into()], author: "agent:a".into(), ..Default::default() };
    cb.edit("main", &req).await.unwrap();
    assert_eq!(title(&mut cb, "main").await, "Rename fee to surcharge");
    // A message is kept as it was written.
    edit(&mut cb, "main", "fn price(): Int { 4 }", "raise it").await;
    assert_eq!(title(&mut cb, "main").await, "raise it");
}

/// So are a merge, a change picked from another branch, and one taken back.
#[tokio::test]
async fn a_merge_a_pick_and_a_back_out_name_the_change_they_are_about() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    for branch in ["one", "two"] {
        cb.fork("main", branch).await.unwrap();
    }
    edit(&mut cb, "one", "fn f(): Int { 10 }", "Ten").await;
    cb.merge("one", "main", "human:me").await.unwrap();
    assert_eq!(title(&mut cb, "main").await, "Merge one: Ten");

    edit(&mut cb, "two", "fn x(): Int { 1 }", "An x").await;
    let y = edit(&mut cb, "two", "fn y(): Int { x() }", "A y").await;
    edit(&mut cb, "two", "fn g(): Int { 20 }", "Twenty").await;
    cb.fork("main", "three").await.unwrap();
    cb.merge("two", "three", "human:me").await.unwrap();
    assert_eq!(title(&mut cb, "three").await, "Merge two: An x and 2 more");

    let y = change_of(&mut cb, &y).await;
    cb.pick(&y, "main", "human:me").await.unwrap();
    assert_eq!(title(&mut cb, "main").await, "Pick \"A y\" and 1 that it needs");
    cb.back_out(&y, "main", false, "human:me").await.unwrap();
    assert_eq!(title(&mut cb, "main").await, "Back out \"A y\"");
}
