//! HTTP values: requests, responses and JSON, as plain data. Everything here is pure.
//!
//! A Request is `{$:"req", method, path, params, query, headers, body, form?, files?}`
//! and a Response `{$:"resp", status, headers: [[name, value]], body, file?, stream?}`.

use crate::eval::{Error, R, encodable, fail};
use crate::html::{is_page_policy, page_headers};
use crate::receive::{STREAMED, whole_body};
use crate::value::*;
use percent_encoding::{AsciiSet, CONTROLS, percent_decode, percent_decode_str, percent_encode, utf8_percent_encode};
use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use sha2::{Digest, Sha256};
use shadow_core::ast::Type;
use shadow_core::text::counted;
use shadow_lang::core::{in_options, is_builtin_typedef};
use shadow_lang::lexer::EARLY_LINKS;
use std::cell::Cell;
use std::collections::HashSet;
use std::fmt;
use std::sync::Arc;

const RESERVED_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "upgrade",
    "trailer",
    "te",
    "date",
    "server",
    "content-security-policy",
    "content-security-policy-report-only",
    "x-content-type-options",
];

/// Headers that have browsers turn to another site, which the policy of a page doesn't cover, and for what.
const ELSEWHERE_HEADERS: [(&str, &str); 6] = [
    ("alt-svc", "has browsers connect to another server"),
    ("nel", REPORTS),
    ("report-to", REPORTS),
    ("reporting-endpoints", REPORTS),
    ("speculation-rules", "has browsers load other pages early"),
    ("x-dns-prefetch-control", "has browsers look up the sites that links lead to"),
];
const REPORTS: &str = "has browsers report on the app's pages to any address";

/// What an answer that isn't a page is sent with. Opened in a tab it loads nothing from another site, whatever its headers
/// (`Link`) or its body (a playlist) name.
const PLAIN_POLICY: &str = "default-src 'self'; style-src 'unsafe-inline'";
/// The policy of a document that runs nothing and loads nothing.
pub const SEALED_POLICY: &str = "sandbox; default-src 'none'; style-src 'unsafe-inline'";

/// On a response that is another server's word, passed on as it came (`Http.forward`, CodeStore): its pages are its own.
pub const PASSED_ON: &str = "passedOn";
/// In what another server answered to `Http.read` or `Http.send`: those of its headers that code can't set. Code reads them
/// like the others, but an app that answers with this response doesn't say them.
pub(crate) const THEIRS: &str = "theirs";

fn is_token(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(c))
}

/// Types a browser would run as a page or script, or whose parts may be one: served as downloads, never inline.
fn active_type(t: &str) -> bool {
    let t = t.to_lowercase();
    ["html", "xml", "xsl", "svg", "javascript", "ecmascript", "multipart/"].iter().any(|x| t.contains(x))
}

/// The type of a body that code wrote. A page is made with markup, which escapes what goes in.
fn check_type(value: &str) -> R<()> {
    check_header("content-type", value, true)
}

pub fn check_header(name: &str, value: &str, for_response: bool) -> R<()> {
    if !is_token(name) {
        return fail("runtime", format!("bad header name {}", quote(name)));
    }
    if value.contains(['\r', '\n', '\0']) {
        return fail("runtime", format!("header {name} contains a line break; refusing it (header injection)"));
    }
    if let Some(c) = value.chars().find(|c| c.is_ascii_control() && *c != '\t') {
        return fail("runtime", format!("header {name} contains {c:?}, a control character that no header can have"));
    }
    if for_response {
        let n = name.to_lowercase();
        if RESERVED_HEADERS.contains(&n.as_str()) || n.starts_with("x-shadow-") {
            return fail("runtime", format!("header {name} is set by the server, not by code"));
        }
        if n.starts_with("access-control-") {
            return fail("runtime", format!("header {name} says what other sites may do: that is a setting of the route, `Router.cors`, which a review shows"));
        }
        let harmless = n == "x-dns-prefetch-control" && value.trim().eq_ignore_ascii_case("off");
        if let Some((_, what)) = ELSEWHERE_HEADERS.iter().find(|(h, _)| *h == n && !harmless) {
            return fail("runtime", format!("header {name} {what}, which the policy of a page doesn't cover"));
        }
        if n == "link" {
            // As for `rel` and `as` in markup. Here they may be quoted, and characters in them escaped.
            let said = value.replace(['\\', '"'], "").to_lowercase();
            let script = said.split_whitespace().collect::<String>().contains("as=script").then_some("as=script");
            if let Some(word) = EARLY_LINKS.into_iter().find(|w| said.contains(w)).or(script) {
                let why = "has browsers turn to another site early, which the policy of a page doesn't cover";
                return fail("runtime", format!("header {name} says {word}, which {why}"));
            }
        }
        if n == "content-type" && value.to_lowercase().contains("html") {
            return fail(
                "runtime",
                format!("content type {value} would let the body run script: make pages with markup and Response.html, and send files with Response.file"),
            );
        }
    }
    Ok(())
}

/// What an address has to say with a `%`. One that is there already says such a thing.
const NOT_IN_AN_ADDRESS: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b'<').add(b'>').add(b'\\').add(b'^').add(b'`').add(b'{').add(b'|').add(b'}');

/// Where an answer sends the one who asked. A path of this site begins with a slash. One that browsers read as another site,
/// such as `//example.com`, is refused: a path that is put together from a request can become that.
fn location(to: &str) -> R<String> {
    check_header("location", to, false)?;
    let to = to.trim_matches([' ', '\t']);
    let here = url::Url::parse("http://here.invalid").expect("an address");
    if to.starts_with(['/', '\\']) && here.join(to).map_or(true, |there| there.host() != here.host()) {
        let says = format!("a redirect to {} would lead to another site: a path begins with one slash, and another site's address with https://", quote(to));
        return fail("runtime", says);
    }
    Ok(utf8_percent_encode(to, NOT_IN_AN_ADDRESS).to_string())
}

/// What another server answered, for code to read.
pub fn answered(status: i64, headers: Vec<(String, String)>, body: &str, mut extra: Vec<(&str, Value)>) -> Value {
    let (sayable, theirs): (Vec<_>, Vec<_>) = headers.into_iter().partition(|(k, v)| k == "content-type" || check_header(k, v, true).is_ok());
    if !theirs.is_empty() {
        extra.push((THEIRS, Value::list(theirs.iter().map(|(k, v)| pair(k, v)).collect())));
    }
    resp(status, sayable.iter().map(|(k, v)| (k.as_str(), v.clone())).collect(), body, extra)
}

/// The headers that a response goes out with: those it has, and for an answer that isn't a page a policy of its own. One
/// that a browser would run is a download.
pub fn leaving(r: &Value) -> Vec<(String, String)> {
    const POLICY: &str = "content-security-policy";
    let mut hs = headers_of(r);
    let nothing_shown = matches!(r.field("status"), Some(Value::Int(101 | 204 | 304)));
    if nothing_shown || r.field(PASSED_ON).is_some() || hs.iter().any(|(k, v)| k == POLICY && is_page_policy(v)) {
        return hs;
    }
    let runs = hs.iter().any(|(k, v)| k == "content-type" && active_type(v));
    if runs {
        let named = hs.iter().find(|(k, _)| k == "content-disposition").and_then(|(_, v)| v.split_once(';')).map(|(_, rest)| rest.trim().to_string());
        hs.retain(|(k, _)| k != "content-disposition");
        hs.push(("content-disposition".into(), named.map_or("attachment".into(), |n| format!("attachment; {n}"))));
    }
    hs.push((POLICY.into(), if runs { SEALED_POLICY } else { PLAIN_POLICY }.into()));
    hs
}

pub fn check_status(s: &Value) -> R<i64> {
    match s {
        // One below 200 only says that the answer is still to come.
        Value::Int(n) if (200..=599).contains(n) => Ok(*n),
        other => fail("runtime", format!("a response has a status from 200 to 599, not {}", crate::structural::js_string(other))),
    }
}

fn pair(k: &str, v: &str) -> Value {
    Value::list(vec![Value::text(k), Value::text(v)])
}

/// A response value.
pub fn resp(status: i64, headers: Vec<(&str, String)>, body: &str, extra: Vec<(&str, Value)>) -> Value {
    let mut f = Fields::new();
    f.insert("$".into(), Value::text("resp"));
    f.insert("status".into(), Value::Int(status));
    f.insert("headers".into(), Value::list(headers.iter().map(|(k, v)| pair(k, v)).collect()));
    f.insert("body".into(), Value::text(body));
    for (k, v) in extra {
        f.insert(k.into(), v);
    }
    Value::obj(f)
}

pub fn response(status: &Value, body: &str, content_type: &str) -> R<Value> {
    let s = check_status(status)?;
    Ok(resp(s, vec![("content-type", content_type.to_string())], body, vec![]))
}

/// The short word for a status that an error's body has as its code.
pub fn error_code(status: i64) -> &'static str {
    match status {
        400 => "bad_request",
        401 => "unauthorized",
        402 => "payment_required",
        403 => "forbidden",
        404 => "not_found",
        405 => "method_not_allowed",
        406 => "not_acceptable",
        408 => "timeout",
        409 => "conflict",
        410 => "gone",
        412 => "precondition_failed",
        413 => "too_large",
        415 => "unsupported_media_type",
        422 => "invalid",
        423 => "locked",
        426 => "upgrade_required",
        428 => "precondition_required",
        429 => "rate_limited",
        500 => "internal",
        501 => "not_implemented",
        502 => "bad_gateway",
        503 => "unavailable",
        504 => "gateway_timeout",
        s if s < 500 => "client_error",
        _ => "server_error",
    }
}

/// The body of an error, the program's or the server's own.
pub fn error_body(code: &str, message: &str) -> String {
    stringify(&serde_json::json!({ "error": { "code": code, "message": message } }))
}

/// `Response.error(status, message)`: a JSON error body for a 4xx or 5xx status.
fn error_response(status: &Value, message: &str) -> R<Value> {
    let s = match status {
        Value::Int(n) if (400..=599).contains(n) => *n,
        other => return fail("runtime", format!("Response.error takes an error status (400 to 599), not {}", crate::structural::js_string(other))),
    };
    response(&Value::Int(s), &error_body(error_code(s), message), "application/json")
}

