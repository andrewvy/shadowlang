//! Is the code that a change would bring what it says it is?
//!
//! What people are shown of a change is read from what is stored: signatures, labels, who signed a
//! library. What makes all that true was checked where the code was saved, on the computer of
//! whoever saved it, and whoever may write to the store can put something else there. So before
//! people approve a change, the code it brings is held against its own text, and the libraries it
//! brings against their signed releases.

use crate::Result;
use crate::env::{behind, get_json};
use crate::limits;
use crate::records::{Entries, EnvRecord, Unconfirmed};
use crate::review::unconfirmed_lines;
use crate::secrets::{env_public_key, key_fingerprint, refs_of};
use crate::trust::Trust;
use indexmap::IndexSet;
use serde_json::Value;
use shadow_codebase::{Codebase, NsMap, libs_of, printable};
use shadow_core::ast::Def;
use shadow_core::text;
use shadow_lang::typecheck::list;
use std::collections::HashSet;

/// What people approve along with a rule for an environment that had none, as far as the rule
/// doesn't say it: what that may do by now, which anybody could change until then, and code that it
/// serves and that may not do what it says. A line each.
pub async fn approved_with(cb: &mut Codebase, log: &Trust, entry: &Value) -> Result<Vec<String>> {
    let rule = entry.get("op").and_then(Value::as_str) == Some("env") && entry.get("rule").is_some_and(Value::is_object);
    let Some(env) = entry.get("env").and_then(Value::as_str).filter(|env| rule && log.rule(env).is_none()) else { return Ok(vec![]) };
    let Some((rec, _)) = get_json::<EnvRecord>(cb, &format!("refs/env/{env}")).await? else { return Ok(vec![]) };
    let mut out = given(&rec);
    if let Some(ns) = &rec.ns {
        let ns = cb.get_ns(ns).await?;
        cb.load_ns(&ns).await?;
        let mut serves = rec.entries.clone();
        serves.extend(rec.jobs.iter().flatten().filter_map(|(queued, runs)| Some((queued.clone(), runs.clone()?))));
        let doubts = unconfirmed(cb, (&NsMap::new(), &Entries::new()), (&ns, &serves)).await?;
        out.extend(unconfirmed_lines(&doubts, "Not confirmed: "));
    }
    Ok(out.iter().map(|l| text::line(l)).collect())
}

/// What an environment may do and was given, in words.
fn given(rec: &EnvRecord) -> Vec<String> {
    const SHOWN: usize = 20;
    let (env, config) = (&rec.env, &rec.config);
    let mut out = vec![];
    if !config.grants.is_empty() {
        out.push(format!("{env} may use {}.", list(&config.grants)));
    }
    if !config.policy.require_tests {
        out.push(format!("Failing tests don't keep a version out of {env}."));
    }
    if !config.policy.block_holes {
        out.push(format!("Holes in the code don't keep a version out of {env}."));
    }
    out.extend(limits::told(config).map(|limits| format!("In {env}, {limits}.")));
    if let Some(key) = env_public_key(rec) {
        out.push(format!("Its secrets are sealed to the key {}.", key_fingerprint(&key)));
    }
    let secrets = refs_of(rec).into_iter().map(|(n, x)| format!("Its secret {} may go to {}.", printable(&n), list(&x.allowed)));
    let settings = config.extra.get("settings").and_then(Value::as_object).into_iter().flatten().map(|(n, v)| format!("Its setting {} is {v}.", printable(n)));
    let named: Vec<String> = secrets.chain(settings).collect();
    let more = named.len().saturating_sub(SHOWN);
    out.extend(named.into_iter().take(SHOWN));
    out.extend((more > 0).then(|| format!("It has {more} more secrets and settings.")));
    out
}

/// What `does` reaches in the version `ns`, that `did` does not reach in the version before it
/// (`was`), and that can't be confirmed.
pub(crate) async fn unconfirmed(cb: &mut Codebase, (was, did): (&NsMap, &Entries), (ns, does): (&NsMap, &Entries)) -> Result<Vec<Unconfirmed>> {
    let (mut known, now) = (cb.reached(did.values()).await?, cb.reached(does.values()).await?);
    // A library is there for what the code uses of it.
    let pins = |ns: &NsMap, reached: &IndexSet<String>| -> IndexSet<String> {
        let used = libs_of(ns, cb).into_iter().filter(|(_, l)| l.exports.values().any(|h| reached.contains(h)));
        used.filter_map(|(alias, _)| ns.get(&alias).cloned()).collect()
    };
    let pins: IndexSet<String> = pins(ns, &now).difference(&pins(was, &known)).cloned().collect();
    // What a promote makes itself has no name.
    let named: HashSet<&String> = ns.values().collect();
    known.extend(does.values().filter(|h| !named.contains(h) && cb.try_def(h).is_some_and(|d| behind(cb, &d).is_some())).cloned());
    doubtful(cb, ns, &pins, now, &known).await
}

/// What `ns` has that a branch with the names `was` does not have, and that can't be confirmed.
pub(crate) async fn unconfirmed_names(cb: &mut Codebase, was: &NsMap, ns: &NsMap) -> Result<Vec<Unconfirmed>> {
    cb.load_ns(ns).await?;
    let known: IndexSet<String> = was.values().cloned().collect();
    let new = ns.values().filter(|h| !known.contains(*h)).cloned();
    let (pins, code): (IndexSet<String>, IndexSet<String>) = new.partition(|h| cb.try_def(h).is_some_and(|d| matches!(*d, Def::Lib(_))));
    let reached = cb.reached(code).await?;
    doubtful(cb, ns, &pins, reached, &known).await
}

/// Those of these libraries of `ns`, and of the definitions reached there that are not `known`,
/// that can't be confirmed. All that a library's code reaches is the library's.
async fn doubtful(cb: &mut Codebase, ns: &NsMap, pins: &IndexSet<String>, reached: IndexSet<String>, known: &IndexSet<String>) -> Result<Vec<Unconfirmed>> {
    let pins: Vec<(&String, &String)> = ns.iter().filter(|(_, h)| pins.contains(*h)).collect();
    let hashes: Vec<String> = pins.iter().map(|(_, h)| h.to_string()).collect();
    let mut out = vec![];
    for ((alias, h), wrong) in pins.iter().zip(cb.wrong_pins(&hashes).await?) {
        if let (Some(why), Def::Lib(l)) = (wrong, &*cb.get_def(h).await?) {
            let (name, says) = (printable(alias), printable(&format!("{} {}", l.name, l.version)));
            out.push(Unconfirmed { why: format!("the library `{name}` may not be {says}: {why}"), name });
        }
    }
    let used: Vec<String> = libs_of(ns, cb).values().flat_map(|l| l.exports.values()).filter(|h| reached.contains(*h)).cloned().collect();
    let theirs = cb.reached(used).await?;
    let own: IndexSet<String> = reached.into_iter().filter(|h| !known.contains(h) && !theirs.contains(h)).collect();
    out.extend(cb.unread(ns, &own).await?.into_iter().map(|m| Unconfirmed { name: printable(&m.name), why: m.to_string() }));
    Ok(out)
}
