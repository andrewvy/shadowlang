//! `shadow repl` and `shadow eval`: code that is tried out without saving it. It sees the branch,
//! runs against the fakes that tests run against, and leaves nothing behind but what `:save` saves.

mod screen;
mod session;

use crate::term::{self, aside};
use crate::workspace::{R, Workspace, err, err_help};
use crate::{Args, format::format_edit, look, out, stderr_color};
use screen::Typed;
use serde_json::{Value as Json, json};
use session::{Answer, Looks, Outcome, Session};
use shadow_codebase::NsMap;
use shadow_core::error::ShadowError;
use shadow_deploy::look::{Look, table, width};
use shadow_lang::diagnostics::{RenderOpts, close_matches, diagnostic_json, render_all, render_warnings};
use shadow_runtime::handlers::config_from;
use std::io::{IsTerminal, Read};
use std::sync::Arc;
use tokio::sync::Mutex;

/// What can be typed that isn't code: the command, what it takes, and what it does.
const COMMANDS: [(&str, &str, &str); 7] = [
    ("type", "<code>", "its type and effects, without running it"),
    ("doc", "<name>", "what a function, type or module is for"),
    ("ls", "", "what you named and defined here"),
    ("save", "[name]..", "save what you defined to the project, all of it or these"),
    ("reset", "", "forget all of it, and empty the tables"),
    ("help", "", "this list"),
    ("quit", "", "leave; so does Ctrl-D"),
];

async fn session(ws: &Workspace, a: &Args, branch: &str) -> R<Session> {
    let config = config_from(std::env::vars(), a.all("config")).map_err(|e| err("usage", e))?;
    Session::new(ws, branch, config).await
}

/// `shadow eval '<code>'`: the value of an expression, for a script, an agent or a quick look.
pub async fn eval_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    let mut text = a.pos[1..].join(" ");
    if text == "-" {
        text.clear();
        std::io::stdin().read_to_string(&mut text).map_err(|e| err("io", format!("stdin: {e}")))?;
    }
    let mut last = None;
    let mut defines = false;
    let mut session = session(ws, a, branch).await?;
    let mut tell = |o| match o {
        Outcome::Value(answer) => {
            if !json {
                log(&answer);
            }
            last = Some(answer);
        }
        _ => defines = true,
    };
    session.enter(&text, &mut tell).await?;
    let Some(answer) = last else {
        let (said, help) = if defines {
            (
                "`shadow eval` gives the value of an expression, and this defines something",
                "`shadow repl` keeps definitions while you try them, and `shadow save -` saves them",
            )
        } else {
            ("there is no expression here", "as in `shadow eval '1 + 2'`")
        };
        return Err(err_help("usage", said, "S0801", &[help]));
    };
    if json {
        out(true, "", answer.to_json());
        return Ok(0);
    }
    term::value(&answer.shown(true));
    if std::io::stderr().is_terminal() {
        eprintln!("{}", aside().dim(&format!(": {}", answer.is())));
    }
    Ok(0)
}

