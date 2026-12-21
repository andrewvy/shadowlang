//! `Http.forward(origin, req)`: a request passed on as it is (method, path, query, headers,
//! body) to the same path on an origin the environment is granted (`Http<origin>`), and the
//! origin's answer as a Response. It is a reverse proxy a program decides about: what to strip
//! or add before (`Request.withoutHeader`, `Request.withoutCookie`, `Request.withHeader`) and
//! what to keep of the answer after (`Response.withoutCookie`).
//!
//! Hop-by-hop headers and `host` never pass, either way; redirects are answered, not followed.
//! A body the origin sends whole (up to [MAX_WHOLE]) and as UTF-8 is in the Response's body;
//! anything else (a stream, bytes) is kept for the server to send, as CodeStore's streams are.
//! When the origin can't be reached, the answer is 502 with [UNREACHABLE] set.
//!
//! `Http.send(origin, req)` ([send]) sends a request the program built, not one it was given: it
//! performs `Net<origin>` (it changes something elsewhere, so it can't be undone), reads the answer
//! whole, and is what libraries for email, payments and other APIs are built on.

use crate::codestore::{Body, Streams};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use shadow_runtime::value::Value;
use std::convert::Infallible;
use std::sync::OnceLock;
use std::time::Duration;

/// The header on the 502 answer when the origin couldn't be reached (refused, timed out, ..).
pub const UNREACHABLE: &str = "x-shadow-forward-unreachable";

/// An answer up to this size, in UTF-8, goes into the Response value.
const MAX_WHOLE: u64 = 1024 * 1024;

/// Headers about one connection, not the request: never forwarded, in either direction.
const HOP: [&str; 10] = [
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
    "content-length",
];

fn hop(k: &str) -> bool {
    HOP.contains(&k) || k == "host" || k == "expect"
}

fn client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).connect_timeout(Duration::from_secs(10)).build().expect("an HTTP client")
    })
}

/// One request to forward.
pub struct Forward {
    pub method: String,
    /// The origin's URL and the request's path and query.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

fn pairs(v: Option<&Value>) -> Vec<(String, String)> {
    match v {
        Some(Value::Obj(f)) => f.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.to_string(), s.to_string()))).collect(),
        Some(Value::Rec(f)) => f.iter().filter_map(|(k, x)| x.as_str().map(|s| (k.clone(), s.to_string()))).collect(),
        _ => vec![],
    }
}

