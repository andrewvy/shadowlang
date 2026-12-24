//! Reading a `multipart/form-data` body as it arrives (RFC 7578): feed it the body's parts, however
//! they are cut, and it gives back the form's fields and files in order. It holds no more than one
//! field, or the few bytes of a file that may be the start of the next boundary.

use crate::http::not_text;
use crate::value::utf16_slice;
use memchr::memmem;

/// The longest boundary accepted. RFC 2046 allows 70 characters; each search of the body costs
/// its length times the boundary's, so the header that names it cannot be any length.
pub const MAX_BOUNDARY: usize = 200;
/// The most text that the fields of a form have together when it is read as it arrives. That is as much as a form that is
/// read whole takes by default, and the files don't count here.
pub const MAX_TEXT: usize = 10 * 1024 * 1024;
/// The most fields and files a form may have.
pub const MAX_PARTS: usize = 1000;
/// The longest headers of one field or file.
const MAX_HEAD: usize = 16 * 1024;
const NO_TYPE: &str = "application/octet-stream";
/// How much of a field's name an error shows.
const MAX_NAME_SHOWN: usize = 80;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A text field, whole; None if the form has more text than it may.
    Field {
        name: String,
        value: Option<String>,
    },
    FileStart {
        field: String,
        filename: String,
        content_type: String,
    },
    /// The next bytes of the file that started last (never none).
    File(Vec<u8>),
    FileEnd,
}

enum State {
    /// Looking for the next boundary, in a preamble or in the contents of a part.
    Until(Inside),
    /// Just past a boundary.
    After,
    /// In a part's headers.
    Head,
    /// Past the last boundary: the rest means nothing.
    Done,
}

enum Inside {
    /// Before the first part, or in a part without a name.
    Nothing,
    Field {
        name: String,
        value: Vec<u8>,
    },
    File,
}

pub struct Form {
    /// What ends a part: a line end, two dashes and the boundary.
    delim: Vec<u8>,
    buf: Vec<u8>,
    state: State,
    parts: usize,
    /// How many more bytes of text its fields may have.
    room: usize,
}

/// Whether a request with this content type holds a form this module reads.
pub fn is_form(content_type: &str) -> bool {
    content_type.trim_start().get(..19).is_some_and(|t| t.eq_ignore_ascii_case("multipart/form-data"))
}

/// The value of a parameter in a header, such as `name` in `form-data; name="doc"`. Quotes
/// are optional.
fn param(header: &str, name: &str) -> Option<String> {
    let mut rest = header;
    loop {
        rest = &rest[rest.find(';')? + 1..];
        let (k, v) = rest.split_once('=')?;
        // A parameter without a value comes before this one: go on from it.
        if let Some(i) = k.rfind(';') {
            rest = &rest[i..];
            continue;
        }
        let v = v.trim_start();
        let (value, after) = match v.strip_prefix('"') {
            Some(q) => q.split_once('"')?,
            None => v.find(';').map_or((v.trim_end(), ""), |i| (v[..i].trim_end(), &v[i..])),
        };
        if k.trim().eq_ignore_ascii_case(name) {
            return Some(value.to_string());
        }
        rest = after;
    }
}

impl Form {
    /// A reader for a body of this content type, with up to `most` bytes of text in its fields. Err if it names no boundary
    /// that can be used.
    pub fn new(content_type: &str, most: usize) -> Result<Form, String> {
        let b = param(content_type, "boundary").map(|b| b.trim().to_string()).filter(|b| !b.is_empty() && b.len() <= MAX_BOUNDARY);
        let b = b.ok_or("the form's content type names no boundary")?;
        // The first boundary has no line end before it, so the reader starts as if one had come.
        Ok(Form { delim: format!("\r\n--{b}").into_bytes(), buf: b"\r\n".to_vec(), state: State::Until(Inside::Nothing), parts: 0, room: most })
    }

    fn done(&self) -> bool {
        matches!(self.state, State::Done)
    }

    /// There is no more of the body. Err if the form isn't complete.
    pub fn end(&self) -> Result<(), String> {
        if self.done() { Ok(()) } else { Err("the form ends before its last boundary".into()) }
    }

    /// Read the next bytes of the body, adding what they complete to `out`. Err says what is
    /// wrong with the form.
    pub fn feed(&mut self, part: &[u8], out: &mut Vec<Event>) -> Result<(), String> {
        if self.done() {
            return Ok(());
        }
        let mut buf = std::mem::take(&mut self.buf);
        buf.extend_from_slice(part);
        let mut at = 0;
        while let Some(next) = self.step(&buf[at..], out)? {
            at += next;
        }
        if !self.done() {
            buf.drain(..at);
            self.buf = buf;
        }
        Ok(())
    }

