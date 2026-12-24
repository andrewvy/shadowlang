//! A set of changes gives one namespace, whatever order they arrive in and whatever the clocks of
//! those who made them say.

use shadow_codebase::{Candidate, Change, Codebase, EditRequest, EditResult, Held, Move, NsMap, Undo};
use shadow_store::MemoryStore;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

/// A codebase in which all changes are made at one time, so that only what they depend on, and
/// their ids, put them in an order.
async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = || "2026-01-01T00:00:00.000Z".into();
    cb.init().await.unwrap();
    cb
}

fn request() -> EditRequest {
    EditRequest { author: "agent:a".into(), intent: "x".into(), ..Default::default() }
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), ..request() }
}

fn rename(from: &str, to: &str) -> EditRequest {
    EditRequest { renames: vec![(from.into(), to.into())], ..request() }
}

async fn ns_of(cb: &mut Codebase, branch: &str) -> NsMap {
    let h = cb.ns_hash_of(branch).await.unwrap();
    cb.get_ns(&h).await.unwrap()
}

/// A branch's names with their code, one a line, and what is kept of what the code calls things.
async fn shown(cb: &mut Codebase, ns: &NsMap) -> String {
    let mut names: Vec<&String> = ns.keys().collect();
    names.sort();
    let mut out = String::new();
    for n in names {
        out += &(cb.view(ns, n).await.unwrap().replace('\n', " ") + "\n");
    }
    format!("{out}{:?}", ns.written())
}

/// The branch's changes, applied from nothing, give the namespace it has.
async fn adds_up(cb: &mut Codebase, branch: &str, after: &[String]) {
    let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
    let heads = cb.branch_set(&ptr).await.unwrap().heads;
    let made = cb.materialize(&heads).await.unwrap_or_else(|e| panic!("{after:#?}\n{}", e.message()));
    if cb.put_ns(&made) != ptr.ns {
        let has = ns_of(cb, branch).await;
        panic!("{after:#?}\n{branch} has\n{}\nand its changes give\n{}", shown(cb, &has).await, shown(cb, &made).await);
    }
}

pub struct Rng(pub u64);

