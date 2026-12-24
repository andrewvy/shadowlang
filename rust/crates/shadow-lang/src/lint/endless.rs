//! `endless_recursion`: a definition that calls itself with the arguments it was given, on its own
//! or through others.
//!
//! Code without effects gives the same answer to the same arguments, so once such a call comes back
//! to where it was, it does so every time. One call on the way may depend on something, as in a
//! branch of an `if`: if it runs once, it runs each time. Where two do, the first may only run when
//! the second doesn't, so nothing is said of those.

use super::{Finding, binds, tick};
use crate::core::{by_hash, children, written_name};
use crate::print::Names;
use crate::typecheck::{TypeEnv, list};
use shadow_core::ast::{Expr, ExprKind, TermDef, Type};
use shadow_core::error::Help;
use shadow_core::hash::split_hash;
use shadow_core::short_hash;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

/// How many calls to follow from a definition before it is let go.
const MOST: usize = 2000;

/// A call of a function, or of a method of an impl.
struct Call<'e> {
    at: &'e Expr,
    /// The function or the impl.
    of: &'e Expr,
    /// None for an operator, or a function such as `Json.from`, that calls the one method there is.
    method: Option<&'e str>,
    /// Which parameter of the code around it each argument is.
    args: Vec<Option<usize>>,
    /// It runs whenever the code around it does.
    always: bool,
}

/// The code of a function, or of a method of an impl.
#[derive(Clone)]
struct Code {
    d: Arc<TermDef>,
    method: Option<String>,
}

impl Code {
    fn new(d: Arc<TermDef>, method: Option<&str>) -> Option<Code> {
        let method = match (&d.impl_, method, methods(&d)) {
            (None, ..) => None,
            (_, None, [(only, _)]) => Some(only.clone()),
            (_, method, _) => Some(method?.to_string()),
        };
        Some(Code { d, method })
    }

    /// Its parameters, by number, and its body.
    fn lambda(&self) -> Option<(usize, &Expr)> {
        let f = match &self.method {
            Some(m) => &methods(&self.d).iter().find(|(n, _)| n == m)?.1,
            None => &self.d.body,
        };
        let ExprKind::Lam { params, body } = &f.k else { return None };
        Some((params.len(), body))
    }

    /// Does it give an answer, and the same one each time? What returns `Never` says of itself
    /// that it gives none.
    fn answers(&self, env: &dyn TypeEnv) -> bool {
        let does = |sig: &Type| matches!(sig, Type::Fn { eff, ret, .. } if eff.is_empty() && **ret != Type::Never);
        let Some(m) = &self.method else { return does(&self.d.sig) };
        // An impl may do what its trait says, and no more.
        let of = self.d.impl_.as_ref().and_then(|im| env.type_def(&im.trait_));
        of.is_some_and(|of| of.record.iter().flatten().any(|(n, sig)| n == m && does(sig)))
    }

    fn calls(&self) -> Vec<Call<'_>> {
        let mut out = vec![];
        if let Some((params, body)) = self.lambda() {
            calls_in(body, params as u32, 0, !gives_up(body), &mut out);
        }
        out
    }
}

/// The methods of an impl.
fn methods(d: &TermDef) -> &[(String, Expr)] {
    if let ExprKind::Lam { body, .. } = &d.body.k
        && let ExprKind::Record { fields, .. } = &body.k
        && d.impl_.is_some()
    {
        return fields;
    }
    &[]
}

