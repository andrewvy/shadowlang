//! Diagnostics render exactly as recorded
//! (`rust/corpus/render.json`, frozen: see rust/corpus/README.md).

use serde_json::Value;
use shadow_lang::diagnostics::{RenderOpts, explain, explain_index, next_step, render_all, render_warnings, to_diag};

/// The corpus ends a refused edit with "patch rejected: 1 definition failed to check; nothing was written".
fn with_newer_title(want: &str) -> String {
    want.replace("patch rejected: ", "").replace("; nothing was written", "; nothing was saved")
}

#[test]
fn render_matches_the_corpus() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/render.json");
    let corpus: Value =
        serde_json::from_str(&std::fs::read_to_string(path).expect("rust/corpus/render.json (a frozen fixture, see rust/corpus/README.md)")).unwrap();
    let mut bad: Vec<String> = vec![];
    let mut n = 0;
    for c in corpus["errors"].as_array().unwrap() {
        n += 1;
        let src = c["source"].as_str();
        let opts = RenderOpts { source: src, file: Some("input.shd"), ..Default::default() };
        let got = render_all(&c["diag"], &opts);
        let want = with_newer_title(c["rendered"].as_str().unwrap());
        if got != want {
            bad.push(format!("--- want\n{want}\n--- got\n{got}"));
        }
        if let Some(col) = c.get("colored").and_then(|v| v.as_str()).map(with_newer_title) {
            let got = render_all(&c["diag"], &RenderOpts { color: true, ..opts.clone() });
            if got != col {
                bad.push(format!("--- want (color)\n{col}\n--- got\n{got}"));
            }
        }
        let d = to_diag(&c["diag"]);
        let first = d.get("errors").and_then(|e| e.as_array()).and_then(|e| e.first()).cloned().unwrap_or(d.clone());
        let next = next_step(&first);
        if next != c["next"].as_str().unwrap() {
            bad.push(format!("next: want {:?} got {next:?}", c["next"]));
        }
    }
    for w in corpus["warnings"].as_array().unwrap() {
        n += 1;
        let ws = w["warnings"].as_array().unwrap();
        let opts = RenderOpts { source: w["source"].as_str(), file: Some("input.shd"), color: w["color"].as_bool().unwrap(), ..Default::default() };
        let got = render_warnings(ws, &opts, w["fixable"].as_str());
        if got != w["rendered"].as_str().unwrap() {
            bad.push(format!("--- want (warnings)\n{}\n--- got\n{got}", w["rendered"].as_str().unwrap()));
        }
        for (x, want) in ws.iter().zip(w["next"].as_array().unwrap()) {
            let got = next_step(&to_diag(x));
            if got != want.as_str().unwrap() {
                bad.push(format!("warning next: want {want:?} got {got:?}"));
            }
        }
    }
    for e in corpus["explains"].as_array().unwrap() {
        let got = explain(e[0].as_str().unwrap());
        // S0332 says more since `resume` may also come mid-clause (`let rest = resume(v); ...`),
        // which came after the corpus was written. Its title is unchanged.
        if e[0] == "S0332" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0332: `resume` out of place\n\n") || !got.contains("let rest = resume(());") {
                bad.push(format!("explain S0332: got {got:?}"));
            }
            continue;
        }
        // S0110 says more of attributes, since `${..}` in their quotes and names like `className`
        // are refused.
        if e[0] == "S0110" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0110: markup does not parse\n\n") || !got.contains("quoted text, which is taken as it stands") {
                bad.push(format!("explain S0110: got {got:?}"));
            }
            continue;
        }
        // S0202 says that a signal, an origin, an asset and a trait are no types, and S0310 that a type
        // doesn't name itself in an effect of its own functions. Both were taken before.
        if e[0] == "S0202" || e[0] == "S0310" {
            let want = e[1].as_str().unwrap_or_default();
            let got = got.unwrap_or_default();
            let more = if e[0] == "S0202" { "A signal, an origin and an asset are values" } else { "but not in an effect of its own functions" };
            if !got.starts_with(want.trim_end_matches('.')) || !got.contains(more) {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0102 and S0201 describe `use` imports, which came after the corpus said there were none.
        if e[0] == "S0102" || e[0].as_str().is_some_and(|c| c.eq_ignore_ascii_case("S0201")) {
            let want = e[1].as_str().unwrap_or_default();
            let got = got.unwrap_or_default();
            let title = want.split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("`use`") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0321: `Encode` and `Decode` came later, and with them what an opaque type has.
        if e[0] == "S0321" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0321: no impl of a trait for a type\n\n") || !got.contains("An opaque type has only what its own module says") {
                bad.push(format!("explain S0321: got {got:?}"));
            }
            continue;
        }
        // S0323: a type that holds one with an impl needed its own then, and now uses that one.
        if e[0] == "S0323" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0323: impl does not match its trait\n\n") || !got.contains("with the impls of the types inside") {
                bad.push(format!("explain S0323: got {got:?}"));
            }
            continue;
        }
        // S0306: the arms of a match are looked at together, also inside of what they name.
        if e[0] == "S0306" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0306: non-exhaustive match\n\n") || !got.contains("`Ok(true)`, `Ok(false)` and `Err(e)` take every") {
                bad.push(format!("explain S0306: got {got:?}"));
            }
            continue;
        }
        // For the same reason more arms are never reached.
        if e[0] == "unreachable_pattern" {
            let got = got.unwrap_or_default();
            if !got.contains("Low is unreachable") || !got.contains("Nor does one that the earlier arms together leave nothing for") {
                bad.push(format!("explain unreachable_pattern: got {got:?}"));
            }
            continue;
        }
        // S0311: a type can take effects, which only a function could then.
        if e[0] == "S0311" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0311: type parameter\n\n") || !got.contains("A type that holds functions can take effects too") {
                bad.push(format!("explain S0311: got {got:?}"));
            }
            continue;
        }
        // S0330, S0402 and S0403 named `Email` and `Payments` as examples of granted effects;
        // they are libraries now (on `Http.send`), so the texts name `Net` or `Db` instead.
        if ["S0330", "S0402", "S0403"].iter().any(|c| e[0] == *c) {
            let want = e[1].as_str().unwrap_or_default();
            let got = got.unwrap_or_default();
            let title = want.split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || got.contains("Email") || got.contains("Payments") || got == want {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0205 is also for the names of a pattern.
        if e[0] == "S0205" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0205: duplicate name\n\n") || !got.contains("Each name in a patch must be unique") {
                bad.push(format!("explain S0205: got {got:?}"));
            }
            continue;
        }
        // S0405's example called `Http.fetch`, which `Http.read` replaced.
        if e[0] == "S0405" {
            let want = e[1].as_str().unwrap_or_default();
            let got = got.unwrap_or_default();
            let title = want.split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || got.contains("Http.fetch") || !got.contains("Http.read") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // A command waits for the approval itself now (S0606).
        if e[0] == "S0606" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("--wait") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // The trust log says which branches need approvals too (S0607), and a Hub asks for them there (S0608).
        if e[0] == "S0607" || e[0] == "S0608" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("need approvals") && !got.contains("needs approvals") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // A promotion takes the grants it needs along (S0702).
        if e[0] == "S0702" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("shadow promote <env> --grant") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // An environment can have other limits (S0703).
        if e[0] == "S0703" {
            let got = got.unwrap_or_default();
            if !got.starts_with(e[1].as_str().unwrap_or_default()) || !got.contains("shadow env set <env> --request-steps") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0501 was only for edits that name their base. A file that is saved is compared too, and
        // its title says what happened.
        if e[0] == "S0501" {
            let got = got.unwrap_or_default();
            if !got.starts_with("S0501: changed in the meantime\n\n") || !got.contains("`shadow pull <file>`") {
                bad.push(format!("explain S0501: got {got:?}"));
            }
            continue;
        }
        // S0502 said that only patches that commute merge. Two changes to one definition go
        // together by now where they touch different spots.
        if e[0] == "S0502" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("where they touch different spots") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0100 likened the syntax to that of other languages; it shows the same code without that.
        if e[0] == "S0100" {
            let want = e[1].as_str().unwrap_or_default().replace("Shadowlang syntax is close to TypeScript and Rust:", "Definitions look like this:");
            if got.as_deref() != Some(want.as_str()) {
                bad.push(format!("explain {}: want {want:?} got {got:?}", e[0]));
            }
            continue;
        }
        // S0909 said that libraries can't hold tables; they can, under their own name.
        if e[0] == "S0909" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("shadow lib name") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0902 is also for the libraries that a release brings along.
        if e[0] == "S0902" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("brings along") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0908: a merge can't take a library away either.
        if e[0] == "S0908" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("A merge can't take it away either") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0910: the names under the alias have to be free too.
        if e[0] == "S0910" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("no names of its own under it") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0610 also says what goes on while a Hub doesn't answer.
        if e[0] == "S0610" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("servers go on with the version that they have") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0304: a literal gives a field that has a default too.
        if e[0] == "S0304" {
            let got = got.unwrap_or_default();
            if !got.starts_with(e[1].as_str().unwrap_or_default()) || !got.contains("`#[default(..)]`") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        // S0322 is also for two libraries that bring an impl for a type of a third.
        if e[0] == "S0322" {
            let got = got.unwrap_or_default();
            let title = e[1].as_str().unwrap_or_default().split("\n\n").next().unwrap_or_default();
            if !got.starts_with(title) || !got.contains("takes the place of both") {
                bad.push(format!("explain {}: got {got:?}", e[0]));
            }
            continue;
        }
        if got.as_deref() != e[1].as_str() {
            bad.push(format!("explain {}: want {:?} got {got:?}", e[0], e[1]));
        }
    }
    // S0406 (a job must be a named function) and S0108 (a bad `\u` escape in text) and S0407 (a recipe) came after the
    // corpus was written; the doc errors and lints (S1001, S1002, stale_docs,
    // missing_docs, deprecated) came after the reference, and so did endless_recursion, constructor_as_name, division_as_comment, name_in_text, unused_result, shadowed_impl, whole_table, imports and `pub` (S0911-S0916),
    // an opaque type with two owners (S0917), rows a release leaves behind (S0918), the limits on nesting, numbers and types (S0109, S0112, S0315), characters that nobody sees (S0113), conflicts in a file (S0114), names that mean something else (S0206), the rules on which handler an effect goes to (S0333-S0337),
    // labels on types that need or can't have one (S0344, S0345), secrets that would leave the server (S0346), rows without a label (S0347), what a secret decides (S0348), code that calls a test (S0408), islands (S0409),
    // new code that uses an old version (S0507), a change someone rejected (S0611), and what a newer version made (S0612).
    let index: String = explain_index()
        .lines()
        .filter(|l| {
            !l.contains("S0406")
                && ![
                    "S0109", "S0112", "S0113", "S0114", "S0206", "S0315", "S0328", "S0333", "S0334", "S0335", "S0336", "S0337", "S0344", "S0345", "S0346",
                    "S0347", "S0348", "S0408", "S0409", "S0507", "S0611", "S0612", "S0911", "S0912", "S0913", "S0914", "S0915", "S0916", "S0917", "S0918",
                ]
                .iter()
                .any(|c| l.starts_with(c))
                && !l.contains("S0108")
                && !l.contains("S0407")
                && !l.starts_with("S100")
                && !l.contains("stale_docs")
                && !l.contains("missing_docs")
                && !l.starts_with("deprecated ")
                && !l.starts_with("unused_import ")
                && !l.starts_with("endless_recursion ")
                && !l.starts_with("constructor_as_name ")
                && !l.starts_with("division_as_comment ")
                && !l.starts_with("name_in_text ")
                && !l.starts_with("unused_result ")
                && !l.starts_with("shadowed_impl ")
                && !l.starts_with("whole_table ")
        })
        .map(|l| format!("{l}\n").replace("S0501  changed in the meantime", "S0501  stale base"))
        .collect();
    let index = if explain_index().ends_with('\n') { index } else { index.trim_end_matches('\n').to_string() };
    if index != corpus["index"].as_str().unwrap() {
        bad.push("explain index differs".into());
    }
    for b in bad.iter().take(4) {
        eprintln!("{b}\n");
    }
    assert!(bad.is_empty(), "{} of {n} renderings differ", bad.len());
}
