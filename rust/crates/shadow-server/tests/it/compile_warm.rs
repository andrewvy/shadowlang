//! Compiling when a version loads (docs/compiling.md, K4): every loaded definition gets compiled
//! code before the first request, and running it afterwards gives the same answer.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::TestHandler;
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value, show_value};
use shadow_server::defs::ServerDefs;
use shadow_store::MemoryStore;
use std::sync::Arc;

#[tokio::test]
async fn loaded_definitions_are_compiled_before_requests() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let src = r#"
fn sq(n: Int): Int { n * n }

fn sumSq(n: Int, acc: Int): Int {
  if n == 0 { acc } else { sumSq(n - 1, acc + sq(n)) }
}

type Shape = Circle(Int) | Square(Int)

fn area(s: Shape): Int {
  match s { Circle(r) => 3 * sq(r), Square(w) => sq(w) }
}
"#;
    cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:test".into(), intent: "warm".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    let defs = ServerDefs::new(cb);
    let t = std::time::Instant::now();
    let n = defs.compile_loaded();
    eprintln!("compiled {n} definitions in {:?}", t.elapsed());
    assert!(n >= 3, "sq, sumSq and area are compiled ({n})");
    // Compiling again finds them all already compiled.
    assert_eq!(defs.compile_loaded(), n);

    let rt = Runtime::new(Arc::new(defs) as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(10_000_000) })
        .compiled(true);
    let r = rt.call(&ns["sumSq"], vec![Value::Int(1000), Value::Int(0)]).unwrap();
    assert_eq!(show_value(&r), "333833500");
    assert_eq!(rt.max_depth(), 2, "sumSq's self call is a tail call; only sq adds a frame");
}
