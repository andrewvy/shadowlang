//! Pages that keep up with whoever writes them (`shadow dev`).
//!
//! A page ends with a part that its script, the live script, asks for again and again, as it does
//! for any part with `live-when="every 1s"`. The server holds the answer until there is news. If
//! that is another version, the answer loads the page again: a `<meta http-equiv="refresh">`,
//! which a browser obeys wherever it comes in. If the newest code can't be served, it says why.
//!
//! Browsers leave out pictures from sites that the app doesn't name, and say so only to whoever
//! looks for it. So a page also asks them to report these to the server, for its log.

use crate::own::{Own, escape};
use crate::server::{Body, State, full, h, header, path_and_query, response, stopped};
use bytes::Bytes;
use hyper::Response;
use indexmap::{IndexMap, IndexSet};
use sha2::{Digest, Sha256};
use shadow_runtime::html::{LIVE_JS, csp, is_live_page, is_page_policy};
use shadow_runtime::router::ROUTER;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::{Notify, watch};

/// GET, from the script of a page: what is new since that page was made. POST, from the browser:
/// what the page's policy kept it from loading.
pub(crate) const DEV_PATH: &str = "/.well-known/shadow/dev";
/// What browsers report with, which a page of another site can't send by itself.
const REPORT: &str = "application/csp-report";

/// How long an answer is held while nothing is new.
const HELD: Duration = Duration::from_secs(20);
/// Answers held at the same time. A browser has six connections to a server, for all its tabs.
const MOST_HELD: usize = 3;
/// Pages that the server knows. One that it has forgotten is told what is wrong once more.
const PAGES: usize = 200;

/// The part at the end of a page. No style of the page reaches it, and it takes no room.
const PART: &str = "all:initial;position:fixed;inset:auto 16px 16px;z-index:2147483647;";
const BOX: &str = "all:initial;display:block;box-sizing:border-box;max-height:60vh;overflow:auto;padding:14px 18px;color-scheme:light dark;\
background:Canvas;color:CanvasText;border:1px solid color-mix(in srgb,CanvasText 25%,transparent);border-radius:8px;\
box-shadow:0 8px 30px rgb(0 0 0/.2);font:13px/1.55 ui-monospace,Menlo,Consolas,monospace;white-space:pre-wrap;overflow-wrap:anywhere;";

/// What pages ask for while somebody writes them.
pub(crate) struct Dev {
    news: watch::Sender<News>,
    pages: Mutex<Pages>,
    /// The pictures left out that the log has: of which version, on which page and from which site.
    missing: Mutex<IndexSet<[String; 3]>>,
}

/// Why the newest code is not served, and how often that changed.
#[derive(Clone, Default)]
struct News {
    nth: u64,
    wrong: Option<Arc<str>>,
}

#[derive(Default)]
struct Pages {
    made: u64,
    /// The news that each page has.
    told: IndexMap<u64, u64>,
    held: VecDeque<(u64, Arc<Notify>)>,
}

impl Dev {
    pub(crate) fn new() -> Dev {
        Dev { news: watch::Sender::new(News::default()), pages: Default::default(), missing: Default::default() }
    }

    /// Why the newest code can't be served. None: it is.
    pub(crate) fn says(&self, wrong: Option<&str>) {
        self.news.send_if_modified(|n| {
            let other = n.wrong.as_deref() != wrong;
            if other {
                *n = News { nth: n.nth + 1, wrong: wrong.map(Arc::from) };
            }
            other
        });
    }

    /// Note that this page has this news. Whether it had it before.
    fn tell(&self, page: u64, nth: u64) -> bool {
        let mut p = self.pages.lock().unwrap();
        if p.told.len() >= PAGES && !p.told.contains_key(&page) {
            p.told.shift_remove_index(0);
        }
        p.told.insert(page, nth) == Some(nth)
    }

    /// The end of a page that was made of the version `of`, or of any if that is empty.
    fn part(&self, of: &str, here: bool) -> String {
        let news = self.news.borrow().clone();
        let page = {
            let mut p = self.pages.lock().unwrap();
            p.made += 1;
            p.made
        };
        self.tell(page, news.nth);
        format!("<shadow-dev live-src=\"{DEV_PATH}?of={of}&amp;page={page}\" live-when=\"every 1s\" style=\"{PART}\">{}</shadow-dev>", shown(&news, here))
    }

