//! Typed tables in SQLite: one column per field, the same mapping for every
//! database, conversion along migrations, and drivers behind a versioned interface
//! (the server-side tests are in shadow-server/tests/it/sql.rs).

use crate::common;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::ast::Def;
use shadow_db::columns::{TypeEnv, layout_of};

use common::DRIVERS;
use shadow_db::driver::{
    Cmp, DRIVER_API, Database, DriverModule, Expr, Kind, Lock, Order, SqlDriver, SqlValue, Stmt, Why, load_driver, open_database, safe_url, scheme_of,
};
use shadow_db::{SqlTables, read_sql_state};
use shadow_runtime::eval::{Defs, Runtime, RuntimeOptions};
use shadow_runtime::handlers::CodebaseDefs;
use shadow_runtime::tables::block_on;
use shadow_runtime::value::Value;
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashSet;
use std::sync::Arc;

pub const V1: &str = r#"
type Link = { url: Text, hits: Int }
table links: Table<Text, Link>

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0 })
}

fn hit(code: Text): Option<Link> / {Db} {
  Table.update(links, code, fn(l: Option<Link>) => Option.map(l, fn(x: Link) => Link { url: x.url, hits: x.hits + 1 }))
}

fn get(code: Text): Option<Link> / {Db} {
  Table.get(links, code)
}

fn count(): Int / {Db} {
  Table.count(links)
}
"#;

pub const V2: &str = r#"
type Link = { url: Text, hits: Int, title: Text }
fn linkFromV1(o: LinkV1): Link { Link { url: o.url, hits: o.hits, title: "" } }
fn linkToV1(l: Link): LinkV1 { LinkV1 { url: l.url, hits: l.hits } }
table links: Table<Text, Link> { from LinkV1 up linkFromV1 down linkToV1 }

fn add(code: Text, url: Text): Bool / {Db} {
  Table.insert(links, code, Link { url: url, hits: 0, title: "new" })
}
"#;

pub struct Fx {
    pub defs: Arc<CodebaseDefs>,
    pub store: Arc<MemoryStore>,
    pub tables: Arc<SqlTables>,
    url: String,
    _dir: Option<tempfile::TempDir>,
}

pub fn edit(defs: &CodebaseDefs, source: &str, renames: Vec<(String, String)>) {
    let mut cb = defs.0.write().unwrap();
    let req = EditRequest { source: Some(source.into()), renames, author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    block_on(cb.edit("main", &req)).unwrap();
}

pub fn ns(defs: &CodebaseDefs) -> NsMap {
    let mut cb = defs.0.write().unwrap();
    let h = block_on(cb.ns_hash_of("main")).unwrap();
    block_on(cb.get_ns(&h)).unwrap()
}

/// The databases a test runs on: SQLite, and Postgres when SHADOW_TEST_POSTGRES names one.
/// Each call makes fresh, empty ones.
pub fn databases() -> Vec<(String, Option<tempfile::TempDir>)> {
    let dir = tempfile::tempdir().unwrap();
    let mut out = vec![(common::sqlite_url(&dir), Some(dir))];
    match common::postgres_url() {
        Some(u) => out.push((u, None)),
        None => common::skipped(),
    }
    out
}

fn setup(src: &str, with_store: bool) -> Fx {
    let dir = tempfile::tempdir().unwrap();
    setup_on(common::sqlite_url(&dir), Some(dir), src, with_store)
}

pub fn setup_on(url: String, dir: Option<tempfile::TempDir>, src: &str, with_store: bool) -> Fx {
    setup_in(url, dir, src, with_store, |_| ())
}

/// The same for an app that pins shadowlang/db.
pub fn setup_with_db(url: String, dir: Option<tempfile::TempDir>, src: &str) -> Fx {
    setup_in(url, dir, src, false, common::pin_db)
}

/// The same for an app that pins std.
pub fn setup_with_std(url: String, dir: Option<tempfile::TempDir>, src: &str) -> Fx {
    setup_in(url, dir, src, false, |cb| {
        block_on(shadow_libs::add_std(cb, "main", "human:a")).unwrap();
    })
}

pub fn setup_in(url: String, dir: Option<tempfile::TempDir>, src: &str, with_store: bool, pins: impl FnOnce(&mut Codebase)) -> Fx {
    let store = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    block_on(cb.init()).unwrap();
    pins(&mut cb);
    let defs = CodebaseDefs::new(cb);
    edit(&defs, src, vec![]);
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let st: Option<Arc<dyn ObjectStore>> = if with_store { Some(store.clone()) } else { None };
    let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", st).unwrap());
    Fx { defs, store, tables, url, _dir: dir }
}

impl Fx {
    fn rt(&self) -> Runtime {
        Runtime::new(self.defs.clone(), RuntimeOptions { handler: self.tables.clone(), granted: Some(HashSet::from(["Db".to_string()])), fuel: None })
    }
    pub fn call(&self, h: &str, args: Vec<Value>) -> Value {
        self.rt().call(h, args).unwrap_or_else(|e| panic!("{}", e.message()))
    }
    /// The message of the error that a call ends in.
    pub fn fails(&self, h: &str) -> String {
        self.rt().call(h, vec![]).unwrap_err().message().to_string()
    }
    pub fn engine(&self) -> &'static str {
        self.tables.engine()
    }
    /// As if the server was started again.
    pub fn restart(&mut self) {
        self.tables = Arc::new(SqlTables::open(self.open(), self.defs.clone(), "prod", None).unwrap());
    }
    /// The same database, as another server opens it.
    pub fn open(&self) -> Box<dyn Database> {
        open_database(&self.url, &DRIVERS, None, None).unwrap()
    }
    /// A second connection to the same database, to look at what the engine wrote.
    pub fn peek(&self) -> Box<dyn SqlDriver> {
        self.open().connect().unwrap()
    }
}

