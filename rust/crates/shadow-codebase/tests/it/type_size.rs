//! A value that goes into another one twice doubles its type, so types can grow far beyond the code
//! that they come from. The checker stops at a limit that follows the size of the code.

use shadow_codebase::{Codebase, EditRequest};
use shadow_store::MemoryStore;
use std::sync::Arc;

/// Save `src` in a new codebase: the error if it is refused, as JSON.
async fn save(src: &str) -> Result<(), String> {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|_| ()).map_err(|e| e.to_json().to_string())
}

/// A pair of a pair with itself, and so on, and then `last`, where `$` is the outermost pair.
fn doubled(times: usize, last: &str) -> String {
    let lets: String = (1..=times).map(|i| format!("  let x{i} = Pair(x{0}, x{0});\n", i - 1)).collect();
    format!("type Pair<a, b> = Pair(a, b)\nfn f(x0: Int): Bool {{\n{lets}  {}\n}}", last.replace('$', &format!("x{times}")))
}

#[tokio::test]
async fn types_that_outgrow_their_code_are_refused() {
    for last in ["true", "match $ { Pair(_, _) => true }", "[$] == []", "Json.encode(Json.from($)) == \"\""] {
        save(&doubled(6, last)).await.unwrap_or_else(|e| panic!("{last}: {e}"));
        let e = save(&doubled(60, last)).await.unwrap_err();
        assert!(e.contains("S0315") && e.contains("the types in `f` are too large"), "{last}: {e}");
    }
}

#[tokio::test]
async fn types_with_names_do_not_grow() {
    let types: String = (1..=60).map(|i| format!("type T{i} = {{ left: T{0}, right: T{0} }}\n", i - 1)).collect();
    save(&format!("type T0 = {{ n: Int }}\n{types}fn same(a: T60, b: T60): Bool {{ a == b }}\nfn out(a: T60): Json {{ Json.from(a) }}")).await.unwrap();
}

#[tokio::test]
async fn long_code_with_small_types_passes() {
    let pairs = |n: usize| "Pair(1, [Some(\"a\")]), ".repeat(n);
    save(&format!("type Pair<a, b> = Pair(a, b)\nfn f(): Bool {{ [{}] == [] }}", pairs(10_000))).await.unwrap();
}
