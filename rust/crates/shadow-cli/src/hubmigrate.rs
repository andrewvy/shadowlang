//! The operator's commands against the Shadowlang Hub's own tables (`--hub-env <env>`), and a
//! single-project Hub's store moved into the Shadowlang Hub (`shadow hub project import`).
//!
//! Each runs one of the Hub's own functions (`hub.ops.*`, `hub.migrate.addProject`) in the
//! environment that serves it, through the same handler `shadow serve` gives it, so what lands is
//! exactly what the Hub would have written itself. A moved-in project's store is served by the
//! CodeStore effect's store service (`shadow serve --code-store <dir>`).

use crate::Args;
use crate::hublink::count;
use crate::workspace::{R, err};
use serde_json::{Value, json};
use shadow_codestore::control::Control;
use shadow_codestore::tenancy::ProjectRecord;
use shadow_runtime::Value as V;
use std::collections::HashMap;
use std::sync::Arc;

/// Marks a token the Rust Hub limited to no environment at all (envs: []). The Shadowlang Hub's
/// [] means every environment; this is not an environment name (they are letters, digits, _ . -),
/// so such a token still matches none.
pub const NO_ENV: &str = "(none)";

fn ms(v: &Value, what: &str) -> R<i64> {
    match v {
        Value::Number(n) => n.as_i64().ok_or_else(|| err("internal", format!("{what}: not a whole number"))),
        Value::String(s) => shadow_deploy::util::parse_iso(s).ok_or_else(|| err("internal", format!("{what}: {s:?} is not a time"))),
        Value::Null => Ok(0),
        _ => Err(err("internal", format!("{what}: not a time"))),
    }
}

fn text(v: &Value, k: &str) -> String {
    v.get(k).and_then(Value::as_str).unwrap_or_default().to_string()
}

fn row(key: &str, value: Value) -> Value {
    json!({ "key": key, "value": value })
}

/// A project the store service just took in (a single-project Hub's store, moved with
/// `tenancy::import_project`) as the Shadowlang Hub's rows: the project and its tokens. Reads only.
pub async fn project_rows(ctl: &Control, p: &ProjectRecord) -> R<Value> {
    let arr = |v: &Value, k: &str| v.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
    let mut projects = vec![];
    let mut tokens = vec![];
    {
        let (id, org, name) = (p.id.clone(), p.org.clone(), p.name.clone());
        projects.push(row(&format!("{org}/{name}"), json!({ "id": id, "org": org, "name": name, "created": ms(&json!(p.created), "a project's created")? })));
        let list = ctl.read::<Value>(&format!("projects/{id}/tokens")).await?.unwrap_or_else(|| json!({}));
        for t in arr(&list, "tokens") {
            let envs = match t.get("envs") {
                Some(Value::Array(e)) if e.is_empty() => json!([NO_ENV]),
                Some(Value::Array(e)) => json!(e),
                _ => json!([]),
            };
            tokens.push(row(
                &text(&t, "hash"),
                json!({
                    "project": id, "principal": text(&t, "principal"), "scopes": t.get("scopes").cloned().unwrap_or(json!([])),
                    "envs": envs, "created": ms(t.get("created").unwrap_or(&Value::Null), "a token's created")?, "by": text(&t, "by"),
                }),
            ));
        }
    }
    let mut doc = json!({ "projects": projects, "tokens": tokens });
    for t in ["accounts", "names", "orgs", "plans", "passkeyOwners", "operators", "sessions", "sessionsOf", "challenges", "invites", "devices", "userCodes"] {
        doc[t] = json!([]);
    }
    Ok(doc)
}

// ---------- running the Hub's own functions ----------

// The Hub's own functions run through `shadow call`'s machinery (call.rs): the environment's
// code, its tables where `shadow serve` keeps them, only the effects each one needs.
use crate::call::call_in_env;

/// A Shadowlang Result's Ok value, or its Err (Text) as an error.
fn ok_of(v: V, what: &str) -> R<V> {
    match &v {
        V::Ctor(c) if &*c.c == "Ok" => Ok(c.a.first().cloned().unwrap_or(V::Unit)),
        V::Ctor(c) if &*c.c == "Err" => Err(err(
            "usage",
            format!("{what}: {}", c.a.first().and_then(|x| x.as_str()).map(str::to_string).unwrap_or_else(|| shadow_runtime::show_value(&c.a[0]))),
        )),
        _ => Ok(v),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as i64).unwrap_or(0)
}

