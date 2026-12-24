//! What going to another version does to an environment, in the few lines in which commands, editors
//! and agents' tools say it: the changes that it brings, what is new for the world outside, and what
//! keeps it from going there. The evidence itself has all of that.

use crate::Result;
use crate::comments::is_person;
use crate::env::{Environments, PromoteOptions, Promoted};
use crate::lineage::{Said, Way};
use crate::look::{Look, cut, pad, width, wrap};
use crate::records::{DataUse, EffectDelta, Entries, Evidence, LibraryChange, RouteData, TestResult, no_time};
use crate::requests::number_of;
use crate::review::{data_words, effect_words, lowered_line, rule_changes, rule_word, served, unconfirmed_lines};
use crate::routes::{Router, has_routes};
use crate::tested::{fail, failures, pass};
use crate::util::count;
use crate::waiting::brief;
use indexmap::{IndexMap, IndexSet};
use regex::Regex;
use serde_json::Value;
use shadow_lang::core::{grant_covers, table_eff};
use shadow_lang::typecheck::list;
use shadow_runtime::rules::listed;
use shadow_runtime::schedule::split_key;
use std::cmp::Reverse;
use std::sync::LazyLock;

/// How many lines there are for what entry points do, before the rest of them are only counted.
const SHOWN: usize = 12;

/// Whether a version can go to its environment, what that would do there, and what is in the way.
pub fn checked(look: &Look, e: &Evidence, way: Option<&Way>) -> String {
    let (env, version, blocked) = (&e.env, look.bold_version(&e.to), !e.blocked.is_empty());
    if !blocked && e.from.as_ref() == Some(&e.to) && e.routes.is_none() && e.grants.is_none() && e.changed_code.is_empty() {
        return format!("{env} is on {version} already: nothing to promote");
    }
    let needs = e.approval.as_ref().filter(|a| a.needed);
    let mut lines = vec![match needs {
        _ if blocked => stays(look, e),
        None => look.done(&format!("{version} can go to {env}")),
        Some(a) => look.done(&format!("{version} can go to {env} with {}", approvals(a.min, a.not_initiator))),
    }];
    lines.extend(told(look, titled(look, way), news(look, e, false)));
    if blocked {
        // An environment that doesn't ask for tests to pass still gets told which ones don't.
        if e.tests.iter().any(TestResult::fails) && !in_the_way(e, &FAILING) {
            lines.extend(tests(look, &e.tests));
        }
        lines.push(String::new());
        lines.extend(blockers(look, e, &granted(look, e)));
    } else {
        lines.extend(tests(look, &e.tests));
        lines.extend(needs.iter().flat_map(|a| reasons(&a.reasons)));
    }
    lines.join("\n")
}

/// What keeps a version from its environment, and nothing else.
pub fn blocked(look: &Look, e: &Evidence) -> String {
    [vec![stays(look, e)], blockers(look, e, &granted(look, e))].concat().join("\n")
}

/// What a promote did. `asked`: what is new was said when it asked for its approval ([`asks`]).
pub fn done(look: &Look, p: &Promoted, way: Option<&Way>, asked: bool) -> String {
    let e = &p.evidence;
    let mut lines = vec![p.did(look)];
    if p.changed() {
        lines.extend(told(look, titled(look, way), if asked { vec![] } else { news(look, e, true) }));
        lines.extend(tests(look, &e.tests));
        if !asked && !e.approvals.is_empty() {
            let who: IndexSet<String> = e.approvals.iter().map(|a| look.who(&a.principal)).collect();
            lines.push(format!("  approved by {}", list(&who.into_iter().collect::<Vec<_>>())));
        }
    }
    lines.join("\n")
}

impl Environments {
    /// What a promote would do, and whether it can ([`checked`]).
    pub async fn checks(&mut self, look: &Look, env: &str, ns: &str, opts: &PromoteOptions) -> Result<(Evidence, String)> {
        let (evidence, entries, ..) = self.evaluate(env, ns, opts).await?;
        let evidence = self.explained(&evidence).await;
        let way = self.way(evidence.from.as_deref(), &evidence.to).await;
        let said = checked(look, &evidence, way.as_ref());
        let more = self.unrouted(look, env, Some(ns), &entries).await;
        Ok((evidence, [vec![said], more].concat().join("\n")))
    }

