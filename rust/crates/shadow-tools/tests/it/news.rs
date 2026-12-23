//! What others added to a branch, brought into the files that somebody has of it.

use crate::saved::{Folder, World, names, to, world};
use shadow_codebase::EditRequest;
use shadow_tools::saved::{Bring, File, Options, Outcome, left_of, save, whole, without};
use std::collections::BTreeMap;

const APP: &str = r#"// The app.
type Todo = { title: Text, late: Bool }

fn home(): Html { <main>{todos.row(Todo { title: "a", late: false })}</main> }

fn router(): Router { Router.routes([Route.get("/", home)]) }

fn todos.row(t: Todo): Html { <p>{t.title}</p> }

// The end.
"#;

/// Somebody's project: its files, and what is noted of them.
struct Project {
    folder: Folder,
    files: BTreeMap<String, String>,
    assets: Vec<(String, Vec<u8>)>,
}

/// What a pull said.
#[derive(Debug, Default, PartialEq)]
struct Got {
    /// `app.shd: a, b` for each file with something new, `new app.shd: a, b` for one that is.
    new: Vec<String>,
    took: Vec<String>,
    both: Vec<String>,
    behind: Vec<String>,
    out: Vec<String>,
    missing: usize,
}

fn got(new: &[&str]) -> Got {
    Got { new: new.iter().map(|s| s.to_string()).collect(), ..Default::default() }
}

impl Project {
    fn new(w: &World, who: &str, files: &[(&str, &str)]) -> Project {
        let files = files.iter().map(|(path, text)| (path.to_string(), text.to_string())).collect();
        Project { folder: w.folder(who), files, assets: vec![] }
    }

    /// One with all that main has.
    async fn clone(w: &mut World, who: &str) -> Project {
        let mut project = Project::new(w, who, &[]);
        let all = whole(&mut w.envs, "main", "app").await.unwrap();
        project.files = all.files.iter().map(|f| (f.path.clone(), f.text.clone())).collect();
        all.keep(&project.folder.notes, "main");
        project
    }

    fn add(&mut self, path: &str, text: &str) {
        self.files.entry(path.into()).or_default().push_str(text);
    }

    fn change(&mut self, path: &str, from: &str, to: &str) {
        let text = self.files.get_mut(path).unwrap();
        assert!(text.contains(from), "{text}");
        *text = text.replace(from, to);
    }

    fn all(&self) -> Vec<File<'_>> {
        let of = self.files.iter().map(|(path, text)| {
            let assets = if text.contains("asset ") { &self.assets[..] } else { &[] };
            File { path, label: path, text, assets, guide: path.strip_suffix(".md").map(|p| p.rsplit('/').next().unwrap()) }
        });
        of.collect()
    }

    async fn save(&self, w: &mut World, intent: &str) -> Outcome {
        let (files, o) = (self.all(), Options { author: &self.folder.who, intent, all: true, ..to("main") });
        self.folder.write(&files);
        save(&mut w.envs, &self.folder.notes, &files, &o).await.unwrap()
    }

    fn remove(&mut self, path: &str) {
        self.files.remove(path).unwrap();
        self.folder.remove(path);
    }

    /// What main still has of a file that is gone.
    async fn left_of(&self, w: &mut World, path: &str) -> Option<Vec<String>> {
        left_of(&mut w.envs.cb, &self.folder.notes, path, "main").await.unwrap()
    }

    /// Pull, and write what came.
    async fn pull(&mut self, w: &mut World, bring: Bring) -> Got {
        let pull = w.pulled(&self.folder, &self.all(), bring).await;
        let paths: Vec<String> = self.files.keys().cloned().collect();
        let mut got = Got { out: pull.out.clone(), missing: pull.missing, ..Default::default() };
        got.behind = pull.behind.iter().map(|(name, old)| format!("{name}: {}", old.join(", "))).collect();
        for (path, file) in paths.iter().zip(&pull.files) {
            if let Some(text) = &file.text {
                self.files.insert(path.clone(), text.clone());
            }
            self.assets.extend(file.assets.iter().cloned());
            if !file.new.is_empty() {
                got.new.push(format!("{path}: {}", names(&file.new).join(", ")));
            }
            got.took.extend(names(&file.took).iter().map(|n| n.to_string()));
            got.both.extend(names(&file.both).iter().map(|n| n.to_string()));
        }
        for (file, _) in &pull.made {
            assert!(self.files.insert(file.path.clone(), file.text.clone()).is_none(), "{} was there", file.path);
            self.assets.extend(file.assets.iter().cloned());
            got.new.push(format!("new {}: {}", file.path, file.names.join(", ")));
        }
        pull.keep(&self.folder.notes, &paths.iter().map(String::as_str).collect::<Vec<_>>(), "main");
        got
    }

    /// Whether it has all of main, and saving it changes nothing.
    async fn is_main(&mut self, w: &mut World) {
        assert_eq!(self.pull(w, Bring::New).await, Got::default());
        let saved = self.save(w, "").await;
        assert!(saved.edit.noop && saved.edit.docs.is_empty() && saved.left.is_empty() && saved.gone.is_empty(), "{:?}", saved.edit.ops);
        assert_eq!(saved.away, []);
    }
}

