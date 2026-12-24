//! One definition with what two sides changed in it, each without knowing of the other.
//!
//! Code is read as things within things: the statements of a block, the arms of a `match`, the
//! fields of a record, the elements of a list, the children of an element, what `a && b` asks. A
//! thing that only one side changed is taken from that side, however deep in others it is.
//!
//! What both added at one place stays where its order says nothing: fields, variants, methods,
//! effects, arms of which only one can fit, routes. It stands in the order of what it says, each
//! side's in the order it gave it, so it makes no difference which side comes first, or in what
//! order three are put together. Elements next to each other stay too, all of one side's before
//! the other's: their order only shows.
//!
//! Somebody has to decide, and there is no such definition, where both changed one spot: the
//! words of one statement (or field, or element..) that aren't in a thing of its own, a thing
//! that one of them took out or replaced, two things of one name, what a block gives, or one
//! place among statements, arguments, words or whatever else has an order. [`either`] has such a
//! spot both ways, and all else as it is once somebody decided.
//!
//! This goes by how code is written, not by what it means. Whether the result fits together is
//! for the checker to say.

mod layout;
mod tree;

use crate::lexer::T;
use crate::parser::parse_program;
use crate::surface::Decl;
use layout::{Text, alike};
use std::collections::HashMap;
use std::mem::{Discriminant, discriminant};
use std::ops::Range;
use std::rc::Rc;
use tree::{Code, Group, Item, Kind, Node, Numbers};

/// How much it compares before it gives up, in words.
const MOST: usize = 20_000_000;

/// How much two things have in common, in percent of their words, if one was made from the other.
const ALIKE: usize = 50;

/// The three texts, by their place in every `[_; 3]`.
const BASE: usize = 0;
const ONE: usize = 1;
const OTHER: usize = 2;

/// Lines of a definition that two sides changed, each with its end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Part {
    /// These are there whoever decides.
    Same(String),
    /// Both changed what stands here. Any of these may be nothing.
    Either {
        /// As it was before, but for what only one changed around it.
        was: String,
        /// As the one has it, and as the other does.
        ways: Vec<String>,
    },
}

/// The definition `base` with what `one` and `other` changed in it. None if they changed the same
/// spot, or if the three aren't each the source of one definition, of the same name.
pub fn both(base: &str, one: &str, other: &str) -> Option<String> {
    let mut code = String::new();
    for part in parts(base, one, other, false)? {
        match part {
            Part::Same(lines) => code += &lines,
            Part::Either { .. } => return None,
        }
    }
    code.pop();
    Some(code)
}

/// The definition `base` with what `one` and `other` changed in it, and each spot that both
/// changed both ways. None if the three aren't each the source of one definition, of the same
/// name, or have too little in common to say.
pub fn either(base: &str, one: &str, other: &str) -> Option<Vec<Part>> {
    parts(base, one, other, true)
}

/// Every version of a definition whole, but for the lines that all of them begin and end with.
/// `was`: what it was before, if that is known. One that is gone has no text.
pub fn whole(was: Option<&str>, ways: &[String]) -> Vec<Part> {
    let ended = |text: &str| if text.is_empty() || text.ends_with('\n') { text.to_string() } else { format!("{text}\n") };
    let (was, ways) = (was.map(ended), ways.iter().map(|way| ended(way)).collect::<Vec<_>>());
    let Some(one) = ways.first() else { return vec![] };
    let (before, after) = alike(&was.iter().chain(&ways).map(String::as_str).collect::<Vec<_>>());
    let own = |text: &String| text[before..text.len() - after].to_string();
    let between = if ways.iter().all(|way| way == one) {
        Part::Same(own(one))
    } else {
        Part::Either { was: was.as_ref().map(own).unwrap_or_default(), ways: ways.iter().map(own).collect() }
    };
    let parts = [Part::Same(one[..before].into()), between, Part::Same(one[one.len() - after..].into())];
    parts.into_iter().filter(|part| !matches!(part, Part::Same(lines) if lines.is_empty())).collect()
}

