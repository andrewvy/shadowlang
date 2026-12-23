//! What a server writes to stderr while it runs: its log, and what the command that started it has
//! to say.

use crate::term::aside;
use crate::workspace::{Error, R, env_var, err_help};
use crate::{Args, flags};
use shadow_core::log::{Level, Line, Log};
use shadow_deploy::look::Look;
use shadow_deploy::util::iso_now;

/// What `shadow serve` writes, in the form that `--log` names.
pub struct Output {
    json: bool,
    /// About the environment that it serves.
    pub log: Log,
}

impl Output {
    pub fn of(a: &Args, env: &str) -> R<Output> {
        let json = match a.flag("log") {
            None | Some("text") => false,
            Some("json") => true,
            Some(other) => return Err(err_help("usage", format!("a server doesn't write its log as `{other}`"), "S0801", &["`--log json` or `--log text`"])),
        };
        Ok(Output { json, log: if json { programs() } else { people() }.about("env", env) })
    }

    /// What the command says on its own behalf: as every command does, or as a line of the log for programs.
    pub fn note(&self, text: &str) {
        if self.json { self.log.info(text.trim()) } else { eprintln!("{text}") }
    }

    /// How it looks.
    pub fn look(&self) -> Look {
        if self.json { Look::default() } else { aside() }
    }
}

/// `INFO `, `WARN ` or `ERROR`.
fn level(look: &Look, of: Level) -> String {
    let name = format!("{:5}", of.name().to_uppercase());
    match of {
        Level::Info => name,
        Level::Warn => look.yellow(&name),
        Level::Error => look.red(&name),
    }
}

/// `2026-12-23T18:05:12.345Z ERROR live: GET / failed (error 1f, #0a1b): too late`.
fn people() -> Log {
    let look = aside();
    Log::new(move |line| eprintln!("{} {} {}", look.dim(&iso_now()), level(&look, line.level), line.said()))
}

/// One JSON object per line.
fn programs() -> Log {
    Log::new(|line| eprintln!("{}", line.json(&iso_now())))
}

/// The lines without a time, for a command that ends by itself.
pub fn plainly() -> Log {
    let look = aside();
    Log::new(move |line| eprintln!("{}", unless_info(&look, line.level, line.said())))
}

/// What the app says, for whoever runs it by hand.
pub fn by_app(look: &Look, line: &Line) -> String {
    unless_info(look, line.level, Line { about: None, ..line.clone() }.said())
}

/// A line that begins with its level, if that is worth a look.
fn unless_info(look: &Look, of: Level, said: String) -> String {
    if of == Level::Info { said } else { format!("{} {said}", level(look, of)) }
}

/// Why `shadow serve` ended, if its log is for programs. Else it is told as every command's error is.
pub fn ended(a: &Args, e: &Error) -> bool {
    let of_serve = a.pos.first().is_some_and(|cmd| cmd == "serve");
    let json = of_serve && flags::with_variables(a, &["log"], env_var).flag("log") == Some("json");
    if json {
        let help: Vec<&str> = e.help.iter().map(|h| h.message.as_str()).collect();
        let line = Line::new(Level::Error, &e.text);
        programs().write(if help.is_empty() { line } else { line.with("help", help) });
    }
    json
}
