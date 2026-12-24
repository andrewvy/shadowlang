//! What a built-in's work costs in steps.
//!
//! A run may take a set number of steps, so that no request can hold a core for long. That only
//! works if a step is about the same amount of work everywhere. Ordinary code takes 8 to 50 ns a
//! step; calling a built-in is one step too, but the built-in may be given a megabyte. So a call
//! also pays for the data it goes through: [of] says how much, in units of about a nanosecond,
//! and every [STEP] units are one more step. Less than that is free, so calls on small values
//! take the steps they always took.
//!
//! Every argument counts that code can make long, the name of a header too:
//! `shadow-libs/tests/it/cost_of_arguments.rs` calls each built-in with each of them.
//!
//! A charge depends on the arguments and the answer alone, never on time, on memory or on who
//! else holds a value: the same call takes the same steps on every machine, compiled or not.
//!
//! What can only be known on the way is charged there: `==` (`Runtime::equal`), comparing,
//! sorting and decoding by a type's structure (structural.rs, ordered.rs), signatures and hashes
//! (crypto.rs), and native std functions (jets.rs). An effect is one step: it mostly waits for
//! something outside the run, and the time a request has covers that. One that the run does by
//! itself pays like the rest: random bytes, new keys, sealing and secrets are here, reading and
//! writing a picture's file is in images.rs.
//! `shadow-libs/tests/it/costs.rs` prints what a step of each built-in takes on your machine.

use crate::eval::{MAX_ENCODED, MAX_LIST};
use crate::items::BLOCK;
use crate::value::{Value, written_size};
use shadow_core::text::joins_cleanly;

/// The units of work one step stands for.
pub(crate) const STEP: usize = 64;
/// Making a key or a signature of `Signing`'s, or checking one: about this for each of the two schemes
/// it uses.
const SIGNATURE: usize = 1_500 * STEP;
/// Checking a signature that may be one of ECDSA, which takes longest but for RSA with a long key.
const CHECK: usize = 4_000 * STEP;
/// Starting a branch of a `Task` call: a stack of its own, and the switches to it and back.
pub(crate) const BRANCH: usize = 8 * STEP;

/// What a call of a built-in pays beside its own step.
#[derive(Clone, Copy, Default)]
pub(crate) struct Cost {
    /// Units its arguments show, charged before it runs.
    pub before: Option<fn(&[Value]) -> usize>,
    /// Units only its answer shows, charged once it is there.
    pub after: Option<fn(&Value) -> usize>,
}

// ---------- the size of things ----------

fn arg(a: &[Value], i: usize) -> &Value {
    a.get(i).unwrap_or(&Value::Unit)
}

fn text(a: &[Value], i: usize) -> &str {
    a.get(i).and_then(|v| v.as_str()).unwrap_or_default()
}

fn len(a: &[Value], i: usize) -> usize {
    a.get(i).and_then(|v| v.as_list()).map_or(0, |l| l.len())
}

fn int(a: &[Value], i: usize) -> i64 {
    a.get(i).and_then(|v| v.as_int()).unwrap_or(0)
}

fn bytes(a: &[Value], i: usize) -> usize {
    match a.get(i) {
        Some(Value::Bytes(b)) => b.len(),
        _ => 0,
    }
}

/// The text in a secret that the program holds itself.
fn hidden(a: &[Value], i: usize) -> &str {
    match a.get(i) {
        Some(Value::Secret(s)) => s.as_str().unwrap_or_default(),
        _ => "",
    }
}

/// What `each` says of the items of a list, together.
fn total<'a>(xs: impl IntoIterator<Item = &'a Value>, each: impl Fn(&Value) -> usize) -> usize {
    xs.into_iter().map(each).fold(0, usize::saturating_add)
}

/// How many entries one of a request's or response's maps or lists has.
fn entries(a: &[Value], i: usize, field: &str) -> usize {
    match a.get(i).and_then(|v| v.field(field)) {
        Some(Value::Obj(f)) => f.len(),
        Some(Value::List(l)) => l.len(),
        _ => 0,
    }
}

/// The length of the texts in one of a request's maps, or in one of its lists of pairs.
fn spelled(a: &[Value], field: &str) -> usize {
    let len = |v: &Value| v.as_str().map_or(0, str::len);
    match a.first().and_then(|r| r.field(field)) {
        Some(Value::Obj(f)) => f.iter().map(|(k, v)| k.len().saturating_add(len(v))).fold(0, usize::saturating_add),
        Some(Value::List(l)) => total(&**l, |kv| kv.as_list().map_or(0, |kv| total(kv, len))),
        _ => 0,
    }
}

