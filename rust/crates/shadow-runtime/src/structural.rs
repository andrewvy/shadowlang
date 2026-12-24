//! Structural (derived) Show, Eq, Order, Hash, Encode, Decode, Render, AttributeValue and Form
//! dictionaries: they walk a value by its type, and take steps for what they visit (cost.rs).

use crate::cost::{STEP, chars, written};
use crate::eval::{MAX_ENCODED, MAX_TEXT, R, Runtime, Shape, deeper, encodable, fail, sized, text_too_long, type_tag};
use crate::html::html;
use crate::http::not_text;
use crate::value::*;
use shadow_core::ast::{Type, plain_name};
use shadow_core::hash::utf16_cmp;
use shadow_core::text::counted;
use shadow_lang::core::{builtin_typedef, erase_effect_args, subst_params};
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

/// What the walks of one call share: the work not yet charged, and the types met so far.
pub(crate) struct Visits<'a> {
    rt: &'a Runtime,
    /// Units of work since the last whole step (less than [STEP]).
    units: Cell<usize>,
    /// The size of the JSON that impls gave for the parts of a value that is written.
    given: Cell<usize>,
    /// How to go on at a named type, by its address and what the dictionary walked by has for the
    /// types inside. Every type a walk meets outlives it: it is part of that dictionary, or of a
    /// shape kept here.
    ways: RefCell<Vec<(usize, usize, Way)>>,
}

/// How a walk goes on at a value of a named type.
#[derive(Clone)]
enum Way {
    /// By the structure of the type.
    Shape(Rc<Shape>),
    /// Through the type's own impl: its dictionary.
    Impl(Value),
}

impl<'a> Visits<'a> {
    pub(crate) fn new(rt: &'a Runtime) -> Visits<'a> {
        Visits { rt, units: Cell::new(0), given: Cell::new(0), ways: RefCell::new(Vec::new()) }
    }

    /// Take the JSON that an impl gave for a part of a value: together these may not be larger
    /// than one value's JSON may be.
    fn take(&self, j: &Value) -> R<()> {
        encodable(j, WHOLE)?;
        let size = written(j);
        self.pay(size)?;
        self.given.set(self.given.get().saturating_add(size));
        if self.given.get() > MAX_ENCODED { fail("limit", format!("{WHOLE} grew past {} MiB", MAX_ENCODED >> 20)) } else { Ok(()) }
    }

    #[inline]
    fn pay(&self, units: usize) -> R<()> {
        let n = self.units.get() + units;
        self.units.set(n % STEP);
        if n < STEP { Ok(()) } else { self.rt.charge_steps((n / STEP) as i64) }
    }

    /// The way on at the type `t`, found once for each place that names it.
    fn way(&self, t: &Type, with: usize, find: impl FnOnce() -> R<Way>) -> R<Way> {
        let at = std::ptr::from_ref(t) as usize;
        if let Some((.., w)) = self.ways.borrow().iter().find(|(x, y, _)| (*x, *y) == (at, with)) {
            return Ok(w.clone());
        }
        let w = find()?;
        self.ways.borrow_mut().push((at, with, w.clone()));
        Ok(w)
    }

    fn shape(&self, t: &Type, h: &str, args: &Option<Vec<Type>>) -> R<Rc<Shape>> {
        match self.way(t, 0, || Ok(Way::Shape(self.rt.shape_of(h, args.as_deref().unwrap_or(&[]))?)))? {
            Way::Shape(s) => Ok(s),
            Way::Impl(_) => fail("runtime", "expected a shape"),
        }
    }
}

/// What `Encode` makes, as a message about its size names it.
const WHOLE: &str = "a value's JSON";

/// Units a pair of values takes to compare.
const PAIR: usize = 8;

/// One level of a walk that recurses as deep as its value nests, so it goes through `deeper`
/// unless a value of type `t` holds no others.
#[inline]
fn level<T>(t: &Type, f: impl FnOnce() -> R<T>) -> R<T> {
    match t {
        Type::Int | Type::Text | Type::Bool | Type::Unit | Type::Json => f(),
        _ => deeper(f),
    }
}

/// A walk by one structural dictionary.
#[derive(Clone, Copy)]
struct S<'a> {
    seen: &'a Visits<'a>,
    trait_: &'a str,
    with: &'a Arc<With>,
}

/// The dictionary of a builtin trait that comes from the structure of `ty`.
pub(crate) fn structural_dict(trait_: &str, ty: &Type, with: &Arc<With>) -> R<Value> {
    let Some(td) = builtin_typedef(trait_) else { return fail("runtime", format!("no builtin trait {trait_}")) };
    let mut f = Fields::new();
    for (m, _) in td.record.iter().flatten() {
        let sd = Structural { trait_: trait_.to_string(), m: m.clone(), ty: ty.clone(), with: with.clone() };
        f.insert(m.as_str().into(), Value::Sd(Arc::new(sd)));
    }
    Ok(Value::rec(f))
}

/// The dictionary of `Attributes` for a record: what stands before its fields, and before those of
/// the records inside it. It is the same each time, so the method only gives it out.
pub(crate) fn attributes_dict(rt: &Runtime, ty: &Type, with: &With) -> R<Value> {
    let mut all = vec![];
    if !with.impls.is_empty() || !with.params.is_empty() {
        attached(rt, ty, with, &mut vec![], &mut vec![], &mut all)?;
    }
    let with = With { params: vec![Value::list(all)], ..With::default() };
    let sd = Structural { trait_: "Attributes".into(), m: "attached".into(), ty: ty.clone(), with: Arc::new(with) };
    Ok(Value::rec(Fields::from_iter([("attached", Value::Sd(Arc::new(sd)))])))
}

/// Add the attributes of the type `t`, which stands at the end of `path`. `inside`: the types on
/// the way there.
fn attached(rt: &Runtime, t: &Type, with: &With, path: &mut Vec<Value>, inside: &mut Vec<Type>, all: &mut Vec<Value>) -> R<()> {
    rt.charge_steps(1)?;
    let mut add = |d: &Value| -> R<()> {
        for a in rt.call_method(d, "attached", vec![])?.as_list().unwrap_or_default() {
            let (at, kind, value) = (a.field("at"), a.field("kind"), a.field("value"));
            let at = path.iter().chain(at.and_then(Value::as_list).unwrap_or_default()).cloned().collect();
            all.push(attach(Value::list(at), kind.cloned().unwrap_or_default(), value.cloned().unwrap_or_default()));
        }
        Ok(())
    };
    let (h, args) = match t {
        Type::Param { i } => return with.params.get(*i as usize).map_or(Ok(()), add),
        Type::Named { h, args } if !inside.contains(t) => (h, args.as_deref().unwrap_or_default()),
        _ => return Ok(()),
    };
    let erased = erase_effect_args(t.clone());
    if let Some(i) = with.impls.iter().find(|i| is_for(&i.head, &erased, &mut vec![])) {
        add(&rt.impl_dict(&i.h, vec![])?)?;
    }
    let shape = rt.shape_of(h, args)?;
    if shape.td.opaque.is_some() {
        return Ok(());
    }
    inside.push(t.clone());
    for (f, t) in shape.fields.record.iter().flatten() {
        path.push(Value::text(f.as_str()));
        attached(rt, t, with, path, inside, all)?;
        path.pop();
    }
    inside.pop();
    Ok(())
}

