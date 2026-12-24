//! The prompt at a terminal: code in color, what a name can become, what a function takes, and the
//! type or the first mistake of the line as it stands. What it knows of code it asks the session,
//! which asks the language server's own functions, so that an editor says the same.

use super::session::{Looks, Session, byte_at, first_of};
use super::{COMMANDS, command_in, is_whole};
use crate::MAIN_STACK;
use crate::workspace::{R, Workspace, err};
use nu_ansi_term::{Color, Style};
use reedline::{
    Completer, CompletionResult, DefaultHinter, DescriptionMode, EditCommand, Emacs, FileBackedHistory, Highlighter, IdeMenu, KeyCode, KeyModifiers,
    MenuBuilder, Prompt, PromptEditMode, PromptHistorySearch, PromptHistorySearchStatus, Reedline, ReedlineEvent, ReedlineMenu, RepaintSignal, Signal, Span,
    StatusLine, StyledText, Suggestion, ValidationResult, Validator, default_emacs_keybindings,
};
use shadow_core::text::plain;
use shadow_deploy::look::{Look, cut};
use shadow_lang::mark::{Mark, marked};
use shadow_lsp::names::begun;
use std::borrow::Cow;
use std::ops::Range;
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::runtime::Handle;

/// As many lines are remembered from one time to the next.
const HISTORY: usize = 5_000;
/// Nothing is said of a line while keys come faster than this.
const PAUSE: Duration = Duration::from_millis(120);
/// How often the prompt looks for something new to show.
const FRAME: Duration = Duration::from_millis(40);
const MENU: &str = "names";

/// What came from whoever types.
pub enum Typed {
    Text(String),
    Nothing,
    End,
}

type Shared = Arc<tokio::sync::Mutex<Session>>;

/// A color of [`Look`]'s, for code. They are readable on a light terminal and on a dark one.
fn color_of(m: Mark) -> Option<u8> {
    match m {
        Mark::Keyword => Some(168),
        Mark::Text => Some(71),
        Mark::Builtin => Some(68),
        Mark::Name | Mark::Note => None,
    }
}

/// Code with its keywords, texts and the language's own names in color.
pub fn colored(look: &Look, code: &str) -> String {
    let code = plain(code);
    if !look.color {
        return code.into();
    }
    let lines = marked(&code, &|_| None).into_iter().map(|line| {
        let piece = |p: shadow_lang::mark::Piece| match p.c.and_then(color_of) {
            Some(c) => format!("\x1b[38;5;{c}m{}\x1b[0m", p.t),
            None => p.t,
        };
        line.into_iter().map(piece).collect::<String>()
    });
    lines.collect::<Vec<_>>().join("\n")
}

pub struct Screen {
    editor: Reedline,
}

impl Screen {
    pub fn new(ws: &Workspace, session: Shared, look: &Look) -> Screen {
        let mut keys = default_emacs_keybindings();
        let menu = || ReedlineEvent::Menu(MENU.into());
        keys.add_binding(KeyModifiers::NONE, KeyCode::Tab, ReedlineEvent::UntilFound(vec![menu(), ReedlineEvent::MenuNext]));
        keys.add_binding(KeyModifiers::SHIFT, KeyCode::BackTab, ReedlineEvent::MenuPrevious);
        keys.add_binding(KeyModifiers::ALT, KeyCode::Enter, ReedlineEvent::Edit(vec![EditCommand::InsertNewline]));
        let names = IdeMenu::default()
            .with_name(MENU)
            .with_marker("> ")
            .with_default_border()
            .with_max_completion_height(12)
            .with_max_completion_width(60)
            .with_max_description_width(70)
            .with_description_mode(DescriptionMode::PreferRight);
        let mut editor = Reedline::create()
            .with_edit_mode(Box::new(Emacs::new(keys)))
            .with_menu(ReedlineMenu::EngineCompleter(Box::new(names)))
            .with_quick_completions(true)
            .with_partial_completions(true)
            .with_validator(Box::new(Whole))
            .with_ansi_colors(look.color)
            .with_poll_interval(FRAME)
            .use_bracketed_paste(true);
        // Without a place to keep it, the history is that of this time.
        let file = ws.root.join("repl-history");
        let there = file.exists() || shadow_deploy::keys::write_private(&file, "").is_ok();
        if let Some(history) = there.then(|| FileBackedHistory::with_file(HISTORY, file).ok()).flatten() {
            editor = editor.with_history(Box::new(history));
        }
        if look.color {
            editor = editor.with_hinter(Box::new(DefaultHinter::default().with_style(Style::new().dimmed())));
        }
        let watch = Arc::new(Watch { repaint: editor.repaint_signal(), ..Watch::default() });
        watch.start(session.clone());
        let editor = editor
            .with_highlighter(Box::new(Colors(watch.clone())))
            .with_status_line(Box::new(Below(watch)))
            .with_completer(Box::new(Names { session, runtime: Handle::current() }));
        Screen { editor }
    }

