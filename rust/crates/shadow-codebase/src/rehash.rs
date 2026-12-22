//! Moving a store's content-addressed objects to another hash version (`shadow store rehash`).
//!
//! Every object whose key is a hash of its content (definitions, namespaces, patches,
//! evidence, bundles) is rewritten bottom up: the hashes inside it are rehashed first, then
//! the object is stored under its hash in the target version. Nothing is deleted, so the old
//! objects stay readable until `shadow gc`, and the store keeps the map at `rehash/<old>`
//! (body: the new hash), so old `#hashes` in logs and links still resolve.
//!
//! Signed library releases cannot be re-signed here: a pin of one stays as it is, with the
//! code it mounts, until its publisher releases it again. The toolchain's own (unsigned)
//! std release is rehashed like code, which gives exactly what this toolchain builds.
//!
//! The same input always gives the same output, so anyone can re-derive a rehash to check
//! that it changed hashes and nothing else (an approver of a strict environment's move).

use crate::{CbResult, err, store_err};
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use shadow_core::ast::{TableDef, Type};
use shadow_core::hash::{self, HashVersion};
use shadow_core::nested;
use shadow_store::ObjectStore;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;

/// The kinds of content-addressed object, by key prefix, in the order a hash is looked for.
const KINDS: &[&str] = &["defs", "ns", "patches", "evidence", "bundles", "releases"];

/// Where `shadow store rehash` keeps the old-to-new map.
pub const MAP_PREFIX: &str = "rehash/";

pub struct Rehash {
    store: Arc<dyn ObjectStore>,
    to: &'static HashVersion,
    /// Old base hash (no `.N`) to new base hash; also the hashes already in the target that stay.
    map: HashMap<String, String>,
    /// Hashes that stay as they are, with everything they reach: signed libraries.
    frozen: HashSet<String>,
    in_progress: HashSet<String>,
    /// Writes held back: a dry run never sends them; otherwise `flush` does.
    unsent: Vec<(String, String)>,
    /// Objects written (or that would be), by kind.
    pub written: BTreeMap<&'static str, usize>,
    dry_run: bool,
    /// Use `rehash/<old>` entries already in the store instead of re-deriving them. Off by
    /// default: the map is a lookup aid for old `#hashes`, and a rehash re-derives everything
    /// from content, so nobody's earlier map is taken on trust.
    pub use_stored_map: bool,
}

impl Rehash {
    pub fn new(store: Arc<dyn ObjectStore>, to: &'static HashVersion, dry_run: bool) -> Rehash {
        Rehash {
            store,
            to,
            map: HashMap::new(),
            frozen: HashSet::new(),
            in_progress: HashSet::new(),
            unsent: Vec::new(),
            written: BTreeMap::new(),
            dry_run,
            use_stored_map: false,
        }
    }