/// `Field.attach`: an attribute, where it is, and which type it has (its `FieldAttribute`).
pub(crate) fn attach(at: Value, kind: Value, value: Value) -> Value {
    Value::rec(Fields::from_iter([("at", at), ("kind", kind), ("value", value)]))
}

/// Fill `sub` with what the type parameters of an impl's `head` stand for, if it is for `t`.
fn is_for(head: &Type, t: &Type, sub: &mut Vec<Type>) -> bool {
    let all = |xs: &[Type], ys: &[Type], sub: &mut Vec<Type>| xs.len() == ys.len() && xs.iter().zip(ys).all(|(x, y)| is_for(x, y, sub));
    match (head, t) {
        (Type::Param { i }, _) => {
            let i = *i as usize;
            if sub.len() <= i {
                sub.resize(i + 1, Type::Never);
            }
            // Each time it is there it stands for the same type.
            let first = sub[i] == Type::Never;
            if first {
                sub[i] = t.clone();
            }
            first || sub[i] == *t
        }
        (Type::List { a: x }, Type::List { a: y }) | (Type::Option { a: x }, Type::Option { a: y }) => is_for(x, y, sub),
        (Type::Named { h: x, args: xs }, Type::Named { h: y, args: ys }) => {
            x == y && all(xs.as_deref().unwrap_or_default(), ys.as_deref().unwrap_or_default(), sub)
        }
        _ => head == t,
    }
}

