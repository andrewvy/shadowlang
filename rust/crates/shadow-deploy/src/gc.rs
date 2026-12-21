//! Garbage collection of an environment's app data, and `shadow migrate`.
//!
//! Code, history, environment records, approvals and the trust log are never
//! collected here; the hub refuses to delete them at all. Only these:
//!
//! Event topics. Entries older than the retention are removed. The collector
//! first raises the topic's floor (compare-and-swap, only upward), then deletes
//! entries below it, so a reader that finds an entry missing knows from the floor
//! that it was collected and moves on. Head and floor stay, so sequence numbers
//! never restart and Last-Event-ID keeps meaning the same thing.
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

use crate::env::Environments;
use crate::records::Entries;
use crate::{Result, err, store_err};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_codebase::Codebase;
use shadow_runtime::handlers::CodebaseDefs;
use shadow_runtime::tablecheck::{live_shapes, read_sql_state, stored_edges_async, stored_shapes, tables_in};
use shadow_runtime::tables::{MigrateResult, Tables, find_path, meta_dir, row_tag, table_edges_in};
use shadow_store::ObjectStore;
use std::collections::BTreeSet;
use std::sync::Arc;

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

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilesReport {
    pub total: usize,
    pub referenced: usize,
    pub removed: Vec<String>,
    pub waiting: usize,
    pub restored: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept_for_sql: Option<bool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GcReport {
    pub env: String,
    pub dry_run: bool,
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
        let Ok(e) = serde_json::from_str::<serde_json::Value>(&o.body) else { continue };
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

pub fn file_meta_key(env: &str, sha: &str) -> String {
    format!("data/{env}/filemeta/{sha}")
}

pub async fn collect_events(store: &dyn ObjectStore, env: &str, opts: &GcOptions) -> Result<Vec<TopicReport>> {
    let now = opts.now.unwrap_or_else(now_ms) as f64;
    let cutoff = now - opts.events_older_than_ms.unwrap_or(7.0 * DAY);
    let base = format!("data/{env}/events/");
    let mut by_topic: IndexMap<String, Vec<String>> = IndexMap::new();
    for k in store.list(&base).await.map_err(store_err)? {
        let mut parts = k[base.len()..].split('/');
        let (Some(topic), Some(leaf)) = (parts.next(), parts.next()) else { continue };
        if topic.is_empty() {
            continue;
        }
        by_topic.entry(topic.to_string()).or_default().push(leaf.to_string());
    }
    by_topic.sort_by(|a, _, b, _| shadow_core::hash::utf16_cmp(a, b));
    let mut out = vec![];
    for (topic, leaves) in by_topic {
        let dir = format!("{base}{topic}/");
        let head = number(store.get(&format!("{dir}head")).await.map_err(store_err)?.as_ref().map(|o| o.body.as_str())) as i64;
        let floor_obj = store.get(&format!("{dir}floor")).await.map_err(store_err)?;
        let floor = (number(floor_obj.as_ref().map(|o| o.body.as_str())) as i64).max(1);
        // Walk up from the floor while entries are old. Missing entries (holes) are passed
        // over, but the floor only moves past them when a later entry is old too.
        let mut next = floor;
        for seq in floor..=head {
            let Some(o) = store.get(&format!("{dir}{seq}")).await.map_err(store_err)? else { continue };
            // damaged: as old as can be
            let time = serde_json::from_str::<serde_json::Value>(&o.body).ok().and_then(|v| v.get("time").and_then(|t| t.as_f64())).unwrap_or(0.0);
            if time >= cutoff {
                break;
            }
            next = seq + 1;
        }
        let stale: Vec<i64> = leaves
            .iter()
            .filter(|l| !l.is_empty() && l.bytes().all(|c| c.is_ascii_digit()))
            .filter_map(|l| l.parse::<i64>().ok())
            .filter(|n| *n < next)
            .collect();
        if !opts.dry_run {
            if next > floor {
                // Raise the floor first, so readers know what is about to go.
                loop {
                    let cur = store.get(&format!("{dir}floor")).await.map_err(store_err)?;
                    let at = number(cur.as_ref().map(|o| o.body.as_str()));
                    if (if at == 0.0 { 1.0 } else { at }) >= next as f64 {
                        break;
                    }
                    if store.put_if_match(&format!("{dir}floor"), &next.to_string(), cur.as_ref().map(|c| c.etag.as_str())).await.map_err(store_err)?.is_some()
                    {
                        break;
                    }
                }
            }
            for seq in &stale {
                store.delete(&format!("{dir}{seq}")).await.map_err(store_err)?;
            }
        }
        out.push(TopicReport { topic, head, floor: floor.max(next), removed: stale.len() });
    }
    Ok(out)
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
    let shas: Vec<String> = store.list(&blobs).await.map_err(store_err)?.into_iter().map(|k| k[blobs.len()..].to_string()).filter(|s| is_sha256(s)).collect();
    let mut report = FilesReport { total: shas.len(), ..Default::default() };
    if shas.is_empty() {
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
        let bytes = store.get(&blob_key(env, &sha)).await.map_err(store_err)?;
        if bytes.is_some() {
            store.delete(&blob_key(env, &sha)).await.map_err(store_err)?;
        }
        let after = store.get(&meta_key).await.map_err(store_err)?;
        if after.as_ref().is_none_or(|a| a.etag != meta.etag) {
            // Saved again while we were deleting: put the bytes back.
            if let Some(b) = bytes {
                store.put_if_absent(&blob_key(env, &sha), &b.body).await.map_err(store_err)?;
            }
            report.restored += 1;
            continue;
        }
        store.delete(&meta_key).await.map_err(store_err)?;
        report.removed.push(sha);
    }
    Ok(report)
}

pub async fn collect_garbage(envs: &mut Environments, env: &str, opts: &GcOptions) -> Result<GcReport> {
    if envs.get(env).await?.is_none() {
        return Err(err("missing", format!("no environment {env}")));
    }
    let store = envs.cb.store.clone();
    let topics = collect_events(store.as_ref(), env, opts).await?;
    let files = collect_files(envs, env, opts).await?;
    let outputs = collect_outputs(store.as_ref(), opts).await?;
    let outputs = (outputs.total > 0).then_some(outputs);
    Ok(GcReport { env: env.into(), dry_run: opts.dry_run, topics, files, outputs })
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
            "  files: {} stored, {} in use, {verb} {}, {} unused but inside the grace period{}",
            f.total,
            f.referenced,
            f.removed.len(),
            f.waiting,
            if f.restored > 0 { format!(", {} saved again while collecting (kept)", f.restored) } else { String::new() }
        ));
    }
    if let Some(o) = &r.outputs {
        lines.push(format!("  static outputs: {} stored, {} named by live versions, {verb} {}, {} just made", o.total, o.live, o.removed.len(), o.waiting));
    }
    lines.join("\n")
}

