//! What people read about a change of version: its evidence, and the approval screen before
//! signing. Shared by the command line, the editor, the agent tools and the approval page.

use crate::data::{By, News, SentNews, TableNews};
use crate::env::Review;
use crate::jobs;
use crate::records::{DataUse, Evidence, Inside, LeftTable, LibraryChange, Lowered, Sent, Unconfirmed};
use crate::util::{count, handle, people};
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use shadow_core::ast::Label;
use shadow_core::short_hash;
use shadow_core::text::plain;
use shadow_lang::core::{sql_name, table_eff, table_library};
use shadow_runtime::router::ROUTER;
use shadow_runtime::rules::{OnDelete, listed};
use shadow_runtime::schedule;
use shadow_runtime::tablecheck::RuleChange;
use std::sync::LazyLock;

fn uniq(xs: impl IntoIterator<Item = String>) -> Vec<String> {
    let set: IndexSet<String> = xs.into_iter().collect();
    set.into_iter().collect()
}

/// What an environment serves under a key: `GET /`, `schedule sweep (every hour)`, `job welcome
/// (queued earlier)`. None for the function that a router's routes come from: they are there
/// themselves.
pub(crate) fn served(key: &str) -> Option<String> {
    match (schedule::split_key(key), jobs::name_of(key)) {
        (Some((name, when)), _) => Some(format!("schedule {name} ({when})")),
        (_, Some(name)) => Some(format!("job {name} (queued earlier)")),
        _ => (key != ROUTER).then(|| key.into()),
    }
}

/// The same where one entry is spoken of.
pub(crate) fn called(key: &str) -> String {
    served(key).unwrap_or_else(|| "the router".into())
}

/// One line about a library change, for evidence and the approval screen.
pub fn library_line(l: &LibraryChange) -> String {
    let what = match (&l.before, &l.after) {
        (b, None) => format!("{} {} removed", l.name, b.as_deref().unwrap_or("null")),
        (None, Some(a)) => format!("{} {a} added", l.name),
        (Some(b), Some(a)) if b == a => format!("{} {a}, allowance changed", l.name),
        (Some(b), Some(a)) => format!("{} {b} -> {a}", l.name),
    };
    let who = if l.publisher == "toolchain" {
        "built by the toolchain".to_string()
    } else {
        format!("signed by {}{}", l.publisher, if l.new_publisher { " (a publisher this environment has not served before)" } else { "" })
    };
    format!("{what}, {who}, may perform {{{}}}", l.allow.join(", "))
}

/// "table memos (kept as notes)": what a version calls a table, and the name it was made with
/// where that is another, which its rows are kept under and grants name it by.
fn table_words(made: &str, called: Option<&str>) -> String {
    match called.filter(|c| *c != made) {
        Some(c) => format!("table {c} (kept as {})", sql_name(made)),
        None => format!("table {made}"),
    }
}

/// The rules that a table gets and loses, `+unique on `email`, -index on `status` and `due``.
fn rule_words(t: &Value) -> Option<String> {
    let rules = t.get("rules").and_then(|r| Vec::<RuleChange>::deserialize(r).ok())?;
    let word = |r: &RuleChange| {
        let (mark, on) = (if r.gone { "-" } else { "+" }, listed(&r.fields, "`"));
        let Some(to) = &r.to else { return format!("{mark}{} on {on}", r.rule.name()) };
        let also = match to.on_delete {
            OnDelete::Refuse => "",
            OnDelete::Cascade => " (a delete there deletes the rows here)",
            OnDelete::Clear => " (a delete there empties the field here)",
        };
        format!("{mark}reference from {on} to {}{also}", to.table)
    };
    Some(rules.iter().map(word).collect::<Vec<_>>().join(", ")).filter(|words| !words.is_empty())
}

fn left_line(t: &LeftTable) -> String {
    format!("{} is not used any more; its rows stay in the database", table_words(&t.table, t.called.as_deref()))
}