    pub fn target(&self) -> &'static HashVersion {
        self.to
    }

    pub fn is_dry_run(&self) -> bool {
        self.dry_run
    }

    /// Fix what an old hash becomes, e.g. a std pin replaced by the toolchain's current one.
    pub fn seed(&mut self, old: &str, new: &str) {
        self.map.insert(base(old).to_string(), base(new).to_string());
    }

    /// Keep a hash as it is (and so everything it references), e.g. a signed library's code.
    pub fn freeze(&mut self, h: &str) {
        self.frozen.insert(base(h).to_string());
    }

    /// Old hash to new hash for every hash that changed so far.
    pub fn changed(&self) -> impl Iterator<Item = (&String, &String)> {
        self.map.iter().filter(|(a, b)| a != b)
    }

    /// The hash `h` becomes: `h` itself for anything that is not a content-addressed object
    /// in this store (record hashes, release hashes, trust entries), or that is frozen.
    pub fn hash<'a>(&'a mut self, h: &'a str) -> BoxFuture<'a, CbResult<String>> {
        Box::pin(async move {
            let (b, member) = split_member(h);
            if self.frozen.contains(b) {
                return Ok(h.to_string());
            }
            if let Some(n) = self.map.get(b) {
                return Ok(format!("{n}{member}"));
            }
            // A map entry from an earlier run (or seeded by someone else) in the store.
            if self.use_stored_map
                && let Some(n) = moved_to(self.store.as_ref(), b).await?
                && n.starts_with(&format!("{}_", self.to.name))
            {
                self.map.insert(b.to_string(), n.clone());
                return Ok(format!("{n}{member}"));
            }
            let mut found = None;
            for kind in KINDS {
                if let Some(o) = self.store.get(&format!("{kind}/{b}")).await.map_err(store_err)? {
                    found = Some((*kind, o.body));
                    break;
                }
            }
            let Some((kind, body)) = found else {
                return Ok(h.to_string());
            };
            if !self.in_progress.insert(b.to_string()) {
                return Err(err("integrity", format!("{} refers to itself through its own content", hash::short_hash(b))));
            }
            let value: Value = nested::from_str(&body).map_err(|_| err("integrity", format!("{kind}/{b} is not JSON")))?;
            if kind == "releases" && value.get("sig").is_some_and(|s| !s.is_null()) {
                self.in_progress.remove(b);
                self.frozen.insert(b.to_string());
                return Ok(h.to_string());
            }
            if kind == "ns" {
                self.freeze_signed_pins(&value).await?;
            }
            if kind == "defs" && self.freeze_if_signed_pin(b, &value).await? {
                self.in_progress.remove(b);
                return Ok(h.to_string());
            }
            let mut value = self.rewrite(value).await?;
            let new = self.key_of(kind, b, &mut value, &body)?;
            self.in_progress.remove(b);
            if new != b {
                self.put(format!("{kind}/{new}"), serde_json::to_string(&value).map_err(|e| err("internal", e.to_string()))?);
                *self.written.entry(kind).or_default() += 1;
                self.put(format!("{MAP_PREFIX}{b}"), json!({ "v": 1, "to": new }).to_string());
            }
            self.map.insert(b.to_string(), new.clone());
            Ok(format!("{new}{member}"))
        })
    }

    /// Before a namespace is rewritten: its pins of signed releases, and the names they mount,
    /// stay as they are (in whatever order the namespace lists them).
    async fn freeze_signed_pins(&mut self, ns: &Value) -> CbResult<()> {
        let Some(names) = ns.get("names").and_then(Value::as_object) else { return Ok(()) };
        for h in names.values().filter_map(Value::as_str) {
            let b = base(h).to_string();
            if self.frozen.contains(&b) || self.map.contains_key(&b) {
                continue;
            }
            if let Some(o) = self.store.get(&format!("defs/{b}")).await.map_err(store_err)?
                && let Ok(v) = nested::from_str::<Value>(&o.body)
            {
                self.freeze_if_signed_pin(&b, &v).await?;
            }
        }
        Ok(())
    }

    /// If `stored` is a pin of a signed release, freeze it and its exports. True if it was.
    async fn freeze_if_signed_pin(&mut self, b: &str, stored: &Value) -> CbResult<bool> {
        let d = &stored["def"];
        if d.get("kind").and_then(Value::as_str) != Some("lib") {
            return Ok(false);
        }
        let Some(rel) = d.get("release").and_then(Value::as_str) else { return Ok(false) };
        let signed = match self.store.get(&format!("releases/{rel}")).await.map_err(store_err)? {
            Some(o) => serde_json::from_str::<Value>(&o.body).ok().and_then(|v| v.get("sig").cloned()).is_some_and(|s| !s.is_null()),
            None => false,
        };
        if !signed {
            return Ok(false);
        }
        self.frozen.insert(b.to_string());
        self.frozen.insert(base(rel).to_string());
        for e in d.get("exports").and_then(Value::as_object).into_iter().flat_map(|m| m.values()).filter_map(Value::as_str) {
            self.frozen.insert(base(e).to_string());
        }
        Ok(true)
    }

    /// Pins left in an older version because their releases are signed (for the report).
    pub fn frozen_count(&self) -> usize {
        self.frozen.len()
    }

    /// `value` with every hash inside it (in strings and in object keys) rehashed.
    pub fn rewrite<'a>(&'a mut self, value: Value) -> BoxFuture<'a, CbResult<Value>> {
        Box::pin(async move {
            Ok(match value {
                Value::String(s) => Value::String(self.rewrite_text(&s).await?),
                Value::Array(items) => {
                    let mut out = Vec::with_capacity(items.len());
                    for v in items {
                        out.push(self.rewrite(v).await?);
                    }
                    Value::Array(out)
                }
                Value::Object(m) => {
                    let mut out = Map::new();
                    for (k, v) in m {
                        let k = self.rewrite_text(&k).await?;
                        out.insert(k, self.rewrite(v).await?);
                    }
                    Value::Object(out)
                }
                other => other,
            })
        })
    }

    /// A text with every well-formed hash in it rehashed (`Http<sh1_..>`, `#..` is left alone).
    pub async fn rewrite_text(&mut self, s: &str) -> CbResult<String> {
        if !s.contains("sh") {
            return Ok(s.to_string());
        }
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some((start, end)) = next_hash(rest) {
            out.push_str(&rest[..start]);
            let h = &rest[start..end];
            out.push_str(&self.hash(h).await?);
            rest = &rest[end..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The key a rewritten object goes under in the target version. Keeps `old` when the
    /// content did not change and `old` is already in the target version.
    fn key_of(&self, kind: &str, old: &str, value: &mut Value, old_body: &str) -> CbResult<String> {
        let unchanged = nested::from_str::<Value>(old_body).is_ok_and(|v| &v == value);
        if unchanged && old.starts_with(&format!("{}_", self.to.name)) {
            return Ok(old.to_string());
        }
        let bad = |what: &str| err("integrity", format!("{kind}/{old}: {what}"));
        let h = match kind {
            "defs" => {
                add_table_aliases(old_body, value);
                shadow_core::strip::def_key_with(self.to, value).map_err(|e| bad(&e.to_string()))?
            }
            "ns" => {
                let names = value.get("names").cloned().unwrap_or(Value::Object(Map::new()));
                let whole = shadow_core::verify::namespace_value(names, shadow_core::verify::namespace_parts(value));
                hash::try_hash_with(self.to, &whole).map_err(|e| bad(&e.to_string()))?
            }
            "patches" | "evidence" => hash::try_hash_with(self.to, value).map_err(|e| bad(&e.to_string()))?,
            "releases" => hash::try_hash_with(self.to, &value["release"]).map_err(|e| bad(&e.to_string()))?,
            "bundles" => {
                let mut roots: Vec<String> =
                    value.get("roots").and_then(Value::as_array).map(|a| a.iter().filter_map(|r| r.as_str().map(str::to_string)).collect()).unwrap_or_default();
                roots.sort_by(|a, b| hash::utf16_cmp(a, b));
                roots.dedup();
                value["roots"] = json!(roots);
                if let Some(Value::Object(defs)) = value.get_mut("defs") {
                    let mut kv: Vec<(String, Value)> = std::mem::take(defs).into_iter().collect();
                    kv.sort_by(|a, b| hash::utf16_cmp(&a.0, &b.0));
                    defs.extend(kv);
                }
                let key = shadow_core::verify::bundle_key(roots.iter().map(String::as_str));
                key.strip_prefix("bundles/").unwrap_or(&key).to_string()
            }
            _ => return Err(bad("not a content-addressed kind")),
        };
        Ok(h)
    }

    fn put(&mut self, key: String, body: String) {
        self.unsent.push((key, body));
    }

    /// Send the writes held back (a dry run drops them).
    pub async fn flush(&mut self) -> CbResult<()> {
        let batch = std::mem::take(&mut self.unsent);
        if self.dry_run || batch.is_empty() {
            return Ok(());
        }
        // Objects before the map entries that point at them.
        let (objects, maps): (Vec<_>, Vec<_>) = batch.into_iter().partition(|(k, _)| !k.starts_with(MAP_PREFIX));
        self.store.put_many(&objects).await.map_err(store_err)?;
        self.store.put_many(&maps).await.map_err(store_err)?;
        Ok(())
    }
}

/// Look up an old hash in a store's rehash map: `rehash/<old>` holds `{"v": 1, "to": <new>}`.
pub async fn moved_to(store: &dyn ObjectStore, h: &str) -> CbResult<Option<String>> {
    let (b, member) = split_member(h);
    let Some(o) = store.get(&format!("{MAP_PREFIX}{b}")).await.map_err(store_err)? else { return Ok(None) };
    let to = serde_json::from_str::<Value>(&o.body).ok().and_then(|v| v.get("to").and_then(Value::as_str).map(str::to_string));
    Ok(to.filter(|t| hash::is_hash(t)).map(|t| format!("{t}{member}")))
}

fn base(h: &str) -> &str {
    split_member(h).0
}

fn split_member(h: &str) -> (&str, &str) {
    match h.rfind('.') {
        Some(i) if i + 1 < h.len() && h[i + 1..].bytes().all(|b| b.is_ascii_digit()) => (&h[..i], &h[i..]),
        _ => (h, ""),
    }
}

/// The next well-formed hash in `s` (with any `.N` member suffix), as a byte range.
fn next_hash(s: &str) -> Option<(usize, usize)> {
    let b = s.as_bytes();
    let mut i = 0;
    while let Some(off) = s[i..].find("sh") {
        let start = i + off;
        // Not in the middle of a word: `fresh1_` is no hash.
        let boundary = start == 0 || !(b[start - 1].is_ascii_alphanumeric() || b[start - 1] == b'_');
        let mut j = start + 2;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
        if boundary && j > start + 2 && j < b.len() && b[j] == b'_' {
            let mut k = j + 1;
            while k < b.len() && matches!(b[k], b'0'..=b'9' | b'a'..=b'f') {
                k += 1;
            }
            let mut end = k;
            if k + 1 < b.len() && b[k] == b'.' && b[k + 1].is_ascii_digit() {
                end = k + 1;
                while end < b.len() && b[end].is_ascii_digit() {
                    end += 1;
                }
            }
            let word_ends = end == b.len() || !(b[end].is_ascii_alphanumeric() || b[end] == b'_');
            if word_ends && hash::is_hash(&s[start..end]) {
                return Some((start, end));
            }
        }
        i = start + 2;
    }
    None
}

/// A table definition's rows carry their shape's tag. When rehashing changes a named
/// shape's hash, the new definition says the old tag is the same shape (`aliases`).
fn add_table_aliases(old_body: &str, value: &mut Value) {
    let Some(new_def) = value.get_mut("def") else { return };
    if new_def.get("kind").and_then(Value::as_str) != Some("table") {
        return;
    }
    let Ok(old) = nested::from_str::<Value>(old_body) else { return };
    let (Ok(old_t), Ok(new_t)) = (serde_json::from_value::<TableDef>(table_body(&old["def"])), serde_json::from_value::<TableDef>(table_body(new_def))) else {
        return;
    };
    let pairs = std::iter::once((&old_t.row, &new_t.row))
        .chain(old_t.from.iter().flatten().zip(new_t.from.iter().flatten()).flat_map(|(a, b)| [(&a.from, &b.from), (&a.to, &b.to)]));
    let mut aliases: BTreeMap<String, String> = BTreeMap::new();
    for (a, b) in pairs {
        if let (Some(x), Some(y)) = (named_tag(a), named_tag(b))
            && x != y
        {
            aliases.insert(x, y);
        }
    }
    // Aliases an earlier rehash wrote still name old tags: point them at the new ones.
    let mapped: HashMap<String, String> = aliases.clone().into_iter().collect();
    for (old_tag, was) in old_t.aliases.iter().flatten() {
        aliases.insert(old_tag.clone(), mapped.get(was).cloned().unwrap_or_else(|| was.clone()));
    }
    if !aliases.is_empty() {
        new_def["aliases"] = json!(aliases);
    }
}

/// The tags a table's row shape `t` has in the other hash versions this build reads: what a
/// row of exactly this shape was stored under by code loaded in another version. A named type's
/// tag is its hash, which changes with the version (and so does every hash inside an unnamed
/// type, like `List<hub.Event>`), so they are worked out here the way `shadow store rehash`
/// would: the type's definition and everything it refers to, rehashed into each version, never
/// written (a dry run over `store`, the code store that holds the definitions).
///
/// This is what lets code loaded fresh from source in sh2 read rows that the same source,
/// loaded in sh1, wrote (the Shadowlang Hub's own tables on 2026-12-20): the two tags hash the
/// same content, so a row passes from one to the other unchanged. A definition missing from the
/// store, or a signed library's type (kept in its own version), gives no other tag, and rows in
/// it still need a migration. Answers are kept for the life of the process: a tag names one
/// content forever.
pub async fn shape_tags(store: Arc<dyn ObjectStore>, t: &Type) -> Vec<String> {
    let Some((tag, own, named, json)) = shape_tag(t) else { return vec![] };
    if let Some(found) = SHAPE_TAGS.lock().unwrap().get(&tag) {
        return found.clone();
    }
    let mut out = Vec::new();
    let mut failed = false;
    for v in hash::VERSIONS.iter().filter(|v| v.status != hash::Status::Refused && v.name != own.name) {
        let mut r = Rehash::new(store.clone(), v, true);
        let other = match &named {
            Some(h) => r.hash(h).await,
            None => r.rewrite(json.clone()).await.and_then(|j| hash::try_hash_with(v, &j).map_err(|e| err("integrity", e.to_string()))),
        };
        match other {
            // Unchanged means the rehash could not see it (missing, or a signed library's).
            Ok(o) if o != tag && o.starts_with(&format!("{}_", v.name)) && !out.contains(&o) => out.push(o),
            Ok(_) => {}
            // The store did not answer: worked out again next time.
            Err(_) => failed = true,
        }
    }
    if !failed {
        SHAPE_TAGS.lock().unwrap().insert(tag, out.clone());
    }
    out
}

/// [`shape_tags`] if it was worked out already: no store, no waiting.
pub fn known_shape_tags(t: &Type) -> Option<Vec<String>> {
    let (tag, ..) = shape_tag(t)?;
    SHAPE_TAGS.lock().unwrap().get(&tag).cloned()
}

/// The tag the runtime gives a row shape (`row_tag`: a named type's hash, else the type's hash),
/// the version it is in, the named type's hash, and the type as JSON.
fn shape_tag(t: &Type) -> Option<(String, &'static HashVersion, Option<String>, Value)> {
    let named = match t {
        Type::Named { h, args } if args.as_ref().is_none_or(|a| a.is_empty()) => Some(h.clone()),
        _ => None,
    };
    let json = serde_json::to_value(t).ok()?;
    let (tag, own) = match &named {
        Some(h) => (h.clone(), hash::split_hash(h)?.0),
        None => (hash::try_hash_of(&json).ok()?, hash::write_version()),
    };
    Some((tag, own, named, json))
}

static SHAPE_TAGS: std::sync::LazyLock<std::sync::Mutex<HashMap<String, Vec<String>>>> = std::sync::LazyLock::new(Default::default);

/// A stored table definition without the `kind` tag, as `TableDef` reads it.
fn table_body(d: &Value) -> Value {
    let mut d = d.clone();
    if let Value::Object(m) = &mut d {
        m.remove("kind");
    }
    d
}

fn named_tag(t: &Type) -> Option<String> {
    match t {
        Type::Named { h, args } if args.as_ref().is_none_or(|a| a.is_empty()) => Some(h.clone()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_hashes_in_text() {
        let h1 = format!("sh1_{}", "a".repeat(32));
        let h2 = format!("sh2_{}", "b".repeat(64));
        let s = format!("Http<{h1}> and {h2}.3, not fresh1_{} nor sh1_abc", "c".repeat(32));
        let first = next_hash(&s).unwrap();
        assert_eq!(&s[first.0..first.1], h1);
        let rest = &s[first.1..];
        let second = next_hash(rest).unwrap();
        assert_eq!(&rest[second.0..second.1], format!("{h2}.3"));
        assert!(next_hash(&rest[second.1..]).is_none());
    }

    #[test]
    fn splits_members() {
        assert_eq!(split_member("sh2_ab.12"), ("sh2_ab", ".12"));
        assert_eq!(split_member("sh2_ab"), ("sh2_ab", ""));
    }
}
