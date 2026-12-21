//! Response.error(status, message): a JSON error body, {"error": {"code", "message"}}.

use crate::web;

use shadow_server::Server;

const APP: &str = r#"
fn missing(id: Text): Response { Response.error(404, "no note " ++ id) }

fn teapot(id: Text): Response { Response.error(418, "short and \"stout\"") }

fn notAnError(id: Text): Response { Response.error(200, "fine") }
"#;

const ROUTES: &[(&str, &str)] = &[("GET /missing/:id", "missing"), ("GET /teapot/:id", "teapot"), ("GET /not-an-error/:id", "notAnError")];

async fn setup() -> (Server, tempfile::TempDir) {
    web::serve_app(APP, ROUTES, web::local()).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn errors_are_json() {
    let (srv, _dir) = setup().await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);

    let r = c.get(format!("{base}/missing/n7")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 404);
    assert_eq!(r.headers()["content-type"], "application/json");
    assert_eq!(r.text().await.unwrap(), r#"{"error":{"code":"not_found","message":"no note n7"}}"#);

    // A status without a word of its own gets the class's; the message is JSON-escaped.
    let r = c.get(format!("{base}/teapot/x")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 418);
    let v: serde_json::Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    assert_eq!(v, serde_json::json!({ "error": { "code": "client_error", "message": "short and \"stout\"" } }));

    // Only error statuses: anything else is a bug in the handler (500).
    let r = c.get(format!("{base}/not-an-error/x")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 500);
    srv.stop().await;
}
