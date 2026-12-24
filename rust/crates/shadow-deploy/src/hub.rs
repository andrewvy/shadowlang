//! The Hub's own key, and which environment a store key belongs to.
//!
//! The Hub is the only writer of environment records. Every record it accepts
//! gets its signature, over the record and a namespace of its own, and it never
//! lets a record go backwards. Servers that know the Hub's public key accept
//! only records it signed. The key is kept in the Hub's directory (mode 0600)
//! and never in the bucket.
//!
//! A Hub made now has a hybrid key, Ed25519 and ML-DSA-65
//! ("ed25519+mldsa65:<ed25519>.<mldsa65>"), whose signatures count only if both
//! parts verify. A Hub made before keeps its Ed25519 key ("ed25519:<key>") until
//! its operator moves it (a signed "hub" trust entry names the new one).

use crate::keys::{generate_key, read_pem_key, write_pem_key, write_private};
use crate::util::{b64_decode_lenient, b64url};
use crate::{Result, err};
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use serde_json::{Value, json};
use shadow_core::canonical;
use shadow_core::text::start;
use shadow_webauthn::algs::{ED25519, ED25519_MLDSA65};
use shadow_webauthn::mldsa::{self, Level};
use std::path::Path;

pub const NS_HUB: &str = "shadowlang-hub";

/// The file next to hub-key.pem that holds the ML-DSA-65 half (its 32-byte seed, base64url).
pub const HUB_PQ_FILE: &str = "hub-key.mldsa65";

/// The bytes a Hub signs for a record: the record without its Hub signature, under the Hub namespace.
pub fn hub_bytes(rec: &Value) -> Vec<u8> {
    hub_bytes_in(rec, NS_HUB)
}

fn hub_bytes_in(rec: &Value, ns: &str) -> Vec<u8> {
    let mut rest = rec.clone();
    if let Value::Object(m) = &mut rest {
        m.remove("hub");
    }
    format!("{ns}\n{}", canonical(&rest)).into_bytes()
}

/// A hybrid's parts sign under their own namespace, so the Ed25519 part of a hybrid
/// signature never passes as a signature by an Ed25519-only Hub key.
fn hybrid_ns() -> String {
    crate::sigs::part_namespace(NS_HUB, ED25519_MLDSA65)
}

/// A Hub public key, read.
pub struct HubPublic {
    pub ed25519: VerifyingKey,
    pub mldsa65: Option<Vec<u8>>,
}

/// The algorithm of a Hub key string ("ed25519" or "ed25519+mldsa65"), or "?" for anything else.
pub fn hub_key_alg(k: &str) -> &'static str {
    match parse_hub_key(k) {
        Ok(HubPublic { mldsa65: Some(_), .. }) => ED25519_MLDSA65,
        Ok(_) => ED25519,
        Err(_) => "?",
    }
}

fn b64url_exact(s: &str, len: usize) -> Option<Vec<u8>> {
    let raw = b64_decode_lenient(s);
    (raw.len() == len && b64url(&raw) == s).then_some(raw)
}

pub fn parse_hub_key(k: &str) -> std::result::Result<HubPublic, String> {
    let bad = || format!("not a hub key: {}", start(k, 40));
    let ed = |s: &str| -> std::result::Result<VerifyingKey, String> {
        let raw = b64url_exact(s, 32).ok_or_else(bad)?;
        VerifyingKey::from_bytes(&raw.try_into().map_err(|_| bad())?).map_err(|_| bad())
    };
    if let Some(x) = k.strip_prefix("ed25519:") {
        return Ok(HubPublic { ed25519: ed(x)?, mldsa65: None });
    }
    if let Some(x) = k.strip_prefix("ed25519+mldsa65:") {
        let (a, b) = x.split_once('.').ok_or_else(bad)?;
        let pq = b64url_exact(b, mldsa::public_key_len(Level::L65)).ok_or_else(bad)?;
        return Ok(HubPublic { ed25519: ed(a)?, mldsa65: Some(pq) });
    }
    Err(bad())
}

pub struct HubKey {
    /// "ed25519:<base64url>" or "ed25519+mldsa65:<base64url>.<base64url>", shared with servers and clients.
    pub public: String,
    /// The key was made just now, by this call (the Hub's first start).
    pub created: bool,
    key: SigningKey,
    pq: Option<[u8; 32]>,
}

