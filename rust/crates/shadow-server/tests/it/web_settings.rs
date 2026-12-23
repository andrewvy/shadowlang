//! HTTP library phase 6: route settings that the server applies whatever the code does (`Router.limit`,
//! `Router.cors`, `Router.images`), carried in the signed environment record; the builtin layers
//! `Layer.requestId`, `Layer.securityHeaders` and `Layer.etag`; and the server's compression.

use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};

const APP: &str = r#"
type NewItem = { name: Text }

fn app.pad(n: Int): Text { if n == 0 { "" } else { "lorem ipsum " ++ app.pad(n - 1) } }

fn app.list(_req: Request): List<Text> { ["a", "b"] }
fn app.add(item: Body<NewItem>): Text { "added " ++ item.value.name }
fn app.import(req: Request): Text { "read " ++ Text.of(Text.length(Request.body(req))) }
fn app.doc(_req: Request): Text { app.pad(200) }
fn app.who(req: Request): Text / {Log} {
  Log.info("asked who");
  Option.withDefault(Request.id(req), "none")
}

fn app.api(): Router {
  Router.cors(
    Router.routes([Route.get("/items", app.list), Route.post("/items", app.add)]),
    Cors { origins: ["https://app.example"], methods: ["GET", "POST"], headers: ["content-type"], credentials: false, maxAge: 600 },
  )
}

fn app.pages(): Router {
  let r = Router.routes([Route.get("/doc", app.doc), Route.get("/who", app.who)]);
  Router.layer(Router.layer(Router.layer(r, Layer.etag), Layer.requestId), Layer.securityHeaders(SecurityHeaders { hsts: 31536000, frameAncestors: ["none"], referrerPolicy: "no-referrer" }))
}

fn app.router(): Router {
  Router.all([
    app.api(),
    Router.limit(Router.limit(Router.routes([Route.post("/import", app.import)]), Limits { body: 2048 }), Limits { body: 99 }),
    app.pages(),
  ])
}

test app.preflightFromThePolicy {
  let ask = Request.withHeader(Request.withHeader(Request.new("OPTIONS", "/items", ""), "origin", "https://app.example"), "access-control-request-method", "POST");
  let res = Router.handle(app.router(), Request.withHeader(ask, "access-control-request-headers", "Content-Type"));
  Response.status(res) == 204
    && Response.header(res, "access-control-allow-origin") == Some("https://app.example")
    && Response.header(res, "access-control-allow-methods") == Some("GET, POST")
    && Response.header(res, "access-control-allow-headers") == Some("content-type")
    && Response.header(res, "access-control-max-age") == Some("600")
}

test app.otherOriginsGetNoCorsHeaders {
  let ask = Request.withHeader(Request.withHeader(Request.new("OPTIONS", "/items", ""), "origin", "https://evil.example"), "access-control-request-method", "POST");
  let get = Router.handle(app.router(), Request.withHeader(Request.new("GET", "/items", ""), "origin", "https://evil.example"));
  Response.header(Router.handle(app.router(), ask), "access-control-allow-origin") == None
    && Response.status(get) == 200 && Response.header(get, "access-control-allow-origin") == None && Response.header(get, "vary") == Some("origin")
}

test app.answersCarryCors {
  let res = Router.handle(app.router(), Request.withHeader(Request.new("POST", "/items", "{\"name\":\"pen\"}"), "origin", "https://app.example"));
  Response.body(res) == "added pen" && Response.header(res, "access-control-allow-origin") == Some("https://app.example")
}

test app.innerLimitWins {
  Response.body(Router.handle(app.router(), Request.new("POST", "/import", app.pad(100)))) == "read 1200"
    && Response.status(Router.handle(app.router(), Request.new("POST", "/import", app.pad(200)))) == 413
}

