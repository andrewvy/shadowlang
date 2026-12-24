//! Builtins, effects and generic walks over the core AST (the types live in
//! `shadow_core::ast`).

use crate::resolve::sort_effects;
use crate::typecheck::each_set;
use indexmap::IndexSet;
use serde::Deserialize;
use shadow_core::ast::{Def, Expr, ExprKind, HandleClause, HandleState, Pat, TParam, TableDef, TermDef, Type, TypeDef};
use shadow_core::hash::{canonical, current_version, try_hash_with, version};
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, OnceLock};

pub use shadow_core::ast::Label;

// ---------- builtin tables ----------

#[derive(Debug, Clone, Deserialize)]
pub struct Builtin {
    pub sig: Type,
    /// Trait bounds on generic names in sig, in order: (name, trait).
    #[serde(default)]
    pub bounds: Option<Vec<(String, String)>>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct EffectInfo {
    pub reversible: bool,
    pub doc: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct LeafTrait {
    pub leaves: Vec<String>,
    pub lists: bool,
    /// Whether an Option of a leaf is one too (None is nothing). Not for ToText, where a
    /// missing value should be decided by the code, not printed as "".
    #[serde(default = "yes")]
    pub options: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Tables {
    typedefs: Vec<(String, Arc<TypeDef>)>,
    builtins: Vec<(String, Builtin)>,
    effects: Vec<(String, EffectInfo)>,
    opaque_traits: Vec<(String, Vec<String>)>,
    leaf_traits: Vec<(String, LeafTrait)>,
    derivable_traits: Vec<String>,
    builtin_types: Vec<String>,
}

/// The builtin tables, in declaration order, with indexes by name.
pub struct Builtins {
    /// By the names that code writes.
    pub typedefs: Vec<(String, Arc<TypeDef>)>,
    pub builtins: Vec<(String, Builtin)>,
    pub effects: Vec<(String, EffectInfo)>,
    pub opaque_traits: HashMap<String, Vec<String>>,
    pub leaf_traits: HashMap<String, LeafTrait>,
    pub derivable_traits: HashSet<String>,
    pub builtin_types: Vec<String>,
    /// By key, as types have it: the name of each, but for `Pair`. Also what code saved with
    /// earlier versions has.
    by_key: HashMap<String, Arc<TypeDef>>,
    /// By the names that definitions store.
    builtin_ix: HashMap<String, usize>,
    /// By the names that code writes.
    written_ix: HashMap<String, usize>,
    effect_ix: HashMap<String, usize>,
}

pub fn tables() -> &'static Builtins {
    static T: OnceLock<Builtins> = OnceLock::new();
    T.get_or_init(|| {
        let mut t: Tables = serde_json::from_str(include_str!("../data/builtins.json")).expect("builtins.json");
        for (_, b) in &mut t.builtins {
            b.sig = map_type(std::mem::replace(&mut b.sig, Type::Unit), &mut |t| match t {
                Type::Named { h, args } if h == PAIR => Type::Named { h: pair_key().into(), args },
                t => t,
            });
        }
        let mut by_key: HashMap<String, Arc<TypeDef>> = t.typedefs.iter().cloned().collect();
        let pair = by_key.remove(PAIR).expect("Pair is built in");
        by_key.insert(BOTH.into(), Arc::new(TypeDef { name: BOTH.into(), ..TypeDef::clone(&pair) }));
        let ix = |names: Vec<&String>| names.into_iter().enumerate().map(|(i, n)| (n.clone(), i)).collect::<HashMap<_, _>>();
        // Of several versions, the last one counts.
        let mut versions: Vec<(u32, String, usize)> = vec![];
        for (i, (n, _)) in t.builtins.iter().enumerate() {
            let version = n.split_once('@').map_or(0, |(_, v)| v.parse().expect("the version of a builtin is a number"));
            versions.push((version, written_name(n).to_string(), i));
        }
        versions.sort();
        Builtins {
            by_key,
            builtin_ix: ix(t.builtins.iter().map(|x| &x.0).collect()),
            written_ix: versions.into_iter().map(|(_, n, i)| (n, i)).collect(),
            effect_ix: ix(t.effects.iter().map(|x| &x.0).collect()),
            typedefs: t.typedefs,
            builtins: t.builtins,
            effects: t.effects,
            opaque_traits: t.opaque_traits.into_iter().collect(),
            leaf_traits: t.leaf_traits.into_iter().collect(),
            derivable_traits: t.derivable_traits.into_iter().collect(),
            builtin_types: t.builtin_types,
        }
    })
}

/// A builtin type or trait by key (Result, Eq, Html, ...). `Pair` has a hash for one and is not
/// among them: what is said of a type that a program declares goes for it too.
pub fn builtin_typedef(h: &str) -> Option<&'static Arc<TypeDef>> {
    tables().by_key.get(h)
}

pub fn is_builtin_typedef(h: &str) -> bool {
    tables().by_key.contains_key(h)
}

const PAIR: &str = "Pair";

/// What `Task.both` gave before 1.0, when std's `Pair` was another type. Code stored with it still
/// checks and runs, and it is a `Pair` as well.
const BOTH: &str = "Both";

/// `Pair` by its hash in each version of hashes. The language has the type itself, as `Task.both`
/// gives one, and it is the same that std declares: a program with std has one type, not two.
const PAIRS: [(&str, &str); 2] =
    [("sh1", "sh1_142e388ce10e520ac98108b5b7288588"), ("sh2", "sh2_142e388ce10e520ac98108b5b7288588a4de4b07e816dddf317a9b750e4f45d6")];

/// The hash of `Pair` in the version that this process writes.
fn pair_key() -> &'static str {
    let now = current_version();
    PAIRS.iter().find(|(v, _)| *v == now).expect("Pair has a hash in every version").1
}

/// Whether this is the key of `Pair`, in any version.
pub fn is_pair(h: &str) -> bool {
    h == BOTH || PAIRS.iter().any(|(_, pair)| *pair == h)
}

/// Whether these keys stand for one type.
pub fn same_type(a: &str, b: &str) -> bool {
    a == b || is_pair(a) && is_pair(b)
}

/// The definition of `Pair` under each hash that it has.
pub fn pairs() -> impl Iterator<Item = (&'static str, &'static Arc<TypeDef>)> {
    PAIRS.iter().filter_map(|(_, h)| Some((*h, written_typedef(PAIR)?)))
}

/// The built-in type, trait or effect that code calls by this name.
pub fn written_typedef(name: &str) -> Option<&'static Arc<TypeDef>> {
    tables().typedefs.iter().find(|(n, _)| n == name).map(|(_, d)| d)
}

/// Every built-in type, trait and effect by key.
pub fn typedefs_by_key() -> impl Iterator<Item = (&'static str, &'static Arc<TypeDef>)> {
    tables().by_key.iter().map(|(h, d)| (h.as_str(), d)).chain(pairs())
}

/// The key of the built-in type, trait or effect that code calls by this name.
pub fn typedef_key(name: &str) -> Option<&'static str> {
    match name {
        PAIR => Some(pair_key()),
        BOTH => None,
        _ => tables().by_key.get_key_value(name).map(|(key, _)| key.as_str()),
    }
}

/// What the language calls the type, trait or effect with this key, if it is one of its own.
pub fn typedef_name(h: &str) -> Option<&str> {
    if is_builtin_typedef(h) { Some(h) } else { is_pair(h).then_some(PAIR) }
}

/// Prose for a built-in function or type that code calls by this name (data/builtin_docs.json):
/// `///`-style Markdown, links by name.
pub fn builtin_doc(name: &str) -> Option<&'static str> {
    static D: OnceLock<HashMap<String, String>> = OnceLock::new();
    let docs = D.get_or_init(|| serde_json::from_str(include_str!("../data/builtin_docs.json")).expect("builtin_docs.json"));
    docs.get(stored_builtin(name).unwrap_or(name)).map(String::as_str)
}

pub fn builtin(name: &str) -> Option<&'static Builtin> {
    let t = tables();
    t.builtin_ix.get(name).map(|&i| &t.builtins[i].1)
}

/// Builtins that were called what another one is called now, each with its name of today. What a
/// definition stores is part of its hash, so there it keeps the old one. `Table.atomic` gave an
/// `Option`; the one that code writes so today is stored as `Table.atomic@1`.
const RENAMED: [(&str, &str); 1] = [("Table.atomic", "Table.tryAtomic")];

/// What a definition stores for the builtin that code calls `name`. Some have a version there
/// (`Image.encode` is `Image.encode@1`), since their output may change between runtimes, or their
/// type did: it is hashed into every caller, so a new version gives new recipe keys while old
/// outputs stay valid. Code shows no version. So one that is not the current one needs a name of
/// its own ([`RENAMED`]), or the text of code that was stored with it would give another hash.
pub fn stored_builtin(name: &str) -> Option<&'static str> {
    let t = tables();
    t.written_ix.get(name).map(|&i| t.builtins[i].0.as_str())
}

