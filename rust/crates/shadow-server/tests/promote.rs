//! A promote while the Rust server runs: requests move to the new version, and an
//! open live view moves with them, keeping its model.

use futures::StreamExt;
use shadow_codebase::Codebase;
use shadow_codebase::EditRequest;
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_server::{ServeOptions, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_tungstenite::tungstenite::Message;

fn corpus() -> serde_json::Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/serve.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn follows_a_promote() {
    // Edits a store recorded with sh1 hashes; a mixed version would not promote.
    shadow_core::hash::set_write_version("sh1").unwrap();
    let c = corpus();
    let mem = Arc::new(MemoryStore::new());
    for (k, v) in c["store"].as_object().unwrap() {
        mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let store: Arc<dyn ObjectStore> = mem.clone();
    let dir = tempfile::tempdir().unwrap();
    let envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("a"), store.clone()).unwrap(), EnvOptions::default());
    let logs = Arc::new(Mutex::new(Vec::<String>::new()));
    let l2 = logs.clone();
    let srv = serve(
        Codebase::new(store.clone()),
        envs,
        "live",
        ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 200, ..Default::default() },
        Log::new(move |line| l2.lock().unwrap().push(line.said())),
    )
    .await
    .unwrap();
    let base = format!("http://{}", srv.addr);
    let client = reqwest::Client::new();
    let r = client.get(format!("{base}/chat/whoami")).send().await.unwrap();
    let ns1 = r.headers()["x-shadow-ns"].to_str().unwrap().to_string();
    assert_eq!(r.text().await.unwrap(), "guest");

    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/shop", srv.addr)).await.unwrap();
    let first = loop {
        if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
            break t.to_string();
        }
    };
    assert!(first.starts_with(r#"{"t":"full""#), "{first}");

    // Another machine promotes a new version.
    let mut other = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("b"), store.clone()).unwrap(), EnvOptions::default());
    let req = EditRequest {
        source: Some(r#"fn chat.whoami(req: Request): Text { Option.withDefault(Request.cookie(req, "name"), "visitor") }"#.into()),
        author: "agent:a".into(),
        intent: "visitor".into(),
        ..Default::default()
    };
    other.cb.edit("main", &req).await.unwrap();
    let ns2 = other.cb.ns_hash_of("main").await.unwrap();
    other.promote("live", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();

    // The timer (200 ms here) or the next request's background read notices it.
    let mut body = String::new();
    let mut ns = String::new();
    for _ in 0..50 {
        let r = client.get(format!("{base}/chat/whoami")).send().await.unwrap();
        ns = r.headers()["x-shadow-ns"].to_str().unwrap().to_string();
        body = r.text().await.unwrap();
        if body == "visitor" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(body, "visitor");
    assert_ne!(ns, ns1);

    // The live view moved too: same update types, so it keeps its model and gets a patch.
    let moved = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Message::Text(t) = ws.next().await.unwrap().unwrap() {
                break t.to_string();
            }
        }
    })
    .await
    .expect("the live view hears about the promote");
    assert!(moved.starts_with(r#"{"t":"patch""#), "{moved}");
    assert!(logs.lock().unwrap().iter().any(|l| l.contains("live view moved from")), "{:?}", logs.lock().unwrap());

    // A refresh push reads the pointer at once.
    let r = client.post(format!("{base}/.well-known/shadow/refresh")).send().await.unwrap();
    let j: serde_json::Value = serde_json::from_str(&r.text().await.unwrap()).unwrap();
    assert_eq!(j["ns"].as_str(), Some(ns2.as_str()));
    srv.stop().await;
}
