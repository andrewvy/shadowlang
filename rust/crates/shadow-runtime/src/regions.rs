//! Keeping a function's own handlers away from the functions passed to it, as a program runs.
//!
//! `shadow_lang::regions` says which definitions have an edge, and which functions cross it. Each
//! call of such a definition is a region. A function that comes in is wrapped: when the region
//! calls it, it runs with the handlers that the region was called with, so what it performs skips
//! those the region installed, unless its type names the effect. A function that goes out is
//! wrapped too: it runs as the region again, called from wherever it is called.
//!
//! Both are marks among the handlers, which `Runtime::handler_for` reads. Code outside a region
//! never sees one, and nothing here depends on types that the program itself doesn't have: an
//! edge comes from a definition's signature and body.
//!
//! A handler around a granted effect (`with Db`) is not held back. It changes how an effect is
//! performed, never whether a type holds, and it must see all of it: a transaction that let some
//! writes past would be no transaction.
//!
//! So a function must not get past one by running late either. `Response.stream` keeps the
//! function it is given, and that runs once the handlers around the call have ended. It is
//! wrapped then too, and fails if it performs what one of those answers. The checker refuses
//! nearly all such code before it runs (`shadow_lang::later`); this is for what it can't follow.

use crate::eval::{Ctl, Defs, Handler, R, Runtime, deeper, rt_error_with};
use crate::value::{CtorVal, Value};
use shadow_core::ast::{Def, Expr, ExprKind, TermDef, Type};
use shadow_lang::core::{effect_info, later_args};
use shadow_lang::later;
use shadow_lang::regions::{Cross, Edge, FnCross, edge};
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::{Arc, LazyLock, RwLock};

/// One call of a definition with an edge: known by its address.
pub struct Region(());

/// A function that doesn't just run with the handlers it is called under.
pub struct Scoped {
    pub(crate) f: Value,
    how: How,
}

enum How {
    /// It crossed the edge of a region.
    Crossed {
        ty: Arc<FnCross>,
        region: Arc<Region>,
        /// It came in from the callers, and didn't go out to them.
        inward: bool,
    },
    /// A built-in function keeps it, and was called with these handlers around it.
    Kept(Vec<Around>),
}

/// A handler of a built-in effect that is around a call, or was.
#[derive(Clone)]
pub(crate) struct Around {
    /// The handler's id.
    id: u64,
    eff: String,
    /// The operations it has clauses for (`put`).
    ops: Vec<String>,
    /// The built-in function that is called.
    by: String,
}

/// The handlers in force, innermost first, and where calls crossed an edge in between.
pub(crate) struct HNode {
    pub(crate) what: Mark,
    pub(crate) next: Handlers,
    /// Where the region was entered whose code runs with these handlers, for a node that isn't
    /// itself an `Enter`.
    at: Handlers,
}

pub(crate) type Handlers = Option<Rc<HNode>>;

pub(crate) enum Mark {
    Handler(Rc<Handler>),
    /// From here on, the code of this region runs.
    Enter(Arc<Region>),
    /// From here on, a function runs that was given to the region entered at `entry`.
    Leave {
        entry: Rc<HNode>,
        by: Arc<FnCross>,
    },
    /// From here on, a function runs that a built-in function kept, and this handler has ended.
    Ended(Around),
}

impl HNode {
    pub(crate) fn push(what: Mark, next: &Handlers) -> Handlers {
        let at = match &what {
            Mark::Handler(_) | Mark::Ended(_) => entered(next),
            Mark::Enter(_) => None,
            // It runs as the callers of the region do.
            Mark::Leave { entry, .. } => entered(&entry.next),
        };
        Some(Rc::new(HNode { what, next: next.clone(), at }))
    }

    pub(crate) fn handler(&self) -> Option<&Rc<Handler>> {
        match &self.what {
            Mark::Handler(h) => Some(h),
            _ => None,
        }
    }

    /// Whether this is a handler of the built-in effect `eff` with a clause for `op`, or was one.
    pub(crate) fn answers(&self, eff: &str, op: &str) -> bool {
        match &self.what {
            Mark::Handler(h) => h.eff == eff && h.ops().any(|o| o == op),
            Mark::Ended(a) => a.eff == eff && a.ops.iter().any(|o| o == op),
            _ => false,
        }
    }

