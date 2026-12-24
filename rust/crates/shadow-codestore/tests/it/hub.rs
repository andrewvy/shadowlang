//! The Rust Hub in front of a bucket: tokens limited to
//! environments, environment records signed by the hub's own key, and a counter that never
//! goes backwards, so a raw write to the bucket can neither put unapproved code live nor
//! replay an older record.

use crate::common::{self, asking};
use crate::hubkey::{ada, root, sign};
use serde_json::{Value, json};
use shadow_codebase::{Codebase, EditRequest};
use shadow_codestore::coherent::{CoherentOptions, CoherentStore, LEASE_KEY};
use shadow_codestore::guard::{GuardOptions, GuardedStore};
use shadow_codestore::routed::{RoutedStore, bucket_env_for};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::log::Log;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions, RemoteEnvs};
use shadow_deploy::records::{EnvRecord, record_hash};
use shadow_deploy::trust::BranchRule;
use shadow_deploy::{KeyEnv, Keyring, Trust, env_allows, env_of_key, load_hub_key, verify_hub};
use shadow_server::{ServeOptions, serve};
use shadow_store::http::HttpStore;
use shadow_store::{DirStore, MemoryStore, ObjectStore, StoreError};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

const APP: &str = r#"fn hello(): Text { "one" }"#;
const APP2: &str = r#"fn hello(): Text { "two" }"#;

fn tmp() -> PathBuf {
    // Kept for the test's life: the OS cleans the temp folder.
    tempfile::tempdir().unwrap().keep()
}

fn routes() -> indexmap::IndexMap<String, String> {
    [("GET /".to_string(), "hello".to_string())].into_iter().collect()
}

