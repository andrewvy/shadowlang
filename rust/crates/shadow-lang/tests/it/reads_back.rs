//! What a definition prints as reads back as the same definition: for code of every shape, and
//! where its names are called something else by then.

use indexmap::IndexMap;
use serde_json::Value;
use shadow_core::ast::{Def, Expr, ExprKind, TermDef, TypeDef};
use shadow_core::strip::strip_names_owned;
use shadow_core::text::unseen;
use shadow_lang::core::{children, is_builtin_typedef, map_children};
use shadow_lang::parse_program;
use shadow_lang::print::{Names, print_def, print_def_at, print_def_in};
use shadow_lang::resolve::{NameCtx, resolve_term_decl, resolve_type_decl, type_named};
use shadow_lang::surface::Decl;
use std::sync::Arc;

/// The program that the code under test belongs to. Some of its names are the language's too.
const PROGRAM: &str = r#"
type P = { name: Text, n: Int }
type Box<a> = { it: a }
type Run<e> = { go: fn(Int) -> Text / {e} }
type Shape = Circle(Int) | Square | Pair(Int, Text)
type Coin = Head | Tail | Square
effect Ask { fn ask(): Int fn tell(x: Int, y: Text): Unit }
effect State<s> { fn get(): s fn put(x: s): Unit }
effect mail.Email { fn send(x: Text): Unit }
trait Shows<a> { fn shows(x: a): Text }
trait mail.Sent<a> { fn sent(x: a): Text }
origin api = "https://api.example.com"
signal paid: Int
"#;

/// Its functions.
const TERMS: [&str; 5] = ["f", "sum", "List.total", "mail.send", "showInt"];

/// What some of its names are changed to: to one that a local has, or that the language has.
const RENAMED: [(&str, &str); 9] = [
    ("f", "x"),
    ("sum", "y"),
    ("List.total", "x.total"),
    ("mail.send", "Text.trim"),
    ("P", "name.P"),
    ("Coin", "Result"),
    ("Ask", "Fail"),
    ("Shows", "Show"),
    ("api", "x.api"),
];

/// What each name of the program stands for: a function's key, or a type's and what it is.
#[derive(Default)]
struct Program {
    terms: IndexMap<String, String>,
    types: IndexMap<String, (String, TypeDef)>,
}

impl Program {
    /// The program with some of its names changed.
    fn new(renamed: &[(&str, &str)]) -> Program {
        let now = |n: &str| renamed.iter().find(|(from, _)| *from == n).map_or(n, |(_, to)| to).to_string();
        let mut p = Program::default();
        for d in parse_program(PROGRAM).unwrap() {
            let t = resolve_type_decl(&d, &p).unwrap();
            p.types.insert(now(d.name()), (format!("sh2_{:064x}", 1000 + p.types.len()), t));
        }
        for (i, n) in TERMS.iter().enumerate() {
            p.terms.insert(now(n), format!("sh2_{:064x}", 2000 + i));
        }
        p
    }

    /// The one definition in `code`, by name.
    fn read(&self, code: &str) -> Result<(String, Def), String> {
        let decls = parse_program(code).map_err(|e| e.text.clone())?;
        let def = match &decls[0] {
            d @ (Decl::Type { .. } | Decl::Trait { .. }) => resolve_type_decl(d, self).map(|t| Def::Type(t.into())),
            d => resolve_term_decl(d, self).map(|(t, test)| if test { Def::Test(t.into()) } else { Def::Fn(t.into()) }),
        };
        def.map(|def| (decls[0].name().to_string(), def)).map_err(|e| e.text.clone())
    }

    fn print(&self, (name, def): &(String, Def)) -> String {
        print_def(name, def, "", self)
    }

    /// Its source in lines of at most `width` characters, as far as they can break.
    fn print_in(&self, width: usize, (name, def): &(String, Def)) -> String {
        print_def_in(width, name, def, "", self)
    }
}