/// `shadow repl`: a prompt at a terminal, and else whatever is piped in.
pub async fn repl_command(ws: &mut Workspace, a: &Args, json: bool, branch: &str) -> R<u8> {
    if let Some(more) = a.pos.get(1) {
        let help = "`shadow eval '<code>'` runs code that you give it, and `shadow repl < file` what is in a file";
        return Err(err_help("usage", format!("`shadow repl` takes no arguments, and got `{more}`"), "S0801", &[help]));
    }
    let session = Arc::new(Mutex::new(session(ws, a, branch).await?));
    let at_terminal = std::io::stdin().is_terminal();
    let look = look(ws);
    let mut input = if at_terminal && std::io::stdout().is_terminal() && !json && std::env::var_os("TERM").is_none_or(|t| t != "dumb") {
        session.lock().await.bring_docs();
        Input::Screen(Box::new(screen::Screen::new(ws, session.clone(), &look)))
    } else {
        Input::Lines { prompt: at_terminal && !json }
    };
    if at_terminal && !json {
        println!("You're on {}. What you try here runs against fakes, and is saved only when you say so.", look.bold(branch));
        println!("{}\n", look.dim(":help lists the commands, Ctrl-D leaves"));
    }
    let screen = matches!(input, Input::Screen(_));
    let (mut failed, mut stopped) = (false, false);
    loop {
        let (back, typed) = tokio::task::spawn_blocking(move || {
            let typed = input.read();
            (input, typed)
        })
        .await
        .map_err(|e| err("runtime", e.to_string()))?;
        input = back;
        let text = match typed? {
            Typed::Text(text) => text,
            Typed::Nothing => continue,
            Typed::End => break,
        };
        let mut session = session.lock().await;
        let work = async {
            match command_in(&text) {
                Some((name, rest)) => command(ws, &mut session, name, rest, json).await,
                None => enter(&mut session, &text, json, &look).await,
            }
        };
        if matches!(command_in(&text), Some(("quit", _))) {
            break;
        }
        let done = tokio::select! {
            done = work => done,
            // At the prompt, Ctrl-C ends what runs and nothing else.
            _ = tokio::signal::ctrl_c(), if screen => {
                stopped = true;
                eprintln!("{}", aside().dim("stopped"));
                Ok(())
            }
        };
        if let Err(e) = done {
            failed = true;
            tell_error(&e, json);
        }
    }
    if at_terminal && !json {
        let left = session.lock().await.unsaved().join(", ");
        if !left.is_empty() {
            println!("{}", look.dim(&format!("not saved: {left}")));
        }
    }
    if stopped {
        // What was stopped may still run on its thread. Nobody waits for it.
        std::process::exit(0);
    }
    // Whoever piped it in learns that not all of it went well.
    Ok(u8::from(failed && !at_terminal))
}

/// Where what is typed comes from.
enum Input {
    Screen(Box<screen::Screen>),
    Lines { prompt: bool },
}

impl Input {
    fn read(&mut self) -> R<Typed> {
        match self {
            Input::Screen(s) => s.read(),
            Input::Lines { prompt } => read_lines(*prompt),
        }
    }
}

/// Lines from a pipe or a simple terminal, until they are whole. An empty one ends them too.
fn read_lines(prompt: bool) -> R<Typed> {
    let mut text = String::new();
    loop {
        if prompt {
            print!("{}", if text.is_empty() { "> " } else { ". " });
            std::io::Write::flush(&mut std::io::stdout()).ok();
        }
        let mut line = String::new();
        let n = std::io::stdin().read_line(&mut line).map_err(|e| err("io", format!("stdin: {e}")))?;
        if n == 0 && text.is_empty() {
            return Ok(Typed::End);
        }
        text.push_str(&line);
        if text.trim().is_empty() {
            return Ok(Typed::Nothing);
        }
        if n == 0 || is_whole(&text) {
            return Ok(Typed::Text(text.trim_end().into()));
        }
    }
}

/// Whether what was typed can be run, or is wrong whatever follows. An empty line at the end says
/// that nothing does.
fn is_whole(text: &str) -> bool {
    let ends = text.ends_with("\n\n") || text.ends_with("\r\n\r\n");
    ends || command_in(text).is_some() || !shadow_lang::parse_typed(text).is_err_and(|e| shadow_lang::goes_on(text, &e))
}

/// `:doc List.map` as `doc` and `List.map`. No code begins with a colon.
fn command_in(text: &str) -> Option<(&str, &str)> {
    let (name, rest) = text.trim().strip_prefix(':').map(|t| t.split_once(char::is_whitespace).unwrap_or((t, "")))?;
    let name = match name {
        "q" | "exit" => "quit",
        "h" | "?" => "help",
        "t" => "type",
        _ => name,
    };
    Some((name, rest.trim()))
}

async fn enter(session: &mut Session, text: &str, json: bool, look: &Look) -> R<()> {
    if let Some(said) = session.follow().await? {
        tell(look, &Outcome::Note(said), json);
    }
    session.enter(text, &mut |o| tell(look, &o, json)).await
}

fn log(a: &Answer) {
    for line in &a.logged {
        eprintln!("{}", crate::logs::by_app(&aside(), line));
    }
}

