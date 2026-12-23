//! Why tests failed that answered false (`shadow_lang::why`). Each runs once more, as a copy of its
//! code that notes what its parts are.

use crate::env::{Environments, FALSE, Promoted, get_json};
use crate::records::{Evidence, TestResult};
use crate::{Result, err};
use shadow_codebase::{Env, EnvBase, NsMap, NsNames};
use shadow_core::ast::{Def, TermDef};
use shadow_core::error::ShadowError;
use shadow_lang::core::direct_deps;
use shadow_lang::print::{print_part, unhidden};
use shadow_lang::why::{Notes, Parts};
use shadow_runtime::eval::{Defs, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{FrozenDefs, NoEffects, TestHandler};
use shadow_runtime::show_value;
use shadow_runtime::value::Value;
use std::collections::HashSet;
use std::sync::Arc;

/// So many tests of a run say why. Where more failed, the first ones are enough to begin with.
pub const MOST: usize = 20;
/// The steps of that run, and of writing what the parts were.
const STEPS: i64 = 10_000_000;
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

impl Environments {
    /// Of these results of tests in `ns`, let those that only say "returned false" say what was, and
    /// what was in it, as far as that can be found out. It is for whoever reads them now: what is
    /// kept of a run stays as it was.
    pub async fn say_why(&mut self, ns: &NsMap, results: &mut [TestResult]) {
        let mut failed: Vec<&mut TestResult> = results.iter_mut().filter(|r| r.error.as_deref() == Some(FALSE)).take(MOST).collect();
        if failed.is_empty() || self.cb.load_for_checks(ns).await.is_err() {
            return;
        }
        let base = EnvBase::new(&self.cb, ns);
        for r in &mut failed {
            if let Some(why) = self.why(ns, &base, r).await {
                r.error = Some(why);
            }
        }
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
        let kept = get_json::<Evidence>(&self.cb, &format!("evidence/{h}")).await?;
        let (evidence, _) = kept.ok_or_else(|| err("missing", format!("no evidence {h}")))?;
        Ok(self.explained(&evidence).await)
    }

    async fn why(&mut self, ns: &NsMap, base: &EnvBase, r: &TestResult) -> Option<String> {
        self.cb.preload([&r.hash]).await.ok()?;
        self.cb.storage_closure([&r.hash]).await.ok()?;
        let def = self.cb.try_def(&r.hash)?;
        let Def::Test(d) = &*def else { return None };
        let d = unhidden(d, &r.hash, &NsNames::new(&self.cb, ns, &[]));
        let (copy, showers) = self.copy_of(ns, base, &r.name, &d);
        // Those of an `impl Show` that the test itself doesn't call.
        let calls: Vec<String> = showers.iter().flatten().flat_map(|d| direct_deps(d).0).collect();
        self.cb.storage_closure(calls).await.ok()?;
        let defs = FrozenDefs::of(&self.cb);
        let hash = r.hash.clone();
        let told = shadow_store::off_thread(move || run(&defs, &hash, copy, showers)).await.ok()??;
        let names = NsNames::new(&self.cb, ns, &[]);
        Parts::of(&d.body).0.why(&d.body, &told, &|e, scope| print_part(e, scope, &r.hash, &names))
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

/// What the parts of the test `h` are in a run of the copy that notes them. None if it doesn't
/// answer false this time.
fn run(defs: &FrozenDefs, h: &str, copy: Def, showers: Vec<Option<Def>>) -> Option<AllTold> {
    // The copy is compiled, and compiled code is kept by name. So it has one that no other has.
    let test = format!("why:{h}");
    let name = |part: usize| format!("{test}:{part}");
    let mut all = defs.0.clone();
    let parts = showers.len();
    let shows: Vec<bool> = showers.iter().map(Option::is_some).collect();
    all.extend(showers.into_iter().enumerate().filter_map(|(i, d)| Some((name(i), Arc::new(d?)))));
    all.insert(test.clone(), Arc::new(copy));
    let defs: Arc<dyn Defs> = Arc::new(FrozenDefs(all, defs.1.clone()));
    let handler = Arc::new(TestHandler::new(Some(defs.clone())));
    let noting = Runtime::new(defs.clone(), RuntimeOptions { handler, granted: None, fuel: Some(STEPS) }).noting(parts);
    if !matches!(noting.call(&test, vec![]), Ok(Value::Bool(false))) {
        return None;
    }
    let options = RuntimeOptions { handler: Arc::new(NoEffects), granted: Some(HashSet::new()), fuel: Some(STEPS) };
    let show = Runtime::new(defs, options).compiled(false);
    let mut left = TEXT;
    let told = noting.notes().into_iter().zip(shows).enumerate().map(|(i, (n, shows))| {
        let says_nothing = n.when.is_none() || left == 0 || matches!(n.value, Value::Fn(_) | Value::Clo(_) | Value::Builtin(_));
        let shown = (!says_nothing).then(|| match shows.then(|| show.call(&name(i), vec![n.value.clone()])) {
            Some(Ok(Value::Text(t))) => t.to_string(),
            _ => show_value(&n.value),
        });
        left = left.saturating_sub(shown.as_ref().map_or(0, String::len));
        Told { when: n.when, falses: n.falses, truth: if let Value::Bool(b) = n.value { Some(b) } else { None }, shown }
    });
    Some(AllTold(told.collect()))
}
