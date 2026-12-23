//! Where files are in the text of an edit, and which of them an error is in.

use regex::{Captures, Regex};
use serde_json::{Value, json};
use shadow_core::error::{Label, Pos, ShadowError};
use std::sync::LazyLock;

/// A file in the text of an edit.
pub(super) struct Placed<'a> {
    /// What its reader calls it.
    pub(super) label: &'a str,
    pub(super) text: &'a str,
    /// What it defines.
    pub(super) names: &'a [String],
    /// The lines above it.
    pub(super) above: u32,
}

/// The files of an edit, from the first line on.
pub(super) struct Places<'a>(pub(super) Vec<Placed<'a>>);

impl<'a> Places<'a> {
    fn at(&self, pos: Pos) -> Option<&Placed<'a>> {
        self.0.iter().rfind(|f| f.above < pos.line)
    }

    fn file_of(&self, e: &ShadowError) -> Option<&Placed<'a>> {
        let defined = || {
            let def = e.detail.get("def")?.as_str()?;
            self.0.iter().find(|f| f.names.iter().any(|n| n == def))
        };
        // The one that all that it carries is in.
        let carried = || {
            let mut files = e.detail.get("errors")?.as_array()?.iter().map(|x| x["file"].as_str());
            let first = files.next()??;
            files.all(|f| f == Some(first)).then(|| self.0.iter().find(|f| f.label == first))?
        };
        match (&self.0[..], e.pos) {
            ([one], _) => Some(one),
            (_, Some(pos)) => self.at(pos),
            _ => defined().or_else(carried),
        }
    }

    /// An error as whoever wrote these files reads it: it says which one it is in, and where there.
    pub(super) fn error(&self, mut e: Box<ShadowError>) -> Box<ShadowError> {
        for key in ["errors", "warnings"] {
            if let Some(Value::Array(all)) = e.detail.get_mut(key) {
                self.each(all);
            }
        }
        if self.0.len() > 1 {
            e.files = self.0.iter().map(|f| (f.label.into(), f.text.into())).collect();
            e.text = self.told(&e.text);
        }
        let Some(file) = self.file_of(&e) else { return e };
        (e.file, e.source) = (Some(file.label.into()), Some(file.text.into()));
        self.within(file, e)
    }

    /// The same for the errors that one carries, or for warnings.
    pub(super) fn each(&self, all: &mut [Value]) {
        for one in all {
            let e = ShadowError::from_json(one);
            let Some(file) = self.file_of(&e) else { continue };
            if self.0.len() > 1 {
                *one = self.within(file, Box::new(e)).to_json();
            }
            one["file"] = json!(file.label);
        }
    }

    /// An error in a file, with its places in there. What is in another one is only named.
    fn within(&self, file: &Placed<'a>, mut e: Box<ShadowError>) -> Box<ShadowError> {
        let here = |pos: Pos| self.at(pos).is_some_and(|f| std::ptr::eq(f, file));
        let (labels, elsewhere): (Vec<Label>, Vec<Label>) = std::mem::take(&mut e.labels).into_iter().partition(|l| here(l.span.start));
        e.labels = labels;
        for Label { span, message } in elsewhere {
            if let Some(f) = self.at(span.start) {
                e.notes.push(format!("{message}: {}:{}:{}", f.label, span.start.line - f.above, span.start.col));
            }
        }
        for h in &mut e.help {
            if h.edits.iter().flatten().any(|edit| !here(edit.span.start)) {
                (h.edits, h.applicability) = (None, None);
            }
        }
        e.moved(|p| Pos::new(p.line.saturating_sub(file.above), p.col))
    }

    /// A message that names places: `(line 12, col 3)`.
    fn told(&self, text: &str) -> String {
        static PLACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\(line (\d+), col (\d+)\)").expect("a regex"));
        let place = |c: &Captures<'_>| {
            let pos = Pos::new(c[1].parse().unwrap_or(0), c[2].parse().unwrap_or(0));
            self.at(pos).map_or_else(|| c[0].to_string(), |f| format!("({}, line {}, col {})", f.label, pos.line - f.above, pos.col))
        };
        PLACE.replace_all(text, place).into_owned()
    }
}

/// An error for each of the files that it names, with only what is wrong there. The one without a
/// file is about none of them.
pub fn by_file(e: &ShadowError) -> Vec<(Option<String>, Box<ShadowError>)> {
    let Some(Value::Array(all)) = e.detail.get("errors") else { return vec![(e.file.clone(), Box::new(e.clone()))] };
    let mut files: Vec<(Option<String>, Vec<Value>)> = vec![];
    for one in all {
        let file = one.get("file").and_then(Value::as_str).map(str::to_string);
        match files.iter_mut().find(|(f, _)| *f == file) {
            Some((_, own)) => own.push(one.clone()),
            None => files.push((file, vec![one.clone()])),
        }
    }
    let of = |(file, own): (Option<String>, Vec<Value>)| {
        let mut e = Box::new(e.clone());
        e.detail.insert("errors".into(), Value::Array(own));
        e.file.clone_from(&file);
        (file, e)
    };
    files.into_iter().map(of).collect()
}