pub fn t(s: &str) -> Value {
    Value::text(s)
}

pub fn columns(db: &mut Box<dyn SqlDriver>, engine: &str, table: &str) -> Vec<String> {
    let sql = if engine == "postgres" {
        format!(
            "SELECT column_name AS name, upper(data_type) AS type, CASE WHEN is_nullable = 'NO' THEN 1 ELSE 0 END AS nn FROM information_schema.columns WHERE table_name = '{table}' ORDER BY ordinal_position"
        )
    } else {
        format!(r#"SELECT name, type, "notnull" AS nn FROM pragma_table_info('{table}') ORDER BY cid"#)
    };
    db.inspect(&sql)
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

pub fn rows(db: &mut Box<dyn SqlDriver>, sql: &str) -> Vec<Vec<SqlValue>> {
    db.inspect(sql).unwrap().into_iter().map(|r| r.into_values().collect()).collect()
}

pub fn fields(v: &Value) -> Vec<(String, String)> {
    let Value::Ctor(c) = v else { panic!("not an option: {v:?}") };
    assert_eq!(&*c.c, "Some", "{v:?}");
    let Value::Rec(f) = &c.a[0] else { panic!("not a record") };
    let mut out: Vec<(String, String)> = f.iter().map(|(k, x)| (k.clone(), format!("{x:?}"))).collect();
    out.sort();
    out
}

pub fn txt(s: &str) -> SqlValue {
    SqlValue::Text(s.into())
}

#[tokio::test(flavor = "multi_thread")]
async fn rows_live_in_a_real_table_one_column_per_field() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, V1, true);
        let n = ns(&fx.defs);
        assert!(fx.call(&n["add"], vec![t("b"), t("https://b")]).truthy());
        assert!(fx.call(&n["add"], vec![t("a"), t("https://a")]).truthy());
        assert!(!fx.call(&n["add"], vec![t("a"), t("https://other")]).truthy());
        fx.call(&n["hit"], vec![t("a")]);
        assert_eq!(fields(&fx.call(&n["get"], vec![t("a")])), vec![("hits".into(), "1".into()), ("url".into(), "\"https://a\"".into())]);
        assert_eq!(fx.call(&n["count"], vec![]).as_int(), Some(2));
        let mut db = fx.peek();
        let int = if fx.engine() == "postgres" { "BIGINT" } else { "INTEGER" };
        assert_eq!(columns(&mut db, fx.engine(), "links"), ["key TEXT NOT NULL".to_string(), format!("hits {int} NOT NULL"), "url TEXT NOT NULL".to_string()]);
        assert_eq!(
            rows(&mut db, "SELECT key, url, hits FROM links ORDER BY key"),
            vec![vec![txt("a"), txt("https://a"), SqlValue::Int(1)], vec![txt("b"), txt("https://b"), SqlValue::Int(0)]]
        );
        // nothing in the store but what promote needs to know
        assert!(fx.store.list("data/prod/t/").await.unwrap().is_empty());
        let state = read_sql_state(fx.store.as_ref(), "prod").await.unwrap().expect("the engine reports its tables");
        assert_eq!(state.engine, fx.engine());
        assert_eq!(state.tables["links"].shape, n["Link"]);
        assert_eq!(state.tables["links"].key, "Text");
    }
}

