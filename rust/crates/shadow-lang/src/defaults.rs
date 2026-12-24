//! `#[default(0)] priority: Int`: what a field is in a row from before it was there, and in a
//! request that leaves it out.
//!
//! A default is plain data, written as code writes it: a number, a text, a list, a record, a
//! constructor. Its type keeps it as the JSON that the runtime has for the value
//! (`shadow_runtime::value::to_json`), and that says no type by its hash. So nothing has to follow
//! when a type in it moves on: the default is a value of the new one too, or it is none
//! ([`fits`]), and then the type that has the field stays where it is.

use crate::column::{StdType, std_type};
use crate::core::{FieldTypes, builtin_typedef, same_type, typedef_name};
use crate::fits::TypeDefs;
use crate::print::{Names, print_type};
use crate::stdtext::{Day, Dec, instant_ms, instant_text};
use crate::surface::{SExpr, SExprKind};
use serde_json::{Map, Value as J, json};
use shadow_core::ast::{Expr, ExprKind, Type, plain_name};

/// The most levels that a default nests.
const DEEPEST: usize = 64;
/// The most bytes of JSON it is, since every row that gets it has a copy.
const LONGEST: usize = 16 * 1024;

/// The first part of a default, as written, that is code to run. None if it is plain data.
pub fn code_in(x: &SExpr) -> Option<&SExpr> {
    let is_ctor = |x: &SExpr| matches!(&x.kind, SExprKind::Path { parts } if parts.last().is_some_and(|p| p.starts_with(char::is_uppercase)));
    match &x.kind {
        SExprKind::Int { .. } | SExprKind::Text { .. } | SExprKind::Bool { .. } | SExprKind::Unit => None,
        SExprKind::Unop { op, e } if op == "-" && matches!(e.kind, SExprKind::Int { .. }) => None,
        SExprKind::List { items } => items.iter().find_map(code_in),
        SExprKind::Record { fields, base: None, .. } => fields.iter().find_map(|(_, x)| code_in(x)),
        SExprKind::Call { f, args, using: None, pipe: false } if is_ctor(f) => args.iter().find_map(code_in),
        _ => (!is_ctor(x)).then_some(x),
    }
}

/// How the values of a type look, where they are plain data.
enum Shape {
    Int,
    Text,
    Bool,
    Unit,
    List(Type),
    /// The text or the number that JSON has for a type of std.
    Std(StdType),
    /// A record of the type with this key.
    Record(String, Vec<(String, Type)>),
    /// One of its constructors.
    Variants(String, Vec<(String, Vec<Type>)>),
}

/// Why a type has no values that are plain data.
enum NoData {
    /// Such as a function, or JSON.
    Never,
    /// Only its own code makes them.
    Opaque,
    /// It isn't loaded, so nobody can say.
    Unknown,
}

fn shape(t: &Type, defs: TypeDefs) -> Result<Shape, NoData> {
    let (h, args) = match t {
        Type::Int => return Ok(Shape::Int),
        Type::Text => return Ok(Shape::Text),
        Type::Bool => return Ok(Shape::Bool),
        Type::Unit => return Ok(Shape::Unit),
        Type::List { a } => return Ok(Shape::List((**a).clone())),
        Type::Option { a } => return Ok(Shape::Variants("Option".into(), vec![("None".into(), vec![]), ("Some".into(), vec![(**a).clone()])])),
        Type::Named { h, args } => (h, args.as_deref().unwrap_or_default()),
        _ => return Err(NoData::Never),
    };
    match std_type(h) {
        Some(StdType::Digest | StdType::PublicKey) => return Err(NoData::Opaque),
        Some(s) => return Ok(Shape::Std(s)),
        None => {}
    }
    let own = builtin_typedef(h);
    let td = own.cloned().or_else(|| defs(h)).ok_or(NoData::Unknown)?;
    if td.opaque.is_some() {
        return Err(if own.is_some() { NoData::Never } else { NoData::Opaque });
    }
    match FieldTypes::of(&td, h, args) {
        FieldTypes { record: Some(fields), .. } if !td.trait_ && !td.effect => Ok(Shape::Record(h.clone(), fields)),
        FieldTypes { variants: Some(vs), .. } => Ok(Shape::Variants(h.clone(), vs)),
        _ => Err(NoData::Never),
    }
}

/// What is wrong with a default.
#[derive(Debug)]
pub struct Wrong<'a> {
    /// The part of it that is.
    pub at: &'a Expr,
    /// What to say there.
    pub why: String,
    /// No value of its type can be a default.
    pub never: bool,
}

/// The value of a default, as its type keeps it. `x` is resolved, and has no code in it
/// ([`code_in`]). `params` are the type's parameters, by name.
pub fn read<'a>(x: &'a Expr, t: &Type, params: &[String], defs: TypeDefs) -> Result<J, Wrong<'a>> {
    let j = Made { params, defs }.value(x, t, 0)?;
    if j.to_string().len() > LONGEST {
        return Err(Wrong { at: x, why: format!("this is longer than {} KB", LONGEST / 1024), never: false });
    }
    Ok(j)
}