impl NameCtx for Program {
    fn term(&self, name: &str) -> Option<Expr> {
        self.terms.get(name).map(|h| Expr::new(ExprKind::Ref { h: h.clone(), d: None }))
    }
    fn type_(&self, name: &str) -> Option<String> {
        self.types.get(name).map(|(h, _)| h.clone())
    }
    fn ctors(&self, name: &str) -> Vec<(String, String)> {
        let of = |(tn, (h, t)): (&String, &(String, TypeDef))| {
            let found = t.variants.iter().flatten().map(|(c, _)| c).find(|c| *c == name || format!("{tn}.{c}") == name);
            found.map(|c| (h.clone(), c.clone()))
        };
        self.types.iter().filter_map(of).collect()
    }
    fn all_names(&self) -> Vec<String> {
        self.terms.keys().chain(self.types.keys()).cloned().collect()
    }
    fn type_arity(&self, h: &str) -> Option<usize> {
        self.type_def(h).map(|t| t.params.as_ref().map_or(0, Vec::len))
    }
    fn type_def(&self, h: &str) -> Option<Arc<TypeDef>> {
        self.types.values().find(|(k, _)| k == h).map(|(_, t)| Arc::new(t.clone()))
    }
    fn table(&self, name: &str) -> Option<String> {
        (name == "orders").then(|| name.to_string())
    }
}

impl Names for Program {
    fn term(&self, h: &str) -> Option<String> {
        self.terms.iter().find(|(_, k)| *k == h).map(|(n, _)| n.clone())
    }
    fn type_(&self, h: &str) -> Option<String> {
        let own = self.types.iter().find(|(_, (k, _))| k == h).map(|(n, _)| n.clone());
        own.or_else(|| is_builtin_typedef(h).then(|| if type_named(self, h).as_deref() == Some(h) { h.to_string() } else { format!("builtin.{h}") }))
    }
    fn reader(&self) -> Option<&dyn NameCtx> {
        Some(self)
    }
}

/// Code at random, the same for a seed each time.
struct Code {
    seed: u64,
    /// The type being declared, if that is what the code does.
    own: &'static str,
    /// Whether types may have labels here.
    labels: bool,
}

impl Code {
    fn below(&mut self, n: usize) -> usize {
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        (self.seed >> 20) as usize % n
    }

    fn one(&mut self, of: &[&str]) -> String {
        of[self.below(of.len())].to_string()
    }

    /// Up to `most` of them.
    fn some(&mut self, most: usize, between: &str, f: &mut dyn FnMut(&mut Code) -> String) -> String {
        (0..self.below(most + 1)).map(|_| f(self)).collect::<Vec<_>>().join(between)
    }

    /// A name for a local. The program has something with the same name for some.
    fn local(&mut self) -> String {
        self.one(&["x", "y", "it", "name", "n", "f", "sum"])
    }

    /// A name for a local that is given at once with these, and so is none of them.
    fn beside(&mut self, given: &mut Vec<String>) -> String {
        let name = loop {
            let name = self.local();
            if !given.contains(&name) {
                break name;
            }
        };
        given.push(name.clone());
        name
    }

    /// The same beside a name that is always there.
    fn but(&mut self, name: &str) -> String {
        self.beside(&mut vec![name.into()])
    }

    fn name(&mut self) -> String {
        self.one(&[
            "x",
            "x",
            "y",
            "y",
            "it",
            "name",
            "n",
            "x.n",
            "it.name.n",
            "f",
            "f",
            "sum",
            "List.total",
            "mail.send",
            "Text.trim",
            "List.map",
            "Json.from",
            "builtin.Text.trim",
            "Circle",
            "Shape.Square",
            "Coin.Square",
            "Head",
            "Some",
            "None",
            "Ok",
            "Err",
            "Less",
            "Shows.shows",
            "mail.Sent.sent",
            "Show.show",
            "Ask.ask",
            "Ask.tell",
            "State.get",
            "Fail.fail",
            "mail.Email.send",
            "api",
            "paid",
            ".name",
            ".it.n",
        ])
    }

