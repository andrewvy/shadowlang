//! What a version changes of what the server applies to routes whatever their code does: which other sites their pages
//! show pictures from (`Router.images`), whose pages may call them (`Router.cors`), and how large a body they read
//! (`Router.limit`).

use crate::records::{Entries, RouteSettingsMap};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use shadow_lang::typecheck::list;
use shadow_runtime::router::{CorsPolicy, RouteSettings, bytes_text};
use std::cmp::Reverse;
use std::ops::Not;

/// Something that routes are set to from now on, or were until now.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct SettingsChange {
    /// `pictures from https://images.example`, `bodies up to 8 MiB`.
    pub what: String,
    /// They no longer are.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub gone: bool,
    /// It lets data go to other sites, or lets those call the routes, that couldn't before.
    #[serde(default, skip_serializing_if = "Not::not")]
    pub wider: bool,
    /// The routes, by their keys.
    pub routes: Vec<String>,
}

/// What `next` sets for its entry points and the version served now doesn't, and what that one set and `next` doesn't.
/// What matters most comes first.
pub fn changes(now: (&Entries, Option<&RouteSettingsMap>), next: (&Entries, Option<&RouteSettingsMap>)) -> Vec<SettingsChange> {
    let of = |all: Option<&RouteSettingsMap>, route: &str| all.and_then(|m| m.get(route)).cloned().unwrap_or_default();
    let mut found: IndexMap<Change, Vec<String>> = IndexMap::new();
    for route in next.0.keys() {
        for change in between(&of(now.1, route), &of(next.1, route)) {
            // A new route is told of itself, with all that it is set to.
            if now.0.contains_key(route) || matches!(change, Change::Wider(_)) {
                found.entry(change).or_default().push(route.clone());
            }
        }
    }
    let mut out: Vec<SettingsChange> = found
        .into_iter()
        .map(|(change, routes)| {
            let (gone, wider) = (matches!(change, Change::Gone(_)), matches!(change, Change::Wider(_)));
            let (Change::Wider(what) | Change::Other(what) | Change::Gone(what)) = change;
            SettingsChange { what, gone, wider, routes }
        })
        .collect();
    out.sort_by_key(|x| (Reverse(x.wider), x.gone));
    out
}

#[derive(PartialEq, Eq, Hash)]
enum Change {
    Wider(String),
    Other(String),
    Gone(String),
}

fn between(was: &RouteSettings, is: &RouteSettings) -> Vec<Change> {
    let mut out = pictures(&was.images, &is.images);
    out.extend(calls(was.cors.as_ref(), is.cors.as_ref()));
    out.extend(match (was.body, is.body) {
        (was, Some(is)) if was != Some(is) => Some(Change::Other(format!("bodies up to {}", bytes_text(is)))),
        (Some(was), None) => Some(Change::Gone(format!("bodies up to {}", bytes_text(was)))),
        _ => None,
    });
    out
}

fn pictures(was: &[String], is: &[String]) -> Vec<Change> {
    let not_in = |some: &[String], all: &[String]| some.iter().filter(|s| !all.iter().any(|a| covers(a, s))).cloned().collect::<Vec<_>>();
    let (new, gone) = (not_in(is, was), not_in(was, is));
    let mut out = vec![];
    if !new.is_empty() {
        out.push(Change::Wider(format!("pictures from {}", sites(&new))));
    }
    if !gone.is_empty() {
        // Some of those that a wider one let in before may stay.
        let stay = is.iter().any(|s| gone.iter().any(|g| covers(g, s)));
        out.push(if stay { Change::Other(format!("pictures only from {}", sites(is))) } else { Change::Gone(format!("pictures from {}", sites(&gone))) });
    }
    out
}

/// Whether a page that may show the pictures of `named` may show those of `site`.
fn covers(named: &str, site: &str) -> bool {
    let below = |(scheme, domain): (&str, &str)| site.strip_prefix(scheme).is_some_and(|s| s.starts_with("://") && s.ends_with(&format!(".{domain}")));
    named == "*" || named == site || named.split_once("://*.").is_some_and(below)
}

/// Which pages may call a route from the browser, and how, as far as that is new; and which no longer may.
fn calls(was: Option<&CorsPolicy>, is: Option<&CorsPolicy>) -> Vec<Change> {
    let mut out = vec![];
    if let Some(is) = is {
        let before = |origin: &str| was.filter(|w| w.allows(origin));
        let more = |w: &CorsPolicy| {
            is.methods.iter().any(|m| !w.methods.contains(m)) || is.headers.iter().any(|h| !w.headers.contains(h)) || is.credentials && !w.credentials
        };
        let same = |w: &CorsPolicy| !more(w) && w.methods.len() == is.methods.len() && w.headers.len() == is.headers.len() && w.credentials == is.credentials;
        let (wider, rest): (Vec<_>, Vec<_>) = is.origins.iter().cloned().partition(|o| before(o).is_none_or(more));
        let less: Vec<String> = rest.into_iter().filter(|o| before(o).is_some_and(|w| !same(w))).collect();
        let words = |of: &[String]| format!("calls by pages of {} ({})", sites(of), how(is));
        out.extend((!wider.is_empty()).then(|| Change::Wider(words(&wider))));
        out.extend((!less.is_empty()).then(|| Change::Other(words(&less))));
    }
    let kept = |origin: &String| is.is_some_and(|c| c.allows(origin));
    let gone: Vec<String> = was.iter().flat_map(|w| &w.origins).filter(|o| !kept(o)).cloned().collect();
    if !gone.is_empty() {
        // Any page could, and some still may.
        let stay = is.filter(|_| gone.iter().any(|o| o == "*"));
        out.push(match stay {
            Some(is) => Change::Other(format!("calls only by pages of {}", sites(&is.origins))),
            None => Change::Gone(format!("calls by pages of {}", sites(&gone))),
        });
    }
    out
}

/// `GET, POST; header x-token; with cookies`.
fn how(c: &CorsPolicy) -> String {
    let headers = (!c.headers.is_empty()).then(|| format!("{} {}", if c.headers.len() == 1 { "header" } else { "headers" }, c.headers.join(", ")));
    let cookies = c.credentials.then(|| "with cookies".to_string());
    [Some(c.methods.join(", ")), headers, cookies].into_iter().flatten().collect::<Vec<_>>().join("; ")
}

fn sites(of: &[String]) -> String {
    if of.iter().any(|s| s == "*") { "any site".into() } else { list(of) }
}
