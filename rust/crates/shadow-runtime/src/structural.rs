//! Structural (derived) Show, Eq, Order, Hash, Render, AttributeValue and Form
//! dictionaries: they walk a value by its type.

use crate::eval::{FieldTypes, MAX_TEXT, R, Runtime, deeper, fail, field_types, sized, type_tag};
use crate::html::html;
use crate::value::*;
use shadow_core::ast::Type;
use shadow_core::hash::utf16_cmp;
use std::cmp::Ordering;

struct S<'a> {
    rt: &'a Runtime,
    dicts: &'a [Value],
}

impl S<'_> {
    fn slot(&self, i: u32, m: &str, xs: Vec<Value>) -> R<Value> {
        let d = self.dicts.get(i as usize).cloned().unwrap_or_default();
        self.rt.call_method(&d, m, xs)
    }

    fn fields(&self, h: &str, args: &Option<Vec<Type>>) -> R<(std::sync::Arc<shadow_core::ast::TypeDef>, FieldTypes)> {
        let td = self.rt.type_def_of(h)?;
        let ft = field_types(&td, h, args.as_deref().unwrap_or(&[]));
        Ok((td, ft))
    }

    // A derived method walks a value as deep as it nests, so each level goes through `deeper`.

    /// Write `v` onto `out`, which holds the whole text: each level appends its own part, so the
    /// time is linear in the result.
    fn show(&self, v: &Value, t: &Type, out: &mut String) -> R<()> {
        deeper(|| self.show_at(v, t, out))
    }

    fn show_at(&self, v: &Value, t: &Type, out: &mut String) -> R<()> {
        // Past this no result is a Text of at most MAX_TEXT units.
        if out.len() > 3 * MAX_TEXT {
            return fail("limit", format!("a Text grew past {MAX_TEXT} characters"));
        }
        match t {
            Type::Param { i } => out.push_str(self.slot(*i, "show", vec![v.clone()])?.as_str().unwrap_or_default()),
            Type::Text => out.push_str(&quote(v.as_str().unwrap_or_default())),
            Type::Unit => out.push_str("()"),
            Type::Json => {
                if let Value::Json(j) = v {
                    out.push_str(&stringify(j));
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
            Type::Named { h, args } => {
                let (td, ft) = self.fields(h, args)?;
                if let Some(rec) = &ft.record {
                    out.push_str(&td.name);
                    out.push_str(" { ");
                    for (i, (n, x)) in rec.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        out.push_str(n);
                        out.push_str(": ");
                        // A labelled field never reaches text through a derived Show.
                        if td.labels.as_ref().is_some_and(|l| l.contains_key(n)) {
                            out.push_str("<masked>");
                        } else {
                            self.show(v.field(n).unwrap_or(&Value::Unit), x, out)?;
                        }
                    }
                    out.push_str(" }");
                    return Ok(());
                }
                let Value::Ctor(c) = v else { return fail("runtime", "expected a variant") };
                let ts = variant_types(&ft, &c.c)?;
                out.push_str(&c.c);
                if !ts.is_empty() {
                    out.push('(');
                    for (i, x) in ts.iter().enumerate() {
                        if i > 0 {
                            out.push_str(", ");
                        }
                        self.show(&c.a[i], x, out)?;
                    }
                    out.push(')');
                }
            }
            _ => out.push_str(&js_string(v)),
        }
        Ok(())
    }

    fn cmp(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        deeper(|| self.cmp_at(a, b, t))
    }

    fn cmp_at(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        Ok(match t {
            Type::Param { i } => {
                let o = self.slot(*i, "compare", vec![a.clone(), b.clone()])?;
                if o.is_ctor("Less") {
                    -1
                } else if o.is_ctor("Greater") {
                    1
                } else {
                    0
                }
            }
            Type::Int => ord(a.as_int().cmp(&b.as_int())),
            Type::Text => ord(crate::value::text_cmp(a.as_str().unwrap_or_default(), b.as_str().unwrap_or_default())),
            Type::Bool => (a.truthy() as i32) - (b.truthy() as i32),
            Type::Unit => 0,
            Type::Json => ord(utf16_cmp(&json_text(a), &json_text(b))),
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
            Type::Named { h, args } => {
                let (_, ft) = self.fields(h, args)?;
                if let Some(rec) = &ft.record {
                    for (n, x) in rec {
                        let c = self.cmp(a.field(n).unwrap_or(&Value::Unit), b.field(n).unwrap_or(&Value::Unit), x)?;
                        if c != 0 {
                            return Ok(c);
                        }
                    }
                    return Ok(0);
                }
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return fail("runtime", "expected variants") };
                let vs = ft.variants.as_deref().unwrap_or_default();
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
        deeper(|| self.hash_at(v, t))
    }

    fn hash_at(&self, v: &Value, t: &Type) -> R<i32> {
        Ok(match t {
            Type::Param { i } => self.slot(*i, "hash", vec![v.clone()])?.as_int().unwrap_or(0) as i32,
            Type::Int | Type::Text | Type::Bool => fnv(&format!("{}:{}", type_tag(t), js_string(v))),
            Type::Unit => 1,
            Type::Json => fnv(&format!("Json:{}", json_text(v))),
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
            Type::Named { h: th, args } => {
                let (td, ft) = self.fields(th, args)?;
                if let Some(rec) = &ft.record {
                    let mut h = fnv(&td.name);
                    for (n, x) in rec {
                        h = mix(mix(h, fnv(n)), self.hash(v.field(n).unwrap_or(&Value::Unit), x)?);
                    }
                    return Ok(h);
                }
                let Value::Ctor(c) = v else { return fail("runtime", "expected a variant") };
                let ts = variant_types(&ft, &c.c)?;
                let mut h = fnv(&c.c);
                for (i, x) in ts.iter().enumerate() {
                    h = mix(h, self.hash(&c.a[i], x)?);
                }
                h
            }
            other => return fail("runtime", format!("cannot hash values of type {}", type_tag(other))),
        })
    }

    fn eq(&self, a: &Value, b: &Value, t: &Type) -> R<bool> {
        if let Type::Param { i } = t {
            return Ok(self.slot(*i, "eq", vec![a.clone(), b.clone()])?.truthy());
        }
        Ok(self.cmp_eq(a, b, t)? == 0)
    }

    // Equality walks like compare, but uses the slots' own `eq`.
    fn cmp_eq(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        deeper(|| self.cmp_eq_at(a, b, t))
    }

    fn cmp_eq_at(&self, a: &Value, b: &Value, t: &Type) -> R<i32> {
        Ok(match t {
            Type::Param { i } => {
                if self.slot(*i, "eq", vec![a.clone(), b.clone()])?.truthy() {
                    0
                } else {
                    1
                }
            }
            Type::List { a: et } => {
                let xs = a.as_list().unwrap_or_default();
                let ys = b.as_list().unwrap_or_default();
                if xs.len() != ys.len() {
                    return Ok(1);
                }
                for i in 0..xs.len() {
                    if self.cmp_eq(&xs[i], &ys[i], et)? != 0 {
                        return Ok(1);
                    }
                }
                0
            }
            Type::Option { a: et } => {
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return Ok(1) };
                if x.c != y.c {
                    return Ok(1);
                }
                if &*x.c == "Some" { self.cmp_eq(&x.a[0], &y.a[0], et)? } else { 0 }
            }
            Type::Named { h, args } => {
                if h == "Html" || h == "Attribute" || h == "Bytes" {
                    return Ok(if value_equals(a, b) { 0 } else { 1 });
                }
                if h == "Secret" {
                    let (Value::Secret(x), Value::Secret(y)) = (a, b) else { return Ok(1) };
                    if let (Value::Text(p), Value::Text(q)) = (&**x, &**y) {
                        return Ok(if constant_time_eq(p, q) { 0 } else { 1 });
                    }
                    let inner = args.as_ref().and_then(|a| a.first()).cloned().unwrap_or(Type::Unit);
                    return self.cmp_eq(x, y, &inner);
                }
                let (_, ft) = self.fields(h, args)?;
                if let Some(rec) = &ft.record {
                    for (n, x) in rec {
                        if self.cmp_eq(a.field(n).unwrap_or(&Value::Unit), b.field(n).unwrap_or(&Value::Unit), x)? != 0 {
                            return Ok(1);
                        }
                    }
                    return Ok(0);
                }
                let (Value::Ctor(x), Value::Ctor(y)) = (a, b) else { return Ok(1) };
                if x.c != y.c {
                    return Ok(1);
                }
                let ts = variant_types(&ft, &x.c)?;
                for (i, et) in ts.iter().enumerate() {
                    if self.cmp_eq(&x.a[i], &y.a[i], et)? != 0 {
                        return Ok(1);
                    }
                }
                0
            }
            Type::Json => {
                if json_text(a) == json_text(b) {
                    0
                } else {
                    1
                }
            }
            _ => {
                let same = match (a, b) {
                    (Value::Unit, Value::Unit) => true,
                    (Value::Bool(x), Value::Bool(y)) => x == y,
                    (Value::Int(x), Value::Int(y)) => x == y,
                    (Value::Text(x), Value::Text(y)) => x == y,
                    _ => false,
                };
                if same { 0 } else { 1 }
            }
        })
    }

    // Render and AttributeValue: only leaf types, lists and options (the checker made sure).
    fn render(&self, v: &Value, t: &Type) -> R<Value> {
        deeper(|| self.render_at(v, t))
    }

    fn render_at(&self, v: &Value, t: &Type) -> R<Value> {
        Ok(match t {
            Type::Param { i } => self.slot(*i, "render", vec![v.clone()])?.field("n").cloned().unwrap_or_default(),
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
    fn to_text(&self, v: &Value, t: &Type) -> R<Value> {
        Ok(match t {
            Type::Param { i } => self.slot(*i, "toText", vec![v.clone()])?,
            Type::Text => v.clone(),
            Type::Int => Value::text(js_string(v)),
            Type::Bool => Value::text(if v.truthy() { "true" } else { "false" }),
            other => return fail("runtime", format!("cannot put a value of type {} in text", type_tag(other))),
        })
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
                    self.rt.link(d);
                    Some(format!("/_shadow/d/{}", d.hex()))
                }
                _ => return fail("runtime", "expected a recipe"),
            },
            other => return fail("runtime", format!("cannot use a value of type {} as an attribute", type_tag(other))),
        })
    }

    /// A submitted form (field name to text) read into a record of type t; see typecheck formDict.
    fn read_form(&self, fields: &serde_json::Value, t: &Type) -> R<Value> {
        let err = |m: String| Value::ctor("Err", vec![Value::text(m)]);
        let (Type::Named { h, args }, serde_json::Value::Object(got)) = (t, fields) else {
            return Ok(err("the form sent no fields".into()));
        };
        let (_, ft) = self.fields(h, args)?;
        let int = |n: &str, s: &str| -> Result<i64, String> {
            let t = js_trim(s);
            let digits = t.strip_prefix('-').unwrap_or(t);
            if !digits.is_empty() && digits.len() <= 16 && digits.bytes().all(|b| b.is_ascii_digit()) {
                let x: i64 = t.parse().map_err(|_| format!("{n} must be a whole number"))?;
                if x.unsigned_abs() < (1u64 << 53) {
                    return Ok(x);
                }
            }
            Err(format!("{n} must be a whole number"))
        };
        let mut f = Fields::new();
        for (n, ty) in ft.record.iter().flatten() {
            let raw = got.get(n).and_then(|x| x.as_str());
            match ty {
                Type::Bool => {
                    f.insert(n.as_str().into(), Value::Bool(raw.is_some_and(|r| r != "false")));
                }
                Type::Text => {
                    f.insert(n.as_str().into(), Value::text(raw.unwrap_or_default()));
                }
                Type::Int => {
                    let Some(r) = raw.filter(|r| !js_trim(r).is_empty()) else { return Ok(err(format!("{n} is required"))) };
                    match int(n, r) {
                        Ok(x) => f.insert(n.as_str().into(), Value::Int(x)),
                        Err(m) => return Ok(err(m)),
                    };
                }
                Type::Option { a } => match raw.filter(|r| !js_trim(r).is_empty()) {
                    None => {
                        f.insert(n.as_str().into(), Value::none());
                    }
                    Some(r) if matches!(**a, Type::Int) => match int(n, r) {
                        Ok(x) => {
                            f.insert(n.as_str().into(), Value::some(Value::Int(x)));
                        }
                        Err(m) => return Ok(err(m)),
                    },
                    Some(r) => {
                        f.insert(n.as_str().into(), Value::some(Value::text(r)));
                    }
                },
                _ => return Ok(err(format!("{n} cannot come from a form"))),
            }
        }
        Ok(Value::ctor("Ok", vec![Value::rec(f)]))
    }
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

/// `path: message`, or the message alone at the top.
fn at_path(path: &str, msg: &str) -> String {
    if path.is_empty() { msg.to_string() } else { format!("{path}: {msg}") }
}

impl S<'_> {
    /// Decode from a type's structure: JSON read into a value of type t, or Err with a
    /// message that names where it went wrong (`scopes[1]: expected Text, found 7`).
    /// The inverse of `Json.from`: records are objects (extra fields ignored, Option fields
    /// may be missing or null), variants are `"Name"` or `{"tag": "Name", "values": [...]}`.
    fn decode(&self, j: &serde_json::Value, t: &Type, path: &str) -> R<Result<Value, String>> {
        use serde_json::Value as J;
        let expected = |what: &str| Ok(Err(at_path(path, &format!("expected {what}, found {}", found(j)))));
        Ok(Ok(match t {
            Type::Param { i } => {
                let r = self.slot(*i, "decode", vec![Value::json(j.clone())])?;
                return Ok(match r {
                    Value::Ctor(c) if &*c.c == "Ok" => Ok(c.a.first().cloned().unwrap_or_default()),
                    Value::Ctor(c) => Err(at_path(path, c.a.first().and_then(|m| m.as_str()).unwrap_or("not valid"))),
                    _ => Err(at_path(path, "not valid")),
                });
            }
            Type::Int => match j {
                J::Number(n) => match n.as_i64().or_else(|| json_int(n)) {
                    Some(x) => Value::Int(x),
                    None if n.as_f64().is_some_and(|f| f.fract() == 0.0) => return Ok(Err(at_path(path, "expected Int, found a number too big for Int"))),
                    None => return expected("Int (a whole number)"),
                },
                _ => return expected("Int"),
            },
            Type::Text => match j {
                J::String(s) => Value::text(s),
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
            Type::Json => Value::json(j.clone()),
            Type::Option { a } => match j {
                J::Null => Value::none(),
                _ => match self.decode(j, a, path)? {
                    Ok(v) => Value::some(v),
                    Err(m) => return Ok(Err(m)),
                },
            },
            Type::List { a } => {
                let J::Array(xs) = j else { return expected("a list") };
                let mut out = Vec::with_capacity(xs.len());
                for (i, x) in xs.iter().enumerate() {
                    match self.decode(x, a, &format!("{path}[{i}]"))? {
                        Ok(v) => out.push(v),
                        Err(m) => return Ok(Err(m)),
                    }
                }
                Value::list(out)
            }
            Type::Named { h, .. } if h == "Bytes" => {
                let J::String(s) = j else { return expected("base64 text") };
                match crate::bytes::call("Bytes.fromBase64", &[Value::text(s)]) {
                    Some(Ok(Value::Ctor(c))) if &*c.c == "Some" => c.a[0].clone(),
                    Some(Err(e)) => return Err(e),
                    _ => return expected("base64 text"),
                }
            }
            Type::Named { h, args } => {
                let (td, ft) = self.fields(h, args)?;
                if let Some(rec) = &ft.record {
                    let J::Object(o) = j else { return expected(&format!("an object ({})", td.name)) };
                    let mut f = Fields::new();
                    for (n, x) in rec {
                        let p = sub(path, n);
                        let v = match o.get(n) {
                            None if matches!(x, Type::Option { .. }) => Value::none(),
                            None => return Ok(Err(format!("{p}: missing (expected {})", type_word(x)))),
                            Some(fj) => match self.decode(fj, x, &p)? {
                                Ok(v) => v,
                                Err(m) => return Ok(Err(m)),
                            },
                        };
                        f.insert(n.as_str().into(), v);
                    }
                    Value::rec(f)
                } else {
                    let vs = ft.variants.as_deref().unwrap_or_default();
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
                    let xs = match values {
                        None | Some(J::Null) => &empty,
                        Some(J::Array(xs)) => xs,
                        Some(other) => return Ok(Err(at_path(&sub(path, "values"), &format!("expected a list, found {}", found(other))))),
                    };
                    if xs.len() != ts.len() {
                        return Ok(Err(at_path(path, &format!("{c} takes {} value(s), found {}", ts.len(), xs.len()))));
                    }
                    let mut a = Vec::with_capacity(ts.len());
                    for (i, (x, et)) in xs.iter().zip(ts).enumerate() {
                        match self.decode(x, et, &format!("{}[{i}]", sub(path, "values")))? {
                            Ok(v) => a.push(v),
                            Err(m) => return Ok(Err(m)),
                        }
                    }
                    Value::ctor(c, a)
                }
            }
            other => return fail("runtime", format!("cannot decode a value of type {}", type_tag(other))),
        }))
    }
}

/// The path to a field: `owner.name`, or `name` at the top.
fn sub(path: &str, field: &str) -> String {
    if path.is_empty() { field.to_string() } else { format!("{path}.{field}") }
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

pub(crate) fn run(rt: &Runtime, f: &Structural, args: &[Value]) -> R<Value> {
    let s = S { rt, dicts: &f.dicts };
    let t = &f.ty;
    let a0 = args.first().cloned().unwrap_or_default();
    let a1 = args.get(1).cloned().unwrap_or_default();
    match (f.trait_.as_str(), f.m.as_str()) {
        ("Decode", "decode") => {
            let j = match &a0 {
                Value::Json(j) => (**j).clone(),
                _ => serde_json::Value::Null,
            };
            Ok(match s.decode(&j, t, "")? {
                Ok(v) => Value::ctor("Ok", vec![v]),
                Err(m) => Value::ctor("Err", vec![Value::text(m)]),
            })
        }
        ("Form", "fromForm") => {
            let fields = match &a0 {
                Value::Json(j) => (**j).clone(),
                _ => serde_json::Value::Null,
            };
            s.read_form(&fields, t)
        }
        ("Render", "render") => Ok(html(s.render(&a0, t)?)),
        ("ToText", "toText") => s.to_text(&a0, t),
        ("AttributeValue", "attributeValue") => Ok(Value::opt(s.attr_value(&a0, t)?.map(Value::text))),
        ("Show", "show") => {
            let mut out = String::new();
            s.show(&a0, t, &mut out)?;
            sized(Value::text(out))
        }
        ("Eq", "eq") => Ok(Value::Bool(s.eq(&a0, &a1, t)?)),
        ("Order", "compare") => {
            let c = s.cmp(&a0, &a1, t)?;
            Ok(Value::ctor(
                if c < 0 {
                    "Less"
                } else if c > 0 {
                    "Greater"
                } else {
                    "Equal"
                },
                vec![],
            ))
        }
        ("Hash", "hash") => Ok(Value::Int(s.hash(&a0, t)? as i64)),
        _ => fail("runtime", format!("no structural {}.{}", f.trait_, f.m)),
    }
}

fn variant_types(ft: &FieldTypes, c: &str) -> R<Vec<Type>> {
    match ft.variants.as_ref().and_then(|vs| vs.iter().find(|(n, _)| n == c)) {
        Some((_, ts)) => Ok(ts.clone()),
        None => fail("runtime", format!("no variant {c}")),
    }
}

fn ord(o: Ordering) -> i32 {
    match o {
        Ordering::Less => -1,
        Ordering::Equal => 0,
        Ordering::Greater => 1,
    }
}

fn json_text(v: &Value) -> String {
    match v {
        Value::Json(j) => stringify(j),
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
