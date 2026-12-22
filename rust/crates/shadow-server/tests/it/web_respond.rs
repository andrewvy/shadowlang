//! Trait `Respond`: a handler's return type (or its `Result`'s `Ok` or `Err`) answered through
//! the program's own impl. Promote finds the impl for the declared type and serves the route by
//! a definition that names it by hash; routes without one keep pointing at their handler.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
type OAuthError = { error: Text, description: Text }
type Page = { title: Text, body: Text }
type Wrapped<a> = { value: a }

impl Respond<OAuthError> {
  fn respond(e: OAuthError): Response { Response.json(400, e) }
}
impl Respond<Page> {
  fn respond(p: Page): Response { Response.withHeader(Response.text(200, "<h1>" ++ p.title ++ "</h1>" ++ p.body), "x-page", "1") }
}
impl<a> Respond<Wrapped<a>> {
  fn respond(w: Wrapped<a>): Response { Response.text(202, "wrapped") }
}

fn app.token(req: Request): Result<Text, OAuthError> {
  match Request.query(req, "code") {
    Some(c) => Ok("token-for-" ++ c),
    None => Err(OAuthError { error: "invalid_request", description: "send ?code=" }),
  }
}
fn app.page(id: Text): Page { Page { title: id, body: "" } }
fn app.item(n: Int): Page { Page { title: "item", body: Int.toText(n * 2) } }
fn app.boxed(req: Request): Wrapped<Int> { Wrapped { value: 1 } }
fn app.plain(req: Request): Text { "plain" }
fn app.record(req: Request): OAuthError { OAuthError { error: "e", description: "d" } }

fn app.caller(req: Request): Result<Text, HttpError> {
  match Request.bearer(req) { Some(t) => Ok(t), None => Err(HttpError.unauthorized("who are you?")) }
}
fn app.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} {
  Response.withHeader(next(req), "x-stamp", "1")
}
fn app.pageOf(req: Request): Result<Page, HttpError> { Ok(Page { title: Request.need(req, "id")?, body: "" }) }
fn app.mine(who: Text, req: Request): Result<Page, OAuthError> {
  if who == "ann" { Ok(Page { title: "for", body: who }) } else { Err(OAuthError { error: "access_denied", description: who }) }
}
fn app.router(): Router {
  Router.layer(Router.routes([
    Route.get("/r/page/:id", app.pageOf),
    Route.with(app.caller, Router.routes([Route.get("/r/mine", app.mine)])),
  ]), app.stamped)
}
"#;

const ROUTES: &[(&str, &str)] = &[
    ("POST /token", "app.token"),
    ("GET /page/:id", "app.page"),
    ("GET /item/:n", "app.item"),
    ("GET /boxed", "app.boxed"),
    ("GET /plain", "app.plain"),
    ("GET /record", "app.record"),
    ("ROUTER", "app.router"),
];

async fn call(c: &reqwest::Client, method: reqwest::Method, url: String, token: Option<&str>) -> (u16, Vec<String>, Value) {
    let mut r = c.request(method, url);
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    let r = r.send().await.unwrap();
    let hs = ["x-page", "x-stamp", "content-type"].iter().filter_map(|k| r.headers().get(*k).map(|v| format!("{k}: {}", v.to_str().unwrap()))).collect();
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (status, hs, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handlers_values_answer_through_the_programs_impls() {
    let (srv, _dir) = web::serve_app_granting(APP, ROUTES, &[], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    use reqwest::Method as M;
    // A Result's Err through the impl for its error type; its Ok by the usual rule.
    let (s, _, v) = call(&c, M::POST, format!("{base}/token"), None).await;
    assert_eq!((s, v), (400, json!({ "error": "invalid_request", "description": "send ?code=" })));
    let (s, _, v) = call(&c, M::POST, format!("{base}/token?code=x1"), None).await;
    assert_eq!((s, v), (200, json!("token-for-x1")));
    // The whole value through the impl for its type, with path parameters as before (Int too).
    let (s, hs, v) = call(&c, M::GET, format!("{base}/page/home"), None).await;
    assert_eq!((s, v), (200, json!("<h1>home</h1>")));
    assert!(hs.contains(&"x-page: 1".to_string()), "{hs:?}");
    assert_eq!(call(&c, M::GET, format!("{base}/item/21"), None).await.2, json!("<h1>item</h1>42"));
    assert_eq!(call(&c, M::GET, format!("{base}/item/x"), None).await.0, 400);
    // A generic impl answers for every instance of its type.
    assert_eq!(call(&c, M::GET, format!("{base}/boxed"), None).await, (202, vec!["content-type: text/plain; charset=utf-8".to_string()], json!("wrapped")));
    // Types without an impl answer as they always did.
    assert_eq!(call(&c, M::GET, format!("{base}/plain"), None).await.2, json!("plain"));
    // OAuthError has an impl, so it answers through it wherever it is the declared type.
    assert_eq!(call(&c, M::GET, format!("{base}/record"), None).await.0, 400);
    // Behind a router's layer and guard: through the chain, then the impls of Ok and Err.
    let (s, hs, v) = call(&c, M::GET, format!("{base}/r/mine"), Some("ann")).await;
    assert_eq!((s, v), (200, json!("<h1>for</h1>ann")));
    assert!(hs.contains(&"x-page: 1".to_string()) && hs.contains(&"x-stamp: 1".to_string()), "{hs:?}");
    let (s, hs, v) = call(&c, M::GET, format!("{base}/r/mine"), Some("bob")).await;
    assert_eq!((s, v), (400, json!({ "error": "access_denied", "description": "bob" })));
    assert!(hs.contains(&"x-stamp: 1".to_string()), "{hs:?}");
    // The guard's own Err is an HttpError, answered as before.
    assert_eq!(call(&c, M::GET, format!("{base}/r/mine"), None).await.0, 401);
    let (s, hs, _) = call(&c, M::GET, format!("{base}/r/page/a"), None).await;
    assert_eq!(s, 200);
    assert!(hs.contains(&"x-page: 1".to_string()) && hs.contains(&"x-stamp: 1".to_string()), "{hs:?}");
    srv.stop().await;
}

pub async fn env_with(src: &str, routes: &[(&str, &str)]) -> (Environments, String) {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(tempfile::tempdir().unwrap().keep().join("keys"), store).unwrap(), EnvOptions::default());
    envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes = routes.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), None, None, "human:morgan").await.unwrap();
    (envs, h)
}

