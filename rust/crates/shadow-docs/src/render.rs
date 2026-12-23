//! One doc tree, many renderers: a terminal, Markdown (editor hovers, `page.md`,
//! agents), HTML (Hub pages and `shadow doc --out`) and JSON (MCP and anyone else).

use crate::tree::{Block, Inline};
use serde_json::{Value, json};

/// What a named link points at today.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Resolved {
    /// Today's name for the target (the name as written if the target is gone).
    pub name: String,
    /// Where a page for it is, when the renderer has pages.
    pub url: Option<String>,
    /// "def", "builtin", "type", "effect", "error", "lint", "lib" or "missing".
    pub kind: String,
}

pub type Resolve<'a> = &'a dyn Fn(usize) -> Resolved;

fn inline_plain(inl: &[Inline], r: Resolve, out: &mut String) {
    for i in inl {
        match i {
            Inline::Text { t } | Inline::Code { t } => out.push_str(t),
            Inline::Em { inl } | Inline::Strong { inl } | Inline::Strike { inl } | Inline::Link { inl, .. } => inline_plain(inl, r, out),
            Inline::Ref { i, inl } => {
                if inl.is_empty() {
                    out.push_str(&r(*i).name)
                } else {
                    inline_plain(inl, r, out)
                }
            }
            Inline::Break => out.push(' '),
        }
    }
}

/// The doc as plain text, for search.
pub fn plain(blocks: &[Block], r: Resolve) -> String {
    let mut out = String::new();
    for b in blocks {
        block_plain(b, r, &mut out);
    }
    out.trim().to_string()
}

fn block_plain(b: &Block, r: Resolve, out: &mut String) {
    match b {
        Block::P { inl } | Block::H { inl, .. } => {
            inline_plain(inl, r, out);
            out.push('\n');
        }
        Block::List { items, .. } => {
            for it in items {
                for b in it {
                    block_plain(b, r, out);
                }
            }
        }
        Block::Code { code, result, .. } => {
            out.push_str(code);
            out.push('\n');
            if let Some(r) = result {
                out.push_str(r);
                out.push('\n');
            }
        }
        Block::Quote { blocks, .. } => {
            for b in blocks {
                block_plain(b, r, out);
            }
        }
        Block::Table { head, rows } => {
            for c in head.iter().chain(rows.iter().flatten()) {
                inline_plain(c, r, out);
                out.push(' ');
            }
            out.push('\n');
        }
        Block::Rule => {}
    }
}

/// The first paragraph as one line of plain text: the doc's summary in lists and search.
pub fn summary(blocks: &[Block], r: Resolve) -> String {
    for b in blocks {
        if let Block::P { inl } = b {
            let mut s = String::new();
            inline_plain(inl, r, &mut s);
            return s.split_whitespace().collect::<Vec<_>>().join(" ");
        }
    }
    String::new()
}

// ---------- Markdown ----------

fn inline_md(inl: &[Inline], r: Resolve, out: &mut String) {
    for i in inl {
        match i {
            Inline::Text { t } => out.push_str(t),
            Inline::Code { t } => {
                let fence = if t.contains('`') { "``" } else { "`" };
                out.push_str(&format!("{fence}{t}{fence}"));
            }
            Inline::Em { inl } => {
                out.push('*');
                inline_md(inl, r, out);
                out.push('*');
            }
            Inline::Strong { inl } => {
                out.push_str("**");
                inline_md(inl, r, out);
                out.push_str("**");
            }
            Inline::Strike { inl } => {
                out.push_str("~~");
                inline_md(inl, r, out);
                out.push_str("~~");
            }
            Inline::Link { url, inl } => {
                out.push('[');
                inline_md(inl, r, out);
                out.push_str(&format!("]({url})"));
            }
            Inline::Ref { i, inl } => {
                let t = r(*i);
                let mut text = String::new();
                if inl.is_empty() {
                    text = format!("`{}`", t.name);
                } else {
                    inline_md(inl, r, &mut text);
                }
                match &t.url {
                    Some(u) => out.push_str(&format!("[{text}]({u})")),
                    None => out.push_str(&text),
                }
            }
            Inline::Break => out.push_str("  \n"),
        }
    }
}

