//! Secrets sealed to an environment (design doc "Shadowlang: secrets and config", step S2).
//!
//! Each environment has an X-Wing key pair: the hybrid post-quantum KEM that combines X25519
//! with ML-KEM-768 (FIPS 203), draft-connolly-cfrg-xwing-kem. It stays safe if either half is
//! broken, so a ciphertext stored today can't be opened later by a quantum computer ("harvest
//! now, decrypt later"). The public half (1216 bytes) sits in the signed environment record
//! (`config.secretsKey`); the private half (a 32-byte seed) lives only on that environment's
//! servers (`.shadow/env-keys/<env>.key`, or `SHADOW_ENV_KEY`). `shadow secret set`
//! encrypts a value on the person's machine to the public half and stores the ciphertext
//! create-only at `secrets/<env>/<digest>` (`digest_bytes`, so it moves with the hash versions);
//! the record's `config.secrets` maps each name to that digest and the origins it may be sent to.
//! So a store (or a Hub) holds only ciphertext it can't open, and can't swap a ciphertext of its
//! own in either: the signed record pins the digest, and on a strict environment the humans'
//! approval binds it.
//!
//! In the program a secret is a `Secret<Text>` like any other (`Secrets.get("stripeKey")`), but
//! it holds only the secret's name: the value stays in the server's [SecretSet], and the runtime
//! puts it into a request (or an HMAC) only for what the secret allows.
//!
//! Sealing: X-Wing encapsulates a 32-byte shared secret to the environment's key; HKDF-SHA256
//! turns it into an AES-256-GCM key (256-bit keys keep a 128-bit margin against Grover); the
//! associated data binds the environment, the secret's name and the recipient key, so a
//! ciphertext can't be replayed under another name or environment.

use crate::util::count;
use crate::{Result, err, store_err};
use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as B64;
use indexmap::IndexMap;
use rand_core::{OsRng, RngCore};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use shadow_store::ObjectStore;
use std::collections::HashMap;
use x_wing::{Decapsulate, DecapsulationKey, Decapsulator, Encapsulate, EncapsulationKey, Kem, KeyExport, XWingKem};

use crate::records::EnvRecord;

const ALG: &str = "xwing-hkdf-sha256-aes256gcm";
/// How the record names the key's kind, before its base64.
pub const KEY_PREFIX: &str = "xwing:";
const INFO: &[u8] = b"shadowlang secret v1";
/// Where a secret may be used besides outbound requests: signing and verifying (HMAC).
pub const SIGNING: &str = "signing";
/// Largest value `shadow secret set` takes, in bytes.
pub const MAX_VALUE: usize = 64 * 1024;

/// A secret's name: letters, digits and `_`, starting with a letter, up to 64.
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name.chars().next().is_some_and(|c| c.is_ascii_alphabetic())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if ok { Ok(()) } else { Err(err("usage", format!("bad secret name {name:?}: letters, digits and _, starting with a letter, up to 64"))) }
}

/// A new environment key pair: (private seed, public key), both base64.
pub fn generate() -> (String, String) {
    let (sk, pk) = XWingKem::generate_keypair();
    (B64.encode(sk.as_bytes()), B64.encode(pk.to_bytes()))
}

fn private_key(b64: &str) -> Result<DecapsulationKey> {
    let v = B64.decode(b64.trim()).map_err(|_| err("config", "the environment key is not base64"))?;
    let seed: [u8; 32] = v.try_into().map_err(|_| err("config", "the environment key is not a 32-byte X-Wing seed (made by shadow secret keygen)"))?;
    Ok(DecapsulationKey::from(seed))
}

fn public_key(b64: &str) -> Result<EncapsulationKey> {
    let v = B64.decode(b64.trim()).map_err(|_| err("config", "the environment's public key is not base64"))?;
    EncapsulationKey::try_from(v.as_slice()).map_err(|_| err("config", "the environment's public key is not an X-Wing key (1216 bytes)"))
}

/// The public half of a private environment key.
pub fn public_of(private_b64: &str) -> Result<String> {
    Ok(B64.encode(private_key(private_b64)?.encapsulation_key().to_bytes()))
}

fn aad(env: &str, name: &str, recipient: &str) -> Vec<u8> {
    // The recipient by hash: its 1216 bytes would only make the associated data longer.
    let to = hex::encode(Sha256::digest(recipient.as_bytes()));
    format!("shadowlang secret v1\nenv {env}\nname {name}\nto {to}").into_bytes()
}

