//! Sensitivity labels: which values carry personal or secret data, and where
//! that data may go.
//!
//! Data that reaches Log.info or Events.publish must be Public (S0340); a
//! function's result may carry its parameters' labels, but anything more
//! sensitive must be declared on the result (S0341); an argument may not be
//! more sensitive than its parameter's label (S0342).

use crate::core::{builtin, builtin_typedef};
use crate::typecheck::{TResult, TypeEnv};
use serde_json::{Map, Value, json};
use shadow_core::ast::{Expr, ExprKind, Label, Pat, TermDef, TermLabels, Type};
use shadow_core::error::{DiagParts, Help, ShadowError};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// A value's label: a known level, joined with the labels of the caller's arguments for these parameters.
#[derive(Clone, Debug)]
struct L {
    level: Label,
    params: BTreeSet<usize>,
}

fn public() -> L {
    L { level: Label::Public, params: BTreeSet::new() }
}
fn at(level: Label) -> L {
    L { level, params: BTreeSet::new() }
}
fn join(ls: &[L]) -> L {
    L { level: ls.iter().fold(Label::Public, |a, l| a.max(l.level)), params: ls.iter().flat_map(|l| l.params.iter().copied()).collect() }
}
fn tick(s: &str) -> String {
    format!("`{s}`")
}
fn lower(l: Label) -> &'static str {
    match l {
        Label::Public => "public",
        Label::Personal => "personal",
        Label::Secret => "secret",
    }
}
fn name(l: Label) -> &'static str {
    match l {
        Label::Public => "Public",
        Label::Personal => "Personal",
        Label::Secret => "Secret",
    }
}

/// Builtins that turn a whole value into text or JSON: they carry the labels of every field inside.
fn serialize_arg(name: &str) -> Option<usize> {
    match name {
        "Json.encode" | "Json.from" => Some(0),
        "Response.json" => Some(1),
        _ => None,
    }
}

/// Questions about data, not the data: their answers are Public.
fn is_question(name: &str) -> bool {
    if name == "Text.length" || name == "List.length" {
        return true;
    }
    match builtin(name).map(|b| &b.sig) {
        Some(Type::Fn { params, ret, .. }) => matches!(**ret, Type::Bool) && !params.iter().any(|p| matches!(p, Type::Bool)),
        _ => false,
    }
}

/// Builtins that take only Public data: what they get leaves the program's control.
fn sinks_of(name: &str) -> Option<&'static [usize]> {
    match name {
        "Log.info" => Some(&[0]),
        "Events.publish" => Some(&[0, 1]),
        _ => None,
    }
}

fn sink_why(name: &str) -> &'static str {
    match name {
        "Log.info" => "logs are kept, copied and read by more people than the data's owner agreed to",
        "Events.publish" => "every follower of a topic gets its events, and a topic's followers are whoever can open the page",
        _ => SINK_WHY_ANY,
    }
}
const SINK_WHY_ANY: &str = "what it gets is logged or published, where more people read it than the data's owner agreed to";

pub struct LabelContext<'a> {
    pub def_name: String,
    pub env: &'a dyn TypeEnv,
    /// The type the checker inferred for an expression, with variables solved.
    pub type_of: &'a dyn Fn(&Expr) -> Option<Type>,
    /// How a type prints, for messages.
    pub show: &'a dyn Fn(&Type) -> String,
}