pub(crate) fn lowered_line(x: &Lowered) -> String {
    let word = |l: Label| format!("{l:?}").to_lowercase();
    format!("{} is no longer {}{}", x.what, word(x.was), x.now.map(|l| format!(", only {}", word(l))).unwrap_or_default())
}

/// Why each part can't be confirmed, each after `mark`.
fn unconfirmed_lines(xs: &[Unconfirmed], mark: &str) -> Vec<String> {
    const SHOWN: usize = 20;
    let more = xs.len().saturating_sub(SHOWN);
    let lines = xs.iter().take(SHOWN).map(|x| format!("{mark}{}", x.why.replace('\n', "\n      ")));
    lines.chain((more > 0).then(|| format!("{mark}and {more} more"))).collect()
}

/// What a review begins with when some of what it shows can't be confirmed.
pub(crate) fn unconfirmed_part(xs: &[Unconfirmed]) -> Vec<String> {
    if xs.is_empty() {
        return vec![];
    }
    let mut out = vec!["NOT CONFIRMED: these may do something else than this review says".to_string()];
    out.extend(unconfirmed_lines(xs, "  ! "));
    out.push(String::new());
    out
}

fn inside_line(x: &Inside) -> String {
    format!("{} may now look inside the opaque type {}", shadow_lang::typecheck::list(&x.by), x.ty)
}

/// What code does with data, `reads members`, `answers with Member.email (personal)`, with a `+`
/// at what `was` doesn't have.
fn data_words(d: &DataUse, was: Option<&DataUse>) -> Vec<String> {
    let news = was.map(|w| d.beyond(w)).unwrap_or_default();
    let mark = |new: bool| if new { "+" } else { "" };
    let mut out = vec![];
    for (does, tables, new) in [("reads", &d.reads, &news.reads), ("writes", &d.writes, &news.writes)] {
        if !tables.is_empty() {
            let tables: Vec<String> = tables.iter().map(|t| format!("{}{t}", mark(new.contains(t)))).collect();
            out.push(format!("{does} {}", tables.join(", ")));
        }
    }
    let mut to: IndexMap<(&str, Option<&str>), Vec<&Sent>> = IndexMap::new();
    for s in &d.sends {
        to.entry((&s.to, s.reason.as_deref())).or_default().push(s);
    }
    for ((to, reason), sent) in to {
        let labelled = |label: Option<Label>| {
            let some = || sent.iter().filter(|s| s.label == label);
            let kind = label.map(|l| format!("{l:?} ").to_lowercase()).unwrap_or_default();
            let what = |s: &&Sent| format!("{}{}", mark(news.sends.contains(s)), s.what.clone().unwrap_or(format!("{kind}data")));
            let named = some().any(|s| s.what.is_some()) && label.is_some();
            some().next().map(|_| some().map(what).collect::<Vec<_>>().join(", ") + &if named { format!(" ({})", kind.trim()) } else { String::new() })
        };
        let what = [Some(Label::Secret), Some(Label::Personal), None].into_iter().filter_map(labelled).collect::<Vec<_>>().join(", ");
        out.push(match to {
            "response" => format!("answers with {what}"),
            "public" => format!("calls {what} public{}", reason.map(|r| format!(" (\"{r}\")")).unwrap_or_default()),
            to => format!("sends {what} to {to}"),
        });
    }
    out
}

/// What code does with data that it did not do before: `now writes bookings`.
pub fn data_news(now: &DataUse, was: Option<&DataUse>) -> Option<String> {
    let words = data_words(&was.map_or_else(|| now.clone(), |was| now.beyond(was)), None).join("; ");
    (!words.is_empty()).then(|| format!("{}{words}", if was.is_some() { "now " } else { "" }))
}