/// A library's table goes by the library's name in the database, through a migration too.
#[tokio::test(flavor = "multi_thread")]
async fn a_librarys_table_carries_its_name() {
    for (url, dir) in databases() {
        let name = |cb: &mut Codebase| {
            let mut named = |_: &mut Codebase, base: &shadow_codebase::DocMap| {
                let mut m = base.clone();
                m.lib = Some("acme/short-links".into());
                Ok(m)
            };
            block_on(cb.update_docs("main", &mut named)).unwrap();
        };
        let fx = setup_in(url, dir, V1, true, name);
        let n = ns(&fx.defs);
        fx.call(&n["add"], vec![t("a"), t("https://a")]);
        fx.call(&n["hit"], vec![t("a")]);
        let all = "SELECT * FROM acme_short_links_links";
        assert_eq!(rows(&mut fx.peek(), all), [[txt("a"), SqlValue::Int(1), txt("https://a")]]);

        edit(&fx.defs, "type Link = { url: Text, hits: Int, title: Text }", vec![]);
        edit(&fx.defs, "", vec![(n["Link"].clone(), "LinkV1".into())]);
        edit(&fx.defs, V2, vec![]);
        let n = ns(&fx.defs);
        let steps = fx.tables.prepare(&IndexMap::from([("POST /add".to_string(), n["add"].clone())]), "", &[], &[]).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(rows(&mut fx.peek(), all), [[txt("a"), SqlValue::Int(1), txt(""), txt("https://a")]]);
        fx.call(&n["add"], vec![t("b"), t("https://b")]);
        assert_eq!(rows(&mut fx.peek(), all).len(), 2);
        let state = read_sql_state(fx.store.as_ref(), "prod").await.unwrap().unwrap();
        assert_eq!(state.tables.keys().collect::<Vec<_>>(), ["acme/short-links.links"]);
    }
}

/// Postgres cuts names after 63 bytes: a longer one ends in a hash, always the same.
#[test]
fn a_librarys_long_table_names_stay_apart() {
    use shadow_lang::core::sql_name;
    assert_eq!(sql_name("acme/short-links.links~2"), "acme_short_links_links~2");
    assert_eq!(sql_name("links"), "links");
    let long = |end: &str| sql_name(&format!("acme-international/organization-accounts.invitations_waiting_{end}")).into_owned();
    let (a, b) = (long("sent"), long("read"));
    assert!(a != b && a.len() == 63 && b.len() == 63, "{a} {b}");
    assert_eq!(a, "acme_international_organization_accounts_invitatio_9bf944cd5a69");
}

/// Nothing is lost with an empty table, so any change goes in without a migration.
#[test]
fn an_empty_table_is_made_again_with_other_keys_too() {
    let app = |key: &str, more: &str, with: &str| {
        format!(
            "type Todo = {{ title: Text{more} }}\ntable todos: Table<{key}, Todo>\nfn add(k: {key}): Bool / {{Db}} {{ Table.insert(todos, k, Todo {{ title: \"x\"{with} }}) }}"
        )
    };
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app("Int", "", ""), false);
        let serve = || {
            let entries: IndexMap<String, String> = ns(&fx.defs).iter().map(|(n, h)| (n.clone(), h.clone())).collect();
            let steps = fx.tables.prepare(&entries, "", &[], &[]).map_err(|e| e.message())?;
            Ok::<_, String>(steps.iter().map(|s| s.action).collect::<Vec<_>>())
        };
        let rows = |most: usize| fx.tables.rows_up_to(most).unwrap().into_iter().collect::<Vec<_>>();
        assert_eq!(serve().unwrap(), ["created"]);
        assert_eq!(rows(3), [("todos".to_string(), 0)]);
        edit(&fx.defs, &app("Text", ", rank: Int", ", rank: 1"), vec![]);
        assert_eq!(serve().unwrap(), ["recreated"], "{}", fx.engine());
        for (k, counted) in [("a", 1), ("b", 2), ("c", 3), ("d", 3)] {
            assert!(fx.call(&ns(&fx.defs)["add"], vec![t(k)]).truthy());
            assert_eq!(rows(3)[0].1, counted);
        }
        edit(&fx.defs, &app("Int", ", rank: Int", ", rank: 1"), vec![]);
        assert_eq!(serve().unwrap_err(), "table todos has Text keys, and this version uses Int keys; a table's key type cannot change");
        assert_eq!(rows(9)[0].1, 4);
    }
}

