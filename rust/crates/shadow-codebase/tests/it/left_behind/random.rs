//! The same by chance: types, functions from one to another, impls and a table are changed, deleted
//! and merged, and what stays behind each time must not fit.

use super::*;
use shadow_codebase::Naming;

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
    fn pick<T: Clone>(&mut self, xs: &[T]) -> T {
        xs[self.below(xs.len())].clone()
    }
}

/// What the field `v` of a type holds.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Field {
    Int,
    Text,
    /// No table can have rows with one, and nothing shows it.
    Fn,
}

/// Types, functions from one to another, impls and a table, all as they were last written.
#[derive(Clone, Default, Debug)]
pub(super) struct World {
    types: Vec<Field>,
    /// What each function takes and gives.
    functions: BTreeMap<String, (usize, usize)>,
    texts: BTreeMap<String, String>,
    /// What new code can't use: it is still for an older version of something.
    behind: BTreeSet<String>,
}

const TYPES: usize = 3;

impl World {
    /// One that nothing is written in by chance.
    pub(super) fn of(texts: BTreeMap<String, String>) -> World {
        World { texts, ..World::default() }
    }

    fn has(&self, name: &str) -> bool {
        self.texts.contains_key(name) && !self.behind.contains(name)
    }

    fn type_(&self, t: usize) -> String {
        let v = match self.types[t] {
            Field::Int => "Int",
            Field::Text => "Text",
            Field::Fn => "fn(Int) -> Int",
        };
        if t == 2 { format!("type T2 = {{ v: {v}, t: T0 }}") } else { format!("type T{t} = {{ v: {v} }}") }
    }

    /// A value of the type `t`, in a function that takes a `mine`.
    fn value(&self, rng: &mut Rng, t: usize, mine: Option<usize>, depth: usize) -> String {
        let calls: Vec<(&String, usize)> = self.functions.iter().filter(|(f, s)| s.1 == t && self.has(f)).map(|(f, s)| (f, s.0)).collect();
        match rng.below(5) {
            0 | 1 if mine == Some(t) => "t".into(),
            0 if mine == Some(2) && t == 0 => "t.t".into(),
            1..=3 if depth > 0 && !calls.is_empty() => {
                let (f, takes) = calls[rng.below(calls.len())];
                format!("{f}({})", self.value(rng, takes, mine, depth - 1))
            }
            _ => {
                let v = match self.types[t] {
                    Field::Int => "1",
                    Field::Text => "\"a\"",
                    Field::Fn => "fn(n) => n + 1",
                };
                if t == 2 { format!("T2 {{ v: {v}, t: {} }}", self.value(rng, 0, mine, depth.saturating_sub(1))) } else { format!("T{t} {{ v: {v} }}") }
            }
        }
    }

    /// A number that a value of the type `t` comes to.
    fn number(&self, rng: &mut Rng, t: usize, of: &str) -> String {
        let shown = if t == 2 { !self.types.contains(&Field::Fn) && self.has("Show.T0") } else { self.has(&format!("Show.T{t}")) };
        match self.types[t] {
            _ if shown && rng.below(3) == 0 => format!("Text.length(Show.show({of}))"),
            Field::Int => format!("{of}.v + 1"),
            Field::Text => format!("Text.length({of}.v)"),
            Field::Fn => format!("{of}.v(1)"),
        }
    }

