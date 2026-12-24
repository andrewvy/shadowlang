//! HTTP library phase 2 over HTTP: an environment whose routes come from a router function
//! (`--router`), flattened at promote. Guards answer first with their Err or pass their value
//! on, layers wrap what is under them, `ANY` routes and the fallback answer what is left.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
type Account = { name: Text, admin: Bool }

// A guard: Ok passes the account on to what is under it, Err is the answer.
fn app.caller(req: Request): Result<Account, HttpError> {
  match Request.bearer(req) {
    Some(t) => if t == "ann" { Ok(Account { name: "ann", admin: true }) } else { if t == "bob" { Ok(Account { name: "bob", admin: false }) } else { Err(HttpError.unauthorized("unknown token")) } },
    None => Err(HttpError.unauthorized("send Authorization: Bearer <token>")),
  }
}

// A guard inside another gets the outer one's value first.
fn app.admin(a: Account, req: Request): Result<Account, HttpError> {
  if a.admin { Ok(a) } else { Err(HttpError.forbidden("admins only")) }
}

// A guard may answer with a Response of its own.
fn app.open(req: Request): Result<Unit, Response> {
  match Request.query(req, "closed") {
    Some(_) => Err(Response.text(503, "closed for today")),
    None => Ok(()),
  }
}

// A layer: generic over what it wraps, so a route's effects are the layer's and the handler's.
fn app.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} {
  Response.withHeader(next(req), "x-stamp", Request.method(req) ++ " " ++ Request.path(req))
}

fn app.counted<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Db, e} {
  Db.put("seen", Int.toText(Option.withDefault(Option.andThen(Db.get("seen"), Text.toInt), 0) + 1));
  next(req)
}

fn app.hello(req: Request): Text { "hello" }
fn app.note(req: Request): Result<Text, HttpError> { Ok("note " ++ Request.need(req, "id")?) }
fn app.me(a: Account, req: Request): Account { a }
fn app.secret(a: Account, req: Request): Result<Text, HttpError> { if a.name == "ann" { Ok("for " ++ a.name) } else { Err(HttpError.conflict("never")) } }
fn app.files(req: Request): Text { Request.method(req) ++ " " ++ Option.withDefault(Request.param(req, "path"), "") }
fn app.seen(req: Request): Option<Text> / {Db} { Db.get("seen") }
fn app.missing(req: Request): Response { Response.text(404, "nothing at " ++ Request.path(req)) }

fn app.router(): Router {
  let api = Router.routes([
    Route.get("/me", app.me),
    Route.with(app.admin, Router.routes([Route.get("/secret", app.secret)])),
  ]);
  Router.fallback(
    Router.layer(
      Router.routes([
        Route.get("/", app.hello),
        Route.get("/notes/:id", app.note),
        Route.any("/files/*path", app.files),
        Route.with(app.open, Router.routes([Route.get("/seen", app.seen)])),
        Router.nest("/api", Router.routes([Route.with(app.caller, api)])),
        Router.nest("/count", Router.layer(Router.routes([Route.post("/", app.hello)]), app.counted)),
      ]),
      app.stamped,
    ),
    app.missing,
  )
}
"#;

async fn parts(r: reqwest::Response) -> (u16, String, Value) {
    let status = r.status().as_u16();
    let stamp = r.headers().get("x-stamp").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let text = r.text().await.unwrap();
    (status, stamp, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn err(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_router_function_serves_its_flattened_routes_with_guards_layers_any_and_a_fallback() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("ROUTER", "app.router")], &["Db"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let get = |path: &str, token: Option<&str>| {
        let mut r = c.get(format!("{base}{path}"));
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        r.send()
    };

    // A plain route behind a layer, and one with a path parameter.
    assert_eq!(parts(get("/", None).await.unwrap()).await, (200, "GET /".into(), json!("hello")));
    assert_eq!(parts(get("/notes/n1", None).await.unwrap()).await, (200, "GET /notes/n1".into(), json!("note n1")));

    // Guards: the first one's Err answers; its Ok goes to the handler, and to the guard inside.
    assert_eq!(parts(get("/api/me", None).await.unwrap()).await, (401, "GET /api/me".into(), err("unauthorized", "send Authorization: Bearer <token>")));
    assert_eq!(parts(get("/api/me", Some("bob")).await.unwrap()).await, (200, "GET /api/me".into(), json!({ "name": "bob", "admin": false })));
    assert_eq!(parts(get("/api/secret", Some("bob")).await.unwrap()).await, (403, "GET /api/secret".into(), err("forbidden", "admins only")));
    assert_eq!(parts(get("/api/secret", Some("ann")).await.unwrap()).await, (200, "GET /api/secret".into(), json!("for ann")));
    assert_eq!(parts(get("/api/secret", Some("eve")).await.unwrap()).await.0, 401);

    // A guard's Response error is sent as it is; Ok(None) from the handler is a 404.
    assert_eq!(parts(get("/seen?closed=1", None).await.unwrap()).await, (503, "GET /seen".into(), json!("closed for today")));
    assert_eq!(parts(get("/seen", None).await.unwrap()).await.0, 404);

    // A layer with an effect of its own, on one nested route; the outer layer wraps it too.
    for _ in 0..2 {
        let (s, stamp, _) = parts(c.post(format!("{base}/count")).send().await.unwrap()).await;
        assert_eq!((s, stamp.as_str()), (200, "POST /count"));
    }
    assert_eq!(parts(get("/seen", None).await.unwrap()).await, (200, "GET /seen".into(), json!(2)), "the text 2");

    // ANY answers every method; a *rest takes the rest of the path.
    let (s, _, v) = parts(c.delete(format!("{base}/files/a/b.txt")).send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!("DELETE a/b.txt")));
    let (s, _, v) = parts(c.put(format!("{base}/files/x")).body("ignored").send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!("PUT x")));

    // The fallback answers what no route matches (it was added after the layer, so unstamped),
    // but not a method the path has no route for: that is 405.
    assert_eq!(parts(get("/nowhere/at/all", None).await.unwrap()).await, (404, String::new(), json!("nothing at /nowhere/at/all")));
    assert_eq!(parts(c.post(format!("{base}/notes/n1")).send().await.unwrap()).await.0, 405, "the path has a GET route: 405 comes before the fallback");
    srv.stop().await;
}

