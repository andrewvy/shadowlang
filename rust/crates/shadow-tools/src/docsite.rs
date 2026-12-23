//! A branch's docs as files: an HTML page and a Markdown copy for every guide, namespace page
//! and definition, an index, and `llms.txt` (`shadow doc --out site/`). The Hub serves the
//! same Markdown copies and `llms.txt` from [`llms_txt`] and [`DocView::page_markdown`].

use crate::docview::{DocView, ShownLink, doc_view};
use shadow_codebase::{Codebase, DocMap, NsMap};
use shadow_core::ast::Def;
use shadow_core::error::ShadowError;
use shadow_core::text::line;

type Result<T> = std::result::Result<T, Box<ShadowError>>;

/// One page of a site: a guide, a namespace page or a definition.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    /// "guide", "namespace" or a definition's kind.
    pub kind: String,
    pub name: String,
    pub title: String,
    pub summary: String,
    pub deprecated: bool,
}

/// The pages a branch's docs make: the README, guides in reading order, then namespace pages,
/// then definitions by name. Tests and the names a pinned library brings are left out.
pub async fn entries(envs: &mut shadow_deploy::env::Environments, ns: &NsMap, map: &DocMap) -> Result<Vec<(Entry, DocView)>> {
    let mut out = vec![];
    envs.cb.preload_docs(map.docs().cloned().collect()).await;
    if map.readme.is_some() {
        let v = doc_view(envs, ns, map, shadow_codebase::docs::README).await?;
        out.push((entry(&v, "readme"), v));
    }
    for g in crate::docview::guides_in(&mut envs.cb, ns, map, "").await {
        let v = doc_view(envs, ns, map, &g.name).await?;
        out.push((entry(&v, "guide"), v));
    }
    for p in map.pages.keys() {
        let v = doc_view(envs, ns, map, p).await?;
        out.push((entry(&v, "namespace"), v));
    }
    let names = own_names(&envs.cb, ns);
    for n in names {
        let v = doc_view(envs, ns, map, &n).await?;
        if v.kind == "test" {
            continue;
        }
        let k = v.kind.clone();
        out.push((entry(&v, &k), v));
    }
    Ok(out)
}

fn entry(v: &DocView, kind: &str) -> Entry {
    let summary = v.doc.as_ref().or(v.page.as_ref()).or(v.readme.as_ref()).map(|d| d.summary()).unwrap_or_default();
    let title = match kind {
        "guide" => v.sig.clone().unwrap_or_else(|| v.name.clone()),
        "readme" => "README".into(),
        _ => v.name.clone(),
    };
    Entry { kind: kind.into(), name: v.name.clone(), title, summary, deprecated: v.deprecated() }
}

/// The branch's own names: not a pinned library's (`std.List.take`), nor the pin itself.
pub fn own_names(cb: &Codebase, ns: &NsMap) -> Vec<String> {
    let libs: Vec<&String> = ns.iter().filter(|(_, h)| cb.try_def(h).is_some_and(|d| matches!(*d, Def::Lib(_)))).map(|(n, _)| n).collect();
    ns.keys().filter(|n| !libs.iter().any(|l| *n == *l || n.starts_with(&format!("{l}.")))).cloned().collect()
}

/// `llms.txt`: the title, then each page as a Markdown link with its first sentence.
/// `url(kind, name)` says where a page's Markdown copy is.
pub fn llms_txt(title: &str, about: &str, entries: &[Entry], url: &dyn Fn(&str, &str) -> String) -> String {
    let mut out = format!("# {title}\n");
    if !about.is_empty() {
        out.push_str(&format!("\n> {about}\n"));
    }
    let line = |e: &Entry| {
        let mut l = format!("- [{}]({})", e.title, url(&e.kind, &e.name));
        if e.deprecated {
            l.push_str(" (deprecated)");
        }
        if !e.summary.is_empty() {
            l.push_str(&format!(": {}", e.summary));
        }
        l
    };
    let guides: Vec<String> = entries.iter().filter(|e| e.kind == "readme" || e.kind == "guide").map(line).collect();
    if !guides.is_empty() {
        out.push_str(&format!("\n## Guides\n\n{}\n", guides.join("\n")));
    }
    let refs: Vec<String> = entries.iter().filter(|e| e.kind != "guide" && e.kind != "readme").map(line).collect();
    if !refs.is_empty() {
        out.push_str(&format!("\n## Reference\n\n{}\n", refs.join("\n")));
    }
    out
}

