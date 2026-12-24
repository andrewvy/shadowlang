//! What the arms of a `match` leave out, and which of them take nothing.
//!
//! The arms are a table with a row for each and at first one column, the value matched on. The
//! first column in which a row asks for a constructor is taken apart: each constructor of its type
//! has a table of its own, with columns for its fields and with the rows that take it. A table
//! without rows holds values that no arm takes.

use crate::core::walk_expr;
use serde_json::Value;
use shadow_core::ast::{Expr, ExprKind, Pat, Type};
use shadow_core::nested;
use std::collections::HashMap;
use std::rc::Rc;

/// What a value of a type can be: its constructors in the order they are declared, with the types
/// of their fields. None for a number, a text, and what no pattern looks inside of.
pub type Shape = Option<Rc<Vec<(String, Vec<Type>)>>>;

/// The patterns named for one constructor before a single one that takes all of it is.
const EACH: usize = 4;

/// Cells to look at in all. There can be a table for every way to choose from many columns, so a
/// match that needs more is refused, however fast the machine. This can grow and never shrink.
const CELLS: usize = 1_000_000;

/// Columns taken apart inside each other, for the same reason.
const DEPTH: usize = 1000;

/// There were more cases to look at than there may be.
#[derive(Debug)]
pub struct TooMany;

type Row<'p> = Vec<&'p Pat>;

/// The patterns that would complete a match with these arms: none if it takes every value of `ty`.
pub fn left_out(arms: &[&Pat], ty: &Type, shape: &dyn Fn(&Type) -> Shape) -> Result<Vec<Pat>, TooMany> {
    if arms.iter().any(|p| takes_all(p)) {
        return Ok(vec![]);
    }
    let Some(ctors) = shape(ty) else { return Ok(vec![Pat::Wild]) };
    let rows: Vec<Row> = arms.iter().map(|p| vec![*p]).collect();
    on_tables(arms, shape, |t| {
        let mut out = vec![];
        for ctor in ctors.iter() {
            let some = t.made(&rows, &[&Pat::Wild], &[ty], 0, ctor, EACH + 1)?;
            if some.len() > EACH {
                out.push(built(&ctor.0, vec![Pat::Wild; ctor.1.len()]));
            } else {
                out.extend(some.into_iter().flatten());
            }
        }
        Ok(out)
    })
}

/// The arms, by their places, that take nothing which those before them leave.
pub fn never_reached(arms: &[&Pat], ty: &Type, shape: &dyn Fn(&Type) -> Shape) -> Vec<usize> {
    let rows: Vec<Row> = arms.iter().map(|p| vec![*p]).collect();
    let mut out = vec![];
    // Those found before there are too many cases are right.
    let _ = on_tables(arms, shape, |t| {
        for i in 1..rows.len() {
            if t.left(&rows[..i], &rows[i], &[ty], 1)?.is_empty() {
                out.push(i);
            }
        }
        Ok(())
    });
    out
}

/// The matches in `body`, each by where it is in memory, in an order that is the same for the same
/// code.
pub fn matches_in(body: &Expr) -> Vec<*const Expr> {
    let mut out = vec![];
    walk_expr(body, &mut |e| {
        if matches!(e.k, ExprKind::Match { .. }) {
            out.push(e as *const Expr);
        }
    });
    out
}

/// A name in a pattern that is a constructor of what it stands for, but for its capital letters:
/// `red`, where a color can be `Red`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Misnamed {
    /// The match, by its place in [`matches_in`], and the arm.
    pub at: usize,
    pub arm: usize,
    /// The place of the name among those of the pattern.
    pub nth: usize,
    /// The pattern that takes the constructor, as code writes it.
    pub meant: String,
}

/// The names of `p`, by their places, that are a constructor of what they stand for but for its
/// capital letters, each with the pattern that takes this constructor.
pub fn misnamed(p: &Pat, ty: &Type, shape: &dyn Fn(&Type) -> Shape) -> Vec<(usize, String)> {
    fn walk(p: &Pat, ty: &Type, shape: &dyn Fn(&Type) -> Shape, nth: &mut usize, out: &mut Vec<(usize, String)>) {
        match p {
            Pat::Wild | Pat::Lit { .. } => {}
            Pat::Bind { n } => {
                let same = |ctor: &str| ctor != n && ctor.eq_ignore_ascii_case(&n.replace('_', ""));
                // Of a type with one constructor every value is that one.
                let ctors = shape(ty).filter(|ctors| ctors.len() > 1);
                if let Some((ctor, fields)) = ctors.as_ref().and_then(|ctors| ctors.iter().find(|(c, _)| same(c))) {
                    out.push((*nth, shown(&built(ctor, vec![Pat::Wild; fields.len()]))));
                }
                *nth += 1;
            }
            Pat::Ctor { ctor, args, .. } => {
                let ctors = shape(ty);
                let fields = ctors.as_ref().and_then(|ctors| ctors.iter().find(|(c, _)| c == ctor)).map_or(&[][..], |(_, fields)| fields);
                args.iter().zip(fields).for_each(|(p, ty)| walk(p, ty, shape, nth, out));
            }
        }
    }
    let mut out = vec![];
    walk(p, ty, shape, &mut 0, &mut out);
    out
}

