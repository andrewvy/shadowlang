//! What failed tests say (`Environments::say_why`), for every test of std: each is turned around,
//! so that it fails.

use shadow_codebase::{Codebase, NsMap};
use shadow_core::ast::{Def, Expr, ExprKind, TermDef};
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments};
use shadow_deploy::records::TestResult;
use shadow_deploy::why;
use shadow_store::MemoryStore;
use std::sync::Arc;

/// Code that answers false where `e` answers true, as far as `e` only passes on what a part gives.
fn turned(e: &Expr) -> Expr {
    let not = |e: &Expr| {
        let f = Box::new(Expr::new(ExprKind::Builtin { name: "!".into(), d: None }));
        Expr::new(ExprKind::Call { f, args: vec![e.clone()], using: None, pipe: false })
    };
    let mut e = e.clone();
    match &mut e.k {
        ExprKind::Let { body, .. } => **body = turned(body),
        ExprKind::If { t, e, .. } => (**t, **e) = (turned(t), turned(e)),
        ExprKind::Match { cases, .. } => cases.iter_mut().for_each(|c| c.body = turned(&c.body)),
        ExprKind::Call { f, args, .. } if matches!(&f.k, ExprKind::Builtin { name, .. } if name == "&&" || name == "||") => {
            args.iter_mut().for_each(|a| *a = turned(a));
        }
        _ => return not(&e),
    }
    e
}

/// What each test of `ns` says when it is turned around, by its name.
async fn turned_around(mut cb: Codebase, ns: &NsMap) -> Vec<(String, String)> {
    cb.load_ns(ns).await.unwrap();
    let mut failed = vec![];
    for (name, h) in ns.iter() {
        let Def::Test(d) = &*cb.get_def(h).await.unwrap() else { continue };
        let ExprKind::Lam { params, body } = &d.body.k else { panic!("{name} has no body") };
        let body = Expr::new(ExprKind::Lam { params: params.clone(), body: Box::new(turned(body)) });
        let hash = cb.put_built(Def::Test(TermDef { body, ..(**d).clone() }.into()));
        failed.push(TestResult { name: name.to_string(), hash, pass: false, cached: false, error: Some("returned false".into()), late: false });
    }
    let keys = tempfile::tempdir().unwrap();
    let keys = Keyring::new(keys.path(), Arc::new(MemoryStore::new())).unwrap();
    let mut envs = Environments::new(cb, keys, EnvOptions::default());
    for some in failed.chunks_mut(why::MOST) {
        envs.say_why(ns, some).await;
    }
    failed.into_iter().map(|r| (r.name, r.error.unwrap())).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_test_of_std_can_say_why_it_failed() {
    let std = shadow_libs::std_release().await.unwrap();
    let mut cb = Codebase::new(std.store.clone());
    let ns = cb.get_ns(std.release.ns()).await.unwrap();
    let all = turned_around(cb, &ns).await;
    assert!(all.len() > 30, "{} tests", all.len());
    for (name, says) in &all {
        let mut lines = says.lines();
        assert!(lines.next().is_some_and(|l| l.starts_with('`') && l.ends_with("` is false")), "{name}: {says}");
        assert!(lines.all(|l| l.starts_with('`') && l.contains("` is ")), "{name}: {says}");
    }
}
