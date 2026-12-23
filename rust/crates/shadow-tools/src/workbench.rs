//! Workbench documents: a text buffer assembled
//! for the task at hand.
//!
//! A workbench pulls a handful of definitions out of the store into one text
//! file. Each definition sits under a marker line, `//@ <name> <hash>`, that
//! records the exact version it was read at. Saving parses the buffer and
//! turns only the definitions you changed into one patch, guarded definition
//! by definition: if someone else (usually an agent) changed a definition
//! since you pulled it in, the save is refused for that definition with
//! "this definition moved under you" instead of silently overwriting it.

use crate::nav::{Error, Result};
use regex::Regex;
use serde_json::{Map, Value, json};
use shadow_codebase::{Codebase, EditRequest, EditResult, NsMap};
use shadow_core::error::Pos;
use shadow_core::error::{DiagParts, ShadowError};
use shadow_core::short_hash;
use shadow_lang::lexer::{T, Tok, lex};
use shadow_lang::lint::LintConfig;
use shadow_lang::parser::parse_program;
use shadow_lang::surface::Decl;
use std::collections::HashMap;
use std::sync::OnceLock;

fn re(cell: &'static OnceLock<Regex>, src: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(src).expect("regex"))
}

fn marker_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^//@\s+(\S+)\s+(sh[0-9]+_[0-9a-f]+(?:\.\d+)?)\s*$")
}

/// Whether a definition starts with this line. The words of the second group are names like any
/// other elsewhere, so a name has to follow them.
fn decl_start(l: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    re(&R, r"^(?:pub\s+)?(?:(?:fn|type|test|trait|impl)\b|(?:opaque|table|effect|origin|asset|signal)\s+[A-Za-z])").is_match(l)
}

/// The definitions in `lines`: where each starts, and the line of its keyword. The attributes of a
/// table stand above it, and are a part of it.
fn definitions(lines: &[String]) -> Vec<(usize, usize)> {
    let mut out = vec![];
    let mut next = 0;
    while next < lines.len() {
        let start = next;
        let keyword = if lines[start].starts_with("#[") { table_below(&lines[start..]).map(|n| start + n) } else { None };
        let keyword = keyword.or_else(|| decl_start(&lines[start]).then_some(start));
        out.extend(keyword.map(|k| (start, k)));
        next = keyword.unwrap_or(start) + 1;
    }
    out
}

/// The line of the `table` that the attributes at the start of `lines` stand above, if they do.
fn table_below(lines: &[String]) -> Option<usize> {
    let end = lines.iter().position(|l| decl_start(l)).map_or(lines.len(), |i| i + 1);
    let toks = lex(&lines[..end].join("\n")).ok()?;
    let mut depth = 0;
    let after = toks.iter().position(|t| {
        let attribute = depth > 0 || t.is_sym("#[");
        if t.t == T::Sym {
            match &*t.v {
                "#[" | "[" | "(" | "{" => depth += 1,
                "]" | ")" | "}" => depth -= 1,
                _ => {}
            }
        }
        !attribute
    })?;
    let keyword = after + usize::from(toks[after].is_ident("pub"));
    let is_table = toks.get(keyword)?.is_ident("table") && toks.get(keyword + 1)?.t == T::Ident;
    is_table.then(|| toks[keyword].pos.line as usize - 1)
}

/// A header's `use` lines. One that opens a list goes on to the line that closes it.
fn use_lines(header: &[String]) -> Vec<usize> {
    let mut open = false;
    let of_use = |(i, l): (usize, &String)| {
        let its = open || l.starts_with("use ");
        open = its && (open || l.contains('{')) && !l.contains('}');
        its.then_some(i)
    };
    header.iter().enumerate().filter_map(of_use).collect()
}

