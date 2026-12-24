//! H5: a project whose Hub key is Ed25519 only (every project made before hybrid keys) moves to
//! a hybrid Ed25519 + ML-DSA-65 key through its own trust log. The Hub holds the next key ready
//! (the same Ed25519 key, with an ML-DSA-65 key beside it) and says so in its store's info; a
//! trust entry naming it (`shadow trust hub --next`, signed by the trust root's people) moves the
//! Hub to it at once, and every environment record the old key signed is signed again, so
//! readers that check records against the trust log's key keep reading them.

use ed25519_dalek::SigningKey;
use serde_json::{Map, Value, json};
use shadow_codestore::guard::{GuardOptions, GuardedStore, OnPin};
use shadow_deploy::Sign;
use shadow_deploy::sigs::parse_public;
use shadow_deploy::{HubKey, NS_TRUST, SoftwareSigner, Trust, TrustKey, sign_payload, verify_hub};
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::{Arc, Mutex};

pub fn ada() -> SoftwareSigner {
    SoftwareSigner::hybrid("human:ada", SigningKey::from_bytes(&[7; 32]), [8; 32])
}

pub fn sign(s: &SoftwareSigner, v: &Value) -> Value {
    sign_payload(s, v, NS_TRUST).unwrap().to_value()
}

/// trust/000000: a development root held by Ada (software keys that count as human).
pub fn root(ada: &SoftwareSigner) -> String {
    let p = parse_public(ada.public_key()).unwrap();
    let key = TrustKey {
        key_id: p.key_id,
        principal: "human:ada".into(),
        kind: "human".into(),
        ssh: p.ssh.map(|x| x.text),
        pq: p.pq.map(|x| x.text),
        webauthn: None,
        presence: "none".into(),
        scopes: None,
        expires: None,
        label: None,
    };
    let entry = json!({ "v": 1, "seq": 0, "prev": null, "time": "2026-12-20T00:00:00Z", "by": "human:ada", "op": "root", "keys": [key], "policy": { "threshold": 1, "requireUV": false, "unenrolled": "relaxed", "approvalTtlMinutes": 60 }, "dev": true });
    json!({ "entry": entry, "sigs": [sign(ada, &entry)] }).to_string()
}

/// The next trust entry after what `store` holds: `op: hub` naming `key`, signed by Ada.
async fn hub_entry(store: &dyn ObjectStore, ada: &SoftwareSigner, key: &str) -> (String, String) {
    let t = Trust::load(store, None).await.unwrap().unwrap();
    let mut op = Map::new();
    op.insert("op".into(), json!("hub"));
    op.insert("key".into(), json!(key));
    let entry = t.next(op, "human:ada");
    let sigs = vec![sign(ada, &entry)];
    (format!("trust/{:06}", t.seq + 1), json!({ "entry": entry, "sigs": sigs }).to_string())
}

fn guard_over(inner: Arc<dyn ObjectStore>, old: &Arc<HubKey>, next: &Arc<HubKey>, moved: Arc<Mutex<Vec<String>>>) -> GuardedStore {
    let on_hub_key: OnPin = Arc::new(move |k: &str| moved.lock().unwrap().push(k.to_string()));
    GuardedStore::new(
        inner,
        GuardOptions {
            hub: Some(old.clone()),
            next_hub: Some(next.clone()),
            on_hub_key: Some(on_hub_key),
            allow_trust_init: true,
            allow_dev_root: true,
            ..Default::default()
        },
    )
}

