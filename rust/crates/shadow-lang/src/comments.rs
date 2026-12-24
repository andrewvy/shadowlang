//! The comments of a file.
//!
//! The code that a branch has knows of none, so nobody else has them: whatever brings newer code
//! into a file has to leave the ones that are there where they are.

use crate::both::Part;
use crate::lexer::{Laid, T, Tok, laid};
use std::cmp::Reverse;
use std::collections::HashSet;
use std::ops::Range;

/// How many things it compares with how many others before it only looks at where both begin and
/// end.
const MOST: usize = 4_000_000;

/// A comment that goes into a text: at which byte of it, as a line of its own or the end of one.
struct Placed {
    at: usize,
    /// Which one of the file it is.
    comment: usize,
    says: String,
}

/// The text without its comments, its docs among them.
pub fn without(src: &str) -> String {
    let mut out = String::with_capacity(src.len());
    let mut from = 0;
    for at in laid(src).map(|l| l.comments).unwrap_or_default() {
        let line = begin(src, at.start);
        let (start, end) = if src[line..at.start].trim().is_empty() { (line, src.len().min(at.end + 1)) } else { (src[..at.start].trim_end().len(), at.end) };
        out.push_str(&src[from..start]);
        from = end;
    }
    out + &src[from..]
}

/// `now`, a newer version of some code, with the comments that `file` has in its own: each above
/// the line that it stood above, or behind the one that it stood behind. The docs of the newer
/// version are its own.
pub fn kept(file: &str, now: &str) -> String {
    let mut out = String::with_capacity(now.len());
    let mut from = 0;
    for Placed { at, says, .. } in placed(file, now) {
        out += &now[from..at];
        out += &says;
        from = at;
    }
    out + &now[from..]
}

/// The same for code with spots that are still to decide, one of whose `ways` is the file's. At
/// such a spot, every version that has what a comment is about has the comment.
pub fn kept_in(file: &str, mut parts: Vec<Part>, way: usize) -> Vec<Part> {
    let ways = parts.iter().find_map(|part| if let Part::Either { ways, .. } = part { Some(ways.len()) } else { None }).unwrap_or(0);
    let bare = parts.clone();
    // What stands above the first line of a spot is there however that is decided.
    let mut above: Vec<String> = vec![String::new(); parts.len()];
    let mut is_above: HashSet<usize> = HashSet::new();
    for of in std::iter::once(way).chain((0..ways).filter(|of| *of != way)) {
        let now: String = bare.iter().map(|part| part.taken(of)).collect();
        let mut placed = placed(file, &now).into_iter().peekable();
        let mut start = 0;
        for (i, part) in parts.iter_mut().enumerate() {
            let lines = bare[i].taken(of);
            let end = start + lines.len();
            let (mut text, mut from) = (String::new(), 0);
            while let Some(Placed { at, comment, says }) = placed.next_if(|p| p.at < end) {
                match part {
                    Part::Either { .. } if of == way && at == start => {
                        above[i] += &says;
                        is_above.insert(comment);
                    }
                    Part::Either { .. } if is_above.contains(&comment) => {}
                    _ => {
                        text += &lines[from..at - start];
                        text += &says;
                        from = at - start;
                    }
                }
            }
            text += &lines[from..];
            start = end;
            match part {
                Part::Same(lines) if of == way => *lines = text,
                Part::Same(_) => {}
                Part::Either { ways, .. } => ways[of] = text,
            }
        }
    }
    let mut out: Vec<Part> = vec![];
    for (part, above) in parts.into_iter().zip(above) {
        match out.last_mut() {
            _ if above.is_empty() => {}
            Some(Part::Same(lines)) => *lines += &above,
            _ => out.push(Part::Same(above)),
        }
        out.push(part);
    }
    out
}