/// A path is written as it reads, and a browser asks for it as a URL has it. A test asks either way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_path_that_a_url_cannot_have_as_it_is_gets_its_route() {
    const CAFE: &str = r#"
fn cafe(): Text { "café" }
fn cup(name: Text): Text { "a cup of ${name}" }
fn app(): Router { Router.routes([Route.get("/café", cafe)]) }
test cafe.bothWays {
  let says = fn(path: Text) => Response.body(Router.handle(app(), Request.get(path)));
  says("/café") == "café" && says("/caf%C3%A9") == "café"
}
"#;
    let (srv, _dir) = web::serve_app_granting(CAFE, &[("ROUTER", "app"), ("GET /café/:name", "cup")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let get = |path: &str| c.get(format!("http://{}{path}", srv.addr)).send();
    for path in ["/café", "/caf%C3%A9", "/caf%c3%a9"] {
        assert_eq!(parts(get(path).await.unwrap()).await, (200, String::new(), json!("café")), "{path}");
    }
    assert_eq!(parts(get("/café/thé").await.unwrap()).await.2, json!("a cup of thé"));
    // What needn't be written so is another path, and code that goes by the path sees it as it is.
    assert_eq!(parts(get("/%63afé").await.unwrap()).await.0, 404);
    srv.stop().await;
}

/// The path that a request's route is found by is the one that its handler, a guard and a test see.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_and_the_code_behind_it_read_one_path() {
    const PATHS: &str = r#"
type At = { name: Text }
type Under = { path: Text }
fn page(req: Request, at: Path<At>): Text { "page ${at.value.name} of ${Request.path(req)}" }
fn file(req: Request, at: Path<Under>): Text { "file ${at.value.path} of ${Request.path(req)}" }
fn missing(req: Request): Response { Response.text(404, "nothing at ${Request.path(req)}") }
fn app(): Router { Router.fallback(Router.routes([Route.get("/pages/:name", page), Route.get("/files/*path", file)]), missing) }
test sameAsServed {
  let says = fn(path: Text) => Response.body(Router.handle(app(), Request.get(path)));
  says("//pages/a") == "page a of /pages/a" && says("/pages//a") == "nothing at /pages//a"
}
"#;
    let (srv, _dir) = web::serve_app_granting(PATHS, &[("ROUTER", "app")], &[], web::local()).await;
    // As they are, since a client's library would tidy some of them up first.
    let get = async |path: &str| {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut to = tokio::net::TcpStream::connect(srv.addr).await.unwrap();
        to.write_all(format!("GET {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").as_bytes()).await.unwrap();
        let mut answer = String::new();
        to.read_to_string(&mut answer).await.unwrap();
        answer.split_once("\r\n\r\n").unwrap().1.to_string()
    };
    for (path, says) in [
        ("/pages/a", "page a of /pages/a"),
        ("/pages/a/", "page a of /pages/a/"),
        ("//pages/a", "page a of /pages/a"),
        ("///pages/a?b=//c", "page a of /pages/a"),
        ("/.//pages/a", "page a of /pages/a"),
        ("/x/..//pages/a", "page a of /pages/a"),
        ("/\\pages/a", "page a of /pages/a"),
        ("/pages//a", "nothing at /pages//a"),
        ("/pages/", "nothing at /pages/"),
        ("/pages//", "nothing at /pages//"),
        ("/files/a//b", "file a//b of /files/a//b"),
        ("/files/https://example.com/a.png", "file https://example.com/a.png of /files/https://example.com/a.png"),
        ("/files//a", "nothing at /files//a"),
        ("//example.com/pages/a", "nothing at /example.com/pages/a"),
    ] {
        assert_eq!(get(path).await, says, "{path}");
    }
    srv.stop().await;
}