    /// What a promote did ([`done`]).
    pub async fn did(&mut self, look: &Look, p: &Promoted, asked: bool) -> String {
        let way = if p.changed() { self.way(p.evidence.from.as_deref(), &p.evidence.to).await } else { None };
        let said = done(look, &self.told(p).await, way.as_ref(), asked);
        let more = self.unrouted(look, &p.record.env, p.record.ns.as_deref(), &p.record.entries).await;
        [vec![said], more].concat().join("\n")
    }

    /// Why an environment that serves these entry points of a version answers nothing, and what
    /// helps, after an empty line. Nothing if it has routes, or schedules alone as its code does.
    pub async fn unrouted(&mut self, look: &Look, env: &str, ns: Option<&str>, entries: &Entries) -> Vec<String> {
        let Some(ns) = ns.filter(|_| !has_routes(entries)) else { return vec![] };
        let Ok(names) = self.cb.get_ns(ns).await else { return vec![] };
        let Ok(why) = self.router_in(&names).await else { return vec![] };
        if !entries.is_empty() && matches!(why, Router::Missing(_)) {
            return vec![];
        }
        let says = marked(look, &look.yellow("!"), &format!("{env} has no routes yet: {}", why.why()), &[], Some(why.help(Some(env))));
        [vec![String::new()], says].concat()
    }
}

/// What a promotion that needs an approval would do, and why it needs one if that doesn't say so.
pub fn asks(look: &Look, e: &Evidence, why: &[String]) -> Vec<String> {
    [told(look, vec![], news(look, e, false)), reasons(why)].concat()
}

/// `an approval`, `2 approvals, not only by whoever asks`.
fn approvals(min: i64, not_initiator: bool) -> String {
    match (min, not_initiator) {
        (..=1, false) => "an approval".into(),
        (..=1, true) => "an approval by someone else".into(),
        (n, false) => format!("{n} approvals"),
        (n, true) => format!("{n} approvals, not only by whoever asks"),
    }
}

/// The reasons for an approval that what is new doesn't tell.
fn reasons(why: &[String]) -> Vec<String> {
    const TOLD: [&str; 10] = [
        "new routes: ",
        "routes pointed at other code: ",
        "effects widen: ",
        "grants widen: ",
        "now ",
        "pictures from ",
        "calls by pages of ",
        "one-way table change: ",
        "code from a new publisher: ",
        "code that may not do what it says: ",
    ];
    let rest = why.iter().filter(|r| !TOLD.iter().any(|t| r.starts_with(t)) && !r.contains(" is no longer "));
    let said = |r: String| match r.strip_suffix(" approves every change to what it serves") {
        Some(env) => format!("  every change to {env} needs one"),
        None => format!("  {r}"),
    };
    brief(&rest.cloned().collect::<Vec<_>>()).into_iter().map(said).collect()
}

// ---------- the changes ----------

/// What changes say that they do, a line for each of the newest, with the sign of what became of them.
pub fn titles(look: &Look, sign: char, changes: &[Said]) -> Vec<String> {
    const SHOWN: usize = 5;
    // One more is as short as saying so.
    let shown = if changes.len() > SHOWN + 1 { SHOWN } else { changes.len() };
    let title = |c: &Said| {
        let number = number_of(&c.intent).map(|n| format!(" {}", look.dim(n))).unwrap_or_default();
        let room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(4 + width(&number)));
        format!("  {}", look.signed(sign, &(cut(&c.title(), room) + &number)))
    };
    let more = (changes.len() > shown).then(|| look.dim(&format!("    and {} more", changes.len() - shown)));
    changes[..shown].iter().map(title).chain(more).collect()
}

