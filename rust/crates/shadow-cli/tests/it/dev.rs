//! `shadow dev`: what a terminal says and a browser gets while somebody writes files.

use std::io::{BufRead, BufReader};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// What is waited for takes less than a second. A busy machine has more time.
const MOST: Duration = Duration::from_secs(60);

fn shadow(work: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
    c.args(args).current_dir(work).env("SHADOW_HOME", work.join(".shadow")).env("SHADOW_CACHE_DIR", work.join("cache")).env("NO_COLOR", "1");
    c
}

/// What a command says, and whether it went well.
fn run(work: &Path, args: &[&str]) -> (bool, String) {
    let o = shadow(work, args).output().unwrap();
    (o.status.success(), format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr)))
}

fn ok(work: &Path, args: &[&str]) -> String {
    let (well, said) = run(work, args);
    assert!(well, "shadow {}: {said}", args.join(" "));
    said
}

fn project(files: &[(&str, &str)]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    ok(dir.path(), &["init", "--no-app"]);
    for (name, text) in files {
        write(dir.path(), name, text);
    }
    dir
}

fn write(work: &Path, name: &str, text: &str) {
    std::fs::write(work.join(name), text).unwrap();
}

/// `shadow dev`, while it runs.
struct Dev {
    child: Child,
    lines: Receiver<String>,
    url: String,
}

impl Dev {
    fn start(work: &Path, args: &[&str]) -> Dev {
        let mut child = shadow(work, &[&["dev", "--port", "0"], args].concat()).stdout(Stdio::piped()).stderr(Stdio::inherit()).spawn().unwrap();
        let (to, lines) = channel();
        let out = BufReader::new(child.stdout.take().unwrap());
        std::thread::spawn(move || out.lines().map_while(Result::ok).try_for_each(|l| to.send(l)));
        let mut dev = Dev { child, lines, url: String::new() };
        dev.url = dev.until("Ctrl-C to stop").split(' ').next().unwrap().to_string();
        dev
    }

    /// What it says, up to the line that has this.
    fn until(&self, what: &str) -> String {
        let (began, mut said) = (Instant::now(), String::new());
        while let Ok(line) = self.lines.recv_timeout(MOST.saturating_sub(began.elapsed())) {
            said += &format!("{line}\n");
            if line.contains(what) {
                return said;
            }
        }
        panic!("it never said {what:?}, but:\n{said}")
    }

    /// What a browser gets, after the status.
    async fn page(&self, path: &str) -> String {
        let ask = reqwest::Client::new().get(format!("{}{path}", self.url)).header("accept", "text/html,*/*;q=0.8");
        let got = ask.send().await.unwrap();
        format!("{} {}", got.status().as_u16(), got.text().await.unwrap())
    }

    /// Ctrl-C. What it says before it ends.
    #[cfg(unix)]
    fn stop(mut self) -> String {
        assert!(Command::new("kill").args(["-INT", &self.child.id().to_string()]).status().unwrap().success());
        let said = self.lines.iter().collect::<Vec<_>>().join("\n");
        assert!(self.child.wait().unwrap().success());
        said
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

const APP: &str = r#"fn hello(name: Text): Text { "Hello, ${name}!" }
test hello.works { hello("you") == "Hello, you!" }

fn home(): Html { <h1>{hello("you")}</h1> }
fn router(): Router { Router.routes([Route.get("/", home)]) }
"#;

#[tokio::test]
async fn a_page_follows_its_file_and_the_project_does_not() {
    let dir = project(&[("app.shd", APP)]);
    let work = dir.path();
    let main = || std::fs::read_to_string(work.join(".shadow/store/refs/ns/main")).unwrap();
    let before = main();
    let dev = Dev::start(work, &[]);
    assert_eq!(dev.until("definitions"), "\n✓ app.shd  4 definitions, 1 test passes\n");
    assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));

