//! Merge requests whose branch and target both changed one definition, at different spots: the
//! merge keeps both changes, and nobody has to settle anything for it. Where a rule asks for
//! approvals, somebody has to have seen what it makes of them.

use crate::requests::{approve, edit, fresh, opening, person, root};
use async_trait::async_trait;
use serde_json::json;
use shadow_codebase::{Codebase, EditRequest, Held};
use shadow_core::StoredObject;
use shadow_deploy::requests::{self, View};
use shadow_deploy::{NS_MERGE, SoftwareSigner, Trust};
use shadow_store::ObjectStore;
use std::sync::{Arc, Mutex};

const WORDS: &str = "fn many(n: Int): Text { if n < 1 { \"none\" } else if n < 10 { \"some\" } else { \"lots\" } }\n";

/// A request by an agent that says "nothing", to a `main` that says "plenty" since.
async fn offered(cb: &mut Codebase) {
    edit(cb, "main", WORDS, "Words for numbers", "human:ada").await;
    cb.fork("main", "nothing").await.unwrap();
    edit(cb, "nothing", &WORDS.replace("none", "nothing"), "Say nothing", "agent:claude").await;
    requests::open(cb, &opening("nothing", "Say nothing"), "agent:claude", None).await.unwrap();
}

async fn plenty(cb: &mut Codebase) {
    edit(cb, "main", &WORDS.replace("lots", "plenty"), "Say plenty", "human:bo").await;
}

fn names(of: &[Held]) -> Vec<&str> {
    of.iter().map(|h| h.name.as_str()).collect()
}

fn intents(v: &View) -> Vec<&str> {
    v.changes.iter().map(|c| c.intent.as_str()).collect()
}

/// The words that `main` has now.
async fn on_main(cb: &mut Codebase) -> Vec<bool> {
    let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    let source = cb.view(&main, "many").await.unwrap();
    ["none", "nothing", "some", "lots", "plenty"].map(|word| source.contains(&format!("\"{word}\""))).to_vec()
}

async fn approved_by(cb: &mut Codebase, trust: &Trust, who: &SoftwareSigner, v: &View) {
    requests::submit_approval(cb.store.as_ref(), trust, &approve(who, v, NS_MERGE)).await.unwrap();
}

/// Who has approved it, as a review and as a list of requests say it, and what they haven't seen.
async fn stands(cb: &mut Codebase, trust: &Trust) -> (bool, Vec<String>, Vec<String>) {
    let v = requests::view(cb, Some(trust), 1).await.unwrap();
    let list = requests::list(cb.store.as_ref(), Some("open")).await.unwrap();
    assert_eq!(requests::approval_states(cb, Some(trust), &list).await.unwrap(), std::slice::from_ref(&v.approval));
    let a = v.approval.unwrap();
    assert_eq!(a.covered, v.mergeable, "{:?}", v.blocked);
    (a.covered, a.approved_by, a.unseen)
}

