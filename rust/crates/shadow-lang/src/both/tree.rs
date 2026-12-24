//! Code as things within things, for [`super::both`].

use crate::lexer::{MARKUP_VOID, PResult, T, Tok, lex};
use crate::parser::bin_prec;
use std::collections::HashMap;
use std::ops::Range;

/// How deep it looks into code. What is deeper counts as one word.
const MAX_DEPTH: usize = 200;

/// What a group of things is, and so what may happen to them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    /// One definition: each attribute above it, what it is, and each variant of a type.
    Definition,
    /// The statements of a block.
    Block,
    /// The fields of a record, or of its type or pattern.
    Fields,
    /// The arms of a `match`.
    Arms,
    /// The clauses of a handler.
    Clauses,
    /// The methods of a trait, an effect or an impl.
    Methods,
    /// What the rows of a table come from.
    Migrations,
    /// What a function does, its signs included: ` / {Db, Net}`. It is there, and empty, for a function that does nothing.
    Effects,
    /// What `#[..]` says of a definition or a field.
    Marks,
    List,
    /// Between `(` and `)`, where a place counts.
    Args,
    /// Between `<` and `>`, where a place counts.
    TypeArgs,
    /// The attributes of an element.
    Attributes,
    /// The children of an element.
    Children,
    /// The one value in `{..}` of an element, or what an `if` asks.
    Value,
    /// The steps of `a |> b |> c`.
    Steps,
    /// What `a || b || c` asks.
    Any,
    /// What `a && b && c` asks.
    All,
    /// The parts of `a ++ b ++ c`.
    Joined,
}

impl Kind {
    /// What stands between two of them.
    pub(super) fn between(self) -> &'static str {
        match self {
            Kind::Block => ";",
            Kind::Steps => "|>",
            Kind::Any => "||",
            Kind::All => "&&",
            Kind::Joined => "++",
            Kind::Definition | Kind::Methods | Kind::Migrations | Kind::Attributes | Kind::Children | Kind::Value => "",
            _ => ",",
        }
    }

    /// Whether that begins the next one, and not ends the last.
    pub(super) fn in_front(self) -> bool {
        matches!(self, Kind::Steps | Kind::Any | Kind::All | Kind::Joined)
    }

    /// Whether what is said twice in it is two things, for the place that each has.
    pub(super) fn has_places(self) -> bool {
        matches!(self, Kind::Args | Kind::TypeArgs | Kind::Value | Kind::Joined)
    }
}

/// A word or a sign, or a group.
#[derive(Debug)]
pub(super) enum Node {
    /// Its number and its tokens. A text with `${..}` in it is one word.
    Word(u32, Range<usize>),
    Group(Group),
}

#[derive(Debug)]
pub(super) struct Group {
    /// The same number for the same code.
    pub(super) id: u32,
    pub(super) kind: Kind,
    pub(super) items: Vec<Item>,
    /// Whether the last statement of a block is its value.
    pub(super) gives: bool,
    pub(super) toks: Range<usize>,
}

/// A statement, a field, an argument, a child...
#[derive(Debug)]
pub(super) struct Item {
    /// The same number for the same code.
    pub(super) id: u32,
    /// What it is called in its group, which can't have two of that name.
    pub(super) name: Option<u32>,
    /// It makes no difference whether it stands before or behind what has another number here.
    /// None: its place may matter.
    pub(super) free: Option<u32>,
    pub(super) nodes: Vec<Node>,
    pub(super) toks: Range<usize>,
}

/// What code says, whoever's it is.
#[derive(Debug, PartialEq, Eq, Hash)]
enum Says {
    Token(T, String, u64),
    Text(Vec<u32>),
    Group(Kind, bool, Vec<u32>),
    Item(Vec<u32>),
    Name(Vec<u32>),
    /// What a definition is, next to its attributes and variants.
    Head,
    /// Who may look inside a type.
    Friends,
}

/// The numbers of all that was read, whichever text it is in.
#[derive(Debug, Default)]
pub(super) struct Numbers(HashMap<Says, u32>);

impl Numbers {
    fn of(&mut self, says: Says) -> u32 {
        let next = self.0.len() as u32;
        *self.0.entry(says).or_insert(next)
    }
}

