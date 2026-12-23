//! What `shadow dev` says, in the terminal and in the open pages.

use crate::hublink::{count, list};
use crate::logs;
use crate::workspace::Error;
use serde_json::Value;
use shadow_core::log::{Level, Line};
use shadow_deploy::look::{Look, width};
use shadow_deploy::records::{Evidence, TestResult};
use shadow_deploy::routes::Router;
use shadow_deploy::{brings, tested};
use shadow_lang::diagnostics::{RenderOpts, render, to_diag};
use shadow_server::server::NOT_NEWEST;

/// The errors of a file that are shown. The rest often follow from them.
const ERRORS: usize = 10;

/// Why the newest version isn't the one that is served.
pub enum Stays {
    /// Nobody said which function gives the routes.
    NoRoutes(Router),
    Blocked(Box<Evidence>),
    Failed(Error),
    /// The server's own words.
    Server(String),
}

/// What a file changes, by the names of its definitions.
#[derive(Default)]
pub struct Changes {
    pub new: Vec<String>,
    pub other: Vec<String>,
    pub gone: Vec<String>,
    /// Those of which only the docs are others.
    pub docs: Vec<String>,
}

impl Changes {
    pub fn is_empty(&self) -> bool {
        [&self.new, &self.other, &self.gone, &self.docs].iter().all(|names| names.is_empty())
    }
}

/// `http://localhost:8080 · follows app.shd · Ctrl-C to stop`.
pub fn started(look: &Look, url: &str, labels: &[&str], branch: &str) -> String {
    let follows = match labels {
        [] => format!("serves {branch}, no .shd files here yet"),
        [_, _, _, _, ..] => format!("follows {} files", labels.len()),
        few => format!("follows {}", list(&few.iter().map(|l| l.to_string()).collect::<Vec<_>>())),
    };
    format!("{} {}\n", look.bold(url), look.dim(&format!("· {follows} · Ctrl-C to stop")))
}

/// `✓ app.shd  4 definitions, all 2 tests pass`: what the files have, and how many tests pass.
pub fn first(look: &Look, files: &[(String, usize)], tests: usize) -> String {
    let what = match files {
        [(label, _)] => label.clone(),
        many => count(many.len(), "file"),
    };
    let has = count(files.iter().map(|f| f.1).sum::<usize>(), "definition");
    let tests = if tests == 0 { String::new() } else { format!(", {}", tested::pass(tests)) };
    format!("{} {what}  {}", look.green("✓"), look.dim(&(has + &tests)))
}

/// `✓ app.shd  ~ home  + about`.
pub fn changed(look: &Look, label: &str, gone: bool, c: &Changes) -> String {
    let mut line = format!("{} {label}{}", look.green("✓"), if gone { " is gone" } else { "" });
    let mut taken = width(label) + 12;
    for (sign, names) in [('~', &c.other), ('+', &c.new), ('-', &c.gone)] {
        if !names.is_empty() {
            let names = look.names(names, taken);
            taken += width(&names) + 4;
            line += &format!("  {}", look.signed(sign, &names));
        }
    }
    if !c.docs.is_empty() {
        line += &format!("  {}", look.signed('~', &format!("docs of {}", look.names(&c.docs, taken + 8))));
    }
    line
}

/// What is wrong with a file, and where.
pub fn wrong(look: &Look, label: &str, e: &Error) -> String {
    format!("{} {label}\n{}", look.red("✗"), errors(look, e))
}

fn errors(look: &Look, e: &Error) -> String {
    let all = to_diag(&e.to_json());
    let several = all.get("errors").and_then(Value::as_array).filter(|l| !l.is_empty()).cloned();
    let list = several.unwrap_or_else(|| vec![all]);
    let opts = RenderOpts::of(e, look.color);
    let more = (list.len() > ERRORS).then(|| format!("and {}", count(list.len() - ERRORS, "more error")));
    list.iter().take(ERRORS).map(|d| render(d, &opts)).chain(more).collect::<Vec<_>>().join("\n\n")
}

/// Why the newest version isn't the one that is served, and what helps.
pub fn stays(look: &Look, why: &Stays) -> String {
    let (what, help) = match why {
        Stays::NoRoutes(router) => (router.why(), router.help(None)),
        Stays::Blocked(e) => {
            let grant = format!("start it with `shadow dev --grant '{}'`, which allows that here from now on", brings::lacks(e));
            return outdented(&brings::blockers(look, e, &grant), 2);
        }
        Stays::Failed(e) => return errors(look, e),
        Stays::Server(why) => return format!("{} {why}", look.red("✗")),
    };
    format!("{} {what}\n{} {help}", look.red("✗"), look.cyan("help:"))
}

/// `✗ 1 of 4 tests fails`, and with `why` which one it is and what is wrong with it.
pub fn failing(look: &Look, tests: &[TestResult], why: bool) -> String {
    let what = format!("{} {}", look.red("✗"), tested::fail(tests));
    if why { format!("{what}\n{}", outdented(&tested::failures(look, tests), 4)) } else { what }
}

/// What stands under something else elsewhere, by itself.
fn outdented(lines: &[String], by: usize) -> String {
    let all = lines.join("\n");
    all.split('\n').map(|l| &l[l.bytes().take(by).take_while(|b| *b == b' ').count()..]).collect::<Vec<_>>().join("\n")
}

/// `app.shd`, `app.shd and page.shd`, `4 files`.
fn these(labels: &[&str]) -> String {
    match labels {
        [_, _, _, _, ..] => count(labels.len(), "file"),
        few => list(&few.iter().map(|l| l.to_string()).collect::<Vec<_>>()),
    }
}

