//! Runtime values.
//!
//! Values are written out as plain JSON-like data: numbers, text, booleans,
//! null for unit, arrays for lists, and objects tagged with `$`. Records,
//! variants and functions get their own variants here; requests, responses,
//! Html and attributes, which are small JSON-like objects, are kept as `Obj`
//! (an ordered map, tag included) so their shapes stay stable wherever they are
//! written out (events, table rows, the corpus).

use crate::items::Items;
use crate::regions::Scoped;
use base64::Engine;
use indexmap::IndexMap;
use shadow_core::ast::{Def, Expr, Type};
use shadow_core::hash::{short_hash, utf16_cmp, write_number, write_string};
use shadow_lang::core::{reads, settled};
use std::fmt;
use std::sync::Arc;

pub type Str = Arc<str>;

/// The characters of a Text value. Up to `INLINE` bytes are kept inside the value itself (no
/// allocation and no reference count); longer text is shared. Which form a text is in can't be
/// seen by programs: everything goes through `as_str`.
#[derive(Clone)]
pub struct Text(Repr);

#[derive(Clone)]
enum Repr {
    Inline { len: u8, buf: [u8; INLINE] },
    Heap(Str),
}

impl Default for Text {
    fn default() -> Text {
        Text(Repr::Inline { len: 0, buf: [0u8; INLINE] })
    }
}

/// The longest text kept inline. 22 bytes plus a length and the form's tag fill the 24 bytes a
/// Value already takes.
pub const INLINE: usize = 22;

impl Text {
    /// `s` as a Text, in NFC (see `shadow_core::text`): every Text is, so `==` and hashes
    /// compare bytes.
    #[inline]
    pub fn new(s: &str) -> Text {
        if !s.is_ascii() && !shadow_core::text::is_nfc(s) {
            return Text::raw(&shadow_core::text::normalize(s));
        }
        Text::raw(s)
    }
    /// `s` as it is; it must already be in NFC.
    #[inline]
    fn raw(s: &str) -> Text {
        if s.len() <= INLINE {
            let mut buf = [0u8; INLINE];
            buf[..s.len()].copy_from_slice(s.as_bytes());
            Text(Repr::Inline { len: s.len() as u8, buf })
        } else {
            Text(Repr::Heap(Arc::from(s)))
        }
    }
    #[inline]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            // SAFETY: the first `len` bytes were copied from a &str, so they are UTF-8.
            Repr::Inline { len, buf } => unsafe { std::str::from_utf8_unchecked(buf.get_unchecked(..*len as usize)) },
            Repr::Heap(s) => s,
        }
    }
    /// The text as a shared string (allocates for inline text).
    pub fn to_arc(&self) -> Str {
        match &self.0 {
            Repr::Inline { .. } => Arc::from(self.as_str()),
            Repr::Heap(s) => s.clone(),
        }
    }
}

impl std::ops::Deref for Text {
    type Target = str;
    #[inline]
    fn deref(&self) -> &str {
        self.as_str()
    }
}
impl AsRef<str> for Text {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}
impl std::borrow::Borrow<str> for Text {
    fn borrow(&self) -> &str {
        self.as_str()
    }
}
impl From<&str> for Text {
    fn from(s: &str) -> Text {
        Text::new(s)
    }
}
impl From<String> for Text {
    fn from(s: String) -> Text {
        if s.len() <= INLINE || !shadow_core::text::is_nfc(&s) { Text::new(&s) } else { Text(Repr::Heap(Arc::from(s))) }
    }
}
impl From<&String> for Text {
    fn from(s: &String) -> Text {
        Text::new(s)
    }
}
impl From<Str> for Text {
    fn from(s: Str) -> Text {
        if s.len() <= INLINE || !shadow_core::text::is_nfc(&s) { Text::new(&s) } else { Text(Repr::Heap(s)) }
    }
}
impl PartialEq for Text {
    fn eq(&self, o: &Text) -> bool {
        self.as_str() == o.as_str()
    }
}
impl Eq for Text {}
impl PartialEq<str> for Text {
    fn eq(&self, o: &str) -> bool {
        self.as_str() == o
    }
}
impl PartialEq<&str> for Text {
    fn eq(&self, o: &&str) -> bool {
        self.as_str() == *o
    }
}
impl std::hash::Hash for Text {
    fn hash<H: std::hash::Hasher>(&self, h: &mut H) {
        self.as_str().hash(h)
    }
}
impl PartialOrd for Text {
    fn partial_cmp(&self, o: &Text) -> Option<std::cmp::Ordering> {
        Some(self.cmp(o))
    }
}
impl Ord for Text {
    fn cmp(&self, o: &Text) -> std::cmp::Ordering {
        self.as_str().cmp(o.as_str())
    }
}
impl fmt::Debug for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}
impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(self.as_str())
    }
}
/// An ordered map of names to values (an `Obj`'s fields). Up to `SMALL` entries are kept as a
/// plain list and found by comparing names, with no hashing: that covers every Html node,
/// attribute, request and response. Bigger maps, such as JSON objects from a request, switch
/// to a SipHash-keyed index, so a client sending many keys can't make lookups slow.
#[derive(Clone, Default)]
pub struct Fields(FieldsRepr);

#[derive(Clone)]
enum FieldsRepr {
    Small(Vec<(Text, Value)>),
    Big(IndexMap<Text, Value>),
}

impl Default for FieldsRepr {
    fn default() -> Self {
        FieldsRepr::Small(Vec::new())
    }
}

/// The most entries a `Fields` keeps without an index.
const SMALL: usize = 8;

impl Fields {
    pub fn new() -> Fields {
        Fields(FieldsRepr::Small(Vec::new()))
    }
    pub fn with_capacity(n: usize) -> Fields {
        if n <= SMALL { Fields(FieldsRepr::Small(Vec::with_capacity(n))) } else { Fields(FieldsRepr::Big(IndexMap::with_capacity(n))) }
    }
    #[inline]
    pub fn len(&self) -> usize {
        match &self.0 {
            FieldsRepr::Small(v) => v.len(),
            FieldsRepr::Big(m) => m.len(),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
    #[inline]
    pub fn get(&self, k: &str) -> Option<&Value> {
        match &self.0 {
            FieldsRepr::Small(v) => v.iter().find(|(n, _)| n == k).map(|(_, x)| x),
            FieldsRepr::Big(m) => m.get(k),
        }
    }
    pub fn get_mut(&mut self, k: &str) -> Option<&mut Value> {
        match &mut self.0 {
            FieldsRepr::Small(v) => v.iter_mut().find(|(n, _)| n == k).map(|(_, x)| x),
            FieldsRepr::Big(m) => m.get_mut(k),
        }
    }
    pub fn contains_key(&self, k: &str) -> bool {
        self.get(k).is_some()
    }
    /// Set `k`, keeping its place if it is there and adding it at the end if not.
    pub fn insert(&mut self, k: Text, val: Value) -> Option<Value> {
        match &mut self.0 {
            FieldsRepr::Small(v) => {
                if let Some((_, x)) = v.iter_mut().find(|(n, _)| *n == k) {
                    return Some(std::mem::replace(x, val));
                }
                if v.len() < SMALL {
                    v.push((k, val));
                    return None;
                }
                let mut m: IndexMap<Text, Value> = std::mem::take(v).into_iter().collect();
                m.insert(k, val);
                self.0 = FieldsRepr::Big(m);
                None
            }
            FieldsRepr::Big(m) => m.insert(k, val),
        }
    }
    /// Take `k` out, keeping the order of the rest.
    pub fn shift_remove(&mut self, k: &str) -> Option<Value> {
        match &mut self.0 {
            FieldsRepr::Small(v) => v.iter().position(|(n, _)| n == k).map(|i| v.remove(i).1),
            FieldsRepr::Big(m) => m.shift_remove(k),
        }
    }
    fn sort_by_name(&mut self) {
        match &mut self.0 {
            FieldsRepr::Small(v) => v.sort_by(|(a, _), (b, _)| utf16_cmp(a, b)),
            FieldsRepr::Big(m) => m.sort_by(|a, _, b, _| utf16_cmp(a, b)),
        }
    }
    pub fn retain(&mut self, mut keep: impl FnMut(&Text, &mut Value) -> bool) {
        match &mut self.0 {
            FieldsRepr::Small(v) => v.retain_mut(|(k, x)| keep(k, x)),
            FieldsRepr::Big(m) => m.retain(|k, x| keep(k, x)),
        }
    }
    pub fn iter(&self) -> FieldsIter<'_> {
        match &self.0 {
            FieldsRepr::Small(v) => FieldsIter::Small(v.iter()),
            FieldsRepr::Big(m) => FieldsIter::Big(m.iter()),
        }
    }
    pub fn iter_mut(&mut self) -> Box<dyn Iterator<Item = (&Text, &mut Value)> + '_> {
        match &mut self.0 {
            FieldsRepr::Small(v) => Box::new(v.iter_mut().map(|(k, x)| (&*k, x))),
            FieldsRepr::Big(m) => Box::new(m.iter_mut()),
        }
    }
    pub fn keys(&self) -> impl Iterator<Item = &Text> {
        self.iter().map(|(k, _)| k)
    }
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.iter().map(|(_, v)| v)
    }
    pub fn into_values(self) -> impl Iterator<Item = Value> {
        self.into_iter().map(|(_, v)| v)
    }
}

