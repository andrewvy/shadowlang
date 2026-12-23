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

- Compare with [db.eq], [db.ne], [db.lt], [db.le], [db.gt], [db.ge], [db.isIn], [db.contains], [db.containsIgnoreCase] and [db.startsWith], and put conditions together with [db.and], [db.or] and [db.not]. Several [db.where]s must all hold.
- [db.all] gives the rows, [db.rows] the rows with their keys, [db.first] one of them, [db.count] only how many, and [db.exists] whether there is any.

None comes before every Some, false before true, and text is ordered by code point. A type whose constructors take no arguments goes by the order it names them in, or by its own `Eq` and `Order`: with `type Priority = Low | Normal | High`, `db.ge(.priority, Normal)` keeps the normal and the high ones, and `db.desc(.priority)` puts the high ones first. The key breaks the last tie, so the order is always the same.

Dates, times and decimals of std go by what they are: `db.lt(.due, today)` keeps what is overdue, `db.desc(.total)` puts the largest total first, and a total of 3.50 is equal to one of 3.5.

A field can be inside another: `db.eq(.address.city, "Oslo")`.

An opaque type around one value, such as `opaque type Email = { raw: Text }`, is kept as that value. Whether its `Eq` and `Order` go by it too, as a database does, is for its own module to say: `impl Column<Email> {}`, with `Column.Email` in the type's `for` list. Then `db.eq(.billedTo, email)` works, and any code can read the value inside, as a query does. A query on a type that doesn't say so is an error when the code is saved.

No query looks at a field labelled `@Secret`, and no [db.unique] or [db.references] is on one: which rows come back would say what is in there. To find a row by a key, keep the key's hash in a field of its own, without the label, and look for that.

A list, a whole record or a constructor with arguments is JSON in a table, which no database compares the way Shadowlang does. A query on such a field is an error when the code is saved: keep what you look for in a field of its own. A function of yours that takes any field says so with `Column`:

```text
fn newest<k, r, a: Order + Column, e>(t: Table<k, r, {e}>, f: Field<r, a>): Option<r> / {e} { db.first(db.from(t) |> db.orderBy(db.desc(f))) }
```

## Filters and search

What a visitor fills in may be missing. [db.whereSome] keeps the rows whose field equals the value, and every row if there is none. [db.containsIgnoreCase] takes capitals and small letters as the same, and an empty text is in every one:

```text
fn list(req: Request): List<Todo> / {Db} {
  db.from(todos)
    |> db.whereSome(.tag, Request.query(req, "tag"))
    |> db.where(db.containsIgnoreCase(.title, Option.withDefault(Request.query(req, "q"), "")))
    |> db.orderBy(db.asc(.due))
    |> db.limit(50)
    |> db.all
}
```

To see whether something is taken, ask with [db.exists]: `db.exists(db.from(users) |> db.where(db.eq(.email, email)))`.

A search goes by code points, as a database does it. So `db.contains(.title, "👍")` finds "👍🏽", which `Text.contains` doesn't.

## Rows and what they point to

When a field holds the key of a row in another table, [db.with] gets those rows too, all at once:

```text
let page = db.from(orders) |> db.where(db.eq(.open, true)) |> db.limit(50) |> db.all |> db.with(.customer, customers);
List.map(page, fn(x) => match x.other { Some(c) => c.name, None => "(gone)" })
```

Each `x.row` is an order, and `x.other` its customer, or None if no row has that key. With the keys of the orders too, the field is one of `.value`: `db.rows(q) |> db.with(.value.customer, customers)`.

## Pages

[db.page] gives a page and a cursor for the next. It finds its place by the last row it gave, so it stays fast deep in a table, and rows that others add meanwhile don't shift it:

```text
let page = db.page(db.from(todos) |> db.orderBy(db.desc(.due)), 50, Option.andThen(Request.query(req, "after"), fn(t) => db.cursorFrom(t)));
```

[db.cursorText] writes the cursor for a link, and [db.cursorFrom] reads it back.

## Unique fields

What is always true of a table stands above it, in `#[..]`. [db.unique] says that no two rows have the same value in a field:

```text
#[db.unique(.email)]
table people: Table<Int, Person>
```

With [db.then], no two rows have the same values in all of the fields together. So `#[db.unique(.customer) |> db.then(.number)]` numbers the invoices of each customer for themselves. A row with `None` in one of the fields is like no other.

A write that would make two rows alike stops the code, and nothing of its transaction goes in. The request gets a `409` that says "there is already one with the same email". To answer it in your own words, make the change inside [db.attempt]:

```text
match db.attempt(fn() => Table.put(people, id, person)) {
  Ok(_) => Response.redirect("/people/${id}"),
  Err(no) => signUp(person, "Somebody else has this ${Text.join(no.fields, " and ")}"),
}
```

If a write breaks several rules, `no` is one of them. Asking with [db.exists] first is no replacement: two people who send a form at the same moment both hear that the name is free.

Values are the same if `==` says so, and `Ada@b.c` is not `ada@b.c`. For one account per address, keep addresses in small letters (`Text.lower`).

## References

[db.references] says that a field has the key of a row in another table, and that this row is there:

```text
#[db.references(.customer, customers)]
table invoices: Table<Int, Invoice>
```

An invoice for a customer who doesn't exist isn't written, and the request gets a `409` that says "there is no such customer". A customer who has invoices isn't deleted, and that `409` says "it is still in use". As with a unique field, [db.attempt] gives both to code: `no.rule` is then "references" or "inUse".

A field that may be empty, such as `quote: Option<Int>`, takes [db.mayReference]. None refers to nothing.

A delete can also go on to the rows that refer to the one that goes. With [db.cascade] they are deleted too, and with [db.clear] their field becomes None:

```text
#[db.references(.invoice, invoices) |> db.cascade]
table lines: Table<Int, Line>

#[db.mayReference(.quote, quotes) |> db.clear]
table invoices: Table<Int, Invoice>
```

Code that deletes an invoice then deletes its lines without having `Db<lines>` among its effects, since the table says so and not the code. The review of a promote counts it among what the route writes.

## Indexes

Without an index, a database looks at every row to find those with a certain value. From about ten thousand rows on, that is what makes a page slow. An index changes how long a query takes, and never its answer:

```text
#[db.index(.status) |> db.then(.due)]
table invoices: Table<Int, Invoice>
```

This one serves a query for a `status`, also when it asks for a range of `due` or sorts by it. It doesn't serve a query for `due` alone. So start with what is compared by [db.eq], and end with what a list is sorted by. A unique field has an index already, and so does a reference.

An index serves [db.eq], [db.isIn], [db.lt] and the like, [db.startsWith] and [db.orderBy]. [db.contains] looks at every row all the same. Each index makes every write a little slower, so have those that your pages ask for.

On Postgres, the texts of a row in an index have at most about 2,700 bytes together.

## New rules for a table with rows

A rule holds from the next promote on, for the rows that are there too. If some of them break it, the server goes on with the version before, and `shadow promote` ends with an error that says how many there are:

```text
✓ live is now solar-birch f40910
  the server stays on bronze-eagle 8da022: table invoices: 3 rows have the same `number` as another row, and the new version says that no two may
  Once that is put right, it goes on by itself. To take the change back: shadow rollback live
```

A rollback never waits for a rule.

While the database makes an index, the version before goes on answering, and requests that write wait: a second or two for a million rows.

## Transactions

[db.atomic] runs a function so that everything it does to tables goes in together or not at all, as if nothing else had run meanwhile. An answer of `Err` takes everything back, and so does `Fail.fail`:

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
