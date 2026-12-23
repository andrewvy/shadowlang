//! `shadow fix`: apply the suggestions that are safe
//! to apply, like `cargo fix`. The source is checked as a patch against a branch
//! without moving anything; every diagnostic whose help carries edits with an
//! allowed applicability is applied (non-overlapping edits, first come first
//! served), and the result is checked again until nothing more applies.

use crate::{CbResult, Codebase, EditRequest, NsMap};
use serde::Serialize;
use serde_json::Value;
use shadow_core::error::Pos;
use shadow_lang::diagnostics::{apply_edits, to_diag};
use shadow_lang::lexer::comments;
use shadow_lang::lint::{LintConfig, text_at};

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
        let mut applied: Vec<AppliedFix> = vec![];
        let mut src = source.to_string();
        let mut last = self.diagnose(ns, &src, &opts.lints).await?;
        // Text that doesn't parse has one error at a time, so it isn't given up while each of them is
        // further down than the one before.
        let (mut rounds, mut reached) = (0, (0, 0));
        while rounds < 10 {
            match last.1.first().filter(|d| d["code"] == "parse").map(|d| pos(&d["pos"])) {
                Some(at) if at > reached => reached = at,
                _ => rounds += 1,
            }
            let lines = line_lengths(&src);
            let mut taken: Vec<(i64, i64)> = vec![];
            let mut edits: Vec<Value> = vec![];
            for d in &last.1 {
                let helps = d.get("help").and_then(|h| h.as_array()).cloned().unwrap_or_default();
                let Some(h) = helps.iter().find(|x| allowed(x["applicability"].as_str(), opts) && x["edits"].as_array().is_some_and(|e| !e.is_empty())) else {
                    continue;
                };
                let hs = h["edits"].as_array().unwrap();
                let ranges: Vec<(i64, i64)> = hs.iter().map(|e| range(&lines, e)).collect();
                let clash = ranges
                    .iter()
                    .any(|&(a, b)| taken.iter().any(|&(c, d2)| (a < d2 && c < b) || a == c || (a == b && a > c && a < d2) || (c == d2 && c > a && c < b)));
                if clash {
                    continue;
                }
                taken.extend(ranges);
                edits.extend(hs.iter().cloned());
                applied.push(AppliedFix {
                    id: d["id"].as_str().map(String::from),
                    def: d["def"].as_str().map(String::from),
                    message: h["message"].as_str().unwrap_or("").to_string(),
                    applicability: h["applicability"].as_str().unwrap_or("").to_string(),
                    line: hs[0]["span"]["start"]["line"].as_i64(),
                });
            }
            if edits.is_empty() {
                break;
            }
            let next = apply_edits(&src, &edits);
            if next == src {
                break;
            }
            src = next;
            last = self.diagnose(ns, &src, &opts.lints).await?;
        }
        let warn = |d: &Value| d["severity"].as_str() == Some("warning");
        let mut remaining: Vec<Value> = last.1.iter().filter(|d| !warn(d)).cloned().collect();
        remaining.extend(last.1.iter().filter(|d| warn(d)).cloned());
        Ok(FixResult { changed: src != source, source: src, applied, remaining, checks: last.0 })
    }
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
