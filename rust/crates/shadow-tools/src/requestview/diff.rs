//! One name of a merge request: what became of it in a few words, its lines, and below a line what
//! people said about it.

use super::{Reader, who_said};
use shadow_core::text::{self, counted, plain};
use shadow_deploy::comments::{Comment, MAX_QUOTE};
use shadow_deploy::compare::{Entry, Shown};
use shadow_deploy::look::{Look, Paint, cut, pad, width};
use shadow_deploy::review::data_news;
use std::collections::HashMap;

/// The column that code begins at, after a line's sign and number.
const CODE: usize = 10;

/// What a name is called: a page and a guide by their kind, the README as people know it.
pub fn called(name: &str) -> &str {
    if name == "guide README" { "README" } else { name }
}

/// What people said about this name.
pub fn among<'a>(e: &Entry, said: &'a [Comment]) -> Vec<&'a Comment> {
    said.iter().filter(|c| c.name.is_some() && [Some(&e.name), e.renamed_from.as_ref()].contains(&c.name.as_ref())).collect()
}

/// The branch that a merge request goes to changed a name too.
#[derive(Clone, Copy)]
pub enum Too<'a> {
    /// The merge keeps both changes.
    Kept(&'a str),
    /// Somebody has to say what it should be.
    Apart(&'a str),
}

/// Its line, its code, and what people said about it. `target`: what the branch did to it that a
/// merge request goes to.
pub fn definition(to: &Reader, e: &Entry, said: &[&Comment], target: Option<Too>) -> Vec<String> {
    let (sign, name) = (sign(e), named(e));
    let mut parts: Vec<(Paint, String)> = vec![sign, (Look::usual, " ".into()), (Look::bold, name), (Look::usual, "  ".into())];
    parts.extend(words(e, target));
    let parts: Vec<(Paint, &str)> = parts.iter().map(|(paint, s)| (*paint, s.as_str())).collect();
    [to.look.flow(0, &parts), code(&to.look, e, said, &to.view(&text::line(&e.name)))].concat()
}

/// A line for each of many names. `target`: as for one.
pub fn outline<'a>(look: &Look, names: &[Entry], target: impl Fn(&Entry) -> Option<Too<'a>>) -> Vec<String> {
    const WIDEST: usize = 48;
    let wide = names.iter().map(|e| width(&named(e))).max().unwrap_or(0).min(WIDEST);
    let line = |e: &Entry| {
        let ((paint, sign), name) = (sign(e), pad(&named(e), wide));
        let mut room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(width(&name) + 4));
        let mut line = format!("{} {}  ", paint(look, &sign), look.bold(&name));
        for (paint, words) in words(e, target(e)) {
            let shown = cut(&words, room);
            room = room.saturating_sub(width(&words));
            line += &paint(look, &shown);
            if shown != words {
                break;
            }
        }
        line
    };
    names.iter().map(line).collect()
}

fn sign(e: &Entry) -> (Paint, String) {
    match (&e.before, &e.after) {
        (None, _) => (Look::green, "+".into()),
        (_, None) => (Look::red, "-".into()),
        _ => (Look::yellow, "~".into()),
    }
}

fn named(e: &Entry) -> String {
    let name = text::line(called(&e.name));
    e.renamed_from.as_ref().map_or_else(|| name.clone(), |from| format!("{} → {name}", text::line(from)))
}

/// What happened to it: how much of it is other than it was, what it does now that it didn't, and
/// which tests reach it.
fn words(e: &Entry, target: Option<Too>) -> Vec<(Paint, String)> {
    let (usual, dim): (Paint, Paint) = (Look::usual, Look::dim);
    let mut out: Vec<(Paint, String)> = vec![];
    if e.for_tests {
        out.push((dim, if e.kind == "test" { "test" } else { "for tests" }.into()));
    }
    let mut say = |paint: Paint, what: String| {
        if !out.is_empty() {
            out.push((dim, ", ".into()));
        }
        out.push((paint, what));
    };
    match (&e.before, &e.after) {
        (None, _) => say(dim, counted(e.added, "line")),
        (_, None) => say(dim, counted(e.removed, "line")),
        _ => match (e.added, e.removed) {
            (0, 0) if e.renamed_from.is_some() => say(dim, "reads the same".into()),
            // What it uses has a new version.
            (0, 0) => {
                say(dim, "unedited".into());
                return out;
            }
            (n, 0) => say(Look::green, format!("+{n}")),
            (0, n) => say(Look::red, format!("-{n}")),
            (more, less) => {
                say(Look::green, format!("+{more}"));
                out.extend([(usual, " ".into()), (Look::red, format!("-{less}"))]);
            }
        },
    }
    let mut say = |paint: Paint, what: String| out.extend([(dim, ", ".into()), (paint, text::line(&what))]);
    match target {
        Some(Too::Kept(branch)) => say(usual, format!("{branch} changed it too, and both changes are kept")),
        Some(Too::Apart(branch)) => say(Look::red, format!("{branch} changed it too")),
        None => {}
    }
    if e.before.is_some() && !e.effects_added.is_empty() {
        say(usual, format!("now uses {}", e.effects_added.join(", ")));
    }
    if !e.effects_removed.is_empty() {
        say(dim, format!("no longer uses {}", e.effects_removed.join(", ")));
    }
    if let Some(does) = e.data.as_ref().and_then(|d| data_news(d, e.data_was.as_ref())) {
        say(usual, does);
    }
    if e.tests == Some(0) {
        say(usual, "no test reaches it".into());
    }
    let some = e.tested_by.len().min(3);
    if some > 0 {
        let more = e.tests.unwrap_or(some).max(some) - some;
        say(dim, format!("tested by {}{}", e.tested_by[..some].join(", "), if more > 0 { format!(" and {more} more") } else { String::new() }));
    }
    out
}