impl Rng {
    pub fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// How deep a function of the random test may sit (it calls only shallower ones), by its name.
fn depth(name: &str) -> usize {
    name[1..2].parse().unwrap()
}

/// A random edit of `ns` by the one who owns the names that begin with one of `letters`: new bodies
/// (which may call anyone's), a new name for something, or, where `deletes`, something gone.
fn any_edit(rng: &mut Rng, ns: &NsMap, step: usize, letters: &[&str], deletes: bool) -> (EditRequest, String) {
    let mut names: Vec<&String> = ns.keys().collect();
    names.sort();
    let body = |rng: &mut Rng, name: &str| {
        let below: Vec<&&String> = names.iter().filter(|n| depth(n) < depth(name)).collect();
        let calls: String = (0..if below.is_empty() { 0 } else { rng.below(3) }).map(|_| format!(" + {}()", below[rng.below(below.len())])).collect();
        format!("fn {name}(): Int {{ {}{calls} }}", 1 + rng.below(2))
    };
    let fresh = |rng: &mut Rng, d: usize| format!("{}{d}{step}", letters[rng.below(letters.len())]);
    let own: Vec<&&String> = names.iter().filter(|n| letters.contains(&&n[..1])).collect();
    let old = own.get(rng.below(own.len())).map(|n| n.to_string());
    match (rng.below(10), old) {
        (0..=4, Some(n)) => {
            let src = body(rng, &n);
            (source(&src), src)
        }
        (6 | 7, Some(n)) => {
            let to = fresh(rng, depth(&n));
            (rename(&n, &to), format!("{n} -> {to}"))
        }
        (8, Some(n)) if deletes => (EditRequest { deletes: vec![n.clone()], ..request() }, format!("- {n}")),
        _ => {
            let d = rng.below(3);
            let n = fresh(rng, d);
            let src = body(rng, &n);
            (source(&src), src)
        }
    }
}

/// Take a random one of these changes of a branch back, or bring it back, if nothing there builds on
/// it (or with what does), and answer what was done.
async fn any_back_out(cb: &mut Codebase, rng: &mut Rng, branch: &str, of: &[String], with_dependents: bool) -> Option<String> {
    let id = of.get(rng.below(of.len()))?;
    match cb.back_out(id, branch, with_dependents, "agent:a").await {
        Ok(r) => Some(match r.patch {
            Some(patch) => cb.get_change(&cb.change_id(&patch).await.unwrap()).await.unwrap().intent,
            None => return None,
        }),
        Err(e) => {
            assert!(["dependents", "usage", "conflict"].contains(&e.code.as_str()), "{}: {}", e.code, e.message());
            None
        }
    }
}

async fn change_ids(cb: &mut Codebase, branch: &str) -> Vec<String> {
    cb.changes(branch, 100).await.unwrap().changes.into_iter().map(|c| c.id).collect()
}

const START: &str = "fn a0(): Int { 1 }\nfn n0(): Int { 1 }\nfn b1(): Int { n0() }\nfn z2(): Int { a0() + b1() }\n";

/// Where bodies are this small, many names share one, and a name comes to hold what another did.
#[tokio::test]
async fn a_branch_is_what_its_changes_give() {
    for round in 1..=40 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        cb.edit("main", &source(START)).await.unwrap();
        let mut log = vec![format!("round {round}")];
        for step in 1..18 {
            if rng.below(4) == 0 {
                let (all, with_dependents) = (change_ids(&mut cb, "main").await, rng.below(4) == 0);
                if let Some(what) = any_back_out(&mut cb, &mut rng, "main", &all, with_dependents).await {
                    log.push(what);
                    adds_up(&mut cb, "main", &log).await;
                }
                continue;
            }
            let ns = ns_of(&mut cb, "main").await;
            let (req, what) = any_edit(&mut rng, &ns, step, &["a", "b", "n", "z"], true);
            // Deleting what others call is refused.
            if cb.edit("main", &req).await.is_ok_and(|r| !r.noop) {
                log.push(what);
                adds_up(&mut cb, "main", &log).await;
            }
        }
    }
}

/// The code of a branch, by name.
async fn code(cb: &mut Codebase, branch: &str) -> Vec<String> {
    let ns = ns_of(cb, branch).await;
    let mut out = vec![];
    for n in ns.keys() {
        out.push(cb.view(&ns, n).await.unwrap().replace('\n', " "));
    }
    out.sort();
    out
}

/// A history of random edits: each change with its request, and what they say.
async fn any_history(cb: &mut Codebase, rng: &mut Rng, steps: usize) -> (Vec<(String, EditRequest)>, Vec<String>) {
    cb.edit("main", &source(START)).await.unwrap();
    let (mut made, mut log) = (vec![], vec![]);
    for step in 1..=steps {
        let ns = ns_of(cb, "main").await;
        let (req, what) = any_edit(rng, &ns, step, &["a", "b", "n", "z"], true);
        // Deleting what others call is refused, and some change nothing.
        if let Ok(EditResult { patch: Some(patch), .. }) = cb.edit("main", &req).await {
            made.push((cb.change_id(&patch).await.unwrap(), req));
            log.push(what);
        }
    }
    (made, log)
}

/// The code there would be if nobody had made some of the changes of a history: the same edits
/// without those, which call things by the names they keep. None if one of them is refused, like
/// deleting what is called again.
async fn code_without(made: &[(String, EditRequest)], gone: &BTreeSet<String>) -> Option<Vec<String>> {
    let mut cb = fresh().await;
    cb.edit("main", &source(START)).await.unwrap();
    let mut named: HashMap<String, String> = HashMap::new();
    for (id, req) in made {
        let now = |n: &str| named.get(n).cloned().unwrap_or(n.to_string());
        if gone.contains(id) {
            if let Some((from, to)) = req.renames.first() {
                let was = now(from);
                named.insert(to.clone(), was);
            }
            continue;
        }
        let word = |w: &str| w.strip_suffix("()").map_or(w.to_string(), |n| now(n) + "()");
        let source = req.source.as_ref().map(|s| s.split(' ').map(word).collect::<Vec<_>>().join(" "));
        let renames = req.renames.iter().map(|(from, to)| (now(from), to.clone())).collect();
        let deletes = req.deletes.iter().map(|n| now(n)).collect();
        cb.edit("main", &EditRequest { source, renames, deletes, ..req.clone() }).await.ok()?;
    }
    Some(code(&mut cb, "main").await)
}

