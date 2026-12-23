//! Text projection: render types and stored definitions back to Shadowlang
//! source. Names are resolved at view time, so a
//! rename shows up everywhere at once.

use crate::attributes;
use crate::core::{
    copied_from, eff_param_index, is_builtin_typedef, is_eff_param, is_local_eff, map_children, msg_only_param, parse_local_eff, pat_binds, spread_from,
    unversioned, walk_expr, walk_type, written_scalar,
};
use crate::parser::bin_prec;
use crate::resolve::{NameCtx, value_named};
use serde_json::Value;
use shadow_core::ast::{Case, Def, Expr, ExprKind, HandleClause, HandleState, Label, LibDef, Param, Pat, TParam, TableDef, TermDef, Type, TypeDef};
use shadow_core::short_hash;
use shadow_core::text::{acts, plain};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Names for hashes, at view time.
pub trait Names {
    fn term(&self, h: &str) -> Option<String>;
    fn type_(&self, h: &str) -> Option<String>;
    /// What a table is called, by the name it was made with (which is how effects name it).
    fn table(&self, _made: &str) -> Option<String> {
        None
    }
    /// How code that refers to a definition by name (rather than by hash) shows that name.
    fn written(&self, name: &str) -> String {
        name.to_string()
    }
    /// What names stand for where the code is read, if that is known. A name then prints in the
    /// shortest way that reads back as what it is printed for.
    fn reader(&self) -> Option<&dyn NameCtx> {
        None
    }
}

/// The shortest way a file with these imports writes a full name.
pub fn shorten(full: &str, imports: &[crate::surface::Import]) -> String {
    let mut best: Option<(usize, String)> = None;
    for i in imports {
        let short = if full == i.full {
            i.short.clone()
        } else if let Some(rest) = full.strip_prefix(i.full.as_str()).and_then(|r| r.strip_prefix('.')) {
            format!("{}.{rest}", i.short)
        } else {
            continue;
        };
        if best.as_ref().is_none_or(|(len, _)| i.full.len() > *len) {
            best = Some((i.full.len(), short));
        }
    }
    best.map(|(_, s)| s).unwrap_or_else(|| full.to_string())
}

/// No names: every hash prints short.
pub struct NoNames;
impl Names for NoNames {
    fn term(&self, _: &str) -> Option<String> {
        None
    }
    fn type_(&self, _: &str) -> Option<String> {
        None
    }
}

/// A function's implicit message parameter (bare `Html` in its signature).
pub const IMPLICIT_MSG: &str = "\u{0}msg";
/// Marks a type printed in a signature where a bare `Html` stands for something else, so that `Html<Never>` is written out.
pub const IN_SIGNATURE: &str = "\u{0}sig";

/// `tparams` names the type parameters in scope, so `param` types print as the names the author wrote.
pub fn print_type(t: &Type, names: &dyn Names, self_name: Option<&str>, tparams: &[String]) -> String {
    print_labelled(t, names, self_name, tparams, None)
}

/// The labels of a type where it is declared.
#[derive(Clone)]
struct Labels<'a> {
    /// Those of the declaration, by where they are (`TermLabels::inside`).
    all: Option<&'a BTreeMap<String, Label>>,
    /// Where the type is.
    at: String,
    /// The label of the type as a whole.
    whole: Option<Label>,
}

impl<'a> Labels<'a> {
    fn new(all: Option<&'a BTreeMap<String, Label>>, at: String, whole: Option<Label>) -> Labels<'a> {
        Labels { all, at, whole }
    }

    /// Those of a field or an operation's part, which has its own label under its name.
    fn of(all: Option<&'a BTreeMap<String, Label>>, at: String) -> Labels<'a> {
        let whole = all.and_then(|l| l.get(&at)).copied();
        Labels { all, at, whole }
    }

    fn step(&self, step: String) -> Labels<'a> {
        Labels { all: self.all, at: format!("{}{step}", self.at), whole: None }
    }

    /// Those of what a function type takes or gives back. A label on all of the function is on these.
    fn part(&self, step: String) -> Labels<'a> {
        let of = Labels::of(self.all, format!("{}{step}", self.at));
        Labels { whole: of.whole.max(self.whole), ..of }
    }
}

fn print_labelled(t: &Type, names: &dyn Names, self_name: Option<&str>, tparams: &[String], labels: Option<Labels>) -> String {
    let p = |x: &Type, l: Option<Labels>| print_labelled(x, names, self_name, tparams, l);
    let step = |i: usize| labels.as_ref().map(|l| l.step(format!("<{i}>")));
    if let Some(eff) = t.as_effects() {
        return print_effect_set(eff, tparams, Some(names));
    }
    if let Type::Fn { params, ret, eff } = t {
        let ps: Vec<String> = params.iter().enumerate().map(|(i, x)| p(x, labels.as_ref().map(|l| l.part(format!("({i})"))))).collect();
        return format!("fn({}) -> {}{}", ps.join(", "), p(ret, labels.as_ref().map(|l| l.part("()".into()))), effs(ret, eff, tparams, Some(names)));
    }
    let args_of = |args: &Option<Vec<Type>>| match args {
        Some(a) if !a.is_empty() => format!("<{}>", a.iter().enumerate().map(|(i, x)| p(x, step(i))).collect::<Vec<_>>().join(", ")),
        _ => String::new(),
    };
    let text = match t {
        Type::List { a } => format!("List<{}>", p(a, step(0))),
        Type::Option { a } => format!("Option<{}>", p(a, step(0))),
        Type::Named { h, args } => {
            // `Html<Never>` prints bare, and so does a function's implicit message parameter.
            let mut bare = false;
            if (h == "Html" || h == "Attribute") && args.as_ref().is_some_and(|a| a.len() == 1) {
                let m = &args.as_ref().unwrap()[0];
                bare = match m {
                    Type::Never => !tparams.iter().any(|x| x == IN_SIGNATURE),
                    Type::Param { i } => tparams.get(*i as usize).is_some_and(|x| x == IMPLICIT_MSG),
                    _ => false,
                };
            }
            // `Router<Unit>` prints bare: a router that needs no guard's value.
            bare |= (h == "Router" || h == "Route") && matches!(args.as_deref(), Some([Type::Unit]));
            type_name(h, names) + &if bare { String::new() } else { args_of(args) }
        }
        Type::SelfRef { args } => format!("{}{}", self_name.unwrap_or("Self"), args_of(args)),
        Type::Fn { .. } => unreachable!("printed above"),
        Type::Param { i } => tparams.get(*i as usize).cloned().unwrap_or_else(|| format!("t{i}")),
        Type::Var { .. } => "_".into(),
        Type::Gen { n } => n.clone(),
        Type::Int => "Int".into(),
        Type::Text => "Text".into(),
        Type::Bool => "Bool".into(),
        Type::Unit => "Unit".into(),
        Type::Request => "Request".into(),
        Type::Response => "Response".into(),
        Type::Json => "Json".into(),
        Type::Never => if names.reader().is_some_and(|r| r.type_("Never").is_some()) { "builtin.Never" } else { "Never" }.into(),
    };
    text + lab(labels.and_then(|l| l.whole))
}

/// A function's effects, as they follow the type that it gives: ` / {Db}`.
pub fn effs(ret: &Type, e: &[String], tparams: &[String], names: Option<&dyn Names>) -> String {
    let mut out = String::new();
    if e.is_empty() {
        return out;
    }
    // Effects are read as those of the last function before them that has none yet. So one that is
    // given, and has none, says so: `fn() -> Int / {} / {Db}`.
    let mut given = ret;
    while let Type::Fn { ret, eff, .. } = given
        && eff.is_empty()
    {
        out += " / {}";
        given = ret;
    }
    out + " / " + &print_effect_set(e, tparams, names)
}

/// `{Db, e}`: a set of effects, after a function's type or as a type argument.
fn print_effect_set(e: &[String], tparams: &[String], names: Option<&dyn Names>) -> String {
    format!("{{{}}}", e.iter().map(|x| print_effect(x, tparams, names)).collect::<Vec<_>>().join(", "))
}

