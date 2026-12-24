//! Lints: warnings about code that checks but is
//! probably not what you meant. Modeled on Clippy: every lint has a stable
//! snake_case name, a group, and a level (allow, warn or deny). Correctness
//! lints are errors by default; suspicious, style and complexity lints warn;
//! pedantic lints are off until turned on.

use crate::core::{builtin, child_binds, children, eff_base, grant_covers, table_eff};
use crate::cover::{self, Misnamed};
use crate::print::{Names, print_effect};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Case, Expr, ExprKind, NodeSpan, Pat, TermDef, Type};
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Pos, ShadowError, Span};
use std::collections::{BTreeMap, HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Allow,
    Warn,
    Deny,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Allow => "allow",
            Level::Warn => "warn",
            Level::Deny => "deny",
        }
    }
}

/// Groups and their default levels.
pub const GROUPS: &[(&str, Level, &str)] = &[
    ("correctness", Level::Deny, "code that is almost certainly wrong; rejected by default"),
    ("suspicious", Level::Warn, "code that is probably a mistake"),
    ("style", Level::Warn, "code that has a simpler or more usual spelling"),
    ("complexity", Level::Warn, "code that does something simple in a roundabout way"),
    ("pedantic", Level::Allow, "stricter rules, off by default; turn on the ones you want"),
];

/// Every lint: name, group, one-line summary.
pub const LINTS: &[(&str, &str, &str)] = &[
    ("eq_op", "correctness", "both sides of a comparison or arithmetic operator are the same expression"),
    ("endless_recursion", "correctness", "a definition calls itself with the arguments it was given"),
    ("constructor_as_name", "correctness", "a name in a pattern is a constructor but for its capital letters, so it takes every value"),
    ("unused_variable", "suspicious", "a parameter or `let` binding is never used"),
    ("unused_effect", "suspicious", "a function declares an effect it never performs"),
    ("unused_import", "suspicious", "a `use` line imports a name the file never uses"),
    ("division_as_comment", "suspicious", "a comment after a value reads as if it was to divide: `n // 2` is `n`"),
    ("unused_value", "suspicious", "a statement computes a value without effects and throws it away"),
    ("unreachable_pattern", "suspicious", "a match arm can never be reached"),
    ("if_same_then_else", "suspicious", "both branches of an `if` are the same"),
    ("shadowed_impl", "suspicious", "an `impl` takes the place of a library's for the same type"),
    ("whole_table", "suspicious", "every row of a table is read, and only some of them are used"),
    ("bool_comparison", "complexity", "comparing a Bool with `true` or `false`"),
    ("needless_bool", "complexity", "`if c { true } else { false }`"),
    ("let_and_return", "style", "a `let` whose name is returned right away"),
    ("redundant_closure", "style", "a lambda that only calls a function with its own parameters"),
    ("name_case", "style", "a definition name does not follow the usual case"),
    ("shadowed_name", "pedantic", "a binding hides an outer binding with the same name"),
    ("stale_docs", "suspicious", "a definition changed but its doc did not"),
    ("missing_docs", "pedantic", "a definition has no `///` doc"),
    ("deprecated", "suspicious", "a definition uses a name whose doc says it is deprecated"),
];

fn group_of(lint: &str) -> &'static str {
    LINTS.iter().find(|l| l.0 == lint).map_or("style", |l| l.1)
}

fn group_level(g: &str) -> Level {
    GROUPS.iter().find(|x| x.0 == g).map_or(Level::Warn, |x| x.1)
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AllowEntry {
    pub lint: String,
    pub def: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LintConfig {
    /// Level per lint or per group. A lint's own entry wins over its group's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub levels: Option<BTreeMap<String, Level>>,
    /// Lints allowed for one definition, with the reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow: Option<Vec<AllowEntry>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum From {
    Default,
    Group,
    Lint,
    Def,
}

pub fn level_of(lint: &str, def: Option<&str>, cfg: &LintConfig) -> (Level, From) {
    if let Some(d) = def
        && cfg.allow.iter().flatten().any(|a| a.lint == lint && a.def == d)
    {
        return (Level::Allow, From::Def);
    }
    let levels = cfg.levels.as_ref();
    if let Some(l) = levels.and_then(|m| m.get(lint)) {
        return (*l, From::Lint);
    }
    let g = group_of(lint);
    if let Some(l) = levels.and_then(|m| m.get(g)) {
        return (*l, From::Group);
    }
    (group_level(g), From::Default)
}

#[derive(Debug, Clone, PartialEq)]
pub struct Finding {
    pub lint: &'static str,
    pub message: String,
    pub span: Option<Span>,
    pub label: Option<String>,
    pub notes: Vec<String>,
    pub help: Vec<Help>,
    /// When `span` is a whole expression's span: that span as the resolver
    /// writes it in JSON, with the node's sub-spans (`op`, `params`, ...) after
    /// `start` and `end`. `span` itself stays the plain span.
    pub span_json: Option<Value>,
    /// When every edit in `help` replaces that whole expression: its span as JSON, as above.
    pub edit_span_json: Option<Value>,
}

impl Finding {
    /// A finding made outside this module (docs, libraries): message, span and label.
    pub fn make(lint: &'static str, message: String, span: Option<Span>, label: impl Into<String>) -> Finding {
        Finding::new(lint, message, span, label)
    }
    pub fn with_help(self, h: Help) -> Finding {
        self.help(h)
    }
    fn new(lint: &'static str, message: String, span: Option<Span>, label: impl Into<String>) -> Finding {
        Finding { lint, message, span, label: Some(label.into()), notes: vec![], help: vec![], span_json: None, edit_span_json: None }
    }
    fn help(mut self, h: Help) -> Finding {
        self.help.push(h);
        self
    }
    /// The finding's span is `e`'s whole span (and, with `edits`, so is every edit's).
    fn at_node(mut self, e: &Expr, edits: bool) -> Finding {
        if let Some(ns) = &e.span {
            let j = node_span_json(ns, matches!(e.k, ExprKind::Match { .. }));
            if edits {
                self.edit_span_json = Some(j.clone());
            }
            self.span_json = Some(j);
        }
        self
    }
}

/// A node's span as it serializes in JSON: the resolver's span
/// object for the node, `start` and `end` and then whichever sub-spans that kind
/// of node carries (a binary operator's `op`, a lambda's `params`, a statement's
/// `stmt`, `name` and `value`, ...). The key order is fixed for each kind.
pub fn node_span_json(ns: &NodeSpan, is_match: bool) -> Value {
    let span = |s: &Span| serde_json::to_value(s).unwrap();
    let mut m = Map::new();
    m.insert("start".into(), serde_json::to_value(ns.start).unwrap());
    if let Some(end) = ns.end {
        m.insert("end".into(), serde_json::to_value(end).unwrap());
    }
    if let Some(op) = &ns.op {
        m.insert("op".into(), span(op));
    }
    if ns.semi {
        m.insert("semi".into(), json!(true));
    }
    if is_match {
        m.insert("trailingComma".into(), json!(ns.trailing_comma));
    }
    if let Some(ps) = &ns.params {
        m.insert("params".into(), Value::Array(ps.iter().map(span).collect()));
    }
    if ns.stmt {
        m.insert("stmt".into(), json!(true));
    }
    if let Some(n) = &ns.name {
        m.insert("name".into(), span(n));
    }
    if let Some(v) = &ns.value {
        m.insert("value".into(), span(v));
    }
    Value::Object(m)
}

/// What linting a term needs to know beyond the definition.
pub struct LintEnv<'a> {
    /// The effects a referenced definition declares, or None when unknown (treated as effectful).
    pub effects_of: &'a dyn Fn(&Expr) -> Option<Vec<String>>,
    /// The source text the spans point into, when there is one. Fixes need it.
    pub source: Option<&'a str>,
    /// Effects the body actually performs, from the typechecker.
    pub performed: Option<&'a [String]>,
    /// Arms that are never reached, as the typechecker gives them.
    pub never: &'a [(usize, usize)],
    /// Names in patterns that are constructors but for their capital letters, as the typechecker
    /// gives them.
    pub misnamed: &'a [Misnamed],
    /// How the code being linted names types and tables, to print effects as it writes them.
    pub names: &'a dyn Names,
    /// The library that asks a database for some of a table's rows, if it is pinned.
    pub queries: Option<&'a Queries>,
}

/// The library that asks a database for some of a table's rows, as it is pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queries {
    pub alias: String,
    /// Whether it has `exists`, which its first version has not.
    pub exists: bool,
}

