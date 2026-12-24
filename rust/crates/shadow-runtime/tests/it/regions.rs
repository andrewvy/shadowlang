//! What a function performs is its caller's business: a helper's own `catch` and `handle` leave
//! alone the functions passed to it, unless their type names the effect. Every case runs as
//! compiled code and on the evaluator, which must give the same value and use the same fuel.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, show_value};
use shadow_store::MemoryStore;
use std::collections::HashMap;
use std::sync::Arc;

/// The functions of `src` by name, checked and saved.
fn saved(src: &str) -> (Arc<dyn Defs>, HashMap<String, String>) {
    saved_as(src, false)
}

/// The same, of code that an earlier version may have saved.
pub fn saved_as(src: &str, saved_before: bool) -> (Arc<dyn Defs>, HashMap<String, String>) {
    saved_in_turn(&[src], saved_before)
}

/// The functions there are after several edits, by name.
pub fn saved_in_turn(edits: &[&str], saved_before: bool) -> (Arc<dyn Defs>, HashMap<String, String>) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        for src in edits {
            let req = EditRequest { source: Some(src.to_string()), saved_before, author: "agent:a".into(), intent: "test".into(), ..Default::default() };
            if let Err(e) = cb.edit("main", &req).await {
                panic!("{}", e.to_json());
            }
        }
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        (FrozenDefs::of(&cb) as Arc<dyn Defs>, ns.iter().map(|(n, h)| (n.clone(), h.clone())).collect())
    })
}

/// The value and the fuel left, or the error's text, on a thread of its own.
pub fn run(defs: &Arc<dyn Defs>, h: &str, fuel: i64, compiled: bool) -> (String, Option<i64>) {
    let (defs, h) = (defs.clone(), h.to_string());
    let go = move || {
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(fuel) }).compiled(compiled);
        match rt.call(&h, vec![]) {
            Ok(v) => (show_value(&v), Some(rt.fuel_left())),
            Err(e) => (e.message().to_string(), None),
        }
    };
    std::thread::Builder::new().stack_size(16 << 20).spawn(go).unwrap().join().unwrap()
}

