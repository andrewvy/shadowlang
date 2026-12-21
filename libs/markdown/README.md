# shadowlang/markdown

Markdown to safe `Html`, for issue bodies, comments, project descriptions and READMEs: text written by anyone.

Nothing written can become raw HTML (a `<script>` shows as those characters), links go through Html's own URL check (a `javascript:` link goes nowhere), and images show as links rather than loading anything.

## Install

```sh
shadow lib add shadowlang/css
shadow lib add shadowlang/markdown
```

## Use

```shadow
Html.render(markdown.render("# Hi\n\nSome **bold** text."))
```

[markdown.render] starts headings at `<h2>` (the page has its own `<h1>`) and marks links nofollow. [markdown.renderWith] takes your own [markdown.Options]. Add [markdown.sheet] to the page's stylesheet for spacing.

## What it reads

A CommonMark subset, in one pass: headings, paragraphs, bullet and numbered lists, quotes, fenced code, rules, `code`, **strong**, *emphasis*, links and images. Not read: raw HTML (shown as text), tables, nested lists, reference links, setext headings and `_underscore_` emphasis, so `snake_case` names stay as written.

[markdown.blocks] and [markdown.spans] give the parsed document, for rendering of your own.
