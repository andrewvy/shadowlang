//! Line diffs of a definition's source, for reviewing a merge request: which lines were kept,
//! removed or added, and, for a removed line that an added line rewrites, which words changed
//! on each side.
//!
//! Lines are matched by a longest common subsequence, after the lines both sides start and end
//! with are set aside. A line that only moved in or out counts as kept, and shows as it is now:
//! source is printed one way, so its indentation says how deep it is and nothing else. In a run
//! of changed lines the removed lines come first, then the added ones. Each removed line is
//! paired with at most one added line of its run, in order, when the two are alike enough
//! (`ALIKE`); a pair gets `parts` on both lines. Lines without a partner have none: the whole
//! line is new or gone.

use serde::Serialize;

/// Lines of a definition compared line by line; longer ones show as replaced.
const MAX_DIFF_LINES: usize = 2_000;
/// Removed × added lines in one run that are paired by likeness; a larger run pairs in order.
const MAX_PAIRING: usize = 400;
/// Words of a line compared word by word; a longer line shows whole.
const MAX_WORDS: usize = 400;
/// How much of two lines must be kept (by characters) for them to be shown as one rewritten.
const ALIKE: f64 = 0.5;

/// One line of a definition's source: `op` " " kept, "-" removed, "+" added.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Line {
    pub op: String,
    pub text: String,
    /// For a removed or added line that rewrites another: its text in pieces, each changed or
    /// not (empty for every other line).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<Part>,
}

/// A piece of a rewritten line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Part {
    pub text: String,
    /// Removed (on a "-" line) or added (on a "+" line), rather than kept.
    pub changed: bool,
}

fn line(op: &str, text: &str) -> Line {
    Line { op: op.into(), text: text.into(), parts: vec![] }
}

/// Lines of two texts, marked kept, removed or added, with the words that changed on lines
/// that rewrite one another.
pub fn line_diff(a: &str, b: &str) -> Vec<Line> {
    let d = compare(a, b, true);
    // Texts that differ only in how far lines are set in: that is the change, so show it.
    if a != b && d.iter().all(|l| l.op == " ") { compare(a, b, false) } else { d }
}

/// `moved`: a line at another depth is the same line.
fn compare(a: &str, b: &str, moved: bool) -> Vec<Line> {
    let x: Vec<&str> = a.lines().collect();
    let y: Vec<&str> = b.lines().collect();
    let pre = x.iter().zip(&y).take_while(|(p, q)| p == q).count();
    let suf = x[pre..].iter().rev().zip(y[pre..].iter().rev()).take_while(|(p, q)| p == q).count();
    let (xm, ym) = (&x[pre..x.len() - suf], &y[pre..y.len() - suf]);
    let mut out: Vec<Line> = x[..pre].iter().map(|l| line(" ", l)).collect();
    let middle = if xm.len() > MAX_DIFF_LINES || ym.len() > MAX_DIFF_LINES {
        xm.iter().map(|l| line("-", l)).chain(ym.iter().map(|l| line("+", l))).collect()
    } else {
        common_lines(xm, ym, moved)
    };
    out.extend(runs(middle));
    out.extend(x[x.len() - suf..].iter().map(|l| line(" ", l)));
    out
}

/// What keeping two lines as one is worth: the most when nothing changed, nearly that when the
/// line only moved in or out, and little when such a line holds no word (`}` is alike everywhere).
const SAME: u32 = 10;
const MOVED: u32 = 9;
const MOVED_BRACKET: u32 = 1;

/// The lines both sides have in the same order, worth the most together, and the ones between.
fn common_lines(x: &[&str], y: &[&str], moved: bool) -> Vec<Line> {
    let (n, m) = (x.len(), y.len());
    let bare = |ls: &[&str]| ls.iter().map(|l| l.trim_start().to_string()).collect::<Vec<String>>();
    let (xb, yb) = (bare(x), bare(y));
    let word: Vec<bool> = xb.iter().map(|l| l.contains(|c: char| c.is_alphanumeric())).collect();
    let worth = |i: usize, j: usize| {
        if x[i] == y[j] {
            SAME
        } else if moved && xb[i] == yb[j] {
            if word[i] { MOVED } else { MOVED_BRACKET }
        } else {
            0
        }
    };
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let w = worth(i, j);
            let apart = t[i + 1][j].max(t[i][j + 1]);
            t[i][j] = if w > 0 { apart.max(t[i + 1][j + 1] + w) } else { apart };
        }
    }
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    while i < n && j < m {
        let w = worth(i, j);
        if w > 0 && t[i][j] == t[i + 1][j + 1] + w {
            out.push(line(" ", y[j]));
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            out.push(line("-", x[i]));
            i += 1;
        } else {
            out.push(line("+", y[j]));
            j += 1;
        }
    }
    out.extend(x[i..].iter().map(|l| line("-", l)));
    out.extend(y[j..].iter().map(|l| line("+", l)));
    out
}