/// A definition in a workbench.
#[derive(Clone, Debug)]
pub struct Chunk {
    /// 0-based line that the declaration starts on.
    pub line: usize,
    /// 0-based line of its keyword, which is below the attributes of a table.
    pub keyword: usize,
    /// 0-based line of the first `///` line right above the declaration (`line` when it has none).
    pub doc_line: usize,
    /// 0-based line after the last line of the declaration (blank lines trimmed).
    pub end: usize,
    /// The declaration's text (no leading comments).
    pub text: String,
    /// The name as written, even when the text does not parse.
    pub name: Option<String>,
    pub marker: Option<Marker>,
    pub decl: Option<Decl>,
    pub error: Option<Error>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Marker {
    pub name: String,
    pub hash: String,
    pub line: usize,
}

#[derive(Clone, Debug)]
pub struct WorkbenchDoc {
    pub branch: String,
    pub intent: Option<String>,
    /// The header's `use` lines: saved with every change, and used to compare chunks with the
    /// stored code as the header would write it.
    pub imports: Vec<shadow_lang::surface::Import>,
    /// 0-based lines of the header's `use` lines.
    pub use_lines: Vec<usize>,
    pub lines: Vec<String>,
    pub chunks: Vec<Chunk>,
}

fn trim_start_js(s: &str) -> &str {
    s.trim_start()
}

/// Whether a file came from here: one of its lines says which version a definition was written from.
pub fn is_workbench(text: &str) -> bool {
    text.lines().any(|l| marker_re().is_match(l))
}

/// Split a workbench into one chunk per definition.
pub fn split_doc(text: &str, default_branch: &str) -> WorkbenchDoc {
    static BRANCH: OnceLock<Regex> = OnceLock::new();
    static INTENT: OnceLock<Regex> = OnceLock::new();
    static NAME: OnceLock<Regex> = OnceLock::new();
    let branch_re = re(&BRANCH, r"^//\s*Shadowlang workbench\b.*\bbranch\s+(\S+)");
    let intent_re = re(&INTENT, r"^//\s*intent:\s*(.+)$");
    let name_re = re(&NAME, r"^(?:pub\s+)?(?:opaque\s+)?(?:fn|type|test|trait|table|effect|origin|asset|signal)\s+([A-Za-z][A-Za-z0-9_'.]*)");
    let lines: Vec<String> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l).to_string()).collect();
    let mut branch = default_branch.to_string();
    let mut intent = None;
    let mut starts = definitions(&lines);
    let mut header_end = starts.first().map_or(lines.len(), |(i, _)| *i);
    let mut use_lines = use_lines(&lines[..header_end]);
    // What else is above the first definition was meant to be one, so it gets its error.
    let stray = |i: &usize| !use_lines.contains(i) && !matches!(lines[*i].trim(), l if l.is_empty() || l.starts_with("//"));
    if let Some(i) = (0..header_end).find(stray) {
        starts.insert(0, (i, i));
        header_end = i;
        use_lines.retain(|u| *u < i);
    }
    let header: String =
        lines[..header_end].iter().enumerate().map(|(i, l)| if use_lines.contains(&i) { l.as_str() } else { "" }).collect::<Vec<_>>().join("\n");
    let imports = shadow_lang::parse_program_imports(&header).map(|(_, i)| i).unwrap_or_default();
    for l in &lines[..header_end] {
        if let Some(b) = branch_re.captures(l)
            && !marker_re().is_match(l)
        {
            branch = b[1].to_string();
        }
        if let Some(it) = intent_re.captures(l) {
            intent = Some(it[1].trim().to_string());
        }
    }
    let chunks = starts
        .iter()
        .enumerate()
        .map(|(k, &(start, keyword))| {
            let more = k + 1 < starts.len();
            let next = if more { starts[k + 1].0 } else { lines.len() };
            // The next declaration's leading comments (its marker, notes) belong to it.
            let mut end = next;
            while end > start + 1 && (lines[end - 1].trim().is_empty() || (more && trim_start_js(&lines[end - 1]).starts_with("//"))) {
                end -= 1;
            }
            let mut marker = None;
            let mut i = start;
            while i > 0 && trim_start_js(&lines[i - 1]).starts_with("//") {
                i -= 1;
                if let Some(m) = marker_re().captures(lines[i].trim()) {
                    marker = Some(Marker { name: m[1].to_string(), hash: m[2].to_string(), line: i });
                    break;
                }
            }
            let body = lines[start..end].join("\n");
            let mut doc_line = start;
            while doc_line > 0 && is_doc_line(&lines[doc_line - 1]) {
                doc_line -= 1;
            }
            let mut chunk = Chunk {
                line: start,
                keyword,
                doc_line,
                end,
                text: body.clone(),
                name: name_re.captures(&lines[keyword]).map(|c| c[1].to_string()),
                marker,
                decl: None,
                error: None,
            };
            // Pad with newlines so positions are positions in the whole document.
            match parse_program(&format!("{}{body}", "\n".repeat(start))) {
                Ok(decls) if decls.len() == 1 => {
                    chunk.name = Some(decls[0].name().to_string());
                    chunk.decl = decls.into_iter().next();
                }
                Ok(_) => {
                    chunk.error = Some(Box::new(ShadowError::new(
                        "parse",
                        "put each definition on its own line, starting at column 1",
                        Some(Pos { line: start as u32 + 1, col: 1 }),
                        Map::new(),
                        DiagParts::default(),
                    )))
                }
                Err(e) => chunk.error = Some(e),
            }
            chunk
        })
        .collect();
    WorkbenchDoc { branch, intent, imports, use_lines, lines, chunks }
}