/// What some functions do with data that they did not do before, and which ones: a line each.
pub fn data_lines(news: &News) -> Vec<String> {
    let line = |what: String, by: &By| {
        let more = if by.more > 0 { format!(" and {} more", by.more) } else { String::new() };
        format!("{what}: {}{more}", by.by.iter().map(|x| called(x)).collect::<Vec<_>>().join(", "))
    };
    let tables = |does: &str, of: &[TableNews]| of.iter().map(|t| line(format!("{does} {}", t.table), &t.by)).collect::<Vec<_>>();
    let sent = |s: &SentNews| line(data_words(&DataUse { sends: vec![s.sent.clone()], ..DataUse::default() }, None).join(""), &s.by);
    let more = (news.more > 0).then(|| format!("and {} more", news.more));
    [tables("writes", &news.writes), news.sends.iter().map(sent).collect(), tables("reads", &news.reads), more.into_iter().collect()].concat()
}

/// Effects as an environment grants them, `Db<notes>`: a table by the name it was made with,
/// and what the new version calls it where that is another name. A library's goes by the
/// library's name.
fn effect_words(e: &Evidence, effects: &[String]) -> Vec<String> {
    let now = |x: &str| {
        let made = table_eff(x).filter(|made| table_library(made).is_none())?;
        e.tables.iter().flatten().find(|t| t["name"] == made)?["called"].as_str()
    };
    effects.iter().map(|x| now(x).map_or_else(|| x.clone(), |n| format!("{x} (the table `{n}`)"))).collect()
}