    /// An answer as a page that keeps up: made of `of`, for a browser on this machine or not.
    pub(crate) fn follow(&self, of: &str, here: bool, headers: Vec<(String, String)>, body: Bytes) -> (Vec<(String, String)>, Bytes) {
        // The policy of a page lets the script run, and nothing but a page has it.
        let runs = |(k, v): &(String, String)| k.eq_ignore_ascii_case("content-security-policy") && is_page_policy(v);
        let Some(page) = std::str::from_utf8(&body).ok().filter(|_| headers.iter().any(runs)) else { return (headers, body) };
        // Markup alone is a page for a browser too, and comes without the script.
        let script = if page.contains(LIVE_JS) { String::new() } else { format!("<script>{LIVE_JS}</script>") };
        // A live view changes in place, and keeps its model as far as the new code goes on with it.
        let of = if is_live_page(page) { "" } else { of };
        let page = format!("{page}{script}{}", self.part(of, here));
        // A copy that the browser keeps would be of the code before.
        let stale = |k: &str| ["cache-control", "etag", "last-modified", "expires"].iter().any(|x| k.eq_ignore_ascii_case(x));
        let mut headers: Vec<_> = headers.into_iter().filter(|(k, _)| !stale(k)).collect();
        for policy in headers.iter_mut().filter(|x| runs(x)) {
            policy.1 += &format!("; report-uri {DEV_PATH}");
        }
        headers.push(h("cache-control", "no-store"));
        (headers, page.into())
    }

    /// A page in the server's own words that keeps up too.
    pub(crate) fn follow_own(&self, of: &str, here: bool, own: Own) -> Own {
        let page = String::from_utf8_lossy(&own.body).replacen("</head>", &format!("<script>{LIVE_JS}</script></head>"), 1);
        let mut headers: Vec<_> = own.headers.into_iter().filter(|(k, _)| k != "content-security-policy").collect();
        headers.push(h("content-security-policy", csp()));
        Own::new(own.status, headers, format!("{page}{}", self.part(of, here)).into())
    }
}

/// A browser says that it left something out of a page. If that is a picture of a site that the app
/// doesn't name, the log says so, once for each page of a version.
pub(crate) fn reported(st: &State, dev: &Dev, headers: &[(String, String)], report: &[u8]) {
    let asked = header(headers, "content-type").is_some_and(|t| t.starts_with(REPORT));
    let Some((page, site)) = left_out(report).filter(|_| asked) else { return };
    let mut missing = dev.missing.lock().unwrap();
    if missing.len() >= PAGES {
        missing.shift_remove_index(0);
    }
    if missing.insert([version(st), page.clone(), site.clone()]) {
        let router = st.current().and_then(|h| h.rec.config.routes.get(ROUTER).cloned()).unwrap_or_else(|| "the router".into());
        (st.log)(&format!("{}: {page} shows no pictures from {site} until {router} names that site: Router.images(.., [\"{site}\"])", st.env));
    }
}

/// The page that a browser reports of, and the site of the picture that it left out.
fn left_out(report: &[u8]) -> Option<(String, String)> {
    let all: serde_json::Value = serde_json::from_slice(report).ok()?;
    let said = |k: &str| all["csp-report"][k].as_str();
    let at = |k: &str| url::Url::parse(said(k)?).ok().filter(|u| matches!(u.scheme(), "http" | "https"));
    let of_pictures = said("effective-directive").or(said("violated-directive"))?.starts_with("img-src");
    of_pictures.then_some(())?;
    Some((at("document-uri")?.path().into(), at("blocked-uri")?.origin().ascii_serialization()))
}

/// What is wrong, to read in the page. Only somebody at this machine reads more than that.
fn shown(news: &News, here: bool) -> String {
    match &news.wrong {
        Some(wrong) if here => format!("<div role=\"alert\" style=\"{BOX}\">{}</div>", escape(wrong.trim_end())),
        _ => String::new(),
    }
}

