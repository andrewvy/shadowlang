//! Why tests failed. Each runs once more: one that answered false as a copy of its code that notes
//! what its parts are (`shadow_lang::why`), one that stopped with an error to see where that was
//! (`shadow_codebase::places`), which is not kept with its result.

use crate::env::{Environments, Promoted, evidence};
use crate::records::{Evidence, TestResult};
use crate::testruns::{FALSE, Test, TestTime};
use crate::{Result, err};
use shadow_codebase::{Env, EnvBase, NsMap, NsNames, places};
use shadow_core::ast::{Def, Expr, TermDef};
use shadow_core::error::ShadowError;
use shadow_lang::core::direct_deps;
use shadow_lang::print::{print_part, unhidden};
use shadow_lang::why::{Notes, Parts};
use shadow_runtime::eval::{Runtime, RuntimeOptions};
use shadow_runtime::handlers::{FrozenDefs, NoEffects, TestHandler};
use shadow_runtime::show_value;
use shadow_runtime::turns::in_turn;
use shadow_runtime::value::Value;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

/// So many tests of a run say why. Where more failed, the first ones are enough to begin with.
pub const MOST: usize = 20;
/// The parts of one test are written in this much text together, and the rest is left out.
const TEXT: usize = 8 << 20;

/// What a part of a test was, as text.
struct Told {
    when: Option<usize>,
    falses: usize,
    truth: Option<bool>,
    shown: Option<String>,
}

struct AllTold(Vec<Told>);

impl Notes for AllTold {
    fn when(&self, part: usize) -> Option<usize> {
        self.0[part].when
    }
    fn truth(&self, part: usize) -> Option<bool> {
        self.0[part].truth
    }
    fn falses(&self, part: usize) -> usize {
        self.0[part].falses
    }
    fn shown(&self, part: usize) -> Option<String> {
        self.0[part].shown.clone()
    }
}

/// Failed tests, with all it takes to run them once more. As `Tests` do, they run without the
/// `Environments` they are from.
pub struct Reruns {
    ns: NsMap,
    digest: String,
    /// With the copies of the tests (`copy_name`), and what shows their parts (`shower_name`).
    defs: Arc<FrozenDefs>,
    tests: std::vec::IntoIter<Rerun>,
}

struct Rerun {
    hash: String,
    parts: Option<Copy>,
}

/// What it takes to run a copy of a test that notes its parts. A test without one runs as it is.
struct Copy {
    /// Its code, with the names that its locals print with.
    code: TermDef,
    /// Of each part, whether there is a function that shows it.
    shows: Arc<[bool]>,
}

/// What a run found out.
enum Noted {
    /// The test answered false, and these are its parts.
    False(AllTold),
    Stopped(crate::Error),
    /// It did something else this time.
    Other,
}

pub struct Found {
    test: Rerun,
    noted: Noted,
}

impl Reruns {
    /// Run the next one, if there is one and any time left.
    pub async fn next(&mut self, time: Option<TestTime>) -> Option<Found> {
        if time.is_some_and(|t| t.is_over()) {
            return None;
        }
        let test = self.tests.next()?;
        let (defs, hash, shows) = (self.defs.clone(), test.hash.clone(), test.parts.as_ref().map(|copy| copy.shows.clone()));
        let noted = in_turn(move || match shows {
            Some(shows) => run(defs, &hash, &shows),
            None => run_as_it_is(defs, &hash),
        });
        Some(Found { test, noted: noted.await.unwrap_or(Noted::Other) })
    }
}

/// The copy of a test is compiled, and compiled code is kept by name. So it has one that no other has.
fn copy_name(test: &str) -> String {
    format!("why:{test}")
}

fn shower_name(test: &str, part: usize) -> String {
    format!("why:{test}:{part}")
}

/// What stays in memory of why this test failed. It is written with the names of a namespace.
fn key(ns: &str, test: &str) -> String {
    format!("why {test} {ns}")
}

