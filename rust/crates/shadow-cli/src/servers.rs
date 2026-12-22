//! What the servers of an environment run, as each of them tells its Hub.

use crate::hubaccount::page;
use crate::hublink::list;
use crate::workspace::{DEV_ENV, Workspace};
use serde::Deserialize;
use shadow_core::short_hash;
use shadow_store::http::encode_component;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Server {
    name: String,
    #[serde(default)]
    host: String,
    ns: Option<String>,
    at: Option<String>,
    /// Whether others can use the database that its rows are in. None: its `shadow` is from
    /// before servers told anything but their name.
    shared: Option<bool>,
    stays: Option<String>,
}

/// How long a promote or a rollback waits for servers to be on the version it brought.
const SWITCHING: Duration = Duration::from_secs(10);
/// Servers named one by one, before they are only counted.
const NAMED: usize = 5;

impl Server {
    fn runs(&self, ns: &str) -> bool {
        self.ns.as_deref() == Some(ns)
    }

    /// Why it goes on with the version that it has. None: it doesn't, or not for long.
    fn stays(&self, env: &str) -> Option<String> {
        let why = match self.stays.as_deref()? {
            "update" => "its shadow is too old for this version".into(),
            "tables" => "its tables couldn't be changed, its log says why".into(),
            _ => format!("it can't open the secrets of {env}, its log says why"),
        };
        Some(match &self.ns {
            Some(ns) => format!("{} stays on {}: {why}", self.name, short_hash(ns)),
            None => format!("{} serves nothing yet: {why}", self.name),
        })
    }
}

/// The servers that run `env` now. None: this workspace has no Hub that would know.
async fn running(ws: &Workspace, env: &str) -> Option<Vec<Server>> {
    let got = ws.hub.as_ref()?.get_json(&format!("/v1/deploy/servers?env={}", encode_component(env))).await.ok()?;
    let mut all: Vec<Server> = serde_json::from_value(got["servers"].clone()).ok()?;
    // Machines that share a token are told apart by their own names.
    let names: Vec<String> = all.iter().map(|s| s.name.clone()).collect();
    for s in &mut all {
        if names.iter().filter(|n| **n == s.name).count() > 1 && !s.host.is_empty() {
            s.name = format!("{} on {}", s.name, s.host);
        }
    }
    Some(all)
}

/// A line for each server of `env`, which should be on `ns`.
pub async fn of(ws: &Workspace, env: &str, ns: &str) -> Vec<String> {
    let Some(all) = running(ws, env).await else { return vec![] };
    if all.is_empty() {
        return none(ws, env).into_iter().collect();
    }
    let line = |s: &Server| match s.stays(env) {
        _ if s.shared.is_none() => format!("{} runs, with a shadow too old to say which version", s.name),
        _ if s.runs(ns) => format!("{} runs it{}", s.name, s.at.as_ref().map(|at| format!(" at {at}")).unwrap_or_default()),
        Some(why) => why,
        None => format!("{} is getting it ready", s.name),
    };
    all.iter().map(line).collect()
}

/// What to do about an environment that nobody runs. One to develop in runs when someone needs it.
fn none(ws: &Workspace, env: &str) -> Option<String> {
    let page = page(&ws.hub.as_ref()?.url, &format!("/environments?env={}", encode_component(env)))?;
    (env != DEV_ENV).then(|| format!("no server runs it yet, add one: {page}"))
}

/// Once `env` changed to `ns`: waits until its servers are on it, and says which ones are and which
/// ones stay behind.
pub async fn after(ws: &Workspace, env: &str, ns: Option<&str>, json: bool) {
    // Who develops sees it in the browser.
    if let Some(ns) = ns.filter(|_| !json && env != DEV_ENV) {
        switched(ws, env, ns).await.iter().for_each(|l| println!("  {l}"));
    }
}

async fn switched(ws: &Workspace, env: &str, ns: &str) -> Vec<String> {
    let t0 = Instant::now();
    loop {
        let Some(mut all) = running(ws, env).await else { return vec![] };
        if all.is_empty() {
            return none(ws, env).into_iter().collect();
        }
        all.retain(|s| s.shared.is_some());
        let (on, off): (Vec<_>, Vec<_>) = all.iter().partition(|s| s.runs(ns));
        let (stuck, late): (Vec<_>, Vec<_>) = off.into_iter().partition(|s| s.stays.is_some());
        if late.is_empty() || t0.elapsed() > SWITCHING {
            let mut lines: Vec<String> = said(&on, "runs it", "run it").into_iter().collect();
            lines.extend(stuck.iter().filter_map(|s| s.stays(env)));
            lines.extend(said(&late, "is still getting it ready", "are still getting it ready"));
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// "web1 runs it", "web1 and web2 run it", "12 servers run it".
fn said(of: &[&Server], one: &str, more: &str) -> Option<String> {
    match of {
        [] => None,
        [s] => Some(format!("{} {one}", s.name)),
        _ if of.len() > NAMED => Some(format!("{} servers {more}", of.len())),
        _ => Some(format!("{} {more}", list(&of.iter().map(|s| s.name.clone()).collect::<Vec<_>>()))),
    }
}
