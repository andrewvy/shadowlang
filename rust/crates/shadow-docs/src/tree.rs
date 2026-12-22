//! The doc tree: what every renderer draws.
//!
//! Raw HTML is kept as plain text (so it is escaped wherever it is drawn), images
//! become their alt text, and a link's URL is kept only for `http`, `https` and
//! `mailto` (and `#` anchors), so a library's docs can't put script on a page.

use crate::{SCHEME, options};
use pulldown_cmark::{BlockQuoteKind, CodeBlockKind, Event, HeadingLevel, Parser, Tag};
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Block {
    P {
        inl: Vec<Inline>,
    },
    H {
        level: u8,
        inl: Vec<Inline>,
    },
    List {
        ordered: bool,
        start: u64,
        items: Vec<Vec<Block>>,
    },
    /// `lang` is empty for Shadowlang. `result`: the value an example computed, shown under it.
    Code {
        lang: String,
        code: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        result: Option<String>,
    },
    /// A quote; `callout` is "note", "tip", "warning" (and so on) for `> Note: ...` or `> [!NOTE]`.
    Quote {
        #[serde(skip_serializing_if = "Option::is_none")]
        callout: Option<String>,
        blocks: Vec<Block>,
    },
    Table {
        head: Vec<Vec<Inline>>,
        rows: Vec<Vec<Vec<Inline>>>,
    },
    Rule,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "k", rename_all = "lowercase")]
pub enum Inline {
    Text {
        t: String,
    },
    Code {
        t: String,
    },
    Em {
        inl: Vec<Inline>,
    },
    Strong {
        inl: Vec<Inline>,
    },
    Strike {
        inl: Vec<Inline>,
    },
    /// A link to a URL.
    Link {
        url: String,
        inl: Vec<Inline>,
    },
    /// A named link: `i` is its place in the doc's links; `inl` is empty when it shows the name.
    Ref {
        i: usize,
        inl: Vec<Inline>,
    },
    Break,
}

fn safe_url(u: &str) -> bool {
    let l = u.trim().to_ascii_lowercase();
    l.starts_with("https://") || l.starts_with("http://") || l.starts_with("mailto:") || l.starts_with('#')
}

enum Frame {
    Block(Vec<Block>),
    Inl(Vec<Inline>),
}

struct Builder {
    /// Open containers: each frame collects children.
    stack: Vec<(Tag<'static>, Frame)>,
    blocks: Vec<Block>,
    table_head: Vec<Vec<Inline>>,
    table_rows: Vec<Vec<Vec<Inline>>>,
    row: Vec<Vec<Inline>>,
    in_head: bool,
}

fn level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

impl Builder {
    fn push_inline(&mut self, i: Inline) {
        if let Some((_, f)) = self.stack.iter_mut().next_back() {
            match f {
                Frame::Inl(v) => {
                    // Join neighbouring text so renderers see whole words.
                    if let (Inline::Text { t }, Some(Inline::Text { t: prev })) = (&i, v.last_mut()) {
                        prev.push_str(t);
                        return;
                    }
                    v.push(i);
                    return;
                }
                Frame::Block(v) => {
                    // Text straight inside a list item (a tight list) gets a paragraph.
                    if let Some(Block::P { inl }) = v.last_mut() {
                        if let (Inline::Text { t }, Some(Inline::Text { t: prev })) = (&i, inl.last_mut()) {
                            prev.push_str(t);
                        } else {
                            inl.push(i);
                        }
                    } else {
                        v.push(Block::P { inl: vec![i] });
                    }
                    return;
                }
            }
        }
        self.blocks.push(Block::P { inl: vec![i] });
    }