fn derive(shared: &[u8]) -> [u8; 32] {
    let hk = hkdf::Hkdf::<Sha256>::new(None, shared);
    let mut okm = [0u8; 32];
    hk.expand(INFO, &mut okm).expect("32 bytes is a valid HKDF length");
    okm
}

/// A public key's fingerprint, as `shadow secret ls` shows it.
pub fn key_fingerprint(public_b64: &str) -> String {
    fingerprint(public_b64)
}

/// Whether this private key opens what is sealed to the key with this fingerprint.
pub fn key_opens(private_b64: &str, sealed_to: &str) -> bool {
    public_of(private_b64.trim()).is_ok_and(|public| key_fingerprint(&public) == sealed_to)
}

fn fingerprint(public_b64: &str) -> String {
    hex::encode(&Sha256::digest(public_b64.trim().as_bytes())[..16])
}

#[derive(Serialize, Deserialize)]
struct Sealed {
    v: u8,
    alg: String,
    /// Which key it was sealed to (sha256 of the public key, 16 bytes in hex), so a server can
    /// tell a ciphertext sealed to an old key.
    to: String,
    /// The X-Wing ciphertext (1120 bytes).
    kem: String,
    nonce: String,
    ct: String,
}

/// Seal `value` for environment `env`'s public key. Returns the object's text and its digest.
pub fn seal(recipient_b64: &str, env: &str, name: &str, value: &[u8]) -> Result<(String, String)> {
    check_name(name)?;
    if value.len() > MAX_VALUE {
        return Err(err("usage", format!("a secret is at most {MAX_VALUE} bytes")));
    }
    let pk = public_key(recipient_b64)?;
    let (kem_ct, shared) = pk.encapsulate();
    let key = derive(&shared);
    let mut nonce = [0u8; 12];
    OsRng.fill_bytes(&mut nonce);
    let ct = Aes256Gcm::new_from_slice(&key)
        .expect("32-byte key")
        .encrypt(Nonce::from_slice(&nonce), Payload { msg: value, aad: &aad(env, name, recipient_b64.trim()) })
        .map_err(|_| err("runtime", "sealing failed"))?;
    let body = serde_json::to_string(&Sealed {
        v: 1,
        alg: ALG.into(),
        to: fingerprint(recipient_b64),
        kem: B64.encode(kem_ct.as_slice()),
        nonce: B64.encode(nonce),
        ct: B64.encode(ct),
    })
    .unwrap_or_default();
    let digest = shadow_core::hash::digest_bytes(body.as_bytes());
    Ok((body, digest))
}

/// Open a sealed object with the environment's private key. Fails on any change to the object,
/// or if it was sealed for another environment, name or key.
pub fn open(private_b64: &str, env: &str, name: &str, body: &str) -> Result<Vec<u8>> {
    let s: Sealed = serde_json::from_str(body).map_err(|_| err("verify", format!("secret {name}: not a sealed secret")))?;
    if s.v != 1 || s.alg != ALG {
        return Err(err("verify", format!("secret {name}: unknown sealing {} v{}", s.alg, s.v)));
    }
    let sk = private_key(private_b64)?;
    let mine = B64.encode(sk.encapsulation_key().to_bytes());
    if s.to != fingerprint(&mine) {
        return Err(err("verify", format!("secret {name} was sealed to another key (set it again for this environment's key)")));
    }
    let kem_ct = B64
        .decode(&s.kem)
        .ok()
        .and_then(|b| x_wing::Ciphertext::try_from(b.as_slice()).ok())
        .ok_or_else(|| err("verify", format!("secret {name}: bad key encapsulation")))?;
    let key = derive(&sk.decapsulate(&kem_ct));
    let nonce = B64.decode(&s.nonce).ok().filter(|n| n.len() == 12).ok_or_else(|| err("verify", format!("secret {name}: bad nonce")))?;
    let ct = B64.decode(&s.ct).map_err(|_| err("verify", format!("secret {name}: bad ciphertext")))?;
    Aes256Gcm::new_from_slice(&key)
        .expect("32-byte key")
        .decrypt(Nonce::from_slice(&nonce), Payload { msg: &ct, aad: &aad(env, name, &mine) })
        .map_err(|_| err("verify", format!("secret {name} does not open with this environment's key (changed, or sealed for another environment or name)")))
}

/// Whether `digest` names these bytes, in the hash version it names (never `digest_bytes(b) == d`).
pub fn digest_is(digest: &str, bytes: &[u8]) -> bool {
    match shadow_core::hash::split_hash(digest) {
        Some((v, _)) if v.status != shadow_core::hash::Status::Refused => shadow_core::hash::digest_with(v, bytes) == digest,
        _ => false,
    }
}