/// Types by the names that they were made with, for messages.
pub(crate) struct Made<'d> {
    /// The type parameters where the types are written.
    pub params: &'d [String],
    pub defs: TypeDefs<'d>,
}

impl Names for Made<'_> {
    fn term(&self, _: &str) -> Option<String> {
        None
    }
    fn type_(&self, h: &str) -> Option<String> {
        typedef_name(h).map(str::to_string).or_else(|| Some(plain_name(&(self.defs)(h)?.name).to_string()))
    }
}

impl Made<'_> {
    fn value<'a>(&self, x: &'a Expr, t: &Type, depth: usize) -> Result<J, Wrong<'a>> {
        let of = || format!("`{}`", print_type(t, self, None, self.params));
        let wrong = |at: &'a Expr, why: String| Err(Wrong { at, why, never: false });
        let other = || wrong(x, format!("expected {}, found {}", of(), self.found(x)));
        if depth > DEEPEST {
            return wrong(x, format!("a default nests at most {DEEPEST} levels"));
        }
        let shape = shape(t, self.defs).map_err(|e| {
            let why = if matches!(e, NoData::Opaque) { format!("only the code of {} makes one", of()) } else { format!("no {} is plain data", of()) };
            Wrong { at: x, why, never: true }
        })?;
        match (shape, &x.k) {
            (Shape::Int, _) => int(x).map_or_else(other, |n| Ok(json!(n))),
            (Shape::Text, ExprKind::Lit { v: v @ J::String(_), .. })
            | (Shape::Bool, ExprKind::Lit { v: v @ J::Bool(_), .. })
            | (Shape::Unit, ExprKind::Lit { v: v @ J::Null, .. }) => Ok(v.clone()),
            (Shape::Std(s), _) => std_read(s, x).map_or_else(|| wrong(x, format!("expected {} as JSON has it, {}", of(), such_as(s))), Ok),
            (Shape::List(a), ExprKind::List { items }) => items.iter().map(|x| self.value(x, &a, depth + 1)).collect(),
            (Shape::Record(h, ts), ExprKind::Record { type_, fields, .. }) if same_type(type_, &h) => {
                let mut out = Map::new();
                for (f, x) in fields {
                    let Some((_, t)) = ts.iter().find(|(n, _)| n == f) else { return wrong(x, format!("{} has no field `{f}`", of())) };
                    if out.insert(f.clone(), self.value(x, t, depth + 1)?).is_some() {
                        return wrong(x, format!("a second `{f}`"));
                    }
                }
                match ts.iter().map(|(f, _)| out.remove_entry(f).ok_or(f)).collect::<Result<Map<_, _>, _>>() {
                    Ok(fields) => Ok(json!({ "$": "rec", "f": fields })),
                    Err(f) => wrong(x, format!("the field `{f}` is missing")),
                }
            }
            (Shape::Variants(h, vs), ExprKind::Ctor { type_, ctor, args, .. }) if same_type(type_, &h) => {
                let Some((_, ts)) = vs.iter().find(|(c, _)| c == ctor) else { return other() };
                if ts.len() != args.len() {
                    return wrong(x, format!("`{ctor}` takes {} value{}, found {}", ts.len(), if ts.len() == 1 { "" } else { "s" }, args.len()));
                }
                let args = args.iter().zip(ts).map(|(x, t)| self.value(x, t, depth + 1)).collect::<Result<J, _>>()?;
                Ok(json!({ "$": "ctor", "c": ctor, "a": args }))
            }
            _ => other(),
        }
    }

    fn found(&self, x: &Expr) -> String {
        match &x.k {
            ExprKind::Lit { v: J::String(_), .. } => "`Text`".into(),
            ExprKind::Lit { v: J::Bool(_), .. } => "`Bool`".into(),
            ExprKind::Lit { v: J::Null, .. } => "`Unit`".into(),
            ExprKind::List { .. } => "a list".into(),
            ExprKind::Record { type_, .. } | ExprKind::Ctor { type_, .. } => format!("`{}`", self.type_(type_).unwrap_or_else(|| type_.clone())),
            _ => "`Int`".into(),
        }
    }
}

/// The number that is written here, with a `-` or without.
fn int(x: &Expr) -> Option<i64> {
    match &x.k {
        ExprKind::Lit { v: J::Number(n), .. } => n.as_i64(),
        ExprKind::Call { f, args, .. } if matches!(&f.k, ExprKind::Builtin { name, .. } if name == "neg") => int(args.first()?)?.checked_neg(),
        _ => None,
    }
}

fn such_as(s: StdType) -> &'static str {
    match s {
        StdType::Date => "such as `\"2026-12-20\"`",
        StdType::Instant => "such as `\"2026-12-20T09:00:00Z\"`",
        StdType::Duration => "in milliseconds, such as `60000`",
        _ => "such as `\"9.99\"`",
    }
}

