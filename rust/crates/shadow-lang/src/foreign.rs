//! What people write who know other languages, and how the same is written here (S0102). Some slips
//! are here too (S0100).
//!
//! The parser asks [`instead`] where it can't go on. The code is refused whatever this finds: it
//! only gives better words than "expected `;`", and an edit where it is clear what was meant.

pub mod names;
mod shapes;
pub(crate) mod texts;
mod values;

pub(crate) use values::pipe_into_operator;

use crate::lexer::{T, Tok, perr};
use serde_json::{Map, json};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Pos, ShadowError, Span};
use std::collections::HashSet;

// ---------- words ----------

/// Words of other languages, and what to write for them.
pub(crate) fn word(w: &str) -> Option<&'static str> {
    const FN: &str = "use `fn name(x: Int): Int { ... }`";
    const NONE: &str = "use `None` with an `Option<T>` type";
    const RAISE: &str = "return an error value instead; there are no exceptions";
    const LOOP: &str = "there are no loops; use `List.map`, `List.filter`, `List.fold` or recursion";
    const TRAIT: &str = "declare shared behavior with `trait Name<a> { fn method(x: a): Text }` and `impl Name<MyType> { ... }`";
    const IMPORT: &str = "imports are written `use ui.{page, notice}` (or `use std.List`), at the top of the file";
    const ASYNC: &str = "effects go in the signature instead, as in `fn get(url: Text): Text / {Http}`";
    Some(match w {
        "function" | "def" | "func" => FN,
        "const" => "use `let x = ...;` inside a block",
        "var" => "use `let x = ...;` (bindings are immutable)",
        "return" => "the last expression of a block is its value; drop `return`",
        "null" | "nil" | "undefined" => NONE,
        "throw" | "raise" => RAISE,
        "try" => "there are no exceptions; return a `Result<T, E>` and use `?` to pass errors up, or `match` on it",
        "while" | "for" | "loop" => LOOP,
        "class" => "declare data with `type Name = { field: Type }` and behavior with `fn`",
        "struct" => "declare a record with `type Name = { field: Type }`",
        "interface" => "declare a record with `type Name = { field: Type }`, and behavior that types share with `trait Name<a> { ... }`",
        "protocol" => TRAIT,
        "enum" => "declare a variant type with `type Name = A | B(Int)`",
        "import" | "use" | "from" => IMPORT,
        "switch" => "use `match value { Pattern => result, _ => other }`",
        "async" | "await" => ASYNC,
        _ => return None,
    })
}

/// Whether `w` is a word of other languages that has no meaning in code here. `from` can be a
/// name: they have it only at the top of a file.
pub(crate) fn in_code(w: &str) -> bool {
    w != "from" && word(w).is_some()
}

/// Words that mean something else at the top of a file, where only a definition can stand. In
/// code most of them are names like others.
pub(crate) fn at_the_top(w: &str) -> Option<&'static str> {
    const CONSTANT: &str = "make it a function with no parameters: `fn name(): Int { 42 }`";
    Some(match w {
        "const" | "var" | "val" | "define" => CONSTANT,
        "export" | "public" => "write `pub fn ...`: a library gives away only what is `pub`",
        "private" | "internal" | "protected" | "static" | "final" | "inline" | "extern" | "unsafe" => {
            "leave it out: nothing is seen outside a library unless it is `pub`"
        }
        "module" | "namespace" | "package" | "mod" => "there are no modules around definitions; names have parts, as in `fn cart.total(c: Cart): Int { ... }`",
        "fun" | "proc" | "sub" | "procedure" | "method" => "use `fn name(x: Int): Int { ... }`",
        "record" | "data" | "typedef" | "newtype" | "typealias" | "alias" => "use `type Name = { field: Type }`, or `type Name = A | B(Int)`",
        "include" | "require" | "using" | "open" => "imports are written `use ui.{page, notice}` (or `use std.List`), at the top of the file",
        _ => return None,
    })
}

/// Words that are operators in other languages.
pub(crate) fn operator(w: &str) -> Option<&'static str> {
    Some(match w {
        "and" => "&&",
        "or" => "||",
        "elif" | "elsif" => "else if",
        _ => return None,
    })
}