    // The page is there as it was, with what is wrong now.
    write(work, "app.shd", &APP.replace("{hello(", "{helo("));
    let said = dev.until("stays");
    assert!(said.contains("✗ app.shd\nerror[S0201]: unknown name `helo`") && said.contains("--> app.shd:4:24"), "{said}");
    assert!(said.ends_with("\nThe page stays as it was.\n"), "{said}");
    let page = dev.page("/").await;
    assert!(page.contains("<h1>Hello, you!</h1>") && page.contains("unknown name `helo`"), "{page}");

    // It shows what a test finds wrong.
    write(work, "app.shd", &APP.replace("Hello, $", "Hi, $"));
    let said = dev.until("is \"Hi, you!\"");
    assert!(said.contains("✓ app.shd  ~ hello\n") && said.contains("✗ 1 test fails\n  hello.works: "), "{said}");
    let page = dev.page("/").await;
    assert!(page.contains("<h1>Hi, you!</h1>") && !page.contains("unknown name"), "{page}");
    write(work, "app.shd", &APP.replace("Hello, ", "Hi, "));
    assert!(dev.until("pass").contains("✓ app.shd  ~ hello.works\n"));

    assert_eq!(main(), before);
    #[cfg(unix)]
    assert_eq!(dev.stop(), "\napp.shd isn't saved yet: shadow save");
}

#[tokio::test]
async fn an_environment_with_a_schedule_shows_the_pages_too() {
    let dir = project(&[("app.shd", APP), ("nightly.shd", "fn tick(): Unit { () }\n")]);
    let work = dir.path();
    ok(work, &["save"]);
    ok(work, &["env", "set", "dev", "--schedule", "nightly=daily at 03:00 UTC=tick"]);
    let dev = Dev::start(work, &[]);
    dev.until("definition");
    assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));
}

#[tokio::test]
async fn files_that_need_each_other_work_together() {
    let more = APP.replace("home)]", "home), Route.get(\"/about\", about)]");
    let dir = project(&[("app.shd", &more)]);
    let work = dir.path();
    let dev = Dev::start(work, &[]);
    assert!(dev.until("nothing to show yet").contains("unknown name `about`"));
    write(work, "about.shd", "fn about(): Html { <p>{hello(\"us\")}</p> }\n");
    let said = dev.until("✓ about.shd");
    assert!(said.contains("✓ app.shd  + hello, hello.works, home, router\n"), "{said}");
    assert!(dev.page("/about").await.contains("<p>Hello, us!</p>"));

    // A file whose other half has an error waits for it, and only the error is told.
    write(work, "app.shd", &more.replace("{hello(\"you\")}", "{hello(team())}"));
    assert!(dev.until("stays").contains("unknown name `team`"));
    write(work, "about.shd", "fn about(): Html { <p>{hello(team())}</p> }\n\nfn team(): Text { 5 }\n");
    let said = dev.until("app.shd waits for about.shd");
    assert!(said.contains("✗ about.shd\nerror[S0302]") && !said.contains("unknown name"), "{said}");
    assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));
    write(work, "about.shd", "fn about(): Html { <p>{hello(team())}</p> }\n\nfn team(): Text { \"all of us\" }\n");
    dev.until("✓ about.shd");
    assert!(dev.page("/").await.contains("<h1>Hello, all of us!</h1>"));

    // Nothing says `about` any more.
    std::fs::remove_file(work.join("about.shd")).unwrap();
    assert!(dev.until("stays").contains("unknown name"));
    write(work, "app.shd", APP);
    dev.until("✓ app.shd");
    assert!(dev.page("/about").await.starts_with("404"));
}

const TODOS: &str = r#"type Todo = { title: Text }
table todos: Table<Int, Todo>
fn add(): Text / {Db} { Table.put(todos, Table.count(todos), Todo { title: "milk" }); "added" }
fn home(): Html / {Db} { <ul>{List.map(Table.rows(todos), fn(t) => <li>{t.title}</li>)}</ul> }
fn router(): Router { Router.routes([Route.get("/", home), Route.get("/add", add)]) }
"#;