fn tick(s: &str) -> String {
    format!("`{s}`")
}

/// A help line with optional edits.
fn fix(message: impl Into<String>, edits: Option<Vec<Edit>>, a: Applicability) -> Help {
    Help { message: message.into(), edits, applicability: Some(a) }
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn slice16(line: &[u16], from: usize, to: usize) -> String {
    let to = to.min(line.len());
    let from = from.min(to);
    String::from_utf16_lossy(&line[from..to])
}

/// The source's lines in UTF-16 (spans count columns that way), split the first time one is
/// needed: most definitions have nothing to report, and a file has many definitions.
struct Lines<'a> {
    src: &'a str,
    split: std::cell::OnceCell<Vec<Vec<u16>>>,
}

impl<'a> Lines<'a> {
    fn new(src: &'a str) -> Lines<'a> {
        Lines { src, split: std::cell::OnceCell::new() }
    }
    fn all(&self) -> &[Vec<u16>] {
        self.split.get_or_init(|| self.src.split('\n').map(u16s).collect())
    }
    fn line(&self, n: u32) -> &[u16] {
        if n == 0 {
            return &[];
        }
        self.all().get(n as usize - 1).map_or(&[], |l| l.as_slice())
    }
    fn slice(&self, s: &Span) -> String {
        let end = s.end.unwrap_or(s.start);
        let sc = (s.start.col as usize).saturating_sub(1);
        if s.start.line == end.line {
            return slice16(self.line(s.start.line), sc, (end.col as usize).saturating_sub(1));
        }
        let first = self.line(s.start.line);
        let mut parts = vec![slice16(first, sc, first.len())];
        for l in s.start.line + 1..end.line {
            parts.push(String::from_utf16_lossy(self.line(l)));
        }
        parts.push(slice16(self.line(end.line), 0, (end.col as usize).saturating_sub(1)));
        parts.join("\n")
    }
    /// The span to delete to remove a statement or arm: the span plus the spaces after it,
    /// and the whole line when nothing else is left on it.
    fn removal(&self, s: &Span) -> Option<Span> {
        let end = s.end?;
        let start_line = self.line(s.start.line);
        let end_line = self.line(end.line);
        let before = slice16(start_line, 0, (s.start.col as usize).saturating_sub(1));
        let mut end_col = end.col as usize;
        while end_col - 1 < end_line.len() && (end_line[end_col - 1] == b' ' as u16 || end_line[end_col - 1] == b'\t' as u16) {
            end_col += 1;
        }
        let after = slice16(end_line, end_col - 1, end_line.len());
        if before.trim().is_empty() && after.trim().is_empty() && (end.line as usize) < self.all().len() {
            return Some(Span::new(Pos { line: s.start.line, col: 1 }, Pos { line: end.line + 1, col: 1 }));
        }
        Some(Span::new(s.start, Pos { line: end.line, col: end_col as u32 }))
    }
}

/// What stands at `at` in the text of a file.
pub fn text_at(source: &str, at: &Span) -> String {
    Lines::new(source).slice(at)
}

fn is_upper_camel(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_uppercase()) && cs.all(|c| c.is_ascii_alphanumeric())
}

fn is_lower_camel(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase()) && cs.all(|c| c.is_ascii_alphanumeric())
}

fn is_lower_seg(s: &str) -> bool {
    let mut cs = s.chars();
    cs.next().is_some_and(|c| c.is_ascii_lowercase()) && cs.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
}

/// First UTF-16 unit changed in case, as `s[0].toLowerCase() + s.slice(1)` does for ASCII and BMP text.
fn case_first(s: &str, upper: bool) -> String {
    let mut cs = s.chars();
    match cs.next() {
        None => String::new(),
        Some(c) => {
            let f: String = if upper { c.to_uppercase().collect() } else { c.to_lowercase().collect() };
            f + cs.as_str()
        }
    }
}

fn lower_camel(s: &str) -> String {
    let parts: Vec<&str> = s.split('_').filter(|p| !p.is_empty()).collect();
    if parts.is_empty() {
        return s.to_string();
    }
    let mut out = case_first(parts[0], false);
    for p in &parts[1..] {
        out.push_str(&case_first(p, true));
    }
    out
}

pub(crate) fn upper_camel(s: &str) -> String {
    case_first(&lower_camel(s), true)
}

/// The span of `name` on the line of `pos`, at or after it.
fn find_name(lines: Option<&Lines>, pos: Option<Pos>, name: &str) -> Option<Span> {
    let pos = pos?;
    let fallback = Some(Span::start(pos));
    let Some(lines) = lines else { return fallback };
    let line = lines.line(pos.line);
    if line.is_empty() {
        return fallback;
    }
    let needle = u16s(name);
    let word = |c: u16| c < 128 && ((c as u8).is_ascii_alphanumeric() || c == b'_' as u16);
    let mut i = (pos.col as usize).saturating_sub(1);
    while i + needle.len() <= line.len() {
        if line[i..i + needle.len()] == needle[..] {
            let before_ok = i == 0 || !(word(line[i - 1]) || line[i - 1] == b'.' as u16);
            let after_ok = i + needle.len() == line.len() || !word(line[i + needle.len()]);
            if before_ok && after_ok {
                let col = i as u32 + 1;
                return Some(Span::new(Pos { line: pos.line, col }, Pos { line: pos.line, col: col + needle.len() as u32 }));
            }
        }
        i += 1;
    }
    fallback
}