/// `return x`, `null` and the like, where token `at` is one of those words.
pub(crate) fn not_a_keyword(toks: &[Tok], at: usize, hint: &str) -> Box<ShadowError> {
    let t = &toks[at];
    // `return x` has an exact fix: drop the keyword.
    let edits = match toks.get(at + 1) {
        Some(n) if t.v == "return" && n.t != T::Eof && !closes(n) => Some(vec![Edit { span: Span::new(t.pos, n.pos), text: String::new() }]),
        _ => None,
    };
    let applicability = edits.as_ref().map(|_| Applicability::Machine);
    let mut detail = Map::new();
    detail.insert("hint".into(), json!(hint));
    let help = Help { message: hint.into(), edits, applicability };
    let parts = DiagParts::default().id("S0102").span(t.span()).label("not a keyword here").help(vec![help]);
    Box::new(ShadowError::new("parse", format!("`{}` is not Shadowlang", t.v), Some(t.pos), detail, parts))
}

/// `null =>`, which would be a name and so take every value, and `else =>`.
pub(crate) fn pattern(t: &Tok) -> Found {
    let write = |message: &str, to: &str| vec![maybe(message, vec![replace(t.span(), to)])];
    match t.v.as_str() {
        _ if t.t != T::Ident => None,
        "null" | "nil" | "undefined" => {
            says(format!("`{}` is not Shadowlang", t.v), t.span(), "not a pattern here", write("an `Option<T>` without a value is `None`", "None"))
        }
        "else" => says("the arm for everything else is `_`", t.span(), "not a pattern", write("write `_`", "_")),
        _ => None,
    }
}

pub(crate) const COPY: &str = "a copy with changes is written `Task { ..task, done: true }`";

/// `#[derive(Debug)]`: these tokens, but for the last, which is what it stands above.
pub(crate) fn derived(toks: &[Tok]) -> Box<ShadowError> {
    let (first, below) = (toks[0].pos, toks[toks.len() - 1].pos);
    let help = surely("remove it: `==`, `<`, `Show.show` and `Json.from` work on every type", vec![cut(first, below)]);
    error("a type needs no `derive`", Span::new(first, toks[toks.len() - 2].end), "leave this out", vec![help])
}

/// `use std;` or `use std.*`, which stands there.
pub(crate) fn all_of_std(span: Span) -> Box<ShadowError> {
    let help = surely("leave the line out: `List.first(xs)` and `Date.parse(t)` work without it", vec![replace(span, "")]);
    let mut e = error("`use std` imports nothing: its names are written without `std.`", span, "nothing to import", vec![help]);
    e.id = Some("S0911".into());
    e
}

// ---------- characters ----------

