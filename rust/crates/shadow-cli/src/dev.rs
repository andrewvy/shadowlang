//! `shadow dev`: serves the app as its files are right now, and brings each change to the pages
//! that are open. What it tries out is kept in a folder of its own. The project gets it when
//! somebody saves it.

mod draft;
mod files;
mod store;
mod words;

use crate::envcli::granted;
use crate::secretcli::env_key_path;
use crate::workspace::{DEV_ENV, R, Workspace, err, open_data_store};
use crate::{Args, FIRST_PORT, open_db_url, port_flag, saving, switch, term, wait_for_stop};
use draft::{Drafted, Drafter, store_err};
use files::{Files, Written};
use indexmap::IndexMap;
use serde_json::{Map, Value};
use shadow_codebase::{Codebase, NsMap};
use shadow_core::log::Log;
use shadow_deploy::Keyring;
use shadow_deploy::env::{EnvOptions, Environments, PromoteOptions};
use shadow_deploy::look::Look;
use shadow_deploy::records::{Entries, Policy};
use shadow_deploy::routes::{Router, has_routes};
use shadow_lang::core::{grantable, tables};
use shadow_lang::lint::{GROUPS, Level, LintConfig};
use shadow_runtime::router::ROUTER;
use shadow_runtime::schedule::is_schedule_key;
use shadow_runtime::seal::MasterKey;
use shadow_runtime::tablecheck::Draft;
use shadow_server::{ServeOptions, Server};
use shadow_store::ObjectStore;
use shadow_tools::folder::branch_now;
use shadow_tools::saved;
use std::collections::{HashMap, HashSet};
use std::fs::{File, TryLockError};
use std::io::ErrorKind;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use words::{Changes, Stays};

/// Nobody but this machine reaches it, unless somebody says so.
const HOST: &str = "127.0.0.1";
/// How often it looks whether the branch moved: on this disk, and in a Hub.
const NEAR: Duration = Duration::from_secs(1);
const FAR: Duration = Duration::from_secs(10);

/// What it keeps from one run to the next: the app's data and keys, and what it may do.
struct Home {
    folder: PathBuf,
    /// Held while it runs.
    _lock: File,
}

impl Home {
    fn open(root: &Path) -> R<Home> {
        let folder = root.join("dev");
        let io = |e: std::io::Error| err("io", format!("could not write to {}: {e}", folder.display()));
        std::fs::create_dir_all(&folder).map_err(io)?;
        let lock = File::options().create(true).append(true).open(folder.join("lock")).map_err(io)?;
        // Not every file system has locks.
        if matches!(lock.try_lock(), Err(TryLockError::WouldBlock)) {
            let at = std::fs::read_to_string(folder.join("address")).unwrap_or_default();
            return Err(err("usage", format!("`shadow dev` runs here already: {at}")));
        }
        Ok(Home { folder, _lock: lock })
    }

    fn at(&self, name: &str) -> PathBuf {
        self.folder.join(name)
    }

    fn write(&self, name: &str, text: &str) -> R<()> {
        std::fs::write(self.at(name), text).map_err(|e| err("io", format!("could not write {}: {e}", self.at(name).display())))
    }

    /// Forget the app's data.
    fn empty(&self) -> R<()> {
        for name in ["app.db", "app.db-wal", "app.db-shm", "store", "objects"] {
            let path = self.at(name);
            let gone = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
            if let Err(e) = gone.or_else(|e| if e.kind() == ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
                return Err(err("io", format!("could not remove {}: {e}", path.display())));
            }
        }
        Ok(())
    }

    /// The effects that can't be undone and that somebody allowed here.
    fn allowed(&self) -> Vec<String> {
        std::fs::read_to_string(self.at("grants")).unwrap_or_default().lines().map(str::to_string).collect()
    }
}

/// What the project says of its environments, for one that is like them.
#[derive(PartialEq)]
struct Setup {
    /// With its schedules. Where it has only those, the code says the routes.
    routes: Entries,
    grants: Vec<String>,
    /// Secrets and settings.
    extra: Map<String, Value>,
}