/// One effect of a set: a granted effect's name, an effect parameter, or a local effect with its type arguments.
pub fn print_effect(x: &str, tparams: &[String], names: Option<&dyn Names>) -> String {
    if is_eff_param(x) {
        let i = eff_param_index(x);
        return tparams.get(i).cloned().unwrap_or_else(|| if i > 0 { format!("e{i}") } else { "e".into() });
    }
    if let Some((base, h)) = crate::core::origin_eff(x)
        && shadow_core::hash::is_hash_like(h)
    {
        return format!("{base}<{}>", names.and_then(|n| n.type_(h)).unwrap_or_else(|| short_hash(h)));
    }
    if let Some(n) = crate::core::table_eff(x).and_then(|made| names?.table(made)) {
        return format!("Db<{n}>");
    }
    if is_local_eff(x) {
        let (h, args) = parse_local_eff(x);
        let n = type_name(&h, names.unwrap_or(&NoNames));
        return match names {
            Some(names) if !args.is_empty() => format!("{n}<{}>", args.iter().map(|a| print_type(a, names, None, tparams)).collect::<Vec<_>>().join(", ")),
            _ => n,
        };
    }
    x.to_string()
}

/// The name of a type, trait or effect from its key (a hash, or a builtin's name).
pub fn type_name(key: &str, names: &dyn Names) -> String {
    if crate::core::effect_info(key).is_some() {
        return key.to_string();
    }
    names.type_(key).unwrap_or_else(|| if is_builtin_typedef(key) { key.to_string() } else { short_hash(key) })
}

/// A function's signature as a type, with its type parameters in front: `<a: Show> fn(List<a>) -> Option<a>`.
/// `Html` is written as the function's source has it.
pub fn print_sig(d: &TermDef, names: &dyn Names) -> String {
    let reads = Reads::new(d);
    let Type::Fn { params, ret, eff } = &d.sig else { return print_type(&d.sig, names, None, &reads.all) };
    let own = print_tparams(&reads.own, d.tparams.as_deref(), Some(names));
    let ps: Vec<String> = params.iter().map(|t| print_type(t, names, None, &reads.params)).collect();
    let gives = print_type(ret, names, None, &reads.ret);
    format!("{own}{}fn({}) -> {gives}{}", if own.is_empty() { "" } else { " " }, ps.join(", "), effs(ret, eff, &reads.all, Some(names)))
}

/// `<a, b: Show + Eq>` for a generic definition.
pub fn print_tparams(tps: &[String], params: Option<&[TParam]>, names: Option<&dyn Names>) -> String {
    if tps.is_empty() {
        return String::new();
    }
    let one = |(i, n): (usize, &String)| {
        let bs: &[String] = params.and_then(|p| p.get(i)).and_then(|p| p.bounds.as_deref()).unwrap_or_default();
        match names {
            Some(names) if !bs.is_empty() => format!("{n}: {}", bs.iter().map(|b| type_name(b, names)).collect::<Vec<_>>().join(" + ")),
            _ => n.clone(),
        }
    };
    format!("<{}>", tps.iter().enumerate().map(one).collect::<Vec<_>>().join(", "))
}

// ---------- definitions ----------

fn js_len(s: &str) -> usize {
    s.encode_utf16().count()
}

/// `JSON.stringify` of a literal: numbers as JavaScript writes them, and nothing in a text that
/// makes the code around it look like other code.
fn lit_text(v: &Value) -> String {
    if let Value::Number(n) = v {
        // Builds before 1.0 stored a number above 2^53 as the nearest double. It runs as this Int.
        return n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or_default() as i64).to_string();
    }
    let t = shadow_core::canonical(v);
    // `${` inside text starts an interpolation, so text that holds those characters escapes them.
    let t = if v.is_string() && t.contains("${") { t.replace("${", "\\${") } else { t };
    plain(&t).into_owned()
}

fn tps_of(d: &TermDef) -> Vec<String> {
    d.tparams.iter().flatten().enumerate().map(|(i, x)| if x.n.is_empty() { format!("t{i}") } else { x.n.clone() }).collect()
}

fn comp_of(h: &str) -> &str {
    h.rfind('.').map_or(h, |i| &h[..i])
}

/// A stored definition as source text, as `shadow view` shows it.
pub fn print_def(name: &str, d: &Def, h: &str, names: &dyn Names) -> String {
    match d {
        Def::Type(t) if t.trait_ || t.effect => print_trait(name, t, names),
        Def::Type(t) => print_type_def(name, t, names),
        Def::Table(t) => print_table_def(name, t, h, names),
        Def::Lib(l) => print_lib_def(name, l),
        Def::Fn(t) if t.impl_.is_some() => print_impl(name, t, h, names),
        Def::Test(t) if t.impl_.is_some() => print_impl(name, t, h, names),
        Def::Fn(t) => print_term(name, t, false, h, names),
        Def::Test(t) => print_term(name, t, true, h, names),
    }
}

/// A pinned library. Not source: libraries change only through `shadow lib`.
fn print_lib_def(alias: &str, d: &LibDef) -> String {
    let ex = exported(alias, d, |_| true);
    format!("{}\n// exports: {}", pin_lines(alias, d), if ex.is_empty() { "(none)".to_string() } else { ex.join(", ") })
}

/// A pinned library for a review, which has the version it takes the place of, or gives way to,
/// `beside` it: of what it exports only the names which that one lacks, a line for each.
pub fn print_pin(alias: &str, d: &LibDef, beside: Option<&LibDef>) -> String {
    let own = beside.map(|b| exported(alias, d, |n| !b.exports.contains_key(n))).unwrap_or_default();
    std::iter::once(pin_lines(alias, d)).chain(own.iter().map(|n| format!("// exports {n}"))).collect::<Vec<_>>().join("\n")
}

fn pin_lines(alias: &str, d: &LibDef) -> String {
    let signed = if d.human { " (signed with a security key)" } else { "" };
    format!("// library {alias} = {} {}, published by {}{signed}\n// allowed effects: {{{}}}", d.name, d.version, d.publisher, d.allow.join(", "))
}

/// These of the names a library exports, as code that uses it calls them.
fn exported(alias: &str, d: &LibDef, which: impl Fn(&str) -> bool) -> Vec<String> {
    let mut names: Vec<&String> = d.exports.keys().filter(|n| which(n)).collect();
    names.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    names.into_iter().map(|n| format!("{alias}.{n}")).collect()
}

const ARG_NAMES: [&str; 6] = ["x", "y", "z", "w", "v", "u"];

fn print_trait(name: &str, d: &TypeDef, names: &dyn Names) -> String {
    let tps: Vec<String> = d.params.clone().unwrap_or_else(|| if d.effect { vec![] } else { vec!["a".into()] });
    let ms: Vec<String> = d
        .record
        .iter()
        .flatten()
        .map(|(m, t)| match t {
            Type::Fn { params, ret, eff } => {
                let ps: Vec<String> = params
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        let labels = Labels::of(d.labels.as_ref(), format!("{m}({i})"));
                        format!("{}: {}", ARG_NAMES.get(i).map_or(format!("x{i}"), |s| s.to_string()), print_labelled(p, names, None, &tps, Some(labels)))
                    })
                    .collect();
                let gives = print_labelled(ret, names, None, &tps, Some(Labels::of(d.labels.as_ref(), format!("{m}()"))));
                format!("  fn {m}({}): {gives}{}", ps.join(", "), effs(ret, eff, &tps, Some(names)))
            }
            _ => format!("  fn {m}(): {}", print_type(t, names, None, &tps)),
        })
        .collect();
    if d.effect {
        return format!("effect {name}{} {{\n{}\n}}", if tps.is_empty() { String::new() } else { format!("<{}>", tps.join(", ")) }, ms.join("\n"));
    }
    if ms.is_empty() {
        return format!("trait {name}<{}> {{}}", tps[0]);
    }
    format!("trait {name}<{}> {{\n{}\n}}", tps[0], ms.join("\n"))
}

