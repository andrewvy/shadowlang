//! The guide as pages, for a site that shows it: a chapter is a page, and a long chapter one for
//! each of its sections. A page is known by its title's id (`set-up`), as GitHub's links to a
//! heading are, so a link to a section finds it whichever page it is on.

use super::{Topic, asked, search, stem, topics, words};
use serde_json::{Map, Value, json};
use shadow_docs::render::{flat, heading_id};
use shadow_docs::{Resolved, parse};
use shadow_lang::mark::{Mark, marked};
use std::collections::HashMap;
use std::sync::OnceLock;

/// A chapter longer than this, in bytes, has a page for each of its sections.
const LONG: usize = 12_000;
/// Where the guide's links to files beside it lead.
const FILES: &str = "](https://github.com/andrewvy/shadowlang/blob/main/";
/// Hits a search gives at most.
const HITS: usize = 8;

#[derive(Debug, Clone)]
struct Page {
    id: String,
    title: String,
    /// The chapter it is in, counted from 0.
    chapter: usize,
    /// The headings on it, below its own.
    sections: Vec<(String, String)>,
    /// Its Markdown, without its title.
    text: String,
}

#[derive(Debug)]
pub struct Pages {
    chapters: Vec<String>,
    pages: Vec<Page>,
}

/// What a name in code is, when it has a page of its own.
pub type Known<'a> = &'a dyn Fn(&str) -> Option<Mark>;

pub fn pages() -> &'static Pages {
    static PAGES: OnceLock<Pages> = OnceLock::new();
    PAGES.get_or_init(|| Pages::of(topics()))
}

/// A chapter's title without its number.
fn title_of(t: &Topic) -> &str {
    match t.title.split_once(". ") {
        Some((n, rest)) if n.bytes().all(|b| b.is_ascii_digit()) => rest,
        _ => &t.title,
    }
}

fn opens_chapter(t: &Topic) -> bool {
    t.heading && t.under.is_empty()
}

impl Pages {
    fn of(topics: &[Topic]) -> Pages {
        let mut all = Pages { chapters: vec![], pages: vec![] };
        for chapter in topics.chunk_by(|_, next| !opens_chapter(next)) {
            let long = chapter.iter().map(|t| t.text.len()).sum::<usize>() > LONG;
            for t in chapter {
                let title = title_of(t).to_string();
                if opens_chapter(t) {
                    all.chapters.push(title.clone());
                }
                if t.heading && (long || t.under.is_empty()) {
                    let text = t.text.split_once('\n').map_or("", |x| x.1).to_string();
                    all.pages.push(Page { id: heading_id(&title), title, chapter: all.chapters.len() - 1, sections: vec![], text });
                } else if let Some(p) = all.pages.last_mut() {
                    if t.heading {
                        p.sections.push((heading_id(&title), title));
                    }
                    p.text.push_str("\n\n");
                    p.text.push_str(&t.text);
                }
            }
        }
        for p in &mut all.pages {
            // The line between two chapters.
            p.text = p.text.trim().trim_end_matches("\n---").trim().to_string();
        }
        // A chapter that only holds its sections.
        all.pages.retain(|p| !p.text.is_empty());
        all
    }