/// `Http.forward`'s arguments as the evaluator passes them: the origin's URL, and the Request.
pub fn request_of(args: &[Value]) -> Forward {
    let origin = args.first().and_then(|v| v.as_str()).unwrap_or_default().trim_end_matches('/').to_string();
    let req = args.get(1).cloned().unwrap_or_default();
    let text = |k: &str| req.field(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let mut url = format!("{origin}{}", text("path"));
    let query = pairs(req.field("query"));
    if !query.is_empty() {
        let mut q = url::form_urlencoded::Serializer::new(String::new());
        for (k, v) in &query {
            q.append_pair(k, v);
        }
        url = format!("{url}?{}", q.finish());
    }
    let headers = pairs(req.field("headers")).into_iter().filter(|(k, _)| !hop(&k.to_ascii_lowercase())).collect();
    let method = text("method");
    Forward { method: if method.is_empty() { "GET".into() } else { method }, url, headers, body: text("body") }
}

fn hs_ref(hs: &[(String, String)]) -> Vec<(&str, String)> {
    hs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

fn unreachable(why: &str) -> Value {
    shadow_runtime::http::resp(502, vec![("content-type", "text/plain; charset=utf-8".into()), (UNREACHABLE, "1".into())], &format!("{why}\n"), vec![])
}

/// Send it and answer the origin's response as a Response value (its body kept in `streams` when it isn't whole text).
pub async fn forward(f: Forward, streams: &Streams) -> Result<Value, (Value, String)> {
    let method = reqwest::Method::from_bytes(f.method.as_bytes()).unwrap_or(reqwest::Method::GET);
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &f.headers {
        if let (Ok(k), Ok(v)) = (reqwest::header::HeaderName::from_bytes(k.as_bytes()), reqwest::header::HeaderValue::from_str(v)) {
            headers.append(k, v);
        }
    }
    let mut b = client().request(method.clone(), &f.url).headers(headers);
    if !f.body.is_empty() || !(method == reqwest::Method::GET || method == reqwest::Method::HEAD) {
        b = b.body(f.body);
    }
    let up = match b.send().await {
        Ok(r) => r,
        Err(e) => return Err((unreachable("the origin could not be reached"), format!("Http.forward to {}: {e}", f.url))),
    };
    let status = up.status().as_u16() as i64;
    let mut hs: Vec<(String, String)> = vec![];
    for (k, v) in up.headers() {
        if !hop(k.as_str()) {
            hs.push((k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).to_string()));
        }
    }
    if up.content_length().is_some_and(|n| n <= MAX_WHOLE) {
        let bytes = match up.bytes().await {
            Ok(b) => b,
            Err(e) => return Err((unreachable("the origin's answer broke off"), format!("Http.forward to {}: {e}", f.url))),
        };
        return Ok(match String::from_utf8(bytes.to_vec()) {
            Ok(text) => shadow_runtime::http::resp(status, hs_ref(&hs), &text, vec![]),
            Err(_) => {
                let id = streams.keep(Full::new(bytes).boxed());
                shadow_runtime::http::resp(status, hs_ref(&hs), "", vec![("passthrough", Value::text(id))])
            }
        });
    }
    let stream = futures::StreamExt::map(up.bytes_stream(), |c| Ok::<_, Infallible>(Frame::data(c.unwrap_or_else(|_| Bytes::new()))));
    let body: Body = BodyExt::boxed(StreamBody::new(stream));
    let id = streams.keep(body);
    Ok(shadow_runtime::http::resp(status, hs_ref(&hs), "", vec![("passthrough", Value::text(id))]))
}

/// `Http.send`: the request on `client` (which follows no redirects and times out), with the
/// secret as `Authorization: Bearer` if there is one, and the answer read whole as a Response
/// value, so a workflow's journal can keep it. An answer over [MAX_WHOLE] is an error.
pub async fn send(client: &reqwest::Client, f: Forward, bearer: Option<Vec<u8>>) -> Result<Value, String> {
    let method = reqwest::Method::from_bytes(f.method.as_bytes()).map_err(|_| format!("{:?} is not a method", f.method))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &f.headers {
        let k = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|_| format!("{k:?} is not a header name"))?;
        let v = reqwest::header::HeaderValue::from_str(v).map_err(|_| format!("header {k} has a value that can't be sent"))?;
        headers.append(k, v);
    }
    if let Some(secret) = bearer {
        let mut auth = reqwest::header::HeaderValue::from_bytes(&[b"Bearer ".as_slice(), &secret].concat())
            .map_err(|_| "the secret is not a valid header value".to_string())?;
        auth.set_sensitive(true);
        headers.insert(reqwest::header::AUTHORIZATION, auth);
    }
    let mut b = client.request(method.clone(), &f.url).headers(headers);
    if !f.body.is_empty() || !(method == reqwest::Method::GET || method == reqwest::Method::HEAD) {
        b = b.body(f.body);
    }
    let up = b.send().await.map_err(|e| e.without_url().to_string())?;
    let status = up.status().as_u16() as i64;
    let mut hs: Vec<(String, String)> = vec![];
    for (k, v) in up.headers() {
        if !hop(k.as_str()) {
            hs.push((k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).to_string()));
        }
    }
    if up.content_length().is_some_and(|n| n > MAX_WHOLE) {
        return Err(format!("the answer ({status}) is larger than {MAX_WHOLE} bytes"));
    }
    let mut up = up;
    let mut body: Vec<u8> = vec![];
    while let Some(chunk) = up.chunk().await.map_err(|e| e.without_url().to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() as u64 > MAX_WHOLE {
            return Err(format!("the answer ({status}) is larger than {MAX_WHOLE} bytes"));
        }
    }
    Ok(shadow_runtime::http::resp(status, hs_ref(&hs), &String::from_utf8_lossy(&body), vec![]))
}
