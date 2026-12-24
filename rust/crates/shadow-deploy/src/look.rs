//! How text for people looks: a version by its name, `5 min ago` before a date, `you` for whoever
//! reads it, and color at a terminal. Anywhere else the words are the same, without the color.

use crate::util::{day, handle, now_ms, parse_iso};
use shadow_core::text::plain;
use shadow_core::version::{color_of, digits_of, name_of};

/// The colors of versions among a terminal's 256: blue, orange, pink and green, as on a Hub.
const SQUARES: [u8; shadow_core::version::COLORS] = [68, 172, 168, 71];

/// How wide a line gets that names many things, where nobody says how wide a terminal is.
const WIDE: usize = 100;

/// Columns for the word that says what a part of a view is about.
const LABEL: usize = 9;

#[derive(Debug, Clone, Default)]
pub struct Look {
    pub color: bool,
    /// Who reads it, as changes name them: `human:ada`.
    pub me: Option<String>,
    /// The columns of the terminal it is for. None: it goes to a file or a program.
    pub columns: Option<usize>,
    /// The branch that a command is about when it names none. None: `main`.
    pub branch: Option<String>,
}

/// How a part of a line looks: [`Look::dim`], or any other of them.
pub type Paint = fn(&Look, &str) -> String;

impl Look {
    fn paint(&self, on: &str, off: u8, s: &str) -> String {
        if self.color && !s.is_empty() { format!("\x1b[{on}m{s}\x1b[{off}m") } else { s.into() }
    }

    /// What a command for a branch has besides, where another one is meant without it.
    pub fn on(&self, branch: &str) -> String {
        if branch == self.branch.as_deref().unwrap_or("main") { String::new() } else { format!(" --on {branch}") }
    }

    /// As most text is.
    pub fn usual(&self, s: &str) -> String {
        s.into()
    }

    pub fn bold(&self, s: &str) -> String {
        self.paint("1", 22, s)
    }

    /// What matters less than what is beside it.
    pub fn dim(&self, s: &str) -> String {
        self.paint("2", 22, s)
    }

    pub fn red(&self, s: &str) -> String {
        self.paint("31", 39, s)
    }

    pub fn green(&self, s: &str) -> String {
        self.paint("32", 39, s)
    }

    pub fn yellow(&self, s: &str) -> String {
        self.paint("33", 39, s)
    }

    pub fn cyan(&self, s: &str) -> String {
        self.paint("36", 39, s)
    }

    /// The first line of what a command did.
    pub fn done(&self, what: &str) -> String {
        format!("{} {what}", self.green("✓"))
    }

    /// What came, went or changed: `+ GET /notes`. `sign` is `+`, `~` or `-`.
    pub fn signed(&self, sign: char, what: &str) -> String {
        let sign = match sign {
            '+' => self.green("+"),
            '-' => self.red("-"),
            other => self.yellow(&other.to_string()),
        };
        format!("{sign} {what}")
    }

    /// `■ keen-meadow 29cf17`.
    pub fn version(&self, ns: &str) -> String {
        self.versioned(ns, |name| name.into())
    }

    /// The same where it is what a line is about.
    pub fn bold_version(&self, ns: &str) -> String {
        self.versioned(ns, |name| self.bold(name))
    }

    fn versioned(&self, ns: &str, name: impl Fn(&str) -> String) -> String {
        let (Some(called), Some(color)) = (name_of(ns), color_of(ns)) else { return ns.into() };
        let square = if self.color { self.paint(&format!("38;5;{}", SQUARES[color]), 39, "■") + " " } else { String::new() };
        format!("{square}{} {}", name(&called), self.dim(digits_of(ns)))
    }

    /// `you`, `ada`, `agent:claude`.
    pub fn who(&self, principal: &str) -> String {
        if self.me.as_deref() == Some(principal) { "you".into() } else { plain(handle(principal)).into() }
    }

    /// As many of these names as fit in a line after `before` columns of something else, and how
    /// many more there are.
    pub fn names(&self, names: &[String], before: usize) -> String {
        fit(names, self.columns.unwrap_or(WIDE).saturating_sub(before))
    }