/// The calls in `e` of what may lead back to it. `inner` counts what is bound since the `params` of
/// the function around it. What is in a lambda or a handler's clause may never run, so it is left
/// out.
fn calls_in<'e>(e: &'e Expr, params: u32, inner: u32, always: bool, out: &mut Vec<Call<'e>>) {
    match &e.k {
        ExprKind::Call { f, args, .. } => {
            let (of, method) = match &f.k {
                ExprKind::Method { m, d: Some(d), .. } => (Some(&**d), Some(m.as_str())),
                ExprKind::Builtin { d: Some(ds), .. } => (ds.first(), None),
                _ => (Some(&**f), None),
            };
            if let Some(of) = of.filter(|of| matches!(of.k, ExprKind::BRef { .. } | ExprKind::Ref { .. })) {
                let given = |a: &Expr| match a.k {
                    ExprKind::Local { i } if i >= inner && i < inner + params => Some((inner + params - 1 - i) as usize),
                    _ => None,
                };
                out.push(Call { at: e, of, method, args: args.iter().map(given).collect(), always });
            }
            calls_in(f, params, inner, always, out);
            // The right side of `&&` and `||` depends on the left one.
            let lazy = matches!(&f.k, ExprKind::Builtin { name, .. } if name == "&&" || name == "||");
            args.iter().enumerate().for_each(|(i, a)| calls_in(a, params, inner, always && !(lazy && i > 0), out));
        }
        ExprKind::Let { value, body, .. } => {
            calls_in(value, params, inner, always, out);
            calls_in(body, params, inner + 1, always, out);
        }
        ExprKind::If { c, t, e } => {
            calls_in(c, params, inner, always, out);
            calls_in(t, params, inner, false, out);
            calls_in(e, params, inner, false, out);
        }
        ExprKind::Match { scrut, cases, .. } => {
            calls_in(scrut, params, inner, always, out);
            cases.iter().for_each(|c| calls_in(&c.body, params, inner + binds(&c.pat).len() as u32, always && cases.len() == 1, out));
        }
        ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, x)| calls_in(x, params, inner, always, out)),
        ExprKind::Ctor { args: xs, .. } | ExprKind::List { items: xs } => xs.iter().for_each(|x| calls_in(x, params, inner, always, out)),
        ExprKind::Field { e, .. } | ExprKind::Try { e } => calls_in(e, params, inner, always, out),
        ExprKind::Handle { body, .. } => calls_in(body, params, inner, false, out),
        _ => {}
    }
}

/// Can `e` end the function that it is in before all of it has run, with a `?`?
fn gives_up(e: &Expr) -> bool {
    match &e.k {
        ExprKind::Try { .. } => true,
        ExprKind::Lam { .. } => false,
        _ => children(e).into_iter().any(gives_up),
    }
}

/// What a reference is to, as the reference says it.
fn key(e: &Expr) -> &str {
    match &e.k {
        ExprKind::BRef { name, .. } => name,
        ExprKind::Ref { h, .. } => h,
        _ => "",
    }
}

/// Where calls have led to.
struct At {
    code: Code,
    /// What it is given: the parameter of the code that the calls started from, for each of its own.
    given: Vec<Option<usize>>,
    /// Whether one of the calls may not run.
    depends: bool,
    /// The first of the calls, by its place in the code that they started from.
    first: Option<usize>,
    /// What the calls went through, as they refer to it.
    through: Vec<(String, Code)>,
}

/// The call in `start`, by its place there, that leads back to `start` with the arguments it was
/// given, and what it goes through. `next` gives what a call is of, if it may lead back.
fn leads_back(start: &Code, of: &str, next: &dyn Fn(&Call) -> Option<Code>) -> Option<(usize, Vec<(String, Code)>)> {
    let (params, _) = start.lambda()?;
    let given = (0..params).map(Some).collect();
    let mut open = VecDeque::from([At { code: start.clone(), given, depends: false, first: None, through: vec![] }]);
    let mut seen = HashSet::new();
    while let Some(at) = open.pop_front() {
        for (i, call) in at.code.calls().iter().enumerate() {
            let given: Vec<Option<usize>> = call.args.iter().map(|a| at.given[(*a)?]).collect();
            // What isn't passed on can't come back.
            if (at.depends && !call.always) || !(0..params).all(|p| given.contains(&Some(p))) {
                continue;
            }
            let Some(code) = next(call).filter(|c| c.lambda().is_some_and(|(params, _)| params == given.len())) else { continue };
            let first = at.first.unwrap_or(i);
            if key(call.of) == of && code.method == start.method {
                if given.iter().enumerate().all(|(i, a)| *a == Some(i)) {
                    return Some((first, at.through));
                }
                continue;
            }
            let depends = at.depends || !call.always;
            if seen.len() < MOST && seen.insert((key(call.of).to_string(), code.method.clone(), given.clone(), depends)) {
                let through = at.through.iter().cloned().chain([(key(call.of).to_string(), code.clone())]).collect();
                open.push_back(At { code, given, depends, first: Some(first), through });
            }
        }
    }
    None
}

