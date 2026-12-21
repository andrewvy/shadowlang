# shadowlang/css

Styles as Shadowlang values: typed declarations, class names hashed from what they hold, and a stylesheet that is checked before it is written.

A style is a value, so markup takes it as `class={button}`, a typo is an unknown name that `shadow edit` refuses, and two libraries can never both own `.btn`. A page's stylesheet is computed from the styles it uses, so nothing unused ships and nothing used is missing.

## Install

```sh
shadow lib add shadowlang/css
```

It is pure: no effects to allow, no tables.

## A first style

```shadow
let button = css.style("btn", [css.padding([css.px(6), css.px(12)]), css.display(Flex)]);
css.sheet([button])
```

[css.style] names the class after its first argument and a short hash of everything in it, so changing a declaration changes the name and an old cached sheet can never style the new markup. Put it on an element with `class={button}` and the page's `<style>` with [css.stylesheet].

States, children and screen sizes are rules on the same style ([css.hover], [css.child], [css.narrow]); a variant ([css.variant]) carries its parent's rules and wins over them:

```shadow
let button = css.style("btn", [css.padding([css.px(6), css.px(12)])]) |> css.hover([css.opacity(css.dec(8, 1))]);
let primary = css.variant(button, "primary", [css.color(css.hex("#fff"))]);
List.length(primary.names) == 2
```

## Nothing can break out

Every property, value, selector and media query is checked when the sheet is written. A bad one is left out, and [css.problems] says why, so a test can hold a whole app's styles to it:

```shadow
css.problems([css.style("x", [css.color(css.hex("red"))])]) == ["color: \"\" is not a colour"]
```

## Where to go next

- [Styling a page](styling-a-page.md): tokens, global rules and a page's stylesheet, step by step.
- `shadow doc css` lists every function with its doc; `shadow doc css.style` shows one.
- `shadowlang/ui` is a whole design system built on it.
