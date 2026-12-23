//! With `Layer.requestId`, whoever sent a request and whoever reads the log know it by the same id,
//! however it ended.

use crate::web;
use serde_json::{Value, json};
use shadow_server::handler::Log;
use shadow_store::MemoryStore;
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP: &str = r#"
fn share(all: Int, by: Int): Text / {Log} { Log.info("sharing ${all}"); Text.of(all / by) }

fn fine(): Response / {Log} { Response.ok(share(4, 2)) }
fn fails(): Response / {Log} { Response.ok(share(4, 0)) }
fn streamed(): Response / {Log} { Response.stream(200, "text/plain", fn() => { Stream.write("a "); Stream.write(share(4, 0)) }) }

type Msg = Again
fn update(n: Int, _m: Msg): Int { n }
fn view(n: Int): Html<Msg> { <button on:click={Again}>{Text.of(4 / n)}</button> }
fn live(): Response / {Log} { Live.app("Live", fn() => { Log.info("sharing 4"); 0 }, update, view) }

fn endless(n: Int): Int { endless(n + 1) }
fn slow(): Response / {Log} { Log.info("sharing 4"); Response.ok(Text.of(endless(0))) }

fn app(): Router {
  let pages = Router.layer(Router.routes([Route.get("/slow", slow)]), Layer.timeout(20));
  let all = Router.all([Router.routes([Route.get("/fine", fine), Route.get("/fails", fails), Route.get("/streamed", streamed), Route.get("/live", live)]), pages]);
  Router.layer(all, Layer.requestId)
}
"#;

/// A log, and what has been written to it so far.
fn heard() -> (Log, Arc<Mutex<Vec<Value>>>) {
    let heard = Arc::new(Mutex::new(vec![]));
    let to = heard.clone();
    (Log::new(move |line| to.lock().unwrap().push(serde_json::from_str::<Value>(&line.json("now")).unwrap())), heard)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_app_gives_a_line_its_level_and_fields() {
    let app = r#"
type Paid = { order: Int, by: Text }
fn told(): Unit / {Log} { Log.info("one"); Log.infoWith("two", Json.from([1])) }
fn home(): Response / {Log} {
  Log.warn("no answer yet");
  Log.errorWith("not paid", Json.from(Paid { order: 7, by: "Ann" }));
  handle told() with Log { info(t) => { Log.warnWith(t, Json.object(["kept"], [Json.from(true)])); resume(()) } };
  Log.error("done");
  Response.ok("")
}"#;
    let (log, heard) = heard();
    let (srv, _dir) = web::serve_app_heard(Arc::new(MemoryStore::new()), app, &[("GET /", "home")], &["Log"], web::local(), log).await;
    assert_eq!(reqwest::get(format!("http://{}/", srv.addr)).await.unwrap().status(), 200);
    let said: Vec<Value> = heard.lock().unwrap().iter().filter(|l| l["by"] == "app").cloned().collect();
    let line = |level: &str, message: &str| json!({ "time": "now", "level": level, "env": "prod", "by": "app", "message": message });
    let with = |mut line: Value, fields: Value| {
        line["fields"] = fields;
        line
    };
    let want = [
        line("warn", "no answer yet"),
        with(line("error", "not paid"), json!({ "by": "Ann", "order": 7 })),
        with(line("warn", "one"), json!({ "kept": true })),
        with(line("info", "two"), json!([1])),
        line("error", "done"),
    ];
    assert_eq!(said, want);
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_answer_and_every_line_about_a_request_have_its_id() {
    let (log, heard) = heard();
    let (srv, _dir) = web::serve_app_heard(Arc::new(MemoryStore::new()), APP, &[("ROUTER", "app")], &["Log"], web::local(), log).await;
    let failed = |what: &str| Some(format!("{what} failed: division by zero"));
    let ended = [
        ("/fine", 200, None),
        ("/fails", 500, failed("GET /fails")),
        ("/streamed", 200, failed("GET /streamed streamed body")),
        ("/live", 500, failed("GET /live")),
        ("/slow", 503, None),
    ];
    for (path, status, says) in ended {
        let id = format!("proxy{}", path.replace('/', "-"));
        let r = reqwest::Client::new().get(format!("http://{}{path}", srv.addr)).header("x-request-id", &id).send().await.unwrap();
        assert_eq!((r.status().as_u16(), r.headers()["x-request-id"].to_str().unwrap()), (status, id.as_str()), "{path}");
        let shown = r.headers().get("x-shadow-error").map(|e| e.to_str().unwrap().to_string());
        let _ = r.bytes().await;

        let wanted = 1 + says.iter().len();
        let mut lines = vec![];
        for _ in 0..500 {
            lines = heard.lock().unwrap().iter().filter(|l| l["request"] == id.as_str()).cloned().collect();
            if lines.len() >= wanted {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(lines.len(), wanted, "{path}: {:?}", heard.lock().unwrap());
        assert_eq!(lines[0], json!({ "time": "now", "level": "info", "env": "prod", "by": "app", "message": "sharing 4", "request": id }));
        if let Some(says) = says {
            let line = &lines[1];
            assert_eq!(
                (&line["level"], &line["by"], &line["message"], &line["route"]),
                (&json!("error"), &json!("server"), &json!(says), &json!(format!("GET {path}")))
            );
            // A stream that fails has sent its status and headers before.
            assert!(shown.is_none_or(|shown| line["error"] == shown.as_str()) && line["error"].is_string(), "{line}");
            assert!(line["version"].is_string() && line["at"][0]["line"].is_number() && line["at"][0]["code"].as_str().unwrap().contains(" / "), "{line}");
        }
    }
    // Nothing else went wrong, and no other line looks like one about a request.
    let rest: Vec<Value> = heard.lock().unwrap().iter().filter(|l| l["request"].is_null() && l["level"] != "info").cloned().collect();
    assert_eq!(rest, Vec::<Value>::new());
    srv.stop().await;
}