    pub fn read(&mut self) -> R<Typed> {
        match self.editor.read_line(&Arrow).map_err(|e| err("io", format!("the terminal: {e}")))? {
            Signal::Success(text) if text.trim().is_empty() => Ok(Typed::Nothing),
            Signal::Success(text) => {
                // Written now, for a prompt that ends without a goodbye.
                let _ = self.editor.sync_history();
                Ok(Typed::Text(text))
            }
            Signal::CtrlD => Ok(Typed::End),
            _ => Ok(Typed::Nothing),
        }
    }
}

/// `> `, and `. ` in front of the lines that follow.
struct Arrow;

impl Prompt for Arrow {
    fn render_prompt_left(&self) -> Cow<'_, str> {
        "".into()
    }
    fn render_prompt_right(&self) -> Cow<'_, str> {
        "".into()
    }
    fn render_prompt_indicator(&self, _: PromptEditMode) -> Cow<'_, str> {
        "> ".into()
    }
    fn render_prompt_multiline_indicator(&self) -> Cow<'_, str> {
        ". ".into()
    }
    fn render_prompt_history_search_indicator(&self, search: PromptHistorySearch) -> Cow<'_, str> {
        let found = if matches!(search.status, PromptHistorySearchStatus::Passing) { "" } else { "nothing has " };
        format!("({found}search: {}) ", search.term).into()
    }
}

struct Whole;

impl Validator for Whole {
    fn validate(&self, line: &str) -> ValidationResult {
        if is_whole(&format!("{line}\n")) { ValidationResult::Complete } else { ValidationResult::Incomplete }
    }
}

/// What there is to say of a line.
#[derive(Default, Clone)]
struct Seen {
    line: String,
    pos: usize,
    /// The function that the cursor is in a call of, or the name that it is behind.
    about: Option<String>,
    says: Option<Says>,
}

#[derive(Clone)]
enum Says {
    Is(String),
    Wrong(String, Range<usize>),
}

/// The line as it stands, for one thread to look at while another reads keys.
#[derive(Default)]
struct Watch {
    /// The line and the cursor to look at next, and what was seen last.
    state: Mutex<(Option<(String, usize)>, Seen)>,
    changed: Condvar,
    repaint: RepaintSignal,
}

impl Watch {
    fn seen(&self, line: &str) -> Option<Seen> {
        let state = self.state.lock().unwrap();
        (state.1.line == line).then(|| state.1.clone())
    }

    fn look_at(&self, line: &str, pos: usize) {
        let mut state = self.state.lock().unwrap();
        if (state.1.line != line || state.1.pos != pos) && state.0.as_ref().is_none_or(|(l, p)| l != line || *p != pos) {
            state.0 = Some((line.into(), pos));
            self.changed.notify_one();
        }
    }

    fn start(self: &Arc<Watch>, session: Shared) {
        let (watch, runtime) = (self.clone(), Handle::current());
        let look = move || {
            loop {
                let (line, pos) = watch.next();
                let seen = runtime.block_on(async { see(&mut *session.lock().await, line, pos).await });
                watch.state.lock().unwrap().1 = seen;
                watch.repaint.request_repaint();
            }
        };
        // Without it the prompt is as good as any other: it only says less.
        let _ = std::thread::Builder::new().name("looks".into()).stack_size(MAIN_STACK).spawn(look);
    }

    /// Wait for a line that stays as it is for a moment.
    fn next(&self) -> (String, usize) {
        let mut state = self.state.lock().unwrap();
        loop {
            while state.0.is_none() {
                state = self.changed.wait(state).unwrap();
            }
            let (next, waited) = self.changed.wait_timeout(state, PAUSE).unwrap();
            state = next;
            if waited.timed_out()
                && let Some(line) = state.0.take()
            {
                return line;
            }
        }
    }
}

async fn see(session: &mut Session, line: String, pos: usize) -> Seen {
    if line.trim().is_empty() || command_in(&line).is_some() {
        return Seen { line, pos, ..Seen::default() };
    }
    let before = &line[..pos];
    let name = called(before).unwrap_or_else(|| begun(before).to_string());
    let about = session.about(&name).await.map(|(sig, does)| if does.is_empty() { sig } else { format!("{sig}  {does}") });
    let says = match session.look_at(&line).await {
        Looks::Nothing => None,
        // Of a name alone, that says it already.
        Looks::Is(_) if about.is_some() && line.trim() == name => None,
        Looks::Is(is) => Some(Says::Is(is)),
        Looks::Wrong(e) => {
            let (said, at) = first_of(&e);
            let at = at.map_or(0..0, |(from, to)| byte_at(&line, from)..byte_at(&line, to));
            // A name that isn't whole yet is no mistake.
            let begins = at.end == pos && at.start < pos && !session.names(begun(before)).is_empty();
            (!begins).then_some(Says::Wrong(said, at))
        }
    };
    Seen { about, says, line, pos }
}

