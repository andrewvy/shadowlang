//! Every command, with the words and the options that it takes. A command line is held to this
//! before anything is done (`flags::check`), because what is passed over without a word does
//! something else than was asked: `shadow promote prod --to wide` would put main on prod.

use crate::flags::COMMON;
use serde_json::{Value, json};

/// A command, or a subcommand of one.
pub struct Line {
    /// `env rm`. Its last word may have other names after it: `env rm|delete|remove`.
    name: &'static str,
    /// What comes after the name. `<x>` has to be there and `[x]` doesn't, and `..` after the last
    /// one stands for as many as you like. `--x` at the end is the option that one word more was
    /// meant to be, as in `shadow log main 5`.
    words: &'static str,
    /// Its options. In capitals: those of a group in GROUPS.
    flags: &'static str,
}

const fn line(name: &'static str, words: &'static str, flags: &'static str) -> Line {
    Line { name, words, flags }
}

/// In a debug build, reading an option that isn't here for its command panics.
const LINES: &[Line] = &[
    line("init", "", "no-dev no-std no-agents no-app"),
    line("clone", "<org>/<project> [folder]", ""),
    line("dev", "[file]..", "port host config db empty grant"),
    line("save", "[file]..", "SAVE"),
    line("edit", "[file]..", "SAVE"),
    line("pull", "[file]..", "all"),
    line("rename", "<old> <new>", "intent"),
    line("delete", "<name>|<file>..", "intent"),
    line("ls", "[text]", "all long"),
    line("view", "<name>..", ""),
    line("deps", "<name>", ""),
    line("callers", "<name>", ""),
    line("pack", "<name> --budget", "budget"),
    line("find", "<query>..", "env"),
    line("scratch", "[name]..", "find env callers out"),
    line("doc", "[name]", "list md check out title app openapi"),
    line("guide", "[words]..", ""),
    line("explain", "[code|lint]", ""),
    line("hash", "[file]", ""),
    line("run", "<name> [args]..", "config"),
    line("eval", "<code>..", "config"),
    line("repl", "", "config"),
    line("call", "<env> <function> [args]..", "grant data data-lease db config"),
    line("test", "[name]..", ""),
    // Changes and branches
    line("log", "[branch] --limit", "limit"),
    line("changes", "[branch] --limit", "limit"),
    line("branches", "--on", "all"),
    line("branch", "", "all"),
    line("branch ls", "--on", "all"),
    line("branch rm|delete|remove", "[branch]..", "merged"),
    line("branch restore", "[branch] [name]", ""),
    line("switch", "[branch]", "new"),
    line("fork", "[from] <new>", ""),
    line("merge", "<from> [into]", "into"),
    line("pick", "<change> --into", "into"),
    line("back-out", "<change>", "with-dependents"),
    line("diff", "<version> <version>", ""),
    // Requests
    line("request", "[id] [name]..", "env all"),
    line("request open", "[branch] [title]..", "into title description"),
    line("request ls", "", "state"),
    line("request show", "[id] [name]..", "env all"),
    line("request comment", "[id] <text>..", "env about"),
    line("request ask", "[id] <text>..", "env about"),
    line("request looks-good", "[id] [text]..", "env about"),
    line("request approve", "[id]", "env KEY"),
    line("request revise", "[id]", "env"),
    line("request merge", "[id]", "env"),
    line("request reject", "[id] [why]..", "env about"),
    line("request close", "[id] [text]..", "env about"),
    line("request reopen", "[id] [why]..", "env about"),
    line("requests", "[env|id] [name]..", "env all"),
    line("approve", "[id]", "env KEY"),
    line("comment", "[id] <text>..", "env about"),
    line("reject", "[id] [why]..", "env about"),
    line("reopen", "[id] [why]..", "env about"),
    // Environments
    line("env", "", ""),
    line("env ls", "", ""),
    line("env show", "<env>", "routes"),
    line("env create", "<env>", "like CONFIG RULE KEY"),
    line("env set", "<env> --approvals", "CONFIG unroute no-router unschedule RULE KEY"),
    line("env finish", "<env> <request>", ""),
    line("env rm|delete|remove", "<env>", "force"),
    line("secret", "", ""),
    line("secret ls", "[env]", ""),
    line("secret set", "<env> <name>", "for"),
    line("secret rm|delete", "<env> <name>", ""),
    line("secret keygen", "<env>", "force"),
    line("schedules", "[env]", "data db"),
    line("jobs", "[env]", "data db"),
    line("jobs retry", "<env> <n>", "data db"),
    line("jobs drop", "<env> <n|function>", "data db"),
    line("workflows", "[env]", "data db"),
    line("workflows cancel", "<env> <run>", "data db"),
    line("gc", "[env]", "events files dry-run data db"),
    line("check", "[env] --from", "from PROMOTE"),
    line("promote", "[env] --from", "from PROMOTE notify"),
    line("forward", "<env> --to", "to PROMOTE notify"),
    line("rollback", "<env> --to", "to notify data db"),
    line(
        "serve",
        "[env]",
        "port host data keep data-lease db config tls-cert tls-key no-background jobs request-memory log client-ip-header secure-cookies \
         env-key-file objects master-key-file code-store code-store-objects code-store-packs gc-every machine-id usage-webhook \
         own-buckets-allow-http own-buckets-allow-private",
    ),
    // Who approves
    line("key use", "<name> <file>", ""),
    line("trust", "", ""),
    line("trust show", "", ""),
    line("trust init", "", "human dev key threshold"),
    line("trust env", "<env> --approvals", "RULE KEY"),
    line("trust branch", "<branch> --approvals", "approvals always not-initiator off KEY"),
    line("trust add-key", "<name>", "KEY"),
    line("trust revoke", "<key|name>", "reason KEY"),
    line("trust pending", "", ""),
    line("trust sign", "<id>", "KEY"),
    line("trust hub|gate", "[key]", "next none KEY"),
    line("trust algorithms", "", "human agent hub retire distrust allow require-post-quantum any KEY"),
    line("agent enroll", "<name>", "scopes ttl KEY"),
    // Lints, libraries, tools
    line("fix", "<file>", "maybe holes dry-run LINTS"),
    line("lint", "[file]", "LINTS"),
    line("lint list", "", "LINTS"),
    line("lint set", "<lint|group|all> <allow|warn|deny>", ""),
    line("lint reset", "<lint|group|all>", ""),
    line("lint allow", "<lint>", "in reason"),
    line("lib", "", ""),
    line("lib ls", "", ""),
    line("lib add", "<owner/name>", "version allow require-human registry"),
    line("lib show", "<alias|owner/name>", "version registry"),
    line("lib diff", "<alias>..", "version allow registry"),
    line("lib upgrade", "<alias>..", "version allow dry-run registry"),
    line("lib remove", "<alias>", ""),
    line("lib test", "<alias>", ""),
    line("lib verify", "", ""),
    line("lib name", "[owner/name]", ""),
    line("lib publish", "<owner/name> <version>", "key handoff-key notes registry"),
    line("lib propose", "<owner/name> <version>", "notes registry"),
    line("lib proposed", "[owner/name] [version]", "withdraw registry"),
    line("lib handover", "<owner/name>", "key registry"),
    line("lib search", "[text]..", "registry"),
    line("mcp", "", ""),
    line("lsp", "", ""),
    // `store` is also the old name of what runs a Hub.
    line("store verify", "[folder]", ""),
    line("store rehash", "", "to dry-run"),
    line("store upgrade", "[folder|bucket]", "force"),
    line("store repack", "[folder|bucket]", "grace"),
    line("store info", "[folder|bucket]", ""),
    line("store serve", "", "SERVICE"),
    line("store token", "<principal>", "dir scopes env"),
    line("store check", "[bucket]", ""),
    // A Hub
    line("hub", "", ""),
    line("hub login", "[address]", "force"),
    line("hub logout", "", ""),
    line("hub me|whoami", "", ""),
    line("hub sessions", "", ""),
    line("hub sessions rm", "<id>", ""),
    line("hub project", "", ""),
    line("hub project ls", "", ""),
    line("hub project create", "[name]", "link no-link"),
    line("hub project public|private", "<org>/<project>", ""),
    line("hub project import", "<org>/<project>", "from from-dir force dir objects HUB_ENV"),
    line("hub project delete", "<org>/<project>", "yes OPERATOR"),
    line("hub use", "<org>/<project>", "bring leave"),
    line("hub open", "[<org>/<project>]", ""),
    line("hub token", "<principal>", "dir scopes env project OPERATOR HUB_ENV"),
    line("hub token create", "[<org>/<project>] <agent:x|runtime:x>", "project scopes env"),
    line("hub token ls", "[<org>/<project>]", "project"),
    line("hub token rm", "[<org>/<project>] <id>", "project"),
    line("hub org create", "<name>", ""),
    line("hub org show", "<name>", ""),
    line("hub org delete", "<name>", "yes OPERATOR"),
    line("hub member add", "<org> <handle>", "role"),
    line("hub member rm", "<org> <handle>", ""),
    line("hub invite", "[org]", "org role days note public-url OPERATOR HUB_ENV"),
    line("hub invite ls", "[org]", "OPERATOR"),
    line("hub invite rm", "<id>", "OPERATOR"),
    line("hub registry", "<public|org>", ""),
    line("hub bucket set", "<org>/<project> <address>", ""),
    line("hub bucket show", "<org>/<project>", ""),
    line("hub bucket rm", "<org>/<project>", ""),
    line("hub server", "", "env project"),
    line("hub server ls", "", "env project"),
    line("hub server add", "[user@host]", "env project ssh-key no-service JOIN"),
    line("hub server update", "<user@host>", "ssh-key"),
    line("hub server rm", "<name>", "env project"),
    line("hub join", "<token>", "hub no-service JOIN"),
    line("hub serve", "", "SERVICE"),
    line("hub check", "[bucket]", ""),
    line("hub operator rotate", "", "OPERATOR HUB_ENV"),
    line("hub plan", "<org> <plan>", "OPERATOR HUB_ENV"),
    line("help", "[command]..", ""),
];