// ---------- shadow migrate ----------

#[derive(Clone, Debug, Default)]
pub struct MigrateOptions {
    pub dry_run: bool,
    pub only: Vec<String>,
    pub one_way: bool,
}

/// Remove shape markers no live row has, so a later version may drop the migration
/// from that shape. A writer still on an old version could write that shape again
/// at the same moment, so the rows are scanned again afterwards and any marker
/// that turns out to be needed is put back; promote also checks rows, not just markers.
pub async fn prune_shapes(store: &dyn ObjectStore, prefix: &str, name: &str, keep: &str) -> Result<Vec<String>> {
    let live = live_shapes(store, prefix, name).await?;
    let dir = format!("{}shape/", meta_dir(prefix, name));
    let mut gone = vec![];
    for tag in stored_shapes(store, prefix, name).await? {
        if tag == keep || live.contains(&tag) {
            continue;
        }
        match store.delete(&format!("{dir}{tag}")).await {
            Ok(_) => gone.push(tag),
            // A store that cannot delete keeps its markers; promote checks rows anyway.
            Err(_) => return Ok(vec![]),
        }
    }
    if gone.is_empty() {
        return Ok(gone);
    }
    let again = live_shapes(store, prefix, name).await?;
    for tag in gone.iter().filter(|t| again.contains(*t)) {
        store.put_if_absent(&format!("{dir}{tag}"), "{}").await.map_err(store_err)?;
    }
    Ok(gone.into_iter().filter(|t| !again.contains(t)).collect())
}

