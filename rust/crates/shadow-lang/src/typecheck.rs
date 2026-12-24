//! Typechecker with effect tracking.
//!
//! Top-level definitions carry explicit signatures, so checking is local: each
//! definition is checked against the signatures of what it calls. Inside bodies,
//! types are inferred by unification. Effects are collected bottom-up and must be
//! covered by the declared effect set.
//!
//! Expression nodes are identified by address while a definition is checked: the
//! checker only borrows the tree, so addresses are stable until it returns.

use crate::column::ColumnType;
use crate::core::{
    DerivedDict, FieldTypes, answers_json, answers_own, builtin, builtin_typedef, calls_origin, covers, eff_head, eff_param, eff_param_index, effect_info,
    effect_of_op, effect_params, erase_effect_args, flat_bounds, gives_itself, is_eff_param, is_local_eff, is_pair, later_args, left_out_of, local_eff,
    map_children, map_type, order_before, parse_local_eff, plain_dict, plain_encode, respond_dict, same_type, signal_type, subst_params, table_effects,
    table_of, tables, walk_type, wrappable_ops, written_name, written_type,
};
use crate::cover::{self, Misnamed};
use crate::defaults;
use crate::fits::{Misfit, misfit, misfit_in, misfit_said};
use crate::flows::{facts_in, may_store_flows, worth_storing};
use crate::kept::{Kept, Sealed, carries, sealed, unkept, why_not_sent};
use crate::labels::{self, LabelContext, check_labels};
use crate::later::{self, Outlived};
use crate::print::{Names, print_part};
use crate::regions;
use crate::resolve::{ONE_TYPE_EACH, effect_names, js_cmp, sort_effects, suggest};
use indexmap::IndexSet;
use serde_json::{Map, Value, json};
use shadow_core::ast::{Case, Expr, ExprKind, HandleClause, HandleState, NodeSpan, Param, Pat, TermDef, TermLabels, Type, TypeDef};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Label, Pos, ShadowError, Span};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::rc::Rc;
use std::sync::Arc;

mod meant;
mod wanted;
use meant::NOT_CALLED;
pub use meant::Named;

pub type TResult<T> = Result<T, Box<ShadowError>>;

/// What the checker needs to know about the namespace.
pub trait TypeEnv {
    /// Signature of a ref / bref / cref expression.
    fn term_sig(&self, e: &Expr) -> TResult<Type>;
    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>>;
    /// Display name for a type hash, for error messages.
    fn type_name(&self, h: &str) -> String;
    /// Whether the type comes with a library.
    fn in_library(&self, _h: &str) -> bool {
        false
    }
    /// The alias of the library that the type comes with, when this toolchain has a newer
    /// release of it.
    fn outdated(&self, _h: &str) -> Option<String> {
        None
    }
    /// Whether the code being checked was saved before, maybe by an earlier version. A built-in may
    /// get its arguments in the order it had then ([`crate::core::order_before`]).
    fn saved_before(&self) -> bool {
        false
    }
    /// Display name for a ref / bref, for error messages.
    fn term_name(&self, _e: &Expr) -> Option<String> {
        None
    }
    /// The definition behind a ref / bref / cref, for its trait bounds and impl info.
    fn term_def(&self, _e: &Expr) -> Option<Arc<TermDef>> {
        None
    }
    /// The hash of the stored definition a ref / bref stands for. None for one of the patch
    /// being checked, which has no hash yet.
    fn stored_hash(&self, e: &Expr) -> Option<String> {
        match &e.k {
            ExprKind::Ref { h, .. } => Some(h.clone()),
            _ => None,
        }
    }
    /// The parameters that flow into the result of a bref without label facts, once they are known.
    fn flows(&self, _e: &Expr) -> Option<Vec<u32>> {
        None
    }
    /// Whether this definition of the patch being checked is done, so that it stays as it is.
    /// The number says which state the patch is in: there is a new one, that no patch had before,
    /// whenever a definition that was done may change after all.
    fn done(&self, _name: &str) -> Option<u64> {
        None
    }
    /// The canonical impl of a trait for a type head, as a ref (or bref, in the same patch).
    fn impl_for(&self, _trait: &str, _head: &str) -> Option<(Expr, Arc<TermDef>)> {
        None
    }
    /// The table a ref / bref names, if it names one, as the name it was made with (which is
    /// how effects name it).
    fn table_name(&self, _e: &Expr) -> Option<String> {
        None
    }
    /// What that table is called, for error messages.
    fn table_called(&self, _made: &str) -> Option<String> {
        None
    }
    /// Whether a ref / bref names a test.
    fn is_test(&self, _e: &Expr) -> bool {
        false
    }
    /// Does code here call a function or another value `name`?
    fn is_named(&self, _name: &str) -> bool {
        false
    }
    /// The type of what code here calls `name`. None also for what isn't loaded: a codebase loads
    /// that then, and has the code checked again, for the sake of the error.
    fn named(&self, _name: &str) -> Option<Named> {
        None
    }
    /// The names of everything that code here can use, for help with one that isn't there.
    fn all_names(&self) -> Vec<String> {
        vec![]
    }
    /// What is written at `at`, if the code being checked was given as text.
    fn text(&self, _at: &Span) -> Option<String> {
        None
    }
}

/// The key impls are indexed by: a named type's hash, or the builtin type's name.
pub fn head_key(t: &Type) -> Option<String> {
    Some(match t {
        Type::Named { h, .. } => h.clone(),
        Type::Var { .. } | Type::Param { .. } | Type::Gen { .. } | Type::Fn { .. } | Type::SelfRef { .. } => return None,
        Type::Int => "Int".into(),
        Type::Text => "Text".into(),
        Type::Bool => "Bool".into(),
        Type::Unit => "Unit".into(),
        Type::Request => "Request".into(),
        Type::Response => "Response".into(),
        Type::Json => "Json".into(),
        Type::List { .. } => "List".into(),
        Type::Option { .. } => "Option".into(),
        Type::Never => "Never".into(),
    })
}

/// What a canonical impl is for, `trait|head`. None for a named impl, which only `using` picks,
/// and for anything else.
pub fn impl_key(d: &TermDef) -> Option<String> {
    let im = d.impl_.as_ref().filter(|im| !im.named)?;
    key_for(&im.trait_, impl_head(d)?)
}

/// The type that an impl is for.
pub fn impl_head(d: &TermDef) -> Option<&Type> {
    let Type::Fn { ret, .. } = &d.sig else { return None };
    let Type::Named { args: Some(args), .. } = &**ret else { return None };
    args.first()
}

/// The key of a canonical impl of `trait_` for `head`.
pub fn key_for(trait_: &str, head: &Type) -> Option<String> {
    Some(format!("{trait_}|{}", head_key(head)?))
}

/// A use of a trait that comes from the structure of a type alone: the trait, the type and where.
pub type Plain = (&'static str, Type, Option<Span>);

/// Whether the check of a definition follows the code into whatever it calls, for all of which
/// `term_def` has to know the code then. Labelled data is followed there (`labels.rs`), and so are
/// functions that run under a handler of a built-in effect (`later.rs`), and what goes into a
/// result that is stored with a label (`flows.rs`).
pub fn check_goes_on(d: &TermDef, env: &dyn TypeEnv) -> bool {
    let def_of = |e: &Expr| env.term_def(e);
    later::has_handlers(d, &def_of) || labels::matter(d, env) || may_store_flows(d, &def_of)
}

/// A `Result` that a statement `e;` throws away, and its error with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThrownAway {
    /// Where `e` is.
    pub at: Span,
    /// Its type, as code writes it.
    pub gives: String,
    /// Whether `?` would pass the error on: what it is in ends with a `Result` of the same error.
    pub passes: bool,
    /// Whether `?` can follow `e` without parentheses around it.
    pub plain: bool,
}

pub struct CheckResult {
    pub effects: Vec<String>,
    /// The effects the body actually performs.
    pub performed: Vec<String>,
    pub holes: Vec<(String, String)>,
    /// The arms of a `match` that take nothing which those before them leave: the match by its
    /// place in [cover::matches_in], and the arm's.
    pub never: Vec<(usize, usize)>,
    /// Names in patterns that are constructors but for their capital letters.
    pub misnamed: Vec<Misnamed>,
    /// The statements that throw a `Result` away, as they were written.
    pub thrown_away: Vec<ThrownAway>,
    /// What it does by the structure of a type alone, and where: the trait (`Encode` where it
    /// writes JSON, `Eq` where it compares, `Respond` where a route answers with the type) and the
    /// type. `def` says nothing of these.
    pub plain: Vec<Plain>,
    /// For an impl: how sensitive what its methods give out is.
    pub gives: shadow_core::ast::Label,
    /// The definition with the checker's choices filled in: dictionaries for trait bounds and methods.
    pub def: TermDef,
}

/// Whether all code has to use the same impl of the trait for a type. Values can depend on it: a
/// `std.Map` is in the order of its keys' `Order`. Or one part of a program writes what another
/// reads (`Encode` and `Decode`). The other built-in traits say how a value is shown, and code may
/// differ on that. What a trait of your own is for, only you know.
pub fn has_to_agree(trait_: &str) -> bool {
    matches!(trait_, "Encode" | "Decode" | "Attributes") || values_depend_on(trait_)
}

/// A `Patch` is written as what it sets, not as the variant it is: only its type says so.
fn written_by_type(trait_: &str, h: &str) -> bool {
    trait_ == "Encode" && h == "Patch"
}

/// Is this `None` or `[]`, written out? Both are of a built-in type, which has the one `Eq`.
fn holds_nothing(e: &Expr) -> bool {
    match &e.k {
        ExprKind::Ctor { type_, ctor, .. } => type_ == "Option" && ctor == "None",
        ExprKind::List { items } => items.is_empty(),
        _ => false,
    }
}

/// Is this an operator that goes by the order of two values?
fn compares_order(name: &str) -> bool {
    matches!(name, "<" | "<=" | ">" | ">=")
}

/// Whether values can depend on which impl of the trait their type has.
pub fn values_depend_on(trait_: &str) -> bool {
    only_from_its_library(trait_) || builtin_typedef(trait_).is_none()
}

/// Whether a library's type has the trait from its library or not at all. Its code puts values in
/// order and compares them too, and can't know of an impl from outside.
pub fn only_from_its_library(trait_: &str) -> bool {
    matches!(trait_, "Eq" | "Order" | "Hash")
}

/// The types looked at for one dictionary, at most, to find those inside with an impl of their
/// own, and how deep one of them may be nested. A type that is inside itself with ever larger
/// arguments has no end of them.
const MOST_INSIDE: usize = 512;
const DEEPEST_INSIDE: usize = 32;

/// What the bounds of an impl need: which trait, of which type.
type Needs = Vec<(String, Type)>;

/// What a trait of a type that comes from its structure is made of.
#[derive(Default)]
struct Slots {
    /// The dictionaries of the types it names that have one: a type parameter, or their own impl.
    dicts: Vec<Expr>,
    /// Whether a type inside those it names has an impl of its own.
    impl_inside: bool,
}

/// What the types inside a type have of their own (see `DerivedDict`).
#[derive(Default)]
struct Inside {
    seen: Vec<Type>,
    impls: Vec<Expr>,
    others: Vec<(String, Type, Expr)>,
}

/// How deep the types that a type names are nested in each other.
fn type_depth(t: &Type) -> usize {
    match t {
        Type::List { a } | Type::Option { a } => 1 + type_depth(a),
        Type::Named { args: Some(args), .. } => 1 + args.iter().map(type_depth).max().unwrap_or(0),
        _ => 0,
    }
}

/// How many types there are in one, with itself.
fn parts_of(t: &Type) -> u64 {
    1 + match t {
        Type::List { a } | Type::Option { a } => parts_of(a),
        Type::Named { args: Some(args), .. } | Type::SelfRef { args: Some(args) } => args.iter().map(parts_of).sum(),
        Type::Fn { params, ret, .. } => params.iter().map(parts_of).sum::<u64>() + parts_of(ret),
        _ => 0,
    }
}

const SECRET_NOTE: &str = "a secret's value is read only with `declassify(s, \"reason\")`, which performs the `Declassify` effect";

/// What a handler of `Db` gets of a table: it can pass that on, but not look inside.
const SEALED: &[&str] = &["DbKey", "DbValue", "DbPlan"];

fn sealed_note(h: &str) -> String {
    format!("a handler of `Db` can hold a `{h}` back or pass it on, but not look inside: read the table itself, with `Table.get` or a query")
}

/// Calls whose trait impl comes from the type the caller wants back, not from an argument.
const DECODERS: &[&str] = &["Request.decode", "Json.decode", "Request.decodeQuery", "Response.decode", "Decode.decode"];

pub fn tick(s: &str) -> String {
    format!("`{s}`")
}

/// "a", "a and b", "a, b and c".
pub fn list(xs: &[String]) -> String {
    if xs.len() <= 1 {
        return xs.join("");
    }
    format!("{} and {}", xs[..xs.len() - 1].join(", "), xs[xs.len() - 1])
}

/// Types as the code being checked calls them, for code in messages.
struct Called<'e>(&'e dyn TypeEnv);

impl Names for Called<'_> {
    fn term(&self, _: &str) -> Option<String> {
        None
    }
    fn type_(&self, h: &str) -> Option<String> {
        Some(self.0.type_name(h))
    }
}

fn ticks(xs: &[String]) -> Vec<String> {
    xs.iter().map(|x| tick(x)).collect()
}

fn flip(p: i8) -> i8 {
    -p
}

fn at(p: Pos) -> Span {
    Span { start: p, end: Some(p) }
}

fn span_of_node(s: &NodeSpan) -> Span {
    Span { start: s.start, end: s.end }
}

/// The expression whose value a block gives: its last one. `T { a: 1, ..base }`, which stands for
/// a block, is one expression.
pub fn result_expr(mut e: &Expr) -> &Expr {
    let mut last = e;
    loop {
        e = match &e.k {
            ExprKind::Let { body, .. } => body,
            ExprKind::Match { cases, let_else: true, .. } => &cases[0].body,
            _ => return last,
        };
        if e.span.is_some() || last.span.is_none() {
            last = e;
        }
    }
}

/// What a call is of where the function has no name of its own.
const UNNAMED: &str = "this function";

fn said(callee: &str) -> String {
    if callee == UNNAMED { callee.into() } else { tick(callee) }
}

/// What is expected of the expression that a function gives, with its return type at `ret`.
fn returned(e: &Expr, ret: Option<Span>) -> Expectation {
    let x = Expectation::new(Some(e), "the return value");
    match ret {
        Some(ret) => x.because(move |exp| Some(Label { span: ret, message: format!("expected {} because of this return type", tick(exp)) })),
        None => x,
    }
}

fn key(e: &Expr) -> usize {
    e as *const Expr as usize
}

fn type_tag(t: &Type) -> &'static str {
    match t {
        Type::Int => "Int",
        Type::Text => "Text",
        Type::Bool => "Bool",
        Type::Unit => "Unit",
        Type::Request => "Request",
        Type::Response => "Response",
        Type::Json => "Json",
        Type::List { .. } => "List",
        Type::Option { .. } => "Option",
        Type::Named { .. } => "named",
        Type::SelfRef { .. } => "self",
        Type::Fn { .. } => "fn",
        Type::Param { .. } => "param",
        Type::Var { .. } => "var",
        Type::Never => "Never",
        Type::Gen { .. } => "gen",
    }
}

fn named_of(h: &str, args: Vec<Type>) -> Type {
    if args.is_empty() { Type::Named { h: h.into(), args: None } } else { Type::Named { h: h.into(), args: Some(args) } }
}

/// Why checking stopped: a type mismatch (turned into a diagnostic by `expect`, which
/// knows the context), effects that do not fit, or a finished diagnostic.
enum CErr {
    Mismatch,
    Effect(Vec<String>),
    Diag(Box<ShadowError>),
}

impl From<Box<ShadowError>> for CErr {
    fn from(e: Box<ShadowError>) -> CErr {
        CErr::Diag(e)
    }
}

type CR<T> = Result<T, CErr>;

fn diag(e: CErr) -> Box<ShadowError> {
    match e {
        CErr::Diag(d) => d,
        CErr::Mismatch => Box::new(ShadowError::simple("internal", "internal: unhandled type mismatch")),
        CErr::Effect(_) => Box::new(ShadowError::simple("internal", "internal: unhandled effect mismatch")),
    }
}

/// Explains why a type was expected, given how the found type is shown.
type Because = Rc<dyn Fn(&str) -> Option<Label>>;

/// Where a found type is used, for the diagnostic when it does not fit.
#[derive(Clone)]
struct Expectation {
    /// The span of the expression whose type was found.
    node: Option<Arc<NodeSpan>>,
    /// Where it is used, for the note: "argument 1 of `greet`".
    what: String,
    /// A secondary label explaining why `expected` was expected.
    because: Option<Because>,
    /// The builtin operator this is an argument of, for operator-specific help.
    op: Option<String>,
    op_args: Option<Vec<Type>>,
    /// Whether there is no value to convert: it is the type of the field that a path names, or of
    /// a pattern.
    no_value: bool,
    /// Whether each of the two has to fit where the other one is expected.
    both_ways: bool,
}

impl Expectation {
    fn new(node: Option<&Expr>, what: impl Into<String>) -> Expectation {
        let node = node.and_then(|n| result_expr(n).span.clone());
        Expectation { node, what: what.into(), because: None, op: None, op_args: None, no_value: false, both_ways: false }
    }
    fn because(mut self, f: impl Fn(&str) -> Option<Label> + 'static) -> Expectation {
        self.because = Some(Rc::new(f));
        self
    }
}

/// Whether an impl is for a type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    No,
    /// Only for some of the types the type parameters of the code being checked can stand for.
    Depends,
    Yes,
}

impl Fit {
    fn and(self, other: impl FnOnce() -> Fit) -> Fit {
        if self == Fit::No { self } else { self.min(other()) }
    }
}

/// Whether two types are the same, or can be, given what their type parameters stand for.
fn may_be(a: &Type, b: &Type) -> Fit {
    let all = |xs: &[Type], ys: &[Type]| {
        if xs.len() != ys.len() {
            return Fit::No;
        }
        xs.iter().zip(ys).fold(Fit::Yes, |fit, (x, y)| fit.and(|| may_be(x, y)))
    };
    if a == b {
        return Fit::Yes;
    }
    match (a, b) {
        (Type::Param { .. }, _) | (_, Type::Param { .. }) => Fit::Depends,
        (Type::List { a: x }, Type::List { a: y }) | (Type::Option { a: x }, Type::Option { a: y }) => may_be(x, y),
        (Type::Named { h: x, args: xs }, Type::Named { h: y, args: ys }) if x == y => all(xs.as_deref().unwrap_or_default(), ys.as_deref().unwrap_or_default()),
        (Type::Fn { params: xs, ret: x, eff: xe }, Type::Fn { params: ys, ret: y, eff: ye }) => {
            let effects = if xe == ye {
                Fit::Yes
            } else if xe.iter().chain(ye).any(|e| is_eff_param(e) || is_local_eff(e)) {
                Fit::Depends
            } else {
                Fit::No
            };
            all(xs, ys).and(|| may_be(x, y)).and(|| effects)
        }
        _ => Fit::No,
    }
}

/// Match an effect parameter of an impl head: each time it is there it stands for the same effects.
fn match_eff_param(e: &str, effects: &[String], sub: &mut HashMap<u32, Type>) -> Fit {
    let effects = Type::of_effects(effects.to_vec());
    let before = sub.entry(eff_param_index(e) as u32).or_insert_with(|| effects.clone());
    may_be(before, &effects)
}

/// Can an impl for tables with the effects `own` have a table with the effects `has`? Its methods
/// perform no more than `own` on the table they are given, so that has to cover `has`. A table
/// they give out is taken to perform no more than `has`.
fn match_table(own: &[String], has: &[String], gives: bool, sub: &mut HashMap<u32, Type>) -> Fit {
    // A table performs nothing but `Db`.
    let takes_any = own.iter().any(|e| is_eff_param(e) || e == "Db");
    let covered = |es: &[String], by: &[String]| {
        es.iter().filter(|e| !is_eff_param(e)).fold(Fit::Yes, |fit, e| {
            fit.and(|| match () {
                () if covers(by, e) => Fit::Yes,
                // An effect parameter of the code being checked can stand for it.
                () if by.iter().any(|e| is_eff_param(e)) => Fit::Depends,
                () => Fit::No,
            })
        })
    };
    let takes = || match () {
        () if takes_any => Fit::Yes,
        () if has.iter().any(|e| is_eff_param(e)) => covered(has, own).and(|| Fit::Depends),
        () => covered(has, own),
    };
    own.iter()
        .filter(|e| is_eff_param(e))
        .fold(Fit::Yes, |fit, e| fit.and(|| match_eff_param(e, has, sub)))
        .and(takes)
        .and(|| if gives { covered(own, has) } else { Fit::Yes })
}

#[derive(Clone)]
struct WantItem {
    trait_: String,
    ty: Type,
    given: Option<Expr>,
}

/// A place that needs trait dictionaries: a reference to a bounded function, or a method.
#[derive(Clone)]
struct Want {
    items: Vec<WantItem>,
    at: Option<Arc<NodeSpan>>,
    via: String,
    /// For a `{x}` hole, the markup around it: that sends the messages x sends.
    around: Option<Type>,
}

/// An inclusion to check once the effects of its variable are known.
#[derive(Clone)]
struct Deferred {
    /// The effect variable whose effects `sup` must cover.
    sub: String,
    sup: Vec<String>,
    found: Type,
    expected: Type,
    x: Expectation,
    at: Option<Arc<NodeSpan>>,
    /// For the body of a `handle`, the effect it handles: that one goes no further.
    handled: Option<(String, Vec<Type>)>,
}

/// A function type whose effect sets are looked at once everything they hold is known.
struct EffectSets {
    t: Type,
    /// The function of this type, for one that is used; None for a body in this definition.
    used: Option<String>,
    at: Option<Arc<NodeSpan>>,
}

/// A `catch`, or a `handle` of a local effect.
struct Handles {
    /// The effect it handles.
    eff: String,
    /// The type of what it is put around, as a function.
    body: Type,
    catch: bool,
    at: Option<Arc<NodeSpan>>,
}

/// A use of a built-in function with a rule about its types or effects that its signature doesn't
/// say, looked at once all of them are known.
struct Ruled {
    name: String,
    /// The type it has here.
    sig: Type,
    /// Where its arguments are, if it is called where it is named.
    args: Vec<Option<Arc<NodeSpan>>>,
    at: Option<Arc<NodeSpan>>,
}

/// A use of something that keeps a function it is given and runs it once the call has ended.
struct Later {
    /// What keeps it: a built-in function, or a definition that passes it on to one.
    name: String,
    /// A function type with the effects that are performed then.
    kept: Type,
    at: Option<Arc<NodeSpan>>,
}

/// What an occurs check looks for.
#[derive(Clone, Copy)]
enum Sought<'a> {
    Type(u32),
    Effect(&'a str),
}

struct ClauseCx {
    op: String,
    ret: Option<Type>,
    state: Option<Type>,
    /// The `handle`'s result: what `resume` gives back to the clause once the rest of the body has run.
    result: Type,
}

type Effs = IndexSet<String>;

pub struct Checker<'e> {
    next_var: u32,
    subst: HashMap<u32, Type>,
    pub holes: Vec<(String, Type)>,
    /// Where each effect (or effect variable) was performed, in order.
    effect_at: Vec<(String, Span, String)>,
    html_holes: Vec<(Option<Arc<NodeSpan>>, Type, Type)>,
    /// The function type a lambda passed as an argument is expected to have, for parameters written without types.
    lam_hint: Option<Type>,
    /// The types given to lambda parameters written without one, by lambda.
    lam_params: HashMap<usize, Vec<Type>>,
    /// Span of the node being inferred.
    at: Option<Arc<NodeSpan>>,
    def_name: String,
    env: &'e dyn TypeEnv,
    tnames: Vec<String>,
    /// The type a `?` returns early with: the declared return type, or the innermost lambda's.
    returns: Option<Type>,
    /// The declared return type, consumed by the definition's own lambda.
    top_lambda: Option<Type>,
    /// Effect variables being solved ("?N"): the least set each must contain so far. It holds
    /// effects as they were performed (`Put<?>` before its type is known), never other variables.
    eff_sol: HashMap<String, IndexSet<String>>,
    /// The variables whose sets grew, for `solve_effects`.
    grown: Vec<String>,
    next_eff: u32,
    /// Trait bounds of the definition being checked: dictionary i is for bounds[i].
    bounds: Vec<(usize, String)>,
    wants: HashMap<usize, Want>,
    deferred: Vec<Deferred>,
    /// The inclusions of a variable in `deferred`, so that each is there once.
    flows: HashSet<(String, Vec<String>)>,
    /// The function types of the body whose effect sets may turn out to hold one effect twice.
    sets: Vec<EffectSets>,
    /// The handlers of local effects in the body, with what they are put around.
    handlers: Vec<Handles>,
    /// The uses of built-in functions in the body that `check_ruled` looks at.
    ruled: Vec<Ruled>,
    /// The uses of functions that run what they are given once the call has ended.
    later: Vec<Later>,
    /// The built-in function that is being called: any other is used as a value.
    called: Option<usize>,
    /// The call whose function is being looked at, if that is read from a field.
    call: Option<meant::Call>,
    /// The code that is being checked, the type it says it gives, and where it says so.
    body: Option<&'e Expr>,
    declared: Option<(Type, Option<Span>)>,
    /// Where each bare `Html` in its signature ends that stands for one with any events.
    bare: Vec<Pos>,
    clauses: Vec<ClauseCx>,
    current: Option<(Type, Type, Expectation)>,
    /// The type inferred for each expression, for the label check that runs after.
    types: HashMap<usize, Type>,
    /// Field paths whose record type is not known yet: checked as soon as it is.
    paths: Vec<PathC>,
    /// The type a field path passed as an argument is expected to have (a getter, when a function).
    path_hint: Option<Type>,
    /// Field paths used as getter functions, with their record type: elaborated into lambdas.
    getters: HashMap<usize, Type>,
    /// Each `++` between lists, by its node: it runs as `List.concat`.
    list_joins: HashSet<usize>,
    /// The dictionaries being made from the structure of a type, for impls inside it that need
    /// another trait of it: what for, and of which type.
    deriving: Vec<(String, Type)>,
    /// The types looked at for the first of `deriving`.
    looked_inside: usize,
    /// What is done by the structure of a type alone (`CheckResult::plain`).
    plain: Vec<Plain>,
    /// Arms that take nothing: the match by its [key], and the arm's place.
    never: Vec<(usize, usize)>,
    /// Names in patterns that look like constructors: the match by its [key].
    misnamed: Vec<Misnamed>,
    /// Every statement `e;`: where `e` is, its type, what a `?` there would return early with, and
    /// whether `?` can follow it as it is.
    thrown_away: Vec<(Span, Type, Option<Type>, bool)>,
    /// The effects of each field, for a record literal whose fields aren't written in the order of their names.
    field_effs: HashMap<usize, Vec<Effs>>,
    /// The variables for the effect parameters of the definition that a name stands for.
    eff_vars: HashMap<usize, HashMap<String, String>>,
    /// The declarations that were opened so far: each fits what it names.
    opened: RefCell<HashSet<String>>,
    /// How many parts of types may still be looked at.
    parts_left: Cell<u64>,
}

/// `.a.b` of type `Field<r, t>`: `r` must be a record with a field `a` whose type has a field `b` of type `t`.
#[derive(Clone)]
struct PathC {
    r: Type,
    names: Vec<String>,
    t: Type,
    at: Option<Arc<NodeSpan>>,
    /// Whether it is used as a getter function, which only reads the field.
    getter: bool,
}

/// Check a definition against its signature. `is_test` for tests, which may use any granted effect.
pub fn check_term(name: &str, d: &TermDef, is_test: bool, env: &dyn TypeEnv) -> TResult<CheckResult> {
    check_and_look(name, d, is_test, env, &mut |_| ())
}

/// `check_term`, which gives `look` the types of the code as soon as they are known. The definition
/// may be refused after that.
pub fn check_and_look(name: &str, d: &TermDef, is_test: bool, env: &dyn TypeEnv, look: &mut dyn FnMut(&LabelContext)) -> TResult<CheckResult> {
    within_limit(name, || check_all(name, d, is_test, env, look))
}

/// How many parts of types the checker looks at in one definition: so many, and [`PARTS_EACH`]
/// more for each expression. Code takes about 5 for each, and seldom more than 15. A type doubles
/// where a value goes into another one twice (`let b = Pair(a, a)`), so it can grow far faster
/// than the code does.
const PARTS: u64 = 100_000;
const PARTS_EACH: u64 = 1_000;

/// Where a check stopped at that. It unwinds, so that nothing goes by types of which only a part
/// is known.
struct TooLarge(Option<Span>);

/// What `check` gives, or the error if the types in it are too large.
fn within_limit<T>(name: &str, check: impl FnOnce() -> TResult<T>) -> TResult<T> {
    catch_unwind(AssertUnwindSafe(check)).unwrap_or_else(|why| {
        let TooLarge(span) = *why.downcast().unwrap_or_else(|other| resume_unwind(other));
        let parts = DiagParts { span, ..Default::default() }
            .id("S0315")
            .label("the type of this has too many parts")
            .note("a value that goes into another one twice doubles its type, as in `let b = Pair(a, a)`, and once more in `let c = Pair(b, b)`")
            .help(vec![Help::msg(
                "declare a type for each level, as in `type Row = { left: Cell, right: Cell }`: a type is as large as its name, whatever is in it",
            )]);
        Err(Box::new(ShadowError::new("type", format!("the types in {} are too large", tick(name)), None, obj(&[("def", json!(name))]), parts)))
    })
}