    /// The page a heading is on, by the heading's id, and the heading itself when it isn't the
    /// page's own. The guide's own links count a chapter (`#6-effects-…`).
    fn place<'a>(&'a self, id: &'a str) -> Option<(usize, Option<&'a str>)> {
        let id = match id.split_once('-') {
            Some((n, rest)) if n.bytes().all(|b| b.is_ascii_digit()) => rest,
            _ => id,
        };
        let page = self.pages.iter().position(|p| p.id == id).or_else(|| {
            let chapter = self.chapters.iter().position(|c| heading_id(c) == id)?;
            self.pages.iter().position(|p| p.chapter == chapter)
        });
        if let Some(i) = page {
            return Some((i, None));
        }
        let i = self.pages.iter().position(|p| p.sections.iter().any(|(s, _)| s == id))?;
        Some((i, Some(id)))
    }

    /// Every page's id and title, by chapter.
    pub fn contents(&self) -> Value {
        let of = |n: usize| self.pages.iter().filter(|p| p.chapter == n).map(Page::link).collect::<Vec<_>>();
        self.chapters.iter().enumerate().map(|(n, title)| json!({ "title": title, "pages": of(n) })).collect()
    }

    /// The page with this heading: what it says as `flat` blocks, the pages beside it and the
    /// guide's contents. `section` is the heading asked for, when it isn't the page's own.
    pub fn page(&self, id: &str, known: Known) -> Option<Value> {
        let (i, section) = self.place(id)?;
        let p = &self.pages[i];
        let beside = |n: Option<usize>| n.and_then(|n| self.pages.get(n)).map(Page::link);
        let sections: Vec<Value> = p.sections.iter().map(|(id, title)| json!({ "id": id, "title": title })).collect();
        Some(json!({
            "id": p.id, "title": p.title, "chapter": self.chapters[p.chapter], "section": section,
            "blocks": self.blocks(p, known), "sections": sections,
            "back": beside(i.checked_sub(1)), "on": beside(Some(i + 1)), "chapters": self.contents(),
        }))
    }

    fn blocks(&self, p: &Page, known: Known) -> Value {
        let mut v = flat(&parse(&to_parse(&p.text)), &|_| Resolved::default());
        let blocks = v.as_array_mut().into_iter().flatten();
        let blocks: Vec<&mut Map<String, Value>> = blocks.filter_map(Value::as_object_mut).collect();
        // Its own title is the only heading above those on it.
        let top = blocks.iter().filter_map(|b| b.get("level")?.as_u64()).min().unwrap_or(2);
        for b in blocks {
            if let Some(level) = b.get("level").and_then(Value::as_u64) {
                b.insert("level".into(), json!(level - top + 2));
            }
            if b["k"] == "code" && !b.contains_key("lang") {
                let code = b.remove("code").unwrap_or_default();
                b.insert("marked".into(), json!(marked(code.as_str().unwrap_or_default(), known)));
            }
            for at in ["spans", "head", "rows"] {
                if let Some(x) = b.get_mut(at) {
                    self.link(x, known);
                }
            }
        }
        v
    }

    /// Links in lines of spans, however deep a table holds them: a link to a heading leads to the
    /// page it is on, "section 9" to that chapter, and a name in backticks to its own page.
    fn link(&self, v: &mut Value, known: Known) {
        let Some(items) = v.as_array_mut() else { return };
        if items.iter().any(Value::is_array) {
            return items.iter_mut().for_each(|x| self.link(x, known));
        }
        let mut out = vec![];
        for s in items.drain(..) {
            let Value::Object(mut s) = s else { continue };
            let text = s["t"].as_str().unwrap_or_default().to_string();
            let to = |s: &mut Map<String, Value>, name: &str, kind: &str| {
                s.insert("to".into(), json!(name));
                s.insert("toKind".into(), json!(kind));
            };
            match s.get("url").and_then(Value::as_str).map(|u| u.strip_prefix('#').map(str::to_string)) {
                Some(None) => {}
                Some(Some(id)) => {
                    s.remove("url");
                    if let Some(x) = self.address(&id) {
                        to(&mut s, &x, "guide");
                    }
                }
                None if s.contains_key("code") => {
                    // A name with a dot: a page full of links to `Text` helps nobody.
                    let name = text.strip_suffix("()").unwrap_or(&text);
                    if let Some(m) = known(name).filter(|_| name.contains('.')) {
                        to(&mut s, name, if m == Mark::Name { "def" } else { "builtin" });
                    }
                }
                None => {
                    let mut rest = text.as_str();
                    while let Some((before, said, id)) = self.counted(rest) {
                        out.push(with_text(&s, before));
                        let mut link = s.clone();
                        link.insert("t".into(), json!(said));
                        to(&mut link, id, "guide");
                        out.push(Value::Object(link));
                        rest = &rest[before.len() + said.len()..];
                    }
                    out.push(with_text(&s, rest));
                    continue;
                }
            }
            out.push(Value::Object(s));
        }
        out.retain(|s| s["t"] != "");
        *items = out;
    }

    /// Where a heading is: its page, and the heading on it.
    fn address(&self, id: &str) -> Option<String> {
        let (i, section) = self.place(id)?;
        Some(section.map_or_else(|| self.pages[i].id.clone(), |s| format!("{}#{s}", self.pages[i].id)))
    }

    /// The first chapter a text counts, "section 9": what stands before it, its words, and its page.
    fn counted<'a>(&'a self, text: &'a str) -> Option<(&'a str, &'a str, &'a str)> {
        text.match_indices("ection ").find_map(|(i, word)| {
            let from = i.checked_sub(1).filter(|&j| matches!(text.as_bytes()[j], b's' | b'S'))?;
            let digits = text[i + word.len()..].bytes().take_while(u8::is_ascii_digit).count();
            let to = i + word.len() + digits;
            let n: usize = text[i + word.len()..to].parse().ok()?;
            let page = self.pages.iter().find(|p| p.chapter + 1 == n)?;
            Some((&text[..from], &text[from..to], page.id.as_str()))
        })
    }

    /// The topics about `query`, best first, each with the page it is on. The last word may be
    /// one that is still being typed.
    pub fn hits(&self, query: &str) -> Value {
        let query = finished(query);
        let (found, asked) = (search(&query), asked(&query));
        let hits = found.iter().take(HITS).filter_map(|t| {
            // A paragraph that opens in bold has no id: its heading has.
            let heading = if t.heading { title_of(t).to_string() } else { t.under.last()?.clone() };
            let (i, section) = self.place(&heading_id(&heading)).map(|(i, s)| (i, s.map(str::to_string)))?;
            let page = &self.pages[i];
            let under = if page.title == title_of(t) { &self.chapters[page.chapter] } else { &page.title };
            Some(json!({ "title": title_of(t), "page": page.id, "section": section, "in": under, "summary": says(t, &asked) }))
        });
        hits.collect()
    }
}