/// Check a definition's labels, and give its label facts. None for a test, which has none.
pub fn check_labels(d: &TermDef, is_test: bool, cx: &LabelContext) -> TResult<Option<TermLabels>> {
    if is_test {
        return Ok(None);
    }
    let declared = d.labels.clone().unwrap_or_default();
    let ExprKind::Lam { params, body } = &d.body.k else { return Ok(None) };
    let mut a = Analysis { sinks: BTreeSet::new(), cx, resumes: Vec::new(), group: None };
    if d.impl_.is_some() {
        // An impl's methods are called through the trait, whose signatures carry no labels.
        if let ExprKind::Record { fields, .. } = &body.k {
            for (m, x) in fields {
                let ExprKind::Lam { params: ps, body: mb } = &x.k else { continue };
                let r = a.of(mb, &ps.iter().map(|_| L { level: Label::Public, params: [0].into_iter().collect() }).collect::<Vec<_>>())?;
                if r.level != Label::Public {
                    return Err(a.fail(
                        "S0341",
                        mb,
                        format!("the impl method {} returns {} data", tick(m), lower(r.level)),
                        "trait methods return only what their arguments carry",
                        vec![
                            "a derived `Show` masks labelled fields; a written one must leave them out, or wrap them with `asPublic(value, \"reason\")`".into(),
                        ],
                        vec![],
                    ));
                }
            }
        }
        return Ok(Some(strip(&declared)));
    }
    let r = a.of(body, &param_labels(&declared, params.len()))?;
    let allowed = declared.ret.unwrap_or(Label::Public);
    if r.level > allowed {
        let ret_t = match &d.sig {
            Type::Fn { ret, .. } => (cx.show)(ret),
            t => (cx.show)(t),
        };
        return Err(a.fail(
            "S0341",
            result_of(body),
            format!(
                "{} returns {} data, but its result is {}",
                tick(&cx.def_name),
                lower(r.level),
                if declared.ret.is_some() { format!("labelled {}", tick(&format!("@{}", name(allowed)))) } else { "unlabelled".into() }
            ),
            &format!("this is {}", lower(r.level)),
            vec!["an unlabelled result may carry only its parameters' labels, so callers can tell what they get from the signature".into()],
            vec![Help::msg(format!("label the result, as in {}", tick(&format!(": {ret_t} @{}", name(r.level)))))],
        ));
    }
    Ok(Some(a.facts(&declared, &r)))
}

/// Label facts as a definition stores them: none when there is nothing worth storing, so
/// unlabelled code keeps its hash. What flows is only stored alongside other facts: when there are
/// none, callers work it out from the code.
pub fn worth_storing(l: TermLabels) -> Option<TermLabels> {
    (l.params.is_some() || l.ret.is_some() || l.sinks.is_some() || l.later.is_some() || l.under.is_some()).then_some(l)
}

/// Functions whose label facts are worked out together, because they may call each other.
struct Group<'a> {
    defs: &'a [Arc<TermDef>],
    /// Which of them an expression refers to.
    member: &'a dyn Fn(&Expr) -> Option<usize>,
    /// What is known about each so far.
    facts: Vec<TermLabels>,
    /// Whether any of them refers to one.
    asked: Cell<bool>,
}

/// What each of these functions does with its parameters: the label facts that `check_labels`
/// finds, always with what flows into the result. It needs no types, which only matter for errors.
///
/// The functions may call each other: `member` says which of them an expression refers to. Each
/// starts out with what it declares, and gets more until there is nothing new, so the answer is
/// the least that fits them all, in whatever order they come.
pub fn facts_of(defs: &[Arc<TermDef>], member: &dyn Fn(&Expr) -> Option<usize>, env: &dyn TypeEnv) -> Vec<TermLabels> {
    let cx = LabelContext { def_name: String::new(), env, type_of: &|_| None, show: &|_| String::new() };
    let function = |d: &TermDef| match &d.body.k {
        ExprKind::Lam { params, .. } if d.impl_.is_none() => Some(params.len()),
        _ => None,
    };
    let start = |d: &Arc<TermDef>| TermLabels { flows: function(d).map(|_| vec![]), ..strip(&d.labels.clone().unwrap_or_default()) };
    let mut group = Group { defs, member, facts: defs.iter().map(start).collect(), asked: Cell::new(false) };
    loop {
        let mut news = false;
        for (i, d) in defs.iter().enumerate() {
            let (Some(n), ExprKind::Lam { body, .. }) = (function(d), &d.body.k) else { continue };
            let declared = strip(&group.facts[i]);
            let mut a = Analysis { sinks: BTreeSet::new(), cx: &cx, resumes: Vec::new(), group: Some(&group) };
            let now = match a.of(body, &param_labels(&declared, n)) {
                Ok(r) => a.facts(&declared, &r),
                // It fails its check too. Until then, everything flows.
                Err(_) => TermLabels { flows: Some((0..n as u32).collect()), ..declared },
            };
            if now != group.facts[i] {
                group.facts[i] = now;
                news = true;
            }
        }
        if !news || !group.asked.get() {
            return group.facts;
        }
    }
}