#[tokio::test]
async fn what_the_merge_makes_of_both_is_approved_by_someone_who_saw_it() {
    let ada = person("human:ada", 1);
    for when in ["agent", "always"] {
        let trust = root(&[&ada], json!({ "main": { "when": when, "min": 1, "notInitiator": false } }));
        let mut cb = fresh().await;
        offered(&mut cb).await;
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert!(!v.mergeable && v.both.is_empty());
        approved_by(&mut cb, &trust, &ada, &v).await;
        assert_eq!(stands(&mut cb, &trust).await, (true, vec!["human:ada".into()], vec![]));

        // It still brings that one change. But nobody has seen what the merge makes of the two.
        plenty(&mut cb).await;
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert_eq!((names(&v.both), names(&v.held), intents(&v)), (vec!["many"], vec![], vec!["Say nothing"]));
        assert_eq!(stands(&mut cb, &trust).await, (false, vec![], vec!["many".into()]));
        let why = "main changed many too since it was approved, and a person has to approve what the merge makes of both";
        assert_eq!(v.blocked.as_deref(), Some(why));
        let before = cb.ns_hash_of("main").await.unwrap();
        for who in ["agent:claude", "human:ada"] {
            let e = requests::merge(&mut cb, Some(&trust), 1, who).await.unwrap_err();
            assert_eq!((e.code.as_str(), e.message()), ("pending", format!("request #1 can't merge yet: {why}")));
        }
        assert_eq!(cb.ns_hash_of("main").await.unwrap(), before);

        // Whoever approves it reads the code that both changes give, and where it comes from.
        let shown = serde_json::to_string(&v.names).unwrap();
        assert!(shown.contains("plenty") && shown.contains("nothing") && !shown.contains("lots"), "{shown}");
        let screen = requests::review_text(&v);
        assert!(screen.contains("  ~ many  (main changed it too, and both changes are kept)\n"), "{screen}");
        approved_by(&mut cb, &trust, &ada, &v).await;
        assert_eq!(stands(&mut cb, &trust).await, (true, vec!["human:ada".into()], vec![]));

        // What it says stays the same while other code changes, also code that it calls.
        edit(&mut cb, "main", "fn dots(): Text { \"…\" }", "Dots", "human:bo").await;
        assert!(stands(&mut cb, &trust).await.0);
        // Not once main changes a third spot of it.
        edit(&mut cb, "main", &WORDS.replace("lots", "plenty").replace("some", "a few"), "Say a few", "human:bo").await;
        assert_eq!(stands(&mut cb, &trust).await, (false, vec![], vec!["many".into()]));
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        approved_by(&mut cb, &trust, &ada, &v).await;

        let (r, _) = requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap();
        let merged = r.merged.unwrap();
        assert_eq!((merged.approved_by, merged.changes), (vec!["human:ada".to_string()], vec![v.changes[0].id.clone()]));
        assert_eq!(on_main(&mut cb).await, [false, true, false, false, true]);
        let newest = cb.changes("main", 1).await.unwrap().changes.remove(0);
        assert_eq!((newest.intent.as_str(), newest.author.as_str()), ("Keep both changes to many", "agent:claude"));
        // Once merged its page shows the same.
        let shown = serde_json::to_string(&v.names).unwrap();
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert_eq!((serde_json::to_string(&v.names).unwrap(), v.both.len()), (shown, 0));
    }
}

/// A version that calls something else by the same names says the same.
#[tokio::test]
async fn an_approval_lasts_while_code_that_it_calls_changes() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    let calls = |a: &str, z: &str| {
        format!("fn few(): Text {{ \"some\" }}\nfn many(n: Int): Text {{ if n < 1 {{ \"{a}\" }} else if n < 10 {{ few() }} else {{ \"{z}\" }} }}\n")
    };
    edit(&mut cb, "main", &calls("none", "lots"), "Words for numbers", "human:ada").await;
    cb.fork("main", "nothing").await.unwrap();
    edit(&mut cb, "nothing", &calls("nothing", "lots"), "Say nothing", "agent:claude").await;
    requests::open(&mut cb, &opening("nothing", "Say nothing"), "agent:claude", None).await.unwrap();
    edit(&mut cb, "main", &calls("none", "plenty"), "Say plenty", "human:bo").await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    approved_by(&mut cb, &trust, &ada, &v).await;
    edit(&mut cb, "main", "fn few(): Text { \"a few\" }", "Say a few", "human:bo").await;
    let now = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((names(&now.both), now.mergeable), (vec!["many"], true), "{:?}", now.blocked);
    assert_ne!(now.result.as_ref().unwrap().2["many"], v.result.as_ref().unwrap().2["many"]);
    requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap();
}

