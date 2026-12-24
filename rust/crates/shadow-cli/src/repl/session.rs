//! What a prompt knows: the project's code with what was typed on top of it, the values that have
//! names, and the fakes that all of it runs against. Nothing here writes to the project.

use crate::workspace::{R, Workspace, err, err_help};
use serde_json::{Value as Json, json};
use shadow_codebase::prompt::{Checked, Named, Place};
use shadow_codebase::{Codebase, DocMap, EditRequest, Kind, NsMap, PatchOp};
use shadow_core::ast::{Def, Type};
use shadow_core::error::{Pos, ShadowError, Span};
use shadow_core::log::Line;
use shadow_core::text::plain;
use shadow_lang::core::{builtin_typedef, direct_deps, is_builtin_typedef, map_type, walk_type};
use shadow_lang::print::print_type;
use shadow_lang::surface::{Import, ParsedFile, SExpr, SExprKind, SStmt};
use shadow_lang::{Typed, parse_typed};
use shadow_lsp::doc::OverlayStore;
use shadow_lsp::names::{self, Is, Name};
use shadow_runtime::handlers::{Config, FrozenDefs, logged};
use shadow_runtime::{Defs, EffectEvent, Runtime, RuntimeOptions, TestHandler, Value, show_value, to_json};
use shadow_store::ObjectStore;
use shadow_tools::docview;
use shadow_tools::nav::Navigator;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

/// What the value of the last expression is called.
pub const LAST: &str = "it";
/// What an expression is called where it failed.
const TYPED: &str = "typed";
/// How often a Hub is asked whether the branch has moved. A store on this machine always is.
const ASK_A_HUB: Duration = Duration::from_secs(30);

/// Of at most so many names, their docs are looked up as well.
const FEW: usize = 30;

/// Where the `use` lines are that were typed before: above what is typed now.
const BEFORE: Pos = Pos { line: 0, col: 1 };

/// The definitions that run here: more of them each time something is typed, for fakes that stay.
struct Growing(RwLock<Arc<FrozenDefs>>);

impl Growing {
    fn now(&self) -> Arc<FrozenDefs> {
        self.0.read().unwrap().clone()
    }
}

impl Defs for Growing {
    fn get(&self, h: &str) -> Result<Arc<Def>, Box<ShadowError>> {
        self.now().get(h)
    }
    fn asset_bytes(&self, sha: &str) -> Result<Option<Vec<u8>>, Box<ShadowError>> {
        self.now().asset_bytes(sha)
    }
    fn shape_tags(&self, t: &Type) -> Vec<String> {
        self.now().shape_tags(t)
    }
}

/// A definition that was typed, and isn't in the project.
#[derive(Clone)]
struct Defined {
    name: String,
    source: String,
}

/// A value that came out of what was typed.
pub struct Answer {
    /// What it is called from now on, if a `let` named it.
    pub name: Option<String>,
    pub value: Value,
    /// Its type, and the effects that the code has, as code writes them.
    pub ty: String,
    pub effects: Vec<String>,
    /// What was done, each with its arguments and what came of it, and what was logged.
    pub did: Vec<Json>,
    pub logged: Vec<Line>,
}

impl Answer {
    /// The value as people read it. Of a text, the text, if `raw`.
    pub fn shown(&self, raw: bool) -> String {
        match self.value.as_str() {
            Some(s) if raw => s.to_string(),
            _ => show_value(&self.value),
        }
    }

    /// `Int / {Log}`
    pub fn is(&self) -> String {
        if self.effects.is_empty() { self.ty.clone() } else { format!("{} / {{{}}}", self.ty, self.effects.join(", ")) }
    }

    pub fn to_json(&self) -> Json {
        let mut out = json!({ "value": to_json(&self.value), "type": self.ty, "performs": self.effects, "effects": self.did });
        if let Some(name) = &self.name {
            out["name"] = json!(name);
        }
        out
    }
}

