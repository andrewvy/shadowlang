//! HTTP library phase 4: what the route table answers before any code runs (`405` with
//! `Allow`, `HEAD` served by `GET`, `OPTIONS`, the JSON `404`), `Router.all`, and a whole
//! router run in a test with `Router.handle`, whose `Test` effect no environment can grant.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
type Refusal = { why: Text }

impl Respond<Refusal> {
  fn respond(r: Refusal): Response { Response.withHeader(Response.error(418, r.why), "x-refused", "yes") }
}

fn app.caller(req: Request): Result<Text, HttpError> {
  match Request.bearer(req) {
    Some(t) => Ok(t),
    None => Err(HttpError.unauthorized("send a token")),
  }
}

fn app.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} {
  Response.withHeader(next(req), "x-stamp", Request.method(req))
}

fn app.list(_req: Request): List<Text> { ["a", "b"] }
fn app.add(_req: Request): Text { "added" }
fn app.one(req: Request): Result<Text, HttpError> { Ok("note " ++ Request.need(req, "id")?) }
fn app.drop(who: Text, req: Request): Result<Unit, Refusal> {
  if who == "ann" { Ok(()) } else { Err(Refusal { why: who ++ " may not delete " ++ Option.withDefault(Request.param(req, "id"), "") }) }
}
fn app.teapot(_req: Request): Result<Text, Refusal> { Err(Refusal { why: "short and stout" }) }
fn app.health(_req: Request): Text { "ok" }

fn app.notes(): Router {
  Router.routes([
    Route.get("/notes", app.list),
    Route.post("/notes", app.add),
    Route.get("/notes/:id", app.one),
    Route.with(app.caller, Router.routes([Route.delete("/notes/:id", app.drop)])),
  ])
}

fn app.router(): Router {
  Router.all([
    Router.layer(app.notes(), app.stamped),
    Router.routes([Route.get("/teapot", app.teapot)]),
    Router.routes([Route.post("/health", app.health)]),
  ])
}

test app.listsNotes {
  let res = Router.handle(app.router(), Request.new("GET", "/notes", ""));
  Response.status(res) == 200 && Response.body(res) == "[\"a\",\"b\"]" && Response.header(res, "x-stamp") == Some("GET")
}

test app.pathParams {
  Response.body(Router.handle(app.router(), Request.new("GET", "/notes/n1?x=1", ""))) == "note n1"
}

test app.guardRefusesFirst {
  Response.status(Router.handle(app.router(), Request.new("DELETE", "/notes/n1", ""))) == 401
}

test app.respondImplsAnswer {
  let req = Request.withHeader(Request.new("DELETE", "/notes/n1", ""), "authorization", "Bearer bob");
  let res = Router.handle(app.router(), req);
  Response.status(res) == 418 && Response.header(res, "x-refused") == Some("yes")
    && Response.status(Router.handle(app.router(), Request.withHeader(Request.new("DELETE", "/notes/n1", ""), "authorization", "Bearer ann"))) == 204
    && Response.header(Router.handle(app.router(), Request.new("GET", "/teapot", "")), "x-refused") == Some("yes")
}

test app.wrongMethod {
  let res = Router.handle(app.router(), Request.new("PUT", "/notes", ""));
  Response.status(res) == 405 && Response.header(res, "allow") == Some("GET, HEAD, POST, OPTIONS")
}

test app.headAndOptions {
  let head = Router.handle(app.router(), Request.new("HEAD", "/notes", ""));
  let opts = Router.handle(app.router(), Request.new("OPTIONS", "/notes/n1", ""));
  Response.status(head) == 200 && Response.body(head) == "" && Response.status(opts) == 204 && Response.header(opts, "allow") == Some("GET, HEAD, DELETE, OPTIONS")
}

test app.errorHelpersAnswerJson {
  Response.body(Response.conflict("taken")) == "{\"error\":{\"code\":\"conflict\",\"message\":\"taken\"}}"
    && Response.header(Response.notFound("no note n1"), "content-type") == Some("application/json")
}

test app.noRoute {
  let res = Router.handle(app.router(), Request.new("GET", "/nope", ""));
  let page = Router.handle(app.router(), Request.withHeader(Request.new("GET", "/nope", ""), "accept", "text/html,*/*"));
  Response.status(res) == 404 && Response.body(res) == "{\"error\":{\"code\":\"not_found\",\"message\":\"no route for GET /nope\"}}" && Response.body(page) == "no route\n"
}
"#;

