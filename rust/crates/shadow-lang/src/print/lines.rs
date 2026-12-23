//! Where code goes on several lines. What fits on the rest of its line stays there. Anything else
//! breaks where its kind can: inside brackets, in front of operators, between the parts of markup.
//!
//! Everything is tried on one line first, which is given up as soon as it is too long. So each part
//! is tried once, on a line's worth of characters at most, whatever is around it.

use super::*;

/// The most levels that code is indented. Further in, a line would be more indent than code.
const MAX_INDENT: usize = WIDTH / 2;

/// How long what [`Printer::small`] calls small can be. Lists of it have many on a line.
const SMALL: usize = 24;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Line {
    /// Nothing is being tried, and lines break where they need to.
    Any,
    /// What prints now goes on one line, with room for this many characters.
    One(usize),
    /// It didn't fit. What prints now is not used.
    Full,
}

/// Where something prints.
#[derive(Clone, Copy)]
pub(super) struct At {
    /// How many levels in the line is that it starts on. Lines of its own go further in.
    pub depth: usize,
    /// How many characters are before it on that line.
    pub col: usize,
    /// How many come after it on its last line, such as `);`.
    pub tail: usize,
}

impl At {
    /// On a line of its own, with `tail` characters after it.
    pub fn line(depth: usize, tail: usize) -> At {
        At { depth, col: 2 * depth.min(MAX_INDENT), tail }
    }

    /// After `s`, which starts here.
    pub fn after(self, s: &str) -> At {
        let col = match s.rsplit_once('\n') {
            Some((_, last)) => js_len(last),
            None => self.col + js_len(s),
        };
        At { col, ..self }
    }

    /// With `n` more characters after it.
    pub fn before(self, n: usize) -> At {
        At { tail: self.tail + n, ..self }
    }

    /// With only `tail` characters after it, and the rest on the next line.
    pub fn ends(self, tail: usize) -> At {
        At { tail, ..self }
    }
}

/// One of what stands between brackets.
pub(super) enum Arg<'e> {
    /// `name`, or `..other`: as it is.
    As(String),
    /// `value`, `name: value` or `using value`, with what is in front of it.
    Of(&'e str, &'e Expr),
}

/// `s` as text in markup.
fn kid_text(s: &str) -> String {
    markup_escape(s).replace('{', "&#123;").replace('}', "&#125;")
}

/// The words of a text in markup, between which a line break reads as the one space that is there.
fn words(text: &str) -> Vec<&str> {
    let blank = |c: Option<char>| c.is_none_or(|c| c == ' ' || c == '\t');
    let (mut out, mut from) = (vec![], 0);
    for (i, _) in text.match_indices(' ') {
        if !blank(text[from..i].chars().last()) && !blank(text[i + 1..].chars().next()) {
            out.push(&text[from..i]);
            from = i + 1;
        }
    }
    out.push(&text[from..]);
    out
}

/// What goes between a part of markup and the one before it.
#[derive(Clone, Copy, PartialEq)]
enum Gap {
    /// Nothing: a line break would take away the space that one of them starts or ends with.
    None,
    /// Nothing, or a line break where the line is full.
    Near,
    /// The space between two words, or a line break.
    Space,
    /// A line break: an element and what is beside it.
    Line,
}

/// A word, a hole or an element.
enum Piece<'m, 'e> {
    Word(&'e str),
    Kid(&'m Kid<'e>),
}

/// The children of markup as they may go on lines: what has to stay together is one.
fn runs<'m, 'e>(kids: &'m [Kid<'e>]) -> Vec<(Gap, Vec<Piece<'m, 'e>>)> {
    let mut out: Vec<(Gap, Vec<Piece>)> = vec![];
    let mut put = |gap: Gap, piece: Piece<'m, 'e>| match out.last_mut() {
        Some((_, run)) if gap == Gap::None => run.push(piece),
        _ => out.push((gap, vec![piece])),
    };
    for (i, kid) in kids.iter().enumerate() {
        let before = i.checked_sub(1).map(|i| &kids[i]);
        let gap = if leads(kid) || before.is_some_and(trails) {
            Gap::None
        } else if matches!(kid, Kid::El(_)) || !matches!(before, Some(Kid::Text(_) | Kid::Hole(_))) {
            Gap::Line
        } else {
            Gap::Near
        };
        match kid {
            Kid::Text(t) => words(t).into_iter().enumerate().for_each(|(n, w)| put(if n == 0 { gap } else { Gap::Space }, Piece::Word(w))),
            _ => put(gap, Piece::Kid(kid)),
        }
    }
    out
}