/// What to say about a character that starts nothing here. `before` is the token in front of it,
/// and `rest` the source from it on.
pub(crate) fn character(pos: Pos, before: Option<&Tok>, rest: &str) -> Found {
    let c = rest.chars().next()?;
    let here = |n: u32| Span::new(pos, Pos::new(pos.line, pos.col + n));
    // `don't`, `“hello”`: the text up to its other end, if that is on the same line.
    let text = |close: char, label: &str| {
        let line = rest.lines().next().unwrap_or_default();
        let inside: String = line.chars().skip(1).take_while(|x| *x != close).collect();
        let whole = line[c.len_utf8() + inside.len()..].starts_with(close) && !inside.contains(['"', '\\']);
        let help = if whole {
            let end = pos.col + 1 + inside.encode_utf16().count() as u32;
            let last = Span::new(Pos::new(pos.line, end), Pos::new(pos.line, end + 1));
            surely("use double quotes", vec![replace(here(1), "\""), replace(last, "\"")])
        } else {
            Help::msg("use double quotes, as in `\"Hi ${name}\"`")
        };
        says("text literals use double quotes", here(1), label, vec![help])
    };
    if let Some(e) = raw_text(pos, before, rest) {
        return Some(e);
    }
    match c {
        '/' if rest.starts_with("/*") => {
            // `{/* like this */}`
            let in_markup = before.is_some_and(|t| t.is_sym("{")) && rest.split_once("*/").is_some_and(|(_, after)| after.trim_start().starts_with('}'));
            let help = if in_markup { "in markup it is written `<!-- .. -->`" } else { "write `//` in front of each line" };
            says("a comment starts with `//`", here(2), "not a comment", vec![Help::msg(help)])
        }
        '`' => text('`', "`` ` `` does not start a text literal"),
        '\u{201c}' | '\u{201d}' => text('\u{201d}', "not the quote of a text literal"),
        // `$"n {x}"` and `$x`
        '$' if rest[1..].starts_with('"') => {
            const HOW: &str = "a text takes values as it is: `\"n ${x}\"`";
            let text = rest[2..].split(['"', '\n']).next().unwrap_or_default();
            let whole = rest[2 + text.len()..].starts_with('"') && !text.contains('\\');
            let at = |i: usize| Pos::new(pos.line, pos.col + 2 + i as u32);
            let edits = texts::in_braces(text).filter(|_| whole).map(|inside| {
                let values = inside.into_iter().map(|(from, to, text)| replace(Span::new(at(from), at(to)), &text));
                std::iter::once(replace(here(1), "")).chain(values).collect()
            });
            says("a text has nothing before it", here(1), "leave this out", vec![edits.map_or_else(|| Help::msg(HOW), |edits| maybe(HOW, edits))])
        }
        '$' if rest[1..].starts_with(|c: char| c.is_ascii_alphabetic()) => {
            says("a name has no `$` before it", here(1), "leave this out", vec![surely("remove `$`", vec![replace(here(1), "")])])
        }
        '#' => says("a comment starts with `//`", here(1), "not a comment", vec![surely("write `//`", vec![replace(here(1), "//")])]),
        '&' if before.is_some_and(ends_value) => {
            says("`&` is not an operator", here(1), "not an operator here", vec![maybe("`&&` is true if both sides are", vec![replace(here(1), "&&")])])
        }
        '&' => says("there are no references", here(1), "leave this out", vec![surely("remove `&`", vec![replace(here(1), "")])]),
        '^' => says(
            "`^` is not an operator",
            here(1),
            "not an operator here",
            vec![Help::msg("a power is `Int.pow(x, 2)`; of two `Bool`s, `!=` says that one is true")],
        ),
        // `\x -> x + 1`. A `\` is also what a text leaves behind that ends too early.
        '\\' if rest[1..].split_once("->").is_some_and(|(xs, _)| xs.chars().all(|c| c.is_alphanumeric() || " _".contains(c))) => {
            says("a function without a name starts with `fn`", here(1), "a function without a name", vec![Help::msg("write it as `fn(x) => ..`")])
        }
        _ => None,
    }
}

/// `r"\d+"` and `r#"say "hi""#`: a text in which a backslash is one. `rest` starts with its first
/// `"` or `#`.
pub(crate) fn raw_text(pos: Pos, before: Option<&Tok>, rest: &str) -> Found {
    let r = before.filter(|t| t.t == T::Ident && matches!(t.v.as_str(), "r" | "R") && t.end == pos)?;
    let marks = rest.bytes().take_while(|b| *b == b'#').count();
    let end = format!("\"{}", "#".repeat(marks));
    let from = marks + 1;
    let inside = rest[marks..].strip_prefix('"').and_then(|inside| Some(&inside[..inside.find(&end)?]))?;
    // `r"n"` is only a letter before a text.
    if marks == 0 && !inside.contains('\\') {
        return None;
    }
    let (first, last) = (pos.after(&rest[..from]), pos.after(&rest[..from + inside.len()]));
    let plain = !inside.contains("\"\"\"") && !(marks == 0 && inside.ends_with('\\'));
    let edits = vec![replace(Span::new(r.pos, first), "\"\"\""), replace(Span::new(last, last.after(&end)), "\"\"\"")];
    const HOW: &str = "in `\"\"\"..\"\"\"` a backslash is a backslash, and a quote a quote";
    let help = if plain { maybe(HOW, edits) } else { Help::msg(HOW) };
    says("a text has no letter before it", Span::new(r.pos, first), "leave this out", vec![help])
}

