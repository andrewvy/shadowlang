//! Taking a change back: a change of its own does it, which goes wherever the branch's changes go.

use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap, Undo};
use shadow_store::MemoryStore;
use std::collections::BTreeMap;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    cb
}

fn request(intent: &str) -> EditRequest {
    EditRequest { author: "agent:a".into(), intent: intent.into(), ..Default::default() }
}

fn source(src: &str, intent: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), ..request(intent) }
}

fn rename(from: &str, to: &str) -> EditRequest {
    EditRequest { renames: vec![(from.into(), to.into())], ..request(&format!("call it {to}")) }
}

fn delete(name: &str) -> EditRequest {
    EditRequest { deletes: vec![name.into()], ..request(&format!("no more {name}")) }
}

/// Make an edit, and answer the change it recorded.
async fn change(cb: &mut Codebase, branch: &str, req: &EditRequest) -> String {
    let r = cb.edit(branch, req).await.unwrap_or_else(|e| panic!("{req:?}\n{}", e.message()));
    cb.change_id(r.patch.as_deref().unwrap()).await.unwrap()
}

async fn edit(cb: &mut Codebase, branch: &str, src: &str, intent: &str) -> String {
    change(cb, branch, &source(src, intent)).await
}

async fn back_out(cb: &mut Codebase, change: &str, branch: &str) -> EditResult {
    let r = cb.back_out(change, branch, false, "human:me").await.unwrap_or_else(|e| panic!("{}", e.message()));
    adds_up(cb, branch).await;
    r
}

async fn merge(cb: &mut Codebase, from: &str, into: &str) -> EditResult {
    let r = cb.merge(from, into, "human:me").await.unwrap();
    adds_up(cb, into).await;
    r
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// What each name of a branch says, by name.
async fn bodies(cb: &mut Codebase, branch: &str) -> BTreeMap<String, String> {
    let ns = ns_of(cb, branch).await;
    let mut out = BTreeMap::new();
    for n in ns.keys() {
        let text = cb.view(&ns, n).await.unwrap();
        let body = text[text.find('{').unwrap() + 1..].trim_end_matches('}').trim();
        out.insert(n.clone(), body.replace("\n  ", " "));
    }
    out
}

async fn body(cb: &mut Codebase, branch: &str, name: &str) -> Option<String> {
    bodies(cb, branch).await.remove(name)
}

/// The branch's changes, applied from nothing, give the names it has.
async fn adds_up(cb: &mut Codebase, branch: &str) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_heads(&ptr).await.unwrap();
    let made = cb.materialize(&heads).await.unwrap();
    if cb.put_ns(&made) != ptr.ns {
        let mut of = vec![];
        for ns in [ns_of(cb, branch).await, made] {
            let mut names: Vec<&String> = ns.keys().collect();
            names.sort();
            for n in names {
                of.push(cb.view(&ns, n).await.unwrap().replace('\n', " "));
            }
            of.push(format!("{:?}\n", ns.written()));
        }
        panic!("{branch} has, and its changes give:\n{}", of.join("\n"));
    }
}

/// What an operation did, in the order of the names.
fn ops(r: &EditResult) -> Vec<String> {
    let mut out: Vec<String> = r.ops.iter().map(|o| o.line().split("  ").next().unwrap().to_string()).collect();
    out.sort_by_key(|line| line.split_once(' ').unwrap().1.to_string());
    out
}

const BASE: &str = "fn price(): Int { 3 }\nfn count(): Int { 2 }\nfn total(): Int { price() * count() }\n";

/// `main` with `BASE` and a change to the price since, and `older`, which has that change too.
async fn a_bad_price() -> (Codebase, String) {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let bad = edit(&mut cb, "main", "fn price(): Int { 300 }", "in cents").await;
    cb.fork("main", "older").await.unwrap();
    (cb, bad)
}

