//! The flags each command takes. One it doesn't take is refused before the command does anything:
//! `shadow promote --env prod` would promote dev, and `shadow edit app.shd --branch fix` edit main.

use crate::Args;
use crate::workspace::{R, err_help};
use serde_json::{Value, json};
use shadow_core::error::ShadowError;
use shadow_core::text::line;
use shadow_lang::diagnostics::close_matches;

/// What every command takes: the branch, who acts, how to answer, and how to wait for an approval.
const COMMON: &[&str] = &["on", "as", "json", "help", "version", "wait", "no-wait", "no-browser"];

/// What saving a file takes, whichever way it is called.
const EDIT: &[&str] = &["intent", "base", "replace", "promote", "one-way", "drop-pending", "approve-as", "notify", "data", "db", "allow", "warn", "deny"];

/// What each command takes besides. In a debug build, reading a flag that isn't here panics.
const COMMANDS: &[(&str, &[&str])] = &[
    ("init", &["no-dev", "no-std", "no-agents", "no-app"]),
    ("edit", EDIT),
    ("rename", &["intent"]),
    ("delete", &["intent"]),
    ("save", EDIT),
    ("pull", &["all"]),
    ("clone", &[]),
    ("ls", &["all", "long"]),
    ("view", &[]),
    ("deps", &[]),
    ("callers", &[]),
    ("pack", &["budget"]),
    ("doc", &["list", "md", "check", "out", "title", "app", "openapi"]),
    ("guide", &[]),
    ("explain", &[]),
    ("find", &["env"]),
    ("run", &["config"]),
    ("eval", &["config"]),
    ("repl", &["config"]),
    ("call", &["grant", "data", "data-lease", "db", "config"]),
    ("test", &[]),
    ("log", &["limit"]),
    ("branches", &["all"]),
    ("branch", &["merged", "all"]),
    ("switch", &["new"]),
    ("fork", &[]),
    ("merge", &["into"]),
    ("changes", &["limit"]),
    ("pick", &["into"]),
    ("back-out", &["with-dependents"]),
    ("diff", &[]),
    ("scratch", &["find", "env", "callers", "out"]),
    ("request", &["into", "title", "description", "state", "all", "about", "env", "key", "by"]),
    (
        "env",
        &[
            "like",
            "grant",
            "route",
            "unroute",
            "routes",
            "router",
            "no-router",
            "schedule",
            "unschedule",
            "request-steps",
            "job-steps",
            "force",
            // What `shadow trust env` takes, for the rule of the environment.
            "approvals",
            "off",
            "strict",
            "relaxed",
            "approve",
            "writes",
            "min",
            "irreversible-min",
            "not-initiator",
            "rollback",
            "key",
            "by",
        ],
    ),
    ("secret", &["for", "force"]),
    ("schedules", &["data", "db"]),
    ("jobs", &["data", "db"]),
    ("workflows", &["data", "db"]),
    ("check", &["from", "to", "grant", "one-way", "drop-pending", "approve-as", "notify", "data", "db"]),
    ("promote", &["from", "to", "grant", "one-way", "drop-pending", "approve-as", "notify", "data", "db"]),
    ("forward", &["to", "grant", "one-way", "drop-pending", "approve-as", "notify", "data", "db"]),
    ("rollback", &["to", "notify", "data", "db"]),
    ("dev", &["port", "host", "config", "db", "empty", "grant"]),
    (
        "serve",
        &[
            "port",
            "host",
            "data",
            "keep",
            "data-lease",
            "db",
            "config",
            "tls-cert",
            "tls-key",
            "no-background",
            "jobs",
            "request-memory",
            "log",
            "client-ip-header",
            "secure-cookies",
            "env-key-file",
            "objects",
            "master-key-file",
            "code-store",
            "code-store-objects",
            "code-store-packs",
            "gc-every",
            "machine-id",
            "usage-webhook",
            "own-buckets-allow-http",
            "own-buckets-allow-private",
        ],
    ),
    ("gc", &["events", "files", "dry-run", "data", "db"]),
    ("requests", &["env", "all"]),
    ("approve", &["env", "key", "by"]),
    ("comment", &["env", "about"]),
    ("reject", &["env", "about"]),
    ("reopen", &["env", "about"]),
    ("key", &[]),
    (
        "trust",
        &[
            "human",
            "agent",
            "hub",
            "dev",
            "key",
            "by",
            "threshold",
            "reason",
            "strict",
            "relaxed",
            "approve",
            "writes",
            "min",
            "irreversible-min",
            "not-initiator",
            "rollback",
            "approvals",
            "always",
            "off",
            "none",
            "next",
            "any",
            "retire",
            "distrust",
            "allow",
            "require-post-quantum",
        ],
    ),
    ("agent", &["scopes", "ttl", "key", "by"]),
    ("fix", &["maybe", "holes", "dry-run", "allow", "warn", "deny"]),
    ("lint", &["in", "reason", "allow", "warn", "deny"]),
    ("lib", &["allow", "registry", "version", "notes", "require-human", "key", "handoff-key", "withdraw", "dry-run"]),
    ("store", &["to", "dry-run", "grace", "force"]),
    (
        "hub",
        &[
            "force",
            "yes",
            "org",
            "role",
            "days",
            "note",
            "link",
            "no-link",
            "bring",
            "leave",
            "project",
            "projects",
            "scopes",
            "env",
            "name",
            "hub",
            "hub-url",
            "hub-env",
            "operator-token-file",
            "no-service",
            "client-ip-header",
            "env-key-file",
            "ssh-key",
            "app",
            "region",
            "bucket",
            "env-bucket",
            "out",
            "dir",
            "port",
            "host",
            "public-url",
            "objects",
            "env-objects",
            "no-memory",
            "gc-every",
            "packs",
            "tls-cert",
            "tls-key",
            "trust-root",
            "admin-token-file",
            "print-setup-link",
            "from",
            "from-dir",
            "data",
            "data-lease",
            "db",
            "config",
        ],
    ),
    ("mcp", &[]),
    ("lsp", &[]),
    ("hash", &[]),
];

