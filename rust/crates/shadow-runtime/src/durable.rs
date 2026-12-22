//! Durable workflows: a run that sleeps, waits for signals and survives restarts and deploys.
//!
//! A workflow is a function run with a journal (`Runtime::with_journal`). Every granted effect
//! it performs is recorded there by its position: the branch path (`EffectEvent::at`) and the
//! number of effects that branch performed before it. To resume after a sleep, a wait or a
//! crash, the server runs the function again from the start, on the hash it started on, and
//! answers each effect from the journal until the journal ends; then it runs live. Pure code
//! computes the same thing again because it is the same code with the same inputs.
//!
//! An effect that ran but wasn't journaled before a crash runs again, so effects in workflows
//! run at least once. `Http.send` gets the idempotency key
//! `<run id>:<position>` (`EffectHandler::perform_keyed`), which the server sends as the
//! `Idempotency-Key` header, so an API that keeps keys (Stripe's, most email APIs) acts once.
//!
//! A failure is journaled too, with the attempt it happened on, so a workflow that caught it
//! takes the same path again. After an attempt fails (the run is retried), failures recorded
//! by earlier attempts are tried again instead of replayed.
//!
//! `Durable.sleep` and `Durable.wait` end the run with a SUSPENDED error that `catch` doesn't
//! see; its detail says until when, and which signals would wake it.

use crate::eval::{Ctl, Error, R, Runtime, fail, rt_error_with, writable};
use crate::value::*;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::BTreeMap;

/// The error code of a run that stopped to sleep or wait (never a failure).
pub const SUSPENDED: &str = "suspended";
/// The error code of a run whose code took another path than its journal.
pub const REPLAY: &str = "replay";
/// Most journal entries one run keeps.
pub const MAX_ENTRIES: usize = 10_000;
/// The largest effect result a journal keeps, as JSON.
pub const MAX_RESULT: usize = 1024 * 1024;
/// The longest sleep or wait: a year.
pub const MAX_SLEEP_MS: i64 = 366 * 24 * 3_600_000;

/// One position of a run's journal.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub op: String,
    /// The result, as JSON (`to_json`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ok: Option<serde_json::Value>,
    /// A failure: its code and message, and the attempt it happened on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<(String, String)>,
    #[serde(default)]
    pub attempt: u32,
    /// The result holds something a journal doesn't keep (a secret, a closure): perform it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// Sleep and wait: until when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    /// Wait: the signal, and which of its sends this wait takes (from 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// A transaction that is in (atomic.rs): the answers of its effects, by their positions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<BTreeMap<String, Entry>>,
}

/// Where a run's journal and signals are kept. The runtime calls it from the run's coroutine,
/// so a store behind it may wait there.
pub trait Journal: Send + Sync {
    /// The run's id (for idempotency keys).
    fn run(&self) -> &str;
    /// The attempt this is (from 1): it grows when a failed run is tried again.
    fn attempt(&self) -> u32;
    /// The entry at a position, if one is recorded.
    fn get(&self, pos: &str) -> Option<Entry>;
    /// Record an entry. Create-only unless `replace`: if another server wrote this position
    /// first, its entry stands and is returned.
    fn put(&self, pos: &str, e: Entry, replace: bool) -> Result<Entry, Error>;
    /// Entries recorded so far.
    fn len(&self) -> usize;
    /// Whether no entry is recorded yet.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The next send of a signal no wait has taken yet (from 1).
    fn next_index(&self, signal: &str) -> u32;
    /// The `index`th send of a signal, if it has come.
    fn signal(&self, signal: &str, index: u32) -> Result<Option<serde_json::Value>, Error>;
    /// The time now, in ms since the epoch.
    fn now(&self) -> i64;
    /// Whether all that ran is in it, so that an effect it has no entry for can't be one that
    /// comes next (a transaction's journal, once the transaction is in).
    fn complete(&self) -> bool {
        false
    }
}

/// What a suspended run waits for: a time, and signals.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Suspended {
    pub until: Option<i64>,
    pub waits: Vec<(String, u32)>,
}

/// The SUSPENDED error for these.
pub fn suspend_error(s: &Suspended) -> Error {
    let until = s.until.map(|u| u.to_string()).unwrap_or_default();
    let waits = json!(s.waits).to_string();
    rt_error_with(SUSPENDED, "the workflow is waiting (it resumes on its own)", &[("until", &until), ("waits", &waits)])
}

/// What a SUSPENDED error waits for (None for any other error).
pub fn suspended(e: &Error) -> Option<Suspended> {
    if e.code != SUSPENDED {
        return None;
    }
    let until = e.detail.get("until").and_then(|v| v.as_str()).and_then(|s| s.parse().ok());
    let waits = e.detail.get("waits").and_then(|v| v.as_str()).and_then(|s| serde_json::from_str(s).ok()).unwrap_or_default();
    Some(Suspended { until, waits })
}

