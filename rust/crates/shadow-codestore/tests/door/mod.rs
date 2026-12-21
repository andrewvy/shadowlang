#![allow(dead_code)]
//! A stand-in for a Hub's door in front of the store service, for tests
//! of the store service alone: it keeps projects and tokens in memory, decides who is asking the
//! way Shadow Hub does, and hands each request under /p/<org>/<project>/ to
//! [StoreHost::serve]. Several doors can share one [Directory] (machines over one bucket).

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::body::Incoming;
use hyper::{Request, Response};
use rand::RngCore;
use shadow_codestore::limits::Plan;
use shadow_codestore::service::{Body, Handler, Listening, listen};
use shadow_codestore::tenancy::{HubOptions, StoreCaller, StoreHost, StoreProject};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

/// Projects and tokens, as the Shadowlang Hub's tables keep them.
#[derive(Default)]
pub struct Directory {
    /// org/name -> the project.
    pub projects: HashMap<String, StoreProject>,
    /// token -> (org/name, who it is).
    pub tokens: HashMap<String, (String, StoreCaller)>,
}

pub type Shared = Arc<Mutex<Directory>>;

/// A plan's limits, as a Hub hands them to the store service:
/// free and pro as the Hub has them, and tiny for tests of the limits.
pub fn plan_of(name: &str) -> Plan {
    const GIB: i64 = 1024 * 1024 * 1024;
    match name {
        "pro" => Plan::of("pro", 30_000, 100 * GIB, 1000),
        "tiny" => Plan::of("tiny", 6000, 300, 1),
        _ => Plan::of("free", 1200, GIB, 20),
    }
}

pub struct Door {
    pub url: String,
    pub host: Arc<StoreHost>,
    pub dir: Shared,
    listening: Listening,
}

fn hex(n: usize) -> String {
    let mut b = vec![0u8; n];
    rand::thread_rng().fill_bytes(&mut b);
    hex::encode(b)
}

fn json(status: u16, v: serde_json::Value) -> Response<Body> {
    let mut r = Response::new(Full::new(Bytes::from(v.to_string())).boxed());
    *r.status_mut() = hyper::StatusCode::from_u16(status).unwrap();
    r.headers_mut().insert("content-type", "application/json".parse().unwrap());
    r
}

async fn answer(host: Arc<StoreHost>, dir: Shared, req: Request<Incoming>) -> Response<Body> {
    let path = req.uri().path().to_string();
    let query = req.uri().query().map(|q| format!("?{q}")).unwrap_or_default();
    let parts: Vec<&str> = path.splitn(4, '/').collect();
    // /p/<org>/<name>/<rest>
    if parts.len() < 4 || !parts[0].is_empty() || parts[1] != "p" {
        return json(404, serde_json::json!({ "error": { "code": "missing", "message": "not found" } }));
    }
    let (org, rest) = (parts[2], parts[3]);
    let Some((name, sub)) = rest.split_once('/').map(|(n, s)| (n.to_string(), format!("/{s}"))) else {
        return json(404, serde_json::json!({ "error": { "code": "missing", "message": "not found" } }));
    };
    let slug = format!("{org}/{name}");
    let bearer = req.headers().get("authorization").and_then(|v| v.to_str().ok()).and_then(|h| h.strip_prefix("Bearer ")).map(str::to_string);
    let (project, caller) = {
        let d = dir.lock().unwrap();
        let project = d.projects.get(&slug).cloned();
        let caller = bearer.as_ref().and_then(|t| d.tokens.get(t)).filter(|(s, _)| *s == slug).map(|(_, c)| c.clone());
        (project, caller)
    };
    if sub.starts_with("/v1/") && caller.is_none() {
        let known = bearer.as_ref().is_some_and(|t| dir.lock().unwrap().tokens.contains_key(t));
        return if known {
            json(404, serde_json::json!({ "error": { "code": "missing", "message": "no such project" } }))
        } else {
            json(401, serde_json::json!({ "error": { "code": "auth", "message": "missing or unknown token" } }))
        };
    }
    host.serve(req, project.map(|p| p.store()).as_ref(), &format!("{sub}{query}"), caller).await
}

impl Door {
    /// A store service with `o` (port and public URL are the door's), and a door in front of it.
    pub async fn open(o: HubOptions, dir: Shared) -> Result<Door, String> {
        // Listen first, so the store service's links name the door's address.
        type Slot = Arc<Mutex<Option<(Arc<StoreHost>, Shared)>>>;
        let slot: Slot = Arc::new(Mutex::new(None));
        let s2 = slot.clone();
        let handler: Handler = Arc::new(move |req: Request<Incoming>| {
            let got = s2.lock().unwrap().clone();
            Box::pin(async move {
                match got {
                    Some((host, dir)) => answer(host, dir, req).await,
                    None => json(503, serde_json::json!({})),
                }
            })
        });
        let listening = listen(0, Some("127.0.0.1"), None, handler).await.map_err(|e| e.to_string())?;
        let url = format!("http://localhost:{}", listening.addr.port());
        let host = Arc::new(StoreHost::open(HubOptions { public_url: Some(url.clone()), ..o }).await.map_err(|e| e.message())?);
        *slot.lock().unwrap() = Some((host.clone(), dir.clone()));
        Ok(Door { url, host, dir, listening })
    }

    /// Make a project (its store's keys and setup token), on plan `plan`, and an admin token for it.
    pub async fn project(&self, slug: &str, plan: &str) -> (StoreProject, String) {
        let (org, name) = slug.split_once('/').unwrap();
        let p = StoreProject { id: hex(16), org: org.into(), name: name.into(), plan: plan_of(plan), members: vec![] };
        self.host.create(&p.store()).await.unwrap();
        self.dir.lock().unwrap().projects.insert(slug.into(), p.clone());
        let t = self.token(slug, "admin", &["read", "write", "admin"]);
        (p, t)
    }

    /// A token for `slug` acting as `principal` with these scopes.
    pub fn token(&self, slug: &str, principal: &str, scopes: &[&str]) -> String {
        let t = format!("shp_{}", hex(16));
        let caller = StoreCaller {
            principal: principal.into(),
            scopes: scopes.iter().map(|s| s.to_string()).collect(),
            envs: None,
            by: Some("operator".into()),
            token: Some(hex(32)),
        };
        self.dir.lock().unwrap().tokens.insert(t.clone(), (slug.into(), caller));
        t
    }

    /// Move a project to another plan.
    pub fn set_plan(&self, slug: &str, plan: &str) {
        if let Some(p) = self.dir.lock().unwrap().projects.get_mut(slug) {
            p.plan = plan_of(plan);
        }
    }

    pub fn addr(&self) -> std::net::SocketAddr {
        self.listening.addr
    }

    pub async fn close(self) {
        self.host.close().await;
        self.listening.close().await;
    }
}
