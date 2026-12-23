//! Signature agility (H4): hybrid Ed25519 + ML-DSA-65 keys and signatures, the trust log's
//! algorithm policy (allowed lists, retire, distrust, require post-quantum), and the Hub key.

use ed25519_dalek::SigningKey;
use serde_json::{Map, Value, json};
use shadow_deploy::hub::{HubKey, load_hub_key, parse_hub_key, verify_hub};
use shadow_deploy::sigs::{parse_public, public_key_of, verify};
use shadow_deploy::sshsig::parse_public_key;
use shadow_deploy::trust::{Signature, parse_signature};
use shadow_deploy::{NS_APPROVE, NS_TRUST, Sign, SignedEntry, SoftwareSigner, Trust, TrustKey, sign_payload};

pub fn ed(n: u8) -> SigningKey {
    SigningKey::from_bytes(&[n; 32])
}

pub fn hybrid(principal: &str, n: u8) -> SoftwareSigner {
    SoftwareSigner::hybrid(principal, ed(n), [n.wrapping_add(100); 32])
}

pub fn key_of(s: &SoftwareSigner, kind: &str) -> TrustKey {
    let p = parse_public(s.public_key()).unwrap();
    TrustKey {
        key_id: p.key_id,
        principal: s.principal().into(),
        kind: kind.into(),
        ssh: p.ssh.map(|x| x.text),
        pq: p.pq.map(|x| x.text),
        webauthn: None,
        presence: "none".into(),
        scopes: None,
        expires: None,
        label: None,
    }
}

fn sign(s: &SoftwareSigner, v: &Value, ns: &str) -> Value {
    sign_payload(s, v, ns).unwrap().to_value()
}

/// A development root (software human keys) held by `humans`, threshold 1.
pub fn root(humans: &[&SoftwareSigner], policy: Value) -> Trust {
    let keys: Vec<TrustKey> = humans.iter().map(|h| key_of(h, "human")).collect();
    let mut p = json!({ "threshold": 1, "requireUV": false, "unenrolled": "relaxed", "approvalTtlMinutes": 60 });
    if let (Value::Object(m), Value::Object(extra)) = (&mut p, policy) {
        m.extend(extra);
    }
    let entry = json!({ "v": 1, "seq": 0, "prev": null, "time": "2026-12-20T00:00:00Z", "by": humans[0].principal(), "op": "root", "keys": keys, "policy": p, "dev": true });
    let sigs = humans.iter().map(|h| sign(h, &entry, NS_TRUST)).collect();
    Trust::from_root(SignedEntry { entry, sigs }).unwrap()
}

fn op(fields: Value) -> Map<String, Value> {
    fields.as_object().unwrap().clone()
}

/// Sign the next entry with `signers` and apply it.
pub fn apply(t: &mut Trust, fields: Value, signers: &[&SoftwareSigner]) -> Result<(), String> {
    let entry = t.next(op(fields), "human:ada");
    let sigs = signers.iter().map(|s| sign(s, &entry, NS_TRUST)).collect();
    t.apply(SignedEntry { entry, sigs }).map_err(|e| e.message())
}