/// Where a page is in an exported site, relative to the site's top: `guides/intro`, `List.take`.
fn site_path(kind: &str, name: &str) -> String {
    match kind {
        "guide" => format!("guides/{name}"),
        "readme" => "README".into(),
        _ => name.to_string(),
    }
}

/// Links between the pages of an exported site, from a page at `depth` folders down.
fn site_link<'a>(own: &'a [String], depth: usize, ext: &'static str) -> impl Fn(&ShownLink) -> Option<String> + 'a {
    let up = "../".repeat(depth);
    move |l: &ShownLink| {
        let (page, anchor) = match l.kind.as_str() {
            "member" => match l.name.rsplit_once('.') {
                Some((o, m)) => (o.to_string(), format!("#{m}")),
                None => (l.name.clone(), String::new()),
            },
            "def" | "type" => (l.name.clone(), String::new()),
            "guide" if l.name == shadow_codebase::docs::README => return Some(format!("{up}{}", if ext == "html" { "index.html" } else { "README.md" })),
            "guide" => return Some(format!("{up}guides/{}.{ext}", l.name)),
            _ => return None,
        };
        own.contains(&page).then(|| format!("{up}{page}.{ext}{anchor}"))
    }
}

/// Every file of a static site: `index.html`, `llms.txt`, and an `.html` page and `.md` copy
/// for each entry.
pub async fn site(envs: &mut shadow_deploy::env::Environments, ns: &NsMap, map: &DocMap, title: &str) -> Result<Vec<(String, String)>> {
    let all = entries(envs, ns, map).await?;
    let own: Vec<String> = all.iter().filter(|(e, _)| e.kind != "guide" && e.kind != "readme").map(|(e, _)| e.name.clone()).collect();
    let mut files = vec![];
    let about = all.iter().find(|(e, _)| e.kind == "readme").and_then(|(_, v)| v.readme.as_ref()).map(crate::docview::readme_summary).unwrap_or_default();
    let front = all.iter().find(|(e, _)| e.kind == "readme").and_then(|(_, v)| v.readme.as_ref()).map(|r| r.html(&site_link(&own, 0, "html")));
    for (e, v) in &all {
        if e.kind == "readme" {
            files.push(("README.md".into(), v.page_markdown(&site_link(&own, 0, "md"))));
            continue;
        }
        // The code can have a name that no edit gave it, and each page is a file of that name.
        if e.name.contains(['/', '\\', ':']) {
            return Err(Box::new(ShadowError::simple("integrity", format!("the branch has `{}`, which no file can be called", line(&e.name)))));
        }
        let path = site_path(&e.kind, &e.name);
        let depth = path.matches('/').count();
        files.push((format!("{path}.md"), v.page_markdown(&site_link(&own, depth, "md"))));
        files.push((format!("{path}.html"), page_html(title, e, v, &site_link(&own, depth, "html"), depth)));
    }
    let entries: Vec<Entry> = all.iter().map(|(e, _)| e.clone()).collect();
    files.push(("llms.txt".into(), llms_txt(title, &about, &entries, &|k, n| format!("{}.md", site_path(k, n)))));
    files.push(("index.html".into(), index_html(title, front.as_deref(), &entries)));
    Ok(files)
}

fn esc(s: &str) -> String {
    shadow_docs::render::escape(s)
}

const STYLE: &str = "body{font:16px/1.6 system-ui,sans-serif;margin:0;color:#1d1d1f;background:#fff}\
main{max-width:72ch;margin:0 auto;padding:32px 20px}\
a{color:#2952cc}code,pre{font:13.5px/1.5 ui-monospace,monospace}\
pre{background:#f5f5f7;padding:12px 14px;border-radius:8px;overflow:auto}\
pre.sig{background:none;padding:0;font-size:14.5px}\
.result{color:#6e6e73;margin:-8px 0 16px}\
blockquote{margin:16px 0;padding:8px 14px;border-left:3px solid #d2d2d7}\
.deprecated{color:#b25000}.top{font-size:14px}\
ul.pages{list-style:none;padding:0}ul.pages li{margin:6px 0}.summary{color:#6e6e73}\
@media (prefers-color-scheme:dark){body{background:#161618;color:#f5f5f7}pre{background:#232326}a{color:#8ab4ff}.summary,.result{color:#a1a1a6}}";

