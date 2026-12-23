//! An environment says how many steps a request and a job may take, and its servers go by that.

use crate::web;
use serde_json::{Value, json};
use shadow_codebase::Codebase;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_server::ServeOptions;
use shadow_server::handler::Log;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP: &str = r#"
fn count(to: Int, at: Int): Int { if at >= to { at } else { count(to, at + 1) } }
fn page(to: Int): Text { "counted to ${count(to, 0)}" }
fn later(to: Int): Unit / {Log} { Log.info("later ${count(to, 0)}") }
fn queue(to: Int): Text / {Jobs, Log} { Jobs.enqueue(later, to); "queued" }
"#;

const ROUTES: &[(&str, &str)] = &[("GET /count/:to", "page"), ("GET /queue/:to", "queue")];

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_run_stops_where_its_environment_says() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let logged: Arc<Mutex<Vec<String>>> = Default::default();
    let log = logged.clone();
    let log = Log::new(move |line| log.lock().unwrap().push(line.said()));
    let opts = ServeOptions { background_ms: 40, ..web::local() };
    let (srv, dir) = web::serve_app_heard(store.clone(), APP, ROUTES, &["Jobs", "Log"], opts, log).await;
    let get = async |path: &str| {
        let r = reqwest::get(format!("http://{}{path}", srv.addr)).await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    let logs = async |text: &str| {
        for _ in 0..200 {
            if logged.lock().unwrap().iter().any(|l| l.contains(text)) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("no {text} in {:?}", logged.lock().unwrap());
    };
    let set = async |limits: Value| {
        let mut envs = Environments::new(Codebase::new(store.clone()), Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
        envs.set_config("prod", [("limits".to_string(), limits)].into_iter().collect(), "human:morgan", None).await.unwrap();
        assert_eq!(srv.refresh().await.unwrap(), None);
    };
    let stopped = |env_set: &str| {
        format!(
            "evaluation ran out of fuel after 1,000,000 steps: an endless loop, or too much data for one run (`shadow env set prod --{env_set}` sets another limit)"
        )
    };

    assert_eq!(get("/count/400000").await, (200, "counted to 400000".into()));
    set(json!({ "requestSteps": 1_000_000, "jobSteps": 1_000_000 })).await;
    let (status, body) = get("/count/400000").await;
    assert!(status == 500 && !body.contains("steps"), "{status} {body}");
    logs(&stopped("request-steps")).await;
    assert_eq!(get("/queue/400000").await.0, 200);
    logs(&stopped("job-steps")).await;

    // Each limit is for its own.
    set(json!({ "jobSteps": 1_000_000 })).await;
    assert_eq!(get("/count/400000").await, (200, "counted to 400000".into()));
    set(json!({ "requestSteps": 1_000_000 })).await;
    assert_eq!(get("/count/400000").await.0, 500);
    assert_eq!(get("/queue/400001").await.0, 200);
    logs("later 400001").await;
    srv.stop().await;
}
