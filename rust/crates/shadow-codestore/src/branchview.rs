//! A project's branches below a store: deleting them, and bringing them back.
//!
//! | Endpoint | Answer |
//! | --- | --- |
//! | `POST /v1/branches/delete` | takes `{branches: [name]}`, or `{merged: true, keep: [name]}` for every one that is merged into `main` but those. `{deleted, kept}`: each that went, with the changes that `main` lacks (`lost`), or the docs if that is all (`docs`), and the environments that go on with what only it had (`served`); each that could not go, or was to be kept, with the `error` that says why |
//! | `POST /v1/branches/restore` | takes `{branch, to}`: the branch of that name that was deleted last is back as `to`. Its pointer |
//!
//! Both need write or admin scope, as writing the branch's pointer does. A branch that the trust
//! log gives a rule can't go, and none can come back under its name: `shadow_deploy::branches`.

use crate::requestview::{MAX_AT_ONCE, caller, may_write, read_json};
use crate::service::{Body, ProjectService, TokenRecord, json_res};
use hyper::Response;
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_deploy::branches::{Which, delete, restore};

type R<T> = std::result::Result<T, Box<ShadowError>>;

fn err(code: &str, m: impl Into<String>) -> Box<ShadowError> {
    Box::new(ShadowError::simple(code, m))
}

/// The names in a list of the body.
fn names(b: &Value, k: &str) -> R<Vec<String>> {
    let some: Vec<String> = b[k].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(str::to_string)).collect();
    if some.len() > MAX_AT_ONCE { Err(err("usage", format!("at most {MAX_AT_ONCE} at once"))) } else { Ok(some) }
}

/// None: there is no such call.
pub(crate) async fn handle(svc: &ProjectService, tok: &TokenRecord, p: &str, body: &str) -> R<Option<Response<Body>>> {
    if !may_write(tok) {
        return Err(err("guard", format!("token {} may not change branches", tok.principal)));
    }
    let b = read_json(body)?;
    let who = caller(tok, &b);
    let mut envs = svc.envs.lock().await;
    Ok(Some(match p {
        "/v1/branches/delete" => {
            let which = match (b["merged"] == true, names(&b, "branches")?) {
                (true, _) => Which::MergedBut(names(&b, "keep")?),
                (false, some) if some.is_empty() => return Err(err("usage", "delete needs branches: [name], or merged: true")),
                (false, some) => Which::These(some),
            };
            let done = delete(&mut envs, &which, &who).await?;
            for d in &done.deleted {
                svc.say(&format!("{who} deleted branch {} (it was at {})", d.branch, d.ns));
            }
            json_res(200, &done.to_json())
        }
        "/v1/branches/restore" => {
            let name = b["branch"].as_str().ok_or_else(|| err("usage", "restore needs a branch"))?;
            let ptr = restore(&mut envs, name, b["to"].as_str().unwrap_or(name), &who).await?;
            json_res(200, &json!(ptr))
        }
        _ => return Ok(None),
    }))
}
