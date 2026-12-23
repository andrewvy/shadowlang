# shadowlang/records

Pages over any table. Say which fields to show and which form edits them, and people can list the rows, search and sort them, page through them, and add, change and remove them.

An admin area is a few of these behind a guard. So is a customer's own list of addresses.

## Install

```sh
shadow lib add shadowlang/records
shadow lib add shadowlang/form
shadow lib add shadowlang/db
```

It has no table of its own and nothing to allow. What your pages perform is `Db` for your table, and whatever your own functions for them do.

## Pages for a table

```text
type Item = {
  #[form.longest(80)] name: Text,
  branch: Text,
  #[form.label("In stock"), form.atLeast(0)] count: Int,
  price: std.Dec,
}
table items: Table<Text, Item>

fn itemForm(x: Item): form.Form<Item> { form.over(x) |> form.ask(.name) |> form.ask(.count) |> form.ask(.price) }

fn stock(branch: Text): records.Pages<{Db<items>, Random}> {
  let blank = Item { name: "", branch, count: 0, price: std.Dec.of(0, 0) };
  records.over(items, "/items", "Stock", page)
    |> records.only(db.eq(.branch, branch))
    |> records.show(.name)
    |> records.show(.count)
    |> records.show(.price)
    |> records.search(.name)
    |> records.orderBy(db.asc(.name))
    |> records.edits(itemForm)
    |> records.adds("Add an item", itemForm, blank, fn(_x: Item) => Bytes.hex(Random.bytes(6)))
    |> records.removes()
    |> records.pages
}
```

`page` is your app's own page around a title and what is in it: `fn page(title: Text, body: Html): Html`.

Nothing is offered that you don't ask for. Without [records.edits], [records.adds] and [records.removes], people can only look.

## Mounting them

A guard decides whose pages they are, and the library brings the routes:

```text
fn mine(me: Member, _req: Request): Result<records.Pages<{Db<items>, Random}>, HttpError> { Ok(stock(me.branch)) }

Route.with(mine, Router.routes([Router.nest("/items", records.routes())]))
```

The address in `nest` is the one you gave [records.over]. As the guard makes the pages for each request, it can also leave out `removes` for someone who may not do that.

## Who sees what

- **[records.only] is a wall, not a filter.** A row outside it can't be listed, opened, changed or removed, and its address answers 404.
- What the form doesn't ask for can't be changed by whoever sends it. A new row takes the rest from `blank`: here, its branch.
- What the form does ask for can be set to anything its rules let through. If it asks for the field that `only` looks at, people can move a row out of their own reach.

## Two people at once

Someone who saves a row that has changed since they opened it isn't let through. They see their own answers again, with a note, and saving once more keeps them.

## Columns

- [records.show] shows a field, and its heading sorts. The heading is the `form.label` before the field in its type, the same as in forms, or else its name in words. The first one links to the row's form.
- [records.column] is the same with a heading of your own.
- [records.drawn] draws the last column in your own way, such as a badge when there are none left.
- [records.computed] is worked out from the row, and doesn't sort.
- [records.search] looks for text in a field, letter case and all. With several, a row is found by any of them.

## After a change

[records.tell] runs in the same transaction as each change, with the row before and after it: to write down who did it, or to queue a job.

```text
records.tell(fn(c) => Table.put(log, Bytes.hex(Random.bytes(6)), Entry { by: me.name, item: c.key }))
```

[`example/stock.shd`](https://github.com/andrewvy/shadowlang/blob/main/libs/example/stock.shd) is a small app with all of this.

## Not for

A list with many thousand pages. It counts the rows and skips to the page that was asked for, which gets slower with the number of rows before it. [`db.page`](https://github.com/andrewvy/shadowlang/tree/main/libs/db) goes on from the last row instead.