/// One text that defines something, as things within things.
#[derive(Debug)]
pub(super) struct Code<'a> {
    pub(super) text: &'a str,
    pub(super) toks: Vec<Tok>,
    /// The bytes of each token.
    pub(super) at: Vec<Range<usize>>,
    pub(super) whole: Group,
    /// The number of each token that says something, which a sign by itself doesn't.
    words: Vec<Option<u32>>,
}

impl<'a> Code<'a> {
    pub(super) fn read(text: &'a str, numbers: &mut Numbers) -> PResult<Code<'a>> {
        let mut toks = lex(text)?;
        toks.pop();
        let ids: Vec<u32> = toks.iter().map(|t| numbers.of(Says::Token(t.t, t.v.clone(), t.num))).collect();
        let signs = [T::Sym, T::MEnd, T::MClose];
        let words = toks.iter().zip(&ids).map(|(t, id)| (!signs.contains(&t.t)).then_some(*id)).collect();
        let ends = Ends::of(&toks);
        let whole = Reader { toks: &toks, ids: &ids, ends: &ends, numbers, i: 0, depth: 0 }.group(Kind::Definition, toks.len());
        Ok(Code { text, at: places(text, &toks), toks, whole, words })
    }

    /// What stands before a token, or after the last.
    pub(super) fn gap(&self, i: usize) -> &'a str {
        match i.checked_sub(1).zip(self.at.get(i)) {
            Some((before, at)) => &self.text[self.at[before].end..at.start],
            None => "",
        }
    }

    /// How far in the line is that a token begins on.
    pub(super) fn indent(&self, i: usize) -> usize {
        let before = &self.text[..self.at[i].start];
        let line = &self.text[before.rfind('\n').map_or(0, |i| i + 1)..];
        line.len() - line.trim_start_matches(' ').len()
    }

    /// These tokens as they are written.
    pub(super) fn tokens<'s>(&'s self, toks: &Range<usize>) -> impl Iterator<Item = &'a str> + use<'s, 'a> {
        self.at[toks.clone()].iter().map(|at| &self.text[at.clone()])
    }

    /// The words among these tokens, sorted.
    pub(super) fn words(&self, toks: &Range<usize>) -> Vec<u32> {
        let mut words: Vec<u32> = self.words[toks.clone()].iter().copied().flatten().collect();
        words.sort_unstable();
        words
    }
}

/// The bytes of each token. Tokens are in the order of the text, and their columns count UTF-16 units.
fn places(text: &str, toks: &[Tok]) -> Vec<Range<usize>> {
    let mut rest = text.char_indices().peekable();
    let (mut line, mut col) = (1, 1);
    let mut byte = |line_of: u32, col_of: u32| {
        while (line, col) < (line_of, col_of)
            && let Some((_, c)) = rest.next()
        {
            (line, col) = if c == '\n' { (line + 1, 1) } else { (line, col + c.len_utf16() as u32) };
        }
        rest.peek().map_or(text.len(), |(i, _)| *i)
    };
    toks.iter().map(|t| byte(t.pos.line, t.pos.col)..byte(t.end.line, t.end.col)).collect()
}

/// Where what a token begins ends, by the number of that token.
#[derive(Default)]
struct Ends {
    /// `(`, `[`, `{` and `<`, and whether a `;` or a `,` stands between what is in them.
    groups: HashMap<usize, Pair>,
    /// The last token of a text with `${..}` in it.
    texts: HashMap<usize, usize>,
    /// An element's `>` or `/>`, and its closing tag.
    elements: HashMap<usize, (Option<usize>, Option<usize>)>,
}

#[derive(Clone, Copy, Default)]
struct Pair {
    close: usize,
    semicolon: bool,
    comma: bool,
}

