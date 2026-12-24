//! What code most likely means that uses a value as other languages do: as if it had methods, or
//! where a value of another type is wanted.

use super::{CErr, Checker, DiagParts, Expectation, SECRET_NOTE, TypeEnv, compares_order, head_key, key, result_expr, suggest, tick};
use crate::core::{child_binds, children, written_name};
use crate::foreign::names::{self, Known, Meant};
use crate::lexer::{T, Tok, lex};
use crate::parser::parse_program;
use crate::print::lit_text;
use serde_json::Value;
use shadow_core::ast::{Expr, ExprKind, NodeSpan, Pat, Type};
use shadow_core::error::{Applicability, Edit, Help, Pos, Span};
use std::sync::Arc;

/// The call of what a field is read from.
#[derive(Clone, Copy)]
pub(super) struct Call {
    /// The field, by its `key`.
    pub field: usize,
    pub args: usize,
    /// Where its parentheses are, with them. None for a pipe, which has none.
    pub parentheses: Option<Span>,
}

/// What a function takes and gives, and how that is written.
pub struct Named {
    pub sig: Type,
    pub written: String,
}

/// The way to the value of the `let` that the local `i` at the end of `way` has its name from. None
/// if that is no `let`.
fn named_by_a_let(mut way: Vec<&Expr>, mut i: u32) -> Option<Vec<&Expr>> {
    loop {
        let of = way.pop()?;
        let whole = way.last()?;
        let (_, binds) = children(whole).into_iter().zip(child_binds(whole)).find(|(x, _)| std::ptr::eq(*x, of))?;
        if i < binds {
            break;
        }
        i -= binds;
    }
    let ExprKind::Let { value, .. } = &way.last()?.k else { return None };
    way.push(value);
    Some(way)
}

/// The names that code can use where it is checked.
struct Names<'e>(&'e dyn TypeEnv);

impl Known for Names<'_> {
    fn has(&self, name: &str) -> bool {
        self.0.is_named(name)
    }

    fn inside(&self, module: &str) -> Vec<String> {
        let all = self.0.all_names();
        let parts = all.iter().filter_map(|n| Some((n, n.strip_prefix(module)?.strip_prefix('.')?)));
        parts.filter(|(n, last)| !last.contains('.') && self.has(n)).map(|(_, last)| last.to_string()).collect()
    }
}

/// How a value becomes one of another type.
struct Turn {
    say: String,
    /// What to write before it and after it, if it is clear.
    around: Option<(String, String)>,
    /// Whether an operator beside it would take a part of it, as of `x != 0`.
    loose: bool,
    how: Applicability,
    note: Option<String>,
}

impl Turn {
    fn around(say: impl Into<String>, before: &str, after: &str) -> Turn {
        Turn { say: say.into(), around: Some((before.into(), after.into())), loose: false, how: Applicability::Maybe, note: None }
    }

    fn words(say: impl Into<String>) -> Turn {
        Turn { say: say.into(), around: None, loose: false, how: Applicability::Maybe, note: None }
    }

    fn loose(self) -> Turn {
        Turn { loose: true, ..self }
    }

    fn note(self, note: impl Into<String>) -> Turn {
        Turn { note: Some(note.into()), ..self }
    }
}

/// Where a value stands in the code.
struct Place<'e> {
    value: &'e Expr,
    /// The block that gives it, which is known by its first statement.
    block: Option<&'e Expr>,
    /// What all that is in, from the outside in.
    above: Vec<&'e Expr>,
}

impl<'e> Place<'e> {
    /// Would a part of `x != 0` go with what stands beside the value, if that were `x != 0`?
    fn is_beside(&self) -> bool {
        let Some(above) = self.above.last().filter(|_| self.block.is_none()) else { return false };
        match &above.k {
            ExprKind::Try { .. } | ExprKind::Field { .. } => true,
            ExprKind::Call { f, args, pipe, .. } => {
                let is = |e: &Expr| std::ptr::eq(e, self.value);
                is(f) || *pipe && args.first().is_some_and(is) || matches!(&f.k, ExprKind::Builtin { name, .. } if holds_together(name))
            }
            _ => false,
        }
    }

    /// The `name` of `T { name }`, if the value is that.
    fn short(&self) -> Option<&'e str> {
        let ExprKind::Record { fields, short, .. } = &self.above.last()?.k else { return None };
        let (field, _) = fields.iter().find(|(_, x)| std::ptr::eq(x, self.value))?;
        short.contains(field).then_some(field)
    }
}

/// Is this an operator that binds as tightly as `==`, or more so?
fn holds_together(op: &str) -> bool {
    op == "neg" || !op.starts_with(|c: char| c.is_ascii_alphabetic()) && !matches!(op, "&&" | "||")
}

/// From the first character of an expression to its last: of a block with its braces.
fn stands(e: &Expr) -> Option<Span> {
    let at = e.span.as_deref()?;
    if at.stmt { at.inner } else { Some(at.span()) }
}

/// `why`, with what to do about it.
fn with_help(why: CErr, help: Help) -> CErr {
    match why {
        CErr::Diag(mut d) => {
            d.help.push(help);
            CErr::Diag(d)
        }
        other => other,
    }
}

/// For a function that is called where it is wanted itself.
pub(super) const NOT_CALLED: &str = "give the function itself, without calling it";

/// For a handler that takes a `t` where the path has a name.
pub(super) fn part_of_path(t: &str) -> Help {
    Help::msg(format!(
        "what the path has for `:name` comes in a record: with `type At = {{ name: {t} }}`, the handler takes `at: Path<At>` and reads `at.value.name`"
    ))
}

/// A part of a value that isn't what is wanted there.
pub(super) struct Part {
    pub at: Arc<NodeSpan>,
    pub found: Type,
    pub expected: Type,
}

fn insert(at: Pos, text: impl Into<String>) -> Edit {
    Edit { span: Span::at(at), text: text.into() }
}

fn maybe(message: impl Into<String>, edits: Option<Vec<Edit>>) -> Help {
    match edits {
        Some(edits) => Help::fix(message, edits, Applicability::Maybe),
        None => Help::msg(message),
    }
}

/// The operator of `a < b`, with both sides.
fn operator(e: &Expr) -> Option<(&str, &[Expr; 2])> {
    match &e.k {
        ExprKind::Call { f, args, pipe: false, .. } => match &f.k {
            ExprKind::Builtin { name, .. } if !name.starts_with(|c: char| c.is_ascii_alphabetic()) => Some((name, args.as_slice().try_into().ok()?)),
            _ => None,
        },
        _ => None,
    }
}

fn compares(op: &str) -> bool {
    compares_order(op) || matches!(op, "==" | "!=")
}

/// Can `?` or an operator follow this without parentheses around it?
pub(super) fn is_plain(e: &Expr) -> bool {
    match &e.k {
        ExprKind::Lam { .. } | ExprKind::Let { .. } | ExprKind::If { .. } | ExprKind::Match { .. } | ExprKind::Handle { .. } => false,
        ExprKind::Call { pipe, .. } => !pipe && e.span.as_ref().is_none_or(|s| s.op.is_none()),
        _ => true,
    }
}

/// The last part of a name: `Digest` of `Crypto.Digest`.
fn last(name: &str) -> &str {
    name.rsplit('.').next().unwrap_or(name)
}

/// `Dec.of(150, 2)` for "1.50".
fn decimal(text: &str) -> Option<String> {
    let (ones, places) = text.split_once('.').unwrap_or((text, ""));
    let digits = |t: &str| t.bytes().all(|b| b.is_ascii_digit());
    let units: i64 = format!("{ones}{places}").parse().ok()?;
    (digits(ones.strip_prefix('-').unwrap_or(ones)) && digits(places)).then(|| format!("Dec.of({units}, {})", places.len()))
}

/// Which of `n` things goes to each of `n` places, where they can, and whether they all can at
/// once. Of several ways, the one that leaves the most of them in the order they are in:
/// `(m, k, v)` for `(k, v, m)`.
fn best_order(n: usize, goes: &dyn Fn(usize, usize) -> bool, all: &dyn Fn(&[usize]) -> bool) -> Option<(Vec<usize>, bool)> {
    fn go(n: usize, goes: &dyn Fn(usize, usize) -> bool, taken: &mut Vec<usize>, found: &mut Vec<Vec<usize>>) {
        if taken.len() == n {
            return found.push(taken.clone());
        }
        for i in 0..n {
            if !taken.contains(&i) && goes(i, taken.len()) {
                taken.push(i);
                go(n, goes, taken, found);
                taken.pop();
            }
        }
    }
    let mut found = vec![];
    go(n, goes, &mut vec![], &mut found);
    let swapped = |order: &[usize]| order.iter().enumerate().map(|(place, i)| order[place..].iter().filter(|j| *j < i).count()).sum::<usize>();
    let found = found.into_iter().map(|order| (all(&order), order));
    found.min_by_key(|(all, order)| (!all, swapped(order))).map(|(all, order)| (order, all))
}

/// Which of `n` places each of `k` things goes to, if they stay in the order they are in: of
/// several ways the first of those that fit best, and first of all one where they `all` can go at
/// once. `fits` is how well one fits a place, if it does.
fn best_places(k: usize, n: usize, fits: &dyn Fn(usize, usize) -> Option<usize>, all: &dyn Fn(&[usize]) -> bool) -> Option<Vec<usize>> {
    let mut ways: Vec<(usize, Vec<usize>)> = vec![(0, vec![])];
    for i in 0..k {
        let longer = |(fit, places): (usize, Vec<usize>)| {
            let from = places.last().map_or(0, |p| p + 1);
            (from..n).filter_map(move |place| Some((fit + fits(i, place)?, [&places[..], &[place]].concat())))
        };
        ways = ways.into_iter().flat_map(longer).collect();
    }
    let mut best: Option<((bool, usize), Vec<usize>)> = None;
    for (fit, places) in ways {
        let fit = (all(&places), fit);
        if best.as_ref().is_none_or(|(most, _)| fit > *most) {
            best = Some((fit, places));
        }
    }
    best.map(|(_, places)| places)
}

fn is_function(t: &Type) -> bool {
    matches!(t, Type::Fn { .. })
}

/// Does this stand for any type?
fn is_open(t: &Type) -> bool {
    matches!(t, Type::Param { .. } | Type::Gen { .. } | Type::Var { .. })
}

impl<'e> Checker<'e> {
    /// What a type is called where its functions are named, as in `Map.get`.
    fn module_of(&self, t: &Type) -> Option<String> {
        let name = match t {
            Type::Named { h, .. } => self.env.type_name(h),
            _ => head_key(t)?,
        };
        Some(name.strip_prefix("std.").map(str::to_string).unwrap_or(name))
    }