/// Call the impls of a workbench what `ns`, which is loaded, calls them: one has no name of its
/// own, and its text may call its trait and type something else.
pub fn name_impls(cb: &Codebase, ns: &NsMap, doc: &mut WorkbenchDoc) {
    for c in &mut doc.chunks {
        if let Some(d) = &mut c.decl {
            cb.name_impls(ns, std::slice::from_mut(d), |_| &doc.imports);
            c.name = Some(d.name().to_string());
        }
    }
}

/// A `///` line (not `////`).
pub fn is_doc_line(l: &str) -> bool {
    let t = l.trim_start();
    t.starts_with("///") && !t.starts_with("////")
}

/// The `///` texts a chunk carries (its own and its members'), with positions in the document.
pub fn chunk_docs(doc: &WorkbenchDoc, c: &Chunk) -> Vec<shadow_lang::surface::SourceDoc> {
    let text = format!("{}{}", "\n".repeat(c.doc_line), doc.lines[c.doc_line..c.end].join("\n"));
    shadow_lang::parse_program_docs(&text).map(|d| d.1).unwrap_or_default()
}

/// Whether a chunk's docs differ from the branch's. A chunk with no `///` at all keeps the stored doc.
pub async fn docs_changed(cb: &mut Codebase, ns: &NsMap, map: &shadow_codebase::DocMap, doc: &WorkbenchDoc, c: &Chunk) -> Result<bool> {
    let Some(name) = &c.name else { return Ok(false) };
    let written = chunk_docs(doc, c);
    if written.is_empty() {
        return Ok(false);
    }
    let mut main = String::new();
    let mut members = indexmap::IndexMap::new();
    for d in &written {
        match &d.target {
            shadow_lang::surface::DocTarget::Def { .. } => main = d.text.trim().to_string(),
            shadow_lang::surface::DocTarget::Member { member, .. } if !d.text.trim().is_empty() => {
                members.insert(member.clone(), d.text.trim().to_string());
            }
            _ => {}
        }
    }
    let stored = cb.doc_source(ns, map, name).await?.unwrap_or_default();
    Ok(stored != (main, members))
}

/// A definition's text with its docs, as the workbench and editors show it.
pub async fn render_with_docs(cb: &mut Codebase, ns: &NsMap, map: &shadow_codebase::DocMap, name: &str, hash: &str) -> Result<String> {
    let text = shadow_codebase::with_visibility(render_def(cb, ns, name, hash), map.public.contains(name));
    Ok(match cb.doc_source(ns, map, name).await? {
        Some((d, m)) if ns.get(name).map(String::as_str) == Some(hash) => shadow_docs::with_docs(&text, &d, &m),
        _ => text,
    })
}

/// Token-level fingerprint: ignores whitespace, comments and formatting, so also the comma at the
/// end of a list that takes several lines.
pub fn fingerprint(text: &str) -> String {
    let Ok(toks) = lex(text) else { return text.split_whitespace().collect::<Vec<_>>().join(" ") };
    let is = |t: Option<&Tok>, those: &[&str]| t.is_some_and(|t| t.t == T::Sym && those.contains(&&*t.v));
    let counts = |(i, t): (usize, &Tok)| !(is(Some(t), &[","]) && is(toks.get(i + 1), &[")", "]", "}"]));
    let said = toks.iter().enumerate().filter(|(i, t)| counts((*i, t)));
    said.map(|(_, t)| format!("{:?}:{}:{}", t.t, t.v, t.num)).collect::<Vec<_>>().join(" ")
}

// ---------- rendering ----------

pub fn render_def(cb: &Codebase, ns: &NsMap, name: &str, hash: &str) -> String {
    render_def_checked(cb, ns, name, hash, &[]).unwrap_or_else(|| panic!("definition {hash} is not loaded"))
}

fn render_def_checked(cb: &Codebase, ns: &NsMap, name: &str, hash: &str, imports: &[shadow_lang::surface::Import]) -> Option<String> {
    cb.written(&cb.naming(ns), name, hash, imports)
}

/// The text of a one-definition document, as an editor opens it.
pub async fn render_def_doc(cb: &mut Codebase, ns: &NsMap, name: &str) -> Result<String> {
    cb.load_ns(ns).await?;
    let Some(hash) = ns.get(name) else { return Err(Box::new(ShadowError::simple("missing", format!("no definition named '{name}'")))) };
    Ok(format!("//@ {name} {hash}\n{}\n", render_def(cb, ns, name, hash)))
}

#[derive(Clone, Debug, Default)]
pub struct WorkbenchEntry {
    pub name: String,
    /// Comment lines shown above the definition (why it is here).
    pub notes: Vec<String>,
    /// Pin a specific version instead of the branch's current one.
    pub hash: Option<String>,
}