/// An `HttpError` record: `{status, code, message}`, the code the word for the status.
pub fn http_error(status: i64, message: &str) -> Value {
    let mut f = Fields::new();
    f.insert("code".into(), Value::text(error_code(status)));
    f.insert("message".into(), Value::text(message));
    f.insert("status".into(), Value::Int(status));
    Value::rec(f)
}

/// `HttpError.new(status, message)`: only error statuses, as for `Response.error`.
fn new_http_error(status: &Value, message: &str) -> R<Value> {
    match status {
        Value::Int(n) if (400..=599).contains(n) => Ok(http_error(*n, message)),
        other => fail("runtime", format!("HttpError.new takes an error status (400 to 599), not {}", crate::structural::js_string(other))),
    }
}

/// The response an `HttpError` answers with: `Response.error`'s JSON body, with the record's own
/// code (the status's word when the code is empty). A status outside 400 to 599 is a bug in the
/// program, a runtime error.
pub fn error_to_response(e: &Value) -> R<Value> {
    let status = e.field("status").cloned().unwrap_or_default();
    let s = match status {
        Value::Int(n) if (400..=599).contains(&n) => n,
        other => return fail("runtime", format!("an HttpError's status must be 400 to 599, not {}", crate::structural::js_string(&other))),
    };
    let code = e.field("code").and_then(|c| c.as_str()).filter(|c| !c.is_empty()).unwrap_or(error_code(s));
    let message = e.field("message").and_then(|m| m.as_str()).unwrap_or_default();
    response(&Value::Int(s), &error_body(code, message), "application/json")
}

/// The error code of a run that read as text what a client sent and what is none.
const NOT_TEXT: &str = "not_text";

/// What to say of something a client sent that has to be text and is none.
pub fn not_text(what: &str) -> String {
    format!("{what} is not UTF-8 text")
}

/// What to tell whoever sent what ended a run, and with which status. None for any error that
/// isn't about what was sent.
pub fn for_client(e: &Error) -> Option<(i64, String)> {
    if e.code == NOT_TEXT {
        return Some((400, e.text.clone()));
    }
    crate::rules::for_client(e).map(|why| (409, why))
}

/// A value that a client sent, for a program that reads it as text.
fn as_text(sent: Value, what: impl FnOnce() -> String) -> R<Value> {
    if matches!(sent, Value::Bytes(_)) { fail(NOT_TEXT, not_text(&what())) } else { Ok(sent) }
}

/// `Request.bearer(req)`: the token of `Authorization: Bearer <token>` (the scheme in any case).
fn bearer(r: &Value) -> Option<String> {
    let h = lookup(r, "headers", "authorization")?;
    let h = js_trim(h.as_str()?);
    let (scheme, rest) = h.split_once([' ', '\t'])?;
    let token = js_trim(rest);
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then(|| token.to_string())
}

/// What a client sent, as the bytes that it is.
pub(crate) fn as_sent(v: &Value) -> &[u8] {
    match v {
        Value::Bytes(b) => b,
        v => v.as_str().unwrap_or_default().as_bytes(),
    }
}

/// What a request holds as its body.
pub(crate) fn body_held(r: &Value) -> &[u8] {
    r.field("body").map_or(&[], as_sent)
}

/// A request's body as text, if it is text.
fn body_text(r: &Value) -> Option<&str> {
    match r.field("body") {
        Some(Value::Bytes(b)) => std::str::from_utf8(b).ok(),
        body => Some(body.and_then(|b| b.as_str()).unwrap_or_default()),
    }
}

/// A request's JSON body for `Request.decode`, or the 400 that says why there is none.
pub(crate) fn body_json(r: &Value) -> R<Result<serde_json::Value, Value>> {
    let Some(body) = body_text(r) else { return Ok(Err(http_error(400, &not_text("the body")))) };
    if js_trim(body).is_empty() {
        return Ok(Err(http_error(400, "the request has no body: send a JSON object")));
    }
    Ok(parse_json(body)?.ok_or_else(|| http_error(400, "the body is not valid JSON")))
}

/// A response's JSON body for `Response.decode`, or the 502 that says why there is none.
pub(crate) fn answer_json(r: &Value) -> R<Result<serde_json::Value, Value>> {
    if matches!(r.field(BODY_BYTES), Some(Value::Bytes(b)) if std::str::from_utf8(b).is_err()) {
        return Ok(Err(http_error(502, &not_text("the answer"))));
    }
    let body = r.field("body").and_then(|b| b.as_str()).unwrap_or_default();
    Ok(parse_json(body)?.ok_or_else(|| http_error(502, "the answer is not JSON")))
}

/// A request's query as a typed one reads it (`by_name`).
pub(crate) fn query_json(r: &Value) -> serde_json::Value {
    serde_json::Value::Object(by_name(query_pairs(r)))
}

/// Every name and value of a request's query, in order.
fn query_pairs(r: &Value) -> Vec<(String, Value)> {
    query_kept(r).map_or_else(|| sent_in(r, "query"), |query| form_pairs(query.as_bytes()))
}

fn query_kept(r: &Value) -> Option<&str> {
    r.field(QUERY_SENT)?.as_str()
}

/// A request's query as it goes to another server: as it was written, or else as [`write_query`]
/// writes it.
pub fn query_sent(r: &Value) -> String {
    query_kept(r).map_or_else(|| write_query(&sent_in(r, "query")), String::from)
}

/// The query with these names and texts. A space is `%20`, which every server reads as one: to
/// some a `+` is a plus.
fn write_query(pairs: &[(String, Value)]) -> String {
    let pairs = pairs.iter().map(|(k, v)| (k, v.as_str().unwrap_or_default()));
    url::form_urlencoded::Serializer::new(String::new()).extend_pairs(pairs).finish().replace('+', "%20")
}

/// `query` with this value alone under its name, in the place of the first that it had.
fn query_with(query: &str, name: String, value: String) -> String {
    let named = |part: &str| form_pairs(part.as_bytes()).iter().any(|(k, _)| *k == name);
    let (at, others): (Vec<_>, Vec<_>) = query.split('&').filter(|part| !part.is_empty()).enumerate().partition(|(_, part)| named(part));
    let at = at.first().map_or(others.len(), |(i, _)| *i);
    let mut parts: Vec<String> = others.into_iter().map(|(_, part)| part.to_string()).collect();
    parts.insert(at, write_query(&[(name, Value::text(value))]));
    parts.join("&")
}

/// The fields of a query, a path or a form as a typed one reads them: under each name the text
/// that was sent, null for one that is no text, or a list of these if there were several.
pub(crate) fn by_name(sent: Vec<(String, Value)>) -> serde_json::Map<String, serde_json::Value> {
    use serde_json::{Value as J, map::Entry};
    let mut m = serde_json::Map::new();
    for (k, v) in sent {
        let v = v.as_str().map_or(J::Null, J::from);
        match m.entry(k) {
            Entry::Vacant(e) => drop(e.insert(v)),
            Entry::Occupied(mut e) => match e.get_mut() {
                J::Array(all) => all.push(v),
                one => *one = J::Array(vec![one.take(), v]),
            },
        }
    }
    m
}

fn map_of(pairs: impl IntoIterator<Item = (String, Value)>) -> Value {
    Value::obj(pairs.into_iter().collect())
}

fn text_map(pairs: impl IntoIterator<Item = (String, String)>) -> Value {
    map_of(pairs.into_iter().map(|(k, v)| (k, Value::text(v))))
}

/// The fields of a query or an urlencoded form, in order. A value is a text, or its bytes if they
/// are none.
fn form_pairs(sent: &[u8]) -> Vec<(String, Value)> {
    let read = |half: Option<&[u8]>| -> Vec<u8> {
        let spaced: Vec<u8> = half.unwrap_or_default().iter().map(|b| if *b == b'+' { b' ' } else { *b }).collect();
        percent_decode(&spaced).collect()
    };
    let fields = sent.split(|b| *b == b'&').filter(|field| !field.is_empty());
    fields
        .map(|field| {
            let mut halves = field.splitn(2, |b| *b == b'=');
            let (name, value) = (read(halves.next()), read(halves.next()));
            let value = String::from_utf8(value).map_or_else(|e| Value::Bytes(Arc::new(e.into_bytes())), Value::text);
            (String::from_utf8_lossy(&name).into_owned(), value)
        })
        .collect()
}

/// The pairs whose name has not come before, in order. A caller sends any number of names, so
/// this looks each one up in a set rather than in what it has kept.
fn first_of_each<T>(pairs: impl Iterator<Item = (String, T)>) -> Vec<(String, T)> {
    let mut seen = HashSet::new();
    pairs.filter(|(k, _)| seen.insert(k.clone())).collect()
}

/// Whether a name comes more than once.
fn repeats(pairs: &[(String, String)]) -> bool {
    let mut seen = HashSet::new();
    pairs.iter().any(|(k, _)| !seen.insert(k.as_str()))
}

/// Every pair of a multipart form whose request keeps them.
fn form_kept(r: &Value) -> Option<Vec<(String, Value)>> {
    let pairs = r.field(FORM_ALL)?.as_list()?.iter().filter_map(|kv| kv.as_list());
    Some(pairs.map(|kv| (kv.first().and_then(|k| k.as_str()).unwrap_or_default().to_string(), kv.get(1).cloned().unwrap_or_default())).collect())
}

/// The texts that these fields of a query or a form (`place`) have under a name, in order.
fn values_of(pairs: Vec<(String, Value)>, place: &str, name: &str) -> R<Value> {
    let texts: R<Vec<Value>> = pairs.into_iter().filter(|(k, _)| k == name).map(|(_, v)| as_text(v, || format!("{place}: {name}"))).collect();
    texts.map(Value::list)
}

/// Puts the fields of a multipart form, in the order that they were sent, in its request.
pub fn keep_form(request: &mut Fields, sent: Vec<(String, String)>) {
    if repeats(&sent) {
        request.insert(FORM_ALL.into(), Value::list(sent.iter().map(|(k, v)| pair(k, v)).collect()));
    }
    request.insert("form".into(), text_map(first_of_each(sent.into_iter())));
}

