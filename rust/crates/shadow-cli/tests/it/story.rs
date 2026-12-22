//! The promise of 1.x (docs/compatibility.md), held to an app. `corpus/projects/<version>/story.txt`
//! is the life of one: the commands it was made with, what it was asked and what it answered. This
//! build plays each story twice. Once it goes on from the store and the database that the version
//! left in that folder. Once it starts from nothing, with the source alone, on SQLite and on Postgres.
//! What the app answers stays the same, to the letter.
//!
//! `SHADOW_WRITE_STORY=1 cargo test -p shadow-cli --test it write_the_story` plays this version's
//! from the start and writes what it answers, and the store and the database at its line `saved`
//! (rust/corpus/README.md). A version that was released is not written again.

use crate::saved::copy;
use crate::sql::Srv;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

fn projects() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/projects")
}

/// A request of a story, with the answer it got.
#[derive(Default, Clone)]
struct Ask {
    line: usize,
    what: String,
    headers: Vec<(String, String)>,
    body: String,
    /// Ask until the answer holds this.
    until: Option<String>,
    answer: Vec<String>,
}

enum Step {
    Note(String),
    Command(usize, String),
    Ask(Ask),
}

/// The steps of a story: `$` commands, `>` requests with their `<` answers, and everything else as it is.
fn read(text: &str) -> Vec<Step> {
    let mut steps = vec![];
    let mut lines = text.lines().enumerate().map(|(i, l)| (i + 1, l)).peekable();
    let mut until = None;
    while let Some((n, l)) = lines.next() {
        if let Some(c) = l.strip_prefix("$ ") {
            steps.push(Step::Command(n, c.to_string()));
        } else if let Some(t) = l.strip_prefix("~ ") {
            until = Some(t.to_string());
        } else if let Some(what) = l.strip_prefix("> ") {
            let mut ask = Ask { line: n, what: what.to_string(), until: until.take(), ..Default::default() };
            let mut body: Option<Vec<&str>> = None;
            while let Some((_, l)) = lines.next_if(|(_, l)| l.starts_with('>')) {
                let l = l.strip_prefix("> ").unwrap_or("");
                match &mut body {
                    Some(b) => b.push(l),
                    None if l.is_empty() => body = Some(vec![]),
                    None => {
                        let (name, value) = l.split_once(": ").unwrap_or_else(|| panic!("line {n}: a header is `name: value`: {l}"));
                        ask.headers.push((name.to_string(), value.to_string()));
                    }
                }
            }
            // The lines of a form with files end as HTTP wants them to.
            let form = ask.headers.iter().any(|(_, v)| v.starts_with("multipart/"));
            ask.body = body.unwrap_or_default().join(if form { "\r\n" } else { "\n" });
            while let Some((_, l)) = lines.next_if(|(_, l)| l.starts_with('<')) {
                ask.answer.push(l.to_string());
            }
            steps.push(Step::Ask(ask));
        } else {
            steps.push(Step::Note(l.to_string()));
        }
    }
    steps
}

/// The story as text again, with the answers its steps hold now.
fn write(steps: &[Step]) -> String {
    let mut out = String::new();
    let mut line = |l: &str| {
        out.push_str(l);
        out.push('\n');
    };
    for s in steps {
        match s {
            Step::Note(l) => line(l),
            Step::Command(_, c) => line(&format!("$ {c}")),
            Step::Ask(a) => {
                if let Some(t) = &a.until {
                    line(&format!("~ {t}"));
                }
                line(&format!("> {}", a.what));
                a.headers.iter().for_each(|(k, v)| line(&format!("> {k}: {v}")));
                if !a.body.is_empty() {
                    line(">");
                    a.body.lines().for_each(|l| line(format!("> {l}").trim_end()));
                    if a.body.ends_with('\n') {
                        line(">");
                    }
                }
                a.answer.iter().for_each(|l| line(l));
            }
        }
    }
    out
}

/// The words of a command: apart at spaces, but not inside double quotes.
fn words(line: &str) -> Vec<String> {
    let mut quoted = false;
    let mut all = vec![String::new()];
    for c in line.chars() {
        match c {
            '"' => quoted = !quoted,
            ' ' if !quoted => all.push(String::new()),
            c => all.last_mut().unwrap().push(c),
        }
    }
    all.retain(|w| !w.is_empty());
    all
}

