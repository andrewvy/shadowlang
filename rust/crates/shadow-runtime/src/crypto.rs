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
//! Each charges fuel in proportion to its work, so the answer and the fuel never depend on the
//! machine: one step per 64 bytes hashed (16 for SHA-3), and a fixed cost per signature scheme.

use crate::bytes::bytes_value;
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
                rt.charge((shadow_crypto::hash_cost(alg, key.len()) + shadow_crypto::hash_cost(alg, data.len()) + 2) as usize)?;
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
                rt.charge(key.len() / 64 + 1)?;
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

/// The tag of a key derived from a secret by `Secrets.deriveHmac`: [algorithm, secret, key prefix, data].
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

/// `Secrets.deriveHmac(alg, key, keyPrefix, data)`: a sealed recipe; its bytes are made only
/// where a handler uses the key ([secret_bytes]).
pub fn derive_hmac(a: &[Value]) -> crate::eval::R<Value> {
    let alg = a.first().and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if secrets_hmac(&alg, b"", b"").is_none() {
        return crate::eval::fail("runtime", format!("Secrets.deriveHmac: {alg:?} is not an HMAC algorithm (sha1, sha256, sha384, sha512)"));
    }
    let key = match a.get(1) {
        Some(k @ Value::Secret(_)) => k.clone(),
        _ => return crate::eval::fail("runtime", "Secrets.deriveHmac derives from a Secret"),
    };
    let bytes = |i: usize| match a.get(i) {
        Some(b @ Value::Bytes(_)) => b.clone(),
        _ => Value::Bytes(std::sync::Arc::new(vec![])),
    };
    Ok(Value::Secret(std::sync::Arc::new(Value::ctor(DERIVED_SECRET, vec![Value::text(alg), key, bytes(2), bytes(3)]))))
}

/// A secret's bytes where a handler uses it: an environment secret through `env` (which checks
/// what it is for), a derived key by running its recipe, a program's own as it holds it.
pub fn secret_bytes(v: &Value, env: &dyn Fn(&str) -> Result<Vec<u8>, crate::eval::Error>) -> Result<Vec<u8>, crate::eval::Error> {
    if let Some(n) = v.env_secret_name() {
        return env(n);
    }
    match v {
        Value::Secret(x) => match &**x {
            Value::Ctor(c) if &*c.c == DERIVED_SECRET => {
                let alg = c.a.first().and_then(|v| v.as_str()).unwrap_or_default();
                let base = secret_bytes(c.a.get(1).unwrap_or(&Value::Unit), env)?;
                let raw = |i: usize| match c.a.get(i) {
                    Some(Value::Bytes(b)) => b.to_vec(),
                    _ => vec![],
                };
                let key = [raw(2), base].concat();
                secrets_hmac(alg, &key, &raw(3)).ok_or_else(|| crate::eval::rt_error("runtime", format!("{alg:?} is not an HMAC algorithm")))
            }
            Value::Text(t) => Ok(t.as_str().as_bytes().to_vec()),
            Value::Bytes(b) => Ok(b.to_vec()),
            _ => Err(crate::eval::rt_error("runtime", "this secret holds neither text nor bytes")),
        },
        _ => Err(crate::eval::rt_error("runtime", "expected a Secret")),
    }
}
