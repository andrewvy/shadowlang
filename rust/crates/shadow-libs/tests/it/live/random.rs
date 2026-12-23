//! Random programs in what `to_js.shd` knows. Each has `j.count()` cases, and `t.run(k)` gives a Text: what the case said to
//! the effect `Say`, in order, and what it came to.

const TEXTS: [&str; 38] = [
    "",
    "a",
    "Z",
    " b ",
    "e\\u{301}",
    "\\u{301}",
    "\\u{338}x",
    "<",
    ">",
    "\\\"",
    "\\\\",
    "é",
    "ß",
    "中",
    "👩\\u{200d}🚀",
    "\\u{200d}",
    "🇩🇪",
    "a,b,,c",
    "\\n",
    "\\r\\n",
    "\\u{212a}",
    "\\u{2126}",
    "\\u{37e}",
    "\\u{1112}\\u{1161}",
    "\\u{11ab}",
    "12",
    "-7",
    "9007199254740993",
    "İ",
    "Σ",
    "\\u{2adc}",
    "ﬁ",
    "\\u{344}",
    "__proto__",
    "constructor",
    ";}",
    "@1@",
    "</script",
];
const INTS: [&str; 12] =
    ["0", "1", "2", "3", "7", "10", "(0 - 1)", "(0 - 5)", "9007199254740991", "9007199254740992", "4611686018427387904", "9223372036854775807"];
const TYPES: [&str; 22] = [
    "Own",
    "Own",
    "Int",
    "Text",
    "Bool",
    "Bool",
    "Bool",
    "Unit",
    "List<Int>",
    "List<Text>",
    "Option<Int>",
    "Option<Text>",
    "R",
    "V",
    "P<Int>",
    "P<Text>",
    "List<V>",
    "Option<List<Int>>",
    "Option<Option<Int>>",
    "Option<Unit>",
    "Option<Json>",
    "P<Option<Int>>",
];
/// Types that can be shown, put in order and measured.
const ORDERED: [&str; 9] = ["Int", "Text", "Own", "Own", "Option<Int>", "List<Int>", "Option<Own>", "List<Own>", "Option<Option<Int>>"];
const HEAD: &str = include_str!("random.shd");

type Env = Vec<(String, String)>;

pub struct Random {
    state: u64,
    names: usize,
    fns: Vec<(String, Vec<String>, String)>,
    /// Whether code may use `Say` where it stands.
    says: bool,
    /// Whether `?` may stand here, for an Option.
    tries: bool,
    /// Whether what stands here may fail.
    fails: bool,
}

/// What is between the brackets of `List<..>`, `Option<..>` or `P<..>`.
fn inner(t: &str) -> &str {
    &t[t.find('<').unwrap() + 1..t.len() - 1]
}

/// The name of the function that shows a `t`.
fn shows(t: &str) -> String {
    format!("s{}", t.replace(['<', '>'], ""))
}

/// An expression without its brackets, and with one way to write an accent.
fn bare(x: &str) -> String {
    x.replace("e\\u{301}", "é").replace(['{', '}', '(', ')', ' '], "")
}

impl Random {
    pub fn new(seed: u64) -> Random {
        Random { state: seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ 0x5851_f42d_4c95_7f2d, names: 0, fns: vec![], says: true, tries: false, fails: false }
    }