impl Setup {
    async fn read(ws: &mut Workspace) -> R<Setup> {
        let dev = ws.envs.get(DEV_ENV).await?.map(|(rec, _)| rec.config);
        let mut routes = dev.as_ref().map(|c| c.routes.clone()).unwrap_or_default();
        let has_schedules = !routes.is_empty();
        let mut others = ws.envs.list().await?;
        others.sort_by_key(|e| !matches!(e.as_str(), "prod" | "production"));
        for env in others.iter().filter(|e| *e != DEV_ENV) {
            if has_routes(&routes) {
                break;
            }
            let theirs = ws.envs.get(env).await?.map(|(rec, _)| rec.config.routes).unwrap_or_default();
            if has_routes(&theirs) {
                routes.extend(theirs.into_iter().filter(|(key, _)| !has_schedules || !is_schedule_key(key)));
            }
        }
        // All that can be undone. A workflow has `Durable` by itself.
        let ours = |n: &String, reversible| reversible && grantable(n) && n != "Durable";
        let mut grants: Vec<String> = tables().effects.iter().filter(|(n, e)| ours(n, e.reversible)).map(|(n, _)| n.clone()).collect();
        let more = dev.as_ref().map(|c| c.grants.clone()).unwrap_or_default();
        grants.extend(more.into_iter().filter(|g| !grants.contains(g)).collect::<Vec<_>>());
        Ok(Setup { routes, grants, extra: dev.map(|c| c.extra).unwrap_or_default() })
    }

    /// What its code may do, with what somebody allowed here.
    fn grants(&self, allowed: &[String]) -> Vec<String> {
        let more = allowed.iter().filter(|g| !self.grants.contains(g));
        self.grants.iter().chain(more).cloned().collect()
    }
}

/// The version that the pages show.
struct Served {
    ns: String,
    names: NsMap,
    routes: Entries,
}

/// The files as they were before, to tell what somebody changed.
struct Before {
    names: NsMap,
    /// What each of them said for its definitions, in short.
    says: HashMap<String, IndexMap<String, String>>,
}

struct Session {
    look: Look,
    drafter: Drafter,
    server: Server,
    /// The version that the branch is at.
    at: Option<String>,
    setup: Setup,
    /// The effects that can't be undone and that somebody allowed.
    allowed: Vec<String>,
    served: Option<Served>,
    /// Whether it was served with another setup.
    outgrown: bool,
    /// Whether the newest version isn't the one that is served.
    stays: bool,
    before: Option<Before>,
    /// What was wrong with each file when that was last said.
    wrong: HashMap<String, String>,
    /// The files that wait for these, each as it was when that was last said.
    waits: HashMap<String, u64>,
    /// What the files have, until that is said with their tests.
    first: Option<Vec<(String, usize)>>,
    /// Whether the tests of what is served are still to run, and how those did that failed last.
    due: bool,
    failing: Vec<(String, Option<String>)>,
    /// What is said only once.
    told: HashSet<String>,
    /// Whether an empty line came last.
    apart: bool,
    unsaved: Vec<usize>,
    /// Whether it goes along when somebody switches to another branch here.
    along: bool,
}

/// An environment and what makes its versions, both on their own store.
fn environments(drafts: &Arc<store::Drafts>, home: &Home) -> R<Environments> {
    let mut cb = Codebase::new(drafts.clone());
    cb.check_pins_with(shadow_libs::wrong_pins);
    let keys = Keyring::new(home.at("keys"), drafts.clone() as Arc<dyn ObjectStore>)?;
    Ok(Environments::new(cb, keys, EnvOptions { hub_key: Some(None), ..Default::default() }))
}

/// Whether nobody listens on this port, on any address: a browser may ask another than ours first.
fn free(port: u16) -> bool {
    let all: [IpAddr; 4] = [Ipv4Addr::LOCALHOST.into(), Ipv6Addr::LOCALHOST.into(), Ipv4Addr::UNSPECIFIED.into(), Ipv6Addr::UNSPECIFIED.into()];
    !all.iter().any(|ip| matches!(TcpListener::bind((*ip, port)), Err(e) if e.kind() == ErrorKind::AddrInUse))
}

/// Lints have time until somebody saves.
fn no_lints() -> LintConfig {
    LintConfig { levels: Some(GROUPS.iter().map(|(group, ..)| (group.to_string(), Level::Allow)).collect()), allow: None }
}

