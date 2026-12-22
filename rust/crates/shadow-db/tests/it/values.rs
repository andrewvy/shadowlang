//! What a program puts in a table comes back as it was, on every kind of table, or is refused on
//! every kind.

use crate::common::{self, DRIVERS};
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_db::{SqlTables, open_database};
use shadow_runtime::eval::{EffectHandler, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{CodebaseDefs, TestHandler};
use shadow_runtime::tables::block_on;
use shadow_runtime::value::show_value;
use shadow_store::MemoryStore;
use std::sync::Arc;

const APP: &str = r#"
type Page = { title: Text, meta: Json, tags: List<Text> }
table pages: Table<Text, Page>

fn json(t: Text): Json { Option.withDefault(Json.parse(t), Json.from("not JSON")) }
fn page(): Page { Page { title: "\u{FEFF}Hi", meta: json("{\"b\": 1, \"a\": {\"d\": [1, 2], \"c\": \"\u{FEFF}\"}}"), tags: ["\u{FEFF}", ""] } }

// A byte order mark is a character like any other.
fn marked(): List<Bool> / {Db} {
  Table.put(pages, "\u{FEFF}k", page());
  let found = List.map(Table.keys(pages), fn(k) => Table.get(pages, k));
  [found == [Some(page())], Table.keys(pages) == ["\u{FEFF}k"], Table.get(pages, "k") == None]
}

// The names in a Json value have no order: a database may keep one of its own.
fn swapped(): List<Bool> / {Db} {
  Table.put(pages, "a", page());
  let next = Page { meta: json("{\"a\": 1, \"b\": 1}"), ..page() };
  let first = Table.swap(pages, "a", Some(page()), Some(next));
  let again = Table.swap(pages, "a", Some(page()), Some(next));
  let named = Table.get(pages, "a") == Some(Page { meta: json("{\"b\": 1, \"a\": 1}"), ..page() });
  let other = Table.get(pages, "a") == Some(Page { meta: json("{\"b\": 1, \"a\": 2}"), ..page() });
  [first, again, named, other]
}

// Not every database has text with a NUL character, so no table takes one. No row has such a key.
fn nulKey(): Unit / {Db} { Table.put(pages, "a\u{0}", page()) }
fn nulTitle(): Bool / {Db} { Table.insert(pages, "n", Page { title: "\u{0}", ..page() }) }
fn nulInJson(): Bool / {Db} { Table.swap(pages, "n", None, Some(Page { meta: json("{\"x\": [{\"\\u0000\": 1}]}"), ..page() })) }
fn nulInList(): Unit / {Db} { Table.put(pages, "n", Page { tags: ["a", "b\u{0}c"], ..page() }) }
fn nulRead(): List<Bool> / {Db} {
  Table.put(pages, "n", page());
  Table.delete(pages, "n\u{0}");
  [Table.get(pages, "n\u{0}") == None, Table.getMany(pages, ["n\u{0}", "n"]) == [None, Some(page())], Table.getMany(pages, ["\u{0}"]) == [None]]
}
"#;

fn codebase() -> (Arc<CodebaseDefs>, NsMap) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    block_on(cb.init()).unwrap();
    let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    if let Err(e) = block_on(cb.edit("main", &req)) {
        panic!("{e}");
    }
    let h = block_on(cb.ns_hash_of("main")).unwrap();
    let ns = block_on(cb.get_ns(&h)).unwrap();
    (CodebaseDefs::new(cb), ns)
}

fn come_back(defs: &Arc<CodebaseDefs>, ns: &NsMap, tables: Arc<dyn EffectHandler>, what: &str) {
    let call = |name: &str| {
        let rt = Runtime::new(defs.clone(), RuntimeOptions { handler: tables.clone(), granted: None, fuel: Some(5_000_000) });
        rt.call(&ns[name], vec![]).map(|v| show_value(&v)).map_err(|e| e.message().to_string())
    };
    assert_eq!(call("marked").as_deref(), Ok("[true, true, true]"), "{what}");
    assert_eq!(call("swapped").as_deref(), Ok("[true, false, true, false]"), "{what}");
    for name in ["nulKey", "nulTitle", "nulInJson", "nulInList"] {
        let e = call(name).expect_err(what);
        assert!(e.contains("table pages: ") && e.contains("NUL character"), "{what}, {name}: {e}");
    }
    assert_eq!(call("nulRead").as_deref(), Ok("[true, true, true]"), "{what}");
}

#[test]
fn rows_come_back_as_they_were_put_in() {
    let (defs, ns) = codebase();
    come_back(&defs, &ns, Arc::new(TestHandler::new(Some(defs.clone()))), "memory");
    let dir = tempfile::tempdir().unwrap();
    let on = |url: &str| Arc::new(SqlTables::open(open_database(url, &DRIVERS, None, None).unwrap(), defs.clone(), "prod", None).unwrap());
    come_back(&defs, &ns, on(&common::sqlite_url(&dir)), "sqlite");
    match common::postgres_url() {
        Some(url) => come_back(&defs, &ns, on(&url), "postgres"),
        None => common::skipped(),
    }
}
