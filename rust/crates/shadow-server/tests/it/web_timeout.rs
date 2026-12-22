//! `Layer.timeout(ms)`, and the server's own limit on a request where no layer says otherwise: a
//! wall-clock deadline on what a route runs, checked with the fuel and before each effect. A
//! served request past it is answered `503 timeout`; effects it already performed stay done
//! (no `retry-after` then). Tests and promote keep no time: there the layer only runs what it
//! wraps, so they compute the same on any machine.

use crate::web;

use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;
use std::time::{Duration, Instant};

const SLOW: &str = r#"
// Slow because it waits: it reads far more often than any of the limits below allows for.
fn slow.reads(n: Int, found: Int): Int / {Db} {
  if n == 0 { found } else { slow.reads(n - 1, match Db.get("k") { Some(_) => found + 1, None => found }) }
}
fn slow.spin(n: Int): Int { if n == 0 { 0 } else { List.length(List.range(0, 1000)) + slow.spin(n - 1) } }

fn slow.fast(req: Request): Text { "quick" }
fn slow.read(req: Request): Text / {Db} { Int.toText(slow.reads(100000, 0)) }
fn slow.write(req: Request): Text / {Db} { Db.put("k", "v"); Int.toText(slow.reads(100000, 0)) }
fn slow.some(req: Request): Text / {Db} { let n = slow.reads(25000, 0); "done" }
fn slow.page(req: Request): Response { Response.text(200, Int.toText(slow.spin(300))) }

fn slow.outer<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {e} {
  Response.withHeader(next(req), "x-outer", "seen")
}

fn slow.router(): Router {
  let quick = Router.layer(Router.routes([Route.get("/fast", slow.fast), Route.get("/read", slow.read), Route.post("/write", slow.write)]), Layer.timeout(30));
  // Two timeouts: the sooner deadline answers, whichever layer set it.
  let nested = Router.layer(Router.layer(Router.routes([Route.get("/nested", slow.read)]), Layer.timeout(60000)), Layer.timeout(40));
  Router.layer(Router.routes([Router.nest("", quick), Router.nest("", nested)]), slow.outer)
}

// Routes without a limit of their own, and one that may take longer than the server's.
fn slow.open(): Router {
  let own = Router.layer(Router.routes([Route.get("/some", slow.some)]), Layer.timeout(60000));
  Router.layer(Router.routes([Route.get("/read", slow.read), Route.post("/write", slow.write), Router.nest("", own)]), slow.outer)
}

// In a test the layer keeps no time: the slow handler finishes, however long it takes.
test aTimeoutLayerOnlyRunsWhatItWrapsInTests {
  let limit = Layer.timeout(1);
  Response.status(limit(Request.new("GET", "/page", ""), slow.page)) == 200
}
"#;

async fn call(c: &reqwest::Client, method: reqwest::Method, url: String) -> (u16, Option<String>, Option<String>, Value, Duration) {
    let t0 = Instant::now();
    let r = c.request(method, url).send().await.unwrap();
    let took = t0.elapsed();
    let h = |k: &str| r.headers().get(k).map(|v| v.to_str().unwrap().to_string());
    let (retry, outer) = (h("retry-after"), h("x-outer"));
    let status = r.status().as_u16();
    let text = r.text().await.unwrap();
    (status, retry, outer, serde_json::from_str(&text).unwrap_or(Value::String(text)), took)
}

