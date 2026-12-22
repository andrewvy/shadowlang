//! Reading a request's body as it arrives (effect `Receive`): `Request.readStream` folds over its
//! bytes, `Request.readForm` over the fields and files of a multipart form, and `Files.receive`
//! saves its files as they come, so a body can be larger than memory.
//!
//! A server doesn't read the body of a route that performs `Receive` before its code runs. The
//! request it gives the route is marked (`STREAMED`) and has no body of its own; the run holds
//! where the body comes from ([Incoming]). It can be read once. A request a program made itself,
//! or one passed to a function in a test, has its body with it, and is read the same way.

use crate::eval::{EffectHandler, Error, R, Runtime, Wait, fail};
use crate::http::{http_error, lookup};
use crate::memory;
use crate::multipart::{self, Event, Form};
use crate::value::{Fields, Value, show_value};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// The effect of the operations here. No environment grants it: every route may perform it, and
/// nothing else has a request to read.
pub const RECEIVE: &str = "Receive";
/// The field of a request whose body is still to come.
pub const STREAMED: &str = "streamed";
/// How many steps a run gets back for each byte it reads, so what it may compute grows with the
/// body and a long one doesn't run out of the steps of one request.
pub const STEPS_PER_BYTE: i64 = 20;
/// `Files.receive` saves a larger file in parts of this size, holding one at a time.
pub const FILE_PART: usize = 4 * 1024 * 1024;
/// The largest part of a body that is all there already.
const HELD_PART: usize = 64 * 1024;

/// What came next of a body.
pub enum Part {
    Bytes(Vec<u8>),
    End,
    /// No more of it can be read: the status and message to answer with.
    Refused(i64, String),
}

/// Where the body of the request being served comes from.
pub trait Incoming: Send + Sync {
    /// Start reading: false if that was done before. It may fail as an effect does.
    fn begin(&self) -> Result<bool, Error>;
    /// Wait for the next part.
    fn next(self: Arc<Self>) -> Result<Part, Error>;
}

/// A body that is there already. It comes in at least two parts (unless it is a single byte), so
/// a program that forgets what a part cuts in half fails in its tests.
pub struct Held {
    begun: AtomicBool,
    rest: Mutex<(Arc<Vec<u8>>, usize)>,
}

impl Held {
    pub fn new(body: Arc<Vec<u8>>) -> Held {
        Held { begun: AtomicBool::new(false), rest: Mutex::new((body, 0)) }
    }
}

impl Incoming for Held {
    fn begin(&self) -> Result<bool, Error> {
        Ok(!self.begun.swap(true, Ordering::Relaxed))
    }
    fn next(self: Arc<Self>) -> Result<Part, Error> {
        let mut rest = self.rest.lock().unwrap();
        let (body, at) = (rest.0.clone(), rest.1);
        if at == body.len() {
            return Ok(Part::End);
        }
        let end = (at + body.len().div_ceil(2).min(HELD_PART)).min(body.len());
        rest.1 = end;
        Ok(Part::Bytes(body[at..end].to_vec()))
    }
}

/// Does a signature with these effects say the route reads its own body?
pub fn receives(eff: &[String]) -> bool {
    eff.iter().any(|e| e == RECEIVE)
}

pub fn is_streamed(req: &Value) -> bool {
    matches!(req.field(STREAMED), Some(Value::Bool(true)))
}

/// The request a route that reads its own body gets: `req` without its body, marked.
pub fn to_stream(req: &Value, content_type: &str) -> Value {
    let mut f = match req {
        Value::Obj(f) => (**f).clone(),
        _ => Fields::new(),
    };
    for k in ["form", "files", crate::http::BODY_BYTES] {
        f.shift_remove(k);
    }
    f.insert("body".into(), Value::text(""));
    f.insert(STREAMED.into(), Value::Bool(true));
    let req = Value::obj(f);
    if content_type.is_empty() { req } else { crate::http::with_in(&req, "headers", "content-type", content_type) }
}

/// Fail if `op` needs the body of a request whose body is still to come.
pub(crate) fn whole_body(op: &str, req: &Value) -> R<()> {
    if is_streamed(req) {
        return fail(
            "runtime",
            format!(
                "{op} needs the whole body, but this route performs Receive, so its body is read as it arrives: use Request.readStream, Request.readForm or Files.receive, or take Receive out of the route to have the body read first"
            ),
        );
    }
    Ok(())
}