/// Options that go together.
const GROUPS: &[(&str, &str)] = &[
    ("LINTS", "allow warn deny"),
    // Saving, and with --promote what a promote takes too.
    ("SAVE", "intent base replace promote one-way drop-pending notify data db LINTS"),
    ("PROMOTE", "grant one-way drop-pending data db"),
    // What an environment may do and serves, and what changes to it need.
    ("CONFIG", "grant route router schedule request-steps job-steps"),
    ("RULE", "approvals min strict approve writes irreversible-min not-initiator rollback relaxed off"),
    // Who signs an approval here, instead of with a passkey on the Hub.
    ("KEY", "key by"),
    // A server that joins a Hub.
    ("JOIN", "name port host db data config client-ip-header dir env-key-file force"),
    // The service in front of one store.
    ("SERVICE", "dir port host public-url objects no-memory gc-every env-objects packs tls-cert tls-key trust-root admin-token-file print-setup-link"),
    // Shadow Hub's operator, over its API or in the environment that it runs in.
    ("OPERATOR", "operator-token-file hub-url"),
    ("HUB_ENV", "hub-env data data-lease db config"),
];

fn add_flags(named: &'static str, to: &mut Vec<&'static str>) {
    for f in named.split_whitespace() {
        match GROUPS.iter().find(|g| g.0 == f) {
            Some((_, group)) => add_flags(group, to),
            None if to.contains(&f) => {}
            None => to.push(f),
        }
    }
}