/// The approval screen: what can hurt first, the asker's own words last.
pub fn format_review(r: &Review) -> String {
    let e = &r.evidence;
    let q = &r.request;
    let short = |h: Option<&str>| h.map(short_hash).unwrap_or_else(|| "(nothing)".into());
    let mut out: Vec<String> = vec![];
    out.push(format!("{} {}: {} -> {}   request {}", q.kind.to_uppercase(), q.env, short(q.from.as_deref()), short(q.ns.as_deref()), q.id));
    out.push(format!("needs {}{}", count(q.needs.min, "human approval"), if q.needs.not_initiator { ", not only the person who asked" } else { "" }));
    out.push(String::new());
    out.extend(unconfirmed_part(&e.unconfirmed));
    out.push("What changes for the outside world".into());
    let widened: Vec<_> = e.effect_delta.iter().filter(|d| !d.added.is_empty()).collect();
    let table = |t: &Value| table_words(t["name"].as_str().unwrap_or_default(), t["called"].as_str());
    let back: Vec<String> = e.tables.iter().flatten().filter(|t| t["back"] == true).map(table).collect();
    let rules: Vec<String> = e.tables.iter().flatten().filter_map(|t| Some(format!("{}: {}", table(t), rule_words(t)?))).collect();
    if widened.is_empty()
        && e.irreversible.is_empty()
        && e.routes.is_none()
        && e.grants.is_none()
        && e.policy_change.is_none()
        && e.libraries.is_none()
        && e.config_change.is_none()
        && e.left.is_empty()
        && e.inside.is_empty()
        && e.lowered.is_empty()
        && back.is_empty()
        && rules.is_empty()
        && e.data.iter().all(|d| d.news().is_empty())
    {
        out.push("  nothing new: no new effects, routes or grants".into());
    }
    for d in widened {
        out.push(format!("  ! {} gains {{{}}}  (now {{{}}})", called(&d.route), effect_words(e, &d.added).join(", "), effect_words(e, &d.after).join(", ")));
    }
    if !e.irreversible.is_empty() {
        out.push(format!("  ! irreversible effects reachable: {}  (these cannot be undone by a rollback)", e.irreversible.join(", ")));
    }
    if let Some(rt) = &e.routes {
        // What runs in front of a router's handler, and the impl a value answers through, are
        // part of what changes.
        let lines = |keys: &[String], line: &dyn Fn(String, String) -> String| -> Vec<String> {
            let named = |x: &String| served(x).map(|s| if schedule::is_schedule_key(x) { s } else { format!("route {s}") });
            keys.iter().filter_map(|x| Some(line(named(x)?, e.route_note(x)))).collect()
        };
        out.extend(lines(&rt.added, &|x, note| format!("  + new {x}{note}")));
        out.extend(lines(&rt.changed, &|x, note| format!("  ~ {x} now runs different code{note}")));
        out.extend(lines(&rt.removed, &|x, _| format!("  - {x} goes away")));
    }
    if let Some(g) = &e.grants {
        if !g.added.is_empty() {
            out.push(format!("  ! grants added: {}", g.added.join(", ")));
        }
        if !g.removed.is_empty() {
            out.push(format!("  - grants removed: {}", g.removed.join(", ")));
        }
    }
    for d in &e.data {
        if let Some(does) = data_news(&d.now, d.was.as_ref()) {
            let news = d.news();
            out.push(format!("  {} {} {does}", if news.writes.is_empty() && news.sends.is_empty() { "~" } else { "!" }, called(&d.route)));
        }
    }
    for x in &e.lowered {
        out.push(format!("  ! {}", lowered_line(x)));
    }
    for x in &e.inside {
        out.push(format!("  ! {}", inside_line(x)));
    }
    for t in &back {
        out.push(format!("  ! {t} is used again, with the rows it held before"));
    }
    for t in &rules {
        out.push(format!("  ~ {t}"));
    }
    for t in &e.left {
        out.push(format!("  - {}", left_line(t)));
    }
    for l in e.libraries.iter().flatten() {
        out.push(format!("  {} library {}: {}", if l.new_publisher { "!" } else { "~" }, l.alias, library_line(l)));
    }
    if let Some(p) = &e.policy_change {
        out.push(format!(
            "  ! policy changes: {} -> {}",
            serde_json::to_string(&p.before).unwrap_or_default(),
            serde_json::to_string(&p.after).unwrap_or_default()
        ));
    }
    if let Some(c) = &e.config_change {
        out.extend(config_change_lines(c));
    }
    out.push(String::new());
    if q.kind == "promote" {
        out.push("Checks (run just now, not taken from a cache)".into());
        let fail: Vec<_> = e.tests.iter().filter(|t| !t.pass).collect();
        out.push(format!("  tests: {}/{} pass", e.tests.len() - fail.len(), e.tests.len()));
        for t in fail {
            out.push(format!("  ✗ {}: {}", t.name, t.error.as_deref().unwrap_or("failed")));
        }
        if !e.holes.is_empty() {
            out.push(format!("  ! holes reachable: {}", e.holes.iter().map(|h| format!("?{}", h.name)).collect::<Vec<_>>().join(", ")));
        }
        for b in e.blocked.iter().filter(|b| !b.contains("approv")) {
            out.push(format!("  BLOCKED: {b}"));
        }
        out.push(String::new());
        let d = &r.defs;
        out.push(format!("Code: {} added, {} changed, {} removed", d.added.len(), d.changed.len(), d.removed.len()));
        for n in d.added.iter().take(20) {
            out.push(format!("  + {n}"));
        }
        for n in d.changed.iter().take(20) {
            out.push(format!("  ~ {n}"));
        }
        for n in d.removed.iter().take(20) {
            out.push(format!("  - {n}"));
        }
        out.push(String::new());
    }
    if q.kind == "rollback" {
        out.push("Rolls back to a version served before. Nothing is rebuilt.\n".into());
    }
    let why = q.needs.reasons.join("; ");
    out.push(format!("Why it is needed: {}", if why.is_empty() { "policy" } else { &why }));
    if !r.approvals.is_empty() {
        out.push(format!("Approved so far by: {}", uniq(r.approvals.iter().map(|a| a.principal.clone())).join(", ")));
    }
    out.push(String::new());
    let words = if r.intents.is_empty() { "" } else { ". Their own words follow; Shadowlang did not check them:" };
    out.push(format!("Asked for by {} (key {}){words}", q.initiator, q.initiator_key));
    out.extend(in_their_words(&r.intents));
    if !r.takes_back.is_empty() {
        let whose = if r.takes_back.len() == 1 { "its author's" } else { "their authors'" };
        let changes = count(r.takes_back.len() as i64, "change");
        out.push(format!("\nIt takes back {changes} that {} has now. The words are {whose}; Shadowlang did not check them:", q.env));
        out.extend(in_their_words(&r.takes_back));
    }
    if !r.matches {
        out.push(String::new());
        out.push("WARNING: the evidence rebuilt here does not match what the request recorded. Do not approve.".into());
    }
    plain(&out.join("\n")).into()
}