async fn parts(r: reqwest::Response) -> (u16, Option<String>, Value) {
    let status = r.status().as_u16();
    let allow = r.headers().get("allow").map(|v| v.to_str().unwrap().to_string());
    let text = r.text().await.unwrap();
    (status, allow, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn err(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_table_answers_wrong_methods_head_options_and_unmatched_requests() {
    let (srv, _dir) = web::serve_app_granting(APP, &[("ROUTER", "app.router")], &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    use reqwest::Method as M;
    let send = |m: M, path: &str| c.request(m, format!("{base}{path}")).send();

    assert_eq!(parts(send(M::GET, "/notes").await.unwrap()).await, (200, None, json!(["a", "b"])));
    // A path with routes, but not for this method: 405 naming what it takes.
    assert_eq!(
        parts(send(M::PUT, "/notes").await.unwrap()).await,
        (405, Some("GET, HEAD, POST, OPTIONS".into()), err("method_not_allowed", "/notes does not take PUT; it takes GET, HEAD, POST, OPTIONS"))
    );
    assert_eq!(parts(send(M::GET, "/health").await.unwrap()).await.0, 405);
    // HEAD is answered by GET, with the GET's headers and no body.
    let r = send(M::HEAD, "/notes/n1").await.unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(r.headers().get("x-stamp").unwrap(), "HEAD");
    assert_eq!(r.headers().get("content-length").map(|v| v.to_str().unwrap().to_string()), Some("7".into()), "the GET's length");
    assert_eq!(r.text().await.unwrap(), "");
    // OPTIONS without a route or CORS policy: 204 with Allow.
    assert_eq!(parts(send(M::OPTIONS, "/notes/n1").await.unwrap()).await, (204, Some("GET, HEAD, DELETE, OPTIONS".into()), json!("")));
    // No route: JSON for an API client, a page for a browser.
    assert_eq!(parts(send(M::GET, "/nope").await.unwrap()).await, (404, None, err("not_found", "no route for GET /nope")));
    let r = c.get(format!("{base}/nope")).header("accept", "text/html").send().await.unwrap();
    let (status, body) = (r.status().as_u16(), r.text().await.unwrap());
    assert!(status == 404 && body.contains("There is nothing at /nope."), "{body}");
    // The Respond impl answers over HTTP as it does in Router.handle.
    let r = send(M::GET, "/teapot").await.unwrap();
    assert_eq!(r.headers().get("x-refused").unwrap(), "yes");
    assert_eq!(parts(r).await, (418, None, err("client_error", "short and stout")));
    srv.stop().await;
}

async fn codebase(app: &str) -> (Environments, String, tempfile::TempDir) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest { source: Some(app.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let out = envs.cb.edit("main", &req).await;
    assert!(out.is_ok(), "{:?}", out.err().map(|e| e.message()));
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    (envs, h, dir)
}

#[tokio::test]
async fn router_handle_runs_a_whole_router_in_tests() {
    let (mut envs, h, _dir) = codebase(APP).await;
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let results = envs.run_tests(&ns).await.unwrap();
    assert_eq!(results.len(), 8);
    for r in &results {
        assert!(r.pass, "{}: {:?}", r.name, r.error);
    }
}

const LEAKY: &str = r#"
fn leak.hello(_req: Request): Text { "hi" }
fn leak.router(): Router { Router.routes([Route.get("/", leak.hello), Route.get("/inner", leak.inner)]) }
fn leak.inner(req: Request): Response / {Test} { Router.handle(leak.router(), Request.new("GET", "/", "")) }
"#;

#[tokio::test]
async fn no_environment_can_grant_test_so_router_handle_never_serves() {
    let (mut envs, h, _dir) = codebase(LEAKY).await;
    let e = envs.create("prod", None, Some(vec!["Test".into()]), None, "human:morgan").await.unwrap_err();
    assert!(e.message().contains("no environment can grant 'Test'"), "{}", e.message());
    let routes = [("ROUTER".to_string(), "leak.router".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    let Err(e) = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await else { panic!("promoted code that calls Router.handle") };
    assert!(e.message().contains("Test"), "{}", e.message());
}
