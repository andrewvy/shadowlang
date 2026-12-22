//! The language's guide (docs/getting-started.md), a topic at a time: the whole of it is far
//! more than one question needs.

use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::OnceLock;

pub mod pages;

const GUIDE: &str = include_str!("../../../../docs/getting-started.md");

/// What an answer stops at once it has a topic, in bytes.
const ENOUGH: usize = 6_000;

/// A part of the guide with a title of its own: a heading, or a paragraph that opens in bold.
#[derive(Debug, Clone)]
pub struct Topic {
    pub title: String,
    /// The headings it is under, outermost first.
    pub under: Vec<String>,
    pub text: String,
    /// `##` and `###` headings, not bold paragraphs.
    pub heading: bool,
    /// How often its title and its text say each word.
    said: HashMap<String, (f64, f64)>,
}

impl Topic {
    fn json(&self) -> Value {
        json!({ "title": self.title, "under": self.under, "text": self.text })
    }
}

pub fn topics() -> &'static [Topic] {
    static TOPICS: OnceLock<Vec<Topic>> = OnceLock::new();
    TOPICS.get_or_init(|| split(GUIDE))
}

/// The text a heading or a bold opening names a topic by.
fn title_of(line: &str) -> Option<(usize, String)> {
    let plain = |t: &str| t.trim().trim_end_matches(['.', ':']).replace('`', "");
    if let Some(t) = line.strip_prefix("### ") {
        return Some((3, plain(t)));
    }
    if let Some(t) = line.strip_prefix("## ") {
        return Some((2, plain(t)));
    }
    let (t, _) = line.strip_prefix("**")?.split_once("**")?;
    Some((4, plain(t)))
}

fn split(guide: &str) -> Vec<Topic> {
    let mut out: Vec<Topic> = vec![];
    let (mut chapter, mut section) = (None, None);
    let (mut code, mut blank) = (false, true);
    for line in guide.lines() {
        let title = if code { None } else { title_of(line).filter(|(level, _)| *level < 4 || blank) };
        if line.starts_with("```") {
            code = !code;
        }
        blank = line.trim().is_empty();
        if let Some((level, title)) = title {
            if level == 2 {
                (chapter, section) = (Some(title.clone()), None);
            } else if level == 3 {
                section = Some(title.clone());
            }
            let under = [chapter.clone().filter(|_| level > 2), section.clone().filter(|_| level > 3)].into_iter().flatten().collect();
            out.push(Topic { title, under, text: String::new(), heading: level < 4, said: HashMap::new() });
        }
        // What comes before the first chapter says how to read the file.
        if let Some(t) = out.last_mut().filter(|_| chapter.is_some()) {
            t.text.push_str(line);
            t.text.push('\n');
        }
    }
    out.retain(|t| !t.text.is_empty());
    for t in &mut out {
        t.text = t.text.trim_end().to_string();
        words(&t.title).for_each(|w| t.said.entry(stem(&w).to_string()).or_default().0 += 1.0);
        words(&t.text).for_each(|w| t.said.entry(stem(&w).to_string()).or_default().1 += 1.0);
    }
    out
}

fn words(t: &str) -> impl Iterator<Item = String> + '_ {
    t.split(|c: char| !c.is_alphanumeric() && c != '_').filter(|w| !w.is_empty()).map(str::to_lowercase)
}

/// A word without its ending, so that "migrations" finds "migrating".
fn stem(w: &str) -> &str {
    ["ations", "ation", "ating", "ated", "ates", "ate", "ings", "ing", "ies", "ed", "es", "s", "e", "y"]
        .iter()
        .find_map(|end| w.strip_suffix(end).filter(|s| s.len() >= 3))
        .unwrap_or(w)
}

/// The words a question asks about, without their endings. `Path<T>` asks about `Path`.
fn asked(query: &str) -> Vec<String> {
    const SKIP: &[&str] = &["a", "an", "and", "are", "can", "do", "does", "for", "how", "i", "in", "is", "of", "on", "or", "the", "to", "what", "with"];
    let query = query.split('<').next().unwrap_or(query);
    words(query).filter(|w| !SKIP.contains(&w.as_str())).map(|w| stem(&w).to_string()).collect()
}

