//! The parser. Every error it
//! reports, with its spans, labels and fixes, is pinned by the corpus;
//! `tests/it/parse.rs` checks that over real and mutated programs.

use crate::foreign::{self, Read, What};
use crate::lexer::{DocLine, Lexed, MARKUP_VOID, ONE_TOO_MANY, PResult, T, Tok, check_delimiters, early_word, lex_typed, lex_with_docs, perr, too_deep};
use crate::resolve::{NoLabel, no_label};
use crate::surface::*;

use serde_json::Map;
use shadow_core::error::{Applicability, DiagParts, Edit, Help, Label, Pos, ShadowError, Span};

/// Which of the two to write, for who mixed them up.
pub(crate) const LABEL_OR_ATTRIBUTE: &str = "a label such as `@Personal` is about the value and goes wherever the value goes; an attribute such as `#[was(\"sku\")]` is about the field and stays there";

const KEYWORDS: [&str; 9] = ["fn", "type", "test", "let", "if", "else", "match", "true", "false"];

/// How tightly an operator holds what is beside it.
pub(crate) fn bin_prec(op: &str) -> Option<u32> {
    Some(match op {
        // `x |> f(a)` binds loosest: `a + b |> f` is `f(a + b)`.
        "|>" => 1,
        "||" => 2,
        "&&" => 3,
        "==" | "!=" => 4,
        "<" | "<=" | ">" | ">=" => 5,
        "++" | "+" | "-" => 6,
        "*" | "/" | "%" => 7,
        _ => return None,
    })
}

/// Events markup can listen to, and what the value in `on:x={...}` is.
pub const MARKUP_EVENTS: [(&str, &str); 16] = [
    ("click", "msg"),
    ("dblclick", "msg"),
    ("focus", "msg"),
    ("blur", "msg"),
    ("mouseenter", "msg"),
    ("mouseleave", "msg"),
    ("input", "text"),
    ("change", "text"),
    ("keydown", "text"),
    ("keyup", "text"),
    ("submit", "form"),
    // In an island: a key that the view takes, an engine's answer, a page in a frame, and the address.
    ("press", "text"),
    ("answer", "text"),
    ("broken", "text"),
    ("visit", "text"),
    ("address", "text"),
];

/// What stands in `on:x={...}` for an event of this kind.
fn event_value(ev: &str, kind: &str) -> String {
    match kind {
        "msg" => format!("give the message to send, as in `on:{ev}={{Add}}`"),
        "text" => format!("give a function from the text to a message, as in `on:{ev}={{Typed}}` for `Typed(Text)`"),
        _ => format!("give a function from the form's fields to a message, as in `on:{ev}={{Saved}}` for `Saved(NoteForm)`"),
    }
}

/// Elements markup cannot build, with why (kept in step with the runtime's html module).
pub(crate) fn markup_blocked(tag: &str) -> Option<&'static str> {
    const PLUGIN: &str = "plugins can run code";
    const FRAME: &str = "use <iframe> instead";
    const ANIM: &str = "SVG animation can rewrite links into scripts";
    const HANDLER: &str = "SVG handlers run script";
    Some(match tag {
        "script" => {
            "pages cannot carry their own scripts: the page's Content-Security-Policy runs only the live script; use the live attributes (`<form live>`, `live-src`) for behaviour"
        }
        "base" => "<base> changes where every link on the page goes",
        "object" | "embed" | "applet" => PLUGIN,
        "frame" | "frameset" => FRAME,
        "animate" | "set" => ANIM,
        "handler" | "listener" => HANDLER,
        "foreignobject" => "it can hold HTML outside the checks",
        _ => return None,
    })
}

pub(crate) fn markup_blocked_attr(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    if n.starts_with("on") {
        return Some("event handler attributes run script, which the page's Content-Security-Policy blocks; use `<form live>` or `live-src` instead");
    }
    Some(match n.as_str() {
        "srcdoc" => "srcdoc holds a whole HTML document outside the checks",
        "live-on" | "live-app" => "set by Live.app: events are written `on:click={msg}`",
        "http-equiv" | "httpequiv" => "http-equiv can redirect the page or change its security headers",
        "dangerouslysetinnerhtml" | "innerhtml" => "there is no raw HTML in a page: text is escaped, and elements are written as markup",
        _ => return None,
    })
}

fn describe(t: &Tok) -> String {
    match t.t {
        T::Eof => "the end of the input".into(),
        T::Text => format!("`\"{}\"`", t.v),
        T::RawText => "raw text".into(),
        T::TextStart => format!("`\"{}${{`", t.v),
        T::TextMid | T::TextEnd => "`}` and the rest of the text".into(),
        T::Int => format!("`{}`", t.num),
        _ => format!("`{}`", t.v),
    }
}

fn starts_upper(s: &str) -> bool {
    s.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
}

/// First letter lowercased, as `name[0].toLowerCase() + name.slice(1)` does.
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

pub struct Parser {
    toks: Vec<Tok>,
    i: usize,
    doc_lines: Vec<DocLine>,
    /// Comments that read as if code went on in them: see [`Lexed::divisors`].
    divisors: Vec<DocLine>,
    /// Places a `///` block may document: the index of the first token, and what it is.
    anchors: Vec<(usize, DocTarget)>,
    /// Members (fields, variants, operations) of the declaration being parsed: token index and name.
    members: Vec<(usize, String)>,
    /// Where each parameter of the last parameter list starts, for `///` above a parameter.
    param_starts: Vec<(usize, String)>,
    /// The file's `use` lines, one entry per name they bring in.
    imports: Vec<Import>,
    /// The declarations marked `pub`.
    public: Vec<String>,
    /// Where each declaration and each `doc Name` stands.
    places: Vec<(DocTarget, Span)>,
    /// How many constructs that hold another one are being parsed.
    open: usize,
    /// What was read so far, for [`foreign::instead`].
    read: Read,
    /// Words of other languages that the declaration being parsed has for names, such as `class`.
    words: Vec<String>,
    /// The names that the pattern being parsed has given so far.
    bound: Vec<String>,
    /// These are statements without a block around them: the last one needs no `;`.
    bare: bool,
}

impl Parser {
    pub fn new(src: &str) -> PResult<Parser> {
        Parser::below(0, src)
    }

    /// Of source that has this many lines above it.
    fn below(lines: u32, src: &str) -> PResult<Parser> {
        let down = |p: Pos| Pos::new(p.line + lines, p.col);
        Parser::of(lines, lex_with_docs(src).map_err(|e| e.moved(down))?)
    }

    fn of(lines: u32, lexed: Lexed) -> PResult<Parser> {
        let down = |p: Pos| Pos::new(p.line + lines, p.col);
        let Lexed { mut toks, docs: mut doc_lines, mut divisors } = lexed;
        for t in &mut toks {
            (t.pos, t.end) = (down(t.pos), down(t.end));
        }
        doc_lines.iter_mut().chain(&mut divisors).for_each(|d| d.pos = down(d.pos));
        check_delimiters(&toks, &divisors)?;
        Ok(Parser {
            toks,
            i: 0,
            doc_lines,
            divisors,
            anchors: Vec::new(),
            members: Vec::new(),
            param_starts: Vec::new(),
            imports: Vec::new(),
            public: Vec::new(),
            places: Vec::new(),
            open: 0,
            read: Read::default(),
            words: Vec::new(),
            bound: Vec::new(),
            bare: false,
        })
    }

    fn peek(&self, o: usize) -> &Tok {
        &self.toks[(self.i + o).min(self.toks.len() - 1)]
    }
    fn p(&self) -> &Tok {
        self.peek(0)
    }
    fn next(&mut self) -> Tok {
        let t = self.toks[self.i.min(self.toks.len() - 1)].clone();
        self.i += 1;
        t
    }
    /// Where the last consumed token ends: the place to insert a missing `;` or `:`.
    fn last_end(&self) -> Pos {
        self.toks[self.i.saturating_sub(1).min(self.toks.len() - 1)].end
    }
    fn is_sym(&self, v: &str) -> bool {
        self.p().is_sym(v)
    }
    fn is_sym_at(&self, v: &str, o: usize) -> bool {
        self.peek(o).is_sym(v)
    }
    fn is_kw(&self, v: &str) -> bool {
        self.p().is_ident(v)
    }
    fn fail_with<X>(&self, t: &Tok, message: impl Into<String>, parts: DiagParts, detail: Map<String, serde_json::Value>) -> PResult<X> {
        let mut full = DiagParts { id: Some("S0100".into()), span: Some(t.span()), ..Default::default() };
        if parts.id.is_some() {
            full.id = parts.id;
        }
        if parts.span.is_some() {
            full.span = parts.span;
        }
        if matches!(full.id.as_deref(), Some("S0100" | "S0105" | "S0106"))
            && let Some(at) = self.toks.iter().position(|x| x.pos == t.pos)
            && let Some(e) = self.in_a_comment(at).or_else(|| foreign::instead(&self.toks, at, self.read))
        {
            return Err(e);
        }
        full.label = parts.label;
        full.labels = parts.labels;
        full.notes = parts.notes;
        full.help = parts.help;
        Err(Box::new(ShadowError::new("parse", message, Some(t.pos), detail, full)))
    }
    /// Between the token before `at` and that one is a comment in which the code seems to go on.
    fn in_a_comment(&self, at: usize) -> Option<Box<ShadowError>> {
        let before = self.toks[at.checked_sub(1)?].end;
        let next = self.divisors.get(self.divisors.partition_point(|c| c.pos < before))?;
        (next.pos < self.toks[at].pos && foreign::goes_on(&next.text)).then(|| foreign::division(next.pos))
    }
    fn fail<X>(&self, t: &Tok, message: impl Into<String>, parts: DiagParts) -> PResult<X> {
        self.fail_with(t, message, parts, Map::new())
    }

    /// Parse something held by what is being parsed. Everything that nests goes through here.
    fn inside<X>(&mut self, parse: impl FnOnce(&mut Parser) -> PResult<X>) -> PResult<X> {
        if self.open >= MAX_LEVELS {
            return Err(too_deep(self.p().span(), ONE_TOO_MANY));
        }
        self.open += 1;
        let r = parse(self);
        self.open -= 1;
        r
    }

    /// Parse a `what`, and remember where it began and ended.
    fn reading<X>(&mut self, what: What, parse: impl FnOnce(&mut Parser) -> PResult<X>) -> PResult<X> {
        let first = self.i;
        self.read.begun = Some((what, first));
        let x = self.inside(parse)?;
        self.read.ended = Some((what, first, self.i));
        Ok(x)
    }

    /// `e`, if it doesn't nest too deep: for what grows without going through [`Parser::inside`],
    /// such as a chain of operators. It is a `what`, and token `at` is where it grew.
    fn sized(&self, e: SExpr, at: usize, what: &str) -> PResult<SExpr> {
        if e.levels <= MAX_LEVELS {
            return Ok(e);
        }
        Err(too_deep(self.toks[at.min(self.toks.len() - 1)].span(), format!("this {what} makes {} levels", e.levels)))
    }

