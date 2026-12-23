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
//! A secret that an effect gives is never written down in the clear. An effect that only opens
//! one kept elsewhere runs again each time ([`OPENS`]); any other result that holds one is sealed
//! with the server's master key.
//!
//! `Durable.sleep` and `Durable.wait` end the run with a SUSPENDED error that `catch` doesn't
//! see; its detail says until when, and which signals would wake it.

use crate::eval::{Ctl, Defs, Error, R, Runtime, each_reached, fail, rt_error, rt_error_with, writable};
use crate::value::*;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::json;
use shadow_core::ast::{Def, ExprKind, plain_name};
use shadow_core::nested;
use shadow_lang::core::walk_expr;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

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
    #[serde(default, deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    pub ok: Option<serde_json::Value>,
    /// The same for a result that holds a secret: its JSON, sealed (`Seal.seal`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sealed: Option<String>,
    /// A failure: its code and message, and the attempt it happened on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub err: Option<(String, String)>,
    #[serde(default)]
    pub attempt: u32,
    /// It gave a secret that is kept elsewhere: perform it again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// Sleep and wait: until when.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<i64>,
    /// Wait: the signal, and which of its sends this wait took (from 1).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<u32>,
    /// A transaction that is in (atomic.rs): the answers of its effects, by their positions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inside: Option<BTreeMap<String, Entry>>,
}

impl Entry {
    /// Which send of `signal` this is a wait for that took it. One that still waits or that gave
    /// up took none (older builds gave it a number too).
    fn took(&self, signal: &str) -> Option<u32> {
        let some = self.ok.as_ref().is_some_and(|v| v["c"] == "Some");
        self.index.filter(|_| some && self.signal.as_deref() == Some(signal))
    }
}

/// The first send of a signal that no wait among these entries took (from 1).
pub fn next_send<'a>(entries: impl IntoIterator<Item = &'a Entry>, signal: &str) -> u32 {
    let taken: BTreeSet<u32> = entries.into_iter().filter_map(|e| e.took(signal)).collect();
    (1..).find(|n| !taken.contains(n)).unwrap_or(1)
}

/// A field that is there, also when it is `null`: that is Unit's JSON, a result like any other.
pub(crate) fn present<'de, D: Deserializer<'de>>(d: D) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(d).map(Some)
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
    /// first, its entry stands and is returned. The run's other branches see it at once, also
    /// while it is being written.
    fn put(&self, pos: &str, e: Entry, replace: bool) -> Result<Entry, Error>;
    /// Entries recorded so far.
    fn len(&self) -> usize;
    /// Whether no entry is recorded yet.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// The next send of a signal no wait has taken yet ([`next_send`]).
    fn next_index(&self, signal: &str) -> u32;
    /// The `index`th send of a signal, if it has come.
    fn signal(&self, signal: &str, index: u32) -> Result<Option<serde_json::Value>, Error>;
    /// The time now, in ms since the epoch.
    fn now(&self) -> i64;
    /// Whether the branches of a `Task` call that another call's branch makes have positions of
    /// their own in it. In a run that an older build started, they had those of other branches.
    fn nests(&self) -> bool {
        true
    }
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

/// Effects that open a secret or hand back one the program holds, and change nothing. They give
/// it again when a workflow runs again, so its journal keeps no copy.
const OPENS: [&str; 4] = ["Secrets.get", "Seal.open", "declassify", "asPublic"];

/// What the result at a position is sealed for (the context of `Seal`).
fn sealed_for(j: &dyn Journal, pos: &str) -> Value {
    Value::text(format!("shadowlang-workflow\n{}\n{pos}", j.run()))
}

/// The value of a declared signal. It is known by its name and the hash of its declaration, which
/// holds the type of what is sent with it. So where another version of the code declares `approved`
/// with another type, that is another signal, and a wait never gets what it is not typed for.
pub(crate) fn signal_value(name: &str, h: &str) -> Value {
    Value::ctor("Signal", vec![Value::text(format!("{name}.{h}"))])
}

/// What a signal is known by.
pub fn signal_id(v: &Value) -> Option<&str> {
    match v {
        Value::Ctor(c) if &*c.c == "Signal" => c.a.first()?.as_str(),
        _ => None,
    }
}

/// The two parts of what a signal is known by: its name, as people read it, and its declaration.
pub fn signal_parts(id: &str) -> (&str, &str) {
    let (name, h) = id.rsplit_once('.').unwrap_or((id, ""));
    (plain_name(name), h)
}

