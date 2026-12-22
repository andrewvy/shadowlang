//! Commands that need someone's approval: they say where it is given, wait for it with `--wait`
//! and carry on. The approver here is a software passkey on the store's own pages.

use crate::common::{FakePasskey, client, tmp};
use serde_json::{Value, json};
use shadow_codestore::{ServeStoreOptions, Served, add_token, serve_store};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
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
        let svc = serve_store(ServeStoreOptions { dir: dir.clone(), port: 0, log: Some(Arc::new(|_: &str| {})), ..Default::default() }).await.unwrap();
        let people = [("human:morgan", "admin"), ("human:ada", "write"), ("agent:claude", "write")];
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

/// Changes to strict environments and to the trust log.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_command_waits_for_an_approval_and_carries_on() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);

    // Nobody can approve yet. An agent hears that a person sets it up; a person's command waits.
    let strict = ["env", "create", "prod", "--strict", "--grant", "Log", "--route", "GET /=home"];
    let e = w.run("agent:claude", &strict).with(1);
    assert!(e.err.contains("nobody can approve changes here yet") && e.err.contains("shadow trust init"), "{}", e.err);
    let e = w.run("human:ada", &strict).with(1);
    assert!(e.err.contains("only an admin of this project can set that up"), "{}", e.err);
    let mut create = w.waits(&[&strict[..], &["--wait=60s"]].concat());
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
    let e = w.run("human:morgan", &[&strict[..], &["--no-wait"]].concat()).with(3);
    assert!(e.out.starts_with("Require approvals for prod: it needs an approval.\n  Every change to prod needs an approval."), "{}", e.out);
    assert!(e.out.contains(&format!("shadow trust sign {}\nOnce it is approved, run the same command again.", create.id())), "{}", e.out);
    let waiting: Value = serde_json::from_str(&w.ok(&["trust", "pending", "--json"])).unwrap();
    assert_eq!(waiting.as_array().unwrap().len(), 1, "{waiting}");
    w.approve(&create.link).await;
    let e = create.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.starts_with("created prod (strict"), "{}{}", e.err, e.out);

    // For an agent a promote ends there, and says what a person does.
    let e = w.run("agent:claude", &["promote", "prod"]).with(3);
    assert!(e.out.starts_with("prod needs 1 human approval for this change (first promotion;"), "{}", e.out);
    assert!(e.out.contains("A person approves it with their passkey:\n  http"), "{}", e.out);
    assert!(e.out.contains("\nOnce it is approved: shadow env finish prod req_"), "{}", e.out);
    let e = w.run("agent:claude", &["promote", "prod", "--json"]).with(3);
    let v: Value = serde_json::from_str(&e.out).unwrap();
    assert_eq!((&v["pending"], &v["env"], &v["needs"]["min"]), (&json!(true), &json!("prod"), &json!(1)), "{v}");
    assert!(v["link"].as_str().unwrap().contains(&format!("/approve/prod/{}#k=", v["request"].as_str().unwrap())), "{v}");

    // A person's waits, says who approved it, and does it.
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    assert!(promote.err.starts_with("This change to prod needs an approval\n  first promotion\n\nmorgan can approve it with a passkey:"), "{}", promote.err);
    w.approve(&promote.link).await;
    let e = promote.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.contains("promoted: prod now serves #"), "{}{}", e.err, e.out);

    // So do what an environment may do, and an agent's key.
    let set = w.waits(&["env", "set", "prod", "--grant", "+Clock,+Log", "--wait=60s"]);
    assert!(set.err.contains("  grants widen: +Clock\n"), "{}", set.err);
    w.approve(&set.link).await;
    let e = set.end().with(0);
    assert!(e.out.starts_with("updated prod: grants {Log, Clock}"), "{}", e.out);
    // What it may do already needs none. What an agent asks for with morgan's sign-in is the agent's.
    let random = ["env", "set", "prod", "--grant", "+Random", "--as", "agent:claude"];
    w.run("human:morgan", &random).with(3);
    assert!(w.ok(&["env", "set", "prod", "--grant", "+Clock"]).starts_with("prod is like that already: grants {Log, Clock}"));
    let asked: Value = serde_json::from_str(&w.ok(&["requests", "--json"])).unwrap();
    let who = |r: &Value| (r["initiator"].clone(), r["responsible"].clone());
    assert_eq!(asked.as_array().unwrap().iter().map(who).collect::<Vec<_>>(), vec![(json!("agent:claude"), json!("human:morgan"))], "{asked}");
    let enroll = w.waits(&["agent", "enroll", "agent:claude", "--ttl", "1d", "--wait=60s"]);
    assert!(enroll.err.contains("It may change every environment that needs no approval."), "{}", enroll.err);
    w.approve(&enroll.link).await;
    let e = enroll.end().with(0);
    assert!(e.out.starts_with("agent:claude is enrolled until "), "{}", e.out);
    w.svc.close().await;
}