    pub fn below(&mut self, n: usize) -> usize {
        self.state = self.state.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % n as u64) as usize
    }

    pub fn pick<'a>(&mut self, of: &[&'a str]) -> &'a str {
        of[self.below(of.len())]
    }

    pub fn name(&mut self) -> String {
        self.names += 1;
        format!("v{}", self.names)
    }

    fn literal(&mut self, t: &str) -> String {
        match t {
            "Int" => (if self.below(4) == 0 { self.pick(&INTS) } else { self.pick(&INTS[..8]) }).into(),
            "Text" => format!("\"{}\"", self.pick(&TEXTS)),
            "Bool" => self.pick(&["true", "false"]).into(),
            "Unit" => "()".into(),
            "Json" => self.pick(&["Json.from(None)", "Json.from(1)", "Json.from(\"a\")"]).into(),
            "R" => format!("R {{ a: {}, b: {}, c: [{}], d: None }}", self.literal("Int"), self.literal("Text"), self.literal("Int")),
            "Own" => format!("Own {{ x: {}, y: {} }}", self.literal("Int"), self.literal("Text")),
            "V" => match self.below(3) {
                0 => "One".into(),
                1 => format!("Two({})", self.literal("Int")),
                _ => format!("Three({}, One)", self.literal("Text")),
            },
            _ if t.starts_with("List") => format!("[{}]", (0..self.below(4)).map(|_| self.literal(inner(t))).collect::<Vec<_>>().join(", ")),
            _ if t.starts_with("Option") => {
                if self.below(3) == 0 {
                    "None".into()
                } else {
                    format!("Some({})", self.literal(inner(t)))
                }
            }
            _ if t.starts_with("T<") => "Leaf".into(),
            _ => format!("P {{ x: {}, y: None }}", self.literal(inner(t))),
        }
    }

    fn expr(&mut self, t: &str, env: &Env, deep: usize) -> String {
        let have: Vec<String> = env.iter().filter(|(_, u)| u == t).map(|(n, _)| n.clone()).collect();
        if !have.is_empty() && self.below(if deep == 0 { 5 } else { 8 }) < (if deep == 0 { 4 } else { 1 }) {
            return have[self.below(have.len())].clone();
        }
        if deep == 0 || self.below(12) == 0 {
            return self.literal(t);
        }
        let d = deep - 1;
        if self.tries && self.below(7) == 0 {
            let (x, of) = (self.name(), self.expr(&format!("Option<{t}>"), env, d));
            return format!(
                "{{ let {x}: {t} = {}?; {x} }}",
                if self.below(2) == 0 { format!("ask({of})") } else { format!("some({}, {})", self.expr("Int", env, d), self.expr(t, env, d)) }
            );
        }
        if self.fails && self.below(7) == 0 {
            return if self.below(2) == 0 {
                format!("risk({}, {})", self.expr("Int", env, d), self.expr(t, env, d))
            } else {
                format!("(if {} {{ Fail.fail({}) }} else {{ {} }})", self.expr("Bool", env, d), self.expr("Text", env, d), self.block(t, env, d))
            };
        }
        match self.below(30) {
            27 if t.starts_with("Option") => {
                let (x, w) = (self.name(), self.pick(&TYPES));
                let mut inside = env.clone();
                inside.push((x.clone(), w.into()));
                let body = self.within(true, false, |r| r.block(t, &inside, d));
                format!("(fn({x}: {w}) => {{ {body} }})({})", self.expr(w, env, d / 2))
            }
            28 | 29 => {
                let (x, why, u) = (self.name(), self.name(), self.pick(&TYPES));
                let body = self.within(false, true, |r| format!("risk({}, {{ {} }})", r.expr("Int", env, d / 2), r.block(u, env, d)));
                let (mut well, mut ill) = (env.clone(), env.clone());
                well.push((x.clone(), u.into()));
                ill.push((why.clone(), "Text".into()));
                format!("(match catch(fn() => {body}) {{ Ok({x}) => {}, Err({why}) => {} }})", self.expr(t, &well, d / 2), self.expr(t, &ill, d / 2))
            }
            20 => format!("id({})", self.expr(t, env, d)),
            21 => format!("choose({}, {}, {})", self.expr("Bool", env, d), self.expr(t, env, d), self.expr(t, env, d)),
            22 => {
                let w = self.pick(&TYPES);
                format!("app({}, {})", self.lambda(&[w], t, env, d), self.expr(w, env, d))
            }
            23 => {
                let w = self.pick(&TYPES);
                format!("first2({}, {})", self.expr(t, env, d), self.expr(w, env, d))
            }
            24 => {
                let w = self.pick(&TYPES);
                format!("second2({}, {})", self.expr(w, env, d), self.expr(t, env, d))
            }
            25 => {
                let (w, x) = (self.pick(&["Int", "Text", "Bool", "Option<Int>", "Unit"]), self.name());
                let mut inside = env.clone();
                inside.push((x.clone(), w.into()));
                format!(
                    "{{ let Some({x}) = {} else {{ {} }}; {} }}",
                    self.expr(&format!("Option<{w}>"), env, d),
                    self.block(t, env, d / 2),
                    self.expr(t, &inside, d)
                )
            }
            26 => {
                let (w, f) = (self.pick(&TYPES), self.name());
                let made = self.lambda(&[w], t, env, d);
                format!(
                    "{{ let {f} = {made}; {} }}",
                    if self.below(2) == 0 {
                        format!("{f}({})", self.expr(w, env, d))
                    } else {
                        format!("choose({}, {f}({}), {f}({}))", self.expr("Bool", env, d / 2), self.expr(w, env, d), self.expr(w, env, d / 2))
                    }
                )
            }
            0 | 1 => format!("(if {} {{ {} }} else {{ {} }})", self.expr("Bool", env, d), self.block(t, env, d), self.block(t, env, d)),
            2 | 3 => self.matching(t, env, d),
            4 => format!("{{ {} }}", self.block(t, env, d)),
            5 => {
                let (x, u) = (self.name(), self.pick(&TYPES));
                format!("({})({})", self.lambda_named(&[(x, u)], t, env, d), self.expr(u, env, d / 2))
            }
            6 | 7 if self.says && self.fns.iter().any(|f| f.2 == t) => {
                let fit: Vec<_> = self.fns.iter().filter(|f| f.2 == t).cloned().collect();
                let (name, params, _) = fit[self.below(fit.len())].clone();
                format!("{name}({})", params.iter().map(|u| self.expr(u, env, d / 2)).collect::<Vec<_>>().join(", "))
            }
            8 => format!("Option.withDefault({}, {})", self.expr(&format!("Option<{t}>"), env, d), self.expr(t, env, d / 2)),
            _ => self.made(t, env, d),
        }
    }

    /// What `f` writes, where `?` or a failure may or may not stand.
    fn within(&mut self, tries: bool, fails: bool, f: impl FnOnce(&mut Random) -> String) -> String {
        let before = (self.tries, self.fails);
        (self.tries, self.fails) = (tries, fails);
        let out = f(self);
        (self.tries, self.fails) = before;
        out
    }

    fn block(&mut self, t: &str, env: &Env, deep: usize) -> String {
        let (mut out, mut env) = (String::new(), env.clone());
        for _ in 0..self.below(3) {
            let u = self.pick(&TYPES);
            let value = self.expr(u, &env, deep.saturating_sub(1));
            let how = self.below(14);
            if how >= 12 {
                let (a, b, r) = (self.name(), self.name(), self.expr("R", &env, deep.saturating_sub(1)));
                match self.below(3) {
                    0 => out += &format!("let {{ a: {a}, d: {b} }} = {r}; "),
                    1 => out += &format!("let {{ d: {b}, a: {a} }} = {r}; "),
                    _ => {
                        out += &format!("let {{ a: {a} }} = {r}; ");
                        env.push((a, "Int".into()));
                        continue;
                    }
                }
                env.push((a, "Int".into()));
                env.push((b, "Option<Int>".into()));
                continue;
            }
            if how == 0 {
                out += &format!("let _ = {value}; ");
            } else if how == 1 {
                let inner = self.block(u, &env, deep.saturating_sub(1));
                out += &format!("let _ = {{ {inner} }}; ");
            } else if how < 5 && t == "Bool" {
                // Read once, and last.
                let (x, b, value) = (self.name(), self.expr("Bool", &env, deep.saturating_sub(1)), self.expr("Bool", &env, deep.saturating_sub(1)));
                let form = self
                    .pick(&[
                        "(B && X)",
                        "(B || X)",
                        "both(B, X)",
                        "any2(B, X)",
                        "unless(B, X)",
                        "(X && B)",
                        "(X || B)",
                        "(if B { X } else { false })",
                        "(if X { B } else { true })",
                    ])
                    .to_string();
                return out + &format!("let {x}: Bool = {value}; {}", form.replace('X', &x).replace('B', &b));
            } else {
                let x = self.name();
                out += &format!("let {x}: {u} = {value}; ");
                env.push((x, u.into()));
            }
        }
        out + &self.expr(t, &env, deep.saturating_sub(1))
    }

    fn pattern(&mut self, t: &str, deep: usize, binds: &mut Env) -> String {
        if deep > 0 && self.below(3) > 0 {
            match t {
                "V" => match self.below(3) {
                    0 => return "One".into(),
                    1 => return format!("Two({})", self.pattern("Int", deep - 1, binds)),
                    _ => return format!("Three({}, {})", self.pattern("Text", deep - 1, binds), self.pattern("V", deep - 1, binds)),
                },
                _ if t.starts_with("T<") => {
                    return if self.below(3) == 0 { "Leaf".into() } else { format!("Node({}, _)", self.pattern(inner(t), deep - 1, binds)) };
                }
                "Int" => return self.pick(&["0", "1", "2", "7"]).into(),
                "Text" => return format!("\"{}\"", self.pick(&TEXTS)),
                "Bool" => return self.pick(&["true", "false"]).into(),
                _ if t.starts_with("Option") => {
                    return if self.below(3) == 0 { "None".into() } else { format!("Some({})", self.pattern(inner(t), deep - 1, binds)) };
                }
                _ => {}
            }
        }
        if self.below(3) == 0 {
            return "_".into();
        }
        let x = self.name();
        binds.push((x.clone(), t.into()));
        x
    }

    fn matching(&mut self, t: &str, env: &Env, deep: usize) -> String {
        let of = self.pick(&[
            "V",
            "V",
            "Option<Int>",
            "T<Option<Int>>",
            "T<Int>",
            "T<Text>",
            "T<Option<Unit>>",
            "Option<Text>",
            "Option<Option<Int>>",
            "Option<Unit>",
            "Option<Json>",
            "Option<List<Int>>",
            "Int",
            "Text",
            "Bool",
        ]);
        let (mut arms, mut seen) = (vec![], vec![]);
        for _ in 0..1 + self.below(3) {
            let mut inside = env.clone();
            let p = self.pattern(of, 2, &mut inside);
            if p != "_" && !p.starts_with('v') && !seen.contains(&p) {
                arms.push(format!("{p} => {}", self.expr(t, &inside, deep / 2)));
                seen.push(p);
            }
        }
        let x = self.name();
        let mut inside = env.clone();
        inside.push((x.clone(), of.into()));
        arms.push(format!("{x} => {}", self.expr(t, &inside, deep / 2)));
        format!("(match {} {{ {} }})", self.expr(of, env, deep), arms.join(", "))
    }

    fn lambda_named(&mut self, params: &[(String, &str)], t: &str, env: &Env, deep: usize) -> String {
        let mut inside = env.clone();
        inside.extend(params.iter().map(|(x, u)| (x.clone(), u.to_string())));
        let shown: Vec<_> = params.iter().map(|(x, u)| format!("{x}: {u}")).collect();
        let body = self.within(false, false, |r| r.expr(t, &inside, deep / 2));
        format!("fn({}) => {body}", shown.join(", "))
    }

    fn lambda(&mut self, params: &[&str], t: &str, env: &Env, deep: usize) -> String {
        let named: Vec<_> = params.iter().map(|u| (self.name(), *u)).collect();
        self.lambda_named(&named, t, env, deep)
    }

    /// An operator. The checker refuses the same expression on both sides.
    fn signed(&mut self, signs: &[&str], t: &str, env: &Env, d: usize) -> String {
        let (a, mut b) = (self.expr(t, env, d), self.expr(t, env, d));
        for _ in 0..9 {
            if bare(&a) != bare(&b) {
                return format!("({a} {} {b})", self.pick(signs));
            }
            b = self.literal(t);
        }
        // A type with few values, and always the same one.
        if signs[0] == "==" { "true".into() } else { a }
    }

    /// Something that makes a `t`: `#Type` stands for an expression of that type, and `%A>B%` for a function between them.
    fn made(&mut self, t: &str, env: &Env, d: usize) -> String {
        if t == "Int" && self.says && self.below(3) == 0 {
            return format!("Say.say({})", self.expr("Int", env, d));
        }
        let (w, z) = (self.pick(&["Int", "Text"]), self.pick(&ORDERED));
        let of = if t.contains('<') { inner(t).to_string() } else { String::new() };
        let mut forms: Vec<String> = match t {
            "Int" => [
                "(-#Int)",
                "Text.length(#Text)",
                "List.length(#List<W>)",
                "List.fold(#List<W>, #Int, %Int,W>Int%)",
                "(#R).a",
                "(#Own).x",
                "sized(#Z)",
                "sized([#Z, #Z])",
                "std.Int.max(#Int, #Int)",
                "std.List.count(#List<Int>, %Int>Bool%)",
                "(#P<Int>).x",
                "qq(#Int, #Option<Int>, #Option<Int>, #Int).l",
                "+",
                "+",
                "+",
            ]
            .map(String::from)
            .to_vec(),
            "Text" => [
                "(#Text ++ #Text)",
                "Text.join(#List<Text>, #Text)",
                "Text.substring(#Text, #Int, #Int)",
                "Text.trim(#Text)",
                "Text.lower(#Text)",
                "Text.upper(#Text)",
                "Int.toText(#Int)",
                "std.Text.replace(#Text, #Text, #Text)",
                "(#R).b",
                "(#Own).y",
                "\"${#Own}\"",
                "Show.show(#Z)",
                "ranked([#Z, #Z, #Z])",
                "told(#Z, #Z)",
                "signs(#Z, #Z)",
                "(#P<Text>).x",
                "Json.encode(#Json)",
                "Option.withDefault(Option.map(Json.parse(#Text), Json.encode), \"no\")",
            ]
            .map(String::from)
            .to_vec(),
            "Bool" => [
                "(!#Bool)",
                "List.contains(#List<W>, #W)",
                "(Say.say(#Int) == 1)",
                "over(#Int)",
                "sameZ(#Z, #Z)",
                "List.contains([#Z, #Z], #Z)",
                "both(#Bool, #Bool)",
                "any2(#Bool, #Bool)",
                "&",
                "&",
                "Text.contains(#Text, #Text)",
                "Text.startsWith(#Text, #Text)",
                "Option.isSome(#Option<W>)",
                "std.List.any(#List<Int>, %Int>Bool%)",
                "Json.isNull(#Json)",
                "<",
                "<",
                "=",
                "=",
                "&",
            ]
            .map(String::from)
            .to_vec(),
            "Unit" => vec!["{ let _ = #Int; () }".into(), "hush(#Int)".into(), "{ let _ = #Bool; hush(#Int) }".into()],
            "Json" => ["Int", "Text", "Option<Int>", "R", "Option<Option<Int>>", "List<Text>"].iter().map(|u| format!("Json.from(#{u})")).collect(),
            "R" => [
                "R { a: #Int, b: #Text, c: #List<Int>, d: #Option<Int> }",
                "R { a: #Int, ..#R }",
                "R { c: #List<Int>, b: #Text, ..#R }",
                "R { d: #Option<Int>, ..#R }",
            ]
            .map(String::from)
            .to_vec(),
            "Own" => ["Own { x: #Int, y: #Text }", "Own { y: #Text, ..#Own }", "Option.withDefault(bigOwn([#Own, #Own]), #Own)"].map(String::from).to_vec(),
            "V" => ["Two(#Int)", "Three(#Text, #V)", "(#Int |> Two)"].map(String::from).to_vec(),
            _ if t.starts_with("T<") => ["Node(#U, [])", "Node(#U, [#T])", "Node(#U, [Leaf, #T])", "wrapT(#U)"].map(String::from).to_vec(),
            _ if t.starts_with("P<") => vec![format!("P {{ x: #{of}, y: #Option<{of}> }}"), format!("wrap(#{of})"), format!("P {{ x: #{of}, ..#{t} }}")],
            _ if t.starts_with("List") => [
                "List.append(#T, #U)",
                "List.concat(#T, #T)",
                "(#T ++ #T)",
                "List.map(#List<W>, %W>U%)",
                "List.filter(#T, %U>Bool%)",
                "std.List.take(#T, 2)",
                "std.List.drop(#T, 1)",
                "std.List.filterMap(#List<W>, %W>Option<U>%)",
                "std.List.flatMap(#List<W>, %W>T%)",
                "List.fold(#List<W>, [], %T,W>T%)",
                "[#U, #U]",
                "List.reverse(#T)",
            ]
            .map(String::from)
            .to_vec(),
            _ => [
                "Some(#U)",
                "Some(#U)",
                "Option.map(#Option<W>, %W>U%)",
                "Option.andThen(#Option<W>, %W>T%)",
                "Option.map(#Option<Option<Int>>, %Option<Int>>U%)",
                "Option.andThen(#Option<Unit>, %Unit>T%)",
            ]
            .map(String::from)
            .to_vec(),
        };
        let more: &[&str] = match t {
            "List<Int>" => &["sortInts(#List<Int>)", "dedupInts(#List<Int>)", "List.range(0 - 2, 3)", "List.range(3, 1)", "(#R).c"],
            "List<Text>" => &["sortTexts(#List<Text>)", "dedupTexts(#List<Text>)", "Text.split(#Text, #Text)", "Text.chars(#Text)"],
            "Option<Int>" => &[
                "bigInt(#List<Int>)",
                "List.get(#List<Int>, #Int)",
                "Text.toInt(#Text)",
                "Json.int(#Json)",
                "(#R).d",
                "(#P<Int>).y",
                "std.List.find(#List<Int>, %Int>Bool%)",
            ],
            "Option<Text>" => &["List.get(#List<Text>, #Int)", "(#P<Text>).y", "std.List.first(#List<Text>)"],
            "Option<Option<Int>>" => &[
                "(#P<Option<Int>>).y",
                "List.get([#Option<Int>, #Option<Int>], #Int)",
                "Option.map(qq(#Int, #Option<Int>, #Option<Int>, #Int).q, fn(n: Q<Option<Int>, Int>) => n.l)",
                "(match qq(#Int, #Option<Int>, #Option<Int>, #Int).q { Some(n) => Some(n.l), None => None })",
                "tops(Node(#Option<Int>, []))",
                "List.get(kids(Node(#Option<Int>, [Leaf, Node(#Option<Int>, [])])), #Int)",
            ],
            "Option<Json>" => &["Json.parse(#Text)", "Json.get(Json.object([\"a\"], [#Json]), \"a\")", "Json.at(Json.from(#List<Int>), #Int)"],
            _ => &[],
        };
        forms.extend(more.iter().map(|f| f.to_string()));
        if !self.says {
            forms.retain(|f| !f.contains("Say."));
        }
        let form = forms[self.below(forms.len())].clone();
        match &*form {
            "+" => return self.signed(&["+", "-", "*", "/", "%"], "Int", env, d),
            "<" => return self.signed(&["==", "!=", "<", ">", "<=", ">="], w, env, d),
            "&" => return self.signed(&["&&", "||"], "Bool", env, d),
            "=" => {
                let u = self.pick(&TYPES);
                // There is only one `()`.
                return if u == "Unit" { format!("({} == [(), (), (), ()])", self.expr("List<Unit>", env, d)) } else { self.signed(&["==", "!="], u, env, d) };
            }
            _ => {}
        }
        let real = |u: &str| match u {
            "T" => t.to_string(),
            "U" => of.clone(),
            "W" => w.to_string(),
            "Z" => z.to_string(),
            _ => u.replace("<W>", &format!("<{w}>")).replace("<U>", &format!("<{of}>")),
        };
        let (mut out, mut rest) = (String::new(), &*form);
        while let Some(at) = rest.find(['#', '%']) {
            out += &rest[..at];
            if rest[at..].starts_with("% ") {
                out += "%";
                rest = &rest[at + 1..];
            } else if rest[at..].starts_with('#') {
                let end = at + 1 + rest[at + 1..].find(|c: char| !(c.is_alphanumeric() || c == '<' || c == '>')).unwrap_or(rest.len() - at - 1);
                let of = real(&rest[at + 1..end]);
                let part = self.expr(&of, env, d);
                // An impl is chosen by the type, so that is written down.
                out += &if &rest[at + 1..end] == "Z" { format!("{{ let v: {of} = {part}; v }}") } else { part };
                rest = &rest[end..];
            } else {
                let end = at + 1 + rest[at + 1..].find('%').unwrap();
                // The last `>` that is not in brackets is between what goes in and what comes out.
                let sign = &rest[at + 1..end];
                let mut open = 0;
                let split = sign
                    .char_indices()
                    .find(|(_, c)| match c {
                        '<' => {
                            open += 1;
                            false
                        }
                        '>' if open > 0 => {
                            open -= 1;
                            false
                        }
                        '>' => true,
                        _ => false,
                    })
                    .unwrap()
                    .0;
                let params: Vec<String> = sign[..split].split(',').map(real).collect();
                out += &self.lambda(&params.iter().map(|p| &**p).collect::<Vec<_>>(), &real(&sign[split + 1..]), env, d);
                rest = &rest[end + 1..];
            }
        }
        out + rest
    }

    /// A function that calls itself last, with functions that keep what one round held.
    fn round(&mut self, name: &str) -> (String, String) {
        let (u, w) = (self.pick(&TYPES), self.pick(&TYPES));
        let env: Env = [("n", "Int"), ("acc", u), ("x", w)].map(|(a, b)| (a.into(), b.into())).to_vec();
        // A list or a text that grows with its own length every time soon takes minutes.
        let short = |t: &str, x: String| match t {
            "Text" => format!("Text.substring({x}, 0, 50)"),
            _ if t.starts_with("List") => format!("std.List.take({x}, 20)"),
            _ => x,
        };
        let (a, b) = (short(u, self.expr(u, &env, 3)), short(w, self.expr(w, &env, 2)));
        self.says = false;
        let f = self.lambda(&["Int"], "Int", &env, 4);
        self.says = true;
        let step = format!("{name}(n - 1, {a}, {b}, List.append(fs, {f}))");
        let step = if self.below(2) == 0 { step } else { format!("if {} {{ {step} }} else {{ match x {{ _ => {step} }} }}", self.expr("Bool", &env, 2)) };
        let end = format!("Json.encode(Json.from(List.map(fs, fn(f: fn(Int) -> Int) => f(3)))) ++ {}(acc) ++ {}(x)", shows(u), shows(w));
        (
            format!("fn {name}(n: Int, acc: {u}, x: {w}, fs: List<fn(Int) -> Int>): Text / {{Say}} {{ if n <= 0 {{ {end} }} else {{ {step} }} }}\n"),
            format!("{name}({}, {}, {}, [])", self.below(5), self.literal(u), self.literal(w)),
        )
    }

    pub fn program(&mut self) -> String {
        let (mut out, mut runs) = (HEAD.to_string(), vec![]);
        for i in 0..2 + self.below(4) {
            let params: Vec<String> = (0..1 + self.below(3)).map(|_| self.pick(&TYPES).to_string()).collect();
            let env: Env = params.iter().enumerate().map(|(i, u)| (format!("p{i}"), u.clone())).collect();
            let gives = self.pick(&TYPES).to_string();
            let (deep, shown) = (4 + self.below(2), env.iter().map(|(n, u)| format!("{n}: {u}")).collect::<Vec<_>>().join(", "));
            out +=
                &format!("fn j.f{i}({shown}): {gives} / {{Say}} {{ {} }}\n", self.within(gives.starts_with("Option"), false, |r| r.block(&gives, &env, deep)));
            self.fns.push((format!("j.f{i}"), params, gives));
        }
        for _ in 0..12 {
            let at = self.below(self.fns.len());
            let (name, params, gives) = self.fns[at].clone();
            let args: Vec<_> = params.iter().map(|u| self.expr(u, &vec![], 1)).collect();
            runs.push(format!("{}({name}({}))", shows(&gives), args.join(", ")));
        }
        for i in 0..2 {
            let (def, run) = self.round(&format!("j.l{i}"));
            out += &def;
            runs.push(run);
        }
        let arms: Vec<_> = runs.iter().enumerate().map(|(i, r)| if i + 1 < runs.len() { format!("{i} => {r}") } else { format!("_ => {r}") }).collect();
        out + &format!("fn j.count(): Int {{ {} }}\nfn j.run(k: Int): Text / {{Say}} {{ match k {{ {} }} }}\n", runs.len(), arms.join(", "))
    }
}
