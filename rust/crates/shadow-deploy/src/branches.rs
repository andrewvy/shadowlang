//! Deleting branches, and bringing them back. All that goes is a name: the code, its history and
//! its docs stay in the store ([`shadow_codebase::Gone`]), so nobody is asked to confirm it.
//! Whoever deletes a branch is told what `main` doesn't have of it.

use crate::compare::History;
use crate::env::Environments;
use crate::lineage::{Branch, Left, Line, Said, branch_stands, left, stands};
use crate::requests::{self, Offered, Request, title_of};
use crate::trust::{Trust, branch_name_ok};
use crate::{Error, Result, err};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use shadow_codebase::{BranchPtr, Codebase};
use shadow_core::error::{DiagParts, Help, ShadowError};
use shadow_core::key::{is_own, is_plain};
use shadow_lang::diagnostics::close_matches;
use std::sync::Arc;

/// The branches that someone wants to be rid of.
#[derive(Debug, Clone, PartialEq)]
pub enum Which {
    These(Vec<String>),
    /// Every one that is merged into `main`. These are only told about.
    MergedBut(Vec<String>),
}

/// A branch that was deleted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Deleted {
    pub branch: String,
    /// The version that it had.
    pub ns: String,
    /// The changes that it had and `main` doesn't, newest first.
    pub lost: Vec<Said>,
    /// If `main` has all of its code: the docs that it doesn't have.
    #[serde(default)]
    pub docs: Vec<String>,
    /// The environments that serve what only this branch had. They go on with it.
    #[serde(default)]
    pub served: Vec<String>,
}

/// What became of the branches that someone wanted to be rid of.
#[derive(Debug, Default)]
pub struct Done {
    pub deleted: Vec<Deleted>,
    /// Those that are still there, and why.
    pub kept: Vec<(String, Error)>,
}

impl Done {
    pub fn to_json(&self) -> Value {
        let kept: Vec<Value> = self.kept.iter().map(|(b, why)| json!({ "branch": b, "error": why.to_json() })).collect();
        json!({ "deleted": self.deleted, "kept": kept })
    }

    fn from_json(v: &Value) -> Result<Done> {
        let deleted = Vec::deserialize(&v["deleted"]).map_err(|e| err("store", format!("the Hub's answer is unreadable: {e}")))?;
        let kept = v["kept"].as_array().into_iter().flatten();
        Ok(Done { deleted, kept: kept.map(|k| (k["branch"].as_str().unwrap_or_default().into(), Box::new(ShadowError::from_json(&k["error"])))).collect() })
    }
}

fn err_help(code: &str, text: impl Into<String>, help: &[&str]) -> Error {
    let parts = DiagParts::default().help(help.iter().map(|h| Help::msg(*h)).collect());
    Box::new(ShadowError::new(code, text, None, Default::default(), parts))
}

/// Refuse a name that a new branch can't have.
pub fn check_name(name: &str) -> Result<()> {
    let ok = |name: &str| branch_name_ok(name) && is_plain(name) && !name.starts_with('-') && !name.split('/').any(is_own);
    if ok(name) {
        return Ok(());
    }
    let plain: String = name.trim().chars().map(|c| if c.is_ascii_alphanumeric() || "-_./".contains(c) { c } else { '-' }).collect();
    let such = Some(plain.trim_matches(['-', '/'])).filter(|name| ok(name)).unwrap_or("feat/new-cart");
    let parts = DiagParts::default().id("S0802").help(vec![Help::msg(format!("it takes letters, digits, `-`, `_`, `.` and `/`: `{such}`"))]);
    Err(Box::new(ShadowError::new("usage", format!("a branch can't be called `{name}`"), None, Default::default(), parts)))
}

/// A Hub that doesn't know the call.
fn too_old(e: Error) -> Error {
    if e.code == "missing" && e.text.starts_with("no such endpoint") {
        return err_help("hub", "this Hub is too old to delete branches or bring them back", &["whoever runs it has to update it"]);
    }
    e
}

