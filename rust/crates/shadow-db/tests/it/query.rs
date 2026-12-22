//! Typed queries: the `db` library (libs/db/db.shd, pure Shadowlang) builds plans, the
//! runtime checks them, and a table's store answers them. The conformance suite: every
//! query, on bundled SQLite and on tables kept in an object store, must give exactly what
//! `db.eval` (the library's own Shadowlang meaning of the query) gives over the same rows.

use crate::common;
use shadow_codebase::{Codebase, EditRequest, NsMap};

use common::DRIVERS;
use shadow_db::SqlTables;
use shadow_db::driver::open_database;
use shadow_runtime::eval::{EffectHandler, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{CodebaseDefs, TestHandler};
use shadow_runtime::tables::block_on;
use shadow_runtime::value::{Value, to_json};
use shadow_store::MemoryStore;
use std::collections::HashSet;
use std::sync::Arc;

fn library() -> String {
    std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../libs/db/db.shd")).unwrap()
}

const APP: &str = r#"
type Todo = { title: Text, done: Bool, due: Option<Int>, prio: Int, tag: Text }
table todos: Table<Text, Todo>

fn todo(title: Text, done: Bool, due: Option<Int>, prio: Int, tag: Text): Todo { Todo { title, done, due, prio, tag } }

// Awkward values: empty text, accents, a character above U+FFFF and one just below it
// (they order differently by code point than by UTF-16), the largest and smallest Int,
// None, and equal sort keys.
fn seed(): Unit / {Db} {
  Table.put(todos, "a", todo("Abc", false, Some(3), 1, "a"));
  Table.put(todos, "b", todo("abc", true, None, 1, "é"));
  Table.put(todos, "c", todo("", false, Some(5), -9223372036854775808, ""));
  Table.put(todos, "d", todo("😀 smile", false, Some(5), 9223372036854775807, "a"));
  Table.put(todos, "e", todo("！wide", true, None, 2, "b"));
  Table.put(todos, "f", todo("éclair", false, Some(1), 2, "é"));
  Table.put(todos, "g", todo("Ab", true, Some(9), 0, "c"));
  Table.put(todos, "h", todo("x%_y", false, None, 1, "a"))
}

fn base(): List<TableRow<Text, Todo>> / {Db} { db.rows(db.from(todos)) }
"#;

/// The queries the suite runs, as Shadowlang expressions over `db.from(todos)`.
const QUERIES: &[&str] = &[
    "db.from(todos)",
    "db.from(todos) |> db.where(db.eq(.done, false))",
    "db.from(todos) |> db.where(db.ne(.done, false))",
    "db.from(todos) |> db.where(db.lt(.due, Some(5)))",
    "db.from(todos) |> db.where(db.le(.due, Some(5)))",
    "db.from(todos) |> db.where(db.gt(.due, Some(3)))",
    "db.from(todos) |> db.where(db.ge(.due, Some(5)))",
    "db.from(todos) |> db.where(db.eq(.due, None))",
    "db.from(todos) |> db.where(db.ne(.due, None))",
    "db.from(todos) |> db.where(db.lt(.due, None))",
    "db.from(todos) |> db.where(db.ge(.due, None))",
    "db.from(todos) |> db.where(db.not(db.lt(.due, Some(5))))",
    "db.from(todos) |> db.where(db.not(db.eq(.due, Some(5))))",
    "db.from(todos) |> db.where(db.gt(.prio, 0)) |> db.orderBy(db.desc(.prio))",
    "db.from(todos) |> db.where(db.lt(.prio, -9223372036854775807))",
    "db.from(todos) |> db.where(db.gt(.prio, 9223372036854775806))",
    "db.from(todos) |> db.where(db.isIn(.tag, [\"a\", \"é\", \"\"]))",
    "db.from(todos) |> db.where(db.isIn(.tag, []))",
    "db.from(todos) |> db.where(db.isIn(.due, [None, Some(3)]))",
    "db.from(todos) |> db.where(db.contains(.title, \"\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"b\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"%\"))",
    "db.from(todos) |> db.where(db.contains(.title, \"_\"))",
    "db.from(todos) |> db.where(db.startsWith(.title, \"Ab\"))",
    "db.from(todos) |> db.where(db.startsWith(.title, \"é\"))",
    "db.from(todos) |> db.where(db.not(db.contains(.title, \"b\")))",
    "db.from(todos) |> db.where(db.or(db.eq(.done, true), db.contains(.title, \"😀\")))",
    "db.from(todos) |> db.where(db.and(db.eq(.done, false), db.lt(.due, Some(5))))",
    "db.from(todos) |> db.where(db.eq(.done, false)) |> db.where(db.ne(.tag, \"a\"))",
    "db.from(todos) |> db.orderBy(db.asc(.title))",
    "db.from(todos) |> db.orderBy(db.desc(.title))",
    "db.from(todos) |> db.orderBy(db.asc(.due))",
    "db.from(todos) |> db.orderBy(db.desc(.due))",
    "db.from(todos) |> db.orderBy(db.asc(.done)) |> db.orderBy(db.desc(.prio))",
    "db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.prio)) |> db.limit(3) |> db.offset(1)",
    "db.from(todos) |> db.orderBy(db.asc(.tag)) |> db.offset(2)",
    "db.from(todos) |> db.limit(0)",
    // No text in a table has a NUL character, and it comes before every other one.
    "db.from(todos) |> db.where(db.eq(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.ne(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.lt(.title, \"Ab\\u{0}c\"))",
    "db.from(todos) |> db.where(db.le(.title, \"Ab\\u{0}\"))",
    "db.from(todos) |> db.where(db.gt(.title, \"Ab\\u{0}c\"))",
    "db.from(todos) |> db.where(db.not(db.ge(.title, \"Ab\\u{0}\")))",
    "db.from(todos) |> db.where(db.isIn(.title, [\"Ab\\u{0}\", \"Abc\", \"\\u{0}\"]))",
    "db.from(todos) |> db.where(db.contains(.title, \"\\u{0}\"))",
    "db.from(todos) |> db.where(db.not(db.startsWith(.title, \"Ab\\u{0}\")))",
    "db.from(todos) |> db.where(db.eq(.done, false)) |> db.orderBy(db.asc(.prio)) |> db.limit(2)",
];

fn source() -> String {
    let mut s = format!("{}\n{APP}\n", library());
    for (i, q) in QUERIES.iter().enumerate() {
        s.push_str(&format!(
            "fn q{i}(): db.Query<Text, Todo> {{ {q} }}\nfn run{i}(): List<TableRow<Text, Todo>> / {{Db}} {{ db.rows(q{i}()) }}\nfn eval{i}(): List<TableRow<Text, Todo>> / {{Db}} {{ db.eval(q{i}(), base()) }}\nfn count{i}(): Int / {{Db}} {{ db.count(q{i}()) }}\nfn evalCount{i}(): Int / {{Db}} {{ List.length(db.eval(db.offset(q{i}(), 0), base())) }}\n"
        ));
    }
    // Paging: pages of two, in two orders, put together, are the whole query.
    s.push_str(
        r#"
fn pages(q: db.Query<Text, Todo>, after: Option<db.Cursor>, fuel: Int): List<Todo> / {Db} {
  let p = db.page(q, 2, after);
  match p.next {
    Some(c) => if fuel > 0 {
      // Through the cursor's text, as a client would hand it back.
      let Some(again) = db.cursorFrom(db.cursorText(c)) else { [] };
      List.concat(p.rows, pages(q, Some(again), fuel - 1))
    } else { p.rows },
    None => p.rows,
  }
}
fn paged0(): List<Todo> / {Db} { pages(db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.title)), None, 20) }
fn whole0(): List<Todo> / {Db} { db.all(db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.title))) }
fn paged1(): List<Todo> / {Db} { pages(db.from(todos) |> db.where(db.ne(.tag, "c")) |> db.orderBy(db.desc(.prio)), None, 20) }
fn whole1(): List<Todo> / {Db} { db.all(db.from(todos) |> db.where(db.ne(.tag, "c")) |> db.orderBy(db.desc(.prio))) }
fn firstOpen(): Option<Todo> / {Db} { db.first(db.from(todos) |> db.where(db.eq(.done, false)) |> db.orderBy(db.asc(.title))) }
"#,
    );
    s
}

