//! Holds a command line to what its command takes (`commands`), before the command does anything.

use crate::Args;
use crate::commands::{self, Line, flags_of};
use crate::switch::slipped;
use crate::workspace::{R, err, err_help};
use shadow_core::error::ShadowError;
use shadow_core::text::{line, start};
use shadow_lang::diagnostics::close_matches;

/// What every command takes: the branch, who acts, how to answer, and how to wait for an approval.
pub const COMMON: &[&str] = &["on", "as", "json", "help", "version", "wait", "no-wait", "no-browser"];

/// Flags that are gone, and what took their place.
const GONE: &[(&str, &str)] =
    &[("approve-as", "a name is no approval. Where a change needs one, `shadow promote` makes a request, and a person approves it with a passkey")];

/// What people call one of ours, from other tools or from another command.
const OTHER_NAMES: &[(&str, &str)] = &[
    ("branch", "on"),
    ("message", "intent"),
    ("am", "intent"),
    ("identity", "as"),
    ("output", "out"),
    ("allow", "grant"),
    ("c", "new"),
    ("create", "new"),
    ("to", "from"),
    ("to", "into"),
    ("from", "to"),
    ("base", "into"),
    ("body", "description"),
    ("m", "title"),
    ("message", "title"),
    ("min", "approvals"),
    ("n", "limit"),
    ("a", "all"),
    ("f", "force"),
    ("p", "port"),
    ("y", "yes"),
    ("yes", "force"),
    ("relaxed", "off"),
    ("hub-store", "code-store"),
    ("hub-store-objects", "code-store-objects"),
    ("hub-store-packs", "code-store-packs"),
];

/// Flags of other tools that are commands here.
const COMMANDS_HERE: &[(&str, &[&str], &str)] = &[("branch", &["d", "D", "delete"], "`shadow branch rm <branch>` deletes one")];

/// Commands that say themselves what is missing, and where to find it.
const SAY_WHAT_IS_MISSING: &[&str] = &["env", "secret", "trust", "hub use", "hub join"];

/// The variable that sets an option of `shadow serve`: SHADOW_CLIENT_IP_HEADER for `--client-ip-header`.
pub fn variable(flag: &str) -> String {
    format!("SHADOW_{}", flag.to_uppercase().replace('-', "_"))
}

/// The options that can be variables: all of `shadow serve` but the settings, whose names are
/// SHADOW_CONFIG_<name>.
pub fn of_serve() -> Vec<&'static str> {
    flags_of("serve").unwrap_or_default().into_iter().filter(|f| *f != "config").collect()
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

/// Whether a command, or a subcommand of it, takes a flag. `shadow store` is also the old name of
/// `shadow hub`, whose code reads what it takes.
pub fn takes(cmd: &str, flag: &str) -> bool {
    COMMON.contains(&flag) || flags_of(cmd).is_none_or(|f| f.contains(&flag)) || (cmd == "store" && takes("hub", flag))
}

