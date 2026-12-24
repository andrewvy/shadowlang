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
//!
//! A new name is one more thing that a change did to a definition. Where one renamed it and the
//! other changed it, both moved the old name. So there the versions of the definition are looked
//! up whatever it was called ([`Standing::last_of`]): it gets the new name, with what everybody
//! did to it. Somebody may even have given the old name to something else, which then keeps it
//! ([`Knot`]).

use super::undo::{Left, Standing, Thing};
use super::{BranchPtr, BranchSet, Candidate, Change, Graph, Held, Move, Moved, Placed, Renames, Wrote};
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

/// What versions are looked up of.
enum Of<'b, 'a> {
    /// What a name held.
    Name(&'b str),
    /// A definition, which had some of these names.
    Thing(Thing<'a>, &'b IndexSet<String>),
}

impl<'a> Of<'_, 'a> {
    /// What the changes left that moved it last, of all or of those that one change and any of some
    /// others know of. None if one of them took it away.
    fn last(&self, s: &Standing<'a>, shared: Option<(&[&Change], &Change)>) -> Option<Vec<Left<'a>>> {
        match self {
            Of::Thing(thing, names) => s.last_of(*thing, names, shared),
            Of::Name(name) => {
                let last = s.last_to_move(name, shared).into_iter();
                last.map(|by| Some(Left { by, name: name.to_string(), hash: by.touches().get(*name)?.1.clone()? })).collect()
            }
        }
    }
}

/// A version of a definition.
enum Version<'a> {
    /// As a change left it.
    Left(Left<'a>),
    /// What two versions are together, and what both were made from, if there was anything.
    Both(Option<Box<Version<'a>>>, Box<[Version<'a>; 2]>),
}

impl<'a> Version<'a> {
    /// What the changes of a set give, or those that one change and any of some others know of.
    /// None if that is nothing, or there is more to look at than is `left`.
    fn of(s: &Standing<'a>, of: &Of<'_, 'a>, shared: Option<(&[&Change], &Change)>, left: &mut usize) -> Option<Version<'a>> {
        *left = left.checked_sub(1)?;
        let last = of.last(s, shared)?;
        let by: Vec<&Change> = last.iter().map(|l| l.by).collect();
        let mut all = Version::Left(last.first()?.clone());
        for (i, l) in last.iter().enumerate().filter(|(i, l)| !last[..*i].iter().any(|o| (&o.name, &o.hash) == (&l.name, &l.hash))).skip(1) {
            let from = Version::of(s, of, Some((&by[..i], by[i])), left);
            all = Version::Both(from.map(Box::new), Box::new([all, Version::Left(l.clone())]));
        }
        Some(all)
    }

    /// All that changes left which this is made of.
    fn left(&self) -> Vec<&Left<'a>> {
        match self {
            Version::Left(l) => vec![l],
            Version::Both(from, two) => from.iter().map(|v| &**v).chain(two.iter()).flat_map(Version::left).collect(),
        }
    }

    /// What it is called. None if two versions got a new name each.
    fn name(&self) -> Option<&str> {
        let (from, [one, other]) = match self {
            Version::Left(l) => return Some(&l.name),
            Version::Both(from, two) => (from, &**two),
        };
        let (one, other) = (one.name()?, other.name()?);
        if one == other {
            return Some(one);
        }
        match from.as_ref()?.name()? {
            from if from == one => Some(other),
            from if from == other => Some(one),
            _ => None,
        }
    }

    /// Its source, where `text` gives that of what a change left. None if two versions don't go
    /// together.
    fn text(&self, text: &dyn Fn(&Left) -> Option<String>) -> Option<String> {
        let (from, [one, other]) = match self {
            Version::Left(l) => return text(l),
            Version::Both(from, two) => (from, &**two),
        };
        let (one, other) = (one.text(text)?, other.text(text)?);
        if one == other { Some(one) } else { shadow_lang::both::both(&from.as_ref()?.text(text)?, &one, &other) }
    }

    /// Whether it is the same code in all versions that it is put together of.
    fn is_one(&self, text: &dyn Fn(&Left) -> Option<String>) -> bool {
        match self {
            Version::Left(..) => true,
            Version::Both(_, two) => two.iter().all(|v| v.is_one(text)) && two[0].text(text) == two[1].text(text),
        }
    }
}

/// Definitions, each with the names that it may have had.
type Things<'a> = IndexMap<Thing<'a>, IndexSet<String>>;