impl WorkbenchEntry {
    pub fn new(name: impl Into<String>) -> WorkbenchEntry {
        WorkbenchEntry { name: name.into(), ..Default::default() }
    }
    pub fn note(name: impl Into<String>, note: impl Into<String>) -> WorkbenchEntry {
        WorkbenchEntry { name: name.into(), notes: vec![note.into()], hash: None }
    }
}

/// Assemble a workbench: a header plus each definition under its marker line.
pub async fn render_workbench(cb: &mut Codebase, branch: &str, entries: &[WorkbenchEntry], title: Option<&str>) -> Result<String> {
    let h = cb.ns_hash_of(branch).await?;
    let ns = cb.get_ns(&h).await?;
    cb.load_ns(&ns).await?;
    let map = cb.doc_map(branch).await?;
    let mut out = vec![format!("// Shadowlang workbench · branch {branch}")];
    if let Some(t) = title {
        out.push(format!("// {t}"));
    }
    out.push("// Save to patch only the definitions you changed. Each //@ line records the version you started from; keep it.".into());
    out.push(String::new());
    let mut seen = std::collections::HashSet::new();
    for e in entries {
        if !seen.insert(e.name.clone()) {
            continue;
        }
        let Some(hash) = e.hash.clone().or_else(|| ns.get(&e.name).cloned()) else { continue };
        cb.preload([&hash]).await?;
        for n in &e.notes {
            out.push(format!("// {n}"));
        }
        if ns.get(&e.name) == Some(&hash) {
            // A type prints by its name, whichever it is.
            let old = cb.uses_old(&cb.naming(&ns), &e.name).into_iter().filter(|(_, h)| !cb.is_type_hash(h));
            out.extend(old.map(|(n, h)| format!("// {} is an older {n}: write {n} to use the one of now", short_hash(&h))));
        }
        out.push(format!("//@ {} {hash}", e.name));
        out.push(render_with_docs(cb, &ns, &map, &e.name, &hash).await?);
        out.push(String::new());
    }
    if seen.is_empty() {
        out.push("// (nothing matched)".into());
    }
    Ok(out.join("\n"))
}

// ---------- what changed ----------

/// A chunk a save would submit, and the name it had when it was pulled in (differs on a rename).
#[derive(Clone, Debug)]
pub struct Planned {
    pub chunk: usize,
    pub from: Option<String>,
}

/// The chunks a save would submit: new definitions, and definitions whose
/// tokens differ from the version they were read at. A definition counts as
/// unchanged when it matches either the text an editor opened (`opened`, name
/// -> text) or the read version rendered with today's names.
/// `public` has the names that are exported (`pub`), so a chunk that only adds or drops `pub`
/// counts as changed.
pub fn changed_chunks(
    cb: &Codebase,
    ns: &NsMap,
    doc: &WorkbenchDoc,
    opened: Option<&HashMap<String, String>>,
    public: &std::collections::BTreeSet<String>,
) -> Vec<Planned> {
    let mut out = vec![];
    for (i, c) in doc.chunks.iter().enumerate() {
        let Some(m) = &c.marker else {
            out.push(Planned { chunk: i, from: None });
            continue;
        };
        let now = fingerprint(&c.text);
        let mut same = opened.and_then(|o| o.get(&m.name)).is_some_and(|t| fingerprint(t) == now);
        if !same {
            same = render_def_checked(cb, ns, &m.name, &m.hash, &doc.imports)
                .map(|t| shadow_codebase::with_visibility(t, public.contains(&m.name)))
                .is_some_and(|t| fingerprint(&t) == now);
        }
        if !same || c.name.as_deref() != Some(m.name.as_str()) {
            out.push(Planned { chunk: i, from: Some(m.name.clone()) });
        }
    }
    out
}