fn codebase() -> (Arc<CodebaseDefs>, NsMap) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    block_on(cb.init()).unwrap();
    let req = EditRequest { source: Some(source()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    if let Err(e) = block_on(cb.edit("main", &req)) {
        panic!("{e}");
    }
    let h = block_on(cb.ns_hash_of("main")).unwrap();
    let ns = block_on(cb.get_ns(&h)).unwrap();
    (CodebaseDefs::new(cb), ns)
}

fn call(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, name: &str) -> serde_json::Value {
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: Some(HashSet::from(["Db".to_string()])), fuel: Some(50_000_000) });
    match rt.call(&ns[name], vec![]) {
        Ok(v) => to_json(&v),
        Err(e) => panic!("{name}: {}", e.message()),
    }
}

fn conformance(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, what: &str) {
    call(defs, handler.clone(), ns, "seed");
    let mut bad = vec![];
    for (i, q) in QUERIES.iter().enumerate() {
        let got = call(defs, handler.clone(), ns, &format!("run{i}"));
        let want = call(defs, handler.clone(), ns, &format!("eval{i}"));
        if got != want {
            bad.push(format!("{q}\n  {what}: {}\n  db.eval: {}", keys(&got), keys(&want)));
        }
        let n = call(defs, handler.clone(), ns, &format!("count{i}"));
        let qn = QUERIES[i];
        // count ignores limit and offset; the reference with offset 0 and no limit is only comparable without a limit.
        if !qn.contains("db.limit") {
            let want_n = call(defs, handler.clone(), ns, &format!("evalCount{i}"));
            if n != want_n {
                bad.push(format!("count of {q}: {what} {n}, db.eval {want_n}"));
            }
        }
    }
    // A few answers spelled out, so a reference that is wrong in the same way as a driver still fails.
    for (q, want) in [
        ("db.from(todos) |> db.orderBy(db.asc(.title))", "[c, g, a, b, h, f, e, d]"),
        ("db.from(todos) |> db.where(db.lt(.due, Some(5)))", "[a, b, e, f, h]"),
        ("db.from(todos) |> db.orderBy(db.desc(.due))", "[g, c, d, a, f, b, e, h]"),
        ("db.from(todos) |> db.where(db.startsWith(.title, \"Ab\"))", "[a, g]"),
        ("db.from(todos) |> db.where(db.contains(.title, \"%\"))", "[h]"),
        ("db.from(todos) |> db.orderBy(db.asc(.due)) |> db.orderBy(db.desc(.prio)) |> db.limit(3) |> db.offset(1)", "[b, h, f]"),
    ] {
        let i = QUERIES.iter().position(|x| *x == q).unwrap();
        let got = keys(&call(defs, handler.clone(), ns, &format!("run{i}")));
        assert_eq!(got, want, "{what}: {q}");
    }
    for p in ["0", "1"] {
        let paged = call(defs, handler.clone(), ns, &format!("paged{p}"));
        let whole = call(defs, handler.clone(), ns, &format!("whole{p}"));
        if paged != whole {
            bad.push(format!("paging {p}: {what} pages {paged}\n  whole {whole}"));
        }
    }
    let first = call(defs, handler.clone(), ns, "firstOpen");
    assert!(first.to_string().contains("\"\""), "{what}: first open todo by title is the empty title: {first}");
    assert!(bad.is_empty(), "{} of {} queries differ on {what}:\n{}", bad.len(), QUERIES.len(), bad.join("\n"));
}

