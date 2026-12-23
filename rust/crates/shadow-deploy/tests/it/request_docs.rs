//! What a merge request brings besides code: the docs of its branch, its pages and guides, and
//! which names are `pub`.

use crate::requests::{approve, edit, fresh, opening, person, root, say};
use shadow_codebase::{Codebase, DocEntry, DocMap, DocObj, DocPart, EditRequest};
use shadow_deploy::comments::{self, About, Comment};
use shadow_deploy::requests::{self, Request, View};
use shadow_deploy::{NS_MERGE, default_branch_rules};

const SHOP: &str = "/// Adds two.
pub fn total(a: Int, b: Int): Int { a + b }

fn tax(n: Int): Int { n / 5 }

test totalAdds { total(1, 2) == 3 }
";

/// What the branch `words` says about the same code.
const WORDS: &str = "/// A fifth of it.
pub fn tax(n: Int): Int { n / 5 }

/// What things cost.
doc shop
";

async fn guide(cb: &mut Codebase, branch: &str, name: &str, text: &str) {
    let req = EditRequest { guides: vec![(name.into(), text.into())], author: "agent:claude".into(), intent: "Write".into(), ..Default::default() };
    cb.edit(branch, &req).await.unwrap();
}

/// A shop on main, and a branch of it on which an agent has saved `src`.
async fn shop(branch: &str, src: &str) -> Codebase {
    let mut cb = fresh().await;
    edit(&mut cb, "main", SHOP, "A shop", "human:ada").await;
    cb.fork("main", branch).await.unwrap();
    edit(&mut cb, branch, src, "Words", "agent:claude").await;
    cb
}

async fn view(cb: &mut Codebase) -> View {
    requests::view(cb, None, 1).await.unwrap()
}

/// What a request shows of each name: `+ ` and `- ` before the lines that it adds and removes.
fn lines(v: &View, name: &str) -> Vec<String> {
    let n = v.names.iter().find(|n| n.name == name).unwrap_or_else(|| panic!("no {name}: {:?}", names(v)));
    n.lines.iter().filter(|l| l.op != " ").map(|l| format!("{} {}", l.op, l.text)).collect()
}

fn names(v: &View) -> Vec<&str> {
    v.names.iter().filter(|n| !n.derived).map(|n| n.name.as_str()).collect()
}

fn said(m: &DocMap) -> (Vec<&str>, Vec<&str>, Vec<&str>, Vec<&str>) {
    fn keys<'a>(k: impl Iterator<Item = &'a String>) -> Vec<&'a str> {
        k.map(String::as_str).collect()
    }
    (keys(m.names.keys()), keys(m.public.iter()), keys(m.pages.keys()), keys(m.guides.keys()))
}

#[tokio::test]
async fn a_request_shows_the_docs_of_its_branch_and_brings_them() {
    let src = "/// Adds two, and tax.
pub fn total(a: Int, b: Int): Int { a + b + tax(a + b) }

/// A fifth of it.
pub fn tax(n: Int): Int { n / 5 }

/// What things cost.
doc shop
";
    let mut cb = shop("words", src).await;
    guide(&mut cb, "words", "intro", "# Start\n\nAdd it all up.").await;
    // Meanwhile main has more to say as well.
    guide(&mut cb, "main", "prices", "# Prices\n\nThey are low.").await;
    edit(&mut cb, "main", "/// It holds.\ntest totalAdds { total(1, 2) == 3 }", "Say so", "human:ada").await;

    let r = requests::open(&mut cb, &opening("words", "Tax"), "agent:claude", None).await.unwrap();
    assert!(r.docs().is_some());
    let v = view(&mut cb).await;
    assert_eq!((v.changes.len(), v.mergeable, v.source_moved), (1, true, Some(false)));
    assert_eq!(names(&v), ["total", "tax", "doc shop", "guide intro"]);
    assert_eq!(lines(&v, "total"), ["- /// Adds two.", "+ /// Adds two, and tax.", "-   a + b", "+   a + b + tax(a + b)"]);
    // The code of tax is the same: its docs came, and who may call it.
    assert_eq!(lines(&v, "tax"), ["- fn tax(n: Int): Int {", "+ /// A fifth of it.", "+ pub fn tax(n: Int): Int {"]);
    assert_eq!(lines(&v, "doc shop"), ["+ /// What things cost.", "+ doc shop"]);
    assert_eq!(lines(&v, "guide intro"), ["+ # Start", "+ ", "+ Add it all up."]);
    let screen = requests::review_text(&v);
    let (code, docs) = screen.split_once("\nDocs\n").expect(&screen);
    assert!(code.contains("  ~ tax") && docs.contains("  + doc shop") && docs.contains("  + guide intro"), "{screen}");

    let (r, e) = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert!(r.merged.is_some_and(|m| m.docs.is_some() && m.patch.is_some()));
    assert_eq!(e.unwrap().docs, ["tax", "total", "pub tax", "doc shop", "guide intro"]);
    let main = cb.doc_map("main").await.unwrap();
    assert_eq!(said(&main), (vec!["tax", "total", "totalAdds"], vec!["tax", "total"], vec!["shop"], vec!["intro", "prices"]));

    // Once it is merged, it shows the same.
    let after = view(&mut cb).await;
    assert_eq!(names(&after), names(&v));
    for name in names(&v) {
        assert_eq!(lines(&after, name), lines(&v, name), "{name}");
    }
}