/// What a function's parameters carry: the labels they declare, or their own where they don't.
fn param_labels(declared: &TermLabels, n: usize) -> Vec<L> {
    let label = |i: usize| match declared.params.as_ref().and_then(|p| p.get(i).copied().flatten()) {
        Some(l) => at(l),
        None => L { level: Label::Public, params: [i].into_iter().collect() },
    };
    (0..n).map(label).collect()
}

fn strip(l: &TermLabels) -> TermLabels {
    TermLabels { params: l.params.clone(), ret: l.ret, ..Default::default() }
}

fn result_of(mut e: &Expr) -> &Expr {
    while let ExprKind::Let { body, .. } = &e.k {
        e = body;
    }
    e
}

struct Analysis<'a, 'b> {
    sinks: BTreeSet<usize>,
    cx: &'a LabelContext<'b>,
    /// For each `handle` being analysed, the labels of what it ends with: what `resume` gives a clause back.
    resumes: Vec<L>,
    group: Option<&'a Group<'a>>,
}

impl Analysis<'_, '_> {
    /// The label facts of a function whose signature declares `declared` and whose result carries `r`.
    fn facts(&self, declared: &TermLabels, r: &L) -> TermLabels {
        let sinks: Vec<u32> = self.sinks.iter().map(|&i| i as u32).collect();
        TermLabels { flows: Some(r.params.iter().map(|&i| i as u32).collect()), sinks: (!sinks.is_empty()).then_some(sinks), ..strip(declared) }
    }

    /// The function `f` refers to, and its label facts.
    fn callee(&self, f: &Expr) -> Option<(Arc<TermDef>, Option<TermLabels>)> {
        if let Some(g) = self.group
            && let Some(i) = (g.member)(f)
        {
            g.asked.set(true);
            return Some((g.defs[i].clone(), Some(g.facts[i].clone())));
        }
        let def = self.cx.env.term_def(f)?;
        let labels = def.labels.clone();
        Some((def, labels))
    }

    fn fail(&self, id: &str, node: &Expr, msg: String, label: &str, notes: Vec<String>, help: Vec<Help>) -> Box<ShadowError> {
        let mut detail = Map::new();
        detail.insert("def".into(), json!(self.cx.def_name));
        Box::new(ShadowError::new(
            "type",
            msg,
            None,
            detail,
            DiagParts { span: node.span.as_ref().map(|s| s.span()), ..Default::default() }.id(id).label(label).notes(notes).help(help),
        ))
    }

    /// The highest label anywhere inside a value of type t: what serializing it would carry.
    fn content(&self, t: Option<&Type>, seen: &mut HashSet<String>) -> Label {
        let Some(t) = t else { return Label::Public };
        match t {
            Type::List { a } | Type::Option { a } => self.content(Some(a), seen),
            Type::Named { h, args } => {
                if h == "Secret" {
                    return Label::Secret;
                }
                let mut out = args.iter().flatten().fold(Label::Public, |l, x| l.max(self.content(Some(x), seen)));
                if seen.contains(h) || builtin_typedef(h).is_some() {
                    return out;
                }
                seen.insert(h.clone());
                let Some(td) = self.cx.env.type_def(h) else { return out };
                for l in td.labels.iter().flat_map(|m| m.values()) {
                    out = out.max(*l);
                }
                for (_, ft) in td.record.iter().flatten() {
                    out = out.max(self.content(Some(ft), seen));
                }
                for (_, ts) in td.variants.iter().flatten() {
                    for ft in ts {
                        out = out.max(self.content(Some(ft), seen));
                    }
                }
                out
            }
            _ => Label::Public,
        }
    }

    fn field_label(&self, t: Option<&Type>, field: &str) -> Label {
        match t {
            Some(Type::Named { h, .. }) if builtin_typedef(h).is_none() => {
                self.cx.env.type_def(h).and_then(|td| td.labels.and_then(|l| l.get(field).copied())).unwrap_or(Label::Public)
            }
            _ => Label::Public,
        }
    }

    /// Data that must be Public at this point: a sink. Parameters that reach it are recorded.
    fn sink(&mut self, l: &L, node: &Expr, what: &str, why: &str) -> TResult<()> {
        if l.level != Label::Public {
            return Err(self.fail(
                "S0340",
                node,
                format!("{} data reaches {what}", lower(l.level)),
                &format!("this is {}", lower(l.level)),
                vec![format!("{what} takes only Public data: {why}")],
                vec![Help::msg("send something that is not the data (an id, a count), or say why it is fine with `asPublic(value, \"reason\")`")],
            ));
        }
        self.sinks.extend(l.params.iter().copied());
        Ok(())
    }