/// Whether a pattern takes any value there is.
pub fn takes_all(p: &Pat) -> bool {
    matches!(p, Pat::Wild | Pat::Bind { .. })
}

/// A pattern that [left_out] gives, as code writes it.
pub fn shown(p: &Pat) -> String {
    match p {
        Pat::Lit { v, .. } => v.to_string(),
        Pat::Ctor { ctor, args, .. } if args.is_empty() => ctor.clone(),
        Pat::Ctor { ctor, args, .. } => format!("{ctor}({})", args.iter().map(shown).collect::<Vec<_>>().join(", ")),
        Pat::Wild | Pat::Bind { .. } => "_".into(),
    }
}

/// How many constructors and literals a pattern asks for.
fn asks(p: &Pat) -> usize {
    match p {
        Pat::Wild | Pat::Bind { .. } => 0,
        Pat::Lit { .. } => 1,
        Pat::Ctor { args, .. } => 1 + args.iter().map(asks).sum::<usize>(),
    }
}

/// The pattern of a constructor, or of a `true` or `false`, which are the constructors of a Bool.
fn built(ctor: &str, args: Vec<Pat>) -> Pat {
    match ctor {
        "true" | "false" => Pat::Lit { v: Value::Bool(ctor == "true"), span: None },
        _ => Pat::Ctor { ctor: ctor.into(), args, span: None, of: vec![] },
    }
}

/// Run `f`, which looks at tables of these arms, on a stack that is deep enough.
fn on_tables<R>(arms: &[&Pat], shape: &dyn Fn(&Type) -> Shape, f: impl FnOnce(&mut Tables) -> Result<R, TooMany>) -> Result<R, TooMany> {
    let columns: usize = arms.iter().map(|p| asks(p)).sum();
    nested::on_stack(columns.min(DEPTH), || f(&mut Tables { shape, shapes: HashMap::new(), cells: CELLS, depth: 0 }))
}

struct Tables<'a> {
    shape: &'a dyn Fn(&Type) -> Shape,
    /// The shapes asked for so far, by where the type is. What is in here keeps those inside it
    /// where they are.
    shapes: HashMap<*const Type, Shape>,
    cells: usize,
    depth: usize,
}

impl Tables<'_> {
    /// Values that `among` takes and no row does, as a pattern for each column: at most `most` of
    /// them, and if there are fewer, all of them.
    fn left(&mut self, rows: &[Row], among: &[&Pat], types: &[&Type], most: usize) -> Result<Vec<Vec<Pat>>, TooMany> {
        self.cells = self.cells.checked_sub(1 + rows.len() * types.len()).ok_or(TooMany)?;
        if rows.is_empty() {
            return Ok(vec![among.iter().map(|p| (*p).clone()).collect()]);
        }
        if rows.iter().any(|r| r.iter().all(|p| takes_all(p))) {
            return Ok(vec![]);
        }
        let at = (0..types.len()).find(|&i| rows.iter().any(|r| !takes_all(r[i]))).expect("every row asks for something");
        let mut out = vec![];
        let shape = self.shapes.entry(types[at]).or_insert_with(|| (self.shape)(types[at])).clone();
        if let Some(ctors) = shape {
            for ctor in ctors.iter() {
                out.extend(self.made(rows, among, types, at, ctor, most - out.len())?);
                if out.len() == most {
                    break;
                }
            }
        } else {
            // The rows never name every number or text, so there is always one that is left to
            // those that name none.
            let named = match among[at] {
                Pat::Lit { v, .. } => Some(v),
                _ => None,
            };
            let takes = |p: &Pat| takes_all(p) || matches!(p, Pat::Lit { v, .. } if Some(v) == named);
            let rest: Vec<Row> = rows.iter().filter(|r| takes(r[at])).map(|r| spliced(r, at, vec![])).collect();
            for mut row in self.inside(&rest, &spliced(among, at, vec![]), &spliced(types, at, vec![]), most)? {
                row.insert(at, among[at].clone());
                out.push(row);
            }
        }
        Ok(out)
    }

    /// The same where the value of column `at` is made with this constructor.
    fn made(&mut self, rows: &[Row], among: &[&Pat], types: &[&Type], at: usize, ctor: &(String, Vec<Type>), most: usize) -> Result<Vec<Vec<Pat>>, TooMany> {
        let (ctor, fields) = (&ctor.0, &ctor.1);
        let Some(among) = opened(among, at, ctor, fields.len()) else { return Ok(vec![]) };
        let rows: Vec<Row> = rows.iter().filter_map(|r| opened(r, at, ctor, fields.len())).collect();
        let mut out = self.inside(&rows, &among, &spliced(types, at, fields.iter().collect()), most)?;
        for row in &mut out {
            let args = row.drain(at..at + fields.len()).collect();
            row.insert(at, built(ctor, args));
        }
        Ok(out)
    }

    fn inside(&mut self, rows: &[Row], among: &[&Pat], types: &[&Type], most: usize) -> Result<Vec<Vec<Pat>>, TooMany> {
        if self.depth == DEPTH {
            return Err(TooMany);
        }
        self.depth += 1;
        let out = self.left(rows, among, types, most);
        self.depth -= 1;
        out
    }
}

