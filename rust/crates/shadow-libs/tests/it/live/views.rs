//! Random views of the model in `views.shd`, for `Island.of`: what a part of a view reads decides when it is drawn again, so
//! rows, functions and names from outside stand in all kinds of places.

use super::random::Random;

const HEAD: &str = include_str!("views.shd");
/// What a name can stand for.
const TYPES: [&str; 9] = ["Int", "Text", "Bool", "Item", "List<Item>", "List<Int>", "List<Text>", "Option<Item>", "Side"];

type Env = Vec<(String, String)>;

pub struct Views {
    r: Random,
    /// The functions so far that draw something, each with what it takes.
    fns: Vec<(String, Vec<String>)>,
    /// Whether messages go through `Html.map` around here, so that no click is expected to be heard as written.
    quiet: bool,
}

impl Views {
    pub fn new(seed: u64) -> Views {
        Views { r: Random::new(seed), fns: vec![], quiet: false }
    }

    fn with(env: &Env, name: &str, t: &str) -> Env {
        let mut inside = env.clone();
        inside.push((name.into(), t.into()));
        inside
    }

    /// One of `forms`, where `#Type` stands for an expression of that type.
    fn form(&mut self, forms: &[&str], env: &Env, deep: usize) -> String {
        let (mut out, mut rest) = (String::new(), self.r.pick(forms));
        while let Some(at) = rest.find('#') {
            out += &rest[..at];
            let end = at + 1 + rest[at + 1..].find(|c: char| !(c.is_alphanumeric() || c == '<' || c == '>')).unwrap_or(rest.len() - at - 1);
            out += &self.expr(&rest[at + 1..end], env, deep.saturating_sub(1));
            rest = &rest[end..];
        }
        out + rest
    }

    fn expr(&mut self, t: &str, env: &Env, deep: usize) -> String {
        let have: Vec<String> = env.iter().filter(|(_, u)| u == t).map(|(n, _)| n.clone()).collect();
        if !have.is_empty() && self.r.below(4) > 0 {
            return have[self.r.below(have.len())].clone();
        }
        if deep == 0 || self.r.below(3) == 0 {
            return match t {
                "Int" => self.r.pick(&["m.n", "List.length(m.items)", "3", "m.side.who.id"]).into(),
                "Text" => self.r.pick(&["m.find", "\"lit\"", "m.side.who.name", "\"é\"", "shout(m.side.who)"]).into(),
                "Bool" => self.r.pick(&["m.side.open", "m.side.who.done", "Option.isSome(m.pick)"]).into(),
                "Item" => "m.side.who".into(),
                "List<Item>" => self.r.pick(&["m.items", "m.items", "m.side.more"]).into(),
                "List<Int>" => "m.nums".into(),
                "List<Text>" => self.r.pick(&["m.words", "m.side.who.tags"]).into(),
                "Option<Item>" => "m.pick".into(),
                _ => "m.side".into(),
            };
        }
        let d = deep - 1;
        if self.r.below(8) == 0 {
            return format!("(if {} {{ {} }} else {{ {} }})", self.expr("Bool", env, d), self.expr(t, env, d), self.expr(t, env, d));
        }
        let x = self.r.name();
        match t {
            "Int" => self.form(
                &["(#Item).id", "(#Int + #Int)", "List.length(#List<Item>)", "Text.length(#Text)", "List.fold(#List<Int>, #Int, fn(a: Int, b: Int) => a + b)"],
                env,
                deep,
            ),
            "Text" => self.form(
                &["(#Item).name", "(#Text ++ #Text)", "\"${#Int}:${#Text}\"", "shout(#Item)", "Text.join(#List<Text>, #Text)", "Text.upper(#Text)"],
                env,
                deep,
            ),
            "Bool" => self.form(
                &[
                    "(#Item).done",
                    "(!#Bool)",
                    "small(#Int)",
                    "Text.contains(#Text, m.find)",
                    "Option.isSome(#Option<Item>)",
                    "and(#Bool, #Bool)",
                    "same(#Text, m.find)",
                ],
                env,
                deep,
            ),
            "Item" => self.form(&["Option.withDefault(#Option<Item>, #Item)", "(#Side).who", "Item { name: #Text, ..#Item }"], env, deep),
            "List<Item>" if self.r.below(2) == 0 => {
                let inside = Views::with(env, &x, "Item");
                format!("List.filter({}, fn({x}: Item) => {})", self.expr(t, env, d), self.expr("Bool", &inside, d))
            }
            "List<Item>" => self.form(&["(#Side).more", "List.reverse(#List<Item>)", "std.List.take(#List<Item>, 2)", "[#Item]"], env, deep),
            "List<Int>" => self.form(&["List.map(#List<Item>, fn(i: Item) => i.id)", "List.sort(#List<Int>)", "List.append(#List<Int>, #Int)"], env, deep),
            "List<Text>" => {
                self.form(&["(#Item).tags", "List.map(#List<Item>, shout)", "List.reverse(#List<Text>)", "List.map(#List<Int>, Int.toText)"], env, deep)
            }
            "Option<Item>" => self.form(&["List.get(#List<Item>, 1)", "Some(#Item)", "m.pick"], env, deep),
            _ => self.form(&["m.side", "Side { open: #Bool, ..#Side }"], env, deep),
        }
    }

