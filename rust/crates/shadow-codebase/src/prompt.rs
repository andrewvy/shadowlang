//! Code that is run without being a definition of its own: an expression that somebody typed. What
//! was typed before it and has a name comes in as its parameters, so nothing is run twice.
//!
//! It says neither its type nor its effects, so both are found first. Then it is checked as a
//! function that declares them, by the same rules as any other.

use crate::{CbResult, Codebase, Env, EnvBase, Naming, NsMap, Pending, PendingTables};
use shadow_core::ast::{Def, Expr, ExprKind, Label, Param, TParam, TermDef, TermLabels, Type};
use shadow_lang::core::{map_expr, walk_type};
use shadow_lang::print::{print_effect, print_type};
use shadow_lang::resolve::Resolver;
use shadow_lang::surface::{Import, SExpr};
use shadow_lang::typecheck::{check_term, infer_result};

/// What messages call the code.
const THIS: &str = "this code";

/// The namespace that code is typed in, with what is worked out from it once.
pub struct Place {
    pub ns: NsMap,
    base: EnvBase,
    lookups: crate::env::Lookups,
}

/// A value that has a name, and so can be used by what is typed after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Named {
    pub name: String,
    pub ty: Type,
    pub label: Label,
}

/// Code that was typed, and is right.
#[derive(Debug, Clone)]
pub struct Checked {
    pub ty: Type,
    /// How sensitive what it gives is.
    pub label: Label,
    pub effects: Vec<String>,
    /// A function of the values it was given.
    pub def: TermDef,
}

impl Checked {
    /// Whether nothing says what a part of its type is, as in `[]`.
    pub fn is_open(&self) -> bool {
        self.def.tparams.is_some()
    }

    /// Its type as code in `ns` writes it.
    pub fn shown(&self, cb: &Codebase, naming: &Naming) -> String {
        let vars: Vec<String> = self.def.tparams.iter().flatten().map(|p| p.n.clone()).collect();
        let t = print_type(&self.ty, &naming.of(cb, ""), None, &vars);
        match self.label {
            Label::Public => t,
            l => format!("{t}@{l:?}"),
        }
    }

    /// The effects as code writes them.
    pub fn performs(&self, cb: &Codebase, naming: &Naming) -> Vec<String> {
        self.effects.iter().map(|e| print_effect(e, &[], Some(&naming.of(cb, "")))).collect()
    }
}

impl Codebase {
    /// Load what it takes to check code that is typed in `ns`.
    pub async fn place(&mut self, ns: NsMap) -> CbResult<Place> {
        self.load_for_checks(&ns).await?;
        Ok(Place { base: EnvBase::new(self, &ns), lookups: crate::env::Lookups::settled(), ns })
    }

    /// Check `e`, which is typed in `place` under these `use` lines and may name `given`. `source`
    /// is the text that its places are in.
    pub async fn check_typed(&mut self, place: &Place, imports: &[Import], given: &[Named], e: &SExpr, source: &str) -> CbResult<Checked> {
        let first = self.check_once(place, imports, given, e, source).await;
        let unread = self.unread.get_mut().map(std::mem::take).unwrap_or_default();
        if first.is_ok() || unread.is_empty() || self.load_shallow(unread).await.is_err() {
            return first;
        }
        self.check_once(place, imports, given, e, source).await
    }

    async fn check_once(&mut self, place: &Place, imports: &[Import], given: &[Named], e: &SExpr, source: &str) -> CbResult<Checked> {
        let mut d = {
            let ctx = crate::env::Ctx {
                cb: self,
                ns: &place.ns,
                batch_terms: &Default::default(),
                batch_types: &Default::default(),
                batch_tables: &Default::default(),
                declared: &Default::default(),
                imports,
                lookups: &place.lookups,
            };
            let scope: Vec<String> = given.iter().map(|g| g.name.clone()).collect();
            of_given(given, Resolver::new(&ctx).expr(e, &scope)?)
        };
        self.load_callees(&place.ns, [&d]).await?;
        let (pending, tables) = (Pending::default(), PendingTables::default());
        let done = crate::env::Done::default();
        macro_rules! env {
            () => {
                Env::with_base(self, &place.ns, &pending, &tables, &place.base).checking(&done, Some(source))
            };
        }
        let (ty, effects) = infer_result(THIS, &d, &env!())?;
        d.sig = match d.sig {
            Type::Fn { params, .. } => Type::Fn { params, ret: Box::new(ty.clone()), eff: effects.clone() },
            t => t,
        };
        d.tparams = open_in(&ty);
        self.load_reached_by(&place.ns, &pending, &tables, &place.base, &[&d]).await?;
        // The label isn't said either: the first that is enough for what the code gives back.
        let mut label = Label::Public;
        let checked = loop {
            let env = env!();
            match check_term(THIS, &d, false, &env) {
                Ok(r) => {
                    break by_hash(r.def, &mut |e| env.stored(e).map(str::to_string));
                }
                Err(e) if e.id.as_deref() == Some("S0341") && label != Label::Secret => {
                    label = if label == Label::Public { Label::Personal } else { Label::Secret };
                    d.labels.get_or_insert_default().ret = Some(label);
                }
                Err(e) => return Err(e),
            }
        };
        Ok(Checked { ty, label, effects, def: checked })
    }

    /// Have what was checked ready to run, with all that it calls. Gives its hash.
    pub async fn put_typed(&mut self, c: &Checked) -> CbResult<String> {
        let h = self.put_built(Def::Fn(c.def.clone().into()));
        self.storage_closure([&h]).await?;
        Ok(h)
    }
}

/// A function of what is given, whose signature doesn't say yet what it gives.
fn of_given(given: &[Named], body: Expr) -> TermDef {
    let params: Vec<Param> = given.iter().map(|g| Param { n: g.name.clone(), t: g.ty.clone(), inferred: false }).collect();
    let labels: Vec<Option<Label>> = given.iter().map(|g| (g.label != Label::Public).then_some(g.label)).collect();
    let labels = labels.iter().any(Option::is_some).then(|| TermLabels { params: Some(labels), ..Default::default() });
    TermDef {
        sig: Type::Fn { params: params.iter().map(|p| p.t.clone()).collect(), ret: Box::new(Type::Unit), eff: vec![] },
        body: Expr::new(ExprKind::Lam { params, body: Box::new(body) }),
        tparams: None,
        impl_: None,
        labels,
        spans: None,
    }
}

/// The type parameters for what nothing says of a type: `a`, `b`, and so on.
fn open_in(t: &Type) -> Option<Vec<TParam>> {
    let mut n = 0;
    walk_type(t, &mut |t| {
        if let Type::Param { i } = t {
            n = n.max(i + 1);
        }
    });
    let name = |i: u32| char::from_u32('a' as u32 + i).filter(char::is_ascii_lowercase).map_or_else(|| format!("t{i}"), String::from);
    (n > 0).then(|| (0..n).map(|i| TParam { n: name(i), eff: false, bounds: None }).collect())
}

/// A checked definition with what it refers to by hash, as definitions are stored.
fn by_hash(d: TermDef, stored: &mut dyn FnMut(&Expr) -> Option<String>) -> TermDef {
    let body = map_expr(d.body, &mut |e| match (stored(&e), e.k) {
        (Some(h), ExprKind::BRef { d, .. }) => Expr { k: ExprKind::Ref { h, d }, span: e.span },
        (_, k) => Expr { k, span: e.span },
    });
    TermDef { body, spans: None, ..d }
}