/// Where a story is played: a folder with a workspace, a registry of its libraries, and a database.
struct Stage {
    /// The line of the story that is being played.
    line: usize,
    dir: tempfile::TempDir,
    db: String,
    server: Option<Srv>,
    client: reqwest::Client,
}

impl Stage {
    fn new(db: Option<String>) -> Stage {
        let dir = tempfile::tempdir().unwrap();
        let db = db.unwrap_or_else(|| format!("sqlite:{}", dir.path().join("app.db").display()));
        let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).no_proxy().build().unwrap();
        Stage { line: 0, dir, db, server: None, client }
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn shadow(&self, cwd: &Path, args: &[String], input: Option<&str>) -> String {
        let mut child = Command::new(env!("CARGO_BIN_EXE_shadow"))
            .current_dir(cwd)
            .env("SHADOW_HOME", cwd.join(".shadow"))
            .env("SHADOW_REGISTRY", self.dir.path().join("registry"))
            .env("NO_COLOR", "1")
            .env_remove("SHADOW_STORE")
            .env_remove("SHADOW_STD_SOURCE")
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(input.unwrap_or("").as_bytes()).unwrap();
        let o = child.wait_with_output().unwrap();
        let out = format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr));
        assert!(o.status.success(), "line {}: shadow {}: {out}", self.line, args.join(" "));
        out
    }

    /// Publishes the libraries that the project brings, each in a workspace of its own.
    fn publish(&self, libs: &Path) {
        std::fs::create_dir_all(self.dir.path().join("registry")).unwrap();
        for e in std::fs::read_dir(libs).into_iter().flatten() {
            let file = e.unwrap().path();
            let name = format!("shadowlang/{}", file.file_stem().unwrap().to_str().unwrap());
            let lib = self.dir.path().join(&name);
            std::fs::create_dir_all(&lib).unwrap();
            let source = file.to_str().unwrap();
            for c in [&["init"][..], &["lib", "name", &name], &["edit", source], &["lib", "publish", &name, "0.1.0"]] {
                self.shadow(&lib, &c.iter().map(|s| s.to_string()).collect::<Vec<_>>(), None);
            }
        }
    }

    fn stop(&mut self) {
        if let Some(s) = self.server.take() {
            s.stop();
        }
    }

    fn command(&mut self, line: &str) {
        let (line, input) = line.split_once(" < ").map_or((line, None), |(l, i)| (l, Some(i)));
        let mut args = words(line);
        let work = self.work();
        match args[0].as_str() {
            "stop" => self.stop(),
            "serve" => {
                self.stop();
                let mut more = args.split_off(2);
                for (flag, file) in [("--env-key-file", ".shadow/env-keys/live.key"), ("--master-key-file", "master.key")] {
                    more.extend([flag.to_string(), work.join(file).to_str().unwrap().to_string()]);
                }
                self.server = Some(Srv::with(&args[1], &work, &self.db, &more));
            }
            // What is saved already changes nothing.
            "same" => {
                let was = self.shadow(&work, &["branches".into()], None);
                self.shadow(&work, &args[1..], None);
                assert_eq!(
                    self.shadow(&work, &["branches".into()], None),
                    was,
                    "line {}: `shadow {}` made something else of the same source",
                    self.line,
                    args[1..].join(" ")
                );
            }
            _ => drop(self.shadow(&work, &args, input)),
        }
    }

    /// Leaves the workspace as it is in the project's folder.
    fn save(&self, project: &Path) {
        for old in ["store", "keys"] {
            let _ = std::fs::remove_dir_all(project.join(old));
        }
        let (shadow, dir) = (self.work().join(".shadow"), self.dir.path());
        copy(&shadow.join("store"), &project.join("store"));
        std::fs::remove_dir_all(project.join("store/testcache")).unwrap();
        std::fs::create_dir_all(project.join("keys")).unwrap();
        copy(&shadow.join("env-keys/live.key"), &project.join("keys/live.key"));
        copy(&self.work().join("master.key"), &project.join("keys/master.key"));
        // The newest rows are in a file beside the database until they are put in.
        let db = shadow_db::open_database(&self.db, &[&shadow_db_sqlite::DRIVER], None, None).unwrap();
        db.connect().unwrap().inspect("PRAGMA wal_checkpoint(TRUNCATE)").unwrap();
        db.close().unwrap();
        copy(&dir.join("app.db"), &project.join("app.db"));
    }

    /// What the app answers: the status, the headers that its code decides on, and the body. What
    /// the server adds by itself may be another one in another version.
    async fn answer(&self, a: &Ask) -> Vec<String> {
        let (method, path) = a.what.split_once(' ').unwrap();
        let url = self.server.as_ref().unwrap_or_else(|| panic!("line {}: no server is running", a.line)).url(path);
        let mut request = self.client.request(method.parse().unwrap(), url).body(a.body.clone());
        for (k, v) in &a.headers {
            request = request.header(k, v);
        }
        let r = request.send().await.unwrap_or_else(|e| panic!("line {}: {}: {e}", a.line, a.what));
        let mut out = vec![format!("< {}", r.status().as_u16())];
        let page = r.headers().get("content-type").is_some_and(|t| t.to_str().unwrap().starts_with("text/html"));
        let stream = !r.headers().contains_key("content-length");
        let mut headers: Vec<String> = vec![];
        for (k, v) in r.headers() {
            let v = v.to_str().unwrap();
            headers.push(match k.as_str() {
                "date" | "content-length" | "transfer-encoding" | "vary" | "x-content-type-options" => continue,
                // What a stream needs on its way.
                "cache-control" | "x-accel-buffering" if stream => continue,
                k if k.starts_with("x-shadow-") => continue,
                // An id that nobody asked for is a new one each time.
                "x-request-id" if !a.headers.iter().any(|(k, _)| k == "x-request-id") => continue,
                // A page has the script and the style of the version that serves it.
                "etag" if page => continue,
                "content-security-policy" => match v.split("; ").find(|d| d.starts_with("frame-ancestors")) {
                    Some(d) => format!("< {k}: {d}"),
                    None => continue,
                },
                k => format!("< {k}: {v}"),
            });
        }
        headers.sort();
        out.extend(headers);
        let mut body = self.body(r, a).await;
        if page && let (Some(from), Some(to)) = (body.find("</title>"), body.find("</head>")) {
            body.replace_range(from + "</title>".len()..to, "");
        }
        if !body.is_empty() {
            out.push("<".into());
            out.extend(body.split('\n').map(|l| format!("< {l}").trim_end().to_string()));
        }
        out
    }

    /// The body of an answer. One that doesn't end by itself is read up to the line that is waited for.
    async fn body(&self, mut r: reqwest::Response, a: &Ask) -> String {
        let mut all = vec![];
        let more = async {
            while let Some(part) = r.chunk().await.unwrap() {
                all.extend(part);
                if let Some(t) = &a.until
                    && let Some(at) = String::from_utf8_lossy(&all).find(t.as_str())
                    && let Some(end) = all[at..].iter().position(|b| *b == b'\n')
                {
                    all.truncate(at + end);
                    return;
                }
            }
        };
        assert!(tokio::time::timeout(Duration::from_secs(60), more).await.is_ok(), "line {}: {} doesn't end", a.line, a.what);
        String::from_utf8(all).unwrap()
    }

    /// Plays the steps, and gives back what each request answers now.
    async fn play(&mut self, steps: &[Step], mut saved: impl FnMut(&mut Stage)) -> Vec<Vec<String>> {
        let mut answers = vec![];
        for s in steps {
            match s {
                Step::Note(_) => {}
                Step::Command(_, c) if c == "saved" => saved(self),
                Step::Command(n, c) => {
                    self.line = *n;
                    self.command(c);
                }
                Step::Ask(a) => {
                    let start = Instant::now();
                    let mut now = self.answer(a).await;
                    while a.until.as_ref().is_some_and(|t| !now.iter().any(|l| l.contains(t))) && start.elapsed() < Duration::from_secs(60) {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                        now = self.answer(a).await;
                    }
                    answers.push(now);
                }
            }
        }
        self.stop();
        answers
    }
}

