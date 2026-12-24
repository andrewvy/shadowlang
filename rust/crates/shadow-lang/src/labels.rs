//! Sensitivity labels: which values carry personal or secret data, and where that data may go.
//!
//! Data that reaches the log or `Events.publish` must be Public (S0340). What a route answers,
//! and what goes to another server, may be Personal but not Secret (S0346). A row of a table holds
//! labelled data only in fields with that label (S0347). A function's result may carry its
//! parameters' labels, but anything more sensitive must be declared on the result, so callers can
//! see it (S0341). An argument may not be more sensitive than its parameter's label (S0342), nor
//! may what a handler gives back be more than its operation's (S0343).
//!
//! The check follows the data of one definition through its code, and through the functions in it:
//! one that is kept in a variable, passed on, or called by a built-in function such as `List.map`.
//! What another definition does with its arguments is worked out from its code too (`Known`), and
//! put in where it is called. Of any other function, such as a parameter or the field of a record,
//! only the type is known. It may be given labelled data if that has a label which says so, or if
//! it performs nothing, so that all it can do is give it back (S0345).
//!
//! A decision about secret data says something about it, so it is secret too: the answer of a
//! question, what an `if` or a `match` gives back, and what comes after a `?`. While a secret
//! decides, code may only compute: it performs nothing, as that would show what was decided
//! (S0348). A `?` also decides whether the clauses go on that wait in `resume` when it ends the
//! function, and an answer of `Err` whether what a transaction did stays and whether a job runs
//! again. Decisions about personal data are Public.
//!
//! A record has no label because of a field that has one: that counts where the field is read, and
//! where all of the record is turned into text or JSON.
//!
//! Labels are in types: what is read back from a table has those of the fields of its row, and no
//! others.

use crate::core::{
    FieldTypes, PUBLIC, PUBLIC_EFFECTS, builtin, builtin_typedef, by_hash, eff_base, eff_index, effect_info, flat_bounds, is_eff_param, is_local_eff,
    order_before, parse_local_eff, seen_args, subst_params, typedef_name, walk_expr, walk_term_types, walk_type, written_name, written_typedef,
};
use crate::kept;
use crate::reach::{self, def_of, name_of};
use crate::regions::too_large;
use crate::typecheck::{TResult, TypeEnv, check_term, impl_head, impl_key, tick, unself};
use serde_json::{Map, json};
use shadow_core::ast::{Case, Expr, ExprKind, HandleClause, Label, Param, Pat, TParam, TermDef, Type, TypeDef};
use shadow_core::error::{self as diag, DiagParts, Help, ShadowError, Span};
use shadow_core::nested;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, btree_map};
use std::rc::Rc;
use std::sync::Arc;

/// Builtins that turn all of this argument into something else, and the trait that its type has to
/// have for it: what they give carries the labels of every field inside.
fn serialize_arg(name: &str) -> Option<(usize, Option<&'static str>)> {
    match name {
        "Json.encode" | "Json.from" => Some((0, Some("Encode"))),
        "Response.json" | "Request.withJson" => Some((1, Some("Encode"))),
        "Field.cell" => Some((1, Some("Column"))),
        // A recipe's name is a hash of its input.
        "Derived.of" => Some((1, None)),
        // All of it is on the page, whatever the view shows.
        "Island.of" => Some((3, None)),
        _ => None,
    }
}

fn is_table(t: &Type) -> bool {
    matches!(t, Type::Named { h, .. } if h == "Table")
}

/// Whether a built-in function gives back a router or a part of one. What a route answers goes to
/// whoever asked, so a router has no label because of it.
fn makes_routes(ret: &Type) -> bool {
    matches!(ret, Type::Named { h, .. } if h == "Route" || h == "Router")
}

/// Questions about data, not the data: their answers are Public, unless they are about a secret
/// (`told`).
pub fn is_question(name: &str) -> bool {
    if name == "Text.length" || name == "List.length" {
        return true;
    }
    match builtin(name).map(|b| &b.sig) {
        Some(Type::Fn { params, ret, .. }) => matches!(**ret, Type::Bool) && !params.iter().any(|p| matches!(p, Type::Bool)),
        _ => false,
    }
}

/// Those questions and more, whose answers say something about a secret that they are asked about.
/// So does a sealed text: how long it is, and what comes out when this server opens it again.
fn asks_about(name: &str) -> bool {
    is_question(name)
        || matches!(name, "Response.status" | "Bytes.size" | "Table.count" | "Table.queryCount" | "RateLimit.take" | "Workflows.start" | "Seal.seal")
}

/// Questions about a field itself. The answer says which one it is, and nothing of what is in it.
fn says_which(name: &str) -> bool {
    matches!(name, "Field.path" | "Field.values" | "Field.attributes")
}

/// Functions that only say that something was done, whatever they are given.
fn says_nothing(name: &str) -> bool {
    matches!(builtin(name).map(|b| &b.sig), Some(Type::Fn { ret, .. }) if matches!(**ret, Type::Unit | Type::Never))
}

/// What a decision about `d` says. For personal data that is Public: how many members there are,
/// or whether two names are the same, is not what the label is there for.
fn told(d: &Data) -> Data {
    d.clone().covered(Label::Personal)
}

/// The effects that a type says it performs, other than those of its effect parameters: whoever
/// knows what these stand for counts them. Taking a label off is seen by nobody.
fn does_more(eff: &[String]) -> bool {
    eff.iter().any(|e| !is_open_eff(e) && e != "Declassify")
}

fn is_open_eff(e: &str) -> bool {
    is_eff_param(e) || e.starts_with('?')
}

/// Whether what a function of type `t` performs depends on functions inside of what it is given,
/// such as the field of a record.
fn does_with_inner(t: &Type) -> bool {
    let Type::Fn { params, .. } = t else { return false };
    let names = |t: &Type| {
        let mut any = false;
        walk_type(t, &mut |t| any |= matches!(t, Type::Fn { eff, .. } if eff.iter().any(|e| is_open_eff(e))));
        any
    };
    params.iter().any(|p| match p {
        Type::Fn { params, ret, .. } => params.iter().any(names) || names(ret),
        p => names(p),
    })
}

/// The arguments of a built-in function whose values it compares, and by which trait. What it
/// gives back depends on all that this trait looks at. One that performs something asks for `Eq`
/// only so that no function gets in.
fn compared_by(name: &str) -> impl Iterator<Item = (usize, Option<&'static str>)> + use<> {
    let b = builtin(name);
    let params = match b.map(|b| &b.sig) {
        Some(Type::Fn { params, eff, .. }) if eff.is_empty() => &params[..],
        _ => &[],
    };
    let bounds = b.and_then(|b| b.bounds.as_ref()).into_iter().flatten().filter(|(_, t)| is_comparing(t));
    let by_trait = bounds.flat_map(move |(of, t)| {
        let holds = move |p: &Type| parts_of(p).0.contains(of);
        params.iter().enumerate().filter(move |(_, p)| holds(p)).map(move |(n, _)| (n, Some(t.as_str())))
    });
    // It holds the row that is there against all of the one that is expected.
    let row = (name == "Table.swap").then_some((2, None));
    by_trait.chain(row)
}

/// Builtins that take only Public data: what they get leaves the program's control.
pub fn sinks_of(name: &str) -> Option<&'static [usize]> {
    match name {
        "Log.info" | "Log.warn" | "Log.error" => Some(&[0]),
        "Log.infoWith" | "Log.warnWith" | "Log.errorWith" => Some(&[0, 1]),
        "Events.publish" => Some(&[0, 1]),
        _ => None,
    }
}

/// Builtins that hand these arguments to another server, or to whoever asked (`How::Answered`).
/// Both may get Personal data, but no Secret.
fn leaves_by(name: &str) -> (How, &'static [usize]) {
    match name {
        "Http.send" | "Http.read" | "Http.forward" | "Http.sendStream" | "Http.readStream" | "Net.send" => (How::Sent, &[0, 1]),
        "Net.connect" => (How::Sent, &[0]),
        "Stream.write" | "Stream.writeBytes" => (How::Answered, &[0]),
        "Stream.event" => (How::Answered, &[0, 1]),
        _ => (How::Sent, &[]),
    }
}

/// Builtins that keep these arguments.
fn kept_by(name: &str) -> &'static [(usize, Kept)] {
    use Kept::{Bare, Row, Signal};
    match name {
        "Table.put" | "Table.insert" => &[(2, Row), (1, Bare)],
        "Table.swap" => &[(3, Row), (1, Bare)],
        "Table.update" => &[(1, Bare)],
        "Workflows.signal" => &[(2, Signal)],
        "Db.put" | "Objects.putIfAbsent" | "Objects.putIfMatch" => &[(0, Bare), (1, Bare)],
        // The server hands out what is in an asset to whoever knows its hash.
        "Files.save" | "Files.receive" | "Css.of" | "Js.of" => &[(0, Bare)],
        "Image.encode@1" => &[(0, Bare), (1, Bare), (2, Bare)],
        _ => &[],
    }
}

/// The argument of a built-in function that is a job. The one after it is what the job gets.
fn queues(name: &str) -> Option<usize> {
    match name {
        "Jobs.enqueue" => Some(0),
        "Jobs.enqueueAt" | "Jobs.enqueueOnce" => Some(1),
        _ => None,
    }
}

const READS: &str = "which table {} reads";
const TABLE: &str = "which table {} changes";

/// What a built-in function does that these arguments decide, where others can see it. `{}` stands
/// for its name.
fn decided_by(name: &str) -> &'static [(usize, &'static str)] {
    match name {
        "Table.get" | "Table.getMany" | "Table.keys" | "Table.rows" | "Table.count" | "Table.query" | "Table.queryCount" => &[(0, READS)],
        "Table.put" | "Table.insert" | "Table.update" => &[(0, TABLE)],
        "Table.delete" => &[(0, TABLE), (1, "which row {} deletes")],
        "Table.swap" => &[(0, TABLE), (2, "whether {} changes the row")],
        "Workflows.signal" => &[(0, "which run {} signals"), (1, "which signal {} sends")],
        "Durable.wait" => &[(0, "which signal {} waits for"), (1, "how long {} waits")],
        "Jobs.enqueueAt" => &[(0, "when {} runs its job")],
        "Jobs.enqueueOnce" => &[(0, "whether {} queues its job")],
        "Derive.get" => &[(0, "what {} makes")],
        "Net.recv" => &[(0, "which connection {} reads"), (1, "how much {} reads")],
        "Net.startTls" => &[(0, "which connection {} secures")],
        "Net.close" => &[(0, "which connection {} closes")],
        _ => &[],
    }
}

/// What the function given to a built-in function decides by answering `Err`.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Ended {
    /// Whether what a transaction did stays.
    Transaction,
    /// Whether a job runs again.
    Job,
}

/// What an `Err` decides there, and the argument that is the function.
fn ended_by(name: &str) -> Option<(usize, Ended)> {
    match name {
        "Table.atomic" | "Table.atomic@1" | "Table.attempt" => Some((0, Ended::Transaction)),
        _ => queues(name).map(|n| (n, Ended::Job)),
    }
}

/// Whether a value of type `t` may be an `Err`. Of a type parameter nobody knows. The runtime goes by
/// the constructor's name, and a type that an earlier version saved may have one of its own.
pub fn may_be_err(t: &Type, type_def: impl Fn(&str) -> Option<Arc<TypeDef>>) -> bool {
    match t {
        Type::Named { h, .. } => h == "Result" || type_def(h).is_some_and(|td| td.variants.iter().flatten().any(|(c, _)| c == "Err")),
        t => matches!(t, Type::Param { .. } | Type::Gen { .. } | Type::Var { .. }),
    }
}

/// Whether argument `n` of an operation of the environment may be Secret: its type says so, or it
/// is compared, signed or opened. A handler sees no label on the others, so they may be Personal at
/// most.
fn may_be_secret(name: &str, n: usize) -> bool {
    matches!((name, n), ("Secrets.matches" | "Secrets.hmacSha256" | "Seal.open", 1)) || !seen_args(name).contains(&n)
}

/// Whether nothing is said about a secret that a built-in function is given as argument `n`. Then
/// what comes out has to be as secret as that.
pub fn takes_secret(name: &str, n: usize) -> bool {
    let seen = seen_args(name).contains(&n) && !may_be_secret(name, n);
    let kept = kept_by(name).iter().any(|(at, _)| *at == n) || queues(name).is_some_and(|job| job + 1 == n);
    !(seen || kept || sinks_of(name).is_some_and(|s| s.contains(&n)) || leaves_by(name).1.contains(&n) || decided_by(name).iter().any(|(at, _)| *at == n))
}

/// How data is kept.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kept {
    /// A table's row: whoever reads it back sees the labels of its fields.
    Row,
    /// What a signal carries: whoever waits for it sees those of its fields.
    Signal,
    /// What a job gets. It runs later, maybe as newer code, which sees the label of its parameter
    /// and those of the fields in there.
    Job,
    /// A key, a text or a file, which has no place for a label. It may be Personal, but not Secret.
    Bare,
}

impl Kept {
    /// How sensitive data without a label of its own may be there.
    fn allows(self) -> Label {
        if self == Kept::Bare { Label::Personal } else { Label::Public }
    }
}

/// The argument of a built-in function that answers requests: a route's handler, a guard (where it
/// refuses) or a layer. What that gives back goes to whoever asked.
pub fn answers_by(name: &str) -> Option<usize> {
    match name {
        "Route.get" | "Route.post" | "Route.put" | "Route.patch" | "Route.delete" | "Route.any" | "Router.fallback" | "Router.layer" => Some(1),
        "Route.with" => Some(0),
        _ => None,
    }
}

/// Builtins that call their functions with what comes from a client or a topic. Others may call
/// one with what they are given.
fn calls_with_news(name: &str) -> bool {
    matches!(name, "Html.onText" | "Html.onSubmit" | "Sub.topic" | "Router.layer" | "Layer.rateLimit" | "Layer.rateLimitBy")
        || matches!(name, "Response.socket" | "Response.binarySocket" | "Response.socketWith" | "Response.binarySocketWith")
}

/// Traits whose methods turn all of a value into something else: that carries the labels of every
/// field inside.
fn takes_all(trait_: &str) -> bool {
    matches!(trait_, "Encode" | "Hash" | "Respond" | "Column")
}

/// Traits whose methods compare values: their answers are questions about every field inside.
fn is_comparing(trait_: &str) -> bool {
    matches!(trait_, "Eq" | "Order")
}

/// Traits whose methods look at all of a value.
fn sees_all(trait_: &str) -> bool {
    takes_all(trait_) || is_comparing(trait_)
}

fn lower(l: Label) -> &'static str {
    match l {
        Label::Public => "public",
        Label::Personal => "personal",
        Label::Secret => "secret",
    }
}

fn written(l: Label) -> &'static str {
    match l {
        Label::Public => "`@Public`",
        Label::Personal => "`@Personal`",
        Label::Secret => "`@Secret`",
    }
}

// ---- what a value carries ----

/// Where data comes from whose label is not known where the code is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Sym {
    /// Parameter `n` of the function number `of`: the definition itself is number 0, and each
    /// function written in it has the next one. For a function: what it gives back.
    Param { of: u32, n: u32 },
    /// Which field that parameter is, for a field path: what decided that, and not the label of
    /// what is in the field.
    Which { of: u32, n: u32 },
    /// Something of a `handle` in the function number `of` that is only known once all its clauses
    /// are: the state, what `resume` gives back, or what it says that this goes on. Or what an
    /// operation of the environment is given that may be secret, which its result then counts as
    /// too.
    Open { of: u32, n: u32 },
    /// All that is in some value of a type that is a type parameter of the definition: only a
    /// caller sees the labels inside it. It counts where a value is turned into text or JSON.
    Typed { by: By },
}

/// How code gets at all that is in a value of a type parameter.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum By {
    /// By something that takes a value of any type.
    Any,
    /// By a trait that turns it into something else, which the definition has to ask for, as in
    /// `<a: Encode>`.
    Asking,
    /// By one that compares it, as in `<a: Eq>`.
    Comparing,
}

impl By {
    /// How this trait gets at all that is in a value, if it does.
    fn of(trait_: &str) -> Option<By> {
        match trait_ {
            t if is_comparing(t) => Some(By::Comparing),
            t if takes_all(t) || t == "Handler" => Some(By::Asking),
            _ => None,
        }
    }

    /// Whether it needs this trait.
    fn asks(self, trait_: &str) -> bool {
        By::of(trait_) == Some(self)
    }
}

impl Sym {
    fn is_typed(self) -> bool {
        matches!(self, Sym::Typed { .. })
    }

    /// The function that it is part of.
    fn of(self) -> u32 {
        match self {
            Sym::Param { of, .. } | Sym::Which { of, .. } | Sym::Open { of, .. } => of,
            Sym::Typed { .. } => 0,
        }
    }
}

/// What labelled data is, by the hashes of the type or the definition that has the label.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Source {
    /// `Member.email`: this field, or another part of the type that a label is on.
    Field(Arc<str>, Arc<str>),
    /// What the type's own impl gives out.
    Impl(Arc<str>),
    /// `mail(to)`: this parameter of a definition.
    Param(Arc<str>, Arc<str>),
    /// `emailOf()`: what a definition gives back, where only its signature says so.
    Result(Arc<str>),
    /// `Mailer.send`: what goes through an operation of the program's own effect.
    Op(Arc<str>, Arc<str>),
    /// `Secrets`: a secret text that an operation of this built-in effect is given.
    Effect(Arc<str>),
    /// What a definition gives back, before that is looked up.
    Of(Arc<str>),
    /// What the routes behind a layer answer. That is said of those routes.
    Behind,
}

impl Source {
    /// How people read it. `called` says what the type or the definition with a hash is called.
    pub fn show(&self, called: &dyn Fn(&str) -> Option<String>) -> Option<String> {
        match self {
            Source::Field(t, part) | Source::Op(t, part) => Some(format!("{}.{part}", called(t)?)),
            Source::Impl(t) => called(t),
            Source::Effect(name) => Some(name.to_string()),
            // One of a function that a library keeps to itself still says what it is for.
            Source::Param(f, p) => Some(called(f).map_or_else(|| p.to_string(), |f| format!("{f}({p})"))),
            Source::Result(f) | Source::Of(f) => Some(format!("{}()", called(f)?)),
            Source::Behind => None,
        }
    }
}

/// What a value carries: a label, joined with those of the data that it comes from. Data that is
/// in a field with a label has that beside it, which speaks for it: only a higher one counts.
#[derive(Clone, PartialEq, Debug)]
struct Data {
    level: Label,
    /// What it is that has a label. Only `leaving` asks for it.
    names: Labelled,
    from: BTreeMap<Sym, Label>,
}

impl Default for Data {
    fn default() -> Data {
        Data::at(Label::Public)
    }
}

impl Data {
    fn at(level: Label) -> Data {
        Data { level, names: BTreeMap::new(), from: BTreeMap::new() }
    }

    fn of(s: Sym) -> Data {
        Data { from: [(s, Label::Public)].into(), ..Data::at(Label::Public) }
    }

    /// Whether that is news.
    fn join(&mut self, other: &Data) -> bool {
        let mut news = other.level > self.level;
        self.level = self.level.max(other.level);
        news |= add_labelled(&mut self.names, other.names.iter().map(|(s, l)| (s.clone(), *l)));
        for (s, cover) in &other.from {
            if self.from.get(s).is_none_or(|had| cover < had) {
                self.from.insert(*s, *cover);
                news = true;
            }
        }
        news
    }

    /// The same data in a field with the label `cover`.
    fn covered(mut self, cover: Label) -> Data {
        if self.level <= cover {
            self.level = Label::Public;
        }
        self.names.retain(|_, l| *l > cover);
        self.from.retain(|_, c| {
            *c = cover.max(*c);
            *c < Label::Secret
        });
        self
    }

    /// The part that comes from somewhere.
    fn only(&self, keep: impl Fn(Sym) -> bool) -> Data {
        Data { from: self.from.iter().filter(|(s, _)| keep(**s)).map(|(s, c)| (*s, *c)).collect(), ..Data::at(Label::Public) }
    }

