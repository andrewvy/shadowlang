//! Why a test failed that answered false: the part of its code that the answer came from, and
//! what was in it.
//!
//! The answer itself doesn't say. So the test runs once more, as a copy of its code that notes
//! what its parts are on the way ([`Parts::of`]). [`Parts::why`] then goes back from the answer
//! through what it only passed (`let`, `if`, `match`, `&&`, a handler) to the part that gave it.

use crate::core::{child_binds, children, pat_binds};
use crate::labels::Accepted;
use crate::typecheck::{TypeEnv, check_and_look};
use serde_json::Value;
use shadow_core::ast::{Case, Expr, ExprKind, HandleClause, Pat, TermDef, Type};
use shadow_core::nested;
use std::collections::HashMap;

/// `test.note(3, part)` is `part`, which the run remembers as its part 3. Only a copy of a test
/// has it: it is not in the language, so no code can name it.
pub const NOTE: &str = "test.note";

/// How much is said of one test: this many parts, each with so much of its source and its value.
const MOST_PARTS: usize = 8;
const SOURCE: usize = 160;
const VALUE: usize = 400;
/// Of two long values only this much is shown, from a little before they differ.
const LONG: usize = 100;
const BEFORE: usize = 30;

/// What a run noted of the parts of a test, by their numbers.
pub trait Notes {
    /// When the part last had a value, as a number that grows. None: never.
    fn when(&self, part: usize) -> Option<usize>;
    /// Its last value, if that is true or false.
    fn truth(&self, part: usize) -> Option<bool>;
    /// How often it was false.
    fn falses(&self, part: usize) -> usize;
    /// Its last value as messages show it. None if that says nothing, as for a function.
    fn shown(&self, part: usize) -> Option<String>;
}

/// The parts of a test's code that can say why it is false.
pub struct Parts<'d> {
    all: Vec<&'d Expr>,
    at: HashMap<*const Expr, usize>,
}

impl<'d> Parts<'d> {
    /// The parts of a test's code, and a copy of the code that notes each.
    pub fn of(code: &'d Expr) -> (Parts<'d>, Expr) {
        let mut parts = Parts { all: vec![], at: HashMap::new() };
        let copy = match &code.k {
            ExprKind::Lam { params, body } => nested::on_stack(nested::MAX_NESTING, || {
                let body = Box::new(parts.answer(body));
                code.keep(ExprKind::Lam { params: params.clone(), body })
            }),
            _ => code.clone(),
        };
        (parts, copy)
    }

    pub fn len(&self) -> usize {
        self.all.len()
    }

    pub fn is_empty(&self) -> bool {
        self.all.is_empty()
    }

    /// The type of each part of `d`, which is stored as `name`, where it is known.
    pub fn types(&self, name: &str, d: &TermDef, env: &dyn TypeEnv) -> Vec<Option<Type>> {
        let mut out = vec![None; self.all.len()];
        // It was accepted once. If it isn't any more, its types may be known all the same.
        _ = check_and_look(name, d, true, &Accepted::stored(name, d, env), &mut |cx| out = self.all.iter().map(|e| (cx.type_of)(e)).collect());
        out
    }

    /// Why the test was false, as `notes` tell: on the first line the part that was, on the others
    /// what was in it. `source` writes a part, given the names of the locals in scope there.
    pub fn why(&self, code: &Expr, notes: &dyn Notes, source: &dyn Fn(&Expr, &[String]) -> String) -> Option<String> {
        let ExprKind::Lam { body, .. } = &code.k else { return None };
        nested::on_stack(nested::MAX_NESTING, || {
            let mut tell = Tell { parts: self, notes, source, said: vec![] };
            tell.was_false(self.all[*self.at.get(&std::ptr::from_ref(&**body))?], Scope::default());
            tell.said.truncate(1 + MOST_PARTS);
            Some(tell.said.join("\n"))
        })
    }

    fn noted(&mut self, e: &'d Expr, copy: Expr) -> Expr {
        let part = self.all.len();
        self.all.push(e);
        self.at.insert(e, part);
        let f = Expr::new(ExprKind::Builtin { name: NOTE.into(), d: None });
        let part = Expr::new(ExprKind::Lit { v: Value::from(part), raw: false });
        Expr::new(ExprKind::Call { f: Box::new(f), args: vec![part, copy], using: None, pipe: false })
    }

