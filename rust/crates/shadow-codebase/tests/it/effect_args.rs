//! Types that take effects, such as `Setup<{Db, e}>`, and tables with the effect of working on them.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

const BASE: &str = r#"
origin api = "https://api.example.com"
origin other = "https://other.example.com"

type Link = { url: Text }
table links: Table<Text, Link>
table archive: Table<Text, Link>

type Setup<e> = { home: Text, deliver: fn(Text) -> Unit / {e} }

fn send<e>(s: Setup<{e}>, to: Text): Unit / {e} { s.deliver(to) }

fn viaApi(to: Text): Unit / {Net<api>} {
  let _ = Http.send(api, Request.get("/send"));
  ()
}

fn save(to: Text): Unit / {Db<links>} { Table.put(links, to, Link { url: to }) }

fn all<k, r, e>(t: Table<k, r, {e}>): List<r> / {e} { Table.rows(t) }
"#;

async fn codebase() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    edit(&mut cb, BASE).await.unwrap_or_else(|e| panic!("{e}"));
    cb
}

/// Save `src`: whether it changed nothing, or the error as JSON.
async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.to_json().to_string())
}

async fn refused(cases: &[(&str, &[&str])]) {
    let mut cb = codebase().await;
    for (src, says) in cases {
        let e = match edit(&mut cb, src).await {
            Ok(_) => panic!("expected this to be refused:\n{src}"),
            Err(e) => e,
        };
        for part in *says {
            assert!(e.contains(part), "{src}\nwants {part}\ngot {e}");
        }
    }
}

async fn fine(sources: &[&str]) {
    let mut cb = codebase().await;
    for src in sources {
        edit(&mut cb, src).await.unwrap_or_else(|e| panic!("{src}\n{e}"));
    }
}

#[tokio::test]
async fn a_type_performs_what_it_is_given() {
    fine(&[
        "fn a(): Unit / {Net<api>} { send(Setup { home: \"/\", deliver: viaApi }, \"x\") }",
        "fn b(): Unit / {Db<links>} { send(Setup { home: \"/\", deliver: save }, \"x\") }",
        "fn c(): Unit { send(Setup { home: \"/\", deliver: fn(to) => () }, \"x\") }",
        "fn mine(): Setup<{Net<api>}> { Setup { home: \"/\", deliver: viaApi } }\nfn d(): Unit / {Net<api>} { send(mine(), \"x\") }",
        // A written set may be larger than what is there.
        "fn more(): Setup<{Net<api>, Db}> { Setup { home: \"/\", deliver: viaApi } }",
        "fn e(s: Setup<{}>): Unit { send(s, \"x\") }",
        "fn f<e>(s: Setup<{e}>): Setup<{e}> { Setup { home: \"/in\", ..s } }",
        "fn g<e>(s: Setup<{Net<api>, e}>): Unit / {Net<api>, e} { send(s, \"x\") }",
        // By name, as a function, and through a list and another type.
        "fn h(): List<Unit> / {Net<api>} { List.map([mine()], fn(s) => send(s, \"x\")) }",
        "type Pair<a, e> = { left: a, right: Setup<{e}> }\nfn i(p: Pair<Int, {Net<api>}>): Unit / {Net<api>} { send(p.right, \"x\") }",
        "fn j(b: Bool): Unit / {Net<api>, Db<links>} { let s = if b { Setup { home: \"/\", deliver: viaApi } } else { Setup { home: \"/\", deliver: save } }; send(s, \"x\") }",
    ])
    .await;
}

