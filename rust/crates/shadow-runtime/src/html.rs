//! HTML values: pages and fragments built from markup, escaped when sent.
//!
//! An Html value is `{$:"html", n}` where n is a node: text, a list of nodes, an
//! element `{e, a: [[name, value]], c: [nodes], on?: [[event, handler]]}`, a page
//! `{page, body}`, or `{map, c}`. Nothing in it is ever raw HTML.

use crate::eval::{R, encodable, fail};
use crate::items::Items;
use crate::value::*;
use base64::Engine;
use sha2::{Digest, Sha256};
use shadow_lang::lexer::early;
use std::collections::HashSet;
use std::sync::OnceLock;

/// The live script: the only script a page runs (data/live.js).
pub const LIVE_JS: &str = include_str!("../data/live.js");
/// A small classless stylesheet, so a page looks reasonable before it has its own.
pub const BASE_CSS: &str = include_str!("../data/base.css");
/// The page's speculation rules: the browser fetches a same-site link's page while the pointer
/// rests on it (or as it is pressed), so the click finds it already there. Only links that opt in
/// with `live-prefetch` (on the link or on an element around it) are fetched, since a GET that
/// changes something must not run because a pointer passed over it; `live-prefetch="off"` opts a
/// link or a part of the page back out. Data, not code: the CSP allows it by its hash.
pub const PREFETCH_RULES: &str = r#"{"prefetch":[{"source":"document","where":{"and":[{"selector_matches":"[live-prefetch] a[href^='/'], a[live-prefetch][href^='/']"},{"not":{"selector_matches":"[live-prefetch=off] a, a[live-prefetch=off], a[href^='//'], a[download], a[target]"}}]},"eagerness":"moderate"}]}"#;

/// Elements that have no closing tag.
pub const VOID: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// Elements that run code or change where the page's links go.
pub fn blocked_tag(tag: &str) -> Option<&'static str> {
    Some(match tag {
        "script" => "pages cannot carry their own scripts; use the live attributes (`live`, `live-src`) for forms and updates",
        "base" => "<base> changes where every link on the page goes",
        "object" | "embed" | "applet" => "plugins can run code",
        "frame" | "frameset" => "use <iframe> instead",
        "animate" | "set" => "SVG animation can rewrite links into scripts",
        "handler" | "listener" => "SVG handlers run script",
        "foreignobject" => "it can hold HTML outside these checks",
        crate::island::TAG => "only Island.of makes one",
        _ => return None,
    })
}

/// Why an attribute name cannot be used, or None.
pub fn blocked_attr(name: &str) -> Option<&'static str> {
    let n = lower(name);
    if n.starts_with("on") {
        return Some("event handler attributes run script; use the live attributes (`live`, `live-src`) instead");
    }
    match &*n {
        "srcdoc" => Some("srcdoc holds a whole HTML document outside these checks"),
        "live-on" | "live-app" => Some("set by Live.app: events are written `on:click={msg}`"),
        "http-equiv" => Some("http-equiv can redirect the page or change its security headers"),
        _ => None,
    }
}

/// Attributes that mean something by being there; a true Bool writes them bare.
const BOOLEAN_ATTRS: &[&str] = &[
    "allowfullscreen",
    "async",
    "autofocus",
    "autoplay",
    "checked",
    "controls",
    "default",
    "defer",
    "disabled",
    "formnovalidate",
    "hidden",
    "inert",
    "ismap",
    "itemscope",
    "loop",
    "multiple",
    "muted",
    "nomodule",
    "novalidate",
    "open",
    "playsinline",
    "readonly",
    "required",
    "reversed",
    "selected",
    "live",
    "live-app",
    "live-auto",
    "live-prefetch",
];

/// Attributes whose value is a URL: only http(s), mailto and tel links, and paths, are kept.
pub const URL_ATTRS: &[&str] = &[
    "href",
    "src",
    "action",
    "formaction",
    "cite",
    "poster",
    "background",
    "data",
    "codebase",
    "ping",
    "manifest",
    "xlink:href",
    "live-src",
    "live-events",
    "live-then",
];