/// The path and the query of what a client asks for, as browsers read an address: `.` and `..` are
/// followed, and `\` is `/`. Slashes at the start of the path are one, because with two it is
/// another site in every address that it ends up in, such as that of a redirect.
pub fn path_and_query(asked: &str) -> (String, Option<String>) {
    let here = "http://x";
    let url = if asked.starts_with(['/', '\\']) { url::Url::parse(&format!("{here}{asked}")) } else { url::Url::parse(here).and_then(|u| u.join(asked)) };
    match url {
        Ok(u) => (format!("/{}", u.path().trim_start_matches('/')), u.query().map(String::from)),
        Err(_) => (asked.to_string(), None),
    }
}

pub fn make_request(method: &str, asked: &str, body: &str, headers: Vec<(String, String)>, params: Vec<(String, String)>) -> Value {
    let (path, query) = path_and_query(asked);
    let query = query.unwrap_or_default();
    let first = first_of_each(form_pairs(query.as_bytes()).into_iter());
    let mut f = Fields::new();
    f.insert("$".into(), Value::text("req"));
    f.insert("method".into(), Value::text(method.to_uppercase()));
    f.insert("path".into(), Value::text(path));
    f.insert("params".into(), text_map(params));
    if write_query(&first) != query {
        f.insert(QUERY_SENT.into(), Value::text(query));
    }
    f.insert("query".into(), map_of(first));
    f.insert("headers".into(), text_map(headers));
    f.insert("body".into(), Value::text(body));
    Value::obj(f)
}

/// A request's field holding its query as it was written, where its `query` alone would give
/// another one: a name comes more than once, or has no `=` (`?wsdl`), or something is no text, or
/// written in another way than [`write_query`] does.
const QUERY_SENT: &str = "querySent";
/// A request's field holding every pair of its multipart form, kept only when a name appears more
/// than once.
pub(crate) const FORM_ALL: &str = "formAll";

/// A request's or response's field holding a body that is bytes, not text.
pub const BODY_BYTES: &str = "bytes";
/// The contents of a file in a request's `files`. An `Upload` doesn't show them; `Request.fileBytes` does.
pub const FILE_BYTES: &str = "contents";

/// The JSON form of a value. Records become objects, lists arrays, Some(x) x,
/// None and Unit null, a variant without arguments its name, any other variant
/// {"tag": name, "values": [...]}. It knows nothing of types: a value that may hold one of a type
/// with its own `Encode` is written through the dictionary of its type (structural.rs), which
/// writes the rest as this does.
pub fn to_wire_json(v: &Value, depth: usize) -> R<serde_json::Value> {
    encodable(v, "a value's JSON")?;
    wire(v, depth)
}

/// The most values inside each other that one is written as JSON with.
const MAX_WIRE_NESTING: usize = 64;

/// Fail for a value inside this many others.
pub(crate) fn wire_depth(depth: usize) -> R<()> {
    if depth > MAX_WIRE_NESTING { fail("runtime", "value is nested too deeply to encode as JSON") } else { Ok(()) }
}

/// The deepest a Json value made here may nest: what parsing allows (128) and as much again.
const MAX_JSON_NESTING: usize = 256;

/// Whether `j` nests more than `levels` arrays and objects; it looks no deeper than that.
fn nests_past(j: &serde_json::Value, levels: usize) -> bool {
    use serde_json::Value as J;
    match j {
        J::Array(xs) => levels == 0 || xs.iter().any(|x| nests_past(x, levels - 1)),
        J::Object(m) => levels == 0 || m.values().any(|x| nests_past(x, levels - 1)),
        _ => false,
    }
}

pub(crate) fn wire(v: &Value, depth: usize) -> R<serde_json::Value> {
    use serde_json::Value as J;
    wire_depth(depth)?;
    Ok(match v {
        Value::Unit => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Text(s) => J::String(s.to_string()),
        Value::Int(n) => J::from(*n),
        Value::List(xs) => J::Array(xs.iter().map(|x| wire(x, depth + 1)).collect::<R<_>>()?),
        Value::Rec(f) => {
            let mut m = serde_json::Map::new();
            for (k, x) in f.iter() {
                m.insert(k.clone(), wire(x, depth + 1)?);
            }
            J::Object(m)
        }
        Value::Ctor(c) => {
            if &*c.c == "Some" {
                return wire(&c.a[0], depth + 1);
            }
            if &*c.c == "None" {
                return Ok(J::Null);
            }
            variant_json(&c.c, c.a.iter().map(|x| wire(x, depth + 1)).collect::<R<_>>()?)
        }
        Value::Json(j) => {
            // A Json value put inside another again and again would nest past what any reader's
            // stack holds.
            if nests_past(j, MAX_JSON_NESTING.saturating_sub(depth)) {
                return fail("runtime", "value is nested too deeply to encode as JSON");
            }
            (**j).clone()
        }
        Value::Secret(_) => return fail("runtime", "a Secret cannot be sent as JSON; declassify it first, with a reason"),
        Value::Bytes(_) => to_json(v).get("b").cloned().unwrap_or(J::Null),
        Value::Obj(f) => match v.tag() {
            Some("html") => J::String(crate::html::render_html(f.get("n").unwrap_or(&Value::Unit))),
            Some("attr") => return fail("runtime", "an Attribute cannot be encoded as JSON"),
            Some("resp") => return fail("runtime", "a Response cannot be encoded as JSON"),
            Some("req") => return fail("runtime", "a Request cannot be encoded as JSON"),
            Some("router") => return fail("runtime", "a Router cannot be encoded as JSON"),
            _ => return fail("runtime", "a function cannot be encoded as JSON"),
        },
        _ => return fail("runtime", "a function cannot be encoded as JSON"),
    })
}

/// A variant as JSON: its name, or an object with that and the values it holds.
pub(crate) fn variant_json(name: &str, values: Vec<serde_json::Value>) -> serde_json::Value {
    use serde_json::Value as J;
    if values.is_empty() {
        return J::String(name.to_string());
    }
    let mut m = serde_json::Map::new();
    m.insert("tag".into(), J::String(name.to_string()));
    m.insert("values".into(), J::Array(values));
    J::Object(m)
}

/// The built-in functions that write a value as JSON.
pub(crate) const JSON_WRITERS: [&str; 4] = ["Json.from", "Json.encode", "Response.json", "Request.withJson"];

/// What one of them answers: `json` gives the JSON of the value it is called with.
pub(crate) fn write_json_by(name: &str, a: &[Value], json: impl FnOnce(&Value) -> R<Value>) -> R<Value> {
    let arg = |i: usize| a.get(i).unwrap_or(&Value::Unit);
    match name {
        "Json.from" => json(arg(0)),
        "Json.encode" => json(arg(0)).map(|j| Value::text(json_text(&j))),
        "Response.json" => json(arg(1)).and_then(|j| response(arg(0), &json_text(&j), "application/json")),
        _ => json(arg(1)).and_then(|j| request_with_body(arg(0), "application/json", &json_text(&j))),
    }
}

/// The object with these fields, in the order that reading its text back gives.
fn json_object(names: &Value, values: &Value) -> R<Value> {
    let what = "a JSON object";
    encodable(names, what)?;
    encodable(values, what)?;
    let fields = names.as_list().unwrap_or_default().iter().zip(values.as_list().unwrap_or_default());
    let fields = fields.map(|(n, v)| Ok((n.as_str().unwrap_or_default().to_string(), wire(v, 1)?)));
    Ok(Value::json(js_key_order(serde_json::Value::Object(fields.collect::<R<_>>()?))))
}

fn json_text(j: &Value) -> String {
    if let Value::Json(j) = j { stringify(j) } else { String::new() }
}

/// `text` as JSON, if it is JSON. A value can take 36 times the memory of its text (`[0,0,0]`) and
/// more, so this stops as soon as the run holds more than it may, not only at its next step.
pub fn parse_json(text: &str) -> R<Option<serde_json::Value>> {
    let over = Cell::new(false);
    let mut from = serde_json::Deserializer::from_str(text);
    let read = ReadJson { over: &over }.deserialize(&mut from).and_then(|j| from.end().map(|()| j));
    if over.get() {
        return fail("limit", "reading the JSON took more memory than the run may hold");
    }
    Ok(read.ok())
}

/// Reads JSON as `serde_json::Value` does, with the names of an object in `JSON.parse`'s order.
#[derive(Clone, Copy)]
struct ReadJson<'a> {
    /// Set once the run holds more than it may.
    over: &'a Cell<bool>,
}

impl ReadJson<'_> {
    fn check_memory<E: serde::de::Error>(self) -> Result<(), E> {
        if crate::memory::over() {
            self.over.set(true);
            return Err(E::custom("too much memory"));
        }
        Ok(())
    }
}

impl<'de> DeserializeSeed<'de> for ReadJson<'_> {
    type Value = serde_json::Value;

    fn deserialize<D: Deserializer<'de>>(self, from: D) -> Result<Self::Value, D::Error> {
        from.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for ReadJson<'_> {
    type Value = serde_json::Value;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<Self::Value, E> {
        Ok(serde_json::Value::Null)
    }

    fn visit_bool<E>(self, b: bool) -> Result<Self::Value, E> {
        Ok(b.into())
    }

    fn visit_i64<E>(self, n: i64) -> Result<Self::Value, E> {
        Ok(n.into())
    }

    fn visit_u64<E>(self, n: u64) -> Result<Self::Value, E> {
        Ok(n.into())
    }

    fn visit_f64<E>(self, n: f64) -> Result<Self::Value, E> {
        Ok(n.into())
    }

    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
        Ok(s.into())
    }

    fn visit_string<E>(self, s: String) -> Result<Self::Value, E> {
        Ok(s.into())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Self::Value, A::Error> {
        let mut list = Vec::new();
        while let Some(j) = items.next_element_seed(self)? {
            list.push(j);
            self.check_memory()?;
        }
        Ok(list.into())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut fields: A) -> Result<Self::Value, A::Error> {
        let mut object = serde_json::Map::new();
        while let Some(name) = fields.next_key::<String>()? {
            object.insert(name, fields.next_value_seed(self)?);
            self.check_memory()?;
        }
        Ok(in_js_order(object).into())
    }
}

