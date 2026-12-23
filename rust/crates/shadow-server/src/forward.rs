//! `Http.forward(origin, req)`: a request passed on as it is (method, path, query, headers,
//! body) to the same path on an origin the environment is granted (`Http<origin>`), and the
//! origin's answer as a Response. It is a reverse proxy a program decides about: what to strip
//! or add before (`Request.withoutHeader`, `Request.withoutCookie`, `Request.withHeader`) and
//! what to keep of the answer after (`Response.withoutCookie`). Its pages come as they are, with
//! their own scripts and policy ([PASSED_ON]).
//!
//! Hop-by-hop headers and `host` never pass, either way; redirects are answered, not followed.
//! A body the origin sends whole (up to [MAX_WHOLE]) and as UTF-8 is in the Response's body;
//! anything else (a stream, bytes) is kept for the server to send, as CodeStore's streams are.
//! When the origin can't be reached, the answer is 502 with [UNREACHABLE] set.
//!
//! `Http.read(origin, req)` and `Http.send(origin, req)` ([send]) send a request the program
//! built, not one it was given: read only GET or HEAD (`Http<origin>`), send any method
//! (`Net<origin>`, since it changes something elsewhere and can't be undone). Each reads the
//! answer whole, as text and as bytes, and gives back `Ok(response)`, or `Err(failure)` when no
//! answer came. They are what libraries for email, payments and other APIs are built on.
//!
//! A call the environment allows only through `Net<public>`, `Http<public>` or a bare grant
//! reaches only addresses on the public internet ([public_client]): its host is resolved by
//! [shadow_runtime::netguard], the connection goes to an address that was checked, and only to
//! ports 80 and 443.

use crate::codestore::{Body, Streams};
use bytes::Bytes;
use http_body_util::{BodyExt, Full, StreamBody};
use hyper::body::Frame;
use shadow_runtime::http::PASSED_ON;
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

/// Resolves a host to its public addresses only ([shadow_runtime::netguard]).
struct PublicResolver;

impl reqwest::dns::Resolve for PublicResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            let addrs = shadow_runtime::netguard::resolve_public(&host, 0)
                .await
                .map_err(|e| Box::new(std::io::Error::other(e)) as Box<dyn std::error::Error + Send + Sync>)?;
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The client for calls that may reach only public addresses: no redirects, and every name
/// resolved by [PublicResolver]. (A URL whose host is an address is checked in [check_public].)
pub fn public_client() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .user_agent("shadowlang")
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .dns_resolver(std::sync::Arc::new(PublicResolver))
            .build()
            .expect("an HTTP client")
    })
}

/// Refuse a public-only call to a port other than 80 or 443, or to a host written as an address
/// that is not public (names are checked as they are resolved).
pub fn check_public(url: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|e| format!("{url}: {e}"))?;
    let port = u.port_or_known_default().unwrap_or(0);
    if port != 80 && port != 443 {
        return Err(format!("port {port}: a call through Net<public> or Http<public> reaches only ports 80 and 443"));
    }
    let ip = match u.host() {
        Some(url::Host::Ipv4(a)) => Some(std::net::IpAddr::V4(a)),
        Some(url::Host::Ipv6(a)) => Some(std::net::IpAddr::V6(a)),
        _ => None,
    };
    match ip {
        Some(ip) if !shadow_runtime::netguard::is_public(ip) => Err(shadow_runtime::netguard::blocked(u.host_str().unwrap_or_default())),
        _ => Ok(()),
    }
}

/// One request to forward or send.
pub struct Forward {
    pub method: String,
    /// The origin's URL and the request's path and query.
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body when it is bytes (`Request.withBytes`), sent in place of `body`.
    pub bytes: Option<std::sync::Arc<Vec<u8>>>,
    /// How long to wait (`Request.withTimeout`), when not the usual 30 s.
    pub timeout: Option<Duration>,
    /// Whether it may reach only public addresses.
    pub public_only: bool,
}

impl Forward {
    fn body(&self) -> reqwest::Body {
        match &self.bytes {
            Some(b) => reqwest::Body::from(b.to_vec()),
            None => reqwest::Body::from(self.body.clone()),
        }
    }
    fn has_body(&self) -> bool {
        self.bytes.as_ref().is_some_and(|b| !b.is_empty()) || !self.body.is_empty()
    }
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
    let bytes = match req.field(shadow_runtime::http::BODY_BYTES) {
        Some(Value::Bytes(b)) => Some(b.clone()),
        _ => None,
    };
    let timeout = req.field("timeout").and_then(|t| t.as_int()).map(|ms| Duration::from_millis(ms.max(1) as u64));
    let public_only = matches!(args.get(2), Some(Value::Bool(true)));
    Forward { method: if method.is_empty() { "GET".into() } else { method }, url, headers, body: text("body"), bytes, timeout, public_only }
}

