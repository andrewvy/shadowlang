//! Diagnostics.
//!
//! The JSON form (`to_json`) is stable field for field: agents and the editor
//! read it, and the corpus tests compare it.

use crate::trace::Trace;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

impl Pos {
    pub const fn new(line: u32, col: u32) -> Pos {
        Pos { line, col }
    }
    /// Where `text` ends that starts here.
    pub fn after(self, text: &str) -> Pos {
        let units = |s: &str| s.encode_utf16().count() as u32;
        match text.rsplit_once('\n') {
            None => Pos { col: self.col + units(text), ..self },
            Some((before, last)) => Pos { line: self.line + 1 + before.matches('\n').count() as u32, col: 1 + units(last) },
        }
    }
}

/// A source range: `start` is inclusive, `end` (when known) is exclusive. Columns are 1-based
/// and count UTF-16 code units, as editors and the LSP do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct Span {
    pub start: Pos,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<Pos>,
}

impl Span {
    pub fn new(start: Pos, end: Pos) -> Span {
        Span { start, end: Some(end) }
    }
    /// A position with no known end.
    pub fn start(p: Pos) -> Span {
        Span { start: p, end: None }
    }
    /// A zero-width span, for insertions.
    pub fn at(p: Pos) -> Span {
        Span { start: p, end: Some(p) }
    }
}

/// How safe a suggested fix is, after rustc's Applicability.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Applicability {
    /// Apply it without review.
    Machine,
    /// Probably right; look first.
    Maybe,
    /// Inserts typed holes that still need filling.
    Placeholder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub span: Span,
    pub text: String,
}

/// A `help:` line: what to do, and optionally the exact edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Help {
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edits: Option<Vec<Edit>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applicability: Option<Applicability>,
}

impl Help {
    pub fn msg(message: impl Into<String>) -> Help {
        Help { message: message.into(), edits: None, applicability: None }
    }
    pub fn fix(message: impl Into<String>, edits: Vec<Edit>, a: Applicability) -> Help {
        Help { message: message.into(), edits: Some(edits), applicability: Some(a) }
    }
}

/// A secondary label: another place in the source that explains the error.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Label {
    pub span: Span,
    pub message: String,
}

/// The optional parts of a diagnostic.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DiagParts {
    pub id: Option<String>,
    pub span: Option<Span>,
    pub label: Option<String>,
    pub labels: Option<Vec<Label>>,
    pub notes: Option<Vec<String>>,
    pub help: Option<Vec<Help>>,
}

