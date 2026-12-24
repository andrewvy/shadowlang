//! What people write in texts and in markup who know other languages.

use crate::lexer::decode_entities;

/// What may follow a backslash in a text, but for `u`: JSON's escapes, `\$` and `\'`.
pub(crate) const ESCAPES: &str = "\"\\$'/nrtbf";

/// How many escapes of one text are put right at once.
const MOST: usize = 100;

/// What a backslash that starts no escape was probably meant as.
enum Meant {
    /// `\x1b`, `\033` and `\e[`: a character, by its number.
    Point(u32),
    /// `\(name)`, which puts a value in elsewhere.
    Value,
    /// `\{`.
    Brace,
    /// `\d` in a pattern, or `C:\dir`.
    Backslash,
}

/// What the backslash at the start of `rest` is meant as, and how long that is.
fn meant(rest: &str) -> (Meant, usize) {
    let number = |from: usize, most: usize, radix: u32| {
        let n = rest[from..].bytes().take(most).take_while(|b| (*b as char).is_digit(radix)).count();
        (u32::from_str_radix(&rest[from..from + n], radix).unwrap_or(0), n)
    };
    let two = 1 + rest[1..].chars().next().map_or(0, char::len_utf8);
    match rest.as_bytes().get(1) {
        Some(b'x') if number(2, 2, 16).1 == 2 => (Meant::Point(number(2, 2, 16).0), 4),
        Some(b'0') => (Meant::Point(number(1, 3, 8).0), 1 + number(1, 3, 8).1),
        Some(b'e') if rest[2..].starts_with('[') => (Meant::Point(0x1b), 2),
        Some(b'(') => value(rest).map_or((Meant::Backslash, 2), |len| (Meant::Value, len)),
        Some(b'{' | b'}') => (Meant::Brace, 2),
        _ => (Meant::Backslash, two),
    }
}

/// How long the `\(..)` at the start of `rest` is, if there is code in it. A pattern that has
/// parentheses as text has a backslash before both.
fn value(rest: &str) -> Option<usize> {
    let mut open = 0;
    for (i, c) in rest.char_indices().skip(1) {
        match c {
            '(' => open += 1,
            ')' if open == 1 => return rest[2..].starts_with(|c: char| c.is_ascii_alphabetic()).then_some(i + 1),
            ')' => open -= 1,
            '"' | '\\' => return None,
            _ => {}
        }
    }
    None
}

/// What to say of a backslash that starts no escape.
pub(crate) struct NoEscape {
    /// How long it is with what it is about, in UTF-16.
    pub len: usize,
    pub help: String,
    /// What to write instead, counted from the backslash.
    pub edits: Edits,
}

/// What to say of the backslash at the start of `rest`, which starts no escape. `rest` goes on to
/// the end of the line.
pub(crate) fn no_escape(rest: &str) -> NoEscape {
    let units = |s: &str| s.encode_utf16().count();
    let (first, len) = meant(rest);
    let help = match &first {
        Meant::Point(n) => format!("a character is written by its number as `\\u{{{n:X}}}`"),
        Meant::Value => format!("a value goes into a text as `${{{}}}`", &rest[2..len - 1]),
        Meant::Brace => "a brace needs no backslash".into(),
        Meant::Backslash => format!("write `\\{}` for a backslash and `{}`", &rest[..len], &rest[1..len]),
    };
    // Those of its kind in this text, so that a pattern is put right at once.
    let mut edits = vec![];
    let (mut left, mut start) = (rest, 0);
    while let Some(c) = left.chars().next().filter(|c| *c != '"' && edits.len() < MOST) {
        let next = if c == '\\' { left[1..].chars().next() } else { None };
        let len = match next {
            None => c.len_utf8(),
            Some(n) if ESCAPES.contains(n) || n == 'u' => 2,
            Some(_) => {
                let (this, len) = meant(left);
                let end = start + units(&left[..len]);
                match (&first, this) {
                    (Meant::Point(_), Meant::Point(n)) => edits.push((start, end, format!("\\u{{{n:X}}}"))),
                    (Meant::Value, Meant::Value) => edits.extend([(start, start + 2, "${".into()), (end - 1, end, "}".into())]),
                    (Meant::Brace, Meant::Brace) => edits.push((start, start + 1, String::new())),
                    (Meant::Backslash, Meant::Backslash) => edits.push((start, start, "\\".into())),
                    _ => {}
                }
                len
            }
        };
        start += units(&left[..len]);
        left = &left[len..];
    }
    NoEscape { len: units(&rest[..len]), help, edits }
}

/// Edits of a text: from .. to, counted in UTF-16, and what goes there.
type Edits = Vec<(usize, usize, String)>;