fn block_md(b: &Block, r: Resolve, indent: &str, out: &mut String) {
    match b {
        Block::P { inl } => {
            out.push_str(indent);
            inline_md(inl, r, out);
            out.push_str("\n\n");
        }
        Block::H { level, inl } => {
            out.push_str(&format!("{indent}{} ", "#".repeat(*level as usize)));
            inline_md(inl, r, out);
            out.push_str("\n\n");
        }
        Block::List { ordered, start, items } => {
            for (n, it) in items.iter().enumerate() {
                let mark = if *ordered { format!("{}. ", *start as usize + n) } else { "- ".into() };
                let mut inner = String::new();
                let pad = " ".repeat(mark.len());
                for b in it {
                    block_md(b, r, "", &mut inner);
                }
                for (k, line) in inner.trim_end().lines().enumerate() {
                    if k == 0 {
                        out.push_str(&format!("{indent}{mark}{line}\n"));
                    } else if line.is_empty() {
                        out.push('\n');
                    } else {
                        out.push_str(&format!("{indent}{pad}{line}\n"));
                    }
                }
            }
            out.push('\n');
        }
        Block::Code { lang, code, result } => {
            let lang = if lang.is_empty() { "shadow" } else { lang };
            out.push_str(&format!("{indent}```{lang}\n"));
            for l in code.lines() {
                out.push_str(&format!("{indent}{l}\n"));
            }
            if let Some(r) = result {
                for l in r.lines() {
                    out.push_str(&format!("{indent}// ⇒ {l}\n"));
                }
            }
            out.push_str(&format!("{indent}```\n\n"));
        }
        Block::Quote { callout, blocks } => {
            let mut inner = String::new();
            if let Some(c) = callout {
                inner.push_str(&format!("**{}{}:** ", c[..1].to_uppercase(), &c[1..]));
            }
            for b in blocks {
                block_md(b, r, "", &mut inner);
            }
            for line in inner.trim_end().lines() {
                out.push_str(&format!("{indent}> {line}\n").replace("> \n", ">\n"));
            }
            out.push('\n');
        }
        Block::Table { head, rows } => {
            let cell = |c: &Vec<Inline>| {
                let mut s = String::new();
                inline_md(c, r, &mut s);
                s.replace('|', "\\|")
            };
            out.push_str(&format!("{indent}| {} |\n", head.iter().map(cell).collect::<Vec<_>>().join(" | ")));
            out.push_str(&format!("{indent}|{}\n", "---|".repeat(head.len())));
            for row in rows {
                out.push_str(&format!("{indent}| {} |\n", row.iter().map(cell).collect::<Vec<_>>().join(" | ")));
            }
            out.push('\n');
        }
        Block::Rule => out.push_str(&format!("{indent}---\n\n")),
    }
}

/// The doc as Markdown, with named links as their names (linked when they have a URL).
pub fn markdown(blocks: &[Block], r: Resolve) -> String {
    let mut out = String::new();
    for b in blocks {
        block_md(b, r, "", &mut out);
    }
    out.trim_end().to_string()
}

// ---------- HTML ----------

pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

fn inline_html(inl: &[Inline], r: Resolve, out: &mut String) {
    for i in inl {
        match i {
            Inline::Text { t } => out.push_str(&escape(t)),
            Inline::Code { t } => out.push_str(&format!("<code>{}</code>", escape(t))),
            Inline::Em { inl } => {
                out.push_str("<em>");
                inline_html(inl, r, out);
                out.push_str("</em>");
            }
            Inline::Strong { inl } => {
                out.push_str("<strong>");
                inline_html(inl, r, out);
                out.push_str("</strong>");
            }
            Inline::Strike { inl } => {
                out.push_str("<s>");
                inline_html(inl, r, out);
                out.push_str("</s>");
            }
            Inline::Link { url, inl } => {
                out.push_str(&format!("<a href=\"{}\" rel=\"nofollow\">", escape(url)));
                inline_html(inl, r, out);
                out.push_str("</a>");
            }
            Inline::Ref { i, inl } => {
                let t = r(*i);
                let mut text = String::new();
                if inl.is_empty() {
                    text = format!("<code>{}</code>", escape(&t.name));
                } else {
                    inline_html(inl, r, &mut text);
                }
                match &t.url {
                    Some(u) => out.push_str(&format!("<a class=\"ref {}\" href=\"{}\">{text}</a>", escape(&t.kind), escape(u))),
                    None => out.push_str(&format!("<span class=\"ref {}\">{text}</span>", escape(&t.kind))),
                }
            }
            Inline::Break => out.push_str("<br>"),
        }
    }
}