/// Whether to go `on` where both changed one spot.
fn parts(base: &str, one: &str, other: &str, on: bool) -> Option<Vec<Part>> {
    let what = defined(base)?;
    if [one, other].iter().any(|text| defined(text).as_ref() != Some(&what)) {
        return None;
    }
    let mut numbers = Numbers::default();
    let mut read = |text| Code::read(text, &mut numbers).ok();
    let sides = [read(base)?, read(one)?, read(other)?];
    let mut writer = Writer { text: Text::new(&sides), on, words: HashMap::new(), left: MOST };
    writer.group([&sides[BASE].whole, &sides[ONE].whole, &sides[OTHER].whole])?;
    let parts = writer.text.lines();
    let taken = |way: usize| -> String { parts.iter().map(|part| part.taken(way)).collect() };
    (0..2).all(|way| defined(&taken(way)).as_ref() == Some(&what)).then_some(parts)
}

impl Part {
    /// These lines as one side has them.
    pub fn taken(&self, way: usize) -> &str {
        match self {
            Part::Same(lines) => lines,
            Part::Either { ways, .. } => &ways[way],
        }
    }
}

/// What a text defines, if it is one thing.
fn defined(text: &str) -> Option<(Discriminant<Decl>, String)> {
    match parse_program(text).ok()?.as_slice() {
        [d] => Some((discriminant(d), d.name().to_string())),
        _ => None,
    }
}

/// What became of the items of a group on one side.
struct Became<'a> {
    /// What each is there. None: it was taken out.
    now: Vec<Option<&'a Item>>,
    /// What was added before each, and after the last.
    added: Vec<Vec<&'a Item>>,
}

/// An item of the result.
struct Pick<'a> {
    /// Which one of the base it was. None: it is new.
    was: Option<usize>,
    how: How<'a>,
}