/// How code writes the builtin that a definition stores as `name`.
pub fn written_name(name: &str) -> &str {
    let now = RENAMED.iter().find(|(stored, _)| *stored == name).map(|(_, now)| *now);
    now.unwrap_or_else(|| name.split_once('@').map_or(name, |(n, _)| n))
}

/// A builtin by the name that code writes.
pub fn written_builtin(name: &str) -> Option<&'static Builtin> {
    builtin(stored_builtin(name)?)
}

/// The builtins by the names that code writes, each in its current version.
pub fn written_builtins() -> impl Iterator<Item = (&'static str, &'static Builtin)> {
    let current = |n: &str| stored_builtin(written_name(n)) == Some(n);
    tables().builtins.iter().filter(move |(n, _)| current(n)).map(|(n, b)| (written_name(n), b))
}

pub fn is_builtin_type(name: &str) -> bool {
    tables().builtin_types.iter().any(|n| n == name)
}

/// The names of the language's functions, as code writes them: without the operators.
pub fn function_names() -> impl Iterator<Item = &'static str> {
    written_builtins().map(|(n, _)| n).filter(|n| *n != "neg" && n.starts_with(|c: char| c.is_ascii_alphabetic()))
}

/// The constructor of `Option` that has this name, bare ("None") or qualified ("Option.None").
pub fn option_ctor(name: &str) -> Option<&'static str> {
    ["Some", "None"].into_iter().find(|c| *c == name.strip_prefix("Option.").unwrap_or(name))
}

/// The builtin type that owns a constructor name, bare ("Ok") or qualified ("Result.Ok").
pub fn builtin_ctor(name: &str) -> Option<(String, String)> {
    if let Some(c) = option_ctor(name) {
        return Some(("Option".into(), c.into()));
    }
    for (tn, td) in &tables().typedefs {
        for (c, _) in td.variants.iter().flatten() {
            if name == c || name == format!("{tn}.{c}") {
                return Some((tn.clone(), c.clone()));
            }
        }
    }
    None
}

// ---------- effects ----------

pub fn eff_param(i: usize) -> String {
    format!("${i}")
}
pub fn is_eff_param(e: &str) -> bool {
    e.starts_with('$')
}
pub fn eff_param_index(e: &str) -> usize {
    e[1..].parse().unwrap_or(0)
}
/// The effect a granted atom belongs to: "Db" for "Db<links>".
pub fn eff_base(e: &str) -> &str {
    e.find('<').map_or(e, |i| &e[..i])
}
/// The target of an indexed atom ("links" for "Db<links>"), or None for a bare one.
pub fn eff_index(e: &str) -> Option<&str> {
    e.find('<').map(|i| &e[i + 1..e.len() - 1])
}
pub fn effect_info(e: &str) -> Option<&'static EffectInfo> {
    let t = tables();
    t.effect_ix.get(eff_base(e)).map(|&i| &t.effects[i].1)
}
/// Effects no environment can grant: `Test` is performed only by test-only builtins
/// (`Router.handle`), and tests may perform any effect; `Stream` only inside the body of
/// `Response.stream`, which handles it; `Receive` by every route, whose request it is.
pub const UNGRANTABLE: &[&str] = &["Test", "Stream", "Receive"];

/// Can an environment grant this effect?
pub fn grantable(e: &str) -> bool {
    !UNGRANTABLE.contains(&eff_base(e))
}

/// Effects whose grant narrows to a key prefix: `Objects<p/>` covers `Objects<p/a>` and `Objects<p/a/>`.
pub const PREFIX_EFFECTS: &[&str] = &["Objects"];

/// Effects whose grant can name `public`: `Http<public>` and `Net<public>` cover every origin, but
/// a call they cover reaches only addresses on the public internet (see [public_only]).
pub const PUBLIC_EFFECTS: &[&str] = &["Http", "Net"];

/// The target of a grant that covers every origin on the public internet: `Net<public>`.
pub const PUBLIC: &str = "public";

/// The name a library's table is made with: `acme/accounts.users` for `users`. Nobody else can
/// make a table of that name, so it is the same table in every codebase that pins the library.
pub fn library_table(lib: &str, name: &str) -> String {
    format!("{lib}.{name}")
}

/// The library that a table made as `made` belongs to, and the table's name there.
pub fn table_library(made: &str) -> Option<(&str, &str)> {
    let slash = made.find('/')?;
    let dot = slash + made[slash..].find('.')?;
    Some((&made[..dot], &made[dot + 1..]))
}

/// What a database calls the table made as `made`: `acme_accounts_users` for a library's
/// `acme/accounts.users`, and any other as it is. Postgres cuts names after 63 bytes, so the end
/// of a longer one is a hash.
pub fn sql_name(made: &str) -> std::borrow::Cow<'_, str> {
    if table_library(made).is_none() {
        return made.into();
    }
    let name = made.replace(['/', '-', '.'], "_");
    if name.len() <= 63 {
        return name.into();
    }
    // In one hash version for good: rows stay under this name.
    let sh2 = version("sh2").expect("a hash version");
    let hash = try_hash_with(sh2, &serde_json::Value::String(made.into())).expect("text has a hash");
    let hex: String = hash.chars().rev().take(12).collect();
    format!("{}_{hex}", name.chars().take(50).collect::<String>()).into()
}

/// Does `set` (the `acme/accounts.*` of a `Db<..>`) stand for the table made as `made`?
fn in_library(set: &str, made: &str) -> bool {
    set.strip_suffix(".*").is_some_and(|lib| table_library(made).is_some_and(|(l, _)| l == lib))
}

/// Do these effects, as a signature says them or a library is allowed them, take in this one? A bare effect takes in all
/// of its targets, one for a library's tables (`Db<acme/accounts.*>`) each of them, and a prefix ([PREFIX_EFFECTS])
/// every target that starts with it. `Http<public>` takes in only itself: an origin that code names may be a private one,
/// so its signature names it too.
pub fn covers<'a>(effects: impl IntoIterator<Item = &'a String>, e: &str) -> bool {
    effects.into_iter().any(|g| {
        if g == e || g == eff_base(e) {
            return true;
        }
        if let (Some(set), Some(made)) = (table_eff(g), table_eff(e))
            && in_library(set, made)
        {
            return true;
        }
        let base = eff_base(g);
        PREFIX_EFFECTS.contains(&base) && eff_base(e) == base && matches!((eff_index(g), eff_index(e)), (Some(p), Some(k)) if k.starts_with(p))
    })
}

/// Does a set of grants allow this effect? As [covers], and `Http<public>` and `Net<public>` allow calls to every
/// origin, as a bare `Http` or `Net` does (see [public_only]).
pub fn grant_covers<'a>(grants: impl IntoIterator<Item = &'a String> + Clone, e: &str) -> bool {
    let public = |g: &String| PUBLIC_EFFECTS.contains(&eff_base(g)) && eff_base(e) == eff_base(g) && eff_index(g) == Some(PUBLIC);
    covers(grants.clone(), e) || grants.into_iter().any(public)
}

/// May a call performing `e` (`Net<https://api.example.com>`) reach only public addresses? So
/// when only a bare `Http`/`Net` or a `<public>` grant covers it: a grant that names the origin
/// itself lets it reach a private address (a database on the internal network).
pub fn public_only<'a>(grants: impl IntoIterator<Item = &'a String>, e: &str) -> bool {
    PUBLIC_EFFECTS.contains(&eff_base(e)) && !grants.into_iter().any(|g| g == e)
}

/// Do these grants already let code do all that one more, `g`, would? As [grant_covers], but one that
/// names an origin is included by no other: only by its name may a call reach a private address (see
/// [public_only]).
pub fn grant_includes<'a>(grants: impl IntoIterator<Item = &'a String> + Clone, g: &str) -> bool {
    let names_origin = PUBLIC_EFFECTS.contains(&eff_base(g)) && eff_index(g).is_some_and(|x| x != PUBLIC);
    grants.clone().into_iter().any(|x| x == g) || (!names_origin && grant_covers(grants, g))
}

/// Does a set of grants allow code whose type says it performs `e`? As [grant_covers], and a bare
/// prefix effect (`Objects`) is allowed by any of its prefix grants: which keys a call names is
/// known only when it runs, where the grant is checked again.
pub fn grant_allows_code<'a>(grants: impl IntoIterator<Item = &'a String> + Clone, e: &str) -> bool {
    grant_covers(grants.clone(), e) || (PREFIX_EFFECTS.contains(&e) && grants.into_iter().any(|g| eff_base(g) == e))
}

/// The operations that call an origin, their first argument.
pub fn calls_origin(op: &str) -> bool {
    matches!(op, "Http.read" | "Http.readStream" | "Http.forward" | "Http.send" | "Http.sendStream" | "Net.connect")
}

