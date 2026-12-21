//! The store service's isolation between projects: one
//! process, many projects' stores in one bucket, each under its own prefix, behind the CodeStore
//! effect's [StoreHost]. A stand-in door (tests/door/mod.rs) plays the program in front, which
//! keeps accounts, projects and tokens.

use crate::common;
use crate::door;

use common::{get, post, tmp};
use door::{Door, Shared};
use indexmap::IndexMap;
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::coherent::LEASE_KEY;
use shadow_codestore::limits::UsageRecord;
use shadow_codestore::tenancy::{HubOptions, StoreCaller, import_project, open_control};
use shadow_codestore::{ServeStoreOptions, add_token, serve_store};
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::records::EnvRecord;
use shadow_deploy::{Keyring, verify_hub};
use shadow_store::http::HttpStore;
use shadow_store::{MemoryStore, ObjectStore};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

fn quiet() -> Option<shadow_codestore::control::LogFn> {
    Some(Arc::new(|_: &str| {}))
}

fn routes() -> IndexMap<String, String> {
    [("GET /".to_string(), "hello".to_string())].into_iter().collect()
}

fn hub_opts(dir: &Path, bucket: Arc<MemoryStore>) -> HubOptions {
    HubOptions { dir: dir.to_path_buf(), objects: Some(bucket), log: quiet(), ..Default::default() }
}

/// The store service with two projects in one shared bucket, acme/app and beta/app (free plan).
struct World {
    bucket: Arc<MemoryStore>,
    hub: Door,
    a: (shadow_codestore::tenancy::StoreProject, String),
    b: (shadow_codestore::tenancy::StoreProject, String),
}

async fn hub_world(dir: Option<PathBuf>, bucket: Option<Arc<MemoryStore>>) -> World {
    let dir = dir.unwrap_or_else(tmp);
    let bucket = bucket.unwrap_or_else(|| Arc::new(MemoryStore::new()));
    let hub = Door::open(hub_opts(&dir, bucket.clone()), Shared::default()).await.unwrap();
    let a = hub.project("acme/app", "free").await;
    let b = hub.project("beta/app", "free").await;
    World { bucket, hub, a, b }
}

impl World {
    fn a_tok(&self) -> String {
        self.a.1.clone()
    }
    fn b_tok(&self) -> String {
        self.b.1.clone()
    }
    fn client(&self, slug: &str, token: &str) -> Client {
        client_at(&format!("{}/p/{slug}", self.hub.url), token)
    }
}

struct Client {
    store: Arc<HttpStore>,
    envs: Environments,
}

fn client_at(url: &str, token: &str) -> Client {
    let store = Arc::new(HttpStore::new(url, Some(token.into()), true).unwrap());
    let s: Arc<dyn ObjectStore> = store.clone();
    let envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp(), s).unwrap(), EnvOptions::default());
    Client { store, envs }
}

fn edit(src: &str, author: &str, intent: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: author.into(), intent: intent.into(), ..Default::default() }
}

async fn promote(c: &mut Client, src: &str) -> EnvRecord {
    let _ = c.envs.cb.init().await;
    c.envs.cb.edit("main", &edit(src, "agent:a", "x")).await.unwrap();
    if c.envs.get("prod").await.unwrap().is_none() {
        c.envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    }
    let ns = c.envs.cb.ns_hash_of("main").await.unwrap();
    c.envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record
}

fn err_of<T, E: std::fmt::Display>(r: Result<T, E>) -> String {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.to_string(),
    }
}

