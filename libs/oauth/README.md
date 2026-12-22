# shadowlang/oauth

Asks another service who someone is, or for leave to use it for them, with OAuth 2's code flow. [shadowlang/google](https://github.com/andrewvy/shadowlang/blob/main/libs/google/README.md) and [shadowlang/github](https://github.com/andrewvy/shadowlang/blob/main/libs/github/README.md) each describe a service.

To let people sign in, use [shadowlang/accounts](https://github.com/andrewvy/shadowlang/blob/main/libs/accounts/README.md), which takes these services and does the rest. This library is for the other cases: reading someone's calendar or repositories, or a service of your own.

## Install

```sh
shadow lib add shadowlang/oauth --allow 'Clock,Random'
```

## In an app

Someone leaves from a link and comes back to a route of yours. The service has to know that route's full address, so register it there:

```text
fn app.back(): Text { "https://acme.example/github/back" }
fn app.github(): oauth.Service<{Net<github.Site>, Net<github.Api>}> / {Secrets} {
  oauth.Service { scopes: ["user:email", "repo"], ..github.service("Iv1.abc", Secrets.get("github")) }
}

fn app.connect(req: Request): Response / {Random, Secrets} {
  oauth.leave(app.github(), req, app.back(), "/repos")
}

fn app.connected(req: Request): Response / {Clock, Secrets, Net<github.Site>, Net<github.Api>} {
  match oauth.arrive(app.github(), req, app.back()) {
    Ok(b) => oauth.done(app.github(), req, app.repos(b.tokens)),
    Err(_) => Response.redirect("/"),
  }
}
```

`tokens.access` is a `Secret`, for `Auth.bearer(tokens.access)` on requests to the service's API. To keep it, seal it first with `Seal.seal`. `tokens.scopes` says what they agreed to.

Use a link to the first route, not a form: a page's security policy keeps its forms on its own site.

## A service of your own

[oauth.Service] is a record. Give it the service's page, the path its codes are traded at, and a function that sends that request with your secret:

```text
pub origin Id = "https://id.acme.example"

fn app.staff(secret: Secret<Text>): oauth.Service<{Net<Id>}> {
  oauth.Service {
    id: "staff", name: "Acme", page: "https://id.acme.example/authorize", client: "shop",
    scopes: ["openid", "email"], extra: [], issuer: Some("https://id.acme.example"),
    path: "/token", trade: fn(req: Request) => Http.send(Id, Request.withAuth(req, Auth.basic("shop", secret))),
    person: fn(t: oauth.Tokens) => app.staffMember(t.claims),
  }
}
```

With `openid` among the scopes, `tokens.claims` is what the ID token says, after checking that it is from `issuer`, for `client`, for this sign-in, and not too old.

## How it keeps the way back safe

A random state and a PKCE verifier stay in a cookie of the browser that left, for 10 minutes. A code that comes back in another browser, or with another state, is [oauth.Problem] `Lost`. Nothing is kept on the server.

Refreshing a token isn't there yet, so tokens are good for as long as the service makes them last.
