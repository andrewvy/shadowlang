//! The platform's checks as Shadowlang builtins (`shadow_runtime::platform`): hybrid, Ed25519 and SSHSIG
//! signatures with keys kept in `Secret`s, the trust log, and environment records, exactly as
//! servers and the CLI check them.
//!
//! | Builtin | Answers |
//! | --- | --- |
//! | `Signing.publicKey(key)` | `ed25519+mldsa65:<ed25519>.<mldsa65>` (base64url) of a hybrid key, `ed25519:<base64url>` of an older Ed25519-only PEM key |
//! | `Signing.sign(key, bytes)` | the signature, base64url: `<ed25519>.<mldsa65>` for a hybrid key (both parts over [`HYBRID_PREFIX`] ‖ bytes), the plain Ed25519 signature for an older key |
//! | `Signing.verify(publicKey, bytes, sig)` | whether it checks (a hybrid only if both parts do) |
//! | `Signing.sshsig(key, bytes, namespace)` | an armored SSHSIG (SSHSIG has no post-quantum form yet, so a hybrid key signs with its Ed25519 half) |
//! | `Sshsig.verify(sig, bytes, namespace, publicKeyLine)` | the key id, or why not |
//! | `Trust.verify(log, pinnedRoot)` | a summary of the replayed log, or why it is refused |
//! | `Trust.checkSig(log, pinnedRoot, payload, namespace, sig, now)` | who signed, or why not |
//! | `Records.verify(record, log, pinnedRoot, publishedKey)` | `Ok(())`, or why the signature fails |
//! | `Records.keyPath(record)` | where its signer's public key is published |
//! | `Records.hash(record)` | its hash (the next record's `prev`) |
//!
//! `Signing.newKey` makes hybrid keys, Ed25519 and ML-DSA-65: the Ed25519 PKCS#8 PEM, then an
//! `MLDSA65 SEED` block holding the ML-DSA-65 seed. Ed25519-only keys made before keep working.

use crate::keys::{pub_key_path, read_pem_key, write_pem_key};
use crate::records::{EnvRecord, NS_RECORD, record_hash};
use crate::sshsig::{parse_public_key, sign_software, verify_sshsig};
use crate::trust::{Signature, SignedEntry, Trust, parse_signature, signed_bytes};
use crate::util::{b64_decode_lenient, b64url, now_ms};
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use serde_json::{Value as J, json};
use shadow_runtime::value::Value;
use shadow_webauthn::algs::ED25519_MLDSA65;
use shadow_webauthn::mldsa::{self, Level};
use std::sync::Arc;

/// Plug these checks into the runtime for this process (idempotent).
pub fn install() {
    shadow_runtime::platform::install(Arc::new(Checks));
}

struct Checks;

fn ok(v: Value) -> Value {
    Value::ctor("Ok", vec![v])
}

fn refused(why: impl Into<String>) -> Value {
    Value::ctor("Err", vec![Value::text(why.into())])
}

fn text(a: &[Value], i: usize) -> &str {
    a.get(i).and_then(|v| v.as_str()).unwrap_or_default()
}

fn bytes(a: &[Value], i: usize) -> &[u8] {
    match a.get(i) {
        Some(Value::Bytes(b)) => b,
        _ => &[],
    }
}

fn json(a: &[Value], i: usize) -> J {
    match a.get(i) {
        Some(Value::Json(j)) => (**j).clone(),
        Some(v) => shadow_runtime::value::to_json(v),
        None => J::Null,
    }
}

fn opt_text(a: &[Value], i: usize) -> Option<String> {
    match a.get(i) {
        Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().and_then(|v| v.as_str()).map(str::to_string),
        _ => None,
    }
}

/// Both parts of a hybrid `Signing.sign` signature sign this prefix and then the bytes, so
/// neither part passes as a plain Ed25519 or ML-DSA-65 signature of the same bytes (the
/// `ed25519+mldsa65` scheme `Crypto.verify` checks).
pub const HYBRID_PREFIX: &[u8] = b"shadowlang ed25519+mldsa65\0";

const SEED_BEGIN: &str = "-----BEGIN MLDSA65 SEED-----";
const SEED_END: &str = "-----END MLDSA65 SEED-----";