    /// The part that doesn't come from these.
    fn without(&self, from: impl Fn(Sym) -> bool) -> Data {
        Data { from: self.only(|s| !from(s)).from, ..self.clone() }
    }

    /// The same with what is known by now of the data that it comes from put in.
    fn put(&self, known: &dyn Fn(Sym) -> Option<Data>) -> Data {
        let mut out = Data { from: BTreeMap::new(), ..self.clone() };
        for (s, cover) in &self.from {
            out.join(&known(*s).unwrap_or_else(|| Data::of(*s)).covered(*cover));
        }
        out
    }
}

/// A value: what it carries, and the functions that it is or holds. What a function may give back
/// when nobody gives it anything labelled is part of what it carries.
#[derive(Clone, Default)]
struct Value<'a> {
    data: Data,
    funs: Vec<Fun<'a>>,
}

#[derive(Clone)]
enum Fun<'a> {
    /// One that is written in the definition.
    Written(Rc<Lambda<'a>>),
    /// One by its name: a definition, a built-in function, an operation, a method, a constructor
    /// or a field path.
    Named(&'a Expr),
    /// One that the built-in function of this name made, such as the layer of `Layer.timeout`.
    Made(&'a Expr),
    /// One that came in with a parameter.
    Given(Sym),
    /// One that is in this field of a record.
    In(&'a str, Rc<Fun<'a>>),
    /// One that a secret chose: calling it may show which one it is.
    Chosen(Rc<Data>, Rc<Fun<'a>>),
    /// No function, but a table: which one it is may be chosen too. What the value carries may come
    /// from the rest of the record that it was in, such as what a query looks for.
    Table,
    /// One from elsewhere, such as the field of a record that came in, with what its type says
    /// about labels.
    Other(Option<Rc<Says>>),
}

impl PartialEq for Fun<'_> {
    fn eq(&self, o: &Self) -> bool {
        match (self, o) {
            (Fun::Written(a), Fun::Written(b)) => Rc::ptr_eq(a, b),
            (Fun::Named(a), Fun::Named(b)) | (Fun::Made(a), Fun::Made(b)) => std::ptr::eq(*a, *b),
            (Fun::Given(a), Fun::Given(b)) => a == b,
            (Fun::In(f, a), Fun::In(g, b)) => f == g && a == b,
            (Fun::Chosen(c, a), Fun::Chosen(d, b)) => c == d && a == b,
            (Fun::Other(a), Fun::Other(b)) => a == b,
            (Fun::Table, Fun::Table) => true,
            _ => false,
        }
    }
}

impl<'a> Fun<'a> {
    /// What it is in the field `name` of the record that it is part of.
    fn in_field(self, name: &str) -> Option<Fun<'a>> {
        match self {
            Fun::In(f, g) => (f == name).then(|| (*g).clone()),
            Fun::Chosen(by, g) => Some(Fun::Chosen(by, Rc::new((*g).clone().in_field(name)?))),
            g => Some(g),
        }
    }

    /// The same, where the type says that it is a table.
    fn table(self) -> Fun<'a> {
        match self {
            Fun::Chosen(by, g) => Fun::Chosen(by, Rc::new((*g).clone().table())),
            _ => Fun::Table,
        }
    }
}

impl<'a> Value<'a> {
    /// The same after a decision that says `by`.
    fn chosen(mut self, by: &Data) -> Value<'a> {
        if *by != Data::default() {
            self.data.join(by);
            let by = Rc::new(by.clone());
            for f in &mut self.funs {
                // Of a function of which nothing is known, what the value carries counts.
                if !matches!(f, Fun::Other(None)) {
                    *f = Fun::Chosen(by.clone(), Rc::new(f.clone()));
                }
            }
        }
        self
    }

    /// A value that may hold functions of which nothing is known.
    fn other(data: Data) -> Value<'a> {
        Value { data, funs: vec![Fun::Other(None)] }
    }

    /// One that may hold functions of which this is known.
    fn said(data: Data, says: Vec<Rc<Says>>) -> Value<'a> {
        if says.is_empty() { Value::other(data) } else { Value { data, funs: says.into_iter().map(|s| Fun::Other(Some(s))).collect() } }
    }

    /// Whether that is news. Past so many functions, they count as ones of which nothing is known.
    fn join(&mut self, v: &Value<'a>) -> bool {
        const MOST: usize = 16;
        let mut news = self.data.join(&v.data);
        for f in &v.funs {
            let f = if self.funs.len() < MOST { f } else { &Fun::Other(None) };
            if !self.funs.contains(f) {
                self.funs.push(f.clone());
                news = true;
            }
        }
        news
    }
}

// ---- what types say ----

/// What a function type says about labels.
#[derive(Debug, PartialEq)]
struct Says {
    /// The most sensitive data that each of its parameters takes, where it has a label.
    takes: Vec<Option<Label>>,
    gives: Option<Label>,
    /// Whether it performs nothing.
    quiet: bool,
}

/// What the function types in `t` say that have labels. `at` is where `t` is in the type that
/// `labels` belongs to (see `TermLabels::inside`), and `all` a label on `t` as a whole.
fn says_in(t: &Type, at: &str, labels: Option<&BTreeMap<String, Label>>, all: Option<Label>, out: &mut Vec<Rc<Says>>) {
    match t {
        t if t.as_effects().is_some() => {}
        Type::Fn { params, eff, .. } => {
            let within = |step: String| {
                let inside = labels.into_iter().flat_map(|l| l.range(step.clone()..)).take_while(|(k, _)| k.starts_with(&step)).map(|(_, l)| *l);
                inside.max().max(all)
            };
            let takes = (0..params.len()).map(|k| within(format!("{at}({k})"))).collect();
            let says = Says { takes, gives: within(format!("{at}()")), quiet: eff.is_empty() };
            if says.gives.is_some() || says.takes.iter().any(|l| l.is_some()) {
                out.push(Rc::new(says));
            }
        }
        Type::List { a } | Type::Option { a } => says_in(a, &format!("{at}<0>"), labels, all, out),
        Type::Named { args: Some(args), .. } => {
            for (i, a) in args.iter().enumerate() {
                says_in(a, &format!("{at}<{i}>"), labels, all, out);
            }
        }
        _ => {}
    }
}

fn gives(says: &[Rc<Says>]) -> Option<Label> {
    says.iter().filter_map(|s| s.gives).max()
}

/// The label of a field or of a part of an operation, and what its type says about functions.
fn part_says(t: Option<&Type>, at: &str, labels: Option<&BTreeMap<String, Label>>) -> (Label, Vec<Rc<Says>>) {
    let label = labels.and_then(|l| l.get(at)).copied();
    let mut says = Vec::new();
    if let Some(t) = t {
        says_in(t, at, labels, label, &mut says);
    }
    (label.max(gives(&says)).unwrap_or(Label::Public), says)
}

fn field_type<'t>(td: &'t TypeDef, field: &str) -> Option<&'t Type> {
    td.record.iter().flatten().find(|(f, _)| f == field).map(|(_, t)| t)
}

fn field_says(td: &TypeDef, field: &str) -> (Label, Vec<Rc<Says>>) {
    part_says(field_type(td, field), field, td.labels.as_ref())
}

/// What it is in some data that has a label, with that.
pub type Labelled = BTreeMap<Source, Label>;

/// The highest label in there.
pub fn highest(found: &Labelled) -> Label {
    found.values().copied().max().unwrap_or(Label::Public)
}

/// Whether that is news.
pub fn add_labelled(found: &mut Labelled, more: impl IntoIterator<Item = (Source, Label)>) -> bool {
    let mut news = false;
    for (what, l) in more {
        if found.get(&what) < Some(&l) {
            found.insert(what, l);
            news = true;
        }
    }
    news
}

/// What is in a value that has a label, where all of it is turned into something else.
struct Inside<'e> {
    env: &'e dyn TypeEnv,
    /// The types that were gone through.
    seen: HashSet<String>,
    /// The types whose dictionary of a trait was, by that trait and with their arguments.
    turned: HashSet<String>,
    found: Labelled,
    /// How it gets at values of the type parameters in there. What they hold only a caller knows.
    open: BTreeSet<By>,
    /// How impls can do that where the code is: by the traits that it asks for.
    asked: BTreeSet<By>,
}

impl<'e> Inside<'e> {
    fn new(env: &'e dyn TypeEnv) -> Inside<'e> {
        Inside { env, seen: HashSet::new(), turned: HashSet::new(), found: Labelled::new(), open: BTreeSet::new(), asked: BTreeSet::new() }
    }

    /// Add what is in a value of type `t`. For a function, that is what is in what it gives back.
    fn all(&mut self, t: &Type) {
        if is_open(t) {
            self.open.insert(By::Any);
        }
        self.held(t);
    }

    /// Add what an impl may give out of such a value if nothing is known of the impl.
    fn any(&mut self, t: &Type) {
        if is_open(t) {
            self.open.extend(&self.asked);
        }
        self.held(t);
    }

    fn held(&mut self, t: &Type) {
        match t {
            Type::List { a } | Type::Option { a } => self.held(a),
            Type::Fn { ret, .. } => self.held(ret),
            // The messages of a page stay on the server.
            Type::Named { h, .. } if h == "Html" => {}
            Type::Named { h, args } => {
                args.iter().flatten().for_each(|a| self.held(a));
                if !labelled(t, self.env) || !self.seen.insert(h.clone()) {
                    return;
                }
                let Some(td) = self.env.type_def(h) else { return };
                self.fields(h, &td);
                let parts = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
                parts.for_each(|t| self.held(&unself(t, h)));
            }
            _ => {}
        }
    }

    /// Add what comes out of a value of type `t` when `trait_` turns it into something else. An
    /// impl that the program has of its own may leave some of it out, and gets at what its type
    /// parameters stand for through the traits that it asks for.
    fn through(&mut self, trait_: &str, t: &Type) {
        const MOST: usize = 1000;
        if matches!(t, Type::Param { .. } | Type::Gen { .. }) {
            self.open.extend(By::of(trait_).filter(|_| is_open(t)));
            return;
        }
        match (trait_, t) {
            ("Handler", Type::Fn { ret, .. }) => return self.answered(ret, false),
            ("Handler", _) => return,
            // An impl of this one only says that a query may compare what is inside.
            ("Column", _) => return self.any(t),
            _ => {}
        }
        // Only the type of what is answered, or of what an `Option` of that holds, has an impl of
        // `Respond`. All else is written as JSON.
        let inside = if trait_ == "Respond" { "Encode" } else { trait_ };
        let (h, args) = match t {
            Type::Option { a } => return self.through(trait_, a),
            Type::List { a } => return self.through(inside, a),
            Type::Fn { ret, .. } => return self.through(inside, ret),
            Type::Named { h, args } if h != "Html" => (h, args.as_deref().unwrap_or_default()),
            _ => return,
        };
        if !(names_labels(t, self.env) || is_open(t)) || !self.turned.insert(format!("{trait_} {h}{args:?}")) {
            return;
        }
        // A type that has itself inside for larger arguments has no end.
        if self.turned.len() > MOST || too_large(t) {
            return self.any(t);
        }
        if builtin_typedef(h).is_some() {
            return args.iter().for_each(|a| self.through(inside, a));
        }
        if let Some((e, def)) = self.env.impl_for(trait_, h) {
            // One with an error may give out anything.
            let (Some(l), Some(head)) = (gives_out(&e, &def, trait_, h, self.env), impl_head(&def)) else { return self.all(t) };
            if l > Label::Public {
                add_labelled(&mut self.found, [(Source::Impl(h.as_str().into()), l)]);
            }
            stands_for(head, t, &mut |i, t| {
                let bounds = def.tparams.iter().flatten().nth(i as usize).and_then(|p| p.bounds.as_ref());
                bounds.into_iter().flatten().filter(|b| sees_all(b)).for_each(|b| self.through(b, t));
            });
            if for_every_use(head) {
                return;
            }
        }
        if trait_ != inside {
            return self.through(inside, t);
        }
        let Some(td) = self.env.type_def(h) else { return };
        self.fields(h, &td);
        FieldTypes::of(&td, h, args).all().for_each(|t| self.through(inside, t));
    }

    /// Add what a route answers with, as [`answered`] says.
    fn answered(&mut self, ret: &Type, guard: bool) {
        match ret {
            Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => a.iter().skip(usize::from(guard)).for_each(|t| self.through("Respond", t)),
            t if !guard => self.through("Respond", t),
            _ => {}
        }
    }

    fn fields(&mut self, h: &str, td: &TypeDef) {
        let h: Arc<str> = h.into();
        self.found.extend(td.labels.iter().flatten().map(|(at, l)| (Source::Field(h.clone(), at.as_str().into()), *l)));
    }
}

/// What a route answers with that has a label, if its handler returns `ret`. `guard`: that is what
/// a guard returns, which answers only where it refuses.
pub fn answered(ret: &Type, guard: bool, env: &dyn TypeEnv) -> Labelled {
    let mut inside = Inside::new(env);
    inside.answered(ret, guard);
    inside.found
}

thread_local! {
    /// How sensitive what stored impls give out is, by hash.
    static GIVEN: RefCell<HashMap<String, Label>> = RefCell::new(HashMap::new());
    static LOOKING: RefCell<Looking> = RefCell::default();
}

/// The impls that are being looked at because one of them is, by hash, or by trait and type if they
/// are being edited. They may use each other. Then each starts out giving nothing, and all are gone
/// through until there is nothing new.
#[derive(Default)]
struct Looking {
    /// None: it has an error.
    done: HashMap<String, Option<Label>>,
    going: HashSet<String>,
    /// What was found the last time.
    before: HashMap<String, Option<Label>>,
    /// Whether one was used before it was done.
    early: bool,
}

/// How far impls are followed that use each other's. All that is in the value counts past that.
const DEEPEST_IMPL: usize = 32;

/// What the definition `name` sees, which was accepted before: it may look inside the opaque types
/// that it needs. Whose they are is not asked again, as it can't be here for those of a library.
pub(crate) struct Accepted<'e> {
    env: &'e dyn TypeEnv,
    name: &'e str,
    /// The impls that stored code names, by trait and type. It runs with these, whatever impls
    /// there are around it by now.
    impls: Option<HashMap<String, (Expr, Arc<TermDef>)>>,
}

impl<'e> Accepted<'e> {
    /// For `d`, as it is stored under the hash `name`, with the others in its cycle by their hashes.
    pub fn stored(name: &'e str, d: &TermDef, env: &'e dyn TypeEnv) -> Accepted<'e> {
        let mut impls = HashMap::new();
        walk_expr(&d.body, &mut |e| {
            let ExprKind::Ref { h, .. } = &e.k else { return };
            let Some(def) = env.term_def(e) else { return };
            if let Some(key) = impl_key(&def) {
                impls.insert(key, (Expr::new(ExprKind::Ref { h: h.clone(), d: None }), def));
            }
        });
        Accepted { env, name, impls: Some(impls) }
    }
}

impl TypeEnv for Accepted<'_> {
    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        let td = self.env.type_def(h)?;
        if td.opaque.is_none() {
            return Some(td);
        }
        Some(Arc::new(TypeDef { opaque: Some(vec![self.name.to_string()]), ..TypeDef::clone(&td) }))
    }
    fn term_sig(&self, e: &Expr) -> TResult<Type> {
        self.env.term_sig(e)
    }
    fn type_name(&self, h: &str) -> String {
        self.env.type_name(h)
    }
    fn in_library(&self, h: &str) -> bool {
        self.env.in_library(h)
    }
    fn outdated(&self, h: &str) -> Option<String> {
        self.env.outdated(h)
    }
    fn term_name(&self, e: &Expr) -> Option<String> {
        self.env.term_name(e)
    }
    fn term_def(&self, e: &Expr) -> Option<Arc<TermDef>> {
        self.env.term_def(e)
    }
    fn stored_hash(&self, e: &Expr) -> Option<String> {
        self.env.stored_hash(e)
    }
    fn flows(&self, e: &Expr) -> Option<Vec<u32>> {
        self.env.flows(e)
    }
    fn done(&self, name: &str) -> Option<u64> {
        self.env.done(name)
    }
    fn impl_for(&self, trait_: &str, head: &str) -> Option<(Expr, Arc<TermDef>)> {
        match &self.impls {
            Some(named) => named.get(&format!("{trait_}|{head}")).cloned(),
            None => self.env.impl_for(trait_, head),
        }
    }
    fn table_name(&self, e: &Expr) -> Option<String> {
        self.env.table_name(e)
    }
    fn table_called(&self, made: &str) -> Option<String> {
        self.env.table_called(made)
    }
    fn is_test(&self, e: &Expr) -> bool {
        self.env.is_test(e)
    }
}

/// Whether an impl for the type `head` is for every use of it, not for some arguments alone.
fn for_every_use(head: &Type) -> bool {
    let Type::Named { args, .. } = head else { return true };
    let mut params = HashSet::new();
    args.iter().flatten().all(|a| match a {
        Type::Param { i } => params.insert(*i),
        a => matches!(a.as_effects(), Some([e]) if is_eff_param(e)),
    })
}

/// How sensitive what an impl of `trait_` for the type `head` gives out is, apart from what is in
/// the types that its type parameters stand for. None if it has an error.
fn gives_out(e: &Expr, def: &TermDef, trait_: &str, head: &str, env: &dyn TypeEnv) -> Option<Label> {
    let stored = env.stored_hash(e);
    if let Some(l) = stored.as_ref().and_then(|h| GIVEN.with_borrow(|g| g.get(h).copied())) {
        return Some(l);
    }
    let key = stored.clone().unwrap_or_else(|| format!("{trait_}|{head}"));
    let known = LOOKING.with_borrow_mut(|k| {
        if k.going.contains(&key) {
            k.early = true;
            return Some(k.before.get(&key).copied().unwrap_or(Some(Label::Public)));
        }
        k.done.get(&key).copied()
    });
    if let Some(l) = known {
        return l;
    }
    let depth = LOOKING.with_borrow_mut(|k| {
        k.going.insert(key.clone());
        k.going.len()
    });
    let first = depth == 1;
    let name = env.term_name(e).unwrap_or_else(|| trait_.to_string());
    let by_hash = stored.as_ref().map(|h| by_hash(h, def));
    let (def, env) = match &by_hash {
        Some(d) => (d, Accepted::stored(&name, d, env)),
        None => (def, Accepted { env, name: &name, impls: None }),
    };
    let gives = loop {
        let gives = if depth > DEEPEST_IMPL {
            None
        } else {
            // Its code may nest as deep as the code that is being checked.
            nested::on_stack(nested::MAX_NESTING, || check_term(&name, def, false, &env)).ok().map(|r| r.gives)
        };
        let again = LOOKING.with_borrow_mut(|k| {
            k.done.insert(key.clone(), gives);
            if !first {
                k.going.remove(&key);
                return false;
            }
            let done = std::mem::take(&mut k.done);
            let news = std::mem::take(&mut k.early) && done != k.before;
            k.before = done;
            news
        });
        if !again {
            break gives;
        }
    };
    if first {
        LOOKING.take();
        if let (Some(h), Some(l)) = (stored, gives) {
            GIVEN.with_borrow_mut(|g| {
                if g.len() >= KEPT_MAX {
                    g.clear();
                }
                g.insert(h, l);
            });
        }
    }
    gives
}

/// Whether a type names a type parameter.
fn is_open(t: &Type) -> bool {
    let mut any = false;
    walk_type(t, &mut |t| any |= matches!(t, Type::Param { .. } | Type::Gen { .. }) && !t.is_effects_mark());
    any
}

/// Whether a value of type `t` only says that something was done, or how often.
fn holds_nothing(t: &Type) -> bool {
    match t {
        Type::Unit | Type::Never => true,
        Type::List { a } | Type::Option { a } => holds_nothing(a),
        _ => false,
    }
}

// ---- what is found out about functions ----

