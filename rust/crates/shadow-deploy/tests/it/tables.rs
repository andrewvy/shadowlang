//! What a promotion says of the tables of a version, and what a server says of them after it.

use crate::live::{Live, shown};
use serde_json::{Value, json};
use shadow_codebase::EditRequest;
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::look::Look;
use shadow_deploy::records::Evidence;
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
    shown(e).lines().filter(|l| l.contains(" table") && l.contains("notes")).map(|l| l.trim().to_string()).collect()
}

#[tokio::test]
async fn a_review_says_which_rules_a_table_gets_and_loses() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(RULES).await;
    assert_eq!(of_notes(&live.promote().await), ["+ table notes"]);
    live.edit(r#"#[on("unique", [["title"]]), on("index", [["by"], ["title"]])] table notes: Table<Int, Note>"#).await;
    assert_eq!(of_notes(&live.promote().await), ["+ table notes: unique on title", "+ table notes: index on by and title"]);
    live.edit(r#"#[on("index", [["title"]]), on("unique", [["title"]])] table notes: Table<Int, Note>"#).await;
    assert_eq!(of_notes(&live.promote().await), ["+ table notes: index on title", "- table notes: index on by and title"]);
}

/// Tables that refer to each other. No route uses `members`.
const REFERENCES: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>>, onDelete: Option<Text> }
fn refers<k, r, t, s, e>(f: Field<r, Option<t>>, to: Table<t, s, {e}>, onDelete: Option<Text>): TableRule<k, r> {
  TableRule { plan: Json.from(Plan { rule: "references", paths: [Field.path(f)], onDelete }), tables: [Table.ref(to)] }
}
type Member = { name: Text }
table members: Table<Int, Member>
type Note = { by: Option<Int>, title: Text }
#[refers(.by, members, None)] table notes: Table<Int, Note>
fn home(req: Request): Text / {Db<notes>} { "${Table.count(notes)}" }
"#;

