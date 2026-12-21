//! A pure definition that takes nothing is computed once per thread (shadow-runtime's
//! `Runtime::constant`). Later calls must answer the same and take the same fuel, so a run
//! succeeds or runs out of fuel exactly as it would have computing everything.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use std::sync::Arc;

const SOURCE: &str = r#"
fn ct.sq(n: Int): Int { n * n }
fn ct.sum(): Int { ct.sq(1) + ct.sq(2) + ct.sq(3) + std.Int.max(ct.sq(4), 0) }
fn ct.twice(): Int { ct.sum() + ct.sum() }
fn ct.logged(): Int / {Log} { Log.info("x"); 1 }
fn ct.both(): Int / {Log} { ct.logged() + ct.logged() }
"#;

async fn defs() -> (Arc<FrozenDefs>, shadow_codebase::NsMap) {
    let mut cb = Codebase::new(Arc::new(shadow_store::MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    cb.edit("main", &EditRequest { source: Some(SOURCE.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    (FrozenDefs::of(&cb), ns)
}

/// The answer (or error code), the fuel left and the effect calls of one run.
fn run(defs: &Arc<FrozenDefs>, h: &str, fuel: i64) -> (Result<Value, String>, i64, usize) {
    let rt = Runtime::new(defs.clone() as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(fuel) });
    let r = rt.call(h, vec![]).map_err(|e| e.code.clone());
    (r, rt.fuel_left(), rt.events().len())
}

/// The same, on a thread that has computed nothing yet.
fn cold(defs: &Arc<FrozenDefs>, h: &str, fuel: i64) -> (Result<Value, String>, i64, usize) {
    let (defs, h) = (defs.clone(), h.to_string());
    std::thread::spawn(move || run(&defs, &h, fuel)).join().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn constants_take_the_same_fuel_computed_or_remembered() {
    let (defs, ns) = defs().await;
    let twice = ns["ct.twice"].clone();
    let sum = ns["ct.sum"].clone();

    let (first, left, _) = cold(&defs, &twice, 1_000_000);
    assert!(matches!(first, Ok(Value::Int(60))), "{first:?}");
    let used = 1_000_000 - left;
    // This thread computes ct.sum once and remembers it, and ct.twice too.
    for _ in 0..3 {
        let (r, l, _) = run(&defs, &twice, 1_000_000);
        assert!(matches!(r, Ok(Value::Int(60))));
        assert_eq!(l, left, "a remembered constant takes the fuel computing it took");
    }
    // Exactly enough fuel finishes, one step less runs out, whether computed or remembered.
    for (name, r) in [("cold", cold(&defs, &twice, used)), ("warm", run(&defs, &twice, used))] {
        assert!(matches!(r.0, Ok(Value::Int(60))), "{name}: {:?}", r.0);
        assert_eq!(r.1, 0, "{name}");
    }
    for (name, r) in [("cold", cold(&defs, &twice, used - 1)), ("warm", run(&defs, &twice, used - 1))] {
        assert_eq!(r.0.unwrap_err(), "fuel", "{name}");
    }
    // A run that ran out partway remembered nothing wrong.
    let (cold_sum, cold_left, _) = cold(&defs, &sum, 1_000_000);
    let (warm_sum, warm_left, _) = run(&defs, &sum, 1_000_000);
    assert!(matches!((cold_sum, warm_sum), (Ok(Value::Int(30)), Ok(Value::Int(30)))));
    assert_eq!(cold_left, warm_left);

    // A definition with effects is run every time: each call logs.
    let both = ns["ct.both"].clone();
    for _ in 0..2 {
        let (r, _, events) = run(&defs, &both, 1_000_000);
        assert!(matches!(r, Ok(Value::Int(2))));
        assert_eq!(events, 2);
    }
}
