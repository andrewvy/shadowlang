//! Pure builtins: numbers, text, lists, options, and the ones that call back into
//! the program (higher-order and trait-bounded). HTTP, HTML and Bytes builtins
//! live in their own modules.

use crate::eval::{MAX_LIST, R, Runtime, fail, joined_size, sized};
use crate::value::*;
use std::cmp::Ordering;

// Which group answers a name is found once per thread, then asked first.
thread_local! {
    static GROUP: std::cell::RefCell<std::collections::HashMap<Box<str>, u8, Fnv>> = std::cell::RefCell::new(std::collections::HashMap::default());
}

/// Run `name` if this thread has already seen which group answers it. Only names that reached
/// `call` are remembered, so none of them is an effect operation or another name that
/// `Runtime::builtin` answers before asking here: asking this first changes no answer.
pub(crate) fn call_known(rt: &Runtime, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    let g = GROUP.with(|g| g.borrow().get(name).copied())?;
    group(rt, g, name, args, dicts).map(|r| r.and_then(sized))
}

/// The group that answers `name`, once this thread has seen it reach `call`.
pub(crate) fn group_of(name: &str) -> Option<u8> {
    GROUP.with(|g| g.borrow().get(name).copied())
}

/// Run `name` in group `g` (from `group_of`, or PURE for an operator), as `call` would.
pub(crate) fn run_group(rt: &Runtime, g: u8, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    if g >= FAST {
        return Some(sized(fast(g, args)));
    }
    group(rt, g, name, args, dicts).map(|r| r.and_then(sized))
}

/// The first id of the builtins hot enough to skip the match on their name. They sit above
/// every group in `Code::groups`, and each answers exactly as `pure` does.
pub(crate) const FAST: u8 = 64;

/// The fast id of a builtin, if it has one.
pub(crate) fn fast_of(name: &str) -> Option<u8> {
    match name {
        "++" => Some(FAST),
        "Int.toText" => Some(FAST + 1),
        "Text.length" => Some(FAST + 2),
        _ => None,
    }
}

fn fast(g: u8, a: &[Value]) -> Value {
    let x = || a.first().unwrap_or(&Value::Unit);
    match g - FAST {
        0 => Value::Text(concat_text(&[txt(x()), txt(a.get(1).unwrap_or(&Value::Unit))])),
        1 => Value::text(int_text(int(x())).as_str()),
        _ => Value::Int(shadow_core::text::count(txt(x())) as i64),
    }
}

/// The group of pure builtins, operators among them.
pub(crate) const PURE: u8 = 1;