/// Is this a prefix an `Objects<prefix>` grant can name: up to 512 bytes of printable ASCII
/// without spaces, ending in `/`, no empty, `.` or `..` part, not starting with `/`.
pub fn object_prefix_ok(p: &str) -> bool {
    p.len() <= 512
        && p.ends_with('/')
        && !p.starts_with('/')
        && p.bytes().all(|b| b.is_ascii_graphic() && b != b'<' && b != b'>' && b != b'\\')
        && p[..p.len() - 1].split('/').all(|s| !s.is_empty() && s != "." && s != "..")
}
/// Only the granted effects of a set: what environments grant and policy checks.
pub fn granted_effects(eff: &[String]) -> Vec<String> {
    eff.iter().filter(|e| is_granted(e)).cloned().collect()
}

fn is_granted(e: &str) -> bool {
    e.starts_with(|c: char| c.is_ascii_uppercase())
}

/// An http(s) origin, normalized ("https://api.stripe.com"), or None if `u` is not exactly an origin.
pub fn normalize_origin(u: &str) -> Option<String> {
    let x = url::Url::parse(u).ok()?;
    // `tcp://host:port`: where Net.connect may open a raw connection (a database, say). The port is required.
    if x.scheme() == "tcp" {
        let host = x.host_str().filter(|h| !h.is_empty())?;
        let plain = x.username().is_empty() && x.password().is_none() && x.query().is_none() && x.fragment().is_none() && matches!(x.path(), "" | "/");
        let port = x.port()?;
        return plain.then(|| format!("tcp://{}:{port}", host.to_ascii_lowercase()));
    }
    if !matches!(x.scheme(), "http" | "https") || !x.username().is_empty() || x.password().is_some() {
        return None;
    }
    // JavaScript's URL reports "" for an empty `?` or `#`, so only non-empty ones disqualify.
    if x.query().is_some_and(|q| !q.is_empty()) || x.fragment().is_some_and(|f| !f.is_empty()) {
        return None;
    }
    if x.path() != "/" && !x.path().is_empty() {
        return None;
    }
    Some(x.origin().ascii_serialization())
}

/// An effect narrowed to a table, `Db<notes>`: the name the table was made with.
pub fn table_eff(e: &str) -> Option<&str> {
    e.strip_prefix("Db<").and_then(|r| r.strip_suffix('>'))
}

/// An effect narrowed to a declared origin, `Http<o>` or `Net<o>`: its base and the origin (a hash or a URL).
pub fn origin_eff(e: &str) -> Option<(&'static str, &str)> {
    ["Http", "Net"].into_iter().find_map(|b| e.strip_prefix(b).and_then(|r| r.strip_prefix('<')).and_then(|r| r.strip_suffix('>')).map(|h| (b, h)))
}

pub fn is_local_eff(e: &str) -> bool {
    e.starts_with('#')
}
/// A local effect atom: "#<type hash>", then its type arguments as canonical JSON when generic.
pub fn local_eff(h: &str, args: Option<&[Type]>) -> String {
    match args {
        Some(a) if !a.is_empty() => format!("#{h}{}", canonical(&serde_json::to_value(a).expect("type json"))),
        _ => format!("#{h}"),
    }
}
pub fn parse_local_eff(e: &str) -> (String, Vec<Type>) {
    match e.find('[') {
        None => (e[1..].to_string(), vec![]),
        Some(i) => (e[1..i].to_string(), serde_json::from_str(&e[i..]).unwrap_or_default()),
    }
}
/// The effect an atom belongs to: its name for a granted effect, its type hash for a local one.
pub fn eff_head(e: &str) -> String {
    if is_local_eff(e) { parse_local_eff(e).0 } else { e.to_string() }
}

/// True for operations of a granted effect, such as Db.get.
/// The operations of a granted effect that a `handle` may wrap, by short name (`get` for
/// `Db.get`) with their signatures: those of an effect that can be undone, whose types are fixed
/// (not generic over a table's rows). Empty for an effect that can't be wrapped.
pub fn wrappable_ops(eff: &str) -> Vec<(String, Type)> {
    if !effect_info(eff).is_some_and(|i| i.reversible) || eff_base(eff) != eff {
        return vec![];
    }
    let prefix = format!("{eff}.");
    tables()
        .builtins
        .iter()
        .filter(|(n, b)| {
            let mut generic = false;
            walk_type(&b.sig, &mut |t| generic |= matches!(t, Type::Gen { .. }));
            n.starts_with(&prefix) && !generic && fn_eff(&b.sig).iter().any(|e| eff_base(e) == eff)
        })
        .map(|(n, b)| (n[prefix.len()..].to_string(), b.sig.clone()))
        .collect()
}

/// The arguments of a built-in operation that a handler in the program sees as they are: all but a
/// `Secret`. None for what no handler can answer.
pub fn seen_args(name: &str) -> &'static [usize] {
    static S: OnceLock<HashMap<String, Vec<usize>>> = OnceLock::new();
    let all = S.get_or_init(|| {
        let ops = tables().effects.iter().flat_map(|(eff, _)| wrappable_ops(eff).into_iter().map(move |(op, sig)| (format!("{eff}.{op}"), sig)));
        let seen = |sig: Type| match sig {
            Type::Fn { params, .. } => (0..params.len()).filter(|n| !matches!(&params[*n], Type::Named { h, .. } if h == "Secret")).collect(),
            _ => vec![],
        };
        ops.map(|(name, sig)| (name, seen(sig))).collect()
    });
    all.get(name).map_or(&[], |ns| ns.as_slice())
}

/// The arguments of a built-in function that it keeps and runs once the call has ended, when the
/// handlers around it are gone. (What takes a route's handler or guard does so too: that is the
/// bound `Handler`.)
pub fn later_args(name: &str) -> &'static [usize] {
    match name {
        "Response.stream" => &[2],
        "Response.socket" | "Response.binarySocket" | "Router.layer" => &[1],
        "Response.socketWith" | "Response.binarySocketWith" | "Sub.task" => &[1, 2],
        "Live.app" => &[1, 2, 3],
        "Live.appWith" => &[1, 2, 3, 4],
        "Jobs.enqueue" | "Workflows.start" => &[0],
        "Jobs.enqueueAt" | "Jobs.enqueueOnce" => &[1],
        _ => &[],
    }
}

/// The operation of the Db core that a table operation is to a handler of `Db` in the program.
pub fn table_core(op: &str) -> Option<&'static str> {
    match op {
        "Table.get" | "Table.getMany" | "Table.keys" | "Table.rows" | "Table.count" | "Table.query" | "Table.queryCount" => Some("Db.read"),
        _ => op.starts_with("Table.").then_some("Db.write"),
    }
}

pub fn is_effect_op(name: &str) -> bool {
    // A builtin whose effect no environment grants (Router.handle's Test) is not an operation
    // of an effect handler: the runtime runs it, and checks the effect itself.
    builtin(name).is_some_and(|b| granted_effects(fn_eff(&b.sig)).iter().any(|e| grantable(e)))
}

/// The effect an operation belongs to: Db for Db.get and for Table.get.
pub fn effect_of_op(name: &str) -> String {
    builtin(name).and_then(|b| granted_effects(fn_eff(&b.sig)).into_iter().next()).unwrap_or_else(|| name.split('.').next().unwrap_or(name).to_string())
}

fn fn_eff(t: &Type) -> &[String] {
    match t {
        Type::Fn { eff, .. } => eff,
        _ => &[],
    }
}

// ---------- types ----------

pub fn named(h: &str) -> Type {
    Type::Named { h: h.to_string(), args: None }
}
pub fn named_args(h: &str, args: Vec<Type>) -> Type {
    Type::Named { h: h.to_string(), args: Some(args) }
}
pub fn list(a: Type) -> Type {
    Type::List { a: Box::new(a) }
}
pub fn option(a: Type) -> Type {
    Type::Option { a: Box::new(a) }
}
pub fn func(params: Vec<Type>, ret: Type, eff: Vec<String>) -> Type {
    Type::Fn { params, ret: Box::new(ret), eff }
}

/// Apply a type map to the type arguments (and the head, as a named type) of an effect atom.
fn map_eff_atom(e: &str, f: &mut dyn FnMut(Type) -> Type) -> String {
    // `Http<origin hash>` moves with its origin declaration, like a type.
    if let Some((base, h)) = origin_eff(e)
        && shadow_core::hash::is_hash_like(h)
    {
        return match map_type(named(h), f) {
            Type::Named { h, .. } => format!("{base}<{h}>"),
            _ => e.to_string(),
        };
    }
    if !is_local_eff(e) {
        return e.to_string();
    }
    let (h, args) = parse_local_eff(e);
    let t = if args.is_empty() { named(&h) } else { named_args(&h, args) };
    match map_type(t, f) {
        Type::Named { h, args } => local_eff(&h, args.as_deref()),
        _ => e.to_string(),
    }
}

