//! An app's docs, read from what an environment serves: its HTTP API (routes, parameters,
//! bodies, answers, effects), its pages, its schedules, and its data model (tables, their
//! fields with labels, their migrations). Only code and docs are read, never app data.
//! The Hub's app page and the OpenAPI export are drawn from this.

use crate::docview::show_part;
use crate::nav::{served_name, type_summary};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, DocMap, NsMap, TableNames};
use shadow_core::ast::{Def, Expr, ExprKind, Label, Type, TypeDef, plain_name};
use shadow_core::error::ShadowError;
use shadow_core::hash::{has_hash_prefix, short_hash};
use shadow_deploy::env::{Environments, behind};
use shadow_lang::core::{FieldTypes, subst_params, walk_type};
use shadow_lang::defaults;
use shadow_lang::print::{Names, print_part, print_type};
use shadow_runtime::{router, schedule};
use std::collections::HashMap;
use std::sync::Arc;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

/// One part of a request that a route reads.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Param {
    /// What the path, the query or the form calls it, `body` for the body, or the name of a type
    /// that reads the request by its own `impl Extract`.
    pub name: String,
    /// "path", "query", "form", "body", or "request" for an `impl Extract`.
    pub place: String,
    pub ty: String,
    /// What it is where a request leaves it out, if its type says so: `20`. `..` if that has a
    /// label, which the docs don't give away.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    #[serde(skip)]
    t: Type,
    /// That default as a request has it.
    #[serde(skip)]
    sent: Option<Value>,
}

impl Param {
    /// Whether a request has to have it. Of a query's and a form's fields those without a default,
    /// but a `Bool` that is left out is `false`, an `Option` is `None` and a `List` is empty.
    fn required(&self) -> bool {
        self.place == "path" || !matches!(self.t, Type::Bool | Type::Option { .. } | Type::List { .. }) && self.default.is_none()
    }

    /// Whether what a request has there can be wrong for a typed handler, which is a 400: a body can
    /// be any JSON, a number or a date can be neither, and a field that takes one text can be missing
    /// or sent twice.
    fn may_be_refused(&self) -> bool {
        match (self.place.as_str(), &self.t) {
            ("body", _) => true,
            ("request", _) | ("path", Type::Text) => false,
            ("path", Type::Option { a }) | (_, Type::List { a }) => **a != Type::Text,
            _ => true,
        }
    }
}