pub async fn command(ws: &mut Workspace, a: &Args, branch: &str) -> R<u8> {
    let version = ws.envs.cb.ns_hash_of(branch).await?;
    let mut files = Files::new(ws, &a.pos[1..])?;
    let home = Home::open(&ws.root)?;
    if a.on("empty") {
        if a.has("db") {
            return Err(err("usage", "--empty is for the database that `shadow dev` keeps itself, not for one that --db names"));
        }
        home.empty()?;
    }
    let setup = Setup::read(ws).await?;
    let mut allowed = home.allowed();
    for grant in granted(ws, a, &version).await? {
        let grant = grant.trim_start_matches('+').to_string();
        if !allowed.contains(&grant) {
            allowed.push(grant);
        }
    }

    let (me, look) = (ws.identity.clone(), term::look(ws));
    let drafts = Arc::new(store::Drafts::open(ws.store.clone(), &home.at("store")).map_err(store_err)?);
    let mut envs = environments(&drafts, &home)?;
    envs.keys.ensure(&me).await?;
    envs.create(DEV_ENV, None, Some(setup.grants(&allowed)), Some(Policy::relaxed()), &me).await?;
    envs.set_config(DEV_ENV, setup.extra.clone(), &me, None).await?;
    home.write("grants", &allowed.join("\n"))?;

    let host = a.flag("host").unwrap_or(HOST).to_string();
    let port = match port_flag(a)? {
        Some(port) => port,
        None => {
            (FIRST_PORT..FIRST_PORT + 100).find(|p| free(*p)).ok_or_else(|| err("io", format!("no port from {FIRST_PORT} on is free: name one with --port")))?
        }
    };
    let db = a.flag("db").map(str::to_string).unwrap_or_else(|| format!("sqlite:{}", home.at("app.db").display()));
    std::fs::create_dir_all(home.at("objects")).map_err(|e| err("io", e.to_string()))?;
    let opts = ServeOptions {
        host,
        port,
        db: Some(open_db_url(&db)?),
        config: shadow_runtime::handlers::config_from(std::env::vars(), a.all("config")).map_err(|e| err("usage", e))?,
        env_key_file: Some(env_key_path(&ws.root, DEV_ENV)),
        objects: Some(open_data_store(&home.at("objects").to_string_lossy())?),
        master_key: Some(MasterKey::new(std::env::vars(), Some(home.at("master-key")))),
        explain: true,
        follow: true,
        ..Default::default()
    };
    let log = {
        let look = look.clone();
        Log::new(move |line| {
            if let Some(line) = words::logged(&look, &line) {
                println!("{line}");
            }
        })
    };
    let theirs = environments(&drafts, &home)?;
    let server = shadow_server::serve(Codebase::new(drafts.clone()), theirs, DEV_ENV, opts, log).await.map_err(|e| match e.kind() {
        ErrorKind::AddrInUse => err("io", format!("port {port} is taken: name another with --port, or none for the next free one")),
        _ => err("io", format!("could not serve on port {port}: {e}")),
    })?;
    let url = format!("http://localhost:{}", server.addr.port());
    home.write("address", &url)?;
    let labels: Vec<&str> = files.all.iter().filter(|w| w.text.is_some()).map(|w| w.label.as_str()).collect();
    println!("{}", words::started(&look, &url, &labels, branch));

    let every = if ws.hub.is_some() { FAR } else { NEAR };
    let mut session = Session {
        look,
        drafter: Drafter::new(envs, drafts, saving::notes(ws), branch, &me, no_lints()),
        server,
        at: None,
        setup,
        allowed,
        served: None,
        outgrown: false,
        stays: false,
        before: None,
        wrong: HashMap::new(),
        waits: HashMap::new(),
        first: None,
        due: false,
        failing: vec![],
        told: HashSet::new(),
        apart: true,
        unsaved: vec![],
        along: !a.has("on"),
    };
    let ended = tokio::select! {
        ended = session.run(ws, &mut files, every) => ended,
        _ = wait_for_stop() => Ok(()),
    };
    let unsaved: Vec<&str> = session.unsaved.iter().filter_map(|i| Some(files.all.get(*i)?.label.as_str())).collect();
    if ended.is_ok() && !unsaved.is_empty() {
        println!("\n{}", words::unsaved(&session.look, &unsaved, files.are_all(), &session.drafter.branch));
    }
    session.server.stop().await;
    ended.map(|_| 0)
}