    /// `what` names the construct being parsed, for the label: "after the parameters".
    fn expect_sym(&mut self, v: &str, what: Option<&str>) -> PResult<()> {
        let t = self.p().clone();
        if t.t == T::Sym && t.v == v {
            self.next();
            return Ok(());
        }
        // Arrows and separators from other languages, where the fix is exact.
        let semicolon = v == "," && t.is_sym(";");
        if semicolon || (v == "=>" && t.v == "->") || (v == ":" && t.v == "->") || (v == "->" && t.v == "=>") {
            let why = if semicolon {
                "a `;` stands after a statement of a block"
            } else if v == ":" {
                "a return type follows `:`"
            } else if v == "=>" {
                "match arms and lambdas use `=>`"
            } else {
                "function types use `->`"
            };
            // `fn f(n: Int) -> Int` becomes `fn f(n: Int): Int`, without the space before the arrow.
            let span = if v == ":" && self.last_end().line == t.pos.line { Span::new(self.last_end(), t.end) } else { t.span() };
            return self.fail(
                &t,
                format!("expected `{v}`, found `{}`", t.v),
                DiagParts::default().id("S0102").label(format!("use `{v}` here")).note(why).help(vec![Help::fix(
                    format!("replace `{}` with `{v}`", t.v),
                    vec![Edit { span, text: v.into() }],
                    Applicability::Machine,
                )]),
            );
        }
        let what = what.map(|w| format!(" {w}")).unwrap_or_default();
        let text = match v {
            ";" | "," | ":" => Some(v),
            "=" if t.pos != self.last_end() => Some(" ="),
            // Before a `>` that would make a `=>`.
            "=" if !t.is_sym(">") => Some(" = "),
            _ => None,
        };
        let add = |text: &str| Help::fix(format!("add `{v}`"), vec![Edit { span: Span::at(self.last_end()), text: text.into() }], Applicability::Maybe);
        let help = text.map(add).into_iter().collect();
        self.fail(
            &t,
            format!("expected `{v}`{what}, found {}", describe(&t)),
            DiagParts::default().label(if t.t == T::Eof { format!("expected `{v}`") } else { "unexpected here".into() }).help(help),
        )
    }
    fn expect_kw(&mut self, v: &str) -> PResult<()> {
        let t = self.next();
        if t.t != T::Ident || t.v != v {
            return self.fail(&t, format!("expected `{v}`, found {}", describe(&t)), DiagParts::default());
        }
        Ok(())
    }
    fn ident(&mut self, what: &str) -> PResult<String> {
        let t = self.p().clone();
        if t.t != T::Ident || KEYWORDS.contains(&t.v.as_str()) {
            let label = if t.t == T::Ident { format!("`{}` is a keyword", t.v) } else { format!("expected {what}") };
            return self.fail(&t, format!("expected {what}, found {}", describe(&t)), DiagParts::default().label(label));
        }
        self.next();
        Ok(t.v)
    }
    /// The name of something that the code below can read.
    fn local(&mut self, what: &str) -> PResult<String> {
        let name = self.ident(what)?;
        self.declared(&name);
        Ok(name)
    }
    /// `at` is a name that the same pattern, or list of names, has given already.
    fn given_twice<R>(&self, at: &Tok, help: &str) -> PResult<R> {
        let parts = DiagParts::default().id("S0205").label("this would hide the first one").help(vec![Help::msg(help)]);
        self.fail(at, format!("the name `{}` is given twice", at.v), parts)
    }
    /// The code below can read something called `name`.
    fn declared(&mut self, name: &str) {
        if foreign::in_code(name) {
            self.words.push(name.into());
        }
    }
    /// Whether the next token is a word of other languages, and nothing here has it for a name.
    fn is_foreign(&self) -> bool {
        let t = self.p();
        t.t == T::Ident && foreign::in_code(&t.v) && !self.words.contains(&t.v)
    }
    /// A record field's name. Keywords are allowed (`{ type: Text }`, `k.type`): where a field
    /// name goes, nothing else can, so the parse stays unambiguous (WebAuthn and many JSON
    /// formats have a field named `type`).
    fn field_name(&mut self) -> PResult<String> {
        let t = self.p().clone();
        if t.t != T::Ident {
            return self.fail(&t, format!("expected a field name, found {}", describe(&t)), DiagParts::default().label("expected a field name"));
        }
        self.next();
        Ok(t.v)
    }

    /// `#[was("sku"), default(0)]`: the values that say more about what follows.
    fn attributes(&mut self) -> PResult<Vec<SExpr>> {
        if self.is_sym("@") {
            let at = self.p().clone();
            return self.fail(
                &at,
                "a label stands after the type, not before the field",
                DiagParts::default()
                    .id("S0328")
                    .label("`@` is for labels")
                    .note(LABEL_OR_ATTRIBUTE)
                    .help(vec![Help::msg("write `email: Text @Personal`, or `#[was(\"sku\")] code: Text`")]),
            );
        }
        let mut out = Vec::new();
        while self.is_sym("#[") {
            self.next();
            while !self.is_sym("]") {
                out.push(self.expr(0)?);
                if !self.is_sym("]") {
                    self.expect_sym(",", Some("between attributes"))?;
                }
            }
            self.next();
        }
        Ok(out)
    }

    /// a.b.c
    fn dotted_name(&mut self, what: &str) -> PResult<String> {
        let mut n = self.ident(what)?;
        while self.is_sym(".") && self.peek(1).t == T::Ident {
            self.next();
            n.push('.');
            n.push_str(&self.ident(what)?);
        }
        Ok(n)
    }

    /// The next token is a word of another language.
    fn foreign<X>(&self) -> PResult<X> {
        let hint = foreign::word(&self.p().v).unwrap_or_default();
        Err(foreign::not_a_keyword(&self.toks, self.i, hint))
    }

    pub fn expect_end(&self) -> PResult<()> {
        let t = self.p();
        if t.t != T::Eof {
            return self.fail(t, format!("unexpected {}", describe(t)), DiagParts::default().label("expected the end of the input"));
        }
        Ok(())
    }

    pub fn program(&mut self) -> PResult<Vec<Decl>> {
        let mut decls = Vec::new();
        while self.p().t != T::Eof {
            let at = self.i;
            // `doc List`: a page for a namespace, made only of the `///` lines above it.
            if self.is_kw("doc") && self.peek(1).t == T::Ident {
                self.next();
                let page = DocTarget::Page { name: self.dotted_name("a namespace name")? };
                self.anchors.push((at, page.clone()));
                if self.is_sym(";") {
                    self.next();
                }
                self.stands(page, at);
                continue;
            }
            if self.is_kw("use") && self.peek(1).t == T::Ident && !KEYWORDS.contains(&self.peek(1).v.as_str()) {
                if !decls.is_empty() {
                    let t = self.p().clone();
                    return self.fail(
                        &t,
                        "imports go at the top of the file",
                        DiagParts::default().id("S0911").label("after a definition").help(vec![Help::msg("move this `use` line above the first definition")]),
                    );
                }
                self.use_decl()?;
                continue;
            }
            self.members.clear();
            // `#[db.unique(.number)]` above a table: what its rows keep.
            let above = self.i;
            let rules = self.attributes_above()?;
            let below = self.i;
            // `pub fn ...`: a library exports it. Kept beside the code, never in its hash.
            let public = self.is_kw("pub") && (self.peek(1).t == T::Ident || self.is_sym_at("#[", 1));
            let pub_tok = self.p().clone();
            if public {
                self.next();
                if self.is_kw("test") {
                    return self.fail(
                        &pub_tok,
                        "a test cannot be `pub`",
                        DiagParts::default().id("S0105").label("tests are never exported").help(vec![Help::msg("remove `pub`")]),
                    );
                }
            }
            if above < below && !self.at_table() && !self.is_sym("#[") {
                return self.no_attribute(above);
            }
            let mut d = self.decl()?;
            if let Decl::Table { rules: of_table, .. } = &mut d {
                *of_table = rules;
            }
            let name = d.name().to_string();
            if public {
                if matches!(d, Decl::Impl { named: false, .. }) {
                    return self.fail(
                        &pub_tok,
                        "an impl without a name cannot be `pub`",
                        DiagParts::default()
                            .id("S0105")
                            .label("always exported with its library")
                            .help(vec![Help::msg("remove `pub`: every codebase that pins the library gets the impl")]),
                    );
                }
                self.public.push(name.clone());
            }
            // A doc comment stands above the attributes, or between them and the definition.
            self.anchors.extend([at, below].map(|i| (i, DocTarget::Def { name: name.clone() })));
            for (i, m) in std::mem::take(&mut self.members) {
                self.anchors.push((i, DocTarget::Member { name: name.clone(), member: m }));
            }
            self.stands(DocTarget::Def { name }, at);
            decls.push(d);
        }
        Ok(decls)
    }

    /// What was read last is `what`, from the token `first` on.
    fn stands(&mut self, what: DocTarget, first: usize) {
        let span = Span::new(self.toks[first].pos, self.last_end());
        self.places.push((what, span));
    }

    /// The `//` in definitions that were probably to divide: the comment has a number or a name of
    /// the definition in it, and nothing that isn't known there.
    fn divided(&self) -> Vec<(String, Pos)> {
        let mut found = vec![];
        for (what, span) in &self.places {
            let (DocTarget::Def { name }, Some(end)) = (what, span.end) else { continue };
            let from = self.divisors.partition_point(|c| c.pos < span.start);
            let inside = &self.divisors[from..self.divisors.partition_point(|c| c.pos < end)];
            if inside.is_empty() {
                continue;
            }
            let toks = &self.toks[self.toks.partition_point(|t| t.pos < span.start)..];
            let names = toks.iter().take_while(|t| t.pos < end).filter(|t| t.t == T::Ident).map(|t| t.v.as_str()).collect();
            found.extend(inside.iter().filter(|c| foreign::is_made_of(&c.text, &names)).map(|c| (name.clone(), c.pos)));
        }
        found
    }

    /// `use ui.{page, notice as note}`, `use std.List`, `use ui.button as uiButton`.
    fn use_decl(&mut self) -> PResult<()> {
        let kw = self.next();
        let base = self.dotted_name("a name to import")?;
        if self.is_sym("/") {
            let library = self.toks.get(self.i + 1).filter(|t| t.t == T::Ident).map_or("name", |t| &t.v);
            let help = Help::msg(format!("`shadow lib add {base}/{library}` adds it, and `{library}.` in front of its names is all that the code needs"));
            return self.fail(&kw, "a library is not imported in the code", DiagParts::default().id("S0911").label("leave this line out").help(vec![help]));
        }
        if self.is_sym(".") && self.is_sym_at("{", 1) {
            self.next();
            self.next();
            let mut any = false;
            while !self.is_sym("}") {
                let pos = self.p().pos;
                let n = self.dotted_name("a name to import")?;
                let short = self.import_as(&n)?;
                self.imports.push(Import { short, full: format!("{base}.{n}"), pos });
                any = true;
                if !self.is_sym(",") {
                    break;
                }
                self.next();
            }
            self.expect_sym("}", Some("to close the list of imported names"))?;
            if !any {
                return self.fail(
                    &kw,
                    "this `use` line imports nothing",
                    DiagParts::default().id("S0911").label("empty list").help(vec![Help::msg("list the names to import, as in `use ui.{page, notice}`")]),
                );
            }
        } else {
            let explicit = self.is_kw("as");
            let short = self.import_as(&base)?;
            if base == "std" && !explicit {
                if self.is_sym(".") && self.is_sym_at("*", 1) {
                    self.i += 2;
                }
                if self.is_sym(";") {
                    self.next();
                }
                return Err(foreign::all_of_std(Span::new(kw.pos, self.last_end())));
            }
            if !base.contains('.') && !explicit {
                return self.fail(
                    &kw,
                    format!("`use {base}` imports nothing: its names are already written `{base}.name`"),
                    DiagParts::default()
                        .id("S0911")
                        .label("nothing to import")
                        .help(vec![Help::msg(format!("import names from it, as in `use {base}.{{name}}`, or a part of it, as in `use {base}.Part`"))]),
                );
            }
            self.imports.push(Import { short, full: base, pos: kw.pos });
        }
        if self.is_sym(";") {
            self.next();
        }
        Ok(())
    }

    /// The short name an import is written as: `as x` when present, else the name's last segment.
    fn import_as(&mut self, full: &str) -> PResult<String> {
        if self.is_kw("as") {
            self.next();
            return self.ident("the name to import it as");
        }
        Ok(full.rsplit('.').next().unwrap_or(full).to_string())
    }

    /// The `///` blocks, each attached to the declaration, member or page right below it.
    /// Call after [`Parser::program`].
    pub fn docs(&self) -> PResult<Vec<SourceDoc>> {
        let mut out: Vec<SourceDoc> = Vec::new();
        let mut k = 0;
        while k < self.doc_lines.len() {
            // A block is consecutive `///` lines with no token between them.
            let first = &self.doc_lines[k];
            let mut lines = vec![first.text.clone()];
            let mut last = first.pos;
            let mut j = k + 1;
            while j < self.doc_lines.len() && self.doc_lines[j].pos.line == last.line + 1 && !self.token_between(last, self.doc_lines[j].pos) {
                last = self.doc_lines[j].pos;
                lines.push(self.doc_lines[j].text.clone());
                j += 1;
            }
            let mut next = self.first_after(last).min(self.toks.len() - 1);
            // A variant's doc sits above its `|`.
            if self.toks[next].is_sym("|") {
                next += 1;
            }
            let target = self.anchors.iter().find(|(i, _)| *i == next).map(|(_, t)| t.clone());
            let Some(target) = target else {
                let end = Pos::new(last.line, last.col + 3);
                return Err(perr(
                    "this doc comment documents nothing",
                    first.pos,
                    DiagParts::default()
                        .id("S1001")
                        .span(Span::new(first.pos, end))
                        .label("`///` must sit right above a declaration, a field, a variant, a function's parameter or `doc Name`")
                        .help(vec![Help::msg("use `//` for a note that is not documentation")]),
                ));
            };
            let text = lines.join("\n");
            match out.last_mut() {
                Some(prev) if prev.target == target => {
                    prev.text.push_str("\n\n");
                    prev.text.push_str(&text);
                }
                _ => out.push(SourceDoc { target, text, pos: first.pos }),
            }
            k = j;
        }
        Ok(out)
    }

    /// The index of the first token that starts after `a` (tokens are in source order).
    fn first_after(&self, a: Pos) -> usize {
        self.toks.partition_point(|t| (t.pos.line, t.pos.col) <= (a.line, a.col))
    }

    fn token_between(&self, a: Pos, b: Pos) -> bool {
        self.toks.get(self.first_after(a)).is_some_and(|t| (t.pos.line, t.pos.col) < (b.line, b.col))
    }

    /// The attributes above a definition, or before a constructor, if there are some.
    fn attributes_above(&mut self) -> PResult<Vec<SExpr>> {
        if self.is_sym("#[") { self.attributes() } else { Ok(vec![]) }
    }

    /// `table` is a keyword only at the start of a definition.
    fn at_table(&self) -> bool {
        self.is_kw("table") && self.peek(1).t == T::Ident
    }