impl Page {
    fn link(&self) -> Value {
        json!({ "id": self.id, "title": self.title })
    }
}

fn with_text(s: &Map<String, Value>, t: &str) -> Value {
    let mut s = s.clone();
    s.insert("t".into(), json!(t));
    Value::Object(s)
}

/// The guide's Markdown as a doc writes the same: code without a language is what a command
/// printed, and a link to a file beside the guide leads to the repository.
fn to_parse(text: &str) -> String {
    let mut code = false;
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let fence = line.trim_start().starts_with("```");
        if fence && !code && line.trim() == "```" {
            out.push_str(line);
            out.push_str("text");
        } else if code || fence {
            out.push_str(line);
        } else {
            out.push_str(&line.replace("](../", FILES));
        }
        out.push('\n');
        code ^= fence;
    }
    out
}

/// Where a topic first says most of the words asked for: that sentence, and the rest of its paragraph.
fn says(t: &Topic, asked: &[String]) -> String {
    let own = if t.heading { t.text.split_once('\n') } else { t.text.split_once(".**").or_else(|| t.text.split_once("**\n")) };
    let mut code = false;
    let lines = own.map_or("", |x| x.1).lines().filter(|l| {
        let fence = l.trim_start().starts_with("```");
        code ^= fence;
        !code && !fence && !l.starts_with(['|', '#'])
    });
    let (mut best, mut most) = ("", 0);
    for line in lines.map(|l| l.trim_start().trim_start_matches("- ")) {
        for from in std::iter::once(0).chain(line.match_indices(". ").map(|(i, _)| i + 2)) {
            let sentence = line[from..].split_inclusive(". ").next().unwrap_or_default();
            let said: Vec<String> = words(sentence).collect();
            let n = asked.iter().filter(|a| said.iter().any(|w| stem(w) == **a)).count();
            if n > most || best.is_empty() {
                (best, most) = (&line[from..], n);
            }
        }
    }
    shadow_docs::summary(&parse(&to_parse(best)), &|_| Resolved::default())
}

