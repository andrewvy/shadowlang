//! Pure builtins: numbers, text, lists, options, and the ones that call back into
//! the program (higher-order and trait-bounded). HTTP, HTML and Bytes builtins
//! live in their own modules.

use crate::cost::{self, Cost};
use crate::eval::{MAX_LIST, R, Runtime, fail, joined_size, sized};
use crate::items::Items;
use crate::value::*;
use std::cmp::Ordering;

/// Where a builtin is answered, and what a call of it pays for the data it goes through.
#[derive(Clone, Copy)]
pub(crate) struct Answers {
    group: u8,
    cost: Cost,
}

// Which group answers a name is found once per thread, then asked first.
thread_local! {
    static KNOWN: std::cell::RefCell<std::collections::HashMap<Box<str>, Answers, Fnv>> = std::cell::RefCell::new(std::collections::HashMap::default());
}

/// Run `name` if this thread has already seen which group answers it. Only names that reached
/// `call` are remembered, so none of them is an effect operation or another name that
/// `Runtime::builtin` answers before asking here: asking this first changes no answer.
pub(crate) fn call_known(rt: &Runtime, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    let k = KNOWN.with(|g| g.borrow().get(name).copied())?;
    answer(rt, k, name, args, dicts)
}

/// What answers `name`, once this thread has seen it reach `call`, or if it is an operator or
/// one of the few with a fast way in.
pub(crate) fn answers_of(name: &str) -> Option<Answers> {
    let cost = cost::of(name);
    match name {
        "++" => return Some(Answers { group: FAST, cost }),
        "Int.toText" => return Some(Answers { group: FAST + 1, cost }),
        "Text.length" => return Some(Answers { group: FAST + 2, cost }),
        // `==` counts as it goes, so it is asked by name.
        "==" | "!=" => return None,
        // Operators (two characters at most) are pure builtins.
        _ if name.len() <= 2 => return Some(Answers { group: PURE, cost }),
        _ => {}
    }
    KNOWN.with(|g| g.borrow().get(name).copied())
}

/// Run `name` where `k` says (from `answers_of`), as `call` would.
pub(crate) fn answer(rt: &Runtime, k: Answers, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    if let Some(units) = k.cost.before
        && let Err(e) = rt.work(units(args))
    {
        return Some(Err(e));
    }
    let r = if k.group >= FAST { Ok(fast(k.group, args)) } else { group(rt, k.group, name, args, dicts)? };
    Some(r.and_then(|v| {
        if let Some(units) = k.cost.after {
            rt.work(units(&v))?;
        }
        sized(v)
    }))
}

/// The first id of the builtins hot enough to skip the match on their name. They sit above
/// every group in `Code::known`, and each answers exactly as `pure` does.
const FAST: u8 = 64;

fn fast(g: u8, a: &[Value]) -> Value {
    let x = || a.first().unwrap_or(&Value::Unit);
    match g - FAST {
        0 => Value::Text(concat_text(&[txt(x()), txt(a.get(1).unwrap_or(&Value::Unit))])),
        1 => Value::text(int_text(int(x())).as_str()),
        _ => Value::Int(shadow_core::text::count(txt(x())) as i64),
    }
}

/// The group of pure builtins, operators among them.
const PURE: u8 = 1;

pub(crate) fn call(rt: &Runtime, name: &str, args: Vec<Value>, dicts: &[Value]) -> R<Value> {
    if let Some(r) = call_known(rt, name, &args, dicts) {
        return r;
    }
    let cost = cost::of(name);
    if let Some(units) = cost.before {
        rt.work(units(&args))?;
    }
    for g in 0..GROUPS {
        if let Some(r) = group(rt, g, name, &args, dicts) {
            KNOWN.with(|m| m.borrow_mut().insert(name.into(), Answers { group: g, cost }));
            let v = r?;
            if let Some(units) = cost.after {
                rt.work(units(&v))?;
            }
            return sized(v);
        }
    }
    fail("runtime", format!("unknown builtin {name}"))
}