impl Line {
    fn names(&self) -> impl Iterator<Item = &'static str> {
        self.name.split(' ')
    }

    /// How many words of `pos` its name begins with, and whether that is all of the name.
    fn meets(&self, pos: &[String]) -> (usize, bool) {
        let met = self.names().zip(pos).take_while(|(name, word)| name.split('|').any(|n| n == *word)).count();
        (met, met == self.names().count())
    }

    /// Whether its name begins with these words, or is one of the commands that they stand for.
    pub fn is_under(&self, words: &[String]) -> bool {
        self.meets(words).0 == words.len()
    }

    /// `env rm`: what it is called, without its other names.
    pub fn command(&self) -> String {
        self.names().map(first).collect::<Vec<_>>().join(" ")
    }

    /// `shadow env rm <env>`.
    pub fn usage(&self) -> String {
        let words = self.args().collect::<Vec<_>>();
        format!("shadow {}{}{}", self.command(), if words.is_empty() { "" } else { " " }, words.join(" "))
    }

    /// The words that come after its name.
    pub fn args(&self) -> impl Iterator<Item = &'static str> {
        self.words.split_whitespace().filter(|w| !w.starts_with("--"))
    }

    /// How many words it can't do without, and how many it takes at most.
    pub fn takes_words(&self) -> (usize, usize) {
        let any = self.args().last().is_some_and(|w| w.ends_with(".."));
        (self.args().filter(|w| w.starts_with('<')).count(), if any { usize::MAX } else { self.args().count() })
    }

    /// The option that one word more was meant to be.
    pub fn one_more(&self) -> Option<&'static str> {
        self.words.split_whitespace().find_map(|w| w.strip_prefix("--"))
    }

    pub fn flags(&self) -> Vec<&'static str> {
        let mut all = vec![];
        add_flags(self.flags, &mut all);
        all
    }
}

