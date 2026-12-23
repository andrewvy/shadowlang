//! Changes to the trust log that wait, and the same ones asked for again.

use crate::agility::{ed, key_of, root};
use crate::live::Live;
use serde_json::{Value, json};
use shadow_deploy::propose::sign_and_land;
use shadow_deploy::records::adoption_of;
use shadow_deploy::trust::{EnvRule, change_id, write_trust_root};
use shadow_deploy::util::{iso, now_ms, parse_iso};
use shadow_deploy::{Sign, SoftwareSigner, Trust, TrustKey};
use shadow_store::ObjectStore;

const DAY: i64 = 86_400_000;

async fn log_of(store: &dyn ObjectStore) -> Trust {
    Trust::load(store, None).await.unwrap().unwrap()
}

/// Whoever can write to the store can leave a change waiting there.
async fn leave(store: &dyn ObjectStore, entry: &Value) {
    let waits = json!({ "entry": entry, "sigs": [] }).to_string();
    store.put_if_absent(&format!("pendingtrust/{}", change_id(entry)), &waits).await.unwrap();
}

/// A person who asks for what waits already signs that one, unless it says more than they do.
#[tokio::test]
async fn a_change_that_waits_is_signed_only_as_it_was_asked_for() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit("fn home(): Text { \"hi\" }").await;
    live.promote().await;
    let store = live.envs.cb.store.clone();
    let store = store.as_ref();
    let ada = SoftwareSigner::new("human:ada", ed(1));
    write_trust_root(store, root(&[&ada], json!({})).log.remove(0)).await.unwrap();

    // An agent's key for 30 days: one that says it was made in ten years counts for ten years more.
    let agent = SoftwareSigner::new("agent:ci", ed(2));
    let enroll = |log: &Trust, made: i64| {
        let key = TrustKey { expires: Some(iso(made + 30 * DAY)), ..key_of(&agent, "agent") };
        let mut e = log.next(json!({ "op": "enroll", "key": key }).as_object().unwrap().clone(), "human:ada");
        e["time"] = json!(iso(made));
        e
    };
    let log = log_of(store).await;
    leave(store, &enroll(&log, now_ms() + 3650 * DAY)).await;
    let signers: [&dyn Sign; 2] = [&agent, &ada];
    let before = enroll(&log, now_ms() - 60 * 60_000);
    leave(store, &before).await;
    let done = sign_and_land(store, &log, enroll(&log, now_ms()), &signers).await.unwrap();
    assert!(done.landed, "{}", done.message);
    let log = log_of(store).await;
    let ends = log.keys_of("agent:ci")[0].expires.as_deref().and_then(parse_iso).unwrap();
    assert!(ends <= now_ms() + 30 * DAY, "it counts until {}", iso(ends));
    assert_eq!(log.log[1].entry, before, "the one from an hour ago is the same change");

    // A rule for an environment vouches for what that serves now, with what it may do now.
    let (rec, _) = live.envs.get("live").await.unwrap().unwrap();
    let rule = |more: Option<&str>| {
        let mut adopt = adoption_of(&rec).unwrap();
        adopt.grants.extend(more.map(String::from));
        let op = json!({ "op": "env", "env": "live", "rule": EnvRule { adopt: Some(adopt), ..EnvRule::default() } });
        log.next(op.as_object().unwrap().clone(), "human:ada")
    };
    leave(store, &rule(Some("Secrets"))).await;
    // Whoever was shown something else signs nothing.
    let e = sign_and_land(store, &log, rule(Some("Clock")), &[&ada]).await.err().unwrap();
    assert!(e.message().starts_with("live changed while it was shown"), "{}", e.message());
    assert!(sign_and_land(store, &log, rule(None), &[&ada]).await.unwrap().landed);
    assert_eq!(log_of(store).await.rule("live").unwrap().adopt, adoption_of(&rec));
}
