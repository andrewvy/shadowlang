//! The store service's supporting modules on their own: prefixed stores, control state, limits
//! and own buckets (the parts that need no HTTP Hub), plus a check that values sealed by an
//! earlier version still open.

use crate::hub::Late;
use base64::Engine;
use serde_json::{Value, json};

use shadow_codestore::control::{Control, ControlOptions};
use shadow_codestore::limits::{Meter, Plan, UsageRecord};
use shadow_codestore::ownbucket::{BucketKey, buckets_overlap, canonical_bucket, check_bucket_address, load_master_key, open_key, open_own_bucket, seal_key};
use shadow_codestore::prefixed::{PrefixedStore, check_key};
use shadow_core::log::Log;
use shadow_store::{DirStore, MemoryStore, ObjectStore};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

fn tmp() -> PathBuf {
    tempfile::tempdir().unwrap().keep()
}

fn key7() -> ControlOptions {
    ControlOptions { master_key: Some(Arc::new(|| Ok(vec![7u8; 32]))), ..Default::default() }
}

// ---------- a software passkey ----------

fn assert_err<T: std::fmt::Debug>(r: Result<T, Box<shadow_core::error::ShadowError>>, code: &str, has: &str) {
    match r {
        Ok(v) => panic!("expected {code} error containing {has:?}, got {v:?}"),
        Err(e) => {
            assert_eq!(e.code, code, "{}", e.message());
            assert!(e.message().contains(has), "{:?} does not contain {has:?}", e.message());
        }
    }
}

// ---------- prefixed stores ----------

