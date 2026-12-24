//! `shadow fix`: apply the suggestions that are safe
//! to apply, like `cargo fix`. The source is checked as a patch against a branch
//! without moving anything; every diagnostic whose help carries edits with an
//! allowed applicability is applied (non-overlapping edits, first come first
//! served), and the result is checked again until nothing more applies. A fix after which less
//! can be checked than before, or that is asked for again and again, is left out.

use crate::{CbResult, Codebase, EditRequest, NsMap};
use serde::Serialize;
use serde_json::Value;
use shadow_core::error::Pos;
use shadow_lang::diagnostics::{apply_edits, to_diag};
use shadow_lang::lexer::comments;
use shadow_lang::lint::{LintConfig, text_at};
use std::collections::HashSet;

#[derive(Debug, Clone, Default)]
pub struct FixOptions {
    pub maybe: bool,
    pub holes: bool,
    pub lints: Option<LintConfig>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppliedFix {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub def: Option<String>,
    pub message: String,
    pub applicability: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub line: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct FixResult {
    pub source: String,
    pub changed: bool,
    pub applied: Vec<AppliedFix>,
    /// What is left after fixing: errors first, then warnings.
    pub remaining: Vec<Value>,
    /// The fixed source checks (it may still have warnings).
    pub checks: bool,
}

fn allowed(a: Option<&str>, o: &FixOptions) -> bool {
    a == Some("machine") || (a == Some("maybe") && o.maybe) || (a == Some("placeholder") && o.holes)
}

fn pos(v: &Value) -> (i64, i64) {
    (v["line"].as_i64().unwrap_or(1), v["col"].as_i64().unwrap_or(1))
}

fn offset(lines: &[usize], p: (i64, i64)) -> i64 {
    let o: usize = lines.iter().take((p.0 - 1).max(0) as usize).map(|l| l + 1).sum();
    o as i64 + p.1 - 1
}

/// Where an edit starts and ends, in a text whose lines are this long.
fn range(lines: &[usize], edit: &Value) -> (i64, i64) {
    let start = pos(&edit["span"]["start"]);
    let end = edit["span"].get("end").filter(|v| !v.is_null()).map(pos).unwrap_or(start);
    (offset(lines, start), offset(lines, end))
}

/// A fix never takes a comment out of the file: of a help whose edits would, only the words stay.
/// It can change what is in one.
fn keep_comments(source: &str, found: &mut [Value]) {
    let lines = line_lengths(source);
    let at = |p: Pos| offset(&lines, (p.line.into(), p.col.into()));
    let comments: Vec<(i64, i64, String)> = comments(source).iter().map(|c| (at(c.start), at(c.end.unwrap_or(c.start)), text_at(source, c))).collect();
    for help in found.iter_mut().filter_map(|d| d.get_mut("help")?.as_array_mut()).flatten().filter_map(Value::as_object_mut) {
        let Some(edits) = help.get("edits").and_then(Value::as_array) else { continue };
        let ranges: Vec<(i64, i64)> = edits.iter().map(|e| range(&lines, e)).collect();
        let is_lost = |(from, _, text): &(i64, i64, String)| {
            ranges.iter().any(|(a, b)| a <= from && from < b) && !edits.iter().any(|e| e["text"].as_str().is_some_and(|t| t.contains(text)))
        };
        if comments.iter().any(is_lost) {
            help.remove("edits");
            help.remove("applicability");
        }
    }
}

fn line_lengths(source: &str) -> Vec<usize> {
    source.split('\n').map(|l| l.encode_utf16().count()).collect()
}

impl Codebase {
    async fn diagnose(&mut self, ns: &NsMap, source: &str, lints: &Option<LintConfig>) -> CbResult<(bool, Vec<Value>)> {
        let req =
            EditRequest { source: Some(source.to_string()), author: "shadow fix".into(), intent: "fix".into(), lints: lints.clone(), ..Default::default() };
        let (checks, mut found) = match self.compute_edit(ns, &req).await {
            Ok(r) => (true, r.warnings),
            Err(e) => {
                let d = to_diag(&e.to_json());
                let errs = d.get("errors").and_then(|x| x.as_array()).filter(|a| !a.is_empty()).cloned();
                (false, errs.unwrap_or_else(|| vec![d]))
            }
        };
        keep_comments(source, &mut found);
        Ok((checks, found))
    }

    pub async fn fix_source(&mut self, ns: &NsMap, source: &str, opts: &FixOptions) -> CbResult<FixResult> {
        let mut fixing = Fixing::new(source, opts);
        while let Some(text) = fixing.next() {
            let (checks, found) = self.diagnose(ns, &text, &opts.lints).await?;
            fixing.look(text, checks, found);
        }
        Ok(fixing.end())
    }
}

/// The way from a source to one with nothing more to fix: `next` gives a text to be checked, and
/// `look` takes what was found.
struct Fixing<'a> {
    source: &'a str,
    opts: &'a FixOptions,
    /// The texts since the last one that could be read further than any before it.
    states: Vec<State>,
    applied: Vec<AppliedFix>,
    /// What gives the next text when applied to the last of `states`.
    chosen: Vec<Chosen>,
    rounds: usize,
    /// How often nothing came of it.
    in_vain: usize,
    /// How much is left after the place where a text can't be read, at the least so far.
    left: i64,
}

impl<'a> Fixing<'a> {
    fn new(source: &'a str, opts: &'a FixOptions) -> Fixing<'a> {
        Fixing { source, opts, states: vec![], applied: vec![], chosen: vec![], rounds: 0, in_vain: 0, left: i64::MAX }
    }

