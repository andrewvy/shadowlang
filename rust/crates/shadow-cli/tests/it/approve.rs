//! Commands that need someone's approval: they say where it is given, wait for it with `--wait`
//! and carry on. The approver here is a software passkey on the store's own pages.

use crate::common::{FakePasskey, client, tmp};
use serde_json::{Value, json};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use shadow_core::log::Log;
use shadow_deploy::look::Look;
use shadow_store::http::SERVING;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

const APP: &str = "fn home(): Text { \"hi\" }\n";

/// A guarded store that human:morgan is an admin of, and a folder that uses it.
struct World {
    svc: Served,
    passkey: FakePasskey,
    work: PathBuf,
    tokens: Vec<(&'static str, String)>,
}

/// How a command ended.
struct Ended {
    code: i32,
    out: String,
    err: String,
}

/// A command that waits for people.
struct Waiting {
    child: Child,
    said: Receiver<String>,
    err: String,
    /// The page it says to approve on.
    link: String,
}

impl World {
    async fn new() -> World {
        let dir = tmp();
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Log::none()), ..Default::default() }).await.unwrap();
        let people = [("human:morgan", "admin"), ("human:ada", "write"), ("agent:claude", "write"), ("runtime:web1", "runtime"), ("runtime:web2", "runtime")];
        let tokens = people.map(|(who, scope)| (who, add_token(&dir, who, &[scope.into()], None).unwrap())).to_vec();
        let passkey = FakePasskey::new(&svc.url);
        World { svc, passkey, work: tmp(), tokens }
    }

    fn shadow(&self, who: &str, args: &[&str]) -> Command {
        let token = &self.tokens.iter().find(|(w, _)| *w == who).unwrap().1;
        let mut c = Command::new(env!("CARGO_BIN_EXE_shadow"));
        c.args(args).current_dir(&self.work).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
        c.env("SHADOW_HOME", self.work.join(".shadow")).env("SHADOW_STORE", &self.svc.url).env("SHADOW_STORE_TOKEN", token);
        c.env("SHADOW_AS", who).env("SHADOW_NO_BROWSER", "1").env("NO_COLOR", "1");
        c
    }

    fn run(&self, who: &str, args: &[&str]) -> Ended {
        let o = self.shadow(who, args).output().unwrap();
        Ended { code: o.status.code().unwrap_or(-1), out: String::from_utf8_lossy(&o.stdout).into(), err: String::from_utf8_lossy(&o.stderr).into() }
    }

    /// Morgan's command, which has to work.
    fn ok(&self, args: &[&str]) -> String {
        self.run("human:morgan", args).with(0).out
    }

    /// Morgan's command, once it says where to approve what it waits for.
    fn waits(&self, args: &[&str]) -> Waiting {
        let mut child = self.shadow("human:morgan", args).spawn().unwrap();
        let (tell, said) = channel();
        let err = BufReader::new(child.stderr.take().unwrap());
        std::thread::spawn(move || err.lines().map_while(Result::ok).for_each(|l| drop(tell.send(l))));
        let mut w = Waiting { child, said, err: String::new(), link: String::new() };
        w.next_link();
        w
    }

    /// A server of prod, which `says` this when prod has that record. Until it is dropped.
    fn server(&self, who: &str, says: impl Fn(&Value) -> Value + Send + 'static) -> tokio::task::JoinSet<()> {
        let token = self.tokens.iter().find(|(w, _)| *w == who).unwrap().1.clone();
        let url = format!("{}/v1/o/refs/env/prod", self.svc.url);
        let mut runs = tokio::task::JoinSet::new();
        runs.spawn(async move {
            let mut record = Value::Null;
            loop {
                let r = client().get(&url).bearer_auth(&token).header(SERVING, says(&record).to_string()).send().await.unwrap();
                record = serde_json::from_str(&r.text().await.unwrap()).unwrap();
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        });
        runs
    }

    /// What the tools of an agent answer it over MCP.
    fn mcp(&self, tool: &str, args: Value) -> String {
        let mut child = self.shadow("agent:claude", &["mcp"]).stdin(Stdio::piped()).spawn().unwrap();
        let call = json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": { "name": tool, "arguments": args } });
        writeln!(child.stdin.take().unwrap(), "{call}").unwrap();
        let o = child.wait_with_output().unwrap();
        let v: Value = serde_json::from_slice(&o.stdout).unwrap_or_else(|e| panic!("{e}: {}", String::from_utf8_lossy(&o.stderr)));
        v["result"]["content"][0]["text"].as_str().unwrap().into()
    }

    /// Someone who opens that page approves what it shows with their passkey.
    async fn approve(&mut self, link: &str) {
        let (page, k) = link.split_once("#k=").unwrap();
        let page = page.strip_prefix(&self.svc.url).unwrap();
        let shown = self.post(&format!("/ui{}", page.replacen("approve", "review", 1)), json!({ "k": k })).await;
        let signed = self.passkey.assert(&shown["request"]);
        self.post(&format!("/ui{page}"), json!({ "k": k, "assertion": signed })).await;
    }

    /// Someone who opens the setup page becomes the first approver.
    async fn set_up(&mut self, link: &str) {
        let k = link.split_once("#k=").unwrap().1;
        let shown = self.post("/ui/setup/begin", json!({ "k": k, "principal": "human:morgan" })).await;
        let registered = json!({ "k": k, "principal": "human:morgan", "registration": self.passkey.register(&shown), "label": "My passkey" });
        let shown = self.post("/ui/setup/register", registered).await;
        let signed = self.passkey.assert(&shown["request"]);
        self.post("/ui/trust/sign", json!({ "k": k, "assertion": signed })).await;
    }

    async fn post(&self, path: &str, body: Value) -> Value {
        let r = client().post(format!("{}{path}", self.svc.url)).header("content-type", "application/json").body(body.to_string()).send().await.unwrap();
        let (status, text) = (r.status(), r.text().await.unwrap());
        assert!(status.is_success(), "{path}: {status} {text}");
        serde_json::from_str(&text).unwrap()
    }
}