#[test]
fn a_hybrid_key_signs_with_both_parts_and_neither_alone_counts() {
    let s = hybrid("agent:ci", 1);
    let pk = parse_public(s.public_key()).unwrap();
    assert_eq!(pk.alg, "ed25519+mldsa65");
    assert!(s.public_key().starts_with("ssh-ed25519 ") && s.public_key().contains("\nmldsa65:"));
    // Its id covers both parts, so it is not the SSH key's fingerprint.
    let ssh_only = parse_public_key(s.public_key().lines().next().unwrap()).unwrap();
    assert_ne!(pk.key_id, ssh_only.key_id);
    let msg = b"payload";
    let sig = s.sign(msg, "shadowlang-env").unwrap();
    assert!(matches!(&sig, Signature::All { sigs, .. } if sigs.len() == 2));
    verify(&pk, &sig, msg, "shadowlang-env").unwrap();
    assert!(verify(&pk, &sig, b"other", "shadowlang-env").is_err());
    assert!(verify(&pk, &sig, msg, "shadowlang-trust").is_err(), "the namespace is signed");
    // The value round-trips through JSON.
    let back = parse_signature(&sig.to_value()).unwrap();
    verify(&pk, &back, msg, "shadowlang-env").unwrap();
    let Signature::All { sigs, key_id, alg } = sig else { unreachable!() };
    // Only one part: refused.
    for part in &sigs {
        let one = Signature::All { key_id: key_id.clone(), alg: alg.clone(), sigs: vec![part.clone()] };
        assert!(verify(&pk, &one, msg, "shadowlang-env").is_err());
        assert!(verify(&pk, part, msg, "shadowlang-env").is_err(), "a part is not the hybrid's signature");
    }
    // The Ed25519 part, passed off as the Ed25519 key's own signature: it signed under the hybrid's namespace.
    let ed_pk = public_key_of(Some(&ssh_only.text), None).unwrap();
    let Signature::Sshsig { sig: ed_sig, .. } = &sigs[0] else { panic!("the first part is the SSH one") };
    let lifted = Signature::Sshsig { key_id: ed_pk.key_id.clone(), sig: ed_sig.clone(), alg: None };
    assert!(verify(&ed_pk, &lifted, msg, "shadowlang-env").is_err());
    // A signature that names another algorithm than its key's is refused.
    let mislabeled = Signature::All { key_id, alg: "mldsa65".into(), sigs };
    assert!(verify(&pk, &mislabeled, msg, "shadowlang-env").is_err());
}

#[test]
fn an_ed25519_key_made_before_hybrids_still_signs_and_verifies() {
    let s = SoftwareSigner::new("agent:old", ed(2));
    let pk = parse_public(s.public_key()).unwrap();
    assert_eq!(pk.alg, "ed25519");
    let sig = s.sign(b"m", "shadowlang-env").unwrap();
    assert_eq!(sig.alg(), Some("ed25519"));
    verify(&pk, &sig, b"m", "shadowlang-env").unwrap();
    // A signature from before `alg` existed reads the same.
    let mut old = sig.to_value();
    old.as_object_mut().unwrap().remove("alg");
    verify(&pk, &parse_signature(&old).unwrap(), b"m", "shadowlang-env").unwrap();
}

#[test]
fn the_trust_policy_decides_which_algorithms_count() {
    let ada = hybrid("human:ada", 3);
    let mut t = root(&[&ada], json!({}));
    assert_eq!(t.keys.values().next().unwrap().alg(), "ed25519+mldsa65");
    // An Ed25519 agent, enrolled while anything goes.
    let old = SoftwareSigner::new("agent:old", ed(4));
    apply(&mut t, json!({ "op": "enroll", "key": key_of(&old, "agent") }), &[&ada, &old]).unwrap();
    let payload = json!({ "env": "prod", "ns": "sh2_x" });
    let by_old = sign(&old, &payload, NS_APPROVE);
    assert!(t.check(&payload, NS_APPROVE, &by_old, None, false).ok);

    // Unknown names and policies that would leave nobody able to sign are refused.
    assert!(
        apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "agent": ["ed448"] } } }), &[&ada])
            .unwrap_err()
            .contains("unknown signature algorithm")
    );
    let lockout = apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "human": ["mldsa65"] } } }), &[&ada]).unwrap_err();
    assert!(lockout.contains("leaves 0 of the 1 people"), "{lockout}");

    // Agents must now be hybrid: no new Ed25519 agent, and the old one's new signatures stop counting,
    // while what it signed before (a stored record) stays valid.
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "agent": ["ed25519+mldsa65"] } } }), &[&ada]).unwrap();
    let newer = SoftwareSigner::new("agent:newer", ed(5));
    let refused = apply(&mut t, json!({ "op": "enroll", "key": key_of(&newer, "agent") }), &[&ada, &newer]).unwrap_err();
    assert!(refused.contains("agent keys must use ed25519+mldsa65"), "{refused}");
    let ci = hybrid("agent:ci", 6);
    apply(&mut t, json!({ "op": "enroll", "key": key_of(&ci, "agent") }), &[&ada, &ci]).unwrap();
    assert!(!t.check(&payload, NS_APPROVE, &by_old, None, false).ok);
    assert!(t.check_stored(&payload, NS_APPROVE, &by_old, None).ok);
    assert!(t.check(&payload, NS_APPROVE, &sign(&ci, &payload, NS_APPROVE), None, false).ok);

    // Retired: no new signatures; stored ones stay valid.
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "agent": ["ed25519+mldsa65"], "retired": ["ed25519"] } } }), &[&ada]).unwrap();
    assert!(!t.check(&payload, NS_APPROVE, &by_old, None, false).ok);
    assert!(t.check_stored(&payload, NS_APPROVE, &by_old, None).ok, "retired, not distrusted: stored signatures stay valid");

    // Requiring post-quantum: Ada's hybrid and the hybrid agent keep working.
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "requirePostQuantum": true, "retired": ["ed25519"] } } }), &[&ada]).unwrap();
    assert!(t.check(&payload, NS_APPROVE, &sign(&ci, &payload, NS_APPROVE), None, false).ok);
    assert!(t.policy.algorithms.as_ref().unwrap().require_post_quantum);
}

