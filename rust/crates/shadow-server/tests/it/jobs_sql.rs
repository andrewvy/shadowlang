//! With tables in a SQL database, a job queued inside db.atomic is written in the same
//! transaction as the rows, then handed to the queue by the background runner: a request
//! whose transaction fails queues nothing. What a job is given may nest deep.

use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_db::driver::{DriverModule, SqlDriver, open_database};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP: &str = r#"
type Purchase = { who: Text, paid: Bool }
table orders: Table<Text, Purchase>

fn welcome(id: Text): Unit / {Db} {
  Db.put("welcomed-" ++ id, "yes")
}

type Nest = End | In(Nest)

fn nest(levels: Int, held: Nest): Nest {
  if levels == 0 { held } else { nest(levels - 1, In(held)) }
}

fn levels(n: Nest, seen: Int): Int {
  match n { End => seen, In(held) => levels(held, seen + 1) }
}

fn measure(n: Nest): Unit / {Db} {
  Db.put("measured-" ++ Int.toText(levels(n, 0)), "yes")
}

fn pay(id: Text, body: Text): Response / {Db, Jobs} {
  Jobs.enqueue(measure, nest(400, End));
  let r = catch(fn() => db.atomic(fn() => {
    Table.put(orders, id, Purchase { who: id, paid: true });
    Jobs.enqueue(welcome, id);
    Jobs.enqueue(measure, nest(300, End));
    if body == "fail" { Fail.fail("refused") } else { id }
  }));
  match r { Ok(v) => Response.created(v), Err(e) => Response.ok(e) }
}
"#;

const DRIVERS: [&DriverModule; 1] = [&shadow_db_sqlite::DRIVER];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_queued_in_a_transaction_runs_only_if_it_went_in() {
    let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../../libs/db/db.shd")).unwrap();
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    shadow_libs::blessed::pin_source(&mut cb, "main", "agent:a", "shadowlang/db", "0.1.0", &lib, &["Db"]).await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes: IndexMap<String, String> = [("POST /pay/:id".to_string(), "pay".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), Some(vec!["Db".into(), "Jobs".into()]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();

    let url = format!("sqlite:{}", dir.path().join("app.db").display());
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let l2 = logs.clone();
    let opts = ServeOptions {
        host: "127.0.0.1".into(),
        port: 0,
        pointer_ms: 100,
        background_ms: 40,
        db: Some(open_database(&url, &DRIVERS, None, None).unwrap()),
        ..Default::default()
    };
    let srv = serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(move |m: &str| l2.lock().unwrap().push(m.to_string()))).await.unwrap();
    let post = |path: &str, body: &str| {
        let (u, b) = (format!("http://{}{path}", srv.addr), body.to_string());
        async move {
            let r = reqwest::Client::new().post(u).body(b).send().await.unwrap();
            (r.status().as_u16(), r.text().await.unwrap())
        }
    };
    let kv = |k: &str| {
        let (s, k) = (store.clone(), format!("data/prod/kv/{k}"));
        async move { s.get(&k).await.unwrap().map(|o| o.body) }
    };

    assert_eq!(post("/pay/ada", "").await.0, 201);
    assert_eq!(post("/pay/bob", "fail").await, (200, "refused".to_string()));
    for wrote in ["welcomed-ada", "measured-300", "measured-400"] {
        let mut found = None;
        for _ in 0..500 {
            found = kv(wrote).await;
            if found.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert_eq!(found.as_deref(), Some("yes"), "{wrote}: {:?}", logs.lock().unwrap());
    }
    // Give a job for bob every chance to show up: it must not.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(kv("welcomed-bob").await, None);
    // The runner handed the job on and forgot it.
    let mut peek: Box<dyn SqlDriver> = open_database(&url, &DRIVERS, None, None).unwrap().connect().unwrap();
    assert!(peek.inspect("SELECT id FROM _shadow_jobs").unwrap().is_empty());
    assert_eq!(peek.inspect("SELECT * FROM orders").unwrap().len(), 1);
    srv.stop().await;
}
