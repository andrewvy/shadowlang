//! The platform's builtins (`Signing.*`, `Sshsig.verify`, `Trust.*`, `Records.*`) answer exactly
//! what servers and the CLI decide: over the frozen environment corpus (records and trust logs
//! as recorded), and over a Hub signature made by today's `HubKey`.

use crate::agility::{apply, ed, hybrid, key_of, root};
use serde_json::{Value as J, json};
use shadow_codebase::Codebase;
use shadow_deploy::env::verify_record_sig;
use shadow_deploy::records::{EnvRecord, NS_RECORD, record_hash};
use shadow_deploy::{HubKey, Sign, SignedEntry, SoftwareSigner, Trust, hub_bytes, pub_key_path, sign_payload, verify_hub};
use shadow_runtime::Value;
use shadow_store::{MemoryStore, ObjectStore};
use std::sync::Arc;

fn corpus() -> J {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/envs.json");
    serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap()
}

fn call(name: &str, args: &[Value]) -> Value {
    shadow_deploy::platform::install();
    shadow_runtime::platform::get().unwrap().call(name, args).unwrap_or_else(|| panic!("{name} is not a platform builtin")).unwrap()
}

fn jv(j: &J) -> Value {
    Value::Json(Arc::new(j.clone()))
}

fn opt(s: Option<&str>) -> Value {
    Value::opt(s.map(Value::text))
}

fn secret(s: &str) -> Value {
    Value::Secret(Arc::new(Value::text(s)))
}

fn result(v: &Value) -> Result<Value, String> {
    match v {
        Value::Ctor(c) if &*c.c == "Ok" => Ok(c.a.first().cloned().unwrap_or(Value::Unit)),
        Value::Ctor(c) if &*c.c == "Err" => Err(c.a[0].as_str().unwrap().to_string()),
        _ => panic!("not a Result"),
    }
}

/// A world's trust log, as a store service would read it (trust/000000, trust/000001, ..).
fn trust_log(objects: &serde_json::Map<String, J>) -> Vec<J> {
    let mut keys: Vec<&String> = objects.keys().filter(|k| k.starts_with("trust/")).collect();
    keys.sort();
    keys.iter().map(|k| serde_json::from_str(objects[*k].as_str().unwrap()).unwrap()).collect()
}

#[tokio::test]
async fn records_and_trust_logs_check_as_servers_check_them() {
    let mut checked = 0;
    for w in corpus()["worlds"].as_array().unwrap() {
        let objects = w["objects"].as_object().unwrap();
        let mem = MemoryStore::new();
        for (k, v) in objects {
            mem.put_if_absent(k, v.as_str().unwrap()).await.unwrap();
        }
        let store: Arc<dyn ObjectStore> = Arc::new(mem);
        let pinned = w["trustRoot"].as_str();
        let log = trust_log(objects);
        let log_v = Value::list(log.iter().map(jv).collect());
        let trust = Trust::load(store.as_ref(), pinned).await.unwrap();
        match &trust {
            Some(t) => {
                let s = result(&call("Trust.verify", &[log_v.clone(), opt(pinned)])).unwrap();
                let Value::Json(s) = s else { panic!() };
                assert_eq!((s["root"].as_str(), s["seq"].as_i64(), s["head"].as_str()), (Some(t.root.as_str()), Some(t.seq), Some(t.head.as_str())));
                assert_eq!(s["humans"], json!(t.human_principals()));
                // Another pinned root, a log missing its root, or a damaged entry are refused.
                assert!(
                    result(&call("Trust.verify", &[log_v.clone(), opt(Some("sh1_00000000000000000000000000000000"))])).unwrap_err().contains("pinned root")
                );
                assert!(result(&call("Trust.verify", &[Value::list(log.iter().skip(1).map(jv).collect()), opt(pinned)])).is_err());
                let mut bad = log.clone();
                bad.last_mut().unwrap()["entry"]["time"] = json!("2030-01-01T00:00:00.000Z");
                assert!(result(&call("Trust.verify", &[Value::list(bad.iter().map(jv).collect()), opt(pinned)])).is_err());
            }
            None => assert!(result(&call("Trust.verify", &[log_v.clone(), opt(pinned)])).is_err(), "an empty log"),
        }
        let cb = Codebase::new(store.clone());
        for k in objects.keys().filter(|k| k.starts_with("refs/env/")) {
            let j: J = serde_json::from_str(objects[k].as_str().unwrap()).unwrap();
            let rec: EnvRecord = serde_json::from_value(j.clone()).unwrap();
            let path = call("Records.keyPath", &[jv(&j)]).as_str().unwrap().to_string();
            let published = store.get(&path).await.unwrap().map(|o| o.body);
            let theirs = verify_record_sig(&cb, trust.as_ref(), &rec).await;
            let ours = result(&call("Records.verify", &[jv(&j), log_v.clone(), opt(pinned), opt(published.as_deref())])).map(|_| ());
            assert_eq!(ours, theirs, "{} {k}", w["name"]);
            assert!(ours.is_ok(), "{} {k}: {ours:?}", w["name"]);
            assert_eq!(call("Records.hash", &[jv(&j)]).as_str(), Some(record_hash(&rec).as_str()));
            // A changed record no longer verifies, either way.
            let mut changed = j.clone();
            changed["seq"] = json!(rec.seq + 7);
            let rec2: EnvRecord = serde_json::from_value(changed.clone()).unwrap();
            let ours = result(&call("Records.verify", &[jv(&changed), log_v.clone(), opt(pinned), opt(published.as_deref())])).map(|_| ());
            assert!(ours.is_err() && verify_record_sig(&cb, trust.as_ref(), &rec2).await.is_err(), "{k}");
            checked += 1;
        }
    }
    assert!(checked >= 4, "the corpus has records ({checked})");
}