#[tokio::test]
async fn what_a_branch_backed_out_stays_out_when_it_merges_an_older_one() {
    let (mut cb, bad) = a_bad_price().await;
    let r = back_out(&mut cb, &bad, "main").await;
    assert_eq!(ops(&r), ["~ price", "↻ total"]);
    // The older branch still has it, and uses what it changed.
    edit(&mut cb, "older", "fn half(): Int { total() / 2 }", "half").await;
    let r = merge(&mut cb, "older", "main").await;
    assert_eq!(ops(&r), ["+ half"]);
    assert_eq!(body(&mut cb, "main", "price").await.unwrap(), "3");
    // The other way it arrives like any change.
    let r = merge(&mut cb, "main", "older").await;
    assert_eq!(ops(&r), ["↻ half", "~ price", "↻ total"]);
    assert_eq!(cb.ns_hash_of("older").await.unwrap(), cb.ns_hash_of("main").await.unwrap());
}

#[tokio::test]
async fn a_change_is_backed_out_and_brought_back_by_name() {
    let (mut cb, bad) = a_bad_price().await;
    let (with, short) = (cb.ns_hash_of("main").await.unwrap(), shadow_core::short_hash(&bad));
    let r = back_out(&mut cb, &bad, "main").await;
    let out = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let out = cb.get_change(&out).await.unwrap();
    assert_eq!(out.intent, "Back out \"in cents\"");
    assert_eq!(out.undo, Some(Undo { change: bad.clone(), out: vec![bad.clone()], ..Undo::default() }));
    let out = out.id;
    let without = r.result;
    let e = cb.back_out(&bad, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.message(), format!("{short} is backed out of 'main' already: in cents"));

    // Each of these brings it back, and a merge takes that along too.
    for how in ["back out what backed it out", "pick it"] {
        cb.fork("main", how).await.unwrap();
        let r = if how == "pick it" { cb.pick(&bad, how, "human:me").await.unwrap() } else { back_out(&mut cb, &out, how).await };
        assert_eq!(r.result, with, "{how}");
        let back = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
        let c = cb.get_change(&back).await.unwrap();
        assert_eq!(c.intent, "Bring back \"in cents\"");
        assert_eq!(c.undo, Some(Undo { change: bad.clone(), back: vec![bad.clone()], ..Undo::default() }));
        assert!(cb.pick(&bad, how, "human:me").await.unwrap().noop);
        let e = cb.back_out(&out, how, false, "human:me").await.unwrap_err();
        assert_eq!(e.message(), format!("{short} is on '{how}' already: in cents"));

        // And so on, whichever of them is named.
        for (i, named) in [&bad, &back].into_iter().enumerate() {
            let again = format!("{how} {i}");
            cb.fork(how, &again).await.unwrap();
            assert_eq!(back_out(&mut cb, named, &again).await.result, without, "{again}");
            assert_eq!(cb.pick(&back, &again, "human:me").await.unwrap().result, with, "{again}");
            assert_eq!(cb.pick(&out, &again, "human:me").await.unwrap().result, without, "{again}");
        }
    }
    assert_eq!(merge(&mut cb, "pick it", "main").await.result, with);
}

async fn says(cb: &mut Codebase, branch: &str) -> String {
    cb.changes(branch, 1).await.unwrap().changes.remove(0).intent
}

/// What it says is for people: only its record makes a change one that takes another back.
#[tokio::test]
async fn no_change_is_a_back_out_by_its_words() {
    let (mut cb, bad) = a_bad_price().await;
    edit(&mut cb, "main", "fn half(): Int { total() / 2 }", "Back out \"in cents\"").await;
    let r = back_out(&mut cb, &bad, "main").await;
    assert_eq!(ops(&r), ["↻ half", "~ price", "↻ total"]);
}

#[tokio::test]
async fn what_a_back_out_takes_back_goes_where_it_goes() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "release").await.unwrap();
    let before = cb.ns_hash_of("release").await.unwrap();
    // The second of the two takes away what the first brought, so nothing is left of that to undo.
    let bad = edit(&mut cb, "main", "fn price(): Int { 300 }\nfn cents(): Int { 100 }", "in cents").await;
    change(&mut cb, "main", &delete("cents")).await;
    let r = cb.back_out(&bad, "main", true, "human:me").await.unwrap();
    assert_eq!(ops(&r), ["~ price", "↻ total"]);
    let out = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let r = cb.pick(&out, "release", "human:me").await.unwrap();
    assert_eq!(r.result, before, "{:?}", ops(&r));
    adds_up(&mut cb, "release").await;
}