// ---------- `//` ----------

/// Can a number end with this token?
pub(crate) fn may_be_divided(t: &Tok) -> bool {
    t.t == T::Int || t.is_sym(")") || t.t == T::Ident && !upper(t)
}

/// The code in the text of a comment that stands after a value, if it reads as what the value is
/// divided by, and how the line goes on: `2;`, `List.length(xs))`. In prose, words stand side by
/// side.
pub(crate) fn divisor(comment: &str) -> Option<&str> {
    let code = comment.split("//").next().unwrap_or_default().trim();
    let in_word = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '.';
    let words = || code.split_whitespace();
    let prose = words().zip(words().skip(1)).any(|(a, b)| a.ends_with(in_word) && b.starts_with(in_word));
    let reads = code.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '(') && !code.ends_with('.');
    (reads && !prose && code.chars().all(|c| in_word(c) || " ()[]{},;+-*/%<>=!&|?".contains(c))).then_some(code)
}

/// Do brackets of this code open or close with others outside of it?
pub(crate) fn unbalanced(code: &str) -> bool {
    let mut open = 0;
    for c in code.chars() {
        match c {
            '(' | '[' | '{' => open += 1,
            ')' | ']' | '}' if open == 0 => return true,
            ')' | ']' | '}' => open -= 1,
            _ => {}
        }
    }
    open > 0
}

/// Does this [`divisor`] hold more than a value: what stands between two of them, or a block?
pub(crate) fn goes_on(code: &str) -> bool {
    unbalanced(code) || code.contains(['{', ';']) || code.ends_with(',')
}

/// Is this [`divisor`] made of numbers and of `names`, and of functions of modules?
pub(crate) fn is_made_of(code: &str, names: &HashSet<&str>) -> bool {
    let words = code.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '.').filter(|w| !w.is_empty());
    let (of_modules, others): (Vec<&str>, Vec<&str>) = words.partition(|w| w.contains('.') && w.starts_with(|c: char| c.is_ascii_uppercase()));
    let known = |w: &&str| w.starts_with(|c: char| c.is_ascii_digit()) || names.contains(w.split('.').next().unwrap_or_default());
    // `List.length` alone is no number.
    (of_modules.is_empty() || code.contains('(')) && !others.is_empty() && others.iter().all(known)
}

/// What to write for `//` there, which was to divide.
pub fn divide(at: Pos) -> (Span, Help) {
    let slashes = Span::new(at, Pos::new(at.line, at.col + 2));
    (slashes, maybe("to divide, write `/`", vec![replace(slashes, "/")]))
}

/// `n // 2;`, with the `//` there: what is missing after the `n` is in the comment.
pub(crate) fn division(at: Pos) -> Box<ShadowError> {
    let (slashes, help) = divide(at);
    error("`//` starts a comment", slashes, "from here on the line is not code", vec![help])
}

// ---------- places ----------

/// Something the parser reads.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum What {
    Value,
    Type,
    Pattern,
}

/// How far the parser came.
#[derive(Clone, Copy, Default)]
pub(crate) struct Read {
    /// What it began to read last, and at which token.
    pub begun: Option<(What, usize)>,
    /// What it read to its end last: its first token, and the one after it.
    pub ended: Option<(What, usize, usize)>,
}

type Found = Option<Box<ShadowError>>;

/// What to say instead of "expected this, found that", if token `at` is where another language has
/// something that isn't here.
pub(crate) fn instead(toks: &[Tok], at: usize, read: Read) -> Found {
    let place = Place { toks, at, read };
    place.twice().or_else(|| place.values()).or_else(|| place.patterns()).or_else(|| place.types()).or_else(|| place.definitions()).or_else(|| {
        let w = place.name(0);
        let hint = word(w).filter(|_| in_code(w))?;
        Some(not_a_keyword(toks, at, hint))
    })
}

/// The token where the parser can't go on, and the ones around it.
struct Place<'a> {
    toks: &'a [Tok],
    at: usize,
    read: Read,
}