/// A link that cannot run script. Anything else becomes about:invalid (the link goes nowhere).
pub fn safe_url(u: &str) -> String {
    // Browsers ignore these characters inside a scheme ("java\tscript:"), so drop them before looking.
    let t: String = u.chars().filter(|&c| !((c as u32) <= 0x20 || (0x7f..=0x9f).contains(&(c as u32)))).collect();
    let mut chars = t.chars();
    let scheme_ok = |s: &str| matches!(s.to_ascii_lowercase().as_str(), "http" | "https" | "mailto" | "tel");
    match chars.next() {
        Some(c) if c.is_ascii_alphabetic() => {}
        _ => return u.to_string(),
    }
    let Some(colon) = t.find(':') else { return u.to_string() };
    let scheme = &t[..colon];
    if !scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '.' || c == '-') {
        return u.to_string();
    }
    if scheme_ok(scheme) { u.to_string() } else { "about:invalid#blocked".into() }
}

/// What the attribute `name` says, `rel` or `as`, without the words that it can't say ([early]).
pub fn safe_words(name: &str, says: &str) -> String {
    if !says.split_ascii_whitespace().any(|w| early(name, w)) {
        return says.to_string();
    }
    says.split_ascii_whitespace().filter(|w| !early(name, w)).collect::<Vec<_>>().join(" ")
}

pub fn escape_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped(&mut out, s, false);
    out
}

pub fn escape_attr(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    push_escaped(&mut out, s, true);
    out
}

/// Unicode takes a `>` with this mark after it for one character, `≯`. A text may begin with it,
/// right after the `>` of a tag, and normalizing the page (every Text is) would leave the tag open.
const STROKE: char = '\u{338}';

/// Append `s` escaped, in one pass: `&`, `<` and `>`, and in an attribute also `"` and `'`.
/// Text with nothing to escape is copied as it is.
fn push_escaped(out: &mut String, s: &str, attr: bool) {
    let s = match s.strip_prefix(STROKE) {
        Some(rest) if !attr => {
            out.push_str("&#824;");
            rest
        }
        _ => s,
    };
    let special = |b: u8| matches!(b, b'&' | b'<' | b'>') || (attr && matches!(b, b'"' | b'\''));
    let mut from = 0;
    for (i, b) in s.bytes().enumerate() {
        if !special(b) {
            continue;
        }
        // Every special character is ASCII, so `i` is a character boundary.
        out.push_str(&s[from..i]);
        out.push_str(match b {
            b'&' => "&amp;",
            b'<' => "&lt;",
            b'>' => "&gt;",
            b'"' => "&quot;",
            _ => "&#39;",
        });
        from = i + 1;
    }
    out.push_str(&s[from..]);
}

/// A name in lower case, borrowed when it already is (names are almost always ASCII lower case).
fn lower(s: &str) -> std::borrow::Cow<'_, str> {
    if s.bytes().any(|b| b.is_ascii_uppercase() || b >= 0x80) { std::borrow::Cow::Owned(s.to_lowercase()) } else { std::borrow::Cow::Borrowed(s) }
}

fn is_tag(t: &str) -> bool {
    // /^[a-z][a-z0-9]*(-[a-z0-9]+)*$/
    let mut parts = t.split('-');
    let first = parts.next().unwrap_or_default();
    let mut fc = first.chars();
    if !fc.next().is_some_and(|c| c.is_ascii_lowercase()) || !fc.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
        return false;
    }
    parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()))
}

fn is_attr_name(n: &str) -> bool {
    // /^[a-zA-Z_:][a-zA-Z0-9_:.-]*$/
    let mut cs = n.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == ':') && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '-'))
}

// ---------- building ----------

pub fn html(n: Value) -> Value {
    let mut f = Fields::with_capacity(2);
    f.insert("$".into(), Value::text("html"));
    f.insert("n".into(), n);
    Value::obj(f)
}

