//! What the definitions do that some code reaches, where a type doesn't say it.
//!
//! `later.rs` and `labels.rs` follow code from one definition into the next. Each says what one
//! definition does, given what is known of those that it uses. This goes through all of them.

use crate::core::walk_expr;
use crate::typecheck::TypeEnv;
use shadow_core::ast::{Expr, ExprKind, TermDef};
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;
use std::thread::LocalKey;

/// What is known of definitions.
pub struct Memo<K> {
    /// Of stored ones, by hash: that fixes the code, and all that it reaches.
    stored: HashMap<String, K>,
    /// Of those of a patch that are done, and so is all that they use, by name.
    patch: HashMap<String, K>,
    /// The state of the patch that this holds for (see [`TypeEnv::done`]).
    state: u64,
}

impl<K> Default for Memo<K> {
    fn default() -> Memo<K> {
        Memo { stored: HashMap::new(), patch: HashMap::new(), state: 0 }
    }
}

impl<K> Memo<K> {
    /// Forget the stored ones if there are more than `max`.
    pub fn trim(&mut self, max: usize) {
        if self.stored.len() > max {
            self.stored.clear();
        }
    }
}

/// A definition that some code reaches.
pub struct Found {
    pub def: Arc<TermDef>,
    name: String,
    /// Those that use it, by number.
    users: BTreeSet<usize>,
}

impl Found {
    /// Its hash, or what it is called in the patch being checked.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether it was checked before, so that its code names the impls that it uses.
    pub fn is_checked(&self, env: &dyn TypeEnv) -> bool {
        in_patch(&self.name).is_none_or(|n| env.done(n).is_some())
    }

    /// The hash of the cycle that it is part of.
    pub fn cycle(&self) -> Option<&str> {
        self.name.rsplit_once('.').filter(|_| in_patch(&self.name).is_none()).map(|(c, _)| c)
    }
}

/// What the name of a definition starts with that has no hash yet. No hash does.
const IN_PATCH: &str = "in patch ";

fn in_patch(name: &str) -> Option<&str> {
    name.strip_prefix(IN_PATCH)
}

/// The name that `reached` gives a definition: its hash, or what it is called in the patch being
/// checked. `cycle` is the one whose code this is.
pub fn name_of(e: &Expr, cycle: Option<&str>, env: &dyn TypeEnv) -> Option<String> {
    match &e.k {
        ExprKind::Ref { h, .. } => Some(h.clone()),
        ExprKind::CRef { i, .. } => cycle.map(|c| format!("{c}.{i}")),
        ExprKind::BRef { name, .. } => Some(env.stored_hash(e).unwrap_or_else(|| format!("{IN_PATCH}{name}"))),
        _ => None,
    }
}

/// The definition that `e` names. `cycle` is the one whose code this is.
pub fn def_of(e: &Expr, cycle: Option<&str>, env: &dyn TypeEnv) -> Option<Arc<TermDef>> {
    match &e.k {
        ExprKind::CRef { .. } => env.term_def(&Expr::new(ExprKind::Ref { h: name_of(e, cycle, env)?, d: None })),
        _ => env.term_def(e),
    }
}

struct Reached<'a, K: 'static> {
    env: &'a dyn TypeEnv,
    memo: &'static LocalKey<RefCell<Memo<K>>>,
    found: Vec<Found>,
    /// Where in `found` each is, by name.
    number: HashMap<String, usize>,
    known: HashMap<String, K>,
    /// Those that were known from before and are still to be looked into. None: they never are.
    before: Option<Vec<Found>>,
    /// Whether there was the code of all of them.
    all_read: bool,
}

/// What every definition does that `code` reaches, by name. `does` works it out for one, from what
/// is known of the others so far. They may call each other, so each starts out unknown, and gets
/// more until there is nothing new.
pub fn reached<K: Clone + PartialEq>(
    code: &Expr,
    env: &dyn TypeEnv,
    memo: &'static LocalKey<RefCell<Memo<K>>>,
    does: &dyn Fn(&Found, &HashMap<String, K>) -> K,
) -> HashMap<String, K> {
    work_out(code, env, memo, does, Some(Vec::new()))
}

/// What the definitions do that `code` names, by name. This is the faster one, as it doesn't look
/// into those that are known from before. So what only those use is not in the answer.
pub fn named<K: Clone + PartialEq>(
    code: &Expr,
    env: &dyn TypeEnv,
    memo: &'static LocalKey<RefCell<Memo<K>>>,
    does: &dyn Fn(&Found, &HashMap<String, K>) -> K,
) -> HashMap<String, K> {
    work_out(code, env, memo, does, None)
}

