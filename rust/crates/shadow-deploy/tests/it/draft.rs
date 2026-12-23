//! Versions that somebody is still writing, for an environment with a database of their own.

use crate::live::Live;
use serde_json::json;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::records::Evidence;
use shadow_runtime::tablecheck::{Draft, sql_state_key};

const APP: &str = r#"
type Todo = { title: Text }
table todos: Table<Int, Todo>
fn shown(n: Int): Text { "${n} to do" }
fn home(req: Request): Text / {Db<todos>} { shown(Table.count(todos)) }
test shown.works { shown(1) == "1 to do" }
"#;

/// The evidence for `main` as a draft of the version `of`, for a database with so many rows.
async fn draft(live: &mut Live, of: &str, rows: usize) -> Evidence {
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let draft = Draft { of: of.into(), rows: [("todos".to_string(), rows)].into() };
    let opts = PromoteOptions { one_way: true, draft: Some(draft), ..Default::default() };
    live.envs.evaluate("live", &ns, &opts).await.unwrap_or_else(|e| panic!("{}", e.to_json())).0
}

#[tokio::test]
async fn a_draft_is_checked_with_the_rows_that_there_are() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(APP).await;
    let saved = live.promote().await;
    let state = json!({ "engine": "sqlite", "tables": { "todos": { "shape": saved.tables.as_ref().unwrap()[0]["row"], "key": "Int" } }, "edges": {}, "at": "2026-12-23T00:00:00Z" });
    live.store.put_if_match(&sql_state_key("live"), &state.to_string(), None).await.unwrap().unwrap();
    let blocked = |e: Evidence| e.blocked.join("\n");

    live.edit("type Todo = { title: Text, rank: Int }").await;
    let e = live.evidence("live").await;
    assert_eq!(e.tests.len(), 1);
    let why = blocked(e);
    assert!(why.starts_with("table todos: live holds rows written as an earlier Todo, and no migration leads from them to the new Todo."), "{why}");
    let e = draft(&mut live, &saved.to, 0).await;
    // Whoever writes it runs the tests, once they can look at it.
    assert_eq!((e.blocked, e.tests.len()), (vec![], 0));
    for (rows, are) in [(1, "its row"), (7, "its 7 rows"), (Draft::MANY, "its rows")] {
        let why = blocked(draft(&mut live, &saved.to, rows).await);
        assert!(why.starts_with(&format!("table todos: no migration leads from {are} to the new Todo. With `#[default(0)]` before `rank` (or as an `Option`), the rows need none; otherwise name the earlier type (`shadow rename '#")), "{why}");
        assert!(why.ends_with(". Or start with an empty database: `shadow dev --empty`"), "{why}");
    }

    // Nobody can name a type to migrate from that only an earlier draft had.
    live.edit("type Todo = { title: Text, rank: Int, by: Text }").await;
    let now = live.envs.cb.ns_hash_of("main").await.unwrap();
    let why = blocked(draft(&mut live, &now, 2).await);
    assert_eq!(
        why,
        "table todos: no migration leads from its 2 rows to the new Todo. With `#[default(\"\")]` before `by` and `#[default(0)]` before `rank` (or as `Option`s), the rows need none; otherwise start with an empty database: `shadow dev --empty`"
    );

    live.edit("type Todo = { title: Text }\ntable todos: Table<Text, Todo>").await;
    assert_eq!(draft(&mut live, &now, 0).await.blocked, [""; 0]);
    let why = blocked(draft(&mut live, &now, 2).await);
    assert!(
        why.contains("its rows in live have Int keys, and this version uses Text keys")
            && why.ends_with(". Or start with an empty database: `shadow dev --empty`"),
        "{why}"
    );
}