    fn next(&mut self) -> Option<String> {
        while self.rounds < 10 && self.in_vain < 30 {
            let Some(now) = self.states.last() else { return Some(self.source.into()) };
            self.chosen = now.choose(self.opts);
            if self.chosen.is_empty() {
                break;
            }
            let edits: Vec<Value> = self.chosen.iter().flat_map(|c| c.edits.iter().cloned()).collect();
            let next = apply_edits(&now.source, &edits);
            // What leads back to a text that was there before doesn't help, nor does what was
            // applied to that text.
            let Some(back) = self.states.iter().position(|s| s.source == next) else { return Some(next) };
            let tried = self.states[back].choose(self.opts);
            self.back_to(back, tried.into_iter().map(|c| c.key));
        }
        None
    }

    /// Go on from an earlier text, without these fixes.
    fn back_to(&mut self, state: usize, refused: impl IntoIterator<Item = Key>) {
        self.states.truncate(state + 1);
        self.applied.truncate(self.states[state].applied);
        self.states[state].refused.extend(refused);
        self.in_vain += 1;
    }

    fn look(&mut self, source: String, checks: bool, found: Vec<Value>) {
        let chosen = std::mem::take(&mut self.chosen);
        let applied = self.applied.len() + chosen.len();
        let mut after = State { source, checks, found, applied, refused: HashSet::new(), breaking: None, written: vec![] };
        if let Some(now) = self.states.last_mut() {
            let breaks = after.stage() < now.stage();
            if breaks && chosen.len() > 1 {
                now.breaking = Some(chosen.len());
                self.in_vain += 1;
                return;
            }
            let edits = in_order(&now.source, &chosen);
            let written = written(&edits, &chosen, now.applied);
            let useless: Vec<Key> = written.iter().filter(|w| breaks || after.asks_again(w, self.opts).is_some()).map(|w| w.key.clone()).collect();
            if !useless.is_empty() {
                now.refused.extend(useless);
                now.breaking = None;
                self.in_vain += 1;
                return;
            }
            after.written = now.written.iter().map(|w| w.moved(&edits)).chain(written).collect();
            // Text that can't be read has one error at a time, so it isn't given up while less of
            // it is left after each of them. The texts before it aren't needed for that.
            after.refused = now.refused.iter().map(|(id, says, at)| (id.clone(), says.clone(), moved(&edits, *at))).collect();
            after.breaking = now.breaking.and_then(|n| n.checked_sub(chosen.len())).filter(|n| *n > 0);
            // A fix that the ones after it make necessary again doesn't help either.
            let again = after.written.iter().find_map(|w| Some((w.from, w.key.clone(), after.asks_again(w, self.opts)?)));
            if let Some((from, first, again)) = again {
                if let Some(back) = self.states.iter().position(|s| s.applied == from) {
                    return self.back_to(back, [first]);
                }
                after.refused.insert(again);
            }
            let Some(now) = self.states.last() else { return };
            match now.unread() {
                Some(rest) if rest < self.left => {
                    self.left = rest;
                    self.states.clear();
                }
                // With the rest of them it is one round.
                _ if now.breaking.is_some() => {}
                _ => self.rounds += 1,
            }
        }
        self.applied.extend(chosen.into_iter().map(|c| c.fix));
        self.states.push(after);
    }