    /// Can a function that takes or gives a `p` take or give a `t`?
    pub(super) fn goes_with(&self, p: &Type, t: &Type) -> bool {
        self.goes(p, t, &mut |_, _| true)
    }

    /// Can it take all of these at once? A type parameter then stands for one type.
    fn go_with<'t>(&self, mut all: impl Iterator<Item = (&'t Type, &'t Type)>) -> bool {
        let mut seen: Vec<(Type, Type)> = vec![];
        all.all(|(p, t)| {
            self.goes(p, t, &mut |p, t| match seen.iter().find(|(q, _)| q == p) {
                Some((_, had)) => self.goes_with(had, t) || self.goes_with(t, had),
                None => {
                    seen.push((p.clone(), t.clone()));
                    true
                }
            })
        })
    }

    /// `open`: whether a type that stands for any may stand for this one.
    fn goes(&self, p: &Type, t: &Type, open: &mut dyn FnMut(&Type, &Type) -> bool) -> bool {
        match (self.known(p), self.known(t)) {
            (p, t) if is_open(p) => open(p, t),
            (_, Type::Var { .. } | Type::Never) => true,
            (Type::List { a: p }, Type::List { a: t }) | (Type::Option { a: p }, Type::Option { a: t }) => self.goes(p, t, open),
            (Type::Named { h: p, args: ps }, Type::Named { h: t, args: ts }) => {
                p == t && ps.iter().flatten().zip(ts.iter().flatten()).all(|(p, t)| self.goes(p, t, open))
            }
            (Type::Fn { params: ps, ret: p, .. }, Type::Fn { params: ts, ret: t, .. }) => {
                ps.len() == ts.len() && ps.iter().zip(ts).all(|(p, t)| self.goes(p, t, open)) && self.goes(p, t, open)
            }
            (p, t) => p == t,
        }
    }

    /// The expression at `at`, last, after all that it is in.
    fn way_to(&self, at: &NodeSpan) -> Vec<&'e Expr> {
        self.way(&|e| e.span.as_deref().is_some_and(|s| std::ptr::eq(s, at)))
    }

    /// The first expression that `is` it, last, after all that it is in.
    pub(super) fn way(&self, is: &dyn Fn(&Expr) -> bool) -> Vec<&'e Expr> {
        fn go<'a>(e: &'a Expr, is: &dyn Fn(&Expr) -> bool, way: &mut Vec<&'a Expr>) -> bool {
            way.push(e);
            if is(e) || children(e).into_iter().any(|c| go(c, is, way)) {
                return true;
            }
            way.pop();
            false
        }
        let mut way = vec![];
        if let Some(body) = self.body {
            go(body, is, &mut way);
        }
        way
    }

    fn place(&self, at: &NodeSpan) -> Option<Place<'e>> {
        let mut above = self.way_to(at);
        let value = above.pop()?;
        let mut block = None;
        while above.last().is_some_and(|e| std::ptr::eq(result_expr(e), value)) {
            block = above.pop();
        }
        Some(Place { value, block, above })
    }

    /// What part of the value that `x` is about isn't as in an `expected`, if that is smaller than
    /// all of it: the `"a"` of `[1, "a"]`, or what a function gives.
    pub(super) fn part_of(&self, x: &Expectation, expected: &Type) -> Option<Part> {
        let value = self.place(x.node.as_deref().filter(|_| !x.no_value)?)?.value;
        self.part(value, expected)
    }

    fn part(&self, e: &Expr, expected: &Type) -> Option<Part> {
        let within = |x: &Expr, wanted: &Type| {
            let x = result_expr(x);
            let had = self.types.get(&key(x)).filter(|had| !self.goes_with(wanted, had))?;
            // `[1, 2]` for a list of functions.
            if is_function(self.known(wanted)) && !is_function(self.known(had)) {
                return None;
            }
            self.part(x, wanted).or_else(|| Some(Part { at: x.span.clone()?, found: had.clone(), expected: wanted.clone() }))
        };
        match (&e.k, self.known(expected)) {
            (ExprKind::List { items }, Type::List { a }) => items.iter().find_map(|x| within(x, a)),
            (ExprKind::Lam { body, .. }, Type::Fn { params: wanted, ret, .. }) => {
                let Type::Fn { params, .. } = self.known(self.types.get(&key(e))?) else { return None };
                let fit = params.len() == wanted.len() && params.iter().zip(wanted).all(|(p, w)| self.goes_with(p, w));
                fit.then(|| within(body, ret)).flatten()
            }
            (ExprKind::Ctor { ctor, args, as_fn: false, .. }, of) => match (ctor.as_str(), of, result_of(of)) {
                ("Some", Type::Option { a }, _) => within(args.first()?, a),
                ("Ok", _, Some([ok, _])) => within(args.first()?, ok),
                ("Err", _, Some([_, err])) => within(args.first()?, err),
                _ => None,
            },
            (ExprKind::If { t, e, .. }, _) => [t, e].into_iter().find_map(|x| self.part(result_expr(x), expected)),
            (ExprKind::Match { cases, let_else: false, .. }, _) => cases.iter().find_map(|c| self.part(result_expr(&c.body), expected)),
            _ => None,
        }
    }

    /// Is a value lost with the `;` that ends a block?
    pub(super) fn drops_a_value(&self, x: &Expectation) -> bool {
        let before = x.node.as_deref().and_then(|at| self.way_to(at).into_iter().rev().nth(1));
        let given = before.and_then(|e| if let ExprKind::Let { value, .. } = &e.k { self.types.get(&key(value)) } else { None });
        given.is_none_or(|t| !matches!(self.known(t), Type::Unit | Type::Never))
    }

    /// For a block that ends with a `let` or a `;`, and so gives nothing, where an `expected` is wanted.
    pub(super) fn after_the_last(&self, expected: &Type, x: &Expectation) -> Option<Help> {
        let at = x.node.as_deref().filter(|at| at.stmt || at.semi)?;
        let say = format!("the block ends with a `{}`: write what it gives after that", if at.semi { ";" } else { "let" });
        let its_own = match &self.way_to(at).pop()?.k {
            ExprKind::Let { n, value, .. } if n != "_" => self.types.get(&key(value)).filter(|t| self.goes_with(expected, t)).map(|_| n),
            _ => None,
        };
        let insert = |text: &str| Some(vec![insert(at.end?, format!(" {text}"))]);
        Some(match its_own {
            Some(name) => maybe(format!("{say}, as in `{name}`"), insert(name)),
            None => Help { message: say, edits: insert("?todo"), applicability: Some(Applicability::Placeholder) },
        })
    }

    /// Where the `{ }` is that `x` is about, if it is one.
    pub(super) fn empty_block(&self, x: &Expectation) -> Option<Span> {
        let at = x.node.as_deref().filter(|at| !at.semi && !at.stmt)?;
        let is_unit = matches!(self.place(at)?.value.k, ExprKind::Lit { v: Value::Null, .. });
        (is_unit && self.env.text(&at.span())?.starts_with('{')).then(|| at.span())
    }

    /// The edits that write `before` and `after` around the value that `x` is about, so that they
    /// go with all of it, and with nothing else. `loose`: see [`Turn`].
    pub(super) fn around(&self, x: &Expectation, before: &str, after: &str, loose: bool) -> Option<Vec<Edit>> {
        let at = x.node.as_deref()?;
        let end = at.end?;
        if at.semi || at.stmt {
            // Of a block that ends with a `;` it is the `()` that nobody wrote.
            return Some(vec![insert(end, format!(" {before}(){after}"))]);
        }
        if let Some(span) = self.empty_block(x) {
            return Some(vec![Edit { span, text: format!("{{ {before}(){after} }}") }]);
        }
        let place = self.place(at)?;
        let (mut before, mut after) = (before.to_string(), after.to_string());
        if before.is_empty() && !is_plain(place.value) {
            before.push('(');
            after.insert(0, ')');
        }
        if loose && place.is_beside() {
            before.insert(0, '(');
            after.push(')');
        }
        if let Some(field) = place.short() {
            before.insert_str(0, &format!("{field}: "));
        }
        Some([(at.start, before), (end, after)].into_iter().filter(|(_, t)| !t.is_empty()).map(|(at, t)| insert(at, t)).collect())
    }

    /// For `fn() => x` where an `x` is wanted.
    pub(super) fn not_the_function(&self, x: &Expectation) -> Option<Help> {
        let at = x.node.as_deref()?;
        let place = self.place(at)?;
        if !matches!(&place.value.k, ExprKind::Lam { params, .. } if params.is_empty()) {
            return None;
        }
        let edits = || {
            let source = self.env.text(&at.span())?;
            let (head, rest) = source.split_once("=>")?;
            let written = head.trim_end().strip_prefix("fn")?.trim_start() == "()" && !head.contains('\n');
            let blank = rest.len() - rest.trim_start_matches(' ').len();
            let len = u32::try_from(head.len() + 2 + blank).ok().filter(|_| written && !rest.trim_start_matches(' ').starts_with(['\n', '\r']))?;
            let cut = Span::new(at.start, Pos::new(at.start.line, at.start.col + len));
            Some(vec![Edit { span: cut, text: String::new() }])
        };
        Some(maybe("the value itself is wanted here: leave out the `fn() =>`", edits()))
    }

    /// The error `why` for the literal `v` in a pattern, at `at`, with how it is written for a
    /// value of the type `of`.
    pub(super) fn other_literal(&self, v: &Value, at: Option<Span>, of: &Type, why: CErr) -> CErr {
        let of = self.zonk(of);
        let is_a = |t: &Type| {
            let t = self.known(t);
            matches!((v, t), (Value::Number(_), Type::Int) | (Value::String(_), Type::Text) | (Value::Bool(_), Type::Bool))
        };
        let written = lit_text(v);
        let (say, text) = match (v, &of) {
            (Value::String(s), Type::Int) if s.parse::<i64>().is_ok_and(|n| n.to_string() == *s) => ("a number has no quotes", s.clone()),
            (Value::String(s), Type::Bool) if s == "true" || s == "false" => ("a `Bool` has no quotes", s.clone()),
            (Value::Number(_) | Value::Bool(_), Type::Text) => ("a text has quotes", format!("\"{written}\"")),
            (_, Type::Option { a }) if is_a(a) => ("there may be no value", format!("Some({written})")),
            _ if result_of(&of).is_some_and(|[ok, _]| is_a(ok)) => ("it is in an `Ok`, if all went well", format!("Ok({written})")),
            _ => return why,
        };
        with_help(why, maybe(format!("{say}: `{text}`"), at.map(|span| vec![Edit { span, text: text.clone() }])))
    }

    /// The error `why` for the pattern `Some(x)` or `None`, at `at`, for a value of the type `of`,
    /// which is no `Option`.
    pub(super) fn always_there(&self, ctor: &str, at: Option<Span>, of: &Type, why: CErr) -> CErr {
        let of = self.zonk(of);
        let help = match &of {
            _ if result_of(&of).is_some() => {
                let text = if ctor == "Some" { "Ok" } else { "Err(_)" };
                maybe(format!("a `Result` is `Ok(value)` or `Err(why)`: write `{text}`"), at.map(|span| vec![Edit { span, text: text.into() }]))
            }
            Type::List { .. } => Help::msg("`List.get(xs, 0)` reads one item, as an `Option`"),
            Type::Fn { .. } | Type::Var { .. } => return why,
            _ => match self.cases_of(&of) {
                Some(cases) => one_of(&self.show(&of), &cases),
                None => Help::msg(format!("there is always a value here: use the `{}` as it is, without a `match`", self.show(&of))),
            },
        };
        with_help(why, help)
    }

    /// The error `why` of the pattern `pat` for what `scrut` gives, an `of`. Before 1.0,
    /// `Table.atomic` gave an `Option`.
    pub(super) fn no_option_to_match(&self, scrut: &Expr, of: &Type, pat: &Pat, why: CErr) -> CErr {
        let at = scrut.span.as_deref().filter(|_| self.is_for_an_option(pat, of));
        match (at.and_then(|at| self.try_atomic(at)), why) {
            (Some(help), CErr::Diag(mut d)) => {
                d.help.insert(0, help);
                CErr::Diag(d)
            }
            (_, why) => why,
        }
    }

    /// Whether a `Some` or `None` in `pat` is for what is no `Option`, if all of it is for a `t`.
    fn is_for_an_option(&self, pat: &Pat, t: &Type) -> bool {
        match (pat, self.known(t)) {
            (Pat::Ctor { ctor, args, .. }, Type::Option { a }) if ctor == "Some" => args.iter().any(|p| self.is_for_an_option(p, a)),
            (Pat::Ctor { ctor, .. }, t) => (ctor == "Some" || ctor == "None") && !matches!(t, Type::Option { .. }),
            _ => false,
        }
    }

    /// For a `found` where an `expected` is wanted, at `at`: `Table.tryAtomic`, if that gives it.
    pub(super) fn in_an_option(&self, found: &Type, expected: &Type, at: Option<&NodeSpan>) -> Option<Help> {
        let Type::Option { a } = expected else { return None };
        at.filter(|_| self.goes_with(a, found)).and_then(|at| self.try_atomic(at))
    }

    /// For `inner?`, which is `whole`, where `inner` is a `t`: neither a `Result` nor an `Option`.
    pub(super) fn nothing_to_take_out(&self, whole: &Expr, inner: &Expr, t: &Type) -> Option<Help> {
        let at = inner.span.as_deref()?;
        if let Type::Fn { params, ret, .. } = t {
            let to_call = params.is_empty() && (matches!(self.known(ret), Type::Option { .. }) || result_of(self.known(ret)).is_some());
            return to_call.then(|| maybe("call the function", at.span().end.map(|end| vec![insert(end, "()")])));
        }
        let mark = || {
            let end = stands(whole)?.end?;
            Some(vec![Edit { span: Span::new(Pos::new(end.line, end.col - 1), end), text: String::new() }])
        };
        self.try_atomic(at).or_else(|| Some(maybe("there is always a value here: leave out the `?`", mark())))
    }

    /// For `left == right`, where only the right side is an `Option`, of what the left side is if
    /// `same`.
    fn always_a_value(&self, left: &Expr, right: &Expr, same: bool) -> Option<Help> {
        if let Some(help) = left.span.as_deref().filter(|_| same).and_then(|at| self.try_atomic(at)) {
            return Some(help);
        }
        match &right.k {
            ExprKind::Ctor { ctor, .. } if ctor == "None" => Some(Help::msg("there is always a value on the left side, so it is never `None`")),
            ExprKind::Ctor { ctor, args, .. } if ctor == "Some" && same => {
                let value = args.first()?;
                let edits = || {
                    let (all, inner) = (stands(right)?, stands(value)?);
                    let (before, after) = (Span::new(all.start, inner.start), Span::new(inner.end?, all.end?));
                    Some(match is_plain(value) {
                        true => vec![Edit { span: before, text: String::new() }, Edit { span: after, text: String::new() }],
                        false => vec![Edit { span: before, text: "(".into() }],
                    })
                };
                Some(maybe("there is always a value on the left side: leave out the `Some`", edits()))
            }
            _ => None,
        }
    }

    /// For the value at `at`, where an `Option` is wanted: `Table.tryAtomic`, if it is what a
    /// `Table.atomic` gave.
    fn try_atomic(&self, at: &NodeSpan) -> Option<Help> {
        let mut way = self.way_to(at);
        let f = loop {
            match &way.last()?.k {
                ExprKind::Let { body, .. } => way.push(body),
                ExprKind::Local { i } => way = named_by_a_let(way, *i)?,
                ExprKind::Call { f, .. } => break f,
                _ => return None,
            }
        };
        let is_atomic = matches!(&f.k, ExprKind::Builtin { name, .. } if written_name(name) == "Table.atomic");
        let say =
            "`Table.tryAtomic` gives an `Option`, which is `None` if others keep getting in its way; `Table.atomic` gives the result itself, and fails then";
        is_atomic.then(|| maybe(say, f.span.as_ref().map(|at| vec![Edit { span: at.span(), text: "Table.tryAtomic".into() }])))
    }

    /// For what a trait is the type of, as in `fn add(form: Form<NewBook>)`: what to write instead,
    /// and what it is. None: the type is no trait's.
    pub(super) fn of_a_trait(&self, t: &Type) -> Option<(Help, String)> {
        let Type::Named { h, args: Some(args) } = self.known(t) else { return None };
        let [of] = args.as_slice() else { return None };
        if !self.type_def(h).ok()?.trait_ {
            return None;
        }
        let (name, of) = (self.env.type_name(h), self.show(of));
        let help = match h.as_str() {
            "Form" => format!("a handler gets a form that was sent as `FormBody<{of}>`, and the `{of}` is its `value`"),
            "Decode" => format!("a handler gets JSON that was sent as `Body<{of}>`, and the `{of}` is its `value`"),
            _ => format!("to take a `{of}`, write `{of}`"),
        };
        Some((Help::msg(help), format!("`{name}` is a trait, and a `{name}<{of}>` its impl for `{of}`, not a `{of}`")))
    }

    /// What `x.name` means at `at`, where `x` is an `of`, which has no such field: words, with an
    /// edit if it is clear, and notes.
    pub(super) fn method(&self, of: &Type, fields: &[(String, Type)], name: &str, at: &NodeSpan, call: Option<Call>) -> (Vec<Help>, Vec<String>) {
        if let Some(whole) = at.hides.as_deref() {
            let local = whole.split('.').next().unwrap_or(whole);
            return (vec![Help::msg(format!("`{local}` is a local here, which hides `{whole}`: give the local another name"))], vec![]);
        }
        let names = Names(self.env);
        let Some(module) = self.module_of(of) else { return (vec![], vec![]) };
        // `cart.total(item)` is `total(cart, item)`, where that is for a `Cart`.
        let beside = module.rsplit_once('.').map_or_else(|| name.to_string(), |(space, _)| format!("{space}.{name}"));
        let is_for =
            |f: &str| self.env.named(f).is_some_and(|f| matches!(f.sig, Type::Fn { params, .. } if params.first().is_some_and(|p| self.goes_with(p, of))));
        let own = format!("{module}.{name}");
        let meant = match () {
            () if names.has(&own) => Some(Meant::Called(own)),
            () if names.has(&beside) && is_for(&beside) => Some(Meant::Called(beside)),
            () => names::meant(&module, name, &names),
        };
        match meant {
            Some(Meant::Called(f)) if call.is_none() && self.takes_a_name(&f) => {
                (vec![maybe(format!("say which one, as in `{f}(x, \"id\")`"), self.with_its_name(&f, at))], vec![])
            }
            Some(Meant::Called(f)) => self.call_with(&f, of, at, call, last(&f) != name),
            Some(Meant::Written(how)) => (vec![Help::msg(how)], vec![]),
            _ if let Some(help) = self.like_a_field(of, fields, name, at, call) => (vec![help], vec![]),
            _ if let Some(help) = self.of_any_value(of, name, at, call) => (vec![help], vec![]),
            _ if let Some(help) = self.of_what_it_holds(of, name, at, call) => (vec![help], vec![]),
            // What JSON has inside is known only to the program that runs.
            _ if module == "Json" => {
                let edits = at.inner.zip(at.name).filter(|_| call.is_none()).and_then(|(x, field)| {
                    let rest = Edit { span: Span::new(x.end?, field.end?), text: format!(", \"{name}\")") };
                    Some(vec![insert(x.start, "Json.get("), rest])
                });
                let read = maybe("read a field of JSON with `Json.get`, which gives an `Option<Json>`", edits);
                (vec![read], vec!["or decode all of it into a type of yours: `Json.decode(json)` gives a `Result`".into()])
            }
            Some(Meant::Close(f)) => self.call_with(&f, of, at, call, true),
            Some(Meant::NoneOf(module, inside)) => (vec![], vec![names::what_it_has(&module, &inside)]),
            None => (vec![], vec![]),
        }
    }

    /// `u.getName()` for a `u` that has the field `name`, and `u.setName("Ada")`.
    fn like_a_field(&self, of: &Type, fields: &[(String, Type)], name: &str, at: &NodeSpan, call: Option<Call>) -> Option<Help> {
        let wanted = names::plain(name);
        let after = |starts: &[&str]| starts.iter().find_map(|s| wanted.strip_prefix(s).and_then(|n| fields.iter().find(|(f, _)| names::plain(f) == n)));
        if call.is_some_and(|c| c.args == 1)
            && let Some((field, _)) = after(&["set", "with"])
        {
            let of = self.show(of);
            let has_more = fields.len() > 1;
            let edits = || {
                let (x, all) = (at.inner?, call?.parentheses?);
                let (open, end) = (Pos::new(all.start.line, all.start.col + 1), all.end?);
                let mut edits = match has_more {
                    true => vec![insert(x.start, format!("{of} {{ ..")), Edit { span: Span::new(x.end?, open), text: format!(", {field}: ") }],
                    false => vec![Edit { span: Span::new(x.start, open), text: format!("{of} {{ {field}: ") }],
                };
                edits.push(Edit { span: Span::new(Pos::new(end.line, end.col - 1), end), text: " }".into() });
                Some(edits)
            };
            let rest = if has_more { "..x, " } else { "" };
            return Some(maybe(format!("no value changes: `{of} {{ {rest}{field}: .. }}` is a copy with another `{field}`"), edits()));
        }
        let all: Vec<String> = fields.iter().map(|(f, _)| f.clone()).collect();
        let similar = || suggest(name, &all).first().and_then(|s| fields.iter().find(|(f, _)| f == s));
        let (field, t) = after(&["", "get", "is", "has"]).or_else(similar)?;
        let edits = || {
            let mut span = at.name?;
            if !is_function(self.known(t))
                && let Some(call) = call
            {
                span.end = call.parentheses.filter(|_| call.args == 0)?.end;
            }
            Some(vec![Edit { span, text: field.clone() }])
        };
        Some(maybe(format!("a field with a similar name exists: `{field}`"), edits()))
    }

    /// `x.equals(y)`, `x.clone()` and what else a value of any type has in other languages.
    fn of_any_value(&self, of: &Type, name: &str, at: &NodeSpan, call: Option<Call>) -> Option<Help> {
        let cut = |all: Span| Some(Edit { span: Span::new(at.inner?.end?, all.end?), text: String::new() });
        match (names::plain(name).as_str(), call.map_or(0, |c| c.args)) {
            ("equals" | "eq" | "equalto" | "isequal" | "isequalto", 1) => {
                let edits = || {
                    let (x, all) = (at.inner?, call?.parentheses?);
                    let (open, end) = (Pos::new(all.start.line, all.start.col + 1), all.end?);
                    let close = Span::new(Pos::new(end.line, end.col - 1), end);
                    Some(vec![insert(x.start, "("), Edit { span: Span::new(x.end?, open), text: " == ".into() }, Edit { span: close, text: ")".into() }])
                };
                Some(maybe("two values are compared with `==`", edits()))
            }
            ("clone" | "cloned" | "copy" | "deepcopy" | "dup", 0) => {
                let edits = call.and_then(|c| c.parentheses).or(at.name).and_then(cut).map(|e| vec![e]);
                Some(maybe("no value changes, so none has to be copied: use it as it is", edits))
            }
            ("tostring" | "totext" | "str" | "string" | "asstring" | "astext" | "format" | "show" | "display" | "repr" | "inspect", 0) => {
                match self.by_a_trait(&self.module_of(of)?, "Text", of, &Type::Text) {
                    Some(turn) if self.no_text(of) => Some(Help::msg(turn.say)),
                    _ => Some(self.call_with("Text.of", of, at, call, false).0.remove(0)),
                }
            }
            ("tojson" | "asjson" | "json" | "serialize" | "tojsonstring", 0) => {
                Some(self.call_with(if name.to_lowercase().ends_with("string") { "Json.encode" } else { "Json.from" }, of, at, call, false).0.remove(0))
            }
            _ => None,
        }
    }

    /// `x.name` for something with a `User` in it, or with several, where that is what has a `name`.
    /// A copy, `User { ..x, age: 1 }`, reads fields too, and `at` has no name then.
    fn of_what_it_holds(&self, of: &Type, name: &str, at: &NodeSpan, call: Option<Call>) -> Option<Help> {
        let has = |t: &Type| {
            let Type::Named { h, .. } = self.known(t) else { return None };
            let fields = self.type_def(h).ok().filter(|t| t.opaque.is_none() && !t.trait_)?.record.clone()?;
            fields.iter().any(|(f, _)| f == name).then(|| self.show(t))
        };
        let of = self.known(of);
        let (cases, inside) = match of {
            _ if call.is_some() => return None,
            Type::List { a } => {
                has(a)?;
                return at.name.map(|_| Help::msg(format!("each item has one: `List.map(xs, fn(x) => x.{name})`")));
            }
            Type::Option { a } => (("Option", "Some(value)", "None"), has(a)?),
            _ => (("Result", "Ok(value)", "Err(why)"), has(&result_of(of)?[0])?),
        };
        let (kind, some, none) = cases;
        let (does, how) = match at.name {
            Some(_) => ("reads it", format!("value.{name}")),
            None => ("copies it", format!("{inside} {{ ..value, .. }}")),
        };
        Some(Help::msg(format!(
            "there may be no `{inside}`: `{kind}.map(x, fn(value) => {how})` {does} if there is one, and `match x {{ {some} => .., {none} => .. }}` looks at both cases"
        )))
    }

    /// Has a `t` no `impl ToText`?
    fn no_text(&self, t: &Type) -> bool {
        !matches!(t, Type::Bool | Type::Int | Type::Text) && head_key(t).is_none_or(|k| self.env.impl_for("ToText", &k).is_none())
    }

    /// Does `f` take a value and the name of a part of it, as `Request.query` does?
    fn takes_a_name(&self, f: &str) -> bool {
        self.env.named(f).is_some_and(|f| matches!(f.sig, Type::Fn { params, .. } if matches!(params[..], [_, Type::Text])))
    }

    /// `Request.query(x, "page")` for `x.query.page`, of which `at` is only the first part, and for
    /// `x.query.get("page")`.
    fn with_its_name(&self, f: &str, at: &NodeSpan) -> Option<Vec<Edit>> {
        let way = self.way_to(at);
        let above = way.len().checked_sub(2)?;
        let ExprKind::Field { name, .. } = &way[above].k else { return None };
        let (x, whole) = (at.inner?, way[above].span.as_deref()?);
        let rest = match above.checked_sub(1).map(|i| (&way[i].k, way[i].span.as_deref())) {
            Some((ExprKind::Call { f, args, pipe: false, .. }, Some(call))) if std::ptr::eq(&**f, way[above]) => {
                let open = call.inner?.start;
                let get = name == "get" && args.len() == 1;
                get.then(|| Edit { span: Span::new(x.end.unwrap_or(open), Pos::new(open.line, open.col + 1)), text: ", ".into() })?
            }
            _ => Edit { span: Span::new(x.end?, whole.end?), text: format!(", \"{name}\")") },
        };
        Some(vec![insert(x.start, format!("{f}(")), rest])
    }

    /// `f(x, ..)` for `x.name(..)` at `at`, and the type of `f` if it isn't the same or if it isn't
    /// clear what goes where.
    fn call_with(&self, f: &str, of: &Type, at: &NodeSpan, call: Option<Call>, renamed: bool) -> (Vec<Help>, Vec<String>) {
        let say = format!("there are no methods: call `{f}` with it");
        let Some(named) = self.env.named(f) else { return (vec![Help::msg(say)], vec![]) };
        let fits = matches!(&named.sig, Type::Fn { params, .. } if params.len() == 1 + call.map_or(0, |c| c.args) && self.goes_with(&params[0], of));
        let edits = || {
            let (x, name) = (at.inner?, at.name?);
            let rest = match call {
                None => Edit { span: Span::new(x.end?, name.end?), text: ")".into() },
                Some(c) => {
                    let open = c.parentheses?.start;
                    let text = if c.args == 0 { "" } else { ", " };
                    Edit { span: Span::new(x.end?, Pos::new(open.line, open.col + 1)), text: text.into() }
                }
            };
            Some(vec![insert(x.start, format!("{f}(")), rest])
        };
        let notes = if renamed || !fits { vec![format!("`{f}` has type `{}`", named.written)] } else { vec![] };
        (vec![maybe(say, fits.then(edits).flatten())], notes)
    }

    /// Is the expression at hand given to a call?
    pub(super) fn is_argument(&self) -> bool {
        let way = self.at.as_deref().map(|at| self.way_to(at)).unwrap_or_default();
        let [.., above, _] = way[..] else { return false };
        matches!(&above.k, ExprKind::Call { pipe: false, .. }) && operator(above).is_none()
    }

    /// The error for `whole`, which is `x?` for an `x` that is a `value`, where the function gives a
    /// `gives` and so can't end with what `?` leaves it with.
    pub(super) fn leaves_early(&mut self, whole: &Expr, x: &Expr, value: &Type, gives: &Type) -> Option<CErr> {
        let (value, gives) = (self.zonk(value), self.zonk(gives));
        let around = |before: &str, after: &str| self.around(&Expectation::new(Some(x), ""), before, after, false);
        let shown = tick(&self.show(&gives));
        let early = |with: &str| format!("this returns early with `{with}`, but the function returns {shown}");
        let (code, says, label, help) = match (&value, result_of(&value), result_of(&gives)) {
            (Type::Option { .. }, _, Some(_)) => {
                let hole = Help::fix("say what the error is where there is no value", around("Option.okOr(", ", ?error)")?, Applicability::Placeholder);
                ("S0312", "`?` needs the function to return an `Option`", early("None"), vec![hole])
            }
            (Type::Option { .. }, _, None) if !matches!(gives, Type::Option { .. }) => {
                let say = format!(
                    "make the return type `Option<{}>`, or say what to do without a value: `Option.withDefault(x, ..)`, or a `match`",
                    self.show(&gives)
                );
                ("S0312", "`?` needs the function to return an `Option`", early("None"), vec![Help::msg(say)])
            }
            (_, Some([_, err]), None) => {
                let help = match &gives {
                    Type::Option { a } => {
                        let to_option = maybe(
                            "make an `Option` of it, which drops the error",
                            around("Result.toOption(", ")").filter(|_| self.env.is_named("Result.toOption")),
                        );
                        vec![to_option, Help::msg(format!("or keep the error, with the return type `Result<{}, {}>`", self.show(a), self.show(err)))]
                    }
                    _ => vec![Help::msg(format!("make the return type `Result<{}, {}>`, or handle the error with `match`", self.show(&gives), self.show(err)))],
                };
                ("S0312", "`?` needs the function to return a `Result`", early("Err(..)"), help)
            }
            (_, Some([_, had]), Some([_, err])) => {
                let label = format!("this fails with {}, but the function's errors are {}", tick(&self.show(had)), tick(&self.show(err)));
                let (say, by) = self.other_error(had, err);
                ("S0302", "mismatched types", label, vec![maybe(say, by.and_then(|by| around("Result.mapErr(", &format!(", {by})"))))])
            }
            _ => return None,
        };
        let span = whole.span.as_deref().map(NodeSpan::span);
        Some(self.fail(code, says, DiagParts { span, ..Default::default() }.label(label).help(help), &[]))
    }

    /// How the error of a `Result` becomes one of another type, and the function that does it if it
    /// is clear.
    fn other_error(&self, had: &Type, wanted: &Type) -> (String, Option<&'static str>) {
        let (had, wanted) = (self.show(had), self.show(wanted));
        match (had.as_str(), wanted.as_str()) {
            ("Text", "HttpError") => {
                let by = self.env.is_named("Result.mapErr").then_some("HttpError.badRequest");
                ("turn the error into an `HttpError` first: `Result.mapErr(r, HttpError.badRequest)` for a 400, `Result.mapErr(r, fn(why) => HttpError.new(422, why))` for another status".into(), by)
            }
            ("HttpError", "Text") => {
                let by = self.env.is_named("Result.mapErr").then_some("fn(why) => why.message");
                ("take the text of the error first: `Result.mapErr(r, fn(why) => why.message)`".into(), by)
            }
            _ => (format!("turn the {} into a {} first: `Result.mapErr(r, fn(why) => ..)`", tick(&had), tick(&wanted)), None),
        }
    }

    /// What it most likely means to call `f`, which is no function.
    pub(super) fn called_anyway(&self, call: &Expr, f: &Expr, args: &[Expr], t: &Type) -> Vec<Help> {
        let piped = matches!(&call.k, ExprKind::Call { pipe: true, .. });
        match (&f.k, t) {
            (ExprKind::FieldPath { names }, _) => {
                let edits = || {
                    let [x] = args else { return None };
                    let gap = Span::new(x.span.as_deref()?.end?, f.span.as_deref()?.start);
                    (piped && is_plain(x)).then(|| vec![Edit { span: gap, text: String::new() }])
                };
                vec![maybe(format!("a field is read with a dot: `x.{}`", names.join(".")), edits())]
            }
            (_, Type::List { .. }) if args.len() == 1 => vec![Help::msg("`List.get(xs, 0)` reads one item, as an `Option`")],
            _ if args.is_empty() => {
                let edits = call.span.as_deref().and_then(|s| s.inner).map(|all| vec![Edit { span: all, text: String::new() }]);
                vec![maybe("this is a value already: leave out the `()`", edits)]
            }
            _ => vec![],
        }
    }

    /// What a value of the wrong type most likely means by where it stands.
    pub(super) fn by_its_place(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<Help> {
        let place = self.place(x.node.as_deref()?)?;
        let (node, above) = (place.value, &place.above);
        let whole = above.last().copied();
        if x.op.as_deref() == Some("!") {
            return self.negated(whole?, found);
        }
        if let Some(ExprKind::Call { f, .. }) = whole.map(|w| &w.k)
            && matches!(&f.k, ExprKind::Builtin { name, .. } if name == "neg")
            && let Some(of) = self.module_of(found)
            && let Some(neg) = Some(format!("{of}.neg")).filter(|f| self.env.is_named(f))
        {
            let edits = whole.and_then(|w| w.span.as_deref()).and_then(|at| {
                let x = at.inner?;
                Some(vec![Edit { span: Span::new(at.start, x.start), text: format!("{neg}(") }, insert(x.end?, ")")])
            });
            return Some(maybe(format!("for a `{of}` it is `{neg}`"), edits));
        }
        if let Some(help) = whole.and_then(|whole| self.as_a_choice(whole, above, node, found)) {
            return Some(help);
        }
        if x.op.is_some()
            && let Some(help) = whole.and_then(|whole| self.beside_an_operator(whole, &above[..above.len() - 1], x))
        {
            return Some(help);
        }
        if let Some(help) = whole.filter(|_| x.op.is_none()).and_then(|whole| self.beside_others(whole, place.block.unwrap_or(node))) {
            return Some(help);
        }
        if let Some(help) = self.case_for(node, expected, true).or_else(|| self.number_for(node, expected)).or_else(|| self.markup_for(node, expected)) {
            return Some(help);
        }
        match expected {
            // `Task.all([load(1)])`
            Type::List { a } => match (self.known(a), &node.k) {
                (Type::Fn { params, .. }, ExprKind::List { items }) if params.is_empty() && !items.is_empty() && !self.holds_functions(found) => {
                    let edits = items.iter().map(|x| Some(insert(stands(x)?.start, "fn() => "))).collect();
                    Some(maybe("a list of functions is wanted here: `[fn() => .., fn() => ..]`", edits))
                }
                _ => None,
            },
            Type::Fn { params, ret, .. } if !is_function(found) => {
                let at = node.span.as_deref()?;
                if let ExprKind::Call { f, pipe: false, .. } = &node.k
                    && at.op.is_none()
                    && self.types.get(&key(f)).is_some_and(|t| self.goes_with(expected, t))
                {
                    return Some(Help::msg(NOT_CALLED));
                }
                let before = match params.len() {
                    0 => "fn() => ",
                    1 => "fn(x) => ",
                    _ => return None,
                };
                // The braces around the body of a function, and of an `if`, are not a value's own.
                let own = |block: &Expr| match whole.map(|w| &w.k) {
                    Some(ExprKind::Lam { .. }) => above.len() > 1,
                    Some(ExprKind::If { t, e, .. }) => ![t, e].into_iter().any(|b| std::ptr::eq(&**b, block)),
                    _ => true,
                };
                let edits = || match place.block {
                    Some(block) if own(block) => Some(vec![insert(stands(block)?.start, before)]),
                    _ => self.around(x, before, "", true),
                };
                self.goes_with(ret, found).then(|| maybe(format!("a function is wanted here: `{before}..`"), edits()))
            }
            _ => match found {
                Type::Fn { params, ret, .. } if !params.is_empty() && !is_open(self.known(ret)) && self.goes_with(ret, expected) => {
                    let takes: Vec<String> = params.iter().map(|p| self.show(p)).collect();
                    Some(Help::msg(format!("this is the function: call it with what it takes, `({})`", takes.join(", "))))
                }
                _ => None,
            },
        }
    }

    /// `{ready && "x"}` and `name || "x"`, which give one of their sides where any value can be taken
    /// for a condition.
    fn as_a_choice(&self, whole: &Expr, above: &[&Expr], node: &Expr, found: &Type) -> Option<Help> {
        let (op, [left, right]) = operator(whole)?;
        let around = |before: &str, between: &str, after: &str| {
            let (first, last) = (stands(left)?, stands(right)?);
            let gap = Edit { span: Span::new(first.end?, last.start), text: between.into() };
            Some(vec![insert(first.start, before), gap, insert(last.end?, after)])
        };
        match (op, self.known(found)) {
            ("||", Type::Option { a }) if std::ptr::eq(left, node) && self.env.is_named("Option.withDefault") => {
                let fits = self.types.get(&key(right)).is_some_and(|t| self.goes_with(a, t));
                fits.then(|| maybe("say what to take if there is none", around("Option.withDefault(", ", ", ")")))
            }
            ("&&", Type::Text) if std::ptr::eq(right, node) => {
                let in_markup = above.iter().rev().nth(1).is_some_and(|e| {
                    matches!(&e.k, ExprKind::Call { f, .. } if matches!(&f.k, ExprKind::Builtin { name, .. } if matches!(name.as_str(), "Html.of" | "Html.attr")))
                });
                let is_shown = in_markup || matches!(right.k, ExprKind::Lit { .. });
                is_shown.then(|| maybe("`&&` gives a `Bool`: choose with `if`", around("if ", " { ", " } else { \"\" }")))
            }
            _ => None,
        }
    }

    /// For the value of an attribute, which is a list of texts: `class={["a", "b"]}`.
    pub(super) fn as_one_text(&self) -> Help {
        let edits = || {
            let way = self.way_to(self.at.as_deref()?);
            let value = way.iter().rev().find_map(|e| if let ExprKind::Call { args, .. } = &e.k { args.get(1) } else { None })?;
            let at = stands(value)?;
            Some(vec![insert(at.start, "Text.join("), insert(at.end?, ", \" \")")])
        };
        maybe("join the texts, with a space between them", edits())
    }

    fn holds_functions(&self, list: &Type) -> bool {
        matches!(self.known(list), Type::List { a } if is_function(self.known(a)))
    }

    /// `!x` for an `x` that is no `Bool`.
    fn negated(&self, whole: &Expr, found: &Type) -> Option<Help> {
        let (say, before, after) = match found {
            Type::List { .. } => ("ask if the list is empty", "List.isEmpty(", ")"),
            Type::Option { .. } if self.env.is_named("Option.isNone") => ("ask if there is no value", "Option.isNone(", ")"),
            Type::Text => ("ask if the text is empty", "", " == \"\""),
            Type::Int => ("ask if it is zero", "", " == 0"),
            _ => return None,
        };
        let edits = || {
            let at = whole.span.as_deref()?;
            let x = at.inner?;
            Some(vec![Edit { span: Span::new(at.start, x.start), text: before.into() }, insert(x.end?, after)])
        };
        Some(maybe(say, edits()))
    }

    /// The operator of `whole` is for other types than those of its sides, or it takes something
    /// else than it seems to. `above` is all that it is in.
    fn beside_an_operator(&self, whole: &Expr, above: &[&Expr], x: &Expectation) -> Option<Help> {
        let (op, [left, right]) = operator(whole)?;
        let [l, r] = x.op_args.as_deref()? else { return None };
        let (l, r) = (self.known(l), self.known(r));
        let start = |at: Option<Span>| at.map(|at| at.start);
        let chain = start(whole.span.as_deref().and_then(|s| s.inner)) == start(stands(left));
        if chain && compares(op) && operator(left).is_some_and(|(op, _)| compares(op)) && !matches!(r, Type::Bool) {
            return Some(Help::msg("compare twice, with `&&` between them: `a < b && b < c`"));
        }
        if let Some(end) = self.piped_part(whole, above, l, r) {
            let edits = stands(right).map(|s| vec![insert(s.start, "("), insert(end, ")")]);
            return Some(maybe(format!("`|>` takes all that is on its left, with the `{op}`: put parentheses around the part it is for"), edits));
        }
        if matches!(op, "==" | "!=")
            && let Some(help) = self.case_for(left, r, false).or_else(|| self.case_for(right, l, false))
        {
            return Some(help);
        }
        if matches!(op, "==" | "!=")
            && let Type::Option { a } = r
            && !matches!(l, Type::Option { .. })
            && let Some(help) = self.always_a_value(left, right, self.goes_with(a, l))
        {
            return Some(help);
        }
        // The left side of a comparison says of which type both are, but no `Dec` is an `Int`.
        if compares(op) && matches!(l, Type::Int) && self.module_of(r).as_deref() == Some("Dec") {
            let edits = stands(left).and_then(|s| Some(vec![insert(s.start, "Dec.fromInt("), insert(s.end?, ")")]));
            return Some(maybe("convert the number with `Dec.fromInt`", edits));
        }
        match (op, l, r) {
            ("%", Type::Text, _) => return Some(Help::msg("a value goes into a text as it is, as in `\"Hi ${name}\"`")),
            ("+", Type::List { .. }, Type::List { .. }) => {
                let at = whole.span.as_deref()?.op?;
                return Some(maybe("join lists with `++`", Some(vec![Edit { span: at, text: "++".into() }])));
            }
            ("++", Type::Text, Type::List { a }) | ("++", Type::List { a }, Type::Text) => {
                let list = if matches!(l, Type::List { .. }) { left } else { right };
                let texts = matches!(self.known(a), Type::Text);
                let edits = stands(list).filter(|_| texts).and_then(|s| Some(vec![insert(s.start, "Text.join("), insert(s.end?, ", \", \")")]));
                return Some(maybe(
                    if texts { "join the texts of the list first" } else { "make a text of the list first, as in `Text.join(List.map(xs, f), \", \")`" },
                    edits,
                ));
            }
            _ => {}
        }
        // `price * 2` with a `Dec`.
        let called: &[&str] = match op {
            "+" => &["add", "plus"],
            "-" => &["sub", "minus"],
            "*" => &["mul", "times"],
            "/" => &["div"],
            _ => return None,
        };
        let module = [l, r].into_iter().filter(|t| !matches!(t, Type::Int) && !is_open(t)).find_map(|t| self.module_of(t))?;
        if module == "Instant" {
            return Some(Help::msg("`Time.add(t, Duration.minutes(5))` is a later time, and `Time.between(a, b)` the time from `a` to `b`"));
        }
        let call = |f: &str| {
            let at = whole.span.as_deref()?;
            let left = at.inner?;
            let comma = Edit { span: Span::new(left.end?, at.op?.end?), text: ",".into() };
            Some(vec![insert(left.start, format!("{f}(")), comma, insert(at.end?, ")")])
        };
        if module == "Date" {
            let edits = (op == "+" && matches!(r, Type::Int)).then(|| call("Date.addDays")).flatten();
            return Some(maybe("`Date.addDays(d, 7)` is a week later, and `Date.daysBetween(a, b)` counts the days from `a` to `b`", edits));
        }
        let f = called.iter().map(|f| format!("{module}.{f}")).find(|f| self.env.is_named(f))?;
        let named = self.env.named(&f)?;
        let takes_two = matches!(&named.sig, Type::Fn { params, .. } if params.len() == 2);
        let written = if takes_two { String::new() } else { format!(", which has type `{}`", named.written) };
        Some(maybe(format!("for a `{module}` it is `{f}`{written}"), takes_two.then(|| call(&f)).flatten()))
    }

    /// Where the pipe ends that is for only the right side of `whole`, as in
    /// `"n: " ++ xs |> List.length |> Int.toText`: what it gives has to go with the left side.
    fn piped_part(&self, whole: &Expr, above: &[&Expr], l: &Type, r: &Type) -> Option<Pos> {
        let (mut inner, mut end) = (whole, None);
        for pipe in above.iter().rev() {
            let ExprKind::Call { f, args, pipe: true, .. } = &pipe.k else { break };
            let Some(Type::Fn { params, ret, .. }) = self.types.get(&key(f)).map(|t| self.known(t)) else { break };
            let first = params.first()?;
            if !args.first().is_some_and(|a| std::ptr::eq(a, inner)) {
                break;
            }
            if std::ptr::eq(inner, whole) && !(self.goes_with(first, r) && (is_open(self.known(first)) || !self.goes_with(first, l))) {
                return None;
            }
            if self.goes_with(ret, l) {
                end = pipe.span.as_deref().and_then(|s| s.end);
            }
            inner = pipe;
        }
        end
    }

    /// The arguments of a call, of which `node` is one, where they stand in each other's place.
    fn beside_others(&self, call: &Expr, node: &Expr) -> Option<Help> {
        const MOST: usize = 6;
        let ExprKind::Call { f, args, pipe, .. } = &call.k else { return None };
        if args.len() > MOST || !args.iter().any(|a| std::ptr::eq(a, node)) {
            return None;
        }
        // A function that takes its types from the call is checked after the other arguments.
        let goes = |a: &Expr, p: &Type| match (&a.k, self.known(p), self.types.get(&key(a))) {
            (ExprKind::Lam { params, .. }, Type::Fn { params: takes, .. }, None) => params.len() == takes.len(),
            // `.name` is also the function that reads that field.
            (ExprKind::FieldPath { .. }, Type::Fn { params: takes, .. }, _) => takes.len() == 1,
            (_, p, Some(t)) => self.goes_with(p, t),
            _ => false,
        };
        let order = |f: &Type| {
            let Type::Fn { params, .. } = f else { return None };
            // `Table.put(notes, note, id)`: each of them could be the key.
            let all = |order: &[usize]| {
                let known = order.iter().zip(params).filter_map(|(i, p)| Some((p, self.types.get(&key(&args[*i]))?)));
                self.go_with(known.filter(|(p, _)| !matches!(self.known(p), Type::Fn { .. })))
            };
            let as_it_is: Vec<usize> = (0..args.len()).collect();
            let fits = params.len() == args.len() && !(params.iter().zip(args).all(|(p, a)| goes(a, p)) && all(&as_it_is));
            fits.then(|| best_order(args.len(), &|i, place| goes(&args[i], &params[place]), &all)).flatten().filter(|(order, _)| *order != as_it_is)
        };
        // What the arguments before this one have settled may be wrong, if they aren't in their place.
        let callee = self.callee_name(f);
        let named = self.env.named(&callee);
        let (now, first) = (order(self.known(self.types.get(&key(f))?)), named.as_ref().and_then(|f| order(&f.sig)));
        let (order, all) = [&now, &first].into_iter().flatten().find(|(_, all)| *all).or(now.as_ref()).or(first.as_ref())?;
        let edits = || {
            let at = |i: usize| stands(&args[i]);
            let moved = order.iter().enumerate().filter(|(place, i)| place != *i);
            moved.map(|(place, i)| Some(Edit { span: at(place)?, text: self.env.text(&at(*i)?)? })).collect()
        };
        let edits = if !all || *pipe && order[0] != 0 { None } else { edits() };
        let say = match named {
            Some(f) => format!("the arguments go in another order: `{}` has type `{}`", callee.strip_prefix("std.").unwrap_or(&callee), f.written),
            None => "the arguments go in another order".into(),
        };
        Some(maybe(say, edits))
    }

    /// What to do about a call that has fewer arguments than there are `params`, of the types
    /// `given`: a hole for each that is missing, in the place that it has.
    pub(super) fn left_out(&self, callee: &str, call: &Expr, params: &[Type], given: &[Type]) -> Help {
        const MOST: usize = 8;
        let (n, k) = (params.len(), given.len());
        let fits = |i: usize, place: usize| self.goes_with(&params[place], &given[i]).then(|| usize::from(!is_open(self.known(&params[place]))));
        let all = |places: &[usize]| self.go_with(places.iter().zip(given).map(|(place, t)| (&params[*place], t)));
        let places = if n > MOST { None } else { best_places(k, n, &fits, &all) };
        // `Response.html(page)`: what is given isn't the status, whatever else it may be.
        let is_status = callee.starts_with("Response.")
            && k + 1 == n
            && matches!((&params[0], given.first().map(|t| self.known(t))), (Type::Int, Some(t)) if *t != Type::Int);
        if is_status && callee != "Response.error" {
            let edits = self.put_between(call, &[(0, "200".into())]);
            return maybe("say the status first, as in `200` for a page that is there", edits);
        }
        let places = places.unwrap_or_else(|| if is_status { (1..n).collect() } else { (0..k).collect() });
        // Which argument each comes before, and what they are: `?arg1, ?arg2`.
        let mut holes: Vec<(usize, String)> = vec![];
        for missing in (0..n).filter(|p| !places.contains(p)) {
            let before = places.iter().take_while(|p| **p < missing).count();
            match holes.last_mut().filter(|(at, _)| *at == before) {
                Some((_, all)) => *all += &format!(", ?arg{}", missing + 1),
                None => holes.push((before, format!("?arg{}", missing + 1))),
            }
        }
        let message = format!("fill the missing argument{} with typed holes to keep going", if n - k > 1 { "s" } else { "" });
        Help { message, edits: self.put_between(call, &holes), applicability: Some(Applicability::Placeholder) }
    }

    /// Edits that put each of these before the argument with its number, or after all of them.
    fn put_between(&self, call: &Expr, new: &[(usize, String)]) -> Option<Vec<Edit>> {
        let ExprKind::Call { f, args, pipe, .. } = &call.k else { return None };
        let end = |e: &Expr| e.span.as_ref()?.end;
        let (called, close) = (end(f)?, end(call)?);
        let between = |from: Pos, to: Pos| self.env.text(&Span::new(from, to));
        let after_open = |p: Pos| Pos::new(p.line, p.col + 1);
        // A piped value stands before the function.
        let first = usize::from(*pipe);
        let put = |(at, text): &(usize, String)| match () {
            () if *at < first => None,
            () if *pipe && args.len() == 1 && called == close => Some(insert(close, format!("({text})"))),
            () if !between(called, close)?.starts_with('(') => None,
            () if args.len() == first => Some(insert(after_open(called), text.clone())),
            () if *at == first => Some(insert(after_open(called), format!("{text}, "))),
            () => {
                let last = end(&args[at - 1])?;
                match args.get(*at) {
                    Some(next) => {
                        let next = next.span.as_ref()?.start;
                        (between(last, next)?.trim() == ",").then(|| insert(next, format!("{text}, ")))
                    }
                    // After a `,` that is there already, or before the `)`.
                    None if matches!(between(last, close)?.trim(), ")") || between(last, close)?.contains(',') => Some(insert(last, format!(", {text}"))),
                    None => Some(insert(Pos::new(close.line, close.col - 1), format!(", {text}"))),
                }
            }
        };
        new.iter().map(put).collect()
    }

    /// The case of the type `of` that the text `e` stands for. `named`: only if it has the name of
    /// one, otherwise also which there are.
    fn case_for(&self, e: &Expr, of: &Type, named: bool) -> Option<Help> {
        let ExprKind::Lit { v: Value::String(text), .. } = &e.k else { return None };
        let cases = self.cases_of(of)?;
        let at = e.span.as_deref().map(NodeSpan::span);
        case_named(text, &self.show(of), &cases, at).or_else(|| (!named).then(|| one_of(&self.show(of), &cases)))
    }

    /// The number that the text `e` has, where one is wanted.
    fn number_for(&self, e: &Expr, of: &Type) -> Option<Help> {
        let ExprKind::Lit { v: Value::String(text), .. } = &e.k else { return None };
        let number = match self.module_of(of)?.as_str() {
            "Int" => text.parse::<i64>().ok()?.to_string(),
            "Dec" => decimal(text).filter(|_| self.env.is_named("Dec.of"))?,
            _ => return None,
        };
        let edits = e.span.as_deref().map(|at| vec![Edit { span: at.span(), text: number.clone() }]);
        Some(maybe(format!("write the number, without quotes: `{number}`"), edits))
    }

    /// The markup that stands in the text `e`, where a page is wanted, or a part of one.
    fn markup_for(&self, e: &Expr, of: &Type) -> Option<Help> {
        let is_answer = match self.module_of(of)?.as_str() {
            "Html" => false,
            "Response" => true,
            _ => return None,
        };
        let at = e.span.as_deref()?.span();
        let source = self.env.text(&at)?;
        let toks = lex(&source).ok()?;
        let [first, .., last, _] = &toks[..] else { return self.markup_in(&source, toks.first()?, at, is_answer) };
        let is_one = first.t == T::TextStart && last.t == T::TextEnd && toks[1..].iter().all(|t| t.t != T::TextStart);
        is_one.then(|| self.markup_in(&source, first, at, is_answer)).flatten()
    }

    fn markup_in(&self, source: &str, first: &Tok, at: Span, is_answer: bool) -> Option<Help> {
        let tag = first.v.trim_start().strip_prefix('<')?;
        if tag.starts_with('!') || tag.starts_with("html") {
            return Some(Help::msg("a page is `Html.page(\"Title\", <p>..</p>)`, with markup that has no quotes around it"));
        }
        if !tag.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return None;
        }
        let markup = match first.t {
            T::RawText => source.strip_prefix("\"\"\"")?.strip_suffix("\"\"\"")?.to_string(),
            _ => source.strip_prefix('"')?.strip_suffix('"')?.replace("\\\"", "\"").replace("${", "{"),
        };
        let markup = markup.trim();
        let is_same = !markup.contains('\\') && (first.t != T::RawText || !markup.contains('{'));
        let reads = is_same && parse_program(&format!("fn page(): Html {{ {markup} }}")).is_ok();
        let text = if is_answer { format!("Response.html(200, {markup})") } else { markup.to_string() };
        Some(maybe("write the markup itself, without quotes, and a value in it as in `<p>{name}</p>`", reads.then(|| vec![Edit { span: at, text }])))
    }

    /// Is this a text or a number that stands in the code?
    pub(super) fn is_written(&self, x: &Expectation) -> bool {
        x.node.as_deref().and_then(|at| self.way_to(at).pop()).is_some_and(|e| matches!(e.k, ExprKind::Lit { .. }))
    }

    /// What else there is to say of a `found` where an `expected` is wanted.
    pub(super) fn in_other_places(&self, _found: &Type, expected: &Type, x: &Expectation) -> Option<Help> {
        let way = self.way_to(x.node.as_deref()?);
        self.case_for(way.last()?, expected, false)
    }

    /// The cases of a type whose values are only names, or names with something in them.
    pub(super) fn cases_of(&self, t: &Type) -> Option<Vec<String>> {
        let Type::Named { h, .. } = t else { return None };
        let of = self.env.type_def(h).filter(|t| t.opaque.is_none() && h != "Result")?;
        let cases: Vec<String> = of.variants.iter().flatten().map(|(c, with)| if with.is_empty() { c.clone() } else { format!("{c}(..)") }).collect();
        (cases.len() > 1).then_some(cases)
    }

    /// How a `found` becomes an `expected`, if there is one usual way.
    fn turn(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<Turn> {
        let (found, expected) = (self.known(found), self.known(expected));
        if let Some((help, note)) = self.of_a_trait(found) {
            return Some(Turn::words(help.message).note(note));
        }
        if let Some(turn) = self.inside(found, expected, x) {
            return Some(turn);
        }
        if let Some([ok, err]) = result_of(expected) {
            return match result_of(found) {
                Some([had, its]) if self.goes_with(ok, had) => {
                    let (say, by) = self.other_error(its, err);
                    Some(match by {
                        Some(by) => Turn::around(say, "Result.mapErr(", &format!(", {by})")),
                        None => Turn::words(say),
                    })
                }
                Some(_) => None,
                None if self.module_of(found).as_deref() == Some("Json") => {
                    let (say, gives) = ("decode the JSON into the type", self.show(err));
                    Some(match gives.as_str() {
                        "HttpError" => Turn::around(say, "Json.decode(", ")"),
                        "Text" => Turn::around(say, "Result.mapErr(Json.decode(", "), fn(why) => why.message)"),
                        _ => Turn::words("`Json.decode(json)` reads it, with an `HttpError` if it doesn't fit"),
                    })
                }
                None if self.same(ok, found) => Some(Turn::around("wrap the value in `Ok`", "Ok(", ")")),
                None if self.same(err, found) => Some(Turn::around("wrap the error in `Err`", "Err(", ")")),
                None => None,
            };
        }
        let (from, to) = (self.module_of(found)?, self.module_of(expected)?);
        let gives = self.returns.as_ref().and_then(|t| result_of(self.known(t)));
        match found {
            _ if let Some([ok, err]) = result_of(found) => {
                return match gives {
                    _ if to == "Bool" && !self.same(ok, expected) => self.with("Result.isOk", "ask if it went well"),
                    Some([_, gives]) if self.same(gives, err) => Some(Turn::around("`?` takes the value out, and leaves the function with an error", "", "?")),
                    _ => Some(Turn::words("look at both cases first: `match x { Ok(value) => .., Err(why) => .. }`")),
                };
            }
            Type::Named { h, .. } if h == "Secret" => return Some(Turn::words(SECRET_NOTE)),
            Type::Option { .. } if to == "Bool" => return self.with("Option.isSome", "ask if there is a value"),
            Type::Option { .. } => return Some(Turn::words("look at both cases first: `match x { Some(value) => .., None => .. }`")),
            Type::Fn { .. } | Type::Unit | Type::Never => return None,
            _ => {}
        }
        let list_of = |a: &Type| Type::List { a: Box::new(a.clone()) };
        let special = match (from.as_str(), to.as_str()) {
            ("Html", "Response") => Some(Turn::around("answer with a page", "Response.html(200, ", ")")),
            ("Text", "Response") => Some(Turn::around("answer with plain text", "Response.text(200, ", ")")),
            ("Int", "Response") if self.is_written(x) => Some(Turn::words("an answer is more than its status: `Response.text(404, \"not here\")`")),
            (_, "Response") => Some(Turn::around("answer with JSON", "Response.json(200, ", ")")),
            ("Text", "Html") => self.with("Html.text", "write the text into the page"),
            ("Html", "Text") => self.with("Html.render", "write the markup as text"),
            ("List", "Html") if self.goes_with(&list_of(expected), found) => self.with("Html.fragment", "put the pieces together"),
            ("List", "Text") if self.goes_with(&list_of(&Type::Text), found) => Some(Turn::around("join the texts", "Text.join(", ", \", \")")),
            ("List", "Bool") => Some(Turn::around("ask if there is an item", "!List.isEmpty(", ")")),
            ("Text", "Bool") => Some(Turn::around("ask if the text has any characters", "", " != \"\"").loose()),
            ("Int", "Bool") => Some(Turn::around("ask if it is not zero", "", " != 0").loose()),
            ("Bool", "Int") => Some(Turn::around("choose a number for each", "if ", " { 1 } else { 0 }").loose()),
            ("Table", "List") => self.with("Table.rows", "read its rows"),
            ("List", "Router") => self.with("Router.routes", "make a router of the routes"),
            ("Route", "Router") => Some(Turn::around("make a router of the route", "Router.routes([", "])")),
            ("Router", "Route") => Some(Turn::words("`Router.nest(\"/path\", router)` makes a route of a router, and `Router.merge(a, b)` one router of two")),
            // Python's `Set([1, 2])`.
            ("Patch", "Set") => Some(Turn::words("`Set(..)` is a case of `Patch`; a set is made with `Set.fromList([..])`")),
            ("Json", "Text") => {
                self.with("Json.encode", "write the JSON as text").map(|t| t.note("`Json.text(json)` gives the text that is in it, if it is one"))
            }
            ("Text", "Json") => self.with("Json.from", "make a JSON text of it").map(|t| t.note("`Json.parse(text)` reads the JSON that is written in it")),
            (_, "Json") => self.with("Json.from", "convert it with `Json.from`"),
            ("Int", "Instant") => self.with("Time.fromMs", "take it as milliseconds since 1970"),
            ("Instant", "Int") => self.with("Time.toMs", "take the milliseconds since 1970"),
            ("Instant", "Date") => self.with("Time.date", "take the day, in UTC"),
            ("Int", "Date") => Some(Turn::around("take the day of it, as milliseconds since 1970", "Time.date(Time.fromMs(", "))")),
            ("Dec", "Int") => self.with("Dec.toInt", "take the whole part"),
            ("Instant", "Text") => self.with("Time.iso", "write the time as text"),
            ("Date" | "DateTime", "Text") => self.with(&format!("{from}.iso"), "write it as text"),
            ("Request" | "Response", "Text") => self.with(&format!("{from}.body"), "take its body"),
            _ => None,
        };
        // Every number that a text can be was handled before.
        if from == "Text" && matches!(to.as_str(), "Int" | "Dec") && self.is_written(x) {
            return None;
        }
        special
            .or_else(|| self.by_name(&from, &to, found, expected))
            .or_else(|| self.taken_out(found, expected))
            .or_else(|| self.by_a_trait(&from, &to, found, expected).filter(|_| !self.is_written(x)))
    }

    /// How a list becomes one of other items, an `Option` or a `Result` one with another value, and
    /// a page one with other events.
    fn inside(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<Turn> {
        let (kind, each, had, wanted) = match (found, expected) {
            (Type::List { a: had }, Type::List { a: wanted }) => ("List", "each item", &**had, &**wanted),
            (Type::Option { a: had }, Type::Option { a: wanted }) => ("Option", "the value in it", &**had, &**wanted),
            _ => match (result_of(found), result_of(expected)) {
                (Some([had, its]), Some([wanted, err])) if self.goes_with(err, its) => ("Result", "the value in it", had, wanted),
                _ => return self.other_events(found, expected, x),
            },
        };
        let by = self.function_for(had, wanted, x)?;
        let map = format!("{kind}.map");
        self.env.is_named(&map).then(|| Turn::around(format!("convert {each} with `{by}`"), &format!("{map}("), &format!(", {by})")))
    }

    /// The types of the events of two pages, or of the pages in two lists.
    fn events<'t>(&'t self, a: &'t Type, b: &'t Type) -> Option<(&'t Type, &'t Type)> {
        match (self.known(a), self.known(b)) {
            (Type::Named { h, args: Some(a) }, Type::Named { h: same, args: Some(b) }) if h == same && matches!(h.as_str(), "Html" | "Attribute") => {
                Some((self.known(a.first()?), self.known(b.first()?)))
            }
            (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => self.events(a, b),
            _ => None,
        }
    }

    /// For a page with events, in a function whose signature has a bare `Html`: that is one with
    /// any events, which all that goes into it has to be as well.
    pub(super) fn with_its_events(&self, found: &Type, expected: &Type) -> Option<Help> {
        let (had, wanted) = self.events(found, expected)?;
        let any = matches!(wanted, Type::Param { i } if !self.bare.is_empty() && *i as usize + 1 == self.tnames.len());
        if !any || matches!(had, Type::Never) {
            return None;
        }
        let of = self.show(had);
        let edits = (!super::has_var(&self.zonk_ro(had))).then(|| self.bare.iter().map(|at| insert(*at, format!("<{of}>"))).collect());
        Some(maybe(format!("this has events of the type `{of}`: say so in the signature, with `{}`", self.show(found)), edits))
    }

    fn other_events(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<Turn> {
        let (had, wanted) = self.events(found, expected)?;
        if matches!(had, Type::Never) {
            return self.with("Html.static", "this has no events: it goes into any page with `Html.static`");
        }
        let of = self.show(had);
        if matches!(wanted, Type::Never) {
            return Some(Turn::words(format!(
                "this has events, of the type `{of}`, and here goes a page without any: they need a live view, and types that name them, as in `Html<{of}>`"
            )));
        }
        let say = format!("its events are of the type `{of}`, and those of the page `{}`: `Html.map` makes one of the other", self.show(wanted));
        Some(match self.function_for(had, wanted, x) {
            Some(by) => Turn::around(say, "Html.map(", &format!(", {by})")),
            None => Turn::words(say),
        })
    }

    /// The function that makes an `expected` of a `found`, if one does it alone.
    fn function_for(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<String> {
        if matches!((self.known(found), self.known(expected)), (Type::Int, Type::Text)) {
            return Some("Int.toText".into());
        }
        let (before, after) = self.turn(found, expected, x)?.around?;
        let f = before.strip_suffix('(').filter(|_| after == ")")?;
        f.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_')).then(|| f.to_string())
    }

    fn same(&self, a: &Type, b: &Type) -> bool {
        !matches!(self.known(a), Type::Var { .. }) && self.show(a) == self.show(b)
    }

    /// `f(value)`, where there is such a function.
    fn with(&self, f: &str, say: &str) -> Option<Turn> {
        self.env.is_named(f).then(|| Turn::around(say, &format!("{f}("), ")"))
    }

    /// The function that turns a `from` into a `to` by its name, as `Dec.fromInt` does.
    fn by_name(&self, from: &str, to: &str, found: &Type, expected: &Type) -> Option<Turn> {
        if from == to {
            return None;
        }
        if to == "Text" && !self.no_text(found) {
            return Some(Turn::around("write the value as text", "Text.of(", ")"));
        }
        if let Some(turn) = self.put_in(from, to, found, expected) {
            return Some(turn);
        }
        let short = last(to);
        let made = ["of", "from", "parse", "new", "make", "create"].map(|f| format!("{to}.{f}"));
        let own = [format!("{from}.to{short}"), format!("{from}.{}", names::with_first(short, char::to_ascii_lowercase)), format!("{to}.from{}", last(from))];
        let usual = own.into_iter().chain(made).filter(|f| f != "Text.of").filter_map(|f| Some((self.env.named(&f)?.sig, f)));
        let (mut parsed, gives) = (None, |ret: &Type| match ret {
            Type::Option { a } if self.goes_with(a, expected) => Some("Option"),
            _ => result_of(ret).filter(|[ok, _]| self.goes_with(ok, expected)).map(|_| "Result"),
        });
        for (sig, f) in usual {
            let Type::Fn { params, ret, eff } = &sig else { continue };
            if !matches!(&params[..], [p] if self.goes_with(p, found)) || !eff.is_empty() {
                continue;
            }
            match gives(ret) {
                Some(kind) => parsed = parsed.or(Some((f, kind))),
                None if self.goes_with(ret, expected) => return self.with(&f, &format!("convert it with `{f}`")),
                None => {}
            }
        }
        let (f, kind) = parsed.or_else(|| (from == "Text" && to == "Instant").then(|| ("Time.parseIso".to_string(), "Option")))?;
        let default = format!("{kind}.withDefault");
        let say = format!("convert it with `{f}`, and give a value for what is no `{to}`");
        let turn = match self.env.is_named(&default) {
            true => Turn { how: Applicability::Placeholder, ..Turn::around(say, &format!("{default}({f}("), "), ?default)") },
            false => Turn::words(say),
        };
        Some(turn.note(match kind {
            "Option" => "or handle both cases: `match value { Some(v) => v, None => ... }`",
            _ => "or handle both cases: `match value { Ok(v) => v, Err(why) => ... }`",
        }))
    }

    /// `UserId(5)`, for `type UserId = UserId(Int)`, `Round(circle)`, for `type Shape =
    /// Round(Circle) | Flat`, and `Money { cents: 5 }`.
    fn put_in(&self, from: &str, to: &str, found: &Type, expected: &Type) -> Option<Turn> {
        let Type::Named { h, args } = expected else { return None };
        let of = self.env.type_def(h).filter(|t| t.opaque.is_none())?;
        let holds = |inside: &Type| self.goes_with(&self.field_type(inside, h, args.as_deref().unwrap_or_default()), found);
        if let Some([(field, inside)]) = of.record.as_deref()
            && holds(inside)
        {
            return Some(Turn::around(format!("make a `{to}` of it"), &format!("{to} {{ {field}: "), " }"));
        }
        let cases = of.variants.as_deref().unwrap_or_default();
        let holding: Vec<&str> = cases.iter().filter(|(_, with)| matches!(&with[..], [one] if holds(one))).map(|(case, _)| case.as_str()).collect();
        match holding[..] {
            // TypeScript's `type Shape = Circle | Square`, a type of the values of two others.
            [] => cases.iter().find(|(case, with)| with.is_empty() && case == last(from)).map(|(case, _)| {
                Turn::words(format!(
                    "`{case}` is a case of `{to}` that holds nothing; for one that holds a `{from}`, write `{case}({from})` in the type and `{case}(..)` here"
                ))
            }),
            [case] => Some(Turn::around(format!("wrap the value in `{case}`"), &format!("{case}("), ")")),
            _ => {
                let all = holding.iter().map(|case| format!("`{case}(..)`")).collect::<Vec<_>>().join(", ");
                Some(Turn::words(format!("each of {all} holds a `{from}`: write the one that is meant")))
            }
        }
    }

    /// The 5 of a `UserId(5)`, and of a `Money { cents: 5 }`.
    fn taken_out(&self, found: &Type, expected: &Type) -> Option<Turn> {
        let Type::Named { h, args } = found else { return None };
        let of = self.env.type_def(h).filter(|t| t.opaque.is_none())?;
        if let Some(fields) = of.record.as_deref() {
            let fits = |t: &Type| !is_open(self.known(expected)) && self.goes_with(expected, &self.field_type(t, h, args.as_deref().unwrap_or_default()));
            let mut fitting = fields.iter().filter(|(_, t)| fits(t));
            let (field, _) = fitting.next().filter(|_| fitting.next().is_none())?;
            // A text is more often to say all that a record holds.
            let whole = matches!(self.known(expected), Type::Text) && fields.len() > 1;
            return (!whole).then(|| Turn::around(format!("take its `{field}`"), "", &format!(".{field}")));
        }
        let [(case, with)] = of.variants.as_deref()? else { return None };
        let [inside] = &with[..] else { return None };
        let after = format!(" {{ {case}(value) => value }}");
        self.goes_with(inside, expected).then(|| Turn::around(format!("take out what is in the `{case}`"), "match ", &after).loose())
    }

    /// What a trait does for the types of a program: write a value as text, or read one from JSON.
    fn by_a_trait(&self, from: &str, to: &str, found: &Type, expected: &Type) -> Option<Turn> {
        let declared = |t: &Type| matches!(t, Type::Named { h, .. } if self.env.type_def(h).is_some_and(|t| t.opaque.is_none() && (t.record.is_some() || t.variants.is_some())));
        match (from, to) {
            (_, "Text") if declared(found) => {
                let x: String = names::with_first(last(from), char::to_ascii_lowercase).chars().take(1).collect();
                Some(Turn::words(format!(
                    "say how a `{from}` is written: `impl ToText<{from}> {{ fn toText({x}: {from}): Text {{ .. }} }}`, then `\"${{x}}\"`"
                )))
            }
            ("Json", _) if declared(expected) => Some(Turn::words(format!("`Json.decode(json)` reads a `{to}` from it, as a `Result<{to}, HttpError>`"))),
            ("Text", _) if let Some(case) = self.cases_of(expected).and_then(|c| c.into_iter().find(|c| !c.contains('('))) => {
                let text = last(&case).to_lowercase();
                Some(Turn::words(format!("say which text is which: `match text {{ \"{text}\" => Some({case}), .., _ => None }}`")))
            }
            ("Text", _) if declared(expected) => {
                Some(Turn::words(format!("`Json.parse(text)` reads JSON, if the text is that, and `Json.decode(json)` a `{to}` from it")))
            }
            _ => None,
        }
    }

    /// The help for a `found` where an `expected` is wanted, if one usually becomes the other.
    pub(super) fn conversion(&self, found: &Type, expected: &Type, x: &Expectation) -> Option<(Help, Option<String>)> {
        let turn = self.turn(found, expected, x)?;
        let edits = turn.around.and_then(|(before, after)| self.around(x, &before, &after, turn.loose));
        Some((Help { message: turn.say, edits, applicability: Some(turn.how) }, turn.note))
    }
}

/// A `text` that has the name of one of the `cases` of the type `of`, and where it stands.
pub(super) fn case_named(text: &str, of: &str, cases: &[String], at: Option<Span>) -> Option<Help> {
    let case = cases.iter().find(|c| names::plain(c) == names::plain(&text.replace(['-', ' '], "")))?;
    Some(maybe(format!("the cases of `{of}` are no texts: write `{case}`"), at.map(|at| vec![Edit { span: at, text: case.clone() }])))
}

pub(super) fn one_of(of: &str, cases: &[String]) -> Help {
    Help::msg(format!("a value of `{of}` is one of {}", cases.iter().map(|c| tick(c)).collect::<Vec<_>>().join(", ")))
}

/// What a `Result` has, if it went well and if not.
fn result_of(t: &Type) -> Option<&[Type; 2]> {
    match t {
        Type::Named { h, args: Some(args) } if h == "Result" => args.as_slice().try_into().ok(),
        _ => None,
    }
}
