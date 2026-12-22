//! What a site's documentation takes from the toolchain, so that it says what this very program
//! does: `GET /v1/code/guide`, the language's guide as pages, and `GET /v1/code/explain`, its
//! error codes and lints.

use super::{R, err};
use serde_json::{Value, json};
use shadow_lang::diagnostics::{LintText, index};
use shadow_lang::lint::level_of;
use shadow_lang::mark::{Mark, is_builtin, marked};
use shadow_tools::guide::pages::pages;
use std::collections::HashMap;

fn asked<'a>(q: &'a HashMap<String, String>, k: &str) -> Option<&'a str> {
    q.get(k).map(String::as_str).filter(|s| !s.trim().is_empty())
}

/// Its contents, one page of it, or the topics about a question.
pub(super) async fn guide(q: &HashMap<String, String>) -> R<Value> {
    if let Some(question) = asked(q, "q") {
        return Ok(json!({ "hits": pages().hits(question) }));
    }
    let Some(id) = asked(q, "page") else { return Ok(json!({ "chapters": pages().contents() })) };
    let std = shadow_libs::std_release().await?.release.exports();
    let known = |name: &str| match name.strip_prefix("std.") {
        Some(own) => std.contains_key(own).then_some(Mark::Name),
        None => is_builtin(name).then_some(Mark::Builtin),
    };
    pages().page(id, &known).ok_or_else(|| err("missing", format!("the guide has no page {id}")))
}

/// Every code and lint with its title, or what one of them means.
pub(super) fn explain(q: &HashMap<String, String>) -> R<Value> {
    let Some(id) = asked(q, "id") else {
        let errors: Vec<Value> = index().errors.iter().map(|(id, e)| json!({ "id": id, "title": e.title })).collect();
        let lints: Vec<Value> = index().lints.iter().map(|(id, l)| lint(id, l)).collect();
        return Ok(json!({ "errors": errors, "lints": lints }));
    };
    let (mut v, text) = if let Some((id, l)) = index().lints.iter().find(|(n, _)| *n == id.replace('-', "_")) {
        (lint(id, l), &l.text)
    } else {
        let code = id.to_uppercase();
        let found = index().errors.iter().find(|(n, _)| *n == code);
        let (id, e) = found.ok_or_else(|| err("missing", format!("no error code or lint {id}")))?;
        (json!({ "id": id, "title": e.title }), &e.text)
    };
    let mut blocks = shadow_docs::render::flat(&shadow_docs::parse(text), &|_| Default::default());
    for b in blocks.as_array_mut().into_iter().flatten().filter(|b| b["k"] == "code") {
        let code = b["code"].as_str().unwrap_or_default();
        if code.starts_with("shadow ") {
            b["lang"] = json!("sh");
        } else {
            b["marked"] = json!(marked(code, &|name| is_builtin(name).then_some(Mark::Builtin)));
        }
    }
    v["blocks"] = blocks;
    Ok(v)
}

fn lint(id: &str, l: &LintText) -> Value {
    json!({ "id": id, "title": l.summary, "group": l.group, "level": level_of(id, None, &Default::default()).0.as_str() })
}