impl<'a> Place<'a> {
    /// `greet greet(name)`
    fn twice(&self) -> Found {
        let (a, b) = (self.tok(-1)?, self.tok(0)?);
        if a.t != T::Ident || b.t != T::Ident || a.v != b.v {
            return None;
        }
        slip(format!("`{}` stands here twice", b.v), b.span(), "once too often", vec![surely("leave one out", vec![cut(a.end, b.end)])])
    }

    /// Token `i`, or the end of the file.
    fn t(&self, i: usize) -> &'a Tok {
        self.toks.get(i).unwrap_or(&self.toks[self.toks.len() - 1])
    }

    /// The token that many places from here.
    fn tok(&self, o: isize) -> Option<&'a Tok> {
        self.toks.get(self.at.checked_add_signed(o)?)
    }

    fn is(&self, o: isize, sym: &str) -> bool {
        self.tok(o).is_some_and(|t| t.is_sym(sym))
    }

    /// The name there, empty if it is something else.
    fn name(&self, o: isize) -> &'a str {
        self.tok(o).filter(|t| t.t == T::Ident).map_or("", |t| &t.v)
    }

    /// Does nothing stand between that token and the one before it?
    fn joined(&self, o: isize) -> bool {
        matches!((self.tok(o - 1), self.tok(o)), (Some(a), Some(b)) if a.end == b.pos)
    }

    /// Two symbols that make one in other languages, and end here.
    fn pair(&self, a: &str, b: &str) -> bool {
        self.is(-1, a) && self.is(0, b) && self.joined(0)
    }

    /// The first token of the `what` that ends right before this place.
    fn after(&self, what: What) -> Option<usize> {
        self.read.ended.filter(|(w, _, end)| *w == what && *end == self.at).map(|(_, first, _)| first)
    }

    fn expects(&self, what: What) -> bool {
        self.read.begun == Some((what, self.at))
    }

    /// The innermost bracket that is open at token `at`, and the one that closes it.
    fn around(&self, at: usize) -> Option<(usize, usize)> {
        let mut depth = 0;
        for i in (0..at).rev() {
            let t = self.t(i);
            if closes(t) {
                depth += 1;
            } else if opens(t) && depth > 0 {
                depth -= 1;
            } else if opens(t) {
                return Some((i, self.close_of(i)));
            }
        }
        None
    }

    /// The bracket that closes the one at `open`.
    fn close_of(&self, open: usize) -> usize {
        self.end_of(open + 1, |_| false)
    }

    /// The first token from `from` on that closes a bracket opened before it, or that `stop` takes
    /// outside of all brackets.
    fn end_of(&self, from: usize, stop: impl Fn(&Tok) -> bool) -> usize {
        let mut depth = 0;
        for (i, t) in self.toks.iter().enumerate().skip(from) {
            if depth == 0 && (closes(t) || t.t == T::Eof || stop(t)) {
                return i;
            }
            if opens(t) {
                depth += 1;
            } else if closes(t) {
                depth -= 1;
            }
        }
        self.toks.len() - 1
    }

    /// The token after the value that starts at `from`.
    fn end_of_value(&self, from: usize) -> usize {
        self.end_of(from, |t| t.is_ident("else") || t.t == T::Sym && matches!(t.v.as_str(), ";" | "," | ":" | "=>"))
    }

    /// The first token from `from` on that is this symbol, on the same line and outside of
    /// brackets.
    fn on_this_line(&self, from: usize, sym: &str) -> Option<usize> {
        let line = self.t(from).pos.line;
        let i = self.end_of(from, |t| t.is_sym(sym) || t.pos.line != line);
        self.t(i).is_sym(sym).then_some(i)
    }

    /// From one token up to another, without that one.
    fn span(&self, first: usize, after: usize) -> Span {
        Span::new(self.t(first).pos, self.t(after.max(first + 1) - 1).end)
    }

    /// What stands from one token up to another, without that one: names and symbols.
    fn written(&self, first: usize, after: usize) -> String {
        let gap = |i: usize| if i > first && self.t(i - 1).end != self.t(i).pos { " " } else { "" };
        (first..after).map(|i| format!("{}{}", gap(i), self.t(i).v)).collect()
    }

    /// The path that ends right before this place, `a.b.c`, and where it starts.
    fn path_before(&self) -> Option<(usize, String)> {
        let mut first = self.at.checked_sub(1).filter(|i| self.t(*i).t == T::Ident)?;
        while first >= 2 && self.t(first - 1).is_sym(".") && self.t(first - 2).t == T::Ident {
            first -= 2;
        }
        // Of `f(x).y`, `y` alone is no path.
        let whole = first == 0 || !self.t(first - 1).is_sym(".");
        whole.then(|| (first, self.toks[first..self.at].iter().map(|t| t.v.as_str()).collect()))
    }

    /// The bracket that closes the one at `open`, and the commas between what they hold.
    fn parts(&self, open: usize) -> (usize, Vec<usize>) {
        let close = self.close_of(open);
        let mut commas = vec![];
        let mut i = self.end_of(open + 1, |t| t.is_sym(","));
        while i < close {
            commas.push(i);
            i = self.end_of(i + 1, |t| t.is_sym(","));
        }
        (close, commas)
    }
}

