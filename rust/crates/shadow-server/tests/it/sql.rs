//! Typed tables in SQLite behind the Rust server: migrate on swap, rollback through
//! `down`, a failed migration that changes nothing, and promote checking paths
//! against what the database holds.

use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::short_hash;
use shadow_db::driver::{DriverModule, SqlDriver, SqlValue, open_database};
use shadow_db::{SqlTables, read_sql_state};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::{Evidence, LeftTable};
use shadow_deploy::review::format_evidence;
use shadow_runtime::eval::{Runtime, RuntimeOptions};
use shadow_runtime::handlers::CodebaseDefs;
use shadow_runtime::tablecheck::{Did, SqlState};
use shadow_runtime::value::Value;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

const V1: &str = r#"
type Link = { url: Text, hits: Int }
table links: Table<Text, Link>

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0 })
}

fn get(code: Text): Option<Link> / {Db} {
  Table.get(links, code)
}

fn count(): Int / {Db} {
  Table.count(links)
}
"#;

const V2: &str = r#"
type Link = { url: Text, hits: Int, title: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0, title: "new" })
}
"#;

/// The first version, but that no two links may have the same address.
const UNIQUE: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn unique(path: List<Text>): TableRule<Text, Link> { TableRule { plan: Json.from(Plan { rule: "unique", paths: [path] }), tables: [] } }
#[unique(["url"])]
table links: Table<Text, Link>
"#;

/// The first version, but that the address of a link is the key of an owner. No code uses those.
const OWNED: &str = r#"
type Owner = { name: Text }
table owners: Table<Text, Owner>
type Plan = { rule: Text, paths: List<List<Text>> }
fn references<e>(path: List<Text>, to: Table<Text, Owner, {e}>): TableRule<Text, Link> {
  TableRule { plan: Json.from(Plan { rule: "references", paths: [path] }), tables: [Table.ref(to)] }
}
#[references(["url"], owners)]
table links: Table<Text, Link>
"#;

const DRIVERS: [&DriverModule; 1] = [&shadow_db_sqlite::DRIVER];

pub struct Fx {
    pub store: Arc<dyn ObjectStore>,
    envs: Environments,
    url: String,
    pub dir: tempfile::TempDir,
}

fn routes() -> IndexMap<String, String> {
    [("POST /links/:code", "add"), ("GET /links/:code", "get"), ("GET /count", "count")].into_iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

async fn edit(envs: &mut Environments, source: &str, renames: Vec<(String, String)>) {
    let source = Some(source.to_string()).filter(|s| !s.is_empty());
    let req = EditRequest { source, renames, author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
}

async fn ns(envs: &mut Environments) -> (String, NsMap) {
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let m = envs.cb.get_ns(&h).await.unwrap();
    (h, m)
}

pub async fn setup() -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    edit(&mut envs, V1, vec![]).await;
    envs.create("prod", Some(routes()), Some(vec!["Db".into()]), None, "human:morgan").await.unwrap();
    let (h, _) = ns(&mut envs).await;
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let url = format!("sqlite:{}", dir.path().join("app.db").display());
    Fx { store, envs, url, dir }
}

pub type Logs = Arc<Mutex<Vec<String>>>;

pub async fn start(fx: &Fx) -> (Server, Logs, String) {
    start_with(fx, ServeOptions::default()).await
}

async fn start_with(fx: &Fx, opts: ServeOptions) -> (Server, Logs, String) {
    let envs =
        Environments::new(Codebase::new(fx.store.clone()), Keyring::new(fx.dir.path().join("server-keys"), fx.store.clone()).unwrap(), EnvOptions::default());
    let logs: Logs = Arc::new(Mutex::new(vec![]));
    let l2 = logs.clone();
    let db = open_database(&fx.url, &DRIVERS, None, None).unwrap();
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, db: Some(db), ..opts };
    let srv = serve(Codebase::new(fx.store.clone()), envs, "prod", opts, Arc::new(move |m: &str| l2.lock().unwrap().push(m.to_string()))).await.unwrap();
    let base = format!("http://{}", srv.addr);
    (srv, logs, base)
}

fn peek(url: &str) -> Box<dyn SqlDriver> {
    open_database(url, &DRIVERS, None, None).unwrap().connect().unwrap()
}

