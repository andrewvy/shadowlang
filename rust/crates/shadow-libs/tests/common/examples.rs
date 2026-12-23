//! The examples in the prose of the built-in functions (shadow-lang/data/builtin_docs.json), as a
//! program that tests each one. Shared through #[path] by shadow-cli's tests.

/// What the examples work with, besides what each one makes itself.
const WITH: &str = r#"
type Todo = { title: Text, done: Bool }
table todos: Table<Text, Todo>
type State = Open | Closed
type Hint = { text: Text }
impl FieldAttribute<Hint> {}
type Person = { name: Text, #[Hint { text: "Where they live" }] city: Text }
type Ticket = { state: State, by: Person }
origin Api = "https://api.example.com"
signal approved: Bool

fn home(_r: Request): Text { "home" }
fn page(_r: Request): Html { Html.page("Notes", <p>Hi</p>) }
fn note(r: Request): Text { "note " ++ Option.withDefault(Request.param(r, "id"), "") }
fn nothingHere(_r: Request): Response { Response.notFound("nothing here") }
fn signedIn(r: Request): Result<Text, HttpError> {
  match Request.bearer(r) { Some(token) => Ok(token), None => Err(HttpError.unauthorized("sign in first")) }
}
fn mine(token: Text, _r: Request): Text { "the notes of ${token}" }
fn titleOf(t: Todo): Text { t.title }
fn shout(t: Text): Text { Text.upper(t) }
fn started(n: Int): Int { n }
fn added(n: Int, more: Int): Int { n + more }
fn shown(n: Int): Html<Int> { <button on:click={1}>{n}</button> }
fn theme(color: Text): Asset<Css> / {Derive} { Css.of("a { color: ${color} }") }
fn welcome(name: Text): Unit / {Log} { Log.info("welcome, ${name}") }
"#;

/// Each example, a check on one line, with the built-in it is of.
pub fn of_builtins() -> Vec<(&'static str, String)> {
    let mut all = vec![];
    for (name, _) in &shadow_lang::core::tables().builtins {
        for block in shadow_docs::code_blocks(shadow_lang::core::builtin_doc(name).unwrap_or("")).iter().filter(|b| b.is_shadow()) {
            all.extend(block.code.lines().filter(|l| !l.trim().is_empty()).map(|l| (name.as_str(), l.to_string())));
        }
    }
    all
}

/// `test example.Text.split { .. }` for each of them. The second one of a built-in ends in `.n2`.
pub fn program() -> String {
    let mut out = WITH.trim_start().to_string();
    let mut seen = std::collections::HashMap::new();
    for (name, line) in of_builtins() {
        let word = |c: char| c.is_alphanumeric() || c == '.';
        let name = name.split('@').next().filter(|n| n.chars().all(word)).unwrap_or("operator");
        let n = seen.entry(name).and_modify(|n| *n += 1).or_insert(1);
        let more = if *n == 1 { String::new() } else { format!(".n{n}") };
        out.push_str(&format!("\ntest example.{name}{more} {{ {line} }}"));
    }
    out + "\n"
}