/// A name, and the definition that is to have it.
struct Spot<'a> {
    name: String,
    version: Version<'a>,
    /// The changes that moved it last, with what they left.
    last: Vec<Candidate>,
}

impl<'a> Spot<'a> {
    /// The one for a definition with some of these names, if it is still there and has one name.
    fn of(s: &Standing<'a>, thing: Thing<'a>, names: &IndexSet<String>) -> Option<Spot<'a>> {
        let of = Of::Thing(thing, names);
        let version = Version::of(s, &of, None, &mut { MAX_VERSIONS })?;
        let last = of.last(s, None)?.into_iter().map(|l| Candidate { change: l.by.id.clone(), hash: Some(l.hash) }).collect();
        Some(Spot { name: version.name()?.to_string(), version, last })
    }
}

/// Conflicts that are settled at once: one name, or all that the definitions had which they are
/// about.
struct Knot<'a> {
    held: Vec<&'a Held>,
    /// What the names are to hold. A held one that isn't here has nothing any more.
    spots: Vec<Spot<'a>>,
    /// Is a definition to have another name than some change left it?
    renamed: bool,
}

impl<'a> Knot<'a> {
    /// The ones of these conflicts that people may not have to look at. `moved` is what all changes
    /// of the set say.
    fn all(s: &Standing<'a>, g: &Graph, moved: &'a Moved, met: impl Fn(&Held) -> bool) -> Vec<Knot<'a>> {
        // Those about one definition belong together.
        let mut tied: Vec<(Vec<&Held>, Things)> = vec![];
        for h in &moved.held {
            let left = h.candidates.iter().filter(|c| c.hash.is_some());
            let things: IndexSet<Thing> = left.filter_map(|c| s.thing(&g.nodes[&c.change], &h.name)).collect();
            let names = if things.is_empty() { IndexSet::new() } else { s.names_with(&h.name) };
            let mut one = (vec![h], things.into_iter().map(|t| (t, names.clone())).collect::<Things>());
            let (same, rest) = tied.into_iter().partition(|(_, of): &(_, Things)| of.keys().any(|t| one.1.contains_key(t)));
            tied = rest;
            for (held, things) in same {
                one.0.extend(held);
                one.1.extend(things);
            }
            tied.push(one);
        }
        let mut out: Vec<Knot> =
            tied.into_iter().filter(|(held, _)| held.iter().any(|h| met(h))).flat_map(|(held, things)| Knot::of(s, g, moved, held, things)).collect();
        out.iter_mut().for_each(|k| k.held.sort_by(|a, b| utf16_cmp(&a.name, &b.name)));
        out.sort_by(|a, b| utf16_cmp(&a.held[0].name, &b.held[0].name));
        out
    }

    /// These conflicts as one, or each by its name if none of the definitions has got another.
    fn of(s: &Standing<'a>, g: &Graph, moved: &Moved, held: Vec<&'a Held>, things: Things<'a>) -> Vec<Knot<'a>> {
        let spots: Vec<Option<Spot>> = things.iter().map(|(t, names)| Spot::of(s, *t, names)).collect();
        let stays = |h: &Held| h.candidates.iter().all(|c| c.hash.is_some());
        let here = |s: &Spot| s.version.left().iter().all(|l| l.name == held[0].name);
        let renamed = held.len() > 1 || !stays(held[0]) || spots.iter().flatten().any(|s| !here(s));
        if renamed && let Some(spots) = spots.into_iter().collect::<Option<Vec<_>>>().filter(|s| !s.is_empty()) {
            let names: HashSet<&String> = spots.iter().map(|s| &s.name).collect();
            if names.len() == spots.len() && Knot::is_all(&spots, g, moved) {
                return vec![Knot { held, spots, renamed }];
            }
        }
        // What had the name before is something else than what has it now.
        if renamed && things.len() > 1 {
            return vec![];
        }
        let by_name = |h: &'a Held| {
            let version = Version::of(s, &Of::Name(&h.name), None, &mut { MAX_VERSIONS })?;
            Some(Knot { spots: vec![Spot { name: h.name.clone(), version, last: h.candidates.clone() }], held: vec![h], renamed: false })
        };
        held.into_iter().filter(|h| stays(h)).filter_map(by_name).collect()
    }

    /// Is there nothing under the names of these but what is one of their versions?
    fn is_all(spots: &[Spot], g: &Graph, moved: &Moved) -> bool {
        let is = |c: &String| spots.iter().flat_map(|s| &s.last).any(|l| l.change == *c);
        let leaves = |c: &String, n: &String| g.nodes.get(c).is_some_and(|c| c.touches().get(n).is_some_and(|e| e.1.is_some()));
        spots.iter().all(|s| match moved.held.iter().find(|h| h.name == s.name) {
            Some(h) => h.candidates.iter().all(|c| c.hash.is_none() || is(&c.change)),
            None => moved.by.get(&s.name).into_iter().chain(moved.also.get(&s.name).into_iter().flatten()).all(|c| is(c) || !leaves(c, &s.name)),
        })
    }

    /// The changes that are in conflict, in the order of its names.
    fn changes(&self) -> IndexSet<&str> {
        self.held.iter().flat_map(|h| &h.candidates).map(|c| c.change.as_str()).collect()
    }

    /// What its names hold until it is known what they should: one of the versions there are.
    fn placed(&self, ns: &NsMap) -> Vec<Placed<'a>> {
        let gone = self.gone().map(|h| Placed { name: h.name.clone(), is: None });
        let has = self.spots.iter().filter_map(|s| {
            let newest = s.version.left().into_iter().rev().find(|l| s.last.last().is_some_and(|c| c.change == l.by.id))?.clone();
            let (name, to) = (s.name.clone(), newest.hash.clone());
            let m = match ns.get(&name).cloned() {
                Some(from) => Move::Move { name, from, to },
                None => Move::Add { name, hash: to },
            };
            Some(Placed { name: s.name.clone(), is: Some((newest, m)) })
        });
        gone.chain(has).collect()
    }

    /// The names that nothing is to have.
    fn gone(&self) -> impl Iterator<Item = &'a Held> {
        self.held.iter().copied().filter(|h| self.spots.iter().all(|s| s.name != h.name))
    }

    /// The moves that settle it, from the names `ns` to what `saved` has.
    fn ops(&self, ns: &NsMap, saved: &NsMap) -> Vec<PatchOp> {
        let has = self.spots.iter().map(|s| &s.name).map(|n| PatchOp::Replace { name: n.clone(), from: ns[n].clone(), to: saved[n].clone() });
        // Whatever led to the new name says so already, for all who still use the old one.
        let gone = self.gone().filter_map(|h| Some(PatchOp::Delete { name: h.name.clone(), hash: h.candidates.iter().find_map(|c| c.hash.clone())? }));
        has.chain(gone).collect()
    }
}