const GROUPS: u8 = 11;

/// Builtin names come from the program, not from requests (see `CodeHash`).
type Fnv = crate::value::CodeHash;

/// An Int as decimal text, without going through `fmt`.
fn int_text(n: i64) -> IntText {
    // 19 digits and a sign cover every i64.
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    let mut m = n.unsigned_abs();
    loop {
        i -= 1;
        buf[i] = b'0' + (m % 10) as u8;
        m /= 10;
        if m == 0 {
            break;
        }
    }
    if n < 0 {
        i -= 1;
        buf[i] = b'-';
    }
    IntText { buf, start: i }
}

struct IntText {
    buf: [u8; 20],
    start: usize,
}

impl IntText {
    fn as_str(&self) -> &str {
        // Only ASCII digits and '-' were written.
        // SAFETY: `int_text` wrote only ASCII digits and '-' from `start` on.
        unsafe { std::str::from_utf8_unchecked(&self.buf[self.start..]) }
    }
}

/// An operator (`+`, `==`, `++`, ..), as `call` answers it, without finding its group. A comparison
/// has a dictionary where the structure of what it compares doesn't say it all.
pub(crate) fn operator(rt: &Runtime, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    let arg = |i: usize| args.get(i).unwrap_or(&Value::Unit);
    if !dicts.is_empty() {
        return Some(crate::ordered::compare(rt, name, arg(0), arg(1), dicts));
    }
    match name {
        "==" => Some(rt.equal(arg(0), arg(1)).map(Value::Bool)),
        "!=" => Some(rt.equal(arg(0), arg(1)).map(|same| Value::Bool(!same))),
        _ => answers_of(name).and_then(|k| answer(rt, k, name, args, &[])),
    }
}

/// Ask one group of builtins (in the order they were always asked) to run `name`.
fn group(rt: &Runtime, g: u8, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    match g {
        0 => bounded(rt, name, args, dicts),
        1 => pure(name, args),
        2 => crate::http::call(name, &rt.kept_args(name, args)),
        3 => crate::html::call(name, args),
        4 => crate::bytes::call(name, args),
        // 5 was the Passkey builtins (now the shadowlang/passkeys library).
        5 => None,
        6 => crate::router::call(rt, name, args, dicts),
        7 => crate::platform::call(name, args),
        8 => crate::crypto::call(rt, name, args),
        9 => crate::assets::call(rt, name, args),
        _ => higher(rt, name, args),
    }
}

pub(crate) fn overflow<T>(what: &str) -> R<T> {
    fail("runtime", format!("Int overflow: {what} does not fit in a 64-bit whole number"))
}

fn int(v: &Value) -> i64 {
    v.as_int().unwrap_or(0)
}

fn txt(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn list(v: &Value) -> &Items {
    v.as_list().unwrap_or_default()
}

pub(crate) fn arith(op: &str, a: i64, b: i64) -> R<Value> {
    let r = match op {
        "+" => a.checked_add(b),
        "-" => a.checked_sub(b),
        "*" => a.checked_mul(b),
        "/" => {
            if b == 0 {
                return fail("runtime", "division by zero");
            }
            a.checked_div(b)
        }
        "%" => {
            if b == 0 {
                return fail("runtime", "division by zero");
            }
            a.checked_rem(b)
        }
        _ => None,
    };
    match r {
        Some(n) => Ok(Value::Int(n)),
        None => overflow(&format!("{a} {op} {b}")),
    }
}

fn compare(a: &Value, b: &Value) -> Ordering {
    match (a, b) {
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Text(x), Value::Text(y)) => text_cmp(x, y),
        _ => Ordering::Equal,
    }
}