/// The fingerprint source text of every chunk, keyed by the name it was read under. Editors keep this at open.
pub fn opened_texts(doc: &WorkbenchDoc) -> HashMap<String, String> {
    doc.chunks.iter().filter_map(|c| c.marker.as_ref().map(|m| (m.name.clone(), c.text.clone()))).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct MovedBy {
    pub author: String,
    pub intent: String,
    pub time: String,
    pub patch: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Conflict {
    pub name: String,
    pub line: usize,
    /// The version you started from (None for a definition you added).
    pub yours: Option<String>,
    /// The branch's version now (None if it was deleted).
    pub current: Option<String>,
    /// The patch that moved it, when it can be found in the branch history.
    pub by: Option<MovedBy>,
    pub message: String,
}

impl Conflict {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        m.insert("line".into(), json!(self.line));
        m.insert("yours".into(), json!(self.yours));
        m.insert("current".into(), json!(self.current));
        if let Some(b) = &self.by {
            m.insert("by".into(), json!({ "author": b.author, "intent": b.intent, "time": b.time, "patch": b.patch }));
        }
        m.insert("message".into(), json!(self.message));
        Value::Object(m)
    }
}

async fn who_changed(cb: &mut Codebase, branch: &str, name: &str, from: Option<&str>) -> Result<Option<MovedBy>> {
    for p in cb.log(branch, 100).await? {
        if p.patch.ops.iter().any(|o| o.names().contains(&name)) {
            return Ok(Some(MovedBy { author: p.patch.author, intent: p.patch.intent, time: p.patch.time, patch: p.hash }));
        }
        if let Some(f) = from
            && cb.get_ns(&p.patch.base).await?.get(name).map(String::as_str) == Some(f)
        {
            break;
        }
    }
    Ok(None)
}

/// Definitions in the document whose starting version is no longer the branch's version.
pub async fn stale_chunks(cb: &mut Codebase, branch: &str, ns: &NsMap, doc: &WorkbenchDoc, planned: &[Planned]) -> Result<Vec<Conflict>> {
    let mut out = vec![];
    let submitted = |i: usize| planned.iter().any(|p| p.chunk == i);
    for (i, c) in doc.chunks.iter().enumerate() {
        if let Some(m) = &c.marker {
            let cur = ns.get(&m.name).cloned();
            if cur.as_deref() != Some(m.hash.as_str()) {
                let by = who_changed(cb, branch, &m.name, Some(&m.hash)).await?;
                let what = match &cur {
                    Some(h) => format!("changed ({} -> {})", short_hash(&m.hash), short_hash(h)),
                    None => "was deleted or renamed".into(),
                };
                let who = by.as_ref().map(|b| format!(", by {} (\"{}\")", b.author, b.intent)).unwrap_or_default();
                out.push(Conflict {
                    name: m.name.clone(),
                    line: m.line,
                    yours: Some(m.hash.clone()),
                    current: cur,
                    message: format!("{} moved under you: it {what} on {branch} since you opened it{who}.", m.name),
                    by,
                });
                continue;
            }
            if let Some(n) = &c.name
                && *n != m.name
                && ns.contains_key(n)
                && submitted(i)
            {
                out.push(Conflict {
                    name: n.clone(),
                    line: c.line,
                    yours: None,
                    current: ns.get(n).cloned(),
                    by: None,
                    message: format!("cannot rename {} to {n}: that name is already in use", m.name),
                });
            }
        } else if let Some(n) = &c.name
            && ns.contains_key(n)
            && submitted(i)
        {
            let by = who_changed(cb, branch, n, None).await?;
            out.push(Conflict {
                name: n.clone(),
                line: c.line,
                yours: None,
                current: ns.get(n).cloned(),
                by,
                message: format!("{n} already exists on {branch}. Pull it into the workbench to edit it, so the save knows which version you changed."),
            });
        }
    }
    Ok(out)
}

/// The patch source for the planned chunks: the document with every other line blanked, so error positions are document positions.
pub fn patch_source(doc: &WorkbenchDoc, planned: &[Planned]) -> (String, Vec<(String, String)>) {
    let mut keep = vec![false; doc.lines.len()];
    // The header's `use` lines go with every change: the chunks are written with them.
    for &i in &doc.use_lines {
        keep[i] = true;
    }
    for p in planned {
        let c = &doc.chunks[p.chunk];
        for k in keep.iter_mut().take(c.end).skip(c.doc_line) {
            *k = true;
        }
    }
    let source = doc.lines.iter().enumerate().map(|(i, l)| if keep[i] { l.as_str() } else { "" }).collect::<Vec<_>>().join("\n");
    let renames = planned
        .iter()
        .filter_map(|p| {
            let n = doc.chunks[p.chunk].name.as_ref()?;
            let f = p.from.as_ref()?;
            (f != n).then(|| (f.clone(), n.clone()))
        })
        .collect();
    (source, renames)
}

// ---------- diagnostics ----------

#[derive(Clone, Debug, PartialEq)]
pub struct Diag {
    /// 0-based line.
    pub line: usize,
    pub col: Option<usize>,
    pub end_line: Option<usize>,
    /// 0-based, exclusive; with end_line.
    pub end_col: Option<usize>,
    /// error, warning or info.
    pub severity: String,
    pub code: String,
    pub message: String,
    pub data: Option<Value>,
}

impl Diag {
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("line".into(), json!(self.line));
        if let Some(c) = self.col {
            m.insert("col".into(), json!(c));
        }
        if let (Some(l), Some(c)) = (self.end_line, self.end_col) {
            m.insert("endLine".into(), json!(l));
            m.insert("endCol".into(), json!(c));
        }
        m.insert("severity".into(), json!(self.severity));
        m.insert("code".into(), json!(self.code));
        m.insert("message".into(), json!(self.message));
        if let Some(d) = &self.data {
            m.insert("data".into(), d.clone());
        }
        Value::Object(m)
    }
}