fn name_case(name: &str, kind: &str, out: &mut Vec<Finding>, pos: Option<Pos>, lines: Option<&Lines>) {
    let segs: Vec<&str> = name.split('.').collect();
    let last = segs[segs.len() - 1];
    // A namespace segment is lowercase (`todos.add`), or names a type the functions are about (`List.take`).
    let ns_ok = segs[..segs.len() - 1].iter().all(|s| is_lower_seg(s) || is_upper_camel(s));
    let last_ok = if kind == "type" { is_upper_camel(last) } else { is_lower_camel(last) };
    if ns_ok && last_ok {
        return;
    }
    let mut want: Vec<String> = segs[..segs.len() - 1].iter().map(|s| s.to_lowercase().replace('_', "")).collect();
    want.push(if kind == "type" { upper_camel(last) } else { lower_camel(last) });
    let want = want.join(".");
    out.push(
        Finding::new(
            "name_case",
            format!(
                "{kind} name {} should be {}{}",
                tick(name),
                if kind == "type" { "UpperCamelCase" } else { "lowerCamelCase" },
                if ns_ok { "" } else { " with lowercase namespace segments" }
            ),
            find_name(lines, pos, name),
            "named here",
        )
        .help(Help::msg(format!("rename it: {} (a rename changes no hash and no caller)", tick(&format!("shadow rename {name} {want}"))))),
    );
}

/// Lint a type declaration's name and constructors.
pub fn lint_type(name: &str, ctors: &[String], pos: Option<Pos>, source: Option<&str>) -> Vec<Finding> {
    let mut out = vec![];
    let lines = source.map(Lines::new);
    name_case(name, "type", &mut out, pos, lines.as_ref());
    for c in ctors {
        if !is_upper_camel(c) {
            let span = find_name(lines.as_ref(), pos, c);
            out.push(
                Finding::new("name_case", format!("constructor {} should be UpperCamelCase", tick(c)), span, "constructor")
                    .help(Help::msg(format!("call it {}, here and in every pattern and value that uses it", tick(&upper_camel(c))))),
            );
        }
    }
    out
}

const EQ_OPS: &[&str] = &["==", "!=", "<", "<=", ">", ">=", "-", "/", "%", "&&", "||"];

fn always(op: &str) -> Option<&'static str> {
    Some(match op {
        "==" | "<=" | ">=" => "`true`",
        "!=" | "<" | ">" => "`false`",
        "-" | "%" => "`0`",
        "/" => "`1` (or a division by zero)",
        _ => return None,
    })
}

fn is_bool_lit(e: &Expr) -> bool {
    matches!(&e.k, ExprKind::Lit { v: Value::Bool(_), .. })
}

fn bool_of(e: &Expr) -> Option<bool> {
    match &e.k {
        ExprKind::Lit { v: Value::Bool(b), .. } => Some(*b),
        _ => None,
    }
}

fn needs_parens(e: &Expr) -> bool {
    !match &e.k {
        ExprKind::Local { .. } | ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::Lit { .. } | ExprKind::Field { .. } => true,
        ExprKind::Call { f, .. } => !matches!(&f.k, ExprKind::Builtin { name, .. } if !name.chars().any(|c| c.is_ascii_alphabetic())),
        _ => false,
    }
}

/// Does `e` read the local with de Bruijn index `i`?
pub fn uses_local(e: &Expr, i: u32) -> bool {
    match &e.k {
        ExprKind::Local { i: j } => *j == i,
        ExprKind::Call { f, args, .. } => uses_local(f, i) || args.iter().any(|a| uses_local(a, i)),
        ExprKind::Lam { params, body } => uses_local(body, i + params.len() as u32),
        ExprKind::Let { value, body, .. } => uses_local(value, i) || uses_local(body, i + 1),
        ExprKind::If { c, t, e } => uses_local(c, i) || uses_local(t, i) || uses_local(e, i),
        ExprKind::Match { scrut, cases, .. } => uses_local(scrut, i) || cases.iter().any(|c| uses_local(&c.body, i + binds(&c.pat).len() as u32)),
        ExprKind::Record { fields, .. } => fields.iter().any(|(_, x)| uses_local(x, i)),
        ExprKind::Field { e, .. } => uses_local(e, i),
        ExprKind::Ctor { args, .. } => args.iter().any(|a| uses_local(a, i)),
        ExprKind::List { items } => items.iter().any(|a| uses_local(a, i)),
        ExprKind::Try { e } => uses_local(e, i),
        ExprKind::Resume { v, s } => uses_local(v, i) || s.as_ref().is_some_and(|s| uses_local(s, i)),
        ExprKind::Handle { state, body, ops, ret, .. } => {
            let st = state.is_some() as u32;
            state.as_ref().is_some_and(|s| uses_local(&s.init, i))
                || uses_local(body, i)
                || ops.iter().chain(ret.as_deref()).any(|c| uses_local(&c.body, i + st + c.names.len() as u32))
        }
        _ => false,
    }
}

fn binds(p: &Pat) -> Vec<String> {
    match p {
        Pat::Bind { n } => vec![n.clone()],
        Pat::Ctor { args, .. } => args.iter().flat_map(binds).collect(),
        _ => vec![],
    }
}

/// Where a pattern starts, if that is a constructor.
fn starts(p: &Pat) -> Option<Pos> {
    if let Pat::Ctor { span, .. } = p { span.map(|s| s.start) } else { None }
}

/// Does an earlier pattern `a` match everything pattern `b` matches?
fn covers(a: &Pat, b: &Pat) -> bool {
    match a {
        Pat::Wild | Pat::Bind { .. } => true,
        Pat::Lit { v, .. } => matches!(b, Pat::Lit { v: w, .. } if v == w),
        Pat::Ctor { ctor, args, .. } => match b {
            Pat::Ctor { ctor: c2, args: a2, .. } => ctor == c2 && args.len() == a2.len() && args.iter().zip(a2).all(|(x, y)| covers(x, y)),
            _ => false,
        },
    }
}

/// No effects anywhere inside, including inside lambdas. Holes and calls through locals count as effects.
fn is_pure(e: &Expr, env: &LintEnv) -> bool {
    match &e.k {
        ExprKind::Hole { .. } | ExprKind::Try { .. } | ExprKind::Handle { .. } | ExprKind::Resume { .. } => false,
        ExprKind::Call { f, args, .. } => {
            match &f.k {
                ExprKind::Builtin { name, .. } => {
                    if builtin(name).is_some_and(|b| matches!(&b.sig, Type::Fn { eff, .. } if !eff.is_empty())) {
                        return false;
                    }
                }
                ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => match (env.effects_of)(f) {
                    Some(eff) if eff.is_empty() => {}
                    _ => return false,
                },
                ExprKind::Ctor { .. } => {}
                _ => return false,
            }
            args.iter().all(|a| is_pure(a, env))
        }
        ExprKind::Lam { body, .. } => is_pure(body, env),
        ExprKind::Let { value, body, .. } => is_pure(value, env) && is_pure(body, env),
        ExprKind::If { c, t, e } => is_pure(c, env) && is_pure(t, env) && is_pure(e, env),
        ExprKind::Match { scrut, cases, .. } => is_pure(scrut, env) && cases.iter().all(|c| is_pure(&c.body, env)),
        ExprKind::Record { fields, .. } => fields.iter().all(|(_, x)| is_pure(x, env)),
        ExprKind::Field { e, .. } => is_pure(e, env),
        ExprKind::Ctor { args, .. } => args.iter().all(|a| is_pure(a, env)),
        ExprKind::List { items } => items.iter().all(|a| is_pure(a, env)),
        _ => true,
    }
}

