//! Who is to blame for an error, where the code itself is fine: something that it uses stays on an
//! older version. Whoever reads the error has to know which, since that is what they can change.

use super::{Around, Batch, Reverted, about_labels};
use crate::behind::{Followed, uses_gone};
use crate::env::Pend;
use crate::{Kind, obj};
use indexmap::{IndexMap, IndexSet};
use serde_json::{Value, json};
use shadow_core::ast::{Def, Expr, ExprKind, TermDef, Type};
use shadow_core::error::{DiagParts, Help, Label, ShadowError, Span};
use shadow_lang::core::{children, is_builtin_typedef, walk_expr, walk_term_types, walk_type};
use shadow_lang::typecheck::{TResult, TypeEnv, tick};

/// Why a definition doesn't check.
pub(super) enum Cause {
    /// This is wrong with it.
    Own(Box<ShadowError>),
    /// Nothing, but these have to follow first.
    Waits(Vec<String>),
}

impl Cause {
    pub(super) fn in_a_line(&self) -> String {
        match self {
            Cause::Own(e) => e.in_a_line(None),
            Cause::Waits(on) => follows_first(on),
        }
    }
}

impl Batch {
    /// The error of new code that fits the rest of the edit, but not the old version of something
    /// it calls: `e` says how, and this which.
    pub(super) fn blame(&mut self, cx: &Around, n: &str, e: Box<ShadowError>) -> Box<ShadowError> {
        if about_labels(&e) || e.id.as_deref() == Some("S0507") {
            return e;
        }
        let d = self.pending[n].d.clone();
        let at = places(&d.body);
        let used: Vec<&Reverted> = self.reverted.iter().filter(|r| at.contains_key(r.name.as_str())).collect();
        let moved: Vec<&Reverted> = used.iter().copied().filter(|r| r.moved).collect();
        let old = if moved.is_empty() { used } else { moved };
        if !old.is_empty() {
            return self.stays_behind(cx, n, old.iter().map(|r| (r.name.as_str(), at[r.name.as_str()])).collect());
        }
        let waits = match self.cause(cx, n, e) {
            Cause::Own(e) => return self.with_old_types(cx, &d, e),
            Cause::Waits(waits) => waits,
        };
        waits.iter().for_each(|w| self.look_into(cx, w));
        self.stays_behind(cx, n, waits.iter().map(|w| (w.as_str(), at.get(w.as_str()).copied().flatten())).collect())
    }

    /// Why the definition `n` fails with `e`. It may be the fault of what it uses: something that is
    /// on an older version of a type, while `n` would check once that has followed to the one of now.
    pub(super) fn cause(&mut self, cx: &Around, n: &str, e: Box<ShadowError>) -> Cause {
        if about_labels(&e) || cx.versions().newer.is_empty() && !two_versions(&e) {
            return Cause::Own(e);
        }
        let d = self.pending[n].d.clone();
        // One that stays may be in the batch too, for something else that moved.
        let on_now = |u: &str| match cx.followed(u) {
            Some(Followed::Term(d)) => cx.edited.contains(u) || self.pending.get(u).is_some_and(|p| p.d.sig == d.sig),
            _ => self.tables.contains_key(u),
        };
        let used = places(&d.body).into_keys().filter(|u| !on_now(u));
        let mut older: Vec<(String, Followed)> = used.filter_map(|u| Some((u.to_string(), cx.followed(u)?))).collect();
        if older.is_empty() && !two_versions(&e) {
            return Cause::Own(e);
        }
        if let Err(own) = self.check_with(cx, n, &older) {
            if two_versions(&own) {
                // It takes a type that has the older of the two.
                let on = self.met_on_older(cx, &d);
                if !on.is_empty() {
                    return Cause::Waits(on.into_iter().map(|(name, _)| name).collect());
                }
                if let Some(gone) = self.gone_on_older(cx, n) {
                    return Cause::Own(Box::new(ShadowError::simple("type", uses_gone(&gone))));
                }
                let left = self.left_on_older(cx, n);
                if !left.is_empty() {
                    return Cause::Waits(left);
                }
            }
            return Cause::Own(if two_versions(&e) { own } else { e });
        }
        // Without those that make no difference.
        let mut i = 0;
        while older.len() > 1 && i < older.len() {
            let one = older.remove(i);
            if self.check_with(cx, n, &older).is_err() {
                older.insert(i, one);
                i += 1;
            }
        }
        Cause::Waits(older.into_iter().map(|(name, _)| name).collect())
    }

    /// Check `n` as if these others had followed.
    fn check_with(&mut self, cx: &Around, n: &str, others: &[(String, Followed)]) -> TResult<()> {
        let (terms, tables) = (self.pending.len(), self.tables.len());
        let mut were: Vec<(String, Pend)> = vec![];
        for (name, f) in others {
            match f {
                Followed::Term(d) => were.extend(self.pending.insert(name.clone(), Pend::new(TermDef::clone(d), false)).map(|was| (name.clone(), was))),
                Followed::Table(t) => drop(self.tables.insert(name.clone(), t.clone())),
            }
        }
        let r = self.check_one(cx, n);
        self.pending.truncate(terms);
        self.tables.truncate(tables);
        self.pending.extend(were);
        r.map(|_| ())
    }