impl<'a> S<'a> {
    fn of(seen: &'a Visits<'a>, f: &'a Structural) -> S<'a> {
        S { seen, trait_: &f.trait_, with: &f.with }
    }

    fn slot(&self, i: u32, m: &str, xs: Vec<Value>) -> R<Value> {
        let d = self.with.params.get(i as usize).cloned().unwrap_or_default();
        self.seen.rt.call_method(&d, m, xs)
    }

    /// Method `m` of slot `i`, when that one is structural too: walked from here, as part of this walk.
    fn inner(&self, i: u32, m: &str) -> Option<(S<'a>, &'a Type)> {
        match self.with.params.get(i as usize)?.field(m)? {
            Value::Sd(f) if f.m == m => Some((S::of(self.seen, f), &f.ty)),
            _ => None,
        }
    }

    /// How this walk goes on at the named type `t`, `h<args>`.
    fn way(&self, t: &Type, h: &str, args: &Option<Vec<Type>>) -> R<Way> {
        if self.with.impls.is_empty() {
            return Ok(Way::Shape(self.seen.shape(t, h, args)?));
        }
        self.seen.way(t, Arc::as_ptr(self.with) as usize, || match self.own(t)? {
            Some(d) => Ok(Way::Impl(d)),
            None => Ok(Way::Shape(self.seen.rt.shape_of(h, args.as_deref().unwrap_or(&[]))?)),
        })
    }

    /// The dictionary of the type's own impl, if `t` is one of the types inside that have one.
    fn own(&self, t: &Type) -> R<Option<Value>> {
        let t = &erase_effect_args(t.clone());
        let mut sub = Vec::new();
        let Some(i) = self.with.impls.iter().find(|i| {
            sub.clear();
            is_for(&i.head, t, &mut sub)
        }) else {
            return Ok(None);
        };
        let needs = i.bounds.iter().map(|(p, tr)| self.dict(tr, &subst_params(&Type::Param { i: *p }, &sub))).collect::<R<_>>()?;
        Ok(Some(self.seen.rt.impl_dict(&i.h, needs)?))
    }

    /// The dictionary of `trait_` for `t`, a type inside, that an impl needs.
    fn dict(&self, trait_: &str, t: &Type) -> R<Value> {
        if trait_ != self.trait_ {
            let t = &erase_effect_args(t.clone());
            let other = self.with.others.iter().find(|(tr, ty, _)| tr == trait_ && ty == t);
            return other.map_or_else(|| fail("runtime", format!("no {trait_} for a type inside")), |(.., d)| Ok(d.clone()));
        }
        match t {
            Type::Param { i } => Ok(self.with.params.get(*i as usize).cloned().unwrap_or_default()),
            _ => match self.own(t)? {
                Some(d) => Ok(d),
                None => structural_dict(trait_, t, self.with),
            },
        }
    }

    fn pay(&self, units: usize) -> R<()> {
        self.seen.pay(units)
    }

    /// Write `v` onto `out`, which holds the whole text: each level appends its own part, so the
    /// time is linear in the result.
    fn show(&self, v: &Value, t: &Type, out: &mut String) -> R<()> {
        level(t, || self.show_at(v, t, out))
    }

    fn show_at(&self, v: &Value, t: &Type, out: &mut String) -> R<()> {
        self.pay(32)?;
        // Text of this many UTF-16 units is never more bytes than this.
        if out.len() > 3 * MAX_TEXT {
            return text_too_long();
        }
        match t {
            Type::Param { i } => match self.inner(*i, "show") {
                Some((s, t)) => s.show(v, t, out)?,
                None => out.push_str(self.slot(*i, "show", vec![v.clone()])?.as_str().unwrap_or_default()),
            },
            Type::Text => {
                let x = v.as_str().unwrap_or_default();
                self.pay(x.len().saturating_mul(2))?;
                out.push_str(&quote(x));
            }
            Type::Unit => out.push_str("()"),
            Type::Json => {
                if let Value::Json(j) = v {
                    self.pay(written(v))?;
                    write_json(j, out);
                }
            }
            Type::List { a } => {
                out.push('[');
                for (i, x) in v.as_list().unwrap_or_default().iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.show(x, a, out)?;
                }
                out.push(']');
            }
            Type::Option { a } => match v {
                Value::Ctor(c) if &*c.c == "Some" => {
                    out.push_str("Some(");
                    self.show(&c.a[0], a, out)?;
                    out.push(')');
                }
                _ => out.push_str("None"),
            },
            Type::Named { h, .. } if h == "Bytes" => out.push_str(&show_value(v)),
            Type::Named { h, args } => {
                let sh = match self.way(t, h, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => {
                        out.push_str(self.seen.rt.call_method(&d, "show", vec![v.clone()])?.as_str().unwrap_or_default());
                        return Ok(());
                    }
                };
                if let Some(rec) = &sh.fields.record {
                    out.push_str(plain_name(&sh.td.name));
                    out.push_str(" { ");
                    for (i, (n, x)) in rec.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(n);
                        out.push_str(": ");
                        // A labelled field never reaches text through a derived Show.
                        if sh.td.labels.as_ref().is_some_and(|l| l.contains_key(n)) {
                            out.push_str("<masked>");
                        } else {
                            self.show(v.field(n).unwrap_or(&Value::Unit), x, out)?;
                        }
                    }
                    out.push_str(" }");
                    return Ok(());
                }
                let Value::Ctor(c) = v else { return fail("runtime", "expected a variant") };
                let ts = sh.variant(&c.c)?;
                out.push_str(&c.c);
                if ts.is_empty() {
                    return Ok(());
                }
                out.push('(');
                for (i, x) in ts.iter().enumerate() {
                    if i > 0 {
                        out.push_str(", ");
                    }
                    self.show(&c.a[i], x, out)?;
                }
                out.push(')');
            }
            _ => match v {
                Value::Int(n) => out.push_str(&n.to_string()),
                Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
                Value::Text(s) => out.push_str(s),
                Value::Unit => out.push_str("null"),
                _ => out.push_str("[object Object]"),
            },
        }
        Ok(())
    }

    fn cmp(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        level(t, || self.cmp_at(a, b, t))
    }

    fn cmp_at(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        self.pay(PAIR)?;
        Ok(match t {
            Type::Param { i } => match self.inner(*i, "compare") {
                Some((s, t)) => s.cmp(a, b, t)?,
                None => order_of(&self.slot(*i, "compare", vec![a.clone(), b.clone()])?),
            },
            Type::Int => ord(a.as_int().cmp(&b.as_int())),
            Type::Text => {
                let (x, y) = (a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default());
                self.pay(x.len().min(y.len()) / 4)?;
                ord(text_cmp(x, y))
            }
            Type::Bool => (a.truthy() as i32) - (b.truthy() as i32),
            Type::Unit => 0,
            Type::Json => {
                self.pay(written(a).saturating_add(written(b)))?;
                ord(utf16_cmp(&json_text(a), &json_text(b)))
            }
            Type::List { a: et } => {
                let xs = a.as_list().unwrap_or_default();
                let ys = b.as_list().unwrap_or_default();
                for i in 0..xs.len().min(ys.len()) {
                    let c = self.cmp(&xs[i], &ys[i], et)?;
                    if c != 0 {
                        return Ok(c);
                    }
                }
                ord(xs.len().cmp(&ys.len()))
            }
            Type::Option { a: et } => {
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return Ok(0) };
                if x.c != y.c {
                    return Ok(if &*x.c == "None" { -1 } else { 1 });
                }
                if &*x.c == "Some" { self.cmp(&x.a[0], &y.a[0], et)? } else { 0 }
            }
            Type::Named { h, .. } if h == "Bytes" => {
                let (Value::Bytes(x), Value::Bytes(y)) = (a, b) else { return fail("runtime", "expected bytes") };
                self.pay(x.len().min(y.len()) / 4)?;
                ord(x.cmp(y))
            }
            Type::Named { h, args } => {
                let sh = match self.way(t, h, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => return Ok(order_of(&self.seen.rt.call_method(&d, "compare", vec![a.clone(), b.clone()])?)),
                };
                if let Some(rec) = &sh.fields.record {
                    for (n, x) in rec {
                        let c = self.cmp(a.field(n).unwrap_or(&Value::Unit), b.field(n).unwrap_or(&Value::Unit), x)?;
                        if c != 0 {
                            return Ok(c);
                        }
                    }
                    return Ok(0);
                }
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return fail("runtime", "expected variants") };
                let vs = sh.fields.variants.as_deref().unwrap_or_default();
                let ix = vs.iter().position(|(n, _)| *n == *x.c);
                let iy = vs.iter().position(|(n, _)| *n == *y.c);
                if ix != iy {
                    return Ok(ord(ix.cmp(&iy)));
                }
                let Some(ix) = ix else { return Ok(0) };
                for (i, et) in vs[ix].1.iter().enumerate() {
                    let c = self.cmp(&x.a[i], &y.a[i], et)?;
                    if c != 0 {
                        return Ok(c);
                    }
                }
                0
            }
            other => return fail("runtime", format!("cannot compare values of type {}", type_tag(other))),
        })
    }

    fn hash(&self, v: &Value, t: &Type) -> R<i32> {
        level(t, || self.hash_at(v, t))
    }

    fn hash_at(&self, v: &Value, t: &Type) -> R<i32> {
        self.pay(32)?;
        let leaf = |tag: &str| -> R<i32> {
            let s = js_string(v);
            self.pay(s.len().saturating_mul(2))?;
            Ok(fnv(&format!("{tag}:{s}")))
        };
        Ok(match t {
            Type::Param { i } => match self.inner(*i, "hash") {
                Some((s, t)) => s.hash(v, t)?,
                None => self.slot(*i, "hash", vec![v.clone()])?.as_int().unwrap_or(0) as i32,
            },
            Type::Int => leaf("Int")?,
            Type::Text => leaf("Text")?,
            Type::Bool => leaf("Bool")?,
            Type::Unit => 1,
            Type::Json => {
                self.pay(written(v).saturating_mul(2))?;
                fnv(&format!("Json:{}", json_text(v)))
            }
            Type::List { a } => {
                let mut h = fnv("List");
                for x in v.as_list().unwrap_or_default() {
                    h = mix(h, self.hash(x, a)?);
                }
                h
            }
            Type::Option { a } => match v {
                Value::Ctor(c) if &*c.c == "Some" => mix(fnv("Some"), self.hash(&c.a[0], a)?),
                _ => fnv("None"),
            },
            Type::Named { h, .. } if h == "Bytes" => {
                let Value::Bytes(b) = v else { return fail("runtime", "expected bytes") };
                self.pay(b.len().saturating_mul(4))?;
                fnv(&format!("Bytes:{}", hex::encode(&**b)))
            }
            Type::Named { h: th, args } => {
                let sh = match self.way(t, th, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => return Ok(self.seen.rt.call_method(&d, "hash", vec![v.clone()])?.as_int().unwrap_or(0) as i32),
                };
                if let Some(rec) = &sh.fields.record {
                    let mut h = fnv(&sh.td.name);
                    for (n, x) in rec {
                        h = mix(mix(h, fnv(n)), self.hash(v.field(n).unwrap_or(&Value::Unit), x)?);
                    }
                    return Ok(h);
                }
                let Value::Ctor(c) = v else { return fail("runtime", "expected a variant") };
                let ts = sh.variant(&c.c)?;
                let mut h = fnv(&c.c);
                for (i, x) in ts.iter().enumerate() {
                    h = mix(h, self.hash(&c.a[i], x)?);
                }
                h
            }
            other => return fail("runtime", format!("cannot hash values of type {}", type_tag(other))),
        })
    }

    /// Feed `h` what makes `v` differ from other values of type `t`: values that `same` finds
    /// equal always feed it the same. What it can't tell apart this way (secrets, HTML, a
    /// hand-written Eq) feeds nothing, so those values need comparing.
    fn key(&self, v: &Value, t: &Type, h: &mut impl Hasher) -> R<()> {
        level(t, || self.key_at(v, t, h))
    }

    fn key_at(&self, v: &Value, t: &Type, h: &mut impl Hasher) -> R<()> {
        self.pay(2 * PAIR)?;
        match t {
            Type::Param { i } => {
                if let Some((s, t)) = self.inner(*i, "eq") {
                    s.key(v, t, h)?;
                }
            }
            Type::List { a } => {
                let xs = v.as_list().unwrap_or_default();
                xs.len().hash(h);
                for x in xs {
                    self.key(x, a, h)?;
                }
            }
            Type::Option { a } => {
                if let Value::Ctor(c) = v {
                    c.c.hash(h);
                    if &*c.c == "Some" {
                        self.key(&c.a[0], a, h)?;
                    }
                }
            }
            Type::Named { h: th, args } => {
                if th == "Html" || th == "Attribute" || th == "Secret" {
                    return Ok(());
                }
                if let Value::Bytes(b) = v {
                    self.pay(b.len())?;
                    b.hash(h);
                    return Ok(());
                }
                let Way::Shape(sh) = self.way(t, th, args)? else { return Ok(()) };
                if let Some(rec) = &sh.fields.record {
                    for (n, x) in rec {
                        self.key(v.field(n).unwrap_or(&Value::Unit), x, h)?;
                    }
                } else if let Value::Ctor(c) = v {
                    c.c.hash(h);
                    for (i, x) in sh.variant(&c.c)?.iter().enumerate() {
                        self.key(&c.a[i], x, h)?;
                    }
                }
            }
            Type::Json => {
                self.pay(written(v))?;
                json_text(v).hash(h);
            }
            _ => match v {
                Value::Int(n) => n.hash(h),
                Value::Bool(b) => b.hash(h),
                Value::Text(s) => {
                    self.pay(s.len())?;
                    s.as_str().hash(h);
                }
                _ => {}
            },
        }
        Ok(())
    }

    /// Whether two values are equal: like `cmp`, but through the slots' own `eq`.
    fn same(&self, a: &Value, b: &Value, t: &Type) -> R<bool> {
        level(t, || self.same_at(a, b, t))
    }

    fn same_at(&self, a: &Value, b: &Value, t: &Type) -> R<bool> {
        self.pay(PAIR)?;
        Ok(match t {
            Type::Param { i } => match self.inner(*i, "eq") {
                Some((s, t)) => s.same(a, b, t)?,
                None => self.slot(*i, "eq", vec![a.clone(), b.clone()])?.truthy(),
            },
            Type::List { a: et } => {
                let xs = a.as_list().unwrap_or_default();
                let ys = b.as_list().unwrap_or_default();
                if xs.len() != ys.len() {
                    return Ok(false);
                }
                for (x, y) in xs.iter().zip(ys) {
                    if !self.same(x, y, et)? {
                        return Ok(false);
                    }
                }
                true
            }
            Type::Option { a: et } => {
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return Ok(false) };
                x.c == y.c && (&*x.c != "Some" || self.same(&x.a[0], &y.a[0], et)?)
            }
            Type::Named { h, args } => {
                if h == "Html" || h == "Attribute" || h == "Bytes" {
                    return self.seen.rt.equal(a, b);
                }
                if h == "Secret" {
                    let (Value::Secret(x), Value::Secret(y)) = (a, b) else { return Ok(false) };
                    if let (Value::Text(p), Value::Text(q)) = (&**x, &**y) {
                        self.pay(p.len().max(q.len()))?;
                        return Ok(constant_time_eq(p, q));
                    }
                    return self.same(x, y, args.as_ref().and_then(|a| a.first()).unwrap_or(&Type::Unit));
                }
                let sh = match self.way(t, h, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => return Ok(self.seen.rt.call_method(&d, "eq", vec![a.clone(), b.clone()])?.truthy()),
                };
                if let Some(rec) = &sh.fields.record {
                    for (n, x) in rec {
                        if !self.same(a.field(n).unwrap_or(&Value::Unit), b.field(n).unwrap_or(&Value::Unit), x)? {
                            return Ok(false);
                        }
                    }
                    return Ok(true);
                }
                // A table, a field path, an asset or a recipe: the same one or not.
                if sh.td.variants.is_none() {
                    return self.seen.rt.equal(a, b);
                }
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return Ok(false) };
                if x.c != y.c {
                    return Ok(false);
                }
                for (i, et) in sh.variant(&x.c)?.iter().enumerate() {
                    if !self.same(&x.a[i], &y.a[i], et)? {
                        return Ok(false);
                    }
                }
                true
            }
            Type::Request | Type::Response => self.seen.rt.equal(a, b)?,
            Type::Json => match (a, b) {
                (Value::Json(_), Value::Json(_)) => self.seen.rt.equal(a, b)?,
                _ => json_text(a) == json_text(b),
            },
            _ => match (a, b) {
                (Value::Unit, Value::Unit) => true,
                (Value::Bool(x), Value::Bool(y)) => x == y,
                (Value::Int(x), Value::Int(y)) => x == y,
                (Value::Text(x), Value::Text(y)) => {
                    if x.len() == y.len() {
                        self.pay(x.len() / 4)?;
                    }
                    x == y
                }
                _ => false,
            },
        })
    }

    // Render and AttributeValue: only leaf types, lists and options (the checker made sure).
    fn render(&self, v: &Value, t: &Type) -> R<Value> {
        level(t, || self.render_at(v, t))
    }

    fn render_at(&self, v: &Value, t: &Type) -> R<Value> {
        self.pay(32)?;
        Ok(match t {
            Type::Param { i } => match self.inner(*i, "render") {
                Some((s, t)) => s.render(v, t)?,
                None => self.slot(*i, "render", vec![v.clone()])?.field("n").cloned().unwrap_or_default(),
            },
            Type::Text => v.clone(),
            Type::Int => Value::text(js_string(v)),
            Type::List { a } => {
                let mut out = Vec::new();
                for x in v.as_list().unwrap_or_default() {
                    out.push(self.render(x, a)?);
                }
                Value::list(out)
            }
            Type::Option { a } => match v {
                Value::Ctor(c) if &*c.c == "Some" => self.render(&c.a[0], a)?,
                _ => Value::list(vec![]),
            },
            Type::Named { h, .. } if h == "Html" => v.field("n").cloned().unwrap_or_default(),
            other => return fail("runtime", format!("cannot render a value of type {}", type_tag(other))),
        })
    }

    /// ToText: a `${value}` in text. Text as it is, Int as written, Bool as true or false.
    fn text_of(&self, v: &Value, t: &Type) -> R<Value> {
        Ok(match t {
            Type::Param { i } => self.slot(*i, "toText", vec![v.clone()])?,
            Type::Text => v.clone(),
            Type::Int => Value::text(js_string(v)),
            Type::Bool => Value::text(if v.truthy() { "true" } else { "false" }),
            other => return fail("runtime", format!("cannot put a value of type {} in text", type_tag(other))),
        })
    }

    /// Respond: an `Option` of what an impl answers is answered through that, and as `None` always is.
    fn respond(&self, v: &Value, t: &Type) -> R<Value> {
        match (t, v) {
            (Type::Param { i }, _) => self.slot(*i, "respond", vec![v.clone()]),
            (Type::Option { a }, Value::Ctor(c)) => c.a.first().map_or_else(crate::http::not_found, |x| self.respond(x, a)),
            _ => fail("runtime", format!("cannot answer with a value of type {}", type_tag(t))),
        }
    }

    fn attr_value(&self, v: &Value, t: &Type) -> R<Option<String>> {
        Ok(match t {
            Type::Param { i } => match self.slot(*i, "attributeValue", vec![v.clone()])? {
                Value::Ctor(c) if &*c.c == "Some" => Some(c.a[0].as_str().unwrap_or_default().to_string()),
                _ => None,
            },
            Type::Text => Some(v.as_str().unwrap_or_default().to_string()),
            Type::Int => Some(js_string(v)),
            Type::Bool => v.truthy().then(String::new),
            Type::Option { a } => match v {
                Value::Ctor(c) if &*c.c == "Some" => self.attr_value(&c.a[0], a)?,
                _ => None,
            },
            // An asset is its URL: `<img src={logo}>`.
            Type::Named { h, .. } if h == "Asset" => match v {
                Value::Asset(a) => Some(a.url()),
                _ => return fail("runtime", "expected an asset"),
            },
            // A recipe for an asset is its URL too: made ahead (or on first ask), served by key.
            Type::Named { h, args } if h == "Derived" && matches!(args.as_deref(), Some([Type::Named { h, .. }]) if h == "Asset") => match v {
                Value::Derived(d) => {
                    self.seen.rt.link(d);
                    Some(format!("/_shadow/d/{}", d.hex()))
                }
                _ => return fail("runtime", "expected a recipe"),
            },
            other => return fail("runtime", format!("cannot use a value of type {} as an attribute", type_tag(other))),
        })
    }

    /// Encode from a type's structure: the JSON that `http::wire` writes for `v`, but with each
    /// value inside whose type has an impl of its own written through that.
    fn encode(&self, v: &Value, t: &Type, depth: usize) -> R<serde_json::Value> {
        level(t, || self.encode_at(v, t, depth))
    }

    fn encode_at(&self, v: &Value, t: &Type, depth: usize) -> R<serde_json::Value> {
        use serde_json::Value as J;
        self.pay(PAIR)?;
        crate::http::wire_depth(depth)?;
        // What an impl gave, as part of this.
        let given = |j: Value| {
            self.seen.take(&j)?;
            crate::http::wire(&j, depth)
        };
        Ok(match (t, v) {
            (Type::Param { i }, _) => match self.inner(*i, "encode") {
                Some((s, t)) => s.encode(v, t, depth)?,
                None => given(self.slot(*i, "encode", vec![v.clone()])?)?,
            },
            (Type::List { a }, Value::List(xs)) => J::Array(xs.iter().map(|x| self.encode(x, a, depth + 1)).collect::<R<_>>()?),
            (Type::Option { a }, Value::Ctor(c)) if &*c.c == "Some" => self.encode(&c.a[0], a, depth + 1)?,
            (Type::Named { .. }, Value::Ctor(c)) if let Some(a) = patched(t) => match c.a.first() {
                Some(x) => self.encode(x, a, depth + 1)?,
                None => J::Null,
            },
            // Markup and bytes are written as they are, and so is anything without parts.
            (Type::Named { h, args }, _) if h != "Html" && h != "Bytes" => {
                let sh = match self.way(t, h, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => return given(self.seen.rt.call_method(&d, "encode", vec![v.clone()])?),
                };
                match (v, &sh.fields.record) {
                    (Value::Rec(f), Some(rec)) => {
                        let mut m = serde_json::Map::new();
                        for (n, x) in f.iter() {
                            let Some((_, t)) = rec.iter().find(|(r, _)| r == n) else { return fail("runtime", format!("no field {n}")) };
                            // A change that isn't there is a field that isn't there.
                            if patched(t).is_none() || !x.is_ctor("Keep") {
                                m.insert(n.clone(), self.encode(x, t, depth + 1)?);
                            }
                        }
                        J::Object(m)
                    }
                    (Value::Ctor(c), _) => {
                        let ts = sh.variant(&c.c)?;
                        crate::http::variant_json(&c.c, c.a.iter().zip(ts).map(|(x, t)| self.encode(x, t, depth + 1)).collect::<R<_>>()?)
                    }
                    _ => crate::http::wire(v, depth)?,
                }
            }
            _ => crate::http::wire(v, depth)?,
        })
    }

    /// A submitted form read into a record of type t; see typecheck form_dict. `fields` has the
    /// text that was sent under each name, null for what is no text, or a list of these if there
    /// were several.
    /// A field that it leaves out is its default. One that is empty is too, unless its type has a
    /// value for that, as a text does, and an `Option` is `None` then. One without a default must
    /// be there.
    fn read_form(&self, fields: &serde_json::Value, t: &Type) -> R<Value> {
        use serde_json::Value as J;
        let (Type::Named { h, args }, J::Object(got)) = (t, fields) else {
            return Ok(read(Value::Unit, vec!["the form sent no fields".into()]));
        };
        let sh = self.seen.shape(t, h, args)?;
        let (mut f, mut wrong) = (Fields::new(), vec![]);
        for (n, ty) in sh.fields.record.iter().flatten() {
            let all = match got.get(n) {
                Some(J::Array(all)) => &all[..],
                one => one.map_or(&[][..], std::slice::from_ref),
            };
            let all: Vec<Option<&str>> = all.iter().filter(|j| j.is_string() || j.is_null()).map(J::as_str).collect();
            self.pay(all.iter().map(|sent| sent.map_or(0, str::len)).fold(STEP.saturating_mul(all.len().max(1)), usize::saturating_add))?;
            let sent = all.first().copied().flatten();
            let v = match (ty, sent) {
                (Type::List { a }, _) => Ok(self.every(n, &all, a, &mut wrong)?),
                _ if all.len() > 1 => Err(format!("{n} takes 1 value, found {}", all.len())),
                _ if all.first() == Some(&None) => Err(not_text(n)),
                // Browsers leave out a box that isn't checked, whatever it was at first.
                (Type::Bool, None) => Ok(Value::Bool(false)),
                (Type::Option { a }, Some(sent)) if !js_trim(sent).is_empty() => self.field(n, sent, a)?.map(Value::some),
                (Type::Option { .. }, Some(_)) => Ok(Value::none()),
                (_, Some(sent)) if matches!(ty, Type::Text | Type::Bool) || !js_trim(sent).is_empty() => self.field(n, sent, ty)?,
                _ => match (sent.map(|sent| self.field(n, sent, ty)).transpose()?, sh.default_of(n)) {
                    (Some(Ok(v)), _) | (_, Some(v)) => Ok(v),
                    _ if matches!(ty, Type::Option { .. }) => Ok(Value::none()),
                    _ => Err(format!("{n} is required")),
                },
            };
            match v {
                Ok(v) => drop(f.insert(n.as_str().into(), v)),
                Err(m) => wrong.push(m),
            }
        }
        Ok(read(Value::rec(f), wrong))
    }

    /// All that was sent for the field `n` of a form, which is a list of `t`. What is empty counts
    /// as left out, unless `t` has a value for that. What is wrong goes to `wrong`, and the list is
    /// of no use then.
    fn every(&self, n: &str, sent: &[Option<&str>], t: &Type, wrong: &mut Vec<String>) -> R<Value> {
        let before = wrong.len();
        let mut out = Vec::with_capacity(sent.len());
        for (i, one) in sent.iter().enumerate() {
            let at = format!("{n}[{i}]");
            let read = match one {
                Some(one) => self.field(&at, one, t)?,
                None => Err(not_text(&at)),
            };
            match read {
                Ok(v) => out.push(v),
                Err(_) if one.is_some_and(|one| js_trim(one).is_empty()) => {}
                Err(m) => wrong.push(m),
            }
            if wrong.len() - before > WRONG {
                break;
            }
        }
        Ok(Value::list(out))
    }

    /// What was sent for the field `n` of a form, as a value of type `t`.
    fn field(&self, n: &str, sent: &str, t: &Type) -> R<Result<Value, String>> {
        Ok(match t {
            Type::Text => Ok(Value::text(sent)),
            Type::Int => parse_int(js_trim(sent)).map(Value::Int).ok_or_else(|| format!("{n} must be a whole number")),
            Type::Bool => yes_or_no(sent).map(Value::Bool).ok_or_else(|| format!("{n} must be true or false")),
            Type::Named { h, args } => {
                // As JSON would have it: as this text, without spaces that were typed around it, as
                // the number that it is, or as yes or no. The first that the type takes is meant.
                let trimmed = js_trim(sent);
                let mut ways = vec![serde_json::Value::from(sent)];
                ways.extend((trimmed != sent).then(|| trimmed.into()));
                ways.extend(parse_int(trimmed).map(serde_json::Value::from));
                ways.extend(yes_or_no(sent).map(serde_json::Value::from));
                // If it takes none, the error is what it says of the first, so that comes first
                // which a type around a number or a `Bool` is about.
                let shape = self.seen.shape(t, h, args)?;
                let held: Vec<&Type> = shape.fields.all().collect();
                ways.sort_by_key(|j| match held[..] {
                    [Type::Int] => !j.is_number(),
                    [Type::Bool] => !j.is_boolean(),
                    _ => false,
                });
                let decode = S { trait_: "Decode", ..*self };
                let mut said = None;
                for j in &ways {
                    match decode.fits(j, t, At::Top, &mut vec![])? {
                        Ok(v) => return Ok(Ok(v)),
                        Err(m) => said = said.or(Some(format!("{n}: {m}"))),
                    }
                }
                Err(said.unwrap_or_default())
            }
            _ => Err(format!("{n} cannot come from a form")),
        })
    }
}