pub enum FieldsIter<'a> {
    Small(std::slice::Iter<'a, (Text, Value)>),
    Big(indexmap::map::Iter<'a, Text, Value>),
}

impl<'a> Iterator for FieldsIter<'a> {
    type Item = (&'a Text, &'a Value);
    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        match self {
            FieldsIter::Small(i) => i.next().map(|(k, v)| (k, v)),
            FieldsIter::Big(i) => i.next(),
        }
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        match self {
            FieldsIter::Small(i) => i.size_hint(),
            FieldsIter::Big(i) => i.size_hint(),
        }
    }
}

impl ExactSizeIterator for FieldsIter<'_> {}

impl DoubleEndedIterator for FieldsIter<'_> {
    fn next_back(&mut self) -> Option<Self::Item> {
        match self {
            FieldsIter::Small(i) => i.next_back().map(|(k, v)| (k, v)),
            FieldsIter::Big(i) => i.next_back(),
        }
    }
}

impl<'a> IntoIterator for &'a Fields {
    type Item = (&'a Text, &'a Value);
    type IntoIter = FieldsIter<'a>;
    fn into_iter(self) -> FieldsIter<'a> {
        self.iter()
    }
}

impl IntoIterator for Fields {
    type Item = (Text, Value);
    type IntoIter = Box<dyn Iterator<Item = (Text, Value)>>;
    fn into_iter(mut self) -> Self::IntoIter {
        match std::mem::take(&mut self.0) {
            FieldsRepr::Small(v) => Box::new(v.into_iter()),
            FieldsRepr::Big(m) => Box::new(m.into_iter()),
        }
    }
}

impl<K: Into<Text>> FromIterator<(K, Value)> for Fields {
    fn from_iter<I: IntoIterator<Item = (K, Value)>>(it: I) -> Fields {
        let mut f = Fields::new();
        f.extend(it);
        f
    }
}

impl<K: Into<Text>> Extend<(K, Value)> for Fields {
    fn extend<I: IntoIterator<Item = (K, Value)>>(&mut self, it: I) {
        for (k, v) in it {
            self.insert(k.into(), v);
        }
    }
}

impl std::ops::Index<&str> for Fields {
    type Output = Value;
    fn index(&self, k: &str) -> &Value {
        self.get(k).expect("no such field")
    }
}

/// A record's fields, in the order of their names however it was made, so that equal records are
/// the same JSON. The names are shared by every record built from the same literal (the compiler
/// makes them once per shape), so building a record allocates only its values, and a field is
/// found by comparing a few short names, with no hashing.
#[derive(Clone)]
pub struct Record {
    keys: Arc<[String]>,
    vals: RecVals,
}

/// A record's values: up to four live inside the record itself, so most records are one
/// allocation.
pub type RecVals = smallvec::SmallVec<[Value; 4]>;

impl Record {
    /// A record with these names and values, in the same order. Names must be distinct and sorted.
    pub fn new(keys: Arc<[String]>, vals: Vec<Value>) -> Record {
        Record::with(keys, RecVals::from_vec(vals))
    }
    #[inline]
    pub fn with(keys: Arc<[String]>, vals: RecVals) -> Record {
        debug_assert_eq!(keys.len(), vals.len());
        Record { keys, vals }
    }
    pub fn len(&self) -> usize {
        self.vals.len()
    }
    pub fn is_empty(&self) -> bool {
        self.vals.is_empty()
    }
    /// The names, as one shared list (records of the same shape share it).
    #[inline]
    pub fn shape(&self) -> &Arc<[String]> {
        &self.keys
    }
    /// The value at position `i`, if the field there is named `k`.
    #[inline]
    pub fn get_at(&self, i: usize, k: &str) -> Option<&Value> {
        match self.keys.get(i) {
            Some(n) if n.as_str() == k => self.vals.get(i),
            _ => None,
        }
    }
    /// Where the field named `k` is.
    #[inline]
    pub fn index_of(&self, k: &str) -> Option<usize> {
        self.keys.iter().position(|n| n.as_str() == k)
    }
    #[inline]
    pub fn get(&self, k: &str) -> Option<&Value> {
        self.index_of(k).map(|i| &self.vals[i])
    }
    pub fn get_mut(&mut self, k: &str) -> Option<&mut Value> {
        self.index_of(k).map(|i| &mut self.vals[i])
    }
    pub fn contains_key(&self, k: &str) -> bool {
        self.index_of(k).is_some()
    }
    /// Set field `k`, adding it if the record has none (which gives this record names of its own).
    /// Returns the old value.
    pub fn insert(&mut self, k: String, v: Value) -> Option<Value> {
        match self.index_of(&k) {
            Some(i) => Some(std::mem::replace(&mut self.vals[i], v)),
            None => {
                let at = self.keys.partition_point(|n| utf16_cmp(n, &k).is_lt());
                let mut keys = self.keys.to_vec();
                keys.insert(at, k);
                self.keys = keys.into();
                self.vals.insert(at, v);
                None
            }
        }
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.keys.iter()
    }
    pub fn values(&self) -> impl Iterator<Item = &Value> {
        self.vals.iter()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.keys.iter().zip(self.vals.iter())
    }
    /// The fields as an ordered map.
    pub fn to_fields(&self) -> Fields {
        self.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
    }
}

impl From<Fields> for Record {
    fn from(mut f: Fields) -> Record {
        f.sort_by_name();
        let (keys, vals): (Vec<String>, RecVals) = f.into_iter().map(|(k, v)| (String::from(k.as_str()), v)).unzip();
        Record { keys: keys.into(), vals }
    }
}

impl<'a> IntoIterator for &'a Record {
    type Item = (&'a String, &'a Value);
    type IntoIter = std::iter::Zip<std::slice::Iter<'a, String>, std::slice::Iter<'a, Value>>;
    fn into_iter(self) -> Self::IntoIter {
        self.keys.iter().zip(self.vals.iter())
    }
}

#[derive(Clone, Default)]
pub enum Value {
    /// Unit, and JavaScript's null where a value is absent (an attribute left out).
    #[default]
    Unit,
    Bool(bool),
    Int(i64),
    Text(Text),
    List(Arc<Items>),
    Rec(Arc<Record>),
    Ctor(Arc<CtorVal>),
    Clo(Arc<Closure>),
    Fn(Arc<FnVal>),
    Builtin(Arc<BuiltinVal>),
    /// A constructor as a function value.
    Mk(Str),
    /// A method of a structural (derived) dictionary.
    Sd(Arc<Structural>),
    /// A Secret<a>: read only by declassify.
    Secret(Arc<Value>),
    /// An operation of a local effect, such as Fail.fail.
    Op(Arc<OpVal>),
    /// An origin: where Http.read and Http.send may connect (declared, or from Origin.parse with no hash).
    Origin(Arc<OriginVal>),
    /// A declared source asset (`asset logo = "ui/logo.png"`).
    Asset(Arc<AssetVal>),
    /// A recipe (`Derived.of(work, input)`): work's output for input, named by their hash.
    Derived(Arc<DerivedVal>),
    /// Decoded pixels (`Image.decode`): only ever inside a recipe's work, never stored or sent.
    Pixels(Arc<image::RgbaImage>),
    Bytes(Arc<Vec<u8>>),
    Json(Arc<serde_json::Value>),
    /// Any other object: requests, responses, Html, attributes, and the plain maps inside them.
    Obj(Arc<Fields>),
    /// What `resume(v, s)` evaluates to inside a handler clause: never a value the program sees.
    Resume(Arc<ResumeVal>),
    /// A function that a definition with handlers of its own was given, or gave out (regions.rs).
    Scoped(Arc<Scoped>),
}

/// The constructor an environment secret's handle is made with: no program can write it.
pub const ENV_SECRET: &str = "#envSecret";

/// What a handler of `Db` gets of a table: it can pass that on, but not look inside. The program
/// has it as a `DbKey`, a `DbValue` or a `DbPlan`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Sealed {
    Key,
    Row,
    Plan,
}

impl Sealed {
    /// The constructor that it is made with: no program can write it.
    fn ctor(self) -> &'static str {
        match self {
            Sealed::Key => "#dbKey",
            Sealed::Row => "#dbRow",
            Sealed::Plan => "#dbPlan",
        }
    }
}

pub struct CtorVal {
    pub c: Str,
    pub a: Vec<Value>,
}

pub struct FnVal {
    pub h: String,
    /// The dictionaries for the definition's trait bounds.
    pub dicts: Option<Vec<Value>>,
}

pub struct BuiltinVal {
    pub name: String,
    pub dicts: Option<Vec<Value>>,
}

/// A method of a trait that comes from the structure of a type.
pub struct Structural {
    pub trait_: String,
    pub m: String,
    pub ty: Type,
    pub with: Arc<With>,
}