/// Conflicts that can be settled.
struct Fits<'k, 'a> {
    knot: &'k Knot<'a>,
    /// The definitions with what the changes did, each with its name.
    code: Vec<(&'k Spot<'a>, String)>,
    /// They all wrote this very code, and only what it calls was not the same.
    alike: bool,
}

/// What a change is called that settles these.
fn title(of: &[&Fits]) -> String {
    let apart = of.iter().filter(|f| !f.alike).count();
    let of: Vec<&&Fits> = of.iter().filter(|f| apart == 0 || !f.alike).collect();
    let mut names: Vec<String> = of.iter().flat_map(|f| &f.knot.spots).map(|s| s.name.clone()).collect();
    if names.len() > 3 {
        let more = names.split_off(2).len();
        names.push(format!("{more} more"));
    }
    let changes: HashSet<&str> = of.iter().flat_map(|f| f.knot.changes()).collect();
    let kept = match (apart, changes.len()) {
        (0, _) => "the same change".into(),
        (_, 2) => "both changes".into(),
        (_, n) => format!("all {n} changes"),
    };
    format!("Keep {kept} to {}", list(&names))
}

/// A branch with its set and its names.
type Branch<'b> = (&'b BranchPtr, &'b BranchSet, &'b NsMap);

/// The changes of a set, all of them, those that came to it and those that were there.
type Set<'b> = (&'b Graph, &'b HashSet<String>, &'b HashSet<String>, &'b HashSet<String>);

