//! What people read about a change of version: its evidence, and the approval screen before
//! signing. Shared by the command line, the editor, the agent tools and the approval page.

use crate::data::{By, News, SentNews, TableNews};
use crate::env::Review;
use crate::jobs;
use crate::limits;
use crate::records::{DataUse, Evidence, Inside, LeftTable, LibraryChange, Lowered, Sent, Unconfirmed};
use crate::settings::SettingsChange;
use crate::util::count;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde::Deserialize;
use serde_json::Value;
use shadow_core::ast::Label;
use shadow_core::short_hash;
use shadow_core::text;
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

/// The rules that a table gets and loses.
pub(crate) fn rule_changes(t: &Value) -> Vec<RuleChange> {
    t.get("rules").and_then(|r| Vec::deserialize(r).ok()).unwrap_or_default()
}

/// `unique on email`, `reference from by to members (a delete there deletes the rows here)`. `quote`
/// goes around fields.
pub(crate) fn rule_word(r: &RuleChange, quote: &str) -> String {
    let on = listed(&r.fields, quote);
    let Some(to) = &r.to else { return format!("{} on {on}", r.rule.name()) };
    let also = match to.on_delete {
        OnDelete::Refuse => "",
        OnDelete::Cascade => " (a delete there deletes the rows here)",
        OnDelete::Clear => " (a delete there empties the field here)",
    };
    format!("reference from {on} to {}{also}", to.table)
}

/// `+unique on `email`, -index on `status` and `due``.
fn rule_words(t: &Value) -> Option<String> {
    let words: Vec<String> = rule_changes(t).iter().map(|r| format!("{}{}", if r.gone { "-" } else { "+" }, rule_word(r, "`"))).collect();
    (!words.is_empty()).then(|| words.join(", "))
}

fn left_line(t: &LeftTable) -> String {
    format!("{} is not used any more; its rows stay in the database", table_words(&t.table, t.called.as_deref()))
}

/// `pictures from https://images.example: GET /, GET /notes and 12 more`.
pub(crate) fn settings_line(x: &SettingsChange) -> String {
    const SOME: usize = 10;
    let some: Vec<&str> = x.routes.iter().take(SOME).map(String::as_str).collect();
    let more = if x.routes.len() > SOME { format!(" and {} more", x.routes.len() - SOME) } else { String::new() };
    format!("{}: {}{more}", x.what, some.join(", "))
}

pub(crate) fn lowered_line(x: &Lowered) -> String {
    let word = |l: Label| format!("{l:?}").to_lowercase();
    let before = x.before.as_ref().map(|b| format!(", which was {b},")).unwrap_or_default();
    format!("{}{before} is no longer {}{}", x.what, word(x.was), x.now.map(|l| format!(", only {}", word(l))).unwrap_or_default())
}

/// A screen that people approve by, of these lines. What is quoted in one, such as a name or a
/// message, can't add another.
pub fn screen(lines: &[String]) -> String {
    lines.iter().map(|l| text::line(l)).collect::<Vec<_>>().join("\n")
}

/// The lines of `text`, the first after `mark` and the others after `indent`.
fn indented(text: &str, mark: &str, indent: &str) -> Vec<String> {
    text.split('\n').enumerate().map(|(i, l)| format!("{}{l}", if i == 0 { mark } else { indent })).collect()
}

