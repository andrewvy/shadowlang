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

Going from one such page to another feels like staying in one app: what is the same on both, such as the top bar, stays still, and the rest fades quickly. This is the browser's own work (Chrome, Safari and Firefox since 2026), so there is no script, and the address, Back and the scroll position are the browser's too. For a page you lay out yourself, put [ui.steady] in it.

Put `live-prefetch` on a part whose links only show pages, and the next page is usually there by the click.

## Components

| For | Use |
| --- | --- |
| Messages | [ui.notice], [ui.empty], [ui.badge] |
| Forms | [ui.field], [ui.fieldWrong], [ui.select], [ui.textArea], [ui.check], [ui.radios] |
| Actions | [ui.button], [ui.linkButton], [ui.buttonStyle] |
| Over the page | [ui.dialog], [ui.menu], [ui.toast] |
| Data | [ui.grid], [ui.table], [ui.facts], [ui.items], [ui.progress] |
| Long lists | [ui.pages], [ui.olderNewer], [ui.disclosure] |
| People and versions | [ui.avatar], [ui.principal], [ui.version] |

Tones (`Success`, `Attention`, `Danger`, `Info`, `Neutral`) mean the same thing everywhere: amber only when a person must act.

## Dialogs, menus and messages

These are the browser's own, so they need no script: Escape closes them, and the focus goes in and comes back. A button and what it opens share an `id`:

```shadow
let html = Html.render(<>{ui.dialogButton(Primary, "new", "New project")}{ui.dialog("new", "New project", <p>...</p>)}</>);
Text.contains(html, "commandfor=\"new\"") == true
```

Put [ui.toasts] on the page once. With `shadowlang/parts`, a handler then says what it did with `parts.inside("toasts", ui.toast(Success, "Saved"))`, and a dialog closes when the form in it is saved.

## Tables that sort

A [ui.Grid] says what a table's columns are, once. [ui.grid] draws it, with headings that sort it by changing `?sort=` in the address, and [ui.gridRow] draws one row, for a form that adds or changes one:

```shadow
let columns = [ui.sortable("name", "Name", fn(n: Text) => <b>{n}</b>)];
let sort = ui.sortFrom("-name", columns, ui.Sort { by: "name", down: false });
let g = ui.Grid { id: "people", columns, key: fn(n: Text) => n, sort, href: fn(s: ui.Sort) => "/people?sort=" ++ ui.sortText(s) };
Text.contains(Html.render(ui.grid(g, ["Bo", "Ada"], <p>Nobody yet</p>)), "aria-sort=\"descending\"")
```

The rows show in the order you give them: read `sort` to pick it. [ui.sortFrom] only answers with a column of the table, so a made-up `?sort=` does nothing.

## Your own theme and styles

[ui.pageWith] takes a [ui.Theme] (start from [ui.theme] and change what you need) and your own styles, which go in the same stylesheet. Classes for your own markup are under `ui.styles`, so `class={ui.styles.row()}` lines up with the rest.

Read [Building a page](building-a-page.md) for a whole page step by step.