    /// The error for `op` if the handler that would answer it has ended.
    pub(crate) fn ended(&self, op: &str) -> R<()> {
        let Mark::Ended(Around { eff, by, .. }) = &self.what else { return Ok(()) };
        Err(Ctl::Err(rt_error_with(
            "runtime",
            format!(
                "{op} ran when the handler of {eff} around {by} had ended: {}. Put the handler inside the function that {by} is given, not around the call",
                later::when(by)
            ),
            &[("effect", eff), ("op", op)],
        )))
    }

    /// This handler, for a function that `by` keeps and is called with here.
    fn around(&self, by: &str) -> Option<Around> {
        match &self.what {
            Mark::Handler(h) if effect_info(&h.eff).is_some() => Some(Around { id: h.id, eff: h.eff.clone(), ops: h.ops().cloned().collect(), by: by.into() }),
            Mark::Ended(a) => Some(Around { by: by.into(), ..a.clone() }),
            _ => None,
        }
    }

    /// The nodes from `n` on, innermost first.
    pub(crate) fn chain(n: Handlers) -> impl Iterator<Item = Rc<HNode>> {
        std::iter::successors(n, |n| n.next.clone())
    }

    /// The region entered here, if one is.
    fn region(&self) -> Option<&Arc<Region>> {
        match &self.what {
            Mark::Enter(r) => Some(r),
            _ => None,
        }
    }
}

/// Where the region was entered whose code runs with these handlers.
fn entered(n: &Handlers) -> Handlers {
    let node = n.as_ref()?;
    if node.region().is_some() { Some(node.clone()) } else { node.at.clone() }
}

/// The edge of definition `h`, if it has one.
pub(crate) fn edge_of(defs: &dyn Defs, h: &str, t: &TermDef) -> Option<Arc<Edge>> {
    if !t.tparams.iter().flatten().any(|p| p.eff) {
        return None;
    }
    /// By hash, which always names the same code.
    static EDGES: LazyLock<RwLock<HashMap<String, Option<Arc<Edge>>>>> = LazyLock::new(RwLock::default);
    const EDGES_MAX: usize = 100_000;
    if let Some(e) = EDGES.read().unwrap().get(h) {
        return e.clone();
    }
    let comp = h.rfind('.').map_or(h, |i| &h[..i]);
    let all_read = Cell::new(true);
    let read = |h: &str| {
        let d = defs.get(h);
        all_read.set(all_read.get() && d.is_ok());
        d.ok()
    };
    let sig_of = &mut |e: &Expr| {
        let d = match &e.k {
            ExprKind::Ref { h, .. } => read(h),
            ExprKind::CRef { i, .. } => read(&format!("{comp}.{i}")),
            _ => return None,
        };
        // Anything but a function (a table, an origin) has no functions in its type.
        d.map(|d| d.as_term().map_or(Type::Unit, |t| t.sig.clone()))
    };
    let type_def = &mut |h: &str| match &*read(h)? {
        Def::Type(t) => Some(t.clone()),
        _ => None,
    };
    let e = edge(t, sig_of, type_def).map(Arc::new);
    if all_read.get() {
        let mut all = EDGES.write().unwrap();
        if all.len() >= EDGES_MAX {
            all.clear();
        }
        all.insert(h.to_string(), e.clone());
    }
    e
}

impl Scoped {
    fn wrap(v: Value, ty: &Arc<FnCross>, region: &Arc<Region>, inward: bool) -> Value {
        if let Value::Scoped(s) = &v
            && let How::Crossed { ty: before, region: r, inward: i } = &s.how
            && *i != inward
            && Arc::ptr_eq(r, region)
            // Out and in again is the same function only as the same type: as another one, it may
            // perform an effect that the region sees no more.
            && (!inward || same(before, ty))
        {
            return s.f.clone();
        }
        Value::Scoped(Arc::new(Scoped { f: v, how: How::Crossed { ty: ty.clone(), region: region.clone(), inward } }))
    }
}

