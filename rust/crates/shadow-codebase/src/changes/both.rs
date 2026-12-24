//! Putting together what two changes did to one definition.
//!
//! When two changes that don't know of each other moved one name, somebody has to say what it is.
//! Often there is nothing to say: one added a route, the other an argument three lines below. So
//! whoever brings the two together writes the definition with what both did
//! ([`shadow_lang::both`]), if there is one and it checks with the code around it. That is one more
//! change, which depends on both and so settles the name, as if its author had written it by hand.
//! Nothing marks it, and builds that don't do this read it like any other. Two branches that merge
//! each other come to the same definition.
//!
//! The versions are compared as the code that their changes wrote, with what each calls things by
//! the names that those have now. So what became of the code that they use, or a new name for it,
//! is no difference between them.
//!
//! What both were made from is what the changes gave that both know of. Where branches were merged
//! both ways, those may have left two versions of it again; then it is what these are together.
//! More than two versions are put together one after the other, and that gives the same in any
//! order.

use super::undo::Standing;
use super::{BranchSet, Change, Graph, Held, Moved, Renames, Wrote};
use crate::edit::{Edited, PatchOp};
use crate::names::Naming;
use crate::reread::Sheet;
use crate::{CbResult, Codebase, NsMap, is_store_err, key_of};
use indexmap::{IndexMap, IndexSet};
use shadow_core::hash::utf16_cmp;
use shadow_lang::typecheck::list;
use std::collections::{HashMap, HashSet};

/// How often it leaves out what doesn't check, before it leaves all to people.
const TRIES: usize = 8;

/// How many versions it looks at for one definition: branches that were merged both ways, again and
/// again, lead far back.
const MAX_VERSIONS: usize = 64;

/// For how many conflicts between other changes there is a change of its own each.
const MAX_GROUPS: usize = 64;

/// A version of a definition.
enum Version<'a> {
    /// As a change left it, stored as this.
    Left(&'a Change, String),
    /// What two versions are together, and what both were made from, if there was anything.
    Both(Option<Box<Version<'a>>>, Box<[Version<'a>; 2]>),
}

impl<'a> Version<'a> {
    /// What the changes of a set give `name`, or of those that one change and any of some others
    /// know of. None if that is nothing, or there is more to look at than is `left`.
    fn of(s: &Standing<'a>, name: &str, shared: Option<(&[&Change], &Change)>, left: &mut usize) -> Option<Version<'a>> {
        *left = left.checked_sub(1)?;
        let last = s.last_to_move(name, shared);
        let versions: Vec<_> = last.iter().map(|c| c.touches().get(name)?.1.clone()).collect::<Option<_>>()?;
        let mut all = Version::Left(last.first()?, versions[0].clone());
        for (i, h) in versions.iter().enumerate().filter(|(i, h)| !versions[..*i].contains(h)).skip(1) {
            let from = Version::of(s, name, Some((&last[..i], last[i])), left);
            all = Version::Both(from.map(Box::new), Box::new([all, Version::Left(last[i], h.clone())]));
        }
        Some(all)
    }

    /// All that changes left which this is made of.
    fn left(&self) -> Vec<(&'a Change, &String)> {
        match self {
            Version::Left(c, h) => vec![(c, h)],
            Version::Both(from, two) => from.iter().map(|v| &**v).chain(two.iter()).flat_map(Version::left).collect(),
        }
    }

    /// Its source, where `text` gives that of what a change left. None if two versions don't go
    /// together.
    fn text(&self, text: &dyn Fn(&Change, &String) -> Option<String>) -> Option<String> {
        let (from, [one, other]) = match self {
            Version::Left(c, h) => return text(c, h),
            Version::Both(from, two) => (from, &**two),
        };
        let (one, other) = (one.text(text)?, other.text(text)?);
        if one == other { Some(one) } else { shadow_lang::both::both(&from.as_ref()?.text(text)?, &one, &other) }
    }

    /// Whether it is the same code in all versions that it is put together of.
    fn is_one(&self, text: &dyn Fn(&Change, &String) -> Option<String>) -> bool {
        match self {
            Version::Left(..) => true,
            Version::Both(_, two) => two.iter().all(|v| v.is_one(text)) && two[0].text(text) == two[1].text(text),
        }
    }
}

/// A conflict that can be settled.
struct Fits<'h> {
    held: &'h Held,
    /// The definition with what the changes did.
    code: String,
    /// They all wrote this very code, and only what it calls was not the same.
    alike: bool,
}