/// Promote records the impl: in the evidence by name, and in the route's definition by hash,
/// so a change to the impl changes the route. Routes without an impl keep their handler's hash.
#[tokio::test]
async fn promote_names_the_impl_and_its_hash_decides_the_routes() {
    let (mut envs, h) = env_with(APP, ROUTES).await;
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let ns = envs.cb.get_ns(&h).await.unwrap();
    let e = p.record.entries.clone();
    assert_eq!(e["GET /plain"], ns["app.plain"], "no impl: the handler itself, as before");
    assert_ne!(e["POST /token"], ns["app.token"]);
    let responds = p.evidence.responds.clone().unwrap();
    let find = |r: &str| responds.iter().find(|x| x.route == r).map(|x| (x.handler.clone(), x.impls.clone()));
    assert_eq!(find("POST /token"), Some(("app.token".into(), vec!["err Respond.OAuthError".into()])));
    assert_eq!(find("GET /page/:id"), Some(("app.page".into(), vec!["value Respond.Page".into()])));
    assert_eq!(find("GET /r/mine"), Some(("app.mine".into(), vec!["ok Respond.Page".into(), "err Respond.OAuthError".into()])));
    assert_eq!(find("GET /plain"), None);
    // The definition for a plain route: the handler's parameters, its effects, a Response.
    let d = envs.cb.get_def(&e["GET /item/:n"]).await.unwrap();
    assert_eq!(
        serde_json::to_value(&d.as_term().unwrap().sig).unwrap(),
        json!({ "t": "fn", "params": [{ "t": "Int" }], "ret": { "t": "Response" }, "eff": [] })
    );
    let body = serde_json::to_string(&d.as_term().unwrap().body).unwrap();
    assert!(body.contains(&ns["Respond.Page"]) && body.contains(&ns["app.item"]), "{body}");
    // The evidence is signed with what it names.
    assert!(shadow_deploy::records::evidence_core(&p.evidence).get("responds").is_some());

    // A new impl body: the routes it answers change, the others do not.
    let (mut envs2, h2) = env_with(&APP.replace("Response.json(400, e)", "Response.json(401, e)"), ROUTES).await;
    let p2 = envs2.promote("prod", &h2, "human:morgan", PromoteOptions::default()).await.unwrap();
    let e2 = p2.record.entries;
    assert_ne!(e2["POST /token"], e["POST /token"]);
    assert_ne!(e2["GET /r/mine"], e["GET /r/mine"]);
    assert_eq!(e2["GET /page/:id"], e["GET /page/:id"]);
    assert_eq!(e2["GET /r/page/:id"], e["GET /r/page/:id"]);
    assert_eq!(e2["GET /plain"], e["GET /plain"]);
}

#[tokio::test]
async fn an_err_with_no_answer_is_still_refused_and_the_message_names_the_impl_to_write() {
    let src =
        "type Oops = { why: Text }\nfn f(req: Request): Result<Text, Oops> { Err(Oops { why: \"x\" }) }\nfn g(req: Request): Result<Text, Text> { Err(\"x\") }";
    let (mut envs, h) = env_with(src, &[("GET /f", "f"), ("GET /g", "g")]).await;
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().unwrap().to_string();
    assert!(
        e.contains("GET /f returns a Result whose error is Oops")
            && e.contains("or answer it with `impl Respond<Oops> { fn respond(e: Oops): Response { ... } }`"),
        "{e}"
    );
    assert!(e.contains("GET /g returns a Result whose error is Text") && !e.contains("impl Respond<Text>"), "{e}");
}