#[tokio::test]
async fn no_effect_goes_missing_through_a_type() {
    refused(&[
        ("fn a(): Unit { send(Setup { home: \"/\", deliver: viaApi }, \"x\") }", &["S0401", "Net<api>"]),
        ("fn a(): Unit { let s = Setup { home: \"/\", deliver: viaApi }; s.deliver(\"x\") }", &["S0401", "Net<api>"]),
        ("fn a(): Setup<{}> { Setup { home: \"/\", deliver: viaApi } }", &["S0403", "Net<api>"]),
        ("fn a(): Setup<{Net<other>}> { Setup { home: \"/\", deliver: viaApi } }", &["S0403", "Net<api>"]),
        ("fn a(s: Setup<{Net<api>}>): Setup<{}> { s }", &["S0403", "`Setup<{}>`", "`Setup<{Net<api>}>`"]),
        ("fn a<e>(s: Setup<{e}>): Setup<{}> { s }", &["S0403", "`e`"]),
        ("fn a<e>(s: Setup<{e}>): Unit { s.deliver(\"x\") }", &["S0401", "`e`"]),
        ("fn a<e, f>(s: Setup<{e}>): Setup<{f}> { s }", &["S0403", "`e`"]),
        ("fn a<e, f>(s: Setup<{e, f}>): Unit / {e} { s.deliver(\"x\") }", &["S0401", "`f`"]),
        // Nor inside a type's argument, a list, or a function.
        ("fn a(s: Option<List<Setup<{Net<api>}>>>): Option<List<Setup<{}>>> { s }", &["S0403"]),
        ("type In<a> = { x: a }\nfn a(s: In<Setup<{Net<api>}>>): In<Setup<{}>> { s }", &["S0403"]),
        ("fn a(f: fn(Setup<{}>) -> Unit, s: Setup<{Net<api>}>): Unit { f(s) }", &["S0403"]),
        ("fn a(f: fn(Setup<{}>) -> Unit): fn(Setup<{Net<api>}>) -> Unit { f }", &["S0403"]),
        // A variant, and its constructor as a function.
        (
            "type Later<e> = Now(Int) | Then(fn() -> Int / {e})\nfn a(l: Later<{Net<api>}>): Int { match l { Now(n) => n, Then(f) => f() } }",
            &["S0401", "Net<api>"],
        ),
        (
            "type Later<e> = Now(Int) | Then(fn() -> Int / {e})\nfn a(): List<Later<{}>> { List.map([fn() => { viaApi(\"x\"); 1 }], Then) }",
            &["S0403", "Net<api>"],
        ),
        // The type inside itself.
        (
            "type Chain<e> = { run: fn() -> Int / {e}, next: Option<Chain<{e}>> }\nfn a(c: Chain<{Net<api>}>): Int { match c.next { Some(n) => n.run(), None => 0 } }",
            &["S0401", "Net<api>"],
        ),
        // In an opaque type, and in the arguments of a local effect.
        (
            "opaque type Shut<e> = { run: fn() -> Int / {e} } for shut, open\nfn shut<e>(f: fn() -> Int / {e}): Shut<{e}> { Shut { run: f } }\nfn open<e>(s: Shut<{e}>): Int / {e} { s.run() }\nfn a(): Int { open(shut(fn() => { viaApi(\"x\"); 1 })) }",
            &["S0401", "Net<api>"],
        ),
        ("effect Give<a> { fn give(): a }\nfn a(): Setup<{}> / {Give<Setup<{Net<api>}>>} { Give.give() }", &["S0401", "Give<Setup<{}>>"]),
    ])
    .await;
}

#[tokio::test]
async fn a_set_names_a_local_effect_once() {
    refused(&[
        (
            "type Try<e> = { run: fn() -> Int / {Fail<Text>, e} }\nfn a(t: Try<{Fail<Int>}>): Int / {Fail<Text>} { t.run() }",
            &["S0333", "Fail<Int>", "Fail<Text>"],
        ),
        (
            "type Try<e> = { run: fn() -> Int / {Fail<Text>, e} }\nfn hid<e>(f: fn() -> Int / {Fail<Text>, e}): Try<{e}> { Try { run: f } }\nfn a(f: fn() -> Int / {Fail<Int>}): Try<{Fail<Int>}> { hid(f) }",
            &["S0333"],
        ),
    ])
    .await;
}