impl Ended {
    fn with(self, code: i32) -> Ended {
        assert_eq!(self.code, code, "{}\n{}", self.out, self.err);
        self
    }
}

impl Waiting {
    /// Reads on until it names a page to open, after the one it named before.
    fn next_link(&mut self) {
        loop {
            let line = self.said.recv_timeout(Duration::from_secs(60)).unwrap_or_else(|e| panic!("{e}: {}", self.err));
            self.err += &format!("{line}\n");
            if line.contains("#k=") {
                self.link = line.trim().into();
                return;
            }
        }
    }

    /// What it is that waits: the last part of the page's address.
    fn id(&self) -> String {
        self.link.split("#k=").next().unwrap().rsplit('/').next().unwrap().into()
    }

    fn end(mut self) -> Ended {
        let mut out = String::new();
        self.child.stdout.take().unwrap().read_to_string(&mut out).unwrap();
        let code = self.child.wait().unwrap().code().unwrap_or(-1);
        self.err.extend(self.said.iter().map(|l| format!("{l}\n")));
        Ended { code, out, err: self.err }
    }
}

/// Changes to environments that need approvals, and to the trust log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_waits_for_an_approval_and_carries_on() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);

    // Nobody can approve yet. An agent hears that a person sets it up; a person's command waits.
    let ask = ["env", "create", "prod", "--approvals", "1", "--grant", "Log", "--route", "GET /=home"];
    let e = w.run("agent:claude", &ask).with(1);
    assert!(e.err.contains("nobody can approve changes here yet") && e.err.contains("shadow trust init"), "{}", e.err);
    let e = w.run("human:ada", &ask).with(1);
    assert!(e.err.contains("only an admin of this project can set that up"), "{}", e.err);
    let mut create = w.waits(&[&ask[..], &["--wait=60s"]].concat());
    assert!(create.err.starts_with("Nobody can approve changes here yet"), "{}", create.err);
    w.set_up(&create.link).await;

    // Then it goes on to what it was asked for, which needs an approval of its own.
    create.next_link();
    assert!(
        create.err.contains("✓ morgan can approve changes now.") && create.err.contains("Require approvals for prod · needs an approval"),
        "{}",
        create.err
    );
    // Asking for the same change again doesn't add another one.
    let e = w.run("human:morgan", &[&ask[..], &["--no-wait"]].concat()).with(3);
    assert!(e.out.starts_with("Require approvals for prod: it needs an approval.\n  Every change to prod needs an approval."), "{}", e.out);
    assert!(e.out.contains(&format!("shadow approve {}\nOnce it is approved, run the same command again.", create.id())), "{}", e.out);
    let waiting: Value = serde_json::from_str(&w.ok(&["trust", "pending", "--json"])).unwrap();
    assert_eq!(waiting.as_array().unwrap().len(), 1, "{waiting}");
    w.approve(&create.link).await;
    let e = create.end().with(0);
    let made = "✓ Created prod\n\n  Approvals  1 approval for every change\n  Grants     Log\n  Routes     GET /  home\n\nNext: shadow promote prod\n";
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out == made, "{}{}", e.err, e.out);

    // For an agent a promote ends there, and says what a person does.
    let e = w.run("agent:claude", &["promote", "prod"]).with(3);
    let id = e.out.split("Once it is approved: shadow env finish prod ").nth(1).unwrap().trim();
    let says = format!("This change to prod needs an approval. Request {id} waits for it.\n  + may use Log\n  + GET /\n  first promotion\n\nA person");
    assert!(e.out.starts_with(&says), "{}", e.out);
    assert!(e.out.contains("A person approves it with their passkey:\n  http"), "{}", e.out);
    assert!(e.out.contains("\nOnce it is approved: shadow env finish prod req_"), "{}", e.out);
    let e = w.run("agent:claude", &["promote", "prod", "--json"]).with(3);
    let v: Value = serde_json::from_str(&e.out).unwrap();
    assert_eq!((&v["pending"], &v["env"], &v["needs"]["min"]), (&json!(true), &json!("prod"), &json!(1)), "{v}");
    assert!(v["link"].as_str().unwrap().contains(&format!("/approve/prod/{}#k=", v["request"].as_str().unwrap())), "{v}");

    // A person's waits, says who approved it, and does it.
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    let says = "This change to prod needs an approval\n  + may use Log\n  + GET /\n  first promotion\n\nmorgan can approve it with a passkey:";
    assert!(promote.err.starts_with(says), "{}", promote.err);
    w.approve(&promote.link).await;
    let e = promote.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.contains("✓ prod is now "), "{}{}", e.err, e.out);

    // So do what an environment may do, and an agent's key.
    let set = w.waits(&["env", "set", "prod", "--grant", "+Clock,+Log", "--wait=60s"]);
    assert!(set.err.contains("  + may use Clock\n"), "{}", set.err);
    w.approve(&set.link).await;
    let e = set.end().with(0);
    assert_eq!(e.out, "✓ Changed prod\n  + may use Clock\n");
    // What it may do already needs none. What an agent asks for with morgan's sign-in is the agent's.
    let random = ["env", "set", "prod", "--grant", "+Random", "--as", "agent:claude"];
    w.run("human:morgan", &random).with(3);
    assert!(w.ok(&["env", "set", "prod", "--grant", "+Clock"]).starts_with("prod is like that already\n"));
    let asked: Value = serde_json::from_str(&w.ok(&["requests", "--json"])).unwrap();
    let who = |r: &Value| (r["by"].clone(), r["responsible"].clone());
    assert_eq!(asked.as_array().unwrap().iter().map(who).collect::<Vec<_>>(), vec![(json!("agent:claude"), json!("human:morgan"))], "{asked}");
    let enroll = w.waits(&["agent", "enroll", "agent:claude", "--ttl", "1d", "--wait=60s"]);
    assert!(enroll.err.contains("It may change every environment that needs no approval."), "{}", enroll.err);
    w.approve(&enroll.link).await;
    let e = enroll.end().with(0);
    assert!(e.out.starts_with("✓ agent:claude has a key until "), "{}", e.out);
    w.svc.close().await;
}

