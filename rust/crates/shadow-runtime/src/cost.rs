//! What a built-in's work costs in steps.
//!
//! A run may take a set number of steps, so that no request can hold a core for long. That only
//! works if a step is about the same amount of work everywhere. Ordinary code takes 8 to 50 ns a
//! step; calling a built-in is one step too, but the built-in may be given a megabyte. So a call
//! also pays for the data it goes through: [of] says how much, in units of about a nanosecond,
//! and every [STEP] units are one more step. Less than that is free, so calls on small values
//! take the steps they always took.
//!
//! A charge depends on the arguments and the answer alone, never on time, on memory or on who
//! else holds a value: the same call takes the same steps on every machine, compiled or not.
//!
//! What can only be known on the way is charged there: `==` (`Runtime::equal`), comparing,
//! sorting and decoding by a type's structure (structural.rs, ordered.rs), signatures and hashes
//! (crypto.rs), and native std functions (jets.rs). An effect is one step: it mostly waits for
//! something outside the run, and the time a request has covers that. Reading and writing a
//! picture's file also pays for its size (images.rs).
//! `shadow-libs/tests/it/costs.rs` prints what a step of each built-in takes on your machine.

use crate::eval::{MAX_ENCODED, MAX_LIST};
use crate::items::BLOCK;
use crate::value::{Value, written_size};
use shadow_core::text::joins_cleanly;

/// The units of work one step stands for.
pub(crate) const STEP: usize = 64;
/// Checking or making a signature, whatever the scheme.
const SIGNATURE: usize = 1_500 * STEP;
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

/// How many entries one of a request's or response's maps or lists has.
fn entries(a: &[Value], i: usize, field: &str) -> usize {
    match a.get(i).and_then(|v| v.field(field)) {
        Some(Value::Obj(f)) => f.len(),
        Some(Value::List(l)) => l.len(),
        _ => 0,
    }
}

/// How many headers a response has for code to read.
fn headers_read(a: &[Value]) -> usize {
    entries(a, 0, "headers").saturating_add(entries(a, 0, crate::http::THEIRS))
}

/// The length of a request's or response's body.
fn body(a: &[Value], i: usize) -> usize {
    match a.get(i) {
        Some(v) => v.field("body").and_then(|b| b.as_str()).map_or(0, str::len),
        None => 0,
    }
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
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| moved(w.bytes).saturating_add(w.values.saturating_mul(32)))
}