/// A request's body as it would come over the wire, with its content type: a form that was made
/// with `Request.withFile` is written out.
pub(crate) fn wire_body(req: &Value) -> (String, Arc<Vec<u8>>) {
    let files = req.field("files").and_then(|f| f.as_list()).unwrap_or_default();
    if files.is_empty() && !matches!(req.field("form"), Some(Value::Obj(_))) {
        let body = match crate::http::body_bytes(req) {
            Value::Bytes(b) => b,
            _ => Default::default(),
        };
        return (content_type(req), body);
    }
    let fields = crate::http::form_of(req);
    let text = |f: &Value, k: &str| f.field(k).and_then(|v| v.as_str()).unwrap_or_default().to_string();
    let files: Vec<_> = files
        .iter()
        .map(|f| {
            let bytes = match f.field(crate::http::FILE_BYTES) {
                Some(Value::Bytes(b)) => b.clone(),
                _ => Default::default(),
            };
            (text(f, "field"), text(f, "filename"), text(f, "contentType"), bytes)
        })
        .collect();
    let (ct, body) = multipart::write(
        fields.iter().map(|(k, v)| (k.as_str(), v.as_str())),
        files.iter().map(|(field, name, ct, b)| (field.as_str(), name.as_str(), ct.as_str(), b.as_slice())),
    );
    (ct, Arc::new(body))
}

fn content_type(req: &Value) -> String {
    lookup(req, "headers", "content-type").and_then(|v| v.as_str().map(String::from)).unwrap_or_default()
}

/// What a fold's `step` gave: whether to go on, and the state.
pub(crate) fn step_of(op: &str, v: Value) -> R<(bool, Value)> {
    match v {
        Value::Ctor(c) if &*c.c == "Continue" || &*c.c == "Stop" => Ok((&*c.c == "Continue", c.a.first().cloned().unwrap_or_default())),
        other => fail("runtime", format!("{op}: give back Continue(state) or Stop(state), not {}", show_value(&other))),
    }
}

/// A body being read. `next` gives its bytes, None at its end, or the `HttpError` to answer with.
struct Reader<'a> {
    rt: &'a Runtime,
    from: Arc<dyn Incoming>,
    content_type: String,
}

impl Reader<'_> {
    fn next(&self) -> R<Result<Option<Vec<u8>>, Value>> {
        self.rt.check_running()?;
        let t0 = Instant::now();
        let w = self.rt.set_wait(Wait::Read);
        let part = self.from.clone().next();
        self.rt.set_wait(w);
        // How long the client takes to send its body doesn't count towards the server's own limit
        // on a request (it does towards a Layer.timeout, which the program chose).
        self.rt.push_default_deadline(t0.elapsed());
        Ok(match part? {
            Part::Bytes(b) => {
                self.rt.refuel((b.len() as i64).saturating_mul(STEPS_PER_BYTE));
                self.rt.charge_steps((b.len() / 64 + 1) as i64)?;
                Ok(Some(b))
            }
            Part::End => Ok(None),
            Part::Refused(status, message) => Err(http_error(status, &message)),
        })
    }

    /// The form this body holds, or the error to answer with if it is none.
    fn form(&self) -> Result<Form, Value> {
        if !multipart::is_form(&self.content_type) {
            return Err(http_error(415, "send a form as multipart/form-data"));
        }
        Form::new(&self.content_type).ok_or_else(|| http_error(400, "the form's content type names no boundary"))
    }

    /// Read a form to its end, or until `each` says false for one of its fields or files.
    fn events(&self, mut each: impl FnMut(Event) -> R<Result<bool, Value>>) -> R<Result<(), Value>> {
        let mut form = match self.form() {
            Ok(f) => f,
            Err(e) => return Ok(Err(e)),
        };
        loop {
            let part = match self.next()? {
                Ok(p) => p,
                Err(e) => return Ok(Err(e)),
            };
            let Some(part) = part else {
                return Ok(if form.done() { Ok(()) } else { Err(http_error(400, "the form ends before its last boundary")) });
            };
            let mut events = vec![];
            let fed = form.feed(&part, &mut events);
            for e in events {
                match each(e)? {
                    Ok(true) => {}
                    Ok(false) => return Ok(Ok(())),
                    Err(e) => return Ok(Err(e)),
                }
            }
            if let Err(m) = fed {
                return Ok(Err(http_error(400, &m)));
            }
        }
    }
}

fn field_too_large(name: &str) -> Value {
    http_error(413, &format!("the field {name:?} is larger than {} bytes", multipart::MAX_FIELD))
}