/// `shadow hub project import|operator rotate|invite|plan|token ... --hub-env <env>`: None when this is not one.
pub async fn command(a: &Args, ctl: impl Fn() -> R<Arc<Control>>) -> R<Option<u8>> {
    let p = |i: usize| a.pos.get(i).map(String::as_str);
    let sub = p(1).unwrap_or("");
    let target = a.flag("hub-env").map(str::to_string);
    let Some(env) = target else { return Ok(None) };
    if matches!(sub, "operator" | "invite" | "plan" | "token") {
        eprintln!(
            "warning: --hub-env for operator commands is deprecated and goes in the next release: with SHADOW_HUB_OPERATOR_TOKEN set, `shadow hub {sub} ..` asks the Hub's API (docs/hub-api.md); only the first operator token is made on the machine (shadow call {env} hub.ops.rotateOperator <now ms> --grant Db,Random)"
        );
    }
    if sub == "project" && p(2) == Some("import") {
        // A single-project Hub's store moved in (shadow hub project import), then listed in the Shadowlang Hub's tables.
        let (Some(slug), Some(from), Some(from_dir), Some(objects)) = (p(3), a.flag("from"), a.flag("from-dir"), a.flag("objects")) else {
            return Err(err(
                "usage",
                "shadow hub project import <org>/<project> --dir <hub store dir> --objects <this Hub's bucket> --from <old bucket> --from-dir <old Hub's dir> --hub-env hub (old bucket key in SHADOW_FROM_ACCESS_KEY_ID / SHADOW_FROM_SECRET_ACCESS_KEY)",
            ));
        };
        let base: HashMap<String, String> = std::env::vars().collect();
        let mut from_env = base.clone();
        for (k, f) in [("AWS_ACCESS_KEY_ID", "SHADOW_FROM_ACCESS_KEY_ID"), ("AWS_SECRET_ACCESS_KEY", "SHADOW_FROM_SECRET_ACCESS_KEY")] {
            if let Some(v) = from_env.get(f).cloned() {
                from_env.insert(k.into(), v);
            }
        }
        let open = |addr: &str, vars: &HashMap<String, String>| -> R<Arc<dyn shadow_store::ObjectStore>> {
            Ok(Arc::new(shadow_store::bucket::open_bucket(addr, vars).map_err(|e| err("usage", e.to_string()))?))
        };
        // Refused before anything is copied: the Hub's tables say which names are taken.
        let taken = call_in_env(a, &env, "hub.migrate.hasProject", vec![V::text(slug)], &["Db"]).await?;
        if matches!(taken, V::Bool(true)) {
            return Err(err("exists", format!("project {slug} already exists")));
        }
        let ctl = ctl()?;
        let r = shadow_codestore::tenancy::import_project(
            &ctl,
            slug,
            std::path::Path::new(from_dir),
            open(from, &from_env)?,
            open(objects, &base)?,
            a.on("force"),
            &|m| eprintln!("{m}"),
        )
        .await?;
        let doc = project_rows(&ctl, &r.project).await?;
        let v = call_in_env(a, &env, "hub.migrate.addProject", vec![V::json(doc)], &["Db"]).await?;
        let tokens = ok_of(v, "the Shadowlang Hub refused the project")?.as_int().unwrap_or(0);
        let name = format!("{}/{}", r.project.org, r.project.name);
        eprintln!(
            "✓ Imported {name}: {} and {}. Its Hub key is unchanged, so servers that pin it keep working.",
            count(r.objects, "object"),
            count(tokens, "token")
        );
        eprintln!("Point its apps at <hub url>/p/{name} with the tokens they already have.");
        return Ok(Some(0));
    }
    if sub == "operator" && p(2) == Some("rotate") {
        let v = call_in_env(a, &env, "hub.ops.rotateOperator", vec![V::Int(now_ms())], &["Db", "Random"]).await?;
        println!("{}", v.as_str().unwrap_or_default());
        eprintln!("Every older operator token stopped working. Keep this one somewhere safe.");
        return Ok(Some(0));
    }
    if sub == "invite" {
        let days: i64 = match a.flag("days") {
            Some(d) => d.parse().map_err(|_| err("usage", format!("bad --days {d}: a whole number of days")))?,
            None => 0,
        };
        let s = |k: &str| V::text(a.flag(k).unwrap_or_default());
        let v = call_in_env(a, &env, "hub.ops.invite", vec![s("org"), s("role"), s("note"), V::Int(days), V::Int(now_ms())], &["Db", "Random"]).await?;
        let made = ok_of(v, "no invite")?;
        let code = made.field("code").and_then(|c| c.as_str()).unwrap_or_default().to_string();
        let expires = made.field("expires").and_then(V::as_int).unwrap_or(0);
        let base = a.flag("public-url").unwrap_or("<hub address>").trim_end_matches('/').to_string();
        println!("{base}/signup?invite={code}");
        let into = a.flag("org").map(|o| format!(" and adds it to {o}")).unwrap_or_default();
        eprintln!("Send this link to one person. It makes one account{into}, and expires {}.", &shadow_deploy::util::iso(expires)[..10]);
        return Ok(Some(0));
    }
    if sub == "plan"
        && let (Some(org), Some(plan)) = (p(2), p(3))
    {
        let v = call_in_env(a, &env, "hub.ops.plan", vec![V::text(org), V::text(plan)], &["Db"]).await?;
        ok_of(v, "no change")?;
        println!("{org} is on the {plan} plan");
        return Ok(Some(0));
    }
    if sub == "token"
        && let Some(project) = a.flag("project")
    {
        let Some(principal) = p(2) else {
            return Err(err("usage", "shadow hub token --hub-env hub --project <org>/<project> <principal> --scopes read,write [--env dev,..]"));
        };
        let scopes: Vec<String> = a.flag("scopes").unwrap_or("read,write").split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect();
        let envs: Vec<String> = a.flag("env").map(|e| e.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
        let list = |xs: &[String]| V::list(xs.iter().map(V::text).collect());
        let v =
            call_in_env(a, &env, "hub.ops.token", vec![V::text(project), V::text(principal), list(&scopes), list(&envs), V::Int(now_ms())], &["Db", "Random"])
                .await?;
        println!("{}", ok_of(v, "no token")?.as_str().unwrap_or_default());
        let only = if envs.is_empty() { "; every environment".to_string() } else { format!("; only {}", envs.join(", ")) };
        eprintln!("token for {principal} in {project} ({}{only}). It is shown once.", scopes.join(", "));
        return Ok(Some(0));
    }
    Err(err(
        "usage",
        "with --hub-env: shadow hub project import | operator rotate | invite [--org o --role r --days n --note ..] | plan <org> <plan> | token --project <org>/<project> <principal>",
    ))
}
