//! Jets (shadow-runtime/src/jets.rs) run std definitions natively, found by hash. Each listed
//! hash must be the std definition it names, and each jet must answer as that definition does:
//! the same value or the same error, and the same callback calls in the same order (so the same
//! effects).

use shadow_codebase::{Codebase, EditRequest};
use shadow_core::ast::ExprKind;
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value, value_equals};
use shadow_store::MemoryStore;
use std::sync::Arc;

const HELPERS: &str = r#"
fn jt.noisy(x: Text): Bool / {Log} { Log.info(x); Text.length(x) > 1 }
fn jt.firstOf(x: Text): Option<Text> / {Log} { Log.info(x); std.List.first(Text.chars(x)) }
fn jt.spread(x: Text): List<Text> / {Log} { Log.info(x); Text.chars(x) }
"#;

async fn codebase() -> (Arc<FrozenDefs>, shadow_codebase::NsMap) {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    shadow_libs::add_std(&mut cb, "main", "human:local").await.unwrap();
    cb.edit("main", &EditRequest { source: Some(HELPERS.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    (FrozenDefs::of(&cb), ns)
}

/// A run's answer (or error code and text), and its effect calls (operation, arguments).
type Run = (Result<Value, (String, String)>, Vec<(String, String)>);

fn run(defs: &Arc<FrozenDefs>, jets: bool, h: &str, args: &[Value]) -> Run {
    let rt = Runtime::new(defs.clone() as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(200_000_000) });
    let rt = if jets { rt } else { rt.without_jets() };
    let out = rt.call(h, args.to_vec()).map_err(|e| (e.code.clone(), e.text.clone()));
    let events = rt.events().iter().map(|e| (e.op.clone(), format!("{:?}", e.args.iter().map(shadow_runtime::show_value).collect::<Vec<_>>()))).collect();
    (out, events)
}

fn t(s: &str) -> Value {
    Value::text(s)
}

fn ints(xs: &[i64]) -> Value {
    Value::list(xs.iter().map(|n| Value::Int(*n)).collect())
}

fn texts(xs: &[&str]) -> Value {
    Value::list(xs.iter().map(|s| Value::text(*s)).collect())
}

#[tokio::test(flavor = "multi_thread")]
async fn jets_answer_as_their_definitions_do() {
    let (defs, ns) = codebase().await;
    let h = |name: &str| ns.get(name).unwrap_or_else(|| panic!("no {name} in the namespace")).clone();

    // Every jet is the std definition it names.
    // (std is built in this process's hash version; every version lists the same jets.)
    let current = format!("{}_", shadow_core::hash::current_version());
    let mut names: Vec<&str> = vec![];
    for (hash, name) in shadow_runtime::jets::JETS.iter().filter(|(h, _)| h.starts_with(&current)) {
        assert_eq!(ns.get(*name).map(String::as_str), Some(*hash), "{name}");
        // Its callbacks' effects go where the definition would send them: straight on.
        let edge = shadow_lang::regions::edge(defs.get(hash).unwrap().as_term().unwrap(), &mut |e| match &e.k {
            ExprKind::Ref { h, .. } => defs.get(h).ok()?.as_term().map(|t| t.sig.clone()),
            _ => None,
        });
        assert_eq!(edge, None, "{name} has handlers to keep from its callbacks, which a jet doesn't do");
        names.push(name);
    }
    for v in shadow_core::hash::VERSIONS {
        let mut theirs: Vec<&str> = shadow_runtime::jets::JETS.iter().filter(|(h, _)| h.starts_with(&format!("{}_", v.name))).map(|(_, n)| *n).collect();
        theirs.sort();
        let mut ours = names.clone();
        ours.sort();
        assert_eq!(theirs, ours, "jets pinned in {}", v.name);
    }

    let words = [
        "",
        "a",
        "ab",
        "car\nstart\tr t\\n",
        "héllo wörld",
        "a b\tc\nd  e",
        "x\r\ny\n\nz",
        "--a--b--",
        "🙂🙂x",
        " lead",
        "trail ",
        "👍🏽 ok👍",
        "🇳🇴🇸🇪🇳",
        "e\u{301}tude",
        "a \u{301}b\n\u{301}c",
        "한국어\r\n",
    ];
    let ns_ = [-3, -1, 0, 1, 2, 3, 5, 11, 100];
    let lists = [ints(&[]), ints(&[7]), ints(&[1, 2, 3, 4, 5]), texts(&["a", "", "bc", "d"])];
    let noisy = Value::fn_ref(h("jt.noisy"));
    let first_of = Value::fn_ref(h("jt.firstOf"));
    let spread = Value::fn_ref(h("jt.spread"));
    let word_lists: Vec<Value> = vec![texts(&[]), texts(&["a"]), texts(&["a", "bc", "d", "ef"]), texts(&["xy", "", "z", "uvw"]), texts(&words)];

    let mut cases: Vec<(&str, Vec<Value>)> = vec![];
    for a in [i64::MIN, -7, -1, 0, 1, 9, i64::MAX] {
        cases.push(("std.Int.abs", vec![Value::Int(a)]));
        cases.push(("std.Int.sign", vec![Value::Int(a)]));
        for b in [-5, 0, 3, i64::MAX] {
            cases.push(("std.Int.min", vec![Value::Int(a), Value::Int(b)]));
            cases.push(("std.Int.max", vec![Value::Int(a), Value::Int(b)]));
            cases.push(("std.Int.clamp", vec![Value::Int(a), Value::Int(b), Value::Int(4)]));
            cases.push(("std.Int.clamp", vec![Value::Int(a), Value::Int(-2), Value::Int(b)]));
        }
    }
    for xs in &lists {
        cases.push(("std.List.first", vec![xs.clone()]));
        cases.push(("std.List.last", vec![xs.clone()]));
        cases.push(("std.List.indexed", vec![xs.clone()]));
        for n in ns_ {
            cases.push(("std.List.take", vec![xs.clone(), Value::Int(n)]));
            cases.push(("std.List.drop", vec![xs.clone(), Value::Int(n)]));
        }
        for ys in &lists {
            cases.push(("std.List.zip", vec![xs.clone(), ys.clone()]));
        }
    }
    cases.push(("std.List.flatten", vec![Value::list(lists.to_vec())]));
    cases.push(("std.List.flatten", vec![Value::list(vec![])]));
    for n in [-2, 0, 1, 4, 2_000_001] {
        cases.push(("std.List.repeat", vec![t("x"), Value::Int(n)]));
        cases.push(("std.Text.repeat", vec![t("ab"), Value::Int(n)]));
    }
    for ws in &word_lists {
        for (name, f) in [
            ("std.List.all", &noisy),
            ("std.List.any", &noisy),
            ("std.List.find", &noisy),
            ("std.List.findIndex", &noisy),
            ("std.List.count", &noisy),
            ("std.List.filterMap", &first_of),
            ("std.List.flatMap", &spread),
        ] {
            cases.push((name, vec![ws.clone(), f.clone()]));
        }
    }
    for w in words {
        cases.push(("std.Text.lines", vec![t(w)]));
        cases.push(("std.Text.words", vec![t(w)]));
        for s in ["", "d", "e", "ld", "x", "🙂x", "z", "--", "👍", "🇸🇪🇳", "\u{301}", "\n", w] {
            cases.push(("std.Text.endsWith", vec![t(w), t(s)]));
            cases.push(("std.Text.replace", vec![t(w), t(s), t("+")]));
            cases.push(("std.Text.replace", vec![t(w), t(s), t("")]));
        }
        for n in ns_ {
            cases.push(("std.Text.truncate", vec![t(w), Value::Int(n)]));
            for fill in ["", "0", "ab", "é", "🇳", "\u{301}"] {
                cases.push(("std.Text.padStart", vec![t(w), Value::Int(n), t(fill)]));
                cases.push(("std.Text.padEnd", vec![t(w), Value::Int(n), t(fill)]));
            }
        }
    }
    cases.push(("std.Text.padStart", vec![t("x"), Value::Int(2_000_001), t("0")]));

    let mut seen = std::collections::BTreeSet::new();
    for (name, args) in &cases {
        seen.insert(*name);
        let hash = h(name);
        let (want, want_events) = run(&defs, false, &hash, args);
        let (got, got_events) = run(&defs, true, &hash, args);
        let same = match (&want, &got) {
            (Ok(a), Ok(b)) => value_equals(a, b),
            (Err(a), Err(b)) => a == b,
            _ => false,
        };
        let show = |r: &Result<Value, (String, String)>| match r {
            Ok(v) => shadow_runtime::show_value(v),
            Err(e) => format!("error {e:?}"),
        };
        assert!(
            same,
            "{name}({}): the definition answers {}, the jet {}",
            args.iter().map(shadow_runtime::show_value).collect::<Vec<_>>().join(", "),
            show(&want),
            show(&got)
        );
        assert_eq!(want_events, got_events, "{name}: effects differ");
    }
    for (_, name) in shadow_runtime::jets::JETS {
        assert!(seen.contains(name), "no cases for {name}");
    }
}

/// A jet charges fuel too: a run that cannot afford its work stops as evaluation does.
#[tokio::test(flavor = "multi_thread")]
async fn jets_charge_fuel() {
    let (defs, ns) = codebase().await;
    let take = ns.get("std.List.take").unwrap().clone();
    let xs = Value::list((0..1000).map(Value::Int).collect());
    let rt = Runtime::new(defs.clone() as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(100) });
    let e = rt.call(&take, vec![xs.clone(), Value::Int(1000)]).unwrap_err();
    assert_eq!(e.code, "fuel");
    let rt = Runtime::new(defs as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(5000) });
    let before = rt.fuel_left();
    rt.call(&take, vec![xs, Value::Int(1000)]).unwrap();
    assert!(before - rt.fuel_left() >= 125);
}