/// A question with its last word made whole: the commonest word of the guide that starts so,
/// unless the guide says the word as it is.
fn finished(query: &str) -> String {
    static SAID: OnceLock<HashMap<String, usize>> = OnceLock::new();
    let last = words(query).last().filter(|w| w.chars().count() > 1 && !topics().iter().any(|t| t.said.contains_key(stem(w))));
    let Some(last) = last else { return query.to_string() };
    let said = SAID.get_or_init(|| {
        let mut said = HashMap::new();
        topics().iter().flat_map(|t| words(&t.text)).for_each(|w| *said.entry(w).or_default() += 1);
        said
    });
    let whole = said.iter().filter(|(w, _)| w.starts_with(&last)).max_by_key(|(w, n)| (*n, std::cmp::Reverse(*w)));
    whole.map_or_else(|| query.to_string(), |(w, _)| format!("{query} {w}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn known(name: &str) -> Option<Mark> {
        if name.starts_with("std.") { Some(Mark::Name) } else { shadow_lang::mark::is_builtin(name).then_some(Mark::Builtin) }
    }

    /// Every span of a page, wherever it stands.
    fn spans(v: &Value, out: &mut Vec<Value>) {
        match v {
            Value::Array(items) => items.iter().for_each(|x| spans(x, out)),
            Value::Object(m) if m.contains_key("t") => out.push(v.clone()),
            Value::Object(m) => m.iter().filter(|(k, _)| *k != "marked").for_each(|(_, x)| spans(x, out)),
            _ => {}
        }
    }

    #[test]
    fn every_heading_is_on_one_page() {
        let all = pages();
        assert!(all.pages.len() > 20, "{}", all.pages.len());
        let ids: Vec<&str> = all.pages.iter().flat_map(|p| std::iter::once(&p.id).chain(p.sections.iter().map(|s| &s.0))).map(String::as_str).collect();
        assert_eq!(ids.iter().collect::<HashSet<_>>().len(), ids.len(), "{ids:?}");
        for t in topics().iter().filter(|t| t.heading) {
            assert!(all.place(&heading_id(title_of(t))).is_some(), "{}", t.title);
        }
        assert!(all.pages.iter().all(|p| !p.id.is_empty() && !p.text.contains("\n## ")));
    }

    #[test]
    fn links_lead_to_pages() {
        let all = pages();
        for p in &all.pages {
            let mut found = vec![];
            spans(&all.blocks(p, &known), &mut found);
            for s in found {
                assert!(s["url"].as_str().is_none_or(|u| u.starts_with("https://")), "{}: {s}", p.id);
                if s["toKind"] == "guide" {
                    let (page, section) = s["to"].as_str().unwrap().split_once('#').unwrap_or((s["to"].as_str().unwrap(), ""));
                    let page = all.pages.iter().find(|x| x.id == page).unwrap_or_else(|| panic!("{}: {s}", p.id));
                    assert!(section.is_empty() || page.sections.iter().any(|x| x.0 == section), "{}: {s}", p.id);
                }
            }
        }
        // The guide's own contents and links count its chapters.
        let missing: Vec<&str> = super::super::GUIDE.split("](#").skip(1).filter_map(|x| x.split(')').next()).filter(|id| all.place(id).is_none()).collect();
        assert!(missing.is_empty(), "{missing:?}");
    }

    #[test]
    fn a_page_says_what_a_reader_needs() {
        let all = pages();
        let hello = all.page("hello-web", &known).unwrap();
        assert_eq!((&hello["id"], &hello["section"], &hello["back"]["id"]), (&json!("hello-world"), &json!("hello-web"), &json!("set-up")));
        let code = hello["blocks"].as_array().unwrap().iter().find(|b| b.get("marked").is_some()).unwrap();
        assert_eq!(code["marked"][0][0], json!({ "t": "fn", "c": "k" }));
        // What a command prints is not code.
        assert!(hello["blocks"].as_array().unwrap().iter().any(|b| b["lang"] == "text" && b["code"].as_str().unwrap().contains("Hello, world!")));
        assert!(hello["blocks"].as_array().unwrap().iter().filter(|b| b["k"] == "h").all(|b| b["level"] == 2 && b["id"].is_string()));

        // A chapter that only holds sections leads to the first, and counts lead to a chapter.
        assert_eq!(all.page("14-cheat-sheet", &known).unwrap()["id"], "syntax");
        assert_eq!(all.counted("(Section 9 and more)").map(|x| (x.0, x.1)), Some(("(", "Section 9")));
        assert!(all.counted("a section of 9").is_none() && all.counted("section 99").is_none());
        assert!(all.page("nope", &known).is_none());
    }

    #[test]
    fn a_question_leads_to_a_page() {
        let on = |q: &str| pages().hits(q).as_array().unwrap().iter().take(3).map(|h| h["page"].as_str().unwrap().to_string()).collect::<Vec<_>>();
        let tables = "data-that-outlives-a-deploy-typed-tables".to_string();
        assert!(on("migrations").contains(&tables), "{:?}", on("migrations"));
        // One still being typed.
        assert!(on("change a table's ty").contains(&tables), "{:?}", on("change a table's ty"));
        assert_eq!(on("migrat"), on("migrations"));
        let hit = &pages().hits("retry a job")[0];
        assert!(hit["title"].is_string() && hit["in"].is_string() && !hit["summary"].as_str().unwrap().is_empty(), "{hit}");
        // What a hit says is where the words are, not how its topic begins or is called.
        for hit in pages().hits("approve").as_array().unwrap() {
            let (title, says) = (hit["title"].as_str().unwrap(), hit["summary"].as_str().unwrap());
            assert!(!says.starts_with(title) && !says.contains("**"), "{hit}");
        }
        let hits = pages().hits("setup link");
        assert!(
            hits.as_array()
                .unwrap()
                .iter()
                .any(|h| h["summary"].as_str().unwrap().starts_with("Open the setup link") || h["summary"].as_str().unwrap().contains(" setup link")),
            "{hits}"
        );
        assert!(pages().hits("zebra crossing").as_array().unwrap().is_empty());
    }
}