/// The changes that come and those that go.
fn titled(look: &Look, way: Option<&Way>) -> Vec<String> {
    way.map(|(brings, takes_back)| [titles(look, '+', brings), titles(look, '-', takes_back)].concat()).unwrap_or_default()
}

// ---------- what is new ----------

/// Something that an environment gets (`+`), loses (`-`) or does otherwise (`~`), or that asks for
/// attention (`!`).
struct New {
    sign: char,
    what: String,
    /// What there is to say of it.
    says: String,
    /// How much it matters, where there is too much to say.
    weight: u8,
}

fn new(sign: char, what: impl Into<String>) -> New {
    New { sign, what: what.into(), says: String::new(), weight: 0 }
}

/// All that a version changes for others than those who read its code. `done`: it is there, and
/// servers say themselves what they made of the rows and indexes they hold ([`crate::tables`]).
fn news(look: &Look, e: &Evidence, done: bool) -> Vec<New> {
    let mut out = vec![];
    if let Some(g) = &e.grants {
        let may = |sign, words: &str, of: &[String]| (!of.is_empty()).then(|| new(sign, format!("{words} {}", effect_words(e, of).join(", "))));
        out.extend(may('+', "may use", &g.added));
        out.extend(may('-', "may no longer use", &g.removed));
    }
    out.extend(routes(look, e));
    out.extend(e.settings_change.iter().map(|x| {
        let sign = if x.gone {
            '-'
        } else if x.wider {
            '+'
        } else {
            '~'
        };
        new(sign, format!("{}: {}", x.what, look.names(&x.routes, 6 + width(&x.what))))
    }));
    out.extend(tables(look, e, done));
    // Until somebody says yes to that, it is in the way.
    out.extend(e.tables.iter().flatten().filter(|t| t["oneWay"] == true && e.blocked.is_empty()).map(|t| new('!', no_rollback(t))));
    out.extend(e.libraries.iter().flatten().filter_map(library));
    out.extend(e.inside.iter().map(|x| new('+', format!("{} may look inside {}", list(&x.by), x.ty))));
    out.extend(e.lowered.iter().map(|x| new('!', lowered_line(x))));
    let had: IndexSet<&String> = e.effect_delta.iter().flat_map(|d| &d.before).collect();
    let for_good: Vec<String> = e.irreversible.iter().filter(|x| !had.contains(x)).cloned().collect();
    if !for_good.is_empty() {
        out.push(new('!', format!("a rollback can't undo what it {}", for_good_words(&for_good))));
    }
    out.extend(unconfirmed_lines(&e.unconfirmed, "not confirmed: ").into_iter().map(|l| new('!', l)));
    if !in_the_way(e, &HOLES) {
        out.extend(holes(e).map(|what| new('?', what)));
    }
    out
}

fn no_rollback(table: &Value) -> String {
    let only: Vec<String> = table["nothingFor"].as_array().into_iter().flatten().filter_map(|c| c.as_str().map(str::to_string)).collect();
    match &only[..] {
        [] => format!("no rollback after this: the version served now can't read the new rows of table {}", name_of(table)),
        only => format!("no rollback once a row of table {} has {}: the version served now can't read that", name_of(table), only.join(" or ")),
    }
}

/// `sends to https://api.mail.example, makes public and does with Payments`.
fn for_good_words(effects: &[String]) -> String {
    let (mut sends, mut does, mut public) = (vec![], vec![], None);
    for x in effects {
        match address(x) {
            Some(to) => sends.push(to.to_string()),
            None if x == "Declassify" => public = Some("makes public".to_string()),
            None => does.push(x.clone()),
        }
    }
    let words = |how: &str, of: Vec<String>| (!of.is_empty()).then(|| format!("{how} {}", listed(&of, "")));
    let words: Vec<String> = [words("sends to", sends), public, words("does with", does)].into_iter().flatten().collect();
    list(&words)
}