fn hs_ref(hs: &[(String, String)]) -> Vec<(&str, String)> {
    hs.iter().map(|(k, v)| (k.as_str(), v.clone())).collect()
}

fn unreachable(why: &str) -> Value {
    let headers = vec![("content-type", "text/plain; charset=utf-8".into()), (UNREACHABLE, "1".into())];
    shadow_runtime::http::resp(502, headers, &format!("{why}\n"), vec![(PASSED_ON, Value::Bool(true))])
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
    if f.public_only
        && let Err(why) = check_public(&f.url)
    {
        return Err((unreachable("the origin is not on the public internet"), format!("Http.forward to {}: {why}", f.url)));
    }
    let c = if f.public_only { public_client() } else { client() };
    let mut b = c.request(method.clone(), &f.url).headers(headers);
    if f.has_body() || !(method == reqwest::Method::GET || method == reqwest::Method::HEAD) {
        b = b.body(f.body());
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
            Ok(text) => shadow_runtime::http::resp(status, hs_ref(&hs), &text, vec![(PASSED_ON, Value::Bool(true))]),
            Err(_) => {
                let id = streams.keep(Full::new(bytes).boxed());
                shadow_runtime::http::resp(status, hs_ref(&hs), "", vec![("passthrough", Value::text(id)), (PASSED_ON, Value::Bool(true))])
            }
        });
    }
    let stream = futures::StreamExt::map(up.bytes_stream(), |c| Ok::<_, Infallible>(Frame::data(c.unwrap_or_else(|_| Bytes::new()))));
    let body: Body = BodyExt::boxed(StreamBody::new(stream));
    let id = streams.keep(body);
    Ok(shadow_runtime::http::resp(status, hs_ref(&hs), "", vec![("passthrough", Value::text(id)), (PASSED_ON, Value::Bool(true))]))
}

/// Credentials as they go onto the wire (`Request.withAuth`): a header, or a query parameter.
pub enum WireAuth {
    Header(String, Vec<u8>),
    Query(String, String),
}

/// Why a call got no answer: an `HttpFailure`.
pub fn failure_of(e: &reqwest::Error) -> Value {
    use shadow_runtime::http::failure;
    let mut why = e.without_url_text();
    let mut src: Option<&dyn std::error::Error> = std::error::Error::source(e);
    while let Some(s) = src {
        why = format!("{why}: {s}");
        src = s.source();
    }
    if e.is_timeout() {
        return failure("TimedOut", None);
    }
    if why.contains("is not on the public internet") {
        let host = why.split(": ").find(|p| p.contains("is not on the public internet")).unwrap_or(&why).to_string();
        return failure("Blocked", Some(Value::text(host)));
    }
    if why.contains("dns error") || why.contains("failed to lookup address") || why.contains("no address") {
        return failure("UnknownHost", None);
    }
    if why.contains("certificate") || why.contains("tls") || why.contains("TLS") {
        return failure("TlsFailed", Some(Value::text(why)));
    }
    failure("Unreachable", Some(Value::text(why)))
}

trait WithoutUrl {
    fn without_url_text(&self) -> String;
}
impl WithoutUrl for reqwest::Error {
    fn without_url_text(&self) -> String {
        // reqwest's own text names the URL, which may carry a query key: keep only the kind.
        if self.is_connect() {
            "could not connect".into()
        } else if self.is_body() || self.is_decode() {
            "the answer broke off".into()
        } else if self.is_request() {
            "the request could not be sent".into()
        } else {
            "the call failed".into()
        }
    }
}

