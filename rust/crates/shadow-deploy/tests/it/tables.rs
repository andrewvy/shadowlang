//! What a promotion says of the tables of a version, and what a server says of them after it.

use crate::live::Live;
use serde_json::{Value, json};
use shadow_core::short_hash;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::look::Look;
use shadow_deploy::records::Evidence;
use shadow_deploy::review::format_evidence;
use shadow_deploy::tables::{self, Done};
use shadow_deploy::util::iso_now;
use shadow_runtime::tablecheck::sql_state_key;
use shadow_store::ObjectStore;
use std::sync::Mutex;
use std::time::Duration;

#[tokio::test]
async fn a_version_with_a_rule_that_can_not_be_kept_is_not_promoted() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(
        r#"
type Plan = { rule: Text }
fn rule<k, r>(name: Text): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule: name }), tables: [] } }
table notes: Table<Int, Text>
table others: Table<Int, Text>
fn home(req: Request): Text / {Db<notes>} { "${Table.count(notes)}" }
"#,
    )
    .await;
    live.promote().await;

    // A table that no route uses is none of the promotion's business.
    live.edit("#[rule(\"newer\")] table others: Table<Int, Text>").await;
    assert_eq!(live.blocked("live").await, [""; 0]);
    live.edit("#[rule(\"newer\")] table notes: Table<Int, Text>").await;
    let unknown = "the table notes has a rule that this `shadow` doesn't know, `newer`: it may take a newer `shadow`, or an older version of the library that the rule comes from";
    assert_eq!(live.blocked("live").await, [unknown]);
    live.edit("#[rule(\"newer\"), ?second] table notes: Table<Int, Text>").await;
    assert_eq!(live.blocked("live").await, ["the rules of the table notes could not be worked out: reached hole ?second"]);
}

const RULES: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn on<k, r>(rule: Text, paths: List<List<Text>>): TableRule<k, r> { TableRule { plan: Json.from(Plan { rule, paths }), tables: [] } }
type Note = { by: Text, title: Text }
table notes: Table<Int, Note>
fn home(req: Request): Text / {Db<notes>} { "${Table.count(notes)}" }
"#;

/// What the review says of the table.
fn of_notes(e: &Evidence) -> Vec<String> {
    let all = format_evidence(e);
    all.lines().skip_while(|l| !l.starts_with("  table notes")).skip(1).take_while(|l| l.starts_with("    ")).map(|l| l.trim().to_string()).collect()
}