    fn leaf(&mut self) -> String {
        match self.below(5) {
            0 => self.one(&["0", "7", "9007199254740993", "true", "()", "\"\"", "\"a\"", "\"a \\\"b\\\" \\${c}\\n\"", "?", "?todo", "[]"]),
            1 => self.one(&["f()", "x.n()", "Fail.fail()", "\"\"\"a \"b\" ${c} \\n\"\"\"", "\"\"\"\n  a\n    b\n\n  c\n  \"\"\"", "\"\"\"\"\"\""]),
            _ => self.name(),
        }
    }

    fn ty(&mut self, d: usize) -> String {
        let t = self.unlabelled(d);
        if self.labels && !t.starts_with("fn") && self.below(6) == 0 { t + &self.one(&[" @Personal", " @Secret"]) } else { t }
    }

    fn unlabelled(&mut self, d: usize) -> String {
        if d == 0 || self.below(3) == 0 {
            return self.one(&[
                "Int",
                "Text",
                "Bool",
                "Unit",
                "Json",
                "Never",
                "Response",
                "P",
                "Shape",
                "Coin",
                "a",
                "Html",
                "Html<Never>",
                "Html<a>",
                "Attribute",
                "Router",
                "Router<Text>",
                "Ordering",
                "Run<{e}>",
                self.own,
            ]);
        }
        let d = d - 1;
        match self.below(6) {
            0 => format!("List<{}>", self.ty(d)),
            1 => format!("Option<{}>", self.ty(d)),
            2 => format!("Box<{}>", self.ty(d)),
            3 => format!("Result<{}, {}>", self.ty(d), self.ty(d)),
            4 => format!("Html<{}>", self.ty(d)),
            _ => format!("fn({}) -> {}{}", self.some(2, ", ", &mut |c| c.ty(d)), self.ty(d), self.effects(d)),
        }
    }

    fn effects(&mut self, d: usize) -> String {
        let labels = std::mem::take(&mut self.labels);
        let one = &mut |c: &mut Code| match c.below(9) {
            0 => format!("State<{}>", c.ty(d)),
            1 => format!("Fail<{}>", c.ty(d)),
            _ => c.one(&["Db", "Db<orders>", "Net<api>", "Log", "Ask", "mail.Email", "e"]),
        };
        let set = if self.below(2) == 0 { String::new() } else { format!(" / {{{}}}", self.some(3, ", ", one)) };
        self.labels = labels;
        set
    }

    fn expr(&mut self, d: usize) -> String {
        let s = if d == 0 || self.below(8) == 0 { self.leaf() } else { self.node(d - 1) };
        if self.below(4) == 0 { format!("({s})") } else { s }
    }

    /// One argument at least, as some of what is called takes some.
    fn args(&mut self, d: usize) -> String {
        self.expr(d) + &self.some(2, "", &mut |c| format!(", {}", c.expr(d)))
    }