fn work_out<K: Clone + PartialEq>(
    code: &Expr,
    env: &dyn TypeEnv,
    memo: &'static LocalKey<RefCell<Memo<K>>>,
    does: &dyn Fn(&Found, &HashMap<String, K>) -> K,
    before: Option<Vec<Found>>,
) -> HashMap<String, K> {
    const KNOWN_MAX: usize = 100_000;
    let mut r = Reached { env, memo, found: Vec::new(), number: HashMap::new(), known: HashMap::new(), before, all_read: true };
    r.visit(code, None, None);
    let mut next = 0;
    loop {
        if let Some(f) = r.before.as_mut().and_then(Vec::pop) {
            // Nothing has to be worked out again for it, so it is no user of what it names.
            r.visit(&f.def.body, f.cycle(), None);
        } else if let Some(f) = r.found.get(next) {
            let (def, cycle) = (f.def.clone(), f.cycle().map(String::from));
            r.visit(&def.body, cycle.as_deref(), Some(next));
            next += 1;
        } else {
            break;
        }
    }
    let Reached { found, mut known, all_read, .. } = r;
    // What was found last is used by what was found before, so it goes first.
    let mut due: BTreeSet<usize> = (0..found.len()).collect();
    while let Some(i) = due.pop_last() {
        let f = &found[i];
        let now = does(f, &known);
        if known.get(&f.name) != Some(&now) {
            known.insert(f.name.clone(), now);
            due.extend(&f.users);
        }
    }
    if all_read {
        // What uses a definition of the patch that may still change is not known for good.
        let mut open: Vec<bool> = found.iter().map(|f| in_patch(&f.name).is_some_and(|n| env.done(n).is_none())).collect();
        let mut next: Vec<usize> = (0..found.len()).filter(|i| open[*i]).collect();
        while let Some(i) = next.pop() {
            next.extend(found[i].users.iter().filter(|u| !std::mem::replace(&mut open[**u], true)));
        }
        memo.with_borrow_mut(|m| {
            m.trim(KNOWN_MAX);
            for (f, _) in found.iter().zip(open).filter(|(_, open)| !open) {
                let Some(does) = known.get(&f.name) else { continue };
                let kept = match in_patch(&f.name).and_then(|n| env.done(n)) {
                    Some(state) => {
                        if m.state != state {
                            m.patch.clear();
                            m.state = state;
                        }
                        &mut m.patch
                    }
                    None => &mut m.stored,
                };
                kept.insert(f.name.clone(), does.clone());
            }
        });
    }
    known
}