/// What ends a wait without an approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_ends_when_it_can_t_be_approved_any_more() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let mut create = w.waits(&["env", "create", "prod", "--approvals", "1", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);

    // Somebody rejects it.
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    let id = promote.id();
    w.ok(&["reject", &id, "Not before Monday"]);
    let e = promote.end().with(1);
    assert!(e.err.ends_with(&format!("✗ Rejected by morgan: Not before Monday\n  shadow reopen {id} opens it again\n")), "{}", e.err);
    let e = w.run("human:morgan", &["promote", "prod", "--wait=60s"]).with(1);
    assert!(e.err.contains("error[S0611]") && e.err.contains("shadow reopen"), "{}", e.err);
    w.ok(&["reopen", &id]);

    // Nobody comes.
    let e = w.run("human:morgan", &["promote", "prod", "--wait=1s"]).with(3);
    assert!(e.err.contains("Nobody approved it yet. Once it is approved: shadow env finish prod req_"), "{}", e.err);

    // The person at the terminal stops it, which leaves it open.
    #[cfg(unix)]
    {
        let promote = w.waits(&["promote", "prod", "--wait=60s"]);
        std::thread::sleep(Duration::from_millis(300));
        assert!(Command::new("kill").args(["-INT", &promote.child.id().to_string()]).status().unwrap().success());
        let e = promote.end().with(130);
        assert!(e.err.contains(&format!("Stopped waiting. Once it is approved: shadow env finish prod {id}")), "{}", e.err);
        assert!(w.ok(&["requests"]).contains(&format!("\n    needs 1 approval: shadow approve {id}\n")));
    }

    // A newer version lands first.
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    std::fs::write(w.work.join("app.shd"), APP.replace("hi", "hello")).unwrap();
    w.ok(&["edit", "app.shd", "--intent", "a longer greeting"]);
    let newer = w.waits(&["promote", "prod", "--wait=60s"]);
    w.approve(&newer.link).await;
    newer.end().with(0);
    let e = promote.end().with(1);
    assert!(e.err.contains("error[S0501]: morgan changed prod while this waited. It would take back changes that prod runs now."), "{}", e.err);
    w.svc.close().await;
}

/// Something else changes the environment or the trust log first: a wait goes on with what it is then.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_goes_on_after_another_change() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let mut create = w.waits(&["env", "create", "prod", "--approvals", "1", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);

    let mut promote = w.waits(&["promote", "prod", "--wait=60s"]);
    let first = promote.id();
    w.ok(&["env", "set", "prod", "--route", "GET /again=home"]);
    promote.next_link();
    assert!(promote.err.contains("morgan changed prod meanwhile. This goes on, to be approved as prod is now:\n"), "{}", promote.err);
    assert_ne!(promote.id(), first);
    w.approve(&promote.link).await;
    let e = promote.end().with(0);
    assert!(e.err.contains(" as prod is now:\n  + may use Log\n  + GET /, GET /again\n") && e.err.ends_with("✓ Approved by morgan.\n"), "{}", e.err);
    assert!(e.out.starts_with("✓ prod is now "), "{}", e.out);

    // What someone does with its first id is done with what it goes on as.
    let v: Value = serde_json::from_str(&w.run("agent:claude", &["env", "set", "prod", "--grant", "+Clock", "--json"]).with(3).out).unwrap();
    let id = v["request"].as_str().unwrap();
    w.ok(&["env", "set", "prod", "--route", "GET /more=home"]);
    let approve = w.waits(&["approve", id, "--wait=60s"]);
    let now = approve.id();
    assert!(approve.err.starts_with(&format!("prod changed since request {id} was made. It goes on as {now}.\n")), "{}", approve.err);
    w.approve(&approve.link).await;
    let e = approve.end().with(0);
    assert!(e.out.contains(&format!("Next: shadow env finish prod {now}")), "{}", e.out);
    let e = w.run("human:morgan", &["env", "finish", "prod", id]).with(0);
    assert!(e.err.contains(&format!("It goes on as {now}")), "{}", e.err);
    assert!(w.ok(&["env", "show", "prod"]).contains("Clock"));

    let mut rule = w.waits(&["trust", "env", "prod", "--approvals", "1", "--approve", "widening", "--wait=60s"]);
    let first = rule.id();
    let branch = w.waits(&["trust", "branch", "main", "--always", "--wait=60s"]);
    w.approve(&branch.link).await;
    branch.end().with(0);
    rule.next_link();
    assert!(rule.err.contains("morgan changed the trust log meanwhile. This goes on, to be approved here:\n"), "{}", rule.err);
    let now = rule.id();
    let approve = w.waits(&["approve", &first, "--wait=60s"]);
    assert_eq!(approve.id(), now);
    let said = format!("Something else landed since trust change {first} was made. It goes on as {now}.\n");
    assert!(approve.err.starts_with(&said), "{}", approve.err);
    w.approve(&rule.link).await;
    let done = rule.end().with(0).out;
    assert_eq!(done, "✓ prod needs 1 approval when a change may do more than before\n");
    assert!(approve.end().with(0).out.contains("✓ The trust log has it"));
    w.svc.close().await;
}