    fn of(&mut self, e: &Expr, locals: &[L]) -> TResult<L> {
        let with = |extra: Vec<L>| {
            let mut l = locals.to_vec();
            l.extend(extra);
            l
        };
        Ok(match &e.k {
            ExprKind::Lit { .. }
            | ExprKind::Ref { .. }
            | ExprKind::CRef { .. }
            | ExprKind::BRef { .. }
            | ExprKind::Builtin { .. }
            | ExprKind::Method { .. }
            | ExprKind::Dict { .. }
            | ExprKind::Derive { .. }
            | ExprKind::Op { .. }
            | ExprKind::Origin { .. }
            | ExprKind::Asset { .. }
            | ExprKind::Hole { .. }
            | ExprKind::FieldPath { .. } => public(),
            ExprKind::Local { i } => locals.len().checked_sub(1 + *i as usize).and_then(|j| locals.get(j)).cloned().unwrap_or_else(public),
            // A closure carries what it may return, including what it captured.
            ExprKind::Lam { params, body } => self.of(body, &with(params.iter().map(|_| public()).collect()))?,
            ExprKind::Let { value, body, .. } => {
                let v = self.of(value, locals)?;
                self.of(body, &with(vec![v]))?
            }
            ExprKind::If { c, t, e: el } => {
                // Labels follow data, not decisions.
                self.of(c, locals)?;
                let a = self.of(t, locals)?;
                let b = self.of(el, locals)?;
                join(&[a, b])
            }
            ExprKind::Match { scrut, cases, .. } => {
                // What a pattern binds carries the scrutinee's label.
                let s = self.of(scrut, locals)?;
                let mut parts = Vec::new();
                for c in cases {
                    let n = bind_count(&c.pat);
                    parts.push(self.of(&c.body, &with(vec![s.clone(); n]))?);
                }
                join(&parts)
            }
            ExprKind::Record { type_, fields, .. } => {
                let mut parts = Vec::new();
                for (f, x) in fields {
                    let v = self.of(x, locals)?;
                    let fl = self.field_label(Some(&Type::Named { h: type_.clone(), args: None }), f);
                    // A field labelled at least as high keeps the value's label in the field, not on the record.
                    parts.push(if fl >= v.level { L { level: Label::Public, params: v.params } } else { v });
                }
                join(&parts)
            }
            ExprKind::Field { e: x, name } => {
                let r = self.of(x, locals)?;
                let t = (self.cx.type_of)(x);
                join(&[r, at(self.field_label(t.as_ref(), name))])
            }
            ExprKind::Ctor { args, .. } => {
                let parts = args.iter().map(|x| self.of(x, locals)).collect::<TResult<Vec<_>>>()?;
                join(&parts)
            }
            ExprKind::List { items } => {
                let parts = items.iter().map(|x| self.of(x, locals)).collect::<TResult<Vec<_>>>()?;
                join(&parts)
            }
            ExprKind::Try { e: x } => self.of(x, locals)?,
            ExprKind::Resume { v, s } => {
                let l = self.of(v, locals)?;
                if l.level != Label::Public {
                    return Err(self.fail(
                        "S0343",
                        v,
                        format!("a handler gives {} data back to the code that asked", lower(l.level)),
                        "resumed with labelled data",
                        vec!["an operation's result carries no label, so handlers may resume only with Public data".into()],
                        vec![],
                    ));
                }
                self.sinks.extend(l.params.iter().copied());
                if let Some(s) = s {
                    self.of(s, locals)?;
                }
                // What the rest of the handled code ended with.
                self.resumes.last().cloned().unwrap_or_else(public)
            }
            ExprKind::Handle { state, body, ops, ret, .. } => {
                let st = match state {
                    Some(s) => Some(self.of(&s.init, locals)?),
                    None => None,
                };
                let pre: Vec<L> = st.iter().cloned().collect();
                let b = self.of(body, locals)?;
                let mut parts = vec![b.clone()];
                if let Some(s) = &st {
                    parts.push(s.clone());
                }
                // The return clause first: a clause that resumes gets back what it ends with.
                let ended = match ret {
                    Some(r) => {
                        let mut l = pre.clone();
                        l.push(b);
                        self.of(&r.body, &with(l))?
                    }
                    None => b,
                };
                parts.push(ended.clone());
                self.resumes.push(join(&[ended, st.clone().unwrap_or_else(public)]));
                for c in ops {
                    let mut l = pre.clone();
                    l.extend(c.names.iter().map(|_| public()));
                    let r = self.of(&c.body, &with(l));
                    if r.is_err() {
                        self.resumes.pop();
                    }
                    parts.push(r?);
                }
                self.resumes.pop();
                join(&parts)
            }
            ExprKind::Call { f, args, .. } => self.call(f, args, locals)?,
        })
    }