#[test]
fn a_distrusted_algorithm_stops_counting_even_for_stored_signatures_but_a_hybrid_with_it_holds() {
    let ada = hybrid("human:ada", 7);
    let mut t = root(&[&ada], json!({}));
    let old = SoftwareSigner::new("agent:old", ed(8));
    apply(&mut t, json!({ "op": "enroll", "key": key_of(&old, "agent") }), &[&ada, &old]).unwrap();
    let payload = json!({ "x": 1 });
    let by_old = sign(&old, &payload, NS_APPROVE);
    assert!(t.check_stored(&payload, NS_APPROVE, &by_old, None).ok);
    // Ed25519 is broken, say. Ada's hybrid key stays: its ML-DSA part still holds.
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "distrusted": ["ed25519"] } } }), &[&ada]).unwrap();
    let c = t.check_stored(&payload, NS_APPROVE, &by_old, None);
    assert!(!c.ok && c.error.as_deref().unwrap_or_default().contains("distrusts"), "{:?}", c.error);
    assert!(t.check(&payload, NS_APPROVE, &sign(&ada, &payload, NS_APPROVE), None, false).ok);
    // Trust entries after it are signed by Ada's hybrid as before.
    apply(&mut t, json!({ "op": "revoke", "keyId": old.key_id(), "reason": "ed25519 distrusted" }), &[&ada]).unwrap();
    // A whole hybrid can be distrusted by its own name, but not while it is all the people have.
    assert!(
        apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "distrusted": ["ed25519", "ed25519+mldsa65"] } } }), &[&ada])
            .unwrap_err()
            .contains("leaves 0")
    );
}

#[test]
fn hub_keys_are_hybrid_when_made_now_and_ed25519_ones_still_load() {
    let dir = std::env::temp_dir().join(format!("shadow-agility-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let k = load_hub_key(&dir).unwrap();
    assert!(k.created && k.public.starts_with("ed25519+mldsa65:"), "{}", k.public);
    assert!(parse_hub_key(&k.public).unwrap().mldsa65.is_some());
    let again = load_hub_key(&dir).unwrap();
    assert_eq!(again.public, k.public);
    let rec = json!({ "v": 2, "env": "prod", "seq": 1 });
    let mut signed = rec.clone();
    signed["hub"] = k.sign(&rec);
    verify_hub(&signed, &k.public).unwrap();
    // A Hub made before keeps its Ed25519 key: only hub-key.pem in its directory.
    std::fs::remove_file(dir.join(shadow_deploy::hub::HUB_PQ_FILE)).unwrap();
    let old = load_hub_key(&dir).unwrap();
    assert!(old.public.starts_with("ed25519:") && !old.created);
    let mut by_old = rec.clone();
    by_old["hub"] = old.sign(&rec);
    verify_hub(&by_old, &old.public).unwrap();
    assert!(verify_hub(&signed, &old.public).is_err());
    let _ = std::fs::remove_dir_all(&dir);
    assert!(parse_hub_key("ed25519+mldsa65:abc.def").is_err());
    assert!(parse_hub_key("mldsa65:abc").is_err());
    let _ = HubKey::from_key(ed(9));
}