impl Session {
    /// Follow the files and the branch until something that has nothing to do with them goes wrong.
    async fn run(&mut self, ws: &mut Workspace, files: &mut Files, every: Duration) -> R<()> {
        self.drafter.follow().await?;
        self.update(&files.all).await?;
        let mut nth = files.nth();
        let mut looked = Instant::now();
        loop {
            let mut wait = files.look(ws);
            if self.along && self.went(ws, files).await? {
                nth = files.nth();
                self.update(&files.all).await?;
            }
            let moved = looked.elapsed() >= every && {
                looked = Instant::now();
                // A Hub that doesn't answer right now will do so later.
                self.drafter.follow().await.unwrap_or(false) | self.resemble(ws).await.unwrap_or(false)
            };
            if files.nth() != nth || moved {
                nth = files.nth();
                self.update(&files.all).await?;
            } else if self.due {
                // Whoever writes on meanwhile waits for nothing.
                let changes = async {
                    loop {
                        tokio::time::sleep(wait).await;
                        wait = files.look(ws);
                        if files.nth() != nth {
                            break;
                        }
                    }
                };
                tokio::select! {
                    done = self.test() => done?,
                    _ = changes => {}
                }
            } else {
                tokio::time::sleep(wait).await;
            }
        }
    }

    /// Go along if somebody has switched to another branch here: its files are other ones.
    async fn went(&mut self, ws: &mut Workspace, files: &mut Files) -> R<bool> {
        switch::recover(ws)?;
        let branch = branch_now(&ws.root);
        if branch == self.drafter.branch {
            return Ok(false);
        }
        match self.drafter.go_to(&branch).await {
            Ok(()) => {}
            Err(e) if e.code == "missing" => return Err(switch::is_gone(ws, &branch).await),
            // A Hub that doesn't answer right now will do so later.
            Err(_) => return Ok(false),
        }
        files.renew(ws);
        let at = self.drafter.at().await?;
        self.look.branch = Some(branch.clone());
        self.say(&[self.look.done(&format!("You work on {} now, at {}", self.look.bold(&branch), self.look.version(&at)))]);
        (self.at, self.before, self.first, self.stays, self.due) = (Some(at), None, None, false, true);
        self.wrong.clear();
        self.waits.clear();
        self.told.clear();
        self.failing.clear();
        Ok(true)
    }

    /// Have the environment as the project has its own now. Whether that is another way than before.
    async fn resemble(&mut self, ws: &mut Workspace) -> R<bool> {
        let setup = Setup::read(ws).await?;
        if setup == self.setup {
            return Ok(false);
        }
        let Drafter { envs, me, .. } = &mut self.drafter;
        envs.configure(DEV_ENV, None, Some(setup.grants(&self.allowed)), None, me, None).await?;
        let gone = self.setup.extra.keys().filter(|k| !setup.extra.contains_key(*k)).map(|k| (k.clone(), Value::Null));
        envs.set_config(DEV_ENV, setup.extra.clone().into_iter().chain(gone).collect(), me, None).await?;
        self.setup = setup;
        self.outgrown = true;
        Ok(true)
    }

