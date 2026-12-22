# shadowlang/access

Who may do what, said once. Routes ask before they do something, pages ask before they show its button, and both get the same answer from the same rules.

It is pure and keeps nothing: roles, teams and owners stay in your own tables and types.

## Install

```sh
shadow lib add shadowlang/access
```

## Rules

Name what people can do, and write a rule for each group of people:

```text
type Act = See | Edit | Delete

fn isOwner(p: Person, d: Doc): Bool { d.owner == p.id }
fn isEditor(p: Person, d: Doc): Bool { List.contains(d.editors, p.id) }

fn docRules(): access.Rules<Person, Act, Doc, {}> {
  access.rules(See, [
    access.allow([See], "everyone, once it is public", fn(_p: Person, d: Doc) => d.public),
    access.allow([See, Edit], "its editors", isEditor),
    access.allow([See, Edit, Delete], "its owner", isOwner),
    access.never([Edit, Delete], "This document is locked", fn(_p: Person, d: Doc) => d.locked),
  ])
}
```

- What no rule allows is refused.
- [access.never] wins over every [access.allow].
- [access.rules] takes the action that means seeing the thing at all.

## In a route

[access.find] takes what the table had, and gives it back if this person may do that with it:

```text
fn rename(me: Person, path: Path<DocPath>): Result<Response, HttpError> / {Db<docs>} {
  let doc = access.find(docRules(), me, Edit, Table.get(docs, path.value.id))?;
  ...
}
```

Otherwise the answer is

- `404`, when there is no such thing or they may not see it, so nobody learns what exists,
- `403` with the reason, when they may see it and only not do this: "Only its owner can do that", or the words of the [access.never] rule.

## In a page

```text
{if access.can(docRules(), me, Delete, doc) { deleteButton(doc) } else { ui.none() }}
```

[access.only] keeps the things in a list that someone may do something with. It looks at each of them, so let the query do most of that work in a long table. [access.actions] gives what someone may do with one thing, for a menu.

## Rules that look something up

A rule may perform effects, such as reading a table of members. The type of the rules says which, and so does everything that asks them:

```text
fn teamRules(): access.Rules<Person, Act, Team, {Db<members>}> { .. }
```

A page that asks many times reads as many times. Then look it up once, and make it part of who is asking: `type Asking = { me: Person, role: Option<Role> }`. With `type Role = Member | Admin | Owner`, a rule is `fn(a: Asking, _t: Team) => a.role >= Some(Admin)`, since a later constructor is the larger one and `None` is less than all of them.

## Testing them

Rules are a value, so a test can go through all of it without a request:

```text
test editorsMayNotDelete { access.actions(docRules(), bo(), [See, Edit, Delete], doc()) == [See, Edit] }
```

[access.decide] also says which rule decided.