#[tokio::test]
async fn effects_and_types_are_told_apart() {
    refused(&[
        ("fn a<e>(s: Setup<e>): Int { 1 }", &["S0311", "`Setup` takes a set of effects here, not a type", "write `{e}`"]),
        ("fn a<e>(s: Setup<e>): Unit / {e} { s.deliver(\"x\") }", &["S0311", "used both as a type and as an effect", "Setup<{e}>"]),
        ("fn a(s: Setup<Int>): Int { 1 }", &["S0311", "not a type"]),
        ("fn a(s: Setup<Db>): Int { 1 }", &["S0311", "write `{Db}`"]),
        ("fn a(s: Setup): Int { 1 }", &["S0302", "takes 1 type argument"]),
        ("fn a(s: List<{Db}>): Int { 1 }", &["S0311", "`{Db}` is a set of effects, not a type"]),
        ("type In<a> = { x: a }\nfn a(s: In<{Db}>): Int { 1 }", &["S0311", "not a type"]),
        ("fn a(): Int / {Fail<{Db}>} { 1 }", &["S0311", "not a type"]),
        ("fn a(s: Setup<{e}>): Int { 1 }", &["S0311", "unknown effect parameter `e`"]),
        ("fn a(s: Setup<{Nope}>): Int / {Nope} { 1 }", &["Nope"]),
        ("type Both<a> = { x: a, run: fn() -> Int / {a} }", &["S0311", "both as a type and as an effect"]),
        ("fn a(t: Table<Text, Link, Int>): Int { 1 }", &["S0311"]),
        ("fn a(t: Table<Text>): Int { 1 }", &["S0302"]),
        ("impl Show<Setup<{Db}>> { fn show(s: Setup<{Db}>): Text { s.home } }\nfn a(s: Setup<{}>): Text { Show.show(s) }", &["Show"]),
        ("fn a(s: Setup<{}>): Text { Show.show(s) }", &["S0321"]),
        ("table t: Table<Text, Setup<{}>>", &["a function cannot be stored"]),
    ])
    .await;
    fine(&["impl<e> Show<Setup<{e}>> { fn show(s: Setup<{e}>): Text { s.home } }\nfn a(s: Setup<{Db}>): Text { Show.show(s) }\nfn b<e>(s: Setup<{e}>): Text { Show.show(s) }"]).await;
}

#[tokio::test]
async fn a_table_passed_on_keeps_its_effect() {
    fine(&[
        "fn a(): List<Link> / {Db<links>} { all(links) }",
        "fn b(): List<Link> / {Db<links>} { let t = links; Table.rows(t) }",
        "fn c(): Int / {Db<links>, Db<archive>} { List.length(List.map([links, archive], fn(t) => all(t))) }",
        "fn d(b: Bool): Int / {Db<links>, Db<archive>} { Table.count(if b { links } else { archive }) }",
        // Without its effect, a table takes all of `Db`, as before.
        "fn e<k, r>(t: Table<k, r>): Int / {Db} { Table.count(t) }\nfn f(): Int / {Db} { e(links) }",
        "fn g(t: Table<Text, Link, {Db}>): Int / {Db} { e(t) }",
        "type Page<k, r, e> = { of: Table<k, r, {e}>, size: Int }\nfn first<k, r, e>(p: Page<k, r, {e}>): List<r> / {e} { List.filter(Table.rows(p.of), fn(r) => p.size > 0) }\nfn h(): List<Link> / {Db<links>} { first(Page { of: links, size: 3 }) }",
        "fn i(t: Table<Text, Link, {Db<links>}>): Int / {Db<links>} { Table.count(t) }\nfn j(): Int / {Db<links>} { i(links) }",
        "fn k(): Bool { links == archive }",
        "fn l<e>(t: Table<Text, Link, {e}>): Option<Link> / {e} { Table.update(t, \"a\", fn(old) => old) }",
        "fn m(): List<Int> / {Db<links>} { List.map([links], Table.count) }",
    ])
    .await;
    refused(&[
        ("fn a(): List<Link> { all(links) }", &["S0401", "Db<links>"]),
        ("fn a(): List<Link> / {Db<archive>} { all(links) }", &["S0401", "Db<links>"]),
        ("fn a<k, r, e>(t: Table<k, r, {e}>): Int { Table.count(t) }", &["S0401", "`e`"]),
        ("fn a(t: Table<Text, Link>): Int / {Db<links>} { Table.count(t) }", &["S0401", "`Db`"]),
        ("fn a(): Table<Text, Link, {}> { links }", &["S0403", "Db<links>"]),
        ("fn a(): Table<Text, Link, {Db<archive>}> { links }", &["S0403", "Db<links>"]),
        ("fn a(): Int { List.length(List.map([links], Table.count)) }", &["S0401", "Db<links>"]),
        ("type In<a> = { x: a }\nfn a(t: In<Table<Text, Link>>): In<Table<Text, Link, {}>> { t }", &["S0403"]),
        ("fn a(f: fn(Table<Text, Link, {}>) -> Int): Int { f(links) }", &["S0403", "Db<links>"]),
    ])
    .await;
}

