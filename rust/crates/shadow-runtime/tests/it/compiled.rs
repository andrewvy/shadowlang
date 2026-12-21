//! Compiled code (src/compile.rs) against the evaluator: every test and seeded call in
//! rust/corpus/runtime.json must give the same result or error, make the same effect calls in
//! the same order, and leave the same fuel, run either way. Each call is also run again with
//! too little fuel (half of what it took), where both must stop in the same place.
//!
//! COMPILED_ONLY=<name> runs only the entries with that name.

use serde_json::{Value as J, json};
use shadow_codebase::Codebase;
use shadow_runtime::{CodebaseDefs, Defs, Runtime, RuntimeOptions, TestHandler, from_json, to_json};
use shadow_store::DirStore;
use std::path::PathBuf;
use std::sync::Arc;

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

/// One run on a fresh thread, so neither way sees constants the other remembered.
fn run(defs: &Arc<dyn Defs>, h: &str, args: &[J], fuel: i64, compiled: bool) -> J {
    let (defs, h, args) = (defs.clone(), h.to_string(), args.to_vec());
    std::thread::Builder::new().stack_size(64 << 20).spawn(move || run_here(&defs, &h, &args, fuel, compiled)).unwrap().join().unwrap()
}

fn run_here(defs: &Arc<dyn Defs>, h: &str, args: &[J], fuel: i64, compiled: bool) -> J {
    let args: Vec<_> = args.iter().map(|a| from_json(a).unwrap()).collect();
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(fuel) }).compiled(compiled);
    assert_eq!(rt.is_compiled(), compiled);
    let mut got = match rt.call(h, args) {
        Ok(v) => json!({"result": to_json(&v), "fuel_left": rt.fuel_left()}),
        Err(e) => json!({"error": {"code": e.code, "message": e.message()}}),
    };
    got["events"] = J::Array(
        rt.events().iter().map(|e| json!({"op": e.op, "args": e.args.iter().map(to_json).collect::<Vec<_>>(), "result": to_json(&e.result)})).collect(),
    );
    got
}

#[test]
fn compiled_code_matches_the_evaluator() {
    let data: J = serde_json::from_str(&std::fs::read_to_string(corpus().join("runtime.json")).unwrap()).unwrap();
    let ns_hash = data["ns"].as_str().unwrap().to_string();
    let fuel = data["fuel"].as_i64().unwrap();
    let tokio = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let cb = tokio.block_on(async {
        let mut cb = Codebase::new(Arc::new(DirStore::open(corpus().join("edits/store")).unwrap()));
        let ns = cb.get_ns(&ns_hash).await.unwrap();
        cb.load_ns(&ns).await.unwrap();
        cb
    });
    drop(tokio);
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    let only = std::env::var("COMPILED_ONLY").ok();
    let mut cases: Vec<(String, String, Vec<J>, i64)> = Vec::new();
    for t in data["tests"].as_array().unwrap() {
        cases.push((t["name"].as_str().unwrap().into(), t["hash"].as_str().unwrap().into(), vec![], 1_000_000));
    }
    for c in data["calls"].as_array().unwrap() {
        cases.push((c["name"].as_str().unwrap().into(), c["hash"].as_str().unwrap().into(), c["args"].as_array().unwrap().clone(), fuel));
    }
    let (mut n, mut bad, mut short) = (0, Vec::new(), 0);
    for (name, h, args, fuel) in &cases {
        if only.as_deref().is_some_and(|o| o != name) {
            continue;
        }
        n += 1;
        let want = run(&defs, h, args, *fuel, false);
        let got = run(&defs, h, args, *fuel, true);
        if want != got {
            bad.push(format!("{name} {}\n  evaluator {want}\n  compiled  {got}", J::Array(args.clone())));
            continue;
        }
        // Again with too little fuel: both stop at the same step.
        if let Some(left) = want["fuel_left"].as_i64() {
            let used = fuel - left;
            if used > 1 {
                short += 1;
                for f in [used / 2, used - 1] {
                    let want = run(&defs, h, args, f, false);
                    let got = run(&defs, h, args, f, true);
                    if want != got {
                        bad.push(format!("{name} {} with fuel {f}\n  evaluator {want}\n  compiled  {got}", J::Array(args.clone())));
                    }
                }
            }
        }
    }
    for b in bad.iter().take(20) {
        eprintln!("{b}\n");
    }
    assert!(bad.is_empty(), "{} of {n} cases differ between compiled code and the evaluator", bad.len());
    eprintln!("{n} cases match compiled and evaluated ({short} also with too little fuel)");
    assert_eq!(shadow_runtime::compile::unverified(), 0, "the compiler produced code that failed verification");
}