fn columns(url: &str, table: &str) -> Vec<String> {
    peek(url)
        .inspect(&format!(r#"SELECT name, type, "notnull" AS nn FROM pragma_table_info('{table}') ORDER BY cid"#))
        .unwrap()
        .iter()
        .map(|r| {
            let s = |k: &str| match &r[k] {
                SqlValue::Text(s) => s.clone(),
                other => format!("{other:?}"),
            };
            format!("{} {}{}", s("name"), s("type"), if r["nn"] == SqlValue::Int(1) { " NOT NULL" } else { "" })
        })
        .collect()
}

pub async fn text(c: &reqwest::Client, r: reqwest::RequestBuilder) -> String {
    let _ = c;
    r.send().await.unwrap().text().await.unwrap()
}

async fn refresh(c: &reqwest::Client, base: &str) {
    c.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
}

pub async fn json(r: reqwest::RequestBuilder) -> serde_json::Value {
    serde_json::from_str(&r.send().await.unwrap().text().await.unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn migrate_on_swap_before_serving_and_rollback_runs_down() {
    let mut fx = setup().await;
    let (srv, logs, base) = start(&fx).await;
    let c = reqwest::Client::new();
    assert_eq!(text(&c, c.post(format!("{base}/links/old")).body("https://old")).await, "true");
    let (h1, v1) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, V2, vec![(short_hash(&v1["Link"]), "LinkV1".into())]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    c.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
    // the very next request already sees migrated rows in the new columns
    assert_eq!(json(c.get(format!("{base}/links/old"))).await, serde_json::json!({ "url": "https://old", "hits": 0, "title": "" }));
    assert_eq!(columns(&fx.url, "links"), ["key TEXT NOT NULL", "hits INTEGER NOT NULL", "title TEXT NOT NULL", "url TEXT NOT NULL"]);
    assert_eq!(text(&c, c.post(format!("{base}/links/new")).body("https://new")).await, "true");
    let migrated = regex::Regex::new(r"table links migrated from .* \(1 row\)").unwrap();
    assert!(logs.lock().unwrap().iter().any(|l| migrated.is_match(l)), "{:?}", logs.lock().unwrap());
    // roll back: the table goes back through `down`
    fx.envs.rollback("prod", None, "human:morgan", None).await.unwrap();
    c.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
    assert_eq!(json(c.get(format!("{base}/links/new"))).await, serde_json::json!({ "url": "https://new", "hits": 0 }));
    assert_eq!(columns(&fx.url, "links"), ["key TEXT NOT NULL", "hits INTEGER NOT NULL", "url TEXT NOT NULL"]);
    assert_eq!(text(&c, c.get(format!("{base}/count"))).await, "2");
    let h: Vec<(String, String, i64)> = srv.tables().unwrap().history(50).unwrap().into_iter().map(|m| (m.table, m.action, m.rows)).collect();
    assert_eq!(h, [("links".into(), "migrated".into(), 2), ("links".into(), "migrated".into(), 1), ("links".into(), "created".into(), 0)]);
    let state = read_sql_state(fx.store.as_ref(), "prod").await.unwrap().unwrap();
    assert_eq!(state.tables["links"].shape, v1["Link"]);
    let moved = |s: &SqlState| s.moved.iter().map(|m| (m.rows, m.kept, m.restored)).collect::<Vec<_>>();
    assert_eq!((state.version.as_deref(), moved(&state)), (Some(h1.as_str()), vec![(2, 1, 0)]), "it says what the rollback did");
    // forward again: what the first version had no room for is back
    let ahead = fx.envs.forward_version("prod", None).await.unwrap();
    fx.envs.promote("prod", &ahead, "human:morgan", PromoteOptions::default()).await.unwrap();
    c.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
    assert_eq!(json(c.get(format!("{base}/links/new"))).await, serde_json::json!({ "url": "https://new", "hits": 0, "title": "new" }));
    assert_eq!(moved(&read_sql_state(fx.store.as_ref(), "prod").await.unwrap().unwrap()), [(2, 0, 1)]);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_migration_that_fails_changes_nothing_and_the_server_keeps_its_version() {
    let mut fx = setup().await;
    let (srv, logs, base) = start(&fx).await;
    let c = reqwest::Client::new();
    c.post(format!("{base}/links/ok")).body("https://ok").send().await.unwrap();
    c.post(format!("{base}/links/bad")).body("https://bad").send().await.unwrap();
    let (v1ns, v1) = ns(&mut fx.envs).await;
    // up never finishes for one row: it runs out of fuel
    let broken = V2.replace(
        r#"fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }"#,
        "fn spin(n: Int): Int { spin(n + 1) }\nfn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: if o.url == \"https://bad\" { Int.toText(spin(0)) } else { \"\" } } }",
    );
    edit(&mut fx.envs, &broken, vec![(short_hash(&v1["Link"]), "LinkV1".into())]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    let refresh = json(c.post(format!("{base}/.well-known/shadow/refresh"))).await;
    assert_eq!(refresh["migrationFailed"], serde_json::Value::Bool(true), "{refresh}");
    let r = c.get(format!("{base}/links/ok")).send().await.unwrap();
    assert_eq!(r.headers()["x-shadow-ns"].to_str().unwrap(), short_hash(&v1ns));
    assert_eq!(serde_json::from_str::<serde_json::Value>(&r.text().await.unwrap()).unwrap(), serde_json::json!({ "url": "https://ok", "hits": 0 }));
    assert_eq!(columns(&fx.url, "links"), ["key TEXT NOT NULL", "hits INTEGER NOT NULL", "url TEXT NOT NULL"]);
    let failed = regex::Regex::new(r#"not serving .*migrating its tables failed.*row with key "bad""#).unwrap();
    assert!(logs.lock().unwrap().iter().any(|l| failed.is_match(l)), "{:?}", logs.lock().unwrap());
    // The store may be on another machine than the rows, so it doesn't get to know which one.
    let why = state(&fx).await.failed.unwrap().why;
    assert_eq!(why.as_deref(), Some("table links: the migration of one of its rows failed"));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_table_that_only_a_rule_names_is_there_too() {
    let mut fx = setup().await;
    let (srv, logs, base) = start(&fx).await;
    let c = reqwest::Client::new();
    let mut promote = async |source: &str| {
        edit(&mut fx.envs, source, vec![]).await;
        let (h, _) = ns(&mut fx.envs).await;
        fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
        refresh(&c, &base).await;
        h
    };
    let add = |code: &str, owner: &'static str| text(&c, c.post(format!("{base}/links/{code}")).body(owner));
    promote(OWNED).await;
    assert!(add("a", "me").await.contains("there is no such url"), "{:?}", logs.lock().unwrap());
    peek(&fx.url).inspect("INSERT INTO owners (key, name) VALUES ('me', 'Me')").unwrap();
    assert_eq!(add("a", "me").await, "true");
    // Its rows move with the version, as those of any other table do.
    let h = promote("type Owner = { name: Text, email: Option<Text> }").await;
    assert_eq!(columns(&fx.url, "owners"), ["key TEXT NOT NULL", "email TEXT", "name TEXT NOT NULL"]);
    assert!(add("b", "you").await.contains("there is no such url"), "{:?}", logs.lock().unwrap());
    assert_eq!(add("b", "me").await, "true");
    let now = state(&fx).await;
    assert_eq!((now.version, now.failed), (Some(h), None));
    assert_eq!(now.moved.iter().map(|m| (m.table.as_str(), m.rows)).collect::<Vec<_>>(), [("owners", 1)]);
    srv.stop().await;
}

/// What the server says in the store of the tables.
async fn state(fx: &Fx) -> SqlState {
    read_sql_state(fx.store.as_ref(), "prod").await.unwrap().unwrap()
}

/// Wait until the server's log says this: it answers as soon as it can, which may be before that.
async fn logged(logs: &Logs, says: &str) {
    let t0 = std::time::Instant::now();
    while !logs.lock().unwrap().iter().any(|l| l.contains(says)) {
        assert!(t0.elapsed().as_secs() < 8, "no {says:?} in {:?}", logs.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_store_says_what_became_of_a_versions_tables() {
    let mut fx = setup().await;
    let (srv, _logs, base) = start(&fx).await;
    let c = reqwest::Client::new();
    for code in ["a", "b", "c"] {
        assert_eq!(text(&c, c.post(format!("{base}/links/{code}")).body("https://same")).await, "true");
    }
    let (h1, _) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, UNIQUE, vec![]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    refresh(&c, &base).await;
    let now = state(&fx).await;
    let failed = now.failed.unwrap();
    assert_eq!((now.version.as_ref(), &failed.version), (Some(&h1), &h2));
    assert_eq!(failed.why.unwrap(), "table links: 3 rows have the same `url` as another row, and the new version says that no two may");
    assert_eq!(text(&c, c.post(format!("{base}/links/d")).body("https://same")).await, "true", "the version before goes on");

    // Taken back, it never happened.
    fx.envs.rollback("prod", None, "human:morgan", None).await.unwrap();
    refresh(&c, &base).await;
    let now = state(&fx).await;
    assert_eq!((now.version.as_ref(), now.failed, now.did), (Some(&h1), None, vec![]));

    peek(&fx.url).inspect("UPDATE links SET url = key").unwrap();
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    refresh(&c, &base).await;
    let now = state(&fx).await;
    let new = Did { table: "links".into(), what: "a unique index on `url` is new".into() };
    assert_eq!((now.version.as_ref(), now.failed, now.did), (Some(&h2), None, vec![new]));
    assert!(text(&c, c.post(format!("{base}/links/e")).body("a")).await.contains("there is already one with the same url"));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_version_before_answers_while_tables_take_long() {
    let mut fx = setup().await;
    let (srv, logs, base) = start_with(&fx, ServeOptions { request_ms: 2_000, ..Default::default() }).await;
    let c = reqwest::Client::new();
    assert_eq!(text(&c, c.post(format!("{base}/links/a")).body("https://a")).await, "true");
    let (h1, _) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, UNIQUE, vec![]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    // Someone else writes to the database, for longer than a moment.
    let mut other = peek(&fx.url);
    other.inspect("BEGIN IMMEDIATE").unwrap();
    let pushed = tokio::spawn({
        let (c, base) = (c.clone(), base.clone());
        async move { refresh(&c, &base).await }
    });
    let t0 = std::time::Instant::now();
    while state(&fx).await.going.is_none() {
        assert!(t0.elapsed().as_secs() < 8, "{:?}", logs.lock().unwrap());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let r = tokio::time::timeout(std::time::Duration::from_secs(1), c.get(format!("{base}/count")).send()).await.expect("an answer meanwhile").unwrap();
    assert_eq!(r.headers()["x-shadow-ns"].to_str().unwrap(), short_hash(&h1));
    assert_eq!(state(&fx).await.going.unwrap(), h2);
    let says = format!("making the tables ready for {} takes a while, and the server stays on {} until then", short_hash(&h2), short_hash(&h1));
    logged(&logs, &says).await;
    // What would write waits for the tables, but not for as long as they may take.
    let r = c.post(format!("{base}/links/b")).body("https://b").send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers()["retry-after"].to_str().unwrap()), (503, "1"));
    let why = "the app could not write just now, and this request was stopped";
    assert_eq!(r.text().await.unwrap(), serde_json::json!({ "error": { "code": "unavailable", "message": why } }).to_string());
    assert_eq!(state(&fx).await.going.unwrap(), h2);

    other.inspect("COMMIT").unwrap();
    pushed.await.unwrap();
    let now = state(&fx).await;
    assert_eq!((now.version, now.going), (Some(h2.clone()), None));
    assert_eq!(text(&c, c.get(format!("{base}/count"))).await, "1");
    let r = c.get(format!("{base}/count")).send().await.unwrap();
    assert_eq!(r.headers()["x-shadow-ns"].to_str().unwrap(), short_hash(&h2));
    srv.stop().await;
}

/// With the tables not ready for the newest version, a server that has only started serves the one
/// that they are at, as one that ran on it goes on to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_server_that_starts_meanwhile_serves_the_version_before() {
    let mut fx = setup().await;
    let (srv, _, base) = start(&fx).await;
    let c = reqwest::Client::new();
    for code in ["a", "b"] {
        assert_eq!(text(&c, c.post(format!("{base}/links/{code}")).body("https://same")).await, "true");
    }
    srv.stop().await;
    let (h1, _) = ns(&mut fx.envs).await;
    edit(&mut fx.envs, UNIQUE, vec![]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    fx.envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    let count = async |base: &str| {
        let r = c.get(format!("{base}/count")).send().await.unwrap();
        (r.headers()["x-shadow-ns"].to_str().unwrap().to_string(), r.text().await.unwrap())
    };

    // Someone else writes to the database, so what will come of it is still open.
    let mut other = peek(&fx.url);
    other.inspect("BEGIN IMMEDIATE").unwrap();
    let (srv, logs, base) = tokio::time::timeout(std::time::Duration::from_secs(8), start(&fx)).await.expect("it starts all the same");
    assert_eq!(count(&base).await, (short_hash(&h1), "2".into()));
    let says = format!("making the tables ready for {} takes a while, and the server stays on {} until then", short_hash(&h2), short_hash(&h1));
    logged(&logs, &says).await;
    other.inspect("COMMIT").unwrap();
    srv.stop().await;

    // Rows are in the way.
    let (srv, logs, base) = start(&fx).await;
    assert_eq!(count(&base).await, (short_hash(&h1), "2".into()));
    let says = format!("not serving {}: migrating its tables failed, so nothing changed and the server stays on {}: ", short_hash(&h2), short_hash(&h1));
    logged(&logs, &says).await;
    assert_eq!(text(&c, c.post(format!("{base}/links/c")).body("https://same")).await, "true");
    assert_eq!((state(&fx).await.version, state(&fx).await.failed.unwrap().version), (Some(h1), h2.clone()));
    srv.stop().await;

    peek(&fx.url).inspect("UPDATE links SET url = key").unwrap();
    let (srv, _, base) = start(&fx).await;
    assert_eq!(count(&base).await, (short_hash(&h2), "3".into()));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn promote_checks_paths_against_what_the_database_holds_without_opening_it() {
    let mut fx = setup().await;
    let (_, v1) = ns(&mut fx.envs).await;
    let mut cb = Codebase::new(fx.store.clone());
    cb.init().await.unwrap();
    let defs = CodebaseDefs::new(cb);
    let tables = Arc::new(SqlTables::open(open_database(&fx.url, &DRIVERS, None, None).unwrap(), defs.clone(), "prod", Some(fx.store.clone())).unwrap());
    tables.prepare(&[("add".to_string(), v1["add"].clone())].into_iter().collect(), "", &[], &[]).unwrap();
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: tables.clone(), granted: Some(HashSet::from(["Db".to_string()])), fuel: None });
    rt.call(&v1["add"], vec![Value::text("a"), Value::text("https://a")]).unwrap();
    // a shape change with no migration is blocked, even though the store holds no rows
    let changed = V1.replace("hits: Int }", "hits: Int, title: Text }").replace("hits: 0 }", "hits: 0, title: \"\" }");
    edit(&mut fx.envs, &changed, vec![]).await;
    let (h2, _) = ns(&mut fx.envs).await;
    let (evidence, ..) = fx.envs.evaluate("prod", &h2, &PromoteOptions::default()).await.unwrap();
    let blocked = regex::Regex::new(r"table links: prod holds rows written as .*no migration leads").unwrap();
    assert!(evidence.blocked.iter().any(|b| blocked.is_match(b)), "{:?}", evidence.blocked);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renamed_table_keeps_its_rows_and_what_is_made_under_its_old_name_has_none() {
    let mut fx = setup().await;
    let (srv, _, base) = start(&fx).await;
    let c = reqwest::Client::new();
    c.post(format!("{base}/links/a")).body("https://a").send().await.unwrap();

    // Served under its new name: the same table, its rows and its grant.
    fx.envs.configure("prod", None, Some(vec!["Db<links>".into()]), None, "human:morgan", None).await.unwrap();
    edit(&mut fx.envs, &V1.replace("{Db}", "{Db<links>}"), vec![]).await;
    edit(&mut fx.envs, "", vec![("links".into(), "archive".into())]).await;
    let (h, _) = ns(&mut fx.envs).await;
    let r = fx.envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let tables = r.evidence.tables.clone().unwrap();
    assert_eq!((tables.len(), &tables[0]["name"], &tables[0]["called"]), (1, &"links".into(), &"archive".into()));
    assert!(format_evidence(&r.evidence).contains("  table archive (kept as links): rows Link "), "{}", format_evidence(&r.evidence));
    refresh(&c, &base).await;
    assert_eq!(json(c.get(format!("{base}/links/a"))).await, serde_json::json!({ "url": "https://a", "hits": 0 }));

    // A new `links` needs a grant of its own, by a name of its own, and starts empty.
    let counted = "table links: Table<Text, Link>\nfn count(): Int / {Db<links>} { Table.count(links) }";
    edit(&mut fx.envs, counted, vec![]).await;
    let (with_new, _) = ns(&mut fx.envs).await;
    let e = fx.envs.promote("prod", &with_new, "human:morgan", PromoteOptions::default()).await.err().unwrap();
    assert!(e.text.ends_with("GET /count needs Db<links~2> (the table `links`), which prod does not grant"), "{}", e.text);
    let (evidence, ..) = fx.envs.evaluate("prod", &with_new, &PromoteOptions::default()).await.unwrap();
    let said = format_evidence(&evidence);
    assert!(said.contains("--grant 'Db<links~2>'`"), "{said}");
    assert!(said.contains("  effects POST /links/:code: {Db<links> (the table `archive`)}\n"), "{said}");
    assert!(said.contains("  effects GET /count: {Db<links~2> (the table `links`)}  (+Db<links~2> -Db<links>)\n"), "{said}");
    fx.envs.configure("prod", None, Some(vec!["Db<links>".into(), "Db<links~2>".into()]), None, "human:morgan", None).await.unwrap();
    fx.envs.promote("prod", &with_new, "human:morgan", PromoteOptions::default()).await.unwrap();
    refresh(&c, &base).await;
    assert_eq!(text(&c, c.get(format!("{base}/count"))).await, "0");
    assert_eq!(json(c.get(format!("{base}/links/a"))).await["url"], "https://a");

    // A table that goes out of use is named, and so is one that comes back with its rows.
    edit(&mut fx.envs, "fn count(): Int / {Db<archive>} { Table.count(archive) }", vec![]).await;
    let (without, _) = ns(&mut fx.envs).await;
    let r = fx.envs.promote("prod", &without, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(r.evidence.left, [LeftTable { table: "links~2".into(), called: Some("links".into()) }]);
    let said = format_evidence(&r.evidence);
    assert!(said.contains("  table links (kept as links~2) is not used any more; its rows stay in the database"), "{said}");
    let r = fx.envs.promote("prod", &with_new, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert!(r.evidence.left.is_empty());
    let said = format_evidence(&r.evidence);
    assert!(said.contains("  table links (kept as links~2): rows Link ") && said.contains(", used again with the rows it held before"), "{said}");
    // A rollback says the same of the tables it changes between.
    let (back, _) = fx.envs.get("prod").await.unwrap().unwrap();
    fx.envs.rollback("prod", None, "human:morgan", None).await.unwrap();
    let (now, _) = fx.envs.get("prod").await.unwrap().unwrap();
    assert_ne!(now.ns, back.ns);
    let body = fx.store.get(&format!("evidence/{}", now.evidence.unwrap())).await.unwrap().unwrap().body;
    let evidence: Evidence = serde_json::from_str(&body).unwrap();
    assert_eq!(evidence.left, [LeftTable { table: "links~2".into(), called: Some("links".into()) }]);
    srv.stop().await;
}

#[tokio::test]
async fn one_table_under_two_names_is_not_promoted() {
    // As older builds let it be, or two branches that each renamed the table.
    let mut fx = setup().await;
    let (_, mut m) = ns(&mut fx.envs).await;
    let links = m["links"].clone();
    m.insert("archive".into(), links);
    let h = fx.envs.cb.put_ns(&m);
    fx.envs.cb.flush().await.unwrap();
    let (evidence, ..) = fx.envs.evaluate("prod", &h, &PromoteOptions::default()).await.unwrap();
    assert_eq!(
        evidence.blocked,
        [
            "table archive: `archive` and `links` are names of one table here, so what one writes the others read; save the one that should be a new, empty table again (`shadow view links | shadow save -`), or delete the one that isn't used"
        ]
    );
}