    fn end(mut self) -> FixResult {
        let last = self.states.pop().expect("the source was looked at");
        let warn = |d: &Value| d["severity"].as_str() == Some("warning");
        let mut remaining: Vec<Value> = last.found.iter().filter(|d| !warn(d)).cloned().collect();
        remaining.extend(last.found.iter().filter(|d| warn(d)).cloned());
        FixResult { changed: last.source != self.source, source: last.source, applied: self.applied, remaining, checks: last.checks }
    }
}

/// Which fix it is of all that there are for a text: the code of its error, what it says, and
/// where it starts.
type Key = (Option<String>, String, i64);

/// What a fix is for: the code of an error, what that says of its place, and what the fix says.
#[derive(Clone, PartialEq)]
struct Asked([Option<String>; 3]);

struct Chosen {
    key: Key,
    asked: Asked,
    edits: Vec<Value>,
    fix: AppliedFix,
}

/// What a fix has written that made a text longer.
struct Written {
    key: Key,
    asked: Asked,
    /// How many fixes led to the text that it was applied to.
    from: usize,
    /// Where that is now, with what later fixes wrote around it.
    at: Vec<(i64, i64)>,
}

impl Written {
    fn moved(&self, edits: &[(Value, (i64, i64), i64)]) -> Written {
        let shift = |is: &dyn Fn(i64, i64) -> bool| edits.iter().filter(|(_, (a, b), _)| is(*a, *b)).map(|(_, (a, b), len)| len - (b - a)).sum::<i64>();
        let place = |(from, to): &(i64, i64)| (from + shift(&|a, b| a < *from && b <= *from), to + shift(&|_, b| b <= *to));
        Written { at: self.at.iter().map(place).collect(), key: self.key.clone(), asked: self.asked.clone(), ..*self }
    }
}

/// A text on the way to the one that is fixed.
struct State {
    source: String,
    checks: bool,
    found: Vec<Value>,
    /// How many fixes led to it.
    applied: usize,
    /// The fixes that don't help here.
    refused: HashSet<Key>,
    /// How many of its fixes, from the first on, hide other errors when applied at once. One of
    /// them does: it is found by applying half of them, and then half of those or of the others.
    breaking: Option<usize>,
    /// What the fixes so far have written.
    written: Vec<Written>,
}

/// What `d` says first that can be applied, with where each of its edits is.
fn applicable<'d>(d: &'d Value, lines: &[usize], o: &FixOptions) -> Option<(&'d Value, Vec<(i64, i64)>)> {
    let help = d["help"].as_array()?.iter().find(|h| allowed(h["applicability"].as_str(), o) && !edits_of(h).is_empty())?;
    Some((help, edits_of(help).iter().map(|e| range(lines, e)).collect()))
}

fn edits_of(help: &Value) -> &[Value] {
    help["edits"].as_array().map_or(&[], Vec::as_slice)
}

fn text(v: &Value) -> Option<String> {
    v.as_str().map(String::from)
}

fn asked(d: &Value, help: &Value) -> Asked {
    Asked([&d["id"], &d["label"], &help["message"]].map(text))
}

