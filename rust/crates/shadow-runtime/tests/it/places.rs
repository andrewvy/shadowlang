//! An error says where in the code it was, and through which calls it came. Compiled code and the
//! evaluator say the same.

use shadow_codebase::places::lines;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::error::ShadowError;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::sync::Arc;

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(work)
}

fn saved(src: &str) -> (Codebase, NsMap) {
    block_on(async {
        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "test".into(), ..Default::default() };
        if let Err(e) = cb.edit("main", &req).await {
            panic!("{}", e.to_json());
        }
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        for h in ns.values() {
            cb.get_def(h).await.unwrap();
        }
        (cb, ns)
    })
}

/// The error that `f(0)` stops with, on a thread of its own.
fn stops(cb: &Codebase, hash: &str, fuel: i64, compiled: bool) -> Box<ShadowError> {
    let (defs, hash) = (FrozenDefs::of(cb), hash.to_string());
    let go = move || {
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(fuel) }).compiled(compiled);
        rt.call(&hash, vec![Value::Int(0)]).map(|v| shadow_runtime::show_value(&v)).expect_err("it stops with an error")
    };
    std::thread::Builder::new().stack_size(64 << 20).spawn(go).unwrap().join().unwrap()
}

/// Where the functions that `want` names stop: a name, and below it the places.
fn check(src: &str, want: &str) {
    let (cb, ns) = saved(src);
    for compiled in [true, false] {
        let mut got = String::new();
        for name in want.lines().filter(|l| !l.is_empty() && !l.starts_with(' ')) {
            let e = stops(&cb, &ns[name], 100_000, compiled);
            let told = cb.places(&ns, &e.trace.unwrap_or_default(), Some(name));
            got += &format!("\n{name}\n{}", lines(&told).iter().map(|l| format!("  {l}\n")).collect::<String>());
        }
        assert_eq!(got.trim(), want.trim(), "compiled: {compiled}");
    }
}

#[test]
fn an_error_came_through_these_calls() {
    check(
        r#"
fn share(all: Int, by: Int): Int { all / by }

fn plain(n: Int): Int { share(10, n) }

// A call that ends its function leaves no trace of its own in the machine, but is told.
fn first(n: Int): Int { second(n * 2) }
fn second(n: Int): Int { share(1, n) }

fn fact(n: Int): Int { if n == 5 { share(n, 0) } else { 1 + fact(n + 1) } }

fn isEven(n: Int): Int { if n == 3 { share(n, 0) } else { 1 + isOdd(n + 1) } }
fn isOdd(n: Int): Int { if n == 3 { share(n, 0) } else { 2 + isEven(n + 1) } }

fn inFunctions(n: Int): List<Int> {
  let f = fn(x: Int) => 100 / x;
  let g = fn(x: Int) => f(x - 1);
  List.map([3, 2, 1], g)
}

fn apply(f: fn(Int) -> Int, n: Int): Int { 1 + f(n) }
fn passed(n: Int): Int { apply(fn(x) => share(1, x), n) }

fn piped(n: Int): Int {
  [1, 2]
    |> List.map(fn(x) => x - 1)
    |> List.map(fn(x) => 10 / x)
    |> List.length
}

fn written(n: Int): Text { "half of it is ${1 / n}, or ${n}" }

fn row(n: Int): Html { <li class={Text.of(1 / n)}>{Text.of(n)}</li> }
fn page(n: Int): Html {
  <ul>
    {List.map([n], row)}
  </ul>
}

fn decided(n: Int): Bool { n == 0 && 1 / n > 0 }
fn condition(n: Int): Int { if 1 / n > 1 { 1 } else { 2 } }
fn matched(n: Int): Int {
  match Some(1 / n) {
    Some(k) => k,
    None => 0,
  }
}
fn arm(n: Int): Int {
  match n {
    1 => 1,
    k => 1 / k,
  }
}
"#,
        r#"
plain
  in `share`, line 2: `all / by`
  called from `plain`, line 2: `share(10, n)`

first
  in `share`, line 2: `all / by`
  called from `second`, line 2: `share(1, n)`
  called from `first`, line 2: `second(n * 2)`

fact
  in `share`, line 2: `all / by`
  called from `fact`, line 2: `share(n, 0)`
  called from `fact`, line 2: `fact(n + 1)`, 5 times

isEven
  in `share`, line 2: `all / by`
  called from `isOdd`, line 2: `share(n, 0)`
  called from `isEven`, line 2: `isOdd(n + 1)`
  called from `isOdd`, line 2: `isEven(n + 1)`
  called from `isEven`, line 2: `isOdd(n + 1)`

inFunctions
  in `inFunctions`, line 2: `100 / x`
  called from `inFunctions`, line 3: `f(x - 1)`
  called from `inFunctions`, line 4: `List.map([3, 2, 1], g)`

passed
  in `share`, line 2: `all / by`
  called from `passed`, line 2: `share(1, x)`
  called from `apply`, line 2: `f(n)`
  called from `passed`, line 2: `apply(fn(x) => share(1, x), n)`

piped
  in `piped`, line 2: `10 / x`

written
  in `written`, line 2: `1 / n`

page
  in `row`, line 2: `1 / n`
  called from `page`, line 2: `List.map([n], row)`

decided
  in `decided`, line 2: `1 / n`

condition
  in `condition`, line 2: `1 / n`

matched
  in `matched`, line 2: `1 / n`

arm
  in `arm`, line 4: `1 / k`
"#,
    );
}

