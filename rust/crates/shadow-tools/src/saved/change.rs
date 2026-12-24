//! What others changed on a branch, for programs and for people.

use serde_json::{Map, Value, json};
use shadow_deploy::look::Look;
use shadow_deploy::requests::title_of;

/// What became of a definition on the branch.
#[derive(Clone, Debug, PartialEq)]
pub enum Became {
    Changed,
    Deleted,
    Renamed(String),
    /// It is new in the file, and the branch has another one.
    Taken,
    /// It changed, and still uses older versions of these, which a file can't say.
    Behind(Vec<String>),
    /// No file had it.
    New,
}

/// What somebody did on the branch to a definition that a file has too.
#[derive(Clone, Debug)]
pub struct Change {
    /// What the file calls it.
    pub name: String,
    /// The file, as its reader calls it.
    pub file: String,
    pub became: Became,
    /// The author, what they said that they did, and when. None if that isn't known.
    pub by: Option<(String, String, String)>,
    /// The hash of the version that the file has it from, and of the branch's now.
    pub from: Option<String>,
    pub now: Option<String>,
    /// Only its docs changed, or who may use it.
    pub docs_only: bool,
}

impl Change {
    /// `"Greet in the evening" by ada, 5 min ago`.
    pub fn said(&self, look: &Look) -> Option<String> {
        let (author, intent, time) = self.by.as_ref()?;
        Some(format!("\"{}\" by {}, {}", title_of(intent), look.who(author), look.ago(time)))
    }

    pub fn to_json(&self) -> Value {
        let mut m = Map::new();
        m.insert("name".into(), json!(self.name));
        m.insert("file".into(), json!(self.file));
        m.insert("expected".into(), json!(self.from));
        m.insert("actual".into(), json!(self.now));
        if let Became::Renamed(to) = &self.became {
            m.insert("renamedTo".into(), json!(to));
        }
        if self.docs_only {
            m.insert("docsOnly".into(), json!(true));
        }
        if let Some((author, intent, time)) = &self.by {
            m.insert("author".into(), json!(author));
            m.insert("intent".into(), json!(intent));
            m.insert("time".into(), json!(time));
        }
        Value::Object(m)
    }
}

/// `hello`, `hello and home`, `hello, home and 3 more`.
pub(super) fn list(names: &[&str]) -> String {
    match names {
        [] => String::new(),
        [one] => (*one).into(),
        [some @ .., last] if names.len() < 6 => format!("{} and {last}", some.join(", ")),
        some => format!("{} and {} more", some[..4].join(", "), some.len() - 4),
    }
}

/// `an older sum`, `older versions of sum and Row`.
pub fn older(names: &[String]) -> String {
    match names {
        [one] => format!("an older {one}"),
        some => format!("older versions of {}", list(&some.iter().map(String::as_str).collect::<Vec<_>>())),
    }
}

impl Change {
    /// What to call it: a guide is its file.
    pub fn called(&self) -> &str {
        if self.name.starts_with("guide ") { &self.file } else { &self.name }
    }

    /// The command that shows what the branch has.
    pub fn shown_by(&self) -> String {
        match (self.name.split_once(' '), &self.became) {
            // A guide or a page.
            (Some((_, name)), _) => format!("shadow doc {name}"),
            (None, Became::Renamed(to)) => format!("shadow view {to}"),
            (None, _) => format!("shadow view {}", self.name),
        }
    }

    /// Of one that both changed: a pull that names the file writes both versions into it. A page or
    /// a guide has none that somebody could take line by line.
    pub fn can_mark(&self) -> bool {
        !self.name.contains(' ') && !matches!(self.became, Became::Behind(_) | Became::New)
    }

    /// Of one that both changed.
    pub fn both(&self, branch: &str) -> String {
        let name = self.called();
        match &self.became {
            Became::Changed => format!("`{name}` was changed here and on {branch}"),
            Became::New => format!("`{name}` is new on {branch}"),
            Became::Deleted => format!("`{name}` was changed here and deleted on {branch}"),
            Became::Renamed(to) => format!("`{name}` was changed here, and is called `{to}` on {branch} now"),
            Became::Taken => format!("{branch} has another `{name}`"),
            Became::Behind(old) => format!("`{name}` is newer on {branch}, where it still uses {}", older(old)),
        }
    }
}

/// The ones that one change did the same to, together. One that was renamed stands alone.
pub fn grouped(changes: &[Change]) -> Vec<Vec<&Change>> {
    // What uses a renamed definition reads differently too, and nobody changed it.
    let renamed = changes.iter().any(|c| matches!(c.became, Became::Renamed(_)));
    let mut groups: Vec<Vec<&Change>> = vec![];
    for c in changes.iter().filter(|c| !renamed || c.by.is_some()) {
        let alike = |g: &&mut Vec<&Change>| (&g[0].by, &g[0].became, g[0].docs_only) == (&c.by, &c.became, c.docs_only);
        match groups.iter_mut().find(alike).filter(|_| !matches!(c.became, Became::Renamed(_))) {
            Some(group) => group.push(c),
            None => groups.push(vec![c]),
        }
    }
    groups
}

