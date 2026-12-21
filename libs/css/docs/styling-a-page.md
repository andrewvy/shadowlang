# Styling a page

This guide builds the styles for one page: a theme of colour tokens, a card, and the stylesheet that carries both. Read the [README](README.md) first for what a style is.

## Tokens

A token is a CSS variable. [css.define] writes one, [css.token] reads it, and [css.global] puts the definitions on `:root` (global rules belong to an app, never to a library):

```shadow
let theme = css.global(":root", [css.define("ink", css.hex("#1c1c1f")), css.define("line", css.hex("#e4e4e8"))]);
css.sheet([theme])
```

## A card

```shadow
let card = css.style("card", [css.padding([css.px(16)]), css.border(css.px(1), Solid, css.token("line")), css.radius([css.px(8)])])
  |> css.narrow(css.px(640), [css.padding([css.px(8)])]);
css.problems([card]) == []
```

[css.narrow] adds a rule for screens up to that width. The class name covers every rule, so the narrow rule can't end up on another card.

## The page's stylesheet

[css.stylesheet] gives the `<style>` element for a list of styles, each rule once, in order. Put the tokens first so the rules after them can read them:

```shadow
let card = css.style("card", [css.padding([css.px(16)])]);
let page = <html><head>{css.stylesheet([card])}</head><body><div class={card}>Hi</div></body></html>;
Text.contains(Html.render(page), "class=\"card-")
```

A test that asserts `css.problems(styles) == []` over every style an app uses catches a bad colour or selector before it ships.