/// Apply a type map to a set of effects. Hashes are what puts them in order, so one that moves
/// may have another place, and two may be one now.
fn map_effects(eff: Vec<String>, f: &mut dyn FnMut(Type) -> Type) -> Vec<String> {
    let mapped: Vec<String> = eff.iter().map(|e| map_eff_atom(e, f)).collect();
    if mapped == eff {
        return eff;
    }
    let mut out: Vec<String> = mapped.into_iter().collect::<IndexSet<_>>().into_iter().collect();
    sort_effects(&mut out);
    out
}

/// Rebuild a type bottom-up, applying `f` to every node (post-order).
pub fn map_type(t: Type, f: &mut dyn FnMut(Type) -> Type) -> Type {
    let r = match t {
        Type::List { a } => Type::List { a: Box::new(map_type(*a, f)) },
        Type::Option { a } => Type::Option { a: Box::new(map_type(*a, f)) },
        Type::Fn { params, ret, eff } => {
            Type::Fn { params: params.into_iter().map(|p| map_type(p, f)).collect(), ret: Box::new(map_type(*ret, f)), eff: map_effects(eff, f) }
        }
        Type::Named { h, args: Some(args) } if !args.is_empty() => Type::Named { h, args: Some(args.into_iter().map(|a| map_type(a, f)).collect()) },
        Type::SelfRef { args: Some(args) } if !args.is_empty() => Type::SelfRef { args: Some(args.into_iter().map(|a| map_type(a, f)).collect()) },
        other => other,
    };
    f(r)
}

/// A type without the effects that its type arguments bring: which impl a value has is settled
/// when code is checked, and says nothing of them when it runs.
pub fn erase_effect_args(t: Type) -> Type {
    map_type(t, &mut |x| match x {
        x if x.as_effects().is_some() => Type::of_effects(vec![]),
        Type::Named { h, args: Some(mut args) } if h == "Table" => {
            args.truncate(2);
            Type::Named { h, args: Some(args) }
        }
        x => x,
    })
}

/// Can a trait's methods give out a value of the type the trait is for: in what they return, or to
/// a function they take? Where it is an argument of another type, the answer is yes.
pub fn gives_itself(trait_def: &TypeDef) -> bool {
    fn gives(t: &Type, out: bool) -> bool {
        let inside = |ts: &[Type]| {
            let mut found = false;
            ts.iter().for_each(|t| walk_type(t, &mut |x| found |= matches!(x, Type::Param { i: 0 })));
            found
        };
        match t {
            Type::Param { i: 0 } => out,
            Type::List { a } | Type::Option { a } => gives(a, out),
            Type::Fn { params, ret, eff } => {
                params.iter().any(|p| gives(p, !out)) || gives(ret, out) || eff.iter().any(|e| is_local_eff(e) && inside(&parse_local_eff(e).1))
            }
            Type::Named { args: Some(args), .. } | Type::SelfRef { args: Some(args) } => inside(args),
            _ => false,
        }
    }
    trait_def.record.iter().flatten().any(|(_, t)| gives(t, true))
}

/// Visit every node of a type (post-order), without rebuilding it.
pub fn walk_type(t: &Type, f: &mut dyn FnMut(&Type)) {
    match t {
        Type::List { a } | Type::Option { a } => walk_type(a, f),
        Type::Fn { params, ret, eff } => {
            for p in params {
                walk_type(p, f);
            }
            walk_type(ret, f);
            for e in eff {
                if origin_eff(e).is_some_and(|(_, h)| shadow_core::hash::has_hash_prefix(h)) || is_local_eff(e) {
                    // Effect atoms carry types too; mapping is the simplest way to reach them.
                    map_eff_atom(e, &mut |x| {
                        f(&x);
                        x
                    });
                }
            }
        }
        Type::Named { args: Some(args), .. } | Type::SelfRef { args: Some(args) } => {
            for a in args {
                walk_type(a, f);
            }
        }
        _ => {}
    }
    f(t);
}

/// Replace the type parameters of a declaration by position: types, and sets of effects.
pub fn subst_params(t: &Type, args: &[Type]) -> Type {
    map_type(t.clone(), &mut |x| subst_param(x, args))
}

/// One node of `subst_params`.
fn subst_param(x: Type, args: &[Type]) -> Type {
    match x {
        Type::Param { i } if (i as usize) < args.len() => args[i as usize].clone(),
        Type::Fn { params, ret, eff } if eff.iter().any(|e| is_eff_param(e)) => {
            let mut out: IndexSet<String> = IndexSet::new();
            for e in eff {
                match args.get(eff_param_index(&e)).filter(|_| is_eff_param(&e)) {
                    None => _ = out.insert(e),
                    Some(a) => match a.as_effects() {
                        Some(set) => out.extend(set.iter().cloned()),
                        // Only stored code that no checker saw has a type here. No signature and
                        // no grant covers this.
                        None => _ = out.insert(NO_EFFECTS.into()),
                    },
                }
            }
            let mut eff: Vec<String> = out.into_iter().collect();
            sort_effects(&mut eff);
            Type::Fn { params, ret, eff }
        }
        x => x,
    }
}

/// Stands for the effects that a type argument should name, where it names none.
const NO_EFFECTS: &str = "unknown effects";

/// Which parameters of a type declaration stand for effects, by position: those its functions
/// perform (`/ {e}`), or that it passes on to a type that takes effects (`Setup<{e}>`).
pub fn effect_params(td: &TypeDef) -> Vec<bool> {
    let mut out = vec![false; td.params.as_ref().map_or(0, Vec::len)];
    let types = td.record.iter().flatten().map(|(_, t)| t).chain(td.variants.iter().flatten().flat_map(|(_, ts)| ts));
    for t in types.filter(|_| !out.is_empty()).collect::<Vec<_>>() {
        each_set(t, &mut |set| {
            for e in set.iter().filter(|e| is_eff_param(e)) {
                if let Some(is) = out.get_mut(eff_param_index(e)) {
                    *is = true;
                }
            }
        });
    }
    out
}

/// The effects of the functions that work on a table of this type: `Table<k, r>` is short for
/// `Table<k, r, {Db}>`, and a declared table has its own, `Table<k, r, {Db<links>}>`. None for
/// another type.
pub fn table_effects(t: &Type) -> Option<Vec<String>> {
    match t {
        Type::Named { h, args: Some(args) } if h == "Table" => {
            Some(args.get(2).and_then(Type::as_effects).map_or_else(|| vec!["Db".into()], <[String]>::to_vec))
        }
        _ => None,
    }
}

/// The type that a declared signal has in code: `Signal<a>`, for what is sent with it.
pub fn signal_type(sent: &Type) -> Type {
    named_args("Signal", vec![sent.clone()])
}

/// The type of a table with these effects, written the short way if it can be.
pub fn table_of(key: Type, row: Type, eff: Vec<String>) -> Type {
    let mut args = vec![key, row];
    if eff != ["Db"] {
        args.push(Type::of_effects(eff));
    }
    named_args("Table", args)
}

/// What a value of a named type is made of, by name, with the type's parameters replaced by its
/// arguments: the types of a record's fields, or of what each variant holds.
pub struct FieldTypes {
    pub record: Option<Vec<(String, Type)>>,
    pub variants: Option<Vec<(String, Vec<Type>)>>,
}

impl FieldTypes {
    /// Those of `h<args>`, which `td` defines.
    pub fn of(td: &TypeDef, h: &str, args: &[Type]) -> FieldTypes {
        let named = |args: &[Type]| Type::Named { h: h.into(), args: (!args.is_empty()).then(|| args.to_vec()) };
        // The type inside itself has arguments of its own, as in `type Two<a, b> = { x: a, next: Option<Two<b, a>> }`.
        let fix = |t: &Type| {
            map_type(t.clone(), &mut |x| match x {
                Type::SelfRef { args: own } => named(own.as_deref().filter(|own| !own.is_empty()).unwrap_or(args)),
                x => subst_param(x, args),
            })
        };
        FieldTypes {
            record: td.record.as_ref().map(|r| r.iter().map(|(n, t)| (n.clone(), fix(t))).collect()),
            variants: td.variants.as_ref().map(|vs| vs.iter().map(|(c, ts)| (c.clone(), ts.iter().map(fix).collect())).collect()),
        }
    }

    pub fn all(&self) -> impl Iterator<Item = &Type> {
        let fields = self.record.iter().flatten().map(|(_, t)| t);
        fields.chain(self.variants.iter().flatten().flat_map(|(_, ts)| ts))
    }
}

// ---------- expressions ----------

/// What the dictionary of a trait that comes from the structure of `ty` is made of: the `d` of its
/// node (`Derive { trait_, ty, d }`).
pub struct DerivedDict<'a> {
    /// The trait's dictionary for each type parameter of `ty`, by position. A parameter of `ty`
    /// is one of the code around it, or a type that `ty` names and that has an impl of its own.
    pub params: &'a [Expr],
    /// The trait's impls for types further inside, each without the dictionaries it needs: those
    /// come from the structure of the type it is used for, so that a type may be inside itself.
    pub impls: &'a [Expr],
    /// What these impls need of other traits: for `ty`, the dictionary of `trait_` is the one
    /// expression in `d`.
    pub others: &'a [Expr],
}