/// A key kept in a `Secret`: Ed25519, and the ML-DSA-65 seed for a hybrid key.
struct SecretKey {
    ed: SigningKey,
    pq: Option<[u8; 32]>,
}

impl SecretKey {
    fn public(&self) -> String {
        let ed = b64url(self.ed.verifying_key().as_bytes());
        match &self.pq {
            Some(seed) => format!("{ED25519_MLDSA65}:{ed}.{}", b64url(&mldsa::public_key(Level::L65, seed))),
            None => format!("ed25519:{ed}"),
        }
    }

    fn sign(&self, msg: &[u8]) -> Result<String, String> {
        match &self.pq {
            None => Ok(b64url(&self.ed.sign(msg).to_bytes())),
            Some(seed) => {
                let m = [HYBRID_PREFIX, msg].concat();
                let pq = mldsa::sign(Level::L65, seed, &m, b"")?;
                Ok(format!("{}.{}", b64url(&self.ed.sign(&m).to_bytes()), b64url(&pq)))
            }
        }
    }
}

/// The PEM text `Signing.newKey` keeps: the Ed25519 PKCS#8 key, then the ML-DSA-65 seed. The
/// seed comes from the same 32 bytes through SHA-256 under its own label, so the two halves
/// never share key material.
pub fn hybrid_key_pem(seed: &[u8; 32]) -> Result<String, String> {
    use sha2::Digest as _;
    let ed = write_pem_key(&SigningKey::from_bytes(seed)).map_err(|e| e.message())?;
    let pq: [u8; 32] = sha2::Sha256::new().chain_update(b"shadowlang Signing.newKey mldsa65\0").chain_update(seed).finalize().into();
    Ok(format!("{}\n{SEED_BEGIN}\n{}\n{SEED_END}\n", ed.trim_end(), b64url(&pq)))
}

fn secret_key(a: &[Value], i: usize) -> Result<SecretKey, String> {
    if let Some(n) = a.get(i).and_then(Value::env_secret_name) {
        return Err(format!("secret {n} is sealed to the environment for requests and HMAC, not as a signing key"));
    }
    let text = match a.get(i) {
        Some(Value::Secret(v)) => v.as_str().unwrap_or_default(),
        _ => return Err("expected a Secret<Text> holding a key".into()),
    };
    let (pem, pq) = match text.split_once(SEED_BEGIN) {
        None => (text, None),
        Some((pem, rest)) => {
            let seed = rest.split_once(SEED_END).map(|(s, _)| s).ok_or("the key's MLDSA65 SEED block is not closed")?;
            (pem, Some(crate::hub::read_pq_seed(seed).map_err(|e| e.message())?))
        }
    };
    Ok(SecretKey { ed: read_pem_key(pem.trim()).map_err(|e| e.message())?, pq })
}

/// Whether `sig` is `public`'s signature of `msg`: Ed25519 for `ed25519:` keys, both parts for
/// `ed25519+mldsa65:` keys.
fn verify_signature(public: &str, msg: &[u8], sig: &str) -> bool {
    let ed_ok = |key: &VerifyingKey, m: &[u8], s: &str| {
        <[u8; 64]>::try_from(b64_decode_lenient(s).as_slice()).is_ok_and(|a| key.verify_strict(m, &ed25519_dalek::Signature::from_bytes(&a)).is_ok())
    };
    let Ok(k) = crate::hub::parse_hub_key(public) else { return false };
    match k.mldsa65 {
        None => !sig.contains('.') && ed_ok(&k.ed25519, msg, sig),
        Some(pq) => {
            let Some((a, b)) = sig.split_once('.') else { return false };
            let m = [HYBRID_PREFIX, msg].concat();
            let classical = ed_ok(&k.ed25519, &m, a);
            let quantum = mldsa::verify(Level::L65, &pq, &m, b"", &b64_decode_lenient(b));
            classical & quantum
        }
    }
}

