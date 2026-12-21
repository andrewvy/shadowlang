//! The generic runtime pieces open and write exactly what this crate's store service does, so a
//! store service written in Shadowlang on them reads today's buckets unchanged:
//!
//! - a project's sealed files (`c/projects/<id>/files`, `{"sealed": ..}` under the context
//!   `shadowlang-control\nprojects/<id>/files`) open with `Seal.open`, and files sealed with
//!   `Seal.seal` are what the store service starts from;
//! - the Hub key inside them gives, through `Signing.publicKey`, the key the store publishes;
//! - an own bucket's key (`shadowlang-own-bucket\n<id>\n<canonical address>`) opens both ways.
//!
//! When this crate goes, the fixtures in shadow-server's tests (web_store_fixtures.rs) keep
//! pinning the same formats.

use serde_json::{Value, json};
use shadow_codestore::ownbucket::{BucketKey, canonical_bucket, open_key, seal_key};
use shadow_codestore::tenancy::{HubOptions, StoreCaller, StoreHost, StoreProject};
use shadow_runtime::seal::{open_with, seal_with};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

const MASTER: [u8; 32] = [0x42; 32];
const ID: &str = "0123456789abcdef0123456789abcdef";
const ID2: &str = "fedcba9876543210fedcba9876543210";

fn platform(name: &str, args: &[shadow_runtime::Value]) -> shadow_runtime::Value {
    shadow_deploy::platform::install();
    shadow_runtime::platform::get().unwrap().call(name, args).unwrap().unwrap()
}

fn ok_text(v: shadow_runtime::Value) -> String {
    match v {
        shadow_runtime::Value::Ctor(c) if &*c.c == "Ok" => c.a[0].as_str().unwrap().to_string(),
        _ => panic!("not Ok"),
    }
}

fn secret(s: &str) -> shadow_runtime::Value {
    shadow_runtime::Value::Secret(Arc::new(shadow_runtime::Value::text(s)))
}

async fn host(objects: Arc<dyn ObjectStore>, dir: &std::path::Path) -> StoreHost {
    let o = HubOptions {
        dir: dir.to_path_buf(),
        objects: Some(objects),
        master_key: Some(MASTER.to_vec()),
        public_url: Some("http://hub.test".into()),
        machine_id: Some("m1".into()),
        ..Default::default()
    };
    StoreHost::open(o).await.unwrap()
}

async fn info(h: &StoreHost, id: &str) -> Value {
    let p = StoreProject {
        id: id.into(),
        org: "acme".into(),
        name: "app".into(),
        plan: shadow_codestore::limits::Plan::of("free", 1200, 1 << 30, 20),
        members: vec!["ann".into()],
    };
    let caller = StoreCaller { principal: "human:ann".into(), scopes: vec!["read".into()], ..Default::default() };
    let req = hyper::Request::builder().method("GET").uri("/v1/info").body(http_body_util::Full::new(bytes::Bytes::new())).unwrap();
    let res = h.serve(req, Some(&p.store()), "/v1/info", Some(caller)).await;
    use http_body_util::BodyExt;
    let b = res.into_body().collect().await.unwrap().to_bytes();
    serde_json::from_slice(&b).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sealed_files_open_and_seal_as_the_store_service_does() {
    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let dir = tempfile::tempdir().unwrap();
    let h = host(bucket.clone(), dir.path()).await;
    let setup = h.create(&StoreProject { id: ID.into(), org: "acme".into(), name: "app".into(), ..Default::default() }.store()).await.unwrap();

    // Today's files, opened as Seal.open opens them.
    let key = format!("projects/{ID}/files");
    let stored: Value = serde_json::from_str(&bucket.get(&format!("c/{key}")).await.unwrap().unwrap().body).unwrap();
    let plain = open_with(&MASTER, format!("shadowlang-control\n{key}").as_bytes(), stored["sealed"].as_str().unwrap()).expect("opens");
    let files: Value = serde_json::from_slice(&plain).unwrap();
    assert_eq!(files["files"]["setup-token"], json!(setup));
    let pem = files["files"]["hub-key.pem"].as_str().unwrap();
    assert!(serde_json::from_str::<Value>(files["files"]["server.json"].as_str().unwrap()).unwrap()["linkSecret"].is_string());
    // Its Hub key, as Signing.publicKey gives it, is the Ed25519 half of the one the store service
    // publishes: a project made now has a hybrid key, its ML-DSA-65 seed in hub-key.mldsa65.
    let public = ok_text(platform("Signing.publicKey", &[secret(pem)]));
    assert!(files["files"]["hub-key.mldsa65"].is_string());
    let published = info(&h, ID).await["hubKey"].as_str().unwrap().to_string();
    let ed = public.strip_prefix("ed25519:").unwrap();
    assert!(published.starts_with(&format!("ed25519+mldsa65:{ed}.")), "{published}");

    // Files sealed by Seal.seal (a key made by Signing.newKey's code) are what the service starts from.
    let mine = shadow_deploy::keys::write_pem_key(&shadow_deploy::keys::generate_key()).unwrap();
    let mine_public = ok_text(platform("Signing.publicKey", &[secret(&mine)]));
    let key2 = format!("projects/{ID2}/files");
    let server = json!({ "v": 1, "trustRoot": null, "tokens": [], "linkSecret": "abc" }).to_string();
    let plain2 = json!({ "files": { "server.json": server, "hub-key.pem": mine, "setup-token": "tok" } }).to_string();
    let sealed = seal_with(&MASTER, [1; 12], format!("shadowlang-control\n{key2}").as_bytes(), plain2.as_bytes());
    assert!(bucket.put_if_absent(&format!("c/{key2}"), &json!({ "sealed": sealed }).to_string()).await.unwrap());
    // An Ed25519-only key (every project made before hybrid keys) stays as it is, with its hybrid
    // successor ready until the project's trust log names it (`shadow trust hub --next`).
    let i2 = info(&h, ID2).await;
    assert_eq!(i2["hubKey"], json!(mine_public));
    let ed2 = mine_public.strip_prefix("ed25519:").unwrap();
    assert!(i2["nextHubKey"].as_str().unwrap().starts_with(&format!("ed25519+mldsa65:{ed2}.")), "{i2}");
    h.close().await;
}

#[test]
fn own_bucket_keys_open_both_ways() {
    let address = "s3://Bucket.Example/some/prefix/";
    let canonical = canonical_bucket(address);
    let ctx = format!("shadowlang-own-bucket\n{ID}\n{canonical}");
    let key = BucketKey { access_key_id: "AKIA1234".into(), secret_access_key: "s3cr3t".into() };
    let theirs = seal_key(&MASTER, ID, address, &key).unwrap();
    let plain = open_with(&MASTER, ctx.as_bytes(), &theirs).expect("opens");
    assert_eq!(serde_json::from_slice::<BucketKey>(&plain).unwrap(), key);
    let mine = seal_with(&MASTER, [2; 12], ctx.as_bytes(), serde_json::to_string(&key).unwrap().as_bytes());
    assert_eq!(open_key(&MASTER, ID, address, &mine).unwrap(), key);
    // Another project's context doesn't open it.
    assert!(open_with(&MASTER, format!("shadowlang-own-bucket\n{ID2}\n{canonical}").as_bytes(), &theirs).is_none());
}
