//! The rules above a table, `#[db.unique(.number)]`, in an edit. They are code: they are checked
//! as a function that gives them, move with what they call as a function does, and are a part of
//! the table's hash.
//!
//! A table that they name is different. It is stored by the name it was made with, as an effect
//! says it: two tables may point at each other, and one that changes leaves the other as it is.

use crate::index::Info;
use crate::names::{Naming, Refs, TableNames};
use crate::{CbResult, Codebase, Kind, NsMap, err_with, libs_of, obj};
use serde_json::json;
use shadow_core::ast::{Def, ExprKind, TermDef};
use shadow_core::error::DiagParts;
use shadow_lang::core::{direct_deps, map_expr, rules_term, tables_in_rules};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

/// `d` with each table that is named as it was made (`ExprKind::Table`) by what `name` calls it.
pub(crate) fn tables_by_name(mut d: TermDef, name: &dyn Fn(&str) -> Option<String>) -> TermDef {
    d.body = map_expr(d.body, &mut |e| match &e.k {
        ExprKind::Table { name: made } => match name(made) {
            Some(name) => e.keep(ExprKind::BRef { name, d: None }),
            None => e,
        },
        _ => e,
    });
    d
}

/// The tables that some code uses, by the names they were made with.
#[derive(Debug, Default, PartialEq)]
pub struct TablesUsed {
    /// Each with its hash. It has two if two parts of the code use two versions of it.
    pub tables: BTreeMap<String, BTreeSet<String>>,
    /// The tables that a rule names and that are nowhere to be found, each with the table that
    /// has the rule.
    pub gone: Vec<(String, String)>,
}

impl Codebase {
    /// The code of a definition: that of a function or a test, or the rules of a table.
    pub(crate) fn code(&self, h: &str) -> Option<Arc<TermDef>> {
        match &*self.try_def(h)? {
            Def::Table(t) => rules_term(t).map(Arc::new),
            d => d.as_term().cloned(),
        }
    }

    /// What code that can be derived again refers to: a function or a test, or the rules of a table.
    pub(crate) fn info_of_code(&self, h: &str) -> Option<Arc<Info>> {
        let info = self.info(h)?;
        match info.kind {
            Kind::Table => Some(Info::of(&Def::Fn(self.code(h)?)).into()),
            kind => kind.is_term().then_some(info),
        }
    }

    /// The functions that the rules of a table call, and the impls they go by. What else a table
    /// refers to, the functions of its migrations, stays as it is when their names move on.
    pub(crate) fn called_by_rules(&self, h: &str) -> BTreeSet<String> {
        match self.try_def(h).as_deref() {
            Some(Def::Table(t)) => rules_term(t).map(|r| direct_deps(&Def::Fn(r.into())).0).unwrap_or_default(),
            _ => BTreeSet::new(),
        }
    }

