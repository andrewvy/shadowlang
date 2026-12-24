//! A write that gave up, since others kept changing the row: it wrote nothing, so whoever sent it
//! may send it again, and it is no failure of the app.

use crate::web;
use futures::{SinkExt, StreamExt};
use shadow_db::driver::open_database;
use shadow_server::{ServeOptions, Server};
use tokio_tungstenite::tungstenite::Message;

const APP: &str = r#"
table counts: Table<Int, Int>

// The database's answers where somebody else always comes first.
fn raced(k: Int): Option<Int> / {Db} {
  handle Table.update(counts, k, fn(n: Option<Int>) => Some(Option.withDefault(n, 0) + 1)) with Db {
    read(_t, _plan) => resume([]),
    write(_changes) => resume(false),
  }
}
fn count(k: Int, _body: Text): Text / {Db} { raced(k); "counted" }
fn log(k: Int, body: Text): Text / {Db} { Table.put(counts, k, 1); count(k, body) }

type Msg = Again
fn page(): Response / {Db} { Live.app("Counts", fn() => 0, fn(n: Int, _msg: Msg) => { raced(n); n + 1 }, fn(n: Int) => <button on:click={Again}>{n}</button>) }
"#;

async fn serve() -> (Server, [tempfile::TempDir; 2]) {
    let dir = tempfile::tempdir().unwrap();
    let db = open_database(&format!("sqlite:{}", dir.path().join("app.db").display()), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let routes = [("POST /counts/:k", "count"), ("POST /logs/:k", "log"), ("GET /page", "page")];
    let (srv, keys) = web::serve_app_granting(APP, &routes, &["Db"], ServeOptions { db: Some(db), ..web::local() }).await;
    (srv, [dir, keys])
}

/// The status, `retry-after` and body of the answer to a POST, which the server gives no id of a
/// failure.
async fn post(srv: &Server, path: &str, accept: &str) -> (u16, Option<String>, String) {
    let r = reqwest::Client::new().post(format!("http://{}{path}", srv.addr)).header("accept", accept).send().await.unwrap();
    assert!(!r.headers().contains_key("x-shadow-error"));
    let again = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string());
    (r.status().as_u16(), again, r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_whose_write_gave_up_may_be_sent_again() {
    let (srv, _dirs) = serve().await;
    let said = |more: &str| format!(r#"{{"error":{{"code":"unavailable","message":"the app could not write just now, and this request was stopped{more}"}}}}"#);
    assert_eq!(post(&srv, "/counts/1", "*/*").await, (503, Some("1".into()), said("")));
    // Not where it had written something else before that.
    assert_eq!(post(&srv, "/logs/1", "*/*").await, (503, None, said(" after it had already changed something, which is not undone")));

    let (status, _, page) = post(&srv, "/counts/1", "text/html,*/*;q=0.8").await;
    assert!(status == 503 && page.contains("This could not be saved just now. Try again in a moment."), "{page}");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_says_so_too() {
    let (srv, _dirs) = serve().await;
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/page", srv.addr)).await.unwrap();
    let (mut click, mut hear) = ws.split();
    let mut heard = async || loop {
        if let Message::Text(t) = tokio::time::timeout(std::time::Duration::from_secs(10), hear.next()).await.expect("an answer").unwrap().unwrap() {
            return t.to_string();
        }
    };
    heard().await;
    click.send(Message::Text(r#"{"t":"ev","v":1,"id":0,"n":1}"#.into())).await.unwrap();
    assert_eq!(heard().await, r#"{"t":"error","text":"This could not be saved just now. Try again in a moment."}"#);
    srv.stop().await;
}