/// Run each function of `src` that `want` names, and compare.
pub fn check(src: &str, want: &[(&str, &str)]) {
    const FUEL: i64 = 50_000_000;
    let (defs, ns) = saved(src);
    let mut wrong = vec![];
    for (name, want) in want {
        let h = &ns[*name];
        let (compiled, evaluated) = (run(&defs, h, FUEL, true), run(&defs, h, FUEL, false));
        let Some(left) = compiled.1.filter(|_| compiled == evaluated && compiled.0 == *want) else {
            wrong.push(format!("{name}: want {want}\n  compiled  {compiled:?}\n  evaluated {evaluated:?}"));
            continue;
        };
        // One step too few, or half of them.
        for fuel in [FUEL - left - 1, (FUEL - left) / 2] {
            let (compiled, evaluated) = (run(&defs, h, fuel, true), run(&defs, h, fuel, false));
            if compiled != evaluated || !compiled.0.contains("ran out of fuel") {
                wrong.push(format!("{name} with fuel {fuel}\n  compiled  {compiled:?}\n  evaluated {evaluated:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Run each function of `src` that `want` names, which stops with that error.
pub fn check_stops(src: &str, want: &[(&str, &str)]) {
    let (defs, ns) = saved(src);
    for (name, want) in want {
        for compiled in [true, false] {
            assert_eq!(run(&defs, &ns[*name], 10_000_000, compiled), (want.to_string(), None), "{name}, compiled: {compiled}");
        }
    }
}

#[test]
fn a_helper_leaves_its_callers_failures_alone() {
    check(
        r#"
fn atLeastZero<e>(f: fn() -> Int / {e}): Int / {e} {
  match catch(fn() => { let n = f(); if n < 0 { Fail.fail("negative") } else { n } }) { Ok(n) => n, Err(_) => 0 }
}
fn read(): Int / {Fail<Text>} { Fail.fail("the disk is on fire") }
fn passesOn(): Result<Int, Text> { catch(fn() => atLeastZero(read)) }
fn catchesItsOwn(): Int { atLeastZero(fn() => 0 - 4) }
fn catchesNothing(): Int { atLeastZero(fn() => 4) }

// A failure of another type.
fn code(): Int / {Fail<Int>} { Fail.fail(42) }
fn otherType(): Result<Int, Int> { catch(fn() => atLeastZero(code)) }

// The operation itself, passed in as a function.
fn callWith<a, e>(f: fn(a) -> Int / {e}, x: a): Int / {e} {
  match catch(fn() => { let n = f(x); if n < 0 { Fail.fail(1) } else { n } }) { Ok(n) => n, Err(_) => 0 }
}
fn operation(): Result<Int, Text> { catch(fn() => callWith(Fail.fail, "op")) }

// Named in the type: this helper wants it.
fn withCleanup<a, e>(f: fn() -> a / {Fail<Text>, e}, cleanup: fn() -> Unit / {e}): a / {Fail<Text>, e} {
  match catch(f) {
    Ok(v) => { cleanup(); v },
    Err(m) => { cleanup(); Fail.fail("${m}, cleaned up") },
  }
}
fn named(): Result<Int, Text> { catch(fn() => withCleanup(fn() => Fail.fail("f"), fn() => ())) }
fn notNamed(): Result<Int, Text> { catch(fn() => withCleanup(fn() => 1, fn() => Fail.fail("cleanup"))) }

// The handler is in a helper of the helper.
fn attempt<a, e>(f: fn() -> a / {Fail<Int>, e}): Result<a, Int> / {e} { catch(f) }
fn twice<e>(f: fn() -> Unit / {e}): Result<Unit, Int> / {e} { attempt(fn() => { f(); f(); Fail.fail(7) }) }
fn helpersHelper(): Result<Result<Unit, Int>, Text> { catch(fn() => twice(fn() => Fail.fail("mine"))) }
fn helpersHelperSameType(): Result<Result<Unit, Int>, Int> { catch(fn() => twice(fn() => Fail.fail(1))) }
fn helpersHelperOwn(): Result<Unit, Int> { twice(fn() => ()) }
"#,
        &[
            ("passesOn", r#"Err("the disk is on fire")"#),
            ("catchesItsOwn", "0"),
            ("catchesNothing", "4"),
            ("otherType", "Err(42)"),
            ("operation", r#"Err("op")"#),
            ("named", r#"Err("f, cleaned up")"#),
            ("notNamed", r#"Err("cleanup")"#),
            ("helpersHelper", r#"Err("mine")"#),
            ("helpersHelperSameType", "Err(1)"),
            ("helpersHelperOwn", "Err(7)"),
        ],
    );
}

#[test]
fn a_handler_with_state_counts_only_its_own() {
    check(
        r#"
effect Note { fn note(s: Text): Unit }

fn counted<e>(f: fn() -> Int / {e}): Int / {e} {
  handle { Note.note("in"); let n = f(); Note.note("out"); n } with Note(count = 0) { note(_) => resume((), count + 1), return(n) => n * 10 + count }
}
fn collect(f: fn() -> Int / {Note}): Text {
  handle { let n = f(); "${n}" } with Note(all = "") { note(s) => resume((), all ++ s ++ ";"), return(t) => "${t} ${all}" }
}
fn once(): Text { collect(fn() => counted(fn() => { Note.note("mine"); 7 })) }
fn nested(): Text { collect(fn() => counted(fn() => counted(fn() => { Note.note("mine"); 7 }))) }
// A clause's own effects go to the handlers around its `handle`.
fn relayed<e>(f: fn() -> Int / {e}): Int / {Note, e} {
  handle { Note.note("a"); f() } with Note { note(s) => { Note.note(s ++ "!"); resume(()) } }
}
fn middle(): Text { collect(fn() => relayed(fn() => { Note.note("mine"); 7 })) }
"#,
        &[("once", r#""72 mine;""#), ("nested", r#""722 mine;""#), ("middle", r#""7 a!;mine;""#)],
    );
}

#[test]
fn functions_cross_in_both_directions() {
    check(
        r#"
// What the helper passes out may be called where the caller has handlers of its own.
fn around<e>(f: fn(fn() -> Int / {e}) -> Int / {e}): Int / {e} {
  match catch(fn() => { let n = f(fn() => f(fn() => 1)); if n == 0 { Fail.fail(0) } else { n } }) { Ok(n) => n, Err(_) => 0 - 1 }
}
fn failsInside(): Result<Int, Text> {
  catch(fn() => around(fn(k) => { let x = k(); if x > 1 { Fail.fail("deep ${x}") } else { x + 1 } }))
}
fn catchesInside(): Result<Int, Text> {
  catch(fn() => around(fn(k) => match catch(k) { Ok(n) => if n > 1 { Fail.fail("again") } else { n + 1 }, Err(_) => 100 }))
}

// A function given back runs with the handlers it is called with.
fn delayed<a, e>(f: fn() -> a / {Fail<Int>, e}): fn() -> Result<a, Int> / {e} { fn() => catch(f) }
fn later<e>(f: fn() -> Unit / {e}): fn() -> Result<Unit, Int> / {e} { delayed(fn() => { f(); Fail.fail(5) }) }
fn calledLater(): Result<Result<Unit, Int>, Text> { let g = later(fn() => Fail.fail("late")); catch(g) }
fn calledLaterOwn(): Result<Unit, Int> { let g = later(fn() => ()); g() }

// A helper as the value of a definition that takes nothing: each use of it is its own.
fn quietly<e>(f: fn() -> Unit / {e}): Unit / {e} { match catch(fn() => { f(); Fail.fail(1) }) { Ok(_) => (), Err(_) => () } }
fn chosen<e>(): fn(fn() -> Unit / {e}) -> Unit / {e} { quietly }
fn asText(): Result<Unit, Text> { let q = chosen(); catch(fn() => q(fn() => Fail.fail("k"))) }
fn asInt(): Result<Unit, Int> { let q = chosen(); catch(fn() => q(fn() => Fail.fail(3))) }

// A function that the caller makes names what it performs: the helper's `catch` is for it.
fn made<e>(f: fn() -> Unit / {e}, make: fn(fn() -> Unit / {e}) -> fn() -> Int / {Fail<Text>}): Result<Int, Text> { catch(make(f)) }
fn madeNamed(): Result<Int, Text> { made(fn() => Fail.fail("inner"), fn(q) => fn() => { q(); 1 }) }

// The same function comes back with a type that names less than when it went out.
fn back<e>(same: fn(fn() -> Int / {Fail<Text>, e}) -> fn() -> Int / {e}): Int / {e} {
  let g = same(fn() => Fail.fail("the helper's own"));
  match catch(fn() => if g() > 0 { Fail.fail(0) } else { 1 }) { Ok(n) => n, Err(n) => n + 10 }
}
fn cameBack(): Result<Int, Text> { catch(fn() => back(fn(k) => k)) }

// The caller passes the handler too.
fn withRunner<e>(f: fn() -> Unit / {e}, run: fn(fn() -> Unit / {Fail<Text>, e}) -> Unit / {e}): Text / {e} {
  match catch(fn() => { run(fn() => { f(); Fail.fail("own") }); Fail.fail(1) }) { Ok(_) => "ok", Err(_) => "ran" }
}
fn callersRunner(): Text { withRunner(fn() => (), fn(k) => match catch(k) { Ok(_) => (), Err(_) => () }) }
fn callersOwnFails(): Result<Text, Text> { catch(fn() => withRunner(fn() => Fail.fail("mine"), fn(k) => match catch(k) { Ok(_) => (), Err(_) => () })) }
fn callersRunnerFails(): Result<Text, Text> { catch(fn() => withRunner(fn() => (), fn(k) => match catch(k) { Ok(_) => (), Err(m) => Fail.fail("run: ${m}") })) }

// `?` ends the helper, not its caller, and leaves the handlers as they were.
fn firstBig<e>(xs: List<Int>, f: fn(Int) -> Option<Int> / {e}): Option<Int> / {e} {
  let n = f(List.length(xs))?;
  match catch(fn() => if n > 9 { Fail.fail("big") } else { n }) { Ok(_) => None, Err(_) => Some(n) }
}
fn early(): Result<List<Option<Int>>, Text> {
  catch(fn() => [firstBig([], fn(n) => None), firstBig([1], fn(n) => Some(n + 9)), firstBig([1, 2], fn(n) => Fail.fail("after ${n}"))])
}
"#,
        &[
            ("failsInside", r#"Err("deep 2")"#),
            ("catchesInside", r#"Err("again")"#),
            ("calledLater", r#"Err("late")"#),
            ("calledLaterOwn", "Err(5)"),
            ("asText", r#"Err("k")"#),
            ("asInt", "Err(3)"),
            ("madeNamed", r#"Err("inner")"#),
            ("cameBack", r#"Err("the helper's own")"#),
            ("callersRunner", r#""ran""#),
            ("callersOwnFails", r#"Ok("ran")"#),
            ("callersRunnerFails", r#"Err("run: own")"#),
            ("early", r#"Err("after 2")"#),
        ],
    );
}

#[test]
fn functions_cross_inside_values() {
    check(
        r#"
type Hook<f> = { name: Text, run: f }
type Tree<f> = Leaf | Node(Tree<f>, f, Tree<f>)

fn failing(s: Text): Int / {Fail<Text>} { Fail.fail(s) }
fn fine(n: Int): Int / {Fail<Text>} { if n == 0 { Fail.fail("zero") } else { n } }

fn runAll<e>(hooks: List<Hook<fn() -> Int / {e}>>): Int / {e} {
  match catch(fn() => { let n = List.fold(hooks, 0, fn(s, h) => s + h.run()); if n > 100 { Fail.fail("big") } else { n } }) { Ok(n) => n, Err(_) => 0 - 1 }
}
fn hooks(): Result<Int, Text> { catch(fn() => runAll([Hook { name: "a", run: fn() => fine(1) }, Hook { name: "b", run: fn() => failing("hook b") }])) }
fn hooksOwn(): List<Int> { [runAll([Hook { name: "a", run: fn() => 1 }, Hook { name: "b", run: fn() => 2 }]), runAll([Hook { name: "a", run: fn() => 1000 }])] }

fn maybe<e>(f: Option<fn() -> Int / {e}>): Int / {e} {
  match f { None => 0, Some(g) => match catch(fn() => { let n = g(); if n == 3 { Fail.fail("three") } else { n } }) { Ok(n) => n, Err(_) => 33 } }
}
fn option(): Result<Int, Text> { catch(fn() => maybe(Some(fn() => Fail.fail("some")))) }
fn optionOwn(): List<Int> { [maybe(None), maybe(Some(fn() => 3)), maybe(Some(fn() => 4))] }

fn walk<e>(t: Tree<fn() -> Int / {e}>): Int / {e} {
  match t {
    Leaf => 0,
    Node(l, f, r) => match catch(fn() => { let n = f(); if n < 0 { Fail.fail("negative") } else { n } }) { Ok(n) => walk(l) + n + walk(r), Err(_) => walk(l) + walk(r) },
  }
}
fn tree(): Result<Int, Text> { catch(fn() => walk(Node(Node(Leaf, fn() => fine(1), Leaf), fn() => fine(0 - 5), Node(Leaf, fn() => failing("leaf"), Leaf)))) }
fn treeOwn(): Int { walk(Node(Node(Leaf, fn() => 1, Leaf), fn() => 0 - 5, Node(Leaf, fn() => 7, Leaf))) }

// Functions given back in a list.
fn careful<e>(fs: List<fn() -> Int / {e}>): List<fn() -> Int / {e}> {
  List.map(fs, fn(f) => fn() => match catch(fn() => { let n = f(); if n == 2 { Fail.fail("two") } else { n } }) { Ok(n) => n, Err(_) => 22 })
}
fn sum<e>(fs: List<fn() -> Int / {e}>): Int / {e} { List.fold(fs, 0, fn(s, f) => s + f()) }
fn listOwn(): Int { sum(careful([fn() => 1, fn() => 2])) }
fn list(): Result<Int, Text> { catch(fn() => sum(careful([fn() => fine(1), fn() => failing("in a list")]))) }
"#,
        &[
            ("hooks", r#"Err("hook b")"#),
            ("hooksOwn", "[3, -1]"),
            ("option", r#"Err("some")"#),
            ("optionOwn", "[0, 33, 4]"),
            ("tree", r#"Err("leaf")"#),
            ("treeOwn", "8"),
            ("listOwn", "23"),
            ("list", r#"Err("in a list")"#),
        ],
    );
}

#[test]
fn helpers_may_call_themselves() {
    check(
        r#"
fn importAll<e>(n: Int, one: fn(Int) -> Int / {e}, sum: Int): Int / {e} {
  if n == 0 { sum } else {
    let x = match catch(fn() => { let x = one(n); if x % 2 == 0 { Fail.fail("even") } else { x } }) { Ok(x) => x, Err(_) => 0 };
    importAll(n - 1, one, sum + x)
  }
}
fn odd(): Int { importAll(5, fn(x) => x, 0) }
fn stops(): Result<Int, Text> { catch(fn() => importAll(5, fn(x) => if x == 3 { Fail.fail("three") } else { x }, 0)) }
// Its tail calls take no stack: more of them than calls may nest.
fn long(): Int { importAll(21000, fn(x) => 1, 0) }

// Two that call each other.
fn ping<e>(n: Int, f: fn() -> Unit / {e}): Text / {e} {
  match catch(fn() => if n < 0 { Fail.fail("negative") } else { f() }) { Ok(_) => (), Err(_) => () };
  if n == 0 { "ping" } else { pong(n - 1, f) }
}
fn pong<e>(n: Int, f: fn() -> Unit / {e}): Text / {e} {
  match catch(fn() => if n < 0 { Fail.fail("negative") } else { f() }) { Ok(_) => (), Err(_) => () };
  if n == 0 { "pong" } else { ping(n - 1, f) }
}
fn both(): Text { ping(21001, fn() => ()) }

// A new function each time, around the last one.
fn nest<e>(n: Int, f: fn() -> Int / {e}): Int / {e} {
  let g = fn() => match catch(fn() => { let v = f(); if v > 1000 { Fail.fail("big") } else { v + 1 } }) { Ok(v) => v, Err(_) => 0 };
  if n == 0 { g() } else { nest(n - 1, g) }
}
fn nested(): Int { nest(300, fn() => 0) }
fn nestedFails(): Result<Int, Text> { catch(fn() => nest(300, fn() => Fail.fail("bottom"))) }

// A function back from each call.
fn chain<e>(n: Int, f: fn() -> Int / {e}): fn() -> Int / {e} {
  if n == 0 { f } else {
    let g = chain(n - 1, f);
    fn() => match catch(fn() => { let v = g(); if v < 0 { Fail.fail("negative") } else { v + 1 } }) { Ok(v) => v, Err(_) => 0 }
  }
}
fn chained(): Int { let g = chain(300, fn() => 0); g() }
fn chainedFails(): Result<Int, Text> { let g = chain(300, fn() => Fail.fail("end")); catch(g) }
"#,
        &[
            ("odd", "9"),
            ("stops", r#"Err("three")"#),
            ("long", "21000"),
            ("both", r#""pong""#),
            ("nested", "301"),
            ("nestedFails", r#"Err("bottom")"#),
            ("chained", "300"),
            ("chainedFails", r#"Err("end")"#),
        ],
    );
}

#[test]
fn a_function_wrapped_many_times_is_dropped_without_the_stack() {
    let src = r#"
fn wrap<e>(n: Int, f: fn() -> Int / {e}): fn() -> Int / {e} {
  if n == 0 { f } else { wrap(n - 1, fn() => match catch(fn() => { let v = f(); if v < 0 { Fail.fail("negative") } else { v } }) { Ok(v) => v, Err(_) => 0 }) }
}
fn many(): Int { let g = wrap(8000, fn() => 5); 1 }
fn called(): Int { let g = wrap(1000, fn() => 5); g() }
"#;
    check(src, &[("many", "1"), ("called", "5")]);
}

#[test]
fn branches_of_a_task_fail_to_the_caller() {
    check(
        r#"
effect Count { fn tick(): Int }

fn all<e>(fs: List<fn() -> Int / {e}>): List<Int> / {e} {
  match catch(fn() => { let xs = Task.all(fs); if List.length(xs) == 0 { Fail.fail("none") } else { xs } }) { Ok(xs) => xs, Err(_) => [0] }
}
fn branch(): Result<List<Int>, Text> { catch(fn() => all([fn() => 1, fn() => Fail.fail("branch")])) }
fn branches(): List<List<Int>> { [all([fn() => 1, fn() => 2]), all([])] }

fn inBranch<e>(f: fn() -> Int / {e}): List<Int> / {e} {
  Task.all([fn() => match catch(fn() => { let n = f(); if n < 0 { Fail.fail("negative") } else { n } }) { Ok(n) => n, Err(_) => 0 }])
}
fn inside(): Result<List<Int>, Text> { catch(fn() => inBranch(fn() => Fail.fail("from outside"))) }

// A handler with state around the branches is still refused, whoever performs.
fn outside(): List<Int> {
  handle all([fn() => Count.tick()]) with Count(n = 0) { tick() => resume(n, n + 1) }
}
"#,
        &[("branch", r#"Err("branch")"#), ("branches", "[[1, 2], [0]]"), ("inside", r#"Err("from outside")"#)],
    );
}

#[test]
fn a_handler_around_a_granted_effect_sees_all_of_its_body() {
    // As before: a transaction must hold the writes of the functions passed to it too.
    check(
        r#"
fn dry<e>(f: fn() -> Unit / {e}): Int / {Db, e} {
  handle match catch(fn() => { Db.put("own", "1"); f(); Fail.fail("done") }) { Ok(_) => (), Err(_) => () } with Db(n = 0) { put(k, v) => resume((), n + 1), return(_) => n }
}
fn writes(): Int / {Db} { dry(fn() => { Db.put("a", "1"); Db.put("b", "2") }) }
fn kept(): Option<Text> / {Db} { let n = writes(); Db.get("a") }
"#,
        &[("writes", "3"), ("kept", "None")],
    );
}

#[test]
fn a_handler_of_reads_sees_rows_read_by_key() {
    check(
        r#"
type Note = { text: Text }
table notes: Table<Int, Note>
fn filled(): Unit / {Db} { Table.put(notes, 1, Note { text: "one" }); Table.put(notes, 3, Note { text: "three" }) }
fn texts(ks: List<Int>): List<Option<Text>> / {Db} { List.map(Table.getMany(notes, ks), fn(n) => Option.map(n, fn(n) => n.text)) }

fn hidden(): List<Option<Text>> / {Db} { filled(); handle texts([1, 3]) with Db { read(t, plan) => resume([]) } }
// One read, whose rows may come in any order.
fn passedOn(): List<Text> / {Db} {
  filled();
  handle List.map(texts([3, 2, 1, 3]), fn(t) => Option.withDefault(t, "none")) with Db(reads = 0) {
    read(t, plan) => resume(List.reverse(Db.read(t, plan)), reads + 1),
    return(found) => List.append(found, "${reads} read"),
  }
}
// The rows of an earlier read, more than were asked for.
fn all(): List<Option<Text>> / {Db} {
  filled();
  handle { Table.rows(notes); texts([3, 2]) } with Db(had: List<DbRow> = []) {
    read(t, plan) => { let rows = if List.isEmpty(had) { Db.read(t, plan) } else { had }; resume(rows, rows) },
  }
}
fn none(): Int / {Db} { handle { texts([]); 0 } with Db(n = 0) { read(t, plan) => resume([], n + 1), return(_) => n } }
// A plan holds 1,000 values.
fn many(): List<Int> / {Db} {
  filled();
  handle List.length(List.filter(texts(List.range(0, 2500)), Option.isSome)) with Db(n = 0) {
    read(t, plan) => resume(Db.read(t, plan), n + 1),
    return(found) => [found, n],
  }
}
// A handler of writes alone leaves reads alone.
fn dry(): List<Option<Text>> / {Db} {
  filled();
  handle { Table.put(notes, 1, Note { text: "new" }); texts([1]) } with Db { write(changes) => resume(true) }
}
"#,
        &[
            ("hidden", "[None, None]"),
            ("passedOn", r#"["three", "none", "one", "three", "1 read"]"#),
            ("all", r#"[Some("three"), None]"#),
            ("none", "0"),
            ("many", "[2, 3]"),
            ("dry", r#"[Some("one")]"#),
        ],
    );
}

/// The same for functions inside a type that takes effects: its declaration says what they name.
#[test]
fn what_a_type_brings_is_left_alone_too() {
    check(
        r#"
type Job<e> = { name: Text, run: fn() -> Int / {e} }
fn mine(): Int / {Fail<Text>} { Fail.fail("mine") }

fn orZero<e>(j: Job<{e}>): Int / {e} {
  match catch(fn() => { let n = j.run(); if n < 0 { Fail.fail("negative") } else { n } }) { Ok(n) => n, Err(_) => 0 }
}
fn passesOn(): Result<Int, Text> { catch(fn() => orZero(Job { name: "a", run: mine })) }
fn catchesItsOwn(): Int { orZero(Job { name: "a", run: fn() => 0 - 4 }) }

// Named by the declaration, and so wanted.
type Try<e> = { run: fn() -> Int / {Fail<Text>, e} }
fn tried<e>(t: Try<{e}>): Result<Int, Text> / {e} { catch(t.run) }
fn wanted(): Result<Result<Int, Text>, Text> { catch(fn() => tried(Try { run: mine })) }

// What handles it for this one shows only in the declaration of `Try`.
fn hidden<e>(f: fn() -> Int / {e}): Result<Int, Text> / {e} { tried(Try { run: f }) }
fn stillPassesOn(): Result<Result<Int, Text>, Text> { catch(fn() => hidden(mine)) }

// Further inside: in a variant, in a type's argument, in the type itself.
type Tree<e> = Leaf(fn() -> Int / {e}) | Two(Tree<{e}>, Tree<{e}>)
fn sum<e>(t: Tree<{e}>): Int / {e} {
  match t { Leaf(f) => orZero(Job { name: "leaf", run: f }), Two(a, b) => sum(a) + sum(b) }
}
fn inATree(): Result<Int, Text> { catch(fn() => sum(Two(Leaf(fn() => 1), Leaf(mine)))) }
fn treeOfNone(): Int { sum(Two(Leaf(fn() => 1), Leaf(fn() => 0 - 1))) }
type In<a> = { x: a }
fn each<e>(j: In<List<Job<{e}>>>): Int / {e} {
  match catch(fn() => { let ns = List.map(j.x, fn(j) => j.run()); if List.length(ns) > 9 { Fail.fail("many") } else { List.length(ns) } }) { Ok(n) => n, Err(_) => 0 }
}
fn inAnArgument(): Result<Int, Text> { catch(fn() => each(In { x: [Job { name: "a", run: mine }] })) }

// On its way out, a function made inside keeps what its own maker handles.
fn quiet<e>(j: Job<{e}>): Job<{e}> { Job { name: "quiet", run: fn() => orZero(j) } }
fn madeInside(): Result<Int, Text> { catch(fn() => quiet(Job { name: "a", run: mine }).run()) }
"#,
        &[
            ("passesOn", "Err(\"mine\")"),
            ("catchesItsOwn", "0"),
            ("wanted", "Ok(Err(\"mine\"))"),
            ("stillPassesOn", "Err(\"mine\")"),
            ("inATree", "Err(\"mine\")"),
            ("treeOfNone", "1"),
            ("inAnArgument", "Err(\"mine\")"),
            ("madeInside", "Err(\"mine\")"),
        ],
    );
}

#[test]
fn a_traits_method_performs_what_it_names_where_it_is_called() {
    check(
        r#"
effect Ask { fn ask(): Int }
trait Size<a> { fn size(x: a): Int / {Ask, Fail<a>} }
impl Size<Text> { fn size(x: Text): Int / {Ask, Fail<Text>} { if x == "" { Fail.fail("empty") } else { Ask.ask() + Text.length(x) } } }
impl Size<Int> { fn size(x: Int): Int { x } }
impl times: Size<Int> { fn size(x: Int): Int / {Ask} { x * Ask.ask() } }
impl<a: Size> Size<List<a>> {
  fn size(xs: List<a>): Int / {Ask, Fail<List<a>>} { match catch(fn() => List.fold(xs, 0, fn(n, x) => n + Size.size(x))) { Ok(n) => n, Err(x) => Fail.fail([x]) } }
}

fn twice<a: Size>(x: a): Int / {Ask, Fail<a>} { Size.size(x) + Size.size(x) }
fn tried<a: Size>(x: a): Result<Int, a> / {Ask} { catch(fn() => twice(x)) }
// Its own handler is for the method, not for the function it is given.
fn with<a: Size, e>(x: a, f: fn(Int) -> Int / {e}): Result<Int, a> / {e} { catch(fn() => handle f(Size.size(x)) with Ask { ask() => resume(100) }) }

fn ten<a>(f: fn() -> a / {Ask}): a { handle f() with Ask { ask() => resume(10) } }
fn sizes(): List<Result<Int, Text>> { ten(fn() => [tried("abc"), tried("")]) }
fn numbers(): List<Result<Int, Int>> { ten(fn() => [tried(4), tried(4, using times)]) }
fn lists(): List<Result<Int, List<Text>>> { ten(fn() => [tried(["a", "bc"]), tried(["a", "", "b"])]) }
fn own(): List<Result<Int, Int>> { ten(fn() => [with(4, fn(n) => n + Ask.ask()), with(4, fn(n) => n + Ask.ask(), using times)]) }
"#,
        &[("sizes", "[Ok(26), Err(\"empty\")]"), ("numbers", "[Ok(8), Ok(80)]"), ("lists", "[Ok(46), Err([\"empty\"])]"), ("own", "[Ok(14), Ok(410)]")],
    );
}