    /// The tables among `code` (what code in `ns` reaches), and those that a rule of one of them
    /// names: `ns` has them, or a library that it pins keeps them. All of it has to be loaded.
    pub fn tables_used<'a>(&self, ns: &NsMap, code: impl IntoIterator<Item = &'a String>) -> TablesUsed {
        let (names, pins) = (TableNames::new(self, ns), libs_of(ns, self));
        let named = |made: &str| {
            let here = names.of(made).iter().find_map(|n| ns.get(n));
            here.or_else(|| pins.values().find_map(|p| p.tables.as_ref()?.get(made))).cloned()
        };
        let mut out = TablesUsed::default();
        let mut next: Vec<String> = code.into_iter().cloned().collect();
        while let Some(h) = next.pop() {
            let d = self.try_def(&h);
            let Some(Def::Table(t)) = d.as_deref() else { continue };
            if !out.tables.entry(t.name.clone()).or_default().insert(h) {
                continue;
            }
            for made in tables_in_rules(t).into_iter().filter(|made| **made != t.name) {
                match named(made) {
                    Some(h) => next.push(h),
                    None => out.gone.push((t.name.clone(), made.clone())),
                }
            }
        }
        out.gone.sort();
        out
    }

    /// The other tables that the rules of the table `h` name, by what they are called now.
    pub(crate) fn tables_named<'a>(&self, naming: &Naming<'a>, h: &str) -> Vec<(&'a str, &'a str)> {
        let d = self.try_def(h);
        let Some(Def::Table(t)) = d.as_deref() else { return vec![] };
        let now = |made: &String| naming.ns.get_key_value(naming.tables(self).of(made).first()?);
        tables_in_rules(t).into_iter().filter(|made| **made != t.name).filter_map(now).map(|(n, h)| (n.as_str(), h.as_str())).collect()
    }

    /// Those of `tables` (stored tables) that a rule of the table `h` names.
    pub(crate) fn named_by_rules<'a>(&self, h: &str, tables: impl Iterator<Item = &'a String>) -> Vec<String> {
        let d = self.try_def(h);
        let Some(Def::Table(t)) = d.as_deref().filter(|d| matches!(d, Def::Table(t) if !t.rules.is_empty())) else { return vec![] };
        let named = tables_in_rules(t);
        let is_named = |h: &&String| matches!(self.try_def(h).as_deref(), Some(Def::Table(t)) if named.contains(&t.name));
        tables.filter(is_named).cloned().collect()
    }

    /// Do the rules of `h` name another table?
    pub(crate) fn points_at_others(&self, h: &str) -> bool {
        matches!(self.try_def(h).as_deref(), Some(Def::Table(t)) if tables_in_rules(t).into_iter().any(|made| *made != t.name))
    }

    /// Read the tables that changes took away, if a rule may name one of them.
    pub(crate) async fn load_named_by_rules(&mut self, ns: &NsMap, refs: &Refs<'_>) -> CbResult<()> {
        if ns.values().any(|h| self.points_at_others(h)) {
            let gone: Vec<&str> = refs.gone(ns).map(|(_, h)| h).filter(|h| self.kind_of(h).is_none_or(|k| k == Kind::Table)).collect();
            self.load_shallow(gone).await?;
        }
        Ok(())
    }

    /// A table that a rule of `n`, stored as `h`, names and that changes took away: what it was
    /// called, and its hash then.
    pub(crate) fn gone_from_rules(&self, refs: &Refs, after: &Naming, n: &str, h: &str) -> Option<(String, String)> {
        let d = self.try_def(h);
        let Some(Def::Table(t)) = d.as_deref() else { return None };
        let here = |made: &&String| after.tables(self).of(made).iter().any(|n| after.ns.contains_key(n));
        tables_in_rules(t).into_iter().filter(|made| !here(made)).find_map(|made| {
            let was = refs.table(self, made);
            let had = refs.came(n).then(|| (made.clone(), String::new()));
            was.map(|(n, h)| (n.to_string(), h.to_string())).or(had)
        })
    }

    /// Refuse to take away a table that a rule names, other than by its deletion.
    pub(crate) fn check_named_by_rules(&self, before: &NsMap, ns: &NsMap) -> CbResult<()> {
        let own = ns.iter().filter(|(n, h)| self.kind_of(h) == Some(Kind::Table) && !self.is_pinned(ns, n));
        let mut names = None;
        for (n, h) in own {
            let d = self.def(h);
            let Def::Table(t) = &*d else { continue };
            for made in tables_in_rules(t) {
                let (was, is) = names.get_or_insert_with(|| (TableNames::new(self, before), TableNames::new(self, ns)));
                if let Some(gone) = was.of(made).first().filter(|_| is.of(made).is_empty()) {
                    return Err(err_with(
                        "dangling",
                        format!("`{gone}` is no table any more, but a rule of `{n}` names it"),
                        obj(&[("dependents", json!([format!("{n} uses `{gone}`")]))]),
                        DiagParts::default().label("change the rule, or delete the table, in the same edit"),
                    ));
                }
            }
        }
        Ok(())
    }
}
