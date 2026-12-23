//! A request that breaks a rule of a table, such as one that no two rows have the same email: who
//! sent it reads which field that is, and it is no failure of the app.

use crate::web;
use futures::{SinkExt, StreamExt};
use reqwest::Method as M;
use shadow_db::driver::open_database;
use shadow_server::{ServeOptions, Server};
use tokio_tungstenite::tungstenite::Message;

const APP: &str = r#"
type Plan = { rule: Text, paths: List<List<Text>> }
fn unique(path: List<Text>): TableRule<Int, Person> { TableRule { plan: Json.from(Plan { rule: "unique", paths: [path] }), tables: [] } }

type Home = { city: Text }
type Person = { email: Text, home: Home }
#[unique(["email"])]
#[unique(["home", "city"])]
table people: Table<Int, Person>

fn put(k: Int, email: Text, city: Text): Text / {Db} { Table.put(people, k, Person { email, home: Home { city: city } }); "saved" }
fn add(k: Int, email: Text): Text / {Db} { put(k, email, "city of ${k}") }
fn move(k: Int, city: Text): Text / {Db} { put(k, "${k}@b.c", city) }
fn visit(req: Request): Text / {Db} { add(9, "a@b.c") }
fn asks(k: Int, email: Text): Response / {Db} {
  match Table.attempt(fn() => add(k, email)) { Ok(saved) => Response.text(200, saved), Err(why) => Response.json(422, why) }
}

type Msg = Join
fn join(): Response / {Db} {
  Live.app("Join", fn() => 0, fn(n: Int, _msg: Msg) => { add(20 + n, "${n}@live"); n + 1 }, fn(n: Int) => <button on:click={Join}>joined ${n}</button>)
}
"#;

const ROUTES: &[(&str, &str)] =
    &[("POST /people/:k", "add"), ("POST /people/:k/city", "move"), ("GET /visit", "visit"), ("POST /asks/:k", "asks"), ("GET /join", "join")];

async fn serve(explain: bool) -> (Server, [tempfile::TempDir; 2]) {
    let dir = tempfile::tempdir().unwrap();
    let db = open_database(&format!("sqlite:{}", dir.path().join("app.db").display()), &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
    let (srv, keys) = web::serve_app_granting(APP, ROUTES, &["Db"], ServeOptions { db: Some(db), explain, ..web::local() }).await;
    (srv, [dir, keys])
}

/// The status and body of the answer to this, for a browser or a program. The server gives a
/// failure of the app an id, and this is none.
async fn send(srv: &Server, method: M, path: &str, body: &str, browser: bool) -> (u16, String) {
    let accept = if browser { "text/html,*/*;q=0.8" } else { "*/*" };
    let r = reqwest::Client::new().request(method, format!("http://{}{path}", srv.addr)).header("accept", accept).body(body.to_string()).send().await.unwrap();
    assert!(!r.headers().contains_key("x-shadow-error"));
    (r.status().as_u16(), r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_that_breaks_a_rule_is_told_which_field() {
    let (srv, _dirs) = serve(false).await;
    let said = |field: &str| (409, format!(r#"{{"error":{{"code":"conflict","message":"there is already one with the same {field}"}}}}"#));
    assert_eq!(send(&srv, M::POST, "/people/1", "a@b.c", false).await, (200, "saved".into()));
    assert_eq!(send(&srv, M::POST, "/people/2", "a@b.c", false).await, said("email"));
    assert_eq!(send(&srv, M::POST, "/people/2/city", "city of 1", false).await, said("city"));
    assert_eq!(send(&srv, M::POST, "/people/2", "b@b.c", false).await, (200, "saved".into()));

    // A page for a person, also where a mere visit writes.
    for (method, path) in [(M::POST, "/people/3"), (M::GET, "/visit")] {
        let (status, body) = send(&srv, method, path, "a@b.c", true).await;
        assert!(status == 409 && body.contains("<h1>That didn't work</h1><p>There is already one with the same email.</p>"), "{body}");
        assert!(!body.contains("people"), "{body}");
    }
    // Code that asks first answers itself.
    let why = r#"{"rule":"unique","table":"people","fields":["email"]}"#;
    assert_eq!(send(&srv, M::POST, "/asks/3", "a@b.c", false).await, (422, why.into()));
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn its_developer_reads_which_table_and_how_to_answer() {
    let (srv, _dirs) = serve(true).await;
    send(&srv, M::POST, "/people/1", "a@b.c", true).await;
    let (_, body) = send(&srv, M::POST, "/people/2", "a@b.c", true).await;
    let why = "<section><h2>POST /people/:k was refused</h2><pre>the table people already has a row with the same `email`\n\n\
               in `put`, line 2: `Table.put(people, k, Person { email, home: Home { city: city } })`\n\
               called from `add`, line 2: `put(k, email, &quot;city of ${k}&quot;)`\n\n\
               To answer this in your own words, make the change inside `db.attempt`.</pre><pre>shadow view put</pre></section>";
    assert!(body.contains(why), "{body}");
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_live_view_says_it_and_goes_on() {
    let (srv, _dirs) = serve(false).await;
    send(&srv, M::POST, "/people/1", "0@live", false).await;
    let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/join", srv.addr)).await.unwrap();
    let (mut click, mut hear) = ws.split();
    let mut heard = async || loop {
        match tokio::time::timeout(std::time::Duration::from_secs(10), hear.next()).await.expect("an answer").unwrap().unwrap() {
            Message::Text(t) => return t.to_string(),
            _ => continue,
        }
    };
    assert!(heard().await.contains("joined "));
    click.send(Message::Text(r#"{"t":"ev","v":1,"id":0,"n":1}"#.into())).await.unwrap();
    assert_eq!(heard().await, r#"{"t":"error","text":"There is already one with the same email."}"#);
    send(&srv, M::POST, "/people/1", "1@b.c", false).await;
    click.send(Message::Text(r#"{"t":"ev","v":1,"id":0,"n":2}"#.into())).await.unwrap();
    let patch = heard().await;
    assert!(patch.contains(r#""t":"patch""#) && patch.contains('1'), "{patch}");
    srv.stop().await;
}