    /// A line of parts that each look their own way, from the column `at` on. Where a terminal is
    /// too narrow for it, it goes on under itself.
    pub fn flow(&self, at: usize, parts: &[(Paint, &str)]) -> Vec<String> {
        const FURTHER: usize = 2;
        const NARROWEST: usize = 20;
        let text: String = parts.iter().map(|(_, s)| *s).collect();
        let room = self.columns.map_or(usize::MAX, |c| c.saturating_sub(at + FURTHER).max(NARROWEST));
        let (mut lines, mut from) = (vec![], 0);
        for line in wrap(&text, room) {
            let to = from + line.len();
            let mut shown = " ".repeat(if from == 0 { at } else { at + FURTHER });
            let mut start = 0;
            for (paint, s) in parts {
                let end = start + s.len();
                if from.max(start) < to.min(end) {
                    shown += &paint(self, &text[from.max(start)..to.min(end)]);
                }
                start = end;
            }
            lines.push(shown);
            from = to + 1; // A space is where a line ends.
        }
        lines
    }

    /// A plain sentence that belongs to the line above it, as wide as the terminal.
    pub fn below(&self, s: &str) -> String {
        self.flow(2, &[(Look::usual, s)]).join("\n")
    }

    /// The parts of a view, each beside the word for what it is about: `  Grants     Db, Log`. A
    /// part without lines is left out.
    pub fn labelled(&self, parts: Vec<(&str, Vec<String>)>) -> Vec<String> {
        let line = |label: &str, line: &str| format!("  {}  {line}", pad(&self.dim(label), LABEL));
        parts.iter().flat_map(|(label, lines)| lines.iter().enumerate().map(move |(i, l)| line(if i == 0 { label } else { "" }, l))).collect()
    }

    /// How such a part looks: it has less of the terminal.
    pub fn of_part(&self) -> Look {
        Look { columns: self.columns.map(|c| c.saturating_sub(LABEL + 4)), ..self.clone() }
    }

    /// How long ago an ISO time was: `just now`, `5 min ago`, `3 h ago`, `2 d ago`, and after a
    /// month its day.
    pub fn ago(&self, iso: &str) -> String {
        parse_iso(iso).map_or_else(|| iso.into(), |then| ago(now_ms() - then, then))
    }
}

fn ago(passed: i64, then: i64) -> String {
    match passed / 60_000 {
        ..1 => "just now".into(),
        m @ ..60 => format!("{m} min ago"),
        m @ ..1440 => format!("{} h ago", m / 60),
        m @ ..43_200 => format!("{} d ago", m / 1440),
        _ => day(then),
    }
}

/// How many columns a terminal gives this: none for what sets its color, and two for the signs of
/// scripts and pictures that take two.
pub fn width(s: &str) -> usize {
    let mut chars = s.chars();
    let mut n = 0;
    while let Some(c) = chars.next() {
        match c as u32 {
            0x1b => while chars.next().is_some_and(|c| !c.is_ascii_alphabetic()) {},
            0x300..=0x36f | 0x200b..=0x200f | 0xfe00..=0xfe0f => {}
            0x1100..=0x115f | 0x2e80..=0xa4cf | 0xac00..=0xd7a3 | 0xf900..=0xfaff | 0xfe30..=0xfe6f | 0xff00..=0xff60 | 0xffe0..=0xffe6 => n += 2,
            0x1f300..=0x1faff | 0x20000..=0x3fffd => n += 2,
            _ => n += 1,
        }
    }
    n
}

/// Plain text cut to this many columns, with `…` where it was longer.
pub fn cut(s: &str, columns: usize) -> String {
    if width(s) <= columns {
        return s.into();
    }
    let mut out = String::new();
    for c in s.chars() {
        if width(&out) + width(c.encode_utf8(&mut [0; 4])) >= columns {
            break;
        }
        out.push(c);
    }
    format!("{}…", out.trim_end())
}

