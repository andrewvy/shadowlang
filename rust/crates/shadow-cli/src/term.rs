//! What a command prints to: with color or without, for whom, and how wide.

use crate::workspace::Workspace;
use shadow_deploy::look::Look;
use std::io::IsTerminal;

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
    Look { color: stdout_color(), me: Some(ws.identity.clone()), columns: std::io::stdout().is_terminal().then(columns) }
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
    Look { color: stderr_color(), me: None, columns: std::io::stderr().is_terminal().then(columns) }
}