/// The change that took others back or brought them back, and what it says of them.
async fn undone(cb: &mut Codebase, r: &EditResult) -> (String, Undo) {
    let id = cb.change_id(r.patch.as_deref().unwrap()).await.unwrap();
    let c = cb.get_change(&id).await.unwrap();
    (id, c.undo.unwrap())
}

/// A change that is taken back, with what builds on it, leaves what there would be if nobody had
/// made them, and brought back, what there was. It is refused only where the rest couldn't have
/// been made. (Where that is so and it works, what needed them has been written again since.)
#[tokio::test]
async fn a_change_taken_back_might_as_well_not_have_been_made() {
    let mut compared = [0, 0];
    for round in 1..=30 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        let (made, log) = any_history(&mut cb, &mut rng, 11).await;
        let end = cb.ns_hash_of("main").await.unwrap();
        for (i, (id, _)) in made.iter().enumerate() {
            let (on, at) = (format!("without {i}"), format!("round {round}: {log:#?}\nwithout {i}"));
            cb.fork("main", &on).await.unwrap();
            let mut gone = BTreeSet::from([id.clone()]);
            let mut r = cb.back_out(id, &on, false, "agent:a").await;
            if let Err(e) = &r
                && let Some(above) = e.detail.get("dependents")
            {
                gone.extend(above.as_array().unwrap().iter().map(|c| c["change"].as_str().unwrap().to_string()));
                r = cb.back_out(id, &on, true, "agent:a").await;
            }
            let without = code_without(&made, &gone).await;
            let r = match r {
                Ok(r) => r,
                Err(e) => {
                    assert!(e.code == "conflict" && without.is_none(), "{at}\n{}\n{without:#?}", e.message());
                    compared[0] += 1;
                    continue;
                }
            };
            adds_up(&mut cb, &on, &log).await;
            if without.is_some() {
                assert_eq!(Some(code(&mut cb, &on).await), without, "{at}");
                compared[1] += 1;
            }
            let (out, undo) = undone(&mut cb, &r).await;
            assert_eq!((undo.change, undo.out.into_iter().collect(), undo.back), (id.clone(), gone, vec![]), "{at}");
            cb.back_out(&out, &on, false, "agent:a").await.unwrap();
            assert_eq!(cb.ns_hash_of(&on).await.unwrap(), end, "{at}, and back");
        }
    }
    assert!(compared[0] > 0 && compared[1] > 200, "{compared:?}");
}