/// What a box, a choice or another program sends for a `Bool`. None if that is neither yes nor no.
fn yes_or_no(sent: &str) -> Option<bool> {
    let is = |words: [&str; 4]| words.iter().any(|w| js_trim(sent).eq_ignore_ascii_case(w));
    if is(["true", "on", "yes", "1"]) { Some(true) } else { is(["false", "off", "no", "0"]).then_some(false) }
}

/// What a JSON value is, for "expected Int, found ..." (a short excerpt of scalars).
fn found(j: &serde_json::Value) -> String {
    use serde_json::Value as J;
    match j {
        J::Null => "null".into(),
        J::Array(_) => "a list".into(),
        J::Object(_) => "an object".into(),
        J::String(_) | J::Number(_) | J::Bool(_) => {
            let s = stringify(j);
            if shadow_core::text::count(&s) > 40 { format!("{}...", shadow_core::text::substring(&s, 0, 40)) } else { s }
        }
    }
}

/// Of what doesn't fit in one piece of JSON or one form, so much is said.
const WRONG: usize = 20;

/// What was read as `Ok`, or an `Err` with all that is wrong in one message.
fn read(v: Value, mut wrong: Vec<String>) -> Value {
    if wrong.is_empty() {
        return Value::ctor("Ok", vec![v]);
    }
    if wrong.len() > WRONG {
        wrong.truncate(WRONG);
        wrong.push("and more".into());
    }
    Value::ctor("Err", vec![Value::text(wrong.join("; "))])
}

