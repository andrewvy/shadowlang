//! The lexer.
//!
//! It works on UTF-16 code units, so every position (and so every diagnostic)
//! has the line and column editors and the LSP expect.

use crate::foreign::texts;
use crate::surface::MAX_LEVELS;
use serde_json::{Map, json};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Label, Pos, ShadowError, Span};
use shadow_core::text::shows_nothing;
use std::ops::Range;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum T {
    Int,
    Text,
    Ident,
    Sym,
    /// Markup: `<tag` (v "" for a fragment `<>`).
    MOpen,
    /// Markup: an attribute name.
    MAttr,
    /// Markup: `>` or `/>` ending an opening tag.
    MEnd,
    /// Markup: text between tags.
    MText,
    /// Markup: `</tag>`.
    MClose,
    /// Text with `${expr}` parts: the text before the first `${` (the token covers `"...${`).
    TextStart,
    /// The text between a `}` and the next `${`.
    TextMid,
    /// The text after the last `}`, through the closing `"`.
    TextEnd,
    /// Raw text, `"""..."""`: no escapes, no `${`, and it may span lines.
    RawText,
    Eof,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Tok {
    pub t: T,
    pub v: String,
    /// The value of an Int token, `u64::MAX` for a larger one.
    pub num: u64,
    pub pos: Pos,
    pub end: Pos,
}

impl Tok {
    pub fn is_sym(&self, v: &str) -> bool {
        self.t == T::Sym && self.v == v
    }
    pub fn is_ident(&self, v: &str) -> bool {
        self.t == T::Ident && self.v == v
    }
    pub fn span(&self) -> Span {
        Span::new(self.pos, self.end)
    }
}

pub type PResult<T> = Result<T, Box<ShadowError>>;

pub fn perr(message: impl Into<String>, pos: Pos, parts: DiagParts) -> Box<ShadowError> {
    Box::new(ShadowError::new("parse", message, Some(pos), Map::new(), parts))
}

pub const SYMS: [&str; 34] = [
    "#[", "=>", "->", "==", "!=", "<=", ">=", "&&", "||", "|>", "++", "+", "-", "*", "/", "%", "<", ">", "=", "!", "(", ")", "{", "}", "[", "]", ",", ":", ";",
    ".", "|", "?", "_", "@",
];

/// Symbols other languages use: (symbol, what to write instead, why).
const FOREIGN_SYMS: [(&str, &str, &str); 5] = [
    ("===", "==", "`==` already compares by value"),
    ("!==", "!=", "`!=` already compares by value"),
    ("+=", "", "bindings are immutable; make a new one: `let x2 = x + 1;`"),
    ("-=", "", "bindings are immutable; make a new one: `let x2 = x - 1;`"),
    ("::", ".", "qualified names use `.`, as in `Shape.Circle`"),
];

/// Elements that never have children, so `<br>` needs no `/>`.
pub const MARKUP_VOID: [&str; 13] = ["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr"];

/// What `rel` can't say: it has browsers turn to another site early, which the policy of a page doesn't cover. That lets
/// the scripts it knows load others (`'strict-dynamic'`), and browsers take `prefetch` and `modulepreload` for that too.
pub const EARLY_LINKS: [&str; 5] = ["dns-prefetch", "preconnect", "prerender", "prefetch", "modulepreload"];

/// Whether the attribute `name` (in small letters) can't say `word`, for the same reason: `rel` none of [EARLY_LINKS], and
/// `as` not that a link preloads a script.
pub fn early(name: &str, word: &str) -> bool {
    let word = word.to_lowercase();
    match name {
        "rel" => EARLY_LINKS.contains(&word.as_str()),
        "as" => word == "script",
        _ => false,
    }
}

/// The first word of `says` that the attribute `name` can't say.
pub(crate) fn early_word<'a>(name: &str, says: &'a str) -> Option<&'a str> {
    let name = name.to_ascii_lowercase();
    says.split_ascii_whitespace().find(|word| early(&name, word))
}

const ENTITIES: [(&str, &str); 15] = [
    ("amp", "&"),
    ("lt", "<"),
    ("gt", ">"),
    ("quot", "\""),
    ("apos", "'"),
    ("nbsp", "\u{a0}"),
    ("copy", "\u{a9}"),
    ("middot", "\u{b7}"),
    ("mdash", "\u{2014}"),
    ("ndash", "\u{2013}"),
    ("hellip", "\u{2026}"),
    ("rarr", "\u{2192}"),
    ("larr", "\u{2190}"),
    ("times", "\u{d7}"),
    ("bull", "\u{2022}"),
];

/// `&amp;`, `&#39;` and the like. Unknown ones stay as written.
pub fn decode_entities(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    let mut copied = 0;
    while i < b.len() {
        if b[i] == b'&' {
            // &(#x[0-9a-fA-F]{1,6}|#[0-9]{1,7}|[a-zA-Z]+);
            let rest = &s[i + 1..];
            let (ent_len, decoded): (usize, Option<String>) = if let Some(h) = rest.strip_prefix("#x") {
                let n = h.bytes().take_while(|c| c.is_ascii_hexdigit()).count();
                if (1..=6).contains(&n) && h.as_bytes().get(n) == Some(&b';') {
                    let v = u32::from_str_radix(&h[..n], 16).unwrap_or(0);
                    (2 + n, Some(code_point(v)))
                } else {
                    (0, None)
                }
            } else if let Some(d) = rest.strip_prefix('#') {
                let n = d.bytes().take_while(u8::is_ascii_digit).count();
                if (1..=7).contains(&n) && d.as_bytes().get(n) == Some(&b';') {
                    let v: u32 = d[..n].parse().unwrap_or(0);
                    (1 + n, Some(code_point(v)))
                } else {
                    (0, None)
                }
            } else {
                let n = rest.bytes().take_while(u8::is_ascii_alphabetic).count();
                if n >= 1 && rest.as_bytes().get(n) == Some(&b';') {
                    let name = &rest[..n];
                    (n, Some(ENTITIES.iter().find(|(k, _)| *k == name).map(|(_, v)| v.to_string()).unwrap_or_default()))
                } else {
                    (0, None)
                }
            };
            if let Some(d) = decoded {
                let whole = &s[i..i + 1 + ent_len + 1];
                out.push_str(&s[copied..i]);
                // An empty decode means "keep as written" (unknown name, or out of range).
                out.push_str(if d.is_empty() { whole } else { &d });
                i += 1 + ent_len + 1;
                copied = i;
                continue;
            }
        }
        i += 1;
    }
    out.push_str(&s[copied..]);
    // Markup text is Text, so in NFC like every other literal.
    match shadow_core::text::normalize(&out) {
        std::borrow::Cow::Borrowed(_) => out,
        std::borrow::Cow::Owned(n) => n,
    }
}