    /// Find out why `n`, which an earlier edit left on an older version of something, still doesn't
    /// follow, and those that it waits for.
    fn look_into(&mut self, cx: &Around, n: &str) {
        if self.reverted.iter().chain(&self.earlier).any(|r| r.name == n) {
            return;
        }
        let Some(Followed::Term(d)) = cx.followed(n) else { return };
        let test = cx.cb.kind_of(&cx.ns[n]) == Some(Kind::Test);
        let was = self.pending.insert(n.to_string(), Pend::new(*d, test));
        let cause = self.check_one(cx, n).err().map(|e| self.cause(cx, n, e));
        match was {
            Some(was) => drop(self.pending.insert(n.to_string(), was)),
            None => drop(self.pending.shift_remove(n)),
        }
        let Some(cause) = cause else { return };
        let r = Reverted::new(n, &cx.ns[n], cause, true);
        let waits = r.waits.clone();
        self.earlier.push(r);
        waits.iter().for_each(|w| self.look_into(cx, w));
    }

    /// The error `e` of new code, which says as well what became of a type that stays on its old
    /// version, where the code has values of it: its own types or those of what it calls say so.
    fn with_old_types(&self, cx: &Around, d: &TermDef, mut e: Box<ShadowError>) -> Box<ShadowError> {
        let met = self.types_met(cx, d);
        let mut stays = |name: &str, note: String| {
            e.notes.push(note);
            e.help.push(Help::msg(format!("change {} in the same edit", tick(name))));
        };
        for r in self.reverted.iter().filter(|r| met.contains(&r.hash)) {
            stays(&r.name, format!("{} stays on its old version: {}", tick(&r.name), r.why));
        }
        for (name, older) in self.met_on_older(cx, d).iter().filter(|(name, _)| self.reverted.iter().all(|r| r.name != *name)) {
            stays(name, format!("{} is for an older version of {}", tick(name), listed(older)));
        }
        e
    }

    /// Of the types that `d` meets ([`Batch::types_met`]), those that are on older versions of others,
    /// each with the names of these.
    fn met_on_older(&self, cx: &Around, d: &TermDef) -> Vec<(String, IndexSet<String>)> {
        let named = |h: &String| cx.ns.iter().find(|(_, x)| *x == h).map(|(name, _)| name.clone());
        let on_older = |h: &String| Some((named(h)?, older_types_in(cx, h))).filter(|(_, older)| !older.is_empty());
        self.types_met(cx, d).iter().filter_map(on_older).collect()
    }

    /// What the dependent `n` uses that has no name any more, and takes or gives a type that has none:
    /// nothing makes that follow.
    fn gone_on_older(&self, cx: &Around, n: &str) -> Option<String> {
        let here = |w: &String| !cx.refs.leaves(w) && (cx.ns.contains_key(w) || self.pending.contains_key(w) || self.tables.contains_key(w));
        let unnamed = |t: &String| !is_builtin_typedef(t) && cx.ns.values().all(|h| h != t);
        let used = cx.cb.refers_to(cx.ns.get(n)?);
        let older = used.iter().filter(|x| types_in(cx, x).iter().any(unnamed));
        older.flat_map(|x| cx.refs.called(n, x)).flatten().find(|w| !here(w))
    }

    /// What the dependent `n` uses an earlier version of, one that takes or gives an older version of
    /// a type, where the one of now does so too: `n` can't follow it before it has followed the type.
    fn left_on_older(&self, cx: &Around, n: &str) -> Vec<String> {
        let on_older = |h: &String| !older_types_in(cx, h).is_empty();
        let used = cx.ns.get(n).into_iter().flat_map(|h| cx.cb.refers_to(h)).filter(on_older);
        let names = used.flat_map(|x| cx.refs.called(n, &x).iter().flatten().map(|w| (w.to_string(), x.clone())).collect::<Vec<_>>());
        let left: IndexSet<String> = names.filter(|(w, x)| cx.ns.get(w).is_some_and(|now| now != x && on_older(now))).map(|(w, _)| w).collect();
        left.into_iter().collect()
    }

    /// The types that the code `d` names, and those that what it calls takes and gives.
    fn types_met(&self, cx: &Around, d: &TermDef) -> IndexSet<String> {
        let mut out = IndexSet::new();
        let mut look = |t: &Type| {
            if let Type::Named { h, .. } = t {
                out.insert(h.clone());
            }
        };
        walk_term_types(d, &mut look);
        let env = self.env(cx);
        walk_expr(&d.body, &mut |e| {
            if let Ok(sig) = env.term_sig(e) {
                walk_type(&sig, &mut look);
            }
        });
        out
    }