#[test]
fn an_error_in_what_the_language_calls() {
    check(
        r#"
type Money = { cents: Int }

impl ToText<Money> {
  fn toText(m: Money): Text { Int.toText(1 / m.cents) }
}

impl Order<Money> {
  fn compare(a: Money, b: Money): Ordering { Order.compare(1 / a.cents, 1 / b.cents) }
}

trait Area<a> {
  fn area(x: a): Int
}

impl Area<Money> {
  fn area(m: Money): Int { 1 / m.cents }
}

table notes: Table<Text, Money>

effect Ask {
  fn ask(q: Int): Int
}

fn shown(n: Int): Text { "it costs ${Money { cents: n }}" }
fn least(n: Int): Bool { Money { cents: n } < Money { cents: 2 } }
fn sorted(n: Int): List<Money> { List.sort([Money { cents: n }, Money { cents: 2 }]) }

fn areas<a: Area>(xs: List<a>): Int { List.fold(xs, 0, fn(n, x) => n + Area.area(x)) }
fn whole(n: Int): Int { areas([Money { cents: n }]) }

fn update(n: Int): Option<Money> / {Db<notes>} {
  Table.put(notes, "a", Money { cents: n });
  Table.update(notes, "a", fn(m) => Option.map(m, fn(x) => Money { cents: 1 / x.cents }))
}
fn atomic(n: Int): Option<Int> / {Db<notes>} {
  Table.atomic(fn() => {
    Table.put(notes, "a", Money { cents: n });
    1 / n
  })
}

fn half(n: Int): Int { 1 / n }
fn both(n: Int): List<Int> { Task.all([fn() => 1, fn() => half(n)]) }
fn many(n: Int): List<Int> { Task.map([1, 2, n], half) }

fn asks(n: Int): Int / {Ask} { Ask.ask(n) + 1 }
fn answers(n: Int): Int {
  handle asks(n) with Ask {
    ask(q) => resume(1 / q),
  }
}
fn after(n: Int): Int {
  handle 1 / asks(n) with Ask {
    ask(q) => resume(q - 1),
  }
}
fn nobody(n: Int): Int {
  handle asks(n) with Ask {
    ask(q) => share(q),
  }
}
fn share(n: Int): Int { 1 / n }
fn caught(n: Int): Int {
  match catch(fn() => if n == 0 { Fail.fail("no") } else { 1 }) {
    Ok(k) => k,
    Err(why) => half(Text.length(why) - 2),
  }
}
"#,
        r#"
shown
  in `ToText.Money`, line 3: `1 / m.cents`
  called from `shown`, line 2: `"it costs ${Money { cents: n }}"`

least
  in `Order.Money`, line 3: `1 / a.cents`
  called from `least`, line 2: `Money { cents: n } < Money { cents: 2 }`

sorted
  in `Order.Money`, line 3: `1 / b.cents`
  called from `sorted`, line 2: `List.sort([Money { cents: n }, Money { cents: 2 }])`

whole
  in `Area.Money`, line 3: `1 / m.cents`
  called from `areas`, line 2: `Area.area(x)`
  called from `whole`, line 2: `areas([Money { cents: n }])`

update
  in `update`, line 3: `1 / x.cents`

atomic
  in `atomic`, line 4: `1 / n`

both
  in `half`, line 2: `1 / n`
  called from `both`, line 2: `half(n)`

many
  in `half`, line 2: `1 / n`
  called from `many`, line 2: `Task.map([1, 2, n], half)`

answers
  in `answers`, line 3: `1 / q`
  called from `asks`, line 2: `Ask.ask(n)`
  called from `answers`, line 2: `asks(n)`

after
  in `after`, line 2: `1 / asks(n)`

nobody
  in `share`, line 2: `1 / n`
  called from `nobody`, line 3: `share(q)`
  called from `asks`, line 2: `Ask.ask(n)`
  called from `nobody`, line 2: `asks(n)`

caught
  in `half`, line 2: `1 / n`
  called from `caught`, line 4: `half(Text.length(why) - 2)`
"#,
    );
}