    /// A copy of code that the answer comes from, or that decides where it does.
    fn answer(&mut self, e: &'d Expr) -> Expr {
        let k = match &e.k {
            // It is no value: the code that asked goes on.
            ExprKind::Resume { .. } => return e.clone(),
            ExprKind::Let { n, t, value, body, fields } => {
                let value = Box::new(self.answer(value));
                ExprKind::Let { n: n.clone(), t: t.clone(), value, body: Box::new(self.answer(body)), fields: *fields }
            }
            ExprKind::If { c, t, e } => ExprKind::If { c: Box::new(self.answer(c)), t: Box::new(self.answer(t)), e: Box::new(self.answer(e)) },
            ExprKind::Match { scrut, cases, let_else } => {
                let scrut = Box::new(self.answer(scrut));
                let cases = cases.iter().map(|c| Case { pat: c.pat.clone(), body: self.answer(&c.body), span: None }).collect();
                ExprKind::Match { scrut, cases, let_else: *let_else }
            }
            ExprKind::Handle { eff, args, state, body, ops, ret } => {
                let body = Box::new(self.answer(body));
                let mut clause = |c: &'d HandleClause| HandleClause { op: c.op.clone(), names: c.names.clone(), body: self.answer(&c.body) };
                let ops = ops.iter().map(&mut clause).collect();
                let ret = ret.as_deref().map(|c| Box::new(clause(c)));
                ExprKind::Handle { eff: eff.clone(), args: args.clone(), state: state.clone(), body, ops, ret }
            }
            ExprKind::Call { f, args, using, pipe } if logic(e).is_some() => {
                ExprKind::Call { f: f.clone(), args: args.iter().map(|a| self.answer(a)).collect(), using: using.clone(), pipe: *pipe }
            }
            _ => return self.asked(e),
        };
        let copy = e.keep(k);
        self.noted(e, copy)
    }

    /// A copy of code that finds out what the answer is, such as `total(order) == 350`.
    fn asked(&mut self, e: &'d Expr) -> Expr {
        let k = match &e.k {
            ExprKind::Call { f, args, using, pipe } => {
                let args = args.iter().map(|a| match &a.k {
                    // What it calls may answer with what this does: `List.all(xs, fn(x) => x > 3)`.
                    ExprKind::Lam { params, body } => a.keep(ExprKind::Lam { params: params.clone(), body: Box::new(self.answer(body)) }),
                    ExprKind::List { items } if checks(e, items) => {
                        let copy = a.keep(ExprKind::List { items: items.iter().map(|x| self.answer(x)).collect() });
                        self.noted(a, copy)
                    }
                    _ => self.within(a, true),
                });
                let args = args.collect();
                ExprKind::Call { f: f.clone(), args, using: using.clone(), pipe: *pipe }
            }
            ExprKind::Field { e: x, name } => ExprKind::Field { e: Box::new(self.within(x, true)), name: name.clone() },
            k => k.clone(),
        };
        let copy = e.keep(k);
        let copy = self.noted(e, copy);
        // `match x { _ => .. }` notes a local before that and binds nothing.
        mentions(e).into_iter().rev().fold(copy, |body, (i, at)| {
            let scrut = Box::new(self.noted(at, Expr::new(ExprKind::Local { i })));
            Expr::new(ExprKind::Match { scrut, cases: vec![Case { pat: Pat::Wild, body, span: None }], let_else: false })
        })
    }

    /// A copy of what goes into that. `deep`: with what goes into this in turn.
    fn within(&mut self, e: &'d Expr, deep: bool) -> Expr {
        let k = match &e.k {
            ExprKind::Lam { .. } | ExprKind::Local { .. } | ExprKind::FieldPath { .. } => return e.clone(),
            ExprKind::Call { f, args, using, pipe } if deep => {
                let args = args.iter().map(|a| if goes_in(e, a) { self.within(a, false) } else { a.clone() }).collect();
                ExprKind::Call { f: f.clone(), args, using: using.clone(), pipe: *pipe }
            }
            ExprKind::Field { e: x, name } if deep && goes_in(e, x) => ExprKind::Field { e: Box::new(self.within(x, false)), name: name.clone() },
            k => k.clone(),
        };
        let copy = e.keep(k);
        self.noted(e, copy)
    }
}

/// What a call is called with, or what a field is of.
fn inputs(e: &Expr) -> Vec<&Expr> {
    match &e.k {
        ExprKind::Call { args, .. } => args.iter().collect(),
        ExprKind::Field { e, .. } => vec![e],
        _ => vec![],
    }
}