#[tokio::test]
async fn what_is_new_goes_beside_what_is_called_like_it() {
    let mut w = world().await;
    let mut morgan = Project::new(
        &w,
        "morgan",
        &[("app.shd", APP), ("shop/cart.shd", "fn cart.add(n: Int): Int { n + 1 }\n\n// Below.\nfn cart.left(n: Int): Int { n }\n")],
    );
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    assert_eq!(ada.files.keys().collect::<Vec<_>>(), ["app.shd"]);
    ada.add(
        "app.shd",
        r#"
/// What it costs.
fn cart.total(ns: List<Int>): Money { Money { cents: List.fold(ns, 0, fn(sum, n) => sum + n) } }

test cart.total.adds { cart.total([1, 2]).cents == 3 }

test cart.add.adds { cart.add(1) == 2 }

type Money = { cents: Int }

impl Show<Money> { fn show(m: Money): Text { "${m.cents}" } }

fn about(): Html { <main>"About"</main> }

/// How a cart works.
doc cart
"#,
    );
    ada.change("app.shd", r#"Route.get("/", home)"#, r#"Route.get("/", home), Route.get("/about", about)"#);
    ada.save(&mut w, "Money").await;

    let new = got(&["app.shd: about", "shop/cart.shd: doc cart, Money, Show.Money, cart.total, cart.total.adds, cart.add.adds"]);
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got { took: vec!["router".into()], ..new });
    let cart = r#"fn cart.add(n: Int): Int { n + 1 }

test cart.add.adds {
  cart.add(1) == 2
}

// Below.
fn cart.left(n: Int): Int { n }

/// How a cart works.
doc cart

type Money = {
  cents: Int
}

impl Show<Money> {
  fn show(m: Money): Text {
    "${m.cents}"
  }
}

/// What it costs.
fn cart.total(ns: List<Int>): Money {
  Money { cents: List.fold(ns, 0, fn(sum, n) => sum + n) }
}

test cart.total.adds {
  cart.total([1, 2]).cents == 3
}
"#;
    assert_eq!(morgan.files["shop/cart.shd"], cart);
    assert!(morgan.files["app.shd"].starts_with("// The app.\ntype Todo = { title: Text, late: Bool }\n\nfn home()"), "{}", morgan.files["app.shd"]);
    assert!(morgan.files["app.shd"].ends_with("// The end.\n\nfn about(): Html {\n  <main>\"About\"</main>\n}\n"), "{}", morgan.files["app.shd"]);
    morgan.is_main(&mut w).await;
}