/// Where the comments of a file go in a newer version of its code, in the order of that.
fn placed(file: &str, now: &str) -> Vec<Placed> {
    let is_doc = |c: &str| c.starts_with("///") && !c.starts_with("////");
    let Some((was, is)) = laid(file).zip(laid(now)) else { return vec![] };
    if was.comments.is_empty() || was.toks.is_empty() || is.toks.is_empty() {
        return vec![];
    }
    let begins = std::iter::once(0).chain(now.match_indices('\n').map(|(i, _)| i + 1)).collect();
    let two = Two { its: its(&was, &is), file, now, was, is, begins };
    let mut out: Vec<Placed> = vec![];
    for (comment, at) in two.was.comments.iter().enumerate().filter(|(_, at)| !is_doc(&file[(*at).clone()])) {
        let behind = two.behind(at).filter(|(end, _)| out.iter().all(|p| p.at != *end));
        let (at, says) = behind.unwrap_or_else(|| two.above(at));
        out.push(Placed { at, comment, says });
    }
    out.sort_by_key(|p| p.at);
    out
}

/// The code of a file, and a newer version of it.
struct Two<'a> {
    file: &'a str,
    now: &'a str,
    was: Laid,
    is: Laid,
    /// Which token of the newer one each is, if it is still there.
    its: Vec<Option<usize>>,
    /// Where each line of the newer one begins.
    begins: Vec<usize>,
}

impl Two<'_> {
    /// The line where most of these tokens are now, each by where it begins or ends.
    fn line_of(&self, toks: impl Iterator<Item = usize>, by: fn(&Tok) -> u32) -> Option<u32> {
        let lines: Vec<u32> = toks.filter_map(|t| self.its[t]).map(|t| by(&self.is.toks[t])).collect();
        let most = |line: &u32| (lines.iter().filter(|l| *l == line).count(), Reverse(*line));
        lines.iter().copied().max_by_key(most)
    }

    /// The token that stands before a comment on its line.
    fn before(&self, comment: &Range<usize>) -> Option<usize> {
        let last = self.was.at.partition_point(|t| t.start < comment.start).checked_sub(1)?;
        (!self.file[self.was.at[last].end..comment.start].contains('\n')).then_some(last)
    }

    /// The line where what a comment stands behind is now.
    fn its_line(&self, comment: &Range<usize>) -> Option<u32> {
        let last = self.before(comment)?;
        let line = self.was.toks[last].end.line;
        self.line_of((0..=last).rev().take_while(|t| self.was.toks[*t].end.line == line), |t| t.end.line)
    }

    /// The end of that line, if a comment can stand there.
    fn behind(&self, comment: &Range<usize>) -> Option<(usize, String)> {
        let line = self.its_line(comment)?;
        let next = self.begins.get(line as usize).filter(|_| self.is.lines.contains(&(line + 1)))?;
        let from = self.was.at[self.before(comment)?].end;
        Some((next - 1, self.file[from..comment.end].trim_end().to_string()))
    }

    /// The line that a comment goes above now.
    fn above(&self, comment: &Range<usize>) -> (usize, String) {
        let next = self.was.at.partition_point(|t| t.start < comment.start);
        let follows = self.was.toks.get(next).map(|t| t.pos.line);
        let below = (next..self.was.toks.len()).take_while(|t| Some(self.was.toks[*t].pos.line) == follows);
        let (mut line, mut between) = (self.its_line(comment), "");
        if line.is_none() {
            line = self.line_of(below, |t| t.pos.line);
            between = line.map_or("", |_| &self.file[comment.end..self.was.at[next].start]);
        }
        // After what stands before it, if that is all there is.
        let line = line.or_else(|| Some(self.is.toks[(0..next).rev().find_map(|t| self.its[t])?].end.line + 1)).unwrap_or(1);
        let line = self.is.lines.iter().rev().find(|n| **n <= line).copied().unwrap_or(1);
        // As far in as it was from what it stands above.
        let mut far = indent(self.now, self.begins[line as usize - 1]);
        if self.before(comment).is_none() {
            let was = self.was.at.get(next).map_or(0, |t| indent(self.file, begin(self.file, t.start)));
            far = (far + indent(self.file, begin(self.file, comment.start))).saturating_sub(was);
        }
        let place = self.begins[self.over(between, line) as usize - 1];
        (place, format!("{:far$}{}\n", "", self.file[comment.clone()].trim_end()))
    }

    /// The line above which a comment stands that had this `between` it and that `line`: the empty
    /// lines there and its docs stay between.
    fn over(&self, between: &str, line: u32) -> u32 {
        let mut empty = between.split('\n').skip(1).filter(|l| l.trim().is_empty()).count().saturating_sub(1);
        let docs = between.contains("///");
        let is_between = |n: &u32| {
            let line = self.now[self.begins[*n as usize - 1]..].lines().next().unwrap_or_default().trim();
            let is_empty = line.is_empty() && empty > 0;
            empty -= usize::from(is_empty);
            is_empty || docs && line.starts_with("///")
        };
        (1..line).rev().take_while(is_between).last().unwrap_or(line)
    }
}

