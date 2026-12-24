//! Patterns, types and definitions written the way other languages write them.

use super::{Found, NO_TUPLES, Place, What, cut, insert, maybe, misspells, named_fields, not_a_keyword, opens, replace, says, slip, surely, upper};
use crate::lexer::{T, Tok};
use shadow_core::error::{Help, Pos, Span};

// ---------- patterns ----------

impl Place<'_> {
    /// `case Some(n) =>`, `Some n =>`, `Some(n) if n > 1 =>`, `1 | 2 =>`, `1: a`, `Task { a } =>`
    /// and `[x, y] =>`.
    pub(super) fn patterns(&self) -> Found {
        let t = self.tok(0)?;
        // `.Red =>`
        if self.expects(What::Pattern) && t.is_sym(".") && self.tok(1).is_some_and(upper) {
            let help = surely("remove the `.`", vec![cut(t.pos, t.end)]);
            return says("a constructor has no `.` in front of it", t.span(), "leave this out", vec![help]);
        }
        if self.expects(What::Pattern) && t.t == T::Sym {
            let help = match t.v.as_str() {
                "[" => "match on `List.first(xs)`, which is `Some(x)` or `None`; `List.drop(xs, 1)` is the rest",
                "(" => "match on one value, and inside its arm on the other",
                "{" => "take the record apart inside the arm: `let { a } = x;`",
                "." | "<" | ">" => "compare inside an arm: `n => if n < 10 { .. } else { .. }`",
                _ => return None,
            };
            return says("a pattern is a constructor, a literal or a name", t.span(), "not a pattern", vec![Help::msg(help)]);
        }
        let first = self.after(What::Pattern)?;
        let last = self.tok(-1)?;
        if last.is_ident("case") && first == self.at - 1 {
            return says("an arm has no `case`", last.span(), "leave this out", vec![surely("remove `case`", vec![cut(last.pos, t.pos)])]);
        }
        if matches!(self.name(0), "if" | "when" | "where") {
            let help = Help::msg("ask inside the arm, as in `Some(n) => if n > 1 { .. } else { .. }`");
            return says("an arm has no condition", t.span(), "only the pattern decides", vec![help]);
        }
        if t.is_sym("|") || t.is_sym(",") {
            return says("an arm has one pattern", t.span(), "a second one", vec![Help::msg("write an arm for each, as in `Red => 1, Blue => 1`")]);
        }
        if t.is_sym(":") {
            return says("an arm is written with `=>`", t.span(), "use `=>` here", vec![surely("replace `:` with `=>`", vec![replace(t.span(), " =>")])]);
        }
        if !upper(last) {
            return None;
        }
        if t.is_sym("{") {
            let help = Help::msg("give it a name, and take it apart inside the arm: `x => { let { a } = x; .. }`");
            return says("a pattern has no fields", t.span(), "not part of a pattern", vec![help]);
        }
        // `Some n =>`, `Rect w h =>`
        let holds = |t: &&Tok| t.t == T::Ident && crate::parser::is_name(&t.v) || matches!(t.t, T::Int | T::Text);
        let held = self.toks[self.at..].iter().take_while(holds).count();
        if held == 0 || !self.is(held as isize, "=>") {
            return None;
        }
        let mut edits = vec![replace(Span::new(last.end, t.pos), "(")];
        edits.extend((1..held).map(|i| insert(self.t(self.at + i - 1).end, ",")));
        edits.push(insert(self.t(self.at + held - 1).end, ")"));
        let help = surely(format!("write `{}(..)`", last.v), edits);
        says("what a constructor holds stands in parentheses", self.span(self.at, self.at + held), "needs `( )`", vec![help])
    }
}

// ---------- types ----------

const OPTION: &str = "a value that may be missing has the type `Option<..>`";
const FIXED: &str = "a function takes a fixed number of arguments";