/// What such a method takes for the types inside its type (see `shadow_lang::core::DerivedDict`).
#[derive(Default)]
pub struct With {
    /// The trait's dictionary for each type parameter of its type.
    pub params: Vec<Value>,
    pub impls: Vec<Impl>,
    /// Dictionaries of other traits that the impls need, each for a type.
    pub others: Vec<(String, Type, Value)>,
}

/// An impl of the trait for a type inside, and for which of its type parameters it needs what.
pub struct Impl {
    pub h: String,
    pub head: Type,
    pub bounds: Vec<(u32, String)>,
}

pub struct OpVal {
    pub eff: String,
    pub op: String,
}

pub struct OriginVal {
    /// The hash of its declaration; empty for one made as the program runs.
    pub h: String,
    pub url: String,
    /// A call reaches it only at a public address, also where a grant names it: it was made as the program runs, or
    /// came to a function that says `Net<public>`.
    pub public: bool,
}

pub struct AssetVal {
    /// The asset declaration's hash.
    pub h: String,
    pub meta: shadow_core::ast::AssetMeta,
}

impl AssetVal {
    /// Where the runtime serves it: named by the bytes' hash, so it is cached for good.
    pub fn url(&self) -> String {
        format!("/_shadow/a/{}.{}", self.meta.sha256, shadow_core::asset::ext_for(&self.meta.media))
    }
}

pub struct DerivedVal {
    /// The work's definition hash.
    pub work: String,
    pub input: Value,
    /// `sh2_` + 64 hex digits: the hash of the work's hash and the input's recipe form.
    pub key: String,
}

impl DerivedVal {
    /// The key without its version prefix, as URLs and stored records name it.
    pub fn hex(&self) -> &str {
        self.key.trim_start_matches("sh2_")
    }

    /// A recipe for `work(input)`. Fails if the input holds anything but data.
    pub fn new(work: String, input: Value) -> Result<DerivedVal, String> {
        if excess(&input, crate::eval::MAX_ENCODED, MAX_NESTING).is_some() {
            return Err("a recipe's input is larger than 64 MiB or nested too deeply".into());
        }
        let form = serde_json::json!({ "derive": work, "input": recipe_json(&input)? });
        let key = shadow_core::hash::try_hash_of(&form).map_err(|e| e.to_string())?;
        Ok(DerivedVal { work, input, key })
    }
}

/// A recipe's input as it is hashed into the key: an asset is its bytes' hash and a recipe its
/// key, so keys form a Merkle tree over the sources. Functions, secrets and other handles are
/// refused, since a key must name the same work wherever it is made.
pub fn recipe_json(v: &Value) -> Result<serde_json::Value, String> {
    use serde_json::{Map, Value as J, json};
    fn list<'a>(xs: impl IntoIterator<Item = &'a Value>) -> Result<J, String> {
        xs.into_iter().map(recipe_json).collect::<Result<_, _>>().map(J::Array)
    }
    Ok(match v {
        Value::Unit => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(n) => json!(n),
        Value::Text(s) => J::String(s.to_string()),
        Value::List(xs) => list(xs.iter())?,
        Value::Rec(f) => {
            let mut m = Map::new();
            for (k, x) in &f.to_fields() {
                m.insert(k.to_string(), recipe_json(x)?);
            }
            json!({ "$": "rec", "f": m })
        }
        Value::Ctor(c) => json!({ "$": "ctor", "c": c.c.to_string(), "a": list(&c.a)? }),
        Value::Asset(a) => json!({ "$": "asset", "sha256": a.meta.sha256 }),
        Value::Derived(d) => json!({ "$": "derived", "key": d.key }),
        Value::Bytes(b) => json!({ "$": "bytes", "sha256": shadow_core::asset::sha256_hex(b) }),
        Value::Json(j) => json!({ "$": "json", "v": (**j).clone() }),
        Value::Secret(_) => return Err("a recipe's input cannot hold a secret".into()),
        Value::Clo(_) | Value::Fn(_) | Value::Builtin(_) | Value::Mk(_) | Value::Sd(_) | Value::Op(_) | Value::Scoped(_) => {
            return Err("a recipe's input cannot hold a function".into());
        }
        Value::Pixels(_) => return Err("a recipe's input cannot hold decoded pixels; pass the asset".into()),
        Value::Origin(_) | Value::Obj(_) | Value::Resume(_) => return Err("a recipe's input must be plain data".into()),
    })
}

pub struct ResumeVal {
    pub v: Value,
    pub s: Option<Value>,
}

/// A lambda with its captured locals.
pub struct Closure {
    pub lam: ExprRef,
    pub env: Env,
    pub comp: Str,
    pub dicts: Arc<[Value]>,
    /// Made by compiled code: the lambda's code and its captures (then `env` is empty).
    pub vm: Option<crate::compile::VmFn>,
}

/// A node inside a loaded definition. Definitions are immutable and the `owner`
/// keeps this one alive, so the node stays valid for as long as the reference.
#[derive(Clone)]
pub struct ExprRef {
    owner: Arc<Def>,
    ptr: *const Expr,
}

// SAFETY: the pointer is into `owner`, which is immutable, shared and kept alive by the Arc.
unsafe impl Send for ExprRef {}
unsafe impl Sync for ExprRef {}

impl ExprRef {
    /// `e` must be a node inside `owner`.
    pub(crate) fn new(owner: &Arc<Def>, e: &Expr) -> ExprRef {
        ExprRef { owner: owner.clone(), ptr: e as *const Expr }
    }
    pub fn get(&self) -> &Expr {
        // SAFETY: see the type's comment.
        unsafe { &*self.ptr }
    }
    pub fn owner(&self) -> &Arc<Def> {
        &self.owner
    }
    /// Whether both are the same place in the same loaded definition.
    pub fn is(&self, other: &ExprRef) -> bool {
        std::ptr::eq(self.ptr, other.ptr)
    }
}

/// Locals, innermost first (de Bruijn index 0 is the head).
#[derive(Clone, Default)]
pub struct Env(Option<Arc<EnvNode>>);

pub struct EnvNode {
    v: Value,
    next: Env,
}

impl Env {
    pub fn push(&self, v: Value) -> Env {
        Env(Some(Arc::new(EnvNode { v, next: self.clone() })))
    }
    pub fn get(&self, i: u32) -> Option<&Value> {
        let mut n = self.0.as_deref()?;
        for _ in 0..i {
            n = n.next.0.as_deref()?;
        }
        Some(&n.v)
    }
    /// The locals, innermost first.
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        std::iter::successors(self.0.as_deref(), |n| n.next.0.as_deref()).map(|n| &n.v)
    }
}

impl Drop for EnvNode {
    // Long chains are dropped in a loop, not by recursion.
    fn drop(&mut self) {
        let mut next = self.next.0.take();
        while let Some(n) = next {
            match Arc::into_inner(n) {
                Some(mut node) => next = node.next.0.take(),
                None => break,
            }
        }
    }
}

// ---------- teardown ----------

// A value can be nested far deeper than the stack: a list built by recursion is one constructor
// inside the next. Dropping it the compiler's way recurses once per level and overflows, so each
// container that holds others hands them to `take_apart`, which keeps them on a list instead.

impl Value {
    /// Whether it holds other values, so that dropping it may drop them.
    #[inline]
    pub(crate) fn nests(&self) -> bool {
        matches!(
            self,
            Value::List(_)
                | Value::Rec(_)
                | Value::Ctor(_)
                | Value::Obj(_)
                | Value::Clo(_)
                | Value::Secret(_)
                | Value::Derived(_)
                | Value::Resume(_)
                | Value::Scoped(_)
        )
    }
}

/// Drop the values in `todo`. A container this held the last reference to gives up its values
/// (which join `todo`) before it is dropped, so no depth of nesting uses any stack.
pub(crate) fn take_apart(mut todo: Vec<Value>) {
    while let Some(v) = todo.pop() {
        match v {
            Value::List(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    x.drain_into(&mut todo);
                }
            }
            Value::Ctor(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    todo.append(&mut x.a);
                }
            }
            Value::Rec(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    todo.extend(x.vals.drain(..));
                }
            }
            Value::Obj(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    x.drain_into(&mut todo);
                }
            }
            Value::Clo(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    x.drain_into(&mut todo);
                }
            }
            Value::Secret(x) => todo.extend(Arc::into_inner(x)),
            Value::Derived(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    todo.push(std::mem::take(&mut x.input));
                }
            }
            Value::Resume(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    todo.push(std::mem::take(&mut x.v));
                    todo.extend(x.s.take());
                }
            }
            Value::Scoped(x) => {
                if let Some(mut x) = Arc::into_inner(x) {
                    todo.push(std::mem::take(&mut x.f));
                }
            }
            _ => {}
        }
    }
}

impl Drop for CtorVal {
    fn drop(&mut self) {
        if self.a.iter().any(Value::nests) {
            take_apart(std::mem::take(&mut self.a));
        }
    }
}

impl Drop for Record {
    fn drop(&mut self) {
        if self.vals.iter().any(Value::nests) {
            take_apart(self.vals.drain(..).collect());
        }
    }
}

