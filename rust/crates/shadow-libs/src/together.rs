//! Libraries that share a type agree on it (see `shadow_codebase::shared`), so an upgrade often
//! has to move several at once. Where one was refused for that (S0915), this looks for the
//! releases that do agree, and says which command takes them.

use crate::*;
use shadow_core::error::Help;
use std::cmp::Ordering;

/// How many releases of a library are looked at, the newest first.
const LOOKED_AT: usize = 8;

/// The registry that the releases of each library come from, by the alias it has here.
pub type Homes = HashMap<String, Registry>;

/// A library that was asked for: to be moved, or to be added under an alias.
pub struct Asked<'a> {
    pub alias: &'a str,
    pub name: &'a str,
    pub version: Option<&'a str>,
}

/// The library and the version that `css@0.3.0` names, or `css` with a version given apart. An
/// error says what is wrong with it.
pub fn at_version<'a>(arg: &'a str, version: Option<&'a str>) -> std::result::Result<(&'a str, Option<&'a str>), String> {
    match arg.split_once('@') {
        None => Ok((arg, version)),
        Some((name, v)) if version.is_none() && !name.is_empty() && !v.is_empty() => Ok((name, Some(v))),
        Some((name, _)) => Err(format!("one version of `{name}` at a time: `{name}@1.2.0`, or `--version 1.2.0`")),
    }
}

/// The libraries that an upgrade names, each with the version that it is to have if one is given.
pub fn to_move<'a>(args: &'a [String], version: Option<&'a str>, allows: bool) -> std::result::Result<Vec<(&'a str, Option<&'a str>)>, String> {
    if args.len() > 1 && version.is_some() {
        return Err(format!("`--version` is for one library; with several, write `{}@1.2.0`", args[0]));
    }
    if args.len() > 1 && allows {
        return Err("`--allow` is for one library: allow it what it needs first, then move them together".into());
    }
    let mut out: Vec<(&str, Option<&str>)> = vec![];
    for a in args {
        let (alias, v) = at_version(a, version)?;
        if out.iter().any(|(x, _)| *x == alias) {
            return Err(format!("`{alias}` is named twice"));
        }
        out.push((alias, v));
    }
    Ok(out)
}

/// The address of the registry that a pinned library's releases come from: the one that its pin
/// names, the one that is `set`, or the public one for `shadowlang/*`.
pub fn home_address(pin: &LibDef, set: Option<String>) -> Option<String> {
    pin.source.clone().or(set).or_else(|| default_registry(&pin.name).map(str::to_string))
}

/// Which release each library is at, or would be.
type Pins = IndexMap<String, Arc<LibDef>>;

/// The versions of a library, the newest first, that are newer than the one it is at.
async fn newer(reg: Option<&Registry>, name: &str, at: Option<&LibDef>) -> Option<Vec<String>> {
    let all = if name == STD_NAME { vec![std_version()] } else { reg?.versions(name).await.ok()? };
    let newer = |v: &String| at.is_none_or(|p| compare_versions(v, &p.version).is_ok_and(|o| o == Ordering::Greater));
    Some(all.into_iter().rev().filter(newer).take(LOOKED_AT).collect())
}

/// A release as it would be pinned, whatever it performs.
async fn as_pin(cb: &mut Codebase, reg: Option<&Registry>, name: &str, version: Option<&str>) -> Result<Arc<LibDef>> {
    let hash = if name == STD_NAME {
        toolchain_std(cb, version).await?
    } else {
        let reg = reg.ok_or_else(|| no_registry(&format!("look {name} up in")))?;
        let (_, hash) = reg.release_of(name, version).await?;
        fetch_release(reg.store.clone(), cb.store.as_ref(), &hash).await?;
        hash
    };
    let v = verify_release(cb, &hash, &mut HashMap::new()).await?;
    let def = make_pin(cb, &v, &v.footprint, false, None)?;
    let Def::Lib(l) = &*cb.def(&def) else { unreachable!("make_pin stores a lib") };
    Ok(l.clone())
}

/// What libraries don't agree on.
struct Odds {
    /// The one whose API has the type, by its alias.
    library: String,
    /// The library that the type is from.
    from: String,
}

fn at_odds(e: &ShadowError) -> Option<Odds> {
    let of = |v: &Value| v.as_str().map(str::to_string);
    Some(Odds { library: of(e.detail.get("library")?)?, from: of(&e.detail.get("shared")?["name"])? })
}

/// Whether an add or an upgrade was refused for the release it would take, so that another one
/// may do.
pub fn another_may_fit(e: &ShadowError) -> bool {
    at_odds(e).is_some() || e.code == "newer"
}