async fn start(bucket: Arc<dyn ObjectStore>, dir: PathBuf) -> Served {
    serve_store(ServeStoreOptions { dir, port: 0, objects: Some(bucket), log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

fn client(s: &Served, token: String) -> Arc<HttpStore> {
    Arc::new(HttpStore::new(&s.url, Some(token), true).unwrap())
}

fn envs_on(store: Arc<dyn ObjectStore>, o: EnvOptions) -> Environments {
    Environments::new(Codebase::new(store.clone()), Keyring::new(tmp(), store).unwrap(), o)
}

/// A hub over an in-memory "bucket", and a client with a write token.
struct World {
    svc: Served,
    dir: PathBuf,
    bucket: Arc<MemoryStore>,
    store: Arc<HttpStore>,
    envs: Environments,
}

async fn world(bucket: Arc<MemoryStore>, dir: PathBuf) -> World {
    let svc = start(bucket.clone(), dir.clone()).await;
    let store = client(&svc, add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let mut envs = envs_on(store.clone(), asking(&store));
    let _ = envs.cb.init().await;
    World { svc, dir, bucket, store, envs }
}

async fn promote(w: &mut World, env: &str, src: &str) -> shadow_deploy::Result<EnvRecord> {
    w.envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await?;
    if w.envs.get(env).await?.is_none() {
        w.envs.create(env, Some(routes()), None, None, "agent:a").await?;
    }
    let ns = w.envs.cb.ns_hash_of("main").await?;
    Ok(w.envs.promote(env, &ns, "agent:a", PromoteOptions::default()).await?.record)
}

async fn raw(s: &dyn ObjectStore, key: &str) -> Value {
    serde_json::from_str(&s.get(key).await.unwrap().unwrap().body).unwrap()
}

fn rec_of(v: &Value) -> EnvRecord {
    serde_json::from_value(v.clone()).unwrap()
}

fn msg<T, E: std::fmt::Display>(r: Result<T, E>) -> String {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.to_string(),
    }
}

/// What the Hub said when it refused an environment call, however the client carried it.
fn refusal(r: std::result::Result<Value, shadow_store::http::Refused>) -> String {
    match r {
        Ok(v) => panic!("expected a refusal, got {v}"),
        Err(Ok(e)) => e.message,
        Err(Err(e)) => e.to_string(),
    }
}

fn smsg<T>(r: shadow_deploy::Result<T>) -> String {
    match r {
        Ok(_) => panic!("expected an error"),
        Err(e) => e.message(),
    }
}

#[test]
fn which_environment_a_key_belongs_to() {
    let env = |k: &str| match env_of_key(k) {
        KeyEnv::Env(e) => Some(e),
        KeyEnv::Any => Some("*".into()),
        KeyEnv::None => None,
    };
    assert_eq!(env("refs/env/prod").as_deref(), Some("prod"));
    assert_eq!(env("data/prod/kv/x").as_deref(), Some("prod"));
    assert_eq!(env("pending/dev/123").as_deref(), Some("dev"));
    assert_eq!(env("approvals/prod/1/a").as_deref(), Some("prod"));
    assert_eq!(env("outbox/prod/9").as_deref(), Some("prod"));
    for k in ["data/", "refs/env/", "refs/", ""] {
        assert_eq!(env(k).as_deref(), Some("*"), "{k}");
    }
    for k in ["defs/abc", "trust/000001", "refs/ns/main"] {
        assert_eq!(env(k), None, "{k}");
    }
    let dev = ["dev".to_string()];
    assert!(env_allows(Some(&dev), "data/dev/kv/x"));
    assert!(!env_allows(Some(&dev), "data/prod/kv/x"));
    assert!(!env_allows(Some(&dev), "data/"));
    assert!(env_allows(Some(&dev), "defs/abc"));
    assert!(env_allows(None, "data/prod/kv/x"));
    // Sealed secrets are kept with the code, and each environment's are still its own.
    assert_eq!(env("secrets/prod/abc"), None);
    assert!(env_allows(Some(&dev), "secrets/dev/abc"));
    for k in ["secrets/prod/abc", "secrets/", "secrets/dev"] {
        assert!(!env_allows(Some(&dev), k), "{k}");
    }
    assert!(env_allows(None, "secrets/prod/abc"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hub_signs_every_record_it_accepts_and_clients_check_it() {
    let mut w = world(Arc::new(MemoryStore::new()), tmp()).await;
    let info = w.store.describe().await.unwrap();
    let hub_key = info.hub_key.clone().unwrap();
    // A Hub made now has a hybrid key: Ed25519 and ML-DSA-65, both of which must verify.
    assert!(hub_key.starts_with("ed25519+mldsa65:"), "{hub_key}");
    let rec = promote(&mut w, "prod", APP).await.unwrap();
    let stored = raw(w.bucket.as_ref(), "refs/env/prod").await;
    assert!(stored.get("hub").is_some_and(|h| !h.is_null()), "the record in the bucket carries the hub's signature");
    assert!(verify_hub(&stored, &hub_key).is_ok());
    // Either half alone is refused: drop the ML-DSA part, or pass the Ed25519 part off as an
    // Ed25519-only Hub key's signature.
    let sig = stored["hub"]["sig"].as_str().unwrap().to_string();
    let (ed_part, _) = sig.split_once('.').unwrap();
    let mut stripped = stored.clone();
    stripped["hub"]["sig"] = json!(ed_part);
    assert!(verify_hub(&stripped, &hub_key).is_err());
    let ed_only = format!("ed25519:{}", hub_key.trim_start_matches("ed25519+mldsa65:").split('.').next().unwrap());
    stripped["hub"]["key"] = json!(ed_only);
    assert!(verify_hub(&stripped, &ed_only).is_err(), "a hybrid's Ed25519 part signs under its own namespace");
    // The signature is an attestation, not content: the record's identity does not change.
    assert_eq!(record_hash(&rec_of(&stored)), record_hash(&rec));
    // A client that pinned the key reads it; a client that pinned another key refuses it.
    let store: Arc<dyn ObjectStore> = w.store.clone();
    let mut pinned = envs_on(store.clone(), EnvOptions { hub_key: Some(Some(hub_key.clone())), ..Default::default() });
    assert_eq!(pinned.get("prod").await.unwrap().unwrap().0.ns, rec.ns);
    let other = load_hub_key(&tmp()).unwrap().public;
    let mut wrong = envs_on(store, EnvOptions { hub_key: Some(Some(other.clone())), ..Default::default() });
    assert!(smsg(wrong.get("prod").await).contains("different hub key"));
    // A client that sends its own hub field gets it replaced, not trusted.
    let mut forged = raw(w.bucket.as_ref(), "refs/env/prod").await;
    forged["hub"] = json!({ "key": other, "sig": "x" });
    let cur = w.store.get("refs/env/prod").await.unwrap().unwrap();
    let _ = w.store.put_if_match("refs/env/prod", &forged.to_string(), Some(&cur.etag)).await;
    assert_eq!(raw(w.bucket.as_ref(), "refs/env/prod").await["hub"]["key"], json!(hub_key));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_written_behind_the_hubs_back_is_refused() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let mut w = world(bucket.clone(), dir.clone()).await;
    let hub_key = w.store.describe().await.unwrap().hub_key.unwrap();
    let first = promote(&mut w, "prod", APP).await.unwrap();
    // Someone with the bucket key writes a record of their own (signed by a client key, but not by the hub).
    let o = bucket.get("refs/env/prod").await.unwrap().unwrap();
    let mut unsigned: Value = serde_json::from_str(&o.body).unwrap();
    unsigned.as_object_mut().unwrap().remove("hub");
    unsigned["seq"] = json!(first.seq + 5);
    bucket.put_if_match("refs/env/prod", &unsigned.to_string(), Some(&o.etag)).await.unwrap();
    // The running hub remembers what it wrote, and keeps handing that out.
    assert_eq!(raw(w.store.as_ref(), "refs/env/prod").await["seq"], json!(first.seq));
    // Restarted, it reads the bucket again and refuses the stranger's record.
    w.svc.close().await;
    let w = world(bucket.clone(), dir).await;
    assert!(msg(w.store.get("refs/env/prod").await).contains("changed outside the hub"));
    // A server reading the bucket directly, with the hub key pinned, refuses it too.
    let mut direct = envs_on(bucket.clone(), EnvOptions { hub_key: Some(Some(hub_key)), ..Default::default() });
    assert!(smsg(direct.get("prod").await).contains("not written through the hub"));
    w.svc.close().await;
}

/// What the hub signed is good for the environment that it names, and for no other.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_record_of_another_environment_is_refused() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let mut w = world(bucket.clone(), dir.clone()).await;
    let hub_key = w.store.describe().await.unwrap().hub_key.unwrap();
    for (env, app) in [("prod", APP), ("dev", APP), ("dev", APP2)] {
        promote(&mut w, env, app).await.unwrap();
    }
    w.svc.close().await;
    let (dev, prod) = (bucket.get("refs/env/dev").await.unwrap().unwrap(), bucket.get("refs/env/prod").await.unwrap().unwrap());
    bucket.put_if_match("refs/env/prod", &dev.body, Some(&prod.etag)).await.unwrap().unwrap();
    let w = world(bucket.clone(), dir).await;
    assert!(msg(w.store.get("refs/env/prod").await).contains("changed outside the hub: it holds a record of dev"));
    let mut direct = envs_on(bucket, EnvOptions { hub_key: Some(Some(hub_key)), ..Default::default() });
    assert!(direct.get("dev").await.unwrap().is_some());
    assert_eq!(smsg(direct.get("prod").await), "where the record of environment prod should be is one of dev");
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_older_signed_record_put_back_is_a_replay() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let mut w = world(bucket.clone(), dir.clone()).await;
    let hub_key = w.store.describe().await.unwrap().hub_key.unwrap();
    assert!(bucket.get("refs/env/prod").await.unwrap().is_none());
    promote(&mut w, "prod", APP).await.unwrap();
    let v1 = bucket.get("refs/env/prod").await.unwrap().unwrap().body;
    let v1_seq = serde_json::from_str::<Value>(&v1).unwrap()["seq"].as_i64().unwrap();
    // A server reading the bucket directly sees version 1, then version 2.
    let mut direct = envs_on(bucket.clone(), EnvOptions { hub_key: Some(Some(hub_key)), ..Default::default() });
    assert_eq!(direct.get("prod").await.unwrap().unwrap().0.seq, v1_seq);
    promote(&mut w, "prod", APP2).await.unwrap();
    assert!(direct.get("prod").await.unwrap().unwrap().0.seq > v1_seq);
    w.svc.close().await;
    // The hub restarts; meanwhile someone copies version 1 back into the bucket.
    let cur = bucket.get("refs/env/prod").await.unwrap().unwrap();
    bucket.put_if_match("refs/env/prod", &v1, Some(&cur.etag)).await.unwrap();
    let mut w = world(bucket.clone(), dir).await;
    assert!(msg(w.store.get("refs/env/prod").await).contains("replayed record"));
    assert!(smsg(direct.get("prod").await).contains("went backwards"));
    // Moving the pointer on from the replayed record is refused too: it must be restored first.
    let e = smsg(promote(&mut w, "prod", APP).await);
    assert!(e.contains("replayed record") || e.contains("changed outside"), "{e}");
    w.svc.close().await;
}

/// A bucket that answers the next read of a key late: with what was there when it was asked.
#[derive(Default)]
pub struct Late {
    inner: MemoryStore,
    pub key: Mutex<Option<String>>,
    pub asked: tokio::sync::Notify,
    pub answer: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl ObjectStore for Late {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        let found = self.inner.get(k).await;
        let late = self.key.lock().unwrap().take_if(|key| key == k).is_some();
        if late {
            self.asked.notify_one();
            self.answer.notified().await;
        }
        found
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.inner.put_if_match(k, b, e).await
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(p).await
    }
    async fn delete(&self, k: &str) -> shadow_store::Result<bool> {
        self.inner.delete(k).await
    }
}

/// What lands while the answer to a read is on its way does not make that answer a replay.
#[tokio::test]
async fn a_read_can_be_overtaken_by_a_write() {
    let bucket = Arc::new(Late::default());
    let hub = Some(Arc::new(load_hub_key(&tmp()).unwrap()));
    let opts = GuardOptions { hub, allow_trust_init: true, allow_dev_root: true, ..Default::default() };
    let store = Arc::new(GuardedStore::new(bucket.clone(), opts));
    // Reads a key, and once the bucket has looked, has `write` done before it answers.
    let overtaken = async |key: &str, write: std::pin::Pin<Box<dyn Future<Output = ()> + '_>>| {
        *bucket.key.lock().unwrap() = Some(key.into());
        let (read, key) = (store.clone(), key.to_string());
        let read = tokio::spawn(async move { read.get(&key).await });
        bucket.asked.notified().await;
        write.await;
        bucket.answer.notify_one();
        read.await.unwrap()
    };

    let mut envs = envs_on(store.clone(), EnvOptions::default());
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    let was = envs.create("dev", Some(routes()), None, None, "agent:a").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let promoted = async {
        envs.promote("dev", &ns, "agent:a", PromoteOptions::default()).await.unwrap();
    };
    let got = overtaken("refs/env/dev", Box::pin(promoted)).await.unwrap().unwrap();
    assert_eq!(serde_json::from_str::<EnvRecord>(&got.body).unwrap().seq, was.seq);
    // The same when it is deleted, and made anew.
    let anew = async {
        assert!(store.delete("refs/env/dev").await.unwrap());
        envs.create("dev", Some(routes()), None, None, "agent:a").await.unwrap();
    };
    assert!(overtaken("refs/env/dev", Box::pin(anew)).await.unwrap().is_some());
    // The answer after that is of now, and an older one is a replay.
    let old = got.body;
    let cur = store.get("refs/env/dev").await.unwrap().unwrap();
    let next = envs.promote("dev", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record;
    assert!(next.seq > serde_json::from_str::<EnvRecord>(&cur.body).unwrap().seq);
    let etag = bucket.get("refs/env/dev").await.unwrap().unwrap().etag;
    bucket.put_if_match("refs/env/dev", &old, Some(&etag)).await.unwrap();
    assert!(msg(store.get("refs/env/dev").await).contains("replayed record"));

    // An entry of the trust log that comes while somebody looks whether there is one.
    let root = async {
        assert!(store.put_if_absent("trust/000000", &root(&ada())).await.unwrap());
    };
    assert_eq!(overtaken("trust/000000", Box::pin(root)).await.unwrap(), None);
    assert!(store.get("trust/000000").await.unwrap().is_some());
    bucket.delete("trust/000000").await.unwrap();
    assert!(msg(store.get("trust/000000").await).contains("rolled back outside the hub"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_token_limited_to_dev_cannot_touch_prod() {
    let mut w = world(Arc::new(MemoryStore::new()), tmp()).await;
    promote(&mut w, "prod", APP).await.unwrap();
    promote(&mut w, "dev", APP).await.unwrap();
    let dev = client(&w.svc, add_token(&w.dir, "agent:dev", &["write".into()], Some(vec!["dev".into()])).unwrap());
    assert!(dev.get("refs/env/dev").await.unwrap().is_some());
    assert!(msg(dev.get("refs/env/prod").await).contains("may not GET refs/env/prod"));
    assert!(msg(dev.put_if_absent("data/prod/kv/x", "1").await).contains("may not PUT"));
    assert!(dev.put_if_absent("data/dev/kv/x", "1").await.unwrap());
    assert!(msg(dev.approval_link("prod", "123").await).contains("not for prod"));
    // Code is shared: a dev token reads it.
    let ns = raw(w.bucket.as_ref(), "refs/env/dev").await["ns"].as_str().unwrap().to_string();
    assert!(dev.get(&format!("ns/{ns}")).await.unwrap().is_some());
    // Listing environments shows only dev.
    assert_eq!(dev.list("refs/env/").await.unwrap(), vec!["refs/env/dev".to_string()]);
    // A dev-only client works end to end on dev.
    let mut envs = envs_on(dev.clone(), asking(&dev));
    envs.cb.edit("main", &EditRequest { source: Some(APP2.into()), author: "agent:dev".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("dev", &ns, "agent:dev", PromoteOptions::default()).await.unwrap();
    assert!(smsg(envs.promote("prod", &ns, "agent:dev", PromoteOptions::default()).await).contains("is not for prod"));
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_written_before_the_hub_had_a_key_are_signed_at_startup() {
    // A store written directly (no hub), as stores were before.
    let bucket = Arc::new(MemoryStore::new());
    let mut envs = envs_on(bucket.clone(), EnvOptions::default());
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    let before = envs.promote("prod", &ns, "agent:a", PromoteOptions::default()).await.unwrap().record;
    assert!(before.hub.is_none());
    let w = world(bucket.clone(), tmp()).await;
    let after = raw(bucket.as_ref(), "refs/env/prod").await;
    assert!(after.get("hub").is_some_and(|h| !h.is_null()));
    assert_eq!(record_hash(&rec_of(&after)), record_hash(&before));
    assert_eq!(after["seq"], json!(before.seq));
    // And a server that pins the key serves it.
    let hub_key = w.store.describe().await.unwrap().hub_key.unwrap();
    let rt_envs = envs_on(bucket.clone(), EnvOptions { hub_key: Some(Some(hub_key)), ..Default::default() });
    let srv = serve(Codebase::new(bucket.clone()), rt_envs, "prod", ServeOptions { host: "127.0.0.1".into(), port: 0, ..Default::default() }, Log::none())
        .await
        .unwrap();
    assert_eq!(reqwest::get(format!("http://{}/", srv.addr)).await.unwrap().text().await.unwrap(), "one");
    srv.stop().await;
    w.svc.close().await;
}

/// Counts the environment calls a client makes to the hub.
struct Counting {
    inner: Arc<HttpStore>,
    calls: Mutex<Vec<String>>,
}

#[async_trait::async_trait]
impl RemoteEnvs for Counting {
    async fn env_call(&self, env: &str, op: &str, body: Value) -> shadow_deploy::Result<Value> {
        self.calls.lock().unwrap().push(format!("{op} {env}"));
        RemoteEnvs::env_call(self.inner.as_ref(), env, op, body).await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn behind_a_hub_promote_and_rollback_are_one_call_and_agents_need_no_keys() {
    let dir = tmp();
    let svc = start(Arc::new(MemoryStore::new()), dir.clone()).await;
    let store = client(&svc, add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let counting = Arc::new(Counting { inner: store.clone(), calls: Mutex::new(vec![]) });
    let keys_dir = tmp().join("keys");
    let remote: Arc<dyn RemoteEnvs> = counting.clone();
    let s: Arc<dyn ObjectStore> = store.clone();
    let mut envs =
        Environments::new(Codebase::new(s.clone()), Keyring::new(keys_dir.clone(), s).unwrap(), EnvOptions { remote: Some(remote), ..Default::default() });
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap();
    let ns1 = envs.cb.ns_hash_of("main").await.unwrap();
    counting.calls.lock().unwrap().clear();
    let r1 = envs.promote("prod", &ns1, "agent:a", PromoteOptions::default()).await.unwrap();
    assert_eq!(*counting.calls.lock().unwrap(), vec!["promote prod".to_string()]);
    assert_eq!(r1.record.ns.as_deref(), Some(ns1.as_str()));
    assert_eq!(r1.record.signer, "agent:a");
    assert!(!r1.evidence_hash.is_empty());
    // The hub signed the record; the agent's machine holds no key.
    assert!(std::fs::read_dir(&keys_dir).map(|d| d.count() == 0).unwrap_or(true));
    envs.cb.edit("main", &EditRequest { source: Some(APP2.into()), author: "agent:a".into(), intent: "y".into(), ..Default::default() }).await.unwrap();
    let ns2 = envs.cb.ns_hash_of("main").await.unwrap();
    envs.promote("prod", &ns2, "agent:a", PromoteOptions::default()).await.unwrap();
    counting.calls.lock().unwrap().clear();
    let back = envs.rollback("prod", None, "agent:a", None).await.unwrap();
    assert_eq!(*counting.calls.lock().unwrap(), vec!["rollback prod".to_string()]);
    assert_eq!(back.ns.as_deref(), Some(ns1.as_str()));
    // The token decides who signs: a client cannot claim to be someone else.
    let other = envs.configure("prod", None, Some(vec!["Log".into()]), None, "human:morgan", None).await.unwrap();
    assert_eq!(other.signer, "agent:a");
    // Errors keep their code across the call.
    assert!(envs.promote("prod", &format!("sh1_{}", "0".repeat(40)), "agent:a", PromoteOptions::default()).await.is_err());
    // What the branch holds as a conflict goes with the call.
    envs.cb.fork("main", "other").await.unwrap();
    for (branch, says) in [("main", "three"), ("other", "four")] {
        let source = Some(format!("fn hello(): Text {{ \"{says}\" }}"));
        envs.cb.edit(branch, &EditRequest { source, author: "agent:a".into(), intent: says.into(), ..Default::default() }).await.unwrap();
    }
    envs.cb.merge("other", "main", "agent:a").await.unwrap();
    let (ns3, held) = envs.version_of("main").await.unwrap();
    let e = smsg(envs.promote("prod", &ns3, "agent:a", PromoteOptions { held, ..Default::default() }).await);
    assert!(e.contains("`hello` has two versions, of the changes "), "{e}");
    // A token limited to dev cannot change prod; a read-only token cannot change anything.
    let dev = client(&svc, add_token(&dir, "agent:d", &["write".into()], Some(vec!["dev".into()])).unwrap());
    let e = refusal(dev.env_call("prod", "promote", &json!({ "ns": ns1 })).await);
    assert!(e.contains("not for prod"), "{e}");
    let ro = client(&svc, add_token(&dir, "agent:r", &["read".into()], None).unwrap());
    let e = refusal(ro.env_call("prod", "rollback", &json!({})).await);
    assert!(e.contains("may not change environments"), "{e}");
    svc.close().await;
}

/// An environment's record names whose token it was, or the agent at work in that person's terminal.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_names_the_agent_that_uses_a_person_s_token() {
    let dir = tmp();
    let svc = start(Arc::new(MemoryStore::new()), dir.clone()).await;
    let store = client(&svc, add_token(&dir, "human:morgan", &["admin".into()], None).unwrap());
    let (remote, s): (Arc<dyn RemoteEnvs>, Arc<dyn ObjectStore>) = (store.clone(), store);
    let opts = EnvOptions { remote: Some(remote), ..Default::default() };
    let mut envs = Environments::new(Codebase::new(s.clone()), Keyring::new(tmp().join("keys"), s).unwrap(), opts);
    envs.cb.init().await.unwrap();
    envs.cb.edit("main", &EditRequest { source: Some(APP.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    assert_eq!(envs.create("prod", Some(routes()), None, None, "agent:a").await.unwrap().signer, "agent:a");
    let ns = envs.cb.ns_hash_of("main").await.unwrap();
    assert_eq!(envs.promote("prod", &ns, "human:morgan", PromoteOptions::default()).await.unwrap().record.signer, "human:morgan");
    let log = |who: &'static str, grants: &[&str]| (who, Some(grants.iter().map(|g| g.to_string()).collect::<Vec<_>>()));
    for ((says, grants), signer) in
        [(log("agent:a", &["Log"]), "agent:a"), (log("human:ada", &[]), "human:morgan"), (log("runtime:x", &["Log"]), "human:morgan")]
    {
        assert_eq!(envs.configure("prod", None, grants, None, says, None).await.unwrap().signer, signer, "{says}");
    }
    svc.close().await;
}

/// A store that counts reads.
struct Counted {
    inner: MemoryStore,
    gets: AtomicUsize,
    lists: AtomicUsize,
}

#[async_trait::async_trait]
impl ObjectStore for Counted {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        self.gets.fetch_add(1, Ordering::SeqCst);
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.inner.put_if_match(k, b, e).await
    }
    async fn put_bytes_if_absent(&self, k: &str, b: &[u8]) -> shadow_store::Result<bool> {
        self.inner.put_bytes_if_absent(k, b).await
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.lists.fetch_add(1, Ordering::SeqCst);
        self.inner.list(p).await
    }
    async fn delete(&self, k: &str) -> shadow_store::Result<bool> {
        self.inner.delete(k).await
    }
}

/// A bucket whose writes land but whose answers get lost while `lose` is set, like a request that
/// timed out after the bucket took it.
#[derive(Default)]
struct Lossy {
    inner: MemoryStore,
    lose: AtomicBool,
    /// Never answer at all.
    silent: AtomicBool,
    /// Say that the condition of the next compare-and-swap failed: after it landed (true), or
    /// without trying.
    refuse: Mutex<Option<bool>>,
    /// Another hub's lease that gets in just before the next write of the lease.
    first: Mutex<Option<String>>,
}

impl Lossy {
    fn answer<T>(&self, r: shadow_store::Result<T>) -> shadow_store::Result<T> {
        let r = r?;
        if self.lose.load(Ordering::SeqCst) { Err(StoreError::Store("request timed out".into())) } else { Ok(r) }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Lossy {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.answer(self.inner.put_if_absent(k, b).await)
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        let refuse = self.refuse.lock().unwrap().take();
        if refuse == Some(false) {
            return Ok(None);
        }
        let first = self.first.lock().unwrap().take();
        if let Some(lease) = first {
            self.inner.put_if_match(k, &lease, e).await?;
        }
        let r = self.answer(self.inner.put_if_match(k, b, e).await);
        if self.silent.load(Ordering::SeqCst) {
            std::future::pending::<()>().await;
        }
        if refuse.is_some() { Ok(None) } else { r }
    }
    async fn put_bytes_if_absent(&self, k: &str, b: &[u8]) -> shadow_store::Result<bool> {
        self.answer(self.inner.put_bytes_if_absent(k, b).await)
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(p).await
    }
    async fn delete(&self, k: &str) -> shadow_store::Result<bool> {
        self.answer(self.inner.delete(k).await)
    }
}

#[tokio::test]
async fn the_hubs_memory_forgets_a_write_whose_answer_was_lost() {
    let bucket = Arc::new(Lossy::default());
    let a = CoherentStore::new(bucket.clone(), CoherentOptions::default());
    assert!(a.start().await);
    let t1 = a.put_if_match("tables/t/k", "1", None).await.unwrap().unwrap();
    assert!(a.put_if_absent("tables/t/gone", "x").await.unwrap());
    assert_eq!(a.get("tables/t/k").await.unwrap().unwrap().body, "1");
    bucket.lose.store(true, Ordering::SeqCst);
    assert!(a.put_if_match("tables/t/k", "2", Some(&t1)).await.is_err());
    assert!(a.put_if_absent("tables/t/new", "n").await.is_err());
    assert!(a.delete("tables/t/gone").await.is_err());
    bucket.lose.store(false, Ordering::SeqCst);
    // Each write landed, so memory must not answer with what it knew before.
    assert_eq!(a.get("tables/t/k").await.unwrap().unwrap().body, "2");
    assert_eq!(a.get("tables/t/new").await.unwrap().unwrap().body, "n");
    assert_eq!(a.get("tables/t/gone").await.unwrap(), None);
    // A compare-and-swap against the old tag is refused, as the bucket would.
    assert_eq!(a.put_if_match("tables/t/k", "3", Some(&t1)).await.unwrap(), None);
    // Nor when whoever writes gave up waiting for the answer.
    let t2 = a.get("tables/t/k").await.unwrap().unwrap().etag;
    assert_eq!(a.get("tables/t/later").await.unwrap(), None);
    bucket.silent.store(true, Ordering::SeqCst);
    let moment = std::time::Duration::from_millis(20);
    assert!(tokio::time::timeout(moment, a.put_if_match("tables/t/k", "4", Some(&t2))).await.is_err());
    assert!(tokio::time::timeout(moment, a.put_many(&[("tables/t/later".into(), "l".into())])).await.is_err());
    bucket.silent.store(false, Ordering::SeqCst);
    assert_eq!(a.get("tables/t/k").await.unwrap().unwrap().body, "4");
    assert_eq!(a.get("tables/t/later").await.unwrap().unwrap().body, "l");
    a.stop().await;
}

/// A bucket whose writes, once `held` is set, wait until they may land, and again until they are
/// answered.
#[derive(Default)]
struct Staged {
    inner: MemoryStore,
    held: AtomicBool,
    put: Stage,
    delete: Stage,
}

struct Stage {
    waiting: AtomicUsize,
    land: tokio::sync::Semaphore,
    answer: tokio::sync::Semaphore,
}

impl Default for Stage {
    fn default() -> Self {
        Stage { waiting: AtomicUsize::new(0), land: tokio::sync::Semaphore::new(0), answer: tokio::sync::Semaphore::new(0) }
    }
}

impl Stage {
    async fn run<T>(&self, held: bool, write: impl Future<Output = T>) -> T {
        if !held {
            return write.await;
        }
        self.waiting.fetch_add(1, Ordering::SeqCst);
        self.land.acquire().await.unwrap().forget();
        let r = write.await;
        self.waiting.fetch_add(1, Ordering::SeqCst);
        self.answer.acquire().await.unwrap().forget();
        r
    }
    /// Until a write has come to its first wait (1), or its second (2).
    async fn at(&self, n: usize) {
        while self.waiting.load(Ordering::SeqCst) < n {
            tokio::task::yield_now().await;
        }
    }
}

#[async_trait::async_trait]
impl ObjectStore for Staged {
    async fn get(&self, k: &str) -> shadow_store::Result<Option<shadow_core::StoredObject>> {
        self.inner.get(k).await
    }
    async fn put_if_absent(&self, k: &str, b: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(k, b).await
    }
    async fn put_if_match(&self, k: &str, b: &str, e: Option<&str>) -> shadow_store::Result<Option<String>> {
        self.put.run(self.held.load(Ordering::SeqCst), self.inner.put_if_match(k, b, e)).await
    }
    async fn list(&self, p: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(p).await
    }
    async fn delete(&self, k: &str) -> shadow_store::Result<bool> {
        self.delete.run(self.held.load(Ordering::SeqCst), self.inner.delete(k)).await
    }
}

/// What a key holds while it is written is not what it holds after that.
#[tokio::test]
async fn the_hubs_memory_never_keeps_a_value_from_before_a_write() {
    let key = "tables/t/k";
    let bucket = Arc::new(Staged::default());
    let a = CoherentStore::new(bucket.clone(), CoherentOptions::default());
    assert!(a.start().await);
    let tag = a.put_if_match(key, "1", None).await.unwrap().unwrap();
    bucket.held.store(true, Ordering::SeqCst);
    // Read after a write started and before it lands. Then nobody waits for its answer.
    let write = tokio::spawn({
        let (a, tag) = (a.clone(), tag.clone());
        async move { a.put_if_match(key, "2", Some(&tag)).await }
    });
    bucket.put.at(1).await;
    assert_eq!(a.get(key).await.unwrap().unwrap().body, "1");
    bucket.put.land.add_permits(1);
    bucket.put.at(2).await;
    write.abort();
    assert!(write.await.unwrap_err().is_cancelled());
    assert_eq!(a.get(key).await.unwrap().unwrap().body, "2");
    bucket.held.store(false, Ordering::SeqCst);
    a.stop().await;

    // A delete lands, then a create, and the answers come the other way around.
    let bucket = Arc::new(Staged::default());
    let a = CoherentStore::new(bucket.clone(), CoherentOptions::default());
    assert!(a.start().await);
    assert!(a.put_if_absent(key, "1").await.unwrap());
    bucket.held.store(true, Ordering::SeqCst);
    let delete = tokio::spawn({
        let a = a.clone();
        async move { a.delete(key).await }
    });
    bucket.delete.at(1).await;
    let create = tokio::spawn({
        let a = a.clone();
        async move { a.put_if_absent(key, "2").await }
    });
    bucket.put.at(1).await;
    bucket.delete.land.add_permits(1);
    bucket.delete.at(2).await;
    bucket.put.land.add_permits(1);
    bucket.put.at(2).await;
    bucket.put.answer.add_permits(1);
    assert!(create.await.unwrap().unwrap());
    assert_eq!(a.get(key).await.unwrap().unwrap().body, "2");
    bucket.delete.answer.add_permits(1);
    assert!(delete.await.unwrap().unwrap());
    assert_eq!(a.get(key).await.unwrap().unwrap().body, "2");
    assert_eq!(a.list("tables/t/").await.unwrap(), vec![key]);
    bucket.held.store(false, Ordering::SeqCst);
    a.stop().await;
}

fn clock(n: &Arc<AtomicI64>) -> Arc<dyn Fn() -> i64 + Send + Sync> {
    let n = n.clone();
    Arc::new(move || n.load(Ordering::SeqCst))
}

/// A bucket can refuse to renew the lease though nobody else has it, and take a lease without
/// saying so. The hub looks who has it before it gives it up, with all that it remembers.
#[tokio::test]
async fn the_lease_is_lost_only_to_another_hub() {
    let now = Arc::new(AtomicI64::new(1_000_000));
    let bucket = Arc::new(Lossy::default());
    let logged = Arc::new(Mutex::new(vec![]));
    let l2 = logged.clone();
    let log = Log::new(move |line| l2.lock().unwrap().push(line.said()));
    let a = CoherentStore::new(bucket.clone(), CoherentOptions { now: Some(clock(&now)), log: Some(log), ..Default::default() });
    assert!(a.claim().await);
    let mut tag = a.put_if_match("refs/env/prod", "0", None).await.unwrap().unwrap();
    for (i, refused) in [Some(true), Some(false), None, Some(true), Some(true), Some(false), Some(false), None, None].into_iter().enumerate() {
        now.fetch_add(4_000, Ordering::SeqCst);
        *bucket.refuse.lock().unwrap() = refused;
        // None: the lease lands, and the answer gets lost.
        bucket.lose.store(refused.is_none(), Ordering::SeqCst);
        assert!(a.claim().await, "{i}");
        bucket.lose.store(false, Ordering::SeqCst);
        tag = a.put_if_match("refs/env/prod", &i.to_string(), Some(&tag)).await.unwrap().unwrap();
    }
    // It renewed it all the while: two in a row that failed are not enough to lose it.
    assert!(logged.lock().unwrap().iter().all(|m| !m.contains("gave up")), "{logged:?}");
    // The bucket refuses it for longer than the lease runs: it doesn't write on what it can't renew.
    for _ in 0..3 {
        now.fetch_add(5_000, Ordering::SeqCst);
        *bucket.refuse.lock().unwrap() = Some(false);
        a.claim().await;
    }
    assert!(!a.leader());
    assert!(msg(a.put_if_absent("refs/env/dev", "1").await).contains("standing by"));
    assert!(a.claim().await, "the bucket takes it again");
    // Another hub got it, between this one's look at it and its write.
    let theirs = json!({ "holder": "other", "until": now.load(Ordering::SeqCst) + 15_000 }).to_string();
    *bucket.first.lock().unwrap() = Some(theirs.clone());
    assert!(!a.claim().await);
    assert!(!a.leader());
    assert_eq!(bucket.get(LEASE_KEY).await.unwrap().unwrap().body, theirs);
    assert_eq!(logged.lock().unwrap().last().unwrap(), "gave up the bucket lease: lost the race for the lease");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hubs_memory_and_its_lease() {
    let now = Arc::new(AtomicI64::new(1_000_000));
    let bucket = Arc::new(Counted { inner: MemoryStore::new(), gets: AtomicUsize::new(0), lists: AtomicUsize::new(0) });
    let a = CoherentStore::new(bucket.clone(), CoherentOptions { now: Some(clock(&now)), ..Default::default() });
    let b = CoherentStore::new(bucket.clone(), CoherentOptions { now: Some(clock(&now)), ..Default::default() });
    assert!(a.start().await);
    assert!(!b.start().await);
    assert!(a.put_if_absent("data/prod/kv/x", "1").await.unwrap());
    a.get("data/prod/kv/x").await.unwrap();
    let before = bucket.gets.load(Ordering::SeqCst);
    let o = a.get("data/prod/kv/x").await.unwrap().unwrap();
    assert_eq!(o.body, "1");
    assert!(a.get("data/prod/kv/missing").await.unwrap().is_none());
    assert!(a.get("data/prod/kv/missing").await.unwrap().is_none());
    assert_eq!(bucket.gets.load(Ordering::SeqCst), before + 1, "only the first read of a missing key reached the bucket");
    // A compare-and-swap with a stale tag fails from memory; a good one lands and is remembered.
    assert!(a.put_if_match("data/prod/kv/x", "2", Some("stale")).await.unwrap().is_none());
    assert!(a.put_if_match("data/prod/kv/x", "2", Some(&o.etag)).await.unwrap().is_some());
    assert_eq!(a.get("data/prod/kv/x").await.unwrap().unwrap().body, "2");
    assert_eq!(bucket.gets.load(Ordering::SeqCst), before + 1);
    // The standby serves reads from the bucket, and refuses writes.
    assert_eq!(b.get("data/prod/kv/x").await.unwrap().unwrap().body, "2");
    assert!(msg(b.put_if_absent("data/prod/kv/y", "1").await).contains("standing by"));
    // Nobody writes the lease through the store.
    assert!(msg(a.put_if_match(LEASE_KEY, "{}", None).await).contains("lease"));
    // The holder stops and gives the lease up: the standby takes over at once.
    a.stop().await;
    assert!(b.claim().await);
    assert!(b.put_if_absent("data/prod/kv/y", "1").await.unwrap());
    // A holder that dies: its lease runs out, and the next one takes over.
    let c = CoherentStore::new(bucket.clone(), CoherentOptions { now: Some(clock(&now)), ..Default::default() });
    assert!(!c.claim().await);
    now.fetch_add(60_000, Ordering::SeqCst);
    assert!(c.claim().await);
    // b notices on its next renewal and forgets what it knew.
    assert!(!b.claim().await);
    assert!(!b.leader());
    c.stop().await;
    b.stop().await;
}

/// A hub without the bucket's lease refuses writes, and says when to try again.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_is_told_to_wait_for_the_lease() {
    let bucket = Arc::new(MemoryStore::new());
    assert!(bucket.put_if_absent(LEASE_KEY, &json!({ "holder": "other", "until": i64::MAX / 4 }).to_string()).await.unwrap());
    let dir = tmp();
    let svc = start(bucket, dir.clone()).await;
    let token = add_token(&dir, "agent:a", &["write".into()], None).unwrap();
    let r = reqwest::Client::new().put(format!("{}/v1/o/refs/ns/main", svc.url)).bearer_auth(token).header("if-none-match", "*").body("{}");
    let r = r.send().await.unwrap();
    assert_eq!((r.status().as_u16(), r.headers().get("retry-after").and_then(|v| v.to_str().ok())), (503, Some("1")));
    svc.close().await;
}

/// Lists are remembered while the lease holds, until a key under the prefix is written or deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_hubs_memory_keeps_lists() {
    let bucket = Arc::new(Counted { inner: MemoryStore::new(), gets: AtomicUsize::new(0), lists: AtomicUsize::new(0) });
    let a = CoherentStore::new(bucket.clone(), CoherentOptions::default());
    let b = CoherentStore::new(bucket.clone(), CoherentOptions::default());
    assert!(a.start().await);
    assert!(!b.start().await);
    assert!(a.put_if_absent("refs/env/dev", "1").await.unwrap());
    let lists = || bucket.lists.load(Ordering::SeqCst);
    assert_eq!(a.list("refs/env/").await.unwrap(), vec!["refs/env/dev"]);
    assert_eq!(a.list("refs/env/").await.unwrap(), vec!["refs/env/dev"]);
    assert_eq!(lists(), 1, "the second list came from memory");
    // A write elsewhere leaves the list; one under the prefix (or a delete) drops it.
    assert!(a.put_if_absent("refs/ns/main", "1").await.unwrap());
    a.list("refs/env/").await.unwrap();
    assert_eq!(lists(), 1);
    assert!(a.put_if_absent("refs/env/prod", "1").await.unwrap());
    assert_eq!(a.list("refs/env/").await.unwrap(), vec!["refs/env/dev", "refs/env/prod"]);
    assert_eq!(lists(), 2);
    assert!(a.delete("refs/env/dev").await.unwrap());
    assert_eq!(a.list("refs/env/").await.unwrap(), vec!["refs/env/prod"]);
    assert_eq!(a.list("refs/").await.unwrap(), vec!["refs/env/prod", "refs/ns/main"]);
    assert_eq!(lists(), 4);
    a.list("refs/").await.unwrap();
    assert!(a.put_bytes_if_absent("refs/x", b"1").await.unwrap());
    a.list("refs/").await.unwrap();
    assert_eq!(lists(), 5, "a bytes write drops the list too");
    // A list that may hold the lease is never remembered; a standby always asks the bucket.
    a.list("hub/").await.unwrap();
    a.list("hub/").await.unwrap();
    assert_eq!(lists(), 7);
    b.list("refs/env/").await.unwrap();
    b.list("refs/env/").await.unwrap();
    assert_eq!(lists(), 9);
    // Losing the lease forgets every list.
    a.stop().await;
    assert!(b.claim().await);
    assert!(b.put_if_absent("refs/env/qa", "1").await.unwrap());
    assert!(a.list("refs/env/").await.unwrap().contains(&"refs/env/qa".to_string()));
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn servers_behind_a_hub_hear_about_a_promote_and_events_at_once() {
    let mut w = world(Arc::new(MemoryStore::new()), tmp()).await;
    promote(&mut w, "prod", APP).await.unwrap();
    let rt = client(&w.svc, add_token(&w.dir, "runtime:a", &["runtime".into()], None).unwrap());
    let rt_envs = envs_on(rt.clone(), EnvOptions::default());
    // The timer would take a minute: only the push can explain a quick switch.
    let opts = ServeOptions { host: "127.0.0.1".into(), port: 0, pointer_ms: 60_000, watch: Some(rt.clone()), ..Default::default() };
    let srv = serve(Codebase::new(rt.clone()), rt_envs, "prod", opts, Log::none()).await.unwrap();
    let url = format!("http://{}/", srv.addr);
    assert_eq!(reqwest::get(&url).await.unwrap().text().await.unwrap(), "one");
    tokio::time::sleep(Duration::from_millis(200)).await; // the watch stream connects
    promote(&mut w, "prod", APP2).await.unwrap();
    // No request in between (a request would start a read of its own): the first one after is already new.
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(reqwest::get(&url).await.unwrap().text().await.unwrap(), "two");
    srv.stop().await;
    // Event topics too: a write to one reaches a watcher, and other keys don't.
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let tx = Mutex::new(Some(tx));
    let s2 = seen.clone();
    let watching = rt.watch(
        "prod",
        move |k| s2.lock().unwrap().push(k.to_string()),
        move || {
            if let Some(t) = tx.lock().unwrap().take() {
                let _ = t.send(());
            }
        },
    );
    rx.await.unwrap();
    w.store.put_if_absent("data/prod/kv/other", "1").await.unwrap();
    w.store.put_if_absent("data/prod/events/news/1", &json!({ "data": "hi" }).to_string()).await.unwrap();
    for _ in 0..100 {
        if !seen.lock().unwrap().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    watching.abort();
    assert_eq!(*seen.lock().unwrap(), vec!["data/prod/events/news/1".to_string()]);
    // A token for dev can't watch prod.
    let dev = add_token(&w.dir, "agent:d", &["read".into()], Some(vec!["dev".into()])).unwrap();
    let r = reqwest::Client::new().get(format!("{}/v1/watch?env=prod", w.svc.url)).bearer_auth(dev).send().await.unwrap();
    assert_eq!(r.status().as_u16(), 403);
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn gc_runs_on_the_hub_and_clients_cant_delete() {
    let mut w = world(Arc::new(MemoryStore::new()), tmp()).await;
    promote(&mut w, "prod", APP).await.unwrap();
    // Old event entries in prod: the job removes them; a client's DELETE is refused.
    let hub = shadow_server::events::EventHub::new(w.store.clone(), "prod", 60_000, 1_000);
    for i in 1..=4 {
        hub.publish("news", &format!("m{i}")).await.unwrap();
    }
    let dir = shadow_server::events::topic_dir("prod", "news").unwrap();
    for i in 1..=3 {
        let o = w.store.get(&format!("{dir}{i}")).await.unwrap().unwrap();
        let mut v: Value = serde_json::from_str(&o.body).unwrap();
        v["time"] = json!(v["time"].as_i64().unwrap() - 30 * 24 * 3_600_000);
        w.store.put_if_match(&format!("{dir}{i}"), &v.to_string(), Some(&o.etag)).await.unwrap();
    }
    assert!(msg(w.store.delete(&format!("{dir}1")).await).contains("clients can't delete"));
    let dry = w.store.env_call("prod", "gc", &json!({ "dryRun": true, "eventsOlderThanMs": 24 * 3_600_000 })).await.unwrap();
    assert_eq!(dry["dryRun"], json!(true));
    assert!(w.bucket.get(&format!("{dir}1")).await.unwrap().is_some());
    let r = w.store.env_call("prod", "gc", &json!({ "eventsOlderThanMs": 24 * 3_600_000 })).await.unwrap();
    assert_eq!(r["env"], json!("prod"));
    assert_eq!(r["topics"][0]["removed"], json!(3), "{r}");
    assert!(w.bucket.get(&format!("{dir}1")).await.unwrap().is_none());
    // Migrate is gone: tables live in a SQL database, not in the store.
    let e = refusal(w.store.env_call("prod", "migrate", &json!({ "dryRun": true })).await);
    assert!(!e.is_empty());
    // A token for dev can't run prod's upkeep.
    let dev = client(&w.svc, add_token(&w.dir, "agent:d", &["write".into()], Some(vec!["dev".into()])).unwrap());
    let e = refusal(dev.env_call("prod", "gc", &json!({})).await);
    assert!(e.contains("not for prod"), "{e}");
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_bucket_per_environment() {
    let shared = Arc::new(MemoryStore::new());
    let prod_bucket = Arc::new(MemoryStore::new());
    let dev_bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let svc = serve_store(ServeStoreOptions {
        dir: dir.clone(),
        port: 0,
        objects: Some(shared.clone()),
        env_objects: vec![("prod".into(), prod_bucket.clone()), ("dev".into(), dev_bucket.clone())],
        log: Some(Log::none()),
        ..Default::default()
    })
    .await
    .unwrap();
    let store = client(&svc, add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let mut envs = envs_on(store.clone(), asking(&store));
    let _ = envs.cb.init().await;
    let mut w = World { svc, dir, bucket: shared.clone(), store: store.clone(), envs };
    promote(&mut w, "prod", APP).await.unwrap();
    promote(&mut w, "dev", APP2).await.unwrap();
    store.put_if_absent("data/prod/kv/a", "1").await.unwrap();
    store.put_if_absent("data/dev/kv/b", "2").await.unwrap();
    // Each environment's pointer and data sit in its own bucket; code sits in the shared one.
    assert!(prod_bucket.get("refs/env/prod").await.unwrap().is_some());
    assert!(prod_bucket.get("data/prod/kv/a").await.unwrap().is_some());
    assert!(prod_bucket.get("refs/env/dev").await.unwrap().is_none());
    assert!(prod_bucket.get("data/dev/kv/b").await.unwrap().is_none());
    assert!(dev_bucket.get("refs/env/dev").await.unwrap().is_some());
    assert!(shared.get("refs/env/prod").await.unwrap().is_none());
    assert!(!shared.list("defs/").await.unwrap().is_empty());
    assert!(prod_bucket.list("defs/").await.unwrap().is_empty());
    // Listing across environments merges the buckets.
    assert_eq!(store.list("refs/env/").await.unwrap(), vec!["refs/env/dev".to_string(), "refs/env/prod".to_string()]);
    // Both still serve and verify through the hub.
    assert!(w.envs.get("prod").await.unwrap().unwrap().0.ns.is_some());
    assert!(w.envs.get("dev").await.unwrap().unwrap().0.hub.is_some());
    w.svc.close().await;
}

#[tokio::test]
async fn routed_store_sends_shared_keys_to_the_code_bucket() {
    let shared = Arc::new(MemoryStore::new());
    let prod = Arc::new(MemoryStore::new());
    let by_env: HashMap<String, Arc<dyn ObjectStore>> = [("prod".to_string(), prod.clone() as Arc<dyn ObjectStore>)].into_iter().collect();
    let r = RoutedStore { shared: shared.clone(), by_env };
    r.put_if_absent("defs/x", "d").await.unwrap();
    r.put_if_absent("data/prod/kv/1", "p").await.unwrap();
    r.put_if_absent("data/qa/kv/1", "q").await.unwrap(); // no bucket of its own: the shared one
    assert!(shared.get("defs/x").await.unwrap().is_some());
    assert!(prod.get("data/prod/kv/1").await.unwrap().is_some());
    assert!(shared.get("data/qa/kv/1").await.unwrap().is_some());
    assert_eq!(r.list("data/").await.unwrap(), vec!["data/prod/kv/1".to_string(), "data/qa/kv/1".to_string()]);
    assert_eq!(r.list("data/prod/").await.unwrap(), vec!["data/prod/kv/1".to_string()]);
    let base: HashMap<String, String> =
        [("AWS_ACCESS_KEY_ID", "shared"), ("SHADOW_BUCKET_PROD_EU_ACCESS_KEY_ID", "p"), ("SHADOW_BUCKET_PROD_EU_SECRET_ACCESS_KEY", "s")]
            .into_iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect();
    let (e, own) = bucket_env_for("prod-eu", &base);
    assert!(own);
    assert_eq!(e["AWS_ACCESS_KEY_ID"], "p");
    let only: HashMap<String, String> = [("AWS_ACCESS_KEY_ID".to_string(), "shared".to_string())].into_iter().collect();
    assert!(!bucket_env_for("dev", &only).1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn deleting_an_environment_takes_an_admin_and_an_old_record_cant_come_back() {
    let bucket = Arc::new(MemoryStore::new());
    let dir = tmp();
    let mut w = world(bucket.clone(), dir.clone()).await;
    promote(&mut w, "prod", APP).await.unwrap();
    w.envs.create("dev", Some(routes()), None, None, "agent:a").await.unwrap();
    let old = bucket.get("refs/env/prod").await.unwrap().unwrap().body;

    // A write token can't, through the call or the store API.
    let e = refusal(w.store.env_call("dev", "delete", &json!({})).await);
    assert!(e.contains("needs an admin token"), "{e}");
    assert!(msg(w.store.delete("refs/env/dev").await).contains("clients can't delete"));
    assert!(smsg(w.envs.remove("dev", "agent:a", false).await).contains("needs an admin token"));

    // An admin token can: an empty environment at once, one that serves code with force.
    let admin_store = client(&w.svc, add_token(&w.dir, "agent:ops", &["admin".into()], None).unwrap());
    let mut admin = envs_on(admin_store.clone(), asking(&admin_store));
    let gone = admin.remove("dev", "agent:ops", false).await.unwrap();
    assert_eq!(gone.env, "dev");
    assert!(bucket.get("refs/env/dev").await.unwrap().is_none());
    let e = smsg(admin.remove("prod", "agent:ops", false).await);
    assert!(e.contains("prod serves") && e.contains("--force"), "{e}");
    let gone = admin.remove("prod", "agent:ops", true).await.unwrap();
    assert!(gone.ns.is_some());
    assert!(admin.list().await.unwrap().is_empty());
    assert!(smsg(admin.remove("prod", "agent:ops", true).await).contains("no environment prod"));

    // The hub restarts; meanwhile someone puts the old record back into the bucket. The hub
    // remembers the deleted environment's last record and refuses it as a replay.
    w.svc.close().await;
    bucket.put_if_absent("refs/env/prod", &old).await.unwrap();
    let w = world(bucket.clone(), dir).await;
    assert!(msg(w.store.get("refs/env/prod").await).contains("replayed record"));
    bucket.delete("refs/env/prod").await.unwrap();
    w.svc.close().await;
    let mut w = world(bucket.clone(), w.dir.clone()).await;

    // The name can be used again, from seq 0, and served as before.
    let rec = promote(&mut w, "prod", APP2).await.unwrap();
    assert_eq!(rec.seq, 1);
    assert_eq!(rec_of(&raw(w.store.as_ref(), "refs/env/prod").await).seq, 1);
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn docs_save_through_the_hub_and_forged_docs_are_refused() {
    let mut w = world(Arc::new(MemoryStore::new()), tmp()).await;
    let src = "/// Says hello.\nfn hello(): Text { \"one\" }";
    let r =
        w.envs.cb.edit("main", &EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
    assert_eq!(r.docs, ["hello"]);
    // A doc fix moves only the doc pointer, through the same guard.
    let r = w
        .envs
        .cb
        .edit(
            "main",
            &EditRequest {
                source: Some("/// Says hello to you.\nfn hello(): Text { \"one\" }".into()),
                author: "agent:a".into(),
                intent: "x".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(r.patch.is_none() && r.docs == ["hello"]);
    let map = w.envs.cb.doc_map("main").await.unwrap();
    let h = &map.names["hello"].doc;
    assert!(w.bucket.get(&format!("docs/{h}")).await.unwrap().is_some());
    // Doc objects are content-addressed: one that does not hash to its key is refused.
    let forged = w.store.put_if_absent(&format!("docs/sh2_{}", "0".repeat(64)), r#"{"v":1,"md":"<script>"}"#).await;
    assert!(forged.is_err(), "{forged:?}");
}

async fn start_in_folder(dir: &Path) -> Served {
    serve_store(ServeStoreOptions { dir: dir.into(), log: Some(Log::none()), ..Default::default() }).await.unwrap()
}

/// Who may read what goes by the key, so an object has one, also in a folder, where many paths lead
/// to a file. And none leads out.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_object_has_one_key() {
    let dir = tmp();
    let svc = start_in_folder(&dir).await;
    let token = |who: &str, envs: Option<Vec<String>>| add_token(&dir, who, &["write".into()], envs).unwrap();
    let (all, dev) = (token("agent:a", None), token("agent:dev", Some(vec!["dev".into()])));
    let store = client(&svc, all.clone());
    let mut envs = envs_on(store.clone(), asking(&store));
    envs.cb.init().await.unwrap();
    for env in ["dev", "prod"] {
        envs.create(env, Some(routes()), None, None, "agent:a").await.unwrap();
    }
    std::fs::write(dir.join("beside"), "not the store's").unwrap();
    let ask = async |token: &str, what: &str, key: &str| {
        let url = format!("{}{what}{}", svc.url, shadow_store::encode_component(key));
        let r = common::client().get(url).bearer_auth(token).send().await.unwrap();
        (r.status().as_u16(), r.text().await.unwrap())
    };
    assert_eq!((ask(&all, "/v1/o/", "refs/env/prod").await.0, ask(&dev, "/v1/o/", "refs/env/dev").await.0), (200, 200));

    let there = dir.to_str().unwrap();
    let keys = ["refs//env/prod", "refs/./env/prod", "refs/env/prod/", "refs/ns/../env/prod", "Refs/env/prod", "refs/Env/prod", "comments/Env/prod/1/x"];
    let paths = [format!("{there}/beside"), format!("/{there}/beside"), "../beside".into(), "refs/../../beside".into(), r"refs\env\prod".into()];
    for key in keys.map(String::from).iter().chain(&paths) {
        let (status, said) = ask(&all, "/v1/o/", key).await;
        assert!(status == 403 && said.contains("bad key"), "{key}: {status} {said}");
        assert_eq!(ask(&dev, "/v1/o/", key).await.0, 403, "{key}");
    }
    for prefix in [format!("{there}/"), format!("/{there}/"), "../".into(), "refs//env/".into(), "Refs/env/".into()] {
        let (status, said) = ask(&dev, "/v1/list?prefix=", &prefix).await;
        assert!(status == 403 && said.contains("bad key"), "{prefix}: {status} {said}");
    }
    assert_eq!(ask(&dev, "/v1/list?prefix=", "refs/env/").await, (200, r#"["refs/env/dev"]"#.into()));
    svc.close().await;
}

/// The rule of a branch holds under every name that a folder takes for the branch's.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_branch_has_no_name_without_its_rule() {
    let dir = tmp();
    let own = DirStore::open(dir.join("objects")).unwrap();
    own.put_if_absent("trust/000000", &root(&ada())).await.unwrap();
    let op = json!({ "op": "branch", "branch": "main", "rule": BranchRule::default() });
    let entry = Trust::load(&own, None).await.unwrap().unwrap().next(op.as_object().unwrap().clone(), "human:ada");
    let signed = json!({ "entry": entry, "sigs": [sign(&ada(), &entry)] }).to_string();
    own.put_if_absent("trust/000001", &signed).await.unwrap();

    let svc = start_in_folder(&dir).await;
    let agent = client(&svc, add_token(&dir, "agent:a", &["write".into()], None).unwrap());
    let ptr = json!({ "ns": format!("sh2_{}", "0".repeat(64)), "seq": 0 }).to_string();
    for (branch, why) in [
        ("main", "only through an approved request"),
        ("Main", "only through an approved request"),
        ("main.lock", "a branch can't be called `main.lock`"),
        ("main.lock/x", "a branch can't be called `main.lock/x`"),
        ("MA~1", "a branch can't be called `MA~1`"),
        ("/main", "bad key"),
        ("x/", "bad key"),
    ] {
        for key in [format!("refs/ns/{branch}"), format!("refs/docs/{branch}")] {
            assert!(msg(agent.put_many(&[(key.clone(), ptr.clone())]).await).contains(why), "{key}");
        }
    }
    assert!(agent.put_if_absent("refs/ns/agent/claude@laptop", &ptr).await.unwrap());
    assert_eq!(own.list("refs/").await.unwrap(), ["refs/ns/agent/claude@laptop"]);
    svc.close().await;
}
