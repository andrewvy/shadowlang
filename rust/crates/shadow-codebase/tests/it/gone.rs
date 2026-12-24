//! Branches that were deleted: only the name goes, and the branch comes back as it was.

use shadow_codebase::{Codebase, EditRequest, EditResult, GONE_REF};
use shadow_store::MemoryStore;
use std::sync::Arc;

async fn fresh() -> Codebase {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.clock = crate::ticking;
    cb.init().await.unwrap();
    save(&mut cb, "main", "fn greet(): Text { \"Hi\" }").await;
    cb
}

async fn save(cb: &mut Codebase, branch: &str, source: &str) -> EditResult {
    cb.edit(branch, &edit(source)).await.unwrap()
}

fn edit(source: &str) -> EditRequest {
    EditRequest { source: Some(source.into()), author: "human:ada".into(), ..Default::default() }
}

async fn delete(cb: &Codebase, branch: &str) -> bool {
    let (ptr, etag) = cb.get_branch(branch).await.unwrap().unwrap();
    cb.delete_branch(branch, (&ptr, &etag), "human:ada").await.unwrap()
}

/// All that a branch is: its pointer, and that of its docs.
async fn pointers(cb: &Codebase, branch: &str) -> Vec<String> {
    let (code, docs) = (cb.get_branch(branch).await.unwrap(), cb.docs_ptr(branch).await.unwrap());
    [code.map(|(p, _)| serde_json::to_string(&p)), docs.map(|(p, _)| serde_json::to_string(&p))].into_iter().flatten().map(Result::unwrap).collect()
}

#[tokio::test]
async fn a_deleted_branch_comes_back_as_it_was() {
    let mut cb = fresh().await;
    cb.fork("main", "agent/loud").await.unwrap();
    let loud = save(&mut cb, "agent/loud", "/// Says it loudly.\nfn greet(): Text { \"HI\" }").await;
    let was = pointers(&cb, "agent/loud").await;
    assert_eq!(was.len(), 2);

    assert!(delete(&cb, "agent/loud").await);
    assert_eq!(cb.branches().await.unwrap(), ["main"]);
    assert!(pointers(&cb, "agent/loud").await.is_empty());
    assert_eq!(cb.edit("agent/loud", &edit("fn more(): Int { 1 }")).await.unwrap_err().text, "no branch named 'agent/loud'");
    let gone = cb.gone("agent/loud").await.unwrap().unwrap();
    assert_eq!((gone.branch.as_str(), gone.by.as_str(), &gone.ptr.ns), ("agent/loud", "human:ada", &loud.result));

    let back = cb.restore_branch("agent/loud", "agent/loud").await.unwrap();
    assert_eq!(back.ns, loud.result);
    assert_eq!(pointers(&cb, "agent/loud").await, was);
    assert!(cb.gone("agent/loud").await.unwrap().is_none() && cb.all_gone().await.unwrap().is_empty());
    // It goes on where it was.
    save(&mut cb, "agent/loud", "fn more(): Int { 1 }").await;
    assert_eq!(cb.log("agent/loud", 10).await.unwrap().len(), cb.log("main", 10).await.unwrap().len() + 2);
    assert_eq!(cb.restore_branch("nope", "nope").await.unwrap_err().code, "missing");
}

#[tokio::test]
async fn the_last_of_several_with_one_name_comes_back() {
    let mut cb = fresh().await;
    for text in ["One", "Two"] {
        cb.fork("main", "idea").await.unwrap();
        save(&mut cb, "idea", &format!("fn greet(): Text {{ \"{text}\" }}")).await;
        assert!(delete(&cb, "idea").await);
    }
    cb.fork("main", "later").await.unwrap();
    assert!(delete(&cb, "later").await);
    let all = cb.all_gone().await.unwrap();
    assert_eq!(all.iter().map(|g| g.branch.as_str()).collect::<Vec<_>>(), ["later", "idea"]);

    // A new branch of that name stays as it is, and the older one comes back beside it.
    cb.fork("main", "idea").await.unwrap();
    let new = pointers(&cb, "idea").await;
    assert_eq!(cb.restore_branch("idea", "idea").await.unwrap_err().code, "exists");
    cb.restore_branch("idea", "idea-2").await.unwrap();
    assert_eq!(pointers(&cb, "idea").await, new);
    let ns = cb.get_ns(&cb.ns_hash_of("idea-2").await.unwrap()).await.unwrap();
    assert!(cb.view(&ns, "greet").await.unwrap().contains("Two"));
}

#[tokio::test]
async fn what_moved_on_is_not_deleted() {
    let mut cb = fresh().await;
    for n in [1, 2] {
        cb.fork("main", "busy").await.unwrap();
        let (ptr, etag) = cb.get_branch("busy").await.unwrap().unwrap();
        save(&mut cb, "busy", "fn more(): Int { 1 }").await;
        let was = pointers(&cb, "busy").await;
        assert!(!cb.delete_branch("busy", (&ptr, &etag), "human:ada").await.unwrap());
        assert_eq!(pointers(&cb, "busy").await, was);
        // What is known of an older one stays.
        assert_eq!(cb.all_gone().await.unwrap().len(), n - 1);
        assert!(delete(&cb, "busy").await);
    }
    assert_eq!(cb.gone("busy").await.unwrap().unwrap().ptr.seq, 1);
}

#[tokio::test]
async fn a_deletion_that_was_cut_off_leaves_no_branch() {
    let mut cb = fresh().await;
    let store = cb.store.clone();
    cb.fork("main", "half").await.unwrap();
    save(&mut cb, "half", "/// Half of it.\nfn half(): Int { 1 }").await;
    let etag = store.get("refs/ns/half").await.unwrap().unwrap().etag;
    // As it is after the first of a deletion's writes to the branch.
    store.put_if_match("refs/ns/half", r#"{"v":1,"gone":true}"#, Some(&etag)).await.unwrap().unwrap();
    assert!(cb.get_branch("half").await.unwrap().is_none());
    assert_eq!(cb.edit("half", &edit("fn more(): Int { 1 }")).await.unwrap_err().text, "no branch named 'half'");

    // The name is free, and what an older branch left of its docs isn't the new one's.
    cb.fork("main", "half").await.unwrap();
    assert_eq!(cb.ns_hash_of("half").await.unwrap(), cb.ns_hash_of("main").await.unwrap());
    assert_eq!(cb.doc_map("half").await.unwrap(), cb.doc_map("main").await.unwrap());
    assert_eq!(cb.fork("main", "half").await.unwrap_err().text, "branch 'half' already exists");
}

#[tokio::test]
async fn a_note_of_a_newer_form_is_said_to_be_one() {
    let cb = fresh().await;
    cb.store.put_if_absent(&format!("{GONE_REF}abc"), r#"{"v":2,"branch":"x"}"#).await.unwrap();
    let e = cb.all_gone().await.unwrap_err();
    assert_eq!(e.code, "newer", "{}", e.text);
}