#[tokio::test]
async fn a_new_part_of_a_project_gets_a_file_of_its_own() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("shop/cart.shd", "fn cart.add(n: Int): Int { n + 1 }\n")]);
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    let line = |i: i32| format!("\nfn stock.of{i}(n: Int): Int {{ cart.add(n) + {i} }}\n");
    ada.add("stock.shd", &(0..12).map(line).collect::<String>());
    ada.save(&mut w, "Stock").await;

    let got = morgan.pull(&mut w, Bring::New).await;
    assert_eq!(morgan.files.keys().collect::<Vec<_>>(), ["app.shd", "shop/cart.shd", "stock.shd"]);
    assert!(got.new.len() == 1 && got.new[0].starts_with("new stock.shd: stock.of0, stock.of1, "), "{got:?}");
    morgan.is_main(&mut w).await;
    // The new file is one like the others from then on.
    ada.change("stock.shd", "+ 11 }", "+ 12 }");
    ada.add("app.shd", "\nfn stock.none(): Int { 0 }\n");
    ada.save(&mut w, "None").await;
    let got = morgan.pull(&mut w, Bring::New).await;
    assert_eq!((got.new, got.took), (vec!["stock.shd: stock.none".to_string()], vec!["stock.of11".to_string()]));
}

#[tokio::test]
async fn what_is_new_reads_as_the_rest_of_its_file() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("page.shd", "use todos.row\n\nfn page.one(t: Todo): Html { <main>{row(t)}</main> }\n")]);
    morgan.change("app.shd", "\n", "\r\n");
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    ada.add("app.shd", "\nfn page.two(t: Todo): Html { <main>{todos.row(t)}</main> }\n\nfn todos.item(t: Todo): Html { <li>{todos.row(t)}</li> }\n");
    ada.save(&mut w, "Two").await;

    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: todos.item", "page.shd: page.two"]));
    assert!(morgan.files["page.shd"].ends_with("\n\nfn page.two(t: Todo): Html {\n  <main>{row(t)}</main>\n}\n"), "{}", morgan.files["page.shd"]);
    let app = &morgan.files["app.shd"];
    assert!(app.ends_with("// The end.\r\n\r\nfn todos.item(t: Todo): Html {\r\n  <li>{todos.row(t)}</li>\r\n}\r\n"), "{app:?}");
    morgan.is_main(&mut w).await;
}

#[tokio::test]
async fn what_somebody_took_out_of_a_file_stays_out() {
    let mut w = world().await;
    let old = "fn old.one(): Int { 1 }\n\nfn old.two(): Int { 2 }\n";
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("old.shd", old), ("todos.shd", "fn todos.gone(): Int { 0 }\n")]);
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    morgan.change("old.shd", "fn old.one(): Int { 1 }\n\n", "");
    let gone = morgan.save(&mut w, "").await.gone;
    assert_eq!(gone, [(1, vec!["old.one".to_string()])]);
    // Or it goes away with its file, which was never pulled.
    morgan.remove("todos.shd");
    ada.add("app.shd", "\nfn old.three(): Int { 3 }\n");
    ada.save(&mut w, "Three").await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["old.shd: old.three"]));
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got::default());

    // Until somebody asks for it.
    morgan.remove("old.shd");
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got::default());
    ada.add("app.shd", "\nfn todos.none(): List<Todo> { [] }\n");
    ada.save(&mut w, "None").await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: todos.none"]));
    assert_eq!(morgan.pull(&mut w, Bring::All).await, got(&["app.shd: old.one, old.three, old.two, todos.gone"]));
    morgan.is_main(&mut w).await;

    // Deleted on main and written again by somebody else, it is new.
    w.edit("human:ada", EditRequest { deletes: vec!["old.two".into()], ..Default::default() }).await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await.took, ["old.two"]);
    w.edit("human:ada", EditRequest { source: Some("fn old.two(): Int { 22 }".into()), ..Default::default() }).await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: old.two"]));
}