    /// The attributes from token `at` up to here stand above something that has none.
    fn no_attribute<X>(&self, at: usize) -> PResult<X> {
        if self.toks[at + 1].is_ident("derive") {
            return Err(foreign::derived(&self.toks[at..=self.i]));
        }
        let field = Help::msg("as in `type Product = { #[was(\"sku\")] code: Text }`");
        let table = Help::msg("or `#[..] table invoices: Table<Int, Invoice>`, with a rule that the rows of the table keep");
        self.fail(
            &self.toks[at],
            "an attribute stands before a field or a constructor of a type, or above a table",
            DiagParts::default().id("S0328").label("above another definition it says nothing").help(vec![field, table]),
        )
    }

    /// Whether a definition or a `use` line begins here, and no statement.
    fn starts_definition(&self) -> bool {
        self.starts_definition_at(self.i)
    }

    fn starts_definition_at(&self, i: usize) -> bool {
        const FIRST: [&str; 14] = ["fn", "type", "test", "trait", "impl", "table", "effect", "use", "pub", "doc", "origin", "asset", "signal", "opaque"];
        let at = |i: usize| &self.toks[i.min(self.toks.len() - 1)];
        let (t, next) = (at(i), at(i + 1));
        t.is_sym("#[") || FIRST.iter().any(|w| t.is_ident(w)) && (next.t == T::Ident || t.is_ident("impl") && next.is_sym("<"))
    }

    /// Where `name` stands as a type from here to the end of the definition that is being read.
    fn used_as_a_type(&self, name: &str) -> Vec<Span> {
        let mut depth = 0;
        let mut out = vec![];
        for i in self.i..self.toks.len() {
            let t = &self.toks[i];
            depth += foreign::opens(t) as i32 - foreign::closes(t) as i32;
            if depth == 0 && self.starts_definition_at(i) {
                break;
            }
            let part = self.toks[i - 1].is_sym(".") || self.toks.get(i + 1).is_some_and(|t| t.is_sym("."));
            if t.is_ident(name) && !part {
                out.push(t.span());
            }
        }
        out
    }

    fn decl(&mut self) -> PResult<Decl> {
        self.words.clear();
        let t = self.p().clone();
        if t.is_sym("#[") {
            let above = Help::msg("as in `#[..] pub table invoices: Table<Int, Invoice>`");
            return self.fail(
                &t,
                "the attributes of a table stand above its `pub`",
                DiagParts::default().id("S0328").label("move this in front of `pub`").help(vec![above]),
            );
        }
        if t.t == T::Ident && foreign::word(&t.v).is_some() {
            let hint = foreign::at_the_top(&t.v).or(foreign::word(&t.v)).unwrap_or_default();
            return Err(foreign::not_a_keyword(&self.toks, self.i, hint));
        }
        if self.is_kw("fn") {
            self.next();
            let name = self.dotted_name("a function name")?;
            let tparams = self.tparams_opt()?;
            self.expect_sym("(", Some("after the function name"))?;
            let params = self.params()?;
            // A function's parameters are its members for docs: `///` above `name: Type`.
            let starts = std::mem::take(&mut self.param_starts);
            self.members.extend(starts);
            if self.is_sym("{") {
                let after = self.p().clone();
                return self.fail(
                    &after,
                    "missing return type",
                    DiagParts::default()
                        .id("S0105")
                        .label("expected `:` and a return type before the body")
                        .note("top-level functions declare their full signature, as in `fn name(x: Int): Text { ... }`")
                        .help(vec![Help::fix(
                            "add the return type; `Unit` if it returns nothing useful",
                            vec![Edit { span: Span::at(self.last_end()), text: ": Unit".into() }],
                            Applicability::Maybe,
                        )]),
                );
            }
            self.expect_sym(":", Some("before the return type"))?;
            let ret = self.ty()?;
            let eff_start = self.p().pos;
            let has_effects = self.is_sym("/");
            let effects = self.effects_opt()?;
            let eff_span = has_effects.then(|| Span::new(eff_start, self.last_end()));
            let body = self.block()?;
            return Ok(Decl::Fn { name, params, ret, effects, body, pos: t.pos, eff_span, tparams: (!tparams.is_empty()).then_some(tparams) });
        }
        if self.is_kw("test") {
            self.next();
            let name = self.dotted_name("a test name")?;
            let body = self.block()?;
            return Ok(Decl::Test { name, body, pos: t.pos });
        }
        // `origin stripe = "https://api.stripe.com"`: where Http.read and Http.send may connect.
        // The name may be dotted, like every other definition's: `origin hub.site = "http://.."`.
        let mut at = 2;
        while self.peek(1).t == T::Ident && self.is_sym_at(".", at) && self.peek(at + 1).t == T::Ident {
            at += 2;
        }
        if self.is_kw("origin") && self.peek(1).t == T::Ident && self.is_sym_at("=", at) {
            self.next();
            let name = self.dotted_name("an origin name")?;
            self.expect_sym("=", Some("after the origin name"))?;
            let u = self.p().clone();
            if u.t != T::Text {
                return self.fail(
                    &u,
                    "an origin is a URL in quotes",
                    DiagParts::default().id("S0105").label("write `origin api = \"https://api.example.com\"`"),
                );
            }
            self.next();
            return Ok(Decl::Type {
                name,
                params: None,
                record: None,
                variants: None,
                variants_at: vec![],
                opaque: None,
                origin: Some(u.v),
                asset: None,
                signal: None,
                attributes: vec![],
                pos: t.pos,
            });
        }
        // `asset logo = "ui/logo.png"`: a file kept in the code store by its hash.
        if self.is_kw("asset") && self.peek(1).t == T::Ident && self.is_sym_at("=", at) {
            self.next();
            let name = self.dotted_name("an asset name")?;
            self.expect_sym("=", Some("after the asset name"))?;
            let u = self.p().clone();
            if u.t != T::Text {
                return self.fail(&u, "an asset is a file path in quotes", DiagParts::default().id("S0105").label("write `asset logo = \"ui/logo.png\"`"));
            }
            self.next();
            return Ok(Decl::Type {
                name,
                params: None,
                record: None,
                variants: None,
                variants_at: vec![],
                opaque: None,
                origin: None,
                asset: Some(u.v),
                signal: None,
                attributes: vec![],
                pos: t.pos,
            });
        }
        // `signal approved: Bool`: what a workflow can wait for, and what is sent with it.
        if self.is_kw("signal") && self.peek(1).t == T::Ident {
            self.next();
            let name = self.dotted_name("a signal name")?;
            if !self.is_sym(":") {
                let help = Help::msg(format!("write the type of what is sent with it: `signal {name}: Bool`"));
                return self.fail(
                    &self.p().clone(),
                    "a signal needs a type",
                    DiagParts::default().id("S0100").label("expected `:` and a type").help(vec![help]),
                );
            }
            self.next();
            let signal = Some(self.ty()?);
            return Ok(Decl::Type {
                name,
                params: None,
                record: None,
                variants: None,
                variants_at: vec![],
                opaque: None,
                origin: None,
                asset: None,
                signal,
                attributes: vec![],
                pos: t.pos,
            });
        }
        let opaque = self.is_kw("opaque") && self.peek(1).is_ident("type");
        if opaque {
            self.next();
        }
        if self.is_kw("type") {
            self.next();
            let name = self.dotted_name("a type name")?;
            let tps = self.tparams_opt()?;
            for tp in &tps {
                if !tp.bounds.is_empty() {
                    let at = self.p().clone();
                    return self.fail(
                        &at,
                        "type parameters of a type declaration take no bounds",
                        DiagParts::default().id("S0105").label(format!("remove `: {}`", tp.bounds.join(" + "))),
                    );
                }
            }
            let params = (!tps.is_empty()).then(|| tps.iter().map(|tp| tp.name.clone()).collect());
            self.expect_sym("=", Some("after the type name"))?;
            if self.is_sym("{") {
                self.next();
                let mut fields = Vec::new();
                let mut attributes = Vec::new();
                while !self.is_sym("}") {
                    let start = self.i;
                    let values = self.attributes()?;
                    let at = self.i;
                    let f = self.field_name()?;
                    // A doc comment stands above the field, or between it and its attributes.
                    if start != at {
                        self.members.push((start, f.clone()));
                    }
                    attributes.extend(values.into_iter().map(|value| SAttribute { field: f.clone(), value }));
                    self.members.push((at, f.clone()));
                    self.expect_sym(":", Some(&format!("after the field name `{f}`")))?;
                    fields.push((f, self.ty()?));
                    if !self.is_sym("}") {
                        self.expect_sym(",", Some("between fields"))?;
                    }
                }
                self.expect_sym("}", None)?;
                let opaque = self.friends(opaque)?;
                return Ok(Decl::Type {
                    name,
                    params,
                    record: Some(fields),
                    variants: None,
                    variants_at: vec![],
                    opaque,
                    origin: None,
                    asset: None,
                    signal: None,
                    attributes,
                    pos: t.pos,
                });
            }
            let (mut variants, mut variants_at, mut attributes) = (Vec::new(), Vec::new(), Vec::new());
            if self.is_sym("|") {
                self.next();
            }
            loop {
                let start = self.i;
                let values = self.attributes_above()?;
                let at = self.i;
                let c = self.ident("a constructor name")?;
                if start != at {
                    self.members.push((start, c.clone()));
                }
                self.members.push((at, c.clone()));
                attributes.extend(values.into_iter().map(|value| SAttribute { field: c.clone(), value }));
                let mut args = Vec::new();
                let first = self.toks[self.i - 1].pos;
                if self.is_sym("(") {
                    self.next();
                    while !self.is_sym(")") {
                        args.push(self.ty()?);
                        if !self.is_sym(")") {
                            self.expect_sym(",", Some("between constructor fields"))?;
                        }
                    }
                    self.expect_sym(")", None)?;
                }
                variants_at.push(Span::new(first, self.last_end()));
                variants.push((c, args));
                if self.is_sym("|") {
                    self.next();
                } else {
                    break;
                }
            }
            let opaque = self.friends(opaque)?;
            return Ok(Decl::Type {
                name,
                params,
                record: None,
                variants: Some(variants),
                variants_at,
                opaque,
                origin: None,
                asset: None,
                signal: None,
                attributes,
                pos: t.pos,
            });
        }
        if self.is_kw("effect") && self.peek(1).t == T::Ident {
            self.next();
            let name = self.dotted_name("an effect name")?;
            let tps = self.tparams_opt()?;
            if tps.iter().any(|p| !p.bounds.is_empty()) {
                let at = self.p().clone();
                return self.fail(&at, "an effect's type parameters take no bounds", DiagParts::default().id("S0105").label("remove the bound"));
            }
            self.expect_sym("{", Some("after the effect name"))?;
            let mut methods = Vec::new();
            while !self.is_sym("}") {
                let mpos = self.p().pos;
                let at = self.i;
                self.expect_kw("fn")?;
                let mname = self.ident("an operation name")?;
                self.members.push((at, mname.clone()));
                self.expect_sym("(", Some("after the operation name"))?;
                let params = self.params()?;
                self.expect_sym(":", Some("before the return type"))?;
                let ret = self.ty()?;
                if self.is_sym("/") {
                    let at = self.p().clone();
                    return self.fail(
                        &at,
                        "an operation's effect is the effect it belongs to",
                        DiagParts::default()
                            .id("S0105")
                            .label("no `/ {..}` here")
                            .note("the handler decides what an operation does, including which effects that needs"),
                    );
                }
                methods.push(TraitMethodDecl { name: mname, params, ret, effects: vec![], pos: mpos, body: None });
                if self.is_sym(";") || self.is_sym(",") {
                    self.next();
                }
            }
            self.expect_sym("}", None)?;
            return Ok(Decl::Trait { name, param: String::new(), methods, pos: t.pos, effect: true, params: Some(tps.into_iter().map(|p| p.name).collect()) });
        }
        if self.is_kw("trait") && self.peek(1).t == T::Ident {
            self.next();
            let name = self.dotted_name("a trait name")?;
            let tps = self.tparams_opt()?;
            if tps.len() != 1 || !tps[0].bounds.is_empty() {
                let at = self.p().clone();
                return self.fail(
                    &at,
                    "a trait takes exactly one type parameter, the type that implements it",
                    DiagParts::default()
                        .id("S0105")
                        .label("expected `<a>`")
                        .help(vec![Help::msg(format!("write `trait {name}<a> {{ fn method(x: a): Text }}`"))]),
                );
            }
            self.expect_sym("{", Some("after the trait name"))?;
            let mut methods = Vec::new();
            while !self.is_sym("}") {
                let mpos = self.p().pos;
                let at = self.i;
                self.expect_kw("fn")?;
                let mname = self.ident("a method name")?;
                self.members.push((at, mname.clone()));
                self.expect_sym("(", Some("after the method name"))?;
                let params = self.params()?;
                self.expect_sym(":", Some("before the return type"))?;
                let ret = self.ty()?;
                let effects = self.effects_opt()?;
                methods.push(TraitMethodDecl { name: mname, params, ret, effects, pos: mpos, body: None });
                if self.is_sym(";") || self.is_sym(",") {
                    self.next();
                }
            }
            self.expect_sym("}", None)?;
            return Ok(Decl::Trait { name, param: tps[0].name.clone(), methods, pos: t.pos, effect: false, params: None });
        }
        if self.is_kw("impl") && (self.peek(1).t == T::Ident || self.peek(1).is_sym("<")) {
            self.next();
            let tparams = self.tparams_opt()?;
            let mut given: Option<String> = None;
            let mut trait_at = self.p().pos;
            let mut tr = self.dotted_name("a trait name")?;
            if self.is_sym(":") {
                self.next();
                given = Some(tr);
                trait_at = self.p().pos;
                tr = self.dotted_name("a trait name")?;
            }
            self.expect_sym("<", Some("after the trait name"))?;
            let head = self.ty()?;
            self.expect_sym(">", Some("after the type"))?;
            self.expect_sym("{", Some("before the methods"))?;
            let mut methods = Vec::new();
            while !self.is_sym("}") {
                let mpos = self.p().pos;
                self.expect_kw("fn")?;
                let mname = self.ident("a method name")?;
                self.expect_sym("(", Some("after the method name"))?;
                let params = self.params()?;
                self.expect_sym(":", Some("before the return type"))?;
                let ret = self.ty()?;
                let effects = self.effects_opt()?;
                let body = self.block()?;
                methods.push(TraitMethodDecl { name: mname, params, ret, effects, pos: mpos, body: Some(body) });
            }
            self.expect_sym("}", None)?;
            let head_name = match &head {
                SType::Name { name, .. } => name.clone(),
                SType::Fn { .. } | SType::Effects { .. } => "fn".into(),
            };
            let named = given.is_some();
            return Ok(Decl::Impl {
                name: given.unwrap_or_else(|| format!("{tr}.{head_name}")),
                named,
                trait_: tr,
                trait_at,
                head,
                tparams: (!tparams.is_empty()).then_some(tparams),
                methods,
                pos: t.pos,
            });
        }
        if self.at_table() {
            self.next();
            let name = self.dotted_name("a table name")?;
            self.expect_sym(":", Some("after the table name, as in `table links: Table<Text, Link>`"))?;
            let ty = self.ty()?;
            let mut from = Vec::new();
            if self.is_sym("{") {
                self.next();
                while !self.is_sym("}") {
                    let at = self.p().clone();
                    if !self.is_kw("from") {
                        return self.fail(
                            &at,
                            format!("expected `from` in a table's migration block, found {}", describe(&at)),
                            DiagParts::default().label("write `from OldRow up oldToNew down newToOld`"),
                        );
                    }
                    self.next();
                    let fty = self.ty()?;
                    if !self.is_kw("up") {
                        let p = self.p().clone();
                        return self.fail(&p, "expected `up` and the migration function", DiagParts::default().label("write `up oldToNew`"));
                    }
                    self.next();
                    let up = self.dotted_name("the up migration function")?;
                    let mut down = None;
                    if self.is_kw("down") {
                        self.next();
                        down = Some(self.dotted_name("the down migration function")?);
                    }
                    from.push(TableFrom { ty: fty, up, down, pos: at.pos });
                    if self.is_sym(",") || self.is_sym(";") {
                        self.next();
                    }
                }
                self.expect_sym("}", None)?;
            }
            return Ok(Decl::Table { name, ty, from, rules: vec![], pos: t.pos });
        }
        if self.is_kw("let") {
            return self.fail(
                &t,
                "`let` is only allowed inside a block",
                DiagParts::default()
                    .id("S0106")
                    .label("top-level definitions are `fn`, `type` or `test`")
                    .help(vec![Help::msg("make it a function with no parameters: `fn name(): Int { 42 }`")]),
            );
        }
        self.fail(
            &t,
            format!("expected `fn`, `type`, `table`, `test`, `trait` or `impl`, found {}", describe(&t)),
            DiagParts::default().id("S0106").label("expected a definition"),
        )
    }

