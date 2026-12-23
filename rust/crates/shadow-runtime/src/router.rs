//! Routers as values (HTTP library phase 2): `Route.get(pattern, handler)`, `Router.routes`,
//! `Router.nest`, `Router.merge`, `Route.with(guard, router)`, `Router.layer(router, layer)`
//! and `Router.fallback(router, handler)` build plain data. Promote evaluates an environment's
//! router function once and flattens the value into the route table it already serves
//! (`flatten`); a route with guards or layers in front of its handler points at a small
//! definition promote writes for it, whose body runs the chain (`Router.serve`).
//!
//! A router is `{$: "router", routes: [route]}`, and a route
//! `{$: "route", method, pattern, handler, chain: [[kind, f]]}`, outermost step first. The
//! method of a fallback is `FALLBACK` (its pattern is empty).

use crate::eval::{Ctl, Deadline, Defs, Error, R, READ_OPS, Runtime, TIMEOUT, fail, of_request, request_of, rt_error};
use crate::html::{FRAMED_BY_NONE, OWN_IMAGES, PAGE_REFERRER, is_page_policy};
use crate::http::{Answers, answers, error_to_response, headers_of, http_error, render_value, render_value_as, render_value_by};
use crate::value::*;
use shadow_core::ast::Type;
pub use shadow_lang::core::{ROUTER_RESPOND as RESPOND, ROUTER_SERVE as SERVE};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The route key of a router's fallback in an environment's table.
pub const FALLBACK: &str = "FALLBACK";
/// The key of an environment's router function in its configured routes.
pub const ROUTER: &str = "ROUTER";
const NEXT: &str = "Router.next";

fn obj(tag: &str, pairs: Vec<(&str, Value)>) -> Value {
    let mut f = Fields::new();
    f.insert("$".into(), Value::text(tag));
    for (k, v) in pairs {
        f.insert(k.into(), v);
    }
    Value::obj(f)
}

fn routes_of(r: &Value) -> Vec<Value> {
    r.field("routes").and_then(|x| x.as_list()).unwrap_or_default().to_vec()
}

fn router(routes: Vec<Value>) -> Value {
    obj("router", vec![("routes", Value::list(routes))])
}

fn text_of<'a>(v: &'a Value, k: &str) -> &'a str {
    v.field(k).and_then(|x| x.as_str()).unwrap_or_default()
}

fn is_fallback(route: &Value) -> bool {
    text_of(route, "method") == FALLBACK
}

/// A path pattern: `/`, or `/`-separated segments, each literal, `:name`, or (last only) `*name`.
fn check_pattern(p: &str, what: &str) -> Result<(), String> {
    if !p.starts_with('/') {
        return Err(format!("{what} {} must start with /", quote(p)));
    }
    if p == "/" {
        return Ok(());
    }
    if p.ends_with('/') {
        return Err(format!("{what} {} ends with /: write {}", quote(p), quote(p.trim_end_matches('/'))));
    }
    let parts: Vec<&str> = p[1..].split('/').collect();
    for (i, s) in parts.iter().enumerate() {
        if s.is_empty() {
            return Err(format!("{what} {} has an empty segment (//)", quote(p)));
        }
        let name = s.strip_prefix(':').or_else(|| s.strip_prefix('*'));
        if let Some(n) = name {
            if n.is_empty() || !n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(format!("{what} {}: a parameter is : or * then letters, digits and _, not {}", quote(p), quote(s)));
            }
            if s.starts_with('*') && i + 1 != parts.len() {
                return Err(format!("{what} {}: a *{n} segment takes the rest of the path, so it must be last", quote(p)));
            }
        } else if s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '?' | '#' | ':' | '*' | '%')) {
            return Err(format!("{what} {}: segment {} holds a character a path cannot match", quote(p), quote(s)));
        }
    }
    Ok(())
}

fn route_value(method: &str, pattern: &str, handler: Value, dicts: &[Value]) -> Value {
    let mut pairs = vec![("method", Value::text(method)), ("pattern", Value::text(pattern)), ("handler", handler), ("chain", Value::list(vec![]))];
    // The impls of Respond the handler answers through, from its Handler dictionary: only
    // Router.handle reads them (promote finds the same impls in the namespace).
    for k in ["answers", "extractors"] {
        if let Some(a) = dicts.first().and_then(|d| d.field(k)).filter(|a| a.as_list().is_some_and(|l| !l.is_empty())) {
            pairs.push((k, a.clone()));
        }
    }
    obj("route", pairs)
}

/// The routes of `r`, each with `step` in front of what is already there.
fn with_step(r: &Value, kind: &str, f: &Value) -> Vec<Value> {
    routes_of(r)
        .into_iter()
        .map(|route| {
            let mut chain = vec![Value::list(vec![Value::text(kind), f.clone()])];
            chain.extend(route.field("chain").and_then(|c| c.as_list()).unwrap_or_default().iter().cloned());
            crate::http::with(&route, "chain", Value::list(chain))
        })
        .collect()
}

fn no_fallback(r: &Value, what: &str) -> R<()> {
    if routes_of(r).iter().any(is_fallback) {
        return fail("runtime", format!("{what} takes a router without a fallback: a fallback answers for the whole app, so give it to the outermost router"));
    }
    Ok(())
}

/// The builtins that build routers. None if `name` is not one of them.
pub(crate) fn call(rt: &Runtime, name: &str, a: &[Value], dicts: &[Value]) -> Option<R<Value>> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    let txt = |i: usize| a.get(i).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let method = match name {
        "Route.get" => Some("GET"),
        "Route.post" => Some("POST"),
        "Route.put" => Some("PUT"),
        "Route.patch" => Some("PATCH"),
        "Route.delete" => Some("DELETE"),
        "Route.any" => Some("ANY"),
        _ => None,
    };
    if let Some(m) = method {
        return Some(match check_pattern(&txt(0), name) {
            Ok(()) => Ok(router(vec![route_value(m, &txt(0), arg(1), dicts)])),
            Err(e) => fail("runtime", e),
        });
    }
    Some(match name {
        "Router.routes" => {
            let mut out = vec![];
            for r in arg(0).as_list().unwrap_or_default() {
                out.extend(routes_of(r));
            }
            Ok(router(out))
        }
        "Router.nest" => (|| {
            let r = arg(1);
            no_fallback(&r, "Router.nest")?;
            let prefix = txt(0);
            let prefix = if prefix == "/" { String::new() } else { prefix };
            if !prefix.is_empty() {
                if prefix.ends_with('/') {
                    return fail("runtime", format!("Router.nest prefix {} ends with /: write {}", quote(&prefix), quote(prefix.trim_end_matches('/'))));
                }
                if let Err(e) = check_pattern(&prefix, "Router.nest prefix") {
                    return fail("runtime", e);
                }
                if prefix.contains("/*") {
                    return fail("runtime", format!("Router.nest prefix {} has a *wildcard: only a route's own pattern may end in one", quote(&prefix)));
                }
            }
            let out = routes_of(&r)
                .into_iter()
                .map(|route| {
                    let p = text_of(&route, "pattern");
                    let joined = if p == "/" && !prefix.is_empty() { prefix.clone() } else { format!("{prefix}{p}") };
                    crate::http::with(&route, "pattern", Value::text(joined))
                })
                .collect();
            Ok(router(out))
        })(),
        "Router.merge" => {
            let mut out = routes_of(&arg(0));
            out.extend(routes_of(&arg(1)));
            if out.iter().filter(|r| is_fallback(r)).count() > 1 {
                fail("runtime", "Router.merge: both routers have a fallback; keep one")
            } else {
                Ok(router(out))
            }
        }
        "Router.all" => {
            let mut out = vec![];
            for r in arg(0).as_list().unwrap_or_default() {
                out.extend(routes_of(r));
            }
            if out.iter().filter(|r| is_fallback(r)).count() > 1 {
                fail("runtime", "Router.all: more than one of these routers has a fallback; keep one")
            } else {
                Ok(router(out))
            }
        }
        "Router.limit" => limit_routes(&arg(0), &arg(1)),
        "Router.cors" => cors_routes(&arg(0), &arg(1)),
        "Router.images" => images_routes(&arg(0), &arg(1)),
        "Route.with" => no_fallback(&arg(1), "Route.with").map(|_| router(with_step(&arg(1), "guard", &arg(0)))),
        "Router.layer" => Ok(router(with_step(&arg(0), "layer", &arg(1)))),
        "Router.fallback" => {
            let mut out = routes_of(&arg(0));
            if out.iter().any(is_fallback) {
                return Some(fail("runtime", "Router.fallback: this router already has a fallback"));
            }
            out.push(route_value(FALLBACK, "", arg(1), dicts));
            Ok(router(out))
        }
        SERVE => {
            // `Router.serve(steps, handler, req)`, or with the roles of the impls given as its
            // dictionaries: `Router.serve(steps, handler, req, ["err"])`.
            let steps = arg(0).as_list().unwrap_or_default().to_vec();
            let rs = Responders::of(&arg(3), dicts);
            serve(rt, &steps, &arg(1), None, arg(2), &rs)
        }
        "Router.handle" => handle(rt, &arg(0), arg(1)),
        RESPOND => render_with(rt, &arg(0), Answers::ByValue, &Responders::of(&arg(1), dicts)),
        NEXT => {
            // A layer's `next`: the rest of the chain, as it was when the layer was called.
            let steps = dicts.first().and_then(|s| s.as_list()).unwrap_or_default();
            // What is left of the chain is copied twice a layer: to hand it on, and to run it here.
            if let Err(e) = rt.work(crate::cost::items(steps.len()).saturating_mul(2)) {
                return Some(Err(e));
            }
            let steps = steps.to_vec();
            let handler = dicts.get(1).cloned().unwrap_or_default();
            let ctx = match dicts.get(2) {
                Some(Value::Ctor(c)) if &*c.c == "Some" => c.a.first().cloned(),
                _ => None,
            };
            let rs = Responders::of(&dicts.get(3).cloned().unwrap_or_default(), dicts.get(4).and_then(|d| d.as_list()).unwrap_or_default());
            serve(rt, &steps, &handler, ctx, arg(0), &rs)
        }
        "Layer.sameOrigin" | "Layer.requireHeader" | "Layer.rateLimit" | "Layer.rateLimitBy" | "Layer.timeout" | "Layer.securityHeaders" => layer(name, a),
        RUN_SAME_ORIGIN | RUN_REQUIRE_HEADER | RUN_RATE_LIMIT | RUN_RATE_LIMIT_BY | RUN_TIMEOUT | RUN_SECURITY_HEADERS => {
            run_layer(rt, name, dicts, arg(0), arg(1))
        }
        // Layers that take no settings are layers themselves: `Router.layer(r, Layer.etag)`.
        "Layer.requestId" => request_id(rt, arg(0), arg(1)),
        "Layer.etag" => etag(rt, arg(0), arg(1)),
        _ => return None,
    })
}

