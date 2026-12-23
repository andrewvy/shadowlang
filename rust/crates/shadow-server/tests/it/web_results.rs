//! HTTP library phase 1 over HTTP: handlers that return Result<T, HttpError> (or
//! Result<T, Response>) and bare HttpErrors, Request.bearer and Request.need; promote refuses a
//! Result handler whose error has no answer of its own.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const APP: &str = r#"
type Me = { name: Text, org: Text }

fn api.caller(req: Request): Result<Text, HttpError> {
  match Request.bearer(req) {
    Some(t) => if t == "s3cret" { Ok("ann") } else { Err(HttpError.unauthorized("unknown token")) },
    None => Err(HttpError.unauthorized("send Authorization: Bearer <token>")),
  }
}

// `?` returns the first error: here a 401 from the caller check.
fn api.me(req: Request): Result<Me, HttpError> {
  let name = api.caller(req)?;
  let org = Request.need(req, "org")?;
  Ok(Me { name: name, org: org })
}

// Ok(None) is a 404, Ok(()) a 204, as for a plain Option or Unit.
fn api.find(id: Text): Result<Option<Me>, HttpError> {
  if id == "bad" { Err(HttpError.badRequest("bad id")) } else { Ok(None) }
}

fn api.remove(id: Text): Result<Unit, HttpError> {
  if id == "gone" { Err(HttpError.notFound("no note " ++ id)) } else { Ok(()) }
}

fn api.text(id: Text): Result<Text, HttpError> {
  if id == "taken" { Err(HttpError.conflict("taken")) } else { Ok("hello " ++ id) }
}

// A bare HttpError answers with its own code; a Response error is sent as it is.
fn api.teapot(req: Request): HttpError { HttpError { status: 418, code: "teapot", message: "short and stout" } }

fn api.forbidden(req: Request): HttpError { HttpError.forbidden("not yours") }

fn api.notAnError(req: Request): HttpError { HttpError { status: 200, code: "", message: "fine" } }

fn api.pay(req: Request): Result<Text, Response> { Err(Response.text(402, "pay first")) }

fn api.asResponse(req: Request): Response {
  match api.caller(req) {
    Ok(n) => Response.ok(n),
    Err(e) => Response.fromError(e),
  }
}

fn api.wrongParam(req: Request): Result<Text, HttpError> { Request.need(req, "nope") }

test bearerAndNeed {
  let req = Request.withParam(Request.withHeader(Request.new("GET", "/", ""), "Authorization", "bearer  abc "), "org", "acme");
  Request.bearer(req) == Some("abc") && Request.need(req, "org") == Ok("acme") && Request.bearer(Request.new("GET", "/", "")) == None
    && Request.bearer(Request.withHeader(Request.new("GET", "/", ""), "Authorization", "Basic abc")) == None
    && Request.bearer(Request.withHeader(Request.new("GET", "/", ""), "Authorization", "Bearer ")) == None
}

test errorsAreRecords {
  HttpError.new(422, "no") == HttpError { status: 422, code: "invalid", message: "no" }
    && HttpError.notFound("x").code == "not_found"
    && Response.status(Response.fromError(HttpError.conflict("x"))) == 409
}
"#;

const ROUTES: &[(&str, &str)] = &[
    ("GET /orgs/:org/me", "api.me"),
    ("GET /notes/:id", "api.find"),
    ("DELETE /notes/:id", "api.remove"),
    ("GET /text/:id", "api.text"),
    ("GET /teapot", "api.teapot"),
    ("GET /forbidden", "api.forbidden"),
    ("GET /not-an-error", "api.notAnError"),
    ("GET /pay", "api.pay"),
    ("GET /as-response", "api.asResponse"),
    ("GET /wrong-param", "api.wrongParam"),
];

async fn json_of(r: reqwest::Response) -> (u16, String, Value) {
    let status = r.status().as_u16();
    let ct = r.headers().get("content-type").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    let text = r.text().await.unwrap();
    (status, ct, serde_json::from_str(&text).unwrap_or(Value::String(text)))
}