/// What came of something that was typed.
pub enum Outcome {
    Value(Answer),
    /// A name, and what it is now: `fn(Int) -> Int`.
    Defined(String, String),
    /// A test, and whether it passes.
    Test(String, bool),
    /// Something that whoever typed it should know.
    Note(String),
}

impl Outcome {
    pub fn to_json(&self) -> Json {
        match self {
            Outcome::Value(a) => a.to_json(),
            Outcome::Defined(name, is) => json!({ "defined": name, "is": is }),
            Outcome::Test(name, passed) => json!({ "test": name, "passed": passed }),
            Outcome::Note(said) => json!({ "note": said }),
        }
    }
}

/// What code that isn't sent yet comes to.
#[derive(Clone, Debug, PartialEq)]
pub enum Looks {
    /// Its last expression has this type and these effects.
    Is(String),
    Wrong(Box<ShadowError>),
    /// Nothing to say of it: it isn't whole, or has no value.
    Nothing,
}

pub struct Session {
    pub cb: Codebase,
    store: Arc<dyn ObjectStore>,
    pub branch: String,
    author: String,
    config: Config,
    /// The version of the branch that this is on top of, and when that was last asked.
    base: String,
    asked: Instant,
    every: Duration,
    pub place: Place,
    pub imports: Vec<Import>,
    defined: Vec<Defined>,
    given: Vec<(Named, Value)>,
    defs: Arc<Growing>,
    fakes: Arc<TestHandler>,
    /// The docs of the branch, once somebody asked for some.
    docs: Option<DocMap>,
    /// Whether the docs of std are at hand. Working them out can take a while, so the prompt does
    /// that aside, and says less until then.
    std_docs: Arc<AtomicBool>,
}

/// Fakes that hold nothing yet.
fn fakes(defs: &Arc<Growing>, config: &Config) -> Arc<TestHandler> {
    Arc::new(TestHandler::new(Some(defs.clone() as Arc<dyn Defs>)).with_config(config.clone()))
}

impl Session {
    pub async fn new(ws: &Workspace, branch: &str, config: Config) -> R<Session> {
        let store: Arc<dyn ObjectStore> = ws.store.clone();
        let mut cb = Codebase::new(Arc::new(OverlayStore::new(store.clone())));
        let base = cb.ns_hash_of(branch).await?;
        let ns = cb.get_ns(&base).await?;
        let place = cb.place(ns).await?;
        let defs = Arc::new(Growing(RwLock::new(FrozenDefs::of(&cb))));
        let fakes = fakes(&defs, &config);
        let every = if ws.hub.is_some() { ASK_A_HUB } else { Duration::ZERO };
        let (branch, author) = (branch.to_string(), ws.identity.clone());
        Ok(Session {
            cb,
            store,
            branch,
            author,
            config,
            base,
            asked: Instant::now(),
            every,
            place,
            imports: vec![],
            defined: vec![],
            given: vec![],
            defs,
            fakes,
            docs: None,
            std_docs: Arc::default(),
        })
    }

    pub fn ns(&self) -> &NsMap {
        &self.place.ns
    }

    /// The names of values, each with its type.
    pub fn values(&self) -> impl Iterator<Item = &Named> {
        self.given.iter().map(|(n, _)| n)
    }

    /// The type of a value as code writes it.
    pub fn shown(&self, v: &Named) -> String {
        print_type(&v.ty, &self.cb.naming(self.ns()).of(&self.cb, ""), None, &[])
    }

    /// What was typed to define `name`.
    pub fn source_of(&self, name: &str) -> Option<&str> {
        self.defined.iter().find(|d| d.name == name).map(|d| d.source.as_str())
    }

    /// The names that were defined here and aren't saved, in that order.
    pub fn unsaved(&self) -> Vec<&str> {
        self.defined.iter().map(|d| d.name.as_str()).collect()
    }

