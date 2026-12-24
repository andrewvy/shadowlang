//! `name_in_text`: a text says `{name}`, the way other languages put a value in, and has only that
//! name in it.

use super::{Finding, Linter, fix, tick, uses_local};
use crate::foreign::texts::attribute_value;
use serde_json::Value;
use shadow_core::ast::{Expr, ExprKind};
use shadow_core::error::{Applicability, Edit, Pos, Span};
use std::collections::HashSet;
use std::ops::Range;

/// Where a text stands, by what puts a value in there.
#[derive(Debug, Clone, PartialEq)]
enum Place {
    /// `"Hi ${name}"`.
    Quoted,
    /// `"""Hi"""`: nothing does.
    Raw,
    /// The quoted text of this attribute, which takes a value only in braces.
    Attribute(String),
    /// Between the tags of markup: `{name}`.
    Markup,
}

/// A text with names in it.
pub(super) struct Named {
    place: Place,
    /// The text as it is in the source, quotes and all, and where that starts. If there is no
    /// source, the text itself.
    text: String,
    start: Option<Pos>,
    /// Where it says a name, and the name: `user.name` for `{user.name}`.
    names: Vec<(Range<usize>, String)>,
}

/// How many names of one text are told at once.
const MOST: usize = 20;

/// The `name` or `user.name` at the start of `s`, "" if there is none.
fn path_at(s: &str) -> &str {
    let mut len = 0;
    loop {
        let from = match &s[len..] {
            _ if len == 0 => 0,
            rest if rest.starts_with('.') => len + 1,
            _ => return &s[..len],
        };
        if !s[from..].starts_with(|c: char| c.is_ascii_lowercase() || c == '_') {
            return &s[..len];
        }
        len = from + s[from..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(s.len() - from);
    }
}

fn first(path: &str) -> &str {
    path.split('.').next().unwrap_or_default()
}

/// What `text` declares as a query in GraphQL does: `$id: ID!`.
fn declared(text: &str) -> HashSet<&str> {
    let names = text.match_indices('$').map(|(at, _)| (at, first(path_at(&text[at + 1..]))));
    let typed = |after: &str| after.strip_prefix(':').is_some_and(|t| t.trim_start().starts_with(|c: char| c.is_ascii_uppercase() || c == '['));
    names.filter(|(at, name)| typed(&text[at + 1 + name.len()..])).map(|(_, name)| name).collect()
}

/// Where `text` says a name of `scope` as if to put its value in: `{name}`, `{{ name }}`,
/// `#{name}`, `%{name}` and `$name`, or in a raw text `${name}`.
fn names_in(text: &str, place: &Place, scope: &[String], source: bool) -> Vec<(Range<usize>, String)> {
    // The name between `open` and `close` at the start of `s`, and how long all of that is.
    let between = |s: &str, open: &str, close: &str| {
        let blanks = |s: &str| if open == "{{" { s.len() - s.trim_start_matches(' ').len() } else { 0 };
        let inner = s.strip_prefix(open)?;
        let from = blanks(inner);
        let path = path_at(&inner[from..]);
        let after = &inner[from + path.len()..];
        after[blanks(after)..].strip_prefix(close).map(|left| (s.len() - left.len(), path.to_string()))
    };
    let queried = declared(text);
    let mut out = vec![];
    let mut from = 0;
    while let Some(at) = text[from..].find(['{', '$']).map(|n| from + n).filter(|_| out.len() < MOST) {
        let (before, rest) = text.split_at(at);
        let mut start = at;
        let found = if rest.starts_with("${") {
            between(rest, "${", "}").filter(|_| *place == Place::Raw)
        } else if *place == Place::Raw {
            None
        } else if let Some(after) = rest.strip_prefix('$') {
            let path = path_at(after);
            // Without the source nothing says whether it was written as `\$name`.
            let plain = source && !before.ends_with(['\\', '$']) && !queried.contains(first(path));
            plain.then(|| (1 + path.len(), path.to_string()))
        } else if *place == Place::Markup {
            None
        } else {
            // At the start of a text, and in an attribute, `#` is that of `#top` or of a colour.
            let marked = before.strip_suffix(['#', '%']).filter(|b| *place == Place::Quoted && !["", "\""].contains(b));
            between(rest, "{{", "}}").or_else(|| {
                start -= usize::from(marked.is_some());
                between(rest, "{", "}")
            })
        };
        from = at + 1 + usize::from(rest.starts_with("${"));
        if let Some((len, path)) = found.filter(|(_, path)| scope.iter().any(|n| n == first(path))) {
            out.push((start..at + len, path));
            from = at + len;
        }
    }
    out
}

/// What a text is filled in by: `{name}` of `#{name}`.
fn key(written: &str) -> &str {
    written.trim_start_matches(['#', '%'])
}

impl Linter<'_> {
    /// Whether one of these is a text that may say a name.
    pub(super) fn may_name(args: &[Expr]) -> bool {
        args.iter().any(|a| matches!(&a.k, ExprKind::Lit { v: Value::String(v), .. } if v.contains(['{', '$'])))
    }

    /// The text `e` in code, if it says a name in scope where its value was probably meant.
    pub(super) fn quoted_text(&mut self, e: &Expr, scope: &[String]) {
        let raw = matches!(e.k, ExprKind::Lit { raw: true, .. });
        self.names_a_value(e, if raw { Place::Raw } else { Place::Quoted }, scope);
    }

    /// Whether a call is text in markup, or an attribute with a quoted text. It is looked at then.
    pub(super) fn text_in_markup(&mut self, callee: Option<&str>, args: &[Expr], scope: &[String]) -> bool {
        let text = |e: &Expr| if let ExprKind::Lit { v: Value::String(v), .. } = &e.k { Some(v.clone()) } else { None };
        // Written as a call, it has its first text in quotes too.
        if args.first().and_then(|a| self.text(a.span.as_ref().map(|s| s.span()))).is_some_and(|t| t.starts_with('"')) {
            return false;
        }
        match (callee, args) {
            (Some("Html.text"), [t]) if text(t).is_some() => self.names_a_value(t, Place::Markup, scope),
            (Some("Html.attr"), [name, t]) if text(t).is_some() => match text(name) {
                // Its braces are filled from the answer.
                Some(name) if name == "live-then" => {}
                Some(name) => self.names_a_value(t, Place::Attribute(name), scope),
                None => return false,
            },
            _ => return false,
        }
        true
    }

    fn names_a_value(&mut self, e: &Expr, place: Place, scope: &[String]) {
        let ExprKind::Lit { v: Value::String(v), .. } = &e.k else { return };
        if !v.contains(['{', '$']) {
            return;
        }
        let at = e.span.as_ref().map(|s| s.span()).filter(|s| s.end.is_some());
        let source = at.and_then(|s| Some((self.text(Some(s))?, s.start)));
        let (text, start) = match source {
            Some((text, start)) => (text, Some(start)),
            None => (v.clone(), None),
        };
        let names = names_in(&text, &place, scope, start.is_some());
        if !names.is_empty() {
            self.named.push(Named { place, text, start, names });
        }
    }

    /// The texts among `parts` that are looked for in others, or say what stands for a value:
    /// `Text.replace(t, "{name}", name)`.
    pub(super) fn keys_in<'e>(&mut self, callee: Option<&str>, parts: impl Iterator<Item = &'e Expr>, scope: &[String]) {
        if callee == Some("++") {
            return;
        }
        let in_a_text = callee.is_some_and(|c| c.trim_start_matches("std.").starts_with("Text."));
        let parts: Vec<&Expr> = parts.collect();
        for part in &parts {
            let ExprKind::Lit { v: Value::String(text), .. } = &part.k else { continue };
            let [(at, path)] = &names_in(text, &Place::Quoted, scope, true)[..] else { continue };
            let alone = !text[..at.start].contains(char::is_alphanumeric) && !text[at.end..].contains(char::is_alphanumeric);
            let nth = scope.iter().rev().position(|n| n == first(path));
            if alone && (in_a_text || nth.is_some_and(|i| parts.iter().any(|p| uses_local(p, i as u32)))) {
                self.keys.insert(key(&text[at.clone()]).to_string());
            }
        }
    }

    /// Report the texts with names in them, and not that the names are used nowhere: the texts
    /// were to use them.
    pub(super) fn report_named(&mut self) {
        let mut meant = HashSet::new();
        for mut n in std::mem::take(&mut self.named) {
            n.names.retain(|(at, _)| !self.keys.contains(key(&n.text[at.clone()])));
            if !n.names.is_empty() {
                meant.extend(n.names.iter().map(|(_, path)| tick(first(path))));
                self.out.push(n.finding());
            }
        }
        if !meant.is_empty() {
            self.out.retain(|f| f.lint != "unused_variable" || !meant.iter().any(|n| f.message.ends_with(n.as_str())));
        }
    }
}

