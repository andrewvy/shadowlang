//! Changes to the trust log that wait, and the same ones asked for again.

use crate::agility::{ed, key_of, root};
use crate::live::Live;
use serde_json::{Value, json};
use shadow_deploy::propose::sign_and_land;
use shadow_deploy::records::adoption_of;
use shadow_deploy::trust::{EnvRule, change_id, write_trust_root};
use shadow_deploy::util::{iso, now_ms, parse_iso};
use shadow_deploy::{NS_TRUST, Sign, SignedEntry, SoftwareSigner, Trust, TrustKey, append_trust, sign_payload};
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

/// A command that waits for a person lands a change as soon as it has their signature, which can be
/// before the page where they gave it does. It has landed then, for whoever comes second too.
#[tokio::test]
async fn a_change_that_someone_else_landed_first_has_landed() {
    let live = Live::new(&[]).await;
    let store = live.envs.cb.store.clone();
    let store = store.as_ref();
    let ada = SoftwareSigner::new("human:ada", ed(1));
    write_trust_root(store, root(&[&ada], json!({})).log.remove(0)).await.unwrap();
    let before = log_of(store).await;
    let signed = |branch: &str| {
        let op = json!({ "op": "branch", "branch": branch, "rule": { "when": "always", "min": 1 } });
        let entry = before.next(op.as_object().unwrap().clone(), "human:ada");
        let sigs = vec![sign_payload(&ada, &entry, NS_TRUST).unwrap().to_value()];
        SignedEntry { entry, sigs }
    };
    let (first, other) = (signed("main"), signed("next"));

    // Two read the log before either of them added to it, and one after.
    let (mut one, mut two, mut late) = (log_of(store).await, log_of(store).await, log_of(store).await);
    append_trust(store, &mut one, first.clone()).await.unwrap();
    append_trust(store, &mut two, first.clone()).await.unwrap();
    append_trust(store, &mut log_of(store).await, first.clone()).await.unwrap();
    // Whoever had fewer signatures than it takes landed nothing, but there it is.
    let unsigned = SignedEntry { entry: first.entry.clone(), sigs: vec![] };
    append_trust(store, &mut late, unsigned).await.unwrap();
    assert!(sign_and_land(store, &before, first.entry.clone(), &[]).await.unwrap().landed);
    assert_eq!((two.seq, late.seq, late.branches.len(), log_of(store).await.seq), (1, 1, 1, 1));

    // Another change in its place has not landed.
    let e = append_trust(store, &mut log_of(store).await, other.clone()).await.unwrap_err();
    assert!(e.message().contains("does not follow"), "{}", e.message());
    let e = sign_and_land(store, &before, other.entry, &[&ada]).await.err().unwrap();
    assert!(e.message().contains("does not follow"), "{}", e.message());
}