/// Where in the JSON a walk is: written out (`owner.scopes[1]`) only when something is wrong there.
#[derive(Clone, Copy)]
enum At<'p> {
    Top,
    Field(&'p At<'p>, &'p str),
    Item(&'p At<'p>, usize),
}

impl At<'_> {
    fn path(&self) -> String {
        match self {
            At::Top => String::new(),
            At::Field(At::Top, n) => n.to_string(),
            At::Field(p, n) => format!("{}.{n}", p.path()),
            At::Item(p, i) => format!("{}[{i}]", p.path()),
        }
    }

    /// `path: message`, or the message alone at the top.
    fn says(&self, msg: &str) -> String {
        match self {
            At::Top => msg.to_string(),
            _ => format!("{}: {msg}", self.path()),
        }
    }
}

impl S<'_> {
    /// Decode from a type's structure: JSON read into a value of type t, or an `Err` that names
    /// each place that is wrong (`scopes[1]: expected Text, found 7; title: missing (expected Text)`).
    /// The inverse of `Json.from`: records are objects (extra fields ignored, Option fields
    /// may be missing or null, and those with a default missing), variants are `"Name"` or
    /// `{"tag": "Name", "values": [...]}`.
    fn decode(&self, j: &serde_json::Value, t: &Type) -> R<Value> {
        let mut wrong = vec![];
        let v = self.part(j, t, At::Top, &mut wrong)?;
        Ok(read(v, wrong))
    }

    /// The part of it at `at`. What is wrong in there goes to `wrong`, and the value is of no use then.
    fn part(&self, j: &serde_json::Value, t: &Type, at: At, wrong: &mut Vec<String>) -> R<Value> {
        Ok(self.fits(j, t, at, wrong)?.unwrap_or_else(|m| {
            wrong.push(at.says(&m));
            Value::Unit
        }))
    }

    /// The items of a list or the values of a variant, each read into its own type.
    fn parts<'t>(&self, js: &[serde_json::Value], t: impl Fn(usize) -> &'t Type, at: At, wrong: &mut Vec<String>) -> R<Vec<Value>> {
        let before = wrong.len();
        let mut out = Vec::with_capacity(js.len());
        for (i, j) in js.iter().enumerate() {
            out.push(self.part(j, t(i), At::Item(&at, i), wrong)?);
            if wrong.len() - before > WRONG {
                break;
            }
        }
        Ok(out)
    }

    /// What didn't fit. A text is written out and counted for that, however little of it is shown.
    fn found(&self, j: &serde_json::Value) -> R<String> {
        if let serde_json::Value::String(t) = j {
            self.pay(chars(t).saturating_add(t.len().saturating_mul(2)))?;
        }
        Ok(found(j))
    }

    /// The same as `part`, but that `j` itself doesn't fit is the `Err`.
    fn fits(&self, j: &serde_json::Value, t: &Type, at: At, wrong: &mut Vec<String>) -> R<Result<Value, String>> {
        use serde_json::Value as J;
        self.pay(STEP)?;
        let expected = |what: &str| Ok(Err(format!("expected {what}, found {}", self.found(j)?)));
        Ok(Ok(match t {
            // Its messages name the place from here.
            Type::Param { i } => {
                return Ok(answered(match self.inner(*i, "decode") {
                    Some((s, t)) => s.decode(j, t)?,
                    None => self.slot(*i, "decode", vec![Value::json(j.clone())])?,
                }));
            }
            Type::Int => match j {
                J::Number(n) => match json_int(n) {
                    Some(x) => Value::Int(x),
                    None if n.as_f64().is_some_and(|f| f.fract() == 0.0) => return Ok(Err("expected Int, found a number too big for Int".into())),
                    None => return expected("Int (a whole number)"),
                },
                _ => return expected("Int"),
            },
            Type::Text => match j {
                J::String(s) => {
                    self.pay(s.len())?;
                    Value::text(s)
                }
                _ => return expected("Text"),
            },
            Type::Bool => match j {
                J::Bool(b) => Value::Bool(*b),
                _ => return expected("Bool"),
            },
            Type::Unit => match j {
                J::Null => Value::Unit,
                _ => return expected("null"),
            },
            Type::Json => {
                let v = Value::json(j.clone());
                self.pay(written(&v).saturating_mul(4))?;
                v
            }
            Type::Option { a } => match j {
                J::Null => Value::none(),
                _ => return Ok(self.fits(j, a, at, wrong)?.map(Value::some)),
            },
            Type::List { a } => {
                let J::Array(xs) = j else { return expected("a list") };
                Value::list(self.parts(xs, |_| a, at, wrong)?)
            }
            Type::Named { h, .. } if h == "Bytes" => {
                let J::String(s) = j else { return expected("base64 text") };
                self.pay(s.len().saturating_mul(8))?;
                match crate::bytes::call("Bytes.fromBase64", &[Value::text(s)]) {
                    Some(Ok(Value::Ctor(c))) if &*c.c == "Some" => c.a[0].clone(),
                    Some(Err(e)) => return Err(e),
                    _ => return expected("base64 text"),
                }
            }
            _ if let Some(a) = patched(t) => return Ok(self.fits(j, a, at, wrong)?.map(|v| Value::ctor("Set", vec![v]))),
            Type::Named { h, args } => {
                let sh = match self.way(t, h, args)? {
                    Way::Shape(sh) => sh,
                    Way::Impl(d) => return Ok(answered(self.seen.rt.call_method(&d, "decode", vec![Value::json(j.clone())])?)),
                };
                if let Some(rec) = &sh.fields.record {
                    let J::Object(o) = j else { return expected(&format!("an object ({})", plain_name(&sh.td.name))) };
                    let before = wrong.len();
                    let mut f = Fields::with_capacity(rec.len());
                    for (n, x) in rec {
                        let p = At::Field(&at, n);
                        let v = match o.get(n) {
                            None if let Some(default) = sh.default_of(n) => default,
                            None if matches!(x, Type::Option { .. }) => Value::none(),
                            None if patched(x).is_some() => Value::ctor("Keep", vec![]),
                            None => {
                                wrong.push(p.says(&format!("missing (expected {})", type_word(x))));
                                Value::Unit
                            }
                            Some(fj) => self.part(fj, x, p, wrong)?,
                        };
                        f.insert(n.as_str().into(), v);
                        if wrong.len() - before > WRONG {
                            break;
                        }
                    }
                    Value::rec(f)
                } else {
                    let vs = sh.fields.variants.as_deref().unwrap_or_default();
                    let names = || {
                        vs.iter().map(|(n, ts)| if ts.is_empty() { quote(n) } else { format!("{{\"tag\": {}, ...}}", quote(n)) }).collect::<Vec<_>>().join(", ")
                    };
                    let (tag, values) = match j {
                        J::String(s) => (s.as_str(), None),
                        J::Object(o) => match o.get("tag") {
                            Some(J::String(s)) => (s.as_str(), o.get("values")),
                            _ => return expected(&format!("one of {}", names())),
                        },
                        _ => return expected(&format!("one of {}", names())),
                    };
                    let Some((c, ts)) = vs.iter().find(|(n, _)| n == tag) else { return expected(&format!("one of {}", names())) };
                    let empty = vec![];
                    let inside = At::Field(&at, "values");
                    let xs = match values {
                        None | Some(J::Null) => &empty,
                        Some(J::Array(xs)) => xs,
                        Some(other) => {
                            wrong.push(inside.says(&format!("expected a list, found {}", self.found(other)?)));
                            return Ok(Ok(Value::Unit));
                        }
                    };
                    if xs.len() != ts.len() {
                        return Ok(Err(format!("{c} takes {}, found {}", counted(ts.len(), "value"), xs.len())));
                    }
                    Value::ctor(c, self.parts(xs, |i| &ts[i], inside, wrong)?)
                }
            }
            other => return fail("runtime", format!("cannot decode a value of type {}", type_tag(other))),
        }))
    }
}