/// The type of an empty table's keys may change. What runs on the version before then gets no key
/// of the new type, and the new version none of what the engine remembers of the old one.
#[test]
fn keys_are_of_the_type_that_the_code_says() {
    let app = |key: &str, more: &str| {
        format!(
            "table notes: Table<{key}, Text>\nfn put(k: {key}): Unit / {{Db}} {{ Table.put(notes, k, \"x\") }}\nfn get(k: {key}): Option<Text> / {{Db}} {{ Table.get(notes, k) }}\nfn both(k: {key}): List<{key}> / {{Db}} {{ Table.atomic(fn() => {{ Table.insert(notes, k, \"y\"); Table.keys(notes) }}) }}\nfn keys(): List<{key}> / {{Db}} {{ {more}Table.keys(notes) }}"
        )
    };
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, &app("Int", ""), false);
        let serve = || {
            let entries: IndexMap<String, String> = ns(&fx.defs).iter().map(|(n, h)| (n.clone(), h.clone())).collect();
            fx.tables.prepare(&entries, "", &[], &[]).unwrap_or_else(|e| panic!("{}", e.message()))[0].action
        };
        assert_eq!(serve(), "created");
        let before = ns(&fx.defs);
        assert_eq!(shadow_runtime::show_value(&fx.call(&before["keys"], vec![])), "[]");
        edit(&fx.defs, &app("Text", ""), vec![]);
        assert_eq!(serve(), "recreated");
        let now = ns(&fx.defs);
        fx.call(&now["put"], vec![t("a")]);
        assert!(fx.call(&now["get"], vec![t("a")]).is_ctor("Some"));
        let said = "table notes now has Text keys, and this code uses Int keys; it is running on a version older or newer than the one served";
        for f in ["keys", "get", "put", "both"] {
            let args = if f == "keys" { vec![] } else { vec![Value::Int(1)] };
            let e = fx.rt().call(&before[f], args).map(|v| shadow_runtime::show_value(&v)).map_err(|e| e.message());
            assert_eq!(e, Err(said.to_string()), "{f} on {}", fx.engine());
        }
        assert_eq!(shadow_runtime::show_value(&fx.call(&now["both"], vec![t("b")])), r#"["a", "b"]"#);
    }
}