/// Flags that are read only to say what took their place.
const GONE: &[(&str, &[&str])] = &[("serve", &["hub-store", "hub-store-objects", "hub-store-packs"]), ("hub", &["shadowlang", "rust", "systemd"])];

/// What people call one of ours, from other tools or from another command.
const OTHER_NAMES: &[(&str, &str)] =
    &[("branch", "on"), ("message", "intent"), ("m", "intent"), ("identity", "as"), ("output", "out"), ("allow", "grant"), ("c", "new"), ("create", "new")];

/// Flags of other tools that are commands here.
const COMMANDS_HERE: &[(&str, &[&str], &str)] = &[("branch", &["d", "D", "delete"], "`shadow branch rm <branch>` deletes one")];

fn own(cmd: &str) -> Option<&'static [&'static str]> {
    COMMANDS.iter().find(|c| c.0 == cmd).map(|c| c.1)
}

fn gone(cmd: &str, flag: &str) -> bool {
    GONE.iter().any(|(c, flags)| *c == cmd && flags.contains(&flag))
}

/// The subcommands of a command, `create` and `set` for `env`.
fn subcommands(cmd: &str) -> Vec<&'static str> {
    let first = crate::USAGE.iter().find(|u| u.0 == cmd).and_then(|u| u.1.first()).copied().unwrap_or_default();
    first.split('|').filter(|w| !w.starts_with(['<', '[']) && !w.is_empty()).collect()
}

/// The commands, or the one that is asked for, each with its subcommands and flags: what
/// `shadow help all --json` prints, and what 1.x keeps (docs/compatibility.md).
pub fn listing(asked: &str) -> Value {
    let mut commands = crate::commands();
    commands.sort();
    commands.retain(|c| own(c).is_some() && (asked == c || !crate::commands().iter().any(|x| x == asked)));
    let commands: Vec<Value> = commands.iter().map(|c| json!({ "name": c, "subcommands": subcommands(c), "flags": own(c) })).collect();
    json!({ "commands": commands, "flags": COMMON })
}

/// The variable that sets an option of `shadow serve`: SHADOW_CLIENT_IP_HEADER for `--client-ip-header`.
pub fn variable(flag: &str) -> String {
    format!("SHADOW_{}", flag.to_uppercase().replace('-', "_"))
}

/// The options that can be variables: all of `shadow serve` but the settings, whose names are
/// SHADOW_CONFIG_<name>.
pub fn of_serve() -> Vec<&'static str> {
    own("serve").unwrap_or_default().iter().copied().filter(|f| *f != "config").collect()
}