/// The operands of `&&`, `||` or `!`.
fn logic(e: &Expr) -> Option<(&str, &[Expr])> {
    match &e.k {
        ExprKind::Call { f, args, .. } => match &f.k {
            ExprKind::Builtin { name, .. } if matches!((name.as_str(), args.len()), ("&&" | "||", 2) | ("!", 1)) => Some((name, args)),
            _ => None,
        },
        _ => None,
    }
}

/// The operator that `e` is a call of, such as `==`.
fn operator(e: &Expr) -> Option<&str> {
    match &e.k {
        ExprKind::Call { f, .. } => match &f.k {
            ExprKind::Builtin { name, .. } if !name.contains(char::is_alphabetic) => Some(name),
            _ => None,
        },
        _ => None,
    }
}

/// The two sides of an `==`.
fn sides(e: &Expr) -> Option<[&Expr; 2]> {
    match &e.k {
        ExprKind::Call { args, .. } if operator(e) == Some("==") => Some([args.first()?, args.get(1)?]),
        _ => None,
    }
}

/// Whether the items of a list that `call` is given are checks of their own, as in
/// `List.all([a == 1, isOk(b)], fn(ok) => ok)`.
fn checks(call: &Expr, items: &[Expr]) -> bool {
    let ExprKind::Call { args, .. } = &call.k else { return false };
    let answers = |x: &Expr| matches!(operator(x), Some("==" | "!=" | "<" | "<=" | ">" | ">=" | "&&" | "||" | "!"));
    operator(call).is_none() && (args.iter().any(is_itself) || items.iter().any(answers))
}

/// `fn(x) => x`
fn is_itself(e: &Expr) -> bool {
    matches!(&e.k, ExprKind::Lam { params, body } if params.len() == 1 && matches!(body.k, ExprKind::Local { i: 0 }))
}

/// Whether to say what this one of the inputs of `e` was: it was found out too, and `e` is not
/// text that is put together, whose value shows all that is in it.
fn goes_in(e: &Expr, input: &Expr) -> bool {
    let joins = |f: &Expr| matches!(&f.k, ExprKind::Builtin { name, .. } if name == "++" || name == "Text.of");
    !matches!(&e.k, ExprKind::Call { f, .. } if joins(f)) && matches!(input.k, ExprKind::Call { .. } | ExprKind::Field { .. })
}

/// The locals around `e` that it uses: which they are in its scope, and where it first does.
fn mentions(e: &Expr) -> Vec<(u32, &Expr)> {
    // `own`: how many of the locals in scope are its own.
    fn go<'d>(e: &'d Expr, own: u32, found: &mut Vec<(u32, &'d Expr)>) {
        if let ExprKind::Local { i } = &e.k
            && let Some(i) = i.checked_sub(own)
            && found.iter().all(|(x, _)| *x != i)
        {
            found.push((i, e));
        }
        for (c, n) in children(e).into_iter().zip(child_binds(e)) {
            go(c, own + n, found);
        }
    }
    let mut found = vec![];
    go(e, 0, &mut found);
    found
}

/// Where `e` first uses the local `i` of its scope.
fn mention(e: &Expr, i: u32) -> Option<&Expr> {
    mentions(e).into_iter().find_map(|(n, at)| (n == i).then_some(at))
}

/// The locals in scope, the last one last.
#[derive(Clone, Default)]
struct Scope<'d> {
    names: Vec<String>,
    /// The code that a local has its value from, where that is known, and how many locals are in
    /// scope there.
    values: Vec<Option<(&'d Expr, usize)>>,
}

impl<'d> Scope<'d> {
    fn add(&mut self, name: &str, value: Option<(&'d Expr, usize)>) {
        self.names.push(name.to_string());
        self.values.push(value);
    }

    /// Where local `i` is in it.
    fn place(&self, i: u32) -> Option<usize> {
        self.names.len().checked_sub(1 + i as usize)
    }
}

struct Tell<'a, 'd> {
    parts: &'a Parts<'d>,
    notes: &'a dyn Notes,
    source: &'a dyn Fn(&Expr, &[String]) -> String,
    said: Vec<String>,
}

impl<'d> Tell<'_, 'd> {
    fn part(&self, e: &Expr) -> Option<usize> {
        self.parts.at.get(&std::ptr::from_ref(e)).copied()
    }