/// The tutorial's router (examples/tutorial/15-routers.shd), served as getting-started.md shows it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_tutorials_notes_router_answers_as_the_guide_says() {
    const NOTES: &str = include_str!("../../../../../examples/tutorial/15-routers.shd");
    let (srv, _dir) = web::serve_app_granting(NOTES, &[("ROUTER", "notes.router")], &["Db", "Log"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let send = |method: reqwest::Method, path: &str, token: Option<&str>, body: &str| {
        let mut r = c.request(method, format!("{base}{path}")).body(body.to_string());
        if let Some(t) = token {
            r = r.header("authorization", format!("Bearer {t}"));
        }
        r.send()
    };
    use reqwest::Method as M;
    let (s, _, v) = parts(send(M::GET, "/notes", None, "").await.unwrap()).await;
    assert_eq!((s, v), (401, err("unauthorized", "send Authorization: Bearer <token>")));
    let (s, _, v) = parts(send(M::POST, "/notes", Some("ann-token"), r#"{"title": "Milk run", "body": "2 litres"}"#).await.unwrap()).await;
    assert_eq!((s, v), (201, json!({ "id": "milk-run", "title": "Milk run", "body": "2 litres", "by": "ann" })));
    let (s, _, v) = parts(send(M::GET, "/notes", Some("bob-token"), "").await.unwrap()).await;
    assert_eq!((s, v), (200, json!(["note:milk-run"])));
    let (s, _, v) = parts(send(M::DELETE, "/notes/milk-run", Some("bob-token"), "").await.unwrap()).await;
    assert_eq!((s, v), (403, err("forbidden", "admins only")));
    assert_eq!(parts(send(M::DELETE, "/notes/milk-run", Some("ann-token"), "").await.unwrap()).await.0, 204);
    let (s, _, v) = parts(send(M::GET, "/notes/milk-run", Some("ann-token"), "").await.unwrap()).await;
    assert_eq!((s, v), (404, err("not_found", "no note milk-run")));
    assert_eq!(parts(send(M::POST, "/health", None, "").await.unwrap()).await.0, 200);
    let (s, _, v) = parts(send(M::GET, "/nope", None, "").await.unwrap()).await;
    assert_eq!((s, v), (404, err("not_found", "no route for GET /nope")));
    let (s, _, v) = parts(send(M::PUT, "/notes", Some("ann-token"), "").await.unwrap()).await;
    assert_eq!((s, v), (405, err("method_not_allowed", "/notes does not take PUT; it takes GET, HEAD, POST, OPTIONS")));
}

const MOUNTED: &str = r#"
fn mnt.hello(req: Request): Text { "hello from " ++ Request.path(req) }
fn mnt.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} { Response.withHeader(next(req), "x-stamp", "mounted") }

fn mnt.mount<e>(
  path: Text,
  page: fn(Request) -> Text / {e},
  layers: List<fn(Request, fn(Request) -> Response / {e}) -> Response / {e}>,
): Router / {e} {
  let at = match catch(fn() => if Text.startsWith(path, "/") { path } else { Fail.fail("no slash") }) { Ok(p) => p, Err(_) => "/" ++ path };
  List.fold(layers, Router.routes([Route.get(at, page)]), fn(r, l) => Router.layer(r, l))
}
fn mnt.router(): Router { mnt.mount("hi", mnt.hello, [mnt.stamped, Layer.requireHeader("X-Page", "1")]) }
"#;

/// A helper that handles an effect of its own may build the routes: the functions it is given
/// are still the named ones that the evidence shows and that serve.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_helper_with_a_handler_of_its_own_can_build_the_routes() {
    let (srv, _dir) = web::serve_app(MOUNTED, &[("ROUTER", "mnt.router")], web::local()).await;
    let c = reqwest::Client::new();
    let url = format!("http://{}/hi", srv.addr);
    assert_eq!(parts(c.get(&url).header("x-page", "1").send().await.unwrap()).await, (200, "mounted".into(), json!("hello from /hi")));
    assert_eq!(parts(c.get(&url).send().await.unwrap()).await, (403, String::new(), err("forbidden", "this request needs the header x-page: 1")));
    srv.stop().await;
    let (mut envs, h, _dir) = env_with(MOUNTED, &[("ROUTER", "mnt.router")], &[]).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let route = p.evidence.routed.as_ref().unwrap().iter().find(|r| r.route == "GET /hi").unwrap();
    assert_eq!(route.chain, ["layer Layer.requireHeader(\"x-page\", \"1\")", "layer mnt.stamped"]);
}

const LIMITED: &str = r#"
fn lim.key(req: Request): Text { "ip:" ++ Request.clientIp(req) }
fn lim.hello(_req: Request): Text { "hi" }
fn lim.post(_req: Request): Text { "posted" }
fn lim.router(): Router {
  let pages = Router.layer(Router.routes([Route.get("/x", lim.hello)]), Layer.requireHeader("X-Page", "1"));
  let app = Router.routes([Route.get("/", lim.hello), Route.post("/p", lim.post), Router.nest("/page", pages)]);
  Router.layer(Router.layer(app, Layer.sameOrigin(["https://app.test"])), Layer.rateLimit(lim.key, 1, 5))
}
"#;

/// Builtin layers: a rate limit (through the RateLimit effect), same-origin and required-header
/// rules, as data in each route's chain.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn builtin_layers_limit_rates_and_refuse_cross_origin_and_headerless_requests() {
    let (srv, _dir) = web::serve_app_granting(LIMITED, &[("ROUTER", "lim.router")], &["RateLimit"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let (s, _, v) = parts(c.get(format!("{base}/")).send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!("hi")));
    let (s, _, v) = parts(c.post(format!("{base}/p")).header("origin", "https://evil.test").send().await.unwrap()).await;
    assert_eq!((s, v), (403, err("forbidden", "cross-origin request refused: https://evil.test is not an origin of this app")));
    let (s, _, v) = parts(c.post(format!("{base}/p")).header("origin", "https://app.test").send().await.unwrap()).await;
    assert_eq!((s, v), (200, json!("posted")));
    let (s, _, v) = parts(c.get(format!("{base}/page/x")).send().await.unwrap()).await;
    assert_eq!((s, v), (403, err("forbidden", "this request needs the header x-page: 1")));
    assert_eq!(parts(c.get(format!("{base}/page/x")).header("x-page", "1").send().await.unwrap()).await.0, 200);
    // Five requests spent the bucket (refused ones too: the limit is outermost).
    let r = c.get(format!("{base}/")).send().await.unwrap();
    let retry = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string());
    let (s, _, v) = parts(r).await;
    assert_eq!(s, 429, "{v}");
    assert_eq!(v["error"]["code"], "rate_limited");
    assert!(retry.is_some_and(|r| r.parse::<i64>().unwrap() > 0));
}