/// The length of a request's or response's body.
fn body(a: &[Value], i: usize) -> usize {
    a.get(i).map_or(0, |v| crate::http::body_held(v).len())
}

// ---------- what going through them takes ----------

/// Bytes that are only moved.
const fn moved(n: usize) -> usize {
    n / 16
}

/// A text read as characters: in ASCII every byte is one, in any other text the edges of each
/// character have to be found.
pub(crate) fn chars(s: &str) -> usize {
    if s.is_ascii() { s.len() / 4 } else { s.len().saturating_mul(16) }
}

/// A text copied into a new one, which must be in normal form.
pub(crate) fn copied(s: &str) -> usize {
    if s.is_ascii() { s.len() / 4 } else { s.len().saturating_mul(4) }
}

/// A text of which each character is looked at, as in the name of a header, before it is copied.
const fn checked(s: &str) -> usize {
    s.len().saturating_mul(4)
}

/// A text or bytes that others are searched for: they are read first, to know how far to skip where
/// they aren't.
pub(crate) const fn sought(n: usize) -> usize {
    n.saturating_mul(4)
}

/// A URL taken apart, and the pairs in its query decoded.
fn url(s: &str) -> usize {
    let query = s.find('?').map_or(0, |at| s.len() - at);
    s.len().saturating_mul(16).saturating_add(query.saturating_mul(48))
}

/// Values of a list copied or read.
pub(crate) const fn items(n: usize) -> usize {
    n.saturating_mul(8)
}

/// Cutting a list of `n` values off another, joining it to one, or changing one of its values: a
/// block of them is copied, and the nodes above it are made anew (items.rs).
pub(crate) const fn cut(n: usize) -> usize {
    let blocks = n / BLOCK;
    if blocks == 0 { items(n) } else { items(BLOCK) + 128 * blocks.ilog2() as usize }
}

/// Finding a place in a sorted list of `n` values by halves, beside comparing them.
pub(crate) const fn halved(n: usize) -> usize {
    32 * (usize::BITS - n.leading_zeros()) as usize
}

/// Writing a value out as JSON, or reading it back from the value it was parsed to: a value that
/// is in it twice is written twice. One too large to write is no work, since the call that would
/// write it fails instead.
pub(crate) fn written(v: &Value) -> usize {
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| w.bytes.saturating_add(w.values.saturating_mul(64)))
}

/// Copying JSON, which holds its parts itself.
fn cloned(v: &Value) -> usize {
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| moved(w.bytes).saturating_add(w.values.saturating_mul(64)))
}

/// Writing a value as canonical JSON, whose keys are sorted, and hashing it.
fn digested(v: &Value) -> usize {
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| w.bytes.saturating_mul(2).saturating_add(w.values.saturating_mul(128)))
}

/// Writing a page or a part of one.
fn rendered(v: &Value) -> usize {
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| w.bytes / 2 + w.values.saturating_mul(8))
}

/// Records of two fields.
pub(crate) const fn pairs(n: usize) -> usize {
    n.saturating_mul(128)
}

/// Texts cut out of another.
pub(crate) const fn pieces(n: usize) -> usize {
    n.saturating_mul(16)
}

/// `n` copies of a text in one.
pub(crate) fn repeated(s: &str, n: usize) -> usize {
    let all = s.len().saturating_mul(n);
    if s.is_ascii() {
        all / 4
    } else {
        // Where a copy's end combines with the next one's start, the whole is put in normal form.
        all.saturating_mul(if joins_cleanly(s) { 4 } else { 16 })
    }
}

/// `a ++ b`.
fn joined(a: &str, b: &str) -> usize {
    let n = a.len() + b.len();
    // Where `b` starts with a mark that combines with what is before it, the whole text is
    // put in normal form again.
    if n < 4 || joins_cleanly(b) { moved(n) } else { n.saturating_mul(16) }
}

fn made(v: &Value) -> usize {
    v.as_str().map_or(0, copied)
}

/// Bytes read as a text.
fn as_text(v: &Value) -> usize {
    match v {
        Value::Bytes(b) if b.is_ascii() => b.len() / 4,
        Value::Bytes(b) => b.len().saturating_mul(4),
        _ => 0,
    }
}

/// The text inside a `Some`.
fn inside(v: &Value) -> usize {
    match v {
        Value::Ctor(c) => c.a.first().map_or(0, made),
        _ => 0,
    }
}

fn made_pieces(v: &Value) -> usize {
    v.as_list().map_or(0, |l| pieces(l.len()))
}

