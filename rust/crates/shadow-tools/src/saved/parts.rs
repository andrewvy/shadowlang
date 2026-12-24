//! What a file says for each of its definitions.

use super::File;
use crate::workbench::fingerprint;
use indexmap::IndexMap;
use serde_json::json;
use shadow_core::error::{Pos, Span};
use shadow_core::hash::sha256_hex;
use shadow_lang::lexer::{T, lex};
use shadow_lang::surface::{Decl, DocTarget, Import, ParsedFile, SourceDoc};
use std::collections::{HashMap, HashSet};
use std::ops::Range;

/// The words of a doc, and those of its members.
pub(super) type Docs = (String, IndexMap<String, String>);

/// A definition as it reads, whatever its formatting.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Said {
    pub(super) code: String,
    pub(super) docs: Docs,
}

/// A definition of a file, a `doc Name` page, or a whole guide.
pub(super) struct Part {
    pub(super) what: DocTarget,
    /// What the branch calls it: an impl may have no name of its own.
    pub(super) name: String,
    /// Where it stands, from the first line of its docs on.
    pub(super) place: Range<usize>,
    /// Where it begins below its docs.
    pub(super) start: usize,
    /// The file that it is: `asset logo = "logo.svg"`.
    pub(super) asset: Option<String>,
    pub(super) public: bool,
    pub(super) code: String,
    /// None: it says nothing of docs, so the branch's stay.
    pub(super) docs: Option<Docs>,
    pub(super) digest: String,
}

impl Part {
    /// What a note calls it.
    pub(super) fn key(&self) -> String {
        match &self.what {
            DocTarget::Def { name } | DocTarget::Member { name, .. } => name.clone(),
            DocTarget::Page { name } => format!("doc {name}"),
            DocTarget::Guide { name } => format!("guide {name}"),
        }
    }

    /// What the branch calls it.
    pub(super) fn called(&self) -> String {
        if self.is_code() { self.name.clone() } else { self.key() }
    }

    pub(super) fn is_code(&self) -> bool {
        matches!(self.what, DocTarget::Def { .. })
    }

    /// Whether its code has this name in it.
    pub(super) fn uses(&self, name: &str) -> bool {
        let words = |code: &str| code.split(' ').filter(|t| !t.starts_with("Eof:")).map(|t| format!("{t} ")).collect::<String>();
        format!(" {}", words(&self.code)).contains(&format!(" {}", words(&fingerprint(name))))
    }

    pub(super) fn says(&self, other: &Said) -> bool {
        self.code == other.code && self.docs.as_ref().is_none_or(|d| *d == other.docs)
    }
}

/// The byte that a line and column stand for. Columns count UTF-16 units, as in every position.
fn byte_of(text: &str, starts: &[usize], p: Pos) -> usize {
    let start = starts.get((p.line as usize).saturating_sub(1)).copied().unwrap_or(text.len());
    let mut units = (p.col as usize).saturating_sub(1);
    for (i, c) in text[start..].char_indices() {
        if units == 0 || c == '\n' {
            return start + i;
        }
        units = units.saturating_sub(c.len_utf16());
    }
    text.len()
}

/// The text with these places blank, and every line and column where it was.
pub(super) fn blank(text: &str, places: &[Range<usize>]) -> String {
    let mut out = String::with_capacity(text.len());
    for (i, c) in text.char_indices() {
        if c.is_whitespace() || !places.iter().any(|p| p.contains(&i)) {
            out.push(c);
        } else {
            out.extend(std::iter::repeat_n(' ', c.len_utf16()));
        }
    }
    out
}

fn digest(said: &[&str]) -> String {
    sha256_hex(&said.join("\u{0}"))[..32].to_string()
}