#[test]
fn concurrent_inserts_and_updates_on_one_row_never_lose_a_write() {
    for (url, dir) in databases() {
        let fx = Arc::new(setup_on(url, dir, V1, false));
        let n = ns(&fx.defs);
        let wins: Vec<bool> = (0..10)
            .map(|i| {
                let (fx, h) = (fx.clone(), n["add"].clone());
                std::thread::spawn(move || fx.call(&h, vec![t("race"), t(&format!("https://{i}"))]).truthy())
            })
            .collect::<Vec<_>>()
            .into_iter()
            .map(|j| j.join().unwrap())
            .collect();
        assert_eq!(wins.iter().filter(|w| **w).count(), 1);
        let hits: Vec<_> = (0..20)
            .map(|_| {
                let (fx, h) = (fx.clone(), n["hit"].clone());
                std::thread::spawn(move || fx.call(&h, vec![t("race")]))
            })
            .collect();
        for j in hits {
            j.join().unwrap();
        }
        assert!(fields(&fx.call(&n["get"], vec![t("race")])).contains(&("hits".into(), "20".into())));
        if fx.engine() == "postgres" {
            // requests that write different rows run side by side on pooled connections, not in turn on one
            std::thread::scope(|s| {
                for i in 0..10 {
                    let (fx, h) = (&fx, &n["add"]);
                    s.spawn(move || assert!(fx.call(h, vec![t(&format!("own{i}")), t("https://own")]).truthy()));
                }
            });
            let open = rows(&mut fx.peek(), "SELECT count(*)::text AS n FROM pg_stat_activity WHERE datname = current_database()");
            let SqlValue::Text(n) = &open[0][0] else { panic!("{open:?}") };
            assert!(n.parse::<i64>().unwrap() > 2, "only {n} connections were open");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn types_map_to_columns_the_same_way_for_every_database_and_values_round_trip() {
    let src = r#"
type Status = Open | Closed(Text) | Moved(Int, Text)
type Who = { name: Text, admin: Bool }
type Issue = { title: Text, votes: Int, done: Bool, due: Option<Int>, note: Option<Text>, tags: List<Text>, status: Status, by: Who, extra: Json, raw: Bytes, maybe: Option<List<Int>> }
table issues: Table<Int, Issue>
table notes: Table<Text, Text>
fn mk(): Issue / {} {
  Issue { title: "t", votes: 2, done: true, due: None, note: Some("n"), tags: ["a", "b"], status: Moved(3, "x"), by: Who { name: "s", admin: false }, extra: Option.withDefault(Json.parse("{\"k\": [1, null]}"), Json.from(0)), raw: Bytes.fromText("hi"), maybe: Some([1]) }
}
fn save(): Unit / {Db} { Table.put(issues, 7, mk()); Table.put(notes, "k", "v") }
fn load(): Bool / {Db} { Table.get(issues, 7) == Some(mk()) && Table.rows(notes) == ["v"] }
fn many(): Bool / {Db} { Table.getMany(issues, [8, 7, 7]) == [None, Some(mk()), Some(mk())] && Table.getMany(notes, ["k", "x"]) == [Some("v"), None] && Table.getMany(notes, []) == [] }
"#;
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, src, false);
        let n = ns(&fx.defs);
        fx.call(&n["save"], vec![]);
        assert!(fx.call(&n["load"], vec![]).truthy(), "the row reads back equal on {}", fx.engine());
        assert!(fx.call(&n["many"], vec![]).truthy(), "Table.getMany reads rows by key, in the keys' order");
        let mut db = fx.peek();
        let pg = fx.engine() == "postgres";
        let (int, json, bytes, boolean) = if pg { ("BIGINT", "JSONB", "BYTEA", "BOOLEAN") } else { ("INTEGER", "TEXT", "BLOB", "INTEGER") };
        // fields in name order: a record's field order is not part of its type
        assert_eq!(
            columns(&mut db, fx.engine(), "issues"),
            [
                format!("key {int} NOT NULL"),
                format!("by {json} NOT NULL"),
                format!("done {boolean} NOT NULL"),
                format!("due {int}"),
                format!("extra {json} NOT NULL"),
                format!("maybe {json}"),
                "note TEXT".into(),
                format!("raw {bytes} NOT NULL"),
                format!("status {json} NOT NULL"),
                format!("tags {json} NOT NULL"),
                "title TEXT NOT NULL".into(),
                format!("votes {int} NOT NULL"),
            ]
        );
        // plain JSON other tools can read (Postgres keeps JSONB in a form of its own: compare values)
        let row = db.inspect("SELECT * FROM issues").unwrap().remove(0);
        let j = |k: &str| match &row[k] {
            SqlValue::Text(s) => serde_json::from_str::<serde_json::Value>(s).unwrap(),
            other => panic!("{k} is {other:?}"),
        };
        assert_eq!(j("tags"), serde_json::json!(["a", "b"]));
        assert_eq!(j("status"), serde_json::json!({"Moved": [3, "x"]}));
        assert_eq!(j("by"), serde_json::json!({"admin": false, "name": "s"}));
        assert_eq!(j("extra"), serde_json::json!({"k": [1, null]}));
        if !pg {
            assert_eq!(row["tags"], txt(r#"["a","b"]"#));
            assert_eq!(row["by"], txt(r#"{"admin":false,"name":"s"}"#));
        }
        assert_eq!(row["due"], SqlValue::Null);
        assert_eq!(row["raw"], SqlValue::Bytes(b"hi".to_vec()));
        assert_eq!(columns(&mut db, fx.engine(), "notes"), ["key TEXT NOT NULL", "value TEXT NOT NULL"]);
    }
    let fx = setup(src, false);
    let n = ns(&fx.defs);
    // the same layout as Postgres DDL
    let env = TypeEnv::new(fx.defs.clone());
    let d = fx.defs.get(&n["issues"]).unwrap();
    let Def::Table(d) = &*d else { panic!("issues is a table") };
    env.load(&d.row).unwrap();
    assert_eq!(
        {
            let l = layout_of(&env, &d.key, &d.row).unwrap();
            shadow_db_postgres::render(&Stmt::Create { table: "issues".into(), columns: l.specs(), key: vec![l.key.name.clone()], if_missing: false })
                .unwrap()
                .remove(0)
                .0
        },
        "CREATE TABLE \"issues\" (\n  \"key\" BIGINT PRIMARY KEY NOT NULL,\n  \"by\" JSONB NOT NULL,\n  \"done\" BOOLEAN NOT NULL,\n  \"due\" BIGINT,\n  \"extra\" JSONB NOT NULL,\n  \"maybe\" JSONB,\n  \"note\" TEXT COLLATE \"C\",\n  \"raw\" BYTEA NOT NULL,\n  \"status\" JSONB NOT NULL,\n  \"tags\" JSONB NOT NULL,\n  \"title\" TEXT COLLATE \"C\" NOT NULL,\n  \"votes\" BIGINT NOT NULL\n)"
    );
}

/// SQLite doesn't tell `key` from `Key`.
#[test]
fn the_key_has_a_column_of_its_own_whatever_the_fields_are_called() {
    let src = r#"
type Part = { Key: Text, key_: Int }
table parts: Table<Int, Part>
fn save(): Unit / {Db} { Table.put(parts, 7, Part { Key: "a", key_: 1 }) }
fn load(): Bool / {Db} { Table.get(parts, 7) == Some(Part { Key: "a", key_: 1 }) }
"#;
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, src, false);
        let n = ns(&fx.defs);
        fx.call(&n["save"], vec![]);
        assert!(fx.call(&n["load"], vec![]).truthy(), "the row reads back equal on {}", fx.engine());
        let int = if fx.engine() == "postgres" { "BIGINT" } else { "INTEGER" };
        let has = columns(&mut fx.peek(), fx.engine(), "parts");
        assert_eq!(has, [format!("key__ {int} NOT NULL"), "Key TEXT NOT NULL".into(), format!("key_ {int} NOT NULL")]);
    }
}

const COUNTS: &str = r#"
type Count = { n: Int, maybe: Option<Int>, all: List<Int>, any: Json }
table counts: Table<Int, Count>
table totals: Table<Text, Int>
fn count(n: Int): Count { Count { n: n, maybe: Some(n), all: [n, 1], any: Json.from([n]) } }
fn save(n: Int): Unit / {Db} { Table.put(counts, n, count(n)); Table.put(totals, "k", n) }
fn load(n: Int): Bool / {Db} { Table.get(counts, n) == Some(count(n)) && Table.getMany(counts, [n]) == [Some(count(n))] && Table.get(totals, "k") == Some(n) }
fn saved(): Int / {Db} { List.length(Table.rows(counts)) }
"#;

#[test]
fn an_int_keeps_every_digit_as_a_key_a_field_and_in_json() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, COUNTS, false);
        let ns = ns(&fx.defs);
        let ints = [9_007_199_254_740_992, 9_007_199_254_740_993, i64::MAX, i64::MIN];
        for n in ints {
            fx.call(&ns["save"], vec![Value::Int(n)]);
            assert!(fx.call(&ns["load"], vec![Value::Int(n)]).truthy(), "{n} on {}", fx.engine());
        }
        assert!(matches!(fx.call(&ns["saved"], vec![]), Value::Int(4)), "each is a row of its own on {}", fx.engine());
    }
}