/// Functions that use some of a list, or only how many it has.
const SOME_OF: &[&str] = &[
    "List.all",
    "List.any",
    "List.count",
    "List.filter",
    "List.filterMap",
    "List.find",
    "List.findIndex",
    "List.first",
    "List.get",
    "List.isEmpty",
    "List.last",
    "List.length",
    "List.take",
];

/// Functions that give all of a list back in another order.
const ORDER_OF: &[&str] = &["List.reverse", "List.sort", "List.sortBy"];

struct Linter<'a> {
    out: Vec<Finding>,
    /// The tables read as a whole that are reported, by where that is in memory.
    whole: HashSet<*const Expr>,
    /// The arms of a match that are never reached, by where that is in memory.
    never: HashSet<(*const Expr, usize)>,
    /// The names of an arm that look like constructors, by where its match is in memory.
    misnamed: HashMap<(*const Expr, usize), Vec<&'a Misnamed>>,
    lines: Option<Lines<'a>>,
    env: &'a LintEnv<'a>,
    d: &'a TermDef,
    is_test: bool,
}

impl Linter<'_> {
    fn text(&self, s: Option<Span>) -> Option<String> {
        let s = s?;
        s.end?;
        self.lines.as_ref().map(|l| l.slice(&s))
    }
    fn pure(&self, e: &Expr) -> bool {
        is_pure(e, self.env)
    }

    /// The function of the language or of std that a call is to, and the list it is given.
    fn on_list<'e>(&self, e: &'e Expr) -> Option<(String, &'e Expr)> {
        let ExprKind::Call { f, args, .. } = &e.k else { return None };
        let name = match &f.k {
            ExprKind::Builtin { name, .. } => name.clone(),
            _ => self.called(f)?,
        };
        Some((name.strip_prefix("std.").map(str::to_string).unwrap_or(name), args.first()?))
    }

    /// What a definition is called here: by its hash once it is stored, and by its name before.
    fn called(&self, e: &Expr) -> Option<String> {
        match &e.k {
            ExprKind::BRef { name, .. } => Some(name.clone()),
            ExprKind::Ref { h, .. } => self.env.names.term(h),
            _ => None,
        }
    }

    /// A name in a pattern that was probably meant to be a constructor.
    fn as_name(&mut self, name: &str, m: &Misnamed, arm: Option<Pos>) {
        let span = find_name(self.lines.as_ref(), arm, name);
        let edits = span.filter(|s| s.end.is_some()).map(|span| vec![Edit { span, text: m.meant.clone() }]);
        let message = format!("{} is a new name here, and takes every value", tick(name));
        let ctor = m.meant.split('(').next().unwrap_or_default();
        self.out.push(Finding::new("constructor_as_name", message, span, format!("not the constructor {}", tick(ctor))).help(fix(
            format!("write {}", tick(&m.meant)),
            edits,
            Applicability::Maybe,
        )));
    }

    /// Without what only puts a list in another order.
    fn unordered<'e>(&self, e: &'e Expr) -> &'e Expr {
        match self.on_list(e) {
            Some((name, list)) if ORDER_OF.contains(&name.as_str()) => self.unordered(list),
            _ => e,
        }
    }

    /// The table that `e` reads as a whole.
    fn all_rows(&self, e: &Expr) -> Option<String> {
        let (_, table) = self.on_list(e).filter(|(name, _)| name == "Table.rows")?;
        self.called(table)
    }

    /// Is local `i` only ever a list that some is used of?
    fn some_of(&self, e: &Expr, i: u32) -> bool {
        let is_it = |e: &Expr| matches!(e.k, ExprKind::Local { i: j } if j == i);
        if is_it(e) {
            return false;
        }
        let list = self.on_list(e).filter(|(name, list)| SOME_OF.contains(&name.as_str()) && is_it(self.unordered(list))).map(|(_, list)| list);
        children(e).into_iter().zip(child_binds(e)).all(|(c, binds)| list.is_some_and(|l| std::ptr::eq(l, c)) || self.some_of(c, i + binds))
    }

    /// Every row of a table is read (at `rows`) for what the function `used` takes of them, or,
    /// where they are `filtered` first, of those that are left.
    fn whole_table(&mut self, rows: &Expr, used: &str, filtered: bool) {
        let (Some(Queries { alias: db, exists }), Some(table)) = (self.env.queries, self.all_rows(rows)) else { return };
        if self.is_test || !self.whole.insert(rows) {
            return;
        }
        let (count, one) = (["List.length", "List.isEmpty"].contains(&used), ["List.first", "List.get", "List.last"].contains(&used));
        let query = if count && !filtered {
            format!("Table.count({table})")
        } else {
            let some = if filtered || !(one || used == "List.take") { format!(" |> {db}.where(..)") } else { String::new() };
            let rows = format!("{db}.from({table}){some}");
            match used {
                "List.any" if *exists => format!("{rows} |> {db}.exists"),
                "List.isEmpty" if *exists => format!("!{db}.exists({rows})"),
                "List.length" | "List.isEmpty" | "List.all" | "List.any" | "List.count" => format!("{rows} |> {db}.count"),
                "List.find" | "List.findIndex" => format!("{rows} |> {db}.first"),
                "List.first" | "List.get" | "List.last" => format!("{rows} |> {db}.orderBy(..) |> {db}.first"),
                "List.take" => format!("{rows} |> {db}.orderBy(..) |> {db}.limit(..) |> {db}.all"),
                _ => format!("{rows} |> {db}.all"),
            }
        };
        let why = if count && !filtered { "only to count them" } else { "and uses only some" };
        let f = Finding::new(
            "whole_table",
            format!("this reads every row of {} {why}", tick(&table)),
            rows.span.as_ref().map(|s| s.span()),
            "the whole table, each time this runs",
        );
        self.out.push(f.help(Help::msg(format!("ask for what you need: {}", tick(&query)))).at_node(rows, false));
    }

    fn walk(&mut self, e: &Expr, scope: &[String]) {
        let sp = e.span.clone();
        let whole = sp.as_ref().map(|s| s.span());
        match &e.k {
            ExprKind::Let { n, t, value, body, fields } => {
                let rows = self.unordered(value);
                if self.all_rows(rows).is_some() && uses_local(body, 0) && self.some_of(body, 0) {
                    self.whole_table(rows, "List.filter", false);
                }
                self.walk(value, scope);
                if n != "_" {
                    if scope.contains(n) && !n.starts_with('_') {
                        self.out.push(Finding::new(
                            "shadowed_name",
                            format!("{} hides an earlier binding with the same name", tick(n)),
                            sp.as_ref().and_then(|s| s.name),
                            "this binding hides the earlier one",
                        ));
                    }
                    let name_or_whole = sp.as_ref().and_then(|s| s.name).or(whole);
                    let named = sp.as_ref().is_some_and(|s| s.name.is_some());
                    if !n.starts_with('_') && !uses_local(body, 0) {
                        let removable = self.pure(value);
                        let removal =
                            if sp.as_ref().is_some_and(|s| s.stmt) { self.lines.as_ref().and_then(|l| l.removal(whole.as_ref().unwrap())) } else { None };
                        let help = if removable {
                            fix("remove it; its value has no effects", removal.map(|r| vec![Edit { span: r, text: String::new() }]), Applicability::Machine)
                        } else {
                            fix(
                                format!("the value has an effect or can return early (`?`); to keep that and drop the name, bind it to {}", tick("_")),
                                sp.as_ref().and_then(|s| s.name).map(|nm| vec![Edit { span: nm, text: "_".into() }]),
                                Applicability::Machine,
                            )
                        };
                        let f = Finding::new("unused_variable", format!("unused binding {}", tick(n)), name_or_whole, "never used").help(help);
                        self.out.push(if named { f } else { f.at_node(e, false) });
                    } else if matches!(body.k, ExprKind::Local { i: 0 }) && !(self.d.impl_.is_some() && n == "result") {
                        // (An impl method's `result` binding is made by the resolver to check the method's return type.)
                        let value_text = self.text(sp.as_ref().and_then(|s| s.value));
                        let body_end = body.span.as_ref().and_then(|b| b.end);
                        let whole_let = match (&sp, body_end) {
                            (Some(s), Some(end)) => Some(Span::new(s.start, end)),
                            _ => None,
                        };
                        let edits = match (whole_let, value_text) {
                            (Some(w), Some(v)) => Some(vec![Edit { span: w, text: v }]),
                            _ => None,
                        };
                        let f = Finding::new(
                            "let_and_return",
                            format!("{} is returned right after it is bound", tick(n)),
                            name_or_whole,
                            "bound here and returned on the next line",
                        )
                        .help(fix(
                            "return the value directly",
                            edits,
                            if t.is_some() { Applicability::Maybe } else { Applicability::Machine },
                        ));
                        self.out.push(if named { f } else { f.at_node(e, false) });
                    }
                } else if *fields == 0 && sp.as_ref().is_some_and(|s| s.stmt) && self.pure(value) && !matches!(&value.k, ExprKind::Lit { v: Value::Null, .. }) {
                    let s = sp.as_ref().unwrap();
                    let removal = self.lines.as_ref().and_then(|l| l.removal(&s.span()));
                    let mut f =
                        Finding::new("unused_value", "this statement has no effect".into(), Some(s.value.unwrap_or(s.span())), "computed, then thrown away");
                    f.notes = vec!["a statement `e;` discards the value of `e`, and this expression performs no effects".into()];
                    if s.value.is_none() {
                        f = f.at_node(e, false);
                    }
                    self.out.push(f.help(fix(
                        "use the value, or remove the statement",
                        removal.map(|r| vec![Edit { span: r, text: String::new() }]),
                        Applicability::Maybe,
                    )));
                }
                let mut sc = scope.to_vec();
                sc.push(n.clone());
                self.walk(body, &sc);
            }
            ExprKind::Lam { params, body } => {
                let np = params.len() as u32;
                for (i, p) in params.iter().enumerate() {
                    let pspan = sp.as_ref().and_then(|s| s.params.as_ref()).and_then(|ps| ps.get(i).copied());
                    if scope.contains(&p.n) && !p.n.starts_with('_') {
                        self.out.push(Finding::new(
                            "shadowed_name",
                            format!("{} hides an earlier binding with the same name", tick(&p.n)),
                            pspan,
                            "this parameter hides the earlier one",
                        ));
                    }
                    if p.n.starts_with('_') || uses_local(body, np - 1 - i as u32) {
                        continue;
                    }
                    let edits = pspan.filter(|s| s.end.is_some()).map(|s| vec![Edit { span: s, text: format!("_{}", p.n) }]);
                    self.out.push(Finding::new("unused_variable", format!("unused parameter {}", tick(&p.n)), pspan, "never used in the lambda").help(fix(
                        format!("if it is unused on purpose, name it {}", tick(&format!("_{}", p.n))),
                        edits,
                        Applicability::Machine,
                    )));
                }
                // fn(x) => f(x)  ->  f
                if let ExprKind::Call { f, args, .. } = &body.k {
                    let callee_ok = match &f.k {
                        ExprKind::Ref { .. } | ExprKind::BRef { .. } => true,
                        // That is how `"${x}"` is stored.
                        ExprKind::Builtin { name, .. } if name == "Text.of" => false,
                        ExprKind::Builtin { name, .. } => {
                            let mut cs = name.chars();
                            cs.next().is_some_and(|c| c.is_ascii_uppercase()) && {
                                let rest: String = cs.collect();
                                let alpha_end = rest.find(|c: char| !c.is_ascii_alphabetic()).unwrap_or(rest.len());
                                rest[alpha_end..].starts_with('.') && rest[alpha_end + 1..].chars().next().is_some_and(|c| c.is_ascii_lowercase())
                            }
                        }
                        _ => false,
                    };
                    if np > 0
                        && args.len() == params.len()
                        && args.iter().enumerate().all(|(j, a)| matches!(a.k, ExprKind::Local { i } if i == np - 1 - j as u32))
                        && callee_ok
                    {
                        let callee = self.text(f.span.as_ref().map(|s| s.span()));
                        let is_builtin = matches!(f.k, ExprKind::Builtin { .. });
                        let edits = match (&callee, whole.filter(|w| w.end.is_some())) {
                            (Some(c), Some(w)) => Some(vec![Edit { span: w, text: c.clone() }]),
                            _ => None,
                        };
                        self.out.push(
                            Finding::new(
                                "redundant_closure",
                                format!("this lambda only calls {}", callee.as_ref().map_or("a function".to_string(), |c| tick(c))),
                                whole,
                                "can be the function itself",
                            )
                            .help(fix(
                                callee.as_ref().map_or("pass the function directly".to_string(), |c| format!("pass {} directly", tick(c))),
                                edits,
                                if is_builtin { Applicability::Maybe } else { Applicability::Machine },
                            ))
                            .at_node(e, true),
                        );
                    }
                }
                let mut sc = scope.to_vec();
                sc.extend(params.iter().map(|p| p.n.clone()));
                self.walk(body, &sc);
            }
            ExprKind::Call { f, args, .. } => {
                if let Some((used, mut list)) = self.on_list(e).filter(|(name, _)| SOME_OF.contains(&name.as_str())) {
                    // Of `List.length(List.filter(rows, f))`, the length is what is asked for.
                    let mut filtered = false;
                    loop {
                        list = self.unordered(list);
                        let Some((_, inner)) = self.on_list(list).filter(|(name, _)| SOME_OF.contains(&name.as_str())) else { break };
                        (list, filtered) = (inner, true);
                    }
                    self.whole_table(list, &used, filtered);
                }
                let op = match &f.k {
                    ExprKind::Builtin { name, .. } => Some(name.as_str()),
                    _ => None,
                };
                if let (Some(op), 2) = (op, args.len()) {
                    let (l, r) = (&args[0], &args[1]);
                    if (op == "==" || op == "!=") && (is_bool_lit(l) || is_bool_lit(r)) {
                        let (lit, other) = if is_bool_lit(l) { (l, r) } else { (r, l) };
                        let lv = bool_of(lit).unwrap();
                        let negate = (op == "==") != lv;
                        let ot = self.text(other.span.as_ref().map(|s| s.span()));
                        let fixed = ot.map(|t| if negate { if needs_parens(other) { format!("!({t})") } else { format!("!{t}") } } else { t });
                        let edits = match (&fixed, whole.filter(|w| w.end.is_some())) {
                            (Some(fx), Some(w)) => Some(vec![Edit { span: w, text: fx.clone() }]),
                            _ => None,
                        };
                        let msg = match &fixed {
                            Some(fx) if !fx.is_empty() => format!("write {}", tick(fx)),
                            _ => {
                                if negate {
                                    "use `!` on the value".into()
                                } else {
                                    "use the value itself".into()
                                }
                            }
                        };
                        self.out.push(
                            Finding::new("bool_comparison", format!("comparing with {}", tick(&lv.to_string())), whole, "this comparison is not needed")
                                .help(fix(msg, edits, Applicability::Machine))
                                .at_node(e, true),
                        );
                    }
                    if EQ_OPS.contains(&op) && !self.is_test && l == r && self.pure(l) {
                        let label = always(op).map_or("same expression on both sides".to_string(), |a| format!("this is always {a}"));
                        self.out.push(
                            Finding::new("eq_op", format!("both sides of {} are the same expression", tick(op)), whole, label)
                                .help(Help::msg("one side probably names the wrong value"))
                                .at_node(e, false),
                        );
                    }
                }
                self.walk(f, scope);
                for a in args {
                    self.walk(a, scope);
                }
            }
            ExprKind::If { c, t, e: el } => {
                if is_bool_lit(t) && is_bool_lit(el) && bool_of(t) != bool_of(el) {
                    let ct = self.text(c.span.as_ref().map(|s| s.span()));
                    let neg = bool_of(t) == Some(false);
                    let fixed = ct.map(|t| if neg { if needs_parens(c) { format!("!({t})") } else { format!("!{t}") } } else { t });
                    let edits = match (&fixed, whole.filter(|w| w.end.is_some())) {
                        (Some(fx), Some(w)) => Some(vec![Edit { span: w, text: fx.clone() }]),
                        _ => None,
                    };
                    let msg = match &fixed {
                        Some(fx) if !fx.is_empty() => format!("write {}", tick(fx)),
                        _ => "use the condition directly".into(),
                    };
                    self.out.push(
                        Finding::new(
                            "needless_bool",
                            "this `if` returns the condition itself".into(),
                            whole,
                            if neg { "this is the condition, negated" } else { "this is the condition" },
                        )
                        .help(fix(msg, edits, Applicability::Machine))
                        .at_node(e, true),
                    );
                } else if t == el {
                    let tt = self.text(t.span.as_ref().map(|s| s.span()));
                    let edits = match (tt, whole.filter(|w| w.end.is_some())) {
                        (Some(x), Some(w)) if self.pure(c) => Some(vec![Edit { span: w, text: x }]),
                        _ => None,
                    };
                    self.out.push(
                        Finding::new("if_same_then_else", "both branches of this `if` are the same".into(), whole, "the condition makes no difference")
                            .help(fix("if that is intended, use the branch directly; otherwise change one of them", edits, Applicability::Maybe))
                            .at_node(e, true),
                    );
                }
                self.walk(c, scope);
                self.walk(t, scope);
                self.walk(el, scope);
            }
            ExprKind::Match { scrut, cases, .. } => {
                self.walk(scrut, scope);
                let mut seen: Vec<&Pat> = vec![];
                let mut catch_all: Option<usize> = None;
                let mut misnamed = false;
                for (i, c) in cases.iter().enumerate() {
                    let Case { pat, body, span: arm } = c;
                    let dup = seen.iter().any(|p| covers(p, pat));
                    // Below a name that was meant to be a constructor an arm takes less than it should.
                    if !misnamed && (catch_all.is_some() || dup || self.never.contains(&(e as *const Expr, i))) {
                        let removal = arm.as_ref().and_then(|a| self.lines.as_ref().and_then(|l| l.removal(a)));
                        self.out.push(
                            Finding::new(
                                "unreachable_pattern",
                                "unreachable match arm".into(),
                                *arm,
                                match () {
                                    _ if catch_all.is_some() => "an earlier arm matches everything",
                                    _ if dup => "an earlier arm already matches this",
                                    _ => "the earlier arms already match all of this",
                                },
                            )
                            .help(fix(
                                "remove it, or move it above the arm that catches it",
                                removal.map(|r| vec![Edit { span: r, text: String::new() }]),
                                Applicability::Machine,
                            )),
                        );
                    }
                    seen.push(pat);
                    if catch_all.is_none() && matches!(pat, Pat::Wild | Pat::Bind { .. }) {
                        catch_all = Some(i);
                    }
                    let names = binds(pat);
                    let found = self.misnamed.get(&(e as *const Expr, i)).cloned().unwrap_or_default();
                    for m in found.into_iter().filter(|m| !uses_local(body, (names.len() - 1 - m.nth) as u32)) {
                        misnamed = true;
                        self.as_name(&names[m.nth], m, arm.map(|a| a.start).or_else(|| starts(pat)));
                    }
                    let mut sc = scope.to_vec();
                    sc.extend(names);
                    self.walk(body, &sc);
                }
            }
            ExprKind::Record { fields, .. } => {
                for (_, x) in fields {
                    self.walk(x, scope);
                }
            }
            ExprKind::Field { e, .. } | ExprKind::Try { e } => self.walk(e, scope),
            ExprKind::Ctor { args, .. } => {
                for a in args {
                    self.walk(a, scope);
                }
            }
            ExprKind::List { items } => {
                for a in items {
                    self.walk(a, scope);
                }
            }
            ExprKind::Handle { state, body, ops, ret, .. } => {
                if let Some(s) = state {
                    self.walk(&s.init, scope);
                }
                self.walk(body, scope);
                for c in ops.iter().chain(ret.as_deref()) {
                    let mut sc = scope.to_vec();
                    if let Some(s) = state {
                        sc.push(s.n.clone());
                    }
                    sc.extend(c.names.iter().cloned());
                    self.walk(&c.body, &sc);
                }
            }
            ExprKind::Resume { v, s } => {
                self.walk(v, scope);
                if let Some(s) = s {
                    self.walk(s, scope);
                }
            }
            _ => {}
        }
    }
}

