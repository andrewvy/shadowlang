//! Name resolution: surface AST -> hash-linked core AST.
//!
//! Locals become de Bruijn indices, top-level names become hashes (or "bref"
//! placeholders for definitions in the same patch), and builtins stay builtins.
//! After this step names are gone from the code itself; they live only in
//! namespaces. Core nodes carry their source spans beside them (never hashed),
//! for the typechecker's diagnostics.

use crate::attributes::{self, Members};
use crate::core::{
    builtin_ctor, builtin_typedef, eff_param, eff_param_index, effect_info, effect_params, is_builtin_type, is_builtin_typedef, is_eff_param, local_eff,
    normalize_origin, option_ctor, rules_as_term, stored_builtin, subst_params, table_of, tables, typedef_key, wrappable_ops, written_as_json,
};
use crate::kept::{Kept, unkept, why_not_sent};
use crate::surface::{Decl, LitV, SEffect, SExpr, SExprKind, SPat, SStmt, STParam, SType, TraitMethodDecl, s_type_text};
use crate::typecheck::each_set;
use serde_json::{Map, Value, json};
use shadow_core::ast::{
    Case, DeclSpans, Expr, ExprKind, HandleClause, HandleState, Impl, Label, NodeSpan, Param, Pat, TParam, TermDef, TermLabels, Type, TypeDef,
};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Pos, ShadowError, Span};
use shadow_core::hash::utf16_cmp;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use unknown::{Called, unknown_record, unknown_type};

mod unknown;

pub type RResult<T> = Result<T, Box<ShadowError>>;

/// What a patch can see: its namespace plus the definitions it declares.
pub trait NameCtx {
    /// A term name visible to this patch: a hash in the namespace, or a pending definition.
    fn term(&self, name: &str) -> Option<Expr>;
    /// A type name -> type hash.
    fn type_(&self, name: &str) -> Option<String>;
    /// All constructors with this name (bare "Circle" or qualified "Shape.Circle"): (type, ctor).
    fn ctors(&self, name: &str) -> Vec<(String, String)>;
    /// Every visible name, for "did you mean" suggestions.
    fn all_names(&self) -> Vec<String>;
    /// The type of the function that has this name, as text.
    fn signature(&self, _name: &str) -> Option<String> {
        None
    }
    /// How many type parameters a user type takes.
    fn type_arity(&self, _h: &str) -> Option<usize> {
        None
    }
    /// The declaration of a type (or trait) hash in scope.
    fn type_def(&self, _h: &str) -> Option<Arc<TypeDef>> {
        None
    }
    /// The table with this name, as the name it was made with (which is how effects name it).
    fn table(&self, _name: &str) -> Option<String> {
        None
    }
    /// The full names a name could mean when the file's imports make it ambiguous (a builtin is
    /// listed as `builtin.<name>`), or None when it means one thing or nothing.
    fn ambiguous(&self, _name: &str) -> Option<Vec<String>> {
        None
    }
    /// Does `name` stand for what this patch is just declaring as `full`?
    fn stands_for(&self, name: &str, full: &str) -> bool {
        name == full
    }
    /// Is this name a pinned library's alias (`std`)? A library is not a value, so `std.x` where
    /// std has no `x` is an unknown name, not field `x` of the library.
    fn is_library(&self, _name: &str) -> bool {
        false
    }
}

/// S0913: a short name that a `use` line makes mean two things.
fn ambiguous_err(ctx: &dyn NameCtx, name: &str, pos: Pos) -> Option<Box<ShadowError>> {
    let cands = ctx.ambiguous(name)?;
    let span = Span::new(pos, Pos::new(pos.line, pos.col + jlen(name)));
    Some(rerr(
        format!("`{name}` is ambiguous: it could be {}", cands.iter().map(|c| format!("`{c}`")).collect::<Vec<_>>().join(" or ")),
        pos,
        DiagParts::default()
            .id("S0913")
            .span(span)
            .label("this file's imports give this name two meanings")
            .help(cands.iter().map(|c| Help::fix(format!("write `{c}`"), vec![Edit { span, text: c.clone() }], Applicability::Maybe)).collect()),
    ))
}

// ---------- small helpers ----------

/// Length in UTF-16 code units, as JavaScript counts columns.
pub fn jlen(s: &str) -> u32 {
    s.encode_utf16().count() as u32
}

pub fn js_cmp(a: &str, b: &str) -> Ordering {
    utf16_cmp(a, b)
}

fn err(code: &str, msg: impl Into<String>, pos: Option<Pos>, detail: Map<String, Value>, parts: DiagParts) -> Box<ShadowError> {
    Box::new(ShadowError::new(code, msg, pos, detail, parts))
}

fn rerr(msg: impl Into<String>, pos: Pos, parts: DiagParts) -> Box<ShadowError> {
    err("resolve", msg, Some(pos), Map::new(), parts)
}

fn detail(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.clone())).collect()
}

pub(crate) fn sp(e: &SExpr) -> Span {
    Span { start: e.start.unwrap_or(e.pos), end: e.end }
}

fn name_span(p: Option<Pos>, name: &str) -> Option<Span> {
    p.map(|p| Span::new(p, Pos::new(p.line, p.col + jlen(name))))
}

fn st_span(t: &SType) -> Span {
    Span { start: t.pos(), end: t.end() }
}

fn node(start: Pos, end: Option<Pos>) -> NodeSpan {
    NodeSpan { start, end, ..Default::default() }
}

fn with_span(mut e: Expr, s: NodeSpan) -> Expr {
    e.span = Some(Arc::new(s));
    e
}

fn tick_list(xs: impl IntoIterator<Item = impl AsRef<str>>) -> String {
    xs.into_iter().map(|x| format!("`{}`", x.as_ref())).collect::<Vec<_>>().join(", ")
}

fn starts_lower(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_lowercase())
}

/// Whether a name in a set of effects is an effect parameter, `e`. A name with a dot is not: it is
/// an effect declared in a module or a library, `mail.Post`.
fn is_effect_parameter(e: &str) -> bool {
    starts_lower(e) && !e.contains('.')
}

fn starts_upper(s: &str) -> bool {
    s.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
}

/// `^([A-Z][A-Za-z]*)<(.*)>$`: an indexed effect such as `Db<links>`.
fn indexed(e: &str) -> Option<(&str, &str)> {
    if !starts_upper(e) || !e.ends_with('>') {
        return None;
    }
    let lt = e.find('<')?;
    if !e[..lt].bytes().all(|b| b.is_ascii_alphabetic()) || e[..lt].contains('\n') {
        return None;
    }
    let inner = &e[lt + 1..e.len() - 1];
    if lt + 1 > e.len() - 1 || inner.contains('\n') {
        return None;
    }
    Some((&e[..lt], inner))
}

fn is_effect_name(name: &str) -> bool {
    crate::core::effect_info(name).is_some() && !name.contains('<')
}

/// The libraries of the Shadowlang project that are released, by the name `shadow lib add` gives them.
const LIBRARIES: [&str; 17] = [
    "accounts",
    "ai",
    "anthropic",
    "assets",
    "css",
    "db",
    "email",
    "format",
    "highlight",
    "markdown",
    "parts",
    "passkeys",
    "postmark",
    "resend",
    "stripe",
    "tzdata",
    "ui",
];

/// How to get `db.where`, where `here` has no name that starts with `db.`.
pub fn from_library<'n>(name: &str, mut here: impl Iterator<Item = &'n String>) -> Option<Help> {
    let (alias, _) = name.split_once('.')?;
    if !LIBRARIES.contains(&alias) || here.any(|n| n.split('.').next() == Some(alias)) {
        return None;
    }
    Some(Help::msg(format!("if it is from the library shadowlang/{alias}, add that first: `shadow lib add shadowlang/{alias}`")))
}

/// How many letters are missing, added or changed, or swapped with the next one.
pub(crate) fn edit_distance(a: &[u16], b: &[u16]) -> usize {
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    d[0] = (0..=b.len()).collect();
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                d[i][j] = d[i][j].min(d[i - 2][j - 2] + 1);
            }
        }
    }
    d[a.len()][b.len()]
}

/// How far a word is from the one that was meant, or None if it is another word: `cat` is no slip
/// for `dog`, and `Page` none for `Pair`.
fn slips(word: &str, meant: &str) -> Option<usize> {
    let (a, b): (Vec<u16>, Vec<u16>) = (word.encode_utf16().collect(), meant.encode_utf16().collect());
    let most = match a.len() {
        0 | 1 => 0,
        2..=5 => 1,
        6..=8 => 2,
        n => n / 3,
    };
    let unfinished = b.starts_with(&a) && b.len() - a.len() <= a.len().min(2);
    let d = edit_distance(&a, &b);
    (d <= most || unfinished).then_some(d)
}

/// Up to three close matches for a name, best first.
pub fn suggest(name: &str, candidates: &[String]) -> Vec<String> {
    let name = name.to_lowercase();
    let parts: Vec<&str> = name.split('.').collect();
    let far = |c: &String| {
        let c = c.to_lowercase();
        let its: Vec<&str> = c.split('.').collect();
        match () {
            () if its.len() == parts.len() => parts.iter().zip(&its).map(|(a, b)| slips(a, b)).sum::<Option<usize>>().map(|d| 2 * d),
            // `Int.min` for `min`: nearer than a name with a slip.
            () if parts.len() == 1 && its.last() == parts.first() => Some(1),
            () => slips(&name, &c).map(|d| 2 * d),
        }
    };
    let mut scored: Vec<(usize, &String)> = candidates.iter().filter_map(|c| Some((far(c)?, c))).collect();
    scored.sort_by_key(|(d, _)| *d);
    scored.into_iter().take(3).map(|(_, c)| c.clone()).collect()
}

fn lit_value(v: &LitV) -> Value {
    match v {
        LitV::Num(n) => Value::from(*n),
        LitV::Text(t) => Value::String(t.clone()),
        LitV::Bool(b) => Value::Bool(*b),
    }
}

fn binop_name(op: &str) -> String {
    op.to_string()
}

fn sort_by_name<T>(v: &mut [(String, T)]) {
    v.sort_by(|a, b| js_cmp(&a.0, &b.0));
}

// ---------- types, traits and effects ----------

/// What `builtin.Result` names: `Result`, also where the program has a `Result` of its own.
fn builtin_named(name: &str) -> Option<&str> {
    name.strip_prefix("builtin.").filter(|b| *b == "Never" || is_builtin_type(b) || builtin_key(b, true).is_some())
}

/// The key of the language's own type, trait or effect `name`. `said`: `builtin.` stands before it.
/// That is how code shows a type which it was stored with and which has another name by now.
fn builtin_key(name: &str, said: bool) -> Option<&str> {
    typedef_key(name).or_else(|| (said && is_builtin_typedef(name)).then_some(name))
}

/// The type, trait or effect that a name stands for: its hash, or a builtin's name.
pub fn type_named(ctx: &dyn NameCtx, name: &str) -> Option<String> {
    let key = match builtin_named(name) {
        Some(b) => builtin_key(b, true),
        None => return ctx.type_(name).or_else(|| builtin_key(name, false).map(str::to_string)),
    };
    key.map(str::to_string)
}

/// A trait's declaration by key: a user trait's hash or a builtin name.
fn trait_def_of(ctx: &dyn NameCtx, key: &str) -> Option<Arc<TypeDef>> {
    match builtin_typedef(key) {
        Some(td) => Some(td.clone()),
        None => ctx.type_def(key),
    }
}

/// The key of the trait or the effect with this name: the program's own, or else the language's.
/// Something else that the program calls so, such as a type `Order`, doesn't hide it.
fn key_of_kind(ctx: &dyn NameCtx, name: &str, kind: fn(&TypeDef) -> bool) -> Option<String> {
    let own = ctx.type_(name).filter(|h| ctx.type_def(h).is_some_and(|t| kind(&t)));
    own.or_else(|| {
        let name = name.strip_prefix("builtin.").unwrap_or(name);
        builtin_typedef(name).filter(|t| kind(t)).map(|_| name.to_string())
    })
}

/// The key of the trait with this name, or None if the name is not a trait.
fn trait_key_of(ctx: &dyn NameCtx, name: &str) -> Option<String> {
    key_of_kind(ctx, name, |t| t.trait_)
}

/// What an impl is for: its trait, and the type as written. None where a name is unknown.
pub fn impl_for(d: &Decl, ctx: &dyn NameCtx) -> Option<(String, Type)> {
    let Decl::Impl { trait_, head, tparams, .. } = d else { return None };
    let tparams = tparam_kinds(tparams.as_deref().unwrap_or_default(), &[head], &[], Some(ctx)).ok()?;
    let names: Vec<String> = tparams.into_iter().map(|p| p.n).collect();
    Some((trait_key_of(ctx, trait_)?, resolve_type(head, ctx, None, &names).ok()?))
}

/// Resolve a trait name, or fail with S0320.
fn trait_key(ctx: &dyn NameCtx, name: &str, pos: Pos) -> RResult<String> {
    if let Some(k) = trait_key_of(ctx, name) {
        return Ok(k);
    }
    let mut traits: Vec<String> = ctx.all_names().into_iter().filter(|n| trait_key_of(ctx, n).is_some()).collect();
    traits.extend(tables().typedefs.iter().filter(|(_, t)| t.trait_).map(|(n, _)| n.clone()));
    let s = suggest(name, &traits);
    let is_type = type_named(ctx, name).is_some() || is_builtin_type(name);
    let span = name_span(Some(pos), name).expect("span");
    Err(err(
        "resolve",
        if is_type { format!("`{name}` is a type, not a trait") } else { format!("unknown trait `{name}`") },
        Some(pos),
        detail(&[("name", json!(name))]),
        DiagParts::default()
            .id("S0320")
            .span(span)
            .label(if is_type { "a type, not a trait" } else { "not found on this branch" })
            .help(if s.is_empty() {
                vec![]
            } else {
                vec![Help::fix(format!("a trait with a similar name exists: `{}`", s[0]), vec![Edit { span, text: s[0].clone() }], Applicability::Maybe)]
            })
            .notes(vec![format!("traits on this branch: {}", tick_list(&traits))]),
    ))
}

