//! `shadow`, the command line. Every command takes --json for agents.

#[macro_use]
mod term;

mod admin;
mod approve;
mod background;
mod call;
mod clone;
mod dev;
mod flags;
mod format;
mod hubaccount;
mod hubcli;
mod hublink;
mod hubmigrate;
mod joining;
mod libcli;
mod logs;
mod machines;
mod rehash;
mod requestcli;
mod saving;
mod servers;
mod standing;
mod starter;
mod storecli;
mod switch;
mod typed;
mod vault;
mod workspace;

use admin::{Landed, RuleFlags, env_rule, key_for, list_pending_trust, load_pending_trust, parse_ttl, sign_and_land, trust_init};
use approve::Change;
use format::{Row, describe_algorithms, describe_trust, format_changes, format_edit, format_held, format_review, lint_table, listing, names_only};
use hublink::count;
use serde_json::{Map, Value, json};
use shadow_codebase::fix::{FixOptions, line_diff};
use shadow_codebase::{EditRequest, Listed, NsMap, TableNames};
use shadow_core::ast::{Def, Type};
use shadow_core::error::{Help, ShadowError};
use shadow_core::{FsStore, check_object, nested, short_hash};
use shadow_deploy::brings;
use shadow_deploy::comments::{self, About};
use shadow_deploy::env::{PromoteOptions, SetConfig};
use shadow_deploy::keys::{expand_home, write_private};
use shadow_deploy::limits;
use shadow_deploy::look::{Look, pad, table, width};
use shadow_deploy::records::{EnvRecord, adoption_of};
use shadow_deploy::renew;
use shadow_deploy::routes::Router;
use shadow_deploy::tables::{self, Done};
use shadow_deploy::trust::AlgPolicy;
use shadow_deploy::util::{handle, iso_now};
use shadow_deploy::{Sign, SshKeygenSigner, approved_with};
use shadow_lang::core::table_library;
use shadow_lang::diagnostics::{RenderOpts, close_matches, diagnostic_json, explain, explain_index, render_all, render_warnings};
use shadow_lang::lint::{GROUPS, Level, LintConfig, check_lint_name};
use shadow_tools::nav::{Hit, Navigator};
use shadow_tools::saved;
use shadow_tools::workbench::{Diag, SaveOptions, SaveResult, save_workbench, split_doc};
use std::collections::HashMap;
use std::io::IsTerminal;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use term::{look, stderr_color, stdout_color};
use workspace::{
    DEV_ENV, Data, Init, R, Workspace, err, err_help, folder_of, human_keys, human_signer, init_workspace, no_project, open_data_store, open_workspace,
    open_workspace_with, remember_trust_root, root_above, root_here, workspace_root, write_config,
};

/// What `shadow` says by itself: enough to start with, and where the rest is.
const START: &str = r#"Shadowlang: a language and runtime for building web applications

Start
  shadow init                         make a project in this folder, with a page to start from
  shadow clone <org>/<project>        or get one from a Hub: a folder with its code as files
  shadow guide [words]                the language's guide, by topic
  shadow doc <name>                   what a function, type or module is for

Write
  shadow save [file]                  add or change what your files define, all of them or one
  shadow ls [text]                    what there is
  shadow find <query>                 by name, type (": Text -> Int") or effect ("!Net")
  shadow view <name>                  its source
  shadow scratch <name> --out <file>  its source in a file; change that, then `shadow save <file>`
  shadow run <name> [args]            run a function
  shadow test [name]                  run the tests, all or those of one definition
  shadow log                          what changed, and which version each environment has

Serve
  shadow dev [file]                   serve the app from your files, and follow them
  shadow promote [env]                put your code on an environment (dev, unless you name one)
  shadow serve [env]                  run its server on this machine
  shadow rollback <env>               go back to the version before

Share
  shadow hub login <address>          sign in to a Hub, then `shadow hub project create`
  shadow switch <branch>              work on a branch, a new one or one that is there
  shadow request open                 offer its changes for review
  shadow pull [file]                  bring what others changed and added into your files
  shadow lib add <owner/name>         use a library; `shadow lib search` finds one

shadow help <command>                 all that a command does
shadow help all                       every command"#;