/// Servers read a record's key from the store, and code gets it as a value. The rest is one check.
#[tokio::test]
async fn a_record_checks_the_same_whatever_key_signed_it() {
    let world = &corpus()["worlds"][0]["objects"];
    let stored = world.as_object().unwrap().iter().find(|(k, _)| k.starts_with("refs/env/")).unwrap().1;
    let made_by = |s: &SoftwareSigner| {
        let mut rec: EnvRecord = serde_json::from_str(stored.as_str().unwrap()).unwrap();
        (rec.v, rec.signer, rec.key_id, rec.sig, rec.hub) = (2, s.principal().into(), Some(s.key_id().into()), J::Null, None);
        rec.sig = sign_payload(s, &rec.unsigned(), NS_RECORD).unwrap().to_value();
        rec
    };
    // Its record, checked both ways, with what is published in the place of its key.
    let check = async |t: &Trust, s: &SoftwareSigner, published: Option<&SoftwareSigner>| {
        let rec = made_by(s);
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        if let Some(p) = published {
            store.put_if_absent(&pub_key_path(s.key_id()), p.public_key()).await.unwrap();
        }
        let theirs = verify_record_sig(&Codebase::new(store), Some(t), &rec).await;
        let log = t.log.iter().map(|e| jv(&json!({ "entry": e.entry, "sigs": e.sigs }))).collect();
        let args = [jv(&rec.to_value()), Value::list(log), opt(None), opt(published.map(|p| p.public_key()))];
        assert_eq!(result(&call("Records.verify", &args)).map(|_| ()), theirs);
        theirs.err().unwrap_or_default()
    };
    let (ada, old, new) = (hybrid("human:ada", 3), SoftwareSigner::new("agent:old", ed(4)), hybrid("agent:new", 5));
    let mut t = root(&[&ada], json!({}));
    // Nobody enrolled them: what is published says.
    assert_eq!((check(&t, &new, Some(&new)).await, check(&t, &old, Some(&old)).await), Default::default());
    assert!(check(&t, &new, None).await.contains("neither enrolled nor published"));
    assert!(check(&t, &new, Some(&old)).await.contains("neither enrolled nor published"));
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "distrusted": ["ed25519"] } } }), &[&ada]).unwrap();
    assert!(check(&t, &old, Some(&old)).await.contains("distrusts"));
    assert_eq!(check(&t, &new, Some(&new)).await, "");
    // An enrolled key, and what it signed before its algorithm was retired.
    let mut t = root(&[&ada], json!({}));
    apply(&mut t, json!({ "op": "enroll", "key": key_of(&old, "agent") }), &[&ada, &old]).unwrap();
    assert_eq!(check(&t, &old, None).await, "");
    apply(&mut t, json!({ "op": "policy", "policy": { "algorithms": { "retired": ["ed25519"] } } }), &[&ada]).unwrap();
    assert_eq!(check(&t, &old, None).await, "");
}