#[test]
fn a_type_inside_itself_has_arguments_of_its_own() {
    let src = r#"
type Two<a, b> = { x: a, y: b, next: Option<Two<b, a>> }
table twos: Table<Text, Two<Int, Text>>
fn two(): Two<Int, Text> { Two { x: 1, y: "a", next: Some(Two { x: "b", y: 2, next: Some(Two { x: 3, y: "c", next: None }) }) } }
fn save(): Unit / {Db} { Table.put(twos, "k", two()) }
fn load(): Bool / {Db} { Table.get(twos, "k") == Some(two()) }
"#;
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, src, false);
        let ns = ns(&fx.defs);
        fx.call(&ns["save"], vec![]);
        assert!(fx.call(&ns["load"], vec![]).truthy(), "the row reads back equal on {}", fx.engine());
    }
}

/// Each branch is two levels of JSON.
const TREES: &str = r#"
type Tree = Leaf | Branch(Int, Tree)
type Page = { tree: Tree, title: Text }
table pages: Table<Text, Page>
fn page(n: Int): Page { Page { tree: List.fold(List.range(0, n), Leaf, fn(t: Tree, i: Int) => Branch(i, t)), title: "p" } }
fn save(n: Int): Unit / {Db} { Table.put(pages, "k", page(n)) }
fn load(n: Int): Bool / {Db} { Table.get(pages, "k") == Some(page(n)) && Table.rows(pages) == [page(n)] }
"#;

#[test]
fn deep_values_read_back_and_too_deep_ones_are_refused() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, TREES, false);
        let ns = ns(&fx.defs);
        for n in [1, 62, 63, 64, 65, 200, 500] {
            fx.call(&ns["save"], vec![Value::Int(n)]);
            assert!(matches!(fx.call(&ns["load"], vec![Value::Int(n)]), Value::Bool(true)), "{n} on {}", fx.engine());
        }
        let e = fx.rt().call(&ns["save"], vec![Value::Int(501)]).unwrap_err();
        assert_eq!(e.code, "limit");
        assert_eq!(e.message(), "column tree would nest 1002 levels of JSON, and a table keeps at most 1000");
        assert!(matches!(fx.call(&ns["load"], vec![Value::Int(500)]), Value::Bool(true)), "the row is as it was");
    }
}

