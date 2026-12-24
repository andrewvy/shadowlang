//! The surface AST: what the parser makes from text. It serializes to stable
//! JSON, which the corpus tests compare.

use serde::Serialize;
use shadow_core::error::{Pos, Span};

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k")]
pub enum SType {
    #[serde(rename = "name")]
    Name {
        name: String,
        args: Vec<SType>,
        pos: Pos,
        #[serde(skip_serializing_if = "Option::is_none")]
        end: Option<Pos>,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
    },
    #[serde(rename = "fn")]
    Fn {
        params: Vec<SType>,
        ret: Box<SType>,
        effects: Vec<SEffect>,
        pos: Pos,
        #[serde(skip_serializing_if = "Option::is_none")]
        end: Option<Pos>,
    },
    /// A set of effects as a type argument: `Setup<{Db, e}>`.
    #[serde(rename = "effects")]
    Effects {
        effects: Vec<SEffect>,
        pos: Pos,
        #[serde(skip_serializing_if = "Option::is_none")]
        end: Option<Pos>,
    },
}

impl SType {
    pub fn pos(&self) -> Pos {
        match self {
            SType::Name { pos, .. } | SType::Fn { pos, .. } | SType::Effects { pos, .. } => *pos,
        }
    }
    pub fn end(&self) -> Option<Pos> {
        match self {
            SType::Name { end, .. } | SType::Fn { end, .. } | SType::Effects { end, .. } => *end,
        }
    }
}

/// An effect in a set as written: `Db`, `Http<stripe>`, `Fail<Text>`, or a parameter.
#[derive(Debug, Clone, PartialEq)]
pub struct SEffect {
    /// All of it, as code is printed.
    pub text: String,
    /// What it has in brackets, read as types. An origin's address and `Db<library.*>` aren't.
    pub args: Vec<SType>,
    pub at: Span,
    /// Where its name is, without the brackets.
    pub name_at: Span,
}

impl SEffect {
    pub fn name(&self) -> &str {
        self.text.split('<').next().unwrap_or(&self.text)
    }
}

impl Serialize for SEffect {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&self.text)
    }
}

/// A type parameter as written: `a`, or `a: Show + Eq` with trait bounds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct STParam {
    pub name: String,
    pub bounds: Vec<String>,
    /// Where each bound is written.
    #[serde(skip)]
    pub bounds_at: Vec<Pos>,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum LitV {
    Num(i64),
    Text(String),
    Bool(bool),
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "p")]
pub enum SPat {
    #[serde(rename = "wild")]
    Wild,
    #[serde(rename = "bind")]
    Bind { name: String },
    #[serde(rename = "lit")]
    Lit {
        v: LitV,
        #[serde(skip)]
        at: Span,
    },
    #[serde(rename = "ctor")]
    Ctor { name: String, args: Vec<SPat>, pos: Pos },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k")]
pub enum SStmt {
    #[serde(rename = "let")]
    Let {
        name: String,
        #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
        ty: Option<SType>,
        value: SExpr,
        pos: Pos,
        #[serde(rename = "namePos", skip_serializing_if = "Option::is_none")]
        name_pos: Option<Pos>,
        #[serde(skip_serializing_if = "Option::is_none")]
        end: Option<Pos>,
    },
    /// `let Some(x) = value else { .. };`
    #[serde(rename = "letElse")]
    LetElse { pat: SPat, value: SExpr, els: Box<SExpr>, pos: Pos, end: Option<Pos> },
    /// `let { a, b: c } = value;`: (field, name bound, where the field is written).
    #[serde(rename = "letFields")]
    LetFields { fields: Vec<(String, String, Pos)>, value: SExpr, pos: Pos, end: Option<Pos> },
    #[serde(rename = "expr")]
    Expr {
        e: SExpr,
        #[serde(skip_serializing_if = "Option::is_none")]
        semi: Option<Pos>,
    },
}

/// A parameter of a function or lambda. `pos` is where its name starts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SParam {
    pub name: String,
    /// A lambda parameter written without `: Type`; `ty` is then a placeholder.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inferred: bool,
    #[serde(rename = "type")]
    pub ty: SType,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pos: Option<Pos>,
}

/// A value in the `#[..]` before a record's field, or before a constructor.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SAttribute {
    /// The name of either.
    pub field: String,
    pub value: SExpr,
}

/// A match arm. `start`/`end` cover the pattern through the trailing comma, if any.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SCase {
    pub pat: SPat,
    pub body: SExpr,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<Pos>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<Pos>,
}