fn tell(look: &Look, o: &Outcome, json: bool) {
    if json {
        // A line for each, so that whoever wrote one can read the answer to it.
        println!("{}", o.to_json());
        return;
    }
    let said = match o {
        Outcome::Value(a) => {
            log(a);
            let (shown, is) = (a.shown(false), a.is());
            let value = screen::colored(look, &shown);
            match &a.name {
                Some(name) => format!("{} {} {value}", look.bold(name), look.dim(&format!(": {is} ="))),
                None if shown.contains('\n') || look.columns.is_some_and(|c| width(&shown) + width(&is) + 3 > c) => {
                    format!("{value}\n{}", look.dim(&format!(": {is}")))
                }
                None => format!("{value} {}", look.dim(&format!(": {is}"))),
            }
        }
        Outcome::Defined(name, is) => format!("{} {}", look.done(name), look.dim(&format!(": {is}"))),
        Outcome::Test(name, true) => look.done(&format!("{name} passes")),
        Outcome::Test(name, false) => format!("{} {name} fails", look.red("✗")),
        Outcome::Note(said) => format!("{} {said}", look.yellow("!")),
    };
    println!("{said}");
}

fn tell_error(e: &ShadowError, json: bool) {
    let (v, opts) = (e.to_json(), RenderOpts::of(e, stderr_color()));
    if json {
        println!("{}", json!({ "error": diagnostic_json(&v, &opts) }));
    } else {
        eprintln!("{}", render_all(&v, &opts));
    }
}

async fn command(ws: &mut Workspace, session: &mut Session, name: &str, rest: &str, json: bool) -> R<()> {
    let look = look(ws);
    let needs = |what: &str| err_help("usage", format!("`:{name}` needs {what}"), "S0801", &["`:help` lists the commands"]);
    match name {
        "help" => {
            let rows = COMMANDS.map(|(name, takes, does)| vec![look.bold(&format!("  :{name} {takes}")), does.to_string()]);
            let code = "Anything else is code: an expression, a `let`, or definitions as in a file.\n`it` is the value of the last expression.";
            let keys = "Tab completes a name, Ctrl-R searches what you typed before, Alt-Enter goes on in a new line.";
            out(
                json,
                &format!("{}\n\n{code}\n{keys}", table(&rows)),
                json!(COMMANDS.map(|(name, takes, does)| json!({ "command": name, "takes": takes, "does": does }))),
            );
        }
        "type" if rest.is_empty() => return Err(needs("an expression, as in `:type [1, 2]`")),
        "type" => match session.look_at(rest).await {
            Looks::Is(is) => out(json, &look.dim(&format!(": {is}")), json!({ "type": is })),
            Looks::Wrong(mut e) => {
                e.source.get_or_insert_with(|| rest.into());
                return Err(e);
            }
            Looks::Nothing => return Err(needs("a whole expression, as in `:type [1, 2]`")),
        },
        "doc" if rest.is_empty() => return Err(needs("a name, as in `:doc List.map`")),
        "doc" => doc(ws, session, rest, json).await?,
        "ls" => ls(session, &look, json),
        "reset" => {
            session.reset().await?;
            out(json, &look.done("Forgot what you named and defined, and emptied the tables"), json!({ "reset": true }));
        }
        "save" => {
            let names: Vec<String> = rest.split([' ', ',']).filter(|n| !n.is_empty()).map(str::to_string).collect();
            save(ws, session, &names, &look, json).await?;
        }
        _ => {
            let known = COMMANDS.map(|c| c.0.to_string());
            let help = match close_matches(name, &known).first() {
                Some(c) => format!("a command with a similar name exists: `:{c}`"),
                None => "`:help` lists the commands".into(),
            };
            return Err(err_help("usage", format!("unknown command `:{name}`"), "S0802", &[&help]));
        }
    }
    Ok(())
}