/// Whether a child of markup starts with a space, or ends with one.
fn leads(kid: &Kid) -> bool {
    matches!(kid, Kid::Text(t) if t.starts_with(js_space))
}
fn trails(kid: &Kid) -> bool {
    matches!(kid, Kid::Text(t) if t.ends_with(js_space))
}

/// What goes on one line, each part in the room that those before it leave.
struct Row<'p, 'a> {
    p: &'p Printer<'a>,
    before: Line,
    s: String,
}

impl Row<'_, '_> {
    fn put(&mut self, print: impl FnOnce() -> String) {
        if self.p.line.get() != Line::Full {
            let s = print();
            self.p.fits(&s, true);
            self.s += &s;
        }
    }

    fn done(self) -> String {
        if self.p.line.get() != Line::Full {
            self.p.line.set(self.before);
        }
        self.s
    }
}

/// The two sides of an operator, with how tight it holds and its name.
pub(super) fn sides(e: &Expr) -> Option<(u32, &str, &Expr, &Expr)> {
    let ExprKind::Call { f, args, .. } = &e.k else { return None };
    let (ExprKind::Builtin { name, .. }, [l, r]) = (&f.k, &args[..]) else { return None };
    Some((bin_prec(name)?, name, l, r))
}

/// Whether `e` has lines of its own between brackets, the first on the line where it starts.
fn braces(e: &Expr) -> bool {
    match &e.k {
        ExprKind::Lit { v: Value::String(t), raw: true } => t.contains('\n') && fits_raw(t),
        ExprKind::Lam { .. } => getter(e).is_none(),
        ExprKind::Let { .. } | ExprKind::Match { .. } | ExprKind::Handle { .. } => true,
        ExprKind::Record { fields, .. } => !fields.is_empty(),
        ExprKind::List { items } => !items.is_empty(),
        _ => false,
    }
}

