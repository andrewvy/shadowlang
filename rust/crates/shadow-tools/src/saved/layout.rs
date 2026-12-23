//! Which file each definition of a branch goes into, and where in it.
//!
//! A branch knows names, not files. So whoever gets its code as files finds things by their names:
//! a small project is one file, and in a large one what is called `todos.…` is in `todos.shd`. In
//! a file the types come first, then the tables, then the functions from the one that gives the
//! routes on: each above what it uses, with its tests below it.
//!
//! Files that are there already keep their own order. What is new goes into the one that has what
//! is called like it, a test below its function and all else at the end.

use std::collections::{HashMap, HashSet};

/// Lines of a file in which one still finds one's way.
const LONG: usize = 600;
/// Lines that are worth a file of their own.
const WORTH: usize = 40;
/// And in a project whose files are called after what is in them.
const WORTH_THERE: usize = 12;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    /// A `doc name` page.
    Page,
    /// An `asset` or an `origin`.
    Outside,
    Type,
    Impl,
    Table,
    Fn,
    Test,
}

/// A definition of a branch, or a page.
#[derive(Clone, Debug)]
pub(super) struct Piece {
    pub(super) name: String,
    pub(super) kind: Kind,
    /// What a file says for it, its docs included.
    pub(super) text: String,
    /// The branch's own definitions that it uses, in the order that they stand in it.
    pub(super) uses: Vec<String>,
    pub(super) public: bool,
    /// It gives an app its routes.
    pub(super) routes: bool,
}

impl Piece {
    /// What a note calls it.
    pub(super) fn key(&self) -> String {
        if self.kind == Kind::Page { format!("doc {}", self.name) } else { self.name.clone() }
    }
}

/// Those of these names that stand in the code, in their order.
pub(super) fn in_order(code: &str, names: &[&str]) -> Vec<String> {
    let mut found: Vec<String> = vec![];
    for word in code.split(|c: char| !c.is_alphanumeric() && !"_'.".contains(c)) {
        // `todos.first.title` is `todos.first` and a field of it.
        let mut name = word.trim_matches('.');
        while !name.is_empty() && !names.contains(&name) {
            name = name.rsplit_once('.').map_or("", |(before, _)| before);
        }
        if !name.is_empty() && !found.iter().any(|f| f == name) {
            found.push(name.into());
        }
    }
    found
}

/// The files, named without `.shd`, and which pieces each has, in order. The first is `main`, which
/// has what no name puts elsewhere.
pub(super) fn arrange(pieces: &[Piece], main: &str) -> Vec<(String, Vec<usize>)> {
    let all = Pieces::new(pieces);
    let places = all.places(main);
    let mut files: Vec<(String, Vec<usize>)> = vec![];
    for i in all.sorted() {
        match files.iter_mut().find(|(file, _)| *file == places[i]) {
            Some((_, its)) => its.push(i),
            None => files.push((places[i].clone(), vec![i])),
        }
    }
    files.sort_by(|(a, _), (b, _)| (a != main, a).cmp(&(b != main, b)));
    files
}

/// A file of a project, and the keys of what it has, in order.
pub(super) struct There<'a> {
    /// Its path, without `.shd`.
    pub(super) file: String,
    pub(super) keys: Vec<&'a str>,
}

/// A new piece for a file.
#[derive(Debug, PartialEq)]
pub(super) struct Joins<'a> {
    pub(super) piece: usize,
    /// The key of what it goes right below. None: it goes to the end.
    pub(super) below: Option<&'a str>,
}

