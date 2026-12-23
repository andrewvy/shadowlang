//! What a review says that code does with the program's data: a promotion by route, a merge request
//! by name.

use crate::live::Live;
use serde_json::json;
use shadow_codebase::Codebase;
use shadow_deploy::compare::{Comparison, Outline, Wrote, between};
use shadow_deploy::records::Evidence;
use shadow_deploy::review::{data_lines, data_news, format_evidence};

/// What each entry point does that the evidence tells of, and what of it is new.
fn said(e: &Evidence) -> Vec<String> {
    e.data.iter().map(|d| format!("{}: {}", d.route, data_news(&d.now, d.was.as_ref()).unwrap_or("nothing new".into()))).collect()
}

const APP: &str = r#"
type Member = { name: Text, email: Text @Personal }
type Note = { text: Text }
table members: Table<Text, Member>
table notes: Table<Text, Note>
table audits: Table<Text, Note>
origin mail = "https://mail.example"

fn caller(req: Request): Result<Member, HttpError> / {Db<members>} {
  match Table.get(members, "a") { Some(m) => Ok(m), None => Err(HttpError.unauthorized("who?")) }
}
fn logged<e>(req: Request, next: fn(Request) -> Response / {e}): Response / {Db<audits>, e} {
  Table.put(audits, Request.path(req), Note { text: "x" });
  next(req)
}
fn copy<e, f>(old: Table<Text, Note, {e}>, new: Table<Text, Note, {f}>): Int / {e, f} {
  List.length(List.map(Table.rows(old), fn(n: Note) => Table.put(new, n.text, n)))
}
fn welcome(name: Text): Unit / {Db<members>, Net<mail>} {
  match Table.get(members, name) { Some(m) => { let _ = Http.send(mail, Request.new("POST", "/" ++ m.email, "")); () }, None => () }
}

fn list(req: Request): Int / {Db<notes>} { Table.count(notes) }
fn backup(req: Request): Int / {Db<notes>, Db<audits>} { copy(notes, audits) }
fn join(req: Request): Text / {Jobs, Db<members>, Net<mail>} { Jobs.enqueue(welcome, "a"); "ok" }
fn me(m: Member, req: Request): Member { m }
fn about(req: Request): Text { "about" }
fn app(): Router {
  Router.all([
    Router.routes([Route.get("/list", list), Route.post("/join", join), Route.post("/backup", backup), Route.get("/about", about)]),
    Router.layer(Router.routes([Route.with(caller, Router.routes([Route.get("/me", me)]))]), logged)
  ])
}
"#;

#[tokio::test]
async fn evidence_says_what_each_new_or_changed_route_does_with_data() {
    let mut live = Live::new(&[("ROUTER", "app"), ("SCHEDULE night daily at 03:00 Europe/Paris", "nightly")]).await;
    live.edit(APP).await;
    live.edit("fn nightly(): Unit / {Db<audits>} { let _ = List.map(Table.keys(audits), fn(k: Text) => Table.delete(audits, k)); () }").await;
    let e = live.promote().await;
    assert_eq!(
        said(&e),
        [
            "SCHEDULE night daily at 03:00 Europe/Paris: reads audits; writes audits",
            "GET /list: reads notes",
            "POST /join: reads members; sends Member.email (personal) to https://mail.example",
            "POST /backup: reads notes; writes audits",
            "GET /me: reads members; writes audits; answers with Member.email (personal)",
        ]
    );
    let text = format_evidence(&e);
    assert!(text.contains("  effects GET /list: {Db<notes>}  (+Db<notes>)\n    reads notes\n"), "{text}");

    // Only what differs is told, and the table goes by what it is called now in both versions.
    live.rename(&[("notes", "posts")]).await;
    live.edit("fn list(req: Request): Int / {Db<posts>} { Table.delete(posts, \"a\"); Table.count(posts) }").await;
    let e = live.promote().await;
    assert_eq!(said(&e), ["GET /list: now writes posts"]);
    assert_eq!(json!(e.data), json!([{ "route": "GET /list", "reads": ["posts"], "writes": ["posts"], "was": { "reads": ["posts"] } }]));
    let text = format_evidence(&e);
    assert!(text.contains("  effects GET /list: {Db<notes> (the table `posts`)}\n    reads posts; writes +posts\n"), "{text}");
}

