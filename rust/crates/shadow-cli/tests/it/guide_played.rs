//! docs/getting-started.md, played from top to bottom as a reader would: its commands are typed in
//! their order, its code goes into the files that it names, and the output that it shows has to be
//! what the commands print. Names of versions, hashes and times may differ.

use crate::agents;
use regex::Regex;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const ROOT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../..");
/// What is waited for takes about a second. A busy machine has more time.
const MOST: Duration = Duration::from_secs(60);

/// The Hub that the guide uses. Here one for the project alone stands in for it, `shadow hub serve`,
/// and a key in a file for the reader's passkey.
const HUB: &str = "https://shadowlang-hub.fly.dev";
/// Lines that only the Hub that has many projects makes a command print.
const ONLY_THERE: [&str; 1] = ["no server runs it yet, add one:"];

/// Commands that are only there to be read: they need the internet, an account, a bucket or a security
/// key, or stand for what a reader would write themselves. By how the block begins.
const NOT_PLAYED: [&str; 17] = [
    "# macOS / Linux",
    "mkdir learn-shadowlang",
    "cargo install",
    "shadow request comment 1",
    "shadow hub login",
    "shadow hub invite",
    "shadow hub token",
    "shadow clone",
    "shadow hub server",
    "shadow serve prod  ",
    "shadow serve prod --db",
    "shadow env set prod --approvals 1 --approve",
    "shadow promote prod --grant 'Net<https://chat.example>'\n",
    "shadow gc",
    "curl -N",
    "curl -si",
    "export SHADOW_REGISTRY",
];

