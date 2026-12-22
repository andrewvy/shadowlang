//! Sizes are checked before a value is built: an oversized text, encoding or row is a `limit`
//! error, not an allocation.

use crate::common::load;
use shadow_runtime::eval::{EffectHandler, Error};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use std::sync::Arc;

// `tree(40)` holds 2^40 leaves in 41 distinct values, since each level uses the one below twice.
const SRC: &str = r#"
type Tree = Leaf | Node(Tree, Tree)

table lt.rows: Table<Int, Tree>

fn lt.tree(n: Int): Tree { if n == 0 { Leaf } else { let t = lt.tree(n - 1); Node(t, t) } }
fn lt.page(n: Int): Html { if n == 0 { Html.text("leaf") } else { let t = lt.page(n - 1); Html.fragment([t, t]) } }

fn lt.joined(): Text { Text.join(std.List.repeat(std.Text.repeat("x", 1000000), 1000), "") }
fn lt.replaced(): Text { std.Text.replace(std.Text.repeat("a", 100000), "a", std.Text.repeat("b", 100000)) }
fn lt.repeated(): Text { std.Text.repeat(std.Text.repeat("x", 100), 200000) }
fn lt.padded(): Text { std.Text.padStart("x", 200000, std.Text.repeat("-", 100)) }
fn lt.encoded(): Text { Json.encode(lt.tree(40)) }
fn lt.converted(): Json { Json.from(lt.tree(40)) }
fn lt.rendered(): Text { Html.render(lt.page(40)) }
fn lt.stored(): Unit / {Db} { Table.put(lt.rows, 1, lt.tree(40)) }

fn lt.fits(): Int { Text.length(Text.join(std.List.repeat(std.Text.repeat("é", 1000), 1000), "")) }
"#;

const TOO_LONG: &str = "a Text grew past 16777216 characters";

#[tokio::test(flavor = "multi_thread")]
async fn oversized_values_are_refused_before_they_are_built() {
    let l = load(&[SRC]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    for compiled in [false, true] {
        let run = |name: &str| {
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(5_000_000) }).compiled(compiled);
            rt.call(&l.ns[name], vec![]).map(|v| v.as_int()).map_err(|e| (e.code.clone(), e.message()))
        };
        for (name, message) in [
            ("lt.joined", TOO_LONG),
            ("lt.replaced", TOO_LONG),
            ("lt.repeated", TOO_LONG),
            ("lt.padded", TOO_LONG),
            ("lt.encoded", "a value's JSON grew past 64 MiB"),
            ("lt.converted", "a value's JSON grew past 64 MiB"),
            ("lt.rendered", "a Text of HTML grew past 64 MiB"),
            ("lt.stored", "a row grew past 64 MiB"),
        ] {
            assert_eq!(run(name), Err(("limit".into(), message.into())), "{name}, compiled: {compiled}");
        }
        assert_eq!(run("lt.fits"), Ok(Some(1_000_000)), "compiled: {compiled}");
    }
}

// Each Text is 100 kB: 300 kept are 30 MB, past the 16 MiB a run is given here.
const MEMORY: &str = r#"
fn mem.keep(n: Int): List<Text> { List.map(List.range(0, n), fn(i: Int) => std.Text.repeat("a", 100000)) }
fn mem.hoard(n: Int): Int { List.length(mem.keep(n)) }
fn mem.churn(n: Int): Int { List.fold(List.range(0, n), 0, fn(acc, i) => acc + Text.length(std.Text.repeat("a", 100000))) }
// Two branches share the run's limit.
fn mem.branches(n: Int): Int { List.length(Task.all([fn() => mem.keep(n), fn() => mem.keep(n)])) }
"#;

/// The test binary counts what each thread holds (compile_bench.rs installs the allocator), so
/// a run given 16 MiB stops when it holds more, however much it has freed on the way.
#[tokio::test]
async fn a_run_stops_past_its_memory_limit() {
    let l = load(&[MEMORY]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let over = || Err(("limit".into(), "evaluation used more memory than its limit of 16 MiB".into()));
    for compiled in [false, true] {
        // Each takes an argument, so that no run answers with a constant remembered from another.
        let run = |name: &str, n: i64, limit: Option<usize>| {
            let (defs, h) = (defs.clone(), l.ns[name].clone());
            move || {
                let handler = Arc::new(TestHandler::new(None));
                let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(1_000_000_000) }).compiled(compiled).memory_limit(limit);
                rt.call(&h, vec![Value::Int(n)]).map(|v| v.as_int()).map_err(|e| (e.code.clone(), e.message()))
            }
        };
        let limit = Some(16 << 20);
        assert_eq!(run("mem.hoard", 300, limit)(), over(), "compiled: {compiled}");
        assert_eq!(run("mem.hoard", 300, None)(), Ok(Some(300)), "compiled: {compiled}");
        assert_eq!(run("mem.churn", 300, limit)(), Ok(Some(30_000_000)), "compiled: {compiled}");
        assert_eq!(run("mem.hoard", 100, limit)(), Ok(Some(100)), "compiled: {compiled}");
        // One after the other outside a coroutine, side by side inside one: 10 MB each.
        assert_eq!(run("mem.branches", 100, limit)(), over(), "compiled: {compiled}");
        assert_eq!(shadow_runtime::co::run(run("mem.branches", 100, limit)).await.unwrap(), over(), "compiled: {compiled}");
        assert_eq!(shadow_runtime::co::run(run("mem.branches", 50, limit)).await.unwrap(), Ok(Some(2)), "compiled: {compiled}");
    }
}

/// A handler whose `Config.get` answers 100 kB that comes from I/O.
struct Fetches;

impl EffectHandler for Fetches {
    fn perform(&self, _op: &str, _args: &[Value]) -> Result<Value, Error> {
        Ok(Value::some(shadow_runtime::co::co_await(async { Value::text("a".repeat(100_000)) })))
    }
}

const FETCHED: &str = r#"
fn mem.fetched(n: Int): Int / {Config} {
  List.length(List.map(List.range(0, n), fn(i: Int) => Option.withDefault(Config.get("page"), "")))
}
"#;

#[tokio::test]
async fn what_io_brings_in_counts_too() {
    let l = load(&[FETCHED]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let run = |n: i64| {
        let (defs, h) = (defs.clone(), l.ns["mem.fetched"].clone());
        move || {
            let rt = Runtime::new(defs, RuntimeOptions { handler: Arc::new(Fetches), granted: None, fuel: Some(1_000_000) }).memory_limit(Some(16 << 20));
            rt.call(&h, vec![Value::Int(n)]).map(|v| v.as_int()).map_err(|e| e.code.clone())
        }
    };
    // 30 MB kept is past 16 MiB, whether the run blocks on it or waits in a coroutine.
    assert_eq!(run(300)(), Err("limit".into()));
    assert_eq!(shadow_runtime::co::run(run(300)).await.unwrap(), Err("limit".into()));
    assert_eq!(shadow_runtime::co::run(run(100)).await.unwrap(), Ok(Some(100)));
}