    fn node(&mut self, d: usize) -> String {
        match self.below(23) {
            0 => format!("{}({})", self.name(), self.args(d)),
            1 => format!("{}({})", self.expr(d), self.args(d)),
            2 => format!("{}({}, using showInt)", self.name(), self.expr(d)),
            3 | 4 => format!("{} |> {}", self.expr(d), self.expr(d)),
            5 => format!("{} |> {}({})", self.expr(d), self.name(), self.args(d)),
            6 | 7 => format!("{}?", self.expr(d)),
            8 | 9 => {
                let op = self.one(&["||", "&&", "==", "!=", "<", ">=", "+", "-", "++", "*", "/", "%"]);
                format!("{} {op} {}", self.expr(d), self.expr(d))
            }
            10 => format!("{}{}", self.one(&["-", "!"]), self.expr(d)),
            11 => format!("{}.{}", self.expr(d), self.one(&["name", "n", "it"])),
            12 => format!(
                "if {} {} else {}",
                self.expr(d),
                self.block(d),
                if self.below(3) == 0 { format!("if {} {} else {}", self.expr(d), self.block(d), self.block(d)) } else { self.block(d) }
            ),
            13 => {
                let arms = self.some(3, "", &mut |c| format!(" {} => {},", c.pat(2, &mut vec![]), c.expr(d)));
                format!("match {} {{ _ => {},{arms} }}", self.expr(d), self.expr(d))
            }
            14 | 15 => self.block(d),
            16 => format!("[{}]", self.some(3, ", ", &mut |c| c.expr(d))),
            17 => self.record(d),
            18 | 19 => {
                let mut given = vec![];
                let ps = self.some(2, ", ", &mut |c| {
                    let name = if c.below(6) == 0 { "_".into() } else { c.beside(&mut given) };
                    if c.below(2) == 0 { name } else { format!("{name}: {}", c.ty(1)) }
                });
                format!("fn({ps}) => {}", self.expr(d))
            }
            20 => self.handle(d),
            21 => self.text(d),
            _ => self.markup(d),
        }
    }

    fn record(&mut self, d: usize) -> String {
        match self.below(6) {
            0 => format!("P {{ name: {}, n: {} }}", self.expr(d), self.expr(d)),
            1 => format!("P {{ name, n: {} }}", self.expr(d)),
            2 => "Box { it }".to_string(),
            3 => format!("P {{ n: {}, ..{} }}", self.expr(d), self.one(&["x", "it"])),
            4 => format!("P {{ n, ..{} }}", self.expr(d)),
            _ => format!("Box {{ it: {} }}", self.expr(d)),
        }
    }

    fn pat(&mut self, d: usize, given: &mut Vec<String>) -> String {
        match self.below(if d == 0 { 3 } else { 7 }) {
            0 => self.one(&["_", "0", "-3", "\"a\"", "true"]),
            1 => self.one(&["Square", "Coin.Head", "Option.None", "None", "Less", "builtin.Less"]),
            2 => self.beside(given),
            3 => format!("Shape.Circle({})", self.pat(d - 1, given)),
            4 => format!("Pair({}, {})", self.pat(d - 1, given), self.pat(d - 1, given)),
            5 => format!("Ok({})", self.pat(d - 1, given)),
            _ => format!("Some({})", self.pat(d - 1, given)),
        }
    }

    fn block(&mut self, d: usize) -> String {
        let line = &mut |c: &mut Code| match c.below(6) {
            0 | 1 => format!("let {} = {}; ", c.local(), c.expr(d)),
            2 => format!("let {}: {} = {}; ", c.local(), c.ty(2), c.expr(d)),
            3 => format!("let {{ name, n: {} }} = {}; ", c.but("name"), c.expr(d)),
            4 => format!("let {} = {} else {}; ", c.one(&["Some(x)", "Circle(_)", "Pair(it, f)", "Square", "Coin.Head", "-1"]), c.expr(d), c.block(d)),
            _ => format!("{}; ", c.expr(d)),
        };
        let lines = self.some(3, "", line);
        let last = if self.below(5) == 0 && !lines.is_empty() { String::new() } else { self.expr(d) };
        format!("{{ {lines}{last} }}")
    }

