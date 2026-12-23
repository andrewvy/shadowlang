//! A page's policy says what it may load, but not which sites a browser may turn to before it loads anything, and not where it
//! sends reports. So neither markup nor a header asks for that.

use crate::regions::{check, check_stops};

const APP: &str = r#"
fn rel(words: Text): Text { Html.render(<a href="/x" rel={words}>x</a>) }
fn named(name: Text): Text { Html.render(Html.el("link", [Html.attr(name, Some("Preconnect icon"))], [])) }
fn loads(what: Text): Text { Html.render(<link rel="preload" as={what} href="/x"/>) }
fn said(link: Text): Option<Text> { Response.header(Response.withHeader(Response.ok("x"), "Link", link), "link") }
fn set(name: Text, value: Text): Text { Option.withDefault(Response.header(Response.withHeader(Response.ok("x"), name, value), name), "") }
fn kind(r: Response): Text { Option.withDefault(Response.header(r, "content-type"), "") }
"#;

fn with(cases: &[&str]) -> String {
    let fns = cases.iter().enumerate().map(|(i, body)| format!("fn c{i}(): Text {{ {body} }}\n"));
    std::iter::once(APP.to_string()).chain(fns).collect()
}

#[test]
fn a_link_in_a_page_connects_to_no_other_site_early() {
    let cases = [
        (r#"rel("noopener  external")"#, r#""<a href=\"/x\" rel=\"noopener  external\">x</a>""#),
        (r#"rel("noopener PreConnect\tdns-prefetch\nexternal")"#, r#""<a href=\"/x\" rel=\"noopener external\">x</a>""#),
        (r#"rel("prerender")"#, r#""<a href=\"/x\" rel=\"\">x</a>""#),
        // Words that only have it in them are others.
        (r#"rel("my-preconnect preload")"#, r#""<a href=\"/x\" rel=\"my-preconnect preload\">x</a>""#),
        (r#"rel("Prefetch modulepreload next")"#, r#""<a href=\"/x\" rel=\"next\">x</a>""#),
        (r#"loads("Script")"#, r#""<link rel=\"preload\" as=\"\" href=\"/x\">""#),
        (r#"loads("style")"#, r#""<link rel=\"preload\" as=\"style\" href=\"/x\">""#),
        (r#"named("REL")"#, r#""<link rel=\"icon\">""#),
        (r#"named("title")"#, r#""<link title=\"Preconnect icon\">""#),
        (
            r#"Option.withDefault(said("</next>; rel=next, </style.css>; rel=preload; as=style"), "none")"#,
            r#""</next>; rel=next, </style.css>; rel=preload; as=style""#,
        ),
    ];
    let names: Vec<String> = (0..cases.len()).map(|i| format!("c{i}")).collect();
    let want: Vec<(&str, &str)> = names.iter().zip(&cases).map(|(n, (_, want))| (n.as_str(), *want)).collect();
    check(&with(&cases.map(|(body, _)| body)), &want);
}

#[test]
fn nor_does_a_header() {
    let cases = [
        r#"Option.withDefault(said("<https://a.example>; rel=preconnect"), "")"#,
        r#"Option.withDefault(said("</a>; rel=next, <https://a.example>; rel=\"x DNS-Prefetch\""), "")"#,
        r#"Option.withDefault(said("<https://a.example>; rel=\"pre\\connect\""), "")"#,
        r#"Option.withDefault(said("<https://a.example>; rel=Prefetch"), "")"#,
        r#"Option.withDefault(said("<https://a.example>; rel=modulepreload"), "")"#,
        r#"Option.withDefault(said("<https://a.example>; rel=preload; As = \"scr\\ipt\""), "")"#,
    ];
    let words = ["preconnect", "dns-prefetch", "preconnect", "prefetch", "modulepreload", "as=script"];
    let says = words.map(|w| format!("header Link says {w}, which has browsers turn to another site early, which the policy of a page doesn't cover"));
    let names: Vec<String> = (0..cases.len()).map(|i| format!("c{i}")).collect();
    check_stops(&with(&cases), &names.iter().zip(&says).map(|(n, s)| (n.as_str(), s.as_str())).collect::<Vec<_>>());
}

#[test]
fn a_header_sends_no_browser_elsewhere() {
    let cases = [
        (
            r#"set("Reporting-Endpoints", "x=\"https://a.example\"")"#,
            "Reporting-Endpoints has browsers report on the app's pages to any address, which the policy of a page doesn't cover",
        ),
        (r#"set("report-to", "{}")"#, "report-to has browsers report on the app's pages to any address, which the policy of a page doesn't cover"),
        (r#"set("NEL", "{}")"#, "NEL has browsers report on the app's pages to any address, which the policy of a page doesn't cover"),
        (r#"set("speculation-rules", "\"/rules\"")"#, "speculation-rules has browsers load other pages early, which the policy of a page doesn't cover"),
        (r#"set("alt-svc", "h3=\"a.example:443\"")"#, "alt-svc has browsers connect to another server, which the policy of a page doesn't cover"),
        (
            r#"set("x-dns-prefetch-control", "on")"#,
            "x-dns-prefetch-control has browsers look up the sites that links lead to, which the policy of a page doesn't cover",
        ),
        (
            r#"set("Access-Control-Allow-Origin", "*")"#,
            "Access-Control-Allow-Origin says what other sites may do: that is a setting of the route, `Router.cors`, which a review shows",
        ),
    ];
    let says: Vec<(String, String)> = cases.iter().enumerate().map(|(i, (_, says))| (format!("c{i}"), format!("header {says}"))).collect();
    check_stops(&with(&cases.map(|(body, _)| body)), &says.iter().map(|(n, s)| (n.as_str(), s.as_str())).collect::<Vec<_>>());
    check(&with(&[r#"set("x-dns-prefetch-control", "off")"#, r#"set("x-total", "3")"#]), &[("c0", r#""off""#), ("c1", r#""3""#)]);
}

/// A page is made with markup. Nothing else is sent as one.
#[test]
fn a_page_is_not_written_by_hand() {
    let cases = [
        r#"kind(Response.bytes(200, "Text/HTML; charset=utf-8", Bytes.fromText("<p>x")))"#,
        r#"kind(Response.stream(200, "application/xhtml+xml", fn() => Stream.write("<p>x")))"#,
        r#"kind(Response.withHeader(Response.text(200, "<p>x"), "content-type", "text/html"))"#,
    ];
    let types = ["Text/HTML; charset=utf-8", "application/xhtml+xml", "text/html"];
    let says =
        types.map(|t| format!("content type {t} would let the body run script: make pages with markup and Response.html, and send files with Response.file"));
    check_stops(&with(&cases), &[("c0", &says[0]), ("c1", &says[1]), ("c2", &says[2])]);
    let fine = [
        r#"kind(Response.bytes(200, "application/rss+xml", Bytes.fromText("<rss/>")))"#,
        r#"kind(Response.withHeader(Response.text(200, "a"), "content-type", "image/svg+xml"))"#,
    ];
    check(&with(&fine), &[("c0", r#""application/rss+xml""#), ("c1", r#""image/svg+xml""#)]);
}