/// What entry points do that they didn't. Those that only run other code share a line.
fn routes(look: &Look, e: &Evidence) -> Vec<New> {
    let (added, removed, moved) = e.routes.as_ref().map_or_else(Default::default, |r| (r.added.clone(), r.removed.clone(), r.changed.clone()));
    // A schedule is known by its time as well, so with another one it is gone and new.
    let time = |of: &[String], key: &str| {
        let (name, _) = split_key(key)?;
        of.iter().filter_map(|k| split_key(k)).find(|(n, _)| *n == name).map(|(_, when)| when.to_string())
    };
    // A table's rules can make code that is as it was delete more.
    let same = e.data.iter().filter(|x| !e.effect_delta.iter().any(|d| d.route == x.route));
    let same: Vec<EffectDelta> = same.map(|x| EffectDelta::between(&x.route, vec![], vec![])).collect();
    let (mut out, mut plain, mut told) = (vec![], vec![], IndexSet::new());
    for d in e.effect_delta.iter().chain(&same) {
        let Some(name) = served(&d.route) else { continue };
        let is_new = added.contains(&d.route);
        let (weight, says) = does(e, d, is_new);
        let was = if is_new { time(&removed, &d.route) } else { None };
        let (sign, what) = match (&was, split_key(&d.route)) {
            (Some(was), Some((name, when))) => ('~', format!("schedule {name} ({was} → {when})")),
            _ => (if is_new { '+' } else { '~' }, name),
        };
        if !says.is_empty() || was.is_some() {
            told.insert(&d.route);
            out.push(New { sign, what, says, weight });
        } else if is_new {
            plain.push(what);
        }
    }
    let names = |sign: char, names: Vec<String>, rest: [&str; 2]| {
        let rest = rest[usize::from(names.len() != 1)];
        (!names.is_empty()).then(|| new(sign, look.names(&names, 4 + rest.len()) + rest))
    };
    let gone = removed.iter().filter(|k| time(&added, k).is_none()).filter_map(|k| served(k)).collect();
    // An older Hub says only which ones its configuration points at other code.
    let other: IndexSet<&String> = e.changed_code.iter().chain(&moved).filter(|k| !told.contains(k)).collect();
    let other: Vec<String> = other.into_iter().filter_map(|k| served(k)).collect();
    let more = out.len().saturating_sub(SHOWN + 1);
    if more > 0 {
        let mut by_weight: Vec<usize> = (0..out.len()).collect();
        by_weight.sort_by_key(|i| Reverse(out[*i].weight));
        let kept: IndexSet<usize> = by_weight.into_iter().take(SHOWN).collect();
        let mut i = 0..;
        out.retain(|_| i.next().is_some_and(|i| kept.contains(&i)));
        out.push(new(' ', look.dim(&format!("and {} more", more + 1))));
    }
    let plain = names('+', plain, ["", ""]);
    let last = [names('-', gone, ["", ""]), names('~', other, [" runs changed code", " run changed code"])];
    plain.into_iter().chain(out).chain(last.into_iter().flatten()).collect()
}

/// What an entry point does with data, and which effects it uses besides, as far as that is new.
/// How much of that matters: 2 if it sends or writes something, 1 if it does anything.
fn does(e: &Evidence, d: &EffectDelta, is_new: bool) -> (u8, String) {
    let data = e.data.iter().find(|x| x.route == d.route).map(RouteData::news).unwrap_or_default();
    let mut says = data_words(&data);
    // `Db<notes>` instead of `Db` is less than before, and `Db` instead of `Db<notes>` more.
    let less = |x: &String| d.removed.iter().any(|was| grant_covers([was], x));
    let (only, more): (Vec<String>, Vec<String>) = besides(&data, &d.added).into_iter().partition(less);
    let kept = |was: &String| d.added.iter().any(|x| grant_covers([was], x) || grant_covers([x], was));
    let gone = d.removed.iter().filter(|was| !kept(was)).cloned().collect();
    let words = |how: &str, effects: Vec<String>| {
        let effects: Vec<String> = effects.iter().map(|x| effect_word(e, x)).collect();
        (!effects.is_empty()).then(|| format!("{how} {}", effects.join(", ")))
    };
    says.extend(words("uses", more));
    says.extend(words("uses only", only));
    if let Some(first) = says.first_mut().filter(|_| !is_new) {
        *first = format!("now {first}");
    }
    says.extend(words("no longer uses", gone));
    let weight = if !data.sends.is_empty() || !data.writes.is_empty() { 2 } else { u8::from(!says.is_empty()) };
    (weight, says.join("; "))
}

