//! The lint `whole_table`: code that loads every row of a table and uses only some.

use crate::manage::{add, edit, fresh, ns, publish, publisher, registry};
use serde_json::Value;
use shadow_codebase::Codebase;
use shadow_lang::lint::LintConfig;
use shadow_libs::*;

const TASKS: &str = "type Task = { list: Text, at: Int, done: Bool }
table tasks: Table<Int, Task>";

/// Code, and what it is told to ask for instead. The library is pinned as `q` here.
const SOME: &[(&str, &str)] = &[
    ("List.filter(Table.rows(tasks), fn(t) => t.done)", "q.from(tasks) |> q.where(..) |> q.all"),
    ("Table.rows(tasks) |> List.filterMap(fn(t: Task) => if t.done { Some(t.at) } else { None })", "q.from(tasks) |> q.where(..) |> q.all"),
    ("List.find(Table.rows(tasks), fn(t) => t.done)", "q.from(tasks) |> q.where(..) |> q.first"),
    ("List.any(Table.rows(tasks), fn(t) => t.done)", "q.from(tasks) |> q.where(..) |> q.count"),
    ("List.length(List.filter(Table.rows(tasks), fn(t) => t.done))", "q.from(tasks) |> q.where(..) |> q.count"),
    ("Table.rows(tasks) |> List.sortBy(fn(t: Task) => t.at) |> List.take(20)", "q.from(tasks) |> q.orderBy(..) |> q.limit(..) |> q.all"),
    (
        "Table.rows(tasks) |> List.filter(fn(t) => t.done) |> List.sortBy(fn(t: Task) => t.at) |> List.take(20)",
        "q.from(tasks) |> q.where(..) |> q.orderBy(..) |> q.limit(..) |> q.all",
    ),
    ("List.first(List.reverse(List.sortBy(Table.rows(tasks), fn(t: Task) => t.at)))", "q.from(tasks) |> q.orderBy(..) |> q.first"),
    ("List.length(Table.rows(tasks))", "Table.count(tasks)"),
    ("List.map([1, 2], fn(at) => List.any(Table.rows(tasks), fn(t) => t.at == at))", "q.from(tasks) |> q.where(..) |> q.count"),
    ("{ let rows = Table.rows(tasks); List.count(rows, fn(t) => t.done) + List.length(rows) }", "q.from(tasks) |> q.where(..) |> q.all"),
];

/// What the same code is told if the library has `exists`, where that differs.
const EXISTS: &[(&str, &str)] = &[
    ("List.any(Table.rows(tasks), fn(t) => t.done)", "q.from(tasks) |> q.where(..) |> q.exists"),
    ("List.isEmpty(List.filter(Table.rows(tasks), fn(t) => t.done))", "!q.exists(q.from(tasks) |> q.where(..))"),
];

/// Code that needs all of it, or loads less.
const ALL: &[&str] = &[
    "Table.rows(tasks)",
    "List.map(Table.rows(tasks), fn(t) => t.list)",
    "{ let rows = Table.rows(tasks); List.length(List.map(rows, fn(t) => t.list)) + List.count(rows, fn(t) => t.done) }",
    "List.filter(Table.getMany(tasks, [1, 2]), Option.isSome)",
    "List.length(Table.keys(tasks))",
    "Table.count(tasks)",
];

/// `f00`, `f01` and so on, each with one of these inside.
fn functions<'a>(code: impl IntoIterator<Item = &'a str>) -> String {
    code.into_iter().enumerate().map(|(i, code)| format!("fn f{i:02}(): Int / {{Db}} {{ let _it = {code}; 1 }}\n")).collect()
}

/// An app with the table, and with a library of these functions pinned as `q`, if there are any.
async fn app(library: &str) -> Codebase {
    let (reg, signer) = (registry(), publisher("agent:shadowlang").await);
    let mut cb = fresh().await;
    add_std(&mut cb, "main", "a").await.unwrap();
    edit(&mut cb, TASKS).await;
    if library.is_empty() {
        return cb;
    }
    let mut lib = fresh().await;
    edit(&mut lib, library).await;
    publish(&mut lib, &reg, &signer, "shadowlang/db", "0.1.0").await.unwrap();
    add_library(&mut cb, AddOptions { alias: Some("q"), ..add("shadowlang/db", Some(&reg), &[]) }).await.unwrap();
    cb
}

const FROM: &str = "pub fn from(): Int { 1 }";

/// What is said of each function when this is saved, which `shadow lint` says of it afterwards too.
async fn told(cb: &mut Codebase, src: &str) -> Vec<(String, String)> {
    let said = |warnings: &[Value]| {
        let one = |w: &Value| {
            assert_eq!(w["lint"], "whole_table", "{w}");
            (w["def"].as_str().unwrap().to_string(), w["help"][0]["message"].as_str().unwrap().to_string())
        };
        let mut all: Vec<_> = warnings.iter().map(one).collect();
        all.sort();
        all
    };
    let saved = said(&edit(cb, src).await.warnings);
    let names = ns(cb).await;
    assert_eq!(said(&cb.lint_namespace(&names, &LintConfig::default()).await.unwrap().warnings), saved);
    saved
}

#[tokio::test]
async fn code_that_loads_a_table_for_some_of_its_rows_is_told_what_to_ask_for() {
    let functions = |of: &[(&str, &str)]| functions(of.iter().map(|(code, _)| *code));
    let want = |of: &[(&str, &str)]| -> Vec<_> {
        of.iter().enumerate().map(|(i, (_, ask))| (format!("f{i:02}"), format!("ask for what you need: `{ask}`"))).collect()
    };
    assert_eq!(told(&mut app(FROM).await, &functions(SOME)).await, want(SOME));
    let newer = &mut app(&format!("{FROM}\npub fn exists(): Int {{ 2 }}")).await;
    assert_eq!(told(newer, &functions(EXISTS)).await, want(EXISTS));
    // Without the library, there is nothing better to do.
    assert_eq!(told(&mut app("").await, &functions(SOME)).await, []);
}

#[tokio::test]
async fn code_that_needs_every_row_is_left_alone() {
    let mut cb = app(FROM).await;
    assert_eq!(told(&mut cb, &functions(ALL.iter().copied())).await, []);
    // The tables of a test are small.
    assert_eq!(told(&mut cb, "test none { List.length(List.filter(Table.rows(tasks), fn(t) => t.done)) == 0 }").await, []);
}