/// The log as entries, in order.
fn entries(a: &[Value], i: usize) -> Result<Vec<SignedEntry>, String> {
    let list = a.get(i).and_then(|v| v.as_list()).unwrap_or_default();
    list.iter()
        .enumerate()
        .map(|(n, v)| {
            let j = match v {
                Value::Json(j) => (**j).clone(),
                other => shadow_runtime::value::to_json(other),
            };
            serde_json::from_value::<SignedEntry>(j).map_err(|_| format!("trust entry {n} is malformed: expected {{entry, sigs}}"))
        })
        .collect()
}

/// Replay a log from its root, against a pinned root. None: an empty log (and nothing pinned).
pub fn replay(log: Vec<SignedEntry>, pinned: Option<&str>) -> Result<Option<Trust>, String> {
    let mut it = log.into_iter();
    let Some(first) = it.next() else {
        return match pinned {
            Some(p) => Err(format!("there is no trust log, but trust root {} is pinned", shadow_core::short_hash(p))),
            None => Ok(None),
        };
    };
    let mut t = Trust::from_root(first).map_err(|e| e.message())?;
    if let Some(p) = pinned {
        // The pin may be in an older hash version (as Trust::load): check it in its own, keep its spelling.
        if !shadow_core::hash::hashes_to(p, &t.log[0].entry) {
            return Err(format!(
                "the trust root {} is not the pinned root {}; refusing to trust it",
                shadow_core::short_hash(&t.root),
                shadow_core::short_hash(p)
            ));
        }
        t.root = p.to_string();
    }
    for se in it {
        t.apply(se).map_err(|e| e.message())?;
    }
    Ok(Some(t))
}

fn summary(t: &Trust) -> J {
    let keys: Vec<J> = t.keys.values().map(|k| json!({ "keyId": k.key_id, "principal": k.principal, "kind": k.kind })).collect();
    let revoked: Vec<J> = t.revoked.iter().map(|(id, (k, why))| json!({ "keyId": id, "principal": k.principal, "why": why })).collect();
    json!({
        "root": t.root,
        "head": t.head,
        "seq": t.seq,
        "dev": t.dev,
        "hubKey": t.hub_key,
        "humans": t.human_principals(),
        "keys": keys,
        "revoked": revoked,
        "envs": serde_json::to_value(&t.envs).unwrap_or(J::Null),
    })
}

/// An environment record's own signature, as `verify_record_sig` checks it, with the signer's
/// published key (the body at [key_path]) given instead of read from a store.
pub fn verify_record(rec: &EnvRecord, trust: Option<&Trust>, published: Option<&str>) -> Result<(), String> {
    let unsigned = rec.unsigned();
    if rec.v == 1 || rec.sig.is_string() {
        let Some(pem) = published else { return Err(format!("no public key for {}", rec.signer)) };
        use ed25519_dalek::pkcs8::DecodePublicKey;
        let k = VerifyingKey::from_public_key_pem(pem.trim()).map_err(|e| e.to_string())?;
        let sig: [u8; 64] = b64_decode_lenient(rec.sig.as_str().unwrap_or("")).try_into().map_err(|_| "bad signature".to_string())?;
        return k
            .verify_strict(shadow_core::canonical(&unsigned).as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig))
            .map_err(|_| "bad signature".to_string());
    }
    let Ok(sig) = parse_signature(&rec.sig) else { return Err("record names no signing key".into()) };
    let Some(kid) = rec.key_id.as_deref().filter(|k| *k == sig.key_id()) else { return Err("record names no signing key".into()) };
    if let Some(t) = trust {
        if t.keys.contains_key(kid) {
            let c = t.check(&unsigned, NS_RECORD, &rec.sig, Some(now_ms()), false);
            return if c.ok { Ok(()) } else { Err(c.error.unwrap_or_default()) };
        }
        if t.revoked.contains_key(kid) {
            return Err(format!("record signed by revoked key {kid}"));
        }
    }
    let pk = match published {
        Some(body) => parse_public_key(body).ok().filter(|p| p.key_id == kid),
        None => None,
    };
    let Some(pk) = pk else { return Err(format!("key {kid} is neither enrolled nor published")) };
    let Signature::Sshsig { sig, .. } = sig else { return Err("unenrolled keys sign with SSHSIG".into()) };
    let r = verify_sshsig(&sig, &signed_bytes(&unsigned), NS_RECORD, Some(&pk));
    if r.ok { Ok(()) } else { Err(r.error.unwrap_or_default()) }
}

