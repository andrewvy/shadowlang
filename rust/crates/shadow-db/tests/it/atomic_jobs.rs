//! Jobs queued inside db.atomic go in with its writes: queued once, and only if the writes go
//! in. In a SQL database they are rows of `_shadow_jobs`, written in the same transaction; with
//! store tables the runtime queues them once the writes are in. A transaction refuses effects
//! that can't be undone.

use crate::common;
use shadow_codebase::{Codebase, EditRequest, NsMap};

use common::DRIVERS;
use shadow_db::SqlTables;
use shadow_db::driver::open_database;
use shadow_runtime::background::JobEntry;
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

origin hook = "https://hooks.example"

fn notify(who: Text): Unit / {Net} { Http.send(hook, Request.new("POST", "/paid", who)); }

fn pay(): Result<Int, Text> / {Db, Jobs, Net} {
  catch(fn() => db.atomic(fn() => {
    Table.put(accounts, "ada", Account { owner: "Ada", balance: 100 });
    Jobs.enqueue(notify, "ada");
    Jobs.enqueueAt(5000, notify, "bob");
    // The same key twice in one transaction: one job.
    let a = Jobs.enqueueOnce("welcome-cy", notify, "cy");
    let b = Jobs.enqueueOnce("welcome-cy", notify, "cy");
    if a && b { 1 } else { 0 }
  }))
}

// It fails after queueing: nothing is written and no job queued.
fn payFails(): Result<Int, Text> / {Db, Jobs, Net} {
  catch(fn() => db.atomic(fn() => {
    Table.put(accounts, "bob", Account { owner: "Bob", balance: 1 });
    Jobs.enqueue(notify, "bob");
    Fail.fail("no")
  }))
}

// A request sent elsewhere can't be undone: the transaction refuses it.
fn mailInside(): Result<Int, Text> / {Db, Net} {
  catch(fn() => db.atomic(fn() => {
    Table.put(accounts, "cy", Account { owner: "Cy", balance: 1 });
    Http.send(hook, Request.new("POST", "/paid", "cy"));
    1
  }))
}

// Outside a transaction a job is queued as before.
fn plain(): Unit / {Jobs, Net} { Jobs.enqueue(notify, "dee") }

fn owners(): List<Text> / {Db} { List.map(Table.rows(accounts), fn(a) => a.owner) }

// A handler of writes gets a job as a change: it passes the job on, leaves it out, or keeps it for later.
fn passedOn(): Unit / {Db, Jobs, Net} { handle Jobs.enqueue(notify, "eve") with Db { write(cs) => resume(Db.write(cs)) } }
fn leftOut(): Unit / {Db, Jobs, Net} { handle Jobs.enqueue(notify, "eve") with Db { write(cs) => resume(true) } }
fn kept(): Unit / {Db, Jobs, Net} {
  handle { Jobs.enqueueOnce("k", notify, "a"); Table.put(accounts, "eve", Account { owner: "Eve", balance: 0 }); Jobs.enqueueOnce("k", notify, "b"); }
  with Db(all: List<DbChange> = []) { write(cs) => resume(true, List.concat(all, cs)), return(v) => { Db.write(all); v } }
}
// The first try expects an account that is not there.
fn missing(): List<DbChange> / {Db} {
  handle Table.swap(accounts, "nobody", Some(Account { owner: "No", balance: 1 }), None) with Db(all: List<DbChange> = []) { write(cs) => resume(true, cs), return(_) => all }
}
fn secondTry(): List<Bool> / {Db, Jobs, Net} {
  let stale = missing();
  handle { Jobs.enqueue(notify, "eve"); [] } with Db(tries: List<Bool> = []) {
    write(cs) => { let first = Db.write(List.concat(cs, stale)); let second = Db.write(cs); resume(true, [first, second]) },
    return(_) => tries,
  }
}
// It can't say what runs, or with what: not with the parts of another job either.
fn change(f: fn(DbChange) -> DbChange): Unit / {Db, Jobs, Net} {
  handle Jobs.enqueue(notify, "eve") with Db { write(cs) => resume(Db.write(List.map(cs, f))) }
}
fn other(): List<DbChange> / {Db, Jobs, Net} {
  handle Jobs.enqueue(notify, "bob") with Db(all: List<DbChange> = []) { write(cs) => resume(true, cs), return(_) => all }
}
fn changedJob(): Unit / {Db, Jobs, Net} { let all = other(); change(fn(c) => List.fold(all, c, fn(c, o) => DbChange { ..c, then: o.then })) }
fn changedKey(): Unit / {Db, Jobs, Net} { let all = other(); change(fn(c) => List.fold(all, c, fn(c, o) => DbChange { ..c, key: o.key })) }
fn droppedJob(): Unit / {Db, Jobs, Net} { change(fn(c) => DbChange { table: c.table, key: c.key, expect: c.expect, then: ThenDelete }) }
"#;

/// The answer, and the jobs the run queued.
type Ran = (Result<serde_json::Value, String>, usize);

