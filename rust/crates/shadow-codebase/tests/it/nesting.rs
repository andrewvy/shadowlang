//! Code that nests as deep as the parser takes is stored, reads back in a new process, and prints
//! to source that hashes the same: a definition that saves but no longer loads takes its branch with it.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::nested;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

const NAMES: &str = r#"
type Tree = Leaf | Node(Tree)
type Row = { row: Option<Row>, n: Int }
effect Ask { fn ask(): Int }

fn keep(x: Int): Int { x }
fn drop(x: Int): Unit { () }
"#;

/// `open` n times, `middle`, `close` n times.
fn around(n: usize, open: &str, middle: &str, close: &str) -> String {
    format!("{}{middle}{}", open.repeat(n), close.repeat(n))
}

fn numbered(n: usize, name: &str, between: &str) -> String {
    (0..n).map(|i| format!("{name}{i}")).collect::<Vec<_>>().join(between)
}

/// A shape of code, how many deep it may go (some take two levels each), and a program of that many.
type Shape = (&'static str, usize, fn(usize) -> String);

const SHAPES: [Shape; 22] = [
    ("operators", 1980, |n| format!("fn f(x: Int): Int {{ {} }}", vec!["x"; n].join(" + "))),
    ("text joined", 1980, |n| format!("fn f(): Text {{ {} }}", vec!["\"a\""; n].join(" ++ "))),
    ("parts of a text", 980, |n| format!("fn f(x: Int): Text {{ \"{}\" }}", "a${x}".repeat(n))),
    ("pipes", 1980, |n| format!("fn f(x: Int): Int {{ x{} }}", " |> keep()".repeat(n))),
    ("statements", 1980, |n| format!("fn f(x: Int): Int {{ {} x }}", "drop(x); ".repeat(n))),
    ("lets", 1980, |n| format!("fn f(x: Int): Int {{ {} x }}", "let x = x; ".repeat(n))),
    ("fields taken apart", 980, |n| {
        format!("type Wide = {{ {}: Int }}\nfn f(w: Wide): Int {{ let {{ {} }} = w; a0 }}", numbered(n, "a", ": Int, "), numbered(n, "a", ", "))
    }),
    ("calls", 1980, |n| format!("fn f(x: Int): Int {{ {} }}", around(n, "keep(", "x", ")"))),
    ("parentheses", 1980, |n| format!("fn f(x: Int): Int {{ {} }}", around(n, "(", "x", ")"))),
    ("blocks", 1980, |n| format!("fn f(x: Int): Int {{ {} }}", around(n, "{ ", "x", " }"))),
    ("lists", 980, |n| format!("fn f(x: Int): Int {{ let l = {}; x }}", around(n, "[", "x", "]"))),
    ("records", 980, |n| format!("fn f(): Row {{ {} }}", around(n, "Row { n: 1, row: Some(", "Row { n: 1, row: None }", ") }"))),
    ("not", 1980, |n| format!("fn f(x: Bool): Bool {{ {} }}", around(n, "!", "x", ""))),
    ("functions", 200, |n| format!("fn f(x: Int): Int {{ let g = {}; x }}", around(n, "fn() => ", "x", ""))),
    ("else if", 1980, |n| format!("fn f(x: Int): Int {{ {} {{ x }} }}", "if x == 1 { x } else ".repeat(n))),
    ("conditions", 1980, |n| format!("fn f(x: Bool): Bool {{ {} }}", around(n, "if ", "x", " { x } else { x }"))),
    ("matches", 1980, |n| format!("fn f(x: Int): Int {{ {} }}", around(n, "match x { 1 => x, _ => ", "x", " }"))),
    ("handlers", 980, |n| format!("fn f(): Int {{ {} }}", around(n, "handle ", "Ask.ask()", " with Ask { ask() => resume(1) }"))),
    ("texts in texts", 1980, |n| format!("fn f(x: Int): Text {{ {} }}", around(n, "\"${", "x", "}\""))),
    ("elements", 980, |n| format!("fn f(): Html {{ {} }}", around(n, "<b>", "", "</b>"))),
    ("fragments", 980, |n| format!("fn f(): Html {{ {} }}", around(n, "<>", "", "</>"))),
    ("patterns", 1980, |n| format!("fn f(t: Tree): Int {{ match t {{ {} => 1, _ => 2 }} }}", around(n, "Node(", "Leaf", ")"))),
];

/// Whether the edit changed nothing.
async fn edit(cb: &mut Codebase, src: &str) -> Result<bool, String> {
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map(|r| r.noop).map_err(|e| e.to_string())
}

/// A codebase on `store` as the next command finds it, with nothing in memory, and `f` as it prints.
async fn view_f(store: &Arc<dyn ObjectStore>) -> Result<(Codebase, String), String> {
    let mut cb = Codebase::new(store.clone());
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let printed = cb.view(&ns, "f").await.map_err(|e| e.to_string())?;
    Ok((cb, printed))
}

fn with_names(f: impl AsyncFnOnce(Codebase, Arc<dyn ObjectStore>)) {
    let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        edit(&mut cb, NAMES).await.unwrap();
        f(cb, store).await
    });
}

fn reads_back(&(shape, n, code): &Shape) {
    with_names(async |mut cb, store| {
        assert_eq!(edit(&mut cb, &code(n)).await, Ok(false), "{shape}, {n} deep");
        let (mut cb, printed) = view_f(&store).await.unwrap_or_else(|e| panic!("{shape}, {n} deep: {e}"));
        assert_eq!(edit(&mut cb, &printed).await, Ok(true), "{shape}, {n} deep, as it prints");
    });
}

#[test]
fn code_of_every_shape_reads_back() {
    let next = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let work = || {
                while let Some(s) = SHAPES.get(next.fetch_add(1, Ordering::Relaxed)) {
                    reads_back(s);
                }
            };
            std::thread::Builder::new().stack_size(nested::STACK).spawn_scoped(scope, work).unwrap();
        }
    });
}

/// `g` is stored with the type of what it is called with, which nests 1900 levels more with each `wrap`.
#[test]
fn code_that_could_not_be_read_back_is_refused() {
    let wrap = format!("fn wrap<a>(x: a): {} {{ wrap(x) }}", around(1900, "List<", "a", ">"));
    let calls = |n| format!("{wrap}\nfn f(x: Int): Int {{ let g = fn(y) => 1; g({}) }}", around(n, "wrap(", "x", ")"));
    let check = || {
        with_names(async |mut cb, store| {
            assert_eq!(edit(&mut cb, &calls(4)).await, Ok(false));
            let (mut cb, printed) = view_f(&store).await.unwrap();
            let e = edit(&mut cb, &calls(5)).await.unwrap_err();
            assert_eq!(e, "`f` nests 9508 levels deep as it is stored, and at most 8160 can be read back");
            assert_eq!(view_f(&store).await.unwrap().1, printed, "what was there before is still there");
        })
    };
    std::thread::scope(|s| std::thread::Builder::new().stack_size(nested::STACK).spawn_scoped(s, check).unwrap().join().unwrap());
}