/// Changes taken back and brought back one after the other: what is there is what those that are
/// left give.
#[tokio::test]
async fn changes_go_and_come_back_one_after_the_other() {
    let mut compared = [0, 0];
    for round in 1..=30 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        let (made, mut log) = any_history(&mut cb, &mut rng, 9).await;
        let mut gone: BTreeSet<String> = BTreeSet::new();
        for _ in 0..14 {
            let i = rng.below(made.len());
            let id = &made[i].0;
            let back = gone.contains(id);
            let r = if back { cb.pick(id, "main", "agent:a").await } else { cb.back_out(id, "main", false, "agent:a").await };
            let what = format!("{} {i}", if back { "back with" } else { "without" });
            let at = format!("round {round}: {log:#?}\n{what}");
            let mut then = gone.clone();
            match &r {
                Err(e) if e.code == "dependents" => continue,
                Err(_) if back => _ = then.remove(id),
                Err(_) => _ = then.insert(id.clone()),
                Ok(r) => {
                    let (_, undo) = undone(&mut cb, r).await;
                    // One that comes back brings the ones it was made on, and nothing else goes along.
                    let (needs, _) = (cb.explore(std::slice::from_ref(id)).await.unwrap(), assert_eq!(undo.out.is_empty(), back, "{at}"));
                    assert!(undo.out.iter().all(|c| c == id) && undo.back.iter().all(|c| gone.contains(c) && needs.nodes.contains_key(c)), "{at}");
                    then.extend(undo.out);
                    undo.back.iter().for_each(|c| _ = then.remove(c));
                    assert_eq!(then.contains(id), !back);
                }
            }
            let left = code_without(&made, &then).await;
            if let Err(e) = r {
                assert!(e.code == "conflict" && left.is_none(), "{at}\n{}\n{left:#?}", e.message());
                compared[0] += 1;
                continue;
            }
            adds_up(&mut cb, "main", &log).await;
            if left.is_some() {
                assert_eq!(Some(code(&mut cb, "main").await), left, "{at}");
                compared[1] += 1;
            }
            log.push(what);
            gone = then;
        }
    }
    assert!(compared[0] > 0 && compared[1] > 200, "{compared:?}");
}

/// Any change of a branch goes elsewhere with what it needs, and gives there what those of them
/// give that nothing of it takes back.
#[tokio::test]
async fn a_change_goes_elsewhere_with_what_it_needs() {
    let mut compared = 0;
    for round in 1..=30 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        cb.fork("main", "start").await.unwrap();
        let (made, mut log) = any_history(&mut cb, &mut rng, 9).await;
        let start = change_ids(&mut cb, "main").await.into_iter().find(|id| !made.iter().any(|(c, _)| c == id)).unwrap();
        cb.pick(&start, "start", "agent:a").await.unwrap();
        for _ in 0..8 {
            let mut all = change_ids(&mut cb, "main").await;
            all.retain(|id| *id != start);
            let with_dependents = rng.below(3) == 0;
            log.extend(any_back_out(&mut cb, &mut rng, "main", &all, with_dependents).await);
        }
        for id in change_ids(&mut cb, "main").await {
            let on = format!("with {id}");
            cb.fork("start", &on).await.unwrap();
            cb.pick(&id, &on, "agent:a").await.unwrap();
            adds_up(&mut cb, &on, &log).await;
            let (ptr, _) = cb.get_branch(&on).await.unwrap().unwrap();
            let heads = cb.branch_heads(&ptr).await.unwrap();
            let g = cb.explore(&heads).await.unwrap();
            // The last word on each change counts.
            let mut left: BTreeSet<&String> = BTreeSet::new();
            for c in g.order(&g.closure(&heads)).iter().map(|c| &g.nodes[c]) {
                match &c.undo {
                    None => _ = left.insert(&c.id),
                    Some(u) => {
                        u.out.iter().for_each(|c| _ = left.remove(c));
                        left.extend(&u.back);
                    }
                }
            }
            let gone: BTreeSet<String> = made.iter().map(|(c, _)| c).filter(|c| !left.contains(c)).cloned().collect();
            let without = code_without(&made, &gone).await;
            if without.is_some() {
                let what = cb.get_change(&id).await.unwrap().intent;
                assert_eq!(Some(code(&mut cb, &on).await), without, "round {round}: {log:#?}\n{what}, elsewhere");
                compared += 1;
            }
        }
    }
    assert!(compared > 200, "{compared}");
}