/// Cookies sent with a request, by name (the first of a name wins).
pub fn parse_cookies(header: Option<&str>) -> Vec<(String, String)> {
    first_of_each(header.unwrap_or_default().split(';').filter_map(|part| {
        let (k, v) = part.split_once('=')?;
        let k = js_trim(k).to_string();
        let mut v = js_trim(v).to_string();
        if v.starts_with('"') && v.ends_with('"') && v.len() >= 2 {
            v = v[1..v.len() - 1].to_string();
        }
        (!k.is_empty()).then_some((k, v))
    }))
}

/// What the value of a cookie can't have as it is, and the `%` that says so.
const NOT_IN_A_COOKIE: &AsciiSet = &CONTROLS.add(b' ').add(b'"').add(b',').add(b';').add(b'\\').add(b'%');

/// The value of a cookie as it is sent. Any text can be one: what a cookie can't have is said as in an address, `%20`.
fn cookie_sent(value: &str) -> String {
    utf8_percent_encode(value, NOT_IN_A_COOKIE).to_string()
}

/// The value of a cookie as it was set. Scripts of pages write them the same way. One that is no text then is left as it came.
fn cookie_read(sent: &str) -> String {
    percent_decode_str(sent).decode_utf8().map_or_else(|_| sent.to_string(), |value| value.into_owned())
}

/// The attributes of a Set-Cookie other than Secure, which is always sent (the server drops it
/// only for plain HTTP to a loopback address).
struct CookieAttrs {
    path: String,
    same_site: &'static str,
    http_only: bool,
}

fn default_cookie() -> CookieAttrs {
    CookieAttrs { path: "/".into(), same_site: "Lax", http_only: true }
}

/// `Cookie.defaults()`: the options `Response.withCookie` uses.
fn cookie_defaults() -> Value {
    let mut f = Fields::new();
    f.insert("httpOnly".into(), Value::Bool(true));
    f.insert("maxAge".into(), Value::none());
    f.insert("path".into(), Value::text("/"));
    f.insert("sameSite".into(), Value::text("Lax"));
    Value::rec(f)
}

/// A CookieOptions record, checked: what `Response.withCookieOpts` sends, and the Max-Age.
fn cookie_options(name: &str, o: &Value) -> R<(CookieAttrs, Option<Value>)> {
    let path = o.field("path").and_then(|v| v.as_str()).unwrap_or_default().to_string();
    if !path.starts_with('/') || path.len() > 1024 || !path.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b';' && b != b',') {
        return fail(
            "runtime",
            format!(
                "cookie {name}: path must start with / and hold no spaces, semicolons, commas or control characters, not {}",
                utf16_slice(&quote(&path), 0, 80)
            ),
        );
    }
    let same_site = match o.field("sameSite").and_then(|v| v.as_str()).unwrap_or_default().to_ascii_lowercase().as_str() {
        "strict" => "Strict",
        "lax" => "Lax",
        "none" => "None",
        other => return fail("runtime", format!("cookie {name}: sameSite is Strict, Lax or None, not {}", utf16_slice(&quote(other), 0, 40))),
    };
    // A __Host- cookie belongs to this host and every path on it (RFC 6265bis 4.1.3.2).
    if name.starts_with("__Host-") && path != "/" {
        return fail("runtime", format!("cookie {name}: a __Host- cookie must have path /"));
    }
    let http_only = !matches!(o.field("httpOnly"), Some(Value::Bool(false)));
    let max_age = match o.field("maxAge") {
        Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().cloned(),
        _ => None,
    };
    Ok((CookieAttrs { path, same_site, http_only }, max_age))
}

fn set_cookie(r: &Value, name: &str, value: &str, max_age: Option<&Value>) -> R<Value> {
    set_cookie_with(r, name, value, max_age, default_cookie())
}

fn set_cookie_with(r: &Value, name: &str, value: &str, max_age: Option<&Value>, a: CookieAttrs) -> R<Value> {
    if !is_token(name) {
        return fail("runtime", format!("bad cookie name {}", quote(name)));
    }
    let max_age = match max_age {
        None => None,
        Some(Value::Int(n)) if *n >= 0 && n.unsigned_abs() < (1 << 53) => Some(*n),
        Some(_) => return fail("runtime", format!("cookie {name}: max age must be a whole number of seconds, 0 or more")),
    };
    let mut attrs = vec![format!("{name}={}", cookie_sent(value)), format!("Path={}", a.path)];
    if a.http_only {
        attrs.push("HttpOnly".into());
    }
    attrs.push("Secure".into());
    attrs.push(format!("SameSite={}", a.same_site));
    if let Some(m) = max_age {
        attrs.push(format!("Max-Age={m}"));
    }
    // One Set-Cookie per name: a later call replaces an earlier one.
    let prefix = format!("{name}=");
    let mut headers: Vec<Value> =
        headers_of(r).into_iter().filter(|(k, v)| !(k == "set-cookie" && v.starts_with(&prefix))).map(|(k, v)| pair(&k, &v)).collect();
    headers.push(pair("set-cookie", &attrs.join("; ")));
    Ok(with(r, "headers", Value::list(headers)))
}

pub(crate) fn headers_of(r: &Value) -> Vec<(String, String)> {
    pairs_in(r, "headers")
}

/// The headers that code reads.
fn headers_read(r: &Value) -> impl Iterator<Item = (String, String)> {
    headers_of(r).into_iter().chain(pairs_in(r, THEIRS))
}

fn pairs_in(r: &Value, field: &str) -> Vec<(String, String)> {
    r.field(field)
        .and_then(|h| h.as_list())
        .unwrap_or_default()
        .iter()
        .map(|kv| {
            let kv = kv.as_list().unwrap_or_default();
            (kv.first().and_then(|x| x.as_str()).unwrap_or_default().to_string(), kv.get(1).and_then(|x| x.as_str()).unwrap_or_default().to_string())
        })
        .collect()
}

/// `{...r, [k]: v}`.
pub(crate) fn with(r: &Value, k: &str, v: Value) -> Value {
    let mut f = match r {
        Value::Obj(f) => (**f).clone(),
        _ => Fields::new(),
    };
    f.insert(k.into(), v);
    Value::obj(f)
}

/// `{...r.m, [k]: v}` for one of a request's maps.
/// The request with a path parameter set, as the server sets the route's.
pub(crate) fn with_param(r: &Value, k: &str, v: &str) -> Value {
    with_in(r, "params", k, v)
}

pub(crate) fn with_in(r: &Value, m: &str, k: &str, v: &str) -> Value {
    let mut inner = match r.field(m) {
        Some(Value::Obj(f)) => (**f).clone(),
        _ => Fields::new(),
    };
    inner.insert(k.into(), Value::text(v));
    with(r, m, Value::obj(inner))
}

/// `r` with `k` gone from one of a request's maps.
fn without_in(r: &Value, m: &str, k: &str) -> Value {
    let mut inner = match r.field(m) {
        Some(Value::Obj(f)) => (**f).clone(),
        _ => Fields::new(),
    };
    inner.shift_remove(k);
    with(r, m, Value::obj(inner))
}

/// The names and values of one of a request's maps.
pub(crate) fn sent_in(r: &Value, m: &str) -> Vec<(String, Value)> {
    if let Some(Value::Obj(f)) = r.field(m) { f.iter().map(|(k, v)| (k.to_string(), v.clone())).collect() } else { vec![] }
}

pub(crate) fn lookup(r: &Value, m: &str, k: &str) -> Option<Value> {
    match r.field(m) {
        Some(Value::Obj(f)) => f.get(k).cloned(),
        _ => None,
    }
}

/// Every field of a form, in order: from a multipart body (set by the server), or parsed from a
/// urlencoded body. None if the request has a body that isn't sent as a form. Without a body it is
/// a form with no fields.
pub(crate) fn sent_form(r: &Value) -> Option<Vec<(String, Value)>> {
    if let Some(Value::Obj(_)) = r.field("form") {
        return Some(form_kept(r).unwrap_or_else(|| sent_in(r, "form")));
    }
    let ct = lookup(r, "headers", "content-type").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
    if ct.to_lowercase().starts_with(FORM_TYPE) {
        return Some(form_pairs(body_held(r)));
    }
    let has_body = match r.field(BODY_BYTES) {
        Some(Value::Bytes(b)) => !b.is_empty(),
        _ => r.field("body").and_then(|b| b.as_str()).is_some_and(|b| !js_trim(b).is_empty()),
    };
    (!has_body).then(Vec::new)
}

pub(crate) fn form_of(r: &Value) -> Vec<(String, Value)> {
    sent_form(r).unwrap_or_default()
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn topic_ok(t: &str) -> bool {
    !t.is_empty() && t.len() <= 128 && t.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b':' | b'-'))
}

fn topics(v: &Value) -> R<Value> {
    let ts = v.as_list().unwrap_or_default();
    if ts.len() > 32 {
        return fail("runtime", "a stream can follow at most 32 topics");
    }
    let mut out: Vec<Value> = Vec::new();
    for t in ts {
        let s = t.as_str().unwrap_or_default();
        if !topic_ok(s) {
            return fail("runtime", format!("bad topic {}: letters, digits and _ . : - only, up to 128", utf16_slice(&quote(s), 0, 80)));
        }
        if !out.iter().any(|x| x.as_str() == Some(s)) {
            out.push(t.clone());
        }
    }
    Ok(Value::list(out))
}

fn stream(kind: &str, rest: Vec<(&str, Value)>) -> Value {
    let mut f = Fields::new();
    f.insert("kind".into(), Value::text(kind));
    for (k, v) in rest {
        f.insert(k.into(), v);
    }
    Value::obj(f)
}

/// The files uploaded with a request, each with its contents (`FILE_BYTES`).
fn files_of(r: &Value) -> &crate::items::Items {
    r.field("files").and_then(|f| f.as_list()).unwrap_or_default()
}

/// An uploaded file as the program sees it: an `Upload`, without its contents.
fn upload_value(u: &Value) -> Value {
    let mut f = Fields::new();
    // By name, the order a record made by the program has: equal values are the same JSON.
    for k in ["contentType", "field", "filename", "sha256", "size"] {
        f.insert(k.into(), u.field(k).cloned().unwrap_or_default());
    }
    Value::rec(f)
}