/// Promote counts a rate limit's effect on every route under it and names the layers.
#[tokio::test]
async fn builtin_layers_show_in_the_evidence_and_their_effects_need_grants() {
    let e = blocked(LIMITED, &[("ROUTER", "lim.router")], &[]).await;
    assert!(e.contains("GET / needs RateLimit, which prod does not grant") && e.contains("GET /page/x needs RateLimit"), "{e}");
    let (mut envs, h, _dir) = env_with(LIMITED, &[("ROUTER", "lim.router")], &["RateLimit"]).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let routed = p.evidence.routed.clone().unwrap();
    let x = routed.iter().find(|r| r.route == "GET /page/x").unwrap();
    assert_eq!(
        x.chain,
        ["layer Layer.rateLimit(lim.key, 1, 5)", "layer Layer.sameOrigin([\"https://app.test\"])", "layer Layer.requireHeader(\"x-page\", \"1\")"]
    );
    assert_eq!(envs.effects_of(&p.record.entries["GET /"]), ["RateLimit"]);
    // Bad arguments fail the router's evaluation, so promote says so before anything is served.
    let bad = LIMITED.replace("[\"https://app.test\"]", "[\"https://app.test/\"]");
    let e = blocked(&bad, &[("ROUTER", "lim.router")], &["RateLimit"]).await;
    assert!(e.contains("Layer.sameOrigin: \"https://app.test/\" is not an origin: write \"https://app.test\""), "{e}");
    let bad = LIMITED.replace("lim.key, 1, 5", "lim.key, 0, 5");
    let e = blocked(&bad, &[("ROUTER", "lim.router")], &["RateLimit"]).await;
    assert!(e.contains("Layer.rateLimit: perMinute is 1 to 1000000, not 0"), "{e}");
}

const LIMITED_BY: &str = r#"
// The rule picks the bucket and its rate per request, and may read what it needs (here Db).
fn by.rule(req: Request): RateRule / {Db} {
  let burst = Option.withDefault(Option.andThen(Db.get("burst"), Text.toInt), 2);
  RateRule { key: "ip:" ++ Request.clientIp(req), perMinute: 1, burst: burst }
}
fn by.refuse(wait: Int): HttpError {
  HttpError { status: 429, code: "limit", message: "slow down; try again in " ++ Int.toText(wait) ++ " s" }
}
fn by.hello(_req: Request): Text { "hi" }
fn by.router(): Router { Router.layer(Router.routes([Route.get("/", by.hello)]), Layer.rateLimitBy(by.rule, by.refuse)) }
"#;

