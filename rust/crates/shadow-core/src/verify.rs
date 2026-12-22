//! Content-address checks for stored objects: every immutable object must hash to its key.
//!
//! Signatures (releases, trust entries, environment records) are checked by the
//! deploy crate; this module checks only what the key promises about the body.

use crate::ast::DEF_FORM;
use crate::error::ShadowError;
use crate::hash::{HashVersion, canonical, checkable_version, short_hash, try_hash_with, utf16_cmp, version_for};
use crate::nested;
use crate::strip::def_key_with;
use base64::Engine;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// What kind of object a key names, and so what its key promises.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Def,
    Bundle,
    Namespace,
    Patch,
    Release,
    Evidence,
    PublicKey,
    /// `assets/<hex sha256>`: a source asset's bytes.
    Asset,
    /// Mutable or free-form: refs, data, events, pending requests, trust log, ...
    Other,
}

pub fn kind_of(key: &str) -> Kind {
    let prefix = key.split('/').next().unwrap_or("");
    match prefix {
        "defs" => Kind::Def,
        "bundles" => Kind::Bundle,
        "ns" => Kind::Namespace,
        "patches" => Kind::Patch,
        "releases" => Kind::Release,
        "evidence" => Kind::Evidence,
        "keys" => Kind::PublicKey,
        "assets" => Kind::Asset,
        _ => Kind::Other,
    }
}

/// `Codebase.bundleKey(entries)`: the key of the bundle for these entry points.
pub fn bundle_key<'a>(entries: impl IntoIterator<Item = &'a str>) -> String {
    let mut seen: Vec<&str> = Vec::new();
    for e in entries {
        if !seen.contains(&e) {
            seen.push(e);
        }
    }
    seen.sort_by(|a, b| utf16_cmp(a, b));
    // A bundle takes its entry points' hash version (an sh1 environment keeps
    // sh1 bundles until it is rehashed).
    let v = version_for(seen.iter().copied());
    bundle_key_with(v, &seen)
}

fn bundle_key_with(v: &HashVersion, sorted_unique: &[&str]) -> String {
    let h = try_hash_with(v, &json!({ "bundle": sorted_unique })).expect("strings always hash");
    format!("bundles/{h}")
}

/// `pubKeyPath(keyIdOf(blob))`: where a published SSH public key lives.
pub fn pub_key_path(blob: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(blob));
    let id = b64.trim_end_matches('=').replace('/', "_").replace('+', "-");
    format!("keys/{id}.pub")
}

/// What a namespace's key is the hash of: its names (`{"name": "hash", ...}`), and the parts it
/// keeps beside them (the codebase crate's `friends` and `written`), each by its name. A part
/// that is empty is left out, so a namespace that keeps nothing there hashes as its names alone.
pub fn namespace_value(names: Value, parts: impl IntoIterator<Item = (String, Value)>) -> Value {
    let mut v = json!({ "ns": names });
    for (part, value) in parts {
        if value.as_object().is_none_or(|m| !m.is_empty()) {
            v[part] = value;
        }
    }
    v
}

/// The parts a stored namespace keeps beside its names: everything in it that is neither them
/// nor the version of its form, whether this build knows the part or not.
pub fn namespace_parts(stored: &Value) -> impl Iterator<Item = (String, Value)> {
    let parts = stored.as_object().into_iter().flatten().filter(|(k, _)| !matches!(k.as_str(), "v" | "names"));
    parts.map(|(k, v)| (k.clone(), v.clone()))
}

/// Check that an object's body matches what its key promises.
pub fn check_object(key: &str, body: &str) -> Result<(), String> {
    let kind = kind_of(key);
    if kind == Kind::PublicKey {
        // "ssh-ed25519 AAAA... [comment]"
        let b64 = body.split_whitespace().nth(1).ok_or_else(|| format!("{key}: not an OpenSSH public key"))?;
        let blob = base64::engine::general_purpose::STANDARD.decode(b64).map_err(|_| format!("{key}: not an OpenSSH public key"))?;
        let want = pub_key_path(&blob);
        return if want == key { Ok(()) } else { Err(format!("{key}: key fingerprint does not match its name")) };
    }
    if kind == Kind::Asset {
        return crate::asset::read_asset_body(key, body).map(|_| ());
    }
    if kind == Kind::Other {
        return Ok(()); // counters and markers need not be JSON
    }
    nested::read(body, |value: Value| check_json(key, kind, &value))
        .unwrap_or_else(|_| Err(format!("{key}: {}", nested::too_deep(body).unwrap_or("body is not JSON".into()))))
}

