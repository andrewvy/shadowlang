# shadowlang/db

Typed queries over an app's tables, and transactions.

A query is a value made from a table and field paths, never SQL text. A misspelt field is an error when the code is saved, and nothing a visitor types can change what a query means. The answers are the same on every database.

## Install

```sh
shadow lib add shadowlang/db
```

## Asking

Start from a table, say what to keep and in which order, and run it:

```text
db.from(todos)
  |> db.where(db.eq(.done, false))
  |> db.where(db.or(db.lt(.due, Some(today)), db.contains(.title, "urgent")))
  |> db.orderBy(db.asc(.due))
  |> db.limit(20)
  |> db.all
```

- Compare with [db.eq], [db.ne], [db.lt], [db.le], [db.gt], [db.ge], [db.isIn], [db.contains] and [db.startsWith], and put conditions together with [db.and], [db.or] and [db.not]. Several [db.where]s must all hold.
- [db.all] gives the rows, [db.rows] the rows with their keys, [db.first] one of them, and [db.count] only how many.

None comes before every Some, false before true, and text is ordered by code point. The key breaks the last tie, so the order is always the same.

## Pages

[db.page] gives a page and a cursor for the next. It finds its place by the last row it gave, so it stays fast deep in a table, and rows that others add meanwhile don't shift it:

```text
let page = db.page(db.from(todos) |> db.orderBy(db.desc(.due)), 50, Option.andThen(Request.query(req, "after"), fn(t) => db.cursorFrom(t)));
```

[db.cursorText] writes the cursor for a link, and [db.cursorFrom] reads it back.

## Transactions

[db.atomic] runs a function so that everything it does to tables goes in together or not at all, as if nothing else had run meanwhile. `Fail.fail` inside it takes everything back:

```text
match catch(fn() => db.atomic(fn() => {
  let left = Option.withDefault(Table.get(seats, show), 0);
  if left == 0 { Fail.fail("sold out") } else { Table.put(seats, show, left - 1) }
})) { Ok(_) => "Booked", Err(why) => why }
```

It may run the function more than once, so requests to other services are refused inside it. Queue a job instead: the job goes in with the writes.

## Permissions

The library itself reaches no table, so there is nothing to allow when you add it. A query performs `Db` for the table it reads and no other: `db.all(db.from(todos))` performs `Db<todos>`. A function that takes any query names what the query performs:

```text
fn titles<e>(q: db.Query<Text, Todo, {e}>): List<Text> / {e} { List.map(db.all(q), fn(t) => t.title) }
```