impl Fields {
    /// Move every value into `todo`, leaving no fields.
    fn drain_into(&mut self, todo: &mut Vec<Value>) {
        match std::mem::take(&mut self.0) {
            FieldsRepr::Small(v) => todo.extend(v.into_iter().map(|(_, x)| x)),
            FieldsRepr::Big(m) => todo.extend(m.into_values()),
        }
    }
}

impl Drop for Fields {
    fn drop(&mut self) {
        if self.values().any(Value::nests) {
            let mut todo = Vec::new();
            self.drain_into(&mut todo);
            take_apart(todo);
        }
    }
}

impl Closure {
    /// The local with this de Bruijn index around the lambda, if its code reads it.
    fn local(&self, i: u32) -> Option<&Value> {
        match &self.vm {
            Some(vm) => vm.code.around.iter().position(|&a| a == i).and_then(|k| vm.caps.get(k)),
            None => self.env.get(i),
        }
    }

    /// Move the captured values that hold others into `todo`.
    fn drain_into(&mut self, todo: &mut Vec<Value>) {
        let mut env = self.env.0.take();
        // A frame that others still hold stays whole, and so does all it links to.
        while let Some(mut node) = env.and_then(Arc::into_inner) {
            if node.v.nests() {
                todo.push(std::mem::take(&mut node.v));
            }
            env = node.next.0.take();
        }
        if let Some(vm) = &mut self.vm {
            todo.extend(vm.caps.iter_mut().filter(|c| c.nests()).map(std::mem::take));
        }
    }
}

impl Drop for Closure {
    fn drop(&mut self) {
        let mut todo = Vec::new();
        self.drain_into(&mut todo);
        if !todo.is_empty() {
            take_apart(todo);
        }
    }
}

impl Drop for DerivedVal {
    fn drop(&mut self) {
        if self.input.nests() {
            take_apart(vec![std::mem::take(&mut self.input)]);
        }
    }
}

impl Drop for Scoped {
    fn drop(&mut self) {
        if self.f.nests() {
            take_apart(vec![std::mem::take(&mut self.f)]);
        }
    }
}

impl Drop for ResumeVal {
    fn drop(&mut self) {
        if self.v.nests() || self.s.as_ref().is_some_and(Value::nests) {
            let mut todo = vec![std::mem::take(&mut self.v)];
            todo.extend(self.s.take());
            take_apart(todo);
        }
    }
}

// ---------- constructors ----------

impl Value {
    /// The function itself, for one that crossed into a definition with handlers of its own or
    /// out of it, and any other value as it is.
    pub fn bare(&self) -> &Value {
        let mut v = self;
        while let Value::Scoped(s) = v {
            v = &s.f;
        }
        v
    }
    pub fn text(s: impl AsRef<str>) -> Value {
        Value::Text(Text::new(s.as_ref()))
    }
    pub fn list(xs: Vec<Value>) -> Value {
        Value::items(Items::from(xs))
    }
    pub(crate) fn items(xs: Items) -> Value {
        Value::List(Arc::new(xs))
    }
    pub fn ctor(c: &str, a: Vec<Value>) -> Value {
        Value::Ctor(Arc::new(CtorVal { c: Arc::from(c), a }))
    }
    /// A secret sealed to the environment (`Secrets.get(name)`): a `Secret<Text>` that holds
    /// only the secret's name. The value stays with the server, which puts it into a request or
    /// an HMAC only for what the secret allows; the program never holds it unless it declassifies.
    pub fn env_secret(name: &str) -> Value {
        Value::Secret(Arc::new(Value::ctor(ENV_SECRET, vec![Value::text(name)])))
    }
    /// The name of an environment secret ([Value::env_secret]), if this is one.
    pub fn env_secret_name(&self) -> Option<&str> {
        match self {
            Value::Secret(v) => match &**v {
                Value::Ctor(c) if &*c.c == ENV_SECRET => c.a.first().and_then(|n| n.as_str()),
                _ => None,
            },
            _ => None,
        }
    }
    /// `v`, which is `what` of the table `t`, for a handler of `Db` to pass on. It is as closed as
    /// a secret, and only `t` takes it back.
    pub(crate) fn sealed(what: Sealed, t: &Value, v: Value) -> Value {
        Value::Secret(Arc::new(Value::ctor(what.ctor(), vec![t.clone(), v])))
    }
    /// What is in it, if it is `what` of a table, and that table.
    pub(crate) fn unsealed(&self, what: Sealed) -> Option<(&Value, &Value)> {
        let Value::Secret(v) = self else { return None };
        match &**v {
            Value::Ctor(c) if &*c.c == what.ctor() => Some((c.a.first()?, c.a.get(1)?)),
            _ => None,
        }
    }
    /// Whether a secret is anywhere in it. An environment secret's handle is none: it holds only
    /// the name.
    pub(crate) fn holds_secret(&self) -> bool {
        let mut todo = vec![self];
        while let Some(v) = todo.pop() {
            match v {
                Value::Secret(_) if v.env_secret_name().is_none() => return true,
                Value::List(xs) => todo.extend(xs.iter().filter(|x| x.nests())),
                Value::Rec(f) => todo.extend(f.values().filter(|x| x.nests())),
                Value::Ctor(c) => todo.extend(c.a.iter().filter(|x| x.nests())),
                Value::Obj(f) => todo.extend(f.values().filter(|x| x.nests())),
                Value::Derived(d) => todo.push(&d.input),
                _ => {}
            }
        }
        false
    }
    /// What is in the value that can't be written down and read back later, in words: a secret, a
    /// function, or what only means something while the program runs.
    pub(crate) fn unkept(&self) -> Option<&'static str> {
        let function = |v: &Value| {
            use Value as V;
            matches!(v, V::Fn(_) | V::Clo(_) | V::Builtin(_) | V::Mk(_) | V::Op(_) | V::Sd(_) | V::Scoped(_) | V::Resume(_))
        };
        let looked_at = |v: &&Value| v.nests() || function(v);
        let mut todo = vec![self];
        while let Some(v) = todo.pop() {
            match v {
                Value::Secret(_) if v.env_secret_name().is_none() => return Some("a secret"),
                v if function(v) => return Some("a function"),
                Value::List(xs) => todo.extend(xs.iter().filter(looked_at)),
                Value::Rec(f) => todo.extend(f.values().filter(looked_at)),
                Value::Ctor(c) => todo.extend(c.a.iter().filter(looked_at)),
                Value::Obj(f) => match v.tag() {
                    Some("req") => return Some("a request"),
                    Some("resp") => return Some("a response"),
                    Some("html" | "attr") => return Some("markup"),
                    Some("router") => return Some("a router"),
                    _ => todo.extend(f.values().filter(looked_at)),
                },
                Value::Derived(d) => todo.push(&d.input),
                _ => {}
            }
        }
        None
    }
    pub fn some(v: Value) -> Value {
        Value::ctor("Some", vec![v])
    }
    pub fn none() -> Value {
        Value::ctor("None", vec![])
    }
    pub fn opt(v: Option<Value>) -> Value {
        match v {
            Some(v) => Value::some(v),
            None => Value::none(),
        }
    }
    pub fn rec(f: Fields) -> Value {
        Value::Rec(Arc::new(Record::from(f)))
    }
    pub fn obj(f: Fields) -> Value {
        Value::Obj(Arc::new(f))
    }
    pub fn json(v: serde_json::Value) -> Value {
        Value::Json(Arc::new(v))
    }
    pub fn fn_ref(h: impl Into<String>) -> Value {
        Value::Fn(Arc::new(FnVal { h: h.into(), dicts: None }))
    }

    // ---------- views ----------

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Value::Int(n) => Some(*n),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Value::Text(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_list(&self) -> Option<&Items> {
        match self {
            Value::List(xs) => Some(xs),
            _ => None,
        }
    }
    /// Truthiness: unit, false, 0 and empty text are false.
    pub fn truthy(&self) -> bool {
        match self {
            Value::Unit => false,
            Value::Bool(b) => *b,
            Value::Int(n) => *n != 0,
            Value::Text(s) => !s.is_empty(),
            _ => true,
        }
    }
    pub fn is_ctor(&self, c: &str) -> bool {
        matches!(self, Value::Ctor(x) if &*x.c == c)
    }
    /// The `$` tag of an `Obj` ("req", "resp", "html", "attr"), if any.
    pub fn tag(&self) -> Option<&str> {
        match self {
            Value::Obj(f) => f.get("$").and_then(|t| t.as_str()),
            _ => None,
        }
    }
    pub fn field(&self, k: &str) -> Option<&Value> {
        match self {
            Value::Rec(f) => f.get(k),
            Value::Obj(f) => f.get(k),
            _ => None,
        }
    }
}

// ---------- the JSON form ----------

/// How closures are written: the corpus keeps only their tag.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CloForm {
    Tag,
}

/// The deepest a value nests where it is written out by recursion, and read back the same
/// way: a stored row, a job's argument, a recipe's input. JSON documents nest their readers
/// and writers as deep as they are.
pub const MAX_NESTING: usize = 1000;

/// The value as plain JSON. Callers that keep it check its size and depth first
/// (`eval::check_data`); past [MAX_NESTING] a value reads "..." rather than nest further.
pub fn to_json(v: &Value) -> serde_json::Value {
    to_json_at(v, 0)
}