/// The effects that say more than what the code does with data, which names its tables and the
/// servers that it sends to.
fn besides(data: &DataUse, effects: &[String]) -> Vec<String> {
    let tables = !data.reads.is_empty() || !data.writes.is_empty();
    let said = |x: &str| {
        (tables && (x == "Db" || x.starts_with("Db<")))
            || data.sends.iter().any(|s| match s.to.as_str() {
                "public" => x == "Declassify",
                to => x.strip_prefix("Net<").and_then(|x| x.strip_suffix('>')) == Some(to),
            })
    };
    effects.iter().filter(|x| !said(x)).cloned().collect()
}

/// The server that `Net<https://pay.example.com>` lets code reach.
fn address(effect: &str) -> Option<&str> {
    effect.strip_prefix("Net<")?.strip_suffix('>').filter(|to| to.contains("://"))
}

/// An effect beside what code does with data, in the same words: `table notes` for `Db<notes>`,
/// and a server's address.
fn effect_word(e: &Evidence, effect: &str) -> String {
    let Some(made) = table_eff(effect) else { return address(effect).unwrap_or(effect).into() };
    if let Some(library) = made.strip_suffix(".*") {
        return format!("the tables of {library}");
    }
    let left = || e.left.iter().find(|t| t.table == made).and_then(|t| t.called.as_deref());
    let used = e.tables.iter().flatten().find(|t| t["name"] == made).map(name_of);
    format!("table {}", used.or_else(left).unwrap_or(made))
}

fn name_of(table: &Value) -> &str {
    table["called"].as_str().or(table["name"].as_str()).unwrap_or_default()
}

/// Tables that it starts or stops using, those whose rows change, and the rules they get or lose.
fn tables(look: &Look, e: &Evidence, done: bool) -> Vec<New> {
    let (mut made, mut out) = (vec![], vec![]);
    for t in e.tables.iter().flatten() {
        let name = name_of(t);
        match t["served"].as_str() {
            None if t["back"] == true => out.push(new('+', format!("table {name}, with the rows it held before"))),
            None => made.push(name.to_string()),
            Some(_) if done && t["shapes"].as_array().is_some_and(|s| !s.is_empty()) => {}
            Some(was) => {
                if t["row"] != was {
                    out.push(New { sign: '~', what: format!("table {name}"), says: rows(t), weight: 0 });
                }
                out.extend(rule_changes(t).iter().map(|r| new(if r.gone { '-' } else { '+' }, format!("table {name}: {}", rule_word(r, "")))));
            }
        }
    }
    let word = if made.len() == 1 { "table" } else { "tables" };
    let made = (!made.is_empty()).then(|| new('+', format!("{word} {}", look.names(&made, 5 + word.len()))));
    let left = e.left.iter().map(|t| new('-', format!("table {}, its rows stay", t.called.as_ref().unwrap_or(&t.table))));
    made.into_iter().chain(out).chain(left).collect()
}