fn block_html(b: &Block, r: Resolve, out: &mut String) {
    match b {
        Block::P { inl } => {
            out.push_str("<p>");
            inline_html(inl, r, out);
            out.push_str("</p>\n");
        }
        Block::H { level, inl } => {
            // Doc headings sit under the page's own title and name.
            let l = (*level + 2).min(6);
            out.push_str(&format!("<h{l}>"));
            inline_html(inl, r, out);
            out.push_str(&format!("</h{l}>\n"));
        }
        Block::List { ordered, start, items } => {
            if *ordered {
                out.push_str(&if *start == 1 { "<ol>".to_string() } else { format!("<ol start=\"{start}\">") });
            } else {
                out.push_str("<ul>");
            }
            for it in items {
                out.push_str("<li>");
                // A one-paragraph item draws without its <p>.
                if let [Block::P { inl }] = it.as_slice() {
                    inline_html(inl, r, out);
                } else {
                    for b in it {
                        block_html(b, r, out);
                    }
                }
                out.push_str("</li>");
            }
            out.push_str(if *ordered { "</ol>\n" } else { "</ul>\n" });
        }
        Block::Code { lang, code, result } => {
            let cls = if lang.is_empty() { "shadow".to_string() } else { escape(lang) };
            out.push_str(&format!("<pre class=\"code {cls}\"><code>{}</code></pre>\n", escape(code)));
            if let Some(r) = result {
                out.push_str(&format!("<pre class=\"result\"><code>{}</code></pre>\n", escape(r)));
            }
        }
        Block::Quote { callout, blocks } => {
            match callout {
                Some(c) => out.push_str(&format!("<aside class=\"callout {}\">", escape(c))),
                None => out.push_str("<blockquote>"),
            }
            for b in blocks {
                block_html(b, r, out);
            }
            out.push_str(if callout.is_some() { "</aside>\n" } else { "</blockquote>\n" });
        }
        Block::Table { head, rows } => {
            out.push_str("<table><thead><tr>");
            for c in head {
                out.push_str("<th>");
                inline_html(c, r, out);
                out.push_str("</th>");
            }
            out.push_str("</tr></thead><tbody>");
            for row in rows {
                out.push_str("<tr>");
                for c in row {
                    out.push_str("<td>");
                    inline_html(c, r, out);
                    out.push_str("</td>");
                }
                out.push_str("</tr>");
            }
            out.push_str("</tbody></table>\n");
        }
        Block::Rule => out.push_str("<hr>\n"),
    }
}

/// The doc as an HTML fragment. Every piece of text is escaped; only safe URLs are links.
pub fn html(blocks: &[Block], r: Resolve) -> String {
    let mut out = String::new();
    for b in blocks {
        block_html(b, r, &mut out);
    }
    out
}

// ---------- terminal ----------

struct Term {
    color: bool,
}