/// Comes before `impls`, if there are any. It is no builtin's name, so that a version of
/// Shadowlang that doesn't know of them fails, instead of making do with the structure.
const IMPLS_INSIDE: &str = "impls of the types inside";

impl<'a> DerivedDict<'a> {
    pub fn of(d: &'a [Expr]) -> DerivedDict<'a> {
        let mark = |e: &Expr| matches!(&e.k, ExprKind::Builtin { name, .. } if name == IMPLS_INSIDE);
        let Some(at) = d.iter().position(mark) else { return DerivedDict { params: d, impls: &[], others: &[] } };
        let inside = &d[at + 1..];
        let (impls, others) = inside.split_at(inside.iter().position(|e| matches!(e.k, ExprKind::Derive { .. })).unwrap_or(inside.len()));
        DerivedDict { params: &d[..at], impls, others }
    }

    /// The `d` with these parts.
    pub fn join(params: Vec<Expr>, impls: Vec<Expr>, others: Vec<Expr>) -> Vec<Expr> {
        let mark = Expr::new(ExprKind::Builtin { name: IMPLS_INSIDE.into(), d: None });
        params.into_iter().chain([mark]).chain(impls).chain(others).collect()
    }

    /// The dictionaries among them. Impls inside have none of their own.
    pub fn dicts(&self) -> impl Iterator<Item = &'a Expr> + use<'a> {
        self.params.iter().chain(self.others.iter().flat_map(children))
    }
}

/// Each dictionary in `e` that comes from the structure of a type: its trait, that type, and its parts.
pub fn walk_derived<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a str, &'a Type, &DerivedDict<'a>)) {
    let ExprKind::Derive { trait_, ty, d } = &e.k else { return children(e).into_iter().for_each(|x| walk_derived(x, f)) };
    let parts = DerivedDict::of(d);
    f(trait_, ty, &parts);
    parts.dicts().for_each(|x| walk_derived(x, f));
}

/// The body of an `encode` that returns a `Text`, an `Int` or a `Bool` (`value`): every `encode`
/// gives a `Json`, and `written_scalar` finds in it what it was made of.
pub fn written_as_json(value: Expr) -> Expr {
    let from = Expr::new(ExprKind::Builtin { name: "Json.from".into(), d: None });
    Expr::new(ExprKind::Call { f: Box::new(from), args: vec![value], using: None, pipe: false })
}

/// The result of the `encode` with this body and its type, if that was written as another than
/// `Json`.
pub fn written_scalar(body: &Expr) -> Option<(&Type, &Expr)> {
    let ExprKind::Call { f, args, using: None, pipe: false } = &body.k else { return None };
    let (ExprKind::Builtin { name, .. }, [result]) = (&f.k, &args[..]) else { return None };
    let ExprKind::Let { t: Some(t), value, body, .. } = &result.k else { return None };
    (name == "Json.from" && matches!(body.k, ExprKind::Local { i: 0 })).then_some((t, value))
}

/// The type that values of a type with this impl of `Encode` are written as.
pub fn written_type(d: &TermDef) -> Type {
    let encode = match &d.body.k {
        ExprKind::Lam { body, .. } => match &body.k {
            ExprKind::Record { fields, .. } => fields.first().map(|(_, e)| &e.k),
            _ => None,
        },
        _ => None,
    };
    let Some(ExprKind::Lam { body, .. }) = encode else { return Type::Json };
    written_scalar(body).map_or(Type::Json, |(t, _)| t.clone())
}

/// The trait of the built-in functions whose dictionary is left out where it is plain
/// (`plain_dict`): `Encode` for those that write JSON, and `Eq` for `==` and `!=`.
pub fn left_out_of(name: &str) -> Option<&'static str> {
    if matches!(name, "==" | "!=") {
        return Some("Eq");
    }
    builtin(name)?.bounds.as_ref()?.iter().any(|(_, t)| t == "Encode").then_some("Encode")
}

/// The trait and the type of a dictionary that is made from the structure of the type alone, as
/// all types inside it have the trait from theirs. What needs one does the same without it.
pub fn plain_dict(d: &Expr) -> Option<(&str, &Type)> {
    match &d.k {
        ExprKind::Derive { trait_, ty, d } if d.is_empty() => Some((trait_, ty)),
        _ => None,
    }
}

/// The type of plain data that the dictionary `d` of `Encode` writes.
pub fn plain_encode(d: &Expr) -> Option<&Type> {
    plain_dict(d).filter(|(t, _)| *t == "Encode").map(|(_, ty)| ty)
}

/// What a handler that returns `ret` answers as JSON, where there is no `Respond` for it: which part
/// of its value (`value`, all of it, or `ok`, a `Result`'s `Ok`), and the type of that, or of what an
/// `Option` holds. None for text, a page, a `Response` and the like, which are answered as they are.
pub fn answers_json(ret: &Type) -> Option<(&'static str, &Type)> {
    let (role, t) = match ret {
        Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => ("ok", &a[0]),
        t => ("value", t),
    };
    match in_options(t) {
        Type::Text | Type::Unit | Type::Response => None,
        Type::Named { h, .. } if h == "Html" || h == "HttpError" => None,
        t => Some((role, t)),
    }
}

/// The parts of its value (`value`, all of it, or a `Result`'s `ok` and `err`) that a handler which
/// returns `ret` answers through the program's `impl Respond`, where it has one: the type of that
/// part, and the type of the program's own that it is, or that an `Option` in an answer holds.
pub fn answers_own(ret: &Type) -> impl Iterator<Item = (&'static str, &Type, &Type)> {
    let parts = match ret {
        Type::Named { h, args: Some(a) } if h == "Result" && a.len() == 2 => [Some(("ok", &a[0], in_options(&a[0]))), Some(("err", &a[1], &a[1]))],
        t => [Some(("value", t, in_options(t))), None],
    };
    parts.into_iter().flatten().filter(|(_, _, own)| matches!(own, Type::Named { h, .. } if !is_builtin_typedef(h)))
}

/// The dictionary of `Respond` that answers a value of type `t`, where `d` answers what is in the
/// `Option`s of that. Without one, that is `d` itself.
pub fn respond_dict(t: &Type, d: Expr) -> Expr {
    fn around(t: &Type) -> Type {
        if let Type::Option { a } = t { Type::Option { a: Box::new(around(a)) } } else { Type::Param { i: 0 } }
    }
    match t {
        Type::Option { .. } => Expr::new(ExprKind::Derive { trait_: "Respond".into(), ty: around(t), d: vec![d] }),
        _ => d,
    }
}

/// What the `Option`s around it hold, if there are any.
pub fn in_options(mut t: &Type) -> &Type {
    while let Type::Option { a } = t {
        t = a;
    }
    t
}

/// The definition `h`, with what it says of the others in its cycle by their hashes instead of
/// their places in it: to check it again.
pub fn by_hash(h: &str, d: &TermDef) -> TermDef {
    let mut d = d.clone();
    if let Some((cycle, _)) = h.rsplit_once('.') {
        d.body = map_expr(d.body, &mut |e| match e.k {
            ExprKind::CRef { i, d } => Expr { k: ExprKind::Ref { h: format!("{cycle}.{i}"), d }, span: e.span },
            k => Expr { k, span: e.span },
        });
    }
    d
}

