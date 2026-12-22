//! Server-sent events (`text/event-stream`): reading them from a streamed answer
//! (`EventDecoder`) and writing them into one (`Stream.event`).
//!
//! The decoder follows the HTML standard's parsing rules: lines end in CRLF, LF or CR; a blank
//! line ends an event; `data:` lines join with newlines; `id:` sets the last event id, which
//! stays for later events; comments (`:`) and `retry:` are skipped. An event with no data is
//! not given back. It is a value: feeding it gives back the next decoder.

use crate::eval::{R, fail};
use crate::value::{Fields, Value};
use std::sync::Arc;

/// The longest line a decoder keeps while it waits for the line's end.
pub const MAX_LINE: usize = 1024 * 1024;

#[derive(Default, Debug, Clone, PartialEq)]
pub struct Decoder {
    /// Bytes after the last line end.
    pending: Vec<u8>,
    /// The last line ended in CR: a LF that starts the next part belongs to it.
    after_cr: bool,
    /// Past the start of the stream (where a byte order mark is dropped).
    started: bool,
    event: String,
    data: String,
    has_data: bool,
    last_id: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub event: String,
    pub data: String,
    pub id: String,
}

impl Event {
    pub fn to_value(&self) -> Value {
        let mut f = Fields::new();
        // By name, the order a record made by the program has: equal values are the same JSON.
        f.insert("data".into(), Value::text(&self.data));
        f.insert("event".into(), Value::text(&self.event));
        f.insert("id".into(), Value::text(&self.id));
        Value::rec(f)
    }
}

const TAG: &str = "eventDecoder";

impl Decoder {
    pub fn to_value(&self) -> Value {
        let mut f = Fields::new();
        f.insert("$".into(), Value::text(TAG));
        f.insert("pending".into(), Value::Bytes(Arc::new(self.pending.clone())));
        f.insert("afterCr".into(), Value::Bool(self.after_cr));
        f.insert("started".into(), Value::Bool(self.started));
        f.insert("event".into(), Value::text(&self.event));
        f.insert("data".into(), Value::text(&self.data));
        f.insert("hasData".into(), Value::Bool(self.has_data));
        f.insert("lastId".into(), Value::text(&self.last_id));
        Value::obj(f)
    }

    pub fn from_value(v: &Value) -> R<Decoder> {
        if v.field("$").and_then(|t| t.as_str()) != Some(TAG) {
            return fail("runtime", "EventDecoder.feed takes a decoder from EventDecoder.new or an earlier feed");
        }
        let text = |k: &str| v.field(k).and_then(|t| t.as_str()).unwrap_or_default().to_string();
        let flag = |k: &str| matches!(v.field(k), Some(Value::Bool(true)));
        let pending = match v.field("pending") {
            Some(Value::Bytes(b)) => b.to_vec(),
            _ => Vec::new(),
        };
        Ok(Decoder {
            pending,
            after_cr: flag("afterCr"),
            started: flag("started"),
            event: text("event"),
            data: text("data"),
            has_data: flag("hasData"),
            last_id: text("lastId"),
        })
    }

    /// Feed the next part of the stream: the events it completes, in order.
    pub fn feed(&mut self, part: &[u8]) -> R<Vec<Event>> {
        let mut out = Vec::new();
        let mut buf = std::mem::take(&mut self.pending);
        let mut rest = part;
        if self.after_cr && rest.first() == Some(&b'\n') {
            rest = &rest[1..];
        }
        self.after_cr = false;
        buf.extend_from_slice(rest);
        if !self.started {
            // Wait for three bytes before deciding whether the stream starts with a BOM.
            if buf.len() < 3 && b"\xEF\xBB\xBF".starts_with(&buf) {
                self.pending = buf;
                return Ok(out);
            }
            if buf.starts_with(b"\xEF\xBB\xBF") {
                buf.drain(..3);
            }
            self.started = true;
        }
        let mut start = 0;
        let mut i = 0;
        while i < buf.len() {
            match buf[i] {
                b'\n' | b'\r' => {
                    let line = String::from_utf8_lossy(&buf[start..i]).into_owned();
                    if buf[i] == b'\r' {
                        if i + 1 < buf.len() {
                            if buf[i + 1] == b'\n' {
                                i += 1;
                            }
                        } else {
                            self.after_cr = true;
                        }
                    }
                    self.line(&line, &mut out);
                    i += 1;
                    start = i;
                }
                _ => i += 1,
            }
        }
        if buf.len() - start > MAX_LINE {
            return fail("runtime", format!("EventDecoder.feed: a line longer than {MAX_LINE} bytes"));
        }
        self.pending = buf[start..].to_vec();
        Ok(out)
    }