    /// Forget all that was typed, and what the fakes hold.
    pub async fn reset(&mut self) -> R<()> {
        self.base = self.branch_now().await?;
        let ns = self.cb.get_ns(&self.base).await?;
        self.place = self.cb.place(ns).await?;
        (self.imports, self.defined, self.given) = Default::default();
        self.fakes = fakes(&self.defs, &self.config);
        Ok(())
    }

    /// The version that the project's branch is at. What is typed here never moves it.
    async fn branch_now(&mut self) -> R<String> {
        self.asked = Instant::now();
        Codebase::new(self.store.clone()).ns_hash_of(&self.branch).await
    }

    /// Follow the branch, with what was typed on top. Says so if that no longer fits.
    pub async fn follow(&mut self) -> R<Option<String>> {
        if self.asked.elapsed() < self.every {
            return Ok(None);
        }
        let now = self.branch_now().await?;
        if now == self.base {
            return Ok(None);
        }
        let mut ns = self.cb.get_ns(&now).await?;
        (self.base, self.docs) = (now, None);
        if !self.defined.is_empty() {
            let source = self.sources(|_| true);
            match self.cb.compute_edit(&ns, &self.request(source)).await {
                Ok(edited) => ns = edited.ns,
                Err(e) => {
                    let what = format!("{} has changed, and what you defined no longer fits it, so you go on with the earlier version", self.branch);
                    return Ok(Some(format!("{what}: {}", first_of(&e).0)));
                }
            }
        }
        Ok(self.move_to(ns).await?.into_iter().next())
    }

    /// Go on in `ns`. What can't come along is gone, and said.
    async fn move_to(&mut self, ns: NsMap) -> R<Vec<String>> {
        let before = std::mem::replace(&mut self.place, self.cb.place(ns).await?).ns;
        let after = &self.place.ns;
        let mut said = vec![];
        // A value of a type that is another one now.
        let named: HashSet<&str> = before.values().map(String::as_str).collect();
        let here: HashSet<&str> = after.values().map(String::as_str).collect();
        let is_old = |t: &Type| {
            let mut old = false;
            walk_type(t, &mut |t| {
                if let Type::Named { h, .. } = t {
                    old |= !is_builtin_typedef(h) && named.contains(h.as_str()) && !here.contains(h.as_str());
                }
            });
            old
        };
        let gone: Vec<String> = self.given.iter().filter(|(n, _)| is_old(&n.ty)).map(|(n, _)| n.name.clone()).collect();
        self.given.retain(|(n, _)| !gone.contains(&n.name));
        let told: Vec<String> = gone.iter().filter(|n| *n != LAST).map(|n| format!("`{n}`")).collect();
        if !told.is_empty() {
            let its = if told.len() == 1 { "is gone: its type has" } else { "are gone: their types have" };
            said.push(format!("{} {its} changed", told.join(", ")));
        }
        // The fake tables hold keys and rows as they were.
        let held = |ns: &NsMap| -> HashMap<String, [Type; 2]> {
            let tables = ns.values().filter(|h| self.cb.kind_of(h) == Some(Kind::Table)).filter_map(|h| self.cb.try_def(h));
            let types = tables.filter_map(|d| if let Def::Table(t) = &*d { Some((t.name.clone(), [t.key.clone(), t.row.clone()])) } else { None });
            types.collect()
        };
        let (was, is) = (held(&before), held(after));
        if was.iter().any(|(made, types)| is.get(made).is_some_and(|now| now != types)) {
            self.fakes = fakes(&self.defs, &self.config);
            said.push("the keys or rows of a table have another type now, so all tables are empty again".into());
        }
        Ok(said)
    }

    fn request(&self, source: String) -> EditRequest {
        EditRequest { source: Some(source), imports: self.imports.clone(), author: self.author.clone(), skip_docs: true, ..Default::default() }
    }

    /// The text of the unsaved definitions that `keep` takes.
    fn sources(&self, keep: impl Fn(&str) -> bool) -> String {
        let kept = self.defined.iter().filter(|d| keep(&d.name));
        kept.map(|d| d.source.as_str()).collect::<Vec<_>>().join("\n\n")
    }