/// Rebuild `e` with `m` applied to each direct sub-expression (including dictionaries and `using`).
pub fn map_children(e: Expr, m: &mut dyn FnMut(Expr) -> Expr) -> Expr {
    let span = e.span;
    let all = |v: Vec<Expr>, m: &mut dyn FnMut(Expr) -> Expr| v.into_iter().map(&mut *m).collect::<Vec<_>>();
    let k = match e.k {
        ExprKind::Call { f, args, using, pipe } => ExprKind::Call { f: Box::new(m(*f)), args: all(args, m), using: using.map(|u| all(u, m)), pipe },
        ExprKind::Ref { h, d } => ExprKind::Ref { h, d: d.map(|d| all(d, m)) },
        ExprKind::CRef { i, d } => ExprKind::CRef { i, d: d.map(|d| all(d, m)) },
        ExprKind::BRef { name, d } => ExprKind::BRef { name, d: d.map(|d| all(d, m)) },
        ExprKind::Builtin { name, d } => ExprKind::Builtin { name, d: d.map(|d| all(d, m)) },
        ExprKind::Method { trait_, m: name, d } => ExprKind::Method { trait_, m: name, d: d.map(|d| Box::new(m(*d))) },
        ExprKind::Derive { trait_, ty, d } => ExprKind::Derive { trait_, ty, d: all(d, m) },
        ExprKind::Lam { params, body } => ExprKind::Lam { params, body: Box::new(m(*body)) },
        ExprKind::Let { n, t, value, body, fields } => {
            let value = Box::new(m(*value));
            ExprKind::Let { n, t, value, body: Box::new(m(*body)), fields }
        }
        ExprKind::If { c, t, e } => {
            let c = Box::new(m(*c));
            let t = Box::new(m(*t));
            ExprKind::If { c, t, e: Box::new(m(*e)) }
        }
        ExprKind::Match { scrut, cases, let_else } => {
            let scrut = Box::new(m(*scrut));
            ExprKind::Match { scrut, cases: cases.into_iter().map(|c| shadow_core::ast::Case { pat: c.pat, body: m(c.body), span: None }).collect(), let_else }
        }
        ExprKind::Record { type_, fields, short } => ExprKind::Record { type_, fields: fields.into_iter().map(|(n, x)| (n, m(x))).collect(), short },
        ExprKind::Field { e, name } => ExprKind::Field { e: Box::new(m(*e)), name },
        ExprKind::Ctor { type_, ctor, args, as_fn } => ExprKind::Ctor { type_, ctor, args: all(args, m), as_fn },
        ExprKind::List { items } => ExprKind::List { items: all(items, m) },
        ExprKind::Try { e } => ExprKind::Try { e: Box::new(m(*e)) },
        ExprKind::Handle { eff, args, state, body, ops, ret } => {
            let state = state.map(|s| Box::new(HandleState { n: s.n, init: Box::new(m(*s.init)), t: s.t }));
            let body = Box::new(m(*body));
            let ops = ops.into_iter().map(|c| HandleClause { op: c.op, names: c.names, body: m(c.body) }).collect();
            let ret = ret.map(|c| Box::new(HandleClause { op: c.op, names: c.names, body: m(c.body) }));
            ExprKind::Handle { eff, args, state, body, ops, ret }
        }
        ExprKind::Resume { v, s } => {
            let v = Box::new(m(*v));
            ExprKind::Resume { v, s: s.map(|s| Box::new(m(*s))) }
        }
        other => other,
    };
    Expr { k, span }
}

/// Apply `f` to every sub-expression (post-order), rebuilding the tree.
pub fn map_expr(e: Expr, f: &mut dyn FnMut(Expr) -> Expr) -> Expr {
    let inner = map_children(e, &mut |x| map_expr(x, f));
    f(inner)
}

/// Hand the direct sub-expressions of `e` to `f`, in the order map_children visits them.
fn each_child<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    match &e.k {
        ExprKind::Call { f: called, args, using, .. } => {
            f(called);
            args.iter().chain(using.iter().flatten()).for_each(f);
        }
        ExprKind::Ref { d: Some(d), .. } | ExprKind::CRef { d: Some(d), .. } | ExprKind::BRef { d: Some(d), .. } | ExprKind::Builtin { d: Some(d), .. } => {
            d.iter().for_each(f)
        }
        ExprKind::Method { d: Some(d), .. } => f(d),
        ExprKind::Derive { d, .. } => d.iter().for_each(f),
        ExprKind::Lam { body, .. } => f(body),
        ExprKind::Let { value, body, .. } => {
            f(value);
            f(body);
        }
        ExprKind::If { c, t, e } => [c, t, e].into_iter().for_each(|x| f(x)),
        ExprKind::Match { scrut, cases, .. } => {
            f(scrut);
            cases.iter().for_each(|c| f(&c.body));
        }
        ExprKind::Record { fields, .. } => fields.iter().for_each(|(_, x)| f(x)),
        ExprKind::Field { e, .. } | ExprKind::Try { e } => f(e),
        ExprKind::Ctor { args, .. } => args.iter().for_each(f),
        ExprKind::List { items } => items.iter().for_each(f),
        ExprKind::Handle { state, body, ops, ret, .. } => {
            state.iter().for_each(|s| f(&s.init));
            f(body);
            ops.iter().chain(ret.as_deref()).for_each(|c| f(&c.body));
        }
        ExprKind::Resume { v, s } => {
            f(v);
            s.iter().for_each(|s| f(s));
        }
        _ => {}
    }
}

/// The direct sub-expressions of `e`, in the order map_children visits them.
pub fn children(e: &Expr) -> Vec<&Expr> {
    let mut out = Vec::new();
    each_child(e, &mut |c| out.push(c));
    out
}

/// Visit every sub-expression (post-order, as walkExpr does).
pub fn walk_expr<'a>(e: &'a Expr, f: &mut dyn FnMut(&'a Expr)) {
    each_child(e, &mut |c| walk_expr(c, f));
    f(e);
}

/// For each of [children], how many locals it has in scope beside those of `e`.
pub(crate) fn child_binds(e: &Expr) -> Vec<u32> {
    match &e.k {
        ExprKind::Lam { params, .. } => vec![params.len() as u32],
        ExprKind::Let { .. } => vec![0, 1],
        ExprKind::Match { cases, .. } => std::iter::once(0).chain(cases.iter().map(|c| pat_binds(&c.pat).len() as u32)).collect(),
        ExprKind::Handle { state, ops, ret, .. } => {
            let kept = state.is_some() as u32;
            let clauses = ops.iter().chain(ret.as_deref()).map(|c| kept + c.names.len() as u32);
            state.iter().map(|_| 0).chain([0]).chain(clauses).collect()
        }
        _ => vec![0; children(e).len()],
    }
}

/// What an expression takes from the code around it, in the order it does, each once.
#[derive(Default)]
pub struct Reads {
    /// Locals, by their de Bruijn index around the expression.
    pub locals: Vec<u32>,
    /// Dictionaries of the definition it is in.
    pub dicts: Vec<u32>,
    /// Whether it names a member of that definition's own cycle.
    pub cycle: bool,
    /// How many nodes it has.
    pub nodes: usize,
}

pub fn reads(e: &Expr) -> Reads {
    fn add(to: &mut Vec<u32>, i: u32) {
        if !to.contains(&i) {
            to.push(i);
        }
    }
    // `own`: how many locals in scope at `e` are the expression's.
    fn go(e: &Expr, own: u32, r: &mut Reads) {
        r.nodes += 1;
        match &e.k {
            ExprKind::Local { i } if *i >= own => add(&mut r.locals, i - own),
            ExprKind::Dict { i } => add(&mut r.dicts, *i),
            ExprKind::CRef { .. } => r.cycle = true,
            _ => {}
        }
        for (c, n) in children(e).into_iter().zip(child_binds(e)) {
            go(c, own + n, r);
        }
    }
    let mut r = Reads::default();
    go(e, 0, &mut r);
    r
}

/// `e` with what it takes from the code around it numbered as in `r`, which [reads] found, and
/// without its place in the source: the same code written at two places is the same then,
/// whatever else is in scope there.
pub fn settled(e: &Expr, r: &Reads) -> Expr {
    fn unplaced(p: &mut Pat) {
        if let Pat::Ctor { args, span, of, .. } = p {
            *span = None;
            of.clear();
            args.iter_mut().for_each(unplaced);
        }
    }
    fn go(mut e: Expr, own: u32, r: &Reads) -> Expr {
        let nth = |all: &[u32], i: u32| all.iter().position(|&x| x == i).map_or(i, |k| k as u32);
        match &mut e.k {
            ExprKind::Local { i } if *i >= own => *i = own + nth(&r.locals, *i - own),
            ExprKind::Dict { i } => *i = nth(&r.dicts, *i),
            ExprKind::Match { cases, .. } => cases.iter_mut().for_each(|c| unplaced(&mut c.pat)),
            _ => {}
        }
        let mut binds = child_binds(&e).into_iter();
        map_children(e, &mut |c| go(c, own + binds.next().unwrap_or(0), r))
    }
    go(e.clone(), 0, r)
}

/// Flattened trait bounds of a definition's type parameters: dictionary i is for bounds[i].
pub fn flat_bounds(tparams: Option<&[TParam]>) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (i, p) in tparams.unwrap_or_default().iter().enumerate() {
        for t in p.bounds.iter().flatten() {
            out.push((i, t.clone()));
        }
    }
    out
}

/// Attach tparams only when there are some, so non-generic definitions keep their hashes.
pub fn with_tparams(mut d: TermDef, tparams: Option<Vec<TParam>>) -> TermDef {
    d.tparams = tparams.filter(|t| !t.is_empty());
    d
}