#[tokio::test]
async fn an_ed25519_hub_key_moves_to_its_hybrid_when_the_trust_log_names_it() {
    let ada = ada();
    let ed = SigningKey::from_bytes(&[1; 32]);
    let old = Arc::new(HubKey::from_key(ed.clone()));
    let next = Arc::new(HubKey::hybrid(ed, [2; 32]));
    assert!(old.public.starts_with("ed25519:") && next.public.starts_with("ed25519+mldsa65:"));
    let inner: Arc<dyn ObjectStore> = Arc::new(MemoryStore::default());
    // A record the old key signed, as every live project's are.
    let rec = json!({ "v": 2, "env": "prod", "seq": 0, "ns": null });
    let mut signed = rec.clone();
    signed["hub"] = old.sign(&rec);
    assert!(inner.put_if_absent("refs/env/prod", &signed.to_string()).await.unwrap());

    let moved = Arc::new(Mutex::new(vec![]));
    let g = guard_over(inner.clone(), &old, &next, moved.clone());
    let info = g.describe().await.unwrap();
    assert_eq!(
        (info.hub_key.as_deref(), info.next_hub_key.as_deref()),
        (Some(old.public.as_str()), Some(next.public.as_str())),
        "the info says which key comes next"
    );
    assert!(g.put_if_absent("trust/000000", &root(&ada)).await.unwrap());
    // Nothing moves without a trust entry naming the next key.
    assert!(g.settle_hub_key().await.unwrap().is_empty());
    assert_eq!(g.hub().unwrap().public, old.public);
    // A key the hub does not hold is still refused: its records would stop verifying.
    let other = HubKey::hybrid(SigningKey::from_bytes(&[3; 32]), [4; 32]);
    let (k, body) = hub_entry(inner.as_ref(), &ada, &other.public).await;
    let refused = g.put_if_absent(&k, &body).await.unwrap_err().to_string();
    assert!(refused.contains("would make every record it writes unreadable"), "{refused}");

    // The trust log names the next key: the hub signs with it from now on.
    let (k, body) = hub_entry(inner.as_ref(), &ada, &next.public).await;
    assert!(g.put_if_absent(&k, &body).await.unwrap());
    assert_eq!(g.hub().unwrap().public, next.public);
    assert!(g.next_hub().is_none());
    assert_eq!(*moved.lock().unwrap(), vec![next.public.clone()], "the server is told, to keep the key's file");
    let info = g.describe().await.unwrap();
    assert_eq!((info.hub_key.as_deref(), info.next_hub_key), (Some(next.public.as_str()), None));
    // The old key's record was signed again with the new one.
    let now: Value = serde_json::from_str(&inner.get("refs/env/prod").await.unwrap().unwrap().body).unwrap();
    verify_hub(&now, &next.public).unwrap();
    assert!(verify_hub(&now, &old.public).is_err());
    assert_eq!(Trust::load(inner.as_ref(), None).await.unwrap().unwrap().hub_key.as_deref(), Some(next.public.as_str()));
}

#[tokio::test]
async fn a_hub_that_restarts_after_the_trust_log_named_its_next_key_moves_before_serving() {
    let ada = ada();
    let ed = SigningKey::from_bytes(&[5; 32]);
    let old = Arc::new(HubKey::from_key(ed.clone()));
    let next = Arc::new(HubKey::hybrid(ed, [6; 32]));
    let inner: Arc<dyn ObjectStore> = Arc::new(MemoryStore::default());
    inner.put_if_absent("trust/000000", &root(&ada)).await.unwrap();
    let rec = json!({ "v": 2, "env": "live", "seq": 0, "ns": null });
    let mut signed = rec.clone();
    signed["hub"] = old.sign(&rec);
    inner.put_if_absent("refs/env/live", &signed.to_string()).await.unwrap();
    // The entry landed (say, through another machine), but this one starts with the old key.
    let (k, body) = hub_entry(inner.as_ref(), &ada, &next.public).await;
    inner.put_if_absent(&k, &body).await.unwrap();
    let moved = Arc::new(Mutex::new(vec![]));
    let g = guard_over(inner.clone(), &old, &next, moved.clone());
    assert_eq!(g.settle_hub_key().await.unwrap(), vec!["live".to_string()]);
    assert_eq!(g.hub().unwrap().public, next.public);
    assert_eq!(moved.lock().unwrap().len(), 1);
    let now: Value = serde_json::from_str(&inner.get("refs/env/live").await.unwrap().unwrap().body).unwrap();
    verify_hub(&now, &next.public).unwrap();
    // Without a next key (a hybrid hub already), nothing changes.
    let plain = GuardedStore::new(inner.clone(), GuardOptions { hub: Some(next.clone()), ..Default::default() });
    assert!(plain.settle_hub_key().await.unwrap().is_empty());
}

#[test]
fn the_next_hub_key_is_made_once_and_kept_until_adopted() {
    let dir = tempfile::tempdir().unwrap();
    let d = dir.path();
    // A project made before hybrid keys: only hub-key.pem.
    let ed = SigningKey::from_bytes(&[9; 32]);
    std::fs::write(d.join("hub-key.pem"), shadow_deploy::keys::write_pem_key(&ed).unwrap()).unwrap();
    let now = shadow_deploy::load_hub_key(d).unwrap();
    assert!(now.public.starts_with("ed25519:"));
    let next = shadow_deploy::load_next_hub_key(d).unwrap().expect("a next key for an Ed25519 hub key");
    assert!(next.public.starts_with("ed25519+mldsa65:"));
    assert_eq!(next.public.split(['.', ':']).nth(1), now.public.split(':').nth(1), "the same Ed25519 key");
    assert_eq!(shadow_deploy::load_next_hub_key(d).unwrap().unwrap().public, next.public, "kept, not made again");
    shadow_deploy::adopt_next_hub_key(d).unwrap();
    assert_eq!(shadow_deploy::load_hub_key(d).unwrap().public, next.public);
    assert!(shadow_deploy::load_next_hub_key(d).unwrap().is_none(), "a hybrid key has no next one");
}