impl Codebase {
    /// The changes by `author` that settle what `moved` holds as conflicts between one of the
    /// changes that came and others, where what they did goes together, each after those before it.
    /// And the conflicts over which they did different things, by the names that these have then.
    /// `ns` is what all changes give, on the branch `on`.
    pub(super) async fn put_together(&mut self, on: Branch<'_>, set: Set<'_>, moved: &Moved, ns: &NsMap, author: &str) -> CbResult<(Vec<Change>, Vec<Held>)> {
        let (g, all, new, _) = set;
        let met = |h: &Held| h.candidates.iter().any(|c| new.contains(&c.change));
        if !moved.held.iter().any(met) {
            return Ok((vec![], vec![]));
        }
        let mut knots = Knot::all(&Standing::new(g, all), g, moved, met);
        let of_library = |n: &String| self.is_pinned(ns, n) || on.2.contains_key(n) && self.is_pinned(on.2, n);
        knots.retain(|k| !k.held.iter().map(|h| &h.name).chain(k.spots.iter().map(|s| &s.name)).any(of_library));
        let mut says = HashMap::new();
        for l in knots.iter().flat_map(|k| &k.spots).flat_map(|s| s.version.left()) {
            if !says.contains_key(&l.by.id) {
                says.insert(l.by.id.clone(), self.says(l.by).await?);
            }
        }
        let mut tries = TRIES;
        let (ns, fits, saved) = loop {
            // Code is read and checked with the names that everything has in the end.
            let ns = if knots.iter().any(|k| k.renamed) { self.with_names(on, set, moved, &knots).await? } else { Some(ns.clone()) };
            tries = tries.saturating_sub(1);
            let Some(ns) = ns.filter(|_| tries > 0 || !knots.iter().any(|k| k.renamed)) else {
                knots.retain(|k| !k.renamed);
                continue;
            };
            let fits = self.fitting(&ns, set, moved, &knots, &says).await?;
            let saved = self.save_fitting(&ns, fits).await?;
            let fit: HashSet<*const Knot> = saved.iter().flat_map(|(fits, _)| fits).map(|f| std::ptr::from_ref(f.knot)).collect();
            // A definition that keeps its names in conflict is called something else.
            let left: Vec<bool> = knots.iter().map(|k| !k.renamed || fit.contains(&std::ptr::from_ref(k))).collect();
            if left.iter().all(|fits| *fits) {
                let Some((fits, saved)) = saved else { return Ok((vec![], vec![])) };
                break (ns, fits, saved);
            }
            let mut left = left.into_iter();
            knots.retain(|_| left.next().expect("one for each"));
        };

        let mut made = vec![];
        let mut set = BranchSet { heads: vec![], legacy: g.legacy_frontier(all), by: moved.by.clone(), also: moved.also.clone(), held: moved.held.clone() };
        let time = (self.clock)();
        for of in self.by_changes(&fits, &saved.ns) {
            // Code that only follows is not part of it, but for what is in one cycle with it.
            let its = |n: &String| of.iter().flat_map(|f| &f.knot.spots).any(|s| s.name == *n);
            let followed = saved.ops.iter().filter(|o| matches!(o, PatchOp::Propagate { name, .. } if !its(name))).cloned();
            let ops = of.iter().flat_map(|f| f.knot.ops(&ns, &saved.ns));
            let on = of.iter().flat_map(|f| &f.knot.spots).flat_map(|s| &s.last).map(|c| c.change.clone()).collect();
            let r = Edited { ns: saved.ns.clone(), ops: ops.chain(followed).collect(), on, ..Edited::default() };
            let c = self.change_of(&set, &ns, &r, author, &title(&of), &time).await?;
            set.add(&c);
            made.push(c);
        }
        let apart = fits.iter().filter(|f| !f.alike).flat_map(|f| &f.code);
        let mut both: Vec<Held> = apart.map(|(s, _)| Held { name: s.name.clone(), candidates: s.last.clone() }).collect();
        both.sort_by(|a, b| utf16_cmp(&a.name, &b.name));
        Ok((made, both))
    }