/// Two people whose changes touch different names, and call each other's.
#[tokio::test]
async fn changes_to_different_names_merge_the_same_in_any_order() {
    for round in 1..=40 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        cb.edit("main", &source(START)).await.unwrap();
        for b in ["a", "b"] {
            cb.fork("main", b).await.unwrap();
        }
        let mut log = vec![format!("round {round}")];
        // What each has changed of their own that was there before.
        let mut own: HashMap<&str, Vec<String>> = HashMap::new();
        for step in 1..18 {
            let (branch, other, letters) = if rng.below(2) == 0 { ("a", "b", ["a", "z"]) } else { ("b", "a", ["b", "n"]) };
            let act = rng.below(8);
            if act == 0 {
                cb.merge(other, branch, "agent:a").await.unwrap();
                log.push(format!("{other} into {branch}"));
            } else if act < 3 {
                let Some(what) = any_back_out(&mut cb, &mut rng, branch, own.entry(branch).or_default(), false).await else { continue };
                log.push(format!("{branch}: {what}"));
            } else {
                let ns = ns_of(&mut cb, branch).await;
                let (req, what) = any_edit(&mut rng, &ns, step, &letters, false);
                if let Some(patch) = cb.edit(branch, &req).await.unwrap().patch {
                    let id = cb.change_id(&patch).await.unwrap();
                    if !cb.get_change(&id).await.unwrap().moves.iter().any(|m| matches!(m, Move::Add { .. })) {
                        own.entry(branch).or_default().push(id);
                    }
                }
                log.push(format!("{branch}: {what}"));
            }
            adds_up(&mut cb, branch, &log).await;
        }
        cb.fork("a", "ab").await.unwrap();
        cb.fork("b", "ba").await.unwrap();
        cb.merge("b", "ab", "agent:a").await.unwrap();
        cb.merge("a", "ba", "agent:a").await.unwrap();
        for both in ["ab", "ba"] {
            assert!(cb.held(both).await.unwrap().is_empty());
            adds_up(&mut cb, both, &log).await;
        }
    }
}

/// The names that changes give or take away more than once, and those that renames link them to.
fn twice<'a>(changes: impl Iterator<Item = &'a Change> + Clone) -> HashSet<&'a str> {
    let names = |m: &'a Move| match m {
        Move::Add { name, .. } => [None, Some(name.as_str())],
        Move::Delete { name, .. } => [Some(name.as_str()), None],
        Move::Rename { from, to, .. } => [Some(from.as_str()), Some(to.as_str())],
        _ => [None, None],
    };
    let moves: Vec<[Option<&str>; 2]> = changes.flat_map(|c| &c.moves).map(names).collect();
    let more = |i: usize, n: &str| moves.iter().filter(|m| m[i] == Some(n)).count() > 1;
    let mut out: HashSet<&str> = moves.iter().flatten().flatten().copied().filter(|n| more(0, n) || more(1, n)).collect();
    while let Some(n) = moves.iter().filter_map(|m| Some([m[0]?, m[1]?])).flat_map(|[a, b]| [(a, b), (b, a)]).find(|(a, b)| out.contains(a) && !out.contains(b))
    {
        out.insert(n.1);
    }
    out
}