/// `page.shd waits for app.shd`: nothing is wrong with it but that the other doesn't fit.
pub fn waits(labels: &[&str], wrong: &[&str]) -> String {
    format!("{} {} for {}", these(labels), if labels.len() == 1 { "waits" } else { "wait" }, these(wrong))
}

/// The files that nobody has saved, and how to. `all`: they are all that the project has.
pub fn unsaved(look: &Look, labels: &[&str], all: bool, branch: &str) -> String {
    let files: String = if all { String::new() } else { labels.iter().map(|l| format!(" {l}")).collect() };
    let are = if labels.len() == 1 { "isn't" } else { "aren't" };
    format!("{} {are} saved yet: shadow save{files}{}", these(labels), look.on(branch))
}

/// A line of the server's log for whoever writes the app. None: it says how far the server is with
/// a version, which shows in the page.
pub fn logged(look: &Look, line: &Line) -> Option<String> {
    let progress = line.level == Level::Info || line.message.starts_with(NOT_NEWEST);
    match &line.failed {
        Some(what) => Some(format!("{} {what}  {}", look.red("✗"), line.text())),
        None if line.by_app => Some(logs::by_app(look, line)),
        None => (!progress).then(|| line.text()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::err;
    use serde_json::json;

    fn names(all: &[&str]) -> Vec<String> {
        all.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn a_line_says_what_there_is_and_what_changed() {
        let look = Look::default();
        let follows = |labels: &[&str]| started(&look, "http://localhost:8080", labels, "main");
        assert_eq!(follows(&[]), "http://localhost:8080 · serves main, no .shd files here yet · Ctrl-C to stop\n");
        assert_eq!(follows(&["a.shd", "b.shd"]), "http://localhost:8080 · follows a.shd and b.shd · Ctrl-C to stop\n");
        assert_eq!(follows(&["a.shd", "b.shd", "c.shd", "d.shd"]), "http://localhost:8080 · follows 4 files · Ctrl-C to stop\n");
        assert_eq!(first(&look, &[("app.shd".into(), 1)], 0), "✓ app.shd  1 definition");
        assert_eq!(first(&look, &[("a.shd".into(), 1), ("b.shd".into(), 3)], 2), "✓ 2 files  4 definitions, both tests pass");
        let c = Changes { new: names(&["about"]), other: names(&["home", "router"]), gone: names(&["old"]), docs: names(&["title"]) };
        assert_eq!(changed(&look, "app.shd", false, &c), "✓ app.shd  ~ home, router  + about  - old  ~ docs of title");
        assert_eq!(changed(&look, "app.shd", true, &Changes { gone: names(&["home"]), ..Default::default() }), "✓ app.shd is gone  - home");
        assert!(Changes::default().is_empty() && !c.is_empty());
    }

    #[test]
    fn it_ends_with_how_to_save() {
        let look = Look::default();
        assert_eq!(unsaved(&look, &["app.shd"], true, "main"), "app.shd isn't saved yet: shadow save");
        assert_eq!(unsaved(&look, &["app.shd"], false, "main"), "app.shd isn't saved yet: shadow save app.shd");
        assert_eq!(unsaved(&look, &["a.shd", "b.shd"], false, "sketch"), "a.shd and b.shd aren't saved yet: shadow save a.shd b.shd --on sketch");
        assert_eq!(unsaved(&look, &["a", "b", "c", "d"], true, "main"), "4 files aren't saved yet: shadow save");
        let sketch = Look { branch: Some("sketch".into()), ..look };
        assert_eq!(unsaved(&sketch, &["app.shd"], true, "sketch"), "app.shd isn't saved yet: shadow save");
    }

    #[test]
    fn a_file_with_many_errors_shows_the_first_ones() {
        let one = |i: usize| json!({ "code": "resolve", "message": format!("unknown name `x{i}`") });
        let of = |n: usize| {
            let mut e = err("patch", format!("{n} wrong"));
            e.detail.insert("errors".into(), (0..n).map(one).collect());
            wrong(&Look::default(), "app.shd", &e)
        };
        assert!(of(2).starts_with("✗ app.shd\nerror") && of(2).ends_with("unknown name `x1`"), "{}", of(2));
        assert!(of(ERRORS + 1).ends_with("unknown name `x9`\n\nand 1 more error"), "{}", of(ERRORS + 1));
    }

    #[test]
    fn the_log_has_what_the_app_says_and_not_how_the_server_gets_there() {
        let line = |level, message: &str| Line { about: Some(("env", "dev".into())), ..Line::new(level, message) };
        let said = |line: Line| logged(&Look::default(), &line);
        let app = Line { by_app: true, ..line(Level::Info, "table todos: as the app says it") };
        assert_eq!(said(app.clone()).as_deref(), Some("table todos: as the app says it"));
        assert_eq!(said(app.clone().with("request", "r7")).as_deref(), Some("[r7] table todos: as the app says it"));
        assert_eq!(said(Line { level: Level::Warn, ..app }).as_deref(), Some("WARN  table todos: as the app says it"));
        let mut failed = Line::failed("GET /x", "1f2e", "Db: no such key").with("def", "#0a1b");
        failed.below = vec!["in `x`, line 2".into()];
        assert_eq!(said(failed).as_deref(), Some("✗ GET /x  Db: no such key\n  in `x`, line 2"));
        assert_eq!(said(line(Level::Warn, "out of disk space")).as_deref(), Some("out of disk space"));
        assert_eq!(said(line(Level::Info, "table todos: created")), None);
        assert_eq!(said(line(Level::Error, &format!("{NOT_NEWEST}: it is too new"))), None);
    }

    #[test]
    fn what_was_under_a_heading_starts_a_line() {
        assert_eq!(outdented(&["      a\n        b".into(), "  c".into()], 4), "  a\n    b\nc");
    }
}