/// The function whose arguments the end of `before` is among.
fn called(before: &str) -> Option<String> {
    let mut open: Vec<(char, usize)> = vec![];
    let mut chars = before.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '"' => {
                // To the end of the text. In what a `${` holds, brackets close as they open.
                while let Some((_, c)) = chars.next() {
                    match c {
                        '\\' => _ = chars.next(),
                        '"' => break,
                        _ => {}
                    }
                }
            }
            '(' | '[' | '{' => open.push((c, i)),
            ')' | ']' | '}' => _ = open.pop(),
            _ => {}
        }
    }
    let name = |i: usize| Some(begun(&before[..i])).filter(|n| !n.is_empty()).map(str::to_string);
    open.iter().rev().find_map(|(c, i)| if *c == '(' { name(*i) } else { None })
}

struct Colors(Arc<Watch>);

impl Highlighter for Colors {
    fn highlight(&self, line: &str, _: usize) -> StyledText {
        let mut out = StyledText::new();
        if command_in(line).is_some() {
            let (name, rest) = line.split_at(line.trim_start().find(char::is_whitespace).unwrap_or(line.len()));
            out.push((Style::new().bold(), name.into()));
            out.push((Style::new(), rest.into()));
            return out;
        }
        for (i, pieces) in marked(line, &|_| None).into_iter().enumerate() {
            if i > 0 {
                out.push((Style::new(), "\n".into()));
            }
            for p in pieces {
                let style = match p.c {
                    Some(Mark::Note) => Style::new().dimmed(),
                    c => c.and_then(color_of).map_or(Style::new(), |c| Style::new().fg(Color::Fixed(c))),
                };
                out.push((style, p.t));
            }
        }
        if out.raw_string() != line {
            // Line breaks that aren't `\n`: the text counts more than its color.
            out = StyledText::new();
            out.push((Style::new(), line.into()));
        }
        if let Some(Seen { says: Some(Says::Wrong(_, at)), .. }) = self.0.seen(line)
            && at.start < at.end
        {
            out.style_range(at.start, at.end, Style::new().fg(Color::Red).underline());
        }
        out
    }
}

/// The lines below the code.
struct Below(Arc<Watch>);

impl StatusLine for Below {
    fn status(&mut self, line: &str, pos: usize, columns: u16, color: bool) -> String {
        self.0.look_at(line, pos);
        let Some(seen) = self.0.seen(line) else { return String::new() };
        let part = |style: Style, s: &str| {
            let s = cut(&plain(s).replace('\n', " "), usize::from(columns).saturating_sub(3));
            if color { style.paint(s).to_string() } else { s }
        };
        let about = seen.about.iter().map(|s| part(Style::new().dimmed(), s));
        let says = seen.says.iter().map(|s| match s {
            Says::Is(is) => part(Style::new().dimmed(), &format!(": {is}")),
            Says::Wrong(why, _) => part(Style::new().fg(Color::Red), why),
        });
        about.chain(says).map(|l| format!("  {l}")).collect::<Vec<_>>().join("\n")
    }
}

/// What Tab offers.
struct Names {
    session: Shared,
    runtime: Handle,
}

impl Completer for Names {
    fn complete(&mut self, line: &str, pos: usize) -> CompletionResult {
        let before = &line[..pos];
        let prefix = begun(before);
        let offer = |value: String, description: String, from: usize| Suggestion {
            value,
            description: Some(description).filter(|d| !d.is_empty()),
            span: Span::new(from, pos),
            ..Suggestion::default()
        };
        if let Some(command) = before.trim_start().strip_prefix(':').filter(|c| !c.contains(char::is_whitespace)) {
            let known = COMMANDS.iter().filter(|c| c.0.starts_with(command));
            return CompletionResult::fresh(known.map(|(name, _, does)| offer((*name).into(), (*does).into(), pos - command.len())).collect::<Vec<_>>());
        }
        let saves = command_in(before).is_some_and(|(name, _)| name == "save");
        let names = self.runtime.block_on(async {
            let mut session = self.session.lock().await;
            if saves {
                return session.unsaved().iter().filter(|n| n.starts_with(prefix)).map(|n| (n.to_string(), String::new())).collect();
            }
            session.offered(prefix).await
        });
        CompletionResult::fresh(names.into_iter().map(|(name, says)| offer(name, plain(&says).into_owned(), pos - prefix.len())).collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_call_that_the_cursor_is_in() {
        let of = |s: &str| called(s).unwrap_or_default();
        assert_eq!(of("List.map(xs, "), "List.map");
        assert_eq!(of("List.map(xs, fn(x) => f(x"), "f");
        assert_eq!(of("List.map(f(1), "), "List.map");
        assert_eq!(of("greet({ name: \"(\", "), "greet");
        assert_eq!(of("greet(\"a\")"), "");
        assert_eq!(of("(1 + "), "");
    }
}
