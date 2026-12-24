//! What to say of a name that nothing here has: what it most likely stands for, and the edit that
//! writes that instead.

use super::{NameCtx, Resolver, builtin_named, detail, err, from_library, starts_upper, suggest, tick_list, type_named, value_named};
use crate::core::{builtin_typedef, function_names, is_builtin_type, tables, written_builtin};
use crate::defaults::Made;
use crate::foreign::names::{self, Here, Known, Meant};
use crate::print::print_type;
use crate::surface::{SExpr, SExprKind};
use serde_json::json;
use shadow_core::ast::TypeDef;
use shadow_core::error::{Applicability, DiagParts, Edit, Help, ShadowError, Span};
use std::collections::HashSet;
use std::sync::Arc;

/// Values from other languages that look like names: (use instead, why).
fn foreign_value(name: &str) -> Option<(&'static str, &'static str)> {
    const NONE: &str = "absent values are `None` in an `Option<T>`";
    Some(match name {
        "True" | "TRUE" => ("true", "booleans are lowercase"),
        "False" | "FALSE" => ("false", "booleans are lowercase"),
        "nil" | "NULL" | "Nil" | "Nothing" | "none" => ("None", NONE),
        _ if matches!(name.split('.').next(), Some("self" | "this")) => ("", "there are no methods; pass the record as a parameter"),
        _ => return None,
    })
}

/// Everything that code here can name, as it writes it: std's `List.take` without `std.`.
fn written(ctx: &dyn NameCtx) -> Vec<String> {
    let short = |n: String| match n.strip_prefix("std.") {
        Some(s) if ctx.term(s).is_some() || ctx.type_(s).is_some() => s.to_string(),
        _ => n,
    };
    let mut seen = HashSet::new();
    ctx.all_names().into_iter().map(short).chain(function_names().map(str::to_string)).filter(|n| seen.insert(n.clone())).collect()
}

/// The names of values among everything that code here can name.
struct Values<'a> {
    ctx: &'a dyn NameCtx,
    all: Vec<String>,
}

impl<'a> Values<'a> {
    fn of(ctx: &'a dyn NameCtx) -> Values<'a> {
        let is_value = |n: &String| written_builtin(n).is_some() || ctx.term(n).is_some() || declared(ctx, n).is_some_and(|t| is_named_value(&t));
        Values { ctx, all: written(ctx).into_iter().filter(is_value).collect() }
    }
}

impl Known for Values<'_> {
    fn has(&self, name: &str) -> bool {
        value_named(self.ctx, name).is_some()
    }

    fn inside(&self, module: &str) -> Vec<String> {
        let parts = self.all.iter().filter_map(|n| Some((n, n.strip_prefix(module)?.strip_prefix('.')?)));
        // `Show.Int` is what an `impl` is called.
        let is_impl = |n: &String, last: &str| starts_upper(last) && self.ctx.term(n).is_some();
        parts.filter(|(n, last)| !last.contains('.') && !is_impl(n, last)).map(|(_, last)| last.to_string()).collect()
    }
}

/// The type with this name.
fn declared(ctx: &dyn NameCtx, name: &str) -> Option<Arc<TypeDef>> {
    let h = type_named(ctx, name)?;
    builtin_typedef(&h).cloned().or_else(|| ctx.type_def(&h))
}

/// An origin, an asset and a signal are declared like types, and are values.
fn is_named_value(t: &TypeDef) -> bool {
    t.origin.is_some() || t.asset.is_some() || t.signal.is_some()
}

/// The names of a record's fields.
fn fields(t: &TypeDef) -> Vec<&str> {
    t.record.iter().flatten().map(|(f, _)| f.as_str()).collect()
}

/// An edit that puts `to` in the place of what stands there.
fn rename(message: String, span: Span, to: &str) -> Help {
    Help::fix(message, vec![Edit { span, text: to.into() }], Applicability::Maybe)
}

/// A call that names nothing: what is given to it, and where it all stands.
#[derive(Clone, Copy)]
pub(super) struct Called<'e> {
    pub args: &'e [SExpr],
    pub call: &'e SExpr,
    pub piped: bool,
}