test app.layers {
  let res = Router.handle(app.router(), Request.new("GET", "/doc", ""));
  let tag = Option.withDefault(Response.header(res, "etag"), "");
  let again = Router.handle(app.router(), Request.withHeader(Request.new("GET", "/doc", ""), "if-none-match", tag));
  Response.status(res) == 200 && Text.length(tag) == 66
    && Response.status(again) == 304 && Response.body(again) == ""
    && Response.header(res, "x-request-id") == Some("req-1")
    && Response.header(res, "strict-transport-security") == Some("max-age=31536000")
    && Response.header(res, "content-security-policy") == Some("frame-ancestors 'none'")
    && Response.header(res, "x-frame-options") == Some("DENY")
    && Response.header(res, "referrer-policy") == Some("no-referrer")
}

fn app.red(): Response { Response.bytes(200, "image/png", Bytes.fromText("red")) }
fn app.blue(): Response { Response.bytes(200, "image/png", Bytes.fromText("blue")) }

test app.bytesHaveTheirOwnTag {
  let r = Router.layer(Router.routes([Route.get("/red", app.red), Route.get("/blue", app.blue)]), Layer.etag);
  let red = Router.handle(r, Request.get("/red"));
  let tag = Option.withDefault(Response.header(red, "etag"), "");
  let ask = fn(path: Text) => Router.handle(r, Request.withHeader(Request.get(path), "if-none-match", tag));
  Text.length(tag) == 66 && Response.status(ask("/red")) == 304 && Bytes.size(Response.bodyBytes(ask("/red"))) == 0
    && Response.status(ask("/blue")) == 200 && Response.body(ask("/blue")) == Response.body(Router.handle(r, Request.get("/blue")))
    && Response.header(ask("/blue"), "etag") != Some(tag)
}

test app.requestIds {
  let own = Router.handle(app.router(), Request.withHeader(Request.new("GET", "/who", ""), "x-request-id", "proxy-7"));
  let bad = Router.handle(app.router(), Request.withHeader(Request.new("GET", "/who", ""), "x-request-id", "no spaces allowed"));
  Response.body(own) == "proxy-7" && Response.header(own, "x-request-id") == Some("proxy-7") && Response.body(bad) == "req-1"
}
"#;

async fn codebase(app: &str) -> (Environments, String, Arc<dyn ObjectStore>, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let out = envs.cb.edit("main", &req).await;
    assert!(out.is_ok(), "{:?}", out.err().map(|e| e.message()));
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    (envs, h, store, dir)
}

fn routes() -> Option<shadow_deploy::records::Entries> {
    Some([("ROUTER".to_string(), "app.router".to_string())].into_iter().collect())
}