#[tokio::test]
async fn a_field_path_has_the_type_of_its_field() {
    const TYPES: &str = "type Hook = { run: fn() -> Int }\ntype Outer = { hook: Hook }\ntype Loud = { run: fn() -> Int / {Db<links>} }\nfn loud(): Int / {Db<links>} { save(\"x\"); 0 }\n";
    let with = |src: &str| format!("{TYPES}{src}");
    // What performs something doesn't go in a field whose type says that it performs nothing.
    let (value, path) = ("a function that performs `Db<links>` is used where", "the effects of these types differ");
    for (src, says) in [
        ("fn go(h: Hook): Hook { Field.set(.run, h, loud) }", value),
        ("fn go(h: Hook): Hook { Field.set(.run, h, fn() => { save(\"x\"); 0 }) }", value),
        ("fn go(h: Hook): Hook { let f = fn() => loud(); Field.set(.run, h, f) }", value),
        ("fn go(h: Hook): Hook { Field.update(.run, h, fn(_f) => loud) }", value),
        ("fn go(o: Outer): Outer { Field.set(.hook.run, o, loud) }", value),
        ("fn go(h: Hook): Hook { let p: Field<Hook, fn() -> Int / {Db<links>}> = .run; Field.set(p, h, loud) }", path),
        ("fn go(h: Hook): Hook { let p = .run; Field.set(p, h, loud) }", path),
        ("fn go<r, a>(p: Field<r, a>, x: r, v: a): r { Field.set(p, x, v) }\nfn uses(h: Hook): Hook { go(.run, h, loud) }", value),
        ("fn go<r, a>(v: a, p: Field<r, a>, x: r): r { Field.set(p, x, v) }\nfn uses(h: Hook): Hook { go(loud, .run, h) }", path),
        ("fn go(p: Field<Hook, fn() -> Int / {Db<links>}>, h: Hook): Hook { Field.set(p, h, loud) }\nfn uses(h: Hook): Hook { go(.run, h) }", path),
        ("fn go<e>(h: Hook, f: fn() -> Int / {e}): Hook { Field.set(.run, h, f) }", "S0403"),
    ] {
        refused(&[(&with(src), &["S0403", says])]).await;
    }
    // Never has no values, so what is read from the field fits anywhere, but nothing may go in.
    let cast = "type Hole = { x: Option<Never> }\nfn cast<a, b>(x: a): Option<b> { match Field.set(.x, Hole { x: None }, Some(x)).x { Some(n) => Some(n), None => None } }";
    refused(&[(cast, &["S0302", "found `Option<a>`"])]).await;
    // One that performs less than the field allows, and a field that is only read.
    let ok = "fn quiet(l: Loud): Loud { Field.set(.run, l, fn() => 1) }
fn one(): Int { 1 }
fn less(l: Loud): Loud { Field.set(.run, l, one) }
fn same(l: Loud): Loud { Field.set(.run, l, loud) }
fn read(h: Hook): Int { let run = Field.get(.run, h); run() }
fn runs(hs: List<Hook>): List<fn() -> Int / {Db<links>}> { List.map(hs, .run) }";
    fine(&[&with(ok)]).await;
}

