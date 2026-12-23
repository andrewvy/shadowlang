//! Browser code of an app: `Island.of(init, update, view, input)` is a part of a page that the reader's browser runs. The
//! server sends the first view; from then on a script made from the three functions keeps the model and draws what changes.
//!
//! The script is a recipe's output like any other (`Derived.of`), with the work [WORK] and what it is made from as its input.
//! The work itself is `live/to_js.shd`, a translator from checked code to JavaScript, in Shadowlang. It and the part that
//! draws and hears events (`live/island.shd`) are here as checked code, in data/island.json (tests/it/live_script.rs in
//! shadow-libs writes it). Apps can't write a script for an island, nor name another one.

use crate::eval::{Defs, Error, R, Runtime, RuntimeOptions, fail, rt_error};
use crate::handlers::{FrozenDefs, NoEffects};
use crate::html::html;
use crate::value::*;
use serde_json::{Map, Value as J, json};
use shadow_core::ast::{Def, ExprKind};
use shadow_core::nested;
use shadow_lang::core::{builtin_typedef, direct_deps, walk_expr};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

/// The element an island is in. No program can make one by itself.
pub const TAG: &str = "live-island";
/// What stands for the hash of the work, in the recipe of an island's script.
pub const WORK: &str = "island";
/// Where an island's script is served, by its recipe's key.
pub const PREFIX: &str = "/_shadow/i/";
/// The declaration of the asset that a script is, which no program can name: only such an asset is served there.
pub const ASSET: &str = "island";

/// The steps that making a script may take.
const FUEL: i64 = 3_000_000_000;

const KIT: &str = include_str!("../data/island.json");

/// data/island.json.
struct Kit {
    /// The translator.
    defs: Arc<FrozenDefs>,
    to_js: String,
    /// What goes in beside the app's code: the part that draws, and the parts written by hand.
    program: Map<String, J>,
    /// Which one this is: scripts that another one made have other addresses.
    version: String,
}

fn kit() -> &'static Kit {
    static KIT_: OnceLock<Kit> = OnceLock::new();
    KIT_.get_or_init(|| {
        let mut j: J = nested::from_str(KIT).expect("data/island.json is JSON");
        let read = |d: &J| -> (String, Arc<Def>) {
            let core = nested::from_str(d["core"].as_str().unwrap_or_default()).expect("data/island.json holds definitions");
            (d["hash"].as_str().unwrap_or_default().to_string(), Arc::new(core))
        };
        let defs: HashMap<_, _> = j["translator"].as_array().into_iter().flatten().map(read).collect();
        Kit {
            defs: Arc::new(FrozenDefs(defs, None)),
            to_js: j["toJs"].as_str().unwrap_or_default().to_string(),
            program: j["program"].as_object_mut().map(std::mem::take).unwrap_or_default(),
            version: shadow_core::asset::sha256_hex(KIT.as_bytes()),
        }
    })
}

/// All that `entries` reach, types too, each as the translator reads it: its hash, and its checked core as JSON.
pub fn cores(defs: &dyn Defs, entries: &[String]) -> Result<Vec<J>, Error> {
    let mut out = vec![];
    each_core(defs, entries, &mut |h, d| {
        let core = serde_json::to_string(d).map_err(|e| rt_error("runtime", e.to_string()))?;
        out.push(json!({ "hash": h, "core": core }));
        Ok(())
    })?;
    Ok(out)
}