/// One secret as the environment record names it. Never the value.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SecretRef {
    /// The digest of the sealed object at `secrets/<env>/<hash>`.
    pub hash: String,
    /// Origins (`https://api.stripe.com`) it may be sent to, and/or `signing`.
    #[serde(rename = "for")]
    pub allowed: Vec<String>,
    pub by: String,
    pub at: i64,
}

pub fn object_key(env: &str, digest: &str) -> String {
    format!("secrets/{env}/{digest}")
}

/// Is this the key of a sealed secret (`secrets/<env>/<digest>`)? The env and the digest.
pub fn parse_object_key(key: &str) -> Option<(&str, &str)> {
    let (env, digest) = key.strip_prefix("secrets/")?.split_once('/')?;
    let env_ok =
        !env.is_empty() && env.len() <= 64 && env.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')) && !env.starts_with('.');
    (env_ok && shadow_core::hash::is_hash(digest) && !digest.contains('.')).then_some((env, digest))
}

/// Check the shape of a record's `config.secrets`: names, digests and where each may go.
pub fn check_refs(v: &Value) -> Result<()> {
    let refs: IndexMap<String, SecretRef> = serde_json::from_value(v.clone()).map_err(|e| err("usage", format!("config.secrets: {e}")))?;
    for (name, r) in &refs {
        check_name(name)?;
        if !shadow_core::hash::is_hash(&r.hash) {
            return Err(err("usage", format!("secret {name}: {} is not a digest", r.hash)));
        }
        if r.allowed.is_empty() {
            return Err(err("usage", format!("secret {name}: say where it may go (an origin, or signing)")));
        }
        for a in &r.allowed {
            if normalize_origin(a)? != *a {
                return Err(err("usage", format!("secret {name}: {a} is not written as an origin (scheme://host[:port])")));
            }
        }
    }
    Ok(())
}

/// The environment's public key, if it has one.
pub fn env_public_key(rec: &EnvRecord) -> Option<String> {
    rec.config.extra.get("secretsKey").and_then(Value::as_str).and_then(|s| s.strip_prefix(KEY_PREFIX)).map(str::to_string)
}

/// The secrets an environment record names.
pub fn refs_of(rec: &EnvRecord) -> IndexMap<String, SecretRef> {
    refs_in(&rec.config.extra)
}

/// Those that the rest of a configuration names.
pub fn refs_in(extra: &Map<String, Value>) -> IndexMap<String, SecretRef> {
    extra.get("secrets").and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

/// A record's `config.secrets` as a change by `who` brings it: a value that is new to the
/// environment was put there by them, whatever the change says, and any other by whoever brought it.
pub fn brought_by(mut secrets: Value, rec: &EnvRecord, who: &str) -> Value {
    let had = refs_of(rec);
    for (name, r) in secrets.as_object_mut().into_iter().flatten() {
        let by = had.get(name).filter(|was| r["hash"] == was.hash).map_or(who, |was| &was.by);
        r["by"] = by.into();
    }
    secrets
}

/// An origin as `Http.read` and `Http.send` compare them: scheme://host[:port], no path.
pub fn normalize_origin(o: &str) -> Result<String> {
    if o == SIGNING {
        return Ok(o.into());
    }
    let web = |u: &str| url::Url::parse(u).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
    let Some(u) = web(o) else {
        // Only code that sends HTTP requests, or signs, is handed a secret.
        let meant = web(&format!("https://{o}")).filter(|u| !o.contains("://") && u.host_str().is_some_and(|h| h.contains('.')));
        let such = meant.map_or("https://api.stripe.com".into(), |u| u.origin().ascii_serialization());
        return Err(err("usage", format!("--for {o}: an origin such as {such}, or `signing`")));
    };
    let origin = u.origin().ascii_serialization();
    if !matches!(u.path(), "" | "/") || u.query().is_some() || u.fragment().is_some() || !u.username().is_empty() || u.password().is_some() {
        return Err(err("usage", format!("--for {o}: an origin is a scheme and host only, such as {origin}")));
    }
    Ok(origin)
}

/// Opened secrets, held by a server in memory. `Debug` never prints a value.
#[derive(Default)]
pub struct SecretSet {
    values: HashMap<String, (Vec<u8>, Vec<String>)>,
    /// The record's `secrets` as loaded, to tell when they change.
    pub fingerprint: String,
}

impl std::fmt::Debug for SecretSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut names: Vec<&String> = self.values.keys().collect();
        names.sort();
        write!(f, "SecretSet {{ {}: {names:?} }}", count(names.len(), "secret"))
    }
}