    /// Run what was typed, and hand on what comes of it as it comes.
    pub async fn enter(&mut self, text: &str, tell: &mut dyn FnMut(Outcome)) -> R<()> {
        let source = |mut e: Box<ShadowError>| {
            e.source.get_or_insert_with(|| text.to_string());
            e
        };
        match parse_typed(text).map_err(source)? {
            Typed::File(file) => self.define(text, file, tell).await.map_err(source),
            Typed::Statements(all) => {
                for s in all {
                    self.run(text, s, tell).await.map_err(source)?;
                }
                Ok(())
            }
        }
    }

    async fn define(&mut self, text: &str, file: ParsedFile, tell: &mut dyn FnMut(Outcome)) -> R<()> {
        // A later `use` line says again what a name stands for.
        let mut req = self.request(text.to_string());
        req.imports.retain(|i| file.imports.iter().all(|new| new.short != i.short));
        let kept = req.imports.clone();
        let edited = self.cb.compute_edit(&self.place.ns, &req).await?;
        let new: Vec<String> = edited
            .ops
            .iter()
            .filter_map(|op| match op {
                PatchOp::Add { name, .. } | PatchOp::Replace { name, .. } => Some(name.clone()),
                _ => None,
            })
            .chain(edited.unchanged.iter().cloned())
            .collect();
        let lost = self.move_to(edited.ns).await?;
        self.imports = kept;
        self.imports.extend(file.imports.iter().map(|i| Import { pos: BEFORE, ..i.clone() }));
        for d in pieces(text, &file) {
            self.defined.retain(|old| old.name != d.name);
            self.defined.push(d);
        }
        for name in &new {
            let Some(h) = self.place.ns.get(name).cloned() else { continue };
            let d = self.cb.get_def(&h).await?;
            if let Def::Test(_) = &*d {
                let passed = matches!(self.call(&h, vec![], Some(name)).await?.0, Value::Bool(true));
                tell(Outcome::Test(name.clone(), passed));
                continue;
            }
            let naming = self.cb.naming(&self.place.ns);
            tell(Outcome::Defined(name.clone(), Navigator::sig_of(&self.cb, &naming, &d, name)));
        }
        for i in &file.imports {
            tell(Outcome::Note(format!("`{}` is `{}` from now on", i.short, i.full)));
        }
        for t in &edited.todos {
            let why = t.error.strip_prefix(&format!("{}: ", t.name)).unwrap_or(&t.error);
            tell(Outcome::Note(format!("{} still uses the old version: {why}", t.name)));
        }
        for h in &edited.holes {
            tell(Outcome::Note(format!("?{} in {} has type {}", h.name, h.def, h.ty)));
        }
        lost.into_iter().for_each(|said| tell(Outcome::Note(said)));
        Ok(())
    }

