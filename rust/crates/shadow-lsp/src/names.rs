//! What a name that is being written can become, for editors and the prompt of `shadow repl`.

use shadow_codebase::{Codebase, NsMap};
use shadow_core::ast::Def;
use shadow_lang::core::{builtin_typedef, tables, written_builtin, written_builtins};
use shadow_lang::print::{print_type, shorten};
use shadow_lang::surface::Import;
use shadow_tools::nav::Navigator;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Is {
    Type,
    /// A function, a table, or a pinned library.
    Function,
    /// One of the language's own functions.
    Builtin,
}

/// A name, as code writes it.
#[derive(Clone, Debug)]
pub struct Name {
    pub label: String,
    pub is: Is,
    /// Its type, or what else there is to say of it on a line.
    pub detail: String,
    /// The whole name that it stands for, if the namespace has it.
    pub full: Option<String>,
}

/// What stands before the cursor of the name that it is in or after: `List.ma` of `x |> List.ma`.
pub fn begun(before: &str) -> &str {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '\'');
    &before[before.rfind(|c| !part(c)).map_or(0, |i| i + before[i..].chars().next().map_or(1, char::len_utf8))..]
}

/// The names that begin with `prefix`, or whose last part does: those of `ns`, those that the `use`
/// lines `imports` make short, and the language's own. Not tests.
pub fn beginning(cb: &Codebase, ns: &NsMap, imports: &[Import], prefix: &str) -> Vec<Name> {
    let ok = |name: &str| name.starts_with(prefix) || (!prefix.contains('.') && name.rsplit('.').next().unwrap_or("").starts_with(prefix));
    let naming = cb.naming(ns);
    let mut out = vec![];
    let mut add = |full: &str, hash: &str, short: Option<String>| {
        let Some(d) = cb.try_def(hash) else { return };
        if matches!(*d, Def::Test(_)) || short.is_some() && matches!(*d, Def::Lib(_)) {
            return;
        }
        let sig = Navigator::sig_of(cb, &naming, &d, full);
        let through_use = short.as_ref().is_some_and(|short| full.strip_prefix("std.") != Some(short));
        let detail = if through_use { format!("{sig} ({full})") } else { sig };
        let is = if matches!(*d, Def::Type(_)) { Is::Type } else { Is::Function };
        out.push(Name { label: short.unwrap_or_else(|| full.into()), is, detail, full: Some(full.into()) });
    };
    let in_std = ns.get("std").is_some_and(|h| cb.is_lib_hash(h));
    for (name, hash) in ns.iter().filter(|(name, _)| ok(name)) {
        // Code writes `std.List.take` as `List.take`, where nothing else has that name.
        let bare = name.strip_prefix("std.").filter(|bare| in_std && !prefix.starts_with("std") && is_free(ns, bare));
        match bare {
            Some(bare) if ok(bare) => add(name, hash, Some(bare.into())),
            _ => add(name, hash, None),
        }
    }
    if in_std && prefix.contains('.') && !prefix.starts_with("std.") {
        let of_std = ns.iter().filter_map(|(name, hash)| Some((name, hash, name.strip_prefix("std.")?)));
        for (name, hash, bare) in of_std.filter(|(name, _, bare)| !ok(name) && ok(bare) && is_free(ns, bare)) {
            add(name, hash, Some(bare.into()));
        }
    }
    for (full, hash) in ns {
        let short = shorten(full, imports);
        if short != *full && ok(&short) && !(in_std && full.strip_prefix("std.") == Some(&short)) {
            add(full, hash, Some(short));
        }
    }
    let names = cb.names(ns);
    let written = written_builtins().filter(|(name, _)| name.contains(|c: char| c.is_ascii_alphabetic()) && *name != "neg" && ok(name));
    out.extend(written.map(|(name, b)| Name {
        label: name.to_string(),
        is: Is::Builtin,
        detail: format!("builtin {}", print_type(&b.sig, &names, None, &[])),
        full: None,
    }));
    let types = tables().builtin_types.iter().chain(tables().typedefs.iter().map(|(n, _)| n)).filter(|n| ok(n));
    out.extend(types.map(|name| Name { label: name.clone(), is: Is::Type, detail: "builtin type".into(), full: None }));
    out
}

/// Whether a name of std can be written without `std.`: nothing here or in the language has it, and
/// no type of this namespace is called like its first part.
fn is_free(ns: &NsMap, bare: &str) -> bool {
    let head = bare.split('.').next().unwrap_or(bare);
    !ns.contains_key(bare) && !ns.contains_key(head) && written_builtin(bare).is_none() && builtin_typedef(bare).is_none()
}
