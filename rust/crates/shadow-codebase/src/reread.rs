//! Is stored code what its own text gives?
//!
//! The checker takes what the resolver made of a text. It does not ask whether any text could
//! give that: whether the body of a function takes what its signature says, or a value has a
//! type that code can write. Code that an edit saved here came that way. A library's release
//! was put together somewhere else, so all of its code is saved again from the text it is shown
//! as. When that gives the same hashes, it is code that Shadowlang could have saved, and it does
//! what it says.

use crate::names::{Called, Naming, Written};
use crate::{CbResult, Codebase, EditRequest, NsMap, err, libs_of};
use serde_json::Value;
use shadow_core::error::ShadowError;
use shadow_core::hash::utf16_cmp;
use shadow_core::short_hash;
use shadow_lang::lint::{GROUPS, Level, LintConfig};
use shadow_lang::parse_program_imports;
use std::collections::{HashMap, HashSet};

/// A name that holds something else than its text gives.
#[derive(Debug, Clone, PartialEq)]
pub struct Misread {
    pub name: String,
    pub how: Mismatch,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Mismatch {
    /// It is under the name of a library, which exports something else or nothing by that name.
    NotExported { library: String },
    /// It was left on an older version of something, which has no name any more.
    Left { on: String },
    /// Its text can't be saved, and why.
    Refused(String),
    /// Its text gives another definition.
    Moved,
}

impl std::fmt::Display for Misread {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let how = match &self.how {
            Mismatch::NotExported { library } => format!("is not what {library} exports"),
            Mismatch::Left { on } => format!("still uses {}, an older version that has no name any more", short_hash(on)),
            Mismatch::Refused(why) => format!("does not check: {why}"),
            Mismatch::Moved => "is not what its own text gives: saved again, it is another definition".into(),
        };
        // A name that was not read from code can hold what a terminal acts on.
        for c in format!("`{}` {how}", self.name).chars() {
            match c {
                '\n' => f.write_str("\n"),
                c if c.is_control() => write!(f, "{}", c.escape_default()),
                c => write!(f, "{c}"),
            }?;
        }
        Ok(())
    }
}

