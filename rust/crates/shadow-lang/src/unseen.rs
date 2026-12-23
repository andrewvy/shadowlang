//! Characters that nobody sees. Some turn the text around them, so that code reads differently
//! from what it does, and with any of them two texts that look the same can differ. So source
//! can't hold one as it is: a text has it written out, as in `"\u{202e}"`.

use crate::lexer::{PResult, T, Tok, perr};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Pos, Span};
use shadow_core::text::{escape, unseen};

/// One fix writes out as many.
const AT_ONCE: usize = 100;

/// What a character is in.
#[derive(Clone, Copy)]
enum Place {
    Text,
    RawText,
    /// Between tags.
    Markup,
    Attribute,
    Comment,
    Code,
    /// The lexer didn't get to the end of it.
    Unread,
}

/// Whether some editors start a new line at `c`.
fn ends_line(c: char) -> bool {
    matches!(c, '\u{b}' | '\u{c}' | '\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}

/// What a reader has to know about `c`, which is at the very start if `first`.
fn about(c: char, first: bool) -> String {
    let what = match c {
        '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}' => ", which turns the text around it",
        '\u{feff}' if first => ", which some editors put at the start of a file",
        c if ends_line(c) => ", where some editors start a new line",
        c if c.is_control() => ", a control character",
        _ => "",
    };
    format!("here is U+{:04X}{what}", c as u32)
}

/// What to write in place of `c`. None: only whoever wrote it can say.
fn instead(c: char, place: Place) -> Option<String> {
    Some(match place {
        Place::Text => escape(c),
        // Between tags it is the end of a line, and nothing writes a NUL out.
        Place::Markup if c == '\r' => "\n".into(),
        Place::Markup | Place::Attribute if c == '\0' => String::new(),
        Place::Markup | Place::Attribute => format!("&#x{:x};", c as u32),
        Place::Code if ends_line(c) => "\n".into(),
        Place::Comment if ends_line(c) => " ".into(),
        Place::Code | Place::Comment => String::new(),
        Place::RawText | Place::Unread => return None,
    })
}

/// Refuses source with a character in it that nobody sees. The lexer read `toks` and `comments`,
/// met the `hidden` ones between tokens, and if it couldn't read on, it stopped at `stuck`.
pub(crate) fn check(src: &str, toks: &[Tok], comments: &[Span], hidden: &[(Pos, char)], stuck: Option<Pos>) -> PResult<()> {
    let place = |at: Pos| {
        let i = toks.partition_point(|t| t.end <= at);
        let Some(tok) = toks.get(i).filter(|t| t.pos <= at) else {
            let comment = comments.get(comments.partition_point(|c| c.end.is_some_and(|end| end <= at)));
            return match stuck {
                _ if comment.is_some_and(|c| c.start <= at) => Place::Comment,
                Some(stuck) if stuck != at && hidden.binary_search_by_key(&at, |h| h.0).is_err() => Place::Unread,
                _ => Place::Code,
            };
        };
        match tok.t {
            T::Text if i > 0 && toks[i - 1].t == T::MAttr => Place::Attribute,
            T::Text | T::TextStart | T::TextMid | T::TextEnd => Place::Text,
            T::RawText => Place::RawText,
            T::MText => Place::Markup,
            _ => Place::Code,
        }
    };
    let (mut at, mut read) = (Pos::new(1, 1), 0);
    let mut first = None;
    let mut edits = vec![];
    for (i, c) in unseen(src) {
        for before in src[read..i].chars() {
            at = if before == '\n' { Pos::new(at.line + 1, 1) } else { Pos::new(at.line, at.col + before.len_utf16() as u32) };
        }
        read = i;
        if first.is_none() {
            // What else is wrong before it comes first.
            if stuck.is_some_and(|stuck| stuck < at) {
                return Ok(());
            }
            first = Some((i, c, at, place(at)));
        }
        if edits.len() < AT_ONCE
            && let Some(mut text) = instead(c, place(at))
        {
            // After a backslash that stands for nothing else, this one is the escape's.
            if text.starts_with('\\') && src[..i].bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1 {
                text.remove(0);
            }
            edits.push(Edit { span: Span::new(at, Pos::new(at.line, at.col + c.len_utf16() as u32)), text });
        }
    }
    let Some((i, c, at, place)) = first else { return Ok(()) };
    let written = instead(c, place);
    let how = match written.as_deref() {
        Some(text) if !text.trim().is_empty() => format!("write it as `{text}`"),
        Some(_) => "leave it out".into(),
        None if matches!(place, Place::RawText) => {
            format!("raw text has no way to write it: leave it out, or write the text as `\"..\"` with `{}` in it", escape(c))
        }
        None => format!("leave it out, or write it as `{}` in a text", escape(c)),
    };
    // What it can't write out itself it says nothing of: that comes when these are gone.
    let others = edits.len() - usize::from(written.is_some());
    let them = if others == 1 { "fix the other one like it".to_string() } else { format!("fix the {others} others like it") };
    let help = match (written, others) {
        (Some(_), 0) => vec![Help::fix(how, edits, Applicability::Machine)],
        (Some(_), _) => vec![Help::fix(format!("{how}, and {them}"), edits, Applicability::Machine)],
        (None, 0) => vec![Help::msg(how)],
        (None, _) => vec![Help::msg(how), Help::fix(them, edits, Applicability::Machine)],
    };
    Err(perr(
        "a character that nobody sees",
        at,
        DiagParts::default().id("S0113").span(Span::new(at, Pos::new(at.line, at.col + c.len_utf16() as u32))).label(about(c, i == 0)).help(help),
    ))
}