    /// The text of a definition that fits all the others as they are now.
    fn text(&self, rng: &mut Rng, name: &str) -> String {
        if let Some(t) = name.strip_prefix('T') {
            return self.type_(t.parse().unwrap());
        }
        if let Some((takes, gives)) = self.functions.get(name) {
            let read = rng.below(TYPES);
            let r = self.value(rng, read, Some(*takes), 2);
            let (n, x, y) = (self.number(rng, read, "r"), self.value(rng, *gives, Some(*takes), 2), self.value(rng, *gives, Some(*takes), 1));
            return format!("fn {name}(t: T{takes}): T{gives} {{ let r = {r}; if {n} > 1 {{ {x} }} else {{ {y} }} }}");
        }
        match name {
            "Show.T0" | "Show.T1" => {
                let t = usize::from(name == "Show.T1");
                let alone = World { behind: ["Show.T0", "Show.T1"].map(str::to_string).into(), ..self.clone() };
                format!("impl Show<T{t}> {{ fn show(t: T{t}): Text {{ Int.toText({}) }} }}", alone.number(rng, t, "t"))
            }
            "rows" => "table rows: Table<Int, T1>".into(),
            "load" => "fn load(): Option<T1> / {Db<rows>} { Table.get(rows, 1) }".into(),
            "used" => format!("fn used(): Int / {{Db<rows>}} {{ match load() {{ Some(r) => {}, None => 0 }} }}", self.number(rng, 1, "r")),
            "ping" | "pong" => {
                let other = if name == "ping" { "pong" } else { "ping" };
                format!("fn {name}(n: Int): T2 {{ if n < 1 {{ {} }} else {{ {other}(n - 1) }} }}", self.value(rng, 2, None, 2))
            }
            _ => unreachable!("{name}"),
        }
    }
}

/// The definitions that each side of a merge changes.
const SIDES: [&[&str]; 2] = [&["T0", "Show.T0", "f0", "f1", "f2", "ping"], &["T1", "T2", "Show.T1", "f3", "f4", "f5", "pong", "rows", "load", "used"]];

/// Change some of the definitions called `names`, or take one away.
async fn change(cb: &mut Twice, branch: &str, w: &mut World, rng: &mut Rng, names: &[&str]) -> Option<EditResult> {
    let before = w.clone();
    let mut news: Vec<String> = vec![];
    let functions: Vec<&str> = names.iter().copied().filter(|n| n.starts_with('f')).collect();
    let mut req = request();
    match rng.below(8) {
        0 => {
            let name = rng.pick(&functions);
            w.texts.remove(name)?;
            req.deletes.push(name.to_string());
        }
        n => {
            for t in names.iter().filter(|n| n.starts_with('T')) {
                if rng.below(3) == 0 {
                    w.types[t[1..].parse::<usize>().unwrap()] = rng.pick(&[Field::Int, Field::Text, Field::Int, Field::Text, Field::Fn]);
                    news.push(t.to_string());
                }
            }
            for name in names.iter().filter(|n| !n.starts_with('T')) {
                if rng.below(if n < 4 { 12 } else { 5 }) == 0 {
                    news.push(name.to_string());
                }
            }
            // What is written together fits together.
            for name in &news {
                w.behind.remove(name);
                if name.starts_with('f') && (rng.below(4) == 0 || !w.functions.contains_key(name)) {
                    w.functions.insert(name.clone(), (rng.below(TYPES), rng.below(TYPES)));
                }
            }
            for name in &news {
                w.texts.insert(name.clone(), String::new());
            }
            for name in &news {
                let text = w.text(rng, name);
                w.texts.insert(name.clone(), text);
            }
            req.source = Some(news.iter().map(|n| w.texts[n].clone() + "\n").collect());
        }
    }
    let r = cb.edit(branch, &req).await;
    match r {
        Ok(r) => Some(r),
        Err(_) => {
            *w = before;
            None
        }
    }
}

/// The definitions that were written with a name which holds something else by now, or is gone.
fn behind(n: &NsMap) -> BTreeSet<String> {
    let older = |(h, c): (&String, &Called)| c.names().iter().any(|w| n.get(w) != Some(h));
    n.written().iter().filter(|(_, kept)| kept.iter().any(older)).map(|(name, _)| name.clone()).collect()
}