impl Term {
    fn wrap(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }
    fn inline(&self, inl: &[Inline], r: Resolve, out: &mut String) {
        for i in inl {
            match i {
                Inline::Text { t } => out.push_str(t),
                Inline::Code { t } => out.push_str(&self.wrap("36", &if self.color { t.clone() } else { format!("`{t}`") })),
                Inline::Em { inl } => {
                    let mut s = String::new();
                    self.inline(inl, r, &mut s);
                    out.push_str(&self.wrap("3", &s));
                }
                Inline::Strong { inl } => {
                    let mut s = String::new();
                    self.inline(inl, r, &mut s);
                    out.push_str(&self.wrap("1", &s));
                }
                Inline::Strike { inl } => self.inline(inl, r, out),
                Inline::Link { url, inl } => {
                    let mut s = String::new();
                    self.inline(inl, r, &mut s);
                    out.push_str(&format!("{s} ({url})"));
                }
                Inline::Ref { i, inl } => {
                    let t = r(*i);
                    // A guide is read with `shadow doc <guide>`; the README with `shadow doc`.
                    let target = if t.kind == "guide" {
                        let doc = if t.name == "README" { "" } else { t.name.strip_suffix(".README").unwrap_or(&t.name) };
                        format!("shadow doc {doc}").trim_end().to_string()
                    } else {
                        t.name.clone()
                    };
                    if inl.is_empty() {
                        out.push_str(&self.wrap("4", &if t.kind == "guide" { target } else { t.name.clone() }));
                    } else {
                        let mut s = String::new();
                        self.inline(inl, r, &mut s);
                        out.push_str(&format!("{} ({target})", self.wrap("4", &s)));
                    }
                }
                Inline::Break => out.push('\n'),
            }
        }
    }
    fn block(&self, b: &Block, r: Resolve, indent: &str, out: &mut String) {
        match b {
            Block::P { inl } => {
                let mut s = String::new();
                self.inline(inl, r, &mut s);
                for line in fill(&s, 78usize.saturating_sub(indent.len())) {
                    out.push_str(&format!("{indent}{line}\n"));
                }
                out.push('\n');
            }
            Block::H { inl, .. } => {
                let mut s = String::new();
                self.inline(inl, r, &mut s);
                out.push_str(&format!("{indent}{}\n\n", self.wrap("1", &s)));
            }
            Block::List { ordered, start, items } => {
                for (n, it) in items.iter().enumerate() {
                    let mark = if *ordered { format!("{}. ", *start as usize + n) } else { "• ".into() };
                    let mut inner = String::new();
                    for b in it {
                        self.block(b, r, "", &mut inner);
                    }
                    let pad = " ".repeat(mark.chars().count());
                    for (k, line) in inner.trim_end().lines().enumerate() {
                        if k == 0 {
                            out.push_str(&format!("{indent}{mark}{line}\n"));
                        } else if line.is_empty() {
                            out.push('\n');
                        } else {
                            out.push_str(&format!("{indent}{pad}{line}\n"));
                        }
                    }
                }
                out.push('\n');
            }
            Block::Code { code, result, .. } => {
                for l in code.lines() {
                    out.push_str(&format!("{indent}    {}\n", self.wrap("36", l)));
                }
                if let Some(r) = result {
                    for l in r.lines() {
                        out.push_str(&format!("{indent}    {}\n", self.wrap("2", &format!("⇒ {l}"))));
                    }
                }
                out.push('\n');
            }
            Block::Quote { callout, blocks } => {
                let mut inner = String::new();
                if let Some(c) = callout {
                    inner.push_str(&self.wrap("1", &format!("{}{}: ", c[..1].to_uppercase(), &c[1..])));
                }
                for b in blocks {
                    self.block(b, r, "", &mut inner);
                }
                let bar = match callout.as_deref() {
                    Some("warning") | Some("caution") | Some("deprecated") => self.wrap("33", "│"),
                    _ => self.wrap("2", "│"),
                };
                for line in inner.trim_end().lines() {
                    out.push_str(&format!("{indent}{bar} {line}\n"));
                }
                out.push('\n');
            }
            Block::Table { head, rows } => {
                let cell = |c: &Vec<Inline>| {
                    let mut s = String::new();
                    self.inline(c, r, &mut s);
                    s
                };
                let all: Vec<Vec<String>> = std::iter::once(head).chain(rows.iter()).map(|row| row.iter().map(cell).collect()).collect();
                let cols = all.iter().map(Vec::len).max().unwrap_or(0);
                let widths: Vec<usize> = (0..cols).map(|c| all.iter().map(|row| row.get(c).map_or(0, |s| s.chars().count())).max().unwrap_or(0)).collect();
                for (k, row) in all.iter().enumerate() {
                    let line: Vec<String> = (0..cols).map(|c| format!("{:w$}", row.get(c).map(String::as_str).unwrap_or(""), w = widths[c])).collect();
                    let text = line.join("  ");
                    out.push_str(&format!("{indent}{}\n", if k == 0 { self.wrap("1", text.trim_end()) } else { text.trim_end().to_string() }));
                }
                out.push('\n');
            }
            Block::Rule => out.push_str(&format!("{indent}{}\n\n", "─".repeat(40))),
        }
    }
}