/// A file being saved as it arrives. The handler keeps its parts under an id until the whole
/// file has a sha256 to keep it by, and lets go of them if that never comes.
struct Saving {
    handler: Arc<dyn EffectHandler>,
    info: Fields,
    /// What the handler calls the file's parts, once there is one.
    id: Option<Value>,
    parts: i64,
    buf: Vec<u8>,
    sha: Sha256,
    size: i64,
}

impl Saving {
    fn new(rt: &Runtime, field: &str, filename: &str, content_type: &str) -> Saving {
        let mut info = Fields::new();
        info.insert("field".into(), Value::text(field));
        info.insert("filename".into(), Value::text(filename));
        info.insert("contentType".into(), Value::text(content_type));
        Saving { handler: rt.handler().clone(), info, id: None, parts: 0, buf: vec![], sha: Sha256::new(), size: 0 }
    }

    fn write(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        self.sha.update(bytes);
        self.size += bytes.len() as i64;
        while !bytes.is_empty() {
            // Only once more comes is a full part one of several.
            if self.buf.len() == FILE_PART {
                self.part()?;
            }
            let n = bytes.len().min(FILE_PART - self.buf.len());
            self.buf.extend_from_slice(&bytes[..n]);
            bytes = &bytes[n..];
        }
        Ok(())
    }

    fn part(&mut self) -> Result<(), Error> {
        let id = match &self.id {
            Some(id) => id.clone(),
            None => {
                let id = self.handler.perform("Files.begin", &[])?;
                self.id.insert(id).clone()
            }
        };
        // Counted first: a part whose write fails may still be there.
        self.parts += 1;
        let n = Value::Int(self.parts - 1);
        self.store("Files.part", |bytes| vec![id, n, bytes])
    }

    /// Hand the bytes held so far to the handler, which keeps none of them. A store may copy them
    /// and free the copy on another thread, where it isn't given back to this run (memory.rs), so
    /// what the run may take is set to what it was, and the bytes on top.
    fn store(&mut self, op: &str, args: impl FnOnce(Value) -> Vec<Value>) -> Result<(), Error> {
        let bytes = std::mem::take(&mut self.buf);
        let left = memory::left() + bytes.capacity() as isize;
        let args = args(Value::Bytes(Arc::new(bytes)));
        let r = self.handler.perform(op, &args);
        drop(args);
        memory::replace(memory::left().max(left));
        r.map(|_| ())
    }

    /// Keep the file: an `Upload`, saved.
    fn keep(mut self) -> Result<Value, Error> {
        let sha = Value::text(hex::encode(std::mem::take(&mut self.sha).finalize()));
        if self.id.is_some() {
            self.part()?;
        }
        let (id, parts, size) = (self.id.clone(), Value::Int(self.parts), Value::Int(self.size));
        let sha2 = sha.clone();
        self.store("Files.keep", |bytes| vec![sha2, if id.is_none() { bytes } else { Value::Unit }, id.unwrap_or_default(), parts, size])?;
        self.id = None;
        let mut info = std::mem::take(&mut self.info);
        info.insert("size".into(), Value::Int(self.size));
        info.insert("sha256".into(), sha);
        Ok(Value::obj(info))
    }
}

impl Drop for Saving {
    fn drop(&mut self) {
        if let Some(id) = self.id.take() {
            let _ = self.handler.perform("Files.drop", &[id, Value::Int(self.parts)]);
        }
    }
}