fn check_all(name: &str, d: &TermDef, is_test: bool, env: &dyn TypeEnv, look: &mut dyn FnMut(&LabelContext)) -> TResult<CheckResult> {
    let mut c = Checker::new(name, env, d.tparams.iter().flatten().map(|p| p.n.clone()).collect());
    c.bounds = flat_bounds(d.tparams.as_deref());
    let ds = d.spans.clone();
    let Type::Fn { eff: sig_eff, ret: sig_ret, .. } = &d.sig else {
        return Err(Box::new(ShadowError::simple("internal", "internal: a signature is not a function type")));
    };
    c.body = Some(&d.body);
    c.declared = Some(((**sig_ret).clone(), ds.as_ref().map(|ds| ds.ret)));
    c.bare = ds.as_ref().map(|ds| ds.bare.clone()).unwrap_or_default();
    if let Some(bad) = misfit_said(d, &|h| env.type_def(h)) {
        return Err(diag(c.no_fit(&bad, None)));
    }
    for e in sig_eff {
        if is_eff_param(e) || is_local_eff(e) {
            continue;
        }
        // Of an edit this was refused as its names were looked up: here it is saved code.
        if effect_info(e).is_none() {
            return Err(Box::new(ShadowError::new(
                "type",
                format!("unknown effect {}", tick(e)),
                None,
                obj(&[("def", json!(name))]),
                DiagParts { span: ds.as_ref().and_then(|d| d.eff), ..Default::default() }
                    .id("S0402")
                    .label("not an effect")
                    .notes(vec![format!("effects are {}", list(&ticks(&effect_names())))]),
            )));
        }
    }
    c.check_impl(d).map_err(diag)?;
    c.top_lambda = Some((**sig_ret).clone());
    let mut top_effs = Effs::new();
    let lam_type = c.infer(&d.body, &[], &mut top_effs).map_err(diag)?;
    let Type::Fn { ret: lam_ret, eff: lam_eff, .. } = &lam_type else {
        return Err(Box::new(ShadowError::simple("internal", "internal: a body is not a lambda")));
    };
    let ExprKind::Lam { body: lam_body, .. } = &d.body.k else { return Err(Box::new(ShadowError::simple("internal", "internal: a body is not a lambda"))) };
    let result = result_expr(lam_body);
    c.expect(lam_ret, sig_ret, returned(result, ds.as_ref().map(|ds| ds.ret))).map_err(diag)?;
    c.settle_orders();
    c.check_paths(true).map_err(diag)?;
    c.check_html_holes().map_err(diag)?;
    c.solve_effects().map_err(diag)?;
    c.with_types(look);
    c.name_each_once().map_err(diag)?;
    c.reach_handlers().map_err(diag)?;
    c.check_ruled(sig_eff.iter().any(|e| e == "Durable")).map_err(diag)?;
    let later = c.check_later().map_err(diag)?;
    // In a test nothing runs later: `Router.handle` runs a streamed body right away.
    let (under, outlived) = if !is_test && later::has_handlers(d, &|e| env.term_def(e)) { later::follow(d, env) } else { Default::default() };
    if let Some(o) = outlived {
        return Err(diag(c.outlived(&o)));
    }
    let performed = c.expand_effects(lam_eff);
    // Tests run under the fake test handler set, so they may use any granted effect.
    // A local effect must be handled, in a test too.
    let checked: Vec<String> = if is_test { performed.iter().filter(|e| is_local_eff(e)).cloned().collect() } else { performed.clone() };
    let extra = c.uncovered(&checked, sig_eff).map_err(diag)?;
    if !extra.is_empty() && env.table_name(&Expr::new(ExprKind::BRef { name: name.into(), d: None })).is_some() {
        return Err(c.rule_performs(&extra));
    }
    if !extra.is_empty() {
        // A set names each effect once, so `Fail<Int>` can't go beside a `Fail<Text>`: only in its
        // place, if there is none of those.
        let is_of = |a: &str, b: &str| is_local_eff(a) && is_local_eff(b) && a != b && parse_local_eff(a).0 == parse_local_eff(b).0;
        let of_another_type = sig_eff.iter().find(|s| extra.iter().any(|e| is_of(s, e))).cloned();
        let mut all: Vec<String> = sig_eff.iter().filter(|s| performed.contains(s) || !extra.iter().any(|e| is_of(s, e))).cloned().collect();
        for e in &extra {
            if !all.contains(e) {
                all.push(e.clone());
            }
        }
        sort_effects(&mut all);
        let two_types = all.iter().any(|a| all.iter().any(|b| is_of(a, b)));
        let is_open = extra.iter().any(|e| is_local_eff(e) && parse_local_eff(e).1.iter().any(|a| has_var(&c.zonk(a))));
        let shown = |xs: &[String], c: &mut Checker| xs.iter().map(|e| c.show_effect(e)).collect::<Vec<_>>();
        let origins_map = c.effect_origins();
        let origins: Vec<(Span, String)> = extra.iter().filter_map(|e| origins_map.iter().find(|(k, _)| k == e).map(|(_, v)| v.clone())).collect();
        let shown_all = shown(&all, &mut c);
        let shown_extra = shown(&extra, &mut c);
        let sig = format!("/ {{{}}}", shown_all.join(", "));
        let edits: Vec<Edit> = match &ds {
            Some(ds) => vec![match ds.eff {
                Some(e) => Edit { span: e, text: sig.clone() },
                None => Edit { span: at(ds.ret.end.unwrap_or(ds.ret.start)), text: format!(" {sig}") },
            }],
            None => vec![],
        };
        let mut labels: Vec<Label> = origins
            .iter()
            .skip(1)
            .enumerate()
            .map(|(i, o)| Label { span: o.0, message: format!("{} performs {}", said(&o.1), tick(shown_extra.get(i + 1).map_or("", |s| s))) })
            .collect();
        if let Some(ds) = &ds {
            labels.push(Label {
                span: ds.eff.unwrap_or(ds.ret),
                message: if ds.eff.is_some() { "declared effects".into() } else { "the signature declares no effects".into() },
            });
        }
        let mut parts = DiagParts { span: origins.first().map(|o| o.0), ..Default::default() }.id("S0401").labels(labels).notes(vec![
            "effects are permissions: environments grant them and promotion checks them, so every effect a function performs is in its signature".into(),
        ]);
        let it = if extra.len() > 1 { "them" } else { "it" };
        if two_types {
            parts = parts.note(ONE_TYPE_EACH).help(vec![Help::msg("use one type for both, such as a variant with a constructor for each")]);
        } else if is_open {
            parts = parts.help(vec![Help::msg(format!("declare {it} in the signature, with a type where this has a `_`: {}", tick(&sig)))]);
        } else {
            let mut help = vec![Help::fix(format!("declare {it} in the signature: {}", tick(&sig)), edits, Applicability::Maybe)];
            help.extend(of_another_type.map(|s| Help::msg(format!("or make it the {} that the signature has", tick(&c.show_effect(&s))))));
            parts = parts.help(help);
        }
        if let Some(o) = origins.first() {
            parts = parts.label(format!("{} performs {}", said(&o.1), tick(&shown_extra[0])));
        }
        return Err(Box::new(ShadowError::new(
            "effect",
            format!("undeclared effect{} {} in {}", if extra.len() > 1 { "s" } else { "" }, list(&ticks(&shown_extra)), tick(name)),
            None,
            obj(&[("def", json!(name)), ("missing", json!(shown_extra)), ("fix", json!(format!("declare the effects: {sig}")))]),
            parts,
        )));
    }
    c.keep_apart(d).map_err(diag)?;
    // Tests may do what they like with labelled data.
    let mut gives = shadow_core::ast::Label::Public;
    let labels = if is_test {
        None
    } else {
        gives = c.with_types(|cx| check_labels(d, cx))?;
        let (later, under) = ((!later.is_empty()).then(|| later.into_iter().collect()), (!under.is_empty()).then_some(under));
        worth_storing(TermLabels { later, under, ..facts_in(d, env) })
    };
    let body = c.elaborate(&d.body).map_err(diag)?;
    let mut def = d.clone();
    def.body = body;
    def.labels = labels;
    let mut declared: Vec<String> = sig_eff.iter().cloned().collect::<IndexSet<_>>().into_iter().collect();
    declared.sort();
    let mut perf: Vec<String> = performed.into_iter().collect::<IndexSet<_>>().into_iter().collect();
    perf.sort();
    let holes = c.holes.clone().into_iter().map(|(n, t)| (n, c.show(&t))).collect();
    let thrown_away = c.results_thrown_away();
    let matches = if c.never.is_empty() && c.misnamed.is_empty() { vec![] } else { cover::matches_in(&d.body) };
    let place = |m: usize| matches.iter().position(|e| *e as usize == m);
    let never = c.never.iter().filter_map(|(m, arm)| Some((place(*m)?, *arm))).collect();
    let misnamed = c.misnamed.into_iter().filter_map(|m| Some(Misnamed { at: place(m.at)?, ..m })).collect();
    Ok(CheckResult { effects: declared, performed: perf, holes, never, misnamed, thrown_away, plain: c.plain, gives, def })
}

/// The type that the function `d` gives back and the effects that it performs, for code that says
/// neither: its signature counts only for its parameters. What nothing says about the type is a
/// parameter of it, the first by the number 0. `check_term` decides whether the code is right.
pub fn infer_result(name: &str, d: &TermDef, env: &dyn TypeEnv) -> TResult<(Type, Vec<String>)> {
    within_limit(name, || {
        let mut c = Checker::new(name, env, vec![]);
        c.body = Some(&d.body);
        let mut effs = Effs::new();
        let t = c.infer(&d.body, &[], &mut effs).map_err(diag)?;
        c.settle_orders();
        c.solve_effects().map_err(diag)?;
        let Type::Fn { ret, eff, .. } = c.zonk(&t) else {
            return Err(Box::new(ShadowError::simple("internal", "internal: a body is not a lambda")));
        };
        let quiet = quiet_in(&ret);
        let mut open = vec![];
        let ret = map_type(*ret, &mut |t| match t {
            Type::Var { id } if quiet.contains(&id) => Type::Never,
            t => closed(t, &mut open),
        });
        Ok((ret, eff))
    })
}

/// The variables that only say what markup sends. Nothing does, so it sends nothing: `Html`.
fn quiet_in(t: &Type) -> HashSet<u32> {
    let (mut sent, mut all) = (vec![], vec![]);
    walk_type(t, &mut |t| match t {
        Type::Var { id } => all.push(*id),
        Type::Named { h, args: Some(args) } if h == "Html" || h == "Attribute" => {
            sent.extend(args.iter().filter_map(|a| if let Type::Var { id } = a { Some(*id) } else { None }));
        }
        _ => {}
    });
    let times = |of: &[u32], id: u32| of.iter().filter(|v| **v == id).count();
    sent.iter().copied().filter(|id| times(&sent, *id) == times(&all, *id)).collect()
}

/// A variable that nothing was found for, as a parameter by its place among them.
fn closed(t: Type, open: &mut Vec<u32>) -> Type {
    let Type::Var { id } = t else { return t };
    let i = open.iter().position(|v| *v == id).unwrap_or_else(|| {
        open.push(id);
        open.len() - 1
    });
    Type::Param { i: i as u32 }
}

/// Is this a rule of a table, or a function that makes one?
fn gives_rule(t: &Type) -> bool {
    match t {
        Type::Named { h, .. } => h == "TableRule",
        Type::Fn { ret, .. } => gives_rule(ret),
        _ => false,
    }
}

/// The dictionary of `trait_` for `t` that code gets where `via` needs it, for a use outside of any
/// definition: the body of a route's request.
pub fn dictionary(trait_: &str, t: &Type, via: &str, env: &dyn TypeEnv) -> TResult<Expr> {
    let w = Want { items: vec![], at: None, via: via.to_string(), around: None };
    within_limit(via, || Checker::new(via, env, vec![]).dict_for(trait_, t, &w).map_err(diag))
}

/// The program's own impl of `trait_` that code gets for a `t`, for a use outside of any definition:
/// one for `Box<Int>` is none for a `Box<Text>`.
pub fn own_impl(trait_: &str, t: &Type, env: &dyn TypeEnv) -> Option<Expr> {
    let w = Want { items: vec![], at: None, via: trait_.to_string(), around: None };
    Checker::new(trait_, env, vec![]).own_impl(trait_, t, &w).ok().flatten().map(|(r, _)| r)
}

