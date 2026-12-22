//! What code does with the tables of a program and with its labelled data, for those who review it.
//!
//! A signature says `{Db<bookings>}` of code that reads bookings, and of code that deletes them
//! all. This looks at what the code calls, and says which tables it reads, which it writes, where
//! personal data goes that leaves the server, and what the code makes public and why.
//!
//! That is said of a definition with all that it reaches, as its effects are. Like those, it is
//! what the code may do: more than it does, never less. What a signature leaves out, because a
//! handler in the code answers it, is left out here too.

use crate::core::{by_hash, eff_base, eff_head, grant_covers, is_eff_param, is_local_eff, table_effects, walk_expr, walk_type};
use crate::labels::{self, Accepted, LabelContext, Labelled, Leaves, Source, StandsFor, add_labelled};
use crate::reach::{Found, Memo, reached};
use crate::typecheck::{TypeEnv, check_and_look};
use shadow_core::ast::{Expr, ExprKind, TermDef, Type};
use shadow_core::nested;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::rc::Rc;

/// What `Db.get` reads and `Db.put` writes, which is not a table.
pub const KEYS: &str = "Db.put";
/// Where `Files.save` and `Files.receive` put what was uploaded.
pub const FILES: &str = "Files.save";

#[derive(Clone, PartialEq, Debug, Default)]
pub struct Uses {
    /// Tables, as effects name them: `Db<bookings>`, or `Db` for any. And `KEYS`.
    pub reads: BTreeSet<String>,
    /// The same, and `FILES`.
    pub writes: BTreeSet<String>,
    pub leaves: BTreeSet<Leaves>,
    /// The labelled data that it gives back.
    pub gives: Labelled,
}

/// Whether a built-in function reads a table, and whether it writes one. None: it does neither.
pub fn table_use(name: &str) -> Option<(bool, bool)> {
    match name {
        "Table.get" | "Table.getMany" | "Table.keys" | "Table.rows" | "Table.count" | "Table.query" | "Table.queryCount" | "Db.read" => Some((true, false)),
        "Table.put" | "Table.insert" | "Table.delete" | "Table.swap" | "Db.write" => Some((false, true)),
        "Table.update" => Some((true, true)),
        _ => None,
    }
}

/// What reads or writes something that is not a table.
fn other_use(name: &str) -> Option<(&'static str, bool)> {
    match name {
        "Db.get" | "Db.keys" => Some((KEYS, false)),
        "Db.put" | "Db.delete" => Some((KEYS, true)),
        "Files.save" | "Files.receive" => Some((FILES, true)),
        _ => None,
    }
}

/// What each stored definition does that `code` reaches, by hash. The code of all of them has to
/// be loaded.
pub fn uses(code: &Expr, env: &dyn TypeEnv) -> HashMap<String, Uses> {
    thread_local! {
        static USES: RefCell<Memo<Uses>> = RefCell::default();
    }
    const KEPT_MAX: usize = 20_000;
    let own: RefCell<HashMap<String, Rc<Own>>> = RefCell::default();
    let does = |f: &Found, known: &HashMap<String, Uses>| {
        let had = own.borrow().get(f.name()).cloned();
        let own = had.unwrap_or_else(|| {
            let new = Rc::new(Own::of(f.name(), &f.def, env));
            own.borrow_mut().insert(f.name().to_string(), new.clone());
            new
        });
        own.with(known)
    };
    USES.with_borrow_mut(|u| u.trim(KEPT_MAX));
    nested::on_stack(nested::MAX_NESTING, || reached(code, env, &USES, &does))
}

/// What the code of one definition does itself, and what it uses.
#[derive(Default)]
struct Own {
    uses: Uses,
    /// The definitions that it names, with what each effect parameter of those stands for there.
    names: Vec<(String, BTreeMap<String, Vec<String>>)>,
    /// All the effects in its signature, and in the types that it names.
    may: Vec<String>,
}

impl Own {
    fn of(hash: &str, def: &TermDef, env: &dyn TypeEnv) -> Own {
        let d = by_hash(hash, def);
        let may = effects_in(&d.sig, env);
        let mut own = None;
        if needs_types(&d, env) {
            // It was accepted once. If it isn't any more, its types may be known all the same.
            _ = check_and_look(hash, &d, false, &Accepted::stored(hash, &d, env), &mut |cx| own = Some(Own::typed(&d, cx, &may)));
            own.get_or_insert_with(|| Own::untyped(&d, &may));
        }
        let own = own.unwrap_or_else(|| Own::names(&d, &|_| vec![]));
        Own { may, ..own }
    }

    fn names(d: &TermDef, stands_for: &dyn Fn(&Expr) -> StandsFor) -> Own {
        let mut own = Own::default();
        walk_expr(&d.body, &mut |e| {
            if let ExprKind::Ref { h, .. } = &e.k {
                own.names.push((h.clone(), stands_for(e).into_iter().collect()));
            }
        });
        own
    }

    fn typed(d: &TermDef, cx: &LabelContext, may: &[String]) -> Own {
        let mut own = Own::names(d, cx.stands_for);
        own.builtins(d, &|e| {
            let of = match (cx.type_of)(e) {
                Some(Type::Fn { params, .. }) => params.first().and_then(table_effects),
                _ => None,
            };
            of.unwrap_or_else(|| any(may))
        });
        (own.uses.leaves, own.uses.gives) = labels::leaving(d, cx);
        own
    }

