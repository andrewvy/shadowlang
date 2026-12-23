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
// These say that a query may go by what is inside them, and a `Bar` is around an `Id`.
opaque type Id<a> = Id(Int) for id, Column.Id
fn id<a>(n: Int): Id<a> { Id(n) }
impl<a> Column<Id<a>> {}
opaque type Bar = { id: Id<Text> } for bar, Column.Bar
fn bar(n: Int): Bar { Bar { id: id(n) } }
impl Column<Bar> {}
type Shirt = {
  size: Size, was: Option<Size>, cmp: Ordering, name: Text, worn: Option<Int>, photo: Bytes, tags: List<Text>,
  code: Code, twice: Option<Option<Int>>, id: Id<Shirt>, bar: Option<Bar>
}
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
fn barred(): Bool { let f: Field<Shirt, Option<Bar>> = .bar; Field.values(f) == None }
fn kept(): Text {
  let size: Field<Shirt, Size> = .size;
  let was: Field<Shirt, Option<Size>> = .was;
  let name: Field<Shirt, Text> = .name;
  let worn: Field<Shirt, Option<Int>> = .worn;
  let photo: Field<Shirt, Bytes> = .photo;
  let byId: Field<Shirt, Id<Shirt>> = .id;
  let byBar: Field<Shirt, Option<Bar>> = .bar;
  let of = [
    cells(size, [Large]), cells(was, [None, Some(Small)]), cells(name, ["x"]), cells(worn, [None, Some(3)]), cells(photo, [Bytes.fromText("hi")]),
    cells(byId, [id(7)]), cells(byBar, [None, Some(bar(8))])
  ];
  Json.encode(List.fold(of, [], fn(all, x) => List.concat(all, x)))
}
"#;
    assert_eq!(edit(&mut cb, &format!("{SHIRTS}{src}")).await, Ok(false));
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    for compiled in [false, true] {
        for n in ["size", "was", "cmp", "name", "worn", "barred"] {
            assert_eq!(run(&defs, &ns[n], compiled)["result"], json!(true), "{n}");
        }
        // Not what the type is written as: a table keeps the constructor.
        assert_eq!(run(&defs, &ns["kept"], compiled)["result"], json!(r#"["Large",null,"Small","x",null,3,"aGk=",7,null,8]"#));
    }
}

#[tokio::test]
async fn a_field_that_has_no_column_of_its_own_is_refused() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    assert_eq!(edit(&mut cb, SHIRTS).await, Ok(false));
    for (ty, path, why) in [
        ("List<Text>", "tags", "keep what a query looks for in a field of its own"),
        ("Option<Option<Int>>", "twice", "keep what a query looks for in a field of its own"),
        ("Code", "code", "if they do, say so there: `impl Column<Code> {}`"),
    ] {
        let err = edit(&mut cb, &format!("fn f(x: Shirt): Json {{ let f: Field<Shirt, {ty}> = .{path}; Field.cell(f, Field.get(f, x)) }}")).await.unwrap_err();
        for part in [&format!("`{ty}` has no `Column`"), &format!("`Field.cell` needs `Column<{ty}>`"), why] {
            assert!(err.contains(part), "{part} is not in {err}");
        }
    }
    let err = edit(&mut cb, "fn f<r, a: Column>(f: Field<r, Option<a>>): Json { Field.cell(f, None) }").await.unwrap_err();
    assert!(err.contains("`Option<a>` has no `Column`") && err.contains("take a `Field<_, a>` instead"), "{err}");
}

/// `impl Column<Code> {}` lets queries see what is inside a `Code`, so only its own module writes
/// one, and only where a column can hold that.
#[tokio::test]
async fn an_impl_of_column_is_for_an_opaque_type_around_one_value() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let types = r#"
opaque type Pair = { a: Int, b: Int } for Column.Pair
opaque type Grade = { size: Size } for Column.Grade
opaque type Maybe = Maybe(Option<Int>) for Column.Maybe
opaque type Box<a> = { it: a } for Column.Box
opaque type Many = { all: List<Int> } for Column.Many
"#;
    assert_eq!(edit(&mut cb, &format!("{SHIRTS}{types}")).await, Ok(false));
    for (impl_, why) in [
        ("impl Column<Code> {}", "only `code` may"),
        ("impl byRaw: Column<Bar> {}", "leave the name out: `impl Column<Bar> {}`"),
        ("impl Column<Size> {}", "`Size` already has `Column`"),
        ("impl Column<Int> {}", "`Column` is not for a builtin type"),
        ("impl Column<Option<Bar>> {}", "`Column` is not for a builtin type"),
        ("impl Column<Json> {}", "`Column` is not for a builtin type"),
        ("impl Column<Shirt> {}", "a query can go by a field inside it, as in `.address.city`"),
        ("impl Column<Pair> {}", "isn't around one value that a column can hold"),
        ("impl Column<Grade> {}", "isn't around one value that a column can hold"),
        ("impl Column<Maybe> {}", "isn't around one value that a column can hold"),
        ("impl<a> Column<Box<a>> {}", "isn't around one value that a column can hold"),
        ("impl Column<Many> {}", "isn't around one value that a column can hold"),
        ("impl Column<Bar> { fn eq(a: Bar, b: Bar): Bool { true } }", "eq"),
        ("impl Handler<Shirt> {}", "`Handler` takes no impl"),
    ] {
        let err = edit(&mut cb, impl_).await.unwrap_err();
        assert!(err.contains(why), "{impl_}: {err}");
    }
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    assert_eq!(cb.view(&ns, "Column.Id").await.unwrap(), "impl<a> Column<Id<a>> {}");
}

