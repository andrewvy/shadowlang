//! db.atomic (libs/db/db.shd): a Shadowlang handler of the Db core's Db.read and Db.write.
//! Table operations inside it are buffered and sent as one conditional Db.write; SQLite runs
//! that in one transaction, and store tables check every change before writing.

use crate::common;
use shadow_codebase::{Codebase, EditRequest, NsMap};

use common::DRIVERS;
use shadow_db::SqlTables;
use shadow_db::driver::open_database;
use shadow_runtime::eval::{EffectHandler, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{CodebaseDefs, TestHandler};
use shadow_runtime::tables::block_on;
use shadow_runtime::value::to_json;
use shadow_store::MemoryStore;
use std::collections::HashSet;
use std::sync::Arc;

const APP: &str = r#"
type Account = { owner: Text, balance: Int }
table accounts: Table<Text, Account>

fn open(): Unit / {Db} {
  Table.put(accounts, "ada", Account { owner: "Ada", balance: 100 });
  Table.put(accounts, "bob", Account { owner: "Bob", balance: 5 })
}

fn balance(k: Text): Int / {Db} { Option.withDefault(Option.map(Table.get(accounts, k), fn(a) => a.balance), 0 - 1) }

fn move(src: Text, dst: Text, n: Int): Int / {Db, Fail<Text>} {
  Table.update(accounts, src, fn(a) => Option.map(a, fn(x) => Account { balance: x.balance - n, ..x }));
  Table.update(accounts, dst, fn(a) => Option.map(a, fn(x) => Account { balance: x.balance + n, ..x }));
  // Read back inside the transaction: the buffered writes show.
  let left = balance(src);
  if left < 0 { Fail.fail("only ${Int.toText(left + n)} in ${src}") } else { left }
}

fn transfer30(): Result<Int, Text> / {Db} { catch(fn() => db.atomic(fn() => move("ada", "bob", 30))) }
fn transfer500(): Result<Int, Text> / {Db} { catch(fn() => db.atomic(fn() => move("ada", "bob", 500))) }

fn balances(): List<Int> / {Db} { [balance("ada"), balance("bob")] }

// Insert sees the transaction's own rows; a new row and a delete in one go.
fn shuffle(): List<Bool> / {Db} {
  let r = catch(fn() => db.atomic(fn() => {
    let again = Table.insert(accounts, "ada", Account { owner: "x", balance: 0 });
    let fresh = Table.insert(accounts, "cy", Account { owner: "Cy", balance: 1 });
    Table.delete(accounts, "bob");
    let gone = Table.get(accounts, "bob") == None;
    let seen = Table.get(accounts, "cy") != None;
    [again, fresh, gone, seen]
  }));
  match r { Ok(v) => v, Err(e) => [] }
}

fn after(): List<Bool> / {Db} { [Table.get(accounts, "bob") == None, balance("cy") == 1, Table.count(accounts) == 2] }

// The core directly: a batch whose second change expects a row that is not there writes nothing.
fn staleBatch(): List<Bool> / {Db} {
  let t = Table.ref(accounts);
  let ok = Db.write([
    DbChange { table: t, key: Json.from("ada"), expect: ExpectAny, then: ThenDelete },
    DbChange { table: t, key: Json.from("nobody"), expect: ExpectRow(Json.from(1)), then: ThenDelete },
  ]);
  [ok, Table.get(accounts, "ada") != None]
}
"#;

fn source() -> String {
    let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../libs/db/db.shd")).unwrap();
    format!("{lib}\n{APP}\n")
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

fn call(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, name: &str, compiled: bool) -> serde_json::Value {
    // A grant narrowed to the one table covers every core operation on it.
    let granted = HashSet::from(["Db<accounts>".to_string()]);
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: Some(granted), fuel: Some(5_000_000) }).compiled(compiled);
    match rt.call(&ns[name], vec![]) {
        Ok(v) => to_json(&v),
        Err(e) => panic!("{name}: {}", e.message()),
    }
}

fn run_all(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, what: &str, compiled: bool) {
    use serde_json::json;
    let c = |n: &str| call(defs, handler.clone(), ns, n, compiled);
    c("open");
    assert_eq!(c("transfer30"), json!({"$":"ctor","c":"Ok","a":[70]}), "{what}");
    assert_eq!(c("balances"), json!([70, 35]), "{what}");
    // A failure inside the transaction writes nothing, though both updates ran before it.
    assert_eq!(c("transfer500"), json!({"$":"ctor","c":"Err","a":["only 70 in ada"]}), "{what}");
    assert_eq!(c("balances"), json!([70, 35]), "{what}");
    assert_eq!(c("shuffle"), json!([false, true, true, true]), "{what}");
    assert_eq!(c("after"), json!([true, true, true]), "{what}");
    assert_eq!(c("staleBatch"), json!([false, true]), "{what}");
}

#[test]
fn atomic_on_sqlite() {
    let (defs, ns) = codebase();
    for compiled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let url = format!("sqlite:{}", dir.path().join("app.db").display());
        let db = open_database(&url, &DRIVERS, None, None).unwrap();
        let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
        run_all(&defs, tables, &ns, "sqlite", compiled);
    }
}

#[test]
fn atomic_on_postgres() {
    let (defs, ns) = codebase();
    for compiled in [false, true] {
        let Some(url) = common::postgres_url() else { return common::skipped() };
        let db = open_database(&url, &DRIVERS, None, None).unwrap();
        let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
        run_all(&defs, tables, &ns, "postgres", compiled);
    }
}

#[test]
fn atomic_on_store_tables() {
    let (defs, ns) = codebase();
    for compiled in [false, true] {
        let defs_dyn: Arc<dyn shadow_runtime::eval::Defs> = defs.clone();
        let handler = Arc::new(TestHandler::new(Some(defs_dyn)));
        run_all(&defs, handler, &ns, "store tables", compiled);
    }
}