#[tokio::test]
async fn a_review_says_which_rules_a_table_gets_and_loses() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(RULES).await;
    assert_eq!(of_notes(&live.promote().await), [""; 0]);
    live.edit(r#"#[on("unique", [["title"]]), on("index", [["by"], ["title"]])] table notes: Table<Int, Note>"#).await;
    assert_eq!(of_notes(&live.promote().await), ["rules: +unique on `title`, +index on `by` and `title`"]);
    live.edit(r#"#[on("index", [["title"]]), on("unique", [["title"]])] table notes: Table<Int, Note>"#).await;
    assert_eq!(of_notes(&live.promote().await), ["rules: +index on `title`, -index on `by` and `title`"]);
}

/// A server's state in the store: its rows of `notes` are in this shape.
async fn say(store: &dyn ObjectStore, shape: &str, more: Value) {
    let mut state = json!({ "engine": "sqlite", "tables": { "notes": { "shape": shape, "key": "Int" } }, "edges": {}, "at": iso_now() });
    state.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
    let key = sql_state_key("live");
    let etag = store.get(&key).await.unwrap().map(|o| o.etag);
    store.put_if_match(&key, &state.to_string(), etag.as_deref()).await.unwrap().unwrap();
}

/// What a command that promoted says of the tables, line by line, and what it said that it waits for.
async fn told(store: &dyn ObjectStore, done: Done<'_>, meanwhile: impl Future<Output = ()>) -> (Vec<String>, Vec<String>) {
    let waits = Mutex::new(vec![]);
    let after = tables::after(store, done, Duration::from_secs(600), |l| waits.lock().unwrap().push(l.to_string()));
    let (of, ()) = tokio::join!(after, meanwhile);
    let of = of.unwrap();
    (of.lines.into_iter().chain(of.stays.map(|s| s.line(&Look::default()))).collect(), waits.into_inner().unwrap())
}

#[tokio::test(start_paused = true)]
async fn a_promotion_waits_for_what_a_server_makes_of_the_tables() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(RULES).await;
    let v1 = live.promote().await.to;
    let old = live.envs.cb.get_ns(&v1).await.unwrap()["Note"].clone();
    let store = live.envs.cb.store.clone();
    let store = store.as_ref();
    say(store, &old, json!({ "version": v1 })).await;
    let source = r#"#[on("unique", [["title"]])] table notes: Table<Int, Note> type Note = { by: Text, title: Text, on: Option<Text> }"#;
    live.edit(source).await;
    let v2 = live.envs.cb.ns_hash_of("main").await.unwrap();
    let new = live.envs.cb.get_ns(&v2).await.unwrap()["Note"].clone();
    let since = iso_now();
    let p = live.envs.promote("live", &v2, "agent:a", PromoteOptions::default()).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let promoted = || Done { record: &p.record, got: Some(&p.evidence), since: &since };
    let (on, to) = (Look::default().version(&v1), format!("Note ({})", short_hash(&new)));
    let soon = |s: u64| tokio::time::sleep(Duration::from_secs(s));

    // Nobody serves it.
    let to_come = ["table notes: its rows go on to", "table notes: its rules change"];
    let (lines, waits) = told(store, promoted(), async {}).await;
    assert_eq!(lines, [format!("{} {to} when a server serves this version", to_come[0]), format!("{} when a server serves this version", to_come[1])]);
    assert_eq!(waits, [""; 0]);
    // Somebody does.
    let did = json!({ "version": v2, "moved": [{ "table": "notes", "from": old, "to": new, "rows": 2, "kept": 0, "restored": 0 }], "did": [{ "table": "notes", "what": "a unique index on `title` is new" }] });
    let does = [format!("table notes: 2 rows on to {to}"), "table notes: a unique index on `title` is new".into()];
    let meanwhile = async {
        soon(2).await;
        say(store, &new, did.clone()).await;
    };
    assert_eq!(told(store, promoted(), meanwhile).await, (does.to_vec(), vec![]));
    // Which says so if that takes long.
    say(store, &old, json!({ "version": v1, "going": v2 })).await;
    let meanwhile = async {
        soon(300).await;
        say(store, &new, did.clone()).await;
    };
    let waits = ["a server is changing the tables, and that takes a while".to_string()];
    assert_eq!(told(store, promoted(), meanwhile).await, (does.to_vec(), waits.to_vec()));

    // It can't. What it said before this is about an earlier try.
    let failed = |why: &str, at: &str| json!({ "version": v1, "failed": { "version": v2, "why": why, "at": at } });
    say(store, &old, failed("table notes: 3 rows are alike", "2026-01-01T00:00:00.000Z")).await;
    let meanwhile = async {
        soon(1).await;
        say(store, &old, failed("table notes: 2 rows are alike", &iso_now())).await;
    };
    let stays = format!("the server stays on {on}: table notes: 2 rows are alike");
    assert_eq!(told(store, promoted(), meanwhile).await, (vec![stays], vec![]));
    // The same command later waits for its next try, which may do it.
    std::thread::sleep(Duration::from_millis(2));
    let since = iso_now();
    let again = || Done { got: None, since: &since, ..promoted() };
    let waits = ["its tables couldn't be changed before, so this waits for the next try".to_string()];
    let meanwhile = async {
        soon(10).await;
        say(store, &new, did.clone()).await;
    };
    assert_eq!(told(store, again(), meanwhile).await, (does.to_vec(), waits.to_vec()));
    // Then there is no more to say, nor for a promotion to what the tables are at already.
    assert_eq!(told(store, again(), async {}).await, (vec![], vec![]));
    let since = "2100-01-01T00:00:00.000Z";
    assert_eq!(told(store, Done { since, ..promoted() }, async {}).await, (vec![], vec![]));
}