// ---------- builtin layers (phase 3) ----------

const RUN_SAME_ORIGIN: &str = "Layer.sameOrigin.run";
const RUN_REQUIRE_HEADER: &str = "Layer.requireHeader.run";
const RUN_RATE_LIMIT: &str = "Layer.rateLimit.run";
const RUN_RATE_LIMIT_BY: &str = "Layer.rateLimitBy.run";
const RUN_TIMEOUT: &str = "Layer.timeout.run";
const RUN_SECURITY_HEADERS: &str = "Layer.securityHeaders.run";
/// The longest `Layer.timeout`, in ms: ten minutes.
pub const MAX_TIMEOUT_MS: i64 = 600_000;
/// `RateLimit.take`'s bounds for perMinute and burst.
const MAX_RATE: i64 = 1_000_000;

/// The builtin layer a `Layer.*` value is, and the arguments it was made with: promote writes
/// the call back into a chained route's definition (`Layer.sameOrigin(["https://a.test"])`), so
/// the served code makes the same layer again.
///
/// A layer that takes no settings (`Layer.etag`) is the builtin itself: its arguments are None,
/// and it is written back as a reference, not a call.
pub fn builtin_layer(v: &Value) -> Option<(&'static str, Option<Vec<Value>>)> {
    let Value::Builtin(b) = v.bare() else { return None };
    match &*b.name {
        "Layer.requestId" if b.dicts.is_none() => return Some(("Layer.requestId", None)),
        "Layer.etag" if b.dicts.is_none() => return Some(("Layer.etag", None)),
        _ => {}
    }
    let name = match &*b.name {
        RUN_SAME_ORIGIN => "Layer.sameOrigin",
        RUN_REQUIRE_HEADER => "Layer.requireHeader",
        RUN_RATE_LIMIT => "Layer.rateLimit",
        RUN_RATE_LIMIT_BY => "Layer.rateLimitBy",
        RUN_TIMEOUT => "Layer.timeout",
        RUN_SECURITY_HEADERS => "Layer.securityHeaders",
        _ => return None,
    };
    Some((name, Some(b.dicts.clone().unwrap_or_default())))
}

fn run_value(name: &str, args: Vec<Value>) -> Value {
    Value::Builtin(Arc::new(BuiltinVal { name: name.into(), dicts: Some(args) }))
}

/// Make a builtin layer, checking its arguments now so a bad one fails the router's evaluation
/// at promote, not a request.
fn layer(name: &str, a: &[Value]) -> R<Value> {
    let arg = |i: usize| a.get(i).cloned().unwrap_or_default();
    match name {
        "Layer.sameOrigin" => {
            let list = arg(0).as_list().unwrap_or_default().to_vec();
            if list.is_empty() {
                return fail("runtime", "Layer.sameOrigin needs at least one origin, as in [\"https://example.com\"]");
            }
            for o in &list {
                let t = o.as_str().unwrap_or_default();
                let canon = url::Url::parse(t).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.origin().ascii_serialization());
                if canon.as_deref() != Some(t) {
                    let hint =
                        canon.map(|c| format!(": write {}", quote(&c))).unwrap_or_else(|| ": an origin is scheme://host[:port], with no path".to_string());
                    return fail("runtime", format!("Layer.sameOrigin: {} is not an origin{hint}", quote(t)));
                }
            }
            Ok(run_value(RUN_SAME_ORIGIN, vec![Value::list(list)]))
        }
        "Layer.requireHeader" => {
            let n = arg(0).as_str().unwrap_or_default().to_string();
            if n.is_empty() || !n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') {
                return fail("runtime", format!("Layer.requireHeader: {} is not a header name", quote(&n)));
            }
            Ok(run_value(RUN_REQUIRE_HEADER, vec![Value::text(n.to_ascii_lowercase()), arg(1)]))
        }
        // The rule and the refusal are functions, called per request: nothing to check now.
        "Layer.rateLimitBy" => Ok(run_value(RUN_RATE_LIMIT_BY, vec![arg(0), arg(1)])),
        // The record itself is the layer's state, so promote writes back the same call.
        "Layer.securityHeaders" => security_headers(&arg(0)).map(|_| run_value(RUN_SECURITY_HEADERS, vec![arg(0)])),
        "Layer.timeout" => match arg(0) {
            Value::Int(ms) if (1..=MAX_TIMEOUT_MS).contains(&ms) => Ok(run_value(RUN_TIMEOUT, vec![Value::Int(ms)])),
            other => fail("runtime", format!("Layer.timeout: ms is 1 to {MAX_TIMEOUT_MS}, not {}", show_value(&other))),
        },
        _ => {
            for (i, what) in [(1, "perMinute"), (2, "burst")] {
                match arg(i) {
                    Value::Int(n) if (1..=MAX_RATE).contains(&n) => {}
                    other => return fail("runtime", format!("Layer.rateLimit: {what} is 1 to {MAX_RATE}, not {}", show_value(&other))),
                }
            }
            Ok(run_value(RUN_RATE_LIMIT, vec![arg(0), arg(1), arg(2)]))
        }
    }
}

fn header<'a>(req: &'a Value, name: &str) -> Option<&'a str> {
    req.field("headers").and_then(|h| h.field(name)).and_then(|v| v.as_str())
}

/// A builtin layer, called with the request and what comes next. It pays for the settings and the
/// headers it goes through: a program can call one itself, as often as it likes.
fn run_layer(rt: &Runtime, name: &str, state: &[Value], req: Value, next: Value) -> R<Value> {
    let get = |i: usize| state.get(i).cloned().unwrap_or_default();
    match name {
        RUN_SAME_ORIGIN => {
            // A browser sends Origin with every request that can change state; a request
            // without one is not from a page (curl, another server), so it is not a forgery.
            let safe = matches!(req.field("method").and_then(|m| m.as_str()), Some("GET" | "HEAD" | "OPTIONS"));
            if let (false, Some(o)) = (safe, header(&req, "origin")) {
                let origins = state.first().and_then(|l| l.as_list()).unwrap_or_default();
                rt.work(crate::cost::compared(o, origins.len()))?;
                if !origins.iter().any(|x| x.as_str() == Some(o)) {
                    rt.work(o.len().saturating_mul(2))?;
                    return error_to_response(&http_error(403, &format!("cross-origin request refused: {o} is not an origin of this app")));
                }
            }
            rt.apply(&next, vec![req])
        }
        RUN_REQUIRE_HEADER => {
            let setting = |i: usize| state.get(i).and_then(|s| s.as_str()).unwrap_or_default();
            let (n, v) = (setting(0), setting(1));
            rt.work(crate::cost::compared(n, 1).saturating_add(crate::cost::compared(v, 1)))?;
            if header(&req, n) != Some(v) {
                rt.work(n.len().saturating_add(v.len()).saturating_mul(2))?;
                return error_to_response(&http_error(403, &format!("this request needs the header {n}: {v}")));
            }
            rt.apply(&next, vec![req])
        }
        RUN_TIMEOUT => timeout(rt, get(0).as_int().unwrap_or(MAX_TIMEOUT_MS), req, next),
        RUN_SECURITY_HEADERS => {
            let res = rt.apply(&next, vec![req])?;
            let settings = get(0);
            rt.work(crate::cost::framed_by(&settings).saturating_add(crate::cost::headers_of(&res)))?;
            Ok(add_security_headers(&res, &security_headers(&settings)?))
        }

        RUN_RATE_LIMIT_BY => {
            // The rule says which bucket and how fast it refills, for this request (it may read
            // Config, a table, ...); the refusal says what to answer when the bucket is empty.
            let rule = rt.apply(&get(0), vec![req.clone()])?;
            let field = |k: &str| rule.field(k).cloned().unwrap_or_default();
            let wait = take(rt, field("key"), field("perMinute"), field("burst"))?;
            if wait <= 0 {
                return rt.apply(&next, vec![req]);
            }
            let e = rt.apply(&get(1), vec![Value::Int(wait)])?;
            refused(rt, &e, wait)
        }
        _ => {
            let key = rt.apply(&get(0), vec![req.clone()])?;
            let wait = take(rt, key, get(1), get(2))?;
            if wait <= 0 {
                return rt.apply(&next, vec![req]);
            }
            refused(rt, &http_error(429, &format!("too many requests: try again in {wait} s")), wait)
        }
    }
}

/// `RateLimit.take(key, perMinute, burst)`: the seconds to wait, 0 when the request may go.
/// The same call a program makes, through the runtime's one place for effects (so the grant
/// check, the test handler and the effect log all see it).
fn take(rt: &Runtime, key: Value, per_minute: Value, burst: Value) -> R<i64> {
    let take = Value::Builtin(Arc::new(BuiltinVal { name: "RateLimit.take".into(), dicts: None }));
    Ok(rt.apply(&take, vec![key, per_minute, burst])?.as_int().unwrap_or_default())
}