const HELP: &str = "Codebase
  shadow init [--no-app] [--no-agents]      make a project in this folder. Its code is kept in ./.shadow (or
              [--no-dev] [--no-std]         $SHADOW_HOME). It starts with a page, app.shd, an AGENTS.md that
                                            tells coding agents how to work here, an environment dev and std
  shadow dev [<file>..]                     serve the app from its files, all of this folder's or only these, and
                                            bring each change to the open pages. It saves nothing: what it tries
                                            out has a database of its own, in .shadow/dev
             [--port 8080] [--host 0.0.0.0]   the next free port and this machine alone, unless you say so
             [--grant Net<https://..>]      allow what can't be undone, in this folder from now on
             [--empty] | [--db sqlite:app.db]   start with an empty database | use this one
             [--config name=value ..]       settings Config.get answers
  shadow save [<file>..]                    add or change what these files define, or all of the project's .shd
                                            files, as one change: all of it is saved, or nothing. What others
                                            changed since stays as it is on the branch. A Markdown file,
                                            docs/intro.md, is the guide `intro`; README.md is the front page
              [--intent ..] [--base <version>]   why, for the log | the version that the files were written for
              [--promote[=<env>]]           then run the tests and promote the branch (to dev, or <env>)
              [--replace[=<name>,..]]       save it although others changed the same: it has both changes, or
                                            goes back on purpose; with names, these as the files have them
  shadow save -                             add or change what is piped in
  shadow pull                               bring what others changed on the branch, and what is new on it, into
                                            the project's files. What you took out of them stays out. Where
                                            there are none yet, all of its code comes as files
              [--all]                       also what else no file here has
  shadow pull <file>..                      bring what others changed into these files, and nothing new
  shadow edit <file>                        the same as save
  shadow rename <old> <new> | delete <name>|<file>..
  shadow ls [<text>] [--long]               the names and what each is, or only those with the text in their
                                            name or type; more than 60 are names only, unless --long
  shadow view <name> | deps <name> | callers <name> | pack <name>
  shadow find <query> [--env <env>]         by name, type (': Text -> Int'), effect ('!Net': what can change
                                            things elsewhere) or address ('GET /notes/42': what answers it)
  shadow scratch <name>.. [--out <file>]    the source of these in one file, to change and save again; or of
                 [--find <query>]           what a query finds, or of a name and everything that uses it
                 [--callers <name>]
  shadow doc [--list]                       the README and guides (a README.md saved with `shadow save`)
  shadow doc <name> [--md]                  a definition's, built-in's, namespace's or library's docs
  shadow guide [words..]                    what the language's guide says about them; alone, its topics
  shadow doc --check                        stale docs and links whose target is gone
  shadow doc --out <dir> [--title ..]       the docs as a static site: HTML, Markdown copies, llms.txt
  shadow doc --app <env> | --openapi <env>  what an environment serves: routes, schedules, tables; or OpenAPI 3.1
  shadow run <name> [args..]                run with test handlers (fake Db, fixed clock)
  shadow call <env> <fn> [args..] --grant Db,Random [--data <bucket or folder> [--data-lease]] [--db ..] [--config k=v]
                                            run one function of a promoted environment once, on its real
                                            tables, with only the named effects (each one the env grants);
                                            args: Text as written, others JSON; prints the answer (a Result's
                                            Ok; an Err fails the command)
  shadow test [<name>..]                    run the tests, or only those with a name like that and those that
                                            use the definition of that name. Results are kept by hash, so a
                                            test runs again only when something that it uses has changed

Changes and branches
  A version goes by its name (keen-meadow), by the first digits of its hash, or by a branch or an
  environment that has it. A change goes by its id, or by the version it made.
  shadow log [branch] [--limit 20]          a branch's changes, newest first, and which of them each environment has
  shadow changes [branch] [--limit 20]      what each of them changed, their ids, and the conflicts the branch holds
  shadow switch <branch> [--new]            work on this branch here from now on: commands are about it, and the
                                            files become its files. What isn't saved stays with the branch you
                                            leave, and is there when you come back. A branch that isn't there
                                            is made (--new: also when another has a name like it), and takes
                                            along what isn't saved
  shadow branches [--on main]               what each branch has now, and how far that is ahead of main or behind it
  shadow fork [<from>] <new>                make a branch and stay on yours; `--on <new>` works on it
  shadow merge <from> [into]                add the changes <from> has to the branch you are on, or to another; the
                                            changes of your own go to main
  shadow pick <change> [--into <branch>]    add a change, and what it depends on, to a branch, or bring
                                            back one that was backed out there
  shadow back-out <change> [--with-dependents]   take one change back; later work stays. This is a change
                                            too, which a request can offer
  shadow diff <version> <version>           what is different between two

Requests
  What waits for someone: a branch's changes offered for merging (its id is a number), a change to an
  environment that needs an approval (req_..), and a change to who approves what.
  shadow requests [env]                     what waits, or what waits for one environment
  shadow request [show] <id> [name..] [--all]   what it changes and how it stands: every diff of a small merge
                                            request, an outline of a large one; or the diffs of these names
  shadow approve <id> [--key <security key>]   approve it (on a Hub without a key: with a passkey)
  shadow comment <id> <text> [--about <name>[:<line>]]
  shadow reject <id> [why] | reopen <id>    a rejected one can't land until it is opened again
  shadow request open [<branch>] [<title>] [--into main] [--description ..]   offer the changes of a branch, by
                                            itself of the one you are on
  shadow request revise <n> | merge <n> | close <n>   offer what the branch has now | merge it | take it back
  shadow request ask <n> <what should change> [--about ..]   no agent can merge it until you say it looks good
  shadow request looks-good <n>
  shadow request ls [--state open|merged|closed|all]   the merge requests alone

Environments
  shadow env create <env> --grant Db,Log --route \"GET /hello/:name=hello\" [--strict]
  shadow env create <env> --like dev        the routes and schedules of another, and those of its
                 [--grant +Clock] [--route ..]   grants that the code it serves uses
  shadow env set <env> [--grant +Clock,+Random] [--route ..] [--schedule \"<name>=<when>=<function>\"] [--unschedule <name>]
               [--router <fn>] [--no-router] [--unroute \"GET /path\"]   routes from a router function (fn(): Router),
                                            flattened and checked at each promote | stop using it | drop a --route
               [--request-steps 50000000] [--job-steps 5000000000]   how much a request or a job may compute
                                            before it is stopped: 20 million steps and 1 billion, unless set
  shadow env ls [--on main]                 what each environment serves, and how far that is behind main
  shadow env show <env> [--routes]          one of them; a long list of routes is counted, not printed, without --routes
  shadow env finish <env> <request>         carry out an approved request, as it was asked for
  shadow secret keygen <env> [--force]      make the environment's key pair; the private half stays on its servers
  shadow secret set <env> <name> --for <origin|signing> ..   seal a value to <env>: typed when asked
                                             for it, or from a file (.. < key.pem)
                                             (a strict environment needs an approval for it)
  shadow secret ls <env> | rm <env> <name>   names, where each may go, who set it; never values
  shadow env rm <env> [--force]             delete one (not strict ones; --force if it serves code)
  shadow schedules [<env>]                  when each schedule runs next, and how its last runs went
  shadow jobs [<env>] | jobs retry <env> <n> | jobs drop <env> <n|function>   the job queue (with --data: the app's own store)
  shadow workflows [<env>] | workflows cancel <env> <run>   workflow runs that have not ended: what each waits for
  shadow gc [<env>] [--events 7d] [--files 1d] [--dry-run]   delete old events and files that nothing uses
  shadow check [env] [--from <branch>] | promote [env] [--from <branch>] [--one-way] [--drop-pending <function>]
                 [--notify <urls>]          dev gets the branch you are on, and any other environment main
                 [--grant Clock,Net<https://..>]   grant what this version needs in the same change
  shadow rollback <env> [--to <version>]    serve the version before again, or an earlier one (env show lists them)
  shadow forward <env> [--to <version>]     serve a version again that a rollback left (a promote: checks, approvals)
    (check, promote, rollback, forward: --notify <urls>; --data <bucket or folder> or SHADOW_DATA
    where the server keeps the environment's rows, so the table checks see them)
    (what changes an environment waits for its servers: exit code 1 if one can't go along, and why)
  shadow serve [env] [--port 8080] [--host 0.0.0.0] [--data <bucket or folder>]   (or SHADOW_DATA: keep verified
    versions in the app's own store and keep serving while the Hub is down; health at /.well-known/shadow/health)
               [--keep <bucket or folder>]  (or SHADOW_KEEP) the same, keeping only the versions there: files
                                            and jobs stay on this machine
               [--data-lease]               this server alone writes the --data bucket: it holds a lease there
                                            and answers reads from memory (one machine; others wait for the lease)
               [--tls-cert c.pem --tls-key k.pem]   HTTP/2 over TLS, HTTP/1.1 on the same port
               [--no-background] [--jobs 16]  run no schedules or jobs here | at most N at once (default 16)
               [--request-memory 256]       MiB the code of one request or job may hold (default 256; 0: no limit)
               [--log json]                 the log as one JSON object per line, for what collects logs
               [--db sqlite:app.db]         where typed tables live (or SHADOW_DB; also postgres://..); by default
                                            SQLite in the data folder (<--data folder>/sqlite/<env>.db, else
                                            .shadow/data/<env>/app.db); a --data bucket needs --db. Each new
                                            version's tables migrate there before it is served
               [--client-ip-header fly-client-ip]   the proxy header Request.clientIp trusts (else the socket's peer)
               [--secure-cookies]           keep cookies Secure on plain HTTP from loopback too (behind a local HTTPS proxy)
               [--config name=value ..]     settings Config.get answers (also SHADOW_CONFIG_<name>); needs the Config grant
               [--env-key-file <path>]      the environment's private key, which opens its secrets (also SHADOW_ENV_KEY)
               [--objects <bucket or folder>]   what the Objects effect reads and writes (or SHADOW_OBJECTS)
               [--master-key-file <path>]   the Seal effect's master key when SHADOW_MASTER_KEY is not set (made on first use)
               [--code-store <dir> [--code-store-objects <bucket>] [--machine-id id]]   serve the CodeStore effect
                                            (code stores, as Shadow Hub does) with control state in <dir>
               [--code-store-packs]         offer stores' clients packs: each store becomes
                                            format 2 when it starts (docs/storage.md, Hub pack endpoints)

Approvals and trust
  A command that needs an approval says who can give it and where. For a person at a terminal it opens
  that page, waits, and carries on once it is approved. For an agent or a script it ends there, with
  exit code 3. --wait, or --wait=10m, waits anywhere; --no-wait never does.
  shadow key use <human:you> <key handle>
  shadow trust init                         on a Hub: say who can approve changes, with your passkey
  shadow trust init --human human:you --key <handle> [--key ..] [--threshold N] | --dev
  shadow trust show | pending | sign <id> | add-key <human:name> --key <handle> | revoke <keyId>
  shadow trust env <env> --strict [--approve always|widening] [--writes <table>,..] [--min N]
                  [--irreversible-min N] [--not-initiator] [--rollback anyone|human] | --relaxed
                                            --approve widening asks for changes that let it do more, and with
                                            --writes for every change to the code that writes these tables
  shadow trust branch <branch> [--approvals N] [--always] [--not-initiator] | --off   what a merge into it needs
  shadow trust hub ed25519:<key> | --next | --none
  shadow trust algorithms [--human a,b] [--agent a,b] [--hub a,b] [--retire a] [--distrust a] [--allow a]
                  [--require-post-quantum on|off] [--any]   which signature algorithms count
  shadow agent enroll <agent:name> [--scopes env:staging] [--ttl 30d]

Lints and fixes
  shadow fix <file> [--maybe] [--holes] [--dry-run]
  shadow lint [file] | lint list | lint set <lint|group|all> allow|warn|deny | lint allow <lint> --in <name>
  shadow explain <code|lint>

Agents
  shadow mcp                                MCP server on stdio
  shadow lsp                                language server on stdio (diagnostics, hover, completion, go to definition)

Store
  shadow store verify [<store dir>]         check that every immutable object hashes to its key (packs too)
  shadow store upgrade [<dir>|<bucket>]     keep code in compressed packs (format 2; this build and newer only)
  shadow store repack [<dir>|<bucket>] [--grace 1d]
                                            merge packs and loose code into one pack; delete what was
                                            replaced more than the grace period ago
  shadow store info [<dir>|<bucket>]        format, packs and loose objects
  shadow hash [<file>|-]                    print the sh1 hash of a JSON value

Hub: projects you share, each with its code, environments and requests on its pages
  shadow hub                                who you are, the project this folder uses, your projects
  shadow hub login <address> [--no-browser] [--force] | logout | me | sessions [rm <id>]
  shadow hub project create [[<org>/]<name>] [--no-link]   make a project (named after this folder) and use it
                                            here, with the code and environments the folder has
  shadow hub project ls | project public|private <org>/<project>   who may look at its pages (private: its org)
  shadow clone <org>/<project> [<folder>] [--on <branch>]   get a project: a folder of its own, with the code
                                            as files. The address of its page does too, and then you are
                                            signed in on the way
  shadow hub use <org>/<project> [--bring <branch> | --leave]   use a project in this folder. The folder's own
                                            code goes along when the project has none; when both have code,
                                            --bring makes yours a branch to review and --leave keeps it here
  shadow hub open [<org>/<project>]         its page in your browser
  shadow hub token create [<org>/<project>] <agent:x|runtime:x> [--scopes read,write] [--env dev,staging]
                                            a token for an agent or a server; without a project, this folder's
  shadow hub token ls [<org>/<project>] | token rm [<org>/<project>] <id>
  shadow hub org create|show <name> | member add|rm <org> <handle> [--role ..] | invite <org> | invite ls|rm
  shadow hub registry public|<org>          the libraries `shadow lib` finds in this folder
  shadow hub bucket set|show|rm <org>/<project> [<bucket address>]
  shadow hub server add [<user@host>] [--env prod] [--project <org>/<project>] [--ssh-key <file>] [--name web1] [--port 8080] [--db ..]
                    [--data ..] [--config name=value] [--force]   serve an environment on a machine, over SSH or
                                            with a line to run there. It gets the key of the secrets along
  shadow hub server ls | server rm <name>   the project's servers and what each one runs
  shadow hub server update <user@host>      the newest shadow for a server, over SSH
  shadow hub join <token> --hub <address> [--name web1] [--dir <folder>] [--no-service] [--port 8080] [--db ..]
                  [--data ..] [--config name=value] [--client-ip-header ..] [--env-key-file f]   serve an environment on
                                            this machine, with a token from its page: a service, as root with systemd

Running a Hub: the service in front of a store (shadow store is the old name)
  shadow hub serve [--dir <path>] [--port 7070] [--host 127.0.0.1] [--public-url https://..]
                   [--objects <bucket>] [--no-memory] [--gc-every 1d] [--env-objects prod=<bucket>] [--packs]
                   [--tls-cert f --tls-key f]   HTTP/2 over TLS, HTTP/1.1 on the same port
  shadow hub token [--dir <path>] <principal> --scopes read,write|runtime|admin [--env dev,staging]
  shadow hub check <bucket address>         test a bucket's conditional writes before trusting it
  Shadow Hub (many projects, each at <url>/p/<org>/<project>) is a Shadowlang program, which runs
  shadow serve hub --code-store <dir> [--code-store-objects <bucket>] [--code-store-packs] [--gc-every 1d] [--usage-webhook https://..] [--machine-id id]
  shadow hub project import <org>/<project> --dir <hub store dir> --objects <bucket> --from <old bucket> --from-dir <old dir> --hub-env hub
  Shadow Hub's operator, over its API (docs/hub-api.md), with SHADOW_HUB_OPERATOR_TOKEN or --operator-token-file <f>,
  at --hub-url <https://hub> (or SHADOW_HUB_URL, or the Hub you are signed in to):
  shadow hub operator rotate                a new operator token; every older one stops (with --operator-token-file,
                                            the new one is written back there)
  shadow hub plan <org> <free|pro|unlimited>
  shadow hub invite [<org>] [--org o --role member --days 7 --note ..]   an invite link, into any org or none
  shadow hub token --project <org>/<project> <agent:x|runtime:x> --scopes read,write|runtime [--env live]
  shadow hub project delete <org>/<project> [--yes]   delete a project for good: its store (code, environments,
                                            data, keys) and its tokens; asks you to type its name unless --yes
  shadow hub org delete <org> [--yes]       delete an organization for good, with every project in it and its
                                            private registry (members keep their accounts; its name stays taken)
  (the first operator token is made on the Hub's machine: shadow call hub hub.ops.rotateOperator <now ms> --grant Db,Random)
  shadow hub operator rotate|invite|plan|token .. --hub-env hub   deprecated: the same in the Hub's environment, on its machine
  shadow hub fly --app <name> --bucket tigris://<bucket>/<prefix> [--hub <name>] [--env live] [--region iad] [--org <org>]
                                            write fly.toml and Dockerfiles (images that build shadow from this toolchain's source)
                                            (Shadow Hub keeps its own Fly files)

Common flags: --on <branch> (another than the one you are on), --as <principal>, --json";

/// The part of HELP about one command: its entries with the lines that continue them; for `hub`,
/// what a person does with one (running a Hub is in the full help).
fn help_for(cmd: &str) -> Option<String> {
    match cmd {
        "" | "help" => return Some(START.into()),
        "all" => return Some(format!("{HELP}\n\n{}", libcli::LIB_HELP)),
        "lib" => return Some(libcli::LIB_HELP.into()),
        "hub" => {
            let part = HELP.split("\n\n").find(|p| p.starts_with("Hub: "))?;
            return Some(format!("{part}\n\nTo run a Hub yourself: shadow help all"));
        }
        _ => {}
    }
    let mut out: Vec<&str> = vec![];
    let mut on = false;
    for l in HELP.lines() {
        if let Some(entry) = l.strip_prefix("  shadow ") {
            // One entry may hold several commands: `shadow view <name> | deps <name>`.
            on = entry.split(" | ").filter_map(|c| c.split_whitespace().next()).any(|c| c == cmd || (cmd == "edit" && c == "save"));
        } else if !l.starts_with("   ") {
            on = false;
        }
        if on {
            out.push(l);
        }
    }
    (!out.is_empty()).then(|| out.join("\n"))
}

#[derive(Clone)]
struct Args {
    pos: Vec<String>,
    flags: HashMap<String, Vec<String>>,
    /// Flags that take a value and have none.
    bare: Vec<String>,
    /// `--allow`, `--warn` and `--deny`, in their order.
    lint_flags: Vec<(Level, String)>,
}

impl Args {
    fn flag(&self, k: &str) -> Option<&str> {
        self.all(k).last().map(String::as_str)
    }
    fn on(&self, k: &str) -> bool {
        self.flag(k) == Some("true")
    }
    fn has(&self, k: &str) -> bool {
        !self.all(k).is_empty()
    }
    fn all(&self, k: &str) -> &[String] {
        debug_assert!(self.pos.first().is_none_or(|c| flags::takes(c, k)), "flags.rs doesn't say that `shadow {}` takes --{k}", self.pos[0]);
        self.flags.get(k).map(Vec::as_slice).unwrap_or(&[])
    }
    /// What `--allow a,b` names, where that isn't a lint.
    fn allowed(&self) -> Vec<String> {
        let named = self.lint_flags.iter().filter(|f| f.0 == Level::Allow).flat_map(|f| f.1.split(','));
        named.map(str::trim).filter(|v| !v.is_empty()).map(str::to_string).collect()
    }
}

/// Flags that take no value, so what follows one is an argument of the command.
const SWITCHES: &[&str] = &[
    "json",
    "new",
    "help",
    "wait",
    "no-wait",
    "yes",
    "strict",
    "relaxed",
    "one-way",
    "none",
    "next",
    "dev",
    "no-dev",
    "empty",
    "no-std",
    "no-memory",
    "maybe",
    "holes",
    "list",
    "all",
    "long",
    "routes",
    "any",
    "check",
    "promote",
    "replace",
    "md",
    "with-dependents",
    "no-browser",
    "force",
    "link",
    "no-link",
    "leave",
    "projects",
    "shadowlang",
    "rust",
    "no-background",
    "secure-cookies",
    "data-lease",
    "no-router",
    "no-agents",
    "no-app",
    "dry-run",
    "own-buckets-allow-http",
    "own-buckets-allow-private",
    "code-store-packs",
    "hub-store-packs",
    "packs",
    "systemd",
    "no-service",
    "always",
    "not-initiator",
    "off",
    "require-human",
    "withdraw",
    "print-setup-link",
    "admin-token-file",
];

fn lint_flag(a: &str) -> Option<Level> {
    match a {
        "-A" | "--allow" => Some(Level::Allow),
        "-W" | "--warn" => Some(Level::Warn),
        "-D" | "--deny" => Some(Level::Deny),
        _ => None,
    }
}

fn parse_args(argv: &[String]) -> Args {
    let mut out = Args { pos: vec![], flags: HashMap::new(), bare: vec![], lint_flags: vec![] };
    let mut i = 0;
    while i < argv.len() {
        let a = match argv[i].as_str() {
            "-o" => "--out",
            "-h" => "--help",
            "-V" => "--version",
            a => a,
        };
        let (name, inline) = a.split_once('=').map_or((a, None), |(k, v)| (k, Some(v)));
        if let Some(level) = lint_flag(name) {
            let next = argv.get(i + 1).map(String::as_str).filter(|v| inline.is_none() && !v.starts_with("--"));
            match inline.or(next) {
                Some(v) => out.lint_flags.push((level, v.to_string())),
                None => out.bare.push(level.as_str().into()),
            }
            i += if next.is_some() { 2 } else { 1 };
            continue;
        }
        if a == "--" {
            // What follows are arguments, also those that begin with dashes.
            out.pos.extend(argv[i + 1..].iter().cloned());
            break;
        }
        if let Some(rest) = a.strip_prefix("--") {
            let (k, inline) = match rest.split_once('=') {
                Some((k, v)) => (k.to_string(), Some(v.to_string())),
                None => (rest.to_string(), None),
            };
            let v = match inline {
                Some(v) => v,
                None if !SWITCHES.contains(&k.as_str()) && i + 1 < argv.len() && !argv[i + 1].starts_with("--") => {
                    i += 1;
                    argv[i].clone()
                }
                None => {
                    if !SWITCHES.contains(&k.as_str()) && k != "version" {
                        out.bare.push(k.clone());
                    }
                    "true".into()
                }
            };
            out.flags.entry(k).or_default().push(v);
        } else {
            out.pos.push(a.to_string());
        }
        i += 1;
    }
    out
}

const USAGE: &[(&str, &[&str], usize)] = &[
    ("rename", &["<old>", "<new>"], 2),
    ("delete", &["<name>|<file>.."], 1),
    ("view", &["<name>.."], 1),
    ("deps", &["<name>"], 1),
    ("callers", &["<name>"], 1),
    ("pack", &["<name>"], 1),
    ("run", &["<name>", "[args..]"], 1),
    ("call", &["<env>", "<function>", "[args..]"], 2),
    ("switch", &["[branch]"], 0),
    ("fork", &["[from]", "<new>"], 1),
    ("merge", &["<from>", "[into]"], 1),
    ("pick", &["<change>"], 1),
    ("back-out", &["<change>"], 1),
    ("diff", &["<version>", "<version>"], 2),
    ("request", &["open|ls|show|comment|ask|looks-good|approve|revise|merge|reject|close|reopen", "<id>"], 0),
    ("env", &["ls|create|set|show|rm|finish", "<env>"], 0),
    ("secret", &["keygen|set|ls|rm", "<env>", "[name]"], 2),
    ("check", &["[env]"], 0),
    ("promote", &["[env]"], 0),
    ("rollback", &["<env>"], 1),
    ("forward", &["<env>"], 1),
    ("dev", &["[file].."], 0),
    ("serve", &["[env]"], 0),
    ("schedules", &["[env]"], 0),
    ("jobs", &["[env]|retry|drop"], 0),
    ("workflows", &["[env]|cancel"], 0),
    ("find", &["<query>"], 1),
    ("save", &["[file].."], 0),
    ("pull", &["[file].."], 0),
    ("clone", &["<org>/<project>", "[folder]"], 1),
    ("store", &["serve|token|verify|rehash|upgrade|repack|info"], 1),
    ("hub", &["login|logout|me|sessions|project|use|open|token|org|registry|bucket|server|join|serve|check|operator|plan|invite|fly"], 0),
    ("trust", &["init|show|pending|sign|add-key|revoke|env|branch|hub|algorithms"], 1),
    ("agent", &["enroll", "<principal>"], 2),
    ("key", &["use", "<human:you>", "<key handle>"], 3),
    ("approve", &["<id>"], 1),
    ("comment", &["<id>", "<text>"], 2),
    ("reject", &["<id>", "[why]"], 1),
    ("reopen", &["<id>"], 1),
    ("fix", &["<file>"], 1),
    ("lib", &["ls|add|show|diff|upgrade|remove|test|verify|name|publish|propose|proposed|handover|search"], 0),
    ("lint", &["[file]|list|set|reset|allow"], 0),
];

/// The files that a source names in its `asset name = "path"` declarations. None: it doesn't parse.
fn assets_named(source: &str) -> Option<Vec<String>> {
    let named = |d| match d {
        shadow_lang::surface::Decl::Type { asset: Some(p), .. } if !p.starts_with("sha256:") => Some(p),
        _ => None,
    };
    Some(shadow_lang::parse_program(source).ok()?.into_iter().filter_map(named).collect())
}

/// These files, read relative to the source file (or the current folder, for stdin). One that can't
/// be read is left out, and the edit says which one is missing.
fn asset_files(source: &str, file: &str) -> Vec<(String, Vec<u8>)> {
    let dir = if file == "-" { std::path::PathBuf::from(".") } else { std::path::Path::new(file).parent().map(|p| p.to_path_buf()).unwrap_or_default() };
    let read = |p: String| std::fs::read(dir.join(&p)).ok().map(|bytes| (p, bytes));
    assets_named(source).unwrap_or_default().into_iter().filter_map(read).collect()
}

const OTHER_COMMANDS: &[&str] =
    &["init", "doc", "guide", "edit", "ls", "test", "log", "branches", "changes", "scratch", "mcp", "lsp", "help", "explain", "requests", "gc", "hash"];

fn commands() -> Vec<String> {
    OTHER_COMMANDS.iter().copied().chain(USAGE.iter().map(|u| u.0)).map(str::to_string).collect()
}

fn unknown_command(cmd: &str) -> Box<ShadowError> {
    let help = match close_matches(cmd, &commands()).first() {
        Some(c) => format!("a command with a similar name exists: `shadow {c}`"),
        None => "`shadow help all` lists the commands".into(),
    };
    err_help("usage", format!("unknown command `{cmd}`"), "S0802", &[&help])
}

fn usage_error(cmd: &str, have: usize) -> Box<ShadowError> {
    let (_, args, _) = USAGE.iter().find(|u| u.0 == cmd).expect("a usage line");
    let missing: Vec<String> = args.iter().skip(have).filter(|a| a.starts_with('<') || a.contains('|')).map(|a| format!("`{a}`")).collect();
    let mut e = ShadowError::simple("usage", format!("`shadow {cmd}` needs {}", missing.join(" and ")));
    e.id = Some("S0801".into());
    e.notes.push(format!("usage: shadow {cmd} {}", args.join(" ")));
    e.help.push(Help::msg(format!("`shadow help {cmd}` says what it does")));
    Box::new(e)
}

/// Stack for the thread that runs the CLI and for the runtime's workers, which recurse over code.
/// The main thread the system makes has less: 1 MiB on Windows, which `shadow init` overflows
/// while pinning std.
const MAIN_STACK: usize = nested::STACK;

/// mimalloc instead of the system allocator: about 1.6 times faster on record-heavy programs,
/// keeps a free list per thread so evaluation threads don't contend, and builds on Windows,
/// Linux and macOS alike.
/// It counts what each thread holds, so a server can stop a request that holds too much.
#[global_allocator]
static ALLOC: shadow_runtime::memory::Counting<mimalloc::MiMalloc> = shadow_runtime::memory::Counting(mimalloc::MiMalloc);

unsafe extern "C" {
    /// mimalloc's own: gives back to the system what was freed more than a second ago.
    fn mi_collect(force: bool);
}

/// Give freed memory back to the system, every second. mimalloc keeps it for a second, in case it
/// is needed again, and then gives it back the next time that something is freed: a server that
/// goes quiet after a large request would hold on to all it took.
fn give_memory_back() {
    let watch = || {
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            // SAFETY: any thread may call it at any time, and it takes nothing from anyone.
            unsafe { mi_collect(false) };
        }
    };
    // Without the thread, all works as well: it only takes more memory.
    let _ = std::thread::Builder::new().name("memory".into()).stack_size(128 * 1024).spawn(watch);
}

/// Take memory from Linux in small pages from now on. mimalloc asks for huge ones, of 2 MiB: a
/// program gets much memory sooner that way, but it gets all of one for the first byte in it, and
/// Linux fills the holes up again where a part was given back. Servers held a third more memory
/// with them, and answered no faster once they ran.
#[cfg(target_os = "linux")]
fn take_small_pages() {
    unsafe extern "C" {
        fn prctl(option: std::ffi::c_int, ...) -> std::ffi::c_int;
    }
    const PR_SET_THP_DISABLE: std::ffi::c_int = 41;
    let (yes, unused): (std::ffi::c_ulong, std::ffi::c_ulong) = (1, 0);
    // SAFETY: it only sets a flag of this process. Where Linux doesn't know it, nothing changes.
    unsafe { prctl(PR_SET_THP_DISABLE, yes, unused, unused, unused) };
}

/// Where `shadow` keeps what it can rebuild, shared by every workspace of this user (today the
/// std this toolchain builds): SHADOW_CACHE_DIR, else the platform's user cache folder. None with
/// SHADOW_NO_CACHE=1.
fn user_cache_dir() -> Option<std::path::PathBuf> {
    use workspace::env_var;
    if env_var("SHADOW_NO_CACHE").as_deref() == Some("1") {
        return None;
    }
    if let Some(d) = env_var("SHADOW_CACHE_DIR") {
        return Some(d.into());
    }
    let base: std::path::PathBuf = if cfg!(windows) {
        env_var("LOCALAPPDATA")?.into()
    } else if cfg!(target_os = "macos") {
        std::path::PathBuf::from(env_var("HOME")?).join("Library").join("Caches")
    } else {
        env_var("XDG_CACHE_HOME").map(Into::into).or_else(|| env_var("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))?
    };
    Some(base.join("shadowlang"))
}

/// When the process started, for SHADOW_TIMING=1.
static STARTED: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

fn main() -> ExitCode {
    STARTED.get_or_init(std::time::Instant::now);
    give_memory_back();
    std::thread::Builder::new()
        .name("main".into())
        .stack_size(MAIN_STACK)
        .spawn(cli_main)
        .expect("starting the main thread")
        .join()
        .unwrap_or(ExitCode::FAILURE)
}

/// Leave quietly when the program reading the output went away (`| head`), which is no error.
fn stop_with_the_reader() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |p| {
        if p.payload_as_str().is_some_and(|m| m.starts_with("failed printing to stdout") && m.contains("os error 32")) {
            std::process::exit(0);
        }
        report(p);
    }));
}

fn cli_main() -> ExitCode {
    stop_with_the_reader();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    shadow_libs::set_std_cache_dir(user_cache_dir());
    let json = argv.iter().any(|a| a == "--json");
    let rt = tokio::runtime::Builder::new_multi_thread().thread_stack_size(MAIN_STACK).enable_all().build().expect("a tokio runtime");
    let r = rt.block_on(run_main(&argv));
    if shadow_deploy::timing::on()
        && let Some(t) = STARTED.get()
    {
        eprintln!("timing: shadow {} in all: {} ms since the process started", argv.first().map(String::as_str).unwrap_or(""), t.elapsed().as_millis());
    }
    match r {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            let v = e.to_json();
            let opts = RenderOpts::of(&e, stderr_color());
            if json {
                let mut d = diagnostic_json(&v, &opts);
                if let Some(file) = &e.file {
                    d["file"] = json!(file);
                }
                println!("{}", serde_json::to_string_pretty(&json!({ "error": d })).unwrap_or_default());
            } else if !logs::ended(&parse_args(&argv), &e) {
                eprintln!("{}", render_all(&v, &opts));
            }
            ExitCode::from(1)
        }
    }
}

async fn run_main(argv: &[String]) -> R<u8> {
    match main_inner(argv).await {
        Err(mut e) if e.code == "missing" && workspace_root().exists() => {
            if let Ok(ws) = open_workspace(None, None) {
                if e.text.contains("no environment") {
                    let known = ws.envs.list().await.unwrap_or_default();
                    add_close_matches(&mut e, "environment", &known);
                } else if e.text == format!("no branch named '{}'", ws.branch()) && ws.branch() != "main" {
                    e = switch::is_gone(ws.branch());
                } else if e.text.contains("no branch named") {
                    let known = ws.envs.cb.branches().await.unwrap_or_default();
                    add_close_matches(&mut e, "branch", &known);
                }
            }
            Err(e)
        }
        Err(mut e) if e.code == "rejected" => {
            if let Some(id) = ["request", "trust"].iter().find_map(|k| e.detail.get(*k)) {
                let id = id.as_str().map_or_else(|| id.to_string(), str::to_string);
                e.help.push(Help::msg(format!("a person opens it again with `shadow reopen {id}`")));
            }
            Err(e)
        }
        r => r,
    }
}

fn add_close_matches(e: &mut ShadowError, kind: &str, known: &[String]) {
    let re = if kind == "environment" { regex::Regex::new(r"no environment (\S+)") } else { regex::Regex::new(r"no branch named '([^']+)'") }.expect("a regex");
    let Some(m) = re.captures(&e.text).map(|c| c[1].to_string()) else { return };
    let close = close_matches(&m, known);
    let (one, many) = if kind == "environment" { ("an environment", "environments") } else { ("a branch", "branches") };
    if let Some(c) = close.first() {
        e.help.push(Help::msg(format!("{one} with a similar name exists: `{c}`")));
    } else if !known.is_empty() {
        e.notes.push(format!("{many}: {}", known.join(", ")));
    }
    e.help.push(Help::msg(if kind == "environment" {
        // Like `dev`, where a project starts, or another there is.
        match known.iter().find(|k| *k == DEV_ENV).or(known.first()) {
            Some(other) => format!("create it with `shadow env create {m} --like {other}`"),
            None => format!("create it with `shadow env create {m} --grant Db,Log --route \"GET /path=handler\"`"),
        }
    } else if m == "main" {
        "start it with `shadow init`".into()
    } else {
        format!("`shadow fork {m}` makes it, and `shadow switch {m}` makes it and works on it here")
    }));
}

async fn main_inner(argv: &[String]) -> R<u8> {
    // Signatures, the trust log and records, for the builtins that check them (tests and runs too).
    shadow_deploy::platform::install();
    let a = parse_args(argv);
    let json = a.on("json");
    let cmd = a.pos.first().cloned().unwrap_or_default();
    #[cfg(target_os = "linux")]
    if cmd == "serve" || matches!(cmd.as_str(), "store" | "hub") && a.pos.get(1).is_some_and(|sub| sub == "serve") {
        take_small_pages();
    }
    if cmd == "version" || (cmd != "lib" && a.on("version")) {
        // The Release action says which build of this version it is, such as v0.6.0-pre.7.
        let version = option_env!("SHADOW_RELEASE").and_then(|tag| tag.strip_prefix('v')).unwrap_or(env!("CARGO_PKG_VERSION"));
        println!("shadow {version}");
        return Ok(0);
    }
    // `shadow help hub`, `shadow hub help`, `shadow hub --help`: that command's lines alone.
    let asked = if cmd == "help" { a.pos.get(1).unwrap_or(&cmd) } else { &cmd };
    if cmd.is_empty() || cmd == "help" || a.has("help") || a.pos.get(1).is_some_and(|p| p == "help") {
        let text = help_for(asked).ok_or_else(|| unknown_command(asked))?;
        out(json, &text, flags::listing(asked));
        return Ok(0);
    }
    flags::check(&a)?;
    if cmd == "explain" {
        let Some(code) = a.pos.get(1) else {
            println!("Error codes (shadow explain <code> for the long form):\n\n{}", explain_index());
            return Ok(0);
        };
        let Some(text) = explain(code) else {
            if regex::Regex::new(r"^[a-z_-]+$").expect("a regex").is_match(code) {
                check_lint_name(code)?;
            }
            return Err(err_help("usage", format!("no error code `{code}`"), "S0801", &["`shadow explain` with no code lists them all"]));
        };
        if json {
            println!("{}", serde_json::to_string_pretty(&json!({ "code": code.to_uppercase(), "text": text })).unwrap_or_default());
        } else {
            println!("{text}");
        }
        return Ok(0);
    }
    if cmd == "guide" {
        use shadow_tools::guide::{answer, contents, topics};
        let asked = a.pos[1..].join(" ");
        if asked.is_empty() {
            let titles: Vec<&str> = topics().iter().map(|t| t.title.as_str()).collect();
            out(a.on("json"), &format!("{}\n\nshadow guide <words> prints the topics about them.", contents()), json!(titles));
            return Ok(0);
        }
        let Some((text, v)) = answer(&asked) else {
            return Err(err_help("missing", format!("the guide says nothing about `{asked}`"), "S0504", &["`shadow guide` lists its topics"]));
        };
        out(a.on("json"), &text, v);
        return Ok(0);
    }
    if cmd == "hash" {
        hash(a.pos.get(1).map(String::as_str).unwrap_or("-"))?;
        return Ok(0);
    }
    if cmd == "store" && a.pos.get(1).map(String::as_str) == Some("verify") {
        let dir = a.pos.get(2).map(PathBuf::from).unwrap_or_else(|| workspace_root().join("store"));
        verify(dir).await?;
        return Ok(0);
    }
    if cmd == "store" && matches!(a.pos.get(1).map(String::as_str), Some("upgrade" | "repack" | "info")) {
        return storecli::command(&a, json).await;
    }
    if !commands().contains(&cmd) {
        return Err(unknown_command(&cmd));
    }
    if let Some((_, _, min)) = USAGE.iter().find(|u| u.0 == cmd)
        && a.pos.len() - 1 < *min
    {
        return Err(usage_error(&cmd, a.pos.len() - 1));
    }
    if cmd == "store" && a.pos.get(1).map(String::as_str) == Some("rehash") {
        let mut ws = open_workspace(None, a.flag("as"))?;
        return rehash::rehash_command(&mut ws, &a, a.on("json")).await;
    }
    if cmd == "store" || cmd == "hub" {
        return hubcli::store_command(&a).await;
    }
    if cmd == "clone" {
        return clone::clone_command(&a).await;
    }
    if cmd == "init" {
        let Init { mut ws, new, created_dev } = init_workspace(Some(root_here()), !a.on("no-dev"), !a.on("no-std")).await?;
        let wrote = starter::write(&ws.root, new && !a.on("no-app"), !a.on("no-agents"))?;
        let look = look(&ws);
        let near = std::env::current_dir().is_ok_and(|d| ws.root == d.join(".shadow"));
        let here = if near { "this folder".into() } else { ws.root.display().to_string() };
        let mut text = if new { look.done(&format!("Made a project in {here}")) } else { format!("There is a project in {here} already") };
        if !wrote.is_empty() {
            text += &format!("\n{}", table(&starter::rows(&look, &wrote)));
        }
        if let Some(other) = root_above().filter(|_| new && near) {
            text += &format!("\n{}", look.dim(&format!("  It is separate from the project in {}", folder_of(&other))));
        }
        if new {
            text += &format!("\n\nNext: {}", look.bold("shadow dev"));
        }
        let env = if created_dev { json!(DEV_ENV) } else { Value::Null };
        let v = json!({ "root": ws.root.display().to_string(), "branch": ws.branch(), "identity": ws.identity, "env": env, "files": wrote });
        out(json, &text, v);
        remember_trust_root(&mut ws).await;
        return Ok(0);
    }
    if cmd == "lsp" {
        // An editor should never fail to start because the store is missing: make an empty one and say so.
        let mut notice = None;
        if !workspace_root().exists() {
            let init = init_workspace(None, true, true).await?;
            notice = Some(format!(
                "Created an empty Shadowlang store at {}, with the standard library pinned as std. Load code into it with: shadow save examples/app.shd (with SHADOW_HOME set to that folder), or set shadowlang.home to an existing store.",
                init.ws.root.display()
            ));
        }
        let root = workspace_root();
        if !root.exists() && std::env::var_os("SHADOW_STORE").is_some() {
            let _ = std::fs::create_dir_all(&root);
        }
        if !root.exists() {
            return Err(no_project());
        }
        let Workspace { root, store, hub, envs, identity, .. } = open_workspace(None, a.flag("as"))?;
        shadow_lsp::run_stdio(shadow_lsp::LspWorkspace { root, store, hub, envs, identity }, notice).await.map_err(|e| err("io", e.to_string()))?;
        return Ok(0);
    }
    let root = workspace_root();
    if !root.exists() && std::env::var_os("SHADOW_STORE").is_some() {
        let _ = std::fs::create_dir_all(&root);
    }
    if !root.exists() {
        return Err(no_project());
    }
    if cmd == "call" {
        return call::call_command(&a).await;
    }
    if cmd == "mcp" {
        let ws = open_workspace(None, a.flag("as"))?;
        let mut m = shadow_mcp::Workspace {
            root: ws.root,
            envs: ws.envs,
            identity: ws.identity,
            hub: ws.hub,
            config: ws.config,
            hub_token: Some(hubaccount::hub_token_for),
        };
        shadow_mcp::run_stdio(&mut m).await.map_err(|e| err("io", e.to_string()))?;
        return Ok(0);
    }
    // check, promote, rollback and forward see the environment's rows (and queued jobs) where its server
    // keeps them (--data / SHADOW_DATA, as `shadow serve` takes it), so the table checks count them.
    // gc finds its files there.
    let sees_rows =
        matches!(cmd.as_str(), "check" | "promote" | "rollback" | "forward" | "gc") || (matches!(cmd.as_str(), "edit" | "save") && a.has("promote"));
    let data = || a.flag("data").map(str::to_string).or_else(|| std::env::var("SHADOW_DATA").ok()).filter(|d| !d.is_empty());
    let mut ws = match sees_rows.then(data).flatten() {
        Some(d) => {
            let data_store = shadow_deploy::timing::data_store(open_data_store(&d)?);
            // Code in this workspace's own folder is read from there first (the kept copy is often a bucket).
            let near = workspace::code_is_local(None);
            open_workspace_with(None, a.flag("as"), Data::Named, |code| {
                Ok(Arc::new(shadow_server::KeptStore::new(shadow_deploy::timing::code_store(code), data_store).near(near)))
            })?
        }
        None => open_workspace_with(None, a.flag("as"), Data::Beside, |code| Ok(shadow_deploy::timing::code_store(code)))?,
    };
    // SHADOW_TIMING=1: where the time goes, for any command (start is from the process's start).
    let ph = shadow_deploy::timing::Phases::new(&format!("shadow {cmd}"));
    if shadow_deploy::timing::on()
        && let Some(t) = STARTED.get()
    {
        eprintln!("timing: shadow {cmd} start and open workspace: {} ms", t.elapsed().as_millis());
    }
    switch::recover(&mut ws)?;
    let r = command(&mut ws, &cmd, &a, json).await;
    ph.done("command");
    remember_trust_root(&mut ws).await;
    // The process ends right after this: freeing every definition the codebase loaded, one at a
    // time, only costs time (a twentieth of a `shadow edit` in a large workspace).
    std::mem::forget(ws);
    r
}

pub(crate) fn out(json: bool, human: &str, data: Value) {
    if json {
        println!("{}", serde_json::to_string_pretty(&data).unwrap_or_default());
    } else {
        println!("{human}");
    }
}

fn to_v<T: serde::Serialize + ?Sized>(x: &T) -> Value {
    serde_json::to_value(x).unwrap_or(Value::Null)
}

fn read_source(file: &str) -> R<String> {
    if file == "-" {
        std::io::read_to_string(std::io::stdin()).map_err(|e| err("io", e.to_string()))
    } else {
        std::fs::read_to_string(file).map_err(|e| err("io", format!("could not read {file}: {e}")))
    }
}

fn label(file: &str) -> &str {
    if file == "-" { "<stdin>" } else { file }
}

fn with_source(source: &str, file: &str) -> impl FnOnce(Box<ShadowError>) -> Box<ShadowError> {
    let (s, f) = (source.to_string(), label(file).to_string());
    move |mut e| {
        e.source = Some(s);
        e.file = Some(f);
        e
    }
}

fn lint_config_of(v: Option<&Value>) -> LintConfig {
    v.and_then(|v| serde_json::from_value(v.clone()).ok()).unwrap_or_default()
}

fn merge_lint_config(base: Option<&Value>, flags: &[(Level, String)]) -> R<LintConfig> {
    let base = lint_config_of(base);
    let mut levels = base.levels.unwrap_or_default();
    for (lvl, name) in flags {
        check_lint_name(name)?;
        if name == "all" {
            for (g, _, _) in GROUPS {
                levels.insert(g.to_string(), *lvl);
            }
        } else {
            levels.insert(name.clone(), *lvl);
        }
    }
    Ok(LintConfig { levels: Some(levels), allow: Some(base.allow.unwrap_or_default()) })
}

/// The names of a version: a branch's, an environment's, or one by what it is called.
async fn ns_of(ws: &mut Workspace, version: &str) -> R<NsMap> {
    let (h, _) = ws.envs.version_of(version).await?;
    ws.envs.cb.get_ns(&h).await
}

fn type_tag(t: &Type) -> String {
    match to_v(t).get("t").and_then(Value::as_str) {
        Some("named") | None => "value".into(),
        Some(s) => s.to_string(),
    }
}

fn request_from_arg(a: &str) -> R<shadow_runtime::Value> {
    let t = a.trim();
    let bad =
        || err("usage", format!("a Request argument looks like \"GET /path?x=1\" or {{\"method\":\"POST\",\"path\":\"/x\",\"body\":\"...\"}}, got '{a}'"));
    if t.starts_with('{') {
        let o: Value = serde_json::from_str(t).map_err(|_| bad())?;
        let st = |v: Option<&Value>, what: &str| -> R<String> {
            match v {
                None => Ok(String::new()),
                Some(Value::String(s)) => Ok(s.clone()),
                _ => Err(err("usage", format!("Request {what} must be text"))),
            }
        };
        let mut headers = vec![];
        for (k, v) in o.get("headers").and_then(Value::as_object).into_iter().flatten() {
            headers.push((k.to_lowercase(), st(Some(v), &format!("header {k}"))?));
        }
        let mut params = vec![];
        for (k, v) in o.get("params").and_then(Value::as_object).into_iter().flatten() {
            params.push((k.clone(), st(Some(v), &format!("param {k}"))?));
        }
        let method = st(o.get("method"), "method")?;
        let path = st(o.get("path"), "path")?;
        let body = st(o.get("body"), "body")?;
        return Ok(shadow_runtime::http::make_request(
            if method.is_empty() { "GET" } else { &method },
            if path.is_empty() { "/" } else { &path },
            &body,
            headers,
            params,
        ));
    }
    let re = regex::Regex::new(r"^([A-Za-z]+)\s+(\S+)(?:\s+([\s\S]*))?$").expect("a regex");
    let m = re.captures(t).ok_or_else(bad)?;
    Ok(shadow_runtime::http::make_request(&m[1], &m[2], m.get(3).map_or("", |x| x.as_str()), vec![], vec![]))
}

async fn command(ws: &mut Workspace, cmd: &str, a: &Args, json: bool) -> R<u8> {
    let branch = a.flag("on").unwrap_or_else(|| ws.branch()).to_string();
    let pos = &a.pos;
    let p = |i: usize| pos.get(i).map(String::as_str).unwrap_or("");
    // `shadow lib --allow` names effects and `shadow trust --allow` algorithms, not lints.
    let levels: &[_] = if matches!(cmd, "lib" | "trust") { &[] } else { &a.lint_flags };
    let lints = merge_lint_config(ws.config.get("lints"), levels)?;
    let (color, look) = (stderr_color(), look(ws));
    match cmd {
        "edit" | "save" => {
            let base = match a.flag("base") {
                Some(version) => Some(ws.envs.version_of(version).await?.0),
                None => None,
            };
            // Alone it is for all files of the project. Scripts pipe code into `shadow edit`, though.
            let all = pos.len() == 1 && (cmd == "save" || std::io::stdin().is_terminal());
            let named = if all || pos.len() > 1 { pos[1..].to_vec() } else { vec!["-".into()] };
            let files = saving::to_save(ws, &named, &branch)?;
            let mut branch = branch;
            match &files[..] {
                // What `shadow scratch` wrote says which versions it was changed from.
                [one] if cmd == "save" && one.is_scratch() => {
                    let saved = save_scratch(ws, a, &one.file, &one.text, lints).await?;
                    out(json, &saved.said, saved.data);
                    if !saved.done {
                        return Ok(1);
                    }
                    branch = saved.branch;
                }
                _ => {
                    let (author, intent) = (ws.identity.clone(), a.flag("intent").unwrap_or_default());
                    let done = match &files[..] {
                        // Nothing says what it was changed from.
                        [one] if one.file == "-" => {
                            let (source, lints, assets) = (Some(one.text.clone()), Some(lints), one.assets.clone());
                            let req = EditRequest { source, author, intent: intent.into(), base, lints, assets, ..Default::default() };
                            let edit = ws.envs.cb.edit(&branch, &req).await.map_err(with_source(&one.text, &one.file))?;
                            saved::Outcome { edit, left: vec![], back: None, replaced: vec![], gone: vec![], away: vec![] }
                        }
                        files => {
                            let replace = saving::replace(a, files)?;
                            let here = ws.branch().to_string();
                            let o = saved::Options { branch: &branch, here: &here, base: base.as_deref(), author: &author, intent, lints, replace, all };
                            saving::save(ws, files, &o).await?
                        }
                    };
                    let r = &done.edit;
                    let texts: Vec<(String, String)> = files.iter().map(|f| (f.label().into(), f.text.clone())).collect();
                    let first = &texts[0];
                    let ro = RenderOpts { source: Some(&first.1), file: Some(&first.0), files: &texts, color: false };
                    let mut data = to_v(r);
                    data["warnings"] = r.warnings.iter().map(|w| diagnostic_json(w, &ro)).collect();
                    saving::add_json(&mut data, &files, &done);
                    let labels: Vec<String> = texts.iter().map(|(label, _)| label.clone()).collect();
                    let what = if all && files.len() > 1 { "your files".into() } else { look.names(&labels, branch.len() + 20) };
                    let said = format_edit(&mut ws.envs.cb, &look, &branch, &what, r).await?;
                    out(json, &std::iter::once(said).chain(saving::beside_it(&look, &branch, &files, &done)).collect::<Vec<_>>().join("\n"), data);
                    if !json {
                        saving::warnings(&files, &r.warnings, color).iter().for_each(|w| eprintln!("\n{w}"));
                    }
                }
            }
            if a.has("promote") {
                // `--promote` alone is for dev, `--promote=prod` for another.
                let env = a.flag("promote").filter(|e| *e != "true").unwrap_or(DEV_ENV);
                let mut flags = a.flags.clone();
                flags.remove("promote");
                flags.insert("on".into(), vec![branch]);
                let promote = Args { pos: vec!["promote".into(), env.into()], flags, bare: vec![], lint_flags: a.lint_flags.clone() };
                return Box::pin(command(ws, "promote", &promote, json)).await;
            }
            Ok(0)
        }
        "pull" => saving::pull(ws, a, json, &branch, &look).await,
        "fix" => fix_command(ws, a, json, &branch, lints).await,
        "lint" => lint_command(ws, a, json, &branch, lints).await,
        "rename" => {
            let req = EditRequest {
                renames: vec![(p(1).into(), p(2).into())],
                author: ws.identity.clone(),
                intent: a.flag("intent").unwrap_or_default().to_string(),
                ..Default::default()
            };
            let r = ws.envs.cb.edit(&branch, &req).await?;
            out(json, &format_edit(&mut ws.envs.cb, &look, &branch, "this", &r).await?, to_v(&r));
            Ok(0)
        }
        "delete" => {
            let these = saving::to_delete(ws, &pos[1..], &branch).await?;
            let intent = a.flag("intent").unwrap_or_default().to_string();
            let r = ws.envs.cb.edit(&branch, &EditRequest { author: ws.identity.clone(), intent, ..these }).await?;
            let said = match r.noop {
                true => format!("{branch} has nothing of {} any more", look.names(&pos[1..], branch.len() + 30)),
                false => format_edit(&mut ws.envs.cb, &look, &branch, "this", &r).await?,
            };
            out(json, &said, to_v(&r));
            Ok(0)
        }
        "ls" => {
            let ns = ns_of(ws, &branch).await?;
            let all = ws.envs.cb.ls(&ns).await?;
            let aliases: Vec<String> = all.iter().filter(|r| r.kind == "lib").map(|r| format!("{}.", r.name)).collect();
            let naming = ws.envs.cb.naming(&ns);
            let mut rows = vec![];
            for r in all.into_iter().filter(|r| a.on("all") || !aliases.iter().any(|lib| r.name.starts_with(lib))) {
                let is = Navigator::sig_of(&ws.envs.cb, &naming, &ws.envs.cb.def(&r.hash), &r.name);
                rows.push((r, is));
            }
            let wanted = p(1).to_lowercase();
            rows.retain(|(r, is)| format!("{} : {is}", r.name).to_lowercase().contains(&wanted));
            let text = if rows.is_empty() && !wanted.is_empty() {
                format!("no name or type has `{}`", p(1))
            } else if rows.len() > LONG_LIST && wanted.is_empty() && !a.on("long") {
                names_only(&look, &rows.iter().map(|(r, is)| (&*r.kind, &*r.name, &**is)).collect::<Vec<_>>())
            } else {
                let row = |(r, is): &(Listed, String)| Row { name: r.name.clone(), hash: Some(r.hash.clone()), is: is.clone(), note: String::new() };
                listing(&look, &rows.iter().map(row).collect::<Vec<_>>(), a.on("long"))
            };
            let rows: Vec<Listed> = rows.into_iter().map(|(r, _)| r).collect();
            out(json, &text, to_v(&rows));
            Ok(0)
        }
        "view" => {
            let ns = ns_of(ws, &branch).await?;
            let map = ws.envs.cb.doc_map(&branch).await?;
            let mut texts = vec![];
            for n in &pos[1..] {
                texts.push(ws.envs.cb.view_with_docs(&ns, &map, n).await?);
            }
            out(json, &texts.join("\n\n"), json!(texts));
            Ok(0)
        }
        "deps" | "callers" => {
            let ns = ns_of(ws, &branch).await?;
            let (r, none) = match cmd {
                "deps" => (ws.envs.cb.deps(&ns, p(1)).await?, format!("{} uses no other definition", p(1))),
                _ => (ws.envs.cb.callers(&ns, p(1)).await?, format!("nothing uses {}", p(1))),
            };
            let text = if r.is_empty() { none } else { r.join("\n") };
            out(json, &text, json!(r));
            Ok(0)
        }
        "pack" => {
            let ns = ns_of(ws, &branch).await?;
            let budget = a.flag("budget").and_then(|b| b.parse().ok()).unwrap_or(6000);
            let text = ws.envs.cb.context_pack(&ns, p(1), budget).await?;
            out(json, &text, json!({ "text": text }));
            Ok(0)
        }
        "run" => run_command(ws, a, json, &branch).await,
        "test" => {
            let ns = ns_of(ws, &branch).await?;
            let docs = ws.envs.cb.doc_map(&branch).await?;
            let tested = ws.envs.test(&ns, &docs, &pos[1..]).await?;
            out(json, &tested.text(&look), to_v(&tested.all()));
            Ok(if tested.passes() { 0 } else { 1 })
        }
        "log" => standing::log(ws, pos.get(1).unwrap_or(&branch), limit(a), json).await,
        "switch" if pos.len() > 1 => switch::command(ws, a, json, &look).await,
        "switch" if a.on("new") => Err(err_help("usage", "name the new branch", "S0801", &["`shadow switch --new feat/new-cart`"])),
        "switch" | "branches" => standing::branches(ws, a.flag("on"), json).await,
        "fork" => {
            let (from, new) = if pos.len() > 2 { (p(1), p(2)) } else { (&*branch, p(1)) };
            switch::check_name(new)?;
            let ptr = ws.envs.cb.fork(from, new).await?;
            // The files are to the new branch what they are to the one that it comes from.
            saving::notes(ws).renew(new, Some(from));
            let made = look.done(&format!("Made {new} from {from}, at {}", look.version(&ptr.ns)));
            out(json, &format!("{made}\n  {}", look.dim(&format!("shadow switch {new} works on it here, --on {new} from any branch"))), to_v(&ptr));
            Ok(0)
        }
        "merge" | "pick" | "back-out" => {
            let who = ws.identity.clone();
            let (r, target, what) = match cmd {
                "merge" => {
                    // Into the branch that the folder is on, unless it is that one.
                    let into = pos.get(2).map(String::as_str).unwrap_or(if p(1) == branch { "main" } else { &branch });
                    (ws.envs.cb.merge(p(1), into, &who).await?, into.to_string(), p(1))
                }
                "pick" => {
                    let into = a.flag("into").unwrap_or(&branch).to_string();
                    let change = ws.envs.change_meant(p(1)).await?;
                    (ws.envs.cb.pick(&change, &into, &who).await?, into, "that change")
                }
                _ => {
                    let change = ws.envs.change_meant(p(1)).await?;
                    (ws.envs.cb.back_out(&change, &branch, a.on("with-dependents"), &who).await?, branch.clone(), "that")
                }
            };
            let held = ws.envs.cb.held(&target).await?;
            let mut text = format_edit(&mut ws.envs.cb, &look, &target, what, &r).await?;
            if !held.is_empty() {
                text.push_str("\n\n");
                text.push_str(&format_held(&mut ws.envs.cb, &look, &held).await?);
            }
            if !r.noop {
                text.push_str(&switch::next(ws, &look, if cmd == "merge" { p(1) } else { "" }, &target));
            }
            let mut v = to_v(&r);
            if let Some(o) = v.as_object_mut() {
                o.insert("held".into(), to_v(&held));
            }
            out(json, &text, v);
            Ok(0)
        }
        "changes" => {
            let list = ws.envs.cb.changes(pos.get(1).unwrap_or(&branch), limit(a)).await?;
            let text = format_changes(&mut ws.envs.cb, &look, &list).await?;
            out(json, &text, to_v(&list));
            Ok(0)
        }
        "diff" => diff_command(ws, &look, p(1), p(2), json).await,
        "env" => env_command(ws, a, json).await,
        "secret" => secret_command(ws, a, json).await,
        "check" | "promote" | "forward" => {
            let env = pos.get(1).map(String::as_str).unwrap_or(DEV_ENV).to_string();
            let from = match cmd {
                "forward" => ws.envs.forward_version(&env, a.flag("to")).await?,
                _ if env == DEV_ENV || a.has("from") || a.has("on") => a.flag("from").unwrap_or(&branch).to_string(),
                // Any other gets main, whatever somebody works on.
                _ => {
                    if branch != "main" {
                        eprintln!("{}", term::aside().dim(&format!("{env} gets main. For {branch} instead: --from {branch}")));
                    }
                    "main".into()
                }
            };
            let (ns_hash, held) = ws.envs.version_of(&from).await?;
            if a.has("approve-as") {
                return Err(err(
                    "usage",
                    "--approve-as is gone: a name is not a human. Promote without it; on a strict environment you get a pending request, which a person approves with a security key (shadow approve <id>) or a passkey on the approval page.",
                ));
            }
            let list =
                |k: &str| -> Vec<String> { a.all(k).iter().flat_map(|s| s.split(',')).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect() };
            let drop_pending = list("drop-pending");
            // They only ever add to what the environment grants, so a + before one says the same.
            let grant = list("grant").iter().map(|g| g.trim_start_matches('+').to_string()).collect();
            let opts = PromoteOptions { one_way: a.has("one-way"), drop_pending: drop_pending.clone(), grant, held, ..Default::default() };
            if cmd == "check" {
                let (evidence, text) = ws.envs.checks(&look, &env, &ns_hash, &opts).await?;
                out(json, &text, to_v(&evidence));
                return Ok(if evidence.blocked.is_empty() { 0 } else { 1 });
            }
            let who = ws.identity.clone();
            let since = iso_now();
            let mut asked = false;
            let promoted = match ws.envs.promote(&env, &ns_hash, &who, opts.clone()).await {
                Err(e) if e.code == "pending" => {
                    let again = async |ws: &mut Workspace, _: &str| Ok(ws.envs.promote(&env, &ns_hash, &who, opts.clone()).await?.record);
                    // Only this command drops the jobs that it may lose.
                    let later = (!drop_pending.is_empty()).then_some(RUN_AGAIN);
                    match approve::change(ws, a, json, &e, later, again).await? {
                        Change::Done(record) => {
                            asked = true;
                            approve::promoted(ws, *record).await
                        }
                        Change::Waits(code) => return Ok(code),
                    }
                }
                r => r,
            };
            match promoted {
                Ok(r) => {
                    let notified = notify_servers(a.flag("notify")).await;
                    // Jobs the promote was told it may lose: drop them, so none runs against code that is gone.
                    for name in &drop_pending {
                        let what = vec!["jobs".to_string(), "drop".into(), env.clone(), name.clone()];
                        if let Err(e) = background::jobs_command(ws, &what, a.flag("data")).await {
                            eprintln!("warning: dropping queued {name} jobs failed: {}", e.text);
                        }
                    }
                    let data = json!({ "record": to_v(&r.record), "evidence": to_v(&r.evidence), "evidenceHash": r.evidence_hash });
                    let text = if json { String::new() } else { ws.envs.did(&look, &r, asked).await + &notified };
                    let done = Done { record: &r.record, got: r.changed().then_some(&r.evidence), since: &since };
                    Ok(servers::tell(ws, json, &text, data, done, servers::RUNS).await)
                }
                Err(e) if e.code == "blocked" => {
                    let evidence = ws.envs.blocked_by(&e).await?;
                    out(json, &brings::blocked(&look, &evidence), json!({ "blocked": true, "evidence": to_v(&evidence) }));
                    Ok(2)
                }
                Err(e) => Err(e),
            }
        }
        "rollback" => {
            let who = ws.identity.clone();
            let since = iso_now();
            let back = match ws.envs.rollback(p(1), a.flag("to"), &who, None).await {
                Err(e) if e.code == "pending" => {
                    let again = async |ws: &mut Workspace, _: &str| ws.envs.rollback(p(1), a.flag("to"), &who, None).await;
                    match approve::change(ws, a, json, &e, None, again).await? {
                        Change::Done(record) => Ok(*record),
                        Change::Waits(code) => return Ok(code),
                    }
                }
                r => r,
            };
            match back {
                Ok(r) => {
                    let notified = notify_servers(a.flag("notify")).await;
                    let evidence = tables::evidence(&*ws.store, &r).await.unwrap_or_default();
                    let ns = r.ns.as_deref().unwrap_or_default();
                    let mut lines = vec![look.done(&format!("{} is back on {}", p(1), look.bold_version(ns)))];
                    if !json && let Some((_, gone)) = ws.envs.way(r.rolled_back.last().map(String::as_str), ns).await {
                        lines.extend(brings::titles(&look, '-', &gone));
                    }
                    if let Some(grants) = evidence.as_ref().and_then(|e| e.grants.as_ref()) {
                        lines.push(look.dim(&format!("  no longer granted, as people approved this version without it: {}", grants.removed.join(", "))));
                    }
                    let done = Done { record: &r, got: evidence.as_ref(), since: &since };
                    Ok(servers::tell(ws, json, &(lines.join("\n") + &notified), to_v(&r), done, servers::RUNS).await)
                }
                Err(e) => Err(e),
            }
        }
        "serve" => serve_command(ws, a).await,
        "dev" => dev::command(ws, a, &branch).await,
        "schedules" | "jobs" | "workflows" => {
            let (human, data) = match cmd {
                "schedules" => background::schedules_command(ws, pos, a.flag("data")).await?,
                "jobs" => background::jobs_command(ws, pos, a.flag("data")).await?,
                _ => background::workflows_command(ws, pos, a.flag("data")).await?,
            };
            out(json, &human, data);
            Ok(0)
        }
        "gc" => gc_command(ws, a, json).await,
        "find" => find_command(ws, a, json, &branch).await,
        "doc" => doc_command(ws, a, json, &branch).await,
        "lib" => libcli::lib_command(ws, a, json, &branch).await,
        "scratch" => scratch_command(ws, a, json, &branch).await,
        "requests" => requestcli::list(ws, a, p(1), json).await,
        "approve" => approve_command(ws, a, p(1), json).await,
        verb @ ("comment" | "reject" | "reopen") => {
            let about = requestcli::named(ws, a, p(1)).await?;
            requestcli::say(ws, a, verb, &about, &pos[2.min(pos.len())..].join(" "), json).await
        }
        "request" => request_command(ws, a, json).await,
        "key" => {
            if p(1) != "use" || p(2).is_empty() || p(3).is_empty() {
                return Err(err("usage", "shadow key use <human:you> <key handle, e.g. ~/.ssh/id_ed25519_sk>"));
            }
            let signer = SshKeygenSigner::new(p(2), &expand_home(p(3)).to_string_lossy())?;
            let mut hk = human_keys(ws);
            hk.insert(p(2).into(), json!(p(3)));
            ws.config.insert("humanKeys".into(), Value::Object(hk));
            write_config(&ws.root, &ws.config)?;
            let warn = if signer.pub_key.hardware { "" } else { "\nwarning: this is not a security key, so it will not count as a human" };
            out(
                json,
                &format!("{} signs with {} {} on this machine{warn}", p(2), signer.pub_key.key_type, signer.key_id()),
                json!({ "principal": p(2), "keyId": signer.key_id() }),
            );
            Ok(0)
        }
        "trust" => trust_command(ws, a, json).await,
        "agent" => agent_command(ws, a, json).await,
        _ => Err(err_help("usage", format!("unknown command `{cmd}`"), "S0802", &["`shadow help` lists the commands"])),
    }
}

/// How many changes `log` and `changes` list.
fn limit(a: &Args) -> usize {
    a.flag("limit").and_then(|l| l.parse().ok()).unwrap_or(20)
}

/// The names that differ between two versions: of branches, of environments, or by what they are
/// called.
async fn diff_command(ws: &mut Workspace, look: &Look, from: &str, to: &str, json: bool) -> R<u8> {
    let (x, y) = (ns_of(ws, from).await?, ns_of(ws, to).await?);
    let mut names: Vec<&String> = x.keys().chain(y.keys()).collect::<indexmap::IndexSet<_>>().into_iter().collect();
    names.sort_by(|a, b| shadow_core::hash::utf16_cmp(a, b));
    let (mut rows, mut lines) = (vec![], vec![]);
    for n in names {
        let (sign, hashes) = match (x.get(n), y.get(n)) {
            (a, b) if a == b => continue,
            (None, _) => ('+', String::new()),
            (_, None) => ('-', String::new()),
            (Some(a), Some(b)) => ('~', format!("  {} -> {}", short_hash(a), short_hash(b))),
        };
        rows.push(format!("{sign} {n}{hashes}"));
        lines.push(look.signed(sign, n));
    }
    for op in ws.envs.cb.list_ops(&x, &y).await? {
        rows.push(op.line());
        lines.push(op.line());
    }
    out(json, &if lines.is_empty() { format!("{from} and {to} have the same code") } else { lines.join("\n") }, json!(rows));
    Ok(0)
}

async fn fix_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str, lints: LintConfig) -> R<u8> {
    let file = a.pos.get(1).map(String::as_str).unwrap_or("");
    let source = read_source(file)?;
    let ns = ns_of(ws, branch).await?;
    let r = ws.envs.cb.fix_source(&ns, &source, &FixOptions { maybe: a.on("maybe"), holes: a.on("holes"), lints: Some(lints) }).await?;
    let dry = a.on("dry-run") || file == "-";
    if r.changed && !dry {
        std::fs::write(file, &r.source).map_err(|e| err("io", e.to_string()))?;
    }
    let sev = |d: &Value| d.get("severity").and_then(Value::as_str) == Some("warning");
    let errors: Vec<&Value> = r.remaining.iter().filter(|d| !sev(d)).collect();
    let warns: Vec<&Value> = r.remaining.iter().filter(|d| sev(d)).collect();
    let lf = label(file);
    let n = r.applied.len();
    let mut human = vec![if n > 0 {
        format!("{} {lf}: {n} fix{}", if dry { "would fix" } else { "fixed" }, if n == 1 { "" } else { "es" })
    } else {
        format!("nothing to fix automatically in {lf}")
    }];
    for x in &r.applied {
        human.push(format!(
            "  {lf}:{}  {}{}{}{}",
            x.line.map(|l| l.to_string()).unwrap_or_else(|| "?".into()),
            x.id.as_ref().map(|i| format!("[{i}] ")).unwrap_or_default(),
            x.message,
            x.def.as_ref().map(|d| format!(" (in {d})")).unwrap_or_default(),
            if x.applicability == "machine" { String::new() } else { format!("  ({})", x.applicability) }
        ));
    }
    if dry && r.changed && file != "-" {
        human.push(String::new());
        human.push(line_diff(&source, &r.source, file));
    }
    if dry && file == "-" {
        human.push(String::new());
        human.push(r.source.clone());
    }
    human.push(String::new());
    let (ne, nw) = (errors.len(), warns.len());
    human.push(if ne > 0 || nw > 0 {
        format!(
            "left for you: {ne} error{}, {nw} warning{}{}",
            if ne == 1 { "" } else { "s" },
            if nw == 1 { "" } else { "s" },
            if r.checks { "; the file checks" } else { "" }
        )
    } else {
        "the file checks with no warnings".into()
    });
    if ne > 0 || nw > 0 {
        let rest: Vec<&Value> = errors.iter().chain(warns.iter()).copied().collect();
        let helps = |d: &Value| d.get("help").and_then(Value::as_array).cloned().unwrap_or_default();
        let manual = rest
            .iter()
            .filter(|d| {
                helps(d).iter().any(|h| {
                    h.get("edits").and_then(Value::as_array).is_some_and(|e| !e.is_empty()) && h.get("applicability").and_then(Value::as_str) != Some("machine")
                })
            })
            .count();
        if manual > 0 {
            let holes = rest.iter().any(|d| helps(d).iter().any(|h| h.get("applicability").and_then(Value::as_str) == Some("placeholder")));
            human.push(format!(
                "  {manual} of them have a suggested edit that needs a look: `shadow fix {lf} --maybe{}` applies it, or `shadow lint {lf}` shows it",
                if holes { " --holes" } else { "" }
            ));
        } else {
            human.push(format!("  `shadow lint {lf}` shows them"));
        }
    }
    let ro = RenderOpts { source: Some(&r.source), file: Some(lf), ..Default::default() };
    let mut data = json!({
        "file": lf, "changed": r.changed, "written": r.changed && !dry, "checks": r.checks, "applied": to_v(&r.applied),
        "remaining": r.remaining.iter().map(|d| diagnostic_json(d, &ro)).collect::<Vec<_>>(),
    });
    if dry {
        data["source"] = json!(r.source);
    }
    out(json, &human.join("\n"), data);
    Ok(if errors.is_empty() { 0 } else { 1 })
}

async fn lint_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str, lints: LintConfig) -> R<u8> {
    let sub = a.pos.get(1).map(String::as_str);
    match sub {
        Some("list") => {
            let t = lint_table(&lints);
            out(json, &t, json!({ "lints": t, "config": to_v(&lints) }));
            Ok(0)
        }
        Some(s @ ("set" | "reset")) => {
            let name = a.pos.get(2).map(String::as_str);
            let level = a.pos.get(3).map(String::as_str);
            let lv: Option<Level> = level.and_then(|l| serde_json::from_value(json!(l)).ok());
            let Some(name) = name.filter(|_| s == "reset" || lv.is_some()) else {
                let mut e = ShadowError::simple(
                    "usage",
                    if s == "set" { "`shadow lint set` needs a lint or group and a level" } else { "`shadow lint reset` needs a lint or group" },
                );
                e.id = Some("S0801".into());
                e.notes = vec!["usage: shadow lint set <lint|group|all> allow|warn|deny".into(), "usage: shadow lint reset <lint|group|all>".into()];
                return Err(Box::new(e));
            };
            check_lint_name(name)?;
            let cur = lint_config_of(ws.config.get("lints"));
            let mut levels = cur.levels.unwrap_or_default();
            let keys: Vec<String> = if name == "all" { GROUPS.iter().map(|g| g.0.to_string()).collect() } else { vec![name.to_string()] };
            for k in keys {
                match lv {
                    Some(l) if s == "set" => {
                        levels.insert(k, l);
                    }
                    _ => {
                        levels.remove(&k);
                    }
                }
            }
            let cfg = LintConfig { levels: Some(levels), allow: Some(cur.allow.unwrap_or_default()) };
            ws.config.insert("lints".into(), to_v(&cfg));
            write_config(&ws.root, &ws.config)?;
            let human =
                if s == "set" { format!("{name} set to {} in this workspace", level.unwrap_or("")) } else { format!("{name} back to its default level") };
            out(json, &human, to_v(&cfg));
            Ok(0)
        }
        Some("allow") => {
            let lint = a.pos.get(2).map(String::as_str);
            let (Some(lint), Some(def)) = (lint, a.flag("in")) else {
                let mut e = ShadowError::simple("usage", "`shadow lint allow` needs a lint and `--in <name>`");
                e.id = Some("S0801".into());
                e.notes = vec!["usage: shadow lint allow <lint> --in <name> [--reason \"..\"]".into()];
                return Err(Box::new(e));
            };
            check_lint_name(lint)?;
            let cur = lint_config_of(ws.config.get("lints"));
            let mut allow: Vec<_> = cur.allow.unwrap_or_default().into_iter().filter(|x| !(x.lint == lint && x.def == def)).collect();
            allow.push(shadow_lang::lint::AllowEntry { lint: lint.into(), def: def.into(), reason: a.flag("reason").map(str::to_string) });
            let cfg = LintConfig { levels: Some(cur.levels.unwrap_or_default()), allow: Some(allow) };
            ws.config.insert("lints".into(), to_v(&cfg));
            write_config(&ws.root, &ws.config)?;
            out(json, &format!("{lint} allowed in {def}{}", a.flag("reason").map(|r| format!(": {r}")).unwrap_or_default()), to_v(&cfg));
            Ok(0)
        }
        Some(file) if file != "-" => {
            let source = read_source(file)?;
            let ns = ns_of(ws, branch).await?;
            let req =
                EditRequest { source: Some(source.clone()), author: ws.identity.clone(), intent: "lint".into(), lints: Some(lints), ..Default::default() };
            let (warnings, denied): (Vec<Value>, Vec<Value>) = match ws.envs.cb.compute_edit(&ns, &req).await {
                Ok(r) => (r.warnings, vec![]),
                Err(e) if e.detail.get("lintDenied").and_then(Value::as_bool).unwrap_or(false) => {
                    let list = |k: &str| e.detail.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
                    (list("warnings"), list("errors"))
                }
                Err(e) => return Err(with_source(&source, file)(e)),
            };
            let ro = RenderOpts { source: Some(&source), file: Some(file), color: stdout_color(), ..Default::default() };
            let tail = regex::Regex::new(r"\n\nFor more information[\s\S]*$").expect("a regex");
            let mut text: Vec<String> = denied.iter().map(|d| tail.replace(&render_all(d, &ro), "").to_string()).collect();
            if !warnings.is_empty() {
                text.push(render_warnings(&warnings, &ro, Some(file)));
            }
            if !denied.is_empty() {
                let n = denied.len();
                text.push(format!(
                    "error: {n} lint error{} (set to deny): `shadow save {file}` will refuse this file until {} fixed",
                    if n == 1 { "" } else { "s" },
                    if n == 1 { "it is" } else { "they are" }
                ));
            }
            let plain = RenderOpts { color: false, ..ro.clone() };
            out(
                json,
                &if text.is_empty() { format!("{file}: no warnings") } else { text.join("\n\n") },
                json!({
                    "errors": denied.iter().map(|d| diagnostic_json(d, &plain)).collect::<Vec<_>>(),
                    "warnings": warnings.iter().map(|w| diagnostic_json(w, &plain)).collect::<Vec<_>>(),
                }),
            );
            Ok(if denied.is_empty() { 0 } else { 1 })
        }
        _ => {
            let ns = ns_of(ws, branch).await?;
            let r = ws.envs.cb.lint_namespace(&ns, &lints).await?;
            let ro = RenderOpts::default();
            let all: Vec<String> = r.denied.iter().chain(r.warnings.iter()).map(|w| render_all(w, &ro)).collect();
            let (nd, nw) = (r.denied.len(), r.warnings.len());
            let human = if all.is_empty() {
                format!("{branch}: no warnings")
            } else {
                let mut parts = all;
                parts.push(format!(
                    "{branch}: {nd} error{}, {nw} warning{}. `shadow scratch <name>` pulls a definition into a file; `shadow fix` on that file applies the safe fixes.",
                    if nd == 1 { "" } else { "s" },
                    if nw == 1 { "" } else { "s" }
                ));
                parts.join("\n\n")
            };
            out(json, &human, json!({ "warnings": r.warnings, "errors": r.denied }));
            Ok(if nd == 0 { 0 } else { 1 })
        }
    }
}

/// The values of a function's arguments from the command line (`shadow run`, `shadow call`): a
/// Text as written, a Request as `request_from_arg` reads it, a Json parsed as JSON, anything else
/// JSON in the runtime's form.
pub(crate) fn args_of(name: &str, params: &[Type], raw: &[String]) -> R<Vec<shadow_runtime::Value>> {
    if raw.len() != params.len() {
        return Err(err("usage", format!("{name} takes {}, got {}", count(params.len(), "argument"), raw.len())));
    }
    let mut args = vec![];
    for (i, (r, t)) in raw.iter().zip(params).enumerate() {
        let bad = || err("usage", format!("argument {} of {name} should be a {}, got '{r}'", i + 1, type_tag(t)));
        args.push(match t {
            Type::Text => shadow_runtime::Value::text(r),
            Type::Request => request_from_arg(r)?,
            Type::Json => shadow_runtime::Value::json(serde_json::from_str(r).map_err(|_| bad())?),
            _ => {
                let j: Value = serde_json::from_str(r).map_err(|_| bad())?;
                shadow_runtime::from_json(&j).map_err(|e| err("usage", e))?
            }
        });
    }
    Ok(args)
}

async fn run_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    let ns = ns_of(ws, branch).await?;
    let (name, hash) = ws.envs.cb.lookup(&ns, &a.pos[1]).await?;
    let def = ws.envs.cb.get_def(&hash).await?;
    let Def::Fn(td) = &*def else {
        let kind = match &*def {
            Def::Test(_) => "test",
            Def::Type(_) => "type",
            Def::Table(_) => "table",
            Def::Lib(_) => "lib",
            Def::Fn(_) => "fn",
        };
        return Err(err("usage", format!("{name} is a {kind}, not a function")));
    };
    let params: Vec<Type> = match &td.sig {
        Type::Fn { params, .. } => params.clone(),
        _ => vec![],
    };
    let args = args_of(&name, &params, &a.pos[2..])?;
    let fuel = Some(shadow_runtime::eval::fuel_by_hand(&td.sig));
    ws.envs.cb.storage_closure([hash.as_str()]).await?;
    let defs = shadow_runtime::handlers::FrozenDefs::of(&ws.envs.cb);
    let config = shadow_runtime::handlers::config_from(std::env::vars(), a.all("config")).map_err(|e| err("usage", e))?;
    let h = hash.clone();
    let res = tokio::task::spawn_blocking(move || {
        let handler = Arc::new(shadow_runtime::TestHandler::new(Some(defs.clone())).with_config(config));
        let rt = shadow_runtime::Runtime::new(defs, shadow_runtime::RuntimeOptions { handler, granted: None, fuel });
        let v = rt.call(&h, args);
        let events = rt.events();
        let said: Vec<_> = events.iter().filter_map(|e| shadow_runtime::handlers::logged(&e.op, &e.args)).collect();
        let events: Vec<Value> = events
            .iter()
            .map(
                |e| json!({ "op": e.op, "args": e.args.iter().map(shadow_runtime::to_json).collect::<Vec<_>>(), "result": shadow_runtime::to_json(&e.result) }),
            )
            .collect();
        let ran = v.map(|v| {
            let shown = match v.as_str() {
                Some(s) => s.to_string(),
                None => shadow_runtime::show_value(&v),
            };
            (shown, shadow_runtime::to_json(&v), events)
        });
        (said, ran)
    });
    let (said, ran) = res.await.map_err(|e| err("runtime", e.to_string()))?;
    for line in said.iter().filter(|_| !json) {
        eprintln!("{}", logs::by_app(&term::aside(), line));
    }
    let (human, value, events) = match ran {
        Ok(ran) => ran,
        Err(e) => return Err(ws.envs.cb.located(&ns, e, Some(&name)).await),
    };
    if json {
        out(true, "", json!({ "value": value, "effects": events }));
    } else {
        term::value(&human);
    }
    Ok(0)
}

/// `shadow secret keygen|set|ls|rm`. Values are typed at a prompt or read from stdin, sealed here to the
/// environment's public key, and never printed or sent anywhere in the clear. Each change is a
/// signed record; on a strict environment it waits for people to approve it, because a swapped
/// key can do as much harm as swapped code.
async fn secret_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    use shadow_deploy::secrets::{self as sec, SecretRef};
    let sub = a.pos.get(1).map(String::as_str).unwrap_or("");
    let env = a.pos.get(2).cloned().unwrap_or_default();
    if env.is_empty() {
        return Err(err("usage", "shadow secret keygen|set|ls|rm <env> [name]"));
    }
    let (rec, _) = ws.envs.get(&env).await?.ok_or_else(|| err("missing", format!("no environment {env}")))?;
    let who = ws.identity.clone();
    let since = iso_now();
    let key_path = env_key_path(&ws.root, &env);
    adopt_env_key(ws, &rec);
    match sub {
        "keygen" => {
            if sec::env_public_key(&rec).is_some() && !a.on("force") {
                return Err(err(
                    "exists",
                    format!("{env} already has a key (its secrets are sealed to it); --force makes a new one, and every secret must then be set again"),
                ));
            }
            let (private, public) = sec::generate();
            let mut set = serde_json::Map::new();
            set.insert("secretsKey".into(), json!(format!("{}{public}", sec::KEY_PREFIX)));
            if a.on("force") {
                set.insert("secrets".into(), Value::Null);
            }
            // The private half goes to a file of its own first, so a refused or waiting change
            // leaves the old key in place (see `adopt_env_key`).
            std::fs::create_dir_all(key_path.parent().unwrap()).map_err(|e| err("io", e.to_string()))?;
            let fresh = fresh_key_path(&key_path, &public);
            write_private(&fresh, &private)?;
            match set_secrets(ws, a, json, &env, set).await {
                Ok(Change::Done(r)) => adopt_env_key(ws, &r),
                Ok(Change::Waits(code)) => {
                    if !json {
                        println!("Its private key is in {} until then.", fresh.display());
                    }
                    return Ok(code);
                }
                Err(e) => {
                    let _ = std::fs::remove_file(&fresh);
                    return Err(e);
                }
            }
            let brings = if ws.hub.is_some() { "`shadow hub server add` takes it along" } else { "SHADOW_ENV_KEY or --env-key-file names it to them" };
            out(
                json,
                &format!(
                    "{env}: secrets are sealed to a post-quantum key (X-Wing: X25519 + ML-KEM-768), fingerprint {}\nprivate key: {} ({env}'s servers need it: {brings}. It never goes to the store or a Hub)",
                    sec::key_fingerprint(&public),
                    key_path.display()
                ),
                json!({ "env": env, "publicKey": public, "keyFile": key_path.display().to_string() }),
            );
        }
        "set" => {
            let name = a.pos.get(3).cloned().unwrap_or_default();
            sec::check_name(&name)?;
            let public = sec::env_public_key(&rec).ok_or_else(|| err("missing", format!("{env} has no key yet: shadow secret keygen {env}")))?;
            let mut refs = sec::refs_of(&rec);
            let allowed: Vec<String> = if a.has("for") {
                let mut v = vec![];
                for f in a.all("for").iter().flat_map(|s| s.split(',')).map(str::trim).filter(|s| !s.is_empty()) {
                    v.push(sec::normalize_origin(f)?);
                }
                v
            } else if let Some(r) = refs.get(&name) {
                r.allowed.clone()
            } else {
                return Err(err("usage", format!("say where {name} may go: --for https://api.example.com (an origin), or --for signing")));
            };
            let value = if std::io::stdin().is_terminal() {
                typed::hidden(&name, &format!("shadow secret set {env} {name} --for {} < <file>", allowed.join(",")))?
            } else {
                let mut value = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut value).map_err(|e| err("io", e.to_string()))?;
                value.strip_suffix('\n').map(|v| v.strip_suffix('\r').unwrap_or(v)).unwrap_or(&value).to_string()
            };
            if value.is_empty() {
                return Err(err("usage", "the value is empty (pipe it in: shadow secret set <env> <name> --for .. < file)"));
            }
            let (body, digest) = sec::seal(&public, &env, &name, value.as_bytes())?;
            drop(value);
            ws.store.put_if_absent(&sec::object_key(&env, &digest), &body).await.map_err(|e| err("store", e.to_string()))?;
            let version = if refs.contains_key(&name) { "new value for" } else { "new" };
            refs.insert(name.clone(), SecretRef { hash: digest.clone(), allowed: allowed.clone(), by: who.clone(), at: shadow_deploy::util::now_ms() });
            let mut set = serde_json::Map::new();
            set.insert("secrets".into(), serde_json::to_value(&refs).unwrap_or(Value::Null));
            let r = match set_secrets(ws, a, json, &env, set).await? {
                Change::Done(r) => r,
                Change::Waits(code) => return Ok(code),
            };
            let text = format!("{env}: {version} secret {name} ({}), for {}", short_hash(&digest), allowed.join(", "));
            let data = json!({ "env": env, "name": name, "hash": digest, "for": allowed, "seq": r.seq });
            return Ok(servers::tell(ws, json, &text, data, Done { record: &r, got: None, since: &since }, servers::HAS).await);
        }
        "ls" => {
            let refs = sec::refs_of(&rec);
            let rows: Vec<String> = refs
                .iter()
                .map(|(n, r)| {
                    format!(
                        "{}  {}  for {}  set by {} at {}",
                        pad(n, 20),
                        short_hash(&r.hash),
                        r.allowed.join(", "),
                        handle(&r.by),
                        shadow_deploy::util::iso(r.at)
                    )
                })
                .collect();
            let key = sec::env_public_key(&rec)
                .map(|k| format!("X-Wing key {}", sec::key_fingerprint(&k)))
                .unwrap_or_else(|| "(no key: shadow secret keygen)".into());
            out(
                json,
                &format!("{env}: sealed to {key}\n{}", if rows.is_empty() { "(no secrets)".into() } else { rows.join("\n") }),
                json!({ "env": env, "publicKey": sec::env_public_key(&rec), "secrets": refs }),
            );
        }
        "rm" => {
            let name = a.pos.get(3).cloned().unwrap_or_default();
            let mut refs = sec::refs_of(&rec);
            if refs.shift_remove(&name).is_none() {
                return Err(err("missing", format!("{env} has no secret {name}")));
            }
            let mut set = serde_json::Map::new();
            set.insert("secrets".into(), if refs.is_empty() { Value::Null } else { serde_json::to_value(&refs).unwrap_or(Value::Null) });
            let r = match set_secrets(ws, a, json, &env, set).await? {
                Change::Done(r) => r,
                Change::Waits(code) => return Ok(code),
            };
            let data = json!({ "env": env, "removed": name });
            return Ok(
                servers::tell(ws, json, &format!("{env}: removed secret {name}"), data, Done { record: &r, got: None, since: &since }, servers::HAS).await
            );
        }
        _ => return Err(err("usage", "shadow secret keygen|set|ls|rm <env> [name]")),
    }
    Ok(0)
}

/// Change what an environment says about its secrets.
async fn set_secrets(ws: &mut Workspace, a: &Args, json: bool, env: &str, set: Map<String, Value>) -> R<Change> {
    let who = ws.identity.clone();
    match ws.envs.set_config(env, set, &who, None).await {
        Ok(r) => Ok(Change::Done(Box::new(r))),
        // A secret sealed again is another ciphertext, so this one is finished by its request.
        Err(e) if e.code == "pending" => finish_when_approved(ws, a, json, &e).await,
        Err(e) => Err(e),
    }
}

/// Where this workspace keeps an environment's private key.
fn env_key_path(root: &std::path::Path, env: &str) -> PathBuf {
    root.join("env-keys").join(format!("{env}.key"))
}

/// Where a new private key waits for the environment to name its public half.
fn fresh_key_path(key: &std::path::Path, public: &str) -> PathBuf {
    key.with_extension(format!("key.{}", &shadow_deploy::secrets::key_fingerprint(public)[..12]))
}

/// The environment names the public half of a key that waited here: from now on it is its key.
fn adopt_env_key(ws: &Workspace, r: &EnvRecord) {
    let key = env_key_path(&ws.root, &r.env);
    if let Some(public) = shadow_deploy::secrets::env_public_key(r) {
        let _ = std::fs::rename(fresh_key_path(&key, &public), &key);
    }
}

/// What an environment may do after `--grant`: the effects named there, or with a `+` before each,
/// what it may do now (`has`) and those as well.
fn granted(has: &[String], given: &[&str]) -> R<Vec<String>> {
    let more: Vec<&str> = given.iter().filter_map(|g| g.strip_prefix('+')).collect();
    if more.is_empty() {
        return Ok(given.iter().map(|g| g.to_string()).collect());
    }
    if more.len() < given.len() {
        return Err(err("usage", "--grant takes everything the environment may do, as in Db,Log, or only what to add, as in +Log"));
    }
    let new = more.into_iter().filter(|g| !has.iter().any(|h| h == g)).map(str::to_string);
    Ok(has.iter().cloned().chain(new).collect())
}

/// What an environment is set to serve, in numbers: "3 routes, 1 schedule".
fn to_serve(routes: &shadow_deploy::records::Entries) -> String {
    let schedules = routes.keys().filter(|k| shadow_runtime::schedule::is_schedule_key(k)).count();
    let router = routes.get(shadow_runtime::router::ROUTER);
    let named = routes.len() - schedules - usize::from(router.is_some());
    let mut parts: Vec<String> = router.map(|f| format!("the routes of {f}")).into_iter().collect();
    if named > 0 || router.is_none() {
        parts.push(count(named, "route"));
    }
    if schedules > 0 {
        parts.push(count(schedules, "schedule"));
    }
    parts.join(", ")
}

/// How to give an environment the secrets of the one it is made like: they are sealed to that one.
fn secrets_to_set(env: &str, other: &str, extra: &Map<String, Value>) -> Vec<String> {
    let Some(secrets) = extra.get("secrets").and_then(Value::as_object).filter(|s| !s.is_empty()) else { return vec![] };
    let set = secrets.iter().map(|(name, s)| {
        let to: Vec<&str> = s["for"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        format!("  shadow secret set {env} {name}{}", to.iter().map(|o| format!(" --for {o}")).collect::<String>())
    });
    [format!("{other}'s secrets stay with {other}. For {env}:"), format!("  shadow secret keygen {env}")].into_iter().chain(set).collect()
}

async fn env_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let since = iso_now();
    let sub = a.pos.get(1).map(String::as_str).unwrap_or("");
    let name = a.pos.get(2).cloned().unwrap_or_default();
    let mut routes = shadow_deploy::records::Entries::new();
    for r in a.all("route") {
        let mut it = r.split('=');
        let k = it.next().unwrap_or("").to_string();
        let v = it.next().unwrap_or("").to_string();
        routes.insert(k, v);
    }
    // --schedule "nightly=daily at 03:00 America/New_York=reports.nightly": kept beside the routes.
    let mut scheduled: Vec<String> = vec![];
    for s in a.all("schedule") {
        let parts: Vec<&str> = s.splitn(3, '=').map(str::trim).collect();
        let [sname, when, def] = parts[..] else {
            return Err(err(
                "usage",
                format!("--schedule takes \"<name>=<when>=<function>\", as in --schedule \"nightly=daily at 03:00 UTC=reports.nightly\"; got '{s}'"),
            ));
        };
        let sch = shadow_runtime::schedule::parse(when).map_err(|m| err("config", format!("schedule {sname}: {m}")))?;
        scheduled.push(sname.to_string());
        routes.insert(shadow_runtime::schedule::key_of(sname, &sch), def.to_string());
    }
    let unscheduled: Vec<String> = a.all("unschedule").iter().flat_map(|s| s.split(',')).map(|s| s.trim().to_string()).filter(|s| !s.is_empty()).collect();
    // --router app.router: the environment's routes come from app.router() as well, at each promote.
    let router = shadow_runtime::router::ROUTER;
    if let Some(f) = a.flag("router").map(str::trim) {
        if f.is_empty() || f == "true" {
            return Err(err("usage", "--router takes the name of a router function, as in --router app.router (--no-router stops using one)"));
        }
        routes.insert(router.to_string(), f.to_string());
    }
    // --request-steps 50000000 --job-steps default
    let mut steps = vec![];
    for of in limits::ALL {
        if let Some(says) = a.flag(of.flag()) {
            steps.push((of, limits::asked(of, says)?));
        }
    }
    let grants = a.flags.get("grant").map(|gs| gs.iter().flat_map(|g| g.split(',')).map(str::trim).filter(|s| !s.is_empty()).collect::<Vec<_>>());
    let who = ws.identity.clone();
    match sub {
        "create" => {
            if a.on("strict")
                && ws.envs.rule(&name).await?.is_none()
                && let Err(code) = set_env_rule(ws, &name, a, json, RUN_AGAIN).await?
            {
                return Ok(code);
            }
            // Like another environment, and what is named here on top.
            let mut own_secrets = vec![];
            let mut first = SetConfig::default();
            if let Some(other) = a.flag("like") {
                first = ws.envs.like(other).await?;
                routes = first.routes.take().into_iter().flatten().chain(routes).collect();
                own_secrets = secrets_to_set(&name, other, &ws.envs.get(other).await?.map(|(r, _)| r.config.extra).unwrap_or_default());
            }
            let has = first.grants.unwrap_or_default();
            let grants = grants.map_or(Ok(has.clone()), |g| granted(&has, &g))?;
            let may_take = limits::with(&first.extra, &steps);
            if routes.is_empty() {
                let main = ws.envs.cb.ns_hash_of("main").await?;
                let main = ws.envs.cb.get_ns(&main).await?;
                if let Router::Is(name) = ws.envs.router_in(&main).await? {
                    routes.insert(router.to_string(), name);
                }
            }
            let extra = (!may_take.is_null()).then(|| (limits::KEY.to_string(), may_take)).into_iter().collect();
            let r = ws.envs.create_with(&name, SetConfig { routes: Some(routes), grants: Some(grants), policy: None, extra }, &who).await?;
            let strict = ws.envs.rule(&name).await?.is_some();
            let warn = if !strict && regex::Regex::new(r"^prod(uction)?$").expect("a regex").is_match(&name) {
                format!(
                    "\nnote: anyone who works on this project can change {name}, agents too. To require a person's approval: shadow trust env {name} --strict{}",
                    if ws.hub.is_some() { "" } else { " (needs a Hub)" }
                )
            } else {
                String::new()
            };
            out(
                json,
                &format!(
                    "created {name}{}: grants {{{}}}, {}{}{warn}{}",
                    if strict { " (strict: changes need human approval)" } else { "" },
                    r.config.grants.join(", "),
                    to_serve(&r.config.routes),
                    limits::told(&r.config).map(|limits| format!("\n{limits}")).unwrap_or_default(),
                    own_secrets.iter().map(|l| format!("\n{l}")).collect::<String>()
                ),
                to_v(&r),
            );
        }
        "set" => {
            let (cur, _) = ws.envs.get(&name).await?.ok_or_else(|| err("missing", format!("no environment {name}")))?;
            let new_routes = if a.has("route") || a.has("schedule") || a.has("unschedule") || a.has("router") || a.has("no-router") || a.has("unroute") {
                let mut m = cur.config.routes.clone();
                if a.on("no-router") && m.shift_remove(router).is_none() {
                    return Err(err("missing", format!("{name} has no router")));
                }
                for r in a.all("unroute") {
                    if shadow_runtime::schedule::is_schedule_key(r) || r == router || m.shift_remove(r.trim()).is_none() {
                        return Err(err(
                            "missing",
                            format!(
                                "{name} has no --route {r} (its routes: {})",
                                m.keys().filter(|k| !shadow_runtime::schedule::is_schedule_key(k) && *k != router).cloned().collect::<Vec<_>>().join(", ")
                            ),
                        ));
                    }
                }
                for n in &unscheduled {
                    let before = m.len();
                    m.retain(|k, _| shadow_runtime::schedule::split_key(k).is_none_or(|(sn, _)| sn != n));
                    if m.len() == before {
                        return Err(err("missing", format!("{name} has no schedule named {n}")));
                    }
                }
                // A schedule set again under the same name replaces the old one.
                m.retain(|k, _| shadow_runtime::schedule::split_key(k).is_none_or(|(sn, _)| !scheduled.iter().any(|x| x == sn)));
                m.extend(routes);
                m
            } else {
                cur.config.routes.clone()
            };
            let grants = grants.map_or(Ok(cur.config.grants.clone()), |g| granted(&cur.config.grants, &g))?;
            let extra = if steps.is_empty() { Map::new() } else { Map::from_iter([(limits::KEY.to_string(), limits::with(&cur.config.extra, &steps))]) };
            let change = SetConfig { routes: Some(new_routes), grants: Some(grants), policy: None, extra };
            let r = match ws.envs.reconfigure(&name, change, &who, None).await {
                Ok(r) => r,
                Err(e) if e.code == "pending" => match finish_when_approved(ws, a, json, &e).await? {
                    Change::Done(record) => *record,
                    Change::Waits(code) => return Ok(code),
                },
                Err(e) => return Err(e),
            };
            let st = ws.envs.staged_routes(&r).await?;
            let staged: Vec<String> = st
                .added
                .iter()
                .map(|x| format!("+{x}"))
                .chain(st.changed.iter().map(|x| format!("~{x}")))
                .chain(st.removed.iter().map(|x| format!("-{x}")))
                .collect();
            let strict = ws.envs.rule(&name).await?.is_some();
            let tail = if staged.is_empty() {
                String::new()
            } else {
                format!(
                    "\nstaged route changes (live at the next promote{}): {}",
                    if strict { ", which needs a human's approval" } else { "" },
                    staged.join(", ")
                )
            };
            let done = if r.seq == cur.seq { format!("{name} is like that already") } else { format!("updated {name}") };
            let of = |r: &EnvRecord| r.config.extra.get(limits::KEY).cloned().unwrap_or_default();
            let may_take: String = limits::changes(&of(&cur), &of(&r)).iter().map(|line| format!("\n{line}")).collect();
            let text = format!("{done}: grants {{{}}}{may_take}{tail}", r.config.grants.join(", "));
            if r.seq != cur.seq && staged.is_empty() {
                return Ok(servers::tell(ws, json, &text, to_v(&r), Done { record: &r, got: None, since: &since }, servers::HAS).await);
            }
            out(json, &text, to_v(&r));
        }
        "show" => {
            let (r, _) = ws.envs.get(&name).await?.ok_or_else(|| err("missing", format!("no environment {name}")))?;
            let trust = ws.envs.trust().await?;
            let mut rule = trust.as_ref().and_then(|t| t.rule(&name).cloned());
            if let (Some(rule), Some(ns)) = (rule.as_mut().filter(|r| !r.writes.is_empty()), &r.ns) {
                let ns = ws.envs.cb.get_ns(ns).await?;
                ws.envs.cb.load_ns(&ns).await?;
                let names = TableNames::new(&ws.envs.cb, &ns);
                rule.writes = rule.writes.iter().map(|made| names.called(made)).collect();
            }
            // Which values answer through an impl, as the evidence of the last promote names them.
            let evidence = tables::evidence(&*ws.envs.cb.store, &r).await?;
            let responds = evidence.and_then(|e| e.responds).unwrap_or_default();
            let routed = shadow_deploy::env::routed_of(&mut ws.envs.cb, &r).await?;
            let mut on = vec![];
            if r.ns.is_some() && !json {
                on.extend(standing::of(ws, &name, a.flag("on")).await?);
                on.extend(servers::of(ws, &r).await);
            }
            let revoked = trust.as_ref().zip(r.key_id.as_deref()).and_then(|(t, key)| t.revoked_for(key));
            out(json, &env_show(&look(ws), &name, &r, revoked, on, rule.as_ref(), &routed, &responds, a.on("routes")), to_v(&r));
        }
        "ls" | "" => return standing::environments(ws, a.flag("on"), json).await,
        "finish" => {
            let id = a.pos.get(3).cloned().unwrap_or_default();
            if name.is_empty() || id.is_empty() {
                return Err(err("usage", "shadow env finish <env> <request>"));
            }
            let id = requestcli::newest(ws, About::promotion(&name, &id)).await?.id();
            let kind = ws.envs.pending(&name, &id).await?.map(|r| r.kind).unwrap_or_default();
            let r = match ws.envs.finish(&name, &id, &who, None).await {
                Err(e) if e.code == "pending" => match finish_when_approved(ws, a, json, &e).await? {
                    Change::Done(record) => *record,
                    Change::Waits(code) => return Ok(code),
                },
                r => r?,
            };
            adopt_env_key(ws, &r);
            let look = look(ws);
            let version = look.bold_version(r.ns.as_deref().unwrap_or_default());
            let did = look.done(&match kind.as_str() {
                "promote" => format!("{name} is now {version}"),
                "rollback" => format!("{name} is back on {version}"),
                _ => format!("{name} has the change"),
            });
            let (got, says) = match kind.as_str() {
                "configure" => (None, servers::HAS),
                _ => (tables::evidence(&*ws.store, &r).await.unwrap_or_default(), servers::RUNS),
            };
            return Ok(servers::tell(ws, json, &did, to_v(&r), Done { record: &r, got: got.as_ref(), since: &since }, says).await);
        }
        "rm" | "delete" => {
            if name.is_empty() {
                return Err(usage_error("env", 2));
            }
            let r = ws.envs.remove(&name, &who, a.on("force")).await?;
            let look = look(ws);
            let served = r.ns.as_deref().map(|ns| format!(", which served {}", look.version(ns))).unwrap_or_default();
            let kept = look.dim(&format!("  Its data stays in data/{name}/: an environment made as {name} again starts with it."));
            out(json, &format!("{}\n{kept}", look.done(&format!("Deleted {name}{served}"))), to_v(&r));
        }
        _ => return Err(err("usage", "env create|set|show|ls|rm|finish")),
    }
    Ok(0)
}

/// How many definitions `shadow ls` prints with their hashes and types, and how many of a
/// router's routes `shadow env show` prints, before they are only named or counted: agents read
/// all of it each time.
const LONG_LIST: usize = 60;
const LONG_ROUTES: usize = 20;

#[allow(clippy::too_many_arguments)]
fn env_show(
    look: &Look,
    name: &str,
    r: &EnvRecord,
    revoked: Option<&str>,
    on: Vec<String>,
    rule: Option<&shadow_deploy::EnvRule>,
    routed: &[shadow_deploy::records::Routed],
    responds: &[shadow_deploy::records::Responds],
    all_routes: bool,
) -> String {
    let through = |k: &str| responds.iter().find(|x| x.route == k).map(|x| format!("  answers through {}", x.impls.join(", "))).unwrap_or_default();
    let serves = r.ns.as_deref().map_or("nothing yet".into(), |ns| look.version(ns));
    let mut lines = vec![format!("{}  {serves}  {}", look.bold(name), look.dim(&format!("last changed by {}", look.who(&r.signer))))];
    // It stays what it was, whoever has the key now. So people hear of it.
    lines.extend(revoked.map(|why| format!("  the key of {} was revoked since: {}", look.who(&r.signer), shadow_core::text::line(why))));
    lines.extend(on.iter().map(|on| format!("  {on}")));
    lines.push(match rule {
        Some(ru) => format!("  strict: approve {}, {}, rollback by {}", ru.asks(), shadow_deploy::util::people(ru.min), ru.rollback),
        None => "  relaxed: no human approval needed".into(),
    });
    if let Some(ap) = r.approvals.as_ref().filter(|a| !a.is_empty()) {
        let who: indexmap::IndexSet<&str> = ap.iter().map(|a| handle(&a.principal)).collect();
        lines.push(format!("  approved by {}", who.into_iter().collect::<Vec<_>>().join(", ")));
    }
    lines.push(format!("  grants {{{}}}", r.config.grants.join(", ")));
    lines.extend(limits::told(&r.config).map(|limits| format!("  {limits}")));
    for (k, v) in &r.config.routes {
        let shown = match shadow_runtime::schedule::split_key(k) {
            Some((n, when)) => format!("schedule {n}: {when} -> {v}"),
            None if k == shadow_runtime::router::ROUTER => format!("takes its routes from {v}"),
            None => format!("{k} -> {v}"),
        };
        lines.push(format!("  {shown}{}{}", if r.entries.contains_key(k) { "" } else { "  (staged: live at the next promote)" }, through(k)));
    }
    let from_router = |k: &str| routed.iter().find(|x| x.route == k && r.config.routes.get(shadow_runtime::router::ROUTER) == Some(&x.router));
    let live = r.entries.keys().filter(|k| !r.config.routes.contains_key(*k) && from_router(k).is_some()).count();
    let counted = live > LONG_ROUTES && !all_routes;
    if counted {
        lines.push(format!("  {live} routes from the router: `shadow env show {name} --routes` lists what runs for each"));
    }
    for k in r.entries.keys() {
        if r.config.routes.contains_key(k) || (counted && from_router(k).is_some()) {
            continue;
        }
        match routed.iter().find(|x| x.route == *k) {
            Some(x) => {
                let gone = if r.config.routes.get(shadow_runtime::router::ROUTER) == Some(&x.router) {
                    ""
                } else {
                    "  (staged removal: its router is gone at the next promote)"
                };
                lines.push(format!("  {k}  {}{}{gone}", x.describe(), through(k)));
            }
            None => lines.push(format!("  {k}  (staged removal: gone at the next promote)")),
        }
    }
    // Secrets by name: where each may go and who sealed it, never a value.
    if let Some(pk) = shadow_deploy::secrets::env_public_key(r) {
        lines.push(format!("  secrets sealed to X-Wing key {}", shadow_deploy::secrets::key_fingerprint(&pk)));
    }
    for (n, s) in shadow_deploy::secrets::refs_of(r) {
        lines.push(format!("  secret {n}  for {}  set by {}", s.allowed.join(", "), look.who(&s.by)));
    }
    // The one before first, as `shadow rollback` goes back to that. A version is there again for
    // each change of its routes.
    let before = |h: &String| if Some(h) == r.ns.as_ref() { "its earlier routes".into() } else { look.version(h) };
    let earlier: indexmap::IndexSet<String> = r.history.iter().rev().map(before).collect();
    if !earlier.is_empty() {
        let earlier = look.names(&earlier.into_iter().collect::<Vec<_>>(), 17);
        lines.push(format!("  can go back to {earlier}  {}", look.dim(&format!("(shadow rollback {name})"))));
    }
    let left: Vec<String> = r.rolled_back.iter().rev().map(|h| look.version(h)).collect();
    if !left.is_empty() {
        lines.push(format!("  was rolled back from {}  {}", look.names(&left, 23), look.dim(&format!("(shadow forward {name})"))));
    }
    lines.join("\n")
}

/// `shadow request ..`: what waits for someone (`shadow_deploy::waiting`), by its id. Merge
/// requests (`shadow_deploy::requests`) can be opened, revised and merged as well.
async fn request_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    use shadow_deploy::requests;
    let pos = &a.pos;
    let p = |i: usize| pos.get(i).map(String::as_str).unwrap_or("");
    let after = |i: usize| &pos[i.min(pos.len())..];
    let who = ws.identity.clone();
    let line = shadow_tools::requestview::line;
    match p(1) {
        "" => requestcli::list(ws, a, "", json).await,
        "open" => requestcli::open(ws, a, after(2), json).await,
        "ls" => {
            let state = a.flag("state").unwrap_or("open");
            let list = requests::list(ws.envs.cb.store.as_ref(), (state != "all").then_some(state)).await?;
            let text = if list.is_empty() {
                format!("(no {} requests)", if state == "all" { "" } else { state }).replace("  ", " ")
            } else {
                list.iter().map(line).collect::<Vec<_>>().join("\n")
            };
            out(json, &text, to_v(&list));
            Ok(0)
        }
        "show" => requestcli::show(ws, a, p(2), after(3), a.on("all"), json).await,
        verb @ ("comment" | "ask" | "reject" | "reopen") => {
            let about = requestcli::named(ws, a, p(2)).await?;
            requestcli::say(ws, a, verb, &about, &after(3).join(" "), json).await
        }
        "approve" => approve_command(ws, a, p(2), json).await,
        verb @ ("looks-good" | "revise" | "close" | "merge") => {
            let n = requestcli::merge_request(ws, a, verb, p(2)).await?;
            if verb == "merge" {
                let (r, v) = match requests::land(&mut ws.envs, n, &who).await {
                    Err(e) if e.code == "pending" => {
                        let again = async |ws: &mut Workspace| requests::land(&mut ws.envs, n, &who).await;
                        match approve::merge(ws, a, json, n, e, again).await? {
                            Ok(merged) => merged,
                            Err(code) => return Ok(code),
                        }
                    }
                    merged => merged?,
                };
                out(json, &format!("{}{}", line(&r), switch::next(ws, &look(ws), &r.source, &r.target)), v);
                return Ok(0);
            }
            let cb = &mut ws.envs.cb;
            let r = match verb {
                "looks-good" => requests::looks_good(cb.store.as_ref(), n, &who).await?,
                "revise" => requests::revise(cb, n, &who, None).await?,
                _ => requests::close(cb.store.as_ref(), n, &who).await?,
            };
            out(json, &line(&r), to_v(&r));
            Ok(0)
        }
        id if comments::is_id(id) => requestcli::show(ws, a, id, after(2), a.on("all"), json).await,
        other => Err(err(
            "usage",
            format!("shadow request {other}: expected an id, or open, ls, show, comment, ask, looks-good, approve, revise, merge, reject, close or reopen"),
        )),
    }
}

/// Who approves here: `--by`, the person this workspace acts as, or the one whose key it knows.
fn approver(ws: &Workspace, a: &Args) -> R<String> {
    match a.flag("by") {
        Some(b) => Ok(b.to_string()),
        None if ws.identity.starts_with("human:") => Ok(ws.identity.clone()),
        None => human_keys(ws).keys().next().cloned().ok_or_else(|| err("usage", "say who is approving: --by human:you")),
    }
}

/// `shadow approve <id>`: a merge request, a change to an environment or one to the trust log.
async fn approve_command(ws: &mut Workspace, a: &Args, id: &str, json: bool) -> R<u8> {
    use shadow_deploy::requests;
    let about = requestcli::named(ws, a, id).await?;
    if let About::Request(n) = about {
        let trust = ws.envs.trust().await?.ok_or_else(|| err("usage", "this store has no trust log, so merges need no approval"))?;
        let (r, _) = requests::get(ws.store.as_ref(), n).await?.ok_or_else(|| err("missing", format!("there is no request #{n}")))?;
        if requests::approval_states(&mut ws.envs.cb, Some(&trust), &[r]).await?.iter().all(Option::is_none) {
            return Err(err("usage", format!("request #{n} needs no approval: shadow request merge {n}")));
        }
    }
    let signer = match approver(ws, a) {
        Ok(p) => human_signer(ws, &p, a.flag("key")).await,
        Err(e) => Err(e),
    };
    // Whoever has a security key here signs with it. A passkey is in their browser.
    if signer.is_err() && a.flag("key").is_none() && ws.hub.is_some() {
        return approve::on_the_page(ws, a, json, &about).await;
    }
    // What is approved is always shown, and stays out of what a program reads.
    let show = |text: &str| if json { eprintln!("{text}\n") } else { println!("{text}\n") };
    match about {
        About::Request(n) => {
            let trust = ws.envs.trust().await?.ok_or_else(|| err("trust", "the trust log is gone"))?;
            let v = requests::view(&mut ws.envs.cb, Some(&trust), n).await?;
            show(&requests::review_text(&v));
            let signer = signer?;
            let payload = requests::approval_payload(&v.request, &v.changes);
            let sig = signer.sign(&shadow_deploy::signed_bytes(&payload), shadow_deploy::NS_MERGE)?;
            let ap = shadow_deploy::records::Approval { principal: signer.principal().to_string(), payload, sig: sig.to_value() };
            requests::submit_approval(ws.envs.cb.store.as_ref(), &trust, &ap).await?;
            out(json, &format!("approved #{n} as {}. Merge with: shadow request merge {n}", ap.principal), to_v(&ap));
            Ok(0)
        }
        About::Promotion { env, id } => {
            let review = ws.envs.review(&env, &id).await?;
            show(&format_review(&review));
            if !review.matches {
                return Ok(1);
            }
            let ap = ws.envs.approve(&review, signer?.as_ref(), None).await?;
            let finish = approve::finish_with(&env, &id);
            out(
                json,
                &format!(
                    "approved by {} with key {}, valid until {}. Finish with: {finish}",
                    ap.principal,
                    ap.sig.get("keyId").and_then(Value::as_str).unwrap_or(""),
                    ap.payload.get("expires").and_then(Value::as_str).unwrap_or("")
                ),
                to_v(&ap),
            );
            Ok(0)
        }
        About::Trust(id) => sign_trust_change(ws, a, &id, json).await,
    }
}

async fn agent_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let p = |i: usize| a.pos.get(i).map(String::as_str).unwrap_or("");
    if p(1) != "enroll" || p(2).is_empty() {
        return Err(err("usage", "shadow agent enroll <agent:name> [--scopes env:staging] [--ttl 30d]"));
    }
    let principal = p(2).to_string();
    if !principal.starts_with("agent:") {
        return Err(err("usage", "agent principals look like agent:name"));
    }
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(code),
    };
    let mut agent = ws.envs.keys.ensure(&principal).await?;
    if trust.is_over(&agent.key_id) {
        agent = ws.envs.keys.renew(&principal).await?;
    }
    let scopes: Vec<String> = a.flag("scopes").unwrap_or("").split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_string).collect();
    let ends = shadow_deploy::util::now_ms() + parse_ttl(a.flag("ttl").unwrap_or("30d"))?;
    // Without scopes it isn't limited to some environments. An empty list would leave it none.
    let key = key_for(&agent, "agent", (!scopes.is_empty()).then_some(scopes), Some(shadow_deploy::util::iso(ends)))?;
    let mut op = Map::new();
    op.insert("op".into(), json!("enroll"));
    op.insert("key".into(), to_v(&key));
    let entry = trust.next(op, &ws.identity);
    let others = approvers(ws, a, a.flag("key")).await?;
    let mut signers: Vec<&dyn Sign> = vec![&agent];
    signers.extend(others.iter().map(|s| s.as_ref()));
    let r = sign_and_land(ws.store.as_ref(), &trust, entry, &signers).await?;
    let r = match approve::trust_change(ws, a, json, r, approve::ONCE).await? {
        Ok(r) => r,
        Err(code) => return Ok(code),
    };
    let day = shadow_deploy::util::day(ends);
    out(json, &format!("{principal} is enrolled until {day}. {}\nIts key is in {}/keys.", key.scopes_in_words(), ws.root.display()), to_v(&r));
    Ok(0)
}

/// The database drivers this binary has, by URL scheme.
const DB_DRIVERS: [&shadow_db::DriverModule; 2] = [&shadow_db_sqlite::DRIVER, &shadow_db_postgres::DRIVER];

async fn find_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    use shadow_tools::nav::{Query, parse_query, route_status};
    let query = a.pos[1..].join(" ");
    let look = look(ws);
    let mut nav = Navigator::new(&mut ws.envs);
    if let Query::Route { method, path } = parse_query(&query) {
        let hits = nav.find_route(method.as_deref(), &path, a.flag("env"), branch).await?;
        let rows: Vec<Vec<String>> = hits.iter().map(|h| vec![h.env.clone(), h.route.clone(), h.name.clone(), route_status(h)]).collect();
        let under = width(&rows.iter().map(|r| &r[0]).max_by_key(|env| width(env)).cloned().unwrap_or_default()) + 2;
        let lines = table(&rows);
        let lines = lines.lines().zip(&hits).flat_map(|(line, h)| {
            let uses: Vec<String> = h.reaches.iter().filter(|n| **n != h.name).cloned().collect();
            let uses = (!h.near && !uses.is_empty()).then(|| look.dim(&format!("{}uses {}", " ".repeat(under), look.names(&uses, under + 5))));
            [Some(line.to_string()), uses].into_iter().flatten()
        });
        let text = lines.collect::<Vec<_>>().join("\n");
        out(json, if text.is_empty() { "no route answers that" } else { &text }, Value::Array(hits.iter().map(|h| h.to_json()).collect()));
        return Ok(0);
    }
    let (_, ns) = nav.ns(branch).await?;
    let cb = &nav.envs.cb;
    let hits = match parse_query(&query) {
        Query::Type(t) => Navigator::find_by_type(cb, &ns, &t, 50)?,
        Query::Effect(e) => Navigator::find_by_effect(cb, &ns, &e)?,
        Query::Name(n) => Navigator::find_by_name(cb, &ns, &n, 50),
        Query::Route { .. } => unreachable!(),
    };
    let row =
        |h: &Hit| Row { name: h.name.clone(), hash: h.hash.clone(), is: h.sig.clone(), note: h.why.clone().filter(|why| why != "exact").unwrap_or_default() };
    let text = listing(&look, &hits.iter().map(row).collect::<Vec<_>>(), true);
    out(json, if text.is_empty() { "nothing found" } else { &text }, Value::Array(hits.iter().map(|h| h.to_json()).collect()));
    Ok(0)
}

async fn doc_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    use shadow_tools::docview::{check_docs, doc_view};
    let ns = ns_of(ws, branch).await?;
    let map = ws.envs.cb.doc_map(branch).await?;
    if a.on("check") {
        let problems = check_docs(&mut ws.envs.cb, &ns, &map).await?;
        let text = if problems.is_empty() {
            match map.names.len() + map.pages.len() + map.guides.len() + usize::from(map.readme.is_some()) {
                0 => "no docs yet".into(),
                1 => "1 doc, up to date".into(),
                n => format!("{n} docs, all up to date"),
            }
        } else {
            problems.iter().map(|p| format!("{} {}", if p.kind == "stale" { "~" } else { "!" }, p.message)).collect::<Vec<_>>().join("\n")
        };
        out(json, &text, to_v(&problems));
        return Ok(if problems.is_empty() { 0 } else { 1 });
    }
    if let Some(env) = a.flag("openapi") {
        let title = a.flag("title").unwrap_or("API");
        let doc = shadow_tools::appdocs::openapi(&mut ws.envs, env, &map, title).await?;
        println!("{}", serde_json::to_string_pretty(&doc).unwrap_or_default());
        return Ok(0);
    }
    if let Some(env) = a.flag("app") {
        // What an environment serves: its routes, schedules and tables.
        let app = shadow_tools::appdocs::app_docs(&mut ws.envs, env, &map).await?;
        let mut lines = vec![format!("{env} #{} serves {}", app.seq, term::version(&app.ns))];
        if !app.routes.is_empty() {
            lines.push(String::new());
            for r in &app.routes {
                let answers: Vec<String> = r.answers.iter().map(|x| if x.status == 0 { x.kind.clone() } else { x.status.to_string() }).collect();
                lines.push(format!(
                    "{} {}  -> {}  [{}]{}",
                    r.method,
                    r.path,
                    r.handler,
                    answers.join(" "),
                    if r.effects.is_empty() { String::new() } else { format!("  {{{}}}", r.effects.join(", ")) }
                ));
                if !r.summary.is_empty() {
                    lines.push(format!("    {}", r.summary));
                }
                lines.extend(r.takes().map(|t| format!("    {t}")));
            }
        }
        if !app.types.is_empty() {
            lines.push(String::new());
            lines.extend(app.types.iter().map(|t| format!("type {} = {}", t.name, t.shape)));
        }
        if !app.schedules.is_empty() {
            lines.push(String::new());
            for s in &app.schedules {
                lines.push(format!("SCHEDULE {} {}  -> {}", s.name, s.when, s.handler));
            }
        }
        if !app.tables.is_empty() {
            lines.push(String::new());
            for t in &app.tables {
                let fields: Vec<String> =
                    t.fields.iter().map(|f| format!("{}{}", f.name, f.label.as_ref().map(|l| format!(" @{l}")).unwrap_or_default())).collect();
                lines.push(format!(
                    "table {} : {} -> {}{}",
                    t.name,
                    t.key,
                    t.row,
                    if fields.is_empty() { String::new() } else { format!("  ({})", fields.join(", ")) }
                ));
            }
        }
        out(json, &lines.join("\n"), to_v(&app));
        return Ok(0);
    }
    if let Some(dir) = a.flag("out") {
        // A static site: an HTML page and a Markdown copy of every page, an index and llms.txt.
        // The title: as given, else the library's name, else the workspace folder's.
        let title = a.flag("title").map(str::to_string).or_else(|| map.lib.clone()).unwrap_or_else(|| {
            let top = if ws.root.file_name().is_some_and(|n| n == ".shadow") { ws.root.parent().unwrap_or(&ws.root) } else { &ws.root };
            top.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Docs".into())
        });
        let files = shadow_tools::docsite::site(&mut ws.envs, &ns, &map, &title).await?;
        let root = std::path::Path::new(dir);
        for (path, body) in &files {
            let p = root.join(path);
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).map_err(|e| err("io", format!("can't write {}: {e}", parent.display())))?;
            }
            std::fs::write(&p, body).map_err(|e| err("io", format!("can't write {}: {e}", p.display())))?;
        }
        let pages = files.iter().filter(|(p, _)| p.ends_with(".html")).count();
        out(
            json,
            &format!("wrote {pages} pages to {dir} (open {dir}/index.html)"),
            json!({ "out": dir, "files": files.iter().map(|(p, _)| p).collect::<Vec<_>>() }),
        );
        return Ok(0);
    }
    let Some(name) = a.pos.get(1) else {
        // No name: the front page (README and guides in reading order), or with --list, every doc.
        if !a.on("list") && (map.readme.is_some() || !map.guides.is_empty()) {
            let v = doc_view(&mut ws.envs, &ns, &map, "").await?;
            let mut text = if a.on("md") { v.markdown(&|_| None) } else { v.terminal(stdout_color()) };
            if !a.on("md") {
                text.push_str(&format!("\n\n{} documented names and pages: shadow doc --list", map.names.len() + map.pages.len()));
            }
            out(json, &text, v.json(&|_| None));
            return Ok(0);
        }
        let mut lines: Vec<String> = map.readme.iter().map(|_| "README".to_string()).collect();
        lines.extend(map.guides.keys().map(|g| format!("guide {g}")));
        lines.extend(map.pages.keys().map(|p| format!("doc {p}")));
        lines.extend(map.names.keys().cloned());
        let text = if lines.is_empty() { "(no docs yet: write `///` above a definition and save it)".into() } else { lines.join("\n") };
        out(
            json,
            &text,
            json!({ "readme": map.readme.is_some(), "guides": map.guides.keys().collect::<Vec<_>>(), "pages": map.pages.keys().collect::<Vec<_>>(), "names": map.names.keys().collect::<Vec<_>>() }),
        );
        return Ok(0);
    };
    let v = match doc_view(&mut ws.envs, &ns, &map, name).await {
        Ok(v) => v,
        // No definition (`origin`, `migrations`), but the guide may say what it is.
        Err(e) => {
            let Some((text, v)) = shadow_tools::guide::instead(name) else { return Err(e) };
            let name = name.strip_prefix("guide ").unwrap_or(name);
            out(json, &format!("From the guide (shadow guide {name}):\n\n{text}"), json!({ "guide": v }));
            return Ok(0);
        }
    };
    let mut text = if a.on("md") { v.markdown(&|_| None) } else { v.terminal(stdout_color()) };
    if let Some(name) = v.in_guide().filter(|_| !a.on("md")) {
        text.push_str(&format!("\n\nMore in the guide: shadow guide {name}"));
    }
    out(json, &text, v.json(&|_| None));
    Ok(0)
}