#[tokio::test]
async fn only_what_builds_on_a_change_holds_it() {
    let (mut cb, bad) = a_bad_price().await;
    // This one uses what it changed, and these change it again or use what is new with that.
    edit(&mut cb, "main", "fn half(): Int { price() / 2 }", "half").await;
    let tax = edit(&mut cb, "main", "fn price(): Int { tax() + 300 }\nfn tax(): Int { 57 }", "with tax").await;
    let shown = edit(&mut cb, "main", "fn shown(): Int { tax() }", "show the tax").await;
    let before = cb.ns_hash_of("main").await.unwrap();
    let [bad, tax, shown] = [bad, tax, shown].map(|id| shadow_core::short_hash(&id));
    let e = cb.back_out(&bad, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.code, "dependents");
    assert_eq!(e.message(), format!("cannot back out {bad}: 2 changes on 'main' build on it: {tax} with tax; {shown} show the tax"));
    let r = cb.back_out(&bad, "main", true, "human:me").await.unwrap();
    assert_eq!(ops(&r), ["↻ half", "~ price", "- shown", "- tax", "↻ total"]);
    adds_up(&mut cb, "main").await;
    assert_eq!(body(&mut cb, "main", "half").await.unwrap(), "price() / 2");
    let intent = "Back out \"in cents\" and 2 that need it";
    assert_eq!(says(&mut cb, "main").await, intent);

    // All of them are out now, and each comes back with what it needs.
    for (id, is) in [(&bad, "in cents"), (&tax, "with tax"), (&shown, "show the tax")] {
        let e = cb.back_out(id, "main", true, "human:me").await.unwrap_err();
        assert_eq!(e.message(), format!("{id} is backed out of 'main' already: {is}"));
    }
    let by = shadow_core::short_hash(&cb.changes("main", 1).await.unwrap().changes[0].id);
    for (id, did, called) in [
        (&bad, vec!["↻ half", "~ price", "↻ total"], "Bring back \"in cents\""),
        (&tax, vec!["↻ half", "~ price", "+ tax", "↻ total"], "Bring back \"with tax\" and 1 more"),
        (&shown, vec!["↻ half", "~ price", "+ shown", "+ tax", "↻ total"], "Bring back \"show the tax\" and 2 more"),
        (&by, vec!["↻ half", "~ price", "+ shown", "+ tax", "↻ total"], "Bring back \"in cents\" and 2 more"),
    ] {
        cb.fork("main", called).await.unwrap();
        let r = if id == &by { back_out(&mut cb, id, called).await } else { cb.pick(id, called, "human:me").await.unwrap() };
        assert_eq!(ops(&r), did);
        assert_eq!(r.result == before, did.len() == 5);
        assert_eq!(says(&mut cb, called).await, called);
        adds_up(&mut cb, called).await;
    }
    // Now each of them is one that can be backed out.
    let r = back_out(&mut cb, &shown, "Bring back \"in cents\" and 2 more").await;
    assert_eq!(ops(&r), ["- shown"]);
}

#[tokio::test]
async fn changes_are_backed_out_one_after_the_other() {
    let (mut cb, bad) = a_bad_price().await;
    let start = {
        cb.fork("main", "start").await.unwrap();
        back_out(&mut cb, &bad, "start").await.result
    };
    let tax = edit(&mut cb, "main", "fn price(): Int { 357 }", "with tax").await;
    let more = edit(&mut cb, "main", "fn price(): Int { 400 }", "more").await;
    let end = cb.ns_hash_of("main").await.unwrap();
    // The last first: what is backed out by then is no reason to hold one that it builds on.
    for id in [&more, &tax, &bad] {
        back_out(&mut cb, id, "main").await;
    }
    assert_eq!(cb.ns_hash_of("main").await.unwrap(), start);
    // Back again one after the other, or all at once with the last one.
    cb.fork("main", "at once").await.unwrap();
    for id in [&bad, &tax, &more] {
        cb.pick(id, "main", "human:me").await.unwrap();
        assert_eq!(says(&mut cb, "main").await, format!("Bring back \"{}\"", cb.get_change(id).await.unwrap().intent));
        adds_up(&mut cb, "main").await;
    }
    assert_eq!(cb.ns_hash_of("main").await.unwrap(), end);
    assert_eq!(cb.pick(&more, "at once", "human:me").await.unwrap().result, end);
    assert_eq!(says(&mut cb, "at once").await, "Bring back \"more\" and 2 more");
}

