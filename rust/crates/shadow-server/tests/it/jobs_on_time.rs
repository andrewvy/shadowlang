//! The background runner starts work when it is there or falls due, not only when it looks
//! around: these servers look around once a minute, longer than any test waits.

use crate::web;

use shadow_server::{ServeOptions, Server};
use std::time::{Duration, Instant};

const APP: &str = r#"
table ran: Table<Text, Int>

fn note(name: Text): Unit / {Db, Clock} { Table.put(ran, name, Clock.now()) }

// Queues the next one as it ends.
fn chain(n: Int): Unit / {Db, Clock, Jobs} {
  note("chain ${n}");
  if n > 0 { Jobs.enqueue(chain, n - 1) } else { () }
}

fn ask.now(name: Text, _b: Text): Int / {Db, Clock, Jobs} { Jobs.enqueue(note, name); Clock.now() }

fn ask.later(name: Text, ms: Int, _b: Text): Int / {Db, Clock, Jobs} {
  let at = Clock.now() + ms;
  Jobs.enqueueAt(at, note, name);
  at
}

fn ask.kept(name: Text, _b: Text): Int / {Db, Clock, Jobs} {
  Table.atomic(fn() => { Table.put(ran, "asked", 1); Jobs.enqueue(note, name) });
  Clock.now()
}

fn ask.many(n: Int, _b: Text): Int / {Db, Clock, Jobs} {
  List.map(List.range(0, n), fn(i: Int) => Jobs.enqueue(note, "many ${i}"));
  Jobs.enqueue(chain, 5);
  n
}

fn sleeper(name: Text): Unit / {Db, Clock, Durable} { Durable.sleep(300); note(name) }

fn ask.flow(name: Text, _b: Text): Int / {Db, Clock, Workflows} { Workflows.start(sleeper, name); Clock.now() + 300 }

fn seen(name: Text): Option<Int> / {Db} { Table.get(ran, name) }
fn count(): Int / {Db} { Table.count(ran) }
"#;

const ROUTES: &[(&str, &str)] = &[
    ("POST /now/:name", "ask.now"),
    ("POST /later/:name/:ms", "ask.later"),
    ("POST /kept/:name", "ask.kept"),
    ("POST /many/:n", "ask.many"),
    ("POST /flow/:name", "ask.flow"),
    ("GET /seen/:name", "seen"),
    ("GET /count", "count"),
];

async fn setup(concurrency: usize) -> (Server, tempfile::TempDir, tempfile::TempDir) {
    let data = tempfile::tempdir().unwrap();
    let url = format!("sqlite:{}", data.path().join("app.db").display());
    let db = shadow_db::open_database(&url, &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let opts = ServeOptions { background_ms: 60_000, background_concurrency: concurrency, db: Some(db), ..web::local() };
    let (srv, dir) = web::serve_app_granting(APP, ROUTES, &["Db", "Clock", "Jobs", "Workflows"], opts).await;
    (srv, dir, data)
}

async fn number(r: reqwest::RequestBuilder) -> Option<i64> {
    let r = r.send().await.unwrap();
    let (status, text) = (r.status().as_u16(), r.text().await.unwrap());
    assert!(status == 200 || status == 404, "{status} {text}");
    text.trim().parse().ok()
}

/// Ask for `what`, and how long after its time the job `name` ran, in ms.
async fn late(srv: &Server, what: &str, name: &str) -> i64 {
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let due = number(c.post(format!("{base}{what}"))).await.unwrap();
    let asked = Instant::now();
    loop {
        if let Some(at) = number(c.get(format!("{base}/seen/{name}"))).await {
            return at - due;
        }
        assert!(asked.elapsed() < Duration::from_secs(20), "{name} never ran");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn jobs_start_when_they_are_queued_or_due() {
    let (srv, _dir, _data) = setup(4).await;
    // Far below the minute between looks, with room for a slow machine.
    for (what, name) in [("/now/a", "a"), ("/kept/b", "b"), ("/later/c/400", "c"), ("/later/d/50", "d"), ("/flow/e", "e")] {
        let ms = late(&srv, what, name).await;
        assert!((-5..5_000).contains(&ms), "{what} ran {ms} ms after its time");
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_that_ends_makes_room_for_the_next() {
    let (srv, _dir, _data) = setup(1).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let asked = Instant::now();
    assert_eq!(number(c.post(format!("{base}/many/20"))).await, Some(20));
    while number(c.get(format!("{base}/count"))).await != Some(26) {
        assert!(asked.elapsed() < Duration::from_secs(20), "jobs are left");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    srv.stop().await;
}