/// Whether an answer is what it was. What Shadowlang itself finds wrong with a request it may say
/// in better words, so for those the code counts, not the message.
fn same(then: &[String], now: &[String]) -> bool {
    let code = |l: &String| l.split_once(",\"message\":").map_or(l.clone(), |(code, _)| code.to_string());
    let its_own = matches!(then[0].as_str(), "< 400" | "< 405");
    if its_own { then.iter().map(code).eq(now.iter().map(code)) } else { then == now }
}

fn compare(name: &str, steps: &[Step], from: usize, now: &[Vec<String>]) {
    let asks: Vec<&Ask> = steps.iter().filter_map(|s| if let Step::Ask(a) = s { Some(a) } else { None }).skip(from).collect();
    assert_eq!(asks.len(), now.len());
    let other: Vec<String> = (asks.iter().zip(now).filter(|(a, now)| !same(&a.answer, now)))
        .map(|(a, now)| format!("{name}/story.txt:{}: {}\n--- then\n{}\n--- now\n{}", a.line, a.what, a.answer.join("\n"), now.join("\n")))
        .collect();
    assert!(
        other.is_empty(),
        "{} of {} answers are not what they were. From 1.0.0 on, that breaks what docs/compatibility.md promises. Until then, a change that means to can write \
         the story again (rust/corpus/README.md).\n\n{}",
        other.len(),
        asks.len(),
        other.join("\n\n")
    );
}