#[tokio::test]
async fn rows_stay_as_long_as_the_code_can_read_them() {
    let dir = project(&[("app.shd", TODOS)]);
    let work = dir.path();
    let dev = Dev::start(work, &[]);
    dev.until("definitions");
    dev.page("/add").await;
    write(work, "app.shd", &TODOS.replace("title: Text }", "title: Text, by: Option<Text> }").replace("\"milk\" }", "\"milk\", by: None }"));
    dev.until("✓ app.shd");
    assert!(dev.page("/").await.contains("<li>milk</li>"));
    let ranked = TODOS.replace("title: Text }", "title: Text, rank: Int }").replace("\"milk\" }", "\"milk\", rank: 1 }");
    write(work, "app.shd", &ranked);
    let said = dev.until("stays");
    assert!(said.contains("no migration leads from its row to the new Todo") && said.contains("`shadow dev --empty`"), "{said}");
    drop(dev);

    // They are there the next time, until somebody wants none.
    let dev = Dev::start(work, &[]);
    assert!(dev.until("nothing to show yet").contains("shadow dev --empty"));
    drop(dev);
    let dev = Dev::start(work, &["--empty"]);
    dev.until("definitions");
    assert!(dev.page("/").await.contains("<ul></ul>"));
    // Nobody else's environment knows of it.
    assert!(!ok(work, &["env", "show", "dev"]).contains("todos"));
}

#[tokio::test]
async fn what_can_not_be_undone_is_allowed_once_for_the_folder() {
    let app = APP
        .replace("fn home(): Html {", "origin mail = \"https://mail.example\"\nfn home(): Html / {Net<mail>} {")
        .replace("<h1>{hello(", "let _r = if hello(\"x\") == \"\" { Http.send(mail, Request.get(\"/\")) |> Result.isOk } else { false }; <h1>{hello(");
    let dir = project(&[("app.shd", &app)]);
    let work = dir.path();
    let dev = Dev::start(work, &[]);
    let said = dev.until("nothing to show yet");
    assert!(said.contains("shadow dev --grant 'Net<https://mail.example>'"), "{said}");
    drop(dev);
    for args in [&["--grant", "Net<https://mail.example>"][..], &[]] {
        let dev = Dev::start(work, args);
        dev.until("definitions");
        assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));
    }
}

#[tokio::test]
async fn what_others_save_shows_too() {
    let dir = project(&[("app.shd", APP)]);
    let work = dir.path();
    ok(work, &["save", "app.shd"]);
    let dev = Dev::start(work, &["app.shd"]);
    dev.until("definitions");
    let theirs = work.join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    write(
        &theirs,
        "hello.shd",
        "fn hello(name: Text): Text { \"Hello, ${name}!\" ++ \" Welcome.\" }\ntest hello.works { hello(\"you\") == \"Hello, you! Welcome.\" }\n",
    );
    ok(work, &["save", "theirs/hello.shd", "--as", "human:ada"]);
    let said = dev.until("shadow pull app.shd");
    assert!(said.contains("main is now ") && said.contains("hello") && said.contains("ada"), "{said}");
    assert!(dev.page("/").await.contains("<h1>Hello, you! Welcome.</h1>"));
    // It is only this file that the app is written in, and it is saved.
    #[cfg(unix)]
    assert_eq!(dev.stop(), "");
}

/// Somebody who switches in another terminal sees that branch.
#[tokio::test]
async fn it_goes_along_to_another_branch() {
    let dir = project(&[("app.shd", APP)]);
    let work = dir.path();
    ok(work, &["save"]);
    ok(work, &["switch", "formal"]);
    write(work, "app.shd", &APP.replace("Hello, ${name}!", "Good day, ${name}!"));
    ok(work, &["save"]);
    ok(work, &["switch", "main"]);

    let dev = Dev::start(work, &[]);
    dev.until("1 test passes");
    assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));
    ok(work, &["switch", "formal"]);
    let said = dev.until("1 test fails");
    assert!(said.contains("✓ You work on formal now, at "), "{said}");
    assert!(dev.page("/").await.contains("<h1>Good day, you!</h1>"));
    // What is written from now on is about that branch, and what isn't saved comes back with it.
    write(work, "more.shd", "fn more(): Int { 1 }\n");
    dev.until("+ more");
    ok(work, &["switch", "main"]);
    let said = dev.until("1 test passes");
    assert!(said.contains("✓ You work on main now, at ") && !said.contains("more"), "{said}");
    assert!(dev.page("/").await.contains("<h1>Hello, you!</h1>"));
    ok(work, &["switch", "formal"]);
    dev.until("1 test fails");
    #[cfg(unix)]
    assert!(dev.stop().contains("more.shd isn't saved yet: shadow save"));
}