/// A command has no such subcommand.
pub fn no_verb(cmd: &str, other: &str) -> Box<ShadowError> {
    let help = match close_matches(other, &commands::verbs(cmd).iter().map(|v| v.to_string()).collect::<Vec<_>>()).first() {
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

/// Refuse what the command has no use for: an option or a word that it doesn't take, and an option
/// that is there without its value. And say which words are missing.
pub fn check(a: &Args) -> R<()> {
    let Some(named) = commands::named(&a.pos) else { return Ok(()) };
    let cmd = &a.pos[..named.len];
    // A word that is none of the subcommands. The command itself says so, as it knows what that
    // might be, and until then any option of its subcommands may be there.
    let next = a.pos.get(named.len).filter(|_| !named.below.is_empty());
    let unknown = next.filter(|_| named.line.is_none_or(|l| l.args().next().is_none()));
    let known = match named.line.filter(|_| unknown.is_none()) {
        Some(l) => l.flags(),
        None => flags_of(&cmd[0]).unwrap_or_default(),
    };
    options(a, &cmd.join(" "), &known)?;
    match (named.line, unknown) {
        (Some(_), Some(_)) => Ok(()),
        (Some(l), None) => words(l, &a.pos[named.len..], &named.below),
        (None, Some(other)) => Err(no_verb(&cmd.join(" "), other)),
        (None, None) => Err(which_one(cmd, &named.below)),
    }
}

/// The options that are there have to be among `known`, those that `cmd` takes.
fn options(a: &Args, cmd: &str, known: &[&'static str]) -> R<()> {
    let top = a.pos[0].as_str();
    let takes = |flag: &str| COMMON.contains(&flag) || known.contains(&flag);
    // As it was written, its name and its value.
    let long = a.flags.iter().map(|(k, v)| (k.as_str(), v.last().map(String::as_str).filter(|v| *v != "true")));
    let lints = a.lint_flags.iter().map(|(l, v)| (l.as_str(), Some(v.as_str())));
    let long = long.chain(lints).filter(|(k, _)| !takes(k)).map(|(k, v)| (format!("--{k}"), k, v));
    // `-m` would be taken for a name or a file. What `run` and `call` pass on may look like one, and so may code.
    let short = a.pos.iter().skip(1).filter(|p| !matches!(top, "run" | "call" | "eval") && is_short(p)).map(|p| (p.clone(), &p[1..], None));
    let shows = format!("`shadow help {cmd}` shows what it takes");
    if let Some((said, name, value)) = long.chain(short).min() {
        let value = value.map(|v| format!(" {}", quoted(v))).unwrap_or_default();
        let names_env = commands::under(&a.pos[..1]).any(|l| l.args().next().is_some_and(|w| w == "<env>" || w == "[env]"));
        let mut help = vec![];
        if let Some((_, instead)) = GONE.iter().find(|g| g.0 == name) {
            help.push(instead.to_string());
        } else if name == "env" && names_env {
            help.push(format!("the environment is an argument of its own: `shadow {cmd}{}`", if value.is_empty() { " <env>" } else { &value }));
        } else if let Some((.., here)) = COMMANDS_HERE.iter().find(|c| c.0 == top && c.1.contains(&name)) {
            help.push(here.to_string());
        } else if let Some((_, ours)) = OTHER_NAMES.iter().find(|n| n.0 == name && takes(n.1)) {
            help.push(format!("here it is `--{ours}{value}`"));
        } else if let Some(others) = who_takes(top, name) {
            help.push(others);
        } else if let Some(near) = close_matches(name, &COMMON.iter().chain(known).map(|f| f.to_string()).collect::<Vec<_>>()).first() {
            help.push(format!("a flag with a similar name exists: `--{near}`"));
        }
        help.push(shows);
        return Err(usage(format!("`shadow {cmd}` has no flag `{said}`"), &[], &help));
    }
    match a.bare.iter().min() {
        Some(k) => Err(usage(format!("`--{k}` needs a value"), &[], &[shows])),
        None => Ok(()),
    }
}

/// The subcommands that do take the flag.
fn who_takes(top: &str, flag: &str) -> Option<String> {
    let those: Vec<String> = commands::under(&[top.to_string()]).filter(|l| l.flags().contains(&flag)).map(|l| format!("`shadow {}`", l.command())).collect();
    match &those[..] {
        [] => None,
        [one] => Some(format!("{one} has it")),
        [many @ .., last] if many.len() < 3 => Some(format!("{} and {last} have it", many.join(", "))),
        _ => Some(format!("other `shadow {top}` commands have it")),
    }
}

/// There have to be as many words as the command takes. `below`: its subcommands.
fn words(l: &Line, words: &[String], below: &[&str]) -> R<()> {
    let (cmd, (least, most)) = (l.command(), l.takes_words());
    if words.len() < least {
        if SAY_WHAT_IS_MISSING.iter().any(|c| l.is_under(&c.split(' ').map(str::to_string).collect::<Vec<_>>())) {
            return Ok(());
        }
        let missing: Vec<String> = l.args().filter(|w| w.starts_with('<')).skip(words.len()).map(|w| format!("`{w}`")).collect();
        return Err(usage(format!("`shadow {cmd}` needs {}", missing.join(" and ")), &[l], &[format!("`shadow help {cmd}` says what it does")]));
    }
    // That a secret's value doesn't go on the command line, it says itself.
    if words.len() <= most || cmd == "secret set" {
        return Ok(());
    }
    // `shadow jobs rety prod 3`
    if below.iter().any(|b| slipped(&words[0], b)) {
        return Err(no_verb(&cmd, &words[0]));
    }
    let more = &words[most..];
    let mut help = vec![];
    if l.flags().contains(&more[0].as_str()) {
        help.push(format!("an option begins with two dashes: `--{}`", more[0]));
    } else if let Some(flag) = l.one_more().filter(|f| more.len() == 1 && (!NUMBERS.contains(f) || more[0].parse::<u32>().is_ok())) {
        help.push(format!("here it is `--{flag} {}`", quoted(&more[0])));
    }
    help.push(format!("`shadow help {cmd}` shows what it takes"));
    Err(usage(format!("`shadow {cmd}` has no use for `{}`", start(&line(&more.join(" ")), 60)), &[l], &help))
}

/// A command that is nothing by itself needs one of its subcommands.
fn which_one(cmd: &[String], below: &[&str]) -> Box<ShadowError> {
    let lines: Vec<&Line> = commands::under(cmd).collect();
    let (cmd, verbs) = (cmd.join(" "), below.iter().map(|v| format!("`{v}`")).collect::<Vec<_>>());
    let (which, does) = match &verbs[..] {
        [others @ .., last] if !others.is_empty() => (format!("{} or {last}", others.join(", ")), "each does"),
        _ => (verbs.join(""), "it does"),
    };
    usage(format!("`shadow {cmd}` needs {which}"), &lines, &[format!("`shadow help {cmd}` says what {does}")])
}

fn usage(text: String, lines: &[&Line], help: &[String]) -> Box<ShadowError> {
    let mut e = err_help("usage", text, "S0801", &help.iter().map(String::as_str).collect::<Vec<_>>());
    e.notes = lines.iter().map(|l| format!("usage: {}", l.usage())).collect();
    e
}

/// Options whose value is a number.
const NUMBERS: &[&str] = &["limit", "budget", "approvals"];

/// The number that a flag gives.
pub fn number<T: std::str::FromStr>(a: &Args, flag: &str) -> R<Option<T>> {
    let read = |v: &str| v.parse().map_err(|_| err("usage", format!("--{flag} takes a number, not {}", line(v))));
    a.flag(flag).map(read).transpose()
}

/// `-m`, `-am`: a dash and one or two letters.
fn is_short(p: &str) -> bool {
    p.strip_prefix('-').is_some_and(|r| (1..=2).contains(&r.len()) && r.chars().all(|c| c.is_ascii_alphabetic()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse_args;

    fn said(line: &str) -> String {
        let a = parse_args(&line.split(' ').map(str::to_string).collect::<Vec<_>>());
        match check(&a) {
            Ok(()) => String::new(),
            Err(e) => [e.text.clone()].into_iter().chain(e.notes.clone()).chain(e.help.iter().map(|h| h.message.clone())).collect::<Vec<_>>().join(" | "),
        }
    }

    #[test]
    fn a_flag_that_a_command_does_not_take_is_refused() {
        assert_eq!(
            said("promote --env prod"),
            "`shadow promote` has no flag `--env` | the environment is an argument of its own: `shadow promote prod` | `shadow help promote` shows what it takes"
        );
        assert_eq!(said("edit app.shd --branch fix"), "`shadow edit` has no flag `--branch` | here it is `--on fix` | `shadow help edit` shows what it takes");
        assert_eq!(said("branches -a"), "`shadow branches` has no flag `-a` | here it is `--all` | `shadow help branches` shows what it takes");
        assert_eq!(
            said("env set prod --allow Clock"),
            "`shadow env set` has no flag `--allow` | here it is `--grant Clock` | `shadow help env set` shows what it takes"
        );
        assert!(said("promote prod --onw-way").contains("a flag with a similar name exists: `--one-way`"));
        assert_eq!(said("edit app.shd --intent"), "`--intent` needs a value | `shadow help edit` shows what it takes");
        assert_eq!(said("lib add acme/text --allow --json"), "`--allow` needs a value | `shadow help lib add` shows what it takes");
    }

    /// What another command takes is of no use here, and doing without it isn't what was asked.
    #[test]
    fn a_flag_of_another_command_is_refused() {
        assert_eq!(
            said("promote prod --to wide"),
            "`shadow promote` has no flag `--to` | here it is `--from wide` | `shadow help promote` shows what it takes"
        );
        assert_eq!(
            said("merge wide --to release"),
            "`shadow merge` has no flag `--to` | here it is `--into release` | `shadow help merge` shows what it takes"
        );
        assert_eq!(
            said("env show prod --grant Db"),
            "`shadow env show` has no flag `--grant` | `shadow env create` and `shadow env set` have it | `shadow help env show` shows what it takes"
        );
        assert!(said("trust branch main --irreversible-min 2").contains(" | `shadow trust env` has it | "));
        assert!(said("hub token ls --hub-env hub").contains(" | other `shadow hub` commands have it | "));
    }

    #[test]
    fn a_flag_that_is_gone_says_what_took_its_place() {
        assert!(said("serve prod --hub-store /srv").contains(" | here it is `--code-store /srv` | "));
        for c in ["promote prod", "check prod", "save app.shd --promote"] {
            let out = said(&format!("{c} --approve-as human:morgan"));
            assert!(out.contains("has no flag `--approve-as` | a name is no approval. ") && out.contains("approves it with a passkey | "), "{out}");
        }
    }

    #[test]
    fn a_word_that_a_command_has_no_use_for_is_refused() {
        assert_eq!(
            said("env show prod staging"),
            "`shadow env show` has no use for `staging` | usage: shadow env show <env> | `shadow help env show` shows what it takes"
        );
        // What it was meant to be, where that is an option here.
        assert_eq!(
            said("log main 5"),
            "`shadow log` has no use for `5` | usage: shadow log [branch] | here it is `--limit 5` | `shadow help log` shows what it takes"
        );
        assert!(said("log main wide").starts_with("`shadow log` has no use for `wide` | usage: shadow log [branch] | `shadow help"));
        assert!(said("promote prod wide").contains(" | here it is `--from wide` | "));
        assert!(
            said("env set prod approvals 1")
                .contains("no use for `approvals 1` | usage: shadow env set <env> | an option begins with two dashes: `--approvals` | ")
        );
        assert!(said("branches wide").contains(" | usage: shadow branches | here it is `--on wide` | "));
        // A subcommand with a typing mistake, where the command takes other words too.
        assert_eq!(said("jobs rety prod 3"), "there is no `shadow jobs rety` | there is `shadow jobs retry`");
        // A value that got onto the command line gets no company: `secret set` says what to do.
        assert_eq!(said("secret set prod MAIL_KEY hunter2"), "");
    }

    #[test]
    fn a_word_that_is_missing_is_named() {
        assert_eq!(said("rename old"), "`shadow rename` needs `<new>` | usage: shadow rename <old> <new> | `shadow help rename` says what it does");
        assert!(said("hub bucket set").starts_with("`shadow hub bucket set` needs `<org>/<project>` and `<address>` | usage: "));
        assert_eq!(said("key"), "`shadow key` needs `use` | usage: shadow key use <name> <file> | `shadow help key` says what it does");
        assert_eq!(
            said("hub bucket"),
            "`shadow hub bucket` needs `set`, `show` or `rm` | usage: shadow hub bucket set <org>/<project> <address> | usage: shadow hub bucket show <org>/<project> | \
             usage: shadow hub bucket rm <org>/<project> | `shadow help hub bucket` says what each does"
        );
        assert_eq!(said("hub bucket sett"), "there is no `shadow hub bucket sett` | there is `shadow hub bucket set`");
        assert_eq!(said("agent add x"), "there is no `shadow agent add` | `shadow help agent` says what there is");
    }

    #[test]
    fn what_a_command_takes_goes_through() {
        for fine in [
            "edit app.shd --intent why --on fix --promote",
            "save app.shd -m why",
            "edit - --promote=prod --data tigris://b/x",
            "promote prod --no-wait --json",
            "promote --wait=10m",
            "run f -5 -x",
            "run f -m",
            "store upgrade --force",
            "nonsense --x",
            "lib add acme/text --version 0.1.0 --as t --allow Clock",
            "lint app.shd -D unused_variable --allow=todo",
            "hash -",
            "request 5 home hub.show --all",
            "env prod",
        ] {
            assert_eq!(said(fine), "", "{fine}");
        }
        let a = parse_args(&["save", "a.shd", "-m", "why not"].map(str::to_string));
        assert_eq!((a.flag("intent"), &a.pos[1..]), (Some("why not"), &["a.shd".to_string()][..]));
    }

    #[test]
    fn a_number_is_a_number() {
        let limit = |v: &str| number::<usize>(&parse_args(&["log", "--limit", v].map(str::to_string)), "limit").map_err(|e| e.text.clone());
        assert_eq!((limit("5"), limit("five")), (Ok(Some(5)), Err("--limit takes a number, not five".into())));
    }
}
