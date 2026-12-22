//! A set of changes gives one namespace, whatever order they arrive in and whatever the clocks of
//! those who made them say.

use shadow_codebase::{Candidate, Change, Codebase, EditRequest, Held, NsMap};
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

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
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

const START: &str = "fn a0(): Int { 1 }\nfn n0(): Int { 1 }\nfn b1(): Int { n0() }\nfn z2(): Int { a0() + b1() }\n";

/// Where bodies are this small, many names share one, and a name comes to hold what another did.
#[tokio::test]
async fn a_branch_is_what_its_changes_give() {
    for round in 1..=40 {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ round);
        let mut cb = fresh().await;
        cb.edit("main", &source(START)).await.unwrap();
        let mut log = vec![format!("round {round}")];
        for step in 1..14 {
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
        for step in 1..14 {
            let (branch, other, letters) = if rng.below(2) == 0 { ("a", "b", ["a", "z"]) } else { ("b", "a", ["b", "n"]) };
            if rng.below(6) == 0 {
                cb.merge(other, branch, "agent:a").await.unwrap();
                log.push(format!("{other} into {branch}"));
            } else {
                let ns = ns_of(&mut cb, branch).await;
                let (req, what) = any_edit(&mut rng, &ns, step, &letters, false);
                cb.edit(branch, &req).await.unwrap();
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

/// Three people who change the same few names, and take each other's changes: what is held, and
/// which changes last moved a name, is what the words say. Of the changes that touch it, the ones
/// that none of the others builds on.
#[tokio::test]
async fn the_last_changes_of_a_name_are_those_no_other_builds_on() {
    let mut conflicts = 0;
    for round in 1..=12 {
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
            assert_eq!(moved.by.len(), names.len(), "round {round}, step {step}");
            for name in names {
                let on: Vec<&Change> = g.nodes.values().filter(|c| c.touches().contains_key(&name)).collect();
                let mut last: Vec<&Change> = on.iter().filter(|c| !on.iter().any(|x| builds_on[&x.id].contains(&c.id))).copied().collect();
                last.sort_by_key(|c| (&c.time, &c.id));
                let left: Vec<Candidate> = last.iter().map(|c| Candidate { change: c.id.clone(), hash: c.touches()[&name].1.clone() }).collect();
                let held = left.iter().any(|c| c.hash != left[0].hash);
                conflicts += held as usize;
                let at = format!("round {round}, step {step}: {name}");
                assert_eq!(moved.by[&name], left[0].change, "{at}");
                assert_eq!(moved.held.iter().find(|h| h.name == name), held.then_some(&Held { name: name.clone(), candidates: left.clone() }), "{at}");
                let others: Vec<String> = left.into_iter().skip(1).map(|c| c.change).collect();
                assert_eq!(moved.also.get(&name), (!held && !others.is_empty()).then_some(&others), "{at}");
            }
        }
    }
    assert!(conflicts > 100, "only {conflicts} conflicts");
}
