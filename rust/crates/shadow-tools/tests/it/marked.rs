//! What two people changed at one spot of a branch, written into a file with every version of it,
//! and settled by saving that file.

use crate::saved::{Folder, Tried, World, conflicts, to, world};
use shadow_codebase::EditRequest;
use shadow_tools::saved::{Bring, Came, File, Marked, Options, Outcome, Pulled, Pulling, Replace, pull, save};

const FILE: &str = r#"/// Greets.
fn greet(name: Text): Text {
  // Everybody by their first name.
  let says = "Hello";
  "${says}, ${name}"
}

fn home(): Text { greet("you") }
"#;

/// Where the versions of `FILE` differ, as the file has them.
const SPOT: &str = r#"<<<<<<< main: "Shorter greeting" by you
  let says = "Hi";
||||||| before
  let says = "Hello";
=======
  let says = "Good day";
>>>>>>> louder: "Greet kindly" by ada
"#;

fn mine() -> String {
    FILE.replace("Hello", "Hi")
}

fn hers() -> String {
    FILE.replace("Hello", "Good day")
}

/// Morgan's folder, whose branch main got what Ada did on another one.
struct Merged {
    w: World,
    morgan: Folder,
    came: Vec<String>,
}

/// Morgan saves a file to main, and Ada her own to a branch from there. Then that is merged.
async fn merged(text: &str, mine: &str, hers: &str) -> Merged {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", text).await;
    for branch in ["louder", "friends"] {
        w.envs.cb.fork("main", branch).await.unwrap();
    }
    let says = |branch, intent| Options { intent, ..to(branch) };
    w.try_save(&morgan, "app.shd", mine, says("main", "Shorter greeting")).await.unwrap();
    w.try_save(&ada, "app.shd", hers, says("louder", "Greet kindly")).await.unwrap();
    let mut m = Merged { w, morgan, came: vec![] };
    m.merge("louder").await;
    m
}

impl Merged {
    async fn merge(&mut self, from: &str) {
        let cb = &mut self.w.envs.cb;
        let (ptr, _) = cb.get_branch(from).await.unwrap().unwrap();
        let heads = cb.branch_heads(&ptr).await.unwrap();
        self.came = cb.incoming("main", &heads).await.unwrap().into_iter().map(|c| c.id).collect();
        cb.merge(from, "main", "human:morgan").await.unwrap();
    }

    /// The files with what they get, which is noted, and what that is, in short.
    async fn pull_all(&mut self, files: &[(&str, &str)], bring: Bring) -> (Vec<String>, Vec<String>) {
        let files: Vec<File> = files.iter().map(|(path, text)| File { path, label: path, text, assets: &[], guide: None }).collect();
        let mark = Some(Came { from: if self.came.is_empty() { "" } else { "louder" }, changes: &self.came });
        let o = Pulling { branch: "main", from: None, me: &self.morgan.who, bring, mark };
        let pulled = pull(&mut self.w.envs, &self.morgan.notes, &files, &o).await.unwrap();
        let text = |(file, pulled): (&File, &Pulled)| pulled.text.clone().unwrap_or_else(|| file.text.into());
        let texts = files.iter().zip(&pulled.files).map(text).collect();
        let marked = pulled.files.iter().flat_map(|f| &f.marked).map(told).collect();
        pulled.keep(&self.morgan.notes, &files.iter().map(|f| f.path).collect::<Vec<_>>(), "main");
        (texts, marked)
    }

    async fn pull(&mut self, text: &str) -> (String, Vec<String>) {
        let (mut texts, marked) = self.pull_all(&[("app.shd", text)], Bring::New).await;
        (texts.remove(0), marked)
    }

    /// These are all files of the project.
    async fn save_all(&mut self, files: &[(&str, &str)], replace: Replace) -> Tried<Outcome> {
        let files: Vec<File> = files.iter().map(|(path, text)| File { path, label: path, text, assets: &[], guide: None }).collect();
        self.morgan.write(&files);
        let o = Options { author: &self.morgan.who, all: true, replace, ..to("main") };
        save(&mut self.w.envs, &self.morgan.notes, &files, &o).await
    }

    async fn save(&mut self, text: &str) -> Tried<Outcome> {
        self.save_all(&[("app.shd", text)], Replace::Nothing).await
    }

    /// What main has several versions of.
    async fn held(&mut self) -> Vec<String> {
        self.w.envs.cb.held("main").await.unwrap().into_iter().map(|h| h.name).collect()
    }