/// A rate limit's refusal: the error's answer, with `retry-after`.
fn refused(rt: &Runtime, e: &Value, wait: i64) -> R<Value> {
    let res = error_to_response(e)?;
    let with = Value::Builtin(Arc::new(BuiltinVal { name: "Response.withHeader".into(), dicts: None }));
    rt.apply(&with, vec![res, Value::text("retry-after"), Value::text(wait.to_string())])
}

/// `Layer.timeout(ms)`: run what comes next with a deadline `ms` from now (or the deadline of a
/// timeout around this one, if that is sooner), checked by the evaluator with its fuel. When it
/// passes, the answer is `503 timeout` ([timed_out]). The server's own limit on a request
/// ([REQUEST_MS](crate::eval::REQUEST_MS)) gives way to the layer's, shorter or longer: it
/// stands still until the layer is done.
///
/// A run that does not keep time (tests, `shadow run`, promote) has no deadline: the layer
/// only runs what it wraps, so those stay a function of their inputs.
fn timeout(rt: &Runtime, ms: i64, req: Value, next: Value) -> R<Value> {
    if !rt.keeps_time() {
        return rt.apply(&next, vec![req]);
    }
    let (outer, from) = (rt.deadline(), Instant::now());
    let mine = Deadline { at: from + Duration::from_millis(ms.max(0) as u64), default: false };
    let ours = outer.is_none_or(|o| o.default || mine.at <= o.at);
    if ours {
        rt.set_deadline(Some(mine));
    }
    let before = rt.events().len();
    let out = rt.apply(&next, vec![req]);
    // The deadline that passed is this layer's; an outer one answers for its own.
    let late = ours && rt.late();
    rt.set_deadline(outer.map(|o| if o.default { Deadline { at: o.at + from.elapsed(), ..o } } else { o }));
    match out {
        Err(Ctl::Err(e)) if e.code == TIMEOUT && late => timed_out(rt, ms, before),
        other => other,
    }
}

/// The answer to a request stopped after `ms`: `503 timeout`.
pub fn timed_out(rt: &Runtime, ms: i64, since: usize) -> R<Value> {
    not_now(rt, TIMEOUT, &format!("this request took longer than {ms} ms and was stopped"), since)
}

/// A 503 to a request that ended early. Effects already performed are not undone (this is not a
/// transaction): when the run had changed something since its event number `since` (an effect
/// other than a read), the message says so and there is no `retry-after`; when it had only read,
/// `retry-after: 1`.
pub fn not_now(rt: &Runtime, code: &str, message: &str, since: usize) -> R<Value> {
    let changed = rt.events()[since..].iter().any(|ev| !READ_OPS.contains(&ev.op.as_str()));
    let mut f = Fields::new();
    f.insert("code".into(), Value::text(code));
    f.insert("message".into(), Value::text(format!("{message}{}", if changed { " after it had already changed something, which is not undone" } else { "" })));
    f.insert("status".into(), Value::Int(503));
    let res = error_to_response(&Value::rec(f))?;
    if changed {
        return Ok(res);
    }
    let with = Value::Builtin(Arc::new(BuiltinVal { name: "Response.withHeader".into(), dicts: None }));
    rt.apply(&with, vec![res, Value::text("retry-after"), Value::text("1")])
}

/// The parameters and return type of a named function value.
fn sig_of(rt: &Runtime, f: &Value) -> R<(Vec<Type>, Type)> {
    let Value::Fn(fv) = f.bare() else { return fail("runtime", "a route's handler, guard or layer must be a named function") };
    let d = rt.defs().get(&fv.h)?;
    match d.as_term().map(|t| &t.sig) {
        Some(Type::Fn { params, ret, .. }) => Ok((params.clone(), (**ret).clone())),
        _ => fail("runtime", "a route's handler, guard or layer must be a function"),
    }
}

/// One Request, or the guard's value and then the Request (a guard's arguments).
fn args_for(params: &[Type], ctx: &Option<Value>, req: &Value) -> Vec<Value> {
    if params.len() == 2 { vec![ctx.clone().unwrap_or_default(), req.clone()] } else { vec![req.clone()] }
}

/// The extractor wrapper a parameter's type is, and the type inside it.
pub fn wrapper(t: &Type) -> Option<&'static str> {
    match t {
        Type::Named { h, args: Some(a) } if a.len() == 1 => match h.as_str() {
            "Body" => Some("Body"),
            "Query" => Some("Query"),
            "Path" => Some("Path"),
            "FormBody" => Some("FormBody"),
            _ => None,
        },
        _ => None,
    }
}

/// Fill one parameter from the request: `Ok(value)`, or `Err(HttpError)` to answer with.
fn extract_one(rt: &Runtime, t: &Type, dict: Option<&Value>, req: &Value, i: usize) -> R<Result<Value, Value>> {
    if matches!(t, Type::Request) {
        return Ok(Ok(req.clone()));
    }
    let Some(d) = dict else {
        return fail(
            "runtime",
            format!("a handler's parameter {} has no extractor: it takes a guard's value, but no guard (Route.with) is in front of it", i + 1),
        );
    };
    let wrap = |x: Value| {
        let mut f = Fields::new();
        f.insert("value".into(), x);
        Value::rec(f)
    };
    let decoded = |rt: &Runtime, method: &str, j: serde_json::Value, prefix: &str| -> R<Result<Value, Value>> {
        let r = rt.call_method(d, method, vec![Value::json(j)])?;
        Ok(match r {
            Value::Ctor(c) if &*c.c == "Ok" => Ok(wrap(c.a.first().cloned().unwrap_or_default())),
            Value::Ctor(c) => Err(http_error(400, &format!("{prefix}{}", c.a.first().and_then(|m| m.as_str()).unwrap_or("not valid")))),
            other => fail("runtime", format!("a decoder answered {}", show_value(&other)))?,
        })
    };
    let pairs_json = |ps: Vec<(String, String)>| serde_json::Value::Object(ps.into_iter().map(|(k, v)| (k, serde_json::Value::String(v))).collect());
    if let Some(w @ ("Body" | "FormBody")) = wrapper(t) {
        crate::receive::whole_body(&format!("a parameter of type {w}<..>"), req)?;
    }
    match wrapper(t) {
        Some("Body") => match crate::http::body_json(req) {
            Ok(j) => decoded(rt, "decode", j, ""),
            Err(e) => Ok(Err(e)),
        },
        Some("Query") => decoded(rt, "fromForm", crate::http::query_json(req), "query: "),
        Some("Path") => {
            let params = match req.field("params") {
                Some(Value::Obj(f)) => f.iter().map(|(k, v)| (k.to_string(), v.as_str().unwrap_or_default().to_string())).collect(),
                _ => vec![],
            };
            decoded(rt, "fromForm", pairs_json(params), "path: ")
        }
        Some(_) => decoded(rt, "fromForm", pairs_json(crate::http::form_of(req)), "form: "),
        None => {
            if d.field("extract").is_none() {
                return fail(
                    "runtime",
                    format!("a handler's parameter {} has no extractor: it takes a guard's value, but no guard (Route.with) is in front of it", i + 1),
                );
            }
            match rt.call_method(d, "extract", vec![req.clone()])? {
                Value::Ctor(c) if &*c.c == "Ok" => Ok(Ok(c.a.first().cloned().unwrap_or_default())),
                Value::Ctor(c) if &*c.c == "Err" => Ok(Err(c.a.first().cloned().unwrap_or_default())),
                other => fail("runtime", format!("an impl Extract must return Ok or Err, not {}", show_value(&other))),
            }
        }
    }
}

/// A handler's arguments: the guard's value first when a guard is in front of it, then each
/// parameter filled by its extractor, left to right. The first extractor that fails answers.
fn handler_args(rt: &Runtime, params: &[Type], ctx: &Option<Value>, req: &Value, dicts: &[Value]) -> R<Result<Vec<Value>, Value>> {
    let mut out = Vec::with_capacity(params.len());
    for (i, t) in params.iter().enumerate() {
        if i == 0
            && let Some(c) = ctx
        {
            out.push(c.clone());
            continue;
        }
        match extract_one(rt, t, dicts.get(i).filter(|d| ["extract", "decode", "fromForm"].iter().any(|m| d.field(m).is_some())), req, i)? {
            Ok(v) => out.push(v),
            Err(e) => return Ok(Err(e)),
        }
    }
    Ok(Ok(out))
}

fn is_response(v: &Value) -> bool {
    v.tag() == Some("resp")
}

/// The dictionaries a route answers through, by what they answer: the handler's whole value, or the
/// `Ok` or the `Err` of its `Result`. Each is the program's `impl Respond`, or the `Encode` of a
/// value that is answered as JSON (none for plain data, which is written the same without). Promote
/// finds them for the handler's declared return type and passes them as the dictionaries of
/// `Router.serve` or `Router.respond`, with their roles (`["value"]`, `["ok", "err"]`, ...) as an
/// argument.
#[derive(Default, Clone)]
struct Responders {
    value: Option<Value>,
    ok: Option<Value>,
    err: Option<Value>,
    /// The handler's extractor dictionaries, one per parameter (role `arg`), when it has any.
    args: Vec<Value>,
}

impl Responders {
    fn of<'a>(roles: &Value, dicts: impl IntoIterator<Item = &'a Value>) -> Responders {
        let mut rs = Responders::default();
        for (role, d) in roles.as_list().unwrap_or_default().iter().zip(dicts) {
            match role.as_str() {
                Some("value") => rs.value = Some(d.clone()),
                Some("ok") => rs.ok = Some(d.clone()),
                Some("err") => rs.err = Some(d.clone()),
                Some("arg") => rs.args.push(d.clone()),
                _ => {}
            }
        }
        rs
    }
    /// From a Handler dictionary's three places: an empty place has no method.
    fn of_answers(a: &[Value]) -> Responders {
        let at = |i: usize| a.get(i).filter(|d| ["respond", "encode"].iter().any(|m| d.field(m).is_some())).cloned();
        Responders { value: at(0), ok: at(1), err: at(2), args: vec![] }
    }
    fn roles(&self) -> Value {
        let roles = [("value", &self.value), ("ok", &self.ok), ("err", &self.err)];
        let mut out: Vec<Value> = roles.iter().filter(|(_, d)| d.is_some()).map(|(r, _)| Value::text(*r)).collect();
        out.extend(self.args.iter().map(|_| Value::text("arg")));
        Value::list(out)
    }
    fn dicts(&self) -> Value {
        let mut out: Vec<Value> = [&self.value, &self.ok, &self.err].into_iter().flatten().cloned().collect();
        out.extend(self.args.iter().cloned());
        Value::list(out)
    }
}