/// What an event shows of a request's credentials: the scheme and the secret's name, never a value.
pub fn auth_shown(a: &Value) -> String {
    let secret = a.field("secret").and_then(|s| s.env_secret_name().map(|n| format!("<secret {n}>"))).unwrap_or_else(|| "<secret>".into());
    let name = a.field("name").and_then(|n| n.as_str()).unwrap_or_default();
    match a.field("scheme").and_then(|s| s.as_str()).unwrap_or_default() {
        "bearer" => format!("Bearer {secret}"),
        "basic" => format!("Basic {name}:{secret}"),
        "header" => format!("{name}: {secret}"),
        _ => format!("?{name}={secret}"),
    }
}

/// What an event shows of an `HttpFailure`: its name, and its detail if it has one.
pub fn failure_shown(f: &Value) -> String {
    match f {
        Value::Ctor(c) => match c.a.first() {
            Some(Value::Text(t)) => format!("{}: {}", c.c, t.as_str()),
            Some(Value::Int(n)) => format!("{}: {n}", c.c),
            _ => c.c.to_string(),
        },
        other => crate::structural::js_string(other),
    }
}

/// An `HttpFailure` value.
pub fn failure(name: &str, detail: Option<Value>) -> Value {
    Value::ctor("Err", vec![Value::ctor(name, detail.into_iter().collect())])
}

fn auth(scheme: &str, name: &str, secret: Value) -> R<Value> {
    if !matches!(secret, Value::Secret(_)) {
        return fail("runtime", "Auth takes a Secret<Text> (Secrets.get(\"name\"))");
    }
    if scheme == "header" {
        check_header(name, "x", false)?;
        if matches!(name.to_ascii_lowercase().as_str(), "host" | "content-length" | "transfer-encoding" | "connection") {
            return fail("runtime", format!("Auth.header can't set {name}"));
        }
    }
    if scheme == "basic" && name.contains(':') {
        return fail("runtime", "Auth.basic: a user name can't hold `:`");
    }
    if (scheme == "query" || scheme == "header") && name.is_empty() {
        return fail("runtime", format!("Auth.{scheme} needs a name"));
    }
    let mut f = Fields::new();
    f.insert("$".into(), Value::text("auth"));
    f.insert("scheme".into(), Value::text(scheme));
    f.insert("name".into(), Value::text(if scheme == "header" { name.to_ascii_lowercase() } else { name.to_string() }));
    f.insert("secret".into(), secret);
    Ok(Value::obj(f))
}

/// `Origin.parse(url)`: the origin of an http(s) URL, made as the program runs (no hash).
fn parse_origin(t: &str) -> Value {
    let u = match url::Url::parse(js_trim(t)) {
        Ok(u) => u,
        Err(e) => return Value::ctor("Err", vec![Value::text(format!("not a URL ({e})"))]),
    };
    if u.scheme() != "https" && u.scheme() != "http" {
        return Value::ctor("Err", vec![Value::text(format!("an origin is http:// or https://, not {}:", u.scheme()))]);
    }
    if !u.username().is_empty() || u.password().is_some() {
        return Value::ctor("Err", vec![Value::text("a URL with a user name or password is not an origin")]);
    }
    if u.host_str().is_none_or(str::is_empty) {
        return Value::ctor("Err", vec![Value::text("the URL has no host")]);
    }
    let url = u.origin().ascii_serialization();
    Value::ctor("Ok", vec![Value::Origin(Arc::new(OriginVal { h: String::new(), url, public: true }))])
}

/// The body as bytes: the bytes it was given, or its text.
pub(crate) fn body_bytes(r: &Value) -> Value {
    match r.field(BODY_BYTES) {
        Some(b @ Value::Bytes(_)) => b.clone(),
        _ => Value::Bytes(Arc::new(body_held(r).to_vec())),
    }
}

fn request_with_body(r: &Value, content_type: &str, body: &str) -> R<Value> {
    check_header("content-type", content_type, false)?;
    let r = with(r, "body", Value::text(body));
    let r = without(&without(&r, BODY_BYTES), STREAMED);
    Ok(with_in(&r, "headers", "content-type", content_type))
}

/// `r` without field `k`.
pub(crate) fn without(r: &Value, k: &str) -> Value {
    match r {
        Value::Obj(f) if f.contains_key(k) => {
            let mut f = (**f).clone();
            f.shift_remove(k);
            Value::obj(f)
        }
        other => other.clone(),
    }
}

const FORM_TYPE: &str = "application/x-www-form-urlencoded";
/// The longest wait a request may ask for (`Request.withTimeout`); 30 s when it asks for none.
/// A slow answer, such as a language model's, may leave a minute between its parts.
pub const MAX_TIMEOUT_MS: i64 = 600_000;

/// What reads or adds to a request's whole body: not of a request whose body is still to come.
const NEEDS_BODY: [&str; 10] = [
    "Request.body",
    "Request.bodyBytes",
    "Request.json",
    "Request.form",
    "Request.formAll",
    "Request.files",
    "Request.file",
    "Request.fileBytes",
    "Request.withFormField",
    "Request.withFile",
];