fn code_point(n: u32) -> String {
    if n > 0 && n <= 0x10ffff {
        // String.fromCodePoint gives a lone surrogate for 0xD800..0xDFFF; Rust cannot hold one.
        char::from_u32(n).map(|c| c.to_string()).unwrap_or_else(|| "\u{fffd}".into())
    } else {
        String::new()
    }
}

/// Text between tags, with JSX's whitespace rule.
pub fn markup_text(raw: &str) -> String {
    if !raw.contains(['\r', '\n']) {
        return decode_entities(raw);
    }
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let lines: Vec<&str> = normalized.split('\n').collect();
    let mut kept: Vec<&str> = Vec::new();
    let last = lines.len() - 1;
    for (k, l) in lines.iter().enumerate() {
        let mut x: &str = l;
        if k > 0 {
            x = x.trim_start_matches([' ', '\t']);
        }
        if k < last {
            x = x.trim_end_matches([' ', '\t']);
        }
        if !x.is_empty() {
            kept.push(x);
        }
    }
    decode_entities(&kept.join(" "))
}

/// JavaScript's `\s`.
fn is_js_space(c: u16) -> bool {
    matches!(c, 0x09..=0x0d | 0x20 | 0xa0 | 0x1680 | 0x2000..=0x200a | 0x2028 | 0x2029 | 0x202f | 0x205f | 0x3000 | 0xfeff)
}

fn is_alpha(c: u16) -> bool {
    (b'A' as u16..=b'Z' as u16).contains(&c) || (b'a' as u16..=b'z' as u16).contains(&c)
}
fn is_digit(c: u16) -> bool {
    (b'0' as u16..=b'9' as u16).contains(&c)
}
fn ch(c: u16, b: u8) -> bool {
    c == b as u16
}

struct Lexer {
    src: Vec<u16>,
    /// This is what somebody typed at a prompt, which can begin with markup. A file can't.
    typed: bool,
    i: usize,
    line: u32,
    col: u32,
    toks: Vec<Tok>,
    /// `///` lines, in order: where each starts and its text after `///` (and one space).
    docs: Vec<(Pos, String)>,
    /// Where each comment is, the `///` lines too.
    comments: Vec<Span>,
    /// The lines that begin between two tokens of code, so that a comment can stand above them.
    lines: Vec<u32>,
    /// The `//` comments that read as if code went on in them: see [`Lexed::divisors`].
    divisors: Vec<DocLine>,
    /// Each character between tokens that nobody sees.
    hidden: Vec<(Pos, char)>,
    /// How many elements and texts with `${..}` parts are being read, each inside the one before.
    open: usize,
}

/// One `///` line: where it starts, and its text after `///` and one space.
#[derive(Debug, Clone, PartialEq)]
pub struct DocLine {
    pub pos: Pos,
    pub text: String,
}

impl Lexer {
    fn new(src: &str) -> Lexer {
        Lexer {
            src: src.encode_utf16().collect(),
            typed: false,
            i: 0,
            line: 1,
            col: 1,
            toks: vec![],
            docs: vec![],
            comments: vec![],
            lines: vec![1],
            divisors: vec![],
            hidden: vec![],
            open: 0,
        }
    }

    fn all(&mut self) -> PResult<()> {
        while self.i < self.src.len() {
            if self.markup_here() {
                self.element()?;
            } else {
                self.one()?;
            }
        }
        Ok(())
    }

    fn at(&self, j: usize) -> Option<u16> {
        self.src.get(j).copied()
    }
    fn c(&self) -> Option<u16> {
        self.at(self.i)
    }
    fn is(&self, j: usize, b: u8) -> bool {
        self.at(j) == Some(b as u16)
    }
    fn starts_with(&self, s: &str, j: usize) -> bool {
        // Compared unit by unit: no buffer per call (the lexer asks this for every symbol).
        s.encode_utf16().enumerate().all(|(i, u)| self.src.get(j + i) == Some(&u))
    }
    fn slice(&self, a: usize, b: usize) -> String {
        String::from_utf16_lossy(&self.src[a..b.min(self.src.len())])
    }
    fn index_of(&self, c: u8, from: usize) -> Option<usize> {
        (from..self.src.len()).find(|&j| self.src[j] == c as u16)
    }
    fn adv(&mut self, n: usize) {
        for _ in 0..n {
            if self.c() == Some(b'\n' as u16) {
                self.line += 1;
                self.col = 1;
            } else {
                self.col += 1;
            }
            self.i += 1;
        }
    }
    fn here(&self) -> Pos {
        Pos::new(self.line, self.col)
    }
    fn char_at(&self, j: usize) -> Option<char> {
        char::decode_utf16(self.src[j..].iter().copied()).next().and_then(Result::ok)
    }
    fn emit(&mut self, t: T, v: String, num: u64, pos: Pos, n: usize) {
        self.adv(n);
        let end = self.here();
        self.toks.push(Tok { t, v, num, pos, end });
    }
    fn push(&mut self, t: T, v: String, pos: Pos) {
        let end = self.here();
        self.toks.push(Tok { t, v, num: 0, pos, end });
    }