/// Map every type mentioned by a term definition (signature, lambda params, let annotations).
pub fn map_term_types(d: &TermDef, f: &mut dyn FnMut(Type) -> Type) -> TermDef {
    // Trait keys are type hashes (or builtin names), so they move with the types.
    fn tk(k: String, f: &mut dyn FnMut(Type) -> Type) -> String {
        // A granted effect a handler wraps (`with Db`) is a name, not a hash.
        if is_builtin_typedef(&k) || effect_info(&k).is_some() {
            return k;
        }
        match map_type(named(&k), f) {
            Type::Named { h, .. } => h,
            _ => k,
        }
    }
    let body = map_expr(d.body.clone(), &mut |e| {
        let span = e.span.clone();
        let k = match e.k {
            ExprKind::Method { trait_, m, d } => ExprKind::Method { trait_: tk(trait_, f), m, d },
            ExprKind::Op { eff, op } => ExprKind::Op { eff: tk(eff, f), op },
            ExprKind::Origin { h } => ExprKind::Origin { h: tk(h, f) },
            ExprKind::Asset { h } => ExprKind::Asset { h: tk(h, f) },
            ExprKind::Signal { h } => ExprKind::Signal { h: tk(h, f) },
            ExprKind::Handle { eff, args, state, body, ops, ret } => ExprKind::Handle {
                eff: tk(eff, f),
                args: args.map(|a| a.into_iter().map(|t| map_type(t, f)).collect()),
                state: state.map(|s| Box::new(HandleState { t: s.t.map(|t| map_type(t, f)), ..*s })),
                body,
                ops,
                ret,
            },
            ExprKind::Derive { trait_, ty, d } => ExprKind::Derive { trait_: tk(trait_, f), ty: map_type(ty, f), d },
            ExprKind::Lam { params, body } => ExprKind::Lam {
                params: params.into_iter().map(|p| shadow_core::ast::Param { n: p.n, t: map_type(p.t, f), inferred: p.inferred }).collect(),
                body,
            },
            ExprKind::Let { n, t: Some(t), value, body, fields } => ExprKind::Let { n, t: Some(map_type(t, f)), value, body, fields },
            ExprKind::Record { type_, fields, short } => match map_type(named(&type_), f) {
                Type::Named { h, .. } => ExprKind::Record { type_: h, fields, short },
                _ => ExprKind::Record { type_, fields, short },
            },
            ExprKind::Ctor { type_, ctor, args, as_fn } if type_ != "Option" && !is_builtin_typedef(&type_) => match map_type(named(&type_), f) {
                Type::Named { h, .. } => ExprKind::Ctor { type_: h, ctor, args, as_fn },
                _ => ExprKind::Ctor { type_, ctor, args, as_fn },
            },
            k => k,
        };
        Expr { k, span }
    });
    let tparams = d.tparams.as_ref().map(|ps| {
        ps.iter()
            .map(|p| TParam { n: p.n.clone(), eff: p.eff, bounds: p.bounds.as_ref().map(|b| b.iter().map(|k| tk(k.clone(), f)).collect()) })
            .collect::<Vec<_>>()
    });
    let mut out = with_tparams(TermDef { sig: map_type(d.sig.clone(), f), body, tparams: None, impl_: None, labels: None, spans: d.spans.clone() }, tparams);
    if let Some(i) = &d.impl_ {
        out.impl_ = Some(shadow_core::ast::Impl { trait_: tk(i.trait_.clone(), f), named: i.named });
    }
    out.labels = d.labels.clone();
    out
}

/// The local variable that a record's `field: x` copies, if it copies one's field of that name.
pub fn copied_from(field: &str, x: &Expr) -> Option<u32> {
    match &x.k {
        ExprKind::Field { e, name } if name == field => match e.k {
            ExprKind::Local { i } => Some(i),
            _ => None,
        },
        _ => None,
    }
}

/// The local that a record copies most fields of: `T { f: x, ..m }` is stored as `T { f: x, g: m.g }`
/// and prints back as it was written.
pub fn spread_from(fields: &[(String, Expr)]) -> Option<u32> {
    let mut count: Vec<(u32, usize)> = vec![];
    for i in fields.iter().filter_map(|(f, x)| copied_from(f, x)) {
        match count.iter_mut().find(|(j, _)| *j == i) {
            Some(c) => c.1 += 1,
            None => count.push((i, 1)),
        }
    }
    count.into_iter().min_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0))).map(|c| c.0)
}

/// `d` with every `..m` in a record of one of these types copying the fields the type has now,
/// as if its text had been saved again.
pub fn spread_again(d: &TermDef, fields_now: &dyn Fn(&str) -> Option<Vec<String>>) -> TermDef {
    let mut d = d.clone();
    d.body = map_expr(d.body, &mut |e| match e.k {
        ExprKind::Record { type_, mut fields, short } => {
            if let (Some(now), Some(m)) = (fields_now(&type_), spread_from(&fields)) {
                fields.retain(|(f, x)| copied_from(f, x) != Some(m));
                let rest: Vec<String> = now.into_iter().filter(|f| !fields.iter().any(|(g, _)| g == f)).collect();
                fields.extend(rest.into_iter().map(|f| {
                    let from = Box::new(Expr::new(ExprKind::Local { i: m }));
                    (f.clone(), Expr::new(ExprKind::Field { e: from, name: f }))
                }));
            }
            Expr { k: ExprKind::Record { type_, fields, short }, span: e.span }
        }
        k => Expr { k, span: e.span },
    });
    d
}

/// Visit the hash of each function and table that a definition refers to directly, as often as it
/// does. Code in a cycle refers to the others in there by their place in it, not by a hash.
pub fn each_term<'a>(d: &'a Def, f: &mut dyn FnMut(&'a str)) {
    let called = |e: &'a Expr, f: &mut dyn FnMut(&'a str)| {
        walk_expr(e, &mut |e| {
            if let ExprKind::Ref { h, .. } = &e.k {
                f(h);
            }
        })
    };
    match d {
        Def::Type(_) => {}
        Def::Lib(l) => l.exports.values().for_each(|h| f(h)),
        Def::Table(t) => {
            t.from.iter().flatten().flat_map(|m| std::iter::once(&m.up).chain(&m.down)).for_each(|h| f(h));
            t.rules.iter().for_each(|r| called(r, f));
        }
        Def::Fn(t) | Def::Test(t) => called(&t.body, f),
    }
}

/// The rules of a table as the function that gives them, `fn(): List<TableRule<Int, Invoice>>`: so
/// they are checked, hashed and followed as any code is.
pub fn rules_term(t: &TableDef) -> Option<TermDef> {
    (!t.rules.is_empty()).then(|| rules_as_term(&t.key, &t.row, t.rules.clone()))
}

/// [`rules_term`] of a table that is not made yet. Each rule says its type for itself, or the rest
/// would have to have the type of the first.
pub fn rules_as_term(key: &Type, row: &Type, rules: Vec<Expr>) -> TermDef {
    let rule = Type::Named { h: "TableRule".into(), args: Some(vec![key.clone(), row.clone()]) };
    let items = rules
        .into_iter()
        .map(|r| {
            let body = Box::new(Expr::new(ExprKind::Local { i: 0 }));
            Expr::new(ExprKind::Let { n: "rule".into(), t: Some(rule.clone()), value: Box::new(r), body, fields: 0 })
        })
        .collect();
    TermDef {
        sig: Type::Fn { params: vec![], ret: Box::new(Type::List { a: Box::new(rule) }), eff: vec![] },
        body: Expr::new(ExprKind::Lam { params: vec![], body: Box::new(Expr::new(ExprKind::List { items })) }),
        tparams: None,
        impl_: None,
        labels: None,
        spans: None,
    }
}

/// The rules that a function of [`rules_as_term`] gives.
pub fn rules_in(d: TermDef) -> Vec<Expr> {
    let ExprKind::Lam { body, .. } = d.body.k else { return vec![] };
    let ExprKind::List { items } = body.k else { return vec![] };
    items.into_iter().map(|x| if let ExprKind::Let { value, .. } = x.k { *value } else { x }).collect()
}

/// The tables that the rules of `t` name, by the names they were made with.
pub fn tables_in_rules(t: &TableDef) -> BTreeSet<&String> {
    let mut out = BTreeSet::new();
    t.rules.iter().for_each(|r| walk_expr(r, &mut |e: &Expr| out.extend(if let ExprKind::Table { name } = &e.k { Some(name) } else { None })));
    out
}

/// Hashes a definition refers to directly (terms and types).
pub fn direct_deps(d: &Def) -> (BTreeSet<String>, BTreeSet<String>) {
    let mut terms = BTreeSet::new();
    let mut types = BTreeSet::new();
    each_term(d, &mut |h| {
        if !terms.contains(h) {
            terms.insert(h.to_string());
        }
    });
    let add_type = |t: &Type, types: &mut BTreeSet<String>| {
        walk_type(t, &mut |x| {
            if let Type::Named { h, .. } = x
                && !is_builtin_typedef(h)
            {
                types.insert(h.clone());
            }
        })
    };
    match d {
        Def::Type(td) => {
            for (_, t) in td.record.iter().flatten() {
                add_type(t, &mut types);
            }
            for (_, ts) in td.variants.iter().flatten() {
                for t in ts {
                    add_type(t, &mut types);
                }
            }
            if let Some(t) = &td.signal {
                add_type(t, &mut types);
            }
        }
        Def::Lib(_) => {}
        Def::Table(t) => {
            add_type(&t.key, &mut types);
            add_type(&t.row, &mut types);
            for m in t.from.iter().flatten() {
                add_type(&m.from, &mut types);
                add_type(&m.to, &mut types);
            }
            types.extend(rules_term(t).into_iter().flat_map(|rules| direct_deps(&Def::Fn(rules.into())).1));
        }
        Def::Fn(t) | Def::Test(t) => {
            // Trait keys count as type dependencies (walk_term_types visits them as types).
            walk_term_types(t, &mut |x| {
                if let Type::Named { h, .. } = x
                    && !is_builtin_typedef(h)
                {
                    types.insert(h.clone());
                }
            });
            #[cfg(debug_assertions)]
            {
                let mut slow = BTreeSet::new();
                map_term_types(t, &mut |x| {
                    if let Type::Named { h, .. } = &x
                        && !is_builtin_typedef(h)
                    {
                        slow.insert(h.clone());
                    }
                    x
                });
                debug_assert_eq!(slow, types, "walk_term_types must visit what map_term_types maps");
            }
        }
    }
    (terms, types)
}

