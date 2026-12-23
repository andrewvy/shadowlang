//! Shadowlang's docs.
//!
//! A `///` block is CommonMark (a subset: no raw HTML, no images) where a link
//! with no URL is a name: `[List.drop]`, `[the drop function][List.drop]`,
//! `[S0314]`. On save each named link is resolved, and the text is stored with
//! the link replaced by a numbered placeholder, `[](shadow:0)` or
//! `[label](shadow:0)`, so a rename never breaks it: the name is filled in again
//! from the link's target when the doc is printed or drawn.
//!
//! This crate knows nothing about the store. It finds links ([`scan`]), writes
//! the stored text ([`encode`]) and the source text back ([`decode`]), parses
//! the stored text into a [`Block`] tree, and draws that tree for a terminal,
//! as Markdown, as HTML and as JSON.

pub mod render;
pub mod tree;

pub use render::{Resolved, flat, html, markdown, plain, summary, terminal, to_json};
pub use tree::{Block, Inline, attach_results, parse};

use indexmap::IndexMap;
use pulldown_cmark::{CowStr, Event, LinkType, Options, Parser, Tag, TagEnd};
use serde::{Deserialize, Serialize};
use shadow_core::text::{escape, written_out};
use std::collections::HashSet;
use std::ops::Range;

/// The URL scheme of a stored link placeholder.
pub const SCHEME: &str = "shadow:";

pub(crate) fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_GFM
}

/// Whether bracketed text is a name a doc may link to: `List.drop`, `http.Router.get`,
/// `Shape.Circle`, `S0314`. Anything else in brackets (`[1, 2]`, `[ ]`) stays text.
pub fn is_link_name(s: &str) -> bool {
    !s.is_empty()
        && s.split('.').all(|part| {
            let mut cs = part.chars();
            matches!(cs.next(), Some(c) if c.is_ascii_alphabetic() || c == '_') && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '\'')
        })
}

/// A named link as written in a `///` block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    /// The name in brackets, as written.
    pub name: String,
    /// The link text when it differs from the name: `[the drop function][List.drop]`.
    pub label: Option<String>,
    /// Where the whole link is in the text, in bytes.
    pub range: Range<usize>,
}

fn broken(link: pulldown_cmark::BrokenLink<'_>) -> Option<(CowStr<'_>, CowStr<'_>)> {
    let r = link.reference.trim();
    if is_link_name(r) { Some((CowStr::from(format!("{SCHEME}{r}")), CowStr::from(""))) } else { None }
}

/// The prefix of a link to a guide: `[Getting started](getting-started.md)` is the name
/// `guide:getting-started`, and `[the README](README.md)` is `guide:README`.
pub const GUIDE: &str = "guide:";

/// The guide a relative link's target names: `getting-started.md` is `getting-started`,
/// `README.md` (any case) is `README`. Anything else (`https://..`, `a/b.md`) is not a guide.
pub fn guide_target(url: &str) -> Option<String> {
    let stem = url.strip_prefix("./").unwrap_or(url).strip_suffix(".md")?;
    if stem.eq_ignore_ascii_case("readme") {
        return Some("README".into());
    }
    (!stem.is_empty() && stem.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')).then(|| stem.to_string())
}

/// The named links in a written doc, in order. Links inside code are not links. A link to a
/// guide's file (`[Getting started](getting-started.md)`) is the name `guide:getting-started`.
pub fn scan(md: &str) -> Vec<Written> {
    let mut out = vec![];
    let p = Parser::new_with_broken_link_callback(md, options(), Some(broken)).into_offset_iter();
    for (ev, range) in p {
        let Event::Start(Tag::Link { link_type, dest_url, .. }) = ev else { continue };
        let raw = &md[range.clone()];
        if let Some(g) = guide_target(&dest_url) {
            let label = raw.strip_prefix('[').and_then(|r| r.rfind("](").map(|j| r[..j].to_string())).filter(|l| !l.is_empty());
            out.push(Written { name: format!("{GUIDE}{g}"), label, range });
            continue;
        }
        let Some(name) = dest_url.strip_prefix(SCHEME) else { continue };
        let label = match link_type {
            LinkType::ReferenceUnknown => raw.rfind("][").map(|i| raw[1..i].to_string()),
            _ => None,
        };
        out.push(Written { name: name.to_string(), label, range });
    }
    out
}

/// The text to store: each written link becomes `[](shadow:i)` (or `[label](shadow:i)`), where
/// `i` is its place in `links`.
pub fn encode(md: &str, links: &[Written]) -> String {
    let mut out = String::with_capacity(md.len());
    let mut at = 0;
    for (i, l) in links.iter().enumerate() {
        out.push_str(&md[at..l.range.start]);
        out.push_str(&format!("[{}]({SCHEME}{i})", l.label.as_deref().unwrap_or("")));
        at = l.range.end;
    }
    out.push_str(&md[at..]);
    out
}

/// A placeholder link in stored text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placeholder {
    pub index: usize,
    /// Its text, empty when the link shows the target's name.
    pub label: String,
    pub range: Range<usize>,
}