    /// Scan a text literal's characters from j up to its closing `"` or an unescaped `${`.
    /// Answers the text, where it stopped, and whether it stopped at `${`.
    /// The text comes back in NFC (see `shadow_core::text`), so a literal hashes the same
    /// whichever way its accents were typed.
    fn text_chunk(&self, mut j: usize) -> PResult<(String, usize, bool)> {
        let mut s: Vec<u16> = Vec::new();
        let done = |s: &[u16]| shadow_core::text::normalize(&String::from_utf16_lossy(s)).into_owned();
        while j < self.src.len() && !ch(self.src[j], b'"') && !ch(self.src[j], b'\n') {
            if ch(self.src[j], b'\\') {
                // JSON's escapes (the printer writes text as JSON does), plus `\u{1F600}`. Of the
                // others `\"`, `\\`, `\$`, `\'` and `\/` stand for the character.
                let mut n = 2;
                match self.at(j + 1) {
                    Some(e) if ch(e, b'n') => s.push(b'\n' as u16),
                    Some(e) if ch(e, b't') => s.push(b'\t' as u16),
                    Some(e) if ch(e, b'r') => s.push(b'\r' as u16),
                    Some(e) if ch(e, b'b') => s.push(0x08),
                    Some(e) if ch(e, b'f') => s.push(0x0c),
                    Some(e) if ch(e, b'u') => {
                        let (c, used) = self.unicode_escape(j)?;
                        s.extend_from_slice(&c);
                        n = used;
                    }
                    // A text ends on its line.
                    None | Some(0x0a) => return Ok((done(&s), j + 1, false)),
                    Some(e) if texts::ESCAPES.bytes().any(|b| ch(e, b)) => s.push(e),
                    // What nobody sees has an error of its own.
                    Some(e) if self.char_at(j + 1).is_some_and(shows_nothing) => s.push(e),
                    Some(_) => return Err(self.no_escape(j)),
                }
                j += n;
            } else if ch(self.src[j], b'$') && self.is(j + 1, b'{') {
                return Ok((done(&s), j, true));
            } else {
                s.push(self.src[j]);
                j += 1;
            }
        }
        Ok((done(&s), j, false))
    }

    /// The `\u` escape whose backslash is at j: `\u{` 1 to 6 hex digits `}` (a Unicode scalar
    /// value), or JSON's `\u` and 4 hex digits (one UTF-16 unit; a surrogate pair is two
    /// escapes). Answers the UTF-16 units and how many source units the escape took.
    fn unicode_escape(&self, j: usize) -> PResult<(Vec<u16>, usize)> {
        let hex = |k: usize| self.at(k).and_then(|c| char::from_u32(c as u32)).and_then(|c| c.to_digit(16));
        if self.is(j + 2, b'{') {
            let mut k = j + 3;
            let mut v: u32 = 0;
            while let Some(d) = hex(k) {
                v = v.saturating_mul(16).saturating_add(d);
                k += 1;
            }
            let digits = k - (j + 3);
            if (1..=6).contains(&digits)
                && self.is(k, b'}')
                && let Some(c) = char::from_u32(v)
            {
                return Ok((c.encode_utf16(&mut [0; 2]).to_vec(), k + 1 - j));
            }
            return Err(self.bad_escape(j, (k + 1 - j).min(12)));
        }
        let mut v: u32 = 0;
        for k in 0..4 {
            match hex(j + 2 + k) {
                Some(d) => v = v * 16 + d,
                None => return Err(self.bad_escape(j, 2 + k)),
            }
        }
        Ok((vec![v as u16], 6))
    }

    /// The error for a backslash at j, in a text, that starts no escape.
    fn no_escape(&self, j: usize) -> Box<ShadowError> {
        let end = (j..self.src.len()).find(|&k| ch(self.src[k], b'\n')).unwrap_or(self.src.len());
        let of = texts::no_escape(&self.slice(j, end));
        let at = |k: usize| Pos::new(self.line, self.col + (j + k - self.i) as u32);
        let edits = of.edits.into_iter().map(|(from, to, text)| Edit { span: Span::new(at(from), at(to)), text }).collect();
        perr(
            format!("invalid escape `{}` in text", self.slice(j, j + of.len)),
            at(0),
            DiagParts::default()
                .id("S0108")
                .span(Span::new(at(0), at(of.len)))
                .label("not an escape")
                .note("the escapes are `\\n`, `\\t`, `\\r`, `\\\"`, `\\\\`, `\\${` and `\\u{..}`; a raw text, `\"\"\"..\"\"\"`, takes a backslash as it is")
                .help(vec![Help::fix(of.help, edits, Applicability::Maybe)]),
        )
    }

    fn bad_escape(&self, j: usize, n: usize) -> Box<ShadowError> {
        let at = |k: usize| Pos::new(self.line, self.col + (k - self.i) as u32);
        perr(
            "invalid `\\u` escape in text",
            at(j),
            DiagParts::default()
                .id("S0108")
                .span(Span::new(at(j), at(j + n)))
                .label("not a Unicode escape")
                .help(vec![Help::msg("write a code point as `\\u{1F600}` (1 to 6 hex digits, not a surrogate), or `\\\\u` for a backslash and a `u`")]),
        )
    }

    /// Raw text at i: `"""` up to the next `"""`. A line break right after the opening quotes is
    /// dropped, and when the closing quotes sit on their own line, that line's indent is taken off
    /// every line, so the text can be indented with the code around it.
    fn raw_text(&mut self, pos: Pos) -> PResult<()> {
        let start = self.i + 3;
        let mut j = start;
        while j + 2 < self.src.len() && !(ch(self.src[j], b'"') && ch(self.src[j + 1], b'"') && ch(self.src[j + 2], b'"')) {
            j += 1;
        }
        if j + 2 >= self.src.len() {
            return Err(perr(
                "unterminated raw text",
                pos,
                DiagParts::default()
                    .id("S0103")
                    .span(Span::new(pos, Pos::new(pos.line, pos.col + 3)))
                    .label("this `\"\"\"` is never closed")
                    .help(vec![Help::msg("close the text with `\"\"\"`")]),
            ));
        }
        // A `"` right before the closing quotes belongs to the text: `""""a""""` is `"a"`.
        while j + 3 < self.src.len() && ch(self.src[j + 3], b'"') {
            j += 1;
        }
        let raw = self.slice(start, j).replace("\r\n", "\n");
        let text = shadow_core::text::normalize(&dedent(&raw)).into_owned();
        self.emit(T::RawText, text, 0, pos, j + 3 - self.i);
        Ok(())
    }