    fn handle(&mut self, d: usize) -> String {
        let body = self.expr(d);
        let answer = |c: &mut Code| if c.below(3) == 0 { c.expr(d) } else { format!("resume({})", c.expr(d)) };
        let ret = if self.below(2) == 0 { format!(" return({}) => {},", self.local(), self.expr(d)) } else { String::new() };
        match self.below(5) {
            0 => format!("handle {body} with Ask {{ ask() => {}, tell({}, y) => {},{ret} }}", answer(self), self.but("y"), answer(self)),
            1 => {
                let (state, ty) = (self.local(), if self.below(2) == 0 { ": Int" } else { "" });
                let next = format!("resume({}, {})", self.expr(d), self.expr(d));
                format!("handle {body} with State<Int>({state}{ty} = {}) {{ get() => {next}, put(it) => {},{ret} }}", self.expr(d), answer(self))
            }
            2 => format!("handle {body} with Fail {{ fail({}) => {},{ret} }}", self.local(), self.expr(d)),
            3 => format!("handle {body} with Db {{ put({}, y) => {}, get(x) => {},{ret} }}", self.but("y"), answer(self), answer(self)),
            _ => format!("handle {body} with mail.Email {{ send(x) => {},{ret} }}", answer(self)),
        }
    }

    /// Text with code in it.
    fn text(&mut self, d: usize) -> String {
        let part = &mut |c: &mut Code| if c.below(2) == 0 { format!("${{{}}}", c.expr(d)) } else { c.one(&["a", " ", "\\\"", "\\n", "\\${", "$", "}"]) };
        format!("\"{}\"", self.some(4, "", part))
    }

    fn markup(&mut self, d: usize) -> String {
        let tag = self.one(&["p", "b", "x-note", ""]);
        let attr = &mut |c: &mut Code| match c.below(6) {
            0 => " hidden".to_string(),
            1 => c.one(&[" class=\"a &lt; b\"", " title=\"\"", " alt=\"&amp;lt; {x}\""]),
            2 => format!(" on:click={{{}}}", c.expr(d)),
            3 => format!(" on:input={{{}}}", c.expr(d)),
            4 => format!(" on:submit={{{}}}", c.expr(d)),
            _ => format!(" class={{{}}}", c.expr(d)),
        };
        let attrs = if tag.is_empty() { String::new() } else { self.some(2, "", attr) };
        let kid = &mut |c: &mut Code| match c.below(4) {
            0 => format!("{{{}}}", c.expr(d)),
            1 => c.markup(d.saturating_sub(1)),
            _ => c.one(&["a", " a ", "a &lt; b", "&amp;amp; ", "&#123;x&#125;", "\n  a\n  b\n"]),
        };
        format!("<{tag}{attrs}>{}</{tag}>", self.some(if d == 0 { 1 } else { 4 }, "", kid))
    }

    /// What a function is called with. Each name that code uses and the program doesn't have is here.
    fn params(&mut self) -> String {
        format!("(x: {}, y: {}, it: a, name: {}, n: fn(a) -> a / {{e}})", self.ty(2), self.ty(2), self.ty(1))
    }

    /// Some of `most` things that belong to a definition, each with a name of its own.
    fn members(&mut self, most: usize, between: &str, f: &mut dyn FnMut(&mut Code, char) -> String) -> String {
        ('p'..).take(1 + self.below(most)).map(|name| f(self, name)).collect::<Vec<_>>().join(between)
    }

