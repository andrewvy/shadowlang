//! Lint JSON against the reference: `shadow lint --json` for one file, frozen in
//! rust/corpus/lint_spans.json.
//!
//! The lints put the resolver's whole span object for an expression in a warning (and in the
//! edits that replace that expression), sub-spans included: a binary operator's `op`, a
//! lambda's `params`. This lints one file and compares the warnings with the reference,
//! without their `rendered` and `next` (the CLI adds those).

use serde_json::{Map, Value};
use shadow_core::ast::{Expr, ExprKind, Type};
use shadow_core::error::Span;
use shadow_lang::lint::{LintConfig, LintEnv, apply_levels, lint_term, node_span_json};
use shadow_lang::resolve::{NameCtx, resolve_term_decl};
use shadow_lang::surface::Decl;
use std::collections::HashSet;
use std::path::Path;

/// Every lint whose span can be a whole expression's span, and every binary
/// operator `eq_op` reports. The `"é"` before an operator checks that columns
/// count as the reference counts them (UTF-16 code units).
const SRC: &str = r#"fn cmp(x: Int, b: Bool): Bool {
  if b == true { x == x } else { false }
}

fn cmp2(b: Bool, c: Bool): Bool {
  (b != false) && (false == c) && (true != b) && (c == true)
}

fn ops(x: Int, y: Int): Int {
  let a = x - x;
  let d = y / y;
  let m = x % x;
  a + d + m
}

fn rel(x: Int): Bool {
  (x < x) || (x <= x) || (x > x) || (x >= x) || (x != x)
}

fn logic(p: Bool): Bool {
  (p && p) || (p || p)
}

fn wide(s: Text): Bool {
  "é" == "é"
}

fn spaced(x: Int): Bool {
  x    ==    x
}

fn inc(y: Int): Int { y + 1 }

fn closure(xs: List<Int>): List<Int> {
  List.map(xs, fn(y: Int) => inc(y))
}

fn closure2(xs: List<Int>): Int {
  List.fold(xs, 0, fn(a: Int, b: Int) => add(a, b))
}

fn add(a: Int, b: Int): Int { a + b }

fn same(c: Bool, x: Int): Int {
  if c { x + 1 } else { x + 1 }
}

fn nb(x: Int): Bool {
  if x > 0 { true } else { false }
}

fn nb2(x: Int): Bool {
  if x == 0 { false } else { true }
}

fn stmt(x: Int): Int {
  x + 1;
  x
}
"#;

/// The file's own definitions; `List.map` and the like are builtins.
struct Ctx(HashSet<String>);

impl NameCtx for Ctx {
    fn term(&self, name: &str) -> Option<Expr> {
        self.0.contains(name).then(|| Expr::new(ExprKind::BRef { name: name.to_string(), d: None }))
    }
    fn type_(&self, _: &str) -> Option<String> {
        None
    }
    fn ctors(&self, _: &str) -> Vec<(String, String)> {
        vec![]
    }
    fn all_names(&self) -> Vec<String> {
        self.0.iter().cloned().collect()
    }
}

fn rust_lint(src: &str) -> (Vec<Value>, Vec<Value>) {
    let decls = shadow_lang::parse_program(src).unwrap();
    let names: HashSet<String> = decls.iter().filter_map(|d| if let Decl::Fn { name, .. } = d { Some(name.clone()) } else { None }).collect();
    let ctx = Ctx(names);
    let defs: Vec<(String, shadow_core::ast::TermDef, bool)> = decls
        .iter()
        .filter_map(|d| match d {
            Decl::Fn { name, .. } => {
                let (t, test) = resolve_term_decl(d, &ctx).unwrap();
                Some((name.clone(), t, test))
            }
            _ => None,
        })
        .collect();
    let effects_of = |f: &Expr| -> Option<Vec<String>> {
        let ExprKind::BRef { name, .. } = &f.k else { return None };
        defs.iter().find(|d| &d.0 == name).and_then(|d| match &d.1.sig {
            Type::Fn { eff, .. } => Some(eff.clone()),
            _ => None,
        })
    };
    let none: Vec<String> = vec![];
    let lenv = LintEnv {
        effects_of: &effects_of,
        source: Some(src),
        performed: Some(&none),
        never: &[],
        misnamed: &[],
        thrown_away: &[],
        names: &shadow_lang::print::NoNames,
        queries: None,
    };
    let mut findings = vec![];
    for (name, t, test) in &defs {
        for f in lint_term(name, t, *test, &lenv) {
            findings.push((name.clone(), f));
        }
    }
    let r = apply_levels(&findings, &LintConfig::default(), &mut HashSet::new());
    (r.denied, r.warnings)
}