/// Lint one term definition. Returns findings for every lint, whatever its level.
pub fn lint_term(name: &str, d: &TermDef, is_test: bool, env: &LintEnv) -> Vec<Finding> {
    let matches = if env.never.is_empty() && env.misnamed.is_empty() { vec![] } else { cover::matches_in(&d.body) };
    let never = env.never.iter().filter_map(|&(m, arm)| Some((*matches.get(m)?, arm))).collect();
    let mut misnamed: HashMap<_, Vec<&Misnamed>> = HashMap::new();
    for m in env.misnamed {
        if let Some(e) = matches.get(m.at) {
            misnamed.entry((*e, m.arm)).or_default().push(m);
        }
    }
    let mut l = Linter { out: vec![], whole: HashSet::new(), never, misnamed, lines: env.source.map(Lines::new), env, d, is_test };
    let ds = d.spans.clone();

    // A canonical impl is named after its trait and type (`Show.User`), not written by hand.
    if d.impl_.as_ref().is_none_or(|i| i.named) {
        let mut out = std::mem::take(&mut l.out);
        name_case(name, if is_test { "test" } else { "function" }, &mut out, ds.as_ref().map(|s| s.name.start), l.lines.as_ref());
        l.out = out;
    }

    let ExprKind::Lam { params, body } = &d.body.k else { return l.out };
    // unused parameters of the definition itself
    let np = params.len() as u32;
    for (i, p) in params.iter().enumerate() {
        if p.n.starts_with('_') || uses_local(body, np - 1 - i as u32) {
            continue;
        }
        let span = ds.as_ref().and_then(|s| s.params.as_ref()).and_then(|ps| ps.get(i).copied());
        let edits = span.filter(|s| s.end.is_some()).map(|s| vec![Edit { span: s, text: format!("_{}", p.n) }]);
        l.out.push(Finding::new("unused_variable", format!("unused parameter {}", tick(&p.n)), span, "never used in the body").help(fix(
            format!("if it is unused on purpose, name it {}", tick(&format!("_{}", p.n))),
            edits,
            Applicability::Machine,
        )));
    }

    // unused effects
    if let (false, Some(performed), Type::Fn { eff, .. }) = (is_test, env.performed, &d.sig) {
        let performed: HashSet<&str> = performed.iter().map(|s| s.as_str()).collect();
        // A bare `Db` is used by a call that performs `Db<links>`, and a library's tables by one of
        // them; a local effect by any use of it.
        let head = |e: &str| -> String { if e.starts_with('#') { e.find('[').map_or(e, |i| &e[..i]).to_string() } else { eff_base(e).to_string() } };
        let all_of = |e: &str| table_eff(e).is_some_and(|t| t.ends_with(".*"));
        let used = |e: &str| {
            performed.contains(e)
                || performed
                    .iter()
                    .any(|p| head(p) == e || (e.starts_with('#') && head(p) == head(e)) || (all_of(e) && grant_covers([e.to_string()].iter(), p)))
        };
        let unused: Vec<&String> = eff.iter().filter(|e| !used(e)).collect();
        if !unused.is_empty() {
            let keep: Vec<&String> = eff.iter().filter(|e| used(e)).collect();
            let span = ds.as_ref().and_then(|s| s.eff);
            let tparams: Vec<String> = d.tparams.iter().flatten().map(|p| p.n.clone()).collect();
            let written = |es: &[&String]| es.iter().map(|e| print_effect(e, &tparams, Some(env.names))).collect::<Vec<_>>();
            let declared = format!("/ {{{}}}", written(&keep).join(", "));
            let edits = span.map(|sp| {
                if !keep.is_empty() {
                    vec![Edit { span: sp, text: declared.clone() }]
                } else {
                    let start = ds.as_ref().and_then(|d| d.ret.end).unwrap_or(sp.start);
                    vec![Edit { span: Span { start, end: sp.end }, text: String::new() }]
                }
            });
            let ticks: Vec<String> = written(&unused).iter().map(|e| tick(e)).collect();
            let many = unused.len() > 1;
            let mut f = Finding::new(
                "unused_effect",
                format!("{} declares {} but never performs {}", tick(name), ticks.join(", "), if many { "them" } else { "it" }),
                span,
                format!("{} {} never performed", ticks.join(", "), if many { "are" } else { "is" }),
            );
            f.notes = vec!["every declared effect must be granted by the environments that serve this function".into()];
            let msg = if keep.is_empty() {
                "remove the effects from the signature".to_string()
            } else {
                format!("declare only what the body performs: {}", tick(&declared))
            };
            l.out.push(f.help(fix(msg, edits, Applicability::Maybe)));
        }
    }

    let scope: Vec<String> = params.iter().map(|p| p.n.clone()).collect();
    l.walk(body, &scope);
    l.out
}

