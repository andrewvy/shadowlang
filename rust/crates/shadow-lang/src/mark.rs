//! A definition's source in marked pieces, for a page that shows code: its keywords, its texts,
//! its notes, and the names in it a reader can look up. The lexer finds them, so words between markup tags
//! and expressions inside a text are told apart as the compiler tells them.

use crate::lexer::{Lexed, T, Tok, lex_typed};
use serde::Serialize;
use shadow_core::error::Pos;
use std::collections::HashSet;

/// What a piece of code is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum Mark {
    #[serde(rename = "k")]
    Keyword,
    #[serde(rename = "s")]
    Text,
    /// A name defined in the code being shown.
    #[serde(rename = "n")]
    Name,
    /// A name the runtime provides.
    #[serde(rename = "b")]
    Builtin,
    /// A `//` note. Stored code has none; code someone wrote for a document does.
    #[serde(rename = "c")]
    Note,
}

/// Some characters of a line, and what they are (None: nothing in particular).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Piece {
    pub t: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub c: Option<Mark>,
}

/// Words that open or join a construct. Some may name something elsewhere (a field `for`).
const WORDS: [&str; 18] =
    ["fn", "let", "match", "if", "else", "test", "type", "table", "trait", "impl", "effect", "handle", "with", "resume", "opaque", "origin", "for", "using"];

/// Whether the runtime provides this name: an effect, a function (`List.map`) or a type.
pub fn is_builtin(name: &str) -> bool {
    use crate::core::{effect_info, tables, written_builtin, written_typedef};
    let effect = !name.contains('<') && effect_info(name).is_some();
    written_typedef(name).is_some() || written_builtin(name).is_some() || effect || tables().builtin_types.iter().any(|n| n == name)
}

/// The names this source binds itself (parameters, `let`, patterns, lambdas), and the labels
/// of its fields: none of them stands for a definition that happens to be called the same.
fn bound(toks: &[Tok]) -> HashSet<&str> {
    let mut out = HashSet::new();
    // Not a type or a variant, nor a part of a dotted name (`shop` in `fn(x: shop.Item) =>`).
    let ident = |i: usize| {
        let dot = |j: usize| toks.get(j).is_some_and(|t| t.is_sym("."));
        let t = toks.get(i).filter(|t| t.t == T::Ident && t.v.starts_with(|c: char| c.is_lowercase()))?;
        (!dot(i + 1) && (i == 0 || !dot(i - 1))).then_some(t.v.as_str())
    };
    for (i, t) in toks.iter().enumerate() {
        if t.is_ident("let") {
            out.extend(ident(i + 1));
        }
        if t.is_sym(":") && i > 0 {
            out.extend(ident(i - 1));
        }
        if t.is_sym("=>") && i > 0 {
            out.extend(ident(i - 1));
            // `Some(x) =>`, `fn(a, b) =>`: what the parentheses hold.
            let mut depth = 0;
            for j in (0..i).rev() {
                if toks[j].is_sym(")") {
                    depth += 1;
                } else if toks[j].is_sym("(") {
                    depth -= 1;
                } else {
                    out.extend(ident(j));
                }
                if depth <= 0 {
                    break;
                }
            }
        }
    }
    out
}

