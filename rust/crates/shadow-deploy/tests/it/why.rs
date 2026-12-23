//! What a failed test says: the part of it that was false, and what was in that.

use crate::live::Live;
use shadow_codebase::NsMap;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::records::{TestResult, evidence_core};
use shadow_deploy::testruns::TestTime;
use shadow_deploy::why::MOST;

const APP: &str = r#"
type Line = { sku: Text, qty: Int, price: Int }
type Order = { id: Int, lines: List<Line>, paid: Bool }
type Shape = Circle(Int) | Square(Int, Int)
opaque type Money = { cents: Int } for Money.of, Money.cents
opaque type Pin = { n: Int } for Pin.of, Pin.same
impl Show<Money> { fn show(m: Money): Text { "${Money.cents(m)} cents" } }
impl Eq<Money> { fn eq(a: Money, b: Money): Bool { Money.cents(a) == Money.cents(b) } }

fn Money.of(cents: Int): Money { Money { cents } }
fn Money.cents(m: Money): Int { m.cents }
fn Pin.of(n: Int): Pin { Pin { n } }
fn Pin.same(a: Pin, b: Pin): Bool { a.n == b.n }

fn order(): Order {
  Order { id: 7, lines: [Line { sku: "tea", qty: 2, price: 150 }, Line { sku: "cup", qty: 1, price: 40 }], paid: false }
}
fn total(o: Order): Int { List.fold(o.lines, 0, fn(n, l) => n + l.qty * l.price) }
fn shape(n: Int): Shape { if n > 3 { Square(n, 2) } else { Circle(n) } }
fn number(t: Text): Result<Int, Text> { match Text.toInt(t) { Some(n) => Ok(n), None => Err("not a number: ${t}") } }
fn dashes(at: Int): Text { Text.join(List.map(List.range(0, 42), fn(i) => if i == at { "x" } else { "ab" }), "-") }
fn every<a>(xs: List<a>, f: fn(a) -> Bool): Bool { List.fold(xs, true, fn(so, x) => so && f(x)) }
fn some<a>(xs: List<a>, f: fn(a) -> Bool): Bool { !every(xs, fn(x) => !f(x)) }
fn twice(f: fn(Int) -> Int, n: Int): Int { f(f(n)) }

table orders: Table<Int, Order>

effect Mail { fn send(to: Text): Int }
fn welcome(who: Text): Int / {Mail} { Mail.send(who) + Mail.send("boss") }
"#;