#[tokio::test]
async fn the_settings_and_layers_work_in_router_handle() {
    let (mut envs, h, _store, _dir) = codebase(APP).await;
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 7);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_server_applies_settings_layers_and_compression() {
    let (mut envs, h, store, dir) = codebase(APP).await;
    envs.create("prod", routes(), Some(vec!["Log".into()]), None, "human:morgan").await.unwrap();
    let promoted = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let rec = promoted.record;
    // The settings are in the signed record, by route, and in the evidence.
    let settings = serde_json::to_value(rec.route_settings.as_ref().unwrap()).unwrap();
    assert_eq!(settings["POST /import"], json!({"body": 2048}));
    assert_eq!(settings["GET /items"]["cors"]["origins"], json!(["https://app.example"]));
    assert!(settings.get("GET /doc").is_none());
    let routed = promoted.evidence.routed.unwrap();
    let import = routed.iter().find(|r| r.route == "POST /import").unwrap();
    assert_eq!(import.describe(), "from app.router: app.import; reads up to 2 KiB");
    let items = routed.iter().find(|r| r.route == "GET /items").unwrap();
    assert_eq!(items.settings, vec!["cors https://app.example".to_string()]);
    let doc = routed.iter().find(|r| r.route == "GET /doc").unwrap();
    assert_eq!(
        doc.chain,
        vec![
            "layer Layer.securityHeaders({frameAncestors: [\"none\"], hsts: 31536000, referrerPolicy: \"no-referrer\"})".to_string(),
            "layer Layer.requestId".into(),
            "layer Layer.etag".into()
        ]
    );

    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, ..Default::default() };
    let srv = serve(Codebase::new(store), server_envs, "prod", opts, Log::new(move |line| sink.lock().unwrap().push(line.said()))).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let c = reqwest::Client::builder().no_gzip().no_brotli().build().unwrap();

    // CORS: the preflight is answered from the policy; answers carry the origin.
    let r = c
        .request(reqwest::Method::OPTIONS, format!("{base}/items"))
        .header("origin", "https://app.example")
        .header("access-control-request-method", "POST")
        .header("access-control-request-headers", "content-type")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 204);
    assert_eq!(r.headers()["access-control-allow-origin"], "https://app.example");
    assert_eq!(r.headers()["access-control-allow-methods"], "GET, POST");
    let r = c.post(format!("{base}/items")).header("origin", "https://app.example").body(r#"{"name":"pen"}"#).send().await.unwrap();
    assert_eq!(r.headers()["access-control-allow-origin"], "https://app.example");
    assert_eq!(r.text().await.unwrap(), "added pen");
    let r = c.get(format!("{base}/items")).header("origin", "https://evil.example").send().await.unwrap();
    assert!(r.headers().get("access-control-allow-origin").is_none());
    // A preflight for a path with no policy is the plain OPTIONS answer.
    let r = c
        .request(reqwest::Method::OPTIONS, format!("{base}/doc"))
        .header("origin", "https://app.example")
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_eq!((r.status().as_u16(), r.headers().get("access-control-allow-origin").is_none()), (204, true));

    // The route's limit applies before the body is read; other routes keep 1 MiB.
    let r = c.post(format!("{base}/import")).body("x".repeat(2048)).send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), "read 2048");
    let r = c.post(format!("{base}/import")).body("x".repeat(2049)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 413);
    let r = c.post(format!("{base}/items")).body("x".repeat(4096)).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 400, "past the import limit but within the default");

    // Layers: an ETag and 304, a request id that prefixes the Log line, the security headers.
    let r = c.get(format!("{base}/doc")).send().await.unwrap();
    let tag = r.headers()["etag"].to_str().unwrap().to_string();
    assert_eq!(r.headers()["x-frame-options"], "DENY");
    assert_eq!(r.headers()["strict-transport-security"], "max-age=31536000");
    assert!(r.headers().get("content-encoding").is_none(), "not asked for");
    assert_eq!(r.text().await.unwrap().len(), 2400);
    let r = c.get(format!("{base}/doc")).header("if-none-match", &tag).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 304);
    let r = c.get(format!("{base}/who")).send().await.unwrap();
    let id = r.headers()["x-request-id"].to_str().unwrap().to_string();
    assert_eq!(id.len(), 24, "{id}");
    assert_eq!(r.text().await.unwrap(), id);
    assert!(lines.lock().unwrap().iter().any(|l| l.contains(&format!("[{id}] asked who"))), "{:?}", lines.lock().unwrap());

    // Compression: brotli or gzip for text of 1 KiB or more, with a weak ETag; short bodies as they are.
    for (asked, coding) in [("gzip, deflate", "gzip"), ("gzip, br", "br")] {
        let r = c.get(format!("{base}/doc")).header("accept-encoding", asked).send().await.unwrap();
        assert_eq!(r.headers()["content-encoding"], coding);
        assert_eq!(r.headers()["vary"], "accept-encoding");
        assert_eq!(r.headers()["etag"].to_str().unwrap(), format!("W/{tag}"));
        let bytes = r.bytes().await.unwrap();
        assert!(bytes.len() < 400, "{coding}: {} bytes", bytes.len());
        let plain = if coding == "gzip" {
            let mut s = String::new();
            std::io::Read::read_to_string(&mut flate2::read::GzDecoder::new(&bytes[..]), &mut s).unwrap();
            s
        } else {
            let mut out = vec![];
            brotli::BrotliDecompress(&mut &bytes[..], &mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        assert_eq!(plain.len(), 2400);
    }
    let r = c.get(format!("{base}/doc")).header("accept-encoding", "gzip").header("if-none-match", format!("W/{tag}")).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 304, "a weak tag from a compressed answer still matches");
    let r = c.get(format!("{base}/items")).header("accept-encoding", "gzip, br").send().await.unwrap();
    assert!(r.headers().get("content-encoding").is_none());
    srv.stop().await;
}

