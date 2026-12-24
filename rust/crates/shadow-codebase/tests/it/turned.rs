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

/// The error that a definition gets, or None if it is saved.
async fn told(cb: &mut Codebase, source: &str, saved_before: bool) -> Option<String> {
    let e = cb.edit("main", &EditRequest { saved_before, ..request(source) }).await.err()?;
    Some(e.detail["errors"][0]["id"].as_str().unwrap().to_string())
}

#[tokio::test]
async fn labels_go_with_the_data_in_either_order() {
    let helpers = "
fn send(xs: List<Text>): List<Int> / {Log} { Task.mapUpTo(4, xs, fn(x) => { Log.info(x); 1 }) }
fn same(limit: Option<Int>, xs: List<Text>): List<Text> { Task.mapUpTo(Option.withDefault(limit, 4), xs, fn(x) => x) }
fn each<e>(limit: Int, xs: List<Text>, f: fn(Text) -> Int / {e}): List<Int> / {e} { Task.mapUpTo(limit, xs, f) }
fn show(view: Html<Text>, t: Text): Html<Text> { Html.map(fn(m) => m ++ t, view) }
";
    let today = "
fn send(xs: List<Text>): List<Int> / {Log} { Task.mapUpTo(xs, 4, fn(x) => { Log.info(x); 1 }) }
fn same(limit: Option<Int>, xs: List<Text>): List<Text> { Task.mapUpTo(xs, Option.withDefault(limit, 4), fn(x) => x) }
fn each<e>(limit: Int, xs: List<Text>, f: fn(Text) -> Int / {e}): List<Int> / {e} { Task.mapUpTo(xs, limit, f) }
fn show(view: Html<Text>, t: Text): Html<Text> { Html.map(view, fn(m) => m ++ t) }
";
    let uses = [
        ("fn a(xs: List<Text @Personal>): List<Int> / {Log} { send(xs) }", Some("S0340")),
        ("fn a(xs: List<Text @Personal>): List<Text> { same(None, xs) }", Some("S0341")),
        ("fn a(xs: List<Text @Personal>): List<Text> @Personal { same(None, xs) }", None),
        ("fn a(xs: List<Text @Personal>): List<Int> / {Log} { each(2, xs, fn(x) => { Log.info(x); 1 }) }", Some("S0340")),
        ("fn a(xs: List<Text @Personal>): List<Int> { each(2, xs, Text.length) }", None),
        ("fn a(view: Html<Text>, t: Text @Personal): Html<Text> { show(view, t) }", Some("S0341")),
        ("fn a(xs: List<Text @Secret>): List<Int> @Secret / {Log} { send(xs) }", Some("S0340")),
        ("fn a(xs: List<Text @Secret>): List<Text> { same(Some(3), xs) }", Some("S0341")),
        ("fn a(xs: List<Text>): List<Int> / {Log} { each(2, same(None, xs), fn(x) => { Log.info(x); 1 }) }", None),
    ];
    for (code, saved_before) in [(helpers, true), (today, false)] {
        let mut cb = before("fn other(): Int { 1 }").await;
        cb.edit("main", &EditRequest { saved_before, ..request(code) }).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
        for (source, id) in uses {
            assert_eq!(told(&mut cb, source, false).await.as_deref(), id, "{source}\n{code}");
        }
    }

    // The code itself, checked again as it was saved.
    let mut cb = before("fn other(): Int { 1 }").await;
    for (source, id) in [
        ("fn a(xs: List<Text @Personal>): List<Int> / {Log} { Task.mapUpTo(4, xs, fn(x) => { Log.info(x); 1 }) }", Some("S0340")),
        ("fn a(xs: List<Text @Personal>): List<Text> { Task.mapUpTo(4, xs, fn(x) => x) }", Some("S0341")),
        ("fn a(xs: List<Text @Personal>, n: Int): List<Text> @Personal { Task.mapUpTo(n, xs, fn(x) => x) }", None),
        ("fn a(view: Html<Text>, t: Text @Personal): Html<Text> { Html.map(fn(m) => m ++ t, view) }", Some("S0341")),
    ] {
        assert_eq!(told(&mut cb, source, true).await.as_deref(), id, "{source}");
    }
}

#[tokio::test]
async fn an_err_of_a_type_from_before_decides_what_any_err_does() {
    let mut cb = before(
        "
type Outcome = Fine | Err
type State = Open | Closed
type Hit = { n: Int }
table hits: Table<Text, Hit>
fn tx<a>(f: fn() -> a / {Db}): Option<a> / {Db} { Table.tryAtomic(f) }
",
    )
    .await;
    let decided = "if Text.startsWith(k, \"a\") { YES } else { NO }";
    let writes = format!("fn() => {{ Table.put(hits, \"a\", Hit {{ n: 1 }}); {decided} }}");
    for source in [
        format!("fn a(k: Text @Secret): TYPE @Secret / {{Db}} {{ Table.atomic({writes}) }}"),
        format!("fn a(k: Text @Secret): Option<TYPE> @Secret / {{Db}} {{ Table.tryAtomic({writes}) }}"),
        format!("fn a(k: Text @Secret): Option<TYPE> @Secret / {{Db}} {{ tx({writes}) }}"),
        format!("fn job(k: Text @Secret): TYPE @Secret {{ {decided} }}\nfn a(k: Text @Secret): Unit / {{Jobs}} {{ Jobs.enqueue(job, k) }}"),
    ] {
        for (ty, yes, no, id) in [("Outcome", "Outcome.Fine", "Outcome.Err", Some("S0348")), ("State", "Open", "Closed", None)] {
            let source = source.replace("TYPE", ty).replace("YES", yes).replace("NO", no);
            assert_eq!(told(&mut cb, &source, false).await.as_deref(), id, "{source}");
        }
    }
}