/// What a change is called that settles these.
fn title(of: &[&Fits]) -> String {
    let apart = of.iter().filter(|f| !f.alike).count();
    let mut names: Vec<String> = of.iter().filter(|f| apart == 0 || !f.alike).map(|f| f.held.name.clone()).collect();
    if names.len() > 3 {
        let more = names.split_off(2).len();
        names.push(format!("{more} more"));
    }
    let changes: HashSet<&str> = of.iter().flat_map(|f| &f.held.candidates).map(|c| c.change.as_str()).collect();
    let kept = match (apart, changes.len()) {
        (0, _) => "the same change".into(),
        (_, 2) => "both changes".into(),
        (_, n) => format!("all {n} changes"),
    };
    format!("Keep {kept} to {}", list(&names))
}

impl Codebase {
    /// The changes by `author` that settle what `moved` holds as conflicts between one of the
    /// changes `new` and others, where what they did goes together, each after those before it. And
    /// the conflicts over which they did different things. `ns` is what the changes `all` give.
    pub(super) async fn put_together(
        &mut self,
        (g, all, new): (&Graph, &HashSet<String>, &HashSet<String>),
        moved: &Moved,
        ns: &NsMap,
        author: &str,
    ) -> CbResult<(Vec<Change>, Vec<Held>)> {
        let met = |h: &&Held| h.candidates.iter().any(|c| new.contains(&c.change));
        let held: Vec<&Held> = moved.held.iter().filter(met).filter(|h| ns.contains_key(&h.name) && !self.is_pinned(ns, &h.name)).collect();
        if held.is_empty() {
            return Ok((vec![], vec![]));
        }
        let versions: Vec<(&Held, Version)> = {
            let s = Standing::new(g, all);
            held.into_iter().filter_map(|h| Some((h, Version::of(&s, &h.name, None, &mut { MAX_VERSIONS })?))).collect()
        };
        let left: Vec<(&Change, &String)> = versions.iter().flat_map(|(_, v)| v.left()).collect();
        self.load_for_checks(ns).await?;
        self.load_shallow(left.iter().map(|(_, h)| h)).await?;
        let mut says = HashMap::new();
        for (c, _) in &left {
            if !says.contains_key(&c.id) {
                says.insert(c.id.clone(), self.says(c).await?);
            }
        }
        let fits: Vec<Fits> = {
            let contested = g.contested(moved);
            let mut renames = Renames::default();
            g.order(all).iter().for_each(|id| renames.add(&g.nodes[id], &contested));
            let now = |c: &Change, n: &str| renames.now(n, &renames.known[c.id.as_str()], ns).to_string();
            let naming = self.naming(ns);
            let text = |name: &str, c: &Change, h: &String| {
                let calls = self.calls_of(&Wrote { by: c, name, since: (&c.id, name) }, (name, h), &says[&c.id], &now);
                self.print_called(&naming, name, h, &calls)
            };
            let together = |(held, v): &(&'_ Held, Version)| {
                let text = |c: &Change, h: &String| text(&held.name, c, h);
                let code = v.text(&text)?;
                self.defines(ns, &code, std::iter::once(held.name.as_str())).ok().filter(|as_named| *as_named)?;
                Some((code, v.is_one(&text)))
            };
            versions.iter().filter_map(|v| together(v).map(|(code, alike)| Fits { held: v.0, code, alike })).collect()
        };
        let Some((fits, saved)) = self.save_fitting(ns, fits).await? else { return Ok((vec![], vec![])) };

        let mut made = vec![];
        let mut set = BranchSet { heads: vec![], legacy: g.legacy_frontier(all), by: moved.by.clone(), also: moved.also.clone(), held: moved.held.clone() };
        let time = (self.clock)();
        for of in self.by_changes(&fits, &saved.ns) {
            // Code that only follows is not part of it, but for what is in one cycle with it.
            let followed = saved.ops.iter().filter(|o| matches!(o, PatchOp::Propagate { .. })).cloned();
            let names = of.iter().map(|f| &f.held.name);
            let ops = names.map(|n| PatchOp::Replace { name: n.clone(), from: ns[n].clone(), to: saved.ns[n].clone() });
            let r = Edited { ns: saved.ns.clone(), ops: ops.chain(followed).collect(), ..Edited::default() };
            let c = self.change_of(&set, ns, &r, author, &title(&of), &time).await?;
            set.add(&c);
            made.push(c);
        }
        Ok((made, fits.iter().filter(|f| !f.alike).map(|f| f.held.clone()).collect()))
    }