impl Ends {
    fn of(toks: &[Tok]) -> Ends {
        let mut ends = Ends::default();
        let (mut open, mut texts, mut elements): (Vec<(usize, Pair)>, Vec<usize>, Vec<usize>) = (vec![], vec![], vec![]);
        for (i, t) in toks.iter().enumerate() {
            match t.t {
                T::TextStart => texts.push(i),
                T::TextEnd => _ = texts.pop().map(|from| ends.texts.insert(from, i)),
                T::MOpen => {
                    ends.elements.insert(i, (None, None));
                    elements.push(i);
                }
                T::MEnd => {
                    let Some(&of) = elements.last() else { continue };
                    ends.elements.entry(of).or_default().0 = Some(i);
                    if t.v == "/>" || MARKUP_VOID.contains(&toks[of].v.as_str()) {
                        elements.pop();
                    }
                }
                T::MClose => _ = elements.pop().map(|of| ends.elements.entry(of).or_default().1 = Some(i)),
                T::Sym => {
                    let types = |open: &Vec<(usize, Pair)>| open.last().is_some_and(|(from, _)| toks[*from].v == "<");
                    match t.v.as_str() {
                        "(" | "[" | "{" | "#[" => open.push((i, Pair::default())),
                        // Right after a name it opens one. Where it compares, there is a space.
                        "<" if i > 0 && toks[i - 1].t == T::Ident && toks[i - 1].end == t.pos => open.push((i, Pair::default())),
                        ")" | "]" | "}" => {
                            while types(&open) {
                                open.pop();
                            }
                            open.pop().map(|(from, pair)| ends.groups.insert(from, Pair { close: i, ..pair }));
                        }
                        ">" if types(&open) => _ = open.pop().map(|(from, pair)| ends.groups.insert(from, Pair { close: i, ..pair })),
                        "," => open.last_mut().into_iter().for_each(|(_, pair)| pair.comma = true),
                        ";" => open.last_mut().into_iter().for_each(|(_, pair)| pair.semicolon = true),
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        ends
    }
}

struct Reader<'a> {
    toks: &'a [Tok],
    ids: &'a [u32],
    ends: &'a Ends,
    numbers: &'a mut Numbers,
    /// The next token.
    i: usize,
    depth: usize,
}

impl Reader<'_> {
    fn sign(&self, i: usize, sign: &str) -> bool {
        self.toks.get(i).is_some_and(|t| t.is_sym(sign))
    }

    fn word(&self, i: usize, words: &[&str]) -> bool {
        self.toks.get(i).is_some_and(|t| t.t == T::Ident && words.contains(&t.v.as_str()))
    }

    /// Whether a function with a name begins here: a type has none, as in `fn(Int) -> Int`.
    fn function(&self, i: usize) -> bool {
        self.word(i, &["fn"]) && self.toks.get(i + 1).is_some_and(|t| t.t == T::Ident)
    }

    /// All up to the token `end`.
    fn group(&mut self, kind: Kind, end: usize) -> Group {
        let from = self.i;
        let (mut items, mut gives) = (vec![], false);
        self.depth += 1;
        while self.i < end {
            let first = self.i;
            let nodes = self.nodes(kind, end);
            let toks = first..self.i;
            let ended = self.i < end && self.separates(kind, self.i);
            if ended {
                self.i += 1;
            }
            if !toks.is_empty() {
                gives = kind == Kind::Block && !ended;
                items.push(self.item(kind, nodes, toks));
            }
        }
        self.depth -= 1;
        let id = self.numbers.of(Says::Group(kind, gives, items.iter().map(|i| i.id).collect()));
        Group { id, kind, items, gives, toks: from..end }
    }

    fn separates(&self, kind: Kind, i: usize) -> bool {
        match kind {
            Kind::Definition => false,
            Kind::Steps | Kind::Any | Kind::All | Kind::Joined => self.sign(i, kind.between()),
            _ => self.sign(i, ",") || self.sign(i, ";"),
        }
    }

    fn item(&mut self, kind: Kind, nodes: Vec<Node>, toks: Range<usize>) -> Item {
        let id = self.numbers.of(Says::Item(numbers_of(&nodes)));
        let name = self.name(kind, &nodes).map(|says| self.numbers.of(says));
        let free = match kind {
            Kind::Definition | Kind::Fields | Kind::Clauses | Kind::Methods | Kind::Migrations | Kind::Effects | Kind::Marks | Kind::Attributes => {
                name.or(Some(id))
            }
            // A value fits one of two literals or constructors at most.
            Kind::Arms if self.only_for_some(toks.start) => Some(self.numbers.of(Says::Name(self.up_to(self.until(&nodes, "=>"), "(")))),
            // The more exact of two routes answers, wherever they stand.
            Kind::List if self.word(toks.start, &["Route"]) => name,
            _ => None,
        };
        Item { id, name, free, nodes, toks }
    }

    /// Whether the pattern that begins here is a literal, or has a constructor.
    fn only_for_some(&self, i: usize) -> bool {
        let name = self.toks[i..].iter().take_while(|t| t.t == T::Ident || t.is_sym(".")).last();
        let constructor = name.is_some_and(|t| t.v.starts_with(|c: char| c.is_ascii_uppercase()));
        constructor || matches!(self.toks[i].t, T::Int | T::Text) || self.sign(i, "-") || self.word(i, &["true", "false"])
    }

    /// Whether these nodes begin with this sign or word.
    fn begin(&self, nodes: &[Node], with: &str) -> bool {
        matches!(nodes.first(), Some(Node::Word(_, at)) if matches!(self.toks[at.start].t, T::Sym | T::Ident) && self.toks[at.start].v == with)
    }

    /// These nodes up to this sign or word, or all.
    fn until<'n>(&self, nodes: &'n [Node], stop: &str) -> &'n [Node] {
        let end = (0..nodes.len()).find(|i| self.begin(&nodes[*i..], stop));
        &nodes[..end.unwrap_or(nodes.len())]
    }