async fn scratch_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    use shadow_tools::nav::{Query, parse_query};
    use shadow_tools::workbench::{WorkbenchEntry, render_workbench};
    let mut nav = Navigator::new(&mut ws.envs);
    let (_, ns) = nav.ns(branch).await?;
    let mut entries: Vec<WorkbenchEntry> = vec![];
    let title;
    if let Some(query) = a.flag("find") {
        title = format!("query: {query}");
        match parse_query(query) {
            Query::Route { method, path } => {
                for h in nav.find_route(method.as_deref(), &path, a.flag("env"), branch).await? {
                    entries.push(WorkbenchEntry::note(&h.name, format!("handles {} in {}{}", h.route, h.env, if h.live { "" } else { " (not promoted yet)" })));
                    for r in &h.reaches {
                        if *r != h.name && ns.contains_key(r) {
                            entries.push(WorkbenchEntry::note(r, format!("reached from {}", h.route)));
                        }
                    }
                }
            }
            q => {
                let cb = &nav.envs.cb;
                let hits = match q {
                    Query::Type(t) => Navigator::find_by_type(cb, &ns, &t, 50)?,
                    Query::Effect(e) => Navigator::find_by_effect(cb, &ns, &e)?,
                    Query::Name(n) => Navigator::find_by_name(cb, &ns, &n, 50),
                    Query::Route { .. } => unreachable!(),
                };
                entries = hits
                    .into_iter()
                    .filter(|h| h.hash.is_some())
                    .map(|h| WorkbenchEntry { name: h.name, notes: h.why.into_iter().collect(), hash: None })
                    .collect();
            }
        }
    } else if let Some(name) = a.flag("callers") {
        let (_, hash) = nav.envs.cb.lookup(&ns, name).await?;
        let ns_hash = nav.envs.cb.ns_hash_of(branch).await?;
        let callers = nav.callers_index(&ns_hash).await?;
        entries.push(WorkbenchEntry::new(name));
        entries.extend(callers.of(&ns, name, &hash).iter().map(|c| WorkbenchEntry::note(c, format!("uses {name}"))));
        title = format!("{name} and everything that uses it");
    } else {
        for n in &a.pos[1..] {
            entries.push(WorkbenchEntry::new(nav.envs.cb.lookup(&ns, n).await?.0));
        }
        title = format!("pulled in: {}", a.pos[1..].join(", "));
    }
    let text = render_workbench(&mut ws.envs.cb, branch, &entries, Some(&title)).await?;
    match a.flag("out") {
        Some(file) => {
            std::fs::write(file, &text).map_err(|e| err("io", format!("{file}: {e}")))?;
            let names: Vec<&str> = entries.iter().map(|e| e.name.as_str()).collect();
            out(
                json,
                &format!("wrote {} to {file}. Edit it, then: shadow save {file}", count(entries.len(), "definition")),
                json!({ "file": file, "names": names }),
            );
        }
        None => out(json, &text, json!({ "text": text })),
    }
    Ok(0)
}