/// The keys of a list of TableRow records, for readable failures.
fn keys(v: &serde_json::Value) -> String {
    let ks: Vec<String> = v.as_array().map(|a| a.iter().map(|r| r["f"]["key"].as_str().unwrap_or("?").to_string()).collect()).unwrap_or_default();
    format!("[{}]", ks.join(", "))
}

#[test]
fn queries_on_sqlite_match_the_reference() {
    let (defs, ns) = codebase();
    let dir = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}", dir.path().join("app.db").display());
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
    conformance(&defs, tables, &ns, "sqlite");
}

#[test]
fn queries_on_postgres_match_the_reference() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let (defs, ns) = codebase();
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
    conformance(&defs, tables, &ns, "postgres");
}

#[test]
fn queries_on_store_tables_match_the_reference() {
    let (defs, ns) = codebase();
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    conformance(&defs, handler, &ns, "store tables");
}

#[test]
fn a_plan_that_does_not_fit_the_table_is_refused() {
    let (defs, ns) = codebase();
    let handler: Arc<dyn EffectHandler> = Arc::new(TestHandler::new(Some(defs.clone())));
    let table = Value::fn_ref(ns["todos"].clone());
    let plan = |j: serde_json::Value| Value::json(j);
    for (p, why) in [
        (serde_json::json!({"cond": {"op": "eq", "path": ["nope"], "value": 1}}), "no field `nope`"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["prio"], "value": "x"}}), "is not a value of the field"),
        (serde_json::json!({"cond": {"op": "eq", "path": ["prio"], "value": null}}), "is not a value of the field"),
        (serde_json::json!({"cond": {"op": "contains", "path": ["due"], "value": "1"}}), "reads a Text field"),
        (serde_json::json!({"limit": 10001}), "at most 10000"),
        (serde_json::json!({"sql": "DROP TABLE todos"}), "unknown part `sql`"),
    ] {
        let err = handler.perform("Table.query", &[table.clone(), plan(p.clone())]).unwrap_err();
        assert!(err.message().contains(why), "{p}: {}", err.message());
    }
}