/// Hashing a value written as canonical JSON.
fn digested(v: &Value) -> usize {
    written_size(v, MAX_ENCODED, usize::MAX).map_or(0, |w| w.bytes.saturating_mul(2).saturating_add(w.values.saturating_mul(64)))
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

/// Checking a signature written as JSON: a hybrid (`{"format": "all", "sigs": [..]}`) has parts.
fn signature(j: &serde_json::Value) -> usize {
    j.get("sigs").and_then(|s| s.as_array()).map_or(1, Vec::len).saturating_mul(SIGNATURE)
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
        "Text.length" | "Text.trim" | "Text.substring" | "Text.contains" | "Text.upper" | "Text.lower" => before(|a| chars(text(a, 0))),
        "Text.split" | "Text.chars" | "Text.codePoints" => both(|a| chars(text(a, 0)), made_pieces),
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
        "Bytes.toText" => before(|a| match a.first() {
            Some(Value::Bytes(b)) if b.is_ascii() => b.len() / 4,
            Some(Value::Bytes(b)) => b.len().saturating_mul(4),
            _ => 0,
        }),
        "Bytes.slice" => before(|a| moved(int(a, 2).saturating_sub(int(a, 1)).clamp(0, bytes(a, 0) as i64) as usize)),
        "Bytes.concat" => before(|a| moved(bytes(a, 0) + bytes(a, 1))),
        "Bytes.join" => before(|a| {
            let parts = a.first().and_then(|v| v.as_list()).unwrap_or_default();
            items(parts.len()).saturating_add(moved(parts.iter().map(|p| if let Value::Bytes(b) = p { b.len() } else { 0 }).sum()))
        }),
        "Bytes.fromList" => before(|a| len(a, 0).saturating_mul(2)),
        "Bytes.toList" | "Bytes.hex" => before(|a| bytes(a, 0).saturating_mul(4)),
        "Bytes.base64" | "Bytes.find" => before(|a| bytes(a, 0)),
        "Bytes.fromBase64" => before(|a| text(a, 0).len().saturating_mul(8)),

        // ---------- JSON ----------
        "Json.parse" => before(|a| text(a, 0).len().saturating_mul(8)),
        "Json.encode" | "Json.from" | "Json.canonical" => before(|a| written(arg(a, 0))),
        "Response.json" | "Request.withJson" | "Field.cell" => before(|a| written(arg(a, 1))),
        "Hash.of" => before(|a| digested(arg(a, 0))),
        "Island.of" => before(|a| written(arg(a, 3)).saturating_mul(2)),
        "Hash.matches" | "Derived.of" => before(|a| digested(arg(a, 1))),
        "Json.without" | "Json.list" => before(|a| cloned(arg(a, 0))),
        "Json.object" => before(|a| cloned(arg(a, 0)).saturating_add(cloned(arg(a, 1)))),
        // They copy the part they answer with.
        "Json.get" | "Json.at" => after(taken),
        "Json.keys" => after(|v| v.as_list().map_or(0, |l| l.len().saturating_mul(32))),
        "Json.text" => after(taken),

        // ---------- HTML ----------
        "Html.el" => before(|a| (len(a, 1).saturating_mul(2)).saturating_add(len(a, 2)).saturating_mul(32)),
        "Html.fragment" => before(|a| len(a, 0).saturating_mul(32)),
        "Html.on" | "Html.onText" => before(|a| copied(text(a, 0))),
        "Html.render" => both(|a| rendered(arg(a, 0)), made),
        "Response.html" => before(|a| rendered(arg(a, 1)).saturating_mul(2)),

        // ---------- requests and responses ----------
        "Request.new" => before(|a| (text(a, 1).len().saturating_mul(16)).saturating_add(copied(text(a, 2)))),
        "Request.get" | "Request.post" | "Request.put" | "Request.patch" | "Request.delete" | "Request.head" | "Origin.parse" => {
            before(|a| text(a, 0).len().saturating_mul(16))
        }
        "Request.withBody" => before(|a| copied(text(a, 1))),
        "Request.withHeader" | "Request.withoutHeader" => before(|a| (entries(a, 0, "headers").saturating_mul(16)).saturating_add(copied(text(a, 2)))),
        "Request.withParam" => before(|a| (entries(a, 0, "params").saturating_mul(16)).saturating_add(copied(text(a, 2)))),
        "Request.withQuery" => before(|a| {
            (entries(a, 0, "query").saturating_add(entries(a, 0, "queryAll").saturating_mul(4))).saturating_mul(16).saturating_add(copied(text(a, 2)))
        }),
        "Request.withFormField" => before(|a| (body(a, 0).saturating_mul(4)).saturating_add(text(a, 2).len().saturating_mul(8))),
        "Request.withFile" => before(|a| (text(a, 4).len().saturating_mul(4)).saturating_add(items(entries(a, 0, "files")))),
        "Request.withCookie" | "Request.withoutCookie" | "Request.cookie" => before(|a| {
            let cookies = a.first().and_then(|r| r.field("headers")).and_then(|h| h.field("cookie")).and_then(|c| c.as_str()).map_or(0, str::len);
            (cookies.saturating_mul(8)).saturating_add(copied(text(a, 2)))
        }),
        "Request.bodyBytes" | "Response.bodyBytes" => before(|a| moved(body(a, 0))),
        "Request.json" | "Request.decode" | "Response.decode" => before(|a| body(a, 0).saturating_mul(8)),
        "Request.form" => before(|a| (entries(a, 0, "form").saturating_mul(64)).saturating_add(body(a, 0).saturating_mul(8))),
        "Request.files" | "Request.file" | "Request.fileBytes" => before(|a| entries(a, 0, "files").saturating_mul(256)),
        "Request.param" | "Request.query" | "Request.header" | "Request.need" | "Request.withClientIp" | "Request.withBytes" => before(|a| copied(text(a, 1))),
        "Request.bearer" => after(inside),
        "Request.headerNames" => before(|a| entries(a, 0, "headers").saturating_mul(32)),
        "Request.queryAll" => before(|a| entries(a, 0, "queryAll").saturating_mul(64)),
        "Request.decodeQuery" => before(|a| entries(a, 0, "query").saturating_mul(128)),
        "Response.ok"
        | "Response.created"
        | "Response.badRequest"
        | "Response.unauthorized"
        | "Response.forbidden"
        | "Response.notFound"
        | "Response.conflict"
        | "Response.redirect"
        | "HttpError.badRequest"
        | "HttpError.unauthorized"
        | "HttpError.forbidden"
        | "HttpError.notFound"
        | "HttpError.conflict" => before(|a| copied(text(a, 0))),
        "Response.text" | "Response.error" | "HttpError.new" | "Response.redirectWith" | "Response.bytes" | "Response.stream" => before(|a| copied(text(a, 1))),
        "Response.fromError" => before(|a| written(arg(a, 0))),
        "Response.withHeader"
        | "Response.withCookie"
        | "Response.withCookieFor"
        | "Response.withCookieOpts"
        | "Response.expireCookie"
        | "Response.withoutCookie" => before(|a| (entries(a, 0, "headers").saturating_mul(128)).saturating_add(copied(text(a, 2)))),
        "Response.headerNames" => before(|a| headers_read(a).saturating_mul(128)),
        "Response.header" | "Response.headerValues" => before(|a| headers_read(a).saturating_mul(32)),
        "EventDecoder.feed" => before(|a| {
            let kept = a.first().map_or(0, |d| {
                let pending = if let Some(Value::Bytes(b)) = d.field("pending") { b.len() } else { 0 };
                pending + d.field("data").and_then(|t| t.as_str()).map_or(0, str::len)
            });
            (kept + bytes(a, 1)).saturating_mul(8)
        }),

        // ---------- routers ----------
        "Route.get" | "Route.post" | "Route.put" | "Route.patch" | "Route.delete" | "Route.any" => before(|a| text(a, 0).len().saturating_mul(4)),
        "Layer.sameOrigin" => before(|a| len(a, 0).saturating_mul(512)),
        "Layer.requireHeader" => before(|a| copied(text(a, 0)) + copied(text(a, 1))),
        "Router.nest" | "Route.with" => before(|a| entries(a, 1, "routes").saturating_mul(256)),
        "Router.layer" | "Router.limit" | "Router.cors" | "Router.images" | "Router.fallback" => before(|a| entries(a, 0, "routes").saturating_mul(256)),
        "Router.merge" => before(|a| (entries(a, 0, "routes") + entries(a, 1, "routes")).saturating_mul(16)),
        "Router.routes" | "Router.all" => after(|v| match v.field("routes") {
            Some(Value::List(l)) => l.len().saturating_mul(16),
            _ => 0,
        }),

        // ---------- secrets and signatures ----------
        "Auth.basic" | "Auth.header" | "Auth.query" => before(|a| copied(text(a, 0))),
        "Secret.equals" => before(|a| text(a, 1).len() / 4),
        "Secret.pick" => before(|a| match a.first() {
            Some(Value::Secret(s)) => s.as_str().map_or(0, str::len).saturating_mul(8),
            _ => 0,
        }),
        "Signing.publicKey" => before(|_| 2 * SIGNATURE),
        // A hybrid key signs and checks twice, over the message each time.
        "Signing.sign" => before(|a| (4 * SIGNATURE).saturating_add(hashed(bytes(a, 1)).saturating_mul(8))),
        "Signing.verify" => before(|a| (2 * SIGNATURE).saturating_add(hashed(bytes(a, 1)).saturating_mul(8))),
        "Signing.sshsig" | "Sshsig.verify" => before(|a| {
            let armored = text(a, 0).len().saturating_mul(8);
            SIGNATURE.saturating_add(armored).saturating_add(hashed(bytes(a, 1)).saturating_mul(4))
        }),
        "Trust.verify" => before(|a| trust_log(a, 0)),
        "Trust.checkSig" => before(|a| {
            let signed = (digested(arg(a, 2)).saturating_add(digested(arg(a, 4)))).saturating_mul(4);
            trust_log(a, 0).saturating_add(signature(json(a.get(4)))).saturating_add(signed)
        }),
        "Records.verify" => before(|a| {
            let sig = json(a.first()).get("sig").map_or(SIGNATURE, signature);
            trust_log(a, 1).saturating_add(sig).saturating_add(digested(arg(a, 0)).saturating_mul(4))
        }),
        "Records.keyPath" | "Records.hash" => before(|a| digested(arg(a, 0)).saturating_mul(2)),
        // Effects the run does itself, with a secret it may not see.
        "Secrets.hmac" => before(|a| hashed(bytes(a, 2)).saturating_add(crate::crypto::work_of_recipes(arg(a, 1)))),
        "Secrets.deriveHmac" => before(crate::crypto::work_of_derive),
        "Image.crop" => before(crate::images::work_of_crop),
        "Image.resize@1" => before(crate::images::work_of_resize),
        "Secrets.hmacSha256" | "Secrets.matches" => before(|a| hashed(text(a, 1).len())),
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
        Live.app Live.appWith Sub.topic Sub.every Sub.task
        Request.method Request.path Request.body Request.clientIp Request.id Request.withTimeout Request.withAuth
        Response.status Response.body Response.isOk Response.file Response.events Response.namedEvents
        Response.socket Response.binarySocket Response.socketWith Response.binarySocketWith
        Auth.bearer Layer.requestId Layer.securityHeaders
        Field.get Field.set Field.update Field.path Field.values Field.attach Table.ref
        Asset.url Asset.size Asset.mediaType Asset.sha256 Asset.width Asset.height Asset.fromFile
        Derived.key Derived.url Image.width Image.height";

    /// They charge as they go.
    const COUNTING: &str = "
        == != List.sort List.contains List.dedup List.max List.min
        Text.of Html.of Html.attr Json.decode Field.attributes
        Task.all Task.map Task.mapUpTo Task.race
        Crypto.hash Crypto.hmac Crypto.verify Crypto.checkKey Crypto.equal Crypto.pbkdf2
        Layer.etag";

    /// Whether a value of this type can be of any size.
    fn any_size(t: &Type) -> bool {
        match t {
            Type::Int | Type::Bool | Type::Unit | Type::Never | Type::Fn { .. } => false,
            Type::Option { a } => any_size(a),
            _ => true,
        }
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
