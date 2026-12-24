//! Merge requests whose branch and target both changed one definition, at different spots: the
//! merge keeps both changes, and nobody has to settle or approve anything for it.

use crate::requests::{approve, edit, fresh, opening, person, root};
use serde_json::json;
use shadow_codebase::{Codebase, Held};
use shadow_deploy::NS_MERGE;
use shadow_deploy::requests::{self, View};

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

#[tokio::test]
async fn an_approval_lasts_while_main_changes_another_spot() {
    let ada = person("human:ada", 1);
    for when in ["agent", "always"] {
        let trust = root(&[&ada], json!({ "main": { "when": when, "min": 1, "notInitiator": false } }));
        let mut cb = fresh().await;
        offered(&mut cb).await;
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert!(!v.mergeable && v.both.is_empty());
        requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
        plenty(&mut cb).await;

        // The request brings what it did before. What the merge makes of the two is shown as code.
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert!(v.mergeable, "{when}: {:?}", v.blocked);
        assert_eq!((names(&v.both), names(&v.held), intents(&v)), (vec!["many"], vec![], vec!["Say nothing"]));
        let shown = serde_json::to_string(&v.names).unwrap();
        assert!(shown.contains("plenty") && shown.contains("nothing") && !shown.contains("lots"), "{shown}");

        let (r, _) = requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.unwrap();
        let merged = r.merged.unwrap();
        assert_eq!((merged.approved_by, merged.changes), (vec!["human:ada".to_string()], vec![v.changes[0].id.clone()]));
        assert_eq!(on_main(&mut cb).await, [false, true, true, false, true]);
        let newest = cb.changes("main", 1).await.unwrap().changes.remove(0);
        assert_eq!((newest.intent.as_str(), newest.author.as_str()), ("Keep both changes to many", "agent:claude"));
        // Once merged its page shows the same.
        let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
        assert_eq!((serde_json::to_string(&v.names).unwrap(), v.both.len()), (shown, 0));
    }
}

/// What an agent brings to its own branch is offered with the rest, and an approval from before
/// doesn't cover it.
#[tokio::test]
async fn what_a_branch_puts_together_itself_is_part_of_what_it_offers() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], shadow_deploy::default_branch_rules());
    let mut cb = fresh().await;
    offered(&mut cb).await;
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    plenty(&mut cb).await;
    let merged = cb.merge("main", "nothing", "agent:claude").await.unwrap();
    assert_eq!((names(&merged.both), merged.todos.len()), (vec!["many"], 0));
    // Until it is revised, it offers what was approved.
    assert!(requests::view(&mut cb, Some(&trust), 1).await.unwrap().mergeable);
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((intents(&v), v.both.len()), (vec!["Say nothing", "Keep both changes to many"], 0));
    assert_eq!((v.mergeable, v.approval.as_ref().map(|a| a.covered)), (false, Some(false)));
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    requests::merge(&mut cb, Some(&trust), 1, "human:ada").await.unwrap();
    assert_eq!(on_main(&mut cb).await, [false, true, true, false, true]);
}