fn each_core(defs: &dyn Defs, entries: &[String], see: &mut dyn FnMut(&str, &Def) -> Result<(), Error>) -> Result<(), Error> {
    // What a type makes, and `==` on it, can come up without a name for it in the code.
    let mut todo: Vec<String> = ["Result", "Ordering"].map(String::from).into_iter().chain(entries.iter().rev().cloned()).collect();
    let mut seen = HashSet::new();
    while let Some(h) = todo.pop() {
        if !seen.insert(h.clone()) {
            continue;
        }
        let d = match builtin_typedef(&h) {
            Some(t) if t.opaque.is_none() && (t.record.is_some() || t.variants.is_some()) => Arc::new(Def::Type(t.clone())),
            Some(_) => continue,
            None => defs.get(&h)?,
        };
        see(&h, &d)?;
        let (terms, types) = direct_deps(&d);
        todo.extend(terms.into_iter().chain(types).filter(|h| !seen.contains(h)));
        // Those that call each other share a hash, and count.
        if let Some((comp, _)) = h.rsplit_once('.')
            && let Some(t) = d.as_term()
        {
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::CRef { i, .. } = &e.k {
                    todo.push(format!("{comp}.{i}"));
                }
            });
        }
    }
    Ok(())
}

/// The recipe of the script for these three functions.
pub fn recipe(init: &str, update: &str, view: &str) -> Result<DerivedVal, String> {
    DerivedVal::new(WORK.into(), Value::list([init, update, view, &kit().version].map(Value::text).into()))
}

/// The recipes of all the islands that `d` names.
pub fn recipes_in(h: &str, d: &Def) -> Vec<DerivedVal> {
    let mut out = vec![];
    let Some(t) = d.as_term() else { return out };
    walk_expr(&t.body, &mut |e| {
        let ExprKind::Call { f, args, .. } = &e.k else { return };
        if !matches!(&f.k, ExprKind::Builtin { name, .. } if name == "Island.of") {
            return;
        }
        let names = args.iter().take(3).map(|a| match &a.k {
            ExprKind::Ref { h, .. } => Some(h.clone()),
            ExprKind::CRef { i, .. } => h.rsplit_once('.').map(|(comp, _)| format!("{comp}.{i}")),
            _ => None,
        });
        if let Some([init, update, view]) = names.collect::<Option<Vec<_>>>().as_deref() {
            out.extend(recipe(init, update, view));
        }
    });
    out
}

/// What [recipe] is a recipe for: the script, or why there can't be one.
pub(crate) fn script(defs: &dyn Defs, input: &Value) -> Result<String, Error> {
    let kit = kit();
    let named: Vec<String> = input.as_list().unwrap_or_default().iter().filter_map(|v| v.as_str().map(String::from)).collect();
    let [app @ .., version] = &named[..] else { return Err(rt_error("runtime", "an island is made from three functions")) };
    if app.len() != 3 || *version != kit.version {
        return Err(rt_error("runtime", "this island's script is for another build of shadow"));
    }
    let mut code = vec![];
    let mut assets = vec![];
    each_core(defs, app, &mut |h, d| {
        if let Def::Type(t) = d
            && let Some(a) = &t.asset
        {
            assets.push(json!({ "name": h, "is": AssetVal { h: h.into(), meta: a.clone() }.url() }));
        }
        code.push((h.to_string(), serde_json::to_string(d).map_err(|e| rt_error("runtime", e.to_string()))?));
        Ok(())
    })?;
    let mut program = kit.program.clone();
    let entries = |more: &[String]| more.iter().map(|h| J::String(h.clone())).collect::<Vec<_>>();
    if let Some(J::Array(all)) = program.get_mut("entries") {
        all.extend(entries(app));
    }
    if let Some(J::Array(all)) = program.get_mut("defs") {
        let there: HashSet<String> = all.iter().filter_map(|d| d["hash"].as_str().map(String::from)).collect();
        all.extend(code.into_iter().filter(|(h, _)| !there.contains(h)).map(|(hash, core)| json!({ "hash": hash, "core": core })));
    }
    program.insert("assets".into(), J::Array(assets));
    let rt = Runtime::new(kit.defs.clone(), RuntimeOptions { handler: Arc::new(NoEffects), granted: Some(HashSet::new()), fuel: Some(FUEL) });
    match rt.call(&kit.to_js, vec![Value::json(J::Object(program))])? {
        Value::Ctor(c) => match (&*c.c, c.a.first()) {
            ("Ok", Some(Value::Text(js))) => Ok(js.to_string()),
            ("Err", Some(Value::Text(why))) => Err(rt_error("runtime", format!("this can't run in a browser: {why}"))),
            _ => Err(rt_error("runtime", "the translator gave no script")),
        },
        _ => Err(rt_error("runtime", "the translator gave no script")),
    }
}