/// `Layer.rateLimitBy(rule, refuse)`: the bucket and rate come from a function of the request
/// (with effects), the refusal is the program's own HttpError, with retry-after.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_rate_limit_by_rule_answers_with_the_programs_refusal() {
    let (srv, _dir) = web::serve_app_granting(LIMITED_BY, &[("ROUTER", "by.router")], &["RateLimit", "Db"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    for _ in 0..2 {
        let (s, _, v) = parts(c.get(format!("{base}/")).send().await.unwrap()).await;
        assert_eq!((s, v), (200, json!("hi")));
    }
    let r = c.get(format!("{base}/")).send().await.unwrap();
    let retry = r.headers().get("retry-after").map(|v| v.to_str().unwrap().to_string()).unwrap();
    let (s, _, v) = parts(r).await;
    assert_eq!((s, v), (429, err("limit", &format!("slow down; try again in {retry} s"))));
    assert!(retry.parse::<i64>().unwrap() > 0);
}

/// Promote names the rule and the refusal in the chain, and counts their effects and RateLimit.
#[tokio::test]
async fn a_rate_limit_by_rule_shows_in_the_evidence_with_its_effects() {
    let e = blocked(LIMITED_BY, &[("ROUTER", "by.router")], &["RateLimit"]).await;
    assert!(e.contains("GET / needs Db, which prod does not grant"), "{e}");
    let (mut envs, h, _dir) = env_with(LIMITED_BY, &[("ROUTER", "by.router")], &["RateLimit", "Db"]).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let routed = p.evidence.routed.clone().unwrap();
    assert_eq!(routed[0].chain, ["layer Layer.rateLimitBy(by.rule, by.refuse)"]);
    let mut effects = envs.effects_of(&p.record.entries["GET /"]);
    effects.sort();
    assert_eq!(effects, ["Db", "RateLimit"]);
}

/// An environment `prod` with these routes and grants, and the namespace of `src`.
async fn env_with(src: &str, routes: &[(&str, &str)], grants: &[&str]) -> (Environments, String, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = routes.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(grants.iter().map(|g| g.to_string()).collect()), None, "human:morgan").await.unwrap();
    (envs, h, dir)
}

/// What `shadow edit` says about `src`: empty when it checks.
async fn edit_error(src: &str) -> String {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store);
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    match cb.edit("main", &req).await {
        Ok(_) => String::new(),
        Err(e) => format!("{e:?}"),
    }
}

async fn blocked(src: &str, routes: &[(&str, &str)], grants: &[&str]) -> String {
    let (mut envs, h, _dir) = env_with(src, routes, grants).await;
    match envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await {
        Ok(_) => panic!("promote should be blocked"),
        Err(e) => e.to_string(),
    }
}

/// Promote flattens the router into the table it serves: plain routes point at their handler,
/// guarded or layered ones at a definition made for the chain, whose effects are the chain's;
/// the evidence names what runs for each route, and the same router flattens the same way.
#[tokio::test]
async fn promote_flattens_a_router_and_records_each_routes_chain() {
    let (mut envs, h, _dir) = env_with(APP, &[("ROUTER", "app.router"), ("GET /plain", "app.hello")], &["Db"]).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let e = &p.record.entries;
    let keys: Vec<&str> = e.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        ["ROUTER", "GET /plain", "GET /", "GET /notes/:id", "ANY /files/*path", "GET /seen", "GET /api/me", "GET /api/secret", "POST /count", "FALLBACK"]
    );
    assert_eq!(e["ROUTER"], ns["app.router"]);
    assert_eq!(e["FALLBACK"], ns["app.missing"], "nothing in front of the fallback: it is served as the handler itself");
    assert_ne!(e["GET /"], ns["app.hello"], "behind a layer: a chain definition");
    assert!(!ns.values().any(|x| x == &e["GET /api/secret"]));
    // The chain definition: fn(Request) -> Response, with the effects of everything in it.
    assert_eq!(envs.effects_of(&e["POST /count"]), ["Db"]);
    assert_eq!(envs.effects_of(&e["GET /seen"]), ["Db"]);
    assert!(envs.effects_of(&e["GET /api/me"]).is_empty());
    let d = envs.cb.get_def(&e["GET /api/secret"]).await.unwrap();
    let sig = serde_json::to_value(&d.as_term().unwrap().sig).unwrap();
    assert_eq!(sig, json!({ "t": "fn", "params": [{ "t": "Request" }], "ret": { "t": "Response" }, "eff": [] }));

    let routed = p.evidence.routed.clone().unwrap();
    let secret = routed.iter().find(|r| r.route == "GET /api/secret").unwrap();
    assert_eq!((secret.router.as_str(), secret.handler.as_str()), ("app.router", "app.secret"));
    assert_eq!(secret.chain, ["layer app.stamped", "guard app.caller", "guard app.admin"]);
    let count = routed.iter().find(|r| r.route == "POST /count").unwrap();
    assert_eq!(count.chain, ["layer app.stamped", "layer app.counted"]);
    assert!(routed.iter().find(|r| r.route == "FALLBACK").unwrap().chain.is_empty());
    assert!(!routed.iter().any(|r| r.route == "GET /plain"), "a --route is not the router's");
    let delta = p.evidence.effect_delta.iter().find(|d| d.route == "POST /count").unwrap();
    assert_eq!(delta.added, ["Db"]);
    assert!(!p.evidence.effect_delta.iter().any(|d| d.route == "ROUTER"));

    // The same router flattens to the same table: promoting again changes nothing served.
    let again = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    assert_eq!(again.record.entries, p.record.entries);
    // While a router is configured, its routes are not staged removals.
    let st = envs.staged_routes(&again.record).await.unwrap();
    assert!(st.added.is_empty() && st.removed.is_empty() && st.changed.is_empty(), "{:?}", (st.added, st.removed, st.changed));
}