/// How Postgres would run a statement as the driver writes it, with reading a whole table priced
/// out: a table this small would otherwise be read whole even where an index serves.
pub fn pg_plan(db: &mut Box<dyn SqlDriver>, s: &Stmt) -> String {
    let (text, params) = shadow_db_postgres::render(s).unwrap().remove(0);
    let sql = params.iter().enumerate().rev().fold(text, |sql, (i, p)| sql.replace(&format!("${}", i + 1), &format!("'{}'", p.as_deref().unwrap())));
    db.inspect("SET enable_seqscan = off").unwrap();
    rows(db, &format!("EXPLAIN (COSTS OFF) {sql}"))
        .into_iter()
        .map(|r| if let SqlValue::Text(l) = &r[0] { l.clone() } else { panic!("{r:?}") })
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn postgres_finds_a_text_key_through_its_index() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let fx = setup_on(url, None, V1, false);
    let n = ns(&fx.defs);
    fx.call(&n["add"], vec![t("a"), t("https://a")]);
    let mut db = fx.peek();
    let read = |op: Cmp, order: Vec<Order>| Stmt::Select {
        table: "links".into(),
        columns: vec!["url".into()],
        cond: Expr::Cmp { col: "key".into(), kind: Kind::Text, op, value: txt("a") },
        order,
        limit: None,
        offset: 0,
    };
    let by_key = |op: Cmp| read(op, vec![]);
    for (op, want) in [(Cmp::Eq, "Index Cond: (key = 'a'::text)"), (Cmp::Ge, "Index Cond: (key >= 'a'::text)")] {
        let plan = pg_plan(&mut db, &by_key(op));
        assert!(plan.contains(want), "{plan}");
    }
    // In key order, as a migration and `db.after` read a page at a time: the index has that order.
    db.inspect("SET enable_sort = off").unwrap();
    for desc in [false, true] {
        let plan = pg_plan(&mut db, &read(Cmp::Gt, vec![Order { col: "key".into(), kind: Kind::Text, desc, nullable: false, ranks: vec![] }]));
        assert!(plan.contains("Index Scan") && !plan.contains("Sort"), "{plan}");
    }
    // A table made by an older driver has its key in the database's own collation.
    db.inspect("ALTER TABLE links ALTER COLUMN key TYPE TEXT").unwrap();
    let plan = pg_plan(&mut db, &by_key(Cmp::Eq));
    assert!(plan.contains("Index Cond: (key = 'a'::text)"), "{plan}");
    assert_eq!(fields(&fx.call(&n["hit"], vec![t("a")]))[0], ("hits".into(), "1".into()));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_request_still_on_the_old_version_writes_through_up_never_a_stale_shape() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, V1, false);
        let v1 = ns(&fx.defs);
        edit(&fx.defs, V2, vec![(shadow_core::short_hash(&v1["Link"]), "LinkV1".into())]);
        let v2 = ns(&fx.defs);
        let entries: IndexMap<String, String> = [("add".to_string(), v2["add"].clone()), ("get".to_string(), v2["get"].clone())].into_iter().collect();
        fx.tables.prepare(&entries, "", &[], &[]).unwrap();
        // v1 code runs after the table moved to v2's shape
        assert!(fx.call(&v1["add"], vec![t("late"), t("https://late")]).truthy());
        let mut db = fx.peek();
        assert_eq!(rows(&mut db, "SELECT url, hits, title FROM links"), vec![vec![txt("https://late"), SqlValue::Int(0), txt("")]]);
        assert_eq!(fields(&fx.call(&v1["get"], vec![t("late")])), vec![("hits".into(), "0".into()), ("url".into(), "\"https://late\"".into())]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_database_belongs_to_one_environment() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, V1, false);
        fx.tables.close().unwrap();
        let again = SqlTables::open(open_database(&fx.url, &DRIVERS, None, None).unwrap(), fx.defs.clone(), "dev", None);
        let e = again.err().expect("another environment's database is refused");
        assert_eq!(e.code, "config");
        assert!(e.text.contains("holds the tables of environment prod, not dev"), "{}", e.text);
    }
}

/// A newer version may keep a database in a way that this one would misread.
#[tokio::test(flavor = "multi_thread")]
async fn a_database_in_a_newer_form_is_left_alone() {
    for (url, dir) in databases() {
        let fx = setup_on(url, dir, V1, false);
        let open = || SqlTables::open(open_database(&fx.url, &DRIVERS, None, None).unwrap(), fx.defs.clone(), "prod", None);
        let form = || rows(&mut fx.peek(), "SELECT v FROM _shadow_meta WHERE k = 'format'");
        assert_eq!(form(), vec![vec![txt("1")]]);
        fx.tables.close().unwrap();
        // One that says nothing is from before they said it.
        fx.peek().inspect("DELETE FROM _shadow_meta WHERE k = 'format'").unwrap();
        open().unwrap().close().unwrap();
        assert_eq!(form(), vec![vec![txt("1")]]);

        fx.peek().inspect("UPDATE _shadow_meta SET v = '2' WHERE k = 'format'").unwrap();
        fx.peek().inspect("DROP TABLE _shadow_kept").unwrap();
        let e = open().err().expect("a newer form is refused");
        assert_eq!(e.code, "newer");
        assert!(e.text.contains("is in a form that this version of Shadowlang ("), "{}", e.text);
        assert!(fx.peek().inspect("SELECT * FROM _shadow_kept").is_err(), "nothing was made in it");
    }
}

