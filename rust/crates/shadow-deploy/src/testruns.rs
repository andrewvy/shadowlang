//! Runs of a program's tests. A result is kept under the test's hash, so a test runs again only
//! when it or something it uses changes.

use crate::Result;
use crate::records::TestResult;
use crate::util::now_ms;
use futures::StreamExt;
use serde_json::{Map, Value, json};
use shadow_core::hash_of;
use shadow_runtime::eval::{DEFAULT_FUEL, Runtime, RuntimeOptions};
use shadow_runtime::handlers::{FrozenDefs, TestHandler, is_unread};
use shadow_runtime::memory;
use shadow_runtime::turns::Turns;
use shadow_runtime::value::Value as RtValue;
use shadow_store::{ObjectStore, PARALLEL_READS};
use std::sync::{Arc, LazyLock};

/// The handler set tests run with, and what one may take. Its hash is part of every cached test
/// result. Int is a 64-bit whole number (it was once a float), so results are cached apart from
/// those of the float days.
pub fn test_handlers_id() -> String {
    static ID: LazyLock<String> = LazyLock::new(|| {
        let limits = json!({"steps": DEFAULT_FUEL, "memory": memory::DEFAULT_LIMIT});
        hash_of(&json!({"handlers": "test-v2", "clock": 0, "random": "lcg-1", "int": "i64", "limits": limits}))
    });
    ID.clone()
}

/// What is wrong with a test that answers false, in what is kept of its run.
pub(crate) const FALSE: &str = "returned false";

/// How long tests may take in all, from now on. Past it the rest don't run (`TestResult::late`),
/// but those that had to wait for their turn use it.
#[derive(Debug, Clone, Copy)]
pub struct TestTime {
    ms: i64,
    until: i64,
}

impl TestTime {
    pub fn of(ms: i64) -> TestTime {
        TestTime { ms, until: now_ms() + ms }
    }

    pub(crate) fn is_over(&self) -> bool {
        now_ms() > self.until
    }
}

/// A test: its name and its hash.
pub(crate) type Test = (String, String);

/// Tests with all they need. They run without the `Environments` they are from, so whoever wants
/// to know something else in the meantime doesn't wait for them.
pub struct Tests {
    pub(crate) tests: Vec<Test>,
    pub(crate) defs: Arc<FrozenDefs>,
    pub(crate) store: Arc<dyn ObjectStore>,
}

impl Tests {
    /// Their results: those kept from earlier runs, and those of the others, which run now.
    pub async fn run(self, time: Option<TestTime>) -> Result<Vec<TestResult>> {
        let tests = kept(&*self.store, self.tests).await;
        let results = run_new(&self.defs, tests, time).await?;
        keep(&*self.store, &results).await;
        Ok(results)
    }
}

fn key(hash: &str) -> String {
    format!("testcache/{hash}--{}", test_handlers_id())
}

/// Each of these tests with the result kept from an earlier run, if there is one.
pub(crate) async fn kept(store: &dyn ObjectStore, tests: Vec<Test>) -> Vec<(Test, Option<TestResult>)> {
    let keys: Vec<String> = tests.iter().map(|(_, h)| key(h)).collect();
    let found = store.get_bodies(&keys).await.into_iter().map(|b| serde_json::from_str::<Value>(&b.ok()??).ok());
    let result = |(name, hash): &Test, c: Value| TestResult {
        name: name.clone(),
        hash: hash.clone(),
        pass: c.get("pass").and_then(Value::as_bool).unwrap_or(false),
        cached: true,
        error: c.get("error").and_then(Value::as_str).map(str::to_string),
        late: false,
    };
    tests.into_iter().zip(found).map(|(t, c)| (t.clone(), c.map(|c| result(&t, c)))).collect()
}

/// Run those that have no result yet, one after the other. They share what they need: a copy for
/// each would take as long as the project is large.
pub(crate) async fn run_new(defs: &Arc<FrozenDefs>, tests: Vec<(Test, Option<TestResult>)>, time: Option<TestTime>) -> Result<Vec<TestResult>> {
    let mut turns = Turns::default();
    let mut results = Vec::with_capacity(tests.len());
    for ((name, hash), kept) in tests {
        results.push(match kept {
            Some(r) => r,
            None => {
                let late = time.filter(|t| t.is_over() && !turns.is_on());
                let error = match late {
                    Some(t) => Some(format!("out of time: tests may take {} ms in all here", t.ms)),
                    None => run(&mut turns, defs.clone(), hash.clone()).await?,
                };
                TestResult { name, hash, pass: error.is_none(), cached: false, error, late: late.is_some() }
            }
        });
    }
    Ok(results)
}

/// Run a test, which may take as much as a request may. Gives why it fails, if it does. It has no
/// result if something it needs couldn't be read.
async fn run(turns: &mut Turns, defs: Arc<FrozenDefs>, hash: String) -> Result<Option<String>> {
    let run = turns.run(move || {
        let handler = Arc::new(TestHandler::new(Some(defs.clone())));
        let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel: None });
        match rt.call(&hash, vec![]) {
            Ok(RtValue::Bool(true)) => Ok(None),
            Ok(_) => Ok(Some(FALSE.into())),
            Err(e) if is_unread(&e) => Err(e),
            Err(e) => Ok(Some(e.message())),
        }
    });
    run.await.unwrap_or_else(|e| Ok(Some(format!("the test crashed: {e}"))))
}

/// Keep the results of those that ran now, for whoever wants to know next.
pub(crate) async fn keep(store: &dyn ObjectStore, results: &[TestResult]) {
    let new: Vec<(String, String)> = results.iter().filter(|r| !r.cached && !r.late).map(|r| (key(&r.hash), body(r))).collect();
    let mut writes = Vec::with_capacity(new.len());
    for (k, b) in &new {
        writes.push(store.put_if_absent(k, b));
    }
    let wrote: Vec<_> = futures::stream::iter(writes).buffered(PARALLEL_READS).collect().await;
    // A Hub writes test results only from its own runs: keep a refused one in the local cache.
    let refused: Vec<(String, String)> = new.into_iter().zip(wrote).filter(|(_, w)| w.is_err()).map(|(kb, _)| kb).collect();
    if !refused.is_empty() {
        store.remember(&refused).await;
    }
}

fn body(r: &TestResult) -> String {
    let mut m = Map::new();
    m.insert("pass".into(), json!(r.pass));
    if let Some(e) = &r.error {
        m.insert("error".into(), json!(e));
    }
    Value::Object(m).to_string()
}