/// Pages come with a policy and a `referrer-policy` of their own.
const FRAMED: &str = r#"
type app.Msg = Up
fn app.next(n: Int, m: app.Msg): Int { n + 1 }
fn app.view(n: Int): Html<app.Msg> { <button on:click={Up}>{n}</button> }
fn app.page(_req: Request): Html { Html.page("Home", <h1>Hi</h1>) }
fn app.live(_req: Request): Response { Live.app("Count", fn() => 0, app.next, app.view) }
fn app.unframed(_req: Request): Response { Response.html(200, <p>Hi</p>) |> Response.withHeader("x-frame-options", "DENY") }
fn app.routes(): Router { Router.routes([Route.get("/page", app.page), Route.get("/live", app.live), Route.get("/unframed", app.unframed)]) }

fn app.in(r: Router, frame: List<Text>, referrer: Text): Router {
  Router.layer(r, Layer.securityHeaders(SecurityHeaders { hsts: 0, frameAncestors: frame, referrerPolicy: referrer }))
}
fn app.has(r: Router, path: Text, frame: Text, old: Option<Text>, referrer: Text): Bool / {Test} {
  let res = Router.handle(r, Request.new("GET", path, ""));
  let policy = Option.withDefault(Response.header(res, "content-security-policy"), "");
  Text.contains(policy, "; base-uri 'none'; frame-ancestors ${frame}; form-action 'self'")
    && Response.header(res, "x-frame-options") == old && Response.header(res, "referrer-policy") == Some(referrer)
}
fn app.router(): Router { app.in(app.routes(), ["self"], "no-referrer") }

test app.withoutTheLayer { app.has(app.routes(), "/page", "'none'", None, "same-origin") }

test app.theLayerSaysWhoMayFrameAPage {
  let partner = app.in(app.routes(), ["self", "https://partner.example"], "no-referrer");
  app.has(partner, "/page", "'self' https://partner.example", None, "no-referrer")
    && app.has(partner, "/live", "'self' https://partner.example", None, "no-referrer")
}

test app.theInnerOneCounts {
  let own = app.in(app.in(app.routes(), ["self"], "origin"), ["none"], "no-referrer");
  let none = app.in(app.in(app.routes(), ["none"], "same-origin"), ["self"], "no-referrer");
  app.has(own, "/page", "'self'", Some("SAMEORIGIN"), "origin") && app.has(none, "/page", "'none'", Some("DENY"), "same-origin")
}

test app.whatTheHandlerSaidStays {
  app.has(app.in(app.routes(), ["self"], "same-origin"), "/unframed", "'none'", Some("DENY"), "same-origin")
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_layer_says_who_may_frame_a_page() {
    let (mut envs, h, store, dir) = codebase(FRAMED).await;
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 4);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }

    // A browser goes by every policy it gets, so there is one, also for the first answer of a live view.
    envs.create("prod", routes(), Some(vec![]), None, "human:morgan").await.unwrap();
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, ..Default::default() };
    let srv = serve(Codebase::new(store), server_envs, "prod", opts, Log::none()).await.unwrap();
    for (path, says) in [("page", "<h1>Hi</h1>"), ("live", "<div live-app>")] {
        let r = reqwest::get(format!("http://{}/{path}", srv.addr)).await.unwrap();
        for (name, value) in
            [("content-security-policy", "; frame-ancestors 'self'; "), ("referrer-policy", "no-referrer"), ("content-type", "text/html; charset=utf-8")]
        {
            let sent: Vec<&str> = r.headers().get_all(name).iter().map(|v| v.to_str().unwrap()).collect();
            assert!(sent.len() == 1 && sent[0].contains(value), "/{path} {name}: {sent:?}");
        }
        assert!(r.text().await.unwrap().contains(says));
    }
    srv.stop().await;
}