    fn unterminated_text(&self, pos: Pos) -> Box<ShadowError> {
        perr(
            "unterminated text literal",
            pos,
            DiagParts::default()
                .id("S0103")
                .span(Span::new(pos, Pos::new(pos.line, pos.col + 1)))
                .label("this `\"` is never closed")
                .help(vec![Help::msg("close the text with `\"` before the end of the line; write a line break as `\\n`")]),
        )
    }

    /// Read something that can hold more of its kind.
    fn inside(&mut self, read: impl FnOnce(&mut Lexer) -> PResult<()>) -> PResult<()> {
        if self.open >= MAX_LEVELS {
            let at = self.here();
            return Err(too_deep(Span::new(at, Pos::new(at.line, at.col + 1)), ONE_TOO_MANY));
        }
        self.open += 1;
        let r = read(self);
        self.open -= 1;
        r
    }

    /// A text literal at i (its `"` at pos). Plain text is one Text token. Text with `${expr}`
    /// parts is TextStart (the text before the first `${`), the expression's own tokens, then
    /// TextMid for the text between `}` and the next `${`, and TextEnd for the rest.
    fn text(&mut self, pos: Pos) -> PResult<()> {
        let (v, j, interp) = self.text_chunk(self.i + 1)?;
        if !interp {
            if j >= self.src.len() || ch(self.src[j], b'\n') {
                return Err(self.unterminated_text(pos));
            }
            self.emit(T::Text, v, 0, pos, j + 1 - self.i);
            return Ok(());
        }
        self.emit(T::TextStart, v, 0, pos, j + 2 - self.i);
        loop {
            // The expression, up to the `}` that closes this `${`.
            let open = Pos::new(self.line, self.col.saturating_sub(2));
            let mut depth = 0usize;
            loop {
                let Some(c) = self.c() else {
                    return Err(self.unclosed_interpolation(open));
                };
                if ch(c, b'\n') {
                    return Err(self.unclosed_interpolation(open));
                }
                if ch(c, b'}') && depth == 0 {
                    break;
                }
                if ch(c, b'{') {
                    depth += 1;
                } else if ch(c, b'}') {
                    depth -= 1;
                }
                if self.markup_here() {
                    self.element()?;
                } else {
                    self.inside(Self::one)?;
                }
            }
            let at = self.here();
            let (v, j, more) = self.text_chunk(self.i + 1)?;
            if more {
                self.emit(T::TextMid, v, 0, at, j + 2 - self.i);
                continue;
            }
            if j >= self.src.len() || ch(self.src[j], b'\n') {
                return Err(self.unterminated_text(pos));
            }
            self.emit(T::TextEnd, v, 0, at, j + 1 - self.i);
            return Ok(());
        }
    }

    fn unclosed_interpolation(&self, open: Pos) -> Box<ShadowError> {
        perr(
            "unclosed `${` in text",
            open,
            DiagParts::default()
                .id("S0103")
                .span(Span::new(open, Pos::new(open.line, open.col + 2)))
                .label("this `${` is never closed")
                .help(vec![Help::msg("close it with `}` before the end of the line; to write `${` itself, escape it as `\\${`")]),
        )
    }

    /// Refuses a line that stands around the versions of a conflict ([`crate::markers`]).
    fn marker(&self) -> PResult<()> {
        if self.col != 1 || crate::markers::sign_of(&self.slice(self.i, self.i + 8)).is_none() {
            return Ok(());
        }
        Err(crate::markers::still_there(self.here(), &self.slice(self.i, self.src.len())))
    }