/// A local effect's declaration by key: a user effect's hash or a builtin name (Fail).
pub fn effect_def_of(ctx: &dyn NameCtx, h: &str) -> Option<Arc<TypeDef>> {
    let td = match builtin_typedef(h) {
        Some(t) => Some(t.clone()),
        None => ctx.type_def(h),
    };
    td.filter(|t| t.effect)
}

/// The key of the local effect with this name, or None.
fn effect_key_of(ctx: &dyn NameCtx, name: &str) -> Option<String> {
    key_of_kind(ctx, name, |t| t.effect)
}

/// Canonical order of an effect set: granted effects by name, then parameters by position.
pub fn sort_effects(eff: &mut [String]) {
    eff.sort_by(|a, b| {
        let pa = a.starts_with('$') || a.starts_with('?');
        let pb = b.starts_with('$') || b.starts_with('?');
        if pa != pb {
            return if pa { Ordering::Greater } else { Ordering::Less };
        }
        js_cmp(a, b)
    });
}

fn dedup_keep_order(v: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    v.into_iter().filter(|x| seen.insert(x.clone())).collect()
}

/// The function of the language with this name.
fn builtin_function(name: &str) -> Option<ExprKind> {
    Some(ExprKind::Builtin { name: stored_builtin(name)?.into(), d: None })
}

/// The function or constructor of the language with this name.
fn builtin_value(name: &str) -> Option<ExprKind> {
    builtin_function(name).or_else(|| {
        let (type_, ctor) = builtin_ctor(name)?;
        Some(ExprKind::Ctor { type_, ctor, args: vec![], as_fn: false })
    })
}

/// What `name` stands for as a value here, with no locals around. None for a name of nothing, and
/// for one of something with a field.
pub(crate) fn value_named(ctx: &dyn NameCtx, name: &str) -> Option<ExprKind> {
    let parts: Vec<String> = name.split('.').map(str::to_string).collect();
    let (e, used) = Resolver::new(ctx).head(&parts, &[], Pos::new(0, 0), None).ok()??;
    (used == parts.len()).then_some(e.k)
}

/// The methods of a trait, the operations of an effect or the constructors of a type: what code
/// names after it, as `Show.show`.
pub fn members(t: &TypeDef) -> Vec<&str> {
    let ops = t.record.iter().flatten().filter(|_| t.trait_ || t.effect).map(|(m, _)| m);
    ops.chain(t.variants.iter().flatten().map(|(c, _)| c)).map(String::as_str).collect()
}

/// Does code that says `Show.show` mean the member `show` of `h`, which is called `Show` here?
pub fn means_member(ctx: &dyn NameCtx, name: &str, h: &str, member: &str) -> bool {
    let (of, m) = match value_named(ctx, &format!("{name}.{member}")) {
        Some(ExprKind::Method { trait_, m, .. }) => (trait_, m),
        Some(ExprKind::Op { eff, op }) => (eff, op),
        Some(ExprKind::Ctor { type_, ctor, .. }) => (type_, ctor),
        _ => return false,
    };
    of == h && m == member
}

/// The resolver for one declaration: the context, and the type parameters in scope.
pub struct Resolver<'a> {
    ctx: &'a dyn NameCtx,
    /// Type parameters of the definition being resolved, for annotations inside its body.
    pub tnames: Vec<String>,
    /// True while resolving an operation clause's body, where `resume` is allowed.
    in_clause: bool,
}

/// The type being declared, for self-references: its name and parameters.
type SelfTy<'s> = Option<(&'s str, &'s [TParam])>;

/// Is this a type here as it is written, without type arguments? A trait, an effect and what is
/// named like a value are none.
fn is_type(ctx: &dyn NameCtx, name: &str, params: &[String]) -> bool {
    if name != "Never" && !params.iter().any(|p| p == name) && !is_builtin_type(name) {
        let h = ctx.type_(name).or_else(|| builtin_key(name, false).map(str::to_string));
        let Some(t) = h.and_then(|h| builtin_typedef(&h).cloned().or_else(|| ctx.type_def(&h))) else { return false };
        if t.trait_ || t.effect || t.origin.is_some() || t.asset.is_some() || t.signal.is_some() {
            return false;
        }
    }
    let alone = SType::Name { name: name.into(), args: vec![], pos: Pos::new(1, 1), end: None, label: None };
    resolve_type(&alone, ctx, None, params).is_ok()
}

/// The constructors that a value is known by whatever its type is: a job whose function answers
/// `Err` has failed, and a page for `None` is not found.
const KNOWN: [&str; 4] = ["Some", "None", "Ok", "Err"];

/// Refuse a type whose constructors read as something else. `was`: what the type is so far, since
/// one that an older build let through stays.
pub fn check_constructors(d: &Decl, was: Option<&TypeDef>, ctx: &dyn NameCtx) -> RResult<()> {
    let Decl::Type { name, params, variants: Some(variants), variants_at, .. } = d else { return Ok(()) };
    let (params, called) = (params.as_deref().unwrap_or_default(), name.rsplit('.').next().unwrap_or(name));
    let had = |c: &str| was.is_some_and(|t| t.variants.iter().flatten().any(|(x, _)| x == c));
    for ((c, args), &whole) in variants.iter().zip(variants_at).filter(|((c, _), _)| !had(c)) {
        let at = whole.start;
        let span = Span::new(at, Pos::new(at.line, at.col + jlen(c)));
        let refused = |id: &str, text: String, label: String, help: Vec<Help>| {
            let parts = DiagParts::default().id(id).span(span).label(label).help(help);
            Err(rerr(text, at, parts))
        };
        if variants.len() == 1 && args.is_empty() && c != called && is_type(ctx, c, params) {
            let shown = if params.is_empty() { name.clone() } else { format!("{name}<{}>", params.join(", ")) };
            let own = format!("or make it a type of its own, with a constructor: `type {shown} = {called}({c})`");
            let help = vec![
                Help::msg(format!("write `{c}` itself where it is used")),
                Help::fix(own, vec![Edit { span: whole, text: format!("{called}({c})") }], Applicability::Maybe),
                Help::msg("or, for a constructor without anything in it, pick a name that no type has"),
            ];
            return refused("S0102", "a type has no second name".into(), format!("this would be a constructor called `{c}`"), help);
        }
        if KNOWN.contains(&c.as_str()) {
            let theirs = match c.as_str() {
                "Some" | "None" => "`Option<T>` for a `T` that may be missing",
                _ => "`Result<T, E>` for a `T` or an error",
            };
            let text = format!("the type `{name}` can't have a constructor `{c}`: that is always the language's own");
            return refused("S0206", text, "this name".into(), vec![Help::msg(format!("pick another name, or use {theirs}"))]);
        }
        if !c.starts_with(char::is_uppercase) {
            // No fix to apply: with only the type changed, a pattern `red` would match every value.
            let help = Help::msg(format!("call it `{}`, here and where it is used", crate::lint::upper_camel(c)));
            return refused(
                "S0206",
                format!("the constructor `{c}` needs a capital letter"),
                format!("in a pattern, `{c}` is a name for any value"),
                vec![help],
            );
        }
    }
    Ok(())
}

/// Resolve a written type. `params` are the type parameters in scope; they become
/// `param` types by position, and lowercase names in effect sets become effect parameters.
pub fn resolve_type(st: &SType, ctx: &dyn NameCtx, self_ty: SelfTy, params: &[String]) -> RResult<Type> {
    let (name, args, pos) = match st {
        SType::Fn { params: ps, ret, effects, .. } => {
            return Ok(Type::Fn {
                params: ps.iter().map(|p| resolve_type(p, ctx, self_ty, params)).collect::<RResult<_>>()?,
                ret: Box::new(resolve_type(ret, ctx, self_ty, params)?),
                eff: resolve_effects(effects, params, self_ty, ctx)?,
            });
        }
        SType::Effects { pos, .. } => return Err(effects_not_type(st, *pos)),
        SType::Name { name, args, pos, .. } => (name.as_str(), args, *pos),
    };
    if let Some(pi) = params.iter().position(|p| p == name) {
        if !args.is_empty() {
            return Err(rerr(
                format!("type parameter `{name}` takes no type arguments"),
                pos,
                DiagParts::default()
                    .id("S0311")
                    .span(st_span(st))
                    .label("a type parameter stands for a whole type")
                    .note("higher-kinded type parameters (a parameter applied to arguments, as in `f<a>`) are not supported"),
            ));
        }
        return Ok(Type::Param { i: pi as u32 });
    }
    // Written `builtin.Html`, a name is never the program's own.
    let (name, builtin) = builtin_named(name).map_or((name, false), |b| (b, true));
    let own = || if builtin { None } else { ctx.type_(name) };
    // `named`: what the type calls its parameters, if it has more than one.
    let arity_of = |n: usize, named: &[String]| -> RResult<()> {
        if args.len() == n {
            return Ok(());
        }
        let params = if n > 1 && named.len() == n { named.join(", ").to_uppercase() } else { "T".into() };
        let mut d = DiagParts::default().id("S0302").span(st_span(st)).label(match n {
            0 => "no type arguments here".into(),
            _ => format!("write `{name}<{params}>`"),
        });
        // `Result<Int>`, as in languages where every error has the same type.
        if name == "Result" && args.len() == 1 {
            let say = "say what the errors are too, as in `Result<Int, Text>`";
            let after = |at| Help::fix(say, vec![Edit { span: Span::at(at), text: ", Text".into() }], Applicability::Maybe);
            d = d.help(vec![st_span(&args[0]).end.map_or_else(|| Help::msg(say), after)]);
        }
        Err(rerr(format!("`{name}` takes {n} type argument{}, found {}", if n == 1 { "" } else { "s" }, args.len()), pos, d))
    };
    let arity = |n: usize| arity_of(n, &[]);
    // `effects`: which of the type's parameters stand for effects.
    let resolve_args = |effects: &[bool]| {
        let one = |(i, a): (usize, &SType)| match (a, effects.get(i)) {
            (SType::Effects { effects, .. }, Some(true)) => Ok(Type::of_effects(resolve_effects(effects, params, self_ty, ctx)?)),
            (_, Some(true)) => Err(type_not_effects(a, name, params)),
            _ => resolve_type(a, ctx, self_ty, params),
        };
        args.iter().enumerate().map(one).collect::<RResult<Vec<_>>>()
    };
    if name == "Never" && args.is_empty() && own().is_none() {
        return Ok(Type::Never);
    }
    // Bare `Html` / `Attribute` outside a function's signature: markup with no events.
    if MSG_TYPES.contains(&name) && args.is_empty() && own().is_none() {
        return Ok(Type::Named { h: name.to_string(), args: Some(vec![Type::Never]) });
    }
    // Bare `Router` / `Route`: routes that need no guard's value, `Router<Unit>`.
    if CTX_TYPES.contains(&name) && args.is_empty() && own().is_none() {
        return Ok(Type::Named { h: name.to_string(), args: Some(vec![Type::Unit]) });
    }
    if is_builtin_type(name) {
        if name == "List" || name == "Option" {
            arity(1)?;
            let a = Box::new(resolve_type(&args[0], ctx, self_ty, params)?);
            return Ok(if name == "List" { Type::List { a } } else { Type::Option { a } });
        }
        arity(0)?;
        return Ok(match name {
            "Int" => Type::Int,
            "Text" => Type::Text,
            "Bool" => Type::Bool,
            "Unit" => Type::Unit,
            "Request" => Type::Request,
            "Response" => Type::Response,
            _ => Type::Json,
        });
    }
    if let Some((_, self_params)) = self_ty.filter(|(own, _)| !builtin && ctx.stands_for(name, own)) {
        arity(self_params.len())?;
        let effects: Vec<bool> = self_params.iter().map(|p| p.eff).collect();
        return Ok(if args.is_empty() { Type::SelfRef { args: None } } else { Type::SelfRef { args: Some(resolve_args(&effects)?) } });
    }
    if !builtin && let Some(e) = ambiguous_err(ctx, name, pos) {
        return Err(e);
    }
    let h = own().or_else(|| builtin_key(name, builtin).map(str::to_string));
    if h.as_ref().map_or_else(|| effect_info(name).is_some(), |h| effect_def_of(ctx, h).is_some()) {
        return Err(err(
            "resolve",
            format!("`{name}` is an effect, not a type"),
            Some(pos),
            detail(&[("name", json!(name))]),
            DiagParts::default()
                .id("S0330")
                .span(st_span(st))
                .label("an effect goes in `/ {..}`")
                .note("a function that may perform it says so after its return type, as in `fn parse(t: Text): Int / {Fail<Text>}`"),
        ));
    }
    if let Some(h) = &h {
        // `Table<k, r, {e}>`: the effects of the functions that work on it, `{Db}` if not written.
        if h == "Table" && args.len() == 3 {
            let mut all = resolve_args(&[false, false, true])?;
            let eff = all.pop().and_then(|t| t.as_effects().map(<[String]>::to_vec)).unwrap_or_default();
            let row = all.pop().unwrap_or(Type::Unit);
            return Ok(table_of(all.pop().unwrap_or(Type::Unit), row, eff));
        }
        let td = builtin_typedef(h).cloned().or_else(|| ctx.type_def(h));
        if let Some(e) = td.as_ref().and_then(|td| unknown::not_a_type(ctx, name, td, args.is_empty(), st_span(st))) {
            return Err(e);
        }
        let effects = td.as_ref().map_or_else(|| vec![false; ctx.type_arity(h).unwrap_or(0)], |td| effect_params(td));
        let named = td.as_ref().and_then(|td| td.params.clone()).unwrap_or_default();
        arity_of(effects.len(), &named)?;
        return Ok(if args.is_empty() { Type::Named { h: h.clone(), args: None } } else { Type::Named { h: h.clone(), args: Some(resolve_args(&effects)?) } });
    }
    // Of `Nope<Text>`, only `Nope` is unknown.
    let span = if args.is_empty() { st_span(st) } else { Span::new(pos, Pos::new(pos.line, pos.col + jlen(name))) };
    if ctx.table(name).is_some() {
        return Err(unknown::table_as_a_type(name, span));
    }
    Err(unknown_type(ctx, name, args.len(), span).unwrap_or_else(|| {
        err(
            "resolve",
            format!("unknown type parameter `{name}`"),
            Some(pos),
            detail(&[("name", json!(name))]),
            DiagParts::default()
                .id("S0311")
                .span(st_span(st))
                .label("not declared")
                .note("lowercase type names are type parameters; declare them after the name, as in `fn first<a>(xs: List<a>): Option<a>` and `type Box<a> = { value: a }`"),
        )
    }))
}

