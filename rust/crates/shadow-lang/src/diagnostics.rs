//! Diagnostics: one error shape, rendered
//! for people, editors and agents, the way rustc does it. A diagnostic here is
//! its JSON form (`ShadowError::to_json`, or a lint finding); columns and
//! lengths count UTF-16 code units, as editors and the LSP do.

use serde::Deserialize;
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_core::text::{escape, unseen, written_out};
use std::collections::HashSet;
use std::sync::OnceLock;

#[derive(Debug, Clone, Deserialize)]
pub struct IndexEntry {
    pub title: String,
    /// Long form for `shadow explain`: what it means, a failing example, the fix.
    pub text: String,
    /// One line for agents: what to do next.
    pub next: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LintText {
    pub group: String,
    pub summary: String,
    pub text: String,
}

#[derive(Debug, Deserialize)]
pub struct Index {
    pub errors: Vec<(String, IndexEntry)>,
    pub lints: Vec<(String, LintText)>,
}

/// The error index and the lints' long texts (data/diagnostics.json; edit it there).
pub fn index() -> &'static Index {
    static I: OnceLock<Index> = OnceLock::new();
    I.get_or_init(|| serde_json::from_str(include_str!("../data/diagnostics.json")).expect("diagnostics.json"))
}

fn error_entry(id: &str) -> Option<&'static IndexEntry> {
    index().errors.iter().find(|(k, _)| k == id).map(|(_, e)| e)
}

fn lint_entry(id: &str) -> Option<&'static LintText> {
    index().lints.iter().find(|(k, _)| k == id).map(|(_, e)| e)
}

fn s<'a>(d: &'a Value, k: &str) -> Option<&'a str> {
    d.get(k).and_then(|v| v.as_str())
}

/// JavaScript truthiness of a field.
fn truthy(d: &Value, k: &str) -> bool {
    match d.get(k) {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => !s.is_empty(),
        Some(Value::Number(n)) => n.as_f64().is_some_and(|f| f != 0.0),
        _ => true,
    }
}

fn arr<'a>(d: &'a Value, k: &str) -> &'a [Value] {
    d.get(k).and_then(|v| v.as_array()).map_or(&[], |a| a.as_slice())
}

/// Give an error a stable code from its category and message, for errors raised without one.
pub fn classify(d: &Value) -> String {
    if let Some(id) = s(d, "id") {
        return id.to_string();
    }
    let m = s(d, "message").unwrap_or("");
    let id = match s(d, "code").unwrap_or("") {
        "parse" => "S0100",
        "resolve" => {
            if m.starts_with("unknown name") {
                "S0201"
            } else if m.starts_with("unknown type") || m.starts_with("unknown record type") {
                "S0202"
            } else if m.starts_with("unknown constructor") {
                "S0203"
            } else if m.contains("ambiguous") {
                "S0204"
            } else if m.contains("twice") || m.contains("duplicate") {
                "S0205"
            } else if m.contains("mutually recursive") {
                "S0310"
            } else if m.contains("type argument") {
                "S0302"
            } else {
                "S0201"
            }
        }
        "type" => {
            if m.contains("unknown effect") {
                "S0402"
            } else {
                "S0302"
            }
        }
        "effect" => "S0401",
        "check" => return arr(d, "errors").first().map_or("S0302".to_string(), classify),
        "stale" => "S0501",
        "conflict" => "S0502",
        "dangling" => "S0503",
        "missing" => {
            if m.contains("environment") {
                "S0602"
            } else if m.contains("no definition named") || m.contains("no such name") || m.contains("no test named") {
                "S0201"
            } else {
                "S0504"
            }
        }
        "exists" => "S0505",
        "contention" => "S0506",
        "raced" => "S0605",
        "blocked" => "S0601",
        "auth" => "S0603",
        "policy" => "S0604",
        "pending" => "S0606",
        "rejected" => "S0611",
        "trust" => "S0607",
        "guard" => "S0608",
        "integrity" => "S0609",
        "newer" => "S0612",
        "store" => "S0610",
        "config" => "S0402",
        "hole" => "S0701",
        "denied" => "S0702",
        "fuel" => "S0703",
        "lib" => "S0906",
        "runtime" | "divergent" => "S0704",
        _ => "S0801",
    };
    id.to_string()
}