/// Whoever makes an entry writes what time it says, so a key counts as of when the entry lands.
#[tokio::test]
async fn an_expired_key_signs_nothing_more() {
    let live = Live::new(&[]).await;
    let store = live.envs.cb.store.clone();
    let store = store.as_ref();
    let (ada, bo) = (SoftwareSigner::new("human:ada", ed(1)), SoftwareSigner::new("human:bo", ed(2)));
    write_trust_root(store, root(&[&ada], json!({})).log.remove(0)).await.unwrap();
    // A key of Bo's from two hours ago, which counted for an hour.
    let ago = |hours: i64| json!(iso(now_ms() - hours * 3_600_000));
    let next = |log: &Trust, op: Value, time: Value| {
        let mut e = log.next(op.as_object().unwrap().clone(), "human:bo");
        e["time"] = time;
        e
    };
    let key = TrustKey { expires: ago(1).as_str().map(String::from), ..key_of(&bo, "human") };
    let log = log_of(store).await;
    let enrolled = sign_and_land(store, &log, next(&log, json!({ "op": "enroll", "key": key }), ago(2)), &[&bo, &ada]).await.unwrap();
    assert!(enrolled.landed, "{}", enrolled.message);

    let log = log_of(store).await;
    let branch = |time: Value| next(&log, json!({ "op": "branch", "branch": "main", "rule": null }), time);
    // One dated while it counted, one with no date to tell, and one of today.
    for time in [json!(iso(now_ms() - 90 * 60_000)), json!("today"), json!(iso(now_ms()))] {
        let entry = branch(time);
        let sigs = vec![sign_payload(&bo, &entry, NS_TRUST).unwrap().to_value()];
        assert!(log.signed_so_far(&entry, &sigs).is_empty());
        let e = append_trust(store, &mut log_of(store).await, SignedEntry { entry, sigs }).await.unwrap_err();
        assert!(e.message().contains("needs 1 human signature with presence, has 0: key ") && e.message().contains(" expired at "), "{}", e.message());
    }
    // It waits for someone else.
    let entry = branch(json!(iso(now_ms() - 90 * 60_000)));
    let waits = sign_and_land(store, &log, entry.clone(), &[&bo]).await.unwrap();
    assert!(!waits.landed && waits.message.contains(" expired at "), "{}", waits.message);
    assert!(sign_and_land(store, &log, entry, &[&ada]).await.unwrap().landed);
    let log = log_of(store).await;
    assert_eq!((log.seq, log.branches.len()), (2, 0));

    // What it signed in its time is still good.
    let entry = next(&log, json!({ "op": "branch", "branch": "main", "rule": { "min": 1 } }), json!(iso(now_ms() - 90 * 60_000)));
    let sigs = vec![sign_payload(&bo, &entry, NS_TRUST).unwrap().to_value()];
    store.put_if_absent("trust/000003", &json!({ "entry": entry, "sigs": sigs }).to_string()).await.unwrap();
    assert_eq!((log_of(store).await.seq, log_of(store).await.branches.len()), (3, 1));
}

/// Anyone who can write to the store can leave a rule there that asks nobody.
#[tokio::test]
async fn a_rule_that_asks_nobody_is_not_set() {
    let live = Live::new(&[]).await;
    let store = live.envs.cb.store.clone();
    let store = store.as_ref();
    let ada = SoftwareSigner::new("human:ada", ed(1));
    write_trust_root(store, root(&[&ada], json!({})).log.remove(0)).await.unwrap();
    let signed = |log: &Trust, rule: Value| {
        let entry = log.next(json!({ "op": "env", "env": "live", "rule": rule }).as_object().unwrap().clone(), "agent:ci");
        let sigs = vec![sign_payload(&ada, &entry, NS_TRUST).unwrap().to_value()];
        SignedEntry { entry, sigs }
    };
    let log = log_of(store).await;
    for rule in [json!({ "min": 0 }), json!({ "min": -3 }), json!({ "min": 50 }), json!({ "min": 1, "irreversibleMin": 0 })] {
        let e = append_trust(store, &mut log_of(store).await, signed(&log, rule.clone())).await.unwrap_err();
        assert_eq!(e.message(), "an environment's rule needs 1 to 20 approvals", "{rule}");
        let e = sign_and_land(store, &log, signed(&log, rule).entry, &[&ada]).await.err().unwrap();
        assert_eq!(e.message(), "an environment's rule needs 1 to 20 approvals");
    }
    assert_eq!(log_of(store).await.seq, 0);
    append_trust(store, &mut log_of(store).await, signed(&log, json!({ "min": 1, "irreversibleMin": 20 }))).await.unwrap();

    // A log that has one already can still be read, and the rule replaced.
    let log = log_of(store).await;
    store.put_if_absent("trust/000002", &json!(signed(&log, json!({ "min": 0 }))).to_string()).await.unwrap();
    let log = log_of(store).await;
    assert_eq!(log.rule("live").unwrap().min, 0);
    append_trust(store, &mut log_of(store).await, signed(&log, json!({ "min": 2 }))).await.unwrap();
    assert_eq!(log_of(store).await.rule("live").unwrap().min, 2);
}
