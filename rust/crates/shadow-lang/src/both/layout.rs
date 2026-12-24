//! Lines for what [`super::both`] writes. Everything stands as it does on its side, as far in as
//! what is around it. Printing the definition puts it in order; this is for people who are asked
//! about it before there is one.

use super::tree::{Code, Group, Item, Kind};
use super::{BASE, ONE, OTHER, Part};
use crate::lexer::T;
use std::ops::Range;

/// What is written.
pub(super) struct Text<'a> {
    pub(super) sides: &'a [Code<'a>; 3],
    /// Stretches of text, which begin and end anywhere on a line.
    out: Vec<Part>,
    /// How far in the last line of it is.
    indent: usize,
    /// How much further in the lines of each side are here than there.
    shift: [isize; 3],
    /// What stands before the next token, if not the same as on its side.
    pub(super) gap: Option<String>,
}

/// How the items of a group stand: as on the last side that has them on several lines, if one does.
pub(super) struct Layout {
    pub(super) first: String,
    /// What is before any other than the first.
    next: String,
    /// What is before the sign between two.
    pub(super) sign: String,
    /// Whether there is a sign after the last one too.
    pub(super) closed: bool,
    /// What is before the token that follows the group.
    pub(super) end: String,
}

impl<'a> Text<'a> {
    pub(super) fn new(sides: &'a [Code<'a>; 3]) -> Text<'a> {
        Text { sides, out: vec![], indent: 0, shift: [0; 3], gap: None }
    }

    pub(super) fn push(&mut self, text: &str) {
        if let Some((_, last)) = text.rsplit_once('\n') {
            self.indent = spaces(last);
        }
        match self.out.last_mut() {
            Some(Part::Same(out)) => out.push_str(text),
            _ => self.out.push(Part::Same(text.into())),
        }
    }

    /// A text from a side, with its lines as far in as they are here.
    fn moved(&self, side: usize, text: &str) -> String {
        let mut lines = text.split('\n');
        let mut out = lines.next().unwrap_or_default().to_string();
        for line in lines {
            let indent = spaces(line).saturating_add_signed(self.shift[side]);
            out += &format!("\n{:indent$}{}", "", &line[spaces(line)..]);
        }
        out
    }

    /// What stands before a token on its side.
    fn before(&self, side: usize, i: usize) -> String {
        self.moved(side, self.sides[side].gap(i))
    }

    /// Writes these tokens as they stand on a side.
    pub(super) fn copy(&mut self, side: usize, toks: &Range<usize>) {
        let of = &self.sides[side];
        for i in toks.clone() {
            let gap = self.gap.take().unwrap_or_else(|| self.before(side, i));
            self.push(&gap);
            let token = &of.text[of.at[i].clone()];
            // A line break in the text of an element is a space, and in other texts it is one.
            let token = if of.toks[i].t == T::MText { self.moved(side, token) } else { token.into() };
            self.push(&token);
        }
    }

    /// Writes a group as it is on a side.
    pub(super) fn whole(&mut self, side: usize, group: &Group) {
        self.copy(side, &group.toks);
        self.gap = Some(self.before(side, group.toks.end));
    }

    /// Begins an item, which is one of these on its side, after `gap`. What it gives is for
    /// [`Text::end`].
    pub(super) fn begin(&mut self, gap: &str, items: &[(usize, &Item)]) -> [isize; 3] {
        self.push(gap);
        self.gap = Some(String::new());
        let was = self.shift;
        for (side, item) in items {
            self.shift[*side] = self.indent as isize - self.sides[*side].indent(item.toks.start) as isize;
        }
        was
    }

    pub(super) fn end(&mut self, was: [isize; 3]) {
        self.shift = was;
        self.gap = None;
    }

    /// Writes an item as it is on a side, after `gap`.
    pub(super) fn item(&mut self, gap: &str, side: usize, item: &Item) {
        let was = self.begin(gap, &[(side, item)]);
        self.copy(side, &item.toks);
        self.end(was);
    }

    /// Has what stands here both ways, and as it was. `write` writes it for one side.
    pub(super) fn either(&mut self, mut write: impl FnMut(&mut Text<'a>, usize)) {
        let (gap, indent) = (self.gap.take(), self.indent);
        let before = std::mem::take(&mut self.out);
        let [was, one, other] = [BASE, ONE, OTHER].map(|side| {
            (self.gap, self.indent) = (gap.clone(), indent);
            write(self, side);
            let end = self.gap.take().unwrap_or_default();
            self.push(&end);
            match std::mem::take(&mut self.out).pop() {
                Some(Part::Same(text)) => text,
                _ => String::new(),
            }
        });
        self.out = before;
        if one == other {
            self.push(&one);
        } else {
            self.out.push(Part::Either { was, ways: vec![one, other] });
        }
    }

    /// Whether the items of a group stand on several lines on a side.
    fn in_lines(&self, side: usize, group: &Group) -> bool {
        let breaks = |i: usize| self.sides[side].gap(i).contains('\n');
        group.items.iter().take(2).any(|x| breaks(x.toks.start)) || (group.items.len() > 1 && breaks(group.items[0].toks.end))
    }

    /// For what both sides changed in a group.
    pub(super) fn layout(&self, kind: Kind, groups: [&Group; 3]) -> Layout {
        let has = |least: usize| [OTHER, ONE].into_iter().filter(move |side| groups[*side].items.len() >= least);
        let side = has(1).find(|side| self.in_lines(*side, groups[*side])).or(has(2).next()).or(has(1).next()).unwrap_or(OTHER);
        let group = groups[side];
        let (Some(first), Some(last)) = (group.items.first(), group.items.last()) else {
            return Layout { first: String::new(), next: String::new(), sign: String::new(), closed: false, end: self.before(side, group.toks.end) };
        };
        let several = group.items.len() > 1;
        let begins = self.before(side, first.toks.start);
        let next = match kind {
            Kind::Definition => "\n".into(),
            _ if several => self.before(side, group.items[1].toks.start),
            _ if begins.contains('\n') => begins.clone(),
            Kind::Children => String::new(),
            _ => " ".into(),
        };
        let sign = match kind {
            _ if !kind.in_front() => String::new(),
            _ if several => self.before(side, first.toks.end),
            _ => " ".into(),
        };
        let closed = kind != Kind::Effects && last.toks.end < group.toks.end;
        Layout { first: begins, next, sign, closed, end: self.before(side, group.toks.end) }
    }

    /// What stands before an item of a side's group that isn't the first here.
    pub(super) fn next(&self, layout: &Layout, kind: Kind, (side, group): (usize, &Group), item: &Item) -> String {
        // Between children the text may go on, and each part of a definition has a place of its own.
        let own = match kind {
            Kind::Definition => true,
            Kind::Children => self.in_lines(side, group) || !layout.next.contains('\n'),
            _ => false,
        };
        if own && !std::ptr::eq(item, &group.items[0]) { self.before(side, item.toks.start) } else { layout.next.clone() }
    }

    /// What is written, line by line.
    pub(super) fn lines(mut self) -> Vec<Part> {
        self.push("\n");
        let mut out: Vec<Part> = vec![];
        let mut put = |part: Part| match (out.last_mut(), part) {
            (_, Part::Same(lines)) if lines.is_empty() => {}
            (Some(Part::Same(all)), Part::Same(lines)) => all.push_str(&lines),
            (_, part) => out.push(part),
        };
        // The lines that aren't at their end yet: as they were, and both ways.
        let mut open = [const { String::new() }; 3];
        for part in self.out {
            let text = match part {
                Part::Either { was, ways } => {
                    open.iter_mut().zip([&was].into_iter().chain(&ways)).for_each(|(open, text)| open.push_str(text));
                    continue;
                }
                Part::Same(text) => text,
            };
            let Some(first) = text.find('\n').map(|i| i + 1) else {
                open.iter_mut().for_each(|open| open.push_str(&text));
                continue;
            };
            open.iter_mut().for_each(|open| open.push_str(&text[..first]));
            let texts = open.each_ref().map(String::as_str);
            let (before, after) = alike(&texts);
            put(Part::Same(texts[0][..before].into()));
            let [was, one, other] = texts.map(|t| t[before..t.len() - after].to_string());
            put(if one == other { Part::Same(one) } else { Part::Either { was, ways: vec![one, other] } });
            put(Part::Same(texts[0][texts[0].len() - after..].into()));
            let last = text.rfind('\n').map_or(0, |i| i + 1);
            put(Part::Same(text[first..last].into()));
            open = [&text[last..]; 3].map(str::to_string);
        }
        out
    }
}

fn spaces(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

/// How much of some texts is lines that all of them begin with, and how much of what is left then
/// is lines that all of them end with.
pub(super) fn alike(texts: &[&str]) -> (usize, usize) {
    let Some((one, others)) = texts.split_first() else { return (0, 0) };
    let mut before = 0;
    for line in one.split_inclusive('\n').take_while(|line| line.ends_with('\n')) {
        if !others.iter().all(|text| text[before..].starts_with(line)) {
            break;
        }
        before += line.len();
    }
    let mut after = 0;
    for line in one[before..].split_inclusive('\n').rev() {
        let is_last = |text: &&str| text[before..text.len() - after].strip_suffix(line).is_some_and(|rest| rest.is_empty() || rest.ends_with('\n'));
        if !others.iter().all(is_last) {
            break;
        }
        after += line.len();
    }
    (before, after)
}
