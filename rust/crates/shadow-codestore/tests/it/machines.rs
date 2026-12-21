//! The store service on several machines: one bucket, one
//! control state, and a stand-in for Fly's proxy that sends a request on when a machine answers
//! with fly-replay. Projects are served by the machine holding their lease. Accounts, tokens and
//! sign-in are the Shadowlang Hub's (its tables, readable from any machine); here a stand-in door
//! (common/door.rs) with one directory for every machine plays it.

use crate::common;
use crate::door;

use bytes::Bytes;
use common::{get, raw, tmp};
use door::{Door, Shared};
use futures::StreamExt;
use http_body_util::{BodyExt, StreamBody};
use hyper::body::{Frame, Incoming};
use hyper::{Request, Response};
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::tenancy::HubOptions;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::{Keyring, verify_hub};
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::{Arc, Mutex};
use std::time::Duration;

type Body = http_body_util::combinators::BoxBody<Bytes, Infallible>;

/// Fly's proxy, as far as the Hub relies on it: requests go to whichever machine `to` names; a response
/// carrying fly-replay: instance=<id> is dropped and the request is sent to that machine instead, once,
/// with fly-replay-src saying where it came from.
struct FlyProxy {
    url: String,
    machines: Arc<Mutex<HashMap<String, u16>>>,
    pick: Arc<Mutex<String>>,
    replays: Arc<Mutex<Vec<String>>>,
    stop: tokio::sync::watch::Sender<bool>,
    task: tokio::task::JoinHandle<()>,
}

impl FlyProxy {
    fn to(&self, id: &str) {
        *self.pick.lock().unwrap() = id.to_string();
    }
    fn replays(&self) -> Vec<String> {
        self.replays.lock().unwrap().clone()
    }
    async fn close(self) {
        let _ = self.stop.send(true);
        let _ = self.task.await;
    }
}

fn text(status: u16, t: String) -> Response<Body> {
    let mut r = Response::new(http_body_util::Full::new(Bytes::from(t)).boxed());
    *r.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
    r
}

async fn send(port: u16, parts: &hyper::http::request::Parts, body: &Bytes, extra: Option<(&str, String)>) -> Result<reqwest::Response, String> {
    let c = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build().unwrap();
    let path = parts.uri.path_and_query().map(|p| p.as_str()).unwrap_or("/");
    let mut b = c.request(reqwest::Method::from_bytes(parts.method.as_str().as_bytes()).unwrap(), format!("http://127.0.0.1:{port}{path}"));
    for (k, v) in &parts.headers {
        if ["host", "content-length", "connection", "transfer-encoding"].contains(&k.as_str()) {
            continue;
        }
        b = b.header(k.as_str(), v.as_bytes());
    }
    if let Some((k, v)) = extra {
        b = b.header(k, v);
    }
    b.body(body.clone()).send().await.map_err(|e| e.to_string())
}

async fn forward(
    req: Request<Incoming>,
    machines: Arc<Mutex<HashMap<String, u16>>>,
    pick: Arc<Mutex<String>>,
    replays: Arc<Mutex<Vec<String>>>,
) -> Response<Body> {
    let (parts, body) = req.into_parts();
    let body = body.collect().await.map(|b| b.to_bytes()).unwrap_or_default();
    let first = pick.lock().unwrap().clone();
    let Some(port) = machines.lock().unwrap().get(&first).copied() else { return text(502, format!("no machine {first}")) };
    let mut up = match send(port, &parts, &body, None).await {
        Ok(r) => r,
        Err(e) => return text(502, e),
    };
    if let Some(rp) = up.headers().get("fly-replay").and_then(|v| v.to_str().ok()).map(str::to_string) {
        let to = regex::Regex::new(r"^instance=([A-Za-z0-9_-]+)$").unwrap().captures(&rp).map(|m| m[1].to_string());
        let port = to.as_ref().and_then(|t| machines.lock().unwrap().get(t).copied());
        let (Some(to), Some(port)) = (to, port) else { return text(502, format!("replay to an unknown machine: {rp}")) };
        replays.lock().unwrap().push(format!("{first}->{to}"));
        let t = shadow_deploy::util::now_ms() * 1000;
        up = match send(port, &parts, &body, Some(("fly-replay-src", format!("instance={first};region=test;t={t}")))).await {
            Ok(r) => r,
            Err(e) => return text(502, e),
        };
    }
    let status = up.status().as_u16();
    let headers = up.headers().clone();
    let stream = up.bytes_stream().map(|c| Ok::<_, Infallible>(Frame::data(c.unwrap_or_default())));
    let mut r = Response::new(BodyExt::boxed(StreamBody::new(stream)));
    *r.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
    for (k, v) in &headers {
        if k == "transfer-encoding" || k == "connection" {
            continue;
        }
        r.headers_mut().append(k.clone(), v.clone());
    }
    r
}