/// What came of saving a file that `shadow scratch` wrote.
struct Scratch {
    done: bool,
    branch: String,
    said: String,
    data: Value,
}

async fn save_scratch(ws: &mut Workspace, a: &Args, file: &str, text: &str, lints: LintConfig) -> R<Scratch> {
    // The branch that it was written from, where it says so.
    let branch = split_doc(text, a.flag("on").unwrap_or_else(|| ws.branch())).branch;
    let opts = SaveOptions {
        branch: Some(branch.clone()),
        author: ws.identity.clone(),
        intent: a.flag("intent").map(str::to_string),
        opened: None,
        lints: Some(lints),
    };
    let look = look(ws);
    let r = save_workbench(&mut ws.envs.cb, text, &opts).await?;
    let (done, said) = match &r {
        SaveResult::Noop { .. } => (true, format!("{branch} has all of {file} already")),
        SaveResult::Saved { result, text, .. } => {
            std::fs::write(file, text).map_err(|e| err("io", format!("{file}: {e}")))?;
            let warnings = result.warnings.iter().map(|w| {
                let part = |k: &str| w[k].as_str().unwrap_or_default();
                format!("\n  {} {}: {} [{}]", look.yellow("!"), part("def"), part("message"), part("id"))
            });
            let warnings: String = warnings.collect();
            (true, format_edit(&mut ws.envs.cb, &look, &branch, file, result).await? + &warnings)
        }
        SaveResult::Draft { diags, .. } | SaveResult::Rejected { diags, .. } => {
            let at = |d: &Diag| {
                format!("  {file}:{}{}: {}", d.line + 1, d.col.map(|c| format!(":{}", c + 1)).unwrap_or_default(), d.message.replace('\n', "\n    "))
            };
            (false, std::iter::once(r.message().to_string()).chain(diags.iter().map(at)).collect::<Vec<_>>().join("\n"))
        }
        SaveResult::Conflict { .. } => (false, r.message().into()),
    };
    Ok(Scratch { done, branch, said, data: r.to_json() })
}