/// Each run of changed lines as its removed lines, then its added ones, with rewritten pairs
/// marked word by word.
fn runs(lines: Vec<Line>) -> Vec<Line> {
    let mut out = Vec::with_capacity(lines.len());
    let (mut del, mut add): (Vec<Line>, Vec<Line>) = (vec![], vec![]);
    let flush = |del: &mut Vec<Line>, add: &mut Vec<Line>, out: &mut Vec<Line>| {
        for (i, j) in pairs(del, add) {
            let (p, q) = word_parts(&del[i].text, &add[j].text);
            del[i].parts = p;
            add[j].parts = q;
        }
        out.append(del);
        out.append(add);
    };
    for l in lines {
        match l.op.as_str() {
            "-" => del.push(l),
            "+" => add.push(l),
            _ => {
                flush(&mut del, &mut add, &mut out);
                out.push(l);
            }
        }
    }
    flush(&mut del, &mut add, &mut out);
    out
}

/// Which removed line rewrites into which added line: pairs in order, each alike enough,
/// chosen to keep the most text.
fn pairs(del: &[Line], add: &[Line]) -> Vec<(usize, usize)> {
    let (n, m) = (del.len(), add.len());
    if n == 0 || m == 0 {
        return vec![];
    }
    if n * m > MAX_PAIRING {
        return (0..n.min(m)).filter(|&i| likeness(&del[i].text, &add[i].text) >= ALIKE).map(|i| (i, i)).collect();
    }
    let like: Vec<Vec<f64>> = del.iter().map(|d| add.iter().map(|a| likeness(&d.text, &a.text)).collect()).collect();
    // best[i][j]: the most likeness pairing del[i..] with add[j..] can keep.
    let mut best = vec![vec![0f64; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            let take = if like[i][j] >= ALIKE { like[i][j] + best[i + 1][j + 1] } else { 0.0 };
            best[i][j] = best[i + 1][j].max(best[i][j + 1]).max(take);
        }
    }
    let (mut i, mut j, mut out) = (0, 0, vec![]);
    while i < n && j < m {
        if like[i][j] >= ALIKE && best[i][j] == like[i][j] + best[i + 1][j + 1] {
            out.push((i, j));
            i += 1;
            j += 1;
        } else if best[i][j] == best[i + 1][j] {
            i += 1;
        } else {
            j += 1;
        }
    }
    out
}

/// A line's words, spaces and other characters, each its own piece.
fn words(s: &str) -> Vec<&str> {
    let mut out = vec![];
    let mut start = 0;
    // Anything outside ASCII joins the word it is in, so a piece never splits a character
    // made of several code points (an accent, an emoji sequence).
    let class = |c: char| {
        if c.is_alphanumeric() || c == '_' || (!c.is_ascii() && !c.is_whitespace()) {
            0
        } else if c.is_whitespace() {
            1
        } else {
            2
        }
    };
    let mut prev: Option<u8> = None;
    for (i, c) in s.char_indices() {
        let k = class(c);
        if let Some(p) = prev
            && (p != k || k == 2)
        {
            out.push(&s[start..i]);
            start = i;
        }
        prev = Some(k);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Which words of each side are kept: what both start and end with, and a longest common
/// subsequence of the words between.
fn kept(a: &[&str], b: &[&str]) -> (Vec<bool>, Vec<bool>) {
    let pre = a.iter().zip(b).take_while(|(p, q)| p == q).count();
    let suf = a[pre..].iter().rev().zip(b[pre..].iter().rev()).take_while(|(p, q)| p == q).count();
    let (am, bm) = (&a[pre..a.len() - suf], &b[pre..b.len() - suf]);
    let (n, m) = (am.len(), bm.len());
    let mut t = vec![vec![0u32; m + 1]; n + 1];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i][j] = if am[i] == bm[j] { t[i + 1][j + 1] + 1 } else { t[i + 1][j].max(t[i][j + 1]) };
        }
    }
    let (mut ka, mut kb) = (vec![true; a.len()], vec![true; b.len()]);
    ka[pre..pre + n].iter_mut().for_each(|k| *k = false);
    kb[pre..pre + m].iter_mut().for_each(|k| *k = false);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if am[i] == bm[j] {
            ka[pre + i] = true;
            kb[pre + j] = true;
            i += 1;
            j += 1;
        } else if t[i + 1][j] >= t[i][j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    (ka, kb)
}

