//! What a change to an environment's configuration does, a line for each part of it.

use crate::secretcli::places;
use serde_json::Value;
use shadow_core::text::line;
use shadow_deploy::limits;
use shadow_deploy::look::Look;
use shadow_deploy::records::EnvConfig;
use shadow_deploy::secrets::refs_in;
use shadow_lang::typecheck::list;
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule::split_key;

pub fn between(look: &Look, was: &EnvConfig, is: &EnvConfig) -> Vec<String> {
    let only = |of: &[String], not: &[String]| of.iter().filter(|g| !not.contains(g)).map(|g| line(g)).collect::<Vec<_>>();
    let (more, less) = (only(&is.grants, &was.grants), only(&was.grants, &is.grants));
    let mut lines = vec![];
    if !more.is_empty() {
        lines.push(look.signed('+', &format!("may use {}", list(&more))));
    }
    if !less.is_empty() {
        lines.push(look.signed('-', &format!("may no longer use {}", list(&less))));
    }
    lines.extend(secrets(look, was, is));
    lines.extend(routes(look, was, is));
    let of = |c: &EnvConfig| c.extra.get(limits::KEY).cloned().unwrap_or(Value::Null);
    lines.extend(limits::changes(&of(was), &of(is)).iter().map(|l| look.signed('~', l)));
    lines
}

/// The secrets that came or went, those with a new value and those that may go elsewhere.
fn secrets(look: &Look, was: &EnvConfig, is: &EnvConfig) -> Vec<String> {
    let key = |c: &EnvConfig| c.extra.get("secretsKey").filter(|k| !k.is_null()).cloned();
    let (had, has) = (refs_in(&was.extra), refs_in(&is.extra));
    let another = key(was).is_some() && key(was) != key(is);
    let mut lines: Vec<String> = another.then(|| look.signed('!', "another key for its secrets: each has to be set again")).into_iter().collect();
    for (name, s) in &has {
        let to = places(&s.allowed);
        lines.extend(match had.get(name) {
            None => Some(look.signed('+', &format!("the secret {name}, {to}"))),
            Some(before) if before.hash != s.hash => Some(look.signed('~', &format!("a new value for {name}, {to}"))),
            Some(before) if before.allowed != s.allowed => {
                Some(look.signed('~', &format!("{name} is {to} {}", look.dim(&format!("(was {})", places(&before.allowed))))))
            }
            _ => None,
        });
    }
    lines.extend(had.keys().filter(|name| !has.contains_key(*name)).map(|name| look.signed('-', &format!("the secret {name}"))));
    lines
}

/// The routes, schedules and the router that came, went or answer with something else.
fn routes(look: &Look, was: &EnvConfig, is: &EnvConfig) -> Vec<String> {
    let mut lines = vec![];
    for (key, f) in &is.routes {
        let before = was.routes.get(key).map(|g| (key, g)).or_else(|| was.routes.iter().find(|(k, _)| same_schedule(k, key)));
        lines.extend(match before {
            None => Some(look.signed('+', &said(key, f))),
            Some((k, g)) if (k, g) != (key, f) => {
                let had = if k == key { line(g) } else { split_key(k).map(|(_, when)| line(when)).unwrap_or_default() };
                Some(look.signed('~', &format!("{} {}", said(key, f), look.dim(&format!("(was {had})")))))
            }
            _ => None,
        });
    }
    let gone = was.routes.iter().filter(|(k, _)| !is.routes.keys().any(|key| key == *k || same_schedule(k, key)));
    lines.extend(gone.map(|(k, f)| look.signed('-', &said(k, f))));
    lines
}

/// Whether two keys are for the schedule with one name, at whatever time each has it run.
fn same_schedule(a: &str, b: &str) -> bool {
    split_key(a).zip(split_key(b)).is_some_and(|((a, _), (b, _))| a == b)
}

/// `GET /hello  hello`, `the routes of app.router`, `nightly  daily at 03:00 UTC  reports.nightly`.
fn said(key: &str, f: &str) -> String {
    match split_key(key) {
        Some((name, when)) => format!("{}  {}  {}", line(name), line(when), line(f)),
        None if key == ROUTER => format!("the routes of {}", line(f)),
        None => format!("{}  {}", line(key), line(f)),
    }
}