    /// The last change of main.
    async fn last(&mut self) -> String {
        self.w.envs.cb.log("main", 1).await.unwrap().remove(0).patch.intent
    }
}

/// `greet, line 4: 1 of app.shd, louder`.
fn told(m: &Marked) -> String {
    let side = |s: &shadow_tools::saved::Whose| {
        let by = s.by.as_ref().map(|(_, intent, _)| intent.as_str()).filter(|_| s.of.is_empty());
        format!("{}{}", by.unwrap_or(&s.of), if s.gone { " without it" } else { "" })
    };
    format!("{}, line {}: {} of {}", m.name, m.line, m.spots, m.sides.iter().map(side).collect::<Vec<_>>().join(", "))
}

/// The first version of each spot, or another one.
fn taking(text: &str, way: usize) -> String {
    let (mut out, mut at) = (String::new(), None);
    for line in text.split_inclusive('\n') {
        match line.get(..7) {
            Some("<<<<<<<") => at = Some(0),
            Some("|||||||") => at = Some(usize::MAX),
            Some("=======") => at = at.map(|at: usize| at.wrapping_add(1).max(1)),
            Some(">>>>>>>") => at = None,
            _ if at.is_none_or(|at| at == way) => out += line,
            _ => {}
        }
    }
    out
}

#[tokio::test]
async fn both_versions_stand_where_they_differ_and_a_save_settles_them() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    let (text, marked) = m.pull(&mine()).await;
    assert_eq!(text, FILE.replace("  let says = \"Hello\";\n", SPOT));
    assert_eq!(marked, ["greet, line 4: 1 of main, louder"]);

    // Nothing is saved before somebody has decided.
    let e = m.save(&text).await.err().unwrap();
    assert_eq!((e.id.as_deref(), e.pos.map(|p| p.line), m.held().await), (Some("S0114"), Some(4), vec!["greet".to_string()]));
    let done = m.save(&hers()).await.unwrap();
    assert!(done.edit.held.is_empty() && m.held().await.is_empty());
    assert!(m.w.has("greet", "Good day").await);
    assert_eq!(m.last().await, "Resolve the conflict in greet");
    assert!(m.save(&hers()).await.unwrap().edit.noop);
}

#[tokio::test]
async fn whoever_keeps_what_the_file_had_has_decided_too() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    let (text, _) = m.pull(&mine()).await;
    assert_eq!(taking(&text, 0), mine());
    m.save(&mine()).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.has("greet", "\"Hi\"").await);
    assert_eq!(m.last().await, "Resolve the conflict in greet");

    // One that nobody was asked about stays open.
    let mut m = merged(FILE, &mine(), &hers()).await;
    let done = m.save(&mine()).await.unwrap();
    assert_eq!((done.edit.held, m.held().await), (vec!["greet".to_string()], vec!["greet".to_string()]));
}

#[tokio::test]
async fn what_a_file_has_unsaved_stays() {
    // Somewhere else in it.
    let own = mine().replace("${name}", "${name}!");
    let (text, marked) = merged(FILE, &mine(), &hers()).await.pull(&own).await;
    let spot = SPOT.replace("main: \"Shorter greeting\" by you", "app.shd");
    assert_eq!(text, own.replace("  let says = \"Hi\";\n", &spot));
    assert_eq!(marked, ["greet, line 4: 1 of app.shd, louder"]);
    // At that spot.
    let own = mine().replace("Hi", "Hey");
    let (text, _) = merged(FILE, &mine(), &hers()).await.pull(&own).await;
    assert_eq!(text, FILE.replace("  let says = \"Hello\";\n", &spot.replace("Hi", "Hey")));
    // In another definition, with the lines ended as they are.
    let own = mine().replace("greet(\"you\")", "greet(\"all\")").replace('\n', "\r\n");
    let (text, _) = merged(FILE, &mine(), &hers()).await.pull(&own).await;
    assert_eq!(text, own.replace("  let says = \"Hi\";\r\n", &SPOT.replace('\n', "\r\n")));
}

#[tokio::test]
async fn a_file_from_before_both_gets_both() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    let (text, marked) = m.pull(FILE).await;
    assert_eq!((text, marked), (FILE.replace("  let says = \"Hello\";\n", SPOT), vec!["greet, line 4: 1 of main, louder".to_string()]));
}

#[tokio::test]
async fn a_file_that_has_what_the_other_side_did_is_asked_nothing() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    let (text, marked) = m.pull(&hers()).await;
    assert_eq!((text, marked), (hers(), vec!["greet, line 2: 0 of main, louder".to_string()]));
    m.save(&hers()).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.has("greet", "Good day").await);
}

