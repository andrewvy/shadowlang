//! The servers that run a project's environments. Each says what it serves whenever it reads its
//! environment's record, about once a second (`shadow_store::http::SERVING`). That is only
//! remembered here, in memory: a server that stops asking is off the list soon after, and when
//! this service starts again they are all back on it within seconds.

use serde_json::{Value, json};
use shadow_runtime::netguard::is_public;
use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// How long after it last asked a server still counts as running.
const GONE: Duration = Duration::from_secs(30);
/// How long one is quiet that ended: the others of its machine go on asking every second.
const QUIET: Duration = Duration::from_secs(5);
/// Most that are remembered for an environment.
const MOST: usize = 100;
/// The longest that a server may say.
const LONGEST: usize = 1024;

/// The address a request came from, as the program in front of this service knows it.
#[derive(Clone, Copy)]
pub(crate) struct CameFrom(pub IpAddr);

/// The principal of its token, its machine and its address: one that starts again is the same server.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    by: String,
    host: String,
    at: Option<String>,
}

struct Seen {
    when: Instant,
    /// Whether it said anything: a `shadow` from before servers did only asks.
    says: bool,
    shown: Value,
}

#[derive(Default)]
pub(crate) struct Servers(Mutex<HashMap<String, BTreeMap<Key, Seen>>>);

impl Servers {
    /// `by`, a token's principal, read the record of `env`, and `said` this of itself.
    pub fn note(&self, env: &str, by: &str, said: Option<&str>, from: Option<&CameFrom>) {
        let name = by.split_once(':').map_or(by, |(_, name)| name);
        let read = match said {
            Some(said) => read(by, name, said, from),
            None => by.starts_with("runtime:").then(|| (Key { by: by.into(), host: String::new(), at: None }, json!({ "name": name, "by": by }))),
        };
        let Some((key, shown)) = read else { return };
        let says = said.is_some();
        let mut all = self.0.lock().unwrap();
        let here = all.entry(env.to_string()).or_default();
        here.retain(|k, seen| {
            // The same one, from before it said anything, or before it started again: then it has no
            // address yet, or another one than the one that is quiet now.
            let again = k.host == key.host && k.at != key.at && (k.at.is_none() || key.at.is_none() || seen.when.elapsed() > QUIET);
            let before = says && k.by == key.by && (!seen.says || again);
            seen.when.elapsed() < GONE && !before
        });
        // Someone uses the token of a server for a command.
        let beside = !says && here.iter().any(|(k, seen)| k.by == by && seen.says);
        if !beside && (here.len() < MOST || here.contains_key(&key)) {
            here.insert(key, Seen { when: Instant::now(), says, shown });
        }
    }

    /// The servers that run `env` now.
    pub fn of(&self, env: &str) -> Vec<Value> {
        let all = self.0.lock().unwrap();
        all.get(env).into_iter().flat_map(|here| here.values()).filter(|s| s.when.elapsed() < GONE).map(|s| s.shown.clone()).collect()
    }
}