pub fn attr(name: &str, v: Option<Text>) -> R<Value> {
    if !is_attr_name(name) {
        return fail("runtime", format!("{} is not an attribute name", utf16_slice(&quote(name), 0, 80)));
    }
    if let Some(why) = blocked_attr(name) {
        return fail("runtime", format!("attribute {name} is not allowed: {why}"));
    }
    let n = lower(name);
    let v = match v {
        Some(v) if URL_ATTRS.contains(&&*n) => Value::text(safe_url(&v)),
        Some(v) if n == "rel" || n == "as" => Value::text(safe_words(&n, &v)),
        Some(v) => Value::Text(v),
        None => Value::Unit,
    };
    let mut f = Fields::with_capacity(3);
    f.insert("$".into(), Value::text("attr"));
    f.insert("n".into(), Value::text(&*n));
    f.insert("v".into(), v);
    Ok(Value::obj(f))
}

/// Whether any node in `ns`, with nested lists flattened and empty texts left out, passes `f`.
fn any_flat(ns: &[Value], f: &mut impl FnMut(&Value) -> bool) -> bool {
    let mut todo: Vec<&Value> = ns.iter().collect();
    while let Some(n) = todo.pop() {
        match n {
            Value::List(xs) => todo.extend(xs.iter()),
            Value::Text(s) if s.is_empty() => {}
            other if f(other) => return true,
            _ => {}
        }
    }
    false
}

pub fn element(tag: &str, attrs: &Items, children: &Items) -> R<Value> {
    if !is_tag(tag) {
        return fail("runtime", format!("{} is not an element name (lower case letters, digits and dashes)", utf16_slice(&quote(tag), 0, 80)));
    }
    if let Some(why) = blocked_tag(tag) {
        return fail("runtime", format!("<{tag}> is not allowed: {why}"));
    }
    let kids: Vec<Value> = children.iter().map(|c| c.field("n").cloned().unwrap_or_default()).collect();
    if VOID.contains(&tag) && any_flat(&kids, &mut |_| true) {
        return fail("runtime", format!("<{tag}> cannot have children"));
    }
    if tag == "style" && any_flat(&kids, &mut |k| !matches!(k, Value::Text(_))) {
        return fail("runtime", "<style> holds only text");
    }
    let mut a: Vec<(Text, Text)> = Vec::with_capacity(attrs.len());
    let mut on: Vec<(Text, Value)> = Vec::new();
    // The first of each name counts. A few names are compared one by one; many are looked up.
    let many = attrs.len() > 16;
    let mut names: HashSet<(bool, Text)> = HashSet::new();
    for x in attrs {
        let n = match x.field("n") {
            Some(Value::Text(t)) => t.clone(),
            _ => Text::default(),
        };
        if let Some(ev) = x.field("ev") {
            let new = if many { names.insert((true, n.clone())) } else { !on.iter().any(|(k, _)| *k == n) };
            if new {
                on.push((n, ev.clone()));
            }
        } else if let Some(Value::Text(v)) = x.field("v") {
            let new = if many { names.insert((false, n.clone())) } else { !a.iter().any(|(k, _)| *k == n) };
            if new {
                a.push((n, v.clone()));
            }
        }
    }
    let mut f = Fields::with_capacity(if on.is_empty() { 3 } else { 4 });
    f.insert("e".into(), Value::text(tag));
    f.insert("a".into(), Value::list(a.into_iter().map(|(k, v)| Value::list(vec![Value::Text(k), Value::Text(v)])).collect()));
    f.insert("c".into(), Value::list(kids));
    if !on.is_empty() {
        f.insert("on".into(), Value::list(on.into_iter().map(|(k, v)| Value::list(vec![Value::Text(k), v])).collect()));
    }
    Ok(html(Value::obj(f)))
}

// ---------- rendering ----------