/// A handler's value as a Response: through the dictionary there is for that part of the value,
/// else by the rule of the handler's declared type, as without one.
fn render_with(rt: &Runtime, v: &Value, rule: Answers, rs: &Responders) -> R<Value> {
    let respond = |d: &Value, x: &Value| -> R<Value> {
        if d.field("encode").is_some() {
            return render_value_by(x, &|x| rt.call_method(d, "encode", vec![x.clone()]));
        }
        let out = rt.call_method(d, "respond", vec![x.clone()])?;
        if !is_response(&out) {
            return fail("runtime", format!("an impl Respond must return a Response, not {}", show_value(&out)));
        }
        Ok(out)
    };
    if let Some(d) = &rs.value {
        return respond(d, v);
    }
    if let Value::Ctor(c) = v
        && (rs.ok.is_some() || rs.err.is_some())
    {
        match (&*c.c, c.a.first(), &rs.ok, &rs.err) {
            ("Ok", Some(x), Some(d), _) | ("Err", Some(x), _, Some(d)) => return respond(d, x),
            ("Ok", Some(x), None, _) => return render_value(x),
            ("Err", Some(_), _, None) => return render_value_as(v, Answers::Result),
            _ => {}
        }
    }
    render_value_as(v, rule)
}

/// Run what is left of a route's chain for one request: guards in order (each may answer
/// first, with its `Err`), layers around the rest, then the handler. The answer is a Response
/// value; the server sends it as it would any handler's Response.
fn serve(rt: &Runtime, steps: &[Value], handler: &Value, ctx: Option<Value>, req: Value, rs: &Responders) -> R<Value> {
    let Some((step, rest)) = steps.split_first() else {
        let (params, ret) = sig_of(rt, handler)?;
        let args = match handler_args(rt, &params, &ctx, &req, &rs.args)? {
            Ok(a) => a,
            Err(e) if is_response(&e) => return Ok(e),
            Err(e) => return error_to_response(&e),
        };
        let out = rt.apply(handler, args)?;
        return render_with(rt, &out, answers(&ret), rs);
    };
    let pair = step.as_list().unwrap_or_default();
    let kind = pair.first().and_then(|k| k.as_str()).unwrap_or_default();
    let f = pair.get(1).cloned().unwrap_or_default();
    match kind {
        "guard" => {
            let (params, _) = sig_of(rt, &f)?;
            let out = rt.apply(&f, args_for(&params, &ctx, &req))?;
            match &out {
                Value::Ctor(c) if &*c.c == "Ok" => serve(rt, rest, handler, c.a.first().cloned(), req, rs),
                Value::Ctor(c) if &*c.c == "Err" => match c.a.first() {
                    Some(r) if is_response(r) => Ok(r.clone()),
                    Some(e) => error_to_response(e),
                    None => fail("runtime", "a guard returned Err with nothing in it"),
                },
                other => fail("runtime", format!("a guard must return Ok or Err, not {}", show_value(other))),
            }
        }
        "layer" => {
            let next = Value::Builtin(Arc::new(BuiltinVal {
                name: NEXT.into(),
                dicts: Some(vec![Value::list(rest.to_vec()), handler.clone(), Value::opt(ctx), rs.roles(), rs.dicts()]),
            }));
            let out = rt.apply(&f, vec![req, next])?;
            if !is_response(&out) {
                return fail("runtime", format!("a layer must return a Response, not {}", show_value(&out)));
            }
            Ok(out)
        }
        other => fail("runtime", format!("unknown step {} in a route's chain", quote(other))),
    }
}

/// `Router.handle(router, req)`: answer one request the way the router's environment would,
/// in this run: the router is flattened as promote flattens it, the request routed by the
/// server's rules (`route_request`: 405, HEAD, OPTIONS, the fallback, the 404), and the route's
/// chain run (guards, layers, handler, impls of Respond) with this run's effect handlers. Its
/// effect, `Test`, is one no environment can grant, so only tests call it.
fn handle(rt: &Runtime, r: &Value, req: Value) -> R<Value> {
    if !rt.may("Test") {
        return Err(Ctl::Err(crate::eval::rt_error_with(
            "denied",
            "Router.handle runs only in tests: effect Test is not granted here",
            &[("effect", "Test"), ("op", "Router.handle")],
        )));
    }
    let routes = match flatten(r) {
        Ok(f) => f,
        Err(e) => return fail("runtime", format!("Router.handle: {e}")),
    };
    let keys: Vec<&str> = routes.iter().map(|f| f.key.as_str()).collect();
    let mut seen = HashSet::new();
    if let Some(key) = keys.iter().find(|k| !seen.insert(**k)) {
        return fail("runtime", format!("Router.handle: the router has two routes for {key}; keep one"));
    }
    if let Err(e) = check_settings(&routes) {
        return fail("runtime", format!("Router.handle: {e}"));
    }
    let method = text_of(&req, "method").to_string();
    let path = text_of(&req, "path").to_string();
    let origin = header(&req, "origin").map(str::to_string);
    let policy = |key: &str| routes.iter().find(|f| f.key == key).and_then(|f| f.settings.cors.clone());
    if let Some((o, asked)) = preflight_of(&method, origin.as_deref(), header(&req, "access-control-request-method"))
        && let Routing::Route(m) = route_request(keys.iter().copied(), asked, &path)
        && let Some(p) = policy(&m.key)
    {
        return Ok(p.preflight(o, asked, header(&req, "access-control-request-headers")));
    }
    let routing = route_request(keys.iter().copied(), &method, &path);
    let (key, params, head) = match &routing {
        Routing::Route(m) => (m.key.clone(), m.params.clone(), m.head),
        Routing::Fallback => (FALLBACK.to_string(), vec![], false),
        other => {
            return method_answer(other, &method, &path).unwrap_or_else(|| no_route(&method, &path));
        }
    };
    let Some(route) = routes.iter().find(|f| f.key == key).cloned() else { return fail("runtime", "Router.handle: the route went missing") };
    let streams = receives(rt, &route)?;
    if let Err(m) = check_limit(&key, &route.settings, streams) {
        return fail("runtime", format!("Router.handle: {m}"));
    }
    // The server reads at most this much of a body (multipart uploads aside), then answers 413.
    let limit = route.settings.body.unwrap_or(DEFAULT_BODY);
    let wire = streams.then(|| crate::receive::wire_body(&req));
    let size = match &wire {
        // A form that is read as it comes has the limit of one that is read whole.
        Some((ct, _)) if route.settings.body.is_none() && crate::multipart::is_form(ct) => 0,
        Some((_, b)) => b.len() as u64,
        None => req.field("body").and_then(|b| b.as_str()).map_or(0, |b| b.len() as u64),
    };
    if size > limit {
        return error_to_response(&http_error(413, &format!("request body larger than {limit} bytes")));
    }
    let mut req = req;
    // As on a server, a route that performs Receive gets its body only as it reads it.
    let mut before = None;
    if let Some((ct, body)) = wire {
        req = crate::receive::to_stream(&req, &ct);
        before = Some(rt.set_incoming(Some(std::sync::Arc::new(crate::receive::Held::new(body)))));
    }
    let res = answer(rt, &route, &params, head, origin.as_deref(), req);
    if let Some(from) = before {
        rt.set_incoming(from);
    }
    res
}

/// Run a route's chain for a request in a test, and collect a streamed answer.
fn answer(rt: &Runtime, route: &FlatRoute, params: &[(String, String)], head: bool, origin: Option<&str>, mut req: Value) -> R<Value> {
    for (k, v) in params {
        req = crate::http::with_param(&req, k, v);
    }
    let mut rs = Responders::of_answers(&route.answers);
    rs.args = route.extract.clone();
    let steps: Vec<Value> = route.chain.iter().map(|(k, f)| Value::list(vec![Value::text(k), f.clone()])).collect();
    let mut res = match serve(rt, &steps, &route.handler, None, req, &rs) {
        Err(Ctl::Err(e)) => match crate::rules::for_client(&e) {
            Some(why) => request_of(&e).into_iter().fold(error_to_response(&http_error(409, &why))?, |res, id| add_header(&res, "x-request-id", id)),
            None => return Err(Ctl::Err(e)),
        },
        res => res?,
    };
    if let Some(body) = res.field("stream").filter(|s| s.field("kind").and_then(|k| k.as_str()) == Some("body")).and_then(|s| s.field("body")).cloned() {
        res = collect_stream(rt, &res, &body)?;
    }
    if !route.settings.is_empty() {
        let mut sent = headers_of(&res);
        route.settings.sent(&mut sent, origin);
        res = crate::http::with(&res, "headers", Value::list(sent.iter().map(|(k, v)| Value::list(vec![Value::text(k), Value::text(v)])).collect()));
    }
    Ok(if head { crate::http::with(&res, "body", Value::text("")) } else { res })
}

