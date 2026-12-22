# shadowlang/token

Things you hand out that work once or for a while: an invitation, a link in a mail, a link to share, a key for an API. You say what a token stands for, and the library makes it, checks it, uses it once if it should, and clears it away.

It keeps tokens in a table of its own, and only their hashes. A copy of the table lets nobody in.

## Install

```sh
shadow lib add shadowlang/token --allow 'Clock,Random'
shadow env set dev --grant 'Db<shadowlang/token.*>,Clock,Random' --schedule 'tokens=every 6 hours=token.tidy'
```

The schedule clears away what is too old. Such a token doesn't work even if nothing clears it away.

## A kind of token

```text
type Invite = { team: Text }

fn invitation(): token.Kind<Invite> { token.once("invite", std.Duration.days(7)) }
```

| Kind | Works | For |
| --- | --- | --- |
| [token.once] | one time, and only so long | invitations, links in a mail |
| [token.reusable] | any number of times, but only so long | links to share |
| [token.untilEnded] | until someone ends it | keys for an API |

A token begins with the name of its kind, as in `invite_Sqv43i...`, so people and programs that look for leaked keys can tell what it is. One of another kind never works, even if both stand for the same type.

## Giving one out

```text
let text = token.give(invitation(), "red", "for Bo", Invite { team: "red" });
```

This is the only time you get its text. `"red"` is whose it is: a person, a team, whatever your app calls its owners by.

## Using one

```text
fn join(path: Path<JoinPath>): Result<Response, HttpError> / {Db<members>, Db<token.kept>, Clock} {
  match token.take(invitation(), path.value.token) {
    Some(i) => ...
    None => Err(HttpError.notFound("This invitation doesn't work any more")),
  }
}
```

- [token.take] uses it. When two people send the same invitation at once, one of them gets `None`.
- [token.look] gives what it stands for without using it. Programs that check mail open its links, so let the link show a page and a button on that page take the token.
- Inside a `Table.atomic`, a token is only used if everything else goes in too.

For an API, [token.bearer] reads `Authorization: Bearer ...` and answers 401 when there is no token that works. As a guard, it gives your handlers what the key stands for:

```text
fn keyed(req: Request): Result<Key, HttpError> / {Db<token.kept>, Clock} { token.bearer(key(), req) }

Route.with(keyed, Router.routes([Route.get("/api/members", members)]))
```

## A list of them

[token.of] lists what someone has out: the note, when it was made, when it ends and when it was last used, to the hour. [token.end] ends one of them and [token.endAll] everything of someone who leaves.

[`example/invites.shd`](https://github.com/andrewvy/shadowlang/blob/main/libs/example/invites.shd) is a small app with an invitation and an API key.

## Not for

- **Short codes that people type.** Six digits can be guessed, so they need a limit on tries. `shadowlang/accounts` has them for signing in.
- **Holding something of your own**, such as a seat while someone pays. That is a state of your own row, which your own query looks at.
