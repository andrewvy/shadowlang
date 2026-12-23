//! `shadow schedules`, `shadow jobs` and `shadow workflows`: what runs outside requests, read
//! where the environment's server keeps it (this folder, or what --data or SHADOW_DATA names).

use crate::workspace::{DEV_ENV, Error, R, Workspace, err, open_data_store};
use serde_json::{Value, json};
use shadow_core::short_hash;
use shadow_deploy::records::EnvRecord;
use shadow_deploy::util::iso;
use shadow_runtime::background::{self as bg, RunState};
use shadow_runtime::durable::signal_parts;
use shadow_runtime::schedule;
use shadow_store::ObjectStore;
use std::collections::HashMap;
use std::sync::Arc;

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

fn store_err(e: impl std::fmt::Display) -> Error {
    err("store", e.to_string())
}

/// Where the environment's data lives: the app's own store if one is named, else this folder.
fn data_store(ws: &Workspace, data: Option<&str>) -> R<Arc<dyn ObjectStore>> {
    let d = data.map(str::to_string).or_else(|| std::env::var("SHADOW_DATA").ok()).filter(|d| !d.is_empty());
    match d {
        Some(d) => open_data_store(&d),
        None => Ok(ws.store.clone()),
    }
}

async fn record(ws: &mut Workspace, env: &str) -> R<EnvRecord> {
    Ok(ws.envs.get(env).await?.ok_or_else(|| err("missing", format!("no environment {env}")))?.0)
}

fn state_line(s: &RunState) -> String {
    let mut t = s.state.clone();
    if s.attempt > 1 {
        t.push_str(&format!(" (try {})", s.attempt));
    }
    if let Some(at) = s.retry_at.filter(|_| s.state == "retry") {
        t.push_str(&format!(", next try {}", iso(at)));
    }
    if let Some(e) = &s.error {
        t.push_str(&format!(": {e}"));
    }
    t
}

pub async fn schedules_command(ws: &mut Workspace, pos: &[String], data: Option<&str>) -> R<(String, Value)> {
    let env = pos.get(1).cloned().unwrap_or_else(|| DEV_ENV.to_string());
    let rec = record(ws, &env).await?;
    let store = data_store(ws, data)?;
    let now = now_ms();
    let mut lines = vec![];
    let mut out = vec![];
    for (k, def) in rec.config.routes.iter().filter(|(k, _)| schedule::is_schedule_key(k)) {
        let Some((name, when)) = schedule::split_key(k) else { continue };
        let Ok(s) = schedule::parse(when) else { continue };
        let live = rec.entries.contains_key(k);
        let next: Vec<String> = s.upcoming(now, 3).into_iter().map(|t| s.local(t)).collect();
        let recent = bg::recent_ticks(store.as_ref(), &env, name, 5).await.map_err(store_err)?;
        lines.push(format!("{name}  {when} -> {def}{}", if live { "" } else { "  (staged: runs after the next promote)" }));
        lines.push(format!("  next: {}", next.join(", ")));
        for (planned, st) in &recent {
            lines.push(format!("  {}  {}", s.local(*planned), state_line(st)));
        }
        if recent.is_empty() {
            lines.push("  no runs yet".into());
        }
        out.push(json!({
            "name": name, "when": when, "function": def, "live": live, "next": next,
            "recent": recent.iter().map(|(p, st)| json!({ "planned": p, "state": st })).collect::<Vec<_>>(),
        }));
    }
    for k in rec.entries.keys().filter(|k| schedule::is_schedule_key(k) && !rec.config.routes.contains_key(*k)) {
        lines.push(format!("{}  (staged removal: stops at the next promote)", k.strip_prefix(schedule::PREFIX).unwrap_or(k)));
    }
    if lines.is_empty() {
        lines.push(format!("{env} has no schedules. Add one with:\n  shadow env set {env} --schedule \"nightly=daily at 03:00 UTC=reports.nightly\""));
    }
    Ok((lines.join("\n"), json!({ "env": env, "schedules": out })))
}

/// Hash -> name, in what the environment serves and the versions before it.
async fn job_names(ws: &mut Workspace, rec: &EnvRecord) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for h in rec.history.iter().chain(rec.ns.iter()) {
        if let Ok(m) = ws.envs.cb.get_ns(h).await {
            for (n, d) in m {
                out.insert(d, n);
            }
        }
    }
    out
}

