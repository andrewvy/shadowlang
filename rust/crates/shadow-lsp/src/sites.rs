//! Reference sites: where, in a piece of
//! Shadowlang text, each name points.
//!
//! Editors need "what is under the cursor" and "where is this used". Both come
//! from walking the surface AST with the same scoping rules the resolver uses
//! (locals shadow top-level names, the longest known dotted prefix wins), so a
//! site resolves to exactly the definition the compiler would pick.

use crate::util::{len16, slice_from};
use regex::Regex;
use shadow_lang::core::{builtin, is_builtin_type};
use shadow_lang::surface::{Decl, SExpr, SExprKind, SPat, SStmt, SType};
use std::sync::LazyLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteKind {
    Term,
    Type,
    Ctor,
    Builtin,
    Decl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Site {
    /// 1-based line and column (UTF-16 units), like parser positions.
    pub line: usize,
    pub col: usize,
    pub len: usize,
    /// The name as written (for ctor sites, the constructor).
    pub name: String,
    pub kind: SiteKind,
    /// What the name resolves to (None: builtins, unknown names).
    pub target: Option<Target>,
}

/// A definition a name resolves to, by its full name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// One in the same document.
    Doc(String),
    /// One of the namespace, with its hash there.
    Stored(String, String),
}

impl Target {
    pub fn name(&self) -> &str {
        match self {
            Target::Doc(name) | Target::Stored(name, _) => name,
        }
    }
}

pub trait SiteLookup {
    /// The function, test, table or trait a term name means.
    fn term(&self, name: &str) -> Option<Target>;
    fn type_(&self, name: &str) -> Option<Target>;
    /// The type a constructor name (bare or Type.Ctor) belongs to.
    fn ctor(&self, name: &str) -> Option<Target>;
}