    async fn run(&mut self, text: &str, s: SStmt, tell: &mut dyn FnMut(Outcome)) -> R<()> {
        match s {
            SStmt::Expr { e, .. } => {
                let (answer, checked) = self.value_of(text, &e).await?;
                if !checked.is_open() && !matches!(checked.ty, Type::Unit) && !self.place.ns.contains_key(LAST) {
                    self.give(LAST, &checked, answer.value.clone());
                }
                tell(Outcome::Value(answer));
            }
            SStmt::Let { ref name, .. } if name == "_" => {
                let SStmt::Let { value, .. } = s else { return Ok(()) };
                self.value_of(text, &value).await?;
            }
            SStmt::Let { ref name, pos, .. } => {
                let (name, e) = (name.clone(), only(s.clone(), name, pos));
                let (mut answer, checked) = self.value_of(text, &e).await?;
                if checked.is_open() {
                    let help = format!("say what it is, as in `let {name}: List<Int> = ..`");
                    let mut e = err_help("type", format!("nothing says what type `{name}` has: `{}`", answer.ty), "S0308", &[&help]);
                    e.pos = Some(pos);
                    return Err(e);
                }
                self.give(&name, &checked, answer.value.clone());
                answer.name = Some(name);
                tell(Outcome::Value(answer));
            }
            SStmt::LetFields { ref fields, ref value, pos, .. } => {
                // Its value is worked out once, and then each field is taken from it.
                const WHOLE: &str = "the record";
                let (answer, checked) = self.value_of(text, value).await?;
                self.give(WHOLE, &checked, answer.value.clone());
                let mut found = vec![];
                for (_, name, _) in fields {
                    let whole = SExpr::new(SExprKind::Path { parts: vec![WHOLE.into()] }, value.first());
                    let s = SStmt::LetFields { fields: fields.clone(), value: whole, pos, end: None };
                    match self.value_of(text, &only(s, name, pos)).await {
                        Ok(field) => found.push((name, field)),
                        Err(e) => {
                            self.given.retain(|(n, _)| n.name != WHOLE);
                            return Err(e);
                        }
                    }
                }
                self.given.retain(|(n, _)| n.name != WHOLE);
                let mut first = Some(answer);
                for (name, (mut field, checked)) in found {
                    self.give(name, &checked, field.value.clone());
                    field.name = Some(name.clone());
                    if let Some(whole) = first.take() {
                        (field.logged, field.did, field.effects) = (whole.logged, whole.did, whole.effects);
                    }
                    tell(Outcome::Value(field));
                }
            }
            SStmt::LetElse { pos, .. } => {
                let help = "use `match` to look inside, or give the whole value a name";
                let mut e = err_help("usage", "there is no block here that `else` could leave", "S0801", &[help]);
                e.pos = Some(pos);
                return Err(e);
            }
        }
        Ok(())
    }

    /// `name` stands for this value from now on.
    fn give(&mut self, name: &str, c: &Checked, value: Value) {
        self.given.retain(|(n, _)| n.name != name);
        self.given.push((Named { name: name.into(), ty: c.ty.clone(), label: c.label }, value));
    }

    async fn check(&mut self, text: &str, e: &SExpr) -> R<Checked> {
        let given: Vec<Named> = self.given.iter().map(|(n, _)| n.clone()).collect();
        self.cb.check_typed(&self.place, &self.imports, &given, e, text).await
    }

    async fn value_of(&mut self, text: &str, e: &SExpr) -> R<(Answer, Checked)> {
        let checked = self.check(text, e).await?;
        let h = self.cb.put_typed(&checked).await?;
        let args = self.given.iter().map(|(_, v)| v.clone()).collect();
        let (value, events) = self.call(&h, args, None).await?;
        let naming = self.cb.naming(&self.place.ns);
        let did = events.iter().map(|e| json!({ "op": e.op, "args": e.args.iter().map(to_json).collect::<Vec<_>>(), "result": to_json(&e.result) }));
        let answer = Answer {
            name: None,
            value,
            ty: checked.shown(&self.cb, &naming),
            effects: checked.performs(&self.cb, &naming),
            did: did.collect(),
            logged: events.iter().filter_map(|e| logged(&e.op, &e.args)).collect(),
        };
        Ok((answer, checked))
    }

    /// Call the function `h` against the fakes. `name`: what it is called, if it has a name.
    async fn call(&mut self, h: &str, args: Vec<Value>, name: Option<&str>) -> R<(Value, Vec<EffectEvent>)> {
        self.cb.storage_closure([h]).await?;
        *self.defs.0.write().unwrap() = FrozenDefs::of(&self.cb);
        let fuel = self.cb.def(h).as_term().map(|d| shadow_runtime::eval::fuel_by_hand(&d.sig));
        let (defs, handler, hash) = (self.defs.clone(), self.fakes.clone(), h.to_string());
        let run = tokio::task::spawn_blocking(move || {
            let rt = Runtime::new(defs, RuntimeOptions { handler, granted: None, fuel });
            let v = rt.call(&hash, args);
            (v, rt.events())
        });
        let (ran, events) = run.await.map_err(|e| err("runtime", e.to_string()))?;
        match ran {
            Ok(v) => Ok((v, events)),
            Err(e) => {
                let mut ns = self.place.ns.clone();
                if name.is_none() {
                    ns.insert(TYPED.into(), h.into());
                }
                Err(self.cb.located(&ns, e, name.or(Some(TYPED))).await)
            }
        }
    }