/// `a` with the options among `flags` that come as variables, as containers and service files set
/// them. The command line wins.
pub fn with_variables(a: &Args, flags: &[&str], var: impl Fn(&str) -> Option<String>) -> Args {
    let mut a = a.clone();
    for flag in flags {
        // Kubernetes sets SHADOW_PORT=tcp://.. for a service that is called `shadow`.
        let said = var(&variable(flag)).filter(|v| !v.is_empty() && !v.starts_with("tcp://"));
        if let Some(v) = said.filter(|_| !a.has(flag)) {
            let v = if v == "1" && crate::SWITCHES.contains(flag) { "true".into() } else { v };
            a.flags.insert(flag.to_string(), vec![v]);
        }
    }
    a
}

/// Whether a command takes a flag. `shadow store` is also the old name of `shadow hub`.
pub fn takes(cmd: &str, flag: &str) -> bool {
    COMMON.contains(&flag) || own(cmd).is_none_or(|f| f.contains(&flag)) || gone(cmd, flag) || (cmd == "store" && takes("hub", flag))
}

/// A command has no such subcommand. `verbs`: those that it has.
pub fn no_verb(cmd: &str, other: &str, verbs: &[&str]) -> Box<ShadowError> {
    let help = match close_matches(other, &verbs.iter().map(|v| v.to_string()).collect::<Vec<_>>()).first() {
        Some(verb) => format!("there is `shadow {cmd} {verb}`"),
        None => format!("`shadow help {cmd}` says what there is"),
    };
    err_help("usage", format!("there is no `shadow {cmd} {}`", line(other)), "S0802", &[&help])
}

/// One word for a shell.
pub fn quoted(s: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_-./:=@%+,".contains(c);
    if !s.is_empty() && s.chars().all(plain) { s.into() } else { format!("'{}'", s.replace('\'', "'\\''")) }
}

/// Refuse a flag the command doesn't take, and one that is there without its value.
pub fn check(a: &Args) -> R<()> {
    let Some(cmd) = a.pos.first().map(String::as_str).filter(|c| own(c).is_some()) else { return Ok(()) };
    // As it was written, its name and its value.
    let long = a.flags.iter().map(|(k, v)| (k.as_str(), v.last().map(String::as_str).filter(|v| *v != "true")));
    let lints = a.lint_flags.iter().map(|(l, v)| (l.as_str(), Some(v.as_str())));
    let long = long.chain(lints).filter(|(k, _)| !takes(cmd, k)).map(|(k, v)| (format!("--{k}"), k, v));
    // `-m` would be taken for a name or a file. What `run` and `call` pass on may look like one, and so may code.
    let short = a.pos.iter().skip(1).filter(|p| !matches!(cmd, "run" | "call" | "eval") && is_short(p)).map(|p| (p.clone(), &p[1..], None));
    if let Some((said, name, value)) = long.chain(short).min() {
        let value = value.map(|v| format!(" {}", quoted(v))).unwrap_or_default();
        let known = || COMMON.iter().chain(own(cmd).unwrap_or_default()).map(|f| f.to_string()).collect::<Vec<_>>();
        let mut help = vec![];
        if name == "env" && crate::USAGE.iter().any(|u| u.0 == cmd && u.1.iter().any(|x| x.contains("<env>") || x.starts_with("[env]"))) {
            help.push(format!("the environment is an argument of its own: `shadow {cmd}{}`", if value.is_empty() { " <env>" } else { &value }));
        } else if let Some((.., here)) = COMMANDS_HERE.iter().find(|c| c.0 == cmd && c.1.contains(&name)) {
            help.push(here.to_string());
        } else if let Some((_, ours)) = OTHER_NAMES.iter().find(|n| n.0 == name && takes(cmd, n.1)) {
            help.push(format!("here it is `--{ours}{value}`"));
        } else if let Some(near) = close_matches(name, &known()).first() {
            help.push(format!("a flag with a similar name exists: `--{near}`"));
        }
        help.push(format!("`shadow help {cmd}` shows what it takes"));
        return Err(err_help("usage", format!("`shadow {cmd}` has no flag `{said}`"), "S0801", &help.iter().map(String::as_str).collect::<Vec<_>>()));
    }
    match a.bare.iter().min() {
        Some(k) => Err(err_help("usage", format!("`--{k}` needs a value"), "S0801", &[&format!("`shadow help {cmd}` shows what it takes")])),
        None => Ok(()),
    }
}