/// The SQL database an environment's tables live in: --db or SHADOW_DB, else SQLite in its data
/// folder, `<--data folder>/sqlite/<env>.db`, or the workspace's `.shadow/data/<env>/app.db`. A
/// bucket can't hold a SQLite file, so a --data bucket needs --db. With `make` false, None when
/// no database is named and the default file doesn't exist yet.
pub(crate) fn db_url(a: &Args, root: &std::path::Path, env: &str, make: bool) -> R<Option<String>> {
    if let Some(u) = a.flag("db").map(str::to_string).or_else(|| std::env::var("SHADOW_DB").ok()).filter(|d| !d.is_empty() && d != "true") {
        return Ok(Some(u));
    }
    let data = a.flag("data").map(str::to_string).or_else(|| std::env::var("SHADOW_DATA").ok()).filter(|d| !d.is_empty());
    let file = match data {
        Some(d) if d.contains("://") => {
            return Err(err(
                "usage",
                format!(
                    "{env}'s tables live in a SQL database on this machine, and the data store {d} is a bucket: name one with --db sqlite:<file on a volume> or --db postgres://.. (or SHADOW_DB)"
                ),
            ));
        }
        Some(d) => shadow_deploy::keys::expand_home(&d).join("sqlite").join(format!("{env}.db")),
        None => root.join("data").join(env).join("app.db"),
    };
    if !make && !file.exists() {
        return Ok(None);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
    }
    Ok(Some(format!("sqlite:{}", file.display())))
}

