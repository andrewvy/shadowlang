//! Field paths (`.done`, `.by.name`): checked against the record type, built from names
//! only, usable as getters, and the same under the evaluator and compiled code.

use serde_json::{Value as J, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::{CodebaseDefs, Defs, Runtime, RuntimeOptions, TestHandler, to_json};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SRC: &str = r#"
type Who = { name: Text, age: Int }
type Issue = { title: Text, done: Bool, by: Who, tags: List<Text> }

fn issue(): Issue { Issue { title: "fix", done: false, by: Who { name: "ada", age: 36 }, tags: ["a"] } }

fn getDone(): Bool { Field.get(.done, issue()) }
fn getName(): Text { Field.get(.by.name, issue()) }
fn setDone(): Issue { Field.set(.done, issue(), true) }
fn older(): Issue { Field.update(.by.age, issue(), fn(n) => n + 1) }
fn composed(): Text { Field.get(Field.then(.by, .name), issue()) }
fn names(): List<Text> { let f: Field<Issue, Text> = .by.name; Field.path(f) }
fn titles(xs: List<Issue>): List<Text> { List.map(xs, .title) }
fn piped(): List<Text> { [issue()] |> List.map(.by.name) }
fn held(): Field<Issue, Int> { .by.age }
fn readHeld(): Int { Field.get(held(), issue()) }
fn thenRead(): Text { Field.get(.by, issue()).name }

test pathsWork { getDone() == false && getName() == "ada" && Field.get(.done, setDone()) && readHeld() == 36 }
"#;

async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.to_string())
}

fn run(defs: &Arc<dyn Defs>, h: &str, compiled: bool) -> J {
    let (defs, h) = (defs.clone(), h.to_string());
    std::thread::Builder::new()
        .stack_size(64 << 20)
        .spawn(move || {
            let handler = Arc::new(TestHandler::new(Some(defs.clone())));
            let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(1_000_000) }).compiled(compiled);
            match rt.call(&h, vec![]) {
                Ok(v) => json!({"result": to_json(&v), "fuel_left": rt.fuel_left()}),
                Err(e) => json!({"error": e.message()}),
            }
        })
        .unwrap()
        .join()
        .unwrap()
}

#[tokio::test]
async fn field_paths_check_run_and_print_back() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, SRC).await, Ok(false));
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    // What `view` prints reads back to the same hash.
    for n in ["getName", "older", "titles", "piped", "held", "composed"] {
        let src = cb.view(&ns, n).await.unwrap();
        assert!(!src.contains("Field.get(.title, x)") && !src.contains("fn(x) =>"), "{n} printed as\n{src}");
        assert_eq!(edit(&mut cb, &src).await, Ok(true), "{n} printed as\n{src}");
    }
    cb.load_ns(&ns).await.unwrap();
    let hashes: Vec<(String, String)> = ["getDone", "getName", "setDone", "older", "composed", "names", "piped", "readHeld", "thenRead", "pathsWork"]
        .iter()
        .map(|n| (n.to_string(), ns[*n].clone()))
        .collect();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    let want = json!({
        "getDone": false, "getName": "ada", "names": ["by", "name"], "piped": ["ada"], "readHeld": 36, "thenRead": "ada", "composed": "ada", "pathsWork": true,
    });
    for (n, h) in &hashes {
        let a = run(&defs, h, false);
        let b = run(&defs, h, true);
        assert_eq!(a, b, "{n}: evaluator and compiled code differ");
        if let Some(w) = want.get(n) {
            assert_eq!(&a["result"], w, "{n}");
        }
    }
    let set = run(&defs, &hashes[2].1, false);
    assert_eq!(set["result"]["f"]["done"], json!(true), "{set}");
    let older = run(&defs, &hashes[3].1, false);
    assert_eq!(older["result"]["f"]["by"]["f"]["age"], json!(37), "{older}");
}