/// Its lines, numbered, without those that nothing near changed, and what people said below them:
/// about a line under that, about all of it at the end. `view`: the command that prints a very long
/// one to its end.
pub fn code(look: &Look, e: &Entry, said: &[&Comment], view: &str) -> Vec<String> {
    let all: Vec<&Shown> = e.code.iter().flatten().flat_map(|s| &s.lines).collect();
    let (mut on, mut end): (HashMap<usize, Vec<&Comment>>, Vec<&Comment>) = Default::default();
    for c in said {
        match place(e, &all, c) {
            Some(at) => on.entry(at).or_default().push(c),
            None => end.push(c),
        }
    }
    let folded = |n: usize| (n > 0).then(|| look.dim(&format!("{}… {} the same", " ".repeat(CODE), counted(n, "line"))));
    let (mut t, mut at) = (vec![], 0);
    for s in e.code.iter().flatten() {
        let mut same = 0;
        for l in &s.lines {
            let here = on.get(&at);
            at += 1;
            if s.folded && here.is_none() {
                same += 1;
                continue;
            }
            t.extend(folded(std::mem::take(&mut same)));
            t.push(row(look, l));
            t.extend(here.into_iter().flatten().flat_map(|c| note(look, c, false)));
        }
        if s.folded {
            t.extend(folded(same + s.more));
        } else if s.more > 0 {
            t.push(look.dim(&format!("{}… {}: {view}", " ".repeat(CODE), counted(s.more, "more line"))));
        }
    }
    t.extend(end.into_iter().flat_map(|c| note(look, c, true)));
    t
}

/// A line of code with its sign and number. What is new on a line that says something else than
/// before stands out.
fn row(look: &Look, l: &Shown) -> String {
    let start = format!("  {} {:>4}  ", l.op, l.b.or(l.a).unwrap_or(0));
    let paint: Paint = match l.op.as_str() {
        "+" => Look::green,
        "-" => Look::red,
        _ => return format!("{}{}", look.dim(&start), text::line(&says(l))).trim_end().to_string(),
    };
    let bits: String = l.s.iter().map(|b| if b.x { look.bold(&text::line(&b.t)) } else { text::line(&b.t) }).collect();
    paint(look, format!("{start}{bits}").trim_end())
}

fn says(l: &Shown) -> String {
    l.s.iter().map(|b| b.t.as_str()).collect()
}

/// The line that a comment is on, among these: the one with its number that still reads as the
/// comment quotes it. The definition may be another one by now, so if there is none, it is the
/// only one that reads so.
fn place(e: &Entry, lines: &[&Shown], c: &Comment) -> Option<usize> {
    let number = c.line? as usize;
    let (was, is) = (c.hash == e.before, c.hash == e.after);
    let sides: &[fn(&Shown) -> Option<usize>] = match (was, is) {
        (true, false) => &[|l| l.a],
        (false, true) => &[|l| l.b],
        _ => &[|l| l.b, |l| l.a],
    };
    let reads = |l: &Shown| c.quote.as_deref().is_none_or(|q| quotes(q, &says(l)));
    let there = |side: &fn(&Shown) -> Option<usize>| lines.iter().position(|l| side(l) == Some(number) && reads(l));
    let only = |side: &fn(&Shown) -> Option<usize>| {
        let mut like = lines.iter().enumerate().filter(|(_, l)| side(l).is_some() && reads(l)).map(|(at, _)| at);
        like.next().filter(|_| like.next().is_none())
    };
    let quoted = c.quote.as_ref().is_some_and(|q| !q.trim().is_empty());
    sides.iter().find_map(there).or_else(|| sides.iter().filter(|_| quoted).find_map(only))
}

/// Whether a line is the one that a comment quotes: all of it but the spaces at its end, or how a
/// very long one begins.
fn quotes(quote: &str, line: &str) -> bool {
    line.strip_prefix(quote).is_some_and(|rest| rest.trim().is_empty() || quote.chars().count() >= MAX_QUOTE)
}

/// What somebody said, beside the code. `apart`: about all of it, or a line that isn't there now.
fn note(look: &Look, c: &Comment, apart: bool) -> Vec<String> {
    let narrow = Look { columns: look.columns.map(|c| c.saturating_sub(CODE).max(20)), ..look.clone() };
    let mut who = who_said(look, c);
    if apart && let Some(q) = c.quote.as_deref().map(str::trim).filter(|q| !q.is_empty()) {
        who.push((Look::dim, text::line(&format!(", where it said `{q}`"))));
    }
    let words = plain(c.text.trim());
    let mut words = words.lines();
    who.extend([(Look::usual as Paint, ": ".to_string()), (Look::usual, words.next().unwrap_or_default().to_string())]);
    let who: Vec<(Paint, &str)> = who.iter().map(|(paint, s)| (*paint, s.as_str())).collect();
    let lines = narrow.flow(0, &who).into_iter().chain(words.flat_map(|l| narrow.flow(0, &[(Look::usual, l)])));
    let bar = format!("{}{}  ", " ".repeat(CODE - 3), look.cyan(">"));
    lines.map(|l| format!("{bar}{l}").trim_end().to_string()).collect()
}