/// Whether a route reads its body itself: its handler, or a guard or layer in front of it,
/// performs `Receive`.
fn receives(rt: &Runtime, route: &FlatRoute) -> R<bool> {
    let mut steps: Vec<Value> = vec![route.handler.clone()];
    for (_, f) in &route.chain {
        match builtin_layer(f) {
            Some((_, args)) => steps.extend(args.into_iter().flatten()),
            None => steps.push(f.clone()),
        }
    }
    for f in &steps {
        if let Value::Fn(f) = f.bare()
            && let Some(Type::Fn { eff, .. }) = rt.defs().get(&f.h)?.as_term().map(|t| &t.sig)
            && crate::receive::receives(eff)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A streamed answer in a test: its body runs now, and its parts become the answer's body.
fn collect_stream(rt: &Runtime, res: &Value, body: &Value) -> R<Value> {
    let got = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let into = got.clone();
    let sink: crate::eval::Sink = std::sync::Arc::new(move |part: Vec<u8>| {
        into.lock().unwrap().extend_from_slice(&part);
        Ok(())
    });
    rt.run_stream_body(body, sink).map_err(Ctl::Err)?;
    let bytes = std::mem::take(&mut *got.lock().unwrap());
    let res = crate::http::with(res, "stream", Value::Unit);
    Ok(match String::from_utf8(bytes) {
        Ok(t) => crate::http::with(&res, "body", Value::text(t)),
        Err(e) => crate::http::with(&res, crate::http::BODY_BYTES, Value::Bytes(std::sync::Arc::new(e.into_bytes()))),
    })
}

/// One route of a flattened router: its key in the environment's table (`GET /x`, or
/// `FALLBACK`), its handler, and the guards and layers in front of it, outermost first.
#[derive(Clone)]
pub struct FlatRoute {
    pub key: String,
    pub handler: Value,
    pub chain: Vec<(String, Value)>,
    /// The impls of Respond from the handler's Handler dictionary (value, ok, err), if any.
    pub answers: Vec<Value>,
    /// The handler's extractor dictionaries, one per parameter, if it has extractors.
    pub extract: Vec<Value>,
    /// What `Router.limit`, `Router.cors` and `Router.images` say of it.
    pub settings: RouteSettings,
}

/// The routes a router value holds, in order. Fails on a value that is not a router.
pub fn flatten(v: &Value) -> Result<Vec<FlatRoute>, String> {
    if v.tag() != Some("router") {
        return Err(format!("expected a Router, got {}", show_value(v)));
    }
    let mut out = vec![];
    for r in routes_of(v) {
        let method = text_of(&r, "method");
        let key = if method == FALLBACK { FALLBACK.to_string() } else { format!("{method} {}", text_of(&r, "pattern")) };
        let chain = r
            .field("chain")
            .and_then(|c| c.as_list())
            .unwrap_or_default()
            .iter()
            .map(|s| {
                let p = s.as_list().unwrap_or_default();
                (p.first().and_then(|k| k.as_str()).unwrap_or_default().to_string(), p.get(1).cloned().unwrap_or_default())
            })
            .collect();
        let answers = r.field("answers").and_then(|a| a.as_list()).unwrap_or_default().to_vec();
        let extract = r.field("extractors").and_then(|a| a.as_list()).unwrap_or_default().to_vec();
        out.push(FlatRoute { key, handler: r.field("handler").cloned().unwrap_or_default(), chain, answers, extract, settings: settings_of(&r) });
    }
    Ok(out)
}

/// The routes of the router that the function `h` gives, which takes and performs nothing. A promote makes an environment's
/// entry points of them, and a server has their settings from here.
pub fn routes_by(defs: Arc<dyn Defs>, h: &str) -> Result<Vec<FlatRoute>, Error> {
    let v = Runtime::pure(defs).call(h, vec![])?;
    flatten(&v).map_err(|m| rt_error("runtime", m))
}

// ---------- route settings (phase 6): body limits, CORS and other sites' pictures ----------

/// The largest body a route reads unless `Router.limit` says otherwise: 1 MiB.
pub const DEFAULT_BODY: u64 = 1024 * 1024;
/// The largest body a route that has it read first may be given with `Router.limit`: 32 MiB.
pub const MAX_ROUTE_BODY: i64 = 32 * 1024 * 1024;
/// The same for a route that reads its body as it arrives (`Receive`): 1 TiB.
pub const MAX_STREAMED_BODY: i64 = 1 << 40;
/// The longest `maxAge` of a CORS policy, in seconds: a day.
const MAX_CORS_AGE: i64 = 86_400;
/// The most sites that a route may show pictures from by their names. Each of its pages is sent with all of them.
const MAX_IMAGE_SITES: usize = 100;
const CORS_METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// What the server applies to a route, whatever its code does: the largest body it reads, its CORS
/// policy, and the sites that its pages show pictures from. Promote writes them into the environment
/// record (`routeSettings`), for whoever looks at it. A server asks the router itself.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouteSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cors: Option<CorsPolicy>,
    /// Sites besides the app's own, or `*` alone for any.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub images: Vec<String>,
}

impl RouteSettings {
    pub fn is_empty(&self) -> bool {
        self.body.is_none() && self.cors.is_none() && self.images.is_empty()
    }
    /// For the evidence: `reads up to 8 MiB`, `cors https://app.example`, `pictures from https://images.example`.
    pub fn describe(&self) -> Vec<String> {
        let mut out = vec![];
        if let Some(b) = self.body {
            out.push(format!("reads up to {}", bytes_text(b)));
        }
        if let Some(c) = &self.cors {
            out.push(format!("cors {}{}", c.origins.join(" "), if c.credentials { " with credentials" } else { "" }));
        }
        if !self.images.is_empty() {
            let any = self.images.iter().any(|s| s == "*");
            out.push(format!("pictures from {}", if any { "any site".to_string() } else { self.images.join(" ") }));
        }
        out
    }

    /// The headers of an answer to this route as they are sent. That of a page names the sites that it shows pictures
    /// from, and the CORS policy adds its own for the `Origin` that asks.
    pub fn sent(&self, headers: &mut Vec<(String, String)>, origin: Option<&str>) {
        if !self.images.is_empty() {
            for (_, policy) in headers.iter_mut().filter(|(k, v)| k == "content-security-policy" && is_page_policy(v)) {
                *policy = policy.replacen(OWN_IMAGES, &format!("{OWN_IMAGES} {}", self.images.join(" ")), 1);
            }
        }
        headers.extend(self.cors.iter().flat_map(|p| p.answer_headers(origin)));
    }
}

/// `8 MiB`, `1500 bytes`.
pub fn bytes_text(b: u64) -> String {
    const MIB: u64 = 1024 * 1024;
    const GIB: u64 = 1024 * MIB;
    if b >= GIB && b.is_multiple_of(GIB) {
        format!("{} GiB", b / GIB)
    } else if b >= MIB && b.is_multiple_of(MIB) {
        format!("{} MiB", b / MIB)
    } else if b >= 1024 && b.is_multiple_of(1024) {
        format!("{} KiB", b / 1024)
    } else {
        format!("{b} bytes")
    }
}

/// A `Cors { origins, methods, headers, credentials, maxAge }` policy, checked.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CorsPolicy {
    pub origins: Vec<String>,
    pub methods: Vec<String>,
    pub headers: Vec<String>,
    pub credentials: bool,
    pub max_age: i64,
}

fn texts(v: Option<&Value>) -> Vec<String> {
    v.and_then(|l| l.as_list()).unwrap_or_default().iter().map(|x| x.as_str().unwrap_or_default().to_string()).collect()
}

/// An origin as a browser sends it: scheme://host[:port], nothing else. The canonical spelling
/// if `t` is close to one, for the message.
fn check_origin(t: &str) -> Result<(), Option<String>> {
    let of = |t: &str| url::Url::parse(t).ok().filter(|u| matches!(u.scheme(), "http" | "https")).map(|u| u.origin().ascii_serialization());
    // A URL may have more in its host than a name that somebody has, such as the `;` that ends a part of a page's policy.
    let named = |o: &String| o.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._:/[]".contains(&b));
    let canon = of(t).or_else(|| if t.contains("://") { None } else { of(&format!("https://{t}")) }).filter(named);
    if canon.as_deref() == Some(t) { Ok(()) } else { Err(canon) }
}

/// An origin, or all below one: `https://*.example.com`.
fn check_site(t: &str) -> Result<(), Option<String>> {
    let Some((scheme, rest)) = t.split_once("://*.") else { return check_origin(t) };
    let below = |o: String| o.replacen("://", "://*.", 1);
    match check_origin(&format!("{scheme}://{rest}")) {
        // Nobody has all of `*.com`.
        Ok(()) if rest.split(':').next().is_some_and(|host| host.contains('.')) => Ok(()),
        Ok(()) => Err(None),
        Err(canon) => Err(canon.map(below)),
    }
}

/// `: write "https://app.example"`, or what it should be.
fn instead(canon: Option<String>, is: &str) -> String {
    canon.map(|c| format!(": write {}", quote(&c))).unwrap_or_else(|| format!(": {is}"))
}

impl CorsPolicy {
    fn of(v: &Value) -> Result<CorsPolicy, String> {
        let origins = texts(v.field("origins"));
        let methods: Vec<String> = texts(v.field("methods")).into_iter().map(|m| m.to_ascii_uppercase()).collect();
        let headers: Vec<String> = texts(v.field("headers")).into_iter().map(|h| h.to_ascii_lowercase()).collect();
        let credentials = matches!(v.field("credentials"), Some(Value::Bool(true)));
        let max_age = v.field("maxAge").and_then(|m| m.as_int()).unwrap_or_default();
        if origins.is_empty() {
            return Err("Router.cors needs at least one origin, as in [\"https://app.example\"], or [\"*\"] for any".into());
        }
        for o in &origins {
            if o == "*" {
                if origins.len() > 1 {
                    return Err("Router.cors: \"*\" already allows every origin, so list it alone".into());
                }
                continue;
            }
            if let Err(canon) = check_origin(o) {
                let is = if o.contains("://*.") { "name each one, or allow any with [\"*\"]" } else { "an origin is scheme://host[:port], with no path" };
                return Err(format!("Router.cors: {} is not an origin{}", quote(o), instead(canon, is)));
            }
        }
        if credentials && origins.iter().any(|o| o == "*") {
            return Err("Router.cors: credentials: true needs the origins listed by name; browsers refuse credentials with \"*\"".into());
        }
        if methods.is_empty() {
            return Err("Router.cors needs at least one method, as in [\"GET\", \"POST\"]".into());
        }
        if let Some(m) = methods.iter().find(|m| !CORS_METHODS.contains(&m.as_str())) {
            return Err(format!("Router.cors: {} is not a method a policy can allow (it allows {})", quote(m), CORS_METHODS.join(", ")));
        }
        if let Some(h) = headers.iter().find(|h| h.is_empty() || !h.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')) {
            return Err(format!("Router.cors: {} is not a header name", quote(h)));
        }
        if !(0..=MAX_CORS_AGE).contains(&max_age) {
            return Err(format!("Router.cors: maxAge is 0 to {MAX_CORS_AGE} seconds, not {max_age}"));
        }
        Ok(CorsPolicy { origins, methods, headers, credentials, max_age })
    }