fn obj(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

impl<'e> Checker<'e> {
    /// What `f` says of the code, given the types that were found for it.
    fn with_types<T>(&self, f: impl FnOnce(&LabelContext) -> T) -> T {
        f(&LabelContext {
            def_name: self.def_name.clone(),
            env: self.env,
            type_of: &|e| self.types.get(&key(e)).map(|t| self.zonk_ro(t)),
            show: &|t| self.show_ro(t),
            stands_for: &|e| {
                let vars = self.eff_vars.get(&key(e)).into_iter().flatten();
                vars.map(|(param, v)| (param.clone(), self.expand_effects(std::slice::from_ref(v)))).collect()
            },
        })
    }

    fn new(def_name: &str, env: &'e dyn TypeEnv, tnames: Vec<String>) -> Checker<'e> {
        Checker {
            next_var: 0,
            subst: HashMap::new(),
            holes: vec![],
            effect_at: vec![],
            html_holes: vec![],
            lam_hint: None,
            lam_params: HashMap::new(),
            at: None,
            def_name: def_name.to_string(),
            env,
            tnames,
            returns: None,
            top_lambda: None,
            eff_sol: HashMap::new(),
            grown: vec![],
            next_eff: 0,
            bounds: vec![],
            wants: HashMap::new(),
            deferred: vec![],
            flows: HashSet::new(),
            sets: vec![],
            handlers: vec![],
            ruled: vec![],
            later: vec![],
            called: None,
            call: None,
            body: None,
            declared: None,
            bare: vec![],
            clauses: vec![],
            current: None,
            types: HashMap::new(),
            paths: vec![],
            path_hint: None,
            getters: HashMap::new(),
            list_joins: HashSet::new(),
            deriving: vec![],
            looked_inside: 0,
            plain: vec![],
            never: vec![],
            misnamed: vec![],
            thrown_away: vec![],
            field_effs: HashMap::new(),
            eff_vars: HashMap::new(),
            opened: RefCell::default(),
            parts_left: Cell::new(PARTS),
        }
    }

    /// The statements that throw a `Result` away, once all types are known.
    fn results_thrown_away(&mut self) -> Vec<ThrownAway> {
        let error = |t: &Type| match t {
            Type::Named { h, args: Some(args) } if h == "Result" => args.get(1).cloned(),
            _ => None,
        };
        let statements = std::mem::take(&mut self.thrown_away);
        let lost = statements.into_iter().filter_map(|(at, t, returns, plain)| {
            let t = self.resolve(&t);
            let lost = error(&t)?;
            let passes = returns.and_then(|r| error(&self.resolve(&r))) == Some(lost);
            Some(ThrownAway { at, gives: self.show(&t), passes, plain })
        });
        lost.collect()
    }

    /// A `{x}` hole in markup renders x through Render, which forgets message types. When x is
    /// itself Html (or a list or option of it), its messages must fit the markup around it. This
    /// lets them decide its type; `keep_messages` looks again once all types are known.
    fn check_html_holes(&mut self) -> CR<()> {
        fn msg_of(c: &Checker, t0: &Type) -> Option<Type> {
            match c.resolve(t0) {
                Type::List { a } | Type::Option { a } => msg_of(c, &a),
                Type::Named { h, args } if h == "Html" => args.and_then(|a| a.into_iter().next()),
                _ => None,
            }
        }
        let holes = std::mem::take(&mut self.html_holes);
        for (node, arg, ret) in holes {
            if let Some(msg) = msg_of(self, &arg) {
                let x = Expectation { node, ..Expectation::new(None, "the `{...}` in markup") };
                self.expect(&Type::Named { h: "Html".into(), args: Some(vec![msg]) }, &ret, x)?;
            }
        }
        Ok(())
    }

    /// The error of a table whose rules perform effects. They have no signature to declare them in.
    fn rule_performs(&mut self, extra: &[String]) -> Box<ShadowError> {
        let origins = self.effect_origins();
        let shown: Vec<String> = extra.iter().map(|e| self.show_effect(e)).collect();
        let table = self.def_name.clone();
        let mut parts = DiagParts::default().id("S0401").notes(vec![
            "the rules of a table are worked out before the app runs, by `shadow promote` and by each server, and nothing is granted there".into(),
        ]);
        if let Some((_, (span, what))) = origins.iter().find(|(e, _)| *e == extra[0]) {
            parts = DiagParts { span: Some(*span), ..parts }.label(format!("{} performs {}", said(what), tick(&shown[0])));
        }
        Box::new(ShadowError::new(
            "effect",
            format!("the rules of a table can't perform effects, and those of {} perform {}", tick(&table), list(&ticks(&shown))),
            None,
            obj(&[("def", json!(table)), ("effects", json!(shown))]),
            parts,
        ))
    }

    /// Where each effect was first performed. Effect variables count for what they were solved to.
    fn effect_origins(&mut self) -> Vec<(String, (Span, String))> {
        let mut m: Vec<(String, (Span, String))> = Vec::new();
        let at = self.effect_at.clone();
        for (eff, span, via) in at {
            for e in self.expand_effects(std::slice::from_ref(&eff)) {
                if !m.iter().any(|(k, _)| *k == e) {
                    m.push((e, (span, via.clone())));
                }
            }
        }
        m
    }

    fn fresh_eff(&mut self) -> String {
        let v = format!("?{}", self.next_eff);
        self.next_eff += 1;
        v
    }

    /// An effect set with solved variables replaced by what they contain. Unsolved variables stand for nothing.
    fn expand_effects(&self, eff: &[String]) -> Vec<String> {
        let mut seen = HashSet::new();
        self.expand_seen(eff, &mut seen)
    }

    fn expand_seen(&self, eff: &[String], seen: &mut HashSet<String>) -> Vec<String> {
        let mut out: IndexSet<String> = IndexSet::new();
        for e in eff {
            if e.starts_with('?') {
                if !seen.insert(e.clone()) {
                    continue;
                }
                let inner: Vec<String> = self.eff_sol.get(e).map(|s| s.iter().cloned().collect()).unwrap_or_default();
                for x in self.expand_seen(&inner, seen) {
                    out.insert(x);
                }
            } else {
                out.insert(self.zonk_eff(e));
            }
        }
        let mut v: Vec<String> = out.into_iter().collect();
        sort_effects(&mut v);
        v
    }

    /// The effects a set holds so far, each as `open_eff` gives it.
    fn held(&self, eff: &[String]) -> IndexSet<String> {
        let mut out = IndexSet::new();
        for e in eff {
            match self.eff_sol.get(e) {
                Some(held) => out.extend(held.iter().map(|x| self.open_eff(x))),
                None if e.starts_with('?') => {}
                None => {
                    out.insert(self.open_eff(e));
                }
            }
        }
        out
    }

    /// A local effect atom with its solved types filled in and its effect variables kept: two that
    /// read the same stay the same whatever the variables hold in the end.
    fn open_eff(&self, e: &str) -> String {
        if !is_local_eff(e) {
            return e.to_string();
        }
        let (h, args) = parse_local_eff(e);
        let open = |eff: &[String]| eff.iter().map(|x| self.open_eff(x)).collect();
        local_eff(&h, Some(&args.iter().map(|a| self.fill(a, &open)).collect::<Vec<_>>()))
    }

    /// A local effect atom with what its type arguments were solved to so far.
    fn zonk_eff(&self, e: &str) -> String {
        if !is_local_eff(e) {
            return e.to_string();
        }
        let (h, args) = parse_local_eff(e);
        if args.is_empty() {
            return e.to_string();
        }
        let z: Vec<Type> = args.iter().map(|a| self.zonk_ro(a)).collect();
        local_eff(&h, Some(&z))
    }

    /// A local effect atom in `sub` is covered by an atom of the same effect in `sup` once their type arguments unify.
    fn covered_by_head(&mut self, e: &str, sup: &[String]) -> CR<bool> {
        if !is_local_eff(e) {
            return Ok(false);
        }
        let (h, args) = parse_local_eff(e);
        for o in sup {
            if !is_local_eff(o) {
                continue;
            }
            let (ph, pargs) = parse_local_eff(o);
            if ph != h || pargs.len() != args.len() {
                continue;
            }
            // A failed attempt leaves nothing behind.
            let before = (self.subst.clone(), self.eff_sol.clone(), self.deferred.len(), self.grown.len());
            let mut r = Ok(());
            for (a, b) in args.iter().zip(&pargs) {
                r = self.unify(a, b, 0);
                if r.is_err() {
                    break;
                }
            }
            match r {
                Ok(()) => return Ok(true),
                Err(CErr::Mismatch | CErr::Effect(_)) => {
                    (self.subst, self.eff_sol) = (before.0, before.1);
                    for d in self.deferred.drain(before.2..) {
                        self.flows.remove(&(d.sub, d.sup));
                    }
                    self.grown.truncate(before.3);
                }
                Err(e) => return Err(e),
            }
        }
        Ok(false)
    }

    /// The effects of `performed` that `declared` does not cover.
    fn uncovered(&mut self, performed: &[String], declared: &[String]) -> CR<Vec<String>> {
        let mut out: Vec<String> = Vec::new();
        for e in performed {
            if covers(declared, e) || self.covered_by_head(e, declared)? {
                continue;
            }
            out.push(e.clone());
        }
        let z: IndexSet<String> = out.iter().map(|e| self.zonk_eff(e)).collect();
        Ok(z.into_iter().collect())
    }

    pub fn show_effect(&self, e: &str) -> String {
        if is_eff_param(e) {
            let i = eff_param_index(e);
            return self.tnames.get(i).cloned().unwrap_or_else(|| format!("e{i}"));
        }
        if let Some((base, h)) = crate::core::origin_eff(e)
            && shadow_core::hash::is_hash_like(h)
        {
            return format!("{base}<{}>", self.env.type_name(h));
        }
        if let Some(n) = crate::core::table_eff(e).and_then(|made| self.env.table_called(made)) {
            return format!("Db<{n}>");
        }
        if is_local_eff(e) {
            let (h, args) = parse_local_eff(e);
            let a = if args.is_empty() { String::new() } else { format!("<{}>", args.iter().map(|a| self.show_ro(a)).collect::<Vec<_>>().join(", ")) };
            return format!("{}{a}", self.env.type_name(&h));
        }
        e.to_string()
    }

    /// The effects of a `handle` body that escape it: everything but the handled effect.
    fn escape(&mut self, inner: &Effs, handled: (String, Vec<Type>), effs: &mut Effs) -> CR<()> {
        let mut v: Option<String> = None;
        for x in inner {
            if x.starts_with('?') {
                let var = match &v {
                    Some(v) => v.clone(),
                    None => {
                        let nv = self.fresh_eff();
                        effs.insert(nv.clone());
                        v = Some(nv.clone());
                        nv
                    }
                };
                self.deferred.push(Deferred {
                    sub: x.clone(),
                    sup: vec![var],
                    found: Type::Unit,
                    expected: Type::Unit,
                    x: Expectation::new(None, "the handled body"),
                    at: self.at.clone(),
                    handled: Some(handled.clone()),
                });
                continue;
            }
            if !self.handles(x, &handled)? {
                effs.insert(x.clone());
            }
        }
        Ok(())
    }

    /// True if `e` is the handled effect; its type arguments must then agree with the handler's.
    fn handles(&mut self, e: &str, handled: &(String, Vec<Type>)) -> CR<bool> {
        if !is_local_eff(e) {
            return Ok(false);
        }
        let (h, args) = parse_local_eff(e);
        if h != handled.0 {
            return Ok(false);
        }
        for (i, a) in args.iter().enumerate() {
            let b = handled.1.get(i).cloned().unwrap_or(Type::Var { id: u32::MAX });
            let context = (named_of(&h, args.clone()), named_of(&h, handled.1.clone()), Expectation::new(None, "the handled body"));
            let saved = self.current.replace(context);
            let r = self.unify(a, &b, 0);
            self.current = saved;
            match r {
                Ok(()) => {}
                Err(CErr::Mismatch | CErr::Effect(_)) => {
                    let msg = format!(
                        "the body performs {}, but the handler handles {}",
                        tick(&self.show_effect(e)),
                        tick(&self.show_effect(&local_eff(&handled.0, Some(&handled.1))))
                    );
                    return Err(self.fail(
                        "S0302",
                        msg,
                        DiagParts::default()
                            .label("the effect's type arguments differ")
                            .note("one handler handles every use of its effect in the body, so they must agree"),
                        &[],
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(true)
    }

    /// Require effect set `sub` to be covered by `sup`. A concrete effect missing from `sup` goes into
    /// `sup`'s first variable; without one it is a mismatch. Variables in `sub` are checked again once solved.
    fn include(&mut self, sub: &[String], sup: &[String], ctx: Option<(Type, Type, Expectation)>) -> CR<()> {
        let mut sup_all = self.held(sup);
        let sup_var = sup.iter().find(|e| e.starts_with('?'));
        let mut missing: Vec<String> = Vec::new();
        for e in sub {
            if e.starts_with('?') {
                if sup.contains(e) || !self.flows.insert((e.clone(), sup.to_vec())) {
                    continue;
                }
                let (found, expected, x) = ctx.clone().unwrap_or((Type::Unit, Type::Unit, Expectation::new(None, "a function value")));
                self.deferred.push(Deferred { sub: e.clone(), sup: sup.to_vec(), found, expected, x, at: self.at.clone(), handled: None });
                continue;
            }
            let open = self.open_eff(e);
            if sup_all.contains(&open) {
                continue;
            }
            let all: Vec<String> = sup_all.iter().cloned().collect();
            if covers(&all, e) || self.covered_by_head(e, &all)? {
                continue;
            }
            if let Some(v) = sup_var {
                self.give_effect(v, e)?;
                sup_all.insert(open);
                continue;
            }
            missing.push(e.clone());
        }
        if !missing.is_empty() {
            let mut m: Vec<String> = missing.into_iter().collect::<IndexSet<_>>().into_iter().collect();
            sort_effects(&mut m);
            return Err(CErr::Effect(m));
        }
        Ok(())
    }

    /// Add an effect to a variable's set. An effect can't be held by a function inside its own
    /// type arguments: that type would never end.
    fn give_effect(&mut self, v: &str, e: &str) -> CR<()> {
        if self.effect_mentions(e, Sought::Effect(v), &mut HashSet::new()) {
            let shown = self.show_effect(e);
            return Err(self.infinite_type(&shown));
        }
        if self.eff_sol.entry(v.to_string()).or_default().insert(e.to_string()) {
            self.grown.push(v.to_string());
        }
        Ok(())
    }

    /// Settle the deferred inclusions: pass on what each effect variable holds until nothing
    /// moves, however many functions an effect goes through. An inclusion is looked at again only
    /// for the effects its variable got since. This always ends: effects are passed on and never
    /// made, so there are finitely many, and each inclusion takes each of them once.
    fn solve_effects(&mut self) -> CR<()> {
        // How many of its variable's effects each inclusion has passed on, and who waits for a variable.
        let mut passed: Vec<usize> = Vec::new();
        let mut waiting: HashMap<String, Vec<usize>> = HashMap::new();
        let mut due: BTreeSet<usize> = BTreeSet::new();
        let mut next = 0;
        // Every inclusion starts with all its variable has.
        self.grown.clear();
        loop {
            // Comparing the type arguments of two effects can defer more inclusions.
            for (i, d) in self.deferred.iter().enumerate().skip(passed.len()) {
                waiting.entry(d.sub.clone()).or_default().push(i);
                passed.push(0);
                due.insert(i);
            }
            // In the order they were written, from the first to the last and around again.
            let Some(i) = due.range(next..).next().or_else(|| due.first()).copied() else { return Ok(()) };
            due.remove(&i);
            next = i + 1;
            let d = self.deferred[i].clone();
            let mut new: Vec<String> = self.eff_sol.get(&d.sub).into_iter().flatten().skip(passed[i]).cloned().collect();
            passed[i] += new.len();
            sort_effects(&mut new);
            let saved = std::mem::replace(&mut self.at, d.at.clone());
            let r = self.pass_on(&d, new);
            self.at = saved;
            r?;
            for v in std::mem::take(&mut self.grown) {
                due.extend(waiting.get(&v).into_iter().flatten());
            }
        }
    }

    /// Check effects an inclusion's variable holds against the other side.
    fn pass_on(&mut self, d: &Deferred, effects: Vec<String>) -> CR<()> {
        let mut on = Vec::new();
        for e in effects {
            let handled = match &d.handled {
                Some(h) => self.handles(&e, h)?,
                None => false,
            };
            if !handled {
                on.push(e);
            }
        }
        self.current = Some((d.found.clone(), d.expected.clone(), d.x.clone()));
        let r = self.include(&on, &d.sup, None);
        self.current = None;
        match r {
            Err(CErr::Effect(extra)) => Err(self.effect_mismatch(&d.found, &d.expected, &extra, &d.x)),
            r => r,
        }
    }

    /// Keep a function type for `name_each_once` if effects may still come together in its sets.
    fn note_sets(&mut self, t: &Type, used: Option<&Expr>) {
        let mut any = false;
        each_set(t, &mut |set| any |= set.iter().any(|e| e.starts_with('?')) || set.iter().filter(|e| is_local_eff(e)).count() > 1);
        if !any {
            walk_type(t, &mut |x| any |= x.as_effects().is_some_and(|set| set.iter().any(|e| is_local_eff(e))));
        }
        if any {
            let used = used.map(|e| self.callee_name(e));
            for t in self.with_declared_sets(t) {
                self.sets.push(EffectSets { t, used: used.clone(), at: self.at.clone() });
            }
        }
    }

    /// `t`, and what the types in it that take effects are made of: a declaration such as `type
    /// Try<e> = { run: fn() -> Int / {Fail<Text>, e} }` names effects that come together with
    /// those it is given.
    fn with_declared_sets(&self, t: &Type) -> Vec<Type> {
        let mut all = vec![t.clone()];
        let mut next = 0;
        while let Some(t) = all.get(next).cloned() {
            next += 1;
            walk_type(&t, &mut |x| {
                let Type::Named { h, args: Some(args) } = x else { return };
                if h == "Table" || !args.iter().any(|a| a.as_effects().is_some()) {
                    return;
                }
                let Some(td) = self.env.type_def(h) else { return };
                for field in FieldTypes::of(&td, h, args).all() {
                    // A recursive type comes back to itself, or to ever larger ones.
                    if !all.contains(field) && all.len() < 200 && !regions::too_large(field) {
                        all.push(field.clone());
                    }
                }
            });
        }
        all
    }

    /// An effect set names each local effect once (S0333), also where a body performs an effect
    /// twice or a variable brings another in: a handler is found by its effect alone as the program
    /// runs, so two types under one name would let it take a value for one of another type.
    fn name_each_once(&mut self) -> CR<()> {
        let mut sets = std::mem::take(&mut self.sets);
        // A body can say where it performs each, so it goes first.
        sets.sort_by_key(|s| s.used.is_some());
        loop {
            let known = (self.subst.len(), self.deferred.len());
            for s in &sets {
                let mut each: Vec<Vec<String>> = Vec::new();
                each_set(&s.t, &mut |set| each.push(set.to_vec()));
                for set in each {
                    let local: Vec<String> = self.expand_effects(&set).into_iter().filter(|e| is_local_eff(e)).collect();
                    for (i, e) in local.iter().enumerate() {
                        if let Some(first) = local[..i].iter().find(|x| eff_head(x) == eff_head(e))
                            && !self.same_effect(first, e)?
                        {
                            return Err(self.named_twice(s, first, e));
                        }
                    }
                }
            }
            if (self.subst.len(), self.deferred.len()) == known && self.grown.is_empty() {
                return Ok(());
            }
            // Agreeing on a type can bring more effects together.
            self.solve_effects()?;
        }
    }

    /// Whether two uses of one local effect can have the same type arguments; then they do.
    fn same_effect(&mut self, a: &str, b: &str) -> CR<bool> {
        let (x, y) = (parse_local_eff(a).1, parse_local_eff(b).1);
        for (x, y) in x.iter().zip(&y) {
            match self.unify(x, y, 0) {
                Ok(()) => {}
                Err(CErr::Mismatch | CErr::Effect(_)) => return Ok(false),
                Err(e) => return Err(e),
            }
        }
        Ok(x.len() == y.len())
    }

    fn named_twice(&mut self, s: &EffectSets, a: &str, b: &str) -> CErr {
        let origins = self.effect_origins();
        let mut both = [a, b].map(|e| (origins.iter().find(|(x, _)| x == e).map(|(_, (span, _))| *span), tick(&self.show_effect(e))));
        // The later one is marked.
        let line = |at: Option<Span>| at.map(|s| (s.start.line, s.start.col));
        if s.used.is_none() && line(both[1].0) < line(both[0].0) {
            both.reverse();
        }
        let [(at_a, a), (at_b, b)] = both;
        let mut parts = DiagParts { span: s.at.as_deref().map(span_of_node), ..Default::default() };
        let mut notes = vec![ONE_TYPE_EACH.to_string()];
        let help = match &s.used {
            Some(name) => {
                parts = parts.label(format!("{} is given both here", tick(name)));
                notes.push(format!("here {} has type {}", tick(name), tick(&self.show(&s.t))));
                format!("handle {b} before it gets here, as in `match catch(fn() => ...) {{ ... }}`, or use one type for both, such as a variant")
            }
            None => {
                if let Some(span) = at_b {
                    parts = parts.span(span).label(format!("this performs {b}"));
                }
                if let Some(span) = at_a {
                    parts = parts.labels(vec![Label { span, message: format!("this performs {a}") }]);
                }
                "use one type for both, such as a variant with a constructor for each, or handle one of them before the other".into()
            }
        };
        self.fail("S0333", format!("{a} and {b} in one effect set"), parts.notes(notes).help(vec![Help::msg(help)]), &[])
    }

    /// Refuse a handler that nothing can reach (S0334): what a function that was passed in performs
    /// goes to its caller's handlers, unless its type names the effect.
    fn reach_handlers(&mut self) -> CR<()> {
        for h in std::mem::take(&mut self.handlers) {
            let Type::Fn { eff, .. } = self.resolve(&h.body) else { continue };
            let eff = self.expand_effects(&eff);
            let Some(p) = eff.iter().find(|e| is_eff_param(e)) else { continue };
            if eff.iter().any(|e| is_local_eff(e) && eff_head(e) == eff_head(&h.eff)) {
                continue;
            }
            let (p, example) = (self.show_effect(p), self.show_effect(&h.eff));
            let name = self.env.type_name(&parse_local_eff(&h.eff).0);
            return Err(self.fail(
                "S0334",
                if h.catch { "this `catch` can never catch anything".to_string() } else { format!("this handler of {} can never run", tick(&name)) },
                DiagParts { span: h.at.as_deref().map(span_of_node), ..Default::default() }
                    .label(format!("nothing in here performs {} for it: `{{{p}}}` goes past", tick(&name)))
                    .note(format!(
                        "`{p}` stands for effects that {} doesn't know, so they are its caller's: they go to the handlers around the call of {}, not to the ones inside",
                        tick(&self.def_name),
                        tick(&self.def_name)
                    ))
                    .help(vec![Help::msg(format!(
                        "to handle {} here, name it in the type of the function that performs it, as in `f: fn() -> Unit / {{{example}, {p}}}`",
                        tick(&name)
                    ))]),
                &[],
            ));
        }
        Ok(())
    }

    /// Refuse a local effect in a function that runs once the call it is given to has ended
    /// (S0337): no handler is around it then. Gives the effect parameters of this definition that
    /// are performed by one, which its callers are held to in turn.
    fn check_later(&mut self) -> CR<BTreeSet<u32>> {
        let mut params = BTreeSet::new();
        for l in std::mem::take(&mut self.later) {
            let Type::Fn { eff, .. } = self.resolve(&l.kept) else { continue };
            let eff = self.expand_effects(&eff);
            if let Some(e) = eff.iter().find(|e| is_local_eff(e)) {
                return Err(self.too_late(&l, e));
            }
            params.extend(eff.iter().filter(|e| is_eff_param(e)).map(|e| eff_param_index(e) as u32));
        }
        Ok(params)
    }

    fn too_late(&mut self, l: &Later, e: &str) -> CErr {
        let (name, shown) = (tick(&l.name), tick(&self.show_effect(e)));
        let at = l.at.as_deref().map(span_of_node);
        let from = self.effect_origins().into_iter().find(|(x, _)| x == e).map(|(_, (span, _))| span);
        let labels = from.filter(|s| Some(*s) != at).map(|span| Label { span, message: format!("this performs {shown}") });
        let fail = eff_head(e) == "Fail";
        self.fail(
            "S0337",
            format!("{name} runs a function that performs {shown} when nothing can handle it any more"),
            DiagParts { span: at, ..Default::default() }
                .label("what this is given runs after this call has ended")
                .labels(labels.into_iter().collect())
                .note(format!("{}, and by then a `catch` or `handle` around this call has ended", later::when(&l.name)))
                .help(vec![Help::msg(format!(
                    "handle {shown} inside the function that runs later, as in {}",
                    tick(if fail { "fn() => match catch(fn() => ...) { ... }" } else { "fn() => handle ... with ..." })
                ))]),
            &[],
        )
    }

    /// The error for a handler of a built-in effect around something that runs after it has ended
    /// (see `later`).
    fn outlived(&self, o: &Outlived) -> CErr {
        let (by, op, eff) = (tick(&o.by.name), tick(&o.op), effect_of_op(&o.op));
        let (whose, example) = match &o.whose {
            Some(f) => (format!("{} runs this under its handler of {}", tick(f), tick(&eff)), format!("fn() => {f}(...)")),
            None => (format!("the handler of {}", tick(&eff)), format!("fn() => handle ... with {eff} {{ ... }}")),
        };
        self.fail(
            "S0337",
            format!("{by} runs a function that can perform {op} when the handler around it has ended"),
            DiagParts { span: o.by.at, ..Default::default() }
                .label("a function that this leaves behind runs later")
                .labels(o.at.map(|span| Label { span, message: whose }).into_iter().collect())
                .note(format!("{}. By then {op} would go to the environment, as if there had been no handler", later::when(&o.by.name)))
                .help(vec![Help::msg(format!("put the handler inside the function that runs later, as in {}", tick(&example)))]),
            &[],
        )
    }

    /// The error for a built-in function that can only be called and is used as a value: what it
    /// keeps, a function's name or a reason, has to be written in the call.
    fn only_called(&self, name: &str) -> Option<CErr> {
        let (id, why, example) = match name {
            "Jobs.enqueue" | "Jobs.enqueueAt" | "Jobs.enqueueOnce" => {
                ("S0406", "a job is kept by its function's name, so the call has to name it", "fn(id) => Jobs.enqueue(users.sendWelcome, id)")
            }
            "Workflows.start" => {
                ("S0406", "a workflow is kept by its function's name, so the call has to name it", "fn(id) => Workflows.start(orders.fulfil, id)")
            }
            "Derived.of" => ("S0407", "a recipe is kept by its work's name, so the call has to name it", "fn(job) => Derived.of(image.coverWork, job)"),
            "Island.of" => (
                "S0409",
                "the browser's script is made from the functions that the call names, before anyone asks for the page",
                "fn(items) => Island.of(shopping.init, shopping.update, shopping.view, items)",
            ),
            "declassify" | "asPublic" => (
                "S0327",
                "the reason shows in review and in the effect evidence, so it has to be written in the call",
                "fn(token) => declassify(token, \"sign the webhook payload\")",
            ),
            _ => return None,
        };
        let parts =
            DiagParts::default().label("used as a value").note(why).help(vec![Help::msg(format!("pass a function that calls it, as in {}", tick(example)))]);
        Some(self.fail(id, format!("{} can only be called", tick(name)), parts, &[]))
    }

    /// Refuse a function with trait bounds where only its name is kept: the impls it is used with
    /// here would be lost.
    fn kept_by_name(&self, by: &str, id: &str, noun: &str, f: &Expr) -> CR<()> {
        let Some(bound) = self.wants.get(&key(f)).and_then(|w| w.items.first()) else { return Ok(()) };
        let bound = tick(&self.trait_name(&bound.trait_));
        let span = f.span.clone().or_else(|| self.at.clone());
        Err(self.fail(
            id,
            format!("{} needs a function without trait bounds", tick(by)),
            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                .label(format!("this one takes any type with {bound}"))
                .note(format!("a {noun} is kept by its function's name, so which impl of {bound} to run it with would be lost"))
                .help(vec![Help::msg("write a function for the type it is used with here that calls this one, and pass that by name")]),
            &[],
        ))
    }

    /// The rules of built-in functions that their signatures don't say. `workflow`: this
    /// definition runs in one.
    fn check_ruled(&mut self, workflow: bool) -> CR<()> {
        for r in std::mem::take(&mut self.ruled) {
            let Type::Fn { params, ret, eff } = self.zonk(&r.sig) else { continue };
            let at = |i: usize| r.args.get(i).cloned().flatten().or_else(|| r.at.clone());
            let kept = |t: &Type, kept: Kept| unkept(t, kept, &|h| self.env.type_def(h));
            match r.name.as_str() {
                "Secrets.hmac" | "Secrets.deriveHmac" => {
                    let Some(Type::Named { args: Some(a), .. }) = params.get(1) else { continue };
                    if matches!(&a[..], [Type::Text | Type::Var { .. }]) || matches!(&a[..], [Type::Named { h, .. }] if h == "Bytes") {
                        continue;
                    }
                    return Err(self.fail(
                        "S0302",
                        format!("{} takes a key of text or bytes", tick(&r.name)),
                        DiagParts { span: at(1).as_deref().map(span_of_node), ..Default::default() }
                            .label(format!("this is a {}", tick(&self.show(&params[1]))))
                            .help(vec![Help::msg("pass a `Secret<Text>` or a `Secret<Bytes>`")]),
                        &[],
                    ));
                }
                "Derived.of" => {
                    let output = if let Type::Named { args: Some(a), .. } = &*ret { a.first() } else { None };
                    for (what, t, i) in [("input", params.get(1), 1), ("output", output, 0)] {
                        let Some(bad) = t.and_then(|t| kept(t, Kept::Recipe)) else { continue };
                        return Err(self.fail(
                            "S0407",
                            format!("a recipe's {what} must be plain data"),
                            DiagParts { span: at(i).as_deref().map(span_of_node), ..Default::default() }
                                .label(format!("this holds {bad}"))
                                .note("a recipe's input is hashed into its key and its output is kept by that key, so both must be data: no functions, tables, requests or secrets")
                                .help(vec![Help::msg("pass the data the work needs, such as an asset, numbers and text, in a record")]),
                            &[],
                        ));
                    }
                }
                "Island.of" => {
                    let Some(input) = params.get(3) else { continue };
                    // The page shows all of it, so it is as if this code looked inside. std's own types hide nothing.
                    let opens = |may: &[String]| may.contains(&self.def_name) || !may.is_empty() && may.iter().all(|f| f.starts_with("shadowlang/std:"));
                    let Some(bad) = kept(input, Kept::Browser) else {
                        let (says, help) = match sealed(input, &opens, &|h| self.env.type_def(h)) {
                            None => continue,
                            Some(Sealed::Any) => {
                                ("this can be of any type".to_string(), "write the type that the input has here, instead of a type parameter".to_string())
                            }
                            Some(Sealed::Type(h)) => {
                                let name = self.env.type_name(&h);
                                (
                                    format!("this holds a {}, which is opaque", tick(&name)),
                                    format!("pass what the view shows of it, which a function that {} names can give", tick(&name)),
                                )
                            }
                        };
                        return Err(self.fail(
                            "S0409",
                            "an island's input is there for every reader to see",
                            DiagParts { span: at(3).as_deref().map(span_of_node), ..Default::default() }
                                .label(says)
                                .note("the whole input is written into the page, so an opaque type in it would show what is inside")
                                .help(vec![Help::msg(help)]),
                            &[],
                        ));
                    };
                    return Err(self.fail(
                        "S0409",
                        "an island's input must be plain data",
                        DiagParts { span: at(3).as_deref().map(span_of_node), ..Default::default() }
                            .label(format!("this holds {bad}"))
                            .note("the input is written into the page, for the reader's browser to start with")
                            .help(vec![Help::msg("pass the data that the view shows, such as numbers and text, in a record; for an asset, pass its address")]),
                        &[],
                    ));
                }
                "Field.attach" | "Field.attributes" => {
                    let Some(Type::Named { args: Some(field), .. }) = params.first() else { continue };
                    let attribute = if let Type::List { a } = &*ret { a } else { &params[1] };
                    self.check_attribute(attribute, &field[1], at(params.len() - 1))?;
                }
                name if carries(name) => {
                    let whose = if r.name.starts_with("Jobs.") {
                        "a job's argument"
                    } else if r.name == "Workflows.start" {
                        "a workflow's argument"
                    } else {
                        "a signal's value"
                    };
                    // What a workflow gives is kept with its run.
                    let gives = if let Some(Type::Fn { ret, .. }) = params.first().filter(|_| r.name == "Workflows.start") { Some(&**ret) } else { None };
                    for (whose, t, i) in [(whose, params.last(), params.len() - 1), ("a workflow's result", gives, 0)] {
                        let Some(bad) = t.and_then(|t| kept(t, Kept::Message)) else { continue };
                        let (note, help) = why_not_sent(&bad);
                        return Err(self.fail(
                            "S0406",
                            format!("{whose} must be plain data"),
                            DiagParts { span: at(i).as_deref().map(span_of_node), ..Default::default() }
                                .label(format!("{} holds {bad}", if i == 0 { "what this gives" } else { "this" }))
                                .note(note)
                                .help(vec![Help::msg(help)]),
                            &[],
                        ));
                    }
                }
                "Task.race" | "Task.timeout" if workflow => {
                    return Err(self.fail(
                        "S0336",
                        format!("{} can't run in a workflow", tick(&r.name)),
                        DiagParts { span: r.at.as_deref().map(span_of_node), ..Default::default() }
                            .label("what this gives depends on timing")
                            .note("`Durable` in the signature says that this runs in a workflow, which runs its code again after each wait and has to take the same path every time")
                            .help(vec![Help::msg("wait with `Durable.wait` and a time limit, or run the branches with `Durable.all`")]),
                        &[],
                    ));
                }
                _ => self.check_branches(&r, &eff)?,
            }
        }
        Ok(())
    }

    /// Refuse a `Task` call whose branches perform an effect that only a handler around the call
    /// could answer (S0336). An operation that never returns is fine: it ends the branch, and the
    /// call with it.
    fn check_branches(&mut self, r: &Ruled, eff: &[String]) -> CR<()> {
        for e in eff.iter().filter(|e| is_local_eff(e)) {
            let td = self.type_def(&parse_local_eff(e).0)?;
            let answers = |t: &Type| matches!(t, Type::Fn { ret, .. } if !matches!(**ret, Type::Never));
            if !td.record.iter().flatten().any(|(_, t)| answers(t)) {
                continue;
            }
            let shown = tick(&self.show_effect(e));
            let from = self.effect_origins().into_iter().find(|(x, _)| x == e).map(|(_, (span, _))| span);
            let call = r.at.as_deref().map(span_of_node);
            let labels = from.filter(|s| Some(*s) != call).map(|span| Label { span, message: format!("this performs {shown}") });
            return Err(self.fail(
                "S0336",
                format!("a branch of {} performs {shown} for a handler outside it", tick(&r.name)),
                DiagParts { span: call, ..Default::default() }
                    .label("its branches run at the same time")
                    .labels(labels.into_iter().collect())
                    .note("a handler around the call would answer the branches in an order that depends on timing, and so would the state it keeps")
                    .help(vec![Help::msg(format!("handle {shown} inside the branch, or perform it before the call and pass the answer in"))]),
                &[],
            ));
        }
        Ok(())
    }

    /// A definition whose own handlers must not see what the functions given to it perform can take
    /// them only where the runtime can tell them apart (S0335; see `regions`).
    fn keep_apart(&mut self, d: &TermDef) -> CR<()> {
        let env = self.env;
        let Some(edge) = regions::edge(d, &mut |e| env.term_sig(e).ok(), &mut |h| env.type_def(h)) else { return Ok(()) };
        let Type::Fn { params, ret, eff } = &d.sig else { return Ok(()) };
        let own = Type::Fn { params: vec![], ret: Box::new(Type::Unit), eff: eff.clone() };
        let spans = d.spans.as_deref();
        let places = params
            .iter()
            .enumerate()
            .map(|(i, p)| (p, spans.and_then(|s| s.params.as_ref()?.get(i).copied())))
            .chain([(&**ret, spans.map(|s| s.ret)), (&own, spans.and_then(|s| s.eff))]);
        for (t, span) in places {
            let Some(found) = regions::unreachable(t, &|h| env.type_def(h)) else { continue };
            let shown = match &found {
                regions::Unreachable::Effect(e) => self.show_effect(e),
                regions::Unreachable::Type(t) => self.show(t),
            };
            let name = tick(&self.def_name);
            let mut notes = vec!["it works for functions in parameters and results, and inside lists, options, records and variants".to_string()];
            if let Some(h) = &edge.handles {
                let h = tick(&self.env.type_name(h));
                notes.insert(
                    0,
                    format!("{name} handles {h} itself, and must leave it alone when a function given to it performs it without naming it in its type"),
                );
            }
            return Err(self.fail(
                "S0335",
                format!("a function inside {} can't be kept apart from the handlers of {name}", tick(&shown)),
                DiagParts { span, ..Default::default() }
                    .label("this holds a function that may perform more than its type names")
                    .notes(notes)
                    .help(vec![Help::msg("pass the function as a parameter of its own, or name the effects it performs instead of an effect variable")]),
                &[],
            ));
        }
        Ok(())
    }

    fn fail(&self, id: &str, msg: impl Into<String>, parts: DiagParts, extra: &[(&str, Value)]) -> CErr {
        let mut detail = obj(&[("def", json!(self.def_name))]);
        for (k, v) in extra {
            detail.insert(k.to_string(), v.clone());
        }
        let mut parts = parts.id(id);
        if parts.span.is_none() {
            parts.span = self.at.as_deref().map(span_of_node);
        }
        CErr::Diag(Box::new(ShadowError::new("type", msg, None, detail, parts)))
    }

    fn fresh(&mut self) -> Type {
        let t = Type::Var { id: self.next_var };
        self.next_var += 1;
        t
    }

    /// `t`, or what it was solved to if it is a variable.
    fn known<'a>(&'a self, mut t: &'a Type) -> &'a Type {
        self.look_at(1);
        while let Type::Var { id } = t
            && let Some(is) = self.subst.get(id)
        {
            self.look_at(1);
            t = is;
        }
        t
    }

    fn resolve(&self, t: &Type) -> Type {
        let t = self.known(t);
        self.look_at(parts_of(t));
        t.clone()
    }

    /// As `resolve`, for a type that is copied only if it is a variable.
    fn solved<'a>(&self, t: &'a Type) -> Cow<'a, Type> {
        self.look_at(1);
        if matches!(t, Type::Var { .. }) { Cow::Owned(self.resolve(t)) } else { Cow::Borrowed(t) }
    }

    /// Count what is looked at of a type, and stop where that is too much.
    fn look_at(&self, parts: u64) {
        let left = self.parts_left.get().checked_sub(parts);
        self.parts_left.set(left.unwrap_or_else(|| resume_unwind(Box::new(TooLarge(self.at.as_deref().map(span_of_node))))));
    }

    /// A type with its solved variables filled in. Its effects are those known so far: before
    /// `solve_effects`, use this to show or inspect a type, not to compare it with another.
    pub fn zonk_ro(&self, t: &Type) -> Type {
        self.fill(t, &|eff| self.expand_effects(eff))
    }

    /// A type with its solved type variables filled in, and the effects of its functions as `effects` gives them.
    fn fill(&self, t: &Type, effects: &dyn Fn(&[String]) -> Vec<String>) -> Type {
        let go = |t: &Type| self.fill(t, effects);
        match self.known(t) {
            Type::List { a } => Type::List { a: Box::new(go(a)) },
            Type::Option { a } => Type::Option { a: Box::new(go(a)) },
            Type::Fn { params, ret, eff } => Type::Fn { params: params.iter().map(go).collect(), ret: Box::new(go(ret)), eff: effects(eff) },
            Type::Named { h, args: Some(args) } if !args.is_empty() => {
                let mut args: Vec<Type> = args.iter().map(go).collect();
                // `Table<k, r, {Db}>` is written `Table<k, r>`.
                if h == "Table" && args.get(2).and_then(Type::as_effects).is_some_and(|eff| eff == ["Db"]) {
                    args.truncate(2);
                }
                Type::Named { h: h.clone(), args: Some(args) }
            }
            t => t.clone(),
        }
    }

    fn zonk(&self, t: &Type) -> Type {
        self.zonk_ro(t)
    }

    pub fn show_ro(&self, t: &Type) -> String {
        match self.zonk_ro(t) {
            Type::List { a } => format!("List<{}>", self.show_ro(&a)),
            Type::Option { a } => format!("Option<{}>", self.show_ro(&a)),
            // `Router<Unit>` is written bare, as a signature says it, and so is a router that
            // fits under any guard.
            Type::Named { h, args: Some(a) } if (h == "Router" || h == "Route") && matches!(a[..], [Type::Unit | Type::Var { .. }]) => h,
            // Any table, as long as it isn't known which.
            Type::Named { h, args: Some(mut a) } if h == "Table" && a.get(2).and_then(Type::as_effects).is_some_and(|eff| eff.is_empty()) => {
                a.truncate(2);
                self.show_ro(&Type::Named { h, args: Some(a) })
            }
            Type::Named { h, args } => format!(
                "{}{}",
                self.env.type_name(&h),
                match args {
                    Some(a) if !a.is_empty() => format!("<{}>", a.iter().map(|x| self.show_ro(x)).collect::<Vec<_>>().join(", ")),
                    _ => String::new(),
                }
            ),
            Type::Fn { ret, eff, .. } if ret.is_effects_mark() => format!("{{{}}}", eff.iter().map(|e| self.show_effect(e)).collect::<Vec<_>>().join(", ")),
            Type::Fn { params, ret, eff } => format!(
                "fn({}) -> {}{}",
                params.iter().map(|p| self.show_ro(p)).collect::<Vec<_>>().join(", "),
                self.show_ro(&ret),
                if eff.is_empty() { String::new() } else { format!(" / {{{}}}", eff.iter().map(|e| self.show_effect(e)).collect::<Vec<_>>().join(", ")) }
            ),
            Type::Param { i } => self.tnames.get(i as usize).cloned().unwrap_or_else(|| format!("t{i}")),
            Type::Var { .. } => "_".into(),
            Type::Gen { n } => n,
            t => type_tag(&t).to_string(),
        }
    }

    fn show(&self, t: &Type) -> String {
        self.show_ro(t)
    }

    /// The code of a field's default, if it has one that code can write down. `fields` are those of
    /// `td`, with its arguments in them.
    fn default_in_code(&self, td: &TypeDef, fields: &[(String, Type)], field: &str) -> Option<String> {
        let (_, t) = fields.iter().find(|(f, _)| f == field)?;
        let code = defaults::in_code(td.defaults.as_ref()?.get(field)?, t, &|h| self.env.type_def(h))?;
        Some(print_part(&code, &[], "", &Called(self.env)))
    }

    /// Is this type or effect variable inside `t`, also in the effects of a function in it
    /// (`fn() -> Unit / {Put<a>}`)?
    fn mentions(&self, t: &Type, x: Sought, seen: &mut HashSet<String>) -> bool {
        match self.known(t) {
            Type::Var { id } => matches!(x, Sought::Type(i) if i == *id),
            Type::List { a } | Type::Option { a } => self.mentions(a, x, seen),
            Type::Fn { params, ret, eff } => {
                params.iter().any(|p| self.mentions(p, x, seen)) || self.mentions(ret, x, seen) || eff.iter().any(|e| self.effect_mentions(e, x, seen))
            }
            Type::Named { args, .. } => args.iter().flatten().any(|a| self.mentions(a, x, seen)),
            _ => false,
        }
    }

    /// As `mentions`, for an effect: its type arguments, and what a variable holds. `seen` keeps
    /// the variables already looked into.
    fn effect_mentions(&self, e: &str, x: Sought, seen: &mut HashSet<String>) -> bool {
        if e.starts_with('?') {
            return matches!(x, Sought::Effect(v) if v == e)
                || (seen.insert(e.to_string()) && self.eff_sol.get(e).into_iter().flatten().any(|held| self.effect_mentions(held, x, seen)));
        }
        is_local_eff(e) && parse_local_eff(e).1.iter().any(|a| self.mentions(a, x, seen))
    }

    fn infinite_type(&self, shown: &str) -> CErr {
        self.fail("S0309", "infinite type", DiagParts::default().label(format!("this would have to contain itself: {}", tick(shown))), &[])
    }

    /// What `fn(a, b) => a < b` compares is numbers, where nothing says otherwise.
    fn settle_orders(&mut self) {
        let compared = self.wants.values().filter(|w| compares_order(&w.via)).flat_map(|w| &w.items);
        let open: Vec<u32> = compared.filter_map(|it| if let Type::Var { id } = self.zonk_ro(&it.ty) { Some(id) } else { None }).collect();
        for id in open {
            self.subst.entry(id).or_insert(Type::Int);
        }
    }

    /// Unify a found type `x` with an expected type `y`. Effects are checked by inclusion.
    /// `pol` is the variance: 1 where `x` flows into `y`, -1 under a function parameter, 0 both ways.
    fn unify(&mut self, x: &Type, y: &Type, pol: i8) -> CR<()> {
        let (a, b) = (self.solved(x), self.solved(y));
        if let (Type::Var { id: i }, Type::Var { id: j }) = (&*a, &*b)
            && i == j
        {
            return Ok(());
        }
        if let Type::Var { id } = *a {
            if self.mentions(&b, Sought::Type(id), &mut HashSet::new()) {
                let shown = self.show(&b);
                return Err(self.infinite_type(&shown));
            }
            self.subst.insert(id, b.into_owned());
            return Ok(());
        }
        if matches!(*b, Type::Var { .. }) {
            return self.unify(&b, &a, flip(pol));
        }
        // Never has no values, so it flows anywhere.
        if (matches!(*a, Type::Never) && pol == 1) || (matches!(*b, Type::Never) && pol == -1) {
            return Ok(());
        }
        if type_tag(&a) != type_tag(&b) {
            return Err(CErr::Mismatch);
        }
        match (&*a, &*b) {
            (Type::List { a: x }, Type::List { a: y }) | (Type::Option { a: x }, Type::Option { a: y }) => return self.unify(x, y, pol),
            (Type::Named { h: ha, args: aa }, Type::Named { h: hb, args: ba }) => {
                if !same_type(ha, hb) {
                    return Err(CErr::Mismatch);
                }
                // Type arguments are invariant; Html and Attribute only produce their messages, so theirs are covariant.
                let (aa, ba) = (aa.as_deref().unwrap_or_default(), ba.as_deref().unwrap_or_default());
                // A table fits where one whose functions may perform more is expected.
                if let (Some(ea), Some(eb)) = (table_effects(&a), table_effects(&b)) {
                    for (x, y) in aa.iter().zip(ba).take(2) {
                        self.unify(x, y, 0)?;
                    }
                    return self.effects_flow(&ea, &eb, pol);
                }
                if aa.len() != ba.len() {
                    return Err(CErr::Mismatch);
                }
                let co = ha == "Html" || ha == "Attribute";
                for (x, y) in aa.iter().zip(ba) {
                    self.unify(x, y, if co { pol } else { 0 })?;
                }
            }
            (Type::Param { i }, Type::Param { i: j }) if i != j => return Err(CErr::Mismatch),
            (Type::Fn { params: pa, ret: ra, eff: ea }, Type::Fn { params: pb, ret: rb, eff: eb }) => {
                if pa.len() != pb.len() {
                    return Err(CErr::Mismatch);
                }
                for (p, q) in pa.iter().zip(pb) {
                    self.unify(p, q, flip(pol))?;
                }
                self.unify(ra, rb, pol)?;
                self.effects_flow(ea, eb, pol)?;
            }
            _ => {}
        }
        Ok(())
    }

    /// Check effect inclusion for a function type in position `pol`.
    fn effects_flow(&mut self, found: &[String], expected: &[String], pol: i8) -> CR<()> {
        if pol != -1 {
            self.include(found, expected, self.current.clone())?;
        }
        if pol != 1 {
            self.include(expected, found, self.current.clone())?;
        }
        Ok(())
    }

    /// Unify a found type with an expected one, or report a mismatch at the node that produced it.
    fn expect(&mut self, found: &Type, expected: &Type, x: Expectation) -> CR<()> {
        let saved = self.current.take();
        self.current = Some((found.clone(), expected.clone(), x.clone()));
        let r = self.unify(found, expected, if x.both_ways { 0 } else { 1 });
        let out = match r {
            Ok(()) => Ok(()),
            Err(CErr::Diag(d)) => Err(CErr::Diag(d)),
            Err(CErr::Effect(extra)) => Err(self.effect_mismatch(found, expected, &extra, &x)),
            Err(CErr::Mismatch) => Err(self.mismatch(self.zonk(found), self.zonk(expected), x)),
        };
        self.current = saved;
        out
    }

    /// A value that is a `found`, where an `expected` is wanted (S0302).
    fn mismatch(&self, mut found: Type, mut expected: Type, mut x: Expectation) -> CErr {
        let (f, exp) = (self.show(&found), self.show(&expected));
        let because = x.because.as_ref().and_then(|b| b(&exp));
        // `Some("a")` for an `Option<Int>` is about the `"a"`.
        let within = self.part_of(&x, &expected);
        let mut notes = vec![];
        if let Some(part) = within {
            if because.is_none() {
                notes.push(format!("in {}: expected {}, found {}", x.what, tick(&exp), tick(&f)));
            }
            (found, expected) = (self.zonk(&part.found), self.zonk(&part.expected));
            x = Expectation { node: Some(part.at), op: None, op_args: None, ..x };
        }
        let (f, exp) = (self.show(&found), self.show(&expected));
        let span = x.node.clone().or_else(|| self.at.clone());
        let (help, more) = self.mismatch_help(&found, &expected, span.as_deref(), &x);
        notes.extend(more);
        if span.is_none() {
            notes.push(format!("in {} of {}", x.what, tick(&self.def_name)));
        }
        CErr::Diag(Box::new(ShadowError::new(
            "type",
            "mismatched types",
            None,
            obj(&[("def", json!(self.def_name)), ("expected", json!(exp)), ("found", json!(f))]),
            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                .id("S0302")
                .label(format!("expected {}, found {}", tick(&exp), tick(&f)))
                .labels(because.into_iter().collect())
                .notes(notes)
                .help(help),
        )))
    }

    /// A function value that performs more effects than its destination allows (S0403).
    fn effect_mismatch(&self, found: &Type, expected: &Type, extra: &[String], x: &Expectation) -> CErr {
        let f = self.show(found);
        let exp = self.show(expected);
        let span = x.node.clone().or_else(|| self.at.clone());
        let extra: Vec<String> = extra.iter().map(|e| self.show_effect(e)).collect();
        let ex = list(&ticks(&extra));
        if x.both_ways || !matches!((self.resolve(found), self.resolve(expected)), (Type::Fn { .. }, Type::Fn { .. })) {
            return self.effect_arguments_differ(f, exp, extra, span, x);
        }
        CErr::Diag(Box::new(ShadowError::new(
            "effect",
            format!("a function that performs {ex} is used where {} is expected", tick(&exp)),
            None,
            obj(&[("def", json!(self.def_name)), ("expected", json!(exp)), ("found", json!(f)), ("missing", json!(extra))]),
            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                .id("S0403")
                .label(format!("this performs {ex}"))
                .notes(vec![
                    format!("in {}: expected {}, found {}", x.what, tick(&exp), tick(&f)),
                    "a function's effects are part of its type, so passing it on cannot hide them from the signature that runs it".into(),
                ])
                .help(vec![Help::msg(format!(
                    "allow {} in the expected function type, as in {}, and declare {} where the function is called",
                    if extra.len() > 1 { "these effects" } else { "this effect" },
                    tick(&format!("fn(..) -> .. / {{{}}}", extra.join(", "))),
                    if extra.len() > 1 { "them" } else { "it" }
                ))]),
        )))
    }

    /// As `effect_mismatch`, for the effects that a type which is no function type has as an
    /// argument, or somewhere inside, and for two types that have to fit both ways.
    fn effect_arguments_differ(&self, f: String, exp: String, extra: Vec<String>, span: Option<Arc<NodeSpan>>, x: &Expectation) -> CErr {
        CErr::Diag(Box::new(ShadowError::new(
            "effect",
            "the effects of these types differ",
            None,
            obj(&[("def", json!(self.def_name)), ("expected", json!(exp)), ("found", json!(f)), ("missing", json!(extra))]),
            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                .id("S0403")
                .label(format!("expected {}, found {}", tick(&exp), tick(&f)))
                .notes(vec![
                    format!("in {}: only one of the two names {}", x.what, list(&ticks(&extra))),
                    "what a function in a value may perform is part of the value's type, and so is what it takes to work on a table".into(),
                ])
                .help(vec![Help::msg(
                    "name the same effects in both, or take a value with any effects, with a parameter: `fn send<e>(s: Setup<{e}>): Unit / {e}`",
                )]),
        )))
    }

    /// Conversions and habits worth suggesting for a found/expected pair.
    fn mismatch_help(&self, found: &Type, expected: &Type, span: Option<&NodeSpan>, x: &Expectation) -> (Vec<Help>, Vec<String>) {
        let mut help = vec![];
        let mut notes = vec![];
        if x.no_value {
            return (help, notes);
        }
        let wrap = |before: &str, after: &str| self.around(x, before, after, false);
        let fix = |m: &str, edits: Option<Vec<Edit>>, a: Applicability| Help { message: m.into(), edits, applicability: Some(a) };
        let f = self.show(found);
        let e = self.show(expected);
        let op = x.op.as_deref();
        if matches!(expected, Type::Named { h, .. } if h == "TableRule")
            && let Some(k) = head_key(found)
            && self.env.impl_for("FieldAttribute", &k).is_some()
        {
            help.push(Help::msg(format!("{} says something about a field: write it before one, in the type of the rows", tick(&f))));
            return (help, notes);
        }
        if let Some(instead) = self.with_its_events(found, expected) {
            help.push(instead);
            return (help, notes);
        }
        // Router<c>: a handler or routers under the wrong guard, or none.
        if x.what.starts_with("the value a guard passes on")
            || x.what.starts_with("the routes under this guard")
            || x.what.starts_with("the value an outer guard")
        {
            notes.push(format!("in {}", x.what));
        }
        let ctx = |t: &Type| match t {
            Type::Named { h, args: Some(a) } if (h == "Router" || h == "Route") && a.len() == 1 && !matches!(a[0], Type::Var { .. }) => {
                Some((h.clone(), a[0].clone()))
            }
            _ => None,
        };
        if let (Some((fh, fc)), Some((eh, ec))) = (ctx(found), ctx(expected))
            && fh == eh
        {
            if let Some((instead, note)) = self.of_a_trait(&fc) {
                help.push(instead);
                notes.push(note);
                return (help, notes);
            }
            let (fs, es) = (self.show(&fc), self.show(&ec));
            if matches!(ec, Type::Unit) {
                notes.push(format!(
                    "{} holds routes whose handlers take a {} first, which a guard passes on, and no guard is in front of them here",
                    tick(&f),
                    tick(&fs)
                ));
                if matches!(fc, Type::Text | Type::Int) {
                    help.push(meant::part_of_path(&fs));
                }
                help.push(Help::msg(format!(
                    "put them under a guard that passes on {}: `Route.with(guard, routes)` with `fn guard(req: Request): Result<{fs}, HttpError>`",
                    tick(&fs)
                )));
            } else if matches!(fc, Type::Unit) {
                notes.push(format!("a guard here passes on {}, so the routes under it are a {}", tick(&es), tick(&e)));
            } else {
                notes.push(format!("these routes take a {} first, but the guard in front of them passes on {}", tick(&fs), tick(&es)));
            }
            return (help, notes);
        }
        if matches!(op, Some("+" | "-" | "*" | "/" | "%")) {
            let op = op.unwrap();
            notes.push(format!("{} works on {} values", tick(op), tick("Int")));
            if op == "+" && f == "Text" {
                let all_text = x.op_args.iter().flatten().all(|t| ["Text", "_"].contains(&self.show(t).as_str()));
                let parent = self.at.as_ref().and_then(|a| a.op);
                if all_text {
                    help.push(fix("join text with `++`", parent.map(|p| vec![Edit { span: p, text: "++".into() }]), Applicability::Machine));
                } else {
                    help.push(Help::msg("to build text, convert the number and join with `++`, as in `Int.toText(n) ++ \" items\"`"));
                }
                return (help, notes);
            }
        }
        if op == Some("++") {
            let lists = [found, expected].iter().any(|t| matches!(t, Type::List { .. }));
            notes.push(if lists { "`++` joins two lists, or two `Text` values" } else { "`++` joins two `Text` values" }.into());
        }
        let order = op.is_some_and(compares_order);
        if let Some(op) = op.filter(|op| order || matches!(*op, "==" | "!=")) {
            notes.push(format!("{} compares two values of the same type", tick(op)));
        }
        if matches!(op, Some("&&" | "||" | "!")) {
            notes.push(format!("{} works on {} values", tick(op.unwrap()), tick("Bool")));
        }
        if x.what == "the condition" && f == "Int" {
            notes.push("conditions must be `Bool`; compare explicitly, as in `n != 0`".into());
        }
        if let Some(h) = self.in_an_option(found, expected, x.node.as_deref()).or_else(|| self.by_its_place(found, expected, x)) {
            return (vec![h], notes);
        }
        if e == "Text" && f == "Int" {
            help.push(fix("convert the number to text", wrap("Int.toText(", ")"), Applicability::Maybe));
        } else if e == "Int" && f == "Text" && !self.is_written(x) {
            help.push(fix(
                "parse the text, with a fallback for text that is not a number",
                wrap("Option.withDefault(Text.toInt(", "), 0)"),
                Applicability::Maybe,
            ));
        } else if matches!(expected, Type::Option { a } if self.show(a) == f) {
            // `None` comes before every `Some`, which is seldom what `limit < 3` is to ask.
            help.push(if order {
                Help::msg("give the left side a value for `None` first, as in `Option.withDefault(limit, 0) < 3`")
            } else {
                fix("wrap the value in `Some`", wrap("Some(", ")"), Applicability::Maybe)
            });
        } else if matches!(found, Type::Option { a } if self.show(a) == e) {
            help.push(fix("give a value for `None`", wrap("Option.withDefault(", ", ?default)"), Applicability::Placeholder));
            notes.push("or handle both cases: `match value { Some(v) => v, None => ... }`".into());
        } else if matches!(expected, Type::List { a } if self.show(a) == f) {
            help.push(fix("make a one-item list", wrap("[", "]"), Applicability::Maybe));
        } else if matches!(found, Type::Fn { params, ret, .. } if params.is_empty() && self.show(ret) == e) {
            help.push(self.not_the_function(x).unwrap_or_else(|| fix("call the function", wrap("", "()"), Applicability::Maybe)));
        } else if f == "Unit" && span.is_some_and(|s| s.semi) && self.drops_a_value(x) {
            help.push(fix(
                "remove this `;` to return the value of the expression before it",
                Some(vec![Edit { span: span_of_node(span.unwrap()), text: String::new() }]),
                Applicability::Maybe,
            ));
        } else if let Some((h, note)) = self.conversion(found, expected, x) {
            help.push(h);
            notes.extend(note);
        } else if let Some(h) = self.after_the_last(expected, x) {
            help.push(h);
        } else if let Some(span) = self.empty_block(x) {
            let edits = Some(vec![Edit { span, text: "{ ?todo }".into() }]);
            help.push(fix("the block is empty: write what it gives, or a typed hole to keep going", edits, Applicability::Placeholder));
        } else {
            help.extend(self.in_other_places(found, expected, x));
        }
        (help, notes)
    }

    /// Fresh type and effect variables for a callee's type and effect parameters.
    fn instantiate(&mut self, t: &Type, m: &mut HashMap<String, Type>, em: &mut HashMap<String, String>) -> Type {
        self.look_at(1);
        match t {
            t if t.is_effects_mark() => t.clone(),
            Type::Gen { n } => self.param_var(m, &format!("g:{n}")),
            Type::Param { i } => self.param_var(m, &format!("p:{i}")),
            Type::List { a } => Type::List { a: Box::new(self.instantiate(a, m, em)) },
            Type::Option { a } => Type::Option { a: Box::new(self.instantiate(a, m, em)) },
            Type::Named { h, args: Some(args) } if !args.is_empty() => {
                Type::Named { h: h.clone(), args: Some(args.iter().map(|a| self.instantiate(a, m, em)).collect()) }
            }
            Type::Fn { params, ret, eff } => {
                let mut ne = Vec::new();
                for e in eff {
                    if is_local_eff(e) {
                        let (h, args) = parse_local_eff(e);
                        if args.is_empty() {
                            ne.push(e.clone());
                        } else {
                            let a: Vec<Type> = args.iter().map(|a| self.instantiate(a, m, em)).collect();
                            ne.push(local_eff(&h, Some(&a)));
                        }
                        continue;
                    }
                    if !is_eff_param(e) {
                        ne.push(e.clone());
                        continue;
                    }
                    if !em.contains_key(e) {
                        let v = self.fresh_eff();
                        em.insert(e.clone(), v);
                    }
                    ne.push(em[e].clone());
                }
                Type::Fn { params: params.iter().map(|p| self.instantiate(p, m, em)).collect(), ret: Box::new(self.instantiate(ret, m, em)), eff: ne }
            }
            t => t.clone(),
        }
    }

    fn inst(&mut self, t: &Type, m: &mut HashMap<String, Type>) -> Type {
        self.instantiate(t, m, &mut HashMap::new())
    }

    /// Fresh type arguments for a generic user type, and its declaration.
    fn inst_type(&mut self, h: &str) -> CR<(Arc<TypeDef>, Vec<Type>)> {
        let td = self.type_def(h)?;
        let args = effect_params(&td).into_iter().map(|effects| if effects { Type::of_effects(vec![self.fresh_eff()]) } else { self.fresh() }).collect();
        Ok((td, args))
    }

    /// A field's type, as `field_type` gives it, where a value of it is read or given: effects that
    /// the declaration names and those of a type argument can come together there.
    fn field_used(&mut self, t: &Type, h: &str, args: &[Type]) -> Type {
        let t = self.field_type(t, h, args);
        if args.iter().any(|a| a.as_effects().is_some()) {
            self.note_sets(&t, None);
        }
        t
    }

    /// A field type of type `h` with arguments `args`.
    fn field_type(&self, t: &Type, h: &str, args: &[Type]) -> Type {
        subst_params(&unself(t, h), args)
    }

    fn type_def(&self, h: &str) -> CR<Arc<TypeDef>> {
        if let Some(t) = builtin_typedef(h) {
            return Ok(t.clone());
        }
        let td = self.env.type_def(h).ok_or_else(|| CErr::Diag(Box::new(ShadowError::simple("missing", format!("internal: type {h} is not loaded")))))?;
        if !self.opened.borrow().contains(h) {
            if let Some(bad) = misfit_in(&td, &|h| self.env.type_def(h)) {
                return Err(self.no_fit(&bad, Some(&self.env.type_name(h))));
            }
            self.opened.borrow_mut().insert(h.to_string());
        }
        Ok(td)
    }

    /// The error of a type that doesn't fit what it names any more: one that the code says, or one
    /// that `of` says, which the code uses.
    fn no_fit(&self, bad: &Misfit, of: Option<&str>) -> CErr {
        let why = bad.says(&self.env.type_name(&bad.of));
        let Some(of) = of.map(tick) else { return self.fail(bad.id(), why, DiagParts::default(), &[]) };
        let parts = DiagParts::default().label(format!("this uses {of}")).help(vec![Help::msg(format!("change {of} first"))]);
        self.fail(bad.id(), format!("{of} doesn't fit what it names: {why}"), parts, &[])
    }

    /// Only the definitions an opaque type names may see its representation (S0326).
    fn see_inside(&self, h: &str, td: &TypeDef, what: &str, span: Option<Arc<NodeSpan>>) -> CR<()> {
        let Some(opaque) = &td.opaque else { return Ok(()) };
        if opaque.contains(&self.def_name) {
            return Ok(());
        }
        let name = self.env.type_name(h);
        // A library's type names its functions as `acme/mail:Email.of`, or only the library.
        let library = opaque.iter().find_map(|f| f.split_once(':')).map(|(lib, _)| tick(lib));
        let who = match &library {
            _ if opaque.is_empty() => "nothing may".to_string(),
            Some(lib) if opaque.iter().all(|f| f.ends_with(':')) => format!("only the library {lib} may"),
            _ => format!("only {} may", list(&ticks(opaque))),
        };
        let help = if builtin_typedef(h).is_some() {
            vec![]
        } else if let Some(lib) = library {
            vec![Help::msg(format!("{} belongs to the library {lib}: use the functions it exports to build or read it", tick(&name)))]
        } else {
            let mut all = opaque.clone();
            all.push(self.def_name.clone());
            vec![Help::msg(format!(
                "to let {} see inside, add it to the type: {}",
                tick(&self.def_name),
                tick(&format!("opaque type {name} = ... for {}", all.join(", ")))
            ))]
        };
        let span = span.or_else(|| self.at.clone());
        Err(self.fail(
            "S0326",
            format!("{} is opaque: {who} {what} it", tick(&name)),
            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                .label(format!("{} cannot {what} a {}", tick(&self.def_name), tick(&name)))
                .notes(if h == "Secret" {
                    vec![SECRET_NOTE.into()]
                } else if SEALED.contains(&h) {
                    vec![sealed_note(h)]
                } else {
                    vec![format!("pass {} values whole, or call one of the definitions the type names", tick(&name))]
                })
                .help(help),
            &[],
        ))
    }

    /// Check the field paths whose record type is known by now. `last`: at the end of the
    /// definition, when a path whose record type is still unknown is an error.
    fn check_paths(&mut self, last: bool) -> CR<()> {
        let pending = std::mem::take(&mut self.paths);
        for (i, p) in pending.iter().enumerate() {
            let r = self.resolve(&p.r);
            if matches!(r, Type::Var { .. }) {
                if !last {
                    self.paths.push(p.clone());
                    continue;
                }
                self.paths.extend(pending[i + 1..].iter().cloned());
                if let Some(e) = self.rule_before_a_field() {
                    return Err(e);
                }
                let path: String = p.names.iter().map(|n| format!(".{n}")).collect();
                let span = p.at.clone().or_else(|| self.at.clone());
                return Err(self.fail(
                    "S0308",
                    format!("cannot tell which record {} is a path into", tick(&path)),
                    DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }.label("the checker cannot tell the record type here").help(vec![Help::msg(format!(
                        "pass the path where its record type is known, as in `Field.get({path}, todo)`, or annotate a binding: `let f: Field<Todo, Bool> = {path};`"
                    ))]),
                    &[],
                ));
            }
            let saved = self.at.clone();
            self.at = p.at.clone();
            let found = self.walk_path(&r, &p.names);
            let r = match found {
                Ok(ft) => {
                    let path: String = p.names.iter().map(|n| format!(".{n}")).collect();
                    // `Field.set` puts what has the path's type in the field, so that has to fit there too.
                    self.expect(
                        &ft,
                        &p.t,
                        Expectation { no_value: true, both_ways: !p.getter, ..Expectation::new(None, format!("the field path {}", tick(&path))) },
                    )
                }
                Err(e) => Err(e),
            };
            self.at = saved;
            if let Err(e) = r {
                self.paths.extend(pending[i + 1..].iter().cloned());
                return Err(e);
            }
        }
        Ok(())
    }

    /// The type at the end of a field path from a record type, or the error for the first step that has no such field.
    fn walk_path(&mut self, r: &Type, names: &[String]) -> CR<Type> {
        let mut cur = r.clone();
        for (i, name) in names.iter().enumerate() {
            let rt = self.resolve(&cur);
            let so_far: String = names[..i].iter().map(|n| format!(".{n}")).collect();
            let Type::Named { h, args } = &rt else {
                let shown = self.show(&rt);
                let note = if i == 0 {
                    format!("a field path starts from a record type, and this one starts from {}", tick(&shown))
                } else {
                    format!("{} is a {}", tick(&so_far), tick(&shown))
                };
                return Err(self.fail(
                    "S0303",
                    format!("{} has no fields", tick(&shown)),
                    DiagParts::default().label(format!("cannot take {} from a {}", tick(&format!(".{name}")), tick(&shown))).notes(vec![note]),
                    &[],
                ));
            };
            let td = self.type_def(h)?;
            self.see_inside(h, &td, "read the fields of", None)?;
            let Some(ft) = td.record.iter().flatten().find(|(n, _)| n == name).map(|(_, t)| t.clone()) else {
                let fields: Vec<String> = td.record.iter().flatten().map(|(n, _)| n.clone()).collect();
                let s = suggest(name, &fields);
                return Err(self.fail(
                    "S0303",
                    format!("{} has no field {}", tick(&self.env.type_name(h)), tick(name)),
                    DiagParts::default()
                        .label(format!("unknown field {}", tick(&format!(".{name}"))))
                        .notes(if fields.is_empty() {
                            vec![format!("{} is a variant type; a field path names record fields only", tick(&self.env.type_name(h)))]
                        } else {
                            vec![format!("{} has fields {}", tick(&self.env.type_name(h)), list(&ticks(&fields)))]
                        })
                        .help(if s.is_empty() {
                            vec![]
                        } else {
                            vec![Help::msg(format!("a field with a similar name exists: {}", tick(&format!(".{}", s[0]))))]
                        }),
                    &[],
                ));
            };
            cur = self.field_used(&ft, h, args.as_deref().unwrap_or_default());
        }
        Ok(cur)
    }

    fn infer(&mut self, e: &Expr, locals: &[Type], effs: &mut Effs) -> CR<Type> {
        let saved = self.at.clone();
        if let Some(s) = &e.span {
            self.at = Some(s.clone());
        }
        self.parts_left.update(|left| left + PARTS_EACH);
        let r = self.infer_inner(e, locals, effs);
        self.at = saved;
        let t = r?;
        self.types.insert(key(e), t.clone());
        Ok(t)
    }

    fn callee_name(&self, f: &Expr) -> String {
        match &f.k {
            ExprKind::Builtin { name, .. } => written_name(name).to_string(),
            _ => self.env.term_name(f).unwrap_or_else(|| UNNAMED.into()),
        }
    }

    /// A test may perform any effect, and its type doesn't say which.
    fn uses_test(&self, name: &str) -> CErr {
        let parts = DiagParts::default()
            .label("a test")
            .notes(vec!["a test may perform any effect, and has no signature to say so: only `shadow test` and a promote run it".into()])
            .help(vec![Help::msg(format!("write a function with what {} does, and call that here and in the test", tick(name)))]);
        self.fail("S0408", format!("{} is a test, and code can't use one", tick(name)), parts, &[("name", json!(name))])
    }

    fn infer_inner(&mut self, e: &Expr, locals: &[Type], effs: &mut Effs) -> CR<Type> {
        match &e.k {
            ExprKind::FieldPath { names } => {
                let (r, t) = (self.fresh(), self.fresh());
                // Passed where a one-argument function is expected, a path is its getter: `List.map(todos, .title)`.
                let getter = matches!(self.path_hint.take().map(|h| self.resolve(&h)), Some(Type::Fn { params, .. }) if params.len() == 1);
                self.paths.push(PathC { r: r.clone(), names: names.clone(), t: t.clone(), at: self.at.clone(), getter });
                if getter {
                    self.getters.insert(key(e), r.clone());
                    return Ok(Type::Fn { params: vec![r], ret: Box::new(t), eff: vec![] });
                }
                Ok(Type::Named { h: "Field".into(), args: Some(vec![r, t]) })
            }
            ExprKind::Lit { v, .. } => Ok(match v {
                Value::Null => Type::Unit,
                Value::Number(_) => Type::Int,
                Value::String(_) => Type::Text,
                _ => Type::Bool,
            }),
            ExprKind::Local { i } => match locals.len().checked_sub(1 + *i as usize) {
                Some(at) => Ok(locals[at].clone()),
                // Code from source never does this; stored code could.
                None => Err(self.fail("S0201", "this code uses a variable that is not in scope", DiagParts::default(), &[])),
            },
            ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => {
                if self.env.is_test(e) {
                    return Err(self.uses_test(&self.callee_name(e)));
                }
                let (mut m, mut em) = (HashMap::new(), HashMap::new());
                let sig = self.env.term_sig(e)?;
                if let Some(bad) = misfit(&sig, &|h| self.env.type_def(h)) {
                    return Err(self.no_fit(&bad, Some(&self.callee_name(e))));
                }
                if self.env.table_name(e).is_some()
                    && let Type::Named { args: Some(args), .. } = &sig
                    && let [key, row, eff] = &args[..]
                {
                    // It may stand next to other tables, in a list or the arms of a `match`: what
                    // is made of them performs the effects of each, so its own don't limit it.
                    let v = self.fresh_eff();
                    self.include(eff.as_effects().unwrap_or_default(), std::slice::from_ref(&v), None)?;
                    return Ok(table_of(key.clone(), row.clone(), vec![v]));
                }
                let t = self.instantiate(&sig, &mut m, &mut em);
                let td = self.env.term_def(e);
                let bs = flat_bounds(td.as_ref().and_then(|d| d.tparams.as_deref()));
                if !bs.is_empty() {
                    let items = bs.iter().map(|(i, tr)| WantItem { trait_: tr.clone(), ty: self.param_var(&mut m, &format!("p:{i}")), given: None }).collect();
                    let via = self.callee_name(e);
                    self.want(e, items, via);
                }
                if let Some(later) = td.as_ref().and_then(|d| d.labels.as_ref()?.later.as_ref()) {
                    let eff = later.iter().filter_map(|&i| em.get(&eff_param(i as usize)).cloned()).collect();
                    let kept = Type::Fn { params: vec![], ret: Box::new(Type::Unit), eff };
                    self.later.push(Later { name: self.callee_name(e), kept, at: self.at.clone() });
                }
                self.note_sets(&t, Some(e));
                if !em.is_empty() {
                    self.eff_vars.insert(key(e), em);
                }
                Ok(t)
            }
            ExprKind::Builtin { name, .. } => {
                let Some(b) = builtin(name) else {
                    return Err(self.fail("S0201", format!("unknown builtin {}", tick(name)), DiagParts::default(), &[]));
                };
                let mut m = HashMap::new();
                let t = self.inst(&b.sig, &mut m);
                let t = self.table_op(name, t);
                if let Type::Fn { params, .. } = &t {
                    let kept = later_args(name).iter().filter_map(|&i| params.get(i));
                    self.later.extend(kept.map(|kept| Later { name: name.clone(), kept: kept.clone(), at: self.at.clone() }));
                }
                if let Some(bounds) = b.bounds.as_ref().filter(|b| !b.is_empty()) {
                    let items =
                        bounds.iter().map(|(g, tr)| WantItem { trait_: tr.clone(), ty: self.param_var(&mut m, &format!("g:{g}")), given: None }).collect();
                    self.want(e, items, name.clone());
                }
                self.note_sets(&t, Some(e));
                let called = self.called.take() == Some(key(e));
                if !called && let Some(refused) = self.only_called(name) {
                    return Err(refused);
                }
                if has_rule(name) {
                    self.ruled.push(Ruled { name: name.clone(), sig: t.clone(), args: vec![], at: self.at.clone() });
                }
                Ok(t)
            }
            ExprKind::Method { trait_, m: mname, .. } => {
                let td = self.trait_def(trait_)?;
                let Some(ft) = td.record.iter().flatten().find(|(n, _)| n == mname).map(|(_, t)| t.clone()) else {
                    return Err(self.fail(
                        "S0201",
                        format!("trait {} has no method {}", tick(&self.env.type_name(trait_)), tick(mname)),
                        DiagParts::default(),
                        &[],
                    ));
                };
                let mut m = HashMap::new();
                let t = self.inst(&ft, &mut m);
                let ty = self.param_var(&mut m, "p:0");
                self.want(e, vec![WantItem { trait_: trait_.clone(), ty, given: None }], format!("{}.{mname}", self.env.type_name(trait_)));
                Ok(t)
            }
            ExprKind::Dict { .. } | ExprKind::Derive { .. } => {
                Err(CErr::Diag(Box::new(ShadowError::simple("internal", "internal: a dictionary outside a dictionary position"))))
            }
            ExprKind::Call { f, args, using, .. } => self.infer_call(e, f, args, using.as_deref(), locals, effs),
            ExprKind::Lam { params, body } => {
                let mut inner = Effs::new();
                let hint = match self.lam_hint.take().map(|h| self.resolve(&h)) {
                    Some(Type::Fn { params: hp, .. }) if hp.len() == params.len() => Some(hp),
                    _ => None,
                };
                let ps: Vec<Type> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| match (&p.inferred, &hint) {
                        (false, _) => p.t.clone(),
                        (true, Some(hp)) => hp[i].clone(),
                        (true, None) => self.fresh(),
                    })
                    .collect();
                if params.iter().any(|p| p.inferred) {
                    self.lam_params.insert(key(e), ps.clone());
                }
                let saved_ret = self.returns.take();
                // The definition's own lambda returns the declared type; inner lambdas return their own.
                let top = self.top_lambda.is_some();
                let r = match self.top_lambda.take() {
                    Some(t) => t,
                    None => self.fresh(),
                };
                self.returns = Some(r.clone());
                let res = (|| -> CR<Type> {
                    let mut l = locals.to_vec();
                    l.extend(ps.iter().cloned());
                    let ret = self.infer(body, &l, &mut inner)?;
                    if !top {
                        self.expect(&ret, &r, Expectation::new(Some(result_expr(body)), "the lambda's result"))?;
                    }
                    let mut eff: Vec<String> = inner.iter().cloned().collect();
                    sort_effects(&mut eff);
                    // What an inner one gives is `r`, also when its body never ends: it may return
                    // early through `?`.
                    Ok(Type::Fn { params: ps.clone(), ret: Box::new(if top { ret } else { r.clone() }), eff })
                })();
                self.returns = saved_ret;
                if let Ok(t) = &res {
                    self.note_sets(t, None);
                }
                res
            }
            ExprKind::Try { e: inner } => {
                let t0 = self.infer(inner, locals, effs)?;
                let t = self.resolve(&t0);
                let ret = match self.returns.clone() {
                    Some(r) => r,
                    None => self.fresh(),
                };
                match &t {
                    Type::Option { a } => {
                        let v = self.fresh();
                        let x = Expectation::new(Some(e), "the early return of `?`");
                        self.expect(&Type::Option { a: Box::new(v) }, &ret, x).map_err(|why| self.leaves_early(e, inner, &t, &ret).unwrap_or(why))?;
                        Ok((**a).clone())
                    }
                    Type::Named { h, args } if h == "Result" => {
                        let (ok, err) = match args {
                            Some(a) if a.len() >= 2 => (a[0].clone(), a[1].clone()),
                            _ => (self.fresh(), self.fresh()),
                        };
                        let want = Type::Named { h: "Result".into(), args: Some(vec![self.fresh(), err.clone()]) };
                        let x = Expectation::new(Some(e), "the early return of `?`");
                        self.expect(&want, &ret, x).map_err(|why| self.leaves_early(e, inner, &t, &ret).unwrap_or(why))?;
                        Ok(ok)
                    }
                    Type::Var { .. } => Err(self.fail(
                        "S0308",
                        "cannot use `?` on a value of unknown type",
                        DiagParts::default().label("annotate it as a `Result<..>` or an `Option<..>`"),
                        &[],
                    )),
                    _ => {
                        let shown = self.show(&t);
                        let span = e.span.clone().or_else(|| self.at.clone());
                        Err(self.fail(
                            "S0312",
                            format!("`?` works on `Result` and `Option` values, not {}", tick(&shown)),
                            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                                .label(format!("this is {}", tick(&shown)))
                                .help(self.nothing_to_take_out(e, inner, &t).into_iter().collect()),
                            &[],
                        ))
                    }
                }
            }
            ExprKind::Let { n, t, value, body, fields } => {
                let vt = self.infer(value, locals, effs)?;
                if let Some(t) = t {
                    self.expect(&vt, t, wanted::of_a_let(e, n, value))?;
                }
                if let Some(at) = e.span.as_ref().filter(|s| s.stmt && s.name.is_none() && *fields == 0).and_then(|s| s.value) {
                    self.thrown_away.push((at, vt.clone(), self.returns.clone(), meant::is_plain(value)));
                }
                let mut l = locals.to_vec();
                l.push(vt);
                self.infer(body, &l, effs)
            }
            ExprKind::If { c, t, e: el } => {
                let ct = self.infer(c, locals, effs)?;
                self.expect(&ct, &Type::Bool, Expectation::new(Some(c), "the condition"))?;
                let tt = self.infer(t, locals, effs)?;
                let then_span = result_expr(t).span.clone().or_else(|| t.span.clone());
                let et = self.infer(el, locals, effs)?;
                let x = Expectation::new(Some(result_expr(el)), "the else branch").because(move |exp| {
                    then_span.as_ref().map(|s| Label { span: span_of_node(s), message: format!("the then branch has type {}", tick(exp)) })
                });
                self.expect(&et, &tt, x).map_err(|why| self.other_branch(e, t, &tt, &et).unwrap_or(why))?;
                Ok(tt)
            }
            ExprKind::Match { scrut, cases, let_else } => {
                let st = self.infer(scrut, locals, effs)?;
                let mut rt: Option<Type> = None;
                let mut first: Option<Arc<NodeSpan>> = None;
                for c in cases {
                    let mut binds = Vec::new();
                    self.bind_pat(&c.pat, &st, &mut binds).map_err(|why| self.no_option_to_match(scrut, &st, &c.pat, why))?;
                    let mut l = locals.to_vec();
                    l.extend(binds);
                    let bt = self.infer(&c.body, &l, effs)?;
                    match &rt {
                        Some(r) => {
                            let fs = first.clone();
                            let r = r.clone();
                            let x = Expectation::new(Some(&c.body), "a match arm").because(move |exp| {
                                fs.as_ref().map(|s| Label { span: span_of_node(s), message: format!("the first arm has type {}", tick(exp)) })
                            });
                            self.expect(&bt, &r, x).map_err(|why| self.other_branch(e, &cases[0].body, &r, &bt).unwrap_or(why))?;
                        }
                        None => {
                            rt = Some(bt);
                            first = c.body.span.clone();
                        }
                    }
                }
                self.check_exhaustive(scrut, cases, &st)?;
                if !*let_else {
                    let pats: Vec<&Pat> = cases.iter().map(|c| &c.pat).collect();
                    let never = cover::never_reached(&pats, &st, &|t| self.shape(t));
                    self.never.extend(never.into_iter().map(|i| (key(e), i)));
                }
                for (arm, c) in cases.iter().enumerate() {
                    let found = cover::misnamed(&c.pat, &st, &|t| self.shape(t));
                    self.misnamed.extend(found.into_iter().map(|(nth, meant)| Misnamed { at: key(e), arm, nth, meant }));
                }
                Ok(match rt {
                    Some(t) => t,
                    None => self.fresh(),
                })
            }
            ExprKind::Record { type_, fields, .. } => {
                let (td, targs) = self.inst_type(type_)?;
                self.see_inside(type_, &td, "build", None)?;
                let Some(want) = td.record.clone() else {
                    return Err(self.fail(
                        "S0303",
                        format!("{} is not a record type", tick(&self.env.type_name(type_))),
                        DiagParts::default().label("a record literal needs a record type"),
                        &[],
                    ));
                };
                let names: Vec<String> = want.iter().map(|(n, _)| n.clone()).collect();
                let mut given = HashSet::new();
                // By name, so that the types found don't depend on the order they are written in.
                let mut by_name: Vec<usize> = (0..fields.len()).collect();
                by_name.sort_by(|&a, &b| js_cmp(&fields[a].0, &fields[b].0));
                let mut field_effs = vec![Effs::new(); fields.len()];
                for &i in &by_name {
                    let (f, x) = &fields[i];
                    if !given.insert(f) {
                        let span = x.span.clone().or_else(|| self.at.clone());
                        return Err(self.fail(
                            "S0205",
                            format!("field {} is given twice in {} literal", tick(f), tick(&td.name)),
                            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                                .label("the second value")
                                .help(vec![Help::msg("remove one of the two")]),
                            &[],
                        ));
                    }
                    let Some(ft) = want.iter().find(|(n, _)| n == f).map(|(_, t)| t.clone()) else {
                        let s = suggest(f, &names);
                        let span = x.span.clone().or_else(|| self.at.clone());
                        return Err(self.fail(
                            "S0303",
                            format!("{} has no field {}", tick(&self.env.type_name(type_)), tick(f)),
                            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                                .label(format!("the value given for {}", tick(f)))
                                .notes(vec![format!("{} has fields {}", tick(&self.env.type_name(type_)), list(&ticks(&names)))])
                                .help(if s.is_empty() { vec![] } else { vec![Help::msg(format!("a field with a similar name exists: {}", tick(&s[0])))] }),
                            &[],
                        ));
                    };
                    let xt = self.infer(x, locals, &mut field_effs[i])?;
                    effs.extend(field_effs[i].iter().cloned());
                    let want_t = self.field_used(&ft, type_, &targs);
                    self.expect(&xt, &want_t, Expectation::new(Some(x), format!("field {}", tick(&format!("{}.{f}", self.env.type_name(type_))))))?;
                }
                if !by_name.is_sorted() {
                    self.field_effs.insert(key(e), field_effs);
                }
                let missing: Vec<String> = names.iter().filter(|f| !fields.iter().any(|(n, _)| n == *f)).cloned().collect();
                if !missing.is_empty() {
                    let last = fields.last().and_then(|(_, x)| x.span.clone());
                    let defaults: Vec<String> = missing.iter().filter(|f| td.defaults.as_ref().is_some_and(|d| d.contains_key(*f))).cloned().collect();
                    let code: Vec<Option<String>> = missing.iter().map(|f| self.default_in_code(&td, &want, f)).collect();
                    let written: Vec<String> =
                        missing.iter().zip(&code).map(|(f, code)| code.as_ref().map_or_else(|| format!("{f}: ?{f}"), |code| format!("{f}: {code}"))).collect();
                    let written = written.join(", ");
                    let edit = match (&last, &self.at) {
                        (Some(l), _) if l.end.is_some() => Some(Edit { span: at(l.end.unwrap()), text: format!(", {written}") }),
                        (_, Some(a)) if a.end.is_some() => {
                            let end = a.end.unwrap();
                            Some(Edit { span: at(Pos::new(end.line, end.col - 1)), text: format!(" {written} ") })
                        }
                        _ => None,
                    };
                    let (message, applicability) = if code.iter().all(Option::is_some) {
                        (format!("write {} here: {}", if code.len() > 1 { "their defaults" } else { "its default" }, tick(&written)), Applicability::Maybe)
                    } else {
                        ("fill them with typed holes to keep going; the patch checks and the holes show as to-dos".into(), Applicability::Placeholder)
                    };
                    let notes = match &defaults[..] {
                        [] => vec![],
                        [f] => vec![format!("the default of {} is for stored rows and requests that don't have it; code writes every field", tick(f))],
                        fs => {
                            vec![format!("the defaults of {} are for stored rows and requests that don't have them; code writes every field", list(&ticks(fs)))]
                        }
                    };
                    let first_field = fields.first().map_or("f".to_string(), |(n, _)| n.clone());
                    return Err(self.fail(
                        "S0304",
                        format!(
                            "missing field{} {} in {} literal",
                            if missing.len() > 1 { "s" } else { "" },
                            list(&ticks(&missing)),
                            tick(&self.env.type_name(type_))
                        ),
                        DiagParts::default().label(format!("{} field{} missing", missing.len(), if missing.len() > 1 { "s" } else { "" })).notes(notes).help(
                            vec![
                                Help { message, edits: edit.map(|e| vec![e]), applicability: Some(applicability) },
                                Help::msg(format!(
                                    "to change a few fields of a {0} you already have, copy the rest with `..`: `{0} {{ {first_field}: ..., ..other }}`",
                                    self.env.type_name(type_)
                                )),
                            ],
                        ),
                        &[],
                    ));
                }
                Ok(named_of(type_, targs))
            }
            ExprKind::Field { e: inner, name } => {
                let call = self.call.take().filter(|c| c.field == key(e));
                let r0 = self.infer(inner, locals, effs)?;
                if matches!(self.resolve(&r0), Type::Var { .. }) {
                    self.check_paths(false)?;
                }
                let rt = self.resolve(&r0);
                let method = |c: &Self, fields: &[(String, Type)]| c.at.as_deref().map(|a| c.method(&rt, fields, name, a, call)).unwrap_or_default();
                let name_span: Option<Arc<NodeSpan>> = self.at.as_ref().map(|a| match a.name {
                    Some(n) => Arc::new(NodeSpan { start: n.start, end: n.end, ..Default::default() }),
                    None => a.clone(),
                });
                let Type::Named { h, args } = &rt else {
                    if matches!(rt, Type::Var { .. }) {
                        let help = match self.decoded_by(&rt) {
                            Some(via) => format!(
                                "{} decodes into the type the caller wants back: annotate the binding, as in `let body: NewNote = {}(req)?;`, or the `Result` it returns",
                                tick(&via),
                                if via == "Decode.decode" { "Request.decode" } else { via.as_str() }
                            ),
                            None => "annotate the binding or lambda parameter with its record type, as in `fn(n: Note) => n.body`".into(),
                        };
                        return Err(self.fail(
                            "S0308",
                            format!("cannot read field {} from a value of unknown type", tick(name)),
                            DiagParts { span: name_span.as_deref().map(span_of_node), ..Default::default() }
                                .label("the checker cannot tell the type here")
                                .help(vec![Help::msg(help)]),
                            &[],
                        ));
                    }
                    let shown = self.show(&rt);
                    let (help, notes) = method(self, &[]);
                    return Err(self.fail(
                        "S0303",
                        format!("{} has no fields", tick(&shown)),
                        DiagParts { span: name_span.as_deref().map(span_of_node), ..Default::default() }
                            .label(format!("cannot read {} from a {}", tick(name), tick(&shown)))
                            .help(help)
                            .notes(notes),
                        &[],
                    ));
                };
                let td = self.type_def(h)?;
                // Of a type that is closed here, `m.get(key)` means one of its functions.
                if let Err(mut closed) = self.see_inside(h, &td, "read the fields of", name_span.clone()) {
                    let (help, notes) = method(self, &[]);
                    if help.is_empty() && notes.is_empty() || td.record.iter().flatten().any(|(n, _)| n == name) {
                        if let CErr::Diag(e) = &mut closed {
                            e.help.extend(help);
                            e.notes.extend(notes);
                        }
                        return Err(closed);
                    }
                    let shown = self.show(&rt);
                    return Err(self.fail(
                        "S0303",
                        format!("{} has no fields that {} can read", tick(&shown), tick(&self.def_name)),
                        DiagParts { span: name_span.as_deref().map(span_of_node), ..Default::default() }
                            .label(format!("cannot read {} from a {}", tick(name), tick(&shown)))
                            .help(help)
                            .notes(notes),
                        &[],
                    ));
                }
                let Some(ft) = td.record.iter().flatten().find(|(n, _)| n == name).map(|(_, t)| t.clone()) else {
                    let fields: Vec<String> = td.record.iter().flatten().map(|(n, _)| n.clone()).collect();
                    let ns = name_span.as_deref().map(span_of_node);
                    let (help, notes) = match self.of_a_trait(&rt) {
                        Some((help, note)) => (vec![help], vec![note]),
                        None => {
                            let (help, mut notes) = method(self, td.record.as_deref().unwrap_or_default());
                            if !fields.is_empty() {
                                notes.insert(0, format!("{} has fields {}", tick(&self.env.type_name(h)), list(&ticks(&fields))));
                            } else if td.variants.is_some() {
                                notes.insert(0, format!("{} is a variant type; use `match` to read it", tick(&self.env.type_name(h))));
                            }
                            (help, notes)
                        }
                    };
                    return Err(self.fail(
                        "S0303",
                        format!("{} has no field {}", tick(&self.env.type_name(h)), tick(name)),
                        DiagParts { span: ns, ..Default::default() }.label("unknown field").notes(notes).help(help),
                        &[],
                    ));
                };
                Ok(self.field_used(&ft, h, args.as_deref().unwrap_or_default()))
            }
            ExprKind::Ctor { type_, ctor, args, as_fn } => {
                if *as_fn {
                    // The constructor as a function: its fields in, the value out.
                    if type_ == "Option" {
                        let x = self.fresh();
                        return Ok(Type::Fn { params: vec![x.clone()], ret: Box::new(Type::Option { a: Box::new(x) }), eff: vec![] });
                    }
                    let (td, targs) = self.inst_type(type_)?;
                    self.see_inside(type_, &td, "build", None)?;
                    let Some((_, vs)) = td.variants.iter().flatten().find(|(n, _)| n == ctor) else {
                        return Err(self.fail(
                            "S0305",
                            format!("{} has no constructor {}", tick(&self.env.type_name(type_)), tick(ctor)),
                            DiagParts::default(),
                            &[],
                        ));
                    };
                    return Ok(Type::Fn {
                        params: vs.iter().map(|t| self.field_used(t, type_, &targs)).collect(),
                        ret: Box::new(named_of(type_, targs.clone())),
                        eff: vec![],
                    });
                }
                if type_ == "Option" {
                    if ctor == "Some" {
                        if args.len() != 1 {
                            return Err(self.fail("S0305", "`Some` takes 1 argument", DiagParts::default().label(format!("given {}", args.len())), &[]));
                        }
                        let a = self.infer(&args[0], locals, effs)?;
                        return Ok(Type::Option { a: Box::new(a) });
                    }
                    if !args.is_empty() {
                        return Err(self.fail("S0305", "`None` takes no arguments", DiagParts::default().label("remove the arguments"), &[]));
                    }
                    let v = self.fresh();
                    return Ok(Type::Option { a: Box::new(v) });
                }
                let (td, targs) = self.inst_type(type_)?;
                self.see_inside(type_, &td, "build", None)?;
                let Some((_, vs)) = td.variants.iter().flatten().find(|(n, _)| n == ctor).cloned() else {
                    let names: Vec<String> = td.variants.iter().flatten().map(|(n, _)| tick(n)).collect();
                    return Err(self.fail(
                        "S0305",
                        format!("{} has no constructor {}", tick(&self.env.type_name(type_)), tick(ctor)),
                        DiagParts::default().notes(vec![format!("constructors: {}", list(&names))]),
                        &[],
                    ));
                };
                if vs.len() != args.len() {
                    let shown: Vec<String> = vs.iter().map(|t| self.show(&self.field_type(t, type_, &targs))).collect();
                    return Err(self.fail(
                        "S0305",
                        format!(
                            "{} takes {} argument{} but {} {} given",
                            tick(ctor),
                            vs.len(),
                            if vs.len() == 1 { "" } else { "s" },
                            args.len(),
                            if args.len() == 1 { "was" } else { "were" }
                        ),
                        DiagParts::default().label(format!("expected {}", vs.len())).notes(vec![format!(
                            "{} is a constructor of {}",
                            tick(&format!("{ctor}({})", shown.join(", "))),
                            tick(&self.env.type_name(type_))
                        )]),
                        &[],
                    ));
                }
                for (i, x) in args.iter().enumerate() {
                    let xt = self.infer(x, locals, effs)?;
                    let want = self.field_used(&vs[i], type_, &targs);
                    self.expect(&xt, &want, Expectation::new(Some(x), format!("field {} of {}", i + 1, tick(ctor))))?;
                }
                Ok(named_of(type_, targs))
            }
            ExprKind::List { items } => {
                let mut el = self.fresh();
                let first_span = items.first().and_then(|x| x.span.clone());
                for (i, x) in items.iter().enumerate() {
                    let xt = self.infer(x, locals, effs)?;
                    // A list of functions may perform what any of them performs (`Task.all([..])`):
                    // its items' type allows an effect variable, so the first item's effects don't
                    // limit the rest.
                    if i == 0
                        && let Type::Fn { params, ret, .. } = self.resolve(&xt)
                    {
                        el = Type::Fn { params, ret, eff: vec![self.fresh_eff()] };
                    }
                    let fs = first_span.clone();
                    let xx = Expectation::new(Some(x), format!("list item {}", i + 1)).because(move |exp| {
                        if i > 0 {
                            fs.as_ref()
                                .map(|s| Label { span: span_of_node(s), message: format!("the first item makes this a {}", tick(&format!("List<{exp}>"))) })
                        } else {
                            None
                        }
                    });
                    self.expect(&xt, &el, xx).map_err(|why| self.first_item(e, &el, &xt).unwrap_or(why))?;
                }
                Ok(Type::List { a: Box::new(el) })
            }
            ExprKind::Hole { name } => {
                let t = self.fresh();
                self.holes.push((name.clone(), t.clone()));
                Ok(t)
            }
            ExprKind::Origin { h } => {
                if self.type_def(h)?.origin.is_none() {
                    return Err(self.fail("S0405", format!("{} is not an origin", tick(&self.env.type_name(h))), DiagParts::default(), &[]));
                }
                Ok(Type::Named { h: "Origin".into(), args: None })
            }
            ExprKind::Asset { h } => {
                let Some(a) = self.type_def(h)?.asset.clone() else {
                    return Err(self.fail("S0405", format!("{} is not an asset", tick(&self.env.type_name(h))), DiagParts::default(), &[]));
                };
                Ok(Type::Named { h: "Asset".into(), args: Some(vec![Type::Named { h: a.kind, args: None }]) })
            }
            ExprKind::Signal { h } => {
                let Some(t) = self.type_def(h)?.signal.clone() else {
                    return Err(self.fail("S0405", format!("{} is not a signal", tick(&self.env.type_name(h))), DiagParts::default(), &[]));
                };
                // Its declaration was checked, but not what has become of the types it names.
                if let Some(bad) = unkept(&t, Kept::Message, &|h| self.env.type_def(h)) {
                    let (note, help) = why_not_sent(&bad);
                    return Err(self.fail(
                        "S0406",
                        "a signal's value must be plain data",
                        DiagParts::default().label(format!("what is sent with it holds {bad}")).note(note).help(vec![Help::msg(help)]),
                        &[],
                    ));
                }
                Ok(signal_type(&t))
            }
            ExprKind::Table { name } => {
                // One that has a name here was put in as that.
                let what = format!("the table {} is gone", tick(name));
                Err(self.fail("S0201", what, DiagParts::default().label("a rule points at it"), &[("name", json!(name))]))
            }
            ExprKind::Op { eff, op } => {
                // `Fail.fail` as a function value: its parameters, its result, and the effect itself with fresh type arguments.
                let td = self.type_def(eff)?;
                let sig = td.record.iter().flatten().find(|(n, _)| n == op).map(|(_, t)| t.clone());
                let Some(Type::Fn { params, ret, .. }) = sig.filter(|_| td.effect) else {
                    return Err(self.fail("S0201", format!("{} has no operation {}", tick(&self.env.type_name(eff)), tick(op)), DiagParts::default(), &[]));
                };
                let args: Vec<Type> = td.params.iter().flatten().map(|_| self.fresh()).collect();
                let r = if matches!(*ret, Type::Never) { self.fresh() } else { subst_params(&ret, &args) };
                Ok(Type::Fn { params: params.iter().map(|p| subst_params(p, &args)).collect(), ret: Box::new(r), eff: vec![local_eff(eff, Some(&args))] })
            }
            ExprKind::Handle { eff, args, state, body, ops, ret } => {
                // A handler around a granted effect (`with Db`) wraps it: its clauses forward to the
                // handler outside, and the `handle` still performs every effect of its body.
                let wrap = effect_info(eff).is_some();
                let (name, opsig, args): (String, Vec<(String, Type)>, Vec<Type>) = if wrap {
                    (eff.clone(), wrappable_ops(eff), vec![])
                } else {
                    let td = self.type_def(eff)?;
                    if !td.effect {
                        return Err(self.fail(
                            "S0330",
                            format!("{} is not a local effect", tick(&self.env.type_name(eff))),
                            DiagParts::default().label("`handle` handles an effect declared with `effect`"),
                            &[],
                        ));
                    }
                    let args: Vec<Type> = match args {
                        Some(a) => a.clone(),
                        None => td.params.iter().flatten().map(|_| self.fresh()).collect(),
                    };
                    (self.env.type_name(eff), td.record.clone().unwrap_or_default(), args)
                };
                self.clauses_fit(&name, &opsig, ops, wrap)?;
                let st = match state {
                    Some(s) => {
                        let it = self.infer(&s.init, locals, effs)?;
                        match &s.t {
                            Some(t) => {
                                self.expect(&it, t, Expectation::new(Some(&s.init), "the handler's starting state"))?;
                                Some(t.clone())
                            }
                            None => Some(it),
                        }
                    }
                    None => None,
                };
                let pre: Vec<Type> = st.iter().cloned().collect();
                let mut inner = Effs::new();
                let bt = self.infer(body, locals, &mut inner)?;
                if wrap {
                    effs.extend(inner);
                } else {
                    self.escape(&inner, (eff.clone(), args.clone()), effs)?;
                    let body = Type::Fn { params: vec![], ret: Box::new(Type::Unit), eff: inner.into_iter().collect() };
                    self.handlers.push(Handles { eff: local_eff(eff, Some(&args)), body, catch: false, at: self.at.clone() });
                }
                let result = match ret {
                    Some(r) => {
                        let mut l = locals.to_vec();
                        l.extend(pre.iter().cloned());
                        l.push(bt.clone());
                        self.infer(&r.body, &l, effs)?
                    }
                    None => bt.clone(),
                };
                for c in ops {
                    let Some((_, Type::Fn { params: sp, ret: sr, .. })) = opsig.iter().find(|(n, _)| *n == c.op) else { continue };
                    let never = matches!(**sr, Type::Never);
                    self.resume_tail(&c.body, true, &c.op, never)?;
                    self.clauses.push(ClauseCx {
                        op: c.op.clone(),
                        ret: if never { None } else { Some(subst_params(sr, &args)) },
                        state: st.clone(),
                        result: result.clone(),
                    });
                    let r = (|| -> CR<()> {
                        let mut l = locals.to_vec();
                        l.extend(pre.iter().cloned());
                        l.extend(sp.iter().map(|p| subst_params(p, &args)));
                        let ct = self.infer(&c.body, &l, effs)?;
                        self.expect(
                            &ct,
                            &result,
                            Expectation::new(
                                Some(result_expr(&c.body)),
                                format!("the {} clause, which ends the `handle` when it does not resume", tick(&c.op)),
                            ),
                        )
                    })();
                    self.clauses.pop();
                    r?;
                }
                Ok(result)
            }
            ExprKind::Resume { v, s } => {
                let Some(c) = self.clauses.last() else {
                    return Err(self.fail("S0332", "`resume` is only allowed in a handler's operation clause", DiagParts::default(), &[]));
                };
                let (op, ret, state, result) = (c.op.clone(), c.ret.clone(), c.state.clone(), c.result.clone());
                let Some(ret) = ret else {
                    return Err(self.fail(
                        "S0332",
                        format!("{} never returns, so its clause cannot resume", tick(&op)),
                        DiagParts::default().label("end the `handle` with a value instead"),
                        &[],
                    ));
                };
                let vt = self.infer(v, locals, effs)?;
                self.expect(&vt, &ret, Expectation::new(Some(v), format!("the value given back to {}'s caller", tick(&op))))?;
                if let Some(s) = s {
                    let Some(state) = state else {
                        return Err(self.fail(
                            "S0332",
                            "this handler has no state to update",
                            DiagParts::default().label("give it one with `with Eff(s = init)`, or drop the second argument"),
                            &[],
                        ));
                    };
                    let stt = self.infer(s, locals, effs)?;
                    self.expect(&stt, &state, Expectation::new(Some(s), "the handler's new state"))?;
                }
                // `resume` runs the rest of the handled body and gives back what the `handle` would
                // have ended with: as a clause's last step that is the clause's value too.
                Ok(result)
            }
        }
    }

    fn infer_call(&mut self, e: &Expr, f: &Expr, args: &[Expr], using: Option<&[Expr]>, locals: &[Type], effs: &mut Effs) -> CR<Type> {
        let built_in = matches!(f.k, ExprKind::Builtin { .. });
        self.called = built_in.then(|| key(f));
        let ruled = self.ruled.len();
        if matches!(f.k, ExprKind::Field { .. }) {
            self.call = Some(meant::Call { field: key(f), args: args.len(), parentheses: e.span.as_ref().and_then(|s| s.inner) });
        }
        let ft0 = self.infer(f, locals, effs)?;
        if built_in && let Some(r) = self.ruled.get_mut(ruled) {
            r.args = args.iter().map(|x| x.span.clone()).collect();
        }
        // `x == None` and `xs == []` ask whether there is anything, never what it is equal to.
        if matches!(&f.k, ExprKind::Builtin { name, .. } if name == "==" || name == "!=") && args.iter().any(holds_nothing) {
            self.wants.remove(&key(f));
        }
        let mut ft = self.resolve(&ft0);
        if using.is_some_and(|u| !u.is_empty()) {
            self.apply_using(f, using.unwrap())?;
        }
        let callee = self.callee_name(f);
        // A lambda whose parameters have no written types is checked after the other arguments,
        // so it can take its parameter types from the function's signature: `List.map(xs, fn(x) => x.name)`.
        let untyped = |x: &Expr| matches!(&x.k, ExprKind::Lam { params, .. } if params.iter().any(|p| p.inferred));
        let is_path = |x: &Expr| matches!(&x.k, ExprKind::FieldPath { .. });
        let mut first = None;
        if built_in
            && self.env.saved_before()
            && let Some(order) = order_before(&callee).filter(|order| order.len() == args.len())
            && let Type::Fn { params, .. } = &mut ft
        {
            // The first argument shows which order this is.
            let turned: Vec<Type> = order.iter().map(|i| params[*i].clone()).collect();
            let is_turned = if untyped(&args[0]) || is_path(&args[0]) {
                matches!(turned[0], Type::Fn { .. })
            } else {
                let t = first.insert(self.infer(&args[0], locals, effs)?);
                std::mem::discriminant(self.known(t)) == std::mem::discriminant(&turned[0])
            };
            if is_turned {
                *params = turned;
            }
        }
        let sig = match &ft {
            Type::Fn { params, .. } if params.len() == args.len() && args.iter().any(|x| untyped(x) || is_path(x)) => Some(params.clone()),
            _ => None,
        };
        let mut arg_types = Vec::new();
        if let Some(sig) = &sig {
            let mut got: Vec<Option<Type>> = vec![None; args.len()];
            // A path is a getter where a function is expected, so that has to be known.
            let waits = |c: &Self, i: usize| untyped(&args[i]) || (is_path(&args[i]) && matches!(c.resolve(&sig[i]), Type::Var { .. }));
            for (i, x) in args.iter().enumerate() {
                if !waits(self, i) {
                    self.path_hint = is_path(x).then(|| sig[i].clone());
                    let t = first.take().map_or_else(|| self.infer(x, locals, effs), Ok)?;
                    let expected = || Expectation::new(Some(x), format!("argument {} of {}", i + 1, said(&callee)));
                    if let Err(wrong) = self.expect(&t, &sig[i], expected()) {
                        // What goes where instead can be said once it is known what the others are.
                        for later in args.iter().skip(i + 1).filter(|x| !untyped(x) && !is_path(x)) {
                            let _ = self.infer(later, locals, effs);
                        }
                        return Err(self.expect(&t, &sig[i], expected()).err().unwrap_or(wrong));
                    }
                    // What goes into a field has the field's type, as in `Field.set(.done, todo, true)`.
                    self.check_paths(false)?;
                    got[i] = Some(t);
                }
            }
            for (i, x) in args.iter().enumerate() {
                if got[i].is_none() {
                    if is_path(x) {
                        self.path_hint = Some(sig[i].clone());
                    } else {
                        self.lam_hint = Some(sig[i].clone());
                    }
                    let t = self.infer(x, locals, effs);
                    self.lam_hint = None;
                    self.path_hint = None;
                    got[i] = Some(t?);
                }
            }
            arg_types = got.into_iter().map(|t| t.unwrap()).collect();
        } else {
            for x in args {
                arg_types.push(first.take().map_or_else(|| self.infer(x, locals, effs), Ok)?);
            }
        }
        let op = match &f.k {
            ExprKind::Builtin { name, .. } if !name.bytes().any(|b| b.is_ascii_alphabetic()) => Some(name.clone()),
            _ => None,
        };
        // `++` joins two texts, or two lists once either side is known to be one.
        if op.as_deref() == Some("++")
            && arg_types.iter().any(|t| matches!(self.resolve(t), Type::List { .. }))
            && let Type::Fn { params, ret, .. } = &mut ft
        {
            let list = Type::List { a: Box::new(self.fresh()) };
            *params = vec![list.clone(), list.clone()];
            **ret = list;
            self.list_joins.insert(key(f));
        }
        let Type::Fn { params, ret, eff } = &ft else {
            if matches!(ft, Type::Var { .. }) {
                return Err(self.fail(
                    "S0308",
                    "cannot call a value of unknown type",
                    DiagParts::default()
                        .label("the checker cannot tell what this is yet")
                        .help(vec![Help::msg("annotate the parameter or binding with a function type, as in `f: fn(Int) -> Int`")]),
                    &[],
                ));
            }
            let shown = self.show(&ft);
            return Err(self.fail(
                "S0307",
                if callee == UNNAMED { "this is not a function".into() } else { format!("{} is not a function", tick(&callee)) },
                DiagParts::default().label(format!("this has type {}, which cannot be called", tick(&shown))).help(self.called_anyway(e, f, args, &ft)),
                &[],
            ));
        };
        if params.len() != arg_types.len() {
            let n = params.len();
            let extra: Vec<Span> = args.iter().skip(n).filter_map(|a| a.span.as_deref().map(span_of_node)).collect();
            let mut help = vec![];
            if arg_types.len() < n {
                help.push(self.left_out(&callee, e, params, &arg_types));
            }
            if !extra.is_empty() {
                help.push(Help::msg(format!("remove the extra argument{}", if extra.len() > 1 { "s" } else { "" })));
            }
            // No table settled what this performs: any table will do.
            if let Some(eff) = params.first().filter(|_| built_in).and_then(table_effects) {
                self.include(&["Db".into()], &eff, None)?;
            }
            // `Route.get("/", home())`: the function is wanted, not what it gives.
            if args.is_empty() && self.is_argument() {
                let edits = self.at.as_ref().and_then(|a| a.inner).map(|all| vec![Edit { span: all, text: String::new() }]);
                help.insert(0, Help { message: NOT_CALLED.into(), edits, applicability: Some(Applicability::Maybe) });
            }
            let shown = self.env.named(&callee).map_or_else(|| self.show(&ft), |f| f.written);
            let callee = said(callee.strip_prefix("std.").unwrap_or(&callee));
            return Err(self.fail(
                "S0301",
                format!(
                    "{callee} takes {n} argument{} but {} {} given",
                    if n == 1 { "" } else { "s" },
                    arg_types.len(),
                    if arg_types.len() == 1 { "was" } else { "were" }
                ),
                DiagParts::default()
                    .label(format!("expected {n} argument{}", if n == 1 { "" } else { "s" }))
                    .labels(extra.into_iter().map(|s| Label { span: s, message: "unexpected argument".into() }).collect())
                    .notes(vec![format!("{callee} has type {}", tick(&shown))])
                    .help(help),
                &[],
            ));
        }
        for (i, at_) in arg_types.iter().enumerate() {
            let what = match &op {
                Some(op) => format!("the {} side of {}", if i == 0 { "left" } else { "right" }, tick(op)),
                None => format!("argument {} of {}", i + 1, said(&callee)),
            };
            let mut x = Expectation::new(Some(&args[i]), what);
            x.op = op.clone();
            x.op_args = Some(arg_types.clone());
            self.expect(at_, &params[i], x)?;
        }
        if let ExprKind::Builtin { name: fname, .. } = &f.k {
            self.router_context(fname, &arg_types, params, ret, args)?;
            if fname == "catch" {
                let eff = local_eff("Fail", Some(&[Type::Text]));
                self.handlers.push(Handles { eff, body: arg_types[0].clone(), catch: true, at: self.at.clone() });
            }
        }
        if let ExprKind::Builtin { name: fname, .. } = &f.k {
            // A queued job is kept by its function's name: only a top-level definition will do.
            let job_at = match fname.as_str() {
                "Jobs.enqueue" | "Workflows.start" => Some(0),
                "Jobs.enqueueAt" | "Jobs.enqueueOnce" => Some(1),
                _ => None,
            };
            let (noun, example) = if fname == "Workflows.start" {
                ("workflow", "`Workflows.start(orders.fulfil, id)`")
            } else {
                ("job", "`Jobs.enqueue(users.sendWelcome, id)`")
            };
            if let Some(i) = job_at
                && let Some(job) = args.get(i)
                && !matches!(&job.k, ExprKind::Ref { d: None, .. } | ExprKind::CRef { d: None, .. } | ExprKind::BRef { d: None, .. })
            {
                let span = job.span.clone().or_else(|| self.at.clone());
                return Err(self.fail(
                    "S0406",
                    format!("{} needs a named function", tick(fname)),
                    DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                        .label("not a top-level function")
                        .note(format!("a {noun} runs later, outside this request, so it is kept by its function's name"))
                        .help(vec![Help::msg(format!(
                            "move the work into a top-level function that takes one argument, and pass it by name, as in {example}"
                        ))]),
                    &[],
                ));
            }
            if let Some(job) = job_at.and_then(|i| args.get(i)) {
                self.kept_by_name(fname, "S0406", noun, job)?;
            }
            if fname == "Derived.of" {
                // A recipe is kept by its work's name and its input as data: the key is their hash.
                if let Some(w) = args.first()
                    && !matches!(&w.k, ExprKind::Ref { d: None, .. } | ExprKind::CRef { d: None, .. } | ExprKind::BRef { d: None, .. })
                {
                    let span = w.span.clone().or_else(|| self.at.clone());
                    return Err(self.fail(
                        "S0407",
                        "`Derived.of` needs a named function",
                        DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                            .label("not a top-level function")
                            .note("a recipe is kept by its work's name and its input, so the same recipe is made once wherever it is used")
                            .help(vec![Help::msg("move the work into a top-level function that takes one argument, and pass it by name, as in `Derived.of(image.coverWork, job)`")]),
                        &[],
                    ));
                }
                if let Some(work) = args.first() {
                    self.kept_by_name(fname, "S0407", "recipe", work)?;
                }
            }
            if fname == "Island.of" {
                // The script is made from the functions as they are in the code, so the call has to name them.
                for f in args.iter().take(3) {
                    if !matches!(&f.k, ExprKind::Ref { d: None, .. } | ExprKind::CRef { d: None, .. } | ExprKind::BRef { d: None, .. }) {
                        let span = f.span.clone().or_else(|| self.at.clone());
                        return Err(self.fail(
                            "S0409",
                            "`Island.of` needs named functions",
                            DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                                .label("not a top-level function")
                                .note("the browser's script is made from the functions that the call names, before anyone asks for the page")
                                .help(vec![Help::msg("move it into a top-level function and pass that by name, as in `Island.of(shopping.init, shopping.update, shopping.view, items)`; what it needs from here goes in the input")]),
                            &[],
                        ));
                    }
                    self.kept_by_name(fname, "S0409", "island", f)?;
                }
            }
            if fname == "declassify" || fname == "asPublic" {
                let why = args.get(1);
                let ok = why.is_some_and(|w| matches!(&w.k, ExprKind::Lit { v: Value::String(s), .. } if js_trim_len(s) >= 3));
                if !ok {
                    let span = why.and_then(|w| w.span.clone()).or_else(|| self.at.clone());
                    return Err(self.fail(
                        "S0327",
                        format!("{} needs its reason written in the code", tick(fname)),
                        DiagParts { span: span.as_deref().map(span_of_node), ..Default::default() }
                            .label("write the reason as a text literal")
                            .note("the reason shows in review and in the effect evidence, so it must be fixed text, not computed")
                            .help(vec![Help::msg(if fname == "asPublic" {
                                "as in `asPublic(user.email, \"the user asked for a copy by email\")`"
                            } else {
                                "as in `declassify(token, \"sign the webhook payload\")`"
                            })]),
                        &[],
                    ));
                }
            }
        }
        for x in self.narrow(f, args, eff) {
            effs.insert(x.clone());
            if let Some(a) = &self.at {
                self.effect_at.push((x, span_of_node(a), callee.clone()));
            }
        }
        self.check_paths(false)?;
        if matches!(&f.k, ExprKind::Builtin { name, .. } if name == "Html.of") {
            self.html_holes.push((args.first().and_then(|a| a.span.clone()), arg_types.first().cloned().unwrap_or(Type::Unit), (**ret).clone()));
            if let Some(w) = self.wants.get_mut(&key(f)) {
                w.around = Some((**ret).clone());
            }
        }
        let _ = e;
        Ok((**ret).clone())
    }

    /// `Router<c>`: the type of the value a guard passes on to the routes under it. A route's `c`
    /// is the type its handler takes first, when that is a guard's value (not a `Request`, an
    /// extractor or a type with `impl Extract`); a handler that takes no guard's value fits under
    /// any guard. `Route.with(guard, r)` needs `r` to be a `Router<d>` for the `d` the guard's
    /// `Ok` carries, and makes a route for the `c` the guard itself takes first (any, for a guard
    /// that takes only a `Request`). So a handler under the wrong guard is a type error here,
    /// not a promote error.
    fn router_context(&mut self, name: &str, arg_types: &[Type], params: &[Type], ret: &Type, args: &[Expr]) -> CR<()> {
        let ctx_of = |t: &Type| match t {
            Type::Named { h, args: Some(a) } if (h == "Router" || h == "Route") && a.len() == 1 => Some(a[0].clone()),
            _ => None,
        };
        match name {
            "Route.get" | "Route.post" | "Route.put" | "Route.patch" | "Route.delete" | "Route.any" | "Router.fallback" => {
                let (Some(c), Some(h), Some(x)) = (ctx_of(ret), arg_types.get(1), args.get(1)) else { return Ok(()) };
                let h = self.resolve(h);
                if let Some(want) = self.handler_ctx(&h) {
                    let shown = self.show(&want);
                    let mut e = Expectation::new(Some(x), format!("the value a guard passes on to this handler (it takes {} first)", tick(&shown)));
                    e.op = None;
                    self.expect(&want, &c, e)?;
                }
            }
            "Route.with" => {
                let (Some(c), Some(d), Some(g)) = (ctx_of(ret), params.get(1).and_then(ctx_of), arg_types.first()) else { return Ok(()) };
                let Type::Fn { params: gp, ret: gr, .. } = self.resolve(g) else { return Ok(()) };
                let gp: Vec<Type> = gp.iter().map(|p| self.resolve(p)).collect();
                if let [outer, Type::Request] = &gp[..] {
                    self.expect(outer, &c, Expectation::new(args.first(), "the value an outer guard passes on to this guard".to_string()))?;
                }
                if let Type::Named { h, args: Some(a) } = &self.resolve(&gr)
                    && h == "Result"
                    && a.len() == 2
                {
                    let shown = self.show(&a[0]);
                    self.expect(&a[0], &d, Expectation::new(args.get(1), format!("the routes under this guard, which passes on {}", tick(&shown))))?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    /// The guard's value a handler takes first, if it takes one: None when it fits under any
    /// guard (it takes only a Request, nothing, or a type with `impl Extract`), Unit when it
    /// starts with a Request or an extractor and so must have no guard in front of it.
    fn handler_ctx(&self, t: &Type) -> Option<Type> {
        let Type::Fn { params, .. } = t else { return None };
        let wrapper = |p: &Type| matches!(p, Type::Named { h, args: Some(a) } if a.len() == 1 && matches!(h.as_str(), "Body" | "Query" | "Path" | "FormBody"));
        let w = Want { items: vec![], at: None, via: "Extract".to_string(), around: None };
        let extracted = |p: &Type| !matches!(self.own_impl("Extract", p, &w), Ok(None));
        // Not a handler at all: the Handler bound says why, so say nothing of guards here.
        if params.iter().skip(1).map(|p| self.zonk(p)).any(|p| !(matches!(p, Type::Request | Type::Var { .. }) || wrapper(&p) || extracted(&p))) {
            return None;
        }
        // Not `zonk`: a function the guard passes on keeps the effects still to be settled.
        let p0 = self.resolve(params.first()?);
        match &p0 {
            Type::Request if params.len() == 1 => None,
            Type::Request => Some(Type::Unit),
            Type::Var { .. } => None,
            _ if wrapper(&p0) => Some(Type::Unit),
            _ if extracted(&p0) => None,
            _ => Some(p0),
        }
    }

    /// The type of a built-in function that works on a table: it performs the effects of the table
    /// it is given, not `Db`.
    fn table_op(&mut self, name: &str, t: Type) -> Type {
        let Type::Fn { mut params, ret, mut eff } = t else { return t };
        if let Some(Type::Named { h, args: Some(args) }) = params.first_mut()
            && h == "Table"
            && args.len() == 2
            && name.starts_with("Table.")
        {
            let v = self.fresh_eff();
            for e in eff.iter_mut().filter(|e| *e == "Db") {
                e.clone_from(&v);
            }
            args.push(Type::of_effects(vec![v]));
        }
        Type::Fn { params, ret, eff }
    }

    /// The effect of a call on a known target: Table ops on a named table perform Db<table>,
    /// Http.read on a declared origin performs Http<origin>, and Http.send, Http.forward or
    /// Net.connect performs Net<origin>; on an origin made as the program runs, `<public>`.
    fn narrow(&self, f: &Expr, args: &[Expr], eff: &[String]) -> Vec<String> {
        let ExprKind::Builtin { name, .. } = &f.k else { return eff.to_vec() };
        let a0 = args.first();
        if name.starts_with("Table.")
            && let Some(a0) = a0.filter(|a| matches!(a.k, ExprKind::Ref { .. } | ExprKind::BRef { .. }))
            && let Some(t) = self.env.table_name(a0)
        {
            // The variable for the effects of the table (see `table_op`) holds just this.
            return eff.iter().map(|x| if x.starts_with('?') { format!("Db<{t}>") } else { x.clone() }).collect();
        }
        if calls_origin(name) {
            // A declared origin names itself; any other (Origin.parse, a parameter) is known only as
            // the program runs, so the call may reach any public address: `<public>`.
            let target = match a0.map(|a| &a.k) {
                Some(ExprKind::Origin { h }) => h.clone(),
                _ => crate::core::PUBLIC.to_string(),
            };
            let base = effect_of_op(name);
            return eff.iter().map(|x| if *x == base { format!("{base}<{target}>") } else { x.clone() }).collect();
        }
        eff.to_vec()
    }

    /// A handler has one clause per operation, each with one name per parameter (S0331). Source is
    /// checked for this when it is read; a stored handler is checked here, because its effect may
    /// have changed since, and its clauses' variables are counted from these names.
    fn clauses_fit(&self, name: &str, sigs: &[(String, Type)], clauses: &[HandleClause], wrap: bool) -> CR<()> {
        let bad = |msg: String| Err(self.fail("S0331", msg, DiagParts::default(), &[]));
        for (i, c) in clauses.iter().enumerate() {
            let Some((_, Type::Fn { params, .. })) = sigs.iter().find(|(n, _)| *n == c.op) else {
                return bad(format!("{} has no operation {}", tick(name), tick(&c.op)));
            };
            if clauses[..i].iter().any(|b| b.op == c.op) {
                return bad(format!("{} is handled twice", tick(&c.op)));
            }
            if c.names.len() != params.len() {
                let s = if params.len() == 1 { "" } else { "s" };
                return bad(format!("{} takes {} parameter{s}, the clause names {}", tick(&c.op), params.len(), c.names.len()));
            }
        }
        let missing: Vec<String> = sigs.iter().filter(|(n, _)| !wrap && !clauses.iter().any(|c| c.op == *n)).map(|(n, _)| tick(n)).collect();
        if missing.is_empty() { Ok(()) } else { bad(format!("the handler does not handle {}", list(&missing))) }
    }

    /// Where `resume` may go in an operation clause: as its last step, or as the value of a
    /// `let` on the clause's own path (`let rest = resume(v); ...`), after which the clause may
    /// not resume again. A clause resumes at most once on any path.
    fn resume_tail(&mut self, e: &Expr, tail: bool, op: &str, never: bool) -> CR<()> {
        match &e.k {
            ExprKind::Let { value, body, .. } if tail && matches!(value.k, ExprKind::Resume { .. }) => {
                self.resume_tail(value, true, op, never)?;
                if let Some(again) = find_resume(body) {
                    let saved = self.at.clone();
                    if let Some(sp) = &again.span {
                        self.at = Some(sp.clone());
                    }
                    let err = self.fail(
                        "S0332",
                        "a clause can resume only once",
                        DiagParts::default().label("a second `resume` after the first").note(
                            "`resume` runs the rest of the handled code, which can happen only once; resuming more than once (for backtracking or search) is not supported yet",
                        ),
                        &[],
                    );
                    self.at = saved;
                    return Err(err);
                }
                Ok(())
            }
            ExprKind::Resume { v, s } => {
                if !tail || never {
                    let saved = self.at.clone();
                    if let Some(sp) = &e.span {
                        self.at = Some(sp.clone());
                    }
                    let err = if never {
                        self.fail(
                            "S0332",
                            format!("{} never returns, so its clause cannot resume", tick(op)),
                            DiagParts::default().label("end the `handle` with a value instead"),
                            &[],
                        )
                    } else {
                        self.fail(
                            "S0332",
                            "`resume` must be a clause's last step, or the value of a `let` on its path",
                            DiagParts::default().label("not in tail position").note(
                                "write `let rest = resume(v);` to carry on after the rest of the handled code has run, with `rest` the value it ended with",
                            ),
                            &[],
                        )
                    };
                    self.at = saved;
                    return Err(err);
                }
                self.resume_tail(v, false, op, never)?;
                if let Some(s) = s {
                    self.resume_tail(s, false, op, never)?;
                }
                Ok(())
            }
            ExprKind::If { c, t, e: el } => {
                self.resume_tail(c, false, op, never)?;
                self.resume_tail(t, tail, op, never)?;
                self.resume_tail(el, tail, op, never)
            }
            ExprKind::Match { scrut, cases, .. } => {
                self.resume_tail(scrut, false, op, never)?;
                for c in cases {
                    self.resume_tail(&c.body, tail, op, never)?;
                }
                Ok(())
            }
            ExprKind::Let { value, body, .. } => {
                self.resume_tail(value, false, op, never)?;
                self.resume_tail(body, tail, op, never)
            }
            ExprKind::Handle { state, body, ret, .. } => {
                if let Some(s) = state {
                    self.resume_tail(&s.init, false, op, never)?;
                }
                self.resume_tail(body, false, op, never)?;
                if let Some(r) = ret {
                    self.resume_tail(&r.body, false, op, never)?;
                }
                Ok(())
            }
            _ => {
                for c in crate::core::children(e) {
                    self.resume_tail(c, false, op, never)?;
                }
                Ok(())
            }
        }
    }

    fn trait_def(&self, key: &str) -> CR<Arc<TypeDef>> {
        self.type_def(key)
    }

    fn trait_name(&self, key: &str) -> String {
        if builtin_typedef(key).is_some() { key.to_string() } else { self.env.type_name(key) }
    }

    /// The variable a callee's type parameter was instantiated to (fresh if it does not appear in the signature).
    fn param_var(&mut self, m: &mut HashMap<String, Type>, k: &str) -> Type {
        if let Some(t) = m.get(k) {
            return t.clone();
        }
        let t = self.fresh();
        m.insert(k.to_string(), t.clone());
        t
    }

    /// The decoder (`Request.decode`, ...) whose result type is this still-unknown type, if any
    /// (see `DECODERS`).
    fn decoded_by(&self, t: &Type) -> Option<String> {
        let t = self.zonk_ro(t);
        self.wants.values().find(|w| DECODERS.contains(&w.via.as_str()) && w.items.iter().any(|it| self.zonk_ro(&it.ty) == t)).map(|w| w.via.clone())
    }

    fn want(&mut self, node: &Expr, items: Vec<WantItem>, via: String) {
        // A route's handler or guard runs when a request comes in.
        let handlers = items.iter().filter(|it| it.trait_ == "Handler");
        self.later.extend(handlers.map(|it| Later { name: via.clone(), kept: it.ty.clone(), at: self.at.clone() }));
        self.wants.insert(key(node), Want { items, at: self.at.clone(), via, around: None });
    }

    /// `f(x, using byPlan)`: a named impl fills the first matching bound of f.
    fn apply_using(&mut self, f: &Expr, using: &[Expr]) -> CR<()> {
        let callee = self.callee_name(f);
        for u in using {
            let saved = self.at.clone();
            if let Some(s) = &u.span {
                self.at = Some(s.clone());
            }
            let r = self.apply_one_using(f, u, &callee);
            self.at = saved;
            r?;
        }
        Ok(())
    }

    fn apply_one_using(&mut self, f: &Expr, u: &Expr, callee: &str) -> CR<()> {
        let d = self.env.term_def(u);
        let name = self.env.term_name(u).unwrap_or_else(|| "this".into());
        let Some(d) = d.filter(|d| d.impl_.is_some()) else {
            return Err(self.fail("S0325", format!("{} is not an impl", tick(&name)), DiagParts::default().label("`using` takes the name of an impl"), &[]));
        };
        if !flat_bounds(d.tparams.as_deref()).is_empty() {
            return Err(self.fail(
                "S0325",
                format!("{} has trait bounds of its own, which `using` cannot fill yet", tick(&name)),
                DiagParts::default().label("an impl with bounds"),
                &[],
            ));
        }
        let Some(w) = self.wants.get(&key(f)).cloned() else {
            return Err(self.fail(
                "S0325",
                format!("{} has no trait bounds, so there is nothing for {} to fill", tick(callee), tick(&name)),
                DiagParts::default().label("not needed here"),
                &[],
            ));
        };
        let ret = match &d.sig {
            Type::Fn { ret, .. } => (**ret).clone(),
            t => t.clone(),
        };
        let ut = self.inst(&ret, &mut HashMap::new());
        let itrait = d.impl_.as_ref().unwrap().trait_.clone();
        let Some(idx) = w.items.iter().position(|it| it.trait_ == itrait && it.given.is_none()) else {
            let tn = self.trait_name(&itrait);
            let bounds: Vec<String> = w.items.iter().map(|it| tick(&self.trait_name(&it.trait_))).collect();
            return Err(self.fail(
                "S0325",
                format!("{} has no {} bound for {} to fill", tick(callee), tick(&tn), tick(&name)),
                DiagParts::default().label(format!("an impl of {}", tick(&tn))).notes(vec![format!("{} is bounded by {}", tick(callee), list(&bounds))]),
                &[],
            ));
        };
        if values_depend_on(&itrait)
            && let Some(callee_def) = self.env.term_def(f)
            && let Some((i, _)) = flat_bounds(callee_def.tparams.as_deref()).get(idx)
            && let Some(held) = self.opaque_of(&callee_def.sig, *i as u32, &mut HashSet::new())
        {
            let (tn, held) = (tick(&self.trait_name(&itrait)), tick(&held));
            return Err(self.fail(
                "S0325",
                format!("{} needs the {tn} that every {held} is made with", tick(callee)),
                DiagParts::default()
                    .label(format!("another {tn}, for this call only"))
                    .note(format!("{held} is opaque, so its functions can count on one {tn} for a type: what one puts in, another has to find"))
                    .help(vec![Help::msg(format!("give the type its own {tn} for all code, or wrap it in a type that has another"))]),
                &[],
            ));
        }
        let arg0 = match &ut {
            Type::Named { args: Some(a), .. } if !a.is_empty() => a[0].clone(),
            _ => Type::Unit,
        };
        let item_ty = w.items[idx].ty.clone();
        self.expect(&arg0, &item_ty, Expectation::new(Some(u), "the impl given with `using`"))?;
        if let Some(w) = self.wants.get_mut(&key(f)) {
            w.items[idx].given = Some(u.clone());
        }
        Ok(())
    }

    /// An opaque type that `t` is made of and that is given the type parameter `i`, by name:
    /// `std.Map` for the `k` of `List<std.Map<k, v>>`.
    fn opaque_of(&self, t: &Type, i: u32, seen: &mut HashSet<(String, u32)>) -> Option<String> {
        match t {
            Type::List { a } | Type::Option { a } => self.opaque_of(a, i, seen),
            Type::Fn { params, ret, eff } => {
                let effects = || eff.iter().filter(|e| is_local_eff(e)).map(|e| parse_local_eff(e));
                params
                    .iter()
                    .chain([&**ret])
                    .find_map(|x| self.opaque_of(x, i, seen))
                    .or_else(|| effects().find_map(|(h, args)| self.opaque_in(&h, &args, i, seen)))
            }
            Type::Named { h, args } => self.opaque_in(h, args.as_deref().unwrap_or_default(), i, seen),
            _ => None,
        }
    }

    /// [`Checker::opaque_of`] for the type (or effect) `h` with these arguments. Each of its own
    /// parameters is looked at once.
    fn opaque_in(&self, h: &str, args: &[Type], i: u32, seen: &mut HashSet<(String, u32)>) -> Option<String> {
        args.iter().find_map(|a| self.opaque_of(a, i, seen)).or_else(|| {
            args.iter().enumerate().find_map(|(j, a)| {
                let mut given = false;
                walk_type(a, &mut |x| given |= matches!(x, Type::Param { i: p } if p == &i));
                if !given || !seen.insert((h.to_string(), j as u32)) {
                    return None;
                }
                let td = self.type_def(h).ok()?;
                if td.opaque.is_some() {
                    return builtin_typedef(h).is_none().then(|| self.env.type_name(h));
                }
                let parts = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
                parts.into_iter().find_map(|t| self.opaque_of(&unself(t, h), j as u32, seen))
            })
        })
    }

    /// A type that comes with a library keeps the `Eq`, `Order` and `Hash` it has there, or has
    /// none: the library's own code can't use one written here, and may get one later. It keeps a
    /// built-in `Encode` and `Decode` too. So does the language's `Pair`, whoever declares it.
    fn check_impl(&mut self, d: &TermDef) -> CR<()> {
        if let Some(im) = d.impl_.as_ref().filter(|im| im.trait_ == "Column")
            && let Type::Fn { ret, .. } = &d.sig
            && let Type::Named { args: Some(args), .. } = &**ret
            && let [head] = &args[..]
        {
            return self.check_column_impl(d, im.named, head);
        }
        if let Some(im) = d.impl_.as_ref().filter(|im| matches!(im.trait_.as_str(), "FieldAttribute" | "Attributes")) {
            return self.check_attribute_impl(d, im.trait_ == "FieldAttribute", im.named);
        }
        let Some(im) = d.impl_.as_ref().filter(|im| !im.named && has_to_agree(&im.trait_) && builtin_typedef(&im.trait_).is_some()) else { return Ok(()) };
        let Type::Fn { ret, .. } = &d.sig else { return Ok(()) };
        let Type::Named { args: Some(args), .. } = &**ret else { return Ok(()) };
        let Some(head @ Type::Named { h, .. }) = args.first() else { return Ok(()) };
        let (whose, label) = match self.env.in_library(h) {
            true => ("a library", "a library's type"),
            false if is_pair(h) => ("the language", "a type of the language"),
            false => return Ok(()),
        };
        let w = Want { items: vec![], at: self.at.clone(), via: String::new(), around: None };
        let built_in = self.check_derivable(&im.trait_, h, &mut HashSet::new(), &w).is_ok();
        if !built_in && !only_from_its_library(&im.trait_) {
            return Ok(());
        }
        let (tn, name) = (self.trait_name(&im.trait_), self.env.type_name(h));
        let (what, note) = if built_in {
            (
                format!("{} already has {}", tick(&name), tick(&tn)),
                format!("{} comes with {whose}, whose code uses the built-in {} for it", tick(&name), tick(&tn)),
            )
        } else {
            (
                format!("only its library can give {} {}", tick(&name), tick(&tn)),
                format!("all code has to agree on the {} of a type, and the library's can't use one written here", tick(&tn)),
            )
        };
        Err(self.fail(
            "S0323",
            what,
            DiagParts { span: d.spans.as_ref().map(|s| s.name), ..Default::default() }.label(label).note(note).help(vec![Help::msg(format!(
                "name the impl, as in {}, and pass it with `using`, or wrap the type in one of your own",
                tick(&format!("impl mine: {tn}<{}>", self.show(head)))
            ))]),
            &[],
        ))
    }

    /// The impls behind attributes say nothing about their type parameters, and that a type is an
    /// attribute is true of all its values.
    fn check_attribute_impl(&mut self, d: &TermDef, marker: bool, named: bool) -> CR<()> {
        let head = impl_head(d).cloned().unwrap_or(Type::Unit);
        let args = if let Type::Named { args: Some(args), .. } = &head { &args[..] } else { &[] };
        let plain = args.iter().enumerate().all(|(i, a)| *a == Type::Param { i: i as u32 });
        let (tn, shown) = (if marker { "FieldAttribute" } else { "Attributes" }, self.show(&head));
        let (msg, label) = if marker && named {
            (format!("an impl of `{tn}` has no name"), "a type is an attribute or isn't")
        } else if !flat_bounds(d.tparams.as_deref()).is_empty() || !plain {
            (format!("an impl of `{tn}` is for a type with any type parameters"), "not for every use of the type")
        } else if marker && args.len() > 1 {
            (format!("{} can't be an attribute", tick(&shown)), "an attribute has at most one type parameter, the type of the field")
        } else {
            return Ok(());
        };
        let parts = DiagParts { span: d.spans.as_ref().map(|s| s.name), ..Default::default() }.label(label);
        Err(self.fail("S0323", msg, parts, &[]))
    }

    /// Fill in the dictionaries the checker chose, once every type is known.
    fn elaborate(&mut self, e: &Expr) -> CR<Expr> {
        if self.list_joins.contains(&key(e)) {
            return Ok(Expr { k: ExprKind::Builtin { name: "List.concat".into(), d: None }, span: e.span.clone() });
        }
        let w = self.wants.get(&key(e)).cloned();
        let r: Expr = if let Some(w) = &w {
            let saved = self.at.clone();
            self.at = w.at.clone();
            let ds: CR<Vec<Expr>> = w
                .items
                .iter()
                .map(|it| match &it.given {
                    Some(g) => Ok(Expr::new(g.k.clone())),
                    None => self.dict_for(&it.trait_, &it.ty, w),
                })
                .collect();
            self.at = saved;
            let ds = ds?;
            let k = match &e.k {
                ExprKind::Method { trait_, m, .. } => ExprKind::Method { trait_: trait_.clone(), m: m.clone(), d: ds.into_iter().next().map(Box::new) },
                ExprKind::Ref { h, .. } => ExprKind::Ref { h: h.clone(), d: Some(ds) },
                ExprKind::CRef { i, .. } => ExprKind::CRef { i: *i, d: Some(ds) },
                ExprKind::BRef { name, .. } => ExprKind::BRef { name: name.clone(), d: Some(ds) },
                ExprKind::Builtin { name, .. } => {
                    let plain = if let [d] = &ds[..] { plain_dict(d) } else { None };
                    let left_out = match (plain, left_out_of(name)) {
                        (Some((trait_, ty)), Some(tr)) if tr == trait_ => {
                            self.plain.push((tr, ty.clone(), w.at.as_deref().map(NodeSpan::span)));
                            true
                        }
                        // These are in one order, for all code (S0323).
                        (Some((_, Type::Int | Type::Text)), _) => compares_order(name),
                        _ => false,
                    };
                    ExprKind::Builtin { name: name.clone(), d: (!left_out).then_some(ds) }
                }
                k => k.clone(),
            };
            Expr { k, span: e.span.clone() }
        } else {
            match &e.k {
                ExprKind::Ref { h, d: Some(_) } => Expr { k: ExprKind::Ref { h: h.clone(), d: None }, span: e.span.clone() },
                ExprKind::BRef { name, d: Some(_) } => Expr { k: ExprKind::BRef { name: name.clone(), d: None }, span: e.span.clone() },
                ExprKind::CRef { i, d: Some(_) } => Expr { k: ExprKind::CRef { i: *i, d: None }, span: e.span.clone() },
                ExprKind::Builtin { name, d: Some(_) } => Expr { k: ExprKind::Builtin { name: name.clone(), d: None }, span: e.span.clone() },
                ExprKind::Method { trait_, m, d: Some(_) } => {
                    Expr { k: ExprKind::Method { trait_: trait_.clone(), m: m.clone(), d: None }, span: e.span.clone() }
                }
                _ => {
                    // Dictionaries are not walked again: they are already final.
                    if matches!(e.k, ExprKind::Derive { .. } | ExprKind::Dict { .. }) {
                        return Ok(e.clone());
                    }
                    return self.elaborate_children(e);
                }
            }
        };
        Ok(r)
    }

    /// A lambda parameter written without a type, with the type the checker found for it.
    fn written_param(&mut self, p: &Param, t: &Type, lam: &Expr) -> CR<Param> {
        if !p.inferred {
            return Ok(p.clone());
        }
        let t = self.zonk(t);
        if has_var(&t) {
            let saved = self.at.clone();
            if lam.span.is_some() {
                self.at = lam.span.clone();
            }
            let err = self.fail(
                "S0308",
                format!("cannot tell the type of parameter {}", tick(&p.n)),
                DiagParts::default().label("the checker cannot tell the type here").help(vec![Help::msg(format!(
                    "write its type, as in `fn({}: Int) => ...`, or pass the lambda straight to the function that uses it",
                    p.n
                ))]),
                &[],
            );
            self.at = saved;
            return Err(err);
        }
        Ok(Param { n: p.n.clone(), t, inferred: true })
    }

    /// Rebuild `e` with each direct child elaborated (the children are the original nodes, so wants still match).
    fn elaborate_children(&mut self, e: &Expr) -> CR<Expr> {
        let el = |x: &Expr, c: &mut Checker| c.elaborate(x);
        let k = match &e.k {
            // A path used as a getter runs as `fn(x) => Field.get(.path, x)`, and prints back as the path.
            ExprKind::FieldPath { .. } if self.getters.contains_key(&key(e)) => {
                let r = self.zonk(&self.getters[&key(e)]);
                let get = Expr::new(ExprKind::Call {
                    f: Box::new(Expr::new(ExprKind::Builtin { name: "Field.get".into(), d: None })),
                    args: vec![Expr { k: e.k.clone(), span: e.span.clone() }, Expr::new(ExprKind::Local { i: 0 })],
                    using: None,
                    pipe: false,
                });
                ExprKind::Lam { params: vec![Param { n: "x".into(), t: r, inferred: true }], body: Box::new(get) }
            }
            ExprKind::Call { f, args, using, pipe } => ExprKind::Call {
                f: Box::new(el(f, self)?),
                args: args.iter().map(|a| el(a, self)).collect::<CR<_>>()?,
                using: match using {
                    Some(u) => Some(u.iter().map(|a| el(a, self)).collect::<CR<_>>()?),
                    None => None,
                },
                pipe: *pipe,
            },
            ExprKind::Lam { params, body } => {
                let params = match self.lam_params.get(&key(e)).cloned() {
                    Some(ts) => params.iter().zip(ts).map(|(p, t)| self.written_param(p, &t, e)).collect::<CR<Vec<_>>>()?,
                    None => params.clone(),
                };
                ExprKind::Lam { params, body: Box::new(el(body, self)?) }
            }
            ExprKind::Let { n, t, value, body, fields } => {
                let value = Box::new(el(value, self)?);
                ExprKind::Let { n: n.clone(), t: t.clone(), value, body: Box::new(el(body, self)?), fields: *fields }
            }
            ExprKind::If { c, t, e: x } => {
                let c = Box::new(el(c, self)?);
                let t = Box::new(el(t, self)?);
                ExprKind::If { c, t, e: Box::new(el(x, self)?) }
            }
            ExprKind::Match { scrut, cases, let_else } => {
                let scrut = Box::new(el(scrut, self)?);
                let cases = cases.iter().map(|c| Ok(Case { pat: c.pat.clone(), body: el(&c.body, self)?, span: None })).collect::<CR<_>>()?;
                ExprKind::Match { scrut, cases, let_else: *let_else }
            }
            ExprKind::Record { type_, fields, short } => {
                let done = fields.iter().map(|(n, x)| Ok((n.clone(), el(x, self)?))).collect::<CR<Vec<_>>>()?;
                let fields = match self.field_effs.get(&key(e)) {
                    Some(effs) => in_order(done, |i| !self.held(&effs[i].iter().cloned().collect::<Vec<_>>()).is_empty() || may_leave(&fields[i].1)),
                    None => done,
                };
                ExprKind::Record { type_: type_.clone(), fields, short: short.clone() }
            }
            ExprKind::Field { e: x, name } => ExprKind::Field { e: Box::new(el(x, self)?), name: name.clone() },
            ExprKind::Ctor { type_, ctor, args, as_fn } => {
                ExprKind::Ctor { type_: type_.clone(), ctor: ctor.clone(), args: args.iter().map(|a| el(a, self)).collect::<CR<_>>()?, as_fn: *as_fn }
            }
            ExprKind::List { items } => ExprKind::List { items: items.iter().map(|a| el(a, self)).collect::<CR<_>>()? },
            ExprKind::Try { e: x } => ExprKind::Try { e: Box::new(el(x, self)?) },
            ExprKind::Handle { eff, args, state, body, ops, ret } => {
                let state = match state {
                    Some(s) => Some(Box::new(HandleState { n: s.n.clone(), init: Box::new(el(&s.init, self)?), t: s.t.clone() })),
                    None => None,
                };
                let body = Box::new(el(body, self)?);
                let ops = ops.iter().map(|c| Ok(HandleClause { op: c.op.clone(), names: c.names.clone(), body: el(&c.body, self)? })).collect::<CR<_>>()?;
                let ret = match ret {
                    Some(r) => Some(Box::new(HandleClause { op: r.op.clone(), names: r.names.clone(), body: el(&r.body, self)? })),
                    None => None,
                };
                ExprKind::Handle { eff: eff.clone(), args: args.clone(), state, body, ops, ret }
            }
            ExprKind::Resume { v, s } => {
                let v = Box::new(el(v, self)?);
                ExprKind::Resume {
                    v,
                    s: match s {
                        Some(s) => Some(Box::new(el(s, self)?)),
                        None => None,
                    },
                }
            }
            // References with dictionaries never reach here (handled in elaborate); leaves stay.
            k => k.clone(),
        };
        Ok(Expr { k, span: e.span.clone() })
    }

    /// The dictionary of a trait at a type: a bound of this definition, an impl, or the type's structure.
    fn dict_for(&mut self, trait_: &str, t0: &Type, w: &Want) -> CR<Expr> {
        let mut t = self.zonk(t0);
        if trait_ == "Encode" || left_out_of(&w.via) == Some(trait_) {
            // Nothing says what `Json.from([])` or `xs == []` is a list of, as no value of that type is there.
            t = map_type(t, &mut |x| if matches!(x, Type::Var { .. }) { Type::Unit } else { x });
        }
        let tn = self.trait_name(trait_);
        if matches!(t, Type::Var { .. }) {
            // A decoder is chosen by the type the caller wants back, so say where that type goes.
            let decoder = DECODERS.contains(&w.via.as_str());
            let (label, help) = if decoder {
                (
                    format!("{} decodes into the type the caller wants back, and nothing here says which", tick(&w.via)),
                    format!(
                        "annotate the binding with the record to decode into, as in `let body: NewNote = {}(req)?;`",
                        if w.via == "Decode.decode" { "Request.decode" } else { w.via.as_str() }
                    ),
                )
            } else {
                ("the type here is not known yet".to_string(), "annotate the value with a concrete type, as in `let xs: List<Int> = [];`".to_string())
            };
            return Err(self.fail(
                "S0324",
                format!("cannot tell which {} impl {} uses", tick(&tn), tick(&w.via)),
                DiagParts::default().label(label).help(vec![Help::msg(help)]),
                &[],
            ));
        }
        if let Type::Param { i } = t {
            if let Some(k) = self.bounds.iter().position(|(bi, bt)| *bi == i as usize && bt == trait_) {
                return Ok(Expr::new(ExprKind::Dict { i: k as u32 }));
            }
            let pn = self.tnames.get(i as usize).cloned().unwrap_or_else(|| format!("t{i}"));
            return Err(self.fail(
                "S0321",
                format!("type parameter {} has no {} bound", tick(&pn), tick(&tn)),
                DiagParts::default()
                    .label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{pn}>"))))
                    .help(vec![Help::msg(format!("add the bound to the type parameter: {}", tick(&format!("<{pn}: {tn}>"))))]),
                &[],
            ));
        }
        match trait_ {
            "Column" => return self.column_dict(&t, w),
            "Attributes" => return self.attributes_dict(&t, w),
            "FieldAttribute" => return self.attribute_dict(&t, w),
            _ => {}
        }
        if let Some(i) = self.impl_of(trait_, &t, w)? {
            return Ok(i);
        }
        if tables().derivable_traits.contains(trait_) {
            return self.derive_dict(trait_, &t, w);
        }
        if tables().leaf_traits.contains_key(trait_) {
            return self.leaf_dict(trait_, &t, w);
        }
        if trait_ == "Form" {
            return self.form_dict(&t, w);
        }
        if trait_ == "Handler" {
            return self.handler_dict(&t, w);
        }
        let shown = self.show(&t);
        // A table with an impl that is only for what other tables perform.
        let (help, notes) = match (table_effects(&t), &t, self.env.impl_for(trait_, "Table")) {
            (Some(_), Type::Named { h, args: Some(a) }, Some((r, _))) if a.len() >= 2 => {
                let name = self.env.term_name(&r).map_or_else(|| "its impl for tables".to_string(), |n| tick(&n));
                let any = self.show(&Type::Named { h: h.clone(), args: Some(a[..2].to_vec()) });
                let any = any.strip_suffix('>').unwrap_or(&any);
                (
                    format!("write the impl for tables with any effects: {}", tick(&format!("impl<e> {tn}<{any}, {{e}}>> {{ ... }}"))),
                    vec![format!("{name} is for tables of another type, or with other effects")],
                )
            }
            _ => (format!("write one: {}", tick(&format!("impl {tn}<{shown}> {{ ... }}"))), vec![]),
        };
        Err(self.fail(
            "S0321",
            format!("no impl of {} for {}", tick(&tn), tick(&shown)),
            DiagParts::default().label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{shown}>")))).notes(notes).help(vec![Help::msg(help)]),
            &[],
        ))
    }

    /// The canonical impl for a type, applied to the dictionaries its own bounds need.
    fn impl_of(&mut self, trait_: &str, t: &Type, w: &Want) -> CR<Option<Expr>> {
        let Some((r, bounds)) = self.own_impl(trait_, t, w)? else { return Ok(None) };
        let inside = Want { around: None, ..w.clone() };
        let ds = bounds.iter().map(|(tr, ty)| self.dict_for(tr, ty, &inside)).collect::<CR<Vec<_>>>()?;
        let d = (!ds.is_empty()).then_some(ds);
        Ok(Some(Expr::new(match r.k {
            ExprKind::Ref { h, .. } => ExprKind::Ref { h, d },
            ExprKind::BRef { name, .. } => ExprKind::BRef { name, d },
            k => k,
        })))
    }

    /// The canonical impl for a type, and what its own bounds need: which trait, of which type.
    fn own_impl(&self, trait_: &str, t: &Type, w: &Want) -> CR<Option<(Expr, Needs)>> {
        let Some(k) = head_key(t) else { return Ok(None) };
        let Some((r, def)) = self.env.impl_for(trait_, &k) else { return Ok(None) };
        let Some(head) = impl_head(&def) else { return Ok(None) };
        let mut sub: HashMap<u32, Type> = HashMap::new();
        let gives = self.trait_def(trait_).map(|d| gives_itself(&d))?;
        match self.match_head(head, t, gives, &mut sub) {
            Fit::Yes => {}
            Fit::No => return Ok(None),
            Fit::Depends => return Err(self.depends(trait_, &r, head, t, w)),
        }
        let of = |i: usize| sub.get(&(i as u32)).cloned().unwrap_or(Type::Var { id: u32::MAX });
        let bounds = flat_bounds(def.tparams.as_deref()).into_iter().map(|(i, tr)| (tr, of(i))).collect();
        Ok(Some((r, bounds)))
    }

    /// The error of code whose type parameters decide whether `impl_`, an impl for some uses of a
    /// generic type only, is the one. Its callers would pick it where this code can't.
    fn depends(&self, trait_: &str, impl_: &Expr, head: &Type, t: &Type, w: &Want) -> CErr {
        let tn = self.trait_name(trait_);
        let (shown, own) = (self.show(t), self.show(head));
        let name = self.env.term_name(impl_).unwrap_or_else(|| format!("{tn}<{own}>"));
        self.fail(
            "S0324",
            format!("cannot tell which {} impl {} uses", tick(&tn), tick(&w.via)),
            DiagParts::default()
                .label(format!("{} may be {}, which has an impl of its own", tick(&shown), tick(&own)))
                .note(format!("{} is for {} alone, and code for every {} can't pick it", tick(&name), tick(&own), tick(&shown)))
                .help(vec![Help::msg(format!("write the impl for every {} instead, with type parameters", tick(&shown)))]),
            &[],
        )
    }

    /// Match an impl head (with type parameters) against the type an impl is needed for, which
    /// can have type parameters too: those of the code being checked. `gives`: the impl can give
    /// out a value of this type, so one that performs more than `t` says would go unseen.
    fn match_head(&self, pat: &Type, t: &Type, gives: bool, sub: &mut HashMap<u32, Type>) -> Fit {
        let t = self.zonk(t);
        if let Type::Param { i } = pat {
            let Some(prev) = sub.get(i) else {
                sub.insert(*i, t);
                return Fit::Yes;
            };
            return may_be(&self.zonk(prev), &t);
        }
        if matches!(t, Type::Param { .. }) {
            return Fit::Depends;
        }
        if type_tag(pat) != type_tag(&t) {
            return Fit::No;
        }
        match (pat, &t) {
            (Type::List { a: p }, Type::List { a: x }) | (Type::Option { a: p }, Type::Option { a: x }) => self.match_head(p, x, gives, sub),
            (Type::Named { h: ph, args: pa }, Type::Named { h: th, args: ta }) => {
                if ph != th {
                    return Fit::No;
                }
                if let ("Table", Some([pk, pr, ..]), Some([k, r, ..])) = (&ph[..], pa.as_deref(), ta.as_deref()) {
                    let (own, has) = (table_effects(pat).unwrap_or_default(), table_effects(&t).unwrap_or_default());
                    return self.match_head(pk, k, true, sub).and(|| self.match_head(pr, r, true, sub)).and(|| match_table(&own, &has, gives, sub));
                }
                self.match_heads(pa.as_deref().unwrap_or_default(), ta.as_deref().unwrap_or_default(), sub)
            }
            // `impl<e> Close<Setup<{e}>>` is for any effects.
            (Type::Fn { ret, eff, .. }, Type::Fn { eff: te, .. })
                if ret.is_effects_mark()
                    && t.as_effects().is_some()
                    && let [e] = &eff[..]
                    && is_eff_param(e) =>
            {
                match_eff_param(e, te, sub)
            }
            (Type::Fn { params: pa, ret: pr, eff: pe }, Type::Fn { params: ta, ret: tr, eff: te }) => {
                self.match_heads(pa, ta, sub).and(|| self.match_head(pr, tr, true, sub)).and(|| self.match_effects(pe, te, sub))
            }
            _ => Fit::Yes,
        }
    }

    /// Match the arguments of a type. How it uses them is not looked into, so they have to be the
    /// same, as those of a value that is given out.
    fn match_heads(&self, pats: &[Type], ts: &[Type], sub: &mut HashMap<u32, Type>) -> Fit {
        if pats.len() != ts.len() {
            return Fit::No;
        }
        pats.iter().zip(ts).fold(Fit::Yes, |fit, (p, t)| fit.and(|| self.match_head(p, t, true, sub)))
    }

    /// Match the effects of a function in an impl head: the same ones, no more and no fewer.
    fn match_effects(&self, pat: &[String], effects: &[String], sub: &mut HashMap<u32, Type>) -> Fit {
        let mut same = |p: &String, e: &String| {
            if !is_local_eff(p) || !is_local_eff(e) {
                return if p == e && !is_eff_param(p) { Fit::Yes } else { Fit::No };
            }
            let ((ph, pa), (eh, ea)) = (parse_local_eff(p), parse_local_eff(e));
            if ph == eh { self.match_heads(&pa, &ea, sub) } else { Fit::No }
        };
        // An effect parameter of the code being checked can stand for whatever is missing.
        let open = effects.iter().any(|e| is_eff_param(e));
        let missing = if open { Fit::Depends } else { Fit::No };
        let mut fit = if open { Fit::Depends } else { Fit::Yes };
        for p in pat {
            let best = effects.iter().map(|e| same(p, e)).max().unwrap_or(Fit::No);
            fit = fit.and(|| best.max(missing));
        }
        for e in effects.iter().filter(|e| !is_eff_param(e)) {
            fit = fit.and(|| pat.iter().map(|p| same(p, e)).max().unwrap_or(Fit::No));
        }
        fit
    }

    /// A builtin trait from a type's structure.
    fn derive_dict(&mut self, trait_: &str, t: &Type, w: &Want) -> CR<Expr> {
        let mut d = Slots::default();
        let ty = self.desc_derive(trait_, t, t, w, &mut d)?;
        if d.impl_inside {
            return self.derive_through(trait_, t, w);
        }
        Ok(Expr::new(ExprKind::Derive { trait_: trait_.to_string(), ty, d: d.dicts }))
    }

    /// A builtin trait from the structure of a type that has types inside with impls of their
    /// own: those say what the trait does with their part (see `DerivedDict`).
    fn derive_through(&mut self, trait_: &str, t: &Type, w: &Want) -> CR<Expr> {
        self.through(trait_, trait_, t, w, |c, found| c.look_inside(trait_, t, found, w))
    }

    /// The dictionary of `trait_` for `t` with the impls of `by` that `look` finds inside.
    fn through(&mut self, trait_: &str, by: &str, t: &Type, w: &Want, look: impl FnOnce(&mut Self, &mut Inside) -> CR<()>) -> CR<Expr> {
        if self.deriving.iter().any(|(tr, x)| tr == trait_ && x == t) {
            let around = self.deriving.last().map_or(by, |(tr, _)| if tr == trait_ { by } else { tr }).to_string();
            let (tn, around, shown) = (self.trait_name(trait_), self.trait_name(&around), self.show(t));
            return Err(self.own_needed(
                trait_,
                t,
                w,
                format!("its {} is made with its {}, which is made with its {}", tick(&tn), tick(&around), tick(&tn)),
                &shown,
            ));
        }
        if self.deriving.is_empty() {
            self.looked_inside = 0;
        }
        self.deriving.push((trait_.to_string(), t.clone()));
        let mut found = Inside::default();
        let r = look(self, &mut found);
        self.deriving.pop();
        r?;
        let mut params: Vec<u32> = vec![];
        walk_type(t, &mut |x| match x {
            Type::Param { i } if !params.contains(i) => params.push(*i),
            _ => {}
        });
        let place = |t: &Type| {
            map_type(erase_effect_args(t.clone()), &mut |x| match x {
                Type::Param { i } => Type::Param { i: params.iter().position(|p| *p == i).unwrap_or_default() as u32 },
                x => x,
            })
        };
        let dicts = params.iter().map(|i| self.dict_for(by, &Type::Param { i: *i }, w)).collect::<CR<_>>()?;
        let others = found.others.into_iter().map(|(trait_, t, e)| Expr::new(ExprKind::Derive { trait_, ty: place(&t), d: vec![e] })).collect();
        Ok(Expr::new(ExprKind::Derive { trait_: trait_.to_string(), ty: place(t), d: DerivedDict::join(dicts, found.impls, others) }))
    }

    /// Find the impls of `trait_` that a value of type `t` can meet, by going through all types
    /// inside. Those without one were found to have the trait from their structure.
    fn look_inside(&mut self, trait_: &str, t: &Type, found: &mut Inside, w: &Want) -> CR<()> {
        let (h, args) = match t {
            Type::List { a } | Type::Option { a } => return self.look_inside(trait_, a, found, w),
            Type::Named { h, args } if !found.seen.contains(t) => (h, args.as_deref().unwrap_or_default()),
            _ => return Ok(()),
        };
        let too_much = if type_depth(t) > DEEPEST_INSIDE {
            Some(format!("there are types inside that are nested more than {DEEPEST_INSIDE} deep"))
        } else {
            (self.looked_inside == MOST_INSIDE).then(|| format!("there are more than {MOST_INSIDE} types inside"))
        };
        if let Some(why) = too_much {
            let (tr, whole) = self.deriving.first().cloned().unwrap_or_else(|| (trait_.to_string(), t.clone()));
            let shown = self.show(&whole);
            return Err(self.own_needed(&tr, &whole, w, why, &shown));
        }
        self.looked_inside += 1;
        found.seen.push(t.clone());
        let Some((r, bounds)) = self.own_impl(trait_, t, w)? else {
            // Its impl is for other uses of the type, so it needs a structure to have the trait from.
            if self.env.impl_for(trait_, h).is_some() {
                self.desc_derive(trait_, t, t, w, &mut Slots::default())?;
            }
            let td = self.type_def(h)?;
            if td.opaque.is_none() {
                for x in FieldTypes::of(&td, h, args).all() {
                    self.look_inside(trait_, x, found, w)?;
                }
            }
            return args.iter().try_for_each(|a| self.look_inside(trait_, a, found, w));
        };
        if !found.impls.contains(&r) {
            found.impls.push(r);
        }
        let inside = Want { around: None, ..w.clone() };
        for (tr, ty) in bounds {
            if tr == trait_ {
                self.desc_derive(trait_, &ty, &ty, &inside, &mut Slots::default())?;
                self.look_inside(trait_, &ty, found, w)?;
            } else if !found.others.iter().any(|(x, y, _)| *x == tr && *y == ty) {
                let d = self.dict_for(&tr, &ty, &inside)?;
                found.others.push((tr, ty, d));
            }
        }
        Ok(())
    }

    /// The error of a trait that can't come from a type's structure, though all that is inside has it.
    fn own_needed(&self, trait_: &str, t: &Type, w: &Want, why: String, shown: &str) -> CErr {
        let tn = self.trait_name(trait_);
        self.fail(
            "S0323",
            format!("{} has no {} from its structure", tick(shown), tick(&tn)),
            DiagParts::default()
                .label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{}>", self.show(t)))))
                .note(why)
                .help(vec![Help::msg(format!("write {}", tick(&format!("impl {tn}<{shown}> {{ ... }}"))))]),
            &[],
        )
    }

    fn desc_derive(&mut self, trait_: &str, x0: &Type, whole: &Type, w: &Want, d: &mut Slots) -> CR<Type> {
        let x = self.zonk(x0);
        let slot = |e: Expr, d: &mut Slots| {
            d.dicts.push(e);
            Type::Param { i: (d.dicts.len() - 1) as u32 }
        };
        match &x {
            Type::Var { .. } | Type::Param { .. } => {
                let e = self.dict_for(trait_, &x, w)?;
                Ok(slot(e, d))
            }
            Type::Int | Type::Text | Type::Bool | Type::Unit | Type::Json => Ok(x),
            // Which messages markup sends is not in what it is written as.
            Type::Named { h, .. } if h == "Html" && trait_ == "Encode" => Ok(x),
            Type::List { a } => Ok(Type::List { a: Box::new(self.desc_derive(trait_, a, whole, w, d)?) }),
            Type::Option { a } => Ok(Type::Option { a: Box::new(self.desc_derive(trait_, a, whole, w, d)?) }),
            Type::Named { h, args } => {
                if let Some(i) = self.impl_of(trait_, &x, w)? {
                    return Ok(slot(i, d));
                }
                d.impl_inside |= self.check_derivable(trait_, h, &mut HashSet::new(), w)? || written_by_type(trait_, h);
                match args {
                    Some(a) if !a.is_empty() => {
                        let mut out = Vec::new();
                        for t in a {
                            // What the functions in a value perform says nothing about its structure.
                            if t.as_effects().is_none() {
                                out.push(self.desc_derive(trait_, t, whole, w, d)?);
                            } else if h != "Table" {
                                out.push(Type::of_effects(vec![]));
                            }
                        }
                        Ok(Type::Named { h: h.clone(), args: Some(out) })
                    }
                    _ => Ok(x.clone()),
                }
            }
            // Two of them are equal when all in them is.
            Type::Request | Type::Response if trait_ == "Eq" => Ok(x),
            _ => {
                let tn = self.trait_name(trait_);
                let shown = self.show(&x);
                let shown_whole = self.show(whole);
                let without = if trait_ == "Eq" { "functions" } else { "functions, requests and responses" };
                Err(self.fail(
                    "S0321",
                    format!("{} has no {}", tick(&shown), tick(&tn)),
                    DiagParts::default()
                        .label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{shown_whole}>"))))
                        .note(format!("{} comes from a type's structure only for data: {without} do not have it", tick(&tn))),
                    &[],
                ))
            }
        }
    }

    /// Render and AttributeValue: from the structure of a few leaf types and lists or options of them.
    fn leaf_dict(&mut self, trait_: &str, t: &Type, w: &Want) -> CR<Expr> {
        let mut d: Vec<Expr> = Vec::new();
        let ty = self.desc_leaf(trait_, t, w, &mut d)?;
        Ok(Expr::new(ExprKind::Derive { trait_: trait_.to_string(), ty, d }))
    }

    fn refuse_leaf(&self, trait_: &str, x: &Type, w: &Want) -> CErr {
        let tn = self.trait_name(trait_);
        let shown = self.show(x);
        let is_data = matches!(x, Type::Named { h, .. } if builtin_typedef(h).is_none());
        let notes = if trait_ == "Render" {
            vec!["a `{value}` in markup may be Text, Int, Html, or a List or Option of them".to_string()]
        } else if trait_ == "ToText" {
            vec!["a `${value}` in text may be Text, Int, Bool, or a type with `impl ToText`".to_string()]
        } else {
            vec!["an attribute's `{value}` may be Text, Int, Bool, or an Option of them (None leaves the attribute out)".to_string()]
        };
        let help = if trait_ == "ToText" && matches!(x, Type::Option { .. }) {
            vec![Help::msg("say what None shows, as in `${Option.withDefault(name, \"nobody\")}`")]
        } else if trait_ == "ToText" && is_data {
            vec![Help::msg(format!(
                "show one of its fields, as in `${{x.title}}`, or write `impl ToText<{shown}> {{ fn toText(x: {shown}): Text {{ ... }} }}`"
            ))]
        } else if is_data {
            vec![Help::msg(if trait_ == "Render" {
                format!("show one of its fields, as in `{{x.title}}`, or write `impl Render<{shown}> {{ fn render(x: {shown}): Html {{ ... }} }}`")
            } else {
                format!("pass one of its fields, or write `impl AttributeValue<{shown}> {{ ... }}`")
            })]
        } else if trait_ == "AttributeValue" && matches!(x, Type::List { a } if matches!(self.known(a), Type::Text)) {
            vec![self.as_one_text()]
        } else if matches!(x, Type::Bool) && trait_ == "Render" {
            vec![Help::msg("turn it into text first, as in `{if done { \"yes\" } else { \"no\" }}`")]
        } else {
            vec![]
        };
        self.fail(
            "S0321",
            format!("{} has no {}", tick(&shown), tick(&tn)),
            DiagParts::default().label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{shown}>")))).notes(notes).help(help),
            &[],
        )
    }

    fn desc_leaf(&mut self, trait_: &str, x0: &Type, w: &Want, d: &mut Vec<Expr>) -> CR<Type> {
        let spec = tables().leaf_traits[trait_].clone();
        let x = self.zonk(x0);
        match &x {
            Type::Var { .. } | Type::Param { .. } => {
                let e = self.dict_for(trait_, &x, w)?;
                d.push(e);
                Ok(Type::Param { i: (d.len() - 1) as u32 })
            }
            Type::Int | Type::Text | Type::Bool => {
                if spec.leaves.iter().any(|l| l == type_tag(&x)) {
                    Ok(x)
                } else {
                    Err(self.refuse_leaf(trait_, &x, w))
                }
            }
            Type::List { a } => {
                if spec.lists {
                    Ok(Type::List { a: Box::new(self.desc_leaf(trait_, a, w, d)?) })
                } else {
                    Err(self.refuse_leaf(trait_, &x, w))
                }
            }
            Type::Option { a } if spec.options => Ok(Type::Option { a: Box::new(self.desc_leaf(trait_, a, w, d)?) }),
            Type::Named { h, .. } => {
                if let Some(i) = self.impl_of(trait_, &x, w)? {
                    d.push(i);
                    return Ok(Type::Param { i: (d.len() - 1) as u32 });
                }
                if spec.leaves.contains(h) {
                    if trait_ == "Render" {
                        self.keep_messages(&x, w)?;
                    }
                    return Ok(x);
                }
                Err(self.refuse_leaf(trait_, &x, w))
            }
            _ => Err(self.refuse_leaf(trait_, &x, w)),
        }
    }

    /// `Render` forgets which messages markup sends, so markup goes through it only where the
    /// markup around it sends them too (a `{x}` hole), or if it sends none.
    fn keep_messages(&mut self, x: &Type, w: &Want) -> CR<()> {
        if let Some(around) = &w.around {
            return self.expect(x, around, Expectation::new(None, "the `{...}` in markup"));
        }
        match self.unify(x, &named_of("Html", vec![Type::Never]), 1) {
            Err(CErr::Mismatch) => {
                let shown = self.show(x);
                Err(self.fail(
                    "S0321",
                    format!("{} has no `Render` here", tick(&shown)),
                    DiagParts::default()
                        .label(format!("{} needs {}", tick(&w.via), tick(&format!("Render<{shown}>"))))
                        .note("`Render` gives markup that sends no messages, so the ones this markup sends would be forgotten")
                        .help(vec![Help::msg("take the markup as `Html`, as in `fn card(body: Html): Html { <div>{body}</div> }`")]),
                    &[],
                ))
            }
            r => r,
        }
    }

    /// Form from a record's structure. A field is a Text, an Int or a Bool, or of a type that
    /// `Decode` reads from one of these: by an impl of its own, or by the names of its constructors
    /// if none takes an argument. Each may be in an Option, or in a List of all that is sent under
    /// its name. A path has one text for each.
    fn form_dict(&mut self, t: &Type, w: &Want) -> CR<Expr> {
        let shown = self.show(t);
        // Request.decodeQuery reads a query string the way on:submit reads a form.
        let path = w.via.starts_with("Path<");
        let query = w.via == "Request.decodeQuery" || w.via.starts_with("Query<") || path;
        let reads = if path {
            "`Path<T>` reads the route's `:name` parameters into a record"
        } else if query {
            "`Request.decodeQuery` and `Query<T>` read the query string's parameters into a record"
        } else {
            "`on:submit` and `FormBody<T>` read the form's fields into a record"
        };
        let refuse = |c: &Checker, notes: Vec<String>| {
            let such = if query {
                "query parameter, as in `type Search = { q: Text, page: Option<Int> }`"
            } else {
                "form field, as in `type NoteForm = { title: Text, priority: Int }`"
            };
            let one = "a Text, an Int, a Bool, a type whose constructors take no arguments, one with an `impl Decode` such as `std.Date`";
            let types = format!("{one}, or an Option{} of one of these", if path { "" } else { " or a List" });
            c.fail(
                "S0321",
                format!("{} has no {}", tick(&shown), tick("Form")),
                DiagParts::default()
                    .label(format!("{} needs {}", tick(&w.via), tick(&format!("Form<{shown}>"))))
                    .notes(notes)
                    .help(vec![Help::msg(format!("use a record with one field per {such}: each is {types}"))]),
                &[],
            )
        };
        let Type::Named { h, args } = t else { return Err(refuse(self, vec![reads.into()])) };
        let td = self.type_def(h)?;
        let Some(rec) = FieldTypes::of(&td, h, args.as_deref().unwrap_or_default()).record.filter(|_| !td.trait_ && !td.effect) else {
            return Err(refuse(self, vec![reads.into()]));
        };
        self.see_inside(h, &td, "build", None)?;
        let (mut own, mut bad, mut closed) = (vec![], vec![], None);
        for (n, ft) in &rec {
            let ft = self.zonk(ft);
            let one = match &ft {
                Type::Option { a } => a,
                Type::List { a } if !path => a,
                _ => &ft,
            };
            let fits = match one {
                Type::Text | Type::Int | Type::Bool => true,
                Type::Named { .. } if self.own_impl("Decode", one, w)?.is_some() => {
                    own.push(one.clone());
                    !self.written_as_any(one)
                }
                Type::Named { .. } => matches!(self.column_type(one)?, Some(ColumnType::Name(_))),
                _ => false,
            };
            if fits {
                continue;
            }
            bad.push(format!("{n}: {}", self.show(&ft)));
            if let Type::Named { h, .. } = one
                && closed.is_none()
                && self.env.impl_for("Decode", h).is_none()
                && self.type_def(h)?.opaque.is_some()
            {
                closed = Some(self.opaque_note("Decode", h, &self.env.type_name(h)));
            }
        }
        if !bad.is_empty() {
            let what = if query { "a query parameter" } else { "a form field" };
            let note = format!("{what} is text, so these fields cannot come from one: {}", list(&ticks(&bad)));
            return Err(refuse(self, [Some(note), closed].into_iter().flatten().collect()));
        }
        if own.is_empty() {
            return Ok(Expr::new(ExprKind::Derive { trait_: "Form".into(), ty: t.clone(), d: vec![] }));
        }
        self.through("Form", "Decode", t, w, |c, found| own.iter().try_for_each(|x| c.look_inside("Decode", x, found, w)))
    }

    /// Whether a type's own `Encode` writes it as any JSON, as that of a map or a set does, and not
    /// as a text, a number or a Bool.
    fn written_as_any(&self, t: &Type) -> bool {
        head_key(t).and_then(|k| self.env.impl_for("Encode", &k)).is_some_and(|(_, d)| written_type(&d) == Type::Json)
    }

    /// Column: the type of a field that a query can compare, because of what a table keeps for it
    /// (`ColumnType`). An opaque type around one value has it once its module says so, in an impl
    /// without methods: that its `Eq` and `Order` go by that value is for the module to know.
    fn column_dict(&mut self, t: &Type, w: &Want) -> CR<Expr> {
        let inner = if let Type::Option { a } = t { self.zonk(a) } else { t.clone() };
        let shown = self.show(t);
        let mut note = "a query compares what a table keeps in a column of its own: Int, Text, Bool, Bytes, a date, time or decimal of std, a type whose constructors take no arguments, an opaque type with an `impl Column`, or an Option of one of these".to_string();
        let help = match self.column_type(&inner)? {
            Some(ColumnType::Around(..)) => {
                if let Some((r, needs)) = self.own_impl("Column", &inner, w)? {
                    let inside = Want { around: None, ..w.clone() };
                    needs.iter().try_for_each(|(tr, ty)| self.dict_for(tr, ty, &inside).map(|_| ()))?;
                    let d = DerivedDict::join(vec![], vec![r], vec![]);
                    return Ok(Expr::new(ExprKind::Derive { trait_: "Column".into(), ty: t.clone(), d }));
                }
                let one = self.show(&inner);
                note = format!(
                    "{} is opaque: whether its `Eq` and `Order` go by the one value inside it, as a query does, is for its own module to say",
                    tick(&one)
                );
                format!("if they do, say so there: {}", tick(&format!("impl Column<{one}> {{}}")))
            }
            Some(_) => return Ok(Expr::new(ExprKind::Derive { trait_: "Column".into(), ty: t.clone(), d: vec![] })),
            // It stands for an `Option` too, and one inside another has no column.
            None if matches!(inner, Type::Param { .. }) => {
                format!("take a {} instead, which may be an `Option` too", tick(&format!("Field<_, {}>", self.show(&inner))))
            }
            None => "read the rows and compare them in code, or keep what a query looks for in a field of its own".into(),
        };
        Err(self.fail(
            "S0321",
            format!("{} has no `Column`", tick(&shown)),
            DiagParts::default().label(format!("{} needs {}", tick(&w.via), tick(&format!("Column<{shown}>")))).note(note).help(vec![Help::msg(help)]),
            &[],
        ))
    }

    /// Attributes: what the fields of a record have before them, and those of the records inside
    /// it. Every type has it, most with nothing to say. The impls are part of the dictionary, so
    /// that code which reads a type's attributes changes when they do.
    fn attributes_dict(&mut self, t: &Type, w: &Want) -> CR<Expr> {
        let (mut seen, mut impls, mut params) = (vec![], vec![], vec![]);
        self.attributes_inside(t, w, &mut seen, &mut impls, &mut params)?;
        let slots: Vec<u32> = params.iter().map(|(i, _)| *i).collect();
        // What it doesn't look into may as well be anything.
        let ty = map_type(t.clone(), &mut |x| match x {
            Type::Param { i } => slots.iter().position(|s| *s == i).map_or(Type::Unit, |i| Type::Param { i: i as u32 }),
            Type::Var { .. } => Type::Unit,
            x => x,
        });
        let dicts = params.into_iter().map(|(_, d)| d).collect();
        Ok(Expr::new(ExprKind::Derive { trait_: "Attributes".into(), ty, d: DerivedDict::join(dicts, impls, vec![]) }))
    }

    fn attributes_inside(&mut self, t: &Type, w: &Want, seen: &mut Vec<Type>, impls: &mut Vec<Expr>, params: &mut Vec<(u32, Expr)>) -> CR<()> {
        let t = self.zonk(t);
        let (h, args) = match &t {
            Type::Param { i } if params.iter().all(|(x, _)| x != i) => {
                let d = self.dict_for("Attributes", &t, w)?;
                params.push((*i, d));
                return Ok(());
            }
            Type::Named { h, args } if !seen.contains(&t) => (h, args.as_deref().unwrap_or_default()),
            _ => return Ok(()),
        };
        seen.push(t.clone());
        if let Some((r, _)) = self.own_impl("Attributes", &t, w)?
            && !impls.contains(&r)
        {
            impls.push(r);
        }
        let td = self.type_def(h)?;
        if td.opaque.is_some() || td.trait_ || td.effect {
            return Ok(());
        }
        let fields = FieldTypes::of(&td, h, args).record.unwrap_or_default();
        fields.iter().try_for_each(|(_, x)| self.attributes_inside(x, w, seen, impls, params))
    }

    /// FieldAttribute: a type whose values can stand before a field, because its library says so.
    fn attribute_dict(&mut self, t: &Type, w: &Want) -> CR<Expr> {
        if let Some((r, _)) = self.own_impl("FieldAttribute", t, w)? {
            // Which type it is, whatever its type parameter: that one is the field's type.
            let Type::Named { h, args } = t else { unreachable!("an impl for {t:?}") };
            let ty = Type::Named { h: h.clone(), args: args.as_ref().map(|a| vec![Type::Unit; a.len()]) };
            return Ok(Expr::new(ExprKind::Derive { trait_: "FieldAttribute".into(), ty, d: DerivedDict::join(vec![], vec![r], vec![]) }));
        }
        let shown = self.show(t);
        let (label, help) = match t {
            _ if gives_rule(t) => {
                ("this is a rule of a table".to_string(), "write it above the table, as in `#[db.unique(.code)] table products: Table<Text, Product>`".to_string())
            }
            Type::Fn { params, .. } => (
                "a function".to_string(),
                format!("call it, as in `#[form.label({})]`", if params.is_empty() { "" } else { "\"In stock\"" }),
            ),
            _ => (
                format!("this is {}", tick(&shown)),
                "a field takes `#[was(\"oldName\")]`, and values that a library made for it, such as `form.label(\"In stock\")`. The library of a type says so with `impl FieldAttribute<Label> {}`".to_string(),
            ),
        };
        Err(self.fail("S0328", format!("{} is not an attribute of a field", tick(&shown)), DiagParts::default().label(label).help(vec![Help::msg(help)]), &[]))
    }

    /// The error of a rule that is written before a field, where it belongs above the table. A path
    /// in it, as in `db.unique(.number)`, starts from no record there.
    fn rule_before_a_field(&mut self) -> Option<CErr> {
        let rule =
            |w: &Want| w.items.iter().map(|it| (it, self.zonk_ro(&it.ty))).find(|(it, t)| it.trait_ == "FieldAttribute" && gives_rule(t)).map(|(_, t)| t);
        let found = self.wants.values().filter_map(|w| Some((rule(w)?, w.clone())));
        let (t, w) = found.min_by_key(|(_, w)| w.at.as_ref().map(|at| (at.start.line, at.start.col)))?;
        self.at = w.at.clone();
        self.attribute_dict(&t, &w).err()
    }

    /// The type of an attribute at a field of type `of`: known, and if it has a type parameter, as
    /// `Rule<a>` has, that one is the field's type. So whoever reads the attributes of a
    /// `Field<r, a>` gets `Rule<a>` without looking at what `a` is.
    fn check_attribute(&mut self, attribute: &Type, of: &Type, at: Option<Arc<NodeSpan>>) -> CR<()> {
        let parts = || DiagParts { span: at.as_deref().map(span_of_node), ..Default::default() };
        let t = self.zonk(attribute);
        if matches!(t, Type::Param { .. } | Type::Var { .. }) {
            let parts =
                parts().label("which attribute is not known here").note("a type parameter doesn't say which: a field can have attributes of several types");
            let help = "say it in the type, as in `let labels: List<form.Label> = Field.attributes(at);`";
            return Err(self.fail("S0328", "an attribute needs a type of its own", parts.help(vec![Help::msg(help)]), &[]));
        }
        let Type::Named { args: Some(args), .. } = &t else { return Ok(()) };
        let Some(arg) = args.first() else { return Ok(()) };
        if self.unify(arg, of, 0).is_ok() {
            return Ok(());
        }
        let (shown, of) = (self.show(&t), self.show(of));
        let parts = parts().label(format!("this is {}", tick(&shown)));
        Err(self.fail("S0328", format!("{} is not for a field of type {}", tick(&shown), tick(&of)), parts, &[]))
    }

    fn column_type(&self, t: &Type) -> CR<Option<ColumnType>> {
        ColumnType::of(t, &mut |h| self.type_def(h).map(Some))
    }

    /// `impl Column<Email> {}` is for an opaque type around one value that a column can hold, and
    /// from someone who may look inside it.
    fn check_column_impl(&mut self, d: &TermDef, named: bool, head: &Type) -> CR<()> {
        let Type::Named { h, .. } = head else { return Ok(()) };
        let td = self.type_def(h)?;
        let shown = self.show(head);
        let fail = |c: &mut Self, msg: String, label: &str, help: String| {
            let parts = DiagParts { span: d.spans.as_ref().map(|s| s.name), ..Default::default() };
            Err(c.fail("S0323", msg, parts.label(label).help(vec![Help::msg(help)]), &[]))
        };
        match self.column_type(head)? {
            Some(ColumnType::Around(..)) if named => fail(
                self,
                "an impl of `Column` has no name".into(),
                "every query goes by the same one",
                format!("leave the name out: {}", tick(&format!("impl Column<{shown}> {{}}"))),
            ),
            Some(ColumnType::Around(..)) => {
                self.see_inside(h, &td, "read", d.spans.as_ref().map(|s| Arc::new(NodeSpan { start: s.name.start, end: s.name.end, ..Default::default() })))
            }
            Some(_) => fail(self, format!("{} already has `Column`", tick(&shown)), "a query can compare it as it is", "leave the impl out".into()),
            None if td.opaque.is_some() => fail(
                self,
                format!("{} can't have `Column`", tick(&shown)),
                "it isn't around one value that a column can hold",
                "compare the rows in code, or keep what a query looks for in a field of its own".into(),
            ),
            None => fail(
                self,
                format!("{} can't have `Column`", tick(&shown)),
                "a table keeps its values as JSON",
                "if it is a record, a query can go by a field inside it, as in `.address.city`".into(),
            ),
        }
    }

    /// Handler: the shape of a function a router can call (`Route.get`, `Route.with`,
    /// `Router.fallback`). A guard takes one `Request`, or a guard's value and then a `Request`.
    /// A handler takes a guard's value first (when a guard is in front of it), then any number
    /// of parameters an extractor fills: `Body<T>`, `Query<T>`, `Path<T>`, `FormBody<T>`,
    /// `Request`, or a type with an `impl Extract`. Promote checks the rest per flattened route
    /// (that it is a named function, what it returns, that the guard's value is what it takes).
    ///
    /// The dictionary carries what serving needs and the route's own code cannot say: the impls
    /// of Respond (three places, see `handler_answers`) and, after them, one dictionary per
    /// parameter (Decode or Form for a wrapper's type, the Extract impl, or an empty one). A
    /// handler that takes a Request (or a guard's value and a Request) and answers without an
    /// impl keeps the empty dictionary it always had.
    fn handler_dict(&mut self, t: &Type, w: &Want) -> CR<Expr> {
        let empty = || Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d: vec![] });
        let params: Vec<Type> = match t {
            Type::Fn { params, .. } => params.iter().map(|p| self.zonk(p)).collect(),
            _ => return Err(self.not_a_handler(t, w, None)),
        };
        if w.via == "Route.with" {
            if matches!(params.last(), Some(Type::Request)) && (1..=2).contains(&params.len()) {
                return Ok(empty());
            }
            return Err(self.not_a_handler(t, w, None));
        }
        let mut plain_first = false;
        let mut per_param = vec![];
        for (i, p) in params.iter().enumerate() {
            let wrapped = match p {
                Type::Named { h, args: Some(a) } if a.len() == 1 && matches!(h.as_str(), "Body" | "Query" | "Path" | "FormBody") => {
                    Some((h.clone(), a[0].clone()))
                }
                _ => None,
            };
            let d = match (p, wrapped) {
                (Type::Request, _) => empty(),
                (_, Some((h, a))) => {
                    let want = Want { via: format!("{h}<{}>", self.show(&a)), ..w.clone() };
                    self.dict_for(if h == "Body" { "Decode" } else { "Form" }, &a, &want)?
                }
                _ => match self.impl_of("Extract", p, w)? {
                    Some(d) => d,
                    // The first parameter may be what a guard passes on; promote checks that one is there.
                    None if i == 0 => {
                        plain_first = true;
                        empty()
                    }
                    None => return Err(self.not_a_handler(t, w, Some((i, p.clone())))),
                },
            };
            per_param.push(d);
        }
        // (Request), or (a guard's value, Request): the shapes handlers had before extractors.
        let classic = matches!(&params[..], [Type::Request]) || (matches!(&params[..], [_, Type::Request]) && plain_first);
        let mut d = self.handler_answers(t, w)?;
        if classic {
            return Ok(Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d }));
        }
        if d.is_empty() {
            d = vec![empty(), empty(), empty()];
        }
        d.extend(per_param);
        Ok(Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d }))
    }

    fn not_a_handler(&self, t: &Type, w: &Want, param: Option<(usize, Type)>) -> CErr {
        let shown = self.show(t);
        let what = if w.via == "Route.with" { "a guard" } else { "a handler" };
        let meant = param.as_ref().and_then(|(_, p)| match p {
            Type::Text | Type::Int => Some(meant::part_of_path(&self.show(p))),
            _ => self.of_a_trait(p).map(|(help, _)| help),
        });
        let note = match param {
            Some((i, p)) => format!(
                "parameter {} is {}, which no extractor fills: a handler's parameters after a guard's value are `Body<T>` (the JSON body), `Query<T>`, `Path<T>`, `FormBody<T>`, `Request`, or a type with `impl Extract<T> {{ fn extract(req: Request): Result<T, HttpError> {{ ... }} }}`",
                i + 1,
                tick(&self.show(&p))
            ),
            None if w.via == "Route.with" => "a guard takes one `Request`, or the value a guard (`Route.with`) passed on and then a `Request`".to_string(),
            None => "a handler is a function: a guard's value (if a guard is in front of it), then `Body<T>`, `Query<T>`, `Path<T>`, `FormBody<T>`, `Request` or a type with `impl Extract`".to_string(),
        };
        self.fail(
            "S0321",
            format!("{} is not {what} a router can call", tick(&shown)),
            DiagParts::default()
                .label(format!("{} needs {}", tick(&w.via), tick(&format!("Handler<{shown}>"))))
                .notes(vec![note])
                .help(vec![meant.unwrap_or_else(|| {
                    Help::msg(if w.via == "Route.with" {
                        "name a function such as `fn app.caller(req: Request): Result<Account, HttpError> { ... }`"
                    } else {
                        "name a function such as `fn app.list(req: Request): Response { ... }`, `fn app.create(body: Body<NewNote>): Result<Note, HttpError> { ... }`, or `fn app.mine(a: Account): List<Note> { ... }` under a guard"
                    })
                })]),
            &[],
        )
    }

    /// The impls of `Respond` a handler's value answers through, and the `Encode` of what it answers
    /// as JSON, for the Handler dictionary: none (so a handler that needs none keeps the empty
    /// dictionary it always had), or three places, for the whole value, a `Result`'s `Ok` and its
    /// `Err`, each the dictionary or an empty Handler dictionary where there is none. Promote finds
    /// the same ones for the route.
    fn handler_answers(&mut self, t: &Type, w: &Want) -> CR<Vec<Expr>> {
        let Type::Fn { ret, .. } = t else { return Ok(vec![]) };
        let ret = self.zonk(ret);
        let mut found: [Option<Expr>; 3] = [None, None, None];
        let place = |role: &str| ["value", "ok", "err"].iter().position(|r| *r == role).unwrap_or_default();
        for (role, t, own) in answers_own(&ret) {
            match self.impl_of("Respond", own, w)? {
                Some(d) => found[place(role)] = Some(respond_dict(t, d)),
                None => self.plain.push(("Respond", own.clone(), w.at.as_deref().map(NodeSpan::span))),
            }
        }
        if let Some((role, json)) = answers_json(&ret)
            && let at = place(role)
            && found[at].is_none()
        {
            let d = self.dict_for("Encode", json, w)?;
            match plain_encode(&d) {
                Some(t) => self.plain.push(("Encode", t.clone(), w.at.as_deref().map(NodeSpan::span))),
                None => found[at] = Some(d),
            }
        }
        if found.iter().all(Option::is_none) {
            return Ok(vec![]);
        }
        Ok(found.into_iter().map(|f| f.unwrap_or_else(|| Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d: vec![] }))).collect())
    }

    /// A user type can have a builtin trait from its structure, if there are no functions inside.
    /// Says whether a type inside has an impl of its own.
    fn check_derivable(&mut self, trait_: &str, h: &str, seen: &mut HashSet<String>, w: &Want) -> CR<bool> {
        if !seen.insert(h.to_string()) {
            return Ok(false);
        }
        let tn = self.trait_name(trait_);
        let td = self.type_def(h)?;
        let outer = self.env.type_name(h);
        // What a job carries only has to be data, which `check_ruled` looks at.
        if td.opaque.is_some() && !carries(&w.via) {
            if tables().opaque_traits.get(h).is_some_and(|ts| ts.iter().any(|t| t == trait_)) {
                return Ok(false);
            }
            return Err(self.fail(
                "S0321",
                format!("{} is opaque, so it has no structural {}", tick(&outer), tick(&tn)),
                DiagParts::default().label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{outer}>")))).note(self.opaque_note(trait_, h, &outer)),
                &[],
            ));
        }
        // A table and a field path have no structure to derive from: two of them are the same or not.
        if td.record.is_none() && td.variants.is_none() && trait_ != "Eq" {
            return Err(self.fail(
                "S0321",
                format!("{} has no {}", tick(&outer), tick(&tn)),
                DiagParts::default()
                    .label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{outer}>"))))
                    .note(format!("{} comes from a type's structure only for data", tick(&tn))),
                &[],
            ));
        }
        let mut fields: Vec<Type> = td.record.iter().flatten().map(|(_, t)| t.clone()).collect();
        for (_, ts) in td.variants.iter().flatten() {
            fields.extend(ts.iter().cloned());
        }
        let mut own = false;
        for ft in &fields {
            own |= self.derivable_field(trait_, ft, &tn, &outer, seen, w)?;
        }
        Ok(own)
    }

    /// How to give an opaque type a trait that it can't have from its structure.
    fn opaque_note(&self, trait_: &str, h: &str, outer: &str) -> String {
        let shown = tick(outer);
        let own = tick(&format!("impl {trait_}<{outer}> {{ ... }}"));
        // What the type itself has to say, and what to do with its library's functions instead.
        let (says, instead) = match trait_ {
            "Encode" => (format!("how to write {shown} as JSON"), "write what one of the library's functions gives for it, such as a text"),
            "Decode" => (format!("how to read {shown} from JSON"), "decode plain data (Text, Int, a record of them) and build it with the library's functions"),
            "Eq" => (format!("when two of {shown} are equal"), "compare what one of the library's functions gives for them, such as a text"),
            "Order" => (format!("which of two {shown} comes first"), "compare what one of the library's functions gives for them, such as a text"),
            "Hash" => (format!("how to hash {shown}"), "hash what one of the library's functions gives for it, such as a text"),
            _ => (format!("how to show {shown}"), "show what one of the library's functions gives for it, such as a text"),
        };
        match trait_ {
            _ if SEALED.contains(&h) => sealed_note(h),
            "Encode" if h == "Secret" => "a secret cannot be written as JSON; read it with `declassify(s, \"reason\")` first".into(),
            "Eq" if h == "Secret" => "compare a secret with a text by `Secret.equals(s, text)`, which takes as long whether they are equal or not".into(),
            _ if h == "Secret" => "secrets cannot be shown, ordered or hashed; read one with `declassify(s, \"reason\")` first".into(),
            "Encode" if builtin_typedef(h).is_some() => format!("{shown} is not data: write what you need of it, such as its name or its URL"),
            "Eq" | "Order" if builtin_typedef(h).is_some() => format!("{shown} is not data: compare what it was made from, such as a name or a number"),
            _ if self.env.in_library(h) => {
                if let Some(alias) = self.env.outdated(h) {
                    return format!("this `{alias}` is older than the toolchain's, which may say {says}: run `shadow lib upgrade {alias}`");
                }
                let or = if only_from_its_library(trait_) { "wrap the type in one of your own".into() } else { format!("write {own} with those functions") };
                format!("its library does not say {says}: {instead}, or {or}")
            }
            "Encode" => format!(
                "writing its structure would show what only the functions the type names may see: write {}, and name it in the type's `for` list if it needs to see inside",
                tick(&format!("impl Encode<{outer}> {{ fn encode(x: {outer}): Text {{ ... }} }}"))
            ),
            "Eq" | "Order" => {
                let (m, ret) = if trait_ == "Eq" { ("eq", "Bool") } else { ("compare", "Ordering") };
                format!(
                    "an opaque type says itself {says}: write {}, and name it in the type's `for` list if it needs to see inside",
                    tick(&format!("impl {trait_}<{outer}> {{ fn {m}(x: {outer}, y: {outer}): {ret} {{ ... }} }}"))
                )
            }
            "Decode" => format!(
                "decoding its structure would build {shown} without the functions the type names: decode plain data (Text, Int, a record of them) and build it with those functions, or write {own} and name the impl in the type's `for` list"
            ),
            _ => format!("an opaque type decides what it shows: write {own} and name the impl in the type's `for` list if it needs to see inside"),
        }
    }

    fn derivable_field(&mut self, trait_: &str, ft: &Type, tn: &str, outer: &str, seen: &mut HashSet<String>, w: &Want) -> CR<bool> {
        let mut all = |c: &mut Checker, ts: &[Type]| {
            let mut own = false;
            for t in ts {
                own |= c.derivable_field(trait_, t, tn, outer, seen, w)?;
            }
            Ok(own)
        };
        match ft {
            Type::List { a } | Type::Option { a } => all(self, std::slice::from_ref(&**a)),
            Type::Named { h, .. } if h == "Html" && trait_ == "Encode" => Ok(false),
            Type::Named { h, .. } if self.env.impl_for(trait_, h).is_some() => Ok(true),
            Type::Named { h, args } => {
                let own = all(self, args.as_deref().unwrap_or_default())?;
                Ok(self.check_derivable(trait_, h, seen, w)? || own || written_by_type(trait_, h))
            }
            Type::SelfRef { args } => all(self, args.as_deref().unwrap_or_default()),
            Type::Request | Type::Response if trait_ == "Eq" => Ok(false),
            Type::Fn { .. } | Type::Request | Type::Response => {
                let what = if matches!(ft, Type::Fn { .. }) { "a function".to_string() } else { format!("a {}", type_tag(ft)) };
                Err(self.fail(
                    "S0321",
                    format!("{} has no {}: it contains {what}", tick(outer), tick(tn)),
                    DiagParts::default()
                        .label(format!("{} needs {}", tick(&w.via), tick(&format!("{tn}<{outer}>"))))
                        .help(vec![Help::msg(format!("write {}", tick(&format!("impl {tn}<{outer}> {{ ... }}"))))]),
                    &[],
                ))
            }
            _ => Ok(false),
        }
    }

    fn bind_pat(&mut self, p: &Pat, t: &Type, binds: &mut Vec<Type>) -> CR<()> {
        let saved = self.at.clone();
        if let Pat::Ctor { span: Some(s), .. } | Pat::Lit { span: Some(s), .. } = p {
            self.at = Some(Arc::new(NodeSpan { start: s.start, end: s.end, ..Default::default() }));
        }
        let r = self.bind_pat_inner(p, t, binds);
        self.at = saved;
        r
    }

    fn bind_pat_inner(&mut self, p: &Pat, t: &Type, binds: &mut Vec<Type>) -> CR<()> {
        match p {
            Pat::Wild => Ok(()),
            Pat::Bind { .. } => {
                binds.push(t.clone());
                Ok(())
            }
            Pat::Lit { v, span } => {
                let lt = match v {
                    Value::Number(_) => Type::Int,
                    Value::String(_) => Type::Text,
                    _ => Type::Bool,
                };
                if let Value::String(text) = v
                    && let Some(cases) = self.cases_of(&self.zonk(t))
                {
                    let shown = self.show(t);
                    return Err(self.fail(
                        "S0302",
                        "mismatched types",
                        DiagParts::default()
                            .label(format!("expected {}, found `Text`", tick(&shown)))
                            .help(vec![meant::case_named(text, &shown, &cases, *span).unwrap_or_else(|| meant::one_of(&shown, &cases))]),
                        &[("expected", json!(shown)), ("found", json!("Text"))],
                    ));
                }
                self.expect(&lt, t, Expectation { no_value: true, ..Expectation::new(None, "a pattern") }).map_err(|why| self.other_literal(v, *span, t, why))
            }
            Pat::Ctor { ctor, args, span, of } => {
                if ctor == "Some" || ctor == "None" {
                    let inner = self.fresh();
                    let x = Expectation { no_value: true, ..Expectation::new(None, format!("pattern {}", tick(ctor))) };
                    self.expect(&Type::Option { a: Box::new(inner.clone()) }, t, x).map_err(|why| self.always_there(ctor, *span, t, why))?;
                    if ctor == "Some" {
                        if args.len() != 1 {
                            return Err(self.fail("S0305", "pattern `Some` takes 1 argument", DiagParts::default().label("write `Some(v)`"), &[]));
                        }
                        self.bind_pat(&args[0], &inner, binds)?;
                    } else if !args.is_empty() {
                        return Err(self.fail("S0305", "pattern `None` takes no arguments", DiagParts::default().label("write `None`"), &[]));
                    }
                    return Ok(());
                }
                let r = self.resolve(t);
                let Type::Named { h, args: targs } = &r else {
                    let shown = self.show(&r);
                    return Err(self.fail(
                        "S0305",
                        format!("pattern {} does not fit a value of type {}", tick(ctor), tick(&shown)),
                        DiagParts::default().label(format!("{} is a constructor of another type", tick(ctor))),
                        &[],
                    ));
                };
                let td = self.type_def(h)?;
                self.see_inside(h, &td, "match on", None)?;
                let Some((_, vs)) = td.variants.iter().flatten().find(|(n, _)| n == ctor).cloned() else {
                    let ctors: Vec<String> = td.variants.iter().flatten().map(|(n, _)| n.clone()).collect();
                    let s = suggest(ctor, &ctors);
                    return Err(self.fail(
                        "S0305",
                        format!("{} has no constructor {}", tick(&self.env.type_name(h)), tick(ctor)),
                        DiagParts::default()
                            .label(format!("not a constructor of {}", tick(&self.env.type_name(h))))
                            .notes(if ctors.is_empty() {
                                vec![format!("{} is a record; bind it to a name and read its fields", tick(&self.env.type_name(h)))]
                            } else {
                                vec![format!("{} has constructors {}", tick(&self.env.type_name(h)), list(&ticks(&ctors)))]
                            })
                            .help(if s.is_empty() { vec![] } else { vec![Help::msg(format!("a constructor with a similar name exists: {}", tick(&s[0])))] }),
                        &[],
                    ));
                };
                if let Some(other) = of.first().filter(|_| !of.contains(h)) {
                    let (this, other) = (tick(&self.env.type_name(h)), tick(&self.env.type_name(other)));
                    let edits = span.map(|span| vec![Edit { span, text: ctor.clone() }]).unwrap_or_default();
                    return Err(self.fail(
                        "S0305",
                        format!("pattern {} does not fit a value of type {this}", tick(ctor)),
                        DiagParts::default().label(format!("this is the {} of {other}", tick(ctor))).help(vec![Help::fix(
                            format!("write {}, which {this} has too", tick(ctor)),
                            edits,
                            Applicability::Maybe,
                        )]),
                        &[],
                    ));
                }
                if vs.len() != args.len() {
                    let want = format!("{ctor}({})", vec!["_"; vs.len()].join(", "));
                    return Err(self.fail(
                        "S0305",
                        format!("pattern {} takes {} field{} but has {}", tick(ctor), vs.len(), if vs.len() == 1 { "" } else { "s" }, args.len()),
                        DiagParts::default().label(if vs.is_empty() { format!("write {}", tick(ctor)) } else { format!("write {}", tick(&want)) }),
                        &[],
                    ));
                }
                let targs = targs.clone().unwrap_or_default();
                for (i, ap) in args.iter().enumerate() {
                    let ft = self.field_used(&vs[i], h, &targs);
                    self.bind_pat(ap, &ft, binds)?;
                }
                Ok(())
            }
        }
    }

    /// What a value of this type can be, for the patterns of a match on it.
    fn shape(&self, t: &Type) -> cover::Shape {
        let ctors: Vec<(String, Vec<Type>)> = match &self.resolve(t) {
            Type::Option { a } => vec![("Some".into(), vec![(**a).clone()]), ("None".into(), vec![])],
            Type::Bool => vec![("true".into(), vec![]), ("false".into(), vec![])],
            // A record has no constructors: it takes a `_` arm, as a number does. A pattern that
            // names a constructor has its type loaded.
            Type::Named { h, args } => {
                let td = self.type_def(h).ok()?;
                let args = args.as_deref().unwrap_or_default();
                let fields = |ts: &[Type]| ts.iter().map(|t| self.field_type(t, h, args)).collect();
                td.variants.as_ref()?.iter().map(|(n, ts)| (n.clone(), fields(ts))).collect()
            }
            _ => return None,
        };
        Some(Rc::new(ctors))
    }

    /// Whether the arms of a match take every value there is, also inside of what they name.
    fn check_exhaustive(&mut self, scrut: &Expr, cases: &[Case], t: &Type) -> CR<()> {
        let pats: Vec<&Pat> = cases.iter().map(|c| &c.pat).collect();
        let left = cover::left_out(&pats, t, &|t| self.shape(t));
        let (missing, too_many) = match left {
            Ok(missing) if missing.is_empty() => return Ok(()),
            Ok(missing) => (missing, false),
            Err(cover::TooMany) => (vec![Pat::Wild], true),
        };
        let arms: Vec<String> = missing.iter().map(|p| format!("{} => ?todo", cover::shown(p))).collect();
        // A constructor that no arm names goes by its name alone.
        let named = |ctor: &str| pats.iter().any(|p| matches!(p, Pat::Ctor { ctor: c, .. } if c == ctor));
        let names: Vec<String> = missing
            .iter()
            .map(|p| match p {
                Pat::Ctor { ctor, args, .. } if !named(ctor) && args.iter().all(cover::takes_all) => ctor.clone(),
                p => cover::shown(p),
            })
            .collect();
        let ticked: Vec<String> = names.iter().map(|n| tick(n)).collect();
        let last_body = cases.last().and_then(|c| c.body.span.clone());
        let scrut_span = scrut.span.clone().or_else(|| self.at.clone());
        let any = matches!(missing[..], [Pat::Wild]);
        let (label, notes) = if too_many {
            ("these patterns have too many cases to look at each".into(), vec!["a match that is this large needs a `_` arm, or to be split in two".into()])
        } else if any {
            ("values other than the listed ones are not covered".into(), vec![format!("a match on {} needs a `_` arm", tick(&self.show(&self.resolve(t))))])
        } else {
            (format!("{} not covered", list(&ticked)), vec![])
        };
        Err(self.fail(
            "S0306",
            if any { "match is not exhaustive".into() } else { format!("match is not exhaustive; missing: {}", names.join(", ")) },
            DiagParts { span: scrut_span.as_deref().map(span_of_node), ..Default::default() }.label(label).notes(notes).help(vec![Help {
                message: format!(
                    "add {} for {}; the typed hole keeps the patch checking until you fill it",
                    if names.len() > 1 { "arms" } else { "an arm" },
                    list(&ticked)
                ),
                edits: last_body.and_then(|l| l.end).map(|end| vec![Edit { span: at(end), text: format!(", {}", arms.join(", ")) }]),
                applicability: Some(Applicability::Placeholder),
            }]),
            &[("missing", json!(names))],
        ))
    }
}