/// `rows get due, lose topic; name is now title; state can be Late`: what becomes of the fields of a
/// table's rows.
fn rows(t: &Value) -> String {
    let some = |k: &str| t[k].as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_string).collect::<Vec<_>>();
    let fields = [("get", some("adds")), ("lose", some("drops")), ("change", some("changes"))];
    let fields: Vec<String> = fields.iter().filter(|(_, of)| !of.is_empty()).map(|(how, of)| format!("{how} {}", listed(of, ""))).collect();
    let renamed = t["renamed"].as_array().into_iter().flatten();
    let named = renamed.filter_map(|r| Some(format!("{} is now {}", r["was"].as_str()?, r["now"].as_str()?)));
    let mut values: IndexMap<String, Vec<String>> = IndexMap::new();
    for new in some("newValues") {
        let (at, value) = new.rsplit_once('.').unwrap_or(("rows", &new));
        values.entry(at.into()).or_default().push(value.into());
    }
    let values = values.iter().map(|(at, new)| format!("{at} can be {}", new.join(" or ")));
    let says: Vec<String> = (!fields.is_empty()).then(|| format!("rows {}", fields.join(", "))).into_iter().chain(named).chain(values).collect();
    // Labels, or the other type of something in them.
    if says.is_empty() { "its rows change".into() } else { says.join("; ") }
}

fn library(l: &LibraryChange) -> Option<New> {
    let own = l.publisher == "toolchain";
    let by = if own { String::new() } else { format!(" by {}{}", l.publisher, if l.new_publisher { ", a publisher not used before" } else { "" }) };
    let may = if l.allow.is_empty() { String::new() } else { format!("; may use {}", l.allow.join(", ")) };
    let (sign, says) = match (&l.before, &l.after) {
        // The standard library is there from the start.
        (None, Some(_)) if own => return None,
        (None, Some(now)) => ('+', format!("{} {now}{by}{may}", l.name)),
        (Some(was), Some(now)) if was != now => ('~', format!("{} {was} → {now}{}{may}", l.name, if l.new_publisher { by } else { String::new() })),
        (Some(_), Some(_)) if l.allow.is_empty() => ('~', "may use no effect any more".into()),
        (Some(_), Some(_)) => ('~', format!("may use {}", l.allow.join(", "))),
        (_, None) => ('-', String::new()),
    };
    Some(New { sign, what: format!("library {}", l.alias), says, weight: 0 })
}

/// `?greeting is not filled in yet`.
fn holes(e: &Evidence) -> Option<String> {
    let names: IndexSet<String> = e.holes.iter().map(|h| format!("?{}", h.name)).collect();
    let names: Vec<String> = names.into_iter().collect();
    let (word, is) = if names.len() == 1 { ("hole", "is") } else { ("holes", "are") };
    (!names.is_empty()).then(|| format!("{word} {} {is} not filled in yet", list(&names)))
}

/// These titles, and what is new under them.
fn told(look: &Look, titles: Vec<String>, news: Vec<New>) -> Vec<String> {
    // That some run changed code goes without saying: it is what the titles are about.
    let more = news.iter().any(|n| n.sign != '~' || !n.says.is_empty() || !n.what.ends_with(" changed code"));
    let gap = (more && !titles.is_empty()).then(String::new);
    titles.into_iter().chain(gap).chain(shown(look, &news)).collect()
}

/// A line for each: what there is to say of them in a column of its own, and broken between words
/// where a terminal is too narrow.
fn shown(look: &Look, news: &[New]) -> Vec<String> {
    const WIDEST: usize = 36;
    const NARROW: usize = 28;
    let column = news.iter().filter(|n| !n.says.is_empty()).map(|n| width(&n.what)).filter(|w| *w <= WIDEST).max().unwrap_or(0);
    let mut lines = vec![];
    for n in news {
        if n.says.is_empty() {
            lines.push(format!("  {}", look.signed(n.sign, &n.what)));
            continue;
        }
        let what = pad(&n.what, column);
        let at = 6 + width(&what);
        let room = look.columns.map_or(usize::MAX, |c| c.saturating_sub(at));
        let (head, at, room) = if room < NARROW { (n.what.as_str(), 6, room + at - 6) } else { (what.as_str(), at, room) };
        let mut says = wrap(&n.says, room).into_iter();
        let first = if at == 6 { None } else { says.next() };
        lines.push(format!("  {}{}", look.signed(n.sign, head), first.map(|f| format!("  {f}")).unwrap_or_default()));
        lines.extend(says.map(|l| format!("{}{l}", " ".repeat(at))));
    }
    lines
}