/// The job with a number. There is none if it was never queued, or ended a while ago.
async fn job(store: &dyn ObjectStore, env: &str, seq: i64) -> R<bg::JobEntry> {
    let entry = bg::get_entry(store, env, seq).await.map_err(store_err)?.filter(|e| e.hole != Some(true));
    entry.ok_or_else(|| err("missing", format!("no job {seq} in {env}")))
}

pub async fn jobs_command(ws: &mut Workspace, pos: &[String], data: Option<&str>) -> R<(String, Value)> {
    let sub = pos.get(1).map(String::as_str).unwrap_or("");
    match sub {
        "retry" | "drop" => {
            let env = pos
                .get(2)
                .cloned()
                .ok_or_else(|| err("usage", format!("shadow jobs {sub} <env> <job number{}>", if sub == "drop" { "|function name" } else { "" })))?;
            let what = pos.get(3).cloned().ok_or_else(|| err("usage", format!("shadow jobs {sub} {env} <job number>")))?;
            let rec = record(ws, &env).await?;
            let store = data_store(ws, data)?;
            let now = now_ms();
            if sub == "retry" {
                let seq: i64 = what.parse().map_err(|_| err("usage", "shadow jobs retry <env> <job number>"))?;
                let entry = job(store.as_ref(), &env, seq).await?;
                // The failed job stays recorded; a fresh copy goes on the queue.
                let copy = bg::JobEntry { at: now, enqueued: now, key: None, ..entry };
                let new = bg::enqueue(store.as_ref(), &env, &copy).await.map_err(store_err)?.unwrap_or(0);
                bg::set_job_state(store.as_ref(), &env, seq, |s| {
                    let s = s.unwrap_or_else(|| RunState::running("cli", 0, now));
                    (!matches!(s.state.as_str(), "running" | "done")).then(|| RunState {
                        state: "dropped".into(),
                        finished: Some(now),
                        error: Some(format!("retried as job {new}")),
                        ..s
                    })
                })
                .await
                .map_err(store_err)?;
                return Ok((format!("queued job {seq} again as job {new}"), json!({ "job": new })));
            }
            let names = job_names(ws, &rec).await;
            let (pending, failed) = bg::scan(store.as_ref(), &env).await.map_err(store_err)?;
            let targets: Vec<i64> = match what.parse::<i64>() {
                Ok(seq) => {
                    job(store.as_ref(), &env, seq).await?;
                    vec![seq]
                }
                Err(_) => pending.iter().chain(failed.iter()).filter(|p| names.get(&p.entry.f) == Some(&what)).map(|p| p.seq).collect(),
            };
            let mut dropped = vec![];
            for seq in targets {
                let ok = bg::set_job_state(store.as_ref(), &env, seq, |s| {
                    let s = s.unwrap_or_else(|| RunState::running("cli", 0, now));
                    (s.state != "done" && s.state != "dropped").then(|| RunState { state: "dropped".into(), finished: Some(now), lease: 0, ..s })
                })
                .await
                .map_err(store_err)?;
                if ok {
                    dropped.push(seq);
                }
            }
            let shown: Vec<String> = dropped.iter().map(|s| s.to_string()).collect();
            Ok((
                if dropped.is_empty() {
                    format!("no unfinished job in {env} matches {what}")
                } else {
                    format!("dropped job{} {}", if dropped.len() == 1 { "" } else { "s" }, shown.join(", "))
                },
                json!({ "dropped": dropped }),
            ))
        }
        _ => {
            let env = if sub.is_empty() { DEV_ENV.to_string() } else { sub.to_string() };
            let rec = record(ws, &env).await?;
            let store = data_store(ws, data)?;
            let names = job_names(ws, &rec).await;
            let (pending, failed) = bg::scan(store.as_ref(), &env).await.map_err(store_err)?;
            let name = |f: &str| names.get(f).cloned().unwrap_or_else(|| short_hash(f));
            let row = |p: &bg::Pending| {
                let st = p
                    .state
                    .as_ref()
                    .map(state_line)
                    .unwrap_or_else(|| if p.entry.at > now_ms() { format!("queued for {}", iso(p.entry.at)) } else { "queued".into() });
                format!("  {:>6}  {}  {st}", p.seq, name(&p.entry.f))
            };
            let mut lines = vec![format!("{env}: {} waiting or running, {} failed", pending.len(), failed.len())];
            lines.extend(pending.iter().map(row));
            if !failed.is_empty() {
                lines.push("failed (shadow jobs retry|drop <env> <number>):".into());
                lines.extend(failed.iter().map(row));
            }
            let j = |ps: &[bg::Pending]| {
                ps.iter()
                    .map(|p| json!({ "job": p.seq, "function": name(&p.entry.f), "hash": p.entry.f, "at": p.entry.at, "state": p.state }))
                    .collect::<Vec<_>>()
            };
            Ok((lines.join("\n"), json!({ "env": env, "pending": j(&pending), "failed": j(&failed) })))
        }
    }
}