/// `Http.read` and `Http.send`: the request on `client` (which follows no redirects), with its
/// credentials if it has any, and the answer read whole as a Response value (`Ok`), so a
/// workflow's journal can keep it; `Err` with an `HttpFailure` when no answer came or it was
/// larger than [MAX_WHOLE]. The outer error is a bug in the program (a header that can't be sent).
/// The request as it goes on the wire, with its credentials; a failure (`Blocked`) when it may
/// not go to that address.
fn prepare(client: &reqwest::Client, f: &Forward, auth: Option<WireAuth>) -> Result<Result<reqwest::RequestBuilder, Value>, String> {
    use shadow_runtime::http::failure;
    let method = reqwest::Method::from_bytes(f.method.as_bytes()).map_err(|_| format!("{:?} is not a method", f.method))?;
    let mut headers = reqwest::header::HeaderMap::new();
    for (k, v) in &f.headers {
        let k = reqwest::header::HeaderName::from_bytes(k.as_bytes()).map_err(|_| format!("{k:?} is not a header name"))?;
        let v = reqwest::header::HeaderValue::from_str(v).map_err(|_| format!("header {k} has a value that can't be sent"))?;
        headers.append(k, v);
    }
    let mut url = f.url.clone();
    match auth {
        Some(WireAuth::Header(name, value)) => {
            let k = reqwest::header::HeaderName::from_bytes(name.as_bytes()).map_err(|_| format!("{name:?} is not a header name"))?;
            let mut v = reqwest::header::HeaderValue::from_bytes(&value).map_err(|_| "the secret is not a valid header value".to_string())?;
            v.set_sensitive(true);
            headers.insert(k, v);
        }
        Some(WireAuth::Query(name, value)) => {
            let mut u = url::Url::parse(&url).map_err(|e| e.to_string())?;
            u.query_pairs_mut().append_pair(&name, &value);
            url = u.to_string();
        }
        None => {}
    }
    if f.public_only
        && let Err(why) = check_public(&url)
    {
        return Ok(Err(failure("Blocked", Some(Value::text(why)))));
    }
    let mut b = client.request(method.clone(), &url).headers(headers);
    if f.has_body() || !(method == reqwest::Method::GET || method == reqwest::Method::HEAD) {
        b = b.body(f.body());
    }
    Ok(Ok(b))
}

/// An answer's status and headers (hop-by-hop headers left out).
fn head_of(up: &reqwest::Response) -> (i64, Vec<(String, String)>) {
    let mut hs: Vec<(String, String)> = vec![];
    for (k, v) in up.headers() {
        if !hop(k.as_str()) {
            hs.push((k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).to_string()));
        }
    }
    (up.status().as_u16() as i64, hs)
}

pub async fn send(client: &reqwest::Client, f: Forward, auth: Option<WireAuth>) -> Result<Value, String> {
    use shadow_runtime::http::failure;
    let b = match prepare(client, &f, auth)? {
        Ok(b) => b.timeout(f.timeout.unwrap_or(crate::handler::HTTP_TIMEOUT)),
        Err(blocked) => return Ok(blocked),
    };
    let up = match b.send().await {
        Ok(r) => r,
        Err(e) => return Ok(failure_of(&e)),
    };
    let (status, hs) = head_of(&up);
    if up.content_length().is_some_and(|n| n > MAX_WHOLE) {
        return Ok(failure("TooLarge", Some(Value::Int(MAX_WHOLE as i64))));
    }
    let mut up = up;
    let mut body: Vec<u8> = vec![];
    loop {
        match up.chunk().await {
            Ok(Some(chunk)) => {
                body.extend_from_slice(&chunk);
                if body.len() as u64 > MAX_WHOLE {
                    return Ok(failure("TooLarge", Some(Value::Int(MAX_WHOLE as i64))));
                }
            }
            Ok(None) => break,
            Err(e) => return Ok(failure_of(&e)),
        }
    }
    let text = String::from_utf8_lossy(&body).to_string();
    let bytes = Value::Bytes(std::sync::Arc::new(body));
    Ok(Value::ctor("Ok", vec![shadow_runtime::http::answered(status, hs, &text, vec![(shadow_runtime::http::BODY_BYTES, bytes)])]))
}

/// Send a request and wait only for the answer's status and headers (`Http.readStream`,
/// `Http.sendStream`): the body is read part by part after. The request's timeout bounds the
/// wait for the head here, and each wait for a part of the body (`next`); none bounds the whole.
pub async fn open(client: &reqwest::Client, f: Forward, auth: Option<WireAuth>) -> Result<Result<(reqwest::Response, Value), Value>, String> {
    use shadow_runtime::http::failure;
    let wait = f.timeout.unwrap_or(crate::handler::HTTP_TIMEOUT);
    let b = match prepare(client, &f, auth)? {
        Ok(b) => b,
        Err(blocked) => return Ok(Err(blocked)),
    };
    let up = match tokio::time::timeout(wait, b.send()).await {
        Ok(Ok(r)) => r,
        Ok(Err(e)) => return Ok(Err(failure_of(&e))),
        Err(_) => return Ok(Err(failure("TimedOut", None))),
    };
    let (status, hs) = head_of(&up);
    Ok(Ok((up, shadow_runtime::http::answered(status, hs, "", vec![]))))
}

/// The next part of an open answer's body: Bytes, Unit at its end, or a failure (`Err(..)`).
pub async fn next(up: &mut reqwest::Response, wait: Duration) -> Value {
    use shadow_runtime::http::failure;
    match tokio::time::timeout(wait, up.chunk()).await {
        Ok(Ok(Some(c))) => Value::Bytes(std::sync::Arc::new(c.to_vec())),
        Ok(Ok(None)) => Value::Unit,
        Ok(Err(e)) => failure_of(&e),
        Err(_) => failure("TimedOut", None),
    }
}