/// What the functions above answer, and how many jobs each queues.
fn jobs_through_a_handler(c: &dyn Fn(&str) -> Ran) {
    let unit = Ok(serde_json::json!(null));
    assert_eq!(c("passedOn"), (unit.clone(), 1));
    assert_eq!(c("leftOut"), (unit.clone(), 0));
    assert_eq!(c("kept"), (unit, 1));
    assert_eq!(c("secondTry"), (Ok(serde_json::json!([false, true])), 1));
    for name in ["changedJob", "changedKey", "droppedJob"] {
        let (r, jobs) = c(name);
        assert!(r.as_ref().is_err_and(|e| e.starts_with("a handler of Db.write changed a job")) && jobs == 0, "{name}: {r:?}");
    }
}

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

/// Run a function. The jobs are counted by the effect events the runtime records.
fn call(defs: &Arc<CodebaseDefs>, handler: Arc<dyn EffectHandler>, ns: &NsMap, name: &str, compiled: bool) -> Ran {
    let granted = HashSet::from(["Db<accounts>".to_string(), "Jobs".to_string(), "Net".to_string()]);
    let rt = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: Some(granted), fuel: Some(5_000_000) }).compiled(compiled);
    let r = rt.call(&ns[name], vec![]).map(|v| to_json(&v)).map_err(|e| e.message().to_string());
    let jobs = rt.events().iter().filter(|e| e.op.starts_with("Jobs.")).count();
    (r, jobs)
}

fn ok(n: i64) -> serde_json::Value {
    serde_json::json!({"$": "ctor", "c": "Ok", "a": [n]})
}

#[test]
fn jobs_go_in_with_the_transaction_on_sqlite() {
    for compiled in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        jobs_in_the_transaction(common::sqlite_url(&dir), compiled);
    }
}

#[test]
fn jobs_go_in_with_the_transaction_on_postgres() {
    for compiled in [false, true] {
        let Some(url) = common::postgres_url() else { return common::skipped() };
        jobs_in_the_transaction(url, compiled);
    }
}

fn jobs_in_the_transaction(url: String, compiled: bool) {
    let (defs, ns) = codebase();
    {
        let db = open_database(&url, &DRIVERS, None, None).unwrap();
        let tables = Arc::new(SqlTables::open(db, defs.clone(), "prod", None).unwrap());
        let c = |n: &str| call(&defs, tables.clone(), &ns, n, compiled);
        assert_eq!(c("pay"), (Ok(ok(1)), 3));
        let queued = tables.queued_jobs(10).unwrap();
        assert_eq!(queued.len(), 3, "{queued:?}");
        let entries: Vec<JobEntry> = queued.iter().map(|(_, j)| serde_json::from_str(j).unwrap()).collect();
        let notify = ns["notify"].clone();
        assert!(entries.iter().all(|e| e.f == notify), "{entries:?}");
        let mut args: Vec<String> = entries.iter().map(|e| format!("{}@{}:{:?}", e.arg, e.at, e.key)).collect();
        args.sort();
        assert_eq!(args, ["\"ada\"@0:None", "\"bob\"@5000:None", "\"cy\"@0:Some(\"welcome-cy\")"]);
        assert!(queued.iter().any(|(id, _)| id == "once:welcome-cy"));

        assert_eq!(c("payFails"), (Ok(serde_json::json!({"$": "ctor", "c": "Err", "a": ["no"]})), 0));
        assert_eq!(tables.queued_jobs(10).unwrap().len(), 3);
        let (r, _) = c("mailInside");
        assert!(r.as_ref().is_err_and(|e| e.contains("Http.send ran inside a transaction")), "{r:?}");
        assert_eq!(c("owners").0, Ok(serde_json::json!(["Ada"])));

        for (id, _) in &queued {
            tables.forget_job(id).unwrap();
        }
        assert!(tables.queued_jobs(10).unwrap().is_empty());

        jobs_through_a_handler(&c);
        let mut args: Vec<String> = tables.queued_jobs(10).unwrap().iter().map(|(_, j)| serde_json::from_str::<JobEntry>(j).unwrap().arg.to_string()).collect();
        args.sort();
        assert_eq!(args, ["\"b\"", "\"eve\"", "\"eve\""]);
    }
}

#[test]
fn jobs_are_queued_after_the_writes_with_store_tables() {
    let (defs, ns) = codebase();
    for compiled in [false, true] {
        let defs_dyn: Arc<dyn shadow_runtime::eval::Defs> = defs.clone();
        let handler = Arc::new(TestHandler::new(Some(defs_dyn)));
        let c = |n: &str| call(&defs, handler.clone(), &ns, n, compiled);
        assert_eq!(c("pay"), (Ok(ok(1)), 3));
        assert_eq!(c("payFails").1, 0);
        let (r, jobs) = c("mailInside");
        assert!(r.is_err() && jobs == 0, "{r:?}");
        assert_eq!(c("owners").0, Ok(serde_json::json!(["Ada"])));
        assert_eq!(c("plain"), (Ok(serde_json::json!(null)), 1));
        jobs_through_a_handler(&c);
    }
}