/// What the newest of these changes say, each in a line that can't be taken for one of the screen's.
fn in_their_words(changes: &[Value]) -> Vec<String> {
    const MOST: usize = 12;
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let line = |c: &Value| {
        let text = WS.replace_all(c["intent"].as_str().unwrap_or(""), " ");
        let cut: String = text.chars().take(200).collect();
        format!("  {}: \"{cut}\"", c["author"].as_str().unwrap_or(""))
    };
    let more = changes.len().saturating_sub(MOST);
    changes.iter().take(MOST).map(line).chain((more > 0).then(|| format!("  and {more} more"))).collect()
}

/// The approval screen's lines for a change to secrets and settings. A secret shows as the
/// digest of its sealed value, where it may go and who sealed it: nobody sees a value here.
pub fn config_change_lines(c: &crate::records::ConfigChange) -> Vec<String> {
    use serde_json::Value;
    let mut out = vec![];
    let obj = |v: Option<&Value>| v.and_then(Value::as_object).cloned().unwrap_or_default();
    for (k, after) in &c.after {
        let before = c.before.get(k);
        match k.as_str() {
            "secretsKey" => out.push(match after.as_str().and_then(|s| s.strip_prefix(crate::secrets::KEY_PREFIX)) {
                Some(pk) if before.is_some_and(|b| !b.is_null()) => {
                    format!("  ! secrets are sealed to a new key {} (every secret must be set again)", crate::secrets::key_fingerprint(pk))
                }
                Some(pk) => format!("  + secrets get a key to be sealed to: {}", crate::secrets::key_fingerprint(pk)),
                None => "  - the key secrets are sealed to is removed".into(),
            }),
            "secrets" => {
                let (b, a) = (obj(before), obj(Some(after)));
                let field = |v: &Value, f: &str| v.get(f).cloned().unwrap_or(Value::Null);
                let list =
                    |v: &Value| field(v, "for").as_array().map(|x| x.iter().filter_map(Value::as_str).collect::<Vec<_>>().join(", ")).unwrap_or_default();
                let by = |v: &Value| field(v, "by").as_str().unwrap_or("?").to_string();
                let sealed = |v: &Value| short_hash(field(v, "hash").as_str().unwrap_or(""));
                for (n, v) in &a {
                    match b.get(n) {
                        None => out.push(format!("  ! new secret {n}: sealed value {} by {}, may go to {}", sealed(v), by(v), list(v))),
                        Some(o) if field(o, "hash") != field(v, "hash") => {
                            out.push(format!("  ! secret {n} gets a new value: {} (was {}) by {}, may go to {}", sealed(v), sealed(o), by(v), list(v)))
                        }
                        Some(o) if list(o) != list(v) => out.push(format!("  ! secret {n} may now go to {} (was {})", list(v), list(o))),
                        _ => {}
                    }
                }
                for n in b.keys().filter(|n| !a.contains_key(*n)) {
                    out.push(format!("  - secret {n} is removed"));
                }
            }
            "settings" => {
                let (b, a) = (obj(before), obj(Some(after)));
                for (n, v) in &a {
                    match b.get(n) {
                        None => out.push(format!("  + setting {n} = {v}")),
                        Some(o) if o != v => out.push(format!("  ~ setting {n}: {o} -> {v}")),
                        _ => {}
                    }
                }
                for n in b.keys().filter(|n| !a.contains_key(*n)) {
                    out.push(format!("  - setting {n} is removed"));
                }
            }
            other => out.push(format!("  ! config {other} changes")),
        }
    }
    out
}