    fn any_origin(&self) -> bool {
        self.origins.iter().any(|o| o == "*")
    }

    /// Whether pages of `origin` may call the route from the browser.
    pub fn allows(&self, origin: &str) -> bool {
        self.any_origin() || self.origins.iter().any(|o| o == origin)
    }

    /// The headers an answer to `origin` carries: `Access-Control-Allow-Origin` (and
    /// `-Credentials`) for an origin the policy lists, nothing else for one it doesn't, so the
    /// browser keeps the answer from the page. `Vary: Origin` whenever the answer depends on it.
    pub fn answer_headers(&self, origin: Option<&str>) -> Vec<(String, String)> {
        let mut out = vec![];
        if !self.any_origin() {
            out.push(("vary".to_string(), "origin".to_string()));
        }
        let Some(o) = origin.filter(|o| self.allows(o)) else { return out };
        let allow = if self.any_origin() && !self.credentials { "*".to_string() } else { o.to_string() };
        if allow != "*" && self.any_origin() {
            out.push(("vary".to_string(), "origin".to_string()));
        }
        out.push(("access-control-allow-origin".to_string(), allow));
        if self.credentials {
            out.push(("access-control-allow-credentials".to_string(), "true".to_string()));
        }
        out
    }

    /// The answer to a preflight (`OPTIONS` with `Access-Control-Request-Method`): `204`, with
    /// the policy's methods, headers and max age when it allows the origin, the method and every
    /// header asked for; without them (so the browser refuses) when it doesn't.
    pub fn preflight(&self, origin: &str, method: &str, asked: Option<&str>) -> Value {
        let mut hs = vec![("vary".to_string(), "origin, access-control-request-method, access-control-request-headers".to_string())];
        let method_ok = self.methods.iter().any(|m| m == method) || (method == "HEAD" && self.methods.iter().any(|m| m == "GET"));
        let headers_ok =
            asked.unwrap_or_default().split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).all(|h| self.headers.contains(&h));
        if self.allows(origin) && method_ok && headers_ok {
            hs.extend(self.answer_headers(Some(origin)).into_iter().filter(|(k, _)| k != "vary"));
            hs.push(("access-control-allow-methods".to_string(), self.methods.join(", ")));
            if !self.headers.is_empty() {
                hs.push(("access-control-allow-headers".to_string(), self.headers.join(", ")));
            }
            hs.push(("access-control-max-age".to_string(), self.max_age.to_string()));
        }
        crate::http::resp(204, hs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect(), "", vec![])
    }
}

/// `Router.limit(r, Limits { body })`: the largest body each route of `r` reads. A limit set
/// further in (on a router inside `r`) wins.
fn limit_routes(r: &Value, limits: &Value) -> R<Value> {
    let body = limits.field("body").and_then(|b| b.as_int()).unwrap_or(-1);
    if !(0..=MAX_STREAMED_BODY).contains(&body) {
        return fail("runtime", format!("Router.limit: body is 0 to {MAX_STREAMED_BODY} bytes (1 TiB), not {body}"));
    }
    let out = routes_of(r)
        .into_iter()
        .map(|route| if route.field("limit").is_some() { route } else { crate::http::with(&route, "limit", Value::Int(body)) })
        .collect();
    Ok(router(out))
}

/// `Router.cors(r, Cors { ... })`: the CORS policy of every route of `r`. A route takes one.
fn cors_routes(r: &Value, c: &Value) -> R<Value> {
    if let Err(m) = CorsPolicy::of(c) {
        return fail("runtime", m);
    }
    let mut out = vec![];
    for route in routes_of(r) {
        if route.field("cors").is_some() {
            let key = if is_fallback(&route) { FALLBACK.to_string() } else { format!("{} {}", text_of(&route, "method"), text_of(&route, "pattern")) };
            return fail("runtime", format!("Router.cors: {key} already has a CORS policy from a router inside this one; give each route one"));
        }
        out.push(crate::http::with(&route, "cors", c.clone()));
    }
    Ok(router(out))
}

/// `Router.images(r, sites)`: the other sites whose pictures the pages of `r` show. Those that a router inside `r`
/// names count too.
fn images_routes(r: &Value, sites: &Value) -> R<Value> {
    let few = |n: usize| {
        if n <= MAX_IMAGE_SITES {
            return Ok(());
        }
        fail(
            "runtime",
            format!(
                "Router.images: {n} sites are more than the {MAX_IMAGE_SITES} that a page can name: write \"https://*.example.com\" for all those of one domain, or [\"*\"] for any site"
            ),
        )
    };
    few(sites.as_list().unwrap_or_default().len())?;
    let named = texts(Some(sites));
    if named.is_empty() {
        return fail("runtime", "Router.images needs at least one site, as in [\"https://images.example\"], or [\"*\"] for any");
    }
    for s in &named {
        if s == "*" {
            if named.len() > 1 {
                return fail("runtime", "Router.images: \"*\" already means every site, so list it alone");
            }
        } else if let Err(canon) = check_site(s) {
            return fail("runtime", format!("Router.images: {} is not a site{}", quote(s), instead(canon, "a site is scheme://host[:port], with no path")));
        }
    }
    let mut out = vec![];
    for route in routes_of(r) {
        let mut all = texts(route.field("images"));
        for s in &named {
            if !all.contains(s) {
                all.push(s.clone());
            }
        }
        if all.iter().any(|s| s == "*") {
            all = vec!["*".to_string()];
        }
        few(all.len())?;
        out.push(crate::http::with(&route, "images", Value::list(all.into_iter().map(Value::text).collect())));
    }
    Ok(router(out))
}

fn settings_of(route: &Value) -> RouteSettings {
    RouteSettings {
        body: route.field("limit").and_then(|b| b.as_int()).map(|b| b.max(0) as u64),
        cors: route.field("cors").and_then(|c| CorsPolicy::of(c).ok()),
        images: texts(route.field("images")),
    }
}

/// A route whose body is held in memory can't be given a limit past `MAX_ROUTE_BODY`: only one
/// that reads it as it arrives (`receives`).
pub fn check_limit(key: &str, settings: &RouteSettings, receives: bool) -> Result<(), String> {
    match settings.body {
        Some(b) if b > MAX_ROUTE_BODY as u64 && !receives => Err(format!(
            "{key} has a limit of {}, but its body is read into memory first, which takes up to 32 MiB: read a larger one as it arrives, with Request.readStream, Request.readForm or Files.receive",
            bytes_text(b)
        )),
        _ => Ok(()),
    }
}

/// Settings that cannot hold together: two CORS policies for one path (a browser's preflight
/// asks the path, so one policy must answer it).
pub fn check_settings(routes: &[FlatRoute]) -> Result<(), String> {
    let mut first: HashMap<&str, &FlatRoute> = HashMap::new();
    for b in routes.iter().filter(|r| r.settings.cors.is_some()) {
        let path = b.key.split_once(' ').map(|x| x.1).unwrap_or_default();
        let a = *first.entry(path).or_insert(b);
        if a.settings.cors != b.settings.cors {
            return Err(format!("{} and {} have different CORS policies; one path takes one policy, so give both routes the same Router.cors", a.key, b.key));
        }
    }
    Ok(())
}

/// A preflight: `OPTIONS` with an `Origin` and the method it asks for.
pub fn preflight_of<'a>(method: &str, origin: Option<&'a str>, asked: Option<&'a str>) -> Option<(&'a str, &'a str)> {
    if method != "OPTIONS" {
        return None;
    }
    Some((origin?, asked?))
}

// ---------- the phase 6 layers ----------

const REFERRER_POLICIES: [&str; 8] = [
    "no-referrer",
    "no-referrer-when-downgrade",
    "origin",
    "origin-when-cross-origin",
    "same-origin",
    "strict-origin",
    "strict-origin-when-cross-origin",
    "unsafe-url",
];
/// The longest HSTS max-age: two years.
const MAX_HSTS: i64 = 63_072_000;