/// Where the values stand in a text that has them in braces, `n {x}`, and what to write there. A
/// brace that stands for itself is `{{`. None if it isn't clear what is a value, or if one says how
/// it is written, as in `{x:.2f}`.
pub(crate) fn in_braces(text: &str) -> Option<Edits> {
    let units: Vec<u16> = text.encode_utf16().collect();
    let is = |i: usize, c: char| units.get(i) == Some(&(c as u16));
    let (mut edits, mut i) = (vec![], 0);
    while i < units.len() {
        if is(i, '$') && is(i + 1, '{') {
            return None;
        }
        if is(i, '{') && is(i + 1, '{') || is(i, '}') && is(i + 1, '}') {
            edits.push((i, i + 1, String::new()));
            i += 2;
        } else if is(i, '{') {
            let inside = units[i + 1..].iter().position(|c| *c == '}' as u16)?;
            let value = String::from_utf16(&units[i + 1..i + 1 + inside]).ok()?;
            if value.trim().is_empty() || value.contains(['{', ':', '!', '=', '"', '\'']) {
                return None;
            }
            edits.push((i, i, "$".into()));
            i += inside + 2;
        } else {
            i += 1;
        }
    }
    Some(edits)
}

/// The same for `n $x`.
pub(crate) fn marked(text: &str) -> Option<Edits> {
    let (mut edits, mut at) = (vec![], 0);
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let name = rest.strip_prefix('$').map_or("", |r| &r[..r.find(|c: char| !c.is_ascii_alphanumeric() && c != '_').unwrap_or(r.len())]);
        if name.starts_with(|c: char| c.is_ascii_alphabetic()) {
            edits.push((at, at + 1 + name.len(), format!("${{{name}}}")));
            rest = &rest[1 + name.len()..];
            at += 1 + name.len();
        } else if rest.starts_with("$$") {
            return None;
        } else {
            rest = &rest[c.len_utf8()..];
            at += c.len_utf16();
        }
    }
    Some(edits)
}

/// How the attribute `name` is written so that the values in its quoted `text`, `${..}`, are put
/// in: what to say, and what to write in place of the text and its quotes.
pub(crate) fn attribute_value(name: &str, text: &str) -> (String, Option<String>) {
    let value = |s: &str| s.strip_prefix("${").and_then(|v| Some(v[..v.find('}')?].to_string()));
    let first = text.find("${").and_then(|at| value(&text[at..]));
    if let Some(only) = first.as_ref().filter(|v| v.len() + 3 == text.len()) {
        return (format!("write it without the quotes: `{name}={{{only}}}`"), Some(format!("{{{only}}}")));
    }
    let say = format!("put the text in braces, as in `{name}={{\"..${{{}}}..\"}}`", first.as_deref().unwrap_or("value"));
    (say, as_code(text).map(|t| format!("{{{t}}}")))
}

/// An attribute's quoted text as a text in code. None if one of its values isn't whole.
fn as_code(text: &str) -> Option<String> {
    let plain = |s: &str| decode_entities(s).replace('\\', "\\\\").replace('"', "\\\"");
    let (mut out, mut rest) = (String::new(), text);
    while let Some(at) = rest.find("${") {
        let end = at + rest[at..].find('}')? + 1;
        out += &plain(&rest[..at]);
        out += &rest[at..end];
        if rest[at + 2..end].contains('{') {
            return None;
        }
        rest = &rest[end..];
    }
    Some(format!("\"{out}{}\"", plain(rest))).filter(|t| !t.contains('\n'))
}

/// SVG's attributes of more than one word, which scripts and other templates write as one.
const DASHED: &[&str] = &[
    "alignment-baseline",
    "baseline-shift",
    "clip-path",
    "clip-rule",
    "color-interpolation",
    "color-interpolation-filters",
    "dominant-baseline",
    "fill-opacity",
    "fill-rule",
    "flood-color",
    "flood-opacity",
    "font-family",
    "font-size",
    "font-size-adjust",
    "font-stretch",
    "font-style",
    "font-variant",
    "font-weight",
    "image-rendering",
    "letter-spacing",
    "lighting-color",
    "marker-end",
    "marker-mid",
    "marker-start",
    "paint-order",
    "pointer-events",
    "shape-rendering",
    "stop-color",
    "stop-opacity",
    "stroke-dasharray",
    "stroke-dashoffset",
    "stroke-linecap",
    "stroke-linejoin",
    "stroke-miterlimit",
    "stroke-opacity",
    "stroke-width",
    "text-anchor",
    "text-decoration",
    "text-rendering",
    "transform-origin",
    "unicode-bidi",
    "vector-effect",
    "word-spacing",
    "writing-mode",
];

/// What HTML calls an attribute that has another name in a page's script or in other templates.
/// Capital letters alone make no difference: `tabIndex` is `tabindex`.
pub(crate) fn attribute(name: &str) -> Option<String> {
    Some(match name {
        "className" => "class".into(),
        "htmlFor" => "for".into(),
        "acceptCharset" => "accept-charset".into(),
        "defaultValue" => "value".into(),
        "defaultChecked" => "checked".into(),
        _ => {
            let capital = |rest: &str| rest.starts_with(|c: char| c.is_ascii_uppercase());
            let dashed: String = name.chars().flat_map(|c| c.is_ascii_uppercase().then_some('-').into_iter().chain([c.to_ascii_lowercase()])).collect();
            match name {
                _ if name.strip_prefix("aria").is_some_and(capital) => format!("aria-{}", name["aria".len()..].to_ascii_lowercase()),
                _ if name.strip_prefix("data").is_some_and(capital) => dashed,
                _ if dashed != name && DASHED.contains(&dashed.as_str()) => dashed,
                _ => return None,
            }
        }
    })
}