/// A page shows its own pictures, and those of the sites that the routers around it name.
const PICTURES: &str = r#"
type app.Msg = Up
fn app.next(n: Int, m: app.Msg): Int { n + 1 }
fn app.view(n: Int): Html<app.Msg> { <button on:click={Up}>{n}</button> }
fn app.page(_req: Request): Html { Html.page("Home", <h1>Hi</h1>) }
fn app.live(_req: Request): Response { Live.app("Count", fn() => 0, app.next, app.view) }
fn app.text(_req: Request): Text { "Hi" }
fn app.none(_req: Request): Response { Response.html(404, <p>Hi</p>) }
fn app.routes(): Router { Router.routes([Route.get("/page", app.page), Route.get("/live", app.live), Route.get("/text", app.text)]) |> Router.fallback(app.none) }
fn app.router(): Router {
  Router.merge(
    Router.images(Router.layer(app.routes(), Layer.securityHeaders(SecurityHeaders { hsts: 0, frameAncestors: ["self"], referrerPolicy: "no-referrer" })), ["https://a.example"]),
    Router.routes([Route.get("/own", app.page)]),
  )
}

fn app.policy(r: Router, path: Text): Text / {Test} {
  Option.withDefault(Response.header(Router.handle(r, Request.get(path)), "content-security-policy"), "none")
}
fn app.shows(r: Router, pictures: Text): Bool / {Test} {
  let part = fn(path: Text) => Text.contains(app.policy(r, path), "; ${pictures}; object-src 'none'; ");
  part("/page") && part("/live") && part("/nowhere") && app.policy(r, "/text") == "none"
}

test app.itsOwn { app.shows(app.routes(), "img-src 'self' data:") }
test app.namedOnes {
  app.shows(Router.images(app.routes(), ["https://a.example", "http://localhost:9000", "https://a.example"]), "img-src 'self' data: https://a.example http://localhost:9000")
}
test app.eachRouterNamesSome {
  app.shows(Router.images(Router.images(app.routes(), ["https://a.example"]), ["https://*.b.example", "https://a.example"]), "img-src 'self' data: https://a.example https://*.b.example")
}
test app.any { app.shows(Router.images(Router.images(app.routes(), ["https://a.example"]), ["*"]), "img-src 'self' data: *") }
test app.onlyInTheRouter {
  Text.contains(app.policy(app.router(), "/page"), "img-src 'self' data: https://a.example;") && Text.contains(app.policy(app.router(), "/page"), "frame-ancestors 'self'")
    && Text.contains(app.policy(app.router(), "/own"), "img-src 'self' data:;")
}
"#;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_router_names_the_sites_whose_pictures_its_pages_show() {
    let (mut envs, h, store, dir) = codebase(PICTURES).await;
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 5);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }

    envs.create("prod", routes(), Some(vec![]), None, "human:morgan").await.unwrap();
    let promoted = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let settings = serde_json::to_value(promoted.record.route_settings.as_ref().unwrap()).unwrap();
    assert_eq!((&settings["GET /page"], settings.get("GET /own")), (&json!({"images": ["https://a.example"]}), None));
    let page = promoted.evidence.routed.unwrap().into_iter().find(|r| r.route == "GET /page").unwrap();
    assert!(page.describe().ends_with("app.page; pictures from https://a.example"), "{}", page.describe());

    let server_envs =
        Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("server-keys"), store.clone()).unwrap(), EnvOptions::default());
    let srv = serve(Codebase::new(store), server_envs, "prod", crate::web::local(), Log::none()).await.unwrap();
    for (path, status, pictures) in [
        ("page", 200, "img-src 'self' data: https://a.example"),
        ("live", 200, "img-src 'self' data: https://a.example"),
        ("nowhere", 404, "img-src 'self' data: https://a.example"),
        ("own", 200, "img-src 'self' data:"),
    ] {
        let r = reqwest::Client::new().get(format!("http://{}/{path}", srv.addr)).header("accept", "text/html").send().await.unwrap();
        let policies: Vec<&str> = r.headers().get_all("content-security-policy").iter().map(|v| v.to_str().unwrap()).collect();
        let has = policies.len() == 1 && policies[0].split("; ").any(|p| p == pictures);
        assert!(r.status().as_u16() == status && has, "/{path}: {} {policies:?}", r.status());
    }
    srv.stop().await;
}