fn same(a: &Arc<FnCross>, b: &Arc<FnCross>) -> bool {
    Arc::ptr_eq(a, b) || a == b
}

impl Runtime {
    /// Whether a call can go on in the region it is made from, because the functions it is given
    /// came into that one, as the same types, and none come back. A helper that calls itself
    /// takes this way: nothing piles up, and its tail calls stay tail calls.
    pub(crate) fn stays(&self, edge: &Edge, args: &[Value]) -> R<bool> {
        if edge.ret.is_some() {
            return Ok(false);
        }
        let at = entered(&self.handlers());
        let Some(region) = at.as_deref().and_then(HNode::region) else { return Ok(false) };
        for (v, c) in args.iter().zip(&edge.params) {
            if let Some(c) = c
                && !self.came_in(v, c, region)?
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether every function in `v` that would cross came into this region already.
    fn came_in(&self, v: &Value, c: &Cross, region: &Arc<Region>) -> R<bool> {
        self.charge_steps(1)?;
        let mut all = true;
        let mut each = |v: &Value, c: &Cross| -> R<Option<Value>> {
            all = all && self.came_in(v, c, region)?;
            Ok(None)
        };
        match (c, v) {
            (Cross::Fn(ty), Value::Scoped(s)) => {
                return Ok(matches!(&s.how, How::Crossed { ty: t, region: r, inward: true } if Arc::ptr_eq(r, region) && same(t, ty)));
            }
            (Cross::List(c), Value::List(xs)) => xs.iter().try_for_each(|x| each(x, c).map(|_| ()))?,
            (Cross::Option(c), Value::Ctor(o)) => o.a.iter().try_for_each(|x| each(x, c).map(|_| ()))?,
            (Cross::Named(t), _) => {
                deeper(|| self.each_part(v, t, &mut each))?;
            }
            _ => return Ok(false),
        }
        Ok(all)
    }

    /// Call a definition with an edge: `run` runs it, as a region of its own.
    pub(crate) fn in_region(&self, edge: &Edge, args: Vec<Value>, run: impl FnOnce(Vec<Value>) -> R<Value>) -> R<Value> {
        let region = Arc::new(Region(()));
        let args = self.cross_args(args, &edge.params, &region, true)?;
        let v = self.marked(Some(Mark::Enter(region.clone())), || run(args))?;
        self.cross_opt(v, edge.ret.as_ref(), &region, false)
    }

    /// Call a function that crossed an edge, or that a built-in function kept.
    pub(crate) fn call_scoped(&self, s: &Scoped, args: Vec<Value>) -> R<Value> {
        let run = |args| deeper(|| self.apply(&s.f, args));
        let (ty, region, inward) = match &s.how {
            How::Crossed { ty, region, inward } => (ty, region, *inward),
            How::Kept(around) => return self.marked(self.ended(around), || run(args)),
        };
        let args = self.cross_args(args, &ty.params, region, !inward)?;
        let mark = if inward {
            // Kept past the call it was given to (a stream's body), it has no handlers to skip.
            self.entry_of(region).map(|entry| Mark::Leave { entry, by: ty.clone() })
        } else {
            Some(Mark::Enter(region.clone()))
        };
        let v = self.marked(mark, || run(args))?;
        self.cross_opt(v, ty.ret.as_ref(), region, inward)
    }

    /// The arguments of the built-in function `name`. The functions among them that it keeps, to
    /// run once the call has ended, are wrapped if there are handlers around it that they would
    /// get past.
    pub(crate) fn kept_args<'a>(&self, name: &str, args: &'a [Value]) -> Cow<'a, [Value]> {
        let around: Vec<Around> = match (self.handlers(), later_args(name)) {
            (None, _) | (_, []) => return Cow::Borrowed(args),
            (all, _) => HNode::chain(all).filter_map(|n| n.around(name)).collect(),
        };
        if around.is_empty() {
            return Cow::Borrowed(args);
        }
        let mut args = args.to_vec();
        for &i in later_args(name) {
            if let Some(f) = args.get_mut(i) {
                *f = Value::Scoped(Arc::new(Scoped { f: std::mem::take(f), how: How::Kept(around.clone()) }));
            }
        }
        Cow::Owned(args)
    }

