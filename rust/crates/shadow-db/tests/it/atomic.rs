//! db.atomic (rust/test-libs/db.shd) on each database, and on tables in memory: the operations inside
//! see each other and go in together, or none does. (races.rs has those that run at once.)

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
  // Read back inside the transaction: its own writes show.
  let left = balance(src);
  if left < 0 { Fail.fail("only ${Int.toText(left + n)} in ${src}") } else { left }
}

fn transfer30(): Result<Int, Text> / {Db} { catch(fn() => db.atomic(fn() => move("ada", "bob", 30))) }
fn transfer500(): Result<Int, Text> / {Db} { catch(fn() => db.atomic(fn() => move("ada", "bob", 500))) }

// The same, said by the answer.
fn pay(n: Int): Result<Int, Text> / {Db, Fail<Text>} {
  db.atomic(fn() => {
    Table.update(accounts, "ada", fn(a) => Option.map(a, fn(x) => Account { balance: x.balance - n, ..x }));
    let left = balance("ada");
    if left < 0 { Err("only ${Int.toText(left + n)} in ada") } else { Ok(left) }
  })
}
fn pay500(): Result<Int, Text> / {Db} { match catch(fn() => pay(500)) { Ok(r) => r, Err(e) => Err(e) } }

// Inside another, only what it did itself is taken back.
fn payOrNote(): List<Bool> / {Db} {
  let r = catch(fn() => db.atomic(fn() => {
    Table.put(accounts, "note", Account { owner: "note", balance: 1 });
    let no = pay(500);
    Table.put(accounts, "note", Account { owner: "note", balance: balance("note") + 1 });
    no
  }));
  let undone = balance("note") == 0 - 1;
  let noted = catch(fn() => db.atomic(fn() => {
    Table.put(accounts, "note", Account { owner: "note", balance: 1 });
    match pay(500) { Err(why) => balance("ada") == 70 && why == "only 70 in ada", Ok(_) => false }
  }));
  let kept = balance("note") == 1;
  Table.delete(accounts, "note");
  [r == Ok(Err("only 70 in ada")), undone, noted == Ok(true), kept]
}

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

// Several writes that a handler sends as one: nothing is written when one of them expects a row that is not there.
fn staleBatch(): List<Bool> / {Db} {
  let ok = handle { Table.delete(accounts, "ada"); Table.swap(accounts, "nobody", Some(Account { owner: "No", balance: 1 }), None) }
  with Db(all: List<DbChange> = []) { write(cs) => resume(true, List.concat(all, cs)), return(_) => Db.write(all) };
  [ok, Table.get(accounts, "ada") != None]
}
"#;

fn codebase() -> (Arc<CodebaseDefs>, NsMap) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    block_on(cb.init()).unwrap();
    common::pin_db(&mut cb);
    let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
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
    assert_eq!(c("pay500"), json!({"$":"ctor","c":"Err","a":["only 70 in ada"]}), "{what}");
    assert_eq!(c("payOrNote"), json!([true, true, true, true]), "{what}");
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