/// The marked stretches of a source, in order.
fn stretches(toks: &[Tok], known: &dyn Fn(&str) -> Option<Mark>) -> Vec<(Pos, Pos, Mark)> {
    let own = bound(toks);
    let mut out = vec![];
    let mut i = 0;
    while i < toks.len() {
        let t = &toks[i];
        i += 1;
        match t.t {
            T::Text | T::RawText | T::TextStart | T::TextMid | T::TextEnd => out.push((t.pos, t.end, Mark::Text)),
            T::Ident => {
                let after_dot = i >= 2 && toks[i - 2].is_sym(".");
                let label = toks.get(i).is_some_and(|n| n.is_sym(":") || n.is_sym("="));
                // Two that open a declaration only before its name.
                let opens = matches!(t.v.as_str(), "asset" | "signal") && toks.get(i).is_some_and(|n| n.t == T::Ident);
                if (WORDS.contains(&t.v.as_str()) || opens) && !after_dot && !label {
                    out.push((t.pos, t.end, Mark::Keyword));
                    continue;
                }
                // The whole dotted path, then the longest part of it that is a name.
                let mut path = vec![(t.v.clone(), t.end)];
                while let (Some(dot), Some(next)) = (toks.get(i), toks.get(i + 1))
                    && dot.is_sym(".")
                    && next.t == T::Ident
                    && dot.pos == path[path.len() - 1].1
                    && next.pos == dot.end
                {
                    path.push((format!("{}.{}", path[path.len() - 1].0, next.v), next.end));
                    i += 2;
                }
                if after_dot || own.contains(t.v.as_str()) || (path.len() == 1 && label) {
                    continue;
                }
                if let Some((end, m)) = path.iter().rev().find_map(|(n, end)| known(n).map(|m| (*end, m))) {
                    out.push((t.pos, end, m));
                }
            }
            _ => {}
        }
    }
    out
}

/// The notes of a source: a line's end from `//` on, where no token reaches.
fn notes(toks: &[Tok], src: &str) -> Vec<(Pos, Pos, Mark)> {
    let mut toks = toks.iter().filter(|t| t.t != T::Eof).peekable();
    // Where the last token so far ends.
    let mut done = Pos::new(1, 1);
    let mut out = vec![];
    for (n, line) in src.lines().enumerate() {
        let n = n as u32 + 1;
        while let Some(t) = toks.next_if(|t| t.pos.line <= n) {
            done = t.end;
        }
        if done.line > n {
            continue;
        }
        let from = if done.line == n { done.col } else { 1 };
        let units: Vec<u16> = line.encode_utf16().collect();
        let rest = String::from_utf16_lossy(&units[(from as usize - 1).min(units.len())..]);
        let note = rest.trim_start();
        if note.starts_with("//") {
            let at = from + (rest.len() - note.len()) as u32;
            out.push((Pos::new(n, at), Pos::new(n, units.len() as u32 + 1), Mark::Note));
        }
    }
    out
}

/// A source line by line, in pieces. `known` says what a dotted name is, when a reader can look
/// it up. A source that does not lex comes back whole, with nothing marked.
pub fn marked(src: &str, known: &dyn Fn(&str) -> Option<Mark>) -> Vec<Vec<Piece>> {
    let mut marks = vec![];
    if let Ok(Lexed { toks, .. }) = lex_typed(src) {
        marks = stretches(&toks, known);
        marks.extend(notes(&toks, src));
        marks.sort_by_key(|(from, ..)| (from.line, from.col));
    }
    let mut marks = marks.into_iter().peekable();
    let mut out = vec![];
    for (n, line) in src.lines().enumerate() {
        let n = n as u32 + 1;
        // Positions count UTF-16 units from 1.
        let units: Vec<u16> = line.encode_utf16().collect();
        let end = units.len() as u32 + 1;
        let cut = |a: u32, b: u32| String::from_utf16_lossy(&units[(a - 1) as usize..(b - 1) as usize]);
        let mut pieces = vec![];
        let mut at = 1;
        while let Some(&(from, to, m)) = marks.peek() {
            if from.line > n {
                break;
            }
            let a = if from.line < n { 1 } else { from.col.min(end) }.max(at);
            let b = if to.line > n { end } else { to.col.min(end) }.max(a);
            if a > at {
                pieces.push(Piece { t: cut(at, a), c: None });
            }
            if b > a {
                pieces.push(Piece { t: cut(a, b), c: Some(m) });
            }
            at = b;
            // One that goes on below stays for the next line.
            if to.line > n {
                break;
            }
            marks.next();
        }
        if at < end {
            pieces.push(Piece { t: cut(at, end), c: None });
        }
        out.push(pieces);
    }
    out
}