/// `List<{Db}>`, `Fail<{e}>`: effects where a type belongs.
fn effects_not_type(st: &SType, pos: Pos) -> Box<ShadowError> {
    rerr(
        format!("`{}` is a set of effects, not a type", crate::surface::s_type_text(st)),
        pos,
        DiagParts { span: Some(st_span(st)), ..Default::default() }.id("S0311").label("a type belongs here").note(
            "a type takes effects where its declaration uses the parameter in an effect set, as in `type Setup<e> = { deliver: fn(Text) -> Unit / {e} }`",
        ),
    )
}

/// `Setup<e>` for `Setup<{e}>`: a type where effects belong.
fn type_not_effects(st: &SType, name: &str, params: &[String]) -> Box<ShadowError> {
    let written = crate::surface::s_type_text(st);
    let is_effect = params.contains(&written) || crate::core::effect_info(crate::core::eff_base(&written)).is_some();
    rerr(
        format!("`{name}` takes a set of effects here, not a type"),
        st.pos(),
        DiagParts { span: Some(st_span(st)), ..Default::default() }
            .id("S0311")
            .label("effects are written in braces")
            .note(format!("`{name}` holds functions, and this parameter stands for the effects they perform"))
            .help(vec![if is_effect {
                Help::fix(format!("write `{{{written}}}`"), vec![Edit { span: st_span(st), text: format!("{{{written}}}") }], Applicability::Maybe)
            } else {
                Help::msg(format!("name them, as in `{name}<{{Db}}>`, or none: `{name}<{{}}>`"))
            }]),
    )
}

/// Why an effect set may not hold `Fail<Int>` and `Fail<Text>` (S0333).
pub(crate) const ONE_TYPE_EACH: &str = "an effect set names each effect once, so that a handler knows the type of what it is given";

/// Type arguments for a local effect, checked against its arity.
fn effect_args(ctx: &dyn NameCtx, h: &str, name: &str, args: &[SType], params: &[String], at: Span, optional: bool) -> RResult<Option<Vec<Type>>> {
    let n = effect_def_of(ctx, h).map_or(0, |t| t.params.as_ref().map_or(0, Vec::len));
    if optional && args.is_empty() {
        return Ok(None);
    }
    if args.len() != n {
        return Err(rerr(
            format!("effect `{name}` takes {n} type argument{}, found {}", if n == 1 { "" } else { "s" }, args.len()),
            at.start,
            DiagParts::default().id("S0302").span(at).label(if n > 0 {
                format!("write `{name}<{}>`", vec!["T"; n].join(", "))
            } else {
                "no type arguments here".into()
            }),
        ));
    }
    args.iter().try_for_each(|a| no_label(a, NoLabel::Effect))?;
    Ok(Some(args.iter().map(|a| resolve_type(a, ctx, None, params)).collect::<RResult<_>>()?))
}

/// Where `t` names `own`, which is just being declared: as a type, or as an effect.
fn naming(t: &SType, own: &str, ctx: &dyn NameCtx) -> Option<Span> {
    match t {
        SType::Name { name, .. } if ctx.stands_for(name, own) => Some(st_span(t)),
        SType::Name { args, .. } => args.iter().find_map(|a| naming(a, own, ctx)),
        SType::Fn { params, ret, effects, .. } => {
            params.iter().chain([&**ret]).find_map(|a| naming(a, own, ctx)).or_else(|| effects.iter().find_map(|e| naming_effect(e, own, ctx)))
        }
        SType::Effects { effects, .. } => effects.iter().find_map(|e| naming_effect(e, own, ctx)),
    }
}

/// The same for one of a set of effects.
fn naming_effect(e: &SEffect, own: &str, ctx: &dyn NameCtx) -> Option<Span> {
    if ctx.stands_for(e.name(), own) { Some(e.at) } else { e.args.iter().find_map(|a| naming(a, own, ctx)) }
}

/// `own` names itself where it can't: that would be the version of it from before.
fn names_itself(own: &str, place: &str, at: Span, parts: DiagParts) -> Box<ShadowError> {
    rerr(format!("`{own}` can't name itself{place}"), at.start, parts.id("S0310").span(at).label(format!("this is inside `{own}`")))
}

/// Of what an edit declares, only a type can be a part of itself.
fn not_in_itself(d: &Decl, ctx: &dyn NameCtx) -> RResult<()> {
    let own = d.name();
    let at = match d {
        Decl::Type { signal: Some(t), .. } => naming(t, own, ctx),
        Decl::Trait { methods, .. } => methods.iter().find_map(|m| {
            let mut types = m.params.iter().map(|p| &p.ty).chain([&m.ret]);
            types.find_map(|t| naming(t, own, ctx)).or_else(|| m.effects.iter().find_map(|e| naming_effect(e, own, ctx)))
        }),
        _ => None,
    };
    let parts = DiagParts::default().note("only a type can, for what is inside a value of it");
    at.map_or(Ok(()), |at| Err(names_itself(own, "", at, parts)))
}

/// Effect names as written: granted effects stay names, lowercase names are effect
/// parameters, and local effects (`Fail<Text>`) become "#<hash>[args]" atoms.
/// `within`: the type that is being declared, if they are written in one.
fn resolve_effects(effects: &[SEffect], params: &[String], within: SelfTy, ctx: &dyn NameCtx) -> RResult<Vec<String>> {
    let mut out = Vec::new();
    // The local effects so far: their type's hash, their atom, and how they are written.
    let mut local: Vec<(String, String, &str)> = Vec::new();
    for e in effects {
        let (text, at) = (e.text.as_str(), e.at);
        if let Some((base, arg)) = indexed(text)
            && is_effect_name(base)
        {
            out.push(indexed_effect(base, arg, e, ctx)?);
            continue;
        }
        let local_named = effect_info(text).is_none() && !is_effect_parameter(text) && effect_key_of(ctx, text).is_some();
        if text.contains('<') || local_named {
            let name = e.name();
            let Some(h) = effect_key_of(ctx, name) else {
                return Err(err(
                    "resolve",
                    format!("unknown effect `{name}`"),
                    Some(at.start),
                    detail(&[("name", json!(name))]),
                    DiagParts::default()
                        .id("S0402")
                        .span(at)
                        .label("not a local effect")
                        .note("only local effects (declared with `effect Name<a> { ... }`, or the builtin `Fail<e>`) take type arguments")
                        .help(similar_effect(e, ctx)),
                ));
            };
            if let Some((own, _)) = within
                && let Some(at) = e.args.iter().find_map(|a| naming(a, own, ctx))
            {
                let help = Help::msg(format!("declare a type for what `{name}` is given here"));
                return Err(names_itself(own, " in an effect", at, DiagParts::default().help(vec![help])));
            }
            let a = effect_args(ctx, &h, name, &e.args, params, at, false)?;
            let atom = local_eff(&h, a.as_deref());
            if let Some((_, _, first)) = local.iter().find(|(o, was, _)| *o == h && *was != atom) {
                return Err(rerr(
                    format!("`{first}` and `{text}` in one effect set"),
                    at.start,
                    DiagParts::default()
                        .id("S0333")
                        .span(at)
                        .label(format!("this names `{name}` twice"))
                        .note(ONE_TYPE_EACH)
                        .help(vec![Help::msg("use one type for both, such as a variant with a constructor for each")]),
                ));
            }
            local.push((h, atom.clone(), text));
            out.push(atom);
            continue;
        }
        if is_effect_parameter(text) {
            let Some(i) = params.iter().position(|p| p == text) else {
                let capital = effects_in(ctx).into_iter().find(|k| k.eq_ignore_ascii_case(text));
                let fix = |k: String| Help::fix(format!("the effect is `{k}`, with a capital letter"), vec![Edit { span: at, text: k }], Applicability::Maybe);
                return Err(err(
                    "resolve",
                    format!("unknown effect parameter `{text}`"),
                    Some(at.start),
                    detail(&[("name", json!(text))]),
                    DiagParts::default()
                        .id("S0311")
                        .span(at)
                        .label("not declared")
                        .note("lowercase names in an effect set are effect parameters; declare them after the function name, as in `fn map<a, b, e>(xs: List<a>, f: fn(a) -> b / {e}): List<b> / {e}`")
                        .help(capital.map(fix).into_iter().collect()),
                ));
            };
            out.push(eff_param(i));
            continue;
        }
        if effect_info(text).is_none() {
            return Err(unknown_effect(e, ctx));
        }
        out.push(text.to_string());
    }
    let mut out = dedup_keep_order(out);
    sort_effects(&mut out);
    Ok(out)
}

/// The names of the effects that an environment grants.
pub(crate) fn effect_names() -> Vec<String> {
    tables().effects.iter().map(|(n, _)| n.clone()).collect()
}

/// The names of all effects that code here can use.
fn effects_in(ctx: &dyn NameCtx) -> Vec<String> {
    let local = tables().typedefs.iter().filter(|(_, t)| t.effect).map(|(n, _)| n.clone());
    let declared = ctx.all_names().into_iter().filter(|n| effect_key_of(ctx, n).is_some());
    effect_names().into_iter().chain(local).chain(declared).collect()
}

fn similar_effect(e: &SEffect, ctx: &dyn NameCtx) -> Vec<Help> {
    let fix = |s: String| Help::fix(format!("an effect with a similar name exists: `{s}`"), vec![Edit { span: e.name_at, text: s }], Applicability::Maybe);
    suggest(e.name(), &effects_in(ctx)).into_iter().next().map(fix).into_iter().collect()
}

fn unknown_effect(e: &SEffect, ctx: &dyn NameCtx) -> Box<ShadowError> {
    err(
        "resolve",
        format!("unknown effect `{}`", e.text),
        Some(e.at.start),
        detail(&[("name", json!(e.text))]),
        DiagParts::default()
            .id("S0402")
            .span(e.at)
            .label("not an effect")
            .note(format!("effects are {}, and those declared with `effect`", tick_list(effect_names())))
            .help(similar_effect(e, ctx)),
    )
}

/// A granted effect narrowed to one target: `Db<links>` names a table, `Http<stripe>` an origin.
fn indexed_effect(base: &str, arg: &str, e: &SEffect, ctx: &dyn NameCtx) -> RResult<String> {
    let fail = |msg: String, label: &str, notes: Vec<String>| -> Box<ShadowError> {
        rerr(msg, e.at.start, DiagParts::default().id("S0405").span(e.at).label(label).notes(notes))
    };
    if base == "Db" {
        let ok = arg.bytes().next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
            && arg.strip_suffix(".*").unwrap_or(arg).bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'.');
        if !ok {
            return Err(fail(format!("`Db<{arg}>` does not name a table"), "write `Db<tableName>`", vec![]));
        }
        let Some(made) = ctx.table(arg) else {
            let tables: Vec<(String, String)> = ctx.all_names().into_iter().filter_map(|n| Some((ctx.table(&n)?, n))).collect();
            let (message, name) = match tables.iter().find(|(made, _)| made == arg) {
                Some((_, now)) => (format!("the table that was made as `{arg}` is called `{now}` now: write `Db<{now}>`"), Some(now.clone())),
                None => {
                    let near = suggest(arg, &tables.into_iter().map(|(_, n)| n).collect::<Vec<_>>()).into_iter().next();
                    (near.as_ref().map(|n| format!("did you mean `Db<{n}>`?")).unwrap_or_default(), near)
                }
            };
            let mut none = fail(format!("`Db<{arg}>` names no table"), &format!("`{arg}` is not a table"), vec![]);
            none.help = name.map(|n| Help::fix(message, vec![Edit { span: e.at, text: format!("Db<{n}>") }], Applicability::Maybe)).into_iter().collect();
            return Err(none);
        };
        return Ok(format!("Db<{made}>"));
    }
    if (base == "Http" || base == "Net") && arg == crate::core::PUBLIC {
        // Any address on the public internet: what a call on an origin made as the program runs performs.
        return Ok(format!("{base}<{arg}>"));
    }
    if base == "Http" || base == "Net" {
        let origin = if arg.starts_with('"') { None } else { ctx.type_(arg) };
        let Some(h) = origin.filter(|h| ctx.type_def(h).is_some_and(|t| t.origin.is_some())) else {
            return Err(fail(
                format!("`{arg}` is not an origin declaration"),
                "declare it with `origin name = \"https://...\"` and write `Http<name>`, or write `Http<public>` for any public address",
                vec![],
            ));
        };
        return Ok(format!("{base}<{h}>"));
    }
    Err(fail(
        format!("`{base}` cannot be narrowed to one target"),
        "only `Db<table>`, `Http<origin>` and `Net<origin>` take a target",
        vec!["write the bare effect, as in `/ {Clock}`".into()],
    ))
}

/// The plain names that types in `t` have as arguments: `a` in `Pair<a, List<Int>>`.
fn names_in_args(t: &SType, out: &mut HashSet<String>) {
    match t {
        SType::Fn { params, ret, .. } => params.iter().chain([&**ret]).for_each(|t| names_in_args(t, out)),
        SType::Name { args, .. } => {
            for a in args {
                if let SType::Name { name, args, .. } = a
                    && args.is_empty()
                {
                    out.insert(name.clone());
                }
                names_in_args(a, out);
            }
        }
        SType::Effects { .. } => {}
    }
}