#[tokio::test]
async fn a_file_keeps_its_comments_and_its_order() {
    let shop = |open: &str, is: &str, street: &str| {
        format!(
            "/// A shop.
type Shop = {{
  /// What it is called.
  name: Text, // short
  // Where it is.
  /// {street}.
  street: Text,
  open: {open},
}}

/// All of them.
fn shops(): List<Shop> {{
  // Just one so far.
  [Shop {{ name: \"Corner\", street: \"Main\", open: {is} }}]
}}
"
        )
    };
    let (one, two) = (shop("Int", "1", "The street and the number"), shop("Text", "\"yes\"", "The street"));
    let mut m = merged(&shop("Bool", "true", "The street"), &one, &two).await;
    let (text, marked) = m.pull(&one).await;
    let spot = |mine: &str, was: &str, hers: &str| {
        format!("<<<<<<< main: \"Shorter greeting\" by you\n{mine}||||||| before\n{was}=======\n{hers}>>>>>>> louder: \"Greet kindly\" by ada\n")
    };
    let made = |is: &str| format!("  [Shop {{ name: \"Corner\", street: \"Main\", open: {is} }}]\n");
    let expected = one
        .replace("  open: Int,\n", &spot("  open: Int,\n", "  open: Bool,\n", "  open: Text,\n"))
        .replace(&made("1"), &spot(&made("1"), &made("true"), &made("\"yes\"")));
    assert_eq!(text, expected);
    assert_eq!(marked, ["Shop, line 8: 1 of main, louder", "shops, line 20: 1 of main, louder"]);
    m.save(&two.replace("The street.", "The street and the number.")).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.has("Shop", "open: Text").await);
    assert_eq!(m.last().await, "Resolve the conflicts in Shop and shops");
}

#[tokio::test]
async fn docs_and_who_may_use_it_are_no_question() {
    // The merge took them already: what one side changed is that, and of two the last.
    let (one, two) = (mine().replace("Greets.", "Greets somebody."), hers().replace("Greets.", "Greets kindly.").replace("fn greet", "pub fn greet"));
    let (text, marked) = merged(FILE, &one, &two).await.pull(&one).await;
    let public = FILE.replace("fn greet", "pub fn greet");
    assert_eq!(text, public.replace("Greets.", "Greets kindly.").replace("  let says = \"Hello\";\n", SPOT));
    assert_eq!(marked, ["greet, line 4: 1 of main, louder"]);
}

#[tokio::test]
async fn one_that_a_side_renamed_has_its_new_name() {
    let pages = r#"// What uses it has the new name too, and what calls something of its own so stays.
fn all(): Text { greet("all") ++ polite(greet) }
fn polite(greet: fn(Text) -> Text): Text { greet("you, please") }
fn twice(): Text { greet( greet("you") ) }
"#;
    let mut w = world().await;
    let morgan = w.folder("morgan");
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&morgan, "pages.shd", pages).await;
    w.envs.cb.fork("main", "louder").await.unwrap();
    w.try_save(&morgan, "app.shd", &mine(), Options { intent: "Shorter greeting", ..to("main") }).await.unwrap();
    let source = Some(hers().split("\n\n").next().unwrap().replace("greet(", "salute("));
    let edit = EditRequest {
        source,
        renames: vec![("greet".into(), "salute".into())],
        author: "human:ada".into(),
        intent: "Greet kindly".into(),
        ..Default::default()
    };
    w.envs.cb.edit("louder", &edit).await.unwrap();
    let mut m = Merged { w, morgan, came: vec![] };
    m.merge("louder").await;
    assert_eq!(m.held().await, ["greet"]);

    let (texts, marked) = m.pull_all(&[("app.shd", &mine()), ("pages.shd", pages)], Bring::New).await;
    assert_eq!(texts[0], FILE.replace("greet(", "salute(").replace("  let says = \"Hello\";\n", SPOT));
    assert_eq!(texts[1], pages.replace("greet( greet(", "salute( salute("));
    assert_eq!(marked, ["salute, line 4: 1 of main, louder"]);
    // The older name goes with it. Where it isn't clear what is meant, the save says so.
    let app = taking(&texts[0], 1);
    let e = m.save_all(&[("app.shd", &app), ("pages.shd", &texts[1])], Replace::Nothing).await.err().unwrap();
    assert!(e.message().contains("`greet`"), "{e}");
    let pages = texts[1].replace("greet(\"all\") ++ polite(greet)", "salute(\"all\") ++ polite(salute)");
    m.save_all(&[("app.shd", &app), ("pages.shd", &pages)], Replace::Nothing).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.source("greet").await.is_none() && m.w.has("salute", "Good day").await);
    assert_eq!(m.last().await, "Resolve the conflict in salute");
}