fn timeout(message: &str) -> Value {
    json!({ "error": { "code": "timeout", "message": message } })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_route_past_its_timeout_answers_503_and_says_whether_it_had_changed_anything() {
    let (srv, _dir) = web::serve_app_granting(SLOW, &[("ROUTER", "slow.router")], &["Db"], web::local()).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    use reqwest::Method as M;

    // Within its time: answered as usual, through the layers around it.
    let (s, retry, outer, v, _) = call(&c, M::GET, format!("{base}/fast")).await;
    assert_eq!((s, retry, outer.as_deref(), v), (200, None, Some("seen"), json!("quick")));

    // Past it, having only read: 503, safe to retry. The layer outside the timeout still runs.
    let (s, retry, outer, v, took) = call(&c, M::GET, format!("{base}/read")).await;
    assert_eq!((s, retry.as_deref(), outer.as_deref()), (503, Some("1"), Some("seen")), "{v}");
    assert_eq!(v, timeout("this request took longer than 30 ms and was stopped"));
    assert!(took < Duration::from_secs(5), "stopped near its deadline, not at the end: {took:?}");

    // Past it after a write: the write stays (a timeout is not a transaction), and the answer
    // says so, with no retry-after.
    let (s, retry, _, v, _) = call(&c, M::POST, format!("{base}/write")).await;
    assert_eq!((s, retry), (503, None), "{v}");
    assert_eq!(v, timeout("this request took longer than 30 ms and was stopped after it had already changed something, which is not undone"));

    // Nested timeouts: the sooner deadline (the outer 40 ms) answers.
    let (s, _, _, v, _) = call(&c, M::GET, format!("{base}/nested")).await;
    assert_eq!((s, v), (503, timeout("this request took longer than 40 ms and was stopped")));
    srv.stop().await;
}

/// The server stops a request too, where no layer says how long it may take. That one is not a
/// layer, so nothing in the app runs after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_has_the_servers_time_unless_a_layer_says_otherwise() {
    const LIMIT: i64 = 20;
    let opts = shadow_server::ServeOptions { request_ms: LIMIT, ..web::local() };
    let (srv, _dir) = web::serve_app_granting(SLOW, &[("ROUTER", "slow.open"), ("GET /page", "slow.read")], &["Db"], opts).await;
    let c = reqwest::Client::new();
    let base = format!("http://{}", srv.addr);
    use reqwest::Method as M;

    // A route of a router, and one of its own.
    for path in ["read", "page"] {
        let (s, retry, outer, v, took) = call(&c, M::GET, format!("{base}/{path}")).await;
        assert_eq!((s, retry.as_deref(), outer), (503, Some("1"), None), "{v}");
        assert_eq!(v, timeout("this request took longer than 20 ms and was stopped"));
        assert!(took < Duration::from_secs(5), "stopped near its deadline, not at the end: {took:?}");
    }
    let (s, retry, _, v, _) = call(&c, M::POST, format!("{base}/write")).await;
    assert_eq!((s, retry), (503, None), "{v}");
    assert_eq!(v, timeout("this request took longer than 20 ms and was stopped after it had already changed something, which is not undone"));

    // A layer's limit takes the server's place, so it can allow more. What is left of the
    // server's time is there again for the layers around it.
    let (s, retry, outer, v, took) = call(&c, M::GET, format!("{base}/some")).await;
    assert_eq!((s, retry, outer.as_deref(), v), (200, None, Some("seen"), json!("done")));
    assert!(took > Duration::from_millis(LIMIT as u64), "this must take longer than the server allows to show anything: {took:?}");
    srv.stop().await;
}

/// Promote: the layer is written back into each route's chain, named in the evidence, adds no
/// effect, and its test (which keeps no time) passes. A bad argument fails the router.
#[tokio::test]
async fn promote_names_the_timeout_and_keeps_tests_deterministic() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store).unwrap(), EnvOptions::default());
    let edit = |src: &str| EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &edit(SLOW)).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    envs.create("prod", Some([("ROUTER".to_string(), "slow.router".to_string())].into_iter().collect()), Some(vec!["Db".into()]), None, "human:morgan")
        .await
        .unwrap();
    let p = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.unwrap();
    let routed = p.evidence.routed.clone().unwrap();
    let nested = routed.iter().find(|r| r.route == "GET /nested").unwrap();
    assert_eq!(nested.chain, ["layer slow.outer", "layer Layer.timeout(40)", "layer Layer.timeout(60000)"]);
    assert!(envs.effects_of(&p.record.entries["GET /fast"]).is_empty());
    let t = p.evidence.tests.iter().find(|t| t.name == "aTimeoutLayerOnlyRunsWhatItWrapsInTests").expect("the test ran");
    assert!(t.pass, "{:?}", t.error);

    envs.cb.edit("main", &edit(&SLOW.replace("Layer.timeout(30)", "Layer.timeout(0)"))).await.unwrap();
    let h = envs.cb.ns_hash_of("main").await.unwrap();
    let e = envs.promote("prod", &h, "human:morgan", PromoteOptions::default()).await.err().unwrap().to_string();
    assert!(e.contains("Layer.timeout: ms is 1 to 600000, not 0"), "{e}");
}