/// Several branches' suspensions as one: the earliest time, every signal.
pub fn merge(all: &[Suspended]) -> Suspended {
    let mut out = Suspended::default();
    for s in all {
        out.until = match (out.until, s.until) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        for w in &s.waits {
            if !out.waits.contains(w) {
                out.waits.push(w.clone());
            }
        }
    }
    out
}

/// Whether a value can be kept in a journal and read back as it was.
fn keepable(j: &serde_json::Value) -> bool {
    match j {
        serde_json::Value::Array(xs) => xs.iter().all(keepable),
        serde_json::Value::Object(m) => !matches!(m.get("$").and_then(|t| t.as_str()), Some("secret" | "clo" | "resume")) && m.values().all(keepable),
        _ => true,
    }
}

fn entry_result(e: &Entry, attempt: u32) -> Option<R<Value>> {
    if let Some(ok) = &e.ok {
        return Some(from_json(ok).map_err(|m| Ctl::Err(crate::eval::rt_error(REPLAY, format!("a journaled result does not read back: {m}")))));
    }
    if let Some((code, msg)) = &e.err
        && e.attempt >= attempt
    {
        return Some(Err(Ctl::Err(crate::eval::rt_error(code, msg.clone()))));
    }
    None
}

fn signal_name(v: &Value) -> R<String> {
    match v {
        Value::Ctor(c) if c.c.as_ref() == "Signal" => Ok(c.a.first().and_then(|x| x.as_str()).unwrap_or_default().to_string()),
        _ => fail("runtime", "Durable.wait takes a signal (made by Signal.called)"),
    }
}

impl Runtime {
    /// The position of the next effect of the running branch.
    pub(crate) fn next_position(&self) -> String {
        format!("{}#{}", self.at_path(), self.next_effect())
    }

    /// What the journal has for effect `op` at position `pos`.
    pub(crate) fn journaled(&self, j: &dyn Journal, pos: &str, op: &str) -> R<Option<Entry>> {
        let had = j.get(pos);
        let was = match &had {
            Some(e) if e.op != op => &e.op,
            None if j.complete() => "none",
            None if j.len() >= MAX_ENTRIES => {
                return fail("runtime", format!("this workflow performed more than {MAX_ENTRIES} effects; continue it as a new run with what it needs"));
            }
            _ => return Ok(had),
        };
        fail(
            REPLAY,
            format!(
                "this workflow took another path when it ran again: its effect {pos} was {was}, and now it is {op}. A workflow's code must not change while it runs (it is pinned to its hash)"
            ),
        )
    }

    /// Perform a granted effect in a workflow: from the journal if it is there, else live, then journaled.
    pub(crate) fn perform_journaled(&self, j: &dyn Journal, op: &str, args: Vec<Value>, live: impl FnOnce(Vec<Value>, Option<&str>) -> R<Value>) -> R<Value> {
        let pos = self.next_position();
        let had = self.journaled(j, &pos, op)?;
        if let Some(e) = had.as_ref().filter(|e| !e.again)
            && let Some(r) = entry_result(e, j.attempt())
        {
            return r;
        }
        let key = format!("{}:{pos}", j.run());
        let keyed = (op == "Http.send").then_some(key.as_str());
        let r = live(args, keyed);
        let e = match &r {
            Ok(v) => {
                writable(v, "an effect's result")?;
                let js = to_json(v);
                if !keepable(&js) {
                    Entry { op: op.into(), again: true, attempt: j.attempt(), ..Default::default() }
                } else if js.to_string().len() > MAX_RESULT {
                    return fail(
                        "runtime",
                        format!("{op} gave a result larger than {MAX_RESULT} bytes, more than a workflow's journal keeps; keep it in a table and pass its key"),
                    );
                } else {
                    Entry { op: op.into(), ok: Some(js), attempt: j.attempt(), ..Default::default() }
                }
            }
            // A stop or a suspension of a branch is not the effect's answer.
            Err(Ctl::Err(err)) if err.code == crate::task::STOPPED || err.code == SUSPENDED => return r,
            Err(Ctl::Err(err)) => Entry { op: op.into(), err: Some((err.code.clone(), err.message())), attempt: j.attempt(), ..Default::default() },
            Err(_) => return r,
        };
        let stood = j.put(&pos, e.clone(), had.is_some()).map_err(Ctl::Err)?;
        if stood == e || stood.again {
            return r;
        }
        // Another server ran this position first: its answer stands.
        entry_result(&stood, j.attempt()).unwrap_or(r)
    }

