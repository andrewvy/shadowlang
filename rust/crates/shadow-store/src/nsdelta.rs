//! Namespaces stored as changes, inside format 2 stores (shadow_store::packed).
//!
//! A namespace maps every name of a branch to a hash, so each edit writes the whole map again
//! though it changes a few names. In a pack, a namespace may instead be stored as the change
//! from one written or read before:
//!
//!   {"v":2,"base":"<ns hash>","add":{"name":"hash",...},"remove":["name",...]}
//!
//! What else a namespace keeps (`"friends":{...}`, `"written":{...}`: see
//! `shadow_core::verify::namespace_value`) is small, and a change holds all of it, also the
//! parts this build does not know.
//!
//! Its key is still the hash of the full namespace. The store rebuilds that,
//! `{"v":1,"names":{...}}` with names in UTF-16 order, before anyone sees it, so the codebase
//! checks its hash exactly as it does for a namespace stored whole, and code that copies
//! objects to another store (library publishing, kept copies) copies the whole namespace.
//! A namespace is stored whole when its chain of bases would pass 32 links, when the change
//! is bigger than half the map, or when rebuilding it would not give back the same bytes.

use serde_json::{Map, Value};
use shadow_core::hash::utf16_cmp;
use std::collections::BTreeMap;

/// The longest chain of bases a namespace stored as a change may have.
pub const MAX_CHAIN: usize = 32;

/// Names to hashes, in UTF-16 order.
pub type Names = Vec<(String, String)>;

/// About how many bytes of memory they take.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn in_memory(names: &Names) -> usize {
    names.iter().map(|(n, h)| size_of::<(String, String)>() + n.len() + h.len()).sum()
}

/// What a namespace keeps beside its names, by the name of the part.
pub type Parts = Map<String, Value>;

/// The whole namespace as the codebase writes it: `{"v":1,"names":{...}}`, names in UTF-16
/// order, then the other parts it has.
pub fn render_full(names: &Names, parts: &Parts) -> String {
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
    push_parts(&mut out, parts);
    out.push('}');
    out
}

