//! A conflict in a file: the lines that several sides have for one spot, one version below the
//! other, between lines that editors know and have buttons for.
//!
//! Code can't have such a line, so a file in which something is still to decide can't be saved.

use crate::both::Part;
use crate::lexer::{T, lex, perr};
use shadow_core::error::{DiagParts, Help, Pos, ShadowError, Span};

/// What such a line begins with: before the first version, before what was there, before every other
/// version, and after the last one.
const SIGNS: [char; 4] = ['<', '|', '=', '>'];

/// How often it has its sign.
const LONG: usize = 7;

/// Characters of a line that say whose a version is, at most.
const SAID: usize = 100;

fn sign(sign: char) -> String {
    sign.to_string().repeat(LONG)
}

/// The sign of the line that a text begins with, if that stands around the versions of a conflict.
pub fn sign_of(text: &str) -> Option<char> {
    let sign = SIGNS.into_iter().find(|sign| text.starts_with(*sign))?;
    let rest = text.trim_start_matches(sign);
    (text.len() - rest.len() == LONG && (rest.is_empty() || rest.starts_with([' ', '\r', '\n']))).then_some(sign)
}

/// A definition with each spot that is still to decide as every side has it. `whose` says who has
/// which of its ways, in their order. None where a file can't have it so: in the middle of a text,
/// such a line is part of that.
pub fn marked(parts: &[Part], whose: &[String]) -> Option<String> {
    if !(0..=whose.len()).all(|way| seen(parts, way)) {
        return None;
    }
    let says = |sign_: char, whose: &str| {
        let whose = shadow_core::text::line(whose);
        format!("{} {}", sign(sign_), shadow_core::text::start(&whose, SAID)).trim_end().to_string() + "\n"
    };
    let mut out = String::new();
    for part in parts {
        let (was, ways) = match part {
            Part::Same(lines) => {
                out += lines;
                continue;
            }
            Part::Either { was, ways } => (was, ways),
        };
        let last = ways.len().checked_sub(1)?;
        for (i, (way, whose)) in ways.iter().zip(whose).enumerate() {
            match i {
                0 => out += &says('<', whose),
                // Editors want nothing behind this sign, and the last one is named at its end.
                _ => out += &says('=', if i < last { whose } else { "" }),
            }
            out += way;
            if i == 0 && !was.is_empty() {
                out += &says('|', "before");
                out += was;
            }
        }
        out += &says('>', whose.get(last)?);
    }
    Some(out)
}

/// Whether every line that is put around the versions is one of its own for who reads the code, when
/// the text has this one of them: 0 for what was there, and then each way.
fn seen(parts: &[Part], way: usize) -> bool {
    let (mut text, mut edges) = (String::new(), vec![]);
    for part in parts {
        let lines = match part {
            Part::Same(lines) => lines,
            Part::Either { was, ways } => {
                edges.push(text.matches('\n').count() as u32 + 1);
                if way == 0 { was } else { &ways[way - 1] }
            }
        };
        text += lines;
        if matches!(part, Part::Either { .. }) {
            edges.push(text.matches('\n').count() as u32 + 1);
        }
    }
    let Ok(toks) = lex(&text) else { return false };
    // What an element says may go over several lines, and each of them is looked at.
    toks.iter().filter(|t| t.t != T::MText).all(|t| edges.iter().all(|line| *line <= t.pos.line || t.end.line < *line))
}

/// The error for such a line at `pos`. `rest`: what the file has from there on.
pub(crate) fn still_there(pos: Pos, rest: &str) -> Box<ShadowError> {
    let lines = || (pos.line..).zip(rest.lines());
    let of = |sign: char| move |(n, line): (u32, &str)| (sign_of(line) == Some(sign)).then_some(n);
    let parts = DiagParts::default().id("S0114").span(Span::new(pos, Pos::new(pos.line, pos.col + LONG as u32)));
    if sign_of(rest) != Some('<') {
        let help = Help::msg("take this line out, once the code around it is as it should be");
        return perr("a line is left here of what stood around a conflict", pos, parts.label("not part of the code").help(vec![help]));
    }
    let until = lines().find_map(of('>')).map(|n| format!(", up to line {n}")).unwrap_or_default();
    let more: Vec<String> = lines().skip(1).filter_map(of('<')).map(|n| n.to_string()).collect();
    let more = match &more[..] {
        [] => None,
        [one] => Some(format!("another one is at line {one}")),
        more => Some(format!("{} more are at lines {}", more.len(), crate::typecheck::list(more))),
    };
    let signs = SIGNS.map(|s| format!("`{}`", sign(s)));
    let help = Help::msg(format!("write it as it should be, and take out the lines that begin with {}", crate::typecheck::list(&signs)));
    let parts = parts.label(format!("one spot as each side has it{until}")).help(vec![help]);
    let parts = more.into_iter().fold(parts, |parts, more| parts.note(more));
    perr("this conflict is still open", pos, parts)
}
