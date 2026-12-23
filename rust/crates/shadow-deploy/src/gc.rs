//! Garbage collection of an environment's app data, and `shadow migrate`.
//!
//! Code, history, environment records, approvals and the trust log are never
//! collected here; the hub refuses to delete them at all. Only these:
//!
//! What is left of jobs, schedules' runs and workflows that ended a while ago
//! (shadow_runtime::ended). An app's servers do this and the next by themselves, once a day.
//!
//! Event topics. Entries older than the retention are removed. The collector
//! first raises the topic's floor (compare-and-swap, only upward), then deletes
//! entries below it, so a reader that finds an entry missing knows from the floor
//! that it was collected and moves on. Head and floor stay, so sequence numbers
//! never restart and Last-Event-ID keeps meaning the same thing. A topic's newest
//! event stays as well, however old it is: a page that comes back after a long time
//! hears that one at least, and loads its part again.
//!
//! Files. A file (Files.save) is kept while its sha256 appears anywhere in the
//! environment's data (table rows, event entries, anything else under
//! data/<env>/) or in the code it serves or could roll back to. An unreferenced
//! file is removed only once its last save is older than the grace period; a
//! file saved before saves were recorded is first marked and waits a full
//! grace period. Removing a file and a request saving it again can race, since
//! an object store cannot delete conditionally, so the collector deletes, then
//! re-reads the file's save record: if it moved, a save raced, and the collector
//! puts the bytes back. Saves write that record before the bytes, so in every
//! order either the saver or the collector restores them.
//!
//! A large file (Files.receive) is a list that names its parts, collected the same way, and its
//! parts go with it. Parts that no list names are of an upload that is still arriving or never
//! finished: they go once the upload began longer ago than the grace period.

use crate::env::Environments;
use crate::{Result, err, store_err};
use futures::TryStreamExt;
use futures::future::try_join_all;
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_core::{StoredObject, nested};
use shadow_runtime::background::READS;
use shadow_runtime::ended::{self, Cleared};
use shadow_runtime::tablecheck::read_sql_state;
use shadow_store::{ObjectStore, PARALLEL_READS, list_parts};
use std::collections::{BTreeMap, BTreeSet};
use std::pin::pin;

const DAY: f64 = 24.0 * 3_600_000.0;