    /// Attributes, maybe with a click that says what `data-m` says.
    fn attrs(&mut self, env: &Env, deep: usize) -> String {
        let mut out = String::new();
        for name in ["title", "class", "hidden"] {
            if self.r.below(5) == 0 {
                let t = if name == "hidden" { "Bool" } else { "Text" };
                out += &format!(" {name}={{{}}}", self.expr(t, env, deep));
            }
        }
        if self.r.below(3) == 0 && !self.quiet {
            let said = self.expr("Text", env, deep);
            out += &format!(" data-m={{{said}}} on:click={{Hit({said})}}");
        }
        out
    }

    /// Several parts, one after the other.
    fn parts(&mut self, env: &Env, deep: usize) -> String {
        (0..1 + self.r.below(3)).map(|_| format!("{{{}}}", self.html(env, deep))).collect()
    }

    fn html(&mut self, env: &Env, deep: usize) -> String {
        if deep == 0 {
            let t = self.r.pick(&["Int", "Text"]);
            return format!("<b{}>{{{}}}</b>", self.attrs(env, 1), self.expr(t, env, 1));
        }
        let (d, x) = (deep - 1, self.r.name());
        match self.r.below(18) {
            0 | 1 => {
                let tag = self.r.pick(&["div", "article", "span", "section"]);
                format!("<{tag}{}>{}</{tag}>", self.attrs(env, 2), self.parts(env, d))
            }
            2..=5 => {
                let t = self.r.pick(&["Item", "Item", "Item", "Int", "Text"]);
                let (of, inside) = (self.expr(&format!("List<{t}>"), env, 2), Views::with(env, &x, t));
                let key = if t == "Item" && self.r.below(2) == 0 { format!(" key={{{x}.id}}") } else { String::new() };
                format!("<ul>{{List.map({of}, fn({x}: {t}) => <li{key}{}>{}</li>)}}</ul>", self.attrs(&inside, 1), self.parts(&inside, d))
            }
            6 => format!("(if {} {{ {} }} else {{ {} }})", self.expr("Bool", env, 2), self.html(env, d), self.html(env, d)),
            7 | 8 => {
                let t = self.r.pick(&TYPES);
                let inside = Views::with(env, &x, t);
                format!("{{ let {x}: {t} = {}; {} }}", self.expr(t, env, 2), self.html(&inside, d))
            }
            9 => {
                let inside = Views::with(env, &x, "Item");
                format!("(match {} {{ Some({x}) => {}, None => {} }})", self.expr("Option<Item>", env, 2), self.html(&inside, d), self.html(env, d))
            }
            10 | 11 if !self.fns.is_empty() && !self.quiet => {
                let (name, takes) = self.fns[self.r.below(self.fns.len())].clone();
                format!("{name}(m{})", takes.iter().map(|t| format!(", {}", self.expr(t, env, 2))).collect::<String>())
            }
            // A function made here, and used here or handed on.
            12 => {
                let (t, y) = (self.r.pick(&["Item", "Text", "Int"]), self.r.name());
                let body = self.html(&Views::with(env, &y, t), d);
                let uses = match self.r.below(3) {
                    0 => format!("<div>{{{x}({})}}{{{x}({})}}</div>", self.expr(t, env, 1), self.expr(t, env, 1)),
                    1 => format!("<div>{{List.map({}, {x})}}</div>", self.expr(&format!("List<{t}>"), env, 1)),
                    _ => format!("<div>{{List.map({}, fn(z: {t}) => <u>{{{x}(z)}}</u>)}}</div>", self.expr(&format!("List<{t}>"), env, 1)),
                };
                format!("{{ let {x} = fn({y}: {t}) => {body}; {uses} }}")
            }
            13 => format!("around(fn() => {}, {})", self.html(env, d), self.expr("Text", env, 2)),
            14 => format!("listed({}, fn({x}: Item) => {})", self.expr("List<Item>", env, 2), self.html(&Views::with(env, &x, "Item"), d)),
            15 if !self.quiet => format!("<div>{{List.map({}, tagged)}}</div>", self.expr("List<Item>", env, 2)),
            16 if !self.quiet => {
                self.quiet = true;
                let inside = self.html(env, d);
                self.quiet = false;
                let said = self.expr("Text", env, 1);
                format!(
                    "Html.map(<article data-m={{{said}}} on:click={{\"\"}}>{{Html.map({inside}, fn(_t: Msg) => \"\")}}</article>, fn(t: Text) => Hit(t ++ {said}))"
                )
            }
            _ => format!("Html.fragment([{}, {}])", self.html(env, d), self.html(env, d)),
        }
    }

    pub fn program(&mut self) -> String {
        let mut out = HEAD.to_string();
        for i in 0..2 + self.r.below(3) {
            let takes: Vec<String> = (0..self.r.below(3)).map(|_| self.r.pick(&TYPES).to_string()).collect();
            let env: Env = takes.iter().enumerate().map(|(i, t)| (format!("p{i}"), t.clone())).collect();
            let params: String = env.iter().map(|(n, t)| format!(", {n}: {t}")).collect();
            out += &format!("fn v.f{i}(m: M{params}): Html<Msg> {{ {} }}\n", self.html(&env, 3));
            self.fns.push((format!("v.f{i}"), takes));
        }
        let all: String = (0..3).map(|_| format!("{{{}}}", self.html(&vec![], 4))).collect();
        out + &format!("fn v.drawn(m: M): Html<Msg> {{ <div>{all}</div> }}\n")
    }
}