    /// Save these definitions in `ns` from their text, without those that don't check there. What
    /// is left of them, and what that did.
    async fn save_fitting<'h>(&mut self, ns: &NsMap, mut fits: Vec<Fits<'h>>) -> CbResult<Option<(Vec<Fits<'h>>, Edited)>> {
        let waiting = std::mem::take(&mut self.unsent);
        let mut saved = Ok(None);
        for _ in 0..TRIES {
            if fits.is_empty() {
                break;
            }
            let (sheet, of) = self.sheet(&self.naming(ns), &fits);
            let r = self.compute_edit_held(ns, &sheet.edit()).await;
            let wrong: HashSet<usize> = match r {
                Ok(r) => {
                    saved = Ok(Some((std::mem::take(&mut fits), r)));
                    break;
                }
                Err(e) if is_store_err(&e) => {
                    saved = Err(e);
                    break;
                }
                Err(e) => sheet.wrong(&e).into_iter().map(|(i, _)| of[i]).collect(),
            };
            self.unsent.clear();
            // An error that is about none of them says nothing of the others either.
            let mut i = 0..;
            fits.retain(|_| !wrong.is_empty() && !wrong.contains(&i.next().expect("a number")));
        }
        let own = std::mem::replace(&mut self.unsent, waiting);
        if matches!(saved, Ok(Some(_))) {
            self.unsent.extend(own);
        }
        saved
    }

    /// What to save for `fits`, and which of them each definition of it is for: a type that is
    /// written without its attributes would lose them, so they come along as they are.
    fn sheet(&self, naming: &Naming, fits: &[Fits]) -> (Sheet, Vec<usize>) {
        let (mut sheet, mut of) = (Sheet::default(), vec![]);
        for (i, f) in fits.iter().enumerate() {
            sheet.add(&f.held.name, f.code.clone());
            of.push(i);
            let attributes = self.attributes_of(naming.ns, &f.held.name).filter(|n| fits.iter().all(|f| f.held.name != *n));
            if let Some(text) = attributes.as_ref().and_then(|n| self.print(naming, n, &naming.ns[n], &[])) {
                sheet.add(attributes.as_ref().expect("they were there"), text);
                of.push(i);
            }
        }
        (sheet, of)
    }

    /// What one change settles each: the conflicts between the same changes, so that whoever takes
    /// one of these out takes nothing else with it. Code that calls each other comes in one, and
    /// any other after what it calls. `ns` has it all as it is then.
    fn by_changes<'f, 'h>(&self, fits: &'f [Fits<'h>], ns: &NsMap) -> Vec<Vec<&'f Fits<'h>>> {
        let mut groups: IndexMap<Vec<&str>, Vec<&Fits>> = IndexMap::new();
        for f in fits {
            groups.entry(f.held.candidates.iter().map(|c| c.change.as_str()).collect()).or_default().push(f);
        }
        let mut groups: Vec<Vec<&Fits>> = groups.into_values().collect();
        if groups.len() > MAX_GROUPS {
            groups = vec![groups.concat()];
        }
        let is = |f: &Fits| &ns[&f.held.name];
        let holder: HashMap<&String, usize> = groups.iter().enumerate().flat_map(|(i, of)| of.iter().map(move |f| (is(f), i))).collect();
        let uses = |of: &Vec<&Fits>| of.iter().flat_map(|f| self.refers_with_cycle(is(f))).filter_map(|h| holder.get(&h).copied()).collect();
        let uses: Vec<IndexSet<usize>> = groups.iter().map(uses).collect();
        // All that a group needs, itself among it.
        let needs = |i: usize| {
            let (mut out, mut todo) = (IndexSet::new(), vec![i]);
            while let Some(i) = todo.pop() {
                if out.insert(i) {
                    todo.extend(&uses[i]);
                }
            }
            out
        };
        let mut needs: Vec<IndexSet<usize>> = (0..groups.len()).map(needs).collect();
        let mut out = vec![];
        // The one that needs the fewest has only such that need each other.
        while let Some(next) = needs.iter().min_by_key(|n| n.len()).cloned() {
            let mut of: Vec<&Fits> = next.iter().flat_map(|i| groups[*i].iter().copied()).collect();
            of.sort_by(|a, b| utf16_cmp(&a.held.name, &b.held.name));
            out.push(of);
            needs.iter_mut().for_each(|n| n.retain(|i| !next.contains(i)));
            needs.retain(|n| !n.is_empty());
        }
        out
    }

    /// What a definition and those of its cycle refer to directly, themselves among it.
    fn refers_with_cycle(&self, hash: &str) -> IndexSet<String> {
        let mut out = IndexSet::from([hash.to_string()]);
        let mut next = 0;
        while let Some(h) = out.get_index(next).cloned() {
            if key_of(&h) == key_of(hash) {
                out.extend(self.refers_to(&h));
            }
            next += 1;
        }
        out
    }
}