/// The topics about `query`, best first.
pub fn search(query: &str) -> Vec<&'static Topic> {
    let asked = asked(query);
    let query = query.split('<').next().unwrap_or(query);
    if asked.is_empty() {
        return vec![];
    }
    let all = topics();
    let said: Vec<Vec<(f64, f64)>> = all.iter().map(|t| asked.iter().map(|w| t.said.get(w).copied().unwrap_or_default()).collect()).collect();
    // A word few topics say tells more about what is asked.
    let weight: Vec<f64> = (0..asked.len()).map(|i| (all.len() as f64 / (1.0 + said.iter().filter(|s| s[i].1 > 0.0).count() as f64)).ln().max(0.1)).collect();
    // A name as code writes it, `Table.atomic` or `Path`: a title that says "path" isn't about it.
    let name = Some(query.trim()).filter(|n| n.contains('.') || (n.starts_with(char::is_uppercase) && !n.contains(' ')));
    let mut hits: Vec<(f64, &Topic)> = all
        .iter()
        .zip(&said)
        .map(|(t, s)| {
            let size = (t.text.len() as f64 / 1_000.0).max(1.0).sqrt();
            let in_title = if name.is_none_or(|n| mentions(&t.title, n) > 0) { 4.0 } else { 0.0 };
            let mut score: f64 = s.iter().zip(&weight).map(|((title, text), w)| w * (title.min(1.0) * in_title + text.sqrt() / size)).sum();
            // Every word asked for counts for more than one of them many times.
            score *= s.iter().filter(|(title, text)| title + text > 0.0).count() as f64 / asked.len() as f64;
            if let Some(name) = name {
                score += mentions(&t.text, name) as f64 / size + t.text.matches(&format!("{name}<")).count() as f64;
            }
            (score, t)
        })
        .filter(|(score, _)| *score > 0.0)
        .collect();
    hits.sort_by(|a, b| b.0.total_cmp(&a.0));
    let best = hits.first().map_or(0.0, |h| h.0);
    hits.into_iter().filter(|(score, _)| *score >= best * 0.35).map(|(_, t)| t).collect()
}

/// How often `text` says `name` as a word of its own.
fn mentions(text: &str, name: &str) -> usize {
    let inside = |c: Option<char>| c.is_some_and(|c| c.is_alphanumeric() || c == '_');
    text.match_indices(name).filter(|(i, _)| !inside(text[..*i].chars().next_back()) && !inside(text[i + name.len()..].chars().next())).count()
}

/// The guide's answer for a name that has no docs or definition: a word it says (`origin`,
/// `migrations`), a question, or `guide Upload` for more than the docs say. None for a misspelt name.
pub fn instead(name: &str) -> Option<(String, Value)> {
    let name = name.trim();
    let name = name.strip_prefix("guide ").unwrap_or(name);
    (name.contains(' ') || says(name)).then(|| answer(name)).flatten()
}

/// Whether the guide says something about a name.
pub fn says(name: &str) -> bool {
    mentions(GUIDE, name) > 0
}

/// The guide's answer to `query` as Markdown, and as JSON; None when it says nothing about it.
pub fn answer(query: &str) -> Option<(String, Value)> {
    let hits = search(query);
    let mut size = 0;
    let shown = hits.iter().take(3).take_while(|t| (size == 0 || size + t.text.len() <= ENOUGH).then(|| size += t.text.len()).is_some()).count();
    let (shown, more) = hits.split_at(shown);
    if shown.is_empty() {
        return None;
    }
    let mut text = shown
        .iter()
        .map(|t| if t.under.is_empty() { t.text.clone() } else { format!("[{}]\n{}", t.under.join(" > "), t.text) })
        .collect::<Vec<_>>()
        .join("\n\n");
    let more: Vec<&str> = more.iter().take(6).map(|t| t.title.as_str()).collect();
    if !more.is_empty() {
        text.push_str(&format!("\n\nSee also (shadow guide \"<title>\"): {}", more.join("; ")));
    }
    Some((text, json!({ "topics": shown.iter().map(|t| t.json()).collect::<Vec<_>>(), "more": more })))
}

/// The titles in the guide's order, the bold ones beside their heading.
pub fn contents() -> String {
    let mut out = String::new();
    for t in topics() {
        if t.heading {
            out.push_str(&format!("{}{}{}", if out.is_empty() { "" } else { "\n" }, if t.under.is_empty() { "" } else { "  " }, t.title));
        } else {
            out.push_str(&format!("\n      {}", t.title));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_question_finds_its_topic() {
        for (asked, title) in [
            ("migrations", "Changing the row type"),
            ("change a table's type", "Changing the row type"),
            ("Table.atomic", "Several rows at once"),
            ("rename a table", "Renaming a table"),
            ("retry a job", "Work outside requests: schedules and jobs"),
            ("publish a library", "Publishing a library"),
            ("workflows", "Work that takes days: workflows"),
            ("Path", "Reading JSON bodies: extractors and HttpError"),
            ("read JSON body", "Reading JSON bodies: extractors and HttpError"),
        ] {
            let hits = search(asked);
            let found: Vec<&str> = hits.iter().take(3).map(|t| t.title.as_str()).collect();
            assert!(found.contains(&title), "{asked}: {found:?}");
        }
    }

    #[test]
    fn an_answer_is_a_few_topics_at_most() {
        assert!(answer("zebra crossing").is_none());
        for t in topics() {
            let (text, _) = answer(&t.title).unwrap_or_else(|| panic!("nothing about {}", t.title));
            assert!(text.len() < 20_000, "{}: {}", t.title, text.len());
        }
        assert!(contents().lines().count() > 60);
    }

    #[test]
    fn a_name_without_docs_is_said_whole() {
        assert!(instead("Upload").is_some());
        assert!(instead("Uplo").is_none());
        assert!(instead("Lisst.take").is_none());
        assert!(instead("take an upload").is_some());
    }
}