impl Environments {
    /// Of these results of tests in `ns`, let those that only say "returned false" say what was, and
    /// what was in it, and those with an error where in the code it was, as far as that can be found
    /// out. It is for whoever reads them now: what is kept of a run stays as it was.
    pub async fn say_why(&mut self, ns: &NsMap, results: &mut [TestResult]) {
        let mut asked = self.ask_why(ns, results).await;
        while let Some(found) = asked.next(None).await {
            self.say_found(&asked, found, results);
        }
    }

    /// Whether that is known of each already. Those of which it is say it.
    pub fn knows_why(&self, ns: &NsMap, results: &mut [TestResult]) -> bool {
        self.say_known(ns, results).1.is_empty()
    }

    /// `say_why` for what is known already, and what it takes to find out the rest: `say_found` says
    /// that, while others may use these environments.
    pub async fn ask_why(&mut self, ns: &NsMap, results: &mut [TestResult]) -> Reruns {
        let (digest, asked) = self.say_known(ns, results);
        let (mut tests, mut own) = (vec![], vec![]);
        if !asked.is_empty() && self.cb.load_for_checks(ns).await.is_ok() {
            let base = EnvBase::new(&self.cb, ns);
            for (test, is_false) in asked {
                if !is_false {
                    let hash = test.1;
                    if self.cb.storage_closure([&hash]).await.is_ok() {
                        tests.push(Rerun { hash, parts: None });
                    }
                } else if let Some((rerun, defs)) = self.rerun(ns, &base, test).await {
                    tests.push(rerun);
                    own.extend(defs);
                }
            }
        }
        let mut defs = if tests.is_empty() { HashMap::new() } else { self.cb.defs_snapshot() };
        defs.extend(own);
        Reruns { ns: ns.clone(), digest, defs: Arc::new(FrozenDefs(defs, Some(self.cb.store.clone()))), tests: tests.into_iter() }
    }

    pub fn say_found(&self, asked: &Reruns, Found { test, noted }: Found, results: &mut [TestResult]) {
        let why = match (noted, test.parts) {
            (Noted::False(told), Some(Copy { code, .. })) => {
                let names = NsNames::new(&self.cb, &asked.ns, &[]);
                let source = |e: &Expr, scope: &[String]| print_part(e, scope, &test.hash, &names);
                Parts::of(&code.body).0.why(&code.body, &told, &source)
            }
            (Noted::Stopped(e), _) => e.trace.as_ref().map(|trace| {
                let places = places::lines(&self.cb.places(&asked.ns, trace, None));
                [e.message()].into_iter().chain(places).collect::<Vec<_>>().join("\n")
            }),
            _ => None,
        };
        for r in results.iter_mut().filter(|r| r.hash == test.hash) {
            r.error = why.clone().or(r.error.take());
        }
        let bytes = why.as_ref().map_or(0, String::len);
        self.cb.remember(&key(&asked.digest, &test.hash), Arc::new(why), bytes);
    }

    /// Let those say why of which it is known. Gives the others, each with whether it answered
    /// false, and the digest of the namespace.
    fn say_known(&self, ns: &NsMap, results: &mut [TestResult]) -> (String, Vec<(Test, bool)>) {
        let failed: Vec<&mut TestResult> = results.iter_mut().filter(|r| r.fails() && r.error.is_some()).take(MOST).collect();
        let digest = if failed.is_empty() { String::new() } else { ns.digest() };
        let mut asked = vec![];
        for r in failed {
            match self.cb.known::<Option<String>>(&key(&digest, &r.hash)) {
                Some(why) => r.error = why.as_ref().clone().or(r.error.take()),
                None => asked.push(((r.name.clone(), r.hash.clone()), r.error.as_deref() == Some(FALSE))),
            }
        }
        (digest, asked)
    }

    /// The evidence as whoever checks, promotes or approves reads it: with why its tests failed.
    pub async fn explained(&mut self, e: &Evidence) -> Evidence {
        let mut e = e.clone();
        if let Ok(ns) = self.cb.get_ns(&e.to).await {
            self.say_why(&ns, &mut e.tests).await;
        }
        e
    }

    /// The same for what a promotion did.
    pub async fn told(&mut self, p: &Promoted) -> Promoted {
        Promoted { evidence: self.explained(&p.evidence).await, record: p.record.clone(), evidence_hash: p.evidence_hash.clone() }
    }