pub(crate) fn opens(t: &Tok) -> bool {
    t.t == T::TextStart || t.t == T::Sym && matches!(t.v.as_str(), "(" | "[" | "{" | "#[")
}

pub(crate) fn closes(t: &Tok) -> bool {
    t.t == T::TextEnd || t.t == T::Sym && matches!(t.v.as_str(), ")" | "]" | "}")
}

fn is_text(t: &Tok) -> bool {
    matches!(t.t, T::Text | T::RawText | T::TextStart | T::TextEnd)
}

/// Can a value end with this token?
fn ends_value(t: &Tok) -> bool {
    matches!(t.t, T::Int | T::Text | T::RawText | T::Ident) || closes(t)
}

/// Is it this word with a letter missing, added or changed, or with two swapped?
fn misspells(word: &str, right: &str) -> bool {
    let (a, b): (Vec<char>, Vec<char>) = (word.chars().collect(), right.chars().collect());
    let start = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[start..], &b[start..]);
    let end = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    match (&a[..a.len() - end], &b[..b.len() - end]) {
        ([], []) => false,
        ([] | [_], [] | [_]) => true,
        ([x, y], [v, w]) => x == w && y == v,
        _ => false,
    }
}

/// Is it a name as types and constructors have them?
fn upper(t: &Tok) -> bool {
    t.t == T::Ident && t.v.starts_with(|c: char| c.is_ascii_uppercase())
}

// ---------- what is said ----------

const NO_TUPLES: &str = "there are no tuples";

fn named_fields(what: &str) -> Help {
    Help::msg(format!("{what} with names, as in `type Size = {{ width: Int, height: Int }}`"))
}

fn insert(at: Pos, text: &str) -> Edit {
    Edit { span: Span::at(at), text: text.into() }
}

fn replace(span: Span, text: &str) -> Edit {
    Edit { span, text: text.into() }
}

/// What stands between two places goes.
fn cut(from: Pos, to: Pos) -> Edit {
    replace(Span::new(from, to), "")
}

/// An edit that is probably meant.
fn maybe(message: impl Into<String>, edits: Vec<Edit>) -> Help {
    Help::fix(message, edits, Applicability::Maybe)
}

/// An edit that means the same.
fn surely(message: impl Into<String>, edits: Vec<Edit>) -> Help {
    Help::fix(message, edits, Applicability::Machine)
}

/// The error about `span`: what isn't here, a word on that place, and how it is written.
fn says(message: impl Into<String>, span: Span, label: impl Into<String>, help: Vec<Help>) -> Found {
    Some(error(message, span, label, help))
}

/// The same for what no language has.
fn slip(message: impl Into<String>, span: Span, label: impl Into<String>, help: Vec<Help>) -> Found {
    let mut e = error(message, span, label, help);
    e.id = Some("S0100".into());
    Some(e)
}

fn error(message: impl Into<String>, span: Span, label: impl Into<String>, help: Vec<Help>) -> Box<ShadowError> {
    perr(message, span.start, DiagParts::default().id("S0102").span(span).label(label).help(help))
}