pub fn render_html(n: &Value) -> String {
    // What is still to write, last first: a view built by recursion nests its fragments as deep
    // as it has rows, so this is a list rather than recursion.
    enum Next<'a> {
        /// A node, and the element it is in.
        Node(&'a Value, &'a str),
        Close(&'a str),
        EndPage,
    }
    let mut out = String::new();
    let mut next = vec![Next::Node(n, "")];
    while let Some(n) = next.pop() {
        match n {
            Next::Close(e) => {
                out.push_str("</");
                out.push_str(e);
                out.push('>');
            }
            Next::EndPage => out.push_str("</body></html>"),
            Next::Node(x, parent) => match x {
                Value::Text(s) => {
                    // <style> is raw text to the browser: entities are not decoded there, and only `</style` can end it.
                    if parent == "style" {
                        let mut from = 0;
                        if s.starts_with(STROKE) {
                            out.push_str("\\338 ");
                            from = STROKE.len_utf8();
                        }
                        for (i, b) in s.bytes().enumerate() {
                            if b == b'<' {
                                out.push_str(&s[from..i]);
                                out.push_str("\\3C ");
                                from = i + 1;
                            }
                        }
                        out.push_str(&s[from..]);
                    } else {
                        push_escaped(&mut out, s, false);
                    }
                }
                Value::List(xs) => next.extend(xs.iter().rev().map(|c| Next::Node(c, parent))),
                Value::Obj(f) => {
                    if f.contains_key("page") {
                        out.push_str(&page_start(f.get("page").and_then(|t| t.as_str()).unwrap_or_default()));
                        next.push(Next::EndPage);
                        next.push(Next::Node(f.get("body").unwrap_or(&Value::Unit), "body"));
                        continue;
                    }
                    if f.contains_key("map") {
                        next.push(Next::Node(f.get("c").unwrap_or(&Value::Unit), parent));
                        continue;
                    }
                    let e = f.get("e").and_then(|t| t.as_str()).unwrap_or_default();
                    out.push('<');
                    out.push_str(e);
                    for kv in f.get("a").and_then(|a| a.as_list()).unwrap_or_default() {
                        let kv = kv.as_list().unwrap_or_default();
                        let k = kv.first().and_then(|x| x.as_str()).unwrap_or_default();
                        let v = kv.get(1).and_then(|x| x.as_str()).unwrap_or_default();
                        if v.is_empty() && BOOLEAN_ATTRS.contains(&k) {
                            out.push(' ');
                            out.push_str(k);
                        } else {
                            out.push(' ');
                            out.push_str(k);
                            out.push_str("=\"");
                            push_escaped(&mut out, v, true);
                            out.push('"');
                        }
                    }
                    out.push('>');
                    if VOID.contains(&e) {
                        continue;
                    }
                    next.push(Next::Close(e));
                    next.extend(f.get("c").and_then(|c| c.as_list()).unwrap_or_default().iter().rev().map(|c| Next::Node(c, e)));
                }
                // undefined and other values render as nothing useful; the checker keeps them out
                Value::Unit => out.push_str("null"),
                other => out.push_str(&crate::structural::js_string(other)),
            },
        }
    }
    out
}

fn page_start(title: &str) -> String {
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\"><title>{}</title><style>{BASE_CSS}</style><script>{LIVE_JS}</script><script type=\"speculationrules\">{PREFETCH_RULES}</script></head><body>",
        escape_text(title)
    )
}

/// The one script in a page that an island shows in a frame (`live-page`): it tells the island of links and forms. The frame has
/// an origin of its own and can load nothing.
pub(crate) const BRIDGE_JS: &str = include_str!("../live/bridge.js");

fn sha(s: &str) -> String {
    format!("sha256-{}", base64::engine::general_purpose::STANDARD.encode(Sha256::digest(s.as_bytes())))
}

/// The bridge as an island's script has it: its hash and itself.
pub(crate) fn bridge() -> String {
    format!("const bridge = {};", serde_json::json!([sha(BRIDGE_JS.trim()), BRIDGE_JS.trim()]))
}

/// What an engine (`live-engine`) runs in, served at [ENGINE_PATH] with [ENGINE_CSP]: only there may a page's code be
/// WebAssembly.
pub const ENGINE_JS: &str = include_str!("../live/engine.js");
pub const ENGINE_PATH: &str = "/_shadow/engine.js";
pub const ENGINE_CSP: &str = "default-src 'none'; script-src 'wasm-unsafe-eval'; connect-src 'self'";

