//! What the handlers of a version's routes take, and how their values are answered: one set of
//! rules, for the routes of a router and for a `--route`.

use shadow_codebase::{Codebase, Env, EnvBase, LeftBehind, NsMap, NsNames};
use shadow_core::ast::{Def, Expr, ExprKind, Label, Type};
use shadow_core::error::ShadowError;
use shadow_core::short_hash;
use shadow_lang::core::{answers_json, answers_own, plain_encode, respond_dict};
use shadow_lang::labels;
use shadow_lang::print::{Names, print_type};
use shadow_runtime::http::return_problem;
use std::cell::OnceCell;
use std::result::Result;

/// An impl of a trait for a type of the program.
struct Impl {
    h: String,
    name: String,
    /// It has trait bounds of its own, and a route has no dictionaries to give it.
    bounded: bool,
}

/// A part of a handler's value (`value`, `ok`, `err`), and the dictionary it is answered through.
pub(crate) type Answer = (&'static str, Expr);

/// How the value of a route's handler is answered.
#[derive(Default)]
pub(crate) struct Answered {
    /// The program's impls of `Respond` for it, and the `Encode` of what is answered as JSON.
    /// Plain data is written the same without one, so there is none for it.
    pub through: Vec<Answer>,
    /// Those impls by name, each with the part of the value that it answers (`value Respond.Order`).
    pub impls: Vec<String>,
}

/// The handlers of a version's routes, with the guards and layers in front of them.
pub(crate) struct Handlers<'a, 'e> {
    cb: &'a Codebase,
    ns: &'a NsMap,
    base: &'a EnvBase,
    env: &'a Env<'e>,
    names: NsNames<'a>,
    /// Worked out once a route asks for it.
    left: OnceCell<LeftBehind>,
}

pub(crate) fn ref_to(h: &str) -> Expr {
    Expr::new(ExprKind::Ref { h: h.to_string(), d: None })
}

/// An empty dictionary, for a handler parameter no dictionary fills (a `Request`, or the
/// value a guard passes on).
fn no_dict() -> Expr {
    Expr::new(ExprKind::Derive { trait_: "Handler".into(), ty: Type::Unit, d: vec![] })
}

/// The `:name` and `*name` parameters of a route's pattern (`GET /notes/:id`).
fn pattern_params(key: &str) -> Vec<&str> {
    let pattern = key.split_once(' ').map(|(_, p)| p).unwrap_or_default();
    pattern.split('/').filter_map(|s| s.strip_prefix(':').or_else(|| s.strip_prefix('*'))).collect()
}

/// Whether a handler takes the parts of the path and the body by place, each a `Text` or an `Int`,
/// or the whole `Request`. Any other says with the types of its parameters where each comes from.
pub(crate) fn by_place(params: &[Type]) -> bool {
    matches!(params, [Type::Request]) || params.iter().all(|p| matches!(p, Type::Text | Type::Int))
}

/// What an error says in one line, with its notes.
fn said(e: &ShadowError) -> String {
    std::iter::once(e.message()).chain(e.notes.iter().cloned()).collect::<Vec<_>>().join("; ")
}

impl<'a, 'e> Handlers<'a, 'e> {
    pub fn new(cb: &'a Codebase, ns: &'a NsMap, base: &'a EnvBase, env: &'a Env<'e>) -> Handlers<'a, 'e> {
        Handlers { cb, ns, base, env, names: cb.names(ns), left: OnceCell::new() }
    }

    /// The impl of `trait_` that code gets for a `t`, by the checker's rules.
    fn own_impl(&self, trait_: &str, t: &Type) -> Option<Impl> {
        let (name, h) = self.env.own_impl(trait_, t)?;
        let d = self.cb.try_def(&h)?;
        let bounded = d.as_term()?.tparams.iter().flatten().any(|p| p.bounds.as_ref().is_some_and(|b| !b.is_empty()));
        Some(Impl { h, name, bounded })
    }

    /// That the program's impl of `trait_` for `t`, or for a type inside it, is still for an earlier
    /// version of that, if it is. `has`: the dictionary that a route has without it. No route
    /// quietly goes by that in its place, as no code does.
    fn left_behind(&self, trait_: &str, t: &Type, has: Option<&Expr>) -> Option<String> {
        let left = self.left.get_or_init(|| self.cb.left_behind(self.ns));
        let name = self.cb.passed_over(left, trait_, t, has)?;
        Some(format!("`{name}` is still for an earlier version of its type; change it, or delete it with `shadow delete {name}`"))
    }

    pub fn name(&self, h: &str) -> String {
        self.names.term(h).unwrap_or_else(|| short_hash(h))
    }

    pub fn show(&self, t: &Type) -> String {
        print_type(t, &self.names, None, &[])
    }

    /// Why a route can't answer with what `h` gives back, its handler, or a guard or layer in front
    /// of that (`kind`): there is secret data in it. An edit refuses the same where code makes the
    /// route. This is for a `--route`, and for an impl that was changed since.
    pub fn answers_secrets(&self, kind: &str, h: &str) -> Option<String> {
        let d = self.cb.try_def(h)?;
        let t = d.as_term()?;
        let Type::Fn { ret, .. } = &t.sig else { return None };
        let why = if t.labels.as_ref().and_then(|l| l.ret).is_some_and(|l| l > Label::Personal) {
            "its result is labelled @Secret".to_string()
        } else {
            let (what, _) = labels::answered(ret, kind == "guard", self.env).into_iter().find(|(_, l)| *l > Label::Personal)?;
            let name = what.show(&|h| Some(shadow_lang::typecheck::TypeEnv::type_name(self.env, h))).unwrap_or_default();
            if matches!(what, labels::Source::Impl(_)) { format!("the impl for {name} gives it out") } else { format!("it holds {name}") }
        };
        Some(format!(
            "the {kind} {} answers with secret data: {why}; leave it out, or say why it may leave with asPublic(Response.json(200, value), \"reason\")",
            self.name(h)
        ))
    }

    /// How the value of `h`, the handler of `route`, is answered where it returns `ret`, or all
    /// that stands in the way. `at`: where the messages say that the route is.
    pub fn answered(&self, route: &str, at: &str, h: &str, ret: &Type) -> Result<Answered, Vec<String>> {
        let mut problems: Vec<String> = self.answers_secrets("handler", h).map(|m| format!("{at}: {m}")).into_iter().collect();
        let mut out = Answered::default();
        let unanswered = |why: String| format!("{at}: what the handler {} returns can't be answered: {why}", self.name(h));
        for (role, t, own) in answers_own(ret) {
            let i = self.own_impl("Respond", own);
            problems.extend(self.left_behind("Respond", own, i.as_ref().map(|i| ref_to(&i.h)).as_ref()).map(unanswered));
            let Some(i) = i else { continue };
            if i.bounded {
                problems.push(format!(
                    "{route} answers through {}, which has trait bounds of its own; a route has no dictionaries to give it, so write an impl for the concrete type",
                    i.name
                ));
            }
            out.through.push((role, respond_dict(t, ref_to(&i.h))));
            out.impls.push(format!("{role} {}", i.name));
        }
        let has = |role: &str| out.through.iter().any(|(r, _)| *r == role);
        problems.extend(return_problem(route, ret, has("err"), &|t| self.show(t)));
        if let Some((role, t)) = answers_json(ret).filter(|(role, _)| !has(role)) {
            match self.cb.dictionary(self.ns, self.base, "Encode", t, &self.name(h)) {
                Ok(d) => {
                    problems.extend(self.left_behind("Encode", t, Some(&d)).map(unanswered));
                    if plain_encode(&d).is_none() {
                        out.through.insert(0, (role, d));
                    }
                }
                Err(e) => problems.push(unanswered(said(&e))),
            }
        }
        if problems.is_empty() { Ok(out) } else { Err(problems) }
    }

    /// The dictionaries `Router.serve` fills a handler's parameters with, one per parameter, and
    /// what they read, for the evidence. The first parameter is the guard's value when a guard is
    /// in front of the handler (`guard`: what it passes on); the others are `Body<T>` (the JSON
    /// body, through `Decode`), `Query<T>`, `Path<T>`, `FormBody<T>` (through `Form`), `Request`, or
    /// a type with an `impl Extract`. The fields of `Path<T>` must be the route's own parameters.
    pub fn extractors(&self, key: &str, params: &[Type], guard: Option<&Type>) -> Result<(Vec<Expr>, Vec<String>), String> {
        let show = |t: &Type| self.show(t);
        let mut out = vec![];
        let mut reads = vec![];
        for (i, p) in params.iter().enumerate() {
            if i == 0
                && let Some(c) = guard
            {
                if p != c {
                    return Err(format!("takes {} first, but the guard in front of it passes on {}", show(p), show(c)));
                }
                out.push(no_dict());
                continue;
            }
            let wrapped = shadow_runtime::router::wrapper(p);
            let own = if wrapped.is_none() { self.own_impl("Extract", p) } else { None };
            if wrapped.is_none()
                && let Some(why) = self.left_behind("Extract", p, own.as_ref().map(|i| ref_to(&i.h)).as_ref())
            {
                return Err(format!("takes {}: {why}", show(p)));
            }
            let inner = match p {
                Type::Named { args: Some(a), .. } if wrapped.is_some() => a[0].clone(),
                _ => Type::Unit,
            };
            match (p, wrapped, own) {
                (Type::Request, ..) => {
                    reads.push("the request".into());
                    out.push(no_dict());
                }
                (_, Some(w), _) => {
                    let trait_ = if w == "Body" { "Decode" } else { "Form" };
                    let d = self.cb.dictionary(self.ns, self.base, trait_, &inner, &format!("{w}<{}>", show(&inner)));
                    let d = d.map_err(|e| format!("reads {}: {}", show(p), said(&e)))?;
                    if let Some(why) = self.left_behind(trait_, &inner, Some(&d)) {
                        return Err(format!("reads {}: {why}", show(p)));
                    }
                    // An impl of its own reads what it wants, and not always the fields.
                    let by_fields = matches!(d.k, ExprKind::Derive { .. });
                    out.push(d);
                    if w == "Path" && by_fields {
                        let have = pattern_params(key);
                        let fields: Vec<String> = match &inner {
                            Type::Named { h, .. } => match self.cb.try_def(h).as_deref() {
                                Some(Def::Type(td)) => td.record.iter().flatten().map(|(n, _)| n.clone()).collect(),
                                _ => vec![],
                            },
                            _ => vec![],
                        };
                        let missing: Vec<&String> = fields.iter().filter(|f| !have.contains(&f.as_str())).collect();
                        if !missing.is_empty() {
                            let names: Vec<String> = missing.iter().map(|m| format!(":{m}")).collect();
                            let has = if have.is_empty() { "none".to_string() } else { have.iter().map(|h| format!(":{h}")).collect::<Vec<_>>().join(", ") };
                            return Err(format!("reads {} from the path, but the route has no {} (it has {has})", show(p), names.join(", ")));
                        }
                    }
                    let what = match w {
                        "Body" => "body",
                        "Query" => "query",
                        "Path" => "path",
                        _ => "form",
                    };
                    reads.push(format!("{what} {}", show(&inner)));
                }
                (_, _, Some(own)) => {
                    if own.bounded {
                        return Err(format!("takes {} through {}, which has trait bounds of its own; write an impl for the concrete type", show(p), own.name));
                    }
                    reads.push(show(p));
                    out.push(ref_to(&own.h));
                }
                (Type::Text | Type::Int, ..) => return Err(self.not_by_place(key, params, p)),
                _ if i == 0 => {
                    return Err(format!(
                        "takes {} first, but no guard (Route.with) is in front of it to pass one on, and {} has no `impl Extract`",
                        show(p),
                        show(p)
                    ));
                }
                _ => {
                    return Err(format!(
                        "takes {}, which no extractor fills: use Body<T>, Query<T>, Path<T>, FormBody<T>, Request, or a type with `impl Extract`",
                        show(p)
                    ));
                }
            }
        }
        Ok((out, reads))
    }

    /// Why a handler can't take `p`, a `Text` or an `Int`, next to typed parameters.
    fn not_by_place(&self, key: &str, params: &[Type], p: &Type) -> String {
        let other = params.iter().find(|p| !matches!(p, Type::Text | Type::Int)).map(|t| self.show(t)).unwrap_or_default();
        let names = pattern_params(key);
        let instead = match names.first() {
            None => "for the body as it came, take `req: Request` and use `Request.body(req)`".to_string(),
            Some(first) => {
                let int = |i: usize| matches!(params.get(i), Some(Type::Int));
                let fields: Vec<String> = names.iter().enumerate().map(|(i, n)| format!("{n}: {}", if int(i) { "Int" } else { "Text" })).collect();
                format!("with `type At = {{ {} }}`, take `at: Path<At>` and read `at.value.{first}`", fields.join(", "))
            }
        };
        format!("takes {} next to {other}, and only a handler that takes nothing else gets parts of the path or the body by place: {instead}", self.show(p))
    }
}