/// Greedy line filling on spaces. Lines with escape codes count them, which only makes lines shorter.
fn fill(s: &str, width: usize) -> Vec<String> {
    let mut lines = vec![];
    for para in s.split('\n') {
        let mut cur = String::new();
        for w in para.split(' ').filter(|w| !w.is_empty()) {
            if !cur.is_empty() && cur.chars().count() + 1 + w.chars().count() > width {
                lines.push(std::mem::take(&mut cur));
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(w);
        }
        lines.push(cur);
    }
    lines
}

/// The doc for a terminal, wrapped at 78 columns.
pub fn terminal(blocks: &[Block], r: Resolve, color: bool) -> String {
    let t = Term { color };
    let mut out = String::new();
    for b in blocks {
        t.block(b, r, "", &mut out);
    }
    out.trim_end().to_string()
}

// ---------- JSON ----------

fn inline_json(inl: &[Inline], r: Resolve) -> Value {
    Value::Array(
        inl.iter()
            .map(|i| match i {
                Inline::Ref { i, inl } => {
                    let t = r(*i);
                    json!({ "k": "ref", "name": t.name, "kind": t.kind, "url": t.url, "inl": inline_json(inl, r) })
                }
                Inline::Em { inl } => json!({ "k": "em", "inl": inline_json(inl, r) }),
                Inline::Strong { inl } => json!({ "k": "strong", "inl": inline_json(inl, r) }),
                Inline::Strike { inl } => json!({ "k": "strike", "inl": inline_json(inl, r) }),
                Inline::Link { url, inl } => json!({ "k": "link", "url": url, "inl": inline_json(inl, r) }),
                other => serde_json::to_value(other).expect("inline json"),
            })
            .collect(),
    )
}

fn block_json(b: &Block, r: Resolve) -> Value {
    match b {
        Block::P { inl } => json!({ "k": "p", "inl": inline_json(inl, r) }),
        Block::H { level, inl } => json!({ "k": "h", "level": level, "inl": inline_json(inl, r) }),
        Block::List { ordered, start, items } => {
            json!({ "k": "list", "ordered": ordered, "start": start, "items": items.iter().map(|it| Value::Array(it.iter().map(|b| block_json(b, r)).collect())).collect::<Vec<_>>() })
        }
        Block::Quote { callout, blocks } => json!({ "k": "quote", "callout": callout, "blocks": blocks.iter().map(|b| block_json(b, r)).collect::<Vec<_>>() }),
        Block::Table { head, rows } => json!({
            "k": "table",
            "head": head.iter().map(|c| inline_json(c, r)).collect::<Vec<_>>(),
            "rows": rows.iter().map(|row| row.iter().map(|c| inline_json(c, r)).collect::<Vec<_>>()).collect::<Vec<_>>(),
        }),
        other => serde_json::to_value(other).expect("block json"),
    }
}

/// The doc tree as JSON, with each named link carrying today's name, kind and URL.
pub fn to_json(blocks: &[Block], r: Resolve) -> Value {
    Value::Array(blocks.iter().map(|b| block_json(b, r)).collect())
}

// ---------- flat: for pages that decode JSON into plain records ----------

#[derive(Clone, Default)]
struct Style {
    code: bool,
    em: bool,
    strong: bool,
    strike: bool,
    url: Option<String>,
    r#ref: Option<(String, String)>,
}

fn span(t: &str, st: &Style) -> Value {
    let mut m = serde_json::Map::new();
    m.insert("t".into(), Value::String(t.into()));
    for (k, on) in [("code", st.code), ("em", st.em), ("strong", st.strong), ("strike", st.strike)] {
        if on {
            m.insert(k.into(), Value::Bool(true));
        }
    }
    if let Some(u) = &st.url {
        m.insert("url".into(), Value::String(u.clone()));
    }
    if let Some((name, kind)) = &st.r#ref {
        m.insert("to".into(), Value::String(name.clone()));
        m.insert("toKind".into(), Value::String(kind.clone()));
    }
    Value::Object(m)
}