#[tokio::test]
async fn what_takes_effects_prints_as_it_was_written() {
    let mut cb = codebase().await;
    let src = r#"
type Chain<a, e> = { x: a, run: fn(a) -> a / {e, Fail<Text>}, next: Option<Chain<a, {Db<links>, e}>> }

fn go<a, e>(c: Chain<a, {e}>, t: Table<Text, a, {e}>, u: Table<Text, a>, s: Setup<{}>): a / {Fail<Text>, e} {
  let f: Setup<{Net<api>, e}> = Setup { home: "", deliver: fn(to) => () };
  c.run(c.x)
}
"#;
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    for n in ["Chain", "go", "Setup", "send", "all", "links"] {
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        let printed = cb.view(&ns, n).await.unwrap();
        assert_eq!(edit(&mut cb, &printed).await, Ok(true), "{n} printed as\n{printed}");
    }
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let printed = cb.view(&ns, "go").await.unwrap();
    for param in ["t: Table<Text, a, {e}>,", "u: Table<Text, a>,", "s: Setup<{}>,"] {
        assert!(printed.lines().any(|line| line.trim() == param), "{param} in\n{printed}");
    }
    // `{Db}` is what a table has when nothing is written.
    let long = printed.replace("u: Table<Text, a>", "u: Table<Text, a, {Db}>");
    assert_eq!(edit(&mut cb, &long).await, Ok(true));
}

/// A function's own handlers leave alone what a function inside such a type performs, unless its
/// type names it; whether a definition needs that kept apart shows only in the type's declaration.
#[tokio::test]
async fn a_handler_leaves_alone_what_a_type_brings() {
    fine(&[
        "fn a<e>(s: Setup<{e}>): Result<Unit, Text> / {e} { catch(fn() => { s.deliver(\"x\"); Fail.fail(\"no\") }) }",
        "type Try<e> = { run: fn() -> Int / {Fail<Text>, e} }\nfn first<e>(t: Try<{e}>): Result<Int, Text> / {e} { catch(t.run) }\nfn second<e>(f: fn() -> Int / {e}): Result<Int, Text> / {e} { first(Try { run: f }) }",
    ])
    .await;
    refused(&[("fn a<e>(s: Setup<{e}>): Result<Unit, Text> / {e} { catch(fn() => s.deliver(\"x\")) }", &["S0334"])]).await;
}

/// A type's declaration can name a local effect that a function making one never sees.
#[tokio::test]
async fn a_declared_set_and_a_given_one_name_an_effect_once() {
    let base = r#"
type Try<e> = { run: fn() -> Int / {Fail<Text>, e} }
type Box<e> = { inside: Option<Try<{e}>> }
fn tried<e>(t: Try<{e}>): Result<Int, Text> / {e} { catch(t.run) }
fn make<e>(f: fn() -> Int / {e}): Try<{e}> { Try { run: f } }
fn box<e>(f: fn() -> Int / {e}): Box<{e}> { Box { inside: Some(Try { run: f }) } }
fn code(): Int / {Fail<Int>} { Fail.fail(42) }
fn text(): Int / {Fail<Text>} { Fail.fail("no") }
"#;
    let with = |src: &str| format!("{base}\n{src}");
    let bad = [
        with("fn a(): Result<Result<Int, Text>, Int> { catch(fn() => tried(make(code))) }"),
        with("fn a(): Result<Int, Int> { catch(fn() => { let _ = make(code); 1 }) }"),
        with("fn a(): Result<Int, Int> { catch(fn() => { let _ = box(code); 1 }) }"),
        with("fn a(t: Try<{Fail<Int>}>): Result<Result<Int, Text>, Int> { catch(fn() => tried(t)) }"),
    ];
    let bad: Vec<(&str, &[&str])> = bad.iter().map(|src| (&src[..], &["S0333"][..])).collect();
    refused(&bad).await;
    fine(&[&with("fn a(): Result<Result<Int, Text>, Text> { catch(fn() => tried(make(text))) }")]).await;
}

