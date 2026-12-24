//! The resolved, hash-linked AST as it is stored.
//!
//! These types serialize to exactly the JSON every store holds: the
//! same tags (`t`, `k`, `p`, `kind`), field names, and optional fields left out
//! rather than written as null. The JSON shape is part of every definition's
//! hash, so `tests/corpus.rs` round-trips every stored definition through
//! these types and checks that the canonical JSON is unchanged.

use crate::error::{Pos, Span};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::Arc;

/// A literal flag stored as `true` or left out (never `false`).
mod flag {
    pub fn skip(b: &bool) -> bool {
        !*b
    }
    pub fn zero(n: &u32) -> bool {
        *n == 0
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t")]
pub enum Type {
    Int,
    Text,
    Bool,
    Unit,
    Request,
    Response,
    Json,
    List {
        a: Box<Type>,
    },
    Option {
        a: Box<Type>,
    },
    /// A user type by hash (or a builtin type such as "Result").
    #[serde(rename = "named")]
    Named {
        h: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<Type>>,
    },
    /// Self-reference inside a recursive type declaration.
    #[serde(rename = "self")]
    SelfRef {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<Type>>,
    },
    #[serde(rename = "fn")]
    Fn {
        params: Vec<Type>,
        ret: Box<Type>,
        eff: Vec<String>,
    },
    /// Type parameter i of the enclosing definition, by position.
    #[serde(rename = "param")]
    Param {
        i: u32,
    },
    /// Inference only, never stored.
    #[serde(rename = "var")]
    Var {
        id: u32,
    },
    Never,
    /// Builtin signatures only, and the mark of a set of effects (see [`Type::of_effects`]).
    #[serde(rename = "gen")]
    Gen {
        n: String,
    },
}

/// What a set of effects "gives", as a type argument. No type that can be written is this.
const EFFECTS: &str = "effects";

impl Type {
    /// Whether the type that has a field of this type is in it: `List<Tree>` in `Tree`.
    pub fn names_itself(&self) -> bool {
        match self {
            Type::SelfRef { .. } => true,
            Type::List { a } | Type::Option { a } => a.names_itself(),
            Type::Named { args, .. } => args.iter().flatten().any(Type::names_itself),
            _ => false,
        }
    }

    /// A set of effects as a type argument, as in `Setup<{Db, e}>`. It is written as a function
    /// that performs them, so all that looks for the effects in a type finds these too. No value
    /// has this type: what it gives is a mark that says it is a set.
    pub fn of_effects(eff: Vec<String>) -> Type {
        Type::Fn { params: vec![], ret: Box::new(Type::Gen { n: EFFECTS.into() }), eff }
    }

    /// The effects, if this is a set of them as a type argument.
    pub fn as_effects(&self) -> Option<&[String]> {
        match self {
            Type::Fn { params, ret, eff } if params.is_empty() && ret.is_effects_mark() => Some(eff),
            _ => None,
        }
    }

    pub fn is_effects_mark(&self) -> bool {
        matches!(self, Type::Gen { n } if n == EFFECTS)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TParam {
    pub n: String,
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub eff: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bounds: Option<Vec<String>>,
}

/// Equality ignores where it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "p")]
pub enum Pat {
    #[serde(rename = "wild")]
    Wild,
    #[serde(rename = "bind")]
    Bind { n: String },
    /// A number, text or boolean literal.
    #[serde(rename = "lit")]
    Lit {
        v: Value,
        /// Where it is, on code being checked. Never stored.
        #[serde(skip)]
        span: Option<Span>,
    },
    #[serde(rename = "ctor")]
    Ctor {
        ctor: String,
        args: Vec<Pat>,
        /// Where the constructor name is, on code being checked. Never stored.
        #[serde(skip)]
        span: Option<Span>,
        /// The types it can be of where the code says which (`shop.State.Paid`), on code being
        /// checked. Never stored: the value's type decides.
        #[serde(skip)]
        of: Vec<String>,
    },
}

impl PartialEq for Pat {
    fn eq(&self, o: &Pat) -> bool {
        match (self, o) {
            (Pat::Wild, Pat::Wild) => true,
            (Pat::Bind { n }, Pat::Bind { n: m }) => n == m,
            (Pat::Lit { v, .. }, Pat::Lit { v: w, .. }) => v == w,
            (Pat::Ctor { ctor, args, .. }, Pat::Ctor { ctor: c, args: a, .. }) => ctor == c && args == a,
            _ => false,
        }
    }
}

/// The placeholder type of a lambda parameter written without one, until the checker fills it in.
pub const UNWRITTEN: u32 = u32::MAX;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Param {
    pub n: String,
    pub t: Type,
    /// A lambda parameter written without its type (`fn(x) => ...`): the checker fills in `t`,
    /// and the printer leaves it out again. Left out when false, so older code keeps its hash.
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub inferred: bool,
}

/// Equality ignores where it is.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Case {
    pub pat: Pat,
    pub body: Expr,
    /// The whole arm, on code being checked. Never stored.
    #[serde(skip)]
    pub span: Option<Span>,
}

impl PartialEq for Case {
    fn eq(&self, o: &Case) -> bool {
        self.pat == o.pat && self.body == o.body
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandleState {
    pub n: String,
    pub init: Box<Expr>,
    /// The state's type, when written (`with Users(seen: List<User> = [])`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub t: Option<Type>,
}

/// An operation clause of a handler (or its `return` clause, with op "return").
/// `names` are only for printing and are erased before hashing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HandleClause {
    pub op: String,
    pub names: Vec<String>,
    pub body: Expr,
}

/// Where a core node came from in the source. The core AST is hashed, so
/// positions are never serialized: they ride along beside the node, only on
/// the definitions of the patch being checked, for diagnostics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct NodeSpan {
    pub start: Pos,
    pub end: Option<Pos>,
    /// The operator of a binary expression.
    pub op: Option<Span>,
    /// The field name of a field access, or the bound name of a `let`.
    pub name: Option<Span>,
    /// This unit value is the `;` that ended a block's last expression.
    pub semi: bool,
    /// A match whose last arm ends with `,`.
    pub trailing_comma: bool,
    /// Lambda parameter names.
    pub params: Option<Vec<Span>>,
    /// A `let` or `expr;` statement: the span covers the whole statement.
    pub stmt: bool,
    /// The value of a `let` statement.
    pub value: Option<Span>,
    /// What a field is read from, the left side of an operator or its only one, or what stands
    /// between the parentheses of a call: with the parentheses around it. Of the first statement
    /// of a block: the block, with its braces.
    pub inner: Option<Span>,
    /// The definition that a path `link.expired` would name, were `link` not a local.
    pub hides: Option<Box<str>>,
}

impl NodeSpan {
    pub fn span(&self) -> Span {
        Span { start: self.start, end: self.end }
    }
}

/// Spans of a definition's signature, for diagnostics.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DeclSpans {
    pub name: Span,
    pub ret: Span,
    /// The `/ {..}` part, when the signature has one.
    pub eff: Option<Span>,
    /// Parameter names.
    pub params: Option<Vec<Span>>,
    /// Where each bare `Html` and `Attribute` ends that stands for one with any events.
    pub bare: Vec<Pos>,
}

/// A core expression: what it is, and (on code being checked) where it came from.
/// Serializes as the bare `ExprKind`; equality ignores the span.
#[derive(Debug, Clone)]
pub struct Expr {
    pub k: ExprKind,
    pub span: Option<Arc<NodeSpan>>,
}

impl Expr {
    pub fn new(k: ExprKind) -> Expr {
        Expr { k, span: None }
    }
    pub fn at(k: ExprKind, span: Option<Arc<NodeSpan>>) -> Expr {
        Expr { k, span }
    }
    /// A rebuilt node keeps the span of the one it replaces.
    pub fn keep(&self, k: ExprKind) -> Expr {
        Expr { k, span: self.span.clone() }
    }
}

impl From<ExprKind> for Expr {
    fn from(k: ExprKind) -> Expr {
        Expr::new(k)
    }
}

impl PartialEq for Expr {
    fn eq(&self, o: &Expr) -> bool {
        self.k == o.k
    }
}

impl Serialize for Expr {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        self.k.serialize(s)
    }
}

impl<'de> Deserialize<'de> for Expr {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Expr, D::Error> {
        ExprKind::deserialize(d).map(Expr::new)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "k")]
pub enum ExprKind {
    /// A number, text, boolean, or null for unit.
    #[serde(rename = "lit")]
    Lit {
        v: Value,
        /// Text written as `"""..."""`. Kept (and hashed) only so it prints back that way.
        #[serde(default, skip_serializing_if = "flag::skip")]
        raw: bool,
    },
    /// De Bruijn index, 0 = innermost binder.
    #[serde(rename = "local")]
    Local { i: u32 },
    /// Another definition, by hash. `d`: dictionaries for the callee's trait bounds.
    #[serde(rename = "ref")]
    Ref {
        h: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        d: Option<Vec<Expr>>,
    },
    /// Member i of this definition's own cycle.
    #[serde(rename = "cref")]
    CRef {
        i: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        d: Option<Vec<Expr>>,
    },
    /// Pending: a definition in the same patch, not hashed yet.
    #[serde(rename = "bref")]
    BRef {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        d: Option<Vec<Expr>>,
    },
    #[serde(rename = "builtin")]
    Builtin {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        d: Option<Vec<Expr>>,
    },
    #[serde(rename = "call")]
    Call {
        f: Box<Expr>,
        args: Vec<Expr>,
        /// Named impls written at the call.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        using: Option<Vec<Expr>>,
        /// Written as a pipe, `args[0] |> f(rest)`. It runs as the plain call; it is kept (and
        /// hashed) only so the code prints back the way it was written.
        #[serde(default, skip_serializing_if = "flag::skip")]
        pipe: bool,
    },
    /// Method m of the dictionary d (chosen by the checker).
    #[serde(rename = "method")]
    Method {
        #[serde(rename = "trait")]
        trait_: String,
        m: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        d: Option<Box<Expr>>,
    },
    /// Dictionary i of the enclosing definition's bounds.
    #[serde(rename = "dict")]
    Dict { i: u32 },
    /// The structural dictionary of a builtin trait at type ty.
    #[serde(rename = "derive")]
    Derive {
        #[serde(rename = "trait")]
        trait_: String,
        ty: Type,
        d: Vec<Expr>,
    },
    #[serde(rename = "lam")]
    Lam { params: Vec<Param>, body: Box<Expr> },
    #[serde(rename = "let")]
    Let {
        n: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        t: Option<Type>,
        value: Box<Expr>,
        body: Box<Expr>,
        /// Written as `let { a, b: c } = value;`: this let holds the value, and the next `fields`
        /// lets read one field each from it. Kept (and hashed) only so the code prints back that way.
        #[serde(default, skip_serializing_if = "flag::zero")]
        fields: u32,
    },
    #[serde(rename = "if")]
    If { c: Box<Expr>, t: Box<Expr>, e: Box<Expr> },
    #[serde(rename = "match")]
    Match {
        scrut: Box<Expr>,
        cases: Vec<Case>,
        /// Written as `let Some(x) = scrut else { .. }; rest`: the first case is the pattern and the
        /// rest of the block, the second `_` and the `else` block. Kept only to print back that way.
        #[serde(default, skip_serializing_if = "flag::skip")]
        let_else: bool,
    },
    /// A record of a type (by hash).
    #[serde(rename = "record")]
    Record {
        #[serde(rename = "type")]
        type_: String,
        fields: Vec<(String, Expr)>,
        /// Fields written in short form, `T { name }` for `T { name: name }`. Kept (and hashed)
        /// only so the code prints back that way.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        short: Vec<String>,
    },
    #[serde(rename = "field")]
    Field { e: Box<Expr>, name: String },
    /// `.done` or `.by.name`: a field path, a value of type `Field<r, a>` (the names, outermost first).
    #[serde(rename = "fieldpath")]
    FieldPath { names: Vec<String> },
    /// A constructor applied to arguments; `fn`: the constructor itself, as a function.
    #[serde(rename = "ctor")]
    Ctor {
        #[serde(rename = "type")]
        type_: String,
        ctor: String,
        args: Vec<Expr>,
        #[serde(rename = "fn", default, skip_serializing_if = "flag::skip")]
        as_fn: bool,
    },
    #[serde(rename = "list")]
    List { items: Vec<Expr> },
    #[serde(rename = "hole")]
    Hole { name: String },
    /// `e?`: unwrap Ok/Some, or return the Err/None from the enclosing function.
    #[serde(rename = "try")]
    Try { e: Box<Expr> },
    /// An operation of a local effect, as a function value.
    #[serde(rename = "op")]
    Op { eff: String, op: String },
    /// An origin declaration (a type hash), as a value of type Origin.
    #[serde(rename = "origin")]
    Origin { h: String },
    /// An asset declaration (a type hash), as a value of type Asset<kind>.
    #[serde(rename = "asset")]
    Asset { h: String },
    /// A signal declaration (a type hash), as a value of type Signal<a>.
    #[serde(rename = "signal")]
    Signal { h: String },
    /// The table made as `name`, in the rules of a table. They say it by that name, as effects do,
    /// and not by its hash: tables may point at each other, and none changes when another one does.
    #[serde(rename = "table")]
    Table { name: String },
    #[serde(rename = "handle")]
    Handle {
        eff: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        args: Option<Vec<Type>>,
        /// Boxed: few handlers have one, and every node is as large as the largest kind.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<Box<HandleState>>,
        body: Box<Expr>,
        ops: Vec<HandleClause>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ret: Option<Box<HandleClause>>,
    },
    /// `resume(v)` or `resume(v, newState)`.
    #[serde(rename = "resume")]
    Resume {
        v: Box<Expr>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        s: Option<Box<Expr>>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Label {
    Public,
    Personal,
    Secret,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct TermLabels {
    /// What each parameter is labelled in the signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<Option<Label>>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ret: Option<Label>,
    /// The labels written inside the function types of the signature, by where they are: `(1)(0)`
    /// for the first thing that parameter 1 takes, `(1)()` for what it gives back, and `()(0)` for
    /// what the function takes that this one gives back. `<0>` steps into a type's argument.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<BTreeMap<String, Label>>,
    /// The parameters that flow into the result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub flows: Option<Vec<u32>>,
    /// The parameters that it logs or publishes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sinks: Option<Vec<u32>>,
    /// The effect parameters whose effects may be performed after a call has ended, by functions
    /// that it was given and keeps (as `Response.stream` does): callers can't handle those.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<Vec<u32>>,
    /// The parameters that run under the definition's own handlers of built-in effects, each with
    /// the operations that those answer (`Db.put`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub under: Option<Vec<(u32, Vec<String>)>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Impl {
    #[serde(rename = "trait")]
    pub trait_: String,
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub named: bool,
}

/// A term definition (`kind` is "fn" or "test"). `body` is always a lambda.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TermDef {
    pub sig: Type,
    pub body: Expr,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tparams: Option<Vec<TParam>>,
    #[serde(rename = "impl", default, skip_serializing_if = "Option::is_none")]
    pub impl_: Option<Impl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<TermLabels>,
    /// Signature spans, on definitions of the patch being checked. Never stored.
    #[serde(skip)]
    pub spans: Option<Arc<DeclSpans>>,
}

/// The name people read for the one a type or table was made with (`TypeDef::name`,
/// `TableDef::name`): `User` for `User~2`, the second one made as `User` on a branch that had
/// renamed the first.
pub fn plain_name(made: &str) -> &str {
    match made.rsplit_once('~') {
        Some((name, nth)) if !nth.is_empty() && nth.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => made,
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TypeDef {
    /// The name the type was made with. It is part of what the type is, so two types with the
    /// same fields are two types, and it stays when the type is renamed.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<Vec<(String, Type)>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variants: Option<Vec<(String, Vec<Type>)>>,
    #[serde(rename = "trait", default, skip_serializing_if = "flag::skip")]
    pub trait_: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opaque: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub effect: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<BTreeMap<String, Label>>,
    /// `asset logo = "ui/logo.png"`: the file's bytes are in the code store by sha256.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<AssetMeta>,
    /// `signal approved: Bool`: what is sent with the signal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<Type>,
    /// `#[was("sku")] code: Text`: what fields were called before, newest first. Stored rows that
    /// have a field by such a name move by it. For a constructor it is what a value was before:
    /// `#[was("Open")] Paused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub was: Option<BTreeMap<String, Vec<String>>>,
    /// `#[default(0)] priority: Int`: what a field is in rows from before it was there, and in
    /// requests that leave it out. Each is plain data, as the JSON that the runtime writes for a
    /// value: it says no definition by its hash, so it stays the same whatever becomes of the types
    /// in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub defaults: Option<BTreeMap<String, Value>>,
}

impl TypeDef {
    /// The names of its constructors, in the order they are declared, if none of them takes an
    /// argument: each is a value, and there is no other. None for any other type, and for an
    /// opaque one, whose constructors are its own business.
    pub fn names(&self) -> Option<Vec<&str>> {
        let vs = self.variants.as_ref().filter(|vs| self.opaque.is_none() && !vs.is_empty())?;
        vs.iter().map(|(n, ts)| ts.is_empty().then_some(n.as_str())).collect()
    }
}

/// What a source asset is: its bytes' sha256 (hex), its kind (Image, Css, Js, Font or File),
/// its media type and size, and an image's width and height when its header says.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetMeta {
    pub sha256: String,
    pub kind: String,
    pub media: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Migration {
    pub from: Type,
    pub to: Type,
    pub up: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub down: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableDef {
    /// The name the table was made with. Its rows are kept under it, and `Db<name>` grants name
    /// the table by it, so it stays when the table is renamed.
    pub name: String,
    pub key: Type,
    pub row: Type,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Vec<Migration>>,
    /// Shape tags rows may carry that name the same shape as another tag here, written
    /// by `shadow store rehash` (old tag -> new tag): rows read through them unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aliases: Option<BTreeMap<String, String>>,
    /// `#[db.unique(.number)]` above the table: the rules its rows keep, each a value of type
    /// `TableRule<key, row>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<Expr>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LibDef {
    pub name: String,
    pub version: String,
    pub release: String,
    pub exports: BTreeMap<String, String>,
    pub allow: Vec<String>,
    pub publisher: String,
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub human: bool,
    #[serde(default, skip_serializing_if = "flag::skip")]
    pub require_human: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<BTreeMap<String, String>>,
    /// The tables that its exports use, its own and its dependencies': the name each was made
    /// with (`acme/accounts.users`), and its hash.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tables: Option<BTreeMap<String, String>>,
    /// The registry the release came from, where upgrades look first. A hint for fetching, not
    /// trust: the release's signature and its owner's key chain decide what may be installed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// A definition. Its content never changes once it has a hash, so all who hold it share it: a
/// large program is held once, and a clone costs nothing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum Def {
    #[serde(rename = "fn")]
    Fn(Arc<TermDef>),
    #[serde(rename = "test")]
    Test(Arc<TermDef>),
    #[serde(rename = "type")]
    Type(Arc<TypeDef>),
    #[serde(rename = "table")]
    Table(Arc<TableDef>),
    #[serde(rename = "lib")]
    Lib(Arc<LibDef>),
}

impl Def {
    /// The form to store it in, so that no version that would leave a part of it out reads it.
    pub fn form(&self) -> u32 {
        match self {
            Def::Table(t) if !t.rules.is_empty() => 2,
            Def::Type(t) if t.defaults.is_some() || t.was.is_some() && t.variants.is_some() => 3,
            _ => 1,
        }
    }

    pub fn as_term(&self) -> Option<&Arc<TermDef>> {
        match self {
            Def::Fn(t) | Def::Test(t) => Some(t),
            _ => None,
        }
    }

    pub fn as_type(&self) -> Option<&Arc<TypeDef>> {
        if let Def::Type(t) = self { Some(t) } else { None }
    }
}

/// The newest form of stored definitions that this version reads. A definition that says something
/// in a way older versions can't read, such as with a kind of expression of its own, is stored with
/// a higher `v` than the others ([`Def::form`]): they then refuse it as newer. The hash leaves `v`
/// out.
pub const DEF_FORM: u32 = 3;

/// What `defs/<hash>` holds: one definition, or the members of a cycle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum StoredDef {
    Members { v: u32, members: Vec<Def> },
    One { v: u32, def: Def },
}