/// The version served, as pages call it.
pub(crate) fn version(st: &State) -> String {
    let etag = st.current().map(|h| h.etag).unwrap_or_default();
    Sha256::digest(etag.as_bytes())[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// An answer that is held, until another has to be.
struct Turn<'a> {
    dev: &'a Dev,
    page: u64,
    over: Arc<Notify>,
}

impl<'a> Turn<'a> {
    fn new(dev: &'a Dev, page: u64) -> Turn<'a> {
        let over = Arc::new(Notify::new());
        let mut p = dev.pages.lock().unwrap();
        p.held.push_back((page, over.clone()));
        if p.held.len() > MOST_HELD
            && let Some((_, first)) = p.held.pop_front()
        {
            first.notify_one();
        }
        Turn { dev, page, over }
    }
}

impl Drop for Turn<'_> {
    fn drop(&mut self) {
        let mut p = self.dev.pages.lock().unwrap();
        p.held.retain(|(page, over)| *page != self.page || !Arc::ptr_eq(over, &self.over));
    }
}

/// What is new for the page that asks, once there is something, or as it was after a while.
pub(crate) async fn answer(st: &State, dev: &Dev, uri: &str, headers: &[(String, String)], here: bool) -> Response<Body> {
    let (_, query) = path_and_query(uri);
    let of = |k: &str| query.trim_start_matches('?').split('&').find_map(|p| p.strip_prefix(k)?.strip_prefix('=')).unwrap_or_default();
    let page: u64 = of("page").parse().unwrap_or_default();
    // Asked by the script of a page, and never as a page itself.
    if header(headers, "x-live").is_none() || page == 0 {
        return response(404, &[h("cache-control", "no-store")], full("no such page\n"));
    }
    let (mut held, mut news, mut stop) = (st.held.subscribe(), dev.news.subscribe(), st.stop.subscribe());
    let turn = Turn::new(dev, page);
    let mut long = std::pin::pin!(tokio::time::sleep(HELD));
    let mut over = false;
    let says = loop {
        if !of("of").is_empty() && version(st) != of("of") {
            break again(headers);
        }
        let now = news.borrow_and_update().clone();
        if !dev.tell(page, now.nth) || over {
            break shown(&now, here);
        }
        tokio::select! {
            _ = held.changed() => {}
            _ = news.changed() => {}
            _ = turn.over.notified() => over = true,
            _ = &mut long => over = true,
            _ = stopped(&mut stop) => over = true,
        }
    };
    response(200, &[h("content-type", "text/html; charset=utf-8"), h("cache-control", "no-store")], full(says))
}

/// The page is to be loaded again. It says itself where it is, as its address can have changed
/// since. (With only `0`, a browser would jump to the `#part` in the address, and load nothing.)
fn again(headers: &[(String, String)]) -> String {
    let at = header(headers, "referer").and_then(|r| r.split_once("://")?.1.split_once('/')).map(|(_, path)| path.split('#').next().unwrap_or_default());
    let to = at.filter(|p| !p.starts_with(['/', '\\'])).map(|p| format!("; url=/{}", escape(p))).unwrap_or_default();
    format!("<meta http-equiv=\"refresh\" content=\"0{to}\">")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_page_is_loaded_again_where_it_is_and_nowhere_else() {
        let from = |r: &str| again(&[h("referer", r)]);
        assert_eq!(from("http://localhost:8080/notes?tag=a&b=1"), r#"<meta http-equiv="refresh" content="0; url=/notes?tag=a&amp;b=1">"#);
        assert_eq!(from("http://localhost:8080/"), r#"<meta http-equiv="refresh" content="0; url=/">"#);
        assert_eq!(from("http://localhost:8080/a\"><b>"), r#"<meta http-equiv="refresh" content="0; url=/a&quot;&gt;&lt;b&gt;">"#);
        // Another site, if a browser took it for one.
        for other in ["http://localhost:8080//evil.example/", "http://localhost:8080/\\evil.example/", "about:blank", ""] {
            assert_eq!(from(other), r#"<meta http-equiv="refresh" content="0">"#, "{other}");
        }
        assert_eq!(again(&[]), r#"<meta http-equiv="refresh" content="0">"#);
    }

    #[test]
    fn a_browser_says_which_picture_it_left_out() {
        let of = |directive: &str, picture: &str| {
            let said = serde_json::json!({ "document-uri": "http://localhost:8080/photos?all", "effective-directive": directive, "blocked-uri": picture });
            left_out(serde_json::json!({ "csp-report": said }).to_string().as_bytes())
        };
        let named = |site: &str| Some(("/photos".to_string(), site.to_string()));
        assert_eq!(of("img-src", "https://images.example.com/a.png?b=c"), named("https://images.example.com"));
        assert_eq!(of("img-src", "http://localhost:9000/a.png"), named("http://localhost:9000"));
        assert_eq!(of("script-src-elem", "https://images.example.com/a.js"), None);
        assert_eq!(of("img-src", "blob"), None);
        for other in ["", "{}", "[]", "{\"csp-report\":1}", "{\"csp-report\":{\"effective-directive\":\"img-src\"}}"] {
            assert_eq!(left_out(other.as_bytes()), None, "{other}");
        }
    }

    #[test]
    fn the_newest_pages_are_known() {
        let dev = Dev::new();
        assert!(!dev.tell(1, 0) && dev.tell(1, 0) && !dev.tell(1, 1));
        for page in 2..=PAGES as u64 + 1 {
            dev.tell(page, 1);
        }
        assert!(!dev.tell(1, 1), "forgotten, so told again");
        assert_eq!(dev.pages.lock().unwrap().told.len(), PAGES);
    }
}