#[tokio::test]
async fn what_came_after_a_back_out_goes_with_it() {
    let (mut cb, bad) = a_bad_price().await;
    let out = back_out(&mut cb, &bad, "main").await;
    let out = cb.change_id(out.patch.as_deref().unwrap()).await.unwrap();
    let four = edit(&mut cb, "main", "fn price(): Int { 4 }", "four").await;
    let [short, out, four_short] = [&bad, &out, &four].map(|id| shadow_core::short_hash(id));
    let help = async |cb: &mut Codebase, id: &str| {
        let e = cb.pick(id, "main", "human:me").await.unwrap_err();
        (e.message(), e.help.into_iter().map(|h| h.message).collect::<Vec<_>>().join("\n"))
    };
    let says_why = format!("cannot bring back {short}: 1 change on 'main' is in the way: {four_short} four");
    assert_eq!(help(&mut cb, &bad).await, (says_why.clone(), format!("back that out first: `shadow back-out {four_short} --on main`")));
    let e = cb.back_out(&out, "main", false, "human:me").await.unwrap_err();
    assert_eq!((e.message(), e.help[0].message.as_str()), (says_why, "back them out too with `--with-dependents`"));
    cb.back_out(&out, "main", true, "human:me").await.unwrap();
    adds_up(&mut cb, "main").await;
    assert_eq!(body(&mut cb, "main", "price").await.unwrap(), "300");
    assert_eq!(says(&mut cb, "main").await, "Bring back \"in cents\" instead of 1 other");
    // And the other way around: that one was made without this one.
    let says_why = format!("cannot bring back {four_short}: 1 change on 'main' is in the way: {short} in cents");
    assert_eq!(help(&mut cb, &four).await, (says_why, format!("back that out first: `shadow back-out {short} --on main`")));
    let last = cb.changes("main", 1).await.unwrap().changes.remove(0).id;
    cb.back_out(&last, "main", false, "human:me").await.unwrap();
    adds_up(&mut cb, "main").await;
    assert_eq!(body(&mut cb, "main", "price").await.unwrap(), "4");
    assert_eq!(says(&mut cb, "main").await, "Back out \"in cents\" and bring back 1 other");
}

#[tokio::test]
async fn a_name_goes_back_with_what_calls_it() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let renamed = change(&mut cb, "main", &rename("price", "cost")).await;
    cb.fork("main", "older").await.unwrap();
    edit(&mut cb, "main", "fn half(): Int { cost() / 2 }", "half").await;
    let r = back_out(&mut cb, &renamed, "main").await;
    assert_eq!(ops(&r), ["→ cost renamed to price"]);
    assert_eq!(body(&mut cb, "main", "half").await.unwrap(), "price() / 2");
    assert_eq!(body(&mut cb, "main", "total").await.unwrap(), "price() * count()");
    // Code that knows only the other name follows as well.
    edit(&mut cb, "older", "fn double(): Int { cost() * 2 }", "double").await;
    merge(&mut cb, "older", "main").await;
    assert_eq!(body(&mut cb, "main", "double").await.unwrap(), "price() * 2");
}

#[tokio::test]
async fn code_that_is_there_again_calls_things_by_their_names_now() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let gone = change(&mut cb, "main", &delete("total")).await;
    change(&mut cb, "main", &rename("price", "cost")).await;
    edit(&mut cb, "main", "fn count(): Int { 20 }", "more").await;
    let r = back_out(&mut cb, &gone, "main").await;
    assert_eq!(ops(&r), ["+ total"]);
    assert_eq!(body(&mut cb, "main", "total").await.unwrap(), "cost() * count()");
    let ns = ns_of(&mut cb, "main").await;
    let (total, count) = (cb.get_def(&ns["total"]).await.unwrap(), ns["count"].clone());
    assert!(shadow_lang::core::direct_deps(&total).0.contains(&count), "the count of now");

    // Nothing comes back that would call what is gone.
    let total_gone = change(&mut cb, "main", &delete("total")).await;
    change(&mut cb, "main", &rename("count", "amount")).await;
    let count_gone = change(&mut cb, "main", &delete("amount")).await;
    let by = shadow_core::short_hash(&count_gone);
    let e = cb.back_out(&total_gone, "main", false, "human:me").await.unwrap_err();
    assert_eq!((e.code.as_str(), e.message()), ("conflict", format!("`total` would call `count` again, which is gone since {by} no more amount")));
    assert_eq!(e.help[0].message, format!("back that out first: `shadow back-out {by} --on main`"));
    back_out(&mut cb, &count_gone, "main").await;
    back_out(&mut cb, &total_gone, "main").await;
    assert_eq!(body(&mut cb, "main", "total").await.unwrap(), "cost() * amount()");
}

