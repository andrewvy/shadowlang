//! What somebody has to decide before a request can merge, as its page asks for it: every definition
//! in conflict ([`Conflict`]) with its code, and in there the spots that both sides changed, each
//! with what a side did to it. Nobody has to look for these, or to compare two versions by eye.
//!
//! [`crate::requests::resolve`] takes the answers.

use crate::Result;
use crate::compare::{MAX_FOLD, Shown, Stretch, bits, is_zero, json_size, runs, stretches};
use crate::diff::{Line, line_diff};
use crate::requests::{View, said};
use serde::Serialize;
use shadow_codebase::{Change, Codebase, Conflict, Wrong};
use shadow_lang::both::Part;
use shadow_lang::mark::{Mark, Piece, is_builtin, marked};
use std::collections::HashMap;

/// Definitions that a page asks about at most.
pub const MAX_ASKED: usize = 50;

#[derive(Debug, Clone, Default, Serialize)]
pub struct Asked {
    pub conflicts: Vec<Question>,
    /// How many there are besides. A page can't take answers then: all of it is settled at once.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
    /// Names in conflict that can only be settled in files.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub left: Vec<String>,
}

/// A definition in conflict, or a library.
#[derive(Debug, Clone, Serialize)]
pub struct Question {
    pub name: String,
    /// What it was called, where one of the sides gave it that name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub was: Vec<String>,
    /// Nothing can be written for a library, only one of its versions taken.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub library: bool,
    /// Stands for all that is asked here. An answer has to repeat it.
    pub seen: String,
    pub sides: Vec<Side>,
    pub code: Vec<Shows>,
    /// What all sides did, where that goes together but doesn't check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub together: Option<Together>,
}

/// Those who have the same version of it.
#[derive(Debug, Clone, Serialize)]
pub struct Side {
    /// The request brings this one. The target has the others.
    pub here: bool,
    /// It took the definition away.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub gone: bool,
    /// The last change that made it so.
    #[serde(flatten)]
    pub by: Option<By>,
    /// How many others did.
    #[serde(skip_serializing_if = "is_zero")]
    pub more: usize,
}

#[derive(Debug, Clone, Serialize)]
pub struct By {
    pub change: String,
    pub author: String,
    pub intent: String,
    pub time: String,
}

/// A part of the code, in its order.
#[derive(Debug, Clone, Serialize)]
#[serde(untagged)]
pub enum Shows {
    /// What is settled, whoever changed it.
    Code(Stretch),
    /// What somebody has to decide: how each side has it.
    Spot { ways: Vec<Way> },
}

