//! Stored JSON that nests deep.
//!
//! `serde_json` reads 127 levels, so that JSON from a stranger can't use up the stack. What
//! Shadowlang writes itself nests deeper than that: a statement holds the rest of its block, so
//! a function of 150 statements is 150 levels of JSON. Definitions and stored values are read
//! here, up to [`MAX_NESTING`] levels, on a stack made large enough for them.

use serde::de::{DeserializeOwned, Error};

/// The most levels stored JSON may nest. Nothing may write more than every reader takes, so
/// this number can grow and never shrink.
pub const MAX_NESTING: usize = 8192;

/// The most a definition may nest: less, because a bundle holds whole definitions inside.
pub const MAX_DEFINITION: usize = MAX_NESTING - 32;

/// Stack for a thread that recurses through code or stored values. The deepest code there may be
/// takes up to 32 MB of it (192 MB without optimization), and only pages that are touched use memory.
pub const STACK: usize = if cfg!(debug_assertions) { 256 << 20 } else { 64 << 20 };

/// What `serde_json` reads by itself.
const PLAIN: usize = 127;

/// Stack for one level of what [`on_stack`] runs. Frames are far larger without optimization.
const LEVEL: usize = if cfg!(debug_assertions) { 32 * 1024 } else { 4 * 1024 };

/// What `json` has beside its texts, in which brackets and commas are only characters.
fn beside_texts(json: &str) -> impl Iterator<Item = u8> {
    let mut bytes = json.bytes();
    std::iter::from_fn(move || {
        let b = bytes.next()?;
        if b == b'"' {
            while let Some(b) = bytes.next() {
                match b {
                    b'\\' => drop(bytes.next()),
                    b'"' => break,
                    _ => {}
                }
            }
        }
        Some(b)
    })
}

/// How many levels of lists and objects `json` nests: 0 for a number, 1 for `{}`.
pub fn nesting(json: &str) -> usize {
    let (mut depth, mut most) = (0usize, 0usize);
    for b in beside_texts(json) {
        match b {
            b'{' | b'[' => {
                depth += 1;
                most = most.max(depth);
            }
            b'}' | b']' => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    most
}

/// How many values `json` holds, itself included. An empty list or object counts as two.
pub fn values(json: &str) -> usize {
    1 + beside_texts(json).filter(|b| matches!(b, b',' | b'[' | b'{')).count()
}

/// Why `json` is not stored, and not read, if it nests too deep.
pub fn too_deep(json: &str) -> Option<String> {
    let levels = nesting(json);
    (levels > MAX_NESTING).then(|| format!("it nests {levels} levels deep, and stored JSON may nest {MAX_NESTING}"))
}

/// `serde_json::from_str` for JSON that Shadowlang stored, which may nest [`MAX_NESTING`] levels.
pub fn from_str<T: DeserializeOwned>(json: &str) -> serde_json::Result<T> {
    read(json, |x| x)
}

/// [`from_str`], and then `f` with what was read, on the same stack: for a walk through all of it.
pub fn read<T: DeserializeOwned, R>(json: &str, f: impl FnOnce(T) -> R) -> serde_json::Result<R> {
    let plain = serde_json::from_str(json);
    let levels = if plain.is_ok() { 0 } else { nesting(json) };
    if levels <= PLAIN {
        return plain.map(f);
    }
    if let Some(why) = too_deep(json) {
        return Err(serde_json::Error::custom(why));
    }
    on_stack(levels, || {
        let mut d = serde_json::Deserializer::from_str(json);
        d.disable_recursion_limit();
        let x = T::deserialize(&mut d)?;
        d.end()?;
        Ok(f(x))
    })
}

/// Run `f`, which recurses through something `levels` deep, with enough stack for it.
pub fn on_stack<R>(levels: usize, f: impl FnOnce() -> R) -> R {
    if levels <= PLAIN { f() } else { stacker::grow(levels * LEVEL, f) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ast::{Def, Expr, ExprKind, StoredDef, TermDef, Type};
    use serde_json::{Value, json};

    fn lists(n: usize) -> String {
        "[".repeat(n) + &"]".repeat(n)
    }

    #[test]
    fn nesting_counts_lists_and_objects() {
        assert_eq!(nesting("1"), 0);
        assert_eq!(nesting("{}"), 1);
        assert_eq!(nesting(r#"{"a": [1, {"b": 2}], "c": []}"#), 3);
        // Brackets in a text are not levels, whatever is escaped before its end.
        assert_eq!(nesting(r#"["[[[", "\"[[", "\\", "[\\\"["]"#), 1);
    }

    #[test]
    fn every_value_counts() {
        for (json, n) in [("1", 1), ("[1, 2]", 3), (r#"{"a": [1, {"b": 2}], "c": null}"#, 6), (r#"["[,", "{,\",", 1]"#, 4), ("[]", 2)] {
            assert_eq!(values(json), n, "{json}");
        }
    }

    #[test]
    fn deep_json_reads_as_shallow_json_does() {
        for n in [1, 127, 128, 129, 2000, MAX_NESTING] {
            let v: Value = from_str(&lists(n)).unwrap();
            on_stack(n, || {
                assert_eq!(v.to_string(), lists(n));
                drop(v);
            });
        }
    }

    #[test]
    fn json_that_is_too_deep_or_broken_is_refused() {
        let e = from_str::<Value>(&lists(MAX_NESTING + 1)).unwrap_err();
        assert_eq!(e.to_string(), "it nests 8193 levels deep, and stored JSON may nest 8192");
        assert!(from_str::<Value>("[1").is_err());
        assert!(from_str::<Value>(&format!("{} x", lists(200))).is_err(), "something after the value");
        assert!(from_str::<Value>(&"[".repeat(1_000_000)).is_err());
    }

    /// A function whose body is `n` statements.
    fn block(n: usize) -> StoredDef {
        let mut body = Expr::new(ExprKind::Lit { v: json!("end"), raw: false });
        for i in 0..n {
            let value = Box::new(Expr::new(ExprKind::Lit { v: json!(i), raw: false }));
            body = Expr::new(ExprKind::Let { n: "_".into(), t: None, value, body: Box::new(body), fields: 0 });
        }
        let sig = Type::Fn { params: vec![], ret: Box::new(Type::Text), eff: vec![] };
        let body = Expr::new(ExprKind::Lam { params: vec![], body: Box::new(body) });
        StoredDef::One { v: 1, def: Def::Fn(TermDef { sig, body, tparams: None, impl_: None, labels: None, spans: None }.into()) }
    }

    #[test]
    fn a_long_block_reads_back_the_same() {
        on_stack(MAX_NESTING, || {
            for n in [100, 150, MAX_NESTING - 10] {
                let d = block(n);
                let json = serde_json::to_string(&d).unwrap();
                assert!(nesting(&json) >= n);
                assert!(from_str::<StoredDef>(&json).unwrap() == d, "{n} statements");
            }
        });
    }
}