fn to_json_at(v: &Value, depth: usize) -> serde_json::Value {
    use serde_json::{Map, Value as J, json};
    if depth > MAX_NESTING && v.nests() {
        return J::String("...".into());
    }
    let to_json = |x: &Value| to_json_at(x, depth + 1);
    let list = |xs: &[Value]| J::Array(xs.iter().map(to_json).collect());
    let fields = |f: &Fields| {
        let mut m = Map::new();
        for (k, x) in f {
            m.insert(k.to_string(), to_json(x));
        }
        J::Object(m)
    };
    let tagged = |tag: &str, rest: Vec<(&str, J)>| {
        let mut m = Map::new();
        m.insert("$".into(), J::String(tag.into()));
        for (k, x) in rest {
            m.insert(k.into(), x);
        }
        J::Object(m)
    };
    match v {
        Value::Unit => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(n) => json!(n),
        Value::Text(s) => J::String(s.to_string()),
        Value::List(xs) => J::Array(xs.iter().map(to_json).collect()),
        Value::Rec(f) => tagged("rec", vec![("f", fields(&f.to_fields()))]),
        Value::Ctor(c) => tagged("ctor", vec![("c", J::String(c.c.to_string())), ("a", list(&c.a))]),
        Value::Clo(_) => tagged("clo", vec![]),
        Value::Scoped(_) => to_json_at(v.bare(), depth),
        Value::Fn(f) => {
            let mut rest = vec![("h", J::String(f.h.clone()))];
            if let Some(d) = &f.dicts {
                rest.push(("dicts", list(d)));
            }
            tagged("fn", rest)
        }
        Value::Builtin(b) => {
            let mut rest = vec![("name", J::String(b.name.clone()))];
            if let Some(d) = &b.dicts {
                rest.push(("dicts", list(d)));
            }
            tagged("builtin", rest)
        }
        Value::Mk(c) => tagged("mk", vec![("c", J::String(c.to_string()))]),
        Value::Sd(s) => tagged(
            "sd",
            vec![
                ("trait", J::String(s.trait_.clone())),
                ("m", J::String(s.m.clone())),
                ("ty", serde_json::to_value(&s.ty).unwrap_or(J::Null)),
                ("dicts", list(&s.with.params)),
            ],
        ),
        Value::Secret(x) => tagged("secret", vec![("v", to_json(x))]),
        Value::Op(o) => tagged("op", vec![("eff", J::String(o.eff.clone())), ("op", J::String(o.op.clone()))]),
        Value::Origin(o) => tagged("origin", vec![("h", J::String(o.h.clone())), ("url", J::String(o.url.clone()))]),
        Value::Asset(a) => tagged("asset", vec![("h", J::String(a.h.clone())), ("meta", serde_json::to_value(&a.meta).unwrap_or(J::Null))]),
        Value::Pixels(p) => tagged("pixels", vec![("w", json!(p.width())), ("h", json!(p.height()))]),
        Value::Derived(d) => tagged("derived", vec![("work", J::String(d.work.clone())), ("input", to_json(&d.input)), ("key", J::String(d.key.clone()))]),
        Value::Bytes(b) => tagged("bytes", vec![("b", J::String(base64::engine::general_purpose::STANDARD.encode(&**b)))]),
        Value::Json(j) => tagged("json", vec![("v", (**j).clone())]),
        Value::Obj(f) => fields(f),
        Value::Resume(r) => {
            let mut rest = vec![("v", to_json(&r.v))];
            if let Some(s) = &r.s {
                rest.push(("s", to_json(s)));
            }
            tagged("resume", rest)
        }
    }
}

/// Read a value back from its JSON form (table rows, arguments from the outside).
/// Numbers that are not whole are refused: values only hold whole numbers outside Json.
pub fn from_json(j: &serde_json::Value) -> Result<Value, String> {
    use serde_json::Value as J;
    Ok(match j {
        J::Null => Value::Unit,
        J::Bool(b) => Value::Bool(*b),
        J::Number(n) => Value::Int(json_int(n).ok_or_else(|| format!("{n} is not a whole number"))?),
        J::String(s) => Value::text(s),
        J::Array(xs) => Value::list(xs.iter().map(from_json).collect::<Result<_, _>>()?),
        J::Object(m) => {
            let s = |k: &str| m.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            let vals = |k: &str| -> Result<Vec<Value>, String> {
                match m.get(k) {
                    Some(J::Array(xs)) => xs.iter().map(from_json).collect(),
                    _ => Ok(vec![]),
                }
            };
            let dicts = |k: &str| -> Result<Option<Vec<Value>>, String> { if m.contains_key(k) { vals(k).map(Some) } else { Ok(None) } };
            match m.get("$").and_then(|t| t.as_str()) {
                Some("rec") => {
                    let mut f = Fields::new();
                    if let Some(J::Object(o)) = m.get("f") {
                        for (k, x) in o {
                            f.insert(k.as_str().into(), from_json(x)?);
                        }
                    }
                    Value::rec(f)
                }
                Some("ctor") => Value::ctor(&s("c"), vals("a")?),
                Some("fn") => Value::Fn(Arc::new(FnVal { h: s("h"), dicts: dicts("dicts")? })),
                Some("builtin") => Value::Builtin(Arc::new(BuiltinVal { name: s("name"), dicts: dicts("dicts")? })),
                Some("mk") => Value::Mk(Arc::from(s("c"))),
                Some("secret") => Value::Secret(Arc::new(from_json(m.get("v").unwrap_or(&J::Null))?)),
                Some("op") => Value::Op(Arc::new(OpVal { eff: s("eff"), op: s("op") })),
                Some("origin") => Value::Origin(Arc::new(OriginVal { public: s("h").is_empty(), h: s("h"), url: s("url") })),
                Some("asset") => Value::Asset(Arc::new(AssetVal {
                    h: s("h"),
                    meta: serde_json::from_value(m.get("meta").cloned().unwrap_or(J::Null)).map_err(|e| format!("bad asset: {e}"))?,
                })),
                Some("derived") => {
                    let d = DerivedVal::new(s("work"), from_json(m.get("input").unwrap_or(&J::Null))?)?;
                    if m.get("key").and_then(|k| k.as_str()).is_some_and(|k| k != d.key) {
                        return Err("a recipe's key does not match its work and input".into());
                    }
                    Value::Derived(Arc::new(d))
                }
                Some("bytes") => Value::Bytes(Arc::new(base64::engine::general_purpose::STANDARD.decode(s("b")).map_err(|e| format!("bad bytes: {e}"))?)),
                Some("json") => Value::json(m.get("v").cloned().unwrap_or(J::Null)),
                Some("clo") => return Err("a closure cannot be read back".into()),
                Some("pixels") => return Err("decoded pixels cannot be read back".into()),
                _ => {
                    let mut f = Fields::new();
                    for (k, x) in m {
                        f.insert(k.as_str().into(), from_json(x)?);
                    }
                    Value::obj(f)
                }
            }
        }
    })
}

/// The Int that `t` writes out in digits, with a `-` before them if it is negative.
pub fn parse_int(t: &str) -> Option<i64> {
    t.parse().ok().filter(|_| !t.starts_with('+'))
}

/// A JSON number as an Int, if it is whole and fits. One with a point or an exponent (`1e3`) is read
/// as a double, which holds every whole number up to 2^53 and only some of those above.
pub fn json_int(n: &serde_json::Number) -> Option<i64> {
    n.as_i64().or_else(|| n.as_f64().filter(|f| f.fract() == 0.0 && f.abs() < (1u64 << 53) as f64).map(|f| f as i64))
}

/// `JSON.stringify` of a JSON value: keys in their order, numbers and strings as JavaScript writes
/// them, but with every digit of a whole number.
pub fn stringify(j: &serde_json::Value) -> String {
    let mut out = String::new();
    write_json(j, &mut out);
    out
}

pub fn write_json(j: &serde_json::Value, out: &mut String) {
    use serde_json::Value as J;
    match j {
        J::Null => out.push_str("null"),
        J::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        J::Number(n) => write_number(n, out),
        J::String(s) => write_string(s, out),
        J::Array(xs) => {
            out.push('[');
            for (i, x) in xs.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_json(x, out);
            }
            out.push(']');
        }
        J::Object(m) => {
            out.push('{');
            for (i, (k, x)) in m.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_string(k, out);
                out.push(':');
                write_json(x, out);
            }
            out.push('}');
        }
    }
}

/// `JSON.stringify` of a string.
pub fn quote(s: &str) -> String {
    let mut out = String::new();
    write_string(s, &mut out);
    out
}