    /// Run a `Durable` builtin.
    pub(crate) fn durable(&self, name: &str, args: Vec<Value>) -> R<Value> {
        self.allowed_here(name)?;
        let Some(j) = self.journal() else {
            if name == "Durable.all" {
                return self.task("Task.all", args);
            }
            // Outside a workflow the environment's handler answers (a test's does; a server's refuses).
            return self.perform_unjournaled(name, args);
        };
        let j = j.as_ref();
        let ms = |v: Option<&Value>| -> R<i64> {
            match v {
                Some(Value::Int(n)) if (0..=MAX_SLEEP_MS).contains(n) => Ok(*n),
                other => fail("runtime", format!("{name}: ms is 0 to {MAX_SLEEP_MS} (a year), not {}", other.map(show_value).unwrap_or_default())),
            }
        };
        match name {
            "Durable.all" => self.task("Durable.all", args),
            "Durable.sleep" => {
                self.check_stop()?;
                let pos = self.next_position();
                let until = match self.journaled(j, &pos, name)? {
                    Some(e) => e.until.unwrap_or(0),
                    None => {
                        let until = j.now() + ms(args.first())?;
                        j.put(&pos, Entry { op: name.into(), until: Some(until), attempt: j.attempt(), ..Default::default() }, false)
                            .map_err(Ctl::Err)?
                            .until
                            .unwrap_or(until)
                    }
                };
                if j.now() >= until {
                    return Ok(Value::Unit);
                }
                Err(Ctl::Err(suspend_error(&Suspended { until: Some(until), waits: vec![] })))
            }
            "Durable.wait" => {
                self.check_stop()?;
                let signal = signal_name(args.first().unwrap_or(&Value::Unit))?;
                let pos = self.next_position();
                let e = match self.journaled(j, &pos, name)? {
                    Some(e) => e,
                    None => {
                        let until = j.now() + ms(args.get(1))?;
                        let e = Entry {
                            op: name.into(),
                            until: Some(until),
                            signal: Some(signal.clone()),
                            index: Some(j.next_index(&signal)),
                            attempt: j.attempt(),
                            ..Default::default()
                        };
                        j.put(&pos, e, false).map_err(Ctl::Err)?
                    }
                };
                if let Some(ok) = &e.ok {
                    return from_json(ok).map_err(|m| Ctl::Err(crate::eval::rt_error(REPLAY, m)));
                }
                let index = e.index.unwrap_or(1);
                let got = j.signal(&signal, index).map_err(Ctl::Err)?;
                let answer = match got {
                    Some(v) => Some(json!({ "$": "ctor", "c": "Some", "a": [v] })),
                    None if j.now() >= e.until.unwrap_or(0) => Some(json!({ "$": "ctor", "c": "None", "a": [] })),
                    None => None,
                };
                match answer {
                    Some(a) => {
                        let done = Entry { ok: Some(a.clone()), ..e };
                        j.put(&pos, done, true).map_err(Ctl::Err)?;
                        from_json(&a).map_err(|m| Ctl::Err(crate::eval::rt_error(REPLAY, m)))
                    }
                    None => Err(Ctl::Err(suspend_error(&Suspended { until: e.until, waits: vec![(signal, index)] }))),
                }
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    }
}

/// `Signal.called(name)`: a signal is its name, typed by the definition that makes it.
pub fn signal_called(args: &[Value]) -> R<Value> {
    let name = args.first().and_then(|v| v.as_str()).unwrap_or_default();
    if name.is_empty() || name.chars().count() > 200 || name.chars().any(|c| c.is_control() || c == '/') {
        return fail("runtime", "a signal's name is 1 to 200 characters, with no / or control characters");
    }
    Ok(Value::ctor("Signal", vec![Value::text(name)]))
}

/// Whether an error ends a run for now rather than failing it.
pub fn is_suspended(e: &Error) -> bool {
    e.code == SUSPENDED
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suspensions_round_trip_and_merge() {
        let a = Suspended { until: Some(50), waits: vec![("approved".into(), 1)] };
        let b = Suspended { until: Some(20), waits: vec![("approved".into(), 1), ("paid".into(), 2)] };
        assert_eq!(suspended(&suspend_error(&a)), Some(a.clone()));
        let m = merge(&[a, b, Suspended::default()]);
        assert_eq!(m, Suspended { until: Some(20), waits: vec![("approved".into(), 1), ("paid".into(), 2)] });
        assert!(suspended(&crate::eval::rt_error("runtime", "x")).is_none());
        assert!(!keepable(&json!({"$": "secret", "v": "k"})));
        assert!(keepable(&json!([1, {"$": "ctor", "c": "Some", "a": ["x"]}])));
    }
}
