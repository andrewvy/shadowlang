//! Response.error(status, message): a JSON error body, {"error": {"code", "message"}}. And answers
//! that would not arrive as they are meant, which are refused.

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

const ANSWERS: &str = r#"
fn go(req: Request): Response { Response.redirect("/" ++ Option.withDefault(Request.query(req, "to"), "")) }
fn moved(req: Request): Response { Response.redirectWith(308, Option.withDefault(Request.query(req, "to"), "")) }
fn made(req: Request): Response { Response.withHeader(Response.text(201, "made"), "Location", Option.withDefault(Request.query(req, "to"), "")) }
fn status(code: Int): Response { Response.text(code, "") }
fn header(req: Request): Response { Response.withHeader(Response.ok(""), "x-note", Option.withDefault(Request.query(req, "to"), "")) }
"#;

/// A path that a request had a part in stays one of this site, and what an address can't have as it is
/// is encoded, as browsers do it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_answer_that_would_not_arrive_as_it_is_meant_is_refused() {
    let routes = [("GET /go", "go"), ("GET /moved", "moved"), ("GET /made", "made"), ("GET /status/:code", "status"), ("GET /header", "header")];
    let (srv, _dir) = web::serve_app(ANSWERS, &routes, web::local()).await;
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let get = async |path: &str| {
        let r = c.get(format!("http://{}{path}", srv.addr)).send().await.unwrap();
        let location = r.headers().get("location").map(|to| to.to_str().unwrap().to_string());
        (r.status().as_u16(), location)
    };
    let to = |status: u16, address: &str| (status, Some(address.to_string()));
    for (path, want) in [
        ("/go?to=notes/7", to(302, "/notes/7")),
        ("/go?to=s%C3%B8k/a+b", to(302, "/s%C3%B8k/a%20b")),
        ("/go?to=/example.com", (500, None)),
        ("/go?to=%5Cexample.com", (500, None)),
        ("/go?to=%09/example.com", (500, None)),
        ("/moved?to=https://example.com/caf%C3%A9?q=1", to(308, "https://example.com/caf%C3%A9?q=1")),
        ("/moved?to=//example.com", (500, None)),
        ("/made?to=/notes/caf%C3%A9", to(201, "/notes/caf%C3%A9")),
        ("/made?to=//example.com", (500, None)),
        ("/status/200", (200, None)),
        ("/status/199", (500, None)),
        ("/status/101", (500, None)),
        ("/status/600", (500, None)),
        ("/header?to=a%09b", (200, None)),
        ("/header?to=a%1Bb", (500, None)),
    ] {
        assert_eq!(get(path).await, want, "{path}");
    }
    srv.stop().await;
}
