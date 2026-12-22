//! What a handler's value means on the wire: rendering responses and parsing multipart bodies.

use regex::Regex;
use sha2::{Digest, Sha256};
use shadow_runtime::eval::{Ctl, Error, rt_error};
use shadow_runtime::http::{Answers, FILE_BYTES, render_value, render_value_as};
use shadow_runtime::value::{Fields, Value, utf16_slice};
use std::sync::{Arc, OnceLock};

pub const TEXT: &str = "text/plain; charset=utf-8";
/// Request bodies larger than this are refused with 413 before any code runs.
pub const MAX_BODY: usize = 1024 * 1024;
/// Multipart uploads may be larger, up to this.
pub const MAX_UPLOAD: usize = 10 * 1024 * 1024;
pub const BODY_METHODS: [&str; 3] = ["POST", "PUT", "PATCH"];

#[derive(Clone)]
pub struct LiveSpec {
    pub title: String,
    pub init: Value,
    pub update: Value,
    pub view: Value,
    /// model -> List<Sub<msg>>, when given (Live.appWith).
    pub subs: Option<Value>,
}

#[derive(Clone)]
pub enum StreamSpec {
    /// named: each event carries an `event: <topic>` line (Response.namedEvents). Unnamed
    /// events reach a browser's EventSource.onmessage; named ones only addEventListener(topic).
    Events {
        topics: Vec<String>,
        named: bool,
    },
    /// on_open: () -> messages, run once right after the upgrade, when given (Response.socketWith).
    Socket {
        topics: Vec<String>,
        on_open: Option<Value>,
        on_message: Value,
        binary: bool,
    },
    Live(LiveSpec),
    /// A body the program writes as it goes (Response.stream): `body` runs once the status and
    /// headers are sent, and each Stream.write goes out as it is made.
    Body {
        status: u16,
        body: Value,
    },
}

/// A response as a handler described it.
pub struct ResOut {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: String,
    /// The body when the program gave bytes (`Response.bytes`), sent in place of `body`.
    pub bytes: Option<std::sync::Arc<Vec<u8>>>,
    /// Serve this stored file (sha256) as the body.
    pub file: Option<String>,
    /// Send the stream CodeStore kept under this id as the body.
    pub passthrough: Option<String>,
    pub stream: Option<StreamSpec>,
}

fn ctl(c: Ctl) -> Error {
    match c {
        Ctl::Err(e) => e,
        _ => rt_error("runtime", "a handler ended outside its handle"),
    }
}