/// Which declared parameters are effect parameters: those written inside an effect set. Bounds become trait keys.
fn tparam_kinds(tps: &[STParam], types: &[&SType], effects: &[SEffect], ctx: Option<&dyn NameCtx>) -> RResult<Vec<TParam>> {
    let mut eff_names: HashSet<String> = HashSet::new();
    let mut type_names: HashSet<String> = HashSet::new();
    fn add_eff(e: &SEffect, eff_names: &mut HashSet<String>, type_names: &mut HashSet<String>) {
        if !e.text.contains('<') {
            eff_names.insert(e.text.clone());
        // A local effect's type arguments are types: `Fail<e>` uses `e` as a type.
        } else if indexed(&e.text).is_none() || !is_effect_name(e.name()) {
            e.args.iter().for_each(|a| walk(a, eff_names, type_names));
        }
    }
    fn walk(t: &SType, eff_names: &mut HashSet<String>, type_names: &mut HashSet<String>) {
        match t {
            SType::Fn { params, ret, effects, .. } => {
                effects.iter().for_each(|e| add_eff(e, eff_names, type_names));
                params.iter().chain([&**ret]).for_each(|t| walk(t, eff_names, type_names));
            }
            SType::Name { name, args, .. } => {
                type_names.insert(name.clone());
                args.iter().for_each(|a| walk(a, eff_names, type_names));
            }
            SType::Effects { effects, .. } => effects.iter().for_each(|e| add_eff(e, eff_names, type_names)),
        }
    }
    types.iter().for_each(|t| walk(t, &mut eff_names, &mut type_names));
    effects.iter().for_each(|e| add_eff(e, &mut eff_names, &mut type_names));
    // Those written as a type's argument, where effects could have been meant.
    let mut arg_names: HashSet<String> = HashSet::new();
    types.iter().for_each(|t| names_in_args(t, &mut arg_names));
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for tp in tps {
        if !seen.insert(tp.name.clone()) {
            return Err(rerr(format!("type parameter `{}` is declared twice", tp.name), tp.pos, DiagParts::default().id("S0205").label("second declaration")));
        }
        if eff_names.contains(&tp.name) && type_names.contains(&tp.name) {
            return Err(rerr(
                format!("`{}` is used both as a type and as an effect", tp.name),
                tp.pos,
                DiagParts::default()
                    .id("S0311")
                    .label("declared here")
                    .note("a parameter used inside `/ {..}` stands for a set of effects; one used elsewhere stands for a type. Use two names.")
                    .help(if arg_names.contains(&tp.name) {
                        vec![Help::msg(format!("a type that takes effects has them in braces, as in `Setup<{{{}}}>`", tp.name))]
                    } else {
                        vec![]
                    }),
            ));
        }
        if eff_names.contains(&tp.name) {
            if !tp.bounds.is_empty() {
                return Err(rerr(
                    format!("effect parameter `{}` cannot have trait bounds", tp.name),
                    tp.pos,
                    DiagParts::default().id("S0311").label("bounds are for type parameters"),
                ));
            }
            out.push(TParam { n: tp.name.clone(), eff: true, bounds: None });
            continue;
        }
        let Some(ctx) = ctx.filter(|_| !tp.bounds.is_empty()) else {
            out.push(TParam { n: tp.name.clone(), eff: false, bounds: None });
            continue;
        };
        let keys = tp.bounds.iter().zip(&tp.bounds_at).map(|(b, at)| trait_key(ctx, b, *at)).collect::<RResult<Vec<_>>>()?;
        out.push(TParam { n: tp.name.clone(), eff: false, bounds: Some(dedup_keep_order(keys)) });
    }
    Ok(out)
}

/// A type inside an effect or a trait that takes `params`. Those stand for types: with one for
/// effects, a handler or an impl could not say which effects the functions it is given perform.
fn resolve_declared(t: &SType, ctx: &dyn NameCtx, params: &[String]) -> RResult<Type> {
    let out = resolve_type(t, ctx, None, params)?;
    let mut open = None;
    each_set(&out, &mut |set| open = open.or_else(|| set.iter().find(|e| is_eff_param(e)).map(|e| eff_param_index(e))));
    let Some(e) = open.and_then(|i| params.get(i)) else { return Ok(out) };
    Err(rerr(
        format!("`{e}` can't stand for effects here"),
        t.pos(),
        DiagParts { span: Some(st_span(t)), ..Default::default() }
            .id("S0311")
            .label(format!("`{e}` is the effects of a function in this type"))
            .note("the parameters of an effect or a trait are types: a handler or an impl could not say which effects the functions it is given perform")
            .help(vec![Help::msg("name the effects, as in `fn() -> Int / {Db}`, or pass the function to the one that calls it, as in `fn run<e>(f: fn() -> Int / {e}): Int / {e}`")]),
    ))
}

/// The parameters of the type declaration `d` whose parts are these types, each with what it stands for.
fn type_params(names: &Option<Vec<String>>, parts: &[&SType], pos: Pos) -> RResult<Vec<TParam>> {
    let names: Vec<STParam> = names.iter().flatten().map(|n| STParam { name: n.clone(), bounds: vec![], bounds_at: vec![], pos }).collect();
    tparam_kinds(&names, parts, &[], None)
}

/// Resolve a type, trait or effect declaration.
pub fn resolve_type_decl(d: &Decl, ctx: &dyn NameCtx) -> RResult<TypeDef> {
    let blank = |name: &str| TypeDef {
        name: name.to_string(),
        params: None,
        record: None,
        variants: None,
        trait_: false,
        opaque: None,
        effect: false,
        origin: None,
        labels: None,
        asset: None,
        signal: None,
        was: None,
        defaults: None,
    };
    not_in_itself(d, ctx)?;
    match d {
        Decl::Type { name, asset: Some(path), pos, .. } => Err(rerr(
            format!("asset `{name}` needs the bytes of {path}"),
            *pos,
            DiagParts::default().id("S0105").label("an asset's file is read when you save the source file with `shadow save <file>`"),
        )),
        Decl::Type { name, origin: Some(origin), pos, .. } => {
            let Some(url) = normalize_origin(origin) else {
                return Err(rerr(
                    format!("`{origin}` is not an origin"),
                    *pos,
                    DiagParts::default().id("S0405").label("an origin is a scheme and a host, with no path, query or user name").help(vec![Help::msg(
                        "as in `origin stripe = \"https://api.stripe.com\"`; paths go in each request: `Http.read(stripe, Request.get(\"/v1/charges\"))`",
                    )]),
                ));
            };
            Ok(TypeDef { origin: Some(url), ..blank(name) })
        }
        Decl::Type { name, signal: Some(ty), .. } => {
            no_label(ty, NoLabel::Signal)?;
            let t = resolve_type(ty, ctx, None, &[])?;
            if let Some(bad) = unkept(&t, Kept::Message, &|h| ctx.type_def(h)) {
                let (note, help) = why_not_sent(&bad);
                let d = DiagParts::default().id("S0406").span(st_span(ty)).label(format!("this holds {bad}")).note(note).help(vec![Help::msg(help)]);
                return Err(rerr("a signal's value must be plain data", ty.pos(), d));
            }
            Ok(TypeDef { signal: Some(t), ..blank(name) })
        }
        Decl::Trait { name, methods, effect: true, params, .. } => {
            let tnames = params.clone().unwrap_or_default();
            let mut seen = HashSet::new();
            let mut record = Vec::new();
            for m in methods {
                if !seen.insert(m.name.clone()) {
                    return Err(rerr(format!("operation `{}` is declared twice", m.name), m.pos, DiagParts::default().id("S0205").label("second declaration")));
                }
                let ret = match &m.ret {
                    SType::Name { name, args, .. } if name == "Never" && args.is_empty() => Type::Never,
                    r => resolve_declared(r, ctx, &tnames)?,
                };
                let ps = m.params.iter().map(|p| resolve_declared(&p.ty, ctx, &tnames)).collect::<RResult<Vec<_>>>()?;
                record.push((m.name.clone(), Type::Fn { params: ps, ret: Box::new(ret), eff: vec![] }));
            }
            sort_by_name(&mut record);
            let params = methods.iter().flat_map(|m| m.params.iter().enumerate().map(|(i, p)| (format!("{}({i})", m.name), &p.ty)));
            let labels = declared_labels(params.chain(methods.iter().map(|m| (format!("{}()", m.name), &m.ret))));
            Ok(TypeDef { params: (!tnames.is_empty()).then_some(tnames), effect: true, record: Some(record), labels, ..blank(name) })
        }
        Decl::Trait { name, param, methods, .. } => {
            let mut seen = HashSet::new();
            let mut record = Vec::new();
            for m in methods {
                if !seen.insert(m.name.clone()) {
                    return Err(rerr(format!("method `{}` is declared twice", m.name), m.pos, DiagParts::default().id("S0205").label("second declaration")));
                }
                m.params.iter().map(|p| &p.ty).chain([&m.ret]).try_for_each(|t| no_label(t, NoLabel::Trait))?;
                record.push((m.name.clone(), method_type(m, ctx, std::slice::from_ref(param))?));
            }
            sort_by_name(&mut record);
            Ok(TypeDef { params: Some(vec![param.clone()]), trait_: true, record: Some(record), ..blank(name) })
        }
        Decl::Type { name, params, record: Some(fields), opaque, attributes, pos, .. } => {
            let mut seen = HashSet::new();
            for (f, _) in fields {
                if !seen.insert(f.clone()) {
                    return Err(rerr(format!("duplicate field '{f}'"), *pos, DiagParts::default()));
                }
            }
            let ps = params.clone().unwrap_or_default();
            let kinds = type_params(params, &fields.iter().map(|(_, t)| t).collect::<Vec<_>>(), *pos)?;
            let self_ty = Some((name.as_str(), &kinds[..]));
            let mut record = fields.iter().map(|(f, t)| Ok((f.clone(), resolve_type(t, ctx, self_ty, &ps)?))).collect::<RResult<Vec<_>>>()?;
            sort_by_name(&mut record);
            let own = attributes::own(attributes, Members::Fields(&record), &ps, opaque.is_some(), ctx)?;
            Ok(TypeDef {
                params: params.clone().filter(|p| !p.is_empty()),
                record: Some(record),
                was: own.was,
                defaults: own.defaults,
                opaque: opaque_of(opaque),
                labels: declared_labels(fields.iter().map(|(f, t)| (f.clone(), t))),
                ..blank(name)
            })
        }
        Decl::Type { name, params, variants, opaque, attributes, pos, .. } => {
            let mut seen = HashSet::new();
            if let Some((c, _)) = variants.iter().flatten().find(|(c, _)| !seen.insert(c)) {
                return Err(rerr(
                    format!("constructor `{c}` is declared twice in `{name}`"),
                    *pos,
                    DiagParts::default().id("S0205").label("in this type").help(vec![Help::msg("rename or remove one of the two")]),
                ));
            }
            variants.iter().flatten().flat_map(|(_, ts)| ts).try_for_each(|t| no_label(t, NoLabel::Ctor))?;
            let ps = params.clone().unwrap_or_default();
            let kinds = type_params(params, &variants.iter().flatten().flat_map(|(_, ts)| ts).collect::<Vec<_>>(), *pos)?;
            let self_ty = Some((name.as_str(), &kinds[..]));
            let variants = variants
                .iter()
                .flatten()
                .map(|(c, ts)| Ok((c.clone(), ts.iter().map(|t| resolve_type(t, ctx, self_ty, &ps)).collect::<RResult<Vec<_>>>()?)))
                .collect::<RResult<Vec<_>>>()?;
            let own = attributes::own(attributes, Members::Constructors(&variants), &ps, opaque.is_some(), ctx)?;
            Ok(TypeDef { params: params.clone().filter(|p| !p.is_empty()), variants: Some(variants), was: own.was, opaque: opaque_of(opaque), ..blank(name) })
        }
        _ => unreachable!("resolve_type_decl takes types and traits"),
    }
}

fn label_of(s: &str) -> Label {
    match s {
        "Secret" => Label::Secret,
        "Personal" => Label::Personal,
        _ => Label::Public,
    }
}

/// The highest label written in a type outside its function types: `List<Text @Personal>` is
/// Personal. Those inside a function type say what the function takes and gives back. They go into
/// `inside` by where they are (`TermLabels::inside`), and `at` is where the type is.
fn labels_in(st: &SType, at: &str, inside: &mut BTreeMap<String, Label>) -> Label {
    match st {
        SType::Fn { params, ret, .. } => {
            let parts = params.iter().enumerate().map(|(i, p)| (format!("{at}({i})"), p)).chain([(format!("{at}()"), &**ret)]);
            for (at, t) in parts {
                let l = labels_in(t, &at, inside);
                if l != Label::Public {
                    inside.insert(at, l);
                }
            }
            Label::Public
        }
        SType::Name { label, args, .. } => {
            let own = label.as_deref().map_or(Label::Public, label_of);
            args.iter().enumerate().fold(own, |l, (i, a)| l.max(labels_in(a, &format!("{at}<{i}>"), inside)))
        }
        SType::Effects { .. } => Label::Public,
    }
}

/// The labels of a record's fields or an effect's operations, each by its name or where it is in
/// one, without the Public ones.
fn declared_labels<'a>(parts: impl IntoIterator<Item = (String, &'a SType)>) -> Option<BTreeMap<String, Label>> {
    let mut labels = BTreeMap::new();
    for (at, t) in parts {
        let l = labels_in(t, &at, &mut labels);
        if l != Label::Public {
            labels.insert(at, l);
        }
    }
    (!labels.is_empty()).then_some(labels)
}