/// Plain text in lines of at most this many columns, broken between words. What stands between
/// backticks stays in one piece, for a command that is copied from two lines doesn't run. A piece
/// that is wider has a line of its own.
pub fn wrap(s: &str, columns: usize) -> Vec<String> {
    let mut words: Vec<String> = vec![];
    let mut open = false;
    let quotes = |s: &str| s.matches('`').count();
    let paired = quotes(s) % 2 == 0;
    for word in s.split(' ') {
        match words.last_mut() {
            Some(piece) if open => {
                piece.push(' ');
                piece.push_str(word);
            }
            _ => words.push(word.into()),
        }
        open ^= paired && quotes(word) % 2 == 1;
    }
    let mut lines: Vec<String> = vec![];
    for word in &words {
        match lines.last_mut() {
            Some(line) if width(line) + 1 + width(word) <= columns => {
                line.push(' ');
                line.push_str(word);
            }
            _ => lines.push(word.into()),
        }
    }
    lines
}

/// As many of these names as fit in this many columns, the first in any case, and how many more
/// there are: `a, b and 12 more`.
pub fn fit(names: &[String], room: usize) -> String {
    let said = |n: usize| match names.len() - n {
        0 => names.join(", "),
        more => format!("{} and {more} more", names[..n].join(", ")),
    };
    // Those that fit by themselves, before the words that say how many are left out.
    let mut wide = 0;
    let some = names.iter().take_while(|n| {
        wide += width(n) + 2;
        wide <= room + 2
    });
    let most = some.count().max(1).min(names.len());
    (1..=most).rev().map(said).find(|s| width(s) <= room).unwrap_or_else(|| said(names.len().min(1)))
}

/// Filled up with spaces to this many columns.
pub fn pad(s: &str, columns: usize) -> String {
    format!("{s}{}", " ".repeat(columns.saturating_sub(width(s))))
}

/// How wide the widest cell of each column is.
pub fn widths(rows: &[Vec<String>]) -> Vec<usize> {
    let wide = |i: usize| rows.iter().filter_map(|r| r.get(i)).map(|c| width(c)).max().unwrap_or(0);
    (0..rows.iter().map(Vec::len).max().unwrap_or(0)).map(wide).collect()
}