impl Resolver<'_> {
    /// `path` names nothing here. `called` if it is what a call calls.
    pub(super) fn unknown(&self, path: &SExpr, scope: &[String], called: Option<Called>) -> Box<ShadowError> {
        let SExprKind::Path { parts } = &path.kind else { unreachable!("a path") };
        let name = parts.join(".");
        let span = Span { start: path.first(), end: path.end };
        if path.short {
            return no_such_local(&name, scope, span);
        }
        let values = Values::of(self.ctx);
        // What std has goes by this name too.
        let short = name.strip_prefix("std.").unwrap_or(&name);
        let meant = match short.rsplit_once('.') {
            Some((module, last)) => names::meant(module, last, &values),
            // `size` may as well be a parameter that somebody forgot, where it isn't called.
            None if called.is_some() || starts_upper(short) => names::meant_alone(short, &values),
            None => None,
        };
        let (mut help, mut notes, mut close) = (vec![], vec![], vec![]);
        if let Some((use_, why)) = foreign_value(&name) {
            help.push(if use_.is_empty() {
                Help::msg(why)
            } else {
                Help::fix(format!("{why}: write `{use_}`"), vec![Edit { span, text: use_.into() }], Applicability::Machine)
            });
        } else if let Some(t) = declared(self.ctx, &name).filter(|t| t.opaque.is_none() && (t.record.is_some() || t.variants.is_some())) {
            help.push(a_value_of(&name, &t, path, called));
        } else {
            match meant {
                Some(Meant::Called(n)) => {
                    help.push(rename(format!("it is called `{n}` here"), span, &n));
                    notes.extend(self.ctx.signature(&n).map(|t| format!("`{n}` has type `{t}`")));
                    close.push(n);
                }
                Some(Meant::Written(how)) => help.push(Help::msg(how)),
                Some(Meant::Close(n)) => {
                    help.push(similar(&n, scope, span));
                    close.push(n);
                }
                // `shop.view`, where there is a `shopView`.
                Some(Meant::NoneOf(module, inside)) => match values.all.iter().find(|n| same_letters(n, short)) {
                    Some(n) => help.push(similar(n, scope, span)),
                    None => notes.push(names::what_it_has(&module, &inside)),
                },
                None => (help, close) = self.like(path, short, scope, &values, called.is_some()),
            }
        }
        help.extend(from_library(&name, values.all.iter()));
        if help.is_empty() && notes.is_empty() {
            let is_value = called.is_none() && !name.contains('.') && !starts_upper(&name);
            help.push(Help::msg(if is_value {
                format!("bind it with `let {name} = ..;`, or take it as a parameter, as in `fn f({name}: Text)`; a function is defined in the same patch")
            } else {
                "define it in the same patch, or find it by type with `shadow find \": Text -> Int\"`".into()
            }));
        }
        err(
            "resolve",
            format!("unknown name `{name}`"),
            Some(path.pos),
            detail(&[("name", json!(name)), ("suggestions", json!(close))]),
            DiagParts::default().id("S0201").span(span).label("not found on this branch").help(help).notes(notes),
        )
    }

    /// What is written nearly like `name`, which other languages don't have either.
    fn like(&self, path: &SExpr, name: &str, scope: &[String], values: &Values, called: bool) -> (Vec<Help>, Vec<String>) {
        let span = Span { start: path.first(), end: path.end };
        // `max` for `List.max`, and `page` where a library is there whose `ui.page` it is.
        let tail = format!(".{name}");
        let (own, given): (Vec<&String>, Vec<&String>) =
            values.all.iter().filter(|n| n.ends_with(&tail)).partition(|n| written_builtin(n).is_none() && self.ctx.term(&format!("std.{n}")).is_none());
        if let Some(full) = own.iter().min_by_key(|n| n.len()) {
            let first = name.split('.').next().unwrap_or(name);
            let prefix = &full[..full.len() - tail.len()];
            let help = format!("`{full}` exists: write it in full, or import it with `use {prefix}.{first}` at the top of the file");
            return (vec![rename(help, span, full)], vec![full.to_string()]);
        }
        if called && let [first, more @ ..] = &given[..] {
            let help = match more {
                [] => rename(format!("it is called `{first}` here"), span, first),
                _ => Help::msg(format!("of these, write the one that is meant in full: {}", tick_list(&given))),
            };
            return (vec![help], given.into_iter().cloned().collect());
        }
        // `Request.id` is nothing that a value called `id` would be.
        let others = values.all.iter().filter(|n| called || !given.contains(n));
        let all: Vec<String> = others.chain(scope).cloned().chain(self.constructors()).collect();
        let close = suggest(name, &all);
        if let Some(n) = close.first() {
            return (vec![similar(n, scope, span)], close);
        }
        // `taks.title`, where `task` is a parameter: what comes first is the unknown name.
        let SExprKind::Path { parts } = &path.kind else { return (vec![], vec![]) };
        let heads: Vec<String> = scope.iter().chain(values.all.iter().filter(|n| !n.contains('.'))).filter(|n| **n != parts[0]).cloned().collect();
        match (suggest(&parts[0], &heads).first(), path.parts_at.first()) {
            (Some(n), Some(at)) if parts.len() > 1 => (vec![similar(n, scope, *at)], vec![n.clone()]),
            _ => (vec![], vec![]),
        }
    }

    /// `name` stands in a pattern, and is no constructor.
    pub(super) fn unknown_ctor(&self, name: &str, span: Span) -> Box<ShadowError> {
        let last = name.rsplit('.').next().unwrap_or(name);
        let help = if let Some((use_, why)) = foreign_value(name).filter(|(use_, _)| !use_.is_empty()) {
            rename(format!("{why}: write `{use_}`"), span, use_)
        } else if let Some(n) = names::constructor(name) {
            rename(format!("it is called `{n}` here"), span, n)
        } else {
            let mut all = self.constructors();
            all.extend(["Some", "None", "Ok", "Err"].map(String::from));
            let close = all.iter().find(|n| same_letters(n, last)).cloned().or_else(|| suggest(last, &all).into_iter().next());
            match close {
                Some(n) => rename(format!("a constructor with a similar name exists: `{n}`"), span, &n),
                None => Help::msg("match on a constructor of the value's type, or write `_` for any value"),
            }
        };
        err(
            "resolve",
            format!("unknown constructor `{name}`"),
            Some(span.start),
            detail(&[("name", json!(name))]),
            DiagParts::default().id("S0203").span(span).label("no type on this branch has this constructor").help(vec![help]),
        )
    }

    /// The constructors of the types that this codebase has itself.
    fn constructors(&self) -> Vec<String> {
        let types = self.ctx.all_names().into_iter().filter(|n| !n.starts_with("std.")).filter_map(|n| self.ctx.type_def(&self.ctx.type_(&n)?));
        types.flat_map(|t| t.variants.iter().flatten().map(|(c, _)| c.clone()).collect::<Vec<_>>()).collect()
    }
}

