# shadowlang/anthropic

Answers [shadowlang/ai](https://github.com/andrewvy/shadowlang/tree/main/libs/ai) with Claude, through [Anthropic's API](https://platform.claude.com/docs).

It reaches `https://api.anthropic.com` and nothing else, and an environment's grants say so.

## Install

```sh
shadow lib add shadowlang/anthropic --allow 'Net<https://api.anthropic.com>'
```

Make an API key in the Claude Console, and store it as a secret of the environment that only this host may receive:

```sh
shadow secret set prod anthropic --for https://api.anthropic.com
```

## Asking

Wrap the code that asks in [anthropic.with]:

```shadow
anthropic.with(Secrets.get("anthropic"), fn() => ai.text("What is the capital of Norway?"))
```

The route that does this performs `Net<anthropic.Api>` and, for the key, `Secrets`.

[anthropic.withModel] takes another model than [anthropic.model]. [anthropic.streaming] also hands you each piece of the answer as it is written, to show it to someone who waits.

## What to know

- Claude 4.6 and later models work. The default needs 30-day data retention: an organization with zero data retention names another model.
- When a newer model declines a request, Anthropic may answer it with another one, which is billed at that model's price.
- 429, 5xx, a broken answer and no answer come back as `TryLater`, a refusal as `Declined`, and the rest as `Rejected` with Anthropic's own words.
- A long conversation is cached from its second question on, so what was said before costs less.