/// A row with the fields of this constructor in place of column `at`, if it takes a value that is
/// made with it.
fn opened<'p>(row: &[&'p Pat], at: usize, ctor: &str, fields: usize) -> Option<Row<'p>> {
    let args = match row[at] {
        Pat::Wild | Pat::Bind { .. } => vec![&Pat::Wild; fields],
        Pat::Ctor { ctor: c, args, .. } if c == ctor => args.iter().collect(),
        Pat::Lit { v: Value::Bool(b), .. } if b.to_string() == ctor => vec![],
        _ => return None,
    };
    Some(spliced(row, at, args))
}

/// `xs` with `new` in place of the one at `at`.
fn spliced<T: Copy>(xs: &[T], at: usize, new: Vec<T>) -> Vec<T> {
    xs[..at].iter().copied().chain(new).chain(xs[at + 1..].iter().copied()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    /// Types by name, each with its constructors. `Int` has none.
    fn types() -> HashMap<&'static str, Vec<(&'static str, Vec<&'static str>)>> {
        HashMap::from([
            ("Bool", vec![("true", vec![]), ("false", vec![])]),
            ("Light", vec![("Red", vec![]), ("Amber", vec![]), ("Green", vec![])]),
            ("Maybe", vec![("Some", vec!["Bool"]), ("None", vec![])]),
            ("Two", vec![("Two", vec!["Light", "Maybe"])]),
            ("Mix", vec![("Num", vec!["Int", "Bool"]), ("Pair", vec!["Two", "Maybe"]), ("Nil", vec![])]),
        ])
    }

    fn named(n: &str) -> Type {
        Type::Named { h: n.into(), args: None }
    }

    fn shape(t: &Type) -> Shape {
        let Type::Named { h, .. } = t else { return None };
        let ctors = types().get(h.as_str())?.clone();
        Some(Rc::new(ctors.into_iter().map(|(n, fields)| (n.into(), fields.into_iter().map(named).collect())).collect()))
    }

    /// Every value of a type as a pattern, with the numbers 0, 1 and 2 for an `Int`: patterns name
    /// the first two of them.
    fn values(t: &str) -> Vec<Pat> {
        let Some(ctors) = types().get(t).cloned() else { return (0..3).map(number).collect() };
        let mut out = vec![];
        for (ctor, fields) in ctors {
            let mut rows = vec![vec![]];
            for f in fields {
                let vs = values(f);
                rows = rows.into_iter().flat_map(|r: Vec<Pat>| vs.iter().map(move |v| [&r[..], std::slice::from_ref(v)].concat())).collect();
            }
            out.extend(rows.into_iter().map(|args| built(ctor, args)));
        }
        out
    }

    fn number(n: i64) -> Pat {
        Pat::Lit { v: n.into(), span: None }
    }

    fn takes(p: &Pat, v: &Pat) -> bool {
        match (p, v) {
            (Pat::Wild | Pat::Bind { .. }, _) => true,
            (Pat::Lit { v: a, .. }, Pat::Lit { v: b, .. }) => a == b,
            (Pat::Ctor { ctor: a, args: xs, .. }, Pat::Ctor { ctor: b, args: ys, .. }) => a == b && xs.iter().zip(ys).all(|(x, y)| takes(x, y)),
            _ => false,
        }
    }

    /// Numbers that look random and are the same in every run.
    struct Dice(u64);

    impl Dice {
        fn roll(&mut self, sides: u64) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (self.0 >> 33) % sides
        }
        fn pattern(&mut self, t: &str) -> Pat {
            if self.roll(4) == 0 {
                return if self.roll(2) == 0 { Pat::Wild } else { Pat::Bind { n: "x".into() } };
            }
            let Some(ctors) = types().get(t).cloned() else { return number(self.roll(2) as i64) };
            let (ctor, fields) = &ctors[self.roll(ctors.len() as u64) as usize];
            built(ctor, fields.iter().map(|f| self.pattern(f)).collect())
        }
    }

    #[test]
    fn what_is_left_out_is_every_value_that_no_arm_takes() {
        let mut dice = Dice(7);
        let (mut complete, mut dead) = (0, 0);
        for n in 0..6000 {
            let t = ["Bool", "Light", "Maybe", "Two", "Mix"][n % 5];
            let arms: Vec<Pat> = (0..1 + dice.roll(9)).map(|_| dice.pattern(t)).collect();
            let arms: Vec<&Pat> = arms.iter().collect();
            let says = || arms.iter().map(|p| shown(p)).collect::<Vec<_>>().join(" | ");
            let values = values(t);
            let open = |v: &&Pat| !arms.iter().any(|p| takes(p, v));
            let left = left_out(&arms, &named(t), &shape).unwrap();
            for v in &values {
                assert!(!open(&v) || left.iter().any(|p| takes(p, v)), "{} is left out of {}", shown(v), says());
            }
            for p in &left {
                assert!(values.iter().filter(open).any(|v| takes(p, v)), "{} is not left out of {}", shown(p), says());
            }
            complete += left.is_empty() as usize;

            let gone = never_reached(&arms, &named(t), &shape);
            for (i, p) in arms.iter().enumerate() {
                let new = values.iter().any(|v| takes(p, v) && !arms[..i].iter().any(|q| takes(q, v)));
                assert_eq!(gone.contains(&i), !new, "arm {i} of {}", says());
            }
            dead += gone.len();
        }
        assert!(complete > 500 && dead > 500, "{complete} complete, {dead} never reached");
    }

    #[test]
    fn a_name_like_a_constructor_is_found_by_its_place() {
        let name = |n: &str| Pat::Bind { n: n.into() };
        let found = |p: Pat, t: &str| misnamed(&p, &named(t), &shape);
        assert_eq!(found(name("red"), "Light"), [(0, "Red".to_string())]);
        assert_eq!(found(name("PAIR"), "Mix"), [(0, "Pair(_, _)".to_string())]);
        // The third name of the pattern, after one that is like no constructor of its type.
        let two = built("Two", vec![name("green"), built("Some", vec![name("none")])]);
        assert_eq!(found(built("Pair", vec![two, name("nONE")]), "Mix"), [(0, "Green".to_string()), (2, "None".to_string())]);
        // Its type has one constructor, or none, or it is this very name.
        assert_eq!(found(name("two"), "Two"), []);
        assert_eq!(found(name("red"), "Int"), []);
        assert_eq!(found(name("Red"), "Light"), []);
    }

    #[test]
    fn a_match_with_too_many_cases_is_given_up() {
        // An arm for every two birds that share a nest. With more birds than nests that is
        // complete, which takes a look at every way to place them.
        let birds = |nests: usize, and_all: bool| {
            let nest = |n: usize| built(&format!("N{n}"), vec![]);
            let mut arms = vec![];
            for (a, b) in (0..=nests).flat_map(|b| (0..b).map(move |a| (a, b))) {
                for n in 0..nests {
                    let mut args = vec![Pat::Wild; nests + 1];
                    (args[a], args[b]) = (nest(n), nest(n));
                    arms.push(built("Birds", args));
                }
            }
            if and_all {
                arms.push(built("Birds", vec![Pat::Wild; nests + 1]));
            }
            let shape = move |t: &Type| match t {
                Type::Named { h, .. } if h == "Birds" => Some(Rc::new(vec![("Birds".into(), vec![named("Nest"); nests + 1])])),
                _ => Some(Rc::new((0..nests).map(|n| (format!("N{n}"), vec![])).collect())),
            };
            left_out(&arms.iter().collect::<Vec<_>>(), &named("Birds"), &shape).map(|left| left.len())
        };
        assert_eq!(birds(4, false).unwrap(), 0);
        assert!(birds(12, false).is_err());
        // An arm that takes all of it ends that at once.
        assert_eq!(birds(12, true).unwrap(), 0);
    }

    #[test]
    fn many_arms_are_looked_at_in_time() {
        let ctors: Rc<Vec<(String, Vec<Type>)>> = Rc::new((0..2000).map(|i| (format!("C{i}"), vec![named("Bool")])).collect());
        let all = ctors.clone();
        let shape = move |t: &Type| if *t == named("Many") { Some(all.clone()) } else { shape(t) };
        let arms: Vec<Pat> = ctors.iter().skip(1).map(|(n, _)| built(n, vec![Pat::Wild])).collect();
        let left = left_out(&arms.iter().collect::<Vec<_>>(), &named("Many"), &shape).unwrap();
        assert_eq!(left.iter().map(shown).collect::<Vec<_>>(), ["C0(_)"]);
    }
}