impl HubKey {
    /// An Ed25519-only key (a Hub made before hybrid keys).
    pub fn from_key(key: SigningKey) -> HubKey {
        HubKey { public: format!("ed25519:{}", b64url(key.verifying_key().as_bytes())), created: false, key, pq: None }
    }
    /// A hybrid key: Ed25519 and the ML-DSA-65 key made from `seed`.
    pub fn hybrid(key: SigningKey, seed: [u8; 32]) -> HubKey {
        let public = format!("ed25519+mldsa65:{}.{}", b64url(key.verifying_key().as_bytes()), b64url(&mldsa::public_key(Level::L65, &seed)));
        HubKey { public, created: false, key, pq: Some(seed) }
    }
    pub fn alg(&self) -> &'static str {
        if self.pq.is_some() { ED25519_MLDSA65 } else { ED25519 }
    }
    /// The signature to put in a record's `hub` field: `{key, sig}`. A hybrid's sig is "<ed25519>.<mldsa65>".
    pub fn sign(&self, rec: &Value) -> Value {
        let sig = match &self.pq {
            None => b64url(&self.key.sign(&hub_bytes(rec)).to_bytes()),
            Some(seed) => {
                let ns = hybrid_ns();
                let bytes = hub_bytes_in(rec, &ns);
                let pq = mldsa::sign(Level::L65, seed, &bytes, ns.as_bytes()).expect("the hub namespace is a short context");
                format!("{}.{}", b64url(&self.key.sign(&bytes).to_bytes()), b64url(&pq))
            }
        };
        json!({"key": self.public, "sig": sig})
    }
}

/// A new 32-byte seed for an ML-DSA key, written as base64url (the form HUB_PQ_FILE and software keys keep).
pub fn new_pq_seed_text() -> String {
    use rand_core::RngCore;
    let mut seed = [0u8; 32];
    rand_core::OsRng.fill_bytes(&mut seed);
    b64url(&seed)
}

pub fn read_pq_seed(text: &str) -> Result<[u8; 32]> {
    b64url_exact(text.trim(), 32).and_then(|v| v.try_into().ok()).ok_or_else(|| err("auth", "not an ML-DSA key seed"))
}

/// Load the Hub key from its directory, making one the first time (a hybrid, unless SHADOW_KEY_ALG says ed25519).
/// A Hub with only hub-key.pem keeps its Ed25519 key.
pub fn load_hub_key(dir: &Path) -> Result<HubKey> {
    let f = dir.join("hub-key.pem");
    let pq = dir.join(HUB_PQ_FILE);
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| err("auth", format!("could not read {}: {e}", p.display())));
    if f.exists() {
        let key = read_pem_key(&read(&f)?)?;
        return Ok(if pq.exists() { HubKey::hybrid(key, read_pq_seed(&read(&pq)?)?) } else { HubKey::from_key(key) });
    }
    std::fs::create_dir_all(dir).map_err(|e| err("auth", format!("could not make {}: {e}", dir.display())))?;
    let key = generate_key();
    let mut k = if crate::keys::new_key_alg()? == ED25519_MLDSA65 {
        let seed = new_pq_seed_text();
        write_private(&pq, &seed)?;
        write_private(&f, &write_pem_key(&key)?)?;
        HubKey::hybrid(key, read_pq_seed(&seed)?)
    } else {
        write_private(&f, &write_pem_key(&key)?)?;
        HubKey::from_key(key)
    };
    k.created = true;
    Ok(k)
}

/// Where an Ed25519-only Hub keeps the ML-DSA-65 half of the hybrid key it is moving to, until a
/// signed trust entry names that key (then the file becomes [`HUB_PQ_FILE`]).
pub const HUB_PQ_NEXT_FILE: &str = "hub-key.mldsa65.next";