/// How much of two lines is kept, by characters, leading spaces aside: 0 (nothing) to 1.
fn likeness(a: &str, b: &str) -> f64 {
    let (a, b) = (a.trim(), b.trim());
    let total = a.len() + b.len();
    if total == 0 {
        return 1.0;
    }
    let (wa, wb) = (words(a), words(b));
    if wa.len() > MAX_WORDS || wb.len() > MAX_WORDS {
        return 0.0;
    }
    let (ka, _) = kept(&wa, &wb);
    let same: usize = wa.iter().zip(&ka).filter(|(_, k)| **k).map(|(w, _)| w.len()).sum();
    2.0 * same as f64 / total as f64
}

/// Both lines in pieces, changed or kept.
fn word_parts(a: &str, b: &str) -> (Vec<Part>, Vec<Part>) {
    let (wa, wb) = (words(a), words(b));
    if wa.len() > MAX_WORDS || wb.len() > MAX_WORDS {
        return (vec![], vec![]);
    }
    let (ka, kb) = kept(&wa, &wb);
    (pieces(&wa, &ka), pieces(&wb, &kb))
}

/// Words joined into pieces. Kept spaces or a kept single character between two changes
/// count as changed, so a change reads as one stretch rather than a scatter.
fn pieces(ws: &[&str], kept: &[bool]) -> Vec<Part> {
    let mut changed: Vec<bool> = kept.iter().map(|k| !k).collect();
    // How far a line is set in isn't what changed about it.
    if ws.first().is_some_and(|w| w.trim().is_empty()) {
        changed[0] = false;
    }
    let mut i = 0;
    while i < ws.len() {
        if changed[i] {
            i += 1;
            continue;
        }
        let start = i;
        while i < ws.len() && !changed[i] {
            i += 1;
        }
        let gap: String = ws[start..i].concat();
        let between = start > 0 && i < ws.len();
        if between && (gap.trim().is_empty() || gap.chars().count() == 1) {
            changed[start..i].iter_mut().for_each(|c| *c = true);
        }
    }
    // Spaces at either end of a change show as kept: only the words are marked.
    let mut i = 0;
    while i < ws.len() {
        let start = i;
        while i < ws.len() && changed[i] == changed[start] {
            i += 1;
        }
        let run = start..i;
        if changed[start] && ws[run.clone()].iter().any(|w| !w.trim().is_empty()) {
            for k in run.clone().take_while(|&k| ws[k].trim().is_empty()) {
                changed[k] = false;
            }
            for k in run.rev().take_while(|&k| ws[k].trim().is_empty()) {
                changed[k] = false;
            }
        }
    }
    let mut out: Vec<Part> = vec![];
    for (w, c) in ws.iter().zip(changed) {
        match out.last_mut() {
            Some(p) if p.changed == c => p.text.push_str(w),
            _ => out.push(Part { text: (*w).to_string(), changed: c }),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(ls: &[Line]) -> Vec<String> {
        ls.iter()
            .map(|l| {
                let body = if l.parts.is_empty() {
                    l.text.clone()
                } else {
                    l.parts.iter().map(|p| if p.changed { format!("[{}]", p.text) } else { p.text.clone() }).collect()
                };
                format!("{}{}", l.op, body)
            })
            .collect()
    }

    #[test]
    fn a_rewritten_line_marks_only_the_words_that_changed() {
        let d = line_diff("fn f(): Int {\n  total + 1\n}", "fn f(): Int {\n  total + 10\n}");
        assert_eq!(shown(&d), [" fn f(): Int {", "-  total + [1]", "+  total + [10]", " }"]);
        // Every piece put together is the line again.
        for l in &d {
            if !l.parts.is_empty() {
                assert_eq!(l.parts.iter().map(|p| p.text.as_str()).collect::<String>(), l.text);
            }
        }
    }

    #[test]
    fn removed_lines_come_before_added_ones_and_unlike_lines_stay_whole() {
        let d = line_diff("a\nlet x = old(1)\nb", "a\nlet x = new(1)\nlog(\"hello there\")\nb");
        assert_eq!(shown(&d), [" a", "-let x = [old](1)", "+let x = [new](1)", "+log(\"hello there\")", " b"]);
        let d = line_diff("x\ncompletely different\ny", "x\nnothing alike here\ny");
        assert_eq!(shown(&d), [" x", "-completely different", "+nothing alike here", " y"]);
    }

    #[test]
    fn a_line_pairs_with_the_added_line_it_is_most_like() {
        // The first added line is new; the second rewrites the removed one.
        let d = line_diff("  let total = List.sum(prices)", "  log(\"summing\")\n  let total = List.sum(costs)");
        assert_eq!(shown(&d), ["-  let total = List.sum([prices])", "+  log(\"summing\")", "+  let total = List.sum([costs])"]);
    }

    #[test]
    fn what_both_lines_end_with_stays_kept() {
        let d = line_diff("fn area(w: Int): Int {", "fn area(w: Int): Int / {Log} {");
        assert_eq!(shown(&d), ["-fn area(w: Int): Int {", "+fn area(w: Int): Int [/ {Log}] {"]);
    }

    #[test]
    fn a_change_reads_as_one_stretch_across_kept_spaces() {
        let d = line_diff("a b c d", "a x y d");
        assert_eq!(shown(&d), ["-a [b c] d", "+a [x y] d"]);
    }

    #[test]
    fn added_and_removed_definitions_are_all_one_side() {
        assert_eq!(shown(&line_diff("", "fn f() {\n}")), ["+fn f() {", "+}"]);
        assert_eq!(shown(&line_diff("fn f() {\n}", "")), ["-fn f() {", "-}"]);
        assert!(line_diff("same\n", "same\n").iter().all(|l| l.op == " "));
    }

    #[test]
    fn a_line_that_only_moved_in_or_out_is_kept() {
        let before = "fn f(): Int {\n  let a = one();\n  g(a)\n}";
        let after = "fn f(): Int {\n  if on() {\n    let a = one();\n    g(a)\n  } else {\n    0\n  }\n}";
        let d = line_diff(before, after);
        assert_eq!(shown(&d), [" fn f(): Int {", "+  if on() {", "     let a = one();", "     g(a)", "+  } else {", "+    0", "+  }", " }"]);
        // And back: kept lines show as they are now.
        let d = line_diff(after, before);
        assert_eq!(shown(&d), [" fn f(): Int {", "-  if on() {", "   let a = one();", "   g(a)", "-  } else {", "-    0", "-  }", " }"]);
        // A line rewritten at another depth: only its words are marked.
        let d = line_diff("a {\n  let total = sum(prices);\n}", "a {\n  if b {\n      let total = sum(costs);\n  }\n}");
        assert_eq!(shown(&d)[1..4], ["-  let total = sum([prices]);", "+  if b {", "+      let total = sum([costs]);"]);
        // Nothing but depth changed: that shows.
        let d = line_diff("a\n  b", "a\n    b");
        assert_eq!(d.iter().map(|l| l.op.as_str()).collect::<String>(), " -+");
    }

    #[test]
    fn words_split_on_spaces_and_punctuation_and_keep_non_ascii_together() {
        assert_eq!(words("a.b(c, \"día\")"), ["a", ".", "b", "(", "c", ",", " ", "\"", "día", "\"", ")"]);
        assert_eq!(words("x 👍🏽 é"), ["x", " ", "👍🏽", " ", "é"]);
    }

    #[test]
    fn long_definitions_still_diff_past_what_they_share() {
        let body: String = (0..3000).map(|i| format!("  line{i}\n")).collect();
        let a = format!("fn f() {{\n{body}  1\n}}");
        let b = format!("fn f() {{\n{body}  2\n}}");
        let d = line_diff(&a, &b);
        assert_eq!(d.iter().filter(|l| l.op != " ").count(), 2);
    }
}