fn err(code: &str, message: &str) -> Value {
    json!({ "error": { "code": code, "message": message } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn result_handlers_answer_ok_as_its_value_and_err_as_a_json_error() {
    let (srv, _dir) = web::serve_app(APP, ROUTES, web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    let get = |path: &str| c.get(format!("{base}{path}")).send();

    // Bearer and need: Ok(record) is 200 JSON; the caller check's Err is a 401 JSON error.
    let r = c.get(format!("{base}/orgs/acme/me")).header("authorization", "Bearer s3cret").send().await.unwrap();
    let (s, ct, v) = json_of(r).await;
    assert_eq!((s, ct.as_str(), v), (200, "application/json", json!({ "name": "ann", "org": "acme" })));
    let (s, ct, v) = json_of(get("/orgs/acme/me").await.unwrap()).await;
    assert_eq!((s, ct.as_str(), v), (401, "application/json", err("unauthorized", "send Authorization: Bearer <token>")));
    let r = c.get(format!("{base}/orgs/acme/me")).header("authorization", "Bearer guess").send().await.unwrap();
    assert_eq!(json_of(r).await.2, err("unauthorized", "unknown token"));

    // Ok(None) is 404, Ok(()) 204, Ok(text) 200 text, Err the error.
    assert_eq!(get("/notes/n1").await.unwrap().status().as_u16(), 404);
    let (s, _, v) = json_of(get("/notes/bad").await.unwrap()).await;
    assert_eq!((s, v), (400, err("bad_request", "bad id")));
    assert_eq!(c.delete(format!("{base}/notes/n1")).send().await.unwrap().status().as_u16(), 204);
    let (s, _, v) = json_of(c.delete(format!("{base}/notes/gone")).send().await.unwrap()).await;
    assert_eq!((s, v), (404, err("not_found", "no note gone")));
    let (s, ct, v) = json_of(get("/text/bo").await.unwrap()).await;
    assert_eq!((s, ct.as_str(), v), (200, "text/plain; charset=utf-8", Value::String("hello bo".into())));
    let (s, _, v) = json_of(get("/text/taken").await.unwrap()).await;
    assert_eq!((s, v), (409, err("conflict", "taken")));

    // A bare HttpError keeps its own code; a status that is not an error is the program's bug (500).
    let (s, _, v) = json_of(get("/teapot").await.unwrap()).await;
    assert_eq!((s, v), (418, err("teapot", "short and stout")));
    let (s, _, v) = json_of(get("/forbidden").await.unwrap()).await;
    assert_eq!((s, v), (403, err("forbidden", "not yours")));
    let r = get("/not-an-error").await.unwrap();
    assert_eq!(r.status().as_u16(), 500);
    assert!(r.text().await.unwrap().starts_with(r#"{"error":{"code":"internal","message":"internal error (error "#));

    // Result<T, Response>: the error response as it is; Response.fromError by hand.
    let r = get("/pay").await.unwrap();
    assert_eq!(r.status().as_u16(), 402);
    assert_eq!(r.text().await.unwrap(), "pay first");
    let (s, _, v) = json_of(get("/as-response").await.unwrap()).await;
    assert_eq!((s, v), (401, err("unauthorized", "send Authorization: Bearer <token>")));

    // Request.need on a name the route does not have: the program's bug, a 500 that says so.
    let (s, _, v) = json_of(get("/wrong-param").await.unwrap()).await;
    assert_eq!((s, v), (500, err("internal", "this route has no :nope parameter")));
    srv.stop().await;
}

/// Promote refuses a handler whose Err has no answer of its own (it would go out as a 200).
#[tokio::test]
async fn promote_refuses_a_result_whose_error_is_not_an_http_error() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let src = r#"
type Problem = { why: Text }
fn age(t: Text): Result<Int, Text> { match Text.toInt(t) { Some(n) => Ok(n), None => Err("not a number") } }
fn checked(t: Text): Result<Int, Problem> { Err(Problem { why: t }) }
fn fine(t: Text): Result<Int, HttpError> { Ok(1) }
"#;
    let req = EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let routes =
        [("GET /age/:t", "age"), ("GET /checked/:t", "checked"), ("GET /fine/:t", "fine")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect();
    envs.create("prod", Some(routes), Some(vec![]), None, "human:morgan").await.unwrap();
    let Err(e) = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await else { panic!("promote should be blocked") };
    let e = e.to_string();
    assert!(e.contains("GET /age/:t returns a Result whose error is Text; a handler's Err must be an HttpError or a Response"), "{e}");
    assert!(e.contains("GET /checked/:t returns a Result whose error is Problem"), "{e}");
    assert!(e.contains("std.Result.mapErr(r, HttpError.badRequest)"), "{e}");
    assert!(!e.contains("/fine/"), "{e}");
}

/// Nor one with an error further inside, which would go out as data.
#[tokio::test]
async fn promote_refuses_an_error_that_would_go_out_as_data() {
    let src = r#"
type Me = { name: Text }
fn a(t: Text): Option<Result<Me, HttpError>> { Some(Err(HttpError.notFound("nobody"))) }
fn b(t: Text): Option<HttpError> { Some(HttpError.notFound("nobody")) }
fn c(t: Text): Result<Result<Me, Text>, HttpError> { Ok(Err("nobody")) }
fn d(t: Text): Result<Option<Result<Me, HttpError>>, HttpError> { Ok(None) }
fn fine(t: Text): List<Result<Me, Text>> { [Ok(Me { name: t }), Err("nobody")] }
"#;
    let routes = [("GET /a/:t", "a"), ("GET /b/:t", "b"), ("GET /c/:t", "c"), ("GET /d/:t", "d"), ("GET /fine/:t", "fine")];
    let (mut envs, h) = crate::web_respond::env_with(src, &routes).await;
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().expect("the promote is refused").to_string();
    for want in [
        "GET /a/:t returns Option<Result<Me, HttpError>>, whose inner error would go out as data, with a 200; put the Result on the outside: Result<Option<Me>, HttpError>",
        "GET /b/:t returns Option<HttpError>, whose inner error would go out as data, with a 200; return it as an Err, as in Result<Text, HttpError>",
        "GET /c/:t returns Result<Result<Me, Text>, HttpError>, whose inner error would go out as data, with a 200; take the inner Result apart first, as in `std.Result.mapErr(r, HttpError.badRequest)?`",
        "whose inner error would go out as data, with a 200; take the inner Result apart first, as in `r?`",
    ] {
        assert!(e.contains(want), "{want}\n{e}");
    }
    assert!(!e.contains("/fine/"), "a list of results is data: {e}");
}