#[tokio::test]
async fn what_a_file_had_that_is_gone_is_told_once_and_can_go_too() {
    let mut w = world().await;
    let old = "fn old.one(): Int { 1 }\n\nfn old.two(): Int { old.one() + 1 }\n\n/// About these.\ndoc old.all\n";
    let guide = ("docs/intro.md", "# Hello\n\nStart here.\n");
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("old.shd", old), guide]);
    assert_eq!(morgan.save(&mut w, "First").await.away, []);
    assert_eq!(morgan.left_of(&mut w, "old.shd").await, None, "it is there");

    morgan.remove("old.shd");
    morgan.remove("docs/intro.md");
    let has = |keys: &[&str]| keys.iter().map(|k| k.to_string()).collect::<Vec<_>>();
    let all = has(&["old.one", "old.two", "doc old.all"]);
    let told = [("docs/intro.md".to_string(), has(&["guide intro"])), ("old.shd".into(), all.clone())];
    let saved = morgan.save(&mut w, "").await;
    assert!(saved.edit.noop && saved.gone.is_empty());
    assert_eq!(saved.away, told);
    assert_eq!(morgan.save(&mut w, "").await.away, []);
    assert_eq!(morgan.left_of(&mut w, "old.shd").await, Some(all));
    assert_eq!(morgan.left_of(&mut w, "older.shd").await, None, "it never was");
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got::default());

    // What another file has now is no part of it.
    morgan.add("app.shd", "\nfn old.one(): Int { 11 }\n");
    morgan.save(&mut w, "Keep one").await;
    let rest = has(&["old.two", "doc old.all", "guide intro"]);
    assert_eq!(morgan.left_of(&mut w, "old.shd").await.as_deref(), Some(&rest[..2]));
    w.edit("human:morgan", without(&rest)).await;
    for file in ["old.shd", "docs/intro.md"] {
        assert_eq!(morgan.left_of(&mut w, file).await, Some(vec![]));
    }
    let map = w.envs.cb.doc_map("main").await.unwrap();
    assert!(map.guides.is_empty() && map.pages.is_empty() && w.has("old.one", "11").await);
    morgan.is_main(&mut w).await;
}

#[tokio::test]
async fn what_one_save_could_not_be_sure_of_the_next_one_tells() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("start.shd", "fn greet(): Text { \"Hi\" }\n")]);
    morgan.save(&mut w, "First").await;
    // By itself it could be a file that a change was written down in, and now another one.
    let own = "fn hello(): Text { \"Hello\" }\n";
    assert!(w.save(&morgan.folder, "start.shd", own).await.gone.is_empty());
    morgan.files.insert("start.shd".into(), own.into());
    assert_eq!(morgan.save(&mut w, "").await.gone, [(1, vec!["greet".to_string()])]);
    assert!(morgan.save(&mut w, "").await.gone.is_empty());
    // And what only a pull saw.
    morgan.change("app.shd", "fn todos.row(t: Todo): Html { <p>{t.title}</p> }\n", "");
    morgan.change("app.shd", "{todos.row(Todo { title: \"a\", late: false })}", "");
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got::default());
    assert_eq!(morgan.save(&mut w, "No rows").await.gone, [(0, vec!["todos.row".to_string()])]);
}

#[tokio::test]
async fn a_few_files_of_a_large_project_dont_get_the_rest_of_it() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP)]);
    morgan.save(&mut w, "First").await;
    // ada starts with a file of their own.
    let mut ada = Project::new(&w, "ada", &[("count.shd", "fn todos.count(all: List<Todo>): Int { List.length(all) }\n")]);
    ada.save(&mut w, "Count").await;
    assert_eq!(ada.pull(&mut w, Bring::New).await, Got { missing: 4, ..Default::default() });
    morgan.add("app.shd", "\nfn todos.first(all: List<Todo>): Option<Todo> { List.get(all, 0) }\n");
    morgan.save(&mut w, "First of them").await;
    assert_eq!(ada.pull(&mut w, Bring::New).await, Got { out: vec!["todos.first".into()], missing: 5, ..Default::default() });
    assert_eq!(ada.pull(&mut w, Bring::New).await, Got { missing: 5, ..Default::default() });
    // The one who has the rest gets it.
    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: todos.count"]));
    assert_eq!(ada.pull(&mut w, Bring::Changes).await, Got::default());
    assert_eq!(ada.pull(&mut w, Bring::All).await, got(&["count.shd: Todo, router, home, todos.row, todos.first"]));
    ada.is_main(&mut w).await;
}