    /// `opaque type T = ... for a, b`: who may see inside.
    fn friends(&mut self, opaque: bool) -> PResult<Option<Vec<String>>> {
        if !opaque {
            return Ok(None);
        }
        let mut out = Vec::new();
        if self.is_kw("for") {
            self.next();
            loop {
                out.push(self.dotted_name("a definition name")?);
                if self.is_sym(",") {
                    self.next();
                } else {
                    break;
                }
            }
        }
        Ok(Some(out))
    }

    /// `<a, b: Show + Eq, e>` after a function or type name.
    fn tparams_opt(&mut self) -> PResult<Vec<STParam>> {
        if !self.is_sym("<") {
            return Ok(vec![]);
        }
        self.next();
        let mut out = Vec::new();
        while !self.is_sym(">") {
            let pos = self.p().pos;
            let name = self.ident("a type parameter name")?;
            if !name.starts_with(|c: char| c.is_ascii_lowercase()) {
                let t = self.toks[self.i - 1].clone();
                let fixed = lower_first(name.trim_start_matches('_'));
                // A value can be called `_x` too.
                let (label, used) = match name.starts_with('_') {
                    true => ("only the name of a value that isn't used starts with `_`", vec![]),
                    false => ("capitalized names are types", self.used_as_a_type(&name)),
                };
                let say = if used.is_empty() { format!("write `{fixed}`") } else { format!("write `{fixed}`, here and where it is used") };
                let edits = [t.span()].into_iter().chain(used).map(|span| Edit { span, text: fixed.clone() }).collect();
                return self.fail(
                    &t,
                    format!("type parameter `{name}` must start with a lowercase letter"),
                    DiagParts::default()
                        .id("S0105")
                        .label(label)
                        .note("type parameters are lowercase, as in `fn first<a>(xs: List<a>): Option<a>`")
                        .help(vec![Help::fix(say, edits, Applicability::Maybe)]),
                );
            }
            let (mut bounds, mut bounds_at) = (vec![], vec![]);
            if self.is_sym(":") {
                self.next();
                loop {
                    bounds_at.push(self.p().pos);
                    bounds.push(self.dotted_name("a trait name")?);
                    if self.is_sym("+") {
                        self.next();
                    } else {
                        break;
                    }
                }
            }
            out.push(STParam { name, bounds, bounds_at, pos });
            if !self.is_sym(">") {
                self.expect_sym(",", Some("between type parameters"))?;
            }
        }
        self.expect_sym(">", None)?;
        Ok(out)
    }

    fn params(&mut self) -> PResult<Vec<SParam>> {
        self.param_list(false)
    }

    /// A lambda's parameters may leave out their types: `fn(x, y) => x + y`.
    fn param_list(&mut self, lambda: bool) -> PResult<Vec<SParam>> {
        let mut ps = Vec::new();
        self.param_starts.clear();
        while !self.is_sym(")") {
            let ppos = self.p().pos;
            if !lambda {
                self.param_starts.push((self.i, self.p().v.clone()));
            }
            let at = self.p().clone();
            let name = if self.is_sym("_") {
                if !lambda {
                    return self.fail(
                        &at,
                        "a function's parameter needs a name",
                        DiagParts::default()
                            .id("S0105")
                            .label("only a lambda's can be `_`")
                            .help(vec![Help::msg("a name that starts with `_` may stay unused, as in `_n: Int`")]),
                    );
                }
                self.next();
                at.v.clone()
            } else {
                self.local("a parameter name")?
            };
            if lambda && name != "_" && ps.iter().any(|p: &SParam| p.name == name) {
                return self.given_twice(&at, "give one of them another name, or write `_` for one that isn't used");
            }
            if lambda && (self.is_sym(",") || self.is_sym(")")) {
                let ty = SType::Name { name: "_".into(), args: vec![], pos: ppos, end: None, label: None };
                ps.push(SParam { name, inferred: true, ty, pos: Some(ppos) });
                if !self.is_sym(")") {
                    self.expect_sym(",", Some("between parameters"))?;
                }
                continue;
            }
            if self.is_sym(",") || self.is_sym(")") || self.p().t == T::Ident {
                let at = self.p().clone();
                let start = self.toks[self.i - 1].pos;
                return self.fail(
                    &at,
                    format!("parameter `{name}` needs a type"),
                    DiagParts::default()
                        .id("S0105")
                        .span(Span::new(start, self.last_end()))
                        .label("missing `: Type`")
                        .help(vec![Help::msg(format!("write it as `{name}: Type`, for example `{name}: Int`"))]),
                );
            }
            self.expect_sym(":", Some(&format!("after the parameter name `{name}`")))?;
            let ty = self.ty()?;
            ps.push(SParam { name, inferred: false, ty, pos: Some(ppos) });
            if !self.is_sym(")") {
                self.expect_sym(",", Some("between parameters"))?;
            }
        }
        self.expect_sym(")", None)?;
        Ok(ps)
    }

    fn effects_opt(&mut self) -> PResult<Vec<SEffect>> {
        if !self.is_sym("/") {
            return Ok(vec![]);
        }
        self.next();
        if self.p().t == T::Ident && !self.is_sym("{") {
            let t = self.p().clone();
            return self.fail(
                &t,
                "effects are written in braces",
                DiagParts::default().id("S0105").label("expected `{`").help(vec![Help::fix(
                    format!("write `/ {{{}}}`", t.v),
                    vec![Edit { span: t.span(), text: format!("{{{}}}", t.v) }],
                    Applicability::Machine,
                )]),
            );
        }
        self.effect_set(Some("after `/`"))
    }

    /// `{Db, Fail<Text>, e}`.
    fn effect_set(&mut self, where_: Option<&str>) -> PResult<Vec<SEffect>> {
        self.expect_sym("{", where_)?;
        let mut es = Vec::new();
        while !self.is_sym("}") {
            let start = self.p().pos;
            let mut text = self.dotted_name("an effect name")?;
            let name_at = Span::new(start, self.last_end());
            let mut args = Vec::new();
            if let Some(all) = self.all_tables() {
                text.push_str(&format!("<{all}>"));
            } else if self.is_sym("<") && self.peek(1).t == T::Text && self.is_sym_at(">", 2) {
                // `Http<"https://api.stripe.com">`: an origin written out.
                self.next();
                let v = self.next().v;
                text.push_str(&format!("<{}>", serde_json::to_string(&v).unwrap()));
                self.next();
            } else if self.is_sym("<") {
                self.next();
                while !self.is_sym(">") {
                    let t = self.type_arg()?;
                    no_label(&t, NoLabel::Effect)?;
                    args.push(t);
                    if !self.is_sym(">") {
                        self.expect_sym(",", Some("between type arguments"))?;
                    }
                }
                self.expect_sym(">", None)?;
                let a: Vec<String> = args.iter().map(s_type_text).collect();
                text.push_str(&format!("<{}>", a.join(", ")));
            }
            es.push(SEffect { text, args, at: Span::new(start, self.last_end()), name_at });
            if !self.is_sym("}") {
                self.expect_sym(",", Some("between effects"))?;
            }
        }
        self.expect_sym("}", None)?;
        Ok(es)
    }

    /// `<accounts.*>` after `Db`: every table of a library, as `accounts.*`.
    fn all_tables(&mut self) -> Option<String> {
        if !self.is_sym("<") || self.peek(1).t != T::Ident {
            return None;
        }
        let mut n = 1;
        let mut lib = self.peek(1).v.clone();
        while self.is_sym_at(".", n + 1) && self.peek(n + 2).t == T::Ident {
            lib.push('.');
            lib.push_str(&self.peek(n + 2).v);
            n += 2;
        }
        if !(self.is_sym_at(".", n + 1) && self.is_sym_at("*", n + 2) && self.is_sym_at(">", n + 3)) {
            return None;
        }
        for _ in 0..n + 4 {
            self.next();
        }
        Some(format!("{lib}.*"))
    }

    /// A type's argument: a type, or a set of effects (`Setup<{Db, e}>`).
    fn type_arg(&mut self) -> PResult<SType> {
        // `{ name: Text }` is a record without a name, which `ty` has words for.
        let record = self.peek(1).t == T::Ident && (self.is_sym_at(":", 2) || self.is_sym_at("?", 2));
        if !self.is_sym("{") || record {
            return self.ty();
        }
        let pos = self.p().pos;
        let effects = self.inside(|p| p.effect_set(None))?;
        Ok(SType::Effects { effects, pos, end: Some(self.last_end()) })
    }

    pub fn ty(&mut self) -> PResult<SType> {
        self.reading(What::Type, Self::ty_inner)
    }