fn has(s: &str, re: &str) -> bool {
    regex::Regex::new(re).unwrap().is_match(s)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn each_project_is_a_whole_store_kept_under_its_own_prefix() {
    let w = hub_world(None, None).await;
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    let ra = promote(&mut a, r#"fn hello(): Text { "a" }"#).await;
    let rb = promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    assert_ne!(ra.ns, rb.ns);
    // Every object in the bucket sits under one project's prefix, and the two prefixes split them.
    let all = w.bucket.list("").await.unwrap();
    let pa = format!("p/{}/", w.a.0.id);
    let pb = format!("p/{}/", w.b.0.id);
    assert!(all.len() > 10);
    // The Hub's own control state sits under c/; nothing a project stores goes there.
    for k in &all {
        assert!(k.starts_with(&pa) || k.starts_with(&pb) || k.starts_with("c/"), "{k}");
    }
    // The same definition stored by both is kept twice: nothing is shared by hash.
    let defs_a = a.store.list("defs/").await.unwrap();
    let defs_b = b.store.list("defs/").await.unwrap();
    for d in defs_a.iter().filter(|x| defs_b.contains(x)) {
        assert!(w.bucket.get(&format!("{pa}{d}")).await.unwrap().is_some());
        assert!(w.bucket.get(&format!("{pb}{d}")).await.unwrap().is_some());
    }
    // Each project's records carry its own Hub key.
    let ia = a.store.describe().await.unwrap().hub_key.expect("a hub key");
    let ib = b.store.describe().await.unwrap().hub_key.expect("a hub key");
    assert_ne!(ia, ib);
    assert_eq!(a.envs.get("prod").await.unwrap().unwrap().0.hub.unwrap()["key"], json!(ia));
    assert_eq!(b.envs.get("prod").await.unwrap().unwrap().0.hub.unwrap()["key"], json!(ib));
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_key_in_two_projects_never_mixes_in_memory_or_in_the_bucket() {
    let w = hub_world(None, None).await;
    let a = w.client("acme/app", &w.a_tok());
    let b = w.client("beta/app", &w.b_tok());
    a.store.put_if_absent("data/prod/kv/k", "from a").await.unwrap();
    // Creating something that exists only in A, from B, behaves as if A didn't exist.
    assert!(b.store.put_if_absent("data/prod/kv/k", "from b").await.unwrap());
    for _ in 0..20 {
        assert_eq!(a.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from a");
        assert_eq!(b.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from b");
    }
    // A compare-and-swap with A's tag doesn't touch B's copy.
    let ta = a.store.get("data/prod/kv/k").await.unwrap().unwrap().etag;
    let tb = b.store.get("data/prod/kv/k").await.unwrap().unwrap().etag;
    let tag = if ta == tb { "nope".to_string() } else { ta };
    assert_eq!(b.store.put_if_match("data/prod/kv/k", "b2", Some(&tag)).await.unwrap(), None);
    assert_eq!(b.store.get("data/prod/kv/k").await.unwrap().unwrap().body, "from b");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_signed_for_one_project_is_refused_in_another() {
    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let w = hub_world(Some(dir.clone()), Some(bucket.clone())).await;
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    promote(&mut a, r#"fn hello(): Text { "a" }"#).await;
    promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    let a_tok = w.a_tok();
    let a_id = w.a.0.id.clone();
    let b_id = w.b.0.id.clone();
    let projects = w.hub.dir.clone();
    w.hub.close().await;
    // Someone with the bucket key copies B's signed prod record over A's.
    let rec_b = bucket.get(&format!("p/{b_id}/refs/env/prod")).await.unwrap().unwrap().body;
    let cur = bucket.get(&format!("p/{a_id}/refs/env/prod")).await.unwrap().unwrap();
    bucket.put_if_match(&format!("p/{a_id}/refs/env/prod"), &rec_b, Some(&cur.etag)).await.unwrap();
    let hub = Door::open(hub_opts(&dir, bucket.clone()), projects).await.unwrap();
    let mut a2 = client_at(&format!("{}/p/acme/app", hub.url), &a_tok);
    let _ = &mut a2;
    let w = World { bucket, hub, a: w.a, b: w.b };
    let mut a2 = w.client("acme/app", &a_tok);
    let Err(e) = a2.envs.get("prod").await else { panic!("refused") };
    let e = e.message();
    assert!(has(&e, "(?i)hub|signed|key"), "{e}");
    let e = err_of(a2.store.get("refs/env/prod").await);
    assert!(has(&e, "(?i)hub|signed|key"), "{e}");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_a_test_that_loops_or_grows_without_end_fails_its_promote_and_nobody_else_waits() {
    // Beta reads as fast as it can for as long as A's promote runs, which is longer on a slower
    // machine: on the free plan its burst runs out (HTTP 429) and the test would measure that.
    // This test is about CPU isolation, so beta is on the pro plan.
    let w = hub_world(None, None).await;
    w.hub.set_plan("beta/app", "pro");
    let mut a = w.client("acme/app", &w.a_tok());
    let mut b = w.client("beta/app", &w.b_tok());
    promote(&mut b, r#"fn hello(): Text { "b" }"#).await;
    b.store.put_if_absent("data/prod/kv/x", "1").await.unwrap();
    let _ = a.envs.cb.init().await;
    let src = r#"fn hello(): Text { "a" }
fn spin(n: Int): Bool { spin(n + 1) }
fn grow(s: Text, n: Int): Text { if n == 0 { s } else { grow(s ++ s, n - 1) } }
test spins { spin(0) }
test grows { Text.length(grow("ab", 60)) > 0 }"#;
    a.envs.cb.edit("main", &edit(src, "agent:a", "x")).await.unwrap();
    a.envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    let ns = a.envs.cb.ns_hash_of("main").await.unwrap();
    // While A's promote runs its tests on the Hub, B's reads stay quick.
    let done = Arc::new(AtomicBool::new(false));
    let bs = b.store.clone();
    let d2 = done.clone();
    let reads = tokio::spawn(async move {
        let mut slow: Vec<f64> = vec![];
        while !d2.load(Ordering::SeqCst) {
            let t = Instant::now();
            assert_eq!(bs.get("data/prod/kv/x").await.unwrap().unwrap().body, "1");
            slow.push(t.elapsed().as_secs_f64() * 1000.0);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        slow
    });
    let r = post(&format!("{}/p/acme/app/v1/envs/prod/promote", w.hub.url), Some(&w.a_tok()), json!({ "ns": ns, "signer": "agent:a" })).await;
    done.store(true, Ordering::SeqCst);
    let slow = reads.await.unwrap();
    assert_ne!(r.status, 200, "{}", r.text);
    assert!(has(&r.text, "spins|grows"), "{}", r.text);
    assert!(slow.len() >= 3, "only {} reads ran during the promote", slow.len());
    let max = slow.iter().cloned().fold(0.0, f64::max);
    assert!(max < 500.0, "a read took {max:.0} ms during another project's promote");
    // The Hub is still fine afterwards.
    assert_eq!(b.store.get("data/prod/kv/x").await.unwrap().unwrap().body, "1");
    w.hub.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn limits_the_stream_limit_stored_bytes_for_the_hubs_code_and_usage() {
    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let records: Arc<Mutex<Vec<UsageRecord>>> = Arc::new(Mutex::new(vec![]));
    let rec2 = records.clone();
    let hub = Door::open(
        HubOptions { on_usage: Some(Arc::new(move |r: &UsageRecord| rec2.lock().unwrap().push(r.clone()))), ..hub_opts(&dir, bucket.clone()) },
        Shared::default(),
    )
    .await
    .unwrap();
    let (pa, a) = hub.project("acme/app", "tiny").await;
    let (_, b) = hub.project("beta/app", "tiny").await;
    let u = hub.url.clone();
    let sa = HttpStore::new(&format!("{u}/p/acme/app"), Some(a.clone()), true).unwrap();
    let sb = HttpStore::new(&format!("{u}/p/beta/app"), Some(b.clone()), true).unwrap();
    // The store counts what an org stores and tells the Hub's code (CodeStore.usage), which
    // refuses writes past the plan's storage; the store itself refuses none (nor any request rate).
    assert!(sa.put_if_absent("data/dev/kv/a", &"x".repeat(200)).await.unwrap());
    assert!(sa.put_if_absent("data/dev/kv/b", &"x".repeat(200)).await.unwrap());
    assert!(sa.put_if_absent("data/dev/kv/c", "x").await.unwrap());
    let (stored, own) = hub.host.usage(&pa.store()).await.unwrap();
    assert!(stored >= 400 && !own, "{stored}");
    for _ in 0..10 {
        assert_eq!(sa.get("data/dev/kv/a").await.unwrap().unwrap().body.len(), 200);
    }
    assert!(sb.put_if_absent("data/dev/kv/z", "1").await.unwrap());
    // One stream at a time on this plan.
    let s1 = reqwest::Client::new().get(format!("{u}/p/beta/app/v1/watch?env=dev")).bearer_auth(&b).send().await.unwrap();
    assert_eq!(s1.status().as_u16(), 200);
    let s2 = get(&format!("{u}/p/beta/app/v1/watch?env=dev"), Some(&b)).await;
    assert_eq!(s2.status, 429);
    drop(s1);
    hub.close().await;
    let ctl = open_control(&dir, Some(bucket.clone()), None, None, None).unwrap();
    // Usage, written as create-only records and handed to the hook.
    let records = records.lock().unwrap().clone();
    let acme: Vec<&UsageRecord> = records.iter().filter(|r| r.org == "acme").collect();
    assert!(!acme.is_empty());
    assert!(acme.iter().map(|r| r.counts.writes).sum::<i64>() >= 2);
    assert!(acme.iter().map(|r| r.counts.bytes_in).sum::<i64>() >= 400);
    let files: Vec<String> = ctl.list("usage/acme/").await.unwrap().into_iter().filter(|f| f.ends_with(".json")).collect();
    assert!(!files.is_empty());
    for f in &files {
        assert!(f.starts_with("usage/acme/"));
    }
    assert!(records.iter().any(|r| r.org == "beta" && r.counts.stream_seconds >= 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn import_a_single_project_hubs_store_moves_in_with_its_history_hub_key_high_water_marks_and_tokens() {
    // The old world: one Hub, one bucket, an app's runtime token, two promotions.
    let old_dir = tmp();
    let old_bucket = Arc::new(MemoryStore::new());
    let old =
        serve_store(ServeStoreOptions { dir: old_dir.clone(), port: 0, objects: Some(old_bucket.clone()), log: quiet(), ..Default::default() }).await.unwrap();
    let agent = add_token(&old_dir, "agent:a", &["write".into()], None).unwrap();
    let runtime = add_token(&old_dir, "runtime:app", &["runtime".into()], None).unwrap();
    let hub_key = HttpStore::new(&old.url, Some(agent.clone()), true).unwrap().describe().await.unwrap().hub_key.unwrap();
    let mut c0 = client_at(&old.url, &agent);
    let r1 = promote(&mut c0, "fn hello(): Text { \"one\" }").await;
    let r2 = promote(&mut c0, "fn hello(): Text { \"two\" }").await;
    assert!(r2.seq > r1.seq);

    let dir = tmp();
    let bucket = Arc::new(MemoryStore::new());
    let ctl = open_control(&dir, Some(bucket.clone()), Some(vec![7u8; 32]), None, None).unwrap();
    let quiet_log = |_: &str| {};
    // A running old Hub holds its lease: the import refuses rather than copy a store that is still changing.
    let e = err_of(import_project(&ctl, "acme/bugboard", &old_dir, old_bucket.clone(), bucket.clone(), false, &quiet_log).await.map(|_| ()));
    assert!(e.contains("stop it first"), "{e}");
    old.close().await;
    let lease: Value = serde_json::from_str(&old_bucket.get(LEASE_KEY).await.unwrap().unwrap().body).unwrap();
    assert!(lease["until"].as_f64().unwrap() <= shadow_deploy::util::now_ms() as f64, "{lease}");
    let r = import_project(&ctl, "acme/bugboard", &old_dir, old_bucket.clone(), bucket.clone(), false, &quiet_log).await.unwrap();
    assert!(r.objects > 5);
    assert_eq!(r.tokens, 3); // the agent's, the app's, and the admin token the old Hub made
    // A second import of the same name is the program in front's to refuse, before anything is
    // copied.
    // A fresh setup token, never one the old Hub may have shown in its logs.
    let key = format!("projects/{}/files", r.project.id);
    let sealed = ctl.read::<Value>(&key).await.unwrap().unwrap();
    let moved: Value = ctl.unseal(&key, sealed["sealed"].as_str().unwrap()).unwrap();
    let setup = moved["files"]["setup-token"].as_str().unwrap();
    assert!(has(setup, r"^[A-Za-z0-9_-]{24}$"), "{setup}");
    assert_eq!(moved["files"]["hub-key.pem"].as_str().unwrap(), std::fs::read_to_string(old_dir.join("hub-key.pem")).unwrap());

    // The program in front lists it with the tokens it already has: here, the door.
    let projects = Shared::default();
    let p = shadow_codestore::tenancy::StoreProject {
        id: r.project.id.clone(),
        org: "acme".into(),
        name: "bugboard".into(),
        plan: door::plan_of("free"),
        members: vec![],
    };
    projects.lock().unwrap().projects.insert("acme/bugboard".into(), p);
    for (t, principal, scopes) in [(&agent, "agent:a", vec!["write".to_string()]), (&runtime, "runtime:app", vec!["runtime".to_string()])] {
        let caller = StoreCaller { principal: principal.into(), scopes, envs: None, by: None, token: Some(t.chars().take(24).collect()) };
        projects.lock().unwrap().tokens.insert(t.clone(), ("acme/bugboard".into(), caller));
    }
    let hub = Door::open(HubOptions { master_key: Some(vec![7u8; 32]), ..hub_opts(&dir, bucket.clone()) }, projects).await.unwrap();
    let url = format!("{}/p/acme/bugboard", hub.url);
    // The same Hub key, the same tokens, the same history.
    let mut c = client_at(&url, &agent);
    assert_eq!(c.store.describe().await.unwrap().hub_key.as_deref(), Some(hub_key.as_str()));
    let now = c.envs.get("prod").await.unwrap().unwrap().0;
    assert_eq!(now.seq, r2.seq);
    assert_eq!(now.ns, r2.ns);
    assert!(verify_hub(&now.to_value(), &hub_key).is_ok());
    let mut rt = client_at(&url, &runtime);
    assert_eq!(rt.envs.get("prod").await.unwrap().unwrap().0.ns, r2.ns);
    // A runtime token still can't write.
    assert!(rt.store.put_if_absent("defs/x", "{}").await.is_err());
    // New promotions carry on from the old counter, signed by the same key.
    let r3 = promote(&mut c, "fn hello(): Text { \"three\" }").await;
    assert_eq!(r3.seq, r2.seq + 1);
    assert!(verify_hub(&c.envs.get("prod").await.unwrap().unwrap().0.to_value(), &hub_key).is_ok());
    hub.close().await;
}
