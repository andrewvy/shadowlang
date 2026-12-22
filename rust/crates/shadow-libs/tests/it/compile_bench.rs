//! Compiled code against the evaluator on bench/compile.shd: both must give the same answer
//! and take the same fuel; with `--ignored --nocapture` it also prints how long each takes.
//!
//! cargo test --release -p shadow-libs --test compile_bench -- --ignored --nocapture

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::memory::Counting;
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value, show_value};
use std::sync::Arc;
use std::time::Instant;

// The `shadow` binary runs on mimalloc, so the timings here do too (except under
// AddressSanitizer, built with `--cfg shadow_asan`, which needs the system allocator). It
// counts what each thread holds, as `shadow` does, for the memory limit tests (limits.rs).
#[cfg(not(shadow_asan))]
#[global_allocator]
static ALLOC: Counting<mimalloc::MiMalloc> = Counting(mimalloc::MiMalloc);
#[cfg(shadow_asan)]
#[global_allocator]
static ALLOC: Counting<std::alloc::System> = Counting(std::alloc::System);

async fn load() -> (Arc<FrozenDefs>, shadow_codebase::NsMap) {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../bench/compile.shd");
    let src = std::fs::read_to_string(path).unwrap();
    let mut cb = Codebase::new(Arc::new(shadow_store::MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    cb.edit("main", &EditRequest { source: Some(src), author: "agent:test".into(), intent: "bench".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    (FrozenDefs::of(&cb), ns)
}

/// (answer, fuel used, seconds) of one run.
fn run(defs: &Arc<FrozenDefs>, h: &str, args: &[Value], compiled: bool) -> (String, i64, f64) {
    const FUEL: i64 = 1_000_000_000;
    let rt = Runtime::new(defs.clone() as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(FUEL) })
        .compiled(compiled);
    let t = Instant::now();
    let r = rt.call(h, args.to_vec());
    let secs = t.elapsed().as_secs_f64();
    (r.map(|v| show_value(&v)).unwrap_or_else(|e| e.code.clone()), FUEL - rt.fuel_left(), secs)
}

fn cases(full: bool) -> Vec<(&'static str, Vec<Value>)> {
    let k = if full { 1 } else { 10 };
    vec![
        ("fib", vec![Value::Int(if full { 24 } else { 15 })]),
        ("sumTo", vec![Value::Int(200_000 / k), Value::Int(0)]),
        ("shapes", vec![Value::Int(100_000 / k)]),
        ("records", vec![Value::Int(100_000 / k)]),
        ("page", vec![Value::Int(100_000 / k)]),
        ("counted", vec![Value::Int(100_000 / k)]),
    ]
}

fn on_big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new().stack_size(512 << 20).spawn(f).unwrap().join().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn compiled_and_evaluated_agree_on_the_bench_programs() {
    let (defs, ns) = load().await;
    on_big_stack(move || {
        for (name, args) in cases(false) {
            let h = &ns[name];
            let (a, fa, _) = run(&defs, h, &args, false);
            let (b, fb, _) = run(&defs, h, &args, true);
            assert_eq!((name, &a, fa), (name, &b, fb), "compiled and evaluated differ");
        }
        let some = |v| Value::ctor("Some", vec![v]);
        let none = Value::ctor("None", vec![]);
        for (name, args, want) in [("aborted", vec![Value::Int(21)], "42"), ("early", vec![some(Value::Int(5))], "Some(6)"), ("early", vec![none], "None")] {
            let h = &ns[name];
            let (a, fa, _) = run(&defs, h, &args, false);
            let (b, fb, _) = run(&defs, h, &args, true);
            assert_eq!((name, &a, fa), (name, &b, fb), "compiled and evaluated differ");
            assert_eq!(a, want, "{name}");
        }
        assert_eq!(shadow_runtime::compile::unverified(), 0, "the compiler produced code that failed verification");
    });
}

/// Tail calls reuse their frame: ten million of them run at a call depth of one, through a direct
/// call, mutual recursion via a match arm and `&&`, and a closure passed along.
#[tokio::test(flavor = "multi_thread")]
async fn tail_calls_run_in_constant_depth() {
    let (defs, ns) = load().await;
    let rt = |fuel| {
        Runtime::new(defs.clone() as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(fuel) })
            .compiled(true)
    };
    let n = 10_000_000i64;
    let r = rt(1_000_000_000);
    assert_eq!(show_value(&r.call(&ns["sumTo"], vec![Value::Int(n), Value::Int(0)]).unwrap()), (n * (n + 1) / 2).to_string());
    assert_eq!(r.max_depth(), 1, "sumTo's self call is a tail call");
    let r = rt(1_000_000_000);
    assert_eq!(show_value(&r.call(&ns["even"], vec![Value::Int(n + 1)]).unwrap()), "false");
    assert_eq!(r.max_depth(), 1, "even and odd call each other in tail position");
    let r = rt(1_000_000_000);
    assert_eq!(show_value(&r.call(&ns["countDown"], vec![Value::Int(n)]).unwrap()), "0");
    assert!(r.max_depth() <= 2, "loop's self call is a tail call; only the step closure adds a frame");
}

/// Calls that aren't tail calls stop at the fixed depth limit with the same error on every machine,
/// also inside a server's coroutine, whose stack must hold that many frames. (The evaluator runs
/// out of coroutine stack between 5,000 and 10,000 of these.)
/// Release builds only: debug builds' Rust frames are several times larger, so 20,000 calls
/// don't fit a coroutine's stack there and the stack guard stops them first.
#[tokio::test]
#[cfg_attr(debug_assertions, ignore)]
async fn deep_calls_stop_at_the_fixed_limit() {
    let (defs, ns) = load().await;
    let max = shadow_runtime::compile::MAX_CALL_DEPTH as i64;
    for (n, want) in [(max - 10, (max - 10).to_string()), (max + 10, "runtime".to_string())] {
        let (defs, h) = (defs.clone(), ns["count"].clone());
        let got = shadow_runtime::co::run(move || {
            let rt =
                Runtime::new(defs as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(1_000_000_000) })
                    .compiled(true);
            rt.call(&h, vec![Value::Int(n)]).map(|v| show_value(&v)).unwrap_or_else(|e| e.code.clone())
        })
        .await
        .unwrap();
        assert_eq!(got, want, "count({n})");
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn compile_bench() {
    let (defs, ns) = load().await;
    on_big_stack(move || {
        println!("program\tevaluator ms\tcompiled ms\tspeedup\tsteps");
        for (name, args) in cases(true) {
            let h = &ns[name];
            let best = |compiled: bool| (0..5).map(|_| run(&defs, h, &args, compiled)).min_by(|x, y| x.2.total_cmp(&y.2)).unwrap();
            let (a, fa, ta) = best(false);
            let (b, fb, tb) = best(true);
            assert_eq!((&a, fa), (&b, fb), "{name}: compiled and evaluated differ");
            println!("{name}\t{:.1}\t{:.1}\t{:.1}x\t{fa}", ta * 1e3, tb * 1e3, ta / tb);
        }
    });
}

/// One bench program, compiled only, for profiling: `BENCH=fib cargo test ... one_program -- --ignored`.
#[tokio::test(flavor = "multi_thread")]
#[ignore]
async fn one_program() {
    let (defs, ns) = load().await;
    let name = std::env::var("BENCH").unwrap_or_else(|_| "fib".into());
    let args = cases(true).into_iter().find(|(n, _)| *n == name).map(|(_, a)| a).unwrap_or_default();
    if let Ok(d) = defs.get(&ns[name.as_str()])
        && let Some(c) = shadow_runtime::compile::compile_def(&ns[name.as_str()], &d)
    {
        println!("{}", c.dump());
    }
    on_big_stack(move || {
        let (a, f, t) = run(&defs, &ns[name.as_str()], &args, true);
        println!("{name}: {a} in {:.1} ms, {f} steps", t * 1e3);
    });
}