/// The projects with a story, each with its folder's name.
fn stories() -> Vec<(String, PathBuf, Vec<Step>)> {
    let mut all: Vec<_> = (std::fs::read_dir(projects()).unwrap().map(|e| e.unwrap().path()))
        .filter(|p| p.join("story.txt").exists())
        .map(|p| (p.file_name().unwrap().to_str().unwrap().to_string(), p.clone(), read(&std::fs::read_to_string(p.join("story.txt")).unwrap())))
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    let version = env!("CARGO_PKG_VERSION");
    assert!(all.iter().any(|(name, ..)| name == version), "{version} has no story: rust/corpus/README.md says how to write it");
    all
}

/// The project's source and libraries on a new stage.
fn stage(project: &Path, db: Option<String>) -> Stage {
    let stage = Stage::new(db);
    copy(project, &stage.work());
    for made in ["store", "keys", "app.db"] {
        let p = stage.work().join(made);
        let _ = if p.is_dir() { std::fs::remove_dir_all(&p) } else { std::fs::remove_file(&p) };
    }
    stage
}

/// Writes the story of this version: its answers, and what it leaves for later ones.
#[tokio::test(flavor = "multi_thread")]
async fn write_the_story() {
    if std::env::var_os("SHADOW_WRITE_STORY").is_none() {
        return;
    }
    let project = projects().join(env!("CARGO_PKG_VERSION"));
    std::fs::write(project.join("examples.shd"), crate::examples::program()).unwrap();
    let mut steps = read(&std::fs::read_to_string(project.join("story.txt")).unwrap());
    let mut on = stage(&project, None);
    on.publish(&project.join("libs"));
    let answers = on.play(&steps, |on| on.save(&project)).await;
    let asks = steps.iter_mut().filter_map(|s| if let Step::Ask(a) = s { Some(a) } else { None });
    asks.zip(answers).for_each(|(a, now)| a.answer = now);
    std::fs::write(project.join("story.txt"), write(&steps)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_goes_on_from_what_a_version_left() {
    for (name, project, steps) in stories() {
        let mut on = stage(&project, None);
        copy(&project.join("store"), &on.work().join(".shadow/store"));
        copy(&project.join("keys/live.key"), &on.work().join(".shadow/env-keys/live.key"));
        copy(&project.join("keys/master.key"), &on.work().join("master.key"));
        copy(&project.join("app.db"), &on.dir.path().join("app.db"));
        let at = steps.iter().position(|s| matches!(s, Step::Command(_, c) if c == "saved")).unwrap() + 1;
        let before = steps[..at].iter().filter(|s| matches!(s, Step::Ask(_))).count();
        let now = on.play(&steps[at..], |_| {}).await;
        compare(&name, &steps, before, &now);
    }
}

async fn made_again(db: impl Fn() -> Option<String>) {
    for (name, project, steps) in stories() {
        let mut on = stage(&project, db());
        on.publish(&project.join("libs"));
        let now = on.play(&steps, |_| {}).await;
        compare(&name, &steps, 0, &now);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_made_again_from_its_source_does_the_same() {
    made_again(|| None).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn a_project_made_again_does_the_same_on_postgres() {
    if std::env::var_os("SHADOW_TEST_POSTGRES").is_some() {
        made_again(crate::sql::postgres).await;
    }
}