    fn ty_inner(&mut self) -> PResult<SType> {
        let pos = self.p().pos;
        if self.is_kw("fn") {
            self.next();
            self.expect_sym("(", None)?;
            let mut params = Vec::new();
            while !self.is_sym(")") {
                params.push(self.ty()?);
                if !self.is_sym(")") {
                    self.expect_sym(",", None)?;
                }
            }
            self.expect_sym(")", None)?;
            self.expect_sym("->", Some("in a function type"))?;
            let ret = self.ty()?;
            let effects = self.effects_opt()?;
            return Ok(SType::Fn { params, ret: Box::new(ret), effects, pos, end: Some(self.last_end()) });
        }
        let name = self.dotted_name("a type")?;
        let mut args = Vec::new();
        if self.is_sym("<") {
            self.next();
            while !self.is_sym(">") {
                args.push(self.type_arg()?);
                if !self.is_sym(">") {
                    self.expect_sym(",", None)?;
                }
            }
            self.expect_sym(">", None)?;
        }
        // `Text @Personal`: a sensitivity label.
        if self.is_sym("@") {
            self.next();
            let lt = self.p().clone();
            let label = self.ident("a label")?;
            if self.is_sym("(") || label == "was" {
                return self.fail(
                    &lt,
                    format!("`{label}` is not a label"),
                    DiagParts::default()
                        .id("S0328")
                        .label("labels are `@Public`, `@Personal` and `@Secret`")
                        .note(LABEL_OR_ATTRIBUTE)
                        .help(vec![Help::msg("an attribute stands before the field: `#[was(\"sku\")] code: Text`")]),
                );
            }
            if !["Public", "Personal", "Secret"].contains(&label.as_str()) {
                let l = label.to_lowercase();
                let personal = (l.starts_with('p') && (l[1..].starts_with("ii") || l[1..].starts_with("ersonal")))
                    || l.contains("pd")
                    || l.contains("private")
                    || l.contains("user");
                let secret = ["secret", "key", "token", "pass", "cred"].iter().any(|w| l.contains(w));
                let close = if personal {
                    "Personal"
                } else if secret {
                    "Secret"
                } else {
                    "Personal"
                };
                return self.fail(
                    &lt,
                    format!("unknown label `@{label}`"),
                    DiagParts::default().id("S0105").label("labels are `@Public`, `@Personal` and `@Secret`").help(vec![Help::fix(
                        format!("did you mean `@{close}`?"),
                        vec![Edit { span: lt.span(), text: close.into() }],
                        Applicability::Maybe,
                    )]),
                );
            }
            return Ok(SType::Name { name, args, pos, end: Some(self.last_end()), label: Some(label) });
        }
        Ok(SType::Name { name, args, pos, end: Some(self.last_end()), label: None })
    }

    /// `let { a, b: c } = value;` after `let`.
    fn let_fields(&mut self, lpos: Pos) -> PResult<SStmt> {
        self.next();
        let mut fields = Vec::new();
        while !self.is_sym("}") {
            let (mut at, fpos) = (self.p().clone(), self.p().pos);
            let field = self.field_name()?;
            let name = if self.is_sym(":") {
                self.next();
                at = self.p().clone();
                self.local("a binding name")?
            } else if KEYWORDS.contains(&field.as_str()) {
                return self.fail(
                    &at,
                    format!("a binding can't be called `{field}`"),
                    DiagParts::default()
                        .label("a keyword")
                        .help(vec![Help::msg(format!("give it another name: `{field}: x` takes the field `{field}` and calls it `x`"))]),
                );
            } else {
                self.declared(&field);
                field.clone()
            };
            if fields.iter().any(|(_, given, _)| *given == name) {
                return self.given_twice(&at, "give it another name, as in `{ id, name: title }`");
            }
            fields.push((field, name, fpos));
            if !self.is_sym("}") {
                self.expect_sym(",", Some("between fields"))?;
            }
        }
        self.next();
        self.expect_sym("=", Some("after the fields to take"))?;
        let value = self.expr(1)?;
        self.ends_let("after the `let` binding")?;
        Ok(SStmt::LetFields { fields, value, pos: lpos, end: Some(self.last_end()) })
    }

    /// How many tokens the constructor has that stands here, such as `Paid` or `shop.Paid`.
    fn ctor_here(&self) -> Option<usize> {
        let mut n = 0;
        while self.peek(n).t == T::Ident && self.is_sym_at(".", n + 1) {
            n += 2;
        }
        (self.peek(n).t == T::Ident && starts_upper(&self.peek(n).v)).then_some(n + 1)
    }

    /// Whether what stands after `let` can only be a pattern. `Paid` alone can be a name, too.
    fn starts_let_else(&self) -> bool {
        let t = self.p();
        let literal = matches!(t.t, T::Int | T::Text) || t.is_ident("true") || t.is_ident("false") || self.is_sym("-");
        literal || self.ctor_here().is_some_and(|n| self.is_sym_at("(", n) || n > 1 && self.is_sym_at("=", n))
    }

    /// `let Some(x) = value else { .. };` after `let`.
    fn let_else(&mut self, lpos: Pos) -> PResult<SStmt> {
        let pat = self.pattern()?;
        self.expect_sym("=", Some("after the pattern"))?;
        let value = self.expr(1)?;
        if !self.is_kw("else") {
            let at = self.p().clone();
            return self.fail(
                &at,
                format!("expected `else` after a `let` with a pattern, found {}", describe(&at)),
                DiagParts::default()
                    .id("S0100")
                    .label("a value may not match the pattern")
                    .help(vec![Help::msg("say what the block gives when it does not match, as in `let Some(u) = find(id) else { Response.notFound() };`")]),
            );
        }
        self.or_else(pat, value, lpos)
    }

    /// `let x = value` with an `else`. `named` is what stands between `let` and `=`.
    fn needless_else<R>(&self, x: &str, named: Span) -> PResult<R> {
        let help = format!("take the value out of an `Option` with `let Some({x}) = ..`, or out of a `Result` with `let Ok({x}) = ..`");
        let edits = vec![Edit { span: named, text: format!("Some({x})") }];
        self.fail(
            self.p(),
            format!("nothing is left for `else`: `{x}` takes every value"),
            DiagParts::default().label("never reached").help(vec![Help::fix(help, edits, Applicability::Maybe)]),
        )
    }

    /// `else { .. };` after `let Some(x) = value`.
    fn or_else(&mut self, pat: SPat, value: SExpr, lpos: Pos) -> PResult<SStmt> {
        self.next();
        let els = self.block()?;
        self.ends_let("after the `else` block")?;
        Ok(SStmt::LetElse { pat, value, els: Box::new(els), pos: lpos, end: Some(self.last_end()) })
    }

    pub fn block(&mut self) -> PResult<SExpr> {
        let (at, pos) = (self.i, self.p().pos);
        self.expect_sym("{", Some("to start a block"))?;
        let mut stmts = Vec::new();
        let mut result: Option<Box<SExpr>> = None;
        while !self.is_sym("}") && result.is_none() {
            match self.statement()? {
                SStmt::Expr { e, semi: None } => result = Some(Box::new(e)),
                s => stmts.push(s),
            }
        }
        self.expect_sym("}", None)?;
        let block = SExpr::new(SExprKind::Block { stmts, result }, pos).with_end(self.last_end());
        self.sized(block, at, "block")
    }

    /// The statements up to the end of the input, as in a block without its braces.
    fn statements(&mut self) -> PResult<Vec<SStmt>> {
        self.bare = true;
        let mut stmts = Vec::new();
        while self.p().t != T::Eof {
            stmts.push(self.statement()?);
        }
        Ok(stmts)
    }

    /// The `;` after a `let`.
    fn ends_let(&mut self, what: &str) -> PResult<()> {
        if self.bare && self.p().t == T::Eof { Ok(()) } else { self.expect_sym(";", Some(what)) }
    }

    /// A statement of a block. An expression without a `;` ends the block.
    fn statement(&mut self) -> PResult<SStmt> {
        if self.is_foreign() {
            return self.foreign();
        }
        if self.is_kw("let") {
            return self.let_statement();
        }
        let e = self.expr(1)?;
        if self.is_sym(";") {
            let semi = self.next().pos;
            return Ok(SStmt::Expr { e, semi: Some(semi) });
        }
        if self.is_sym("=") {
            let eq = self.p().clone();
            let single = match &e.kind {
                SExprKind::Path { parts } if parts.len() == 1 => Some(parts[0].clone()),
                _ => None,
            };
            let parts = DiagParts::default()
                .id("S0102")
                .label(match &single {
                    Some(n) => format!("`{n}` cannot be changed"),
                    None => "not an operator here".into(),
                })
                .note("compare values with `==`")
                .help(match &single {
                    Some(_) => {
                        vec![Help::fix("bind a new value instead", vec![Edit { span: Span::at(e.first()), text: "let ".into() }], Applicability::Maybe)]
                    }
                    None => vec![Help::msg(foreign::COPY)],
                });
            return self.fail(&eq, "there is no assignment; bindings are immutable", parts);
        }
        if !(self.is_sym("}") || self.bare && self.p().t == T::Eof) {
            let nt = self.p().clone();
            let end = e.end.unwrap_or(self.last_end());
            // Nothing begins with a `,`.
            let begins = nt.t != T::Sym || ["(", "[", "{", "-", "!", "<", ".", "?"].contains(&nt.v.as_str());
            let help =
                begins.then(|| Help::fix("add `;` to keep going", vec![Edit { span: Span::at(self.last_end()), text: ";".into() }], Applicability::Maybe));
            return self.fail(
                &nt,
                format!("expected `;` or `}}` after this expression, found {}", describe(&nt)),
                DiagParts::default()
                    .labels(vec![Label { span: Span::new(e.first(), end), message: "this expression ends the block unless it is followed by `;`".into() }])
                    .label("unexpected here")
                    .help(help.into_iter().collect()),
            );
        }
        Ok(SStmt::Expr { e, semi: None })
    }

    fn let_statement(&mut self) -> PResult<SStmt> {
        let lpos = self.next().pos;
        if self.is_kw("mut") {
            let m = self.p().clone();
            let after = self.peek(1).pos;
            return self.fail(
                &m,
                "bindings are immutable",
                DiagParts::default()
                    .id("S0102")
                    .label("no `mut` in Shadowlang")
                    .note("to change a value, bind a new name: `let total2 = total + 1;`")
                    .help(vec![Help::fix("remove `mut`", vec![Edit { span: Span::new(m.pos, after), text: String::new() }], Applicability::Machine)]),
            );
        }
        if self.is_sym("{") {
            return self.let_fields(lpos);
        }
        if self.starts_let_else() {
            return self.let_else(lpos);
        }
        let name_pos = self.p().pos;
        let name = if self.is_sym("_") {
            self.next();
            "_".to_string()
        } else {
            self.local("a binding name")?
        };
        let mut ty = None;
        if self.is_sym(":") {
            self.next();
            ty = Some(self.ty()?);
        }
        let named = Span::new(name_pos, self.last_end());
        self.expect_sym("=", Some(&format!("after `let {name}`")))?;
        let value = self.expr(1)?;
        if self.is_kw("else") {
            if ty.is_none() && starts_upper(&name) {
                return self.or_else(SPat::Ctor { name, args: vec![], pos: name_pos }, value, lpos);
            }
            return self.needless_else(&name, named);
        }
        self.ends_let("after the `let` binding")?;
        Ok(SStmt::Let { name, ty, value, pos: lpos, name_pos: Some(name_pos), end: Some(self.last_end()) })
    }

    pub fn expr(&mut self, min_prec: u32) -> PResult<SExpr> {
        self.reading(What::Value, |p| p.chain(min_prec))
    }

    /// Operators and what is between them, down to `min_prec`.
    fn chain(&mut self, min_prec: u32) -> PResult<SExpr> {
        let mut l = self.unary()?;
        loop {
            let t = self.p().clone();
            if t.t == T::Ident && (t.v == "and" || t.v == "or") {
                let use_ = foreign::operator(&t.v).unwrap();
                return self.fail(
                    &t,
                    format!("`{}` is not an operator", t.v),
                    DiagParts::default().id("S0102").label(format!("use `{use_}`")).help(vec![Help::fix(
                        format!("replace `{}` with `{use_}`", t.v),
                        vec![Edit { span: t.span(), text: use_.into() }],
                        Applicability::Machine,
                    )]),
                );
            }
            if t.t != T::Sym {
                break;
            }
            let Some(p) = bin_prec(&t.v) else { break };
            if p < min_prec {
                break;
            }
            let at = self.i;
            self.next();
            let r = self.expr(p + 1)?;
            if t.v == "|>"
                && !self.toks[at + 1].is_sym("(")
                && let Some(e) = foreign::pipe_into_operator(&l, &r)
            {
                return Err(e);
            }
            let start = l.whole().start;
            l = if t.v == "|>" {
                Self::pipe(l, r, t.pos, start, self.last_end())
            } else {
                SExpr::new(SExprKind::Binop { op: t.v.clone(), l: Box::new(l), r: Box::new(r) }, t.pos).with_start(start).with_end(self.last_end())
            };
            l = self.sized(l, at, "chain")?;
        }
        Ok(l)
    }

    /// The number that the next token is, or its negative.
    fn int(&mut self, negative: bool) -> PResult<i64> {
        let t = self.next();
        let (n, most) = if negative { (0i64.checked_sub_unsigned(t.num), i64::MIN) } else { (i64::try_from(t.num).ok(), i64::MAX) };
        match n {
            Some(n) => Ok(n),
            None => self.fail(
                &t,
                "this number does not fit in an Int",
                DiagParts::default()
                    .id("S0112")
                    .label(format!("an Int is at {} {most}", if negative { "least" } else { "most" }))
                    .help(vec![Help::msg("keep the digits as Text, in quotes")]),
            ),
        }
    }