pub(crate) fn call(rt: &Runtime, name: &str, args: Vec<Value>, dicts: &[Value]) -> R<Value> {
    let known = GROUP.with(|g| g.borrow().get(name).copied());
    if let Some(g) = known
        && let Some(r) = group(rt, g, name, &args, dicts)
    {
        return sized(r?);
    }
    for g in 0..GROUPS {
        if Some(g) == known {
            continue;
        }
        if let Some(r) = group(rt, g, name, &args, dicts) {
            GROUP.with(|m| m.borrow_mut().insert(name.into(), g));
            return sized(r?);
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

/// An operator (`+`, `==`, `++`, ..), as `call` answers it, without finding its group.
pub(crate) fn operator(name: &str, args: &[Value]) -> Option<R<Value>> {
    pure(name, args).map(|r| r.and_then(sized))
}

/// Ask one group of builtins (in the order they were always asked) to run `name`.
fn group(rt: &Runtime, g: u8, name: &str, args: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    match g {
        0 => bounded(rt, name, args, dicts),
        1 => pure(name, args),
        2 => crate::http::call(name, args),
        3 => crate::html::call(name, args),
        4 => crate::bytes::call(name, args),
        // 5 was the Passkey builtins (now the shadowlang/passkeys library).
        5 => None,
        6 => crate::router::call(rt, name, args, dicts),
        7 => crate::platform::call(name, args),
        8 => crate::crypto::call(rt, name, args),
        9 => crate::assets::call(name, args),
        _ => higher(rt, name, args),
    }
}

fn overflow<T>(what: &str) -> R<T> {
    fail("runtime", format!("Int overflow: {what} does not fit in a 64-bit whole number"))
}

fn int(v: &Value) -> i64 {
    v.as_int().unwrap_or(0)
}

fn txt(v: &Value) -> &str {
    v.as_str().unwrap_or_default()
}

fn list(v: &Value) -> &[Value] {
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
        "==" => Value::Bool(value_equals(x(), y())),
        "!=" => Value::Bool(!value_equals(x(), y())),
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
        "Text.toInt" => {
            let t = js_trim(txt(x()));
            let digits = t.strip_prefix('-').unwrap_or(t);
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) { Value::opt(t.parse::<i64>().ok().map(Value::Int)) } else { Value::none() }
        }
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
        "List.append" => {
            let mut v = list(x()).to_vec();
            v.push(y().clone());
            Value::list(v)
        }
        "List.concat" => {
            let mut v = list(x()).to_vec();
            v.extend_from_slice(list(y()));
            Value::list(v)
        }
        "List.get" => {
            let (xs, i) = (list(x()), int(y()));
            Value::opt((i >= 0 && (i as usize) < xs.len()).then(|| xs[i as usize].clone()))
        }
        "List.range" => {
            let (lo, hi) = (int(x()), int(y()));
            let n = hi.saturating_sub(lo);
            if n > MAX_LIST as i64 {
                return Some(fail("limit", format!("a List grew past {MAX_LIST} items")));
            }
            Value::list((0..n.max(0)).map(|i| Value::Int(lo + i)).collect())
        }
        "List.reverse" => Value::list(list(x()).iter().rev().cloned().collect()),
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
                Value::Secret(v) => Ok(Value::Secret(std::sync::Arc::new(rt.apply(&f, vec![(**v).clone()])?))),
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
    if !matches!(
        name,
        "Html.onSubmit"
            | "Html.of"
            | "Html.attr"
            | "Text.of"
            | "List.sort"
            | "List.contains"
            | "List.dedup"
            | "List.max"
            | "List.min"
            | "Request.decode"
            | "Request.decodeQuery"
            | "Response.decode"
            | "Json.decode"
    ) {
        return None;
    }
    let d0 = dicts.first().cloned().unwrap_or_default();
    let x = a.first().cloned().unwrap_or_default();
    let order = |p: &Value, q: &Value| -> R<i32> {
        let c = rt.call_method(&d0, "compare", vec![p.clone(), q.clone()])?;
        Ok(if c.is_ctor("Less") {
            -1
        } else if c.is_ctor("Greater") {
            1
        } else {
            0
        })
    };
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
                    "Response.decode" => match crate::http::parse_json(x.field("body").and_then(|b| b.as_str()).unwrap_or_default()) {
                        Some(j) => (j, "decode", ""),
                        None => return Ok(Value::ctor("Err", vec![crate::http::http_error(502, "the answer is not JSON")])),
                    },
                    "Request.decode" => match crate::http::body_json(&x) {
                        Ok(j) => (j, "decode", ""),
                        Err(e) => return Ok(Value::ctor("Err", vec![e])),
                    },
                    "Request.decodeQuery" => (crate::http::query_json(&x), "fromForm", "query: "),
                    _ => (
                        match &x {
                            Value::Json(j) => (**j).clone(),
                            _ => serde_json::Value::Null,
                        },
                        "decode",
                        "",
                    ),
                };
                let r = rt.call_method(&d0, method, vec![Value::json(j)])?;
                Ok(match r {
                    Value::Ctor(ref c) if &*c.c == "Ok" => r,
                    Value::Ctor(c) => {
                        let m = c.a.first().and_then(|m| m.as_str()).unwrap_or("not valid");
                        Value::ctor("Err", vec![crate::http::http_error(400, &format!("{prefix}{m}"))])
                    }
                    other => other,
                })
            }
            "List.sort" => {
                // Merge sort: stable, and each comparison may call user code.
                fn sort(v: &[Value], order: &dyn Fn(&Value, &Value) -> R<i32>) -> R<Vec<Value>> {
                    if v.len() <= 1 {
                        return Ok(v.to_vec());
                    }
                    let mid = v.len() >> 1;
                    let l = sort(&v[..mid], order)?;
                    let r = sort(&v[mid..], order)?;
                    let mut out = Vec::with_capacity(v.len());
                    let (mut i, mut j) = (0, 0);
                    while i < l.len() && j < r.len() {
                        if order(&r[j], &l[i])? < 0 {
                            out.push(r[j].clone());
                            j += 1;
                        } else {
                            out.push(l[i].clone());
                            i += 1;
                        }
                    }
                    out.extend_from_slice(&l[i..]);
                    out.extend_from_slice(&r[j..]);
                    Ok(out)
                }
                Ok(Value::list(sort(list(&x), &order)?))
            }
            "List.contains" => {
                let y = a.get(1).cloned().unwrap_or_default();
                for v in list(&x) {
                    if rt.call_method(&d0, "eq", vec![v.clone(), y.clone()])?.truthy() {
                        return Ok(Value::Bool(true));
                    }
                }
                Ok(Value::Bool(false))
            }
            "List.dedup" => {
                let mut out: Vec<Value> = Vec::new();
                for y in list(&x) {
                    let mut seen = false;
                    for z in &out {
                        if rt.call_method(&d0, "eq", vec![z.clone(), y.clone()])?.truthy() {
                            seen = true;
                        }
                    }
                    if !seen {
                        out.push(y.clone());
                    }
                }
                Ok(Value::list(out))
            }
            "List.max" | "List.min" => {
                let v = list(&x);
                let Some(first) = v.first() else { return Ok(Value::none()) };
                let mut best = first.clone();
                for y in &v[1..] {
                    let c = order(y, &best)?;
                    if (name == "List.max" && c > 0) || (name == "List.min" && c < 0) {
                        best = y.clone();
                    }
                }
                Ok(Value::some(best))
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
            let g = fast_of(name).unwrap();
            for a in &cases {
                let Some(Ok(want)) = pure(name, a) else { panic!("{name} is pure") };
                assert!(value_equals(&fast(g, a), &want), "{name} {a:?}");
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