/// The diagnostic with its id filled in, and the same for the errors it carries.
pub fn to_diag(d: &Value) -> Value {
    let mut d = d.clone();
    if d.get("id").is_none_or(|v| v.is_null()) {
        let id = classify(&d);
        d["id"] = json!(id);
    }
    if let Some(es) = d.get("errors").and_then(|e| e.as_array()).cloned() {
        d["errors"] = Value::Array(es.iter().map(to_diag).collect());
    }
    d
}

fn group_doc(g: &str) -> &'static str {
    crate::lint::GROUPS.iter().find(|x| x.0 == g).map_or("", |x| x.2)
}

/// `shadow explain <id>`: an error code (S0302, also e0302) or a lint name.
pub fn explain(id: &str) -> Option<String> {
    let name = id.replace('-', "_");
    if let Some(l) = lint_entry(&name) {
        let (level, _) = crate::lint::level_of(&name, None, &Default::default());
        return Some(format!(
            "{name}: {}\n\ngroup: {} ({}); default level: {}\n\n{}\n\nChange its level with `shadow lint set {name} allow|warn|deny`, or allow it for one definition with `shadow lint allow {name} --in <name> --reason \"..\"`.",
            l.summary,
            l.group,
            group_doc(&l.group),
            level.as_str(),
            l.text
        ));
    }
    let up = id.to_uppercase();
    let key = match up.strip_prefix('E') {
        Some(rest) => format!("S{rest}"),
        None => up,
    };
    let e = error_entry(&key)?;
    Some(format!("{key}: {}\n\n{}", e.title, e.text))
}

fn pad_end(s: &str, n: usize) -> String {
    let len = s.encode_utf16().count();
    if len >= n { s.to_string() } else { format!("{s}{}", " ".repeat(n - len)) }
}

pub fn explain_index() -> String {
    let mut out: Vec<String> = index().errors.iter().map(|(k, e)| format!("{k}  {}", e.title)).collect();
    out.push(String::new());
    out.push("Lints (shadow lint list shows their levels):".into());
    out.extend(index().lints.iter().map(|(k, l)| format!("{} {}", pad_end(k, 20), l.summary)));
    out.join("\n")
}

fn has_edits(h: &Value) -> bool {
    !arr(h, "edits").is_empty()
}

/// One line for an agent: the next thing to do.
pub fn next_step(d: &Value) -> String {
    let helps = arr(d, "help");
    if truthy(d, "lint") && s(d, "severity") == Some("warning") {
        if let Some(f) = helps.iter().find(|h| has_edits(h)) {
            return format!(
                "{} ({})",
                s(f, "message").unwrap_or(""),
                if s(f, "applicability") == Some("machine") { "safe to apply as is" } else { "check it first" }
            );
        }
        return format!("optional: {}", helps.first().and_then(|h| s(h, "message")).unwrap_or("see the label"));
    }
    if let Some(m) = helps.iter().find(|h| s(h, "applicability") == Some("machine") && has_edits(h)) {
        return format!("{} (safe to apply as is)", s(m, "message").unwrap_or(""));
    }
    let id = s(d, "id").map(|x| x.to_string()).unwrap_or_else(|| classify(d));
    error_entry(&id).map_or("read the message and help above".to_string(), |e| e.next.clone())
}

// ---------- rendering ----------

#[derive(Debug, Clone, Default)]
pub struct RenderOpts<'a> {
    pub source: Option<&'a str>,
    pub file: Option<&'a str>,
    /// Others that a diagnostic may name as its `file`, each with its text.
    pub files: &'a [(String, String)],
    pub color: bool,
}