/// `rm` of `rm|delete|remove`.
fn first(names: &'static str) -> &'static str {
    names.split('|').next().unwrap_or(names)
}

/// What the words of a command line begin with.
pub struct Named {
    /// How many of them name the command.
    pub len: usize,
    /// None: this is no command by itself, only its subcommands are.
    pub line: Option<&'static Line>,
    /// What can come next: the subcommands.
    pub below: Vec<&'static str>,
}

/// The command that they name, or as much of one as is there. None: there is no such command.
pub fn named(pos: &[String]) -> Option<Named> {
    let len = LINES.iter().map(|l| l.meets(pos).0).max().filter(|n| *n > 0)?;
    let line = LINES.iter().find(|l| l.meets(pos) == (len, true));
    let mut below = vec![];
    for l in LINES.iter().filter(|l| l.meets(pos) == (len, false)) {
        let next = first(l.names().nth(len).unwrap_or_default());
        if !below.contains(&next) {
            below.push(next);
        }
    }
    Some(Named { len, line, below })
}

/// What can come after `cmd`: `ls`, `set`, `rm` and `keygen` for `secret`.
pub fn verbs(cmd: &str) -> Vec<&'static str> {
    named(&cmd.split(' ').map(str::to_string).collect::<Vec<_>>()).map(|n| n.below).unwrap_or_default()
}

/// Whether `cmd` has this subcommand, also by another of its names: `delete` for `rm`.
pub fn has(cmd: &str, verb: &str) -> bool {
    let words: Vec<String> = cmd.split(' ').chain([verb]).map(str::to_string).collect();
    LINES.iter().any(|l| l.is_under(&words))
}

/// The commands that begin with these words: `env` itself and all of its subcommands.
pub fn under(words: &[String]) -> impl Iterator<Item = &'static Line> {
    LINES.iter().filter(move |l| l.is_under(words))
}

/// The commands that an entry of the help tells about, without its `shadow `. One may hold several,
/// and a later one leaves out what it shares with the one before: `hub login <address> | logout`.
pub fn told_in(entry: &str) -> Vec<&'static Line> {
    let syntax = entry.split("  ").next().unwrap_or_default();
    let (mut told, mut before): (Vec<&Line>, Vec<String>) = (vec![], vec![]);
    for part in syntax.split(" | ") {
        // `env [ls]` is `env` and `env ls`, and `project public|private` is two of them as well.
        let least = part.split(" [").next().unwrap_or(part);
        for some in [least, &part.replace(['[', ']'], "")] {
            let words: Vec<Vec<&str>> = some.split_whitespace().map(|w| w.split('|').collect()).collect();
            for i in 0..words.iter().map(Vec::len).max().unwrap_or(0) {
                let own: Vec<String> = words.iter().map(|w| w[i.min(w.len() - 1)].to_string()).collect();
                let shared = |n: usize| {
                    let all = [&before[..n], &own].concat();
                    let named = named(&all)?;
                    Some((named.len.saturating_sub(n), named.line, all[..named.len].to_vec()))
                };
                // As much of its words as can be names a command. What names none is about the one before.
                let Some((_, line, name)) = (0..=before.len()).filter_map(shared).max_by_key(|s| s.0) else { continue };
                if let Some(l) = line.filter(|l| !told.iter().any(|t| std::ptr::eq(*t, *l))) {
                    told.push(l);
                }
                before = name;
            }
        }
    }
    told
}

/// The options of a command and of all its subcommands. None: there is no such command.
pub fn flags_of(cmd: &str) -> Option<Vec<&'static str>> {
    let (mut all, mut known) = (vec![], false);
    for l in under(&[cmd.to_string()]) {
        known = true;
        add_flags(l.flags, &mut all);
    }
    known.then_some(all)
}

/// The first word of each.
pub fn all() -> Vec<String> {
    let mut all: Vec<String> = LINES.iter().filter_map(|l| l.names().next()).map(str::to_string).collect();
    all.dedup();
    all
}

