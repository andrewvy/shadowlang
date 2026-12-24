//! How many steps the code of an environment may take, where somebody set that (`shadow env set
//! live --request-steps 50000000`). A step is the same work on every machine, so this is part of
//! the environment's record: every server stops a run at the same point, and who approves what the
//! environment does sees it.

use crate::records::EnvConfig;
use crate::{Result, err};
use serde_json::{Map, Value};
use shadow_core::text::grouped;
use shadow_runtime::eval::{BACKGROUND_FUEL, DEFAULT_FUEL};
use std::sync::Arc;

/// What a configuration calls them.
pub const KEY: &str = "limits";

/// Less stops nearly every page, and more is a day of work.
const LEAST: i64 = 1_000_000;
const MOST: i64 = 1_000_000_000_000;

/// Whose steps are counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Of {
    /// A request, or one message of a socket or a live view.
    Request,
    /// A job, a scheduled run, a workflow each time that it goes on, or the making of a recipe.
    Job,
}

pub const ALL: [Of; 2] = [Of::Request, Of::Job];

impl Of {
    fn key(self) -> &'static str {
        match self {
            Of::Request => "requestSteps",
            Of::Job => "jobSteps",
        }
    }

    /// The flag of `shadow env set` and `shadow env create` that sets it.
    pub fn flag(self) -> &'static str {
        match self {
            Of::Request => "request-steps",
            Of::Job => "job-steps",
        }
    }

    /// The steps it has where nobody set another number.
    fn default(self) -> i64 {
        match self {
            Of::Request => DEFAULT_FUEL,
            Of::Job => BACKGROUND_FUEL,
        }
    }

    fn one(self) -> &'static str {
        match self {
            Of::Request => "a request",
            Of::Job => "a job",
        }
    }

    /// "requests to prod", "jobs of prod".
    pub(crate) fn all(self, env: &str) -> String {
        match self {
            Of::Request => format!("requests to {env}"),
            Of::Job => format!("jobs of {env}"),
        }
    }
}

/// The steps that somebody set for `of`, in what a configuration has under [`KEY`]. A record has the same hash
/// whether it says `50000000`, `5e7` or `50000000.0`, so each of them is that number.
fn set(limits: Option<&Value>, of: Of) -> Option<i64> {
    let n = limits?.get(of.key())?;
    n.as_i64().or_else(|| n.as_f64().filter(|n| n.fract() == 0.0 && n.abs() <= MOST as f64).map(|n| n as i64))
}

/// How many steps `of` may take in an environment that is set up like this.
pub fn steps(config: &EnvConfig, of: Of) -> i64 {
    set(config.extra.get(KEY), of).unwrap_or(of.default())
}

/// The limits of this configuration, as another environment can have them.
pub fn alone(config: &EnvConfig) -> Map<String, Value> {
    config.extra.iter().filter(|(k, _)| *k == KEY).map(|(k, v)| (k.clone(), v.clone())).collect()
}

/// The command that sets how many steps `of` may take in `env`, for whoever needs more.
pub fn command(env: &str, of: Of) -> Arc<str> {
    format!("shadow env set {env} --{}", of.flag()).into()
}

/// The steps that a flag asks for: None for `default`.
pub fn asked(of: Of, says: &str) -> Result<Option<i64>> {
    if says == "default" {
        return Ok(None);
    }
    let digits: String = says.chars().filter(|c| !matches!(c, '_' | ',')).collect();
    match digits.parse() {
        Ok(n) if (LEAST..=MOST).contains(&n) => Ok(Some(n)),
        _ => {
            let (flag, one, default) = (of.flag(), of.one(), grouped(of.default()));
            Err(err(
                "usage",
                format!("--{flag} takes a number of steps from {} to {}, or `default`: {one} may take {default} then", grouped(LEAST), grouped(MOST)),
            ))
        }
    }
}