#[tokio::test]
async fn a_review_says_where_a_reference_leads_and_what_a_delete_does() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(REFERENCES).await;
    assert_eq!(of_notes(&live.promote().await), ["+ tables members, notes"]);
    live.rename(&[("members", "people")]).await;
    live.edit(r#"#[refers(.by, people, Some("cascade"))] table notes: Table<Int, Note>"#).await;
    let deletes = "reference from by to people (a delete there deletes the rows here)";
    assert_eq!(of_notes(&live.promote().await), [format!("+ table notes: {deletes}"), "- table notes: reference from by to people".into()]);
    live.edit(r#"#[refers(.by, people, Some("clear"))] table notes: Table<Int, Note>"#).await;
    let clears = "reference from by to people (a delete there empties the field here)";
    assert_eq!(of_notes(&live.promote().await), [format!("+ table notes: {clears}"), format!("- table notes: {deletes}")]);
}

/// Two branches can bring that together, as neither has seen the other's change.
#[tokio::test]
async fn a_reference_to_a_table_that_is_gone_is_not_promoted() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(&REFERENCES.replace("#[refers(.by, members, None)] ", "")).await;
    live.envs.cb.fork("main", "less").await.unwrap();
    live.edit("#[refers(.by, members, None)] table notes: Table<Int, Note>").await;
    let less = EditRequest { deletes: vec!["members".into()], author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    live.envs.cb.edit("less", &less).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    let r = live.envs.cb.merge("less", "main", "agent:a").await.unwrap_or_else(|e| panic!("{}", e.to_json()));
    assert_eq!(r.todos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["notes"]);
    let why = "table notes: it refers to the table members, which this version doesn't have. Bring that back, or take the rule away";
    assert_eq!(live.blocked("live").await, [why]);
    live.edit("table notes: Table<Int, Note>").await;
    assert_eq!(live.blocked("live").await, [""; 0]);
}

/// The database has that too, so its rows have to get to the new version, and back.
#[tokio::test]
async fn a_table_that_only_a_rule_names_is_checked_like_the_others() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(REFERENCES).await;
    let e = live.promote().await;
    let named = |e: &Evidence| e.tables.iter().flatten().map(|t| t["name"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(named(&e), ["members", "notes"]);
    let store = live.envs.cb.store.clone();
    let of = async |live: &mut Live, name: &str| live.envs.cb.get_ns(&e.to).await.unwrap()[name].clone();
    let (member, note) = (of(&mut live, "Member").await, of(&mut live, "Note").await);
    let tables = json!({ "members": { "shape": member, "key": "Int" }, "notes": { "shape": note, "key": "Int" } });
    say(store.as_ref(), &note, json!({ "version": e.to, "tables": tables })).await;

    live.edit("type Member = { name: Text, age: Int }").await;
    let blocked = live.blocked("live").await;
    let why = "table members: live holds rows written as an earlier Member, and no migration leads from them to the new Member.";
    assert!(matches!(&blocked[..], [b] if b.starts_with(why)), "{blocked:?}");
    live.edit("type Member = { name: Text, age: Option<Int> }").await;
    let e = live.promote().await;
    assert_eq!(e.tables.iter().flatten().map(|t| t.get("served") != t.get("row")).collect::<Vec<_>>(), [true, false]);

    // What nothing refers to any more is not used.
    live.edit("table notes: Table<Int, Note>").await;
    let e = live.promote().await;
    assert_eq!((named(&e), e.left.iter().map(|l| l.table.as_str()).collect::<Vec<_>>()), (vec!["notes".to_string()], vec!["members"]));
}

/// What a type says of rows from before is all there is to say, on the way there and back.
#[tokio::test]
async fn a_review_says_what_becomes_of_the_rows() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    let types = |state: &str, note: &str| format!("type State = {state}\ntype Note = {{ {note}, state: State }}");
    live.edit(
        &(types("Open | Done", "title: Text")
            + r#"
table notes: Table<Int, Note>
fn home(req: Request): Text / {Db<notes>} { "${Table.count(notes)}" }
"#),
    )
    .await;
    live.promote().await;
    let mut to = async |state: &str, note: &str, one_way: bool| {
        live.edit(&types(state, note)).await;
        let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
        let opts = PromoteOptions { one_way, ..Default::default() };
        let e = live.envs.evaluate("live", &ns, &opts).await.unwrap_or_else(|e| panic!("{}", e.to_json())).0;
        if !e.blocked.is_empty() {
            return e.blocked;
        }
        live.envs.promote("live", &ns, "agent:a", opts).await.unwrap_or_else(|e| panic!("{}", e.to_json()));
        of_notes(&e)
    };

    assert_eq!(to(r#"Open | #[was("Open")] Late | Done"#, "title: Text", false).await, ["~ table notes  state can be Late"]);
    let fields = r#"#[was("title")] text: Text, #[default(0)] rank: Int, by: Option<Text>"#;
    assert_eq!(
        to(r#"Open | Late | #[was("Done")] Closed"#, fields, false).await,
        ["~ table notes  rows get by and rank; title is now text; state.Done is now state.Closed"]
    );

    let text = "text: Text, rank: Int, by: Option<Text>";
    let unsaid = "so there would be no way back once a row has it. Say what it reads instead, as in `#[was(\"Open\")] Gone`, or promote it with `--one-way`";
    let why = format!("table notes: the version served now has nothing for `Gone` in `State`, {unsaid}");
    assert_eq!(to("Open | Late | Closed | Gone", text, false).await, [why]);
    let gone = ["~ table notes  state can be Gone", "! no rollback once a row of table notes has Gone: the version served now can't read that"];
    assert_eq!(to("Open | Late | Closed | Gone", text, true).await, gone);
}

const CASES: &str = r#"
type Note = { by: Text, title: Text }
table notes: Table<Int, Note>
table Notes: Table<Int, Note>
fn home(req: Request): Text / {Db} { "${Table.count(notes)} ${Table.count(Notes)}" }
"#;

/// No server could make its tables. On SQLite `notes` and `Notes` are one, and a table has one
/// column for `title` and `Title`.
#[tokio::test]
async fn a_version_with_names_that_a_database_can_not_have_is_not_promoted() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit(CASES).await;
    let one = |two: &str| {
        format!("tables {two} would be one table in SQLite, which ignores the case of a name. Keep the rows of one of them in a table of another name")
    };
    assert_eq!(live.blocked("live").await, [one("Notes and notes")]);
    // Another database has them both, or still has the one that this version left.
    let store = live.envs.cb.store.clone();
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let note = live.envs.cb.get_ns(&ns).await.unwrap()["Note"].clone();
    let there = async |names: &[&str]| {
        let tables: serde_json::Map<String, Value> = names.iter().map(|n| (n.to_string(), json!({ "shape": note, "key": "Int" }))).collect();
        say(store.as_ref(), &note, json!({ "tables": tables })).await;
    };
    there(&["Notes", "notes"]).await;
    live.promote().await;
    there(&["Notes"]).await;
    live.delete(&["Notes", "home"]).await;
    live.edit("fn home(req: Request): Text / {Db} { \"${Table.count(notes)}\" }").await;
    assert_eq!(live.blocked("live").await, [one("notes and Notes")]);

    // The same for the fields of a row.
    there(&["notes"]).await;
    live.edit("type Note = { by: Text, title: Text, Title: Option<Text> }").await;
    let fields = "table notes: its fields `Title` and `title` would be one column in SQLite, which ignores the case of a name. Give one of them another name";
    assert_eq!(live.blocked("live").await, [fields]);
    live.edit("type Note = { by: Text, title: Text, long: Option<Text> }").await;
    assert_eq!(live.blocked("live").await, [""; 0]);

    for (name, kept) in [("sqlite_notes", "sqlite_"), ("SQLite_notes", "sqlite_"), ("_shadow_notes", "_shadow")] {
        live.edit(&format!("table {name}: Table<Int, Note>\nfn home(req: Request): Text / {{Db}} {{ \"${{Table.count({name})}}\" }}")).await;
        let why = format!(
            "table {name}: `{name}` can't be its name in the database, which keeps those that start with `{kept}` for itself. Save it under another name"
        );
        assert_eq!(live.blocked("live").await, [why]);
    }
}

/// Postgres cuts a name after 63 letters: two tables would be one, and a field would not be found.
#[tokio::test]
async fn a_version_with_names_that_are_too_long_for_a_database_is_not_promoted() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    let (fits, long) = ("n".repeat(63), "n".repeat(64));
    let with = |table: &str, field: &str| {
        format!(
            "type Note = {{ by: Text, {field}: Text }}\ntable {table}: Table<Int, Note>\nfn home(req: Request): Text / {{Db}} {{ \"${{Table.count({table})}}\" }}"
        )
    };
    live.edit(&with(&fits, &fits)).await;
    assert_eq!(live.blocked("live").await, [""; 0]);
    live.edit(&with(&long, &fits)).await;
    let why = format!("table {long}: its name in the database would have 64 letters, and Postgres takes 63 at most. Save it under a shorter name");
    assert_eq!(live.blocked("live").await, [why]);
    live.edit(&with("notes", &long)).await;
    let why = format!("table notes: its field `{long}` has 64 letters, and Postgres takes 63 at most. Give it a shorter name");
    assert_eq!(live.blocked("live").await, [why]);

    // A database that has such a table goes on with it.
    live.edit(&with(&long, &fits)).await;
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let note = live.envs.cb.get_ns(&ns).await.unwrap()["Note"].clone();
    say(live.envs.cb.store.clone().as_ref(), &note, json!({ "tables": { long: { "shape": note, "key": "Int" } } })).await;
    assert_eq!(live.blocked("live").await, [""; 0]);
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
    let on = Look::default().version(&v1);
    let soon = |s: u64| tokio::time::sleep(Duration::from_secs(s));

    // Nobody serves it.
    let (lines, waits) = told(store, promoted(), async {}).await;
    let to_come = ["its rows move to the new Note", "its rules change"];
    assert_eq!(lines, to_come.map(|what| format!("table notes: {what} when a server serves this version")));
    assert_eq!(waits, [""; 0]);
    // Somebody does.
    let did = json!({ "version": v2, "moved": [{ "table": "notes", "from": old, "to": new, "rows": 2, "kept": 0, "restored": 0 }], "did": [{ "table": "notes", "what": "a unique index on `title` is new" }] });
    let does = ["table notes: 2 rows moved to the new Note", "table notes: a unique index on `title` is new"].map(String::from);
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
