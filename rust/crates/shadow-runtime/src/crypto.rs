//! The `Crypto` builtins: pure cryptographic primitives over shadow-crypto
//! (the first layer). Protocols (CBOR, COSE, WebAuthn) are
//! Shadowlang code in std and libraries; only the math is here.
//!
//! - `Crypto.hash(alg, data): Option<Bytes>`: a raw digest; None for an unknown name.
//! - `Crypto.hmac(alg, key, data): Option<Bytes>`: HMAC over the same hash names.
//! - `Crypto.pbkdf2(alg, password, salt, iterations, length): Option<Bytes>`: PBKDF2 with HMAC
//!   (RFC 8018), as SCRAM sign-in (Postgres) needs; fuel grows with the iterations.
//! - `Crypto.verify(scheme, key, message, signature): Bool`: false for a bad signature, a
//!   malformed key or a scheme this runtime does not know.
//! - `Crypto.checkKey(scheme, key): Result<Unit, Text>`: why a key would never verify.
//! - `Crypto.schemes(): List<Text>`: what this runtime verifies, post-quantum first.
//! - `Crypto.equal(a, b): Bool`: constant time for equal lengths.
//!
//! Each takes steps in proportion to its work, so that neither the answer nor the steps depend on the
//! machine: what a hash's blocks and each signature scheme take is in shadow-crypto (`hash_cost`,
//! `verify_cost`).

use crate::bytes::bytes_value;
use crate::cost::copied;
use crate::eval::{R, Runtime, fail};
use crate::value::*;

fn bytes_of(v: Option<&Value>) -> R<&[u8]> {
    match v {
        Some(Value::Bytes(b)) => Ok(b),
        _ => fail("runtime", "expected Bytes"),
    }
}

fn text_of(v: Option<&Value>) -> &str {
    v.and_then(|v| v.as_str()).unwrap_or_default()
}