#[tokio::test]
async fn one_that_the_file_renamed_has_that_name_in_all_that_comes() {
    // Until somebody has decided, the branch's own code says the older name.
    let app = format!(
        "{FILE}{}",
        r#"
type Shop = {
  name: Text,
  street: Text,
}

table shops: Table<Text, Shop>

/// Uses [greet].
fn all(shops: List<Shop>): List<Text> { List.map(List.map(shops, fn(s) => s.name), greet) }
"#
    );
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", &app).await;
    w.envs.cb.fork("main", "louder").await.unwrap();
    let hers = app.replace("Hello", "Good day").replace("street: Text", "street: List<Text>").replace("greet(\"you\")", "greet(\"all of you\")");
    let new = "\nfn loud(name: Text): Text { Text.upper(greet(name)) }\n";
    w.try_save(&ada, "app.shd", &(hers + new), Options { intent: "Greet kindly", ..to("louder") }).await.unwrap();
    let renames = vec![("greet".into(), "salute".into()), ("Shop".into(), "Store".into())];
    w.edit(&morgan.who, EditRequest { renames, ..Default::default() }).await;
    let (text, ..) = w.pull(&morgan, "app.shd", &app).await;
    let mine = text.replace("Hello", "Hi").replace("street: Text", "street: Option<Text>");
    w.try_save(&morgan, "app.shd", &mine, Options { intent: "Shorter greeting", ..to("main") }).await.unwrap();
    let mut m = Merged { w, morgan, came: vec![] };
    m.merge("louder").await;
    assert_eq!(m.held().await, ["Shop", "greet"]);
    assert!(m.w.has("all", "greet)").await && m.w.has("loud", "greet(").await);

    let (text, marked) = m.pull(&mine).await;
    assert_eq!(marked, ["salute, line 4: 1 of main, louder", "Store, line 20: 1 of main, louder"]);
    let street = [("Hi", "Option<Text>"), ("Hello", "Text"), ("Good day", "List<Text>")];
    let street = street.iter().fold(SPOT.to_string(), |spot, (says, is)| spot.replace(&format!("let says = \"{says}\";"), &format!("street: {is}")));
    let expected = mine.replace("  let says = \"Hi\";\n", SPOT).replace("  street: Option<Text>\n", &street).replace("\"you\"", "\"all of you\"");
    assert_eq!(text, expected + "\nfn loud(name: Text): Text {\n  Text.upper(salute(name))\n}\n");

    let done = m.save(&taking(&text, 0)).await.unwrap();
    assert!(done.edit.held.is_empty() && m.held().await.is_empty());
    assert!(m.w.source("greet").await.is_none() && m.w.source("Shop").await.is_none());
    assert!(m.w.has("all", "List<Store>").await && m.w.has("all", "salute)").await && m.w.has("shops", "Store>").await);
    assert_eq!(m.last().await, "Resolve the conflicts in salute and Store");
    assert!(m.save(&taking(&text, 0)).await.unwrap().edit.noop);
}

#[tokio::test]
async fn one_that_a_side_deleted_is_there_or_not() {
    let alone = FILE.split("\nfn home").next().unwrap();
    let louder = |text: &str| text.replace("Hello", "Good day");
    for keep in [true, false] {
        let mut w = world().await;
        let morgan = w.folder("morgan");
        let all = format!("{alone}\nfn one(): Int {{ 1 }}\n");
        w.save(&morgan, "app.shd", &all).await;
        w.envs.cb.fork("main", "louder").await.unwrap();
        w.try_save(&morgan, "app.shd", &louder(&all), Options { intent: "Greet kindly", ..to("main") }).await.unwrap();
        let edit = EditRequest { deletes: vec!["greet".into()], author: "human:ada".into(), intent: "Greet nobody".into(), ..Default::default() };
        w.envs.cb.edit("louder", &edit).await.unwrap();
        let mut m = Merged { w, morgan, came: vec![] };
        m.merge("louder").await;

        let (text, marked) = m.pull(&louder(&all)).await;
        let spot = format!(
            "<<<<<<< main: \"Greet kindly\" by you\n{}||||||| before\n{}=======\n>>>>>>> louder: \"Greet nobody\" by ada, which deletes it\n",
            louder(alone),
            alone.replace("  // Everybody by their first name.\n", "")
        );
        assert_eq!(text, format!("{spot}\nfn one(): Int {{ 1 }}\n"));
        assert_eq!(marked, ["greet, line 1: 1 of main, louder without it"]);
        m.save(&taking(&text, if keep { 0 } else { 1 })).await.unwrap();
        assert!(m.held().await.is_empty());
        assert_eq!(m.w.source("greet").await.is_some(), keep);
        assert_eq!(m.last().await, "Resolve the conflict in greet");
    }
}