    /// Lex one token (or skip whitespace or a comment) at i.
    fn one(&mut self) -> PResult<()> {
        self.marker()?;
        let c = self.c().unwrap_or(0);
        let pos = self.here();
        if ch(c, b' ') || ch(c, b'\t') || ch(c, b'\r') || ch(c, b'\n') {
            self.adv(1);
            if self.col == 1 {
                self.lines.push(self.line);
            }
            return Ok(());
        }
        if ch(c, b'/') && self.is(self.i + 1, b'/') {
            // `///` is a doc comment (kept); `//` and `////...` are notes (dropped).
            let doc = self.is(self.i + 2, b'/') && !self.is(self.i + 3, b'/');
            let start = self.i;
            while self.i < self.src.len() && !self.is(self.i, b'\n') {
                self.adv(1);
            }
            self.comments.push(Span::new(pos, self.here()));
            if doc {
                let mut text = self.slice(start + 3, self.i);
                if text.ends_with('\r') {
                    text.pop();
                }
                let text = text.strip_prefix(' ').map(str::to_string).unwrap_or(text);
                self.docs.push((pos, text));
            } else if self.toks.last().is_some_and(|t| t.end.line == pos.line && crate::foreign::may_be_divided(t))
                && let Some(text) = crate::foreign::divisor(&self.slice(start + 2, self.i))
            {
                self.divisors.push(DocLine { pos, text: text.into() });
            }
            return Ok(());
        }
        if is_digit(c) {
            let mut j = self.i;
            while j < self.src.len() && (is_digit(self.src[j]) || ch(self.src[j], b'_')) {
                j += 1;
            }
            let text = self.slice(self.i, j).replace('_', "");
            self.emit(T::Int, String::new(), text.parse().unwrap_or(u64::MAX), pos, j - self.i);
            return Ok(());
        }
        // `_name` is an ordinary name (conventionally unused); a lone `_` is the wildcard.
        if is_alpha(c) || (ch(c, b'_') && self.at(self.i + 1).is_some_and(is_alpha)) {
            let mut j = self.i;
            while j < self.src.len() && (is_alpha(self.src[j]) || is_digit(self.src[j]) || ch(self.src[j], b'_') || ch(self.src[j], b'\'')) {
                j += 1;
            }
            let v = self.slice(self.i, j);
            self.emit(T::Ident, v, 0, pos, j - self.i);
            return Ok(());
        }
        if ch(c, b'"') {
            if self.at(self.i + 1) == Some(b'"' as u16) && self.at(self.i + 2) == Some(b'"' as u16) {
                return self.raw_text(pos);
            }
            if self.toks.last().is_some_and(|t| t.t == T::Ident && t.end == pos)
                && let Some(e) = crate::foreign::raw_text(pos, self.toks.last(), &self.slice(self.i, self.src.len()))
            {
                return Err(e);
            }
            return self.text(pos);
        }
        if ch(c, b'\'') {
            // 'a' or 'hello': Text uses double quotes.
            let close = self.index_of(b'\'', self.i + 1);
            let nl = self.index_of(b'\n', self.i + 1);
            let ok = matches!(close, Some(cl) if nl.is_none_or(|n| cl < n));
            let one = Span::new(pos, Pos::new(pos.line, pos.col + 1));
            let help = if ok {
                let close = close.unwrap();
                let end = Pos::new(self.line, self.col + (close - self.i) as u32);
                Help::fix(
                    format!("use double quotes: `\"{}\"`", self.slice(self.i + 1, close)),
                    vec![Edit { span: one, text: "\"".into() }, Edit { span: Span::new(end, Pos::new(end.line, end.col + 1)), text: "\"".into() }],
                    Applicability::Machine,
                )
            } else {
                Help::msg("use double quotes: `\"text\"`")
            };
            return Err(perr(
                "text literals use double quotes",
                pos,
                DiagParts::default().id("S0102").span(one).label("`'` does not start a text literal").help(vec![help]),
            ));
        }
        if self.starts_with("/*", self.i)
            && let Some(e) = crate::foreign::character(pos, self.toks.last(), &self.slice(self.i, self.src.len()))
        {
            return Err(e);
        }
        if let Some((sym, use_, why)) = FOREIGN_SYMS.iter().find(|(s, _, _)| self.starts_with(s, self.i)) {
            let span = Span::new(pos, Pos::new(pos.line, pos.col + sym.len() as u32));
            let mut detail = Map::new();
            detail.insert("hint".into(), json!(why));
            let parts = DiagParts::default()
                .id("S0102")
                .span(span)
                .label(if use_.is_empty() { "not an operator here".to_string() } else { format!("use `{use_}`") })
                .note(*why)
                .help(if use_.is_empty() {
                    vec![]
                } else {
                    vec![Help::fix(format!("replace it with `{use_}`"), vec![Edit { span, text: use_.to_string() }], Applicability::Machine)]
                });
            return Err(Box::new(ShadowError::new("parse", format!("`{sym}` is not a Shadowlang operator"), Some(pos), detail, parts)));
        }
        let Some(sym) = SYMS.iter().find(|s| self.starts_with(s, self.i)) else {
            // What nobody sees is read over here, and refused with all others like it at the end.
            let whole = self.char_at(self.i);
            if let Some(c) = whole.filter(|c| shows_nothing(*c)) {
                self.hidden.push((pos, c));
                self.adv(c.len_utf16());
                return Ok(());
            }
            if let Some(e) = crate::foreign::character(pos, self.toks.last(), &self.slice(self.i, self.src.len())) {
                return Err(e);
            }
            let whole = self.char_at(self.i);
            return Err(unexpected(pos, whole.unwrap_or(char::REPLACEMENT_CHARACTER)));
        };
        self.emit(T::Sym, sym.to_string(), 0, pos, sym.len());
        Ok(())
    }

    // ---------- markup ----------

    fn markup_here(&self) -> bool {
        if !self.is(self.i, b'<') || !self.at(self.i + 1).is_some_and(|c| is_alpha(c) || ch(c, b'>')) {
            return false;
        }
        let Some(p) = self.toks.last() else { return self.typed };
        const AFTER: [&str; 10] = ["(", "[", "{", ",", "=", "=>", ";", ":", "==", "!="];
        (p.t == T::Sym && AFTER.contains(&p.v.as_str())) || (p.t == T::Ident && p.v == "else")
    }

    fn mfail(&self, pos: Pos, message: impl Into<String>, label: impl Into<String>, help: Vec<Help>) -> Box<ShadowError> {
        perr(message, pos, DiagParts::default().id("S0110").span(Span::new(pos, Pos::new(pos.line, pos.col + 1))).label(label).help(help))
    }

    /// The error for an attribute whose quoted text, `raw`, has a `${` at the byte `at`. `quote` is
    /// where its quote is.
    fn value_in_quotes(&self, raw: &str, at: usize, quote: Pos) -> Box<ShadowError> {
        let inside = |s: &str| Pos::new(quote.line, quote.col + 1).after(s);
        let end = raw[at..].find('}').map_or(at + 2, |n| at + n + 1);
        let span = Span::new(inside(&raw[..at]), inside(&raw[..end]));
        let name = self.toks.last().map_or("", |t| &t.v);
        let (say, text) = texts::attribute_value(name, raw);
        let close = inside(raw);
        let edits = text.map(|text| vec![Edit { span: Span::new(quote, Pos::new(close.line, close.col + 1)), text }]);
        let help = edits.map_or_else(|| Help::msg(&say), |edits| Help::fix(&say, edits, Applicability::Maybe));
        let parts = DiagParts::default().id("S0110").span(span).label("would stay as it is written").help(vec![help]);
        perr(format!("`{}` puts no value into an attribute's quoted text", &raw[at..end]), span.start, parts)
    }

    /// The error for `maxlength=3`, at its value.
    fn value_without_quotes(&self) -> Box<ShadowError> {
        const SAYS: &str = "an attribute value is quoted text or a `{value}`";
        const LABEL: &str = "expected `\"` or `{`";
        let pos = self.here();
        let word: String = char::decode_utf16(self.src[self.i..].iter().copied())
            .map_while(Result::ok)
            .take_while(|c| !c.is_whitespace() && !"\"'`<>={}".contains(*c))
            .collect();
        let rest = self.i + word.encode_utf16().count();
        let word = if self.is(rest, b'>') { word.strip_suffix('/').unwrap_or(&word) } else { &word };
        if word.is_empty() {
            return self.mfail(pos, SAYS, LABEL, vec![Help::msg("write `name=\"text\"` or `name={value}`")]);
        }
        let name = self.toks.last().map_or("", |t| &t.v);
        let span = Span::new(pos, pos.after(word));
        let (text, value) = (format!("\"{word}\""), format!("{{{word}}}"));
        // A name that the code has too is most likely that value.
        let is_named = self.toks.iter().rev().skip(1).any(|t| t.t == T::Ident && t.v == word);
        let (say, text) = if name.starts_with("on:") {
            (format!("write `{name}={value}`"), value)
        } else {
            (format!("write `{name}={text}`, or `{name}={value}` for a value"), if is_named { value } else { text })
        };
        let help = Help::fix(say, vec![Edit { span, text }], Applicability::Maybe);
        perr(SAYS, pos, DiagParts::default().id("S0110").span(span).label(LABEL).help(vec![help]))
    }