/// Where a label would do nothing. It would look as if the data had one there.
#[derive(Clone, Copy)]
pub(crate) enum NoLabel {
    Trait,
    Impl,
    Ctor,
    Lambda,
    Let,
    State,
    Table,
    Signal,
    Effect,
}

/// Refuse a label where it does nothing (S0344).
pub(crate) fn no_label(st: &SType, place: NoLabel) -> RResult<()> {
    fn labelled(t: &SType) -> Option<(&SType, &str)> {
        match t {
            SType::Fn { params, ret, .. } => params.iter().chain([&**ret]).find_map(labelled),
            SType::Name { label: Some(l), .. } if label_of(l) != Label::Public => Some((t, l)),
            SType::Name { args, .. } => args.iter().find_map(labelled),
            SType::Effects { .. } => None,
        }
    }
    let Some((t, l)) = labelled(st) else { return Ok(()) };
    let (on, note, help) = match place {
        NoLabel::Trait | NoLabel::Impl => (
            if matches!(place, NoLabel::Trait) { "on a trait's method" } else { "on an impl's method" },
            "a method is for the values of many types: what it returns has the labels of what it is given",
            None,
        ),
        NoLabel::Ctor => (
            "on what a constructor holds",
            "labels are for the parameters and results of functions and operations, and for the fields of records",
            Some("give the constructor a record that has a labelled field"),
        ),
        NoLabel::Lambda => ("on a lambda's parameter", "a lambda's parameter has the label of what the lambda is called with", None),
        NoLabel::Let => ("on a variable", "a variable has the label of its value", None),
        NoLabel::State => ("on a handler's state", "the state has the label of its value", None),
        NoLabel::Table => ("in a table's type", "a table's rows have the labels of their fields", Some("label the field in the type of the row")),
        NoLabel::Signal => ("in a signal's type", "what comes with a signal has the labels of its fields", Some("send a record that has a labelled field")),
        NoLabel::Effect => ("on what an effect is for", "an operation takes and gives back what the effect's declaration says", None),
    };
    let help = match help {
        Some(h) => Help::msg(h),
        None => Help::fix("leave the label out", vec![Edit { span: st_span(t), text: s_type_text(t) }], Applicability::Maybe),
    };
    Err(rerr(
        format!("`@{l}` does nothing {on}"),
        t.pos(),
        DiagParts::default().id("S0344").span(st_span(t)).label("this label does nothing").note(note).help(vec![help]),
    ))
}

/// Who may see inside an opaque type: names, sorted, so the order written makes no difference.
fn opaque_of(o: &Option<Vec<String>>) -> Option<Vec<String>> {
    o.as_ref().map(|names| {
        let mut v = dedup_keep_order(names.clone());
        v.sort_by(|a, b| js_cmp(a, b));
        v
    })
}

/// The function type of a trait's method as written.
fn method_type(m: &TraitMethodDecl, ctx: &dyn NameCtx, tnames: &[String]) -> RResult<Type> {
    for e in &m.effects {
        if is_effect_parameter(&e.text) {
            return Err(rerr(
                "trait methods cannot be generic in their effects",
                e.at.start,
                DiagParts::default()
                    .id("S0311")
                    .span(e.at)
                    .label(format!("`{}` is not allowed here", e.text))
                    .note("name the effects the method may perform, as in `/ {Db}`"),
            ));
        }
    }
    let params = m.params.iter().map(|p| resolve_declared(&p.ty, ctx, tnames)).collect::<RResult<Vec<_>>>()?;
    let ret = resolve_declared(&m.ret, ctx, tnames)?;
    let eff = resolve_effects(&m.effects, tnames, None, ctx)?;
    Ok(Type::Fn { params, ret: Box::new(ret), eff })
}

/// Types that have the builtin traits already: no impl of a builtin trait may be written for them.
fn is_builtin_head(t: &Type) -> bool {
    match t {
        Type::Named { h, .. } => builtin_typedef(h).is_some(),
        _ => true,
    }
}

/// The types a type's own `encode` may return in place of `Json`.
fn is_scalar(t: &Type) -> bool {
    matches!(t, Type::Text | Type::Int | Type::Bool)
}

/// An impl becomes a term that takes no parameters and returns the trait's dictionary.
fn resolve_impl_decl(d: &Decl, ctx: &dyn NameCtx) -> RResult<TermDef> {
    let Decl::Impl { name, named, trait_, trait_at, head: shead, tparams: stps, methods: smethods, pos } = d else { unreachable!() };
    let pos = *pos;
    let tk = trait_key(ctx, trait_, *trait_at)?;
    let td = trait_def_of(ctx, &tk).expect("trait");
    let tparams = tparam_kinds(stps.as_deref().unwrap_or_default(), &[shead], &[], Some(ctx))?;
    let tnames: Vec<String> = tparams.iter().map(|p| p.n.clone()).collect();
    no_label(shead, NoLabel::Impl)?;
    let head = resolve_type(shead, ctx, None, &tnames)?;
    let fail = |msg: String, p: Pos, label: &str, notes: Vec<String>| -> Box<ShadowError> {
        err("resolve", msg, Some(p), detail(&[("def", json!(name))]), DiagParts::default().id("S0323").span(Span::start(p)).label(label).notes(notes))
    };
    if matches!(head, Type::Fn { .. } | Type::Param { .. }) {
        let what = if matches!(head, Type::Fn { .. }) { "a function type" } else { "a type parameter" };
        return Err(fail(format!("an impl is for a type, not {what}"), shead.pos(), "write a named type here, as in `impl Show<User>`", vec![]));
    }
    if !td.trait_ {
        return Err(fail(format!("`{trait_}` is not a trait"), pos, "not a trait", vec![]));
    }
    if tk == "Handler" {
        return Err(fail(format!("`{trait_}` takes no impl"), pos, "whether a type has it is seen from the type itself", vec![]));
    }
    if tk == "Column" && is_builtin_head(&head) {
        return Err(fail(
            format!("`{trait_}` is not for a builtin type"),
            shead.pos(),
            "a builtin type",
            vec!["`Int`, `Text`, `Bool` and `Bytes` have it already, and a table keeps any other as JSON".into()],
        ));
    }
    if builtin_typedef(&tk).is_some() && is_builtin_head(&head) {
        return Err(fail(
            format!("builtin types already have `{trait_}`"),
            shead.pos(),
            "a builtin type",
            vec!["`Eq`, `Order`, `Show` and `Hash` are built in for `Int`, `Text`, `Bool`, `Unit`, `Json`, `List`, `Option`, `Result` and `Ordering`".into()],
        ));
    }
    // Every type parameter must appear in the head, or nothing would pick it.
    let mut used = HashSet::new();
    fn walk(t: &Type, used: &mut HashSet<u32>) {
        match t {
            Type::Param { i } => {
                used.insert(*i);
            }
            Type::List { a } | Type::Option { a } => walk(a, used),
            Type::Named { args, .. } => {
                for a in args.iter().flatten() {
                    // `Setup<{e}>`, whatever its functions perform.
                    if let Some([e]) = a.as_effects()
                        && is_eff_param(e)
                    {
                        used.insert(eff_param_index(e) as u32);
                    }
                    walk(a, used);
                }
            }
            _ => {}
        }
    }
    walk(&head, &mut used);
    for (i, p) in tparams.iter().enumerate() {
        if !used.contains(&(i as u32)) {
            return Err(fail(format!("type parameter `{}` does not appear in `{trait_}<..>`", p.n), pos, "unused type parameter", vec![]));
        }
    }
    let methods: Vec<(String, Type)> = td.record.clone().unwrap_or_default();
    let mut given: HashSet<String> = HashSet::new();
    let mut r = Resolver::new(ctx);
    r.tnames = tnames.clone();
    let mut fields: Vec<(String, Expr)> = Vec::new();
    for m in smethods {
        let Some((_, want)) = methods.iter().find(|(n, _)| *n == m.name) else {
            return Err(fail(
                format!("`{trait_}` has no method `{}`", m.name),
                m.pos,
                "not a method of the trait",
                vec![format!("`{trait_}` has {}", tick_list(methods.iter().map(|(n, _)| n)))],
            ));
        };
        let Type::Fn { params: want_params, eff: want_eff, .. } = subst_params(want, std::slice::from_ref(&head)) else {
            unreachable!("method types are functions")
        };
        if !given.insert(m.name.clone()) {
            return Err(fail(format!("method `{}` is given twice", m.name), m.pos, "second definition", vec![]));
        }
        if m.params.len() != want_params.len() {
            return Err(fail(
                format!("`{}` takes {} parameter{} in `{trait_}`", m.name, want_params.len(), if want_params.len() == 1 { "" } else { "s" }),
                m.pos,
                &format!("found {}", m.params.len()),
                vec![],
            ));
        }
        let mut extra: Vec<&SEffect> = vec![];
        for e in &m.effects {
            let is = resolve_effects(std::slice::from_ref(e), &tnames, None, ctx)?;
            if is.iter().any(|x| !want_eff.contains(x)) {
                extra.push(e);
            }
        }
        if let Some(first) = extra.first() {
            let names: Vec<&String> = extra.iter().map(|e| &e.text).collect();
            return Err(fail(
                format!("`{trait_}.{}` may not perform {}", m.name, tick_list(&names)),
                first.at.start,
                "the trait's signature does not allow it",
                vec![],
            ));
        }
        m.params.iter().map(|p| &p.ty).chain([&m.ret]).try_for_each(|t| no_label(t, NoLabel::Impl))?;
        let ps = m
            .params
            .iter()
            .map(|p| Ok(Param { n: p.name.clone(), t: resolve_type(&p.ty, ctx, None, &tnames)?, inferred: false }))
            .collect::<RResult<Vec<_>>>()?;
        let scope: Vec<String> = m.params.iter().map(|p| p.name.clone()).collect();
        let body = r.expr(m.body.as_ref().expect("impl methods have bodies"), &scope)?;
        let ret = resolve_type(&m.ret, ctx, None, &tnames)?;
        if tk == "Encode" && !matches!(ret, Type::Json) && !is_scalar(&ret) {
            return Err(fail(
                "`encode` returns what the value is written as: `Text`, `Int`, `Bool` or `Json`".into(),
                m.ret.pos(),
                "none of these",
                vec!["return `Json` for anything else, as in `fn encode(p: Point): Json { Json.from([p.x, p.y]) }`".into()],
            ));
        }
        let scalar = tk == "Encode" && is_scalar(&ret);
        let inner = Expr::new(ExprKind::Let {
            n: "result".into(),
            t: Some(ret),
            value: Box::new(body),
            body: Box::new(Expr::new(ExprKind::Local { i: 0 })),
            fields: 0,
        });
        let inner = if scalar { written_as_json(inner) } else { inner };
        let lam = with_span(Expr::new(ExprKind::Lam { params: ps, body: Box::new(inner) }), node(m.pos, None));
        fields.push((m.name.clone(), lam));
    }
    let missing: Vec<&String> = methods.iter().map(|(n, _)| n).filter(|n| !given.contains(*n)).collect();
    if !missing.is_empty() {
        return Err(fail(
            format!("the impl is missing {}", tick_list(&missing)),
            pos,
            &format!("`{trait_}` needs {}", if missing.len() == 1 { "this method" } else { "these methods" }),
            vec![],
        ));
    }
    sort_by_name(&mut fields);
    Ok(TermDef {
        sig: Type::Fn { params: vec![], ret: Box::new(Type::Named { h: tk.clone(), args: Some(vec![head]) }), eff: vec![] },
        body: Expr::new(ExprKind::Lam { params: vec![], body: Box::new(Expr::new(ExprKind::Record { type_: tk.clone(), fields, short: vec![] })) }),
        tparams: (!tparams.is_empty()).then_some(tparams),
        impl_: Some(Impl { trait_: tk, named: *named }),
        labels: None,
        spans: Some(Arc::new(DeclSpans { name: Span::start(pos), ret: st_span(shead), ..Default::default() })),
    })
}

/// A table declaration with its types resolved. Migration functions stay as references until the batch is hashed.
#[derive(Debug, Clone)]
pub struct ResolvedTable {
    pub name: String,
    pub key: Type,
    pub row: Type,
    pub from: Vec<ResolvedMigration>,
    /// Its rules, as the function that gives them ([`rules_as_term`]).
    pub rules: Option<TermDef>,
}

#[derive(Debug, Clone)]
pub struct ResolvedMigration {
    pub from: Type,
    pub up: Expr,
    pub down: Option<Expr>,
    pub pos: Pos,
}

