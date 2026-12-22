//! What a handler's value means on the wire: rendering responses and parsing multipart bodies.

use sha2::{Digest, Sha256};
use shadow_runtime::eval::{Ctl, Error, rt_error};
use shadow_runtime::http::{Answers, FILE_BYTES, render_value, render_value_as};
use shadow_runtime::multipart::{Event, Form};
use shadow_runtime::value::{Fields, Value};
use std::sync::Arc;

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

/// A multipart/form-data body: text fields (first of a name wins, 64 KiB each) and files.
pub fn parse_multipart(body: &[u8], content_type: &str) -> Option<Multipart> {
    let mut form = Form::new(content_type)?;
    let mut events = vec![];
    form.feed(body, &mut events).ok()?;
    if !form.done() {
        return None;
    }
    let mut out = Multipart { fields: vec![], files: vec![] };
    let mut bytes = vec![];
    for e in events {
        match e {
            Event::Field { name, value: Some(value) } if !out.fields.iter().any(|(k, _)| *k == name) => out.fields.push((name, value)),
            Event::Field { .. } => {}
            Event::FileStart { field, filename, content_type } => {
                out.files.push(Upload { field, filename, content_type, size: 0, sha256: String::new(), bytes: Default::default() });
            }
            Event::File(more) if bytes.is_empty() => bytes = more,
            Event::File(more) => bytes.extend(more),
            Event::FileEnd => {
                let f = out.files.last_mut()?;
                f.size = bytes.len();
                f.sha256 = hex::encode(Sha256::digest(&bytes));
                f.bytes = Arc::new(std::mem::take(&mut bytes));
            }
        }
    }
    Some(out)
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
        assert!(long(200) && !long(201));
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