/// The first call in `e` of something `own` knows, with the parameters of the enclosing function
/// as its arguments, in their order. `params` counts them and `inner` what is bound since. What is
/// in a lambda or a handler's clause may never run, so it is left out.
fn same_call<'e>(e: &'e Expr, params: u32, inner: u32, own: &dyn Fn(&Expr) -> bool) -> Option<&'e Expr> {
    let at = |e: &'e Expr, more: u32| same_call(e, params, inner + more, own);
    match &e.k {
        ExprKind::Call { f, args, .. } => {
            let given = |(j, a): (usize, &Expr)| matches!(a.k, ExprKind::Local { i } if i + 1 + j as u32 == inner + params);
            if args.len() == params as usize && args.iter().enumerate().all(given) && own(f) {
                return Some(e);
            }
            at(f, 0).or_else(|| args.iter().find_map(|a| at(a, 0)))
        }
        ExprKind::Let { value, body, .. } => at(value, 0).or_else(|| at(body, 1)),
        ExprKind::If { c, t, e } => at(c, 0).or_else(|| at(t, 0)).or_else(|| at(e, 0)),
        ExprKind::Match { scrut, cases, .. } => at(scrut, 0).or_else(|| cases.iter().find_map(|c| at(&c.body, binds(&c.pat).len() as u32))),
        ExprKind::Record { fields, .. } => fields.iter().find_map(|(_, x)| at(x, 0)),
        ExprKind::Ctor { args: xs, .. } | ExprKind::List { items: xs } => xs.iter().find_map(|x| at(x, 0)),
        ExprKind::Field { e, .. } | ExprKind::Try { e } => at(e, 0),
        ExprKind::Handle { body, .. } => at(body, 0),
        _ => None,
    }
}