fn key(d: &Value, help: &Value, ranges: &[(i64, i64)]) -> Key {
    (text(&d["id"]), text(&help["message"]).unwrap_or_default(), ranges[0].0)
}

impl State {
    /// How far it was looked at. Text that can't be read hides all else that is wrong with it, and
    /// a name that nothing has hides what is wrong with the types.
    fn stage(&self) -> usize {
        let first = self.found.first().and_then(|d| d["code"].as_str()).unwrap_or_default();
        ["parse", "resolve"].iter().position(|code| *code == first).unwrap_or(2)
    }

    /// How much stands after the place where the text can't be read any more, if it can't.
    fn unread(&self) -> Option<i64> {
        let d = self.found.first().filter(|d| d["code"] == "parse")?;
        let lines = line_lengths(&self.source);
        Some(lines.iter().map(|l| *l as i64 + 1).sum::<i64>() - offset(&lines, pos(&d["pos"])))
    }

    /// The fixes to apply next, none of which changes what another one does.
    fn choose(&self, opts: &FixOptions) -> Vec<Chosen> {
        let lines = line_lengths(&self.source);
        let most = self.breaking.map_or(usize::MAX, |n| (n / 2).max(1));
        let mut taken: Vec<(i64, i64)> = vec![];
        let mut chosen = vec![];
        for d in &self.found {
            let Some((help, ranges)) = applicable(d, &lines, opts) else { continue };
            let edits = edits_of(help);
            let key = key(d, help, &ranges);
            let clash = |&(a, b): &(i64, i64)| {
                taken.iter().any(|&(c, end)| (a < end && c < b) || a == c || (a == b && a > c && a < end) || (c == end && c > a && c < b))
            };
            if self.refused.contains(&key) || ranges.iter().any(clash) {
                continue;
            }
            let fix = AppliedFix {
                id: key.0.clone(),
                def: text(&d["def"]),
                message: key.1.clone(),
                applicability: text(&help["applicability"]).unwrap_or_default(),
                line: edits[0]["span"]["start"]["line"].as_i64(),
            };
            taken.extend(ranges);
            chosen.push(Chosen { key, asked: asked(d, help), edits: edits.to_vec(), fix });
            if chosen.len() == most {
                break;
            }
        }
        chosen
    }

    /// The fix that this text asks for where an earlier one was `written` for the same, if it would
    /// only get longer: `Int.toText(Int.toText(x))`. In `List.map(xs, f).map(g)` the second `.map(`
    /// goes, as the first one did.
    fn asks_again(&self, written: &Written, opts: &FixOptions) -> Option<Key> {
        let lines = line_lengths(&self.source);
        let touches = |(a, b): &(i64, i64)| written.at.iter().any(|(from, to)| a <= to && from <= b);
        let takes_nothing_else = |(a, b): &(i64, i64)| a == b || written.at.iter().any(|(from, to)| from <= a && b <= to);
        self.found.iter().find_map(|d| {
            let (help, ranges) = applicable(d, &lines, opts)?;
            let again = asked(d, help) == written.asked && ranges.iter().any(touches) && ranges.iter().all(takes_nothing_else);
            again.then(|| key(d, help, &ranges))
        })
    }
}

/// The edits of some fixes in the order of their places in a text: each with where it is, how long
/// its text is, and how far that moves what comes after it.
fn in_order(source: &str, fixes: &[Chosen]) -> Vec<(Value, (i64, i64), i64)> {
    let lines = line_lengths(source);
    let length = |e: &Value| e["text"].as_str().unwrap_or_default().encode_utf16().count() as i64;
    let mut all: Vec<_> = fixes.iter().flat_map(|c| &c.edits).map(|e| (e.clone(), range(&lines, e), length(e))).collect();
    all.sort_by_key(|(_, at, _)| *at);
    all
}