/// `s.split(sep)`, cutting only between characters (grapheme clusters, see
/// `shadow_core::text`). An empty separator splits into the characters, as Text.length counts
/// them, so an emoji such as "👍🏽" or "🇳🇴" stays whole.
fn split(s: &str, sep: &str) -> Vec<Value> {
    shadow_core::text::split(s, sep).into_iter().map(Value::text).collect()
}

/// `Text.trim`: whitespace characters off both ends. A character is whitespace when all its
/// code points are, so a space that carries a combining mark stays.
fn trim(s: &str) -> &str {
    if s.is_ascii() {
        return js_trim(s);
    }
    let cs = shadow_core::text::chars(s);
    let blank = |c: &&&str| c.chars().all(js_space);
    let lead: usize = cs.iter().take_while(blank).map(|c| c.len()).sum();
    if lead == s.len() {
        return "";
    }
    let tail: usize = cs.iter().rev().take_while(blank).map(|c| c.len()).sum();
    &s[lead..s.len() - tail]
}

fn pure(name: &str, a: &[Value]) -> Option<R<Value>> {
    let x = || a.first().unwrap_or(&Value::Unit);
    let y = || a.get(1).unwrap_or(&Value::Unit);
    Some(Ok(match name {
        "+" | "-" | "*" | "/" | "%" => return Some(arith(name, int(x()), int(y()))),
        "<" => Value::Bool(compare(x(), y()) == Ordering::Less),
        "<=" => Value::Bool(compare(x(), y()) != Ordering::Greater),
        ">" => Value::Bool(compare(x(), y()) == Ordering::Greater),
        ">=" => Value::Bool(compare(x(), y()) != Ordering::Less),
        "++" => Value::Text(concat_text(&[txt(x()), txt(y())])),
        // && and || short-circuit in eval; these only run when passed as values
        "&&" => Value::Bool(x().truthy() && y().truthy()),
        "||" => Value::Bool(x().truthy() || y().truthy()),
        "!" => Value::Bool(!x().truthy()),
        "neg" => match int(x()).checked_neg() {
            Some(n) => Value::Int(n),
            None => return Some(overflow(&format!("-({})", int(x())))),
        },
        "Int.toText" => Value::text(int_text(int(x())).as_str()),
        "Text.length" => Value::Int(shadow_core::text::count(txt(x())) as i64),
        "Text.toInt" => Value::opt(parse_int(js_trim(txt(x()))).map(Value::Int)),
        "Text.upper" => Value::text(txt(x()).to_uppercase()),
        "Text.lower" => Value::text(txt(x()).to_lowercase()),
        "Text.trim" => Value::text(trim(txt(x()))),
        // Matches count only on character boundaries: "👍🏽" does not contain "👍".
        "Text.contains" => Value::Bool(shadow_core::text::contains(txt(x()), txt(y()))),
        "Text.startsWith" => Value::Bool(shadow_core::text::starts_with(txt(x()), txt(y()))),
        "Text.split" => Value::list(split(txt(x()), txt(y()))),
        // Characters, as Text.length counts them (grapheme clusters). std 0.2.0 had its own
        // std.Text.chars; 0.3.0 leaves the name to this builtin.
        "Text.chars" => Value::list(split(txt(x()), "")),
        // The characters from `start` up to `end`, not including it, each clamped to
        // 0..length: Text.substring("shs_abc", 4, 7) == "abc"; past either end there is nothing.
        "Text.substring" => Value::text(shadow_core::text::substring(txt(x()), int(y()), int(a.get(2).unwrap_or(&Value::Unit)))),
        // The Unicode scalar values, one Int each: Text.codePoints("é") == [233].
        "Text.codePoints" => Value::list(txt(x()).chars().map(|c| Value::Int(c as i64)).collect()),
        // The text with these scalar values, in NFC; None if one is not a scalar value
        // (negative, a surrogate, or past 0x10FFFF).
        "Text.fromCodePoints" => {
            let mut out = String::new();
            for v in list(x()) {
                match u32::try_from(int(v)).ok().and_then(char::from_u32) {
                    Some(c) => out.push(c),
                    None => return Some(Ok(Value::none())),
                }
            }
            Value::some(Value::text(out))
        }
        "Text.join" => {
            let (parts, sep) = (list(x()), txt(y()));
            if let Err(e) = joined_size(parts.iter().map(txt), sep) {
                return Some(Err(e));
            }
            Value::text(parts.iter().map(txt).collect::<Vec<_>>().join(sep))
        }
        "List.length" => Value::Int(list(x()).len() as i64),
        "List.isEmpty" => Value::Bool(list(x()).is_empty()),
        "List.append" => Value::items(list(x()).append(y().clone())),
        "List.concat" => match (list(x()), list(y())) {
            (_, ys) if ys.is_empty() => x().clone(),
            (xs, _) if xs.is_empty() => y().clone(),
            (xs, ys) => Value::items(xs.concat(ys)),
        },
        "List.get" => Value::opt(usize::try_from(int(y())).ok().and_then(|i| list(x()).get(i)).cloned()),
        "List.range" => {
            let (lo, hi) = (int(x()), int(y()));
            let n = hi.saturating_sub(lo);
            if n > MAX_LIST as i64 {
                return Some(fail("limit", format!("a List grew past {MAX_LIST} items")));
            }
            Value::list((0..n.max(0)).map(|i| Value::Int(lo + i)).collect())
        }
        "List.reverse" => {
            let mut v = list(x()).to_vec();
            v.reverse();
            Value::list(v)
        }
        "List.sum" => {
            let mut s: i64 = 0;
            for v in list(x()) {
                match s.checked_add(int(v)) {
                    Some(n) => s = n,
                    None => return Some(overflow(&format!("{s} + {}", int(v)))),
                }
            }
            Value::Int(s)
        }
        "Secret.wrap" => Value::Secret(std::sync::Arc::new(x().clone())),
        "Option.withDefault" => match x() {
            Value::Ctor(c) if &*c.c == "Some" => c.a[0].clone(),
            _ => y().clone(),
        },
        "Option.isSome" => Value::Bool(x().is_ctor("Some")),
        _ => return None,
    }))
}

