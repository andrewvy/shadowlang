//! Namespaces stored as changes, inside format 2 stores (shadow_store::packed).
//!
//! A namespace maps every name of a branch to a hash, so each edit writes the whole map again
//! though it changes a few names. In a pack, a namespace may instead be stored as the change
//! from one written or read before:
//!
//!   {"v":2,"base":"<ns hash>","add":{"name":"hash",...},"remove":["name",...]}
//!
//! What its code was written with (`"written":{...}`, which few namespaces have: see
//! `shadow_core::verify::namespace_value`) is small, and a change holds all of it.
//!
//! Its key is still the hash of the full namespace. The store rebuilds that,
//! `{"v":1,"names":{...}}` with names in UTF-16 order, before anyone sees it, so the codebase
//! checks its hash exactly as it does for a namespace stored whole, and code that copies
//! objects to another store (library publishing, kept copies) copies the whole namespace.
//! A namespace is stored whole when its chain of bases would pass 32 links, when the change
//! is bigger than half the map, or when rebuilding it would not give back the same bytes.

use serde_json::Value;
use shadow_core::hash::utf16_cmp;
use std::collections::BTreeMap;

/// The longest chain of bases a namespace stored as a change may have.
pub const MAX_CHAIN: usize = 32;

/// Names to hashes, in UTF-16 order.
pub type Names = Vec<(String, String)>;

/// The whole namespace as the codebase writes it: `{"v":1,"names":{...}}`, names in UTF-16
/// order, then `written` if it has any.
pub fn render_full(names: &Names, written: Option<&Value>) -> String {
    let mut out = String::with_capacity(names.len() * 64 + 32);
    out.push_str(r#"{"v":1,"names":{"#);
    for (i, (n, h)) in names.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(&serde_json::to_string(n).expect("a string"));
        out.push(':');
        out.push_str(&serde_json::to_string(h).expect("a string"));
    }
    out.push('}');
    push_written(&mut out, written);
    out.push('}');
    out
}