const TWO_POLICIES: &str = r#"
fn two.a(_req: Request): Text { "a" }
fn two.b(_req: Request): Text { "b" }
fn two.router(): Router {
  Router.all([
    Router.cors(Router.routes([Route.get("/x", two.a)]), Cors { origins: ["https://a.example"], methods: ["GET"], headers: [], credentials: false, maxAge: 0 }),
    Router.cors(Router.routes([Route.post("/x", two.b)]), Cors { origins: ["https://b.example"], methods: ["POST"], headers: [], credentials: false, maxAge: 0 }),
  ])
}
"#;

#[tokio::test]
async fn promote_refuses_settings_that_cannot_hold() {
    let (mut envs, h, _store, _dir) = codebase(TWO_POLICIES).await;
    let r = Some([("ROUTER".to_string(), "two.router".to_string())].into_iter().collect());
    envs.create("prod", r, Some(vec![]), None, "human:morgan").await.unwrap();
    let Err(e) = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await else { panic!("promoted two CORS policies on one path") };
    assert!(e.message().contains("GET /x and POST /x have different CORS policies"), "{}", e.message());

    for (bad, says) in [
        (
            r#"Router.cors(Router.routes([Route.get("/x", two.a)]), Cors { origins: ["*"], methods: ["GET"], headers: [], credentials: true, maxAge: 0 })"#,
            "browsers refuse credentials with \"*\"",
        ),
        (
            r#"Router.cors(Router.routes([Route.get("/x", two.a)]), Cors { origins: ["https://a.example/app"], methods: ["GET"], headers: [], credentials: false, maxAge: 0 })"#,
            "is not an origin: write \"https://a.example\"",
        ),
        (r#"Router.limit(Router.routes([Route.get("/x", two.a)]), Limits { body: 2000000000000 })"#, "body is 0 to 1099511627776 bytes (1 TiB)"),
        // Larger than a body that is read whole can be.
        (r#"Router.limit(Router.routes([Route.get("/x", two.a)]), Limits { body: 40000000 })"#, "Request.readStream"),
        (
            r#"Router.layer(Router.routes([Route.get("/x", two.a)]), Layer.securityHeaders(SecurityHeaders { hsts: 0, frameAncestors: ["none"], referrerPolicy: "sometimes" }))"#,
            "referrerPolicy \"sometimes\" is not one of",
        ),
        (
            r#"Router.cors(Router.routes([Route.get("/x", two.a)]), Cors { origins: ["https://*.a.example"], methods: ["GET"], headers: [], credentials: false, maxAge: 0 })"#,
            "\"https://*.a.example\" is not an origin: name each one, or allow any with [\"*\"]",
        ),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), [])"#,
            "Router.images needs at least one site, as in [\"https://images.example\"], or [\"*\"] for any",
        ),
        (r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["*", "https://a.example"])"#, "\"*\" already means every site, so list it alone"),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["https://a.example/photos"])"#,
            "\"https://a.example/photos\" is not a site: write \"https://a.example\"",
        ),
        (r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["A.example"])"#, "\"A.example\" is not a site: write \"https://a.example\""),
        (r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["https://*.A.example:443"])"#, "is not a site: write \"https://*.a.example\""),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["https://*.com"])"#,
            "\"https://*.com\" is not a site: a site is scheme://host[:port], with no path",
        ),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["https://a.example; script-src *"])"#,
            "is not a site: a site is scheme://host[:port], with no path",
        ),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["https://a.example;script-src"])"#,
            "is not a site: a site is scheme://host[:port], with no path",
        ),
        (r#"Router.images(Router.routes([Route.get("/x", two.a)]), ["data:"])"#, "\"data:\" is not a site"),
        (
            r#"Router.images(Router.routes([Route.get("/x", two.a)]), List.map(List.range(0, 101), fn(n) => "https://a${n}.example"))"#,
            "101 sites are more than the 100 that a page can name: write \"https://*.example.com\" for all those of one domain",
        ),
    ] {
        let src = format!("fn two.router(): Router {{ {bad} }}");
        let req = EditRequest { source: Some(src), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
        envs.cb.edit("main", &req).await.unwrap();
        let h = envs.cb.ns_hash_of("main").await.unwrap();
        let Err(e) = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await else { panic!("promoted {bad}") };
        assert!(e.message().contains(says), "{bad}: {}", e.message());
    }
}