/// `T { name }`, where nothing is called `name`.
fn no_such_local(name: &str, scope: &[String], span: Span) -> Box<ShadowError> {
    let close: Vec<String> = suggest(name, scope);
    let help = match close.first() {
        Some(n) => rename(format!("a local binding with a similar name exists: `{n}`"), span, &format!("{name}: {n}")),
        None => {
            let hole = Edit { span: Span::at(span.end.unwrap_or(span.start)), text: format!(": ?{name}") };
            Help::fix(format!("say what the field is: `{name}: ..`"), vec![hole], Applicability::Placeholder)
        }
    };
    err(
        "resolve",
        format!("unknown name `{name}`"),
        Some(span.start),
        detail(&[("name", json!(name)), ("suggestions", json!(close))]),
        DiagParts::default().id("S0201").span(span).label(format!("short for `{name}: {name}`, but there is no `{name}` here")).help(vec![help]),
    )
}

/// Whether two names differ only in dots and capitals.
fn same_letters(a: &str, b: &str) -> bool {
    let letters = |n: &str| n.replace('.', "").to_lowercase();
    letters(a) == letters(b)
}

fn similar(name: &str, scope: &[String], span: Span) -> Help {
    let what = match name {
        _ if scope.iter().any(|n| n == name) => "a local binding",
        _ if written_builtin(name).is_some() => "a builtin",
        _ => "a definition",
    };
    rename(format!("{what} with a similar name exists: `{name}`"), span, name)
}