// ---------- the tests ----------

/// `all 4 tests pass`, or the ones that don't.
fn tests(look: &Look, tests: &[TestResult]) -> Vec<String> {
    let late = no_time(tests).map(|late| format!("  {} {late}", look.yellow("!")));
    if !tests.iter().any(TestResult::fails) {
        return vec![late.unwrap_or_else(|| format!("  {}", look.dim(&pass(tests.len()))))];
    }
    [vec![format!("  {} {}", look.red("✗"), fail(tests))], failures(look, tests), Vec::from_iter(late)].concat()
}

// ---------- what is in the way ----------

macro_rules! re {
    ($name:ident, $pat:expr) => {
        static $name: LazyLock<Regex> = LazyLock::new(|| Regex::new($pat).unwrap());
    };
}
re!(HOLES, r"^\d+ hole(\(s\)|s)? reachable from entry points$");
re!(FAILING, r"^failing tests: ");
re!(NEEDS_GRANT, r"^(.+) needs (.+), which (\S+) does not grant$");
re!(TABLE_NOTE, r" \(the table `[^`]*`\)");
// `shadow_runtime::tablecheck` says what is wrong first, and then the way out.
re!(TABLE, r"^(tables? (?s:.)*?)\. ([A-Z](?s:.)*)$");
re!(TWICE, r"^(.+) is both a --route of this environment and a route of (\S+);");

/// Whether one of the things in the way is this.
fn in_the_way(e: &Evidence, what: &Regex) -> bool {
    e.blocked.iter().any(|b| what.is_match(b))
}

/// `✗ keen-meadow 29cf17 can't go to prod yet`.
fn stays(look: &Look, e: &Evidence) -> String {
    format!("{} {} can't go to {} yet", look.red("✗"), look.bold_version(&e.to), e.env)
}

/// Each thing that is in the way, with what helps where that doesn't say so itself. `grant`: how it
/// gets what its environment doesn't let it do.
pub fn blockers(look: &Look, e: &Evidence, grant: &str) -> Vec<String> {
    let env = &e.env;
    let mut lacks: IndexMap<String, Vec<String>> = IndexMap::new();
    for m in e.blocked.iter().filter_map(|b| NEEDS_GRANT.captures(b)) {
        lacks.entry(m[2].to_string()).or_default().push(m[1].to_string());
    }
    let mut out = vec![];
    for b in &e.blocked {
        if NEEDS_GRANT.is_match(b) {
            // All that lack something are said at the first of them, and helped with one command.
            let says = lacking(look, env, &std::mem::take(&mut lacks));
            for (i, what) in says.iter().enumerate() {
                let help = (i + 1 == says.len()).then(|| grant.to_string());
                out.extend(blocker(look, what, &[], help));
            }
        } else if HOLES.is_match(b) {
            out.extend(blocker(look, &holes(e).unwrap_or_else(|| b.clone()), &[], None));
        } else if FAILING.is_match(b) {
            out.extend(blocker(look, &fail(&e.tests), &failures(look, &e.tests), None));
        } else if let Some(m) = TABLE.captures(b) {
            let how = format!("{}{}", m[2][..1].to_lowercase(), &m[2][1..]);
            out.extend(blocker(look, &m[1], &[], Some(how)));
        } else if let Some(m) = TWICE.captures(b) {
            out.extend(blocker(look, b, &[], Some(format!("`shadow env set {env} --unroute \"{}\"` keeps the one of {}", &m[1], &m[2]))));
        } else {
            out.extend(blocker(look, b, &[], None));
        }
    }
    out
}