/// Which file each of the `new` pieces goes into, by their keys, and where in it. A file that
/// isn't there yet is to be made.
pub(super) fn join<'a>(pieces: &[Piece], new: &HashSet<String>, there: &[There<'a>]) -> Vec<(String, Vec<Joins<'a>>)> {
    let all = Pieces::new(pieces);
    let keys: Vec<String> = pieces.iter().map(Piece::key).collect();
    let places = there.iter().enumerate().flat_map(|(f, t)| t.keys.iter().enumerate().map(move |(k, key)| (*key, (f, k))));
    let places: HashMap<&str, (usize, usize)> = places.collect();
    let here: Vec<Option<(usize, usize)>> = keys.iter().map(|k| places.get(&**k).copied()).collect();
    let is_new = |i: usize| here[i].is_none() && new.contains(&keys[i]);
    let above = |i: usize| all.above[i].filter(|a| is_new(*a) || here[*a].is_some());
    let files = all.places_beside(there, &here, (0..pieces.len()).filter(|i| is_new(*i) && above(*i).is_none()).collect());
    let mut to: Vec<Option<(&str, Option<&str>)>> = vec![None; pieces.len()];
    let mut out: Vec<(String, Vec<Joins>)> = vec![];
    for i in all.sorted().into_iter().filter(|i| is_new(*i)) {
        // Below the last one of its kind there, such as the other tests of a function.
        let below = |a: usize| {
            let beside = all.below[a].iter().filter(|b| pieces[**b].kind == pieces[i].kind).filter_map(|b| here[*b]).max();
            beside.or(here[a]).map(|(f, k)| (&*there[f].file, Some(there[f].keys[k])))
        };
        let place = above(i).and_then(|a| to[a].or_else(|| below(a))).unwrap_or((&files[i], None));
        to[i] = Some(place);
        let joins = Joins { piece: i, below: place.1 };
        match out.iter_mut().find(|(file, _)| file == place.0) {
            Some((_, its)) => its.push(joins),
            None => out.push((place.0.into(), vec![joins])),
        }
    }
    out
}

/// The file that has the most of what is called like this one: `shop.cart.…` for `shop.cart.add`,
/// or else `shop.…`.
fn nearest<'t, 'a>(p: &Piece, there: &'t [There<'a>]) -> Option<&'t There<'a>> {
    // `doc shop` is about all that is called so.
    let mut so = if p.kind == Kind::Page { &*p.name } else { p.name.rsplit_once('.')?.0 };
    loop {
        // Those right beside it count before those further on, which may have a file of their own.
        let count = |t: &There| {
            let on = t.keys.iter().filter_map(|k| k.rsplit(' ').next()?.strip_prefix(so)).filter(|on| on.is_empty() || on.starts_with('.'));
            on.fold((0, 0), |(beside, all), on| (beside + usize::from(on.matches('.').count() < 2), all + 1))
        };
        let most = there.iter().map(|t| (count(t), t)).filter(|((_, all), _)| *all > 0);
        // The first one of several.
        if let Some((_, t)) = most.rev().max_by_key(|(count, _)| *count) {
            return Some(t);
        }
        so = so.rsplit_once('.')?.0;
    }
}

/// The file for what no name puts elsewhere: the one that gives the routes, or `app.shd`, or else
/// the one that has the most.
fn main_of<'t>(pieces: &[Piece], here: &[Option<(usize, usize)>], there: &'t [There]) -> &'t str {
    let routes = pieces.iter().zip(here).filter(|(p, _)| p.routes).find_map(|(_, at)| Some(at.as_ref()?.0));
    let app = || there.iter().position(|t| t.file.rsplit('/').next() == Some("app"));
    let most = || (0..there.len()).rev().max_by_key(|f| there[*f].keys.len());
    routes.or_else(app).or_else(most).map_or("app", |f| &there[f].file)
}

/// Whether a file is called after what is in it: `todos.shd`, with `todos.row`.
fn by_name(t: &There) -> bool {
    let name = t.file.rsplit('/').next().unwrap_or_default();
    t.keys.iter().filter_map(|k| k.split_once('.')).any(|(part, _)| file_name(part) == name)
}