/// A piece of the guide.
enum Part<'a> {
    Heading(&'a str),
    Prose(&'a str),
    /// A block of code, with its language.
    Code(&'a str, String),
}

fn parts(guide: &str) -> Vec<Part<'_>> {
    let mut all = Vec::new();
    let mut lines = guide.lines();
    while let Some(line) = lines.next() {
        if let Some(lang) = line.trim_start().strip_prefix("```") {
            let code: Vec<&str> = lines.by_ref().take_while(|l| l.trim_start() != "```").collect();
            all.push(Part::Code(lang, code.join("\n") + "\n"));
        } else if line.starts_with('#') {
            all.push(Part::Heading(line));
        } else if !line.is_empty() {
            all.push(Part::Prose(line));
        }
    }
    all
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// `shadow serve`, `shadow dev` or a Hub, with the file that it writes to.
struct Server {
    child: Child,
    log: PathBuf,
}

impl Server {
    fn said(&self) -> String {
        std::fs::read_to_string(&self.log).unwrap()
    }

    fn until(&self, what: &str, there: impl Fn(&str) -> bool) -> String {
        let began = Instant::now();
        while !there(&self.said()) {
            assert!(began.elapsed() < MOST, "no {what} in\n{}", self.said());
            std::thread::sleep(Duration::from_millis(20));
        }
        self.said()
    }

    /// Ctrl-C.
    fn stop(&mut self) {
        Command::new("kill").args(["-INT", &self.child.id().to_string()]).status().unwrap();
        self.child.wait().unwrap();
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Reader {
    home: PathBuf,
    /// The folder that the terminal is in.
    at: PathBuf,
    env: Vec<(String, String)>,
    port: u16,
    hub_port: u16,
    server: Option<Server>,
    hub: Option<Server>,
    /// What the guide calls a version, a hash or a request, and what it is here.
    names: HashMap<String, String>,
}

impl Reader {
    fn new(home: &Path) -> Reader {
        let at = home.join("learn-shadowlang");
        std::fs::create_dir_all(home.join("bin")).unwrap();
        std::fs::create_dir_all(&at).unwrap();
        std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_shadow"), home.join("bin/shadow")).unwrap();
        // What the download of the examples gives.
        let copied = Command::new("cp").arg("-r").arg(format!("{ROOT}/examples/tutorial")).arg(at.join("tutorial")).status();
        assert!(copied.unwrap().success());
        let env = [
            ("PATH", format!("{}:{}", home.join("bin").display(), std::env::var("PATH").unwrap())),
            ("HOME", home.display().to_string()),
            ("SHADOW_REGISTRY", home.join("registry").display().to_string()),
            ("SHADOW_AS", "human:you".to_string()),
            ("NO_COLOR", "1".to_string()),
        ];
        let env = env.map(|(k, v)| (k.to_string(), v)).to_vec();
        Reader { home: home.to_path_buf(), at, env, port: free_port(), hub_port: free_port(), server: None, hub: None, names: HashMap::new() }
    }

    /// A line of the guide with the ports, the versions and the requests that are here.
    fn here(&self, line: &str) -> String {
        let mut line = line.replace("localhost:8080", &format!("localhost:{}", self.port)).replace("localhost:7070", &format!("localhost:{}", self.hub_port));
        for (theirs, ours) in &self.names {
            line = line.replace(theirs, ours);
        }
        line
    }

    fn command(&self, line: &str) -> Command {
        let mut c = Command::new("bash");
        c.arg("-c").arg(line).current_dir(&self.at).env_remove("SHADOW_HOME").env_remove("SHADOW_STORE").env_remove("SHADOW_STORE_TOKEN");
        c.envs(self.env.iter().map(|(k, v)| (k, v))).stdin(Stdio::null());
        c
    }

    fn start(&self, line: &str) -> Server {
        let log = self.home.join(format!("{}.log", free_port()));
        let out = std::fs::File::create(&log).unwrap();
        let child = self.command(&format!("exec {line}")).stdout(out.try_clone().unwrap()).stderr(out).spawn().unwrap();
        Server { child, log }
    }

    /// Types one command, and gives what it prints.
    fn types(&mut self, line: &str) -> String {
        let line = &self.here(line);
        if let Some(rest) = line.strip_prefix("export ") {
            let (name, value) = rest.split_once('=').unwrap();
            let token = |s: &Server| s.said().split_whitespace().find(|w| w.starts_with("shd_")).unwrap().to_string();
            let value = if value.starts_with("shd_") { token(self.hub.as_ref().unwrap()) } else { value.to_string() };
            self.env.push((name.to_string(), value));
            return String::new();
        }
        if let Some(org) = line.strip_prefix("shadow hub registry ") {
            // SHADOW_REGISTRY names a folder instead.
            return format!("shadow lib now uses {HUB}/r/{org} (private to {org})\n");
        }
        if line == "shadow hub project create" {
            self.types("shadow hub serve");
            self.types(&format!("export SHADOW_STORE=http://localhost:{}", self.hub_port));
            self.types("export SHADOW_STORE_TOKEN=shd_<the admin token it printed>");
            return String::new();
        }
        if line == "shadow hub serve" {
            let hub = self.start(&format!("{line} --port {}", self.hub_port));
            let said = hub.until("a trust root", |s| s.contains("no trust root yet"));
            self.hub = Some(hub);
            return said;
        }
        if line.starts_with("shadow serve") || line == "shadow dev" {
            // Every server of the guide has the same port.
            if let Some(mut before) = self.server.take() {
                before.stop();
            }
            let line = if line.contains("--port") { line.replace("8080", &self.port.to_string()) } else { format!("{line} --port {}", self.port) };
            let server = self.start(&line);
            let ready = |s: &str| if line.contains("dev") { s.contains("test passes") || s.contains("tests pass") } else { s.contains("serving ") };
            let said = server.until("server", ready);
            self.server = Some(server);
            return said;
        }
        let at = self.home.join("at");
        let o = self.command(&format!("exec 2>&1\n{line}\npwd > {}", at.display())).output().unwrap();
        self.at = std::fs::read_to_string(at).unwrap().trim().into();
        let said = String::from_utf8_lossy(&o.stdout).to_string();
        println!("$ {line}\n{said}");
        if ["promote", "rollback", "forward"].iter().any(|w| line.contains(w)) {
            self.follows();
        }
        said
    }

    /// Waits until the server that runs has what a command just put on its environment.
    fn follows(&self) {
        let seq = |json: &str| {
            Regex::new(r#""env": ?"(\w+)".*?"seq": ?(\d+)"#).unwrap().captures(&json.replace('\n', " ")).map(|c| (c[1].to_string(), c[2].to_string()))
        };
        let serves = || seq(&self.asks("GET", "/.well-known/shadow/health"));
        if !self.server.as_ref().is_some_and(|s| s.said().contains("serving ")) {
            return;
        }
        let env = serves().unwrap().0;
        let o = self.command(&format!("shadow env show {env} --json")).output().unwrap();
        let there = seq(&String::from_utf8_lossy(&o.stdout));
        let began = Instant::now();
        while serves() != there {
            assert!(began.elapsed() < MOST, "the server stays behind {there:?}");
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn asks(&self, method: &str, path: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(s, "{method} {path} HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n").unwrap();
        let mut said = String::new();
        s.read_to_string(&mut said).unwrap();
        said
    }

    /// Every line that the guide shows is there, in its order.
    fn compare(&mut self, shown: &str, said: &str) {
        let one_space = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let (said, mut from) = (one_space(said), 0);
        for line in shown.lines().map(one_space).filter(|l| !l.is_empty() && l != "..." && !ONLY_THERE.iter().any(|t| l.starts_with(t))) {
            let (pattern, theirs) = pattern(&line);
            let found = Regex::new(&pattern).unwrap().captures_at(&said, from);
            let Some(found) = found else { panic!("the guide shows\n{line}\nbut there it says\n{}\n\nin all of\n{said}", &said[from..]) };
            from = found.get(0).unwrap().end();
            for (their, our) in theirs.iter().zip(found.iter().skip(1)) {
                let our = our.unwrap().as_str().to_string();
                let before = self.names.entry(their.clone()).or_insert_with(|| our.clone());
                assert_eq!(*before, our, "what the guide calls {their} in\n{line}");
            }
        }
    }

    /// Types a block of commands. Behind one there may be what it answers.
    fn plays(&mut self, block: &str) -> String {
        let mut all = String::new();
        for line in block.replace("\\\n", " ").lines().filter(|l| !l.is_empty()) {
            let (line, says) = line.split_once(" #").map_or((line, None), |(l, s)| (l.trim_end(), Some(s.trim())));
            let status = says.and_then(|s| s.get(..3)).filter(|s| s.parse::<u16>().is_ok());
            let answer = self.types(&if status.is_some() { format!("{line} -s -w ' %{{http_code}}'") } else { line.replace("curl ", "curl -s ") });
            match (status, says) {
                (Some(code), _) => assert!(answer.ends_with(code), "{line} answers {answer}, and not {code}"),
                (_, Some(says)) if line.starts_with("curl") || line.starts_with("shadow run") => {
                    let says = says.split(" (").next().unwrap();
                    assert!(answer.contains(says), "{line} answers {answer}, and not {says}");
                }
                _ => {}
            }
            all += &answer;
        }
        all
    }

    /// Puts code into a file: a definition in the place of the one that has its name, or else
    /// behind the others.
    fn writes(&self, file: &str, code: &str) {
        let path = self.at.join(file);
        let mut has: Vec<String> = definitions(&std::fs::read_to_string(&path).unwrap_or_default());
        for new in definitions(code) {
            match has.iter_mut().find(|old| name(old).is_some() && name(old) == name(&new)) {
                Some(old) => {
                    // The line that says which version a workbench file began with stays.
                    let base: String = old.lines().filter(|l| l.starts_with("//@")).map(|l| format!("{l}\n")).collect();
                    *old = base + &new;
                }
                None => has.push(new),
            }
        }
        std::fs::write(path, has.join("\n\n") + "\n").unwrap();
    }

    fn changes(&self, file: &str, from: &str, to: &str) {
        let path = self.at.join(file);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains(from), "no {from} in {file}:\n{text}");
        std::fs::write(path, text.replace(from, to)).unwrap();
    }
}

/// A regular expression for a line, and what its groups are for the guide.
fn pattern(line: &str) -> (String, Vec<String>) {
    let same = Regex::new(r"[a-z]+-[a-z]+ [0-9a-f]{6}\b|#[0-9a-f]{10}\b|\breq_[0-9a-f]{16}\b").unwrap();
    let any = Regex::new(r"\d\d\d\d-\d\d-\d\dT[\d:.]+Z|just now|\d+ (?:min|h) ago|localhost:\d+|https://shadowlang-hub\.fly\.dev\S*[\w=]|SHA256:\S+|sh2_\w+|#k=\S+|shadowlang/std [\d.]+|(\S+)…|shd_<.*>|~?/\S*shadow-registry|\S*\.shadow/service").unwrap();
    let mut theirs = Vec::new();
    let mut out = String::new();
    let mut from = 0;
    let mut all: Vec<_> = same.find_iter(line).map(|m| (m.range(), true)).chain(any.find_iter(line).map(|m| (m.range(), false))).collect();
    all.sort_by_key(|(r, _)| r.start);
    for (range, keep) in all {
        if range.start < from {
            continue;
        }
        out += &regex::escape(&line[from..range.start]);
        out += match (keep, line[range.clone()].chars().next()) {
            (true, Some('#')) => "(#[0-9a-f]{10})",
            (true, Some('r')) if line[range.clone()].starts_with("req_") => "(req_[0-9a-f]{16})",
            (true, _) => "([a-z]+-[a-z]+ [0-9a-f]{6})",
            _ if line[range.clone()].ends_with("ago") || line[range.clone()].ends_with("now") => r"(?:just now|\d+ \w+ ago)",
            _ if line[range.clone()].starts_with("shadowlang/std") => r"shadowlang/std [\d.]+",
            _ => r"\S+",
        };
        if keep {
            theirs.push(line[range.clone()].to_string());
        }
        from = range.end;
    }
    (out + &regex::escape(&line[from..]), theirs)
}

/// The definitions of a file, each with what stands above it.
fn definitions(text: &str) -> Vec<String> {
    let mut all: Vec<String> = Vec::new();
    for part in text.trim().split("\n\n").filter(|p| !p.is_empty()) {
        match all.last_mut().filter(|_| part.starts_with([' ', '}'])) {
            Some(last) => *last += &format!("\n\n{part}"),
            None => all.push(part.to_string()),
        }
    }
    all
}

fn name(definition: &str) -> Option<&str> {
    let line = definition.lines().find(|l| !l.starts_with(['/', '#']))?;
    let mut words = line.strip_prefix("pub ").unwrap_or(line).split([' ', '(', ':', '<']);
    words.next();
    words.next()
}

/// The file that a paragraph says the code below it goes into.
fn file(prose: &str) -> Option<&str> {
    let own = prose.ends_with(':') && !prose.contains("](../examples/tutorial/");
    own.then(|| prose.split('`').skip(1).step_by(2).filter(|w| w.ends_with(".shd") && !w.contains(' ')).last())?
}

/// Plays these chapters, which need no others.
fn play(chapters: std::ops::RangeInclusive<u32>, more: std::ops::RangeInclusive<u32>) {
    let guide = std::fs::read_to_string(format!("{ROOT}/docs/getting-started.md")).unwrap();
    let home = tempfile::tempdir().unwrap();
    let mut me = Reader::new(home.path());
    if chapters.contains(&11) {
        // A registry with this repository's `shadowlang/db`.
        agents::project(home.path());
    }
    if !chapters.contains(&1) {
        me.types("mkdir my-first-shadow && cd my-first-shadow");
    }
    let mut said: Option<String> = None;
    // Code that goes into no file of the project: it shows an error, maybe.
    let mut wrong: Option<String> = None;
    let (mut prose, mut chapter) = ("", 0);
    for part in parts(&guide) {
        match part {
            Part::Heading(h) => {
                (prose, said) = ("", None);
                let number = h.strip_prefix("## ").map(|h| h.split('.').next().unwrap().parse().unwrap());
                chapter = number.unwrap_or(chapter);
            }
            Part::Prose(p) => prose = p,
            _ if !chapters.contains(&chapter) && !more.contains(&chapter) => {}
            Part::Code("sh", block) if NOT_PLAYED.iter().any(|b| block.starts_with(b)) => said = None,
            Part::Code("sh", block) => {
                before(&mut me, &block);
                said = Some(me.plays(&block)).filter(|s| !s.is_empty());
                if chapter == 15 && block == "shadow env set prod --approvals 1\n" {
                    // There it shows the pages where a passkey becomes one that can approve.
                    said = None;
                }
            }
            Part::Code("shadow", code) => {
                match file(prose) {
                    Some(file) => me.writes(file, &code),
                    None => wrong = Some(code),
                }
                said = None;
            }
            Part::Code("", shown) => {
                if shown.starts_with("20") {
                    let server = me.server.as_ref().unwrap();
                    said = Some(server.until("log", |s| s.contains(" INFO  ")));
                }
                if let Some(code) = wrong.take().filter(|_| shown.starts_with("error[") && shown.contains("--> ")) {
                    let file = shown.split("--> ").nth(1).unwrap().split(':').next().unwrap();
                    std::fs::write(me.at.join(file), code).unwrap();
                    said = Some(me.types(&format!("shadow save {file}; rm {file}")));
                }
                if let Some(said) = said.take() {
                    me.compare(&shown, &said);
                }
            }
            Part::Code(..) => said = None,
        }
    }
}

/// What the guide asks for in words, before these commands.
fn before(me: &mut Reader, block: &str) {
    if block.starts_with("shadow save\nshadow run greet Ada") {
        me.changes("app.shd", "Hello, $", "Good morning, $");
        me.changes("app.shd", "Hello, Ada", "Good morning, Ada");
    }
    if block.contains("todos have a due date") {
        me.changes("todos.shd", "done: false }", "done: false, due: \"\" }");
        me.changes("todos.shd", "Todo { title: x.title, done: true }", "Todo { done: true, ..x }");
        me.changes("limited.shd", "done: false }", "done: false, due: \"\" }");
    }
    if block == "shadow env set prod --approvals 1\n" && me.types("shadow trust").contains("Nobody can approve") {
        // For the reader this is a page on the Hub. This one goes past it.
        let hub = me.env.split_off(me.env.iter().position(|(k, _)| k == "SHADOW_STORE").unwrap());
        me.types("shadow trust init --human you --dev");
        me.env.extend(hub);
    }
    if block == "shadow env ls\n" && me.names.contains_key("req_55cd3cc0ad29b776") {
        // "Approve and promote", on the page of the request.
        me.types("shadow approve req_55cd3cc0ad29b776");
        me.types("shadow env finish prod req_55cd3cc0ad29b776");
    }
    if block.contains("Greet in the evening") && block.contains("--no-wait") {
        me.changes("app.shd", "Hello, $", "Good evening, $");
        me.changes("app.shd", "Hello, Ada", "Good evening, Ada");
    }
}

#[test]
fn the_first_part_and_the_one_about_working_together() {
    play(1..=9, 14..=16);
}

#[test]
fn requests_and_pages() {
    play(10..=10, 12..=12);
}

#[test]
fn tables() {
    play(11..=11, 11..=11);
}

#[test]
fn background() {
    play(13..=13, 13..=13);
}

#[test]
fn a_hub_of_your_own() {
    play(19..=19, 19..=19);
}

#[test]
fn types_and_libraries() {
    play(17..=18, 17..=18);
}
