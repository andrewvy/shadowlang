//! Text projection: render types and stored definitions back to Shadowlang
//! source. Names are resolved at view time, so a
//! rename shows up everywhere at once.

mod lines;

use crate::core::{
    children, copied_from, eff_param_index, is_eff_param, is_local_eff, map_children, msg_only_param, parse_local_eff, pat_binds, spread_from, typedef_name,
    walk_expr, walk_type, written_name, written_scalar,
};
use crate::lexer::{MARKUP_VOID, early_word};
use crate::parser::{bin_prec, markup_blocked, markup_blocked_attr};
use crate::resolve::{NameCtx, value_named};
use crate::{attributes, defaults, foreign};
use serde_json::Value;
use shadow_core::ast::{Case, Def, Expr, ExprKind, HandleClause, HandleState, Label, LibDef, Param, Pat, TParam, TableDef, TermDef, Type, TypeDef};
use shadow_core::short_hash;
use shadow_core::text::{escape, unseen, written_out};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

use lines::{Arg, At, Line};

/// Lines are at most this long where the code in them can break.
const WIDTH: usize = 100;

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
    /// The declaration of a type, if it is loaded. The default of a field prints by its type.
    fn declared(&self, _h: &str) -> Option<Arc<TypeDef>> {
        None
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
    names.type_(key).unwrap_or_else(|| typedef_name(key).map_or_else(|| short_hash(key), str::to_string))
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

/// A literal as source writes it.
pub(crate) fn lit_text(v: &Value) -> String {
    if let Value::Number(n) = v {
        // Builds before 1.0 stored a number above 2^53 as the nearest double. It runs as this Int.
        return n.as_i64().unwrap_or_else(|| n.as_f64().unwrap_or_default() as i64).to_string();
    }
    let Value::String(s) = v else { return shadow_core::canonical(v) };
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c => out.push(c),
        }
    }
    out.push('"');
    // `${` inside text starts an interpolation, so text that holds those characters escapes them.
    let out = if out.contains("${") { out.replace("${", "\\${") } else { out };
    written_out(&out, escape).into_owned()
}

/// Whether raw text can hold `s`, which has no way to write anything out.
fn fits_raw(s: &str) -> bool {
    !s.contains("\"\"\"") && !s.contains('\r') && unseen(s).next().is_none()
}

fn tps_of(d: &TermDef) -> Vec<String> {
    d.tparams.iter().flatten().enumerate().map(|(i, x)| if x.n.is_empty() { format!("t{i}") } else { x.n.clone() }).collect()
}

fn comp_of(h: &str) -> &str {
    h.rfind('.').map_or(h, |i| &h[..i])
}

/// A stored definition as source text, as `shadow view` shows it.
pub fn print_def(name: &str, d: &Def, h: &str, names: &dyn Names) -> String {
    print_def_in(WIDTH, name, d, h, names)
}

/// The same, with functions in lines of at most `width` characters, where they can break.
pub fn print_def_in(width: usize, name: &str, d: &Def, h: &str, names: &dyn Names) -> String {
    print_hiding(None, width, name, d, h, names)
}

/// [`print_def`], and where in it the expression is that `path` leads to from the definition's
/// body: at each step, the child ([`children`]) that is next. For one that prints as a part of the
/// code around it, as `Text.of(x)` does in `"${x}"`, it is where that code is.
pub fn print_def_at(name: &str, d: &Def, h: &str, names: &dyn Names, path: &[usize]) -> (String, Option<Range<usize>>) {
    let text = print_def(name, d, h, names);
    let hiding = |path: &[usize]| print_hiding(Some(path), WIDTH, name, d, h, names);
    let at = (0..=path.len()).rev().find_map(|n| hidden_part(&text, &hiding(&path[..n])));
    (text, at)
}

/// Prints in the place of each character of an expression that is looked for. Code has the same
/// layout then, and differs from what it is otherwise only where that expression is.
const HIDDEN: char = '\u{e000}';