pub(crate) fn call(name: &str, a: &[Value]) -> Option<R<Value>> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    let txt = |i: usize| a.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let j = |i: usize| match a.get(i) {
        Some(Value::Json(j)) => &**j,
        _ => &serde_json::Value::Null,
    };
    let plain = "text/plain; charset=utf-8";
    let r = arg(0);
    if NEEDS_BODY.contains(&name)
        && let Err(e) = whole_body(name, &r)
    {
        return Some(Err(e));
    }
    Some(match name {
        "Response.ok" => response(&Value::Int(200), &txt(0), plain),
        "Response.created" => response(&Value::Int(201), &txt(0), plain),
        "Response.noContent" => Ok(resp(204, vec![], "", vec![])),
        "Response.redirect" => location(&txt(0)).map(|to| resp(302, vec![("location", to)], "", vec![])),
        // The error helpers answer as Response.error and an HttpError do: the JSON error body.
        "Response.badRequest" => error_response(&Value::Int(400), &txt(0)),
        "Response.unauthorized" => error_response(&Value::Int(401), &txt(0)),
        "Response.forbidden" => error_response(&Value::Int(403), &txt(0)),
        "Response.notFound" => error_response(&Value::Int(404), &txt(0)),
        "Response.conflict" => error_response(&Value::Int(409), &txt(0)),
        "Response.text" => response(&arg(0), &txt(1), plain),
        "Response.error" => error_response(&arg(0), &txt(1)),
        "HttpError.new" => new_http_error(&arg(0), &txt(1)),
        "HttpError.badRequest" => Ok(http_error(400, &txt(0))),
        "HttpError.unauthorized" => Ok(http_error(401, &txt(0))),
        "HttpError.forbidden" => Ok(http_error(403, &txt(0))),
        "HttpError.notFound" => Ok(http_error(404, &txt(0))),
        "HttpError.conflict" => Ok(http_error(409, &txt(0))),
        "Response.fromError" => error_to_response(&arg(0)),
        "Response.withHeader" => (|| {
            check_header(&txt(1), &txt(2), true)?;
            let n = txt(1).to_lowercase();
            let value = if n == "location" { location(&txt(2))? } else { txt(2) };
            let mut hs: Vec<Value> = headers_of(&r).into_iter().filter(|(k, _)| *k != n).map(|(k, v)| pair(&k, &v)).collect();
            hs.push(pair(&n, &value));
            Ok(with(&r, "headers", Value::list(hs)))
        })(),
        "Response.status" => Ok(r.field("status").cloned().unwrap_or_default()),
        "Response.body" => Ok(r.field("body").cloned().unwrap_or_default()),
        "Response.header" => {
            let n = txt(1).to_lowercase();
            Ok(Value::opt(headers_read(&r).find(|(k, _)| *k == n).map(|(_, v)| Value::text(v))))
        }

        "Request.new" => Ok(make_request(&txt(0), &txt(1), &txt(2), vec![], vec![])),
        "Request.get" | "Request.post" | "Request.put" | "Request.patch" | "Request.delete" | "Request.head" => {
            Ok(make_request(&name["Request.".len()..], &txt(0), "", vec![], vec![]))
        }
        "Request.withBody" => Ok(without(&without(&with(&r, "body", Value::text(txt(1))), BODY_BYTES), STREAMED)),
        "Request.withFormField" => {
            let ct = lookup(&r, "headers", "content-type").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
            let prev = if ct.to_lowercase().starts_with(FORM_TYPE) { percent_encode(body_held(&r), CONTROLS).to_string() } else { String::new() };
            let mut body = url::form_urlencoded::Serializer::new(prev);
            body.append_pair(&txt(1), &txt(2));
            request_with_body(&r, FORM_TYPE, &body.finish())
        }
        "Request.withQuery" => {
            let sent = query_kept(&r).map(|q| query_with(q, txt(1), txt(2)));
            let r = with_in(&r, "query", &txt(1), &txt(2));
            Ok(match sent {
                Some(q) => with(&r, QUERY_SENT, Value::text(q)),
                None => r,
            })
        }
        "Request.withBytes" => (|| {
            check_header("content-type", &txt(1), false)?;
            let r = without(&with(&r, "body", arg(2)), STREAMED);
            Ok(with_in(&with(&r, BODY_BYTES, arg(2)), "headers", "content-type", &txt(1)))
        })(),
        "Request.withTimeout" => match arg(1) {
            Value::Int(ms) if (1..=MAX_TIMEOUT_MS).contains(&ms) => Ok(with(&r, "timeout", Value::Int(ms))),
            other => fail("runtime", format!("Request.withTimeout waits 1 to {MAX_TIMEOUT_MS} ms, not {}", crate::structural::js_string(&other))),
        },
        "Request.withAuth" => match arg(1) {
            a @ Value::Obj(_) if a.field("$").and_then(|t| t.as_str()) == Some("auth") => Ok(with(&r, "auth", a)),
            _ => fail("runtime", "Request.withAuth takes an Auth (Auth.bearer(secret), ...)"),
        },
        "Request.bodyBytes" | "Response.bodyBytes" => Ok(body_bytes(&r)),
        "Request.headerNames" => Ok(Value::list(match r.field("headers") {
            Some(Value::Obj(f)) => f.keys().map(Value::text).collect(),
            _ => vec![],
        })),
        "Request.queryAll" => match query_kept(&r) {
            Some(q) => values_of(form_pairs(q.as_bytes()), "query", &txt(1)),
            None => Ok(Value::list(lookup(&r, "query", &txt(1)).into_iter().collect())),
        },
        "Response.headerNames" => {
            let names: indexmap::IndexSet<String> = headers_read(&r).map(|(k, _)| k).collect();
            Ok(Value::list(names.into_iter().map(Value::text).collect()))
        }
        "Response.headerValues" => {
            let n = txt(1).to_lowercase();
            Ok(Value::list(headers_read(&r).filter(|(k, _)| *k == n).map(|(_, v)| Value::text(v)).collect()))
        }
        "Response.isOk" => Ok(Value::Bool(matches!(r.field("status"), Some(Value::Int(s)) if (200..300).contains(s)))),
        "Response.bytes" => (|| {
            let st = check_status(&arg(0))?;
            check_type(&txt(1))?;
            Ok(resp(st, vec![("content-type", txt(1))], "", vec![(BODY_BYTES, arg(2))]))
        })(),
        "Response.redirectWith" => match arg(0) {
            Value::Int(st @ (301 | 302 | 303 | 307 | 308)) => location(&txt(1)).map(|to| resp(st, vec![("location", to)], "", vec![])),
            other => fail("runtime", format!("Response.redirectWith takes 301, 302, 303, 307 or 308, not {}", crate::structural::js_string(&other))),
        },
        // The status and type go out at once; the server runs `body`, which writes the rest.
        "Response.stream" => (|| {
            let st = check_status(&arg(0))?;
            check_type(&txt(1))?;
            let headers = vec![("content-type", txt(1)), ("cache-control", "no-cache".to_string()), ("x-accel-buffering", "no".to_string())];
            Ok(resp(st, headers, "", vec![("stream", stream("body", vec![("body", arg(2))]))]))
        })(),
        "EventDecoder.new" => Ok(crate::sse::Decoder::default().to_value()),
        "EventDecoder.feed" => (|| {
            let mut d = crate::sse::Decoder::from_value(&arg(0))?;
            let Value::Bytes(b) = arg(1) else { return fail("runtime", "EventDecoder.feed takes Bytes") };
            let events = d.feed(&b)?;
            let mut f = Fields::new();
            f.insert("decoder".into(), d.to_value());
            f.insert("events".into(), Value::list(events.into_iter().map(|e| e.to_value()).collect()));
            Ok(Value::rec(f))
        })(),
        "Auth.bearer" => auth("bearer", "", arg(0)),
        "Auth.basic" => auth("basic", &txt(0), arg(1)),
        "Auth.header" => auth("header", &txt(0), arg(1)),
        "Auth.query" => auth("query", &txt(0), arg(1)),
        "Origin.parse" => Ok(parse_origin(&txt(0))),
        "Request.withHeader" => check_header(&txt(1), &txt(2), false).map(|_| with_in(&r, "headers", &txt(1).to_lowercase(), &txt(2))),
        "Request.withoutHeader" => Ok(without_in(&r, "headers", &txt(1).to_lowercase())),
        // The request without one cookie (the others stay, in their order); no cookie header when none is left.
        "Request.withoutCookie" => {
            let n = txt(1);
            let header = lookup(&r, "headers", "cookie").and_then(|v| v.as_str().map(String::from)).unwrap_or_default();
            let kept: Vec<&str> = header.split(';').map(js_trim).filter(|p| !p.is_empty() && p.split('=').next().map(js_trim) != Some(n.as_str())).collect();
            Ok(if kept.is_empty() { without_in(&r, "headers", "cookie") } else { with_in(&r, "headers", "cookie", &kept.join("; ")) })
        }
        "Request.withParam" => Ok(with_in(&r, "params", &txt(1), &txt(2))),
        "Request.method" => Ok(r.field("method").cloned().unwrap_or_default()),
        "Request.path" => Ok(r.field("path").cloned().unwrap_or_default()),
        "Request.param" => Ok(Value::opt(lookup(&r, "params", &txt(1)))),
        // A matched route always has its own :params, so a missing one is a bug in the program.
        "Request.need" => Ok(match lookup(&r, "params", &txt(1)) {
            Some(v) => Value::ctor("Ok", vec![v]),
            None => Value::ctor("Err", vec![http_error(500, &format!("this route has no :{} parameter", txt(1)))]),
        }),
        "Request.bearer" => Ok(Value::opt(bearer(&r).map(Value::text))),
        "Request.query" => lookup(&r, "query", &txt(1)).map(|v| as_text(v, || format!("query: {}", txt(1)))).transpose().map(Value::opt),
        "Request.header" => Ok(Value::opt(lookup(&r, "headers", &txt(1).to_lowercase()))),
        "Request.body" => match (r.field("body"), body_text(&r)) {
            (_, None) => fail(NOT_TEXT, not_text("the body")),
            (Some(Value::Bytes(_)), Some(text)) => Ok(Value::text(text)),
            (body, _) => Ok(body.cloned().unwrap_or_default()),
        },
        "Request.json" => body_text(&r).map_or(Ok(None), parse_json).map(|j| Value::opt(j.map(Value::json))),
        "Request.cookie" => {
            let c = parse_cookies(lookup(&r, "headers", "cookie").as_ref().and_then(|v| v.as_str()));
            let n = txt(1);
            Ok(Value::opt(c.into_iter().find(|(k, _)| *k == n).map(|(_, v)| Value::text(cookie_read(&v)))))
        }
        "Request.form" => {
            let n = txt(1);
            form_of(&r).into_iter().find(|(k, _)| *k == n).map(|(_, v)| as_text(v, || format!("form: {n}"))).transpose().map(Value::opt)
        }
        "Request.formAll" => values_of(form_of(&r), "form", &txt(1)),
        // Set by the server from the proxy header it was told to trust, else the socket's peer; "" in tests.
        "Request.id" => Ok(Value::opt(r.field("id").filter(|v| v.as_str().is_some()).cloned())),
        "Request.clientIp" => Ok(r.field("clientIp").cloned().filter(|v| v.as_str().is_some()).unwrap_or_else(|| Value::text(""))),
        "Request.withClientIp" => Ok(with(&r, "clientIp", Value::text(txt(1)))),
        "Request.files" => Ok(Value::list(files_of(&r).iter().map(upload_value).collect())),
        "Request.file" => {
            let n = txt(1);
            Ok(Value::opt(files_of(&r).iter().find(|f| f.field("field").and_then(|v| v.as_str()) == Some(n.as_str())).map(upload_value)))
        }
        "Request.fileBytes" => {
            let u = arg(1);
            let sha = u.field("sha256").and_then(|v| v.as_str()).unwrap_or_default();
            let file = files_of(&r).iter().find(|f| f.field("sha256").and_then(|v| v.as_str()) == Some(sha));
            match file.and_then(|f| f.field(FILE_BYTES)) {
                Some(b @ Value::Bytes(_)) => Ok(b.clone()),
                _ if file.is_some() => {
                    fail("runtime", "Request.fileBytes: Files.receive saved this file and holds none of it; Response.file serves it by its sha256")
                }
                _ => fail("runtime", "Request.fileBytes takes a file of the same request (from Request.file or Request.files)"),
            }
        }
        "Request.withCookie" => {
            let pair = format!("{}={}", txt(1), cookie_sent(&txt(2)));
            let cookie = match lookup(&r, "headers", "cookie").and_then(|v| v.as_str().map(String::from)) {
                Some(prev) if !prev.is_empty() => format!("{prev}; {pair}"),
                _ => pair,
            };
            Ok(with_in(&r, "headers", "cookie", &cookie))
        }
        "Request.withFile" => {
            let bytes = txt(4).into_bytes();
            let mut info = Fields::new();
            info.insert("field".into(), Value::text(txt(1)));
            info.insert("filename".into(), Value::text(txt(2)));
            info.insert("contentType".into(), Value::text(txt(3)));
            info.insert("size".into(), Value::Int(bytes.len() as i64));
            info.insert("sha256".into(), Value::text(hex::encode(Sha256::digest(&bytes))));
            info.insert(FILE_BYTES.into(), Value::Bytes(Arc::new(bytes)));
            let mut files: Vec<Value> = files_of(&r).to_vec();
            files.push(Value::obj(info));
            Ok(with(&r, "files", Value::list(files)))
        }

        "Response.withCookie" => set_cookie(&r, &txt(1), &txt(2), None),
        "Response.withCookieFor" => set_cookie(&r, &txt(1), &txt(2), Some(&arg(3))),
        "Response.expireCookie" => set_cookie(&r, &txt(1), "", Some(&Value::Int(0))),
        // Every Set-Cookie for that name gone (a response from elsewhere may not set it).
        "Response.withoutCookie" => {
            let n = txt(1);
            let hs: Vec<Value> = headers_of(&r)
                .into_iter()
                .filter(|(k, v)| !(k == "set-cookie" && v.split(['=', ';']).next().map(js_trim) == Some(n.as_str())))
                .map(|(k, v)| pair(&k, &v))
                .collect();
            Ok(with(&r, "headers", Value::list(hs)))
        }
        "Response.withCookieOpts" => cookie_options(&txt(1), &arg(3)).and_then(|(a, max_age)| set_cookie_with(&r, &txt(1), &txt(2), max_age.as_ref(), a)),
        "Cookie.defaults" => Ok(cookie_defaults()),
        "Response.file" => (|| {
            let h = txt(0);
            if !is_sha256(&h) {
                return fail("runtime", format!("Response.file takes the sha256 Files.save returned, not {}", utf16_slice(&quote(&h), 0, 80)));
            }
            check_header("content-type", &txt(1), false)?;
            let mut headers = vec![("content-type", txt(1)), ("x-content-type-options", "nosniff".to_string())];
            if active_type(&txt(1)) {
                headers.push(("content-disposition", "attachment".into()));
            }
            Ok(resp(200, headers, "", vec![("file", Value::text(h))]))
        })(),
        // Unnamed events (only id: and data: lines), so a browser's EventSource.onmessage sees them.
        "Response.events" => topics(&arg(0)).map(|ts| resp(200, vec![], "", vec![("stream", stream("events", vec![("topics", ts)]))])),
        // Each event named after its topic (an event: line): read with addEventListener(topic, ...).
        "Response.namedEvents" => {
            topics(&arg(0)).map(|ts| resp(200, vec![], "", vec![("stream", stream("events", vec![("topics", ts), ("named", Value::Bool(true))]))]))
        }
        "Response.socket" => topics(&arg(0)).map(|ts| resp(101, vec![], "", vec![("stream", stream("socket", vec![("topics", ts), ("onMessage", arg(1))]))])),
        "Response.binarySocket" => topics(&arg(0))
            .map(|ts| resp(101, vec![], "", vec![("stream", stream("socket", vec![("topics", ts), ("onMessage", arg(1)), ("binary", Value::Bool(true))]))])),
        // The same, with onOpen: it runs once right after the upgrade, and what it returns is sent first.
        "Response.socketWith" => {
            topics(&arg(0)).map(|ts| resp(101, vec![], "", vec![("stream", stream("socket", vec![("topics", ts), ("onOpen", arg(1)), ("onMessage", arg(2))]))]))
        }
        "Response.binarySocketWith" => topics(&arg(0)).map(|ts| {
            resp(
                101,
                vec![],
                "",
                vec![("stream", stream("socket", vec![("topics", ts), ("onOpen", arg(1)), ("onMessage", arg(2)), ("binary", Value::Bool(true))]))],
            )
        }),
        "Live.app" => Ok(resp(
            200,
            page_headers(),
            "",
            vec![("stream", stream("live", vec![("title", Value::text(txt(0))), ("init", arg(1)), ("update", arg(2)), ("view", arg(3))]))],
        )),
        "Live.appWith" => Ok(resp(
            200,
            page_headers(),
            "",
            vec![("stream", stream("live", vec![("title", Value::text(txt(0))), ("init", arg(1)), ("update", arg(2)), ("view", arg(3)), ("subs", arg(4))]))],
        )),
        "Sub.topic" => topics(&Value::list(vec![arg(0)])).map(|_| Value::ctor("Sub.topic", vec![arg(0), arg(1)])),
        "Sub.task" => match arg(0) {
            Value::Text(k) if !k.is_empty() && k.len() <= 200 => Ok(Value::ctor("Sub.task", vec![arg(0), arg(1), arg(2)])),
            other => fail("runtime", format!("Sub.task: the key is 1 to 200 characters of text, not {}", crate::structural::js_string(&other))),
        },
        "Sub.every" => match arg(0) {
            Value::Int(ms) if (1000..(1 << 53)).contains(&ms) => Ok(Value::ctor("Sub.every", vec![arg(0), arg(1)])),
            other => fail("runtime", format!("Sub.every waits at least 1000 ms, not {}", crate::structural::js_string(&other))),
        },

        "Json.parse" => parse_json(&txt(0)).map(|j| Value::opt(j.map(Value::json))),
        "Json.object" => json_object(&arg(0), &arg(1)),
        "Json.get" => Ok(Value::opt(match j(0) {
            serde_json::Value::Object(o) => o.get(&txt(1)).cloned().map(Value::json),
            _ => None,
        })),
        "Json.at" => Ok(Value::opt(match (j(0), arg(1)) {
            (serde_json::Value::Array(xs), Value::Int(i)) if i >= 0 && (i as usize) < xs.len() => Some(Value::json(xs[i as usize].clone())),
            _ => None,
        })),
        "Json.text" => Ok(Value::opt(j(0).as_str().map(Value::text))),
        "Json.int" => Ok(Value::opt(match j(0) {
            serde_json::Value::Number(n) => json_int(n).map(Value::Int),
            _ => None,
        })),
        "Json.bool" => Ok(Value::opt(j(0).as_bool().map(Value::Bool))),
        "Json.list" => Ok(Value::opt(match j(0) {
            serde_json::Value::Array(xs) => Some(Value::list(xs.iter().cloned().map(Value::json).collect())),
            _ => None,
        })),
        "Json.keys" => Ok(Value::list(match j(0) {
            serde_json::Value::Object(o) => o.keys().map(Value::text).collect(),
            _ => vec![],
        })),
        "Json.isNull" => Ok(Value::Bool(j(0).is_null())),
        _ => return None,
    })
}

