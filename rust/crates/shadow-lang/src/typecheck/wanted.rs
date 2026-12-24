//! What is wanted where a part of a function stands. The checker goes from the inside out, so when
//! two branches differ it hasn't come to what says which of them is as it should be: this looks for
//! that, for the message.

use super::{CErr, Checker, Expectation, key, named_of, result_expr, returned, said, tick};
use shadow_core::ast::{Expr, ExprKind, Type};

/// A type, and where a value of it is wanted.
type Wanted = (Type, Expectation);

/// The value of a `let` with a type. An impl's method says what it gives through one that nobody
/// wrote.
pub(super) fn of_a_let(whole: &Expr, name: &str, value: &Expr) -> Expectation {
    let unwritten = whole.span.is_none() && value.span.is_some();
    Expectation::new(Some(value), if unwritten { "the return value".into() } else { format!("the value of {}", tick(name)) })
}

impl Checker<'_> {
    /// The error for the branch at `first` of `whole`, which gives a `had`, where it is that one
    /// that isn't what is wanted there, and not the later one, which gives a `has`.
    pub(super) fn other_branch(&mut self, whole: &Expr, first: &Expr, had: &Type, has: &Type) -> Option<CErr> {
        let (wanted, mut x) = self.wanted(whole)?;
        if !self.goes_with(&wanted, has) || self.goes_with(&wanted, had) {
            return None;
        }
        x.node = result_expr(first).span.clone();
        self.expect(had, &wanted, x).err()
    }

    /// The same of a list, whose first item is a `had` and a later one a `has`.
    pub(super) fn first_item(&mut self, list: &Expr, had: &Type, has: &Type) -> Option<CErr> {
        let of = |a: &Type| Type::List { a: Box::new(a.clone()) };
        self.other_branch(list, list, &of(had), &of(has))
    }

    /// What is wanted at `e`, as far as that is clear from what it is in. Only for code that is
    /// refused: types that aren't known yet become what is asked for around them.
    fn wanted(&mut self, e: &Expr) -> Option<Wanted> {
        let way = self.way(&|x| std::ptr::eq(x, e));
        let (declared, at) = self.declared.clone()?;
        let mut wanted = Some((declared, returned(e, at)));
        // The first of them is the function itself.
        for step in way.windows(2).skip(1) {
            wanted = self.wanted_in(step[0], step[1], wanted);
        }
        wanted.filter(|_| way.len() > 1)
    }

    /// What is wanted at `x`, which stands right in `whole`, where this is `wanted` of `whole`.
    fn wanted_in(&mut self, whole: &Expr, x: &Expr, wanted: Option<Wanted>) -> Option<Wanted> {
        let is = |e: &Expr| std::ptr::eq(e, x);
        match &whole.k {
            ExprKind::Let { n, t, value, .. } if is(value) => Some((t.clone()?, of_a_let(whole, n, value))),
            ExprKind::If { c: other, .. } | ExprKind::Match { scrut: other, .. } if is(other) => None,
            ExprKind::Let { .. } | ExprKind::If { .. } | ExprKind::Match { .. } => wanted,
            ExprKind::Lam { .. } => {
                let (t, why) = wanted?;
                let Type::Fn { ret, .. } = self.resolve(&t) else { return None };
                Some((*ret, Expectation { what: "the lambda's result".into(), ..why }))
            }
            ExprKind::List { items } => {
                let (t, why) = wanted?;
                let Type::List { a } = self.resolve(&t) else { return None };
                Some((*a, Expectation { what: format!("list item {}", items.iter().position(is)? + 1), ..why }))
            }
            ExprKind::Call { f, args, .. } => {
                let i = args.iter().position(is)?;
                let Type::Fn { params, ret, .. } = self.resolve(self.types.get(&key(f))?) else { return None };
                self.settle(&ret, wanted.as_ref());
                for (arg, param) in args.iter().zip(&params) {
                    if let Some(t) = self.types.get(&key(arg)).cloned() {
                        let _ = self.unify(&t, param, 1);
                    }
                }
                Some((params.get(i)?.clone(), Expectation::new(None, format!("argument {} of {}", i + 1, said(&self.callee_name(f))))))
            }
            ExprKind::Record { type_, fields, .. } => {
                let (name, _) = fields.iter().find(|(_, e)| is(e))?;
                let (td, targs) = self.inst_type(type_).ok()?;
                self.settle(&named_of(type_, targs.clone()), wanted.as_ref());
                let (_, t) = td.record.iter().flatten().find(|(n, _)| n == name)?;
                let what = format!("field {}", tick(&format!("{}.{name}", self.env.type_name(type_))));
                Some((self.field_type(t, type_, &targs), Expectation::new(None, what)))
            }
            ExprKind::Ctor { type_, ctor, args, .. } if type_ == "Option" => {
                let (t, why) = wanted.filter(|_| args.len() == 1)?;
                let Type::Option { a } = self.resolve(&t) else { return None };
                Some((*a, Expectation { what: format!("field 1 of {}", tick(ctor)), ..why }))
            }
            ExprKind::Ctor { type_, ctor, args, .. } => {
                let i = args.iter().position(is)?;
                let (td, targs) = self.inst_type(type_).ok()?;
                self.settle(&named_of(type_, targs.clone()), wanted.as_ref());
                let (_, holds) = td.variants.iter().flatten().find(|(n, _)| n == ctor)?;
                let what = format!("field {} of {}", i + 1, tick(ctor));
                Some((self.field_type(holds.get(i)?, type_, &targs), Expectation::new(None, what)))
            }
            _ => None,
        }
    }

    /// Let the open types in `t` be what they have to be to go with what is `wanted`.
    fn settle(&mut self, t: &Type, wanted: Option<&Wanted>) {
        if let Some((wanted, _)) = wanted {
            let _ = self.unify(t, wanted, 1);
        }
    }
}