    /// What the changes give when what these are about has the names that it gets, and one of its
    /// versions. None if that can't be.
    async fn with_names(&mut self, on: Branch<'_>, (g, all, _, have): Set<'_>, moved: &Moved, knots: &[Knot<'_>]) -> CbResult<Option<NsMap>> {
        let settled = |h: &Held| knots.iter().filter(|k| k.renamed).flat_map(|k| &k.held).any(|k| k.name == h.name);
        let mut moved = moved.clone();
        moved.held.retain(|h| !settled(h));
        let placed: Vec<Placed> = knots.iter().filter(|k| k.renamed).flat_map(|k| k.placed(on.2)).collect();
        let base = self.ready_for(on, have, g, &moved).await?;
        match self.add_changes(base, g, all, (&moved, &placed)).await {
            Ok((ns, _)) => Ok(Some(ns)),
            Err(e) if is_store_err(&e) => Err(e),
            Err(_) => Ok(None),
        }
    }

    /// Those of these whose versions go together, as code that can be saved in `ns`. `says` is what
    /// each change calls things.
    async fn fitting<'k, 'a>(
        &mut self,
        ns: &NsMap,
        (g, all, ..): Set<'_>,
        moved: &Moved,
        knots: &'k [Knot<'a>],
        says: &HashMap<String, HashMap<String, String>>,
    ) -> CbResult<Vec<Fits<'k, 'a>>> {
        self.load_for_checks(ns).await?;
        self.load_shallow(knots.iter().flat_map(|k| &k.spots).flat_map(|s| s.version.left()).map(|l| &l.hash)).await?;
        let mut moved = moved.clone();
        moved.held.retain(|h| !knots.iter().filter(|k| k.renamed).flat_map(|k| &k.held).any(|k| k.name == h.name));
        let contested = g.contested(&moved);
        let mut renames = Renames::default();
        g.order(all).iter().for_each(|id| renames.add(&g.nodes[id], &contested));
        let now = |c: &Change, n: &str| renames.now(n, &renames.known[c.id.as_str()], ns).to_string();
        let naming = self.naming(ns);
        let together = |s: &'k Spot<'a>| {
            let text = |l: &Left| {
                let wrote = Wrote { by: l.by, name: &l.name, since: (&l.by.id, &l.name) };
                self.print_called(&naming, &s.name, &l.hash, &self.calls_of(&wrote, (&s.name, &l.hash), &says[&l.by.id], &now))
            };
            let code = s.version.text(&text)?;
            self.defines(ns, &code, std::iter::once(s.name.as_str())).ok().filter(|as_named| *as_named)?;
            Some((code, s.version.is_one(&text)))
        };
        let fits = |knot: &'k Knot<'a>| {
            let several = knot.spots.iter().filter(|s| matches!(s.version, Version::Both(..)));
            let code: Vec<(&Spot, (String, bool))> = several.map(|s| Some((s, together(s)?))).collect::<Option<_>>()?;
            let alike = !code.is_empty() && code.iter().all(|(_, (_, alike))| *alike);
            Some(Fits { knot, code: code.into_iter().map(|(s, (code, _))| (s, code)).collect(), alike })
        };
        Ok(knots.iter().filter_map(fits).collect())
    }

    /// Save these definitions in `ns` from their text, without those that don't check there. What
    /// is left of them, and what that did.
    async fn save_fitting<'k, 'a>(&mut self, ns: &NsMap, mut fits: Vec<Fits<'k, 'a>>) -> CbResult<Option<(Vec<Fits<'k, 'a>>, Edited)>> {
        let waiting = std::mem::take(&mut self.unsent);
        let mut saved = Ok(None);
        for _ in 0..TRIES {
            if fits.is_empty() {
                break;
            }
            let (sheet, of) = self.sheet(&self.naming(ns), &fits);
            if sheet.texts.is_empty() {
                saved = Ok(Some((std::mem::take(&mut fits), Edited { ns: ns.clone(), ..Edited::default() })));
                break;
            }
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
        let written = |n: &String| fits.iter().flat_map(|f| &f.code).any(|(s, _)| s.name == *n);
        for (i, (s, code)) in fits.iter().enumerate().flat_map(|(i, f)| f.code.iter().map(move |c| (i, c))) {
            sheet.add(&s.name, code.clone());
            of.push(i);
            let attributes = self.attributes_of(naming.ns, &s.name).filter(|n| !written(n));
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
    fn by_changes<'f, 'k, 'a>(&self, fits: &'f [Fits<'k, 'a>], ns: &NsMap) -> Vec<Vec<&'f Fits<'k, 'a>>> {
        let mut groups: IndexMap<Vec<&str>, Vec<&Fits>> = IndexMap::new();
        for f in fits {
            groups.entry(f.knot.changes().into_iter().collect()).or_default().push(f);
        }
        let mut groups: Vec<Vec<&Fits>> = groups.into_values().collect();
        if groups.len() > MAX_GROUPS {
            groups = vec![groups.concat()];
        }
        let are = |of: &Vec<&'f Fits<'k, 'a>>| -> Vec<&String> { of.iter().flat_map(|f| &f.knot.spots).map(|s| &ns[&s.name]).collect() };
        let holder: HashMap<&String, usize> = groups.iter().enumerate().flat_map(|(i, of)| are(of).into_iter().map(move |h| (h, i))).collect();
        let uses = |of| are(of).into_iter().flat_map(|h| self.refers_with_cycle(h)).filter_map(|h| holder.get(&h).copied()).collect();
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
            of.sort_by(|a, b| utf16_cmp(&a.knot.held[0].name, &b.knot.held[0].name));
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