/// Open the SQL database an environment's tables live in ([db_url]).
pub(crate) fn open_db(a: &Args, root: &std::path::Path, env: &str, make: bool) -> R<Option<(String, Box<dyn shadow_db::Database>)>> {
    let Some(u) = db_url(a, root, env, make)? else { return Ok(None) };
    Ok(Some((u.clone(), open_db_url(&u)?)))
}

pub(crate) fn open_db_url(u: &str) -> R<Box<dyn shadow_db::Database>> {
    let module = std::env::var("SHADOW_DB_DRIVER").ok();
    let pin = std::env::var("SHADOW_DB_DRIVER_SHA256").ok();
    shadow_db::open_database(u, &DB_DRIVERS, module.as_deref(), pin.as_deref())
}

fn duration_flag(a: &Args, k: &str) -> R<Option<f64>> {
    a.flag(k).map(shadow_deploy::gc::parse_duration).transpose()
}

async fn gc_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    use shadow_deploy::gc::{GcOptions, GcReport, collect_garbage, format_gc};
    let env = a.pos.get(1).map(String::as_str).unwrap_or(DEV_ENV).to_string();
    let mut o = GcOptions {
        events_older_than_ms: duration_flag(a, "events")?,
        files_grace_ms: duration_flag(a, "files")?,
        dry_run: a.on("dry-run"),
        data_only: ws.hub.is_some(),
        ..Default::default()
    };
    let sql = match open_db(a, &ws.root, &env, false)? {
        None => None,
        Some((_, db)) => {
            let defs = shadow_runtime::CodebaseDefs::new(shadow_codebase::Codebase::new(ws.store.clone()));
            let (store, e) = (ws.store.clone(), env.clone());
            let t = tokio::task::spawn_blocking(move || shadow_db::SqlTables::open(db, defs, &e, Some(store)))
                .await
                .map_err(|e| err("runtime", e.to_string()))??;
            Some(Arc::new(t))
        }
    };
    let r: GcReport = match (&ws.hub, &sql) {
        // The environment's server is elsewhere: what it once kept in the hub is collected there.
        (Some(hub), None) => {
            let mut body = json!({ "dryRun": o.dry_run });
            if let Some(v) = o.events_older_than_ms {
                body["eventsOlderThanMs"] = json!(v);
            }
            if let Some(v) = o.files_grace_ms {
                body["filesGraceMs"] = json!(v);
            }
            let v = shadow_deploy::env::RemoteEnvs::env_call(hub.as_ref(), &env, "gc", body).await?;
            serde_json::from_value(v).map_err(|e| err("store", format!("the hub's gc report: {e}")))?
        }
        _ => {
            if let Some(t) = &sql {
                let t = t.clone();
                o.sql_rows = Some(tokio::task::spawn_blocking(move || t.texts()).await.map_err(|e| err("runtime", e.to_string()))??);
            }
            collect_garbage(&mut ws.envs, &env, &o).await?
        }
    };
    if let Some(t) = sql {
        tokio::task::spawn_blocking(move || t.close()).await.map_err(|e| err("runtime", e.to_string()))??;
    }
    out(json, &format_gc(&r), to_v(&r));
    Ok(0)
}

