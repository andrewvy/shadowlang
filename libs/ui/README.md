# shadowlang/ui

The design system Shadow Hub's pages are built from, as a library: a page frame, head bands and tabs, notices, empty states, badges, buttons, fields, facts, lists, tables and more, on a calm grey base that works without JavaScript.

Every class is a `shadowlang/css` style, so your own styles sit beside these and the page's stylesheet holds only what the page uses.

## Install

```sh
shadow lib add shadowlang/css
shadow lib add shadowlang/ui
```

It is pure: no effects to allow, no tables.

## A page

```shadow
let html = Html.render(ui.page("Hello", ui.topBar(ui.bar("Acme")), ui.noHead(), ui.notice(Success, "Saved", "Your changes are live.")));
Text.contains(html, "Your changes are live.") == true
```

[ui.page] takes the title, a top bar, a head band and the body. The head band is [ui.band] (a title with tabs), [ui.crumbs] (a path of links) or [ui.noHead]; the body is built from the components below.

## Components

| For | Use |
| --- | --- |
| Messages | [ui.notice], [ui.empty], [ui.badge] |
| Forms and actions | [ui.field], [ui.linkButton], [ui.buttonStyle] |
| Data | [ui.facts], [ui.table], [ui.items] |
| People and versions | [ui.avatar], [ui.principal], [ui.version] |

Tones (`Success`, `Attention`, `Danger`, `Info`, `Neutral`) mean the same thing everywhere: amber only when a person must act.

## Your own theme and styles

[ui.pageWith] takes a [ui.Theme] (start from [ui.theme] and change what you need) and your own styles, which go in the same stylesheet. Classes for your own markup are under `ui.styles`, so `class={ui.styles.row()}` lines up with the rest.

Read [Building a page](building-a-page.md) for a whole page step by step.