/// `GET /notes needs Clock, which prod does not grant`, for each of the effects that `lacks` names
/// with the entry points that need them. Many of them are counted: the command that helps has all.
fn lacking(look: &Look, env: &str, lacks: &IndexMap<String, Vec<String>>) -> Vec<String> {
    const FEW: usize = 3;
    let effects: IndexSet<&str> = lacks.keys().flat_map(|what| what.split(", ")).collect();
    if let Some((what, who)) = lacks.first().filter(|_| lacks.len() > FEW) {
        return vec![format!("it needs {} that {env} does not grant, such as {what} for {}", count(effects.len() as i64, "effect"), who[0])];
    }
    let line = |(what, who): (&String, &Vec<String>)| {
        let rest = format!(" need{} {what}, which {env} does not grant", if who.len() == 1 { "s" } else { "" });
        look.names(who, 4 + width(&rest)) + &rest
    };
    lacks.iter().map(line).collect()
}

fn blocker(look: &Look, what: &str, details: &[String], help: Option<String>) -> Vec<String> {
    marked(look, &look.red("✗"), what, details, help)
}

fn marked(look: &Look, mark: &str, what: &str, details: &[String], help: Option<String>) -> Vec<String> {
    let lines = |s: &str, before: usize| wrap(s, look.columns.map_or(usize::MAX, |c| c.saturating_sub(before).max(20)));
    let what = lines(what, 4);
    let help = help.map(|h| lines(&h, 10)).unwrap_or_default();
    let mark = |i: usize| if i == 0 { format!("  {mark} ") } else { "    ".into() };
    let says = |i: usize| if i == 0 { format!("    {}: ", look.cyan("help")) } else { " ".repeat(10) };
    let what = what.iter().enumerate().map(|(i, l)| mark(i) + l);
    what.chain(details.iter().cloned()).chain(help.iter().enumerate().map(|(i, l)| says(i) + l)).collect()
}

/// How a version gets what its environment doesn't let it do. That is for a person to decide.
fn granted(look: &Look, e: &Evidence) -> String {
    let env = &e.env;
    if e.ungranted.is_empty() {
        // From a Hub whose promotes can't bring grants along yet.
        let all: IndexSet<String> = e
            .blocked
            .iter()
            .filter_map(|b| Some(TABLE_NOTE.replace_all(&NEEDS_GRANT.captures(b)?[2], "").to_string()))
            .flat_map(|g| g.split(", ").map(|g| format!("+{g}")).collect::<Vec<_>>())
            .collect();
        return format!("`shadow env set {env} --grant '{}'` grants it", all.into_iter().collect::<Vec<_>>().join(","));
    }
    let grants = lacks(e);
    // Where people approve every change, whoever asks for both leaves the choice to them.
    if e.approval.is_some() {
        return format!("promote it with `--grant '{grants}'`: one approval covers both");
    }
    let who = if look.me.as_deref().is_some_and(is_person) { "" } else { "a person can " };
    format!("{who}promote it with `--grant '{grants}'`, which grants that with this version")
}

/// What a version does and its environment doesn't grant, as `--grant` takes it.
pub fn lacks(e: &Evidence) -> String {
    let covered = |g: &String| e.ungranted.iter().any(|x| x != g && grant_covers([x], g));
    e.ungranted.iter().filter(|g| !covered(g)).cloned().collect::<Vec<_>>().join(",")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_stays_done_is_said_as_people_do() {
        let said = |effects: &[&str]| for_good_words(&effects.iter().map(|x| x.to_string()).collect::<Vec<_>>());
        assert_eq!(said(&["Net<https://a.example>"]), "sends to https://a.example");
        assert_eq!(
            said(&["Net<https://a.example>", "Payments", "Net<https://b.example>"]),
            "sends to https://a.example and https://b.example and does with Payments"
        );
        assert_eq!(said(&["Net<public>"]), "does with Net<public>");
        assert_eq!(said(&["Declassify"]), "makes public");
        assert_eq!(said(&["Declassify", "Net<https://a.example>", "Payments"]), "sends to https://a.example, makes public and does with Payments");
    }

    #[test]
    fn who_approves_is_said_as_people_do() {
        let said = [(1, false), (1, true), (2, false), (3, true)].map(|(n, other)| approvals(n, other));
        assert_eq!(said, ["an approval", "an approval by someone else", "2 approvals", "3 approvals, not only by whoever asks"]);
    }
}
