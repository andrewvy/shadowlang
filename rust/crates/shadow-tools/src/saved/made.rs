//! A file as an edit of a branch.

use super::without;
use crate::nav::Result;
use indexmap::IndexMap;
use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest, EditResult, Todo};
use shadow_core::error::{ShadowError, in_a_line};
use std::collections::HashSet;
use std::ops::Range;

/// What a file changes on a branch. What the branch left on an older version of something, and
/// nobody changed since, comes along where it fits the one of now.
#[derive(Clone, Default)]
pub struct Edit {
    pub request: EditRequest,
    /// The parts that were left so, by name, and where they stand.
    pub(super) stayed: Vec<(String, Range<usize>)>,
}

impl Edit {
    /// Whether it has something that was left on an older version.
    pub fn may_stay(&self) -> bool {
        !self.stayed.is_empty()
    }

    /// Make it. What was left on an older version and still doesn't fit the one of now goes on as
    /// it is, a to-do as before.
    pub async fn make(&self, cb: &mut Codebase, branch: &str) -> Result<EditResult> {
        let mut stay: IndexMap<&str, String> = IndexMap::new();
        let mut first: Option<(HashSet<String>, Box<ShadowError>)> = None;
        loop {
            let done = if stay.is_empty() {
                cb.edit(branch, &self.request).await
            } else {
                let places: Vec<Range<usize>> = self.stayed.iter().filter(|(n, _)| stay.contains_key(&**n)).map(|(_, at)| at.clone()).collect();
                cb.edit(branch, &without(&self.request, &places)).await
            };
            let e = match done {
                Ok(done) => return with_todos(cb, done, stay).await,
                Err(e) => e,
            };
            let mut wrong = wrong_in(&e);
            let more: Vec<&str> = self.stayed.iter().map(|(n, _)| &**n).filter(|n| wrong.contains_key(*n) && !stay.contains_key(*n)).collect();
            if more.is_empty() {
                // What is wrong only since they stay is not what has to be changed.
                return Err(match first {
                    Some((names, first)) if wrong.keys().any(|n| !names.contains(n)) => first,
                    _ => e,
                });
            }
            let names = wrong.keys().cloned().collect();
            stay.extend(more.into_iter().filter_map(|n| Some((n, wrong.shift_remove(n)?))));
            first.get_or_insert((names, e));
        }
    }
}

/// An edit with these as to-dos: definitions that stay on an older version, and why.
async fn with_todos(cb: &mut Codebase, mut done: EditResult, stay: IndexMap<&str, String>) -> Result<EditResult> {
    if stay.is_empty() {
        return Ok(done);
    }
    let ns = cb.get_ns(&done.result).await?;
    for (name, error) in stay {
        if let Some(hash) = ns.get(name).filter(|_| done.todos.iter().all(|t| t.name != name)) {
            done.todos.push(Todo { name: name.into(), hash: hash.clone(), error });
        }
    }
    Ok(done)
}

/// The definitions that an error is about, and what is wrong with each.
fn wrong_in(e: &ShadowError) -> IndexMap<String, String> {
    let Some(all) = e.detail.get("errors").and_then(Value::as_array) else {
        return e.detail.get("def").and_then(Value::as_str).map(|def| (def.into(), e.in_a_line())).into_iter().collect();
    };
    let one = |e: &Value| {
        let text = |key: &str| e.get(key).and_then(Value::as_str);
        let pos = e.get("pos").and_then(|p| serde_json::from_value(p.clone()).ok());
        Some((text("def")?.to_string(), in_a_line(text("message")?, text("label"), pos)))
    };
    all.iter().filter_map(one).collect()
}