async fn fly_proxy() -> FlyProxy {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let machines: Arc<Mutex<HashMap<String, u16>>> = Arc::new(Mutex::new(HashMap::new()));
    let pick = Arc::new(Mutex::new(String::new()));
    let replays = Arc::new(Mutex::new(vec![]));
    let (stop, mut rx) = tokio::sync::watch::channel(false);
    let (m, p, r) = (machines.clone(), pick.clone(), replays.clone());
    let task = tokio::spawn(async move {
        loop {
            tokio::select! {
                a = listener.accept() => {
                    let Ok((stream, _)) = a else { continue };
                    let (m, p, r) = (m.clone(), p.clone(), r.clone());
                    let svc = hyper::service::service_fn(move |req: Request<Incoming>| {
                        let (m, p, r) = (m.clone(), p.clone(), r.clone());
                        async move { Ok::<_, Infallible>(forward(req, m, p, r).await) }
                    });
                    tokio::spawn(async move {
                        let _ = hyper::server::conn::http1::Builder::new().serve_connection(hyper_util::rt::TokioIo::new(stream), svc).await;
                    });
                }
                _ = rx.changed() => break,
            }
        }
    });
    FlyProxy { url: format!("http://localhost:{port}"), machines, pick, replays, stop, task }
}

async fn machine(id: &str, bucket: Arc<MemoryStore>, proxy: &FlyProxy, master_key: Vec<u8>, dir: &Shared) -> Result<Door, String> {
    let o = HubOptions {
        dir: tmp(),
        objects: Some(bucket),
        machine_id: Some(id.into()),
        master_key: Some(master_key),
        poll_ms: Some(50),
        log: Some(Arc::new(|_: &str| {})),
        ..Default::default()
    };
    let mut h = Door::open(o, dir.clone()).await?;
    // Links name the address people reach: the proxy's.
    h.url = proxy.url.clone();
    proxy.machines.lock().unwrap().insert(id.into(), h.addr().port());
    Ok(h)
}