    fn truth(&self, e: &Expr) -> Option<bool> {
        self.notes.truth(self.part(e)?)
    }

    fn when(&self, e: &Expr) -> Option<usize> {
        self.notes.when(self.part(e)?)
    }

    fn falses(&self, e: &Expr) -> usize {
        self.part(e).map_or(0, |part| self.notes.falses(part))
    }

    /// The part of `e` that gave its value, with what is in scope there in `scope`, and what
    /// chose the branch that this is in: a condition, or the value of a `match`.
    #[allow(clippy::type_complexity)]
    fn from(&self, mut e: &'d Expr, scope: &mut Scope<'d>) -> (&'d Expr, Option<(&'d Expr, Scope<'d>)>) {
        let mut chosen = None;
        loop {
            e = match &e.k {
                ExprKind::Let { n, value, body, .. } => {
                    scope.add(n, Some((value, scope.names.len())));
                    body
                }
                ExprKind::If { c, t, e: other } => {
                    chosen = Some((&**c, scope.clone()));
                    if self.truth(c) == Some(true) { t } else { other }
                }
                ExprKind::Match { scrut, cases, .. } => {
                    chosen = Some((&**scrut, scope.clone()));
                    let Some(ran) = cases.iter().max_by_key(|c| self.when(&c.body)) else { break };
                    pat_binds(&ran.pat).iter().for_each(|n| scope.add(n, None));
                    &ran.body
                }
                ExprKind::Handle { state, body, ops, ret, .. } => {
                    // The last one that was done, as a clause that doesn't resume ends all of it.
                    let mut last = self.when(body);
                    let mut found: (&Expr, Option<&HandleClause>) = (body, None);
                    for c in ops.iter().chain(ret.as_deref()).filter(|c| self.truth(&c.body).is_some()) {
                        if self.when(&c.body) > last {
                            (last, found) = (self.when(&c.body), (&c.body, Some(c)));
                        }
                    }
                    if let (_, Some(c)) = found {
                        // `return(v)`: what was handled gave that.
                        let handled = ret.as_deref().filter(|r| std::ptr::eq(*r, c)).map(|_| (&**body, scope.names.len()));
                        state.iter().for_each(|s| scope.add(&s.n, None));
                        c.names.iter().for_each(|n| scope.add(n, handled));
                    }
                    found.0
                }
                ExprKind::Local { i } => {
                    let value = scope.place(*i).and_then(|at| scope.values[at]);
                    let Some((value, around)) = value.filter(|(v, _)| self.truth(v).is_some()) else { break };
                    scope.names.truncate(around);
                    scope.values.truncate(around);
                    chosen = None;
                    value
                }
                ExprKind::Call { .. } => match (self.decided(e), logic(e)) {
                    (Some([one]), Some((name, _))) if name != "!" => one,
                    _ => break,
                },
                _ => break,
            };
        }
        (e, chosen)
    }