/// What ends a wait without an approval.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wait_ends_when_it_can_t_be_approved_any_more() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    let mut create = w.waits(&["env", "create", "prod", "--strict", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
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
        assert!(w.ok(&["requests"]).starts_with(&id));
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
    let mut create = w.waits(&["env", "create", "prod", "--strict", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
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
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.contains("GET /again"), "{}{}", e.err, e.out);

    // What someone does with its first id is done with what it goes on as.
    let v: Value = serde_json::from_str(&w.run("agent:claude", &["env", "set", "prod", "--grant", "+Clock", "--json"]).with(3).out).unwrap();
    let id = v["request"].as_str().unwrap();
    w.ok(&["env", "set", "prod", "--route", "GET /more=home"]);
    let approve = w.waits(&["approve", id, "--wait=60s"]);
    let now = approve.id();
    assert!(approve.err.starts_with(&format!("prod changed since request {id} was made. It goes on as {now}.\n")), "{}", approve.err);
    w.approve(&approve.link).await;
    let e = approve.end().with(0);
    assert!(e.out.contains(&format!("Finish with: shadow env finish prod {now}")), "{}", e.out);
    let e = w.run("human:morgan", &["env", "finish", "prod", id]).with(0);
    assert!(e.err.contains(&format!("It goes on as {now}")), "{}", e.err);
    assert!(w.ok(&["env", "show", "prod"]).contains("Clock"));

    let mut rule = w.waits(&["trust", "env", "prod", "--strict", "--approve", "widening", "--wait=60s"]);
    let first = rule.id();
    let branch = w.waits(&["trust", "branch", "main", "--approvals", "2", "--wait=60s"]);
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
    assert!(rule.end().with(0).out.contains("(env) is in the log"));
    assert!(approve.end().with(0).out.contains("It is in the trust log."));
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
    let strict = ["env", "create", "prod", "--strict", "--rollback", "human", "--grant", "Log", "--route", "GET /=home", "--wait=60s"];
    let mut create = w.waits(&strict);
    w.set_up(&create.link).await;
    create.next_link();
    w.approve(&create.link).await;
    create.end().with(0);
    let promote = w.waits(&["promote", "prod", "--wait=60s"]);
    w.approve(&promote.link).await;
    promote.end().with(0);

    save(&w, "fn home(): Text / {Clock} { \"it is ${Clock.now()}\" }\n");
    let e = w.run("agent:claude", &["promote", "prod"]).with(2);
    let says = "    - GET / needs Clock, which prod does not grant
      to unblock: promote it with `--grant 'Clock'`: one approval covers both
      or: remove the Clock call from the code behind GET /";
    assert!(e.out.contains(says), "{}", e.out);
    let e = w.run("agent:claude", &["promote", "prod", "--grant", "+Clock"]).with(3);
    assert!(e.out.contains("(grants widen: +Clock; "), "{}", e.out);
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
    assert!(e.out.ends_with(&format!("Finish with: shadow env finish prod {now}\n")), "{}", e.out);
    let e = w.run("agent:claude", &["env", "finish", "prod", &id]).with(0);
    assert!(e.out.starts_with("promoted: prod now serves #"), "{}", e.out);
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
    assert!(ask(&w, json!({ "env": "prod", "request": id })).starts_with("prod now serves #"));
    assert_eq!(served(&w)["config"]["grants"], json!(["Log", "Clock", "Random"]));

    // Going back is carried out in the same way, and leaves what prod may do as it is.
    let e = w.run("agent:claude", &["rollback", "prod"]).with(3);
    let id = e.out.split("Once it is approved: shadow env finish prod ").nth(1).unwrap().trim().to_string();
    let e = w.run("agent:claude", &["env", "finish", "prod", &id]).with(3);
    assert!(e.out.starts_with("prod needs 1 human approval for this change (rollback"), "{}", e.out);
    let finish = w.waits(&["env", "finish", "prod", &id, "--wait=60s"]);
    w.approve(&finish.link).await;
    let e = finish.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.starts_with("rolled back prod to #"), "{}{}", e.err, e.out);
    assert_eq!((&served(&w)["ns"], &served(&w)["config"]["grants"]), (&prod["ns"], &json!(["Log", "Clock", "Random"])));
    w.svc.close().await;
}

