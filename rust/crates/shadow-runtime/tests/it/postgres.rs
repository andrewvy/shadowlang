//! shadowlang/postgres (rust/crates/shadow-libs/libs/postgres/postgres.shd): the Postgres wire protocol in pure
//! Shadowlang over the Net effect. Runs against a real server named by
//! SHADOW_TEST_POSTGRES=127.0.0.1:5432, with a role `trusty` (trust sign-in, owning a
//! database of the same name) and a role `shadow` with password `secretpw` that signs in with
//! SCRAM; skipped when unset.

use serde_json::{Value as J, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::net::NetSockets;
use shadow_runtime::{CodebaseDefs, Defs, EffectHandler, Runtime, RuntimeOptions, TestHandler, Value, to_json};
use shadow_store::MemoryStore;
use std::sync::Arc;

struct NetHandler {
    test: TestHandler,
    net: NetSockets,
}

impl EffectHandler for NetHandler {
    fn perform(&self, op: &str, args: &[Value]) -> Result<Value, shadow_runtime::Error> {
        if op.starts_with("Net.") { self.net.perform(op, args) } else { self.test.perform(op, args) }
    }
}

fn app(addr: &str) -> String {
    format!(
        r#"
origin db = "tcp://{addr}"

fn settings(user: Text): pg.Settings {{ pg.Settings {{ user, password: "", database: user, tls: Prefer }} }}

fn roundTrip(): Result<List<List<pg.V>>, Text> / {{Net, Random}} {{
  let c = pg.connect(db, settings("trusty"))?;
  let a = pg.query(c, "create temporary table t (id int primary key, name text, note text)", [])?;
  let b = pg.query(a.conn, "insert into t values ($1, $2, $3), ($4, $5, $6)", [Some("1"), Some("ada"), None, Some("2"), Some("grace é😀"), Some("it's; drop table t")])?;
  let r = pg.query(b.conn, "select id, name, note from t where id >= $1 order by id", [Some("1")])?;
  let c2 = pg.ping(r.conn)?;
  pg.close(c2);
  Ok(r.value.rows)
}}

fn tagAndColumns(): Result<Text, Text> / {{Net, Random}} {{
  let c = pg.connect(db, settings("trusty"))?;
  let r = pg.query(c, "select 1 as one, 'x'::text as two", [])?;
  pg.close(r.conn);
  Ok("${{r.value.tag}} ${{Text.join(List.map(r.value.columns, fn(c) => "${{c.name}}:${{Int.toText(c.oid)}}"), ",")}}")
}}

fn badSql(): Result<Text, Text> / {{Net, Random}} {{
  let c = pg.connect(db, settings("trusty"))?;
  let r = pg.query(c, "select * from nowhere", []);
  match r {{
    Ok(_) => Ok("no error"),
    Err(e) => {{
      // The connection is still usable after an error.
      let again = pg.query(c, "select 2", [])?;
      pg.close(again.conn);
      Err(e)
    }}
  }}
}}

fn scram(): Result<Text, Text> / {{Net, Random}} {{
  let c = pg.connect(db, pg.Settings {{ user: "shadow", password: "secretpw", database: "postgres", tls: Prefer }})?;
  let r = pg.query(c, "select current_user", [])?;
  pg.close(r.conn);
  match Option.andThen(List.get(r.value.rows, 0), fn(row) => List.get(row, 0)) {{
    Some(VText(user)) => Ok(user),
    _ => Err("no user"),
  }}
}}

fn wrongPassword(): Result<Text, Text> / {{Net, Random}} {{
  let c = pg.connect(db, pg.Settings {{ user: "shadow", password: "nope", database: "postgres", tls: Prefer }})?;
  Ok("signed in")
}}

fn manyRows(): Result<Int, Text> / {{Net, Random}} {{
  let c = pg.connect(db, settings("trusty"))?;
  let r = pg.query(c, "select g, repeat('x', 200) from generate_series(1, 2000) g", [])?;
  pg.close(r.conn);
  Ok(List.length(r.value.rows))
}}
"#
    )
}

async fn defs_for(src: &str) -> (Arc<dyn Defs>, std::collections::HashMap<String, String>) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for s in [std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../shadow-libs/libs/postgres/postgres.shd")).unwrap(), src.to_string()] {
        let req = EditRequest { source: Some(s), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        if let Err(e) = cb.edit("main", &req).await {
            panic!("{e}");
        }
    }
    let h = cb.ns_hash_of("main").await.unwrap();
    let ns = cb.get_ns(&h).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let names = ns.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    (CodebaseDefs::new(cb), names)
}

async fn run(defs: &Arc<dyn Defs>, h: String, compiled: bool) -> (J, i64) {
    let defs = defs.clone();
    tokio::task::spawn_blocking(move || {
        let handler = Arc::new(NetHandler { test: TestHandler::new(Some(defs.clone())), net: NetSockets::default() });
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: Some(5_000_000) }).compiled(compiled);
        let out = match rt.call(&h, vec![]) {
            Ok(v) => to_json(&v),
            Err(e) => json!({"error": e.message()}),
        };
        (out, 5_000_000 - rt.fuel_left())
    })
    .await
    .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_shadowlang_driver_speaks_postgres() {
    let Ok(addr) = std::env::var("SHADOW_TEST_POSTGRES") else {
        eprintln!("skipped: set SHADOW_TEST_POSTGRES=host:port to run against a Postgres server");
        return;
    };
    let (defs, n) = defs_for(&app(&addr)).await;
    for compiled in [false, true] {
        let (r, _) = run(&defs, n["roundTrip"].clone(), compiled).await;
        assert_eq!(r["c"], "Ok", "{r}");
        assert_eq!(
            r["a"][0],
            json!([
                [{"$":"ctor","c":"VInt","a":[1]}, {"$":"ctor","c":"VText","a":["ada"]}, {"$":"ctor","c":"VNull","a":[]}],
                [{"$":"ctor","c":"VInt","a":[2]}, {"$":"ctor","c":"VText","a":["grace \u{e9}\u{1f600}"]}, {"$":"ctor","c":"VText","a":["it's; drop table t"]}]
            ]),
            "{r}"
        );
        let (r, _) = run(&defs, n["tagAndColumns"].clone(), compiled).await;
        assert_eq!(r, json!({"$":"ctor","c":"Ok","a":["SELECT 1 one:23,two:25"]}));
        let (r, _) = run(&defs, n["badSql"].clone(), compiled).await;
        assert_eq!(r, json!({"$":"ctor","c":"Err","a":["ERROR 42P01: relation \"nowhere\" does not exist"]}));
        let (r, fuel) = run(&defs, n["scram"].clone(), compiled).await;
        assert_eq!(r, json!({"$":"ctor","c":"Ok","a":["shadow"]}), "{r}");
        eprintln!("SCRAM sign-in (compiled: {compiled}): {fuel} steps");
        let (r, _) = run(&defs, n["wrongPassword"].clone(), compiled).await;
        assert!(r["a"][0].as_str().unwrap().contains("28P01"), "{r}");
        let (r, fuel) = run(&defs, n["manyRows"].clone(), compiled).await;
        assert_eq!(r, json!({"$":"ctor","c":"Ok","a":[2000]}));
        eprintln!("2000 rows of 200 bytes (compiled: {compiled}): {fuel} steps");
    }
}
