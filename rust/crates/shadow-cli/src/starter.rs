//! What the folder of a new project starts with.

use crate::saving::sources;
use crate::workspace::{R, err};
use shadow_deploy::look::{Look, table};
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write};
use std::path::Path;

/// A page to start from.
const APP: &str = include_str!("../data/app.shd");
/// What a coding agent needs to know to write Shadowlang.
const AGENTS: &str = include_str!("../data/AGENTS.md");

/// Write the page, where the folder has no code yet, and an AGENTS.md with a CLAUDE.md that includes
/// it. Files that are there stay as they are. Which ones it wrote.
pub fn write(store: &Path, app: bool, agents: bool) -> R<Vec<&'static str>> {
    // A store kept somewhere else (SHADOW_HOME) says nothing about where the project is.
    let Some(project) = store.parent().filter(|_| store.ends_with(".shadow")) else { return Ok(vec![]) };
    let write = |name: &str, text: &str| {
        let path = project.join(name);
        match OpenOptions::new().write(true).create_new(true).open(&path).and_then(|mut f| f.write_all(text.as_bytes())) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(err("io", format!("could not write {}: {e}", path.display()))),
        }
    };
    let mut wrote = vec![];
    if app && sources(project).is_empty() && write("app.shd", APP)? {
        wrote.push("app.shd");
    }
    if agents && write("AGENTS.md", AGENTS)? {
        wrote.push("AGENTS.md");
        if write("CLAUDE.md", "@AGENTS.md\n")? {
            wrote.push("CLAUDE.md");
        }
    }
    Ok(wrote)
}

/// What each of these files is for.
pub fn says(look: &Look, wrote: &[&str]) -> String {
    let what = |name: &str| match name {
        "app.shd" => Some("a page to start from"),
        "AGENTS.md" => Some("tells coding agents how to work here"),
        _ => None,
    };
    let rows: Vec<_> = wrote.iter().filter_map(|name| Some(vec![format!("  {name}"), format!(" {}", look.dim(what(name)?))])).collect();
    table(&rows)
}
