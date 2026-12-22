//! A change of version says which definitions it lets look inside an opaque type.

use crate::live::Live;
use shadow_deploy::env::{Environments, PromoteOptions};
use shadow_deploy::records::{EnvRecord, Evidence, Inside};
use shadow_deploy::review::format_evidence;

/// The evidence a record was made with.
async fn evidence(envs: &Environments, r: &EnvRecord) -> Evidence {
    let body = envs.cb.store.get(&format!("evidence/{}", r.evidence.as_ref().unwrap())).await.unwrap().unwrap().body;
    serde_json::from_str(&body).unwrap()
}

fn inside(e: &Evidence) -> Vec<String> {
    e.inside.iter().map(|x| format!("{}: {}", x.ty, x.by.join(", "))).collect()
}

const EMAIL: &str = "fn email.make(raw: Text): Email { Email { raw: raw } }
fn email.show(e: Email): Text { e.raw }
fn hello(): Text { email.show(email.make(\"a@b.c\")) }
";

#[tokio::test]
async fn a_change_of_version_says_who_it_lets_look_inside() {
    let mut live = Live::new(&[("GET /", "hello")]).await;
    live.edit(&format!("opaque type Email = {{ raw: Text }} for email.make, email.show\n{EMAIL}")).await;
    let first = live.promote().await;
    assert!(first.inside.is_empty(), "there was no version to compare with");

    // Two are let in; no route runs one of them. A type that is new lets in whom it likes.
    live.edit(
        "opaque type Email = { raw: Text } for email.make, email.show, email.host, email.spare
fn email.host(e: Email): Text { Text.trim(e.raw) }
fn email.spare(e: Email): Text { Text.upper(e.raw) }
opaque type Id = { n: Int } for next
fn next(): Id { Id { n: 1 } }
fn hello(): Text { let _ = next(); email.host(email.make(\"a@b.c\")) }",
    )
    .await;
    let e = live.promote().await;
    assert_eq!(e.inside, [Inside { ty: "Email".into(), by: vec!["email.host".into()] }]);
    assert!(format_evidence(&e).contains("\n  email.host may now look inside the opaque type Email"), "{}", format_evidence(&e));

    // Under other names, they are who could before.
    live.rename(&[("email.host", "email.domain"), ("Email", "Mail")]).await;
    assert_eq!(inside(&live.promote().await), [""; 0]);
    // Nobody newly may in the version before; going forward again lets the second one in again.
    let to = first.to.clone();
    let r = live.envs.rollback("live", Some(&to), "agent:a", None).await.unwrap();
    assert_eq!(inside(&evidence(&live.envs, &r).await), [""; 0]);
    let ns = live.envs.forward_version("live", None).await.unwrap();
    let e = live.envs.promote("live", &ns, "agent:a", PromoteOptions::default()).await.unwrap().evidence;
    assert_eq!(inside(&e), ["Mail: email.domain"]);
    // A rollback can let someone in too, whom the version served now does not.
    live.edit("opaque type Mail = { raw: Text } for email.make\nfn email.domain(m: Mail): Text { \"hidden\" }\nfn email.show(m: Mail): Text { \"hidden\" }\nfn email.spare(m: Mail): Text { \"hidden\" }").await;
    assert_eq!(inside(&live.promote().await), [""; 0]);
    let r = live.envs.rollback("live", None, "agent:a", None).await.unwrap();
    assert_eq!(inside(&evidence(&live.envs, &r).await), ["Mail: email.domain"]);
}