impl Place<'_> {
    pub(super) fn types(&self) -> Found {
        self.table().or_else(|| self.after_type()).or_else(|| self.optional_field()).or_else(|| self.instead_of_type())
    }

    /// `Int?`, `Int[]`, `Int | null`, `Int | Text` and `Int -> Int`.
    fn after_type(&self) -> Found {
        let first = self.after(What::Type)?;
        let (t, last) = (self.tok(0)?, self.tok(-1)?);
        let option = |after: usize| {
            let edits = vec![insert(self.t(first).pos, "Option<"), replace(Span::new(last.end, self.t(after - 1).end), ">")];
            says(OPTION, self.span(self.at, after), "not part of a type", vec![surely("write `Option<..>`", edits)])
        };
        if t.is_sym("?") {
            return option(self.at + 1);
        }
        if t.is_sym("|") && matches!(self.name(1), "null" | "undefined" | "nil" | "None") {
            return option(self.at + 2);
        }
        if t.is_sym("|") {
            let help = Help::msg("declare a type for them: `type IdOrName = Id(Int) | Name(Text)`");
            return says("a value has one type", t.span(), "a second type", vec![help]);
        }
        if t.is_sym("[") {
            let after = self.close_of(self.at) + 1;
            let edits = vec![insert(self.t(first).pos, "List<"), replace(self.span(self.at, after), ">")];
            return says("a list has the type `List<..>`", self.span(self.at, after), "not part of a type", vec![surely("write `List<..>`", edits)]);
        }
        if t.is_sym("->") || t.is_sym("=>") && !self.is_result(first) {
            let edits = vec![insert(self.t(first).pos, "fn("), replace(Span::new(last.end, t.end), ") ->")];
            return says(
                "the type of a function starts with `fn`",
                self.span(first, self.at + 1),
                "a function's type",
                vec![surely("write `fn(..) -> ..`", edits)],
            );
        }
        None
    }

    /// `b?: Int`, for a field or a parameter.
    fn optional_field(&self) -> Found {
        if self.name(-1).is_empty() || !self.is(0, "?") || !self.is(1, ":") {
            return None;
        }
        let from = self.at + 2;
        let to = self.end_of(from, |t| t.t == T::Sym && matches!(t.v.as_str(), "," | "=" | ";"));
        let edits = vec![cut(self.tok(0)?.pos, self.tok(1)?.pos), insert(self.t(from).pos, "Option<"), insert(self.t(to - 1).end, ">")];
        (to > from).then(|| says(OPTION, self.tok(0)?.span(), "not part of a name", vec![surely("write `Option<..>`", edits)]))?
    }

    /// `[Int]`, `(Int) => Int`, `(Int, Text)`, `{ a: Int }`, `()`, `?Int`, `"red"` and `...Int`.
    fn instead_of_type(&self) -> Found {
        let t = self.tok(0).filter(|_| self.expects(What::Type))?;
        if t.t == T::Text || t.t == T::Int {
            let help = Help::msg("declare a type with a constructor for each value: `type Color = Red | Blue`");
            return says("a value is not a type", t.span(), "expected a type", vec![help]);
        }
        if t.is_sym(".") && self.is(1, ".") {
            return says(FIXED, t.span(), "expected a type", vec![Help::msg("take a list, as in `xs: List<Int>`")]);
        }
        if t.is_sym("?") {
            let to = self.end_of(self.at + 1, |t| t.t == T::Sym && matches!(t.v.as_str(), "," | "{" | "=" | ";"));
            let edits = vec![replace(t.span(), "Option<"), insert(self.t(to - 1).end, ">")];
            return (to > self.at + 1).then(|| says(OPTION, t.span(), "not part of a type", vec![surely("write `Option<..>`", edits)]))?;
        }
        if !opens(t) {
            return None;
        }
        let (close, commas) = self.parts(self.at);
        let (span, last) = (self.span(self.at, close + 1), self.t(close).span());
        let empty = close == self.at + 1;
        let arrow = self.t(close + 1);
        match t.v.as_str() {
            "[" if commas.is_empty() && !empty => {
                let edits = vec![replace(t.span(), "List<"), replace(last, ">")];
                says("a list has the type `List<..>`", span, "expected a type", vec![surely("write `List<..>`", edits)])
            }
            "{" if empty || self.is(2, ":") || self.is(2, "?") || self.is(2, ",") => {
                let help = Help::msg("declare it, as in `type Size = { width: Int, height: Int }`, and write `Size` here");
                says("the type of a record has a name", span, "expected a type", vec![help])
            }
            "(" if arrow.is_sym("=>") || arrow.is_sym("->") => {
                let mut edits = vec![insert(t.pos, "fn")];
                // `(x: Int) => Int`: what a function takes has no names in its type.
                let named = (self.at + 1..close).filter(|&i| self.t(i).t == T::Ident && self.t(i + 1).is_sym(":"));
                edits.extend(named.map(|i| cut(self.t(i).pos, self.t(i + 2).pos)));
                if arrow.is_sym("=>") {
                    edits.push(replace(arrow.span(), "->"));
                }
                let help = surely("write `fn(..) -> ..`", edits);
                says("the type of a function starts with `fn`", self.span(self.at, close + 2), "a function's type", vec![help])
            }
            "(" if empty => says("the type of `()` is `Unit`", span, "expected a type", vec![surely("write `Unit`", vec![replace(span, "Unit")])]),
            "(" if commas.is_empty() => {
                says("a type has no parentheses", span, "expected a type", vec![surely("remove them", vec![cut(t.pos, t.end), cut(last.start, last.end?)])])
            }
            "(" | "[" => {
                let pair = maybe("`Pair` holds two values", vec![replace(t.span(), "Pair<"), replace(last, ">")]);
                let help = if commas.len() == 1 { vec![pair, named_fields("or declare a record")] } else { vec![named_fields("declare a record")] };
                says(NO_TUPLES, span, "expected a type", help)
            }
            _ => None,
        }
    }

    /// Is the type that starts there what a function gives, as in `fn f(x: Int): Int`?
    fn is_result(&self, first: usize) -> bool {
        first >= 2 && self.t(first - 1).is_sym(":") && self.t(first - 2).is_sym(")")
    }
}