/// Rows in columns, each as wide as its widest cell. A column that is empty in every row is left out.
pub fn table(rows: &[Vec<String>]) -> String {
    let widths = widths(rows);
    let line = |r: &Vec<String>| {
        let cells: Vec<String> = r.iter().zip(&widths).filter(|(_, w)| **w > 0).map(|(c, w)| pad(c, *w)).collect();
        cells.join("  ").trim_end().to_string()
    };
    rows.iter().map(line).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "sh2_29cf17ab0011223344556677889900aabbccddeeff00112233445566778899aa";

    #[test]
    fn the_same_words_with_color_and_without() {
        let (plain, color) = (Look::default(), Look { color: true, me: Some("human:ada".into()), ..Look::default() });
        assert_eq!(plain.version(V), "fluent-oasis 29cf17");
        assert_eq!(color.version(V), "\x1b[38;5;71m■\x1b[39m fluent-oasis \x1b[2m29cf17\x1b[22m");
        assert_eq!((plain.version("(empty)"), plain.done("dev")), ("(empty)".into(), "✓ dev".into()));
        assert_eq!((plain.who("human:ada"), color.who("human:ada"), color.who("agent:claude")), ("ada".into(), "you".into(), "agent:claude".into()));
        assert_eq!(color.who("agent:\x1b[31mclaude"), "agent:\\u001b[31mclaude");
        assert_eq!(plain.signed('-', "GET /old"), "- GET /old");
        assert_eq!(color.dim(""), "");
    }

    #[test]
    fn a_command_names_a_branch_that_it_would_not_take_by_itself() {
        let on = |here: Option<&str>, branch: &str| Look { branch: here.map(str::to_string), ..Look::default() }.on(branch);
        assert_eq!([on(None, "main"), on(None, "louder")], ["", " --on louder"]);
        assert_eq!([on(Some("louder"), "main"), on(Some("louder"), "louder")], [" --on main", ""]);
    }

    #[test]
    fn times_are_told_as_people_do() {
        let then = parse_iso("2026-11-12T10:00:00.000Z").unwrap();
        let after = |minutes: i64| ago(minutes * 60_000, then);
        assert_eq!([after(-3), after(0), after(59), after(60), after(1439)], ["just now", "just now", "59 min ago", "1 h ago", "23 h ago"]);
        assert_eq!([after(1440), after(43_199), after(43_200)], ["1 d ago", "29 d ago", "12 November 2026"]);
        assert_eq!(Look::default().ago("some day"), "some day");
    }

    #[test]
    fn columns_are_as_wide_as_a_terminal_shows_them() {
        assert_eq!((width("héllo"), width("\x1b[1mdev\x1b[22m"), width("今日は"), width("e\u{301}")), (5, 3, 6, 1));
        assert_eq!((cut("Greet people", 12), cut("Greet people", 8), cut("今日は", 4)), ("Greet people".into(), "Greet p…".into(), "今…".into()));
        let rows = [vec!["\x1b[1ma\x1b[22m".to_string(), String::new(), "x".into()], vec!["bcd".into(), String::new(), "y".into()]];
        assert_eq!(table(&rows), "\x1b[1ma\x1b[22m    x\nbcd  y");
    }

    #[test]
    fn long_text_is_broken_between_words() {
        let lines = |columns: usize| wrap("sends Note.text to https://chat.example", columns);
        assert_eq!(lines(40), ["sends Note.text to https://chat.example"]);
        assert_eq!(lines(38), ["sends Note.text to", "https://chat.example"]);
        assert_eq!(lines(10), ["sends", "Note.text", "to", "https://chat.example"]);
        assert_eq!(wrap("", 10), [""]);
        // A command stays in one piece, if need be on a line that a terminal breaks by itself.
        assert_eq!(wrap("promote it with `--grant 'Clock, Db'`, which", 22), ["promote it with", "`--grant 'Clock, Db'`,", "which"]);
        assert_eq!(wrap("say `a b c d e f` now", 8), ["say", "`a b c d e f`", "now"]);
        assert_eq!(wrap("one ` alone is no quote", 9), ["one `", "alone is", "no quote"]);
    }

    #[test]
    fn a_line_in_parts_goes_on_under_itself() {
        let parts: [(Paint, &str); 3] = [(Look::dim, "Note.text is"), (Look::usual, " "), (Look::red, "\"some long text\"")];
        let at = |columns: Option<usize>, color: bool| Look { color, columns, ..Look::default() }.flow(4, &parts);
        assert_eq!(at(None, false), ["    Note.text is \"some long text\""]);
        assert_eq!(at(Some(30), false), ["    Note.text is \"some long", "      text\""]);
        assert_eq!(at(Some(30), true), ["    \x1b[2mNote.text is\x1b[22m \x1b[31m\"some long\x1b[39m", "      \x1b[31mtext\"\x1b[39m"]);
        assert_eq!(Look::default().flow(2, &[]), ["  "]);
    }

    #[test]
    fn each_part_of_a_view_is_beside_its_word() {
        let look = Look { columns: Some(40), ..Look::default() };
        let parts = vec![("Grants", vec!["Db".to_string()]), ("Secrets", vec![]), ("Approvals", vec!["one".into(), "two".into()])];
        assert_eq!(look.labelled(parts), ["  Grants     Db", "  Approvals  one", "             two"]);
        assert_eq!((look.of_part().columns, Look::default().of_part().columns), (Some(27), None));
    }

    #[test]
    fn as_many_names_as_fit_in_a_line() {
        let names: Vec<String> = ["home", "notes.add", "notes.all", "app.router"].map(String::from).into();
        let at = |columns: usize| Look { columns: Some(columns), ..Look::default() }.names(&names, 2);
        assert_eq!(at(40), "home, notes.add, notes.all, app.router");
        assert_eq!(at(39), "home, notes.add, notes.all and 1 more");
        assert_eq!((at(28), at(5)), ("home, notes.add and 2 more".into(), "home and 3 more".into()));
        assert_eq!((Look::default().names(&names[..1], 2), Look::default().names(&[], 2)), ("home".into(), String::new()));
        let many: Vec<String> = (0..5000).map(|i| format!("pages.page{i}")).collect();
        let said = Look::default().names(&many, 4);
        assert!(said.ends_with(" more") && (80..=96).contains(&said.len()), "{said}");
    }
}