#[tokio::test]
async fn prefixed_stores_refuse_keys_that_could_climb_out_of_their_prefix() {
    for bad in ["../x", "a/../b", "a//b", "/a", "a/./b", ".", "..", "a\\b", "a\u{0}b", "a\nb"] {
        let e = check_key(bad, false).expect_err(bad);
        assert_eq!(e.code, "guard");
        assert!(e.message().contains("bad key"), "{bad}");
    }
    assert_eq!(check_key("a\u{0}b", false).unwrap_err().message(), r#"bad key "a\u0000b": control characters and backslashes are not allowed"#);
    assert_eq!(check_key("a//b", false).unwrap_err().message(), r#"bad key "a//b": empty, "." and ".." segments are not allowed"#);
    for ok in ["defs/abc", "data/prod/kv/k%2fx", "refs/env/prod"] {
        check_key(ok, false).unwrap();
    }
    check_key("", true).unwrap();
    check_key("data/", true).unwrap();
    assert!(check_key("../", true).is_err());
    assert!(check_key(&"a".repeat(1025), false).is_err());

    // On a directory store nothing gets out.
    let root = tmp();
    let fsb: Arc<dyn ObjectStore> = Arc::new(DirStore::open(&root).unwrap());
    let p = PrefixedStore::new(fsb.clone(), "p/one/");
    assert!(fsb.put_if_absent("p/two/secret", "theirs").await.unwrap());
    assert!(p.get("../two/secret").await.unwrap_err().to_string().contains("bad key"));
    assert!(p.list("../").await.unwrap_err().to_string().contains("bad key"));
    assert!(p.put_if_absent("mine", "x").await.unwrap());
    assert_eq!(p.list("").await.unwrap(), vec!["mine"]);
    assert_eq!(fsb.get("p/one/mine").await.unwrap().unwrap().body, "x");
    assert!(PrefixedStore::try_new(fsb.clone(), "").err().unwrap().message().contains("prefix"));
    assert!(PrefixedStore::try_new(fsb, "p/../").is_err());
}

// ---------- control state ----------

#[tokio::test]
async fn control_state_lives_in_the_dir_or_under_c_and_caches_until_the_epoch_moves() {
    let dir = tmp();
    let local = Control::open(&dir, None, ControlOptions::default()).unwrap();
    assert!(!local.shared);
    assert!(local.create("people.json", &json!({ "v": 1 }), false).await.unwrap());
    assert!(!local.create("people.json", &json!({ "v": 2 }), false).await.unwrap());
    assert!(dir.join("control").join("people.json").exists());

    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let a = Control::open(&dir, Some(bucket.clone()), ControlOptions { poll_ms: Some(30), ..Default::default() }).unwrap();
    let b = Control::open(&dir, Some(bucket.clone()), ControlOptions::default()).unwrap();
    assert!(a.shared);
    a.start().await;
    // A caches "not there"; B writes and bumps the epoch; A sees it within a poll.
    assert_eq!(a.read::<Value>("tokens/x").await.unwrap(), None);
    b.update::<Value, _>("tokens/x", |cur| Ok(Some(json!({ "n": cur.map(|c| c["n"].as_i64().unwrap()).unwrap_or(0) + 1 }))), true).await.unwrap();
    assert_eq!(bucket.get("c/tokens/x").await.unwrap().unwrap().body, r#"{"n":1}"#);
    assert_eq!(a.read::<Value>("tokens/x").await.unwrap(), None, "still cached");
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert_eq!(a.read::<Value>("tokens/x").await.unwrap(), Some(json!({ "n": 1 })));
    let epoch: Value = serde_json::from_str(&bucket.get("c/epoch").await.unwrap().unwrap().body).unwrap();
    assert_eq!(epoch["n"], 1);
    assert!(epoch["at"].as_i64().unwrap() > 1_700_000_000_000);
    // f leaving it: the current value comes back and nothing is written.
    assert_eq!(b.update::<Value, _>("tokens/x", |_| Ok(None), true).await.unwrap(), Some(json!({ "n": 1 })));
    // f refusing: the error comes back.
    assert_eq!(
        b.update::<Value, _>("tokens/x", |_| Err(Box::new(shadow_core::error::ShadowError::simple("guard", "no"))), true).await.unwrap_err().code,
        "guard"
    );
    b.remove("tokens/x", true).await.unwrap();
    assert_eq!(b.read::<Value>("tokens/x").await.unwrap(), None);
    assert_eq!(b.list("").await.unwrap(), vec!["epoch"]);
    a.stop();
}

/// What a machine remembers is as new as all that it did, and all that it saw others do.
#[tokio::test]
async fn control_state_remembers_nothing_that_was_changed_since() {
    let bucket = Arc::new(Late::default());
    let machine = || Control::new(bucket.clone(), true, ControlOptions::default());
    let (a, b) = (machine(), machine());
    let set = |to: i64| move |_: Option<i64>| Ok(Some(to));
    for key in ["tokens/x", "tokens/y"] {
        b.update(key, set(1), true).await.unwrap();
    }
    // `a` reads a token, and takes it away before the answer is there.
    *bucket.key.lock().unwrap() = Some("tokens/x".into());
    let read = tokio::spawn({
        let a = a.clone();
        async move { a.read::<i64>("tokens/x").await.unwrap() }
    });
    bucket.asked.notified().await;
    a.remove("tokens/x", true).await.unwrap();
    bucket.answer.notify_one();
    assert_eq!((read.await.unwrap(), a.read::<i64>("tokens/x").await.unwrap()), (Some(1), None));

    // `b` changes the other one, and `a` something else before it looks for what `b` did.
    assert_eq!(a.read::<i64>("tokens/y").await.unwrap(), Some(1));
    b.update("tokens/y", set(2), true).await.unwrap();
    a.update("tokens/z", set(1), true).await.unwrap();
    a.poll().await;
    assert_eq!(a.read::<i64>("tokens/y").await.unwrap(), Some(2));
}

#[tokio::test]
async fn control_seals_secrets_bound_to_their_key_and_checks_every_machine_has_the_same_master_key() {
    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let a = Control::new(bucket.clone(), true, key7());
    let s = a.seal("projects/p1/files", &json!({ "files": { "hub.key": "secret" } })).unwrap();
    let raw = base64::engine::general_purpose::STANDARD.decode(&s).unwrap();
    assert_eq!(raw.len(), 12 + 16 + r#"{"files":{"hub.key":"secret"}}"#.len());
    assert_eq!(a.unseal::<Value>("projects/p1/files", &s).unwrap()["files"]["hub.key"], "secret");
    assert_err(a.unseal::<Value>("projects/p2/files", &s), "internal", "projects/p2/files does not open with this Hub's master key");
    assert_err(Control::new(bucket.clone(), true, ControlOptions::default()).seal("x", &1), "config", "this Hub has no master key");

    a.check_master_key().await.unwrap();
    a.check_master_key().await.unwrap();
    let other = Control::new(bucket.clone(), true, ControlOptions { master_key: Some(Arc::new(|| Ok(vec![8u8; 32]))), ..Default::default() });
    assert_err(other.check_master_key().await, "config", "give every machine the same SHADOW_HUB_MASTER_KEY");
    // The key can be swapped in after opening.
    other.set_master_key(Some(Arc::new(|| Ok(vec![7u8; 32]))));
    other.check_master_key().await.unwrap();
}

// ---------- limits ----------

#[test]
fn plan_limits() {
    let unlimited = Plan::of("unlimited", 1_000_000_000, i64::MAX, 1_000_000_000);
    assert_eq!((unlimited.storage_bytes, unlimited.streams), (i64::MAX as u64, 1_000_000_000));
    assert_eq!(Plan::of("odd", -1, -5, -2), Plan { name: "odd".into(), storage_bytes: 0, requests_per_minute: 0.0, streams: 0 });
}

#[tokio::test]
async fn the_meter_writes_create_only_usage_records_and_per_machine_storage_counts() {
    let bucket: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
    let ctl = Control::open(&tmp(), Some(bucket.clone()), ControlOptions::default()).unwrap();
    let seen: Arc<Mutex<Vec<UsageRecord>>> = Arc::default();
    let s = seen.clone();
    let m = Meter::new(ctl.clone(), "fly machine:1", Some(Arc::new(move |r: &UsageRecord| s.lock().unwrap().push(r.clone()))));
    assert_eq!(m.hub_id, "fly_machine_1");
    m.add("acme", "reads", 3);
    m.add("acme", "bytesIn", 100);
    m.add("acme", "writes", 0);
    m.add("solo", "streamSeconds", 7);
    m.store("acme", 500);
    assert_eq!(m.stored_bytes("acme").await.unwrap(), 500);
    let out = m.flush().await.unwrap();
    assert_eq!(out.len(), 2);
    assert_eq!(seen.lock().unwrap().len(), 2);
    let keys = bucket.list("c/usage/").await.unwrap();
    assert_eq!(keys.len(), 2);
    let day = &out[0].to[..10];
    assert!(keys.contains(&format!("c/usage/acme/{day}/fly_machine_1-00000000.json")), "{keys:?}");
    assert!(keys.contains(&format!("c/usage/solo/{day}/fly_machine_1-00000001.json")), "{keys:?}");
    let body = bucket.get(&format!("c/usage/acme/{day}/fly_machine_1-00000000.json")).await.unwrap().unwrap().body;
    let fields: Vec<String> = serde_json::from_str::<serde_json::Map<String, Value>>(&body).unwrap().keys().cloned().collect();
    assert_eq!(fields, ["org", "hub", "seq", "from", "to", "reads", "writes", "bytesIn", "bytesOut", "promoteMs", "streamSeconds"]);
    assert!(body.contains(r#""reads":3,"writes":0,"bytesIn":100"#), "{body}");
    assert_eq!(bucket.get("c/storage/acme/fly_machine_1").await.unwrap().unwrap().body, r#"{"bytes":500}"#);
    // Another machine's count adds in.
    ctl.create("storage/acme/other", &json!({ "bytes": 25 }), false).await.unwrap();
    let m2 = Meter::new(ctl.clone(), "m2", None);
    assert_eq!(m2.stored_bytes("acme").await.unwrap(), 525);
    assert!(m.flush().await.unwrap().is_empty());
    assert!(shadow_codestore::limits::try_usage_webhook("http://billing.example", Log::none()).is_err());
}

// ---------- own buckets ----------

#[tokio::test]
async fn own_bucket_addresses_that_reach_the_hubs_own_network_are_refused() {
    for a in [
        "s3://b/p?endpoint=http://example.com",
        "s3://b/p?endpoint=https://127.0.0.1:9000",
        "s3://b/p?endpoint=https://169.254.169.254",
        "s3://b/p?endpoint=https://10.1.2.3",
        "s3://b/p?endpoint=https://[::1]:9000",
        "s3://b/p?endpoint=https://[::ffff:127.0.0.1]",
        "s3://b/p?endpoint=https://localhost:9000",
        "s3://b/p?endpoint=https://hub.internal",
        "s3://b/p?endpoint=https://user:pw@example.com",
        "s3://b/p?secret=x",
        "s3://b/../p",
        "http://b/p",
        "s3://b/p?endpoint=https://[fd00::1]",
        "s3://b/p?endpoint=https://0x7f.1",
        "s3://b/p?endpoint=https://203.0.113.7",
        "s3://b/p?endpoint=https://[64:ff9b::a9fe:a9fe]",
    ] {
        assert!(check_bucket_address(a, false, false).await.is_err(), "{a}");
    }
    // The connection is held to it too, since a name can lead somewhere else after the check.
    let key = BucketKey { access_key_id: "AKIAEXAMPLE1234".into(), secret_access_key: "s3cr3t".into() };
    assert!(open_own_bucket("s3://b/p?endpoint=https://10.1.2.3", &key, false).is_err());
    let e = open_own_bucket("s3://b/p?endpoint=https://localhost:9", &key, false).unwrap().get("k").await.unwrap_err();
    assert!(e.to_string().contains("localhost is not at an address that this store may reach"), "{e}");
    assert!(open_own_bucket("s3://b/p?endpoint=https://10.1.2.3", &key, true).unwrap().opts.reach.is_none());
    // That of a provider may be a private one of the network that the Hub is in.
    assert!(open_own_bucket("s3://b/p", &key, false).unwrap().opts.reach.is_none());
    check_bucket_address("tigris://b/p", false, false).await.unwrap();
    check_bucket_address("s3://b/p?endpoint=https://93.184.215.14", false, false).await.unwrap();
    check_bucket_address("s3://b/p?endpoint=http://127.0.0.1:9000", true, true).await.unwrap();
    assert_err(check_bucket_address("s3://b/p?endpoint=http://127.0.0.1:9000", true, false).await, "usage", "a bucket endpoint must use https");
    assert_err(check_bucket_address("s3://b/p?endpoint=https://10.1.2.3", false, false).await, "usage", "a bucket endpoint must be a public address");
    assert_eq!(canonical_bucket("S3://B/a/b/?endpoint=https://X.example.com/"), "s3|https://x.example.com|b/a/b/");
    assert_eq!(canonical_bucket("tigris://b"), "tigris||b/");
    assert!(buckets_overlap("s3://b/a", "s3://b/a/b"));
    assert!(!buckets_overlap("s3://b/a", "s3://b/ab"));
    assert!(!buckets_overlap("s3://b/a", "tigris://b/a"));
}

#[tokio::test]
async fn bucket_addresses_cant_smuggle_a_host_into_the_region_or_the_bucket_name() {
    for bad in [
        "s3://bucket/p?region=x@127.0.0.1:9/",
        "s3://bucket/p?region=evil.example%2F",
        "s3://bu:cket/p",
        "r2://acct.evil.example/bucket/p",
        "gs://bucket/p?endpoint=https://example.com",
    ] {
        let e = check_bucket_address(bad, false, false).await.expect_err(bad);
        let m = e.message();
        assert!(m.contains("region") || m.contains("bucket name") || m.contains("endpoint"), "{bad}: {m}");
    }
    assert_err(check_bucket_address("s3://bu:cket/p", false, false).await, "usage", "bu:cket is not a bucket name");
    check_bucket_address("s3://my-bucket/apps/one?region=eu-west-1", false, false).await.unwrap();
    check_bucket_address("tigris://my-bucket/apps", false, false).await.unwrap();
}

#[test]
fn bucket_keys_are_sealed_to_their_project_and_address() {
    let master = vec![9u8; 32];
    let key = BucketKey { access_key_id: "AKIAEXAMPLE1234".into(), secret_access_key: "s3cr3t".into() };
    let sealed = seal_key(&master, "p1", "s3://b/apps?region=eu-west-1", &key).unwrap();
    assert_eq!(open_key(&master, "p1", "S3://b/apps/?region=eu-west-1", &sealed).unwrap(), key);
    assert_err(open_key(&master, "p2", "s3://b/apps?region=eu-west-1", &sealed), "internal", "wrong master key, or the key was moved from another project");
    assert!(open_key(&master, "p1", "s3://b/other", &sealed).is_err());
    assert!(open_key(&[1u8; 32], "p1", "s3://b/apps", &sealed).is_err());
    assert_err(open_key(&master, "p1", "s3://b/apps", "AAAA"), "internal", "sealed bucket key is damaged");

    let dir = tmp();
    let logged = Arc::new(Mutex::new(Vec::<String>::new()));
    let to = logged.clone();
    let log = Log::new(move |line| to.lock().unwrap().push(line.said()));
    let k = load_master_key(&dir, &HashMap::new(), Some(&log)).unwrap();
    assert_eq!(k.len(), 32);
    assert_eq!(load_master_key(&dir, &HashMap::new(), None).unwrap(), k);
    assert_eq!(logged.lock().unwrap().len(), 1);
    let env = HashMap::from([("SHADOW_HUB_MASTER_KEY".to_string(), base64::engine::general_purpose::STANDARD.encode([5u8; 32]))]);
    assert_eq!(load_master_key(&dir, &env, None).unwrap(), vec![5u8; 32]);
    let short = HashMap::from([("SHADOW_HUB_MASTER_KEY".to_string(), "c2hvcnQ=".to_string())]);
    assert_err(load_master_key(&dir, &short, None), "config", "SHADOW_HUB_MASTER_KEY must be 32 bytes");
}

// ---------- people ----------

// (The session vault's tests moved with it, to shadow-cli's vault.rs.)

// ---------- sealed by an earlier version ----------

/// Values an earlier version's Hub sealed (rust/corpus/sealed.json, frozen): a Hub's state
/// from then still opens, and this build seals values it opens too.
#[tokio::test]
async fn values_sealed_by_an_earlier_version_still_open() {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../corpus/sealed.json");
    let f: Value = serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
    let (value, address) = (&f["value"], f["address"].as_str().unwrap());
    let bkey: BucketKey = serde_json::from_str(f["bkey"].as_str().unwrap()).unwrap();
    let ctl = Control::new(Arc::new(MemoryStore::new()), true, key7());
    // Sealed by an earlier version -> opened by this one.
    assert_eq!(&ctl.unseal::<Value>("projects/p1/files", f["sealedControl"].as_str().unwrap()).unwrap(), value);
    assert!(ctl.unseal::<Value>("projects/p2/files", f["sealedControl"].as_str().unwrap()).is_err());
    assert_eq!(open_key(&[7u8; 32], "p1", address, f["sealedBucket"].as_str().unwrap()).unwrap(), bkey);
    assert!(open_key(&[7u8; 32], "p2", address, f["sealedBucket"].as_str().unwrap()).is_err());
    assert_eq!(canonical_bucket(address), f["canonical"].as_str().unwrap());
    // This build -> itself, with the same inputs.
    let sealed = ctl.seal("projects/p1/files", value).unwrap();
    assert_eq!(&ctl.unseal::<Value>("projects/p1/files", &sealed).unwrap(), value);
    let e = ctl.unseal::<Value>("projects/p2/files", &sealed).err().unwrap();
    assert_eq!(e.to_string(), "projects/p2/files does not open with this Hub's master key");
    let sk = seal_key(&[7u8; 32], "p1", address, &bkey).unwrap();
    assert_eq!(open_key(&[7u8; 32], "p1", address, &sk).unwrap(), bkey);
}
