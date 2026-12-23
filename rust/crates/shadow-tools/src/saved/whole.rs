//! All of a branch's code as files, for a folder that has none of it yet.

use super::File;
use super::layout::{Kind, Piece, arrange, file_name, in_order, text_of};
use super::notes::{At, Notes, Saved};
use super::parts::{Part, parts_of};
use crate::nav::Result;
use indexmap::IndexMap;
use serde_json::json;
use shadow_codebase::docs::README;
use shadow_codebase::{Codebase, DocMap, NsMap, with_visibility};
use shadow_core::asset::{ext_for, sha256_hex};
use shadow_core::ast::{Def, Type};
use shadow_core::error::ShadowError;
use shadow_deploy::env::Environments;
use std::collections::{HashMap, HashSet};

/// A branch as the files of a project.
pub struct Whole {
    pub files: Vec<Written>,
    /// The definitions that no file has, as they still use older versions: each with what of.
    pub behind: Vec<(String, Vec<String>)>,
    /// Whether it is an app: something in it gives the routes.
    pub app: bool,
    at: At,
}

/// One of them, with what it is made of.
pub struct Written {
    /// Its path in the project: `app.shd`, `shop/cart.shd`, `docs/setup.md`.
    pub path: String,
    pub text: String,
    /// The definitions in it, in their order. None: it is a guide.
    pub names: Vec<String>,
    /// The files of its assets, by the paths that it names them with, from its own folder on.
    pub assets: Vec<(String, Vec<u8>)>,
    said: IndexMap<String, String>,
}

impl Written {
    fn new(path: String, text: String, names: Vec<String>, assets: Vec<(String, Vec<u8>)>, guide: Option<&str>) -> Written {
        let parts = parts_of(&File { path: &path, label: &path, text: &text, assets: &assets, guide });
        let said = parts.map(|(parts, _)| parts.iter().map(|p: &Part| (p.key(), p.digest.clone())).collect()).unwrap_or_default();
        Written { path, text, names, assets, said }
    }
}

impl Whole {
    /// Note that the project has these files now, as if it had saved them.
    pub fn keep(self, notes: &Notes, branch: &str) {
        for file in self.files {
            notes.keep(&file.path, branch, Saved { at: self.at.clone(), said: file.said, ..Default::default() });
        }
    }
}

/// All of a branch as files. `name` is what the project is called: its main file has that name
/// if it is no app.
pub async fn whole(envs: &mut Environments, branch: &str, name: &str) -> Result<Whole> {
    let cb = &mut envs.cb;
    let Some((ptr, _)) = cb.get_branch(branch).await? else {
        return Err(Box::new(ShadowError::simple("missing", format!("no branch named '{branch}'"))));
    };
    let (ns, map) = (cb.get_ns(&ptr.ns).await?, cb.doc_map(branch).await?);
    let at = At { ns: ptr.ns, docs: map.hash() };
    let docs = map.names.values().map(|e| &e.doc).chain(map.pages.values()).chain(map.guides.values()).chain(&map.readme);
    let docs: Vec<String> = docs.cloned().collect();
    cb.load_ns(&ns).await?;
    cb.preload_docs(docs).await;
    let (pieces, behind) = pieces(cb, &ns, &map).await?;
    let app = pieces.iter().any(|p| p.routes);
    let main = if app { "app" } else { name };
    let mut files = vec![];
    let mut places = Places::default();
    for (file, its) in arrange(&pieces, main) {
        let its: Vec<&Piece> = its.into_iter().map(|i| &pieces[i]).collect();
        let mut text = text_of(its.iter().copied());
        let mut assets = vec![];
        for p in its.iter().filter(|p| p.kind == Kind::Outside) {
            let Some((meta, bytes)) = cb.asset(&ns[&p.name]).await? else { continue };
            let path = places.of(&file, &p.name, ext_for(&meta.media), &sha256_hex(&bytes));
            let named = |path: &str| format!("asset {} = {}", p.name, json!(path));
            text = text.replacen(&named(&format!("sha256:{}", meta.sha256)), &named(&path), 1);
            if !assets.iter().any(|(there, _)| *there == path) {
                assets.push((path, bytes));
            }
        }
        let names = its.iter().filter(|p| p.kind != Kind::Page).map(|p| p.name.clone()).collect();
        files.push(Written::new(format!("{file}.shd"), text, names, assets, None));
    }
    for (guide, hash) in map.readme.iter().map(|h| (README, h)).chain(map.guides.iter().map(|(n, h)| (n.as_str(), h))) {
        if guide != README && !guide.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-') {
            return Err(Box::new(ShadowError::simple("integrity", format!("{branch} has a guide called `{guide}`, which no file can be"))));
        }
        let text = cb.page_source(&ns, guide, hash).await? + "\n";
        let path = if guide == README { "README.md".into() } else { format!("docs/{guide}.md") };
        files.push(Written::new(path, text, vec![], vec![], Some(guide)));
    }
    Ok(Whole { files, behind, app, at })
}