/// Where `shadow serve` listens by default: every address, IPv6 and IPv4 as Node does. On Windows an
/// IPv6 socket doesn't take IPv4 as well, so it stays on IPv4 there.
const DEFAULT_HOST: &str = if cfg!(windows) { "0.0.0.0" } else { "::" };

/// The port that `shadow serve` takes when nobody names one.
const FIRST_PORT: u16 = 8080;

fn port_flag(a: &Args) -> R<Option<u16>> {
    a.flag("port").map(|p| p.parse().map_err(|_| err("usage", format!("`--port {p}`: a port is a number up to 65535")))).transpose()
}

async fn serve_command(ws: &mut Workspace, a: &Args) -> R<u8> {
    let a = &flags::with_variables(a, &flags::of_serve(), workspace::env_var);
    let (cert, key) = (a.flag("tls-cert"), a.flag("tls-key"));
    if cert.is_some() != key.is_some() {
        return Err(err("usage", "HTTP/2 needs both --tls-cert <cert.pem> and --tls-key <key.pem>"));
    }
    let tls = match (cert, key) {
        (Some(c), Some(k)) => Some(shadow_server::server::Tls::read(c, k).and_then(|t| t.acceptor().map(|_| t)).map_err(|e| err("io", e.to_string()))?),
        _ => None,
    };
    let https = tls.is_some();
    let port = port_flag(a)?.unwrap_or(FIRST_PORT);
    let env = a.pos.get(1).map(String::as_str).unwrap_or(DEV_ENV).to_string();
    let said = logs::Output::of(a, &env)?;
    // Typed tables in a SQL database (--db, SHADOW_DB or SQLite in the data folder), through a
    // driver built into this binary.
    let db_url = db_url(a, &ws.root, &env, true)?;
    let db = db_url.as_deref().map(open_db_url).transpose()?;
    let shared = db.as_ref().is_some_and(|d| d.engine() != "sqlite");
    // With a data store (SHADOW_DATA or --data), the app keeps each verified version there and keeps
    // serving, and can start, while the Hub is down. Events and files live there too (and the tables' SQLite, when the folder is one).
    let data = a.flag("data").map(str::to_string).or_else(|| std::env::var("SHADOW_DATA").ok()).filter(|d| !d.is_empty());
    // With --keep (SHADOW_KEEP) only the kept copy goes there: files and jobs stay on this machine.
    let keep = a.flag("keep").map(str::to_string).or_else(|| std::env::var("SHADOW_KEEP").ok()).filter(|d| !d.is_empty());
    if data.is_some() && keep.is_some() {
        return Err(err(
            "usage",
            "use --data (data and the kept copy in the app's own store) or --keep (only the kept copy; data stays on this machine), not both",
        ));
    }
    let mut kept: Option<Arc<shadow_server::KeptStore>> = None;
    if a.on("data-lease") && data.is_none() {
        return Err(err("usage", "--data-lease goes with --data <bucket or folder>"));
    }
    let mut lease = None;
    let mut fresh = match (&data, &keep) {
        (None, None) => open_workspace(Some(ws.root.clone()), a.flag("as"))?,
        (d, k) => {
            let mut own = open_data_store(d.as_deref().or(k.as_deref()).unwrap_or_default())?;
            if a.on("data-lease") {
                let l = workspace::lease_data_store(own, &said.log).await;
                own = l.clone();
                lease = Some(l);
            }
            let near = workspace::code_is_local(Some(&ws.root));
            let at = if d.is_some() { Data::Named } else { Data::Beside };
            open_workspace_with(Some(ws.root.clone()), a.flag("as"), at, |code| {
                let k =
                    Arc::new(if d.is_some() { shadow_server::KeptStore::new(code, own) } else { shadow_server::KeptStore::keep_only(code, own) }.near(near));
                kept = Some(k.clone());
                Ok(k)
            })?
        }
    };
    let Some((record, _)) = fresh.envs.get(&env).await? else { return Err(err("missing", format!("no environment {env}"))) };
    if data.is_none() && !workspace::code_is_local(Some(&ws.root)) {
        say_where_data_is(&said, &fresh, &env, shared).await;
    }
    // Now, and not when it stops: that may be the machine's power.
    remember_trust_root(&mut fresh).await;
    let unrouted = fresh.envs.unrouted(&said.look(), &env, record.ns.as_deref(), &record.entries).await;
    // The server gets its own codebase and environments over the same store.
    let cb = shadow_codebase::Codebase::new(fresh.store.clone());
    // Behind a hub (and reading it directly, not through a kept copy), follow its watch stream.
    let watch = if kept.is_none() { fresh.hub.clone() } else { None };
    let client_ip_header = a.flag("client-ip-header").map(str::to_string);
    let config = shadow_runtime::handlers::config_from(std::env::vars(), a.all("config")).map_err(|e| err("usage", e))?;
    // The environment's private key, which opens its secrets: from a file or SHADOW_ENV_KEY,
    // never a flag's value (it would show in the process list).
    let named = a.flag("env-key-file").map(PathBuf::from);
    if let Some(f) = &named {
        std::fs::read_to_string(f).map_err(|e| err("usage", format!("--env-key-file {}: {e}", f.display())))?;
    }
    let env_key = workspace::env_var("SHADOW_ENV_KEY").map(|k| k.trim().to_string()).filter(|_| named.is_none());
    let env_key_file = Some(named.unwrap_or_else(|| env_key_path(&ws.root, &env)));
    let mut opts = shadow_server::ServeOptions {
        host: a.flag("host").unwrap_or(DEFAULT_HOST).to_string(),
        port,
        kept,
        db,
        watch,
        tls,
        client_ip_header,
        config,
        env_key,
        env_key_file,
        ..Default::default()
    };
    // Behind a proxy on this machine that browsers reach over HTTPS (the Hub in front of its
    // site program): cookies stay Secure though this server sees plain HTTP from loopback.
    opts.always_secure_cookies = a.on("secure-cookies");
    opts.explain = env == DEV_ENV;
    opts.tells = fresh.hub.clone().map(|hub| shadow_server::tells::Tells {
        hub,
        host: hubaccount::server_name(None),
        at: opts.config.get("publicUrl").cloned(),
        shared,
    });
    if a.on("no-background") {
        opts.background_ms = 0;
    }
    if let Some(n) = a.flag("jobs") {
        opts.background_concurrency = n.parse().ok().filter(|n| *n > 0).ok_or_else(|| err("usage", "--jobs takes a whole number above 0"))?;
    }
    if let Some(n) = a.flag("request-memory") {
        let mib: usize = n.parse().map_err(|_| err("usage", "--request-memory takes a whole number of MiB, or 0 for no limit"))?;
        opts.request_memory = (mib > 0).then(|| mib.saturating_mul(1 << 20));
    }
    // The Objects effect's store, and where the Seal effect's master key comes from.
    if let Some(o) = a.flag("objects").map(str::to_string).or_else(|| std::env::var("SHADOW_OBJECTS").ok()).filter(|o| !o.is_empty()) {
        opts.objects = Some(open_data_store(&o)?);
    }
    opts.master_key = Some(shadow_runtime::seal::MasterKey::new(std::env::vars(), a.flag("master-key-file").map(shadow_deploy::keys::expand_home)));
    // The CodeStore effect: code stores, served by crate shadow-codestore's store service (the Shadowlang Hub).
    let store_host = hubcli::code_store_host(a, opts.config.get("publicUrl").map(String::as_str), &said.log).await?;
    if let Some((h, plug)) = &store_host {
        said.note(&format!("serving code stores (CodeStore) as machine {}", h.machine_id()));
        opts.code_store = Some(plug.clone());
    }
    let server = match shadow_server::serve(cb, fresh.envs, &env, opts, said.log.clone()).await {
        Ok(s) => s,
        // The database belongs to another environment, or could not be set up.
        Err(e) if e.kind() == std::io::ErrorKind::Other && db_url.is_some() => return Err(err("config", e.to_string())),
        Err(e) => return Err(err("io", format!("could not listen on port {port}: {e}"))),
    };
    if let Some(u) = &db_url {
        said.note(&format!("tables of {env} live in {}", shadow_db::safe_url(u)));
    }
    said.note(&format!(
        "serving {env} on {}://localhost:{}{}",
        if https { "https" } else { "http" },
        server.addr.port(),
        if https { " (HTTP/2, and HTTP/1.1 on the same port)" } else { "" }
    ));
    if !unrouted.is_empty() {
        said.note(&unrouted.join("\n"));
    }
    wait_for_stop().await;
    server.stop().await;
    if let Some((h, _)) = store_host {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(10), h.close()).await;
    }
    // Give the data lease up, so the next server (a deploy's new machine) needn't wait for it to run out.
    if let Some(l) = lease {
        let _ = tokio::time::timeout(std::time::Duration::from_secs(5), l.stop()).await;
    }
    Ok(0)
}

/// What to know about the data that a server keeps on its machine while its code comes from
/// elsewhere: other servers don't have it, and older builds kept it with the code.
async fn say_where_data_is(said: &logs::Output, ws: &Workspace, env: &str, shared: bool) {
    let folder = ws.root.join("data").join(env).join("files");
    if shared {
        said.note(&format!(
            "note: only the tables of {env} are in the database. Its files, what Db.put stores, events, jobs, schedules and workflow runs are on this machine, in {}. If more servers run {env}, start each with the same --data <bucket>: without it, every one of them has its own and runs each schedule",
            folder.display()
        ));
    }
    // Asked once: from then on the folder is there.
    let Some(hub) = ws.hub.as_ref().filter(|_| !folder.exists()) else { return };
    let there = shadow_store::ObjectStore::list(hub.as_ref(), &format!("data/{env}/")).await.unwrap_or_default();
    let _ = std::fs::create_dir_all(&folder);
    let n = there.iter().filter(|k| **k != shadow_runtime::tablecheck::sql_state_key(env)).count();
    if n > 0 {
        said.note(&format!(
            "note: the Hub has {n} files and records under data/{env}/, from when servers kept what isn't in a table there. This one doesn't read them: it keeps its own in {}",
            folder.display()
        ));
    }
}

async fn wait_for_stop() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}

/// Tell servers to read their pointer now, from --notify or SHADOW_NOTIFY (comma-separated base URLs).
async fn notify_servers(arg: Option<&str>) -> String {
    let list = arg.map(str::to_string).or_else(|| std::env::var("SHADOW_NOTIFY").ok()).unwrap_or_default();
    let urls: Vec<String> = list.split(',').map(|u| u.trim().trim_end_matches('/').to_string()).filter(|u| !u.is_empty()).collect();
    if urls.is_empty() {
        return String::new();
    }
    let client = reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)).build().unwrap_or_default();
    let mut lines = String::new();
    for u in urls {
        let r = client.post(format!("{u}{}", shadow_server::REFRESH_PATH)).send().await;
        lines.push_str(&match r {
            Ok(r) if !r.status().is_success() => format!("\n  {u}: HTTP {}", r.status().as_u16()),
            Ok(r) => {
                let said: Value = r.text().await.ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
                let on = said["ns"].as_str().map_or_else(|| "nothing".into(), term::version);
                match (said["migrationFailed"] == true, said["serverTooOld"] == true) {
                    (true, _) => format!("\n  {u}: stays on {on}: {}", tables::NOT_CHANGED),
                    (_, true) => format!("\n  {u}: stays on {on}: its shadow is too old for more"),
                    _ => format!("\n  {u}: now serving {on}"),
                }
            }
            Err(e) => format!("\n  {u}: not reached ({e}); it picks up the change within a second"),
        });
    }
    format!("\nnotified:{lines}")
}