impl DiagParts {
    pub fn id(mut self, id: &str) -> Self {
        self.id = Some(id.to_string());
        self
    }
    pub fn span(mut self, s: Span) -> Self {
        self.span = Some(s);
        self
    }
    pub fn label(mut self, l: impl Into<String>) -> Self {
        self.label = Some(l.into());
        self
    }
    pub fn labels(mut self, l: Vec<Label>) -> Self {
        self.labels = Some(l);
        self
    }
    pub fn notes(mut self, n: Vec<String>) -> Self {
        self.notes = Some(n);
        self
    }
    pub fn note(self, n: impl Into<String>) -> Self {
        self.notes(vec![n.into()])
    }
    pub fn help(mut self, h: Vec<Help>) -> Self {
        self.help = Some(h);
        self
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ShadowError {
    /// The kind: "parse", "check", "missing", "integrity", ...
    pub code: String,
    /// The message without the position suffix.
    pub text: String,
    pub pos: Option<Pos>,
    pub detail: Map<String, Value>,
    /// Stable error code, such as S0302.
    pub id: Option<String>,
    pub span: Option<Span>,
    pub label: Option<String>,
    pub labels: Vec<Label>,
    pub notes: Vec<String>,
    pub help: Vec<Help>,
    /// Set by the caller that knows the source text, for rendering snippets.
    pub source: Option<String>,
    pub file: Option<String>,
    /// The texts of the files that the errors in `detail` name, by those names.
    pub files: Vec<(String, String)>,
    /// Where a run failed, if it was one.
    pub trace: Option<Box<Trace>>,
}

impl ShadowError {
    pub fn new(code: &str, message: impl Into<String>, pos: Option<Pos>, detail: Map<String, Value>, parts: DiagParts) -> ShadowError {
        let at = pos.or(parts.span.map(|s| s.start));
        ShadowError {
            code: code.to_string(),
            text: message.into(),
            pos: at,
            detail,
            id: parts.id,
            span: parts.span.or(pos.map(|p| Span { start: p, end: None })),
            label: parts.label,
            labels: parts.labels.unwrap_or_default(),
            notes: parts.notes.unwrap_or_default(),
            help: parts.help.unwrap_or_default(),
            source: None,
            file: None,
            files: vec![],
            trace: None,
        }
    }

    /// The places that the error came through, to add one.
    pub fn trace_mut(&mut self) -> &mut Trace {
        self.trace.get_or_insert_default()
    }

    pub fn simple(code: &str, message: impl Into<String>) -> ShadowError {
        ShadowError::new(code, message, None, Map::new(), DiagParts::default())
    }

    /// What a newer version of Shadowlang made, and this one can't read in full (S0612). `what`
    /// goes on with "this version": "definition #1a2b3c uses `Later.call`, which".
    pub fn newer(what: impl fmt::Display) -> ShadowError {
        let text = format!("{what} this version of Shadowlang ({}) doesn't know", env!("CARGO_PKG_VERSION"));
        let help = vec![Help::msg("a newer version made it: update `shadow`")];
        ShadowError::new("newer", text, None, Map::new(), DiagParts { help: Some(help), ..Default::default() })
    }

    /// Refuse a record in a newer form than `newest`, by the `v` it carries. So a part that readers
    /// may not leave out comes with a new `v`, and one that they may comes without.
    pub fn check_form(record: &Value, newest: u64, what: impl fmt::Display) -> Result<(), Box<ShadowError>> {
        match record.get("v").and_then(Value::as_u64) {
            Some(v) if v > newest => Err(Box::new(ShadowError::newer(format!("{what} is in a form that")))),
            _ => Ok(()),
        }
    }

    /// With each place in the source that it names moved. What `detail` has stays.
    pub fn moved(mut self: Box<Self>, to: impl Fn(Pos) -> Pos) -> Box<Self> {
        self.pos = self.pos.map(&to);
        let edits = self.help.iter_mut().flat_map(|h| h.edits.iter_mut().flatten()).map(|e| &mut e.span);
        for span in self.span.iter_mut().chain(self.labels.iter_mut().map(|l| &mut l.span)).chain(edits) {
            *span = Span { start: to(span.start), end: span.end.map(&to) };
        }
        self
    }

    /// The message with the position.
    pub fn message(&self) -> String {
        match self.pos {
            Some(p) => format!("{} (line {}, col {})", self.text, p.line, p.col),
            None => self.text.clone(),
        }
    }

    /// What is wrong, for a line that shows no code: the message, which types those are that
    /// differ, and the position, with the file that it is in where there are several.
    pub fn in_a_line(&self, file: Option<&str>) -> String {
        let types = self.label.as_ref().filter(|_| self.text == "mismatched types").map(|l| format!(", {l}")).unwrap_or_default();
        let file = file.map(|f| format!("{f}, ")).unwrap_or_default();
        let at = self.pos.map(|p| format!(" ({file}line {}, col {})", p.line, p.col)).unwrap_or_default();
        format!("{}{types}{at}", self.text)
    }

    /// The error that [`ShadowError::to_json`] wrote.
    pub fn from_json(e: &Value) -> ShadowError {
        fn read<T: serde::de::DeserializeOwned + Default>(v: Option<Value>) -> T {
            v.and_then(|v| serde_json::from_value(v).ok()).unwrap_or_default()
        }
        let mut rest = e.as_object().cloned().unwrap_or_default();
        let mut take = |key: &str| rest.shift_remove(key);
        let (code, text, pos): (String, String, _) = (read(take("code")), read(take("message")), read(take("pos")));
        let (id, span, label) = (read(take("id")), read(take("span")), read(take("label")));
        let (labels, notes, help) = (read(take("labels")), read(take("notes")), read(take("help")));
        let parts = DiagParts { id, span, label, labels, notes, help };
        ShadowError::new(&code, text, pos, rest, parts)
    }

    /// `ShadowError.toJSON()`.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        out.insert("code".into(), Value::String(self.code.clone()));
        out.insert("message".into(), Value::String(self.text.clone()));
        if let Some(p) = self.pos {
            out.insert("pos".into(), serde_json::to_value(p).unwrap());
        }
        for (k, v) in &self.detail {
            out.insert(k.clone(), v.clone());
        }
        if let Some(id) = &self.id {
            out.insert("id".into(), Value::String(id.clone()));
        }
        if let Some(s) = &self.span {
            out.insert("span".into(), serde_json::to_value(s).unwrap());
        }
        if let Some(l) = &self.label {
            out.insert("label".into(), Value::String(l.clone()));
        }
        if !self.labels.is_empty() {
            out.insert("labels".into(), serde_json::to_value(&self.labels).unwrap());
        }
        if !self.notes.is_empty() {
            out.insert("notes".into(), serde_json::to_value(&self.notes).unwrap());
        }
        if !self.help.is_empty() {
            out.insert("help".into(), serde_json::to_value(&self.help).unwrap());
        }
        Value::Object(out)
    }
}

impl fmt::Display for ShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ShadowError {}