/// Every reference site in a declaration, including the declared name itself.
pub fn decl_sites(d: &Decl, lookup: &dyn SiteLookup, first_line: Option<&str>) -> Vec<Site> {
    static HEAD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(\s*)(fn|type|test|trait|tables)(\s+)([A-Za-z][A-Za-z0-9_'.]*)").unwrap());
    let mut w = Walker { lookup, out: vec![] };
    let pos = d.pos();
    if let Some(first) = first_line
        && let Some(m) = HEAD.captures(slice_from(first, (pos.col as usize).saturating_sub(1)))
    {
        let target = match d {
            Decl::Type { .. } | Decl::Trait { .. } | Decl::Tables { .. } => lookup.type_(d.name()),
            _ => lookup.term(d.name()),
        };
        w.out.push(Site {
            line: pos.line as usize,
            col: pos.col as usize + len16(&m[1]) + len16(&m[2]) + len16(&m[3]),
            len: len16(&m[4]),
            name: d.name().to_string(),
            kind: SiteKind::Decl,
            target,
        });
    }
    match d {
        Decl::Fn { params, ret, body, .. } => {
            for p in params {
                w.ty(&p.ty, None);
            }
            w.ty(ret, None);
            w.expr(body, &params.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
        }
        Decl::Test { body, .. } => w.expr(body, &[]),
        Decl::Trait { methods, .. } => {
            for m in methods {
                for p in &m.params {
                    w.ty(&p.ty, None);
                }
                w.ty(&m.ret, None);
            }
        }
        Decl::Impl { head, methods, .. } => {
            w.ty(head, None);
            for m in methods {
                for p in &m.params {
                    w.ty(&p.ty, None);
                }
                w.ty(&m.ret, None);
                // A method in an impl always has a body, so it is read unconditionally.
                if let Some(b) = &m.body {
                    w.expr(b, &m.params.iter().map(|p| p.name.clone()).collect::<Vec<_>>());
                }
            }
        }
        Decl::Table { ty, from, .. } => {
            w.ty(ty, None);
            for m in from {
                w.ty(&m.ty, None);
            }
        }
        Decl::Tables { members, .. } => {
            for m in members {
                w.ty(&m.ty, None);
                m.from.iter().for_each(|f| w.ty(&f.ty, None));
            }
        }
        // Its type is a name in the line that declares it, with no place of its own.
        Decl::Set { .. } => {}
        Decl::Type { name, record, variants, .. } => {
            for (_, t) in record.iter().flatten() {
                w.ty(t, Some(name));
            }
            for (_, ts) in variants.iter().flatten() {
                for t in ts {
                    w.ty(t, Some(name));
                }
            }
        }
    }
    w.out
}

/// The site covering a 1-based position, if any.
pub fn site_at(sites: &[Site], line: usize, col: usize) -> Option<&Site> {
    sites.iter().find(|s| s.line == line && col >= s.col && col <= s.col + s.len)
}

struct Walker<'a> {
    lookup: &'a dyn SiteLookup,
    out: Vec<Site>,
}

impl Walker<'_> {
    fn ty(&mut self, t: &SType, self_name: Option<&str>) {
        match t {
            SType::Fn { params, ret, .. } => {
                for p in params {
                    self.ty(p, self_name);
                }
                self.ty(ret, self_name);
            }
            SType::Name { name, args, pos, .. } => {
                if !is_builtin_type(name) {
                    let target = if Some(name.as_str()) == self_name {
                        Some(self.lookup.type_(name).unwrap_or_else(|| Target::Doc(name.clone())))
                    } else {
                        self.lookup.type_(name)
                    };
                    self.out.push(Site { line: pos.line as usize, col: pos.col as usize, len: len16(name), name: name.clone(), kind: SiteKind::Type, target });
                }
                for a in args {
                    self.ty(a, self_name);
                }
            }
            SType::Effects { .. } => {}
        }
    }

    fn pat(&mut self, p: &SPat) {
        let SPat::Ctor { name, args, pos } = p else { return };
        if name != "Some" && name != "None" {
            self.out.push(Site {
                line: pos.line as usize,
                col: pos.col as usize,
                len: len16(name),
                name: name.clone(),
                kind: SiteKind::Ctor,
                target: self.lookup.ctor(name),
            });
        }
        for a in args {
            self.pat(a);
        }
    }

    fn expr(&mut self, e: &SExpr, scope: &[String]) {
        let (line, col) = (e.pos.line as usize, e.pos.col as usize);
        match &e.kind {
            SExprKind::Path { parts } => {
                if parts.first().is_some_and(|p| scope.contains(p)) {
                    return;
                }
                for n in (1..=parts.len()).rev() {
                    let name = parts[..n].join(".");
                    let site = |kind, target| Site { line, col, len: len16(&name), name: name.clone(), kind, target };
                    if let Some(t) = self.lookup.term(&name) {
                        self.out.push(site(SiteKind::Term, Some(t)));
                        return;
                    }
                    if builtin(&name).is_some() {
                        self.out.push(site(SiteKind::Builtin, None));
                        return;
                    }
                    if name == "Some" || name == "None" {
                        return;
                    }
                    if let Some(c) = self.lookup.ctor(&name) {
                        self.out.push(site(SiteKind::Ctor, Some(c)));
                        return;
                    }
                }
                // Unknown: still a site, so hover can say so.
                let name = parts.join(".");
                self.out.push(Site { line, col, len: len16(&name), name, kind: SiteKind::Term, target: None });
            }
            SExprKind::Call { f, args, .. } => {
                self.expr(f, scope);
                for a in args {
                    self.expr(a, scope);
                }
            }
            SExprKind::Field { e, .. } | SExprKind::Unop { e, .. } => self.expr(e, scope),
            SExprKind::Binop { l, r, .. } => {
                self.expr(l, scope);
                self.expr(r, scope);
            }
            SExprKind::If { c, t, e } => {
                self.expr(c, scope);
                self.expr(t, scope);
                self.expr(e, scope);
            }
            SExprKind::Block { stmts, result } => {
                let mut sc = scope.to_vec();
                for s in stmts {
                    match s {
                        SStmt::Let { name, ty, value, .. } => {
                            if let Some(t) = ty {
                                self.ty(t, None);
                            }
                            self.expr(value, &sc);
                            sc.push(name.clone());
                        }
                        SStmt::LetElse { pat, value, els, .. } => {
                            self.expr(value, &sc);
                            self.expr(els, &sc);
                            let mut binds = vec![];
                            shadow_lang::resolve::collect_binds(pat, &mut binds);
                            sc.extend(binds);
                        }
                        SStmt::LetFields { fields, value, .. } => {
                            self.expr(value, &sc);
                            sc.push("_".into());
                            sc.extend(fields.iter().map(|f| f.1.clone()));
                        }
                        SStmt::Expr { e, .. } => self.expr(e, &sc),
                    }
                }
                if let Some(r) = result {
                    self.expr(r, &sc);
                }
            }
            SExprKind::Match { scrut, cases, .. } => {
                self.expr(scrut, scope);
                for c in cases {
                    self.pat(&c.pat);
                    let mut binds = scope.to_vec();
                    collect(&c.pat, &mut binds);
                    self.expr(&c.body, &binds);
                }
            }
            SExprKind::Lam { params, body } => {
                for p in params {
                    self.ty(&p.ty, None);
                }
                let mut sc = scope.to_vec();
                sc.extend(params.iter().map(|p| p.name.clone()));
                self.expr(body, &sc);
            }
            SExprKind::List { items } => {
                for x in items {
                    self.expr(x, scope);
                }
            }
            SExprKind::Record { type_name, fields, base, .. } => {
                self.out.push(Site { line, col, len: len16(type_name), name: type_name.clone(), kind: SiteKind::Type, target: self.lookup.type_(type_name) });
                for (_, x) in fields {
                    self.expr(x, scope);
                }
                if let Some(b) = base {
                    self.expr(b, scope);
                }
            }
            // Holes, try and handle are not walked.
            _ => {}
        }
    }
}

fn collect(p: &SPat, out: &mut Vec<String>) {
    match p {
        SPat::Bind { name } => out.push(name.clone()),
        SPat::Ctor { args, .. } => {
            for a in args {
                collect(a, out);
            }
        }
        _ => {}
    }
}