#[tokio::test]
async fn what_the_branch_left_on_an_older_version_goes_on_so_until_it_fits() {
    let sums = "fn total(xs: List<Int>): Text { Int.toText(List.fold(xs, 0, fn(a, b) => a + b)) }\n";
    let app = "fn home(): Html { <p>{total([1, 2])}</p> }\nfn router(): Router { Router.routes([Route.get(\"/\", home)]) }\n";
    let dir = project(&[("sums.shd", sums), ("app.shd", app)]);
    let work = dir.path();
    ok(work, &["save", "sums.shd", "app.shd"]);
    write(work, "sums.shd", "fn total(xs: List<Text>): Text { Text.join(xs, \"+\") }\n");
    let said = ok(work, &["save", "sums.shd"]);
    assert!(said.contains("! home still uses the old version: mismatched types, expected `List<Text>`, found `List<Int>`"), "{said}");

    // It reads every file, so it knows where that is.
    let why = "! home still uses the old version: mismatched types, expected `Text`, found `Int` (line 1, col 30)";
    let dev = Dev::start(work, &[]);
    dev.until(why);
    assert!(dev.page("/").await.contains("<p>3</p>"));
    write(work, "app.shd", &app.replace("[1, 2]", "[\"1\", \"2\"]"));
    dev.until("✓ app.shd  ~ home");
    assert!(dev.page("/").await.contains("<p>1+2</p>"));
    // Said once, and again when it is so again.
    write(work, "app.shd", app);
    dev.until(why);
    assert!(dev.page("/").await.contains("<p>3</p>"));
}

#[tokio::test]
async fn it_has_the_routes_and_settings_of_the_projects_own_environment() {
    let app = "fn hello(): Html / {Config} { <h1>{Option.withDefault(Config.get(\"greeting\"), \"Hello\")}</h1> }\n";
    let dir = project(&[("app.shd", app)]);
    let work = dir.path();
    let dev = Dev::start(work, &["--config", "greeting=Good evening"]);
    let said = dev.until("nothing to show yet");
    assert!(said.contains("Route.get(\"/\", hello)"), "{said}");
    // Whoever has none in the code gives them to `dev`, and need not start again.
    ok(work, &["env", "set", "dev", "--route", "GET /=hello"]);
    dev.until("✓ the page shows the newest version");
    assert!(dev.page("/").await.contains("<h1>Good evening</h1>"));
    ok(work, &["env", "set", "dev", "--route", "GET /hello=hello", "--unroute", "GET /"]);
    let began = Instant::now();
    while !dev.page("/hello").await.starts_with("200") {
        assert!(began.elapsed() < MOST);
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(dev.page("/").await.starts_with("404"));
}

#[test]
fn it_says_why_it_does_not_start() {
    let dir = project(&[("app.shd", APP), ("guide.md", "# Guide\n")]);
    let work = dir.path();
    let refused = |args: &[&str]| {
        let (well, said) = run(work, args);
        assert!(!well, "{said}");
        said
    };
    assert!(refused(&["dev", "guide.md"]).contains("guide.md is a guide, and not part of what is served"));
    assert!(refused(&["dev", "nope.shd"]).contains("could not read nope.shd"));
    assert!(refused(&["dev", "--empty", "--db", "sqlite:x.db"]).contains("--empty is for the database that `shadow dev` keeps itself"));
    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = taken.local_addr().unwrap().port().to_string();
    assert!(refused(&["dev", "--port", &port]).contains(&format!("port {port} is taken")));
    let dev = Dev::start(work, &[]);
    assert!(refused(&["dev"]).contains(&format!("`shadow dev` runs here already: {}", dev.url)));
}