struct Unblock {
    blocker: String,
    who: &'static str,
    steps: Vec<String>,
}

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}
re!(HOLES, r"hole\(s\) reachable");
re!(FAILING, r"^failing tests: (.*)$");
re!(NEEDS_GRANT, r"^(.+) needs (.+), which (\S+) does not grant$");
re!(TABLE_NOTE, r" \(the table `[^`]*`\)");
re!(NEEDS_HUMAN, r"needs? human approval");
re!(NO_MIGRATION, r"^table (\S+): (?s:.)*no migration leads from them");
re!(ONE_WAY, r"^table \S+: this change is one-way");
re!(DIFFERENT, r"^table \S+: (?s:.)*different definitions are reachable");
re!(TWICE, r"^(.+) is both a --route of this environment and a route of (\S+);");

/// For each blocker: what unblocks it, and whether that needs a human.
fn unblock_steps(e: &Evidence) -> Vec<Unblock> {
    let env = &e.env;
    e.blocked
        .iter()
        .map(|b| {
            let u = |who, steps: Vec<String>| Unblock { blocker: b.clone(), who, steps };
            if HOLES.is_match(b) {
                let mut seen = IndexSet::new();
                for h in &e.holes {
                    seen.insert(format!("?{}", h.name));
                }
                let names = seen.into_iter().collect::<Vec<_>>().join(", ");
                let names = if names.is_empty() { "the holes".to_string() } else { names };
                return u("anyone", vec![format!("replace {names} with code and save the patch; `shadow check {env}` shows what is left")]);
            }
            if let Some(m) = FAILING.captures(b) {
                let s = if m[1].contains(',') { "" } else { "s" };
                return u("anyone", vec![format!("run `shadow test` to see why {} fail{s}, fix the code or the test, then promote again", &m[1])]);
            }
            if let Some(m) = NEEDS_GRANT.captures(b) {
                let remove = format!("remove the {} call from the code behind {}", &m[2], &m[1]);
                if e.ungranted.is_empty() {
                    // From a Hub whose promotes can't bring grants along yet.
                    let grants = TABLE_NOTE.replace_all(&m[2], "").replace(", ", ",+");
                    return u("human", vec![format!("grant it: `shadow env set {env} --grant '+{grants}'`"), remove]);
                }
                // One promote grants what every route needs, so the last of them says it.
                let lacking: Vec<&String> = e.blocked.iter().filter(|b| NEEDS_GRANT.is_match(b)).collect();
                if lacking.last() != Some(&b) {
                    return u("human", vec![]);
                }
                let grants = e.ungranted.join(",");
                let remove = if lacking.len() > 1 { "remove the calls that need it".into() } else { remove };
                // Where people approve every change, whoever asks for both leaves the choice to them.
                return match e.approval {
                    Some(_) => u("anyone", vec![format!("promote it with `--grant '{grants}'`: one approval covers both"), remove]),
                    None => u("human", vec![format!("promote it with `--grant '{grants}'`, which grants that with this version"), remove]),
                };
            }
            if NEEDS_HUMAN.is_match(b) {
                return u("human", vec![format!("promote to open a request, then a person approves it with their passkey or security key: `shadow requests {env}` lists it, and `shadow approve <id>` approves it")]);
            }
            if NO_MIGRATION.is_match(b) {
                return u("anyone", vec!["follow the steps in the message: name the old row type, write the up and down functions, and list them in the table".into(), format!("then `shadow check {env}`")]);
            }
            if ONE_WAY.is_match(b) {
                return u("anyone", vec!["add a `down` migration to the table so the version served now can read new rows".into(), format!("or accept it: `shadow promote {env} --one-way`")]);
            }
            if DIFFERENT.is_match(b) {
                return u("anyone", vec!["the `!` lines from your last `shadow save` name the functions still on the old row type; fix them so they check, then promote again".into()]);
            }
            if let Some(m) = TWICE.captures(b) {
                return u("anyone", vec![format!("keep the one of {}: `shadow env set {env} --unroute \"{}\"`", &m[2], &m[1])]);
            }
            u("anyone", vec![format!("`shadow check {env}` shows the full evidence")])
        })
        .collect()
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k).and_then(Value::as_str).map(str::to_string)
}

