//! Pure builtins over hashes, canonical JSON and secrets, and the platform's checks:
//!
//! - `Json.canonical(j): Text`, the canonical JSON hashes and signatures are computed over;
//!   `Json.without(j, field): Json`, an object without one field.
//! - `Hash.of(j): Text`, the content hash this build writes; `Hash.matches(h, j): Bool`, whether
//!   `j` hashes to `h` in the version `h` names (never compare a stored hash to `Hash.of`).
//! - `Secret.equals(s, t): Bool`, in constant time; `Secret.pick(s, name)`, a field of sealed
//!   JSON, still secret. (`Secret.map` calls back into the program, so it lives with the other
//!   higher-order builtins, and needs Declassify.)
//! - `Signing.*`, `Sshsig.verify`, `Trust.*` and `Records.*`: signatures, the trust log and
//!   environment records, checked exactly as servers and the CLI check them. That code lives in
//!   shadow-deploy, which depends on this crate, so it is plugged in here as a [Platform]
//!   ([install]): `shadow serve` and the CLI install it at start.

use crate::eval::{R, fail};
use crate::value::Value;
use std::sync::{Arc, OnceLock};

/// What answers the platform's builtins (shadow-deploy's checks).
pub trait Platform: Send + Sync {
    /// A builtin this platform answers, or None if `name` is not one of its own.
    fn call(&self, name: &str, args: &[Value]) -> Option<Result<Value, String>>;
    /// A signing key made from 32 seed bytes (`Signing.newKey`): Ed25519 and ML-DSA-65, as PEM text.
    fn key_from_seed(&self, seed: [u8; 32]) -> Result<String, String>;
}

static PLATFORM: OnceLock<Arc<dyn Platform>> = OnceLock::new();

/// Plug in the platform's checks for this process. The first one stays.
pub fn install(p: Arc<dyn Platform>) {
    let _ = PLATFORM.set(p);
}

pub fn get() -> Option<Arc<dyn Platform>> {
    PLATFORM.get().cloned()
}

/// The families of builtins the platform answers.
pub fn is_platform_builtin(name: &str) -> bool {
    ["Signing.", "Sshsig.", "Trust.", "Records."].iter().any(|p| name.starts_with(p)) && name != "Signing.newKey"
}

/// `Signing.newKey` from 32 seed bytes (random when served, seeded in tests).
pub fn new_key(seed: [u8; 32]) -> Result<Value, crate::eval::Error> {
    let p = get().ok_or_else(|| crate::eval::rt_error("runtime", "Signing.newKey needs the platform's checks, which this program was started without"))?;
    let pem = p.key_from_seed(seed).map_err(|e| crate::eval::rt_error("runtime", e))?;
    Ok(Value::Secret(Arc::new(Value::text(pem))))
}

fn json(v: Option<&Value>) -> serde_json::Value {
    match v {
        Some(Value::Json(j)) => (**j).clone(),
        Some(other) => crate::value::to_json(other),
        None => serde_json::Value::Null,
    }
}

/// Whether `value` hashes to `h` in the version `h` names (sh1_ or sh2_): never `hash_of(value) == h`.
pub fn hashes_to(h: &str, value: &serde_json::Value) -> bool {
    shadow_core::hash::hashes_to(h, value)
}

/// `Secret.pick(s, name)`: field `name` of the JSON object `s`, as text (a string as it is,
/// anything else as canonical JSON), or "" when `s` isn't an object or has no such field. It runs
/// no program code and never fails, so what it picks tells the program nothing about the value.
pub fn secret_pick(s: &str, name: &str) -> String {
    match serde_json::from_str::<serde_json::Value>(s).ok().as_ref().and_then(|j| j.get(name)) {
        Some(serde_json::Value::String(t)) => t.clone(),
        Some(other) => shadow_core::canonical(other),
        None => String::new(),
    }
}

/// Equal, in time that depends only on the lengths.
pub fn same_bytes(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub(crate) fn call(name: &str, a: &[Value]) -> Option<R<Value>> {
    let r = match name {
        "Json.canonical" => Value::text(shadow_core::canonical(&json(a.first()))),
        "Json.without" => {
            let mut j = json(a.first());
            if let serde_json::Value::Object(m) = &mut j {
                m.shift_remove(a.get(1).and_then(|v| v.as_str()).unwrap_or_default());
            }
            Value::Json(Arc::new(j))
        }
        "Hash.of" => match shadow_core::hash::try_hash_of(&json(a.first())) {
            Ok(h) => Value::text(h),
            Err(e) => return Some(fail("runtime", e.to_string())),
        },
        "Hash.matches" => Value::Bool(hashes_to(a.first().and_then(|v| v.as_str()).unwrap_or_default(), &json(a.get(1)))),
        "Secret.pick" => {
            if let Some(n) = a.first().and_then(Value::env_secret_name) {
                return Some(fail("runtime", format!("secret {n} is sealed to the environment, so it has no fields to pick")));
            }
            let s = match a.first() {
                Some(Value::Secret(v)) => v.as_str().unwrap_or_default().to_string(),
                _ => return Some(fail("runtime", "Secret.pick picks from a Secret<Text>")),
            };
            Value::Secret(Arc::new(Value::text(secret_pick(&s, a.get(1).and_then(|v| v.as_str()).unwrap_or_default()))))
        }
        "Secrets.deriveHmac" => return Some(crate::crypto::derive_hmac(a)),
        "Secret.equals" => {
            if let Some(n) = a.first().and_then(Value::env_secret_name) {
                return Some(fail(
                    "runtime",
                    format!("secret {n} is sealed to the environment: compare with Secrets.matches({n}, text), which needs the Secrets effect"),
                ));
            }
            let s = match a.first() {
                Some(Value::Secret(v)) => v.as_str().unwrap_or_default().to_string(),
                _ => return Some(fail("runtime", "Secret.equals compares a Secret<Text>")),
            };
            Value::Bool(same_bytes(s.as_bytes(), a.get(1).and_then(|v| v.as_str()).unwrap_or_default().as_bytes()))
        }
        _ if is_platform_builtin(name) => {
            let Some(p) = get() else { return Some(fail("runtime", format!("{name} needs the platform's checks, which this program was started without"))) };
            return Some(match p.call(name, a)? {
                Ok(v) => Ok(v),
                Err(e) => fail("runtime", e),
            });
        }
        _ => return None,
    };
    Some(Ok(r))
}

#[cfg(test)]
mod secret_pick_tests {
    use super::secret_pick;

    #[test]
    fn picks_a_field_and_never_fails() {
        assert_eq!(secret_pick(r#"{"token":"abc","n":{"b":1,"a":2}}"#, "token"), "abc");
        assert_eq!(secret_pick(r#"{"token":"abc","n":{"b":1,"a":2}}"#, "n"), r#"{"a":2,"b":1}"#);
        assert_eq!(secret_pick(r#"{"token":"abc"}"#, "missing"), "");
        assert_eq!(secret_pick("not json", "token"), "");
        assert_eq!(secret_pick(r#"["token"]"#, "token"), "");
    }
}
