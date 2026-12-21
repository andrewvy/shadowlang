# Building a page

This guide builds a project page: a top bar, a head band with tabs, a list, and a notice. See the [README](README.md) for installing.

## The frame

A top bar is a [ui.TopBar] record; [ui.bar] gives a plain one to start from:

```shadow
let top = ui.topBar(ui.bar("Acme"));
Text.contains(Html.render(top), "Acme") == true
```

## The head band and tabs

[ui.band] puts the title in the page's `<h1>` with a row of tabs under it. Mark the tab you are on with `current: true`:

```shadow
let tabs = [ui.Tab { label: "Overview", href: Some("/acme"), count: 0, current: true }, ui.Tab { label: "Issues", href: Some("/acme/issues"), count: 3, current: false }];
let head = ui.band("Acme", "A sample project", "Project", tabs);
Text.contains(Html.render(head), "aria-current") == true
```

## The body

Facts are label and value rows; an empty list says what will show there and how to start it:

```shadow
let body = <div>{ui.facts([ui.Fact { label: "Owner", value: "spring" }])}{ui.empty("No issues yet", "Issues people open show here.", "shadow issue new")}</div>;
Text.contains(Html.render(body), "No issues yet") == true
```

Put it together with [ui.page], and the stylesheet comes with it.
