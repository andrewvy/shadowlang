//! What the server says itself, where no code of the app answers: there is no such page, the code
//! failed, nothing is promoted yet. A program gets it as text or JSON, a person whose browser asks
//! for a page gets a page. Its developer also reads there what went wrong, on their own machine.

use crate::server::Outcome;
use crate::wire::TEXT;
use bytes::Bytes;

/// An answer in the server's own words, as a program gets it.
pub struct Own {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Bytes,
    /// What a person reads instead, if not what the status says.
    pub says: Option<String>,
    /// What only the app's developer may read.
    pub dev: Option<ForDev>,
    /// The routes there are, for the developer of a page that isn't there.
    pub routes: Vec<String>,
}

/// What went wrong, for the developer.
pub struct ForDev {
    pub title: String,
    pub text: String,
    /// A command that helps.
    pub run: String,
}

/// Routes shown to the developer of a page that isn't there.
const SOME_ROUTES: usize = 40;

const STYLE: &str = "\
:root { color-scheme: light dark; } \
body { margin: 0; font: 16px/1.5 system-ui, sans-serif; background: Canvas; color: CanvasText; } \
main { max-width: 36rem; margin: 0 auto; padding: 18vh 24px 48px; } \
h1 { font-size: 1.5rem; line-height: 1.25; margin: 0 0 8px; } \
p { margin: 0 0 16px; overflow-wrap: anywhere; } \
a { color: inherit; } \
nav { display: flex; gap: 20px; margin: 0 0 24px; } \
.small { font-size: .8125rem; opacity: .7; } \
section { margin: 32px 0; padding: 16px 20px; border: 1px solid color-mix(in srgb, CanvasText 20%, transparent); border-radius: 8px; } \
section > :last-child { margin-bottom: 0; } \
h2 { font-size: 1rem; margin: 0 0 8px; overflow-wrap: anywhere; } \
pre, ul { font: .875rem/1.6 ui-monospace, Menlo, Consolas, monospace; margin: 0 0 16px; } \
pre { white-space: pre-wrap; overflow-wrap: anywhere; } \
ul { padding: 0; list-style: none; }";

impl Own {
    pub fn new(status: u16, headers: Vec<(String, String)>, body: Bytes) -> Own {
        Own { status, headers, body, says: None, dev: None, routes: vec![] }
    }

    pub fn text(status: u16, text: &str, headers: Vec<(String, String)>) -> Own {
        let mut all = vec![("content-type".to_string(), TEXT.to_string())];
        all.extend(headers);
        Own::new(status, all, Bytes::from(text.to_string()))
    }

    pub fn explained(mut self, title: &str, text: &str, run: &str) -> Own {
        self.dev = Some(ForDev { title: title.into(), text: text.into(), run: run.into() });
        self
    }

    /// As a page, for a person who sent `method` to `path`; with `dev`, for the developer.
    pub fn page(self, method: &str, path: &str, dev: bool) -> Own {
        let reading = method == "GET" || method == "HEAD";
        let (title, says) = match self.status {
            413 => ("That is too large", "Try again with something smaller.".into()),
            400..500 if self.says.is_none() && (reading || matches!(self.status, 404 | 405)) => ("Page not found", format!("There is nothing at {path}.")),
            400..500 => ("That didn't work", "What was sent could not be read.".into()),
            503 => ("Not available right now", "Try again in a moment.".into()),
            _ if reading => ("Something went wrong", "This page can't be shown right now.".into()),
            _ => ("Something went wrong", "What you sent may not have been saved.".into()),
        };
        let about = if dev { self.for_dev() } else { String::new() };
        let says = self.says.unwrap_or(says);
        let mut links = String::new();
        if self.status >= 500 && reading {
            links += "<a href=\"\">Try again</a>";
        }
        if path != "/" {
            links += "<a href=\"/\">Home</a>";
        }
        let id = self.headers.iter().find(|h| h.0 == "x-shadow-error").map(|h| format!("<p class=\"small\">Error {}</p>", escape(&h.1)));
        let body = format!(
            "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
             <title>{title}</title><style>{STYLE}</style></head><body><main><h1>{title}</h1>{}{}{}{about}</main></body></html>",
            tag("p", &says),
            if links.is_empty() { links } else { format!("<nav>{links}</nav>") },
            id.unwrap_or_default(),
        );
        let mut headers: Vec<_> = self.headers.into_iter().filter(|h| h.0 != "content-type" && h.0 != "cache-control").collect();
        for (k, v) in [
            ("content-type", "text/html; charset=utf-8"),
            ("cache-control", "no-store"),
            ("content-security-policy", "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'"),
        ] {
            headers.push((k.into(), v.into()));
        }
        Own::new(self.status, headers, body.into())
    }