/// What is behind can't be saved as it was written, not on its own nor with the rest that is. All
/// else is what saving its text gives.
pub(super) async fn nothing_fits(cb: &mut Codebase, branch: &str, w: &mut World, after: &str) {
    let n = ns_of(cb, branch).await;
    cb.load_ns(&n).await.unwrap();
    assert_eq!(n.keys().collect::<Vec<_>>(), w.texts.keys().collect::<Vec<_>>(), "{after}");
    for (name, kept) in n.written() {
        let naming = cb.naming(&n);
        let uses: Vec<String> = cb.refers(&naming, name, &n[name]).into_iter().map(|(h, _)| h).collect();
        assert!(kept.keys().all(|h| uses.contains(h)), "{after}: {name} keeps a name for what it doesn't use, {kept:?}");
    }
    w.behind = behind(&n);
    let all = |names: Vec<&String>| names.into_iter().map(|n| w.texts[n].clone() + "\n").collect::<String>();
    let src = all(n.keys().filter(|x| !w.behind.contains(*x)).collect());
    let r = cb.compute_edit(&n, &source(&src)).await.unwrap_or_else(|e| panic!("{after}, {:?} behind\n{src}\n{}", w.behind, e.to_json()));
    // Of some that were hashed together and don't refer to each other any more, one may get a hash
    // of its own. It is the same code.
    let mut same = r.todos.iter().all(|t| w.behind.contains(&t.name)) && behind(&r.ns) == w.behind;
    for name in r.ops.iter().flat_map(|o| o.names()) {
        same &= cb.view(&n, name).await.unwrap() == cb.view(&r.ns, name).await.unwrap();
    }
    let again = cb.compute_edit(&r.ns, &source(&src)).await.unwrap();
    assert!(same && again.ops.is_empty(), "{after}, {:?} behind\n{src}\n{:?}\n{:?}\n{:#?}\nagain {:?}", w.behind, r.ops, r.todos, n.written(), again.ops);
    let mut some: Vec<Vec<&String>> = w.behind.iter().map(|n| vec![n]).collect();
    some.push(w.behind.iter().collect());
    for names in some.into_iter().filter(|names| !names.is_empty()) {
        let src = all(names.clone());
        let Ok(r) = cb.compute_edit(&n, &source(&src)).await else { continue };
        // It is what its text gives, but for the type of something it calls, or it can only go on by
        // another impl.
        let naming = cb.naming(&r.ns);
        let goes_by = |name: &String| {
            let refers = cb.refers(&naming, name, &r.ns[name]);
            n.written()[name].values().flat_map(Called::names).all(|w| refers.iter().any(|(_, names)| names.contains(&Some(w.as_str()))))
        };
        // Or another one that is behind would be so on more than now, which it isn't for good.
        let moved: BTreeSet<&String> = n.iter().filter(|(x, h)| r.ns.get(*x) != Some(h)).map(|(_, h)| h).collect();
        let on_moved = |of: &NsMap, naming: &Naming, x: &String| cb.refers(naming, x, &of[x]).iter().any(|(h, _)| moved.contains(h));
        let for_good = |x: &String| n.written()[x].values().any(|kept| kept.names().iter().all(|w| !n.contains_key(w)));
        let leaves = |x: &String| !names.contains(&x) && !for_good(x) && on_moved(&n, &cb.naming(&n), x) && on_moved(&r.ns, &naming, x);
        if r.ops.is_empty() || !names.iter().all(|n| goes_by(n)) || w.behind.iter().any(leaves) {
            continue;
        }
        let old: Vec<_> = {
            let naming = cb.naming(&n);
            w.behind.iter().map(|x| (x.clone(), cb.uses_old(&naming, x))).collect()
        };
        let texts: Vec<String> = w.texts.values().cloned().collect();
        assert!(
            r.todos.iter().any(|t| !w.behind.contains(&t.name)),
            "{after}\n{old:#?}\n{}\nbehind: {:?}\n{src}fits, {:?}\n{:?}\nkept {:#?}",
            texts.join("\n"),
            w.behind,
            r.ops,
            r.unchanged,
            n.written()
        );
    }
}

