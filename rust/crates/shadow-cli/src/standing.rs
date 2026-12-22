//! `shadow env ls` and `shadow branches`: what each environment serves and each branch has, and how
//! far that is from `main`, or from the branch that `--on` names.

use crate::format::table;
use crate::out;
use crate::workspace::{R, Workspace, err};
use serde_json::json;
use shadow_core::short_hash;
use shadow_deploy::lineage::{MAX_LINE, Place};

/// Every environment: the version it serves, the branch that has it, how far that is behind, and
/// what its newest change does.
pub(crate) async fn environments(ws: &mut Workspace, on: Option<&str>, json: bool) -> R<u8> {
    let branch = beside(ws, on).await?;
    let all = ws.envs.places(branch).await?;
    let trust = ws.envs.trust().await?;
    let strict = |env: &str| trust.as_ref().is_some_and(|t| t.rule(env).is_some());
    let row = |(env, x): &(String, Place)| match &x.ns {
        Some(ns) => vec![env.clone(), short_hash(ns), stands(x, branch), if strict(env) { "strict".into() } else { String::new() }, change(x)],
        None => vec![env.clone(), "nothing yet".into()],
    };
    let rows: Vec<Vec<String>> = all.iter().map(row).collect();
    let data = all
        .iter()
        .map(|(env, x)| json!({ "env": env, "ns": x.ns, "strict": strict(env), "branch": x.branch, "ahead": x.ahead, "behind": x.behind, "change": x.change }));
    out(json, &if rows.is_empty() { "(no environments)".into() } else { table(&rows) }, data.collect());
    Ok(0)
}

/// Where one environment stands, and what its newest change does.
pub(crate) async fn of(ws: &mut Workspace, env: &str, on: Option<&str>) -> R<Option<String>> {
    let branch = beside(ws, on).await?;
    let place = ws.envs.places(branch).await?.into_iter().find(|(e, _)| e == env).map(|(_, x)| x);
    Ok(place.map(|x| [stands(&x, branch), change(&x)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(": ")))
}

/// Every branch: what it has now, and how far that is from `branch`, which comes first.
pub(crate) async fn branches(ws: &mut Workspace, on: Option<&str>, json: bool) -> R<u8> {
    let branch = beside(ws, on).await?;
    let all = ws.envs.branch_places(branch).await?;
    let row = |(b, x): &(String, Place)| {
        let stands = match x.ahead {
            _ if b == branch => String::new(),
            Some(0) => format!("{branch} has all of it"),
            _ => x.stands().unwrap_or_default(),
        };
        vec![b.clone(), x.ns.as_deref().map(short_hash).unwrap_or_default(), stands, change(x)]
    };
    let rows: Vec<Vec<String>> = all.iter().map(row).collect();
    let data = all.iter().map(|(b, x)| json!({ "branch": b, "ns": x.ns, "ahead": x.ahead, "behind": x.behind, "change": x.change }));
    out(json, &table(&rows), data.collect());
    Ok(0)
}

/// The branch to compare with: `main`, or the one that `--on` names, which has to be there.
async fn beside<'a>(ws: &Workspace, on: Option<&'a str>) -> R<&'a str> {
    if let Some(branch) = on
        && ws.envs.cb.get_branch(branch).await?.is_none()
    {
        return Err(err("missing", format!("no branch named '{branch}'")));
    }
    Ok(on.unwrap_or("main"))
}

/// `main, 3 behind`, or the branch that it is on instead with what that has of its own.
fn stands(x: &Place, branch: &str) -> String {
    match (&x.branch, x.stands()) {
        (Some(on), Some(how)) => format!("{on}, {how}"),
        // It parted from the branch before all that was read.
        (Some(on), None) => on.clone(),
        (None, _) => format!("not in the last {MAX_LINE} changes of {branch}"),
    }
}

/// What the newest change does, to recognize it by.
fn change(x: &Place) -> String {
    const WIDE: usize = 60;
    let said = x.change.as_deref().unwrap_or_default();
    match said.char_indices().nth(WIDE) {
        Some((at, _)) => format!("{}…", said[..at].trim_end()),
        None => said.into(),
    }
}