/// Whether `of`, a reference to the definition `name`, calls itself with the arguments it was given.
/// Also gives the definitions that it does so through, as references say them. Takes definitions as
/// the checker leaves them, where `==` or `Json.from` says whose impl it uses. `near` says whether a
/// reference may lead back.
pub fn lint_endless<E: TypeEnv + Names>(name: &str, of: &Expr, env: &E, near: &dyn Fn(&Expr) -> bool) -> Option<(Finding, Vec<String>)> {
    let code = |of: &Expr, method: Option<&str>| {
        let d = env.term_def(of)?;
        let d = if let ExprKind::Ref { h, .. } = &of.k { Arc::new(by_hash(h, &d)) } else { d };
        Code::new(d, method).filter(|c| c.answers(env))
    };
    let next = |call: &Call| if near(call.of) { code(call.of, call.method) } else { None };
    let d = env.term_def(of)?;
    let own: Vec<Option<&str>> = if d.impl_.is_some() { methods(&d).iter().map(|(m, _)| Some(&**m)).collect() } else { vec![None] };
    own.into_iter().find_map(|method| {
        let start = code(of, method)?;
        let (first, through) = leads_back(&start, key(of), &next)?;
        let finding = told(name, &start, &start.calls()[first], &through, env);
        Some((finding, through.into_iter().map(|(x, _)| x).collect()))
    })
}

fn told<E: TypeEnv + Names>(name: &str, start: &Code, call: &Call, through: &[(String, Code)], env: &E) -> Finding {
    let trait_ = start.d.impl_.as_ref().map(|im| &*im.trait_);
    let (who, it) = match &start.method {
        Some(m) => (format!("the {} of {}", tick(m), tick(name)), format!("this {}", tick(m))),
        None => (tick(name), tick(name)),
    };
    let called = |x: &str| tick(&env.term(x).unwrap_or_else(|| if split_hash(x).is_some() { short_hash(x) } else { env.written(x) }));
    let ways: Vec<String> = through.iter().map(|(x, _)| called(x)).collect();
    let on_the_way = if ways.is_empty() { String::new() } else { format!(" through {},", list(&ways)) };
    let message = format!("{who} calls itself{on_the_way} with the arguments it was given");
    let label = match (&*ways, trait_) {
        ([], None) => "the same call again, so it never ends".to_string(),
        ([], Some(trait_)) => {
            let by = match &call.at.k {
                ExprKind::Call { f, .. } if let ExprKind::Builtin { name, .. } = &f.k => written_name(name).to_string(),
                _ => format!("{}.{}", env.type_(trait_).unwrap_or_else(|| trait_.to_string()), start.method.as_deref().unwrap_or_default()),
            };
            format!("{} calls {it} again, so it never ends", tick(&by))
        }
        ([one], _) => format!("{one} calls {it} again, so it never ends"),
        _ => format!("this leads back to {it}, so it never ends"),
    };
    let by_an_impl = trait_.is_some() || through.iter().any(|(_, c)| c.method.is_some());
    let help = match (trait_, call.args.len()) {
        _ if !by_an_impl => "change an argument on the way to a case that ends",
        _ if !ways.is_empty() => "go by what is inside in one of them, such as a field",
        (Some("Decode"), _) => "read the parts it is made of from the JSON",
        (_, 2) => "compare what is inside, such as a field",
        _ => "go by what is inside, such as a field",
    };
    Finding::new("endless_recursion", message, call.at.span.as_ref().map(|s| s.span()), label).help(Help::msg(help)).at_node(call.at, false)
}
