//! What the servers of an environment run, as each of them tells its Hub.

use crate::hubaccount::page;
use crate::hublink::list;
use crate::workspace::{DEV_ENV, Workspace};
use serde::Deserialize;
use shadow_core::short_hash;
use shadow_deploy::records::EnvRecord;
use shadow_store::http::encode_component;
use std::time::{Duration, Instant};

#[derive(Deserialize)]
struct Server {
    name: String,
    #[serde(default)]
    host: String,
    ns: Option<String>,
    seq: Option<i64>,
    at: Option<String>,
    /// Whether others can use the database that its rows are in. None: its `shadow` is from
    /// before servers told anything but their name.
    shared: Option<bool>,
    /// The newest record that it has read: what `stays` says is about that one.
    newest: Option<i64>,
    stays: Option<String>,
}

/// What a server that has taken a change over is said to do, for one of them and for more: it runs
/// another version, or has other options for the one that it runs.
pub type Says = (&'static str, &'static str);
pub const RUNS: Says = ("runs it", "run it");
pub const HAS: Says = ("has it", "have it");

/// How long a command waits for servers to take over what it changed.
const SWITCHING: Duration = Duration::from_secs(10);
/// Servers named one by one, before they are only counted.
const NAMED: usize = 5;

impl Server {
    /// Whether it serves this record, or one after it.
    fn is_on(&self, r: &EnvRecord) -> bool {
        self.seq.is_some_and(|seq| seq >= r.seq)
    }

    /// Why it goes on without this record. None: it doesn't, or not for long, or it hasn't read it yet.
    fn stays(&self, r: &EnvRecord) -> Option<String> {
        let why = match self.stays.as_deref().filter(|_| self.newest.is_some_and(|n| n >= r.seq))? {
            "update" => "its shadow is too old for it".into(),
            "tables" => "its tables couldn't be changed, its log says why".into(),
            _ => format!("it can't open the secrets of {}, its log says why", r.env),
        };
        Some(match &self.ns {
            None => format!("{} serves nothing yet: {why}", self.name),
            on if *on == r.ns => format!("{} goes on without the last change to {}: {why}", self.name, r.env),
            Some(on) => format!("{} stays on {}: {why}", self.name, short_hash(on)),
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

/// A line for each server of the environment with this record.
pub async fn of(ws: &Workspace, r: &EnvRecord) -> Vec<String> {
    let Some(all) = running(ws, &r.env).await else { return vec![] };
    if all.is_empty() {
        return none(ws, &r.env).into_iter().collect();
    }
    let line = |s: &Server| match s.stays(r) {
        _ if s.shared.is_none() => format!("{} runs, with a shadow too old to say which version", s.name),
        _ if s.is_on(r) => format!("{} runs it{}", s.name, s.at.as_ref().map(|at| format!(" at {at}")).unwrap_or_default()),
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

/// Once an environment has this record: waits until its servers do as well, and says which ones do
/// and which ones stay behind.
pub async fn after(ws: &Workspace, r: &EnvRecord, says: Says, json: bool) {
    // Who develops sees it in the browser, and without a version there is nothing to run.
    if !json && r.env != DEV_ENV && r.ns.is_some() {
        switched(ws, r, says).await.iter().for_each(|l| println!("  {l}"));
    }
}

async fn switched(ws: &Workspace, r: &EnvRecord, says: Says) -> Vec<String> {
    let t0 = Instant::now();
    loop {
        let Some(mut all) = running(ws, &r.env).await else { return vec![] };
        if all.is_empty() {
            return none(ws, &r.env).into_iter().collect();
        }
        all.retain(|s| s.shared.is_some());
        let (on, off): (Vec<_>, Vec<_>) = all.iter().partition(|s| s.is_on(r));
        let (stuck, late): (Vec<_>, Vec<_>) = off.into_iter().partition(|s| s.stays(r).is_some());
        if late.is_empty() || t0.elapsed() > SWITCHING {
            let mut lines: Vec<String> = said(&on, says.0, says.1).into_iter().collect();
            lines.extend(stuck.iter().filter_map(|s| s.stays(r)));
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