    fn call(&mut self, f: &Expr, args_e: &[Expr], locals: &[L]) -> TResult<L> {
        let args = args_e.iter().map(|x| self.of(x, locals)).collect::<TResult<Vec<_>>>()?;
        self.callbacks(args_e, &args, locals)?;
        match &f.k {
            ExprKind::Builtin { name, .. } => {
                if name == "asPublic" || is_question(name) {
                    return Ok(public());
                }
                if let Some(sink_args) = sinks_of(name) {
                    for &i in sink_args {
                        if let Some(a) = args.get(i) {
                            self.sink(a, &args_e[i], &tick(name), sink_why(name))?;
                        }
                    }
                    return Ok(public());
                }
                if let Some(ser) = serialize_arg(name)
                    && let Some(x) = args_e.get(ser)
                {
                    let t = (self.cx.type_of)(x);
                    let c = self.content(t.as_ref(), &mut HashSet::new());
                    let mut parts = args.clone();
                    parts.push(at(c));
                    return Ok(join(&parts));
                }
                return Ok(join(&args));
            }
            ExprKind::Ref { .. } | ExprKind::BRef { .. } | ExprKind::CRef { .. } => {
                if let Some((def, labels)) = self.callee(f) {
                    return self.call_def(f, args_e, &def, labels.as_ref(), &args);
                }
            }
            ExprKind::Method { trait_, m, .. } if (trait_ == "Eq" && m == "eq") || (trait_ == "Order" && m == "compare") => return Ok(public()),
            _ => {}
        }
        // A local function value, an operation or a trait method.
        let mut parts = vec![self.of(f, locals)?];
        parts.extend(args);
        Ok(join(&parts))
    }