/// Visit the effect set of every function type in `t`.
pub(crate) fn each_set(t: &Type, f: &mut dyn FnMut(&[String])) {
    match t {
        Type::List { a } | Type::Option { a } => each_set(a, f),
        Type::Named { args, .. } | Type::SelfRef { args } => args.iter().flatten().for_each(|a| each_set(a, f)),
        Type::Fn { params, ret, eff } => {
            f(eff);
            for e in eff.iter().filter(|e| is_local_eff(e)) {
                parse_local_eff(e).1.iter().for_each(|a| each_set(a, f));
            }
            params.iter().for_each(|p| each_set(p, f));
            each_set(ret, f);
        }
        _ => {}
    }
}

/// Replace `self` inside a type declaration's fields with the type itself.
pub(crate) fn unself(t: &Type, h: &str) -> Type {
    match t {
        Type::SelfRef { args } => match args {
            Some(a) if !a.is_empty() => Type::Named { h: h.into(), args: Some(a.iter().map(|x| unself(x, h)).collect()) },
            _ => Type::Named { h: h.into(), args: None },
        },
        Type::List { a } => Type::List { a: Box::new(unself(a, h)) },
        Type::Option { a } => Type::Option { a: Box::new(unself(a, h)) },
        Type::Fn { params, ret, eff } => Type::Fn { params: params.iter().map(|p| unself(p, h)).collect(), ret: Box::new(unself(ret, h)), eff: eff.clone() },
        Type::Named { h: n, args: Some(a) } if !a.is_empty() => Type::Named { h: n.clone(), args: Some(a.iter().map(|x| unself(x, h)).collect()) },
        t => t.clone(),
    }
}