#[derive(Clone, Debug, Default)]
pub struct GcOptions {
    /// Remove event entries older than this. Default 7 days.
    pub events_older_than_ms: Option<f64>,
    /// Remove unreferenced files whose last save is older than this. Default 1 day.
    pub files_grace_ms: Option<f64>,
    /// Report what would go, change nothing.
    pub dry_run: bool,
    /// The rows of the environment's SQL database as text, when its tables live in one
    /// (shadow-db SqlTables::texts). Without it, files of such an environment are all kept:
    /// a file only its rows mention would look unused from the store.
    pub sql_rows: Option<Vec<String>>,
    /// Leave what promotes made (`cache/outputs/`) alone: it is with the code, in a Hub, which
    /// collects it itself.
    pub data_only: bool,
    pub now: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TopicReport {
    /// The topic's directory name (escaped topic).
    pub topic: String,
    pub head: i64,
    pub floor: i64,
    pub removed: usize,
}

fn is_zero(n: &usize) -> bool {
    *n == 0
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesReport {
    pub total: usize,
    pub referenced: usize,
    pub removed: Vec<String>,
    pub waiting: usize,
    pub restored: usize,
    /// Uploads that never finished (Files.receive), whose parts were removed.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub unfinished: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_for_sql: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub env: String,
    pub dry_run: bool,
    /// Jobs, schedules' runs and workflows that ended a while ago.
    #[serde(default)]
    pub ended: Cleared,
    pub topics: Vec<TopicReport>,
    pub files: FilesReport,
    /// Files promote made for static recipes (`cache/outputs/`), shared by every environment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outputs: Option<OutputsReport>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct OutputsReport {
    pub total: usize,
    pub live: usize,
    pub removed: Vec<String>,
    pub waiting: usize,
}

/// How long a promoted version keeps its static outputs for rollback, and how long a file
/// promote made waits for the record that names it.
const OUTPUTS_WINDOW: f64 = 30.0 * DAY;
const OUTPUTS_GRACE: f64 = DAY;

/// Remove files promote made for static recipes that no live version names. A version is live
/// while an environment serves it or it was promoted within the last 30 days (so it can be
/// rolled back to); an older version that comes back makes its outputs again from the recipes.
/// Outputs are a cache: history keeps the recipes and the source assets, never these.
pub async fn collect_outputs(store: &dyn shadow_store::ObjectStore, opts: &GcOptions) -> Result<OutputsReport> {
    let prefix = "cache/outputs/";
    let shas: Vec<String> = store.list(prefix).await.map_err(store_err)?.into_iter().map(|k| k[prefix.len()..].to_string()).filter(|s| is_sha256(s)).collect();
    let mut report = OutputsReport { total: shas.len(), ..Default::default() };
    if shas.is_empty() {
        return Ok(report);
    }
    let now = opts.now.unwrap_or_else(now_ms) as f64;
    let mut live = BTreeSet::new();
    let mut evidence: Vec<String> = vec![];
    for k in store.list("refs/env/").await.map_err(store_err)? {
        if let Some(o) = store.get(&k).await.map_err(store_err)?
            && let Ok(rec) = serde_json::from_str::<serde_json::Value>(&o.body)
            && let Some(e) = rec["evidence"].as_str()
        {
            evidence.push(format!("evidence/{e}"));
        }
    }
    let served: BTreeSet<String> = evidence.iter().cloned().collect();
    evidence.extend(store.list("evidence/").await.map_err(store_err)?.into_iter().filter(|k| !served.contains(k)));
    for k in evidence {
        let Some(o) = store.get(&k).await.map_err(store_err)? else { continue };
        let Ok(e) = nested::from_str::<serde_json::Value>(&o.body) else { continue };
        let Some(outs) = e["outputs"].as_array() else { continue };
        let when = e["time"].as_str().and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok()).map(|t| t.timestamp_millis() as f64).unwrap_or(0.0);
        if !served.contains(&k) && now - when > OUTPUTS_WINDOW {
            continue;
        }
        for x in outs {
            if let Some(sha) = x["value"]["meta"]["sha256"].as_str() {
                live.insert(sha.to_string());
            }
        }
    }
    for sha in shas {
        if live.contains(&sha) {
            report.live += 1;
            continue;
        }
        let key = format!("{prefix}{sha}");
        let made = store
            .get(&key)
            .await
            .map_err(store_err)?
            .and_then(|o| serde_json::from_str::<serde_json::Value>(&o.body).ok())
            .and_then(|v| v["made"].as_f64())
            .unwrap_or(0.0);
        if now - made < OUTPUTS_GRACE {
            report.waiting += 1;
            continue;
        }
        if !opts.dry_run {
            store.delete(&key).await.map_err(store_err)?;
        }
        report.removed.push(sha);
    }
    Ok(report)
}

/// Parse "7d", "12h", "30m", "45s" or a number of milliseconds.
pub fn parse_duration(s: &str) -> Result<f64> {
    let t = s.trim();
    let bad = || err("usage", format!("not a duration: {s} (use 7d, 12h, 30m, 0)"));
    let num_end = t.find(|c: char| !(c.is_ascii_digit() || c == '.')).unwrap_or(t.len());
    let (num, unit) = (&t[..num_end], t[num_end..].trim_start());
    // \d+(\.\d+)?
    let ok_num = match num.split_once('.') {
        Some((a, b)) => !a.is_empty() && !b.is_empty() && a.bytes().all(|c| c.is_ascii_digit()) && b.bytes().all(|c| c.is_ascii_digit()),
        None => !num.is_empty(),
    };
    if !ok_num {
        return Err(bad());
    }
    let n: f64 = num.parse().map_err(|_| bad())?;
    let mult = match unit {
        "" | "ms" => 1.0,
        "s" => 1000.0,
        "m" => 60_000.0,
        "h" => 3_600_000.0,
        "d" => DAY,
        "w" => 7.0 * DAY,
        _ => return Err(bad()),
    };
    Ok(n * mult)
}

/// Every run of 64 lowercase hex digits, as /[0-9a-f]{64}/g finds them.
pub fn hashes_in(text: &str, into: &mut BTreeSet<String>) {
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if !matches!(b[i], b'0'..=b'9' | b'a'..=b'f') {
            i += 1;
            continue;
        }
        let start = i;
        while i < b.len() && matches!(b[i], b'0'..=b'9' | b'a'..=b'f') {
            i += 1;
        }
        let mut at = start;
        while i - at >= 64 {
            into.insert(text[at..at + 64].to_string());
            at += 64;
        }
    }
}