#[tokio::test]
async fn code_that_no_longer_fits_is_to_do() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let as_text = edit(&mut cb, "main", "fn count(): Text { \"2\" }\nfn total(): Text { count() }", "counts are text").await;
    edit(&mut cb, "main", "fn label(): Text { \"x \" ++ count() }", "label").await;
    let text = shadow_core::short_hash(&ns_of(&mut cb, "main").await["count"]);
    let r = back_out(&mut cb, &as_text, "main").await;
    assert_eq!(ops(&r), ["~ count", "~ total"]);
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["label"]);
    // It goes on with the count it was written with until someone writes it again.
    assert_eq!(body(&mut cb, "main", "label").await.unwrap(), format!("\"x \" ++ {text}()"));
    edit(&mut cb, "main", "fn label(): Text { \"x \" ++ Int.toText(count()) }", "a label again").await;
    adds_up(&mut cb, "main").await;
}

/// `main` with the prices of two people for one thing, held as a conflict, and their changes.
async fn two_prices() -> (Codebase, [String; 2]) {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "work").await.unwrap();
    let mine = edit(&mut cb, "main", "fn price(): Int { 4 }", "four").await;
    let theirs = edit(&mut cb, "work", "fn price(): Int { 5 }", "five").await;
    merge(&mut cb, "work", "main").await;
    assert_eq!(held(&mut cb, "main").await, ["price"]);
    (cb, [mine, theirs])
}

async fn held(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.held(branch).await.unwrap().into_iter().map(|h| h.name).collect()
}

#[tokio::test]
async fn backing_out_one_side_of_a_conflict_settles_it() {
    let (mut cb, both) = two_prices().await;
    let followed = body(&mut cb, "main", "price").await.unwrap();
    for (i, id) in both.iter().enumerate() {
        let on = format!("without {i}");
        cb.fork("main", &on).await.unwrap();
        let r = back_out(&mut cb, id, &on).await;
        let left = ["5", "4"][i];
        assert_eq!(body(&mut cb, &on, "price").await.unwrap(), left);
        assert!(!r.noop);
        assert_eq!(ops(&r).contains(&"↻ total".to_string()), left != followed, "{:?}", ops(&r));
        assert!(held(&mut cb, &on).await.is_empty());
        // One that has both, still at odds, takes that over.
        let to = format!("into {i}");
        cb.fork("main", &to).await.unwrap();
        merge(&mut cb, &on, &to).await;
        assert!(held(&mut cb, &to).await.is_empty());
        assert_eq!(body(&mut cb, &to, "price").await.unwrap(), left);
    }
}