/// `shadow migrate`: rewrite every row of the tables an environment serves in the shape
/// the served version uses, then drop the markers of shapes no row has any more.
pub async fn migrate_tables(
    cb: &mut Codebase,
    store: Arc<dyn ObjectStore>,
    env: &str,
    served: &Entries,
    previous: Option<&Entries>,
    opts: &MigrateOptions,
) -> Result<Vec<MigrateResult>> {
    let prefix = format!("data/{env}/");
    let served_roots: Vec<String> = served.values().cloned().collect();
    let found = tables_in(cb, &served_roots).await?;
    let before = match previous {
        Some(p) => tables_in(cb, &p.values().cloned().collect::<Vec<_>>()).await?,
        None => Default::default(),
    };
    for n in &opts.only {
        if !found.contains_key(n) {
            let have: Vec<&String> = found.keys().collect();
            return Err(err(
                "missing",
                format!(
                    "{env} serves no table named {n}{}",
                    if have.is_empty() { String::new() } else { format!(" (it serves {})", have.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")) }
                ),
            ));
        }
    }
    let defs = CodebaseDefs::new(Codebase::new(store.clone()));
    let tables = Arc::new(Tables::new(store.clone(), &prefix, defs));
    let mut out = vec![];
    for (name, list) in &found {
        if !opts.only.is_empty() && !opts.only.contains(name) {
            continue;
        }
        if list.len() > 1 {
            return Err(err(
                "migration",
                format!("table {name}: {} versions are reachable from what {env} serves; promote a version that uses one", list.len()),
            ));
        }
        let (h, d) = &list[0];
        let tag = row_tag(&d.row);
        // Would rewriting strand the version a rollback would restore?
        let mut one_way = false;
        if let Some((_, was)) = before.get(name).and_then(|l| l.first())
            && row_tag(&was.row) != tag
        {
            let mut edges = table_edges_in(&cb.store, d).await;
            edges.extend(table_edges_in(&cb.store, was).await);
            edges.extend(stored_edges_async(store.as_ref(), &prefix, name).await?);
            one_way = find_path(&edges, &tag, &row_tag(&was.row)).is_none();
        }
        if one_way && !opts.one_way && !opts.dry_run {
            return Err(err(
                "migration",
                format!(
                    "table {name}: the version {env} served before cannot read rows in the new shape (no `down` migration), so rewriting them blocks rolling back. Add a `down` migration, or run again with --one-way to accept that"
                ),
            ));
        }
        let (t, d2, h2, dry) = (tables.clone(), (**d).clone(), h.clone(), opts.dry_run);
        // Evaluation is synchronous, and loads code as it goes: off the async threads.
        let mut r = tokio::task::spawn_blocking(move || t.migrate_all(&d2, &h2, dry)).await.map_err(|e| err("runtime", e.to_string()))??;
        if one_way {
            r.one_way = Some(true);
        }
        if !opts.dry_run && r.failed.is_empty() {
            r.pruned = Some(prune_shapes(store.as_ref(), &prefix, name, &tag).await?);
        }
        out.push(r);
    }
    Ok(out)
}

/// Rewrite an environment's rows to the shapes it serves (shadow migrate). Behind a
/// hub this runs there, next to the bucket, as one call from the CLI.
pub async fn migrate_environment(
    envs: &mut Environments,
    store: Arc<dyn ObjectStore>,
    env: &str,
    opts: &MigrateOptions,
) -> Result<(String, Vec<MigrateResult>)> {
    let Some((rec, _)) = envs.get(env).await? else { return Err(err("missing", format!("no environment {env}"))) };
    let Some(ns) = rec.ns.clone() else { return Err(err("missing", format!("{env} has nothing promoted yet"))) };
    if let Some(sql) = read_sql_state(store.as_ref(), env).await? {
        return Err(err(
            "usage",
            format!(
                "{env} keeps its tables in {}, where they already migrated when the server took on the version it serves; there is nothing to rewrite",
                sql.engine
            ),
        ));
    }
    let prev = rec.entry_history.as_ref().and_then(|h| h.iter().rev().find_map(|e| e.clone()));
    let results = migrate_tables(&mut envs.cb, store, env, &rec.entries, prev.as_ref(), opts).await?;
    Ok((ns, results))
}
