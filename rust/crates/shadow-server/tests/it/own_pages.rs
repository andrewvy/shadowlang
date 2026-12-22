//! What the server says itself, where no code of the app answers. A person whose browser asks for
//! a page gets a page, and who develops the app on this machine reads there what went wrong. A
//! program gets text or JSON.

use crate::web;
use shadow_server::ServeOptions;

const APP: &str = r#"
fn app.home(req: Request): Text { "hi" }
fn app.divide(n: Int): Int { 10 / n }
fn app.tenth(n: Int): Text { Int.toText(app.divide(n)) }
fn app.save(req: Request): Text / {Db} { Db.put("k", "v"); Int.toText(app.divide(0)) }
fn app.reads(n: Int, found: Int): Int / {Db} { if n == 0 { found } else { app.reads(n - 1, match Db.get("k") { Some(_) => found + 1, None => found }) } }
fn app.slow(req: Request): Text / {Db} { Int.toText(app.reads(100000, 0)) }
fn app.slowSave(req: Request): Text / {Db} { Db.put("k", "v"); app.slow(req) }

fn app.who(req: Request): Result<Text, HttpError> { Ok("morgan") }
fn app.mine(who: Text, req: Request): Text { Int.toText(app.divide(0)) }
fn app.router(): Router { Router.routes([Route.with(app.who, Router.routes([Route.get("/mine", app.mine)]))]) }
"#;

const ROUTES: &[(&str, &str)] = &[
    ("ROUTER", "app.router"),
    ("GET /", "app.home"),
    ("GET /tenth/:n", "app.tenth"),
    ("POST /save", "app.save"),
    ("GET /slow", "app.slow"),
    ("POST /slow", "app.slowSave"),
];

const BROWSER: &str = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

/// The status, one header and the body of an answer.
async fn ask(url: &str, method: reqwest::Method, headers: &[(&str, &str)], header: &str) -> (u16, String, String) {
    let mut r = reqwest::Client::new().request(method, url);
    for (k, v) in headers {
        r = r.header(*k, *v);
    }
    let r = r.send().await.unwrap();
    let h = r.headers().get(header).map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    (r.status().as_u16(), h, r.text().await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_browser_gets_a_page_and_a_program_a_line() {
    use reqwest::Method as M;
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Db"], web::local()).await;
    let at = |path: &str| format!("http://{}{path}", srv.addr);
    let page = [("accept", BROWSER)];

    let (status, id, body) = ask(&at("/tenth/0"), M::GET, &page, "x-shadow-error").await;
    assert_eq!(status, 500);
    assert!(body.contains("<h1>Something went wrong</h1><p>This page can't be shown right now.</p>"), "{body}");
    assert!(!id.is_empty() && body.contains(&format!("<p class=\"small\">Error {id}</p>")), "{body}");
    // The reason is in the server's log only.
    assert!(!body.contains("division") && !body.contains("app.tenth"), "{body}");
    let (_, id, body) = ask(&at("/tenth/0"), M::GET, &[], "x-shadow-error").await;
    assert_eq!(body, format!("internal error (error {id})\n"));
    for (name, value) in [("content-type", "text/html; charset=utf-8"), ("cache-control", "no-store"), ("x-shadow-env", "prod")] {
        assert_eq!(ask(&at("/tenth/0"), M::GET, &page, name).await.1, value);
    }
    assert!(ask(&at("/tenth/0"), M::GET, &page, "content-security-policy").await.1.starts_with("default-src 'none'"));

    let (status, _, body) = ask(&at("/save"), M::POST, &page, "x").await;
    assert!(status == 500 && body.contains("<p>What you sent may not have been saved.</p>"), "{body}");

    // An address nobody has: no route, another method's, or one with a word for a number.
    for (path, status, line) in [
        ("/nope", 404, r#"{"error":{"code":"not_found","message":"no route for GET /nope"}}"#),
        ("/save", 405, r#"{"error":{"code":"method_not_allowed","message":"/save does not take GET; it takes POST, OPTIONS"}}"#),
        ("/tenth/x", 400, "n must be a whole number\n"),
    ] {
        let (s, _, body) = ask(&at(path), M::GET, &page, "x").await;
        assert!(
            s == status && body.contains(&format!("<h1>Page not found</h1><p>There is nothing at {path}.</p><nav><a href=\"/\">Home</a></nav></main>")),
            "{body}"
        );
        let (s, _, body) = ask(&at(path), M::GET, &[], "x").await;
        assert_eq!((s, body.as_str()), (status, line));
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn its_developer_reads_on_the_page_what_went_wrong() {
    use reqwest::Method as M;
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Db"], ServeOptions { explain: true, ..web::local() }).await;
    let at = |path: &str| format!("http://{}{path}", srv.addr);
    let page = [("accept", BROWSER)];

    // The function's name is that of the route's own code, also behind a guard.
    for (path, route, name) in [("/tenth/0", "/tenth/:n", "app.tenth"), ("/mine", "/mine", "app.mine")] {
        let (_, _, body) = ask(&at(path), M::GET, &page, "x").await;
        let why = format!("<section><h2>GET {route} failed</h2><pre>division by zero</pre><pre>shadow view {name}</pre></section>");
        assert!(body.contains(&why), "{body}");
    }
    let (_, _, body) = ask(&at("/tenth/x"), M::GET, &page, "x").await;
    assert!(body.contains("<section><h2>n must be a whole number</h2></section>"), "{body}");
    let (_, _, body) = ask(&at("/nope?a=1"), M::GET, &page, "x").await;
    assert!(body.contains("<h2>No route takes GET /nope</h2><ul><li>GET <a href=\"/\">/</a></li><li>GET <a href=\"/mine\">/mine</a></li>"), "{body}");
    assert!(body.contains("<li>POST /slow</li><li>GET /tenth/:n</li></ul><pre>shadow view app.router</pre></section>"), "{body}");

    // Nobody else reads it: not a program, and not who comes through a proxy or by another name.
    assert!(ask(&at("/tenth/0"), M::GET, &[], "x").await.2.starts_with("internal error (error "));
    for other in [("x-forwarded-for", "203.0.113.9"), ("host", "app.example")] {
        let (_, _, body) = ask(&at("/tenth/0"), M::GET, &[page[0], other], "x").await;
        assert!(body.contains("Something went wrong") && !body.contains("<section>"), "{body}");
    }
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_that_took_too_long_says_whether_anything_changed() {
    use reqwest::Method as M;
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &["Db"], ServeOptions { request_ms: 20, explain: true, ..web::local() }).await;
    let at = format!("http://{}/slow", srv.addr);
    let page = [("accept", BROWSER)];
    let (status, _, body) = ask(&at, M::GET, &page, "x").await;
    assert_eq!(status, 503);
    assert!(body.contains("<h1>Not available right now</h1><p>This took too long and was stopped.</p>"), "{body}");
    assert!(body.contains("<h2>GET /slow took longer than 20 ms</h2><pre>Layer.timeout sets another limit.</pre><pre>shadow view app.slow</pre>"), "{body}");
    let (_, _, body) = ask(&at, M::POST, &page, "x").await;
    assert!(body.contains("<p>This took too long and was stopped. What it had changed by then stays changed.</p>"), "{body}");
    srv.stop().await;
}