pub fn resolve_table_decl(d: &Decl, ctx: &dyn NameCtx) -> RResult<ResolvedTable> {
    let Decl::Table { name, ty, from, rules, pos } = d else { unreachable!() };
    [ty].into_iter().chain(from.iter().map(|m| &m.ty)).try_for_each(|t| no_label(t, NoLabel::Table))?;
    // A program's own type `Table` is not meant here.
    let mut ty = ty.clone();
    if let SType::Name { name, .. } = &mut ty
        && name == "Table"
    {
        *name = "builtin.Table".into();
    }
    let t = resolve_type(&ty, ctx, None, &[])?;
    let (key, row) = match &t {
        Type::Named { h, args: Some(a) } if h == "Table" && a.len() == 2 => (a[0].clone(), a[1].clone()),
        _ => {
            return Err(rerr(
                "a table's type is `Table<Key, Row>`",
                *pos,
                DiagParts::default().id("S0302").label("write `Table<Text, Row>` or `Table<Int, Row>`"),
            ));
        }
    };
    if !matches!(key, Type::Text | Type::Int) {
        return Err(rerr(
            "table keys are `Text` or `Int`",
            *pos,
            DiagParts::default().id("S0302").label("use a Text or Int key; put compound keys together as Text"),
        ));
    }
    fn has_fn(x: &Type) -> bool {
        match x {
            Type::Fn { .. } => true,
            Type::List { a } | Type::Option { a } => has_fn(a),
            Type::Named { args, .. } => args.iter().flatten().any(has_fn),
            _ => false,
        }
    }
    if has_fn(&row) {
        return Err(rerr(
            "table rows are data; a function cannot be stored",
            *pos,
            DiagParts::default().id("S0302").label("remove the function from the row type"),
        ));
    }
    let func = |n: &str, p: Pos| -> RResult<Expr> {
        ctx.term(n).ok_or_else(|| {
            let cands: Vec<String> = ctx.all_names().into_iter().filter(|x| ctx.term(x).is_some()).collect();
            let close = suggest(n, &cands);
            err(
                "resolve",
                format!("unknown migration function `{n}`"),
                Some(p),
                detail(&[("name", json!(n))]),
                DiagParts::default().id("S0201").label("not defined").help(if close.is_empty() {
                    vec![]
                } else {
                    vec![Help::msg(format!("did you mean `{}`?", close[0]))]
                }),
            )
        })
    };
    let mut out = Vec::new();
    for m in from {
        let f = resolve_type(&m.ty, ctx, None, &[])?;
        let up = func(&m.up, m.pos)?;
        let down = m.down.as_ref().map(|d| func(d, m.pos)).transpose()?;
        out.push(ResolvedMigration { from: f, up, down, pos: m.pos });
    }
    let mut r = Resolver::new(ctx);
    let rules = rules.iter().map(|x| above_table(x, ctx).and_then(|()| r.expr(x, &[]))).collect::<RResult<Vec<_>>>()?;
    let rules = (!rules.is_empty()).then(|| rules_as_term(&key, &row, rules));
    Ok(ResolvedTable { name: name.clone(), key, row, from: out, rules })
}

/// Refuse `#[was("sku")]` and `#[default(0)]` above a table, which is no field.
fn above_table(x: &SExpr, ctx: &dyn NameCtx) -> RResult<()> {
    let f = if let SExprKind::Call { f, .. } = &x.kind { f } else { x };
    let SExprKind::Path { parts } = &f.kind else { return Ok(()) };
    let [name @ ("was" | "default")] = &parts.iter().map(String::as_str).collect::<Vec<_>>()[..] else { return Ok(()) };
    if ctx.term(name).is_some() {
        return Ok(());
    }
    let mut help = vec![Help::msg("write it before the field in the type of the row: `type Product = { #[was(\"sku\")] code: Text }`")];
    if *name == "was" {
        help.push(Help::msg("a table is renamed by `shadow rename`, and keeps its rows"));
    }
    let parts = DiagParts::default().id("S0328").span(sp(x)).label("no field below this").help(help);
    Err(rerr(format!("`{name}` is an attribute of a field, not of a table"), x.pos, parts))
}

/// Builtin types with a context parameter (what a guard passes on), which may be written bare
/// for `Unit`: a router whose routes need no guard's value.
pub const CTX_TYPES: [&str; 2] = ["Router", "Route"];

/// Builtin types with a message parameter, which may be written bare.
const MSG_TYPES: [&str; 2] = ["Html", "Attribute"];

/// The types of a function's parameters, what it returns, and its type parameters, with a name for
/// the events of its markup, and where the bare names that stand for them end.
type WithEvents = (Vec<SType>, SType, Vec<STParam>, Vec<Pos>);

/// Bare `Html` and `Attribute` in a function's signature mean `Html<msg>` for a type
/// parameter the function gets, when its result is markup (bare `Html` somewhere in the return
/// type): such a function fits in any view, and passes its parameters' events through. When the
/// result is not markup (a `Response`, `Text`), events could go nowhere, so a bare `Html`
/// parameter means `Html<Never>`, as it does everywhere else: `fn shell(body: Html): Response`
/// can hand `body` to `Response.html`.
fn implicit_msg(params: &[crate::surface::SParam], ret: &SType, tparams: &Option<Vec<STParam>>, pos: Pos, ctx: &dyn NameCtx) -> Option<WithEvents> {
    // Those that are the builtins: not a type of the program's own with that name.
    let msg_types: Vec<String> =
        MSG_TYPES.iter().flat_map(|n| ctx.type_(n).is_none().then(|| n.to_string()).into_iter().chain([format!("builtin.{n}")])).collect();
    let taken: HashSet<&str> = tparams.iter().flatten().map(|t| t.name.as_str()).collect();
    let mut name = "msg".to_string();
    let mut i = 2;
    while taken.contains(name.as_str()) {
        name = format!("msg{i}");
        i += 1;
    }
    let mut found = vec![];
    fn fix(t: &SType, bare: &[String], name: &str, found: &mut Vec<Pos>) -> SType {
        match t {
            SType::Fn { params, ret, effects, pos, end } => SType::Fn {
                params: params.iter().map(|p| fix(p, bare, name, found)).collect(),
                ret: Box::new(fix(ret, bare, name, found)),
                effects: effects.clone(),
                pos: *pos,
                end: *end,
            },
            SType::Name { name: n, args, pos, end, label } => {
                if bare.contains(n) && args.is_empty() {
                    found.push(Pos::new(pos.line, pos.col + n.len() as u32));
                    return SType::Name {
                        name: n.clone(),
                        args: vec![SType::Name { name: name.to_string(), args: vec![], pos: *pos, end: None, label: None }],
                        pos: *pos,
                        end: *end,
                        label: label.clone(),
                    };
                }
                if args.is_empty() {
                    return t.clone();
                }
                SType::Name { name: n.clone(), args: args.iter().map(|a| fix(a, bare, name, found)).collect(), pos: *pos, end: *end, label: label.clone() }
            }
            SType::Effects { .. } => t.clone(),
        }
    }
    let r = fix(ret, &msg_types, &name, &mut found);
    if found.is_empty() {
        return None;
    }
    let ps: Vec<SType> = params.iter().map(|p| fix(&p.ty, &msg_types, &name, &mut found)).collect();
    let mut tps = tparams.clone().unwrap_or_default();
    tps.push(STParam { name, bounds: vec![], bounds_at: vec![], pos });
    Some((ps, r, tps, found))
}

/// Resolve a function, test or impl declaration.
pub fn resolve_term_decl(d: &Decl, ctx: &dyn NameCtx) -> RResult<(TermDef, bool)> {
    match d {
        Decl::Impl { .. } => Ok((resolve_impl_decl(d, ctx)?, false)),
        Decl::Test { body, .. } => {
            let mut r = Resolver::new(ctx);
            let body = r.expr(body, &[])?;
            Ok((
                TermDef {
                    sig: Type::Fn { params: vec![], ret: Box::new(Type::Bool), eff: vec![] },
                    body: Expr::new(ExprKind::Lam { params: vec![], body: Box::new(body) }),
                    tparams: None,
                    impl_: None,
                    labels: None,
                    spans: None,
                },
                true,
            ))
        }
        Decl::Fn { params: sparams, ret: sret, effects, body, pos, eff_span, tparams: stps, .. } => {
            let fixed = implicit_msg(sparams, sret, stps, *pos, ctx);
            let (ptypes, ret_t, stps, bare) = match fixed {
                Some(f) => f,
                None => (sparams.iter().map(|p| p.ty.clone()).collect(), sret.clone(), stps.clone().unwrap_or_default(), vec![]),
            };
            let mut r = Resolver::new(ctx);
            let mut sig_types: Vec<&SType> = ptypes.iter().collect();
            sig_types.push(&ret_t);
            let tparams = tparam_kinds(&stps, &sig_types, effects, Some(ctx))?;
            let tnames: Vec<String> = tparams.iter().map(|p| p.n.clone()).collect();
            r.tnames = tnames.clone();
            let params = sparams
                .iter()
                .zip(&ptypes)
                .map(|(p, t)| Ok(Param { n: p.name.clone(), t: resolve_type(t, ctx, None, &tnames)?, inferred: false }))
                .collect::<RResult<Vec<_>>>()?;
            let mut seen = HashSet::new();
            for p in sparams {
                if !seen.insert(p.name.clone()) {
                    return Err(rerr(format!("duplicate parameter '{}'", p.name), *pos, DiagParts::default()));
                }
            }
            let scope: Vec<String> = sparams.iter().map(|p| p.name.clone()).collect();
            let body = r.expr(body, &scope)?;
            let ret = resolve_type(&ret_t, ctx, None, &tnames)?;
            let eff = resolve_effects(effects, &tnames, None, ctx)?;
            // Labels written in the signature. The checker adds what it finds (flows, sinks).
            let (mut labels, mut inside) = (TermLabels::default(), BTreeMap::new());
            let shown = |l: Label| (l != Label::Public).then_some(l);
            let pl: Vec<Option<Label>> = ptypes.iter().enumerate().map(|(i, t)| shown(labels_in(t, &format!("({i})"), &mut inside))).collect();
            labels.params = pl.iter().any(|l| l.is_some()).then_some(pl);
            labels.ret = shown(labels_in(&ret_t, "()", &mut inside));
            labels.inside = (!inside.is_empty()).then_some(inside);
            let has_labels = labels.params.is_some() || labels.ret.is_some() || labels.inside.is_some();
            let spans = DeclSpans {
                name: Span::start(*pos),
                ret: st_span(&ret_t),
                eff: *eff_span,
                params: Some(sparams.iter().map(|p| name_span(p.pos, &p.name).unwrap_or(Span::start(*pos))).collect()),
                bare,
            };
            Ok((
                TermDef {
                    sig: Type::Fn { params: params.iter().map(|p| p.t.clone()).collect(), ret: Box::new(ret), eff },
                    body: Expr::new(ExprKind::Lam { params, body: Box::new(body) }),
                    tparams: (!tparams.is_empty()).then_some(tparams),
                    impl_: None,
                    labels: has_labels.then_some(labels),
                    spans: Some(Arc::new(spans)),
                },
                false,
            ))
        }
        _ => unreachable!("resolve_term_decl takes fn, test and impl"),
    }
}

impl<'a> Resolver<'a> {
    pub fn new(ctx: &'a dyn NameCtx) -> Resolver<'a> {
        Resolver { ctx, tnames: vec![], in_clause: false }
    }

    fn local(scope: &[String], name: &str) -> Option<u32> {
        scope.iter().rev().position(|s| s == name).map(|i| i as u32)
    }

    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        match builtin_typedef(h) {
            Some(t) => Some(t.clone()),
            None => self.ctx.type_def(h),
        }
    }

    fn ctor_arity(&self, ty: &str, ctor: &str) -> usize {
        if ty == "Option" {
            return usize::from(ctor == "Some");
        }
        self.type_def(ty).and_then(|td| td.variants.iter().flatten().find(|(n, _)| n == ctor).map(|(_, ts)| ts.len())).unwrap_or(0)
    }

    /// The types that have this constructor. `builtin.Less` is the language's own, whatever else
    /// has the short name here.
    fn types_with(&self, ctor: &str) -> Vec<String> {
        let own = ctor.strip_prefix("builtin.");
        let here = if own.is_some() { vec![] } else { self.ctx.ctors(ctor) };
        if here.is_empty() { builtin_ctor(own.unwrap_or(ctor)).into_iter().map(|c| c.0).collect() } else { here.into_iter().map(|c| c.0).collect() }
    }

    fn ctor_of(&self, name: &str, pos: Pos) -> RResult<(String, String)> {
        if let Some(c) = option_ctor(name) {
            return Ok(("Option".into(), c.into()));
        }
        let cs = self.ctx.ctors(name);
        if cs.is_empty()
            && let Some(b) = builtin_ctor(name)
        {
            return Ok(b);
        }
        if cs.len() > 1 {
            let names = self.ctx.all_names();
            let types: Vec<String> = cs
                .iter()
                .map(|(t, _)| names.iter().find(|n| self.ctx.type_(n).as_deref() == Some(t.as_str())).cloned().unwrap_or_else(|| "Type".into()))
                .collect();
            let span = Span::new(pos, Pos::new(pos.line, pos.col + jlen(name)));
            return Err(rerr(
                format!("constructor `{name}` is ambiguous"),
                pos,
                DiagParts::default().id("S0204").label(format!("{} types have a constructor named `{name}`", cs.len())).help(
                    types
                        .iter()
                        .map(|t| Help::fix(format!("qualify it: `{t}.{name}`"), vec![Edit { span, text: format!("{t}.{name}") }], Applicability::Maybe))
                        .collect(),
                ),
            ));
        }
        Ok(cs.into_iter().next().expect("one constructor"))
    }

