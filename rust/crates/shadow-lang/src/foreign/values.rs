//! Values written the way other languages write them.

use super::{COPY, Found, Place, What, closes, cut, ends_value, insert, is_text, maybe, misspells, names, opens, replace, says, slip, surely, texts, upper};
use crate::lexer::{T, Tok};
use crate::surface::{SExpr, SExprKind};
use shadow_core::error::{Help, Pos, Span};

/// `xs |> List.length == 3`: some languages read the pipe first, here it comes last.
pub(crate) fn pipe_into_operator(value: &SExpr, into: &SExpr) -> Found {
    let SExprKind::Binop { op, l, .. } = &into.kind else { return None };
    let mut f = l;
    while let SExprKind::Binop { l, .. } = &f.kind {
        f = l;
    }
    let edits = vec![insert(value.first(), "("), insert(f.end?, ")")];
    let label = "read as one value, which is no function";
    says(format!("`{op}` comes before `|>`"), Span::new(into.first(), into.end?), label, vec![maybe("put the pipe in parentheses", edits)])
}

impl Place<'_> {
    pub(super) fn values(&self) -> Found {
        self.function()
            .or_else(|| self.binding())
            .or_else(|| self.branches())
            .or_else(|| self.question())
            .or_else(|| self.copy())
            .or_else(|| self.record())
            .or_else(|| self.fields())
            .or_else(|| self.call())
            .or_else(|| self.using_behind())
            .or_else(|| self.beside_text())
            .or_else(|| self.read_with_brackets())
            .or_else(|| self.number())
            .or_else(|| self.two_dots())
            .or_else(|| self.spread())
            .or_else(|| self.symbol())
            .or_else(|| self.operator())
            .or_else(|| self.value_tuple())
            .or_else(|| self.two_values())
    }

    /// `x => e`, `(a, b) => e`, `|x| e`, `lambda x: e`, `fn x => e` and `fn(x) { e }`.
    fn function(&self) -> Found {
        const SAYS: &str = "a function without a name starts with `fn`";
        const LABEL: &str = "a function without a name";
        const HOW: &str = "write it as `fn(x) => ..`";
        let is_arrow = |i: usize| self.t(i).is_sym("=>") || self.t(i).is_sym("->");
        let starts = |i: usize| i == 0 || !ends_value(self.t(i - 1)) && !self.t(i - 1).is_sym(".");
        // What stands from token `first` up to the arrow is what the function takes.
        let with_fn = |first: usize, arrow: usize, before: &str, after: &str| {
            let (last, arrow) = (self.t(arrow - 1).end, self.t(arrow));
            let mut edits = vec![insert(self.t(first).pos, before)];
            if arrow.is_sym("->") {
                edits.push(replace(Span::new(last, arrow.end), &format!("{after} =>")));
            } else if !after.is_empty() {
                edits.push(insert(last, after));
            }
            says(SAYS, Span::new(self.t(first).pos, arrow.end), LABEL, vec![maybe(HOW, edits)])
        };
        let t = self.tok(0)?;
        if is_arrow(self.at) && self.after(What::Value).is_some() {
            let last = self.at - 1;
            // `task->title`
            if t.is_sym("->") && self.joined(0) && self.joined(1) && self.tok(1)?.t == T::Ident {
                return says("a field is read with `.`", t.span(), "not an operator here", vec![surely("replace `->` with `.`", vec![replace(t.span(), ".")])]);
            }
            if self.is(-1, ")") {
                let open = self.around(last).map(|(open, _)| open).filter(|open| starts(*open))?;
                return with_fn(open, self.at, "fn", "");
            }
            return (self.t(last).t == T::Ident && starts(last)).then(|| with_fn(last, self.at, "fn(", ")"))?;
        }
        // `(a, b) => e` can't be read from its `,` on, and `(a: Int) => e` from its `:` on.
        if let Some((open, close)) = self.around(self.at) {
            if self.t(open).is_sym("(") && starts(open) && is_arrow(close + 1) && !self.expects(What::Type) {
                return with_fn(open, close + 1, "fn", "");
            }
            // `({ a, b }) => e`
            if self.t(open).is_sym("{")
                && let Some((outer, last)) = self.around(open)
                && self.t(outer).is_sym("(")
                && is_arrow(last + 1)
            {
                let help = Help::msg("take the record apart inside, as in `fn(p) => { let { a, b } = p; .. }`");
                return says("a parameter is one name", self.span(outer, last + 2), LABEL, vec![help]);
            }
        }
        // Behind an operator, a value is missing.
        let bars =
            self.expects(What::Value) && self.tok(-1).is_some_and(|t| t.t == T::Sym && matches!(t.v.as_str(), "(" | "," | "=" | "{" | ";" | "=>" | ":" | "["));
        if bars && t.is_sym("||") {
            return says(SAYS, t.span(), LABEL, vec![maybe("write it as `fn() => ..`", vec![replace(t.span(), "fn() =>")])]);
        }
        if bars
            && t.is_sym("|")
            && let Some(end) = self.on_this_line(self.at + 1, "|")
        {
            let edits = vec![replace(t.span(), "fn("), replace(self.t(end).span(), ") =>")];
            return says(SAYS, self.span(self.at, end + 1), LABEL, vec![maybe(HOW, edits)]);
        }
        if self.expects(What::Value) && t.is_sym("_") {
            return says("`_` is not a value", t.span(), "nothing has this name", vec![Help::msg("write the function, as in `fn(x) => x + 1`")]);
        }
        if self.name(-1) == "lambda"
            && let Some(colon) = self.on_this_line(self.at, ":")
        {
            let (word, end) = (self.tok(-1)?.pos, self.t(colon));
            let edits = if colon == self.at {
                vec![replace(Span::new(word, end.end), "fn() =>")]
            } else {
                vec![replace(Span::new(word, t.pos), "fn("), replace(end.span(), ") =>")]
            };
            return says(SAYS, Span::new(word, end.end), LABEL, vec![maybe(HOW, edits)]);
        }
        if self.name(-1) == "fn" && t.t == T::Ident && self.around(self.at).is_some() {
            if self.is(1, "(") {
                let help = Help::msg(format!("give it a name with `let {} = fn(..) => ..;`, or define it outside", t.v));
                return says("a function with a name stands at the top of a file", t.span(), "defined inside another one", vec![help]);
            }
            let end = self.on_this_line(self.at, "=>")?;
            let edits = vec![replace(Span::new(self.tok(-1)?.end, t.pos), "("), insert(self.t(end - 1).end, ")")];
            return says("parameters stand in parentheses", self.span(self.at, end), "needs `( )`", vec![surely("add them", edits)]);
        }
        // `fn(x) { e }`, `fn(x): Int => e`
        let has_params = self.is(-1, ")") && self.around(self.at - 1).is_some_and(|(open, _)| open > 0 && self.t(open - 1).is_ident("fn"));
        if has_params && t.is_sym("{") {
            let edits = vec![insert(t.pos, "=> ")];
            return says("a function without a name has `=>` before its body", t.span(), "`=>` goes before this", vec![surely("add `=>`", edits)]);
        }
        if has_params && t.is_sym(":") {
            let end = self.end_of(self.at, |t| t.is_sym("=>") || t.is_sym("{"));
            let ty = Span::new(self.tok(-1)?.end, self.t(end).pos);
            let edits = vec![replace(ty, if self.t(end).is_sym("{") { " => " } else { " " })];
            return says(
                "a function without a name doesn't say what type it gives",
                self.span(self.at, end),
                "not written here",
                vec![surely("leave it out", edits)],
            );
        }
        None
    }

    /// `let x, y = 1`, `let x = 1, y = 2`, `let x;`, `x := 1`, `let x := 1`, `let [a, b] = xs` and
    /// `fn f(mut x: Int)`.
    fn binding(&self) -> Found {
        let t = self.tok(0)?;
        if self.name(-1) == "mut" && t.t == T::Ident {
            let word = self.tok(-1)?;
            return says("bindings are immutable", word.span(), "leave this out", vec![surely("remove `mut`", vec![cut(word.pos, t.pos)])]);
        }
        if t.is_sym(":") && self.is(1, "=") && self.joined(1) && self.after(What::Value).is_some() {
            let (first, name) = self.path_before()?;
            let edits = vec![insert(self.t(first).pos, "let "), replace(self.span(self.at, self.at + 2), "=")];
            return says(
                "a name is bound with `let`",
                self.span(self.at, self.at + 2),
                "not an operator here",
                vec![maybe(format!("write `let {name} = ..;`"), edits)],
            );
        }
        if self.pair(":", "=") && self.expects(What::Type) {
            let span = self.span(self.at - 1, self.at + 1);
            return says("a name is bound with `=`", span, "not an operator here", vec![surely("write `=`", vec![replace(span, "=")])]);
        }
        if self.name(-1) == "let" && t.is_sym("[") {
            let help = vec![
                Help::msg("`List.first(xs)` and `List.get(xs, 1)` give an `Option`"),
                Help::msg("`let Some(x) = List.first(xs) else { 0 };` goes on with the value, if there is one"),
            ];
            return says("a list is not taken apart by `let`", self.span(self.at, self.close_of(self.at) + 1), "expected a name", help);
        }
        // `let Money { cents } = m;`
        if self.name(-2) == "let" {
            let (first, mut after) = (self.at - 1, self.at);
            while self.t(after).is_sym(".") {
                after += 2;
            }
            if self.t(after).is_sym("{") && upper(self.t(after - 1)) {
                let help = surely(format!("remove `{}`", self.written(first, after)), vec![cut(self.t(first).pos, self.t(after).pos)]);
                return says("a record is taken apart without its type", self.span(first, after), "leave this out", vec![help]);
            }
        }
        // What this statement begins with.
        let (open, _) = self.around(self.at).filter(|(open, _)| self.t(*open).is_sym("{"))?;
        let before = (open + 1..self.at).rev().find(|&i| self.t(i).is_sym(";") && self.around(i).is_some_and(|(o, _)| o == open));
        if !self.t(before.unwrap_or(open) + 1).is_ident("let") {
            return None;
        }
        if t.is_sym(",") {
            let help = if self.after(What::Value).is_some() && self.tok(1)?.t == T::Ident {
                maybe("write a `let` for each", vec![replace(t.span(), "; let")])
            } else {
                Help::msg("write a `let` for each, as in `let x = 1; let y = 2;`")
            };
            return says("a `let` binds one name", t.span(), "a second name", vec![help]);
        }
        if t.is_sym(";") && (self.name(-2) == "let" || self.after(What::Type).is_some()) {
            let help = Help::msg("a condition can choose it, as in `let x = if ready { 1 } else { 2 };`");
            return says("a name gets its value where it is bound", t.span(), "expected `=` and a value", vec![help]);
        }
        None
    }

    /// `if c then a else b`, `if c: a`, `if c a else b`, `if c { a } else b`, `match x with ..` and
    /// `do { a }`.
    fn branches(&self) -> Found {
        const BLOCKS: &str = "the branches of an `if` are blocks";
        let t = self.tok(0)?;
        if self.name(-1) == "else" {
            let end = self.end_of_value(self.at);
            let edits = vec![insert(t.pos, "{ "), insert(self.t(end - 1).end, " }")];
            // The other `else` is that of a `let`.
            let text = if self.is(-2, "}") { BLOCKS } else { "what follows an `else` is a block" };
            return (end > self.at).then(|| says(text, t.span(), "expected `{`", vec![maybe("put it in braces", edits)]))?;
        }
        if t.is_sym("{") && matches!(self.name(-1), "do" | "begin" | "unsafe") {
            let word = self.tok(-1)?;
            return says(
                "a block has no word before it",
                word.span(),
                "leave this out",
                vec![surely(format!("remove `{}`", word.v), vec![cut(word.pos, t.pos)])],
            );
        }
        let first = self.after(What::Value).filter(|first| *first > 0)?;
        let before = self.t(first - 1);
        if before.is_ident("match") {
            let help = Help::msg("write `match x { Some(n) => .., None => .. }`");
            return says("the arms of a `match` stand in braces", t.span(), "expected `{`", vec![help]);
        }
        if !before.is_ident("if") {
            // `n > 9 { a } else { b }`. A `T { name }` may be a record.
            let is_branch = t.is_sym("{") && self.t(self.close_of(self.at) + 1).is_ident("else") && !upper(self.t(self.at - 1));
            let help = || vec![maybe("write `if` before the condition", vec![insert(self.t(first).pos, "if ")])];
            return is_branch.then(|| says("there is no `if` for this block and its `else`", self.span(first, self.at), "a condition", help()))?;
        }
        // The branches go into braces, if both are there.
        let word = t.is_ident("then") || t.is_sym(":");
        let from = self.at + usize::from(word);
        let mid = self.end_of(from, |t| t.is_ident("else") || t.is_sym(";") || t.is_sym("{"));
        if !word && !self.is(-1, ")") && !self.t(mid).is_ident("else") {
            // `if a b { .. }`: something else is missing.
            return None;
        }
        let mut help = Help::msg("write `if c { a } else { b }`");
        if self.t(mid).is_ident("else") && !self.t(mid + 1).is_ident("if") && mid > from {
            let other = mid + 1 + usize::from(self.t(mid + 1).is_sym(":"));
            let end = self.end_of_value(other);
            if end > other {
                let start = if word { replace(t.span(), if t.is_sym(":") { " {" } else { "{" }) } else { insert(t.pos, "{ ") };
                let middle = Span::new(self.t(mid).pos, self.t(other).pos);
                help = maybe(help.message, vec![start, replace(middle, "} else { "), insert(self.t(end - 1).end, " }")]);
            }
        }
        says(BLOCKS, t.span(), "expected `{`", vec![help])
    }

    /// `c ? a : b`, `x ?? y` and `x ?: y`.
    fn question(&self) -> Found {
        const SAYS: &str = "there is no `? :`";
        const IF: &str = "write `if c { a } else { b }`";
        // Of `ok ? <p>yes</p> : <p>no</p>`, the `<` is read as an operator.
        if self.expects(What::Value) && (self.is(0, "/") || self.is(0, ">")) {
            let (open, _) = self.around(self.at)?;
            let mark = (open + 1..self.at).find(|&i| self.t(i).is_sym("?") && self.t(i + 1).is_sym("<"))?;
            return says(SAYS, self.t(mark).span(), "not an operator here", vec![Help::msg("write `{if ok { <p>yes</p> } else { <p>no</p> }}`")]);
        }
        let first = self.after(What::Value).filter(|_| self.is(-1, "?"))?;
        let elvis = self.is(0, ":") && self.joined(0);
        if elvis || self.is(-2, "?") && self.joined(-1) {
            let (op, from) = if elvis { (self.at - 1, self.at + 1) } else { (self.at - 2, self.at) };
            const HOW: &str = "write `Option.withDefault(x, y)`";
            let end = self.end_of_value(from);
            let edits = vec![
                insert(self.t(first).pos, "Option.withDefault("),
                replace(Span::new(self.t(op - 1).end, self.t(from - 1).end), ","),
                insert(self.t(end - 1).end, ")"),
            ];
            let help = if end > from { maybe(HOW, edits) } else { Help::msg(HOW) };
            let shown = if elvis { "?:" } else { "??" };
            return says(format!("`{shown}` is not an operator"), self.span(op, from), "not an operator here", vec![help]);
        }
        let mid = self.end_of(self.at, |t| t.is_sym(":") || t.is_sym(";") || t.is_sym(","));
        if !self.t(mid).is_sym(":") {
            return None;
        }
        let end = self.end_of_value(mid + 1);
        // Of `a ? b ? 1 : 2 : 3` it isn't clear here which `:` is whose.
        let help = if end > mid + 1 && !self.toks[self.at..end].iter().any(|t| t.is_sym("?")) {
            let edits = vec![
                insert(self.t(first).pos, "if "),
                replace(Span::new(self.t(self.at - 2).end, self.t(self.at - 1).end), " {"),
                replace(Span::new(self.t(mid - 1).end, self.t(mid).end), " } else {"),
                insert(self.t(end - 1).end, " }"),
            ];
            maybe(IF, edits)
        } else {
            Help::msg(IF)
        };
        says(SAYS, self.t(self.at - 1).span(), "not an operator here", vec![help])
    }

    /// `task { done: true }`, `task with { done: true }`, `Task { task | done: true }` and
    /// `{ task | done = true }`.
    fn copy(&self) -> Found {
        self.after(What::Value)?;
        let sets = |i: usize| self.t(i).t == T::Ident && (self.t(i + 1).is_sym(":") || self.t(i + 1).is_sym("="));
        let lower = self.tok(-1).is_some_and(|t| t.t == T::Ident) && !upper(self.tok(-1)?);
        let inside = self.around(self.at).is_some_and(|(open, _)| self.t(open).is_sym("{") && self.at == open + 2);
        let fits = self.is(0, "{") && (lower && sets(self.at + 1) || self.t(self.at + 1).t == T::Ident && self.is(2, "|") && sets(self.at + 3))
            || self.name(0) == "with" && self.is(1, "{")
            || inside && self.is(0, "|") && sets(self.at + 1);
        let help = Help::msg(COPY);
        fits.then(|| says("a record is written with the name of its type", self.tok(-1)?.span(), "not the name of a type", vec![help]))?
    }

    /// `{ title: "a" }`, `{ title, done }`, `{ "title": "a" }` and `{ ..task, done: true }`, without
    /// the name of the type.
    fn record(&self) -> Found {
        let (open, _) = self.around(self.at).filter(|(open, _)| self.t(*open).is_sym("{"))?;
        let first = self.t(open + 1);
        let second = self.at == open + 2 && self.after(What::Value).is_some();
        // `{ a, b }` is a record only where no block can stand.
        let no_block = || open > 0 && self.t(open - 1).t == T::Sym && !ends_value(self.t(open - 1)) && !self.t(open - 1).is_sym(">");
        let copies = self.at == open + 1 && self.is(0, ".") && self.is(1, ".");
        let fields = second
            && match first.t {
                T::Text => (self.is(0, ":") || self.is(0, "=>")) && !self.tok(1).is_none_or(closes),
                T::Ident => !upper(first) && (self.is(0, ":") || self.is(0, ",") && no_block()),
                _ => false,
            };
        if !copies && !fields {
            return None;
        }
        let at = self.t(open).span();
        // `style={{ color: "red" }}`
        if open >= 2 && self.t(open - 1).is_sym("{") && self.t(open - 2).t == T::MAttr {
            let name = &self.t(open - 2).v;
            return says(format!("`{name}` takes a text"), at, "not a text", vec![Help::msg("as in `style=\"color: red\"`")]);
        }
        let help = if copies {
            vec![Help::msg("write `Task { ..task, done: true }`")]
        } else if first.t == T::Text {
            vec![Help::msg("for JSON, give a record to `Json.from`, as in `Json.from(Task { title: \"a\" })`"), Help::msg(PAIRS)]
        } else {
            vec![Help::msg("write `Task { title: \"a\" }`, with the name from `type Task = { title: Text }`")]
        };
        says("a record is written with the name of its type", at, "the name goes before this", help)
    }

    /// `Task { title = "a" }` and `Task { "title": "a" }`.
    fn fields(&self) -> Found {
        let here = self.tok(0)?;
        let (open, close) = if here.is_sym("{") { (self.at, self.close_of(self.at)) } else { self.around(self.at)? };
        if open == 0 || !self.t(open).is_sym("{") || !upper(self.t(open - 1)) || !(here.is_sym("{") || here.is_sym("=") || here.t == T::Text) {
            return None;
        }
        let mut edits = vec![];
        for i in open + 1..close {
            let (t, after) = (self.t(i), self.t(i + 1));
            let starts = i == open + 1 || self.t(i - 1).is_sym(",") && self.around(i).is_some_and(|(o, _)| o == open);
            if starts && t.t == T::Text && after.is_sym(":") && crate::parser::can_define(&t.v) {
                edits.push(replace(t.span(), &t.v));
            } else if starts && t.t == T::Ident && after.is_sym("=") {
                edits.push(replace(Span::new(t.end, after.end), ":"));
            }
        }
        let name = self.t(open - 1);
        if matches!(name.v.as_str(), "Map" | "HashMap" | "Dict" | "Json" | "JSON" | "Object") {
            return says(
                format!("`{}` is not a record", name.v),
                name.span(),
                "it has no fields",
                vec![Help::msg(PAIRS), Help::msg("JSON is made from a record: `Json.from(task)`")],
            );
        }
        const NAMES: &str = "the fields of a record are written as `name: value`";
        // `Task { "a", 3 }`
        let first = self.t(open + 1);
        if edits.is_empty() && here.is_sym("{") && self.after(What::Value).is_some() && (is_text(first) || first.t == T::Int) {
            return says(
                NAMES,
                first.span(),
                "which field is this?",
                vec![Help::msg(format!("write `{} {{ name: value }}`, with the names from its type", name.v))],
            );
        }
        if edits.is_empty() {
            return None;
        }
        says(NAMES, self.t(open).span(), "in this record", vec![surely("write them so", edits)])
    }

    /// `f(a: 3)`, `Task(title: "a")`, `new Task(..)` and `f(xs) { .. }`.
    fn call(&self) -> Found {
        let t = self.tok(0)?;
        if self.name(-1) == "new" && t.t == T::Ident {
            let how = names::made_new(&t.v).unwrap_or_else(|| format!("a record is written `{} {{ field: value }}`", t.v));
            return says("there is no `new`", self.tok(-1)?.span(), "not a keyword here", vec![Help::msg(how)]);
        }
        if let Some((open, close)) = self.around(self.at).filter(|(open, _)| *open > 0 && self.t(*open).is_sym("("))
            && (t.is_sym(":") || t.is_sym("="))
            && self.tok(-1)?.t == T::Ident
            && (self.is(-2, "(") || self.is(-2, ","))
            && ends_value(self.t(open - 1))
            && self.around(open).is_some()
        {
            let callee = self.t(open - 1);
            if upper(callee) && !(open >= 2 && self.t(open - 2).is_sym(".")) {
                let edits = vec![replace(self.t(open).span(), " { "), replace(self.t(close).span(), " }")];
                return says(
                    "a record is written with braces",
                    self.t(open).span(),
                    "expected `{`",
                    vec![surely(format!("write `{} {{ .. }}`", callee.v), edits)],
                );
            }
            let help = Help::msg("give the values in the order of the function's parameters");
            return says("arguments have no names", self.span(self.at - 1, self.at + 1), "leave this out", vec![help]);
        }
        let ends_here = self.after(What::Value).is_some() && self.tok(-1)?.end.line == t.pos.line;
        if ends_here && t.is_sym("{") && self.is(-1, ")") {
            let help = Help::msg("as in `List.map(xs, fn(x) => x + 1)`");
            return says("a function that is given to another one stands in its parentheses", t.span(), "not part of the call", vec![help]);
        }
        None
    }

    /// `f x`, `assert x`, `handle f()` and `retrun x`: a name where a statement starts, and
    /// something behind it.
    fn two_values(&self) -> Found {
        let (path, name) = self.path_before()?;
        let (first, t) = (self.after(What::Value).filter(|first| *first == path && path > 0)?, self.tok(0)?);
        let starts = self.t(first - 1).is_sym("{") || self.t(first - 1).is_sym(";");
        let second = matches!(t.t, T::Int | T::Text | T::RawText) || t.t == T::Ident && crate::parser::is_name(&t.v);
        if !starts || !second || self.tok(-1)?.end.line != t.pos.line {
            return None;
        }
        let word = self.t(path);
        let mut braces = self.toks[self.at..self.end_of(self.at, |t| t.is_sym(";")).max(self.at)].iter();
        let meant = match () {
            _ if self.is(1, "=") || self.is(1, ":") => "let",
            _ if misspells(&name, "match") && braces.any(|t| t.is_sym("{")) => "match",
            _ => "return",
        };
        if misspells(&name, meant) {
            let edit = if meant == "return" { cut(word.pos, t.pos) } else { replace(word.span(), meant) };
            let help = if meant == "return" { "the last expression of a block is its value; drop `return`".into() } else { format!("did you mean `{meant}`?") };
            return slip(format!("`{name}` is not a keyword"), word.span(), format!("close to `{meant}`"), vec![maybe(help, vec![edit])]);
        }
        match name.as_str() {
            "handle" => {
                let help = Help::msg("as in `handle send() with Mail { send(to) => resume(1) }`");
                return says("`handle` needs a `with` that says for which effect", word.span(), "no `with` follows", vec![help]);
            }
            "assert" => {
                let help = maybe("write the condition alone, and join several with `&&`", vec![cut(word.pos, t.pos)]);
                return says("a test has no `assert`", word.span(), "leave this out", vec![help]);
            }
            _ => {}
        }
        let end = self.end_of_value(self.at);
        let edits = vec![replace(Span::new(self.tok(-1)?.end, t.pos), "("), insert(self.t(end - 1).end, ")")];
        says("arguments stand in parentheses", t.span(), format!("given to `{name}`?"), vec![maybe(format!("write `{name}(..)`"), edits)])
    }

    /// `xs[0]`
    fn read_with_brackets(&self) -> Found {
        self.after(What::Value).filter(|_| self.is(0, "[") && self.joined(0) && ends_value(self.t(self.at - 1)))?;
        let close = self.close_of(self.at);
        let part = self.end_of(self.at + 1, |t| t.is_sym(":")) != close;
        let key = self.tok(1).is_some_and(is_text);
        let (f, how) = match (part, key) {
            (true, _) => ("", "`List.take(xs, n)` and `List.drop(xs, n)` give a part of a list, `Text.substring(t, 0, n)` one of a text"),
            (_, true) => ("Map.get", "write `Map.get(m, key)`, which gives an `Option`"),
            _ => ("List.get", "write `List.get(xs, 0)`, which gives an `Option`; `Map.get(m, key)` reads a map"),
        };
        let help = match self.path_before().filter(|_| !part && close > self.at + 1) {
            Some((first, _)) => {
                maybe(how, vec![insert(self.t(first).pos, &format!("{f}(")), replace(self.tok(0)?.span(), ", "), replace(self.t(close).span(), ")")])
            }
            None => Help::msg(how),
        };
        says("nothing is read with `[ ]`", self.span(self.at, close + 1), "brackets make a list", vec![help])
    }

    /// `2.5`, `.5` and numbers with letters.
    fn number(&self) -> Found {
        let int = |o| self.tok(o).filter(|t| t.t == T::Int);
        if self.is(0, ".")
            && let Some(places) = int(1).filter(|_| self.joined(1))
        {
            let ones = int(-1).filter(|_| self.joined(0));
            let from = ones.unwrap_or(self.tok(0)?);
            let digits = places.end.col - places.pos.col;
            let ones = 10u64.checked_pow(digits).and_then(|ten| ones.map_or(0, |t| t.num).checked_mul(ten));
            let units = ones.and_then(|n| i64::try_from(n.checked_add(places.num)?).ok());
            let span = Span::new(from.pos, places.end);
            let whole = self.tok(2).is_none_or(|t| t.t != T::Ident) || !self.joined(2);
            let help = match units.filter(|_| whole) {
                Some(units) => surely(
                    format!("write `Dec.of({units}, {digits})`: the digits, and how many stand after the point"),
                    vec![replace(span, &format!("Dec.of({units}, {digits})"))],
                ),
                None => Help::msg("`Dec.parse(\"2.5\")` gives an `Option<Dec>`"),
            };
            return says("a number with a point is a `Dec`", span, "`Int` has whole numbers only", vec![help]);
        }
        // `0xff`, `1e3`, `10n`, `5u8`
        let number = int(-1).filter(|_| self.joined(0))?;
        let tail = self.name(0).to_lowercase().replace('_', "");
        let plain = i64::try_from(number.num).ok()?;
        let value = match tail.split_at_checked(1)? {
            ("x", hex) if plain == 0 => i64::from_str_radix(hex, 16).ok()?,
            ("o", eights) if plain == 0 => i64::from_str_radix(eights, 8).ok()?,
            ("b", bits) if plain == 0 => i64::from_str_radix(bits, 2).ok()?,
            ("e", zeros) => plain.checked_mul(10i64.checked_pow(zeros.parse().ok()?)?)?,
            ("n" | "l", "") | ("i" | "u", "8" | "16" | "32" | "64" | "size") => plain,
            _ => return None,
        };
        let span = Span::new(number.pos, self.tok(0)?.end);
        says(
            "a number is written with the digits 0 to 9",
            span,
            "not a number here",
            vec![surely(format!("write `{value}`"), vec![replace(span, &value.to_string())])],
        )
    }

    /// `1..10`, `0..n` and `list..name`.
    fn two_dots(&self) -> Found {
        // After a name the first `.` is taken for the one before a field.
        let first = if self.is(0, ".") && self.is(1, ".") { self.at } else { self.at.checked_sub(1).filter(|_| self.is(-1, ".") && self.is(0, "."))? };
        let (from, to) = (self.t(first.checked_sub(1)?), self.t(first + 2));
        if from.t == T::Ident && to.t == T::Ident {
            let second = self.t(first + 1);
            let help = vec![surely("remove one", vec![cut(self.t(first).end, second.end)]), Help::msg("the numbers from `a` up to `b` are `List.range(a, b)`")];
            return slip("the parts of a name have one `.` between them", second.span(), "one too many", help);
        }
        if !matches!((from.t, to.t), (T::Int, T::Int | T::Ident) | (T::Ident, T::Int)) {
            return None;
        }
        let span = Span::new(from.pos, to.end);
        let text = |t: &Tok| if t.t == T::Int { t.num.to_string() } else { t.v.clone() };
        // `a.first..9`, `0..size(xs)`
        let more = first >= 2 && self.t(first - 2).is_sym(".") || self.t(first + 3).is_sym(".") || self.t(first + 3).is_sym("(");
        let how = "`List.range(1, 10)` is the list from 1 up to 9";
        let help = if more { Help::msg(how) } else { maybe(how, vec![replace(span, &format!("List.range({}, {})", text(from), text(to)))]) };
        says("there is no `..` between numbers", span, "not a range here", vec![help])
    }

    /// `[..xs, 1]` and `f(...xs)`.
    fn spread(&self) -> Found {
        if !self.expects(What::Value) || !self.is(0, ".") || !self.is(1, ".") {
            return None;
        }
        let (open, close) = self.around(self.at)?;
        let dots = self.span(self.at, self.at + 2);
        if self.t(open).is_sym("(") {
            let help = Help::msg("give the list itself to a function that takes one");
            return says("a function takes a fixed number of arguments", dots, "not possible here", vec![help]);
        }
        if !self.t(open).is_sym("[") {
            return None;
        }
        // `[a, ..xs, b]` is `[a] ++ xs ++ [b]`.
        let mut edits = vec![];
        let (mut i, mut in_list) = (open + 1, true);
        let mut from: Pos = self.t(open).pos;
        while i < close {
            let dots = self.toks[i..].iter().take_while(|t| t.is_sym(".")).count();
            let first = i + if dots > 1 { dots } else { 0 };
            let end = self.end_of(first, |t| t.is_sym(","));
            let text = match (dots > 1, in_list, i == open + 1) {
                (true, _, true) => "",
                (false, _, true) => "[",
                (true, true, _) => "] ++ ",
                (true, false, _) => " ++ ",
                (false, true, _) => ", ",
                (false, false, _) => " ++ [",
            };
            edits.push(replace(Span::new(from, self.t(first).pos), text));
            in_list = dots < 2;
            from = self.t(end.max(1) - 1).end;
            i = end + 1;
        }
        edits.push(replace(Span::new(from, self.t(close).end), if in_list { "]" } else { "" }));
        says("a list has no `..`", dots, "not part of a list", vec![maybe("join lists with `++`, as in `xs ++ [1]`", edits)])
    }

    /// `List.sort(xs) using byName`
    fn using_behind(&self) -> Found {
        if self.name(0) != "using" || !self.is(-1, ")") || self.tok(1)?.t != T::Ident {
            return None;
        }
        let mut last = self.at + 1;
        while self.t(last + 1).is_sym(".") && self.t(last + 2).t == T::Ident {
            last += 2;
        }
        let (close, using) = (self.tok(-1)?, self.written(self.at, last + 1));
        let edits = vec![insert(close.pos, &if self.is(-2, "(") { using } else { format!(", {using}") }), cut(close.end, self.t(last).end)];
        says("`using` goes inside the call", self.span(self.at, last + 1), "belongs before the `)`", vec![surely("move it there", edits)])
    }

    /// `f"n {x}"`, `s"n $x"` and `"a" "b"`.
    fn beside_text(&self) -> Found {
        self.after(What::Value)?;
        let (before, t) = (self.tok(-1)?, self.tok(0)?);
        if !is_text(t) {
            return None;
        }
        if before.t == T::Ident && self.joined(0) && before.v.len() <= 2 {
            const HOW: &str = "a text takes values as it is: `\"n ${x}\"`";
            // Where the text has no escapes, its characters are where they stand in the code.
            let plain = t.t == T::Text && t.pos.line == t.end.line && t.pos.col + 2 + t.v.encode_utf16().count() as u32 == t.end.col;
            let inside = match before.v.as_str() {
                _ if t.t == T::TextStart && before.v != "f" => Some(vec![]),
                "s" if plain => texts::marked(&t.v),
                _ if plain => texts::in_braces(&t.v),
                _ => None,
            };
            let at = |i: usize| Pos::new(t.pos.line, t.pos.col + 1 + i as u32);
            let edits = inside.map(|inside| {
                let values = inside.into_iter().map(|(from, to, text)| replace(Span::new(at(from), at(to)), &text));
                std::iter::once(cut(before.pos, before.end)).chain(values).collect()
            });
            let help = edits.map_or_else(|| Help::msg(HOW), |edits| maybe(HOW, edits));
            return says("a text has no letter before it", before.span(), "leave this out", vec![help]);
        }
        // In a call or a list a `,` may be missing.
        let in_block = self.around(self.at).is_none_or(|(open, _)| self.t(open).is_sym("{"));
        (is_text(before) && in_block)
            .then(|| says("texts are joined with `++`", t.span(), "a second text", vec![maybe("add `++`", vec![insert(t.pos, "++ ")])]))?
    }

    /// `x <> y`, `x ** 2`, `x << 2`, `x++`, `x!`, `a | b` and `ok && <p>..</p>`.
    fn symbol(&self) -> Found {
        let (before, t) = (self.tok(-1)?, self.tok(0)?);
        if self.expects(What::Value) {
            let both = Span::new(before.pos, t.end);
            // At the start of a line it is markup, `<>..</>`.
            if self.pair("<", ">") && self.tok(-2)?.end.line == t.pos.line {
                return says("`<>` is not an operator", both, "use `!=`", vec![surely("replace it with `!=`", vec![replace(both, "!=")])]);
            }
            if self.pair("*", "*") {
                return says("`**` is not an operator", both, "not an operator here", vec![Help::msg("write `Int.pow(x, 2)`")]);
            }
            if self.pair("<", "<") || self.pair(">", ">") {
                let help = Help::msg("a number is moved by `n` bits with `x * Int.pow(2, n)` and `x / Int.pow(2, n)`");
                return says("there are no operators on bits", both, "not an operator here", vec![help]);
            }
            if t.is_sym("<") && before.is_sym("&&") {
                const HOW: &str = "write `{if ok { <p>Hi</p> } else { <></> }}`";
                let whole = self.around(self.at).filter(|(open, close)| {
                    let left = &self.toks[open + 1..self.at - 1];
                    self.t(*open).is_sym("{")
                        && *close > self.at
                        && !left.is_empty()
                        && !left.iter().any(|t| t.is_sym(";") || t.is_sym("=>") || t.is_ident("if"))
                });
                let edits = whole.map(|(open, close)| {
                    let gap = Span::new(self.t(self.at - 2).end, t.pos);
                    vec![insert(self.t(open + 1).pos, "if "), replace(gap, " { "), insert(self.t(close - 1).end, " } else { <></> }")]
                });
                let help = edits.map_or_else(|| Help::msg(HOW), |edits| maybe(HOW, edits));
                return says("`&&` takes two `Bool`s, and markup is none", before.span(), "not before markup", vec![help]);
            }
        }
        // `x++;`, `x--;`
        let (op, first) = if before.is_sym("++") { ("++", -1) } else { ("--", -2) };
        let changes = op == "++" || before.is_sym("-") && self.is(-2, "-");
        if changes && (t.is_sym(";") || t.is_sym("}")) && self.joined(first) && !self.name(first - 1).is_empty() {
            let help = Help::msg(format!("make a new one: `let {0}2 = {0} {1} 1;`", self.name(first - 1), &op[1..]));
            return says(
                format!("`{op}` changes nothing here, bindings are immutable"),
                Span::new(self.tok(first)?.pos, before.end),
                "needs a value after it",
                vec![help],
            );
        }
        self.after(What::Value)?;
        if t.is_sym("!") && self.joined(0) && self.joined(1) && before.t == T::Ident && !upper(before) && self.tok(1).is_some_and(opens) {
            return self.with_a_mark(before);
        }
        if t.is_sym("!") {
            let help = vec![
                Help::msg("`Option.withDefault(x, 0)` says what to take if there is none"),
                Help::msg("`match x { Some(n) => .., None => .. }` tells the two apart, and `x?` gives `None` back"),
            ];
            return says("no operator takes the value out of an `Option`", t.span(), "there may be none", help);
        }
        if t.is_sym("|") {
            let help = vec![Help::msg("`||` is true if one of two is"), Help::msg("`x |> f` gives `x` to the function `f`")];
            return says("`|` is not an operator", t.span(), "not an operator here", help);
        }
        None
    }

    /// `println!(..)`, `format!(..)` and `vec![..]`.
    fn with_a_mark(&self, name: &Tok) -> Found {
        let whole = Span::new(name.pos, self.tok(0)?.end);
        let help = match names::called_with_a_mark(&name.v) {
            _ if name.v == "vec" && self.is(1, "[") && !self.t(self.end_of(self.at + 2, |t| t.is_sym(";"))).is_sym(";") => {
                surely("a list is written `[a, b]`", vec![replace(whole, "")])
            }
            Some(names::Here::Named(n)) => maybe(format!("it is called `{n}` here"), vec![replace(whole, n)]),
            Some(names::Here::Written(how)) => Help::msg(how),
            None => maybe("a function is called without it", vec![replace(self.tok(0)?.span(), "")]),
        };
        says("there are no macros", whole, "nothing is called with a `!`", vec![help])
    }

    /// `x mod 2`, `x is y`, `x in xs` and `x as T`.
    fn operator(&self) -> Found {
        self.after(What::Value)?;
        let of_types = "a value has one type; `match` tells its constructors apart";
        let (word, words, here, help) = match (self.name(0), self.name(1)) {
            ("is", "not") => ("is not", 2, "!=", ""),
            ("is", _) if self.tok(1).is_some_and(upper) => ("is", 1, "", of_types),
            ("is" | "eq", _) => (self.name(0), 1, "==", ""),
            ("ne" | "xor", _) => (self.name(0), 1, "!=", ""),
            ("mod" | "rem", _) => (self.name(0), 1, "%", ""),
            ("div", _) => ("div", 1, "/", ""),
            ("in", _) => ("in", 1, "", "write `List.contains(xs, x)`, or `Map.has(m, key)`"),
            ("as", _) => ("as", 1, "", "a function makes one from the other, as `Int.toText(n)` and `Text.toInt(t)` do"),
            ("instanceof" | "isa", _) => (self.name(0), 1, "", of_types),
            _ => return None,
        };
        let span = self.span(self.at, self.at + words);
        let says = |label: String, help| says(format!("`{word}` is not an operator"), span, label, vec![help]);
        if here.is_empty() {
            return says("not an operator here".into(), Help::msg(help));
        }
        says(format!("use `{here}`"), surely(format!("replace `{word}` with `{here}`"), vec![replace(span, here)]))
    }

    /// `(1, 2)`, a block that ends with `1, 2`, and `let (a, b) = p;`
    fn value_tuple(&self) -> Found {
        if self.name(-1) == "let" && self.is(0, "(") {
            let (close, commas) = self.parts(self.at);
            let two = commas.len() == 1 && self.is(2, ",") && close == self.at + 4;
            let help = if two {
                let fields = format!("{{ first: {}, second: {} }}", self.name(1), self.name(3));
                maybe("take a `Pair` apart by its fields", vec![replace(self.span(self.at, close + 1), &fields)])
            } else {
                Help::msg("a record is taken apart with `let { width, height } = size;`")
            };
            return says(super::NO_TUPLES, self.span(self.at, close + 1), "expected a name", vec![help]);
        }
        let first = self.after(What::Value).filter(|_| self.is(0, ","))?;
        let (open, close) = self.around(self.at)?;
        let block = self.t(open).is_sym("{");
        // Not in `f({ a, b })`, which is a record elsewhere, and `fn f(): Int {Db, Log} { 1 }`, nor
        // in `f(if a, b { .. })`, where the value isn't all that stands before the `,`.
        let is_other = || open.checked_sub(1).is_some_and(|i| ["=", "(", "[", ",", ":"].iter().any(|s| self.t(i).is_sym(s))) || self.t(close + 1).is_sym("{");
        if if block { is_other() } else { !self.t(open).is_sym("(") || first != open + 1 } {
            return None;
        }
        let (all, pair) = match block {
            true => (self.span(first, close), vec![insert(self.t(first).pos, "Pair.of("), insert(self.t(close - 1).end, ")")]),
            false => (self.span(open, close + 1), vec![insert(self.t(open).pos, "Pair.of")]),
        };
        let help = match self.parts(open).1.len() {
            1 => vec![maybe("`Pair` holds two values", pair), super::named_fields("or declare a record")],
            _ => vec![super::named_fields("declare a record")],
        };
        says(super::NO_TUPLES, all, "expected one value", help)
    }
}

/// How a map is made.
const PAIRS: &str = "for a map, write `Map.fromList([Pair.of(\"a\", 1)])`";
