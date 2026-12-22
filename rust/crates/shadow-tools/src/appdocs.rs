//! An app's docs, read from what an environment serves: its HTTP API (routes, parameters,
//! bodies, answers, effects), its pages, its schedules, and its data model (tables, their
//! fields with labels, their migrations). Only code and docs are read, never app data.
//! The Hub's app page and the OpenAPI export are drawn from this.

use crate::docview::show_part;
use crate::nav::served_name;
use serde::Serialize;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, DocMap, NsMap, TableNames};
use shadow_core::ast::{Def, Label, Type, plain_name};
use shadow_core::error::ShadowError;
use shadow_deploy::env::{Environments, behind};
use shadow_lang::print::print_type;
use shadow_runtime::{router, schedule};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Param {
    pub name: String,
    /// "path" or "body".
    pub place: String,
    pub ty: String,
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
    /// The handler reads the whole Request itself (its parameters and body are its own).
    pub request: bool,
    pub params: Vec<Param>,
    pub answers: Vec<Answer>,
    pub effects: Vec<String>,
    /// It answers with a page (Html).
    pub page: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub summary: String,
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

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppDocs {
    pub env: String,
    pub ns: String,
    pub seq: i64,
    pub grants: Vec<String>,
    pub routes: Vec<RouteDoc>,
    pub schedules: Vec<ScheduleDoc>,
    pub tables: Vec<TableDoc>,
}

fn label_word(l: Label) -> Option<String> {
    match l {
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
        _ if responds.contains(&"value") => vec![a(0, "any", None)],
        Type::Unit => vec![a(204, "empty", None)],
        Type::Text => vec![a(200, "text", None)],
        Type::Response => vec![a(0, "any", None)],
        t if is_named(t, "Html") => vec![a(200, "html", None)],
        t if is_named(t, "HttpError") => vec![a(0, "error", None)],
        Type::Option { a: inner } => {
            let mut out = answers_of(inner, &[], show);
            out.push(a(404, "text", None));
            out
        }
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

/// What `env` serves, as docs.
pub async fn app_docs(envs: &mut Environments, env: &str, map: &DocMap) -> Result<AppDocs> {
    let Some((rec, _)) = envs.get(env).await? else { return Err(Box::new(ShadowError::simple("missing", format!("no environment {env}")))) };
    let Some(ns_hash) = rec.ns.clone() else { return Err(Box::new(ShadowError::simple("missing", format!("{env} serves nothing yet")))) };
    let ns = envs.cb.get_ns(&ns_hash).await?;
    envs.cb.load_ns(&ns).await?;
    envs.cb.preload(rec.entries.values()).await?;
    let mut routes = vec![];
    let mut schedules = vec![];
    let called = TableNames::new(&envs.cb, &ns);
    let effects_as_called = |effects: &[String]| effects.iter().map(|e| called.effect(e)).collect::<Vec<_>>();
    let table_names: Vec<(String, String)> = ns
        .iter()
        .filter(|(_, h)| envs.cb.try_def(h).is_some_and(|d| matches!(&*d, Def::Table(t) if !t.is_plan())))
        .map(|(n, h)| (n.clone(), h.clone()))
        .collect();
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
        let name = served_name(&envs.cb, &ns, rec.config.routes.get(route).unwrap_or(&shadow_core::hash::short_hash(hash)), hash);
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
        // Behind guards, layers or extractors, it is served with the whole request too.
        let request = matches!(&served.as_term().unwrap_or(t).sig, Type::Fn { params, .. } if matches!(&params[..], [Type::Request]));
        let mut ps = vec![];
        if !request {
            let parts: Vec<&str> = path.split('/').filter(|p| p.starts_with(':') || p.starts_with('*')).collect();
            for (i, p) in params.iter().enumerate() {
                match parts.get(i) {
                    Some(part) => ps.push(Param { name: part[1..].into(), place: "path".into(), ty: show(p) }),
                    None => ps.push(Param { name: "body".into(), place: "body".into(), ty: show(p) }),
                }
            }
        }
        let mut answers = answers_of(ret, made.as_ref().map_or(&[], |m| &m.responds), &show);
        let any = Answer { status: 0, kind: "any".into(), ty: None };
        if made.is_some_and(|m| m.guarded) && !answers.contains(&any) {
            answers.push(any);
        }
        let page = answers.iter().any(|a| a.kind == "html");
        routes.push(RouteDoc {
            method: method.into(),
            path: path.into(),
            handler: name,
            hash: hash.into(),
            sig,
            request,
            params: ps,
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
                let label = td.labels.as_ref().and_then(|l| l.get(f)).and_then(|l| label_word(*l));
                fields.push(Field { name: f.clone(), ty: show(ft), label });
            }
        }
        let migrations = t.from.iter().flatten().map(|m| MigrationDoc { from: show(&m.from), to: show(&m.to) }).collect();
        let (key, row) = (show(&t.key), show(&t.row));
        let s = summary(&mut envs.cb, &ns, map, &name).await;
        tables.push(TableDoc { name, hash, key, row, fields, migrations, summary: s });
    }
    Ok(AppDocs { env: env.into(), ns: ns_hash, seq: rec.seq, grants: effects_as_called(&rec.config.grants), routes, schedules, tables })
}

/// A JSON Schema for a type as the wire carries it (`to_wire_json`): records are objects,
/// Option may be null, a sum type is any of its variants' tags, and a type with an `Encode` of its
/// own is what that says (`written`).
fn schema(cb: &Codebase, written: &HashMap<String, Type>, t: &Type, depth: usize) -> Value {
    if depth > 8 {
        return json!({});
    }
    match t {
        Type::Int => json!({ "type": "integer" }),
        Type::Text => json!({ "type": "string" }),
        Type::Bool => json!({ "type": "boolean" }),
        Type::Unit => json!({ "type": "null" }),
        Type::Json => json!({}),
        Type::List { a } => json!({ "type": "array", "items": schema(cb, written, a, depth + 1) }),
        Type::Option { a } => json!({ "anyOf": [schema(cb, written, a, depth + 1), { "type": "null" }] }),
        Type::Named { h, .. } => match cb.try_def(h).as_deref() {
            Some(Def::Type(td)) => {
                if let Some(t) = written.get(h) {
                    let mut s = schema(cb, written, t, depth + 1);
                    s["title"] = json!(plain_name(&td.name));
                    s
                } else if let Some(rec) = &td.record {
                    let mut props = Map::new();
                    for (f, ft) in rec {
                        props.insert(f.clone(), schema(cb, written, ft, depth + 1));
                    }
                    let req: Vec<&String> = rec.iter().filter(|(_, ft)| !matches!(ft, Type::Option { .. })).map(|(f, _)| f).collect();
                    json!({ "type": "object", "title": plain_name(&td.name), "properties": props, "required": req })
                } else {
                    json!({ "title": plain_name(&td.name) })
                }
            }
            _ => json!({}),
        },
        _ => json!({}),
    }
}

/// An OpenAPI 3.1 document for what `env` serves. Routes whose handler reads the whole
/// Request describe only their path and answers.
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
        let params_t: Vec<Type> = match h.as_deref() {
            Some(Def::Fn(t)) => match &t.sig {
                Type::Fn { params, .. } => params.clone(),
                _ => vec![],
            },
            _ => vec![],
        };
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
        let mut body = None;
        for (i, p) in r.params.iter().enumerate() {
            let s = params_t.get(i).map(|t| schema(&envs.cb, &written, t, 0)).unwrap_or_else(|| json!({ "type": "string" }));
            if p.place == "path" {
                parameters.push(json!({ "name": p.name, "in": "path", "required": true, "schema": s }));
            } else {
                body = Some(json!({ "required": true, "content": { "text/plain": { "schema": s } } }));
            }
        }
        if r.request {
            for p in r.path.split('/').filter_map(|p| p.strip_prefix(':').or_else(|| p.strip_prefix('*'))) {
                parameters.push(json!({ "name": p, "in": "path", "required": true, "schema": { "type": "string" } }));
            }
        }
        if !parameters.is_empty() {
            op.insert("parameters".into(), Value::Array(parameters));
        }
        if let Some(b) = body {
            op.insert("requestBody".into(), b);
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
        for a in &r.answers {
            let (code, v) = match (a.status, a.kind.as_str()) {
                (200, "json") => (
                    "200".to_string(),
                    json!({ "description": "OK", "content": { "application/json": { "schema": ok_t.as_ref().map(|t| schema(&envs.cb, &written, t, 0)).unwrap_or(json!({})) } } }),
                ),
                (200, "text") => ("200".into(), json!({ "description": "OK", "content": { "text/plain": { "schema": { "type": "string" } } } })),
                (200, "html") => ("200".into(), json!({ "description": "A page", "content": { "text/html": {} } })),
                (204, _) => ("204".into(), json!({ "description": "No content" })),
                (404, _) => ("404".into(), json!({ "description": "Not found" })),
                (_, "error") => (
                    "4XX".into(),
                    json!({ "description": "An HttpError", "content": { "application/json": { "schema": { "type": "object", "properties": { "error": { "type": "object" } } } } } }),
                ),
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