/// What the configuration `extra` has under [`KEY`] once these are set. Null for nothing.
pub fn with(extra: &Map<String, Value>, set: &[(Of, Option<i64>)]) -> Value {
    let mut limits = extra.get(KEY).and_then(Value::as_object).cloned().unwrap_or_default();
    for (of, n) in set {
        match n {
            Some(n) => _ = limits.insert(of.key().into(), (*n).into()),
            None => _ = limits.shift_remove(of.key()),
        }
    }
    if limits.is_empty() { Value::Null } else { limits.into() }
}

/// Refuse what an environment can't have under [`KEY`].
pub(crate) fn check(limits: &Value) -> Result<()> {
    let known = || ALL.map(Of::key).join(" and ");
    let Some(limits) = limits.as_object().filter(|m| !m.is_empty()) else {
        return Err(err("usage", format!("{KEY} is an object with {}, or null", known())));
    };
    for (k, n) in limits {
        if !ALL.iter().any(|of| of.key() == k) {
            return Err(err("usage", format!("{KEY} has no {k:?}, only {}", known())));
        }
        if !n.as_i64().is_some_and(|n| (LEAST..=MOST).contains(&n)) {
            return Err(err("usage", format!("{KEY}.{k} is a number of steps from {} to {}", grouped(LEAST), grouped(MOST))));
        }
    }
    Ok(())
}

/// The first of these limits that this version doesn't know.
pub(crate) fn unknown(limits: &Value) -> Option<&str> {
    limits.as_object()?.keys().map(String::as_str).find(|k| !ALL.iter().any(|of| of.key() == *k))
}

/// The limits that are set, in words: "a request may take 50,000,000 steps, a job 2,000,000,000".
pub fn told(config: &EnvConfig) -> Option<String> {
    let mut said: Option<String> = None;
    for of in ALL {
        let Some(n) = set(config.extra.get(KEY), of) else { continue };
        let (one, n) = (of.one(), grouped(n));
        said = Some(said.map_or_else(|| format!("{one} may take {n} steps"), |said| format!("{said}, {one} {n}")));
    }
    said
}

/// A limit by what a configuration calls it: "how many steps a request may take".
pub(crate) fn called(key: &str) -> String {
    let of = ALL.into_iter().find(|of| of.key() == key);
    of.map_or_else(|| format!("the limit {key}"), |of| format!("how many steps {} may take", of.one()))
}

/// The limits that differ, and what each is and was: None is the default.
fn differing(before: &Value, after: &Value) -> impl Iterator<Item = (Of, Option<i64>, Option<i64>)> {
    let of = |limits: &Value| ALL.map(|of| set(Some(limits), of));
    let (was, is) = (of(before), of(after));
    ALL.into_iter().zip(is.into_iter().zip(was)).map(|(of, (is, was))| (of, is, was)).filter(|(_, is, was)| is != was)
}

/// What a change of limits does, a line for each: "a request may take 50,000,000 steps (was
/// 20,000,000, the default)".
pub fn changes(before: &Value, after: &Value) -> Vec<String> {
    let line = |(of, is, was): (Of, Option<i64>, Option<i64>)| {
        let [is, was] = [(is, " steps"), (was, "")].map(|(n, steps)| match n {
            Some(n) => format!("{}{steps}", grouped(n)),
            None => format!("{}{steps}, the default", grouped(of.default())),
        });
        format!("{} may take {is} (was {was})", of.one())
    };
    differing(before, after).map(line).collect()
}

/// The same in the words of a title: "Let requests to prod take 50,000,000 steps".
pub(crate) fn title(env: &str, before: &Value, after: &Value) -> Option<String> {
    let all: Vec<_> = differing(before, after).collect();
    match all[..] {
        [] => None,
        [(of, is, _)] => Some(format!("Let {} take {} steps", of.all(env), grouped(is.unwrap_or(of.default())))),
        _ => Some(format!("Change how many steps {env} may take")),
    }
}