/// An impl, as written: each method's declared return type is the annotation the resolver wrapped its body in.
fn print_impl(name: &str, d: &TermDef, h: &str, names: &dyn Names) -> String {
    let tps = tps_of(d);
    let p = Printer::new(names, h, &tps);
    let d = &TermDef { body: p.unhidden(d.body.clone()), ..d.clone() };
    let Type::Fn { ret, .. } = &d.sig else { return String::new() };
    let Type::Named { h: th, args } = &**ret else { return String::new() };
    let arg0 = args.as_ref().and_then(|a| a.first()).map(|a| print_type(a, names, None, &tps)).unwrap_or_default();
    let head = format!("{}<{arg0}>", type_name(th, names));
    let named = d.impl_.as_ref().is_some_and(|i| i.named);
    let intro = format!("impl{} {}{head}", print_tparams(&tps, d.tparams.as_deref(), Some(names)), if named { format!("{name}: ") } else { String::new() });
    let ExprKind::Lam { body: rec, .. } = &d.body.k else { return intro };
    let fields: &[(String, Expr)] = match &rec.k {
        ExprKind::Record { fields, .. } => fields,
        _ => &[],
    };
    let ms: Vec<String> = fields
        .iter()
        .map(|(m, lam)| {
            let ExprKind::Lam { params, body: b } = &lam.k else { return format!("  fn {m}(): _ {{ {} }}", p.expr(lam, &[], 2)) };
            let ps: Vec<String> = params.iter().map(|x| format!("{}: {}", x.n, print_type(&x.t, names, None, &tps))).collect();
            let scope: Vec<String> = params.iter().map(|x| x.n.clone()).collect();
            let scalar = if th == "Encode" { written_scalar(b) } else { None };
            let (rt, inner) = match (&b.k, scalar) {
                (_, Some((t, value))) => (print_type(t, names, None, &tps), value),
                (ExprKind::Let { t: Some(t), value, body, .. }, _) if matches!(body.k, ExprKind::Local { i: 0 }) => {
                    (print_type(t, names, None, &tps), &**value)
                }
                _ => ("_".to_string(), &**b),
            };
            format!("  fn {m}({}): {rt} {{\n{}\n  }}", ps.join(", "), p.block_body(inner, &scope, 2))
        })
        .collect();
    if ms.is_empty() {
        return format!("{intro} {{}}");
    }
    format!("{intro} {{\n{}\n}}", ms.join("\n"))
}

fn print_table_def(name: &str, d: &TableDef, h: &str, names: &dyn Names) -> String {
    let p = Printer::new(names, h, &[]);
    let rules: String = d.rules.iter().map(|r| format!("#[{}]\n", p.expr(&p.unhidden(r.clone()), &[], 0))).collect();
    let head = format!("{rules}table {name}: Table<{}, {}>", print_type(&d.key, names, None, &[]), print_type(&d.row, names, None, &[]));
    let Some(from) = d.from.as_ref().filter(|f| !f.is_empty()) else { return head };
    let f = |h: &str| names.term(h).unwrap_or_else(|| short_hash(h));
    let lines: Vec<String> = from
        .iter()
        .map(|m| {
            format!("  from {} up {}{}", print_type(&m.from, names, None, &[]), f(&m.up), m.down.as_ref().map_or(String::new(), |d| format!(" down {}", f(d))))
        })
        .collect();
    format!("{head} {{\n{}\n}}", lines.join("\n"))
}

/// Text as markup writes it: `<`, entity-like `&` and what [`acts`] escaped, so it lexes back to the
/// same text.
fn markup_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        let c = s[i..].chars().next().unwrap();
        if c == '&' {
            let rest = &b[i + 1..];
            let entity = if rest.first() == Some(&b'#') && matches!(rest.get(1), Some(b'x')) {
                let n = rest[2..].iter().take_while(|c| c.is_ascii_hexdigit()).count();
                (1..=6).contains(&n) && rest.get(2 + n) == Some(&b';')
            } else if rest.first() == Some(&b'#') {
                let n = rest[1..].iter().take_while(|c| c.is_ascii_digit()).count();
                (1..=7).contains(&n) && rest.get(1 + n) == Some(&b';')
            } else {
                let n = rest.iter().take_while(|c| c.is_ascii_alphabetic()).count();
                n >= 1 && rest.get(n) == Some(&b';')
            };
            out.push_str(if entity { "&amp;" } else { "&" });
        } else if c == '<' {
            out.push_str("&lt;");
        } else if acts(c) {
            out.push_str(&format!("&#x{:x};", c as u32));
        } else {
            out.push(c);
        }
        i += c.len_utf8();
    }
    out
}

/// A sensitivity label as written after a type: ` @Personal`. Public is never written.
fn lab(l: Option<Label>) -> &'static str {
    match l {
        Some(Label::Personal) => " @Personal",
        Some(Label::Secret) => " @Secret",
        _ => "",
    }
}

/// `#[a, b]` before the `line` it is about: on that line if it fits, else above it, as far in.
fn print_attributes(values: &[String], line: &str) -> String {
    let rest = line.trim_start();
    let indent = &line[..line.len() - rest.len()];
    let attributes = format!("{indent}#[{}]", values.join(", "));
    if !attributes.contains('\n') && attributes.chars().count() + 1 + rest.chars().count() < WIDTH {
        format!("{attributes} {rest}")
    } else {
        format!("{attributes}\n{line}")
    }
}

/// The source of a type with the attributes that `values_of` found.
pub fn print_type_with(name: &str, d: &TypeDef, names: &dyn Names, attributes: &[(String, String)]) -> String {
    let more = |f: &str| attributes.iter().filter(|(of, _)| of == f).map(|(_, value)| value.clone()).collect::<Vec<_>>();
    print_type_and(name, d, names, &more)
}

/// The attributes that the impl `d` holds, as source: each with its field. None if it isn't one
/// that a type is written with (`attributes::of_impl`).
pub fn values_of(d: &TermDef, h: &str, names: &dyn Names) -> Option<Vec<(String, String)>> {
    let p = Printer::new(names, h, &tps_of(d));
    let d = &TermDef { body: p.unhidden(d.body.clone()), ..d.clone() };
    Some(attributes::of_impl(d)?.into_iter().map(|(f, value)| (f.to_string(), p.expr(value, &[], 2))).collect())
}

fn print_type_def(name: &str, d: &TypeDef, names: &dyn Names) -> String {
    print_type_and(name, d, names, &|_| vec![])
}

fn print_type_and(name: &str, d: &TypeDef, names: &dyn Names, more: &dyn Fn(&str) -> Vec<String>) -> String {
    if let Some(o) = &d.origin {
        return format!("origin {name} = {}", lit_text(&Value::String(o.clone())));
    }
    if let Some(a) = &d.asset {
        // The path it was read from is not part of the definition: print the bytes' hash,
        // which `shadow edit` reads back from the code store.
        return format!("asset {name} = {}", lit_text(&Value::String(format!("sha256:{}", a.sha256))));
    }
    if let Some(t) = &d.signal {
        return format!("signal {name}: {}", print_type(t, names, None, &[]));
    }
    let tps: Vec<String> = d.params.clone().unwrap_or_default();
    // Printed without who may see inside, the type would be read back open to nobody, or to all.
    let (opaque, friends) = match d.opaque.as_deref() {
        None => ("", String::new()),
        Some([]) => ("opaque ", String::new()),
        Some(names) => ("opaque ", format!(" for {}", names.join(", "))),
    };
    let head = format!("{opaque}type {name}{}", print_tparams(&tps, None, None));
    if let Some(rec) = &d.record {
        let labels = |f: &String| Some(Labels::of(d.labels.as_ref(), f.clone()));
        let field = |(f, t): &(String, Type)| {
            let line = format!("  {f}: {}", print_labelled(t, names, Some(name), &tps, labels(f)));
            let olds = d.was.as_ref().and_then(|w| w.get(f)).into_iter().flatten();
            let was = olds.map(|o| format!("was({})", lit_text(&Value::String(o.clone()))));
            let values: Vec<String> = was.chain(more(f)).collect();
            if values.is_empty() { line } else { print_attributes(&values, &line) }
        };
        let fs: Vec<String> = rec.iter().map(field).collect();
        return format!("{head} = {{\n{}\n}}{friends}", fs.join(",\n"));
    }
    // Only the runtime's own types have neither fields nor variants.
    if d.variants.is_none() {
        return format!("{head}{friends}");
    }
    let vs: Vec<String> = d
        .variants
        .iter()
        .flatten()
        .map(|(c, ts)| {
            if ts.is_empty() { c.clone() } else { format!("{c}({})", ts.iter().map(|t| print_type(t, names, Some(name), &tps)).collect::<Vec<_>>().join(", ")) }
        })
        .collect();
    format!("{head} =\n  | {}{friends}", vs.join("\n  | "))
}

/// What the types of a function's signature are printed with.
struct Reads {
    /// Its type parameters.
    all: Vec<String>,
    /// Those that its source declares: all but the one that a bare `Html` stands for.
    own: Vec<String>,
    /// For its parameters, and for its result. A bare `Html` in the result stands for a type
    /// parameter, and so do those in the parameters then. In any other function it is an
    /// `Html<Never>`, which only a result has to write out.
    params: Vec<String>,
    ret: Vec<String>,
}