/// `JSON.parse`'s key order: keys that are array indexes come first, in numeric order.
pub fn js_key_order(j: serde_json::Value) -> serde_json::Value {
    use serde_json::Value as J;
    match j {
        J::Array(xs) => J::Array(xs.into_iter().map(js_key_order).collect()),
        J::Object(m) => {
            let index = |k: &str| -> Option<u32> {
                if k == "0" || (!k.starts_with('0') && !k.is_empty() && k.bytes().all(|b| b.is_ascii_digit())) {
                    k.parse::<u32>().ok().filter(|&n| n != u32::MAX)
                } else {
                    None
                }
            };
            let mut ints: Vec<(u32, String, J)> = Vec::new();
            let mut rest = serde_json::Map::new();
            for (k, x) in m {
                match index(&k) {
                    Some(n) => ints.push((n, k, js_key_order(x))),
                    None => {
                        rest.insert(k, js_key_order(x));
                    }
                }
            }
            if ints.is_empty() {
                return J::Object(rest);
            }
            ints.sort_by_key(|x| x.0);
            let mut out = serde_json::Map::new();
            for (_, k, x) in ints {
                out.insert(k, x);
            }
            for (k, x) in rest {
                out.insert(k, x);
            }
            J::Object(out)
        }
        other => other,
    }
}

// ---------- size ----------

/// How large a value is written out, counting a value every time it appears.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Written {
    /// About how many bytes it takes.
    pub bytes: usize,
    /// How many values those hold.
    pub values: usize,
}

/// Which limit writing a value out would pass.
#[derive(Debug, PartialEq)]
pub enum Excess {
    Size,
    Depth,
}

/// Whether writing `v` out would take more than about `limit` bytes; see [written_size].
pub fn larger_than(v: &Value, limit: usize) -> bool {
    excess(v, limit, usize::MAX).is_some()
}

/// The limit that writing `v` out would pass, if any; see [written_size].
pub fn excess(v: &Value, limit: usize, max_depth: usize) -> Option<Excess> {
    written_size(v, limit, max_depth).err()
}

/// How large `v` is written out (as JSON, HTML or a stored row), if that is at most about `limit`
/// bytes, counting a value every time it appears, and no more than `max_depth` values inside
/// each other. Sharing makes a value cheap to build and huge to write, so encoders ask this
/// first. It stops as soon as it is past a limit, and keeps its own list of what is left to look
/// at, so a deeply nested value costs no stack.
pub fn written_size(v: &Value, limit: usize, max_depth: usize) -> Result<Written, Excess> {
    enum Part<'a> {
        V(&'a Value),
        J(&'a serde_json::Value),
    }
    // What one value takes besides its own text: brackets, commas, quotes.
    const EACH: usize = 8;
    let (mut left, mut values) = (limit, 0);
    let mut todo = Vec::new();
    // Most values asked about are small, so the first one needs no list.
    let mut next = Some((Part::V(v), 0usize));
    while let Some((part, depth)) = next.take().or_else(|| todo.pop()) {
        if depth > max_depth {
            return Err(Excess::Depth);
        }
        let part = if let Part::V(Value::Json(j)) = part { Part::J(j) } else { part };
        // The text of this value or of its names, and how many values are inside it.
        let (own, inside) = match part {
            Part::V(Value::Text(s)) => (s.len(), 0),
            Part::V(Value::Bytes(b)) => (b.len(), 0),
            Part::V(Value::List(xs)) => (0, xs.len()),
            Part::V(Value::Rec(f)) => (f.keys().map(String::len).sum(), f.len()),
            Part::V(Value::Ctor(c)) => (c.c.len(), c.a.len()),
            Part::V(Value::Obj(f)) => (f.keys().map(|k| k.len()).sum(), f.len()),
            Part::V(Value::Secret(_)) => (0, 1),
            Part::V(Value::Derived(d)) => (d.work.len() + d.key.len(), 1),
            Part::V(Value::Resume(r)) => (0, 1 + usize::from(r.s.is_some())),
            Part::J(serde_json::Value::String(s)) => (s.len(), 0),
            Part::J(serde_json::Value::Array(xs)) => (0, xs.len()),
            Part::J(serde_json::Value::Object(m)) => (m.keys().map(String::len).sum(), m.len()),
            _ => (0, 0),
        };
        values += 1;
        // Paid for before they are queued, so the list of what is left stays within the limit.
        match left.checked_sub(own.saturating_add(inside.saturating_mul(EACH))) {
            Some(l) => left = l,
            None => return Err(Excess::Size),
        }
        let d = depth + 1;
        let value = |x| (Part::V(x), d);
        let json = |x| (Part::J(x), d);
        match part {
            Part::V(Value::List(xs)) => todo.extend(xs.iter().map(value)),
            Part::V(Value::Rec(f)) => todo.extend(f.values().map(value)),
            Part::V(Value::Ctor(c)) => todo.extend(c.a.iter().map(value)),
            Part::V(Value::Obj(f)) => todo.extend(f.values().map(value)),
            Part::V(Value::Secret(x)) => todo.push(value(x)),
            Part::V(Value::Derived(x)) => todo.push(value(&x.input)),
            Part::V(Value::Resume(r)) => todo.extend(std::iter::once(&r.v).chain(r.s.as_ref()).map(value)),
            Part::J(serde_json::Value::Array(xs)) => todo.extend(xs.iter().map(json)),
            Part::J(serde_json::Value::Object(m)) => todo.extend(m.values().map(json)),
            _ => {}
        }
    }
    Ok(Written { bytes: limit - left, values })
}

// ---------- equality and display ----------

/// Structural equality, as `==` sees it (`valueEquals`).
pub fn value_equals(a: &Value, b: &Value) -> bool {
    let mut left = usize::MAX;
    equals_within(a, b, &mut left) == Some(true)
}

/// [value_equals] for a caller that pays as it goes: each pair of values takes 1 from `left`, and
/// two Texts, Bytes or names in Json that are as long as each other a 32nd of their length more.
/// The answer is None once `left` is used up. What it takes depends on what the values hold, never
/// on whether they share memory.
pub fn equals_within(a: &Value, b: &Value, left: &mut usize) -> Option<bool> {
    Equality { left, later: Vec::new() }.run(a, b, false)
}

/// Whether two functions are the same code and hold the same values, so that whatever one of
/// them takes the other takes too.
pub fn same_function(a: &Value, b: &Value) -> bool {
    let mut left = usize::MAX;
    Equality { left: &mut left, later: Vec::new() }.run(a, b, true) == Some(true)
}

/// The levels of two values compared by recursion before the rest waits on a list.
const COMPARE_ON_STACK: u32 = 64;

struct Equality<'a, 'l> {
    left: &'l mut usize,
    /// Pairs found too deep to compare where they are.
    later: Vec<(&'a Value, &'a Value, bool)>,
}

impl<'a> Equality<'a, '_> {
    fn run(mut self, a: &'a Value, b: &'a Value, json: bool) -> Option<bool> {
        let mut next = Some((a, b, json));
        while let Some((a, b, json)) = next {
            if !self.pair(a, b, json, 0)? {
                return Some(false);
            }
            next = self.later.pop();
        }
        Some(true)
    }

    fn all(&mut self, pairs: impl Iterator<Item = (&'a Value, &'a Value)>, json: bool, depth: u32) -> Option<bool> {
        for (a, b) in pairs {
            if !self.pair(a, b, json, depth)? {
                return Some(false);
            }
        }
        Some(true)
    }

    fn dicts(&mut self, a: &'a Option<Vec<Value>>, b: &'a Option<Vec<Value>>, depth: u32) -> Option<bool> {
        match (a, b) {
            (Some(a), Some(b)) => Some(a.len() == b.len() && self.all(a.iter().zip(b), true, depth)?),
            (a, b) => Some(a.is_none() && b.is_none()),
        }
    }

    /// Whether two lambdas do the same: the same code, wherever it is written, with the same
    /// values in what it reads of the code around it.
    fn lambdas(&mut self, x: &'a Closure, y: &'a Closure, json: bool, depth: u32) -> Option<bool> {
        let (p, q) = (reads(x.lam.get()), reads(y.lam.get()));
        pay(self.left, p.nodes)?;
        let same_code = || {
            let alike = (p.nodes, p.locals.len(), p.dicts.len(), p.cycle) == (q.nodes, q.locals.len(), q.dicts.len(), q.cycle);
            alike && (!p.cycle || x.comp == y.comp) && settled(x.lam.get(), &p) == settled(y.lam.get(), &q)
        };
        if !x.lam.is(&y.lam) && !same_code() {
            return Some(false);
        }
        let locals = p.locals.iter().zip(&q.locals).map(|(&i, &j)| (x.local(i), y.local(j)));
        let dicts = p.dicts.iter().zip(&q.dicts).map(|(&i, &j)| (x.dicts.get(i as usize), y.dicts.get(j as usize)));
        for held in locals.chain(dicts) {
            let same = match held {
                (Some(a), Some(b)) => self.pair(a, b, json, depth)?,
                (a, b) => a.is_none() && b.is_none(),
            };
            if !same {
                return Some(false);
            }
        }
        Some(true)
    }

    /// `json`: inside a request, response or Html, two values are equal when they write the
    /// same JSON (so a record's field order counts).
    fn pair(&mut self, a: &'a Value, b: &'a Value, json: bool, depth: u32) -> Option<bool> {
        use Value as V;
        if depth >= COMPARE_ON_STACK {
            self.later.push((a, b, json));
            return Some(true);
        }
        pay(self.left, 1)?;
        let d = depth + 1;
        Some(match (a, b) {
            (V::Unit, V::Unit) => true,
            (V::Bool(x), V::Bool(y)) => x == y,
            (V::Int(x), V::Int(y)) => x == y,
            (V::Text(x), V::Text(y)) => same_bytes(x.as_bytes(), y.as_bytes(), self.left)?,
            (V::List(x), V::List(y)) => x.len() == y.len() && self.all(x.iter().zip(y.iter()), json, d)?,
            (V::Rec(x), V::Rec(y)) if json => x.len() == y.len() && x.keys().eq(y.keys()) && self.all(x.values().zip(y.values()), json, d)?,
            (V::Rec(x), V::Rec(y)) => {
                if x.len() != y.len() {
                    return Some(false);
                }
                for (k, p) in x.iter() {
                    let Some(q) = y.get(k) else { return Some(false) };
                    if !self.pair(p, q, json, d)? {
                        return Some(false);
                    }
                }
                true
            }
            (V::Ctor(x), V::Ctor(y)) => x.c == y.c && x.a.len() == y.a.len() && self.all(x.a.iter().zip(y.a.iter()), json, d)?,
            (V::Fn(x), V::Fn(y)) => x.h == y.h && (!json || self.dicts(&x.dicts, &y.dicts, d)?),
            (V::Secret(x), V::Secret(y)) => self.pair(x, y, json, d)?,
            (V::Bytes(x), V::Bytes(y)) => same_bytes(x, y, self.left)?,
            (V::Builtin(x), V::Builtin(y)) => x.name == y.name && (!json || self.dicts(&x.dicts, &y.dicts, d)?),
            (V::Json(x), V::Json(y)) => json_equals_within(x, y, self.left)?,
            (V::Obj(x), V::Obj(y)) => {
                if !json {
                    let tag = x.get("$").and_then(|t| t.as_str());
                    if tag.is_none() || tag != y.get("$").and_then(|t| t.as_str()) {
                        return Some(Arc::ptr_eq(x, y));
                    }
                }
                x.len() == y.len() && x.keys().eq(y.keys()) && self.all(x.values().zip(y.values()), true, d)?
            }
            (V::Clo(x), V::Clo(y)) => self.lambdas(x, y, json, d)?,
            (V::Sd(x), V::Sd(y)) => {
                let (p, q) = (&x.with, &y.with);
                let others = |w: &'a With| w.others.iter().map(|(.., v)| v);
                x.trait_ == y.trait_
                    && x.m == y.m
                    && x.ty == y.ty
                    && p.params.len() == q.params.len()
                    && p.impls.iter().map(|i| &i.h).eq(q.impls.iter().map(|i| &i.h))
                    && p.others.iter().map(|(t, ty, _)| (t, ty)).eq(q.others.iter().map(|(t, ty, _)| (t, ty)))
                    && self.all(p.params.iter().zip(&q.params), json, d)?
                    && self.all(others(p).zip(others(q)), json, d)?
            }
            (V::Op(x), V::Op(y)) => x.eff == y.eff && x.op == y.op,
            (V::Origin(x), V::Origin(y)) => x.url == y.url && (!json || x.h == y.h),
            (V::Asset(x), V::Asset(y)) => x.meta.sha256 == y.meta.sha256 && (!json || (x.h == y.h && x.meta == y.meta)),
            (V::Derived(x), V::Derived(y)) => x.key == y.key,
            (V::Pixels(x), V::Pixels(y)) => Arc::ptr_eq(x, y) || (json && x.dimensions() == y.dimensions()),
            (V::Mk(x), V::Mk(y)) => x == y,
            (V::Resume(x), V::Resume(y)) if json => match (&x.s, &y.s) {
                (Some(s), Some(t)) => self.pair(&x.v, &y.v, json, d)? && self.pair(s, t, json, d)?,
                (None, None) => self.pair(&x.v, &y.v, json, d)?,
                _ => false,
            },
            (V::Scoped(_), _) | (_, V::Scoped(_)) => self.pair(a.bare(), b.bare(), json, d)?,
            _ => false,
        })
    }
}

