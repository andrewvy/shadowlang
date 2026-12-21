//! Durable workflows, run by the app's own servers: a run sleeps and waits for a signal
//! across claims, effects before a sleep happen once however many times it runs again, a
//! run stays on the code it started on after a promote, and promote refuses Durable outside
//! workflows.

use indexmap::IndexMap;
use shadow_codebase::{Codebase, EditRequest};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_runtime::background as bg;
use shadow_server::{ServeOptions, Server, serve};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const V1: &str = r#"
fn approved(): Signal<Bool> { Signal.called("approved") }

fn onboard(id: Text): Text / {Db, Email, Durable} {
  Db.put("started-" ++ id, "yes");
  Email.send(id, "welcome");
  Durable.sleep(300);
  Db.put("slept-" ++ id, "yes");
  match Durable.wait(approved(), 60000) {
    Some(true) => {
      Email.send(id, "activated");
      Db.put("done-" ++ id, "v1");
      "activated v1"
    },
    _ => "not approved",
  }
}

fn begin(id: Text, body: Text): Response / {Db, Email, Workflows} {
  let run = Workflows.start(onboard, id);
  Db.put("run-" ++ id, run);
  Response.created(run)
}

fn approve(run: Text, body: Text): Response / {Workflows} {
  if Workflows.signal(run, approved(), true) { Response.ok("sent") } else { Response.notFound("no such run") }
}
"#;

fn routes() -> IndexMap<String, String> {
    [("POST /begin/:id", "begin"), ("POST /approve/:run", "approve")].iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
}