/// The hybrid key an Ed25519-only Hub key moves to: the same Ed25519 key, with an ML-DSA-65 key
/// beside it made the first time this is asked (kept in [`HUB_PQ_NEXT_FILE`]). None for a Hub key
/// that is hybrid already, for a directory with no key yet, and when new keys are Ed25519 only
/// (SHADOW_KEY_ALG=ed25519). The Hub signs with it only once its project's trust log names it:
/// `shadow trust hub --next` (a trust root's approvers sign that entry).
pub fn load_next_hub_key(dir: &Path) -> Result<Option<HubKey>> {
    let f = dir.join("hub-key.pem");
    if !f.exists() || dir.join(HUB_PQ_FILE).exists() || crate::keys::new_key_alg()? != ED25519_MLDSA65 {
        return Ok(None);
    }
    let read = |p: &Path| std::fs::read_to_string(p).map_err(|e| err("auth", format!("could not read {}: {e}", p.display())));
    let key = read_pem_key(&read(&f)?)?;
    let next = dir.join(HUB_PQ_NEXT_FILE);
    if !next.exists() {
        write_private(&next, &new_pq_seed_text())?;
    }
    Ok(Some(HubKey::hybrid(key, read_pq_seed(&read(&next)?)?)))
}

/// The trust log named the next key: from now on the Hub's key is that hybrid.
pub fn adopt_next_hub_key(dir: &Path) -> Result<()> {
    let (next, now) = (dir.join(HUB_PQ_NEXT_FILE), dir.join(HUB_PQ_FILE));
    std::fs::rename(&next, &now).map_err(|e| err("auth", format!("could not move {} to {}: {e}", next.display(), now.display())))
}

/// Did the Hub with this public key sign this record? Err holds why not.
pub fn verify_hub(rec: &Value, public: &str) -> std::result::Result<(), String> {
    let Some(h) = rec.get("hub").filter(|h| !h.is_null()) else { return Err("it was not written through the hub (no hub signature)".into()) };
    if h.get("key").and_then(Value::as_str) != Some(public) {
        return Err("it was signed by a different hub key".into());
    }
    let k = parse_hub_key(public)?;
    let sig = h.get("sig").and_then(Value::as_str).unwrap_or("");
    let ed_ok = |bytes: &[u8], s: &str| {
        <[u8; 64]>::try_from(b64_decode_lenient(s).as_slice()).is_ok_and(|a| k.ed25519.verify_strict(bytes, &ed25519_dalek::Signature::from_bytes(&a)).is_ok())
    };
    let ok = match &k.mldsa65 {
        None => !sig.contains('.') && ed_ok(&hub_bytes(rec), sig),
        Some(pq) => {
            let ns = hybrid_ns();
            let bytes = hub_bytes_in(rec, &ns);
            match sig.split_once('.') {
                Some((a, b)) => ed_ok(&bytes, a) && mldsa::verify(Level::L65, pq, &bytes, ns.as_bytes(), &b64_decode_lenient(b)),
                None => false,
            }
        }
    };
    if ok { Ok(()) } else { Err("the hub signature does not match".into()) }
}

const ENV_PREFIXES: [&str; 6] = ["refs/env/", "data/", "outbox/", "pending/", "approvals/", "comments/env/"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyEnv {
    /// Belongs to no environment (code, the trust log).
    None,
    /// Spans environments (such as "data/" when listing).
    Any,
    Env(String),
}

/// The environment a store key belongs to, which decides where the key is kept. Sealed secrets are kept with
/// the code, so here they belong to none.
pub fn env_of_key(key: &str) -> KeyEnv {
    env_in(key, &ENV_PREFIXES)
}

fn env_in(key: &str, prefixes: &[&str]) -> KeyEnv {
    for p in prefixes {
        if let Some(rest) = key.strip_prefix(p) {
            let env = rest.split('/').next().unwrap_or("");
            // refs/env/<env> has no trailing slash; the others are <prefix><env>/...
            if *p == "refs/env/" {
                return if env.is_empty() { KeyEnv::Any } else { KeyEnv::Env(env.into()) };
            }
            return if rest.contains('/') && !env.is_empty() { KeyEnv::Env(env.into()) } else { KeyEnv::Any };
        }
        if p.starts_with(key) {
            return KeyEnv::Any; // "", "data", "refs/", ...
        }
    }
    KeyEnv::None
}

/// May a token limited to `envs` (None: every environment) touch `key`? Another environment's sealed secrets
/// are not its business, although only that environment can open them.
pub fn env_allows(envs: Option<&[String]>, key: &str) -> bool {
    let Some(envs) = envs else { return true };
    let own = |of: KeyEnv| match of {
        KeyEnv::None => true,
        KeyEnv::Any => false,
        KeyEnv::Env(e) => envs.contains(&e),
    };
    own(env_of_key(key)) && own(env_in(key, &["secrets/"]))
}
