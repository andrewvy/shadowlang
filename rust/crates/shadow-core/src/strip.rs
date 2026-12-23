//! `strip_names` and `def_key` over plain JSON.
//!
//! A definition's hash ignores the names of its locals: lambda parameters, let
//! bindings, pattern bindings, holes and handler clause names are blanked before
//! hashing, so a rename changes no hash. This works on JSON values rather than
//! typed AST so it can check any stored object, including shapes a newer build
//! wrote.

use crate::hash::{HashError, try_hash_with};
use serde_json::{Map, Value, json};

/// JavaScript truthiness for the values a definition holds.
fn truthy(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0 && !f.is_nan()),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

// Everything below takes the tree by value and rebuilds it in place: each node is moved, never
// copied, so stripping costs one pass over the definition rather than one copy per depth. The
// output keeps the stored key order (a replaced field keeps its place; an added field goes
// last), since the hash depends on it.

/// Replace the value under `key`, if there is one, with `f` of it.
fn update(o: &mut Map<String, Value>, key: &str, f: impl FnOnce(Value) -> Value) {
    if let Some(slot) = o.get_mut(key) {
        *slot = f(std::mem::take(slot));
    }
}

/// `update`, only when the value is truthy (`if (e.x) e.x = f(e.x)`).
fn update_truthy(o: &mut Map<String, Value>, key: &str, f: impl FnOnce(Value) -> Value) {
    if truthy(o.get(key)) {
        update(o, key, f);
    }
}

/// An array with `m` applied to each item; anything else as it is.
fn map_list(v: Value, m: &mut dyn FnMut(Value) -> Value) -> Value {
    match v {
        Value::Array(items) => Value::Array(items.into_iter().map(&mut *m).collect()),
        other => other,
    }
}

/// The object inside a value, or an empty one (what spreading or reading fields of a
/// non-object gives).
fn into_obj(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(o) => o,
        _ => Map::new(),
    }
}

/// The expression kinds with children.
const KINDS: [&str; 18] =
    ["call", "ref", "cref", "bref", "builtin", "method", "derive", "lam", "field", "try", "let", "if", "match", "record", "ctor", "list", "handle", "resume"];

/// `mapChildren`: rebuild an expression with `m` applied to each child expression.
fn map_children(e: Value, m: &mut dyn FnMut(Value) -> Value) -> Value {
    let Value::Object(mut o) = e else { return e };
    // The kind as a static name, so `o` is free to change below.
    let Some(k) = o.get("k").and_then(Value::as_str).and_then(|k| KINDS.iter().copied().find(|s| *s == k)) else {
        return Value::Object(o);
    };
    match k {
        "call" => {
            update(&mut o, "f", &mut *m);
            update(&mut o, "args", |a| map_list(a, m));
            update_truthy(&mut o, "using", |a| map_list(a, m));
        }
        "ref" | "cref" | "bref" | "builtin" => update_truthy(&mut o, "d", |d| map_list(d, m)),
        "method" => update_truthy(&mut o, "d", &mut *m),
        "derive" => update(&mut o, "d", |d| map_list(d, m)),
        "lam" => update(&mut o, "body", &mut *m),
        "field" | "try" => update(&mut o, "e", &mut *m),
        "let" => {
            update(&mut o, "value", &mut *m);
            update(&mut o, "body", &mut *m);
        }
        "if" => {
            for key in ["c", "t", "e"] {
                update(&mut o, key, &mut *m);
            }
        }
        "match" => {
            update(&mut o, "scrut", &mut *m);
            if let Some(Value::Array(cases)) = o.get_mut("cases") {
                // Each case becomes `{pat, body}`: any other field is dropped.
                let cases_in = std::mem::take(cases);
                *cases = cases_in
                    .into_iter()
                    .map(|c| {
                        let mut c = into_obj(c);
                        let mut nc = Map::new();
                        if let Some(p) = c.remove("pat") {
                            nc.insert("pat".into(), p);
                        }
                        if let Some(b) = c.remove("body") {
                            nc.insert("body".into(), m(b));
                        }
                        Value::Object(nc)
                    })
                    .collect();
            }
        }
        "record" => {
            if let Some(Value::Array(fields)) = o.get_mut("fields") {
                let fields_in = std::mem::take(fields);
                *fields = fields_in
                    .into_iter()
                    .map(|f| match f {
                        // `[name, m(value)]`: anything past the pair is dropped.
                        Value::Array(mut pair) if pair.len() >= 2 => {
                            pair.truncate(2);
                            let v = pair.pop().expect("two items");
                            let name = pair.pop().expect("two items");
                            Value::Array(vec![name, m(v)])
                        }
                        other => other,
                    })
                    .collect();
            }
        }
        "ctor" => update(&mut o, "args", |a| map_list(a, m)),
        "list" => update(&mut o, "items", |a| map_list(a, m)),
        "handle" => {
            update_truthy(&mut o, "state", |st| {
                // `{n, init: m(init)}`: any other field is dropped.
                let mut st = into_obj(st);
                let mut ns = Map::new();
                if let Some(n) = st.remove("n") {
                    ns.insert("n".into(), n);
                }
                if let Some(i) = st.remove("init") {
                    ns.insert("init".into(), m(i));
                }
                Value::Object(ns)
            });
            update(&mut o, "body", &mut *m);
            let clause = |c: Value, m: &mut dyn FnMut(Value) -> Value| -> Value {
                let mut c = into_obj(c);
                update(&mut c, "body", m);
                Value::Object(c)
            };
            if let Some(Value::Array(ops)) = o.get_mut("ops") {
                let ops_in = std::mem::take(ops);
                *ops = ops_in.into_iter().map(|c| clause(c, m)).collect();
            }
            update_truthy(&mut o, "ret", |r| clause(r, m));
        }
        "resume" => {
            update(&mut o, "v", &mut *m);
            update_truthy(&mut o, "s", &mut *m);
        }
        _ => {}
    }
    Value::Object(o)
}

