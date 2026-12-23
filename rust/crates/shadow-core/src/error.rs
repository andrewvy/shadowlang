//! Diagnostics.
//!
//! The JSON form (`to_json`) is stable field for field: agents and the editor
//! read it, and the corpus tests compare it.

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Applicability {
    /// Apply it without review.
    Machine,
    /// Probably right; look first.
    Maybe,
    /// Inserts typed holes that still need filling.
    Placeholder,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Edit {
    pub span: Span,
    pub text: String,
}

/// A `help:` line: what to do, and optionally the exact edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
        }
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

    /// The message with the position.
    pub fn message(&self) -> String {
        match self.pos {
            Some(p) => format!("{} (line {}, col {})", self.text, p.line, p.col),
            None => self.text.clone(),
        }
    }

    /// The message for a line that shows no code. See [`in_a_line`].
    pub fn in_a_line(&self) -> String {
        in_a_line(&self.text, self.label.as_deref(), self.pos)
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

/// What is wrong, for a line that shows no code: the message, which types those are that differ,
/// and the position.
pub fn in_a_line(text: &str, label: Option<&str>, pos: Option<Pos>) -> String {
    let types = label.filter(|_| text == "mismatched types").map(|l| format!(", {l}")).unwrap_or_default();
    let at = pos.map(|p| format!(" (line {}, col {})", p.line, p.col)).unwrap_or_default();
    format!("{text}{types}{at}")
}

impl fmt::Display for ShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for ShadowError {}