    /// The error of new code that uses definitions that stay on their old versions (S0507).
    pub(super) fn stays_behind(&self, cx: &Around, n: &str, old: Vec<(&str, Option<Span>)>) -> Box<ShadowError> {
        let now = |o: &str| self.reverted.iter().find(|r| r.name == o);
        let of = |o: &str| now(o).or_else(|| self.earlier.iter().find(|r| r.name == o));
        let stays = match (old.len(), old.iter().any(|(o, _)| now(o).is_some())) {
            (1, true) => "stays on its old version",
            (1, false) => "is still on its old version",
            (_, true) => "stay on their old versions",
            (_, false) => "are still on their old versions",
        };
        let label = |o: &str| match cx.ns.get(o).map(|h| older_types_in(cx, h)).unwrap_or_default() {
            types if now(o).is_none() && !types.is_empty() => format!("{} is for an older version of {}", tick(o), listed(types)),
            _ => format!("{} is the one from before this edit", tick(o)),
        };
        // Those that only wait for others follow by themselves.
        let mut change: IndexSet<&str> = old.iter().map(|(o, _)| *o).collect();
        let mut i = 0;
        while let Some(o) = change.get_index(i).copied() {
            change.extend(of(o).into_iter().flat_map(|r| &r.waits).map(String::as_str));
            i += 1;
        }
        let why = |o: &str| match (now(o), of(o)) {
            (Some(r), _) => Some(format!("{} does not check with the rest of this edit: {}", tick(o), r.why)),
            (_, Some(r)) => Some(format!("{} does not check with what it uses by now: {}", tick(o), r.why)),
            // Its label says all there is.
            _ => old.iter().all(|(x, at)| *x != o || at.is_none()).then(|| label(o)),
        };
        let notes = change.iter().filter_map(|o| why(o)).collect();
        change.retain(|o| of(o).is_none_or(|r| r.waits.is_empty()));
        let help = format!("change {} in the same edit, or save {} after {}", listed(&change), tick(n), if change.len() == 1 { "it" } else { "them" });
        let parts = DiagParts { span: old[0].1, ..Default::default() }
            .id("S0507")
            .label(label(old[0].0))
            .labels(old[1..].iter().filter_map(|(o, at)| Some(Label { span: (*at)?, message: label(o) })).collect())
            .notes(notes)
            .help(vec![Help::msg(help)]);
        let names: Vec<&str> = old.iter().map(|(o, _)| *o).collect();
        let detail = obj(&[("def", json!(n)), ("uses", json!(names))]);
        Box::new(ShadowError::new("check", format!("{} uses {}, which {stays}", tick(n), listed(&names)), None, detail, parts))
    }
}

/// The names of the types that the definition `h` takes or gives an older version of, or is made of.
fn older_types_in(cx: &Around, h: &str) -> IndexSet<String> {
    let name = |now: &str| cx.ns.iter().find(|(_, x)| *x == now).map(|(name, _)| name.clone());
    types_in(cx, h).iter().filter_map(|x| name(cx.versions().newer.get(x)?)).collect()
}

/// The types that the definition `h` takes or gives, or is made of.
fn types_in(cx: &Around, h: &str) -> IndexSet<String> {
    let mut met = IndexSet::new();
    let mut look = |t: &Type| {
        if let Type::Named { h, .. } = t {
            met.insert(h.clone());
        }
    };
    match cx.cb.try_def(h).as_deref() {
        Some(Def::Table(t)) => [&t.key, &t.row].into_iter().for_each(|t| walk_type(t, &mut look)),
        Some(Def::Fn(t) | Def::Test(t)) => walk_type(&t.sig, &mut look),
        Some(Def::Type(_)) => met.extend(cx.cb.info(h).into_iter().flat_map(|i| i.deps.clone())),
        _ => {}
    }
    met
}

/// Is `e` about two types that read the same? They are two versions of one.
fn two_versions(e: &ShadowError) -> bool {
    let shown = |k: &str| e.detail.get(k).and_then(Value::as_str);
    shown("expected").is_some() && shown("expected") == shown("found")
}

/// The names that `e` refers to, each with its first place. An impl the checker picked has no place
/// of its own: it gets that of the expression that needs it.
fn places(e: &Expr) -> IndexMap<&str, Option<Span>> {
    fn go<'e>(e: &'e Expr, at: Option<Span>, out: &mut IndexMap<&'e str, Option<Span>>) {
        let at = e.span.as_ref().map(|s| s.span()).or(at);
        if let ExprKind::BRef { name, .. } = &e.k {
            out.entry(name).or_insert(at);
        }
        children(e).into_iter().for_each(|c| go(c, at, out));
    }
    let mut out = IndexMap::new();
    go(e, None, &mut out);
    out
}

/// Why something waits for these.
pub(crate) fn follows_first(names: &[String]) -> String {
    format!("it uses {}, which {} to follow first", listed(names), if names.len() == 1 { "has" } else { "have" })
}

pub(super) fn listed<S: AsRef<str>>(names: impl IntoIterator<Item = S>) -> String {
    names.into_iter().map(|n| tick(n.as_ref())).collect::<Vec<_>>().join(" and ")
}
