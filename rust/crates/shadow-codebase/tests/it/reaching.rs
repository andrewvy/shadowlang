//! The tests that reach a function are those that call it, however far down.

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::hash::utf16_cmp;
use shadow_store::MemoryStore;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

/// The names that `from` calls, and what those call.
fn below<'a>(calls: &'a HashMap<String, Vec<String>>, from: &'a str) -> HashSet<&'a str> {
    let mut found = HashSet::new();
    let mut todo = vec![from];
    while let Some(n) = todo.pop() {
        todo.extend(calls[n].iter().map(String::as_str).filter(|c| found.insert(*c)));
    }
    found
}

#[tokio::test]
async fn any_code_is_reached_by_the_tests_that_call_it() {
    const FUNCTIONS: usize = 24;
    // More than one word of bits has room for.
    const TESTS: usize = 70;
    let mut in_cycles = 0;
    for seed in 1..=12 {
        let mut rng = Rng(seed * 0x9e37_79b9);
        let mut calls: HashMap<String, Vec<String>> = HashMap::new();
        let mut source = String::new();
        for i in 0..FUNCTIONS {
            // Mostly functions further down, and some further up: those call each other.
            let some = (0..rng.below(3)).map(|_| if i == 0 || rng.below(8) == 0 { rng.below(FUNCTIONS) } else { rng.below(i) });
            let called: Vec<String> = some.map(|j| format!("f{j}")).collect();
            let sum: String = called.iter().map(|f| format!(" + {f}(n - 1)")).collect();
            source += &format!("fn f{i}(n: Int): Int {{ if n < {} {{ 0 }} else {{ 1{sum} }} }}\n", rng.below(3));
            calls.insert(format!("f{i}"), called);
        }
        for i in 0..TESTS {
            let called: Vec<String> = (0..1 + rng.below(2)).map(|_| format!("f{}", rng.below(FUNCTIONS))).collect();
            source += &format!("test t{i} {{ {} == 0 }}\n", called.iter().map(|f| format!("{f}(0)")).collect::<Vec<_>>().join(" + "));
            calls.insert(format!("t{i}"), called);
        }

        let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
        cb.init().await.unwrap();
        cb.edit("main", &EditRequest { source: Some(source.clone()), author: "agent:a".into(), intent: "x".into(), ..Default::default() }).await.unwrap();
        let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        let functions: HashSet<String> = ns.iter().filter(|(n, _)| n.starts_with('f')).map(|(_, h)| h.clone()).collect();
        assert!(functions.len() < FUNCTIONS, "some are the same code");
        in_cycles += functions.iter().filter(|h| h.ends_with(".1")).count();
        let reaching = cb.tests_reaching(&ns, &functions).await.unwrap();

        let mut tests: Vec<String> = (0..TESTS).map(|i| format!("t{i}")).collect();
        tests.sort_by(|a, b| utf16_cmp(a, b));
        let reached: Vec<HashSet<&String>> = tests.iter().map(|t| below(&calls, t).into_iter().map(|f| &ns[f]).collect()).collect();
        for f in &functions {
            let by: Vec<&str> = tests.iter().zip(&reached).filter(|(_, r)| r.contains(f)).map(|(t, _)| t.as_str()).collect();
            let found = reaching.get(f).cloned().unwrap_or_default();
            assert_eq!(found.names().collect::<Vec<_>>(), by, "{:?} in\n{source}", ns.names_of(f));
            assert_eq!((found.len(), found.is_empty()), (by.len(), by.is_empty()));
        }
    }
    assert!(in_cycles > 0, "some call each other");
}