#[tokio::test]
async fn what_settled_a_conflict_is_not_taken_back_to_one() {
    let (mut cb, both) = two_prices().await;
    let settled = edit(&mut cb, "main", "fn price(): Int { 6 }", "six").await;
    let e = cb.back_out(&settled, "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.message(), "without what is to be backed out, `price` is changed two ways again");
    let e = cb.back_out(&both[0], "main", false, "human:me").await.unwrap_err();
    assert_eq!(e.code, "dependents");
    // Without one of the two there is one way left.
    let r = cb.back_out(&both[0], "main", true, "human:me").await.unwrap();
    assert_eq!(ops(&r), ["~ price", "↻ total"]);
    assert_eq!(body(&mut cb, "main", "price").await.unwrap(), "5");
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn names_that_moved_around_go_back() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let start = cb.ns_hash_of("main").await.unwrap();
    // One takes the name that another gave up, with a new body.
    let moves = EditRequest {
        renames: vec![("count".into(), "amount".into()), ("price".into(), "count".into())],
        ..source("fn count(): Int { 30 }", "move names around")
    };
    let moved = change(&mut cb, "main", &moves).await;
    assert_eq!(body(&mut cb, "main", "total").await.unwrap(), "count() * amount()");
    let r = back_out(&mut cb, &moved, "main").await;
    assert_eq!(r.result, start);
    assert_eq!(ops(&r), ["→ amount renamed to count", "→ count renamed to price", "~ price", "↻ total"]);

    // Two that traded names can't be told apart from two that were each written again.
    let trade = EditRequest { renames: vec![("price".into(), "x".into()), ("count".into(), "price".into()), ("x".into(), "count".into())], ..request("trade") };
    let r = cb.edit("main", &trade).await;
    let Ok(r) = r else { return };
    let traded = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let e = cb.back_out(&traded, "main", false, "human:me").await.unwrap_err();
    assert!(e.message().contains("traded names"), "{}", e.message());
}

#[tokio::test]
async fn docs_go_along_with_the_names() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "/// What one costs.\nfn price(): Int { 3 }", "base").await;
    let renamed = change(&mut cb, "main", &rename("price", "cost")).await;
    back_out(&mut cb, &renamed, "main").await;
    let (ns, map) = (ns_of(&mut cb, "main").await, cb.doc_map("main").await.unwrap());
    assert_eq!(cb.find_doc(&ns, &map, "price").await.unwrap().unwrap().obj.part.md.trim(), "What one costs.");
    assert!(cb.find_doc(&ns, &map, "cost").await.unwrap().is_none());
}

/// A type that only these definitions may look inside.
fn email(by: &str) -> String {
    format!("opaque type Email = {{ raw: Text }} for {by}\n")
}

/// Who may look inside it on a branch.
async fn inside(cb: &mut Codebase, branch: &str) -> String {
    let ns = ns_of(cb, branch).await;
    let text = cb.view(&ns, "Email").await.unwrap();
    text.split_once(" for ").unwrap().1.trim().to_string()
}

#[tokio::test]
async fn who_may_look_inside_goes_back_too() {
    let mut cb = fresh().await;
    let base = email("email.make, email.show") + "fn email.make(raw: Text): Email { Email { raw: raw } }\nfn email.show(e: Email): Text { e.raw }";
    edit(&mut cb, "main", &base, "base").await;
    let host = email("email.make, email.show, email.host") + "fn email.host(e: Email): Text { e.raw }";
    let host = edit(&mut cb, "main", &host, "host").await;
    cb.fork("main", "older").await.unwrap();
    let size = email("email.make, email.show, email.host, email.size") + "fn email.size(e: Email): Text { e.raw }";
    edit(&mut cb, "main", &size, "size").await;
    let r = back_out(&mut cb, &host, "main").await;
    assert_eq!(ops(&r), ["- email.host", "- email.host may no longer look inside Email"]);
    assert_eq!(inside(&mut cb, "main").await, "email.make, email.show, email.size");
    // It stays that way with a branch that had let it in, and comes back with it.
    edit(&mut cb, "older", "fn hosts(e: Email): Text { email.show(e) }", "hosts").await;
    merge(&mut cb, "older", "main").await;
    assert_eq!(inside(&mut cb, "main").await, "email.make, email.show, email.size");
    let r = cb.pick(&host, "main", "human:me").await.unwrap();
    assert_eq!(ops(&r), ["+ email.host", "+ email.host may look inside Email"]);
    adds_up(&mut cb, "main").await;
}

#[tokio::test]
async fn what_others_did_as_well_stays_until_theirs_is_taken_back_too() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let start = cb.ns_hash_of("main").await.unwrap();
    cb.fork("main", "work").await.unwrap();
    let mine = edit(&mut cb, "main", "fn price(): Int { 4 }", "four").await;
    let theirs = edit(&mut cb, "work", "fn price(): Int { 4 }", "four as well").await;
    let four = merge(&mut cb, "work", "main").await.base;
    assert_eq!(back_out(&mut cb, &mine, "main").await.result, four);
    assert_eq!(back_out(&mut cb, &theirs, "main").await.result, start);
    // Each of them is enough to have it back.
    for id in [&mine, &theirs] {
        cb.fork("main", id).await.unwrap();
        assert_eq!(cb.pick(id, id, "human:me").await.unwrap().result, four);
        adds_up(&mut cb, id).await;
    }
}

