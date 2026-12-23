//! What a command prints to: with color or without, for whom, and how wide. Nothing that somebody
//! wrote changes what else a terminal shows, or tells the agent that reads it what no person sees.

use crate::workspace::Workspace;
use shadow_core::text::{plain, shows_nothing};
use shadow_deploy::look::Look;
use std::borrow::Cow;
use std::io::IsTerminal;

// All of this crate prints with these, in place of the standard ones of the same names.
#[allow(unused_macros)]
macro_rules! print {
    ($($t:tt)*) => { $crate::term::print(&format!($($t)*)) };
}
macro_rules! println {
    () => { $crate::term::print("\n") };
    ($($t:tt)*) => { $crate::term::print(&(format!($($t)*) + "\n")) };
}
macro_rules! eprint {
    ($($t:tt)*) => { $crate::term::eprint(&format!($($t)*)) };
}
macro_rules! eprintln {
    () => { $crate::term::eprint("\n") };
    ($($t:tt)*) => { $crate::term::eprint(&(format!($($t)*) + "\n")) };
}

/// Every color that Shadowlang sets: that of [`Look`], of errors, docs and diffs.
const COLORS: [&str; 20] =
    ["0", "1", "2", "3", "4", "22", "31", "32", "33", "36", "39", "1;31", "1;32", "1;33", "1;34", "1;36", "38;5;68", "38;5;71", "38;5;168", "38;5;172"];

pub fn print(text: &str) {
    std::print!("{}", shown(text, stdout_color()));
}

pub fn eprint(text: &str) {
    std::eprint!("{}", shown(text, stderr_color()));
}

/// The value that a program gave. A file or another program gets every byte as it is.
pub fn value(text: &str) {
    if std::io::stdout().is_terminal() { println!("{text}") } else { std::println!("{text}") }
}

/// The color that Shadowlang sets, and the rest as nothing but text. Titles, names, docs, logs and
/// the rows of a table can come from anybody.
fn shown(s: &str, color: bool) -> Cow<'_, str> {
    if !s.contains(shows_nothing) {
        return s.into();
    }
    let (mut out, mut from) = (String::with_capacity(s.len()), 0);
    for (at, start) in s.match_indices("\x1b[") {
        let code = &s[at + start.len()..];
        let Some(ours) = COLORS.iter().find(|c| code.strip_prefix(**c).is_some_and(|rest| rest.starts_with('m'))).filter(|_| color) else { continue };
        let end = at + start.len() + ours.len() + 1;
        out.push_str(&plain(&s[from..at]));
        out.push_str(&s[at..end]);
        from = end;
    }
    out.push_str(&plain(&s[from..]));
    out.into()
}

/// A terminal shows color unless it can't or its user has said no (https://no-color.org).
fn color(terminal: bool) -> bool {
    let var = std::env::var_os;
    terminal && var("NO_COLOR").is_none_or(|v| v.is_empty()) && var("TERM").is_none_or(|t| t != "dumb")
}

/// Whether what a command answers shows color.
pub fn stdout_color() -> bool {
    color(std::io::stdout().is_terminal())
}

/// Whether what it says beside that does: what it asks and waits for, warnings and errors.
pub fn stderr_color() -> bool {
    color(std::io::stderr().is_terminal())
}

fn columns() -> usize {
    terminal_size::terminal_size().map_or(80, |(w, _)| w.0.into())
}

/// How the answer of a command looks to whoever ran it.
pub fn look(ws: &Workspace) -> Look {
    Look { color: stdout_color(), me: Some(ws.identity.clone()), columns: std::io::stdout().is_terminal().then(columns), branch: Some(ws.branch().into()) }
}

/// The same where it doesn't matter who that is or how wide their terminal.
pub fn answer() -> Look {
    Look { color: stdout_color(), ..Look::default() }
}

/// A version in what a command answers: `■ keen-meadow 29cf17`.
pub fn version(ns: &str) -> String {
    answer().version(ns)
}

/// How what it says beside that looks.
pub fn aside() -> Look {
    Look { color: stderr_color(), me: None, columns: std::io::stderr().is_terminal().then(columns), branch: None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_terminal_gets_our_color_and_everybody_elses_words() {
        let look = Look { color: true, ..Look::default() };
        let ours = [
            look.bold("a"),
            look.dim("a"),
            look.red("a"),
            look.green("a"),
            look.yellow("a"),
            look.cyan("a"),
            "sh2_01020300 sh2_01020301 sh2_01020302 sh2_01020303".split(' ').map(|v| look.version(v)).collect(),
        ];
        for line in ours {
            assert!(line.contains('\x1b') && shown(&line, true) == line, "{line:?}");
        }
        let told = format!("{} \x1b[2J\x1b[8mhidden\x1b]0;title\x07 \u{202e}ko\n", look.green("✓"));
        assert_eq!(shown(&told, true), format!("{} \\u001b[2J\\u001b[8mhidden\\u001b]0;title\\u0007 \\u202eko\n", look.green("✓")));
        assert_eq!(shown("\x1b[32mok\x1b[0m\n", false), "\\u001b[32mok\\u001b[0m\n");
        assert_eq!(shown("\x1b[32\x1b[\x1b[1m\x1b[1", true), "\\u001b[32\\u001b[\x1b[1m\\u001b[1");
        assert_eq!(shown("\x1b[2mhi\u{200b}\x1b[0m\n", true), "\x1b[2mhi\\u200b\x1b[0m\n");
        assert_eq!(shown("👩\u{200d}👧 ❤\u{fe0f}\r\n", true), "👩\u{200d}👧 ❤\u{fe0f}\r\n");
        assert!(matches!(shown("今日は\tשלום\n", true), Cow::Borrowed(_)));
    }
}
