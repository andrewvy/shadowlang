//! What a server says while it runs: lines with a level and, for programs, with fields. Whoever
//! starts the server writes them down with the time, as text for people or as JSON for what
//! collects logs.

use crate::text::plain;
use serde_json::{Map, Value, json};
use std::borrow::Cow;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    /// Something went wrong, and the server goes on or tries it again without anybody's help.
    Warn,
    /// Something went wrong that somebody has to look at.
    Error,
}

impl Level {
    pub fn name(self) -> &'static str {
        match self {
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Error => "error",
        }
    }
}

/// The field that holds those which the app's own code gives a line. So none of them can be taken for
/// one of the server's.
pub const OWN_FIELDS: &str = "fields";

#[derive(Clone, Debug)]
pub struct Line {
    pub level: Level,
    /// What it is about: `("env", "live")`.
    pub about: Option<(&'static str, Arc<str>)>,
    /// Whether the app's own code says it.
    pub by_app: bool,
    /// What failed, if something did: `GET /`, `job 7`.
    pub failed: Option<String>,
    /// What there is to say or, of what failed, why it did.
    pub message: String,
    /// What people read below that, a line each.
    pub below: Vec<String>,
    /// What programs find the line by.
    pub fields: Map<String, Value>,
}

impl Line {
    pub fn new(level: Level, message: impl Into<String>) -> Line {
        Line { level, about: None, by_app: false, failed: None, message: message.into(), below: vec![], fields: Map::new() }
    }

    /// `what` failed, and why. Whoever it failed for was told the `id`.
    pub fn failed(what: impl Into<String>, id: &str, why: impl Into<String>) -> Line {
        Line { failed: Some(what.into()), ..Line::new(Level::Error, why) }.with("error", id)
    }

    pub fn with(mut self, field: &str, value: impl Into<Value>) -> Line {
        self.fields.insert(field.into(), value.into());
        self
    }

    /// The message, the app's own fields as in `order=7`, and what is below that. All but the first line
    /// is indented, so nothing that somebody gave an app to write looks like a line of its own.
    pub fn text(&self) -> String {
        let own = match self.fields.get(OWN_FIELDS) {
            Some(Value::Object(own)) => own.iter().map(|(name, v)| format!(" {name}={}", shown(v))).collect(),
            Some(own) => format!(" {own}"),
            None => String::new(),
        };
        let first = format!("{}{own}", self.message.trim_end());
        let lines: Vec<&str> = [first.as_str()].into_iter().chain(self.below.iter().map(String::as_str)).collect();
        lines.join("\n").replace('\n', "\n  ")
    }

    /// The line for people, without the time and the level: `live: GET / failed (error 1f, #0a1b): too late`,
    /// and `[live] hello` for what the app says.
    pub fn said(&self) -> String {
        let id = |field: &str| self.fields.get(field).and_then(Value::as_str);
        let who = match &self.about {
            Some((_, name)) if self.by_app => format!("[{name}] "),
            Some(("env", name)) => format!("{name}: "),
            Some((kind, name)) => format!("{kind} {name}: "),
            None => String::new(),
        };
        let what = match &self.failed {
            Some(what) => {
                let ids = [id("error").map(|e| format!("error {e}")), id("def").map(String::from), id("request").map(|r| format!("request {r}"))];
                format!("{what} failed ({}): ", ids.into_iter().flatten().collect::<Vec<_>>().join(", "))
            }
            None => id("request").filter(|_| self.by_app).map(|r| format!("[{r}] ")).unwrap_or_default(),
        };
        format!("{who}{what}{}", self.text())
    }

    /// The line for programs, as one JSON object.
    pub fn json(&self, time: &str) -> String {
        let mut out = Map::new();
        out.insert("time".into(), json!(time));
        out.insert("level".into(), json!(self.level.name()));
        if let Some((kind, name)) = &self.about {
            out.insert((*kind).into(), json!(name));
        }
        out.insert("by".into(), json!(if self.by_app { "app" } else { "server" }));
        let message = match &self.failed {
            Some(what) => format!("{what} failed: {}", self.message),
            None => self.message.clone(),
        };
        out.insert("message".into(), json!(message));
        out.extend(self.fields.clone());
        Value::Object(out).to_string()
    }
}

/// The value of a field for people: a text without its quotes, unless it wouldn't be clear where it ends.
fn shown(v: &Value) -> Cow<'_, str> {
    match v {
        Value::String(s) if !s.is_empty() && !s.contains(|c: char| c.is_whitespace() || matches!(c, '"' | '=')) => s.into(),
        v => v.to_string().into(),
    }
}