/// The placeholder links in stored text, in order.
pub fn placeholders(stored: &str) -> Vec<Placeholder> {
    let mut out = vec![];
    for (ev, range) in Parser::new_ext(stored, options()).into_offset_iter() {
        let Event::Start(Tag::Link { dest_url, .. }) = ev else { continue };
        let Some(i) = dest_url.strip_prefix(SCHEME).and_then(|n| n.parse::<usize>().ok()) else { continue };
        let raw = &stored[range.clone()];
        let label = raw.strip_prefix('[').and_then(|r| r.rfind("](").map(|j| r[..j].to_string())).unwrap_or_default();
        out.push(Placeholder { index: i, label, range });
    }
    out
}

/// The source text again, with each placeholder written as `[Name]` or `[label][Name]` using
/// today's name for its target.
pub fn decode(stored: &str, name_of: &dyn Fn(usize) -> String) -> String {
    let mut out = String::with_capacity(stored.len());
    let mut at = 0;
    for p in placeholders(stored) {
        out.push_str(&stored[at..p.range.start]);
        let name = name_of(p.index);
        if let Some(g) = name.strip_prefix(GUIDE) {
            let file = format!("{g}.md");
            out.push_str(&format!("[{}]({file})", if p.label.is_empty() { g } else { &p.label }));
        } else if p.label.is_empty() {
            out.push_str(&format!("[{name}]"));
        } else {
            out.push_str(&format!("[{}][{name}]", p.label));
        }
        at = p.range.end;
    }
    out.push_str(&stored[at..]);
    out
}

/// A fenced or indented code block in a doc, as written.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeBlock {
    /// The info string's first word; empty for none.
    pub lang: String,
    pub code: String,
}

impl CodeBlock {
    /// Shadowlang code: no language, or `shadow`/`shd`. Only these are checked.
    pub fn is_shadow(&self) -> bool {
        matches!(self.lang.as_str(), "" | "shadow" | "shd" | "shadowlang")
    }
}

/// The code blocks in a doc, in order.
pub fn code_blocks(md: &str) -> Vec<CodeBlock> {
    let mut out = vec![];
    let mut cur: Option<CodeBlock> = None;
    for ev in Parser::new_ext(md, options()) {
        match ev {
            Event::Start(Tag::CodeBlock(kind)) => {
                let lang = match kind {
                    pulldown_cmark::CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                    pulldown_cmark::CodeBlockKind::Indented => String::new(),
                };
                cur = Some(CodeBlock { lang, code: String::new() });
            }
            Event::Text(t) => {
                if let Some(c) = cur.as_mut() {
                    c.code.push_str(&t);
                }
            }
            Event::End(TagEnd::CodeBlock) => {
                if let Some(mut c) = cur.take() {
                    if c.code.ends_with('\n') {
                        c.code.pop();
                    }
                    out.push(c);
                }
            }
            _ => {}
        }
    }
    out
}

/// Turn doc text into `///` lines, indented by `indent`. A character in it that nobody sees is
/// written out, since source can't hold one.
pub fn comment_lines(text: &str, indent: &str) -> String {
    let text = written_out(text, escape);
    text.split('\n').map(|l| if l.is_empty() { format!("{indent}///") } else { format!("{indent}/// {l}") }).collect::<Vec<_>>().join("\n")
}

/// A printed definition with its doc above it and each member's doc above the member's line.
/// Members are found by how the printer writes them: `  name: Type`, `  | Name(..)`, `  fn name(`,
/// and one with attributes as `  #[..] name: Type`, or with those on a line of their own.
pub fn with_docs(printed: &str, doc: &str, members: &IndexMap<String, String>) -> String {
    above_lines(printed, doc, members).0
}

/// The same for a review: a member that the definition doesn't have has its doc below, where
/// whoever reads `shadow doc` would see it too.
pub fn with_all_docs(printed: &str, doc: &str, members: &IndexMap<String, String>) -> String {
    let (mut out, placed) = above_lines(printed, doc, members);
    for (name, doc) in members.iter().filter(|(name, _)| !placed.contains(name.as_str())) {
        out.push('\n');
        out.push_str(&comment_lines(&format!("`{name}`, which it doesn't have: {doc}"), ""));
    }
    out
}