#[tokio::test]
async fn docs_alone_are_something_to_offer() {
    let mut cb = shop("words", WORDS).await;
    let head = |cb: &Codebase| {
        let store = cb.store.clone();
        async move { store.get("refs/ns/main").await.unwrap().unwrap().body }
    };
    let code = head(&cb).await;
    let r = requests::open(&mut cb, &opening("words", ""), "agent:claude", None).await.unwrap();
    assert_eq!((r.title.as_str(), r.revisions[0].heads.len()), ("Docs of shop and tax", 0));
    let v = view(&mut cb).await;
    assert_eq!((v.changes.len(), v.mergeable, names(&v)), (0, true, vec!["tax", "doc shop"]));
    let screen = requests::review_text(&v);
    assert!(screen.contains("agent:claude brings docs from words into main (revision 1)\n") && !screen.contains("Changes"), "{screen}");

    let again = requests::open(&mut cb, &opening("words", "Once more"), "agent:claude", None).await.unwrap_err();
    assert!(again.text.contains("as request #1: offers all that it has"), "{}", again.text);
    let same = requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap_err();
    assert!(same.text.contains("already offers everything"), "{}", same.text);

    // What is written later is something new to offer, and what someone has read doesn't show again.
    edit(&mut cb, "words", "/// What things cost, in cents.\ndoc shop", "Cents", "agent:claude").await;
    assert_eq!(view(&mut cb).await.source_moved, Some(true));
    let r = requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    assert_eq!(r.revisions.len(), 2);
    let since = requests::compared(&mut cb, None, 1, Some(1)).await.unwrap().1.unwrap();
    assert_eq!(since.written, ["doc shop"]);
    let page = since.read(&mut cb, &since.written).await.unwrap().remove(0);
    let changed: Vec<&str> = page.lines.iter().filter(|l| l.op != " ").map(|l| l.text.as_str()).collect();
    assert_eq!(changed, ["/// What things cost.", "/// What things cost, in cents."]);

    let (r, e) = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let m = r.merged.unwrap();
    assert!(m.base == m.result && m.patch.is_none() && m.docs.is_some() && e.is_some_and(|e| !e.noop));
    assert_eq!(head(&cb).await, code, "no version of the code was made");
    assert_eq!(said(&cb.doc_map("main").await.unwrap()), (vec!["tax", "total"], vec!["tax", "total"], vec!["shop"], vec![]));
    assert_eq!(names(&view(&mut cb).await), ["tax", "doc shop"]);
    let done = requests::open(&mut cb, &opening("words", "Again"), "agent:claude", None).await.unwrap_err();
    assert!(done.text.contains("already has every change"), "{}", done.text);
}

#[tokio::test]
async fn a_branch_that_says_what_its_target_says_offers_nothing() {
    let mut cb = shop("words", WORDS).await;
    cb.fork("main", "same").await.unwrap();
    let e = requests::open(&mut cb, &opening("same", "Nothing"), "agent:claude", None).await.unwrap_err();
    assert!(e.text.contains("already has every change"), "{}", e.text);
    // Nor does one whose words came another way.
    edit(&mut cb, "main", WORDS, "The same words", "human:ada").await;
    let e = requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap_err();
    assert!(e.text.contains("already has every change"), "{}", e.text);
}