enum How<'a> {
    /// As it is on this side.
    Of(usize, &'a Item),
    /// Changed on both sides, each another part of it.
    Both(Plan<'a>),
    /// Both changed what stands here: what was there and what each has there, if anything.
    Either([Vec<&'a Item>; 3]),
}

/// An item with what both sides changed in it.
struct Plan<'a> {
    items: [&'a Item; 3],
    /// Whose words it has.
    side: usize,
    steps: Vec<Step<'a>>,
}

/// Something of an item: on the side whose words it has, or a group with what both changed in it.
enum Step<'a> {
    Word(&'a Range<usize>),
    Whole(&'a Group),
    Both([&'a Group; 3]),
}

struct Writer<'a> {
    text: Text<'a>,
    /// Whether to write what both changed both ways, or to give up.
    on: bool,
    /// The words of what was compared, by side and tokens.
    words: HashMap<(usize, Range<usize>), Rc<[u32]>>,
    /// How much more it compares.
    left: usize,
}

impl<'a> Writer<'a> {
    /// Writes what is in a group with what both sides changed there.
    fn group(&mut self, groups: [&'a Group; 3]) -> Option<()> {
        let [b, o, t] = groups;
        if o.id == b.id || t.id == b.id || o.id == t.id {
            let side = if o.id == b.id { OTHER } else { ONE };
            self.text.whole(side, groups[side]);
            return Some(());
        }
        // One that is empty may be of any kind.
        let mut kinds = groups.iter().filter(|g| !g.items.is_empty()).map(|g| g.kind);
        let kind = kinds.next()?;
        let picks = if kinds.any(|k| k != kind) { None } else { self.picks(kind, groups)? };
        let Some((picks, gives)) = picks else {
            self.on.then(|| self.text.either(|text, side| text.whole(side, groups[side])))?;
            self.text.gap = Some(String::new());
            return Some(());
        };
        let layout = self.text.layout(kind, groups);
        let closed = if kind == Kind::Block { !gives } else { layout.closed };
        let sign = kind.between();
        // Every item has its sign, or there is one between any two.
        let each = closed || sign.is_empty();
        let effects = kind == Kind::Effects && !picks.is_empty();
        if effects {
            self.text.push(" / {");
        }
        // What stands before the first, until that is written.
        let mut first = Some(self.text.gap.take().unwrap_or_else(|| layout.first.clone()));
        for (i, pick) in picks.iter().enumerate() {
            let gap = |text: &Text, first: Option<String>, side: usize, item: &Item| {
                first.unwrap_or_else(|| {
                    let next = text.next(&layout, kind, (side, groups[side]), item);
                    if each { next } else { [&layout.sign, sign, &next].concat() }
                })
            };
            match &pick.how {
                How::Of(side, item) => self.text.item(&gap(&self.text, first.take(), *side, item), *side, item),
                How::Both(plan) => {
                    let gap = gap(&self.text, first.take(), plan.side, plan.items[plan.side]);
                    self.item(&gap, plan)?;
                }
                How::Either(ways) => {
                    // Whatever follows doesn't know then whether something stands before it.
                    let open = !each && first.is_some() && i + 1 < picks.len() && ways.iter().any(|items| items.is_empty());
                    let begins = first.take();
                    self.text.either(|text, side| {
                        let mut first = begins.clone();
                        for item in &ways[side] {
                            let before = if open { first.take().or(Some(String::new())) } else { first.take() };
                            text.item(&gap(text, before, side, item), side, item);
                            if open {
                                text.push(&gap(text, None, side, item));
                            } else if each {
                                text.push(sign);
                            }
                        }
                        text.push(first.filter(|_| open).as_deref().unwrap_or_default());
                    });
                    first = open.then(String::new);
                    continue;
                }
            }
            if each {
                self.text.push(sign);
            }
        }
        self.text.push(if effects { "}" } else { "" });
        self.text.gap = Some(if picks.is_empty() && !matches!(kind, Kind::Effects) { String::new() } else { layout.end });
        Some(())
    }

    /// The items of a group with what both sides changed there, and whether the last one is what a
    /// block gives. None: that is no such group, and both changed all of it.
    fn picks(&mut self, kind: Kind, groups: [&'a Group; 3]) -> Option<Option<(Vec<Pick<'a>>, bool)>> {
        let [_, o, t] = groups;
        let items = self.in_order(kind, groups)?;
        let became = [self.became(&items[BASE], (ONE, &items[ONE]))?, self.became(&items[BASE], (OTHER, &items[OTHER]))?];
        let Some(gives) = value(groups, &became) else { return Some(None) };
        // Between words, elements are part of a sentence.
        let texts = kind == Kind::Children && (0..3).any(|side| groups[side].items.iter().any(|x| self.is_text(side, x)));
        let mut picks: Vec<Pick<'a>> = vec![];
        for i in 0..=items[BASE].len() {
            self.added(kind, became.each_ref().map(|x| &*x.added[i]), texts, &mut picks)?;
            let Some(&was) = items[BASE].get(i) else { break };
            let how = match became.each_ref().map(|x| x.now[i]) {
                [Some(o), Some(t)] if o.id == was.id => How::Of(OTHER, t),
                [Some(o), Some(t)] if t.id == was.id || t.id == o.id => How::Of(ONE, o),
                [Some(o), Some(t)] => match self.plan([was, o, t])? {
                    Some(plan) => How::Both(plan),
                    None => How::Either([was, o, t].map(|x| vec![x])),
                },
                // One took out what the other changed.
                [Some(o), None] if o.id != was.id => How::Either([vec![was], vec![o], vec![]]),
                [None, Some(t)] if t.id != was.id => How::Either([vec![was], vec![], vec![t]]),
                _ => continue,
            };
            picks.push(Pick { was: Some(i), how });
        }
        if !self.on && picks.iter().any(|p| matches!(p.how, How::Either(_))) {
            return None;
        }
        if let Some((side, value)) = gives {
            let was = became[side - ONE].now.iter().position(|x| x.is_some_and(|x| std::ptr::eq(x, value)));
            let is_value = |last: &Pick| last.was == was && (was.is_some() || matches!(last.how, How::Of(_, x) if x.id == value.id));
            if !picks.last().is_some_and(is_value) {
                return Some(None);
            }
        }
        let fit = each_once(kind, o, t, &picks) && !(kind == Kind::Children && self.texts_touch(&picks));
        Some(fit.then_some((picks, gives.is_some())))
    }

    /// The items of each side. Where printing has an order of its own, all are in that of the last
    /// side, and one that it hasn't is behind the one that it follows on its side.
    fn in_order(&mut self, kind: Kind, groups: [&'a Group; 3]) -> Option<[Vec<&'a Item>; 3]> {
        let mut sides = groups.map(|g| g.items.iter().collect::<Vec<_>>());
        if !kind.is_sorted() {
            return Some(sides);
        }
        let mut names: Vec<Option<u32>> = vec![];
        for side in [OTHER, BASE, ONE] {
            self.spend(sides[side].len() * names.len())?;
            let mut next = 0;
            for x in &sides[side] {
                next = names.iter().position(|name| *name == x.name).unwrap_or_else(|| {
                    names.insert(next, x.name);
                    next
                }) + 1;
            }
        }
        let at: HashMap<Option<u32>, usize> = names.into_iter().enumerate().map(|(i, name)| (name, i)).collect();
        sides.iter_mut().for_each(|items| items.sort_by_key(|x| at[&x.name]));
        Some(sides)
    }

    /// Picks what both sides added at one place. `texts`: whether there are any where this is.
    fn added(&mut self, kind: Kind, [one, other]: [&[&'a Item]; 2], texts: bool, picks: &mut Vec<Pick<'a>>) -> Option<()> {
        let alike = |(a, b): &(&&Item, &&Item)| a.id == b.id;
        let before = one.iter().zip(other).take_while(alike).count();
        let after = one[before..].iter().rev().zip(other[before..].iter().rev()).take_while(alike).count();
        let (mut o, mut t) = (&one[before..one.len() - after], &other[before..other.len() - after]);
        self.spend(o.len() * t.len())?;
        // Children stay with those that they came with.
        let in_one = kind == Kind::Children;
        let fit = |a: &Item, b: &Item| if in_one { !texts && a.id != b.id } else { a.free.is_some() && b.free.is_some() && a.free != b.free };
        let words = |side: usize, items: &[&Item]| self.text.sides[side].tokens(&(items[0].toks.start..items[items.len() - 1].toks.end));
        let new = |how| Pick { was: None, how };
        let mut pick = |side, items: &[&'a Item]| picks.extend(items.iter().map(|item| new(How::Of(side, item))));
        pick(ONE, &one[..before]);
        let same = &one[one.len() - after..];
        if o.iter().any(|a| t.iter().any(|b| !fit(a, b))) {
            picks.push(new(How::Either([vec![], o.to_vec(), t.to_vec()])));
            picks.extend(same.iter().map(|item| new(How::Of(ONE, item))));
            return Some(());
        }
        while !o.is_empty() && !t.is_empty() {
            let (o_next, o_rest) = o.split_at(if in_one { o.len() } else { 1 });
            let (t_next, t_rest) = t.split_at(if in_one { t.len() } else { 1 });
            if words(ONE, o_next).le(words(OTHER, t_next)) {
                pick(ONE, o_next);
                o = o_rest;
            } else {
                pick(OTHER, t_next);
                t = t_rest;
            }
        }
        pick(ONE, o);
        pick(OTHER, t);
        pick(ONE, same);
        Some(())
    }

    fn is_text(&self, side: usize, child: &Item) -> bool {
        self.text.sides[side].toks[child.toks.start].t == T::MText
    }

    /// Whether texts stand next to each other that didn't: in the result they are one.
    fn texts_touch(&self, picks: &[Pick]) -> bool {
        let text = |p: &Pick| match &p.how {
            How::Of(side, item) => self.is_text(*side, item),
            How::Both(_) => false,
            How::Either(ways) => [ONE, OTHER].into_iter().any(|side| ways[side].is_empty() || ways[side].iter().any(|x| self.is_text(side, x))),
        };
        picks.windows(2).any(|w| text(&w[0]) && text(&w[1]))
    }

    /// How to write an item with what both sides changed in it. None if both changed its words, or
    /// one thing in it.
    fn plan(&mut self, items: [&'a Item; 3]) -> Option<Option<Plan<'a>>> {
        let [b, o, t] = items;
        let [base, one, other] = items.map(own_words);
        // With other words, another name and little else in common it is another thing.
        for (side, x, own) in [(ONE, o, &one), (OTHER, t, &other)] {
            if *own != base && (b.name.is_none() || b.name != x.name) && self.alike((BASE, &b.toks), (side, &x.toks))? < ALIKE {
                return Some(None);
            }
        }
        // Its own words are those of the side that changed them.
        let side = match () {
            _ if one == base => OTHER,
            _ if other == base || other == one => ONE,
            _ => return Some(None),
        };
        let (from, by) = (items[side], items[ONE + OTHER - side]);
        let now: Vec<Option<usize>> = if one == base && other == base { (0..b.nodes.len()).map(Some).collect() } else { self.nodes(b, (side, from))? };
        // The one side's group for each of the base, and the other's.
        let by_has = |k: usize| if own_words(by) == base { Some(k) } else { now[k] };
        for (k, was) in b.nodes.iter().enumerate() {
            if let (Node::Group(was), None, Some(Node::Group(x))) = (was, now[k], by_has(k).map(|j| &by.nodes[j]))
                && x.id != was.id
            {
                return Some(None);
            }
        }
        let mut steps = vec![];
        for (j, node) in from.nodes.iter().enumerate() {
            let group = match node {
                Node::Word(_, toks) => {
                    steps.push(Step::Word(toks));
                    continue;
                }
                Node::Group(group) => group,
            };
            let was = now.iter().position(|x| *x == Some(j));
            steps.push(match (was.map(|k| &b.nodes[k]), was.and_then(by_has).or((one == other).then_some(j)).map(|j| &by.nodes[j])) {
                (Some(Node::Group(was)), Some(Node::Group(x))) => {
                    let mut groups = [was, group, group];
                    groups[ONE + OTHER - side] = x;
                    Step::Both(groups)
                }
                // Both have it, and the base hasn't.
                (None, Some(Node::Group(x))) if x.id != group.id => return Some(None),
                _ => Step::Whole(group),
            });
        }
        Some(Some(Plan { items, side, steps }))
    }

    /// Writes an item that both sides changed, after `gap`.
    fn item(&mut self, gap: &str, plan: &Plan<'a>) -> Option<()> {
        let [b, o, t] = plan.items;
        let was = self.text.begin(gap, &[(BASE, b), (ONE, o), (OTHER, t)]);
        for step in &plan.steps {
            match step {
                Step::Word(toks) => self.text.copy(plan.side, toks),
                Step::Whole(group) => self.text.whole(plan.side, group),
                Step::Both(groups) => self.group(*groups)?,
            }
        }
        self.text.end(was);
        Some(())
    }
}

/// An item's own words and signs, with a gap for each group.
fn own_words(item: &Item) -> Vec<Option<u32>> {
    item.nodes.iter().map(|n| if let Node::Word(id, _) = n { Some(*id) } else { None }).collect()
}

/// What the block gives in the end: whose last statement it is. None if both say it anew.
fn value<'a>([b, o, t]: [&'a Group; 3], became: &[Became<'a>; 2]) -> Option<Option<(usize, &'a Item)>> {
    let says = |side: usize, x: &'a Group| x.items.last().filter(|_| x.gives).map(|item| (side, item));
    let keeps = |x: &'a Group, became: &Became<'a>| match (says(BASE, b), says(BASE, x)) {
        (None, None) => true,
        (Some(_), Some((_, now))) => matches!(became.now.last(), Some(Some(last)) if std::ptr::eq(*last, now)),
        _ => false,
    };
    let (one, other) = (says(ONE, o), says(OTHER, t));
    if keeps(o, &became[0]) {
        return Some(other);
    }
    let same = one.map(|(_, item)| item.id) == other.map(|(_, item)| item.id);
    (same || keeps(t, &became[1])).then_some(one)
}

/// Whether nothing is there twice that is there once on each side.
fn each_once(kind: Kind, o: &Group, t: &Group, picks: &[Pick]) -> bool {
    if kind.has_places() {
        return true;
    }
    // A child that says little, such as a space or a line, may well be there often.
    let called = |i: &Item| i.name.map(|n| (true, n)).or((kind != Kind::Children || i.toks.len() > 4).then_some((false, i.id)));
    let count = |items: &mut dyn Iterator<Item = Option<(bool, u32)>>| {
        let mut counts: HashMap<(bool, u32), usize> = HashMap::new();
        items.flatten().for_each(|name| *counts.entry(name).or_default() += 1);
        counts
    };
    let [one, other] = [o, t].map(|x| count(&mut x.items.iter().map(called)));
    let all = [ONE, OTHER].map(|side| {
        count(&mut picks.iter().flat_map(|p| match &p.how {
            How::Of(_, item) => vec![called(item)],
            How::Both(Plan { items: [b, o, t], .. }) => vec![if o.name == b.name { t.name } else { o.name }.map(|n| (true, n))],
            How::Either(ways) => ways[side].iter().map(|item| called(item)).collect(),
        }))
    });
    let of = |counts: &HashMap<(bool, u32), usize>, name| counts.get(name).copied().unwrap_or(0);
    all.iter().flatten().all(|(name, n)| *n <= of(&one, name).max(of(&other, name)))
}

/// Which thing is which: what two texts have in common.
impl<'a> Writer<'a> {
    fn spend(&mut self, much: usize) -> Option<()> {
        self.left = self.left.checked_sub(much)?;
        Some(())
    }

    fn words(&mut self, side: usize, toks: &Range<usize>) -> Option<Rc<[u32]>> {
        if let Some(words) = self.words.get(&(side, toks.clone())) {
            return Some(words.clone());
        }
        self.spend(toks.len())?;
        let words: Rc<[u32]> = self.text.sides[side].words(toks).into();
        self.words.insert((side, toks.clone()), words.clone());
        Some(words)
    }

    /// How much of their words two things share, in percent.
    fn alike(&mut self, (a_of, a): (usize, &Range<usize>), (b_of, b): (usize, &Range<usize>)) -> Option<usize> {
        let (a, b) = (self.words(a_of, a)?, self.words(b_of, b)?);
        self.spend(a.len() + b.len())?;
        let (mut i, mut j, mut shared) = (0, 0, 0);
        while i < a.len() && j < b.len() {
            match a[i].cmp(&b[j]) {
                std::cmp::Ordering::Less => i += 1,
                std::cmp::Ordering::Greater => j += 1,
                std::cmp::Ordering::Equal => (i, j, shared) = (i + 1, j + 1, shared + 1),
            }
        }
        Some(if a.is_empty() && b.is_empty() { 100 } else { 200 * shared / (a.len() + b.len()) })
    }

    /// How much it is worth to say that one thing became the other. More for what says more.
    fn worth(&mut self, a: (usize, &Range<usize>), b: (usize, &Range<usize>)) -> Option<usize> {
        let size = (self.words(a.0, a.1)?.len() + self.words(b.0, b.1)?.len()).div_ceil(2).clamp(1, 50);
        Some(self.alike(a, b)? * size)
    }

    fn became(&mut self, from: &[&'a Item], (side, to): (usize, &[&'a Item])) -> Option<Became<'a>> {
        let pairs = self.pairs(
            from.len(),
            to.len(),
            |i, j| from[i].id == to[j].id,
            |w, i, j| {
                let (a, b) = (from[i], to[j]);
                let named = a.name.is_some() && a.name == b.name;
                let alike = w.alike((BASE, &a.toks), (side, &b.toks))?;
                // What stands where something else stood took its place.
                if !named && alike < ALIKE {
                    return Some(1 + alike);
                }
                Some(100 * (w.worth((BASE, &a.toks), (side, &b.toks))? + 50 * usize::from(named || a.id == b.id)))
            },
        )?;
        let mut next = 0;
        let mut added = vec![];
        for j in &pairs {
            let until = j.unwrap_or(next);
            added.push(to[next..until].to_vec());
            next = until + usize::from(j.is_some());
        }
        added.push(to[next..].to_vec());
        Some(Became { now: pairs.iter().map(|j| j.map(|j| to[j])).collect(), added })
    }

    /// Which node of `x` each node of `b` is, for two items that don't have the same words.
    fn nodes(&mut self, b: &'a Item, (side, x): (usize, &'a Item)) -> Option<Vec<Option<usize>>> {
        let (was, now) = (own_words(b), own_words(x));
        // Arguments belong to what is called, and other groups to the sign that opens them.
        let fit = |i: usize, j: usize| match (&b.nodes[i], &x.nodes[j]) {
            (Node::Word(a, _), Node::Word(b, _)) => a == b,
            (Node::Group(a), Node::Group(b)) if a.kind == b.kind && a.kind == Kind::Attributes => true,
            (Node::Group(a), Node::Group(_)) => {
                let signs = if matches!(a.kind, Kind::Args | Kind::TypeArgs) { 2 } else { 1 };
                was[i.saturating_sub(signs)..i] == now[j.saturating_sub(signs)..j]
            }
            _ => false,
        };
        let same = |i: usize, j: usize| match (&b.nodes[i], &x.nodes[j]) {
            (Node::Group(a), Node::Group(b)) => a.id == b.id && fit(i, j),
            _ => fit(i, j),
        };
        self.pairs(b.nodes.len(), x.nodes.len(), same, |w, i, j| match (&b.nodes[i], &x.nodes[j]) {
            _ if !fit(i, j) => Some(0),
            (Node::Group(a), Node::Group(b)) => Some(w.worth((BASE, &a.toks), (side, &b.toks))? + 1),
            (Node::Word(_, toks), _) => Some(if w.words(BASE, toks)?.is_empty() { 20 } else { 100 }),
            _ => Some(0),
        })
    }

    /// Pairs the things of two lists in their order, for the most `worth`. 0: they are no pair.
    fn pairs(
        &mut self,
        n: usize,
        m: usize,
        same: impl Fn(usize, usize) -> bool,
        worth: impl Fn(&mut Self, usize, usize) -> Option<usize>,
    ) -> Option<Vec<Option<usize>>> {
        let before = (0..n.min(m)).take_while(|i| same(*i, *i)).count();
        let after = (1..=n.min(m) - before).take_while(|i| same(n - i, m - i)).count();
        let (rows, cols) = (n - before - after, m - before - after);
        self.spend(rows * cols)?;
        // The most that can be had from the i-th and the j-th on.
        let mut most = vec![0usize; (rows + 1) * (cols + 1)];
        let mut worths = vec![0usize; rows * cols];
        for i in (0..rows).rev() {
            for j in (0..cols).rev() {
                let pair = worth(self, before + i, before + j)?;
                worths[i * cols + j] = pair;
                let paired = if pair > 0 { pair + most[(i + 1) * (cols + 1) + j + 1] } else { 0 };
                most[i * (cols + 1) + j] = paired.max(most[(i + 1) * (cols + 1) + j]).max(most[i * (cols + 1) + j + 1]);
            }
        }
        let mut pairs: Vec<Option<usize>> = (0..before).map(Some).collect();
        let (mut i, mut j) = (0, 0);
        while i < rows {
            let here = most[i * (cols + 1) + j];
            if j < cols && worths[i * cols + j] > 0 && here == worths[i * cols + j] + most[(i + 1) * (cols + 1) + j + 1] {
                pairs.push(Some(before + j));
                (i, j) = (i + 1, j + 1);
            } else if j < cols && here == most[i * (cols + 1) + j + 1] {
                j += 1;
            } else {
                pairs.push(None);
                i += 1;
            }
        }
        pairs.extend((0..after).map(|k| Some(m - after + k)));
        Some(pairs)
    }
}
