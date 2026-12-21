//! `${...}` in text runs as the `++` chain it stands for, through Text.of and ToText, and
//! `x |> f(a)` runs as `f(x, a)`. Lambdas without parameter types, `let ... else`, `let { .. }`,
//! raw text and short record fields run as the code they stand for.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SRC: &str = r#"
type Money = { cents: Int }

impl ToText<Money> {
  fn toText(m: Money): Text { "$" ++ Int.toText(m.cents / 100) }
}

fn it.greet(name: Text, n: Int): Text { "Hi ${name}, ${n} left: ${n > 1}" }
fn it.price(c: Int): Text { let m = Money { cents: c }; "costs ${m}, not \${m}" }
fn it.nested(xs: List<Int>): Text { "${"n=${List.length(xs)}"}!" }
fn it.negative(): Text { "${0 - 42}" }
fn it.unicode(w: Text): Text { "«${w}» 🙂" }
fn it.double(n: Int): Int { n * 2 }
fn it.add(a: Int, b: Int): Int { a + b }
fn it.piped(xs: List<Int>): Text { xs |> List.map(it.double) |> List.filter(fn(n: Int) => n > 2) |> List.length |> Int.toText }
fn it.loose(a: Int, b: Int): Text { "${a + b |> it.add(1) |> it.double}" }
type it.Person = { name: Text, age: Int }
fn it.ages(ps: List<it.Person>): Int { List.fold(List.map(ps, fn(p) => p.age), 0, fn(a, b) => a + b) }
fn it.ageOf(ps: List<it.Person>, n: Text): Int {
  let Some(p) = List.get(List.filter(ps, fn(q) => q.name == n), 0) else { 0 - 1 };
  let { name, age: years } = p;
  years * 100 + Text.length(name)
}
fn it.json(): Text {
  """
  {"a": "${1}"}
  """
}
fn it.person(name: Text, age: Int): it.Person { it.Person { name, age } }
fn it.tried(t: Text): Text { match t |> Text.toInt { Some(n) => "${n |> it.add(1)}", None => "no" } }
"#;

#[tokio::test(flavor = "multi_thread")]
async fn interpolated_text_runs() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    cb.edit("main", &EditRequest { source: Some(SRC.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    let defs = FrozenDefs::of(&cb);
    let rt = Runtime::new(defs as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(1_000_000) });
    let call = |name: &str, args: Vec<Value>| rt.call(&ns[name], args).map_err(|e| e.text.clone()).unwrap().as_str().map(str::to_string);
    assert_eq!(call("it.greet", vec![Value::text("Ada"), Value::Int(3)]), Some("Hi Ada, 3 left: true".to_string()));
    assert_eq!(call("it.greet", vec![Value::text(""), Value::Int(1)]), Some("Hi , 1 left: false".to_string()));
    assert_eq!(call("it.price", vec![Value::Int(250)]), Some("costs $2, not ${m}".to_string()));
    assert_eq!(call("it.nested", vec![Value::list(vec![Value::Int(1), Value::Int(2)])]), Some("n=2!".to_string()));
    assert_eq!(call("it.negative", vec![]), Some("-42".to_string()));
    assert_eq!(call("it.piped", vec![Value::list(vec![Value::Int(1), Value::Int(2), Value::Int(3)])]), Some("2".to_string()));
    assert_eq!(call("it.loose", vec![Value::Int(1), Value::Int(2)]), Some("8".to_string()));
    assert_eq!(call("it.tried", vec![Value::text("4")]), Some("5".to_string()));
    assert_eq!(call("it.tried", vec![Value::text("x")]), Some("no".to_string()));
    let people = || {
        Value::list(vec![
            rt.call(&ns["it.person"], vec![Value::text("ab"), Value::Int(3)]).unwrap(),
            rt.call(&ns["it.person"], vec![Value::text("c"), Value::Int(4)]).unwrap(),
        ])
    };
    assert_eq!(rt.call(&ns["it.ages"], vec![people()]).unwrap().as_int(), Some(7));
    assert_eq!(rt.call(&ns["it.ageOf"], vec![people(), Value::text("ab")]).unwrap().as_int(), Some(302));
    assert_eq!(rt.call(&ns["it.ageOf"], vec![people(), Value::text("zz")]).unwrap().as_int(), Some(-1));
    assert_eq!(call("it.json", vec![]), Some("{\"a\": \"${1}\"}".to_string()));
    assert_eq!(call("it.unicode", vec![Value::text("héllo")]), Some("«héllo» 🙂".to_string()));
}