fn pay(left: &mut usize, n: usize) -> Option<()> {
    *left = left.checked_sub(n)?;
    Some(())
}

/// Whether two runs of bytes are the same, counted as in [equals_within].
fn same_bytes(a: &[u8], b: &[u8], left: &mut usize) -> Option<bool> {
    if a.len() != b.len() {
        return Some(false);
    }
    pay(left, a.len() / 32)?;
    Some(a == b)
}

/// Whether two JSON values are the same but for the order of names in an object (their canonical
/// text is the same), counted as in [equals_within].
fn json_equals_within(a: &serde_json::Value, b: &serde_json::Value, left: &mut usize) -> Option<bool> {
    use serde_json::Value as J;
    pay(left, 1)?;
    Some(match (a, b) {
        (J::Null, J::Null) => true,
        (J::Bool(x), J::Bool(y)) => x == y,
        // 1 and 1.0 are written the same.
        (J::Number(x), J::Number(y)) => {
            x == y || {
                let (mut p, mut q) = (String::new(), String::new());
                write_number(x, &mut p);
                write_number(y, &mut q);
                p == q
            }
        }
        (J::String(x), J::String(y)) => same_bytes(x.as_bytes(), y.as_bytes(), left)?,
        (J::Array(x), J::Array(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            for (p, q) in x.iter().zip(y) {
                if !json_equals_within(p, q, left)? {
                    return Some(false);
                }
            }
            true
        }
        // In any order: a database may keep them in one of its own.
        (J::Object(x), J::Object(y)) => {
            if x.len() != y.len() {
                return Some(false);
            }
            for (k, p) in x {
                pay(left, k.len() / 32)?;
                let Some(q) = y.get(k) else { return Some(false) };
                if !json_equals_within(p, q, left)? {
                    return Some(false);
                }
            }
            true
        }
        _ => false,
    })
}

/// The longest a value reads in a message: one shared in many places is written once per use.
const MAX_SHOWN: usize = 64 * 1024 * 1024;

/// How a value reads in messages (`showValue`). What is still to write waits on a list, so a
/// deeply nested value costs no stack.
pub fn show_value(v: &Value) -> String {
    enum Next<'a> {
        Value(&'a Value),
        Name(&'a str),
        Text(&'static str),
    }
    /// The items with commas between, last first, as the list is read from its end.
    fn separated<'a>(next: &mut Vec<Next<'a>>, items: impl ExactSizeIterator<Item = &'a Value> + DoubleEndedIterator) {
        for (i, x) in items.enumerate().rev() {
            next.push(Next::Value(x));
            if i > 0 {
                next.push(Next::Text(", "));
            }
        }
    }
    let mut out = String::new();
    let mut next = vec![Next::Value(v)];
    while let Some(n) = next.pop() {
        if out.len() > MAX_SHOWN {
            out.push_str("...");
            break;
        }
        match n {
            Next::Text(s) => out.push_str(s),
            Next::Name(s) => out.push_str(s),
            Next::Value(Value::List(xs)) => {
                out.push('[');
                next.push(Next::Text("]"));
                separated(&mut next, xs.iter());
            }
            Next::Value(Value::Rec(f)) => {
                out.push_str("{ ");
                next.push(Next::Text(" }"));
                let fields: Vec<_> = f.iter().collect();
                for (i, (k, x)) in fields.into_iter().enumerate().rev() {
                    next.extend([Next::Value(x), Next::Text(": "), Next::Name(k)]);
                    if i > 0 {
                        next.push(Next::Text(", "));
                    }
                }
            }
            Next::Value(Value::Ctor(c)) => {
                out.push_str(&c.c);
                if !c.a.is_empty() {
                    out.push('(');
                    next.push(Next::Text(")"));
                    separated(&mut next, c.a.iter());
                }
            }
            Next::Value(other) => out.push_str(&show_flat(other)),
        }
    }
    out
}

/// [show_value] for a value that is not a list, record or variant.
fn show_flat(v: &Value) -> String {
    match v {
        // Written by show_value itself.
        Value::List(_) | Value::Rec(_) | Value::Ctor(_) => String::new(),
        Value::Unit => "()".into(),
        Value::Text(s) => quote(s),
        Value::Bool(b) => b.to_string(),
        Value::Int(n) => n.to_string(),
        Value::Fn(f) => format!("<fn {}>", short_hash(&f.h)),
        Value::Builtin(b) => format!("<builtin {}>", b.name),
        Value::Mk(c) => format!("<constructor {c}>"),
        Value::Clo(_) => "<closure>".into(),
        Value::Scoped(_) => show_flat(v.bare()),
        Value::Sd(s) => format!("<{}.{}>", s.trait_, s.m),
        Value::Secret(_) => "<secret>".into(),
        Value::Origin(o) => format!("Origin({})", o.url),
        Value::Asset(a) => format!("Asset({})", a.url()),
        Value::Derived(d) => format!("Derived({})", d.key),
        Value::Pixels(p) => format!("Pixels({}x{})", p.width(), p.height()),
        Value::Bytes(b) => format!("<{} bytes>", b.len()),
        Value::Op(o) => {
            let eff = if shadow_lang::core::is_builtin_typedef(&o.eff) { o.eff.clone() } else { short_hash(&o.eff) };
            format!("<{eff}.{}>", o.op)
        }
        Value::Json(j) => format!("Json({})", stringify(j)),
        Value::Resume(_) => "<resume>".into(),
        Value::Obj(f) => {
            let s = |k: &str| f.get(k).and_then(|x| x.as_str()).unwrap_or_default().to_string();
            match v.tag() {
                Some("html") => {
                    let n = f.get("n").unwrap_or(&Value::Unit);
                    if larger_than(n, MAX_SHOWN) {
                        return "Html(...)".into();
                    }
                    format!("Html({})", utf16_prefix_ellipsis(&crate::html::render_html(n), 200))
                }
                Some("attr") => match f.get("v") {
                    Some(Value::Text(x)) => format!("Attribute({}={})", s("n"), quote(x)),
                    _ => format!("Attribute({}: absent)", s("n")),
                },
                Some("req") => format!("Request({} {})", s("method"), s("path")),
                Some("router") => {
                    let n = f.get("routes").and_then(|r| r.as_list()).map_or(0, |r| r.len());
                    format!("Router({n} route{})", if n == 1 { "" } else { "s" })
                }
                Some("resp") => {
                    let status = f.get("status").and_then(|x| x.as_int()).unwrap_or(0);
                    format!("Response({status}, {})", quote(&s("body")))
                }
                _ => "undefined".into(),
            }
        }
    }
}

/// The first n UTF-16 units of s, then "..." if it was longer.
fn utf16_prefix_ellipsis(s: &str, n: usize) -> String {
    if s.encode_utf16().count() <= n {
        return s.to_string();
    }
    format!("{}...", utf16_slice(s, 0, n))
}

/// `s.slice(from, to)` in UTF-16 units. A surrogate pair cut in half is dropped.
pub fn utf16_slice(s: &str, from: usize, to: usize) -> String {
    let mut out = String::new();
    let mut at = 0;
    for c in s.chars() {
        let w = c.len_utf16();
        if at >= from && at + w <= to {
            out.push(c);
        }
        at += w;
        if at >= to {
            break;
        }
    }
    out
}

pub fn utf16_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// The pieces joined, as one Text, copied once (no String in between). The pieces are Texts,
/// so in NFC; where one starts with a character that could combine with the text before it
/// ("e" ++ "\u{301}"), the joined text is normalized again.
pub fn concat_text(parts: &[&str]) -> Text {
    if parts.iter().skip(1).any(|p| !shadow_core::text::joins_cleanly(p)) && parts.iter().any(|p| !p.is_empty()) {
        return Text::new(&parts.concat());
    }
    let len: usize = parts.iter().map(|p| p.len()).sum();
    if len <= INLINE {
        let mut buf = [0u8; INLINE];
        let mut at = 0;
        for p in parts {
            buf[at..at + p.len()].copy_from_slice(p.as_bytes());
            at += p.len();
        }
        return Text(Repr::Inline { len: len as u8, buf });
    }
    let mut buf: Arc<[std::mem::MaybeUninit<u8>]> = Arc::new_uninit_slice(len);
    let dst = Arc::get_mut(&mut buf).expect("a new Arc has one owner");
    let mut at = 0;
    for p in parts {
        // SAFETY: `at + p.len() <= len`, the buffer's length; source and buffer don't overlap.
        unsafe { std::ptr::copy_nonoverlapping(p.as_ptr(), dst.as_mut_ptr().add(at).cast::<u8>(), p.len()) };
        at += p.len();
    }
    // SAFETY: every byte was written above, and the bytes are whole &strs one after another,
    // so they are UTF-8; Arc<[u8]> and Arc<str> have the same layout.
    Text(Repr::Heap(unsafe {
        let bytes: Arc<[u8]> = buf.assume_init();
        Arc::from_raw(Arc::into_raw(bytes) as *const str)
    }))
}

/// `<` on Text: by Unicode code point, which is the order of the UTF-8 bytes, so it agrees with
/// SQLite's `BINARY` and Postgres' `COLLATE "C"`. (Comparing UTF-16 units instead would put
/// "😀" before "\u{FFFD}".) Locale-aware order belongs in a library.
pub fn text_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    a.cmp(b)
}

/// The whitespace JavaScript's `trim` removes.
pub fn js_space(c: char) -> bool {
    c == '\u{feff}' || (c.is_whitespace() && c != '\u{85}')
}

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(js_space)
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&stringify(&to_json(self)))
    }
}