    /// A function passed as an argument may be called with any of the other arguments' data.
    fn callbacks(&mut self, args_e: &[Expr], args: &[L], locals: &[L]) -> TResult<()> {
        let is_fn = |x: &Expr| matches!(x.k, ExprKind::Lam { .. } | ExprKind::Builtin { .. } | ExprKind::Ref { .. } | ExprKind::BRef { .. });
        let data = join(&args.iter().enumerate().filter(|(i, _)| !is_fn(&args_e[*i])).map(|(_, l)| l.clone()).collect::<Vec<_>>());
        if data.level == Label::Public && data.params.is_empty() {
            return Ok(());
        }
        for x in args_e {
            match &x.k {
                ExprKind::Lam { params, body } => {
                    let mut l = locals.to_vec();
                    l.extend(params.iter().map(|_| data.clone()));
                    self.of(body, &l)?;
                }
                ExprKind::Builtin { name, .. } if sinks_of(name).is_some() => self.sink(&data, x, &tick(name), sink_why(name))?,
                ExprKind::Ref { .. } | ExprKind::BRef { .. } => {
                    if let Some((_, Some(l))) = self.callee(x)
                        && l.sinks.is_some_and(|s| !s.is_empty())
                    {
                        let n = self.cx.env.term_name(x).unwrap_or_else(|| "this function".into());
                        self.sink(&data, x, &format!("{}, which logs or publishes its parameter", tick(&n)), SINK_WHY_ANY)?;
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn call_def(&mut self, f: &Expr, args_e: &[Expr], def: &Arc<TermDef>, l: Option<&TermLabels>, args: &[L]) -> TResult<L> {
        let fname = self.cx.env.term_name(f).unwrap_or_else(|| "this function".into());
        for (i, a) in args.iter().enumerate() {
            if let Some(allowed) = l.and_then(|l| l.params.as_ref()).and_then(|p| p.get(i).copied().flatten())
                && a.level > allowed
            {
                return Err(self.fail(
                    "S0342",
                    &args_e[i],
                    format!(
                        "{} data passed to {}, whose parameter {} is labelled {}",
                        lower(a.level),
                        tick(&fname),
                        i + 1,
                        tick(&format!("@{}", name(allowed)))
                    ),
                    &format!("this is {}", lower(a.level)),
                    vec![],
                    vec![],
                ));
            }
        }
        for &i in l.and_then(|l| l.sinks.as_ref()).into_iter().flatten() {
            let i = i as usize;
            let Some(a) = args.get(i) else { continue };
            // Through a type parameter the callee cannot see field labels, so the whole value counts.
            let generic = match &def.sig {
                Type::Fn { params, .. } => mentions_param(params.get(i)),
                _ => false,
            };
            let full = if generic {
                let t = (self.cx.type_of)(&args_e[i]);
                join(&[a.clone(), at(self.content(t.as_ref(), &mut HashSet::new()))])
            } else {
                a.clone()
            };
            self.sink(&full, &args_e[i], &format!("{}, which logs or publishes its parameter {}", tick(&fname), i + 1), SINK_WHY_ANY)?;
        }
        let flows = match (l.and_then(|l| l.flows.clone()), self.cx.env.stored_hash(f)) {
            (Some(fl), _) => Some(fl),
            (None, Some(h)) => infer_flows(&h, def, self.cx.env),
            (None, None) => self.cx.env.flows(f),
        };
        let mut parts = vec![at(l.and_then(|l| l.ret).unwrap_or(Label::Public))];
        match flows {
            Some(fl) => parts.extend(fl.iter().filter_map(|&i| args.get(i as usize).cloned())),
            None => parts.extend(args.iter().cloned()),
        }
        Ok(join(&parts))
    }
}

thread_local! {
    /// Which parameters flow into the result of a stored function with no label facts, by hash.
    static FLOWS: RefCell<HashMap<String, Option<Vec<u32>>>> = RefCell::new(HashMap::new());
}

/// Which parameters flow into the result of a stored function that has no label facts. A hash
/// fixes the body, so the answer is worked out once and kept. None when it cannot be worked out:
/// callers then assume every parameter flows.
fn infer_flows(h: &str, def: &Arc<TermDef>, env: &dyn TypeEnv) -> Option<Vec<u32>> {
    if let Some(v) = FLOWS.with(|f| f.borrow().get(h).cloned()) {
        return v;
    }
    let (hashes, defs): (Vec<String>, Vec<Arc<TermDef>>) = match h.rsplit_once('.') {
        // The definitions of its cycle, which refer to each other by their place in it.
        Some((cycle, _)) => (0..)
            .map_while(|i| {
                let h = format!("{cycle}.{i}");
                let def = env.term_def(&Expr::new(ExprKind::Ref { h: h.clone(), d: None }))?;
                Some((h, def))
            })
            .unzip(),
        None => (vec![h.to_string()], vec![def.clone()]),
    };
    let member = |e: &Expr| match &e.k {
        ExprKind::CRef { i, .. } => usize::try_from(*i).ok().filter(|i| *i < defs.len()),
        _ => None,
    };
    let facts = facts_of(&defs, &member, env);
    let flows = |l: TermLabels| l.flows;
    FLOWS.with(|f| {
        let mut f = f.borrow_mut();
        f.extend(hashes.into_iter().zip(facts.into_iter().map(flows)));
        f.entry(h.to_string()).or_insert(None).clone()
    })
}

fn mentions_param(t: Option<&Type>) -> bool {
    match t {
        None => false,
        Some(Type::Param { .. } | Type::Gen { .. }) => true,
        Some(Type::List { a } | Type::Option { a }) => mentions_param(Some(a)),
        Some(Type::Named { args, .. }) => args.iter().flatten().any(|a| mentions_param(Some(a))),
        Some(Type::Fn { params, ret, .. }) => params.iter().any(|p| mentions_param(Some(p))) || mentions_param(Some(ret)),
        _ => false,
    }
}

fn bind_count(p: &Pat) -> usize {
    match p {
        Pat::Bind { .. } => 1,
        Pat::Ctor { args, .. } => args.iter().map(bind_count).sum(),
        _ => 0,
    }
}

#[allow(dead_code)]
fn _unused(_: Value) {}