/// `SecurityHeaders { hsts, frameAncestors, referrerPolicy }`, checked: the layer's state is
/// the hsts seconds, the frame-ancestors source list and the referrer policy.
fn security_headers(v: &Value) -> R<Vec<Value>> {
    let hsts = v.field("hsts").and_then(|h| h.as_int()).unwrap_or(-1);
    if !(0..=MAX_HSTS).contains(&hsts) {
        return fail("runtime", format!("Layer.securityHeaders: hsts is 0 (none) to {MAX_HSTS} seconds, not {hsts}"));
    }
    let mut sources = vec![];
    let list = texts(v.field("frameAncestors"));
    for a in &list {
        let s = match a.as_str() {
            "self" | "'self'" => "'self'".to_string(),
            "none" | "'none'" => {
                if list.len() > 1 {
                    return fail("runtime", "Layer.securityHeaders: frameAncestors \"none\" allows no page to frame this one, so list it alone");
                }
                "'none'".to_string()
            }
            o => match check_origin(o) {
                Ok(()) => o.to_string(),
                Err(canon) => {
                    let hint = instead(canon, "write \"none\", \"self\", or an origin such as \"https://example.com\"");
                    return fail("runtime", format!("Layer.securityHeaders: frameAncestors {} is not an origin{hint}", quote(o)));
                }
            },
        };
        sources.push(s);
    }
    if sources.is_empty() {
        return fail("runtime", "Layer.securityHeaders: frameAncestors lists who may show these pages in a frame: [\"none\"], [\"self\"], or origins");
    }
    let referrer = v.field("referrerPolicy").and_then(|r| r.as_str()).unwrap_or_default().to_string();
    if !REFERRER_POLICIES.contains(&referrer.as_str()) {
        return fail("runtime", format!("Layer.securityHeaders: referrerPolicy {} is not one of {}", quote(&referrer), REFERRER_POLICIES.join(", ")));
    }
    Ok(vec![Value::Int(hsts), Value::text(sources.join(" ")), Value::text(referrer)])
}

fn has_header(r: &Value, k: &str) -> bool {
    response_header(r, k).is_some()
}

fn response_header(r: &Value, k: &str) -> Option<String> {
    r.field("headers").and_then(|h| h.as_list()).unwrap_or_default().iter().find_map(|kv| {
        let kv = kv.as_list().unwrap_or_default();
        let name = kv.first().and_then(|x| x.as_str())?;
        if name.eq_ignore_ascii_case(k) { kv.get(1).and_then(|x| x.as_str()).map(String::from) } else { None }
    })
}

/// The response with header `k` set to `v`, replacing any it had.
fn set_header(r: &Value, k: &str, v: &str) -> Value {
    let mut hs: Vec<Value> = r
        .field("headers")
        .and_then(|h| h.as_list())
        .unwrap_or_default()
        .iter()
        .filter(|kv| !kv.as_list().and_then(|p| p.first()).and_then(|x| x.as_str()).is_some_and(|n| n.eq_ignore_ascii_case(k)))
        .cloned()
        .collect();
    hs.push(Value::list(vec![Value::text(k), Value::text(v)]));
    crate::http::with(r, "headers", Value::list(hs))
}

/// The headers the handler did not set itself. Those that every page comes with are none of its own.
fn add_security_headers(res: &Value, state: &[Value]) -> Value {
    let hsts = state.first().and_then(|h| h.as_int()).unwrap_or_default();
    let frame = state.get(1).and_then(|f| f.as_str()).unwrap_or("'none'").to_string();
    let referrer = state.get(2).and_then(|r| r.as_str()).unwrap_or("no-referrer").to_string();
    let mut r = res.clone();
    // Where the handler, or a layer inside this one, said who may frame the page, the policy names
    // them or there is an `x-frame-options`.
    let unsaid = |policy: &String| is_page_policy(policy) && policy.contains(FRAMED_BY_NONE) && !has_header(&r, "x-frame-options");
    if let Some(policy) = response_header(&r, "content-security-policy").filter(unsaid) {
        r = set_header(&r, "content-security-policy", &policy.replace(FRAMED_BY_NONE, &format!("frame-ancestors {frame}")));
        if response_header(&r, "referrer-policy").as_deref() == Some(PAGE_REFERRER) {
            r = set_header(&r, "referrer-policy", &referrer);
        }
    }
    if hsts > 0 && !has_header(&r, "strict-transport-security") {
        r = add_header(&r, "strict-transport-security", &format!("max-age={hsts}"));
    }
    match response_header(&r, "content-security-policy") {
        Some(csp) if csp.contains("frame-ancestors") => {}
        Some(csp) => r = set_header(&r, "content-security-policy", &format!("{}; frame-ancestors {frame}", csp.trim_end_matches([';', ' ']))),
        None => r = add_header(&r, "content-security-policy", &format!("frame-ancestors {frame}")),
    }
    // For browsers that predate frame-ancestors.
    if !has_header(&r, "x-frame-options") {
        match frame.as_str() {
            "'none'" => r = add_header(&r, "x-frame-options", "DENY"),
            "'self'" => r = add_header(&r, "x-frame-options", "SAMEORIGIN"),
            _ => {}
        }
    }
    if !has_header(&r, "referrer-policy") {
        r = add_header(&r, "referrer-policy", &referrer);
    }
    r
}

/// A request id a proxy may set: 1 to 128 letters, digits and `-_.:`.
fn usable_id(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}

/// `Layer.requestId`: the request's id is its `x-request-id` (when a proxy set a usable one)
/// or a new one; `Request.id` reads it, the lines that the request logs and an error that ends
/// it have it, and the answer carries it back in `x-request-id`. A run that does not keep time
/// (a test) numbers its ids, so its answers stay a function of its inputs.
fn request_id(rt: &Runtime, req: Value, next: Value) -> R<Value> {
    let id = match header(&req, "x-request-id").filter(|v| usable_id(v)) {
        Some(v) => v.to_string(),
        None => rt.new_request_id(),
    };
    let req = crate::http::with(&req, "id", Value::text(&id));
    let outer = rt.set_request(Some(id.clone()));
    let out = rt.apply(&next, vec![req]);
    rt.set_request(outer);
    let res = out.map_err(|c| match c {
        Ctl::Err(e) => Ctl::Err(of_request(e, &id)),
        c => c,
    })?;
    rt.work(crate::cost::headers_of(&res))?;
    Ok(if has_header(&res, "x-request-id") { res } else { add_header(&res, "x-request-id", &id) })
}

/// `Layer.etag`: a `200` answer to `GET` or `HEAD` gets an `ETag`, the sha256 of its body,
/// and a request whose `If-None-Match` names it gets `304` with no body. A stream, a stored
/// file or an answer that set its own ETag is left as it is.
fn etag(rt: &Runtime, req: Value, next: Value) -> R<Value> {
    let method = text_of(&req, "method").to_string();
    let res = rt.apply(&next, vec![req.clone()])?;
    if !matches!(method.as_str(), "GET" | "HEAD") || res.field("status").and_then(|s| s.as_int()) != Some(200) {
        return Ok(res);
    }
    if ["stream", "file", "passthrough"].iter().any(|k| res.field(k).is_some_and(|v| !matches!(v, Value::Unit))) {
        return Ok(res);
    }
    let asked = header(&req, "if-none-match");
    rt.work(crate::cost::headers_of(&res).saturating_add(asked.map_or(0, str::len).saturating_mul(8)))?;
    let tag = match response_header(&res, "etag") {
        Some(t) => t,
        None => {
            use sha2::Digest;
            let body = match res.field(crate::http::BODY_BYTES) {
                Some(Value::Bytes(b)) => b.as_slice(),
                _ => res.field("body").and_then(|b| b.as_str()).unwrap_or_default().as_bytes(),
            };
            rt.work(crate::cost::hashed(body.len()))?;
            format!("\"{}\"", hex::encode(sha2::Sha256::digest(body)))
        }
    };
    let res = if has_header(&res, "etag") { res } else { add_header(&res, "etag", &tag) };
    fn bare(tag: &str) -> &str {
        tag.trim().trim_start_matches("W/")
    }
    let ours = bare(&tag);
    if !asked.is_some_and(|tags| tags.split(',').any(|t| t.trim() == "*" || bare(t) == ours)) {
        return Ok(res);
    }
    let keep: Vec<Value> = res
        .field("headers")
        .and_then(|h| h.as_list())
        .unwrap_or_default()
        .iter()
        .filter(|kv| {
            !kv.as_list()
                .and_then(|p| p.first())
                .and_then(|x| x.as_str())
                .is_some_and(|n| n.eq_ignore_ascii_case("content-type") || n.eq_ignore_ascii_case("content-length"))
        })
        .cloned()
        .collect();
    let r = crate::http::with(&res, "status", Value::Int(304));
    let r = crate::http::without(&crate::http::with(&r, "headers", Value::list(keep)), crate::http::BODY_BYTES);
    Ok(crate::http::with(&r, "body", Value::text("")))
}

// ---------- matching a request to a route ----------

/// decodeURIComponent: None where JavaScript would throw.
pub fn decode_component(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if !(b.get(i + 1).is_some_and(|c| c.is_ascii_hexdigit()) && b.get(i + 2).is_some_and(|c| c.is_ascii_hexdigit())) {
                return None;
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    percent_encoding::percent_decode_str(s).decode_utf8().ok().map(|c| c.into_owned())
}

/// The route a request reached: its key in the table, the values of its path parameters in
/// order (`args`) and by name (`params`).
#[derive(Clone, Debug, PartialEq)]
pub struct Matched {
    pub key: String,
    pub args: Vec<String>,
    pub params: Vec<(String, String)>,
    /// A `HEAD` request answered by the path's `GET` route: send the headers, not the body.
    pub head: bool,
}

/// What the table says about one request, before any code runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Routing {
    /// A route answers it.
    Route(Matched),
    /// The path has routes, none for this method: `405` with `Allow`.
    WrongMethod { allow: Vec<String> },
    /// `OPTIONS` for a path with routes and no `OPTIONS` route of its own: `204` with `Allow`.
    Options { allow: Vec<String> },
    /// Nothing matched: the table's `FALLBACK` answers, if it has one.
    Fallback,
    /// Nothing matched and there is no fallback.
    NotFound,
}

/// A pattern's match: the parameters in order, by name, and how specific the pattern is.
type PatternMatch = (Vec<String>, Vec<(String, String)>, i64);