/// What each of some fixes writes, whose `edits` are applied to the text that `from` fixes led to.
fn written(edits: &[(Value, (i64, i64), i64)], fixes: &[Chosen], from: usize) -> Vec<Written> {
    let mut moved = 0;
    let mut longer = vec![];
    for (e, (a, b), len) in edits {
        let at = a + moved;
        moved += len - (b - a);
        if len > &(b - a) {
            longer.push((e, (at, at + len)));
        }
    }
    let of = |c: &Chosen| longer.iter().filter(|(e, _)| c.edits.contains(e)).map(|(_, at)| *at).collect();
    fixes.iter().map(|c| Written { key: c.key.clone(), asked: c.asked.clone(), from, at: of(c) }).collect()
}

/// Where that is which was at `place`.
fn moved(edits: &[(Value, (i64, i64), i64)], place: i64) -> i64 {
    place + edits.iter().take_while(|(_, (_, to), _)| *to <= place).map(|(_, (from, to), len)| len - (to - from)).sum::<i64>()
}

/// A small line diff for `--dry-run`: `-` old lines, `+` new lines, with a line of context.
pub fn line_diff(a: &str, b: &str, file: &str) -> String {
    let x: Vec<&str> = a.split('\n').collect();
    let y: Vec<&str> = b.split('\n').collect();
    let (n, m) = (x.len(), y.len());
    let mut lcs = vec![vec![0usize; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            lcs[i][j] = if x[i] == y[j] { lcs[i + 1][j + 1] + 1 } else { lcs[i + 1][j].max(lcs[i][j + 1]) };
        }
    }
    let mut ops: Vec<(char, &str, usize)> = vec![];
    let (mut i, mut j) = (0, 0);
    while i < n || j < m {
        if i < n && j < m && x[i] == y[j] {
            ops.push((' ', x[i], j + 1));
            i += 1;
            j += 1;
        } else if i < n && (j >= m || lcs[i + 1][j] >= lcs[i][j + 1]) {
            ops.push(('-', x[i], j + 1));
            i += 1;
        } else {
            j += 1;
            ops.push(('+', y[j - 1], j));
        }
    }
    let mut out = vec![format!("--- {file}"), format!("+++ {file} (fixed)")];
    let mut last_shown: i64 = -2;
    for k in 0..ops.len() {
        let near = ops[k.saturating_sub(1)..(k + 2).min(ops.len())].iter().any(|q| q.0 != ' ');
        if !near {
            continue;
        }
        if k as i64 > last_shown + 1 {
            out.push(format!("@@ line {} @@", ops[k].2));
        }
        out.push(format!("{}{}", ops[k].0, ops[k].1));
        last_shown = k as i64;
    }
    out.join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// An error whose fix writes `text` in place of the first `old`.
    fn error(source: &str, code: &str, old: &str, text: &str) -> Option<Value> {
        let at = source.find(old)? + 1;
        let span = json!({ "start": { "line": 1, "col": at }, "end": { "line": 1, "col": at + old.len() } });
        let help = json!({ "message": format!("{old} to {text}"), "applicability": "maybe", "edits": [{ "span": span, "text": text }] });
        Some(json!({ "id": "S0001", "code": code, "pos": span["start"], "help": [help] }))
    }

    /// What becomes of `source` where `found` says what is wrong with a text, and the fixes that it took.
    fn fixed(source: &str, found: impl Fn(&str) -> Vec<Option<Value>>) -> (String, Vec<String>) {
        let opts = FixOptions { maybe: true, ..Default::default() };
        let mut fixing = Fixing::new(source, &opts);
        let mut looks = 0;
        while let Some(text) = fixing.next() {
            looks += 1;
            assert!(looks < 100, "{source} goes on as {text}");
            let found: Vec<Value> = found(&text).into_iter().flatten().collect();
            fixing.look(text, found.is_empty(), found);
        }
        let end = fixing.end();
        (end.source, end.applied.into_iter().map(|f| f.message).collect())
    }

    #[test]
    fn a_fix_that_asks_for_itself_again_is_left_out() {
        let (text, applied) = fixed("a b", |t| vec![error(t, "type", "a", "f(a)"), error(t, "type", "b", "c")]);
        assert_eq!((text.as_str(), applied), ("a c", vec!["b to c".to_string()]));
    }

    /// An error whose fix calls `f` with what stands before `end`, and drops that. `""`: with all of it.
    fn call(source: &str, label: &str, f: &str, end: &str) -> Option<Value> {
        let at = if end.is_empty() { source.len() } else { source.find(end)? } + 1;
        let edit =
            |from: usize, to: usize, text: &str| json!({ "span": { "start": { "line": 1, "col": from }, "end": { "line": 1, "col": to } }, "text": text });
        let help = json!({ "message": format!("call {f}"), "applicability": "maybe", "edits": [edit(1, 1, &format!("{f}(")), edit(at, at + end.len(), ")")] });
        Some(json!({ "id": "S0001", "code": "type", "label": label, "pos": { "line": 1, "col": 1 }, "help": [help] }))
    }

    /// `a`, `f(a)`, `g(f(a))`, and so on.
    #[test]
    fn fixes_that_lead_to_each_other_are_left_out() {
        let next = |t: &str| if t.starts_with("f(") { call(t, "no g", "g", "") } else { call(t, "no f", "f", "") };
        let (text, applied) = fixed("a", |t| vec![next(t)]);
        assert_eq!((text.as_str(), applied), ("a", vec![]));
        // The others are applied all the same.
        let (text, applied) = fixed("a b", |t| vec![next(t), error(t, "type", "b", "c")]);
        assert_eq!((text.as_str(), applied), ("a c", vec!["b to c".to_string()]));
    }

    #[test]
    fn one_after_the_other_is_not_the_same_again() {
        // `x.map(..).map(..)`
        let (text, applied) = fixed("x.m.m.m", |t| vec![call(t, "no methods", "m", ".m")]);
        assert_eq!((text.as_str(), applied.len()), ("m(m(m(x)))", 3));
        // `Some(Some(1))`
        let (text, applied) = fixed("a", |t| vec![call(t, &format!("{} more", 3 - t.len() / 3), "f", "").filter(|_| t.len() < 10)]);
        assert_eq!((text.as_str(), applied.len()), ("f(f(f(a)))", 3));
    }

    #[test]
    fn a_fix_that_leads_back_is_left_out() {
        let (text, applied) = fixed("a", |t| vec![error(t, "type", "a", "x"), error(t, "type", "x", "y"), error(t, "type", "y", "a")]);
        assert_eq!((text.as_str(), applied), ("a", vec![]));
        // It comes back to a text that has the fixes which do help.
        let (text, applied) = fixed("a b", |t| vec![error(t, "type", "a", "x"), error(t, "type", "x", "a"), error(t, "type", "b", "c")]);
        assert_eq!((text.as_str(), applied), ("x c", vec!["a to x".to_string(), "b to c".to_string()]));
    }

    /// It would hide the other errors.
    #[test]
    fn a_fix_after_which_less_can_be_checked_is_left_out() {
        for hides in ["parse", "resolve"] {
            let (text, applied) = fixed("abcdefghijklmnopqrstuvwxyz", |t| match error(t, hides, "!", "?") {
                Some(first) => vec![Some(first)],
                None => ('a'..='z').map(|c| error(t, "type", &c.to_string(), if "cqx".contains(c) { "!" } else { "." })).collect(),
            });
            assert_eq!((text.as_str(), applied.len()), ("..c.............q......x..", 23), "{hides}");
        }
    }

    /// Such a text has one error at a time.
    #[test]
    fn a_text_that_cannot_be_read_is_fixed_to_its_end() {
        let (text, applied) = fixed(&"a;".repeat(40), |t| vec![error(t, "parse", ";", ",")]);
        assert_eq!((text, applied.len()), ("a,".repeat(40), 40));
        // Unless a fix gets it no further.
        let (text, _) = fixed("a", |t| vec![error(t, "parse", "a", &format!("{}a", "b".repeat(t.len() % 3 + 1)))]);
        assert!(text.len() < 40, "{text}");
    }
}