/// What a server says of itself, as people get to see it: only what it can be.
fn read(by: &str, name: &str, said: &str, from: Option<&CameFrom>) -> Option<(Key, Value)> {
    let v: Value = serde_json::from_str(said).ok().filter(|_| said.len() <= LONGEST)?;
    let word =
        |k: &str, more: &[u8]| v[k].as_str().filter(|s| (1..=128).contains(&s.len()) && s.bytes().all(|c| c.is_ascii_alphanumeric() || more.contains(&c)));
    let host = word("host", b"_.-")?;
    let mut at = v["at"].as_str().and_then(|a| url::Url::parse(a).ok()).filter(|u| matches!(u.scheme(), "http" | "https") && u.has_host());
    // It only knows its port, not the address that others reach it at: the one it came from.
    if let Some(u) = at.as_mut().filter(|u| u.host_str() == Some("*")) {
        let known = from.filter(|f| is_public(f.0)).is_some_and(|f| u.set_ip_host(f.0).is_ok());
        at = at.filter(|_| known);
    }
    let at = at.map(|u| u.as_str().trim_end_matches('/').to_string());
    let stays = v["stays"].as_str().filter(|s| ["update", "tables", "secrets"].contains(s));
    // Its own words, on one line.
    let why = v["why"].as_str().filter(|w| stays.is_some() && !w.contains(char::is_control));
    let (ns, seq) = (word("ns", b"_"), v["seq"].as_u64());
    let mut shown = json!({ "name": name, "by": by, "host": host, "ns": ns, "seq": seq, "at": at, "shared": v["shared"] == true, "newest": v["newest"].as_u64(), "stays": stays });
    if let Some(why) = why {
        shown["why"] = json!(why);
    }
    Some((Key { by: by.into(), host: host.into(), at }, shown))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_server_is_listed_once_with_only_what_it_can_be() {
        let all = Servers::default();
        let web1 = "runtime:web1";
        // One from before servers said anything only has its token's name.
        all.note("prod", web1, None, None);
        assert_eq!(all.of("prod"), [json!({ "name": "web1", "by": web1 })]);
        let says = |at: Value| json!({ "host": "vm", "ns": "sh2_ab", "seq": 7, "at": at, "shared": true, "newest": 8 }).to_string();
        let say = |at: Value| all.note("prod", web1, Some(&says(at)), None);
        say(json!(null));
        say(json!("http://203.0.113.7:8080/"));
        all.note("prod", web1, None, None);
        let at = "http://203.0.113.7:8080";
        let one = json!({ "name": "web1", "by": web1, "host": "vm", "ns": "sh2_ab", "seq": 7, "at": at, "shared": true, "newest": 8, "stays": null });
        assert_eq!(all.of("prod"), [one]);
        assert!(all.of("dev").is_empty());
        // It starts again, and has no address until it listens.
        say(json!(null));
        assert_eq!(all.of("prod").iter().map(|s| s["at"].clone()).collect::<Vec<_>>(), [json!(null)]);

        // Two on one machine are two, until one of them is quiet: it started again with a new address.
        let ports = |ports: &[u16]| {
            for p in ports {
                say(json!(format!("http://203.0.113.7:{p}")));
            }
            all.of("prod").iter().map(|s| s["at"].as_str().unwrap().rsplit(':').next().unwrap().parse().unwrap()).collect::<Vec<u16>>()
        };
        assert_eq!(ports(&[8081, 8082]), [8081, 8082]);
        all.0.lock().unwrap().get_mut("prod").unwrap().values_mut().for_each(|seen| seen.when -= QUIET);
        assert_eq!(ports(&[8082]), [8082]);

        // One behind a translation of addresses is where its requests come from, if that is known.
        for (env, from, at) in [("a", None, None), ("b", Some("10.0.0.7"), None), ("c", Some("1.2.3.4"), Some("http://1.2.3.4:8080"))] {
            all.note(env, web1, Some(&says(json!("http://*:8080"))), from.map(|ip: &str| CameFrom(ip.parse().unwrap())).as_ref());
            assert_eq!(all.of(env)[0]["at"], json!(at));
        }

        // A person who looks at an environment isn't a server of it, and neither a script for an
        // address nor a made-up reason gets to a page.
        all.note("dev", "human:morgan", None, None);
        all.note("dev", "agent:x", Some(r#"{"host": "a", "ns": "<b>", "seq": "<b>", "at": "javascript:alert(1)", "newest": -1, "stays": "because"}"#), None);
        let x = json!({ "name": "x", "by": "agent:x", "host": "a", "ns": null, "seq": null, "at": null, "shared": false, "newest": null, "stays": null });
        assert_eq!(all.of("dev"), [x]);
        // It can say more about what keeps it, in words that a terminal can show.
        for (why, there) in [("table notes: 2 rows are alike", true), ("\u{1b}[2Jgone", false)] {
            all.note("beta", web1, Some(&json!({ "host": "a", "stays": "tables", "why": why }).to_string()), None);
            assert_eq!(all.of("beta")[0].get("why"), there.then_some(&json!(why)));
        }
        for no in ["", "web1", r#"{"host": "<b>"}"#, r#"{"ns": "sh2_ab"}"#, &format!(r#"{{"host": "a", "x": "{}"}}"#, "x".repeat(LONGEST))] {
            all.note("live", web1, Some(no), None);
        }
        assert!(all.of("live").is_empty());
    }
}