/// Three people who change the same few names, and take each other's changes: what is held, and
/// which changes last moved a name, is what the words say. Of the changes that touch it, the ones
/// that none of the others builds on.
#[tokio::test]
async fn the_last_changes_of_a_name_are_those_no_other_builds_on() {
    let mut conflicts = 0;
    for round in 1..=30 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        cb.edit("main", &source(START)).await.unwrap();
        let branches = ["a", "b", "c"];
        for b in branches {
            cb.fork("main", b).await.unwrap();
        }
        for step in 1..30 {
            let branch = branches[rng.below(3)];
            if rng.below(3) == 0 {
                cb.merge(branches[rng.below(3)], branch, "agent:a").await.unwrap();
            } else {
                let ns = ns_of(&mut cb, branch).await;
                let (req, _) = any_edit(&mut rng, &ns, step, &["a", "b", "n", "z"], true);
                // One that deletes what others call is refused.
                _ = cb.edit(branch, &req).await;
            }
            let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
            let heads = cb.branch_set(&ptr).await.unwrap().heads;
            let g = cb.explore(&heads).await.unwrap();
            let all = g.closure(&heads);
            let moved = g.analyze(&all);

            let builds_on: HashMap<&String, HashSet<String>> = all.iter().map(|id| (id, g.closure(&g.nodes[id].deps))).collect();
            let names: BTreeSet<String> = all.iter().flat_map(|id| g.nodes[id].touches().into_keys()).collect();
            let twice = twice(g.nodes.values());
            assert_eq!(moved.by.len(), names.len(), "round {round}, step {step}");
            for name in names {
                let on: Vec<&Change> = g.nodes.values().filter(|c| c.touches().contains_key(&name)).collect();
                let mut last: Vec<&Change> = on.iter().filter(|c| !on.iter().any(|x| builds_on[&x.id].contains(&c.id))).copied().collect();
                last.sort_by_key(|c| (&c.time, &c.id));
                let left: Vec<Candidate> = last.iter().map(|c| Candidate { change: c.id.clone(), hash: c.touches()[&name].1.clone() }).collect();
                let held = left.iter().any(|c| c.hash != left[0].hash);
                conflicts += held as usize;
                let at = format!("round {round}, step {step}: {name}");
                if twice.contains(name.as_str()) {
                    // What it holds is what became of a definition. That tells all of these, too.
                    let held = moved.held.iter().filter(|h| h.name == name).flat_map(|h| &h.candidates).map(|c| &c.change);
                    let told: HashSet<&String> = held.chain([&moved.by[&name]]).chain(moved.also.get(&name).into_iter().flatten()).collect();
                    assert!(left.iter().all(|c| told.iter().any(|t| **t == c.change || builds_on[*t].contains(&c.change))), "{at}");
                    continue;
                }
                assert_eq!(moved.by[&name], left[0].change, "{at}");
                assert_eq!(moved.held.iter().find(|h| h.name == name), held.then_some(&Held { name: name.clone(), candidates: left.clone() }), "{at}");
                let others: Vec<String> = left.into_iter().skip(1).map(|c| c.change).collect();
                assert_eq!(moved.also.get(&name), (!held && !others.is_empty()).then_some(&others), "{at}");
            }
        }
    }
    assert!(conflicts > 100, "only {conflicts} conflicts");
}

/// The changes of a set in the words of the rules, however slow.
struct Set<'a> {
    changes: &'a HashMap<String, Change>,
    /// Each with all it depends on, and itself.
    knows: HashMap<&'a str, HashSet<String>>,
}

impl Set<'_> {
    /// Is a change in effect for whoever knows only of these? The last ones that take it back or
    /// bring it back say so. If they don't agree, whoever says something new does.
    fn in_effect(&self, c: &str, known: &HashSet<String>) -> bool {
        let says = |by: &String| {
            let u = self.changes[by].undo.as_ref()?;
            u.back.iter().any(|x| x == c).then_some(true).or(u.out.iter().any(|x| x == c).then_some(false))
        };
        let words: Vec<(&String, bool)> = known.iter().filter_map(|by| Some((by, says(by)?))).collect();
        let last: Vec<_> = words.iter().filter(|(by, _)| words.iter().all(|(x, _)| x == by || !self.knows[x.as_str()].contains(*by))).collect();
        match &last[..] {
            [] => true,
            [(_, first), rest @ ..] if rest.iter().all(|(_, says)| says == first) => *first,
            _ => {
                let both = known.iter().filter(|x| last.iter().all(|(by, _)| self.knows[by.as_str()].contains(*x))).cloned().collect();
                !self.in_effect(c, &both)
            }
        }
    }

    /// The changes in effect that wrote `name`, and the last among them: the ones that none of the
    /// others knows of.
    fn wrote(&self, name: &str, known: &HashSet<String>) -> [BTreeSet<String>; 2] {
        let wrote = |c: &&String| self.changes[*c].undo.is_none() && self.changes[*c].touches().contains_key(name);
        let all: BTreeSet<String> = known.iter().filter(wrote).filter(|c| self.in_effect(c, known)).cloned().collect();
        let last = all.iter().filter(|c| all.iter().all(|x| x == *c || !self.knows[x.as_str()].contains(*c))).cloned().collect();
        [all, last]
    }
}

