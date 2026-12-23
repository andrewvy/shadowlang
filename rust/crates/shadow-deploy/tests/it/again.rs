//! Promoting what an environment serves already.

use crate::live::Live;
use shadow_deploy::env::{PromoteOptions, Promoted};
use shadow_deploy::look::Look;
use shadow_deploy::records::record_hash;

#[tokio::test]
async fn promoting_what_is_served_already_changes_nothing() {
    let mut live = Live::new(&[("GET /", "home")]).await;
    live.edit("fn home(): Text { \"hi\" }").await;
    let ns = live.envs.cb.ns_hash_of("main").await.unwrap();
    let promote = async |live: &mut Live, grant: &[&str]| -> Promoted {
        let opts = PromoteOptions { grant: grant.iter().map(|g| g.to_string()).collect(), ..Default::default() };
        live.envs.promote("live", &ns, "agent:b", opts).await.unwrap_or_else(|e| panic!("{}", e.to_json()))
    };
    let first = promote(&mut live, &[]).await;
    let (look, version) = (Look::default(), Look::default().version(&ns));
    assert!(first.changed());
    assert_eq!(first.did(&look), format!("✓ live is now {version}"));
    let again = promote(&mut live, &[]).await;
    assert_eq!(record_hash(&again.record), record_hash(&first.record));
    assert!(!again.changed());
    assert_eq!(again.did(&look), format!("live is on {version} already: nothing to promote"));

    // Something new to grant is a change, and so is a route that waits for the next promote.
    assert!(promote(&mut live, &["Clock"]).await.changed());
    assert!(!promote(&mut live, &["Clock"]).await.changed());
    let routes = ["GET /", "GET /too"].map(|r| (r.to_string(), "home".to_string()));
    live.envs.configure("live", Some(routes.into_iter().collect()), None, None, "agent:b", None).await.unwrap();
    assert!(promote(&mut live, &[]).await.changed());
    let last = promote(&mut live, &[]).await;
    assert!(!last.changed());

    // Servers read what a promote made from its evidence: without that, it is made again.
    live.envs.cb.store.delete(&format!("evidence/{}", last.record.evidence.unwrap())).await.unwrap();
    assert!(promote(&mut live, &[]).await.changed());
}