    /// Take one step on `b`: how many bytes it used, or None when it needs more of them.
    fn step(&mut self, b: &[u8], out: &mut Vec<Event>) -> Result<Option<usize>, String> {
        match &mut self.state {
            State::Done => Ok(None),
            State::Until(inside) => {
                let found = memmem::find(b, &self.delim);
                // What can't be the start of a boundary is the part's.
                let sure = found.unwrap_or_else(|| b.len().saturating_sub(self.delim.len() - 1));
                match inside {
                    Inside::Nothing => {}
                    Inside::Field { value, .. } => {
                        let room = self.room.saturating_add(1).saturating_sub(value.len());
                        value.extend_from_slice(&b[..sure.min(room)]);
                    }
                    Inside::File if sure > 0 => out.push(Event::File(b[..sure].to_vec())),
                    Inside::File => {}
                }
                if found.is_none() {
                    return Ok((sure > 0).then_some(sure));
                }
                match std::mem::replace(&mut self.state, State::After) {
                    State::Until(Inside::Field { name, value }) => {
                        let left = self.room.checked_sub(value.len());
                        self.room = left.unwrap_or_default();
                        let value = match left {
                            Some(_) => Some(String::from_utf8(value).map_err(|_| not_text(&format!("form: {}", utf16_slice(&name, 0, MAX_NAME_SHOWN))))?),
                            None => None,
                        };
                        out.push(Event::Field { name, value });
                    }
                    State::Until(Inside::File) => out.push(Event::FileEnd),
                    _ => {}
                }
                Ok(Some(sure + self.delim.len()))
            }
            State::After => {
                // The boundary's line may end in spaces.
                let pad = b.iter().take_while(|c| matches!(c, b' ' | b'\t')).count();
                if pad > MAX_HEAD {
                    return Err("malformed multipart form".into());
                }
                let Some(two) = b.get(pad..pad + 2) else { return Ok(None) };
                match two {
                    b"--" => self.state = State::Done,
                    // The line end stays, so headers that are empty end like any others.
                    b"\r\n" => {
                        self.parts += 1;
                        if self.parts > MAX_PARTS {
                            return Err(format!("the form has more than {MAX_PARTS} fields and files"));
                        }
                        self.state = State::Head;
                        return Ok(Some(pad));
                    }
                    _ => return Err("malformed multipart form".into()),
                }
                Ok(Some(pad + 2))
            }
            State::Head => {
                let Some(end) = memmem::find(b, b"\r\n\r\n") else {
                    return if b.len() > MAX_HEAD { Err("malformed multipart form".into()) } else { Ok(None) };
                };
                let head = String::from_utf8_lossy(&b[..end]);
                let line = |name: &str| {
                    head.split("\r\n").filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim().to_string())
                };
                let disposition = line("content-disposition").filter(|d| d.get(..9).is_some_and(|t| t.eq_ignore_ascii_case("form-data"))).unwrap_or_default();
                let inside = match (param(&disposition, "name"), param(&disposition, "filename")) {
                    (Some(field), Some(filename)) => {
                        let filename = utf16_slice(&filename.replace(['\\', '/'], "_"), 0, 255);
                        let content_type = line("content-type").filter(|t| !t.is_empty() && !t.contains(['\r', '\n'])).unwrap_or_else(|| NO_TYPE.into());
                        out.push(Event::FileStart { field, filename, content_type });
                        Inside::File
                    }
                    (Some(name), None) => Inside::Field { name, value: vec![] },
                    _ => Inside::Nothing,
                };
                self.state = State::Until(inside);
                Ok(Some(end + 4))
            }
        }
    }
}

