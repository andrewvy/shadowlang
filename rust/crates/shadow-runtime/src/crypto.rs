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
//! machine: one step per 64 bytes hashed, and a fixed cost per signature scheme.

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
                let data = bytes_of(a.get(1))?;
                rt.charge(shadow_crypto::hash_cost(data.len()) as usize)?;
                match shadow_crypto::hash(text_of(a.first()), data) {
                    Some(d) => Ok(Value::opt(Some(bytes_value(d)?))),
                    None => Ok(Value::none()),
                }
            }
            "Crypto.hmac" => {
                let (key, data) = (bytes_of(a.get(1))?, bytes_of(a.get(2))?);
                rt.charge((shadow_crypto::hash_cost(key.len()) + shadow_crypto::hash_cost(data.len()) + 2) as usize)?;
                match shadow_crypto::hmac(text_of(a.first()), key, data) {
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
                rt.charge(shadow_crypto::hash_cost(key.len()) as usize)?;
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