fn ls(session: &Session, look: &Look, json: bool) {
    let naming = session.cb.naming(session.ns());
    let is = |name: &str| {
        let d = session.ns().get(name).and_then(|h| session.cb.try_def(h));
        d.map_or_else(String::new, |d| shadow_tools::nav::Navigator::sig_of(&session.cb, &naming, &d, name))
    };
    let values: Vec<(String, String)> = session.values().map(|v| (v.name.clone(), session.shown(v))).collect();
    let defined: Vec<(String, String)> = session.unsaved().into_iter().map(|n| (n.to_string(), is(n))).collect();
    let rows = |of: &[(String, String)]| table(&of.iter().map(|(n, is)| vec![format!("  {}", look.bold(n)), look.dim(is)]).collect::<Vec<_>>());
    let mut parts = vec![];
    if !values.is_empty() {
        parts.push(format!("Values\n{}", rows(&values)));
    }
    if !defined.is_empty() {
        parts.push(format!("Not saved yet\n{}", rows(&defined)));
    }
    if parts.is_empty() {
        parts.push("nothing yet: `let x = 1` names a value, and `fn` defines a function".into());
    }
    let list = |of: &[(String, String)]| of.iter().map(|(n, is)| json!({ "name": n, "is": is })).collect::<Json>();
    out(json, &parts.join("\n\n"), json!({ "values": list(&values), "unsaved": list(&defined) }));
}

async fn doc(ws: &mut Workspace, session: &Session, name: &str, json: bool) -> R<()> {
    use shadow_tools::docview::doc_view;
    let branch = &session.branch;
    let map = ws.envs.cb.doc_map(branch).await?;
    let ns: NsMap = crate::ns_of(ws, branch).await?;
    let e = match doc_view(&mut ws.envs, &ns, &map, name).await {
        Ok(v) if !session.unsaved().contains(&name) => {
            out(json, &v.terminal(term::stdout_color()), v.json(&|_| None));
            return Ok(());
        }
        Ok(_) => None,
        Err(e) => Some(e),
    };
    // What was defined here has no page yet.
    if let Some(source) = session.source_of(name) {
        out(json, &screen::colored(&look(ws), source), json!({ "source": source }));
        return Ok(());
    }
    let Some(e) = e else { return Ok(()) };
    let Some((text, v)) = shadow_tools::guide::instead(name) else { return Err(e) };
    out(json, &format!("From the guide:\n\n{text}"), json!({ "guide": v }));
    Ok(())
}

async fn save(ws: &mut Workspace, session: &mut Session, names: &[String], look: &Look, json: bool) -> R<()> {
    let (names, req) = session.to_save(names)?;
    if names.is_empty() {
        out(json, "nothing to save: you haven't defined anything since", json!({ "saved": [] }));
        return Ok(());
    }
    let lints = Some(crate::lint_config_of(ws.config.get("lints")));
    let source = req.source.clone().unwrap_or_default();
    let req = shadow_codebase::EditRequest { lints, ..req };
    let branch = session.branch.clone();
    let r = ws.envs.cb.edit(&branch, &req).await.map_err(|mut e| {
        e.source = Some(source.clone());
        e
    })?;
    let said = format_edit(&mut ws.envs.cb, look, &branch, "this", &r).await?;
    let next = format!("Next: {} writes it to your files", look.bold("shadow pull"));
    out(json, &format!("{said}\n\n{next}"), json!({ "saved": names, "edit": crate::to_v(&r) }));
    if !json && !r.warnings.is_empty() {
        let opts = RenderOpts { source: Some(&source), file: None, files: &[], color: stderr_color() };
        eprintln!("\n{}", render_warnings(&r.warnings, &opts, None));
    }
    if let Some(said) = session.saved(&names).await? {
        tell(look, &Outcome::Note(said), json);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_begins_with_a_colon_is_a_command() {
        assert_eq!(command_in(":doc List.map "), Some(("doc", "List.map")));
        assert_eq!(command_in(" :q"), Some(("quit", "")));
        assert_eq!(command_in("a: b"), None);
    }

    #[test]
    fn code_goes_on_until_it_is_whole() {
        for whole in ["1 + 2\n", "let x = 1\n", "f(1))\n", "\"a\n", ":help\n", "f(1,\n\n", "x |> \n\n", "fn f(): Int { 1 }\n"] {
            assert!(is_whole(whole), "{whole:?}");
        }
        for open in ["1 +\n", "f(1,\n", "let x =\n", "fn f(): Int {\n", "fn f(): Int\n", "xs\n  |>\n", "\"\"\"a\n", "<p>a\n", "match x {\n"] {
            assert!(!is_whole(open), "{open:?}");
        }
    }
}