/// The commands, or the one that these words name, each with its subcommands and options: what
/// `shadow help all --json` prints, and what 1.x keeps (docs/compatibility.md).
pub fn listing(asked: &[String]) -> Value {
    let asked = &asked[..named(asked).map_or(0, |n| n.len)];
    let mut names: Vec<String> = under(asked).filter_map(|l| l.names().next()).filter(|c| *c != "help").map(str::to_string).collect();
    names.sort();
    names.dedup();
    let command = |c: String| {
        let words = if asked.is_empty() { std::slice::from_ref(&c) } else { asked };
        let mut flags = vec![];
        under(words).for_each(|l| add_flags(l.flags, &mut flags));
        let lines: Vec<Value> = under(words).map(|l| json!({ "name": l.command(), "usage": l.usage(), "flags": l.flags() })).collect();
        let below = named(std::slice::from_ref(&c)).map(|n| n.below);
        json!({ "name": c, "subcommands": below, "flags": flags, "lines": lines })
    };
    json!({ "commands": names.into_iter().map(command).collect::<Vec<_>>(), "flags": COMMON })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::flags::check;
    use crate::libcli::LIB_HELP;
    use crate::{HELP, parse_args};
    use regex::Regex;
    use std::path::{Path, PathBuf};
    use std::sync::LazyLock;

    fn words(line: &str) -> Vec<String> {
        line.split(' ').map(str::to_string).collect()
    }

    #[test]
    fn the_listing_has_each_command_with_its_flags() {
        let every = listing(&[]);
        assert_eq!(every["commands"].as_array().unwrap().len(), all().len() - 1, "all but `help`");
        let rename = json!({ "name": "rename", "usage": "shadow rename <old> <new>", "flags": ["intent"] });
        assert_eq!(listing(&words("rename"))["commands"], json!([{ "name": "rename", "subcommands": [], "flags": ["intent"], "lines": [rename] }]));
        assert_eq!(listing(&words("jobs"))["commands"][0]["subcommands"], json!(["retry", "drop"]));
        // Of a subcommand, only what that takes. A word that names none is an argument of the command.
        let env = |line: &str| listing(&words(line))["commands"][0].clone();
        assert_eq!((&env("env show")["flags"], &env("env rm prod")["flags"]), (&json!(["routes"]), &json!(["force"])));
        assert_eq!(env("env prod"), env("env"));
    }

    fn told(entry: &str) -> Vec<String> {
        told_in(entry).iter().map(|l| l.command()).collect()
    }

    #[test]
    fn an_entry_of_the_help_can_tell_about_several_commands() {
        assert_eq!(told("view <name> | deps <name>  what it says"), ["view", "deps"]);
        assert_eq!(told("hub login <address> [--force] | logout | sessions [rm <id>]"), ["hub login", "hub logout", "hub sessions", "hub sessions rm"]);
        assert_eq!(told("hub project ls | project public|private <org>/<project>"), ["hub project ls", "hub project public"]);
        assert_eq!(
            told("hub org create|show <name> | member add|rm <org> | invite <org>"),
            ["hub org create", "hub org show", "hub member add", "hub member rm", "hub invite"]
        );
        assert_eq!(told("branch rm <branch>.. | rm --merged   delete these"), ["branch rm"]);
        assert_eq!(told("trust hub ed25519:<key> | --next | --none"), ["trust hub"]);
    }

    /// Every command is in the help, and takes all that the help shows for it.
    #[test]
    fn the_help_and_the_commands_agree() {
        let flag = Regex::new(r"(?:^|[\s\[(`])--([a-z][a-z-]*)").unwrap();
        let (mut entry, mut shown): (Vec<&Line>, Vec<String>) = (vec![], vec![]);
        for l in HELP.lines().chain(LIB_HELP.lines()) {
            if let Some(e) = l.strip_prefix("  shadow ") {
                entry = told_in(e);
                assert!(!entry.is_empty(), "no command: {l}");
                shown.extend(entry.iter().map(|l| l.command()));
            } else if !l.starts_with("   ") {
                entry.clear();
            }
            for f in flag.captures_iter(l).map(|c| c.get(1).unwrap().as_str()) {
                assert!(entry.is_empty() || COMMON.contains(&f) || entry.iter().any(|l| l.flags().contains(&f)), "no command of this entry takes --{f}: {l}");
            }
        }
        // These do the same as one that the help tells about.
        let same = [
            "branch",
            "branch ls",
            "hub project",
            "hub server",
            "request",
            "request approve",
            "request reject",
            "request reopen",
            "trust show",
            "lib",
            "store serve",
            "store token",
            "store check",
            "help",
        ];
        let missing: Vec<String> = LINES.iter().map(|l| l.command()).filter(|c| !shown.contains(c) && !same.contains(&c.as_str())).collect();
        assert_eq!(missing, [""; 0], "the help doesn't tell about these");
    }

    /// The words of a line for a shell, up to a pipe, a redirection or the next command.
    fn shell_words(line: &str) -> Vec<String> {
        let (mut out, mut word, mut quote): (Vec<String>, Option<String>, Option<char>) = (vec![], None, None);
        let mut chars = line.chars().peekable();
        while let Some(c) = chars.next() {
            match (quote, c) {
                (Some(q), c) if q == c => quote = None,
                (None, '\'' | '"') => (quote, word) = (Some(c), Some(word.unwrap_or_default())),
                (None, '\\') => word = Some(word.unwrap_or_default() + &chars.next().map(String::from).unwrap_or_default()),
                (None, c) if c.is_whitespace() => out.extend(word.take()),
                (None, '|' | ';' | '&' | '>' | '#' | ')') if word.is_none() => return out,
                (None, ';' | ')') => break,
                (_, c) => word = Some(word.unwrap_or_default() + &c.to_string()),
            }
        }
        out.extend(word);
        out
    }

    /// What is wrong with a command that a text shows. Nothing, if it only leaves words out.
    fn wrong(line: &str) -> Option<String> {
        static MORE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(\w)\{[^{}]*\}").unwrap());
        static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{[^{}]*\}|<[^<>]*>").unwrap());
        let line = match line.matches('"').count() % 2 {
            // It is part of a text in quotes, which ends here.
            1 => line.rsplit_once('"')?.0,
            _ => line,
        };
        // `{name}`, `<env>` and `[file]..` stand for a word, and `pull{all}` for more of them.
        let line = WORD.replace_all(&MORE.replace_all(line, "$1"), "x").replace(['[', ']'], "");
        let words = shell_words(line.split("  ").next()?).into_iter().filter(|w| !matches!(&**w, ".." | "…" | "..."));
        // The help writes `org create|show` for two commands.
        let words: Vec<String> = words.map(|w| w.split('|').next().unwrap_or_default().to_string()).collect();
        let a = parse_args(&words);
        let cmd = a.pos.first()?;
        if a.has("version") || matches!(&**cmd, "x" | "help" | "version") {
            return None;
        }
        if named(&a.pos).is_none() {
            return Some(format!("unknown command `{cmd}`"));
        }
        check(&a).err().map(|e| e.text.clone()).filter(|e| !e.contains("` needs ") && !e.contains("no use for `x"))
    }

    fn files(dir: &Path, kinds: &[&str], out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let (path, name) = (e.as_ref().unwrap().path(), e.unwrap().file_name().into_string().unwrap());
            if path.is_dir() && !matches!(&*name, "target" | "node_modules" | "corpus" | "tests" | ".git" | ".shadow") {
                files(&path, kinds, out);
            } else if kinds.iter().any(|k| name.ends_with(k)) {
                out.push(path);
            }
        }
    }

    /// Nobody is told to run what would be refused: neither by a message, nor by the docs.
    #[test]
    fn every_command_that_is_shown_is_one() {
        let top = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
        let mut all = vec![];
        files(&top, &[".md", ".rs", ".shd", ".sh", ".yml", ".ps1"], &mut all);
        let shown = Regex::new(r"(?m)(?:^\s*(?:\$ )?|`|&& |\$\()shadow ([a-z][^`\n]*)").unwrap();
        let (comment, goes_on) = (Regex::new(r"(?m)^\s*//.*$").unwrap(), Regex::new(r"\\\n\s*").unwrap());
        let (mut n, mut bad) = (0, vec![]);
        for path in all {
            let mut text = std::fs::read_to_string(&path).unwrap();
            if path.extension().is_some_and(|e| e == "rs") {
                text = comment.replace_all(text.split("#[cfg(test)]").next().unwrap(), "").replace("\\\"", "\"");
            }
            for c in shown.captures_iter(&goes_on.replace_all(&text, " ").replace("\\|", "|")) {
                n += 1;
                // The guide shows what a typing mistake looks like.
                if let Some(e) = wrong(&c[1]).filter(|_| &c[1] != "promte") {
                    bad.push(format!("{}: shadow {}\n    {e}", path.strip_prefix(&top).unwrap().display(), &c[1]));
                }
            }
        }
        assert!(n > 900, "only {n} commands found");
        assert!(bad.is_empty(), "{}", bad.join("\n"));
    }
}