    /// What a dotted path starts with, and how many of its parts that takes: a local, or the longest
    /// name that stands for a value here.
    fn head(&self, parts: &[String], scope: &[String], pos: Pos, whole: Option<Span>) -> RResult<Option<(Expr, usize)>> {
        if let Some(i) = Self::local(scope, &parts[0]) {
            return Ok(Some((Expr::new(ExprKind::Local { i }), 1)));
        }
        for n in (1..=parts.len()).rev() {
            let name = parts[..n].join(".");
            let found = |k: ExprKind| Ok(Some((Expr::new(k), n)));
            // `builtin.Text.chars`: the language's own, whatever else has the short name here.
            if let Some(k) = name.strip_prefix("builtin.").and_then(builtin_value) {
                return found(k);
            }
            if let Some(e) = ambiguous_err(self.ctx, &name, pos) {
                return Err(e);
            }
            if n < parts.len() && self.ctx.is_library(&name) {
                // `std.Text.chars` that std doesn't export: fall through to "unknown name".
                break;
            }
            if let Some(t) = self.ctx.term(&name) {
                return Ok(Some((t, n)));
            }
            if let Some(k) = builtin_function(&name) {
                return found(k);
            }
            if let Some(h) = self.ctx.type_(&name)
                && let Some(t) = self.ctx.type_def(&h)
            {
                if t.origin.is_some() {
                    return found(ExprKind::Origin { h });
                }
                if t.asset.is_some() {
                    return found(ExprKind::Asset { h });
                }
                if t.signal.is_some() {
                    return found(ExprKind::Signal { h });
                }
            }
            // A constructor's value has no fields, so that `Set.contains` isn't the `Set` of some type.
            if n == parts.len() && !self.types_with(&name).is_empty() {
                let (type_, ctor) = self.ctor_of(&name, pos)?;
                return found(ExprKind::Ctor { type_, ctor, args: vec![], as_fn: false });
            }
            if n >= 2 {
                // `Show.show`: a trait's method. The checker picks the impl from the argument types.
                let prefix = parts[..n - 1].join(".");
                let m = &parts[n - 1];
                if let Some(tk) = trait_key_of(self.ctx, &prefix) {
                    let def = trait_def_of(self.ctx, &tk).expect("trait");
                    let methods = || def.record.iter().flatten().map(|(x, _)| x);
                    if !methods().any(|x| x == m) {
                        return Err(rerr(
                            format!("trait `{prefix}` has no method `{m}`"),
                            pos,
                            DiagParts { span: whole, ..Default::default() }
                                .id("S0201")
                                .label("not a method of the trait")
                                .note(format!("its methods are {}", tick_list(methods()))),
                        ));
                    }
                    return found(ExprKind::Method { trait_: tk, m: m.clone(), d: None });
                }
                // `Fail.fail`: an operation of a local effect.
                if let Some(ek) = effect_key_of(self.ctx, &prefix) {
                    let def = effect_def_of(self.ctx, &ek).expect("effect");
                    let ops = || def.record.iter().flatten().map(|(x, _)| x);
                    if !ops().any(|x| x == m) {
                        return Err(rerr(
                            format!("effect `{prefix}` has no operation `{m}`"),
                            pos,
                            DiagParts { span: whole, ..Default::default() }
                                .id("S0201")
                                .label("not an operation of the effect")
                                .note(format!("its operations are {}", tick_list(ops()))),
                        ));
                    }
                    return found(ExprKind::Op { eff: ek, op: m.clone() });
                }
            }
        }
        Ok(None)
    }

    /// Resolve the dotted path `e`: local + fields, or the longest known top-level prefix + fields.
    fn path(&self, e: &SExpr, parts: &[String], scope: &[String], called: Option<Called>) -> RResult<Expr> {
        let pos = e.pos;
        let Some((mut base, used)) = self.head(parts, scope, pos, Some(sp(e)))? else {
            return Err(self.unknown(e, scope, called));
        };
        let whole = parts.join(".");
        let hides = (parts.len() > 1 && matches!(base.k, ExprKind::Local { .. }) && self.ctx.term(&whole).is_some()).then(|| whole.into_boxed_str());
        // Field names after the resolved prefix: `b.shape` where `b` is a local.
        for (i, field) in parts.iter().enumerate().skip(used) {
            let (of, name) = e.part_at(i);
            base = with_span(
                Expr::new(ExprKind::Field { e: Box::new(base), name: field.clone() }),
                NodeSpan { start: of.start, end: name.end, name: Some(name), inner: Some(of), hides: hides.clone(), ..Default::default() },
            );
        }
        Ok(base)
    }

    pub fn expr(&mut self, e: &SExpr, scope: &[String]) -> RResult<Expr> {
        let mut r = self.expr_inner(e, scope)?;
        if r.span.is_none() {
            let s = sp(e);
            r.span = Some(Arc::new(node(s.start, s.end)));
        }
        Ok(r)
    }

    fn with_clause<T>(&mut self, on: bool, f: impl FnOnce(&mut Self) -> T) -> T {
        let saved = self.in_clause;
        self.in_clause = on;
        let r = f(self);
        self.in_clause = saved;
        r
    }

    fn exprs(&mut self, es: &[SExpr], scope: &[String]) -> RResult<Vec<Expr>> {
        es.iter().map(|x| self.expr(x, scope)).collect()
    }

    fn expr_inner(&mut self, e: &SExpr, scope: &[String]) -> RResult<Expr> {
        let k = |k: ExprKind| Ok(Expr::new(k));
        match &e.kind {
            SExprKind::Int { v } => k(ExprKind::Lit { v: Value::from(*v), raw: false }),
            SExprKind::Text { v, raw } => k(ExprKind::Lit { v: Value::String(v.clone()), raw: *raw }),
            SExprKind::Bool { v } => k(ExprKind::Lit { v: Value::Bool(*v), raw: false }),
            SExprKind::Unit => k(ExprKind::Lit { v: Value::Null, raw: false }),
            SExprKind::FieldPath { names } => k(ExprKind::FieldPath { names: names.clone() }),
            SExprKind::Path { parts } => {
                let r = self.path(e, parts, scope, None)?;
                // A constructor with fields, not called: the constructor as a function (`List.map(xs, Some)`).
                if let ExprKind::Ctor { type_, ctor, args, .. } = &r.k
                    && args.is_empty()
                    && self.ctor_arity(type_, ctor) > 0
                {
                    return k(ExprKind::Ctor { type_: type_.clone(), ctor: ctor.clone(), args: vec![], as_fn: true });
                }
                Ok(r)
            }
            SExprKind::Call { f, args, using, pipe } => {
                let pipe = *pipe;
                if let SExprKind::Path { parts } = &f.kind
                    && parts.len() == 1
                    && parts[0] == "resume"
                    && Self::local(scope, "resume").is_none()
                    && (self.in_clause || self.ctx.term("resume").is_none())
                {
                    if !self.in_clause {
                        return Err(rerr(
                            "`resume` is only allowed in a handler's operation clause",
                            e.pos,
                            DiagParts::default()
                                .id("S0332")
                                .span(sp(e))
                                .label("not inside `op(x) => ...` of a `handle`")
                                .note("`resume(v)` gives `v` back to the code that performed the operation; it is the last thing a clause does"),
                        ));
                    }
                    if args.is_empty() || args.len() > 2 {
                        return Err(rerr(
                            "`resume` takes the value to give back, and optionally the handler's new state",
                            e.pos,
                            DiagParts::default().id("S0332").span(sp(e)).label("write `resume(v)` or `resume(v, newState)`"),
                        ));
                    }
                    let mut vs = self.exprs(args, scope)?.into_iter();
                    let v = Box::new(vs.next().expect("value"));
                    return k(ExprKind::Resume { v, s: vs.next().map(Box::new) });
                }
                let fx = match &f.kind {
                    SExprKind::Path { parts } => {
                        let r = self.path(f, parts, scope, Some(Called { args, call: e, piped: pipe }))?;
                        if r.span.is_some() { r } else { with_span(r, node(f.first(), f.end)) }
                    }
                    _ => self.expr(f, scope)?,
                };
                let args = self.exprs(args, scope)?;
                if let ExprKind::Ctor { type_, ctor, args: a0, .. } = &fx.k
                    && a0.is_empty()
                {
                    return k(ExprKind::Ctor { type_: type_.clone(), ctor: ctor.clone(), args, as_fn: false });
                }
                if let Some(us) = using.as_ref().filter(|u| !u.is_empty()) {
                    let mut out = Vec::new();
                    for u in us {
                        let x = self.expr(u, scope)?;
                        if !matches!(x.k, ExprKind::Ref { .. } | ExprKind::BRef { .. }) {
                            return Err(rerr(
                                "`using` takes the name of an impl",
                                u.pos,
                                DiagParts::default()
                                    .id("S0325")
                                    .span(sp(u))
                                    .label("not an impl")
                                    .help(vec![Help::msg("declare one with `impl name: Trait<Type> { ... }`")]),
                            ));
                        }
                        out.push(x);
                    }
                    return k(ExprKind::Call { f: Box::new(fx), args, using: Some(out), pipe });
                }
                // `e.pos` is where the parenthesis opens.
                let parentheses = Span { start: e.pos, end: e.end };
                Ok(with_span(
                    Expr::new(ExprKind::Call { f: Box::new(fx), args, using: None, pipe }),
                    NodeSpan { start: e.first(), end: e.end, inner: (!pipe).then_some(parentheses), ..Default::default() },
                ))
            }
            SExprKind::Field { e: inner, name } => {
                let x = self.expr(inner, scope)?;
                let end = e.end.unwrap_or(e.pos);
                let s = sp(e);
                Ok(with_span(
                    Expr::new(ExprKind::Field { e: Box::new(x), name: name.clone() }),
                    NodeSpan {
                        start: s.start,
                        end: s.end,
                        name: Some(Span::new(Pos::new(end.line, end.col - jlen(name)), end)),
                        inner: Some(inner.whole()),
                        ..Default::default()
                    },
                ))
            }
            SExprKind::Binop { op, l, r } => {
                let left = l.whole();
                let l = self.expr(l, scope)?;
                let r = self.expr(r, scope)?;
                let s = sp(e);
                Ok(with_span(
                    Expr::new(ExprKind::Call {
                        f: Box::new(Expr::new(ExprKind::Builtin { name: binop_name(op), d: None })),
                        args: vec![l, r],
                        using: None,
                        pipe: false,
                    }),
                    NodeSpan {
                        start: s.start,
                        end: s.end,
                        op: Some(Span::new(e.pos, Pos::new(e.pos.line, e.pos.col + jlen(op)))),
                        inner: Some(left),
                        ..Default::default()
                    },
                ))
            }
            SExprKind::Unop { op, e: inner } => {
                let x = self.expr(inner, scope)?;
                let name = if op == "-" { "neg" } else { "!" };
                let call = ExprKind::Call { f: Box::new(Expr::new(ExprKind::Builtin { name: name.into(), d: None })), args: vec![x], using: None, pipe: false };
                Ok(with_span(Expr::new(call), NodeSpan { start: e.first(), end: e.end, inner: Some(inner.whole()), ..Default::default() }))
            }
            SExprKind::If { c, t, e: el } => {
                let c = self.expr(c, scope)?;
                let t = self.expr(t, scope)?;
                let el = self.expr(el, scope)?;
                k(ExprKind::If { c: Box::new(c), t: Box::new(t), e: Box::new(el) })
            }
            SExprKind::Block { stmts, result } => {
                let mut block = self.block(stmts, result.as_deref(), scope, None)?;
                if !stmts.is_empty()
                    && let Some(first) = &mut block.span
                {
                    Arc::make_mut(first).inner = Some(sp(e));
                }
                Ok(block)
            }
            SExprKind::Match { scrut, cases, trailing_comma } => {
                let scrut = self.expr(scrut, scope)?;
                let mut out = Vec::new();
                for c in cases {
                    let pat = self.pat(&c.pat)?;
                    let mut binds = Vec::new();
                    collect_binds(&c.pat, &mut binds);
                    let mut inner = scope.to_vec();
                    inner.extend(binds);
                    let body = self.expr(&c.body, &inner)?;
                    out.push(Case { pat, body, span: c.start.map(|s| Span { start: s, end: c.end }) });
                }
                let s = sp(e);
                Ok(with_span(
                    Expr::new(ExprKind::Match { scrut: Box::new(scrut), cases: out, let_else: false }),
                    NodeSpan { start: s.start, end: s.end, trailing_comma: trailing_comma.unwrap_or(false), ..Default::default() },
                ))
            }
            SExprKind::Lam { params, body } => {
                let ps = params
                    .iter()
                    .map(|p| {
                        // A parameter without a type gets a placeholder the checker replaces.
                        no_label(&p.ty, NoLabel::Lambda)?;
                        let t = if p.inferred { Type::Var { id: shadow_core::ast::UNWRITTEN } } else { resolve_type(&p.ty, self.ctx, None, &self.tnames)? };
                        Ok(Param { n: p.name.clone(), t, inferred: p.inferred })
                    })
                    .collect::<RResult<Vec<_>>>()?;
                let mut inner = scope.to_vec();
                inner.extend(params.iter().map(|p| p.name.clone()));
                let b = self.with_clause(false, |r| r.expr(body, &inner))?;
                let s = sp(e);
                Ok(with_span(
                    Expr::new(ExprKind::Lam { params: ps, body: Box::new(b) }),
                    NodeSpan {
                        start: s.start,
                        end: s.end,
                        params: Some(params.iter().map(|p| name_span(p.pos, &p.name).unwrap_or(s)).collect()),
                        ..Default::default()
                    },
                ))
            }
            SExprKind::List { items } => {
                let items = self.exprs(items, scope)?;
                k(ExprKind::List { items })
            }
            SExprKind::Record { type_name, fields, base, short } => {
                // A builtin record anyone may build (Passkey, CookieOptions), unless a type of the program has its name.
                let may_build = |h: &String| builtin_typedef(h).is_none_or(|td| td.record.is_some() && td.opaque.is_none() && !td.trait_ && !td.effect);
                let Some(h) = type_named(self.ctx, type_name).filter(may_build) else {
                    let span = Span::new(e.pos, Pos::new(e.pos.line, e.pos.col + jlen(type_name)));
                    return Err(unknown_record(self.ctx, type_name, span));
                };
                if let Some(b) = base {
                    return self.record_update(e, type_name, fields, b, &h, scope, short);
                }
                let fs = fields.iter().map(|(f, x)| Ok((f.clone(), self.expr(x, scope)?))).collect::<RResult<Vec<_>>>()?;
                let mut short = short.clone();
                short.sort_by(|a, b| js_cmp(a, b));
                k(ExprKind::Record { type_: h, fields: fs, short })
            }
            SExprKind::Hole { name } => k(ExprKind::Hole { name: name.clone() }),
            SExprKind::Try { e: inner } => {
                let x = self.expr(inner, scope)?;
                k(ExprKind::Try { e: Box::new(x) })
            }
            SExprKind::Handle { .. } => self.handle(e, scope),
        }
    }