/// What a `Patch<a>` may set, the language's own type for a field a request may leave out.
fn patched(t: &Type) -> Option<&Type> {
    match t {
        Type::Named { h, args: Some(args) } if h == "Patch" => args.first(),
        _ => None,
    }
}

/// What a type's own `decode` answered.
fn answered(r: Value) -> Result<Value, String> {
    match r {
        Value::Ctor(c) if &*c.c == "Ok" => Ok(c.a.first().cloned().unwrap_or_default()),
        Value::Ctor(c) => Err(c.a.first().and_then(|m| m.as_str()).unwrap_or("not valid").into()),
        _ => Err("not valid".into()),
    }
}

/// A type as a decoding message names it.
fn type_word(t: &Type) -> String {
    match t {
        Type::Int => "Int".into(),
        Type::Text => "Text".into(),
        Type::Bool => "Bool".into(),
        Type::List { .. } => "a list".into(),
        Type::Json => "any JSON".into(),
        Type::Unit => "null".into(),
        _ => "a value".into(),
    }
}

/// Comparing by the structure of a type, for a builtin that does it many times (ordered.rs):
/// what calling the dictionary's method each time would answer, without the calls.
#[derive(Clone, Copy)]
pub(crate) struct Compare<'a> {
    s: S<'a>,
    t: &'a Type,
}