/// The name of the library that a branch is comes with it, and shows like its docs.
#[tokio::test]
async fn a_request_shows_the_name_of_a_library() {
    let mut cb = shop("words", WORDS).await;
    let named = |_: &mut Codebase, m: &DocMap| Ok(DocMap { lib: Some("acme/shop".into()), ..m.clone() });
    cb.update_docs("words", &mut { named }).await.unwrap();
    requests::open(&mut cb, &opening("words", "A library"), "agent:claude", None).await.unwrap();
    let v = view(&mut cb).await;
    assert_eq!((names(&v), lines(&v, "library name")), (vec!["tax", "library name", "doc shop"], vec!["+ acme/shop".to_string()]));
    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert_eq!(cb.doc_map("main").await.unwrap().lib.as_deref(), Some("acme/shop"));
}

/// Whoever may write to the store can make docs that no save would give.
#[tokio::test]
async fn a_request_shows_all_the_docs_that_it_brings() {
    let part = |text: &str| DocPart { md: text.into(), ..Default::default() };
    let mut cb = shop("words", WORDS).await;
    let made = |cb: &mut Codebase, m: &DocMap| {
        let mut m = m.clone();
        // Docs of a parameter that `total` doesn't have, which `shadow doc total` would show.
        let members = [("b".to_string(), part("The second.")), ("c".to_string(), part("The third.\nNobody\u{200b} sees it."))].into_iter().collect();
        let total = cb.put_doc(&DocObj { v: 1, part: part("Adds."), members });
        m.names.insert("total".into(), DocEntry { doc: total, for_: None });
        let page = cb.put_doc(&DocObj { v: 1, part: part("# Red\n\n\u{1b}[31mor\u{202e} not"), ..Default::default() });
        for name in ["intro", "README", "a\nb", "../up", ""] {
            m.guides.insert(name.into(), page.clone());
        }
        for name in ["prices", "../up", "a b", ""] {
            m.pages.insert(name.into(), page.clone());
        }
        Ok(m)
    };
    cb.update_docs("words", &mut { made }).await.unwrap();
    requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap();
    let v = view(&mut cb).await;
    assert_eq!(names(&v), ["tax", "total", "doc prices", "doc shop", "guide intro"]);
    let below = ["+ /// `c`, which it doesn't have: The third.", "+ /// Nobody\\u{200b} sees it."];
    let total = lines(&v, "total");
    assert!(total.contains(&"+   /// The second.".to_string()) && total.ends_with(&below.map(String::from)), "{total:#?}");
    assert_eq!(lines(&v, "guide intro"), ["+ # Red", "+ ", "+ \\u001b[31mor\\u202e not"]);

    // A comment finds such a line again.
    let on = |name: &str, line: u32| {
        let hash = v.names.iter().find(|n| n.name == name).unwrap().after.clone();
        Comment { name: Some(name.into()), hash, line: Some(line), ..say("human:ada", "What is this?") }
    };
    let c = comments::quoted(&mut cb, &About::Request(1), on("guide intro", 3)).await.unwrap();
    assert_eq!(c.quote.as_deref(), Some("\\u001b[31mor\\u202e not"));
    let below = v.names[1].lines.iter().filter(|l| l.op != "-").position(|l| l.text.contains("`c`")).unwrap() + 1;
    let c = comments::quoted(&mut cb, &About::Request(1), on("total", below as u32)).await.unwrap();
    assert_eq!(c.quote.as_deref(), Some("/// `c`, which it doesn't have: The third."));

    requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    let main = cb.doc_map("main").await.unwrap();
    assert_eq!(said(&main), (vec!["tax", "total"], vec!["tax", "total"], vec!["prices", "shop"], vec!["intro"]));
    assert!(main.readme.is_none());
}