fn spans(inl: &[Inline], st: &Style, r: Resolve, out: &mut Vec<Value>) {
    for i in inl {
        match i {
            Inline::Text { t } => out.push(span(t, st)),
            Inline::Code { t } => out.push(span(t, &Style { code: true, ..st.clone() })),
            Inline::Em { inl } => spans(inl, &Style { em: true, ..st.clone() }, r, out),
            Inline::Strong { inl } => spans(inl, &Style { strong: true, ..st.clone() }, r, out),
            Inline::Strike { inl } => spans(inl, &Style { strike: true, ..st.clone() }, r, out),
            Inline::Link { url, inl } => spans(inl, &Style { url: Some(url.clone()), ..st.clone() }, r, out),
            Inline::Ref { i, inl } => {
                let x = r(*i);
                let st = Style { r#ref: Some((x.name.clone(), x.kind.clone())), ..st.clone() };
                if inl.is_empty() {
                    out.push(span(&x.name, &Style { code: true, ..st }));
                } else {
                    spans(inl, &st, r, out);
                }
            }
            Inline::Break => out.push(span("\n", st)),
        }
    }
}

fn flat_into(blocks: &[Block], depth: usize, quote: Option<&str>, r: Resolve, out: &mut Vec<Value>) {
    let push = |mut v: serde_json::Map<String, Value>, out: &mut Vec<Value>| {
        if depth > 0 {
            v.insert("depth".into(), Value::from(depth));
        }
        if let Some(q) = quote {
            v.insert("quote".into(), Value::String(q.into()));
        }
        out.push(Value::Object(v));
    };
    let line = |inl: &[Inline]| {
        let mut v = vec![];
        spans(inl, &Style::default(), r, &mut v);
        Value::Array(v)
    };
    for b in blocks {
        let mut m = serde_json::Map::new();
        match b {
            Block::P { inl } => {
                m.insert("k".into(), "p".into());
                m.insert("spans".into(), line(inl));
                push(m, out);
            }
            Block::H { level, inl } => {
                m.insert("k".into(), "h".into());
                m.insert("level".into(), Value::from(*level));
                m.insert("spans".into(), line(inl));
                push(m, out);
            }
            Block::List { ordered, start, items } => {
                for (n, item) in items.iter().enumerate() {
                    // An item is its first paragraph; anything after it follows, one level in.
                    let (first, rest) = match item.split_first() {
                        Some((Block::P { inl }, rest)) => (line(inl), rest),
                        _ => (Value::Array(vec![]), &item[..]),
                    };
                    let mut m = serde_json::Map::new();
                    m.insert("k".into(), "li".into());
                    m.insert("spans".into(), first);
                    if *ordered {
                        m.insert("n".into(), Value::from(*start + n as u64));
                    }
                    push(m, out);
                    flat_into(rest, depth + 1, quote, r, out);
                }
            }
            Block::Code { lang, code, result } => {
                m.insert("k".into(), "code".into());
                m.insert("code".into(), Value::String(code.clone()));
                if !lang.is_empty() {
                    m.insert("lang".into(), Value::String(lang.clone()));
                }
                if let Some(x) = result {
                    m.insert("result".into(), Value::String(x.clone()));
                }
                push(m, out);
            }
            Block::Quote { callout, blocks } => flat_into(blocks, depth, Some(callout.as_deref().unwrap_or("quote")), r, out),
            Block::Table { head, rows } => {
                m.insert("k".into(), "table".into());
                m.insert("head".into(), Value::Array(head.iter().map(|c| line(c)).collect()));
                m.insert("rows".into(), Value::Array(rows.iter().map(|row| Value::Array(row.iter().map(|c| line(c)).collect())).collect()));
                push(m, out);
            }
            Block::Rule => {
                m.insert("k".into(), "rule".into());
                push(m, out);
            }
        }
    }
}

/// The doc as a flat list of blocks, each with flat spans of styled text, for a page that
/// decodes JSON into plain records: `{k: "p"|"h"|"li"|"code"|"table"|"rule", spans,
/// level, id, n, depth, quote, code, lang, result, head, rows}` and spans `{t, code, em,
/// strong, strike, url, to, toKind}`. Nesting becomes `depth`; quotes become `quote`; a line
/// broken on purpose is a span of its own, `"\n"`.
pub fn flat(blocks: &[Block], r: Resolve) -> Value {
    let mut out = vec![];
    flat_into(blocks, 0, None, r, &mut out);
    let mut seen = std::collections::HashMap::new();
    for b in out.iter_mut().filter(|b| b["k"] == "h") {
        let text: String = b["spans"].as_array().into_iter().flatten().filter_map(|s| s["t"].as_str()).collect();
        let id = heading_id(&text);
        let n = seen.entry(id.clone()).and_modify(|n| *n += 1).or_insert(0);
        b["id"] = Value::String(if *n == 0 { id } else { format!("{id}-{n}") });
    }
    Value::Array(out)
}

/// What a link to a heading calls it, as GitHub makes it of the heading's text: `#hello-world`.
pub fn heading_id(text: &str) -> String {
    let kept = text.trim().chars().filter(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '_'));
    kept.collect::<String>().to_lowercase().replace(' ', "-")
}