    /// The operands that made `&&`, `||` or `!` what it was.
    fn decided(&self, e: &'d Expr) -> Option<&'d [Expr]> {
        let (name, args) = logic(e)?;
        if name == "!" {
            return Some(args);
        }
        // `&&` ends at false, `||` at true.
        let ends = Some(name == "||");
        Some(match (self.truth(&args[0]) == ends, self.truth(&args[1]) == ends) {
            (true, _) => &args[..1],
            (_, true) => &args[1..],
            _ => args,
        })
    }

    /// Say which part of `e` was false, and what was in that.
    fn was_false(&mut self, e: &'d Expr, mut scope: Scope<'d>) {
        let (from, chosen) = self.from(e, &mut scope);
        self.said.push(match &from.k {
            ExprKind::Lit { .. } => "returned false".to_string(),
            _ => format!("`{}` is false", self.written(from, &scope)),
        });
        match chosen {
            // `false` in a branch says nothing. What led there does.
            Some((by, at)) if matches!(from.k, ExprKind::Lit { .. } | ExprKind::Local { .. }) => {
                self.say(by, by, &at);
                self.inside(by, &at);
            }
            _ => self.inside(from, &scope),
        }
    }

    /// Say what was in a part, as far as its value came from that.
    fn inside(&mut self, e: &'d Expr, scope: &Scope<'d>) {
        if let Some(args) = self.decided(e) {
            for a in args {
                let mut scope = scope.clone();
                let (from, _) = self.from(a, &mut scope);
                self.inside(from, &scope);
            }
            return;
        }
        if self.given(e, scope) {
            return;
        }
        if !sides(e).is_some_and(|[l, r]| self.differ(e, l, r, scope)) {
            inputs(e).into_iter().for_each(|x| self.say(x, e, scope));
        }
        for x in inputs(e) {
            inputs(x).into_iter().filter(|i| goes_in(x, i)).for_each(|i| self.say(i, e, scope));
        }
        for (i, at) in mentions(e) {
            self.say_local(i, at, scope);
        }
    }

    /// Say what was false of the functions and checks that a call is given right there. False if
    /// nothing was.
    fn given(&mut self, e: &'d Expr, scope: &Scope<'d>) -> bool {
        let ExprKind::Call { args, .. } = &e.k else { return false };
        let before = self.said.len();
        for a in args {
            match &a.k {
                // Of several that were false, nobody knows which the call went by.
                ExprKind::Lam { params, body } if !is_itself(a) && self.truth(body) == Some(false) && self.falses(body) == 1 => {
                    let mut scope = scope.clone();
                    params.iter().for_each(|p| scope.add(&p.n, None));
                    self.was_false(body, scope);
                }
                ExprKind::List { items } if checks(e, items) => {
                    let wrong: Vec<&Expr> = items.iter().filter(|x| self.truth(x) == Some(false)).collect();
                    wrong.into_iter().for_each(|x| self.was_false(x, scope.clone()));
                }
                _ => {}
            }
        }
        self.said.len() > before
    }

    /// Two long values, each from where they start to differ. False if they are not both long.
    fn differ(&mut self, e: &'d Expr, l: &'d Expr, r: &'d Expr, scope: &Scope<'d>) -> bool {
        let value = |x: &'d Expr| self.shown(if let ExprKind::Local { i } = &x.k { mention(e, *i)? } else { x });
        let (Some(a), Some(b)) = (value(l), value(r)) else { return false };
        let (a, b): (Vec<char>, Vec<char>) = (a.chars().collect(), b.chars().collect());
        let same = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
        if a.len().min(b.len()) <= LONG || same == a.len().max(b.len()) {
            return false;
        }
        let from = if same > 2 * BEFORE { same - BEFORE } else { 0 };
        for (side, value) in [(l, a), (r, b)] {
            let rest: String = value[from.min(value.len())..].iter().collect();
            let is = format!("{}{}", if from > 0 { "…" } else { "" }, cut(&rest, 2 * LONG));
            self.said.push(match &side.k {
                ExprKind::Lit { .. } => format!("the other side is {is}"),
                _ => format!("`{}` is {is}", self.written(side, scope)),
            });
        }
        true
    }

    /// Say what `x` was, which is somewhere in the part `e`.
    fn say(&mut self, x: &'d Expr, e: &'d Expr, scope: &Scope<'d>) {
        if let ExprKind::Local { i } = &x.k {
            self.say_local(*i, mention(e, *i).unwrap_or(x), scope);
        } else if let Some(is) = self.shown(x) {
            self.line(&self.written(x, scope), &is);
        }
    }

    /// Say what the local `i` of `scope` was, which the code has at `at`.
    fn say_local(&mut self, i: u32, at: &'d Expr, scope: &Scope<'d>) {
        // One without a name is no word of the code, as in `let { a, b } = made();`.
        let Some(name) = scope.place(i).map(|p| &scope.names[p]).filter(|n| !n.is_empty()) else { return };
        if let Some(is) = self.shown(at) {
            self.line(name, &is);
        }
    }

    /// Say it once, and not what the source says already, as for `350`.
    fn line(&mut self, source: &str, is: &str) {
        let line = format!("`{source}` is {}", cut(is, VALUE));
        if source != is && !self.said.contains(&line) {
            self.said.push(line);
        }
    }

    fn shown(&self, x: &Expr) -> Option<String> {
        self.notes.shown(self.part(x)?)
    }

    fn written(&self, e: &Expr, scope: &Scope) -> String {
        cut(&(self.source)(e, &scope.names), SOURCE)
    }
}

/// Code or a value on one line, and only the beginning if it is longer than `most`.
fn cut(s: &str, most: usize) -> String {
    let line = s.lines().map(str::trim).collect::<Vec<_>>().join(" ");
    match line.char_indices().nth(most) {
        Some((at, _)) => format!("{}…", line[..at].trim_end()),
        None => line,
    }
}
