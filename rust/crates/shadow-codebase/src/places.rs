//! Where a run failed, for whoever reads the code of a namespace: the places that the error came
//! through (`shadow_core::trace`), each with the line of the function that it is in. Only code is
//! said, and no value that it had.

use crate::{CbResult, Codebase, Naming, NsMap};
use serde_json::{Value, json};
use shadow_core::ast::Expr;
use shadow_core::error::{Pos, ShadowError, Span};
use shadow_core::hash::short_hash;
use shadow_core::trace::{Place, Trace};
use shadow_lang::core::children;
use std::collections::HashSet;
use std::ops::Range;
use std::sync::Arc;

/// Of an expression, at most so many characters are said.
const CODE: usize = 100;
/// Of the places, at most so many: those next to where it failed, and those where it began.
const FIRST: usize = 6;
const LAST: usize = 2;

/// A place that an error came through.
#[derive(Clone, Debug)]
pub struct Told {
    /// What the definition is called, or its short hash where it has no name.
    pub def: String,
    /// Whether it is the namespace's own code, and not a library's.
    pub own: bool,
    /// The definition as it prints.
    pub source: String,
    /// Where in that the expression is, and the expression on one line. None where the definition
    /// doesn't show it.
    pub at: Option<(Span, String)>,
    /// So many calls in a row were made here, each by the one before.
    pub times: usize,
    /// So many calls lie between this place and the one before it, further in, that are not told.
    pub between: usize,
}

impl Told {
    /// `` `share`, line 2: `total / people` ``
    fn said(&self) -> String {
        let at = self.at.as_ref().map_or(String::new(), |(span, code)| format!(", line {}: `{code}`", span.start.line));
        let times = if self.times > 1 { format!(", {} times", separated(self.times)) } else { String::new() };
        format!("`{}`{at}{times}", self.def)
    }

    /// The same for a place that the one before it was called from, below what lies between them.
    fn called_from(&self) -> impl Iterator<Item = String> {
        let more = (self.between > 0).then(|| format!("{} more {}", separated(self.between), if self.between == 1 { "call" } else { "calls" }));
        more.into_iter().chain([format!("called from {}", self.said())])
    }

    fn to_json(&self) -> Value {
        let mut out = json!({ "def": self.def });
        if let Some((span, code)) = &self.at {
            out["line"] = json!(span.start.line);
            out["col"] = json!(span.start.col);
            out["code"] = json!(code);
        }
        if self.times > 1 {
            out["times"] = json!(self.times);
        }
        if self.between > 0 {
            out["between"] = json!(self.between);
        }
        out
    }
}

/// `12,345`
fn separated(n: usize) -> String {
    let digits = n.to_string();
    let groups: Vec<&str> = digits.as_bytes().rchunks(3).rev().filter_map(|g| std::str::from_utf8(g).ok()).collect();
    groups.join(",")
}

/// The places for programs, from where it failed outwards.
pub fn to_json(told: &[Told]) -> Value {
    told.iter().map(Told::to_json).collect()
}

/// The places as lines of text, from where it failed outwards.
pub fn lines(told: &[Told]) -> Vec<String> {
    let Some((first, outer)) = told.split_first() else { return vec![] };
    [format!("in {}", first.said())].into_iter().chain(outer.iter().flat_map(Told::called_from)).collect()
}

/// The same behind what an error says, where that is one line of several.
pub fn behind(message: &str, told: &[Told]) -> String {
    [message.to_string()].into_iter().chain(lines(told)).collect::<Vec<_>>().join(", ")
}

/// Which child to take at each step from `body` to the expression of `place`.
fn path_to(body: &Expr, place: &Place) -> Option<Vec<usize>> {
    if place.is(body) {
        return Some(vec![]);
    }
    let mut ways = vec![(children(body), 0)];
    while let Some((among, next)) = ways.last_mut() {
        let Some(e) = among.get(*next).copied() else {
            ways.pop();
            continue;
        };
        *next += 1;
        if place.is(e) {
            return Some(ways.iter().map(|(_, next)| next - 1).collect());
        }
        ways.push((children(e), 0));
    }
    None
}

/// The position of the byte `at` in `text`.
fn position(text: &str, at: usize) -> Pos {
    let before = &text[..at];
    let line = before.rsplit_once('\n').map_or(before, |(_, line)| line);
    Pos { line: 1 + before.matches('\n').count() as u32, col: 1 + line.encode_utf16().count() as u32 }
}

/// Code on one line, cut where it is long.
fn on_a_line(code: &str) -> String {
    let mut out = String::new();
    for line in code.split('\n').map(str::trim) {
        if line.starts_with([')', ']', '}']) && out.ends_with(',') {
            out.pop();
        }
        if !(out.is_empty() || out.ends_with(['(', '[']) || line.starts_with([')', ']'])) {
            out.push(' ');
        }
        out += line;
    }
    if let Some((end, _)) = out.char_indices().nth(CODE) {
        out.truncate(end);
        out.truncate(out.trim_end().len());
        out.push('…');
    }
    out
}

/// A place with the hash of its definition, and the way to its expression there.
struct Known {
    hash: String,
    path: Option<Vec<usize>>,
    times: usize,
    between: usize,
}