/// A route's effects are its guards', layers' and handler's together, checked against grants.
#[tokio::test]
async fn a_layers_and_a_guards_effects_count_on_every_route_under_them() {
    let e = blocked(APP, &[("ROUTER", "app.router")], &[]).await;
    assert!(e.contains("POST /count needs Db, which prod does not grant"), "{e}");
    assert!(e.contains("GET /seen needs Db"), "{e}");
    assert!(!e.contains("GET /api/me needs"), "{e}");
    let src = r#"
fn g(req: Request): Result<Int, HttpError> / {Clock} { Ok(Clock.now()) }
fn h(n: Int, req: Request): Text { Int.toText(n) }
fn r(): Router { Router.routes([Route.with(g, Router.routes([Route.get("/t", h)]))]) }
"#;
    let e = blocked(src, &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("GET /t needs Clock, which prod does not grant"), "{e}");
}

const SETUP: &str = r#"
type Link = { url: Text }
table links: Table<Text, Link>
table archive: Table<Text, Link>

// What a library has: it knows nothing of the app's tables and functions.
type lib.Setup<e> = { home: Text, on: fn(Text) -> Int / {e}, pages: Table<Text, Link, {e}> }
type lib.Signed<e> = { who: Text, setup: lib.Setup<{e}> }
fn lib.signIn<e>(s: lib.Setup<{e}>, req: Request): Text / {e} { Int.toText(s.on("in")) ++ s.home }
fn lib.count<e>(s: lib.Setup<{e}>): Html / {e} { <p>{Table.count(s.pages)}</p> }
fn lib.signed<e>(s: lib.Setup<{e}>, req: Request): Result<lib.Signed<{e}>, HttpError> / {Clock} {
  let _ = Clock.now();
  Ok(lib.Signed { who: "ann", setup: s })
}
fn lib.me<e>(s: lib.Signed<{e}>, req: Request): Text / {e} { s.who ++ Int.toText(s.setup.on("me")) }
fn lib.about<e>(_s: lib.Setup<{e}>, req: Request): Text { "about" }
fn lib.routes<e>(): Router<lib.Setup<{e}>> {
  Router.routes([
    Route.get("/in", lib.signIn),
    Route.get("/count", lib.count),
    Route.get("/about", lib.about),
    Route.with(lib.signed, Router.routes([Route.get("/me", lib.me)])),
  ])
}

fn note(what: Text): Int / {Db<links>} { Table.put(links, what, Link { url: what }); Table.count(links) }
fn setup(req: Request): Result<lib.Setup<{Db<links>}>, HttpError> { Ok(lib.Setup { home: "/home", on: note, pages: links }) }
fn app(): Router { Router.routes([Route.with(setup, lib.routes())]) }
"#;

/// A library's routes run the app's own functions, and work on its tables, through the value the
/// app's guard passes on. Each route performs just what that value's type says.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_librarys_routes_perform_what_the_app_hands_them() {
    let (mut envs, h, _dir) = env_with(SETUP, &[("ROUTER", "app")], &["Db<links>", "Clock"]).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let e = &p.record.entries;
    for route in ["GET /in", "GET /count"] {
        assert_eq!(envs.effects_of(&e[route]), ["Db<links>"], "{route}");
    }
    assert!(envs.effects_of(&e["GET /about"]).is_empty(), "it runs nothing it was handed");
    assert_eq!(envs.effects_of(&e["GET /me"]), ["Clock", "Db<links>"]);

    let refused = blocked(SETUP, &[("ROUTER", "app")], &["Db<archive>", "Clock"]).await;
    for route in ["GET /in", "GET /count", "GET /me"] {
        assert!(refused.contains(&format!("{route} needs Db<links>, which prod does not grant")), "{refused}");
    }

    let (srv, _dir) = web::serve_app_granting(SETUP, &[("ROUTER", "app")], &["Db<links>", "Clock"], web::local()).await;
    let get = async |path: &str| reqwest::get(format!("http://{}{path}", srv.addr)).await.unwrap().text().await.unwrap();
    assert_eq!(get("/in").await, "1/home");
    assert_eq!(get("/me").await, "ann2");
    assert!(get("/count").await.contains("<p>2</p>"));
}