fn check_json(key: &str, kind: Kind, value: &Value) -> Result<(), String> {
    let tail = key.split_once('/').map(|(_, t)| t).unwrap_or("");
    // Every content-addressed key names its hash version; check with that one.
    let v = checkable_version(tail).map_err(|e| format!("{key}: {e}"))?;
    let addressed = |expected: Result<String, String>| -> Result<(), String> {
        let expected = expected?;
        if expected == tail { Ok(()) } else { Err(format!("{key}: content hashes to {}, not to its key", short_hash(&expected))) }
    };
    let hash = |value: &Value| try_hash_with(v, value).map_err(|e| format!("{key}: {e}"));
    match kind {
        Kind::Def => {
            let ok_shape = value.get("members").is_some_and(Value::is_array) || value.get("def").is_some_and(Value::is_object);
            if !ok_shape {
                return Err(format!("{key}: not a stored definition"));
            }
            let form = value.get("v").and_then(Value::as_u64);
            addressed(def_key_with(v, value).map_err(|e| format!("{key}: {e}"))).map_err(|e| match form {
                Some(v) if v > DEF_FORM.into() => format!("{key}: {}", ShadowError::newer("a definition in a form that").text),
                _ => e,
            })
        }
        Kind::Bundle => {
            let roots = value.get("roots").and_then(Value::as_array);
            let defs = value.get("defs").and_then(Value::as_object);
            let (Some(roots), Some(defs)) = (roots, defs) else { return Err(format!("{key}: not a bundle")) };
            let roots: Option<Vec<&str>> = roots.iter().map(Value::as_str).collect();
            let Some(roots) = roots else { return Err(format!("{key}: not a bundle")) };
            let mut unique: Vec<&str> = Vec::new();
            for r in &roots {
                if !unique.contains(r) {
                    unique.push(r);
                }
            }
            unique.sort_by(|a, b| utf16_cmp(a, b));
            if bundle_key_with(v, &unique) != key {
                return Err(format!("{key}: does not match the entry points it lists"));
            }
            for (k, d) in defs {
                let dv = checkable_version(k).map_err(|e| format!("{key}: {e}"))?;
                if def_key_with(dv, d).ok().as_deref() != Some(k.as_str()) {
                    return Err(format!("{key}: definition {} does not hash to its key", short_hash(k)));
                }
            }
            Ok(())
        }
        Kind::Namespace => {
            let empty = Map::new();
            let names = value.get("names").and_then(Value::as_object).unwrap_or(&empty);
            let mut sorted: Vec<(&String, &Value)> = names.iter().collect();
            sorted.sort_by(|a, b| utf16_cmp(a.0, b.0));
            let sorted: Map<String, Value> = sorted.into_iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            let sorted = Value::Object(sorted);
            // canonical() sorts too, so this compares sets.
            if canonical(&sorted) != canonical(&Value::Object(names.clone())) {
                return Err(format!("{key}: names must be sorted"));
            }
            // It would take the names' place in what is hashed.
            if value.get("ns").is_some() {
                return Err(format!("{key}: not a namespace"));
            }
            addressed(hash(&namespace_value(sorted, namespace_parts(value))))
        }
        Kind::Patch | Kind::Evidence => addressed(hash(value)),
        Kind::Release => match value.get("release") {
            Some(r) => addressed(hash(r)),
            None => Err(format!("{key}: not a release")),
        },
        Kind::PublicKey | Kind::Asset | Kind::Other => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn patch_must_hash_to_key() {
        let body = r#"{"v":1,"ops":[]}"#;
        let value: Value = serde_json::from_str(body).unwrap();
        for name in ["sh1", "sh2"] {
            let h = try_hash_with(crate::hash::version(name).unwrap(), &value).unwrap();
            assert!(check_object(&format!("patches/{h}"), body).is_ok());
        }
        assert!(check_object("patches/sh1_00000000000000000000000000000000", body).is_err());
        assert!(check_object("patches/sh9_00000000000000000000000000000000", body).is_err());
    }

    /// The names code was written with, and who may look inside its opaque types, are part of a
    /// namespace, so nobody can add or change them under its key. So is a part that only a newer
    /// build knows.
    #[test]
    fn a_namespace_hashes_with_what_it_keeps_beside_its_names() {
        let names = json!({ "a": "sh2_1", "b": "sh2_1", "c": "sh2_2" });
        let hash = |v: &Value| try_hash_with(crate::hash::write_version(), v).unwrap();
        let of = |part: &str, value: Value| hash(&namespace_value(names.clone(), [(part.to_string(), value)]));
        let plain = hash(&json!({ "ns": names }));
        assert_eq!(hash(&namespace_value(names.clone(), [])), plain);
        assert_eq!(of("written", json!({})), plain);
        for (part, value) in [("written", json!({ "c": { "sh2_1": "b" } })), ("friends", json!({ "Email": ["b"] })), ("later", json!({ "x": "b" }))] {
            let key = of(part, value.clone());
            assert_ne!(key, plain);
            let body = json!({ "v": 1, "names": names, part: value }).to_string();
            check_object(&format!("ns/{key}"), &body).unwrap();
            assert!(check_object(&format!("ns/{plain}"), &body).is_err(), "{part}");
            assert!(check_object(&format!("ns/{key}"), &body.replacen(r#""b""#, r#""a""#, 1)).is_err(), "{part}");
        }
        // Other names can't hide behind the ones a key promises.
        let hidden = json!({ "v": 1, "names": { "a": "sh2_9" }, "ns": names }).to_string();
        assert!(check_object(&format!("ns/{plain}"), &hidden).is_err());
    }

    /// A definition of the most levels that stored JSON may nest is checked on any thread's stack.
    #[test]
    fn a_deep_definition_must_hash_to_its_key() {
        let def = |levels: usize| format!(r#"{{"v":1,"def":{{"body":{}{}}}}}"#, "[".repeat(levels - 2), "]".repeat(levels - 2));
        let check = move || {
            let body = def(nested::MAX_NESTING);
            let key = nested::read(&body, |v: Value| def_key_with(crate::hash::write_version(), &v)).unwrap().unwrap();
            check_object(&format!("defs/{key}"), &body).unwrap();
            let e = check_object(&format!("defs/{key}"), &def(nested::MAX_NESTING - 1)).unwrap_err();
            assert!(e.ends_with("not to its key"), "{e}");
            let e = check_object("defs/x", &def(nested::MAX_NESTING + 1)).unwrap_err();
            assert_eq!(e, "defs/x: it nests 8193 levels deep, and stored JSON may nest 8192");
        };
        std::thread::Builder::new().stack_size(1 << 20).spawn(check).unwrap().join().unwrap();
    }
}