/// What a transaction did after a statement of it failed isn't kept, and its commit says so.
#[tokio::test(flavor = "multi_thread")]
async fn a_postgres_transaction_that_failed_does_not_commit() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let mut c = db.connect().unwrap();
    let gone = Stmt::Drop { table: "nothing".into(), if_exists: false };
    c.run(&Stmt::Begin { lock: Lock::Setup, isolated: true }).unwrap();
    c.run(&Stmt::Save(1)).unwrap();
    assert!(c.run(&gone).unwrap_err().message.contains("42P01"));
    // A part of it can fail on its own.
    c.run(&Stmt::Undo(1)).unwrap();
    c.run(&Stmt::Commit).unwrap();
    c.run(&Stmt::Begin { lock: Lock::Setup, isolated: true }).unwrap();
    c.run(&gone).unwrap_err();
    let e = c.run(&Stmt::Commit).unwrap_err();
    assert!(e.message.contains("none of it was written") && e.why == Why::Other, "{e:?}");
    assert_eq!(c.inspect("SELECT 1 AS n").unwrap().len(), 1);
}

/// A long result is read in one pass. One too long for the driver's steps is an error, and the
/// connection it was cut off on, where the rest of that result still arrives, isn't asked again.
#[tokio::test(flavor = "multi_thread")]
async fn the_postgres_driver_reads_long_results_and_leaves_a_connection_it_stopped_on() {
    let Some(url) = common::postgres_url() else { return common::skipped() };
    let db = open_database(&url, &DRIVERS, None, None).unwrap();
    let mut c = db.connect().unwrap();
    let got = c.inspect("SELECT g AS n, 'row ' || g AS t FROM generate_series(1, 20000) g").unwrap();
    assert_eq!((got.len(), &got[0]["n"], &got[19_999]["t"]), (20_000, &SqlValue::Int(1), &txt("row 20000")));
    let e = c.inspect("SELECT g AS n FROM generate_series(1, 1000000) g").unwrap_err();
    assert!(e.contains("ran out of fuel"), "{e}");
    let e = c.run(&Stmt::Rollback).unwrap_err().message;
    assert!(e.contains("stopped in an earlier statement"), "{e}");
    drop(c);
    assert_eq!(db.connect().unwrap().inspect("SELECT 1 AS n").unwrap().len(), 1);
}

#[test]
fn drivers_are_separate_crates_behind_a_versioned_interface() {
    let d = load_driver("sqlite:x.db", &DRIVERS, None, None).unwrap();
    assert_eq!(d.name, "sqlite");
    assert_eq!(d.api, DRIVER_API);
    assert_eq!(load_driver("app.sqlite3", &DRIVERS, None, None).unwrap().name, "sqlite");
    // a Windows path is not a URL scheme
    assert_eq!(scheme_of(r"C:\data\app.db").unwrap(), "sqlite");
    // a driver file (and its pin) cannot be loaded; refused rather than ignore a pin
    let e = load_driver("sqlite::memory:", &DRIVERS, Some("drivers/sqlite/index.js"), None).err().unwrap();
    assert!(e.text.contains("cannot load one from a file"), "{}", e.text);
    assert!(load_driver("sqlite::memory:", &DRIVERS, None, Some(&"0".repeat(64))).is_err());
    let e = load_driver("mysql://x", &DRIVERS, None, None).err().unwrap();
    assert!(e.text.contains("no driver for mysql"), "{}", e.text);
    // nothing listens on port 1: the error says where, never the password
    let e = open_database("postgres://user:hunter2@127.0.0.1:1/x", &DRIVERS, None, None).err().unwrap();
    assert!(e.text.contains("could not connect to postgres://127.0.0.1:1/x") && !e.text.contains("hunter2"), "{}", e.text);
    for (url, shown) in [
        ("postgres://user:hunter2@db/x", "postgres://db/x"),
        ("postgres://user@db/x?pool=3", "postgres://db/x?pool=3"),
        // Passwords that should have been escaped.
        ("postgres://user:hun@ter2@db/x", "postgres://db/x"),
        ("postgres://user:hun/ter?2@db/x", "postgres://db/x"),
        ("postgres://db:5432/x", "postgres://db:5432/x"),
        ("sqlite:///srv/me@work/app.db", "sqlite:///srv/me@work/app.db"),
        ("sqlite:app.db", "sqlite:app.db"),
    ] {
        assert_eq!(safe_url(url), shown);
    }
    let e = open_database("postgres://user:hun@ter2@127.0.0.1:1/x", &DRIVERS, None, None).err().unwrap();
    assert!(e.text.contains("could not connect to postgres://127.0.0.1:1/x") && !e.text.contains("ter2"), "{}", e.text);
    // a driver for another interface version is refused
    static OLD: DriverModule = DriverModule { api: 0, name: "old", version: "1", schemes: &["sqlite"], open: |_| Err("never".into()) };
    let e = load_driver("sqlite:x", &[&OLD], None, None).err().unwrap();
    assert!(e.text.contains("speaks driver interface 0"), "{}", e.text);
}