/// The body of a test, and what is said when it fails.
const FAILED: &[(&str, &str)] = &[
    // The two sides, and what went into them. A literal says itself what it is.
    ("total(order()) == 350", "`total(order()) == 350` is false\n`total(order())` is 340\n`order()` is ORDER"),
    ("shape(5) == Circle(5)", "`shape(5) == Circle(5)` is false\n`shape(5)` is Square(5, 2)"),
    ("total(order()) < 300", "`total(order()) < 300` is false\n`total(order())` is 340\n`order()` is ORDER"),
    (r#"number("x1") == Ok(1)"#, "`number(\"x1\") == Ok(1)` is false\n`number(\"x1\")` is Err(\"not a number: x1\")"),
    ("order().paid", "`order().paid` is false\n`order()` is ORDER"),
    ("order().id == 8", "`order().id == 8` is false\n`order().id` is 7\n`order()` is ORDER"),
    // Text that is put together shows all that is in it.
    (r#""a${total(order())}" == "a350""#, "`\"a${total(order())}\" == \"a350\"` is false\n`\"a${total(order())}\"` is \"a340\""),
    // A type's own `Show`, also inside of others, and an opaque type that has none.
    (
        "Some(Money.of(5)) == Some(Money.of(6))",
        "`Some(Money.of(5)) == Some(Money.of(6))` is false\n`Some(Money.of(5))` is Some(5 cents)\n`Some(Money.of(6))` is Some(6 cents)",
    ),
    ("Pin.same(Pin.of(1), Pin.of(2))", "`Pin.same(Pin.of(1), Pin.of(2))` is false\n`Pin.of(1)` is { n: 1 }\n`Pin.of(2)` is { n: 2 }"),
    // It goes back through `let`, `if`, `match` and blocks to the part that was false.
    ("let o = order(); let t = total(o); t == 350", "`t == 350` is false\n`t` is 340"),
    ("let ok = { let t = total(order()); t == 341 }; let more = 9; ok && more == 9", "`t == 341` is false\n`t` is 340"),
    ("let o = order(); if o.paid { true } else { o.id == 8 }", "`o.id == 8` is false\n`o.id` is 7\n`o` is ORDER"),
    ("match shape(3) { Circle(r) => r == 4, Square(_, _) => true }", "`r == 4` is false\n`r` is 3"),
    ("let x = 1; let x = x + 1; x == 3", "`x == 3` is false\n`x` is 2"),
    // `false` itself says nothing, so what led there is told.
    ("let o = order(); if o.paid { true } else { false }", "returned false\n`o.paid` is false\n`o` is ORDER"),
    ("match shape(3) { Circle(_) => false, Square(_, _) => true }", "returned false\n`shape(3)` is Circle(3)"),
    ("let Some(o) = Table.get(orders, 1) else { false }; o.paid", "returned false\n`Table.get(orders, 1)` is None"),
    ("match Some(false) { Some(b) => b, None => true }", "`b` is false"),
    ("false", "returned false"),
    // Of `&&` the operand that ended it, of `||` both.
    ("let o = order(); o.id == 7 && o.paid && o.id == 9", "`o.paid` is false\n`o` is ORDER"),
    ("let n = 4; n == 1 || (n > 1 && n < 3)", "`n == 1 || n > 1 && n < 3` is false\n`n` is 4"),
    ("let n = 4; !(n > 1)", "`!(n > 1)` is false\n`n` is 4"),
    // A function that a call is given: when it was false, unless that was several times.
    (
        "every(order().lines, fn(l) => l.qty > 1)",
        "`every(order().lines, fn(l) => l.qty > 1)` is false\n`l.qty > 1` is false\n`l.qty` is 1\n`l` is Line { price: 40, qty: 1, sku: \"cup\" }",
    ),
    ("some([1, 2], fn(x) => x == 3)", "`some([1, 2], fn(x) => x == 3)` is false"),
    (
        "let b = 2; every([5, 6], fn(x) => x == 5 || some([7, 9], fn(y) => x + b == y))",
        "`every([5, 6], fn(x) => x == 5 || some([7, 9], fn(y) => x + b == y))` is false\n`x == 5 || some([7, 9], fn(y) => x + b == y)` is false\n`x` is 6\n`b` is 2",
    ),
    // A list of checks: those that were false.
    (
        "let o = order(); every([o.id == 7, o.id == 8 && o.paid, some([1], fn(x) => x == 1), o.paid], fn(ok) => ok)",
        "`every([o.id == 7, o.id == 8 && o.paid, some([1], fn(x) => x == 1), o.paid], fn(ok) => ok)` is false\n`o.id == 8` is false\n`o.id` is 7\n`o` is ORDER\n`o.paid` is false",
    ),
    ("let ok = [true, false]; every(ok, fn(x) => x)", "`every(ok, fn(x) => x)` is false\n`ok` is [true, false]"),
    ("twice(fn(n) => n + 1, 2) == 5", "`twice(fn(n) => n + 1, 2) == 5` is false\n`twice(fn(n) => n + 1, 2)` is 4"),
    // A handler: what it handled gave the answer, or a clause that ended it.
    (
        r#"handle welcome("ann") == 3 with Mail(n = 0) { send(to) => resume(1, n + 1), return(v) => v }"#,
        "`welcome(\"ann\") == 3` is false\n`welcome(\"ann\")` is 2",
    ),
    (
        r#"handle welcome("ann") == 2 with Mail(n = 0) { send(to) => if to == "ann" { resume(1, n + 1) } else { to == "x" }, return(v) => v }"#,
        "`to == \"x\"` is false\n`to` is \"boss\"",
    ),
    (r#"handle welcome("ann") == 2 with Mail(n = 0) { send(to) => resume(1, n + 1), return(v) => v && n == 5 }"#, "`n == 5` is false\n`n` is 2"),
    // Each test has tables of its own, in this run too.
    ("Table.put(orders, 1, order()); Table.count(orders) == 2", "`Table.count(orders) == 2` is false\n`Table.count(orders)` is 1"),
    // Two long values, from where they start to differ.
    (
        "dashes(30) == dashes(31)",
        "`dashes(30) == dashes(31)` is false\n`dashes(30)` is …ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-x-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab\"\n`dashes(31)` is …ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab-x-ab-ab-ab-ab-ab-ab-ab-ab-ab-ab\"",
    ),
];

/// The results of tests with these bodies.
async fn run(live: &mut Live, bodies: &[&str]) -> (NsMap, Vec<TestResult>) {
    let name = |i| format!("t{i:03}");
    let source: String = bodies.iter().enumerate().map(|(i, b)| format!("test {} {{ {b} }}\n", name(i))).collect();
    live.edit(&source).await;
    let ns = live.envs.cb.get_ns(&live.envs.cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let results = live.envs.run_tests(&ns).await.unwrap();
    assert!(results.iter().enumerate().all(|(i, r)| r.name == name(i)));
    (ns, results)
}

/// What they say.
async fn said(live: &mut Live, bodies: &[&str]) -> Vec<TestResult> {
    let (ns, mut results) = run(live, bodies).await;
    for some in results.chunks_mut(MOST) {
        live.envs.say_why(&ns, some).await;
    }
    results
}

#[tokio::test]
async fn a_failed_test_says_what_was_false_and_what_was_in_it() {
    let mut live = Live::new(&[]).await;
    live.edit(APP).await;
    let bodies: Vec<&str> = FAILED.iter().map(|(b, _)| *b).collect();
    let order = "Order { id: 7, lines: [Line { price: 150, qty: 2, sku: \"tea\" }, Line { price: 40, qty: 1, sku: \"cup\" }], paid: false }";
    let mut wrong = String::new();
    for ((body, says), r) in FAILED.iter().zip(said(&mut live, &bodies).await) {
        let error = r.error.unwrap_or_default().replace(order, "ORDER");
        if error != *says {
            wrong += &format!("--- {body}\nsays: {error}\nnot:  {says}\n");
        }
    }
    assert!(wrong.is_empty(), "{wrong}");
}

#[tokio::test]
async fn only_what_is_shown_of_a_failed_test_says_more() {
    let mut live = Live::new(&[("GET /", "order")]).await;
    live.edit(APP).await;
    // One passes, one stops at an error, and one answers false.
    let bodies = ["total(order()) == 340", "1 / (total(order()) - 340) == 1", "total(order()) == 1"];
    let said = said(&mut live, &bodies).await;
    assert_eq!(said[0].error, None);
    assert_eq!(said[1].error.as_deref(), Some("division by zero\nin `t001`, line 2: `1 / (total(order()) - 340)`"));
    assert!(said[2].error.as_deref().is_some_and(|e| e.starts_with("`total(order()) == 1` is false\n")), "{said:?}");

    // Whoever promotes them reads the same, and approves what they would without it.
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let (evidence, ..) = live.envs.evaluate("live", &ns, &PromoteOptions::default()).await.unwrap();
    let explained = live.envs.explained(&evidence).await;
    assert_eq!([1, 2].map(|i| evidence.tests[i].error.as_deref()), [Some("division by zero"), Some("returned false")]);
    assert_eq!([1, 2].map(|i| &explained.tests[i].error), [1, 2].map(|i| &said[i].error));
    assert_eq!(evidence_core(&explained), evidence_core(&evidence));

    // What is kept of the runs is what it was.
    let kept = live.envs.cb.store.list("testcache/").await.unwrap();
    let mut errors = vec![];
    for k in kept {
        let r: serde_json::Value = serde_json::from_str(&live.envs.cb.store.get(&k).await.unwrap().unwrap().body).unwrap();
        errors.extend(r["error"].as_str().map(String::from));
    }
    errors.sort();
    assert_eq!(errors, ["division by zero", "returned false"]);
}

#[tokio::test]
async fn what_a_failed_test_says_has_a_limit() {
    let mut live = Live::new(&[]).await;
    live.edit(APP).await;
    let sum = |n: usize| (0..n).map(|i| format!("total(order()) * {i}")).collect::<Vec<_>>().join(" + ");
    let bodies = [
        // Many parts, a part with long code, and one with a long value.
        "let a = 1; let b = 2; let c = 3; let d = 4; let e = 5; let f = 6; let g = 7; let h = 8; let i = 9; [a, b, c, d, e, f, g, h, i] == [1]",
        &format!("{} == 1", sum(60)),
        "List.range(0, 4000) == [1]",
    ];
    let said = said(&mut live, &bodies).await;
    let lines = |i: usize| said[i].error.as_deref().unwrap().lines().map(str::to_string).collect::<Vec<_>>();
    assert_eq!(lines(0).len(), 9, "{:?}", lines(0));
    assert!(lines(1)[0].starts_with("`total(order()) * 0 + ") && lines(1)[0].ends_with("…` is false") && lines(1)[0].len() < 200, "{:?}", lines(1));
    assert!(lines(2)[1].starts_with("`List.range(0, 4000)` is [0, 1, 2, ") && lines(2)[1].ends_with('…') && lines(2)[1].len() < 450, "{:?}", lines(2));

    // Of many failed tests the first ones say why.
    let many: Vec<String> = (0..MOST + 5).map(|i| format!("order().id == {}", 100 + i)).collect();
    let (ns, results) = run(&mut live, &many.iter().map(String::as_str).collect::<Vec<_>>()).await;
    for _ in 0..2 {
        let mut results = results.clone();
        live.envs.say_why(&ns, &mut results).await;
        let silent = results.iter().position(|r| r.error.as_deref() == Some("returned false"));
        assert_eq!((silent, results.len()), (Some(MOST), MOST + 5));
    }
}

/// A page that shows it may be read many times.
#[tokio::test]
async fn why_a_test_failed_is_found_out_once() {
    let mut live = Live::new(&[]).await;
    live.edit(APP).await;
    let (ns, failed) = run(&mut live, &["order().id == 8", "order().paid"]).await;
    let mut results = failed.clone();
    let mut asked = live.envs.ask_why(&ns, &mut results).await;
    assert!(asked.next(Some(TestTime::of(-1))).await.is_none() && !live.envs.knows_why(&ns, &mut results) && results == failed);
    while let Some(found) = asked.next(Some(TestTime::of(60_000))).await {
        live.envs.say_found(&asked, found, &mut results);
    }
    let first = |r: &TestResult| r.error.as_deref().unwrap().lines().next().unwrap().to_string();
    assert_eq!(results.iter().map(first).collect::<Vec<_>>(), ["`order().id == 8` is false", "`order().paid` is false"]);
    let mut again = failed.clone();
    assert!(live.envs.knows_why(&ns, &mut again) && again == results);

    // It is written with the names that things have now.
    live.rename(&[("order", "made")]).await;
    let ns = live.envs.cb.get_ns(&live.envs.cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let mut results = failed.clone();
    assert!(!live.envs.knows_why(&ns, &mut results) && results == failed);
    live.envs.say_why(&ns, &mut results).await;
    assert_eq!(results.iter().map(first).collect::<Vec<_>>(), ["`made().id == 8` is false", "`made().paid` is false"]);
}