/// The same codebase twice: with all of it loaded, and with each change made by a process of its own,
/// which loads only what it needs.
pub(super) struct Twice {
    pub(super) whole: Codebase,
    store: Arc<dyn ObjectStore>,
    index: PathBuf,
}

impl Twice {
    pub(super) async fn new(index: PathBuf) -> Twice {
        let store: Arc<dyn ObjectStore> = Arc::new(MemoryStore::new());
        let twice = Twice { whole: fresh().await, store, index };
        twice.partly().init().await.unwrap();
        twice
    }

    fn partly(&self) -> Codebase {
        let mut cb = Codebase::new(self.store.clone());
        cb.clock = crate::ticking;
        cb.set_index_dir(Some(self.index.clone()));
        cb
    }

    pub(super) async fn fork(&mut self, from: &str, to: &str) {
        self.whole.fork(from, to).await.unwrap();
        self.partly().fork(from, to).await.unwrap();
    }

    pub(super) async fn edit(&mut self, branch: &str, req: &EditRequest) -> CbResult<EditResult> {
        let r = self.whole.edit(branch, req).await;
        same(&r, &self.partly().edit(branch, req).await, req.source.as_deref().unwrap_or("a delete"));
        self.waits(branch, r.as_ref().map_or(&[], |r| &r.todos)).await;
        r
    }

    pub(super) async fn merge(&mut self, from: &str, into: &str) -> EditResult {
        let r = self.whole.merge(from, into, "agent:a").await;
        same(&r, &self.partly().merge(from, into, "agent:a").await, "a merge");
        self.waits(into, r.as_ref().map_or(&[], |r| &r.todos)).await;
        r.unwrap()
    }

    /// What these to-dos say has to follow first is on an older version itself, and whoever goes from
    /// one to the next comes to something to change. None is about two types that read the same.
    async fn waits(&mut self, branch: &str, todos: &[Todo]) {
        let n = ns_of(&mut self.whole, branch).await;
        let mut first: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for t in todos {
            let why = t.error.split("; it ").next().unwrap();
            let told: Vec<&str> = why.split('`').collect();
            assert!(!why.starts_with("mismatched types") || told.get(1) != told.get(3), "{}: {}", t.name, t.error);
            let why = why.split_once(" would not: ").map_or(why, |(_, why)| why);
            let Some(names) = why.strip_prefix("it uses ").and_then(|e| e.strip_suffix(" to follow first")) else { continue };
            let names: Vec<&str> = names.split('`').skip(1).step_by(2).collect();
            assert!(!names.is_empty() && names.iter().all(|w| *w != t.name && behind(&n).contains(*w)), "{}: {}\n{:#?}", t.name, t.error, n.written());
            first.insert(&t.name, names);
        }
        for t in todos {
            let mut on = vec![t.name.as_str()];
            let mut i = 0;
            while let Some(more) = on.get(i).and_then(|x| first.get(x)) {
                on.extend(more.iter().filter(|w| !on.contains(w)).copied().collect::<Vec<_>>());
                i += 1;
            }
            assert!(i < on.len(), "{}: each of these waits for another: {todos:#?}", t.name);
        }
    }
}

/// Did both do and say the same? Only who read the text of some code knows its lines.
#[track_caller]
fn same(a: &CbResult<EditResult>, b: &CbResult<EditResult>, what: &str) {
    let todo = |t: &Todo| {
        let (what, rest) = t.error.split_once(" (line ").unwrap_or((&t.error, ")"));
        format!("{}: {what}{}", t.name, rest.split_once(')').unwrap().1)
    };
    let told = |r: &CbResult<EditResult>| match r {
        Ok(r) => (r.result.clone(), r.ops.iter().map(PatchOp::line).collect(), r.todos.iter().map(todo).collect::<Vec<_>>()),
        Err(e) => (e.to_json().to_string(), vec![], vec![]),
    };
    assert_eq!(told(a), told(b), "loading all of it, or what it takes: {what}");
}