    fn definition(&mut self) -> String {
        let d = self.below(5);
        let kind = self.below(20);
        if kind < 5 {
            self.own = if kind < 3 { "T<a, {e}>" } else { "T" };
        }
        self.labels = !matches!(kind, 2 | 3);
        let head = match kind {
            0 | 1 => {
                let fields = self.members(3, ", ", &mut |c, n| format!("{n}: {}", c.ty(3)));
                format!("type T<a, e> = {{ go: fn(a) -> a / {{e}}, {fields} }}")
            }
            2 => {
                let cases = self.members(3, " | ", &mut |c, n| format!("C{n}({}, {})", c.ty(2), c.ty(1)));
                format!("type T<a, e> = One | Go(fn(a) -> a / {{e}}) | {cases}")
            }
            3 => format!("trait T<a> {{ {} }}", self.members(3, " ", &mut |c, n| format!("fn {n}(x: {}, y: a): {}{}", c.ty(2), c.ty(2), c.effects(1)))),
            4 => format!("effect T<a> {{ {} }}", self.members(3, " ", &mut |c, n| format!("fn {n}(x: {}, y: a): {}", c.ty(2), c.ty(2)))),
            5 => "test t".to_string(),
            6 => format!("impl{} Shows<Box<a>>", self.one(&["<a>", "<a: Shows>", "<a: Shows + mail.Sent + Eq> shown:"])),
            _ => format!("fn t{}{}: {}{}", self.one(&["<a, e>", "<a: Shows, e>", "<a: Eq + mail.Sent, e>"]), self.params(), self.ty(2), self.effects(1)),
        };
        self.labels = false;
        match kind {
            0..=2 => match self.below(4) {
                0 => format!("opaque {head}"),
                1 => format!("opaque {head} for f, List.total"),
                _ => head,
            },
            3 | 4 => head,
            5 => format!("{head} {{ let x = {}; let y = x; let it = x; let name = x; let n = f; {} }}", self.expr(d), self.expr(d)),
            6 => {
                let (ret, body) = (self.ty(1), self.expr(d));
                format!("{head} {{ fn shows(x: Box<a>): {ret} {{ let y = x; let it = x; let name = x; let n = f; {body} }} }}")
            }
            _ => format!("{head} {{ {} }}", self.expr(d)),
        }
    }
}

fn code(seed: u64) -> String {
    Code { seed: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15), own: "Int", labels: false }.definition()
}

/// What the hash of a definition covers.
fn hashed(def: &(String, Def)) -> Value {
    strip_names_owned(serde_json::to_value(&def.1).unwrap())
}

#[test]
fn printed_code_reads_back_as_what_it_was() {
    let (written, renamed) = (Program::new(&[]), Program::new(&RENAMED));
    let mut read = 0;
    for seed in 1..=1500 {
        let code = code(seed);
        // Some of it says what no program may.
        let Ok(t) = written.read(&code) else { continue };
        read += 1;
        // In narrow lines all of it breaks somewhere.
        for (p, width) in [(&written, 100), (&renamed, 100), (&written, 50), (&renamed, 20), (&written, 1)] {
            let text = p.print_in(width, &t);
            match p.read(&text) {
                Ok(again) => {
                    assert_eq!(hashed(&again), hashed(&t), "seed {seed}\n{code}\nprints as\n{text}\nwhich reads as\n{}", p.print(&again));
                    assert_eq!(p.print_in(width, &again), text, "seed {seed}: it prints another way the second time");
                }
                Err(e) => panic!("seed {seed}: {e}\n{code}\nprints as\n{text}"),
            }
        }
    }
    assert!(read > 1000, "only {read} of the programs are code");
}

/// The way from `e` to each expression in it: at each step, the child that is next.
fn ways<'a>(e: &'a Expr, way: &mut Vec<usize>, all: &mut Vec<(Vec<usize>, &'a Expr)>) {
    all.push((way.clone(), e));
    for (i, c) in children(e).into_iter().enumerate() {
        way.push(i);
        ways(c, way, all);
        way.pop();
    }
}

/// `e` with a hole where `way` leads. What a pipe passes on goes to the hole that is there.
fn with_a_hole(e: Expr, way: &[usize]) -> Expr {
    let Some((next, rest)) = way.split_first() else {
        let hole = Expr::new(ExprKind::Hole { name: "here".into() });
        return match e.k {
            ExprKind::Call { mut args, pipe: true, .. } => {
                args.truncate(1);
                Expr::new(ExprKind::Call { f: hole.into(), args, using: None, pipe: true })
            }
            _ => hole,
        };
    };
    let mut i = 0..;
    map_children(e, &mut |c| if i.next() == Some(*next) { with_a_hole(c, rest) } else { c })
}