/// Where a record's signer publishes its public key.
pub fn key_path(rec: &EnvRecord) -> String {
    if rec.v == 1 || rec.sig.is_string() {
        return format!("keys/{}.pub", rec.signer);
    }
    pub_key_path(rec.key_id.as_deref().unwrap_or_default())
}

fn record(a: &[Value], i: usize) -> Result<EnvRecord, String> {
    serde_json::from_value(json(a, i)).map_err(|e| format!("not an environment record: {e}"))
}

impl shadow_runtime::platform::Platform for Checks {
    fn key_from_seed(&self, seed: [u8; 32]) -> Result<String, String> {
        hybrid_key_pem(&seed)
    }

    fn call(&self, name: &str, a: &[Value]) -> Option<Result<Value, String>> {
        Some(Ok(match name {
            "Signing.publicKey" => match secret_key(a, 0) {
                Ok(k) => ok(Value::text(k.public())),
                Err(e) => refused(e),
            },
            "Signing.sign" => match secret_key(a, 0).and_then(|k| k.sign(bytes(a, 1))) {
                Ok(sig) => ok(Value::text(sig)),
                Err(e) => refused(e),
            },
            "Signing.verify" => Value::Bool(verify_signature(text(a, 0), bytes(a, 1), text(a, 2))),
            "Signing.sshsig" => match secret_key(a, 0) {
                Ok(k) => ok(Value::text(sign_software(&k.ed, bytes(a, 1), text(a, 2)))),
                Err(e) => refused(e),
            },
            "Sshsig.verify" => match parse_public_key(text(a, 3)) {
                Err(e) => refused(format!("not an OpenSSH public key: {e}")),
                Ok(pk) => {
                    let r = verify_sshsig(text(a, 0), bytes(a, 1), text(a, 2), Some(&pk));
                    if r.ok { ok(Value::text(pk.key_id)) } else { refused(r.error.unwrap_or_else(|| "bad signature".into())) }
                }
            },
            "Trust.verify" => match entries(a, 0).and_then(|log| replay(log, opt_text(a, 1).as_deref())) {
                Ok(Some(t)) => ok(Value::Json(Arc::new(summary(&t)))),
                Ok(None) => refused("the trust log is empty"),
                Err(e) => refused(e),
            },
            "Trust.checkSig" => match entries(a, 0).and_then(|log| replay(log, opt_text(a, 1).as_deref())) {
                Ok(Some(t)) => {
                    let now = a.get(5).and_then(|v| v.as_int());
                    let c = t.check(&json(a, 2), text(a, 3), &json(a, 4), now, false);
                    match (&c.key, c.ok) {
                        (Some(k), true) => {
                            ok(Value::Json(Arc::new(json!({ "keyId": k.key_id, "principal": k.principal, "human": c.human, "present": c.present }))))
                        }
                        _ => refused(c.error.unwrap_or_else(|| "bad signature".into())),
                    }
                }
                Ok(None) => refused("the trust log is empty"),
                Err(e) => refused(e),
            },
            "Records.verify" => {
                let rec = match record(a, 0) {
                    Ok(r) => r,
                    Err(e) => return Some(Ok(refused(e))),
                };
                let trust = match entries(a, 1).and_then(|log| replay(log, opt_text(a, 2).as_deref())) {
                    Ok(t) => t,
                    Err(e) => return Some(Ok(refused(e))),
                };
                match verify_record(&rec, trust.as_ref(), opt_text(a, 3).as_deref()) {
                    Ok(()) => ok(Value::Unit),
                    Err(e) => refused(e),
                }
            }
            "Records.keyPath" => match record(a, 0) {
                Ok(r) => Value::text(key_path(&r)),
                Err(e) => return Some(Err(e)),
            },
            "Records.hash" => match record(a, 0) {
                Ok(r) => Value::text(record_hash(&r)),
                Err(e) => return Some(Err(e)),
            },
            _ => return None,
        }))
    }
}