impl<'a> RenderOpts<'a> {
    /// With the files that an error knows.
    pub fn of(e: &'a ShadowError, color: bool) -> RenderOpts<'a> {
        RenderOpts { source: e.source.as_deref(), file: e.file.as_deref(), files: &e.files, color }
    }

    /// The file that a diagnostic is in, and its text.
    fn file_of(&self, d: &Value) -> (Option<&'a str>, Option<&'a str>) {
        match s(d, "file").and_then(|name| self.files.iter().find(|(file, _)| file == name)) {
            Some((file, text)) => (Some(file), Some(text)),
            None => (self.file, self.source),
        }
    }
}

#[derive(Clone, Copy)]
enum Style {
    Red,
    Yellow,
    Blue,
    Cyan,
    Bold,
    Green,
}

fn paint(on: bool, st: Style, s: &str) -> String {
    if !on {
        return s.to_string();
    }
    let code = match st {
        Style::Red => "1;31",
        Style::Yellow => "1;33",
        Style::Blue => "1;34",
        Style::Cyan => "1;36",
        Style::Bold => "1",
        Style::Green => "1;32",
    };
    format!("\x1b[{code}m{s}\x1b[0m")
}

fn u16s(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

fn from16(s: &[u16]) -> String {
    String::from_utf16_lossy(s)
}

/// A line of source with what nobody sees written out, so that a mark can point at it.
struct Shown {
    text: String,
    /// After which column that takes more room than it does in the source, and how much.
    wider: Vec<(i64, i64)>,
}

impl Shown {
    fn of(line: &[u16]) -> Shown {
        let whole = from16(line);
        // The end of a line that ends as on Windows.
        let (line, end) = whole.strip_suffix('\r').map_or((&*whole, ""), |line| (line, "\r"));
        let wider = unseen(line).map(|(i, c)| (u16s(&line[..i]).len() as i64 + 1, (escape(c).len() - c.len_utf16()) as i64)).collect();
        Shown { text: format!("{}{end}", written_out(line, escape)), wider }
    }

    /// Where a column of the source is.
    fn col(&self, col: i64) -> i64 {
        col + self.wider.iter().take_while(|(at, _)| *at < col).map(|(_, by)| by).sum::<i64>()
    }
}

#[derive(Clone, Copy, Debug)]
struct P {
    line: i64,
    col: i64,
}

fn pos(v: &Value) -> Option<P> {
    Some(P { line: v.get("line")?.as_i64()?, col: v.get("col")?.as_i64()? })
}

#[derive(Clone, Copy, Debug)]
struct Sp {
    start: P,
    end: Option<P>,
}

fn span(v: &Value) -> Option<Sp> {
    Some(Sp { start: pos(v.get("start")?)?, end: v.get("end").and_then(pos) })
}

/// UTF-16 offset of a 1-based position in `lines`.
fn offset_of(lines: &[Vec<u16>], p: P) -> i64 {
    let mut o: i64 = 0;
    for l in lines.iter().take((p.line - 1).max(0) as usize) {
        o += l.len() as i64 + 1;
    }
    o + p.col - 1
}

/// Apply edits to a source text. Edits must not overlap.
pub fn apply_edits(source: &str, edits: &[Value]) -> String {
    let lines: Vec<Vec<u16>> = source.split('\n').map(u16s).collect();
    let mut ranges: Vec<(i64, i64, String)> = edits
        .iter()
        .filter_map(|e| {
            let sp = span(e.get("span")?)?;
            Some((offset_of(&lines, sp.start), offset_of(&lines, sp.end.unwrap_or(sp.start)), s(e, "text").unwrap_or("").to_string()))
        })
        .collect();
    ranges.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut out = u16s(source);
    for (from, to, text) in ranges {
        let n = out.len() as i64;
        let f = from.clamp(0, n) as usize;
        let t = to.clamp(0, n) as usize;
        let mut next: Vec<u16> = out[..f].to_vec();
        next.extend(text.encode_utf16());
        next.extend_from_slice(&out[t..]);
        out = next;
    }
    from16(&out)
}

struct Mark {
    line: i64,
    from: i64,
    to: i64,
    text: String,
    primary: bool,
}

fn mark_for(sp: Sp, text: &str, primary: bool, lines: &[Vec<u16>]) -> Mark {
    let line = sp.start.line;
    let src_len = lines.get((line - 1).max(0) as usize).map_or(0, |l| l.len()) as i64;
    let from = sp.start.col;
    let mut to = match sp.end {
        Some(e) if e.line == line => e.col,
        Some(_) => src_len + 1,
        None => from + 1,
    };
    if to <= from {
        to = from + 1;
    }
    Mark { line, from, to, text: text.to_string(), primary }
}

fn rep(c: &str, n: i64) -> String {
    c.repeat(n.max(0) as usize)
}

fn js_trim16(l: &[u16]) -> (usize, usize) {
    // (leading whitespace count, trimmed length) by JavaScript's notion of whitespace
    let s = from16(l);
    let lead = s.chars().take_while(|c| c.is_whitespace() || *c == '\u{feff}').map(|c| c.len_utf16()).sum::<usize>();
    let trimmed = s.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    (lead, trimmed.encode_utf16().count())
}

struct Gutter {
    pad: usize,
    color: bool,
}

impl Gutter {
    fn g(&self, n: Option<i64>) -> String {
        let t = match n {
            None => " ".repeat(self.pad),
            Some(n) => {
                let s = n.to_string();
                format!("{}{s}", " ".repeat(self.pad.saturating_sub(s.len())))
            }
        };
        paint(self.color, Style::Blue, &format!("{t} |"))
    }
}

/// Whether `shadow explain` has more to say about a code than the error itself. A command used
/// wrongly, or one that couldn't be carried out here, has only a code of its kind.
fn says_more(id: &str) -> bool {
    !matches!(id, "S0801" | "S0802")
}

/// Render one diagnostic the way rustc does.
pub fn render(input: &Value, opts: &RenderOpts) -> String {
    let d = to_diag(input);
    let c = opts.color;
    let (file, source) = opts.file_of(&d);
    let lines: Option<Vec<Vec<u16>>> = source.map(|s| s.split('\n').map(u16s).collect());
    let sev = s(&d, "severity").unwrap_or("error");
    let mut out: Vec<String> = vec![];
    let id = s(&d, "id").filter(|i| says_more(i)).map(|i| format!("[{i}]")).unwrap_or_default();
    out.push(format!(
        "{}{}",
        paint(c, if sev == "error" { Style::Red } else { Style::Yellow }, &format!("{sev}{id}")),
        paint(c, Style::Bold, &format!(": {}", s(&d, "message").unwrap_or("")))
    ));
    let sp = d.get("span").and_then(span).or_else(|| d.get("pos").and_then(pos).map(|p| Sp { start: p, end: None }));
    let labels = arr(&d, "labels");
    let mut marks: Vec<Mark> = vec![];
    if let (Some(lines), Some(sp)) = (&lines, sp) {
        marks.push(mark_for(sp, s(&d, "label").unwrap_or(""), true, lines));
        for l in labels {
            if let Some(ls) = l.get("span").and_then(span) {
                marks.push(mark_for(ls, s(l, "message").unwrap_or(""), false, lines));
            }
        }
    }
    let helps = arr(&d, "help");
    let mut max_line: i64 = 0;
    for m in &marks {
        max_line = max_line.max(m.line);
    }
    for h in helps {
        for e in arr(h, "edits") {
            if let Some(es) = e.get("span").and_then(span) {
                max_line = max_line.max(es.end.unwrap_or(es.start).line + 3);
            }
        }
    }
    let pad = (if max_line == 0 { 1 } else { max_line }).to_string().len();
    let gut = Gutter { pad, color: c };
    let pads = " ".repeat(pad);
    let def = s(&d, "def").filter(|x| !x.is_empty());
    if let Some(sp) = sp {
        // Without a file, it is the lines of the definition.
        let within = file.and(def).map_or(String::new(), |d| format!("  (in `{d}`)"));
        let of = file.or(def).unwrap_or("<input>");
        out.push(format!("{pads}{} {of}:{}:{}{within}", paint(c, Style::Blue, "-->"), sp.start.line, sp.start.col));
    } else if let Some(def) = def {
        out.push(format!("{pads}{} in `{def}`", paint(c, Style::Blue, "-->")));
    }
    if let (false, Some(lines)) = (marks.is_empty(), &lines) {
        out.push(gut.g(None));
        let mut by_line: Vec<i64> = marks.iter().map(|m| m.line).collect::<HashSet<_>>().into_iter().collect();
        by_line.sort();
        let mut prev = 0;
        for ln in by_line {
            if prev != 0 && ln > prev + 1 {
                out.push(paint(c, Style::Blue, "..."));
            }
            prev = ln;
            let line = Shown::of(lines.get((ln - 1).max(0) as usize).map_or(&[], |l| l));
            out.push(format!("{} {}", gut.g(Some(ln)), line.text.replace('\t', " ")));
            let mut here: Vec<&Mark> = marks.iter().filter(|m| m.line == ln).collect();
            here.sort_by(|a, b| b.primary.cmp(&a.primary).then(a.from.cmp(&b.from)));
            for m in here {
                let ch = if m.primary { "^" } else { "-" };
                let st = if m.primary { if sev == "error" { Style::Red } else { Style::Yellow } } else { Style::Blue };
                let (from, to) = (line.col(m.from), line.col(m.to));
                let body = format!("{}{}", rep(ch, to - from), if m.text.is_empty() { String::new() } else { format!(" {}", m.text) });
                out.push(format!("{} {}{}", gut.g(None), rep(" ", from - 1), paint(c, st, &body)));
            }
        }
        out.push(gut.g(None));
    } else {
        if let Some(l) = s(&d, "label") {
            out.push(format!("{pads} {} {l}", paint(c, Style::Blue, "=")));
        }
        for l in labels {
            let line = l.get("span").and_then(span).map_or(0, |s| s.start.line);
            out.push(format!("{pads} {} {} (line {line})", paint(c, Style::Blue, "="), s(l, "message").unwrap_or("")));
        }
    }
    for n in arr(&d, "notes") {
        out.push(format!("{pads} {} {}: {}", paint(c, Style::Blue, "="), paint(c, Style::Bold, "note"), n.as_str().unwrap_or("")));
    }
    for h in helps {
        out.push(format!("{}: {}", paint(c, Style::Cyan, "help"), s(h, "message").unwrap_or("")));
        let edits = arr(h, "edits");
        if let (false, Some(src), Some(lines)) = (edits.is_empty(), source, &lines) {
            out.extend(render_fix(src, lines, edits, &gut, c));
        }
    }
    out.join("\n")
}

fn render_fix(source: &str, lines: &[Vec<u16>], edits: &[Value], gut: &Gutter, c: bool) -> Vec<String> {
    let fixed: Vec<Vec<u16>> = apply_edits(source, edits).split('\n').map(u16s).collect();
    let spans: Vec<Sp> = edits.iter().filter_map(|e| e.get("span").and_then(span)).collect();
    let first = spans.iter().map(|s| s.start.line).min().unwrap_or(1);
    let last_old = spans.iter().map(|s| s.end.unwrap_or(s.start).line).max().unwrap_or(first);
    let last_new = (fixed.len() as i64).min(last_old + (fixed.len() as i64 - lines.len() as i64));
    let line_at = |ls: &[Vec<u16>], n: i64| -> Vec<u16> { if n >= 1 { ls.get(n as usize - 1).cloned().unwrap_or_default() } else { vec![] } };
    let mut out = vec![gut.g(None)];
    let e0 = &edits[0];
    let s0 = spans.first().copied();
    if let (1, Some(s0)) = (edits.len(), s0)
        && s(e0, "text") == Some("")
        && s0.start.col == 1
        && s0.end.is_some_and(|e| e.col == 1 && e.line > first)
    {
        // Whole lines removed: show them, marked.
        let end = s0.end.unwrap().line;
        let mut n = first;
        while n < end && n < first + 8 {
            let l = line_at(lines, n);
            let (lead, tl) = js_trim16(&l);
            out.push(format!("{} {}", gut.g(Some(n)), from16(&l)));
            out.push(format!(
                "{} {}{}{}",
                gut.g(None),
                " ".repeat(lead),
                paint(c, Style::Red, &"-".repeat(tl.max(1))),
                if n == first { " remove this line" } else { "" }
            ));
            n += 1;
        }
        return out;
    }
    if first == last_old && last_new == first {
        let before = line_at(lines, first);
        let after = line_at(&fixed, first);
        let (mut pre, mut suf): (i64, i64) = (0, 0);
        let one = if spans.len() == 1 && edits.len() == 1 && spans[0].end.unwrap_or(spans[0].start).line == first { Some(spans[0]) } else { None };
        let (bl, al) = (before.len() as i64, after.len() as i64);
        if let Some(one) = one {
            // A single edit: mark exactly what it replaces, not the shortest textual difference.
            pre = one.start.col - 1;
            suf = bl - (one.end.unwrap_or(one.start).col - 1);
        } else {
            while pre < bl && pre < al && before[pre as usize] == after[pre as usize] {
                pre += 1;
            }
            while suf < bl - pre && suf < al - pre && before[(bl - 1 - suf) as usize] == after[(al - 1 - suf) as usize] {
                suf += 1;
            }
        }
        let removed = bl - pre - suf;
        let added = al - pre - suf;
        let line = Shown::of(if added == 0 { &before } else { &after });
        let from = line.col(pre + 1);
        let marks = line.col(pre + 1 + if added == 0 { removed } else { added }) - from;
        out.push(format!("{} {}", gut.g(Some(first)), line.text));
        let (mark, style, says) = match (added, removed) {
            (0, _) => (rep("-", marks.max(1)), Style::Red, " remove this"),
            (_, 0) => (rep("+", marks), Style::Green, ""),
            _ => (rep("~", marks), Style::Green, ""),
        };
        out.push(format!("{} {}{}{says}", gut.g(None), rep(" ", from - 1), paint(c, style, &mark)));
    } else {
        let mut n = first;
        while n <= first.max(last_new) && n < first + 8 {
            out.push(format!("{} {}", gut.g(Some(n)), Shown::of(&line_at(&fixed, n)).text));
            n += 1;
        }
        out.push(gut.g(None));
    }
    out
}

/// Render an error and any per-definition errors it carries (a rejected patch),
/// then a summary and where to read more, like rustc's closing lines.
pub fn render_all(input: &Value, opts: &RenderOpts) -> String {
    let d = to_diag(input);
    let c = opts.color;
    let mut parts: Vec<String> = vec![];
    let mut ids: Vec<String> = vec![];
    let mut add = |id: Option<&str>| {
        if let Some(i) = id
            && !ids.iter().any(|x| x == i)
        {
            ids.push(i.to_string());
        }
    };
    let errors = arr(&d, "errors");
    if !errors.is_empty() {
        for e in errors {
            parts.push(render(e, opts));
            add(s(e, "id"));
        }
        let n = errors.len();
        let pl = if n == 1 { "" } else { "s" };
        let what = match s(&d, "message") {
            Some(m) if s(&d, "code") == Some("stale") => m.into(),
            _ if truthy(&d, "lintDenied") => format!("{n} lint error{pl} (set to deny); nothing was saved"),
            _ => format!("{n} definition{pl} failed to check; nothing was saved"),
        };
        let mut end = vec![format!("{}{}", paint(c, Style::Red, "error"), paint(c, Style::Bold, &format!(": {what}")))];
        end.extend(
            arr(&d, "notes").iter().map(|n| format!("  {} {}: {}", paint(c, Style::Blue, "="), paint(c, Style::Bold, "note"), n.as_str().unwrap_or(""))),
        );
        end.extend(arr(&d, "help").iter().map(|h| format!("{}: {}", paint(c, Style::Cyan, "help"), s(h, "message").unwrap_or(""))));
        parts.push(end.join("\n"));
    } else {
        parts.push(render(&d, opts));
        add(s(&d, "id"));
    }
    let list: Vec<&String> = ids.iter().filter(|i| says_more(i) && (error_entry(i).is_some() || lint_entry(i).is_some())).collect();
    if list.len() == 1 {
        parts.push(format!("For more information about this error, try `shadow explain {}`.", list[0]));
    } else if list.len() > 1 {
        let all: Vec<&str> = list.iter().map(|s| s.as_str()).collect();
        parts.push(format!(
            "Some errors have detailed explanations: {}.\nFor more information about an error, try `shadow explain {}`.",
            all.join(", "),
            list[0]
        ));
    }
    parts.join("\n\n")
}

/// JSON for `--json` and MCP: the diagnostic with `rendered` (plain text) and `next`.
pub fn diagnostic_json(input: &Value, opts: &RenderOpts) -> Value {
    let mut d = to_diag(input);
    let plain = RenderOpts { color: false, ..opts.clone() };
    let next = next_step(arr(&d, "errors").first().unwrap_or(&d));
    d["rendered"] = json!(render_all(input, &plain));
    d["next"] = json!(next);
    d
}

/// Render lint warnings after a successful edit, ending with Cargo's summary line:
/// how many warnings, and how many `shadow fix` can apply on its own.
pub fn render_warnings(warnings: &[Value], opts: &RenderOpts, fixable: Option<&str>) -> String {
    if warnings.is_empty() {
        return String::new();
    }
    let mut parts: Vec<String> = warnings.iter().map(|w| render(w, opts)).collect();
    let n = warnings.len();
    let fixes = warnings.iter().filter(|w| arr(w, "help").iter().any(|h| s(h, "applicability") == Some("machine") && has_edits(h))).count();
    let file = opts.file.unwrap_or("<input>");
    let hint = match fixable {
        Some(f) if fixes > 0 && !f.is_empty() => format!(" (run `shadow fix {f}` to apply {fixes} suggestion{})", if fixes == 1 { "" } else { "s" }),
        _ => String::new(),
    };
    parts.push(format!(
        "{}{}",
        paint(opts.color, Style::Yellow, "warning"),
        paint(opts.color, Style::Bold, &format!(": `{file}` generated {n} warning{}{hint}", if n == 1 { "" } else { "s" }))
    ));
    parts.join("\n\n")
}

// ---------- close matches for things the store knows ----------

fn edit_distance(a: &str, b: &str) -> usize {
    let (a, b) = (u16s(a), u16s(b));
    let mut d = vec![vec![0usize; b.len() + 1]; a.len() + 1];
    for (i, row) in d.iter_mut().enumerate() {
        row[0] = i;
    }
    d[0] = (0..=b.len()).collect();
    for i in 1..=a.len() {
        for j in 1..=b.len() {
            d[i][j] = (d[i - 1][j] + 1).min(d[i][j - 1] + 1).min(d[i - 1][j - 1] + usize::from(a[i - 1] != b[j - 1]));
        }
    }
    d[a.len()][b.len()]
}

/// Up to three known names close to `name`, closest first.
pub fn close_matches(name: &str, known: &[String]) -> Vec<String> {
    let limit = 2i64.max(name.encode_utf16().count() as i64 / 3);
    let mut scored: Vec<(i64, &String)> = known
        .iter()
        .map(|k| (edit_distance(&name.to_lowercase(), &k.to_lowercase()) as i64 - i64::from(k.starts_with(name) || name.starts_with(k.as_str())), k))
        .filter(|(s, _)| *s <= limit)
        .collect();
    scored.sort_by_key(|x| x.0);
    scored.into_iter().take(3).map(|(_, k)| k.clone()).collect()
}