/// Why each part can't be confirmed, each after `mark`.
pub fn unconfirmed_lines(xs: &[Unconfirmed], mark: &str) -> Vec<String> {
    const SHOWN: usize = 20;
    let more = xs.len().saturating_sub(SHOWN);
    let lines = xs.iter().take(SHOWN).flat_map(|x| indented(&x.why, mark, "      "));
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

/// What code does with data, what matters most first: `answers with Member.email (personal)`,
/// `writes audits`, `reads members`.
pub(crate) fn data_words(d: &DataUse) -> Vec<String> {
    let mut out = vec![];
    let mut to: IndexMap<(&str, Option<&str>), Vec<&Sent>> = IndexMap::new();
    for s in &d.sends {
        to.entry((&s.to, s.reason.as_deref())).or_default().push(s);
    }
    for ((to, reason), sent) in to {
        let labelled = |label: Option<Label>| {
            let some = || sent.iter().filter(|s| s.label == label);
            let kind = label.map(|l| format!("{l:?} ").to_lowercase()).unwrap_or_default();
            let what = |s: &&Sent| s.what.clone().unwrap_or(format!("{kind}data"));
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
    let tables = [("writes", &d.writes), ("reads", &d.reads)];
    out.extend(tables.into_iter().filter(|(_, tables)| !tables.is_empty()).map(|(does, tables)| format!("{does} {}", tables.join(", "))));
    out
}

/// What code does with data that it did not do before: `now writes bookings`.
pub fn data_news(now: &DataUse, was: Option<&DataUse>) -> Option<String> {
    let words = data_words(&was.map_or_else(|| now.clone(), |was| now.beyond(was))).join("; ");
    (!words.is_empty()).then(|| format!("{}{words}", if was.is_some() { "now " } else { "" }))
}

/// What some functions do with data that they did not do before, and which ones: a line each.
pub fn data_lines(news: &News) -> Vec<String> {
    let line = |what: String, by: &By| {
        let more = if by.more > 0 { format!(" and {} more", by.more) } else { String::new() };
        format!("{what}: {}{more}", by.by.iter().map(|x| called(x)).collect::<Vec<_>>().join(", "))
    };
    let tables = |does: &str, of: &[TableNews]| of.iter().map(|t| line(format!("{does} {}", t.table), &t.by)).collect::<Vec<_>>();
    let sent = |s: &SentNews| line(data_words(&DataUse { sends: vec![s.sent.clone()], ..DataUse::default() }).join(""), &s.by);
    let more = (news.more > 0).then(|| format!("and {} more", news.more));
    [tables("writes", &news.writes), news.sends.iter().map(sent).collect(), tables("reads", &news.reads), more.into_iter().collect()].concat()
}

/// Effects as an environment grants them, `Db<notes>`: a table by the name it was made with,
/// and what the new version calls it where that is another name. A library's goes by the
/// library's name.
pub(crate) fn effect_words(e: &Evidence, effects: &[String]) -> Vec<String> {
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
        && e.settings_change.is_empty()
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
    for x in &e.settings_change {
        out.push(format!(
            "  {} {}",
            if x.wider {
                "!"
            } else if x.gone {
                "-"
            } else {
                "~"
            },
            settings_line(x)
        ));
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
        out.push(format!("  tests: {}/{} pass", e.tests.iter().filter(|t| t.pass).count(), e.tests.len()));
        out.extend(failed_tests(e));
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
        out.push("Rolls back to a version served before. Nothing is rebuilt.".into());
        out.push(String::new());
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
        out.push(String::new());
        out.push(format!("It takes back {changes} that {} has now. The words are {whose}; Shadowlang did not check them:", q.env));
        out.extend(in_their_words(&r.takes_back));
    }
    if !r.matches {
        out.push(String::new());
        out.push("WARNING: the evidence rebuilt here does not match what the request recorded. Do not approve.".into());
    }
    screen(&out)
}

/// What a change says that it does, in a line that can't be taken for one of the screen's.
pub(crate) fn quoted(author: &str, intent: &str) -> String {
    static WS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let cut: String = WS.replace_all(intent.trim(), " ").chars().take(200).collect();
    format!("{author}: \"{cut}\"")
}

/// What the newest of these changes say.
fn in_their_words(changes: &[Value]) -> Vec<String> {
    const MOST: usize = 12;
    let line = |c: &Value| format!("  {}", quoted(c["author"].as_str().unwrap_or(""), c["intent"].as_str().unwrap_or("")));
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
            limits::KEY => out.extend(limits::changes(before.unwrap_or(&Value::Null), after).iter().map(|line| format!("  ~ {line}"))),
            other => out.push(format!("  ! config {other} changes")),
        }
    }
    out
}

/// The tests that failed, and what each says.
pub fn failed_tests(e: &Evidence) -> Vec<String> {
    e.tests.iter().filter(|t| t.fails()).flat_map(|t| indented(&t.says(), "    ✗ ", "    ")).collect()
}