impl Runtime {
    /// `Request.readStream`, `Request.readForm` and `Files.receive`.
    pub(crate) fn receive(&self, op: &str, args: Vec<Value>) -> R<Value> {
        self.check_running()?;
        self.allowed_here(op)?;
        if self.journal().is_some() {
            return fail("runtime", format!("{op} reads the request being answered, so it can't run in a workflow"));
        }
        self.require_granted(RECEIVE, op)?;
        if op == "Files.receive" {
            self.require_granted("Db", op)?;
        }
        let mut args = args.into_iter();
        let req = args.next().unwrap_or_default();
        let body = self.body_of(op, &req)?;
        self.record(op, vec![], Value::Unit);
        if op == "Files.receive" {
            return self.receive_files(&req, &body);
        }
        let (mut state, step) = (args.next().unwrap_or_default(), args.next().unwrap_or_default());
        let refused = |e: Value| Ok(Value::ctor("Err", vec![e]));
        if op == "Request.readForm" {
            let done = body.events(|e| {
                let part = match e {
                    Event::Field { name, value: None } => return Ok(Err(field_too_large(&name))),
                    Event::Field { name, value: Some(v) } => Value::ctor("FormField", vec![Value::text(name), Value::text(v)]),
                    Event::FileStart { field, filename, content_type } => {
                        Value::ctor("FileStart", vec![Value::text(field), Value::text(filename), Value::text(content_type)])
                    }
                    Event::File(b) => Value::ctor("FilePart", vec![Value::Bytes(Arc::new(b))]),
                    Event::FileEnd => Value::ctor("FileEnd", vec![]),
                };
                let more;
                (more, state) = step_of(op, self.apply(&step, vec![std::mem::take(&mut state), part])?)?;
                Ok(Ok(more))
            })?;
            return match done {
                Ok(()) => Ok(Value::ctor("Ok", vec![state])),
                Err(e) => refused(e),
            };
        }
        let mut more = true;
        while more {
            match body.next()? {
                Ok(Some(b)) => (more, state) = step_of(op, self.apply(&step, vec![state, Value::Bytes(Arc::new(b))])?)?,
                Ok(None) => break,
                Err(e) => return refused(e),
            }
        }
        Ok(Value::ctor("Ok", vec![state]))
    }

    /// The body of `req`, now being read.
    fn body_of(&self, op: &str, req: &Value) -> R<Reader<'_>> {
        let (content_type, from) = if is_streamed(req) {
            let Some(from) = self.incoming() else {
                return fail("runtime", format!("{op}: the request has been answered, so its body can't be read any more"));
            };
            (content_type(req), from)
        } else {
            let (ct, body) = wire_body(req);
            (ct, Arc::new(Held::new(body)) as Arc<dyn Incoming>)
        };
        if !from.begin()? {
            return fail("runtime", format!("{op}: the request's body was read already; it arrives once, so read it once and keep what you need"));
        }
        Ok(Reader { rt: self, from, content_type })
    }

    /// The request with its files saved: `Request.form`, `Request.files` and `Request.file` read
    /// it as they read any form.
    fn receive_files(&self, req: &Value, body: &Reader) -> R<Value> {
        let mut form = Fields::new();
        let mut files = vec![];
        let done = if multipart::is_form(&body.content_type) {
            let mut saving: Option<Saving> = None;
            body.events(|e| {
                match e {
                    Event::Field { name, value: None } => return Ok(Err(field_too_large(&name))),
                    // The first of a name wins, as in a form that is read whole.
                    Event::Field { name, value: Some(v) } => {
                        if !form.contains_key(name.as_str()) {
                            form.insert(name.as_str().into(), Value::text(v));
                        }
                    }
                    Event::FileStart { field, filename, content_type } => saving = Some(Saving::new(self, &field, &filename, &content_type)),
                    Event::File(b) => {
                        if let Some(s) = &mut saving {
                            self.storing(|| s.write(&b))?;
                        }
                    }
                    Event::FileEnd => {
                        if let Some(s) = saving.take() {
                            files.push(self.storing(|| s.keep())?);
                        }
                    }
                }
                Ok(Ok(true))
            })?
        } else {
            // Anything else is one file.
            let ct = if body.content_type.is_empty() { "application/octet-stream" } else { &body.content_type };
            let mut saving = Saving::new(self, "", "", ct);
            loop {
                match body.next()? {
                    Ok(Some(b)) => self.storing(|| saving.write(&b))?,
                    Ok(None) => {
                        files.push(self.storing(|| saving.keep())?);
                        break Ok(());
                    }
                    Err(e) => break Err(e),
                }
            }
        };
        if let Err(e) = done {
            return Ok(Value::ctor("Err", vec![e]));
        }
        let mut f = match req {
            Value::Obj(f) => (**f).clone(),
            _ => Fields::new(),
        };
        f.shift_remove(STREAMED);
        f.shift_remove(crate::http::BODY_BYTES);
        f.insert("body".into(), Value::text(""));
        f.insert("form".into(), Value::obj(form));
        f.insert("files".into(), Value::list(files));
        Ok(Value::ctor("Ok", vec![Value::obj(f)]))
    }

    /// Run a write to the store as any effect that changes something: it isn't cut off halfway.
    fn storing<T>(&self, f: impl FnOnce() -> Result<T, Error>) -> R<T> {
        let t0 = Instant::now();
        let w = self.set_wait(Wait::Write);
        let r = f();
        self.set_wait(w);
        // It grows with the body, as the wait for it does (see `Reader::next`).
        self.push_default_deadline(t0.elapsed());
        Ok(r?)
    }
}