/// What a file says for each of the branch's own definitions and pages. And the definitions that no
/// file can say, with what they use older versions of.
async fn pieces(cb: &mut Codebase, ns: &NsMap, map: &DocMap) -> Result<(Vec<Piece>, Vec<(String, Vec<String>)>)> {
    let own = cb.own_names(ns).await?;
    // A type is printed with its attributes.
    let attributes: HashMap<&String, String> = own.iter().filter_map(|n| Some((n, cb.attributes_of(ns, n)?))).collect();
    let beside: HashSet<&String> = attributes.values().collect();
    let naming = cb.naming(ns);
    let old = |n: &String| cb.uses_old(&naming, n).into_iter().chain(attributes.get(n).map(|a| cb.uses_old(&naming, a)).unwrap_or_default());
    let behind = own.iter().map(|n| (n.clone(), old(n).map(|(name, _)| name).collect::<Vec<_>>())).filter(|(_, old)| !old.is_empty());
    let behind: Vec<(String, Vec<String>)> = behind.collect();
    let left: HashSet<&String> = behind.iter().map(|(n, _)| n).collect();
    let own: Vec<&String> = own.iter().filter(|n| !beside.contains(n) && !left.contains(n)).collect();
    let known: HashSet<&str> = own.iter().map(|n| n.as_str()).collect();
    let mut pieces = vec![];
    for (name, hash) in &map.pages {
        let text = cb.page_source(ns, name, hash).await?;
        let text = shadow_docs::with_docs(&format!("doc {name}"), &text, &IndexMap::new());
        pieces.push(Piece { name: name.clone(), kind: Kind::Page, text, uses: vec![], public: false, routes: false });
    }
    for name in own {
        let hash = &ns[name];
        let lost = || Box::new(ShadowError::simple("missing", format!("{name} is not in the store")));
        let code = cb.written(&naming, name, hash, &[]).ok_or_else(lost)?;
        let of = |name: &str, hash: &str| cb.refers(&naming, name, hash).into_iter().flat_map(|(_, names)| names).flatten().collect::<Vec<_>>();
        let mut used = of(name, hash);
        used.extend(attributes.get(name).map(|beside| of(beside, &ns[beside])).unwrap_or_default());
        used.retain(|n| *n != name && known.contains(n));
        let mut uses = in_order(&code, &used);
        // An impl isn't named where it is used.
        let unnamed: Vec<String> = used.into_iter().filter(|n| !uses.iter().any(|u| u == n)).map(str::to_string).collect();
        uses.extend(unnamed);
        let (kind, routes) = match &*cb.def(hash) {
            Def::Type(t) if t.asset.is_some() || t.origin.is_some() => (Kind::Outside, false),
            Def::Type(_) | Def::Lib(_) => (Kind::Type, false),
            Def::Table(_) => (Kind::Table, false),
            Def::Test(_) => (Kind::Test, false),
            Def::Fn(f) if f.impl_.is_some() => (Kind::Impl, false),
            Def::Fn(f) => (Kind::Fn, matches!(&f.sig, Type::Fn { ret, .. } if matches!(&**ret, Type::Named { h, .. } if h == "Router"))),
        };
        let public = map.public.contains(name);
        let (docs, members) = cb.doc_source(ns, map, name).await?.unwrap_or_default();
        let text = shadow_docs::with_docs(&with_visibility(code, public), &docs, &members);
        pieces.push(Piece { name: name.clone(), kind, text, uses, public, routes });
    }
    Ok((pieces, behind))
}

/// Where the assets of a project are kept, so that no two take one place.
#[derive(Default)]
struct Places(HashMap<String, String>);

impl Places {
    /// The path of an asset that `file` declares as `name`: beside the file, `ui.logo` as
    /// `logo.svg`.
    fn of(&mut self, file: &str, name: &str, ext: &str, sha256: &str) -> String {
        let folder = file.rsplit_once('/').map_or("", |(folder, _)| folder);
        let last = file_name(name.rsplit('.').next().unwrap_or(name));
        let tries = [last.clone(), file_name(name), format!("{last}-{}", &sha256[..8])];
        let free = |path: &String| self.0.get(&format!("{folder}/{path}").to_lowercase()).is_none_or(|there| there == sha256);
        let mut paths = tries.into_iter().map(|stem| format!("{stem}.{ext}"));
        let path = paths.find(free).unwrap_or_else(|| format!("{sha256}.{ext}"));
        self.0.insert(format!("{folder}/{path}").to_lowercase(), sha256.into());
        path
    }
}