/// One side changes it and the other gives it a new name: that is both changes as well.
#[tokio::test]
async fn a_new_name_beside_a_change_is_approved_by_someone_who_saw_it() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    for renames in ["amount", "main"] {
        let mut cb = fresh().await;
        edit(&mut cb, "main", WORDS, "Words for numbers", "human:ada").await;
        cb.fork("main", "amount").await.unwrap();
        for (branch, author) in [("amount", "agent:claude"), ("main", "human:bo")] {
            if branch == renames {
                let renames = vec![("many".to_string(), "amount".to_string())];
                cb.edit(branch, &EditRequest { renames, author: author.into(), intent: "Say amount".into(), ..Default::default() }).await.unwrap();
            } else {
                edit(&mut cb, branch, &WORDS.replace("lots", "plenty"), "Say plenty", author).await;
            }
            if branch == "amount" {
                requests::open(&mut cb, &opening("amount", "Amounts"), author, None).await.unwrap();
                let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
                approved_by(&mut cb, &trust, &ada, &v).await;
                assert!(stands(&mut cb, &trust).await.0);
            }
        }
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert_eq!((names(&v.both), names(&v.held)), (vec!["amount"], vec![]));
        assert_eq!(stands(&mut cb, &trust).await, (false, vec![], vec!["amount".into()]));
        let screen = requests::review_text(&v);
        let from = if renames == "amount" { "renamed from many; " } else { "" };
        assert!(screen.contains(&format!("  ~ amount  ({from}main changed it too, and both changes are kept)\n")), "{screen}");
        approved_by(&mut cb, &trust, &ada, &v).await;
        requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap();
        let main = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
        assert_eq!(main.keys().collect::<Vec<_>>(), ["amount"]);
        assert!(cb.view(&main, "amount").await.unwrap().contains("plenty"));
    }
}

#[tokio::test]
async fn of_two_people_each_has_to_have_seen_it() {
    let (ada, bo) = (person("human:ada", 1), person("human:bo", 2));
    let trust = root(&[&ada, &bo], json!({ "main": { "when": "agent", "min": 2, "notInitiator": false } }));
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    for who in [&ada, &bo] {
        approved_by(&mut cb, &trust, who, &v).await;
    }
    plenty(&mut cb).await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    approved_by(&mut cb, &trust, &bo, &v).await;
    assert_eq!(stands(&mut cb, &trust).await, (false, vec!["human:bo".into()], vec!["many".into()]));
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    let why = "main changed many too since it was approved, and 2 people have to approve what the merge makes of both (1 so far)";
    assert_eq!(v.blocked.as_deref(), Some(why));
    approved_by(&mut cb, &trust, &ada, &v).await;
    assert_eq!(stands(&mut cb, &trust).await, (true, vec!["human:ada".into(), "human:bo".into()], vec![]));
}

/// Where no rule asks for an approval, both changes are kept and that is all. But what the merge
/// writes is by whoever merges, and what an agent writes needs one: so a person merges it.
#[tokio::test]
async fn nobody_approves_it_where_nobody_has_to() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    for (merges, trust, may) in [("human:cy", Some(&trust), true), ("agent:claude", Some(&trust), false), ("agent:claude", None, true)] {
        let mut cb = fresh().await;
        edit(&mut cb, "main", WORDS, "Words for numbers", "human:ada").await;
        cb.fork("main", "nothing").await.unwrap();
        edit(&mut cb, "nothing", &WORDS.replace("none", "nothing"), "Say nothing", "human:cy").await;
        requests::open(&mut cb, &opening("nothing", "Say nothing"), "human:cy", None).await.unwrap();
        plenty(&mut cb).await;
        let v = requests::view(&mut cb, trust, 1).await.unwrap();
        assert_eq!((names(&v.both), v.approval.is_none(), v.mergeable), (vec!["many"], true, true));
        assert_eq!(v.for_person, if trust.is_some() { vec!["many"] } else { vec![] });
        if !may {
            let before = cb.ns_hash_of("main").await.unwrap();
            let e = requests::merge(&mut cb, trust, 1, merges).await.unwrap_err();
            let why = "request #1 can't merge yet: main changed many too, so a person has to look at what the merge makes of both";
            assert_eq!((e.code.as_str(), e.message(), &e.detail["unseen"]), ("pending", why.to_string(), &json!(["many"])));
            assert_eq!(e.help[0].message, "a person can merge it: `shadow request merge 1`");
            assert_eq!(cb.ns_hash_of("main").await.unwrap(), before);
        }
        requests::merge(&mut cb, trust, 1, if may { merges } else { "human:ada" }).await.unwrap();
        assert_eq!(on_main(&mut cb).await, [false, true, true, false, true]);
    }
}