    fn name(&mut self, ok: impl Fn(u16) -> bool) -> String {
        let mut j = self.i;
        while j < self.src.len() && ok(self.src[j]) {
            j += 1;
        }
        let n = self.slice(self.i, j);
        self.adv(j - self.i);
        n
    }

    fn ws(&mut self) -> PResult<()> {
        while self.c().is_some_and(is_js_space) {
            self.adv(1);
        }
        self.marker()
    }

    fn hole(&mut self) -> PResult<()> {
        let pos = self.here();
        self.adv(1);
        self.push(T::Sym, "{".into(), pos);
        let mut depth = 0i32;
        while self.i < self.src.len() {
            if self.is(self.i, b'}') && depth == 0 {
                let p = self.here();
                self.adv(1);
                self.push(T::Sym, "}".into(), p);
                return Ok(());
            }
            if self.markup_here() {
                self.element()?;
                continue;
            }
            let n = self.toks.len();
            self.one()?;
            if self.toks.len() > n {
                let t = self.toks.last().unwrap();
                if t.t == T::Sym {
                    depth += if t.v == "{" {
                        1
                    } else if t.v == "}" {
                        -1
                    } else {
                        0
                    };
                }
            }
        }
        Ok(())
    }

    fn children(&mut self, tag: &str, open: Pos) -> PResult<()> {
        let mut text: Vec<u16> = Vec::new();
        let mut tpos = self.here();
        loop {
            self.marker()?;
            if self.i >= self.src.len() {
                let (m, h) = if tag.is_empty() {
                    ("`<>` is never closed".to_string(), "close it with `</>`".to_string())
                } else {
                    (format!("`<{tag}>` is never closed"), format!("close it with `</{tag}>`, or write `<{tag} />` if it has no children"))
                };
                return Err(self.mfail(open, m, "opened here", vec![Help::msg(h)]));
            }
            if self.starts_with("</", self.i) {
                self.flush(&mut text, tpos);
                let p = self.here();
                self.adv(2);
                let n = self.name(|c| is_alpha(c) || is_digit(c) || ch(c, b'-') || ch(c, b'.') || ch(c, b':'));
                self.ws()?;
                if !self.is(self.i, b'>') {
                    return Err(self.mfail(self.here(), "expected `>` to end the closing tag", "expected `>`", vec![]));
                }
                self.adv(1);
                self.push(T::MClose, n, p);
                return Ok(());
            }
            if self.is(self.i, b'<') && self.at(self.i + 1).is_some_and(|c| is_alpha(c) || ch(c, b'>')) {
                self.flush(&mut text, tpos);
                self.element()?;
                continue;
            }
            if self.is(self.i, b'{') {
                self.flush(&mut text, tpos);
                self.hole()?;
                continue;
            }
            if self.is(self.i, b'}') {
                return Err(self.mfail(self.here(), "a `}` in markup text", "this closes nothing", vec![Help::msg("write it as text: `{\"}\"}`")]));
            }
            if text.is_empty() {
                tpos = self.here();
            }
            text.push(self.src[self.i]);
            self.adv(1);
        }
    }

    fn flush(&mut self, text: &mut Vec<u16>, tpos: Pos) {
        let v = markup_text(&String::from_utf16_lossy(text));
        if !v.is_empty() {
            let end = self.here();
            self.toks.push(Tok { t: T::MText, v, num: 0, pos: tpos, end });
        }
        text.clear();
    }

    fn element(&mut self) -> PResult<()> {
        self.inside(Self::element_inner)
    }

    fn element_inner(&mut self) -> PResult<()> {
        let pos = self.here();
        self.adv(1);
        if self.is(self.i, b'>') {
            self.adv(1);
            self.push(T::MOpen, String::new(), pos);
            return self.children("", pos);
        }
        let tag = self.name(|c| is_alpha(c) || is_digit(c) || ch(c, b'-') || ch(c, b'.'));
        self.push(T::MOpen, tag.clone(), pos);
        loop {
            self.ws()?;
            if self.starts_with("/>", self.i) {
                let p = self.here();
                self.adv(2);
                self.push(T::MEnd, "/>".into(), p);
                return Ok(());
            }
            if self.is(self.i, b'>') {
                let p = self.here();
                self.adv(1);
                self.push(T::MEnd, ">".into(), p);
                if MARKUP_VOID.contains(&tag.as_str()) {
                    return Ok(());
                }
                return self.children(&tag, pos);
            }
            if self.c().is_some_and(|c| is_alpha(c) || ch(c, b'_') || ch(c, b':')) {
                let p = self.here();
                let n = self.name(|c| is_alpha(c) || is_digit(c) || ch(c, b'_') || ch(c, b':') || ch(c, b'.') || ch(c, b'-'));
                self.push(T::MAttr, n, p);
                self.ws()?;
                if !self.is(self.i, b'=') {
                    continue;
                }
                self.adv(1);
                self.ws()?;
                let q = self.c();
                if q == Some(b'"' as u16) || q == Some(b'\'' as u16) {
                    let q = q.unwrap() as u8;
                    let vp = self.here();
                    let Some(close) = self.index_of(q, self.i + 1) else {
                        return Err(self.mfail(vp, "this attribute value is never closed", format!("this `{}` is never closed", q as char), vec![]));
                    };
                    let raw = self.slice(self.i + 1, close);
                    if let Some(at) = raw.find("${") {
                        return Err(self.value_in_quotes(&raw, at, vp));
                    }
                    let v = decode_entities(&raw);
                    self.adv(close + 1 - self.i);
                    let end = self.here();
                    self.toks.push(Tok { t: T::Text, v, num: 0, pos: vp, end });
                } else if q == Some(b'{' as u16) {
                    self.hole()?;
                } else {
                    return Err(self.value_without_quotes());
                }
                continue;
            }
            if self.i >= self.src.len() {
                return Err(self.mfail(pos, format!("`<{tag}` is never finished"), "this tag has no `>`", vec![]));
            }
            if self.is(self.i, b'{') {
                return Err(self.mfail(
                    self.here(),
                    "attributes are written one by one",
                    "not an attribute",
                    vec![Help::msg("write `name={value}` for each attribute")],
                ));
            }
            let c = String::from_utf16_lossy(&[self.src[self.i]]);
            return Err(self.mfail(
                self.here(),
                format!("unexpected `{c}` in the `<{tag}>` tag"),
                "not part of an attribute",
                vec![Help::msg("attributes look like `class=\"note\"`, `href={url}` or `disabled`")],
            ));
        }
    }
}