    fn push_block(&mut self, b: Block) {
        for (_, f) in self.stack.iter_mut().rev() {
            if let Frame::Block(v) = f {
                v.push(b);
                return;
            }
        }
        self.blocks.push(b);
    }
}

fn callout_of(kind: Option<BlockQuoteKind>, blocks: &mut [Block]) -> Option<String> {
    if let Some(k) = kind {
        return Some(
            match k {
                BlockQuoteKind::Note => "note",
                BlockQuoteKind::Tip => "tip",
                BlockQuoteKind::Important => "important",
                BlockQuoteKind::Warning => "warning",
                BlockQuoteKind::Caution => "caution",
            }
            .into(),
        );
    }
    // `> Note: ...`: the word and colon become the callout.
    let Some(Block::P { inl }) = blocks.first_mut() else { return None };
    let Some(Inline::Text { t }) = inl.first_mut() else { return None };
    for word in ["Note", "Tip", "Important", "Warning", "Caution", "Deprecated"] {
        if let Some(rest) = t.strip_prefix(word).and_then(|r| r.strip_prefix(':')) {
            *t = rest.trim_start().to_string();
            return Some(word.to_ascii_lowercase());
        }
    }
    None
}

/// A doc that says `> Deprecated: ...` at its top level.
pub fn is_deprecated(blocks: &[Block]) -> bool {
    blocks.iter().any(|b| matches!(b, Block::Quote { callout: Some(c), .. } if c == "deprecated"))
}

/// The text of a doc's first heading, when it starts with one (a guide's title).
pub fn title_block(blocks: &[Block]) -> Option<&Block> {
    blocks.iter().find(|b| matches!(b, Block::H { level: 1, .. }))
}

/// Parse stored doc text into blocks.
pub fn parse(md: &str) -> Vec<Block> {
    parse_with(md, false)
}

/// Every inline of these blocks, outermost first.
pub(crate) fn each_inline(blocks: &mut [Block], f: &mut dyn FnMut(&mut Inline)) {
    fn walk(inl: &mut [Inline], f: &mut dyn FnMut(&mut Inline)) {
        for i in inl {
            f(i);
            match i {
                Inline::Em { inl } | Inline::Strong { inl } | Inline::Strike { inl } => walk(inl, f),
                // What is a link already stays the link it is.
                Inline::Text { .. } | Inline::Code { .. } | Inline::Link { .. } | Inline::Ref { .. } | Inline::Break => {}
            }
        }
    }
    for b in blocks {
        match b {
            Block::P { inl } | Block::H { inl, .. } => walk(inl, f),
            Block::List { items, .. } => items.iter_mut().for_each(|it| each_inline(it, f)),
            Block::Quote { blocks, .. } => each_inline(blocks, f),
            Block::Table { head, rows } => {
                head.iter_mut().for_each(|c| walk(c, f));
                rows.iter_mut().flatten().for_each(|c| walk(c, f));
            }
            Block::Code { .. } | Block::Rule => {}
        }
    }
}

/// `lines`: a line's end is one, as in a message, rather than a space, as in a document.
pub(crate) fn parse_with(md: &str, lines: bool) -> Vec<Block> {
    let mut b = Builder { stack: vec![], blocks: vec![], table_head: vec![], table_rows: vec![], row: vec![], in_head: false };
    for ev in Parser::new_ext(md, options()) {
        match ev {
            Event::Start(tag) => {
                let frame = match &tag {
                    Tag::Paragraph
                    | Tag::Heading { .. }
                    | Tag::Emphasis
                    | Tag::Strong
                    | Tag::Strikethrough
                    | Tag::Link { .. }
                    | Tag::Image { .. }
                    | Tag::TableCell => Frame::Inl(vec![]),
                    Tag::CodeBlock(_) => Frame::Inl(vec![]),
                    _ => Frame::Block(vec![]),
                };
                if matches!(tag, Tag::TableHead) {
                    b.in_head = true;
                }
                b.stack.push((tag.into_static(), frame));
            }
            Event::End(end) => {
                let Some((tag, frame)) = b.stack.pop() else { continue };
                let inl = || match &frame {
                    Frame::Inl(v) => v.clone(),
                    Frame::Block(_) => vec![],
                };
                match (tag, end) {
                    (Tag::Paragraph, _) => {
                        let v = inl();
                        b.push_block(Block::P { inl: v });
                    }
                    (Tag::Heading { level: l, .. }, _) => {
                        let v = inl();
                        b.push_block(Block::H { level: level(l), inl: v });
                    }
                    (Tag::CodeBlock(kind), _) => {
                        let lang = match kind {
                            CodeBlockKind::Fenced(info) => info.split_whitespace().next().unwrap_or("").to_string(),
                            CodeBlockKind::Indented => String::new(),
                        };
                        let mut code: String = inl().iter().map(|i| if let Inline::Text { t } = i { t.as_str() } else { "" }).collect();
                        if code.ends_with('\n') {
                            code.pop();
                        }
                        let lang = if matches!(lang.as_str(), "shadow" | "shd" | "shadowlang") { String::new() } else { lang };
                        b.push_block(Block::Code { lang, code, result: None });
                    }
                    (Tag::Emphasis, _) => b.push_inline(Inline::Em { inl: inl() }),
                    (Tag::Strong, _) => b.push_inline(Inline::Strong { inl: inl() }),
                    (Tag::Strikethrough, _) => b.push_inline(Inline::Strike { inl: inl() }),
                    (Tag::Link { dest_url, .. }, _) => {
                        let v = inl();
                        if let Some(i) = dest_url.strip_prefix(SCHEME).and_then(|n| n.parse::<usize>().ok()) {
                            b.push_inline(Inline::Ref { i, inl: v });
                        } else if safe_url(&dest_url) {
                            b.push_inline(Inline::Link { url: dest_url.to_string(), inl: v });
                        } else {
                            for x in v {
                                b.push_inline(x);
                            }
                        }
                    }
                    // An image shows as its alt text.
                    (Tag::Image { .. }, _) => {
                        for x in inl() {
                            b.push_inline(x);
                        }
                    }
                    (Tag::List(start), _) => {
                        let items = match frame {
                            Frame::Block(v) => v
                                .into_iter()
                                .map(|x| match x {
                                    Block::Quote { callout: None, blocks } => blocks,
                                    other => vec![other],
                                })
                                .collect(),
                            Frame::Inl(_) => vec![],
                        };
                        b.push_block(Block::List { ordered: start.is_some(), start: start.unwrap_or(1), items });
                    }
                    // An item is carried to its list as a quote with no callout, then unwrapped.
                    (Tag::Item, _) => {
                        if let Frame::Block(v) = frame {
                            b.push_block(Block::Quote { callout: None, blocks: v });
                        }
                    }
                    (Tag::BlockQuote(kind), _) => {
                        if let Frame::Block(mut v) = frame {
                            let callout = callout_of(kind, &mut v);
                            b.push_block(Block::Quote { callout, blocks: v });
                        }
                    }
                    (Tag::TableCell, _) => {
                        let v = inl();
                        b.row.push(v);
                    }
                    (Tag::TableHead, _) => {
                        b.table_head = std::mem::take(&mut b.row);
                        b.in_head = false;
                    }
                    (Tag::TableRow, _) => {
                        let r = std::mem::take(&mut b.row);
                        b.table_rows.push(r);
                    }
                    (Tag::Table(_), _) => {
                        let head = std::mem::take(&mut b.table_head);
                        let rows = std::mem::take(&mut b.table_rows);
                        b.push_block(Block::Table { head, rows });
                    }
                    // Anything else (HTML blocks, footnotes, definition lists): keep what it holds.
                    (_, _) => match frame {
                        Frame::Block(v) => {
                            for x in v {
                                b.push_block(x);
                            }
                        }
                        Frame::Inl(v) => {
                            for x in v {
                                b.push_inline(x);
                            }
                        }
                    },
                }
            }
            Event::Text(t) => b.push_inline(Inline::Text { t: t.to_string() }),
            Event::Code(t) => b.push_inline(Inline::Code { t: t.to_string() }),
            Event::InlineMath(t) | Event::DisplayMath(t) => b.push_inline(Inline::Code { t: t.to_string() }),
            // Raw HTML is shown as the text it is.
            Event::Html(t) | Event::InlineHtml(t) => b.push_inline(Inline::Text { t: t.to_string() }),
            Event::FootnoteReference(t) => b.push_inline(Inline::Text { t: format!("[^{t}]") }),
            Event::SoftBreak if lines => b.push_inline(Inline::Break),
            Event::SoftBreak => b.push_inline(Inline::Text { t: " ".into() }),
            Event::HardBreak => b.push_inline(Inline::Break),
            Event::Rule => b.push_block(Block::Rule),
            Event::TaskListMarker(done) => b.push_inline(Inline::Text { t: if done { "[x] ".into() } else { "[ ] ".into() } }),
        }
    }
    b.blocks
}

/// Put example results under their code blocks: `results[i]` belongs to the i-th Shadowlang
/// code block, counting nested ones in reading order.
pub fn attach_results(blocks: &mut [Block], results: &std::collections::HashMap<usize, String>) {
    fn walk(bs: &mut [Block], n: &mut usize, results: &std::collections::HashMap<usize, String>) {
        for b in bs {
            match b {
                Block::Code { lang, result, .. } if lang.is_empty() => {
                    if let Some(r) = results.get(n) {
                        *result = Some(r.clone());
                    }
                    *n += 1;
                }
                Block::List { items, .. } => {
                    for it in items {
                        walk(it, n, results);
                    }
                }
                Block::Quote { blocks, .. } => walk(blocks, n, results),
                _ => {}
            }
        }
    }
    let mut n = 0;
    walk(blocks, &mut n, results);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_blocks() {
        let t = parse("# Title\n\nSome *words* and [](shadow:0).\n\n- one\n- two\n\n> Note: careful\n\n```\n1 + 1\n```\n");
        assert!(matches!(&t[0], Block::H { level: 1, .. }));
        let Block::P { inl } = &t[1] else { panic!("{t:?}") };
        assert!(inl.iter().any(|i| matches!(i, Inline::Ref { i: 0, .. })));
        let Block::List { items, .. } = &t[2] else { panic!("{t:?}") };
        assert_eq!(items.len(), 2);
        let Block::Quote { callout, blocks } = &t[3] else { panic!("{t:?}") };
        assert_eq!(callout.as_deref(), Some("note"));
        assert_eq!(blocks[0], Block::P { inl: vec![Inline::Text { t: "careful".into() }] });
        assert_eq!(t[4], Block::Code { lang: String::new(), code: "1 + 1".into(), result: None });
    }

    #[test]
    fn no_html_and_no_script_links() {
        let t = parse("Hi <script>x</script> [a](javascript:alert(1))");
        let Block::P { inl } = &t[0] else { panic!() };
        assert!(inl.iter().all(|i| !matches!(i, Inline::Link { .. })), "{inl:?}");
        let text: String = inl.iter().map(|i| if let Inline::Text { t } = i { t.clone() } else { String::new() }).collect();
        assert!(text.contains("<script>"));
    }

    #[test]
    fn tables() {
        let t = parse("| a | b |\n|---|---|\n| 1 | 2 |\n");
        let Block::Table { head, rows } = &t[0] else { panic!("{t:?}") };
        assert_eq!(head.len(), 2);
        assert_eq!(rows.len(), 1);
    }
}