/// Who may show a page in a frame, until `Layer.securityHeaders` names somebody.
pub const FRAMED_BY_NONE: &str = "frame-ancestors 'none'";
/// Where a page's pictures come from: the app itself, and what is written into the page. `Router.images` adds other sites.
pub(crate) const OWN_IMAGES: &str = "img-src 'self' data:";
/// Which sites a page tells its address when a link leads there, until that layer says it.
pub const PAGE_REFERRER: &str = "same-origin";

/// The policy every HTML response carries: no script but the live script (and the page's speculation rules) and what that
/// one loads (`strict-dynamic`), which is islands' scripts; no plugins, no <base>, no framing, nothing from other sites,
/// forms post only here. Styles may be inline.
pub fn csp() -> &'static str {
    static CSP: OnceLock<String> = OnceLock::new();
    CSP.get_or_init(|| {
        [
            "default-src 'self'".to_string(),
            format!("script-src '{}' '{}' '{}' 'strict-dynamic'", sha(LIVE_JS), sha(PREFETCH_RULES), sha(BRIDGE_JS.trim())),
            "worker-src 'self'".into(),
            "style-src 'self' 'unsafe-inline'".into(),
            OWN_IMAGES.into(),
            "object-src 'none'".into(),
            "base-uri 'none'".into(),
            FRAMED_BY_NONE.into(),
            "form-action 'self'".into(),
        ]
        .join("; ")
    })
}

/// Whether this policy is a page's, also where the app has a say in it.
pub fn is_page_policy(policy: &str) -> bool {
    // It has none in which scripts run.
    let scripts = csp().split_once("; style-src").map_or(csp(), |(start, _)| start);
    policy.starts_with(scripts)
}

/// What every page is sent with, unless a layer says otherwise.
pub(crate) fn page_headers() -> Vec<(&'static str, String)> {
    vec![
        ("content-type", "text/html; charset=utf-8".to_string()),
        ("content-security-policy", csp().to_string()),
        ("x-content-type-options", "nosniff".to_string()),
        ("referrer-policy", PAGE_REFERRER.to_string()),
    ]
}

pub fn html_response(status: &Value, h: &Value) -> R<Value> {
    let status = crate::http::check_status(status)?;
    Ok(crate::http::resp(status, page_headers(), &written(h)?, vec![]))
}

fn written(h: &Value) -> R<String> {
    let n = h.field("n").unwrap_or(&Value::Unit);
    encodable(n, "a page's HTML")?;
    Ok(render_html(n))
}

/// The first answer of a live view: the page with the view as it is after init, inside
/// the element the live script takes over. Its headers are those of what `Live.app` gave.
pub fn live_page(title: &str, view: &Value) -> R<String> {
    let body = match view {
        Value::Obj(f) if f.contains_key("page") => f.get("body").cloned().unwrap_or_default(),
        other => other.clone(),
    };
    let mut el = Fields::new();
    el.insert("e".into(), Value::text("div"));
    el.insert("a".into(), Value::list(vec![Value::list(vec![Value::text("live-app"), Value::text("")])]));
    el.insert("c".into(), Value::list(vec![body]));
    let mut page = Fields::new();
    page.insert("page".into(), Value::text(title));
    page.insert("body".into(), Value::obj(el));
    written(&html(Value::obj(page)))
}

/// Whether an answer is the first one of a live view. No other markup can say that.
pub fn is_live_page(html: &str) -> bool {
    html.contains("<div live-app>")
}

fn handler(k: &str, key: &str, v: Value) -> Value {
    let mut f = Fields::new();
    f.insert("k".into(), Value::text(k));
    f.insert(key.into(), v);
    Value::obj(f)
}

pub(crate) fn event_attr(n: &str, ev: Value) -> Value {
    let mut f = Fields::new();
    f.insert("$".into(), Value::text("attr"));
    f.insert("n".into(), Value::text(n));
    f.insert("v".into(), Value::Unit);
    f.insert("ev".into(), ev);
    Value::obj(f)
}

pub(crate) fn form_handler(f: Value, d: Value) -> Value {
    let mut h = Fields::new();
    h.insert("k".into(), Value::text("form"));
    h.insert("f".into(), f);
    h.insert("d".into(), d);
    Value::obj(h)
}