fn docs_of(written: &[&SourceDoc]) -> Option<Docs> {
    let mut docs = Docs::default();
    for d in written {
        let text = d.text.trim().to_string();
        match &d.target {
            DocTarget::Member { member, .. } if !text.is_empty() => _ = docs.1.insert(member.clone(), text),
            DocTarget::Member { .. } => {}
            _ => docs.0 = text,
        }
    }
    (!written.is_empty()).then_some(docs)
}

/// The definitions of a file, and its imports. None if it doesn't parse, or has one twice.
pub(super) fn parts_of(file: &File<'_>) -> Option<(Vec<Part>, Vec<Import>)> {
    if let Some(guide) = file.guide {
        let what = DocTarget::Guide { name: guide.into() };
        let text = file.text.trim().to_string();
        let part = Part {
            what,
            name: guide.into(),
            place: 0..file.text.trim_end().len(),
            start: 0,
            asset: None,
            public: false,
            code: String::new(),
            digest: digest(&[&text]),
            docs: Some((text, IndexMap::new())),
        };
        return Some((vec![part], vec![]));
    }
    let ParsedFile { decls, docs, imports, public, places, .. } = shadow_lang::parse_file(file.text).ok()?;
    let starts: Vec<usize> = std::iter::once(0).chain(file.text.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let byte = |p: Pos| byte_of(file.text, &starts, p);
    let assets: HashMap<&str, &str> =
        decls.iter().filter_map(|d| if let Decl::Type { name, asset: Some(p), .. } = d { Some((&**name, &**p)) } else { None }).collect();
    let mut parts = vec![];
    for (what, span) in places {
        let its = |d: &&SourceDoc| match (&d.target, &what) {
            (DocTarget::Def { name: a } | DocTarget::Member { name: a, .. }, DocTarget::Def { name: b }) => a == b,
            (a, b) => a == b,
        };
        let its: Vec<&SourceDoc> = docs.iter().filter(its).collect();
        let name = what.name().to_string();
        let start = byte(span.start);
        let place = its.iter().map(|d| byte(d.pos)).fold(start, usize::min)..byte(span.end.unwrap_or(span.start));
        let text = &file.text[start..place.end];
        let is_code = matches!(what, DocTarget::Def { .. });
        let code = if is_code { fingerprint(text) } else { String::new() };
        let docs = docs_of(&its);
        // What its short names stand for is said at the top of the file, and an asset beside it.
        let words: HashSet<String> = lex(text).unwrap_or_default().into_iter().filter(|t| t.t == T::Ident).map(|t| t.v).collect();
        let uses: Vec<String> = imports.iter().filter(|i| words.contains(&i.short)).map(|i| format!("{}={}", i.short, i.full)).collect();
        let path = assets.get(&*name).filter(|_| is_code);
        let bytes = path.and_then(|p| file.assets.iter().find(|(path, _)| path == p));
        let bytes = bytes.map(|(_, b)| shadow_core::asset::sha256_hex(b)).unwrap_or_default();
        let digest = digest(&[&code, &json!(docs).to_string(), &uses.join(" "), &bytes]);
        let public = is_code && public.contains(&name);
        parts.push(Part { what, name, place, start, asset: path.map(ToString::to_string), public, code, docs, digest });
    }
    let once: HashSet<String> = parts.iter().map(Part::key).collect();
    (once.len() == parts.len()).then_some((parts, imports))
}

/// Where the name of a definition stands in its file.
pub(super) fn name_span(text: &str, p: &Part) -> Span {
    let name = p.what.name();
    let from = text[p.start..p.place.end].find(name).map(|i| p.start + i);
    let at = from.unwrap_or(p.start);
    let line = text[..at].rfind('\n').map_or(0, |i| i + 1);
    let units = |s: &str| s.encode_utf16().count() as u32;
    let start = Pos::new(text[..line].matches('\n').count() as u32 + 1, units(&text[line..at]) + 1);
    match from {
        Some(_) => Span::new(start, Pos::new(start.line, start.col + units(name))),
        None => Span::start(start),
    }
}
