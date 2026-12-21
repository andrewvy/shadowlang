//! `Task.*` in a served request: branches' `Http.read` calls wait together, `Task.timeout`
//! gives up on a slow origin, and `Table.getMany` reads rows by key. The same routes' tests,
//! run at promote, take the branches one after the other.

use crate::web;

use futures::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

/// An origin that answers `GET /sleep/<ms>` after that many milliseconds.
async fn slow_origin() -> u16 {
    let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = l.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut s, _)) = l.accept().await else { return };
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let path = req.split_whitespace().nth(1).unwrap_or("/").to_string();
                let ms: u64 = path.rsplit('/').next().and_then(|x| x.parse().ok()).unwrap_or(0);
                tokio::time::sleep(Duration::from_millis(ms)).await;
                let body = format!("slept {ms}");
                let _ = s.write_all(format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}", body.len()).as_bytes()).await;
            });
        }
    });
    port
}

fn app(port: u16) -> String {
    format!(
        r#"
origin up.Site = "http://127.0.0.1:{port}"
table up.notes: Table<Int, Text>

fn up.get(ms: Int): Text / {{Http<up.Site>}} {{
  match Http.read(up.Site, Request.get("/sleep/" ++ Int.toText(ms))) {{ Ok(r) => Response.body(r), Err(_) => "failed" }}
}}
fn up.three(req: Request): Text / {{Http<up.Site>}} {{ Text.join(Task.all([fn() => up.get(150), fn() => up.get(150), fn() => up.get(150)]), ",") }}
fn up.quick(req: Request): Text / {{Clock, Http<up.Site>}} {{
  match Task.timeout(50, fn() => up.get(3000)) {{ Some(b) => b, None => "gave up" }}
}}
fn up.notesPage(req: Request): Text / {{Db<up.notes>}} {{
  Table.put(up.notes, 2, "two");
  Text.join(List.map(Table.getMany(up.notes, [1, 2]), fn(o: Option<Text>) => Option.withDefault(o, "-")), ",")
}}

// A live view whose slow load runs as a subscription: the page answers clicks meanwhile.
type up.Page = {{ loaded: Text, clicks: Int }}
type up.Msg = Loaded(Text) | Clicked
fn up.init(): up.Page {{ up.Page {{ loaded: "loading", clicks: 0 }} }}
fn up.update(m: up.Page, msg: up.Msg): up.Page {{
  match msg {{
    Loaded(t) => up.Page {{ loaded: t, ..m }},
    Clicked => up.Page {{ clicks: m.clicks + 1, ..m }},
  }}
}}
fn up.view(m: up.Page): Html<up.Msg> {{ <main><p>{{m.loaded}}</p><button on:click={{Clicked}}>clicks {{m.clicks}}</button></main> }}
fn up.subs(m: up.Page): List<Sub<up.Msg>> / {{Http<up.Site>}} {{
  if m.loaded == "loading" {{ [Sub.task("load", fn() => up.get(400), Loaded)] }} else {{ [] }}
}}
fn up.live(): Response / {{Http<up.Site>}} {{ Live.appWith("Load", up.init, up.update, up.view, up.subs) }}

test branchesRunInOrderInTests {{
  Task.all([fn() => 1, fn() => 2]) == [1, 2] && Task.both(fn() => "a", fn() => 3).second == 3
}}
"#
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn branches_of_a_served_request_wait_together() {
    let port = slow_origin().await;
    let routes = [("GET /three", "up.three"), ("GET /quick", "up.quick"), ("GET /notes", "up.notesPage"), ("GET /live", "up.live")];
    // The origin is on this machine: only a grant that names it reaches it (a bare Http grant reaches public addresses only).
    let site = format!("Http<http://127.0.0.1:{port}>");
    let (srv, _dir) = web::serve_app_granting(&app(port), &routes, &[site.as_str(), "Clock", "Db"], web::local()).await;
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::new();
    let get = |p: &str| {
        let (c, url) = (c.clone(), format!("{base}{p}"));
        async move {
            let t0 = Instant::now();
            let r = c.get(url).send().await.unwrap();
            let status = r.status().as_u16();
            (status, r.text().await.unwrap(), t0.elapsed())
        }
    };

    let (s, body, took) = get("/three").await;
    assert_eq!((s, body.as_str()), (200, "slept 150,slept 150,slept 150"));
    assert!(took < Duration::from_millis(420), "three 150 ms fetches together: {took:?}");

    let (s, body, took) = get("/quick").await;
    assert_eq!((s, body.as_str()), (200, "gave up"));
    assert!(took < Duration::from_millis(1500), "it did not wait for the slow origin: {took:?}");

    let (s, body, _) = get("/notes").await;
    assert_eq!((s, body.as_str()), (200, "-,two"));

    // Sub.task: the first render says "loading", a click is answered while the load runs, then
    // the load's answer arrives as a message.
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/live", srv.addr)).await.unwrap();
    let t0 = Instant::now();
    let mut texts = vec![];
    while texts.is_empty() {
        if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
            texts.push(t.to_string());
        }
    }
    assert!(texts[0].contains("loading"), "{}", texts[0]);
    let id: u64 = regex::Regex::new(r#""click:(\d+)"#).unwrap().captures(&texts[0]).expect("a click handler")[1].parse().unwrap();
    ws.send(Message::Text(serde_json::json!({ "t": "ev", "v": 1, "id": id, "n": 1 }).to_string())).await.unwrap();
    let mut clicked_at = None;
    while !texts.iter().any(|t| t.contains("slept 400")) {
        let m = tokio::time::timeout(Duration::from_secs(5), ws.next()).await.expect("the load's answer arrives").unwrap().unwrap();
        if let Message::Text(t) = m {
            if t.contains("clicks 1") && clicked_at.is_none() {
                clicked_at = Some(t0.elapsed());
            }
            texts.push(t.to_string());
        }
    }
    let clicked_at = clicked_at.expect("the click was answered");
    assert!(clicked_at < Duration::from_millis(350), "the click did not wait for the load: {clicked_at:?}");
    let _ = ws.close(None).await;
    srv.stop().await;
}
