//! An edit that reads the namespace index and loads only what it reaches must do exactly what
//! an edit that loads the whole namespace does. The same edits run both ways, each partial one
//! in a fresh codebase (as each `shadow edit` is a new process), and every result must match.

use serde_json::Value;
use shadow_codebase::{Codebase, EditRequest, NsMap, PatchOp};
use shadow_store::{MemoryStore, ObjectStore};
use std::path::PathBuf;
use std::sync::Arc;

struct Side {
    store: Arc<MemoryStore>,
    index: Option<PathBuf>,
}

impl Side {
    async fn new(index: Option<PathBuf>) -> Side {
        let store = Arc::new(MemoryStore::new());
        Codebase::new(store.clone()).init().await.unwrap();
        Side { store, index }
    }

    fn codebase(&self) -> Codebase {
        let store: Arc<dyn ObjectStore> = self.store.clone();
        let mut cb = Codebase::new(store);
        cb.set_index_dir(self.index.clone());
        cb
    }

    /// One edit, in a fresh codebase: the ops it made, or its error.
    async fn edit(&self, req: &EditRequest) -> Result<(Vec<PatchOp>, Vec<String>, NsMap), String> {
        let mut cb = self.codebase();
        match cb.edit("main", req).await {
            Ok(r) => {
                let ns = cb.get_ns(&r.result).await.unwrap();
                Ok((r.ops, r.todos.into_iter().map(|t| format!("{} {}", t.name, t.error)).collect(), ns))
            }
            Err(e) => {
                let users = e.detail.get("dependents").and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_str);
                Err(std::iter::once(e.message()).chain(users.map(str::to_string)).collect::<Vec<_>>().join("; "))
            }
        }
    }

    /// All that is said of an edit that is refused, in a fresh codebase.
    async fn refused(&self, req: &EditRequest) -> Value {
        self.codebase().edit("main", req).await.expect_err("the edit is refused").to_json()
    }
}

fn source(src: &str) -> EditRequest {
    EditRequest { source: Some(src.into()), author: "agent:a".into(), intent: "edit".into(), ..Default::default() }
}

