//! A page's policy says what it may load, but not which sites a browser may connect to before it loads anything. So neither
//! markup nor a header asks for that.

use crate::regions::{check, check_stops};

const APP: &str = r#"
fn rel(words: Text): Text { Html.render(<a href="/x" rel={words}>x</a>) }
fn named(name: Text): Text { Html.render(Html.el("link", [Html.attr(name, Some("Preconnect icon"))], [])) }
fn said(link: Text): Option<Text> { Response.header(Response.withHeader(Response.ok("x"), "Link", link), "link") }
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
        (r#"rel("my-preconnect prefetch")"#, r#""<a href=\"/x\" rel=\"my-preconnect prefetch\">x</a>""#),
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
    ];
    let says = |word: &str| format!("header Link says {word}, which has browsers connect to another site early, which the policy of a page doesn't cover");
    let (connect, prefetch) = (says("preconnect"), says("dns-prefetch"));
    check_stops(&with(&cases), &[("c0", &connect), ("c1", &prefetch), ("c2", &connect)]);
}
