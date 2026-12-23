//! What the other side of a merge did to the names that both sides changed.

use super::R;
use super::diff::code;
use shadow_codebase::{Change, Codebase, Move, NsMap};
use shadow_core::text::{counted, line};
use shadow_deploy::compare::Comparison;
use shadow_deploy::look::{Look, Paint};
use shadow_deploy::requests::title_of;

/// What those `changes` (oldest first) did to each of these names, a paragraph each: which change
/// it was, and its lines. `ns`: the version that they come from, `branch`: the branch that has it.
pub async fn theirs(cb: &mut Codebase, look: &Look, ns: &NsMap, branch: &str, changes: &[Change], names: &[String]) -> R<Vec<Vec<String>>> {
    let (mut before, mut after) = (ns.clone(), ns.clone());
    let mut told: Vec<(&String, Vec<&Change>)> = vec![];
    for name in names {
        let did: Vec<_> = changes.iter().filter_map(|c| Some((c, c.touches().shift_remove(name)?))).collect();
        let [first, ..] = &did[..] else { continue };
        for (ns, hash) in [(&mut before, &first.1.0), (&mut after, &did[did.len() - 1].1.1)] {
            match hash {
                Some(hash) => drop(ns.insert(name.clone(), hash.clone())),
                None => drop(ns.shift_remove(name)),
            }
        }
        told.push((name, did.iter().map(|(c, _)| *c).collect()));
    }
    let shown: Vec<&str> = told.iter().map(|(name, _)| name.as_str()).filter(|n| after.contains_key(*n)).collect();
    let entries = Comparison::new(cb, before.clone(), after.clone(), &[]).await?.entries(cb, &shown).await?;
    let paragraph = |(name, did): &(&String, Vec<&Change>)| {
        let (paint, sign): (Paint, &str) = match (before.get(*name), after.get(*name)) {
            (None, _) => (Look::green, "+"),
            (_, None) => (Look::red, "-"),
            _ => (Look::yellow, "~"),
        };
        let newest = did[did.len() - 1];
        let renamed = newest.moves.iter().find_map(|m| match m {
            Move::Rename { from, to, .. } if from == *name => Some(format!("renamed to {to}: ")),
            _ => None,
        });
        let title = line(&format!("  {}{}", renamed.unwrap_or_default(), title_of(&newest.intent)));
        let more = if did.len() > 1 { format!(", and {} before it", counted(did.len() - 1, "change")) } else { String::new() };
        let whose = format!(", {} {}{more}", look.who(&newest.author), look.ago(&newest.time));
        let shown = line(name);
        let head: [(Paint, &str); 5] = [(paint, sign), (Look::usual, " "), (Look::bold, &shown), (Look::usual, &title), (Look::dim, &whose)];
        let view = format!("shadow view {shown} --on {branch}");
        let lines = entries.iter().filter(|e| e.name == **name).flat_map(|e| code(look, e, &[], &view));
        look.flow(0, &head).into_iter().chain(lines).collect()
    };
    Ok(told.iter().map(paragraph).collect())
}