/// The folder that all of a project's files are in: `src/`.
fn folder_of(there: &[There]) -> String {
    let mut folders = there.iter().map(|t| t.file.rsplit_once('/').map_or("", |(folder, _)| folder));
    let first = folders.next().unwrap_or_default();
    let all = |a: &str, b: &str| a.split('/').zip(b.split('/')).take_while(|(a, b)| a == b).map(|(a, _)| a).collect::<Vec<_>>().join("/");
    let folder = folders.fold(first.to_string(), |shared, one| all(&shared, one));
    if folder.is_empty() { folder } else { folder + "/" }
}

/// The text of a file with these pieces.
pub(super) fn text_of<'a>(pieces: impl Iterator<Item = &'a Piece>) -> String {
    let mut out = String::new();
    let mut last: Option<&Piece> = None;
    for p in pieces {
        if let Some(last) = last {
            // Short ones of a kind stand together: tables, assets, `type Id = Int`.
            let short = |p: &Piece| !p.text.trim_end().contains('\n');
            out.push_str(if short(last) && short(p) && last.kind == p.kind { "\n" } else { "\n\n" });
        }
        out.push_str(p.text.trim_end());
        last = Some(p);
    }
    out.push('\n');
    out
}

struct Pieces<'a> {
    all: &'a [Piece],
    /// The definitions that each one uses, and those that use it.
    uses: Vec<Vec<usize>>,
    users: Vec<Vec<usize>>,
    /// What stands below each: the impls of a type, the tests of a function.
    below: Vec<Vec<usize>>,
    /// Which one a test or an impl stands below.
    above: Vec<Option<usize>>,
    /// Functions that only help the tests of others.
    helps_tests: Vec<bool>,
}