    fn line(&mut self, line: &str, out: &mut Vec<Event>) {
        if line.is_empty() {
            if self.has_data {
                let data = self.data.strip_suffix('\n').unwrap_or(&self.data).to_string();
                out.push(Event { event: std::mem::take(&mut self.event), data, id: self.last_id.clone() });
            }
            self.event.clear();
            self.data.clear();
            self.has_data = false;
            return;
        }
        if line.starts_with(':') {
            return;
        }
        let (field, value) = match line.split_once(':') {
            Some((f, v)) => (f, v.strip_prefix(' ').unwrap_or(v)),
            None => (line, ""),
        };
        match field {
            "event" => self.event = value.to_string(),
            "data" => {
                self.data.push_str(value);
                self.data.push('\n');
                self.has_data = true;
            }
            "id" if !value.contains('\0') => self.last_id = value.to_string(),
            _ => {}
        }
    }
}

/// One event as `Stream.event` writes it: an `event:` line when it has a name, then each line of
/// the data as a `data:` line, then a blank line.
pub fn frame(name: &str, data: &str) -> R<String> {
    if name.contains(['\n', '\r']) {
        return fail("runtime", "Stream.event: an event name is one line");
    }
    let mut s = String::new();
    if !name.is_empty() {
        s.push_str("event: ");
        s.push_str(name);
        s.push('\n');
    }
    for l in data.split('\n') {
        s.push_str("data: ");
        s.push_str(l.strip_suffix('\r').unwrap_or(l));
        s.push('\n');
    }
    s.push('\n');
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(parts: &[&[u8]]) -> Vec<(String, String, String)> {
        let mut d = Decoder::default();
        let mut out = Vec::new();
        for p in parts {
            // Through a value each time, as a program holds it.
            d = Decoder::from_value(&d.to_value()).ok().unwrap();
            out.extend(d.feed(p).ok().unwrap().into_iter().map(|e| (e.event, e.data, e.id)));
        }
        out
    }

    #[test]
    fn events_split_anywhere_come_out_whole() {
        let s = b"\xEF\xBB\xBFdata: one\n\nevent: x\ndata: two\ndata:three\nid: 7\n\n: comment\nretry: 5\n\ndata: four\r\n\r\ndata\n\n";
        let want = vec![
            (String::new(), "one".to_string(), String::new()),
            ("x".to_string(), "two\nthree".to_string(), "7".to_string()),
            (String::new(), "four".to_string(), "7".to_string()),
            (String::new(), String::new(), "7".to_string()),
        ];
        assert_eq!(all(&[s]), want);
        // Every split point, including inside the BOM and between CR and LF.
        for i in 0..s.len() {
            assert_eq!(all(&[&s[..i], &s[i..]]), want, "split at {i}");
        }
        let bytes: Vec<&[u8]> = s.iter().map(std::slice::from_ref).collect();
        assert_eq!(all(&bytes), want);
    }

    #[test]
    fn frames_read_back() {
        let f = frame("done", "a\nb").ok().unwrap() + &frame("", "c").ok().unwrap();
        assert_eq!(f, "event: done\ndata: a\ndata: b\n\ndata: c\n\n");
        assert_eq!(all(&[f.as_bytes()]), vec![("done".into(), "a\nb".into(), String::new()), (String::new(), "c".into(), String::new())]);
        assert!(frame("a\nb", "x").is_err());
    }
}
