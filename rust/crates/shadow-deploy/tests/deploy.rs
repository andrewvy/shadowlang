//! The deploy corpus (rust/corpus/deploy.json, frozen): keys, SSHSIG, passkeys, trust
//! logs and Hub signatures must read and check exactly as recorded.

use serde_json::{Value, json};
use shadow_deploy::keys::{Sign, SoftwareSigner, read_pem_key, write_pem_key};
use shadow_deploy::sshsig::{parse_public_key, verify_sshsig};
use shadow_deploy::trust::{NS_APPROVE, NS_TRUST, Trust, signed_bytes};
use shadow_deploy::util::b64_decode_lenient;
use shadow_deploy::webauthn::{Assertion, Registration, verify_assertion, verify_registration};
use shadow_deploy::{HubKey, KeyEnv, env_allows, env_of_key, verify_hub};
use shadow_store::{MemoryStore, ObjectStore};

fn corpus() -> Value {
    let p = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/deploy.json");
    serde_json::from_str(&std::fs::read_to_string(p).expect("rust/corpus/deploy.json (a frozen fixture, see rust/corpus/README.md)")).unwrap()
}

fn s(v: &Value) -> &str {
    v.as_str().unwrap()
}

#[test]
fn software_keys_sign_byte_for_byte() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    let payloads = c["payloads"].as_array().unwrap();
    for k in c["softKeys"].as_array().unwrap() {
        let key = read_pem_key(s(&k["pem"])).unwrap();
        assert_eq!(write_pem_key(&key).unwrap(), s(&k["pem"]), "PEM written back differs");
        let signer = SoftwareSigner::new(s(&k["principal"]), key);
        assert_eq!(signer.key_id, s(&k["keyId"]));
        assert_eq!(signer.public_key, s(&k["publicKey"]));
        for (i, (p, want)) in payloads.iter().zip(k["sigs"].as_array().unwrap()).enumerate() {
            let ns = if i % 2 == 1 { NS_APPROVE } else { NS_TRUST };
            let got = signer.sign(&signed_bytes(p), ns).unwrap();
            assert_eq!(got.to_value()["sig"], *want, "signature {i} of {}", s(&k["principal"]));
        }
        let path = shadow_deploy::pub_key_path(&signer.key_id);
        assert_eq!(c["published"][&path], json!(format!("{}\n", signer.public_key)));
    }
}

#[test]
fn sshsig_verdicts() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    for k in c["publicKeys"].as_array().unwrap() {
        match parse_public_key(s(&k["line"])) {
            Ok(p) => {
                assert_eq!(p.key_id, s(&k["keyId"]));
                assert_eq!(p.key_type, s(&k["type"]));
                assert_eq!(p.hardware, k["hardware"].as_bool().unwrap());
                assert_eq!(p.text, s(&k["text"]));
            }
            Err(e) => assert_eq!(json!(e), k["error"], "{}", k["line"]),
        }
    }
    for case in c["sshsig"].as_array().unwrap() {
        let expected = case["expected"].as_str().map(|l| parse_public_key(l).unwrap());
        let r = verify_sshsig(s(&case["sig"]), &b64_decode_lenient(s(&case["message"])), s(&case["namespace"]), expected.as_ref());
        let got = json!({
            "ok": r.ok, "error": r.error, "present": r.present, "verified": r.verified,
            "counter": r.counter, "keyId": r.key.map(|k| k.key_id),
        });
        assert_eq!(got, case["result"], "case {}", case["name"]);
    }
}

#[test]
fn passkeys() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = &corpus()["webauthn"];
    let reg: Registration = serde_json::from_value(c["registration"].clone()).unwrap();
    let origins: Vec<String> = serde_json::from_value(c["origins"].clone()).unwrap();
    let ch = b64_decode_lenient(s(&c["challenge"]));
    let (cred, flags) = verify_registration(&reg, &ch, s(&c["rpId"]), &origins).unwrap();
    assert_eq!(serde_json::to_value(&cred).unwrap(), c["cred"]);
    assert_eq!(json!(flags), c["flags"]);
    assert_eq!(json!(verify_registration(&reg, &ch, "other.test", &origins).err()), c["wrongRp"]);
    assert_eq!(json!(verify_registration(&reg, &ch, s(&c["rpId"]), &["https://elsewhere.test".to_string()]).err()), c["wrongOrigin"]);
    for a in c["assertions"].as_array().unwrap() {
        let asr: Assertion = serde_json::from_value(a["assertion"].clone()).unwrap();
        let r = verify_assertion(&asr, &cred, &b64_decode_lenient(s(&a["challenge"])));
        let got = json!({"ok": r.ok, "error": r.error, "present": r.present, "verified": r.verified, "counter": r.counter});
        assert_eq!(got, a["result"], "assertion {}", a["name"]);
    }
}