    /// The same for the promotion that ended with `e`, as something blocked it.
    pub async fn blocked_by(&mut self, e: &ShadowError) -> Result<Evidence> {
        let h = e.detail.get("evidence").and_then(serde_json::Value::as_str).unwrap_or_default();
        let evidence = evidence(&*self.cb.store, h).await?.ok_or_else(|| err("missing", format!("no evidence {h}")))?;
        Ok(self.explained(&evidence).await)
    }

    /// What it takes to run a test once more, and definitions for that which nobody stored: a copy of
    /// it that notes its parts, and functions that show those.
    async fn rerun(&mut self, ns: &NsMap, base: &EnvBase, (name, hash): Test) -> Option<(Rerun, Vec<(String, Arc<Def>)>)> {
        self.cb.preload([&hash]).await.ok()?;
        self.cb.storage_closure([&hash]).await.ok()?;
        let def = self.cb.try_def(&hash)?;
        let Def::Test(d) = &*def else { return None };
        let code = unhidden(d, &hash, &NsNames::new(&self.cb, ns, &[]));
        let (copy, showers) = self.copy_of(ns, base, &name, &code);
        // Those of an `impl Show` that the test itself doesn't call.
        let calls: Vec<String> = showers.iter().flatten().flat_map(|d| direct_deps(d).0).collect();
        self.cb.storage_closure(calls).await.ok()?;
        let shows = showers.iter().map(Option::is_some).collect();
        let copied = Copy { code, shows };
        let showers = showers.into_iter().enumerate().filter_map(|(i, d)| Some((shower_name(&hash, i), Arc::new(d?))));
        let defs = showers.chain([(copy_name(&hash), Arc::new(copy))]).collect();
        Some((Rerun { hash, parts: Some(copied) }, defs))
    }

    /// A copy of the test that notes its parts, and for each of those the function that shows it.
    fn copy_of(&self, ns: &NsMap, base: &EnvBase, name: &str, d: &TermDef) -> (Def, Vec<Option<Def>>) {
        let (pending, tables) = Default::default();
        let env = Env::with_base(&self.cb, ns, &pending, &tables, base);
        let (parts, body) = Parts::of(&d.body);
        let showers = parts.types(name, d, &env).iter().map(|t| self.cb.shower(ns, base, t.as_ref()?, name).ok()).collect();
        (Def::Test(TermDef { body, ..d.clone() }.into()), showers)
    }
}

/// A test as every run of it is.
fn runtime(defs: &Arc<FrozenDefs>) -> Runtime {
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: None })
}

fn run_as_it_is(defs: Arc<FrozenDefs>, test: &str) -> Noted {
    runtime(&defs).call(test, vec![]).map_or_else(Noted::Stopped, |_| Noted::Other)
}

/// What the parts of a test are in a run of the copy that notes them.
fn run(defs: Arc<FrozenDefs>, test: &str, shows: &[bool]) -> Noted {
    let noting = runtime(&defs).noting(shows.len());
    if !matches!(noting.call(&copy_name(test), vec![]), Ok(Value::Bool(false))) {
        return Noted::Other;
    }
    let options = RuntimeOptions { handler: Arc::new(NoEffects), granted: Some(HashSet::new()), fuel: None };
    let show = Runtime::new(defs, options).compiled(false);
    let mut left = TEXT;
    let told = noting.notes().into_iter().zip(shows).enumerate().map(|(i, (n, shows))| {
        let says_nothing = n.when.is_none() || left == 0 || matches!(n.value, Value::Fn(_) | Value::Clo(_) | Value::Builtin(_));
        let shown = (!says_nothing).then(|| match shows.then(|| show.call(&shower_name(test, i), vec![n.value.clone()])) {
            Some(Ok(Value::Text(t))) => t.to_string(),
            _ => show_value(&n.value),
        });
        left = left.saturating_sub(shown.as_ref().map_or(0, String::len));
        Told { when: n.when, falses: n.falses, truth: if let Value::Bool(b) = n.value { Some(b) } else { None }, shown }
    });
    Noted::False(AllTold(told.collect()))
}