#[tokio::test]
async fn a_wrong_path_is_an_error_with_a_suggestion() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, "type Todo = { title: Text, done: Bool }").await, Ok(false));
    let err = edit(&mut cb, "fn f(t: Todo): Bool { Field.get(.dne, t) }").await.unwrap_err();
    assert!(err.contains("has no field `dne`") && err.contains(".done"), "{err}");
    let err = edit(&mut cb, "fn f(t: Todo): Int { Field.get(.done, t) }").await.unwrap_err();
    assert!(err.contains("mismatched") || err.contains("Bool"), "{err}");
    let err = edit(&mut cb, "fn f(t: Todo): Bool { Field.get(.title.x, t) }").await.unwrap_err();
    assert!(err.contains("no fields"), "{err}");
    let err = edit(&mut cb, "fn f(): List<Text> { Field.path(.title) }").await.unwrap_err();
    assert!(err.contains("cannot tell which record"), "{err}");
}

const SHIRTS: &str = r#"
type Size = Small | Medium | Large
impl Order<Size> { fn compare(a: Size, b: Size): Ordering { if a == b { Equal } else { if a == Large { Less } else { Greater } } } }
impl Encode<Size> { fn encode(s: Size): Text { "size" } }
opaque type Code = { raw: Text } for code
fn code(raw: Text): Code { Code { raw: raw } }
type Shirt = { size: Size, was: Option<Size>, cmp: Ordering, name: Text, worn: Option<Int>, photo: Bytes, tags: List<Text>, code: Code, twice: Option<Option<Int>> }
fn cells<r, a: Column>(f: Field<r, a>, xs: List<a>): List<Json> { List.map(xs, fn(x) => Field.cell(f, x)) }
"#;

#[tokio::test]
async fn a_field_says_what_a_table_keeps_in_its_column() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let src = r#"
fn size(): Bool { let f: Field<Shirt, Size> = .size; Field.values(f) == Some([Small, Medium, Large]) }
fn was(): Bool { let f: Field<Shirt, Option<Size>> = .was; Field.values(f) == Some([None, Some(Small), Some(Medium), Some(Large)]) }
fn cmp(): Bool { let f: Field<Shirt, Ordering> = .cmp; Field.values(f) == Some([Less, Equal, Greater]) }
fn name(): Bool { let f: Field<Shirt, Text> = .name; Field.values(f) == None }
fn worn(): Bool { let f: Field<Shirt, Option<Int>> = .worn; Field.values(f) == None }
fn kept(): Text {
  let size: Field<Shirt, Size> = .size;
  let was: Field<Shirt, Option<Size>> = .was;
  let name: Field<Shirt, Text> = .name;
  let worn: Field<Shirt, Option<Int>> = .worn;
  let photo: Field<Shirt, Bytes> = .photo;
  Json.encode(List.fold([cells(size, [Large]), cells(was, [None, Some(Small)]), cells(name, ["x"]), cells(worn, [None, Some(3)]), cells(photo, [Bytes.fromText("hi")])], [], fn(all, x) => List.concat(all, x)))
}
"#;
    assert_eq!(edit(&mut cb, &format!("{SHIRTS}{src}")).await, Ok(false));
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    for compiled in [false, true] {
        for n in ["size", "was", "cmp", "name", "worn"] {
            assert_eq!(run(&defs, &ns[n], compiled)["result"], json!(true), "{n}");
        }
        // Not what the type is written as: a table keeps the constructor.
        assert_eq!(run(&defs, &ns["kept"], compiled)["result"], json!(r#"["Large",null,"Small","x",null,3,"aGk="]"#));
    }
}

#[tokio::test]
async fn a_field_that_has_no_column_of_its_own_is_refused() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, SHIRTS).await, Ok(false));
    for (ty, path) in [("List<Text>", "tags"), ("Code", "code"), ("Option<Option<Int>>", "twice")] {
        let err = edit(&mut cb, &format!("fn f(x: Shirt): Json {{ let f: Field<Shirt, {ty}> = .{path}; Field.cell(f, Field.get(f, x)) }}")).await.unwrap_err();
        for part in [&format!("`{ty}` has no `Column`"), &format!("`Field.cell` needs `Column<{ty}>`"), "keep what a query looks for in a field of its own"] {
            assert!(err.contains(part), "{part} is not in {err}");
        }
    }
    let err = edit(&mut cb, "fn f<r, a: Column>(f: Field<r, Option<a>>): Json { Field.cell(f, None) }").await.unwrap_err();
    assert!(err.contains("`Option<a>` has no `Column`") && err.contains("take a `Field<_, a>` instead"), "{err}");
    let err = edit(&mut cb, "impl Column<Code> {}").await.unwrap_err();
    assert!(err.contains("`Column` takes no impl"), "{err}");
}
