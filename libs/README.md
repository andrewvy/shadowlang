# The blessed libraries

Libraries written in Shadowlang that most apps want and std shouldn't carry, published as
`shadowlang/*`. Their source is in their public projects on the Hub, where they are changed, reviewed and
released; [`published`](published) names the releases this repository tests against. Two still have their source
here, [`ai`](ai/ai.shd) and [`anthropic`](anthropic/anthropic.shd), until their next release. All are pure except assets (`Derive`), the providers of mail
and models (`Net` for one host each), stripe (`Net` for its host, `Secrets` and
`Clock`), accounts and token, the ones with tables of their own.

| Library | Pins | What it gives |
| --- | --- | --- |
| `shadowlang/css` | | Styles as values: typed declarations (`css.padding([css.px(6), css.px(12)])`, `css.display(Flex)`), classes with hashed names (`css.style("btn", ..)` is `btn-3fa2c1`), states and media (`css.hover`, `css.child`, `css.narrow`), variants (`css.variant(btn, "primary", ..)`), tokens (`css.define`, `css.token`), and a checked stylesheet: a bad property, value or selector is left out and `css.problems(..)` says why |
| `shadowlang/ui` | css | Shadow Hub's design system: `ui.page`, `ui.topBar`, head bands and tabs (`ui.band`, `ui.crumbs`, `ui.tabs`), notices, empty states, badges, buttons, fields, dialogs, menus, messages, facts, item lists, tables that sort (`ui.grid`), pages, avatars, people, versions with word names (`amber-fjord`), who did it (`ui.principal`), terminal figures; a `ui.Theme`, its tokens as `ui.t.*`, and every class as `ui.styles.*` |
| `shadowlang/form` | ui | Forms as values: `form.over(row) \|> form.ask(.minutes)` draws the form, reads what was sent into the record, and draws it again with what is wrong next to each field. A field's label and rules stand before it in its type, `#[form.label("Takes"), form.between(5, 480)] minutes: Int`. Fields are typed paths, and what a form doesn't ask for can't be sent |
| `shadowlang/records` | db, form, ui | Pages over any table: `records.over(items, "/items", "Stock", page) \|> records.show(.name) \|> records.edits(itemForm)` lists the rows, sorts, searches and pages through them, and adds, changes and removes them. `records.only` keeps each customer to their own rows, and someone who saves over another's change is told first |
| `shadowlang/access` | | Who may do what, as rules: `access.allow([See, Edit], "its editors", isEditor)`. A route asks with `access.find(rules(), me, Edit, Table.get(docs, id))?` (404 for what they may not see, 403 with the reason), a page with `access.can` |
| `shadowlang/highlight` | css | Shadowlang source split into pieces (keywords, text, comments, type names, labels, numbers) and shown marked: `highlight.source(text)` |
| `shadowlang/markdown` | css | Markdown to safe `Html` for text from strangers: `markdown.render(text)`. No raw HTML, links through Html's URL check, images shown as links |
| `shadowlang/assets` | | Images and stylesheets as recipes the runtime makes once and serves for good: `assets.cover(photo, 400, 300)`, `assets.contain(..)`, responsive `assets.picture(..)` and `assets.srcset(..)`, `assets.stylesheet([site, more])`, `assets.preloadFont(..)`, and `assets.warm` to make an upload's sizes when it is saved. The one library that performs an effect (`Derive`), so an app adds it with `shadow lib add shadowlang/assets --allow Derive` |
| `shadowlang/passkeys` | | Passkeys (WebAuthn Level 3): the options a browser is asked with, and the checks of what it answers. The app keeps the credentials and challenges |
| `shadowlang/parts` | | Between a plain page and a live view: a form, link or search with `live="parts"` changes the pieces of the page that its answer names, `parts.answer(req, "/todos", [parts.append("rows", row), parts.inside("count", n)])`, and works as a plain page without the script |
| `shadowlang/format` | | Values as people read them: `format.ago`, `format.count(3, "file", "files")`, `format.money`, `format.bytes`, dates with the month as a word |
| `shadowlang/tzdata` | | The IANA time zones as `std.Zone` values: `tzdata.zone("Europe/Oslo")`, and `tzdata.names()` for a menu. Written by [`tzdata.py`](tzdata.py) from an IANA release |
| `shadowlang/email` | | A message, the `Email` effect that sends it, and `email.outbox`, which keeps mail for tests. A provider's library handles the effect |
| `shadowlang/resend`, `shadowlang/postmark` | email | `resend.with(key, sender, f)` sends the mail of `f` through that provider. Each may reach its own host and no other: `shadow lib add shadowlang/resend --allow 'Net<https://api.resend.com>'` |
| [`shadowlang/ai`](ai/ai.shd) | | Asking language models: `ai.text(question)`, `ai.read` for answers in your own types, `ai.run` for tools the model may call, and `ai.scripted`, which answers in tests. A provider's library handles its `Model` effect |
| [`shadowlang/anthropic`](anthropic/anthropic.shd) | ai | `anthropic.with(key, f)` has Claude answer what `f` asks. It may reach its own host and no other: `shadow lib add shadowlang/anthropic --allow 'Net<https://api.anthropic.com>'` |
| `shadowlang/stripe` | | Payments and subscriptions through Stripe: `stripe.checkout`, `stripe.billing`, `stripe.refund`, `stripe.event` for what Stripe reports, checked by its signature, and `stripe.scripted` for tests. It may reach its own host and no other: `shadow lib add shadowlang/stripe --allow 'Net<https://api.stripe.com>,Secrets,Clock'` |
| `shadowlang/accounts` | email, passkeys, ui | People who sign in, with a code by email or a passkey: `accounts.routes()` brings the pages, `Route.with(accounts.signedIn, ..)` gives your handlers the person, and the library keeps its own tables. Also sign-up by invitation, and ending sessions: `shadow lib add shadowlang/accounts --allow 'Clock,Log,Random,RateLimit,Test'` |
| `shadowlang/token` | db | What you hand out that works once or for a while: invitations, links, API keys. `token.give`, `token.look`, `token.take` (one of two at the same time gets it), `token.bearer` as a guard, and a list to end them from. Keeps their hashes in its own table: `shadow lib add shadowlang/token --allow 'Clock,Random'` |