impl Reads {
    fn new(d: &TermDef) -> Reads {
        let (all, msg) = (tps_of(d), implicit_msg_param(d));
        let own = all[..msg.unwrap_or(all.len())].to_vec();
        let mut params = all.clone();
        if let Some(i) = msg {
            params[i] = IMPLICIT_MSG.to_string();
        }
        let in_signature = || params.iter().cloned().chain([IN_SIGNATURE.to_string()]).collect::<Vec<_>>();
        let ret = in_signature();
        Reads { all, own, params: if msg.is_some() { in_signature() } else { params }, ret }
    }
}

/// The type parameter that a function has for a bare `Html` in its result: the last one, when its
/// signature only has it as the argument of `Html` and `Attribute`, and nothing in it is called that.
fn implicit_msg_param(d: &TermDef) -> Option<usize> {
    let tps = d.tparams.as_ref()?;
    let i = tps.len().checked_sub(1)?;
    let tp = &tps[i];
    // A function whose result is not markup gets no such parameter.
    let gives_markup = matches!(&d.sig, Type::Fn { ret, .. } if msg_only_param(ret, i as u32));
    if tp.eff || tp.bounds.as_ref().is_some_and(|b| !b.is_empty()) || !gives_markup || !msg_only_param(&d.sig, i as u32) {
        return None;
    }
    // Nor may an effect name it, or a type that the body writes: `let rows: List<Html<msg>> = ..`.
    let in_effect = format!("{{\"t\":\"param\",\"i\":{i}}}").replace('"', "\\\"");
    if serde_json::to_string(&d.sig).unwrap_or_default().contains(&in_effect) {
        return None;
    }
    let names_it = |t: &Type| {
        let mut found = false;
        walk_type(t, &mut |t| found |= matches!(t, Type::Param { i: j } if *j == i as u32));
        found
    };
    let ExprKind::Lam { body, .. } = &d.body.k else { return None };
    let mut written = false;
    walk_expr(body, &mut |e| {
        written |= match &e.k {
            ExprKind::Let { t: Some(t), .. } => names_it(t),
            ExprKind::Lam { params, .. } => params.iter().any(|p| !p.inferred && names_it(&p.t)),
            ExprKind::Handle { args, state, .. } => args.iter().flatten().any(names_it) || state.as_ref().and_then(|s| s.t.as_ref()).is_some_and(names_it),
            _ => false,
        }
    });
    (!written).then_some(i)
}

fn print_term(name: &str, d: &TermDef, test: bool, h: &str, names: &dyn Names) -> String {
    let tps = tps_of(d);
    let p = Printer::new(names, h, &tps);
    let d = &TermDef { body: p.unhidden(d.body.clone()), ..d.clone() };
    let ExprKind::Lam { params, body } = &d.body.k else { return String::new() };
    let scope: Vec<String> = params.iter().map(|x| x.n.clone()).collect();
    let text = p.block_body(body, &scope, 1);
    if test {
        return format!("test {name} {{\n{text}\n}}");
    }
    match print_head(name, d, names) {
        head if head.is_empty() => head,
        head => format!("{head} {{\n{text}\n}}"),
    }
}

/// `d` with the names that its locals print with: one that would hide a name used in its scope
/// is called something else.
pub fn unhidden(d: &TermDef, h: &str, names: &dyn Names) -> TermDef {
    TermDef { body: Printer::new(names, h, &tps_of(d)).unhidden(d.body.clone()), ..d.clone() }
}

/// The source of a part of what [`unhidden`] gave, where the locals in `scope` are in scope.
pub fn print_part(e: &Expr, scope: &[String], h: &str, names: &dyn Names) -> String {
    Printer::new(names, h, &[]).expr(e, scope, 0)
}

/// A function's source without its body: what it is called with, and what it gives.
pub fn print_head(name: &str, d: &TermDef, names: &dyn Names) -> String {
    let ExprKind::Lam { params, .. } = &d.body.k else { return String::new() };
    let Type::Fn { ret, eff, .. } = &d.sig else { return String::new() };
    let reads = Reads::new(d);
    let labels = d.labels.as_ref();
    let inside = labels.and_then(|l| l.inside.as_ref());
    let ps: Vec<String> = params
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let whole = labels.and_then(|l| *l.params.as_ref()?.get(i)?);
            format!("{}: {}", x.n, print_labelled(&x.t, names, None, &reads.params, Some(Labels::new(inside, format!("({i})"), whole))))
        })
        .collect();
    format!(
        "fn {name}{}({}): {}{}",
        print_tparams(&reads.own, d.tparams.as_deref(), Some(names)),
        ps.join(", "),
        print_labelled(ret, names, None, &reads.ret, Some(Labels::new(inside, "()".into(), labels.and_then(|l| l.ret)))),
        effs(ret, eff, &reads.all, Some(names))
    )
}

/// An Html.el or Html.fragment call as markup writes it. A fragment has no tag.
struct Markup<'e> {
    tag: &'e str,
    attrs: Vec<Attr<'e>>,
    kids: Vec<Kid<'e>>,
}

enum Attr<'e> {
    /// `hidden`
    Flag(&'e str),
    /// `class="note"`
    Text(&'e str, &'e str),
    /// `class={c}`, or an event: `on:click={msg}`.
    Hole(String, &'e Expr),
}

enum Kid<'e> {
    Text(&'e str),
    Hole(&'e Expr),
    El(&'e Expr),
}

fn js_space(c: char) -> bool {
    c.is_whitespace() || c == '\u{feff}'
}

struct Printer<'a> {
    names: &'a dyn Names,
    comp: String,
    tps: Vec<String>,
    line: Cell<Line>,
    /// What goes in `${...}`, by the expression and how far it is indented. Whether the text around
    /// it can print as one is only known afterwards, and printing it again for each text around it
    /// would take twice as long at every level.
    parts: RefCell<HashMap<(*const Expr, usize), String>>,
    /// How each value that has a name is written here, by what it is.
    values: RefCell<HashMap<Named, String>>,
}

/// Markup prints on one line where it fits. It is tried on one, and given up as soon as it is too
/// long: printing all of it to see would take longer with every element around it.
#[derive(Clone, Copy, PartialEq)]
enum Line {
    /// Nothing is being tried, and lines break where they need to.
    Any,
    /// What prints now goes on one line, with room for this many characters.
    One(usize),
    /// It didn't fit. What prints now is not used.
    Full,
}

/// Markup goes on one line if that is at most this long.
const WIDTH: usize = 100;

/// The most levels that code is indented. Further in, a line would be more indent than code.
const MAX_INDENT: usize = WIDTH / 2;

fn call_of<'e>(x: &'e Expr, name: &str) -> Option<&'e [Expr]> {
    match &x.k {
        ExprKind::Call { f, args, .. } if matches!(&f.k, ExprKind::Builtin { name: n, .. } if n == name) => Some(args),
        _ => None,
    }
}

/// Text on one line, which markup can hold. Raw text stays raw text.
fn str_of(x: Option<&Expr>) -> Option<&str> {
    match x.map(|x| &x.k) {
        Some(ExprKind::Lit { v: Value::String(s), raw: false }) if !s.contains(['\r', '\n']) => Some(s),
        _ => None,
    }
}

fn list_of(x: Option<&Expr>) -> Option<&[Expr]> {
    match x.map(|x| &x.k) {
        Some(ExprKind::List { items }) => Some(items),
        _ => None,
    }
}

fn is_tag(s: &str) -> bool {
    let mut parts = s.split('-');
    let first = parts.next().unwrap_or("");
    let mut cs = first.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase())
        && cs.all(|c| c.is_ascii_alphanumeric())
        && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric()))
}

fn is_attr_name(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == ':') && cs.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | ':' | '.' | '-'))
}

/// `a` as markup writes it, if that would parse to the same attribute.
fn attr_of(a: &Expr) -> Option<Attr<'_>> {
    // Events: `on:click={msg}`, `on:input={f}`, `on:submit={f}`.
    let ev = call_of(a, "Html.on")
        .map(|x| (x, "msg"))
        .or_else(|| call_of(a, "Html.onText").map(|x| (x, "text")))
        .or_else(|| call_of(a, "Html.onSubmit").map(|x| (x, "form")));
    if let Some((ev, want)) = ev {
        let en = if want == "form" { "submit" } else { str_of(ev.first())? };
        let kind = crate::parser::MARKUP_EVENTS.iter().find(|(k, _)| *k == en).map(|(_, v)| *v);
        if kind != Some(want) || ev.len() != if want == "form" { 1 } else { 2 } {
            return None;
        }
        return Some(Attr::Hole(format!("on:{en}"), &ev[ev.len() - 1]));
    }
    let c = call_of(a, "Html.attr")?;
    let n = str_of(c.first())?;
    if !is_attr_name(n) || n.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("on")) {
        return None;
    }
    let v = c.get(1)?;
    Some(match str_of(Some(v)) {
        _ if matches!(&v.k, ExprKind::Lit { v: Value::Bool(true), .. }) => Attr::Flag(n),
        Some(t) => Attr::Text(n, t),
        None => Attr::Hole(n.to_string(), v),
    })
}