/// `Number(s) || 0`, for the counters and times kept as text.
fn number(s: Option<&str>) -> f64 {
    let t = s.unwrap_or("").trim();
    if t.is_empty() {
        return 0.0;
    }
    t.parse::<f64>().ok().filter(|f| f.is_finite()).unwrap_or(0.0)
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

pub fn blob_key(env: &str, sha: &str) -> String {
    format!("data/{env}/blobs/{sha}")
}

/// A file kept in parts (`Files.receive`, shadow_server::files): the id its parts are under, how
/// many there are, and how many bytes in all.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct FileParts {
    pub id: String,
    pub count: i64,
    pub size: i64,
}

/// Where the list of a file's parts is kept, by the file's sha256.
pub fn file_list_key(env: &str, sha: &str) -> String {
    format!("data/{env}/blobs/lists/{sha}")
}

pub fn file_parts_prefix(env: &str) -> String {
    format!("data/{env}/blobs/parts/")
}

pub fn file_part_key(env: &str, id: &str, n: i64) -> String {
    format!("{}{id}/{n:06}", file_parts_prefix(env))
}

pub fn file_meta_key(env: &str, sha: &str) -> String {
    format!("data/{env}/filemeta/{sha}")
}

pub async fn collect_events(store: &dyn ObjectStore, env: &str, opts: &GcOptions) -> Result<Vec<TopicReport>> {
    let cutoff = opts.now.unwrap_or_else(now_ms) as f64 - opts.events_older_than_ms.unwrap_or(7.0 * DAY);
    let base = format!("data/{env}/events/");
    let mut out: IndexMap<String, TopicReport> = IndexMap::new();
    let mut parts = pin!(list_parts(store, &base));
    while let Some(keys) = parts.try_next().await.map_err(store_err)? {
        let entries: Vec<(&str, &str, &String)> = keys.iter().filter_map(|k| k[base.len()..].split_once('/').map(|(topic, leaf)| (topic, leaf, k))).collect();
        let topics: BTreeSet<&str> = entries.iter().map(|(topic, ..)| *topic).filter(|t| !t.is_empty() && !out.contains_key(*t)).collect();
        for some in topics.into_iter().collect::<Vec<_>>().chunks(READS) {
            for t in try_join_all(some.iter().map(|t| pass_old_events(store, &base, t, cutoff, opts.dry_run))).await? {
                out.insert(t.topic.clone(), t);
            }
        }
        let mut old = vec![];
        for (topic, leaf, key) in entries {
            if let Some(t) = out.get_mut(topic)
                && leaf.parse().is_ok_and(|seq: i64| seq < t.floor)
            {
                t.removed += 1;
                old.push(key);
            }
        }
        if !opts.dry_run {
            for some in old.chunks(READS) {
                try_join_all(some.iter().map(|k| store.delete(k))).await.map_err(store_err)?;
            }
        }
    }
    out.sort_by(|a, _, b, _| shadow_core::hash::utf16_cmp(a, b));
    Ok(out.into_values().collect())
}

/// Raise a topic's floor over its events from before `cutoff`, but not over its newest one.
async fn pass_old_events(store: &dyn ObjectStore, base: &str, topic: &str, cutoff: f64, dry_run: bool) -> Result<TopicReport> {
    let (head_key, floor_key) = (format!("{base}{topic}/head"), format!("{base}{topic}/floor"));
    let (head, floor) = futures::try_join!(store.get(&head_key), store.get(&floor_key)).map_err(store_err)?;
    let at = |o: Option<&StoredObject>| number(o.map(|o| o.body.as_str())) as i64;
    let (head, floor) = (at(head.as_ref()), at(floor.as_ref()).max(1));
    // Walk up from the floor. What isn't there (holes) is passed over, but the floor only moves past
    // it when something later is old too.
    let (mut next, mut newest, mut seq, mut some) = (floor, None, floor, 1);
    'walk: while seq <= head {
        let keys: Vec<String> = (seq..=head).take(some).map(|n| format!("{base}{topic}/{n}")).collect();
        for body in store.get_bodies(&keys).await {
            seq += 1;
            let Some(body) = body.map_err(store_err)? else { continue };
            let e: serde_json::Value = serde_json::from_str(&body).unwrap_or_default();
            let is_event = e.get("data").is_some();
            // Damaged: as old as can be.
            if e["time"].as_f64().unwrap_or(0.0) < cutoff {
                next = seq;
                newest = Some(seq - 1).filter(|_| is_event).or(newest);
            } else if is_event {
                newest = None;
                break 'walk;
            }
        }
        // Most often there is little to go.
        some = (some * 2).min(PARALLEL_READS);
    }
    let next = newest.unwrap_or(next);
    // The floor first, so that readers know what is about to go.
    while next > floor && !dry_run {
        let cur = store.get(&floor_key).await.map_err(store_err)?;
        if at(cur.as_ref()) >= next
            || store.put_if_match(&floor_key, &next.to_string(), cur.as_ref().map(|c| c.etag.as_str())).await.map_err(store_err)?.is_some()
        {
            break;
        }
    }
    Ok(TopicReport { topic: topic.into(), head, floor: next, removed: 0 })
}

