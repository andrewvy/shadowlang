//! A Rust Hub in front of a store, and a Rust server behind it: a promote made through the Hub
//! reaches the server through the watch stream, long before its own timer would.

use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::{ServeStoreOptions, serve_store};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, RemoteEnvs};
use shadow_server::{ServeOptions, serve};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, ObjectStore};
use std::sync::Arc;
use std::time::Duration;

fn corpus() -> serde_json::Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/serve.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn envs_over(h: &Arc<HttpStore>, keys: std::path::PathBuf) -> Environments {
    let store: Arc<dyn ObjectStore> = h.clone();
    let remote: Arc<dyn RemoteEnvs> = h.clone();
    Environments::new(Codebase::new(store.clone()), Keyring::new(keys, store).unwrap(), EnvOptions { remote: Some(remote), ..Default::default() })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promote_through_the_hub_reaches_a_watching_server() {
    // Edits a store recorded with sh1 hashes; a mixed version would not promote.
    shadow_core::hash::set_write_version("sh1").unwrap();
    let c = corpus();
    let tmp = tempfile::tempdir().unwrap();
    let objects = tmp.path().join("objects");
    let plain = DirStore::open(&objects).unwrap();
    for (k, v) in c["store"].as_object().unwrap() {
        plain.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
    }
    let served = serve_store(ServeStoreOptions {
        dir: tmp.path().join("hub"),
        port: 0,
        objects_dir: Some(objects),
        log: Some(Arc::new(|_: &str| {})),
        ..Default::default()
    })
    .await
    .unwrap();
    let token = served.svc.admin_token.clone().expect("a first admin token");
    let hub = Arc::new(HttpStore::new(&served.url, Some(token), true).unwrap());

    // The server reads the pointer only once a minute by itself: the watch stream must carry the promote.
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, poll_ms: 60_000, watch: Some(hub.clone()), ..Default::default() };
    let srv = serve(Codebase::new(hub.clone()), envs_over(&hub, tmp.path().join("a")), "live", opts, Arc::new(|_: &str| {})).await.unwrap();
    let base = format!("http://{}", srv.addr);
    let client = reqwest::Client::new();
    let r = client.get(format!("{base}/chat/whoami")).send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), "guest");
    tokio::time::sleep(Duration::from_millis(300)).await;

    let mut other = envs_over(&hub, tmp.path().join("b"));
    let req = EditRequest {
        source: Some(r#"fn chat.whoami(req: Request): Text { Option.withDefault(Request.cookie(req, "name"), "visitor") }"#.into()),
        author: "agent:a".into(),
        intent: "visitor".into(),
        ..Default::default()
    };
    other.cb.edit("main", &req).await.unwrap();
    let ns2 = other.cb.ns_hash_of("main").await.unwrap();
    other.promote("live", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();

    // No request in between: the first one after the promote already gets the new version.
    tokio::time::sleep(Duration::from_millis(800)).await;
    let r = client.get(format!("{base}/chat/whoami")).send().await.unwrap();
    assert_eq!(r.text().await.unwrap(), "visitor");
    srv.stop().await;
    served.close().await;
}