async fn store_of(objects: &Value) -> MemoryStore {
    let st = MemoryStore::new();
    for (k, v) in objects.as_object().unwrap() {
        st.put_if_absent(k, s(v)).await.unwrap();
    }
    st
}

fn describe(t: &Trust) -> Value {
    json!({
        "root": t.root, "head": t.head, "seq": t.seq, "dev": t.dev,
        "policy": t.policy,
        "keys": t.keys.values().collect::<Vec<_>>(),
        "revoked": t.revoked.iter().map(|(id, (k, why))| json!({"id": id, "principal": k.principal, "reason": why})).collect::<Vec<_>>(),
        "envs": t.envs, "hubKey": t.hub_key, "humans": t.human_principals(),
    })
}

/// The corpus writes whole-number floats like 30 as 30; serde writes 30.0.
fn norm(v: &Value) -> Value {
    match v {
        Value::Number(n) if n.is_f64() && n.as_f64().unwrap().fract() == 0.0 => json!(n.as_f64().unwrap() as i64),
        Value::Array(a) => Value::Array(a.iter().map(norm).collect()),
        Value::Object(m) => Value::Object(m.iter().map(|(k, x)| (k.clone(), norm(x))).collect()),
        x => x.clone(),
    }
}

#[tokio::test]
async fn trust_logs() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = corpus();
    for log in c["trust"].as_array().unwrap() {
        let name = s(&log["name"]);
        let st = store_of(&log["objects"]).await;
        let r = Trust::load(&st, log["pinned"].as_str()).await;
        if let Some(want) = log.get("error") {
            let got = r.err().map(|e| e.message()).unwrap_or_default();
            assert_eq!(got, s(want).replace("1 human signature(s) ", "1 human signature "), "log {name}");
            continue;
        }
        let t = r.unwrap().unwrap();
        assert_eq!(norm(&describe(&t)), norm(&log["state"]), "log {name}");
        if let Some(a) = log.get("approval") {
            let sigs = a["sigs"].as_array().unwrap();
            let (humans, problems) = t.humans_who_signed(&a["payload"], NS_APPROVE, sigs, Some(shadow_deploy::util::now_ms()));
            assert_eq!(json!(humans), a["humans"], "{name} humans");
            assert_eq!(json!(problems), a["problems"], "{name} problems");
            for (sig, want) in sigs.iter().zip(a["checks"].as_array().unwrap()) {
                let c = t.check(&a["payload"], NS_APPROVE, sig, Some(shadow_deploy::util::now_ms()), false);
                let got = json!({"ok": c.ok, "error": c.error, "human": c.human, "present": c.present, "verified": c.verified, "principal": c.key.map(|k| k.principal)});
                assert_eq!(got, *want, "{name} check of {sig}");
            }
        }
        for m in log.get("maySign").and_then(Value::as_array).into_iter().flatten() {
            let r = t.may_sign(s(&m["key"]), s(&m["env"]));
            assert_eq!(json!({"ok": r.is_ok(), "why": r.err()}), json!({"ok": m["ok"], "why": m["why"]}), "{name} maySign {m}");
        }
    }
}

#[test]
fn hub_signatures() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let c = &corpus()["hub"];
    let k = HubKey::from_key(read_pem_key(s(&c["pem"])).unwrap());
    assert_eq!(k.public, s(&c["pub"]));
    let mut signed = c["record"].clone();
    signed["hub"] = k.sign(&c["record"]);
    assert_eq!(signed, c["signed"], "ed25519 is deterministic, so the Hub signature is byte-identical");
    for ch in c["checks"].as_array().unwrap() {
        let r = verify_hub(&ch["record"], &k.public);
        assert_eq!(json!({"ok": r.is_ok(), "why": r.err()}), json!({"ok": ch["ok"]["ok"], "why": ch["ok"].get("why")}), "{}", ch["record"]);
    }
    for e in c["envOfKey"].as_array().unwrap() {
        let key = s(&e["key"]);
        let got = match env_of_key(key) {
            KeyEnv::None => Value::Null,
            KeyEnv::Any => json!("*"),
            KeyEnv::Env(x) => json!(x),
        };
        assert_eq!(got, e["env"], "envOfKey {key}");
        assert_eq!(json!(env_allows(Some(&["prod".to_string()]), key)), e["prod"], "envAllows {key}");
    }
}