fn push_written(out: &mut String, written: Option<&Value>) {
    if let Some(w) = written {
        out.push_str(r#","written":"#);
        out.push_str(&w.to_string());
    }
}

fn sorted(mut names: Names) -> Names {
    names.sort_by(|a, b| utf16_cmp(&a.0, &b.0));
    names
}

fn string_map(v: &Value) -> Option<Names> {
    v.as_object()?.iter().map(|(k, v)| Some((k.clone(), v.as_str()?.to_string()))).collect()
}

/// A stored namespace, either form.
pub enum Stored {
    Full { names: Names, written: Option<Value> },
    Change { base: String, add: Names, remove: Vec<String>, written: Option<Value> },
}

pub fn parse(body: &str) -> Option<Stored> {
    let mut v: Value = serde_json::from_str(body).ok()?;
    let written = v.get_mut("written").map(Value::take);
    match v.get("v")?.as_u64()? {
        1 => Some(Stored::Full { names: sorted(string_map(v.get("names")?)?), written }),
        2 => Some(Stored::Change {
            base: v.get("base")?.as_str()?.to_string(),
            add: string_map(v.get("add")?)?,
            remove: v.get("remove")?.as_array()?.iter().map(|n| n.as_str().map(str::to_string)).collect::<Option<_>>()?,
            written,
        }),
        _ => None,
    }
}

/// Apply a change to its base.
pub fn apply(base: &Names, add: &Names, remove: &[String]) -> Names {
    let mut m: BTreeMap<&str, &str> = base.iter().map(|(n, h)| (n.as_str(), h.as_str())).collect();
    for n in remove {
        m.remove(n.as_str());
    }
    for (n, h) in add {
        m.insert(n, h);
    }
    sorted(m.into_iter().map(|(n, h)| (n.to_string(), h.to_string())).collect())
}

/// The change from `base` to `names`: (add, remove).
pub fn diff(base: &Names, names: &Names) -> (Names, Vec<String>) {
    let b: BTreeMap<&str, &str> = base.iter().map(|(n, h)| (n.as_str(), h.as_str())).collect();
    let t: BTreeMap<&str, &str> = names.iter().map(|(n, h)| (n.as_str(), h.as_str())).collect();
    let add = sorted(t.iter().filter(|(n, h)| b.get(*n) != Some(*h)).map(|(n, h)| (n.to_string(), h.to_string())).collect());
    let mut remove: Vec<String> = b.keys().filter(|n| !t.contains_key(*n)).map(|n| n.to_string()).collect();
    remove.sort_by(|a, b| utf16_cmp(a, b));
    (add, remove)
}

pub fn render_change(base: &str, add: &Names, remove: &[String], written: Option<&Value>) -> String {
    let add_obj: String = add
        .iter()
        .map(|(n, h)| format!("{}:{}", serde_json::to_string(n).expect("a string"), serde_json::to_string(h).expect("a string")))
        .collect::<Vec<_>>()
        .join(",");
    let mut out = format!(
        r#"{{"v":2,"base":{},"add":{{{add_obj}}},"remove":{}"#,
        serde_json::to_string(base).expect("a string"),
        serde_json::to_string(remove).expect("strings")
    );
    push_written(&mut out, written);
    out.push('}');
    out
}

/// How to store `names` (and what their code was `written` with), given namespaces this
/// process knows (hash, names, links to a whole one): as a change from the closest one, if
/// that is worth it.
pub fn encode(names: &Names, written: Option<&Value>, known: &[(String, std::sync::Arc<Names>, usize)]) -> Option<(String, usize)> {
    // Sizes first, without building any change: only the closest base's change is rendered.
    let (size, h, base, depth) =
        known.iter().filter(|(_, _, depth)| *depth < MAX_CHAIN).map(|(h, base, depth)| (diff_size(base, names), h, base, *depth)).min_by_key(|c| c.0)?;
    if size * 2 > names.len() {
        return None;
    }
    let (add, remove) = diff(base, names);
    Some((render_change(h, &add, &remove, written), depth + 1))
}

/// How many names `diff` would add or remove, by one walk through both (each in UTF-16 order,
/// as `sorted` leaves them; anything else is counted through `diff`).
fn diff_size(base: &Names, names: &Names) -> usize {
    let in_order = |n: &Names| n.windows(2).all(|w| utf16_cmp(&w[0].0, &w[1].0) == std::cmp::Ordering::Less);
    if !in_order(base) || !in_order(names) {
        let (add, remove) = diff(base, names);
        return add.len() + remove.len();
    }
    let (mut i, mut j, mut n) = (0, 0, 0);
    while i < base.len() && j < names.len() {
        match utf16_cmp(&base[i].0, &names[j].0) {
            std::cmp::Ordering::Less => {
                n += 1;
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                n += 1;
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                n += usize::from(base[i].1 != names[j].1);
                i += 1;
                j += 1;
            }
        }
    }
    n + (base.len() - i) + (names.len() - j)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    fn names(pairs: &[(&str, &str)]) -> Names {
        sorted(pairs.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect())
    }

    #[test]
    fn diff_size_counts_what_diff_finds() {
        let a = names(&[("a", "h1"), ("b", "h2"), ("c", "h3"), ("d", "h4"), ("ｆ", "h5"), ("😀", "h6")]);
        let b = names(&[("a", "h1"), ("b", "h9"), ("c", "h3"), ("ｆ", "h5"), ("😀", "h6"), ("e", "h7")]);
        for (x, y) in [(&a, &b), (&b, &a), (&a, &a), (&a, &Names::new()), (&Names::new(), &b)] {
            let (add, remove) = diff(x, y);
            assert_eq!(diff_size(x, y), add.len() + remove.len());
        }
    }

    #[test]
    fn a_change_rebuilds_the_namespace_it_came_from() {
        let base = names(&[("a", "h1"), ("b", "h2"), ("c", "h3"), ("d", "h4"), ("ｆ", "h5"), ("😀", "h6")]);
        let next = names(&[("a", "h1"), ("b", "h9"), ("c", "h3"), ("ｆ", "h5"), ("😀", "h6"), ("e", "h7")]);
        let (body, depth) = encode(&next, None, &[("base0".into(), Arc::new(base.clone()), 0)]).unwrap();
        assert_eq!(depth, 1);
        assert_eq!(body, r#"{"v":2,"base":"base0","add":{"b":"h9","e":"h7"},"remove":["d"]}"#);
        let Some(Stored::Change { base: b, add, remove, written: None }) = parse(&body) else { panic!() };
        assert_eq!(b, "base0");
        assert_eq!(apply(&base, &add, &remove), next);
        // Whole namespaces render as the codebase writes them: names in UTF-16 order, which puts
        // "😀" (a surrogate pair) before "ｆ" (U+FF46), the other way round from byte order.
        assert_eq!(render_full(&next, None), r#"{"v":1,"names":{"a":"h1","b":"h9","c":"h3","e":"h7","😀":"h6","ｆ":"h5"}}"#);
        let Some(Stored::Full { names: n, written: None }) = parse(&render_full(&next, None)) else { panic!() };
        assert_eq!(n, next);
    }

    /// What code was written with goes with both forms, whole.
    #[test]
    fn a_change_holds_what_the_code_was_written_with() {
        let base = names(&[("a", "h1"), ("b", "h1"), ("c", "h3"), ("d", "h4")]);
        let next = names(&[("a", "h1"), ("b", "h1"), ("c", "h5"), ("d", "h4")]);
        let written = serde_json::json!({ "c": { "h1": "b" } });
        let full = render_full(&next, Some(&written));
        assert_eq!(full, r#"{"v":1,"names":{"a":"h1","b":"h1","c":"h5","d":"h4"},"written":{"c":{"h1":"b"}}}"#);
        assert!(matches!(parse(&full), Some(Stored::Full { names: n, written: Some(w) }) if n == next && w == written));
        let (body, _) = encode(&next, Some(&written), &[("base0".into(), Arc::new(base.clone()), 0)]).unwrap();
        assert_eq!(body, r#"{"v":2,"base":"base0","add":{"c":"h5"},"remove":[],"written":{"c":{"h1":"b"}}}"#);
        let Some(Stored::Change { add, remove, written: Some(w), .. }) = parse(&body) else { panic!() };
        assert_eq!(render_full(&apply(&base, &add, &remove), Some(&w)), full);
    }

    #[test]
    fn big_changes_and_long_chains_are_stored_whole() {
        let base = names(&[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")]);
        let most = names(&[("a", "9"), ("b", "9"), ("c", "9"), ("d", "4")]);
        assert!(encode(&most, None, &[("x".into(), Arc::new(base.clone()), 0)]).is_none(), "3 of 4 names changed");
        let one = names(&[("a", "9"), ("b", "2"), ("c", "3"), ("d", "4")]);
        assert!(encode(&one, None, &[("x".into(), Arc::new(base.clone()), MAX_CHAIN)]).is_none(), "the chain would be too long");
        assert_eq!(encode(&one, None, &[("x".into(), Arc::new(base.clone()), MAX_CHAIN - 1)]).unwrap().1, MAX_CHAIN);
        assert!(encode(&one, None, &[]).is_none());
        // The closest base wins.
        let (body, _) = encode(&one, None, &[("far".into(), Arc::new(most), 0), ("near".into(), Arc::new(base), 3)]).unwrap();
        assert!(body.contains(r#""base":"near""#));
    }
}