/// The body of a form with these fields and files (field, file name, content type, contents),
/// and its content type.
pub fn write<'a>(
    fields: impl IntoIterator<Item = (&'a str, &'a [u8])>,
    files: impl IntoIterator<Item = (&'a str, &'a str, &'a str, &'a [u8])>,
) -> (String, Vec<u8>) {
    let (fields, files): (Vec<_>, Vec<_>) = (fields.into_iter().collect(), files.into_iter().collect());
    // A boundary that is in none of the contents.
    let taken = |b: &str| fields.iter().map(|f| f.1).chain(files.iter().map(|f| f.3)).any(|held| memmem::find(held, b.as_bytes()).is_some());
    let mut boundary = "shadow-form".to_string();
    while taken(&boundary) {
        boundary.push_str(&boundary.len().to_string());
    }
    let clean = |t: &str| t.replace('"', "%22").replace('\r', "%0D").replace('\n', "%0A");
    let mut out = Vec::new();
    for (name, value) in fields {
        out.extend_from_slice(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"\r\n\r\n", clean(name)).as_bytes());
        out.extend_from_slice(value);
        out.extend_from_slice(b"\r\n");
    }
    for (field, filename, content_type, bytes) in files {
        let head = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"{}\"; filename=\"{}\"\r\nContent-Type: {}\r\n\r\n",
            clean(field),
            clean(filename),
            clean(content_type)
        );
        out.extend_from_slice(head.as_bytes());
        out.extend_from_slice(bytes);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
    (format!("multipart/form-data; boundary={boundary}"), out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a form gives, fed in parts of `size` bytes, a file's bytes joined.
    fn read(content_type: &str, body: &[u8], size: usize) -> Result<Vec<Event>, String> {
        let mut form = Form::new(content_type, 10)?;
        let mut got = vec![];
        for part in body.chunks(size) {
            form.feed(part, &mut got)?;
        }
        form.end()?;
        let mut out: Vec<Event> = vec![];
        for e in got {
            match (out.last_mut(), e) {
                (Some(Event::File(all)), Event::File(more)) => all.extend(more),
                (_, e) => out.push(e),
            }
        }
        Ok(out)
    }

    #[test]
    fn a_form_reads_the_same_however_it_is_cut() {
        // Contents that look like the start of a boundary, and a file with nothing in it.
        let tricky = b"a\r\n--shadow-for\r\n\r\n--\r\n".to_vec();
        let (ct, body) = write([("title", "h\r\n\u{e9}".as_bytes())], [("doc", "a/b;\"c.txt", "text/plain", &tricky[..]), ("none", "e", "x/y", &b""[..])]);
        let file = |field: &str, filename: &str, content_type: &str| Event::FileStart {
            field: field.into(),
            filename: filename.into(),
            content_type: content_type.into(),
        };
        let want = vec![
            Event::Field { name: "title".into(), value: Some("h\r\n\u{e9}".into()) },
            file("doc", "a_b;%22c.txt", "text/plain"),
            Event::File(tricky),
            Event::FileEnd,
            file("none", "e", "x/y"),
            Event::FileEnd,
        ];
        for size in 1..=body.len() {
            assert_eq!(read(&ct, &body, size).unwrap(), want, "in parts of {size}");
        }
    }

    #[test]
    fn a_form_that_ends_early_or_breaks_the_rules_is_no_form() {
        let ct = "multipart/form-data; boundary=\"b\"";
        let body = b"pre\r\n--b\r\nContent-Disposition: form-data; name=x\r\n\r\n1\r\n--b--\r\nafter";
        assert_eq!(read(ct, body, 5).unwrap(), vec![Event::Field { name: "x".into(), value: Some("1".into()) }]);
        assert_eq!(read(ct, &body[..body.len() - 9], 5), Err("the form ends before its last boundary".into()));
        assert!(read(ct, b"--b?", 1).is_err() && read(ct, &[b"--b\r\n".as_slice(), &[b'x'; MAX_HEAD + 8]].concat(), 999).is_err());
        let long = format!("multipart/form-data; boundary={}", "b".repeat(MAX_BOUNDARY + 1));
        assert!(Form::new("multipart/form-data", 10).is_err() && Form::new(&long, 10).is_err());
        let part = b"--b\r\nContent-Disposition: form-data; name=\"x\"\r\n\r\n\r\n";
        assert!(read(ct, &[part.repeat(MAX_PARTS).as_slice(), b"--b--"].concat(), 999).is_ok());
        assert!(read(ct, &[part.repeat(MAX_PARTS + 1).as_slice(), b"--b--"].concat(), 999).is_err());
    }

    #[test]
    fn a_field_that_is_no_text_is_named_and_a_file_may_hold_anything() {
        let bytes = &b"caf\xe9"[..];
        let name = "n".repeat(200);
        for size in [1, 7, 999] {
            let read = |(ct, body): (String, Vec<u8>)| read(&ct, &body, size);
            assert_eq!(read(write([("a", &b"b"[..]), ("title", bytes)], [])), Err("form: title is not UTF-8 text".into()));
            assert_eq!(read(write([(&name[..], bytes)], [])), Err(format!("form: {} is not UTF-8 text", &name[..80])));
            assert_eq!(read(write([], [("doc", "a", "b/c", bytes)])).unwrap()[1], Event::File(bytes.into()));
        }
    }

    #[test]
    fn the_fields_of_a_form_have_so_much_text_together() {
        let text = |t: &str| Event::Field { name: "x".into(), value: Some(t.into()) };
        let none = || Event::Field { name: "x".into(), value: None };
        let field = |t: &str| format!("--b\r\nContent-Disposition: form-data; name=x\r\n\r\n{t}\r\n");
        let fields = |ts: &[&str]| format!("{}--b--", ts.iter().map(|t| field(t)).collect::<String>());
        for size in [1, 7, 999] {
            let got = |ts: &[&str]| read("multipart/form-data; boundary=b", fields(ts).as_bytes(), size).unwrap();
            assert_eq!(got(&["1234567890"]), [text("1234567890")]);
            assert_eq!(got(&["12345678901"]), [none()]);
            assert_eq!(got(&["123456", "7890", ""]), [text("123456"), text("7890"), text("")]);
            assert_eq!(got(&["123456", "78901", "", "2"]), [text("123456"), none(), text(""), none()]);
        }
    }
}