/// Code without effects gives the same answer to the same arguments. A definition that calls itself
/// with the ones it was given never gets to it. Takes the definition as the checker leaves it, where
/// `==` or `Json.from` says whose impl it uses, and its place in its cycle once it is stored.
pub fn lint_recursion(name: &str, d: &TermDef, member: Option<i64>, env: &LintEnv) -> Option<Finding> {
    // Never to give an answer is what a function that returns `Never` says of itself.
    let never = matches!(&d.sig, Type::Fn { ret, .. } if **ret == Type::Never);
    if never || !env.performed.is_some_and(|p| p.is_empty()) {
        return None;
    }
    let own = |e: &Expr| match &e.k {
        ExprKind::BRef { name: n, .. } => n == name,
        ExprKind::CRef { i, .. } => Some(*i) == member,
        _ => false,
    };
    let ExprKind::Lam { params, body } = &d.body.k else { return None };
    let span = |e: &Expr| e.span.as_ref().map(|s| s.span());
    let Some(impl_) = &d.impl_ else {
        let e = same_call(body, params.len() as u32, 0, &own)?;
        let f = Finding::new(
            "endless_recursion",
            format!("{} calls itself with the arguments it was given", tick(name)),
            span(e),
            "the same call again, so it never ends",
        );
        return Some(f.help(Help::msg("change an argument on the way to a case that ends")).at_node(e, false));
    };
    let ExprKind::Record { fields, .. } = &body.k else { return None };
    fields.iter().find_map(|(method, f)| {
        let ExprKind::Lam { params, body } = &f.k else { return None };
        // An operator or a function such as `Json.from` that takes what the method takes calls it.
        let calls = |f: &Expr| match &f.k {
            ExprKind::Method { trait_, m, d: Some(d) } => *trait_ == impl_.trait_ && m == method && own(d),
            ExprKind::Builtin { d: Some(ds), .. } => ds.first().is_some_and(own),
            _ => false,
        };
        let e = same_call(body, params.len() as u32, 0, &calls)?;
        let ExprKind::Call { f, .. } = &e.k else { return None };
        let by = match &f.k {
            ExprKind::Builtin { name, .. } => tick(name),
            _ => tick(&format!("{}.{method}", env.names.type_(&impl_.trait_).unwrap_or_else(|| impl_.trait_.clone()))),
        };
        let instead = match (impl_.trait_.as_str(), params.len()) {
            ("Decode", _) => "read the parts it is made of from the JSON",
            (_, 2) => "compare what is inside, such as a field",
            _ => "go by what is inside, such as a field",
        };
        let f = Finding::new(
            "endless_recursion",
            format!("the {} of {} calls itself with the arguments it was given", tick(method), tick(name)),
            span(e),
            format!("{by} calls this {} again, so it never ends", tick(method)),
        );
        Some(f.help(Help::msg(instead)).at_node(e, false))
    })
}