fn chunk_for<'a>(doc: &'a WorkbenchDoc, name: &str) -> Option<&'a Chunk> {
    doc.chunks.iter().find(|c| c.name.as_deref() == Some(name))
}

fn line_col(p: &Value) -> Option<(usize, usize)> {
    Some((p.get("line")?.as_u64()? as usize, p.get("col")?.as_u64()? as usize))
}

/// A diagnostic from an error (as JSON): the exact span when the checker knows it, help as text, and machine-readable fixes for quick fixes.
pub fn pos_diag(doc: &WorkbenchDoc, j: &Value, fallback_line: usize) -> Diag {
    static SUFFIX: OnceLock<Regex> = OnceLock::new();
    let span = j.get("span").filter(|s| s.is_object()).cloned().or_else(|| j.get("pos").filter(|p| p.is_object()).map(|p| json!({ "start": p })));
    let start = span.as_ref().and_then(|s| s.get("start")).and_then(line_col);
    let end = span.as_ref().and_then(|s| s.get("end")).and_then(line_col);
    let def = j.get("def").and_then(Value::as_str);
    let line = match (start, def) {
        (Some((l, _)), _) => l.saturating_sub(1),
        (None, Some(d)) => chunk_for(doc, d).map(|c| c.line).unwrap_or(fallback_line),
        _ => fallback_line,
    };
    let msg = re(&SUFFIX, r" \(line \d+, col \d+\)$").replace(j.get("message").and_then(Value::as_str).unwrap_or(""), "").to_string();
    let help: Vec<Value> = match j.get("help").and_then(Value::as_array) {
        Some(h) => h.clone(),
        None => j.get("fix").and_then(Value::as_str).map(|f| vec![json!({ "message": f })]).unwrap_or_default(),
    };
    let label = j.get("label").and_then(Value::as_str);
    let mut text = vec![match label {
        Some(l) if span.is_some() => format!("{msg}: {l}"),
        _ => msg,
    }];
    for n in j.get("notes").and_then(Value::as_array).into_iter().flatten() {
        text.push(format!("note: {}", n.as_str().unwrap_or("")));
    }
    for h in &help {
        text.push(format!("help: {}", h.get("message").and_then(Value::as_str).unwrap_or("")));
    }
    let fixes: Vec<Value> = help
        .iter()
        .filter(|h| {
            h.get("edits").and_then(Value::as_array).is_some_and(|e| !e.is_empty()) && matches!(h.get("applicability").and_then(Value::as_str), Some("machine" | "maybe" | "placeholder"))
        })
        .map(|h| {
            let edits: Vec<Value> = h["edits"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|e| {
                    let s = e["span"].get("start").and_then(line_col).unwrap_or((1, 1));
                    let en = e["span"].get("end").and_then(line_col).unwrap_or(s);
                    json!({ "line": s.0 - 1, "col": s.1 - 1, "endLine": en.0 - 1, "endCol": en.1 - 1, "text": e.get("text").cloned().unwrap_or(json!("")) })
                })
                .collect();
            json!({ "title": h.get("message").cloned().unwrap_or(json!("")), "preferred": h.get("applicability").and_then(Value::as_str) == Some("machine"), "edits": edits })
        })
        .collect();
    Diag {
        line,
        col: start.map(|(_, c)| c.saturating_sub(1)),
        end_line: end.map(|(l, _)| l.saturating_sub(1)),
        end_col: end.map(|(_, c)| c.saturating_sub(1)),
        severity: "error".into(),
        code: j.get("id").and_then(Value::as_str).or_else(|| j.get("code").and_then(Value::as_str)).unwrap_or("error").to_string(),
        message: text.join("\n"),
        data: if fixes.is_empty() { None } else { Some(json!({ "fixes": fixes })) },
    }
}

// ---------- saving ----------

#[derive(Clone, Debug)]
pub struct MarkerMove {
    /// 0-based line, or None for a marker inserted above the chunk at `insert_before`.
    pub line: Option<usize>,
    pub text: String,
    pub insert_before: Option<usize>,
}