    fn for_dev(&self) -> String {
        let (title, text, run) = match &self.dev {
            Some(d) => (d.title.clone(), d.text.as_str(), d.run.as_str()),
            None => (String::from_utf8_lossy(&self.body).trim().to_string(), "", ""),
        };
        let mut routes: String = self.routes.iter().take(SOME_ROUTES).map(|r| format!("<li>{}</li>", route(r))).collect();
        if self.routes.len() > SOME_ROUTES {
            routes += &format!("<li>and {} more</li>", self.routes.len() - SOME_ROUTES);
        }
        let routes = if routes.is_empty() { routes } else { format!("<ul>{routes}</ul>") };
        format!("<section>{}{}{routes}{}</section>", tag("h2", &title), tag("pre", text), tag("pre", run))
    }
}

impl From<Own> for Outcome {
    fn from(own: Own) -> Outcome {
        Outcome::Own(Box::new(own))
    }
}

/// A message for a program, `there is no such note`, as a person reads it.
pub fn sentence(message: &str) -> String {
    let mut rest = message.chars();
    rest.next().map(|c| format!("{}{}.", c.to_uppercase(), rest.as_str())).unwrap_or_default()
}

/// `GET /about` as a link, if it can be one.
fn route(key: &str) -> String {
    match key.strip_prefix("GET ").filter(|p| !p.contains([':', '*'])) {
        Some(path) => format!("GET <a href=\"{0}\">{0}</a>", escape(path)),
        None => escape(key),
    }
}

fn tag(name: &str, text: &str) -> String {
    if text.is_empty() { String::new() } else { format!("<{name}>{}</{name}>", escape(text)) }
}

pub(crate) fn escape(text: &str) -> String {
    text.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(own: Own, method: &str, path: &str, dev: bool) -> String {
        String::from_utf8(own.page(method, path, dev).body.to_vec()).unwrap()
    }

    #[test]
    fn a_page_says_what_a_person_can_do() {
        let failed = || {
            let own = Own::text(500, "internal error (error 1-a)\n", vec![("x-shadow-error".into(), "1-a".into())]);
            own.explained("GET /notes failed", "no <b>", "shadow view notes.list")
        };
        let p = page(failed(), "GET", "/notes", false);
        let says = "<h1>Something went wrong</h1><p>This page can't be shown right now.</p>";
        assert!(p.contains(&format!("{says}<nav><a href=\"\">Try again</a><a href=\"/\">Home</a></nav><p class=\"small\">Error 1-a</p></main>")), "{p}");
        let p = page(failed(), "GET", "/notes", true);
        assert!(p.contains("<section><h2>GET /notes failed</h2><pre>no &lt;b&gt;</pre><pre>shadow view notes.list</pre></section>"), "{p}");
        // Sending it again could do it twice.
        let p = page(failed(), "POST", "/", false);
        assert!(p.contains("<p>What you sent may not have been saved.</p><p class=\"small\">") && !p.contains("<a "), "{p}");
        // Without more to say, the developer reads what a program gets.
        let large = || Own::text(413, "request body larger than 10 bytes\n", vec![]);
        assert!(!page(large(), "POST", "/", false).contains("10 bytes"));
        assert!(page(large(), "POST", "/", true).contains("<section><h2>request body larger than 10 bytes</h2></section>"));
    }

    #[test]
    fn a_page_that_is_not_there_names_the_routes_to_its_developer() {
        let none = |routes: Vec<String>| Own { routes, ..Own::text(404, "no route\n", vec![]).explained("No route takes GET /<x>", "", "") };
        let some = || ["GET /", "GET /notes/:id", "POST /notes"].map(String::from).to_vec();
        let p = page(none(some()), "GET", "/<x>", false);
        assert!(p.contains("<h1>Page not found</h1><p>There is nothing at /&lt;x&gt;.</p><nav><a href=\"/\">Home</a></nav></main>"), "{p}");
        let p = page(none(some()), "GET", "/<x>", true);
        assert!(
            p.contains("<h2>No route takes GET /&lt;x&gt;</h2><ul><li>GET <a href=\"/\">/</a></li><li>GET /notes/:id</li><li>POST /notes</li></ul></section>"),
            "{p}"
        );
        let p = page(none((0..50).map(|n| format!("GET /{n}")).collect()), "GET", "/x", true);
        assert!(p.contains("<a href=\"/39\">/39</a></li><li>and 10 more</li></ul>") && !p.contains("/40"), "{p}");
    }
}