Two more are about databases:

| Library | What it gives |
| --- | --- |
| `shadowlang/db` | Typed queries as values, each performing `Db` for its own table: field paths (`.done`, `.by.name`), conditions, order, paging with cursors, `db.atomic` transactions, and `db.eval`, the reference every database's answers are tested against |
| [`shadowlang/postgres`](../rust/crates/shadow-libs/libs/postgres/postgres.shd) | The Postgres wire protocol over `Net`: TLS upgrade (done by the runtime), SCRAM-SHA-256 sign-in, statements with bound parameters. `shadow serve --db postgres://...` runs it in a sandbox of its own, with its own fuel and only the database's origin. Apps don't call it |

[`example/app.shd`](example/app.shd) pins ui, css, highlight and markdown and builds a library's
page from them; [`example/mail.shd`](example/mail.shd) sends mail,
[`example/queries.shd`](example/queries.shd) queries its own tables,
[`example/assistant.shd`](example/assistant.shd) asks a model,
[`example/shop.shd`](example/shop.shd) takes a payment,
[`example/members.shd`](example/members.shd) has people sign in,
[`example/invites.shd`](example/invites.shd) hands out invitations and API keys,
[`example/stock.shd`](example/stock.shd) lists and edits a table, and
[`example/todos.shd`](example/todos.shd) is a list that changes without loading its page again.

## Using them

```sh
shadow lib add shadowlang/css
shadow lib add shadowlang/ui
```

They come from the project's public registry, `https://shadowlang-hub.fly.dev/r/public`. If you have
set a registry of your own (`SHADOW_REGISTRY`), name this one with `--registry`.

```shadow
fn hello.page(name: Text): Html {
  ui.page("Hello", ui.topBar(ui.bar("Hello")), ui.noHead(), ui.notice(Success, "Hi " ++ name, ""))
}
```

A class is a value, so markup takes it as `class={..}`, and an unknown one is an unknown name:

```shadow
fn app.card(): css.Style {
  css.style("card", [css.padding([css.px(16)]), css.border(css.px(1), Solid, ui.t.line()), css.radius([css.px(8)])])
    |> css.hover([css.borderColor(ui.t.muted())])
}

fn app.page(): Html {
  ui.pageWith(ui.theme(), [app.card()], "Cards", ui.topBar(ui.bar("App")), ui.noHead(), <div class={app.card()}>Hi</div>)
}
```

A library's constructors are written bare (`Success`, `Flex`) or under the library's name
(`ui.Success`, `css.Flex`); use the second form when your own types have one of the same name.

## Their docs

Each library has a `README.md` (its front page: on the registry, in `shadow lib search` and
`shadow lib show`, and in `shadow doc <alias>` once pinned) and guides in `docs/`. Examples in
them, and in the `///` docs in the source, are checked and run like tests, and write the
library's names the way an app does (`css.px(4)`, `ui.page(..)`), so the library's workspace
runs `shadow lib name shadowlang/<name>` before saving them.

## Testing them

Once a library is pinned, `shadow doc <alias>` reads its docs and `shadow lib test <alias>` runs its tests.

`libs/test.sh` checks the libraries with a build of `shadow`, as CI does on every pull request. It downloads
each release that [`published`](published) names, by version and hash, from the Hub's public
registry into one workspace, checks every definition, and runs the tests that came with it. It builds the
libraries that have a folder here, runs their tests and publishes them to a throwaway registry. Then the apps in
`example` and [`examples/booking`](../examples/booking) run their own tests in a copy of that workspace. `SHADOW_LIBS_REGISTRY`
names another registry; set to nothing (`SHADOW_LIBS_REGISTRY= libs/test.sh`), for working offline, it skips
the published libraries and the apps.

- **After a release**, put its version and hash in `published` (`shadow lib show
  shadowlang/format --json` has both).
- **When a change to the language breaks a published release**, release the library again first, in a
  form that both the old and the new `shadow` accept, and move `published` to it. If no such form
  exists, keep the library's source here (`libs/<name>/<name>.shd`) and take its line out of `published`
  until the new release is out.
- **A library with a folder here** may pin published ones, but a published one never gets its own
  dependencies from here.

A few Rust tests and benchmarks build on db, passkeys and assets without a network. They load copies of those
three from [`rust/test-libs`](../rust/test-libs), which need no change when a new release comes out.

## Publishing a release on a Hub

The libraries live as projects under the `shadowlang` org. Nobody can sign up as or make that
org (it's a reserved name), so the Hub's operator makes it once for its owner and puts it on a
plan that isn't held to the free plan's request rate:

```sh
curl -X POST "$HUB/v1/hub/operator/orgs" -H "authorization: Bearer $OPERATOR" -d '{"slug":"shadowlang","owner":"<handle>"}'
curl -X POST "$HUB/v1/hub/plan" -H "authorization: Bearer $OPERATOR" -d '{"org":"shadowlang","plan":"unlimited"}'
```

Then, for a new library, as a member of the org, signed in with `shadow hub login`. The files are
wherever you wrote them; from then on the project holds the source:

```sh
shadow hub project create shadowlang/ui        # once; this folder then uses the project
export SHADOW_REGISTRY=$HUB/r/public
shadow lib add shadowlang/css                  # what it pins, from the public registry
shadow lib name shadowlang/ui                  # its docs write its names as users do (ui.page)
shadow save ui.shd --intent "shadowlang/ui"
shadow save docs/building-a-page.md            # each guide, then the README that links them
shadow save README.md
shadow test
shadow lib publish shadowlang/ui 0.1.0
```

Projects are private by default; make each library's project public (the project's Settings
page, or `POST /v1/hub/orgs/shadowlang/projects/<name>/visibility {"visibility": "public"}`) so
anyone can read its code. Installing goes through the registry either way.

The release is the project's branch, so the code people install is the code they can browse on
the project's Code tab.

`shadow lib publish` signs with a key on the machine that runs it. A library can belong to a
person's passkeys instead, so an agent anywhere prepares a release and the person approves it:

```sh
shadow lib handover shadowlang/ui              # once, where the key that signed its releases is
shadow lib propose shadowlang/ui 0.2.0         # by an agent, with its project's token
shadow lib proposed                            # what waits; --withdraw takes one back
```

`propose` prints the page where they read what the release changes and approve it with a passkey.
Nothing is published before that.
