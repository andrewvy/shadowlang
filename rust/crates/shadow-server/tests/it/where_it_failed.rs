//! Below what the log says of a run that failed is where in the code it was, and through which
//! calls it came. It shows code only, and none of the values that the code had.

use crate::web;
use futures::{SinkExt, StreamExt};
use shadow_server::ServeOptions;
use shadow_server::handler::Log;
use shadow_store::MemoryStore;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;

const APP: &str = r#"
fn share(all: Int, by: Int): Int { all / by }

fn byText(by: Text): Int { share(10, Text.length(by) - 4) }

fn home(by: Text): Response { Response.ok("each gets ${byText(by)}") }

fn guard(req: Request): Result<Int, HttpError> { Ok(byText("four")) }
fn inside(n: Int, _req: Request): Int { n }
fn guarded(): Router { Router.routes([Route.with(guard, Router.routes([Route.get("/guarded", inside)]))]) }

fn stream(): Response { Response.stream(200, "text/plain", fn() => { Stream.write("one "); Stream.write("${share(1, 0)}") }) }

fn later(by: Text): Unit { let _ = byText(by); () }
fn queue(by: Text): Response / {Jobs} { Jobs.enqueue(later, by); Response.ok("queued") }

fn flow(by: Text): Int / {Durable} { Durable.sleep(1); byText(by) }
fn begin(by: Text): Response / {Workflows} { Response.ok(Workflows.start(flow, by)) }

type Msg = Halve
fn update(n: Int, _m: Msg): Int { share(n, 0) }
fn view(n: Int): Html<Msg> { <button on:click={Halve}>{Text.of(n)}</button> }
fn live(): Response { Live.app("Live", fn() => 4, update, view) }

fn socket(): Response { Response.socket([], fn(t) => [Text.of(byText(t))]) }

fn endless(n: Int): Int { endless(n + 1) }
fn loops(): Int { endless(0) }
"#;

const ROUTES: &[(&str, &str)] = &[
    ("ROUTER", "guarded"),
    ("GET /by/:by", "home"),
    ("GET /stream", "stream"),
    ("GET /queue/:by", "queue"),
    ("GET /begin/:by", "begin"),
    ("GET /live", "live"),
    ("GET /socket", "socket"),
    ("GET /loops", "loops"),
];

/// What the log said, as it comes.
#[derive(Clone, Default)]
struct Heard(Arc<Mutex<Vec<String>>>);

impl Heard {
    fn log(&self) -> Log {
        let heard = self.0.clone();
        Arc::new(move |line: &str| heard.lock().unwrap().push(line.into()))
    }

    /// What it says below the first line of the entry on the failure of `what`.
    async fn places(&self, what: &str) -> String {
        let t0 = Instant::now();
        loop {
            let found = self.0.lock().unwrap().iter().find(|l| l.contains(what) && l.contains(" failed (error ")).cloned();
            if let Some(entry) = found {
                let (first, places) = entry.split_once('\n').unwrap_or((&entry, ""));
                assert!(first.ends_with("): division by zero") || first.contains("ran out of fuel"), "{entry}");
                return places.to_string();
            }
            assert!(t0.elapsed() < Duration::from_secs(20), "the log says nothing of {what}: {:?}", self.0.lock().unwrap());
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

const SHARE: &str = "  in `share`, line 2: `all / by`\n";
const BY_TEXT: &str = "  called from `byText`, line 2: `share(10, Text.length(by) - 4)`\n";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_log_says_where_a_run_failed() {
    let heard = Heard::default();
    let opts = ServeOptions { background_ms: 50, ..web::local() };
    let (srv, _dir) = web::serve_app_heard(Arc::new(MemoryStore::new()), APP, ROUTES, &["Jobs", "Workflows"], opts, heard.log()).await;
    let get = async |path: &str| reqwest::get(format!("http://{}{path}", srv.addr)).await.unwrap();

    assert_eq!(get("/by/four").await.status(), 500);
    assert_eq!(heard.places("GET /by/:by").await, format!("{SHARE}{BY_TEXT}  called from `home`, line 2: `byText(by)`"));
    assert_eq!(get("/guarded").await.status(), 500);
    assert_eq!(heard.places("GET /guarded").await, format!("{SHARE}{BY_TEXT}  called from `guard`, line 2: `byText(\"four\")`"));
    let _ = get("/stream").await.bytes().await;
    assert_eq!(heard.places("GET /stream streamed body").await, format!("{SHARE}  called from `stream`, line 4: `share(1, 0)`"));

    get("/queue/four").await;
    assert_eq!(heard.places("job 1").await, format!("{SHARE}{BY_TEXT}  called from `later`, line 2: `byText(by)`"));
    get("/begin/four").await;
    assert_eq!(heard.places("workflow ").await, format!("{SHARE}{BY_TEXT}  called from `flow`, line 3: `byText(by)`"));

    let open = async |path: &str| tokio_tungstenite::connect_async(format!("ws://{}{path}", srv.addr)).await.unwrap().0;
    let mut ws = open("/socket").await;
    ws.send(Message::text("four")).await.unwrap();
    assert_eq!(heard.places("GET /socket socket message").await, format!("{SHARE}{BY_TEXT}  called from `socket`, line 2: `byText(t)`"));
    let mut ws = open("/live").await;
    ws.next().await.unwrap().unwrap();
    ws.send(Message::text(r#"{"t":"ev","v":1,"id":0,"n":1}"#)).await.unwrap();
    assert_eq!(heard.places("GET /live live update").await, format!("{SHARE}  called from `update`, line 2: `share(n, 0)`"));

    // An endless loop stops anywhere in it: the last line says where it came from.
    get("/loops").await;
    assert!(heard.places("GET /loops").await.ends_with("\n  called from `loops`, line 2: `endless(0)`"));
    srv.stop().await;
}