/// An add or an upgrade was refused because libraries don't agree on a type that they share, or
/// because a release needs a newer `shadow`: has the error say what to run instead. `homes` has
/// the registries of the pinned libraries and of the asked ones.
pub async fn say_what_fits(cb: &mut Codebase, branch: &str, asked: &[Asked<'_>], homes: &Homes, mut e: Error) -> Error {
    let Ok(now) = pins_on(cb, branch).await else { return e };
    if at_odds(&e).is_none() {
        e.help.extend(earlier(cb, &now, asked, homes).await.map(Help::msg));
    } else if let Some(help) = what_fits(cb, &now, asked, homes).await {
        e.help = help.into_iter().map(Help::msg).collect();
    }
    e
}

async fn pins_on(cb: &mut Codebase, branch: &str) -> Result<Pins> {
    let ns = cb.get_ns(&cb.ns_hash_of(branch).await?).await?;
    cb.load_ns(&ns).await?;
    Ok(shadow_codebase::libs_of(&ns, cb))
}

/// The newest release of the asked library that this `shadow` can read and that fits.
async fn earlier(cb: &mut Codebase, now: &Pins, asked: &[Asked<'_>], homes: &Homes) -> Option<String> {
    let [Asked { alias, name, version: None }] = asked else { return None };
    let (reg, at) = (homes.get(*alias), now.get(*alias));
    for v in newer(reg, name, at.map(|p| &**p)).await? {
        let Ok(pin) = as_pin(cb, reg, name, Some(&v)).await else { continue };
        let mut with = now.clone();
        with.insert(alias.to_string(), pin);
        if check_shared(cb, &with).await.is_ok() {
            let command = if at.is_some() { format!("upgrade {alias}@{v}") } else { format!("add {name}@{v}") };
            return Some(format!("`{name}` {v} fits this one: `shadow lib {command}`"));
        }
    }
    None
}

/// Libraries that agree, and which of them had to take another release than they would have, with
/// whether it is the newest.
struct Agreed {
    pins: Pins,
    moved: IndexMap<String, bool>,
}

impl Agreed {
    /// `std` 0.7.0 and `passkeys` 0.2.0
    fn list(&self, of: &[&str]) -> String {
        listed(of.iter().map(|a| format!("`{a}` {}", self.pins[*a].version)).collect())
    }

    /// The command that takes these releases. It has the version of each that is not the newest.
    fn upgrade(&self, of: &[&str], given: impl Fn(&str) -> bool) -> String {
        let named = |a: &&str| {
            let at = given(a) || self.moved.get(*a) == Some(&false);
            if at { format!("{a}@{}", self.pins[*a].version) } else { a.to_string() }
        };
        format!("`shadow lib upgrade {}`", of.iter().map(named).collect::<Vec<_>>().join(" "))
    }
}

/// Gives the libraries that `may` move other releases until all of `pins` agree. An error says
/// what is left. None if a registry can't be asked.
async fn agree(cb: &mut Codebase, now: &Pins, mut pins: Pins, homes: &Homes, may: impl Fn(&str) -> bool) -> Option<std::result::Result<Agreed, Odds>> {
    let mut moved: IndexMap<String, bool> = IndexMap::new();
    'next: while let Err(e) = check_shared(cb, &pins).await {
        let mut odds = at_odds(&e)?;
        let library = odds.library.clone();
        let other = pins.iter().find(|(_, p)| p.name == odds.from).map(|(a, _)| a.clone())?;
        for alias in [&library, &other].into_iter().filter(|a| may(a) && !moved.contains_key(*a)) {
            let name = pins[alias].name.clone();
            for (i, v) in newer(homes.get(alias), &name, now.get(alias).map(|p| &**p)).await?.iter().enumerate() {
                let Ok(pin) = as_pin(cb, homes.get(alias), &name, Some(v)).await else { continue };
                let mut with = pins.clone();
                with.insert(alias.clone(), pin);
                match check_pin_shared(cb, &library, &with[&library].clone(), &with).await {
                    Ok(()) => {
                        moved.insert(alias.clone(), i == 0);
                        pins = with;
                        continue 'next;
                    }
                    Err(e) if i == 0 && *alias == library => odds = at_odds(&e).unwrap_or(odds),
                    Err(_) => {}
                }
            }
        }
        return Some(Err(odds));
    }
    Some(Ok(Agreed { pins, moved }))
}

async fn what_fits(cb: &mut Codebase, now: &Pins, asked: &[Asked<'_>], homes: &Homes) -> Option<Vec<String>> {
    let mut pins = now.clone();
    for a in asked {
        let pin = as_pin(cb, homes.get(a.alias), a.name, a.version).await.ok()?;
        pins.insert(a.alias.into(), pin);
    }
    let asked_for = |alias: &str| asked.iter().find(|a| a.alias == alias);
    let given = |alias: &str| asked_for(alias).is_some_and(|a| a.version.is_some());
    // Either others go along with what was asked for, or that takes an earlier release.
    let along = agree(cb, now, pins.clone(), homes, |a| asked_for(a).is_none()).await?;
    let adds = asked.iter().find(|a| !now.contains_key(a.alias));
    let mut help = vec![];
    if let Ok(fits) = &along {
        let others: Vec<&str> = fits.moved.keys().map(String::as_str).collect();
        help.push(match adds {
            Some(new) => format!("{} would fit: {}, then add `{}`", fits.list(&others), fits.upgrade(&others, given), new.name),
            None => {
                let all: Vec<&str> = asked.iter().map(|a| a.alias).chain(others).collect();
                format!("{} fit together: {}", fits.list(&all), fits.upgrade(&all, given))
            }
        });
    }
    if (adds.is_some() || help.is_empty())
        && let Ok(fits) = agree(cb, now, pins.clone(), homes, |a| asked_for(a).is_some() && !given(a)).await?
    {
        let all: Vec<&str> = asked.iter().map(|a| a.alias).collect();
        help.push(match adds {
            Some(new) => format!("`{}` {1} fits what is here: `shadow lib add {0}@{1}`", new.name, fits.pins[new.alias].version),
            None if all.len() == 1 => format!("{} fits: {}", fits.list(&all), fits.upgrade(&all, given)),
            None => format!("{} fit together: {}", fits.list(&all), fits.upgrade(&all, given)),
        });
    }
    if let (true, Err(odds)) = (help.is_empty(), along) {
        let on = pins.values().find(|p| p.name == odds.from)?;
        help.push(format!("{} has no release yet that fits {} {}; its publisher has to make one", pins[&odds.library].name, on.name, on.version));
    }
    Some(help)
}

/// `a`, `b` and `c`
pub(crate) fn listed(mut each: Vec<String>) -> String {
    match each.pop() {
        Some(last) if !each.is_empty() => format!("{} and {last}", each.join(", ")),
        last => last.unwrap_or_default(),
    }
}