#[derive(Clone, Debug)]
pub enum SaveResult {
    Noop {
        message: String,
    },
    Draft {
        message: String,
        diags: Vec<Diag>,
    },
    Conflict {
        message: String,
        conflicts: Vec<Conflict>,
    },
    Rejected {
        message: String,
        diags: Vec<Diag>,
    },
    Saved {
        message: String,
        result: Box<EditResult>,
        /// The document with marker lines moved to the new versions.
        text: String,
        markers: Vec<MarkerMove>,
    },
}

impl SaveResult {
    pub fn status(&self) -> &'static str {
        match self {
            SaveResult::Noop { .. } => "noop",
            SaveResult::Draft { .. } => "draft",
            SaveResult::Conflict { .. } => "conflict",
            SaveResult::Rejected { .. } => "rejected",
            SaveResult::Saved { .. } => "saved",
        }
    }
    pub fn message(&self) -> &str {
        match self {
            SaveResult::Noop { message }
            | SaveResult::Draft { message, .. }
            | SaveResult::Conflict { message, .. }
            | SaveResult::Rejected { message, .. }
            | SaveResult::Saved { message, .. } => message,
        }
    }
    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("status".into(), json!(self.status()));
        m.insert("message".into(), json!(self.message()));
        match self {
            SaveResult::Noop { .. } => {}
            SaveResult::Draft { diags, .. } | SaveResult::Rejected { diags, .. } => {
                m.insert("diags".into(), Value::Array(diags.iter().map(Diag::to_json).collect()));
            }
            SaveResult::Conflict { conflicts, .. } => {
                m.insert("conflicts".into(), Value::Array(conflicts.iter().map(Conflict::to_json).collect()));
            }
            SaveResult::Saved { result, text, markers, .. } => {
                m.insert("result".into(), serde_json::to_value(result.as_ref()).unwrap_or(Value::Null));
                m.insert("text".into(), json!(text));
                let ms: Vec<Value> = markers
                    .iter()
                    .map(|x| match x.insert_before {
                        Some(b) => json!({ "line": -1, "text": x.text, "insertBefore": b }),
                        None => json!({ "line": x.line, "text": x.text }),
                    })
                    .collect();
                m.insert("markers".into(), Value::Array(ms));
            }
        }
        Value::Object(m)
    }
}

#[derive(Clone, Debug, Default)]
pub struct SaveOptions {
    pub branch: Option<String>,
    pub author: String,
    pub intent: Option<String>,
    pub opened: Option<HashMap<String, String>>,
    pub lints: Option<LintConfig>,
}

fn chunk_label(c: &Chunk) -> String {
    c.name.clone().unwrap_or_else(|| format!("line {}", c.line + 1))
}