impl Named {
    fn finding(&self) -> Finding {
        let mut said = HashSet::new();
        let each = self.names.iter().map(|(at, _)| &self.text[at.clone()]);
        let say: Vec<String> = each.filter(|written| said.insert(*written)).map(tick).collect();
        let into = match &self.place {
            Place::Raw => "a raw text",
            Place::Attribute(_) => "this attribute",
            _ => "this text",
        };
        let message = match &say[..] {
            [one] => format!("{one} puts no value into {into}"),
            [some @ .., last] => format!("{} and {last} put no value into {into}", some.join(", ")),
            [] => String::new(),
        };
        let span = self.start.map(|_| self.span(&self.names[0].0));
        Finding::new("name_in_text", message, span, "stays as it is written").help(self.help())
    }

    fn span(&self, at: &Range<usize>) -> Span {
        let start = self.start.unwrap_or_default();
        Span::new(start.after(&self.text[..at.start]), start.after(&self.text[..at.end]))
    }

    /// The text with each name written as `as_value` says.
    fn with(&self, as_value: impl Fn(&str) -> String) -> String {
        let (mut out, mut from) = (String::new(), 0);
        for (at, path) in &self.names {
            out += &self.text[from..at.start];
            out += &as_value(path);
            from = at.end;
        }
        out + &self.text[from..]
    }