#[derive(Debug, Clone, Serialize)]
pub struct Way {
    /// What was there, and what the side made of it. Nothing if it took the definition away.
    pub code: Vec<Stretch>,
    /// The lines as the side has them, for whoever writes something else.
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Together {
    pub code: Vec<Stretch>,
    pub text: String,
    /// Why it doesn't check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wrong: Option<Wrong>,
}

/// What there is to decide before what a request offers can merge, in at most `most` bytes of JSON.
pub async fn asked(cb: &mut Codebase, v: &View, most: usize) -> Result<Asked> {
    let (Some((_, _, after)), Some(offers), false) = (&v.result, v.request.revisions.last(), v.held.is_empty()) else { return Ok(Asked::default()) };
    let all = cb.conflicts(&v.request.target, &offers.heads).await?;
    let (open, left): (Vec<Conflict>, Vec<Conflict>) = all.into_iter().partition(|c| c.open() > 0);
    let last: Vec<String> = open.iter().flat_map(|c| &c.sides).filter_map(|s| s.changes.first()).cloned().collect();
    // A page goes without what can't be read of these.
    let last = cb.get_changes(&last).await.unwrap_or_default();
    let last: HashMap<&str, &Change> = last.iter().map(|c| (c.id.as_str(), c)).collect();
    let known = |x: &str| if after.contains_key(x) { Some(Mark::Name) } else { is_builtin(x).then_some(Mark::Builtin) };
    let left = left.into_iter().map(|c| c.name).collect();
    let mut asked = Asked { conflicts: vec![], more: open.len(), left };
    let mut room = most.saturating_sub(json_size(&asked));
    asked.more = 0;
    for c in &open {
        let next = (asked.more == 0 && asked.conflicts.len() < MAX_ASKED).then(|| Question::of(c, &last, open.len(), &known));
        match next.map(|q| (json_size(&q), q)) {
            Some((size, q)) if size <= room => {
                room -= size;
                asked.conflicts.push(q);
            }
            _ => asked.more += 1,
        }
    }
    Ok(asked)
}

impl Question {
    /// `last`: the changes that its sides end with. `n`: how many conflicts a page shows with it.
    fn of(c: &Conflict, last: &HashMap<&str, &Change>, n: usize, known: &dyn Fn(&str) -> Option<Mark>) -> Question {
        // A library's versions are no code.
        let read = |text: &str| match c.library {
            true => text.lines().map(|l| vec![Piece { t: l.into(), c: None }]).collect(),
            false => marked(text, known),
        };
        let side = |s: &shadow_codebase::Side| {
            let by = s.changes.first().and_then(|id| last.get(id.as_str()));
            let by = by.map(|c| By { change: c.id.clone(), author: c.author.clone(), intent: said(&c.intent, 2 * n), time: c.time.clone() });
            Side { here: !s.target, gone: s.gone, by, more: s.changes.len().saturating_sub(1) }
        };
        let gone: Vec<bool> = c.sides.iter().map(|s| s.gone).collect();
        let together = c.together.as_ref().map(|t| {
            let was = c.parts.iter().map(before).collect::<String>();
            Together { code: stretches(&line_diff(&was, &t.text), read(&was), read(&t.text)), text: t.text.clone(), wrong: t.wrong.clone() }
        });
        Question {
            name: c.name.clone(),
            was: c.was.clone(),
            library: c.library,
            seen: c.seen.clone(),
            sides: c.sides.iter().map(side).collect(),
            code: laid_out(&c.parts, &gone, &read),
            together,
        }
    }
}

/// What a part was before anybody changed it, as far as it isn't settled.
fn before(p: &Part) -> &str {
    match p {
        Part::Same(text) => text,
        Part::Either { was, .. } => was,
    }
}

/// A line that is settled, or a spot to decide on.
enum Row {
    Line(Shown),
    Spot(Vec<Way>),
}

/// The parts of a definition as rows, `gone` for the sides that took it away. What is settled folds
/// away where no spot is near.
fn laid_out(parts: &[Part], gone: &[bool], read: &dyn Fn(&str) -> Vec<Vec<Piece>>) -> Vec<Shows> {
    // What a word is can depend on all that stands before it, so each version is read whole.
    let whole = |taken: &dyn Fn(&Part) -> &str| read(&parts.iter().map(taken).collect::<String>()).into_iter();
    let mut was = whole(&before);
    let mut is: Vec<_> = (0..gone.len()).map(|i| whole(&|p| p.taken(i))).collect();
    let numbered = parts.len() == 1;

    // A spot is one line here, and that has changed.
    let (mut lines, mut rows) = (vec![], vec![]);
    for part in parts {
        let (then, ways) = match part {
            Part::Same(text) => {
                for text in text.lines() {
                    let pieces: Vec<Vec<Piece>> = is.iter_mut().chain([&mut was]).filter_map(Iterator::next).collect();
                    let line = Line { op: " ".into(), text: text.into(), parts: vec![] };
                    let s = bits(pieces.first().map(Vec::as_slice).unwrap_or_default(), &line);
                    rows.push(Row::Line(Shown { op: " ".into(), a: None, b: None, s }));
                    lines.push(line);
                }
                continue;
            }
            Part::Either { was, ways } => (was, ways),
        };
        let old: Vec<Vec<Piece>> = was.by_ref().take(then.lines().count()).collect();
        let way = |(i, text): (usize, &String)| {
            let new = is[i].by_ref().take(text.lines().count()).collect();
            let mut code = if gone[i] { vec![] } else { stretches(&line_diff(then, text), old.clone(), new) };
            // Which line a spot begins at depends on what becomes of the ones before it.
            for l in code.iter_mut().flat_map(|s| &mut s.lines).filter(|_| !numbered) {
                (l.a, l.b) = (None, None);
            }
            Way { code, text: text.clone() }
        };
        rows.push(Row::Spot(ways.iter().enumerate().map(way).collect()));
        lines.push(Line { op: "?".into(), text: String::new(), parts: vec![] });
    }

    let mut out = vec![];
    let mut rows = rows.into_iter();
    for (folded, from, to) in runs(&lines) {
        let none = || Stretch { folded, lines: vec![], more: 0 };
        let mut code = none();
        for row in rows.by_ref().take(to - from) {
            match row {
                Row::Line(line) => code.lines.push(line),
                Row::Spot(ways) => out.extend([Shows::Code(std::mem::replace(&mut code, none())), Shows::Spot { ways }]),
            }
        }
        if folded && code.lines.len() > MAX_FOLD {
            code = Stretch { more: code.lines.len(), ..none() };
        }
        out.push(Shows::Code(code));
    }
    out.retain(|s| !matches!(s, Shows::Code(s) if s.lines.is_empty() && s.more == 0));
    out
}