/// A type that comes back to itself with ever larger effects is looked into only so far.
#[tokio::test]
async fn a_type_that_grows_inside_itself_is_checked_in_good_time() {
    let mut cb = codebase().await;
    let src = r#"
type Two<a, b> = { x: a, y: b }
type Grow<a, e> = { run: fn() -> Int / {e}, kept: List<a>, next: Option<Grow<Two<fn() -> a / {e}, fn() -> a>, {e}>> }
fn passes<e>(g: Grow<Int, {e}>): Int / {e} { g.run() }
"#;
    let grown = "fn grown<e>(g: Grow<Int, {e}>): Result<Int, Text> / {e} { catch(fn() => { let n = g.run(); if n < 0 { Fail.fail(\"x\") } else { n } }) }";
    let started = std::time::Instant::now();
    assert_eq!(edit(&mut cb, src).await, Ok(false));
    let e = edit(&mut cb, grown).await.unwrap_err();
    assert!(e.contains("S0335"), "{e}");
    assert_eq!(edit(&mut cb, "fn a(g: Grow<Int, {Db}>): Int / {Db} { passes(g) }").await, Ok(false));
    assert!(started.elapsed().as_secs() < 20, "{:?}", started.elapsed());
}

/// An impl for a table has to be good for what working on the table performs, both ways round if
/// it can give one back.
#[tokio::test]
async fn an_impl_for_a_table_is_for_its_effects() {
    let store = |head: &str, does: &str, body: &str| {
        format!("trait Store<s> {{ fn size(x: s): Int / {{{does}}} }}\nimpl Store<{head}> {{ fn size(t: {head}): Int / {{{does}}} {{ {body} }} }}")
    };
    let one = store("Table<Text, Link, {Db<archive>}>", "Db<archive>", "Table.count(t)");
    let any = store("Table<Text, Link>", "Db", "Table.count(t)");
    let swap = "trait Swap<s> { fn swap(x: s): s }\nimpl Swap<Table<Text, Link>> { fn swap(t: Table<Text, Link>): Table<Text, Link> { archive } }";
    let same = "trait Swap<s> { fn swap(x: s): s }\nimpl<e> Swap<Table<Text, Link, {e}>> { fn swap(t: Table<Text, Link, {e}>): Table<Text, Link, {e}> { t } }";
    let make = "trait Mk<s> { fn mk(x: Int): s }\nimpl Mk<Table<Text, Link>> { fn mk(n: Int): Table<Text, Link> { archive } }";
    let hand = "trait Hand<s> { fn hand(x: s, f: fn(s) -> Int): Int }\nimpl Hand<Table<Text, Link>> { fn hand(t: Table<Text, Link>, f: fn(Table<Text, Link>) -> Int): Int { f(archive) } }";
    let each = "trait Turn<s> { fn turn(x: s): s }\ntype Two<a, b> = { x: a, y: b }\nimpl<e> Turn<Two<Table<Text, Link, {e}>, Table<Text, Link, {e}>>> { fn turn(t: Two<Table<Text, Link, {e}>, Table<Text, Link, {e}>>): Two<Table<Text, Link, {e}>, Table<Text, Link, {e}>> { Two { x: t.y, y: t.x } } }";
    let fits = [
        format!("{one}\nfn a(): Int / {{Db<archive>}} {{ Store.size(archive) }}"),
        format!(
            "{any}\nfn a(): Int / {{Db}} {{ Store.size(archive) + Store.size(links) }}\nfn b<e>(t: Table<Text, Link, {{e}}>): Int / {{Db}} {{ Store.size(t) }}"
        ),
        format!("{swap}\nfn a(t: Table<Text, Link>): Int / {{Db}} {{ Table.count(Swap.swap(t)) }}"),
        format!(
            "{same}\nfn a(): Int / {{Db<links>}} {{ Table.count(Swap.swap(links)) }}\nfn b<e>(t: Table<Text, Link, {{e}}>): Int / {{e}} {{ Table.count(Swap.swap(t)) }}"
        ),
        format!("{make}\nfn a(): Int / {{Db}} {{ let t: Table<Text, Link> = Mk.mk(1); Table.count(t) }}"),
        format!("{each}\nfn a(): Int / {{Db<links>}} {{ let t = Turn.turn(Two {{ x: links, y: links }}); Table.count(t.x) }}"),
    ];
    fine(&fits.iter().map(String::as_str).collect::<Vec<_>>()).await;
    let bad: [(String, &[&str]); 11] = [
        (format!("{one}\nfn a(): Int / {{Db<archive>}} {{ Store.size(links) }}"), &["S0321", "no impl of `Store`", "impl<e> Store<Table<Text, Link, {e}>>"]),
        (format!("{one}\nfn a(t: Table<Text, Link>): Int / {{Db<archive>}} {{ Store.size(t) }}"), &["S0321"]),
        (format!("{one}\nfn a<e>(t: Table<Text, Link, {{e}}>): Int / {{Db<archive>}} {{ Store.size(t) }}"), &["S0324"]),
        (
            format!(
                "{one}\nfn id<e>(t: Table<Text, Link, {{e}}>): Table<Text, Link, {{e}}> {{ t }}\nfn a(): Int / {{Db<archive>}} {{ Store.size(id(links)) }}"
            ),
            &["S0321"],
        ),
        (format!("{swap}\nfn a(): Int / {{Db<links>}} {{ Table.count(Swap.swap(links)) }}"), &["S0321"]),
        (format!("{swap}\nfn a<e>(t: Table<Text, Link, {{e}}>): Int / {{e}} {{ Table.count(Swap.swap(t)) }}"), &["S0324"]),
        (format!("{make}\nfn a(): Int / {{Db<links>}} {{ let t: Table<Text, Link, {{Db<links>}}> = Mk.mk(1); Table.count(t) }}"), &["S0321"]),
        (format!("{make}\nfn a(): Int {{ let t: Table<Text, Link, {{}}> = Mk.mk(1); Table.count(t) }}"), &["S0321"]),
        (format!("{hand}\nfn a(): Int {{ Hand.hand(links, fn(t) => 1) }}"), &["S0321"]),
        (format!("{each}\nfn a(): Int / {{Db<links>}} {{ let t = Turn.turn(Two {{ x: links, y: archive }}); Table.count(t.x) }}"), &["S0321"]),
        (
            format!("{each}\nfn a<e>(u: Table<Text, Link, {{e}}>): Int / {{Db<links>}} {{ let t = Turn.turn(Two {{ x: links, y: u }}); Table.count(t.x) }}"),
            &["S0324"],
        ),
    ];
    refused(&bad.iter().map(|(s, p)| (&s[..], *p)).collect::<Vec<_>>()).await;
}

/// A type inside another has the trait only if an impl of its own fits it, or its structure has it.
#[tokio::test]
async fn an_impl_for_other_uses_does_not_count_inside_a_type() {
    let ty = "opaque type Shut<e> = { run: fn() -> Int / {e}, key: Text } for shut\nfn shut(key: Text): Shut<{Db<links>}> { Shut { run: fn() => Table.count(links), key: key } }\nimpl Show<Shut<{}>> { fn show(s: Shut<{}>): Text { \"shut\" } }";
    refused(&[
        (&format!("{ty}\ntype App = {{ s: Shut<{{Db<links>}}>, n: Int }}\nfn a(): Text {{ Show.show(App {{ s: shut(\"k\"), n: 1 }}) }}"), &["S0321", "opaque"]),
        ("type Box<a> = { x: a }\nimpl Show<Box<Int>> { fn show(b: Box<Int>): Text { \"box\" } }\ntype App = { b: Box<fn(Int) -> Int>, n: Int }\nfn a(p: App): Text { Show.show(p) }", &["S0321"]),
    ])
    .await;
    fine(&[&format!("{ty}\ntype App = {{ s: Shut<{{}}>, n: Int }}\nfn a(p: App): Text {{ Show.show(p) }}")]).await;
}
