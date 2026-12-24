//! What a trust root has to ask for, and what a key has to be to get into the log. What is in it
//! already stays.

use crate::agility::{hybrid, key_of, root};
use serde_json::{Value, json};
use shadow_deploy::util::now_ms;
use shadow_deploy::{NS_TRUST, Result, SignedEntry, SoftwareSigner, Trust, TrustKey, sign_payload};

fn signed(entry: Value, by: &[&SoftwareSigner]) -> SignedEntry {
    let sigs = by.iter().map(|s| sign_payload(*s, &entry, NS_TRUST).unwrap().to_value()).collect();
    SignedEntry { entry, sigs }
}

fn why<T>(r: Result<T>) -> String {
    r.err().expect("it is refused").message()
}

#[test]
fn a_root_asks_for_at_least_one_person() {
    let ada = hybrid("human:ada", 1);
    let mut entry = root(&[&ada], json!({})).log[0].entry.clone();
    for threshold in [0, -1] {
        entry["policy"]["threshold"] = json!(threshold);
        let refused = why(Trust::from_root(signed(entry.clone(), &[&ada])));
        assert!(refused.contains("a threshold of at least 1"), "{refused}");
    }
}

#[test]
fn an_added_key_has_the_id_of_its_passkey_and_ends_at_a_time() {
    let (ada, ci) = (hybrid("human:ada", 1), hybrid("agent:ci", 2));
    let log = || root(&[&ada], json!({}));
    let add = |key: &TrustKey| signed(log().next(json!({ "op": "enroll", "key": key }).as_object().unwrap().clone(), "human:ada"), &[&ada, &ci]);

    let mut key = key_of(&ci, "agent");
    key.expires = Some("in a week".into());
    let refused = why(log().land(add(&key), now_ms()));
    assert!(refused.contains(r#"stops counting at "in a week", which is not a time"#), "{refused}");
    log().apply(add(&key)).unwrap();
    key.expires = Some("2100-01-01T00:00:00.000Z".into());
    log().land(add(&key), now_ms()).unwrap();

    let passkey = json!({
        "keyId": "webauthn:AQID", "principal": "human:bo", "kind": "human", "presence": "required",
        "webauthn": { "credentialId": "BAUG", "alg": -7, "jwk": {}, "rpId": "hub.test", "origins": [] },
    });
    for (key, id) in [("webauthn:AQID", "BAUG"), ("webauthn:BAUG=", "BAUG="), ("BAUG", "BAUG")] {
        let mut other = passkey.clone();
        (other["keyId"], other["webauthn"]["credentialId"]) = (json!(key), json!(id));
        let refused = why(log().land(add(&serde_json::from_value(other).unwrap()), now_ms()));
        assert!(refused.contains(&format!("key id {key} does not match the passkey")), "{refused}");
    }
}

#[test]
fn a_new_roots_keys_are_held_to_the_same() {
    let ada = hybrid("human:ada", 1);
    let mut entry = root(&[&ada], json!({})).log[0].entry.clone();
    entry["keys"][0]["expires"] = json!("never");
    let root = signed(entry, &[&ada]);
    let refused = why(Trust::new_root(root.clone()));
    assert!(refused.contains("which is not a time"), "{refused}");
    Trust::from_root(root).unwrap();
}