/// `Island.of(init, update, view, input)`: the first view, in an element that names the script and holds the input.
pub(crate) fn of(rt: &Runtime, args: &[Value]) -> R<Value> {
    let [init, update, view, input] = args else { return fail("runtime", "Island.of takes three functions and an input") };
    let name = |f: &Value| match f {
        Value::Fn(f) if f.dicts.is_none() => Some(f.h.clone()),
        _ => None,
    };
    let (Some(i), Some(u), Some(v)) = (name(init), name(update), name(view)) else { return fail("runtime", "an island is made from named functions (S0409)") };
    let sent = match input_json(input) {
        Ok(j) => stringify(&j),
        Err(e) => return fail("runtime", e),
    };
    let recipe = match recipe(&i, &u, &v) {
        Ok(d) => Arc::new(d),
        Err(e) => return fail("runtime", e),
    };
    let model = rt.apply(init, vec![input.clone()])?;
    let first = rt.apply(view, vec![model])?;
    rt.link(&recipe);
    let attr = |k: &str, v: &str| Value::list(vec![Value::text(k), Value::text(v)]);
    let mut el = Fields::with_capacity(3);
    el.insert("e".into(), Value::text(TAG));
    el.insert("a".into(), Value::list(vec![attr("code", &format!("{PREFIX}{}", recipe.hex())), attr("input", &sent)]));
    el.insert("c".into(), Value::list(vec![first.field("n").cloned().unwrap_or_default()]));
    Ok(html(Value::obj(el)))
}

/// An island's input, as `given` in live/island.js reads it. A record is an object and a `Some(x)` is `x` itself. What isn't
/// so in JavaScript is an object with a `$`: a constructor (its name), a `Some` of what could be taken for a None (0), an Int
/// that a number can't hold (1) and a `Json` (2).
fn input_json(v: &Value) -> Result<J, String> {
    if excess(v, crate::eval::MAX_ENCODED, MAX_NESTING).is_some() {
        return Err("an island's input is larger than 64 MiB or nested too deeply".into());
    }
    let own = |kind: J, a: J| json!({ "$": kind, "a": a });
    Ok(match v {
        Value::Unit => J::Null,
        Value::Bool(b) => J::Bool(*b),
        Value::Int(n) if n.unsigned_abs() < 1 << 53 => json!(n),
        Value::Int(n) => own(json!(1), json!(n.to_string())),
        Value::Text(s) => J::String(s.to_string()),
        Value::List(xs) => J::Array(xs.iter().map(input_json).collect::<Result<_, _>>()?),
        Value::Rec(f) => J::Object(f.to_fields().iter().map(|(k, x)| Ok((k.to_string(), input_json(x)?))).collect::<Result<_, String>>()?),
        Value::Ctor(c) => match (&*c.c, &c.a[..]) {
            ("None", []) => J::Null,
            ("Some", [x]) => {
                let inner = input_json(x)?;
                let mistaken = inner.is_null() || inner["$"] == 0;
                if mistaken { own(json!(0), inner) } else { inner }
            }
            (name, a) => own(json!(name), J::Array(a.iter().map(input_json).collect::<Result<_, _>>()?)),
        },
        Value::Json(j) => own(json!(2), json!(stringify(j))),
        Value::Secret(_) => return Err("an island's input cannot hold a secret: the reader's browser gets all of it".into()),
        _ => return Err("an island's input must be plain data".into()),
    })
}
