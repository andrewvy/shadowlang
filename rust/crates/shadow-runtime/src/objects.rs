//! The `Objects` effect: a program's objects in an object store (a bucket or a folder, through
//! shadow-store's backends), with the compare-and-swap writes the store gives.
//!
//! - `Objects.get(key): Option<StoredObject>` (`{body, etag}`)
//! - `Objects.putIfAbsent(key, body): Bool` (false: the key exists)
//! - `Objects.putIfMatch(key, body, etag: Option<Text>): Option<Text>` (the new tag, or None when
//!   the object's tag is not the one given; None as the tag: only if there is no object)
//! - `Objects.list(prefix, cursor: Option<Text>): ObjectPage` (`{keys, next}`: at most
//!   [PAGE] keys in byte order after the cursor, `next` set when there are more)
//! - `Objects.delete(key): Bool` (false: there was none)
//!
//! A grant can be narrowed to a prefix (`Objects<uploads/>`): each call's key, or a listing's
//! prefix, must start with it ([effect_target] is what the grant is checked against).
//!
//! Every handler (served, `shadow test`) runs the same [perform] over its own store.

use crate::eval::{Error, rt_error};
use crate::value::{Fields, Value};
use shadow_store::ObjectStore;

/// Most keys one `Objects.list` answers.
pub const PAGE: usize = 1000;
/// Longest key, in bytes.
pub const MAX_KEY: usize = 1024;

/// Is this an operation of the `Objects` effect?
pub fn is_op(op: &str) -> bool {
    op.starts_with("Objects.")
}

/// What a call names, for its grant: `Objects<key>` (a listing: `Objects<prefix>`).
pub fn effect_target(op: &str, args: &[Value]) -> Option<String> {
    is_op(op).then(|| format!("Objects<{}>", args.first().and_then(|v| v.as_str()).unwrap_or_default()))
}

/// A key a store can hold safely, whatever its backend (a folder too): up to [MAX_KEY] bytes, no
/// control characters or `\`, not starting with `/`, and no empty, `.` or `..` part.
pub fn key_ok(k: &str) -> bool {
    !k.is_empty()
        && k.len() <= MAX_KEY
        && !k.starts_with('/')
        && !k.chars().any(|c| c.is_control() || c == '\\')
        && k.split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}

/// A prefix to list under: empty (everything the grant allows), or a key, or a key and a final `/`.
pub fn prefix_ok(p: &str) -> bool {
    p.is_empty() || key_ok(p.strip_suffix('/').unwrap_or(p))
}

fn text(args: &[Value], i: usize) -> String {
    args.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string()
}

fn opt_text(args: &[Value], i: usize) -> Option<String> {
    match args.get(i) {
        Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().and_then(|v| v.as_str()).map(str::to_string),
        _ => None,
    }
}

fn store_err(op: &str, e: shadow_store::StoreError) -> Error {
    rt_error("store", format!("{op}: {e}"))
}

/// One `Objects.*` call against `store`.
pub async fn perform(store: &dyn ObjectStore, op: &str, args: &[Value]) -> Result<Value, Error> {
    let key = text(args, 0);
    if op == "Objects.list" {
        if !prefix_ok(&key) {
            return Err(rt_error("runtime", format!("Objects.list: {key:?} is not a prefix (keys are parts joined by /, without empty, . or .. parts)")));
        }
    } else if !key_ok(&key) {
        return Err(rt_error(
            "runtime",
            format!(
                "{op}: {key:?} is not a key: up to {MAX_KEY} bytes, parts joined by / (none empty, . or ..), no control characters or \\, not starting with /"
            ),
        ));
    }
    match op {
        "Objects.get" => {
            let o = store.get(&key).await.map_err(|e| store_err(op, e))?;
            Ok(Value::opt(o.map(|o| {
                let mut f = Fields::new();
                f.insert("body".into(), Value::text(o.body));
                f.insert("etag".into(), Value::text(o.etag));
                Value::rec(f)
            })))
        }
        "Objects.putIfAbsent" => Ok(Value::Bool(store.put_if_absent(&key, &text(args, 1)).await.map_err(|e| store_err(op, e))?)),
        "Objects.putIfMatch" => {
            let etag = opt_text(args, 2);
            let tag = store.put_if_match(&key, &text(args, 1), etag.as_deref()).await.map_err(|e| store_err(op, e))?;
            Ok(Value::opt(tag.map(Value::text)))
        }
        "Objects.list" => {
            let cursor = opt_text(args, 1);
            let mut keys = store.list(&key).await.map_err(|e| store_err(op, e))?;
            keys.retain(|k| k.starts_with(&key) && cursor.as_ref().is_none_or(|c| k.as_str() > c.as_str()));
            keys.sort();
            keys.dedup();
            let more = keys.len() > PAGE;
            keys.truncate(PAGE);
            let next = if more { keys.last().cloned() } else { None };
            let mut f = Fields::new();
            f.insert("keys".into(), Value::list(keys.into_iter().map(Value::text).collect()));
            f.insert("next".into(), Value::opt(next.map(Value::text)));
            Ok(Value::rec(f))
        }
        "Objects.delete" => match store.delete(&key).await {
            Ok(b) => Ok(Value::Bool(b)),
            Err(e) => Err(store_err(op, e)),
        },
        _ => Err(rt_error("runtime", format!("no Objects operation {op}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_and_prefixes() {
        for k in ["a", "p/abc/defs/sh1_x", "human:you/x", "a.b/c-d_e"] {
            assert!(key_ok(k), "{k}");
        }
        for k in ["", "/a", "a//b", "a/", "a/../b", "..", "./a", "a\\b", "a\nb", &"x".repeat(MAX_KEY + 1)] {
            assert!(!key_ok(k), "{k:?}");
        }
        for p in ["", "a", "a/", "p/abc/"] {
            assert!(prefix_ok(p), "{p}");
        }
        for p in ["/", "/a", "a//", "../"] {
            assert!(!prefix_ok(p), "{p:?}");
        }
    }
}