#[tokio::test]
async fn partial_edits_match_whole_namespace_edits() {
    let dir = std::env::temp_dir().join(format!("shadow-nsindex-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let full = Side::new(None).await;
    let partial = Side::new(Some(dir.clone())).await;

    let steps: Vec<EditRequest> = vec![
        source(
            "type Shape = Circle | Square\n\
             type Planet = { name: Text, moons: Int }\n\
             trait Describe<a> {\n  fn describe(x: a): Text\n}\n\
             impl Describe<Planet> {\n  fn describe(p: Planet): Text { p.name }\n}\n\
             fn leaf(n: Int): Int { n + 1 }\n\
             /// Doubles [twice.n], a [Shape] count.\n\
             fn twice(n: Int): Int { leaf(n) * 2 }\n\
             fn top(): Int { twice(3) }\n\
             fn shapeName(s: Shape): Text {\n  match s {\n    Circle => \"circle\",\n    Square => \"square\",\n  }\n}\n\
             fn math.half(n: Int): Int { n / 2 }\n\
             fn say(p: Planet): Text { Describe.describe(p) }\n\
             fn f(x: Int): Int { if x > 0 { g(x - 1) } else { 0 } }\n\
             fn g(x: Int): Int { if x > 0 { f(x - 1) } else { 1 } }\n\
             fn callsF(): Int { f(3) }\n\
             test topIsEight { top() == 8 }\n",
        ),
        // The same file again: nothing moves.
        source("fn leaf(n: Int): Int { n + 1 }\nfn twice(n: Int): Int { leaf(n) * 2 }\n"),
        // A leaf changes: its callers, and theirs, move.
        source("fn leaf(n: Int): Int { n + 2 }\n"),
        // One member of a cycle changes, alone: the other member comes along.
        source("fn f(x: Int): Int { if x > 0 { g(x - 2) } else { 0 } }\n"),
        // A type changes: what uses it moves.
        source("type Shape = Circle | Square | Triangle\n"),
        // An impl changes: callers that picked it move.
        source("impl Describe<Planet> {\n  fn describe(p: Planet): Text { p.name ++ \"!\" }\n}\n"),
        // A use line.
        source("use math.{half}\nfn quad(n: Int): Int { half(half(n)) }\n"),
        EditRequest { renames: vec![("top".into(), "topmost".into())], author: "agent:a".into(), intent: "rename".into(), ..Default::default() },
        // Still used: refused, with the same message.
        EditRequest { deletes: vec!["leaf".into()], author: "agent:a".into(), intent: "delete".into(), ..Default::default() },
        EditRequest { deletes: vec!["quad".into()], author: "agent:a".into(), intent: "delete".into(), ..Default::default() },
        // A caller that no longer checks becomes a to-do.
        source("fn leaf(n: Int): Text { \"no\" }\n"),
    ];
    for (i, req) in steps.iter().enumerate() {
        let a = full.edit(req).await;
        let b = partial.edit(req).await;
        assert_eq!(a, b, "step {i} differs");
    }
    // The partial side kept indexes, and its edits read them (no full load after the first).
    assert!(std::fs::read_dir(&dir).map(|d| d.count()).unwrap_or(0) > 0, "no namespace index was written");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is said of a mistake names definitions that the edit has no need of, and loads.
#[tokio::test]
async fn what_partial_edits_say_matches_whole_ones() {
    let dir = std::env::temp_dir().join(format!("shadow-nsindex-errors-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let full = Side::new(None).await;
    let partial = Side::new(Some(dir.clone())).await;
    let app = source(
        "type Cart = { items: List<Int> }\n\
         type State = Open | Closed\n\
         fn Cart.total(c: Cart): Int { List.length(c.items) }\n\
         fn put(c: Cart, items: List<Int>, all: Bool): Cart { if all { Cart { items } } else { c } }\n\
         fn cartOf(items: List<Int>): Cart { Cart { items } }\n",
    );
    for side in [&full, &partial] {
        side.edit(&app).await.unwrap();
        side.edit(&source("fn other(): Int { 1 }\n")).await.unwrap();
    }
    let mistakes = [
        // Words of the answer, which come from what isn't loaded.
        ("fn f(c: Cart): Int { c.total() }", "call `Cart.total` with it"),
        ("fn f(c: Cart): Int { c.totl() }", "Cart.total"),
        ("fn f(): Cart { cartOff([1]) }", "`cartOf`"),
        ("fn f(c: Cart): Cart { put(c, [1]) }", "`fn(Cart, List<Int>, Bool) -> Cart`"),
        ("fn f(c: Cart): Cart { put([1], c, true) }", "`put` has type `fn(Cart, List<Int>, Bool) -> Cart`"),
        ("fn f(): Cart { Cart([1]) }", "Cart { items: .. }"),
        ("fn f(s: State): Bool { s == \"open\" }", "write `Open`"),
        ("fn f(c: Cart): Text { c }", "expected"),
        ("fn f(c: Crt): Int { 1 }", "`Cart`"),
    ];
    for (written, words) in mistakes {
        let (a, b) = (full.refused(&source(written)).await, partial.refused(&source(written)).await);
        assert_eq!(a, b, "{written}");
        assert!(a.to_string().contains(words), "{written}\n{a:#}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is said of one name, by a codebase that loads what that takes, is what one says of it that
/// has all of the namespace.
#[tokio::test]
async fn one_name_reads_alone_as_it_does_with_the_others() {
    let dir = std::env::temp_dir().join(format!("shadow-nsindex-one-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let own = "type Shape = Circle | Square\n\
         /// Has [Planet.moons] of them.\n\
         pub type Planet = { name: Text, moons: Int }\n\
         trait Describe<a> {\n  fn describe(x: a): Text\n}\n\
         impl Describe<Planet> {\n  fn describe(p: Planet): Text { p.name }\n}\n\
         fn leaf(n: Int): Int { n + 1 }\n\
         /// Doubles [twice.n], a [Shape] count.\n\
         fn twice(n: Int): Int { leaf(n) * 2 }\n\
         fn top(): Int { twice(3) }\n\
         fn say(p: Planet): Text { Describe.describe(p) }\n\
         fn f(x: Int): Int { if x > 0 { g(x - 1) } else { 0 } }\n\
         fn g(x: Int): Int { if x > 0 { f(x - 1) } else { 1 } }\n\
         fn callsF(): Int { f(3) }\n\
         test topIsEight { top() == 8 }\n\
         fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: Json.from([[\"references\"], Field.path(f)]), tables: [Table.ref(t)] } }\n\
         type Customer = { name: Text }\n\
         type Invoice = { number: Text, customer: Int }\n\
         table customers: Table<Int, Customer>\n\
         #[points(.customer, customers)]\n\
         table invoices: Table<Int, Invoice>\n\
         fn invoiceCount(): Int / {Db<invoices>} { Table.count(invoices) }\n";
    let program = [
        own,
        // Its caller is a to-do, and stays on the one from before.
        "fn leaf(n: Int): Text { \"no\" }\n",
        "type Shape = Circle | Square | Triangle\nfn g(x: Int): Int { if x > 0 { f(x - 2) } else { 1 } }\n",
    ];
    let chat = [include_str!("../../../../../examples/chat/chat.shd")];
    for steps in [&program[..], &chat[..]] {
        let side = Side::new(Some(dir.clone())).await;
        let mut older = vec![];
        for step in steps {
            let (ops, ..) = side.edit(&source(step)).await.unwrap();
            older.extend(ops.into_iter().filter_map(|op| match op {
                PatchOp::Replace { from, .. } | PatchOp::Propagate { from, .. } => Some(from),
                _ => None,
            }));
        }
        let mut all = Codebase::new(side.store.clone());
        let hash = all.ns_hash_of("main").await.unwrap();
        let (ns, docs) = (all.get_ns(&hash).await.unwrap(), all.doc_map("main").await.unwrap());
        all.load_ns(&ns).await.unwrap();
        let names: Vec<String> = ns.keys().cloned().chain(older).chain(["nothing".to_string()]).collect();
        let mut fewest = usize::MAX;
        for name in &names {
            let mut alone = side.codebase();
            alone.load_to_read(&hash, &ns, std::slice::from_ref(name)).await.unwrap();
            let mut said = vec![];
            for cb in [&mut alone, &mut all] {
                let told = [
                    cb.view_with_docs(&ns, &docs, name).await,
                    cb.signature(&ns, name).await,
                    cb.deps(&ns, name).await.map(|d| d.join(" ")),
                    cb.callers(&ns, name).await.map(|c| c.join(" ")),
                ];
                said.push(told.map(|r| r.map_err(|e| e.to_json().to_string())));
            }
            assert_eq!(said[0], said[1], "{name}");
            fewest = fewest.min(alone.cached());
            let mut alone = side.codebase();
            alone.load_to_read(&hash, &ns, std::slice::from_ref(name)).await.unwrap();
            let said = [alone.context_pack(&ns, name, 4000).await, all.context_pack(&ns, name, 4000).await].map(|r| r.map_err(|e| e.to_json().to_string()));
            assert_eq!(said[0], said[1], "{name}");
        }
        assert!(fewest < all.cached(), "{fewest} of {} definitions were loaded", all.cached());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// The rules of a table are code, and name other tables by the names they were made with.
#[tokio::test]
async fn partial_edits_of_rules_match_whole_ones() {
    let dir = std::env::temp_dir().join(format!("shadow-nsindex-rules-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let full = Side::new(None).await;
    let partial = Side::new(Some(dir.clone())).await;
    let change = |deletes: &[&str], renames: &[(&str, &str)]| EditRequest {
        source: None,
        deletes: deletes.iter().map(|n| n.to_string()).collect(),
        renames: renames.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect(),
        ..source("")
    };
    let steps = [
        source(
            "fn plan(name: Text, path: List<Text>): Json { Json.from([[name], path]) }\n\
             fn unique<k, r, a: Eq>(f: Field<r, a>): TableRule<k, r> { TableRule { plan: plan(\"unique\", Field.path(f)), tables: [] } }\n\
             fn points<k, r, l, o, e>(f: Field<r, l>, t: Table<l, o, {e}>): TableRule<k, r> { TableRule { plan: plan(\"references\", Field.path(f)), tables: [Table.ref(t)] } }\n\
             type Customer = { name: Text }\n\
             type Invoice = { number: Text, customer: Int }\n\
             table customers: Table<Int, Customer>\n\
             #[unique(.number), points(.customer, customers)]\n\
             table invoices: Table<Int, Invoice>\n\
             fn invoiceCount(): Int / {Db<invoices>} { Table.count(invoices) }\n\
             fn customerCount(): Int / {Db<customers>} { Table.count(customers) }\n\
             fn other(): Int { 1 }\n",
        ),
        // Nothing moves, then only what has nothing to do with it.
        source("#[unique(.number), points(.customer, customers)]\ntable invoices: Table<Int, Invoice>\n"),
        source("fn other(): Int { 2 }\n"),
        // A function that the rules call, through another: the table moves, and what uses it.
        source("fn plan(name: Text, path: List<Text>): Json { Json.from([path, [name]]) }\n"),
        // That, and code that uses the table.
        source(
            "fn plan(name: Text, path: List<Text>): Json { Json.from([[name], path, [name]]) }\n\
             fn invoiceCount(): Int / {Db<invoices>} { Table.count(invoices) + 1 }\n",
        ),
        // A table that is pointed at: its own users move, the table that points at it stays.
        source("type Customer = { name: Text, city: Option<Text> }\n"),
        change(&[], &[("customers", "people")]),
        source("fn invoiceRows(): List<Invoice> / {Db<invoices>} { Table.rows(invoices) }\n"),
        change(&[], &[("unique", "once"), ("Invoice", "Bill")]),
        // Its keys can't change, and it can't go.
        source("table people: Table<Text, Customer>\n"),
        change(&["people"], &[]),
        change(&["plan"], &[]),
        // A rule that no longer fits stays behind as a to-do.
        source("fn once<k, r>(f: Field<r, Int>): TableRule<k, r> { TableRule { plan: plan(\"unique\", Field.path(f)), tables: [] } }\n"),
        source("table invoices: Table<Int, Bill>\n"),
        change(&["people", "customerCount"], &[]),
    ];
    let mut same = vec![];
    for (i, req) in steps.iter().enumerate() {
        let (a, b) = (full.edit(req).await, partial.edit(req).await);
        assert_eq!(a, b, "step {i} differs");
        same.push(match a {
            Ok((ops, todos, _)) => format!("{} moved, {} to do", ops.len(), todos.len()),
            Err(e) => e.lines().next().unwrap_or_default().to_string(),
        });
    }
    let refused = "is still used, so nothing was deleted";
    assert_eq!(
        same,
        [
            "10 moved, 0 to do",
            "0 moved, 0 to do",
            "1 moved, 0 to do",
            "5 moved, 0 to do",
            "5 moved, 0 to do",
            "3 moved, 0 to do",
            "1 moved, 0 to do",
            "1 moved, 0 to do",
            "2 moved, 0 to do",
            "a rule of the table `invoices` names `people`, and does not fit its new type (line 1, col 1)",
            &format!("`people` {refused}; customerCount uses `people`; invoices uses `people`"),
            &format!("`plan` {refused}; once uses `plan`; points uses `plan`"),
            "1 moved, 1 to do",
            "3 moved, 0 to do",
            "2 moved, 0 to do",
        ]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where data has a label, the check follows the code: also into the impls that the checker picked
/// for what a definition calls. No name in the edit says that it needs those.
#[tokio::test]
async fn the_code_of_a_picked_impl_is_loaded() {
    let dir = std::env::temp_dir().join(format!("shadow-nsindex-picked-{}", std::process::id()));
    let full = Side::new(None).await;
    let partial = Side::new(Some(dir.clone())).await;
    let steps = [
        source(
            "type Planet = { name: Text, moons: Int }\n\
             type User = { name: Text @Personal, home: Planet }\n\
             trait Describe<a> {\n  fn describe(x: a): Text\n}\n\
             fn deep(t: Text): Text { t ++ \"!\" }\n\
             fn mark(t: Text): Text { deep(t) }\n\
             fn say<a: Describe>(x: a): Text { Describe.describe(x) }\n\
             impl Describe<Planet> {\n  fn describe(p: Planet): Text { mark(p.name) }\n}\n",
        ),
        source("fn about(p: Planet): Text { say(p) }\nfn card(u: User): Text @Personal { u.name ++ about(u.home) }\n"),
        // An impl of the edit's own, which goes on into stored code.
        source(
            "type Moon = { of: Text }\n\
             impl Describe<Moon> {\n  fn describe(m: Moon): Text { mark(m.of) }\n}\n\
             fn aboutMoon(m: Moon): Text { say(m) }\n\
             fn moonCard(u: User, m: Moon): Text @Personal { u.name ++ aboutMoon(m) }\n",
        ),
    ];
    for (i, req) in steps.iter().enumerate() {
        // This one first: what a check finds out about stored code is kept for the thread.
        let b = partial.edit(req).await;
        assert!(b.is_ok(), "step {i}: {b:?}");
        assert_eq!(full.edit(req).await, b, "step {i} differs");
    }
    let _ = std::fs::remove_dir_all(&dir);
}