/// `s` with all but its line breaks and the spaces that lines start with hidden.
fn hide(s: &str) -> String {
    let mut starts = false;
    let hidden = s.chars().flat_map(|c| {
        starts = c == '\n' || starts && c == ' ';
        std::iter::repeat_n(if starts { c } else { HIDDEN }, if starts { 1 } else { c.len_utf16() })
    });
    hidden.collect()
}

/// The part of `text` that is hidden in `hiding`, which is the same otherwise.
fn hidden_part(text: &str, hiding: &str) -> Option<Range<usize>> {
    let same = |(a, b): &(char, char)| a == b;
    let from: usize = text.chars().zip(hiding.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let (rest, hidden) = (&text[from..], &hiding[from..]);
    let after: usize = rest.chars().rev().zip(hidden.chars().rev()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
    let hidden = &hidden[..hidden.len() - after];
    let only = hidden.contains(HIDDEN) && hidden.chars().all(|c| matches!(c, HIDDEN | '\n' | ' '));
    only.then_some(from..text.len() - after)
}

fn print_hiding(hide: Option<&[usize]>, width: usize, name: &str, d: &Def, h: &str, names: &dyn Names) -> String {
    match d {
        Def::Type(t) if t.trait_ || t.effect => print_trait(name, t, names),
        Def::Type(t) => print_type_def(name, t, names),
        Def::Table(t) => print_table_def(name, t, h, names),
        Def::Lib(l) => print_lib_def(name, l),
        Def::Fn(t) | Def::Test(t) => {
            let p = Printer { width, hide, ..Printer::new(names, h, &tps_of(t)) };
            if t.impl_.is_some() { print_impl(name, t, &p) } else { print_term(name, t, matches!(d, Def::Test(_)), &p) }
        }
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
fn print_impl(name: &str, d: &TermDef, p: &Printer) -> String {
    let (tps, names) = (&p.tps, p.names);
    let d = &TermDef { body: p.unhidden(d.body.clone()), ..d.clone() };
    p.look_in(&d.body);
    let Type::Fn { ret, .. } = &d.sig else { return String::new() };
    let Type::Named { h: th, args } = &**ret else { return String::new() };
    let arg0 = args.as_ref().and_then(|a| a.first()).map(|a| print_type(a, names, None, tps)).unwrap_or_default();
    let head = format!("{}<{arg0}>", type_name(th, names));
    let named = d.impl_.as_ref().is_some_and(|i| i.named);
    let intro = format!("impl{} {}{head}", print_tparams(tps, d.tparams.as_deref(), Some(names)), if named { format!("{name}: ") } else { String::new() });
    let ExprKind::Lam { body: rec, .. } = &d.body.k else { return intro };
    let fields: &[(String, Expr)] = match &rec.k {
        ExprKind::Record { fields, .. } => fields,
        _ => &[],
    };
    let ms: Vec<String> = fields
        .iter()
        .map(|(m, lam)| {
            let ExprKind::Lam { params, body: b } = &lam.k else { return format!("  fn {m}(): _ {{ {} }}", p.flat(lam, &[], 2)) };
            let ps: Vec<String> = params.iter().map(|x| format!("{}: {}", x.n, print_type(&x.t, names, None, tps))).collect();
            let scope: Vec<String> = params.iter().map(|x| x.n.clone()).collect();
            let scalar = if th == "Encode" { written_scalar(b) } else { None };
            let (rt, inner) = match (&b.k, scalar) {
                (_, Some((t, value))) => (print_type(t, names, None, tps), value),
                (ExprKind::Let { t: Some(t), value, body, .. }, _) if matches!(body.k, ExprKind::Local { i: 0 }) => (print_type(t, names, None, tps), &**value),
                _ => ("_".to_string(), &**b),
            };
            format!("{} {{\n{}\n  }}", p.head(1, &format!("fn {m}"), &ps, &format!(": {rt}")), p.block_body(inner, &scope, 2))
        })
        .collect();
    if ms.is_empty() {
        return format!("{intro} {{}}");
    }
    format!("{intro} {{\n{}\n}}", ms.join("\n"))
}

fn print_table_def(name: &str, d: &TableDef, h: &str, names: &dyn Names) -> String {
    let p = Printer::new(names, h, &[]);
    let rules: Vec<Expr> = d.rules.iter().map(|r| p.unhidden(r.clone())).collect();
    let rules: String = rules.iter().map(|r| format!("#[{}]\n", p.flat(r, &[], 0))).collect();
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

/// Text as markup writes it: `<`, entity-like `&` and what nobody sees escaped, so it lexes back to
/// the same text.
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
        } else {
            out.push(c);
        }
        i += c.len_utf8();
    }
    written_out(&out, |c| format!("&#x{:x};", c as u32)).into_owned()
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
    Some(attributes::of_impl(d)?.into_iter().map(|(f, value)| (f.to_string(), p.flat(value, &[], 1))).collect())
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
    let was = |of: &str| {
        let olds = d.was.as_ref().and_then(|w| w.get(of)).into_iter().flatten();
        olds.map(|o| format!("was({})", lit_text(&Value::String(o.clone())))).collect::<Vec<_>>().into_iter()
    };
    if let Some(rec) = &d.record {
        let labels = |f: &String| Some(Labels::of(d.labels.as_ref(), f.clone()));
        let field = |(f, t): &(String, Type)| {
            let line = format!("  {f}: {}", print_labelled(t, names, Some(name), &tps, labels(f)));
            let default = d.defaults.as_ref().and_then(|all| all.get(f)).map(|v| {
                let code = defaults::written(v, t, &|h| names.declared(h)).map(|x| Printer::new(names, "", &tps).flat(&x, &[], 1));
                format!("default({})", code.unwrap_or_else(|| shadow_core::canonical(v)))
            });
            let values: Vec<String> = was(f).chain(default).chain(more(f)).collect();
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
            let args = ts.iter().map(|t| print_type(t, names, Some(name), &tps)).collect::<Vec<_>>().join(", ");
            let line = if ts.is_empty() { format!("    {c}") } else { format!("    {c}({args})") };
            let values: Vec<String> = was(c).collect();
            let line = if values.is_empty() { line } else { print_attributes(&values, &line) };
            line.replacen("    ", "  | ", 1)
        })
        .collect();
    format!("{head} =\n{}{friends}", vs.join("\n"))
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

fn print_term(name: &str, d: &TermDef, test: bool, p: &Printer) -> String {
    let d = &TermDef { body: p.unhidden(d.body.clone()), ..d.clone() };
    p.look_in(&d.body);
    let ExprKind::Lam { params, body } = &d.body.k else { return String::new() };
    let scope: Vec<String> = params.iter().map(|x| x.n.clone()).collect();
    let text = p.block_body(body, &scope, 1);
    if test {
        return format!("test {name} {{\n{text}\n}}");
    }
    match head_of(name, d, p.names) {
        Some((name, ps, gives)) => format!("{} {{\n{text}\n}}", p.head(0, &name, &ps, &gives)),
        None => String::new(),
    }
}

/// `d` with the names that its locals print with: one that would hide a name used in its scope
/// is called something else.
pub fn unhidden(d: &TermDef, h: &str, names: &dyn Names) -> TermDef {
    TermDef { body: Printer::new(names, h, &tps_of(d)).unhidden(d.body.clone()), ..d.clone() }
}

/// The source of a part of what [`unhidden`] gave, where the locals in `scope` are in scope.
pub fn print_part(e: &Expr, scope: &[String], h: &str, names: &dyn Names) -> String {
    Printer::new(names, h, &[]).flat(e, scope, 0)
}

/// A function's source without its body, on one line: what it is called with, and what it gives.
pub fn print_head(name: &str, d: &TermDef, names: &dyn Names) -> String {
    head_of(name, d, names).map_or(String::new(), |(name, ps, gives)| format!("{name}({}){gives}", ps.join(", ")))
}

/// What a function's source starts with: its name, its parameters, and what it gives.
fn head_of(name: &str, d: &TermDef, names: &dyn Names) -> Option<(String, Vec<String>, String)> {
    let ExprKind::Lam { params, .. } = &d.body.k else { return None };
    let Type::Fn { ret, eff, .. } = &d.sig else { return None };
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
    let gives = print_labelled(ret, names, None, &reads.ret, Some(Labels::new(inside, "()".into(), labels.and_then(|l| l.ret))));
    let name = format!("fn {name}{}", print_tparams(&reads.own, d.tparams.as_deref(), Some(names)));
    Some((name, ps, format!(": {gives}{}", effs(ret, eff, &reads.all, Some(names)))))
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

impl Attr<'_> {
    fn name(&self) -> &str {
        match self {
            Attr::Flag(n) | Attr::Text(n, _) => n,
            Attr::Hole(n, _) => n,
        }
    }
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
    /// How long lines are at most, where they can break.
    width: usize,
    line: Cell<Line>,
    /// What goes in `${...}`, by the expression: None if it takes several lines. Whether the text
    /// around it can print as one is only known afterwards, and printing it again for each text
    /// around it would take twice as long at every level. Whatever is printed has to stay where it
    /// is in memory for as long as this does.
    parts: RefCell<HashMap<*const Expr, Option<String>>>,
    /// How each value that has a name is written here, by what it is.
    values: RefCell<HashMap<Named, String>>,
    /// Which expression prints [`HIDDEN`] (`print_def_at`), and where that is once it is known.
    hide: Option<&'a [usize]>,
    hidden: Cell<*const Expr>,
}

fn call_of<'e>(x: &'e Expr, name: &str) -> Option<&'e [Expr]> {
    match &x.k {
        ExprKind::Call { f, args, .. } if matches!(&f.k, ExprKind::Builtin { name: n, .. } if n == name) => Some(args),
        _ => None,
    }
}

/// Text on one line, which markup can hold (it has no way to write a NUL). Raw text stays raw text.
fn str_of(x: Option<&Expr>) -> Option<&str> {
    match x.map(|x| &x.k) {
        Some(ExprKind::Lit { v: Value::String(s), raw: false }) if !s.contains(['\r', '\n', '\0']) => Some(s),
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
    if !is_attr_name(n) || markup_blocked_attr(n).is_some() || foreign::texts::attribute(n).is_some() {
        return None;
    }
    let v = c.get(1)?;
    Some(match str_of(Some(v)) {
        _ if matches!(&v.k, ExprKind::Lit { v: Value::Bool(true), .. }) => Attr::Flag(n),
        Some(t) if early_word(n, t).is_none() && !t.contains("${") => Attr::Text(n, t),
        Some(_) => Attr::Hole(n.to_string(), v),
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
        Some(el) => (str_of(el.first()).filter(|t| is_tag(t) && markup_blocked(&t.to_lowercase()).is_none())?, list_of(el.get(1))?, el.get(2)),
        None => ("", &[][..], call_of(e, "Html.fragment")?.first()),
    };
    let attrs: Vec<Attr> = attrs.iter().map(attr_of).collect::<Option<_>>()?;
    let mut given = HashSet::new();
    if !attrs.iter().all(|a| given.insert(a.name().to_ascii_lowercase())) {
        return None;
    }
    let kids = list_of(kids)?.iter().map(kid_of).collect::<Option<Vec<_>>>()?;
    // Two texts in a row would lex as one, and `<br>` has no end.
    let texts = kids.windows(2).any(|w| matches!((&w[0], &w[1]), (Kid::Text(_), Kid::Text(_))));
    let no_end = MARKUP_VOID.contains(&tag) && !kids.is_empty();
    (!texts && !no_end).then_some(Markup { tag, attrs, kids })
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
    let is_record = |before: &str| {
        let words = before.trim_end().rsplit(|c: char| !c.is_ascii_alphanumeric() && c != '_');
        words.into_iter().next().is_some_and(|word| word.starts_with(|c: char| c.is_ascii_uppercase()))
    };
    let lone = s.strip_suffix(" }").and_then(|t| t.rsplit_once("{ "));
    let lone = lone.is_some_and(|(before, f)| f.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && is_record(before));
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
        Printer {
            names,
            comp: comp_of(h).to_string(),
            tps: tps.to_vec(),
            width: WIDTH,
            line: Cell::new(Line::Any),
            parts: RefCell::default(),
            values: RefCell::default(),
            hide: None,
            hidden: Cell::new(std::ptr::null()),
        }
    }

    /// Find what to hide in the body that prints now.
    fn look_in(&self, body: &Expr) {
        let found = self.hide.and_then(|path| path.iter().try_fold(body, |e, i| children(e).get(*i).copied()));
        self.hidden.set(found.map_or(std::ptr::null(), std::ptr::from_ref));
    }

    /// `s`, which is how `e` prints, unless that is what to hide.
    fn shown(&self, e: &Expr, s: String) -> String {
        if std::ptr::eq(self.hidden.get(), e) { hide(&s) } else { s }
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
            ExprKind::Builtin { name, .. } => vec![written_name(name).to_string(), format!("builtin.{}", written_name(name))],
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
    fn operand(&self, e: &Expr, least: u32, scope: &[String], at: At) -> String {
        if self.line.get() == Line::Full {
            return String::new();
        }
        if let Some(t) = self.interpolation(e, scope) {
            return t;
        }
        if holds(e) < least { self.grouped(e, scope, at) } else { self.expr(e, scope, at) }
    }

    fn block_body(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        let mut lines: Vec<String> = vec![];
        let mut cur = e;
        let mut sc: Vec<String> = scope.to_vec();
        let line = At::line(depth, 1);
        loop {
            if let ExprKind::Match { scrut, cases, let_else: true } = &cur.k
                && let [first, other] = &cases[..]
            {
                let els = self.block(&other.body, &sc, line);
                let head = format!("let {} = ", self.pat(&first.pat));
                let v = self.expr(scrut, &sc, line.after(&head).ends(" else {".len()));
                lines.push(format!("{}{head}{} else {els};", self.ind(depth), before_else(before_word(v))));
                sc.extend(pat_binds(&first.pat));
                cur = &first.body;
                continue;
            }
            let ExprKind::Let { n, t, value, body, fields } = &cur.k else { break };
            if *fields > 0 {
                // `let { a, b: c } = value;`: the next lets read the fields.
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
                let before = &sc[..sc.len() - parts.len() - 1];
                let head = format!("let {{ {} }} =", parts.join(", "));
                lines.push(format!("{}{};", self.ind(depth), self.lead(&head, value, before, line)));
                cur = inner;
                continue;
            }
            // The annotation is part of the definition (and can choose a trait impl, as for
            // `let body: NewNote = Request.decode(req)?`), so it prints.
            let ann = t.as_ref().map(|t| format!(": {}", print_type(t, self.names, None, &self.tps))).unwrap_or_default();
            let v = if n == "_" && ann.is_empty() {
                self.expr(value, &sc, line)
            } else {
                self.lead(&format!("let {}{ann} =", if n.is_empty() { "x" } else { n }), value, &sc, line)
            };
            lines.push(format!("{}{v};", self.ind(depth)));
            sc.push(n.clone());
            cur = body;
        }
        if !(matches!(&cur.k, ExprKind::Lit { v: Value::Null, .. }) && !lines.is_empty()) {
            lines.push(self.ind(depth) + &self.expr(cur, &sc, line.ends(0)));
        }
        lines.join("\n")
    }

    /// What a pipe passes on.
    fn piped(&self, e: &Expr, scope: &[String], at: At) -> String {
        // Anything looser than `||` (a lambda, an if, a match) is wrapped.
        let tight = matches!(
            &e.k,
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
        if tight { self.expr(e, scope, at) } else { self.grouped(e, scope, at) }
    }

    /// The call that a pipe passes its value to, as it stands after `|>`: `f(a)`, or `f` when
    /// nothing else is passed.
    fn pipe_into(&self, e: &Expr, scope: &[String], at: At) -> String {
        let ExprKind::Call { f, args, using, .. } = &e.k else { return String::new() };
        let args = args_of(&args[1..], using);
        // The value goes to the last call on the right, so a function that is one itself is called.
        let bare = args.is_empty()
            && match &f.k {
                ExprKind::Call { .. } | ExprKind::Try { .. } => false,
                ExprKind::Ctor { args, .. } => args.is_empty(),
                _ => true,
            };
        let f = after_word(self.operand(f, VALUE, scope, at));
        self.shown(e, if bare { f } else { self.among(&format!("{f}("), &args, ")", scope, at) })
    }

    /// A `++` chain of text and Text.of calls prints back as the text it came from
    /// (`"Hi ${name}"`), when that text would parse to exactly the same chain: nested to the
    /// left, at least one Text.of, no empty text and no two texts side by side, and every
    /// `${...}` on one line.
    fn interpolation(&self, e: &Expr, scope: &[String]) -> Option<String> {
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
                let inner = self.part(&a[0], scope).filter(|inner| !inner.starts_with('<'))?;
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

    /// `e` on one line, as `${e}` holds it, printed once. None if it takes several, or more than
    /// the line that is being tried has room for.
    fn part(&self, e: &Expr, scope: &[String]) -> Option<String> {
        let of = std::ptr::from_ref(e);
        if let Some(known) = self.parts.borrow().get(&of) {
            return known.clone();
        }
        let before = self.line.get();
        if before == Line::Any {
            self.line.set(Line::One(usize::MAX));
        }
        let endless = matches!(self.line.get(), Line::One(room) if room > usize::MAX / 2);
        let s = self.expr(e, scope, At::line(0, 0));
        let s = (self.line.get() != Line::Full).then_some(s);
        if before == Line::Any {
            self.line.set(before);
        }
        if endless || s.is_some() {
            self.parts.borrow_mut().insert(of, s.clone());
        }
        s
    }

    /// `e` on one line however long that is, if it can go on one.
    fn flat(&self, e: &Expr, scope: &[String], depth: usize) -> String {
        self.part(e, scope).unwrap_or_else(|| self.expr(e, scope, At::line(depth, 0)))
    }

    /// The first line of a function, up to its body: with a line for each parameter if it is long.
    fn head(&self, depth: usize, name: &str, params: &[String], gives: &str) -> String {
        let pad = self.ind(depth);
        let row = format!("{pad}{name}({}){gives}", params.join(", "));
        if params.is_empty() || js_len(&row) + 2 <= self.width {
            return row;
        }
        let lines: String = params.iter().map(|p| format!("{}{p},\n", self.ind(depth + 1))).collect();
        format!("{pad}{name}(\n{lines}{pad}){gives}")
    }

    /// The parameters of `fn(a, b: Int) => ..`.
    fn params(&self, params: &[Param]) -> String {
        let one = |p: &Param| if p.inferred { p.n.clone() } else { format!("{}: {}", p.n, print_type(&p.t, self.names, None, &self.tps)) };
        params.iter().map(one).collect::<Vec<_>>().join(", ")
    }

    /// Whether `e` prints as an element.
    fn is_element(&self, e: &Expr) -> bool {
        (call_of(e, "Html.el").is_some() || call_of(e, "Html.fragment").is_some()) && is_markup(e) && self.plain(MARKUP)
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

    /// `{ e }`: on one line where one is being tried, else `e` is on lines of its own.
    fn block(&self, e: &Expr, scope: &[String], at: At) -> String {
        if self.breaks() {
            return format!("{{\n{}\n{}}}", self.block_body(e, scope, at.depth + 1), self.ind(at.depth));
        }
        // Statements go one below the other.
        if matches!(e.k, ExprKind::Let { .. } | ExprKind::Match { let_else: true, .. }) {
            return self.full();
        }
        format!("{{ {} }}", self.expr(e, scope, at))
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
            Pat::Lit { v, .. } => lit_text(v),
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

    fn expr(&self, e: &Expr, scope: &[String], at: At) -> String {
        if self.line.get() == Line::Full {
            return String::new();
        }
        if self.breaks()
            && !alone(e)
            && let Some(s) = self.one(at, || self.expr_inner(e, scope, at))
        {
            return s;
        }
        let s = self.expr_inner(e, scope, at);
        self.fits(&s, false);
        s
    }

    fn expr_inner(&self, e: &Expr, scope: &[String], at: At) -> String {
        let s = self.code(e, scope, at);
        // Of a pipe, only the last step is this call.
        if is_pipe(e) { s } else { self.shown(e, s) }
    }

    fn code(&self, e: &Expr, scope: &[String], at: At) -> String {
        match &e.k {
            ExprKind::Lit { v: Value::String(t), raw: true } if fits_raw(t) => self.raw_text(t, at.depth),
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
            ExprKind::Call { f, args, using, .. } => {
                if is_pipe(e) {
                    return self.pipes(e, scope, at);
                }
                if let ExprKind::Builtin { name, .. } = &f.k {
                    if (name == "++" || name == "Text.of")
                        && let Some(t) = self.interpolation(e, scope)
                    {
                        return t;
                    }
                    if let Some(s) = self.operators(e, scope, at) {
                        return s;
                    }
                    if let ("neg" | "!", [x]) = (name.as_str(), &args[..]) {
                        let sign = if name == "!" { "!" } else { "-" };
                        return format!("{sign}{}", after_word(self.operand(x, UNARY, scope, at.after(sign))));
                    }
                    if self.is_element(e) {
                        return self.markup(e, scope, at);
                    }
                }
                self.among(&format!("{}(", self.operand(f, VALUE, scope, at.ends(1))), &args_of(args, using), ")", scope, at)
            }
            ExprKind::Dict { .. } | ExprKind::Derive { .. } => "?dictionary".into(),
            ExprKind::Lam { params, body } => {
                if let Some(path) = getter(e) {
                    return self.expr(path, scope, at);
                }
                let mut sc = scope.to_vec();
                sc.extend(params.iter().map(|p| p.n.clone()));
                let mut head = format!("fn({}) =>", self.params(params));
                if self.breaks() && at.after(&head).col > self.width {
                    let line = self.ind(at.depth + 1);
                    let each: String = params.iter().map(|p| format!("{line}{},\n", self.params(std::slice::from_ref(p)))).collect();
                    head = format!("fn(\n{each}{}) =>", self.ind(at.depth));
                }
                self.lead(&head, body, &sc, at)
            }
            ExprKind::Let { .. } | ExprKind::Match { let_else: true, .. } => self.block(e, scope, at),
            ExprKind::If { c, t, e: el } => {
                let head = self.before_brace("if ", c, scope, at);
                let then = self.block(t, scope, at);
                // One way on lines of its own, all of them.
                let after = At::line(at.depth, 0).after("} else ");
                let other = if matches!(el.k, ExprKind::If { .. }) { self.expr_inner(el, scope, after) } else { self.block(el, scope, at) };
                format!("{head}{then} else {other}")
            }
            ExprKind::Match { scrut, cases, .. } => {
                let head = self.before_brace("match ", scrut, scope, at);
                let arm = |c: &Case, at: At| {
                    let mut sc = scope.to_vec();
                    sc.extend(pat_binds(&c.pat));
                    self.lead(&format!("{} =>", self.pat(&c.pat)), &c.body, &sc, at)
                };
                if !self.breaks() {
                    return format!("{head}{{ {} }}", cases.iter().map(|c| arm(c, at)).collect::<Vec<_>>().join(", "));
                }
                let line = At::line(at.depth + 1, 1);
                let arms: String = cases.iter().map(|c| format!("{}{},\n", self.ind(line.depth), arm(c, line))).collect();
                format!("{head}{{\n{arms}{}}}", self.ind(at.depth))
            }
            ExprKind::Record { type_, fields, short } => {
                // Fields copied from one local (`g: m.g`) print as `..m`, the way `T { f: x, ..m }` resolves.
                let best = spread_from(fields);
                let name = |x: &Expr| match &x.k {
                    ExprKind::Local { .. } => Some(self.expr_inner(x, scope, at)),
                    _ => self.value(x),
                };
                let own = fields.iter().filter(|(f, x)| !(best.is_some() && copied_from(f, x) == best));
                let heads: Vec<(String, &Expr)> =
                    own.map(|(f, x)| if short.contains(f) && name(x).as_ref() == Some(f) { (String::new(), x) } else { (format!("{f}:"), x) }).collect();
                let mut args: Vec<Arg> = heads.iter().map(|(head, x)| Arg::Of(head, x)).collect();
                if let Some(b) = best {
                    args.push(Arg::As(format!("..{}", self.expr_inner(&Expr::new(ExprKind::Local { i: b }), scope, at))));
                }
                self.among(&format!("{} {{", type_name(type_, self.names)), &args, "}", scope, at)
            }
            ExprKind::Field { e: x, name } => {
                // `.a.b` is one path, not a field of `.a`.
                let path = matches!(x.k, ExprKind::FieldPath { .. }) || getter(x).is_some();
                format!("{}.{name}", self.operand(x, if path { VALUE + 1 } else { VALUE }, scope, at.before(js_len(name) + 1)))
            }
            ExprKind::Ctor { ctor, args, .. } => {
                let name = self.value(e).unwrap_or_else(|| ctor.clone());
                if args.is_empty() { name } else { self.among(&format!("{name}("), &args_of(args, &None), ")", scope, at) }
            }
            ExprKind::List { items } => self.among("[", &args_of(items, &None), "]", scope, at),
            ExprKind::Hole { name } => format!("?{}", if name.is_empty() { "hole" } else { name }),
            ExprKind::Resume { v, s } => {
                let args: Vec<Arg> = [Some(v), s.as_ref()].into_iter().flatten().map(|e| Arg::Of("", e)).collect();
                self.among("resume(", &args, ")", scope, at)
            }
            ExprKind::Handle { eff, args, state, body, ops, ret } => {
                if !self.breaks() {
                    return self.full();
                }
                let st: Vec<String> = state.iter().map(|s| if s.n.is_empty() { "s".to_string() } else { s.n.clone() }).collect();
                let targs = match args {
                    Some(a) if !a.is_empty() => format!("<{}>", a.iter().map(|t| print_type(t, self.names, None, &self.tps)).collect::<Vec<_>>().join(", ")),
                    _ => String::new(),
                };
                let with = format!(" with {}{targs}", type_name(eff, self.names));
                let b = after_word(before_word(self.expr(body, scope, at.after("handle ").ends(js_len(&with) + 2))));
                let head = format!("handle {b}{with}");
                let init = state.as_ref().map_or(String::new(), |s| {
                    let ty = s.t.as_ref().map_or(String::new(), |t| format!(": {}", print_type(t, self.names, None, &self.tps)));
                    let name = format!("({}{ty} = ", st[0]);
                    format!("{name}{})", self.expr(&s.init, scope, at.after(&head).after(&name).ends(3)))
                });
                let line = At::line(at.depth + 1, 1);
                let clause = |c: &shadow_core::ast::HandleClause| {
                    let ns: Vec<String> = c.names.iter().enumerate().map(|(i, n)| if n.is_empty() { format!("x{i}") } else { n.clone() }).collect();
                    let mut sc = scope.to_vec();
                    sc.extend(st.iter().cloned());
                    sc.extend(ns.iter().cloned());
                    format!("{}{},\n", self.ind(line.depth), self.lead(&format!("{}({}) =>", c.op, ns.join(", ")), &c.body, &sc, line))
                };
                let clauses: String = ops.iter().chain(ret.as_deref()).map(clause).collect();
                format!("{head}{init} {{\n{clauses}{}}}", self.ind(at.depth))
            }
            ExprKind::Try { e: x } => {
                let least = if holds(x) == PIPE { PIPE } else { VALUE };
                format!("{}?", self.operand(x, least, scope, at.before(1)))
            }
        }
    }
}

/// Whether `e` is on lines of its own also where one would do. A match is read arm by arm.
fn alone(e: &Expr) -> bool {
    matches!(e.k, ExprKind::Match { .. })
}

/// The arguments of a call, as they stand between its brackets.
fn args_of<'e>(args: &'e [Expr], using: &'e Option<Vec<Expr>>) -> Vec<Arg<'e>> {
    args.iter().map(|a| Arg::Of("", a)).chain(using.iter().flatten().map(|u| Arg::Of("using", u))).collect()
}