/// Three people who write the same few functions again, take each other's changes, and take some
/// back. A name holds what the last change in effect wrote. It is a conflict if there are two of
/// those, or if the last one was made on something that is out by now.
#[tokio::test]
async fn a_name_holds_what_the_last_change_in_effect_wrote() {
    let (mut settled, mut conflicts) = (0, 0);
    for round in 1..=30 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        let (names, branches) = (["a0", "b0", "n0"], ["a", "b", "c"]);
        let write = |name: &str, n: usize| source(&format!("fn {name}(): Int {{ {n} }}"));
        // What each change wrote, by the change and the name.
        let mut bodies: HashMap<(String, &str), String> = HashMap::new();
        for (i, name) in names.into_iter().enumerate() {
            cb.edit("main", &write(name, i)).await.unwrap();
            bodies.insert((change_ids(&mut cb, "main").await.remove(0), name), i.to_string());
        }
        for b in branches {
            cb.fork("main", b).await.unwrap();
        }
        let mut log = vec![format!("round {round}")];
        for step in 10..40 {
            let branch = branches[rng.below(3)];
            match rng.below(6) {
                0 | 1 => {
                    let from = branches[rng.below(3)];
                    cb.merge(from, branch, "agent:a").await.unwrap();
                    log.push(format!("{from} into {branch}"));
                }
                2 | 3 => {
                    let all = change_ids(&mut cb, branch).await;
                    let (id, with_dependents) = (&all[rng.below(all.len())], rng.below(2) == 0);
                    let back = rng.below(3) == 0;
                    let r = if back { cb.pick(id, branch, "agent:a").await } else { cb.back_out(id, branch, with_dependents, "agent:a").await };
                    match r {
                        Ok(r) if !r.noop => log.push(format!("{branch}: {} {id}", if back { "bring back" } else { "back out" })),
                        Ok(_) => continue,
                        Err(e) => {
                            assert!(["dependents", "usage", "conflict"].contains(&e.code.as_str()), "{}: {}", e.code, e.message());
                            continue;
                        }
                    }
                }
                _ => {
                    let name = names[rng.below(3)];
                    let r = cb.edit(branch, &write(name, step)).await.unwrap();
                    let id = cb.change_id(&r.patch.unwrap()).await.unwrap();
                    log.push(format!("{branch}: {name} is {step} in {id}"));
                    bodies.insert((id, name), step.to_string());
                }
            }
            adds_up(&mut cb, branch, &log).await;

            let (ptr, _) = cb.get_branch(branch).await.unwrap().unwrap();
            let heads = cb.branch_heads(&ptr).await.unwrap();
            let g = cb.explore(&heads).await.unwrap();
            let all = g.closure(&heads);
            let set = Set { changes: &g.nodes, knows: all.iter().map(|c| (c.as_str(), g.closure([c]))).collect() };
            let (held, ns) = (cb.held(branch).await.unwrap(), ns_of(&mut cb, branch).await);
            for name in names {
                let at = format!("{log:#?}\n{name} on {branch}");
                let is = match ns.contains_key(name) {
                    true => cb.view(&ns, name).await.unwrap().split(['{', '}']).nth(1).map(|b| b.trim().to_string()),
                    false => None,
                };
                let says = |last: &BTreeSet<String>| {
                    assert!(last.len() < 2, "{at} should be a conflict of {last:?}");
                    last.first().map(|c| bodies[&(c.clone(), name)].clone())
                };
                let [wrote, last] = set.wrote(name, &all);
                match held.iter().find(|h| h.name == name) {
                    None => {
                        assert_eq!(is, says(&last), "{at}");
                        settled += 1;
                    }
                    Some(h) => {
                        for c in &h.candidates {
                            assert!(set.wrote(name, &set.knows[c.change.as_str()])[0] != wrote, "{at}: {} knows all there is", c.change);
                        }
                        // It holds what the first of them says.
                        assert_eq!(is, says(&set.wrote(name, &set.knows[h.candidates[0].change.as_str()])[1]), "{at}, held");
                        conflicts += 1;
                    }
                }
            }
        }
    }
    assert!(settled > 1000 && conflicts > 200, "{settled} settled, {conflicts} conflicts");
}