impl Codebase {
    /// Save all code that is `ns`'s own again from its text, at once and without keeping any of
    /// it, and find a definition that comes out as another one or not at all.
    pub async fn misread(&mut self, ns: &NsMap) -> CbResult<Option<Misread>> {
        let found = |name: &str, how: Mismatch| Ok(Some(Misread { name: name.to_string(), how }));
        self.load_ns(ns).await?;
        let libs = libs_of(ns, self);
        let mut own: Vec<(&str, &str)> = vec![];
        for (n, h) in ns {
            let (alias, name) = n.split_once('.').unwrap_or((n, ""));
            match libs.get(alias) {
                None => own.push((n, h)),
                Some(l) if name.is_empty() || l.exports.get(name) == Some(h) => {}
                Some(l) => return found(n, Mismatch::NotExported { library: l.name.clone() }),
            }
        }
        let ns = &self.paired(ns, &own);
        let naming = self.naming(ns);
        // The text of each, and the line it begins at.
        let (mut text, mut lines, mut line) = (String::new(), vec![], 1);
        for (name, h) in &own {
            let code = self.print(&naming, name, h, &[]).ok_or_else(|| err("missing", format!("definition {} is not in the store", short_hash(h))))?;
            lines.push(line);
            line += code.matches('\n').count() as u32 + 2;
            text += &code;
            text += "\n\n";
        }
        // The definition that an error is about: the one it names, or the one it points into.
        let refused = |cb: &Codebase, e: Box<ShadowError>| {
            let first = e.detail.get("errors").and_then(|es| es.get(0)).cloned().unwrap_or_else(|| e.to_json());
            let at = e.pos.and_then(|p| own.get(lines.partition_point(|l| *l <= p.line).checked_sub(1)?));
            match first.get("def").and_then(Value::as_str).or(at.map(|(n, _)| *n)) {
                Some(name) => found(name, cb.refused(&naming, name, &first)),
                None => Err(e),
            }
        };

        // Each text has to be read as the definition it is for, and none as a part of another's.
        let mut read = match parse_program_imports(&text) {
            Ok((decls, _)) => decls,
            Err(e) => return refused(self, e),
        };
        self.name_impls(ns, &mut read, &[]);
        if let Some(i) = (0..own.len().max(read.len())).find(|i| own.get(*i).map(|(n, _)| *n) != read.get(*i).map(|d| d.name())) {
            return found(own.get(i).or(own.last()).map_or("", |(n, _)| n), Mismatch::Moved);
        }
        let allowed = GROUPS.iter().map(|(g, ..)| (g.to_string(), Level::Allow)).collect();
        let lints = Some(LintConfig { levels: Some(allowed), allow: None });
        let edit = EditRequest { source: Some(text), lints, skip_docs: true, ..Default::default() };
        // Its tables keep the names they were made with, whichever library this branch is.
        let (library, unsent) = (self.library.take(), std::mem::take(&mut self.unsent));
        let saved = self.compute_edit_held(ns, &edit).await;
        (self.library, self.unsent) = (library, unsent);
        let again = match saved {
            Ok(r) => r.ns,
            Err(e) => return refused(self, e),
        };

        // What uses a definition that moves moves with it, so name one that uses none.
        let moved: Vec<(&str, &str)> = own.iter().filter(|(n, h)| again.get(*n).is_none_or(|now| now != h)).copied().collect();
        let hashes: HashSet<&str> = moved.iter().map(|(_, h)| *h).collect();
        let first = moved.iter().find(|(_, h)| !self.refers_to(h).iter().any(|x| hashes.contains(x.as_str())));
        if let Some((name, _)) = first.or(moved.first()) {
            return found(name, Mismatch::Moved);
        }
        // Who may look inside an opaque type is not in its hash.
        let (was, is) = (self.opaque_types(ns), self.opaque_types(&again));
        match was.iter().find(|(made, t)| is.get(*made).is_none_or(|x| x.friends != t.friends)) {
            Some((_, t)) => found(&t.name, Mismatch::Moved),
            None => Ok(None),
        }
    }

    /// Why the text of `name` can't be saved, from the error `e`.
    fn refused(&self, naming: &Naming, name: &str, e: &Value) -> Mismatch {
        // What has no name is shown as a hash, which no code can write.
        if let Some(h) = naming.ns.get(name)
            && let Some(text) = self.print(naming, name, h, &[])
            && let Some((on, _)) = self.refers(naming, name, h).into_iter().find(|(x, names)| names.contains(&None) && text.contains(&short_hash(x)))
        {
            return Mismatch::Left { on };
        }
        let says = |k: &str| e.get(k).and_then(Value::as_str);
        let label = says("label").map(|l| format!(": {l}")).unwrap_or_default();
        Mismatch::Refused(format!("{}{label}", says("message").unwrap_or_default()))
    }

    /// `ns`, saying what the members of a cycle call each other. Two pairs of functions with the
    /// same code hold the same hashes, and a release does not say which of them belong
    /// together. Any way to pair them up gives the same code.
    fn paired(&self, ns: &NsMap, own: &[(&str, &str)]) -> NsMap {
        let mut names: HashMap<&str, Vec<&str>> = HashMap::new();
        for (n, h) in own.iter().filter(|(_, h)| h.contains('.')) {
            names.entry(h).or_default().push(n);
        }
        names.values_mut().for_each(|ns| ns.sort_by(|a, b| utf16_cmp(a, b)));
        let mut written = Written::new();
        for (h, members) in &names {
            for other in self.members_used(h) {
                for (n, called) in members.iter().zip(names.get(other.as_str()).into_iter().flatten()) {
                    written.entry(n.to_string()).or_default().insert(other.clone(), Called::By(called.to_string()));
                }
            }
        }
        let mut out = ns.for_release();
        out.set_written(written);
        out
    }
}
