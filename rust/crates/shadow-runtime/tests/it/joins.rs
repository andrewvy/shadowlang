//! `++` between lists, and a record with one field written as its name alone.

use serde_json::{Value as J, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::{CodebaseDefs, Defs, Runtime, RuntimeOptions, TestHandler, to_json};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SRC: &str = r#"
type Name = { text: Text }
type Color = Red | Green

fn lists(): List<Int> { [1] ++ [2, 3] ++ [] }
fn unknown(xs: List<Int>): List<Int> { List.fold(xs, [], fn(acc, x) => [x] ++ acc) }
fn generic<a>(xs: List<a>, x: a): List<a> { xs ++ [x] }
fn count(n: Int): List<Int> { if n < 1 { [] } else { count(n - 1) ++ [n] } }
fn texts(a: Text): Text { "<" ++ a ++ ">" }
fn same(): List<Int> { List.concat(List.concat([1], [2, 3]), []) }

fn first(text: Text): Text { Option.withDefault(Option.map(Some(Name { text }), fn(n) => n.text), "") }
fn last(text: Text): Name { Name { text } }
fn compared(text: Text): Bool { if last(text) == Name { text } { true } else { false } }
fn branch(c: Color, text: Text): Text { if c == Red { text } else { "not red" } }

test holds {
  lists() == [1, 2, 3] && unknown([1, 2]) == [2, 1] && generic(["a"], "b") == ["a", "b"] && count(3) == [1, 2, 3]
    && texts("a") == "<a>" && first("a") == "a" && compared("a") && branch(Red, "a") == "a" && branch(Green, "a") == "not red"
}
"#;

async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.to_string())
}

fn run(defs: &Arc<dyn Defs>, h: &str, compiled: bool) -> J {
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(1_000_000) }).compiled(compiled);
    to_json(&rt.call(h, vec![]).unwrap_or_else(|e| panic!("{}", e.message())))
}

#[tokio::test]
async fn lists_join_and_lone_fields_read() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, SRC).await, Ok(false));
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    assert_eq!(ns["lists"], ns["same"]);
    for name in ["lists", "unknown", "generic", "count", "texts", "first", "last", "compared", "branch"] {
        let printed = cb.view(&ns, name).await.unwrap();
        assert_eq!(edit(&mut cb, &printed).await, Ok(true), "{name} printed as\n{printed}");
    }
    let last = cb.view(&ns, "last").await.unwrap();
    assert!(last.contains("Name { text }"), "{last}");

    cb.load_ns(&ns).await.unwrap();
    let holds = ns["holds"].clone();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    for compiled in [false, true] {
        assert_eq!(run(&defs, &holds, compiled), json!(true));
    }
}

#[tokio::test]
async fn a_list_and_a_text_do_not_join() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let e = edit(&mut cb, "fn f(): List<Int> { [1] ++ \"a\" }").await.unwrap_err();
    assert!(e.contains("expected `List<Int>`, found `Text`") && e.contains("joins two lists"), "{e}");
}