/// For people: a line for each change, with the names that it did the same to, what `words` says
/// of them, and who it was by. Of many changes, only how many more names there are.
fn told(look: &Look, changes: &[Change], words: impl Fn(&str, bool, &Change) -> String, so: &str) -> Vec<String> {
    const LINES: usize = 6;
    let groups = grouped(changes);
    let shown = if groups.len() > LINES + 1 { LINES } else { groups.len() };
    let line = |group: &Vec<&Change>| {
        let names: Vec<&str> = group.iter().map(|c| c.called()).collect();
        words(&list(&names), names.len() == 1, group[0]) + &group[0].said(look).map(|said| format!(": {said}")).unwrap_or_default()
    };
    let more: usize = groups[shown..].iter().map(Vec::len).sum();
    groups[..shown].iter().map(line).chain((more > 0).then(|| format!("{so} {more} more"))).collect()
}

/// What a branch has newer than the files. `stays`: that a save leaves it so.
pub fn newer(look: &Look, branch: &str, changes: &[Change], stays: bool) -> Vec<String> {
    let words = |names: &str, one: bool, c: &Change| {
        let (what, so) = match &c.became {
            Became::Renamed(to) => (format!("{names} is called {to} on {branch} now"), ""),
            Became::Deleted if one => (format!("{names} was deleted on {branch}"), " and stays so"),
            Became::Deleted => (format!("{names} were deleted on {branch}"), " and stay so"),
            _ if c.docs_only => (format!("the docs of {names} are newer on {branch}"), " and stay as they are there"),
            _ if one => (format!("{names} is newer on {branch}"), " and stays as it is there"),
            _ => (format!("{names} are newer on {branch}"), " and stay as they are there"),
        };
        what + if stays { so } else { "" }
    };
    told(look, changes, words, "so are")
}

/// What both changed, and the branch has with both changes.
pub fn joined(look: &Look, branch: &str, changes: &[Change]) -> Vec<String> {
    let words =
        |names: &str, one: bool, _: &Change| format!("{names} {} changed on {branch} too, which has both changes now", if one { "was" } else { "were" });
    told(look, changes, words, "so were")
}

/// The command that saves these files, or all of a project without any.
pub(super) fn saves(look: &Look, files: &[&str], branch: &str) -> String {
    let files: String = files.iter().map(|f| format!(" {f}")).collect();
    format!("shadow save{files}{}", look.on(branch))
}

/// The files that have these.
pub(super) fn files_of<'a>(changes: impl IntoIterator<Item = &'a Change>) -> Vec<&'a str> {
    let mut files: Vec<&str> = vec![];
    for c in changes {
        if !files.contains(&&*c.file) {
            files.push(&c.file);
        }
    }
    files
}

/// How to speak of the files that have these: `the file has`, `the files have`.
pub fn who_has(changes: &[Change]) -> (&'static str, &'static str) {
    if files_of(changes).len() == 1 { ("file", "has") } else { ("files", "have") }
}

/// The command that brings what a branch has newer into its files.
pub fn pulls(look: &Look, branch: &str, changes: &[Change]) -> String {
    const NAMED: usize = 3;
    let files: String = match files_of(changes) {
        // All that were saved before.
        many if many.len() > NAMED => String::new(),
        few => few.iter().map(|f| format!(" {f}")).collect(),
    };
    format!("shadow pull{files}{}", look.on(branch))
}

/// The command that saves what the files have of these as it is, for somebody who goes back to that
/// on purpose: `save` says so for these names too. Of others' changes that is told only to who
/// asked for it: undoing them is rather a mistake.
pub(super) fn going_back(save: &str, me: &str, asked: bool, left: &[Change]) -> Option<String> {
    let code = left.iter().all(|c| c.became == Became::Changed && !c.name.contains(' '));
    let mine = || left.iter().all(|c| c.by.as_ref().is_some_and(|(who, ..)| who == me));
    let names: Vec<&str> = left.iter().map(|c| c.name.as_str()).collect();
    (code && !left.is_empty() && (asked || mine())).then(|| format!("{save} --replace={}", names.join(",")))
}

/// What files replaced on a branch, though nobody knows whether their author had seen it.
pub fn replacing(look: &Look, branch: &str, changes: &[Change]) -> Vec<String> {
    let words = |names: &str, one: bool, _: &Change| match one {
        true => format!("{names} replaces the one on {branch}"),
        false => format!("{names} replace the ones on {branch}"),
    };
    told(look, changes, words, "so do")
}