/// `-m`, `-am`: a dash and one or two letters.
fn is_short(p: &str) -> bool {
    p.strip_prefix('-').is_some_and(|r| (1..=2).contains(&r.len()) && r.chars().all(|c| c.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HELP, commands, parse_args};

    fn said(line: &str) -> String {
        let a = parse_args(&line.split(' ').map(str::to_string).collect::<Vec<_>>());
        match check(&a) {
            Ok(()) => String::new(),
            Err(e) => format!("{} | {}", e.text, e.help.iter().map(|h| h.message.clone()).collect::<Vec<_>>().join(" | ")),
        }
    }

    #[test]
    fn a_flag_that_a_command_does_not_take_is_refused() {
        assert_eq!(
            said("promote --env prod"),
            "`shadow promote` has no flag `--env` | the environment is an argument of its own: `shadow promote prod` | `shadow help promote` shows what it takes"
        );
        assert_eq!(said("edit app.shd --branch fix"), "`shadow edit` has no flag `--branch` | here it is `--on fix` | `shadow help edit` shows what it takes");
        assert_eq!(said("edit app.shd -m why"), "`shadow edit` has no flag `-m` | here it is `--intent` | `shadow help edit` shows what it takes");
        assert_eq!(
            said("env set prod --allow Clock"),
            "`shadow env` has no flag `--allow` | here it is `--grant Clock` | `shadow help env` shows what it takes"
        );
        assert!(said("promote prod --onw-way").contains("a flag with a similar name exists: `--one-way`"));
        assert_eq!(said("edit app.shd --intent"), "`--intent` needs a value | `shadow help edit` shows what it takes");
        assert_eq!(said("lib add acme/text --allow --json"), "`--allow` needs a value | `shadow help lib` shows what it takes");
        for fine in [
            "edit app.shd --intent why --on fix --promote",
            "edit - --promote=prod --data tigris://b/x",
            "promote prod --no-wait --json",
            "promote --wait=10m",
            "run f -5 -x",
            "store upgrade --packs",
            "nonsense --x",
            "lib add acme/text --version 0.1.0 --as t --allow Clock",
            "lint app.shd -D unused_variable --allow=todo",
            "hash -",
        ] {
            assert_eq!(said(fine), "", "{fine}");
        }
    }

    #[test]
    fn the_listing_has_each_command_with_its_flags() {
        let all = listing("all");
        assert_eq!(all["commands"].as_array().unwrap().len(), commands().len() - 1, "all but `help`");
        let one = listing("rename");
        assert_eq!(one["commands"], json!([{ "name": "rename", "subcommands": [], "flags": ["intent"] }]));
        assert_eq!(listing("jobs")["commands"][0]["subcommands"], json!(["retry", "drop"]));
        // One that is refused with its new name is no longer one of its flags.
        assert!(takes("serve", "hub-store") && !listing("serve").to_string().contains("hub-store"));
    }

    /// Every command has its entry, and takes every flag and subcommand that `shadow help` shows for it.
    #[test]
    fn each_command_takes_what_the_help_shows() {
        for c in commands().iter().filter(|c| *c != "help") {
            assert!(own(c).is_some(), "flags.rs has no entry for `shadow {c}`");
        }
        let flag = regex::Regex::new(r"--([a-z][a-z-]*)").unwrap();
        let mut entry: Vec<&str> = vec![];
        for l in HELP.lines().chain(crate::libcli::LIB_HELP.lines()) {
            if let Some(e) = l.strip_prefix("  shadow ") {
                let word = |w: &str| w.split('|').all(|w| !w.is_empty() && w.chars().all(|c| c.is_ascii_lowercase() || c == '-'));
                let words: Vec<&str> = e.split(' ').take_while(|w| word(w)).collect();
                if let [cmd, sub, ..] = words[..]
                    && !subcommands(cmd).is_empty()
                {
                    assert!(sub.split('|').all(|s| subcommands(cmd).contains(&s)), "USAGE leaves out `shadow {cmd} {sub}`");
                }
                entry = e.split(" | ").filter_map(|c| c.split_whitespace().next()).collect();
            } else if !l.starts_with("   ") {
                entry.clear();
            }
            for f in flag.captures_iter(l).map(|c| c.get(1).unwrap().as_str()) {
                assert!(entry.is_empty() || entry.iter().any(|c| own(c).is_some() && takes(c, f)), "no command of this line takes --{f}: {l}");
            }
        }
    }
}