#[tokio::test]
async fn an_approval_covers_the_docs_it_was_given_for() {
    let ada = person("human:ada", 1);
    let trust = root(&[&ada], default_branch_rules());
    let mut cb = shop("words", WORDS).await;
    requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap();
    // An agent wrote them, so main's rule asks for a person.
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!(v.approval.as_ref().map(|a| (a.needed, a.covered)), Some((1, false)));
    assert!(requests::merge(&mut cb, Some(&trust), 1, "agent:claude").await.is_err());
    requests::submit_approval(cb.store.as_ref(), &trust, &approve(&ada, &v, NS_MERGE)).await.unwrap();
    assert!(requests::view(&mut cb, Some(&trust), 1).await.unwrap().mergeable);
    let list = requests::list(cb.store.as_ref(), None).await.unwrap();
    let state = requests::approval_states(&mut cb, Some(&trust), &list).await.unwrap().remove(0);
    assert_eq!(state.map(|a| a.covered), Some(true), "the list says what the page says");

    // What the agent writes then was never approved.
    edit(&mut cb, "words", "/// Free for friends.\ndoc shop", "Friends", "agent:claude").await;
    requests::revise(&mut cb, 1, "agent:claude", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 1).await.unwrap();
    assert_eq!((v.approval.map(|a| a.covered), v.mergeable), (Some(false), false));

    // Nor does a server write main's docs by itself.
    requests::close(cb.store.as_ref(), 1, "agent:claude").await.unwrap();
    requests::open(&mut cb, &opening("words", "Words"), "runtime:web", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 2).await.unwrap();
    assert_eq!((v.approval.map(|a| a.covered), v.mergeable), (Some(false), false));

    // A person's own docs need nobody else.
    requests::close(cb.store.as_ref(), 2, "agent:claude").await.unwrap();
    requests::open(&mut cb, &opening("words", "Words"), "human:ada", None).await.unwrap();
    let v = requests::view(&mut cb, Some(&trust), 3).await.unwrap();
    assert!(v.approval.is_none() && v.mergeable, "{:?}", v.blocked);
}

#[tokio::test]
async fn an_agent_that_writes_a_record_itself_offers_docs_in_its_own_name() {
    let mut cb = shop("words", WORDS).await;
    let r = requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap();
    let by = |who: &str, docs: bool| {
        let mut new = r.clone();
        let mut last = new.revisions[0].clone();
        last.by = who.into();
        last.docs = last.docs.filter(|_| docs);
        new.revisions.push(last);
        new
    };
    let refused = |new: &Request| requests::speaks_for_people(Some(&r), new);
    assert_eq!(refused(&by("human:ada", true)).as_deref(), Some("only human:ada can offer docs in their name"));
    assert_eq!((refused(&by("agent:claude", true)), refused(&by("human:ada", false))), (None, None));
    // A rule for what agents write wouldn't know these for one.
    for nobody in ["claude", "", "Human:ada", "Agent:claude", " agent:claude"] {
        assert_eq!(refused(&by(nobody, true)), Some(format!("docs that an agent offers are by agent:<name>, not by `{nobody}`")));
    }
    let new = Request { revisions: by("human:ada", true).revisions.split_off(1), ..r.clone() };
    assert!(requests::speaks_for_people(None, &new).is_some(), "nor on a new one");
}

/// An older client offers no docs: what it merges leaves main's as they are.
#[tokio::test]
async fn a_request_of_an_older_client_brings_no_docs() {
    let mut cb = shop("words", &format!("{WORDS}\n/// Adds more.\npub fn total(a: Int, b: Int): Int {{ a + b + 1 }}")).await;
    requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap();
    let o = cb.store.get("requests/1").await.unwrap().unwrap();
    let mut old: Request = serde_json::from_str(&o.body).unwrap();
    old.revisions[0].docs = None;
    cb.store.put_if_match("requests/1", &serde_json::to_string(&old).unwrap(), Some(&o.etag)).await.unwrap().unwrap();
    let was = cb.doc_map("main").await.unwrap();
    let v = view(&mut cb).await;
    assert_eq!(names(&v), ["total"]);
    assert!(!requests::review_text(&v).contains("Adds more"));
    let (r, _) = requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
    assert!(r.merged.unwrap().docs.is_none());
    assert_eq!(cb.doc_map("main").await.unwrap(), was);
}

#[tokio::test]
async fn a_comment_stands_on_a_line_of_docs() {
    let mut cb = shop("words", WORDS).await;
    requests::open(&mut cb, &opening("words", "Words"), "agent:claude", None).await.unwrap();
    let v = view(&mut cb).await;
    let on = |name: &str, line: u32| {
        let hash = v.names.iter().find(|n| n.name == name).unwrap().after.clone();
        Comment { name: Some(name.into()), hash, line: Some(line), ..say("human:ada", "Which one?") }
    };
    for merged in [false, true] {
        if merged {
            requests::merge(&mut cb, None, 1, "human:ada").await.unwrap();
        }
        for (name, line, quote) in
            [("tax", 1, "/// A fifth of it."), ("tax", 2, "pub fn tax(n: Int): Int {"), ("doc shop", 1, "/// What things cost."), ("doc shop", 2, "doc shop")]
        {
            let c = comments::quoted(&mut cb, &About::Request(1), on(name, line)).await.unwrap();
            assert_eq!(c.quote.as_deref(), Some(quote), "{name}:{line}, merged: {merged}");
        }
    }
}