    /// What `text` comes to, without running it.
    pub async fn look_at(&mut self, text: &str) -> Looks {
        let typed = match parse_typed(text) {
            Ok(typed) => typed,
            Err(e) if shadow_lang::goes_on(text, &e) => return Looks::Nothing,
            Err(e) => return Looks::Wrong(e),
        };
        match typed {
            Typed::File(_) => match self.cb.compute_edit(&self.place.ns, &self.request(text.into())).await {
                Ok(_) => Looks::Nothing,
                Err(e) => Looks::Wrong(e),
            },
            Typed::Statements(all) => {
                // What a `let` here names, those after it can use: as one block, they are checked at once.
                let names: Vec<String> = all.iter().filter_map(|s| if let SStmt::Let { name, .. } = s { Some(name.clone()) } else { None }).collect();
                let Some(last) = all.last().cloned() else { return Looks::Nothing };
                let (before, result) = match last {
                    SStmt::Expr { e, .. } => (all[..all.len() - 1].to_vec(), Some(Box::new(e))),
                    _ => (all, names.last().filter(|n| *n != "_").map(|n| Box::new(path(n, Pos::new(1, 1))))),
                };
                let block = SExpr::new(SExprKind::Block { stmts: before, result }, Pos::new(1, 1));
                match self.check(text, &block).await {
                    Ok(c) => {
                        let naming = self.cb.naming(&self.place.ns);
                        let (ty, effects) = (c.shown(&self.cb, &naming), c.performs(&self.cb, &naming));
                        Looks::Is(if effects.is_empty() { ty } else { format!("{ty} / {{{}}}", effects.join(", ")) })
                    }
                    Err(e) => Looks::Wrong(e),
                }
            }
        }
    }

    /// The names that begin with `prefix`, as an editor offers them: what was named here first, then
    /// the project's own, and the libraries' and the language's after those.
    pub fn names(&self, prefix: &str) -> Vec<Name> {
        let named = |label: String, detail: String| Name { label, is: Is::Function, detail, full: None };
        if let Some((value, field)) = prefix.rsplit_once('.')
            && let Some(ty) = self.type_of(value)
        {
            let fields = self.fields(&ty).into_iter().filter(|(f, _)| f.starts_with(field));
            let naming = self.cb.naming(self.ns());
            return fields.map(|(f, t)| named(format!("{value}.{f}"), print_type(&t, &naming.of(&self.cb, ""), None, &[]))).collect();
        }
        let own = self.given.iter().rev().filter(|(n, _)| n.name.starts_with(prefix)).map(|(n, _)| named(n.name.clone(), self.shown(n)));
        let mut all = names::beginning(&self.cb, self.ns(), &self.imports, prefix);
        let place = |n: &Name| {
            let library =
                n.full.as_ref().is_none_or(|f| f.split_once('.').is_some_and(|(head, _)| self.ns().get(head).is_some_and(|h| self.cb.is_lib_hash(h))));
            (library, !n.label.starts_with(prefix), n.label.clone())
        };
        all.sort_by_cached_key(place);
        all.dedup_by(|a, b| a.label == b.label);
        own.chain(all).collect()
    }

    /// The type of `user.address`, where `user` is a value that has a name here.
    fn type_of(&self, path: &str) -> Option<Type> {
        let mut parts = path.split('.');
        let first = parts.next()?;
        let ty = self.given.iter().find(|(n, _)| n.name == first)?.0.ty.clone();
        parts.try_fold(ty, |t, field| Some(self.fields(&t).into_iter().find(|(f, _)| f == field)?.1))
    }