    /// Code whose types can't be found any more may do all that its signature says.
    fn untyped(d: &TermDef, may: &[String]) -> Own {
        let mut own = Own::names(d, &|_| vec![]);
        own.builtins(d, &|_| any(may));
        own
    }

    /// Add what the built-in functions in the code do. `tables` says of one which tables it is for.
    fn builtins(&mut self, d: &TermDef, tables: &dyn Fn(&Expr) -> Vec<String>) {
        walk_expr(&d.body, &mut |e| {
            let ExprKind::Builtin { name, .. } = &e.k else { return };
            let ((reads, writes), what) = match (table_use(name), other_use(name)) {
                (Some(does), _) => (does, tables(e)),
                (_, Some((what, writes))) => ((!writes, writes), vec![what.to_string()]),
                _ => return,
            };
            if reads {
                self.uses.reads.extend(what.iter().cloned());
            }
            if writes {
                self.uses.writes.extend(what);
            }
        });
    }

    /// What it does with all that it reaches, given what is known of that so far.
    fn with(&self, known: &HashMap<String, Uses>) -> Uses {
        let mut all = Uses { reads: self.uses.reads.clone(), writes: self.uses.writes.clone(), ..Uses::default() };
        let given = |what: &Source, label| match what {
            Source::Of(h) => known.get(&**h).map(|k| k.gives.clone()).unwrap_or_default(),
            _ => [(what.clone(), label)].into(),
        };
        for l in &self.uses.leaves {
            match &l.what {
                Some(what) => all.leaves.extend(given(what, l.label).into_iter().map(|(what, label)| Leaves { label, what: Some(what), to: l.to.clone() })),
                None => _ = all.leaves.insert(l.clone()),
            }
        }
        for (what, label) in &self.uses.gives {
            add_labelled(&mut all.gives, given(what, *label));
        }
        for (name, stands_for) in &self.names {
            let Some(k) = known.get(name) else { continue };
            let here = |e: &String| match stands_for.get(e) {
                Some(is) => is.clone(),
                // Nothing says which tables those are.
                None if is_eff_param(e) => self.may.clone(),
                None => vec![e.clone()],
            };
            all.reads.extend(k.reads.iter().flat_map(here));
            all.writes.extend(k.writes.iter().flat_map(here));
            all.leaves.extend(k.leaves.iter().cloned());
        }
        let may = |e: &String| match &**e {
            KEYS | FILES => self.may.iter().any(|m| m == "Db"),
            e if is_eff_param(e) => self.may.iter().any(|m| m == e),
            e => eff_base(e) == "Db" && grant_covers(&self.may, e),
        };
        all.reads.retain(may);
        all.writes.retain(may);
        all
    }
}

/// The tables that some code may use, if nothing says which, given the effects that it may have.
fn any(may: &[String]) -> Vec<String> {
    if may.iter().any(|e| e == "Db") { vec!["Db".into()] } else { may.to_vec() }
}

/// Whether the types in it say more of what it does than the names in it.
fn needs_types(d: &TermDef, env: &dyn TypeEnv) -> bool {
    let mut needs = false;
    walk_expr(&d.body, &mut |e| {
        needs = needs
            || match &e.k {
                ExprKind::Builtin { name, .. } => table_use(name).is_some() || other_use(name).is_some() || labels::makes_public(name),
                ExprKind::Ref { .. } => env.term_def(e).is_some_and(|d| d.tparams.iter().flatten().any(|p| p.eff)),
                _ => false,
            }
    });
    needs || labels::matter(d, env)
}

/// Every effect in a type: of the function itself, of those that it takes and gives back, and of
/// the tables in it. Also of the functions in the types it names, as in a record of them, in what
/// an operation of its effects takes or gives, or in a trait: an impl has the type of its trait.
fn effects_in(t: &Type, env: &dyn TypeEnv) -> Vec<String> {
    let mut all = BTreeSet::new();
    let mut found = BTreeSet::new();
    let mut due = vec![];
    let mut look = |t: &Type, inside: bool, due: &mut Vec<String>| {
        walk_type(t, &mut |t| {
            if let Type::Named { h, .. } = t {
                due.push(h.clone());
            }
            let eff = match t {
                Type::Fn { eff, .. } => eff.clone(),
                t => table_effects(t).unwrap_or_default(),
            };
            due.extend(eff.iter().filter(|e| is_local_eff(e)).map(|e| eff_head(e)));
            // The effect parameters of a type are its own. What they stand for is where it is used.
            all.extend(eff.into_iter().filter(|e| !(inside && is_eff_param(e))));
        });
    };
    look(t, false, &mut due);
    while let Some(h) = due.pop() {
        if let Some(d) = Some(&h).filter(|h| found.insert(h.to_string())).and_then(|h| env.type_def(h)) {
            let fields = d.record.iter().flatten().map(|(_, t)| t);
            fields.chain(d.variants.iter().flatten().flat_map(|(_, ts)| ts)).chain(&d.signal).for_each(|t| look(t, true, &mut due));
        }
    }
    all.into_iter().collect()
}