pub fn lex(src: &str) -> PResult<Vec<Tok>> {
    Ok(lex_with_docs(src)?.toks)
}

/// What code says however it is laid out: its tokens, so neither its lines and comments nor the
/// comma at the end of a list that takes several lines. An approval holds a hash of it, so the
/// same code has to give the same from version to version, and no other code may. The length of
/// each says where a text ends, whatever stands in it.
pub fn fingerprint(src: &str) -> String {
    let Ok(toks) = lex(src) else { return src.split_whitespace().collect::<Vec<_>>().join(" ") };
    said(&toks).map(|t| format!("{:?}:{}:{}:{}", t.t, t.v.len(), t.v, t.num)).collect::<Vec<_>>().join(" ")
}

/// The tokens that say something, as [`fingerprint`] has it.
fn said(toks: &[Tok]) -> impl Iterator<Item = &Tok> {
    let is = |t: Option<&Tok>, those: &[&str]| t.is_some_and(|t| t.t == T::Sym && those.contains(&&*t.v));
    toks.iter().enumerate().filter(move |(i, t)| !(is(Some(t), &[","]) && is(toks.get(i + 1), &[")", "]", "}"]))).map(|(_, t)| t)
}

/// Does code say what it did before, but for new names of the definitions that it uses? `was` gives the
/// name that one of these had. How it is laid out doesn't matter, as in [`fingerprint`].
pub fn same_but_names<'n>(before: &str, after: &str, was: &dyn Fn(&str) -> Option<&'n str>) -> bool {
    let (Ok(before), Ok(after)) = (lex(before), lex(after)) else { return false };
    let (before, after) = (words(&before), words(&after));
    // A field or a variant may stand behind the name of a definition.
    let renamed = |old: &str, new: &str| {
        let ends = new.match_indices('.').map(|(at, _)| at).chain([new.len()]);
        ends.into_iter().any(|at| was(&new[..at]).is_some_and(|name| old.strip_prefix(name) == Some(&new[at..])))
    };
    let same = |((a, old), (b, new)): (&(&Tok, String), &(&Tok, String))| a.t == b.t && a.num == b.num && (old == new || a.t == T::Ident && renamed(old, new));
    before.len() == after.len() && before.iter().zip(&after).all(same)
}

/// The tokens that say something, with a dotted name as one: each with its text.
fn words(toks: &[Tok]) -> Vec<(&Tok, String)> {
    let mut out: Vec<(&Tok, String)> = vec![];
    let mut toks = said(toks).peekable();
    while let Some(t) = toks.next() {
        let mut text = t.v.clone();
        while t.t == T::Ident && toks.next_if(|t| t.is_sym(".")).is_some() {
            text.push('.');
            text.extend(toks.next_if(|t| t.t == T::Ident).map(|t| t.v.as_str()));
        }
        out.push((t, text));
    }
    out
}

fn unexpected(pos: Pos, c: char) -> Box<ShadowError> {
    let span = Span::new(pos, Pos::new(pos.line, pos.col + c.len_utf16() as u32));
    let parts = DiagParts::default().id("S0101").span(span);
    if c.is_whitespace() {
        let help = Help::fix("write a plain space", vec![Edit { span, text: " ".into() }], Applicability::Machine);
        return perr(format!("code can't have this space, which is U+{:04X}", c as u32), pos, parts.label("not a plain space").help(vec![help]));
    }
    perr(format!("unexpected character `{c}`"), pos, parts.label("not part of the language"))
}

/// What the lexer reads.
pub struct Lexed {
    pub toks: Vec<Tok>,
    /// The `///` lines.
    pub docs: Vec<DocLine>,
    /// The `//` comments that stand after a value on its line and read as what that is divided by,
    /// as in `n // 2;`: where each starts, and its text.
    pub divisors: Vec<DocLine>,
}

/// The tokens, and those of the comments that say something.
pub fn lex_with_docs(src: &str) -> PResult<Lexed> {
    lexed(Lexer::new(src), src)
}

/// Lex what somebody typed at a prompt: a file, or statements of a block.
pub fn lex_typed(src: &str) -> PResult<Lexed> {
    lexed(Lexer { typed: true, ..Lexer::new(src) }, src)
}

fn lexed(mut l: Lexer, src: &str) -> PResult<Lexed> {
    let read = l.all();
    let here = l.here();
    crate::unseen::check(src, &l.toks, &l.comments, &l.hidden, read.is_err().then_some(here))?;
    // One that belongs to a character that is seen, as in `1` and what makes it a key.
    if let Some(&(pos, c)) = l.hidden.first() {
        return Err(unexpected(pos, c));
    }
    read?;
    l.toks.push(Tok { t: T::Eof, v: String::new(), num: 0, pos: here, end: here });
    let docs = l.docs.into_iter().map(|(pos, text)| DocLine { pos, text }).collect();
    Ok(Lexed { toks: l.toks, docs, divisors: l.divisors })
}