/// `s.trim().length` as JavaScript counts it.
fn js_trim_len(s: &str) -> usize {
    s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}').encode_utf16().count()
}

#[allow(dead_code)]
fn _unused() {
    let _ = map_children;
}

/// Whether a type still holds an unsolved variable.
fn has_var(t: &Type) -> bool {
    match t {
        Type::Var { .. } => true,
        Type::List { a } | Type::Option { a } => has_var(a),
        Type::Fn { params, ret, .. } => params.iter().any(has_var) || has_var(ret),
        Type::Named { args: Some(a), .. } | Type::SelfRef { args: Some(a) } => a.iter().any(has_var),
        _ => false,
    }
}

/// The first `resume` in `e` that belongs to the clause being checked (not one inside a nested `handle`'s clauses).
/// The fields of a record literal in the order they are stored and run in. Where two or more of them
/// `act` (perform an effect, or may leave the function), and not in the order of their names, those
/// go first, as they were written. All others go by name, so that where a plain value is written
/// makes no difference to the hash.
fn in_order(fields: Vec<(String, Expr)>, act: impl Fn(usize) -> bool) -> Vec<(String, Expr)> {
    let acts: Vec<bool> = (0..fields.len()).map(act).collect();
    let as_written = !fields.iter().zip(&acts).filter(|(_, a)| **a).is_sorted_by(|(x, _), (y, _)| js_cmp(&x.0, &y.0).is_le());
    let (mut first, mut rest) = (vec![], vec![]);
    for (field, a) in fields.into_iter().zip(acts) {
        if a && as_written { first.push(field) } else { rest.push(field) }
    }
    rest.sort_by(|a, b| js_cmp(&a.0, &b.0));
    first.append(&mut rest);
    first
}