/// The definition with its docs, and the members that have theirs in it.
fn above_lines<'a>(printed: &str, doc: &str, members: &'a IndexMap<String, String>) -> (String, HashSet<&'a str>) {
    let mut placed = HashSet::new();
    let mut doc_of = |name: &str| {
        let (name, doc) = members.get_key_value(name)?;
        placed.insert(name.as_str());
        Some(doc)
    };
    let mut out = vec![];
    if !doc.is_empty() {
        out.push(comment_lines(doc, ""));
    }
    // A function's members are its parameters, never lines of its body.
    let is_fn = printed.starts_with("fn ") || printed.starts_with("pub fn ");
    let mut lines = printed.split('\n');
    // How many lines belong to the attributes above, whose doc is there already.
    let mut attributed = 0;
    // Whether these are the parameters of a function whose head is printed on several lines.
    let mut in_head = false;
    while let Some(line) = lines.next() {
        // A function whose parameters have docs: one parameter a line, each doc above its own.
        if (line.starts_with("fn ") || line.starts_with("pub fn "))
            && let Some((head, params, tail)) = split_params(line)
            && params.iter().any(|p| members.contains_key(param_name(p)))
        {
            out.push(format!("{head}("));
            for p in &params {
                if let Some(d) = doc_of(param_name(p)) {
                    out.push(comment_lines(d, "  "));
                }
                out.push(format!("  {p},"));
            }
            out.push(format!("){tail}"));
            continue;
        }
        let t = line.trim_start();
        let indent = &line[..line.len() - t.len()];
        if is_fn && line.ends_with('(') && indent.is_empty() {
            in_head = true;
        } else if in_head {
            in_head = !indent.is_empty();
            if in_head && let Some(d) = doc_of(param_name(t)) {
                out.push(comment_lines(d, indent));
            }
        } else if attributed > 0 {
            attributed -= 1;
        } else if !indent.is_empty() && !is_fn {
            let mut name = t.strip_prefix("| ").or_else(|| t.strip_prefix("fn ")).unwrap_or(t);
            let mut text;
            if let Some(attributes) = name.strip_prefix("#[") {
                text = attributes.to_string();
                let mut below = lines.clone();
                while after_attributes(&text).trim().is_empty()
                    && let Some(l) = below.next()
                {
                    attributed += 1;
                    text = format!("{text}\n{l}");
                }
                name = after_attributes(&text).trim_start();
            }
            let end = name.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '\'')).unwrap_or(name.len());
            if let Some(d) = doc_of(&name[..end]) {
                out.push(comment_lines(d, indent));
            }
        }
        out.push(line.to_string());
    }
    (out.join("\n"), placed)
}

/// What follows the `]` that ends attributes, given what follows their `#[`.
fn after_attributes(s: &str) -> &str {
    let (mut depth, mut text, mut escaped) = (0, false, false);
    for (i, c) in s.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if text => escaped = true,
            '"' => text = !text,
            _ if text => {}
            '[' => depth += 1,
            ']' if depth == 0 => return &s[i + 1..],
            ']' => depth -= 1,
            _ => {}
        }
    }
    ""
}

fn param_name(p: &str) -> &str {
    p.split(':').next().unwrap_or(p).trim()
}