    /// The numbers of these nodes up to this sign or word, or of all.
    fn up_to(&self, nodes: &[Node], stop: &str) -> Vec<u32> {
        numbers_of(self.until(nodes, stop))
    }

    /// These nodes without the attributes before them: `#[was("sku")] code: Text` is about `code`.
    fn bare<'n>(&self, nodes: &'n [Node]) -> &'n [Node] {
        if self.begin(nodes, "#[") { nodes.get(3..).unwrap_or_default() } else { nodes }
    }

    fn name(&self, kind: Kind, nodes: &[Node]) -> Option<Says> {
        let name = match kind {
            Kind::Definition if self.begin(nodes, "#[") => return None,
            Kind::Definition if self.begin(nodes, "for") => return Some(Says::Friends),
            Kind::Definition if !self.begin(nodes, "|") => return Some(Says::Head),
            Kind::Definition => self.up_to(self.bare(&nodes[1..]), "("),
            Kind::Block if self.begin(nodes, "let") && !self.begin(&nodes[1..], "_") => {
                let name = self.up_to(&nodes[1..], "=");
                // `total: Int` is called `total`.
                if nodes.get(2..).is_some_and(|n| self.begin(n, ":")) { name[..1].to_vec() } else { name }
            }
            Kind::Fields => self.up_to(self.bare(nodes), ":"),
            Kind::Arms | Kind::Clauses => self.up_to(nodes, "=>"),
            Kind::Methods => numbers_of(nodes.get(1..2).unwrap_or_default()),
            Kind::Migrations => self.up_to(nodes, "up"),
            Kind::Attributes => numbers_of(&nodes[..1]),
            // Two calls with the same first argument are about the same thing, as two routes with one path.
            Kind::List => {
                let args = nodes.iter().find_map(|n| if let Node::Group(g) = n { Some(g) } else { None });
                let first = args.filter(|g| g.kind == Kind::Args).and_then(|g| g.items.first())?;
                [self.up_to(nodes, "("), vec![first.id]].concat()
            }
            _ => return None,
        };
        (!name.is_empty()).then_some(Says::Name(name))
    }

    /// What the next item is made of. `end` is where its group ends.
    fn nodes(&mut self, kind: Kind, end: usize) -> Vec<Node> {
        let first = self.i;
        let declares = matches!(kind, Kind::Definition | Kind::Methods);
        let function = declares && self.function(first);
        // What the `{` of a declaration holds.
        let holds = match kind {
            Kind::Children | Kind::Attributes => Some(Kind::Value),
            _ if !declares => None,
            _ if function || self.word(first, &["test"]) => Some(Kind::Block),
            _ if self.word(first, &["trait", "effect", "impl"]) => Some(Kind::Methods),
            _ if self.word(first, &["table"]) => Some(Kind::Migrations),
            _ if self.word(first, &["type", "opaque"]) => Some(Kind::Fields),
            _ => None,
        };
        // Whether a function still has to say what it does. The effects behind a type of a
        // function are that type's.
        let mut undone = function;
        let mut next = None;
        let mut nodes = vec![];
        while self.i < end && !self.separates(kind, self.i) && (self.i == first || !self.starts(kind, first)) {
            let i = self.i;
            if undone && i > first && self.word(i, &["fn"]) {
                undone = false;
            }
            if undone && let Some(close) = self.effects(i, end) {
                self.i = i + 2;
                let effects = self.group(Kind::Effects, close);
                self.i = close + 1;
                nodes.push(Node::Group(Group { toks: i..self.i, ..effects }));
                undone = false;
            } else if let Some((parts, stop)) = self.parts(kind, first, end) {
                nodes.push(Node::Group(self.group(parts, stop)));
            } else if self.toks[i].t == T::MOpen {
                self.element(&mut nodes);
            } else if let Some(&last) = self.ends.texts.get(&i) {
                self.as_one(&mut nodes, last);
            } else if let Some(&pair) = self.ends.groups.get(&i) {
                if self.depth >= MAX_DEPTH {
                    self.as_one(&mut nodes, pair.close);
                    continue;
                }
                let inside = self.kind_of(i, pair, holds, next.take());
                if inside == Kind::Block && std::mem::take(&mut undone) {
                    nodes.push(self.nothing_done());
                }
                self.take(&mut nodes);
                nodes.push(Node::Group(self.group(inside, pair.close)));
                self.i = pair.close;
                self.take(&mut nodes);
            } else {
                let keyword = self.keyword(i);
                self.take(&mut nodes);
                next = match keyword {
                    Some("match") => Some(Kind::Arms),
                    Some("with") => Some(Kind::Clauses),
                    Some("if" | "else") => Some(Kind::Block),
                    _ => next,
                };
                if keyword == Some("if")
                    && let Some(open) = self.asks(end)
                {
                    nodes.push(Node::Group(self.group(Kind::Value, open)));
                }
            }
        }
        if undone {
            nodes.push(self.nothing_done());
        }
        nodes
    }

    /// The word here, if it is one that says how code goes on.
    fn keyword(&self, i: usize) -> Option<&'static str> {
        let word = ["if", "else", "match", "with", "fn", "let"].into_iter().find(|word| self.word(i, &[word]))?;
        (i == 0 || !self.sign(i - 1, ".")).then_some(word)
    }

    /// The token behind what begins here: a group, a text or an element, or this token.
    fn behind(&self, i: usize) -> usize {
        let element = self.ends.elements.get(&i).and_then(|(tag, close)| close.or(*tag));
        element.or(self.ends.texts.get(&i).copied()).or(self.ends.groups.get(&i).map(|pair| pair.close)).unwrap_or(i) + 1
    }

    /// Where the block begins that follows what an `if` asks.
    fn asks(&self, end: usize) -> Option<usize> {
        let mut i = self.i;
        while i < end && !self.sign(i, "{") {
            if self.keyword(i).is_some() {
                return None;
            }
            i = self.behind(i);
        }
        (self.i < i && i < end && self.depth < MAX_DEPTH).then_some(i)
    }

    /// Whether a value of several parts begins here, as `a && b`: what they are to each other, and
    /// where it ends.
    fn parts(&self, kind: Kind, first: usize, end: usize) -> Option<(Kind, usize)> {
        let values = [Kind::Block, Kind::Fields, Kind::Arms, Kind::Clauses, Kind::Marks, Kind::List, Kind::Args, Kind::Value];
        let part = [Kind::Steps, Kind::Any, Kind::All].contains(&kind);
        let begins = self.i == first || ["=", "=>", ":"].iter().any(|sign| self.sign(self.i - 1, sign));
        if !begins || !(part || values.contains(&kind)) || self.depth >= MAX_DEPTH {
            return None;
        }
        // The sign that holds its sides together the least is the one between the parts.
        let mut loosest: Option<(u32, Kind)> = None;
        let mut i = self.i;
        while i < end && !self.separates(kind, i) {
            let t = &self.toks[i];
            if self.keyword(i).is_some() || (t.t == T::Sym && ["=", "=>", ":"].contains(&t.v.as_str())) {
                return None;
            }
            if t.t == T::Sym
                && !self.ends.groups.contains_key(&i)
                && let Some(holds) = bin_prec(&t.v)
                && loosest.is_none_or(|(least, _)| holds <= least)
            {
                let parts = match t.v.as_str() {
                    "|>" => Kind::Steps,
                    "||" => Kind::Any,
                    "&&" => Kind::All,
                    "++" if loosest.is_none_or(|(least, parts)| holds < least || parts == Kind::Joined) => Kind::Joined,
                    // `a + b` and `a < b` are one part each.
                    _ => Kind::Value,
                };
                loosest = Some((holds, parts));
            }
            i = self.behind(i);
        }
        loosest.filter(|(_, parts)| *parts != Kind::Value).map(|(_, parts)| (parts, i))
    }

    /// Whether the next token starts an item of its own, which nothing stands before.
    fn starts(&self, kind: Kind, first: usize) -> bool {
        let i = self.i;
        match kind {
            Kind::Definition => self.sign(first, "#[") || self.sign(i, "|") || (self.word(i, &["for"]) && !self.sign(i - 1, ".")),
            Kind::Methods => self.function(i),
            Kind::Migrations => self.word(i, &["from"]),
            Kind::Attributes => self.toks[i].t == T::MAttr,
            Kind::Children => true,
            _ => false,
        }
    }

    /// Where the effects of a function end that begin here: right before its body, or last.
    fn effects(&self, i: usize, end: usize) -> Option<usize> {
        let pair = self.ends.groups.get(&(i + 1)).filter(|p| self.sign(i, "/") && self.sign(i + 1, "{") && p.close > i + 2)?;
        let after = pair.close + 1;
        (after >= end || self.sign(after, "{") || self.function(after)).then_some(pair.close)
    }

    fn nothing_done(&mut self) -> Node {
        let id = self.numbers.of(Says::Group(Kind::Effects, false, vec![]));
        Node::Group(Group { id, kind: Kind::Effects, items: vec![], gives: false, toks: self.i..self.i })
    }

    /// What the group that begins here is. `holds` says it for a declaration, `next` for a `{`
    /// after a word that says it.
    fn kind_of(&self, open: usize, pair: Pair, holds: Option<Kind>, next: Option<Kind>) -> Kind {
        match self.toks[open].v.as_str() {
            "(" => return Kind::Args,
            "<" => return Kind::TypeArgs,
            "[" => return Kind::List,
            "#[" => return Kind::Marks,
            _ => {}
        }
        let before = open.checked_sub(1).map(|i| &self.toks[i]);
        // The effects of a type, as in `fn(Int) -> Int / {Db}`.
        if before.is_some_and(|t| t.is_sym("/")) && !pair.semicolon {
            return Kind::Fields;
        }
        if let Some(kind) = holds {
            return kind;
        }
        if pair.semicolon {
            return Kind::Block;
        }
        if let Some(Kind::Arms | Kind::Clauses) = next {
            return next.unwrap_or(Kind::Arms);
        }
        // `{ a: 1 }`, `{ ..a }`, `let { a }` and `Point { x }`: one field alone.
        let one = self.sign(open + 2, ":") || self.sign(open + 1, ".") || before.is_some_and(|t| t.is_ident("let"));
        let of_type = pair.close <= open + 2 && before.is_some_and(|t| t.t == T::Ident && t.v.starts_with(|c: char| c.is_ascii_uppercase()));
        if pair.comma || (next.is_none() && (one || of_type)) { Kind::Fields } else { Kind::Block }
    }

    /// `<a href="/">Home</a>`: its name, its attributes, its children.
    fn element(&mut self, nodes: &mut Vec<Node>) {
        let (tag, close) = self.ends.elements.get(&self.i).copied().unwrap_or_default();
        self.take(nodes);
        if self.depth >= MAX_DEPTH
            && let Some(last) = close.or(tag)
        {
            return self.as_one(nodes, last);
        }
        if let Some(end) = tag {
            nodes.push(Node::Group(self.group(Kind::Attributes, end)));
            self.i = end;
            self.take(nodes);
        }
        if let Some(end) = close {
            nodes.push(Node::Group(self.group(Kind::Children, end)));
            self.i = end;
            self.take(nodes);
        }
    }

    /// The next token.
    fn take(&mut self, nodes: &mut Vec<Node>) {
        nodes.push(Node::Word(self.ids[self.i], self.i..self.i + 1));
        self.i += 1;
    }

    /// All up to the token `last` as one word.
    fn as_one(&mut self, nodes: &mut Vec<Node>, last: usize) {
        let toks = self.i..last + 1;
        nodes.push(Node::Word(self.numbers.of(Says::Text(self.ids[toks.clone()].to_vec())), toks));
        self.i = last + 1;
    }
}

fn numbers_of(nodes: &[Node]) -> Vec<u32> {
    let number = |n: &Node| match n {
        Node::Word(id, _) => *id,
        Node::Group(g) => g.id,
    };
    nodes.iter().map(number).collect()
}