/// What only has people's changes, and puts nothing together, any agent may merge.
#[tokio::test]
async fn an_agent_merges_what_people_wrote() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    edit(&mut cb, "main", WORDS, "Words for numbers", "human:ada").await;
    cb.fork("main", "nothing").await.unwrap();
    edit(&mut cb, "nothing", &WORDS.replace("none", "nothing"), "Say nothing", "human:cy").await;
    requests::open(&mut cb, &opening("nothing", "Say nothing"), "human:cy", None).await.unwrap();
    edit(&mut cb, "main", "fn dots(): Text { \"…\" }", "Dots", "human:bo").await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((v.both.len(), v.for_person.len()), (0, 0));
    requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap();
    assert_eq!(on_main(&mut cb).await, [false, true, true, true, false]);
}

/// A store in which somebody else moves `main` just before the next one who does.
struct Meanwhile {
    inner: Arc<dyn ObjectStore>,
    main: Mutex<Option<String>>,
}

#[async_trait]
impl ObjectStore for Meanwhile {
    async fn get(&self, key: &str) -> shadow_store::Result<Option<StoredObject>> {
        self.inner.get(key).await
    }
    async fn put_if_absent(&self, key: &str, body: &str) -> shadow_store::Result<bool> {
        self.inner.put_if_absent(key, body).await
    }
    async fn put_if_match(&self, key: &str, body: &str, etag: Option<&str>) -> shadow_store::Result<Option<String>> {
        if key == "refs/ns/main"
            && let Some(theirs) = { self.main.lock().unwrap().take() }
        {
            self.inner.put_if_match(key, &theirs, etag).await?;
        }
        self.inner.put_if_match(key, body, etag).await
    }
    async fn list(&self, prefix: &str) -> shadow_store::Result<Vec<String>> {
        self.inner.list(prefix).await
    }
}

/// What a merge does is looked at again when its target moves on in that moment.
#[tokio::test]
async fn main_changes_another_spot_while_it_is_merged() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    approved_by(&mut cb, &trust, &ada, &v).await;
    let was = cb.store.get("refs/ns/main").await.unwrap().unwrap();
    plenty(&mut cb).await;
    let is = cb.store.get("refs/ns/main").await.unwrap().unwrap();
    cb.store.put_if_match("refs/ns/main", &was.body, Some(&is.etag)).await.unwrap().unwrap();

    let store = Arc::new(Meanwhile { inner: cb.store.clone(), main: Mutex::new(Some(is.body.clone())) });
    let mut cb = Codebase::new(store);
    let e = requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap_err();
    assert_eq!(e.code, "pending", "{e}");
    assert_eq!(cb.store.get("refs/ns/main").await.unwrap().unwrap().body, is.body, "only what they did");
    assert_eq!(on_main(&mut cb).await, [true, false, true, false, true]);
}

/// What an agent brings to its own branch is offered with the rest, and an approval of what the
/// merge would make of them doesn't cover it.
#[tokio::test]
async fn what_a_branch_puts_together_itself_is_part_of_what_it_offers() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    offered(&mut cb).await;
    plenty(&mut cb).await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    approved_by(&mut cb, &trust, &ada, &v).await;
    let merged = cb.merge("main", "nothing", "agent:claude").await.unwrap();
    assert_eq!((names(&merged.both), merged.todos.len()), (vec!["many"], 0));
    // Until it is revised, it offers what was approved.
    assert!(requests::view(&mut cb, Some(&trust), 1).await.unwrap().mergeable);
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((intents(&v), v.both.len()), (vec!["Say nothing", "Keep both changes to many"], 0));
    assert_eq!((v.mergeable, v.approval.as_ref().map(|a| a.covered)), (false, Some(false)));
    approved_by(&mut cb, &trust, &ada, &v).await;
    requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap();
    assert_eq!(on_main(&mut cb).await, [false, true, true, false, true]);
}