fn text_list(v: Option<&Value>) -> Vec<String> {
    v.and_then(|v| v.as_list()).unwrap_or_default().iter().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn res_of(v: &Value) -> ResOut {
    let headers = v
        .field("headers")
        .and_then(|h| h.as_list())
        .unwrap_or_default()
        .iter()
        .map(|kv| {
            let kv = kv.as_list().unwrap_or_default();
            (kv.first().and_then(|x| x.as_str()).unwrap_or_default().to_string(), kv.get(1).and_then(|x| x.as_str()).unwrap_or_default().to_string())
        })
        .collect();
    let stream = v.field("stream").map(|s| {
        let get = |k: &str| s.field(k).cloned().unwrap_or_default();
        match s.field("kind").and_then(|k| k.as_str()).unwrap_or_default() {
            "body" => StreamSpec::Body { status: 200, body: get("body") },
            "events" => StreamSpec::Events { topics: text_list(s.field("topics")), named: matches!(s.field("named"), Some(Value::Bool(true))) },
            "socket" => StreamSpec::Socket {
                topics: text_list(s.field("topics")),
                on_open: s.field("onOpen").filter(|x| !matches!(x, Value::Unit)).cloned(),
                on_message: get("onMessage"),
                binary: matches!(s.field("binary"), Some(Value::Bool(true))),
            },
            _ => StreamSpec::Live(LiveSpec {
                title: s.field("title").and_then(|t| t.as_str()).unwrap_or_default().to_string(),
                init: get("init"),
                update: get("update"),
                view: get("view"),
                subs: s.field("subs").filter(|x| !matches!(x, Value::Unit)).cloned(),
            }),
        }
    });
    ResOut {
        status: v.field("status").and_then(|s| s.as_int()).unwrap_or(200) as u16,
        headers,
        body: v.field("body").and_then(|b| b.as_str()).unwrap_or_default().to_string(),
        bytes: match v.field(shadow_runtime::http::BODY_BYTES) {
            Some(Value::Bytes(b)) => Some(b.clone()),
            _ => None,
        },
        file: v.field("file").and_then(|f| f.as_str()).map(String::from),
        passthrough: v.field("passthrough").and_then(|f| f.as_str()).map(String::from),
        stream,
    }
}

/// What a handler's value means as a response: Text is 200 text, Unit 204, a
/// Response itself, Html a page, None 404, Some its value, anything else JSON
/// (`shadow_runtime::http::render_value`, which routes behind guards and layers use too).
pub fn render(v: &Value) -> Result<ResOut, Error> {
    render_value(v).map(|r| res_of(&r)).map_err(ctl)
}

/// A handler's value as an answer, by the rule its declared return type gives (`answers`).
/// A guard's `Err` answers by the same rule, inside the run (`shadow_runtime::router`).
pub fn render_as(v: &Value, rule: Answers) -> Result<ResOut, Error> {
    render_value_as(v, rule).map(|r| res_of(&r)).map_err(ctl)
}

pub struct Upload {
    pub field: String,
    pub filename: String,
    pub content_type: String,
    pub size: usize,
    pub sha256: String,
    pub bytes: Arc<Vec<u8>>,
}

impl Upload {
    /// The file in the request a handler gets, with its contents for `Request.fileBytes`.
    pub fn info(&self) -> Value {
        let mut f = Fields::new();
        f.insert("field".into(), Value::text(&self.field));
        f.insert("filename".into(), Value::text(&self.filename));
        f.insert("contentType".into(), Value::text(&self.content_type));
        f.insert("size".into(), Value::Int(self.size as i64));
        f.insert("sha256".into(), Value::text(&self.sha256));
        f.insert(FILE_BYTES.into(), Value::Bytes(self.bytes.clone()));
        Value::obj(f)
    }
}

pub struct Multipart {
    pub fields: Vec<(String, String)>,
    pub files: Vec<Upload>,
}

fn find(hay: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if from > hay.len() || needle.is_empty() {
        return None;
    }
    hay[from..].windows(needle.len()).position(|w| w == needle).map(|i| i + from)
}

struct Res {
    boundary: Regex,
    disp: Regex,
    name: Regex,
    filename: Regex,
    ctype: Regex,
}

fn res() -> &'static Res {
    static R: OnceLock<Res> = OnceLock::new();
    R.get_or_init(|| Res {
        boundary: Regex::new(r#"(?i)boundary=(?:"([^"]+)"|([^;]+))"#).unwrap(),
        disp: Regex::new(r"(?i)content-disposition:\s*form-data;([^\r\n]*)").unwrap(),
        name: Regex::new(r#"(?i)\bname="([^"]*)""#).unwrap(),
        filename: Regex::new(r#"(?i)\bfilename="([^"]*)""#).unwrap(),
        ctype: Regex::new(r"(?i)content-type:\s*([^\r\n]+)").unwrap(),
    })
}

/// The longest boundary accepted. RFC 2046 allows 70 characters; each search of the body costs
/// its length times the boundary's, so the header that names it cannot be any length.
const MAX_BOUNDARY: usize = 200;

/// A multipart/form-data body: text fields (first of a name wins, 64 KiB each) and files.
pub fn parse_multipart(body: &[u8], content_type: &str) -> Option<Multipart> {
    let r = res();
    let m = r.boundary.captures(content_type)?;
    let b = m.get(1).or(m.get(2))?.as_str().trim();
    if b.len() > MAX_BOUNDARY {
        return None;
    }
    let boundary = format!("--{b}").into_bytes();
    let mut delim = b"\r\n".to_vec();
    delim.extend_from_slice(&boundary);
    let mut out = Multipart { fields: vec![], files: vec![] };
    let mut at = find(body, &boundary, 0)?;
    for _ in 0..100 {
        at += boundary.len();
        let two = body.get(at..at + 2).unwrap_or_default();
        if two == b"--" {
            return Some(out);
        }
        if two == b"\r\n" {
            at += 2;
        }
        let head_end = find(body, b"\r\n\r\n", at)?;
        let head = String::from_utf8_lossy(&body[at..head_end]).to_string();
        let next = find(body, &delim, head_end + 4)?;
        let data = &body[head_end + 4..next];
        let disp = r.disp.captures(&head).and_then(|c| c.get(1)).map(|m| m.as_str().to_string()).unwrap_or_default();
        let name = r.name.captures(&disp).and_then(|c| c.get(1)).map(|m| m.as_str().to_string());
        let filename = r.filename.captures(&disp).and_then(|c| c.get(1)).map(|m| m.as_str().to_string());
        let ctype = r.ctype.captures(&head).and_then(|c| c.get(1)).map(|m| m.as_str().trim().to_string()).unwrap_or_else(|| "application/octet-stream".into());
        if let Some(name) = name {
            if let Some(filename) = filename {
                let clean = filename.replace(['\\', '/'], "_");
                out.files.push(Upload {
                    field: name,
                    filename: utf16_slice(&clean, 0, 255),
                    content_type: if ctype.contains(['\r', '\n']) { "application/octet-stream".into() } else { ctype },
                    size: data.len(),
                    sha256: hex::encode(Sha256::digest(data)),
                    bytes: Arc::new(data.to_vec()),
                });
            } else if !out.fields.iter().any(|(k, _)| *k == name) && data.len() <= 64 * 1024 {
                out.fields.push((name, String::from_utf8_lossy(data).to_string()));
            }
        }
        at = next + 2;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multipart_fields_and_files() {
        let body = b"--XyZ\r\nContent-Disposition: form-data; name=\"title\"\r\n\r\nhello\r\n--XyZ\r\nContent-Disposition: form-data; name=\"doc\"; filename=\"a/b.txt\"\r\nContent-Type: text/plain\r\n\r\nabc\r\n--XyZ--\r\n";
        let m = parse_multipart(body, "multipart/form-data; boundary=XyZ").unwrap();
        assert_eq!(m.fields, vec![("title".to_string(), "hello".to_string())]);
        assert_eq!(m.files.len(), 1);
        assert_eq!(m.files[0].field, "doc");
        assert_eq!(m.files[0].filename, "a_b.txt");
        assert_eq!(m.files[0].bytes.as_slice(), b"abc");
        assert_eq!(m.files[0].sha256, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(parse_multipart(b"junk", "multipart/form-data; boundary=XyZ").is_none());
        let long = |n: usize| {
            let b = "b".repeat(n);
            parse_multipart(format!("--{b}--\r\n").as_bytes(), &format!("multipart/form-data; boundary={b}")).is_some()
        };
        assert!(long(MAX_BOUNDARY) && !long(MAX_BOUNDARY + 1));
    }

    #[test]
    fn render_kinds() {
        assert_eq!(render(&Value::text("hi")).unwrap().status, 200);
        assert_eq!(render(&Value::Unit).unwrap().status, 204);
        assert_eq!(render(&Value::none()).unwrap().status, 404);
        let r = render(&Value::list(vec![Value::Int(1), Value::Bool(true)])).unwrap();
        assert_eq!(r.body, "[1,true]");
        assert_eq!(r.headers, vec![("content-type".to_string(), "application/json".to_string())]);
    }
}