fn kid_of(k: &Expr) -> Option<Kid<'_>> {
    if let Some(t) = call_of(k, "Html.text") {
        return str_of(t.first()).filter(|v| !v.is_empty()).map(Kid::Text);
    }
    if let Some([x]) = call_of(k, "Html.of") {
        return Some(Kid::Hole(x));
    }
    (call_of(k, "Html.el").is_some() || call_of(k, "Html.fragment").is_some()).then_some(Kid::El(k))
}

/// `e` as markup writes it, if that would parse to the same call. The elements inside it may
/// still have no markup: see [`is_markup`].
fn markup_of(e: &Expr) -> Option<Markup<'_>> {
    let (tag, attrs, kids) = match call_of(e, "Html.el") {
        Some(el) => (str_of(el.first()).filter(|t| is_tag(t))?, list_of(el.get(1))?, el.get(2)),
        None => ("", &[][..], call_of(e, "Html.fragment")?.first()),
    };
    let attrs = attrs.iter().map(attr_of).collect::<Option<_>>()?;
    let kids = list_of(kids)?.iter().map(kid_of).collect::<Option<Vec<_>>>()?;
    // Two texts in a row would lex as one.
    let texts = kids.windows(2).any(|w| matches!((&w[0], &w[1]), (Kid::Text(_), Kid::Text(_))));
    (!texts).then_some(Markup { tag, attrs, kids })
}

/// What markup stands for.
const MARKUP: &[&str] = &["Html.el", "Html.fragment", "Html.attr", "Html.text", "Html.of", "Html.on", "Html.onText", "Html.onSubmit"];

/// Whether `e` and every element in it have markup.
fn is_markup(e: &Expr) -> bool {
    markup_of(e).is_some_and(|m| m.kids.iter().all(|k| if let Kid::El(x) = k { is_markup(x) } else { true }))
}