/// Whether running `e` may end what it is in before its value is there: a `?` or a `resume`, outside any lambda.
fn may_leave(e: &Expr) -> bool {
    match &e.k {
        ExprKind::Try { .. } | ExprKind::Resume { .. } => true,
        ExprKind::Lam { .. } => false,
        _ => crate::core::children(e).into_iter().any(may_leave),
    }
}

fn find_resume(e: &Expr) -> Option<&Expr> {
    match &e.k {
        ExprKind::Resume { .. } => Some(e),
        ExprKind::Handle { state, body, ret, .. } => {
            state.as_ref().and_then(|s| find_resume(&s.init)).or_else(|| find_resume(body)).or_else(|| ret.as_deref().and_then(|r| find_resume(&r.body)))
        }
        _ => crate::core::children(e).into_iter().find_map(find_resume),
    }
}

/// Built-in functions that `check_ruled` has a rule for.
fn has_rule(name: &str) -> bool {
    name.starts_with("Task.")
        || matches!(
            name,
            "Durable.all"
                | "Field.attach"
                | "Field.attributes"
                | "Secrets.hmac"
                | "Secrets.deriveHmac"
                | "Derived.of"
                | "Island.of"
                | "Jobs.enqueue"
                | "Jobs.enqueueAt"
                | "Jobs.enqueueOnce"
                | "Workflows.start"
                | "Workflows.signal"
        )
}