/// A function that is written in the definition, with its own parameters still open.
struct Lambda<'a> {
    of: u32,
    params: usize,
    gives: Data,
    /// Whether it may give back functions.
    funs: bool,
    /// Whether it may answer `Err`, as far as the code shows that. The check itself goes by types.
    errs: bool,
    /// How sensitive data from its parameters may be at most.
    limits: Vec<(Sym, Label, Why<'a>)>,
    calls: Vec<Called<'a>>,
    /// Whether it performs something.
    does: bool,
}

/// What a function is called with that came in with a parameter.
#[derive(Clone)]
struct Called<'a> {
    on: Sym,
    args: Vec<Data>,
    /// What decided that it is called.
    after: Data,
    site: Site<'a>,
}

impl<'a> Called<'a> {
    /// The same with other data.
    fn map(self, f: impl Fn(&Data) -> Data) -> Called<'a> {
        Called { args: self.args.iter().map(&f).collect(), after: f(&self.after), ..self }
    }

    fn data(&self) -> impl Iterator<Item = &Data> {
        self.args.iter().chain([&self.after])
    }
}

/// Where a function is called.
#[derive(Clone, Copy)]
struct Site<'a> {
    /// The function, as written.
    f: &'a Expr,
    /// The arguments, or None where something else calls it that it was passed to.
    args: Option<&'a [Expr]>,
    /// Its type says that it performs nothing.
    quiet: bool,
    /// The arguments that are functions whose types say so, as bits.
    quiet_args: u64,
    /// The arguments that hold nothing of a type parameter, as bits. The check itself knows the
    /// types instead.
    closed_args: u64,
    /// The call names an impl, so the type's own one may not be what is used.
    using: bool,
    /// Whether a built-in function gets its arguments here in the order that it had before 1.0
    /// ([`order_before`]). None where the code doesn't show it.
    turned: Option<bool>,
}

impl<'a> Site<'a> {
    /// Where argument `i` of this call is called in turn.
    fn arg(self, i: usize, quiet: bool) -> Site<'a> {
        let known = i < 64 && self.quiet_args & (1 << i) != 0;
        Site { quiet: quiet || known, ..Site::of(self.args.and_then(|a| a.get(i)).unwrap_or(self.f)) }
    }

    /// Where something else calls `f`, of which no more is known.
    fn of(f: &'a Expr) -> Site<'a> {
        Site { f, args: None, quiet: false, quiet_args: 0, closed_args: 0, using: false, turned: None }
    }
}

/// Which values that a function takes `Walk::content` looks into.
#[derive(Clone, Copy)]
enum Inner {
    /// What it takes as this argument.
    Arg(usize),
    /// Those of its type parameters, as `Sym::Typed` says.
    Params { by: By },
}

/// Why data may only be so sensitive somewhere.
#[derive(Clone, Copy)]
struct Why<'a> {
    what: What<'a>,
    /// Where: the argument that the data is in, or the function that something else calls with it.
    at: Option<Span>,
    /// That argument.
    arg: Option<&'a Expr>,
}

#[derive(Clone, Copy)]
enum What<'a> {
    /// The built-in function shows it to others.
    Shown(&'a str),
    /// The built-in function sends it to another server, or to whoever asked. `to` is the origin,
    /// where the code names it.
    Leaves { name: &'a str, how: How, to: Option<&'a str> },
    /// It is what a route's handler, guard or layer gives back: this one.
    Answered(&'a Expr),
    /// The built-in function keeps it.
    Kept(&'a str, Kept),
    /// Parameter `n` of the definition has a label.
    Labelled { f: &'a Expr, n: usize, allowed: Label },
    /// The definition does something with what it is given.
    Passed { f: &'a Expr, what: Sym, how: How, allowed: Label },
    /// All that is known of the function is its type.
    Untold { f: Untold<'a>, n: usize, allowed: Option<Label> },
    /// It is what an operation gives back.
    Resumed { allowed: Label },
    /// It is what a function gives back, which a type says less of.
    Gives { place: Place<'a>, allowed: Label },
    /// It decides whether this is done, or whether a handler resumes. `by`: where, if the
    /// definition's own code decides it. `waits`: this comes after a `resume`, and that is a `?`
    /// which may end the function before `resume` is done.
    Decides { does: Option<&'a Expr>, by: Option<Span>, waits: bool },
    /// It decides this about what the built-in function does (see `decided_by`).
    Chooses { name: &'a str, what: &'static str },
    /// It is what the function given to `f` answers, and an `Err` decides this (see `ended_by`).
    /// `given`: that is a function which came in, so a caller knows whether it may be one.
    Ends { f: &'a Expr, what: Ended, given: bool },
    /// A query compares it with what is in the rows, or the other way round.
    Compared,
}

#[derive(Clone, Copy)]
enum Untold<'a> {
    Param(Sym),
    Op(&'a str, &'a str),
    /// An operation of the environment.
    Env(&'a str),
    Method(&'a str, &'a str),
    /// The handlers of the routes behind a guard.
    Guarded,
    Value(&'a Expr),
}

/// Where a function goes whose type says something about labels. `Path`: into the field that the
/// path leads to.
#[derive(Clone, Copy)]
enum Place<'a> {
    Param { f: &'a Expr, n: usize },
    Field { type_: &'a str, name: &'a str },
    Path(&'a Expr),
    Op { eff: &'a str, op: &'a str },
    Result,
}

/// What a definition does with data that may only be so sensitive, for those that call it. The
/// last one is what they are told if it does several.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum How {
    /// This one is only about what an argument is, and the others also about what comes out of a
    /// function that is given.
    Compared,
    /// This counts only where what comes out may be an `Err`.
    Ends(Ended),
    Decides,
    Resumed,
    Taken,
    Untold,
    Kept(Kept),
    Answered,
    Sent,
    Shown,
}

impl What<'_> {
    fn how(&self) -> How {
        match self {
            What::Shown(_) => How::Shown,
            What::Leaves { how, .. } => *how,
            What::Answered(_) => How::Answered,
            What::Kept(_, kept) => How::Kept(*kept),
            What::Passed { how, .. } => *how,
            What::Labelled { .. } | What::Gives { .. } => How::Taken,
            What::Untold { .. } => How::Untold,
            What::Resumed { .. } => How::Resumed,
            What::Ends { what, given: true, .. } => How::Ends(*what),
            What::Decides { .. } | What::Chooses { .. } | What::Ends { .. } => How::Decides,
            What::Compared => How::Compared,
        }
    }
}

/// What a definition does with its arguments, as far as its signature doesn't say it.
#[derive(Clone, PartialEq, Debug, Default)]
struct Known {
    /// What its result carries.
    gives: Data,
    /// How sensitive data may be at most, by where it comes from.
    limits: BTreeMap<(Sym, Label), How>,
    /// The functions that it is given and calls, by parameter and number of arguments.
    calls: BTreeMap<(Sym, usize), Calls>,
}

/// How a definition calls a function that it is given.
#[derive(Clone, PartialEq, Debug)]
struct Calls {
    args: Vec<Data>,
    /// What decided that.
    after: Data,
    /// The function's type says that it performs nothing.
    quiet: bool,
}

impl Known {
    /// Whether `s` counts anywhere: the labels inside values of its type parameters.
    fn has(&self, s: Sym) -> bool {
        let has = |d: &Data| d.from.contains_key(&s);
        has(&self.gives) || self.limits.keys().any(|(of, _)| *of == s) || self.calls.values().any(|c| c.args.iter().chain([&c.after]).any(has))
    }
}

/// How much is kept of stored definitions and types.
const KEPT_MAX: usize = 100_000;

thread_local! {
    static KNOWN: RefCell<reach::Memo<Known>> = RefCell::default();
    /// Whether each stored type has a label, itself or in a type inside it, by hash.
    static LABELLED: RefCell<HashMap<String, bool>> = RefCell::new(HashMap::new());
}

/// What the definitions do that `code` names.
fn named(code: &Expr, env: &dyn TypeEnv) -> HashMap<String, Known> {
    reach::named(code, env, &KNOWN, &|f, known| {
        let mut w = Walk { checked: f.is_checked(env), ..Walk::new(env, known, f.cycle(), &f.def, None) };
        // Nothing is an error without types.
        w.definition().map(|v| w.known(&v)).unwrap_or_default()
    })
}

pub struct LabelContext<'a> {
    pub def_name: String,
    pub env: &'a dyn TypeEnv,
    /// The type the checker inferred for an expression, with variables solved.
    pub type_of: &'a dyn Fn(&Expr) -> Option<Type>,
    /// How a type prints, for messages.
    pub show: &'a dyn Fn(&Type) -> String,
    /// What each effect parameter of the definition that an expression names stands for there.
    pub stands_for: &'a dyn Fn(&Expr) -> StandsFor,
}

/// Effect parameters, and the effects that each stands for.
pub type StandsFor = Vec<(String, Vec<String>)>;

/// Whether labels play a part in checking `d`: its signature has some, or a definition, a type or
/// an operation that it uses. Nothing can carry a label otherwise. Where they do, the check goes
/// through all the code that `d` reaches.
pub fn matter(d: &TermDef, env: &dyn TypeEnv) -> bool {
    let signed = |d: &TermDef| d.labels.as_ref().is_some_and(|l| l.params.is_some() || l.ret.is_some() || l.inside.is_some());
    let typed = |t: &Type| names_labels(t, env);
    let (mut matter, mut serializes) = (signed(d), false);
    walk_expr(&d.body, &mut |e| match &e.k {
        ExprKind::Builtin { name, .. } => serializes |= serialize_arg(name).is_some() || compared_by(name).next().is_some(),
        ExprKind::Method { trait_, .. } => serializes |= sees_all(trait_),
        // Its clause is given what may be a secret elsewhere.
        ExprKind::Handle { eff, ops, .. } => {
            let secret = |c: &HandleClause| (0..c.names.len()).any(|n| may_be_secret(&format!("{eff}.{}", c.op), n));
            matter |= effect_info(eff).is_some() && ops.iter().any(secret);
        }
        ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } if !matter => match env.term_def(e) {
            Some(def) => {
                matter = signed(&def) || typed(&def.sig);
                serializes |= def.tparams.iter().flatten().any(|p| !p.eff);
            }
            None => matter = env.term_sig(e).is_ok_and(|t| typed(&t)),
        },
        _ => {}
    });
    // Whoever calls the method of an impl doesn't see what it does with the types that it is for.
    matter = matter || (serializes && d.impl_.is_some() && d.tparams.iter().flatten().any(|p| !p.eff));
    if !matter {
        walk_term_types(d, &mut |t| matter = matter || labelled(t, env));
    }
    matter
}

/// Whether a type has a label that `t` names, or a type inside one of these.
fn names_labels(t: &Type, env: &dyn TypeEnv) -> bool {
    let mut any = false;
    walk_type(t, &mut |t| any = any || labelled(t, env));
    any
}

/// Whether the named type `t` has a label, or a type inside it. Its arguments are looked at on
/// their own.
fn labelled(t: &Type, env: &dyn TypeEnv) -> bool {
    let Type::Named { h, .. } = t else { return false };
    if builtin_typedef(h).is_some() {
        return false;
    }
    LABELLED.with(|m| m.borrow().get(h).copied()).unwrap_or_else(|| {
        let (mut any, mut seen, mut next, mut all_read) = (false, HashSet::from([h.clone()]), vec![h.clone()], true);
        while let Some(h) = next.pop() {
            let Some(td) = env.type_def(&h) else {
                all_read = false;
                continue;
            };
            any |= td.labels.is_some();
            let parts = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts)).chain(&td.signal);
            for t in parts {
                walk_type(t, &mut |t| {
                    if let Type::Named { h, .. } = t
                        && builtin_typedef(h).is_none()
                        && seen.insert(h.clone())
                    {
                        next.push(h.clone());
                    }
                });
            }
        }
        if all_read {
            LABELLED.with(|m| {
                let mut m = m.borrow_mut();
                if m.len() >= KEPT_MAX {
                    m.clear();
                }
                m.insert(h.clone(), any);
            });
        }
        any
    })
}

/// Check where the labelled data of a definition goes. Gives how sensitive what the methods of an
/// impl give out is.
pub fn check_labels(d: &TermDef, cx: &LabelContext) -> TResult<Label> {
    if !matter(d, cx.env) {
        return Ok(Label::Public);
    }
    let known = named(&d.body, cx.env);
    let mut w = Walk::new(cx.env, &known, None, d, Some(cx));
    if d.impl_.is_some() { w.methods() } else { w.check().map(|()| Label::Public) }
}

/// Labelled data that leaves the program.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub struct Leaves {
    /// Public: what the code calls public without a label that is known there.
    pub label: Label,
    /// What it is, where that is known.
    pub what: Option<Source>,
    pub to: To,
}

/// Where labelled data goes that leaves the program.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum To {
    /// Whoever asked for the route.
    Asker,
    /// Another server: this origin, or one that is only known as the program runs.
    Server(Option<String>),
    /// Anyone, as the code says so with `asPublic`, and why.
    Anyone(Option<String>),
}

/// Whether a built-in function takes a label away, for a reason that the code says.
pub fn makes_public(name: &str) -> bool {
    matches!(name, "asPublic" | "declassify")
}

/// Where the code of the stored definition `d` lets labelled data leave the program, and what
/// labelled data it gives back. Nothing is refused, so this can be asked of any code. What
/// comes in with a parameter without a label, a caller says. What routes answer that the code
/// makes isn't in it: that is for `answered`, with the impls that they are served with.
pub fn leaving(d: &TermDef, cx: &LabelContext) -> (BTreeSet<Leaves>, Labelled) {
    let mut public = false;
    walk_expr(&d.body, &mut |e| public |= matches!(&e.k, ExprKind::Builtin { name, .. } if makes_public(name)));
    if d.impl_.is_some() || !(public || matter(d, cx.env)) {
        return Default::default();
    }
    let known = named(&d.body, cx.env);
    let mut w = Walk { noted: Some(BTreeSet::new()), ..Walk::new(cx.env, &known, None, d, Some(cx)) };
    let mut gives = w.definition().map(|r| r.data.names).unwrap_or_default();
    let declared = result_says(d).0.unwrap_or(Label::Public);
    if highest(&gives) < declared {
        gives.insert(Source::Result(cx.def_name.as_str().into()), declared);
    }
    (w.noted.unwrap_or_default(), gives)
}

// ---- going through the code ----

/// A variable in scope, with its type if that is easy to tell.
struct Local<'a> {
    v: Value<'a>,
    t: Option<Type>,
}

/// The handler whose clauses are being gone through.
struct Handler {
    /// The label of what the operation of this clause gives back, and what its type says.
    gives: Label,
    says: Vec<Rc<Says>>,
    /// What the state is once a clause has resumed with a new one.
    state: Data,
    resumed: Sym,
    /// What the operation is given that may be secret.
    secret: Sym,
    /// What it says that a clause goes on after `resume`: no `?` ended the function meanwhile.
    went_on: Sym,
}

/// What the code of one function does, as far as it has been gone through.
struct Frame<'a> {
    of: u32,
    limits: BTreeMap<(Sym, Label), Why<'a>>,
    calls: BTreeMap<(Sym, usize), Called<'a>>,
    /// What a `?` returns early, and the first one that returns labelled data, or says something
    /// about a secret by returning.
    early: Data,
    early_at: Option<(Span, &'static str)>,
    /// What each `?` so far says by not having returned, and the first one that says something
    /// about a secret, or about what is still open.
    past: Data,
    past_at: Option<Span>,
    /// Whether it performs something.
    does: bool,
}

/// A walk through the code of one definition.
struct Walk<'a> {
    env: &'a dyn TypeEnv,
    known: &'a HashMap<String, Known>,
    cycle: Option<&'a str>,
    d: &'a TermDef,
    /// For the definition that is being checked. Without it nothing is an error, and types are only
    /// known where they are easy to tell.
    cx: Option<&'a LabelContext<'a>>,
    /// It performs nothing, so nothing in it can show what it is given to anyone.
    quiet: bool,
    /// It has type parameters.
    generic: bool,
    /// Its code was checked before, so it names the impls that it uses.
    checked: bool,
    /// What the types of its parameters say about labels.
    says: Vec<Vec<Rc<Says>>>,
    /// The function that the code is in, after those that this one is written in.
    frames: Vec<Frame<'a>>,
    /// The parameters of every function, by number.
    params: Vec<&'a [Param]>,
    handlers: Vec<Handler>,
    /// What the decisions say that led to where the walk is, and where the last one is.
    after: Data,
    after_at: Option<Span>,
    /// The first error that a secret decides what is done.
    late: Option<Box<ShadowError>>,
    /// How many `Open` ones there are.
    opened: u32,
    /// How far calls of known functions are inside each other, and how many there have been.
    depth: usize,
    steps: usize,
    /// Where labelled data leaves the server, for `leaving`: that is noted and nothing is refused.
    noted: Option<BTreeSet<Leaves>>,
    /// The records in the code with labelled data in a field without that label: the first such
    /// field, and what is in it.
    bare: HashMap<*const Expr, (&'a str, &'a Expr)>,
}

/// How far functions that are given to each other are followed, and how many calls of them. No
/// code that anyone writes gets there. Past that, nothing is known of them.
const DEEPEST: usize = 48;
const MOST_STEPS: usize = 200_000;

