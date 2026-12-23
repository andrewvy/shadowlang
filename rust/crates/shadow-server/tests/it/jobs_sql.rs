//! With tables in a SQL database, a job queued inside db.atomic is written in the same
//! transaction as the rows, then handed to the queue by the background runner: a request
//! whose transaction fails queues nothing. What a job is given may nest deep. A job stays in
//! the database until the queue has it.

use crate::away::Away;
use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_db::driver::{DriverModule, SqlDriver, open_database};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, Server, serve};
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

fn greet(id: Text, body: Text): Response / {Db, Jobs} {
  let r = catch(fn() => db.atomic(fn() => {
    Table.put(orders, id, Purchase { who: id, paid: false });
    Jobs.enqueueOnce("welcome:" ++ id, welcome, id)
  }));
  match r { Ok(_) => Response.created(id), Err(e) => Response.ok(e) }
}
"#;

const DRIVERS: [&DriverModule; 1] = [&shadow_db_sqlite::DRIVER];

/// The app in the environment `prod`, served, with its tables in a database.
struct App {
    srv: Server,
    store: Arc<dyn ObjectStore>,
    logs: Arc<Mutex<Vec<String>>>,
    db: String,
    _dir: tempfile::TempDir,
}

impl App {
    /// The server reaches the store as `served`.
    async fn new(store: Arc<dyn ObjectStore>, served: Arc<dyn ObjectStore>) -> App {
        let lib = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/../../test-libs/db.shd")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut cb = Codebase::new(store.clone());
        cb.init().await.unwrap();
        shadow_libs::blessed::pin_source(&mut cb, "main", "agent:a", "shadowlang/db", "0.1.0", &lib, &[]).await.unwrap();
        let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
        let req = EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        envs.cb.edit("main", &req).await.unwrap();
        let h = envs.cb.ns_hash_of("main").await.unwrap();
        let routes: IndexMap<String, String> = [("POST /pay/:id", "pay"), ("POST /greet/:id", "greet")].map(|(r, f)| (r.into(), f.into())).into();
        envs.create("prod", Some(routes), Some(vec!["Db".into(), "Jobs".into()]), None, "human:morgan").await.unwrap();
        envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();

        let db = format!("sqlite:{}", dir.path().join("app.db").display());
        let server_envs =
            Environments::new(Codebase::new(served.clone()), Keyring::new(dir.path().join("server-keys"), served.clone()).unwrap(), EnvOptions::default());
        let logs = Arc::new(Mutex::new(Vec::<String>::new()));
        let l2 = logs.clone();
        let opts = ServeOptions {
            host: "127.0.0.1".into(),
            port: 0,
            pointer_ms: 100,
            background_ms: 40,
            db: Some(open_database(&db, &DRIVERS, None, None).unwrap()),
            ..Default::default()
        };
        let srv = serve(Codebase::new(served), server_envs, "prod", opts, Log::new(move |line| l2.lock().unwrap().push(line.said()))).await.unwrap();
        App { srv, store, logs, db, _dir: dir }
    }

    async fn post(&self, path: &str, body: &str) -> (u16, String) {
        let r = reqwest::Client::new().post(format!("http://{}{path}", self.srv.addr)).body(body.to_string()).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    }

    async fn kv(&self, k: &str) -> Option<String> {
        self.store.get(&format!("data/prod/kv/{k}")).await.unwrap().map(|o| o.body)
    }

    /// Wait up to 10 s for a job to have written this.
    async fn wrote(&self, k: &str) {
        for _ in 0..500 {
            if let Some(v) = self.kv(k).await {
                return assert_eq!(v, "yes");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        panic!("{k}: {:?}", self.logs.lock().unwrap());
    }

    /// How often the runner said that it couldn't hand on what the database holds.
    fn refused(&self) -> usize {
        self.logs.lock().unwrap().iter().filter(|l| l.contains("jobs queued in the database: no answer")).count()
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_queued_in_a_transaction_runs_only_if_it_went_in() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let app = App::new(store.clone(), store).await;
    assert_eq!(app.post("/pay/ada", "").await.0, 201);
    assert_eq!(app.post("/pay/bob", "fail").await, (200, "refused".to_string()));
    for k in ["welcomed-ada", "measured-300", "measured-400"] {
        app.wrote(k).await;
    }
    // Give a job for bob every chance to show up: it must not.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(app.kv("welcomed-bob").await, None);
    // The runner handed the job on and forgot it.
    let mut peek: Box<dyn SqlDriver> = open_database(&app.db, &DRIVERS, None, None).unwrap().connect().unwrap();
    assert!(peek.inspect("SELECT id FROM _shadow_jobs").unwrap().is_empty());
    assert_eq!(peek.inspect("SELECT * FROM orders").unwrap().len(), 1);
    app.srv.stop().await;
}

/// The queue doesn't take it for a while, though it answers what else it is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_job_of_a_transaction_waits_for_the_queue() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let served = Away::new(store.clone());
    let app = App::new(store, served.clone()).await;
    served.goes("data/prod/jobs/q/");
    assert_eq!(app.post("/greet/ada", "").await.0, 201);
    for _ in 0..500 {
        if app.refused() == 3 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    served.is_back();
    app.wrote("welcomed-ada").await;
    app.srv.stop().await;
}