/// `fn f<a>(x: Int, g: fn(a) -> b): T {` as (`fn f<a>`, [`x: Int`, `g: fn(a) -> b`], `: T {`).
fn split_params(line: &str) -> Option<(String, Vec<String>, String)> {
    let open = line.find('(')?;
    let mut depth = 0i32;
    let mut parts = vec![];
    let mut cur = String::new();
    let mut prev = ' ';
    for (i, c) in line[open + 1..].char_indices() {
        match c {
            '(' | '<' | '[' | '{' => depth += 1,
            '>' if prev == '-' => {}
            ')' | '>' | ']' | '}' if depth > 0 => depth -= 1,
            ')' => {
                if !cur.trim().is_empty() {
                    parts.push(cur.trim().to_string());
                }
                return Some((line[..open].to_string(), parts, line[open + 1 + i + 1..].to_string()));
            }
            ',' if depth == 0 => {
                parts.push(cur.trim().to_string());
                cur.clear();
                prev = c;
                continue;
            }
            _ => {}
        }
        cur.push(c);
        prev = c;
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_functions_parameter_docs_go_above_each_parameter() {
        let mut m = indexmap::IndexMap::new();
        m.insert("g".to_string(), "Called on each.".to_string());
        let out = super::with_docs("fn each<a, b>(xs: List<a>, g: fn(a) -> b / {e}): List<b> {\n  List.map(xs, g)\n}", "Maps.", &m);
        assert_eq!(out, "/// Maps.\nfn each<a, b>(\n  xs: List<a>,\n  /// Called on each.\n  g: fn(a) -> b / {e},\n): List<b> {\n  List.map(xs, g)\n}");
    }

    #[test]
    fn also_where_each_parameter_has_its_own_line_already() {
        let printed = "pub fn each<a>(\n  xs: List<a>,\n  g: fn(a) -> Int,\n): List<Int> {\n  List.map(\n    xs,\n    g,\n  )\n}";
        let docs = |of: &[&str]| of.iter().map(|p| (p.to_string(), format!("About {p}."))).collect();
        let out = super::with_docs(printed, "Maps.", &docs(&["g"]));
        assert_eq!(out, format!("/// Maps.\n{}", printed.replacen("  g:", "  /// About g.\n  g:", 1)));
        let out = super::with_docs(printed, "", &docs(&["xs", "g"]));
        assert_eq!(out, printed.replacen("  xs:", "  /// About xs.\n  xs:", 1).replacen("  g:", "  /// About g.\n  g:", 1));
    }

    use super::*;

    #[test]
    fn finds_named_links_but_not_brackets_or_code() {
        let md = "Like [List.take], but see [the other one][List.drop] and [S0314].\n\nNot [1, 2] or `[List.take]`.\n\n    [Code.block]\n";
        let ls = scan(md);
        let names: Vec<&str> = ls.iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, ["List.take", "List.drop", "S0314"]);
        assert_eq!(ls[1].label.as_deref(), Some("the other one"));
        let stored = encode(md, &ls);
        assert!(stored.starts_with("Like [](shadow:0), but see [the other one](shadow:1) and [](shadow:2)."), "{stored}");
        let back = decode(&stored, &|i| ["List.take", "List.dropped", "S0314"][i].to_string());
        assert_eq!(back, md.replace("[List.drop]", "[List.dropped]"));
    }

    #[test]
    fn url_links_stay_links() {
        let md = "See [the guide](https://example.com/guide) and [Name].";
        let ls = scan(md);
        assert_eq!(ls.len(), 1);
        assert_eq!(ls[0].name, "Name");
    }

    #[test]
    fn code_blocks_by_language() {
        let md = "Text\n\n```\nList.take([1, 2], 1) == [1]\n```\n\n```json\n{}\n```\n";
        let cs = code_blocks(md);
        assert_eq!(cs.len(), 2);
        assert!(cs[0].is_shadow());
        assert_eq!(cs[0].code, "List.take([1, 2], 1) == [1]");
        assert!(!cs[1].is_shadow());
    }

    #[test]
    fn docs_go_above_members() {
        let mut m = indexmap::IndexMap::new();
        m.insert("Circle".to_string(), "A round one.".to_string());
        m.insert("w".to_string(), "Width.".to_string());
        assert_eq!(
            with_docs("type Shape =\n  | Circle(Int)\n  | Square(Int)", "A shape.", &m),
            "/// A shape.\ntype Shape =\n  /// A round one.\n  | Circle(Int)\n  | Square(Int)"
        );
        assert_eq!(with_docs("type Box = {\n  w: Int,\n  h: Int\n}", "", &m), "type Box = {\n  /// Width.\n  w: Int,\n  h: Int\n}");
        assert_eq!(with_docs("type Box = {\n  #[was(\"]\")] w: Int\n}", "", &m), "type Box = {\n  /// Width.\n  #[was(\"]\")] w: Int\n}");
        assert_eq!(with_docs("type Box = {\n  #[was(\"x\")]\n  w: Int\n}", "", &m), "type Box = {\n  /// Width.\n  #[was(\"x\")]\n  w: Int\n}");
        assert_eq!(
            with_docs("type Shape =\n  | Square(Int)\n  | #[was(\"Square\")] Circle(Int)", "", &m),
            "type Shape =\n  | Square(Int)\n  /// A round one.\n  | #[was(\"Square\")] Circle(Int)"
        );
        let all = with_all_docs("type Box = {\n  w: Int\n}", "A box.", &m);
        assert!(all.starts_with("/// A box.\ntype Box = {\n  /// Width.\n  w: Int\n}\n/// `") && all.contains("`, which it doesn't have: "), "{all}");
    }

    #[test]
    fn comment_lines_keep_blank_lines() {
        assert_eq!(comment_lines("One.\n\nTwo.", "  "), "  /// One.\n  ///\n  /// Two.");
    }
}