/// How a run is doing. What it waits for is called what the environment's code calls it now, if it
/// still has it.
fn flow_line(s: &RunState, names: &HashMap<String, String>) -> String {
    let mut t = state_line(s);
    if s.state == "sleeping" {
        let mut why = vec![];
        if !s.waits.is_empty() {
            let called = |id: &str| {
                let (name, h) = signal_parts(id);
                names.get(h).map_or(name, |n| n).to_string()
            };
            why.push(format!("waiting for {}", s.waits.iter().map(|(id, _)| called(id)).collect::<Vec<_>>().join(", ")));
        }
        if let Some(w) = s.wake {
            why.push(format!("until {}", iso(w)));
        }
        if !why.is_empty() {
            t.push_str(&format!(", {}", why.join(" ")));
        }
    }
    t
}

pub async fn workflows_command(ws: &mut Workspace, pos: &[String], data: Option<&str>) -> R<(String, Value)> {
    let sub = pos.get(1).map(String::as_str).unwrap_or("");
    if sub == "cancel" {
        let env = pos.get(2).cloned().ok_or_else(|| err("usage", "shadow workflows cancel <env> <run>"))?;
        let run = pos.get(3).cloned().ok_or_else(|| err("usage", format!("shadow workflows cancel {env} <run>")))?;
        if !bg::run_id_ok(&run) {
            return Err(err("usage", format!("{run} is not a run id (they look like wf_1766246400000_abc123)")));
        }
        record(ws, &env).await?;
        let store = data_store(ws, data)?;
        let now = now_ms();
        let key = bg::flow_state_key(&env, &run);
        let mut done = false;
        for _ in 0..20 {
            let Some((s, etag)) = bg::get_state(store.as_ref(), &key).await.map_err(store_err)? else {
                return Err(err("missing", format!("no workflow run {run} in {env}")));
            };
            if s.finished_state() {
                return Ok((format!("{run} has already ended ({})", s.state), json!({ "run": run, "state": s.state })));
            }
            // A run that is running now finishes its current claim; its result is not recorded.
            let next = RunState { state: "cancelled".into(), finished: Some(now), lease: 0, ..s };
            if store.put_if_match(&key, &next.to_body(), Some(&etag)).await.map_err(store_err)?.is_some() {
                done = true;
                break;
            }
        }
        if !done {
            return Err(err("conflict", format!("{run} kept changing; try again")));
        }
        // If this fails, the servers find that it has ended.
        let _ = bg::end_flow(store.as_ref(), &env, &run).await;
        return Ok((format!("cancelled {run}"), json!({ "run": run, "state": "cancelled" })));
    }
    let env = if sub.is_empty() { DEV_ENV.to_string() } else { sub.to_string() };
    let rec = record(ws, &env).await?;
    let store = data_store(ws, data)?;
    let names = job_names(ws, &rec).await;
    let ids = bg::active_flows(store.as_ref(), &env).await.map_err(store_err)?;
    let mut lines = vec![format!("{env}: {} workflow run{} not ended", ids.len(), if ids.len() == 1 { "" } else { "s" })];
    let mut out = vec![];
    for id in ids {
        let start = bg::flow_start(store.as_ref(), &env, &id).await.map_err(store_err)?;
        let state = bg::get_state(store.as_ref(), &bg::flow_state_key(&env, &id)).await.map_err(store_err)?.map(|(s, _)| s);
        let f = start.as_ref().map(|s| s.f.clone()).unwrap_or_default();
        let name = names.get(&f).cloned().unwrap_or_else(|| short_hash(&f));
        lines.push(format!("  {id}  {name}  {}", state.as_ref().map(|s| flow_line(s, &names)).unwrap_or_else(|| "starting".into())));
        out.push(json!({ "run": id, "function": name, "hash": f, "started": start.map(|s| s.started), "state": state }));
    }
    Ok((lines.join("\n"), json!({ "env": env, "runs": out })))
}