/// Delete branches, wherever the store is. An agent at work for a person says who it is (`who`).
pub async fn delete(envs: &mut Environments, which: &Which, who: &str) -> Result<Done> {
    if let Some(hub) = envs.remote() {
        let body = match which {
            Which::These(some) => json!({ "branches": some, "as": who }),
            Which::MergedBut(keep) => json!({ "merged": true, "keep": keep, "as": who }),
        };
        return Done::from_json(&hub.call("/v1/branches/delete", body).await.map_err(too_old)?);
    }
    let trust = envs.trust().await?;
    let open = requests::list(envs.cb.store.as_ref(), Some("open")).await?;
    let main = envs.cb.get_branch("main").await?.and_then(|(ptr, _)| ptr.head);
    let mut on = On { which, trust, open, past: History::default(), line: Line::new("main", main) };
    let all = envs.cb.branches().await?;
    let names: Vec<String> = match which {
        Which::These(some) => some.clone(),
        Which::MergedBut(_) => all.iter().filter(|b| *b != "main").cloned().collect(),
    };
    let mut done = Done::default();
    for name in names {
        // A folder can find `main` under other names too.
        if !all.contains(&name) {
            done.kept.push((name.clone(), not_there(&envs.cb, &name).await));
            continue;
        }
        match on.delete(envs, &name, who).await {
            Ok(one) => done.deleted.extend(one),
            Err(why) => done.kept.push((name, why)),
        }
    }
    Ok(done)
}

/// Bring back the branch of this name that was deleted last, as `to`.
pub async fn restore(envs: &mut Environments, name: &str, to: &str, who: &str) -> Result<BranchPtr> {
    if let Some(hub) = envs.remote() {
        let v = hub.call("/v1/branches/restore", json!({ "branch": name, "to": to, "as": who })).await.map_err(too_old)?;
        return serde_json::from_value(v).map_err(|e| err("store", format!("the Hub's answer is unreadable: {e}")));
    }
    check_name(to)?;
    if envs.cb.gone(name).await?.is_none() {
        return Err(match envs.cb.get_branch(name).await? {
            Some(_) => err_help("missing", format!("`{name}` isn't deleted"), &[&format!("`shadow switch {name}` goes to it")]),
            None => err_help("missing", format!("no branch `{name}` was deleted"), &["`shadow branch restore` lists those that were"]),
        });
    }
    if envs.trust().await?.is_some_and(|t| t.branch_rule(to).is_some()) {
        let help = format!("`shadow branch restore {name} <another name>` brings it back beside it");
        return Err(err_help("guard", format!("the project's trust log has a rule for {to}, which this would go around"), &[&help]));
    }
    envs.cb.restore_branch(name, to).await.map_err(|e| match e.code.as_str() {
        "exists" => {
            let help = format!("`shadow branch restore {name} {to}-2` brings the older one back beside it");
            err_help("exists", format!("there is a branch `{to}` again"), &[&help])
        }
        _ => e,
    })
}

/// What decides whether a branch can go, and what that means.
struct On<'a> {
    which: &'a Which,
    trust: Option<Arc<Trust>>,
    open: Vec<Request>,
    past: History,
    line: Line,
}

impl On<'_> {
    /// None: it isn't merged, and only those that are should go.
    async fn delete(&mut self, envs: &mut Environments, name: &str, who: &str) -> Result<Option<Deleted>> {
        for _ in 0..8 {
            let Some((ptr, etag)) = envs.cb.get_branch(name).await? else { return Err(not_there(&envs.cb, name).await) };
            let b: Branch = (name.into(), ptr);
            if let Which::These(_) = self.which {
                self.may_go(name)?;
            }
            let stand = branch_stands(&envs.cb, &mut self.past, &mut self.line, &b).await;
            let left = left(&mut envs.cb, "main", &b, &stand).await?;
            if let Which::MergedBut(keep) = self.which {
                if !left.is_merged() {
                    return Ok(None);
                }
                if keep.iter().any(|b| b == name) {
                    return Err(err("usage", format!("{name} was to stay")));
                }
                self.may_go(name)?;
            }
            let Left { changes: lost, docs, .. } = left;
            let served = if lost.is_empty() { vec![] } else { self.served(envs, name).await? };
            if envs.cb.delete_branch(name, (&b.1, &etag), who).await? {
                return Ok(Some(Deleted { branch: b.0, ns: b.1.ns, lost, docs, served }));
            }
        }
        Err(err("contention", format!("somebody keeps changing {name}; try again")))
    }

    /// Whether it may be deleted.
    fn may_go(&self, name: &str) -> Result<()> {
        if name == "main" {
            return Err(err("usage", "`main` can't be deleted: every project has it"));
        }
        if self.trust.as_ref().is_some_and(|t| t.branch_rule(name).is_some()) {
            let help = format!("`shadow trust branch {name} --off` takes the rule away first");
            return Err(err_help("usage", format!("the project's trust log has a rule for {name}"), &[&help]));
        }
        let about = |r: &&Request| r.source == name || r.target == name;
        let Some(r) = self.open.iter().find(about) else { return Ok(()) };
        let (n, title) = (r.n, title_of(&r.title));
        Err(if r.source == name {
            let help = [format!("`shadow request merge {n}` brings it to {}", r.target), format!("`shadow request close {n}` takes the offer back")];
            err_help("usage", format!("request #{n} still offers {name}: {title}"), &[&help[0], &help[1]])
        } else {
            err_help("usage", format!("request #{n} is for {name}: {title}"), &[&format!("`shadow request close {n}` closes it")])
        })
    }

    /// The environments that serve what no branch has but this one.
    async fn served(&mut self, envs: &mut Environments, name: &str) -> Result<Vec<String>> {
        let mut all = vec![];
        for env in envs.list().await? {
            all.extend(envs.get(&env).await?.and_then(|(rec, _)| rec.ns.clone()).map(|ns| (env, ns)));
        }
        let versions: Vec<String> = all.iter().map(|(_, ns)| ns.clone()).collect();
        let on = stands(&envs.cb, &mut self.past, &mut self.line, &versions).await?;
        Ok(all.into_iter().filter(|(_, ns)| on[ns].branch.as_deref() == Some(name) && !on[ns].gone).map(|(env, _)| env).collect())
    }
}