/// How a value of the type `name` is written, where `name(..)` was. A record has its fields in no
/// order, so which argument goes to which field is only known if there is one of each, or if each
/// argument is called like a field.
fn a_value_of(name: &str, t: &TypeDef, path: &SExpr, called: Option<Called>) -> Help {
    let fields = fields(t);
    if t.record.is_none() {
        let all = t.variants.iter().flatten().map(|(c, with)| if with.is_empty() { c.clone() } else { format!("{c}(..)") });
        return Help::msg(format!("`{name}` is a type, whose values are {}", tick_list(all)));
    }
    let how = if fields.is_empty() {
        format!("`{name}` is a type; a value of it is written `{name} {{}}`")
    } else {
        format!("`{name}` is a type; a value of it is written `{name} {{ {}: .. }}`", fields.join(": .., "))
    };
    let edits = called.filter(|c| !c.piped && c.args.len() == fields.len()).and_then(|c| {
        let named: HashSet<&str> = c
            .args
            .iter()
            .filter_map(|a| if let SExprKind::Path { parts } = &a.kind { Some(&parts[..]) } else { None })
            .filter_map(|p| if let [one] = p { Some(one.as_str()) } else { None })
            .collect();
        let field = match &fields[..] {
            all if all.iter().all(|f| named.contains(f)) => String::new(),
            [one] => format!("{one}: "),
            _ => return None,
        };
        let (first, last) = (c.args.first()?.whole(), c.args.last()?.whole());
        Some(vec![
            Edit { span: Span::new(path.end?, first.start), text: format!(" {{ {field}") },
            Edit { span: Span::new(last.end?, c.call.end?), text: " }".into() },
        ])
    });
    match edits {
        Some(edits) => Help::fix(how, edits, Applicability::Maybe),
        None => Help::msg(how),
    }
}

/// The error for a value of a record type that nothing here has. `span` is where its name stands.
pub(super) fn unknown_record(ctx: &dyn NameCtx, name: &str, span: Span) -> Box<ShadowError> {
    let is_record = |n: &str| declared(ctx, n).is_some_and(|t| t.record.is_some());
    let (help, close) = match names::type_(name) {
        Some(Here::Named(n)) if is_record(n) => (Some(rename(format!("it is called `{n}` here"), span, n)), vec![n.to_string()]),
        _ => {
            let types: Vec<String> = ctx.all_names().into_iter().filter(|n| ctx.type_(n).is_some()).collect();
            let close = suggest(name, &types);
            (close.first().map(|n| rename(format!("a type with a similar name exists: `{n}`"), span, n)), close)
        }
    };
    err(
        "resolve",
        format!("unknown record type `{name}`"),
        Some(span.start),
        detail(&[("name", json!(name)), ("suggestions", json!(close))]),
        DiagParts::default().id("S0202").span(span).label("not found on this branch").help(help.into_iter().collect()),
    )
}