#[tokio::test]
async fn code_that_a_change_let_look_inside_a_type_goes_with_it() {
    let mut cb = fresh().await;
    let base = email("email.make") + "fn email.make(raw: Text): Email { Email { raw: raw } }\nfn email.show(e: Email): Text { \"?\" }";
    edit(&mut cb, "main", &base, "base").await;
    // This change writes nothing else.
    let lets = edit(&mut cb, "main", &email("email.make, email.show"), "let it look").await;
    let r = back_out(&mut cb, &lets, "main").await;
    assert_eq!(ops(&r), ["- email.show may no longer look inside Email"]);
    assert_eq!(inside(&mut cb, "main").await, "email.make");
    cb.pick(&lets, "main", "human:me").await.unwrap();
    assert_eq!(inside(&mut cb, "main").await, "email.make, email.show");
    let shows = edit(&mut cb, "main", "fn email.show(e: Email): Text { e.raw }", "show it").await;
    let e = cb.back_out(&lets, "main", false, "human:me").await.unwrap_err();
    let [lets_short, shows] = [&lets, &shows].map(|id| shadow_core::short_hash(id));
    assert_eq!(e.message(), format!("cannot back out {lets_short}: 1 change on 'main' builds on it: {shows} show it"));
    cb.back_out(&lets, "main", true, "human:me").await.unwrap();
    adds_up(&mut cb, "main").await;
    assert_eq!(inside(&mut cb, "main").await, "email.make");
    assert_eq!(body(&mut cb, "main", "email.show").await.unwrap(), "\"?\"");
}

#[tokio::test]
async fn what_was_backed_out_for_another_reason_stays_out() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    let checkout = edit(&mut cb, "main", "fn checkout(): Int { total() }", "checkout").await;
    let coupons = edit(&mut cb, "main", "fn coupon(): Int { 1 }", "coupons").await;
    edit(&mut cb, "main", "fn checkout(): Int { total() - coupon() }", "checkout with coupons").await;
    let r = cb.back_out(&coupons, "main", true, "human:me").await.unwrap();
    assert_eq!(ops(&r), ["~ checkout", "- coupon"]);
    assert_eq!(body(&mut cb, "main", "checkout").await.unwrap(), "total()");
    // Without a checkout nothing needs the coupons to be out, but nobody asked for them either.
    let r = back_out(&mut cb, &checkout, "main").await;
    assert_eq!(ops(&r), ["- checkout"]);
    let out = cb.changes("main", 1).await.unwrap().changes.remove(0).id;
    let r = back_out(&mut cb, &out, "main").await;
    assert_eq!(ops(&r), ["+ checkout"]);
    assert_eq!(body(&mut cb, "main", "checkout").await.unwrap(), "total()");
}

#[tokio::test]
async fn an_older_branch_changes_what_was_backed_out() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "without").await.unwrap();
    let bad = edit(&mut cb, "main", "fn price(): Int { 300 }", "in cents").await;
    cb.fork("main", "with").await.unwrap();
    back_out(&mut cb, &bad, "main").await;

    // One that was made on what is there now is the next version, as if nothing had happened.
    edit(&mut cb, "without", "fn price(): Int { 4 }", "four").await;
    for (from, into) in [("without", "main"), ("main", "without")] {
        let on = format!("{from} into {into}");
        cb.fork(into, &on).await.unwrap();
        merge(&mut cb, from, &on).await;
        assert!(held(&mut cb, &on).await.is_empty(), "{on}");
        assert_eq!(body(&mut cb, &on, "price").await.unwrap(), "4", "{on}");
    }

    // One that was made on what was backed out is at odds with that.
    let dear = edit(&mut cb, "with", "fn price(): Int { 350 }", "dearer").await;
    merge(&mut cb, "with", "main").await;
    assert_eq!(held(&mut cb, "main").await, ["price"]);
    assert_eq!(body(&mut cb, "main", "price").await.unwrap(), "3");
    for (how, is) in [("bring back what it was made on", "350"), ("back it out too", "3")] {
        cb.fork("main", how).await.unwrap();
        if is == "3" {
            back_out(&mut cb, &dear, how).await
        } else {
            cb.pick(&bad, how, "human:me").await.unwrap()
        };
        adds_up(&mut cb, how).await;
        assert!(held(&mut cb, how).await.is_empty(), "{how}");
        assert_eq!(body(&mut cb, how, "price").await.unwrap(), is, "{how}");
    }
}

