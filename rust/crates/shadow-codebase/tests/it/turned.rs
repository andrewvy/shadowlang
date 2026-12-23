//! Two built-ins took their arguments in another order before 1.0. Code that was saved then stays
//! as it is, and still checks wherever that is asked again. New code gives them in today's order.

use shadow_codebase::fix::FixOptions;
use shadow_codebase::{Codebase, EditRequest, EditResult, PatchOp};
use shadow_store::MemoryStore;
use std::sync::Arc;

const PARTS: &str = "
type Msg = Wrapped(Never) | Added(Int)
type Row = { id: Int }
type Part = { view: Html<Never>, change: fn(Never) -> Msg }
fn wrap(n: Never): Msg { Wrapped(n) }
fn times(n: Int): Int { n * 10 }
";

const BEFORE: &str = "
fn named(view: Html<Never>): Html<Msg> { Html.map(wrap, view) }
fn constructor(view: Html<Never>): Html<Msg> { Html.map(Wrapped, view) }
fn written(view: Html<Never>): Html<Msg> { Html.map(fn(n: Never) => Wrapped(n), view) }
fn untyped(view: Html<Int>): Html<Msg> { Html.map(fn(n) => Added(times(n)), view) }
fn parameter(change: fn(Never) -> Msg, view: Html<Never>): Html<Msg> { Html.map(change, view) }
fn field(p: Part): Html<Msg> { Html.map(p.change, p.view) }
fn path(view: Html<Row>): Html<Int> { Html.map(.id, view) }
fn nested(view: Html<Never>): Html<Msg> { Html.map(fn(m) => m, Html.map(wrap, view)) }
fn two(xs: List<Int>): List<Int> { Task.mapUpTo(2, xs, times) }
fn upTo(limit: Int, xs: List<Int>): List<Int> { Task.mapUpTo(limit + 1, xs, fn(n) => times(n) + 1) }
";

fn request(source: &str) -> EditRequest {
    EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

/// A codebase as an earlier version left it.
async fn before(source: &str) -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb.edit("main", &request(PARTS)).await.unwrap();
    cb.edit("main", &EditRequest { saved_before: true, ..request(source) }).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    cb
}

/// The names that an edit moved, which it did not write.
fn followed(r: &EditResult) -> Vec<&str> {
    r.ops.iter().filter_map(|op| if let PatchOp::Propagate { name, .. } = op { Some(name.as_str()) } else { None }).collect()
}

#[tokio::test]
async fn code_with_the_order_of_an_earlier_version_goes_on() {
    let mut cb = before(BEFORE).await;
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    // It is what its own text gives, for a release and for a review.
    assert_eq!(cb.misread(&ns.for_release()).await.unwrap(), None);
    let all = cb.reached(ns.values()).await.unwrap();
    assert_eq!(cb.unread(&ns, &all).await.unwrap(), []);

    // It follows what it uses, as other code does.
    let r = cb.edit("main", &request("fn wrap(m: Never): Msg { let n = m; Wrapped(n) }\nfn times(n: Int): Int { n * 100 }")).await.unwrap();
    assert_eq!((followed(&r), r.todos.len()), (vec!["named", "nested", "two", "untyped", "upTo"], 0), "{r:?}");
}

#[tokio::test]
async fn new_code_gives_them_in_todays_order() {
    let mut cb = before("fn other(): Int { 1 }").await;
    let e = cb.edit("main", &request(BEFORE)).await.unwrap_err();
    let errors = e.detail["errors"].as_array().unwrap();
    assert_eq!(errors.len(), BEFORE.lines().filter(|l| !l.is_empty()).count());
    for e in errors {
        assert!(e["id"] == "S0302" && e["help"][0]["message"].as_str().unwrap().starts_with("the arguments go in another order"), "{e}");
    }

    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let fixed = cb.fix_source(&ns, BEFORE, &FixOptions { maybe: true, ..Default::default() }).await.unwrap();
    for (was, is) in [
        ("Html.map(fn(m) => m, Html.map(wrap, view))", "Html.map(Html.map(view, wrap), fn(m) => m)"),
        ("Html.map(p.change, p.view)", "Html.map(p.view, p.change)"),
        ("Html.map(.id, view)", "Html.map(view, .id)"),
        ("Task.mapUpTo(limit + 1, xs, fn(n) => times(n) + 1)", "Task.mapUpTo(xs, limit + 1, fn(n) => times(n) + 1)"),
    ] {
        assert!(BEFORE.contains(was) && fixed.source.contains(is), "{is}\n{}", fixed.source);
    }
    cb.edit("main", &request(&fixed.source)).await.unwrap();

    // What was saved in today's order is no other code when it is taken for older.
    let r = cb.edit("main", &EditRequest { saved_before: true, ..request(&fixed.source) }).await.unwrap();
    assert!(r.noop, "{r:?}");
}