pub(crate) fn call(rt: &Runtime, name: &str, a: &[Value]) -> Option<R<Value>> {
    if !name.starts_with("Crypto.") {
        return None;
    }
    Some((|| -> R<Value> {
        match name {
            "Crypto.hash" => {
                let (alg, data) = (text_of(a.first()), bytes_of(a.get(1))?);
                rt.charge(shadow_crypto::hash_cost(alg, data.len()) as usize)?;
                match shadow_crypto::hash(alg, data) {
                    Some(d) => Ok(Value::opt(Some(bytes_value(d)?))),
                    None => Ok(Value::none()),
                }
            }
            "Crypto.hmac" => {
                let (alg, key, data) = (text_of(a.first()), bytes_of(a.get(1))?, bytes_of(a.get(2))?);
                rt.charge(steps_of_hmac(alg, key.len(), data.len()))?;
                match shadow_crypto::hmac(alg, key, data) {
                    Some(d) => Ok(Value::opt(Some(bytes_value(d)?))),
                    None => Ok(Value::none()),
                }
            }
            "Crypto.verify" => {
                let scheme = text_of(a.first());
                let (key, message, sig) = (bytes_of(a.get(1))?, bytes_of(a.get(2))?, bytes_of(a.get(3))?);
                rt.charge(shadow_crypto::verify_cost(scheme, key.len(), message.len()) as usize)?;
                Ok(Value::Bool(shadow_crypto::verify(scheme, key, message, sig)))
            }
            "Crypto.checkKey" => {
                let key = bytes_of(a.get(1))?;
                rt.charge(shadow_crypto::check_key_cost(text_of(a.first()), key.len()) as usize)?;
                rt.work(copied(text_of(a.first())))?;
                Ok(match shadow_crypto::check_key(text_of(a.first()), key) {
                    Ok(()) => Value::ctor("Ok", vec![Value::Unit]),
                    Err(why) => Value::ctor("Err", vec![Value::text(why)]),
                })
            }
            "Crypto.pbkdf2" => {
                let (alg, password, salt) = (text_of(a.first()), bytes_of(a.get(1))?, bytes_of(a.get(2))?);
                let (iterations, length) = (a.get(3).and_then(|v| v.as_int()).unwrap_or(0), a.get(4).and_then(|v| v.as_int()).unwrap_or(0));
                if let Some(cost) = shadow_crypto::hash_len(alg).map(|_| shadow_crypto::pbkdf2_cost(alg, password.len(), salt.len(), iterations, length)) {
                    rt.charge(cost as usize)?;
                }
                match shadow_crypto::pbkdf2(alg, password, salt, iterations, length) {
                    Some(d) => Ok(Value::opt(Some(bytes_value(d)?))),
                    None => Ok(Value::none()),
                }
            }
            "Crypto.schemes" => Ok(Value::list(shadow_crypto::SCHEMES.iter().map(|s| Value::text(s.name)).collect())),
            "Crypto.equal" => {
                let (x, y) = (bytes_of(a.first())?, bytes_of(a.get(1))?);
                rt.charge(x.len().max(y.len()) / 64)?;
                Ok(Value::Bool(shadow_crypto::equal(x, y)))
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

/// The tag of a key that `Secrets.deriveHmac` made from a secret of the environment: a recipe,
/// [algorithm, secret, key prefix, data].
pub const DERIVED_SECRET: &str = "#derivedSecret";

/// HMAC algorithms `Secrets.hmac` and `Secrets.deriveHmac` take: the `Crypto.hmac` ones, and
/// `sha1`, which older webhook signatures still use (never for new designs).
pub fn secrets_hmac(alg: &str, key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    if alg == "sha1" {
        use hmac::{Hmac, Mac};
        let mut m = <Hmac<sha1::Sha1> as Mac>::new_from_slice(key).expect("HMAC takes any key length");
        m.update(data);
        return Some(m.finalize().into_bytes().to_vec());
    }
    shadow_crypto::hmac(alg, key, data)
}

/// `Secrets.deriveHmac(alg, key, keyPrefix, data)`. From a secret that the program holds itself it
/// makes the new key at once. What comes from a secret of the environment stays sealed like it, a
/// recipe: only a handler makes its bytes, where it uses them ([secret_bytes]).
pub fn derive_hmac(a: &[Value]) -> R<Value> {
    let alg = text_of(a.first());
    if secrets_hmac(alg, b"", b"").is_none() {
        return fail("runtime", format!("Secrets.deriveHmac: {alg:?} is not an HMAC algorithm (sha1, sha256, sha384, sha512)"));
    }
    let Some(key @ Value::Secret(_)) = a.get(1) else { return fail("runtime", "Secrets.deriveHmac derives from a Secret") };
    let (prefix, data) = (bytes_of(a.get(2))?, bytes_of(a.get(3))?);
    let made = match is_sealed(key) {
        true => Value::ctor(DERIVED_SECRET, vec![Value::text(alg), key.clone(), bytes_value(prefix.to_vec())?, bytes_value(data.to_vec())?]),
        false => bytes_value(secrets_hmac(alg, &[prefix, held(key)?].concat(), data).unwrap_or_default())?,
    };
    Ok(Value::Secret(std::sync::Arc::new(made)))
}

/// Whether the environment keeps what is in this secret: it is one of its own, or a key derived
/// from one.
pub(crate) fn is_sealed(v: &Value) -> bool {
    v.env_secret_name().is_some() || recipe(v).is_some()
}

/// The recipe of a key derived from a secret of the environment.
fn recipe(v: &Value) -> Option<&CtorVal> {
    match v {
        Value::Secret(x) => match &**x {
            Value::Ctor(c) if &*c.c == DERIVED_SECRET => Some(c),
            _ => None,
        },
        _ => None,
    }
}

/// The recipes of a derived key, the last one first, and the secret that the first began with. A
/// program can make as many as it likes, so whoever goes through them does it in a loop.
fn recipes(v: &Value) -> (Vec<&CtorVal>, &Value) {
    let (mut found, mut at) = (vec![], v);
    while let Some(c) = recipe(at) {
        found.push(c);
        at = c.a.get(1).unwrap_or(&Value::Unit);
    }
    (found, at)
}

/// What a recipe says of the HMAC it makes: the algorithm, what goes before the key, and the data.
fn parts(c: &CtorVal) -> (&str, &[u8], &[u8]) {
    let bytes = |i: usize| bytes_of(c.a.get(i)).unwrap_or_default();
    (text_of(c.a.first()), bytes(2), bytes(3))
}

/// The name of the environment's secret that a derived key comes from.
pub(crate) fn derived_from(v: &Value) -> Option<&str> {
    recipe(v)?;
    recipes(v).1.env_secret_name()
}

/// The bytes of a secret that the program holds itself.
fn held(v: &Value) -> Result<&[u8], crate::eval::Error> {
    match v {
        Value::Secret(x) => match &**x {
            Value::Text(t) => Ok(t.as_str().as_bytes()),
            Value::Bytes(b) => Ok(b),
            _ => Err(crate::eval::rt_error("runtime", "this secret holds neither text nor bytes")),
        },
        _ => Err(crate::eval::rt_error("runtime", "expected a Secret")),
    }
}

/// A secret's bytes where a handler uses it: an environment secret through `env` (which checks
/// what it is for), a derived key by running its recipes, a program's own as it holds it.
pub fn secret_bytes(v: &Value, env: &dyn Fn(&str) -> Result<Vec<u8>, crate::eval::Error>) -> Result<Vec<u8>, crate::eval::Error> {
    let (recipes, first) = recipes(v);
    let mut key = match first.env_secret_name() {
        Some(n) => env(n)?,
        None => held(first)?.to_vec(),
    };
    for (alg, prefix, data) in recipes.into_iter().rev().map(parts) {
        key = secrets_hmac(alg, &[prefix, &key].concat(), data).ok_or_else(|| crate::eval::rt_error("runtime", format!("{alg:?} is not an HMAC algorithm")))?;
    }
    Ok(key)
}

/// The steps of an HMAC with a key and data of these lengths: it hashes twice, and a block of the key
/// each time.
fn steps_of_hmac(alg: &str, key: usize, data: usize) -> usize {
    let hash = |n| shadow_crypto::hash_cost(alg, n);
    (hash(key) + hash(data) + 2 * hash(0)) as usize
}

/// What `Secrets.deriveHmac` takes: an HMAC, though from a sealed secret it only keeps a recipe.
pub(crate) fn work_of_derive(a: &[Value]) -> usize {
    let size = |i: usize| bytes_of(a.get(i)).map_or(0, <[u8]>::len);
    let key = a.get(1).and_then(|k| held(k).ok()).map_or(0, <[u8]>::len);
    steps_of_hmac(text_of(a.first()), size(2).saturating_add(key), size(3)) * crate::cost::STEP
}

/// What `Secrets.hmac` takes: its key is read, or made where it is a derived one, and the data hashed.
pub(crate) fn work_of_hmac(a: &[Value]) -> usize {
    let key = a.get(1).unwrap_or(&Value::Unit);
    let steps = steps_of_hmac(text_of(a.first()), held(key).map_or(0, <[u8]>::len), bytes_of(a.get(2)).map_or(0, <[u8]>::len));
    steps.saturating_mul(crate::cost::STEP).saturating_add(work_of_recipes(key))
}

/// What it takes to make the bytes of a derived key, nothing for any other secret.
pub(crate) fn work_of_recipes(v: &Value) -> usize {
    let steps = recipes(v).0.into_iter().map(parts).map(|(alg, prefix, data)| steps_of_hmac(alg, prefix.len(), data.len()));
    steps.fold(0, usize::saturating_add).saturating_mul(crate::cost::STEP)
}