const ROLLBACK: &str = r#"
fn rb.a(req: Request): Text { Request.body(req) }
fn rb.router(): Router { Router.limit(Router.routes([Route.post("/x", rb.a)]), Limits { body: 10 }) }
"#;

#[tokio::test]
async fn rollback_restores_the_settings_served_before() {
    let (mut envs, h1, _store, _dir) = codebase(ROLLBACK).await;
    let r = Some([("ROUTER".to_string(), "rb.router".to_string())].into_iter().collect());
    envs.create("prod", r, Some(vec![]), None, "human:morgan").await.unwrap();
    let rec = envs.promote("prod", &h1, "human:morgan", PromoteOptions::default()).await.unwrap().record;
    assert_eq!(serde_json::to_value(&rec.route_settings).unwrap(), json!({"POST /x": {"body": 10}}));
    let src = r#"fn rb.router(): Router { Router.routes([Route.post("/x", rb.a)]) }"#;
    envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    let h2 = envs.cb.ns_hash_of("main").await.unwrap();
    let rec = envs.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap().record;
    assert!(rec.route_settings.is_none());
    assert!(!serde_json::to_string(&rec).unwrap().contains("\"routeSettings\""));
    let rec = envs.rollback("prod", None, "human:morgan", None).await.unwrap();
    assert_eq!(serde_json::to_value(&rec.route_settings).unwrap(), json!({"POST /x": {"body": 10}}));
    assert_eq!(rec.ns.as_deref(), Some(h1.as_str()));
}

/// The tutorial's board (examples/tutorial/16-web-settings.shd): its tests pass, and promote
/// carries its settings.
#[tokio::test]
async fn the_tutorial_board() {
    const BOARD: &str = include_str!("../../../../../examples/tutorial/16-web-settings.shd");
    let (mut envs, h, _store, _dir) = codebase(BOARD).await;
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 4);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }
    let r = Some([("ROUTER".to_string(), "board.router".to_string())].into_iter().collect());
    envs.create("dev", r, Some(vec!["Log".into()]), None, "human:morgan").await.unwrap();
    let promoted = envs.promote("dev", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let settings = serde_json::to_value(promoted.record.route_settings.unwrap()).unwrap();
    assert_eq!(settings["POST /import"], json!({"body": 4194304}));
    assert_eq!(settings["POST /cards"]["cors"]["maxAge"], json!(600));
    let import = promoted.evidence.routed.unwrap().into_iter().find(|r| r.route == "POST /import").unwrap();
    assert!(import.describe().ends_with("board.import; reads up to 4 MiB"), "{}", import.describe());
}
