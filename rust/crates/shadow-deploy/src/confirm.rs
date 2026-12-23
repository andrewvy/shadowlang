//! Is the code that a change would bring what it says it is?
//!
//! What people are shown of a change is read from what is stored: signatures, labels, who signed a
//! library. What makes all that true was checked where the code was saved, on the computer of
//! whoever saved it, and whoever may write to the store can put something else there. So before
//! people approve a change, the code it brings is held against its own text, and the libraries it
//! brings against their signed releases.

use crate::Result;
use crate::env::behind;
use crate::records::{Entries, Unconfirmed};
use indexmap::IndexSet;
use shadow_codebase::{Codebase, NsMap, libs_of, printable};
use shadow_core::ast::Def;
use std::collections::HashSet;

/// What `does` reaches in the version `ns`, that `did` does not reach in the version before it
/// (`was`), and that can't be confirmed.
pub(crate) async fn unconfirmed(cb: &mut Codebase, (was, did): (&NsMap, &Entries), (ns, does): (&NsMap, &Entries)) -> Result<Vec<Unconfirmed>> {
    let (mut known, now) = (cb.reached(did.values()).await?, cb.reached(does.values()).await?);
    // A library is there for what the code uses of it.
    let pins = |ns: &NsMap, reached: &IndexSet<String>| -> IndexSet<String> {
        let used = libs_of(ns, cb).into_iter().filter(|(_, l)| l.exports.values().any(|h| reached.contains(h)));
        used.filter_map(|(alias, _)| ns.get(&alias).cloned()).collect()
    };
    let pins: IndexSet<String> = pins(ns, &now).difference(&pins(was, &known)).cloned().collect();
    // What a promote makes itself has no name.
    let named: HashSet<&String> = ns.values().collect();
    known.extend(does.values().filter(|h| !named.contains(h) && cb.try_def(h).is_some_and(|d| behind(cb, &d).is_some())).cloned());
    doubtful(cb, ns, &pins, now, &known).await
}

/// What `ns` has that a branch with the names `was` does not have, and that can't be confirmed.
pub(crate) async fn unconfirmed_names(cb: &mut Codebase, was: &NsMap, ns: &NsMap) -> Result<Vec<Unconfirmed>> {
    cb.load_ns(ns).await?;
    let known: IndexSet<String> = was.values().cloned().collect();
    let new = ns.values().filter(|h| !known.contains(*h)).cloned();
    let (pins, code): (IndexSet<String>, IndexSet<String>) = new.partition(|h| cb.try_def(h).is_some_and(|d| matches!(*d, Def::Lib(_))));
    let reached = cb.reached(code).await?;
    doubtful(cb, ns, &pins, reached, &known).await
}

/// Those of these libraries of `ns`, and of the definitions reached there that are not `known`,
/// that can't be confirmed. All that a library's code reaches is the library's.
async fn doubtful(cb: &mut Codebase, ns: &NsMap, pins: &IndexSet<String>, reached: IndexSet<String>, known: &IndexSet<String>) -> Result<Vec<Unconfirmed>> {
    let pins: Vec<(&String, &String)> = ns.iter().filter(|(_, h)| pins.contains(*h)).collect();
    let hashes: Vec<String> = pins.iter().map(|(_, h)| h.to_string()).collect();
    let mut out = vec![];
    for ((alias, h), wrong) in pins.iter().zip(cb.wrong_pins(&hashes).await?) {
        if let (Some(why), Def::Lib(l)) = (wrong, &*cb.get_def(h).await?) {
            let (name, says) = (printable(alias), printable(&format!("{} {}", l.name, l.version)));
            out.push(Unconfirmed { why: format!("the library `{name}` may not be {says}: {why}"), name });
        }
    }
    let used: Vec<String> = libs_of(ns, cb).values().flat_map(|l| l.exports.values()).filter(|h| reached.contains(*h)).cloned().collect();
    let theirs = cb.reached(used).await?;
    let own: IndexSet<String> = reached.into_iter().filter(|h| !known.contains(h) && !theirs.contains(h)).collect();
    out.extend(cb.unread(ns, &own).await?.into_iter().map(|m| Unconfirmed { name: printable(&m.name), why: m.to_string() }));
    Ok(out)
}