impl<'a> Walk<'a> {
    fn new(env: &'a dyn TypeEnv, known: &'a HashMap<String, Known>, cycle: Option<&'a str>, d: &'a TermDef, cx: Option<&'a LabelContext<'a>>) -> Walk<'a> {
        let (params, eff) = if let Type::Fn { params, eff, .. } = &d.sig { (&params[..], &eff[..]) } else { (&[][..], &[][..]) };
        let mut handles = false;
        walk_expr(&d.body, &mut |e| handles |= matches!(e.k, ExprKind::Handle { .. }));
        Walk {
            env,
            known,
            cycle,
            d,
            cx,
            quiet: eff.is_empty() && !handles && d.impl_.is_none(),
            generic: d.tparams.iter().flatten().any(|p| !p.eff),
            checked: false,
            says: (0..params.len()).map(|n| param_says(d, n).1).collect(),
            frames: vec![],
            params: vec![],
            handlers: vec![],
            after: Data::default(),
            after_at: None,
            late: None,
            opened: 0,
            depth: 0,
            steps: 0,
            noted: None,
            bare: HashMap::new(),
        }
    }

    /// Data with a label, and what it is.
    fn data(&self, level: Label, what: impl FnOnce() -> Source) -> Data {
        let mut d = Data::at(level);
        if self.noted.is_some() && level > Label::Public {
            d.names.insert(what(), level);
        }
        d
    }

    fn open(&mut self, params: &'a [Param]) -> u32 {
        let of = self.params.len() as u32;
        self.params.push(params);
        self.frames.push(Frame {
            of,
            limits: BTreeMap::new(),
            calls: BTreeMap::new(),
            early: Data::default(),
            early_at: None,
            past: Data::default(),
            past_at: None,
            does: false,
        });
        of
    }

    fn frame(&mut self) -> &mut Frame<'a> {
        self.frames.last_mut().expect("code is in a function")
    }

    /// What the result of the definition carries.
    fn definition(&mut self) -> TResult<Value<'a>> {
        let ExprKind::Lam { params, body } = &self.d.body.k else { return Ok(Value::default()) };
        let of = self.open(params);
        let mut locals = Vec::new();
        for (n, p) in params.iter().enumerate() {
            let s = Sym::Param { of, n: n as u32 };
            let (label, says) = param_says(self.d, n);
            // A label speaks for the data: callers need not know where that goes.
            let what = || Source::Param(self.cx.map_or("", |cx| &cx.def_name).into(), p.n.as_str().into());
            let mut data = self.data(label.max(gives(&says)).unwrap_or(Label::Public), what);
            if label.is_none() && (says.is_empty() || says.iter().any(|s| s.gives.is_none())) {
                data.join(&Data::of(s));
            }
            locals.push(Local { v: Value { data, funs: vec![Fun::Given(s)] }, t: Some(p.t.clone()) });
        }
        let mut r = self.of(body, &mut locals)?;
        let early = std::mem::take(&mut self.frame().early);
        r.data.join(&early);
        Ok(match &self.d.sig {
            Type::Fn { ret, .. } if matches!(**ret, Type::Unit | Type::Never) => Value::default(),
            // How many there are, or whether there is one, still says something about a secret.
            Type::Fn { ret, .. } if holds_nothing(ret) => Value { data: told(&r.data), funs: vec![] },
            _ => r,
        })
    }

    /// What those that call the definition need to know.
    fn known(&mut self, r: &Value) -> Known {
        let f = self.frames.pop().expect("the definition's");
        Known {
            gives: Data { level: Label::Public, ..r.data.clone() },
            limits: f.limits.into_iter().map(|(at, why)| (at, why.what.how())).collect(),
            calls: f.calls.into_iter().map(|(at, c)| (at, Calls { args: c.args, after: c.after, quiet: c.site.quiet })).collect(),
        }
    }

    /// Check a function against its signature.
    fn check(&mut self) -> TResult<()> {
        let r = self.definition()?;
        let (Some(cx), ExprKind::Lam { body, .. }) = (self.cx, &self.d.body.k) else { return Ok(()) };
        let (declared, says) = result_says(self.d);
        let allowed = declared.max(gives(&says));
        let early = self.frame().early_at.filter(|_| r.data.level > allowed.unwrap_or(Label::Public));
        let at = result_of(body);
        if r.data.level > allowed.unwrap_or(Label::Public) {
            let shown = match &self.d.sig {
                Type::Fn { ret, .. } => match &**ret {
                    Type::Fn { params, ret, eff } if !eff.is_empty() => {
                        format!(": fn({}) -> {} @{:?} / {{..}}", params.iter().map(cx.show).collect::<Vec<_>>().join(", "), (cx.show)(ret), r.data.level)
                    }
                    t => format!(": {} @{:?}", (cx.show)(t), r.data.level),
                },
                _ => String::new(),
            };
            let (early, what) = early.map_or((None, "this is"), |(at, what)| (Some(at), what));
            let mut help = vec![Help::msg(format!("label the result, as in {}", tick(&shown)))];
            if r.data.level == Label::Secret {
                help.push(Help::msg("if it only says something about a secret that anyone may know, such as whether a key is right, say so where that is decided: `asPublic(Crypto.equal(given, key), \"reason\")`"));
            }
            return Err(self.fail(
                "S0341",
                early.or_else(|| span_of(at)),
                format!(
                    "{} returns {} data, but its result is {}",
                    tick(&cx.def_name),
                    lower(r.data.level),
                    allowed.map_or("unlabelled".into(), |l| format!("labelled {}", written(l)))
                ),
                format!("{what} {}", lower(r.data.level)),
                vec!["an unlabelled result may carry only its parameters' labels, so callers can tell what they get from the signature".into()],
                help,
            ));
        }
        self.accepts(&r, &says, Place::Result, self.site_of(at, &[]))?;
        self.late.take().map_or(Ok(()), Err)
    }

    /// Check the methods of an impl. They are called through the trait, whose signatures carry no
    /// labels: whoever does that can't tell which impl it is. Only what `sees_all` counts as all
    /// that is in the value, so its impls may show that. Gives the most that one does.
    fn methods(&mut self) -> TResult<Label> {
        let mut most = Label::Public;
        let shows_all = self.d.impl_.as_ref().is_some_and(|i| sees_all(&i.trait_));
        let ExprKind::Lam { params, body } = &self.d.body.k else { return Ok(most) };
        self.open(params);
        let ExprKind::Record { fields, .. } = &body.k else { return Ok(most) };
        for (m, x) in fields {
            let ExprKind::Lam { params, body } = &x.k else { continue };
            let of = self.open(params);
            let of = |n: usize| Sym::Param { of, n: n as u32 };
            let mut locals: Vec<Local> = params
                .iter()
                .enumerate()
                .map(|(n, p)| Local { v: Value { data: Data::of(of(n)), funs: vec![Fun::Given(of(n))] }, t: Some(p.t.clone()) })
                .collect();
            let r = self.of(body, &mut locals)?;
            let f = self.frames.pop().expect("the method's");
            let level = r.data.level.max(f.early.level);
            most = most.max(level);
            let mut inside = Inside::new(self.env);
            params.iter().take(usize::from(shows_all)).for_each(|p| inside.all(&p.t));
            if level > highest(&inside.found) {
                return Err(self.fail(
                    "S0341",
                    span_of(body),
                    format!("the impl method {} returns {} data", tick(m), lower(level)),
                    "trait methods return only what their arguments carry".into(),
                    vec!["a derived `Show` masks labelled fields; a written one must leave them out, or wrap them with `asPublic(value, \"reason\")`".into()],
                    vec![],
                ));
            }
            // For every type that this impl is for, with the labels of its fields.
            // A method that is given none of their values, and performs nothing, makes all of them
            // out of its arguments, as `Decode.decode` does. Then whoever calls it is told where
            // they came from, and comparing them says no more than that. Not where an argument has
            // labels inside, which the caller isn't told of, nor where a function in an argument or
            // in what comes back may get such values from elsewhere.
            let plain = |t: &Type| kept::unkept(t, kept::Kept::Row, &|h| self.typedef(h)).is_none();
            let closed = |t: &Type| !is_open(t) && !names_labels(t, self.env) && plain(t);
            let given = f.does || !params.iter().all(|p| closed(&p.t)) || !self.method_gives(m).is_some_and(|t| plain(&t));
            let typed = |d: &Data| d.from.keys().any(|s| s.is_typed() && (given || *s != Sym::Typed { by: By::Comparing }));
            // Whoever looks into a value by a trait that sees all of it is told what its impl shows by
            // the traits that this one asks for.
            let whole = |d: &Data| d.from.contains_key(&Sym::Typed { by: By::Any });
            let returns = [&r.data, &f.early].into_iter().any(|d| if shows_all { whole(d) } else { typed(d) });
            let passes_on = f.limits.keys().any(|(s, _)| typed(&Data::of(*s))) || f.calls.values().any(|c| c.data().any(typed));
            if returns || passes_on {
                let (id, does) = if returns { ("S0341", "returns") } else { ("S0340", "passes on") };
                let taken = |s: &Sym| s.is_typed() && *s != Sym::Typed { by: By::Comparing };
                let all = [&r.data, &f.early].into_iter().chain(f.calls.values().flat_map(|c| c.data())).flat_map(|d| d.from.keys());
                let compares = !all.chain(f.limits.keys().map(|(s, _)| s)).any(taken);
                let (what, help) = if compares {
                    (
                        "something it finds out by comparing values",
                        "compare them in a function, such as `fn same<a: Eq>(x: a, y: a): Bool`: whoever calls that by its name is told what the answer is about",
                    )
                } else {
                    ("all that is in a value", "ask for a trait of the type parameter, such as `Show`, and use that for what is inside")
                };
                return Err(self.fail(
                    id,
                    span_of(body),
                    format!("the impl method {} {does} {what} of any type", tick(m)),
                    "the type may have labelled fields".into(),
                    vec!["trait methods return only what their arguments carry, and whoever calls one can't tell which impl it is".into()],
                    vec![Help::msg(help)],
                ));
            }
        }
        self.late.take().map_or(Ok(most), Err)
    }

    /// What the method `m` of the impl that is being checked gives back, for the type that it is for.
    fn method_gives(&self, m: &str) -> Option<Type> {
        let Type::Fn { ret, .. } = &self.d.sig else { return None };
        let Type::Named { h, args } = &**ret else { return None };
        let td = self.typedef(h)?;
        let Type::Fn { ret, .. } = field_type(&td, m)? else { return None };
        Some(subst_params(&unself(ret, h), args.as_deref().unwrap_or_default()))
    }

    fn of(&mut self, e: &'a Expr, locals: &mut Vec<Local<'a>>) -> TResult<Value<'a>> {
        Ok(match &e.k {
            ExprKind::Local { i } => locals.len().checked_sub(1 + *i as usize).map(|at| locals[at].v.clone()).unwrap_or_default(),
            ExprKind::Ref { .. } | ExprKind::CRef { .. } | ExprKind::BRef { .. } | ExprKind::Builtin { .. } | ExprKind::Method { .. } | ExprKind::Op { .. } => {
                self.name(e)?
            }
            ExprKind::FieldPath { .. } => {
                self.leaves_its_place(e)?;
                self.name(e)?
            }
            ExprKind::Ctor { as_fn: true, .. } => Value { data: Data::default(), funs: vec![Fun::Named(e)] },
            ExprKind::Lit { .. }
            | ExprKind::Dict { .. }
            | ExprKind::Derive { .. }
            | ExprKind::Origin { .. }
            | ExprKind::Asset { .. }
            | ExprKind::Signal { .. }
            | ExprKind::Table { .. }
            | ExprKind::Hole { .. } => Value::default(),
            ExprKind::Lam { params, body } => self.lambda(params, body, locals)?,
            ExprKind::Let { value, t, body, .. } => {
                let v = self.of(value, locals)?;
                let t = t.clone().or_else(|| self.easy_type(value, locals));
                self.inside(body, locals, vec![Local { v, t }])?
            }
            ExprKind::If { c, t, e } => {
                let by = told(&self.of(c, locals)?.data);
                self.decided(by, span_of(c), |w| [t, e].into_iter().map(|x| w.of(x, locals)).collect())?
            }
            ExprKind::Match { scrut, cases, .. } => {
                // What a pattern binds carries the label of what it is matched with.
                let s = self.of(scrut, locals)?;
                let t = self.easy_type(scrut, locals);
                let by = if cases.len() > 1 { told(&s.data) } else { Data::default() };
                self.decided(by, span_of(scrut), |w| {
                    let case = |c: &'a Case| {
                        let mut bound = Vec::new();
                        w.bound(&c.pat, &s, t.as_ref(), &mut bound);
                        w.inside(&c.body, locals, bound)
                    };
                    cases.iter().map(case).collect()
                })?
            }
            ExprKind::Record { type_, fields, .. } => {
                let td = self.env.type_def(type_);
                let mut all = Value::default();
                for (f, x) in fields {
                    let mut v = self.of(x, locals)?;
                    let (label, says) = td.as_ref().map_or((Label::Public, vec![]), |td| field_says(td, f));
                    self.accepts(&v, &says, Place::Field { type_, name: f }, self.site_of(x, locals))?;
                    v.data = v.data.covered(label);
                    if v.data.level > Label::Public {
                        self.bare.entry(e).or_insert((f, x));
                    }
                    v.funs = v.funs.into_iter().map(|g| Fun::In(f, Rc::new(g))).collect();
                    all.join(&v);
                }
                all
            }
            ExprKind::Field { e: x, name } => {
                let mut v = self.of(x, locals)?;
                // Of a record that was made here, only the functions of this field.
                v.funs = v.funs.into_iter().filter_map(|g| g.in_field(name)).collect();
                if let Some(Type::Named { h, .. }) = self.type_of(x, locals)
                    && builtin_typedef(&h).is_none()
                    && let Some(td) = self.env.type_def(&h)
                {
                    let (label, says) = field_says(&td, name);
                    v.data.join(&self.data(label, || Source::Field(h.as_str().into(), name.as_str().into())));
                    if !says.is_empty() {
                        v.funs = says.into_iter().map(|s| Fun::Other(Some(s))).collect();
                    }
                    if field_type(&td, name).is_some_and(is_table) {
                        v.funs = v.funs.into_iter().map(Fun::table).collect();
                    }
                }
                v
            }
            ExprKind::Ctor { args, .. } => self.each(args, locals)?,
            ExprKind::List { items } => self.each(items, locals)?,
            ExprKind::Try { e: x } => {
                let v = self.of(x, locals)?;
                // Even if it returns nothing, that it does says something, also of what led here.
                let mut by = told(&v.data);
                by.join(&self.after);
                let what = match self.fails_with_data(x, locals) {
                    true if v.data.level > Label::Public => "`?` returns what this fails with, which is",
                    _ => "`?` returns early here, which says something that is",
                };
                let mut returns = by.clone();
                if self.fails_with_data(x, locals) {
                    returns.join(&v.data);
                }
                let f = self.frame();
                f.early.join(&returns);
                if returns.level > Label::Public {
                    f.early_at = f.early_at.or_else(|| Some((span_of(e)?, what)));
                }
                f.past.join(&by);
                if by.level > Label::Public || !by.from.is_empty() {
                    f.past_at = f.past_at.or_else(|| span_of(e));
                }
                if by.level > Label::Public {
                    self.after_at = span_of(e);
                }
                self.after.join(&by);
                v
            }
            ExprKind::Resume { v, s } => self.resume(v, s.as_deref(), locals)?,
            ExprKind::Handle { .. } => self.handle(e, locals)?,
            ExprKind::Call { f, args, .. } if args.len() == 2 && matches!(&f.k, ExprKind::Builtin { name, .. } if name == "&&" || name == "||") => {
                // The left side decides whether the right one runs.
                let left = self.of(&args[0], locals)?;
                let mut both = self.decided(told(&left.data), span_of(&args[0]), |w| Ok(vec![w.of(&args[1], locals)?]))?;
                both.join(&left);
                both
            }
            ExprKind::Call { f, args: xs, using, .. } => {
                let mut args = Vec::with_capacity(xs.len());
                let (mut quiet_args, mut closed_args) = (0, 0);
                for (n, x) in xs.iter().enumerate() {
                    args.push(match &x.k {
                        ExprKind::FieldPath { .. } if n == 0 && uses_field(f) => self.name(x)?,
                        _ => self.of(x, locals)?,
                    });
                    if n < 64 && !args[n].funs.is_empty() && self.type_of(x, locals).is_some_and(|t| self.performs_nothing(t)) {
                        quiet_args |= 1 << n;
                    }
                    if n < 64 && self.cx.is_none() && self.closed(x, locals) {
                        closed_args |= 1 << n;
                    }
                }
                let quiet = match self.type_of(f, locals) {
                    Some(Type::Fn { eff, .. }) => eff.is_empty(),
                    _ => self.quiet,
                };
                let site = Site { f, args: Some(xs), quiet, quiet_args, closed_args, using: using.is_some(), turned: self.is_turned(f, xs, locals) };
                match &f.k {
                    ExprKind::Ref { .. }
                    | ExprKind::CRef { .. }
                    | ExprKind::BRef { .. }
                    | ExprKind::Builtin { .. }
                    | ExprKind::Method { .. }
                    | ExprKind::Op { .. } => self.named(f, &args, site)?,
                    _ => {
                        let f = self.of(f, locals)?;
                        self.apply(&f, &args, site)?
                    }
                }
            }
        })
    }

    /// The branches of a decision that says `by`: what they give back says that too, and so does
    /// all that they do.
    fn decided(&mut self, by: Data, at: Option<Span>, branches: impl FnOnce(&mut Self) -> TResult<Vec<Value<'a>>>) -> TResult<Value<'a>> {
        let (before, before_at) = (self.after.clone(), self.after_at);
        self.after.join(&by);
        if by.level > Label::Public {
            self.after_at = at;
        }
        let all = branches(self);
        // A `?` in one of them counts for what comes next.
        self.after = before;
        self.after_at = before_at;
        let past = self.frame().past.clone();
        self.after.join(&past);
        let mut joined = Value::default();
        for v in all? {
            joined.join(&v.chosen(&by));
        }
        Ok(joined)
    }

    /// Something is done here that others can see, or `resume` lets code go on that does. That may
    /// not depend on a secret.
    fn performs(&mut self, does: Option<&'a Expr>, by: &Data) {
        self.frame().does = true;
        let mut by = by.clone();
        by.join(&self.after);
        let at = does.and_then(span_of);
        self.unseen(&by, Why { what: What::Decides { does, by: self.after_at, waits: false }, at, arg: None });
    }

    /// Go on with what follows from a decision that says `by`.
    fn under<T>(&mut self, by: &Data, go: impl FnOnce(&mut Self) -> TResult<T>) -> TResult<T> {
        let before = self.after.clone();
        self.after.join(by);
        let r = go(self);
        self.after = before;
        r
    }

    fn each(&mut self, parts: impl IntoIterator<Item = &'a Expr>, locals: &mut Vec<Local<'a>>) -> TResult<Value<'a>> {
        let mut all = Value::default();
        for x in parts {
            all.join(&self.of(x, locals)?);
        }
        Ok(all)
    }

    /// The body of something that binds more variables.
    fn inside(&mut self, body: &'a Expr, locals: &mut Vec<Local<'a>>, bound: Vec<Local<'a>>) -> TResult<Value<'a>> {
        let n = locals.len();
        locals.extend(bound);
        let r = self.of(body, locals);
        locals.truncate(n);
        r
    }

    /// A function that is written here. It is gone through once, with its parameters open. What
    /// that says of them is put in wherever it is called, and the rest counts right away: anyone
    /// may call it.
    fn lambda(&mut self, params: &'a [Param], body: &'a Expr, locals: &mut Vec<Local<'a>>) -> TResult<Value<'a>> {
        let (before, before_at) = (self.after.clone(), self.after_at);
        let of = self.open(params);
        let bound = params.iter().enumerate().map(|(n, p)| {
            let s = Sym::Param { of, n: n as u32 };
            Local { v: Value { data: Data::of(s), funs: vec![Fun::Given(s)] }, t: (!p.inferred).then(|| p.t.clone()) }
        });
        let had = locals.len();
        locals.extend(bound);
        let errs = self.cx.is_some() || self.shows_err(body, locals);
        let mut r = self.of(body, locals)?;
        locals.truncate(had);
        let f = self.frames.pop().expect("the lambda's");
        (self.after, self.after_at) = (before, before_at);
        r.data.join(&f.early);
        let own = |s: Sym| matches!(s, Sym::Param { of: f, .. } | Sym::Which { of: f, .. } if f == of);
        let rest = |d: &Data| d.without(own);
        let gives = r.data.clone();
        let mut l = Lambda { of, params: params.len(), gives, funs: !r.funs.is_empty(), errs, limits: vec![], calls: vec![], does: f.does };
        for ((s, max), why) in f.limits {
            if own(s) {
                l.limits.push((s, max, why));
            } else {
                self.limit(s, max, why);
            }
        }
        for c in f.calls.into_values() {
            let mine = c.clone().map(|d| d.only(own));
            if own(c.on) {
                l.calls.push(mine);
                continue;
            }
            let quiet = c.site.quiet;
            self.call(c.map(rest));
            // What that function performs, this one does.
            if !quiet || mine.data().any(|d| !d.from.is_empty()) {
                l.calls.push(mine);
            }
        }
        Ok(Value { data: rest(&r.data), funs: vec![Fun::Written(Rc::new(l))] })
    }

    /// The name of a function, where it is not called.
    fn name(&mut self, e: &'a Expr) -> TResult<Value<'a>> {
        let data = match &e.k {
            ExprKind::Builtin { name, .. } => {
                let mut data = self.compared(e, name, Site::of(e));
                if let Some((i, _)) = serialize_arg(name) {
                    data.join(&self.content(e, Inner::Arg(i), Site::of(e)));
                }
                data
            }
            ExprKind::Method { trait_, .. } => self.seen_by(trait_, e, Site::of(e)),
            ExprKind::FieldPath { .. } => self.path_data(e).0,
            ExprKind::Op { eff, op } => self.op_result(eff, op).data,
            _ => {
                let Some(def) = self.def_of(e) else {
                    let table = self.env.table_name(e).is_some();
                    return Ok(if table { Value { data: Data::default(), funs: vec![Fun::Table] } } else { Value::other(Data::default()) });
                };
                // Nobody gives it anything here. But whoever does gives it something of its type.
                let known = self.known_of(e);
                let typed = self.typed(e, &known, Site::of(e));
                let mut data = self.result(e, &def, Site::of(e)).data;
                data.join(&known.gives.put(&|s| Some(typed(s))));
                for (&(what, allowed), &how) in known.limits.iter().filter(|((s, _), _)| s.is_typed()) {
                    let why = Why { what: What::Passed { f: e, what, how, allowed }, at: span_of(e), arg: None };
                    self.hold(&typed(what), allowed, why)?;
                }
                data
            }
        };
        Ok(Value { data, funs: vec![Fun::Named(e)] })
    }

    /// The result of the definition that `e` names, as its signature says it. No signature says
    /// what the methods of an impl show, which code can call itself: `Encode.User().encode(u)`.
    fn result(&self, e: &Expr, def: &TermDef, site: Site<'a>) -> Value<'a> {
        let (label, says) = result_says(def);
        let of = || Source::Of(name_of(e, self.cycle, self.env).unwrap_or_default().into());
        let mut r = Value::said(self.data(label.max(gives(&says)).unwrap_or(Label::Public), of), says);
        if let Some(i) = def.impl_.as_ref().filter(|i| sees_all(&i.trait_))
            && let Some(Type::Named { h, .. }) = impl_head(def)
        {
            // Without types only what depends on the caller counts.
            if self.cx.is_some() {
                let shows = gives_out(e, def, &i.trait_, h, self.env).unwrap_or(Label::Secret);
                r.data.join(&self.data(shows, || Source::Impl(h.as_str().into())));
            }
            let by = if is_comparing(&i.trait_) { By::Comparing } else { By::Asking };
            let inside = self.content(e, Inner::Params { by }, site);
            r.data.join(&if by == By::Comparing { told(&inside) } else { inside });
        }
        r
    }

    /// What the method of a trait that sees all of a value gives of what is inside.
    fn seen_by(&self, trait_: &str, e: &Expr, site: Site<'a>) -> Data {
        if !sees_all(trait_) {
            return Data::default();
        }
        let inside = self.content(e, Inner::Arg(0), site);
        if is_comparing(trait_) { told(&inside) } else { inside }
    }

    /// What the built-in function `name` says of what is inside the values that it compares.
    fn compared(&self, e: &Expr, name: &str, site: Site<'a>) -> Data {
        let mut all = Data::default();
        for (n, trait_) in compared_by(name) {
            all.join(&told(&self.content_by(e, Inner::Arg(n), trait_, site)));
        }
        all
    }

    fn resume(&mut self, v: &'a Expr, s: Option<&'a Expr>, locals: &mut Vec<Local<'a>>) -> TResult<Value<'a>> {
        let given = self.of(v, locals)?;
        let Some(h) = self.handlers.last() else { return Ok(Value::default()) };
        let (allowed, says, resumed, secret, went_on) = (h.gives, h.says.clone(), h.resumed, h.secret, h.went_on);
        let why = Why { what: What::Resumed { allowed }, at: span_of(v), arg: Some(v) };
        self.keep(&given.data.without(|s| s == secret), allowed, why)?;
        self.performs(None, &Data::default());
        self.accepts(&given, &says, Place::Result, self.site_of(v, locals))?;
        if let Some(s) = s {
            let s = self.of(s, locals)?;
            if let Some(h) = self.handlers.last_mut() {
                h.state.join(&s.data);
            }
        }
        // The rest of the handled code has run by now, and maybe more clauses. If a `?` in any of them
        // had ended the function, this one would not go on.
        let went_on = Data::of(went_on);
        self.after.join(&went_on);
        self.frame().past.join(&went_on);
        // What the rest of the handled code ended with.
        Ok(Value::other(Data::of(resumed)))
    }

    fn handle(&mut self, e: &'a Expr, locals: &mut Vec<Local<'a>>) -> TResult<Value<'a>> {
        let ExprKind::Handle { eff, state, body, ops, ret, .. } = &e.k else { return Ok(Value::default()) };
        let of = self.frame().of;
        let [kept, resumed, secret, went_on] = [0, 1, 2, 3].map(|n| Sym::Open { of, n: self.opened + n });
        self.opened += 4;
        let first = match state {
            Some(s) => self.of(&s.init, locals)?.data,
            None => Data::default(),
        };
        let bound = |v: Value<'a>| Local { v, t: None };
        let before = || state.iter().map(|_| bound(Value::other(Data::of(kept)))).collect::<Vec<_>>();
        let done = self.of(body, locals)?;
        let mut all = match ret {
            Some(r) => self.inside(&r.body, locals, before().into_iter().chain([bound(done)]).collect())?.data,
            None => done.data,
        };
        self.handlers.push(Handler { gives: Label::Public, says: vec![], state: first, resumed, secret, went_on });
        for HandleClause { op, names, body } in ops {
            let given = (0..names.len()).map(|n| bound(self.op_param(eff, op, n, secret)));
            let given: Vec<_> = before().into_iter().chain(given).collect();
            let (gives, says) = self.op_part(eff, op, None);
            if let Some(h) = self.handlers.last_mut() {
                (h.gives, h.says) = (gives, says);
            }
            all.join(&self.inside(body, locals, given)?.data);
        }
        let state = self.handlers.pop().map(|h| h.state).unwrap_or_default();
        let to = self.data(Label::Secret, || Source::Effect(eff.as_str().into()));
        let past = self.frame().past.clone();
        self.close([(kept, state), (resumed, all), (secret, to), (went_on, past)])
    }

    /// The end of the `handle` that these belong to: they are what its clauses make of them. The
    /// second one is what the `handle` gives back.
    fn close(&mut self, open: [(Sym, Data); 4]) -> TResult<Value<'a>> {
        let mut now = open.clone().map(|(s, _)| (s, Data::default()));
        let known = |now: &[(Sym, Data)], s: Sym| now.iter().find(|(of, _)| *of == s).map(|(_, d)| d.clone());
        loop {
            let next = open.clone().map(|(_, d)| d.put(&|s| known(&now, s)));
            let news = now.iter_mut().zip(&next).fold(false, |news, ((_, d), n)| d.join(n) | news);
            if !news {
                break;
            }
        }
        let at_end = |s: Sym| known(&now, s);
        let f = self.frame();
        let (limits, calls, past_at) = (std::mem::take(&mut f.limits), std::mem::take(&mut f.calls), f.past_at);
        // A `?` in a clause may be about these, and then says that to what comes after the `handle`.
        f.early = f.early.put(&at_end);
        f.past = f.past.put(&at_end);
        self.after = self.after.put(&at_end);
        if self.after.level > Label::Public {
            self.after_at = self.after_at.or(past_at);
        }
        let [.., (went_on, _)] = &open;
        for ((s, max), mut why) in limits {
            if let What::Decides { by, waits, .. } = &mut why.what
                && s == *went_on
            {
                (*by, *waits) = (past_at.or(*by), true);
            }
            self.hold(&Data::of(s).put(&at_end), max, why)?;
        }
        for c in calls.into_values() {
            self.call(c.map(|d| d.put(&at_end)));
        }
        let [_, (_, all), ..] = now;
        Ok(Value::other(all))
    }

    // ---- calls ----

    /// What a function gives back that is called with `args`.
    fn apply(&mut self, f: &Value<'a>, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        self.steps += 1;
        if self.depth >= DEEPEST || self.steps > MOST_STEPS {
            return self.other(None, &f.data, args, site);
        }
        self.depth += 1;
        let mut all = Value::default();
        for g in &f.funs {
            all.join(&self.apply_one(g, &f.data, args, site)?);
        }
        self.depth -= 1;
        Ok(all)
    }

    fn apply_one(&mut self, f: &Fun<'a>, carries: &Data, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        match f {
            // Of a value that holds several functions, only one that takes this many can be meant.
            Fun::Written(l) if l.params != args.len() => Ok(Value::default()),
            Fun::Written(l) => {
                if l.does {
                    self.performs(Some(site.f), &Data::default());
                }
                self.enter(&l.clone(), args, site)
            }
            Fun::Named(e) => self.named(e, args, site),
            Fun::Made(e) => match builtin_sig(e) {
                Some((name, _, Type::Fn { params, ret, eff })) => {
                    if does_more(eff) {
                        self.performs(Some(site.f), &Data::default());
                    }
                    self.through(e, name, params, ret, carries, args, site)
                }
                _ => Ok(Value::default()),
            },
            Fun::Given(s) => self.given(*s, args, site),
            Fun::In(_, f) => self.apply_one(f, carries, args, site),
            Fun::Table => Ok(Value::default()),
            Fun::Chosen(by, f) => {
                let mut r = self.under(by, |w| w.apply_one(f, carries, args, site))?;
                r.data.join(by);
                Ok(r)
            }
            Fun::Other(says) => self.other(says.as_deref().filter(|s| s.takes.len() == args.len()), carries, args, site),
        }
    }

    /// A call of a function that is written in the definition.
    fn enter(&mut self, l: &Lambda<'a>, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        let own: Vec<Data> = args.iter().map(|a| a.data.clone()).collect();
        // For a function that it is given, what that gives back when it is called with these.
        let mut given = own.clone();
        let which: Vec<Data> = args.iter().map(|a| self.which(a)).collect();
        let put = |given: &[Data], d: &Data| {
            d.put(&|s| match s {
                Sym::Param { of, n } if of == l.of => given.get(n as usize).cloned(),
                Sym::Which { of, n } if of == l.of => which.get(n as usize).cloned(),
                _ => None,
            })
        };
        loop {
            let mut news = false;
            for c in &l.calls {
                let with: Vec<Value> = c.args.iter().map(|d| Value::other(put(&given, d))).collect();
                let after = put(&given, &c.after);
                match c.on {
                    Sym::Param { of, n } if of == l.of => {
                        let r = self.under(&after, |w| w.apply(&args[n as usize], &with, site.arg(n as usize, c.site.quiet)))?;
                        news |= given[n as usize].join(&r.data);
                    }
                    on => _ = self.under(&after, |w| w.given(on, &with, c.site))?,
                }
            }
            if !news {
                break;
            }
        }
        for (s, max, why) in &l.limits {
            let of = if why.what.how() == How::Compared { &own } else { &given };
            self.hold(&put(of, &Data::of(*s)), *max, *why)?;
        }
        Ok(Value { data: put(&given, &l.gives), funs: if l.funs { vec![Fun::Other(None)] } else { vec![] } })
    }

    /// A call of a function that came in with the parameter `on`, of the definition or of a
    /// function written in it. What it is given that comes from that function's other parameters is
    /// put in where it is called. The rest goes by its type.
    fn given(&mut self, on: Sym, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        let says = match on {
            Sym::Param { of: 0, n } => self.says.get(n as usize).and_then(|s| s.iter().find(|s| s.takes.len() == args.len())).cloned(),
            _ => None,
        };
        let outside: BTreeSet<u32> = self.frames.iter().map(|f| f.of).take_while(|of| *of != on.of()).collect();
        let is_outside = |s: Sym| outside.contains(&s.of());
        let mut gives = says.as_ref().and_then(|s| s.gives).map_or_else(|| Data::of(on), Data::at);
        let mut takes = Vec::new();
        for (n, a) in args.iter().enumerate() {
            let allowed = says.as_ref().and_then(|s| s.takes[n]);
            let f = if site.args.is_some() && matches!(site.f.k, ExprKind::Field { .. }) { Untold::Value(site.f) } else { Untold::Param(on) };
            let why = self.why(What::Untold { f, n, allowed }, site, n);
            if let Some(l) = allowed {
                self.keep(&a.data, l, why)?;
                takes.push(Data::at(l));
                continue;
            }
            let from_outside = a.data.without(|s| !is_outside(s));
            if site.quiet {
                gives.join(&from_outside);
            } else {
                self.keep(&from_outside, Label::Public, why)?;
            }
            takes.push(a.data.only(|s| s.is_typed() || !is_outside(s)));
        }
        if !site.quiet && !self.is_told(on) {
            self.performs(Some(site.f), &Data::default());
        }
        self.call(Called { on, args: takes, after: self.after.clone(), site });
        Ok(Value::other(gives))
    }

    /// Whether what the function `on` performs is for the definition's callers to say: it is one
    /// of its parameters, whose type has nothing but effect parameters.
    fn is_told(&self, on: Sym) -> bool {
        let Sym::Param { of: 0, n } = on else { return false };
        self.d.impl_.is_none()
            && matches!(self.params.first().and_then(|ps| ps.get(n as usize)).map(|p| &p.t), Some(Type::Fn { eff, .. }) if eff.iter().all(|e| is_eff_param(e)))
    }

    /// A call of a function that is known by its type only.
    fn other(&mut self, says: Option<&Says>, carries: &Data, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        let mut gives = says.and_then(|s| s.gives).map_or_else(|| carries.clone(), Data::at);
        if !site.quiet {
            // What the value carries may be what chose this function.
            let by = if says.is_some_and(|s| s.gives.is_some()) { Data::default() } else { told(carries) };
            self.performs(Some(site.f), &by);
        }
        for (n, a) in args.iter().enumerate() {
            let allowed = says.and_then(|s| s.takes[n]);
            if allowed.is_some() || !site.quiet {
                let why = self.why(What::Untold { f: Untold::Value(site.f), n, allowed }, site, n);
                self.keep(&a.data, allowed.unwrap_or(Label::Public), why)?;
            }
            if says.is_none_or(|s| s.gives.is_none()) {
                gives.join(&a.data);
            }
        }
        Ok(Value::other(gives))
    }

    /// Where something else may call the functions in the value `x`.
    fn site_of(&self, x: &'a Expr, locals: &[Local]) -> Site<'a> {
        Site { quiet: self.type_of(x, locals).is_some_and(|t| self.performs_nothing(t)), ..Site::of(x) }
    }

    /// Whether a function may go where a type says what it is given and gives back: it is called
    /// with the most sensitive data that it may get there.
    fn accepts(&mut self, f: &Value<'a>, says: &[Rc<Says>], place: Place<'a>, site: Site<'a>) -> TResult<()> {
        for s in says {
            let args: Vec<Value> = s.takes.iter().map(|l| Value::other(Data::at(l.unwrap_or(Label::Public)))).collect();
            let r = self.apply(f, &args, Site { quiet: site.quiet || s.quiet, ..site })?;
            if let Some(allowed) = s.gives {
                self.keep(&r.data, allowed, Why { what: What::Gives { place, allowed }, at: span_of(site.f), arg: None })?;
            }
        }
        Ok(())
    }

    /// Refuse a path to a function whose type has a label, except where a built-in function uses
    /// the field. Its own type, `Field<r, a>`, has no labels. So whoever gets it, also from a
    /// variable, couldn't tell what a function has to take that goes into the field.
    fn leaves_its_place(&self, e: &Expr) -> TResult<()> {
        // As a function, it only reads.
        let reads = matches!(self.cx.and_then(|cx| (cx.type_of)(e)), Some(Type::Fn { .. }));
        if reads || self.path_data(e).1.is_empty() {
            return Ok(());
        }
        let path = path_text(e);
        Err(self.fail(
            "S0345",
            span_of(e),
            format!("{} leads to a function whose type has a label, which the path doesn't say", tick(&path)),
            "it is passed on here".into(),
            vec!["whoever gets the path could put a function in that field that logs what it is given".into()],
            vec![Help::msg(format!("write the path where the field is used, as in `Field.get({path}, x)` or `Field.set({path}, x, f)`"))],
        ))
    }

    /// What goes into the field that `path` leads to has to take what the field's type says, as in
    /// a record that is written.
    fn put_in(&mut self, path: Option<&'a Expr>, v: &Value<'a>, site: Site<'a>) -> TResult<()> {
        let Some(path) = path else { return Ok(()) };
        let says = self.path_data(path).1;
        self.accepts(v, &says, Place::Path(path), site)
    }

    /// A call of a function by its name.
    fn named(&mut self, e: &'a Expr, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        match &e.k {
            ExprKind::Builtin { .. } => match builtin_sig(e) {
                Some((name, params, ret)) => {
                    if matches!(builtin(name).map(|b| &b.sig), Some(Type::Fn { eff, .. }) if does_more(eff)) {
                        self.performs(Some(site.f), &Data::default());
                    }
                    self.through(e, name, params, ret, &Data::default(), args, site)
                }
                None => self.other(None, &Data::default(), args, site),
            },
            ExprKind::Op { eff, op } => {
                self.performs(Some(site.f), &Data::default());
                for (n, a) in args.iter().enumerate() {
                    let (label, says) = self.op_part(eff, op, Some(n));
                    let allowed = (label > Label::Public).then_some(label);
                    self.keep(&a.data, label, self.why(What::Untold { f: Untold::Op(eff, op), n, allowed }, site, n))?;
                    self.accepts(a, &says, Place::Op { eff, op }, site.arg(n, false))?;
                }
                Ok(self.op_result(eff, op))
            }
            ExprKind::Method { trait_, m, .. } => {
                let sig = self.typedef(trait_).and_then(|td| field_type(&td, m).cloned());
                let quiet = matches!(&sig, Some(Type::Fn { eff, .. }) if eff.is_empty());
                if !quiet {
                    self.performs(Some(site.f), &Data::default());
                }
                let mut all = Data::default();
                for (n, a) in args.iter().enumerate() {
                    if !quiet {
                        self.keep(&a.data, Label::Public, self.why(What::Untold { f: Untold::Method(trait_, m), n, allowed: None }, site, n))?;
                    }
                    all.join(&a.data);
                }
                if is_comparing(trait_) {
                    all = told(&all);
                }
                all.join(&self.seen_by(trait_, e, site));
                Ok(Value::other(all))
            }
            ExprKind::FieldPath { .. } => {
                let (data, says) = self.path_data(e);
                let mut all = Value::said(data, says);
                for a in args {
                    all.data.join(&a.data);
                }
                Ok(all)
            }
            ExprKind::Ctor { .. } => {
                let mut all = Value::default();
                for a in args {
                    all.join(a);
                }
                Ok(all)
            }
            _ => match self.def_of(e) {
                Some(def) => self.call_definition(e, &def, args, site),
                None => self.other(None, &Data::default(), args, site),
            },
        }
    }

    /// A call of a definition: what is known of it, with these arguments put in.
    fn call_definition(&mut self, e: &'a Expr, def: &TermDef, args: &[Value<'a>], site: Site<'a>) -> TResult<Value<'a>> {
        let known = self.known_of(e);
        if !matches!(&def.sig, Type::Fn { params, .. } if params.len() == args.len()) {
            return Ok(Value::default());
        }
        let eff = match self.cx.and_then(|cx| (cx.type_of)(e)) {
            Some(Type::Fn { eff, .. }) => eff,
            _ => vec![],
        };
        if does_more(&eff) || matches!(&def.sig, Type::Fn { eff, .. } if does_more(eff)) || (self.cx.is_none() && does_with_inner(&def.sig)) {
            self.performs(Some(site.f), &Data::default());
        }
        for (n, a) in args.iter().enumerate() {
            let (label, says) = param_says(def, n);
            if let Some(allowed) = label {
                self.keep(&a.data, allowed, self.why(What::Labelled { f: e, n, allowed }, site, n))?;
            }
            self.accepts(a, &says, Place::Param { f: e, n }, site.arg(n, false))?;
        }
        let own: Vec<Data> = args.iter().map(|a| a.data.clone()).collect();
        // For a function that it is given, what that gives back when it is called with what it gets.
        let mut given = own.clone();
        let typed = self.typed(e, &known, site);
        let which: Vec<Data> = args.iter().map(|a| self.which(a)).collect();
        let put = |given: &[Data], d: &Data| {
            d.put(&|s| match s {
                Sym::Param { n, .. } => given.get(n as usize).cloned(),
                Sym::Which { n, .. } => which.get(n as usize).cloned(),
                s => Some(typed(s)),
            })
        };
        loop {
            let mut news = false;
            for (&(on, _), Calls { args: with, after, quiet }) in &known.calls {
                let Sym::Param { n, .. } = on else { continue };
                let n = n as usize;
                let with: Vec<Value> = with.iter().map(|d| Value::other(put(&given, d))).collect();
                let r = self.under(&put(&given, after), |w| w.apply(&args[n], &with, site.arg(n, *quiet)))?;
                news |= given[n].join(&r.data);
            }
            if !news {
                break;
            }
        }
        for (&(what, allowed), &how) in &known.limits {
            let n = if let Sym::Param { n, .. } | Sym::Which { n, .. } = what { n as usize } else { usize::MAX };
            if let (How::Ends(ended), Some(a)) = (how, args.get(n)) {
                self.ends(e, (n, ended), a, &put(&given, &Data::of(what)), site);
                continue;
            }
            let of = if how == How::Compared { &own } else { &given };
            self.hold(&put(of, &Data::of(what)), allowed, self.why(What::Passed { f: e, what, how, allowed }, site, n))?;
        }
        let mut r = self.result(e, def, site);
        r.data.join(&put(&given, &known.gives));
        Ok(r)
    }

    /// A call of a built-in function, or of one that it made, by its type. That says where the
    /// data goes: a value of a type parameter only comes out where the type names that parameter,
    /// and anything can come out as text or a number.
    #[allow(clippy::too_many_arguments)]
    fn through(
        &mut self,
        e: &'a Expr,
        name: &'a str,
        params: &'static [Type],
        ret: &'static Type,
        carries: &Data,
        args: &[Value<'a>],
        site: Site<'a>,
    ) -> TResult<Value<'a>> {
        if params.len() != args.len() {
            return Ok(Value::default());
        }
        let before = order_before(name);
        let mixed: Vec<Value>;
        let args = match before {
            // Code that was saved earlier and doesn't show its order: each argument that has another
            // place now counts as all of them. The check itself knows the order.
            Some(order) if site.turned.is_none() && self.cx.is_none() => {
                let moved = |n: &usize| order[*n] != *n;
                let mut all = Value::default();
                (0..args.len()).filter(moved).for_each(|n| _ = all.join(&args[n]));
                mixed = (0..args.len()).map(|n| if moved(&n) { all.clone() } else { args[n].clone() }).collect();
                &mixed
            }
            _ => args,
        };
        let before = before.filter(|_| site.turned == Some(true));
        if let Some(sinks) = sinks_of(name) {
            for &n in sinks {
                self.keep(&args[n].data, Label::Public, self.why(What::Shown(name), site, n))?;
            }
        }
        let (how, leave) = leaves_by(name);
        let to = match site.args.and_then(|a| a.first()).map(|a| &a.k) {
            Some(ExprKind::Origin { h }) => Some(&**h),
            _ => None,
        };
        for &n in leave {
            self.keep(&args[n].data, Label::Personal, self.why(What::Leaves { name, how, to }, site, n))?;
        }
        for &(n, kept) in kept_by(name) {
            self.stored(&args[n].data, kept, self.why(What::Kept(name, kept), site, n))?;
        }
        if let Some(n) = queues(name) {
            let kept = Kept::Job;
            let why = self.why(What::Kept(name, kept), site, n + 1);
            self.kept_with(&args[n + 1].data, kept.allows().max(self.takes(&args[n])), why)?;
        }
        for &n in seen_args(name).iter().filter(|n| !may_be_secret(name, **n)) {
            let allowed = Label::Personal;
            self.keep(&args[n].data, allowed, self.why(What::Untold { f: Untold::Env(name), n, allowed: Some(allowed) }, site, n))?;
        }
        for &(n, what) in decided_by(name) {
            // Of a table that is only read, what is known to have chosen it counts here. The rows
            // are as secret as all that it carries.
            let mut by = if what == READS { self.which(&args[n]) } else { args[n].data.clone() };
            if name == "Table.swap" && n == 2 {
                by.join(&self.compared(e, name, site));
            }
            self.unseen(&by, self.why(What::Chooses { name, what }, site, n));
        }
        if name == "Field.cell" {
            // A query compares the field with this. Which rows it finds would say what is in the
            // field, so for a secret one the runtime refuses it.
            let mut field = args[0].data.clone();
            field.join(&self.content(e, Inner::Arg(1), site));
            self.keep(&field, Label::Personal, self.why(What::Compared, site, 0))?;
        }
        if let Some(n) = answers_by(name)
            && self.noted.is_none()
        {
            self.answers(e, n, &args[n].data, site)?;
        }
        if self.noted.is_some() && makes_public(name) {
            let why = site.args.and_then(|a| a.get(1)).and_then(|x| if let ExprKind::Lit { v, .. } = &x.k { v.as_str() } else { None });
            let data = if name == "asPublic" { args[0].data.clone() } else { Data::at(Label::Secret) };
            self.note(&data, &[To::Anyone(why.map(String::from))]);
        }
        if name == "asPublic" {
            let public = |f: &Fun<'a>| if let Fun::Chosen(_, f) = f { (**f).clone() } else { f.clone() };
            return Ok(Value { data: Data::default(), funs: args[0].funs.iter().map(public).collect() });
        }
        if name == "Route.with" {
            // What a guard lets through goes to handlers, which are in the router by now.
            self.keep(&args[0].data, Label::Public, self.why(What::Untold { f: Untold::Guarded, n: 0, allowed: None }, site, 0))?;
        }
        let field = site.args.and_then(|a| a.first());
        if name == "Field.set" {
            self.put_in(field, &args[2], site.arg(2, false))?;
        }
        let routes = makes_routes(ret);
        let mut shapes = Vec::new();
        let mut flow = Flow::default();
        flow.all.join(carries);
        // What decides how often it calls the functions that it is given, such as how long a list
        // is. It can't look at a value of a type parameter.
        let mut decides = Data::default();
        // What those functions answer that it can look at, such as whether an item stays in a list.
        let mut answers = Data::default();
        for (n, a) in args.iter().enumerate() {
            let t = &params[before.map_or(n, |order| order[n])];
            let had = shapes.len();
            shapes_in(t, n, &mut shapes);
            if shapes.len() > had {
                if !routes {
                    flow.all.join(&a.data);
                }
            } else if is_table(t) {
                // This only says which table: its rows have the labels of their own fields, not
                // those of what a query that holds both looks for. A secret may have chosen it.
                flow.put(t, &Value::default());
                flow.all.join(&told(&a.data));
                decides.join(&told(&a.data));
            } else if !(routes && matches!(t, Type::Gen { .. })) {
                flow.put(t, a);
                flow.given.join(&a.data);
                if !routes && !matches!(t, Type::Gen { .. }) {
                    decides.join(&told(&a.data));
                }
            }
        }
        for s in &shapes {
            flow.put(s.ret, &Value::default());
        }
        if let Some((i, _)) = serialize_arg(name) {
            flow.all.join(&self.content(e, Inner::Arg(i), site));
        }
        let news = if calls_with_news(name) { Some(Data::default()) } else { None };
        loop {
            let mut changed = false;
            for s in &shapes {
                let with: Vec<Value> = s
                    .params
                    .iter()
                    .map(|t| match t {
                        // What the routes behind a layer answer may be personal. No type says so.
                        Type::Fn { .. } if routes => Value::other(self.data(Label::Personal, || Source::Behind)),
                        Type::Fn { .. } => Value::other(flow.all.clone()),
                        t => Self::comes_out(&flow, t, news.as_ref().unwrap_or(&flow.given)),
                    })
                    .collect();
                let r = self.under(&decides, |w| w.apply(&args[s.arg], &with, site.arg(s.arg, s.quiet))).map_err(|mut e| {
                    if routes {
                        e.notes.push("what the routes behind a layer answer counts as personal data".into());
                    }
                    e
                })?;
                if name == "Table.update" {
                    self.stored(&r.data, Kept::Row, self.why(What::Kept(name, Kept::Row), site, s.arg))?;
                }
                if let Some(ended) = ended_by(name).filter(|(n, _)| *n == s.arg) {
                    self.ends(e, ended, &args[s.arg], &r.data, site);
                }
                if name == "Field.update" && s.arg == 2 {
                    // Of a function that another one makes, only the type is known.
                    self.put_in(field, &r, Site::of(site.arg(s.arg, false).f)).map_err(|mut e| {
                        let path = field.map(path_text).unwrap_or_default();
                        e.help.push(Help::msg(format!("write the new function in `Field.set({path}, x, f)`, where the checker can read it")));
                        e
                    })?;
                }
                if !matches!(s.ret, Type::Gen { .. }) {
                    answers.join(&told(&r.data));
                }
                if matches!(s.ret, Type::Named { h, .. } if h == "Step") {
                    changed |= decides.join(&answers);
                }
                changed |= !routes && flow.put(s.ret, &r);
            }
            if !changed {
                break;
            }
        }
        if says_nothing(name) {
            return Ok(Value::default());
        }
        if says_which(name) {
            return Ok(Value { data: self.which(&args[0]), funs: vec![] });
        }
        let compared = self.compared(e, name, site);
        if asks_about(name) {
            let mut answer = told(&flow.all);
            answer.join(&compared);
            return Ok(Value { data: answer, funs: vec![] });
        }
        if let Type::Fn { .. } = ret {
            return Ok(Value { data: flow.all, funs: vec![Fun::Made(e)] });
        }
        let mut r = Self::comes_out(&flow, ret, &flow.all);
        r.data.join(&compared);
        if !routes {
            // They may have chosen which of the functions in there comes out.
            r = r.chosen(&decides).chosen(&answers);
        }
        if name == "Field.set" || name == "Field.update" {
            // What goes into a field with a label stays in it.
            let label = field.map_or(Label::Public, |p| self.path_data(p).0.level);
            if let Some(v) = flow.by.get("a") {
                r.join(&Value { data: v.data.clone().covered(label), funs: v.funs.clone() });
            }
        }
        Ok(r)
    }

    /// `f` is given the function `a` as argument `n`, which answers `d`: if that may be an `Err`,
    /// it decides `what`.
    fn ends(&mut self, f: &'a Expr, (n, what): (usize, Ended), a: &Value<'a>, d: &Data, site: Site<'a>) {
        let errs = |t: &Type| !matches!(t, Type::Fn { ret, .. } if !self.may_be_err(ret));
        let may = match self.cx.and_then(|cx| (cx.type_of)(f)) {
            Some(Type::Fn { params, .. }) => params.get(n).is_none_or(errs),
            _ => a.funs.is_empty() || a.funs.iter().any(|g| self.may_err(g)),
        };
        if may {
            let given = matches!(a.funs[..], [Fun::Given(Sym::Param { of: 0, .. })]);
            self.unseen(d, self.why(What::Ends { f, what, given }, site, n));
        }
    }

    fn may_be_err(&self, t: &Type) -> bool {
        may_be_err(t, |h| self.typedef(h))
    }

    /// Whether a function may answer `Err`, as far as the code shows that.
    fn may_err(&self, g: &Fun<'a>) -> bool {
        match g {
            Fun::Written(l) => l.errs,
            Fun::Named(e) => self.def_of(e).is_none_or(|d| !matches!(&d.sig, Type::Fn { ret, .. } if !self.may_be_err(ret))),
            Fun::Chosen(_, g) => self.may_err(g),
            _ => true,
        }
    }

    /// Whether `e` may be an `Err`, as far as the code shows that.
    fn shows_err(&self, e: &Expr, locals: &mut Vec<Local<'a>>) -> bool {
        let bound = |v: &Expr, t: Option<Type>, locals: &[Local]| (t.or_else(|| self.easy_type(v, locals)), locals.len());
        match &e.k {
            ExprKind::Let { value, t, body, .. } => {
                let (t, had) = bound(value, t.clone(), locals);
                locals.push(Local { v: Value::default(), t });
                let r = self.shows_err(body, locals);
                locals.truncate(had);
                r
            }
            ExprKind::If { t, e, .. } => self.shows_err(t, locals) || self.shows_err(e, locals),
            ExprKind::Match { scrut, cases, .. } => {
                let (t, had) = bound(scrut, None, locals);
                cases.iter().any(|c| {
                    self.bound(&c.pat, &Value::default(), t.as_ref(), locals);
                    let r = self.shows_err(&c.body, locals);
                    locals.truncate(had);
                    r
                })
            }
            ExprKind::Ctor { ctor, as_fn: false, .. } => matches!(&**ctor, "Ok" | "Err"),
            ExprKind::Lit { .. } | ExprKind::Lam { .. } | ExprKind::List { .. } | ExprKind::Record { .. } => false,
            _ => self.easy_type(e, locals).is_none_or(|t| self.may_be_err(&t)),
        }
    }

    /// What a value of type `t` holds that a built-in function makes or passes on. Text and
    /// numbers in it may be of `any`, and so may what is of a type parameter that nothing went in
    /// as.
    fn comes_out(flow: &Flow<'a>, t: &Type, any: &Data) -> Value<'a> {
        let (params, data) = parts_of(t);
        let mut v = Value::default();
        if data {
            v.data.join(any);
        }
        for p in &params {
            match flow.by.get(p) {
                Some(x) => _ = v.join(x),
                None => _ = v.data.join(any),
            }
        }
        v
    }

    /// What argument `n` of the built-in function `e` gives back goes to whoever asks: that is a
    /// route's handler, a guard or a layer.
    fn answers(&mut self, e: &'a Expr, n: usize, given: &Data, site: Site<'a>) -> TResult<()> {
        let f = site.args.and_then(|a| a.get(n)).unwrap_or(site.f);
        let why = self.why(What::Answered(f), site, n);
        if let Some(Type::Fn { params, .. }) = self.cx.and_then(|cx| (cx.type_of)(e))
            && let Some(Type::Fn { ret, .. }) = params.get(n)
        {
            let held = answered(ret, builtin_sig(e).is_some_and(|b| b.0 == "Route.with"), self.env);
            if let Some((what, _)) = held.iter().find(|(_, l)| **l > Label::Personal) {
                let name = tick(&what.show(&|h| Some(self.env.type_name(h))).unwrap_or_default());
                let label = match what {
                    Source::Impl(_) => format!("the impl for {name} gives out secret data"),
                    _ => format!("what it answers holds {name}, which is secret"),
                };
                return Err(self.leaves(&why, label));
            }
        }
        // What is in a type parameter only a caller sees.
        let open = Data { from: self.content_by(e, Inner::Arg(n), Some("Handler"), site).from, ..Data::default() };
        self.keep(given, Label::Personal, why)?;
        self.keep(&open, Label::Personal, why)
    }

    /// Data that is kept. In what a generic function keeps of a value of any type, personal data
    /// is fine: the type that this is read back into has the labels.
    fn stored(&mut self, d: &Data, kept: Kept, why: Why<'a>) -> TResult<()> {
        self.kept_with(d, kept.allows(), why)
    }

    /// The same, where the label `allowed` says what it is.
    fn kept_with(&mut self, d: &Data, allowed: Label, why: Why<'a>) -> TResult<()> {
        self.keep(&d.without(Sym::is_typed), allowed, why)?;
        self.keep(&d.only(Sym::is_typed), allowed.max(Label::Personal), why)
    }

    /// The label of the parameter of the definition that `job` is.
    fn takes(&self, job: &Value<'a>) -> Label {
        let label = |f: &Fun<'a>| if let Fun::Named(e) = f { param_says(&*self.def_of(e)?, 0).0 } else { None };
        job.funs.iter().map(|f| label(f).unwrap_or(Label::Public)).min().unwrap_or(Label::Public)
    }

    // ---- what is recorded ----

    fn why(&self, what: What<'a>, site: Site<'a>, n: usize) -> Why<'a> {
        let arg = site.args.and_then(|a| a.get(n));
        Why { what, at: span_of(arg.unwrap_or(site.f)), arg }
    }

    fn limit(&mut self, s: Sym, max: Label, why: Why<'a>) {
        let had = self.frame().limits.entry((s, max)).or_insert(why);
        let lower = why.what.how().min(had.what.how());
        if why.what.how() > had.what.how() {
            *had = why;
        }
        // One of the two counts whatever comes out.
        if let What::Ends { given, .. } = &mut had.what {
            *given &= lower != How::Compared;
        }
    }

    fn call(&mut self, c: Called<'a>) {
        match self.frame().calls.entry((c.on, c.args.len())) {
            btree_map::Entry::Vacant(e) => _ = e.insert(c),
            btree_map::Entry::Occupied(mut e) => {
                let had = e.get_mut();
                had.site.quiet &= c.site.quiet;
                for (a, b) in had.args.iter_mut().zip(&c.args) {
                    a.join(b);
                }
                had.after.join(&c.after);
            }
        }
    }

    /// Data that may be as sensitive as `max` here, and no more.
    fn keep(&mut self, d: &Data, max: Label, why: Why<'a>) -> TResult<()> {
        if self.noted.is_some() {
            if d.level > Label::Public {
                self.note(d, &self.goes_to(&why));
            }
        } else if d.level > max && self.cx.is_some() {
            return Err(self.refuse(d.level, &why));
        }
        for (s, cover) in &d.from {
            let max = max.max(*cover);
            if max < Label::Secret {
                self.limit(*s, max, why);
            }
        }
        Ok(())
    }

    /// Data that decides what is done here, so it may not be a secret. That is an error only if
    /// there is no other: where the secret itself goes says more.
    fn unseen(&mut self, d: &Data, why: Why<'a>) {
        if let Err(e) = self.keep(d, Label::Personal, why) {
            self.late.get_or_insert(e);
        }
    }

    /// Data from one of these places, which may be as sensitive as `max` there.
    fn hold(&mut self, d: &Data, max: Label, why: Why<'a>) -> TResult<()> {
        if !matches!(why.what.how(), How::Decides | How::Ends(_)) {
            return self.keep(d, max, why);
        }
        self.unseen(d, why);
        Ok(())
    }

    /// Data that goes to these places, outside of the program.
    fn note(&mut self, d: &Data, to: &[To]) {
        let Some(noted) = &mut self.noted else { return };
        let mut add = |label: Label, what: Option<&Source>| {
            noted.extend(to.iter().map(|to| Leaves { label, what: what.cloned(), to: to.clone() }));
        };
        if d.names.is_empty() {
            add(d.level, None);
        }
        d.names.iter().filter(|(what, _)| **what != Source::Behind).for_each(|(what, l)| add(*l, Some(what)));
    }

    /// Where data goes that may only be so sensitive because of `why`, if that is outside of the
    /// program.
    fn goes_to(&self, why: &Why<'a>) -> Vec<To> {
        match (why.what, why.what.how()) {
            (_, How::Answered) => vec![To::Asker],
            (What::Leaves { to, .. }, How::Sent) => vec![To::Server(to.map(String::from))],
            (What::Passed { f, .. }, How::Sent) => {
                let eff = if let Some(Type::Fn { eff, .. }) = self.cx.and_then(|cx| (cx.type_of)(f)) { eff } else { vec![] };
                let all = eff.iter().filter(|e| PUBLIC_EFFECTS.contains(&eff_base(e)));
                let to: Vec<To> = all.map(|e| To::Server(eff_index(e).filter(|to| *to != PUBLIC).map(String::from))).collect();
                if to.is_empty() { vec![To::Server(None)] } else { to }
            }
            _ => vec![],
        }
    }

    // ---- types ----

    fn typedef(&self, h: &str) -> Option<Arc<TypeDef>> {
        builtin_typedef(h).cloned().or_else(|| self.env.type_def(h))
    }

    /// The label of parameter `n` of an operation, or of what it gives back, and what its type
    /// says about functions.
    fn op_part(&self, eff: &str, op: &str, n: Option<usize>) -> (Label, Vec<Rc<Says>>) {
        let td = self.typedef(eff);
        let t = td.as_ref().and_then(|td| match (field_type(td, op)?, n) {
            (Type::Fn { params, .. }, Some(n)) => params.get(n),
            (Type::Fn { ret, .. }, None) => Some(&**ret),
            _ => None,
        });
        part_says(t, &n.map_or(format!("{op}()"), |n| format!("{op}({n})")), td.as_ref().and_then(|td| td.labels.as_ref()))
    }

    /// What a clause is given for parameter `n` of the operation. What an effect of the
    /// environment is given has no label there, and may be Personal. What may be `secret` counts
    /// in the operation's result where it is performed, so a clause can resume with that.
    fn op_param(&self, eff: &str, op: &str, n: usize, secret: Sym) -> Value<'a> {
        if effect_info(eff).is_some() {
            let may = may_be_secret(&format!("{eff}.{op}"), n);
            return Value::other(if may { Data::of(secret) } else { Data::default() });
        }
        let (label, says) = self.op_part(eff, op, Some(n));
        Value::said(self.data(label, || Source::Op(eff.into(), op.into())), says)
    }

    /// What an operation gives back.
    fn op_result(&self, eff: &str, op: &str) -> Value<'a> {
        let (label, says) = self.op_part(eff, op, None);
        Value::said(self.data(label, || Source::Op(eff.into(), op.into())), says)
    }

    fn def_of(&self, e: &Expr) -> Option<Arc<TermDef>> {
        def_of(e, self.cycle, self.env)
    }

    /// What is known of the definition that `e` names.
    fn known_of(&self, e: &Expr) -> Known {
        name_of(e, self.cycle, self.env).and_then(|n| self.known.get(&n)).cloned().unwrap_or_default()
    }

    fn type_of(&self, e: &Expr, locals: &[Local]) -> Option<Type> {
        match self.cx {
            Some(cx) => (cx.type_of)(e),
            None => self.easy_type(e, locals),
        }
    }

    /// The type of an expression where the code says it. The check itself knows them all.
    fn easy_type(&self, e: &Expr, locals: &[Local]) -> Option<Type> {
        if self.cx.is_some() {
            return None;
        }
        // The parameters in another signature are not those of this definition.
        let closed = |t: &Type| (!is_open(t)).then(|| t.clone());
        match &e.k {
            ExprKind::Local { i } => locals.get(locals.len().checked_sub(1 + *i as usize)?)?.t.clone(),
            ExprKind::Record { type_, .. } => Some(Type::Named { h: type_.clone(), args: None }),
            ExprKind::Field { e, name } => {
                let Type::Named { h, args } = self.easy_type(e, locals)? else { return None };
                let td = self.typedef(&h)?;
                let t = unself(field_type(&td, name)?, &h);
                match args {
                    Some(args) => Some(subst_params(&t, &args)),
                    None => closed(&t),
                }
            }
            ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => closed(&self.def_of(e)?.sig),
            ExprKind::Call { f, .. } => {
                let sig = match &f.k {
                    ExprKind::Builtin { name, .. } => builtin(name)?.sig.clone(),
                    _ => self.def_of(f)?.sig.clone(),
                };
                if let Type::Fn { ret, .. } = &sig { closed(ret) } else { None }
            }
            _ => None,
        }
    }

    /// Whether the built-in function `f` gets these arguments in the order that it had before 1.0.
    /// The first one shows it, as in the check of the types.
    fn is_turned(&self, f: &Expr, args: &[Expr], locals: &[Local]) -> Option<bool> {
        let (name, params, _) = builtin_sig(f)?;
        let came_first = &params[order_before(name)?[0]];
        let first = args.first()?;
        let t = match &first.k {
            ExprKind::Lam { .. } | ExprKind::FieldPath { .. } => return Some(matches!(came_first, Type::Fn { .. })),
            ExprKind::Call { f, .. } if self.cx.is_none() && builtin_sig(f).is_some() => builtin_sig(f)?.2.clone(),
            _ => self.type_of(first, locals)?,
        };
        (!matches!(t, Type::Gen { .. })).then(|| std::mem::discriminant(&t) == std::mem::discriminant(came_first))
    }

    /// Whether the code shows that a value holds nothing of a type parameter.
    fn closed(&self, e: &Expr, locals: &[Local]) -> bool {
        match &e.k {
            ExprKind::Lit { .. } => true,
            ExprKind::List { items } | ExprKind::Ctor { args: items, as_fn: false, .. } => items.iter().all(|x| self.closed(x, locals)),
            ExprKind::Record { fields, .. } => fields.iter().all(|(_, x)| self.closed(x, locals)),
            _ => {
                let mut closed = true;
                let Some(t) = self.easy_type(e, locals) else { return false };
                walk_type(&t, &mut |t| {
                    closed &= match t {
                        // Nothing says what a generic type is for here.
                        Type::Named { h, args: None } => self.typedef(h).is_some_and(|td| td.params.is_none()),
                        t => !is_open(t),
                    }
                });
                closed
            }
        }
    }

    /// The variables that a pattern binds, each with all that the value `v` of type `t` carries.
    fn bound(&self, p: &Pat, v: &Value<'a>, t: Option<&Type>, out: &mut Vec<Local<'a>>) {
        match p {
            Pat::Bind { .. } => out.push(Local { v: v.clone(), t: t.cloned() }),
            Pat::Ctor { ctor, args, .. } => {
                let parts = match t {
                    Some(Type::Option { a }) => vec![(**a).clone()],
                    Some(Type::Named { h, args: of }) => {
                        let td = self.typedef(h);
                        let parts = td.iter().flat_map(|td| td.variants.iter().flatten()).find(|(c, _)| c == ctor);
                        let of = of.as_deref().unwrap_or_default();
                        parts.map(|(_, ts)| ts.iter().map(|t| subst_params(&unself(t, h), of)).collect()).unwrap_or_default()
                    }
                    _ => vec![],
                };
                for (i, p) in args.iter().enumerate() {
                    self.bound(p, v, parts.get(i), out);
                }
            }
            _ => {}
        }
    }

    /// Whether what has the type `t` performs nothing: it is a function, or holds some, and none
    /// does.
    fn performs_nothing(&self, t: Type) -> bool {
        const MOST: usize = 100;
        let (mut any, mut seen, mut next) = (false, Vec::new(), vec![t]);
        while let Some(t) = next.pop() {
            match &t {
                Type::Fn { eff, .. } if eff.is_empty() => any = true,
                Type::Fn { .. } => return false,
                Type::List { a } | Type::Option { a } => next.push((**a).clone()),
                Type::Named { h, .. } if h == "Field" => any = true,
                Type::Named { h, args } if !seen.contains(&t) => {
                    let Some(td) = self.typedef(h).filter(|_| seen.len() < MOST && !too_large(&t)) else { return false };
                    next.extend(FieldTypes::of(&td, h, args.as_deref().unwrap_or_default()).all().cloned());
                    seen.push(t);
                }
                _ => {}
            }
        }
        any
    }

    /// Whether what `e?` returns early may hold data: not where `e` is an option, or its error is
    /// Unit.
    fn fails_with_data(&self, e: &Expr, locals: &[Local]) -> bool {
        let t = self.type_of(e, locals).or_else(|| match &self.d.sig {
            // A `?` in the definition's own code returns what the definition does.
            Type::Fn { ret, .. } if self.frames.len() == 1 => Some((**ret).clone()),
            _ => None,
        });
        match t {
            Some(Type::Option { .. }) => false,
            Some(Type::Named { h, args: Some(args) }) if h == "Result" => !matches!(args.get(1), Some(Type::Unit | Type::Never)),
            _ => true,
        }
    }

    /// What stands for `Sym::Typed` of the definition that `e` names, where it is used.
    fn typed(&self, e: &Expr, known: &Known, site: Site<'a>) -> impl Fn(Sym) -> Data + use<'a> {
        let all = [By::Any, By::Asking, By::Comparing]
            .map(|by| (by, if known.has(Sym::Typed { by }) { self.content(e, Inner::Params { by }, site) } else { Data::default() }));
        move |s| match s {
            Sym::Typed { by } => all.iter().find(|(of, _)| *of == by).map(|(_, d)| d.clone()).unwrap_or_default(),
            _ => Data::default(),
        }
    }

    /// What is inside a value that `f` takes here: the labels of all that its impls of the traits
    /// give out that `f` turns it into something else with. For where the types aren't known, the
    /// site says which arguments hold nothing of a type parameter.
    fn content(&self, f: &Expr, of: Inner, site: Site<'a>) -> Data {
        let by = match (of, &f.k) {
            (Inner::Arg(_), ExprKind::Builtin { name, .. }) => serialize_arg(name).and_then(|(_, by)| by),
            (Inner::Arg(_), ExprKind::Method { trait_, .. }) => Some(&**trait_),
            _ => None,
        };
        self.content_by(f, of, by, site)
    }

    /// The same, where `f` looks into its argument by the trait `through`, or at all of it without
    /// one.
    fn content_by(&self, f: &Expr, of: Inner, through: Option<&str>, site: Site<'a>) -> Data {
        let (def, t) = (self.def_of(f), self.cx.and_then(|cx| (cx.type_of)(f)));
        let is_closed = |n: usize| n < 64 && site.closed_args & (1 << n) != 0;
        let mut inside = Inside { asked: self.asked(), ..Inside::new(self.env) };
        let by_trait = |inside: &mut Inside, trait_: &str, t: &Type| if site.using { inside.any(t) } else { inside.through(trait_, t) };
        match (of, &t, &def) {
            (Inner::Arg(n), Some(Type::Fn { params, .. }), _) if n < params.len() => match through {
                Some(trait_) => by_trait(&mut inside, trait_, &params[n]),
                None => inside.all(&params[n]),
            },
            (Inner::Params { by: By::Any }, Some(t), Some(def)) => stands_for(&def.sig, t, &mut |_, t| inside.all(t)),
            (Inner::Params { by }, Some(t), Some(def)) => stands_for(&def.sig, t, &mut |i, t| {
                let Some(p) = def.tparams.iter().flatten().nth(i as usize) else {
                    // It may be any of them.
                    return inside.any(t);
                };
                // What routes answer that the code makes is for `answered`.
                let counts = |b: &&String| by.asks(b) && !(self.noted.is_some() && *b == "Handler");
                p.bounds.iter().flatten().filter(counts).for_each(|b| by_trait(&mut inside, b, t));
            }),
            (Inner::Arg(n), None, _) if is_closed(n) => {}
            (Inner::Arg(_), None, _) if through.is_some() => inside.open = self.by_impls(f, |_| true),
            // The code names the impl for each trait that the definition asks for.
            (Inner::Params { by: by @ (By::Asking | By::Comparing) }, None, Some(def)) if self.checked => {
                let bounds = flat_bounds(def.tparams.as_deref());
                inside.open = self.by_impls(f, |n| bounds.get(n).is_none_or(|(_, b)| by.asks(b)));
            }
            (Inner::Params { by }, None, Some(def)) => {
                // Those of its type parameters that such an argument is for stand for nothing open.
                let mut settled = HashSet::new();
                if let Type::Fn { params, .. } = &def.sig {
                    for (_, t) in params.iter().enumerate().filter(|(n, _)| is_closed(*n)) {
                        walk_type(t, &mut |t| {
                            if let Type::Param { i } = t {
                                settled.insert(*i);
                            }
                        });
                    }
                }
                let counts = |p: &TParam| !p.eff && (by == By::Any || p.bounds.iter().flatten().any(|b| by.asks(b)));
                if def.tparams.iter().flatten().enumerate().any(|(i, p)| counts(p) && !settled.contains(&(i as u32))) {
                    inside.open = if by == By::Any { [By::Any].into() } else { self.asked() };
                }
            }
            _ => inside.open = [By::Any].into(),
        }
        let Inside { found, open, .. } = inside;
        Data {
            level: highest(&found),
            names: if self.noted.is_some() { found } else { Labelled::new() },
            from: open.into_iter().filter(|_| self.generic).map(|by| (Sym::Typed { by }, Label::Public)).collect(),
        }
    }

    /// How impls can get at values of the definition's type parameters: by the traits that it asks
    /// for. An impl that gets at them without one is refused.
    fn asked(&self) -> BTreeSet<By> {
        self.d.tparams.iter().flatten().flat_map(|p| p.bounds.iter().flatten()).filter_map(|b| By::of(b)).collect()
    }

    /// How the impls do that which `f` is called with here. `counts` says which of them are asked
    /// about, by number.
    fn by_impls(&self, f: &Expr, counts: impl Fn(usize) -> bool) -> BTreeSet<By> {
        if !self.checked {
            return self.asked();
        }
        let impls = match &f.k {
            ExprKind::Method { d: Some(d), .. } => std::slice::from_ref(&**d),
            ExprKind::Ref { d: Some(d), .. } | ExprKind::CRef { d: Some(d), .. } | ExprKind::BRef { d: Some(d), .. } | ExprKind::Builtin { d: Some(d), .. } => {
                d
            }
            _ => &[],
        };
        let (bounds, mut by) = (flat_bounds(self.d.tparams.as_deref()), BTreeSet::new());
        for (_, d) in impls.iter().enumerate().filter(|(n, _)| counts(*n)) {
            walk_expr(d, &mut |e| {
                if let ExprKind::Dict { i } = &e.k {
                    by.extend(bounds.get(*i as usize).and_then(|(_, b)| By::of(b)));
                }
            });
        }
        by
    }

    /// The label of what a field path (`.by.email`) leads to, where it is written, and what its
    /// type says about functions.
    fn path_data(&self, e: &Expr) -> (Data, Vec<Rc<Says>>) {
        let ExprKind::FieldPath { names } = &e.k else { return (Data::default(), vec![]) };
        let mut t = match self.cx.and_then(|cx| (cx.type_of)(e)) {
            Some(Type::Named { h, args: Some(args) }) if h == "Field" => args.into_iter().next(),
            Some(Type::Fn { params, .. }) => params.into_iter().next(),
            _ => None,
        };
        let mut all = (Data::default(), vec![]);
        for name in names {
            let Some(Type::Named { h, args }) = t else { break };
            let Some(td) = self.typedef(&h) else { break };
            let (label, says) = field_says(&td, name);
            all.0.join(&self.data(label, || Source::Field(h.as_str().into(), name.as_str().into())));
            all.1 = says;
            t = field_type(&td, name).map(|t| subst_params(&unself(t, &h), args.as_deref().unwrap_or(&[])));
        }
        all
    }

    /// What it says about a secret which field path or table `v` is: what decided that. The label of
    /// what is in the field doesn't count, as everyone may know what a field is called.
    fn which(&self, v: &Value<'a>) -> Data {
        let (mut by, mut inside, mut given, mut table) = (Data::default(), Label::Public, BTreeSet::new(), false);
        for f in &v.funs {
            let mut f = f;
            while let Fun::Chosen(d, g) = f {
                by.join(d);
                f = &**g;
            }
            match f {
                Fun::Named(e) if matches!(e.k, ExprKind::FieldPath { .. }) => inside = inside.max(self.path_data(e).0.level),
                Fun::Given(s @ Sym::Param { of, n }) => {
                    given.insert(*s);
                    by.join(&Data::of(Sym::Which { of: *of, n: *n }));
                }
                Fun::Table => table = true,
                _ => return told(&v.data),
            }
        }
        if table {
            return told(&by);
        }
        // Whatever else the value carries counts too.
        let mut rest = v.data.without(|s| given.contains(&s));
        if rest.level <= inside {
            (rest.level, rest.names) = (Label::Public, Labelled::new());
        }
        by.join(&rest);
        told(&by)
    }

    // ---- errors ----

    fn fail(&self, id: &str, at: Option<Span>, msg: String, label: String, notes: Vec<String>, help: Vec<Help>) -> Box<ShadowError> {
        let mut detail = Map::new();
        detail.insert("def".into(), json!(self.cx.map(|cx| cx.def_name.as_str()).unwrap_or_default()));
        Box::new(ShadowError::new("type", msg, None, detail, DiagParts { span: at, ..Default::default() }.id(id).label(label).notes(notes).help(help)))
    }

    /// The error that data with the label `l` is somewhere it may not be.
    fn refuse(&self, l: Label, why: &Why<'a>) -> Box<ShadowError> {
        const SAY_WHY: &str = "say why it is fine with `asPublic(value, \"reason\")`";
        let data = lower(l);
        let this = if why.arg.is_some() { format!("this is {data}") } else { format!("it is given {data} data") };
        let name = |f: &Expr| tick(&self.env.term_name(f).unwrap_or_else(|| "this function".into()));
        match why.what {
            What::Decides { .. } | What::Chooses { .. } | What::Ends { .. } | What::Passed { how: How::Decides, .. } => self.decides(why),
            What::Shown(_) | What::Passed { how: How::Shown, .. } => {
                let (what, note) = match why.what {
                    What::Shown("Events.publish") => {
                        ("`Events.publish`".to_string(), "every follower of a topic gets its events, and a topic's followers are whoever can open the page")
                    }
                    What::Shown(name) => (tick(name), "logs are kept, copied and read by more people than the data's owner agreed to"),
                    What::Passed { f, what, .. } => (
                        format!("{}, which logs or publishes {}", name(f), self.given_text(f, what)),
                        "what it gets is logged or published, where more people read it than the data's owner agreed to",
                    ),
                    _ => unreachable!(),
                };
                let notes = vec![format!("{what} takes only Public data: {note}")];
                let help = format!("send something that is not the data (an id, a count), or {SAY_WHY}");
                self.fail("S0340", why.at, format!("{data} data reaches {what}"), this, notes, vec![Help::msg(help)])
            }
            What::Compared | What::Passed { how: How::Compared, .. } => {
                let msg = match why.what {
                    What::Passed { f, what, .. } => format!("{} makes a query ask about {}, which is {data}", name(f), self.given_text(f, what)),
                    _ => format!("a query would ask about {data} data"),
                };
                let notes = vec!["which rows a query finds would say what is in there".into()];
                self.fail("S0348", why.at, msg, this, notes, vec![Help::msg("keep a hash of it in a field of its own, without the label, and look for that")])
            }
            What::Leaves { .. } | What::Passed { how: How::Sent, .. } => self.leaves(why, this),
            What::Answered(_) | What::Passed { how: How::Answered, .. } => {
                self.leaves(why, if why.arg.is_some() && matches!(why.what, What::Answered(_)) { format!("what it answers is {data}") } else { this })
            }
            What::Kept(_, kept) | What::Passed { how: How::Kept(kept), .. } => self.unlabelled(l, kept, why, this, SAY_WHY),
            What::Labelled { f, n, allowed } => {
                let msg = format!("{data} data passed to {}, whose parameter {} is labelled {}", name(f), n + 1, written(allowed));
                self.fail("S0342", why.at, msg, this, vec![], vec![])
            }
            What::Passed { f, what, how: How::Resumed, .. } => {
                let msg = format!("{data} data passed to {}, whose handler gives {} back to the code that asked", name(f), self.given_text(f, what));
                self.fail("S0343", why.at, msg, this, vec![], vec![])
            }
            What::Passed { f, what, how, allowed } => {
                let to = match how {
                    How::Untold if allowed == Label::Public => "a function whose type doesn't say that it takes that".to_string(),
                    _ => format!("one that takes {} data at most", lower(allowed)),
                };
                let msg = format!("{data} data passed to {}, which passes {} on to {to}", name(f), self.given_text(f, what));
                let help = Help::msg(format!("label the parameter there, which shows where the data goes, or {SAY_WHY}"));
                self.fail(if how == How::Untold { "S0345" } else { "S0342" }, why.at, msg, this, vec![], vec![help])
            }
            What::Untold { f, n, allowed } => self.untold(l, f, n, allowed, why, this, SAY_WHY),
            What::Resumed { allowed } => {
                let note = match allowed {
                    Label::Public => {
                        "an operation's result carries no label unless its effect declares one, so handlers may resume only with Public data".to_string()
                    }
                    l => format!("the effect says that this operation gives back {} data at most", lower(l)),
                };
                self.fail(
                    "S0343",
                    why.at,
                    format!("a handler gives {data} data back to the code that asked"),
                    "resumed with labelled data".into(),
                    vec![note],
                    vec![],
                )
            }
            What::Gives { place, allowed } => {
                let place = match place {
                    Place::Param { f, n } => format!("parameter {} of {}", n + 1, name(f)),
                    Place::Field { type_, name } => format!("the field {} of {}", tick(name), tick(&self.env.type_name(type_))),
                    Place::Path(e) => format!("the field {}", tick(&path_text(e))),
                    Place::Op { eff, op } => format!("the operation {}", tick(&format!("{}.{op}", self.type_name(eff)))),
                    Place::Result => "the result".to_string(),
                };
                let msg = format!("this function gives back {data} data, but the type of {place} says {} at most", written(allowed));
                self.fail("S0342", why.at, msg, format!("it gives back {data} data"), vec![], vec![])
            }
        }
    }

    /// The error that a secret decides what code does.
    fn decides(&self, why: &Why<'a>) -> Box<ShadowError> {
        let name = |f: &Expr| match &f.k {
            ExprKind::Builtin { name, .. } => tick(written_name(name)),
            ExprKind::Op { eff, op } => tick(&format!("{}.{op}", self.type_name(eff))),
            ExprKind::Method { trait_, m, .. } => tick(&format!("{}.{m}", self.type_name(trait_))),
            _ => self.env.term_name(f).map_or_else(|| "this function".into(), |n| tick(&n)),
        };
        let (msg, label, at) = match why.what {
            What::Decides { does: Some(f), by, .. } => (format!("a secret decides whether {} is called", name(f)), "this shows what was decided", by),
            What::Decides { does: None, by, .. } => ("a secret decides whether a handler resumes".to_string(), "the code that asked goes on from here", by),
            What::Chooses { name, what } => {
                let label = if name == "Table.swap" && what != TABLE {
                    "it does so if all of the row is as expected, and that holds a secret"
                } else {
                    "this is secret"
                };
                (format!("a secret decides {}", what.replace("{}", &tick(name))), label, None)
            }
            What::Ends { f, what: Ended::Transaction, .. } => {
                (format!("a secret decides whether what {} did stays", name(f)), "an `Err` takes it all back, and this answers with something secret", None)
            }
            What::Ends { f, what: Ended::Job, .. } => {
                (format!("a secret decides whether {} runs the job again", name(f)), "it runs again after an `Err`, and answers with something secret", None)
            }
            What::Passed { f, what, .. } => {
                let msg = format!("secret data passed to {}, which decides by {} what it does", name(f), self.given_text(f, what));
                (msg, "this is secret", None)
            }
            _ => unreachable!("nothing else is decided"),
        };
        let help = match why.what {
            What::Decides { waits: true, .. } => vec![
                "`resume` runs the rest of the handled code first, and a `?` that ends the function there skips this: use the `?` after the `handle` instead",
                "if anyone may know what is decided here, say so: `asPublic(value, \"reason\")?`",
            ],
            What::Decides { does: None, .. } => vec!["decide what the answer is inside of it, as in `resume(if .. { .. } else { .. })`"],
            What::Chooses { name: "Table.swap", what } if what != TABLE => vec![
                "`Table.update` sees the row that is there: decide by a field in it without the label, such as a version number",
                "in `Table.atomic`, no one else changes a row between reading and writing it, so `Table.get` and `Table.put` are enough",
            ],
            What::Chooses { .. } => vec!["if anyone may know what is decided here, say so: `asPublic(value, \"reason\")`"],
            What::Ends { .. } => vec![
                "give a secret back in a field that has the label, as in `Ok(NewKey { key: key })`: then only whether it is an `Err` counts",
                "if anyone may know what is decided here, say so: `if asPublic(Crypto.equal(given, key), \"reason\") { .. }`",
            ],
            _ => vec![
                "compute a value in there, and use it afterwards where secret data may go",
                "if anyone may know what is decided here, say so: `if asPublic(Crypto.equal(given, key), \"reason\") { .. }`",
            ],
        };
        let mut e = self.fail(
            "S0348",
            why.at.or(at),
            msg,
            label.into(),
            vec!["what code does can be seen from outside, so it would show something about the secret".into()],
            help.into_iter().map(Help::msg).collect(),
        );
        if let Some(span) = at.filter(|at| why.at.is_some_and(|w| w != *at)) {
            e.labels.push(diag::Label { span, message: "this is secret, and decides it".into() });
        }
        e
    }

    /// The error that secret data goes to another server, or to whoever asks for a page.
    fn leaves(&self, why: &Why<'a>, label: String) -> Box<ShadowError> {
        let name = |f: &Expr| tick(&self.env.term_name(f).unwrap_or_else(|| "this function".into()));
        let msg = match why.what {
            What::Leaves { name, .. } => format!("secret data reaches {}", tick(name)),
            What::Answered(f) => format!("{} answers requests with secret data", name(f)),
            What::Passed { f, what, how: How::Sent, .. } => {
                format!("secret data passed to {}, which sends {} to another server", name(f), self.given_text(f, what))
            }
            What::Passed { f, what, .. } => format!("secret data passed to {}, which answers requests with {}", name(f), self.given_text(f, what)),
            _ => unreachable!("nothing else leaves the server"),
        };
        let (note, help) = if why.what.how() == How::Sent {
            (
                "another server may get personal data, but no secrets",
                vec![
                    "leave it out of the request, or say why it may go there with `asPublic(value, \"reason\")`",
                    "a key that the other server asks for is a `Secret`, which `Request.withAuth` sends without your code reading it",
                ],
            )
        } else {
            (
                "what a route answers goes to whoever asks, who may get personal data, but no secrets",
                vec!["answer with a type that leaves it out, or say why it may leave with `asPublic(Response.json(200, value), \"reason\")`"],
            )
        };
        self.fail("S0346", why.at, msg, label, vec![note.into()], help.into_iter().map(Help::msg).collect())
    }

    /// The error that data would be kept without its label.
    fn unlabelled(&self, l: Label, kept: Kept, why: &Why<'a>, this: String, say_why: &str) -> Box<ShadowError> {
        let data = lower(l);
        let msg = match why.what {
            What::Passed { f, what, .. } => {
                let name = tick(&self.env.term_name(f).unwrap_or_else(|| "this function".into()));
                let place = match kept {
                    Kept::Row => "in a table without its label",
                    Kept::Signal => "in a signal without its label",
                    Kept::Job => "for a job without its label",
                    Kept::Bare => "where nothing has a label",
                };
                format!("{data} data passed to {name}, which keeps {} {place}", self.given_text(f, what))
            }
            What::Kept(name, _) => format!("{} would keep {data} data without its label", tick(name)),
            _ => unreachable!("nothing else is kept"),
        };
        let note = match kept {
            Kept::Row => "what is read back from a table has the labels of its row's fields, and no others",
            Kept::Signal => "whoever waits for a signal sees the labels of the type that it carries, and no others",
            Kept::Job => "a job runs later, maybe as newer code, which sees the labels of its parameter and of the fields in there, and no others",
            Kept::Bare => "a key, a text or a file has no place for a label, so nothing would say any more that this is secret",
        };
        let Some((type_, field, x)) = why.arg.filter(|_| kept != Kept::Bare).and_then(|e| self.bare_field(e)) else {
            let help = match kept {
                Kept::Bare => {
                    "keep it in a table, in a field labelled `@Secret`, or seal it and say so: `asPublic(Seal.seal(..), \"only this server can open it\")`"
                        .to_string()
                }
                Kept::Job => format!("label the job's parameter {}, or the field that it is in", written(l)),
                _ => format!("put it in a field labelled {}, or label the field that it is in", written(l)),
            };
            return self.fail("S0347", why.at, msg, this, vec![note.into()], vec![Help::msg(help), Help::msg(say_why)]);
        };
        let of = self.env.type_name(type_);
        let shown = self.env.type_def(type_).and_then(|td| Some((self.cx?.show)(field_type(&td, field)?))).unwrap_or_default();
        let label = format!("this is {data}, and {} has no label that says so", tick(&format!("{of}.{field}")));
        let moves = if kept == Kept::Row { "; rows need no migration for that" } else { "" };
        let help = format!("label the field in {}, as in {}{moves}", tick(&of), tick(&format!("{field}: {shown} @{l:?}")));
        self.fail("S0347", span_of(x).or(why.at), msg, label, vec![note.into()], vec![Help::msg(help), Help::msg(say_why)])
    }

    /// The first record that is written in `e` with labelled data in a field without that label:
    /// its type, the field, and what is in it.
    fn bare_field(&self, e: &'a Expr) -> Option<(&'a str, &'a str, &'a Expr)> {
        let (t, mut found) = ((self.cx?.type_of)(e)?, None);
        walk_expr(e, &mut |x| {
            if found.is_none()
                && let ExprKind::Record { type_, .. } = &x.k
                && let Some((field, v)) = self.bare.get(&std::ptr::from_ref(x))
                && self.may_hold(&t, type_)
            {
                found = Some((type_.as_str(), *field, *v));
            }
        });
        found
    }

    /// Whether a value of type `t`, or for a function what it gives back, may hold one of the
    /// named type `h`.
    fn may_hold(&self, t: &Type, h: &str) -> bool {
        const MOST: usize = 100;
        let (mut seen, mut next) = (HashSet::new(), vec![t.clone()]);
        while let Some(t) = next.pop() {
            match &t {
                Type::List { a } | Type::Option { a } | Type::Fn { ret: a, .. } => next.push((**a).clone()),
                Type::Named { h: of, .. } if of == h => return true,
                Type::Named { h: of, args } => {
                    let args = args.as_deref().unwrap_or_default();
                    next.extend(args.iter().cloned());
                    if seen.len() < MOST
                        && seen.insert(of.clone())
                        && let Some(td) = self.typedef(of)
                    {
                        next.extend(FieldTypes::of(&td, of, args).all().cloned());
                    }
                }
                _ => {}
            }
        }
        false
    }

    /// How an error calls what a definition is given: for a function, it is what that gives back.
    fn given_text(&self, f: &Expr, what: Sym) -> String {
        let (Sym::Param { n, .. } | Sym::Which { n, .. }) = what else { return "all of a value that it gets".into() };
        let def = self.def_of(f);
        let is_fn = def.is_some_and(|d| matches!(&d.sig, Type::Fn { params, .. } if matches!(params.get(n as usize), Some(Type::Fn { .. }))));
        if is_fn { format!("what its parameter {} gives back", n + 1) } else { format!("its parameter {}", n + 1) }
    }

    fn type_name(&self, h: &str) -> String {
        if builtin_typedef(h).is_some() { h.to_string() } else { self.env.type_name(h) }
    }

    /// The error that labelled data goes to something of which only the type is known.
    #[allow(clippy::too_many_arguments)]
    fn untold(&self, l: Label, f: Untold<'a>, n: usize, allowed: Option<Label>, why: &Why<'a>, this: String, say_why: &str) -> Box<ShadowError> {
        let data = lower(l);
        let (what, param) = match f {
            Untold::Param(Sym::Param { of, n }) => {
                let p = self.params.get(of as usize).and_then(|ps| ps.get(n as usize));
                (p.map_or("this function".into(), |p| tick(&p.n)), p.filter(|_| of == 0).map(|p| (&p.n, &p.t)))
            }
            Untold::Op(eff, op) => (tick(&format!("{}.{op}", self.type_name(eff))), None),
            Untold::Env(name) => (tick(name), None),
            Untold::Method(t, m) => (tick(&format!("{}.{m}", self.type_name(t))), None),
            Untold::Value(Expr { k: ExprKind::Field { name, .. }, .. }) => (tick(name), None),
            Untold::Guarded => ("the routes behind this guard".into(), None),
            _ => ("a function".into(), None),
        };
        let op = matches!(f, Untold::Op(..));
        let msg = match (allowed, f) {
            (Some(l), Untold::Env(_)) => format!("{data} data is given to {what}, which takes {} data at most", lower(l)),
            (Some(l), _) => format!("{data} data is given to {what}, whose {} {} at most", if op { "declaration says" } else { "type says" }, written(l)),
            (None, Untold::Op(..)) => format!("{data} data is given to {what}, whose parameter {} has no label", n + 1),
            (None, Untold::Guarded) => format!("{data} data is given to {what}"),
            _ => format!("{data} data is given to {what}, whose type has no label"),
        };
        let note = match f {
            Untold::Op("Fail", _) => "whoever catches it may log it, so a failure carries only Public data",
            Untold::Op(..) => "any handler may answer it, and may log what it is given, so its effect has to say what it takes",
            Untold::Env(_) => "a handler may answer it, and sees what it is given without a label",
            Untold::Method(..) => "a trait's methods have no labels, and this one may log what it is given",
            Untold::Guarded => "a router's type doesn't say what its handlers take, and they may log what the guard lets through",
            _ => "only its type says what a function that comes as a value does, and this one may log what it is given",
        };
        let label = match (f, param) {
            (Untold::Op("Fail", _) | Untold::Method(..), _) => None,
            (Untold::Op(_, op), _) => Some(format!("label it where the effect is declared, as in `fn {op}(.. @{l:?} ..)`")),
            (Untold::Guarded, _) => Some("let a record through that has a labelled field".into()),
            (_, Some((name, t))) => Some(match self.labelled_type(t, n, l) {
                Some(t) => format!("label what it takes in the signature, as in {}", tick(&format!("{name}: {t}"))),
                None => "label what it takes in the signature".into(),
            }),
            (Untold::Value(Expr { k: ExprKind::Field { name, .. }, .. }), _) => Some(format!("label what {} takes in the type it is a field of", tick(name))),
            _ => None,
        };
        let help = label.into_iter().chain([say_why.to_string()]).map(Help::msg).collect();
        self.fail("S0345", why.at, msg, this, vec![note.into()], help)
    }

    /// How the function type `t` is written with the label `l` on parameter `n`.
    fn labelled_type(&self, t: &Type, n: usize, l: Label) -> Option<String> {
        let (show, Type::Fn { params, ret, .. }) = (self.cx?.show, t) else { return None };
        if params.get(n).is_none_or(|p| matches!(p, Type::Fn { .. })) {
            return None;
        }
        let ps: Vec<String> = params.iter().enumerate().map(|(i, p)| if i == n { format!("{} @{l:?}", show(p)) } else { show(p) }).collect();
        // Its effects print after the result.
        let whole = show(t);
        let effects = whole.strip_prefix(&format!("fn({}) -> {}", params.iter().map(show).collect::<Vec<_>>().join(", "), show(ret))).unwrap_or_default();
        Some(format!("fn({}) -> {}{effects}", ps.join(", "), show(ret)))
    }
}