/// The guard says which effects: without one, or with another value, no route is served.
#[tokio::test]
async fn a_librarys_routes_need_the_guard_they_are_written_for() {
    // An effect of the app's own has no handler at a route.
    let local = SETUP
        .replace("fn note(what: Text): Int / {Db<links>} {", "fn note(what: Text): Int / {Db<links>, Fail<Text>} {")
        .replace("Setup<{Db<links>}>, HttpError", "Setup<{Db<links>, Fail<Text>}>, HttpError");
    let e = edit_error(&local).await;
    assert!(e.contains("S0337") && e.contains("performs `Fail<Text>` when nothing can handle it any more"), "{e}");
    // Without a guard.
    let bare = format!("{SETUP}\nfn bare(): Router {{ lib.routes() }}");
    let e = edit_error(&bare).await;
    assert!(e.contains("S0302"), "{e}");
    // One that hides what the function performs.
    let hides = SETUP.replace("fn setup(req: Request): Result<lib.Setup<{Db<links>}>", "fn setup(req: Request): Result<lib.Setup<{}>");
    let e = edit_error(&hides).await;
    assert!(e.contains("S0403") && e.contains("Db<links>"), "{e}");
    // A route's function that takes such a value can't be a route by itself.
    let e = blocked(SETUP, &[("GET /in", "lib.signIn")], &["Db", "Clock"]).await;
    assert!(e.contains("generic"), "{e}");
}