fn shell(title: &str, site: &str, head: &str, depth: usize, body: &str) -> String {
    let up = "../".repeat(depth);
    format!(
        "<!DOCTYPE html>\n<html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\
<title>{}</title>{head}<style>{STYLE}</style></head><body><main><nav class=\"top\"><a href=\"{up}index.html\">{}</a></nav>{body}</main></body></html>\n",
        esc(title),
        esc(site)
    )
}

fn page_html(site: &str, e: &Entry, v: &DocView, url: &dyn Fn(&ShownLink) -> Option<String>, depth: usize) -> String {
    let file = site_path(&e.kind, &e.name);
    let md = format!("<link rel=\"alternate\" type=\"text/markdown\" href=\"{}.md\">", esc(file.rsplit('/').next().unwrap_or(&file)));
    let mut body = String::new();
    if e.kind != "guide" {
        body.push_str(&format!("<h1><code>{}</code></h1>", esc(&e.name)));
        if let Some(s) = v.sig.as_ref().filter(|_| e.kind != "namespace") {
            body.push_str(&format!("<pre class=\"sig\">{}</pre>", esc(s)));
        }
        if e.deprecated {
            body.push_str("<p class=\"deprecated\">Deprecated</p>");
        }
    }
    if let Some(p) = &v.page {
        body.push_str(&p.html(url));
    }
    if let Some(d) = &v.doc {
        body.push_str(&d.html(url));
    }
    if !v.members.is_empty() {
        body.push_str("<dl>");
        for (m, d) in &v.members {
            body.push_str(&format!("<dt id=\"{}\"><code>{}</code></dt><dd>{}</dd>", esc(m), esc(m), d.html(url)));
        }
        body.push_str("</dl>");
    }
    if !v.items.is_empty() {
        body.push_str("<ul class=\"pages\">");
        for i in &v.items {
            let link = url(&ShownLink { name: i.name.clone(), kind: "def".into(), hash: None });
            let name = match link {
                Some(u) => format!("<a href=\"{}\"><code>{}</code></a>", esc(&u), esc(&i.name)),
                None => format!("<code>{}</code>", esc(&i.name)),
            };
            body.push_str(&format!("<li>{name} <span class=\"summary\">{}</span></li>", esc(&i.summary)));
        }
        body.push_str("</ul>");
    }
    shell(&format!("{} · {site}", e.title), site, &md, depth, &body)
}

fn index_html(title: &str, readme: Option<&str>, entries: &[Entry]) -> String {
    // The README is the front page; without one, the site's title heads it.
    let mut body = match readme {
        Some(r) => r.to_string(),
        None => format!("<h1>{}</h1>", esc(title)),
    };
    let group = |kind: &dyn Fn(&Entry) -> bool, heading: &str| -> String {
        let rows: Vec<String> = entries
            .iter()
            .filter(|e| kind(e))
            .map(|e| {
                format!(
                    "<li><a href=\"{}.html\">{}</a>{} <span class=\"summary\">{}</span></li>",
                    esc(&site_path(&e.kind, &e.name)),
                    if e.kind == "guide" { esc(&e.title) } else { format!("<code>{}</code>", esc(&e.name)) },
                    if e.deprecated { " <span class=\"deprecated\">deprecated</span>" } else { "" },
                    esc(&e.summary)
                )
            })
            .collect();
        if rows.is_empty() { String::new() } else { format!("<h2>{heading}</h2><ul class=\"pages\">{}</ul>", rows.join("")) }
    };
    body.push_str(&group(&|e| e.kind == "guide", "Guides"));
    body.push_str(&group(&|e| e.kind != "guide" && e.kind != "readme", "Reference"));
    shell(title, title, "<link rel=\"alternate\" type=\"text/plain\" href=\"llms.txt\">", 0, &body)
}