const BODY_METHODS: [&str; 3] = ["POST", "PUT", "PATCH"];

/// A parameter type's `t` tag ("Text", "Int", "Request", ...).
pub fn type_tag_of(t: &Type) -> String {
    serde_json::to_value(t).ok().and_then(|v| v.get("t").and_then(|x| x.as_str()).map(str::to_string)).unwrap_or_default()
}

/// Why a definition cannot serve `route`, or None if it can. It takes either one Request, or one
/// Text per `:param` in the path plus the body (Text) for POST/PUT/PATCH. (A handler that takes
/// typed parameters is served by a definition that takes the Request.)
pub fn route_signature_problem(route: &str, params: &[String]) -> Option<String> {
    if crate::schedule::is_schedule_key(route) {
        return crate::schedule::signature_problem(route, params);
    }
    if route == crate::router::ROUTER {
        return None;
    }
    let mut sp = route.split(' ');
    let method = sp.next().unwrap_or("");
    let pattern = sp.next().unwrap_or("");
    if params.len() == 1 && params[0] == "Request" {
        return None;
    }
    // Any method, or no route at all: whether a body comes is not known, so the whole Request.
    if method == "ANY" || route == crate::router::FALLBACK {
        let what = if method == "ANY" { "answers any method" } else { "answers what no route matches" };
        let takes = if params.is_empty() { "nothing".to_string() } else { params.join(", ") };
        return Some(format!("{route} {what}, so its handler takes one Request, or typed parameters such as Path<T>; this one takes {takes}"));
    }
    // `:name` parts, and a last `*name` that takes the rest of the path.
    let names: Vec<&str> = pattern.split('/').filter(|p| p.starts_with(':') || p.starts_with('*')).collect();
    let body = BODY_METHODS.contains(&method);
    let want = names.len() + usize::from(body);
    let mut shape: Vec<String> = names.iter().map(|n| n[1..].to_string()).collect();
    if body {
        shape.push("body".into());
    }
    let mut kinds = vec![];
    if !names.is_empty() {
        kinds.push("path parts are Text or Int");
    }
    if body {
        kinds.push("the body is Text");
    }
    let want_text =
        if shape.is_empty() { "no parameters".to_string() } else { format!("{} ({}): {}", counted(want, "parameter"), shape.join(", "), kinds.join(", ")) };
    let bad = params.iter().enumerate().any(|(i, p)| !(p == "Text" || (p == "Int" && i < names.len() && !names[i].starts_with('*'))));
    if params.len() != want || bad {
        let takes = if params.is_empty() { "nothing".to_string() } else { params.join(", ") };
        return Some(format!("{route} needs a handler that takes one Request, typed parameters such as Path<T>, or {want_text}; this one takes {takes}"));
    }
    None
}

/// What a handler declared to return, as it changes the answer: `Result<T, E>` with an
/// `HttpError` or `Response` error, or a bare `HttpError`. Other types answer by value (render).
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Answers {
    ByValue,
    /// `Result<T, HttpError>` or `Result<T, Response>`: Ok answers as T would, Err as the error.
    Result,
    HttpError,
}

fn is_named(t: &Type, name: &str) -> bool {
    matches!(t, Type::Named { h, .. } if h == name)
}

/// What the `Ok` and the `Err` of a `Result` hold.
fn result_of(t: &Type) -> Option<(&Type, &Type)> {
    match t {
        Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => Some((&a[0], &a[1])),
        _ => None,
    }
}

/// The rule for a handler's declared return type (see `Answers`).
pub fn answers(ret: &Type) -> Answers {
    match result_of(ret) {
        Some((_, e)) if is_named(e, "HttpError") || *e == Type::Response => Answers::Result,
        None if is_named(ret, "HttpError") => Answers::HttpError,
        _ => Answers::ByValue,
    }
}

/// What the answer to a `None` says. A person whose browser asks for a page gets one instead
/// (`says_nothing`).
const NOT_FOUND: &str = "not found";

/// The answer to a `None`.
pub(crate) fn not_found() -> R<Value> {
    error_response(&Value::Int(404), NOT_FOUND)
}

/// Whether an answer says no more than a `None` does.
pub fn says_nothing(status: u16, body: &str) -> bool {
    status == 404 && body == error_body(error_code(404), NOT_FOUND)
}

/// What a handler's value means as a response, as a Response value: Text is 200 text, Unit
/// 204, a Response itself, Html a page, None 404, Some its value, anything else 200 JSON. The
/// server answers by this (`wire::render`), and so do routes behind guards and layers, which
/// turn their handler's value into a Response inside the run (`router`).
pub fn render_value(v: &Value) -> R<Value> {
    render_value_by(v, &|x| to_wire_json(x, 0).map(Value::json))
}

/// `render_value`, for a value whose JSON `json` gives.
pub(crate) fn render_value_by(v: &Value, json: &dyn Fn(&Value) -> R<Value>) -> R<Value> {
    const TEXT: &str = "text/plain; charset=utf-8";
    match v {
        Value::Text(s) => Ok(resp(200, vec![("content-type", TEXT.to_string())], s, vec![])),
        Value::Unit => Ok(resp(204, vec![], "", vec![])),
        Value::Obj(_) if v.tag() == Some("resp") => Ok(v.clone()),
        Value::Obj(_) if v.tag() == Some("html") => crate::html::html_response(&Value::Int(200), v),
        Value::Ctor(c) if &*c.c == "None" => not_found(),
        Value::Ctor(c) if &*c.c == "Some" => render_value_by(&c.a[0], json),
        other => Ok(resp(200, vec![("content-type", "application/json".to_string())], &json_text(&json(other)?), vec![])),
    }
}