/// Making an environment strict vouches for what it serves by the time that is approved, its secrets
/// too: its servers would refuse anything else. Who can approve is set up on the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_environment_becomes_strict_with_what_it_serves() {
    let mut w = World::new().await;
    std::fs::write(w.work.join("app.shd"), APP).unwrap();
    w.ok(&["init"]);
    w.ok(&["edit", "app.shd", "--intent", "a page"]);
    w.ok(&["env", "set", "dev", "--route", "GET /=home"]);
    w.ok(&["promote", "dev"]);
    w.ok(&["secret", "keygen", "dev"]);

    let mut rule = w.waits(&["trust", "env", "dev", "--strict", "--wait=60s"]);
    assert!(rule.err.starts_with("Nobody can approve changes here yet\n"), "{}", rule.err);
    w.set_up(&rule.link).await;
    rule.next_link();
    assert!(rule.err.contains(" as it is, with its secrets and settings."), "{}", rule.err);
    std::fs::write(w.work.join("app.shd"), APP.replace("hi", "hello")).unwrap();
    w.ok(&["edit", "app.shd", "--intent", "a longer greeting"]);
    w.ok(&["promote", "dev"]);
    // Asking for it again adds nothing, and says what it covers by now.
    let again = w.waits(&["trust", "env", "dev", "--strict", "--wait=60s"]);
    assert_eq!(again.id(), rule.id());
    let covers = |e: &str| e.split("dev serves now (").nth(1).unwrap().split(')').next().unwrap().to_string();
    assert_ne!(covers(&again.err), covers(&rule.err));
    w.approve(&rule.link).await;
    rule.end().with(0);
    again.end().with(0);
    assert!(w.ok(&["env", "show", "dev"]).contains("GET /"));
    w.run("human:morgan", &["env", "set", "dev", "--grant", "+Net<https://api.example.com>"]).with(3);

    let e = w.run("human:morgan", &["trust", "env", "dev", "--strict", "--approve", "widening", "--no-wait"]).with(3);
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
    assert!(e.out.contains("human:morgan"), "{}", e.out);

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
    assert!(merge.err.starts_with("#1 Another greeting · needs an approval to merge into main\n"), "{}", merge.err);
    w.approve(&merge.link).await;
    let e = merge.end().with(0);
    assert!(e.err.ends_with("✓ Approved by morgan.\n") && e.out.starts_with("#1    merged"), "{}{}", e.err, e.out);
    // Merging what is merged says so. It is no error.
    assert!(w.ok(&["request", "merge", "1"]).starts_with("#1    merged"));

    // Without a security key here, `approve` is for the page as well.
    let approve = w.waits(&["approve", "2", "--wait=60s"]);
    w.approve(&approve.link).await;
    let e = approve.end().with(0);
    assert!(e.out.contains("Finish with: shadow request merge 2"), "{}", e.out);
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
    let mut create = w.waits(&["env", "create", "prod", "--strict", "--grant", "Log", "--route", "GET /=home", "--wait=60s"]);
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