/// A value that has a name: what it is, and its key.
#[derive(PartialEq, Eq, Hash)]
struct Named(&'static str, String, String);

impl Named {
    fn of(e: &Expr) -> Option<Named> {
        let named = |kind, a: &str, b: &str| Some(Named(kind, a.to_string(), b.to_string()));
        match &e.k {
            ExprKind::Ref { h, .. } => named("ref", h, ""),
            ExprKind::CRef { i, .. } => named("cref", &i.to_string(), ""),
            ExprKind::BRef { name, .. } => named("bref", name, ""),
            ExprKind::Builtin { name, .. } => named("builtin", name, ""),
            ExprKind::Ctor { type_, ctor, .. } => named("ctor", type_, ctor),
            ExprKind::Method { trait_, m, .. } => named("method", trait_, m),
            ExprKind::Op { eff, op } => named("op", eff, op),
            ExprKind::Origin { h } => named("origin", h, ""),
            ExprKind::Asset { h } => named("asset", h, ""),
            ExprKind::Signal { h } => named("signal", h, ""),
            ExprKind::Table { name } => named("table", name, ""),
            _ => None,
        }
    }
}

/// Whether a call prints as a pipe.
fn is_pipe(e: &Expr) -> bool {
    matches!(&e.k, ExprKind::Call { args, pipe: true, .. } if !args.is_empty())
}

/// The field path that a function was written as: `.title` for `fn(x) => Field.get(.title, x)`.
fn getter(e: &Expr) -> Option<&Expr> {
    let ExprKind::Lam { params, body } = &e.k else { return None };
    let [Param { inferred: true, .. }] = &params[..] else { return None };
    let [path, x] = call_of(body, "Field.get")? else { return None };
    let ExprKind::Call { pipe: false, .. } = &body.k else { return None };
    (matches!(path.k, ExprKind::FieldPath { .. }) && matches!(x.k, ExprKind::Local { i: 0 })).then_some(path)
}

/// How tightly an expression holds together as it prints. From a pipe to `*` this is what the
/// parser counts for the operator ([`bin_prec`]).
const LAMBDA: u32 = 0;
const PIPE: u32 = 1;
const UNARY: u32 = 8;
/// A value that a call, a field or `?` can follow.
const VALUE: u32 = 9;

fn holds(e: &Expr) -> u32 {
    match &e.k {
        // It takes everything that follows it.
        ExprKind::Lam { .. } if getter(e).is_none() => LAMBDA,
        // `x |> f(a)?` is `(x |> f(a))?`.
        ExprKind::Try { e } if holds(e) == PIPE => PIPE,
        ExprKind::Call { .. } if is_pipe(e) => PIPE,
        ExprKind::Call { f, args, .. } => match (&f.k, args.len()) {
            (ExprKind::Builtin { name, .. }, 2) => bin_prec(name).unwrap_or(VALUE),
            (ExprKind::Builtin { name, .. }, 1) if name == "neg" || name == "!" => UNARY,
            _ => VALUE,
        },
        ExprKind::Lit { v: Value::Number(n), .. } if n.as_i64().is_some_and(|n| n < 0) => UNARY,
        _ => VALUE,
    }
}

/// `T { name }` in front of `else` would read as `T` and the branch of an `if`: a comma keeps it a record.
fn before_else(s: String) -> String {
    let lone = s.strip_suffix(" }").and_then(|t| t.rsplit_once("{ ")).is_some_and(|(_, f)| f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'));
    if lone { format!("{}, }}", &s[..s.len() - 2]) } else { s }
}

/// `s` as it stands before a word (`with`, `else`), where a `?` at its end would start a hole.
fn before_word(s: String) -> String {
    if s.ends_with('?') { format!("({s})") } else { s }
}

/// `s` as it stands after a word (`handle`, `if`) or an operator, where `<` does not start markup.
fn after_word(s: String) -> String {
    if s.starts_with('<') { format!("({s})") } else { s }
}

/// What [`each_name`] meets in code.
enum Met<'a> {
    /// A local, whose scope starts.
    Local(&'a mut String),
    /// The scope of that many locals ends, the last ones that started.
    End(usize),
    Code(&'a Expr),
}

/// Tell `f` of every local and every expression, in the order they print.
fn each_name(e: Expr, f: &mut dyn FnMut(Met)) -> Expr {
    f(Met::Code(&e));
    fn binds(p: &mut Pat, n: &mut usize, f: &mut dyn FnMut(Met)) {
        match p {
            Pat::Bind { n: name } => {
                f(Met::Local(name));
                *n += 1;
            }
            Pat::Ctor { args, .. } => args.iter_mut().for_each(|p| binds(p, n, f)),
            _ => {}
        }
    }
    let span = e.span;
    let k = match e.k {
        ExprKind::Lam { mut params, body } => {
            params.iter_mut().for_each(|p| f(Met::Local(&mut p.n)));
            let body = Box::new(each_name(*body, f));
            f(Met::End(params.len()));
            ExprKind::Lam { params, body }
        }
        ExprKind::Let { mut n, t, value, body, fields } => {
            let value = Box::new(each_name(*value, f));
            f(Met::Local(&mut n));
            let body = Box::new(each_name(*body, f));
            f(Met::End(1));
            ExprKind::Let { n, t, value, body, fields }
        }
        ExprKind::Match { scrut, cases, let_else } => {
            let scrut = Box::new(each_name(*scrut, f));
            let mut case = |mut c: Case| {
                let mut n = 0;
                binds(&mut c.pat, &mut n, f);
                let body = each_name(c.body, f);
                f(Met::End(n));
                Case { body, ..c }
            };
            ExprKind::Match { scrut, cases: cases.into_iter().map(&mut case).collect(), let_else }
        }
        ExprKind::Handle { eff, args, state, body, ops, ret } => {
            let mut state = state.map(|s| Box::new(HandleState { init: Box::new(each_name(*s.init, f)), ..*s }));
            let body = Box::new(each_name(*body, f));
            state.iter_mut().for_each(|s| f(Met::Local(&mut s.n)));
            let mut clause = |mut c: HandleClause| {
                c.names.iter_mut().for_each(|n| f(Met::Local(n)));
                let body = each_name(c.body, f);
                f(Met::End(c.names.len()));
                HandleClause { body, ..c }
            };
            let ops = ops.into_iter().map(&mut clause).collect();
            let ret = ret.map(|c| Box::new(clause(*c)));
            f(Met::End(usize::from(state.is_some())));
            ExprKind::Handle { eff, args, state, body, ops, ret }
        }
        k => return map_children(Expr { k, span }, &mut |x| each_name(x, f)),
    };
    Expr { k, span }
}

impl<'a> Printer<'a> {
    fn new(names: &'a dyn Names, h: &str, tps: &[String]) -> Printer<'a> {
        Printer { names, comp: comp_of(h).to_string(), tps: tps.to_vec(), line: Cell::new(Line::Any), parts: RefCell::default(), values: RefCell::default() }
    }

    fn ind(&self, n: usize) -> String {
        "  ".repeat(n.min(MAX_INDENT))
    }

    /// A value that has a name, as it is written here: `builtin.Text.split` and `Shape.Circle`
    /// where `Text.split` and `Circle` are something else. None for any other expression.
    fn value(&self, e: &Expr) -> Option<String> {
        let what = Named::of(e)?;
        if let Some(name) = self.values.borrow().get(&what) {
            return Some(name.clone());
        }
        let member = |of: &str, m: &str| format!("{}.{m}", type_name(of, self.names));
        let mut ways = match &e.k {
            ExprKind::Ref { h, .. } => vec![self.ref_name(h)],
            ExprKind::CRef { i, .. } => vec![self.ref_name(&format!("{}.{i}", self.comp))],
            ExprKind::BRef { name, .. } => vec![self.names.written(name), name.clone()],
            ExprKind::Builtin { name, .. } => vec![unversioned(name).to_string(), format!("builtin.{}", unversioned(name))],
            ExprKind::Ctor { type_, ctor, .. } => vec![ctor.clone(), member(type_, ctor), format!("builtin.{ctor}")],
            ExprKind::Method { trait_, m, .. } => vec![member(trait_, m), format!("builtin.{trait_}.{m}")],
            ExprKind::Op { eff, op } => vec![member(eff, op), format!("builtin.{eff}.{op}")],
            ExprKind::Origin { h } | ExprKind::Asset { h } | ExprKind::Signal { h } => vec![type_name(h, self.names)],
            ExprKind::Table { name } => vec![self.names.table(name).unwrap_or_else(|| name.clone())],
            _ => return None,
        };
        let reads = |way: &String| self.names.reader().is_none_or(|r| value_named(r, way).is_some_and(|k| Named::of(&k.into()).as_ref() == Some(&what)));
        let name = ways.swap_remove(ways.iter().position(reads).unwrap_or(0));
        self.values.borrow_mut().insert(what, name.clone());
        Some(name)
    }

    /// Whether what markup or `${..}` stands for is what these names mean here.
    fn plain(&self, names: &[&str]) -> bool {
        names.iter().all(|n| self.value(&Expr::new(ExprKind::Builtin { name: n.to_string(), d: None })).as_deref() == Some(n))
    }

    /// Code with each local called something else that would hide a name used in its scope: one
    /// that a definition got later (`shadow rename total sum`), or gets from a `use` line.
    fn unhidden(&self, code: Expr) -> Expr {
        // The locals in scope, by their place in the code and by name; those to rename; every name.
        let (mut scope, mut hiding, mut taken): (Vec<(usize, String)>, HashSet<usize>, HashSet<String>) = Default::default();
        let mut n = 0;
        let code = each_name(code, &mut |met| match met {
            Met::Local(name) => {
                scope.push((n, name.clone()));
                taken.insert(name.clone());
                n += 1;
            }
            Met::End(k) => scope.truncate(scope.len() - k),
            Met::Code(e) => {
                let (from, used) = match &e.k {
                    ExprKind::Local { i } => match scope.len().checked_sub(1 + *i as usize) {
                        Some(at) => (at + 1, scope[at].1.clone()),
                        None => return,
                    },
                    ExprKind::Resume { .. } => (0, "resume".to_string()),
                    _ => match self.value(e) {
                        Some(name) => (0, name.split('.').next().unwrap_or_default().to_string()),
                        None => return,
                    },
                };
                hiding.extend(scope[from..].iter().filter(|(_, n)| *n == used).map(|(at, _)| at));
                taken.insert(used);
            }
        });
        if hiding.is_empty() {
            return code;
        }
        let mut n = 0;
        each_name(code, &mut |met| {
            if let Met::Local(name) = met {
                if hiding.contains(&n) {
                    let free = (2..).map(|i| format!("{name}{i}")).find(|x| !taken.contains(x)).unwrap_or_default();
                    taken.insert(free.clone());
                    *name = free;
                }
                n += 1;
            }
        })
    }

    /// An expression next to something that holds what is beside it `least` this tightly.
    fn operand(&self, e: &Expr, least: u32, scope: &[String], depth: usize) -> String {
        if let Some(t) = self.interpolation(e, scope, depth) {
            return t;
        }
        let s = self.expr(e, scope, depth);
        if holds(e) < least { format!("({s})") } else { s }
    }

    /// Whether there is room for `s` on the line that is being tried, if one is. `s` then takes
    /// its place there if it is not part of something that will.
    fn fits(&self, s: &str, place: bool) {
        if let Line::One(room) = self.line.get() {
            self.line.set(match room.checked_sub(js_len(s)) {
                Some(left) if !s.contains('\n') => Line::One(if place { left } else { room }),
                _ => Line::Full,
            });
        }
    }

    /// Whether a line is being tried, which is full now, as what comes next has several.
    fn breaks_line(&self) -> bool {
        let trying = self.line.get() != Line::Any;
        if trying {
            self.line.set(Line::Full);
        }
        trying
    }

    fn block_body(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        let mut lines: Vec<String> = vec![];
        let mut cur = e;
        let mut sc: Vec<String> = scope.to_vec();
        loop {
            if let ExprKind::Match { scrut, cases, let_else: true } = &cur.k
                && let [first, other] = &cases[..]
            {
                let els = self.block(&other.body, &sc, depth);
                lines.push(format!("{}let {} = {} else {els};", self.ind(depth), self.pat(&first.pat), before_else(before_word(self.expr(scrut, &sc, depth)))));
                sc.extend(pat_binds(&first.pat));
                cur = &first.body;
                continue;
            }
            let ExprKind::Let { n, t, value, body, fields } = &cur.k else { break };
            if *fields > 0 {
                // `let { a, b: c } = value;`: the next lets read the fields.
                let v = self.expr(value, &sc, depth);
                sc.push(n.clone());
                let mut parts = vec![];
                let mut inner = &**body;
                for _ in 0..*fields {
                    let ExprKind::Let { n: name, value: read, body: b, .. } = &inner.k else { break };
                    let field = match &read.k {
                        ExprKind::Field { name: f, .. } => f.clone(),
                        _ => name.clone(),
                    };
                    parts.push(if &field == name { field } else { format!("{field}: {name}") });
                    sc.push(name.clone());
                    inner = b;
                }
                lines.push(format!("{}let {{ {} }} = {v};", self.ind(depth), parts.join(", ")));
                cur = inner;
                continue;
            }
            let v = self.expr(value, &sc, depth);
            // The annotation is part of the definition (and can choose a trait impl, as for
            // `let body: NewNote = Request.decode(req)?`), so it prints.
            let ann = t.as_ref().map(|t| format!(": {}", print_type(t, self.names, None, &self.tps))).unwrap_or_default();
            if n == "_" && ann.is_empty() {
                lines.push(format!("{}{v};", self.ind(depth)));
            } else {
                lines.push(format!("{}let {}{ann} = {v};", self.ind(depth), if n.is_empty() { "x" } else { n }));
            }
            sc.push(n.clone());
            cur = body;
        }
        if !(matches!(&cur.k, ExprKind::Lit { v: Value::Null, .. }) && !lines.is_empty()) {
            lines.push(self.ind(depth) + &self.expr(cur, &sc, depth));
        }
        lines.join("\n")
    }

    /// A call written as a pipe prints back as one: `x |> f(a)`, or `x |> f` when nothing else is
    /// passed.
    fn pipe(&self, e: &Expr, scope: &[String], depth: usize) -> Option<String> {
        let ExprKind::Call { f, args, using, .. } = &e.k else { return None };
        if !is_pipe(e) {
            return None;
        }
        let first = &args[0];
        let left = match &first.k {
            ExprKind::Call { pipe: true, .. } => self.expr(first, scope, depth),
            _ => {
                let s = self.expr(first, scope, depth);
                // Anything looser than `||` (a lambda, an if, a match) is wrapped.
                let tight = matches!(
                    &first.k,
                    ExprKind::Call { .. }
                        | ExprKind::Lit { .. }
                        | ExprKind::Local { .. }
                        | ExprKind::Ref { .. }
                        | ExprKind::BRef { .. }
                        | ExprKind::CRef { .. }
                        | ExprKind::Builtin { .. }
                        | ExprKind::Field { .. }
                        | ExprKind::Record { .. }
                        | ExprKind::List { .. }
                        | ExprKind::Ctor { .. }
                );
                if tight { s } else { format!("({s})") }
            }
        };
        let fs = after_word(self.operand(f, VALUE, scope, depth));
        let mut rest: Vec<String> = args[1..].iter().map(|a| self.expr(a, scope, depth)).collect();
        for u in using.iter().flatten() {
            rest.push(format!("using {}", self.expr(u, scope, depth)));
        }
        // The value goes to the last call on the right, so a function that is one itself is called.
        let bare = rest.is_empty()
            && match &f.k {
                ExprKind::Call { .. } | ExprKind::Try { .. } => false,
                ExprKind::Ctor { args, .. } => args.is_empty(),
                _ => true,
            };
        Some(if bare { format!("{left} |> {fs}") } else { format!("{left} |> {fs}({})", rest.join(", ")) })
    }

    /// A `++` chain of text and Text.of calls prints back as the text it came from
    /// (`"Hi ${name}"`), when that text would parse to exactly the same chain: nested to the
    /// left, at least one Text.of, no empty text and no two texts side by side, and every
    /// `${...}` on one line.
    fn interpolation(&self, e: &Expr, scope: &[String], depth: usize) -> Option<String> {
        let mut leaves: Vec<&Expr> = Vec::new();
        let mut cur = e;
        while let Some(a) = call_of(cur, "++") {
            if a.len() != 2 {
                return None;
            }
            leaves.push(&a[1]);
            cur = &a[0];
        }
        leaves.push(cur);
        leaves.reverse();
        let mut out = String::from("\"");
        let (mut any, mut last_text) = (false, false);
        for l in leaves {
            if let Some(a) = call_of(l, "Text.of") {
                if a.len() != 1 {
                    return None;
                }
                let inner = self.part(&a[0], scope, depth);
                if inner.contains(['\n', '\r']) || inner.starts_with('<') {
                    return None;
                }
                out.push_str("${");
                out.push_str(&inner);
                out.push('}');
                any = true;
                last_text = false;
            } else if let ExprKind::Lit { v: Value::String(t), raw: false } = &l.k {
                if t.is_empty() || last_text {
                    return None;
                }
                let q = lit_text(&Value::String(t.clone()));
                out.push_str(&q[1..q.len() - 1]);
                last_text = true;
            } else {
                return None;
            }
        }
        if !any || !self.plain(&["Text.of"]) {
            return None;
        }
        out.push('"');
        Some(out)
    }

    /// What `${e}` holds, printed once.
    fn part(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        let at = (std::ptr::from_ref(e), depth);
        if let Some(s) = self.parts.borrow().get(&at) {
            return s.clone();
        }
        let s = self.expr(e, scope, depth);
        if self.line.get() != Line::Full {
            self.parts.borrow_mut().insert(at, s.clone());
        }
        s
    }

    /// Html.el and Html.fragment calls print back as the markup they came from, when
    /// the markup would parse to exactly the same calls ([`is_markup`]); otherwise as calls.
    fn markup(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        let Some(m) = markup_of(e) else { return String::new() };
        let close = if m.kids.is_empty() && !m.tag.is_empty() { " />".into() } else { format!("</{}>", m.tag) };
        // On one line, unless it is too long for that or something in it takes several.
        let trying = self.line.get();
        let room = match trying {
            Line::Any => WIDTH.checked_sub(depth * 2),
            Line::One(room) => WIDTH.checked_sub(depth * 2).map(|w| w.min(room)),
            Line::Full => return String::new(),
        };
        if m.kids.is_empty() {
            let s = self.open(&m, scope, depth) + &close;
            self.fits(&s, false);
            return s;
        }
        if let Some(room) = room {
            self.line.set(Line::One(room));
            self.fits(&close, true);
            let mut s = self.open(&m, scope, depth);
            self.fits(&s, true);
            for k in &m.kids {
                if self.line.get() == Line::Full {
                    break;
                }
                let kid = self.kid(k, scope, depth, depth);
                self.fits(&kid, true);
                s += &kid;
            }
            if self.line.get() != Line::Full {
                self.line.set(trying);
                return s + &close;
            }
        }
        if trying != Line::Any {
            self.line.set(Line::Full);
            return String::new();
        }
        self.line.set(Line::Any);
        // One child per line, where a line break does not change the text: JSX trims
        // whitespace next to line breaks, so a text that starts or ends with a space
        // stays on the line of its neighbour.
        let open = self.open(&m, scope, depth);
        let lead = |k: &Kid| matches!(k, Kid::Text(t) if t.chars().next().is_some_and(js_space));
        let trail = |k: &Kid| matches!(k, Kid::Text(t) if t.chars().last().is_some_and(js_space));
        let kids = &m.kids;
        if lead(&kids[0]) || trail(&kids[kids.len() - 1]) {
            return format!("{open}{}{close}", kids.iter().map(|k| self.kid(k, scope, depth, depth)).collect::<String>());
        }
        let pad = self.ind(depth + 1);
        let mut out = open;
        for (i, k) in kids.iter().enumerate() {
            let together = i > 0 && {
                let before = &kids[i - 1];
                trail(before) || lead(k) || (!matches!(before, Kid::El(_)) && !matches!(k, Kid::El(_)))
            };
            if !together {
                out += "\n";
                out += &pad;
            }
            out += &self.kid(k, scope, depth, depth + 1);
        }
        format!("{out}\n{}{close}", self.ind(depth))
    }

    /// The tag that opens `m`. One with nothing inside still needs its ` />`.
    fn open(&self, m: &Markup, scope: &[String], depth: usize) -> String {
        let mut s = format!("<{}", m.tag);
        for a in &m.attrs {
            s.push(' ');
            match a {
                Attr::Flag(n) => s += n,
                Attr::Text(n, t) => s += &format!("{n}=\"{}\"", markup_escape(t).replace('"', "&quot;")),
                Attr::Hole(n, x) => s += &format!("{n}={{{}}}", self.expr(x, scope, depth + 1)),
            }
        }
        if !m.kids.is_empty() || m.tag.is_empty() {
            s.push('>');
        }
        s
    }

    /// A child of markup at `depth`, which prints at `at` if it is an element.
    fn kid(&self, k: &Kid, scope: &[String], depth: usize, at: usize) -> String {
        match k {
            Kid::Text(t) => markup_escape(t).replace('{', "&#123;").replace('}', "&#125;"),
            Kid::Hole(x) => format!("{{{}}}", self.expr(x, scope, depth + 1)),
            Kid::El(x) => self.markup(x, scope, at),
        }
    }

    /// Raw text as written: on one line, or with each line at the indent of the closing quotes.
    fn raw_text(&self, t: &str, depth: usize) -> String {
        if !t.contains('\n') {
            return format!("\"\"\"{t}\"\"\"");
        }
        let ind = self.ind(depth);
        let lines: Vec<String> = t.split('\n').map(|l| if l.is_empty() { String::new() } else { format!("{ind}{l}") }).collect();
        format!("\"\"\"\n{}\n{ind}\"\"\"", lines.join("\n"))
    }

    fn block(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        if self.breaks_line() {
            return String::new();
        }
        format!("{{\n{}\n{}}}", self.block_body(e, scope, depth + 1), self.ind(depth))
    }

    fn pat(&self, p: &Pat) -> String {
        match p {
            Pat::Wild => "_".into(),
            Pat::Bind { n } => {
                if n.is_empty() {
                    "x".into()
                } else {
                    n.clone()
                }
            }
            Pat::Lit { v } => lit_text(v),
            Pat::Ctor { ctor, args, .. } => {
                if args.is_empty() {
                    ctor.clone()
                } else {
                    format!("{ctor}({})", args.iter().map(|a| self.pat(a)).collect::<Vec<_>>().join(", "))
                }
            }
        }
    }

    fn ref_name(&self, h: &str) -> String {
        self.names.term(h).unwrap_or_else(|| short_hash(h))
    }

    fn expr(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        if self.line.get() == Line::Full {
            return String::new();
        }
        let s = self.expr_inner(e, scope, depth);
        self.fits(&s, false);
        s
    }

    fn expr_inner(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        let all = |xs: &[Expr], sc: &[String], d: usize| xs.iter().map(|a| self.expr(a, sc, d)).collect::<Vec<_>>();
        match &e.k {
            ExprKind::Lit { v: Value::String(t), raw: true } if !t.contains("\"\"\"") => self.raw_text(t, depth),
            ExprKind::Lit { v, .. } => {
                if v.is_null() {
                    "()".into()
                } else {
                    lit_text(v)
                }
            }
            ExprKind::Local { i } => {
                let i = *i as usize;
                scope.len().checked_sub(1 + i).map(|j| scope[j].clone()).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("x{i}"))
            }
            ExprKind::Ref { .. }
            | ExprKind::CRef { .. }
            | ExprKind::BRef { .. }
            | ExprKind::Builtin { .. }
            | ExprKind::Method { .. }
            | ExprKind::Op { .. }
            | ExprKind::Origin { .. }
            | ExprKind::Asset { .. }
            | ExprKind::Signal { .. }
            | ExprKind::Table { .. } => self.value(e).unwrap_or_default(),
            ExprKind::FieldPath { names } => names.iter().map(|n| format!(".{n}")).collect(),
            ExprKind::Call { f, args, using, pipe } => {
                if *pipe && let Some(t) = self.pipe(e, scope, depth) {
                    return t;
                }
                if let ExprKind::Builtin { name, .. } = &f.k {
                    if (name == "++" || name == "Text.of")
                        && let Some(t) = self.interpolation(e, scope, depth)
                    {
                        return t;
                    }
                    if let (Some(p), [l, r]) = (bin_prec(name), &args[..]) {
                        let right = self.operand(r, p + 1, scope, depth);
                        let right = if name == "==" || name == "!=" { right } else { after_word(right) };
                        return format!("{} {name} {right}", self.operand(l, p, scope, depth));
                    }
                    if let ("neg" | "!", [x]) = (name.as_str(), &args[..]) {
                        return format!("{}{}", if name == "!" { "!" } else { "-" }, after_word(self.operand(x, UNARY, scope, depth)));
                    }
                    if (name == "Html.el" || name == "Html.fragment") && is_markup(e) && self.plain(MARKUP) {
                        return self.markup(e, scope, depth);
                    }
                    if name == "Text.of"
                        && let ([x], None) = (args.as_slice(), using)
                    {
                        return format!("{}({})", self.expr(f, scope, depth), self.part(x, scope, depth));
                    }
                }
                let mut parts = all(args, scope, depth);
                for u in using.iter().flatten() {
                    parts.push(format!("using {}", self.expr(u, scope, depth)));
                }
                format!("{}({})", self.operand(f, VALUE, scope, depth), parts.join(", "))
            }
            ExprKind::Dict { .. } | ExprKind::Derive { .. } => "?dictionary".into(),
            ExprKind::Lam { params, body } => {
                if let Some(path) = getter(e) {
                    return self.expr(path, scope, depth);
                }
                let mut sc = scope.to_vec();
                sc.extend(params.iter().map(|p| p.n.clone()));
                format!(
                    "fn({}) => {}",
                    params
                        .iter()
                        .map(|p| if p.inferred { p.n.clone() } else { format!("{}: {}", p.n, print_type(&p.t, self.names, None, &self.tps)) })
                        .collect::<Vec<_>>()
                        .join(", "),
                    self.expr(body, &sc, depth)
                )
            }
            ExprKind::Let { .. } | ExprKind::Match { let_else: true, .. } => self.block(e, scope, depth),
            ExprKind::If { c, t, e: el } => format!(
                "if {} {} else {}",
                after_word(self.expr(c, scope, depth)),
                self.block(t, scope, depth),
                if matches!(el.k, ExprKind::If { .. }) { self.expr(el, scope, depth) } else { self.block(el, scope, depth) }
            ),
            ExprKind::Match { scrut, cases, .. } => {
                if self.breaks_line() {
                    return String::new();
                }
                let arms: Vec<String> = cases
                    .iter()
                    .map(|c| {
                        let mut sc = scope.to_vec();
                        sc.extend(pat_binds(&c.pat));
                        format!("{}{} => {},", self.ind(depth + 1), self.pat(&c.pat), self.expr(&c.body, &sc, depth + 1))
                    })
                    .collect();
                format!("match {} {{\n{}\n{}}}", after_word(self.expr(scrut, scope, depth)), arms.join("\n"), self.ind(depth))
            }
            ExprKind::Record { type_, fields, short } => {
                // Fields copied from one local (`g: m.g`) print as `..m`, the way `T { f: x, ..m }` resolves.
                let best = spread_from(fields);
                let mut parts: Vec<String> = fields
                    .iter()
                    .filter(|(f, x)| !(best.is_some() && copied_from(f, x) == best))
                    .map(|(f, x)| {
                        let v = self.expr(x, scope, depth);
                        if short.contains(f) && &v == f { f.clone() } else { format!("{f}: {v}") }
                    })
                    .collect();
                if let Some(b) = best {
                    parts.push(format!("..{}", self.expr(&Expr::new(ExprKind::Local { i: b }), scope, depth)));
                }
                format!("{} {{ {} }}", type_name(type_, self.names), parts.join(", "))
            }
            ExprKind::Field { e: x, name } => {
                // `.a.b` is one path, not a field of `.a`.
                let path = matches!(x.k, ExprKind::FieldPath { .. }) || getter(x).is_some();
                format!("{}.{name}", self.operand(x, if path { VALUE + 1 } else { VALUE }, scope, depth))
            }
            ExprKind::Ctor { ctor, args, .. } => {
                let name = self.value(e).unwrap_or_else(|| ctor.clone());
                if args.is_empty() { name } else { format!("{name}({})", all(args, scope, depth).join(", ")) }
            }
            ExprKind::List { items } => format!("[{}]", all(items, scope, depth).join(", ")),
            ExprKind::Hole { name } => format!("?{}", if name.is_empty() { "hole" } else { name }),
            ExprKind::Resume { v, s } => {
                format!("resume({}{})", self.expr(v, scope, depth), s.as_ref().map_or(String::new(), |s| format!(", {}", self.expr(s, scope, depth))))
            }
            ExprKind::Handle { eff, args, state, body, ops, ret } => {
                if self.breaks_line() {
                    return String::new();
                }
                let st: Vec<String> = state.iter().map(|s| if s.n.is_empty() { "s".to_string() } else { s.n.clone() }).collect();
                let targs = match args {
                    Some(a) if !a.is_empty() => format!("<{}>", a.iter().map(|t| print_type(t, self.names, None, &self.tps)).collect::<Vec<_>>().join(", ")),
                    _ => String::new(),
                };
                let init = state.as_ref().map_or(String::new(), |s| {
                    let ty = s.t.as_ref().map_or(String::new(), |t| format!(": {}", print_type(t, self.names, None, &self.tps)));
                    format!("({}{ty} = {})", st[0], self.expr(&s.init, scope, depth))
                });
                let clause = |c: &shadow_core::ast::HandleClause| {
                    let ns: Vec<String> = c.names.iter().enumerate().map(|(i, n)| if n.is_empty() { format!("x{i}") } else { n.clone() }).collect();
                    let mut sc = scope.to_vec();
                    sc.extend(st.iter().cloned());
                    sc.extend(ns.iter().cloned());
                    format!("{}{}({}) => {},", self.ind(depth + 1), c.op, ns.join(", "), self.expr(&c.body, &sc, depth + 1))
                };
                let lines: Vec<String> = ops.iter().chain(ret.as_deref()).map(clause).collect();
                let b = after_word(before_word(self.expr(body, scope, depth)));
                format!("handle {b} with {}{targs}{init} {{\n{}\n{}}}", type_name(eff, self.names), lines.join("\n"), self.ind(depth))
            }
            ExprKind::Try { e: x } => {
                let least = if holds(x) == PIPE { PIPE } else { VALUE };
                format!("{}?", self.operand(x, least, scope, depth))
            }
        }
    }
}
