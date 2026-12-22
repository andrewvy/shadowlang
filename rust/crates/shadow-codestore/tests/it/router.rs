//! `--router` through a Hub, end to end: an environment's router (and `ANY` and `FALLBACK`
//! route keys) configured and promoted through the Hub's environment calls, the evidence with
//! its `routed` list stored and signed as any other, approvals on a strict environment, and
//! servers behind the Hub (reading it directly, and through a kept copy while it is down)
//! answering the flattened routes. And what this client says when a Hub is older than routers.

use crate::common;

use common::{FakePasskey, tmp};
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, RemoteEnvs, routed_of};
use shadow_deploy::{EnvRule, Keyring, Trust, verify_hub};
use shadow_server::{KeptStore, ServeOptions, Server, serve};
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;

const APP: &str = r#"
type Account = { name: Text }

fn app.caller(req: Request): Result<Account, HttpError> {
  match Request.bearer(req) {
    Some(t) => if t == "ann" { Ok(Account { name: "ann" }) } else { Err(HttpError.unauthorized("unknown token")) },
    None => Err(HttpError.unauthorized("send Authorization: Bearer <token>")),
  }
}

fn app.stamped<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} {
  Response.withHeader(next(req), "x-stamp", Request.method(req) ++ " " ++ Request.path(req))
}

fn app.hello(req: Request): Text { "hello" }
fn app.me(a: Account, req: Request): Account { a }
fn app.files(req: Request): Text { Request.method(req) ++ " " ++ Option.withDefault(Request.param(req, "path"), "") }
fn app.missing(req: Request): Response { Response.text(404, "nothing at " ++ Request.path(req)) }

fn app.router(): Router {
  Router.fallback(
    Router.layer(
      Router.routes([
        Route.get("/", app.hello),
        Route.any("/files/*path", app.files),
        Router.nest("/api", Router.routes([Route.with(app.caller, Router.routes([Route.get("/me", app.me)]))])),
      ]),
      app.stamped,
    ),
    app.missing,
  )
}
"#;

fn routes(pairs: &[(&str, &str)]) -> indexmap::IndexMap<String, String> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

async fn hub() -> (Served, std::path::PathBuf) {
    let dir = tmp();
    let svc = serve_store(ServeStoreOptions {
        dir: dir.clone(),
        port: 0,
        objects: Some(Arc::new(MemoryStore::new())),
        log: Some(Arc::new(|_: &str| {})),
        ..Default::default()
    })
    .await
    .unwrap();
    (svc, dir)
}

fn store(s: &Served, token: &str) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token.into()), true).unwrap())
}

/// A client whose environment calls go to the Hub, as the command line's do.
async fn agent(s: &Served, dir: &std::path::Path) -> Environments {
    let st = store(s, &add_token(dir, "agent:a", &["write".into()], None).unwrap());
    let remote: Arc<dyn RemoteEnvs> = st.clone();
    let o: Arc<dyn ObjectStore> = st;
    let mut envs = Environments::new(Codebase::new(o.clone()), Keyring::new(tmp(), o).unwrap(), EnvOptions { remote: Some(remote), ..Default::default() });
    let _ = envs.cb.init().await;
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "a router".into(), ..Default::default() }).await.unwrap();
    envs
}

async fn server(rt: Arc<HttpStore>, env: &str, kept: Option<Arc<KeptStore>>) -> Server {
    let s: Arc<dyn ObjectStore> = match &kept {
        Some(k) => k.clone(),
        None => rt.clone(),
    };
    let envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s.clone()).unwrap(), EnvOptions::default());
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, kept, ..Default::default() };
    serve(Codebase::new(s), envs, env, opts, Arc::new(|_: &str| {})).await.unwrap()
}

/// Status, the layer's stamp, and the body of one request.
async fn ask(srv: &Server, method: &str, path: &str, token: Option<&str>) -> (u16, String, String) {
    let mut r = reqwest::Client::new().request(method.parse().unwrap(), format!("http://{}{path}", srv.addr));
    if let Some(t) = token {
        r = r.bearer_auth(t);
    }
    let r = r.send().await.unwrap();
    let stamp = r.headers().get("x-stamp").map(|v| v.to_str().unwrap().to_string()).unwrap_or_default();
    (r.status().as_u16(), stamp, r.text().await.unwrap())
}

