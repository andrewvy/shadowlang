# shadowlang/highlight

Shadowlang source, split into pieces and shown with colours: keywords, text literals, comments, type names, labels and numbers.

It never parses or runs the code, so it shows anything, even code that doesn't compile, and a text literal left open on one line carries on into the next.

## Install

```sh
shadow lib add shadowlang/css
shadow lib add shadowlang/highlight
```

## Use

[highlight.source] gives a `<pre><code>` with each piece marked, and [highlight.sheet] the classes it uses, for the page's stylesheet:

```shadow
let shown = Html.render(highlight.source("fn twice(n: Int): Int { n * 2 }"));
Text.contains(shown, "fn") == true
```

[highlight.tokens] gives the pieces themselves, one list a line, for markup of your own:

```shadow
List.length(highlight.tokens("let a = 1\nlet b = 2"))
```