/// A value of this type as a default is written, `..` if there is no plain one. None if no value
/// of it can be a default.
pub fn example(t: &Type, defs: TypeDefs) -> Option<String> {
    let plain = match shape(t, defs).ok()? {
        Shape::Int | Shape::Std(StdType::Duration) => "0",
        Shape::Text => "\"\"",
        Shape::Bool => "false",
        Shape::Unit => "()",
        Shape::List(_) => "[]",
        Shape::Std(StdType::Dec) => "\"0.00\"",
        Shape::Std(StdType::Date) => "\"2026-01-01\"",
        Shape::Std(_) => "\"2026-01-01T00:00:00Z\"",
        Shape::Variants(_, vs) => return Some(vs.into_iter().find(|(_, ts)| ts.is_empty()).map_or("..".into(), |(c, _)| c)),
        Shape::Record(..) => "..",
    };
    Some(plain.into())
}

fn std_read(s: StdType, x: &Expr) -> Option<J> {
    let text = if let ExprKind::Lit { v: J::String(t), .. } = &x.k { Some(t.as_str()) } else { None };
    let fields = match s {
        StdType::Duration => json!({ "ms": int(x)? }),
        StdType::Instant => {
            let whole = |t: &str| instant_ms(&format!("{}.000Z", t.strip_suffix('Z')?));
            json!({ "ms": text.and_then(|t| instant_ms(t).or_else(|| whole(t)))? })
        }
        StdType::Date => {
            let d = Day::read(text?)?;
            json!({ "day": d.day, "month": d.month, "year": d.year })
        }
        StdType::Dec => {
            let (units, places) = text?.parse::<Dec>().ok()?.units_and_places();
            json!({ "places": places, "units": units })
        }
        StdType::Digest | StdType::PublicKey => return None,
    };
    Some(json!({ "$": "rec", "f": fields }))
}

fn std_written(s: StdType, j: &J) -> Option<J> {
    let int = |f: &str| j["f"][f].as_i64();
    Some(match s {
        StdType::Duration => json!(int("ms")?),
        StdType::Instant => json!(instant_text(int("ms")?)),
        StdType::Date => json!(Day { year: int("year")?, month: int("month")?, day: int("day")? }.text()?),
        StdType::Dec => json!(Dec::new(int("units")?, int("places")?)?.to_string()),
        StdType::Digest | StdType::PublicKey => return None,
    })
}

/// Why no code gives a default.
enum Lost {
    /// It is not a value of its type.
    Unfit,
    /// Its type isn't loaded.
    Unknown,
}

/// A default as it is written, for its type as that is now. None if it is not a value of it.
pub fn written(j: &J, t: &Type, defs: TypeDefs) -> Option<Expr> {
    code(j, t, defs, &std_written).ok()
}

/// The code that gives the value of a default. None if it takes more than writing it down, as for
/// a date.
pub fn in_code(j: &J, t: &Type, defs: TypeDefs) -> Option<Expr> {
    code(j, t, defs, &|_, _| None).ok()
}

/// Whether a default is a value of its type, as far as what is loaded can tell.
pub fn fits(j: &J, t: &Type, defs: TypeDefs) -> bool {
    !matches!(code(j, t, defs, &std_written), Err(Lost::Unfit))
}

/// `std`: how a value of one of std's types is written.
fn code(j: &J, t: &Type, defs: TypeDefs, std: &dyn Fn(StdType, &J) -> Option<J>) -> Result<Expr, Lost> {
    let shape = shape(t, defs).map_err(|e| if matches!(e, NoData::Unknown) { Lost::Unknown } else { Lost::Unfit })?;
    let lit = |v: J| ExprKind::Lit { v, raw: false };
    let tag = j.get("$").and_then(J::as_str);
    let k = match (shape, j) {
        (Shape::Int, J::Number(n)) if n.is_i64() => lit(j.clone()),
        (Shape::Text, J::String(_)) | (Shape::Bool, J::Bool(_)) | (Shape::Unit, J::Null) => lit(j.clone()),
        (Shape::List(a), J::Array(xs)) => ExprKind::List { items: xs.iter().map(|x| code(x, &a, defs, std)).collect::<Result<_, _>>()? },
        (Shape::Std(s), _) if tag == Some("rec") => lit(std(s, j).ok_or(Lost::Unfit)?),
        (Shape::Record(h, ts), _) if tag == Some("rec") => {
            let fields = j["f"].as_object().filter(|f| f.len() == ts.len()).ok_or(Lost::Unfit)?;
            let field = |(f, t): &(String, Type)| Ok((f.clone(), code(fields.get(f).ok_or(Lost::Unfit)?, t, defs, std)?));
            ExprKind::Record { type_: h, fields: ts.iter().map(field).collect::<Result<_, _>>()?, short: vec![] }
        }
        (Shape::Variants(h, vs), _) if tag == Some("ctor") => {
            let args = j["a"].as_array().map_or(&[][..], |a| a);
            let (ctor, ts) = vs.iter().find(|(c, ts)| j["c"] == **c && ts.len() == args.len()).ok_or(Lost::Unfit)?;
            let args = args.iter().zip(ts).map(|(x, t)| code(x, t, defs, std)).collect::<Result<_, _>>()?;
            ExprKind::Ctor { type_: h, ctor: ctor.clone(), args, as_fn: false }
        }
        _ => return Err(Lost::Unfit),
    };
    Ok(Expr::new(k))
}