fn push_parts(out: &mut String, parts: &Parts) {
    for (part, value) in parts {
        out.push_str(&format!(",{}:{value}", serde_json::to_string(part).expect("a string")));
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
    Full { names: Names, parts: Parts },
    Change { base: String, add: Names, remove: Vec<String>, parts: Parts },
}

pub fn parse(body: &str) -> Option<Stored> {
    let Value::Object(v) = serde_json::from_str(body).ok()? else { return None };
    let parts = |form: &[&str]| v.iter().filter(|(k, _)| *k != "v" && !form.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    match v.get("v")?.as_u64()? {
        1 => Some(Stored::Full { names: sorted(string_map(v.get("names")?)?), parts: parts(&["names"]) }),
        2 => Some(Stored::Change {
            base: v.get("base")?.as_str()?.to_string(),
            add: string_map(v.get("add")?)?,
            remove: v.get("remove")?.as_array()?.iter().map(|n| n.as_str().map(str::to_string)).collect::<Option<_>>()?,
            parts: parts(&["base", "add", "remove"]),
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

pub fn render_change(base: &str, add: &Names, remove: &[String], parts: &Parts) -> String {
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
    push_parts(&mut out, parts);
    out.push('}');
    out
}

/// How to store `names` (and the namespace's other `parts`), given namespaces this process
/// knows (hash, names, links to a whole one): as a change from the closest one, if that is
/// worth it.
pub fn encode(names: &Names, parts: &Parts, known: &[(String, std::sync::Arc<Names>, usize)]) -> Option<(String, usize)> {
    // Sizes first, without building any change: only the closest base's change is rendered.
    let (size, h, base, depth) =
        known.iter().filter(|(_, _, depth)| *depth < MAX_CHAIN).map(|(h, base, depth)| (diff_size(base, names), h, base, *depth)).min_by_key(|c| c.0)?;
    if size * 2 > names.len() {
        return None;
    }
    let (add, remove) = diff(base, names);
    Some((render_change(h, &add, &remove, parts), depth + 1))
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
        let none = Parts::new();
        let (body, depth) = encode(&next, &none, &[("base0".into(), Arc::new(base.clone()), 0)]).unwrap();
        assert_eq!(depth, 1);
        assert_eq!(body, r#"{"v":2,"base":"base0","add":{"b":"h9","e":"h7"},"remove":["d"]}"#);
        let Some(Stored::Change { base: b, add, remove, parts }) = parse(&body) else { panic!() };
        assert_eq!((b.as_str(), &parts), ("base0", &none));
        assert_eq!(apply(&base, &add, &remove), next);
        // Whole namespaces render as the codebase writes them: names in UTF-16 order, which puts
        // "😀" (a surrogate pair) before "ｆ" (U+FF46), the other way round from byte order.
        assert_eq!(render_full(&next, &none), r#"{"v":1,"names":{"a":"h1","b":"h9","c":"h3","e":"h7","😀":"h6","ｆ":"h5"}}"#);
        let Some(Stored::Full { names: n, parts }) = parse(&render_full(&next, &none)) else { panic!() };
        assert_eq!((n, parts), (next, none));
    }

    /// What a namespace keeps beside its names goes with both forms, whole: who may look inside
    /// its opaque types, what its code was written with, and a part of a newer build's.
    #[test]
    fn a_change_holds_the_other_parts() {
        let base = names(&[("a", "h1"), ("b", "h1"), ("c", "h3"), ("d", "h4")]);
        let next = names(&[("a", "h1"), ("b", "h1"), ("c", "h5"), ("d", "h4")]);
        let rest = r#""friends":{"Email":["a","c"]},"later":{"x":1},"written":{"c":{"h1":"b"}}"#;
        let Value::Object(parts) = serde_json::from_str(&format!("{{{rest}}}")).unwrap() else { panic!() };
        let full = render_full(&next, &parts);
        assert_eq!(full, format!(r#"{{"v":1,"names":{{"a":"h1","b":"h1","c":"h5","d":"h4"}},{rest}}}"#));
        assert!(matches!(parse(&full), Some(Stored::Full { names: n, parts: p }) if n == next && p == parts));
        let (body, _) = encode(&next, &parts, &[("base0".into(), Arc::new(base.clone()), 0)]).unwrap();
        assert_eq!(body, format!(r#"{{"v":2,"base":"base0","add":{{"c":"h5"}},"remove":[],{rest}}}"#));
        let Some(Stored::Change { add, remove, parts, .. }) = parse(&body) else { panic!() };
        assert_eq!(render_full(&apply(&base, &add, &remove), &parts), full);
    }

    #[test]
    fn big_changes_and_long_chains_are_stored_whole() {
        let none = Parts::new();
        let base = names(&[("a", "1"), ("b", "2"), ("c", "3"), ("d", "4")]);
        let most = names(&[("a", "9"), ("b", "9"), ("c", "9"), ("d", "4")]);
        assert!(encode(&most, &none, &[("x".into(), Arc::new(base.clone()), 0)]).is_none(), "3 of 4 names changed");
        let one = names(&[("a", "9"), ("b", "2"), ("c", "3"), ("d", "4")]);
        assert!(encode(&one, &none, &[("x".into(), Arc::new(base.clone()), MAX_CHAIN)]).is_none(), "the chain would be too long");
        assert_eq!(encode(&one, &none, &[("x".into(), Arc::new(base.clone()), MAX_CHAIN - 1)]).unwrap().1, MAX_CHAIN);
        assert!(encode(&one, &none, &[]).is_none());
        // The closest base wins.
        let (body, _) = encode(&one, &none, &[("far".into(), Arc::new(most), 0), ("near".into(), Arc::new(base), 3)]).unwrap();
        assert!(body.contains(r#""base":"near""#));
    }
}