#[tokio::test]
async fn two_branches_back_out_the_same_change() {
    let (mut cb, bad) = a_bad_price().await;
    for branch in ["main", "older"] {
        back_out(&mut cb, &bad, branch).await;
    }
    edit(&mut cb, "older", "fn price(): Int { 7 }", "seven").await;
    for (from, into) in [("older", "main"), ("main", "older")] {
        merge(&mut cb, from, into).await;
        assert!(held(&mut cb, into).await.is_empty());
        assert_eq!(body(&mut cb, into, "price").await.unwrap(), "7");
    }
}

/// Where two sides say different things of a change, whoever changed something since they parted
/// has it their way.
#[tokio::test]
async fn one_side_changes_its_mind_twice() {
    let (mut cb, bad) = a_bad_price().await;
    // `twice` takes it back and brings it back: it is where they parted.
    for (start, is) in [("in effect", "3"), ("out", "300")] {
        let [once, twice] = ["once", "twice"].map(|b| format!("{b}, {start}"));
        for b in [&once, &twice] {
            cb.fork("main", b).await.unwrap();
        }
        let flip = async |cb: &mut Codebase, branch: &str, out: bool| {
            if out { cb.back_out(&bad, branch, false, "human:me").await } else { cb.pick(&bad, branch, "human:me").await }.unwrap();
        };
        let was_in = start == "in effect";
        flip(&mut cb, &once, was_in).await;
        flip(&mut cb, &twice, was_in).await;
        flip(&mut cb, &twice, !was_in).await;
        for (from, into) in [(&twice, &once), (&once, &twice)] {
            merge(&mut cb, from, into).await;
            assert_eq!(body(&mut cb, into, "price").await.unwrap(), is, "{into}");
            assert!(held(&mut cb, into).await.is_empty(), "{into}");
        }
        if was_in {
            back_out(&mut cb, &bad, "main").await;
        }
    }
}

#[tokio::test]
async fn a_name_that_was_deleted_by_mistake_goes_on() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", "fn count(): Int { 2 }", "base").await;
    cb.fork("main", "older").await.unwrap();
    let gone = change(&mut cb, "main", &delete("count")).await;
    back_out(&mut cb, &gone, "main").await;
    change(&mut cb, "main", &rename("count", "amount")).await;
    // Code of a branch that knows none of this calls it what it is called now.
    edit(&mut cb, "older", "fn twice(): Int { count() * 2 }", "twice").await;
    merge(&mut cb, "older", "main").await;
    assert_eq!(body(&mut cb, "main", "twice").await.unwrap(), "amount() * 2");
}

/// A back-out can leave all code as it is. What is done to those names after it knows of it all
/// the same.
#[tokio::test]
async fn a_back_out_counts_where_it_changes_no_code() {
    let mut cb = fresh().await;
    edit(&mut cb, "main", BASE, "base").await;
    cb.fork("main", "release").await.unwrap();
    let start = cb.ns_hash_of("main").await.unwrap();
    let bad = edit(&mut cb, "main", "fn price(): Int { 300 }", "in cents").await;
    let same = edit(&mut cb, "main", "fn price(): Int { 3 }", "as before").await;
    let r = cb.back_out(&bad, "main", true, "human:me").await.unwrap();
    assert_eq!((ops(&r), r.result), (vec![], start.clone()));
    let out = cb.get_change(&cb.change_id(r.patch.as_deref().unwrap()).await.unwrap()).await.unwrap();
    let price = ns_of(&mut cb, "main").await["price"].clone();
    assert_eq!(out.undo.unwrap().kept.into_iter().collect::<Vec<_>>(), [("price".to_string(), Some(price))]);
    let five = edit(&mut cb, "main", "fn price(): Int { 5 }", "five").await;
    let r = back_out(&mut cb, &five, "main").await;
    let last = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    assert_eq!(cb.pick(&last, "release", "human:me").await.unwrap().result, start);
    adds_up(&mut cb, "release").await;
    for id in [&bad, &same, &five] {
        let e = cb.back_out(id, "release", false, "human:me").await.unwrap_err();
        assert!(e.message().contains("is backed out of 'release' already"), "{}", e.message());
    }
}