/// Where the line begins that a byte is on.
fn begin(text: &str, at: usize) -> usize {
    text[..at].rfind('\n').map_or(0, |i| i + 1)
}

/// How far in the line is that begins at a byte.
fn indent(text: &str, at: usize) -> usize {
    text[at..].len() - text[at..].trim_start_matches([' ', '\t']).len()
}

/// Which token of the newer code each token is. Whole lines that say something are looked for
/// first, and then what is between those.
fn its(was: &Laid, is: &Laid) -> Vec<Option<usize>> {
    let lines = |of: &Laid| {
        let mut lines: Vec<Range<usize>> = vec![];
        for i in 0..of.toks.len() {
            match lines.last_mut() {
                Some(last) if of.toks[last.start].pos.line == of.toks[i].pos.line => last.end = i + 1,
                _ => lines.push(i..i + 1),
            }
        }
        lines
    };
    let same = |a: usize, b: usize| {
        let (a, b) = (&was.toks[a], &is.toks[b]);
        (a.t, a.num, &a.v) == (b.t, b.num, &b.v)
    };
    let says = |a: &Range<usize>| was.toks[a.clone()].iter().any(|t| !matches!(t.t, T::Sym | T::MEnd | T::MClose));
    let (from, to) = (lines(was), lines(is));
    let whole = pairs(from.len(), to.len(), |i, j| {
        let (a, b) = (&from[i], &to[j]);
        a.len() == b.len() && says(a) && a.clone().zip(b.clone()).all(|(a, b)| same(a, b))
    });
    let mut its = vec![None; was.toks.len()];
    let mut done = (0, 0);
    let mut between = |to_a: usize, to_b: usize, done: &mut (usize, usize)| {
        let (a, b) = *done;
        for (i, j) in pairs(to_a - a, to_b - b, |i, j| same(a + i, b + j)).into_iter().enumerate() {
            its[a + i] = j.map(|j| b + j);
        }
        *done = (to_a, to_b);
    };
    for (i, j) in whole.into_iter().enumerate().filter_map(|(i, j)| Some((i, j?))) {
        between(from[i].start, to[j].start, &mut done);
        between(from[i].end, to[j].end, &mut done);
    }
    between(was.toks.len(), is.toks.len(), &mut done);
    its
}

/// Pairs the things of two lists that are the same, in their order: as many as can be.
fn pairs(n: usize, m: usize, same: impl Fn(usize, usize) -> bool) -> Vec<Option<usize>> {
    let before = (0..n.min(m)).take_while(|i| same(*i, *i)).count();
    let after = (1..=n.min(m) - before).take_while(|i| same(n - i, m - i)).count();
    let (rows, cols) = (n - before - after, m - before - after);
    let mut pairs: Vec<Option<usize>> = (0..before).map(Some).collect();
    if rows * cols <= MOST {
        // The most that can be had from the i-th and the j-th on.
        let mut most = vec![0u32; (rows + 1) * (cols + 1)];
        let at = |i: usize, j: usize| i * (cols + 1) + j;
        for i in (0..rows).rev() {
            for j in (0..cols).rev() {
                let pair = if same(before + i, before + j) { most[at(i + 1, j + 1)] + 1 } else { 0 };
                most[at(i, j)] = pair.max(most[at(i + 1, j)]).max(most[at(i, j + 1)]);
            }
        }
        let mut j = 0;
        for i in 0..rows {
            while j < cols && !same(before + i, before + j) && most[at(i, j + 1)] == most[at(i, j)] {
                j += 1;
            }
            let pair = j < cols && same(before + i, before + j);
            pairs.push(pair.then_some(before + j));
            j += usize::from(pair);
        }
    }
    pairs.resize(before + rows, None);
    pairs.extend((0..after).map(|k| Some(m - after + k)));
    pairs
}
