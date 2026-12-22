# shadowlang/parts

Change parts of a page without loading it again, with no script of your own and no connection held open. A form is sent, the server answers with the pieces that changed, and those pieces are swapped in.

It sits between a plain page and a live view:

| | Plain page | `parts` | Live view |
| --- | --- | --- | --- |
| What a click costs | The whole page | The pieces that changed | One message on an open connection |
| The page's state | In the address and the tables | In the address and the tables | On the server, for each open page |
| Without the script | Works | Works, as a plain page | Shows the first view |
| Good for | Reading | Lists, forms, tables, search, settings | Editors, dashboards, games |

It is pure: no effects to allow, no tables.

## Install

```sh
shadow lib add shadowlang/parts
```

## A part is a function

Write each part of the page that can change as a function that returns a [parts.Part]. The page shows it with [parts.show], and an answer sends the same one, so the two cannot differ:

```shadow
let left = fn(n: Int) => parts.inside("left", <>{n} left</>);
Html.render(parts.show(left(3))) == "<div id=\"left\">3 left</div>"
```

## Forms

`live="parts"` on a form sends it without leaving the page. The request is the one the browser would send anyway, so `Request.form` and `FormBody` read it as usual. The handler answers with [parts.answer], which takes any number of parts:

```shadow
let removed = fn(req: Request) => parts.answer(req, "/todos", [parts.remove("todo-7"), parts.inside("left", <>2 left</>)]);
let plain = removed(Request.new("POST", "/todos/7/remove", ""));
Response.header(plain, "location") == Some("/todos")
```

The second argument is the page the form is on. A browser without the script goes there, and sees the same change.

After the answer the form is emptied, and a `<dialog>` it is in closes. When something is wrong, answer with [parts.refused]: the form is drawn again with your messages, and nothing is emptied. An answer with no parts, such as `Response.notFound`, shows its text at the top of the form.

`live-auto` sends the form when one of its fields changes, such as a checkbox.

## Links and search

`live="parts"` on a link, or on a form that asks (`method="get"`), changes the address too, so a reload, a bookmark and the Back button all work. The handler answers with [parts.page]: the parts for a reader who is on the page, and the whole page for one who comes to the address itself.

A search form with `live-auto` asks while someone types, and only the newest answer is shown. `live-address="off"` leaves the address as it is, for a link such as "Show more".

## The contents of a page

Between ordinary pages the browser can already keep the header still, and `ui.page` of `shadowlang/ui` asks it to. Use parts for it when something outside the contents has to last from page to page, such as a player, a chat or a half-written message. Then the contents are a part like any other:

```shadow
let contents = parts.inside("contents", <h1>Orders</h1>);
let orders = fn(req: Request) => parts.page(req, [contents], Html.page("Orders", <div><nav><a live="parts" href="/orders">Orders</a></nav>{parts.show(contents)}</div>));
Text.contains(Response.body(orders(Request.new("GET", "/orders", ""))), "<title>Orders</title>")
```

## What stays

Parts are fitted into the page rather than thrown in, so the reader keeps the focus, the scroll position, what they opened and what they are typing. Give the rows of a list an `id`, and each row stays itself when others come and go.

Put `autofocus` on a field to move the reader there when its part arrives.