#[test]
fn hub_signatures_are_todays() {
    let pem = shadow_deploy::keys::write_pem_key(&shadow_deploy::keys::generate_key()).unwrap();
    let key = HubKey::from_key(shadow_deploy::keys::read_pem_key(&pem).unwrap());
    let rec = json!({ "v": 2, "env": "prod", "seq": 3, "b": [1, 2], "a": "x", "hub": { "key": "old", "sig": "old" } });
    // What a store service written in Shadowlang does: sign "shadowlang-hub\n" ++ Json.canonical(Json.without(rec, "hub")).
    let mut without = rec.clone();
    without.as_object_mut().unwrap().remove("hub");
    let bytes = format!("shadowlang-hub\n{}", shadow_core::canonical(&without)).into_bytes();
    assert_eq!(bytes, hub_bytes(&rec));
    let sig = result(&call("Signing.sign", &[secret(&pem), Value::Bytes(Arc::new(bytes.clone()))])).unwrap();
    let public = result(&call("Signing.publicKey", &[secret(&pem)])).unwrap();
    assert_eq!(public.as_str(), Some(key.public.as_str()));
    // ed25519 is deterministic: the same signature HubKey::sign makes, and verify_hub accepts it.
    assert_eq!(json!({ "key": public.as_str(), "sig": sig.as_str() }), key.sign(&rec));
    let mut signed = rec.clone();
    signed["hub"] = key.sign(&rec);
    assert!(verify_hub(&signed, &key.public).is_ok());
    let good = call("Signing.verify", &[public.clone(), Value::Bytes(Arc::new(bytes.clone())), sig.clone()]);
    let bad = call("Signing.verify", &[public, Value::Bytes(Arc::new(b"other".to_vec())), sig]);
    assert!(good.truthy() && !bad.truthy());
    assert!(result(&call("Signing.sign", &[secret("not a key"), Value::Bytes(Arc::new(vec![]))])).is_err());
}

#[test]
fn sshsig_and_trust_signatures() {
    use shadow_deploy::keys::{Sign, SoftwareSigner, sign_payload};
    let signer = SoftwareSigner::new("human:ann", shadow_deploy::keys::generate_key());
    let pem = shadow_deploy::keys::write_pem_key(signer.signing_key()).unwrap();
    // Signing.sshsig signs as `shadow`'s software keys do; Sshsig.verify checks it.
    let armored = result(&call("Signing.sshsig", &[secret(&pem), Value::Bytes(Arc::new(b"hello".to_vec())), Value::text("ns-a")])).unwrap();
    let ok = call("Sshsig.verify", &[armored.clone(), Value::Bytes(Arc::new(b"hello".to_vec())), Value::text("ns-a"), Value::text(signer.public_key())]);
    assert_eq!(result(&ok).unwrap().as_str(), Some(signer.key_id()));
    let other_ns = call("Sshsig.verify", &[armored, Value::Bytes(Arc::new(b"hello".to_vec())), Value::text("ns-b"), Value::text(signer.public_key())]);
    assert!(result(&other_ns).is_err());

    // A development root with Ann's key: her signature over an approval checks against the log.
    let key = json!({ "keyId": signer.key_id(), "principal": "human:ann", "kind": "human", "ssh": signer.public_key(), "presence": "none" });
    let entry = json!({ "v": 1, "seq": 0, "prev": null, "time": "2026-12-19T00:00:00.000Z", "by": "human:ann", "op": "root", "keys": [key],
                        "policy": { "threshold": 1, "requireUV": false, "unenrolled": "relaxed", "approvalTtlMinutes": 60 }, "dev": true });
    let root_sig = sign_payload(&signer, &entry, shadow_deploy::NS_TRUST).unwrap().to_value();
    let log = Value::list(vec![jv(&json!({ "entry": entry, "sigs": [root_sig] }))]);
    let t = Trust::from_root(SignedEntry { entry: entry.clone(), sigs: vec![] });
    assert!(t.is_err(), "a root needs its signatures");
    let payload = json!({ "request": "r1", "env": "prod" });
    let sig = sign_payload(&signer, &payload, shadow_deploy::NS_APPROVE).unwrap().to_value();
    let who =
        result(&call("Trust.checkSig", &[log.clone(), opt(None), jv(&payload), Value::text(shadow_deploy::NS_APPROVE), jv(&sig), Value::Int(0)])).unwrap();
    let Value::Json(who) = who else { panic!() };
    assert_eq!((who["principal"].as_str(), who["human"].as_bool()), (Some("human:ann"), Some(true)));
    let wrong_ns = call("Trust.checkSig", &[log.clone(), opt(None), jv(&payload), Value::text(shadow_deploy::NS_TRUST), jv(&sig), Value::Int(0)]);
    assert!(result(&wrong_ns).is_err());
    let other = json!({ "request": "r2", "env": "prod" });
    assert!(result(&call("Trust.checkSig", &[log, opt(None), jv(&other), Value::text(shadow_deploy::NS_APPROVE), jv(&sig), Value::Int(0)])).is_err());
}