/// The label of parameter `n` of a definition, and what its type says about functions.
fn param_says(d: &TermDef, n: usize) -> (Option<Label>, Vec<Rc<Says>>) {
    let (labels, mut says) = (d.labels.as_ref(), Vec::new());
    let label = labels.and_then(|l| *l.params.as_ref()?.get(n)?);
    if let Type::Fn { params, .. } = &d.sig
        && let Some(t) = params.get(n)
    {
        says_in(t, &format!("({n})"), labels.and_then(|l| l.inside.as_ref()), label, &mut says);
    }
    (label, says)
}

/// The label of a definition's result, and what its type says about functions.
fn result_says(d: &TermDef) -> (Option<Label>, Vec<Rc<Says>>) {
    let (labels, mut says) = (d.labels.as_ref(), Vec::new());
    let label = labels.and_then(|l| l.ret);
    if let Type::Fn { ret, .. } = &d.sig {
        says_in(ret, "()", labels.and_then(|l| l.inside.as_ref()), label, &mut says);
    }
    (label, says)
}

/// The type that each type parameter in `sig` stands for in `t`, which is `sig` with those put in.
/// For those of an effect, all of what they stand for counts as a type parameter without a number.
fn stands_for(sig: &Type, t: &Type, f: &mut dyn FnMut(u32, &Type)) {
    match (sig, t) {
        (Type::Param { i }, t) => f(*i, t),
        (Type::List { a }, Type::List { a: b }) | (Type::Option { a }, Type::Option { a: b }) => stands_for(a, b, f),
        (Type::Named { args: Some(a), .. }, Type::Named { args: Some(b), .. }) => a.iter().zip(b).for_each(|(a, b)| stands_for(a, b, f)),
        (Type::Fn { params: a, ret: r, eff: e }, Type::Fn { params: b, ret: s, eff: g }) => {
            a.iter().zip(b).for_each(|(a, b)| stands_for(a, b, f));
            stands_for(r, s, f);
            if e.iter().filter(|e| is_local_eff(e)).any(|e| parse_local_eff(e).1.iter().any(is_open)) {
                g.iter().filter(|e| is_local_eff(e)).flat_map(|e| parse_local_eff(e).1).for_each(|t| f(u32::MAX, &t));
            }
        }
        _ => {}
    }
}