/// What the router serves, asked of one server.
async fn answers_the_routers_routes(srv: &Server) {
    assert_eq!(ask(srv, "GET", "/", None).await, (200, "GET /".into(), "hello".into()));
    assert_eq!(ask(srv, "DELETE", "/files/a/b.txt", None).await, (200, "DELETE /files/a/b.txt".into(), "DELETE a/b.txt".into()));
    assert_eq!(ask(srv, "GET", "/api/me", Some("ann")).await, (200, "GET /api/me".into(), r#"{"name":"ann"}"#.into()));
    let (s, stamp, body) = ask(srv, "GET", "/api/me", None).await;
    assert_eq!((s, stamp.as_str()), (401, "GET /api/me"), "{body}");
    assert_eq!(ask(srv, "GET", "/nowhere", None).await, (404, String::new(), "nothing at /nowhere".into()));
    assert_eq!(ask(srv, "GET", "/plain", None).await, (200, String::new(), "hello".into()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_router_through_a_hub_is_promoted_with_signed_evidence_and_served_from_the_hub_and_a_kept_copy() {
    let (svc, dir) = hub().await;
    let mut envs = agent(&svc, &dir).await;
    // Created with a --route, then the router added by configure, as `shadow env set --router` does.
    envs.create("live", Some(routes(&[("GET /plain", "app.hello")])), Some(vec!["Log".into()]), None, "agent:a").await.unwrap();
    let rec = envs.configure("live", Some(routes(&[("GET /plain", "app.hello"), ("ROUTER", "app.router")])), None, None, "agent:a", None).await.unwrap();
    assert_eq!(rec.config.routes.get("ROUTER").map(String::as_str), Some("app.router"), "the Hub keeps the router key as it came");
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let p = envs.promote("live", &ns, "agent:a", PromoteOptions::default()).await.unwrap();

    // The Hub flattened the router: the same table a local promote writes.
    let keys: Vec<&str> = p.record.entries.keys().map(String::as_str).collect();
    assert_eq!(keys, ["GET /plain", "ROUTER", "GET /", "ANY /files/*path", "GET /api/me", "FALLBACK"]);
    let names = envs.cb.get_ns(&ns).await.unwrap();
    assert_eq!(p.record.entries["ROUTER"], names["app.router"]);
    assert_eq!(p.record.entries["FALLBACK"], names["app.missing"], "nothing in front of the fallback: the handler itself");
    assert_ne!(p.record.entries["GET /"], names["app.hello"], "behind a layer: a definition made for the route");

    // The evidence carries `routed`, hashes to its key, and is the one the record points at.
    let routed = p.evidence.routed.clone().expect("routed in the evidence");
    let me = routed.iter().find(|r| r.route == "GET /api/me").unwrap();
    assert_eq!((me.router.as_str(), me.handler.as_str()), ("app.router", "app.me"));
    assert_eq!(me.chain, ["layer app.stamped", "guard app.caller"]);
    assert!(!routed.iter().any(|r| r.route == "GET /plain"), "a --route is not the router's");
    assert_eq!(p.evidence.hash(), p.evidence_hash);
    assert_eq!(p.record.evidence.as_deref(), Some(p.evidence_hash.as_str()));
    let body = envs.cb.store.get(&format!("evidence/{}", p.evidence_hash)).await.unwrap().expect("the evidence is stored").body;
    shadow_core::verify::check_object(&format!("evidence/{}", p.evidence_hash), &body).unwrap();
    let stored: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(stored["routed"], serde_json::to_value(&routed).unwrap());
    // The record is the Hub's, and a client reading it back verifies it.
    let raw: Value = serde_json::from_str(&envs.cb.store.get("refs/env/live").await.unwrap().unwrap().body).unwrap();
    let key = envs.cb.store.describe().await.unwrap().hub_key.unwrap();
    verify_hub(&raw, &key).unwrap();
    assert_eq!(envs.get("live").await.unwrap().unwrap().0.entries, p.record.entries);

    // After a rollback, whose evidence is about tables, the same is read back from what is served.
    let next = "fn app.hello(req: Request): Text { \"good day\" }";
    envs.cb.edit("main", &EditRequest { source: Some(next.into()), author: "agent:a".into(), intent: "politer".into(), ..Default::default() }).await.unwrap();
    let ns2 = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("live", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();
    let back = envs.rollback("live", None, "agent:a", None).await.unwrap();
    assert_ne!(back.evidence, p.record.evidence);
    assert_eq!(routed_of(&mut envs.cb, &back).await.unwrap(), routed);

    // A server reading the Hub with a runtime token answers the flattened routes.
    let rt = store(&svc, &add_token(&dir, "runtime:a", &["runtime".into()], None).unwrap());
    let srv = server(rt.clone(), "live", None).await;
    answers_the_routers_routes(&srv).await;
    srv.stop().await;

    // `shadow serve --data`: the same through a kept copy, which keeps serving when the Hub is gone.
    let data = Arc::new(MemoryStore::new());
    let kept = Arc::new(KeptStore::new(rt.clone(), data.clone()).with_wait(Duration::from_millis(300)));
    let srv = server(rt.clone(), "live", Some(kept)).await;
    answers_the_routers_routes(&srv).await;
    assert!(data.get("kept/refs/env/live").await.unwrap().is_some());
    srv.stop().await;
    svc.close().await;
    let kept = Arc::new(KeptStore::new(rt.clone(), data.clone()).with_wait(Duration::from_millis(300)));
    let srv = server(rt, "live", Some(kept)).await;
    answers_the_routers_routes(&srv).await;
    srv.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn any_and_fallback_route_keys_through_a_hub() {
    let (svc, dir) = hub().await;
    let mut envs = agent(&svc, &dir).await;
    envs.create("plain", Some(routes(&[("ANY /files/*path", "app.files"), ("FALLBACK", "app.missing")])), None, None, "agent:a").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let p = envs.promote("plain", &ns, "agent:a", PromoteOptions::default()).await.unwrap();
    assert!(p.evidence.routed.is_none(), "no router: the evidence is shaped as before");
    assert!(!p.evidence.to_value().as_object().unwrap().contains_key("routed"));
    let rt = store(&svc, &add_token(&dir, "runtime:a", &["runtime".into()], None).unwrap());
    let srv = server(rt, "plain", None).await;
    assert_eq!(ask(&srv, "PATCH", "/files/x", None).await, (200, String::new(), "PATCH x".into()));
    assert_eq!(ask(&srv, "GET", "/elsewhere", None).await, (404, String::new(), "nothing at /elsewhere".into()));
    srv.stop().await;
    // The Hub checks these keys as a local promote does: a fallback takes one Request.
    envs.configure("plain", Some(routes(&[("FALLBACK", "app.me")])), None, None, "agent:a", None).await.unwrap();
    let e = envs.promote("plain", &ns, "agent:a", PromoteOptions::default()).await.err().expect("blocked");
    assert_eq!(e.code, "blocked", "{}", e.message());
    svc.close().await;
}

async fn post(base: &str, p: &str, k: &str, body: Value) -> Value {
    let mut b = body;
    b["k"] = json!(k);
    let r = reqwest::Client::new().post(format!("{base}{p}")).header("content-type", "application/json").body(b.to_string()).send().await.unwrap();
    assert!(r.status().is_success(), "{p}: {}", r.status());
    serde_json::from_str(&r.text().await.unwrap()).unwrap()
}

/// A strict environment's router: the approval page rebuilds the same evidence (routes and their
/// chains), a person approves it with a passkey, and the promote goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_strict_environments_router_is_approved_on_the_hubs_page() {
    let dir = tmp();
    let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Arc::new(|_: &str| {})), ..Default::default() }).await.unwrap();
    let mut pk = FakePasskey::new(&svc.url);
    let link = svc.setup_url.clone().expect("a setup link");
    let k = link.split("#k=").nth(1).unwrap().to_string();
    let begin = post(&svc.url, "/ui/setup/begin", &k, json!({ "principal": "human:morgan" })).await;
    let reg = post(&svc.url, "/ui/setup/register", &k, json!({ "principal": "human:morgan", "registration": pk.register(&begin), "label": "key" })).await;
    post(&svc.url, "/ui/trust/sign", &k, json!({ "assertion": pk.assert(&reg["request"]) })).await;

    // This test is about routers, so its agent edits main directly: drop main's branch rule first.
    let o: Arc<dyn ObjectStore> = store(&svc, &add_token(&dir, "agent:setup", &["write".into()], None).unwrap());
    let mut first = Environments::new(Codebase::new(o.clone()), Keyring::new(tmp(), o.clone()).unwrap(), EnvOptions::default());
    let trust: Arc<Trust> = first.trust().await.unwrap().unwrap();
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!("main"));
    op.insert("rule".into(), Value::Null);
    let entry = trust.next(op, "human:morgan");
    let sig = pk.sign_entry(&entry);
    o.put_if_absent("trust/000001", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();

    let mut envs = agent(&svc, &dir).await;
    let trust: Arc<Trust> = envs.trust().await.unwrap().unwrap();
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!("prod"));
    op.insert("rule".into(), serde_json::to_value(EnvRule::default()).unwrap());
    let entry = trust.next(op, "human:morgan");
    let sig = pk.sign_entry(&entry);
    envs.cb.store.put_if_absent("trust/000002", &json!({ "entry": entry, "sigs": [sig] }).to_string()).await.unwrap();

    envs.create("prod", Some(routes(&[("ROUTER", "app.router")])), None, None, "agent:a").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let e = envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.err().expect("a pending request");
    assert_eq!(e.code, "pending", "{}", e.message());
    let id = e.detail["request"].as_str().unwrap().to_string();
    let st = store(&svc, &add_token(&dir, "agent:b", &["write".into()], None).unwrap());
    let link = st.approval_link("prod", &id).await.unwrap();
    let lk = link.split("#k=").nth(1).unwrap().to_string();
    let review = post(&svc.url, &format!("/ui/review/prod/{id}"), &lk, json!({})).await;
    assert_eq!(review["matches"], json!(true), "the page rebuilt the same evidence, routed included");
    let screen = review["screen"].as_str().unwrap();
    assert!(screen.contains("+ new route GET /api/me  (from app.router: layer app.stamped -> guard app.caller -> app.me)"), "{screen}");
    post(&svc.url, &format!("/ui/approve/prod/{id}"), &lk, json!({ "assertion": pk.assert(&review["request"]) })).await;
    let done = envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap();
    assert_eq!(done.record.ns.as_deref(), Some(ns.as_str()));
    assert!(done.evidence.routed.is_some());
    let rt = store(&svc, &add_token(&dir, "runtime:a", &["runtime".into()], None).unwrap());
    let s: Arc<dyn ObjectStore> = rt.clone();
    let rt_envs = Environments::new(
        Codebase::new(s.clone()),
        Keyring::new(tmp(), s.clone()).unwrap(),
        EnvOptions { trust_root: Some(trust.root.clone()), ..Default::default() },
    );
    let srv = serve(Codebase::new(s), rt_envs, "prod", ServeOptions { host: "127.0.0.1".into(), port: 0, ..Default::default() }, Arc::new(|_: &str| {}))
        .await
        .unwrap();
    assert_eq!(ask(&srv, "GET", "/api/me", Some("ann")).await.2, r#"{"name":"ann"}"#);
    srv.stop().await;
    svc.close().await;
}

/// A Hub built before routers reads `Router` in a definition as a missing definition. This
/// client says so, instead of passing on "definition Router is not in the store".
struct OlderHub;

#[async_trait::async_trait]
impl RemoteEnvs for OlderHub {
    async fn env_call(&self, _env: &str, op: &str, _body: Value) -> shadow_deploy::Result<Value> {
        let missing = match op {
            "promote" => "Router",
            "configure" => "Respond",
            "create" => return Err(Box::new(shadow_core::error::ShadowError::newer("definition #0a1b2c3d4e uses `Table.later`, which"))),
            _ => "#0a1b2c3d4e",
        };
        Err(Box::new(shadow_core::error::ShadowError::simple("missing", format!("definition {missing} is not in the store"))))
    }
}

#[tokio::test]
async fn an_older_hub_that_does_not_know_routers_is_named_as_the_cause() {
    let s: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut envs =
        Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions { remote: Some(Arc::new(OlderHub)), ..Default::default() });
    let e = envs.promote("live", "sh1_x", "agent:a", PromoteOptions::default()).await.err().unwrap();
    assert_eq!(e.code, "hub");
    let text = e.to_string();
    assert!(text.contains("the Hub is older than this shadow: it does not know the builtin `Router`"), "{text}");
    assert!(e.help.iter().any(|h| h.message.contains("--no-router")), "{:?}", e.help);
    assert_eq!(e.detail["builtin"], json!("Router"));
    // Phase 3's trait is named the same way, without the router advice.
    let e = envs.configure("live", None, Some(vec![]), None, "agent:a", None).await.err().unwrap();
    assert!(e.to_string().contains("does not know the builtin `Respond`, which code in this configure uses"), "{e}");
    assert!(!e.help.iter().any(|h| h.message.contains("--no-router")), "{:?}", e.help);
    // A definition that is really missing is reported as it was.
    let e = envs.rollback("live", None, "agent:a", None).await.err().unwrap();
    assert_eq!((e.code.as_str(), e.message().as_str()), ("missing", "definition #0a1b2c3d4e is not in the store"));
    // A Hub that knows it is too old says so itself; the one to update is still the Hub.
    let e = envs.create("live", None, None, None, "agent:a").await.err().unwrap();
    assert_eq!(e.code, "hub");
    assert!(e.text.starts_with("the Hub is older than this shadow (") && e.text.contains("uses `Table.later`, which this version"), "{e}");
    assert!(e.help.len() == 1 && e.help[0].message.starts_with("upgrade the Hub"), "{:?}", e.help);
}