/// Where the comments are, as far as the source can be read.
pub fn comments(src: &str) -> Vec<Span> {
    let mut l = Lexer::new(src);
    let _ = l.all();
    l.comments
}

/// How code stands in its text.
pub(crate) struct Laid {
    pub(crate) toks: Vec<Tok>,
    /// The bytes of each token.
    pub(crate) at: Vec<Range<usize>>,
    /// The bytes of each comment.
    pub(crate) comments: Vec<Range<usize>>,
    /// The lines that a comment can stand above.
    pub(crate) lines: Vec<u32>,
}

/// How code stands in its text, if it can be read.
pub(crate) fn laid(src: &str) -> Option<Laid> {
    let mut l = Lexer::new(src);
    l.all().ok()?;
    let comments = places(src, l.comments.iter().map(|c| (c.start, c.end.unwrap_or(c.start))));
    Some(Laid { at: places(src, l.toks.iter().map(|t| (t.pos, t.end))), toks: l.toks, comments, lines: l.lines })
}

/// The bytes between these places, which are in the order of the text. Columns count UTF-16 units.
pub(crate) fn places(text: &str, of: impl Iterator<Item = (Pos, Pos)>) -> Vec<Range<usize>> {
    let mut rest = text.char_indices().peekable();
    let (mut line, mut col) = (1, 1);
    let mut byte = |at: Pos| {
        while (line, col) < (at.line, at.col)
            && let Some((_, c)) = rest.next()
        {
            (line, col) = if c == '\n' { (line + 1, 1) } else { (line, col + c.len_utf16() as u32) };
        }
        rest.peek().map_or(text.len(), |(i, _)| *i)
    };
    of.map(|(from, to)| byte(from)..byte(to)).collect()
}

/// The label where one construct more is inside others than code may nest.
pub const ONE_TOO_MANY: &str = "one level too many";

/// Code that nests more than [`MAX_LEVELS`] levels.
pub fn too_deep(span: Span, label: impl Into<String>) -> Box<ShadowError> {
    perr(
        format!("code nested more than {MAX_LEVELS} levels deep"),
        span.start,
        DiagParts::default()
            .id("S0109")
            .span(span)
            .label(label)
            .note("a statement holds the rest of its block, and an operator the chain before it, so each of them is a level")
            .help(vec![Help::msg("move part of this into a function of its own")]),
    )
}

fn closer(open: &str) -> &'static str {
    match open {
        "(" => ")",
        "{" => "}",
        _ => "]",
    }
}

/// Check that brackets balance before parsing, so an unclosed `{` is reported where it opens.
/// One of them may stand in one of the `divisors`.
pub fn check_delimiters(toks: &[Tok], divisors: &[DocLine]) -> PResult<()> {
    let hidden = |from: Pos, to: Pos| divisors.iter().find(|c| from <= c.pos && c.pos < to && crate::foreign::unbalanced(&c.text));
    let mut stack: Vec<&Tok> = Vec::new();
    for t in toks {
        if t.t != T::Sym {
            continue;
        }
        if matches!(t.v.as_str(), "(" | "{" | "[" | "#[") {
            stack.push(t);
        } else if matches!(t.v.as_str(), ")" | "}" | "]") {
            let Some(open) = stack.pop() else {
                if let Some(c) = hidden(Pos::new(1, 1), t.pos) {
                    return Err(crate::foreign::division(c.pos));
                }
                return Err(perr(
                    format!("unexpected closing delimiter `{}`", t.v),
                    t.pos,
                    DiagParts::default().id("S0104").span(t.span()).label("nothing opened here closes with this").help(vec![Help::fix(
                        format!("remove the extra `{}`", t.v),
                        vec![Edit { span: t.span(), text: String::new() }],
                        Applicability::Maybe,
                    )]),
                ));
            };
            if closer(&open.v) != t.v {
                if let Some(c) = hidden(open.pos, t.pos) {
                    return Err(crate::foreign::division(c.pos));
                }
                return Err(perr(
                    format!("mismatched closing delimiter: `{}`", t.v),
                    t.pos,
                    DiagParts::default()
                        .id("S0104")
                        .span(t.span())
                        .label(format!("expected `{}` to close this `{}`", closer(&open.v), open.v))
                        .labels(vec![Label { span: open.span(), message: "unclosed delimiter".into() }]),
                ));
            }
        }
    }
    if let Some(open) = stack.pop() {
        if let Some(c) = hidden(open.pos, Pos::new(u32::MAX, 1)) {
            return Err(crate::foreign::division(c.pos));
        }
        let start = stack.len().saturating_sub(2);
        let labels = stack[start..].iter().map(|o| Label { span: o.span(), message: "inside this one, also unclosed".into() }).collect();
        return Err(perr(
            format!("unclosed delimiter `{}`", open.v),
            open.pos,
            DiagParts::default()
                .id("S0104")
                .span(open.span())
                .label(format!("this `{}` is never closed", open.v))
                .labels(labels)
                .help(vec![Help::msg(format!("add `{}` where this block, call or list ends", closer(&open.v)))]),
        ));
    }
    Ok(())
}

/// Raw text's layout: drop a line break right after the opening quotes, and when the last line
/// holds only spaces or tabs (the closing quotes' own line), drop it and take its indent off
/// every line.
pub fn dedent(raw: &str) -> String {
    let body = raw.strip_prefix('\n').unwrap_or(raw);
    let Some(cut) = body.rfind('\n') else { return body.to_string() };
    let last = &body[cut + 1..];
    if !last.chars().all(|c| c == ' ' || c == '\t') {
        return body.to_string();
    }
    body[..cut].split('\n').map(|l| l.strip_prefix(last).unwrap_or(l.trim_start_matches([' ', '\t']))).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entities() {
        assert_eq!(decode_entities("a &amp; b &#65;&#x42; &nope; &zz"), "a & b AB &nope; &zz");
        assert_eq!(markup_text("\n    Hi\n    there  \n  "), "Hi there");
    }

    #[test]
    fn columns_count_utf16_units() {
        let toks = lex("\"😀\" x").unwrap();
        assert_eq!(toks[1].pos, Pos::new(1, 6));
    }
}