fn edit(src: &str, intent: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: intent.into(), ..Default::default() }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_machine_serves_each_project_the_others_send_requests_on_and_another_takes_over() {
    let bucket = Arc::new(MemoryStore::new());
    let proxy = fly_proxy().await;
    let key = vec![3u8; 32];
    let dir = Shared::default();
    let a = machine("m_a", bucket.clone(), &proxy, key.clone(), &dir).await.unwrap();
    let mut b = machine("m_b", bucket.clone(), &proxy, key.clone(), &dir).await.unwrap();
    // The project's store is made once (its sealed files are in the shared control state).
    let (_, tok) = a.project("acme/app", "free").await;
    let made_url = format!("{}/p/acme/app", proxy.url);

    // B is asked first, so B serves the project (it takes the lease); A sends its requests on.
    proxy.to("m_b");
    let store = Arc::new(HttpStore::new(&made_url, Some(tok.clone()), true).unwrap());
    let s: Arc<dyn ObjectStore> = store.clone();
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions::default());
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &edit(r#"fn hello(): Text { "one" }"#, "x")).await.unwrap();
    let routes = [("GET /".to_string(), "hello".to_string())].into_iter().collect();
    envs.create("prod", Some(routes), None, None, "agent:a").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let first = envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record;
    let info1 = get(&format!("{made_url}/v1/info"), Some(&tok)).await.json();
    proxy.to("m_a");
    assert!(store.get("refs/env/prod").await.unwrap().is_some());
    assert!(store.put_if_absent("data/prod/kv/x", "from a").await.unwrap());
    assert!(proxy.replays().contains(&"m_a->m_b".to_string()), "{:?}", proxy.replays());
    assert_eq!(get(&format!("{made_url}/v1/info"), Some(&tok)).await.json(), info1);

    // B stops (a deploy, or a machine going away): A takes acme/app over, with the same Hub key and all its data.
    b.close().await;
    proxy.machines.lock().unwrap().remove("m_b");
    // A machine remembers who holds a lease for half a second.
    tokio::time::sleep(Duration::from_millis(600)).await;
    proxy.to("m_a");
    let replays_before = proxy.replays().len();
    assert_eq!(store.get("data/prod/kv/x").await.unwrap().unwrap().body, "from a");
    assert_eq!(get(&format!("{made_url}/v1/info"), Some(&tok)).await.json(), info1);
    let rec = envs.get("prod").await.unwrap().unwrap().0;
    assert_eq!(rec.ns, first.ns);
    let hub_key = info1["hubKey"].as_str().unwrap().to_string();
    assert!(verify_hub(&rec.to_value(), &hub_key).is_ok());
    envs.cb.edit("main", &edit(r#"fn hello(): Text { "two" }"#, "y")).await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let second = envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record;
    assert!(verify_hub(&envs.get("prod").await.unwrap().unwrap().0.to_value(), &hub_key).is_ok());
    assert_eq!(proxy.replays().len(), replays_before);

    // B comes back and is asked first: A holds the project now, so B sends the request on.
    b = machine("m_b", bucket.clone(), &proxy, key.clone(), &dir).await.unwrap();
    proxy.to("m_b");
    assert_eq!(envs.get("prod").await.unwrap().unwrap().0.ns, second.ns);
    assert!(proxy.replays()[replays_before..].contains(&"m_b->m_a".to_string()), "{:?}", proxy.replays());
    a.close().await;
    b.close().await;
    proxy.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_request_already_sent_on_once_is_never_sent_on_again() {
    let bucket = Arc::new(MemoryStore::new());
    let proxy = fly_proxy().await;
    let a = machine("m_a", bucket.clone(), &proxy, vec![4u8; 32], &Shared::default()).await.unwrap();
    proxy.to("m_a");
    let (_, tok) = a.project("acme/app", "free").await;
    // Pretend another machine holds the lease, as one that died moments ago would.
    let id = bucket.list("c/projects/").await.unwrap()[0].split('/').nth(2).unwrap().to_string();
    let lease = format!("p/{id}/hub/lease");
    let until = shadow_deploy::util::now_ms() + 60_000;
    bucket.put_if_absent(&lease, &json!({ "holder": "m_gone", "until": until }).to_string()).await.unwrap();
    let direct = format!("http://127.0.0.1:{}/p/acme/app/v1/info", proxy.machines.lock().unwrap()["m_a"]);
    let r1 = get(&direct, Some(&tok)).await;
    assert_eq!(r1.status, 409, "{}", r1.text);
    assert_eq!(r1.header("fly-replay").as_deref(), Some("instance=m_gone"));
    let r2 = raw("GET", &direct, Some(&tok), None, &[("fly-replay-src", "instance=m_b")]).await;
    assert_eq!(r2.status, 503);
    assert_eq!(r2.header("retry-after").as_deref(), Some("1"));
    // A lease naming something that isn't a machine id is never put in a header.
    let cur = bucket.get(&lease).await.unwrap().unwrap();
    bucket.put_if_match(&lease, &json!({ "holder": "x\r\nset-cookie: a=b", "until": until }).to_string(), Some(&cur.etag)).await.unwrap();
    tokio::time::sleep(Duration::from_millis(600)).await;
    let r3 = get(&direct, Some(&tok)).await;
    assert_eq!(r3.status, 503, "{}", r3.text);
    assert_eq!(r3.header("set-cookie"), None);
    a.close().await;
    proxy.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_machine_needs_the_same_master_key() {
    let bucket = Arc::new(MemoryStore::new());
    let proxy = fly_proxy().await;
    let dir = Shared::default();
    let a = machine("m_a", bucket.clone(), &proxy, vec![5u8; 32], &dir).await.unwrap();
    let e = machine("m_b", bucket.clone(), &proxy, vec![6u8; 32], &dir).await.err().expect("refused");
    assert!(e.contains("master key"), "{e}");
    a.close().await;
    proxy.close().await;
}