    fn unary(&mut self) -> PResult<SExpr> {
        let t = self.p().clone();
        if t.t == T::Sym && (t.v == "!" || t.v == "-") {
            self.next();
            // The least Int has no positive of its own to take the negative of.
            if t.v == "-" && self.p().t == T::Int && self.p().num > i64::MAX as u64 {
                return Ok(SExpr::new(SExprKind::Int { v: self.int(true)? }, t.pos).with_end(self.last_end()));
            }
            let e = self.inside(Self::unary)?;
            return Ok(SExpr::new(SExprKind::Unop { op: t.v.clone(), e: Box::new(e) }, t.pos).with_end(self.last_end()));
        }
        if t.is_ident("not") {
            let after = self.peek(1);
            let help = match foreign::closes(after) {
                true => vec![],
                false => vec![Help::fix("replace `not` with `!`", vec![Edit { span: Span::new(t.pos, after.pos), text: "!".into() }], Applicability::Machine)],
            };
            return self.fail(&t, "`not` is not an operator", DiagParts::default().id("S0102").label("use `!`").help(help));
        }
        let p = self.primary()?;
        self.postfix(p)
    }

    fn postfix(&mut self, mut e: SExpr) -> PResult<SExpr> {
        loop {
            let at = self.i;
            if self.is_sym("(") {
                let pos = self.next().pos;
                let mut args = Vec::new();
                let mut using = Vec::new();
                while !self.is_sym(")") {
                    // `f(xs, using byPlan)`: a named impl for one of f's trait bounds.
                    if self.is_kw("using") && self.peek(1).t == T::Ident {
                        self.next();
                        let upos = self.p().pos;
                        let parts: Vec<String> = self.dotted_name("an impl name")?.split('.').map(str::to_string).collect();
                        using.push(SExpr::new(SExprKind::Path { parts }, upos).with_end(self.last_end()));
                    } else {
                        if !using.is_empty() {
                            let at = self.p().clone();
                            return self.fail(
                                &at,
                                "`using` comes after the arguments",
                                DiagParts::default().id("S0105").label("move this argument before `using`"),
                            );
                        }
                        args.push(self.expr(1)?);
                    }
                    if !self.is_sym(")") {
                        self.expect_sym(",", Some("between arguments"))?;
                    }
                }
                self.expect_sym(")", None)?;
                let start = e.whole().start;
                let using = (!using.is_empty()).then_some(using);
                e = SExpr::new(SExprKind::Call { f: Box::new(e), args, using, pipe: false }, pos).with_start(start).with_end(self.last_end());
            } else if self.is_try() {
                // `e?`: unwrap Ok/Some or return early.
                let q = self.next();
                let start = e.whole().start;
                e = SExpr::new(SExprKind::Try { e: Box::new(e) }, q.pos).with_start(start).with_end(self.last_end());
            } else if self.is_sym(".") && self.peek(1).t == T::Ident {
                let before = self.last_end();
                let pos = self.next().pos;
                let at_name = self.p().pos;
                let name = self.field_name()?;
                if let SExprKind::Path { parts } = &e.kind {
                    let mut parts = parts.clone();
                    parts.push(name);
                    let mut parts_at = std::mem::take(&mut e.parts_at);
                    if parts_at.is_empty() {
                        parts_at.push(Span::new(e.first(), before));
                    }
                    if let Some(outer) = e.outer {
                        parts_at[0].start = outer.start;
                        parts_at.last_mut().expect("a part").end = outer.end;
                    }
                    parts_at.push(Span::new(at_name, self.last_end()));
                    let start = e.outer.map(|o| o.start).or(e.start);
                    e = SExpr { start, parts_at, ..SExpr::new(SExprKind::Path { parts }, e.pos).with_end(self.last_end()) };
                } else {
                    let start = e.whole().start;
                    e = SExpr::new(SExprKind::Field { e: Box::new(e), name }, pos).with_start(start).with_end(self.last_end());
                }
            } else {
                return Ok(e);
            }
            e = self.sized(e, at, "chain")?;
        }
    }

    /// Whether the `?` here belongs to the expression before it. One that touches the name after it
    /// is a hole, `?rest`.
    fn is_try(&self) -> bool {
        let (q, name) = (self.p(), self.peek(1));
        let hole = name.t == T::Ident && name.pos == q.end && !matches!(name.v.as_str(), "else" | "with");
        self.is_sym("?") && !hole
    }

    /// `x |> f(a, b)` is the call `f(x, a, b)`, and `x |> f` is `f(x)`: the value on the left
    /// goes in as the first argument. The call is marked, so it prints back as a pipe.
    fn pipe(l: SExpr, r: SExpr, pos: Pos, start: Pos, end: Pos) -> SExpr {
        let kind = match r.kind {
            // `x |> f(a)?` is `f(x, a)?`.
            SExprKind::Try { e } => {
                let (rp, rend) = (e.pos, e.end.unwrap_or(end));
                SExprKind::Try { e: Box::new(Self::pipe(l, *e, rp, start, rend)) }
            }
            SExprKind::Call { f, mut args, using, .. } => {
                args.insert(0, l);
                SExprKind::Call { f, args, using, pipe: true }
            }
            other => SExprKind::Call { f: Box::new(SExpr { kind: other, ..r }), args: vec![l], using: None, pipe: true },
        };
        SExpr::new(kind, pos).with_start(start).with_end(end)
    }

    /// `"Hi ${name}, ${n} left"` is `"Hi " ++ Text.of(name) ++ ", " ++ Text.of(n) ++ " left"`:
    /// the `++` chain written by hand, with each part through Text.of (the ToText trait). Empty
    /// text between parts is left out, so the printer can write the same chain back as the text.
    fn interpolation(&mut self) -> PResult<SExpr> {
        let at = self.i;
        let first = self.next();
        let mut parts: Vec<SExpr> = Vec::new();
        if !first.v.is_empty() {
            parts.push(SExpr::new(SExprKind::Text { v: first.v.clone(), raw: false }, first.pos).with_end(first.end));
        }
        loop {
            let e = self.expr(1)?;
            let (at, end) = (e.first(), self.last_end());
            let of = SExpr::new(SExprKind::Path { parts: vec!["Text".into(), "of".into()] }, at).with_end(at);
            parts.push(SExpr::new(SExprKind::Call { f: Box::new(of), args: vec![e], using: None, pipe: false }, at).with_start(at).with_end(end));
            let t = self.p().clone();
            match t.t {
                T::TextMid | T::TextEnd => {
                    self.next();
                    if !t.v.is_empty() {
                        parts.push(SExpr::new(SExprKind::Text { v: t.v.clone(), raw: false }, t.pos).with_end(t.end));
                    }
                    if t.t == T::TextEnd {
                        break;
                    }
                }
                _ => {
                    return self.fail(
                        &t,
                        format!("expected `}}` to end the `${{...}}` in text, found {}", describe(&t)),
                        DiagParts::default().id("S0100").label("the `${` part ends here").help(vec![Help::msg("put one expression between `${` and `}`")]),
                    );
                }
            }
        }
        let mut it = parts.into_iter();
        let mut l = it.next().expect("an interpolation has at least one part");
        for r in it {
            let (start, end, pos) = (l.first(), r.end.unwrap_or(r.pos), r.first());
            l = SExpr::new(SExprKind::Binop { op: "++".into(), l: Box::new(l), r: Box::new(r) }, pos).with_start(start).with_end(end);
            l = self.sized(l, at, "text")?;
        }
        Ok(l.with_start(first.pos).with_end(self.last_end()))
    }

    /// Markup becomes calls to the Html builtins:
    ///   <a href={u} hidden>Hi {name}</a>
    ///   = Html.el("a", [Html.attr("href", u), Html.attr("hidden", true)], [Html.text("Hi "), Html.of(name)])
    /// A fragment `<>...</>` is Html.fragment([...]).
    fn markup(&mut self) -> PResult<SExpr> {
        let open = self.next();
        let pos = open.pos;
        let tag = open.v.clone();
        let path = |f: &str, p: Pos| SExpr::new(SExprKind::Path { parts: vec!["Html".into(), f.into()] }, p);
        let text = |v: &str, p: Pos| SExpr::new(SExprKind::Text { v: v.into(), raw: false }, p);
        let span = Span::new(pos, open.end);
        if !tag.is_empty() && starts_upper(&tag) {
            return self.fail(
                &open,
                format!("`<{tag}>` is not an HTML element"),
                DiagParts::default()
                    .id("S0110")
                    .span(span)
                    .label("elements are lower case")
                    .note("components are ordinary functions that return Html: call one inside braces")
                    .help(vec![Help::msg(format!("write `{{{}(...)}}`", lower_first(&tag)))]),
            );
        }
        if !tag.is_empty() && !is_element_name(&tag) {
            return self.fail(
                &open,
                format!("`<{tag}>` is not an element name"),
                DiagParts::default().id("S0110").span(span).label("letters, digits and dashes only"),
            );
        }
        if let Some(why) = markup_blocked(&tag.to_lowercase()) {
            return self.fail(
                &open,
                format!("`<{tag}>` cannot be built"),
                DiagParts::default().id("S0111").span(span).label("not allowed in markup").note(why),
            );
        }
        let mut attrs = Vec::new();
        let mut given: Vec<(String, Span)> = Vec::new();
        if !tag.is_empty() {
            while self.p().t == T::MAttr {
                let a = self.next();
                let an = a.v.clone();
                let name = an.to_ascii_lowercase();
                if let Some((_, first)) = given.iter().find(|(n, _)| *n == name) {
                    let help = match name.as_str() {
                        "class" => "one `class` holds them all, as in `class=\"a b\"`",
                        "style" => "one `style` holds them all, as in `style=\"margin: 0; color: red\"`",
                        n if n.starts_with("on:") => "one message can say all that the event does",
                        _ => "remove one of the two",
                    };
                    let first = vec![Label { span: *first, message: "the first is here".into() }];
                    let parts = DiagParts::default().id("S0110").label("the second one").labels(first).help(vec![Help::msg(help)]);
                    return self.fail(&a, format!("`{an}` is given twice"), parts);
                }
                given.push((name, a.span()));
                if let Some(ev) = an.strip_prefix("on:") {
                    let ev = ev.to_string();
                    attrs.push(self.markup_event(&a, &ev)?);
                    continue;
                }
                if let Some(html) = foreign::texts::attribute(&an) {
                    let help = vec![Help::fix(format!("write `{html}`"), vec![Edit { span: a.span(), text: html.clone() }], Applicability::Maybe)];
                    let parts = DiagParts::default().id("S0110").label(format!("it is `{html}`")).help(help);
                    return self.fail(&a, format!("HTML has no attribute `{an}`"), parts);
                }
                if let Some(why) = markup_blocked_attr(&an) {
                    return self.fail(
                        &a,
                        format!("the attribute `{an}` cannot be used"),
                        DiagParts::default().id("S0111").label("not allowed in markup").note(why).help(self.listens(&a)),
                    );
                }
                let nt = self.p().clone();
                let v = if nt.t == T::Text {
                    if let Some(word) = early_word(&an, &nt.v) {
                        let name = an.to_ascii_lowercase();
                        let why = "it has browsers turn to another site early, which the page's Content-Security-Policy doesn't cover; `live-prefetch` loads the app's own pages early";
                        let parts = DiagParts::default().id("S0111").label("not allowed in markup").note(why);
                        return self.fail(&nt, format!("`{name}` cannot say `{word}`"), parts);
                    }
                    self.next();
                    text(&nt.v, nt.pos).with_end(nt.end)
                } else if self.is_sym("{") {
                    self.next();
                    if self.is_sym("}") {
                        let at = self.p().clone();
                        return self.fail(&at, "an empty `{}`", DiagParts::default().id("S0110").label("expected a value"));
                    }
                    let v = self.expr(1)?;
                    self.expect_sym("}", Some("after the attribute's value"))?;
                    v
                } else {
                    SExpr::new(SExprKind::Bool { v: true }, a.pos)
                };
                attrs.push(self.html_call("attr", vec![text(&an, a.pos), v], a.pos));
            }
            let end = self.next();
            if end.t != T::MEnd {
                return self.fail(&end, format!("expected `>` to end `<{tag}`"), DiagParts::default().id("S0110"));
            }
            if end.v == "/>" || MARKUP_VOID.contains(&tag.as_str()) {
                let args = vec![text(&tag, pos), SExpr::new(SExprKind::List { items: attrs }, pos), SExpr::new(SExprKind::List { items: vec![] }, pos)];
                return Ok(self.html_call("el", args, pos));
            }
        }
        let mut kids = Vec::new();
        loop {
            let c = self.p().clone();
            if c.t == T::MText {
                self.next();
                kids.push(self.html_call("text", vec![text(&c.v, c.pos).with_end(c.end)], c.pos));
            } else if c.t == T::MOpen {
                kids.push(self.inside(Self::markup)?);
            } else if self.is_sym("{") {
                self.next();
                if self.is_sym("}") {
                    let at = self.p().clone();
                    return self.fail(&at, "an empty `{}`", DiagParts::default().id("S0110").label("expected a value"));
                }
                let e = self.expr(1)?;
                self.expect_sym("}", Some("after the value"))?;
                kids.push(self.html_call("of", vec![e], c.pos));
            } else if c.t == T::MClose {
                self.next();
                if c.v != tag {
                    let want = if tag.is_empty() { "</>".to_string() } else { format!("</{tag}>") };
                    let opened = if tag.is_empty() { "<>".to_string() } else { format!("<{tag}>") };
                    return self.fail(
                        &c,
                        format!("`</{}>` does not close `{opened}`", c.v),
                        DiagParts::default()
                            .id("S0110")
                            .label(format!("expected `{want}`"))
                            .labels(vec![Label { span, message: "this is the element still open".into() }])
                            .help(vec![Help::fix(format!("write `{want}`"), vec![Edit { span: c.span(), text: want.clone() }], Applicability::Maybe)]),
                    );
                }
                break;
            } else {
                return self.fail(&c, format!("unexpected {} in markup", describe(&c)), DiagParts::default().id("S0110"));
            }
        }
        let _ = path;
        let list = SExpr::new(SExprKind::List { items: kids }, pos);
        if tag.is_empty() {
            Ok(self.html_call("fragment", vec![list], pos))
        } else {
            let args = vec![text(&tag, pos), SExpr::new(SExprKind::List { items: attrs }, pos), list];
            Ok(self.html_call("el", args, pos))
        }
    }