/// A handler's value as a Response value, by the rule its declared return type gives (`answers`).
pub fn render_value_as(v: &Value, rule: Answers) -> R<Value> {
    match (rule, v) {
        (Answers::Result, Value::Ctor(c)) if &*c.c == "Ok" => render_value(&c.a[0]),
        (Answers::Result, Value::Ctor(c)) if &*c.c == "Err" => match &c.a[0] {
            r @ Value::Obj(_) if r.tag() == Some("resp") => Ok(r.clone()),
            e => error_to_response(e),
        },
        (Answers::HttpError, e) => error_to_response(e),
        _ => render_value(v),
    }
}

/// Why `promote` refuses what a route's handler returns, or None. `own_err`: its `Err` is answered
/// through an `impl Respond`.
///
/// An error is answered as one where the type has it on the outside: as the `Err` of a `Result`, if
/// that is an `HttpError`, a `Response` or has an impl, or as a bare `HttpError`. Anywhere else it
/// would go out as data, with a 200.
pub fn return_problem(route: &str, ret: &Type, own_err: bool, show: &dyn Fn(&Type) -> String) -> Option<String> {
    let result = result_of(ret);
    if let Some((_, err)) = result.filter(|_| !own_err && answers(ret) == Answers::ByValue) {
        let e = show(err);
        let own = matches!(err, Type::Named { h, .. } if !is_builtin_typedef(h));
        let or_impl = if own { format!(", or answer it with `impl Respond<{e}> {{ fn respond(e: {e}): Response {{ ... }} }}`") } else { String::new() };
        return Some(format!(
            "{route} returns a Result whose error is {e}; a handler's Err must be an HttpError or a Response, so map it first, as in `std.Result.mapErr(r, HttpError.badRequest)?`{or_impl}"
        ));
    }
    let inside = match (result, ret) {
        (Some((ok, _)), _) => in_options(ok),
        (None, Type::Option { a }) => in_options(a),
        _ => return None,
    };
    let instead = match result_of(inside) {
        Some((_, err)) if result.is_some() => {
            let of = if is_named(err, "HttpError") { "r?" } else { "std.Result.mapErr(r, HttpError.badRequest)?" };
            format!("take the inner Result apart first, as in `{of}`")
        }
        Some((ok, err)) => {
            let ok = Type::Option { a: Box::new(ok.clone()) };
            format!("put the Result on the outside: {}", show(&Type::Named { h: "Result".into(), args: Some(vec![ok, err.clone()]) }))
        }
        None if is_named(inside, "HttpError") => "return it as an Err, as in Result<Text, HttpError>".to_string(),
        None => return None,
    };
    Some(format!("{route} returns {}, whose inner error would go out as data, with a 200; {instead}", show(ret)))
}

/// Pairs of routes that match exactly the same paths, like `GET /:code` and `GET /:id`.
pub fn ambiguous_routes<S: AsRef<str>>(routes: &[S]) -> Vec<(String, String)> {
    let shape = |r: &str| {
        let mut sp = r.split(' ');
        let m = sp.next().unwrap_or("");
        let p = sp.next().unwrap_or("");
        let parts: Vec<&str> = p
            .split('/')
            .filter(|x| !x.is_empty())
            .map(|x| {
                if x.starts_with(':') {
                    ":"
                } else if x.starts_with('*') {
                    "*"
                } else {
                    x
                }
            })
            .collect();
        format!("{m} {}", parts.join("/"))
    };
    let mut seen: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut out = vec![];
    for r in routes {
        let r = r.as_ref();
        if crate::schedule::is_schedule_key(r) || r == crate::router::ROUTER || r == crate::router::FALLBACK {
            continue;
        }
        let k = shape(r);
        match seen.get(&k) {
            Some(prev) => out.push((prev.clone(), r.to_string())),
            None => {
                seen.insert(k, r.to_string());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_value_of_a_name_wins() {
        let pairs = |v: &[(&str, &str)]| v.iter().map(|(k, x)| (k.to_string(), x.to_string())).collect::<Vec<_>>();
        assert_eq!(texts(&sent_in(&asked("/p?b=1&a=2&b=3&a=4&c"), "query")), pairs(&[("b", "1"), ("a", "2"), ("c", "")]));
        assert_eq!(parse_cookies(Some("b=1; a=\"2\"; b=3; =x; c")), pairs(&[("b", "1"), ("a", "2")]));
    }

    fn asked(path: &str) -> Value {
        make_request("GET", path, "", vec![], vec![])
    }

    fn texts(sent: &[(String, Value)]) -> Vec<(String, String)> {
        sent.iter().map(|(k, v)| (k.clone(), v.as_str().unwrap_or("no text").to_string())).collect()
    }

    #[test]
    fn a_form_is_read_as_the_url_standard_has_it_but_keeps_what_is_no_text() {
        for sent in ["", "a=1&b=2", "a", "=b", "a=b=c", "&&a=1&", "a+b=c+d%2B", "%61=%62", "a=%zz%4", "caf\u{e9}=\u{e9}", "a=%EF%BF%BD"] {
            let standard: Vec<(String, String)> = url::form_urlencoded::parse(sent.as_bytes()).into_owned().collect();
            assert_eq!(texts(&form_pairs(sent.as_bytes())), standard, "{sent}");
        }
        for sent in [&b"a=caf%E9"[..], b"a=caf\xE9", b"a=caf%C3"] {
            let [(name, Value::Bytes(value))] = &form_pairs(sent)[..] else { panic!("{sent:?}") };
            assert_eq!((name.as_str(), &value[..3], value.len()), ("a", &b"caf"[..], 4));
        }
    }

    #[test]
    fn a_query_goes_on_as_it_was_written() {
        for query in ["a=1&b=2", "a=1&b=2&a=3", "wsdl", "a=b%20c", "a=b+c", "a=10:30,11:30", "a=caf%E9", "a=%C3%A9", "a=e%CC%81", "=x", "a==&&b", ""] {
            assert_eq!(query_sent(&asked(&format!("/p?{query}"))), query);
        }
        // Only what the first of each name doesn't say is kept besides.
        assert_eq!(["/p?x=1&y=a%20b", "/p?x=1&x=2"].map(|path| asked(path).field(QUERY_SENT).is_some()), [false, true]);
        let put = |path: &str, name: &str| {
            let r = call("Request.withQuery", &[asked(path), Value::text(name), Value::text("9 9")]).unwrap().ok().unwrap();
            let values = call("Request.queryAll", &[r.clone(), Value::text(name)]).unwrap().ok().unwrap();
            assert_eq!(values.as_list().unwrap().iter().map(|v| v.as_str().unwrap()).collect::<Vec<_>>(), ["9 9"], "{path} {name}");
            query_sent(&r)
        };
        assert_eq!(put("/p", "a"), "a=9%209");
        assert_eq!(put("/p?a=1&b=2", "a"), "a=9%209&b=2");
        assert_eq!(put("/p?wsdl&a=1&b=x+y&%61=3&c=4", "a"), "wsdl&a=9%209&b=x+y&c=4");
        assert_eq!(put("/p?wsdl&b=1&b=2", "a"), "wsdl&b=1&b=2&a=9%209");
    }

    #[test]
    fn a_path_is_one_on_this_server_and_begins_with_one_slash() {
        for (asked, path, query) in [
            ("/", "/", None),
            ("", "/", None),
            ("?q=1", "/", Some("q=1")),
            ("*", "/*", None),
            ("https://example.com/a/b?q=//c", "/a/b", Some("q=//c")),
            ("/a/./b/../c/", "/a/c/", None),
            ("/a//b", "/a//b", None),
            ("//a/b", "/a/b", None),
            ("///a//b?q", "/a//b", Some("q")),
            ("//", "/", None),
            ("/.//a", "/a", None),
            ("/a/..//b", "/b", None),
            ("/\\a", "/a", None),
            ("\\\\a", "/a", None),
            ("/\t/a", "/a", None),
            ("//a:x@b:99999/c", "/a:x@b:99999/c", None),
            ("/%2Fa", "/%2Fa", None),
            ("/caf\u{e9}", "/caf%C3%A9", None),
        ] {
            assert_eq!(path_and_query(asked), (path.to_string(), query.map(String::from)), "{asked:?}");
        }
    }

    #[test]
    fn a_cookie_holds_any_text() {
        for as_it_is in ["", "ada", "Zm9v/YmFy+==", "a=b&c", "(x)[y]{z}|<w>!#$'*-.^_`~:?@"] {
            assert_eq!((cookie_sent(as_it_is).as_str(), cookie_read(as_it_is).as_str()), (as_it_is, as_it_is));
        }
        for (value, sent) in [
            ("Ann Lee", "Ann%20Lee"),
            ("Jos\u{e9}", "Jos%C3%A9"),
            ("a; Domain=x, \"b\"\\\r\n", "a%3B%20Domain=x%2C%20%22b%22%5C%0D%0A"),
            ("100%25", "100%2525"),
            ("\u{0}\u{7f}", "%00%7F"),
        ] {
            assert_eq!((cookie_sent(value).as_str(), cookie_read(sent).as_str()), (sent, value));
        }
        // What another program set may not be written so.
        for (sent, value) in [("100%", "100%"), ("a%zz+b", "a%zz+b"), ("%FF%20", "%FF%20"), ("%7B%22a%22%3A1%7D", "{\"a\":1}")] {
            assert_eq!(cookie_read(sent), value);
        }
    }

    #[test]
    fn a_redirect_to_a_path_stays_on_this_site_and_its_address_is_one() {
        for fine in ["/", "/a?b=/c#d", "/a//b", "/a%20b", "", "?page=2", "#top", "notes/7", "https://example.com//a", "mailto:ann@example.com"] {
            assert_eq!(location(fine).ok().as_deref(), Some(fine));
        }
        for (given, sent) in [
            ("/s\u{f8}k/a b?q=\"x\"", "/s%C3%B8k/a%20b?q=%22x%22"),
            ("/a\\b\t", "/a%5Cb"),
            ("https://example.com/{a|b}", "https://example.com/%7Ba%7Cb%7D"),
            (" /a ", "/a"),
        ] {
            assert_eq!(location(given).ok().as_deref(), Some(sent));
        }
        for away in ["//example.com", "///example.com/a", "/\\example.com", "\\\\example.com", "/\t/example.com", " //example.com", "//", "//["] {
            assert!(location(away).is_err(), "{away}");
        }
    }
}
