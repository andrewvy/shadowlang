# shadowlang/ai

Asks language models from an app: answers as text or as your own types, tools the model may call, and scripted answers for tests.

It is pure and names no provider. A provider's library, such as [shadowlang/anthropic](https://github.com/andrewvy/shadowlang/tree/main/libs/anthropic), handles its `Model` effect, so code that asks doesn't change when the provider does.

## Install

```sh
shadow lib add shadowlang/ai
```

## Asking

```text
use ai.{Model}

fn app.capital(country: Text): Result<Text, ai.Problem> / {Model} {
  ai.text("What is the capital of ${country}? Only the name.")
}
```

For more than a question, build an [ai.Ask]:

```text
fn app.reply(ticket: Text): Text / {Model} {
  match Model.reply(ai.ask(ticket) |> ai.withSystem("Answer in one short sentence.") |> ai.withEffort(ai.Low)) {
    Ok(reply) => reply.text,
    Err(problem) => ai.problemText(problem),
  }
}
```

[ai.next] adds the answer and what the person says next, for a conversation.

## Answers as your own types

Say what the answer must look like, and read it into a record:

```text
type Bill = {
  #[ai.about("Who sent it")] sender: Text,
  #[ai.about("The amount, such as 12.50")] total: Text,
  #[ai.about("The last day to pay, as 2026-11-30")] due: Option<Text>,
}

fn app.bill(mail: Text): Result<Bill, ai.Problem> / {Model} {
  ai.answer(ai.ask(mail) |> ai.withSystem("Read the bill in this mail."), [
    ai.part(.sender, ai.words()),
    ai.part(.total, ai.words()),
    ai.part(.due, ai.maybe(ai.words())),
  ])
}
```

What [ai.about] says stands before the field in its type, and [ai.part] sends it to the model. A field that the type doesn't have is an error when the code is saved. The provider holds the model to the shape, and [ai.answer] checks the answer against your type again. [ai.read] takes a shape that you put together yourself. Use [ai.maybe] for whatever the text might not say, or the model has to make something up.

## Tools

A tool is a function the model may ask you to call. [ai.run] asks, calls, tells the model what came of it, and goes on until the model is done:

```text
type City = { city: Text }

fn app.coat(question: Text): Result<ai.Finished, ai.Problem> / {Model, Db} {
  let weather = ai.Tool { name: "weather", about: "The weather in a city now", input: ai.record([ai.field("city", "", ai.words())]) };
  ai.run(ai.ask(question) |> ai.withTools([weather]), 5, app.call)
}
```

The model chooses the input, and a stranger's text can sway it. Check a call as you would check a form: the person who is signed in decides what a tool may read or change, never the conversation. The effects of `call` show in your function's type, so a review sees what the model can reach.

## Tests

[ai.scripted] answers in place of a model, and keeps what was asked:

```shadow
ai.scripted([ai.says("Oslo")], fn() => ai.text("What is the capital of Norway?")).value == Ok("Oslo")
```

## What to know

- A problem is one of four: `TryLater`, `Rejected`, `Declined` or `Unreadable`. [ai.canRetry] says whether asking again might help. Nothing is retried for you.
- `stop` is `CutShort` when an answer ran into its limit. [ai.withLimit] raises it from 16,000 tokens.
- An answer can take longer than the 60 seconds a request may run. Ask in a job, or give the route more time with `Layer.timeout`.
- Pictures, files and search aren't covered yet.