impl Drop for SecretSet {
    fn drop(&mut self) {
        // Best effort: overwrite the plain values before the memory is freed.
        for (v, _) in self.values.values_mut() {
            v.iter_mut().for_each(|b| *b = 0);
        }
    }
}

/// Why a secret can't be used for something, as the server reports it (never the value).
#[derive(Debug, PartialEq)]
pub enum Refusal {
    Unknown(String),
    NotFor { name: String, wanted: String, allowed: Vec<String> },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Unknown(n) => write!(f, "secret {n} is not set in this environment (shadow secret set <env> {n})"),
            Refusal::NotFor { name, wanted, allowed } => write!(f, "secret {name} may not be used for {wanted}; it is only for {}", allowed.join(", ")),
        }
    }
}

impl SecretSet {
    pub fn fingerprint_of(rec: &EnvRecord) -> String {
        format!("{}|{}", env_public_key(rec).unwrap_or_default(), serde_json::to_string(&refs_of(rec)).unwrap_or_default())
    }

    /// Fetch, check and open every secret `rec` names, with the private key that `key` finds. Any
    /// failure fails the whole load, so a server keeps serving its last good set rather than
    /// swapping in a partial one.
    pub async fn load(store: &dyn ObjectStore, env: &str, rec: &EnvRecord, key: impl FnOnce() -> Result<Option<String>>) -> Result<SecretSet> {
        let refs = refs_of(rec);
        let fingerprint = Self::fingerprint_of(rec);
        if refs.is_empty() {
            return Ok(SecretSet { values: HashMap::new(), fingerprint });
        }
        let Some(sk) = key()? else {
            return Err(err(
                "config",
                format!("this server doesn't have the key that opens the secrets of {env} (env-keys/{env}.key in its folder, or SHADOW_ENV_KEY)"),
            ));
        };
        if let Some(pk) = env_public_key(rec)
            && public_of(&sk)? != pk
        {
            return Err(err("config", format!("this server's environment key is not {env}'s key (its public key's fingerprint is {})", key_fingerprint(&pk))));
        }
        let mut values = HashMap::new();
        for (name, r) in refs {
            let o = store.get(&object_key(env, &r.hash)).await.map_err(store_err)?.ok_or_else(|| {
                err("missing", format!("secret {name}: its sealed value {} is missing from the store", shadow_core::hash::short_hash(&r.hash)))
            })?;
            if !digest_is(&r.hash, o.body.as_bytes()) {
                return Err(err("verify", format!("secret {name}: the stored object does not match the hash the record pins")));
            }
            let v = open(&sk, env, &name, &o.body)?;
            values.insert(name, (v, r.allowed));
        }
        Ok(SecretSet { values, fingerprint })
    }

    /// The value, for sending to `origin` (or for `signing`), if the secret allows it.
    pub fn use_for(&self, name: &str, purpose: &str) -> std::result::Result<&[u8], Refusal> {
        let (v, allowed) = self.values.get(name).ok_or_else(|| Refusal::Unknown(name.into()))?;
        if allowed.iter().any(|a| a == purpose) { Ok(v) } else { Err(Refusal::NotFor { name: name.into(), wanted: purpose.into(), allowed: allowed.clone() }) }
    }

    /// The value and where it may go, whatever the purpose: for `declassify` only.
    pub fn value(&self, name: &str) -> Option<(&[u8], &[String])> {
        self.values.get(name).map(|(v, a)| (v.as_slice(), a.as_slice()))
    }

    pub fn names(&self) -> Vec<String> {
        let mut n: Vec<String> = self.values.keys().cloned().collect();
        n.sort();
        n
    }
}