/// What a version needs that its environment doesn't grant comes with it: one approval covers both.
/// Then it is that change which is carried out, whatever happened to `main` meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promotion_brings_the_grants_it_needs() {
    let mut w = World::new().await;
    let save = |w: &World, app: &str| {
        std::fs::write(w.work.join("app.shd"), app).unwrap();
        w.ok(&["edit", "app.shd", "--intent", "a page"]);
    };
    let served = |w: &World| -> Value { serde_json::from_str(&w.ok(&["env", "show", "prod", "--json"])).unwrap() };
    w.ok(&["init"]);
    save(&w, APP);
    let ask = ["env", "create", "prod", "--approvals", "1", "--rollback", "human", "--grant", "Log", "--route", "GET /=home", "--wait=60s"];
    let mut create = w.waits(&ask);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    w.approve(&promote.link).await;
    promote.end().with(0);

    save(&w, "fn home(): Text / {Clock} { \"it is ${Clock.now()}\" }\n");
    let e = w.run("agent:claude", &["promote", "prod"]).with(2);
    let says = " can't go to prod yet
  ✗ GET / needs Clock, which prod does not grant
    help: promote it with `--grant 'Clock'`: one approval covers both\n";
    assert!(e.out.ends_with(says), "{}", e.out);
    let e = w.run("agent:claude", &["promote", "prod", "--grant", "+Clock"]).with(3);
    assert!(e.out.contains(" waits for it.\n  + may use Clock\n  ~ GET /  now uses Clock\n\n"), "{}", e.out);
    let id = e.out.split("Once it is approved: shadow env finish prod ").nth(1).unwrap().trim().to_string();
    let asked: Value = serde_json::from_str(&w.ok(&["requests", "--json"])).unwrap();
    assert_eq!((asked.as_array().unwrap().len(), &asked[0]["id"]), (1, &json!(id)), "{asked}");

    // main moves on, and prod too, with something that needs no approval: the request goes on, with its grants.
    save(&w, "fn home(): Text / {Random} { \"${Random.int(6)}\" }\n");
    w.ok(&["env", "set", "prod", "--route", "GET /again=home"]);
    let approve = w.waits(&["approve", &id, "--wait=60s"]);
    let now = approve.id();
    assert_ne!(now, id);
    w.approve(&approve.link).await;
    let e = approve.end().with(0);
    assert!(e.out.ends_with(&format!("Next: shadow env finish prod {now}\n")), "{}", e.out);
    let e = w.run("agent:claude", &["env", "finish", "prod", &id]).with(0);
    assert!(e.out.starts_with("✓ prod is now "), "{}", e.out);
    let prod = served(&w);
    assert_eq!((&prod["ns"], &prod["config"]["grants"]), (&asked[0]["ns"], &json!(["Log", "Clock"])), "{prod}");
    assert!(prod["entries"].as_object().unwrap().contains_key("GET /again"), "{prod}");

    // Over MCP too: what main is by now needs something else again.
    let ask = |w: &World, args: Value| w.mcp("shadow_request_promotion", args);
    let said = ask(&w, json!({ "env": "prod" }));
    assert!(said.contains("needs Random, which prod does not grant"), "{said}");
    assert!(said.ends_with("If the code should do that, ask with grant [\"Random\"]: the human approves both at once."), "{said}");
    let said = ask(&w, json!({ "env": "prod", "grant": ["Random"] }));
    assert!(said.starts_with("Waiting for a human. prod needs 1 human approval for this change (grants widen: +Random; "), "{said}");
    let id = said.split("env prod and request ").nth(1).unwrap().trim_end_matches(" to finish.").to_string();
    let link = said.split(" needs their approval at ").nth(1).unwrap().split(". They").next().unwrap().to_string();
    assert!(link.contains(&id) && ask(&w, json!({ "env": "prod", "request": id })).starts_with("Waiting for a human."), "{said}");
    w.approve(&link).await;
    assert!(ask(&w, json!({ "env": "prod", "request": id })).starts_with("✓ prod is now "));
    assert_eq!(served(&w)["config"]["grants"], json!(["Log", "Clock", "Random"]));

    // Going back is carried out in the same way, and leaves what prod may do as it is.
    let e = w.run("agent:claude", &["rollback", "prod"]).with(3);
    let id = e.out.split("Once it is approved: shadow env finish prod ").nth(1).unwrap().trim().to_string();
    let e = w.run("agent:claude", &["env", "finish", "prod", &id]).with(3);
    assert!(e.out.starts_with(&format!("This change to prod needs an approval. Request {id} waits for it.\n  rollback")), "{}", e.out);
    let finish = w.waits(&["env", "finish", "prod", &id, "--wait=60s"]);
    w.approve(&finish.link).await;
    let e = finish.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.starts_with("✓ prod is back on "), "{}{}", e.err, e.out);
    assert_eq!((&served(&w)["ns"], &served(&w)["config"]["grants"]), (&prod["ns"], &json!(["Log", "Clock", "Random"])));
    w.svc.close().await;
}