/// Whether this is a built-in function that uses the field which its first argument leads to.
/// `Field.then` only makes another path of it.
fn uses_field(f: &Expr) -> bool {
    matches!(&f.k, ExprKind::Builtin { name, .. } if name.starts_with("Field.") && name != "Field.then")
}

/// A field path as it is written: `.by.email`.
fn path_text(e: &Expr) -> String {
    let ExprKind::FieldPath { names } = &e.k else { return String::new() };
    names.iter().map(|n| format!(".{n}")).collect()
}

/// The name of a built-in function, and what its type takes and gives back.
fn builtin_sig(e: &Expr) -> Option<(&str, &'static [Type], &'static Type)> {
    let ExprKind::Builtin { name, .. } = &e.k else { return None };
    match &builtin(name)?.sig {
        Type::Fn { params, ret, .. } => Some((name, params, ret)),
        _ => None,
    }
}

/// A function that a built-in one is given: argument `arg`, or in it.
struct Shape {
    arg: usize,
    params: Vec<&'static Type>,
    ret: &'static Type,
    quiet: bool,
}

fn shapes_in(t: &'static Type, arg: usize, out: &mut Vec<Shape>) {
    match t {
        Type::Fn { params, ret, eff } => out.push(Shape { arg, params: params.iter().collect(), ret, quiet: eff.is_empty() }),
        // A field path gets a field of a record.
        Type::Named { h, args: Some(args) } if h == "Field" && args.len() == 2 => out.push(Shape { arg, params: vec![&args[0]], ret: &args[1], quiet: true }),
        Type::List { a } | Type::Option { a } => shapes_in(a, arg, out),
        Type::Named { args, .. } => args.iter().flatten().for_each(|a| shapes_in(a, arg, out)),
        _ => {}
    }
}