    /// Serve the files as they are now, and say what that changes.
    async fn update(&mut self, files: &[Written]) -> R<()> {
        let first = self.before.is_none();
        let now = self.drafter.make(files).await?;
        self.unsaved.clone_from(&now.unsaved);
        // For the terminal, and without color for the pages.
        let (mut said, mut page) = (vec![], vec![]);
        let plain = Look::default();
        let was = self.served.as_ref().map(|s| s.ns.clone());
        let changes = self.changes(files, &now);
        let stays = self.serve(&now).await?;
        let stayed = std::mem::replace(&mut self.stays, stays.is_some());

        if first {
            let has = |d: &saved::Draft| d.says.keys().filter(|k| !k.contains(' ')).count();
            let fits = files.iter().zip(&now.files).filter_map(|(w, d)| Some((w.label.clone(), has(d.as_ref()?))));
            self.first = Some(fits.collect::<Vec<_>>()).filter(|f| !f.is_empty());
        } else if let Some(waits) = self.first.take() {
            said.push(words::first(&self.look, &waits, 0));
        }
        let at = self.drafter.at().await?;
        if self.at.replace(at.clone()).is_some_and(|was| was != at) {
            said.push(format!("{} is now {}", self.drafter.branch, self.look.version(&at)));
        }
        for (i, w) in files.iter().enumerate() {
            let fits = now.files[i].is_some() && now.wrong.iter().all(|(at, _)| *at != i);
            let was_wrong = fits && self.wrong.remove(&w.path).is_some();
            match changes.iter().find(|(at, _)| *at == i) {
                Some((_, c)) => said.push(words::changed(&self.look, &w.label, w.text.is_none(), c)),
                None if was_wrong && !first => said.push(words::changed(&self.look, &w.label, false, &Changes::default())),
                None => {}
            }
        }
        for (i, e) in &now.wrong {
            let w = &files[*i];
            let text = words::wrong(&plain, &w.label, e);
            // Once is enough while somebody writes another file.
            if self.wrong.insert(w.path.clone(), text.clone()).as_ref() != Some(&text) {
                said.push(words::wrong(&self.look, &w.label, e));
            }
            page.push(text);
        }
        let news: Vec<&Written> = now.waits.iter().map(|i| &files[*i]).collect();
        let waits: HashMap<String, u64> = news.iter().map(|w| (w.path.clone(), w.nth)).collect();
        if !news.is_empty() {
            let line = words::waits(&news.iter().map(|w| &*w.label).collect::<Vec<_>>(), &now.wrong.iter().map(|(i, _)| &*files[*i].label).collect::<Vec<_>>());
            // Again when somebody has changed one of them.
            if waits.iter().any(|(path, nth)| self.waits.get(path) != Some(nth)) {
                said.push(line.clone());
            }
            page.push(line);
        }
        self.waits = waits;
        // Without its routes a file that doesn't fit may be all that is missing.
        if let Some(why) = stays.filter(|why| now.wrong.is_empty() || !matches!(why, Stays::NoRoutes(Router::Missing(_)))) {
            said.push(words::stays(&self.look, &why));
            page.push(words::stays(&plain, &why));
        }
        if stayed && !self.stays && said.is_empty() {
            said.push(format!("{} the page shows the newest version", self.look.green("✓")));
        }
        if !page.is_empty() && !said.is_empty() {
            let same = was == self.served.as_ref().map(|s| s.ns.clone());
            let shows = match &self.served {
                None => "There is nothing to show yet.",
                Some(_) if first && now.files.iter().flatten().all(|d| !d.news) => "The page shows what is saved.",
                Some(_) if same => "The page stays as it was.",
                Some(_) => "The page shows the rest.",
            };
            if let Some(last) = said.last_mut() {
                *last = format!("{last}\n{}", self.look.dim(shows));
            }
        }
        self.server.says((!page.is_empty()).then(|| page.join("\n\n")).as_deref());
        said.extend(self.notes(files, &now));
        if !self.due
            && let Some(waits) = self.first.take()
        {
            said.insert(0, words::first(&self.look, &waits, 0));
        }
        self.say(&said);
        Ok(())
    }

    /// Say these in the terminal. What takes several lines stands apart from the rest.
    fn say(&mut self, blocks: &[String]) {
        let mut text = String::new();
        for block in blocks {
            let long = block.contains('\n');
            if long && !self.apart {
                text.push('\n');
            }
            text += &format!("{block}\n{}", if long { "\n" } else { "" });
            self.apart = long;
        }
        print!("{text}");
    }

    /// What somebody has changed in each file.
    fn changes(&mut self, files: &[Written], now: &Drafted) -> Vec<(usize, Changes)> {
        let mut next = Before { names: now.names.clone(), says: HashMap::new() };
        for (w, d) in files.iter().zip(&now.files).filter(|(w, _)| w.text.is_some()) {
            // One that doesn't fit is as it was.
            let was = || self.before.as_ref()?.says.get(&w.path).cloned();
            next.says.extend(d.as_ref().map(|d| d.says.clone()).or_else(was).map(|says| (w.path.clone(), says)));
        }
        let was = self.before.replace(next);
        let (Some(was), Some(now)) = (was, &self.before) else { return vec![] };
        let none = IndexMap::new();
        let of = |(i, w): (usize, &Written)| {
            let (before, says) = (was.says.get(&w.path), now.says.get(&w.path).unwrap_or(&none));
            let (before, new) = (before.unwrap_or(&none), before.is_none());
            let mut c = Changes::default();
            for key in says.keys().chain(before.keys().filter(|k| !says.contains_key(*k))).filter(|k| says.get(*k) != before.get(*k)) {
                let (name, docs) = key.split_once(' ').map_or((key.as_str(), false), |(_, name)| (name, true));
                let to = match (was.names.get(name), now.names.get(name)) {
                    _ if docs && new => continue,
                    _ if docs => &mut c.docs,
                    (None, Some(_)) => &mut c.new,
                    (Some(_), None) => &mut c.gone,
                    (Some(a), Some(b)) if a != b => &mut c.other,
                    _ => continue,
                };
                to.push(name.to_string());
            }
            c.docs.retain(|n| ![&c.new, &c.other, &c.gone].iter().any(|of| of.contains(n)));
            (!c.is_empty()).then_some((i, c))
        };
        files.iter().enumerate().filter_map(of).collect()
    }