#[tokio::test]
async fn beside_one_that_a_side_deleted_comes_what_it_wrote_instead() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.envs.cb.fork("main", "louder").await.unwrap();
    w.try_save(&ada, "app.shd", &hers(), to("louder")).await.unwrap();
    let mut m = Merged { w, morgan, came: vec![] };
    assert_eq!(m.pull(FILE).await.0, FILE);
    // The same code by another name, and nobody says that it is the same.
    let anew = EditRequest { source: Some(FILE.replace("greet", "salute")), deletes: vec!["greet".into()], ..Default::default() };
    m.w.edit("human:kim", anew).await;
    m.merge("louder").await;
    let (text, marked) = m.pull(FILE).await;
    assert_eq!(marked, ["greet, line 1: 1 of main without it, louder"]);
    assert!(text.contains("fn home(): Text {\n  salute(\"you\")\n}") && text.contains("fn salute(name: Text): Text {"), "{text}");
}

#[tokio::test]
async fn a_version_that_came_later_is_refused_until_somebody_saw_it() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    m.pull(&mine()).await;
    // A third one, which nobody was asked about.
    let edit =
        EditRequest { source: Some(FILE.replace("Hello", "Hey")), author: "human:grace".into(), intent: "Greet as friends".into(), ..Default::default() };
    m.w.envs.cb.edit("friends", &edit).await.unwrap();
    m.merge("friends").await;

    let mixed = FILE.replace("Hello", "Hi, good day");
    let e = m.save(&mixed).await.err().unwrap();
    assert_eq!((e.id.as_deref(), conflicts(&e), m.held().await), (Some("S0501"), vec!["greet"], vec!["greet".to_string()]));
    let said = e.notes.join("\n");
    assert!(said.contains("\"Greet as friends\" by grace") && said.contains("\"Hey\""), "{said}");
    let (text, marked) = m.pull(&mixed).await;
    assert_eq!(marked, ["greet, line 4: 1 of app.shd, louder"]);
    assert!(text.contains("\"Hi, good day\"") && text.contains("\"Hey\"") && !text.contains("\"Hi\""), "{text}");
    m.save(&mixed).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.has("greet", "Hi, good day").await);
}

#[tokio::test]
async fn what_both_changed_without_a_merge_is_marked_for_who_asks() {
    let mut w = world().await;
    let (morgan, ada) = (w.folder("morgan"), w.folder("ada"));
    w.save(&morgan, "app.shd", FILE).await;
    w.save(&ada, "app.shd", FILE).await;
    w.try_save(&ada, "app.shd", &hers(), Options { intent: "Greet kindly", ..to("main") }).await.unwrap();
    let e = w.refused(&morgan, "app.shd", &mine()).await;
    assert_eq!((e.id.as_deref(), conflicts(&e)), (Some("S0501"), vec!["greet"]));
    let mut m = Merged { w, morgan, came: vec![] };
    let (texts, marked) = m.pull_all(&[("app.shd", &mine())], Bring::Changes).await;
    let spot = SPOT.replace("main: \"Shorter greeting\" by you", "app.shd").replace("louder", "main");
    assert_eq!((&*texts[0], marked), (&*FILE.replace("  let says = \"Hello\";\n", &spot), vec!["greet, line 4: 1 of app.shd, main".to_string()]));
    m.save(&mine()).await.unwrap();
    assert!(m.w.has("greet", "\"Hi\"").await);
}

#[tokio::test]
async fn a_definition_may_go_to_another_file_meanwhile() {
    let mut m = merged(FILE, &mine(), &hers()).await;
    m.pull(&mine()).await;
    let hers = hers();
    let (greet, home) = hers.split_once("\n\n").unwrap();
    m.save_all(&[("app.shd", home), ("greet.shd", greet)], Replace::Nothing).await.unwrap();
    assert!(m.held().await.is_empty() && m.w.has("greet", "Good day").await);
}
