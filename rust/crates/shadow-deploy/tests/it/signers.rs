//! What an environment serves outlives the key that signed it: servers go on reading it, and
//! somebody else changes it. The key itself signs nothing new.

use crate::agility::{key_of, root};
use crate::live::Live;
use serde_json::{Value, json};
use shadow_deploy::env::PromoteOptions;
use shadow_deploy::{NS_TRUST, Sign, SignedEntry, SoftwareSigner, sign_payload};

/// Put the next entry into the trust log, dated a while ago. A plain store takes it.
async fn add(live: &mut Live, op: Value, signers: &[&SoftwareSigner]) {
    let log = live.envs.trust().await.unwrap().unwrap();
    let mut entry = log.next(op.as_object().unwrap().clone(), "human:ada");
    entry["time"] = json!("2026-12-21T00:00:00.000Z");
    let sigs = signers.iter().map(|s| sign_payload(*s, &entry, NS_TRUST).unwrap().to_value()).collect();
    put(live, log.seq + 1, &SignedEntry { entry, sigs }).await;
}

async fn put(live: &Live, seq: i64, entry: &SignedEntry) {
    assert!(live.store.put_if_absent(&format!("trust/{seq:06}"), &serde_json::to_string(entry).unwrap()).await.unwrap());
}

async fn promote(live: &mut Live, text: &str, by: &str) -> Result<(), String> {
    live.edit(&format!("fn home(): Text {{ \"{text}\" }}")).await;
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    live.envs.promote("live", &ns, by, PromoteOptions::default()).await.map(|_| ()).map_err(|e| e.message())
}

#[tokio::test]
async fn an_environment_outlives_the_key_that_signed_it() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    let (ada, old) = (live.envs.keys.ensure("human:ada").await.unwrap(), live.envs.keys.ensure("agent:old").await.unwrap());
    put(&live, 0, &root(&[&ada], json!({})).log[0]).await;
    promote(&mut live, "one", "agent:old").await.unwrap();

    // Its key ended a day after it was enrolled.
    let mut key = key_of(&old, "agent");
    key.expires = Some("2026-12-22T00:00:00.000Z".into());
    add(&mut live, json!({ "op": "enroll", "key": key }), &[&ada, &old]).await;
    let reads = async |live: &Live| live.on(live.store.clone()).get("live").await.unwrap().unwrap().0;
    assert_eq!(reads(&live).await.key_id.as_deref(), Some(old.key_id()));
    let refused = promote(&mut live, "two", "agent:old").await.unwrap_err();
    assert!(refused.contains("(agent:old) expired at 2026-12-22"), "{refused}");
    promote(&mut live, "two", "human:ada").await.unwrap();

    // The same once a key is revoked. Another agent promoted last here.
    let lost = live.envs.keys.ensure("agent:lost").await.unwrap();
    add(&mut live, json!({ "op": "enroll", "key": key_of(&lost, "agent") }), &[&ada, &lost]).await;
    promote(&mut live, "three", "agent:lost").await.unwrap();
    add(&mut live, json!({ "op": "revoke", "keyId": lost.key_id(), "reason": "lost" }), &[&ada]).await;
    assert_eq!(reads(&live).await.key_id.as_deref(), Some(lost.key_id()));
    let refused = promote(&mut live, "four", "agent:lost").await.unwrap_err();
    assert!(refused.contains("was revoked"), "{refused}");
    promote(&mut live, "four", "human:ada").await.unwrap();
    assert_eq!(reads(&live).await.key_id.as_deref(), Some(ada.key_id()));

    // Neither key is enrolled again. A new one takes its place.
    let log = live.envs.trust().await.unwrap().unwrap();
    assert!(log.is_over(old.key_id()) && log.is_over(lost.key_id()) && !log.is_over(ada.key_id()));
    let new = live.envs.keys.renew("agent:lost").await.unwrap();
    assert!(new.key_id() != lost.key_id() && !log.is_over(new.key_id()));
    assert_eq!(live.envs.keys.ensure("agent:lost").await.unwrap().key_id(), new.key_id());
}