/// Asking for approvals vouches for what an environment serves by the time that is approved, its secrets
/// too: its servers would refuse anything else. Who can approve is set up on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_needs_approvals_from_what_it_serves_on() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    w.ok(&["env", "set", "dev", "--route", "GET /=home"]);
    w.ok(&["promote", "dev"]);
    w.ok(&["secret", "keygen", "dev"]);

    let mut rule = w.waits(&["trust", "env", "dev", "--approvals", "1", "--wait=60s"]);
    assert!(rule.err.starts_with("Nobody can approve changes here yet\n"), "{}", rule.err);
    w.set_up(&rule.link).await;
    rule.next_link();
    assert!(rule.err.contains(" as it is, with its secrets and settings."), "{}", rule.err);
    std::fs::write(w.work.join("app.shd"), APP.replace("hi", "hello")).unwrap();
    w.ok(&["edit", "app.shd", "--intent", "a longer greeting"]);
    w.ok(&["promote", "dev"]);
    // Asking for it again adds nothing, and says what it covers by now.
    let again = w.waits(&["trust", "env", "dev", "--approvals", "1", "--wait=60s"]);
    assert_eq!(again.id(), rule.id());
    let covers = |e: &str| e.split("what dev serves now, ").nth(1).unwrap().split(',').next().unwrap().to_string();
    assert_ne!(covers(&again.err), covers(&rule.err));
    w.approve(&rule.link).await;
    rule.end().with(0);
    again.end().with(0);
    assert!(w.ok(&["env", "show", "dev"]).contains("GET /"));
    w.run("human:morgan", &["env", "set", "dev", "--grant", "+Net<https://api.example.com>"]).with(3);

    let e = w.run("human:morgan", &["trust", "env", "dev", "--approvals", "1", "--approve", "widening", "--no-wait"]).with(3);
    assert!(e.out.starts_with("Change the approvals for dev: it needs an approval.\n"), "{}", e.out);
    w.svc.close().await;
}

/// Merge requests, and approving something by its id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_merge_waits_for_an_approval_too() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let init = w.waits(&["trust", "init", "--wait=60s"]);
    w.set_up(&init.link).await;
    let e = init.end().with(0);
    assert!(e.out.contains("  Approvers  you  passkey \"My passkey\""), "{}", e.out);

    let agent = |args: &[&str]| w.run("agent:claude", args);
    for (branch, text) in [("polite", "hello"), ("brief", "yo")] {
        agent(&["fork", "main", branch]).with(0);
        std::fs::write(w.work.join("app.shd"), APP.replace("hi", text)).unwrap();
        agent(&["edit", "app.shd", "--on", branch, "--intent", "another greeting"]).with(0);
        agent(&["request", "open", branch, "--title", "Another greeting"]).with(0);
    }
    let e = agent(&["request", "merge", "1"]).with(3);
    assert!(e.out.starts_with("#1 needs an approval to merge into main.\n\nA person approves it with their passkey:\n"), "{}", e.out);
    let v: Value = serde_json::from_str(&agent(&["request", "merge", "1", "--json"]).with(3).out).unwrap();
    assert_eq!((&v["pending"], &v["request"], &v["needs"]["min"], &v["approvedBy"]), (&json!(true), &json!(1), &json!(1), &json!([])), "{v}");

    let merge = w.waits(&["request", "merge", "1", "--wait=60s"]);
    assert!(merge.err.starts_with("#1  Another greeting · needs an approval to merge into main\n"), "{}", merge.err);
    w.approve(&merge.link).await;
    let e = merge.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.starts_with("✓ Merged #1  Another greeting\n  main is now "), "{}{}", e.err, e.out);
    // Merging what is merged says so. It is no error.
    let again = "✓ #1 is merged already, by you just now\n  shadow branch rm polite deletes polite, main has all of it\n\nNext: shadow pull\n";
    assert_eq!(w.ok(&["request", "merge", "1"]), again);

    // Without a security key here, `approve` is for the page as well.
    let approve = w.waits(&["approve", "2", "--wait=60s"]);
    w.approve(&approve.link).await;
    let e = approve.end().with(0);
    assert!(e.out.contains("Next: shadow request merge 2"), "{}", e.out);
    w.svc.close().await;
}

