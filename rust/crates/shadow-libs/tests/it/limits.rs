//! Sizes are checked before a value is built: an oversized text, encoding or row is a `limit`
//! error, not an allocation.

use crate::common::{load, load_with, photo};
use shadow_runtime::co::co_await;
use shadow_runtime::eval::{EffectHandler, Error};
use shadow_runtime::handlers::{FrozenDefs, NoEffects, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value, memory};
use std::sync::{Arc, Mutex};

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

const JSON: &str = r#"
fn mem.items(text: Text): Int { List.length(Option.withDefault(Option.andThen(Json.parse(text), Json.list), [])) }
fn mem.names(text: Text): Int { List.length(Option.withDefault(Option.map(Json.parse(text), Json.keys), [])) }
"#;

/// A list of zeros takes 36 times the memory of its text.
#[tokio::test]
async fn json_is_read_up_to_the_memory_that_a_run_may_hold() {
    let l = load(&[JSON]).await;
    let run = |name: &str, text: String, mib: usize| {
        let options = RuntimeOptions { handler: Arc::new(NoEffects), granted: None, fuel: None };
        let rt = Runtime::new(FrozenDefs::of(&l.cb), options).memory_limit(Some(mib << 20));
        rt.call(&l.ns[name], vec![Value::text(text)]).map(|v| v.as_int()).map_err(|e| (e.code.clone(), e.message()))
    };
    let zeros = |n: usize| format!("[{}0]", "0,".repeat(n - 1));
    let fields = |n: usize| format!("{{{}}}", (0..n).map(|i| format!(r#""k{i}":0"#)).collect::<Vec<_>>().join(","));
    let over = || Err(("limit".to_string(), "reading the JSON took more memory than the run may hold".to_string()));
    assert_eq!([run("mem.items", zeros(100_000), 16), run("mem.items", zeros(1_000_000), 256)], [Ok(Some(100_000)), Ok(Some(1_000_000))]);
    assert_eq!([run("mem.items", zeros(1_000_000), 16), run("mem.items", zeros(8_000_000), 256)], [over(), over()]);
    assert_eq!([run("mem.names", fields(10_000), 16), run("mem.names", fields(1_000_000), 16)], [Ok(Some(10_000)), over()]);
}

const PICTURES: &str = r#"
asset photo = "photo.png"
fn mem.pictures(n: Int): Int / {Derive} {
  let p = Image.decode(photo);
  List.length(List.map(List.range(0, n), fn(i: Int) => Image.resize(p, 1000, 1000)))
}
"#;

/// Each picture is 4 MB. In a coroutine another thread makes them.
#[tokio::test]
async fn pictures_count_wherever_they_are_made() {
    let l = load_with(&[PICTURES], false, vec![("photo.png".into(), photo())]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let run = |n: i64| {
        let (defs, h) = (defs.clone(), l.ns["mem.pictures"].clone());
        move || {
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: None }).memory_limit(Some(16 << 20));
            rt.call(&h, vec![Value::Int(n)]).map(|v| v.as_int()).map_err(|e| e.code.clone())
        }
    };
    assert_eq!([run(3)(), run(8)()], [Ok(Some(3)), Err("limit".into())]);
    assert_eq!(shadow_runtime::co::run(run(3)).await.unwrap(), Ok(Some(3)));
    assert_eq!(shadow_runtime::co::run(run(8)).await.unwrap(), Err("limit".into()));
}

/// A handler whose `Config.get` answers so many bytes that come from I/O.
struct Fetches(usize);

impl EffectHandler for Fetches {
    fn perform(&self, _op: &str, _args: &[Value]) -> Result<Value, Error> {
        let n = self.0;
        Ok(Value::some(co_await(async move { Value::text("a".repeat(n)) })))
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
            let rt =
                Runtime::new(defs, RuntimeOptions { handler: Arc::new(Fetches(100_000)), granted: None, fuel: Some(1_000_000) }).memory_limit(Some(16 << 20));
            rt.call(&h, vec![Value::Int(n)]).map(|v| v.as_int()).map_err(|e| e.code.clone())
        }
    };
    // 30 MB kept is past 16 MiB, whether the run blocks on it or waits in a coroutine.
    assert_eq!(run(300)(), Err("limit".into()));
    assert_eq!(shadow_runtime::co::run(run(300)).await.unwrap(), Err("limit".into()));
    assert_eq!(shadow_runtime::co::run(run(100)).await.unwrap(), Ok(Some(100)));
}

#[tokio::test]
async fn a_run_may_hold_256_mib_unless_it_says_something_else() {
    let l = load(&[FETCHED]).await;
    let run = |n: i64| {
        let options = RuntimeOptions { handler: Arc::new(Fetches(10_000_000)), granted: None, fuel: None };
        let rt = Runtime::new(FrozenDefs::of(&l.cb), options);
        rt.call(&l.ns["mem.fetched"], vec![Value::Int(n)]).map(|v| v.as_int()).map_err(|e| e.message())
    };
    assert_eq!(run(26), Ok(Some(26)));
    assert_eq!(run(30), Err("evaluation used more memory than its limit of 256 MiB".into()));
}

/// A host that works for all of a server's runs. For each `Config.get` it keeps 1 MB, runs `hoard`
/// (30 MB, in 16 MiB of its own), and answers so many bytes.
struct Host {
    kept: Arc<Mutex<Vec<String>>>,
    hoard: Arc<dyn Fn() -> Result<Value, Error> + Send + Sync>,
    answer: usize,
}

impl EffectHandler for Host {
    fn perform(&self, _op: &str, _args: &[Value]) -> Result<Value, Error> {
        let (kept, hoard, answer) = (self.kept.clone(), self.hoard.clone(), self.answer);
        let text = co_await(memory::apart(async move {
            kept.lock().unwrap().push("k".repeat(1_000_000));
            tokio::task::yield_now().await;
            assert_eq!(hoard().map_err(|e| e.code.clone()).err().as_deref(), Some("limit"));
            "a".repeat(answer)
        }));
        memory::adopt(text.len());
        Ok(Value::some(Value::text(text)))
    }
}

#[tokio::test]
async fn what_a_host_does_for_all_is_not_the_memory_of_the_run_that_waits() {
    let l = load(&[MEMORY, FETCHED]).await;
    let defs: Arc<dyn Defs> = FrozenDefs::of(&l.cb);
    let call = |handler: Arc<dyn EffectHandler>, name: &str, n: i64| {
        let (defs, h) = (defs.clone(), l.ns[name].clone());
        move || {
            Runtime::new(defs.clone(), RuntimeOptions { handler: handler.clone(), granted: None, fuel: None })
                .memory_limit(Some(16 << 20))
                .call(&h, vec![Value::Int(n)])
        }
    };
    let hoard = Arc::new(call(Arc::new(NoEffects), "mem.hoard", 300));
    let run = |answer: usize| {
        let kept = Arc::new(Mutex::new(vec![]));
        let fetched = call(Arc::new(Host { kept: kept.clone(), hoard: hoard.clone(), answer }), "mem.fetched", 20);
        move || (fetched().map(|v| v.as_int()).map_err(|e| e.code.clone()), kept.lock().unwrap().len())
    };
    // The host keeps 20 MB in all, and the run holds the answers alone.
    assert_eq!(shadow_runtime::co::run(run(10)).await.unwrap(), (Ok(Some(20)), 20));
    let (r, asked) = shadow_runtime::co::run(run(1_000_000)).await.unwrap();
    assert_eq!((r, (15..=17).contains(&asked)), (Err("limit".into()), true), "{asked} answers of 1 MB in 16 MiB");
}