const ATTRIBUTES: &str = r#"
type Label = { text: Text }
impl FieldAttribute<Label> {}
fn label(text: Text): Label { Label { text: text } }
type Rule<a> = { check: fn(a) -> Bool, says: Text }
impl<a> FieldAttribute<Rule<a>> {}
fn atLeast(n: Int): Rule<Int> { Rule { check: fn(x) => x >= n, says: "at least ${n}" } }
fn oneOf(xs: List<Text>): Rule<Text> { Rule { check: fn(x) => List.contains(xs, x), says: "not one of them" } }

fn labels<r: Attributes, a>(at: Field<r, a>): List<Text> {
  let all: List<Label> = Field.attributes(at);
  List.map(all, .text)
}
fn broken<r: Attributes, a>(at: Field<r, a>, row: r): List<Text> {
  let rules: List<Rule<a>> = Field.attributes(at);
  List.map(List.filter(rules, fn(rule) => !(rule.check)(Field.get(at, row))), .says)
}

type Place = { #[label("Town")] city: Text }
type Page<a> = { #[label("Rows")] rows: Int, one: a, #[label("Next one")] next: a }
type Item = {
  #[label("In stock"), atLeast(1), label("again"), atLeast(5)] count: Int,
  #[oneOf(["a", "b"])] kind: Text,
  from: Place,
  name: Text
}
fn item(): Item { Item { count: 3, kind: "c", from: Place { city: "Oslo" }, name: "x" } }

fn ofCount(): List<Text> { let f: Field<Item, Int> = .count; labels(f) }
fn ofName(): List<Text> { let f: Field<Item, Text> = .name; labels(f) }
fn ofInside(): List<Text> { let f: Field<Item, Text> = .from.city; labels(f) }
fn ofComposed(): List<Text> { let f: Field<Item, Place> = .from; labels(Field.then(f, .city)) }
fn ofGeneric(): List<Text> { let f: Field<Page<Item>, Int> = .rows; let g: Field<Page<Item>, Int> = .next.count; List.concat(labels(f), labels(g)) }
fn nextOf<a: Attributes, b>(at: Field<a, b>): List<Text> { let f: Field<Page<a>, a> = .next; List.concat(labels(f), labels(Field.then(f, at))) }
fn ofParam(): List<Text> { nextOf<Item, Int>(.count) }
fn rules(): List<Text> { let f: Field<Item, Int> = .count; let g: Field<Item, Text> = .kind; List.concat(broken(f, item()), broken(g, item())) }
"#;

#[tokio::test]
async fn attributes_are_read_through_a_field() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    let src = ATTRIBUTES.replace("nextOf<Item, Int>(.count)", "let f: Field<Item, Int> = .count; nextOf(f)");
    assert_eq!(edit(&mut cb, &src).await, Ok(false));
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let wants = [
        ("ofCount", json!(["In stock", "again"])),
        ("ofName", json!([])),
        ("ofInside", json!(["Town"])),
        ("ofComposed", json!(["Town"])),
        ("ofGeneric", json!(["Rows", "In stock", "again"])),
        ("ofParam", json!(["Next one", "In stock", "again"])),
        ("rules", json!(["at least 5", "not one of them"])),
    ];
    let hashes: Vec<String> = wants.iter().map(|(n, _)| ns[*n].clone()).collect();
    let defs: Arc<dyn Defs> = CodebaseDefs::new(cb);
    for ((name, want), h) in wants.iter().zip(&hashes) {
        let (slow, fast) = (run(&defs, h, false), run(&defs, h, true));
        assert_eq!(slow, fast, "{name}");
        assert_eq!(slow["result"], *want, "{name}: {slow}");
    }
}