pub(crate) fn call(name: &str, a: &[Value]) -> Option<R<Value>> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    let txt = |i: usize| a.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let n_of = |v: &Value| v.field("n").cloned().unwrap_or_default();
    Some(match name {
        "Html.el" => element(&txt(0), arg(1).as_list().unwrap_or_default(), arg(2).as_list().unwrap_or_default()),
        "Html.text" => Ok(html(arg(0))),
        "Html.fragment" => Ok(html(Value::list(arg(0).as_list().unwrap_or_default().iter().map(n_of).collect()))),
        "Html.page" => {
            let mut f = Fields::new();
            f.insert("page".into(), arg(0));
            f.insert("body".into(), n_of(&arg(1)));
            Ok(html(Value::obj(f)))
        }
        "Html.render" => {
            let n = n_of(&arg(0));
            encodable(&n, "a Text of HTML").map(|()| Value::text(render_html(&n)))
        }
        "Html.on" => Ok(event_attr(&txt(0), handler("msg", "v", arg(1)))),
        "Html.onText" => Ok(event_attr(&txt(0), handler("text", "f", arg(1)))),
        "Html.map" => {
            // Code that was saved before 1.0 may give the function first.
            let (of, change) = if arg(0).tag() == Some("html") { (arg(0), arg(1)) } else { (arg(1), arg(0)) };
            let mut f = Fields::new();
            f.insert("map".into(), change);
            f.insert("c".into(), n_of(&of));
            Ok(html(Value::obj(f)))
        }
        "Html.static" => Ok(arg(0)),
        "Response.html" => html_response(&arg(0), &arg(1)),
        _ => return None,
    })
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn the_prefetch_rules_are_json_on_every_page_and_allowed_by_their_hash() {
        let rules: serde_json::Value = serde_json::from_str(PREFETCH_RULES).expect("the rules are JSON");
        assert_eq!(rules["prefetch"][0]["eagerness"], "moderate");
        assert!(!PREFETCH_RULES.contains("</"), "nothing in the rules can end the script element");
        let start = page_start("t");
        assert!(start.contains(&format!("<script type=\"speculationrules\">{PREFETCH_RULES}</script>")));
        let sha = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(PREFETCH_RULES.as_bytes()));
        assert!(csp().contains(&format!("'sha256-{sha}'")), "{}", csp());
        let scripts = csp().split("; ").find(|d| d.starts_with("script-src")).unwrap();
        assert!(!scripts.contains("unsafe") && scripts.matches("'sha256-").count() == 3, "scripts stay hash-only: {scripts}");
    }
}

#[cfg(test)]
mod escape_tests {
    use super::*;

    #[test]
    fn one_pass_escaping_matches_the_replace_chains() {
        for s in ["", "plain", "a & b < c > d", "\"quoted\" 'single'", "é<ü>&ß\"'", "&&<<>>", "x&", "<", "日本&語"] {
            assert_eq!(escape_text(s), s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;"), "{s}");
            assert_eq!(escape_attr(s), s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&#39;"), "{s}");
        }
        for s in ["href", "HREF", "Data-X", "onClick", "ÉCOLE"] {
            assert_eq!(lower(s), s.to_lowercase());
        }
    }

    #[test]
    fn normalizing_a_page_leaves_its_tags_alone() {
        let shown = |tag: &str, text: &str| {
            let (attrs, children) = (Value::list(vec![]), Value::list(vec![html(Value::text(text))]));
            let e = element(tag, attrs.as_list().unwrap(), children.as_list().unwrap()).ok().unwrap();
            render_html(e.field("n").unwrap())
        };
        assert_eq!(shown("p", "\u{338}a > b"), "<p>&#824;a &gt; b</p>");
        assert_eq!(shown("style", "\u{338}a<"), "<style>\\338 a\\3C </style>");
        for page in [shown("p", "\u{338}"), shown("style", "\u{338}"), page_start("\u{338}a")] {
            assert_eq!(Value::text(&page).as_str(), Some(&*page), "a Text is always normalized");
        }
    }
}