/// What to do about a change that waits for approval, when the command does more than that.
const RUN_AGAIN: &str = "Once it is approved, run the same command again.";

/// A change to an environment's settings waits for approval: finish it once it has it.
async fn finish_when_approved(ws: &mut Workspace, a: &Args, json: bool, e: &ShadowError) -> R<Change> {
    let env = e.detail.get("env").and_then(Value::as_str).unwrap_or_default().to_string();
    let who = ws.identity.clone();
    approve::change(ws, a, json, e, None, async |ws: &mut Workspace, id: &str| ws.envs.finish(&env, id, &who, None).await).await
}

/// Humans who sign trust changes from this machine: --by/--key, or the configured keys;
/// under a development root, a software human key held here.
async fn approvers(ws: &mut Workspace, a: &Args, key: Option<&str>) -> R<Vec<Box<dyn Sign>>> {
    let hk = human_keys(ws);
    let by = a.flag("by").map(str::to_string).or_else(|| {
        if ws.identity.starts_with("human:") && (hk.contains_key(&ws.identity) || key.is_some()) {
            Some(ws.identity.clone())
        } else {
            hk.keys().next().cloned()
        }
    });
    let Some(by) = by else {
        let Some(t) = ws.envs.trust().await? else { return Ok(vec![]) };
        if !t.dev {
            return Ok(vec![]);
        }
        let mut cands = vec![ws.identity.clone()];
        cands.extend(t.human_principals());
        let mine = cands.into_iter().find(|p| p.starts_with("human:") && ws.envs.keys.has(p) && !t.keys_of(p).is_empty());
        return Ok(match mine {
            Some(p) => vec![human_signer(ws, &p, None).await?],
            None => vec![],
        });
    };
    Ok(vec![human_signer(ws, &by, key).await?])
}

/// The names that these tables were made with, which they keep when they are renamed.
async fn made_as(ws: &mut Workspace, env: &str, branch: &str, tables: &[String]) -> R<Vec<String>> {
    let mut versions = vec![ws.envs.cb.ns_hash_of(branch).await?];
    versions.extend(ws.envs.get(env).await?.and_then(|(cur, _)| cur.ns));
    let mut names = vec![];
    for h in versions {
        let ns = ws.envs.cb.get_ns(&h).await?;
        ws.envs.cb.load_ns(&ns).await?;
        names.push(TableNames::new(&ws.envs.cb, &ns));
    }
    let mut out: Vec<String> = vec![];
    for t in tables {
        let Some(made) = names.iter().find_map(|n| n.made(t)) else {
            let (all, mut e) = (names[0].all(), err("missing", format!("{branch} has no table '{t}'")));
            match close_matches(t, &all).first() {
                Some(c) => e.help.push(Help::msg(format!("a table with a similar name exists: `{c}`"))),
                None if !all.is_empty() => e.notes.push(format!("tables: {}", all.join(", "))),
                None => {}
            }
            return Err(e);
        };
        if made != t && table_library(made).is_none() {
            eprintln!("The table {t} was made as {made}. The rule keeps that name, so it holds however the table is renamed.");
        }
        if !out.iter().any(|x| x == made) {
            out.push(made.to_string());
        }
    }
    Ok(out)
}

/// Says in the trust log what changes to `env` need. Err(code): nobody can approve changes here
/// yet, and the command said how to set that up.
async fn set_env_rule(ws: &mut Workspace, env: &str, a: &Args, json: bool, later: &str) -> R<Result<Landed, u8>> {
    let num = |k: &str| a.flag(k).map(|v| v.parse::<i64>().map_err(|_| err("usage", format!("--{k} takes a number, not {v}")))).transpose();
    let mut rule = if a.on("relaxed") {
        None
    } else {
        Some(env_rule(RuleFlags {
            approve: a.flag("approve").map(str::to_string),
            writes: a.all("writes").iter().flat_map(|w| w.split(',')).map(str::trim).filter(|w| !w.is_empty()).map(str::to_string).collect(),
            min: num("min")?,
            irreversible_min: num("irreversible-min")?,
            not_initiator: if a.on("not-initiator") { Some(true) } else { None },
            rollback: a.flag("rollback").map(str::to_string),
        })?)
    };
    if let Some(r) = rule.as_mut().filter(|r| !r.writes.is_empty()) {
        r.writes = made_as(ws, env, a.flag("on").unwrap_or("main"), &r.writes).await?;
    }
    if let Some(r) = rule.as_mut()
        && let Some(cur) = ws.store.get(&format!("refs/env/{env}")).await.map_err(|e| err("store", e.to_string()))?
        && let Ok(rec) = serde_json::from_str::<EnvRecord>(&cur.body)
    {
        r.adopt = adoption_of(&rec);
    }
    // Setting up who approves takes a person's time, so it comes once the rule is known to be right.
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(Err(code)),
    };
    let mut op = Map::new();
    op.insert("op".into(), json!("env"));
    op.insert("env".into(), json!(env));
    op.insert("rule".into(), rule.as_ref().map(to_v).unwrap_or(Value::Null));
    let entry = trust.next(op, &ws.identity);
    let signers = approvers(ws, a, a.flag("key")).await?;
    let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
    if let Some(r) = rule.filter(|_| !refs.is_empty()) {
        if let Some(serves) = &r.adopt {
            let after = if r.approve == "widening" { "" } else { "; every change after it needs approval" };
            eprintln!("{env} already serves {}. Signing this also approves that version as it is{after}.", term::aside().version(&serves.ns));
        }
        for line in approved_with(&mut ws.envs.cb, &trust, &entry).await? {
            eprintln!("  {line}");
        }
    }
    let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
    approve::trust_change(ws, a, json, r, later).await
}

/// `shadow trust branch <name> [--approvals N] [--always] [--not-initiator] | --off`: which changes get
/// into a branch only through a merge request that people approved.
async fn set_branch_rule(ws: &mut Workspace, branch: &str, a: &Args, json: bool) -> R<u8> {
    if !shadow_deploy::trust::branch_name_ok(branch) {
        return Err(err("usage", "shadow trust branch <branch> [--approvals N] [--always] [--not-initiator] | --off"));
    }
    let min = a.flag("approvals").map(|v| v.parse::<i64>().map_err(|_| err("usage", "--approvals takes a number"))).transpose()?.unwrap_or(1);
    let when = if a.on("always") { "always".into() } else { "agent".into() };
    let rule = (!a.on("off")).then(|| shadow_deploy::BranchRule { when, min, not_initiator: a.on("not-initiator").then_some(true) });
    let who = ws.identity.clone();
    let trust = match approve::trust_log(ws, a, json, &who).await? {
        Ok(t) => t,
        Err(code) => return Ok(code),
    };
    let mut op = Map::new();
    op.insert("op".into(), json!("branch"));
    op.insert("branch".into(), json!(branch));
    op.insert("rule".into(), json!(rule));
    let entry = trust.next(op, &who);
    let signers = approvers(ws, a, a.flag("key")).await?;
    let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
    let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
    landed(ws, a, json, r).await
}

/// Say how a trust change went, after waiting for the people it needs when someone is here to.
async fn landed(ws: &mut Workspace, a: &Args, json: bool, r: Landed) -> R<u8> {
    match approve::trust_change(ws, a, json, r, approve::ONCE).await? {
        Ok(r) => out(json, &r.message, to_v(&r)),
        Err(code) => return Ok(code),
    }
    Ok(0)
}

/// Sign a change to the trust log that waits.
async fn sign_trust_change(ws: &mut Workspace, a: &Args, id: &str, json: bool) -> R<u8> {
    let trust = ws.envs.trust().await?.ok_or_else(|| err("usage", "this store has no trust root yet: shadow trust init"))?;
    let (se, _) = load_pending_trust(ws.store.as_ref(), id).await?.ok_or_else(|| err("missing", format!("no pending trust change {id}")))?;
    let entry = renew::as_of_now(ws.store.as_ref(), &se.entry).await?;
    let what = approve::what_it_does(ws, &trust, &entry).await?.join("\n");
    if json {
        eprintln!("{what}\n")
    } else {
        println!("{what}\n")
    }
    let signers = approvers(ws, a, a.flag("key")).await?;
    let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
    let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
    landed(ws, a, json, r).await
}

async fn trust_command(ws: &mut Workspace, a: &Args, json: bool) -> R<u8> {
    let sub = a.pos.get(1).map(String::as_str);
    let p = |i: usize| a.pos.get(i).map(String::as_str).unwrap_or("");
    if sub == Some("init") {
        let me = ws.hub.is_some().then_some(ws.identity.as_str());
        let principal = a
            .flag("human")
            .or(me)
            .filter(|h| h.starts_with("human:"))
            .ok_or_else(|| err("usage", "shadow trust init --human human:you --key ~/.ssh/id_ed25519_sk  (or --dev)"))?
            .to_string();
        let dev = a.on("dev");
        let holders: Vec<Box<dyn Sign>> = if dev {
            vec![Box::new(ws.envs.keys.ensure(&principal).await?)]
        } else {
            let files = a.all("key");
            if files.is_empty() && ws.hub.is_some() {
                if ws.envs.trust().await?.is_some() {
                    return Err(err("exists", "this store already has a trust root: shadow trust show"));
                }
                return Ok(match approve::trust_log(ws, a, json, &principal).await? {
                    Ok(t) => {
                        out(json, &describe_trust(&t), json!({ "root": t.root }));
                        0
                    }
                    Err(code) => code,
                });
            }
            if files.is_empty() {
                return Err(err(
                    "usage",
                    "give at least one security key with --key ~/.ssh/id_ed25519_sk (make one with: ssh-keygen -t ed25519-sk -O verify-required)",
                ));
            }
            let hs = files
                .iter()
                .map(|f| SshKeygenSigner::new(&principal, &expand_home(f).to_string_lossy()).map(|s| Box::new(s) as Box<dyn Sign>))
                .collect::<R<Vec<_>>>()?;
            if files.len() == 1 {
                eprintln!("tip: enroll a second (backup) key now, so losing one key does not lock you out: shadow trust add-key {principal} --key <backup>");
            }
            hs
        };
        let refs: Vec<&dyn Sign> = holders.iter().map(|h| h.as_ref()).collect();
        let threshold = a.flag("threshold").and_then(|t| t.parse().ok());
        let t = trust_init(ws.store.as_ref(), &refs, dev, threshold).await?;
        ws.config.insert("trustRoot".into(), json!(t.root));
        if !ws.config.contains_key("identity") {
            ws.config.insert("identity".into(), json!(principal));
        }
        if !dev && let Some(f) = a.all("key").first() {
            let mut hk = human_keys(ws);
            hk.insert(principal.clone(), json!(expand_home(f).to_string_lossy()));
            ws.config.insert("humanKeys".into(), Value::Object(hk));
        }
        write_config(&ws.root, &ws.config)?;
        out(
            json,
            &format!(
                "{}\npinned in {}/config.json. Give this root to every machine that verifies: SHADOW_TRUST_ROOT={}",
                describe_trust(&t),
                ws.root.display(),
                t.root
            ),
            json!({ "root": t.root }),
        );
        return Ok(0);
    }
    // These set up who can approve first, when nobody can yet.
    match sub {
        Some("env") => {
            let env = p(2).to_string();
            return match set_env_rule(ws, &env, a, json, approve::ONCE).await? {
                Ok(r) => landed(ws, a, json, r).await,
                Err(code) => Ok(code),
            };
        }
        Some("branch") => return set_branch_rule(ws, p(2), a, json).await,
        _ => {}
    }
    let trust = ws.envs.trust().await?.ok_or_else(|| err("usage", "this store has no trust root yet: shadow trust init"))?;
    match sub {
        None | Some("show") => {
            let data = json!({ "root": trust.root, "seq": trust.seq, "keys": trust.keys.values().collect::<Vec<_>>(), "envs": to_v(&trust.envs), "branches": to_v(&trust.branches), "policy": to_v(&trust.policy), "dev": trust.dev });
            out(json, &describe_trust(&trust), data);
            Ok(0)
        }
        Some("pending") => {
            let list = list_pending_trust(ws.store.as_ref(), &trust).await?;
            let mut lines = vec![];
            for x in &list {
                let e = renew::as_of_now(ws.store.as_ref(), &x.se.entry).await?;
                let what = trust.describe_change(&e).into_iter().next().unwrap_or_default();
                lines.push(format!("{}  {what}  by {}{}", x.id, e["by"].as_str().unwrap_or(""), approve::so_far(&trust, &e, &x.se)));
                let said = comments::read(ws.store.as_ref(), &About::Trust(x.id.clone())).await?;
                lines.extend(said.iter().map(|c| format!("    {}", shadow_tools::requestview::comment(c))));
            }
            out(json, &if lines.is_empty() { "(nothing waiting)".into() } else { lines.join("\n") }, to_v(&list));
            Ok(0)
        }
        Some("sign") => {
            let id = requestcli::newest(ws, About::Trust(p(2).into())).await?.id();
            sign_trust_change(ws, a, &id, json).await
        }
        Some("add-key") => {
            let principal = p(2);
            let keys = a.all("key");
            if principal.starts_with("human:")
                && keys.is_empty()
                && let Some(h) = &ws.hub
            {
                let link = h.enroll_link(principal, false).await.map_err(|e| err("store", e.to_string()))?;
                out(json, &format!("Open this link where you'll use the new passkey:\n  {link}"), json!({}));
                return Ok(0);
            }
            let (true, Some(first)) = (principal.starts_with("human:"), keys.first()) else {
                return Err(err("usage", "shadow trust add-key <human:name> --key <key handle>"));
            };
            let new_key = SshKeygenSigner::new(principal, &expand_home(first).to_string_lossy())?;
            let mut op = Map::new();
            op.insert("op".into(), json!("enroll"));
            op.insert("key".into(), to_v(&key_for(&new_key, "human", None, None)?));
            let entry = trust.next(op, &ws.identity);
            let others = approvers(ws, a, keys.get(1).map(String::as_str)).await?;
            let mut refs: Vec<&dyn Sign> = vec![&new_key];
            refs.extend(others.iter().filter(|s| s.key_id() != new_key.key_id()).map(|s| s.as_ref()));
            let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
            landed(ws, a, json, r).await
        }
        Some("revoke") => {
            let mut op = Map::new();
            op.insert("op".into(), json!("revoke"));
            op.insert("keyId".into(), json!(p(2)));
            op.insert("reason".into(), json!(a.flag("reason").unwrap_or("revoked")));
            let entry = trust.next(op, &ws.identity);
            let signers = approvers(ws, a, a.flag("key")).await?;
            let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
            let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
            landed(ws, a, json, r).await
        }
        Some("hub" | "gate") => {
            let key = if a.on("none") {
                None
            } else if a.on("next") {
                // The hybrid key a hub with an Ed25519-only key is ready to move to: it signs with
                // it from the moment this entry lands, and signs its records again.
                let info = ws.store.describe().await.ok();
                match info.as_ref().and_then(|i| i.next_hub_key.clone()) {
                    Some(k) => Some(k),
                    None => {
                        let now = info.and_then(|i| i.hub_key).unwrap_or_else(|| "none".into());
                        return Err(err("usage", format!("this store has no next hub key to move to (its hub key is {now})")));
                    }
                }
            } else {
                match a.pos.get(2) {
                    Some(k) => Some(k.clone()),
                    None => ws.store.describe().await.ok().and_then(|i| i.hub_key),
                }
            };
            if key.is_none() && !a.on("none") {
                return Err(err("usage", "this store reports no hub key; give one (shadow trust hub ed25519:...) or --none"));
            }
            let mut op = Map::new();
            op.insert("op".into(), json!("hub"));
            op.insert("key".into(), json!(key));
            let entry = trust.next(op, &ws.identity);
            let signers = approvers(ws, a, a.flag("key")).await?;
            let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
            let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
            landed(ws, a, json, r).await
        }
        Some("algorithms") => {
            // shadow trust algorithms [--human a,b] [--agent a,b] [--hub a,b] [--retire a] [--distrust a]
            //   [--allow a] [--require-post-quantum on|off] [--any]
            let mut pol = if a.on("any") { AlgPolicy::default() } else { trust.policy.algorithms.clone().unwrap_or_default() };
            let list = |v: &str| v.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect::<Vec<_>>();
            for (flag, slot) in [("human", &mut pol.human), ("agent", &mut pol.agent), ("hub", &mut pol.hub)] {
                match a.flag(flag) {
                    Some("any") => *slot = None,
                    Some(v) => *slot = Some(list(v)),
                    None => {}
                }
            }
            for v in a.all("retire") {
                pol.retired.extend(list(v));
            }
            for v in a.all("distrust") {
                pol.distrusted.extend(list(v));
            }
            let back = a.allowed();
            pol.retired.retain(|x| !back.contains(x));
            pol.distrusted.retain(|x| !back.contains(x));
            pol.retired.dedup();
            pol.distrusted.dedup();
            match a.flag("require-post-quantum") {
                Some("on" | "true" | "yes") => pol.require_post_quantum = true,
                Some("off" | "false" | "no") => pol.require_post_quantum = false,
                Some(v) => return Err(err("usage", format!("--require-post-quantum on|off, not {v}"))),
                None => {}
            }
            pol.validate().map_err(|e| err("usage", e))?;
            if trust.policy.algorithms.as_ref() == Some(&pol) || (trust.policy.algorithms.is_none() && pol == AlgPolicy::default()) {
                out(json, &format!("algorithms: {} (unchanged)", describe_algorithms(&pol)), to_v(&pol));
                return Ok(0);
            }
            let mut op = Map::new();
            op.insert("op".into(), json!("policy"));
            let value = if pol == AlgPolicy::default() { Value::Null } else { to_v(&pol) };
            op.insert("policy".into(), json!({ "algorithms": value }));
            let entry = trust.next(op, &ws.identity);
            let signers = approvers(ws, a, a.flag("key")).await?;
            let refs: Vec<&dyn Sign> = signers.iter().map(|s| s.as_ref()).collect();
            let r = sign_and_land(ws.store.as_ref(), &trust, entry, &refs).await?;
            landed(ws, a, json, r).await
        }
        _ => Err(err("usage", "shadow trust init|show|pending|sign|add-key|revoke|env|branch|hub|algorithms")),
    }
}

async fn verify(dir: PathBuf) -> R<()> {
    let fs = FsStore::open(&dir).map_err(|e| err("io", format!("{}: {e}", dir.display())))?;
    // Packed objects (format 2) are checked like loose ones, and each pack against its name.
    let store: Arc<dyn shadow_store::ObjectStore> = Arc::new(shadow_store::packed::PackedStore::new(Arc::new(shadow_store::DirStore(fs))));
    let io = |e: shadow_store::StoreError| err("io", e.to_string());
    let keys = store.list("").await.map_err(io)?;
    let mut bad = 0;
    for key in &keys {
        if let Some(want) = shadow_store::cache::content_named(key) {
            let Some(b) = store.get_bytes(key).await.map_err(io)? else { continue };
            let ok = shadow_store::pack::has_content_name(want, &b) && (key.starts_with("dicts/") || shadow_store::pack::Pack::parse(b).is_ok());
            if !ok {
                eprintln!("{key}: does not hash to its name or is not a pack");
                bad += 1;
            }
            continue;
        }
        if key == shadow_store::packed::INDEX_KEY {
            continue;
        }
        let o = match store.get(key).await {
            Ok(Some(o)) => o,
            Ok(None) => continue,
            Err(e) => {
                eprintln!("{key}: {e}");
                bad += 1;
                continue;
            }
        };
        if let Err(e) = check_object(key, &o.body) {
            eprintln!("{e}");
            bad += 1;
        }
    }
    if bad > 0 {
        return Err(err("integrity", format!("{bad} of {} objects do not match their keys", keys.len())));
    }
    println!("{} objects, all match their keys", keys.len());
    Ok(())
}

fn hash(path: &str) -> R<()> {
    let text = read_source(path)?;
    let v: Value = serde_json::from_str(&text).map_err(|e| err("usage", format!("not JSON: {e}")))?;
    let h = shadow_core::try_hash_of(&v).map_err(|e| err("usage", e.to_string()))?;
    println!("{h}  {}", short_hash(&h));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::help_for;

    #[test]
    fn help_about_one_command_is_its_lines_alone() {
        let save = help_for("save").unwrap();
        assert!(save.starts_with("  shadow save [<file>..]") && save.contains("--replace") && !save.contains("shadow rename"), "{save}");
        let edit = help_for("edit").unwrap();
        assert!(edit.starts_with(&save) && edit.ends_with("the same as save"), "{edit}");
        // An entry may name several commands, and a command may have several entries.
        assert_eq!(help_for("view"), help_for("deps"));
        assert!(help_for("ls").unwrap().contains("--long") && help_for("deps").is_some());
        let env = help_for("env").unwrap();
        assert!(env.contains("shadow env create") && env.contains("shadow env rm") && !env.contains("shadow secret"), "{env}");
        let hub = help_for("hub").unwrap();
        assert!(hub.contains("shadow hub login") && hub.contains("shadow hub use") && !hub.contains("shadow serve"), "{hub}");
        assert_eq!(help_for("nothing"), None);
        for c in crate::commands() {
            assert!(help_for(&c).is_some(), "`shadow help all` leaves out `shadow {c}`");
        }
        assert!(help_for("all").unwrap().contains("shadow lib add"));
        assert!(crate::START.lines().all(|l| l.chars().count() <= 100));
    }
}