    fn help(&self) -> shadow_core::error::Help {
        let (_, path) = &self.names[0];
        let value = |p: &str| format!("${{{p}}}");
        let known = self.start.is_some();
        // The whole of what is written, quotes and all, written anew.
        let anew = |text: String| known.then(|| vec![Edit { span: self.span(&(0..self.text.len())), text }]);
        let each = |write: &dyn Fn(&str) -> String| known.then(|| self.names.iter().map(|(at, p)| Edit { span: self.span(at), text: write(p) }).collect());
        let (say, edits) = match &self.place {
            Place::Quoted => (format!("a value goes into a text as {}", tick(&value(path))), each(&value)),
            Place::Markup => (format!("a value goes into markup as {}", tick(&format!("{{{path}}}"))), each(&|p| format!("{{{p}}}"))),
            Place::Attribute(name) => {
                let quotes = ['"', '\''];
                let (say, text) = attribute_value(name, self.with(value).trim_matches(quotes));
                (say, text.and_then(anew))
            }
            Place::Raw => {
                let inner = self.text.strip_prefix("\"\"\"").and_then(|t| t.strip_suffix("\"\"\""));
                (
                    format!("a text with one `\"` at each end takes values: `\"..{}..\"`", value(path)),
                    inner.filter(|t| !t.contains(['"', '\\', '\n'])).and_then(|t| anew(format!("\"{t}\""))),
                )
            }
        };
        fix(say, edits, Applicability::Maybe)
    }
}