/// sha256es the code an environment serves, or could roll back to, mentions.
async fn code_refs(envs: &mut Environments, env: &str, into: &mut BTreeSet<String>) -> Result<()> {
    let Some((rec, _)) = envs.get(env).await? else { return Ok(()) };
    let mut roots: Vec<String> = vec![];
    let sets = std::iter::once(Some(rec.entries.clone())).chain(rec.entry_history.clone().unwrap_or_default());
    for e in sets.flatten() {
        for h in e.values() {
            if !roots.contains(h) {
                roots.push(h.clone());
            }
        }
    }
    if roots.is_empty() {
        return Ok(());
    }
    for h in envs.cb.closure(&roots).await? {
        let d = envs.cb.def(&h);
        hashes_in(&serde_json::to_string(&*d).unwrap_or_default(), into);
    }
    Ok(())
}

pub async fn collect_files(envs: &mut Environments, env: &str, opts: &GcOptions) -> Result<FilesReport> {
    let store = envs.cb.store.clone();
    let now = opts.now.unwrap_or_else(now_ms);
    let grace = opts.files_grace_ms.unwrap_or(DAY);
    let blobs = format!("data/{env}/blobs/");
    // Files that are one object, files kept in parts, and the parts by the id they are under.
    let (mut shas, mut lists, mut parts) = (BTreeSet::new(), BTreeSet::new(), BTreeMap::<String, Vec<String>>::new());
    for k in store.list(&blobs).await.map_err(store_err)? {
        let rest = &k[blobs.len()..];
        if let Some(sha) = rest.strip_prefix("lists/").filter(|s| is_sha256(s)) {
            lists.insert(sha.to_string());
            shas.insert(sha.to_string());
        } else if let Some((id, _)) = rest.strip_prefix("parts/").and_then(|p| p.split_once('/')) {
            parts.entry(id.to_string()).or_default().push(k.clone());
        } else if is_sha256(rest) {
            shas.insert(rest.to_string());
        }
    }
    let mut report = FilesReport { total: shas.len(), ..Default::default() };
    if shas.is_empty() && parts.is_empty() {
        return Ok(report);
    }
    let mut refs = BTreeSet::new();
    if read_sql_state(store.as_ref(), env).await?.is_some() {
        let Some(rows) = &opts.sql_rows else {
            return Ok(FilesReport { referenced: shas.len(), kept_for_sql: Some(true), ..report });
        };
        for t in rows {
            hashes_in(t, &mut refs);
        }
    }
    let data = format!("data/{env}/");
    for k in store.list(&data).await.map_err(store_err)? {
        let rest = &k[data.len()..];
        if rest.starts_with("blobs/") || rest.starts_with("filemeta/") {
            continue;
        }
        hashes_in(rest, &mut refs); // a table keyed by sha256
        if let Some(o) = store.get(&k).await.map_err(store_err)? {
            hashes_in(&o.body, &mut refs);
        }
    }
    code_refs(envs, env, &mut refs).await?;
    for sha in shas {
        if refs.contains(&sha) {
            report.referenced += 1;
            continue;
        }
        let meta_key = file_meta_key(env, &sha);
        let Some(meta) = store.get(&meta_key).await.map_err(store_err)? else {
            // Saved before saves were recorded: start its grace period now.
            if !opts.dry_run {
                store.put_if_absent(&meta_key, &serde_json::json!({ "saved": now, "by": "gc" }).to_string()).await.map_err(store_err)?;
            }
            report.waiting += 1;
            continue;
        };
        let saved = serde_json::from_str::<serde_json::Value>(&meta.body).ok().and_then(|v| v.get("saved").and_then(|t| t.as_f64())).unwrap_or(0.0);
        if (now as f64) - saved < grace {
            report.waiting += 1;
            continue;
        }
        if opts.dry_run {
            report.removed.push(sha);
            continue;
        }
        // A file saved both ways has both.
        let keys = [Some(blob_key(env, &sha)), lists.contains(&sha).then(|| file_list_key(env, &sha))];
        let mut gone = vec![];
        for key in keys.into_iter().flatten() {
            if let Some(o) = store.get(&key).await.map_err(store_err)? {
                store.delete(&key).await.map_err(store_err)?;
                gone.push((key, o.body));
            }
        }
        let after = store.get(&meta_key).await.map_err(store_err)?;
        if after.as_ref().is_none_or(|a| a.etag != meta.etag) {
            // Saved again while we were deleting: put it back.
            for (key, body) in &gone {
                store.put_if_absent(key, body).await.map_err(store_err)?;
            }
            report.restored += 1;
            continue;
        }
        store.delete(&meta_key).await.map_err(store_err)?;
        // Its parts go now that nothing names them, however new they are.
        if lists.remove(&sha)
            && let Some(p) = gone.iter().find_map(|(_, body)| serde_json::from_str::<FileParts>(body).ok())
        {
            for k in parts.remove(&p.id).unwrap_or_default() {
                store.delete(&k).await.map_err(store_err)?;
            }
        }
        report.removed.push(sha);
    }
    if parts.is_empty() {
        return Ok(report);
    }
    // Parts that no file names are left from an upload that didn't finish, or are of one that is
    // still arriving. An id starts with when it was made.
    // The lists are read again, for a file that was finished since.
    for key in store.list(&file_list_key(env, "")).await.map_err(store_err)? {
        if let Some(o) = store.get(&key).await.map_err(store_err)?
            && let Ok(p) = serde_json::from_str::<FileParts>(&o.body)
        {
            parts.remove(&p.id);
        }
    }
    for (id, keys) in parts {
        let begun = number(id.split_once('-').map(|x| x.0));
        if (now as f64) - begun < grace {
            continue;
        }
        if !opts.dry_run {
            for k in &keys {
                store.delete(k).await.map_err(store_err)?;
            }
        }
        report.unfinished += 1;
    }
    Ok(report)
}