    fn html_call(&self, f: &str, args: Vec<SExpr>, p: Pos) -> SExpr {
        let fe = SExpr::new(SExprKind::Path { parts: vec!["Html".into(), f.into()] }, p);
        SExpr::new(SExprKind::Call { f: Box::new(fe), args, using: None, pipe: false }, p).with_end(self.last_end())
    }

    fn primary(&mut self) -> PResult<SExpr> {
        let at = self.i;
        let e = self.primary_inner()?;
        let mut e = self.sized(e, at, "expression")?;
        if e.end.is_none() {
            e.end = Some(self.last_end());
        }
        Ok(e)
    }

    fn primary_inner(&mut self) -> PResult<SExpr> {
        let t = self.p().clone();
        let pos = t.pos;
        if t.t == T::MOpen {
            return self.markup();
        }
        if t.t == T::Int {
            return Ok(SExpr::new(SExprKind::Int { v: self.int(false)? }, pos));
        }
        if t.t == T::Text || t.t == T::RawText {
            self.next();
            return Ok(SExpr::new(SExprKind::Text { v: t.v, raw: t.t == T::RawText }, pos));
        }
        if t.t == T::TextStart {
            return self.interpolation();
        }
        if self.is_sym(".") && self.peek(1).t == T::Ident && !self.starts_spread(0) {
            // `.done`, `.by.name`: a field path.
            let mut names = Vec::new();
            while self.is_sym(".") && self.peek(1).t == T::Ident {
                self.next();
                names.push(self.field_name()?);
            }
            return Ok(SExpr::new(SExprKind::FieldPath { names }, pos));
        }
        if self.is_sym("?") {
            self.next();
            let name = if self.p().t == T::Ident { self.ident("a hole name")? } else { "hole".into() };
            return Ok(SExpr::new(SExprKind::Hole { name }, pos));
        }
        if self.is_sym("(") {
            self.next();
            if self.is_sym(")") {
                self.next();
                return Ok(SExpr::new(SExprKind::Unit, pos));
            }
            let mut e = self.expr(1)?;
            self.expect_sym(")", None)?;
            e.outer = Some(Span::new(pos, self.last_end()));
            return Ok(e);
        }
        if self.is_sym("[") {
            self.next();
            let mut items = Vec::new();
            while !self.is_sym("]") {
                items.push(self.expr(1)?);
                if !self.is_sym("]") {
                    self.expect_sym(",", Some("between list items"))?;
                }
            }
            self.expect_sym("]", None)?;
            return Ok(SExpr::new(SExprKind::List { items }, pos));
        }
        if self.is_sym("{") {
            return self.block();
        }
        if t.t == T::Ident {
            if t.v == "true" || t.v == "false" {
                self.next();
                return Ok(SExpr::new(SExprKind::Bool { v: t.v == "true" }, pos));
            }
            if t.v == "if" {
                self.next();
                let c = self.expr(1)?;
                let th = self.block()?;
                let el = self.p().clone();
                if el.t == T::Ident && foreign::operator(&el.v).is_some() {
                    return self.fail(
                        &el,
                        format!("`{}` is not a keyword", el.v),
                        DiagParts::default().id("S0102").label("use `else if`").help(vec![Help::fix(
                            format!("replace `{}` with `else if`", el.v),
                            vec![Edit { span: el.span(), text: "else if".into() }],
                            Applicability::Machine,
                        )]),
                    );
                }
                if !el.is_ident("else") {
                    let end = th.end.unwrap_or(self.last_end());
                    return self.fail(
                        &el,
                        "`if` needs an `else` branch",
                        DiagParts::default()
                            .id("S0107")
                            .span(Span::new(pos, end))
                            .label("this `if` has no `else`")
                            .note("`if` is an expression, so both branches must produce a value")
                            .help(vec![Help::fix(
                                "add an `else` branch; `()` if there is nothing to do",
                                vec![Edit { span: Span::at(self.last_end()), text: " else { () }".into() }],
                                Applicability::Maybe,
                            )]),
                    );
                }
                self.next();
                let els = if self.is_kw("if") { self.inside(Self::primary)? } else { self.block()? };
                return Ok(SExpr::new(SExprKind::If { c: Box::new(c), t: Box::new(th), e: Box::new(els) }, pos));
            }
            if t.v == "match" {
                self.next();
                let scrut = self.expr(1)?;
                self.expect_sym("{", Some("after the value to match"))?;
                let mut cases = Vec::new();
                let mut trailing = false;
                while !self.is_sym("}") {
                    let start = self.p().pos;
                    let pat = self.pattern()?;
                    self.expect_sym("=>", Some("after the pattern"))?;
                    let body = self.expr(1)?;
                    trailing = false;
                    if !self.is_sym("}") {
                        self.expect_sym(",", Some("between match arms"))?;
                        trailing = true;
                    }
                    cases.push(SCase { pat, body, start: Some(start), end: Some(self.last_end()) });
                }
                self.expect_sym("}", None)?;
                return Ok(SExpr::new(SExprKind::Match { scrut: Box::new(scrut), cases, trailing_comma: Some(trailing) }, pos));
            }
            if t.v == "handle" && self.starts_handle() {
                return self.handle_expr();
            }
            if t.v == "fn" {
                self.next();
                self.expect_sym("(", Some("after `fn`"))?;
                let params = self.param_list(true)?;
                self.expect_sym("=>", Some("after the lambda's parameters"))?;
                let body = self.expr(1)?;
                return Ok(SExpr::new(SExprKind::Lam { params, body: Box::new(body) }, pos));
            }
            if self.is_foreign() {
                return self.foreign();
            }
            if KEYWORDS.contains(&t.v.as_str()) {
                let (text, help) = match t.v.as_str() {
                    "else" => ("there is no `if` for this `else`", "write `if c { a } else { b }`"),
                    "let" => ("a `let` is a statement of a block", "put it in a block, as in `{ let x = 5; x + 1 }`"),
                    _ => ("a definition can't stand in code", "write it outside of every function"),
                };
                return self.fail(&t, text, DiagParts::default().label("unexpected here").help(vec![Help::msg(help)]));
            }
            // Record literal: TypeName { field: expr, ... }, or a qualified one: std.Pair { ... }
            let mut n = 1;
            while self.is_sym_at(".", n) && self.peek(n + 1).t == T::Ident {
                n += 2;
            }
            let last = self.peek(n - 1);
            if last.t == T::Ident
                && starts_upper(&last.v)
                && self.is_sym_at("{", n)
                && (self.is_sym_at("}", n + 1)
                    || (self.peek(n + 1).t == T::Ident && (self.is_sym_at(":", n + 2) || self.is_sym_at(",", n + 2)))
                    // `T { name }`, but not the branch in `if color == Red { name } else { .. }`.
                    || (self.peek(n + 1).t == T::Ident && self.is_sym_at("}", n + 2) && !self.peek(n + 3).is_ident("else"))
                    || self.starts_spread(n + 1))
            {
                let mut type_name = t.v.clone();
                self.next();
                while self.is_sym(".") {
                    self.next();
                    type_name.push('.');
                    type_name.push_str(&self.next().v);
                }
                self.next();
                let mut fields = Vec::new();
                let mut short = Vec::new();
                let mut base: Option<Box<SExpr>> = None;
                while !self.is_sym("}") {
                    if self.starts_spread(0) {
                        let at = self.next();
                        self.next();
                        if base.is_some() {
                            return self.fail(&at, "a record literal copies from one value only", DiagParts::default().label("second `..`"));
                        }
                        base = Some(Box::new(self.expr(1)?));
                    } else {
                        let fpos = self.p().pos;
                        let f = self.field_name()?;
                        if self.is_sym(",") || self.is_sym("}") {
                            // `T { name }` takes the local `name`.
                            let end = self.last_end();
                            short.push(f.clone());
                            let value = SExpr::new(SExprKind::Path { parts: vec![f.clone()] }, fpos).with_end(end);
                            fields.push((f, SExpr { short: true, ..value }));
                        } else {
                            self.expect_sym(":", Some(&format!("after the field name `{f}`")))?;
                            fields.push((f, self.expr(1)?));
                        }
                    }
                    if !self.is_sym("}") {
                        self.expect_sym(",", Some("between fields"))?;
                    }
                }
                self.expect_sym("}", None)?;
                return Ok(SExpr::new(SExprKind::Record { type_name, fields, base, short }, pos));
            }
            self.next();
            return Ok(SExpr::new(SExprKind::Path { parts: vec![t.v] }, pos));
        }
        self.fail(&t, format!("expected an expression, found {}", describe(&t)), DiagParts::default().label("expected a value here"))
    }

    /// How a live view writes `onClick={Add}`, where `a` is the attribute's name.
    fn listens(&self, a: &Tok) -> Vec<Help> {
        let name = a.v.to_lowercase();
        let Some(&(ev, kind)) = MARKUP_EVENTS.iter().find(|(ev, _)| name.strip_prefix("on") == Some(ev)) else { return vec![] };
        let help = format!("in a live view, {}", event_value(ev, kind));
        let edits = vec![Edit { span: a.span(), text: format!("on:{ev}") }];
        vec![if self.is_sym("{") { Help::fix(help, edits, Applicability::Maybe) } else { Help::msg(help) }]
    }

    /// `on:click={Add}`: an event of a live view.
    fn markup_event(&mut self, a: &Tok, ev: &str) -> PResult<SExpr> {
        let Some(&(_, kind)) = MARKUP_EVENTS.iter().find(|(k, _)| *k == ev) else {
            let lower = ev.to_lowercase();
            let stripped = lower.strip_prefix("on").unwrap_or(&lower);
            let prefix: String = stripped.chars().take(3).collect();
            let s: Vec<&str> = MARKUP_EVENTS.iter().map(|(k, _)| *k).filter(|k| lower.starts_with(k) || k.starts_with(prefix.as_str())).collect();
            let events: Vec<String> = MARKUP_EVENTS.iter().map(|(e, _)| format!("`on:{e}`")).collect();
            let help = match s.first() {
                Some(first) => vec![Help::fix(
                    format!("did you mean `on:{first}`?"),
                    vec![Edit { span: Span::new(a.pos, Pos::new(a.pos.line, a.pos.col + 3 + ev.encode_utf16().count() as u32)), text: format!("on:{first}") }],
                    Applicability::Maybe,
                )],
                None => vec![],
            };
            return self.fail(
                a,
                format!("`on:{ev}` is not an event markup can listen to"),
                DiagParts::default().id("S0110").label("unknown event").note(format!("events: {}", events.join(", "))).help(help),
            );
        };
        if !self.is_sym("{") {
            let at = self.p().clone();
            let h = event_value(ev, kind);
            return self.fail(
                &at,
                format!("`on:{ev}` needs a value in braces"),
                DiagParts::default().id("S0110").label("expected `{`").help(vec![Help::msg(h)]),
            );
        }
        self.next();
        if self.is_sym("}") {
            let at = self.p().clone();
            return self.fail(&at, "an empty `{}`", DiagParts::default().id("S0110").label("expected a message"));
        }
        let v = self.expr(1)?;
        self.expect_sym("}", Some("after the event's value"))?;
        let f = match kind {
            "msg" => "on",
            "text" => "onText",
            _ => "onSubmit",
        };
        let args = if kind == "form" { vec![v] } else { vec![SExpr::new(SExprKind::Text { v: ev.into(), raw: false }, a.pos), v] };
        let fe = SExpr::new(SExprKind::Path { parts: vec!["Html".into(), f.into()] }, a.pos);
        Ok(SExpr::new(SExprKind::Call { f: Box::new(fe), args, using: None, pipe: false }, a.pos).with_end(self.last_end()))
    }