/// Lint levels applied to findings: warnings, and denied findings that reject the patch.
#[derive(Debug, Clone, Default)]
pub struct LintReport {
    pub warnings: Vec<Value>,
    pub denied: Vec<Value>,
}

/// Apply levels to findings. The first finding of each lint gets a note saying
/// why it is reported and how to change that, like rustc's "on by default".
pub fn apply_levels(findings: &[(String, Finding)], cfg: &LintConfig, noted: &mut HashSet<String>) -> LintReport {
    let mut r = LintReport::default();
    for (def, f) in findings {
        let (lv, from) = level_of(f.lint, Some(def), cfg);
        if lv == Level::Allow {
            continue;
        }
        let mut notes = f.notes.clone();
        if noted.insert(f.lint.to_string()) {
            let g = group_of(f.lint);
            let why = match from {
                From::Default => format!("{} is {} by default ({g} lints)", tick(f.lint), if lv == Level::Deny { "an error" } else { "a warning" }),
                From::Group => format!("{} is set to {} by the {} group in this workspace", tick(f.lint), lv.as_str(), tick(g)),
                _ => format!("{} is set to {} in this workspace", tick(f.lint), lv.as_str()),
            };
            let how = if lv == Level::Deny {
                format!("`shadow lint set {} warn` makes it a warning", f.lint)
            } else {
                format!("`shadow lint allow {} --in {def}` silences it here", f.lint)
            };
            notes.push(format!("{why}; {how}"));
        }
        let mut d = Map::new();
        d.insert("code".into(), json!("lint"));
        d.insert("id".into(), json!(f.lint));
        d.insert("lint".into(), json!(f.lint));
        d.insert("level".into(), json!(lv.as_str()));
        d.insert("severity".into(), json!(if lv == Level::Deny { "error" } else { "warning" }));
        d.insert("message".into(), json!(f.message));
        d.insert("def".into(), json!(def));
        if let Some(s) = &f.span {
            d.insert("span".into(), f.span_json.clone().unwrap_or_else(|| serde_json::to_value(s).unwrap()));
            d.insert("pos".into(), serde_json::to_value(s.start).unwrap());
        }
        if let Some(l) = &f.label {
            d.insert("label".into(), json!(l));
        }
        if !notes.is_empty() {
            d.insert("notes".into(), json!(notes));
        }
        if !f.help.is_empty() {
            let hs: Vec<Value> = f
                .help
                .iter()
                .map(|h| {
                    if !h.edits.as_ref().is_some_and(|e| !e.is_empty()) {
                        return json!({ "message": h.message });
                    }
                    let mut v = serde_json::to_value(h).unwrap();
                    if let (Some(sj), Some(edits)) = (&f.edit_span_json, v.get_mut("edits").and_then(Value::as_array_mut)) {
                        for ed in edits {
                            ed["span"] = sj.clone();
                        }
                    }
                    v
                })
                .collect();
            d.insert("help".into(), Value::Array(hs));
        }
        if lv == Level::Deny {
            r.denied.push(Value::Object(d));
        } else {
            r.warnings.push(Value::Object(d));
        }
    }
    r
}

/// Throws a "did you mean" error for an unknown lint or group name.
pub fn check_lint_name(name: &str) -> Result<(), Box<ShadowError>> {
    if name == "all" || LINTS.iter().any(|l| l.0 == name) || GROUPS.iter().any(|g| g.0 == name) {
        return Ok(());
    }
    let known: Vec<&str> = std::iter::once("all").chain(GROUPS.iter().map(|g| g.0)).chain(LINTS.iter().map(|l| l.0)).collect();
    let probe = name.replace('-', "_");
    let limit = 2.max(name.encode_utf16().count() / 3);
    let mut best: Option<(&str, usize)> = None;
    for k in known {
        let d = distance(&probe, k);
        if d <= limit && best.is_none_or(|b| d < b.1) {
            best = Some((k, d));
        }
    }
    let help = match best {
        Some((k, _)) => format!("a lint with a similar name exists: `{k}`"),
        None => "`shadow lint list` shows every lint and group".into(),
    };
    let mut detail = Map::new();
    detail.insert("lint".into(), json!(name));
    Err(Box::new(ShadowError::new("usage", format!("unknown lint `{name}`"), None, detail, DiagParts::default().id("S0804").help(vec![Help::msg(help)]))))
}

fn distance(a: &str, b: &str) -> usize {
    let (a, b): (Vec<u16>, Vec<u16>) = (a.encode_utf16().collect(), b.encode_utf16().collect());
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    d[0] = (0..=b.len()).collect();
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
    }
    d[a.len()][b.len()]
}