/// A layer may put a handler around the request it passes on. What a route leaves to run once it
/// has answered would go past that handler, however the router was put together.
#[tokio::test]
async fn promote_refuses_a_route_that_outlasts_the_handler_of_a_layer() {
    let base = r#"
fn tenant<a, e>(f: fn() -> a / {Db, e}): a / {Db, e} { handle f() with Db { put(k, v) => resume(Db.put("t/" ++ k, v)) } }
fn scoped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Db, e} { tenant(fn() => next(req)) }
fn puts(): Unit / {Stream, Db} { Db.put("a", "1"); Stream.write("x") }
fn streams(_req: Request): Response / {Db} { Response.stream(200, "text/plain", puts) }
fn streamsInside(_req: Request): Response / {Db} { Response.stream(200, "text/plain", fn() => tenant(puts)) }
fn reads(_req: Request): Response / {Db} { Response.stream(200, "text/plain", fn() => Stream.write(Option.withDefault(Db.get("a"), ""))) }
fn page(_req: Request): Text / {Db} { Db.put("a", "1"); "x" }
fn guard(req: Request): Result<Unit, Response> / {Db} { if Request.path(req) == "/" { Ok(()) } else { Err(streams(req)) } }
fn streaming<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Db, e} { if Request.path(req) == "/" { next(req) } else { streams(req) } }
fn dress(r: Router): Router { let quiet = r; quiet |> Router.layer(scoped) }
"#;
    let with = |r: &str| format!("{base}\nfn r(): Router {{ {r} }}");
    let late = |route: &str, from: &str| {
        format!(
            "{route} in r: {from} leaves a function to run once it has answered, which can perform Db.put, and the handler of Db in the layer scoped has ended by then"
        )
    };
    for (router, says) in [
        (r#"Router.routes([Route.get("/", page), Route.get("/s", streams)]) |> Router.layer(scoped)"#, late("GET /s", "streams")),
        (r#"dress(Router.routes([Route.get("/", page), Route.get("/s", streams)]))"#, late("GET /s", "streams")),
        (r#"Router.routes([]) |> Router.fallback(streams) |> Router.layer(scoped)"#, late("FALLBACK", "streams")),
        (r#"Router.routes([Route.with(guard, Router.routes([Route.get("/", page)]))]) |> Router.layer(scoped)"#, late("GET /", "guard")),
        (r#"Router.routes([Route.get("/", page)]) |> Router.layer(streaming) |> Router.layer(scoped)"#, late("GET /", "streaming")),
        // The layer sees what the function's own handler passes on, so that is no way out.
        (r#"Router.routes([Route.get("/s", streamsInside)]) |> Router.layer(scoped)"#, late("GET /s", "streamsInside")),
    ] {
        let e = blocked(&with(router), &[("ROUTER", "r")], &["Db"]).await;
        assert!(e.contains(&says), "{router}\n{e}");
        assert!(!e.contains("GET / in r: page"), "{e}");
    }
    let fine = with(
        r#"Router.routes([
          Route.get("/s", streamsInside),
          Router.nest("/api", Router.routes([Route.get("/", page), Route.get("/reads", reads)]) |> Router.layer(scoped) |> Router.layer(streaming)),
        ])"#,
    );
    let (mut envs, h, _dir) = env_with(&fine, &[("ROUTER", "r")], &["Db"]).await;
    envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
}

/// What promote refuses in a router, with the route and the function named.
#[tokio::test]
async fn promote_refuses_routers_it_cannot_serve() {
    let base = r#"
type Account = { name: Text }
fn caller(req: Request): Result<Account, HttpError> { Ok(Account { name: "a" }) }
fn plainGuard(req: Request): Option<Account> { None }
fn page(req: Request): Text { "x" }
fn other(req: Request): Text { "y" }
fn mine(a: Account, req: Request): Text { a.name }
fn wrongCtx(n: Int, req: Request): Text { "n" }
fn oops(req: Request): Result<Text, Text> { Err("no") }
"#;
    let with = |r: &str| format!("{base}\nfn r(): Router {{ {r} }}");
    // Two routes that match the same requests, in the router or across --route and the router.
    let e = blocked(&with(r#"Router.routes([Route.get("/a/:x", page), Route.get("/a/:y", other)])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("GET /a/:x and GET /a/:y match the same requests"), "{e}");
    let e = blocked(&with(r#"Router.routes([Route.get("/a", page), Route.get("/a", other)])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("r has two routes for GET /a"), "{e}");
    let e = blocked(&with(r#"Router.routes([Route.get("/a", page)])"#), &[("ROUTER", "r"), ("GET /a", "other")], &[]).await;
    assert!(e.contains("GET /a is both a --route of this environment and a route of r"), "{e}");
    // A lambda has no name for the evidence.
    let e = blocked(&with(r#"Router.routes([Route.get("/a", fn(req: Request) => "x")])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("GET /a in r: its handler is a lambda"), "{e}");
    // Guards return Result; what a handler takes must be what the guard passes on.
    let e = blocked(&with(r#"Router.routes([Route.with(plainGuard, Router.routes([Route.get("/a", page)]))])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("GET /a in r: the guard plainGuard returns Option<Account>; a guard returns Result<c, HttpError>"), "{e}");
    // A handler under the wrong guard, or under none, is a type error at edit (Router<c>).
    let e = edit_error(&with(r#"Router.routes([Route.with(caller, Router.routes([Route.get("/a", wrongCtx)]))])"#)).await;
    assert!(e.contains("expected `Int`, found `Account`") && e.contains("in the routes under this guard, which passes on `Account`"), "{e}");
    let e = edit_error(&with(r#"Router.routes([Route.get("/a", mine)])"#)).await;
    assert!(e.contains("expected `Router`, found `Router<Account>`") && e.contains("put them under a guard that passes on `Account`"), "{e}");
    let e = edit_error(&format!(
        "{base}\nfn r(): Router<Account> {{ Router.routes([Route.get(\"/a\", mine)]) }}\nfn top(): Router {{ Router.routes([Route.with(caller, r())]) }}"
    ))
    .await;
    assert!(e.is_empty(), "a Router<Account> under a guard that passes on Account: {e}");
    let e = blocked(&format!("{base}\nfn r(): Router<Account> {{ Router.routes([Route.get(\"/a\", mine)]) }}"), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("the router r returns Router<Account>: its routes take the Account a guard passes on"), "{e}");
    // A handler's Err needs an answer of its own, behind a guard as anywhere.
    let e =
        blocked(&with(r#"Router.routes([Route.with(caller, Router.routes([Route.get("/a", oops)])), Route.get("/b", oops)])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("GET /a returns a Result whose error is Text") && e.contains("GET /b returns a Result whose error is Text"), "{e}");
    // A bad pattern is an error of the router's evaluation.
    let e = blocked(&with(r#"Router.routes([Route.get("a", page)])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("the router r could not be evaluated: Route.get \"a\" must start with /, in `r`, line 2: `Route.get(\"a\", page)`"), "{e}");
    let e = blocked(&with(r#"Router.routes([Route.get("/a/{id}", page)])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains(r#"Route.get "/a/{id}": a value in a path is written as :name, so write "/a/:id", in `r`"#), "{e}");
    let e = blocked(&with(r#"Router.routes([Router.nest("/users/:id", Router.routes([Route.get("/posts/:id", page)]))])"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains(r#"Router.nest: the path "/users/:id/posts/:id" has two values named id: give one another name"#), "{e}");
    let e = blocked(&with(r#"Router.fallback(Router.fallback(Router.routes([]), page), other)"#), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("this router already has a fallback"), "{e}");
    // The router function itself: no parameters, no effects, a Router.
    let e = blocked(&format!("{base}\nfn r(req: Request): Router {{ Router.routes([]) }}"), &[("ROUTER", "r")], &[]).await;
    assert!(e.contains("the router r must be a function that takes nothing, performs no effects and returns a Router"), "{e}");
    let e = blocked(&format!("{base}\nfn r(): Router / {{Clock}} {{ let t = Clock.now(); Router.routes([]) }}"), &[("ROUTER", "r")], &["Clock"]).await;
    assert!(e.contains("performs no effects"), "{e}");
    // ANY and the fallback take the whole Request (a body may or may not come).
    let e = blocked("fn f(id: Text): Text { id }", &[("ANY /x/:id", "f")], &[]).await;
    assert!(e.contains("ANY /x/:id answers any method, so its handler takes one Request"), "{e}");
}