async fn edit(envs: &mut Environments, source: &str) -> String {
    let req = EditRequest { source: Some(source.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    envs.cb.edit("main", &req).await.unwrap();
    envs.cb.ns_hash_of("main").await.unwrap()
}

struct Fx {
    store: Arc<dyn ObjectStore>,
    envs: Environments,
    servers: Vec<Server>,
    _dir: tempfile::TempDir,
}

async fn setup(n: usize) -> Fx {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    let h = edit(&mut envs, V1).await;
    envs.create("prod", Some(routes()), Some(vec!["Db".into(), "Email".into(), "Workflows".into()]), None, "human:spring").await.unwrap();
    envs.promote("prod", &h, "human:spring", PromoteOptions::default()).await.unwrap();
    let logs = Arc::new(Mutex::new(vec![]));
    let mut servers = vec![];
    for i in 0..n {
        let server_envs = Environments::new(
            Codebase::new(store.clone()),
            Keyring::new(dir.path().join(format!("server-keys-{i}")), store.clone()).unwrap(),
            EnvOptions::default(),
        );
        let l2 = logs.clone();
        let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 100, background_ms: 40, ..Default::default() };
        servers.push(
            serve(Codebase::new(store.clone()), server_envs, "prod", opts, Arc::new(move |m: &str| l2.lock().unwrap().push(m.to_string()))).await.unwrap(),
        );
    }
    Fx { store, envs, servers, _dir: dir }
}

async fn kv(store: &Arc<dyn ObjectStore>, k: &str) -> Option<String> {
    store.get(&format!("data/prod/kv/{k}")).await.unwrap().map(|o| o.body)
}

async fn until<T, F: std::future::Future<Output = Option<T>>>(mut f: impl FnMut() -> F) -> T {
    for _ in 0..500 {
        if let Some(x) = f().await {
            return x;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out")
}

async fn post(srv: &Server, path: &str) -> (u16, String) {
    let r = reqwest::Client::new().post(format!("http://{}{path}", srv.addr)).body("").send().await.unwrap();
    (r.status().as_u16(), r.text().await.unwrap())
}

async fn state(fx: &Fx, run: &str) -> bg::RunState {
    bg::get_state(fx.store.as_ref(), &bg::flow_state_key("prod", run)).await.unwrap().unwrap().0
}

async fn outbox(fx: &Fx) -> Vec<String> {
    let mut keys = fx.store.list("outbox/prod/").await.unwrap();
    keys.sort();
    keys
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_workflow_sleeps_waits_for_a_signal_and_finishes_once() {
    let fx = setup(2).await;
    let (status, run) = post(&fx.servers[0], "/begin/ann").await;
    assert_eq!(status, 201, "{run}");
    assert!(bg::run_id_ok(&run), "{run}");

    // It sleeps 300 ms, then waits for the signal.
    until(|| async { kv(&fx.store, "slept-ann").await }).await;
    let s = until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    assert_eq!(s.waits, vec![("approved".to_string(), 1)]);
    // Two servers ran it several times over (start, after the sleep): the welcome went once.
    assert_eq!(outbox(&fx).await.len(), 1);

    assert_eq!(post(&fx.servers[1], &format!("/approve/{run}")).await, (200, "sent".into()));
    assert_eq!(until(|| async { kv(&fx.store, "done-ann").await }).await, "v1");
    let s = until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "done") }).await;
    assert_eq!(s.result, Some(serde_json::json!("activated v1")));
    // Emails carry the run's idempotency keys, one per call.
    let sent = outbox(&fx).await;
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent.iter().all(|k| k.contains(&run)), "{sent:?}");
    assert!(bg::active_flows(fx.store.as_ref(), "prod").await.unwrap().is_empty());
    // An ended run takes no more signals.
    assert_eq!(post(&fx.servers[0], &format!("/approve/{run}")).await.0, 404);
    assert_eq!(post(&fx.servers[0], "/approve/wf_nope").await.0, 404);
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_running_workflow_stays_on_the_code_it_started_on() {
    let mut fx = setup(1).await;
    let (_, run) = post(&fx.servers[0], "/begin/bo").await;
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping") }).await;
    // A new version changes the workflow; the run keeps the old one, which its journal matches.
    let v2 = V1.replace("Db.put(\"done-\" ++ id, \"v1\");\n      \"activated v1\"", "Db.put(\"done-\" ++ id, \"v2\");\n      \"activated v2\"");
    assert_ne!(v2, V1);
    let h2 = edit(&mut fx.envs, &v2).await;
    fx.envs.promote("prod", &h2, "human:spring", PromoteOptions::default()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    until(|| async { Some(state(&fx, &run).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    assert_eq!(post(&fx.servers[0], &format!("/approve/{run}")).await.1, "sent");
    assert_eq!(until(|| async { kv(&fx.store, "done-bo").await }).await, "v1");
    // A run started now is on the new code.
    let (_, run2) = post(&fx.servers[0], "/begin/cy").await;
    until(|| async { Some(state(&fx, &run2).await).filter(|s| s.state == "sleeping" && !s.waits.is_empty()) }).await;
    post(&fx.servers[0], &format!("/approve/{run2}")).await;
    assert_eq!(until(|| async { kv(&fx.store, "done-cy").await }).await, "v2");
    for s in fx.servers {
        s.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn durable_is_only_for_workflows() {
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let mut cb = Codebase::new(store.clone());
    cb.init().await.unwrap();
    let mut envs = Environments::new(cb, Keyring::new(dir.path().join("keys"), store.clone()).unwrap(), EnvOptions::default());
    // A workflow must be a named function.
    let bad = "fn w(x: Text): Unit / {Durable} { Durable.sleep(1) }\nfn go(id: Text): Response / {Workflows} {\n  Workflows.start(fn(x: Text) => w(x), id);\n  Response.ok(id)\n}\n";
    let req = EditRequest { source: Some(bad.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    let e = format!("{:?}", envs.cb.edit("main", &req).await);
    assert!(e.contains("S0406") && e.contains("Workflows.start"), "{e}");
    // No environment grants Durable, so a route that sleeps can't be promoted.
    let e = envs.create("prod", Some(routes()), Some(vec!["Durable".into()]), None, "human:spring").await;
    assert!(format!("{e:?}").contains("Durable is never granted"), "{e:?}");
    let src = format!("{V1}\nfn nap(id: Text, body: Text): Response / {{Durable}} {{\n  Durable.sleep(5);\n  Response.ok(id)\n}}\n");
    let h = edit(&mut envs, &src).await;
    let mut r = routes();
    r.insert("POST /nap/:id".into(), "nap".into());
    envs.create("prod", Some(r), Some(vec!["Db".into(), "Email".into(), "Workflows".into()]), None, "human:spring").await.unwrap();
    let blocked = format!("{:?}", envs.promote("prod", &h, "human:spring", PromoteOptions::default()).await.err());
    assert!(blocked.contains("POST /nap/:id needs Durable"), "{blocked}");
}

/// The guide's workflow example (docs/getting-started.md, "Work that takes days") checks.
#[tokio::test]
async fn the_guides_workflow_example_checks() {
    let guide = include_str!("../../../../../docs/getting-started.md");
    let at = guide.find("### Work that takes days: workflows").expect("the guide's workflows section");
    let rest = &guide[at..];
    let start = rest.find("```shadow\n").unwrap() + "```shadow\n".len();
    let code = &rest[start..start + rest[start..].find("```").unwrap()];
    let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let mut cb = Codebase::new(store);
    cb.init().await.unwrap();
    let req = EditRequest { source: Some(code.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() };
    cb.edit("main", &req).await.map_err(|e| format!("{}: {:?}", e.text, e.pos)).unwrap();
}