/// Texts each copied into a new one, in a list.
fn made_texts(v: &Value) -> usize {
    total(v.as_list().unwrap_or_default(), |t| made(t).saturating_add(32))
}

/// The body of a request or response made from a value.
fn made_body(v: &Value) -> usize {
    v.field("body").map_or(0, made)
}

/// One of a request's maps with an entry changed: the others are copied, though not their texts.
fn map(a: &[Value], field: &str) -> usize {
    entries(a, 0, field).saturating_mul(32)
}

/// The query that a request keeps as it was written, taken apart.
fn query_kept(a: &[Value]) -> usize {
    a.first().and_then(|r| r.field("querySent")).and_then(|q| q.as_str()).map_or(0, |q| q.len().saturating_mul(8))
}

/// A request's cookies, which are one header, taken apart.
fn cookies(a: &[Value]) -> usize {
    let header = a.first().and_then(|r| r.field("headers")).and_then(|h| h.field("cookie"));
    header.and_then(|c| c.as_str()).map_or(0, str::len).saturating_mul(8)
}

/// A response's headers read or copied, names and values.
fn headers(a: &[Value], field: &str) -> usize {
    total(a.first().and_then(|r| r.field(field)).and_then(|h| h.as_list()).unwrap_or_default(), |h| made_texts(h).saturating_add(64))
}

/// All the headers that a response has for code to read.
fn headers_read(a: &[Value]) -> usize {
    headers(a, "headers").saturating_add(headers(a, crate::http::THEIRS))
}

/// The value of a header that code sets. In some the words are looked at too, and an address is taken
/// apart.
fn header_value(name: &str, value: &str) -> usize {
    let each = match name.to_ascii_lowercase().as_str() {
        "location" => 16,
        "link" | "content-type" => 8,
        _ => 1,
    };
    copied(value).saturating_add(value.len().saturating_mul(each))
}

/// A list of sites or origins, each taken apart as a URL.
fn sites(v: Option<&Value>) -> usize {
    total(v.and_then(|l| l.as_list()).unwrap_or_default(), |s| s.as_str().map_or(0, str::len).saturating_mul(8).saturating_add(512))
}

/// A text compared with `n` others, of which only those as long as it are read.
pub(crate) const fn compared(s: &str, n: usize) -> usize {
    n.saturating_mul(moved(s.len()).saturating_add(8))
}

/// The sites that `Layer.securityHeaders` lets frame a page, written out for each answer.
pub(crate) fn framed_by(settings: &Value) -> usize {
    sites(settings.field("frameAncestors"))
}

/// An answer's headers, as a layer that may add its own goes through them.
pub(crate) fn headers_of(res: &Value) -> usize {
    headers(std::slice::from_ref(res), "headers")
}

/// The routes of a router, each made anew, with what `more` says of each.
fn routes(a: &[Value], i: usize, more: impl Fn(&Value) -> usize) -> usize {
    let of = a.get(i).and_then(|r| r.field("routes")).and_then(|l| l.as_list()).unwrap_or_default();
    total(of, |r| more(r).saturating_add(256))
}

/// A step put in front of the guards and layers that each route has.
fn stepped(a: &[Value], i: usize) -> usize {
    routes(a, i, |r| r.field("chain").and_then(|c| c.as_list()).map_or(0, |c| c.len().saturating_mul(32)))
}

/// A policy of `Router.cors`: its lists are read, and copied to each route.
fn cors(v: &Value) -> usize {
    sites(v.field("origins"))
        .saturating_add(v.field("methods").map_or(0, made_texts))
        .saturating_add(total(v.field("headers").and_then(|h| h.as_list()).unwrap_or_default(), |h| h.as_str().map_or(0, checked).saturating_add(64)))
}

/// The JSON a `Json.get` or `Json.at` took out of another, inside its `Some`.
fn taken(v: &Value) -> usize {
    match v {
        Value::Ctor(c) => c.a.first().map_or(0, cloned),
        _ => 0,
    }
}

/// Bytes hashed.
pub(crate) const fn hashed(n: usize) -> usize {
    n
}

/// Checking a signature written as JSON: a hybrid (`{"format": "all", "sigs": [..]}`) has parts, and a
/// passkey's (`signature`, in base64) is as long as its key if that is one of RSA.
fn signature(j: &serde_json::Value) -> usize {
    let one = |j: &serde_json::Value| {
        let bytes = j.get("signature").and_then(|s| s.as_str()).map_or(0, |s| s.len() / 4 * 3);
        CHECK.max((shadow_crypto::rsa_cost(bytes) as usize).saturating_mul(STEP))
    };
    match j.get("sigs").and_then(|s| s.as_array()) {
        Some(parts) => parts.iter().map(one).fold(0, usize::saturating_add),
        None => one(j),
    }
}