// ---------- definitions ----------

impl Place<'_> {
    pub(super) fn definitions(&self) -> Found {
        self.after_signature()
            .or_else(|| self.effects_alone())
            .or_else(|| self.member())
            .or_else(|| self.type_declaration())
            .or_else(|| self.after_a_name())
            .or_else(|| self.top())
    }

    /// `fn a(): Int {Db} { 1 }`, with the effects where the body would stand.
    fn effects_alone(&self) -> Found {
        let open = match self.around(self.at) {
            Some((open, close)) if self.t(close + 1).is_sym("{") => open,
            None if self.is(0, "{") && self.is(-1, "}") => self.around(self.at - 1)?.0,
            _ => return None,
        };
        let close = self.close_of(open);
        let is_part = |t: &Tok| matches!(t.t, T::Ident | T::Text) || t.t == T::Sym && matches!(t.v.as_str(), "," | "." | "<" | ">" | "*");
        if !self.t(open).is_sym("{") || !upper(self.t(open + 1)) || !self.toks[open + 1..close].iter().all(is_part) {
            return None;
        }
        // All of a signature stands before them.
        let mut i = open.checked_sub(1)?;
        while !self.t(i).is_ident("fn") {
            match self.t(i) {
                t if super::closes(t) => i = self.around(i)?.0,
                t if t.t == T::Sym && matches!(t.v.as_str(), "{" | ";" | "=>" | "/") => return None,
                _ => {}
            }
            i = i.checked_sub(1)?;
        }
        let help = maybe("write `/ {..}`", vec![insert(self.t(open).pos, "/ ")]);
        says("the effects of a function follow a `/`", self.span(open, close + 1), "expected `/` before this", vec![help])
    }

    /// `fn a(): Int = 1`, `fn a(): Int => 1`, `fn a(): Int with Db`, `fn a(x: Int = 1)`,
    /// `test a = b`, `type P = { a: Int = 1 }` and `type P = { a: Int default 1 }`.
    fn after_signature(&self) -> Found {
        let t = self.tok(0)?;
        let result = self.after(What::Type).is_some_and(|first| self.is_result(first));
        let test = self.name(-2) == "test" && self.around(self.at).is_none();
        if (result || test) && (t.is_sym("=") || t.is_sym("=>")) {
            let end = if self.around(self.at).is_none() { self.end_of_definition() } else { self.t(self.end_of_value(self.at + 1) - 1).end };
            let what = if test { "test" } else { "function" };
            let help = maybe("put it in braces", vec![replace(t.span(), "{"), insert(end, " }")]);
            return says(format!("the body of a {what} is a block"), t.span(), "expected `{`", vec![help]);
        }
        if self.around(self.at).is_none() && self.is(-1, ")") && t.is_sym("=>") {
            let help = Help::msg("write `fn name(x: Int): Int { ... }`");
            return says("a function says what type it gives, and its body is a block", t.span(), "expected `:` and a type", vec![help]);
        }
        if result && self.name(0) == "where" {
            let help = Help::msg("as in `fn show<a: Show>(x: a): Text { ... }`");
            return says("what a type must have stands beside its name", t.span(), "not here", vec![help]);
        }
        if result && self.name(0) == "throws" {
            let help = vec![Help::msg("give a `Result<Int, Text>`"), Help::msg("or write `/ {Fail<Text>}`, and `Fail.fail(\"..\")` in the function")];
            return says("there are no exceptions", t.span(), "expected `{` or `/ {..}`", help);
        }
        if result && (t.is_sym("!") || matches!(self.name(0), "with" | "uses" | "using" | "needs" | "performs" | "effects")) {
            let edits = if self.is(1, "{") {
                vec![replace(t.span(), if t.is_sym("!") { "/ " } else { "/" })]
            } else {
                let end = self.end_of(self.at + 1, |t| t.is_sym("{"));
                vec![replace(Span::new(t.pos, self.t(self.at + 1).pos), "/ {"), insert(self.t(end - 1).end, "}")]
            };
            return says("the effects of a function follow a `/`", t.span(), "expected `{` or `/ {..}`", vec![maybe("write `/ {..}`", edits)]);
        }
        let (open, _) = self.around(self.at).filter(|_| t.is_sym("=") || t.is_ident("default"))?;
        let of = self.after(What::Type);
        if let Some(first) = of.filter(|_| self.t(open).is_sym("{")) {
            let (field, value, end) = (first - 2, self.at + 1, self.end_of_value(self.at + 1));
            let edits = vec![
                replace(Span::new(self.t(field).pos, self.t(value).pos), "#[default("),
                insert(self.t(end - 1).end, &format!(")] {}", self.written(field, self.at))),
            ];
            let help = "write it there; it is for stored rows and requests that don't have the field, and code still gives it";
            let help = if end > value { maybe(help, edits) } else { Help::msg("as in `#[default(0)] rank: Int`") };
            return says("a field's default stands before the field", t.span(), "not here", vec![help]);
        }
        // `fn a(n = 1)` has no type either.
        if of.is_none() && !(self.name(open as isize - self.at as isize - 2) == "fn" && self.around(open).is_none()) {
            return None;
        }
        let help = Help::msg("write a second function that gives it, or make the parameter an `Option`");
        says("a parameter has no default value", t.span(), "not possible here", vec![help])
    }

    /// Where the definition ends that this place is in: before the next one, which starts a line.
    fn end_of_definition(&self) -> Pos {
        let next = (self.at + 1..self.toks.len()).find(|&i| self.t(i).t == T::Eof || self.t(i).pos.col == 1 && !super::closes(self.t(i)));
        self.t(next.unwrap_or(self.toks.len()) - 1).end
    }

    /// `effect Mail { send(to: Text): Int }`, `effect Mail { fn send(to: Text): Int { .. } }`,
    /// `fn a(...xs: List<Int>)` and `fn a(Int x)`.
    fn member(&self) -> Found {
        let t = self.tok(0)?;
        let (open, _) = self.around(self.at)?;
        let parameters = self.t(open).is_sym("(") && self.around(open).is_none_or(|(outer, _)| self.t(outer).is_sym("{"));
        if parameters && open >= 2 && self.t(open - 2).is_ident("fn") {
            if t.is_sym(".") && self.is(1, ".") {
                return says(FIXED, t.span(), "expected a parameter name", vec![Help::msg("take a list, as in `xs: List<Int>`")]);
            }
            let ends = self.is(1, ",") || self.is(1, ")");
            if t.t == T::Ident && !upper(t) && ends && self.tok(-1).is_some_and(upper) {
                let edits = vec![insert(self.tok(-1)?.pos, &format!("{}: ", t.v)), cut(self.tok(-1)?.end, t.end)];
                return says("a parameter has its name first", self.span(self.at - 1, self.at + 1), "expected `name: Type`", vec![surely("swap them", edits)]);
            }
        }
        let of = (0..open).rev().map(|i| self.t(i)).take_while(|t| !(t.t == T::Sym && matches!(t.v.as_str(), "{" | "}" | ";")));
        let what = of.filter(|t| matches!(t.v.as_str(), "effect" | "trait" | "impl")).last().filter(|_| self.t(open).is_sym("{"))?;
        let starts = self.tok(-1).is_some_and(|t| matches!(t.v.as_str(), "{" | "}" | ";" | ",")) || self.after(What::Type).is_some();
        if starts && t.t == T::Ident && self.is(1, "(") {
            return says(format!("`{}` has no `fn` before it", t.v), t.span(), "expected `fn`", vec![surely("add `fn`", vec![insert(t.pos, "fn ")])]);
        }
        if t.is_sym("{") && self.after(What::Type).is_some() {
            let help = match what.v.as_str() {
                "effect" => "a handler says what it does; here it has only its types: `fn send(to: Text): Int`",
                _ => "an `impl` says what it does; here it has only its types: `fn show(x: a): Text`",
            };
            return says(format!("a function of an `{}` has no body here", what.v), t.span(), "not here", vec![Help::msg(help)]);
        }
        None
    }

    /// `table notes: { text: Text }`, `table notes { .. }` and `table notes = Table<Text, Note>`.
    fn table(&self) -> Found {
        let t = self.tok(0)?;
        let named = self.name(-2) == "table" && (t.is_sym("{") || t.is_sym("<") || t.is_sym("="));
        if named && t.is_sym("=") && self.name(1) == "Table" {
            let edits = vec![replace(Span::new(self.tok(-1)?.end, t.end), ":")];
            return says("the type of a table follows `:`", t.span(), "use `:` here", vec![surely("replace `=` with `:`", edits)]);
        }
        if !named && !(self.name(-3) == "table" && self.is(-1, ":") && t.is_sym("{")) {
            return None;
        }
        let help = Help::msg("declare the row, then the table with the type of its key: `type Note = { text: Text }` and `table notes: Table<Text, Note>`");
        says("a table has the type `Table<Key, Row>`", t.span(), "not the type of a table", vec![help])
    }

    /// `type A = List<Int>`, `type alias A = Int`, `type A = "x" | "y"`, `type A = Red { x: Int }`,
    /// `type A { Red, Blue }` and `type A = { Red, Blue }`.
    fn type_declaration(&self) -> Found {
        let t = self.tok(0)?;
        let of = |o: isize| self.name(o - 2) == "type" && self.is(o, "=");
        if t.is_sym("{") && self.name(-2) == "type" && !self.is(2, ":") {
            return self.braces_for_bars(self.at, "= ");
        }
        if let Some((open, close)) = self.around(self.at) {
            // `type A = Red(x: Int)`
            let holds = open >= 2 && self.t(open).is_sym("(") && upper(self.t(open - 1)) && (self.t(open - 2).is_sym("=") || self.t(open - 2).is_sym("|"));
            let named = (open + 1..close).filter(|&i| self.t(i).t == T::Ident && self.t(i + 1).is_sym(":"));
            let edits: Vec<_> = named.map(|i| cut(self.t(i).pos, self.t(i + 2).pos)).collect();
            if holds && t.is_sym(":") && self.around(open).is_none() && !edits.is_empty() {
                return says(
                    "what a constructor holds has no names",
                    self.span(self.at - 1, self.at + 1),
                    "leave this out",
                    vec![surely("write the type alone", edits)],
                );
            }
            let declared = open >= 3 && self.t(open).is_sym("{") && self.t(open - 1).is_sym("=") && self.t(open - 3).is_ident("type");
            return declared.then(|| self.braces_for_bars(open, ""))?;
        }
        if self.name(-1) == "alias" && self.name(-2) == "type" || of(-1) && (t.is_ident("fn") || opens(t)) || of(-2) && (t.is_sym("<") || t.is_sym(".")) {
            let name = if self.name(-1) == "alias" { self.name(0) } else { self.name(if of(-1) { -2 } else { -3 }) };
            let help = vec![
                Help::msg("write the type itself where it is used"),
                Help::msg(format!("or make it a type of its own, with a constructor: `type {name} = {name}(..)`")),
            ];
            return says("a type has no second name", t.span(), "expected a constructor or `{`", help);
        }
        if (t.t == T::Text || t.t == T::Int) && (of(-1) || self.is(-1, "|")) {
            return says("the values of a type are names", t.span(), "expected a name", vec![Help::msg("name them, as in `type Color = Red | Blue`")]);
        }
        if t.is_sym("{") && upper(self.tok(-1)?) && (of(-2) || self.is(-2, "|")) {
            let c = self.name(-1);
            let help = Help::msg(format!("give it a record: `{c}({c}Info)`, with `type {c}Info = {{ .. }}`"));
            return says("what a constructor holds has no names", t.span(), "expected `(`", vec![help]);
        }
        None
    }

    /// `type Box[a] = ..`, `type Box(a) = ..`, `type Box a = ..`, `fn first[a](xs: List<a>)`,
    /// `type Job(id: Int)` and `type Price(Int)`.
    fn after_a_name(&self) -> Found {
        const SAYS: &str = "type parameters stand in `< >`";
        let t = self.tok(0).filter(|_| self.around(self.at).is_none() && self.at >= 2)?;
        let of_type = self.name(-2) == "type";
        let is_parameter = |i: usize| self.t(i).t == T::Ident && !upper(self.t(i));
        let (name, before) = (self.name(-1), self.tok(-1)?.end);
        let held = (self.at..self.toks.len()).take_while(|&i| is_parameter(i)).count();
        if of_type && held > 0 && self.is(held as isize, "=") {
            let mut edits = vec![replace(Span::new(before, t.pos), "<")];
            edits.extend((1..held).map(|i| insert(self.t(self.at + i - 1).end, ",")));
            edits.push(insert(self.t(self.at + held - 1).end, ">"));
            return says(SAYS, self.span(self.at, self.at + held), "needs `< >`", vec![surely("write `<..>`", edits)]);
        }
        if !(t.is_sym("[") && (of_type || self.name(-2) == "fn") || t.is_sym("(") && of_type) {
            return None;
        }
        let (close, commas) = self.parts(self.at);
        let (first, last) = (self.t(self.at + 1), self.t(close));
        if close == self.at + 1 || last.t == T::Eof {
            return None;
        }
        if (self.at + 1..close).all(|i| is_parameter(i) || commas.contains(&i)) {
            let edits = vec![replace(Span::new(before, t.end), "<"), replace(last.span(), ">")];
            return says(SAYS, self.span(self.at, close + 1), "needs `< >`", vec![surely("write `<..>`", edits)]);
        }
        if t.is_sym("[") || self.t(close + 1).is_sym("=") {
            return None;
        }
        if self.is(2, ":") {
            let edits = vec![replace(Span::new(before, first.pos), " = { "), replace(Span::new(self.t(close - 1).end, last.end), " }")];
            return says("the fields of a type stand in braces", t.span(), "expected `= {`", vec![surely("write `= { .. }`", edits)]);
        }
        let help = maybe(format!("write `type {name} = {name}(..)`"), vec![insert(before, &format!(" = {name}"))]);
        upper(first).then(|| says("a type has a constructor for what it holds", t.span(), "expected `=`", vec![help]))?
    }

    /// `{ Red, Blue }`, where a type has `Red | Blue`.
    fn braces_for_bars(&self, open: usize, equals: &str) -> Found {
        let (close, commas) = self.parts(open);
        let values = close > open + 1 && upper(self.t(open + 1)) && !self.t(open + 2).is_sym(":");
        let mut edits = vec![replace(Span::new(self.t(open).pos, self.t(open + 1).pos), equals)];
        let (last, between): (Vec<usize>, Vec<usize>) = commas.into_iter().partition(|c| c + 1 == close);
        edits.extend(between.into_iter().map(|c| replace(self.t(c).span(), " |")));
        edits.push(cut(self.t(last.first().copied().unwrap_or(close).max(1) - 1).end, self.t(close).end));
        values.then(|| says("the values of a type are separated by `|`", self.t(open).span(), "braces hold fields", vec![surely("write `A | B`", edits)]))?
    }

    /// `impl Show for Price`, `impl Price`, `test "adds up"`, `-- comments`, `@decorators`, a `;`
    /// after a definition, and words that stand before one.
    fn top(&self) -> Found {
        let t = self.tok(0).filter(|_| self.around(self.at).is_none())?;
        if self.name(0) == "for" && self.name(-2) == "impl" {
            let open = self.end_of(self.at + 1, |t| t.is_sym("{"));
            let edits = vec![replace(Span::new(self.tok(-1)?.end, self.tok(1)?.pos), "<"), insert(self.t(open - 1).end, ">")];
            let help = surely(format!("write `impl {}<..>`", self.name(-1)), edits);
            return says("an `impl` has its type in `< >`", t.span(), "not a keyword here", vec![help]);
        }
        if t.is_sym("{") && self.name(-2) == "impl" {
            let ty = self.name(-1);
            let help = Help::msg(format!("write functions, as in `fn {ty}.total(x: {ty}): Int {{ ... }}`, and call them as `{ty}.total(x)`"));
            return says("a type has no methods", self.tok(-1)?.span(), "expected a trait, as in `impl Show<Price>`", vec![help]);
        }
        if self.name(-1) == "test" && t.t == T::Text {
            let name = camel_case(&t.v);
            let help = if crate::parser::is_name(&name) {
                surely(format!("write `test {name}`"), vec![replace(t.span(), &name)])
            } else {
                Help::msg("as in `test addsUp { total([1, 2]) == 3 }`")
            };
            return says("a test has a name like a function's", t.span(), "expected a name", vec![help]);
        }
        let starts = self.at == 0 || self.tok(-1)?.end.line < t.pos.line;
        if starts && t.is_sym("-") && self.is(1, "-") && self.joined(1) {
            let span = self.span(self.at, self.at + 2);
            return says("a comment starts with `//`", span, "not a comment", vec![surely("write `//`", vec![replace(span, "//")])]);
        }
        let value = self.tok(-1).is_some_and(upper) && (self.is(-2, "|") || self.is(-2, "="));
        if t.is_sym(";") && (value || self.is(-1, "}") || self.is(-1, ")") || self.after(What::Type).is_some()) {
            return says("no `;` stands after a definition", t.span(), "leave this out", vec![surely("remove it", vec![cut(t.pos, t.end)])]);
        }
        if starts && t.is_sym("@") {
            let help = Help::msg("routes are listed in a router: `fn app(): Router { Router.routes([Route.get(\"/\", home)]) }`");
            return says("nothing is written above a function to change it", t.span(), "expected a definition", vec![help]);
        }
        let w = self.tok(0).filter(|t| starts && t.t == T::Ident)?;
        if let Some(meant) = ["type", "table", "test", "trait", "impl", "effect", "opaque"].into_iter().find(|k| misspells(&w.v, k)) {
            let help = maybe(format!("did you mean `{meant}`?"), vec![replace(w.span(), meant)]);
            return slip(format!("`{}` is not a keyword", w.v), w.span(), format!("close to `{meant}`"), vec![help]);
        }
        Some(not_a_keyword(self.toks, self.at, super::at_the_top(&w.v)?))
    }
}

/// `adds up` as a name: `addsUp`.
fn camel_case(words: &str) -> String {
    let mut name = String::new();
    for w in words.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()) {
        let (head, tail) = w.split_at(1);
        name += &if name.is_empty() { head.to_lowercase() } else { head.to_uppercase() };
        name += tail;
    }
    name
}