impl<'a> Compare<'a> {
    /// By this method of a dictionary (`compare` of an Order, `eq` of an Eq), if it is a derived one.
    pub(crate) fn by(seen: &'a Visits<'a>, method: &'a Value) -> Option<Compare<'a>> {
        match method {
            Value::Sd(f) if matches!((f.trait_.as_str(), f.m.as_str()), ("Order", "compare") | ("Eq", "eq")) => Some(Compare { s: S::of(seen, f), t: &f.ty }),
            _ => None,
        }
    }

    /// Less than 0, 0 or more, as `a` comes before, with or after `b`.
    pub(crate) fn order(&self, a: &Value, b: &Value) -> R<i32> {
        self.s.cmp(a, b, self.t)
    }

    pub(crate) fn same(&self, a: &Value, b: &Value) -> R<bool> {
        self.s.same(a, b, self.t)
    }

    /// A hash that is the same for values that are the `same`.
    pub(crate) fn key(&self, v: &Value) -> R<u64> {
        // The same on every machine, so that a run takes the same steps on each. A program that
        // made many values collide would only pay for comparing them.
        let mut h = std::hash::DefaultHasher::new();
        self.s.key(v, self.t, &mut h)?;
        Ok(h.finish())
    }
}

/// What a `compare` answered: -1, 0 or 1.
pub(crate) fn order_of(v: &Value) -> i32 {
    if v.is_ctor("Less") {
        -1
    } else if v.is_ctor("Greater") {
        1
    } else {
        0
    }
}

pub(crate) fn run(rt: &Runtime, f: &Structural, args: &[Value]) -> R<Value> {
    let seen = Visits::new(rt);
    let s = S::of(&seen, f);
    let t = &f.ty;
    let a0 = args.first().unwrap_or(&Value::Unit);
    let a1 = args.get(1).unwrap_or(&Value::Unit);
    let json = || match a0 {
        Value::Json(j) => &**j,
        _ => &serde_json::Value::Null,
    };
    match (f.trait_.as_str(), f.m.as_str()) {
        ("Encode", "encode") => {
            encodable(a0, WHOLE)?;
            Ok(Value::json(s.encode(a0, t, 0)?))
        }
        ("Decode", "decode") => s.decode(json(), t),
        ("Form", "fromForm") => s.read_form(json(), t),
        ("Render", "render") => Ok(html(s.render(a0, t)?)),
        ("ToText", "toText") => s.text_of(a0, t),
        ("Respond", "respond") => s.respond(a0, t),
        ("AttributeValue", "attributeValue") => Ok(Value::opt(s.attr_value(a0, t)?.map(Value::text))),
        ("Show", "show") => {
            let mut out = String::new();
            s.show(a0, t, &mut out)?;
            sized(Value::text(out))
        }
        ("Eq", "eq") => Ok(Value::Bool(s.same(a0, a1, t)?)),
        ("Order", "compare") => Ok(Value::ctor(
            match s.cmp(a0, a1, t)? {
                ..0 => "Less",
                0 => "Equal",
                1.. => "Greater",
            },
            vec![],
        )),
        ("Hash", "hash") => Ok(Value::Int(s.hash(a0, t)? as i64)),
        ("Attributes", "attached") => Ok(f.with.params.first().cloned().unwrap_or_default()),
        _ => fail("runtime", format!("no structural {}.{}", f.trait_, f.m)),
    }
}

fn ord(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

/// The text two Json values share when they are equal: their canonical text.
fn json_text(v: &Value) -> String {
    match v {
        Value::Json(j) => shadow_core::canonical(j),
        _ => String::new(),
    }
}

/// `String(v)` for a number, text or boolean.
pub(crate) fn js_string(v: &Value) -> String {
    match v {
        Value::Int(n) => n.to_string(),
        Value::Bool(b) => b.to_string(),
        Value::Text(s) => s.to_string(),
        Value::Unit => "null".into(),
        _ => "[object Object]".into(),
    }
}

/// Compare two texts without an early exit, so timing does not reveal how much of a secret matched.
pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let n = x.len().max(y.len()).max(1);
    let mut diff = 0u8;
    for i in 0..n {
        diff |= x.get(i).copied().unwrap_or(0) ^ y.get(i).copied().unwrap_or(0);
    }
    diff == 0 && x.len() == y.len()
}

/// 32-bit FNV-1a over UTF-16 units, so structural hashes are the same on every machine.
pub fn fnv(s: &str) -> i32 {
    let mut h: u32 = 0x811c9dc5;
    for u in s.encode_utf16() {
        h ^= u as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h as i32
}

pub fn mix(h: i32, x: i32) -> i32 {
    h.wrapping_mul(31).wrapping_add(x)
}