    /// `..` (two adjacent dots) at token offset n: the start of `..base` in a record literal.
    fn starts_spread(&self, n: usize) -> bool {
        let (a, b) = (self.peek(n), self.peek(n + 1));
        a.is_sym(".") && b.is_sym(".") && b.pos.line == a.pos.line && b.pos.col == a.pos.col + 1
    }

    /// `handle` is a keyword only where it starts a handler.
    fn starts_handle(&self) -> bool {
        let mut depth = 0;
        let mut i = 1;
        loop {
            let t = self.peek(i);
            if t.t == T::Eof {
                return false;
            }
            if depth == 0 && t.is_ident("with") {
                return true;
            }
            if t.t == T::Sym && matches!(t.v.as_str(), "(" | "[" | "{" | "#[") {
                depth += 1;
            } else if t.t == T::Sym && matches!(t.v.as_str(), ")" | "]" | "}") {
                if depth == 0 {
                    return false;
                }
                depth -= 1;
            } else if depth == 0 && t.t == T::Sym && (t.v == ";" || t.v == ",") {
                return false;
            }
            i += 1;
        }
    }

    /// `handle body with Eff<..>(state = init) { op(x) => ..., return(v) => ... }`
    fn handle_expr(&mut self) -> PResult<SExpr> {
        let pos = self.next().pos;
        let body = self.expr(1)?;
        if !self.is_kw("with") {
            let at = self.p().clone();
            return self.fail(
                &at,
                format!("expected `with` and the effect to handle, found {}", describe(&at)),
                DiagParts::default()
                    .id("S0105")
                    .label("expected `with`")
                    .help(vec![Help::msg("name the effect after the body, as in `handle parse(t) with Fail { fail(err) => Err(err), return(v) => Ok(v) }`")]),
            );
        }
        self.next();
        let eff_pos = self.p().pos;
        let eff = self.dotted_name("an effect name")?;
        let mut eff_args = Vec::new();
        if self.is_sym("<") {
            self.next();
            while !self.is_sym(">") {
                eff_args.push(self.ty()?);
                if !self.is_sym(">") {
                    self.expect_sym(",", Some("between type arguments"))?;
                }
            }
            self.expect_sym(">", None)?;
        }
        let mut state = None;
        if self.is_sym("(") {
            self.next();
            let name = self.local("the handler's state name")?;
            let ty = if self.is_sym(":") {
                self.next();
                Some(self.ty()?)
            } else {
                None
            };
            self.expect_sym("=", Some("after the state name"))?;
            let init = self.expr(1)?;
            state = Some(SHandleState { name, init: Box::new(init), ty });
            self.expect_sym(")", Some("after the initial state"))?;
        }
        self.expect_sym("{", Some("before the handler's clauses"))?;
        let mut clauses = Vec::new();
        while !self.is_sym("}") {
            let ct = self.p().clone();
            if ct.t != T::Ident {
                return self.fail(
                    &ct,
                    format!("expected an operation name, found {}", describe(&ct)),
                    DiagParts::default().id("S0105").label("expected `op(x) => ...`"),
                );
            }
            self.next();
            self.expect_sym("(", Some(&format!("after `{}`", ct.v)))?;
            let mut names = Vec::new();
            while !self.is_sym(")") {
                if self.is_sym("_") {
                    self.next();
                    names.push("_".to_string());
                } else {
                    let at = self.p().clone();
                    let name = self.local("a parameter name")?;
                    if names.contains(&name) {
                        return self.given_twice(&at, "give one of them another name, or write `_` for one that isn't used");
                    }
                    names.push(name);
                }
                if !self.is_sym(")") {
                    self.expect_sym(",", Some("between parameters"))?;
                }
            }
            self.expect_sym(")", None)?;
            self.expect_sym("=>", Some("after the clause's parameters"))?;
            let body = self.expr(1)?;
            clauses.push(SClause { op: ct.v.clone(), names, body, pos: ct.pos });
            if !self.is_sym("}") {
                self.expect_sym(",", Some("between clauses"))?;
            }
        }
        self.expect_sym("}", None)?;
        Ok(SExpr::new(SExprKind::Handle { body: Box::new(body), eff, eff_args, eff_pos, state, clauses }, pos))
    }

    fn pattern(&mut self) -> PResult<SPat> {
        self.bound.clear();
        self.inner_pattern()
    }

    /// A pattern, or one inside another.
    fn inner_pattern(&mut self) -> PResult<SPat> {
        self.reading(What::Pattern, Self::pattern_inner)
    }

    fn pattern_inner(&mut self) -> PResult<SPat> {
        let t = self.p().clone();
        if self.is_sym("_") {
            self.next();
            return Ok(SPat::Wild);
        }
        let literal = if t.t == T::Int {
            Some(LitV::Num(self.int(false)?))
        } else if self.is_sym("-") && self.peek(1).t == T::Int {
            self.next();
            Some(LitV::Num(self.int(true)?))
        } else if t.t == T::Text {
            self.next();
            Some(LitV::Text(t.v.clone()))
        } else if t.is_ident("true") || t.is_ident("false") {
            self.next();
            Some(LitV::Bool(t.v == "true"))
        } else {
            None
        };
        if let Some(v) = literal {
            return Ok(SPat::Lit { v, at: Span::new(t.pos, self.last_end()) });
        }
        if self.ctor_here().is_some() {
            let name = self.dotted_name("a constructor name")?;
            let mut args = Vec::new();
            if self.is_sym("(") {
                self.next();
                while !self.is_sym(")") {
                    args.push(self.inner_pattern()?);
                    if !self.is_sym(")") {
                        self.expect_sym(",", Some("between patterns"))?;
                    }
                }
                self.expect_sym(")", None)?;
            }
            return Ok(SPat::Ctor { name, args, pos: t.pos });
        }
        if let Some(e) = foreign::pattern(&t) {
            return Err(e);
        }
        let name = self.local("a pattern")?;
        if self.bound.contains(&name) {
            return self.given_twice(&t, "give one of them another name, or write `_` for one that isn't used");
        }
        self.bound.push(name.clone());
        Ok(SPat::Bind { name })
    }
}

/// `/^[a-z][a-zA-Z0-9]*(-[a-zA-Z0-9]+)*$/`
fn is_element_name(tag: &str) -> bool {
    let b = tag.as_bytes();
    if b.is_empty() || !b[0].is_ascii_lowercase() {
        return false;
    }
    let mut prev_dash = false;
    for &c in &b[1..] {
        if c == b'-' {
            if prev_dash {
                return false;
            }
            prev_dash = true;
        } else if c.is_ascii_alphanumeric() {
            prev_dash = false;
        } else {
            return false;
        }
    }
    !prev_dash
}

pub fn parse_program(src: &str) -> PResult<Vec<Decl>> {
    Ok(Sources::from(src).declared()?.0)
}

/// The declarations and their `///` docs.
pub fn parse_program_docs(src: &str) -> PResult<(Vec<Decl>, Vec<SourceDoc>)> {
    let f = parse_file(src)?;
    Ok((f.decls, f.docs))
}

/// A whole source file: its declarations, its `///` docs and the names its `use` lines import.
pub fn parse_file(src: &str) -> PResult<ParsedFile> {
    Sources::from(src).parsed()
}

/// The declarations and the names the file's `use` lines import.
pub fn parse_program_imports(src: &str) -> PResult<(Vec<Decl>, Vec<Import>)> {
    Sources::from(src).declared()
}

/// A source: one file, or several of them, one below the other. Each is read by itself, and the
/// places in it are the ones in the whole.
pub struct Sources<'a> {
    /// Each with the lines above it.
    files: Vec<(u32, &'a str)>,
}

impl<'a> From<&'a str> for Sources<'a> {
    fn from(src: &'a str) -> Sources<'a> {
        Sources { files: vec![(0, src)] }
    }
}

impl<'a> Sources<'a> {
    /// `src` is several files, with a line break after each but the last. `above`: how many lines
    /// are above each.
    pub fn split(src: &'a str, above: impl IntoIterator<Item = u32>) -> Sources<'a> {
        let (mut files, mut line, mut rest) = (vec![], 0, src);
        for next in above.into_iter().filter(|n| *n > 0) {
            let end = rest.match_indices('\n').nth((next - line - 1) as usize).map_or(rest.len(), |(i, _)| i);
            files.push((line, &rest[..end]));
            (line, rest) = (next, rest.get(end + 1..).unwrap_or_default());
        }
        files.push((line, rest));
        Sources { files }
    }

    /// The declarations, and the names that `use` lines import, each for its own file.
    pub fn declared(&self) -> PResult<(Vec<Decl>, Vec<Import>)> {
        let f = self.but_docs()?;
        Ok((f.decls, f.imports))
    }

    /// All that the files say, as if they were one. Some docs are missing if they are wrong.
    pub fn but_docs(&self) -> PResult<ParsedFile> {
        Ok(self.read()?.0)
    }

    /// All that the files say, as if they were one.
    pub fn parsed(&self) -> PResult<ParsedFile> {
        let (f, docs) = self.read()?;
        docs.map(|()| f)
    }

    /// What the files say, and what is wrong with their docs.
    fn read(&self) -> PResult<(ParsedFile, PResult<()>)> {
        // Smaller ones are parsed again rather than kept.
        let keeps = self.files.iter().map(|(_, src)| src.len()).sum::<usize>() >= REMEMBER_FROM;
        let same = |kept: &[(u32, String)]| kept.iter().map(|(above, src)| (*above, src.as_str())).eq(self.files.iter().copied());
        if let Some(f) = LAST_PARSED.with(|l| l.borrow().as_ref().filter(|(kept, _)| keeps && same(kept)).map(|(_, f)| f.clone())) {
            return Ok((f, Ok(())));
        }
        let (mut all, mut wrong) = (ParsedFile::default(), Ok(()));
        for (above, src) in &self.files {
            let mut p = Parser::below(*above, src)?;
            all.decls.extend(p.program()?);
            match p.docs() {
                Ok(docs) => all.docs.extend(docs),
                Err(e) => wrong = wrong.and(Err(e)),
            }
            all.divided.extend(p.divided());
            all.imports.append(&mut p.imports);
            all.public.append(&mut p.public);
            all.places.append(&mut p.places);
        }
        if keeps && wrong.is_ok() {
            let files = self.files.iter().map(|(above, src)| (*above, src.to_string())).collect();
            LAST_PARSED.with(|l| *l.borrow_mut() = Some((files, all.clone())));
        }
        Ok((all, wrong))
    }
}

/// The files of a source, each with the lines above it, and what they say.
type Parsed = (Vec<(u32, String)>, ParsedFile);

thread_local! {
    /// The last source this thread parsed whole, and what it parsed to. One `shadow edit`
    /// asks for the same one several times over (its names, imports, docs, visibility); parsing
    /// depends on nothing but the text, so later asks get a copy instead of lexing it again.
    static LAST_PARSED: std::cell::RefCell<Option<Parsed>> = const { std::cell::RefCell::new(None) };
}

/// The length from which a source is kept.
const REMEMBER_FROM: usize = 256;

/// Can a text define something by this name? What is stored may have another one: older builds let
/// a rename give any.
pub fn can_define(name: &str) -> bool {
    let read = || -> PResult<String> {
        let mut p = Parser::new(name)?;
        let read = p.dotted_name("a name")?;
        p.expect_end()?;
        Ok(read)
    };
    read().is_ok_and(|n| n == name)
}

/// Can code call something by this name? Not `use`, though a text can define that.
pub fn is_name(name: &str) -> bool {
    let first = name.split('.').next().unwrap_or_default();
    !foreign::in_code(first) && foreign::operator(first).is_none() && can_define(name)
}

/// What somebody typed at a prompt.
#[derive(Debug, Clone)]
pub enum Typed {
    /// Definitions and `use` lines, as in a file.
    File(ParsedFile),
    /// What a block may have in it. The last statement needs no `;`.
    Statements(Vec<SStmt>),
}

/// Parse what somebody typed at a prompt. Neither names nor words of other languages that begin
/// a definition can be followed by what follows those.
pub fn parse_typed(src: &str) -> PResult<Typed> {
    let mut p = Parser::of(0, lex_typed(src)?)?;
    if p.starts_definition() {
        return parse_file(src).map(Typed::File);
    }
    p.statements().map(Typed::Statements)
}

/// Whether `e`, which is wrong with `src`, is only that `src` isn't whole yet: it ends inside
/// something, or before what it needs.
pub fn goes_on(src: &str, e: &ShadowError) -> bool {
    let open = |what: &str| e.text.starts_with(what);
    match lex_typed(src) {
        // A text ends with its line, unless it is a raw one.
        Err(_) => open("unterminated raw text") || e.text.ends_with("is never closed") || e.text.ends_with("is never finished"),
        Ok(lexed) => open("unclosed delimiter") || e.code == "parse" && e.pos.is_some() && e.pos == lexed.toks.last().map(|t| t.pos),
    }
}

/// Parse a single type, such as `Option<Note>` or `fn(Text) -> Int / {Db}`.
pub fn parse_type(src: &str) -> PResult<SType> {
    let mut p = Parser::new(src)?;
    let t = p.ty()?;
    p.expect_end()?;
    Ok(t)
}