    /// Serve this version, if it isn't. Why it can't be.
    async fn serve(&mut self, now: &Drafted) -> R<Option<Stays>> {
        let mut routes = self.setup.routes.clone();
        if !has_routes(&routes) {
            match self.drafter.envs.router_in(&now.names).await? {
                Router::Is(name) => {
                    routes.insert(ROUTER.to_string(), name);
                }
                other if routes.is_empty() => return Ok(Some(Stays::NoRoutes(other))),
                _ => {}
            }
        }
        if !self.outgrown && self.served.as_ref().is_some_and(|s| s.ns == now.ns && s.routes == routes) {
            return Ok(None);
        }
        let Drafter { envs, drafts, branch, draft, me, .. } = &mut self.drafter;
        envs.configure(DEV_ENV, Some(routes.clone()), None, None, me, None).await?;
        let rows = self.server.rows_up_to(Draft::MANY).await.map_err(|e| err("store", e))?;
        let of = envs.cb.ns_hash_of(branch).await?;
        let held = envs.cb.held(draft).await?;
        let opts = PromoteOptions { one_way: true, drop_pending: vec!["*".into()], held, draft: Some(Draft { of, rows }), ..Default::default() };
        match envs.promote(DEV_ENV, &now.ns, me, opts).await {
            Ok(_) => {}
            Err(e) if e.code == "blocked" => return Ok(Some(Stays::Blocked(Box::new(envs.blocked_by(&e).await?)))),
            Err(e) => return Ok(Some(Stays::Failed(e))),
        }
        drafts.served();
        if let Some(why) = self.server.refresh().await.unwrap_or_else(Some) {
            return Ok(Some(Stays::Server(why)));
        }
        self.served = Some(Served { ns: now.ns.clone(), names: now.names.clone(), routes });
        (self.outgrown, self.due) = (false, true);
        Ok(None)
    }

    /// What somebody who writes these files should know, each once for as long as it is so.
    fn notes(&mut self, files: &[Written], now: &Drafted) -> Vec<String> {
        let (look, branch) = (&self.look, &self.drafter.branch);
        let mut all = vec![];
        for (w, d) in files.iter().zip(&now.files).filter_map(|(w, d)| Some((w, d.as_ref()?))) {
            let newer = saved::newer(look, branch, &d.left, true);
            if !newer.is_empty() {
                all.push(format!("{}\n  {}", newer.join("\n"), look.dim(&format!("{} brings that into the file", saved::pulls(look, branch, &d.left)))));
            }
            all.extend(d.both.iter().map(|c| format!("{} {}: the page has what {} says", look.yellow("!"), c.both(branch), w.label)));
        }
        for t in &now.todos {
            let why = t.error.strip_prefix(&format!("{}: ", t.name)).unwrap_or(&t.error);
            all.push(format!("{} {} still uses the old version: {why}", look.yellow("!"), t.name));
        }
        all.extend(now.holes.iter().map(|h| format!("{} hole ?{} in {} has type {}", look.yellow("?"), h.name, h.def, h.ty)));
        let told = std::mem::replace(&mut self.told, all.iter().cloned().collect());
        all.retain(|n| !told.contains(n));
        all
    }

    /// Run the tests of what is served.
    async fn test(&mut self) -> R<()> {
        let Some(served) = &self.served else {
            self.due = false;
            return Ok(());
        };
        let tests = self.drafter.tests(&served.names).await?;
        self.due = false;
        let failing: Vec<_> = tests.iter().filter(|t| t.fails()).map(|t| (t.name.clone(), t.error.clone())).collect();
        let mut said: Vec<String> = vec![];
        if let Some(waits) = self.first.take() {
            said.push(words::first(&self.look, &waits, if failing.is_empty() { tests.len() } else { 0 }));
        } else if failing.is_empty() && !self.failing.is_empty() {
            said.push(format!("{} {}", self.look.green("✓"), shadow_deploy::tested::pass(tests.len())));
        }
        if !failing.is_empty() {
            said.push(words::failing(&self.look, &tests, failing != self.failing));
        }
        self.failing = failing;
        self.say(&said);
        Ok(())
    }
}