impl<'a> Pieces<'a> {
    fn new(all: &'a [Piece]) -> Pieces<'a> {
        let named: HashMap<&str, usize> = all.iter().enumerate().filter(|(_, p)| p.kind != Kind::Page).map(|(i, p)| (&*p.name, i)).collect();
        let used = |(i, p): (usize, &Piece)| p.uses.iter().filter_map(|n| named.get(&**n).copied()).filter(|u| *u != i).collect();
        let uses: Vec<Vec<usize>> = all.iter().enumerate().map(used).collect();
        let mut users = vec![vec![]; all.len()];
        for (i, uses) in uses.iter().enumerate() {
            uses.iter().for_each(|u| users[*u].push(i));
        }
        let mut new = Pieces { all, uses, users, below: vec![vec![]; all.len()], above: vec![None; all.len()], helps_tests: vec![false; all.len()] };
        for (i, p) in all.iter().enumerate() {
            new.above[i] = match p.kind {
                Kind::Impl => new.type_of(i),
                Kind::Test => new.says_it_tests(i, &named),
                _ => None,
            };
        }
        while let Some(i) = (0..all.len()).find(|i| !new.helps_tests[*i] && new.only_helps_tests(*i)) {
            new.helps_tests[i] = true;
        }
        for i in (0..all.len()).filter(|i| all[*i].kind == Kind::Test) {
            let first = || new.uses[i].iter().copied().find(|u| all[*u].kind == Kind::Fn && !new.helps_tests[*u]);
            new.above[i] = new.above[i].or_else(first);
        }
        for i in 0..all.len() {
            if let Some(above) = new.above[i] {
                new.below[above].push(i);
            }
        }
        new
    }

    /// The type that an impl is of: the last one that its first line names.
    fn type_of(&self, i: usize) -> Option<usize> {
        let types: Vec<usize> = self.uses[i].iter().copied().filter(|u| self.all[*u].kind == Kind::Type).collect();
        let first = self.all[i].text.lines().find(|l| l.starts_with("impl") || l.starts_with("pub impl"))?;
        let names: Vec<&str> = types.iter().map(|t| &*self.all[*t].name).collect();
        let last = in_order(first, &names).pop()?;
        types.into_iter().find(|t| self.all[*t].name == last)
    }

    /// What a test is of by its name: `greet.works` is of `greet`.
    fn says_it_tests(&self, i: usize, named: &HashMap<&str, usize>) -> Option<usize> {
        let before = |name: &&'a str| name.rsplit_once('.').map(|(before, _)| before);
        let names = std::iter::successors(Some(&*self.all[i].name), before).skip(1);
        names.filter_map(|name| named.get(name).copied()).find(|of| matches!(self.all[*of].kind, Kind::Fn | Kind::Impl))
    }

    /// Whether nothing but the tests of others needs it, or what helps those.
    fn only_helps_tests(&self, i: usize) -> bool {
        let p = &self.all[i];
        let users = &self.users[i];
        let of_tests = |u: &usize| self.helps_tests[*u] || self.all[*u].kind == Kind::Test;
        p.kind == Kind::Fn && !p.public && !p.routes && users.iter().all(of_tests) && users.iter().any(|u| self.above[*u] != Some(i))
    }

    /// All of them in the order of a single file.
    fn sorted(&self) -> Vec<usize> {
        let of = |kinds: &[Kind]| (0..self.all.len()).filter(|i| self.above[*i].is_none() && kinds.contains(&self.all[*i].kind)).collect::<Vec<_>>();
        let mut order = of(&[Kind::Page]);
        order.extend(of(&[Kind::Outside]));
        order.extend(self.walk(of(&[Kind::Type]), false));
        order.extend(of(&[Kind::Impl]));
        order.extend(self.walk(of(&[Kind::Table]), false));
        let mut functions = of(&[Kind::Fn]);
        // The ones that nothing else calls are where one starts to read.
        functions.sort_by_key(|i| {
            let p = &self.all[*i];
            let called = self.users[*i].iter().any(|u| self.all[*u].kind != Kind::Test);
            (self.helps_tests[*i], called, !p.routes, p.name != "router")
        });
        order.extend(self.walk(functions, true));
        order.extend(of(&[Kind::Test]));
        order.into_iter().flat_map(|i| self.with_below(i)).collect()
    }

    /// One and what stands below it.
    fn with_below(&self, i: usize) -> Vec<usize> {
        std::iter::once(i).chain(self.below[i].iter().flat_map(|b| self.with_below(*b))).collect()
    }

    /// What one uses of its own kind, also through an impl: `Show.show(todo)` doesn't name it.
    fn on_to(&self, i: usize) -> impl Iterator<Item = usize> {
        let through = |u: usize| if self.all[u].kind == Kind::Impl { &self.uses[u][..] } else { &[] };
        let all = self.uses[i].iter().flat_map(move |u| std::iter::once(u).chain(through(*u))).copied();
        all.filter(move |u| self.all[*u].kind == self.all[i].kind)
    }

    /// From each of these on to what it uses, each once, above (`first`) or below that.
    fn walk(&self, starts: Vec<usize>, first: bool) -> Vec<usize> {
        let (mut seen, mut out) = (HashSet::new(), vec![]);
        for start in starts {
            let mut open = vec![];
            let mut next = Some(start);
            loop {
                if let Some(i) = next.filter(|i| seen.insert(*i)) {
                    if first {
                        out.push(i);
                    }
                    open.push((i, self.on_to(i)));
                }
                let Some((i, uses)) = open.last_mut() else { break };
                next = uses.next();
                if next.is_none() {
                    if !first {
                        out.push(*i);
                    }
                    open.pop();
                }
            }
        }
        out
    }

    /// The lines of one and what stands below it.
    fn lines(&self, i: usize) -> usize {
        self.with_below(i).iter().map(|b| self.all[*b].text.lines().count() + 1).sum()
    }

    /// The file of each.
    fn places(&self, main: &str) -> Vec<String> {
        let tops: Vec<(usize, usize)> = (0..self.all.len()).filter(|i| self.above[*i].is_none()).map(|i| (i, self.lines(i))).collect();
        let mut places = vec![main.to_string(); self.all.len()];
        if tops.iter().map(|(_, lines)| lines).sum::<usize>() > LONG {
            self.split(&tops, WORTH, 0, "", &mut places);
            self.follow_users(&tops, main, &mut places);
        }
        for (i, _) in tops {
            for below in self.with_below(i) {
                places[below] = places[i].clone();
            }
        }
        places
    }

    /// The file of each of these, which stand below nothing, beside the ones that are there.
    fn places_beside(&self, there: &[There], here: &[Option<(usize, usize)>], these: Vec<usize>) -> Vec<String> {
        let mut places: Vec<String> = here.iter().map(|at| at.map_or_else(String::new, |(f, _)| there[f].file.clone())).collect();
        let mut rest = vec![];
        for i in these {
            match nearest(&self.all[i], there) {
                Some(t) => places[i].clone_from(&t.file),
                None => rest.push((i, self.lines(i))),
            }
        }
        if there.len() > 1 || rest.iter().map(|(_, lines)| lines).sum::<usize>() > LONG {
            let worth = if there.iter().any(by_name) { WORTH_THERE } else { WORTH };
            self.split(&rest, worth, 0, &folder_of(there), &mut places);
        }
        rest.retain(|(i, _)| places[*i].is_empty());
        let main = main_of(self.all, here, there);
        rest.iter().for_each(|(i, _)| places[*i] = main.into());
        self.follow_users(&rest, main, &mut places);
        places
    }

    /// Give the parts of a file that is too long files of their own, by the next word of their
    /// names. `worth`: the lines that are enough for one. `folder` is where they go.
    fn split(&self, these: &[(usize, usize)], worth: usize, depth: usize, folder: &str, places: &mut [String]) {
        let mut parts: Vec<(String, Vec<(usize, usize)>)> = vec![];
        for one in these {
            let p = &self.all[one.0];
            let mut words = p.name.split('.').skip(depth);
            let Some(word) = words.next() else { continue };
            // The last word is what it is, not where it belongs. `doc todos` is about all of them.
            if words.next().is_none() && p.kind != Kind::Page {
                continue;
            }
            // Where `Shop.shd` and `shop.shd` are one file, they have to be one here too.
            let file = file_name(word);
            match parts.iter_mut().find(|(part, _)| *part == file) {
                Some((_, its)) => its.push(*one),
                None => parts.push((file, vec![*one])),
            }
        }
        for (part, its) in parts {
            let lines: usize = its.iter().map(|(_, lines)| lines).sum();
            if lines < worth {
                continue;
            }
            let file = format!("{folder}{part}");
            its.iter().for_each(|(i, _)| places[*i] = file.clone());
            if lines > LONG {
                self.split(&its, worth, depth + 1, &format!("{file}/"), places);
            }
        }
    }

    /// A name of one word doesn't say where it belongs. Where only one file uses it, it goes there.
    fn follow_users(&self, tops: &[(usize, usize)], main: &str, places: &mut [String]) {
        let top = |i: usize| std::iter::successors(Some(i), |i| self.above[*i]).last().unwrap_or(i);
        let users = |i: usize| self.with_below(i).into_iter().flat_map(|b| &self.users[b]).map(|u| top(*u)).filter(move |u| *u != i);
        // Not those that are in no file.
        let mut here: Vec<(usize, Vec<usize>)> = tops.iter().map(|(i, _)| (*i, users(*i).filter(|u| !places[*u].is_empty()).collect())).collect();
        here.retain(|(i, users)| !users.is_empty() && !self.all[*i].routes && !self.all[*i].name.contains('.'));
        // One that went there can have been the last user here of another.
        loop {
            let left = here.len();
            here.retain(|(i, users)| {
                let file = places[users[0]].clone();
                let goes = file != main && users.iter().all(|u| places[*u] == file);
                if goes {
                    places[*i] = file;
                }
                !goes
            });
            if here.len() == left {
                return;
            }
        }
    }
}

/// A file for what is called `word.…`, whatever a store says that something is called.
pub(super) fn file_name(word: &str) -> String {
    /// Windows has no files with these names, and nobody looks for code in these folders.
    const TAKEN: [&str; 8] = ["aux", "con", "nul", "prn", "com1", "lpt1", "node_modules", "target"];
    let plain = |c: char| if c.is_ascii_alphanumeric() || c == '_' { c } else { '-' };
    let name: String = word.to_lowercase().chars().map(plain).collect();
    if name.is_empty() || TAKEN.contains(&&*name) { format!("{name}_") } else { name }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pieces from what a file says for each, as many lines long as it says.
    fn pieces(texts: &[(&str, usize)]) -> Vec<Piece> {
        let of = |(text, lines): &(&str, usize)| {
            let (word, rest) = text.trim_start_matches("pub ").split_once(' ').unwrap();
            let (name, kind) = match word {
                "doc" => (rest, Kind::Page),
                "asset" | "origin" => (rest, Kind::Outside),
                "type" => (rest, Kind::Type),
                "table" => (rest, Kind::Table),
                "test" => (rest, Kind::Test),
                "fn" => (rest, Kind::Fn),
                impl_ => (impl_, Kind::Impl),
            };
            let name = if kind == Kind::Impl { rest.replace('<', ".") } else { name.into() };
            let name = name.split(|c: char| !c.is_alphanumeric() && c != '.').next().unwrap().to_string();
            let text = format!("{text}{}", "\n  0".repeat(lines - 1));
            Piece { name, kind, public: text.starts_with("pub "), routes: text.contains(": Router"), text, uses: vec![] }
        };
        let mut all: Vec<Piece> = texts.iter().map(of).collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        let names: Vec<String> = all.iter().filter(|p| p.kind != Kind::Page).map(|p| p.name.clone()).collect();
        for p in &mut all {
            p.uses = in_order(&p.text, &names.iter().map(String::as_str).filter(|n| *n != p.name).collect::<Vec<_>>());
        }
        all
    }

    fn arranged(texts: &[(&str, usize)]) -> Vec<(String, Vec<String>)> {
        let all = pieces(texts);
        let files = arrange(&all, "app");
        let mut once: Vec<usize> = files.iter().flat_map(|(_, its)| its).copied().collect();
        once.sort();
        assert_eq!(once, (0..all.len()).collect::<Vec<_>>(), "each is there once");
        files.into_iter().map(|(file, its)| (file, its.into_iter().map(|i| all[i].name.clone()).collect())).collect()
    }

    fn one_file(texts: &[&str]) -> Vec<String> {
        let mut files = arranged(&texts.iter().map(|t| (*t, 1)).collect::<Vec<_>>());
        assert_eq!(files.len(), 1);
        files.remove(0).1
    }

    #[test]
    fn a_small_project_is_one_file_to_read_from_the_top() {
        let order = one_file(&[
            "fn add(req: Request): Response { Table.put(todos, slug(req), 1) home }",
            "fn greet(name: Text): Text { name }",
            "fn home(): Html { greet(List.length(todos.rows)) }",
            "fn router(): Router { Router.routes([Route.get(\"/\", home), Route.post(\"/add\", add)]) }",
            "fn slug(t: Text): Text { t }",
            "test add.stores { add }",
            "test greet.works { greet(\"Ada\") }",
            "type Priority = Low | High",
            "type Todo = { title: Text, priority: Priority }",
            "impl Show<Todo> {",
            "table todos: Table<Text, Todo>",
            "asset logo = \"logo.svg\"",
            "doc intro",
        ]);
        assert_eq!(order, ["intro", "logo", "Priority", "Todo", "Show.Todo", "todos", "router", "home", "greet", "greet.works", "add", "add.stores", "slug"]);
    }

    #[test]
    fn what_only_helps_tests_is_at_the_end() {
        let order = one_file(&[
            "fn fixture.todo(): Int { fixture.number }",
            "fn fixture.number(): Int { 3 }",
            "fn count(): Int { 3 }",
            "pub fn slug(t: Text): Text { t }",
            "test count.works { count fixture.todo }",
            "test slugs { slug fixture.todo }",
            "test one.isOne { 1 == 1 }",
        ]);
        // `count` is called by nothing but its own test, as in a library.
        assert_eq!(order, ["count", "count.works", "slug", "slugs", "fixture.todo", "fixture.number", "one.isOne"]);
    }

    #[test]
    fn functions_that_call_each_other_are_all_there() {
        let order = one_file(&["fn odd(n: Int): Bool { even(n) }", "fn even(n: Int): Bool { odd(n) }", "type A = { b: List<B> }", "type B = { a: List<A> }"]);
        assert_eq!(order, ["B", "A", "even", "odd"]);
    }

    #[test]
    fn a_large_project_has_a_file_for_each_part_of_its_names() {
        let files = arranged(&[
            ("fn router(): Router { home shop.cart.add shop.pay users.find }", 5),
            ("fn home(): Html { cents }", 90),
            ("fn cents(n: Int): Text { n }", 3),
            ("type Cart = { items: List<Int> }", 3),
            ("fn shop.cart.add(c: Cart): Cart { shop.log cents }", 400),
            ("fn shop.cart.total(c: Cart): Int { c }", 90),
            ("test shop.cart.total.works { shop.cart.total }", 20),
            ("fn shop.log(t: Text): Text { t }", 5),
            ("fn shop.Pay.now(): Int { onlyForPaying }", 60),
            ("fn onlyForPaying(): Int { 3 }", 9),
            ("fn shop.pay.late(): Int { shop.Pay.now }", 60),
            ("fn users.find(): Int { 3 }", 9),
            ("doc shop", 1),
            ("doc shop.cart", 1),
        ]);
        let has = |file: &str| files.iter().find(|(f, _)| f == file).map(|(_, its)| its.join(" ")).unwrap_or_default();
        assert_eq!(files.iter().map(|(f, _)| &**f).collect::<Vec<_>>(), ["app", "shop", "shop/cart", "shop/pay"]);
        assert_eq!(has("app"), "router home cents users.find");
        assert_eq!(has("shop"), "shop shop.log");
        assert_eq!(has("shop/cart"), "shop.cart Cart shop.cart.add shop.cart.total shop.cart.total.works");
        assert_eq!(has("shop/pay"), "shop.pay.late shop.Pay.now onlyForPaying");
    }

    /// Where the ones that no file has go: the file, and what each stands below.
    fn joined(there: &[(&str, &str)], texts: &[(&str, usize)]) -> Vec<(String, Vec<String>)> {
        let all = pieces(texts);
        let there: Vec<There> = there.iter().map(|(file, keys)| There { file: (*file).into(), keys: keys.split(", ").collect() }).collect();
        let new = all.iter().map(Piece::key).filter(|k| there.iter().all(|t| !t.keys.contains(&&**k))).collect();
        let says = |j: &Joins| all[j.piece].key() + &j.below.map(|b| format!(" below {b}")).unwrap_or_default();
        join(&all, &new, &there).into_iter().map(|(file, its)| (file, its.iter().map(says).collect())).collect()
    }

    fn to(file: &str, its: &[&str]) -> (String, Vec<String>) {
        (file.into(), its.iter().map(ToString::to_string).collect())
    }

    const APP: &[(&str, usize)] = &[
        ("fn router(): Router { home shop.cart }", 2),
        ("fn home(): Html { cents }", 2),
        ("fn cents(n: Int): Text { n }", 2),
        ("test cents.works { cents }", 1),
        ("type Cart = { items: List<Int> }", 1),
        ("fn shop.cart(c: Cart): Html { c }", 1),
    ];

    #[test]
    fn what_is_new_goes_into_the_one_file() {
        let new = [
            ("test cents.zero { cents }", 1),
            ("fn shop.pay(c: Cart): Int { late.fee }", 9),
            ("test shop.pay.works { shop.pay }", 1),
            ("fn late.fee(): Int { 3 }", 90),
            ("impl Show<Cart> {", 3),
            ("test Show.Cart.works { Show.Cart }", 3),
        ];
        let all = [APP, &new].concat();
        let its = joined(&[("app", "router, home, Cart, cents, shop.cart, cents.works")], &all);
        // The test of `cents` is where its other test is.
        let here = ["Show.Cart below Cart", "Show.Cart.works below Cart", "shop.pay", "shop.pay.works", "late.fee", "cents.zero below cents.works"];
        let mut its = its;
        its[0].1.sort_by_key(|n| here.iter().position(|h| h == n));
        assert_eq!(its, [to("app", &here)]);
    }

    #[test]
    fn what_is_new_goes_where_its_like_is() {
        let there =
            [("src/app", "router, home, cents, cents.works, Cart"), ("src/shop", "shop.cart, doc shop"), ("src/shop/pay", "shop.pay.now, shop.pay.late")];
        let new = [
            ("fn shop.pay.now(): Int { 3 }", 1),
            ("fn shop.pay.late(): Int { 3 }", 1),
            ("fn shop.pay.never(): Int { 3 }", 1),
            ("fn shop.empty(): Html { onlyForShops }", 1),
            ("fn onlyForShops(): Html { 3 }", 1),
            ("fn mail.send(): Int { 3 }", 3),
            ("fn stock.of(): Int { 3 }", 12),
            ("fn users.find(): Int { User }", 60),
            ("type User = { name: Text }", 1),
            ("test users.find.works { users.find }", 3),
            ("doc shop", 1),
            ("doc shop.empty", 1),
        ];
        let its = joined(&there, &[APP, &new].concat());
        let of = |file: &str| its.iter().find(|(f, _)| f == file).map(|(_, its)| its.join(", ")).unwrap_or_default();
        assert_eq!(of("src/shop"), "doc shop.empty, shop.empty, onlyForShops");
        assert_eq!(of("src/shop/pay"), "shop.pay.never");
        // Too little for a file of its own, and enough for one.
        assert_eq!(of("src/app"), "mail.send");
        assert_eq!((of("src/users"), of("src/stock")), ("User, users.find, users.find.works".into(), "stock.of".into()));
        assert_eq!(its.len(), 5);
        // Where the files aren't called after what is in them, there has to be more of it.
        let its = joined(&[("src/app", "router, home, cents"), ("src/shop", "Cart, cart.works")], &[APP, &new].concat());
        assert_eq!(its.iter().map(|(f, _)| &**f).collect::<Vec<_>>(), ["src/app", "src/users"]);
    }

    #[test]
    fn what_no_file_has_on_purpose_stays_out() {
        let all =
            pieces(&[("fn a.one(): Int { a.two }", 1), ("fn a.two(): Int { 3 }", 1), ("test a.two.works { a.two }", 1), ("fn three(): Int { a.two }", 1)]);
        let there = [There { file: "app".into(), keys: vec!["a.one"] }];
        let new = ["a.two.works".to_string(), "three".into()].into();
        let its = join(&all, &new, &there);
        assert_eq!(its.len(), 1);
        assert_eq!(its[0].1.iter().map(|j| (all[j.piece].name.as_str(), j.below)).collect::<Vec<_>>(), [("a.two.works", None), ("three", None)]);
    }

    #[test]
    fn short_ones_of_a_kind_stand_together() {
        let all = pieces(&[("table a: Table<Int, Int>", 1), ("table b: Table<Int, Int>", 1), ("type Id = Int", 1), ("fn f(): Int {", 2), ("fn g(): Int {", 2)]);
        let text = text_of(arrange(&all, "app")[0].1.iter().map(|i| &all[*i]));
        assert_eq!(text, "type Id = Int\n\ntable a: Table<Int, Int>\ntable b: Table<Int, Int>\n\nfn f(): Int {\n  0\n\nfn g(): Int {\n  0\n");
    }
}