    /// The fields that a value of this type has.
    fn fields(&self, t: &Type) -> Vec<(String, Type)> {
        let Type::Named { h, args } = t else { return vec![] };
        let td = match builtin_typedef(h) {
            Some(t) => Arc::new(t.as_ref().clone()),
            None => match self.cb.try_def(h).as_deref() {
                Some(Def::Type(t)) if t.opaque.is_none() => t.clone(),
                _ => return vec![],
            },
        };
        let here = |t: Type| match t {
            Type::Param { i } => args.as_ref().and_then(|a| a.get(i as usize)).cloned().unwrap_or(Type::Param { i }),
            Type::SelfRef { args } => Type::Named { h: h.clone(), args },
            t => t,
        };
        td.record.iter().flatten().map(|(f, t)| (f.clone(), map_type(t.clone(), &mut |t| here(t)))).collect()
    }

    /// The names that begin with `prefix`, each with its type and, while there are few, what it is for.
    pub async fn offered(&mut self, prefix: &str) -> Vec<(String, String)> {
        let names = self.names(prefix);
        let few = names.len() <= FEW;
        let mut out = vec![];
        for n in names {
            let does = if few { self.does(&n).await } else { String::new() };
            let is = n.detail.strip_prefix("builtin ").unwrap_or(&n.detail);
            let says = if does.is_empty() { is.to_string() } else { format!("{is} · {does}") };
            out.push((n.label, says));
        }
        out
    }

    /// Get the docs of std ready. The thread it runs on has a big stack.
    pub fn bring_docs(&self) {
        let ready = self.std_docs.clone();
        let bring = async move { ready.store(shadow_libs::std_release().await.is_ok(), Ordering::Release) };
        let runtime = tokio::runtime::Handle::current();
        tokio::task::spawn_blocking(move || runtime.block_on(bring));
    }

    /// What `name` is, and what it is for.
    pub async fn about(&mut self, name: &str) -> Option<(String, String)> {
        let n = self.names(name).into_iter().find(|n| n.label == name).filter(|_| !name.is_empty())?;
        let does = self.does(&n).await;
        Some((format!("{} : {}", n.label, n.detail.strip_prefix("builtin ").unwrap_or(&n.detail)), does))
    }

    /// The first sentences of its docs.
    async fn does(&mut self, n: &Name) -> String {
        let Some(full) = &n.full else {
            return docview::builtin_doc(&n.label).map_or_else(String::new, |md| docview::show_text(&self.cb, &self.place.ns, &n.label, md).summary());
        };
        if self.ns().get(full).is_some_and(|h| self.cb.is_lib_hash(h)) {
            if !self.std_docs.load(Ordering::Acquire) {
                return String::new();
            }
            // Without them there is still the type to show.
            let _ = docview::use_toolchain_docs(&mut self.cb).await;
        }
        if self.docs.is_none() {
            self.docs = Some(self.cb.doc_map(&self.branch).await.unwrap_or_default());
        }
        let Some(map) = self.docs.clone() else { return String::new() };
        match self.cb.find_doc(&self.place.ns, &map, full).await {
            Ok(Some(found)) => docview::show_part(&self.cb, &self.place.ns, full, &found.obj.part).summary(),
            _ => String::new(),
        }
    }