#[test]
fn new_keys_are_hybrid() {
    shadow_deploy::platform::install();
    let pem = shadow_runtime::platform::get().unwrap().key_from_seed([7; 32]).unwrap();
    assert!(pem.contains("-----BEGIN PRIVATE KEY-----") && pem.contains("-----BEGIN MLDSA65 SEED-----"), "{pem}");
    let public = result(&call("Signing.publicKey", &[secret(&pem)])).unwrap();
    let public = public.as_str().unwrap().to_string();
    assert!(public.starts_with("ed25519+mldsa65:") && shadow_deploy::hub::parse_hub_key(&public).is_ok(), "{public}");
    // The same seed makes the same key.
    let again = shadow_runtime::platform::get().unwrap().key_from_seed([7; 32]).unwrap();
    assert_eq!(pem, again);

    let msg = || Value::Bytes(Arc::new(b"hello".to_vec()));
    let sig = result(&call("Signing.sign", &[secret(&pem), msg()])).unwrap();
    let sig = sig.as_str().unwrap().to_string();
    let (ed, pq) = sig.split_once('.').expect("two parts");
    let verify = |k: &str, m: &[u8], s: &str| call("Signing.verify", &[Value::text(k), Value::Bytes(Arc::new(m.to_vec())), Value::text(s)]).truthy();
    assert!(verify(&public, b"hello", &sig));
    assert!(!verify(&public, b"other", &sig));
    // Each part alone, or with the other part from another message, is refused.
    let other = result(&call("Signing.sign", &[secret(&pem), Value::Bytes(Arc::new(b"other".to_vec()))])).unwrap();
    let (ed2, pq2) = other.as_str().unwrap().split_once('.').unwrap();
    assert!(!verify(&public, b"hello", ed));
    assert!(!verify(&public, b"hello", &format!("{ed}.{pq2}")));
    assert!(!verify(&public, b"hello", &format!("{ed2}.{pq}")));
    // The Ed25519 half doesn't pass as a plain Ed25519 signature of the same bytes.
    let ed_only = format!("ed25519:{}", public["ed25519+mldsa65:".len()..].split_once('.').unwrap().0);
    assert!(!verify(&ed_only, b"hello", ed));

    // What isn't a key at all signed nothing, whatever it says.
    for key in ["".to_string(), "ü".repeat(60), format!("{}{}", "k".repeat(39), "ü".repeat(20)), format!("ed25519:{}", "é".repeat(40)), "👩‍👩‍👧".repeat(9)]
    {
        assert!(!verify(&key, b"hello", &sig), "{key}");
        let root =
            json!({ "entry": { "v": 1, "op": "root", "seq": 0, "keys": [{ "keyId": "k", "principal": "ada", "kind": "human", "pq": key }] }, "sigs": [] });
        assert!(result(&call("Trust.verify", &[Value::list(vec![jv(&root)]), opt(None)])).is_err(), "{key}");
    }

    // Ed25519-only keys made before still sign and verify as they did.
    let old = shadow_deploy::keys::write_pem_key(&shadow_deploy::keys::generate_key()).unwrap();
    let old_public = result(&call("Signing.publicKey", &[secret(&old)])).unwrap();
    assert!(old_public.as_str().unwrap().starts_with("ed25519:"));
    let old_sig = result(&call("Signing.sign", &[secret(&old), msg()])).unwrap();
    assert!(!old_sig.as_str().unwrap().contains('.'));
    assert!(verify(old_public.as_str().unwrap(), b"hello", old_sig.as_str().unwrap()));

    // Signing.sshsig signs with the Ed25519 half.
    let ed_key = shadow_deploy::keys::read_pem_key(pem.split("-----BEGIN MLDSA65 SEED-----").next().unwrap().trim()).unwrap();
    let ssh = result(&call("Signing.sshsig", &[secret(&pem), msg(), Value::text("ns")])).unwrap();
    assert_eq!(ssh.as_str(), Some(shadow_deploy::sshsig::sign_software(&ed_key, b"hello", "ns").as_str()));
    // A broken seed block is refused.
    let broken = pem.replace("-----END MLDSA65 SEED-----", "");
    assert!(result(&call("Signing.publicKey", &[secret(&broken)])).is_err());
}