/// An error says where it came from with the code that an expression prints as in its definition.
#[test]
fn a_hole_written_over_an_expression_is_read_in_its_place() {
    let p = Program::new(&[]);
    let (mut calls, mut exact) = (0, 0);
    for seed in 1..=1500 {
        let Ok(t) = p.read(&code(seed)) else { continue };
        let Some(d) = t.1.as_term() else { continue };
        let mut all = vec![];
        ways(&d.body, &mut vec![], &mut all);
        let text = p.print(&t);
        for (way, e) in all.iter().skip(seed as usize % 16).step_by(16) {
            let (same, at) = print_def_at(&t.0, &t.1, "", &p, way);
            assert_eq!(same, text);
            // Nothing prints as the function itself, or as a `let` of its own body.
            let Some(at) = at else { continue };
            // A name is all that can be there.
            if text[..at.start].ends_with("using ") {
                continue;
            }
            let hole = if text[..at.start].ends_with("else ") { "{ ?here }" } else { "?here" };
            let holed = [&text[..at.start], hole, &text[at.end..]].concat();
            let read = hashed(&p.read(&holed).unwrap_or_else(|e| panic!("seed {seed} {way:?}: {e}\n{text}\nwith a hole is\n{holed}")));
            // What prints as a part of the code around it is said to be where that is.
            let found = (0..=way.len()).rev().find(|n| {
                let holed = TermDef { body: with_a_hole(d.body.clone(), &way[..*n]), ..TermDef::clone(d) }.into();
                hashed(&(t.0.clone(), if matches!(t.1, Def::Test(_)) { Def::Test(holed) } else { Def::Fn(holed) })) == read
            });
            let found = found.unwrap_or_else(|| panic!("seed {seed} {way:?}: `{}` is something else in\n{text}", &text[at]));
            if matches!(e.k, ExprKind::Call { .. }) {
                calls += 1;
                exact += usize::from(found == way.len());
            }
        }
    }
    // The others are written as text with code in it, or as markup.
    assert!(calls > 100 && exact * 3 > calls * 2, "{exact} of {calls} calls have a place of their own");
}

#[test]
fn a_text_never_looks_like_the_code_around_it() {
    let p = Program::new(&[]);
    let code = r#"fn g(x: Text): Html { <p title="&#x202e;&lt;&#x1b;1&#xfe0f;">a&#x2066;b&#x9b;{x ++ "\u{202e}\u{7f}\b${x}\u{200d}👩\u{200d}👩"}</p> }"#;
    let read = p.read(code).unwrap();
    let text = p.print(&read);
    assert_eq!(unseen(&text).next(), None, "{text:?}");
    let attribute = r#"title="&#x202e;&lt;&#x1b;1&#xfe0f;""#;
    assert!(text.contains(attribute) && text.contains("\"\\u{202e}\\u{7f}\\b${x}\\u{200d}👩\u{200d}👩\""), "{text}");
    assert_eq!(hashed(&p.read(&text).unwrap()), hashed(&read), "{text}");
}

/// Earlier versions read raw text with such characters in it, which has no way to write them out.
#[test]
fn raw_text_with_what_nobody_sees_prints_as_a_text() {
    let p = Program::new(&[]);
    for (inside, prints) in [("a\u{1b}b", r#""a\u{1b}b""#), ("one\ntwo\r\nthree", r#""one\ntwo\r\nthree""#), ("a\nb", "\"\"\"\n  a\n  b\n  \"\"\"")] {
        let (name, def) = p.read("fn f(): Text { \"\"\"X\"\"\" }").unwrap();
        let mut stored = serde_json::to_value(&def).unwrap();
        assert_eq!(stored["body"]["body"]["v"], "X", "{stored}");
        stored["body"]["body"]["v"] = inside.into();
        let def: Def = serde_json::from_value(stored).unwrap();
        let text = p.print(&(name, def));
        assert!(text.contains(prints), "{text}");
        p.read(&text).unwrap();
    }
}