/// The signals that a workflow can wait for: those that its code names, or the code it calls. A
/// signal can't be in the data that it is given.
pub fn signals_of(defs: &dyn Defs, workflow: &str) -> Result<BTreeSet<String>, Error> {
    let mut out = BTreeSet::new();
    each_reached(defs, [workflow], &mut |_, d| {
        let mut named = BTreeSet::new();
        if let Some(t) = d.as_term() {
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::Signal { h } = &e.k {
                    named.insert(h.clone());
                }
            });
        }
        for h in named {
            if let Def::Type(t) = &*defs.get(&h)? {
                out.extend(signal_id(&signal_value(&t.name, &h)).map(str::to_string));
            }
        }
        Ok(())
    })?;
    Ok(out)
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
        if let Some(r) = had.as_ref().and_then(|e| self.answer(j, &pos, e)) {
            return r;
        }
        let key = format!("{}:{pos}", j.run());
        let keyed = (op == "Http.send").then_some(key.as_str());
        let r = live(args, keyed);
        let mut e = Entry { op: op.into(), attempt: j.attempt(), ..Default::default() };
        match &r {
            Ok(_) if OPENS.contains(&op) => e.again = true,
            Ok(v) => {
                writable(v, "an effect's result")?;
                let js = to_json(v);
                if js.to_string().len() > MAX_RESULT {
                    return fail(
                        "runtime",
                        format!("{op} gave a result larger than {MAX_RESULT} bytes, more than a workflow's journal keeps; keep it in a table and pass its key"),
                    );
                }
                if v.holds_secret() {
                    e.sealed = Some(self.seal(j, &pos, op, &js)?);
                } else {
                    e.ok = Some(js);
                }
            }
            // A stop or a suspension of a branch is not the effect's answer.
            Err(Ctl::Err(err)) if err.code == crate::task::STOPPED || err.code == SUSPENDED => return r,
            Err(Ctl::Err(err)) => e.err = Some((err.code.clone(), err.message())),
            Err(_) => return r,
        }
        if had.as_ref() == Some(&e) {
            return r;
        }
        let stood = j.put(&pos, e.clone(), had.is_some()).map_err(Ctl::Err)?;
        if stood == e {
            return r;
        }
        // Another server ran this position first: its answer stands.
        self.answer(j, &pos, &stood).unwrap_or(r)
    }

    /// What an entry says its effect gave. None if the effect has to be performed (again).
    fn answer(&self, j: &dyn Journal, pos: &str, e: &Entry) -> Option<R<Value>> {
        let read = |js: &serde_json::Value| from_json(js).map_err(|m| Ctl::Err(rt_error(REPLAY, format!("a journaled result does not read back: {m}"))));
        match e {
            Entry { again: true, .. } => None,
            Entry { ok: Some(js), .. } => Some(read(js)),
            Entry { sealed: Some(text), .. } => Some(self.unseal(j, pos, text).and_then(|js| read(&js))),
            Entry { err: Some((code, msg)), attempt, .. } if *attempt >= j.attempt() => Some(Err(Ctl::Err(rt_error(code, msg.clone())))),
            _ => None,
        }
    }

    /// The JSON of a result that holds a secret, as a journal keeps it: only this run opens it, at
    /// this position.
    fn seal(&self, j: &dyn Journal, pos: &str, op: &str, js: &serde_json::Value) -> R<String> {
        let secret = Value::Secret(Arc::new(Value::text(js.to_string())));
        match self.handler().perform("Seal.seal", &[sealed_for(j, pos), secret]) {
            Ok(v) => Ok(v.as_str().unwrap_or_default().to_string()),
            Err(e) => fail(&e.code, format!("{op} gave a secret, which a workflow's journal keeps only sealed. {}", e.message())),
        }
    }

    fn unseal(&self, j: &dyn Journal, pos: &str, text: &str) -> R<serde_json::Value> {
        let opened = self.handler().perform("Seal.open", &[sealed_for(j, pos), Value::text(text)])?;
        let js = match &opened {
            Value::Ctor(c) => match c.a.first() {
                Some(Value::Secret(v)) => v.as_str().and_then(|s| nested::from_str(s).ok()),
                _ => None,
            },
            _ => None,
        };
        js.map_or_else(|| fail(REPLAY, format!("the secret this workflow's effect {pos} gave no longer opens: is the server's master key another one?")), Ok)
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
                let Some(signal) = args.first().and_then(signal_id).map(str::to_string) else { return fail("runtime", "Durable.wait takes a signal") };
                let pos = self.next_position();
                let e = match self.journaled(j, &pos, name)? {
                    Some(e) => e,
                    None => {
                        let until = j.now() + ms(args.get(1))?;
                        let e = Entry { op: name.into(), until: Some(until), signal: Some(signal.clone()), attempt: j.attempt(), ..Default::default() };
                        j.put(&pos, e, false).map_err(Ctl::Err)?
                    }
                };
                if let Some(ok) = &e.ok {
                    return from_json(ok).map_err(|m| Ctl::Err(rt_error(REPLAY, m)));
                }
                // While this one reads a send, another branch may take it.
                let (index, got) = loop {
                    let n = j.next_index(&signal);
                    let got = j.signal(&signal, n).map_err(Ctl::Err)?;
                    if j.next_index(&signal) == n {
                        break (n, got);
                    }
                };
                let answer = match got {
                    Some(v) => Some((json!({ "$": "ctor", "c": "Some", "a": [v] }), Some(index))),
                    None if j.now() >= e.until.unwrap_or(0) => Some((json!({ "$": "ctor", "c": "None", "a": [] }), None)),
                    None => None,
                };
                match answer {
                    Some((a, index)) => {
                        let done = Entry { ok: Some(a.clone()), index, ..e };
                        j.put(&pos, done, true).map_err(Ctl::Err)?;
                        from_json(&a).map_err(|m| Ctl::Err(rt_error(REPLAY, m)))
                    }
                    None => Err(Ctl::Err(suspend_error(&Suspended { until: e.until, waits: vec![(signal, index)] }))),
                }
            }
            _ => fail("runtime", format!("unknown builtin {name}")),
        }
    }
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
    }

    #[test]
    fn an_entry_reads_back_as_it_was_written() {
        let op = String::from("Db.put");
        let done = Entry { op: op.clone(), ok: Some(json!(null)), attempt: 1, ..Default::default() };
        for e in [
            done.clone(),
            Entry { op: op.clone(), attempt: 1, ..Default::default() },
            Entry { op: op.clone(), ok: Some(json!({"$": "ctor", "c": "Some", "a": [null]})), ..Default::default() },
            Entry { op: op.clone(), err: Some(("store".into(), "away".into())), attempt: 2, ..Default::default() },
            Entry { op, inside: Some([("#1".to_string(), done)].into()), ..Default::default() },
        ] {
            let text = serde_json::to_string(&e).unwrap();
            assert_eq!(serde_json::from_str::<Entry>(&text).unwrap(), e, "{text}");
        }
    }
}
