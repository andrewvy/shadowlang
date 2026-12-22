//! An edit that reads the namespace index and loads only what it reaches must do exactly what
//! an edit that loads the whole namespace does. The same edits run both ways, each partial one
//! in a fresh codebase (as each `shadow edit` is a new process), and every result must match.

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
            Err(e) => Err(e.message()),
        }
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