impl Printer<'_> {
    pub(super) fn ind(&self, n: usize) -> String {
        "  ".repeat(n.min(MAX_INDENT))
    }

    /// Whether lines can break now. Otherwise what prints goes on one line.
    pub(super) fn breaks(&self) -> bool {
        self.line.get() == Line::Any
    }

    /// Give up the line that is being tried: what comes next takes several.
    pub(super) fn full(&self) -> String {
        self.line.set(Line::Full);
        String::new()
    }

    /// Whether there is room for `s` on the line that is being tried, if one is. `s` then takes
    /// its place there if it is not part of something that will.
    pub(super) fn fits(&self, s: &str, place: bool) {
        if let Line::One(room) = self.line.get() {
            self.line.set(match room.checked_sub(js_len(s)) {
                Some(left) if !s.contains('\n') => Line::One(if place { left } else { room }),
                _ => Line::Full,
            });
        }
    }

    /// What `print` gives, if it fits on the rest of the line at `at`.
    pub(super) fn one(&self, at: At, print: impl FnOnce() -> String) -> Option<String> {
        let room = self.width.checked_sub(at.col + at.tail)?;
        let before = self.line.replace(Line::One(room));
        let s = print();
        self.fits(&s, false);
        (self.line.replace(before) != Line::Full).then_some(s)
    }

    /// To put together what goes on the line that is being tried.
    fn row(&self) -> Row<'_, '_> {
        Row { p: self, before: self.line.get(), s: String::new() }
    }

    /// `end` after `s`: on a line of its own if the last line of `s` is further in than `depth`.
    fn closed(&self, s: &str, end: &str, depth: usize) -> String {
        let last = s.rsplit_once('\n').map_or("", |(_, last)| last);
        let further = last.len() - last.trim_start_matches(' ').len() > self.ind(depth).len();
        if further { format!("{s}\n{}{}", self.ind(depth), end.trim_start()) } else { format!("{s}{end}") }
    }

    /// Whether `e` is a text, a name or a number, which stay on one line however long they are.
    fn whole(&self, e: &Expr, scope: &[String]) -> bool {
        match &e.k {
            ExprKind::Lit { v: Value::String(t), raw: true } => !t.contains('\n') || !fits_raw(t),
            ExprKind::Lam { .. } => getter(e).is_some(),
            ExprKind::Field { e, .. } | ExprKind::Try { e } => self.whole(e, scope),
            ExprKind::Ctor { args, .. } => args.is_empty(),
            ExprKind::List { items } => items.is_empty(),
            ExprKind::Record { fields, .. } => fields.is_empty(),
            ExprKind::Call { f, args, .. } => match &f.k {
                ExprKind::Builtin { name, .. } if name == "++" || name == "Text.of" => self.interpolation(e, scope).is_some(),
                _ => args.is_empty() && self.whole(f, scope),
            },
            ExprKind::Let { .. } | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Handle { .. } | ExprKind::Resume { .. } => false,
            _ => true,
        }
    }

    /// Whether `e` prints as operators or as pipes, one to a line where it takes several.
    fn steps(&self, e: &Expr, scope: &[String]) -> bool {
        (PIPE..UNARY).contains(&holds(e)) && self.interpolation(e, scope).is_none()
    }

    /// Whether `e` can start on a line that it doesn't end on, as the last of what is between
    /// brackets, or `only` there.
    fn opens(&self, e: &Expr, only: bool) -> bool {
        match &e.k {
            ExprKind::If { .. } => true,
            ExprKind::Ctor { args, .. } => only && !args.is_empty(),
            ExprKind::Call { args, .. } => self.is_element(e) || only && holds(e) == VALUE && !args.is_empty(),
            ExprKind::Try { e } => only && holds(e) == VALUE && self.opens(e, only),
            _ => braces(e),
        }
    }

    /// How long the first line of `e` is at least, where it opens.
    fn least(&self, e: &Expr, scope: &[String]) -> usize {
        // What stands before `{` has to fit there, if it does anywhere.
        let head = |word: &str, e: &Expr, scope: &[String]| {
            let at = At { depth: 0, col: word.len(), tail: 2 };
            self.one(at, || self.expr(e, scope, at)).map_or(0, |s| at.after(&s).col + at.tail)
        };
        match &e.k {
            ExprKind::Lam { params, .. } => js_len(&self.params(params)) + "fn() =>".len(),
            ExprKind::If { c, .. } => head("if ", c, scope),
            ExprKind::Match { scrut, .. } => head("match ", scrut, scope),
            ExprKind::Record { type_, .. } => js_len(&type_name(type_, self.names)) + 2,
            ExprKind::Ctor { .. } => js_len(&self.value(e).unwrap_or_default()) + 1,
            ExprKind::Call { f, .. } if !self.is_element(e) => js_len(&self.value(f).unwrap_or_default()) + 1,
            ExprKind::Call { .. } => markup_of(e).map_or(1, |m| js_len(m.tag) + 1 + usize::from(m.attrs.is_empty())),
            ExprKind::Try { e } => self.least(e, scope),
            _ => 1,
        }
    }

    /// Whether `e` has braces that open on its first line and there is `room` for it up to there, as
    /// in `f(a, fn(x) => T {`.
    fn reaches(&self, e: &Expr, scope: &[String], room: usize) -> bool {
        let Some(room) = room.checked_sub(self.least(e, scope)) else { return false };
        match &e.k {
            ExprKind::Lam { params, body } if getter(e).is_none() => {
                let mut sc = scope.to_vec();
                sc.extend(params.iter().map(|p| p.n.clone()));
                room > 0 && self.reaches(body, &sc, room - 1)
            }
            ExprKind::Call { args, using: None, .. } if holds(e) == VALUE && !self.is_element(e) => {
                let Some((last, others)) = args.split_last() else { return false };
                let at = At { depth: 0, col: self.width - room, tail: 0 };
                let before = self.ahead(&args_of(others, &None), last, scope, at);
                before.is_some_and(|before| self.reaches(last, scope, room - js_len(&before)))
            }
            _ => braces(e),
        }
    }

    /// The arguments before the `last` one, if it can start on the same line. Where one is of its
    /// kind, such as another function, each has a line of its own.
    fn ahead(&self, others: &[Arg], last: &Expr, scope: &[String], at: At) -> Option<String> {
        let kind = std::mem::discriminant(&last.k);
        if others.iter().any(|a| matches!(a, Arg::Of(_, e) if std::mem::discriminant(&e.k) == kind && braces(e))) {
            return None;
        }
        let row = || {
            let mut row = self.row();
            others.iter().for_each(|a| row.put(|| self.arg(a, scope, at) + ", "));
            row.done()
        };
        self.one(at, row)
    }

    /// Whether every one is a short number, text or name.
    fn small(&self, items: &[Arg], scope: &[String]) -> bool {
        let at = At { depth: 0, col: self.width.saturating_sub(SMALL), tail: 0 };
        items.iter().all(|a| match a {
            Arg::Of("", e) => {
                let plain = matches!(&e.k, ExprKind::Lit { .. } | ExprKind::Local { .. }) || Named::of(e).is_some() && self.whole(e, scope);
                plain && self.one(at, || self.expr(e, scope, at)).is_some()
            }
            _ => false,
        })
    }

    fn arg(&self, a: &Arg, scope: &[String], at: At) -> String {
        match a {
            Arg::As(s) => s.clone(),
            Arg::Of("", e) => self.expr(e, scope, at),
            Arg::Of(name, e) => self.lead(name, e, scope, at),
        }
    }

    /// What is between brackets, such as the arguments of a call: `f(a, b)`, `T { a: b }`.
    pub(super) fn among(&self, open: &str, args: &[Arg], close: &str, scope: &[String], at: At) -> String {
        let Some((last, others)) = args.split_last() else { return format!("{open}{close}") };
        let pad = if close == "}" { " " } else { "" };
        let row = |args: &[Arg]| {
            let mut row = self.row();
            for (i, a) in args.iter().enumerate() {
                row.put(|| if i == 0 { String::new() } else { ", ".into() });
                row.put(|| self.arg(a, scope, at));
            }
            row.done()
        };
        if !self.breaks() {
            return format!("{open}{pad}{}{pad}{close}", row(args));
        }
        let line = At::line(at.depth + 1, 1);
        if let Arg::Of("", e) = last {
            // `List.map(xs, fn(x) => {`: the last one starts here, and the others fit before it.
            if (close == ")" || close == "]" && others.is_empty())
                && self.opens(e, others.is_empty())
                && let Some(before) = self.ahead(others, e, scope, at.after(open).ends(0))
            {
                let from = at.after(open).after(&before);
                let room = self.width.saturating_sub(from.col);
                let own_lines = || args.iter().all(|a| self.one(line, || self.arg(a, scope, line)).is_some());
                if self.reaches(e, scope, room) || self.least(e, scope) <= room && !own_lines() {
                    let s = self.expr_inner(e, scope, from.before(close.len()));
                    return format!("{open}{before}{}", self.closed(&s, close, at.depth));
                }
            }
            // A line of its own is only worth it if that is long enough.
            if others.is_empty() && self.whole(e, scope) && self.one(line, || self.expr(e, scope, line)).is_none() {
                return format!("{open}{pad}{}{pad}{close}", self.expr_inner(e, scope, at));
            }
        }
        let pad = self.ind(line.depth);
        let mut s = format!("{open}\n{pad}");
        if args.len() > 1 && self.small(args, scope) {
            let mut col = line.col;
            for (i, a) in args.iter().enumerate() {
                let a = self.arg(a, scope, line) + ",";
                if i > 0 && col + 1 + js_len(&a) > self.width {
                    s += &format!("\n{pad}");
                    col = line.col;
                } else if i > 0 {
                    s.push(' ');
                    col += 1;
                }
                col += js_len(&a);
                s += &a;
            }
        } else {
            s += &args.iter().map(|a| self.arg(a, scope, line) + ",").collect::<Vec<_>>().join(&format!("\n{pad}"));
        }
        format!("{s}\n{}{close}", self.ind(at.depth))
    }

    /// `head` and what comes after it: `let x = 1`, `name: value`, `fn(x) => x`, `None => 0`.
    pub(super) fn lead(&self, head: &str, e: &Expr, scope: &[String], at: At) -> String {
        let here = at.after(head).after(" ");
        if !self.breaks() {
            return format!("{head} {}", self.expr(e, scope, here));
        }
        if !alone(e)
            && let Some(s) = self.one(here, || self.expr_inner(e, scope, here))
        {
            return format!("{head} {s}");
        }
        let line = At::line(at.depth + 1, at.tail);
        let below = |s: String| format!("{head}\n{}{s}", self.ind(line.depth));
        if !braces(e)
            && let Some(s) = self.one(line, || self.expr_inner(e, scope, line))
        {
            return below(s);
        }
        let room = |at: At| self.width.saturating_sub(at.col);
        let further = |reaches: &dyn Fn(At) -> bool| !reaches(here) && reaches(line);
        // Under `fn(x) => a`, the next operator would look like one of what the function is in.
        if head.ends_with("=>") && (self.steps(e, scope) || further(&|at| self.reaches(e, scope, room(at)))) || further(&|at| self.least(e, scope) <= room(at))
        {
            return below(self.expr_inner(e, scope, line));
        }
        format!("{head} {}", self.expr_inner(e, scope, here))
    }

    /// `word e {`, up to the brace, which is on a line of its own if `e` ends further in.
    pub(super) fn before_brace(&self, word: &str, e: &Expr, scope: &[String], at: At) -> String {
        let s = after_word(self.expr(e, scope, at.after(word).ends(2)));
        let s = self.closed(&s, " {", at.depth);
        format!("{word}{}", s.strip_suffix('{').unwrap_or(&s))
    }

    /// Operators that hold equally tight, `a && b && c`: each on a line of its own.
    pub(super) fn operators(&self, e: &Expr, scope: &[String], at: At) -> Option<String> {
        let (tight, name, mut first, r) = sides(e)?;
        let left = |l: &Expr, at: At| self.operand(l, tight, scope, at);
        let right = |name: &str, r: &Expr, at: At| {
            let s = self.operand(r, tight + 1, scope, at);
            if name == "==" || name == "!=" { s } else { after_word(s) }
        };
        if !self.breaks() {
            let mut row = self.row();
            row.put(|| left(first, at));
            row.put(|| format!(" {name} "));
            row.put(|| right(name, r, at));
            return Some(row.done());
        }
        let mut then = vec![(name, r)];
        while let Some((same, name, l, r)) = sides(first)
            && same == tight
            && self.interpolation(first, scope).is_none()
        {
            then.push((name, r));
            first = l;
        }
        // `x == f(`: the right side starts here, unless it fits on the next line.
        let next = |head: &str| At::line(at.depth + 1, at.tail).after(head);
        if let [(name, r)] = then[..]
            && !matches!(name, "&&" | "||" | "++")
            && self.opens(r, true)
            && let Some(l) = self.one(at.ends(name.len() + 2 + self.least(r, scope)), || left(first, at))
            && (braces(r) || self.one(next(name).after(" "), || right(name, r, at)).is_none())
        {
            let head = format!("{l} {name} ");
            return Some(format!("{head}{}", right(name, r, at.after(&head))));
        }
        let mut s = left(first, at.ends(0));
        for (i, (name, r)) in then.iter().enumerate().rev() {
            let line = At::line(at.depth + 1, if i == 0 { at.tail } else { 0 });
            let head = format!("{name} ");
            s += &format!("\n{}{head}{}", self.ind(line.depth), right(name, r, line.after(&head)));
        }
        Some(s)
    }

    /// `(e)`.
    pub(super) fn grouped(&self, e: &Expr, scope: &[String], at: At) -> String {
        // Operators in it are further in than those around it.
        let inside = At { depth: at.depth + usize::from(self.steps(e, scope)), ..at };
        format!("({})", self.expr(e, scope, inside.after("(").before(1)))
    }

    /// A call written as a pipe prints back as one: `x |> f(a)`, or `x |> f` when nothing else is
    /// passed.
    pub(super) fn pipes(&self, e: &Expr, scope: &[String], at: At) -> String {
        let ExprKind::Call { args, .. } = &e.k else { return String::new() };
        if !self.breaks() {
            let mut row = self.row();
            row.put(|| self.piped(&args[0], scope, at));
            row.put(|| " |> ".into());
            row.put(|| self.pipe_into(e, scope, at));
            return row.done();
        }
        let (mut calls, mut first) = (vec![e], &args[0]);
        while let ExprKind::Call { args, .. } = &first.k
            && is_pipe(first)
        {
            calls.push(first);
            first = &args[0];
        }
        let next = At::line(at.depth + 1, at.tail).after("|> ");
        if calls.len() == 1
            && let Some(left) = self.one(at.ends(SMALL), || self.piped(first, scope, at))
            && self.one(next, || self.pipe_into(e, scope, next)).is_none()
        {
            let head = format!("{left} |> ");
            return format!("{head}{}", self.pipe_into(e, scope, at.after(&head)));
        }
        let mut s = self.piped(first, scope, at.ends(0));
        for (i, call) in calls.iter().enumerate().rev() {
            let line = At::line(at.depth + 1, if i == 0 { at.tail } else { 0 });
            s += &format!("\n{}|> {}", self.ind(line.depth), self.pipe_into(call, scope, line.after("|> ")));
        }
        s
    }

    /// The tag that opens `m`, up to its `>`. One with nothing inside still needs its ` />`.
    fn open(&self, m: &Markup, scope: &[String], at: At) -> String {
        let end = if m.kids.is_empty() && !m.tag.is_empty() { " />" } else { ">" };
        let attr = |a: &Attr, at: At| match a {
            Attr::Flag(n) => n.to_string(),
            Attr::Text(n, t) => format!("{n}=\"{}\"", markup_escape(t).replace('"', "&quot;")),
            Attr::Hole(n, x) => format!("{n}={}", self.hole(x, scope, at.after(n).after("="))),
        };
        let open = format!("<{}", m.tag);
        let row = || {
            let mut row = self.row();
            row.put(|| open.clone());
            m.attrs.iter().for_each(|a| row.put(|| format!(" {}", attr(a, at))));
            row.put(|| end.into());
            row.done()
        };
        if !self.breaks() {
            return row();
        }
        if m.attrs.is_empty() {
            return open + end;
        }
        if let Some(s) = self.one(at, row) {
            return s;
        }
        let line = At::line(at.depth + 1, 0);
        if let [a] = &m.attrs[..]
            && self.one(line, || attr(a, line)).is_none()
        {
            return format!("{open} {}{end}", attr(a, at.after(&open).after(" ").before(end.len())));
        }
        let attrs: String = m.attrs.iter().map(|a| format!("\n{}{}", self.ind(line.depth), attr(a, line))).collect();
        format!("{open}{attrs}\n{}{}", self.ind(at.depth), end.trim_start())
    }

    /// `{x}` in markup.
    fn hole(&self, x: &Expr, scope: &[String], at: At) -> String {
        let s = self.expr(x, scope, at.after("{").before(1));
        format!("{{{}", self.closed(&s, "}", at.depth))
    }

    fn piece(&self, p: &Piece, scope: &[String], at: At) -> String {
        match p {
            Piece::Word(w) => kid_text(w),
            Piece::Kid(Kid::Text(t)) => kid_text(t),
            Piece::Kid(Kid::Hole(x)) => self.hole(x, scope, at),
            Piece::Kid(Kid::El(x)) => self.markup(x, scope, at),
        }
    }

    /// Html.el and Html.fragment calls print back as the markup they came from, when
    /// the markup would parse to exactly the same calls ([`is_markup`]); otherwise as calls.
    pub(super) fn markup(&self, e: &Expr, scope: &[String], at: At) -> String {
        let Some(m) = markup_of(e) else { return String::new() };
        let close = if m.kids.is_empty() && !m.tag.is_empty() { String::new() } else { format!("</{}>", m.tag) };
        let row = || {
            let mut row = self.row();
            // The end comes last, but there has to be room for it.
            self.fits(&close, true);
            row.put(|| self.open(&m, scope, at));
            for kid in &m.kids {
                row.put(|| self.piece(&Piece::Kid(kid), scope, at));
            }
            row.done() + &close
        };
        if !self.breaks() {
            return row();
        }
        if let Some(s) = self.one(at, row) {
            return s;
        }
        if m.kids.is_empty() {
            return self.open(&m, scope, at) + &close;
        }
        // A line break beside a text that starts or ends with a space would take the space away.
        let (first, last) = (m.kids.first().is_some_and(leads), m.kids.last().is_some_and(trails));
        let inside = At::line(at.depth + 1, 0);
        let mut s = self.open(&m, scope, at.ends(0));
        let runs = runs(&m.kids);
        for (i, (gap, run)) in runs.iter().enumerate() {
            let tail = if last && i + 1 == runs.len() { js_len(&close) + at.tail } else { 0 };
            let here = At { depth: inside.depth, ..at.after(&s) };
            let from = if i == 0 && first { here } else { inside };
            let row = self.one(from.ends(tail), || {
                let mut row = self.row();
                run.iter().for_each(|p| row.put(|| self.piece(p, scope, from)));
                row.done()
            });
            let space = if *gap == Gap::Space { " " } else { "" };
            if i > 0 || !first {
                let fits = matches!(gap, Gap::Near | Gap::Space) && row.as_ref().is_some_and(|row| here.after(space).after(row).col + tail <= self.width);
                s += &if fits { space.to_string() } else { format!("\n{}", self.ind(inside.depth)) };
            }
            match row {
                Some(row) => s += &row,
                None => {
                    for (n, p) in run.iter().enumerate() {
                        let tail = if n + 1 == run.len() { tail } else { 0 };
                        s += &self.piece(p, scope, At { depth: inside.depth, ..at.after(&s) }.ends(tail));
                    }
                }
            }
        }
        if last { s + &close } else { format!("{s}\n{}{close}", self.ind(at.depth)) }
    }
}
