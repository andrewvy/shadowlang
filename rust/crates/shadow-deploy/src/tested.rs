//! Runs of tests, and what is said of them: of each that fails what was false and the values that
//! were in it, and how all of them went.

use crate::env::Environments;
use crate::look::{Look, Paint};
use crate::records::TestResult;
use crate::testruns::Test;
use crate::{Result, err};
use shadow_codebase::{DocMap, NsMap};
use shadow_core::error::Help;
use shadow_lang::resolve::suggest;
use std::collections::HashSet;

/// How many tests that fail are told of beside other news. The rest are counted.
const SHOWN: usize = 12;

/// What is counted, if it is one and if it is more.
type Counted = [&'static str; 2];
const TESTS: Counted = ["test", "tests"];
const EXAMPLES: Counted = ["example in docs", "examples in docs"];

/// A run of tests.
#[derive(Debug, Default)]
pub struct Tested {
    pub tests: Vec<TestResult>,
    /// The checks among the examples in docs.
    pub examples: Vec<TestResult>,
    /// Somebody asked for these, so each is listed, and not only those that fail.
    pub each: bool,
}

impl Environments {
    /// Run the tests of a version and the examples in its docs. `about`: only those with one of these
    /// words in their name, and the tests that use a definition with that name. Each has to find some.
    pub async fn test(&mut self, ns: &NsMap, docs: &DocMap, about: &[String]) -> Result<Tested> {
        let mut examples = self.doc_tests(docs).await?;
        let mut tests = ns.clone();
        if !about.is_empty() {
            (tests, examples) = self.about(ns, examples, about).await?;
        }
        let mut tests = self.run_tests(&tests).await?;
        let mut examples = self.results(examples).await?;
        self.say_why(ns, &mut tests).await;
        self.say_why(ns, &mut examples).await;
        Ok(Tested { tests, examples, each: !about.is_empty() })
    }

    async fn about(&mut self, ns: &NsMap, examples: Vec<Test>, words: &[String]) -> Result<(NsMap, Vec<Test>)> {
        self.cb.load_ns(ns).await?;
        let tests = self.tests_of(ns);
        let mut found: HashSet<String> = HashSet::new();
        for word in words {
            let (using, low) = (self.tests_using(ns, word).await?, word.to_lowercase());
            let names = tests.iter().chain(&examples).map(|(name, _)| name);
            let some: Vec<String> = names.filter(|n| using.contains(*n) || n.to_lowercase().contains(&low)).cloned().collect();
            if some.is_empty() {
                return Err(nothing_about(ns, word));
            }
            found.extend(some);
        }
        let keep = |t: &Test| found.contains(&t.0);
        Ok((tests.into_iter().filter(keep).collect(), examples.into_iter().filter(keep).collect()))
    }

    /// The tests that use the definition with this name, directly or through others.
    async fn tests_using(&mut self, ns: &NsMap, name: &str) -> Result<HashSet<String>> {
        let (mut code, mut seen, mut todo) = (HashSet::new(), HashSet::new(), vec![name.to_string()]);
        while let Some(name) = todo.pop() {
            let Some(hash) = ns.get(&name).filter(|_| seen.insert(name.clone())) else { continue };
            if self.cb.is_type_hash(hash) {
                // A type is used by the code that names it, or another type that has it.
                todo.extend(self.cb.callers(ns, &name).await?);
            } else {
                code.insert(hash.clone());
            }
        }
        let reaching = self.cb.tests_reaching(ns, &code).await?;
        Ok(reaching.values().flat_map(|tests| tests.names()).map(String::from).collect())
    }
}

fn nothing_about(ns: &NsMap, word: &str) -> crate::Error {
    if ns.contains_key(word) {
        let mut e = err("missing", format!("no test uses `{word}` yet"));
        e.help.push(Help::msg(format!("add one: `test {word}.works {{ .. }}`, with something that has to be true")));
        return e;
    }
    let mut e = err("missing", format!("no test has `{word}` in its name, and no definition is called that"));
    let close = suggest(word, &ns.keys().cloned().collect::<Vec<_>>());
    e.help.push(Help::msg(match close.first() {
        Some(name) => format!("there is `{name}`"),
        None => "`shadow test` runs all tests".into(),
    }));
    e
}

impl Tested {
    pub fn all(&self) -> Vec<&TestResult> {
        self.tests.iter().chain(&self.examples).collect()
    }

    pub fn passes(&self) -> bool {
        self.all().iter().all(|t| t.pass)
    }

    /// `✗ greet.works` and why, for each that fails. The last line says how all of them went.
    pub fn text(&self, look: &Look) -> String {
        let all = self.all();
        if all.is_empty() {
            return "No tests yet. One looks like this: test adds { 1 + 2 == 3 }".into();
        }
        let cached = |t: &TestResult| if t.cached { look.dim("  (cached)") } else { String::new() };
        let passed: Vec<String> = all.iter().filter(|t| t.pass && self.each).map(|t| look.done(&t.name) + &cached(t)).collect();
        let failed = all.iter().filter(|t| t.fails()).map(|t| {
            let name = format!("{} {}", look.red("✗"), look.bold(&t.name));
            [vec![name], why(look, 2, "", t)].concat().join("\n")
        });
        let mut parts: Vec<String> = (!passed.is_empty()).then(|| passed.join("\n")).into_iter().chain(failed).collect();
        // One test that is shown has said it all.
        if all.len() > 1 || parts.is_empty() {
            parts.push(self.total(look));
        }
        parts.join("\n\n")
    }

    /// The same for the tests of the library `alias`.
    pub fn library(&self, look: &Look, alias: &str) -> String {
        if self.tests.is_empty() { format!("{alias} has no tests") } else { self.text(look) }
    }

    /// `all 14 tests pass (12 cached)`, or how many don't.
    fn total(&self, look: &Look) -> String {
        let count = |which: fn(&TestResult) -> bool| {
            let some = [(&self.tests, TESTS), (&self.examples, EXAMPLES)].map(|(of, what)| (of.iter().filter(|t| which(t)).count(), of.len(), what));
            let shares: Vec<String> = some.iter().filter(|(n, ..)| *n > 0).map(|(n, all, what)| share(*n, *all, *what)).collect();
            (shares.join(" and "), some.iter().map(|(n, ..)| n).sum::<usize>())
        };
        let ((failing, n), (late, _)) = (count(TestResult::fails), count(|t| t.late));
        let mut lines = vec![];
        if n > 0 {
            lines.push(look.red(&format!("{failing} fail{}", if n == 1 { "s" } else { "" })));
        }
        if !late.is_empty() {
            lines.push(format!("{} {late} had no time to run", look.yellow("!")));
        }
        if lines.is_empty() {
            let ((passing, n), (_, cached)) = (count(|t| t.pass), count(|t| t.cached));
            let cached = match cached {
                0 => String::new(),
                _ if cached == n => look.dim(" (cached)"),
                _ => look.dim(&format!(" ({cached} cached)")),
            };
            lines.push(look.done(&format!("{passing} pass{}{cached}", if n == 1 { "es" } else { "" })));
        }
        lines.join("\n")
    }
}

/// `1 test`, `both tests`, `all 4 tests`, `3 of 4 tests`.
fn share(n: usize, all: usize, [one, many]: Counted) -> String {
    match (n, all) {
        (1, 1) => format!("1 {one}"),
        (2, 2) => format!("both {many}"),
        _ if n == all => format!("all {n} {many}"),
        _ => format!("{n} of {all} {many}"),
    }
}

/// `all 4 tests pass`.
pub fn pass(tests: usize) -> String {
    match tests {
        0 => "no tests".into(),
        1 => "1 test passes".into(),
        n => share(n, n, TESTS) + " pass",
    }
}

/// `1 of 4 tests fails`.
pub fn fail(tests: &[TestResult]) -> String {
    failed(tests.iter().filter(|t| t.fails()).count(), tests.len())
}

/// The same for `n` of so many.
pub fn failed(n: usize, all: usize) -> String {
    format!("{} fail{}", share(n, all, TESTS), if n == 1 { "s" } else { "" })
}

/// The tests that fail, each with what is wrong with it, for under a line that says how many.
pub fn failures(look: &Look, tests: &[TestResult]) -> Vec<String> {
    let failing: Vec<&TestResult> = tests.iter().filter(|t| t.fails()).collect();
    let more = failing.len().saturating_sub(SHOWN);
    let shown = failing.iter().take(SHOWN).flat_map(|t| why(look, 6, &t.name, t));
    shown.chain((more > 0).then(|| format!("      and {more} more"))).collect()
}

/// Why a test fails, from this column on: what was false, and under that the values that were in
/// it. `name` stands before it, if there is one.
fn why(look: &Look, at: usize, name: &str, t: &TestResult) -> Vec<String> {
    let mut lines = t.error.as_deref().unwrap_or_default().lines();
    let first = match (name, lines.next()) {
        ("", None) => vec![],
        ("", Some(line)) => wrong(look, at, "", line),
        (name, None) => vec![format!("{}{name}", " ".repeat(at))],
        (name, Some(line)) => wrong(look, at, &format!("{name}: "), line),
    };
    first.into_iter().chain(lines.flat_map(|line| value(look, at + 2, line))).collect()
}

/// "`order().total < 100` is false". At a terminal, color does what the backticks do.
fn wrong(look: &Look, at: usize, before: &str, line: &str) -> Vec<String> {
    let usual: Paint = Look::usual;
    match line.strip_prefix('`').and_then(|l| l.strip_suffix("` is false")).filter(|_| look.color) {
        Some(code) => look.flow(at, &[(usual, before), (usual, code), (Look::red, " is false")]),
        None => look.flow(at, &[(usual, before), (usual, line)]),
    }
}

/// "`order().total` is 340". At a terminal, the value stands out instead.
fn value(look: &Look, at: usize, line: &str) -> Vec<String> {
    match line.strip_prefix('`').and_then(|l| l.split_once("` is ")).filter(|_| look.color) {
        Some((code, value)) => look.flow(at, &[(Look::dim, &format!("{code} is")), (Look::usual, " "), (Look::usual, value)]),
        None => look.flow(at, &[(Look::usual, line)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn passes(name: &str, cached: bool) -> TestResult {
        TestResult { name: name.into(), hash: name.into(), pass: true, cached, error: None, late: false }
    }

    fn fails(name: &str, why: &str) -> TestResult {
        TestResult { pass: false, error: Some(why.into()), ..passes(name, false) }
    }

    fn late(name: &str) -> TestResult {
        TestResult { pass: false, late: true, ..passes(name, false) }
    }

    fn run(tests: Vec<TestResult>, examples: Vec<TestResult>) -> Tested {
        Tested { tests, examples, each: false }
    }

    const CHEAP: &str = "`order().total < 100` is false\n`order().total` is 340";

    #[test]
    fn all_that_pass_are_one_line() {
        let text = |tests: Vec<TestResult>, examples: Vec<TestResult>| run(tests, examples).text(&Look::default());
        assert_eq!(text(vec![passes("a", false)], vec![]), "✓ 1 test passes");
        assert_eq!(text(vec![passes("a", true), passes("b", true)], vec![]), "✓ both tests pass (cached)");
        let three = || vec![passes("a", true), passes("b", false), passes("c", true)];
        assert_eq!(text(three(), vec![]), "✓ all 3 tests pass (2 cached)");
        assert_eq!(text(three(), vec![passes("doc a", false)]), "✓ all 3 tests and 1 example in docs pass (2 cached)");
        assert_eq!(text(vec![], vec![passes("doc a", false)]), "✓ 1 example in docs passes");
        assert_eq!(text(vec![], vec![]), "No tests yet. One looks like this: test adds { 1 + 2 == 3 }");
    }

    #[test]
    fn those_that_fail_say_why() {
        let text = |tests: Vec<TestResult>, examples: Vec<TestResult>| run(tests, examples).text(&Look::default());
        let cheap = "✗ isCheap\n  `order().total < 100` is false\n    `order().total` is 340";
        assert_eq!(text(vec![passes("a", true), fails("isCheap", CHEAP)], vec![]), format!("{cheap}\n\n1 of 2 tests fails"));
        // There is nothing to count if there is only one.
        assert_eq!(text(vec![fails("isCheap", CHEAP)], vec![]), cheap);
        let doc = || fails("doc take #2", "returned false");
        let both = format!("{cheap}\n\n✗ doc take #2\n  returned false\n\n1 test and 1 of 2 examples in docs fail");
        assert_eq!(text(vec![fails("isCheap", CHEAP)], vec![passes("doc take", false), doc()]), both);
        assert_eq!(text(vec![late("a"), passes("b", false), late("c")], vec![]), "! 2 of 3 tests had no time to run");
    }

    #[test]
    fn those_that_somebody_names_are_listed() {
        let named = |tests: Vec<TestResult>| Tested { each: true, ..run(tests, vec![]) }.text(&Look::default());
        assert_eq!(named(vec![passes("a", true)]), "✓ a  (cached)");
        assert_eq!(named(vec![passes("a", true), passes("b", false)]), "✓ a  (cached)\n✓ b\n\n✓ both tests pass (1 cached)");
        assert_eq!(
            named(vec![fails("isCheap", CHEAP), passes("b", false)]),
            "✓ b\n\n✗ isCheap\n  `order().total < 100` is false\n    `order().total` is 340\n\n1 of 2 tests fails"
        );
    }

    #[test]
    fn a_terminal_has_color_instead_of_backticks() {
        let look = Look { color: true, columns: Some(80), ..Look::default() };
        let text = run(vec![fails("isCheap", CHEAP), passes("b", false)], vec![]).text(&look);
        let want = [
            "\x1b[31m✗\x1b[39m \x1b[1misCheap\x1b[22m",
            "  order().total < 100\x1b[31m is false\x1b[39m",
            "    \x1b[2morder().total is\x1b[22m 340",
            "",
            "\x1b[31m1 of 2 tests fails\x1b[39m",
        ];
        assert_eq!(text, want.join("\n"));
        let said = failures(&look, &[fails("isCheap", CHEAP)]);
        assert_eq!(said, ["      isCheap: order().total < 100\x1b[31m is false\x1b[39m", "        \x1b[2morder().total is\x1b[22m 340"]);
    }

    #[test]
    fn beside_other_news_only_some_are_told() {
        assert_eq!([pass(0), pass(1), pass(2), pass(3)], ["no tests", "1 test passes", "both tests pass", "all 3 tests pass"]);
        let many: Vec<TestResult> = (0..14).map(|i| fails(&format!("t{i}"), "returned false")).collect();
        assert_eq!([fail(&many[..1]), fail(&many[..2]), fail(&many)], ["1 test fails", "both tests fail", "all 14 tests fail"]);
        assert_eq!(fail(&[many[0].clone(), passes("a", false)]), "1 of 2 tests fails");
        let said = failures(&Look::default(), &many);
        assert_eq!((said.len(), said[0].as_str(), said[12].as_str()), (13, "      t0: returned false", "      and 2 more"));
    }
}