/// `name` is declared, and not as a type. `alone`: it is written without type arguments. With one
/// a trait is the type of its impls, `Order<Planet>`.
pub(super) fn not_a_type(ctx: &dyn NameCtx, name: &str, t: &TypeDef, alone: bool, span: Span) -> Option<Box<ShadowError>> {
    let (what, its) = match t {
        TypeDef { trait_: true, .. } if alone => ("a trait", None),
        TypeDef { origin: Some(_), .. } => ("an origin", Some("Origin".to_string())),
        TypeDef { asset: Some(_), .. } => ("an asset", Some("Asset".to_string())),
        TypeDef { signal: Some(of), .. } => {
            ("a signal", Some(format!("Signal<{}>", print_type(of, &Made { params: &[], defs: &|h| ctx.type_def(h) }, None, &[]))))
        }
        _ => return None,
    };
    let help = match its {
        Some(its) => rename(format!("the type of `{name}` is `{its}`"), span, &its),
        None => Help::msg(format!("for any type that has it, take a type parameter, as in `fn f<a: {name}>(x: a)`")),
    };
    Some(err(
        "resolve",
        format!("`{name}` is {what}, not a type"),
        Some(span.start),
        detail(&[("name", json!(name))]),
        DiagParts::default().id("S0202").span(span).label("expected a type").help(vec![help]),
    ))
}

pub(super) fn table_as_a_type(name: &str, span: Span) -> Box<ShadowError> {
    err(
        "resolve",
        format!("`{name}` is a table, not a type"),
        Some(span.start),
        detail(&[("name", json!(name))]),
        DiagParts::default()
            .id("S0202")
            .span(span)
            .label("expected a type")
            .help(vec![Help::msg("the type of a table is what its declaration says, such as `Table<Text, User>`; a row of that one is a `User`")]),
    )
}

/// The error for a type that nothing here has. `args` is how many types it was given, and `span`
/// is where its name stands.
pub(super) fn unknown_type(ctx: &dyn NameCtx, name: &str, args: usize, span: Span) -> Option<Box<ShadowError>> {
    let is_type = |n: &str| is_builtin_type(n) || builtin_named(n).is_some() || type_named(ctx, n).is_some();
    let mut all: Vec<String> = written(ctx).into_iter().filter(|n| declared(ctx, n).is_some_and(|t| !t.trait_ && !t.effect && !is_named_value(&t))).collect();
    all.extend(tables().builtin_types.iter().cloned());
    let (mut help, mut notes, mut close) = (vec![], vec![], vec![]);
    // A `Task` with a type in it is what other languages call a promise too.
    match names::type_(if name == "Task" && args == 1 { "Promise" } else { name }) {
        Some(Here::Named(n)) if is_type(n) => {
            help.push(rename(format!("it is called `{n}` here"), span, n));
            if n == "Dec" {
                notes.push("a `Dec` is an exact decimal, as in `Dec.parse(\"2.5\")`; a whole number is an `Int`".into());
            }
            close.push(n.to_string());
        }
        Some(Here::Written(how)) => help.push(Help::msg(how)),
        _ => {
            close = suggest(name, &all);
            match &close[..] {
                [first, more @ ..] => {
                    help.push(rename(format!("a type with a similar name exists: `{first}`"), span, first));
                    if !more.is_empty() {
                        notes.push(format!("other close matches: {}", more.join(", ")));
                    }
                }
                [] if name.starts_with(|c: char| c.is_ascii_lowercase()) && !name.contains('.') => return None,
                [] => {}
            }
        }
    }
    let library = from_library(name, ctx.all_names().iter());
    if help.is_empty() && library.is_none() {
        // `T`, as in `fn first<T>(xs: List<T>)`.
        if args == 0 && name.len() == 1 {
            let small = name.to_lowercase();
            let say = format!(
                "for any type, take a type parameter, which has a small letter: `fn first<{small}>(xs: List<{small}>): Option<{small}>`, `type Box<{small}> = {{ value: {small} }}`"
            );
            help.push(Help::msg(say));
        }
        let params: Vec<String> = ('a'..='z').take(args).map(String::from).collect();
        let params = if params.is_empty() { String::new() } else { format!("<{}>", params.join(", ")) };
        help.push(Help::msg(format!("declare it in the same patch: `type {name}{params} = {{ field: Text }}`")));
    }
    help.extend(library);
    Some(err(
        "resolve",
        format!("unknown type `{name}`"),
        Some(span.start),
        detail(&[("name", json!(name)), ("suggestions", json!(close))]),
        DiagParts::default().id("S0202").span(span).label("not found on this branch").help(help).notes(notes),
    ))
}