/// `mapExpr`: apply `f` bottom-up to every expression.
pub fn map_expr(e: &Value, f: &mut dyn FnMut(Value) -> Value) -> Value {
    map_expr_owned(e.clone(), f)
}

/// `map_expr` over an expression it may take apart, without copying it.
pub fn map_expr_owned(e: Value, f: &mut dyn FnMut(Value) -> Value) -> Value {
    let mapped = {
        let mut rec = |x: Value| map_expr_owned(x, f);
        map_children(e, &mut rec)
    };
    f(mapped)
}

fn strip_pat(p: Value) -> Value {
    match p.get("p").and_then(Value::as_str) {
        Some("bind") => json!({"p": "bind", "n": ""}),
        Some("ctor") => {
            let mut o = into_obj(p);
            update(&mut o, "args", |a| map_list(a, &mut strip_pat));
            Value::Object(o)
        }
        _ => p,
    }
}

fn blank_names(c: Value) -> Value {
    let mut o = into_obj(c);
    if let Some(Value::Array(names)) = o.get_mut("names") {
        names.iter_mut().for_each(|n| *n = json!(""));
    }
    Value::Object(o)
}

fn strip_expr(e: Value) -> Value {
    let Value::Object(mut o) = e else { return e };
    match o.get("k").and_then(Value::as_str) {
        Some("lam") => {
            if let Some(Value::Array(params)) = o.get_mut("params") {
                // `{ n: "", t: p.t }`: an absent `t` stays absent (JSON drops undefined).
                for p in params.iter_mut() {
                    let t = match p {
                        Value::Object(po) => po.remove("t"),
                        _ => None,
                    };
                    let mut np = Map::new();
                    np.insert("n".into(), json!(""));
                    if let Some(t) = t {
                        np.insert("t".into(), t);
                    }
                    *p = Value::Object(np);
                }
            }
        }
        Some("let") => {
            o.insert("n".into(), json!(""));
        }
        Some("match") => {
            if let Some(Value::Array(cases)) = o.get_mut("cases") {
                for c in cases.iter_mut() {
                    let mut co = into_obj(std::mem::take(c));
                    let mut nc = Map::new();
                    if let Some(p) = co.remove("pat") {
                        nc.insert("pat".into(), strip_pat(p));
                    }
                    if let Some(b) = co.remove("body") {
                        nc.insert("body".into(), b);
                    }
                    *c = Value::Object(nc);
                }
            }
        }
        Some("hole") => {
            o.insert("name".into(), json!(""));
        }
        Some("handle") => {
            update_truthy(&mut o, "state", |st| {
                let init = into_obj(st).remove("init");
                let mut st = Map::new();
                st.insert("n".into(), json!(""));
                if let Some(i) = init {
                    st.insert("init".into(), i);
                }
                Value::Object(st)
            });
            if let Some(Value::Array(ops)) = o.get_mut("ops") {
                for c in ops.iter_mut() {
                    *c = blank_names(std::mem::take(c));
                }
            }
            update_truthy(&mut o, "ret", blank_names);
        }
        _ => {}
    }
    Value::Object(o)
}