/// The corpus form of a value: closures, which hold evaluator internals, become {"$":"clo"}.
pub fn plain(v: &Value) -> serde_json::Value {
    let _ = CloForm::Tag;
    to_json(v)
}
const _: () = assert!(std::mem::size_of::<Value>() == 24);

#[cfg(test)]
mod fields_tests {
    use super::*;

    /// Equal records are the same JSON, whoever made them.
    #[test]
    fn a_record_has_its_fields_by_name_however_it_was_made() {
        for n in [1usize, 2, 8, 9, 40] {
            let names: Vec<String> = (0..n).map(|i| format!("f{i:02}")).collect();
            let int = |name: &String| (Text::from(name.as_str()), Value::Int(names.binary_search(name).unwrap() as i64));
            let whole = Value::rec(names.iter().map(int).collect());
            let text = to_json(&whole).to_string();
            assert_eq!(to_json(&Value::rec(names.iter().rev().map(int).collect())).to_string(), text);
            let mut one_by_one = Record::from(Fields::new());
            for name in names.iter().step_by(2).chain(names.iter().skip(1).step_by(2)) {
                one_by_one.insert(name.clone(), int(name).1);
            }
            assert_eq!(to_json(&Value::Rec(Arc::new(one_by_one))).to_string(), text);
            let other_way: serde_json::Map<_, _> = names.iter().rev().map(|name| (name.clone(), int(name).1.as_int().into())).collect();
            assert_eq!(to_json(&from_json(&serde_json::json!({ "$": "rec", "f": other_way })).unwrap()).to_string(), text);
        }
    }

    #[test]
    fn fields_keep_order_and_answers_past_the_small_size() {
        for n in [0usize, 1, 7, 8, 9, 40] {
            let mut f = Fields::new();
            let mut m: IndexMap<String, Value> = IndexMap::new();
            for i in 0..n {
                let k = format!("k{}", (i * 7) % 41);
                assert_eq!(f.insert(k.as_str().into(), Value::Int(i as i64)).is_some(), m.insert(k, Value::Int(i as i64)).is_some());
            }
            // Setting an existing name keeps its place.
            if n > 2 {
                f.insert("k7".into(), Value::Int(-1));
                m.insert("k7".into(), Value::Int(-1));
            }
            let a: Vec<(String, i64)> = f.iter().map(|(k, v)| (k.to_string(), v.as_int().unwrap())).collect();
            let b: Vec<(String, i64)> = m.iter().map(|(k, v)| (k.clone(), v.as_int().unwrap())).collect();
            assert_eq!(a, b, "n = {n}");
            for (k, v) in &m {
                assert_eq!(f.get(k).and_then(|x| x.as_int()), v.as_int());
            }
            assert!(f.get("missing").is_none());
            assert_eq!(f.shift_remove("k7").is_some(), m.shift_remove("k7").is_some());
            assert_eq!(f.keys().map(|k| k.to_string()).collect::<Vec<_>>(), m.keys().cloned().collect::<Vec<_>>());
            assert_eq!(f.len(), m.len());
        }
    }
}

/// A fast hash for the runtime's own tables, whose keys come from code (definition hashes,
/// node addresses, builtin names), never from a request, so there is no flooding to guard
/// against. It reads 8 bytes a step (the FxHash mix). Maps with keys a client can choose keep
/// SipHash.
pub type CodeHash = std::hash::BuildHasherDefault<CodeHasher>;

#[derive(Default)]
pub struct CodeHasher(u64);

impl CodeHasher {
    #[inline]
    fn mix(&mut self, w: u64) {
        self.0 = (self.0.rotate_left(5) ^ w).wrapping_mul(0x51_7c_c1_b7_27_22_0a_95);
    }
}

impl std::hash::Hasher for CodeHasher {
    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let (words, rest) = bytes.as_chunks::<8>();
        for w in words {
            self.mix(u64::from_le_bytes(*w));
        }
        if !rest.is_empty() {
            let mut b = [0u8; 8];
            b[..rest.len()].copy_from_slice(rest);
            self.mix(u64::from_le_bytes(b));
        }
    }
    #[inline]
    fn write_u8(&mut self, i: u8) {
        self.mix(i as u64);
    }
    #[inline]
    fn write_usize(&mut self, i: usize) {
        self.mix(i as u64);
    }
}

/// A map keyed by something from code (see `CodeHash`).
pub type CodeMap<K, V> = std::collections::HashMap<K, V, CodeHash>;

/// A `Json` value's JSON (null for anything else).
pub fn plain_json(v: &Value) -> serde_json::Value {
    match v {
        Value::Json(j) => (**j).clone(),
        _ => serde_json::Value::Null,
    }
}