/// A handler clause: `op(x, y) => body`, or `return(v) => body`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SClause {
    pub op: String,
    pub names: Vec<String>,
    pub body: SExpr,
    pub pos: Pos,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SHandleState {
    pub name: String,
    pub init: Box<SExpr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ty: Option<SType>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k")]
pub enum SExprKind {
    #[serde(rename = "int")]
    Int { v: i64 },
    #[serde(rename = "text")]
    Text {
        v: String,
        /// Written as `"""..."""`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        raw: bool,
    },
    #[serde(rename = "bool")]
    Bool { v: bool },
    #[serde(rename = "unit")]
    Unit,
    #[serde(rename = "path")]
    Path { parts: Vec<String> },
    #[serde(rename = "call")]
    Call {
        f: Box<SExpr>,
        args: Vec<SExpr>,
        #[serde(skip_serializing_if = "Option::is_none")]
        using: Option<Vec<SExpr>>,
        /// `args[0] |> f(rest)`.
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        pipe: bool,
    },
    #[serde(rename = "field")]
    Field { e: Box<SExpr>, name: String },
    /// `.done` or `.by.name`: a field path, a value of type `Field<r, a>`.
    #[serde(rename = "fieldpath")]
    FieldPath { names: Vec<String> },
    #[serde(rename = "binop")]
    Binop { op: String, l: Box<SExpr>, r: Box<SExpr> },
    #[serde(rename = "unop")]
    Unop { op: String, e: Box<SExpr> },
    #[serde(rename = "if")]
    If { c: Box<SExpr>, t: Box<SExpr>, e: Box<SExpr> },
    #[serde(rename = "block")]
    Block { stmts: Vec<SStmt>, result: Option<Box<SExpr>> },
    #[serde(rename = "match")]
    Match {
        scrut: Box<SExpr>,
        cases: Vec<SCase>,
        #[serde(rename = "trailingComma", skip_serializing_if = "Option::is_none")]
        trailing_comma: Option<bool>,
    },
    #[serde(rename = "lam")]
    Lam { params: Vec<SParam>, body: Box<SExpr> },
    #[serde(rename = "list")]
    List { items: Vec<SExpr> },
    /// `base`: `T { f: x, ..base }` copies the fields not written from `base`.
    #[serde(rename = "record")]
    Record {
        #[serde(rename = "typeName")]
        type_name: String,
        fields: Vec<(String, SExpr)>,
        #[serde(skip_serializing_if = "Option::is_none")]
        base: Option<Box<SExpr>>,
        /// Fields written as `name` alone, for `name: name`.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        short: Vec<String>,
    },
    #[serde(rename = "hole")]
    Hole { name: String },
    #[serde(rename = "try")]
    Try { e: Box<SExpr> },
    #[serde(rename = "handle")]
    Handle {
        body: Box<SExpr>,
        /// The effect handled, as written after `with`.
        eff: String,
        #[serde(rename = "effArgs")]
        eff_args: Vec<SType>,
        #[serde(rename = "effPos")]
        eff_pos: Pos,
        #[serde(skip_serializing_if = "Option::is_none")]
        state: Option<SHandleState>,
        clauses: Vec<SClause>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SExpr {
    #[serde(flatten)]
    pub kind: SExprKind,
    pub pos: Pos,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<Pos>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end: Option<Pos>,
    /// How many levels deep the code it stands for nests. The parser refuses more than
    /// [`MAX_LEVELS`], so what recurses over code never runs out of stack.
    #[serde(skip)]
    pub levels: usize,
    /// Where it stands with the parentheses around it, if there are any.
    #[serde(skip)]
    pub outer: Option<Span>,
    /// Where each part of a path stands, if it has more than one: `a.b` may go over two lines.
    #[serde(skip)]
    pub parts_at: Vec<Span>,
    /// The value of a field that is written without one: the `name` of `T { name }`.
    #[serde(skip)]
    pub short: bool,
}

/// The most levels that code may nest (S0109). A level is one to three levels of the JSON it is
/// stored as, and that has a limit of its own (`shadow_core::nested`).
pub const MAX_LEVELS: usize = 2000;

impl SExprKind {
    /// The levels this makes once resolved, or a few more.
    fn levels(&self) -> usize {
        fn most<'a>(es: impl IntoIterator<Item = &'a SExpr>) -> usize {
            es.into_iter().map(|e| e.levels).max().unwrap_or(0)
        }
        match self {
            SExprKind::Int { .. }
            | SExprKind::Text { .. }
            | SExprKind::Bool { .. }
            | SExprKind::Unit
            | SExprKind::FieldPath { .. }
            | SExprKind::Hole { .. } => 1,
            // `a.b.c` may be the field `c` of the field `b`.
            SExprKind::Path { parts } => parts.len(),
            SExprKind::Call { f, args, using, .. } => 1 + f.levels.max(most(args)).max(most(using.iter().flatten())),
            SExprKind::Field { e, .. } | SExprKind::Unop { e, .. } | SExprKind::Try { e } => 1 + e.levels,
            SExprKind::Binop { l, r, .. } => 1 + l.levels.max(r.levels),
            SExprKind::If { c, t, e } => 1 + most([&**c, &**t, &**e]),
            // Each statement holds the rest of its block.
            SExprKind::Block { stmts, result } => stmts.iter().rev().fold(result.as_ref().map_or(1, |r| r.levels), |rest, s| {
                1 + match s {
                    SStmt::Let { value, .. } | SStmt::Expr { e: value, .. } => rest.max(value.levels),
                    SStmt::LetElse { value, els, .. } => rest.max(value.levels).max(els.levels),
                    // One statement for the value, and one that reads each field.
                    SStmt::LetFields { fields, value, .. } => value.levels.max(fields.len() + rest.max(2)),
                }
            }),
            SExprKind::Match { scrut, cases, .. } => 1 + scrut.levels.max(most(cases.iter().map(|c| &c.body))),
            SExprKind::Lam { body, .. } => 1 + body.levels,
            SExprKind::List { items } => 1 + most(items),
            SExprKind::Record { fields, base, .. } => {
                let written = most(fields.iter().map(|(_, x)| x));
                // `T { f: x, ..base }` is `let b = base; T { f: x, g: b.g }`.
                1 + base.as_ref().map_or(written, |b| b.levels.max(1 + written.max(2)))
            }
            SExprKind::Handle { body, state, clauses, .. } => {
                1 + body.levels.max(most(state.as_ref().map(|s| &*s.init))).max(most(clauses.iter().map(|c| &c.body)))
            }
        }
    }
}

impl SExpr {
    pub fn new(kind: SExprKind, pos: Pos) -> SExpr {
        let levels = kind.levels();
        SExpr { kind, pos, start: None, end: None, levels, outer: None, parts_at: vec![], short: false }
    }
    pub fn with_end(mut self, end: Pos) -> SExpr {
        self.end = Some(end);
        self
    }
    pub fn with_start(mut self, start: Pos) -> SExpr {
        self.start = Some(start);
        self
    }
    /// Where the expression starts: `start` when known, else `pos`.
    pub fn first(&self) -> Pos {
        self.start.unwrap_or(self.pos)
    }
    /// From its first character to its last, with the parentheses around it.
    pub fn whole(&self) -> Span {
        self.outer.unwrap_or(Span { start: self.first(), end: self.end })
    }
    /// Where part `i` of a path stands, and all the parts before it.
    pub fn part_at(&self, i: usize) -> (Span, Span) {
        match (self.parts_at.first(), i.checked_sub(1).and_then(|b| self.parts_at.get(b)), self.parts_at.get(i)) {
            (Some(first), Some(before), Some(at)) => (Span { start: first.start, end: before.end }, *at),
            _ => (self.whole(), self.whole()),
        }
    }
}

/// A method signature in a trait, or a method with its body in an impl.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TraitMethodDecl {
    pub name: String,
    pub params: Vec<SParam>,
    pub ret: SType,
    pub effects: Vec<SEffect>,
    pub pos: Pos,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<SExpr>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TableFrom {
    #[serde(rename = "type")]
    pub ty: SType,
    pub up: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub down: Option<String>,
    pub pos: Pos,
}

fn is_false(b: &bool) -> bool {
    !*b
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k")]
pub enum Decl {
    #[serde(rename = "fn")]
    Fn {
        name: String,
        params: Vec<SParam>,
        ret: SType,
        effects: Vec<SEffect>,
        body: SExpr,
        pos: Pos,
        /// The `/ {..}` part of the signature, when present.
        #[serde(rename = "effSpan", skip_serializing_if = "Option::is_none")]
        eff_span: Option<Span>,
        #[serde(skip_serializing_if = "Option::is_none")]
        tparams: Option<Vec<STParam>>,
    },
    #[serde(rename = "type")]
    Type {
        name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        params: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        record: Option<Vec<(String, SType)>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        variants: Option<Vec<(String, Vec<SType>)>>,
        /// Where each of them is written, with what it holds.
        #[serde(skip)]
        variants_at: Vec<Span>,
        /// `opaque type T = ... for a, b`: the definitions that may see inside.
        #[serde(skip_serializing_if = "Option::is_none")]
        opaque: Option<Vec<String>>,
        /// `origin stripe = "https://api.stripe.com"`.
        #[serde(skip_serializing_if = "Option::is_none")]
        origin: Option<String>,
        /// `asset logo = "ui/logo.png"`: the file to read (relative to the source file), or
        /// `"sha256:<hex>"` for an asset already in the code store.
        #[serde(skip_serializing_if = "Option::is_none")]
        asset: Option<String>,
        /// `signal approved: Bool`.
        #[serde(skip_serializing_if = "Option::is_none")]
        signal: Option<SType>,
        /// `#[was("sku")] code: Text`: the attributes of a record's fields, or of constructors.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        attributes: Vec<SAttribute>,
        pos: Pos,
    },
    #[serde(rename = "test")]
    Test { name: String, body: SExpr, pos: Pos },
    #[serde(rename = "trait")]
    Trait {
        name: String,
        /// The implementing type's name, as in `trait Show<a>`. Empty for an effect.
        param: String,
        methods: Vec<TraitMethodDecl>,
        pos: Pos,
        #[serde(skip_serializing_if = "is_false")]
        effect: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        params: Option<Vec<String>>,
    },
    #[serde(rename = "impl")]
    Impl {
        name: String,
        named: bool,
        #[serde(rename = "trait")]
        trait_: String,
        /// Where the trait's name is.
        #[serde(skip)]
        trait_at: Pos,
        head: SType,
        #[serde(skip_serializing_if = "Option::is_none")]
        tparams: Option<Vec<STParam>>,
        methods: Vec<TraitMethodDecl>,
        pos: Pos,
    },
    #[serde(rename = "table")]
    Table {
        name: String,
        #[serde(rename = "type")]
        ty: SType,
        from: Vec<TableFrom>,
        /// `#[db.unique(.number)]` above it: the rules its rows keep.
        #[serde(skip_serializing_if = "Vec::is_empty")]
        rules: Vec<SExpr>,
        pos: Pos,
    },
}

impl Decl {
    pub fn name(&self) -> &str {
        match self {
            Decl::Fn { name, .. }
            | Decl::Type { name, .. }
            | Decl::Test { name, .. }
            | Decl::Trait { name, .. }
            | Decl::Impl { name, .. }
            | Decl::Table { name, .. } => name,
        }
    }
    pub fn pos(&self) -> Pos {
        match self {
            Decl::Fn { pos, .. }
            | Decl::Type { pos, .. }
            | Decl::Test { pos, .. }
            | Decl::Trait { pos, .. }
            | Decl::Impl { pos, .. }
            | Decl::Table { pos, .. } => *pos,
        }
    }
}

/// A written type as text again, for effect atoms with type arguments (`Fail<List<Text>>`).
pub fn s_type_text(t: &SType) -> String {
    let set = |effects: &[SEffect]| format!("{{{}}}", effects.iter().map(|e| e.text.as_str()).collect::<Vec<_>>().join(", "));
    match t {
        SType::Fn { params, ret, effects, .. } => {
            let ps: Vec<String> = params.iter().map(s_type_text).collect();
            let eff = if effects.is_empty() { String::new() } else { format!(" / {}", set(effects)) };
            format!("fn({}) -> {}{eff}", ps.join(", "), s_type_text(ret))
        }
        SType::Name { name, args, .. } => {
            if args.is_empty() {
                name.clone()
            } else {
                let a: Vec<String> = args.iter().map(s_type_text).collect();
                format!("{name}<{}>", a.join(", "))
            }
        }
        SType::Effects { effects, .. } => set(effects),
    }
}

/// What a `///` block documents.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum DocTarget {
    /// A definition: a function, type, test, trait, effect, impl or table.
    Def { name: String },
    /// A record field, a variant, or an operation or method of an effect or trait.
    Member { name: String, member: String },
    /// A namespace page, written as `doc List`.
    Page { name: String },
    /// A guide: a Markdown file (`docs/intro.md` is the guide `intro`).
    Guide { name: String },
}

impl DocTarget {
    /// The definition, namespace or guide that it is about.
    pub fn name(&self) -> &str {
        match self {
            DocTarget::Def { name } | DocTarget::Member { name, .. } | DocTarget::Page { name } | DocTarget::Guide { name } => name,
        }
    }
}

/// A `///` block as written: its text with the `///` taken off, and where it starts.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SourceDoc {
    pub target: DocTarget,
    pub text: String,
    pub pos: Pos,
}

/// One name a `use` line brings into a file: `use ui.{page}` writes `ui.page` as `page`, and
/// `use std.List` writes `std.List.take` as `List.take`. Imports are syntax only: names are
/// resolved to hashes before anything is stored, so an import never changes a hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Import {
    /// The name the file writes: `page`, `List`, or the name after `as`.
    pub short: String,
    /// The name it stands for: `ui.page`, `std.List`.
    pub full: String,
    pub pos: Pos,
}

/// A parsed source file.
#[derive(Debug, Clone, Default)]
pub struct ParsedFile {
    pub decls: Vec<Decl>,
    pub docs: Vec<SourceDoc>,
    pub imports: Vec<Import>,
    /// The declarations written `pub`.
    pub public: Vec<String>,
    /// Where each definition stands, and each `doc Name`, in the order of the file: from its first
    /// token, which may be of an attribute, to its last.
    pub places: Vec<(DocTarget, Span)>,
    /// Where a `//` was probably to divide, as in `n // 2`, each with the definition it is in.
    pub divided: Vec<(String, Pos)>,
}