/// A field path's names, outermost first: a path is a list of names at run time.
fn path_names(p: &Value) -> Vec<&str> {
    list(p).iter().map(txt).collect()
}

/// The value at the end of a path.
pub(crate) fn path_get(p: &Value, r: &Value) -> R<Value> {
    let mut cur = r;
    for n in path_names(p) {
        match cur.field(n) {
            Some(v) => cur = v,
            None => return fail("runtime", format!("a field path reached a value with no field `{n}`")),
        }
    }
    Ok(cur.clone())
}

/// `r` with the value at the end of the path replaced by `f(old)`.
fn path_update(names: &[&str], r: &Value, f: &mut dyn FnMut(Value) -> R<Value>) -> R<Value> {
    let Some((first, rest)) = names.split_first() else { return f(r.clone()) };
    let Value::Rec(rec) = r else { return fail("runtime", format!("a field path reached a value with no field `{first}`")) };
    let Some(old) = rec.get(first) else { return fail("runtime", format!("a field path reached a value with no field `{first}`")) };
    let new = path_update(rest, old, f)?;
    let mut out = (**rec).clone();
    *out.get_mut(first).expect("field") = new;
    Ok(Value::Rec(std::sync::Arc::new(out)))
}

fn fields(rt: &Runtime, name: &str, a: &[Value]) -> Option<R<Value>> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    Some(match name {
        "Field.get" => path_get(&arg(0), &arg(1)),
        "Field.set" => {
            let v = arg(2);
            path_update(&path_names(&arg(0)), &arg(1), &mut |_| Ok(v.clone()))
        }
        "Field.update" => {
            let f = arg(2);
            path_update(&path_names(&arg(0)), &arg(1), &mut |old| rt.apply1(&f, old))
        }
        "Field.then" => Ok(Value::list(list(&arg(0)).iter().chain(list(&arg(1))).cloned().collect())),
        "Field.path" => Ok(arg(0)),
        _ => return None,
    })
}