/// The builtin a chained route's definition calls. Promote writes these definitions: nobody can
/// write a call of it, or of the next one.
pub const ROUTER_SERVE: &str = "Router.serve";
/// The builtin a route's definition calls to answer its handler's value through the program's
/// `impl Respond` (when nothing is in front of the handler; `Router.serve` does it otherwise).
pub const ROUTER_RESPOND: &str = "Router.respond";

/// Built-ins that were taken away before 1.0. Code stored with them still loads, and says what is
/// missing if it runs.
const GONE: [&str; 13] = [
    "Bytes.sha256",
    "Email",
    "Email.send",
    "Http.fetch",
    "Http.fetchAuth",
    "Http.get",
    "Http.sendAuth",
    "Passkey",
    "Passkey.verifyAssertion",
    "Passkey.verifyRegistration",
    "Payments",
    "Payments.charge",
    "Signal.called",
];

/// Built-ins that took their arguments in another order before 1.0: which of today's came first,
/// second, .. Code stored with them still checks ([`crate::typecheck::TypeEnv::saved_before`]) and
/// runs.
const TURNED: [(&str, &[usize]); 2] = [("Html.map", &[1, 0]), ("Task.mapUpTo", &[1, 0, 2])];

/// The order in which code of an earlier version may give this built-in its arguments.
pub fn order_before(name: &str) -> Option<&'static [usize]> {
    TURNED.iter().find(|(turned, _)| *turned == name).map(|(_, order)| *order)
}

/// A built-in that this definition uses and no version of Shadowlang up to this one had: a
/// function, a type, a trait or an effect. So a newer version made the definition.
pub fn unknown_builtin(d: &Def) -> Option<String> {
    let mut found: Option<String> = None;
    let mut see = |name: &str, known: bool| {
        if !known && found.is_none() && ![IMPLS_INSIDE, ROUTER_SERVE, ROUTER_RESPOND].contains(&name) && !GONE.contains(&name) {
            found = Some(name.to_string());
        }
    };
    // Everything else that has a name, and not a hash, is built in.
    let in_type = |t: &Type, see: &mut dyn FnMut(&str, bool)| match t {
        Type::Named { h, .. } => see(h, shadow_core::hash::has_hash_prefix(h) || is_builtin_typedef(h)),
        Type::Fn { eff, .. } => eff.iter().filter(|e| is_granted(e)).for_each(|e| see(eff_base(e), effect_info(e).is_some())),
        _ => {}
    };
    match d {
        Def::Fn(t) | Def::Test(t) => {
            walk_expr(&t.body, &mut |e| {
                if let ExprKind::Builtin { name, .. } = &e.k {
                    see(name, builtin(name).is_some());
                }
            });
            walk_term_types(t, &mut |t| in_type(t, &mut see));
        }
        Def::Type(t) => {
            let parts = t.record.iter().flatten().map(|(_, t)| t).chain(t.variants.iter().flatten().flat_map(|(_, ts)| ts)).chain(&t.signal);
            parts.for_each(|t| walk_type(t, &mut |t| in_type(t, &mut see)));
        }
        Def::Table(t) => {
            let moved = t.from.iter().flatten().flat_map(|m| [&m.from, &m.to]);
            [&t.key, &t.row].into_iter().chain(moved).for_each(|t| walk_type(t, &mut |t| in_type(t, &mut see)));
            return found.or_else(|| rules_term(t).and_then(|rules| unknown_builtin(&Def::Fn(rules.into()))));
        }
        Def::Lib(_) => {}
    }
    found
}

/// Every type [`map_type`] would pass to its function, visited in place.
fn visit_type(t: &Type, f: &mut dyn FnMut(&Type)) {
    match t {
        Type::List { a } | Type::Option { a } => visit_type(a, f),
        Type::Fn { params, ret, eff } => {
            for p in params {
                visit_type(p, f);
            }
            visit_type(ret, f);
            for e in eff {
                // Rare (an origin's or a local effect's types): mapping is the simplest way to reach them.
                map_eff_atom(e, &mut |x| {
                    f(&x);
                    x
                });
            }
        }
        Type::Named { args: Some(args), .. } | Type::SelfRef { args: Some(args) } => {
            for a in args {
                visit_type(a, f);
            }
        }
        _ => {}
    }
    f(t);
}

/// Every type [`map_term_types`] would pass to its function, visited without rebuilding the
/// definition (finding a definition's dependencies is on the path of every load).
pub fn walk_term_types(d: &TermDef, f: &mut dyn FnMut(&Type)) {
    fn tk(k: &str, f: &mut dyn FnMut(&Type)) {
        if is_builtin_typedef(k) || effect_info(k).is_some() {
            return;
        }
        f(&named(k));
    }
    walk_expr(&d.body, &mut |e| match &e.k {
        ExprKind::Method { trait_, .. } => tk(trait_, f),
        ExprKind::Op { eff, .. } => tk(eff, f),
        ExprKind::Origin { h } | ExprKind::Asset { h } | ExprKind::Signal { h } => tk(h, f),
        ExprKind::Handle { eff, args, state, .. } => {
            tk(eff, f);
            for t in args.iter().flatten() {
                visit_type(t, f);
            }
            if let Some(t) = state.as_ref().and_then(|s| s.t.as_ref()) {
                visit_type(t, f);
            }
        }
        ExprKind::Derive { trait_, ty, .. } => {
            tk(trait_, f);
            visit_type(ty, f);
        }
        ExprKind::Lam { params, .. } => {
            for p in params {
                visit_type(&p.t, f);
            }
        }
        ExprKind::Let { t: Some(t), .. } => visit_type(t, f),
        ExprKind::Record { type_, .. } => f(&named(type_)),
        ExprKind::Ctor { type_, .. } if type_ != "Option" && !is_builtin_typedef(type_) => f(&named(type_)),
        _ => {}
    });
    for p in d.tparams.iter().flatten() {
        for k in p.bounds.iter().flatten() {
            tk(k, f);
        }
    }
    visit_type(&d.sig, f);
    if let Some(i) = &d.impl_ {
        tk(&i.trait_, f);
    }
}

/// True when type parameter i appears in a signature only as the message type of Html or Attribute.
pub fn msg_only_param(sig: &Type, i: u32) -> bool {
    let mut uses = 0;
    let mut other = false;
    fn walk(t: &Type, i: u32, uses: &mut u32, other: &mut bool) {
        match t {
            Type::Param { i: j } if *j == i => *other = true,
            Type::List { a } | Type::Option { a } => walk(a, i, uses, other),
            Type::Fn { params, ret, .. } => {
                for p in params {
                    walk(p, i, uses, other);
                }
                walk(ret, i, uses, other);
            }
            Type::Named { h, args } => {
                let args = args.as_deref().unwrap_or_default();
                if (h == "Html" || h == "Attribute") && args.len() == 1 && matches!(args[0], Type::Param { i: j } if j == i) {
                    *uses += 1;
                } else {
                    for a in args {
                        walk(a, i, uses, other);
                    }
                }
            }
            Type::SelfRef { args } => {
                for a in args.iter().flatten() {
                    walk(a, i, uses, other);
                }
            }
            _ => {}
        }
    }
    walk(sig, i, &mut uses, &mut other);
    uses > 0 && !other
}

pub fn pat_binds(p: &Pat) -> Vec<String> {
    match p {
        Pat::Bind { n } => vec![n.clone()],
        Pat::Ctor { args, .. } => args.iter().flat_map(pat_binds).collect(),
        _ => vec![],
    }
}

/// The hash a definition is stored under: sh1 of its stripped JSON.
pub fn def_hash(d: &Def) -> String {
    shadow_core::hash_of(&shadow_core::strip_names_owned(serde_json::to_value(d).expect("def json")))
}

/// Canonical JSON of a type, for comparing types structurally.
pub fn type_key(t: &Type) -> String {
    canonical(&serde_json::to_value(t).expect("type json"))
}