    /// `T { f: x, ..base }` is sugar: each field of `T` not written becomes `base.g`.
    #[allow(clippy::too_many_arguments)]
    fn record_update(
        &mut self,
        e: &SExpr,
        type_name: &str,
        fields: &[(String, SExpr)],
        base: &SExpr,
        h: &str,
        scope: &[String],
        short: &[String],
    ) -> RResult<Expr> {
        let td = self.type_def(h);
        let span = Span::new(e.pos, Pos::new(e.pos.line, e.pos.col + jlen(type_name)));
        let rec_fields = match &td {
            Some(td) if td.record.is_some() && !td.trait_ && !td.effect => td.record.clone().unwrap(),
            _ => {
                return Err(rerr(
                    format!("`{type_name}` is not a record type, so `..` has no fields to copy"),
                    e.pos,
                    DiagParts::default().id("S0314").span(span).label("not a record"),
                ));
            }
        };
        let written: HashSet<&String> = fields.iter().map(|(f, _)| f).collect();
        let rest: Vec<String> = rec_fields.iter().map(|(f, _)| f.clone()).filter(|f| !written.contains(f)).collect();
        if rest.is_empty() {
            return Err(rerr(
                format!("`..` copies nothing: every field of `{type_name}` is already written"),
                base.pos,
                DiagParts::default().id("S0314").span(sp(base)).label("nothing left to copy").help(vec![Help::msg("remove the `..`")]),
            ));
        }
        let local = matches!(&base.kind, SExprKind::Path { parts } if parts.len() == 1 && Self::local(scope, &parts[0]).is_some());
        let mut name = "base".to_string();
        let mut i = 2;
        while !local && scope.contains(&name) {
            name = format!("base{i}");
            i += 1;
        }
        let mut inner = scope.to_vec();
        if !local {
            inner.push(name.clone());
        }
        let b = if local { self.expr(base, scope)? } else { Expr::new(ExprKind::Local { i: 0 }) };
        let mut fs = fields.iter().map(|(f, x)| Ok((f.clone(), self.expr(x, &inner)?))).collect::<RResult<Vec<_>>>()?;
        fs.extend(rest.into_iter().map(|f| (f.clone(), Expr::new(ExprKind::Field { e: Box::new(b.clone()), name: f }))));
        let mut short = short.to_vec();
        short.sort_by(|a, b| js_cmp(a, b));
        let rec = Expr::new(ExprKind::Record { type_: h.to_string(), fields: fs, short });
        if local {
            return Ok(rec);
        }
        let value = self.expr(base, scope)?;
        Ok(Expr::new(ExprKind::Let { n: name, t: None, value: Box::new(value), body: Box::new(rec), fields: 0 }))
    }

    fn handle(&mut self, e: &SExpr, scope: &[String]) -> RResult<Expr> {
        let SExprKind::Handle { body, eff, eff_args, eff_pos, state, clauses } = &e.kind else { unreachable!() };
        // A granted effect that can be undone may be wrapped: its clauses forward to the handler
        // outside, and the `handle` still performs the effect (see the checker).
        let wrap = effect_key_of(self.ctx, eff).is_none() && effect_info(eff).is_some();
        let eff_span = Span::new(*eff_pos, Pos::new(eff_pos.line, eff_pos.col + jlen(eff)));
        if wrap {
            if wrappable_ops(eff).is_empty() {
                let undoable = effect_info(eff).is_some_and(|i| i.reversible);
                return Err(rerr(
                    format!("`{eff}` can't be wrapped by a handler"),
                    *eff_pos,
                    DiagParts::default()
                        .id("S0330")
                        .span(eff_span)
                        .label(if undoable { "it has no operations a handler can wrap" } else { "it can't be undone" })
                        .note(if undoable {
                            "a handler wraps operations whose types are fixed, such as `Db.get`".to_string()
                        } else {
                            format!("`{eff}` always goes to the environment, so code that was approved to perform it really does")
                        }),
                ));
            }
            if !eff_args.is_empty() {
                return Err(rerr(
                    format!("a handler wraps all of `{eff}`"),
                    *eff_pos,
                    DiagParts::default()
                        .id("S0330")
                        .span(eff_span)
                        .label("no type arguments here")
                        .note("write `handle ... with Db { .. }`; the operations it wraps keep their own narrowing"),
                ));
            }
        }
        let Some(h) = (if wrap { Some(eff.clone()) } else { effect_key_of(self.ctx, eff) }) else {
            let mut known: Vec<String> = self.ctx.all_names().into_iter().filter(|n| effect_key_of(self.ctx, n).is_some()).collect();
            known.push("Fail".into());
            let near = suggest(eff, &known).into_iter().next();
            let fix = |s: String| {
                Help::fix(format!("a local effect with a similar name exists: `{s}`"), vec![Edit { span: eff_span, text: s }], Applicability::Maybe)
            };
            return Err(err(
                "resolve",
                format!("`{eff}` is not a local effect"),
                Some(*eff_pos),
                detail(&[("name", json!(eff))]),
                DiagParts::default()
                    .id("S0330")
                    .span(eff_span)
                    .label("expected an effect declared with `effect`")
                    .note("granted effects such as `Db` or `Net` are handled by the environment, never by the program")
                    .help(near.map(fix).into_iter().collect()),
            ));
        };
        let (args, ops): (Option<Vec<Type>>, Vec<(String, Type)>) = if wrap {
            (None, wrappable_ops(eff))
        } else {
            let td = effect_def_of(self.ctx, &h).expect("effect");
            (effect_args(self.ctx, &h, eff, eff_args, &self.tnames.clone(), eff_span, true)?, td.record.clone().unwrap_or_default())
        };
        let state_names: Vec<String> = state.iter().map(|s| s.name.clone()).collect();
        let mut out: Vec<HandleClause> = Vec::new();
        let mut ret: Option<HandleClause> = None;
        let mut seen: HashSet<String> = HashSet::new();
        let bad = |p: Pos, msg: String, label: &str, notes: Vec<String>| rerr(msg, p, DiagParts::default().id("S0331").label(label).notes(notes));
        for c in clauses {
            if !seen.insert(c.op.clone()) {
                return Err(bad(c.pos, format!("`{}` is handled twice", c.op), "second clause", vec![]));
            }
            let mut inner = scope.to_vec();
            inner.extend(state_names.iter().cloned());
            inner.extend(c.names.iter().cloned());
            if c.op == "return" {
                if c.names.len() != 1 {
                    return Err(bad(c.pos, "the `return` clause takes one parameter, the body's value".into(), "write `return(v) => ...`", vec![]));
                }
                let b = self.with_clause(false, |r| r.expr(&c.body, &inner))?;
                ret = Some(HandleClause { op: "return".into(), names: c.names.clone(), body: b });
                continue;
            }
            let Some((_, Type::Fn { params: sig_params, .. })) = ops.iter().find(|(n, _)| *n == c.op) else {
                return Err(bad(
                    c.pos,
                    format!("effect `{eff}` has no operation `{}`", c.op),
                    "not an operation",
                    vec![format!("its operations are {}", tick_list(ops.iter().map(|(n, _)| n)))],
                ));
            };
            if c.names.len() != sig_params.len() {
                return Err(bad(
                    c.pos,
                    format!(
                        "`{}` takes {} parameter{}, the clause names {}",
                        c.op,
                        sig_params.len(),
                        if sig_params.len() == 1 { "" } else { "s" },
                        c.names.len()
                    ),
                    "one name per parameter",
                    vec![],
                ));
            }
            let b = self.with_clause(true, |r| r.expr(&c.body, &inner))?;
            out.push(HandleClause { op: c.op.clone(), names: c.names.clone(), body: b });
        }
        // A wrapping handler passes the operations it has no clause for straight on.
        let missing: Vec<&(String, Type)> = ops.iter().filter(|(o, _)| !wrap && !seen.contains(o)).collect();
        if !missing.is_empty() {
            let adds: Vec<String> = missing
                .iter()
                .map(|(m, t)| {
                    let n = match t {
                        Type::Fn { params, .. } => params.len(),
                        _ => 0,
                    };
                    format!("`{m}({}) => ...`", (1..=n).map(|i| format!("x{i}")).collect::<Vec<_>>().join(", "))
                })
                .collect();
            return Err(rerr(
                format!("the handler does not handle {}", tick_list(missing.iter().map(|(m, _)| m))),
                e.pos,
                DiagParts::default()
                    .id("S0331")
                    .span(sp(e))
                    .label(format!("every operation of `{eff}` needs a clause"))
                    .help(vec![Help::msg(format!("add {}", adds.join(" and ")))]),
            ));
        }
        out.sort_by(|a, b| js_cmp(&a.op, &b.op));
        let state = match state {
            Some(s) => {
                let init = self.with_clause(false, |r| r.expr(&s.init, scope))?;
                let t = match &s.ty {
                    Some(t) => {
                        no_label(t, NoLabel::State)?;
                        Some(resolve_type(t, self.ctx, None, &self.tnames)?)
                    }
                    None => None,
                };
                Some(Box::new(HandleState { n: s.name.clone(), init: Box::new(init), t }))
            }
            None => None,
        };
        let body = self.with_clause(false, |r| r.expr(body, scope))?;
        Ok(Expr::new(ExprKind::Handle { eff: h, args, state, body: Box::new(body), ops: out, ret: ret.map(Box::new) }))
    }

    fn block(&mut self, stmts: &[SStmt], result: Option<&SExpr>, scope: &[String], last_semi: Option<Pos>) -> RResult<Expr> {
        let Some((s, rest)) = stmts.split_first() else {
            if let Some(r) = result {
                return self.expr(r, scope);
            }
            let unit = Expr::new(ExprKind::Lit { v: Value::Null, raw: false });
            return Ok(match last_semi {
                Some(p) => with_span(unit, NodeSpan { start: p, end: Some(Pos::new(p.line, p.col + 1)), semi: true, ..Default::default() }),
                None => unit,
            });
        };
        match s {
            SStmt::Let { name, ty, value, pos, name_pos, end } => {
                ty.iter().try_for_each(|t| no_label(t, NoLabel::Let))?;
                let t = ty.as_ref().map(|t| resolve_type(t, self.ctx, None, &self.tnames)).transpose()?;
                let v = self.expr(value, scope)?;
                let mut inner = scope.to_vec();
                inner.push(name.clone());
                let body = self.block(rest, result, &inner, None)?;
                Ok(with_span(
                    Expr::new(ExprKind::Let { n: name.clone(), t, value: Box::new(v), body: Box::new(body), fields: 0 }),
                    NodeSpan { start: *pos, end: *end, stmt: true, name: name_span(*name_pos, name), value: Some(sp(value)), ..Default::default() },
                ))
            }
            SStmt::LetElse { pat, value, els, pos, end } => {
                let v = self.expr(value, scope)?;
                let p = self.pat(pat)?;
                let mut binds = Vec::new();
                collect_binds(pat, &mut binds);
                let mut inner = scope.to_vec();
                inner.extend(binds);
                let rest_body = self.block(rest, result, &inner, None)?;
                let els = self.expr(els, scope)?;
                let cases = vec![Case { pat: p, body: rest_body, span: None }, Case { pat: Pat::Wild, body: els, span: None }];
                Ok(with_span(
                    Expr::new(ExprKind::Match { scrut: Box::new(v), cases, let_else: true }),
                    NodeSpan { start: *pos, end: *end, stmt: true, value: Some(sp(value)), ..Default::default() },
                ))
            }
            SStmt::LetFields { fields, value, pos, end } => {
                let v = self.expr(value, scope)?;
                let mut inner = scope.to_vec();
                inner.push("_".into());
                inner.extend(fields.iter().map(|f| f.1.clone()));
                let mut body = self.block(rest, result, &inner, None)?;
                // Field k is read from the held value, which k names bound since sit above.
                for (k, (field, name, _)) in fields.iter().enumerate().rev() {
                    let read = Expr::new(ExprKind::Field { e: Box::new(Expr::new(ExprKind::Local { i: k as u32 })), name: field.clone() });
                    body = Expr::new(ExprKind::Let { n: name.clone(), t: None, value: Box::new(read), body: Box::new(body), fields: 0 });
                }
                Ok(with_span(
                    Expr::new(ExprKind::Let { n: "_".into(), t: None, value: Box::new(v), body: Box::new(body), fields: fields.len() as u32 }),
                    NodeSpan { start: *pos, end: *end, stmt: true, value: Some(sp(value)), ..Default::default() },
                ))
            }
            SStmt::Expr { e, semi } => {
                let v = self.expr(e, scope)?;
                let mut inner = scope.to_vec();
                inner.push("_".into());
                let body = self.block(rest, result, &inner, if rest.is_empty() { *semi } else { None })?;
                let end = match semi {
                    Some(p) => Some(Pos::new(p.line, p.col + 1)),
                    None => e.end,
                };
                Ok(with_span(
                    Expr::new(ExprKind::Let { n: "_".into(), t: None, value: Box::new(v), body: Box::new(body), fields: 0 }),
                    NodeSpan { start: e.first(), end, stmt: true, value: Some(sp(e)), ..Default::default() },
                ))
            }
        }
    }

    fn pat(&self, p: &SPat) -> RResult<Pat> {
        Ok(match p {
            SPat::Wild => Pat::Wild,
            SPat::Bind { name } => Pat::Bind { n: name.clone() },
            SPat::Lit { v, at } => Pat::Lit { v: lit_value(v), span: Some(*at) },
            SPat::Ctor { name, args, pos } => {
                let span = Span::new(*pos, Pos::new(pos.line, pos.col + jlen(name)));
                let types = self.types_with(name);
                if types.is_empty() {
                    return Err(self.unknown_ctor(name, span));
                }
                // The scrutinee's type picks the constructor, so a bare name is enough here.
                let (of, ctor) = name.rsplit_once('.').map_or((vec![], name.as_str()), |(_, ctor)| (types, ctor));
                Pat::Ctor { ctor: ctor.into(), args: args.iter().map(|a| self.pat(a)).collect::<RResult<_>>()?, span: Some(span), of }
            }
        })
    }
}

pub fn collect_binds(p: &SPat, out: &mut Vec<String>) {
    match p {
        SPat::Bind { name } => out.push(name.clone()),
        SPat::Ctor { args, .. } => {
            for a in args {
                collect_binds(a, out);
            }
        }
        _ => {}
    }
}