/// Save a workbench: patch only what changed, each definition guarded by the
/// version it was read at. Nothing is written when the text does not parse
/// (the buffer stays a draft) or when any definition moved under you.
pub async fn save_workbench(cb: &mut Codebase, text: &str, opts: &SaveOptions) -> Result<SaveResult> {
    let mut doc = split_doc(text, opts.branch.as_deref().unwrap_or("main"));
    let Some((cur, _)) = cb.get_branch(&doc.branch).await? else {
        return Err(Box::new(ShadowError::simple("missing", format!("no branch named '{}'", doc.branch))));
    };
    let ns = cb.get_ns(&cur.ns).await?;
    cb.load_ns(&ns).await?;
    name_impls(cb, &ns, &mut doc);
    for c in &doc.chunks {
        if let Some(m) = &c.marker {
            let _ = cb.preload([&m.hash]).await;
        }
    }
    // Definitions whose code is the same but whose `///` docs or `pub` changed go too.
    let map = cb.doc_map(&doc.branch).await?;
    let mut planned = changed_chunks(cb, &ns, &doc, opts.opened.as_ref(), &map.public);
    for (i, c) in doc.chunks.iter().enumerate() {
        if c.error.is_none() && !planned.iter().any(|p| p.chunk == i) && c.marker.is_some() && docs_changed(cb, &ns, &map, &doc, c).await? {
            planned.push(Planned { chunk: i, from: c.marker.as_ref().map(|m| m.name.clone()) });
        }
    }
    planned.sort_by_key(|p| p.chunk);
    if planned.is_empty() {
        return Ok(SaveResult::Noop { message: "no definitions changed; nothing to patch".into() });
    }
    let broken: Vec<&Planned> = planned.iter().filter(|p| doc.chunks[p.chunk].error.is_some()).collect();
    if !broken.is_empty() {
        let names: Vec<String> = broken.iter().map(|p| chunk_label(&doc.chunks[p.chunk])).collect();
        return Ok(SaveResult::Draft {
            message: format!("kept as a draft: {} does not parse yet. Nothing was patched.", names.join(", ")),
            diags: broken
                .iter()
                .map(|p| {
                    let c = &doc.chunks[p.chunk];
                    pos_diag(&doc, &c.error.as_ref().expect("broken").to_json(), c.line)
                })
                .collect(),
        });
    }
    let conflicts: Vec<Conflict> = stale_chunks(cb, &doc.branch, &ns, &doc, &planned)
        .await?
        .into_iter()
        .filter(|s| planned.iter().any(|p| doc.chunks[p.chunk].marker.as_ref().map(|m| m.line) == Some(s.line) || doc.chunks[p.chunk].line == s.line))
        .collect();
    if !conflicts.is_empty() {
        return Ok(SaveResult::Conflict {
            message: format!("nothing was patched: {}", conflicts.iter().map(|c| c.message.as_str()).collect::<Vec<_>>().join(" ")),
            conflicts,
        });
    }
    let (source, renames) = patch_source(&doc, &planned);
    let names: Vec<String> = planned.iter().filter_map(|p| doc.chunks[p.chunk].name.clone()).collect();
    let req = EditRequest {
        source: Some(source),
        renames,
        base: Some(cur.ns.clone()),
        author: opts.author.clone(),
        intent: opts.intent.clone().or_else(|| doc.intent.clone()).unwrap_or_default(),
        lints: opts.lints.clone(),
        ..Default::default()
    };
    let r = match cb.edit(&doc.branch, &req).await {
        Ok(r) => r,
        Err(e) => {
            if e.code == "stale" {
                let cs = e
                    .detail
                    .get("conflicts")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .map(|c| {
                        let name = c["name"].as_str().unwrap_or("").to_string();
                        Conflict {
                            line: chunk_for(&doc, &name).map(|c| c.line).unwrap_or(0),
                            yours: c["expected"].as_str().map(str::to_string),
                            current: c["actual"].as_str().map(str::to_string),
                            by: None,
                            message: format!("{name} moved under you while saving"),
                            name,
                        }
                    })
                    .collect();
                return Ok(SaveResult::Conflict { message: e.message(), conflicts: cs });
            }
            let first = doc.chunks[planned[0].chunk].line;
            let errs: Vec<Value> = match e.detail.get("errors").and_then(Value::as_array) {
                Some(a) => a.clone(),
                None => vec![e.to_json()],
            };
            return Ok(SaveResult::Rejected { message: e.message(), diags: errs.iter().map(|x| pos_diag(&doc, x, first)).collect() });
        }
    };
    // Move markers to the new versions: every chunk whose version was current before this save
    // (edited ones, and ones whose dependencies this patch re-hashed).
    let after = cb.get_ns(&r.result).await?;
    let mut lines = doc.lines.clone();
    let mut markers = vec![];
    let mut inserts: Vec<(usize, String)> = vec![];
    for (i, c) in doc.chunks.iter().enumerate() {
        let Some(name) = &c.name else { continue };
        let Some(h) = after.get(name) else { continue };
        let started_current = match &c.marker {
            Some(m) => ns.get(&m.name) == Some(&m.hash),
            None => planned.iter().any(|p| p.chunk == i),
        };
        if !started_current {
            continue;
        }
        let line = format!("//@ {name} {h}");
        match &c.marker {
            Some(m) => {
                if lines[m.line] != line {
                    lines[m.line] = line.clone();
                    markers.push(MarkerMove { line: Some(m.line), text: line, insert_before: None });
                }
            }
            None => inserts.push((c.line, line)),
        }
    }
    inserts.sort_by_key(|a| std::cmp::Reverse(a.0));
    for (before, text) in inserts {
        lines.insert(before, text.clone());
        markers.push(MarkerMove { line: None, text, insert_before: Some(before) });
    }
    let summary = if r.noop {
        "no change: the edits hash to the same definitions".to_string()
    } else if r.patch.is_none() {
        format!("docs saved for {} on {} (no code changed)", r.docs.join(", "), doc.branch)
    } else {
        format!("patched {} on {} ({} -> {})", names.join(", "), doc.branch, short_hash(&r.base), short_hash(&r.result))
    };
    let mut msg = vec![summary];
    for t in &r.todos {
        msg.push(format!("{} stays on its old version: {}", t.name, t.error));
    }
    for h in &r.holes {
        msg.push(format!("hole ?{} in {} needs a {}", h.name, h.def, h.ty));
    }
    for w in &r.warnings {
        msg.push(format!("warning[{}] in {}: {}", w["id"].as_str().unwrap_or(""), w["def"].as_str().unwrap_or(""), w["message"].as_str().unwrap_or("")));
    }
    let eol = if !doc.lines.is_empty() && text.contains("\r\n") { "\r\n" } else { "\n" };
    Ok(SaveResult::Saved { message: msg.join("\n"), result: Box::new(r), text: lines.join(eol), markers })
}
