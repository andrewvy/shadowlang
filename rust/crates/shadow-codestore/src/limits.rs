//! Shadow Hub's limits and usage: a plan's limits and metering.
//!
//! A plan's limits say what one organization may use. The Hub's code sets them and applies the
//! request rate and storage ones itself (with RateLimit and CodeStore.usage);
//! the store service applies the stream limit. Metering counts, for each
//! organization, reads and writes, bytes in and out, promote time and open stream
//! time; flush() writes them to the control state as create-only records
//! (usage/<org>/<day>/<machine>-<seq>.json) and hands them to a billing hook.

use crate::control::{Control, R, err};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_core::log::Log;
use shadow_deploy::util::{iso, now_ms};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// The limits one organization's plan puts on its projects' stores. The plans themselves
/// (names, prices, project caps) are the Hub's policy; its code hands
/// each store's stream limit to the store service with every request (`CodeStoreRef`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// The plan's name, for messages.
    pub name: String,
    /// Bytes written to the org's projects in the Hub's bucket.
    pub storage_bytes: u64,
    /// Requests per minute across the organization.
    pub requests_per_minute: f64,
    /// Watch streams open at once.
    pub streams: usize,
}

impl Plan {
    /// Limits as the Hub's code gives them (a negative number counts as 0).
    pub fn of(name: &str, requests_per_minute: i64, storage_bytes: i64, streams: i64) -> Plan {
        Plan {
            name: name.to_string(),
            storage_bytes: storage_bytes.max(0) as u64,
            requests_per_minute: requests_per_minute.max(0) as f64,
            streams: streams.max(0) as usize,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsageCounts {
    pub reads: i64,
    pub writes: i64,
    pub bytes_in: i64,
    pub bytes_out: i64,
    pub promote_ms: i64,
    pub stream_seconds: i64,
}

impl UsageCounts {
    /// The counter a usage field name ("reads", "bytesIn", ...) names.
    pub fn field(&mut self, name: &str) -> Option<&mut i64> {
        Some(match name {
            "reads" => &mut self.reads,
            "writes" => &mut self.writes,
            "bytesIn" => &mut self.bytes_in,
            "bytesOut" => &mut self.bytes_out,
            "promoteMs" => &mut self.promote_ms,
            "streamSeconds" => &mut self.stream_seconds,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRecord {
    pub org: String,
    pub hub: String,
    pub seq: u64,
    pub from: String,
    pub to: String,
    #[serde(flatten)]
    pub counts: UsageCounts,
}

pub type UsageHook = Arc<dyn Fn(&UsageRecord) + Send + Sync>;

#[derive(Default)]
struct MeterState {
    counts: IndexMap<String, UsageCounts>,
    seq: u64,
    since: i64,
    /// Bytes stored since the last flush, by organization.
    pending: IndexMap<String, i64>,
    /// Every machine's stored bytes for an org, as last read: (bytes, at).
    totals: HashMap<String, (i64, i64)>,
}

pub struct Meter {
    /// This machine: usage records and storage counts are kept per machine, so machines never contend.
    pub hub_id: String,
    ctl: Arc<Control>,
    state: Mutex<MeterState>,
    on_record: Option<UsageHook>,
}

impl Meter {
    pub fn new(ctl: Arc<Control>, machine: &str, on_usage: Option<UsageHook>) -> Meter {
        let hub_id =
            machine.chars().map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c.to_string() } else { "_".repeat(c.len_utf16()) }).collect();
        Meter { hub_id, ctl, state: Mutex::new(MeterState { since: now_ms(), ..Default::default() }), on_record: on_usage }
    }

    /// Count `n` of `what` ("reads", "writes", "bytesIn", "bytesOut", "promoteMs", "streamSeconds").
    pub fn add(&self, org: &str, what: &str, n: i64) {
        if n == 0 {
            return;
        }
        let mut s = self.state.lock().unwrap();
        let c = s.counts.entry(org.to_string()).or_default();
        if let Some(f) = c.field(what) {
            *f += n;
        }
    }

    /// Count bytes stored by a write.
    pub fn store(&self, org: &str, bytes: i64) {
        *self.state.lock().unwrap().pending.entry(org.to_string()).or_default() += bytes;
    }

    /// What an organization has stored, on every machine (read at most every 10 s), plus what this one hasn't written out yet.
    pub async fn stored_bytes(&self, org: &str) -> R<i64> {
        let t = self.state.lock().unwrap().totals.get(org).copied();
        let bytes = match t {
            Some((b, at)) if now_ms() - at <= 10_000 => b,
            _ => {
                let mut bytes = 0i64;
                for k in self.ctl.list(&format!("storage/{org}/")).await? {
                    bytes += self.ctl.fresh::<serde_json::Value>(&k).await?.and_then(|(v, _)| v["bytes"].as_f64()).unwrap_or(0.0) as i64;
                }
                self.state.lock().unwrap().totals.insert(org.to_string(), (bytes, now_ms()));
                bytes
            }
        };
        let pending = self.state.lock().unwrap().pending.get(org).copied().unwrap_or(0);
        Ok(bytes + pending)
    }

    /// Write out what was counted since the last flush, one create-only record per organization.
    pub async fn flush(&self) -> R<Vec<UsageRecord>> {
        let to = now_ms();
        let (records, pending) = {
            let mut s = self.state.lock().unwrap();
            let counts = std::mem::take(&mut s.counts);
            let from = std::mem::replace(&mut s.since, to);
            let mut out = Vec::new();
            for (org, c) in counts {
                let seq = s.seq;
                s.seq += 1;
                out.push(UsageRecord { org, hub: self.hub_id.clone(), seq, from: iso(from), to: iso(to), counts: c });
            }
            (out, std::mem::take(&mut s.pending))
        };
        for r in &records {
            let key = format!("usage/{}/{}/{}-{:08}.json", r.org, &r.to[..10], r.hub, r.seq);
            self.ctl.create(&key, r, false).await?;
        }
        for (org, n) in pending {
            let key = format!("storage/{org}/{}", self.hub_id);
            self.ctl
                .update::<serde_json::Value, _>(
                    &key,
                    |cur| {
                        let had = cur.as_ref().and_then(|c| c["bytes"].as_f64()).unwrap_or(0.0) as i64;
                        Ok(Some(serde_json::json!({ "bytes": had + n })))
                    },
                    false,
                )
                .await?;
            if let Some(t) = self.state.lock().unwrap().totals.get_mut(&org) {
                t.0 += n;
            }
        }
        if let Some(hook) = &self.on_record {
            for r in &records {
                // A billing hook that fails never stops the Hub; the record is kept.
                let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| hook(r)));
            }
        }
        Ok(records)
    }
}

/// Send usage records to a billing webhook (https only), without waiting on it.
pub fn try_usage_webhook(url: &str, log: Log) -> R<UsageHook> {
    if !url.starts_with("https://") {
        return Err(err("usage", "the usage webhook must be https"));
    }
    let url = url.to_string();
    let client = reqwest::Client::new();
    Ok(Arc::new(move |r: &UsageRecord| {
        let (client, url, log) = (client.clone(), url.clone(), log.clone());
        let body = serde_json::to_string(r).unwrap_or_default();
        let Ok(rt) = tokio::runtime::Handle::try_current() else { return log.error("usage webhook: no runtime to send from") };
        rt.spawn(async move {
            if let Err(e) = client.post(&url).header("content-type", "application/json").body(body).send().await {
                log.error(format!("usage webhook: {e}"));
            }
        });
    }))
}

/// As try_usage_webhook; panics on a URL that isn't https (check it when reading the configuration).
pub fn usage_webhook(url: &str, log: Log) -> UsageHook {
    match try_usage_webhook(url, log) {
        Ok(h) => h,
        Err(e) => panic!("{}", e.message()),
    }
}