/// Does `pattern` match the path's segments? The path parameters if so.
fn match_pattern(pattern: &str, xs: &[&str]) -> Option<PatternMatch> {
    let mut ps: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let rest = ps.last().and_then(|p| p.strip_prefix('*')).map(str::to_string);
    if rest.is_some() {
        ps.pop();
        if xs.len() <= ps.len() {
            return None;
        }
    } else if ps.len() != xs.len() {
        return None;
    }
    let mut args = Vec::new();
    let mut params: Vec<(String, String)> = Vec::new();
    let bind = |name: &str, v: String, args: &mut Vec<String>, params: &mut Vec<(String, String)>| {
        args.push(v.clone());
        match params.iter_mut().find(|(k, _)| k == name) {
            Some(e) => e.1 = v,
            None => params.push((name.to_string(), v)),
        }
    };
    for (p, x) in ps.iter().zip(xs) {
        if let Some(name) = p.strip_prefix(':') {
            bind(name, decode_component(x)?, &mut args, &mut params);
        } else if p != x {
            return None;
        }
    }
    if let Some(name) = &rest {
        let v = xs[ps.len()..].iter().map(|x| decode_component(x)).collect::<Option<Vec<String>>>()?;
        bind(name, v.join("/"), &mut args, &mut params);
    }
    let score = 4 * ps.iter().filter(|p| !p.starts_with(':')).count() as i64 + 2 * i64::from(rest.is_none());
    Some((args, params, score))
}

/// Of two patterns that fit a path equally well, does `a` go before `b`? From the left, a literal
/// segment goes before a parameter, and a parameter before the rest of the path. What answers never
/// depends on the order of a table: it is stored in one, but signatures and hashes don't cover that.
fn goes_before(a: &str, b: &str) -> bool {
    let kinds = |p: &str| -> Vec<u8> {
        let segments = p.split('/').filter(|s| !s.is_empty());
        segments.map(|s| if s.starts_with('*') { 0 } else { 1 + u8::from(!s.starts_with(':')) }).collect()
    };
    kinds(a).cmp(&kinds(b)).then_with(|| b.cmp(a)).is_gt()
}

/// The best route for `method` among `keys`: the most specific wins (`GET /links` beats
/// `GET /:code` for /links, and a route that matches without a wildcard beats one with the
/// same literal parts that needs it); a route for the method itself beats `ANY`. Of equally
/// specific ones the literal part that comes first decides (`goes_before`): `GET /posts/:id`
/// beats `GET /:page/edit` for /posts/edit.
fn best_for(keys: &[&str], method: &str, xs: &[&str], any: bool) -> Option<Matched> {
    let mut best: Option<Matched> = None;
    let mut best_score: i64 = -1;
    for key in keys {
        let Some((m, pattern)) = key.split_once(' ') else { continue };
        if m != method && !(any && m == "ANY") {
            continue;
        }
        let Some((args, params, score)) = match_pattern(pattern, xs) else { continue };
        let score = 2 * score + i64::from(m != "ANY");
        let before = |b: &Matched| b.key.split_once(' ').is_some_and(|(_, other)| goes_before(pattern, other));
        if score > best_score || (score == best_score && best.as_ref().is_some_and(before)) {
            best = Some(Matched { key: key.to_string(), args, params, head: false });
            best_score = score;
        }
    }
    best
}

/// Route one request through a table's keys (`GET /x`, `ANY /files/*path`, `FALLBACK`, and
/// keys that are not routes, such as `ROUTER` or a schedule's, which no request reaches).
///
/// The rules, as axum's: a route for the method (or `ANY`) answers; a `HEAD` with no route of
/// its own is answered by the path's `GET` route without its body (before an `ANY` route); a path that has routes but
/// none for the method is `405` with `Allow` (before any fallback, so a friendly HTML 404 does
/// not hide a method mistake), except `OPTIONS`, which is `204` with `Allow`; anything else
/// goes to the fallback, if there is one.
pub fn route_request<'a>(keys: impl IntoIterator<Item = &'a str>, method: &str, pathname: &str) -> Routing {
    let xs: Vec<&str> = pathname.split('/').filter(|s| !s.is_empty()).collect();
    let mut fallback = false;
    let keys: Vec<&str> = keys
        .into_iter()
        .filter(|k| {
            fallback |= *k == FALLBACK;
            !crate::schedule::is_schedule_key(k) && k.contains(' ')
        })
        .collect();
    // HEAD: its own route, else the path's GET route (without the body), else ANY.
    if method == "HEAD" {
        if let Some(m) = best_for(&keys, "HEAD", xs.as_slice(), false) {
            return Routing::Route(m);
        }
        if let Some(mut m) = best_for(&keys, "GET", xs.as_slice(), false) {
            m.head = true;
            return Routing::Route(m);
        }
    }
    if let Some(m) = best_for(&keys, method, xs.as_slice(), true) {
        return Routing::Route(m);
    }
    let mut allow: Vec<String> = vec![];
    for key in &keys {
        let Some((m, pattern)) = key.split_once(' ') else { continue };
        if match_pattern(pattern, &xs).is_some() && !allow.iter().any(|a| a == m) {
            allow.push(m.to_string());
        }
    }
    if !allow.is_empty() {
        if allow.iter().any(|a| a == "GET") && !allow.iter().any(|a| a == "HEAD") {
            allow.push("HEAD".into());
        }
        if !allow.iter().any(|a| a == "OPTIONS") {
            allow.push("OPTIONS".into());
        }
        const ORDER: &[&str] = &["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"];
        allow.sort_by_key(|m| ORDER.iter().position(|o| o == m).unwrap_or(ORDER.len()));
        return if method == "OPTIONS" { Routing::Options { allow } } else { Routing::WrongMethod { allow } };
    }
    if fallback { Routing::Fallback } else { Routing::NotFound }
}

/// Does the client prefer an HTML page to JSON (a browser's `Accept`)?
pub fn prefers_html(accept: Option<&str>) -> bool {
    accept.is_some_and(|a| a.split(',').any(|t| t.split(';').next().is_some_and(|m| m.trim().eq_ignore_ascii_case("text/html"))))
}

/// The answer to a request no route takes, as a Response value.
pub fn no_route(method: &str, pathname: &str) -> R<Value> {
    error_to_response(&http_error(404, &format!("no route for {method} {pathname}")))
}

/// The answer for a method the path has no route for, or `OPTIONS` without a route.
pub fn method_answer(routing: &Routing, method: &str, pathname: &str) -> Option<R<Value>> {
    match routing {
        Routing::WrongMethod { allow } => Some(
            error_to_response(&http_error(405, &format!("{pathname} does not take {method}; it takes {}", allow.join(", "))))
                .map(|r| add_header(&r, "allow", &allow.join(", "))),
        ),
        Routing::Options { allow } => Some(Ok(crate::http::resp(204, vec![("allow", allow.join(", "))], "", vec![]))),
        _ => None,
    }
}

fn add_header(r: &Value, k: &str, v: &str) -> Value {
    let mut hs = r.field("headers").and_then(|h| h.as_list()).unwrap_or_default().to_vec();
    hs.push(Value::list(vec![Value::text(k), Value::text(v)]));
    crate::http::with(r, "headers", Value::list(hs))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_route_by_method_with_405_head_options_and_the_fallback() {
        let keys = ["GET /notes", "POST /notes", "GET /notes/:id", "ANY /files/*p", "ROUTER", "FALLBACK"];
        let r = |m: &str, p: &str| route_request(keys, m, p);
        assert!(
            matches!(r("GET", "/notes/n1"), Routing::Route(m) if m.key == "GET /notes/:id" && m.params == vec![("id".to_string(), "n1".to_string())] && !m.head)
        );
        assert!(matches!(r("HEAD", "/notes"), Routing::Route(m) if m.key == "GET /notes" && m.head));
        assert_eq!(r("PUT", "/notes"), Routing::WrongMethod { allow: vec!["GET".into(), "HEAD".into(), "POST".into(), "OPTIONS".into()] });
        assert_eq!(r("OPTIONS", "/notes/n1"), Routing::Options { allow: vec!["GET".into(), "HEAD".into(), "OPTIONS".into()] });
        assert!(matches!(r("DELETE", "/files/a/b"), Routing::Route(m) if m.key == "ANY /files/*p"));
        assert_eq!(r("GET", "/nope"), Routing::Fallback);
        assert_eq!(route_request(["GET /a"], "GET", "/b"), Routing::NotFound);
        // A HEAD goes to the path's GET route before an ANY one.
        assert!(matches!(route_request(["GET /x/:id", "ANY /x/*rest"], "HEAD", "/x/1"), Routing::Route(m) if m.key == "GET /x/:id" && m.head));
        assert!(prefers_html(Some("text/html,application/xhtml+xml;q=0.9")) && !prefers_html(Some("application/json")) && !prefers_html(None));
    }

    #[test]
    fn the_order_of_a_table_never_decides_what_answers() {
        let mut keys = ["GET /:page/edit", "GET /posts/:id", "GET /posts/*rest", "GET /posts/:id/*rest", "GET /:a/*rest", "GET /:b", "GET /:a"];
        for _ in 0..keys.len() {
            keys.rotate_left(1);
            for table in [keys.to_vec(), keys.iter().rev().copied().collect()] {
                let answers = |path: &str, key: &str| {
                    assert!(matches!(route_request(table.iter().copied(), "GET", path), Routing::Route(m) if m.key == key), "{path} by {table:?}");
                };
                answers("/posts/edit", "GET /posts/:id");
                answers("/home/edit", "GET /:page/edit");
                answers("/posts/1/edit/2", "GET /posts/:id/*rest");
                answers("/home/1/2", "GET /:a/*rest");
                answers("/home", "GET /:a");
            }
        }
    }

    #[test]
    fn patterns() {
        assert!(check_pattern("/", "p").is_ok());
        assert!(check_pattern("/a/:b/*rest", "p").is_ok());
        assert!(check_pattern("a", "p").is_err());
        assert!(check_pattern("/a/", "p").is_err());
        assert!(check_pattern("/a//b", "p").is_err());
        assert!(check_pattern("/*rest/a", "p").is_err());
        assert!(check_pattern("/:", "p").is_err());
        assert!(check_pattern("/a b", "p").is_err());
    }
}