/// `BEHIND_SEED=9 BEHIND_COUNT=100` tries a hundred others.
#[tokio::test]
async fn whatever_comes_what_is_left_behind_does_not_fit() {
    let of = |v: &str, d: u64| std::env::var(v).map_or(d, |v| v.parse().unwrap());
    let (seed, count) = (of("BEHIND_SEED", 1), of("BEHIND_COUNT", 4));
    let dir = std::env::temp_dir().join(format!("shadow-behind-{}", std::process::id()));
    let (mut left, mut back) = (0, 0);
    for seed in seed..seed + count {
        let mut rng = Rng(seed.wrapping_mul(0xA24B_AED4_963E_E407));
        let mut cb = Twice::new(dir.join(seed.to_string())).await;
        let mut w = World { types: vec![Field::Int; TYPES], ..Default::default() };
        let names = SIDES.concat();
        for n in &names {
            if n.starts_with('f') {
                w.functions.insert(n.to_string(), (rng.below(TYPES), rng.below(TYPES)));
            }
            w.texts.insert(n.to_string(), String::new());
        }
        for n in &names {
            let text = w.text(&mut rng, n);
            w.texts.insert(n.to_string(), text);
        }
        let src: String = w.texts.values().map(|t| t.clone() + "\n").collect();
        cb.edit("main", &source(&src)).await.unwrap_or_else(|e| panic!("{src}\n{}", e.to_json()));
        for round in 0..12 {
            let after = format!("seed {seed}, round {round}");
            let was = w.behind.clone();
            if rng.below(3) > 0 {
                let r = change(&mut cb, "main", &mut w, &mut rng, &names).await;
                nothing_fits(&mut cb.whole, "main", &mut w, &format!("{after}: {:?}", r.map(|r| (r.ops, r.todos)))).await;
            } else {
                let side = format!("side{round}");
                cb.fork("main", &side).await;
                let mut there = w.clone();
                for _ in 0..1 + rng.below(3) {
                    change(&mut cb, "main", &mut w, &mut rng, SIDES[0]).await;
                    nothing_fits(&mut cb.whole, "main", &mut w, &format!("{after}, main")).await;
                    change(&mut cb, &side, &mut there, &mut rng, SIDES[1]).await;
                    nothing_fits(&mut cb.whole, &side, &mut there, &format!("{after}, {side}")).await;
                }
                // Each side has what it changed.
                w.types = vec![w.types[0], there.types[1], there.types[2]];
                for name in SIDES[1] {
                    w.texts.remove(*name);
                    w.functions.remove(*name);
                    w.texts.extend(there.texts.get_key_value(*name).map(|(n, t)| (n.clone(), t.clone())));
                    w.functions.extend(there.functions.get_key_value(*name).map(|(n, t)| (n.clone(), *t)));
                }
                let r = cb.merge(&side, "main").await;
                // Both have changed what refers to each other: here it is what this side has.
                let held: BTreeSet<String> = cb.whole.held("main").await.unwrap().into_iter().map(|h| h.name).collect();
                if !held.is_empty() {
                    let texts: String = held.iter().filter_map(|n| w.texts.get(n)).map(|t| t.clone() + "\n").collect();
                    let gone = held.into_iter().filter(|n| !w.texts.contains_key(n)).collect();
                    if cb.edit("main", &EditRequest { deletes: gone, ..source(&texts) }).await.is_err() || !cb.whole.held("main").await.unwrap().is_empty() {
                        break;
                    }
                }
                nothing_fits(&mut cb.whole, "main", &mut w, &format!("{after}, merged: {r:?}")).await;
            }
            left += w.behind.difference(&was).count();
            back += was.difference(&w.behind).count();
            if w.behind.is_empty() {
                replays(&mut cb.whole, "main").await;
            }
        }
        crate::batch::holds(&mut cb.whole, &format!("seed {seed}")).await;
    }
    let _ = std::fs::remove_dir_all(&dir);
    println!("{left} left behind, {back} back");
}