/// What goes through a built-in function, by the type parameters of its type.
#[derive(Default)]
struct Flow<'a> {
    by: BTreeMap<String, Value<'a>>,
    /// All that goes in, and all that the functions among it give back.
    all: Data,
    /// What goes in other than functions.
    given: Data,
}

impl<'a> Flow<'a> {
    /// Whether that is news.
    fn put(&mut self, t: &Type, v: &Value<'a>) -> bool {
        let mut news = self.all.join(&v.data);
        for p in parts_of(t).0 {
            news |= self.by.entry(p).or_default().join(v);
        }
        news
    }
}

/// The type parameters of a built-in function that values of type `t` hold something of, and
/// whether they hold data of their own, such as text.
fn parts_of(t: &Type) -> (BTreeSet<String>, bool) {
    fn go(t: &Type, params: &mut BTreeSet<String>, data: &mut bool) {
        match t {
            Type::Gen { n } => {
                params.insert(n.clone());
            }
            Type::List { a } | Type::Option { a } => go(a, params, data),
            Type::Unit | Type::Never | Type::Fn { .. } => {}
            Type::Named { h, args } => {
                let args = args.as_deref().unwrap_or(&[]);
                match typedef_name(h).and_then(written_typedef) {
                    Some(td) if td.record.is_some() || td.variants.is_some() => {
                        let parts = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
                        parts.for_each(|t| go(&subst_params(t, args), params, data));
                    }
                    _ => {
                        *data |= !matches!(h.as_str(), "Table" | "Field" | "Signal");
                        args.iter().for_each(|a| go(a, params, data));
                    }
                }
            }
            _ => *data = true,
        }
    }
    let (mut params, mut data) = (BTreeSet::new(), false);
    go(t, &mut params, &mut data);
    (params, data)
}

fn span_of(e: &Expr) -> Option<Span> {
    e.span.as_ref().map(|s| s.span())
}

fn result_of(mut e: &Expr) -> &Expr {
    while let ExprKind::Let { body, .. } = &e.k {
        e = body;
    }
    e
}