/// The hashed part of a term definition, taking each field from `take`.
fn strip_term(mut take: impl FnMut(&str) -> Option<Value>) -> Value {
    let mut out = Map::new();
    out.insert("kind".into(), take("kind").unwrap_or(Value::Null));
    if let Some(sig) = take("sig") {
        out.insert("sig".into(), sig);
    }
    if let Some(b) = take("body") {
        out.insert("body".into(), map_expr_owned(b, &mut strip_expr));
    }
    if let Some(Value::Array(tps)) = take("tparams")
        && !tps.is_empty()
    {
        let tps = tps
            .into_iter()
            .map(|p| {
                let mut o = into_obj(p);
                o.insert("n".into(), json!(""));
                Value::Object(o)
            })
            .collect();
        out.insert("tparams".into(), Value::Array(tps));
    }
    for key in ["impl", "labels"] {
        if let Some(v) = take(key)
            && truthy(Some(&v))
        {
            out.insert(key.into(), v);
        }
    }
    Value::Object(out)
}

/// `stripNames(def)`: the part of a definition its hash covers.
pub fn strip_names(d: &Value) -> Value {
    match d.get("kind").and_then(Value::as_str).unwrap_or("") {
        // Copies only the fields the hash covers.
        "type" | "table" | "lib" => strip_names_owned(d.clone()),
        _ => strip_term(|k| d.get(k).cloned()),
    }
}

/// `strip_names` of a definition it may take apart, without copying it.
pub fn strip_names_owned(d: Value) -> Value {
    match d.get("kind").and_then(Value::as_str).unwrap_or("") {
        "type" => {
            let mut d = d;
            if let Some(Value::Array(ps)) = d.get_mut("params") {
                ps.iter_mut().for_each(|p| *p = json!(""));
            }
            d
        }
        "table" => {
            let mut d = d;
            if let Some(Value::Array(rules)) = d.get_mut("rules") {
                rules.iter_mut().for_each(|r| *r = map_expr_owned(std::mem::take(r), &mut strip_expr));
            }
            d
        }
        "lib" => d,
        _ => match d {
            Value::Object(mut o) => strip_term(|k| o.remove(k)),
            _ => strip_term(|_| None),
        },
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DefKeyError {
    NotADefinition,
    Hash(HashError),
}

impl std::fmt::Display for DefKeyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DefKeyError::NotADefinition => f.write_str("not a stored definition"),
            DefKeyError::Hash(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for DefKeyError {}

/// `defKey(stored)`: the store key of a stored definition (`{v, def}` or `{v, members}`).
pub fn def_key(stored: &Value) -> Result<String, DefKeyError> {
    def_key_with(crate::hash::write_version(), stored)
}

/// [`def_key`] in a given hash version, to check a key some version wrote.
pub fn def_key_with(v: &crate::hash::HashVersion, stored: &Value) -> Result<String, DefKeyError> {
    if let Some(members) = stored.get("members") {
        let Value::Array(ms) = members else { return Err(DefKeyError::NotADefinition) };
        let stripped: Vec<Value> = ms.iter().map(strip_names).collect();
        return try_hash_with(v, &json!({"members": stripped})).map_err(DefKeyError::Hash);
    }
    match stored.get("def") {
        Some(d @ Value::Object(_)) => try_hash_with(v, &strip_names(d)).map_err(DefKeyError::Hash),
        _ => Err(DefKeyError::NotADefinition),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renaming_a_parameter_keeps_the_hash() {
        let a = json!({"v": 1, "def": {"kind": "fn", "sig": {"t": "fn", "params": [{"t": "Int"}], "ret": {"t": "Int"}, "eff": []},
            "body": {"k": "lam", "params": [{"n": "x", "t": {"t": "Int"}}], "body": {"k": "local", "i": 0}}}});
        let mut b = a.clone();
        b["def"]["body"]["params"][0]["n"] = json!("y");
        assert_eq!(def_key(&a).unwrap(), def_key(&b).unwrap());
    }
}
