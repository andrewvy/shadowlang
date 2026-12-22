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

/// What is known of stored definitions, by hash: a hash fixes the code, and all that it reaches.
pub type Memo<K> = LocalKey<RefCell<HashMap<String, K>>>;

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

    fn stored(&self) -> bool {
        !self.name.starts_with(IN_PATCH)
    }

    /// The hash of the cycle that it is part of.
    pub fn cycle(&self) -> Option<&str> {
        self.name.rsplit_once('.').filter(|_| self.stored()).map(|(c, _)| c)
    }
}

/// What the name of a definition starts with that has no hash yet. No hash does.
const IN_PATCH: &str = "in patch ";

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
    memo: &'static Memo<K>,
    found: Vec<Found>,
    /// Where in `found` each is, by name.
    number: HashMap<String, usize>,
    known: HashMap<String, K>,
    /// Whether there was the code of all of them.
    all_read: bool,
}

/// What every definition does that `code` reaches, by name. `does` works it out for one, from what
/// is known of the others so far. They may call each other, so each starts out unknown, and gets
/// more until there is nothing new.
pub fn reached<K: Clone + PartialEq>(
    code: &Expr,
    env: &dyn TypeEnv,
    memo: &'static Memo<K>,
    does: &dyn Fn(&Found, &HashMap<String, K>) -> K,
) -> HashMap<String, K> {
    const KNOWN_MAX: usize = 100_000;
    let mut r = Reached { env, memo, found: Vec::new(), number: HashMap::new(), known: HashMap::new(), all_read: true };
    r.visit(code, None, None);
    let mut next = 0;
    while next < r.found.len() {
        let (def, cycle) = (r.found[next].def.clone(), r.found[next].cycle().map(String::from));
        r.visit(&def.body, cycle.as_deref(), Some(next));
        next += 1;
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
        memo.with(|k| {
            let mut k = k.borrow_mut();
            if k.len() >= KNOWN_MAX {
                k.clear();
            }
            k.extend(found.iter().filter(|f| f.stored()).filter_map(|f| Some((f.name.clone(), known.get(&f.name)?.clone()))));
        });
    }
    known
}

impl<K: Clone> Reached<'_, K> {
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
                    if let Some(does) = self.memo.with(|k| k.borrow().get(&name).cloned()) {
                        self.known.insert(name, does);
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