/// Keys sorted, so the comparison does not depend on serde_json's map order.
fn sorted(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut kv: Vec<_> = m.iter().collect();
            kv.sort_by(|a, b| a.0.cmp(b.0));
            Value::Object(kv.into_iter().map(|(k, x)| (k.clone(), sorted(x))).collect::<Map<_, _>>())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted).collect()),
        x => x.clone(),
    }
}

fn strip(ws: &[Value]) -> Vec<Value> {
    ws.iter()
        .map(|w| {
            let mut w = w.as_object().unwrap().clone();
            w.remove("rendered");
            w.remove("next");
            sorted(&Value::Object(w))
        })
        .collect()
}

#[test]
fn lint_spans_match_the_reference() {
    let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/lint_spans.json");
    let want: Value = serde_json::from_str(&std::fs::read_to_string(&p).expect("rust/corpus/lint_spans.json")).unwrap();
    let want_errors = strip(want["errors"].as_array().unwrap());
    let want_warnings = strip(want["warnings"].as_array().unwrap());

    // The file must exercise the sub-spans this test is about.
    let all = format!("{want_errors:?}{want_warnings:?}");
    for lint in ["eq_op", "bool_comparison", "redundant_closure", "needless_bool", "if_same_then_else", "unused_value"] {
        assert!(all.contains(&format!("\"{lint}\"")), "the reference has no {lint}");
    }
    let with_op = |ws: &[Value]| ws.iter().filter(|w| w["span"].get("op").is_some()).count();
    assert!(with_op(&want_errors) >= 12 && with_op(&want_warnings) >= 4, "too few warnings with an `op` span:\n{all}");

    let (errors, warnings) = rust_lint(SRC);
    let (errors, warnings) = (strip(&errors), strip(&warnings));
    let pretty = |v: &[Value]| serde_json::to_string_pretty(v).unwrap();
    assert_eq!(pretty(&errors), pretty(&want_errors), "denied lints differ");
    assert_eq!(pretty(&warnings), pretty(&want_warnings), "warnings differ");
}

/// `"${x}"` is a call as well, but of nothing that one would write in its place.
#[test]
fn a_lambda_that_puts_its_parameter_in_text_stays() {
    let (errors, warnings) = rust_lint("fn show(xs: List<Int>): List<Text> { List.map(xs, fn(x: Int) => \"${x}\") }\n");
    assert_eq!((errors, warnings), (vec![], vec![]));
}

/// Sub-spans follow `start` and `end`, in the order the resolver writes them (as the reference did).
#[test]
fn node_span_key_order() {
    let decls = shadow_lang::parse_program("fn f(x: Int): Bool {\n  x == x\n}\n").unwrap();
    let ctx = Ctx(HashSet::new());
    let (t, _) = resolve_term_decl(&decls[0], &ctx).unwrap();
    let ExprKind::Lam { body, .. } = &t.body.k else { panic!("not a lambda: {:?}", t.body.k) };
    let ns = body.span.as_ref().expect("the comparison has a span");
    let op = ns.op.expect("a binary operator has an `op` span");
    assert_eq!(op, Span::new(shadow_core::error::Pos::new(2, 5), shadow_core::error::Pos::new(2, 7)));
    let j = node_span_json(ns, false);
    // The map's own order is the insertion order where serde_json keeps it
    // (the CLI turns on `preserve_order`); check what was inserted.
    let keys: Vec<&str> = j.as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = vec!["start", "end", "op"];
    if keys.first() != Some(&"start") {
        want.sort();
    }
    assert_eq!(keys, want);
}