/// Whether a branch is one that can be deleted, once no open request is about it.
fn can_go(trust: Option<&Trust>, name: &str) -> bool {
    name != "main" && trust.is_none_or(|t| t.branch_rule(name).is_none())
}

/// What a branch has and `into` lacks. None: one of the two isn't there.
async fn left_of(cb: &mut Codebase, name: &str, into: &str) -> Result<Option<Left>> {
    let (Some((ptr, _)), Some((on, _))) = (cb.get_branch(name).await?, cb.get_branch(into).await?) else { return Ok(None) };
    let b: Branch = (name.into(), ptr);
    let stand = branch_stands(cb, &mut History::default(), &mut Line::new(into, on.head), &b).await;
    left(cb, into, &b, &stand).await.map(Some)
}

/// Whether a branch has done what it was for and can go: `into` has everything of it.
pub async fn is_done(cb: &mut Codebase, trust: Option<&Trust>, name: &str, into: &str) -> Result<bool> {
    Ok(can_go(trust, name) && left_of(cb, name, into).await?.is_some_and(|left| left.is_merged()))
}

/// What became of the branch that a request offered, for whoever tidies up behind it. None while the
/// request is open, for a branch that can't be deleted, and where nobody knows of it any more.
/// `brings`: how many changes the request would still bring, none once it is merged.
pub async fn offered(cb: &mut Codebase, trust: Option<&Trust>, r: &Request, brings: usize) -> Result<Option<Offered>> {
    if r.state == "open" || !can_go(trust, &r.source) {
        return Ok(None);
    }
    let Some((ptr, _)) = cb.get_branch(&r.source).await? else {
        let gone = cb.gone(&r.source).await?.map(|g| requests::Done { by: g.by, at: g.at, rejected: false });
        return Ok(gone.map(|by| Offered { deleted: Some(by), ..Offered::default() }));
    };
    let last = r.revisions.last().and_then(|l| l.patch.as_ref());
    if last.is_none() || last != ptr.head.as_ref() {
        let left = left_of(cb, &r.source, &r.target).await?;
        return Ok(left.map(|left| Offered { deleted: None, ahead: left.changes.len(), merged: left.is_merged() }));
    }
    // It has no change but those that it offered.
    if cb.get_branch(&r.target).await?.is_none() {
        return Ok(None);
    }
    let merged = brings == 0 && cb.docs_alone(&r.source, &r.target).await?.is_empty();
    Ok(Some(Offered { deleted: None, ahead: brings, merged }))
}

async fn not_there(cb: &Codebase, name: &str) -> Error {
    if matches!(cb.gone(name).await, Ok(Some(_))) {
        return err_help("missing", format!("`{name}` is deleted already"), &[&format!("`shadow branch restore {name}` brings it back")]);
    }
    let known = cb.branches().await.unwrap_or_default();
    let help = match close_matches(name, &known).first() {
        Some(like) => format!("a branch with a similar name is there: `{like}`"),
        None => "`shadow branches` lists them".into(),
    };
    err_help("missing", format!("there is no branch `{name}`"), &[&help])
}