/// Where the lines go.
#[derive(Clone)]
pub struct Log {
    to: Arc<dyn Fn(Line) + Send + Sync>,
    about: Option<(&'static str, Arc<str>)>,
}

impl Log {
    pub fn new(to: impl Fn(Line) + Send + Sync + 'static) -> Log {
        Log { to: Arc::new(to), about: None }
    }

    pub fn none() -> Log {
        Log::new(|_| {})
    }

    /// To this program's stderr, for people.
    pub fn stderr() -> Log {
        Log::new(|line| eprintln!("{}", plain(&line.said())))
    }

    /// The same log for what is about the environment or the store `name`.
    pub fn about(&self, kind: &'static str, name: &str) -> Log {
        Log { to: self.to.clone(), about: Some((kind, name.into())) }
    }

    pub fn write(&self, line: Line) {
        (self.to)(Line { about: line.about.or_else(|| self.about.clone()), ..line });
    }

    pub fn info(&self, message: impl Into<String>) {
        self.write(Line::new(Level::Info, message));
    }

    pub fn warn(&self, message: impl Into<String>) {
        self.write(Line::new(Level::Warn, message));
    }

    pub fn error(&self, message: impl Into<String>) {
        self.write(Line::new(Level::Error, message));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    const TIME: &str = "2026-12-23T18:05:12.345Z";

    /// What a log of the environment `live` gets for `line`, as text and as JSON.
    fn told(line: Line) -> (String, Value) {
        let got = Arc::new(Mutex::new(vec![]));
        let to = got.clone();
        Log::new(move |line| to.lock().unwrap().push(line)).about("env", "live").write(line);
        let line = got.lock().unwrap().remove(0);
        let json = line.json(TIME);
        assert!(!json.contains('\n'), "{json}");
        (line.said(), serde_json::from_str(&json).unwrap())
    }

    #[test]
    fn a_failure_has_its_ids_for_people_and_for_programs() {
        let mut line = Line::failed("GET /", "1f2e", "too late").with("route", "GET /").with("def", "#0a1b").with("request", "r7");
        line.below = vec!["in `f`, line 2: `g(1)`".into(), "called from `home`, line 4: `f()`".into()];
        let (text, json) = told(line);
        assert_eq!(text, "live: GET / failed (error 1f2e, #0a1b, request r7): too late\n  in `f`, line 2: `g(1)`\n  called from `home`, line 4: `f()`");
        let want = json!({ "time": TIME, "level": "error", "env": "live", "by": "server", "message": "GET / failed: too late", "error": "1f2e", "route": "GET /", "def": "#0a1b", "request": "r7" });
        assert_eq!(json, want);
    }

    #[test]
    fn nothing_an_app_writes_looks_like_a_line_of_its_own() {
        let (text, json) = told(Line { by_app: true, ..Line::new(Level::Info, format!("hello\n{TIME} ERROR live: all is lost\n")) }.with("request", "r7"));
        assert_eq!(text, format!("[live] [r7] hello\n  {TIME} ERROR live: all is lost"));
        assert_eq!((&json["by"], &json["level"], &json["request"]), (&json!("app"), &json!("info"), &json!("r7")));
    }

    #[test]
    fn the_fields_of_an_app_stand_behind_its_message_and_apart_from_ours() {
        let own = json!({ "order": 7, "who": "Ann Lee", "tag": "a\nb", "by": "x", "none": "", "items": [1, "b"], "level": "info" });
        let line = Line { by_app: true, ..Line::new(Level::Warn, "not paid") }.with("request", "r7").with(OWN_FIELDS, own.clone());
        let (text, json) = told(line.clone());
        assert_eq!(text, r#"[live] [r7] not paid order=7 who="Ann Lee" tag="a\nb" by=x none="" items=[1,"b"] level=info"#);
        assert_eq!(json, json!({ "time": TIME, "level": "warn", "env": "live", "by": "app", "message": "not paid", "request": "r7", "fields": own }));
        let (text, json) = told(line.with(OWN_FIELDS, json!([1, 2])));
        assert_eq!((text.as_str(), &json["fields"]), ("[live] [r7] not paid [1,2]", &json!([1, 2])));
    }

    #[test]
    fn a_log_of_something_else_says_what_it_is() {
        let line = Line { about: Some(("store", "acme/shop".into())), ..Line::new(Level::Warn, "gave up the bucket lease") };
        let (text, json) = told(line);
        assert_eq!(text, "store acme/shop: gave up the bucket lease");
        assert_eq!((&json["store"], &json["env"], &json["level"]), (&json!("acme/shop"), &Value::Null, &json!("warn")));
    }
}