/// One way a route answers: a status and what comes with it.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Answer {
    /// 0 when the handler builds its own Response, so any status can come.
    pub status: u16,
    /// "json", "text", "html", "empty", "error" or "any".
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RouteDoc {
    pub method: String,
    pub path: String,
    pub handler: String,
    pub hash: String,
    pub sig: String,
    /// The guards in front of it, outermost first: each can refuse a caller.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub guards: Vec<String>,
    /// The handler takes the whole Request, so it may read more of it than `params` says.
    pub request: bool,
    pub params: Vec<Param>,
    /// Its parameters say what they read (`Query<T>`, `Body<T>`), rather than taking it by position.
    #[serde(skip)]
    typed: bool,
    pub answers: Vec<Answer>,
    pub effects: Vec<String>,
    /// It answers with a page (Html).
    pub page: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

impl RouteDoc {
    /// What a caller gives it beyond its path, on one line: `query q: Option<Text>, per: Int = 20;
    /// body NewBook; guard shop.clerk`. `None` for a route that takes nothing more, or doesn't say.
    pub fn takes(&self) -> Option<String> {
        let mut out = vec![];
        let by_default = |p: &Param| p.default.as_ref().map_or(String::new(), |code| format!(" = {code}"));
        for place in ["path", "query", "form"] {
            let at = self.params.iter().filter(|p| p.place == place && (place != "path" || p.t != Type::Text));
            let named: Vec<String> = at.map(|p| format!("{}: {}{}", p.name, p.ty, by_default(p))).collect();
            if !named.is_empty() {
                out.push(format!("{place} {}", named.join(", ")));
            }
        }
        out.extend(self.params.iter().filter(|p| p.place == "body").map(|p| format!("body {}", p.ty)));
        out.extend(self.params.iter().filter(|p| p.place == "request").map(|p| p.ty.clone()));
        out.extend(self.guards.iter().map(|g| format!("guard {g}")));
        (!out.is_empty()).then(|| out.join("; "))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScheduleDoc {
    pub name: String,
    pub when: String,
    pub handler: String,
    pub hash: String,
    pub effects: Vec<String>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Field {
    pub name: String,
    pub ty: String,
    /// "Personal" or "Secret".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MigrationDoc {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TableDoc {
    pub name: String,
    pub hash: String,
    pub key: String,
    pub row: String,
    pub fields: Vec<Field>,
    /// Each migration, oldest first.
    pub migrations: Vec<MigrationDoc>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
}

/// What a type of the program holds, as JSON carries it: `{ title: Text }`, `Small | Large`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TypeDoc {
    pub name: String,
    pub shape: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppDocs {
    pub env: String,
    pub ns: String,
    pub seq: i64,
    pub grants: Vec<String>,
    pub routes: Vec<RouteDoc>,
    /// The types in what the routes take and answer, and the ones those hold.
    pub types: Vec<TypeDoc>,
    pub schedules: Vec<ScheduleDoc>,
    pub tables: Vec<TableDoc>,
}

/// The label of a field, if it has one that says more than `@Public`.
fn label_of(td: &TypeDef, f: &str) -> Option<String> {
    match td.labels.as_ref()?.get(f)? {
        Label::Personal => Some("Personal".into()),
        Label::Secret => Some("Secret".into()),
        Label::Public => None,
    }
}

async fn summary(cb: &mut Codebase, ns: &NsMap, map: &DocMap, name: &str) -> String {
    match cb.find_doc(ns, map, name).await {
        Ok(Some(f)) => show_part(cb, ns, name, &f.obj.part).summary(),
        _ => String::new(),
    }
}

fn is_named(t: &Type, n: &str) -> bool {
    matches!(t, Type::Named { h, .. } if h == n)
}

/// How a handler's declared return type answers (see `shadow_runtime::http::render_value`).
/// `responds`: the parts of its value that the program's `impl Respond` answers, in any way.
fn answers_of(ret: &Type, responds: &[&str], show: &dyn Fn(&Type) -> String) -> Vec<Answer> {
    let a = |status: u16, kind: &str, ty: Option<String>| Answer { status, kind: kind.into(), ty };
    match ret {
        // `None` is answered the same whatever the rest is answered through.
        Type::Option { a: inner } => {
            let mut out = answers_of(inner, responds, show);
            let none = a(404, "error", None);
            if !out.contains(&none) {
                out.push(none);
            }
            out
        }
        _ if responds.contains(&"value") => vec![a(0, "any", None)],
        Type::Unit => vec![a(204, "empty", None)],
        Type::Text => vec![a(200, "text", None)],
        Type::Response => vec![a(0, "any", None)],
        t if is_named(t, "Html") => vec![a(200, "html", None)],
        t if is_named(t, "HttpError") => vec![a(0, "error", None)],
        Type::Named { h, args: Some(args) } if h == "Result" && args.len() == 2 => {
            let mut out = answers_of(&args[0], if responds.contains(&"ok") { &["value"] } else { &[] }, show);
            if is_named(&args[1], "HttpError") {
                out.push(a(0, "error", None));
            } else if matches!(args[1], Type::Response) {
                out.push(a(0, "any", None));
            } else {
                // An `impl Respond` answers it.
                out.push(a(0, "error", Some(show(&args[1]))));
            }
            out
        }
        other => vec![a(200, "json", Some(show(other)))],
    }
}

/// What a route reads of a request. A handler that is `typed` says so in its parameters: the
/// fields of `Path<T>`, `Query<T>` and `FormBody<T>`, the JSON body of `Body<T>`, or a type with an
/// `impl Extract`. Any other takes what the path names and then the body, by position.
fn params_of(wire: Wire, path: &str, params: &[Type], typed: bool, names: &dyn Names) -> Vec<Param> {
    let show = |t: &Type| print_type(t, names, None, &[]);
    let param = |name: &str, place: &str, t: &Type| Param { name: name.into(), place: place.into(), ty: show(t), default: None, t: t.clone(), sent: None };
    let parts: Vec<&str> = path.split('/').filter_map(|p| p.strip_prefix(':').or_else(|| p.strip_prefix('*'))).collect();
    if !typed {
        let at = |(i, t): (usize, &Type)| parts.get(i).map_or_else(|| param("body", "body", t), |n| param(n, "path", t));
        return params.iter().enumerate().map(at).collect();
    }
    let of = |t: &Type| if let Type::Named { h, .. } = t { wire.type_def(h) } else { None };
    let fields = |t: &Type| match t {
        Type::Named { h, args } => of(t).and_then(|td| FieldTypes::of(&td, h, args.as_deref().unwrap_or_default()).record).unwrap_or_default(),
        _ => vec![],
    };
    // Browsers leave out a box that isn't checked, so a Bool that is left out is `false`, and a List empty.
    let given = |t: &Type, f: &str, ft: &Type| {
        let default = wire.default_of(&*of(t)?, f, ft).filter(|_| !matches!(ft, Type::Bool | Type::List { .. }))?;
        Some((default.shown(names), default.sent(wire)))
    };
    let mut named = vec![];
    let mut rest = vec![];
    for p in params {
        let inner = if let Type::Named { args: Some(a), .. } = p { a.first() } else { None };
        match (router::wrapper(p), inner) {
            (Some("Body"), Some(t)) => rest.push(param("body", "body", t)),
            (Some("Path"), Some(t)) => named.extend(fields(t)),
            (Some(w), Some(t)) => rest.extend(fields(t).iter().map(|(f, ft)| {
                let (default, sent) = given(t, f, ft).unzip();
                Param { default, sent: sent.flatten(), ..param(f, if w == "Query" { "query" } else { "form" }, ft) }
            })),
            _ if *p == Type::Request => {}
            _ => rest.push(param(&show(p), "request", p)),
        }
    }
    let typed = |n: &str| named.iter().find(|(f, _)| f == n).map_or(Type::Text, |(_, t)| t.clone());
    parts.iter().map(|n| param(n, "path", &typed(n))).chain(rest).collect()
}

/// A guard answers a caller that it refuses with an HttpError, or with a Response of its own.
fn refuses_with_a_response(cb: &Codebase, guard: &str) -> bool {
    let d = cb.try_def(guard);
    let sig = d.as_ref().and_then(|d| d.as_term()).map(|t| &t.sig);
    matches!(sig, Some(Type::Fn { ret, .. }) if matches!(&**ret, Type::Named { args: Some(a), .. } if a.last() == Some(&Type::Response)))
}

/// Adds the shape of every type of the program in `t`, and of those they hold, each once. A type
/// with an `Encode` of its own is what that writes; one that keeps its fields to itself says nothing.
fn add_shapes(wire: Wire, names: &dyn Names, t: &Type, out: &mut IndexMap<String, TypeDoc>) {
    let mut found = vec![];
    walk_type(t, &mut |t| {
        // Not one that is built in (`Result`, `HttpError`), which goes by its name.
        if let Type::Named { h, .. } = t
            && has_hash_prefix(h)
        {
            found.push(h.clone());
        }
    });
    // A type before the ones in it.
    for h in found.into_iter().rev() {
        let Some(d) = wire.type_def(&h) else { continue };
        let written = wire.written.get(&h);
        if out.contains_key(&h) || (d.opaque.is_some() && written.is_none()) {
            continue;
        }
        let shape = written.map_or_else(|| wire.shape(&d, names), |t| print_type(t, names, None, &[]));
        out.insert(h.clone(), TypeDoc { name: print_type(&Type::Named { h: h.clone(), args: None }, names, None, &[]), shape });
        if written.is_none() {
            let fields = d.record.iter().flatten().map(|(_, t)| t);
            for t in fields.chain(d.variants.iter().flatten().flat_map(|(_, ts)| ts)) {
                add_shapes(wire, names, t, out);
            }
        }
    }
}

/// What `env` serves, as docs.
pub async fn app_docs(envs: &mut Environments, env: &str, map: &DocMap) -> Result<AppDocs> {
    let Some((rec, _)) = envs.get(env).await? else { return Err(Box::new(ShadowError::simple("missing", format!("no environment {env}")))) };
    let Some(ns_hash) = rec.ns.clone() else { return Err(Box::new(ShadowError::simple("missing", format!("{env} serves nothing yet")))) };
    let ns = envs.cb.get_ns(&ns_hash).await?;
    envs.cb.load_ns(&ns).await?;
    envs.cb.preload(rec.entries.values()).await?;
    let mut routes = vec![];
    let written = envs.cb.written_types(&ns);
    let mut types = IndexMap::new();
    let mut schedules = vec![];
    let called = TableNames::new(&envs.cb, &ns);
    let effects_as_called = |effects: &[String]| effects.iter().map(|e| called.effect(e)).collect::<Vec<_>>();
    let table_names: Vec<(String, String)> =
        ns.iter().filter(|(_, h)| envs.cb.try_def(h).is_some_and(|d| matches!(*d, Def::Table(_)))).map(|(n, h)| (n.clone(), h.clone())).collect();
    // The docs of what is listed below, read together.
    let mut listed: Vec<String> = table_names.iter().map(|(n, _)| n.clone()).collect();
    listed.extend(rec.entries.iter().map(|(route, h)| served_name(&envs.cb, &ns, rec.config.routes.get(route).unwrap_or(h), h)));
    let docs = envs.cb.docs_of(&ns, map, listed).await;
    envs.cb.preload_docs(docs).await;
    for (route, hash) in &rec.entries {
        if route == router::ROUTER {
            continue;
        }
        let effects = effects_as_called(&envs.effects_of(hash));
        // What promote made for a route calls the handler, which is what there is to read.
        let served = envs.cb.get_def(hash).await?;
        let made = behind(&envs.cb, &served);
        let hash = made.as_ref().map_or(hash.as_str(), |m| m.handler);
        let name = served_name(&envs.cb, &ns, rec.config.routes.get(route).unwrap_or(&short_hash(hash)), hash);
        let s = summary(&mut envs.cb, &ns, map, &name).await;
        let d = envs.cb.get_def(hash).await?;
        let Def::Fn(t) = &*d else { continue };
        let naming = envs.cb.naming(&ns);
        let names = naming.of(&envs.cb, &name);
        let show = |x: &Type| print_type(x, &names, None, &[]);
        let sig = show(&t.sig);
        if schedule::is_schedule_key(route) {
            let (sname, when) = schedule::split_key(route).unwrap_or((route.as_str(), ""));
            schedules.push(ScheduleDoc { name: sname.into(), when: when.into(), handler: name, hash: hash.into(), effects, summary: s });
            continue;
        }
        let (method, path) = route.split_once(' ').unwrap_or((route.as_str(), ""));
        let Type::Fn { params, ret, .. } = &t.sig else { continue };
        // Promote's own definition takes the request, and fills what the handler takes from it.
        let typed = matches!(&served.as_term().unwrap_or(t).sig, Type::Fn { params, .. } if matches!(&params[..], [Type::Request]));
        let guards = made.as_ref().map_or(&[][..], |m| &m.guards);
        // Behind a guard, a handler that takes more than the request takes the guard's value first.
        let takes = match &params[..] {
            [_, rest @ ..] if !guards.is_empty() && params[..] != [Type::Request] => rest,
            all => all,
        };
        let wire = Wire { cb: &envs.cb, written: &written, asked: true };
        let ps = params_of(wire, path, takes, typed, &names);
        let mut answers = answers_of(ret, made.as_ref().map_or(&[], |m| &m.responds), &show);
        let mut or = |status: u16, kind: &str| {
            let a = Answer { status, kind: kind.into(), ty: None };
            if !answers.contains(&a) {
                answers.push(a);
            }
        };
        if typed && ps.iter().any(Param::may_be_refused) {
            or(400, "error");
        }
        if ps.iter().any(|p| p.place == "form") {
            or(415, "error");
        }
        // Whatever stands in front of the handler can answer in its place.
        let made_up = made.as_ref().is_some_and(|m| m.layered) || guards.iter().any(|g| refuses_with_a_response(&envs.cb, g));
        if made_up {
            or(0, "any");
        } else if !guards.is_empty() || ps.iter().any(|p| p.place == "request") {
            or(0, "error");
        }
        // Any answer may be an error too.
        if answers.iter().any(|a| a.kind == "any") {
            answers.retain(|a| a.kind != "error" || a.status != 0 || a.ty.is_some());
        }
        answers.sort_by_key(|a| if a.status == 0 { u16::MAX } else { a.status });
        for t in ps.iter().map(|p| &p.t).chain([&**ret]) {
            add_shapes(wire, &names, t, &mut types);
        }
        let guards = guards.iter().map(|h| names.term(h).unwrap_or_else(|| short_hash(h))).collect();
        let page = answers.iter().any(|a| a.kind == "html");
        routes.push(RouteDoc {
            method: method.into(),
            path: path.into(),
            handler: name,
            hash: hash.into(),
            sig,
            guards,
            request: takes.contains(&Type::Request),
            params: ps,
            typed,
            answers,
            effects,
            page,
            summary: s,
        });
    }
    routes.sort_by(|a, b| (&a.path, &a.method).cmp(&(&b.path, &b.method)));
    let mut tables = vec![];
    for (name, hash) in table_names {
        let d = envs.cb.get_def(&hash).await?;
        let Def::Table(t) = &*d else { continue };
        let naming = envs.cb.naming(&ns);
        let names = naming.of(&envs.cb, &name);
        let show = |x: &Type| print_type(x, &names, None, &[]);
        let mut fields = vec![];
        if let Type::Named { h, .. } = &t.row
            && let Some(rd) = envs.cb.try_def(h)
            && let Def::Type(td) = &*rd
            && let Some(rec) = &td.record
        {
            for (f, ft) in rec {
                fields.push(Field { name: f.clone(), ty: show(ft), label: label_of(td, f) });
            }
        }
        let migrations = t.from.iter().flatten().map(|m| MigrationDoc { from: show(&m.from), to: show(&m.to) }).collect();
        let (key, row) = (show(&t.key), show(&t.row));
        let s = summary(&mut envs.cb, &ns, map, &name).await;
        tables.push(TableDoc { name, hash, key, row, fields, migrations, summary: s });
    }
    Ok(AppDocs {
        env: env.into(),
        ns: ns_hash,
        seq: rec.seq,
        grants: effects_as_called(&rec.config.grants),
        routes,
        types: types.into_values().collect(),
        schedules,
        tables,
    })
}

/// What a field is that a request leaves out.
enum LeftOut {
    Is(Expr),
    /// Something in it is `@Personal` or `@Secret`, and more people may read an app's docs than its
    /// code.
    Unsaid,
}

impl LeftOut {
    fn shown(&self, names: &dyn Names) -> String {
        if let LeftOut::Is(x) = self { print_part(x, &[], "", names) } else { "..".into() }
    }

    /// As a request has it, if that may be said and not only code of the program knows.
    fn sent(&self, wire: Wire) -> Option<Value> {
        if let LeftOut::Is(x) = self { wire.sent(x) } else { None }
    }
}

/// Types as the wire carries them.
#[derive(Clone, Copy)]
struct Wire<'a> {
    cb: &'a Codebase,
    /// What a type with an `Encode` of its own is written as.
    written: &'a HashMap<String, Type>,
    /// In a request, which may leave out a field that has a default.
    asked: bool,
}

impl Wire<'_> {
    fn type_def(self, h: &str) -> Option<Arc<TypeDef>> {
        self.cb.try_def(h)?.as_type().cloned()
    }

    /// The default of the field `f`, of type `t`.
    fn default_of(self, td: &TypeDef, f: &str, t: &Type) -> Option<LeftOut> {
        let x = defaults::written(td.defaults.as_ref()?.get(f)?, t, &|h| self.type_def(h))?;
        Some(if label_of(td, f).is_some() || self.has_label(&x) { LeftOut::Unsaid } else { LeftOut::Is(x) })
    }

    /// Whether a field in a default is `@Personal` or `@Secret`.
    fn has_label(self, x: &Expr) -> bool {
        match &x.k {
            ExprKind::List { items: parts } | ExprKind::Ctor { args: parts, .. } => parts.iter().any(|x| self.has_label(x)),
            ExprKind::Record { type_, fields, .. } => {
                let td = self.type_def(type_);
                fields.iter().any(|(f, x)| td.as_ref().is_some_and(|td| label_of(td, f).is_some()) || self.has_label(x))
            }
            _ => false,
        }
    }

    /// A type on one line. A field with a default says it: `{ rank: Int = 0, title: Text }`.
    fn shape(self, d: &TypeDef, names: &dyn Names) -> String {
        let name = plain_name(&d.name);
        let Some(fields) = d.record.as_ref().filter(|_| d.defaults.is_some()) else { return type_summary(d, names, name) };
        let field = |(f, t): &(String, Type)| {
            let default = self.default_of(d, f, t).map_or(String::new(), |x| format!(" = {}", x.shown(names)));
            format!("{f}: {}{default}", print_type(t, names, Some(name), d.params.as_deref().unwrap_or_default()))
        };
        format!("{{ {} }}", fields.iter().map(field).collect::<Vec<_>>().join(", "))
    }

    /// A default as a request has it. None if code of the program says how.
    fn sent(self, x: &Expr) -> Option<Value> {
        let all = |xs: &[Expr]| xs.iter().map(|x| self.sent(x)).collect::<Option<Vec<Value>>>();
        match &x.k {
            ExprKind::Lit { v, .. } => Some(v.clone()),
            ExprKind::List { items } => all(items).map(Value::Array),
            ExprKind::Ctor { type_, args, .. } if type_ == "Option" => args.first().map_or(Some(Value::Null), |x| self.sent(x)),
            ExprKind::Record { type_, .. } | ExprKind::Ctor { type_, .. } if self.written.contains_key(type_) => None,
            ExprKind::Record { fields, .. } => fields.iter().map(|(f, x)| Some((f.clone(), self.sent(x)?))).collect::<Option<Map<_, _>>>().map(Value::Object),
            ExprKind::Ctor { ctor, args, .. } if args.is_empty() => Some(json!(ctor)),
            ExprKind::Ctor { ctor, args, .. } => Some(json!({ "tag": ctor, "values": all(args)? })),
            _ => None,
        }
    }

    /// A JSON Schema for a type: records are objects, Option may be null, a sum type is one of its
    /// variants, and a type with an `Encode` of its own is what that says.
    fn schema(self, t: &Type, depth: usize) -> Value {
        if depth > 8 {
            return json!({});
        }
        match t {
            Type::Int => json!({ "type": "integer" }),
            Type::Text => json!({ "type": "string" }),
            Type::Bool => json!({ "type": "boolean" }),
            Type::Unit => json!({ "type": "null" }),
            Type::Json => json!({}),
            Type::List { a } => json!({ "type": "array", "items": self.schema(a, depth + 1) }),
            Type::Option { a } => json!({ "anyOf": [self.schema(a, depth + 1), { "type": "null" }] }),
            Type::Named { h, args: Some(args) } if h == "Patch" && args.len() == 1 => self.schema(&args[0], depth + 1),
            Type::Named { h, args } => match self.type_def(h) {
                Some(td) => {
                    let within = |t: &Type| self.schema(&subst_params(t, args.as_deref().unwrap_or_default()), depth + 1);
                    if let Some(t) = self.written.get(h) {
                        let mut s = self.schema(t, depth + 1);
                        s["title"] = json!(plain_name(&td.name));
                        s
                    } else if let Some(rec) = &td.record {
                        let mut props = Map::new();
                        let mut req = vec![];
                        for (f, ft) in rec {
                            let mut s = within(ft);
                            let default = self.default_of(&td, f, ft).filter(|_| self.asked);
                            if let Some(sent) = default.as_ref().and_then(|x| x.sent(self)) {
                                s["default"] = sent;
                            }
                            if default.is_none() && !matches!(ft, Type::Option { .. }) && !is_named(ft, "Patch") {
                                req.push(f);
                            }
                            props.insert(f.clone(), s);
                        }
                        json!({ "type": "object", "title": plain_name(&td.name), "properties": props, "required": req })
                    } else if let Some(cases) = td.variants.as_ref().filter(|_| td.opaque.is_none()) {
                        // `"Name"`, or its name and its values.
                        let case = |(c, ts): &(String, Vec<Type>)| {
                            let values: Vec<Value> = ts.iter().map(within).collect();
                            json!({ "type": "object", "properties": { "tag": { "const": c }, "values": { "type": "array", "prefixItems": values } }, "required": ["tag", "values"] })
                        };
                        let (bare, full): (Vec<_>, Vec<_>) = cases.iter().partition(|(_, ts)| ts.is_empty());
                        let names = json!({ "enum": bare.iter().map(|(c, _)| c).collect::<Vec<_>>() });
                        let mut s = match full.is_empty() {
                            true => names,
                            false => json!({ "anyOf": (!bare.is_empty()).then_some(names).into_iter().chain(full.into_iter().map(case)).collect::<Vec<_>>() }),
                        };
                        s["title"] = json!(plain_name(&td.name));
                        s
                    } else {
                        json!({ "title": plain_name(&td.name) })
                    }
                }
                _ => json!({}),
            },
            _ => json!({}),
        }
    }
}

/// An OpenAPI 3.1 document for what `env` serves. A handler that takes the whole Request may read
/// more of it than this says.
pub async fn openapi(envs: &mut Environments, env: &str, map: &DocMap, title: &str) -> Result<Value> {
    let app = app_docs(envs, env, map).await?;
    let ns = envs.cb.get_ns(&app.ns).await?;
    let written = envs.cb.written_types(&ns);
    let mut paths = Map::new();
    for r in &app.routes {
        if r.method == "ANY" || r.path.is_empty() {
            continue;
        }
        let path: String = r
            .path
            .split('/')
            .map(|p| if let Some(n) = p.strip_prefix(':').or_else(|| p.strip_prefix('*')) { format!("{{{n}}}") } else { p.to_string() })
            .collect::<Vec<_>>()
            .join("/");
        let h = envs.cb.try_def(&r.hash);
        let ret_t = match h.as_deref() {
            Some(Def::Fn(t)) => match &t.sig {
                Type::Fn { ret, .. } => Some((**ret).clone()),
                _ => None,
            },
            _ => None,
        };
        let mut op = Map::new();
        op.insert("operationId".into(), json!(r.handler));
        if !r.summary.is_empty() {
            op.insert("summary".into(), json!(r.summary));
        }
        let mut parameters = vec![];
        let mut form = vec![];
        let mut body = None;
        let asked = Wire { cb: &envs.cb, written: &written, asked: true };
        for p in &r.params {
            let t = if let Type::Option { a } = &p.t { a } else { &p.t };
            let mut schema = asked.schema(t, 0);
            if let Some(default) = &p.sent {
                schema["default"] = default.clone();
            }
            match p.place.as_str() {
                "path" | "query" => parameters.push(json!({ "name": p.name, "in": p.place, "required": p.required(), "schema": schema })),
                "form" => form.push((p.name.clone(), schema, p.required())),
                // The whole body as text goes to a handler that isn't typed.
                "body" if p.t == Type::Text && !r.typed => body = Some(("text/plain", json!({ "type": "string" }))),
                "body" => body = Some(("application/json", asked.schema(&p.t, 0))),
                _ => {}
            }
        }
        if !form.is_empty() {
            let required: Vec<String> = form.iter().filter(|(_, _, r)| *r).map(|(n, _, _)| n.clone()).collect();
            let fields: Map<String, Value> = form.into_iter().map(|(n, s, _)| (n, s)).collect();
            body = Some(("application/x-www-form-urlencoded", json!({ "type": "object", "properties": fields, "required": required })));
        }
        if !parameters.is_empty() {
            op.insert("parameters".into(), Value::Array(parameters));
        }
        if let Some((media, schema)) = body {
            op.insert("requestBody".into(), json!({ "required": true, "content": { media: { "schema": schema } } }));
        }
        let mut responses = Map::new();
        // The type a 200 carries, under Option and Result.
        let mut ok_t = ret_t.clone();
        loop {
            match ok_t {
                Some(Type::Option { a }) => ok_t = Some(*a),
                Some(Type::Named { ref h, args: Some(ref a) }) if h == "Result" && a.len() == 2 => ok_t = Some(a[0].clone()),
                _ => break,
            }
        }
        let http_error = |says: &str| {
            let text = json!({ "type": "string" });
            let error = json!({ "type": "object", "properties": { "code": text, "message": text }, "required": ["code", "message"] });
            let body = json!({ "type": "object", "properties": { "error": error }, "required": ["error"] });
            json!({ "description": says, "content": { "application/json": { "schema": body } } })
        };
        for a in &r.answers {
            let (code, v) = match (a.status, a.kind.as_str()) {
                (200, "json") => (
                    "200".to_string(),
                    json!({ "description": "OK", "content": { "application/json": { "schema": ok_t.as_ref().map_or(json!({}), |t| Wire { asked: false, ..asked }.schema(t, 0)) } } }),
                ),
                (200, "text") => ("200".into(), json!({ "description": "OK", "content": { "text/plain": { "schema": { "type": "string" } } } })),
                (200, "html") => ("200".into(), json!({ "description": "A page", "content": { "text/html": {} } })),
                (204, _) => ("204".into(), json!({ "description": "No content" })),
                (400, _) => ("400".into(), http_error("The request isn't what it takes")),
                (404, _) => ("404".into(), http_error("Not found")),
                (415, _) => ("415".into(), http_error("The body isn't sent as a form")),
                (_, "error") => ("4XX".into(), http_error("An HttpError")),
                _ => ("default".into(), json!({ "description": "A Response that the handler, or a guard in front of it, builds" })),
            };
            responses.entry(code).or_insert(v);
        }
        responses.entry("500".to_string()).or_insert(json!({ "description": "Failed; the x-shadow-error header names the server log line" }));
        op.insert("responses".into(), Value::Object(responses));
        if !r.effects.is_empty() {
            op.insert("x-shadow-effects".into(), json!(r.effects));
        }
        let entry = paths.entry(path).or_insert_with(|| Value::Object(Map::new()));
        entry[r.method.to_lowercase()] = Value::Object(op);
    }
    Ok(json!({
        "openapi": "3.1.0",
        "info": { "title": title, "version": format!("{env} #{}", app.seq), "x-shadow-namespace": app.ns },
        "paths": paths,
    }))
}