impl<K: Clone> Reached<'_, K> {
    /// What was found out about the definition before.
    fn remembered(&self, name: &str) -> Option<K> {
        self.memo.with_borrow(|m| match in_patch(name) {
            Some(n) => m.patch.get(name).filter(|_| self.env.done(n) == Some(m.state)).cloned(),
            None => m.stored.get(name).cloned(),
        })
    }

    /// Note every definition that this code of definition number `user` names.
    fn visit(&mut self, body: &Expr, cycle: Option<&str>, user: Option<usize>) {
        walk_expr(body, &mut |e| {
            let Some(name) = name_of(e, cycle, self.env) else { return };
            if self.known.contains_key(&name) {
                return;
            }
            let i = match self.number.get(&name) {
                Some(&i) => i,
                None => {
                    if let Some(does) = self.remembered(&name) {
                        self.known.insert(name.clone(), does);
                        if let Some(before) = &mut self.before {
                            before.extend(def_of(e, cycle, self.env).map(|def| Found { name, def, users: BTreeSet::new() }));
                        }
                        return;
                    }
                    let Some(def) = def_of(e, cycle, self.env) else {
                        // A table or an origin has no code.
                        self.all_read &= self.env.term_sig(e).is_ok();
                        return;
                    };
                    self.number.insert(name.clone(), self.found.len());
                    self.found.push(Found { name, def, users: BTreeSet::new() });
                    self.found.len() - 1
                }
            };
            self.found[i].users.extend(user);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::typecheck::TResult;
    use serde_json::Value;
    use shadow_core::ast::{Type, TypeDef};
    use std::cell::Cell;

    /// A patch of functions called `0`, `1` and so on, each with the numbers of those it calls.
    struct Patch {
        calls: Vec<Vec<usize>>,
        /// Those that may still change.
        open: Vec<usize>,
        state: u64,
    }

    fn function(i: &usize) -> Expr {
        Expr::new(ExprKind::BRef { name: i.to_string(), d: None })
    }

    impl TypeEnv for Patch {
        fn term_sig(&self, _: &Expr) -> TResult<Type> {
            Ok(Type::Unit)
        }
        fn type_def(&self, _: &str) -> Option<Arc<TypeDef>> {
            None
        }
        fn type_name(&self, h: &str) -> String {
            h.into()
        }
        fn term_def(&self, e: &Expr) -> Option<Arc<TermDef>> {
            let ExprKind::BRef { name, .. } = &e.k else { return None };
            let nothing = Box::new(Expr::new(ExprKind::Lit { v: Value::Null, raw: false }));
            let args = self.calls[name.parse::<usize>().ok()?].iter().map(function).collect();
            let body = Expr::new(ExprKind::Call { f: nothing, args, using: None, pipe: false });
            Some(Arc::new(TermDef { sig: Type::Unit, body, tparams: None, impl_: None, labels: None, spans: None }))
        }
        fn done(&self, name: &str) -> Option<u64> {
            (!self.open.contains(&name.parse().unwrap())).then_some(self.state)
        }
    }

    thread_local! {
        static USED: RefCell<Memo<BTreeSet<usize>>> = RefCell::default();
    }

    /// The functions that function `i` uses, itself or through others, and how often that was
    /// worked out for one of them.
    fn used(patch: &Patch, i: usize) -> (Vec<usize>, usize) {
        let worked = Cell::new(0);
        let name = |i: &usize| format!("{IN_PATCH}{i}");
        let known = reached(&function(&i), patch, &USED, &|f, known| {
            worked.set(worked.get() + 1);
            let calls = &patch.calls[in_patch(&f.name).unwrap().parse::<usize>().unwrap()];
            calls.iter().flat_map(|c| known.get(&name(c)).into_iter().flatten().chain([c])).copied().collect()
        });
        (known[&name(&i)].iter().copied().collect(), worked.get())
    }

    #[test]
    fn what_is_done_is_worked_out_once() {
        let mut patch = Patch { calls: (0..20).map(|i| (0..i).collect()).collect(), open: vec![], state: 1 };
        // Each is looked at when it is done, and those that it calls were before.
        for i in 0..20 {
            assert_eq!(used(&patch, i), ((0..i).collect(), 1));
        }
        assert_eq!(used(&patch, 19), ((0..19).collect(), 0));

        // One changes, which puts the patch in another state.
        patch.calls[5] = vec![];
        patch.state = 2;
        assert_eq!(used(&patch, 5), (vec![], 1));
        let (all, worked) = used(&patch, 7);
        assert!(all == [0, 1, 2, 3, 4, 5, 6] && worked >= 7, "{all:?}, {worked}");
        assert_eq!(used(&patch, 7).1, 0);
    }

    #[test]
    fn what_may_still_change_is_not_kept_and_neither_are_its_users() {
        let mut patch = Patch { calls: vec![vec![], vec![], vec![0, 1], vec![2], vec![]], open: vec![1], state: 10 };
        assert_eq!(used(&patch, 3), (vec![0, 1, 2], 4));
        assert_eq!(used(&patch, 3), (vec![0, 1, 2], 3));
        patch.calls[1] = vec![4];
        assert_eq!(used(&patch, 3), (vec![0, 1, 2, 4], 4));
        patch.open.clear();
        assert_eq!(used(&patch, 3), (vec![0, 1, 2, 4], 3));
        assert_eq!(used(&patch, 3), (vec![0, 1, 2, 4], 0));
    }

    #[test]
    fn what_is_known_from_before_leaves_nothing_out() {
        let patch = Patch { calls: vec![vec![1], vec![2, 3], vec![], vec![1, 4], vec![]], open: vec![], state: 15 };
        let names = |known: HashMap<String, BTreeSet<usize>>| known.into_keys().map(|n| in_patch(&n).unwrap().into()).collect::<BTreeSet<String>>();
        let nothing = |_: &Found, _: &HashMap<String, BTreeSet<usize>>| BTreeSet::new();
        let all = ["0", "1", "2", "3", "4"].map(String::from).into();
        for _ in 0..2 {
            assert_eq!(names(reached(&function(&0), &patch, &USED, &nothing)), all);
        }
        assert_eq!(names(named(&function(&0), &patch, &USED, &nothing)), ["0".into()].into());
    }

    #[test]
    fn functions_that_call_each_other_are_kept_together() {
        let mut patch = Patch { calls: vec![vec![1], vec![2], vec![0], vec![0]], open: vec![2], state: 20 };
        for _ in 0..2 {
            let (all, worked) = used(&patch, 3);
            assert!(all == [0, 1, 2] && worked > 3, "{all:?}, {worked}");
        }
        patch.open.clear();
        used(&patch, 3);
        assert_eq!(used(&patch, 0), (vec![0, 1, 2], 0));
        // The same names stand for other functions in another patch.
        let other = Patch { calls: vec![vec![1], vec![]], open: vec![], state: 21 };
        assert_eq!(used(&other, 0), (vec![1], 2));
        assert_eq!(used(&patch, 0).0, [0, 1, 2]);
    }
}