/// Everything that waits for someone is in one list, and the same commands are for all of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_waits_is_in_one_list() {
    let mut w = World::new().await;
    let edit = |w: &World, who: &str, branch: &str, text: &str, intent: &str| {
        std::fs::write(w.work.join("app.shd"), APP.replace("hi", text)).unwrap();
        w.run(who, &["edit", "app.shd", "--on", branch, "--intent", intent]).with(0);
    };
    w.ok(&["init"]);
    edit(&w, "human:morgan", "main", "hi", "a page");
    let mut create = w.waits(&["env", "create", "prod", "--approvals", "1", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);
    assert_eq!(w.ok(&["requests"]), "No open requests\n");

    // A request without a title says what its only change does, and there is one for a branch.
    w.run("agent:claude", &["fork", "main", "polite"]).with(0);
    edit(&w, "agent:claude", "polite", "hello", "Say hello");
    let e = w.run("agent:claude", &["request", "open", "polite"]).with(0);
    assert_eq!(e.out, "✓ Opened #1  Say hello\n  shadow request show 1\n");
    let as_it_is = w.run("agent:claude", &["request", "revise", "polite"]).with(1);
    assert!(as_it_is.err.contains("request #1 already offers everything"), "{}", as_it_is.err);
    let e = w.run("agent:claude", &["request", "open", "polite"]).with(1);
    assert!(e.err.contains("'polite' is offered for main already, as request #1\n"), "{}", e.err);

    let id = |e: Ended| serde_json::from_str::<Value>(&e.with(3).out).unwrap()["request"].as_str().unwrap().to_string();
    let grant = id(w.run("human:morgan", &["env", "set", "prod", "--grant", "+Clock", "--json"]));
    let promote = id(w.run("agent:claude", &["promote", "prod", "--json"]));
    let rule: Value =
        serde_json::from_str(&w.run("human:morgan", &["trust", "env", "prod", "--approvals", "1", "--approve", "widening", "--json"]).with(3).out).unwrap();
    let rule = rule["id"].as_str().unwrap();
    w.ok(&["comment", rule, "Why?"]);
    w.ok(&["request", "ask", "1", "Say good morning"]);
    let others = format!(
        "Promote prod: a page and 1 more  agent:claude  just now
    needs 1 approval: shadow approve {promote}
Let prod use Clock               you           just now
    needs 1 approval: shadow approve {grant}
Change the approvals for prod    you           just now  1 comment
    needs 1 approval: shadow approve {rule}"
    );
    let merge = "#1  Say hello  polite  agent:claude  just now  1 comment\n    you asked for changes, needs 1 approval";
    assert_eq!(w.ok(&["requests"]), format!("{merge}\n\n{others}\n\nRead one: shadow request show 1\n"));
    assert_eq!(w.ok(&["requests", "prod"]), format!("{others}\n\nRead one: shadow request show {promote}\n"));
    let e = w.run("human:morgan", &["requests", "nowhere"]).with(1);
    assert!(e.err.contains("no environment nowhere"), "{}", e.err);
    let all: Value = serde_json::from_str(&w.ok(&["requests", "--json"])).unwrap();
    let kinds: Vec<&str> = all.as_array().unwrap().iter().map(|r| r["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["merge", "promote", "configure", "trust"], "{all}");

    // Any of them shows what it does, and how to go on.
    let shown = w.ok(&["request", "show", &grant]);
    assert!(shown.starts_with("CONFIGURE prod: ") && shown.contains("  ! grants added: Clock\n"), "{shown}");
    assert!(shown.ends_with(&format!("\n\nNext: shadow approve {grant}\n")), "{shown}");
    let shown = w.ok(&["request", rule]);
    assert!(shown.starts_with("Change the approvals for prod\nA change to prod that widens") && shown.contains("\n\nAsked for by you\n"), "{shown}");
    assert!(shown.contains("\nyou just now\n  Why?\n") && shown.ends_with(&format!("\n\nNext: shadow approve {rule}\n")), "{shown}");
    let shown = w.ok(&["requests", "1"]);
    let all = "#1  Say hello
polite into main, by agent:claude just now

~ home  +1 -1, no test reaches it
       1  fn home(): Text {
  -    2    \"hi\"
  +    2    \"hello\"
       3  }

You asked for changes just now
  Say good morning

✓ It checks with main as it is now. There are no tests
! main takes an agent's changes with a person's approval
! You asked for changes

If it is fine after all: shadow request looks-good 1
";
    assert_eq!(shown, all);
    let e = w.run("human:morgan", &["request", "merge", &grant]).with(1);
    assert!(e.err.contains(&format!("is a change to prod. Once it is approved: shadow env finish prod {grant}")), "{}", e.err);

    // The agent offers what it was asked for. Whoever approved it sees how it goes on.
    edit(&w, "agent:claude", "polite", "good morning", "Say good morning");
    let e = w.run("agent:claude", &["request", "open", "polite"]).with(1);
    assert!(e.err.contains("as request #1: shadow request revise 1 offers what it has now"), "{}", e.err);
    let e = w.run("agent:claude", &["request", "revise", "1"]).with(0);
    assert_eq!(e.out, "✓ Revised #1  Say hello\n  + Say good morning\n  shadow request show 1\n");
    assert!(w.ok(&["requests"]).contains("\n    revised since you asked for changes, needs 1 approval\n\n"));
    assert!(w.ok(&["request", "show", "polite"]).ends_with("\nNext: shadow request looks-good 1\n"));
    w.ok(&["request", "looks-good", "1"]);
    assert!(w.ok(&["request", "show", "polite"]).ends_with("\nNext: shadow approve 1\n"));
    let approve = w.waits(&["approve", "1", "--wait=60s"]);
    assert!(approve.err.starts_with("Merge polite into main: Say hello\n"), "{}", approve.err);
    w.approve(&approve.link).await;
    approve.end().with(0);
    let list = w.ok(&["requests"]);
    assert!(list.contains("\n    approved by you: shadow request merge 1\n"), "{list}");

    // What a person rejected isn't offered again as it was.
    w.ok(&["request", "reject", "1", "Not before Monday"]);
    let e = w.run("agent:claude", &["request", "open", "polite", "--title", "Say good morning"]).with(1);
    assert!(e.err.contains("human:morgan rejected request #1: Not before Monday"), "{}", e.err);
    assert!(!w.ok(&["requests"]).contains("polite"));
    w.svc.close().await;
}

/// An agent with nothing but its tools offers a branch, hears what people say and merges it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_agent_offers_a_branch_over_mcp() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let init = w.waits(&["trust", "init", "--wait=60s"]);
    w.set_up(&init.link).await;
    init.end().with(0);
    assert_eq!(w.mcp("shadow_requests", json!({})), "(no open requests)");

    // main takes no edit of an agent's, and the refusal names the tools that get one there.
    let edit = |w: &World, branch: &str, text: &str| {
        w.mcp("shadow_edit", json!({ "source": APP.replace("hi", text), "intent": format!("Say {text}"), "branch": branch }))
    };
    let refused = edit(&w, "main", "hello");
    assert!(refused.contains("shadow_fork from main, shadow_edit with that branch, then shadow_request_merge with it"), "{refused}");
    w.mcp("shadow_fork", json!({ "from": "main", "to": "agent/hello" }));
    edit(&w, "agent/hello", "hello");
    let said = w.mcp("shadow_request_merge", json!({ "branch": "agent/hello", "description": "It is shorter to say hi." }));
    let stands = "opened #1  Say hello
✓ It checks with main as it is now. There are no tests
! main takes an agent's changes with a person's approval

morgan can approve it

Tell the person: request #1 needs their approval at ";
    assert!(said.starts_with(stands), "{said}");
    assert!(said.ends_with("Once they have, call shadow_request_merge with request 1 to merge it."), "{said}");
    let link = |said: &str| said.split(" needs their approval at ").nth(1).unwrap().split(". They").next().unwrap().to_string();
    let first = link(&said);
    assert!(first.contains("/approve-merge/1#k="), "{said}");

    // Someone asks for changes. It reads that, makes them, and offers them with the same tool.
    w.ok(&["comment", "1", "Nice", "--about", "home:1"]);
    w.ok(&["request", "ask", "1", "Say good morning"]);
    let list = w.mcp("shadow_requests", json!({}));
    assert_eq!(list, "#1  Say hello\n    agent/hello into main, by agent:claude, 2 comments: human:morgan asked for changes");
    let shown = w.mcp("shadow_requests", json!({ "request": 1 }));
    assert!(shown.contains("\n       >  morgan just now: Nice\n") && shown.contains("\n\nmorgan asked for changes just now\n  Say good morning\n"), "{shown}");
    assert!(shown.ends_with("\n\nNext: change agent/hello, then shadow_request_merge with branch agent/hello"), "{shown}");
    assert!(!shown.contains("shadow approve") && !shown.contains("shadow request "), "{shown}");
    let diff = w.mcp("shadow_requests", json!({ "request": "1", "names": ["home"] }));
    assert!(diff.starts_with("~ home  +1 -1"), "{diff}");
    let same = w.mcp("shadow_request_merge", json!({ "branch": "agent/hello" }));
    assert!(same.starts_with("already offered as #1  Say hello\n"), "{same}");
    edit(&w, "agent/hello", "good morning");
    let said = w.mcp("shadow_request_merge", json!({ "branch": "agent/hello", "description": "As you asked." }));
    assert!(said.starts_with("revised #1  Say hello\n") && said.contains("\n! Revised since morgan asked for changes\n"), "{said}");
    assert!(w.ok(&["request", "1"]).contains("\n\nagent:claude just now\n  As you asked.\n\n"));

    // Merging waits for the person, and says so with the page to pass on.
    let merge = |w: &World| w.mcp("shadow_request_merge", json!({ "request": 1 }));
    let said = merge(&w);
    assert!(said.contains("human:morgan asked for changes: it was revised since, and human:morgan looks again"), "{said}");
    w.ok(&["request", "looks-good", "1"]);
    let said = merge(&w);
    assert!(
        said.starts_with("Waiting for a human. request #1 can't merge yet: main takes an agent's changes with a person's approval\nTell the person: "),
        "{said}"
    );
    w.approve(&link(&said)).await;
    assert_eq!(merge(&w), "merged #1 into main");
    assert!(w.ok(&["view", "home"]).contains("good morning"));

    // A person's own request needs no approval, and an agent may merge it. But where main changed
    // the same function, the merge would write code that is the agent's.
    let words = "fn words(n: Int): Text { if n < 1 { \"none\" } else { \"some\" } }\n";
    let save = |text: &str, on: &[&str]| {
        std::fs::write(w.work.join("words.shd"), text).unwrap();
        w.ok(&[&["edit", "words.shd", "--intent", "Words"], on].concat());
    };
    save(words, &[]);
    w.ok(&["fork", "main", "more"]);
    save(&words.replace("some", "many"), &["--on", "more"]);
    w.ok(&["request", "open", "more"]);
    save(&words.replace("none", "nothing"), &[]);
    let why = "main changed words too, so a person has to look at what the merge makes of both";
    let shown = w.mcp("shadow_requests", json!({ "request": 2 }));
    assert!(shown.ends_with(&format!("\n\n! {why}, and merge it")), "{shown}");
    let said = w.mcp("shadow_request_merge", json!({ "request": 2 }));
    assert!(said.starts_with(&format!("Waiting for a human. request #2 can't merge yet: {why}\nTell the person: they can merge request #2")), "{said}");
    let e = w.run("agent:claude", &["request", "merge", "2"]).with(1);
    assert!(e.err.contains(&format!(": request #2 can't merge yet: {why}\nhelp: a person can merge it: `shadow request merge 2`")), "{}", e.err);
    assert!(w.ok(&["request", "merge", "2"]).starts_with("✓ Merged #2  Words\n"));
    let both = w.ok(&["view", "words"]);
    assert!(both.contains("nothing") && both.contains("many"), "{both}");
    w.svc.close().await;
}

/// A new key for an environment's secrets is the environment's once a person approved it, and
/// until then the one before stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_s_key_counts_once_it_is_approved() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let mut create = w.waits(&["env", "create", "prod", "--approvals", "1", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);

    let key = w.work.join(".shadow/env-keys/prod.key");
    let v: Value = serde_json::from_str(&w.run("human:morgan", &["secret", "keygen", "prod", "--json", "--no-wait"]).with(3).out).unwrap();
    assert!(!key.exists());
    w.approve(v["link"].as_str().unwrap()).await;
    w.ok(&["env", "finish", "prod", v["request"].as_str().unwrap()]);
    w.ok(&["secret", "ls", "prod"]);
    let first = std::fs::read_to_string(&key).unwrap();

    let again = w.waits(&["secret", "keygen", "prod", "--force", "--wait=60s"]);
    assert_eq!(std::fs::read_to_string(&key).unwrap(), first);
    w.approve(&again.link).await;
    again.end().with(0);
    assert_ne!(std::fs::read_to_string(&key).unwrap(), first);
    w.svc.close().await;
}