    /// Marks for those of `around` that have ended, outermost first.
    fn ended(&self, around: &[Around]) -> Vec<Mark> {
        let still = |a: &Around| HNode::chain(self.handlers()).any(|n| n.handler().is_some_and(|h| h.id == a.id));
        around.iter().rev().filter(|a| !still(a)).map(|a| Mark::Ended(a.clone())).collect()
    }

    /// The innermost place this region was entered that the running code is inside.
    fn entry_of(&self, region: &Arc<Region>) -> Handlers {
        let mut at = entered(&self.handlers());
        while let Some(node) = at {
            if node.region().is_some_and(|r| Arc::ptr_eq(r, region)) {
                return Some(node);
            }
            at = entered(&node.next);
        }
        None
    }

    fn marked(&self, marks: impl IntoIterator<Item = Mark>, run: impl FnOnce() -> R<Value>) -> R<Value> {
        let before = self.handlers();
        self.set_handlers(marks.into_iter().fold(before.clone(), |next, m| HNode::push(m, &next)));
        let r = run();
        self.set_handlers(before);
        r
    }

    fn cross_args(&self, args: Vec<Value>, params: &[Option<Cross>], region: &Arc<Region>, inward: bool) -> R<Vec<Value>> {
        args.into_iter().enumerate().map(|(i, v)| self.cross_opt(v, params.get(i).and_then(Option::as_ref), region, inward)).collect()
    }

    fn cross_opt(&self, v: Value, c: Option<&Cross>, region: &Arc<Region>, inward: bool) -> R<Value> {
        match c {
            Some(c) => self.cross(&v, c, region, inward),
            None => Ok(v),
        }
    }

    /// `v` on the other side of the region's edge: the functions in it wrapped.
    fn cross(&self, v: &Value, c: &Cross, region: &Arc<Region>, inward: bool) -> R<Value> {
        self.charge_steps(1)?;
        let one = |v: &Value, c: &Cross| self.cross(v, c, region, inward);
        Ok(match (c, v) {
            (Cross::Fn(ty), _) => Scoped::wrap(v.clone(), ty, region, inward),
            (Cross::List(c), Value::List(xs)) => Value::list(xs.iter().map(|x| one(x, c)).collect::<R<_>>()?),
            (Cross::Option(c), Value::Ctor(o)) => {
                let a = o.a.iter().map(|x| one(x, c)).collect::<R<_>>()?;
                Value::Ctor(Arc::new(CtorVal { c: o.c.clone(), a }))
            }
            (Cross::Named(t), _) => deeper(|| self.each_part(v, t, &mut |v, c| self.cross(v, c, region, inward).map(Some)))?,
            _ => v.clone(),
        })
    }

    /// Visit the parts of a record or variant of type `t` that cross, and give it back with each
    /// that the visitor replaced.
    fn each_part(&self, v: &Value, t: &Type, visit: &mut dyn FnMut(&Value, &Cross) -> R<Option<Value>>) -> R<Value> {
        let Type::Named { h, args: Some(args) } = t else { return Ok(v.clone()) };
        let shape = self.shape_of(h, args)?;
        let mut part = |x: &mut Value, t: &Type| -> R<()> {
            if let Some(c) = Cross::of(t)
                && let Some(new) = visit(x, &c)?
            {
                *x = new;
            }
            Ok(())
        };
        Ok(match v {
            Value::Rec(r) => {
                let mut r = (**r).clone();
                for (name, t) in shape.fields.record.iter().flatten() {
                    r.get_mut(name).map_or(Ok(()), |x| part(x, t))?;
                }
                Value::Rec(Arc::new(r))
            }
            Value::Ctor(x) => {
                let mut a = x.a.clone();
                a.iter_mut().zip(shape.variant(&x.c)?).try_for_each(|(x, t)| part(x, t))?;
                Value::Ctor(Arc::new(CtorVal { c: x.c.clone(), a }))
            }
            _ => v.clone(),
        })
    }
}