fn higher(rt: &Runtime, name: &str, a: &[Value]) -> Option<R<Value>> {
    if name.starts_with("Field.") {
        return fields(rt, name, a);
    }
    // A table as the Db core names it: the table itself, under a type every table shares.
    if name == "Table.ref" {
        return Some(Ok(a.first().cloned().unwrap_or_default()));
    }
    if !matches!(name, "List.map" | "List.filter" | "List.fold" | "Option.map" | "Option.andThen" | "Secret.map") {
        return None;
    }
    let mut it = a.iter().cloned();
    let x = it.next().unwrap_or_default();
    let f = it.next().unwrap_or_default();
    Some((|| -> R<Value> {
        match name {
            // The function is pure (its type says so), and its answer stays secret.
            "Secret.map" => match &x {
                // Mapping would hand the value to the program's own function: a mapped prefix
                // and Secret.equals would read it a character at a time.
                v if v.env_secret_name().is_some() => fail(
                    "runtime",
                    format!(
                        "secret {} is sealed to the environment, so it can't be mapped: send it with Request.withAuth or sign with Secrets.hmacSha256",
                        v.env_secret_name().unwrap_or_default()
                    ),
                ),
                v if let Some(n) = crate::crypto::derived_from(v) => fail(
                    "runtime",
                    format!("this key is derived from secret {n}, which is sealed to the environment, so it can't be mapped: sign with Secrets.hmac"),
                ),
                // The function sees the value, so this reads the secret as surely as declassify:
                // a prefix compared with Secret.equals, a value that fails or not, a key whose
                // public half shows, would each tell the program what it holds.
                Value::Secret(_) if rt.granted.as_ref().is_some_and(|g| !shadow_lang::core::grant_covers(g.iter(), "Declassify")) => {
                    Err(crate::eval::Ctl::Err(crate::eval::rt_error_with(
                        "denied",
                        "effect Declassify is not granted in this environment (called Secret.map, whose function sees the secret): pick a field of sealed JSON with Secret.pick",
                        &[("effect", "Declassify"), ("op", "Secret.map")],
                    )))
                }
                Value::Secret(v) => {
                    rt.record(name, vec![Value::text("<secret>")], Value::text("<secret>"));
                    Ok(Value::Secret(std::sync::Arc::new(rt.apply(&f, vec![(**v).clone()])?)))
                }
                _ => fail("runtime", "Secret.map takes a Secret"),
            },
            "List.map" => {
                let mut out = Vec::with_capacity(list(&x).len());
                for v in list(&x) {
                    out.push(rt.apply1(&f, v.clone())?);
                }
                Ok(Value::list(out))
            }
            "List.filter" => {
                let mut out = Vec::new();
                for v in list(&x) {
                    if rt.apply1(&f, v.clone())?.truthy() {
                        out.push(v.clone());
                    }
                }
                Ok(Value::list(out))
            }
            "List.fold" => {
                // fold(xs, init, f)
                let g = it.next().unwrap_or_default();
                let mut acc = f.clone();
                for v in list(&x) {
                    acc = rt.apply2(&g, acc, v.clone())?;
                }
                Ok(acc)
            }
            "Option.map" => match &x {
                Value::Ctor(c) if &*c.c == "Some" => Ok(Value::some(rt.apply1(&f, c.a[0].clone())?)),
                _ => Ok(Value::none()),
            },
            "Option.andThen" => match &x {
                Value::Ctor(c) if &*c.c == "Some" => rt.apply1(&f, c.a[0].clone()),
                _ => Ok(Value::none()),
            },
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

/// Builtins with trait bounds get one dictionary per bound.
fn bounded(rt: &Runtime, name: &str, a: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    if name.starts_with("List.") {
        return crate::ordered::call(rt, name, a, dicts);
    }
    if crate::http::JSON_WRITERS.contains(&name) {
        // Without a dictionary the value is plain data: each type in it is written by its structure.
        return Some(crate::http::write_json_by(name, a, |v| match dicts.first() {
            Some(d) => rt.call_method(d, "encode", vec![v.clone()]),
            None => crate::http::to_wire_json(v, 0).map(Value::json),
        }));
    }
    if matches!(name, "Field.cell" | "Field.values") {
        let column = dicts.first().cloned().unwrap_or_default();
        return Some(if name == "Field.cell" {
            rt.cell_json(&column, a.get(1).unwrap_or(&Value::Unit))
        } else {
            Ok(column.field("values").cloned().unwrap_or_else(Value::none))
        });
    }
    if name == "Field.attach" {
        let kind = dicts.first().and_then(|d| d.field("kind")).cloned().unwrap_or_default();
        return Some(Ok(crate::structural::attach(a.first().cloned().unwrap_or_default(), kind, a.get(1).cloned().unwrap_or_default())));
    }
    if name == "Field.attributes" {
        return Some((|| {
            let of = dicts.first().cloned().unwrap_or_default();
            let kind = dicts.get(1).and_then(|d| d.field("kind")).and_then(Value::as_str).unwrap_or_default();
            let all = rt.call_method(&of, "attached", vec![])?;
            let all = all.as_list().unwrap_or_default();
            let at = path_names(a.first().unwrap_or(&Value::Unit));
            rt.charge_steps((all.len() + at.len()) as i64 / 8)?;
            let here = |x: &&Value| x.field("kind").and_then(Value::as_str) == Some(kind) && x.field("at").is_some_and(|p| path_names(p) == at);
            Ok(Value::list(all.iter().filter(here).filter_map(|x| x.field("value").cloned()).collect()))
        })());
    }
    if !matches!(name, "Html.onSubmit" | "Html.of" | "Html.attr" | "Text.of" | "Request.decode" | "Request.decodeQuery" | "Response.decode" | "Json.decode") {
        return None;
    }
    let d0 = dicts.first().cloned().unwrap_or_default();
    let x = a.first().cloned().unwrap_or_default();
    Some((|| -> R<Value> {
        match name {
            // on:submit={f}: the form decoder (a Form dictionary) travels with the event.
            "Html.onSubmit" => Ok(crate::html::event_attr("submit", crate::html::form_handler(x.clone(), d0.clone()))),
            // `{value}` in markup, through Render.
            "Html.of" => rt.call_method(&d0, "render", vec![x.clone()]),
            // `${value}` in text, through ToText.
            "Text.of" => rt.call_method(&d0, "toText", vec![x.clone()]),
            // `name={value}` in markup: None or false leaves the attribute out.
            "Html.attr" => {
                let v = a.get(1).cloned().unwrap_or_default();
                let o = rt.call_method(&d0, "attributeValue", vec![v])?;
                let s = match &o {
                    Value::Ctor(c) if &*c.c == "Some" => Some(match &c.a[0] {
                        Value::Text(t) => t.clone(),
                        _ => Text::default(),
                    }),
                    _ => None,
                };
                crate::html::attr(txt(&x), s)
            }
            // Decoding through the Decode (or, for a query string, Form) dictionary: its Err is the
            // message, and the caller gets a 400 HttpError carrying it.
            "Request.decode" | "Json.decode" | "Request.decodeQuery" | "Response.decode" => {
                let (j, method, prefix) = match name {
                    "Response.decode" => match crate::http::parse_json(x.field("body").and_then(|b| b.as_str()).unwrap_or_default())? {
                        Some(j) => (Value::json(j), "decode", ""),
                        None => return Ok(Value::ctor("Err", vec![crate::http::http_error(502, "the answer is not JSON")])),
                    },
                    "Request.decode" => match crate::receive::whole_body(name, &x).and_then(|()| crate::http::body_json(&x))? {
                        Ok(j) => (Value::json(j), "decode", ""),
                        Err(e) => return Ok(Value::ctor("Err", vec![e])),
                    },
                    "Request.decodeQuery" => (Value::json(crate::http::query_json(&x)), "fromForm", "query: "),
                    _ => (x.clone(), "decode", ""),
                };
                let r = rt.call_method(&d0, method, vec![j])?;
                Ok(match r {
                    Value::Ctor(ref c) if &*c.c == "Ok" => r,
                    Value::Ctor(c) => {
                        let m = c.a.first().and_then(|m| m.as_str()).unwrap_or("not valid");
                        Value::ctor("Err", vec![crate::http::http_error(400, &format!("{prefix}{m}"))])
                    }
                    other => other,
                })
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    })())
}

#[cfg(test)]
mod tests {
    #[test]
    fn int_text_matches_to_string() {
        for n in [0, 1, -1, 9, 10, -10, 1234567890, i64::MAX, i64::MIN, i64::MIN + 1] {
            assert_eq!(super::int_text(n).as_str(), n.to_string());
        }
    }

    #[test]
    fn concat_text_joins_pieces() {
        assert_eq!(&*crate::value::concat_text(&["<li>", "", "42", "</li>", "\u{e9}"]), "<li>42</li>\u{e9}");
        assert_eq!(&*crate::value::concat_text(&[]), "");
    }

    #[test]
    fn text_is_the_same_inline_or_shared() {
        use crate::value::{INLINE, Text, concat_text};
        for n in [0, 1, INLINE - 1, INLINE, INLINE + 1, 100] {
            let s = "é".repeat(n / 2) + &"x".repeat(n % 2);
            let t = Text::new(&s);
            assert_eq!(t.as_str(), s);
            assert_eq!(Text::from(s.clone()), t);
            assert_eq!(&*Text::from(std::sync::Arc::<str>::from(s.as_str())).to_arc(), s);
            let (a, b) = s.split_at(s.len() / 2 / 2 * 2);
            assert_eq!(concat_text(&[a, b]).as_str(), s);
            assert_eq!(t.clone().as_str(), s);
        }
    }

    #[test]
    fn fast_builtins_answer_as_pure_does() {
        let cases: Vec<Vec<Value>> = vec![
            vec![Value::text("a"), Value::text("b")],
            vec![Value::text("x".repeat(30)), Value::text("é")],
            vec![Value::Int(-9_223_372_036_854_775_808)],
            vec![Value::Int(42), Value::Unit],
            vec![Value::text("héllo")],
            vec![Value::Unit],
            vec![],
        ];
        for name in ["++", "Int.toText", "Text.length"] {
            let k = answers_of(name).unwrap();
            assert!(k.group >= FAST, "{name}");
            for a in &cases {
                let Some(Ok(want)) = pure(name, a) else { panic!("{name} is pure") };
                assert!(value_equals(&fast(k.group, a), &want), "{name} {a:?}");
            }
        }
    }

    use super::*;

    fn substring(t: &str, from: i64, to: i64) -> String {
        match pure("Text.substring", &[Value::text(t), Value::Int(from), Value::Int(to)]) {
            Some(Ok(v)) => v.as_str().unwrap().to_string(),
            _ => panic!("Text.substring is a pure builtin"),
        }
    }

    #[test]
    fn text_substring_counts_characters_and_clamps() {
        assert_eq!(substring("shs_abc", 4, 7), "abc");
        assert_eq!(substring("shs_abc", 0, 3), "shs");
        assert_eq!(substring("shs_abc", 4, 100), "abc");
        assert_eq!(substring("shs_abc", -3, 2), "sh");
        assert_eq!(substring("shs_abc", 5, 2), "");
        assert_eq!(substring("", 0, 1), "");
        // Characters, as Text.length counts them: an emoji is one.
        assert_eq!(substring("a😀b", 1, 2), "😀");
    }
}