fn json(v: Option<&Value>) -> &serde_json::Value {
    match v {
        Some(Value::Json(j)) => j,
        _ => &serde_json::Value::Null,
    }
}

/// Checking a trust log: every signature in it, and reading and hashing its entries.
fn trust_log(a: &[Value], i: usize) -> usize {
    let entries = a.get(i).and_then(|v| v.as_list()).unwrap_or_default();
    let signatures = entries.iter().filter_map(|e| json(Some(e)).get("sigs")?.as_array()).flatten().map(signature).fold(0, usize::saturating_add);
    // Each entry is read, hashed and written out again for each signature.
    signatures.saturating_add(digested(arg(a, i)).saturating_mul(4))
}

const fn before(f: fn(&[Value]) -> usize) -> Cost {
    Cost { before: Some(f), after: None }
}

const fn after(f: fn(&Value) -> usize) -> Cost {
    Cost { before: None, after: Some(f) }
}

const fn both(b: fn(&[Value]) -> usize, a: fn(&Value) -> usize) -> Cost {
    Cost { before: Some(b), after: Some(a) }
}

/// What a call of the built-in `name` pays beside its own step. Nothing for one whose work
/// doesn't grow with what it is given, or that charges as it goes.
pub(crate) fn of(name: &str) -> Cost {
    match name {
        // ---------- texts ----------
        "++" => before(|a| joined(text(a, 0), text(a, 1))),
        "<" | "<=" | ">" | ">=" => before(|a| text(a, 0).len().min(text(a, 1).len()) / 4),
        "Text.length" | "Text.substring" | "Text.upper" | "Text.lower" => before(|a| chars(text(a, 0))),
        "Text.trim" => before(|a| chars(text(a, 0)).max(text(a, 0).len())),
        // One longer than the text isn't in it.
        "Text.contains" => before(|a| chars(text(a, 0)).saturating_add(sought(text(a, 1).len().min(text(a, 0).len())))),
        "Text.split" => both(|a| chars(text(a, 0)).saturating_add(sought(text(a, 1).len())), made_pieces),
        "Text.chars" | "Text.codePoints" => both(|a| chars(text(a, 0)), made_pieces),
        "Text.startsWith" => before(|a| {
            let (t, start) = (text(a, 0), text(a, 1));
            if t.starts_with(start) { chars(t) } else { moved(start.len()) }
        }),
        "Text.toInt" => before(|a| text(a, 0).len()),
        "Text.join" => both(|a| items(len(a, 0)), made),
        "Text.fromCodePoints" => both(|a| items(len(a, 0)) / 2, inside),

        // ---------- lists ----------
        // The block at the end is copied: half a full one, taking one call with another.
        "List.append" => before(|a| items(len(a, 0).min(BLOCK / 2))),
        "List.concat" => before(|a| match (len(a, 0), len(a, 1)) {
            (0, _) | (_, 0) => 0,
            (n, m) => cut(n) + cut(m),
        }),
        "List.reverse" => before(|a| items(len(a, 0))),
        "Field.then" => before(|a| items(len(a, 0) + len(a, 1))),
        "List.sum" => before(|a| len(a, 0)),
        "List.range" => before(|a| (int(a, 1).saturating_sub(int(a, 0))).clamp(0, MAX_LIST as i64) as usize * 4),
        // A step for each call of the function, whose own steps come on top.
        "List.map" | "List.filter" | "List.fold" => before(|a| len(a, 0).saturating_mul(STEP)),

        // ---------- bytes ----------
        "Bytes.fromText" => before(|a| moved(text(a, 0).len())),
        "Bytes.toText" => before(|a| a.first().map_or(0, as_text)),
        "Bytes.slice" => before(|a| moved(int(a, 2).saturating_sub(int(a, 1)).clamp(0, bytes(a, 0) as i64) as usize)),
        "Bytes.concat" => before(|a| moved(bytes(a, 0) + bytes(a, 1))),
        "Bytes.join" => before(|a| {
            let parts = a.first().and_then(|v| v.as_list()).unwrap_or_default();
            items(parts.len()).saturating_add(moved(parts.iter().map(|p| if let Value::Bytes(b) = p { b.len() } else { 0 }).sum()))
        }),
        "Bytes.fromList" => before(|a| len(a, 0).saturating_mul(2)),
        "Bytes.toList" => before(|a| bytes(a, 0).saturating_mul(16)),
        "Bytes.hex" => before(|a| bytes(a, 0).saturating_mul(4)),
        "Bytes.base64" => before(|a| bytes(a, 0)),
        "Bytes.find" => before(|a| bytes(a, 0).saturating_add(sought(bytes(a, 1)))),
        "Bytes.fromBase64" => before(|a| text(a, 0).len().saturating_mul(8)),

        // ---------- JSON ----------
        "Json.parse" => before(|a| text(a, 0).len().saturating_mul(8)),
        "Json.encode" => both(|a| written(arg(a, 0)), made),
        "Json.canonical" => both(|a| digested(arg(a, 0)), made),
        "Json.from" => before(|a| written(arg(a, 0))),
        "Field.cell" => before(|a| written(arg(a, 1))),
        "Response.json" => both(|a| written(arg(a, 1)), made_body),
        "Request.withJson" => both(|a| written(arg(a, 1)).saturating_add(map(a, "headers")), made_body),
        "Hash.of" => before(|a| digested(arg(a, 0))),
        "Island.of" => before(|a| written(arg(a, 3)).saturating_mul(2)),
        "Hash.matches" => before(|a| digested(arg(a, 1)).saturating_add(copied(text(a, 0)))),
        "Derived.of" => before(|a| digested(arg(a, 1))),
        "Json.without" => before(|a| cloned(arg(a, 0)).saturating_add(text(a, 1).len())),
        "Json.list" => before(|a| cloned(arg(a, 0))),
        "Json.object" => before(|a| written(arg(a, 0)).saturating_add(cloned(arg(a, 1)))),
        // They copy the part they answer with.
        "Json.get" => both(|a| text(a, 1).len(), taken),
        "Json.at" => after(taken),
        "Json.keys" => after(made_texts),
        "Json.text" => after(inside),

        // ---------- HTML ----------
        "Html.el" => before(|a| {
            let parts = (len(a, 1).saturating_mul(2)).saturating_add(len(a, 2)).saturating_mul(32);
            parts.saturating_add(checked(text(a, 0)))
        }),
        // What writes the value as text pays for that itself. A URL is looked at too, and so are the
        // words of `rel` and `as`.
        "Html.attr" => before(|a| {
            let value = match a.get(1) {
                Some(Value::Ctor(c)) => c.a.first().and_then(|v| v.as_str()).unwrap_or_default(),
                _ => text(a, 1),
            };
            let read = crate::html::URL_ATTRS.iter().chain(&["rel", "as"]).any(|n| text(a, 0).eq_ignore_ascii_case(n));
            checked(text(a, 0)).saturating_add(if read { checked(value) } else { copied(value) })
        }),
        "Html.fragment" => before(|a| len(a, 0).saturating_mul(32)),
        "Html.on" | "Html.onText" => before(|a| copied(text(a, 0))),
        "Html.render" => both(|a| rendered(arg(a, 0)), made),
        "Response.html" => before(|a| rendered(arg(a, 1)).saturating_mul(2)),
        "Live.app" | "Live.appWith" => before(|a| copied(text(a, 0))),

        // ---------- requests and responses ----------
        "Request.new" => before(|a| copied(text(a, 0)).saturating_mul(2).saturating_add(url(text(a, 1))).saturating_add(copied(text(a, 2)))),
        "Request.get" | "Request.post" | "Request.put" | "Request.patch" | "Request.delete" | "Request.head" => before(|a| url(text(a, 0))),
        "Origin.parse" => before(|a| text(a, 0).len().saturating_mul(16)),
        "Request.withBody" => before(|a| copied(text(a, 1))),
        "Request.withHeader" => before(|a| map(a, "headers").saturating_add(checked(text(a, 1))).saturating_add(header_value(text(a, 1), text(a, 2)))),
        "Request.withoutHeader" => before(|a| map(a, "headers").saturating_add(copied(text(a, 1)))),
        "Request.withParam" => before(|a| map(a, "params").saturating_add(copied(text(a, 1))).saturating_add(copied(text(a, 2)))),
        "Request.withQuery" => before(|a| {
            let named = copied(text(a, 1)).saturating_add(copied(text(a, 2))).saturating_mul(2);
            map(a, "query").saturating_add(query_kept(a)).saturating_add(named)
        }),
        "Request.withFormField" => before(|a| {
            let field = (text(a, 1).len().saturating_add(text(a, 2).len())).saturating_mul(8);
            map(a, "headers").saturating_add(body(a, 0).saturating_mul(4)).saturating_add(field)
        }),
        "Request.withFile" => before(|a| {
            let said = (1..4).map(|i| copied(text(a, i))).fold(0, usize::saturating_add);
            map(a, "files").saturating_add(text(a, 4).len().saturating_mul(4)).saturating_add(said)
        }),
        "Request.cookie" => before(|a| cookies(a).saturating_add(moved(text(a, 1).len()))),
        "Request.withCookie" | "Request.withoutCookie" => {
            before(|a| map(a, "headers").saturating_add(cookies(a)).saturating_add(copied(text(a, 1))).saturating_add(copied(text(a, 2))))
        }
        "Request.body" => before(|a| a.first().and_then(|r| r.field("body")).map_or(0, as_text)),
        "Request.bodyBytes" | "Response.bodyBytes" => before(|a| match a.first().and_then(|r| r.field("body")) {
            Some(Value::Bytes(_)) => 0,
            _ => moved(body(a, 0)),
        }),
        "Request.json" | "Request.decode" | "Response.decode" => before(|a| body(a, 0).saturating_mul(8)),
        "Request.form" | "Request.formAll" => before(|a| {
            let form = |kept: &str| entries(a, 0, kept).saturating_mul(64).saturating_add(moved(spelled(a, kept)));
            form("form").saturating_add(form("formAll")).saturating_add(body(a, 0).saturating_mul(8)).saturating_add(moved(text(a, 1).len()))
        }),
        "Request.files" | "Request.file" | "Request.fileBytes" => {
            before(|a| entries(a, 0, "files").saturating_mul(256).saturating_add(moved(text(a, 1).len())))
        }
        "Request.param" | "Request.query" | "Request.header" | "Request.need" | "Request.withClientIp" => before(|a| copied(text(a, 1))),
        "Request.withBytes" => before(|a| map(a, "headers").saturating_add(header_value("", text(a, 1)))),
        "Request.bearer" => after(inside),
        "Request.headerNames" => after(made_texts),
        "Request.queryAll" => before(|a| query_kept(a).saturating_add(moved(text(a, 1).len()))),
        "Request.decodeQuery" => {
            before(|a| entries(a, 0, "query").saturating_mul(128).saturating_add(spelled(a, "query")).saturating_add(query_kept(a).saturating_mul(2)))
        }
        "Response.ok"
        | "Response.created"
        | "HttpError.badRequest"
        | "HttpError.unauthorized"
        | "HttpError.forbidden"
        | "HttpError.notFound"
        | "HttpError.conflict" => before(|a| copied(text(a, 0))),
        "Response.text" | "HttpError.new" => before(|a| copied(text(a, 1))),
        // The message is written as JSON.
        "Response.badRequest" | "Response.unauthorized" | "Response.forbidden" | "Response.notFound" | "Response.conflict" => {
            before(|a| text(a, 0).len().saturating_mul(2).saturating_add(copied(text(a, 0))))
        }
        "Response.error" => before(|a| text(a, 1).len().saturating_mul(2).saturating_add(copied(text(a, 1)))),
        "Response.fromError" => before(|a| written(arg(a, 0))),
        "Response.redirect" => before(|a| header_value("location", text(a, 0))),
        "Response.redirectWith" => before(|a| header_value("location", text(a, 1))),
        "Response.bytes" | "Response.stream" | "Response.file" => before(|a| header_value("content-type", text(a, 1))),
        "Response.withHeader" => before(|a| headers(a, "headers").saturating_add(checked(text(a, 1))).saturating_add(header_value(text(a, 1), text(a, 2)))),
        "Response.withCookie" | "Response.withCookieFor" | "Response.withCookieOpts" | "Response.expireCookie" => {
            before(|a| headers(a, "headers").saturating_add(checked(text(a, 1))).saturating_add(checked(text(a, 2))))
        }
        "Response.withoutCookie" => before(|a| headers(a, "headers").saturating_add(moved(text(a, 1).len()))),
        "Response.headerNames" => both(headers_read, made_texts),
        "Response.header" => before(|a| headers_read(a).saturating_add(copied(text(a, 1)))),
        "Response.headerValues" => both(|a| headers_read(a).saturating_add(copied(text(a, 1))), made_texts),
        "EventDecoder.feed" => before(|a| {
            let kept = a.first().map_or(0, |d| {
                let pending = if let Some(Value::Bytes(b)) = d.field("pending") { b.len() } else { 0 };
                pending + d.field("data").and_then(|t| t.as_str()).map_or(0, str::len)
            });
            (kept + bytes(a, 1)).saturating_mul(8)
        }),

        // ---------- routers ----------
        "Route.get" | "Route.post" | "Route.put" | "Route.patch" | "Route.delete" | "Route.any" => before(|a| checked(text(a, 0))),
        "Layer.sameOrigin" => before(|a| sites(a.first())),
        "Layer.requireHeader" => before(|a| checked(text(a, 0)).saturating_add(copied(text(a, 1)))),
        "Layer.securityHeaders" => before(|a| sites(arg(a, 0).field("frameAncestors"))),
        "Router.nest" => before(|a| {
            let prefix = text(a, 0);
            let joined = |r: &Value| copied(prefix).saturating_add(r.field("pattern").map_or(0, made));
            prefix.len().saturating_mul(8).saturating_add(routes(a, 1, joined))
        }),
        "Route.with" => before(|a| stepped(a, 1)),
        "Router.layer" => before(|a| stepped(a, 0)),
        // It puts the routes together as a promote does, and then looks for the one to run.
        "Router.handle" => before(|a| stepped(a, 0).saturating_mul(4)),
        "Router.limit" | "Router.fallback" => before(|a| routes(a, 0, |_| 0)),
        "Router.cors" => before(|a| cors(arg(a, 1)).saturating_add(routes(a, 0, |_| 0))),
        // Each route has a list of its own, with those that a router inside named.
        "Router.images" => before(|a| {
            let named = made_texts(arg(a, 1));
            sites(a.get(1)).saturating_add(routes(a, 0, |r| r.field("images").map_or(0, made_texts).saturating_add(named).saturating_mul(2)))
        }),
        "Router.merge" => before(|a| (entries(a, 0, "routes") + entries(a, 1, "routes")).saturating_mul(64)),
        "Router.routes" | "Router.all" => both(
            |a| len(a, 0).saturating_mul(32),
            |v| match v.field("routes") {
                Some(Value::List(l)) => l.len().saturating_mul(64),
                _ => 0,
            },
        ),

        // ---------- the path to a field ----------
        "Field.get" | "Field.set" | "Field.update" | "Field.attach" => before(|a| items(len(a, 0))),

        // ---------- secrets and signatures ----------
        "Auth.basic" | "Auth.query" => before(|a| copied(text(a, 0))),
        "Auth.header" => before(|a| checked(text(a, 0))),
        "Secret.equals" => before(|a| hidden(a, 0).len().saturating_add(text(a, 1).len()) / 4),
        "Secret.pick" => before(|a| hidden(a, 0).len().saturating_mul(8).saturating_add(text(a, 1).len())),
        "Signing.publicKey" => before(|a| (2 * SIGNATURE).saturating_add(checked(hidden(a, 0)))),
        // A hybrid key signs and checks twice, over the message each time.
        "Signing.sign" => before(|a| (4 * SIGNATURE).saturating_add(checked(hidden(a, 0))).saturating_add(hashed(bytes(a, 1)).saturating_mul(8))),
        "Signing.verify" => before(|a| {
            let read = checked(text(a, 0)).saturating_add(checked(text(a, 2)));
            (2 * SIGNATURE).saturating_add(read).saturating_add(hashed(bytes(a, 1)).saturating_mul(8))
        }),
        "Signing.sshsig" => before(|a| {
            let read = checked(hidden(a, 0)).saturating_add(checked(text(a, 2)));
            SIGNATURE.saturating_add(read).saturating_add(hashed(bytes(a, 1)).saturating_mul(4))
        }),
        "Sshsig.verify" => before(|a| {
            let read = text(a, 0).len().saturating_mul(8).saturating_add(checked(text(a, 2))).saturating_add(checked(text(a, 3)));
            CHECK.saturating_add(read).saturating_add(hashed(bytes(a, 1)).saturating_mul(4))
        }),
        "Trust.verify" => before(|a| trust_log(a, 0)),
        "Trust.checkSig" => before(|a| {
            let signed = (digested(arg(a, 2)).saturating_add(digested(arg(a, 4)))).saturating_mul(4);
            trust_log(a, 0).saturating_add(signature(json(a.get(4)))).saturating_add(signed)
        }),
        "Records.verify" => before(|a| {
            let sig = json(a.first()).get("sig").map_or(CHECK, signature);
            trust_log(a, 1).saturating_add(sig).saturating_add(digested(arg(a, 0)).saturating_mul(4))
        }),
        "Records.keyPath" | "Records.hash" => before(|a| digested(arg(a, 0)).saturating_mul(2)),
        // Effects that wait for nothing: the run does them itself.
        "Random.bytes" => before(|a| usize::try_from(int(a, 0)).unwrap_or(0).min(crate::handlers::MAX_RANDOM_BYTES as usize) / 2 * 5),
        "Signing.newKey" => before(|_| SIGNATURE / 5),
        "Seal.seal" => before(|a| text(a, 0).len().saturating_add(hidden(a, 1).len()).saturating_mul(3)),
        "Seal.open" => before(|a| text(a, 0).len().saturating_add(text(a, 1).len()).saturating_mul(3)),
        "Secrets.hmac" => before(crate::crypto::work_of_hmac),
        "Secrets.deriveHmac" => before(crate::crypto::work_of_derive),
        "Image.crop" => before(crate::images::work_of_crop),
        "Image.resize@1" => before(crate::images::work_of_resize),
        "Secrets.hmacSha256" | "Secrets.matches" => before(|a| hashed(hidden(a, 0).len().saturating_add(text(a, 1).len()))),
        _ => Cost::default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shadow_core::ast::Type;
    use shadow_lang::core::{builtin, tables};

    /// They take about as long whatever the size of what they are given: they keep it as it is,
    /// or read a part of it that has a size of its own.
    const STEADY: &str = "
        List.length List.isEmpty List.get
        Option.withDefault Option.isSome Option.map Option.andThen Secret.wrap
        Bytes.size Bytes.get Bytes.readInt Bytes.readUint
        Json.int Json.bool Json.isNull
        Html.text Html.page Html.map Html.static
        Sub.topic Sub.every Sub.task
        Request.method Request.path Request.clientIp Request.id Request.withTimeout Request.withAuth
        Response.status Response.body Response.isOk Response.events Response.namedEvents
        Response.socket Response.binarySocket Response.socketWith Response.binarySocketWith
        Auth.bearer Field.path Field.values Table.ref
        Asset.url Asset.size Asset.mediaType Asset.sha256 Asset.width Asset.height Asset.fromFile
        Derived.key Derived.url Image.width Image.height";

    /// They charge as they go.
    const COUNTING: &str = "
        == != List.sort List.contains List.dedup List.max List.min
        Text.of Html.of Json.decode Field.attributes
        Task.all Task.map Task.mapUpTo Task.race
        Crypto.hash Crypto.hmac Crypto.verify Crypto.checkKey Crypto.equal Crypto.pbkdf2
        Layer.etag Layer.requestId";

    /// Whether a value of this type can be of any size.
    fn any_size(t: &Type) -> bool {
        match t {
            Type::Int | Type::Bool | Type::Unit | Type::Never | Type::Fn { .. } => false,
            Type::Option { a } => any_size(a),
            _ => true,
        }
    }

    #[test]
    fn a_signature_costs_what_its_key_does() {
        let of = |j: serde_json::Value| signature(&j) / STEP;
        let passkey = |bytes: usize| serde_json::json!({ "format": "webauthn", "signature": "A".repeat(bytes.div_ceil(3) * 4) });
        // ECDSA's are 70 to 72 bytes, those of RSA as long as the key.
        assert_eq!([72, 256, 512, 1024].map(|n| of(passkey(n))), [4_000, 4_000, 10_534, 42_123]);
        let ssh = serde_json::json!({ "format": "sshsig", "sig": "A" });
        assert_eq!((of(ssh.clone()), of(serde_json::json!({ "format": "all", "sigs": [ssh.clone(), ssh] }))), (4_000, 8_000));
    }

    #[test]
    fn each_builtin_given_data_says_what_that_costs() {
        let (steady, counting): (Vec<_>, Vec<_>) = (STEADY.split_whitespace().collect(), COUNTING.split_whitespace().collect());
        for name in steady.iter().chain(&counting) {
            assert!(builtin(name).is_some(), "no built-in {name}");
        }
        for (name, b) in &tables().builtins {
            let Type::Fn { params, eff, .. } = &b.sig else { continue };
            let effect = eff.iter().any(|e| !e.starts_with('$'));
            let cost = of(name);
            let priced = cost.before.is_some() || cost.after.is_some();
            let said = usize::from(priced) + steady.iter().chain(&counting).filter(|n| *n == name).count();
            let due = !effect && params.iter().any(any_size);
            assert!(said == 1 || (said == 0 && !due), "{name}: say once what a call costs (here in `of`, or in one of this test's lists), not {said} times");
        }
    }
}