#[tokio::test]
async fn a_new_one_that_uses_an_older_version_is_in_no_file() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP)]);
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    ada.add("app.shd", "\nfn todos.page(t: Todo): Html { <main>{todos.row(t)}</main> }\n\nfn todos.other(): Int { 1 }\n");
    ada.save(&mut w, "A page").await;
    morgan.change("app.shd", "todos.row(t: Todo)", "todos.row(t: Todo, big: Bool)");
    morgan.change("app.shd", "late: false })", "late: false }, true)");
    assert_eq!(morgan.save(&mut w, "Big rows").await.edit.todos.len(), 1);
    let new = got(&["app.shd: todos.other"]);
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got { behind: vec!["todos.page: todos.row".into()], ..new });
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got::default());
    // It fits again, and comes.
    ada.pull(&mut w, Bring::New).await;
    ada.change("app.shd", "<main>{todos.row(t)}</main>", "<main>{todos.row(t, false)}</main>");
    ada.save(&mut w, "Small ones").await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: todos.page"]));
    morgan.is_main(&mut w).await;
}

#[tokio::test]
async fn guides_and_assets_come_with_the_code() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP), ("help/start.md", "# Start\n")]);
    morgan.save(&mut w, "First").await;
    let (logo, mark) = (b"<svg xmlns=\"http://www.w3.org/2000/svg\"></svg>".to_vec(), b"<svg xmlns=\"http://www.w3.org/2000/svg\"><g/></svg>".to_vec());
    let guides = [("README".to_string(), "# To do".to_string()), ("more".to_string(), "# More".to_string())];
    let source = "asset logo = \"logo.svg\"\n\nasset todos.mark = \"mark/logo.svg\"\n";
    let assets = vec![("logo.svg".to_string(), logo.clone()), ("mark/logo.svg".to_string(), mark.clone())];
    w.edit("human:ada", EditRequest { source: Some(source.into()), assets, guides: guides.into_iter().collect(), ..Default::default() }).await;

    assert_eq!(morgan.pull(&mut w, Bring::New).await, got(&["app.shd: logo, todos.mark", "new README.md: ", "new help/more.md: "]));
    assert_eq!((&*morgan.files["README.md"], &*morgan.files["help/more.md"]), ("# To do\n", "# More\n"));
    let app = &morgan.files["app.shd"];
    let named = |name: &str| app.lines().find_map(|l| l.strip_prefix(&format!("asset {name} = "))).unwrap().trim_matches('"').to_string();
    let bytes = |path: &str| morgan.assets.iter().find(|(p, _)| p == path).map(|(_, bytes)| bytes.clone());
    assert_ne!(named("logo"), named("todos.mark"));
    assert_eq!((bytes(&named("logo")), bytes(&named("todos.mark"))), (Some(logo), Some(mark)));
    morgan.is_main(&mut w).await;
}

#[tokio::test]
async fn renamed_is_not_new() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP)]);
    morgan.save(&mut w, "First").await;
    w.edit("human:ada", EditRequest { renames: vec![("todos.row".into(), "todos.line".into())], ..Default::default() }).await;
    assert_eq!(morgan.pull(&mut w, Bring::New).await, Got { took: vec!["home".into(), "todos.row".into()], ..Default::default() });
    morgan.is_main(&mut w).await;
    // Changed on both sides, it stays what it was here, and doesn't come a second time.
    w.edit("human:ada", EditRequest { renames: vec![("todos.line".into(), "todos.item".into())], ..Default::default() }).await;
    morgan.change("app.shd", "<p>{t.title}</p>", "<li>{t.title}</li>");
    let got = morgan.pull(&mut w, Bring::New).await;
    assert_eq!((got.new.len(), got.both), (0, vec!["todos.line".to_string()]));
}

#[tokio::test]
async fn one_that_both_wrote_stays_as_the_file_has_it() {
    let mut w = world().await;
    let mut morgan = Project::new(&w, "morgan", &[("app.shd", APP)]);
    morgan.save(&mut w, "First").await;
    let mut ada = Project::clone(&mut w, "ada").await;
    ada.add("app.shd", "\nfn todos.many(): Int { 2 }\n\nfn todos.few(): Int { 1 }\n");
    ada.save(&mut w, "Many").await;
    morgan.add("app.shd", "\nfn todos.many(): Int { 3 }\n");
    let got = morgan.pull(&mut w, Bring::New).await;
    assert_eq!((got.new, got.both), (vec!["app.shd: todos.few".to_string()], vec!["todos.many".to_string()]));
    assert!(morgan.files["app.shd"].contains("fn todos.many(): Int { 3 }"));
}