    /// The unsaved definitions with these names, all if there are none, and what they need of the
    /// others: their names, and an edit that saves them.
    pub fn to_save(&self, names: &[String]) -> R<(Vec<String>, EditRequest)> {
        let unsaved = self.unsaved();
        if let Some(other) = names.iter().find(|n| !unsaved.contains(&n.as_str())) {
            let known = if unsaved.is_empty() { "you haven't defined anything here yet".into() } else { format!("defined here: {}", unsaved.join(", ")) };
            let value = self.values().any(|v| v.name == *other);
            let why = if value { "`let` names a value, and a project keeps definitions: write a `fn` that gives it" } else { &known };
            return Err(err_help("missing", format!("`{other}` isn't defined here"), "S0504", &[why]));
        }
        let ns = self.ns();
        let mut take: HashSet<&str> = if names.is_empty() { unsaved.iter().copied().collect() } else { names.iter().map(String::as_str).collect() };
        let mut todo: Vec<&str> = take.iter().copied().collect();
        while let Some(n) = todo.pop() {
            let Some(d) = ns.get(n).and_then(|h| self.cb.try_def(h)) else { continue };
            let (terms, types) = direct_deps(&d);
            let needs = |o: &&str| ns.get(*o).is_some_and(|h| terms.contains(h) || types.contains(h));
            for other in unsaved.iter().copied().filter(needs) {
                if take.insert(other) {
                    todo.push(other);
                }
            }
        }
        let taken = unsaved.iter().filter(|n| take.contains(*n)).map(|n| n.to_string()).collect();
        Ok((taken, EditRequest { skip_docs: false, ..self.request(self.sources(|n| take.contains(n))) }))
    }

    /// These are in the project now.
    pub async fn saved(&mut self, names: &[String]) -> R<Option<String>> {
        self.defined.retain(|d| !names.contains(&d.name));
        self.asked = Instant::now().checked_sub(self.every).unwrap_or(self.asked);
        self.follow().await
    }
}

/// The statement `s`, and then only what it calls `name`: a block that gives that.
fn only(s: SStmt, name: &str, pos: Pos) -> SExpr {
    SExpr::new(SExprKind::Block { stmts: vec![s], result: Some(Box::new(path(name, pos))) }, pos)
}

fn path(name: &str, pos: Pos) -> SExpr {
    SExpr::new(SExprKind::Path { parts: vec![name.into()] }, pos)
}

/// Each definition of `file` with its text: from the end of the one before it, so that what is
/// said above it comes along, without the `use` lines.
fn pieces(text: &str, file: &ParsedFile) -> Vec<Defined> {
    let byte = |p: Pos| byte_at(text, p);
    let mut out = vec![];
    let mut from = 0;
    for (what, span) in &file.places {
        let end = span.end.map_or(text.len(), byte);
        let shadow_lang::surface::DocTarget::Def { name } = what else { continue };
        let (start, mut above) = (byte(span.start), text[from..byte(span.start)].to_string());
        // The lines above it that are notes. Those before them are `use` lines, or empty.
        let notes: Vec<&str> = above.lines().rev().take_while(|l| l.trim_start().starts_with("//") || l.trim().is_empty()).collect();
        above = notes.into_iter().rev().filter(|l| !l.trim().is_empty()).map(|l| format!("{}\n", l.trim())).collect();
        out.push(Defined { name: name.clone(), source: format!("{above}{}", &text[start..end]) });
        from = end;
    }
    out
}

/// The byte that a place in `text` stands for. Its columns count UTF-16 units.
pub fn byte_at(text: &str, p: Pos) -> usize {
    let line: usize = text.split_inclusive('\n').take(p.line.saturating_sub(1) as usize).map(str::len).sum();
    let mut units = p.col.saturating_sub(1) as usize;
    let mut at = line;
    for c in text[line..].chars().take_while(|c| *c != '\n') {
        if units == 0 {
            break;
        }
        units = units.saturating_sub(c.len_utf16());
        at += c.len_utf8();
    }
    at
}

/// The first of the errors that `e` holds, in a line, and where it is.
pub fn first_of(e: &ShadowError) -> (String, Option<(Pos, Pos)>) {
    let inner = e.detail.get("errors").and_then(|x| x.get(0)).cloned().unwrap_or_else(|| e.to_json());
    let said = |k: &str| inner[k].as_str().map(|s| plain(s).lines().next().unwrap_or_default().to_string()).unwrap_or_default();
    let (message, label) = (said("message"), said("label"));
    // That two types differ is said by its label.
    let message = if message == "mismatched types" && !label.is_empty() { format!("{message}: {label}") } else { message };
    let span: Option<Span> = serde_json::from_value(inner["span"].clone()).ok();
    (message, span.map(|s| (s.start, s.end.unwrap_or(s.start))))
}