/// What a change of version was checked for, and what it does.
pub fn format_evidence(e: &Evidence) -> String {
    let mut lines = vec![];
    lines.push(format!("{} {}: {} -> {}", e.kind, e.env, e.from.as_deref().map(short_hash).unwrap_or_else(|| "(empty)".into()), short_hash(&e.to)));
    let ran = e.tests.iter().filter(|t| !t.cached).count();
    let pass = e.tests.iter().filter(|t| t.pass).count();
    lines.push(match e.tests.len() {
        0 => "  tests: none".into(),
        n => format!("  tests: {pass}/{n} pass ({ran} run, {} cached by hash)", n - ran),
    });
    for t in e.tests.iter().filter(|t| !t.pass) {
        lines.push(format!("    ✗ {}: {}", t.name, t.error.as_deref().unwrap_or("undefined")));
    }
    // An app with many routes shows the ones this version changes.
    const SHOWN: usize = 12;
    let changes = |route: &str| {
        e.routes.iter().any(|r| r.added.iter().chain(&r.changed).any(|x| x.strip_prefix(route).is_some_and(|rest| rest.is_empty() || rest.starts_with(' '))))
    };
    let same = |d: &crate::records::EffectDelta| d.added.is_empty() && d.removed.is_empty() && !changes(&d.route);
    let unchanged = Some(e.effect_delta.iter().filter(|d| same(d)).count()).filter(|n| *n > SHOWN);
    if let Some(n) = unchanged {
        lines.push(format!("  effects: as before on {n} routes"));
    }
    for d in e.effect_delta.iter().filter(|d| unchanged.is_none() || !same(d)) {
        let delta: Vec<String> = d.added.iter().map(|x| format!("+{x}")).chain(d.removed.iter().map(|x| format!("-{x}"))).collect();
        let tail = if delta.is_empty() { String::new() } else { format!("  ({})", delta.join(" ")) };
        lines.push(format!("  effects {}: {{{}}}{tail}", called(&d.route), effect_words(e, &d.after).join(", ")));
        if let Some(x) = e.data.iter().find(|x| x.route == d.route) {
            let words = data_words(&x.now, x.was.as_ref()).join("; ");
            lines.push(format!("    {}", if words.is_empty() { "uses no table any more" } else { &words }));
        }
    }
    if let Some(r) = &e.routes {
        let all: Vec<String> = [("+", &r.added), ("~", &r.changed), ("-", &r.removed)]
            .into_iter()
            .flat_map(|(sign, keys)| keys.iter().filter_map(move |x| Some(format!("{sign}{}", served(x)?))))
            .collect();
        if !all.is_empty() {
            lines.push(format!("  routes: {}", all.join(", ")));
        }
    }
    let responds: Vec<_> = e.responds.iter().flatten().collect();
    let brief = responds.len() > SHOWN;
    for r in responds.into_iter().filter(|r| !brief || changes(&r.route)) {
        lines.push(format!("  {} answers {} through {}", called(&r.route), r.handler, r.impls.join(", ")));
    }
    for t in e.tables.iter().flatten() {
        let shape = |n: Option<String>, h: &str| match n {
            Some(n) if !n.is_empty() => format!("{n} ({})", short_hash(h)),
            _ => short_hash(h),
        };
        let row = s(t, "row").unwrap_or_default();
        let served = s(t, "served").filter(|x| !x.is_empty());
        let change = match &served {
            Some(sv) if *sv != row => format!("rows {} -> {}", shape(s(t, "servedName"), sv), shape(s(t, "rowName"), &row)),
            _ => format!("rows {}", shape(s(t, "rowName"), &row)),
        };
        let older: Vec<String> = t
            .get("shapes")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|x| *x != row && Some(*x) != served.as_deref())
            .map(short_hash)
            .collect();
        let older = if older.is_empty() { String::new() } else { format!(", older rows migrate on read ({})", older.join(", ")) };
        let one_way = t.get("oneWay").and_then(Value::as_bool).unwrap_or(false);
        let drops: Vec<&str> = t.get("drops").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str).collect();
        let drops = match drops.join(", ") {
            d if d.is_empty() => d,
            d if one_way => format!(", without {d}"),
            d => format!(", without {d} (kept while {} can {})", e.env, if e.kind == "rollback" { "go forward again" } else { "roll back" }),
        };
        let renamed: Vec<String> =
            t["renamed"].as_array().into_iter().flatten().filter_map(|r| Some(format!(", {} is now {}", r["was"].as_str()?, r["now"].as_str()?))).collect();
        let renamed = renamed.concat();
        let back = if t["back"] == true { ", used again with the rows it held before" } else { "" };
        let one_way = if one_way { "  (one-way: the version served now cannot read new rows)" } else { "" };
        let table = table_words(&s(t, "name").unwrap_or_default(), t["called"].as_str());
        lines.push(format!("  {table}: {change}{renamed}{drops}{older}{back}{one_way}"));
        lines.extend(rule_words(t).map(|rules| format!("    rules: {rules}")));
    }
    lines.extend(e.left.iter().map(|t| format!("  {}", left_line(t))));
    lines.extend(e.lowered.iter().map(|x| format!("  {}", lowered_line(x))));
    lines.extend(e.inside.iter().map(|x| format!("  {}", inside_line(x))));
    for l in e.libraries.iter().flatten() {
        lines.push(format!("  library {}: {}", l.alias, library_line(l)));
    }
    lines.extend(unconfirmed_lines(&e.unconfirmed, "  not confirmed: "));
    if !e.irreversible.is_empty() {
        lines.push(format!("  irreversible effects reachable: {}", e.irreversible.join(", ")));
    }
    if !e.holes.is_empty() {
        lines.push(format!("  holes reachable: {}", e.holes.iter().map(|h| format!("?{}", h.name)).collect::<Vec<_>>().join(", ")));
    }
    if let Some(g) = &e.grants {
        let added = if g.added.is_empty() { String::new() } else { format!("  (+{})", g.added.join(" +")) };
        let removed = if g.removed.is_empty() { String::new() } else { format!("  (-{})", g.removed.join(" -")) };
        lines.push(format!("  grants: {{{}}}{added}{removed}", g.after.join(", ")));
    }
    if let Some(a) = &e.approval
        && a.needed
        && (e.approvals.len() as i64) < a.min
    {
        let ni = if a.not_initiator { ", not only the one who asked" } else { "" };
        lines.push(format!("  needs approval by {}{ni}: {}", people(a.min), a.reasons.join("; ")));
    }
    if !e.approvals.is_empty() {
        let who: IndexSet<&str> = e.approvals.iter().map(|a| handle(&a.principal)).collect();
        lines.push(format!("  approved by {}", who.into_iter().collect::<Vec<_>>().join(", ")));
    }
    if !e.blocked.is_empty() {
        lines.push(format!("  BLOCKED ({}):", e.blocked.len()));
        for u in unblock_steps(e) {
            lines.push(format!("    - {}", u.blocker));
            for (i, st) in u.steps.iter().enumerate() {
                let head = if i == 0 { format!("to unblock{}", if u.who == "human" { " (needs a human)" } else { "" }) } else { "or".into() };
                lines.push(format!("      {head}: {st}"));
            }
        }
    }
    lines.join("\n")
}