#[tokio::test]
async fn evidence_says_the_same_about_data_when_it_is_worked_out_again() {
    let mut live = Live::new(&[("ROUTER", "app")]).await;
    live.edit(APP).await;
    // Only the code of this one says what of a member is in its answer.
    live.edit(
        "fn card(m: Member, req: Request): Response @Personal { Response.text(200, m.email) }
fn app(): Router { Router.routes([Route.with(caller, Router.routes([Route.get(\"/card\", card)]))]) }",
    )
    .await;
    for _ in 0..3 {
        assert_eq!(said(&live.evidence("live").await), ["GET /card: reads members; answers with Member.email (personal)"]);
    }
}

#[tokio::test]
async fn evidence_says_what_the_code_calls_public_and_why() {
    let mut live = Live::new(&[("GET /key", "key"), ("GET /card", "card"), ("GET /mail", "mail")]).await;
    let src = r#"
type Member = { name: Text, email: Text @Personal, key: Text @Secret }
fn member(): Member { Member { name: "a", email: "a@b.c", key: "k" } }
fn key(req: Request): Text / {Declassify} { asPublic(member().key, "shown once") }
fn card(req: Request): Response / {Declassify} { asPublic(Response.json(200, member()), "its owner asks") }
fn mail(req: Request): Text @Personal { member().email }
"#;
    live.edit(src).await;
    let e = live.promote().await;
    assert_eq!(
        said(&e),
        [
            "GET /key: calls Member.key (secret) public (\"shown once\")",
            "GET /card: calls Member.key (secret), Member.email (personal) public (\"its owner asks\")",
            "GET /mail: answers with Member.email (personal)",
        ]
    );
    let told = json!([{ "label": "Secret", "what": "Member.key", "to": "public", "reason": "shown once" }]);
    assert_eq!(json!(e.data[0]), json!({ "route": "GET /key", "sends": told }));
}

/// What a merge request with this edit shows.
async fn request(live: &mut Live, source: &str) -> Outline {
    let from = live.envs.cb.ns_hash_of("main").await.unwrap();
    live.edit(source).await;
    let cb = &mut live.envs.cb;
    let to = cb.ns_hash_of("main").await.unwrap();
    outline(cb, &from, &to).await
}

/// What a merge request from one version to another one shows.
async fn outline(cb: &mut Codebase, from: &str, to: &str) -> Outline {
    let mut wrote = vec![];
    for (id, p) in between(cb, Some(from), to).await.unwrap() {
        wrote.push(Wrote::patch(cb, &id, &p).await);
    }
    let (before, after) = (cb.get_ns(from).await.unwrap(), cb.get_ns(to).await.unwrap());
    Comparison::new(cb, before, after, &wrote).await.outline(cb, 1000, None, None).await
}

fn entries(o: &Outline) -> Vec<String> {
    let said = |e: &shadow_deploy::compare::Entry| e.data.as_ref().and_then(|d| data_news(d, e.data_was.as_ref())).unwrap_or("nothing new".into());
    o.names.iter().map(|e| format!("{}: {}", e.name, said(e))).collect()
}

#[tokio::test]
async fn a_merge_request_says_which_functions_do_what_with_data() {
    let mut live = Live::new(&[]).await;
    live.edit(APP).await;
    // The route's code is as it was. `tidy` is what deletes, and `card` what shows an email.
    let o = request(
        &mut live,
        "fn tidy(n: Int): Unit / {Db<notes>} { if n > 0 { Table.delete(notes, \"a\"); again(n) } else { () } }
fn again(n: Int): Unit / {Db<notes>} { tidy(n - 1) }
fn count(): Int / {Db<notes>} { tidy(1); Table.count(notes) }
fn list(req: Request): Int / {Db<notes>} { count() }
fn card(m: Member): Response @Personal { Response.text(200, m.email) }
fn me(m: Member, req: Request): Response @Personal { card(m) }
fn fixture.fill(): Unit / {Db<audits>} { Table.put(audits, \"a\", Note { text: \"x\" }) }",
    )
    .await;
    assert_eq!(
        entries(&o),
        [
            "tidy: writes notes",
            "again: writes notes",
            "count: reads notes; writes notes",
            "list: now writes notes",
            "card: answers with Member.email (personal)",
            "me: nothing new",
            "fixture.fill: nothing new",
        ]
    );
    assert_eq!(data_lines(&o.data), ["writes notes: tidy, again", "answers with Member.email (personal): card", "reads notes: count"]);
    let sent = json!({ "label": "Personal", "what": "Member.email", "to": "response", "by": ["card"] });
    assert_eq!(
        json!(o.data),
        json!({ "writes": [{ "table": "notes", "by": ["tidy", "again"] }], "reads": [{ "table": "notes", "by": ["count"] }], "sends": [sent] })
    );
    let list = json!(o.names.iter().find(|e| e.name == "list").unwrap());
    assert_eq!((&list["data"], &list["dataWas"]), (&json!({ "reads": ["notes"], "writes": ["notes"] }), &json!({ "reads": ["notes"] })));
}

#[tokio::test]
async fn a_review_says_the_same_about_data_when_it_is_worked_out_again() {
    let mut live = Live::new(&[]).await;
    live.edit(APP).await;
    let from = live.envs.cb.ns_hash_of("main").await.unwrap();
    // What these routes do is in code that the request doesn't change.
    let site = "fn site(): Router { Router.routes([Route.with(caller, Router.routes([Route.get(\"/me\", me), Route.post(\"/backup\", backup)]))]) }";
    let first = request(&mut live, site).await;
    let does = "site: reads members, notes; writes audits; answers with Member.email (personal)";
    assert_eq!(entries(&first), [does]);
    let to = live.envs.cb.ns_hash_of("main").await.unwrap();
    // Each reader of the code starts with nothing, but this thread knows what most of it does.
    for _ in 0..2 {
        let mut reader = Codebase::new(live.store.clone());
        let again = outline(&mut reader, &from, &to).await;
        assert_eq!(entries(&again), [does]);
        assert_eq!(json!(again.data), json!(first.data));
    }
}