/// The first secret of an environment brings the key that all of them are sealed to. One that is
/// asked for while that waits is sealed to the same key, and neither is lost.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn first_secrets_that_wait_come_with_one_key() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let mut create = w.waits(&["env", "create", "prod", "--approvals", "1", "--route", "GET /=home", "--wait=60s"]);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);

    let set = |w: &World, name: &str, more: &[&str]| {
        let args = [&["secret", "set", "prod", name, "--for", "signing", "--no-wait"], more].concat();
        let mut child = w.shadow("human:morgan", &args).stdin(Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(b"sk_1").unwrap();
        let o = child.wait_with_output().unwrap();
        assert_eq!(o.status.code(), Some(3), "{}", String::from_utf8_lossy(&o.stderr));
        String::from_utf8(o.stdout).unwrap()
    };
    let said = set(&w, "MAIL_KEY", &[]);
    let waits = said.lines().last().unwrap().strip_prefix("The key that opens it is new, and in ").and_then(|l| l.strip_suffix(" until then.")).unwrap();
    assert!(waits.starts_with(".shadow/env-keys/prod.key.") && w.work.join(waits).exists(), "{said}");
    let other: Value = serde_json::from_str(&set(&w, "PAY_KEY", &["--json"])).unwrap();
    let folder = w.work.join(".shadow/env-keys");
    let keys = || std::fs::read_dir(&folder).unwrap().map(|f| f.unwrap().file_name().into_string().unwrap()).collect::<Vec<_>>();
    assert_eq!(keys().len(), 1, "{:?}", keys());
    let listed = w.ok(&["requests"]);
    assert!(listed.contains("Add the secret MAIL_KEY to prod") && listed.contains("Add the secret PAY_KEY to prod"), "{listed}");

    let asked: Value = serde_json::from_str(&w.ok(&["requests", "--json"])).unwrap();
    let first = asked.as_array().unwrap().iter().find(|r| r["title"].as_str().is_some_and(|t| t.contains("MAIL_KEY"))).unwrap();
    for id in [&first["id"], &other["request"]] {
        let approve = w.waits(&["approve", id.as_str().unwrap(), "--wait=60s"]);
        w.approve(&approve.link).await;
        approve.end().with(0);
        w.ok(&["env", "finish", "prod", id.as_str().unwrap()]);
    }
    assert_eq!(keys(), ["prod.key"]);
    let has = w.ok(&["secret", "ls", "prod"]);
    assert!(has.contains("MAIL_KEY") && has.contains("PAY_KEY") && has.ends_with("\nThe key that opens them is in .shadow/env-keys/prod.key\n"), "{has}");
    w.svc.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_promote_says_which_servers_are_on_it() {
    let w = World::new().await;
    let edit = |says: &str| {
        std::fs::write(w.work.join("app.shd"), format!("fn home(): Text {{ \"{says}\" }}\n")).unwrap();
        w.ok(&["edit", "app.shd", "--intent", says]);
    };
    // What a promote says below the version, and what `env show` says below the first two lines.
    let last = |out: &str| out.split_once("\n  web").map(|(_, l)| format!("  web{l}")).unwrap_or_else(|| panic!("{out}"));
    w.ok(&["init"]);
    edit("one");
    w.ok(&["env", "create", "prod", "--route", "GET /=home"]);
    let _web1 = w.server("runtime:web1", |r| json!({ "host": "a", "ns": r["ns"], "seq": r["seq"], "at": "http://203.0.113.7:8080", "shared": true }));
    assert_eq!(last(&w.ok(&["promote", "prod"])), "  web1 runs it\n");
    assert_eq!(w.ok(&["env", "show", "prod"]).lines().nth(2), Some("  web1 runs it at http://203.0.113.7:8080"));

    // One that can't take over what comes next goes on with what it has: other options for this
    // version, then another version.
    let had: Value = serde_json::from_str(&w.ok(&["env", "show", "prod", "--json"])).unwrap();
    let first = had["ns"].as_str().unwrap().to_string();
    let _web2 = w.server("runtime:web2", move |r| {
        let back = r["rolledBack"].as_array().is_some_and(|b| !b.is_empty());
        let (on, why) = (if back { r } else { &had }, if r["ns"] == had["ns"] { "secrets" } else { "tables" });
        let more = (why == "tables").then_some("table notes: 2 rows are alike");
        json!({ "host": "b", "ns": on["ns"], "seq": on["seq"], "newest": r["seq"], "stays": (r["seq"] != on["seq"]).then_some(why), "why": more })
    });
    // Then the command ends with an error, for who runs it in a script.
    let stuck = |args: &[&str]| w.run("human:morgan", args).with(1).out;
    let without = "web2 goes on without the last change to prod: it can't open the secrets of prod, its log says why";
    assert_eq!(last(&stuck(&["env", "set", "prod", "--grant", "Clock"])), format!("  web1 has it\n  {without}\n"));
    assert_eq!(w.ok(&["env", "show", "prod"]).lines().nth(3), Some(format!("  {without}").as_str()));
    // A route starts with the next version.
    assert!(!w.ok(&["env", "set", "prod", "--route", "GET /again=home"]).contains("web1"));
    edit("two");
    let stays = format!("web2 stays on {}: table notes: 2 rows are alike", Look::default().version(&first));
    let so = "Once that is put right, it goes on by itself. To take the change back: shadow rollback prod";
    let said = format!("  web1 runs it\n  {stays}\n  {so}\n");
    assert_eq!(last(&stuck(&["promote", "prod"])), said);
    // Once more, it says what still keeps it.
    let again = stuck(&["promote", "prod"]);
    assert!(again.contains(" already: nothing to promote\n") && last(&again) == said, "{again}");
    let v: Value = serde_json::from_str(&stuck(&["promote", "prod", "--json"])).unwrap();
    assert_eq!(v["stays"], json!([{ "server": "web2", "on": first, "why": "table notes: 2 rows are alike" }]));
    assert_eq!(
        w.ok(&["env", "show", "prod"]).lines().skip(2).take(2).collect::<Vec<_>>(),
        ["  web1 runs it at http://203.0.113.7:8080", &format!("  {stays}")]
    );
    assert_eq!(last(&w.ok(&["rollback", "prod"])), "  web1 and web2 run it\n");
    edit("three");
    let v: Value = serde_json::from_str(&w.ok(&["promote", "prod", "--json"])).unwrap();
    assert!(v["record"]["ns"].is_string() && v["stays"] == json!([]), "{v}");
}