pub async fn collect_garbage(envs: &mut Environments, env: &str, opts: &GcOptions) -> Result<GcReport> {
    if envs.get(env).await?.is_none() {
        return Err(err("missing", format!("no environment {env}")));
    }
    let store = envs.cb.store.clone();
    // What it was given may name files.
    let ended = ended::clear(store.as_ref(), env, opts.now.unwrap_or_else(now_ms), opts.dry_run).await.map_err(store_err)?;
    let topics = collect_events(store.as_ref(), env, opts).await?;
    let files = collect_files(envs, env, opts).await?;
    let outputs = if opts.data_only { None } else { Some(collect_outputs(store.as_ref(), opts).await?).filter(|o| o.total > 0) };
    Ok(GcReport { env: env.into(), dry_run: opts.dry_run, ended, topics, files, outputs })
}

pub fn format_gc(r: &GcReport) -> String {
    let verb = if r.dry_run { "would remove" } else { "removed" };
    let mut lines = vec![format!("{}{}", r.env, if r.dry_run { " (dry run: nothing changed)" } else { "" })];
    let ev: usize = r.topics.iter().map(|t| t.removed).sum();
    let n = r.topics.len();
    lines.push(format!("  events: {verb} {ev} old entr{} from {n} topic{}", if ev == 1 { "y" } else { "ies" }, if n == 1 { "" } else { "s" }));
    for t in r.topics.iter().filter(|t| t.removed > 0) {
        lines.push(format!("    {}: {} (kept {}..{})", t.topic, t.removed, t.floor, t.head));
    }
    let f = &r.files;
    if f.kept_for_sql == Some(true) {
        lines.push(format!(
            "  files: {} stored, all kept: {} keeps its tables in a SQL database, so run gc where it is (shadow gc {} --db <url>) to check which files its rows use",
            f.total, r.env, r.env
        ));
    } else {
        lines.push(format!(
            "  files: {} stored, {} in use, {verb} {}, {} unused but inside the grace period{}{}",
            f.total,
            f.referenced,
            f.removed.len(),
            f.waiting,
            if f.restored > 0 { format!(", {} saved again while collecting (kept)", f.restored) } else { String::new() },
            if f.unfinished > 0 {
                format!(", {verb} {} upload{} that never finished", f.unfinished, if f.unfinished == 1 { "" } else { "s" })
            } else {
                String::new()
            }
        ));
    }
    lines.push(format!("  finished work: {verb} what is left of {}", r.ended));
    if let Some(o) = &r.outputs {
        lines.push(format!("  static outputs: {} stored, {} named by live versions, {verb} {}, {} just made", o.total, o.live, o.removed.len(), o.waiting));
    }
    lines.join("\n")
}
