# shadowlang/postmark

Sends [shadowlang/email](https://github.com/andrewvy/shadowlang/tree/main/libs/email) messages through [Postmark](https://postmarkapp.com).

It reaches `https://api.postmarkapp.com` and nothing else, and an environment's grants say so.

## Install

```sh
shadow lib add shadowlang/postmark --allow 'Net<https://api.postmarkapp.com>'
```

Confirm your sender address in Postmark, take the server's API token, and store it as a secret of the environment that only this host may receive:

```sh
shadow secret set prod postmark --for https://api.postmarkapp.com
```

## Sending

Wrap the code that sends mail in [postmark.with]. Everything inside it can use `Email.send`:

```shadow
postmark.with(Secrets.get("postmark"), "hi@example.com", fn() => email.Email.send(email.message("ada@example.com", "Welcome", "Good to have you.")))
```

## What to know

- Mail goes to the transactional stream (`outbound`). Broadcasts aren't covered.
- Postmark keeps no keys, so a message with one (`email.once`) that a job sends twice arrives twice.
- 429, 5xx and no answer come back as `TryLater`. Everything else is `Refused`, with Postmark's own words and code.
- With the token `POSTMARK_API_TEST`, Postmark checks a message and delivers nothing.