impl Codebase {
    /// Load the pins of the libraries in `ns`, by which `places` knows their code.
    pub async fn load_pins(&mut self, ns: &NsMap) -> CbResult<()> {
        let heads: HashSet<&str> = ns.keys().filter_map(|n| n.split_once('.')).map(|(head, _)| head).collect();
        let unknown: Vec<&String> = heads.into_iter().filter_map(|n| ns.get(n)).filter(|h| self.kind_of(h).is_none()).collect();
        self.load_shallow(unknown).await
    }

    /// The places that an error came through, as code in `ns` calls them, from where it failed
    /// outwards. `ran` is what the function that ran is called there, if it is one of several
    /// names with the same code. The pins of `ns` have to be loaded.
    pub fn places(&self, ns: &NsMap, trace: &Trace, ran: Option<&str>) -> Vec<Told> {
        let mut known: Vec<Known> = vec![];
        for place in trace.places() {
            let path = place.def.as_term().and_then(|d| path_to(&d.body, place));
            let new = Known { hash: self.hash_of_place(place), path, times: place.times, between: place.between };
            if let Some(before) = known.last_mut().filter(|before| before.hash == new.hash && new.between == 0) {
                match (&before.path, &new.path) {
                    // A function written in this expression failed, as in `List.map(xs, fn(x) => f(x))`.
                    (Some(inner), Some(outer)) if inner.len() > outer.len() && inner.starts_with(outer) => continue,
                    (inner, outer) if inner == outer => {
                        before.times += new.times;
                        continue;
                    }
                    _ => {}
                }
            }
            known.push(new);
        }
        let naming = self.naming(ns);
        // What a caller is called says by which of its names it calls the next one in.
        let mut told: Vec<Told> = vec![];
        let mut outer: Option<&str> = None;
        for (i, k) in known.iter().enumerate().rev() {
            let by_caller = outer.and_then(|caller| match naming.names(caller, &k.hash)[..] {
                [name] => name,
                _ => None,
            });
            let entry = || ran.filter(|name| i + 1 == known.len() && ns.get(*name) == Some(&k.hash));
            let name = by_caller.or_else(entry).or_else(|| naming.name("", &k.hash, 0));
            outer = name;
            // What the runtime made to call the code with is not the reader's.
            if name.is_none() && told.is_empty() && i > 0 {
                continue;
            }
            told.push(self.told(&naming, name, k));
        }
        told.reverse();
        shortened(told)
    }

    fn told(&self, naming: &Naming, name: Option<&str>, k: &Known) -> Told {
        let def = name.map_or_else(|| short_hash(&k.hash), str::to_string);
        let printed = self.print_at(naming, &def, &k.hash, k.path.as_deref().unwrap_or_default());
        let (source, range): (String, Option<Range<usize>>) = printed.unwrap_or_default();
        let at = range.filter(|_| k.path.is_some()).map(|at| {
            let span = Span::new(position(&source, at.start), position(&source, at.end));
            (span, on_a_line(&source[at]))
        });
        Told { own: name.is_some_and(|n| !naming.is_library(n)), def, source, at, times: k.times, between: k.between }
    }

    /// The hash of the definition that a place is in.
    fn hash_of_place(&self, place: &Place) -> String {
        let is = |h: &String| self.try_def(h).is_some_and(|d| Arc::ptr_eq(&d, &place.def) || *d == *place.def);
        let whole = place.cycle.to_string();
        if is(&whole) {
            return whole;
        }
        let members = (0..).map(|i| format!("{whole}.{i}")).take_while(|h| self.is_loaded(h));
        members.into_iter().find(is).unwrap_or(whole)
    }

    /// An error that came out of a run, for whoever ran it: with where in the code of `ns` it was
    /// (`places`).
    pub async fn located(&mut self, ns: &NsMap, mut e: Box<ShadowError>, ran: Option<&str>) -> Box<ShadowError> {
        if !matches!(&*e.code, "hole" | "denied" | "fuel") {
            e.id.get_or_insert_with(|| "S0704".into());
        }
        let Some(trace) = e.trace.take() else { return e };
        // Without them, a library's code is taken for the reader's own.
        let _ = self.load_pins(ns).await;
        let told = self.places(ns, &trace, ran);
        // The code around a library's function is what its reader can do something about.
        let main = told.iter().position(|t| t.own).unwrap_or(0);
        let Some(here) = told.get(main) else { return e };
        e.detail.insert("def".into(), json!(here.def));
        e.detail.insert("trace".into(), to_json(&told));
        if let Some((span, _)) = &here.at {
            e.span = Some(*span);
            e.source = Some(here.source.clone());
        }
        e.label = match here.times {
            _ if main > 0 => Some(format!("fails in {}", told[0].said())),
            1 => None,
            n => Some(format!("{} calls in a row", separated(n))),
        };
        e.notes.extend(told[main + 1..].iter().flat_map(Told::called_from));
        e
    }
}

/// The places next to both ends, where there are many.
fn shortened(mut told: Vec<Told>) -> Vec<Told> {
    if told.len() > FIRST + LAST + 1 {
        let last = told.split_off(told.len() - LAST);
        let left_out: usize = told.drain(FIRST..).map(|t| t.between + t.times).sum();
        told.extend(last);
        told[FIRST].between += left_out;
    }
    told
}