/// HMAC-SHA256 of `msg` under a secret, as lowercase hex.
pub fn hmac_sha256_hex(key: &[u8], msg: &[u8]) -> String {
    use hmac::{Hmac, Mac};
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(msg);
    hex::encode(m.finalize().into_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_have_x_wing_sizes() {
        let (sk, pk) = generate();
        assert_eq!(B64.decode(&sk).unwrap().len(), x_wing::DECAPSULATION_KEY_SIZE);
        assert_eq!(B64.decode(&pk).unwrap().len(), x_wing::ENCAPSULATION_KEY_SIZE);
        let (body, _) = seal(&pk, "prod", "k", b"v").unwrap();
        let s: Sealed = serde_json::from_str(&body).unwrap();
        assert_eq!(B64.decode(&s.kem).unwrap().len(), x_wing::CIPHERTEXT_SIZE);
        assert_eq!(s.alg, ALG);
    }

    #[test]
    fn seals_and_opens() {
        let (sk, pk) = generate();
        assert_eq!(public_of(&sk).unwrap(), pk);
        let (body, digest) = seal(&pk, "prod", "stripeKey", b"sk_live_123").unwrap();
        assert!(!body.contains("sk_live_123"));
        assert!(digest_is(&digest, body.as_bytes()));
        assert!(!digest_is(&digest, b"other"));
        assert_eq!(parse_object_key(&object_key("prod", &digest)), Some(("prod", digest.as_str())));
        assert_eq!(parse_object_key("secrets/prod/../x"), None);
        assert_eq!(open(&sk, "prod", "stripeKey", &body).unwrap(), b"sk_live_123");
        // Two seals of one value differ (fresh ephemeral key and nonce).
        assert_ne!(seal(&pk, "prod", "stripeKey", b"sk_live_123").unwrap().0, body);
    }

    #[test]
    fn refuses_another_env_name_key_or_any_change() {
        let (sk, pk) = generate();
        let (other, _) = generate();
        let (body, _) = seal(&pk, "prod", "stripeKey", b"v").unwrap();
        assert!(open(&sk, "dev", "stripeKey", &body).is_err(), "another environment");
        assert!(open(&sk, "prod", "githubKey", &body).is_err(), "another name");
        assert!(open(&other, "prod", "stripeKey", &body).is_err(), "another key");
        let mut s: Sealed = serde_json::from_str(&body).unwrap();
        let mut ct = B64.decode(&s.ct).unwrap();
        ct[0] ^= 1;
        s.ct = B64.encode(ct);
        assert!(open(&sk, "prod", "stripeKey", &serde_json::to_string(&s).unwrap()).is_err(), "a flipped bit");
        let mut s: Sealed = serde_json::from_str(&body).unwrap();
        let mut k = B64.decode(&s.kem).unwrap();
        k[100] ^= 1;
        s.kem = B64.encode(k);
        assert!(open(&sk, "prod", "stripeKey", &serde_json::to_string(&s).unwrap()).is_err(), "a flipped bit in the encapsulation");
    }

    #[test]
    fn origins_and_names() {
        assert_eq!(normalize_origin("https://api.stripe.com").unwrap(), "https://api.stripe.com");
        assert_eq!(normalize_origin("https://api.stripe.com/").unwrap(), "https://api.stripe.com");
        assert_eq!(normalize_origin("http://127.0.0.1:8080").unwrap(), "http://127.0.0.1:8080");
        let refused = |o: &str| normalize_origin(o).unwrap_err().text.clone();
        assert_eq!(
            refused("https://api.example.com/v1"),
            "--for https://api.example.com/v1: an origin is a scheme and host only, such as https://api.example.com"
        );
        assert_eq!(refused("mail.example.com/v1"), "--for mail.example.com/v1: an origin such as https://mail.example.com, or `signing`");
        for o in ["stripe", "ftp://files.example.com", "tcp://db.example.com:5432", "https://"] {
            assert_eq!(refused(o), format!("--for {o}: an origin such as https://api.stripe.com, or `signing`"));
        }
        assert_eq!(normalize_origin("signing").unwrap(), "signing");
        assert!(check_name("stripeKey").is_ok());
        assert!(check_name("1key").is_err());
        assert!(check_name("a-b").is_err());
    }

    #[test]
    fn a_set_uses_a_value_only_for_what_it_allows_and_never_prints_it() {
        let mut values = HashMap::new();
        values.insert("stripeKey".to_string(), (b"sk_live_123".to_vec(), vec!["https://api.stripe.com".to_string()]));
        let set = SecretSet { values, fingerprint: String::new() };
        assert_eq!(set.use_for("stripeKey", "https://api.stripe.com").unwrap(), b"sk_live_123");
        assert!(matches!(set.use_for("stripeKey", "https://evil.example"), Err(Refusal::NotFor { .. })));
        assert!(matches!(set.use_for("stripeKey", SIGNING), Err(Refusal::NotFor { .. })));
        assert!(matches!(set.use_for("other", "https://api.stripe.com"), Err(Refusal::Unknown(_))));
        assert!(!format!("{set:?}").contains("sk_live"));
    }

    #[test]
    fn hmac_matches_a_known_vector() {
        // RFC 4231 test case 2.
        assert_eq!(hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?"), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }
}