/// What someone wrote about code (a merge request's description, a comment), as `flat` gives a
/// doc: Markdown whose lines end where they were ended. A name in backticks or brackets links to
/// what `kind_of` says it is ("def", "builtin"); one it doesn't know stays as written.
pub fn message(md: &str, kind_of: &dyn Fn(&str) -> Option<&'static str>) -> Value {
    let links: Vec<_> = crate::scan(md).into_iter().filter(|w| kind_of(&w.name).is_some()).collect();
    let mut names: Vec<String> = links.iter().map(|l| l.name.clone()).collect();
    let mut blocks = crate::tree::parse_with(&crate::encode(md, &links), true);
    crate::tree::each_inline(&mut blocks, &mut |i| {
        if let Inline::Code { t } = i {
            let name = t.strip_suffix("()").unwrap_or(t);
            if kind_of(name).is_some() {
                names.push(name.to_string());
                *i = Inline::Ref { i: names.len() - 1, inl: vec![Inline::Code { t: t.clone() }] };
            }
        }
    });
    flat(&blocks, &|i| {
        let name = names.get(i).cloned().unwrap_or_default();
        Resolved { kind: kind_of(&name).unwrap_or("missing").into(), name, url: None }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::parse;

    fn res(i: usize) -> Resolved {
        Resolved { name: ["List.take", "Db"][i].into(), url: Some(format!("/x/{i}")), kind: "def".into() }
    }

    #[test]
    fn renders_everywhere() {
        let t = parse("Takes from a list, like [](shadow:0).\n\n- uses [the store](shadow:1)\n\n```\nList.take([1], 1) == [1]\n```");
        assert_eq!(summary(&t, &res), "Takes from a list, like List.take.");
        let md = markdown(&t, &res);
        assert!(md.contains("[`List.take`](/x/0)"), "{md}");
        assert!(md.contains("[the store](/x/1)"), "{md}");
        assert!(md.contains("```shadow\nList.take([1], 1) == [1]\n```"), "{md}");
        let h = html(&t, &res);
        assert!(h.contains("<a class=\"ref def\" href=\"/x/0\"><code>List.take</code></a>"), "{h}");
        assert!(h.contains("<pre class=\"code shadow\"><code>List.take([1], 1) == [1]</code></pre>"), "{h}");
        let term = terminal(&t, &res, false);
        assert!(term.contains("• uses the store (Db)"), "{term}");
        assert!(term.contains("    List.take([1], 1) == [1]"), "{term}");
        let j = to_json(&t, &res);
        assert_eq!(j[0]["inl"][1]["name"], "List.take");
        let f = flat(&t, &res);
        assert_eq!(f[0]["spans"][1], serde_json::json!({ "t": "List.take", "code": true, "to": "List.take", "toKind": "def" }));
        assert_eq!(f[1]["k"], "li");
        assert_eq!(f[1]["spans"][1], serde_json::json!({ "t": "the store", "to": "Db", "toKind": "def" }));
        assert_eq!(f[2]["code"], "List.take([1], 1) == [1]");
    }

    #[test]
    fn a_message_keeps_its_lines_and_links_the_names_it_knows() {
        let kind = |n: &str| match n {
            "chat.join" => Some("def"),
            "List.map" => Some("builtin"),
            _ => None,
        };
        let m = message("Moves `chat.join()` and [List.map]\nout of `the way`, see [1].\n\n- one\n- `chat.gone`\n\n```\na\n  b\n```", &kind);
        assert_eq!(
            m[0]["spans"],
            serde_json::json!([
                { "t": "Moves " },
                { "t": "chat.join()", "code": true, "to": "chat.join", "toKind": "def" },
                { "t": " and " },
                { "t": "List.map", "code": true, "to": "List.map", "toKind": "builtin" },
                { "t": "\n" },
                { "t": "out of " },
                { "t": "the way", "code": true },
                { "t": ", see [1]." },
            ])
        );
        assert_eq!((&m[1]["k"], &m[2]["spans"][0]), (&serde_json::json!("li"), &serde_json::json!({ "t": "chat.gone", "code": true })));
        assert_eq!(m[3]["code"], "a\n  b");
        // A placeholder typed by hand names nothing.
        assert_eq!(message("[x](shadow:7)", &kind)[0]["spans"][0]["toKind"], "missing");
    }

    #[test]
    fn html_escapes_everything() {
        let t = parse("a <b>bold</b> & `<i>`");
        let h = html(&t, &|_| Resolved::default());
        assert!(!h.contains("<b>") && !h.contains("<i>"), "{h}");
    }
}
