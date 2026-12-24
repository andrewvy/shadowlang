//! Replays the edit corpus (`rust/corpus/edits.json`, a frozen fixture:
//! see rust/corpus/README.md): every step must produce the same namespace hash, and every
//! case the same changed names, to-dos and holes, or the same error.
//!
//! Then `shadow fix` on the cases that have something to fix.
//!
//! Builtin effects newer than the corpus (`Config`, `RateLimit`, `CodeStore`, `Objects`, `Seal`, `Test`) are left out of the list of
//! effects in messages before comparing (`without_rust_effects`), and newer builtins and traits out of suggestions and
//! trait lists (`without_rust_builtins`).
//!
//! EDITS_ONLY=<n> runs one case; EDITS_DIFF=<file> writes every mismatch there.

use serde_json::{Map, Value, json};
use shadow_codebase::fix::{FixOptions, line_diff};
use shadow_codebase::{Codebase, EditRequest, NsMap};
use shadow_core::ast::{Def, ExprKind, Type};
use shadow_lang::core::{def_hash, map_expr};
use shadow_lang::print::print_def;
use shadow_store::DirStore;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn corpus() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus")
}

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let p = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &p);
        } else {
            std::fs::copy(e.path(), p).unwrap();
        }
    }
}

/// Spans keep only start and end, as the corpus writer keeps them.
fn clean_spans(v: &Value, key: &str) -> Value {
    match v {
        Value::Array(a) => Value::Array(a.iter().map(|x| clean_spans(x, "")).collect()),
        Value::Object(o) => {
            if key == "span" && o.contains_key("start") {
                let mut m = Map::new();
                m.insert("start".into(), o["start"].clone());
                if let Some(e) = o.get("end").filter(|e| !e.is_null()) {
                    m.insert("end".into(), e.clone());
                }
                return Value::Object(m);
            }
            Value::Object(o.iter().map(|(k, x)| (k.clone(), clean_spans(x, k))).collect())
        }
        x => x.clone(),
    }
}

/// Messages list the builtin effects; the corpus predates `Config`, `RateLimit`, `CodeStore`, `Objects`, `Seal`, `Secrets` or `Test`.
fn without_rust_effects(v: Value) -> Value {
    let s = serde_json::to_string(&v).unwrap();
    if !s.contains("`Config`, ") {
        return v;
    }
    serde_json::from_str(&s.replace("`Config`, `RateLimit`, `CodeStore`, `Objects`, `Seal`, `Secrets`, `Test`, ", "")).unwrap()
}

/// Builtins and traits added in Rust (the HTTP library's phases 1 to 3: `Respond` is phase 3's) show in name suggestions
/// and in the list of traits; the corpus predates both.
fn without_rust_builtins(v: Value) -> Value {
    const NEW: &[&str] = &[
        "HttpError.new",
        "HttpError.badRequest",
        "HttpError.unauthorized",
        "HttpError.forbidden",
        "HttpError.notFound",
        "HttpError.conflict",
        "Response.fromError",
        "Request.bearer",
        "Request.need",
        "Request.decode",
        "Request.decodeQuery",
        "Json.decode",
        "Route.get",
        "Route.post",
        "Route.put",
        "Route.patch",
        "Route.delete",
        "Route.any",
        "Route.with",
        "Router.routes",
        "Router.nest",
        "Router.merge",
        "Router.all",
        "Router.handle",
        "Body",
        "Query",
        "Path",
        "FormBody",
        "Extract",
        "Router.layer",
        "Router.fallback",
        "Layer.sameOrigin",
        "Layer.requireHeader",
        "Layer.rateLimit",
        "Layer.rateLimitBy",
        "Layer.timeout",
        "Layer.requestId",
        "Log.warn",
        "Log.error",
        "Log.infoWith",
        "Log.warnWith",
        "Log.errorWith",
        "Layer.securityHeaders",
        "Layer.etag",
        "Router.limit",
        "Router.cors",
        "Router.images",
        "Limits",
        "Cors",
        "SecurityHeaders",
        "Request.id",
        "RateRule",
        "Text.substring",
        "Text.of",
        "Objects.get",
        "Objects.putIfAbsent",
        "Objects.putIfMatch",
        "Objects.list",
        "Objects.delete",
        "Seal.seal",
        "Seal.open",
        "Secret.map",
        "Secret.equals",
        "Secret.pick",
        "Secrets.get",
        "Secrets.hmacSha256",
        "Secrets.matches",
        "Http.fetchAuth",
        // The HTTP client: Http.read (in place of Http.get and Http.fetch), requests built on purpose, credentials.
        "Http.read",
        "Origin.parse",
        "Auth",
        "Auth.bearer",
        "Auth.basic",
        "Auth.header",
        "Auth.query",
        "HttpFailure",
        "TimedOut",
        "Unreachable",
        "UnknownHost",
        "TlsFailed",
        "TooLarge",
        "Blocked",
        "Request.get",
        "Request.post",
        "Request.put",
        "Request.patch",
        "Request.delete",
        "Request.head",
        "Request.withBody",
        "Request.withJson",
        "Request.withFormField",
        "Request.withQuery",
        "Request.withBytes",
        "Request.withTimeout",
        "Request.withAuth",
        "Request.bodyBytes",
        "Request.headerNames",
        "Request.queryAll",
        "Request.formAll",
        "Request.file",
        "Request.fileBytes",
        // Request bodies read as they arrive.
        "Request.readStream",
        "Request.readForm",
        "Files.receive",
        "FormPart",
        "FormField",
        "FileStart",
        "FilePart",
        "FileEnd",
        "Response.bodyBytes",
        "Response.headerNames",
        "Response.headerValues",
        "Response.isOk",
        "Response.bytes",
        "Response.redirectWith",
        "Response.decode",
        "Secrets.hmac",
        "Secrets.deriveHmac",
        // Streaming: answers read and written in parts.
        "Http.readStream",
        "Http.sendStream",
        "Step",
        "Continue",
        "Stop",
        "Response.stream",
        "Stream",
        "Stream.write",
        "Stream.writeBytes",
        "Stream.event",
        "ServerEvent",
        "EventDecoder",
        "EventDecoder.new",
        "EventDecoder.feed",
        "DecodedEvents",
        "Signing.newKey",
        "Signing.publicKey",
        "Signing.sign",
        "Signing.verify",
        "Signing.sshsig",
        "Sshsig.verify",
        "Json.object",
        "Json.canonical",
        "Json.without",
        "Hash.of",
        "Hash.matches",
        "Trust.verify",
        "Trust.checkSig",
        "Records.verify",
        "Records.keyPath",
        "Records.hash",
        "StoredObject",
        "ObjectPage",
        "Field",
        "TableRow",
        "Field.get",
        "Field.set",
        "Field.update",
        "Field.then",
        "Field.path",
        "Field.cell",
        "Field.values",
        "Column",
        "Field.attach",
        "Field.attributes",
        "Attached",
        "Attributes",
        "FieldAttribute",
        "Table.query",
        "Table.queryCount",
        "Asset",
        "Image",
        "Css",
        "Js",
        "Font",
        "File",
        "Asset.url",
        "Asset.size",
        "Asset.mediaType",
        "Asset.sha256",
        "Asset.width",
        "Asset.height",
        "Derived",
        "Derived.of",
        "Derived.key",
        "Island.of",
        "Derived.url",
        "Derive.get",
        "Asset.text",
        "Asset.fromFile",
        "Css.of",
        "Js.of",
        "Pixels",
        "Image.decode",
        "Image.encode",
        "Image.resize",
        "Image.crop",
        "Image.width",
        "Image.height",
        "Socket",
        "Net.connect",
        "Net.send",
        "Net.recv",
        "Net.startTls",
        "Net.close",
        "Table.ref",
        "TableRef",
        "TableRule",
        "Table.atomic@1",
        "Table.attempt",
        "DbRow",
        "DbExpect",
        "DbThen",
        "DbChange",
        "DbKey",
        "DbValue",
        "DbPlan",
        "Db.read",
        "Db.write",
        "Bytes.readInt",
        "Bytes.readUint",
        "Bytes.ofInt",
        "Bytes.ofUint",
        "Bytes.join",
        "Bytes.find",
    ];
    fn walk(v: Value) -> Value {
        match v {
            Value::Object(o) => Value::Object(
                o.into_iter()
                    .map(|(k, x)| match (k.as_str(), x) {
                        ("suggestions", Value::Array(a)) => {
                            (k, Value::Array(a.into_iter().filter(|s| !s.as_str().is_some_and(|s| NEW.contains(&s))).collect()))
                        }
                        (_, x) => (k, walk(x)),
                    })
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.into_iter().map(walk).collect()),
            Value::String(s) => Value::String(
                s.replace("`Form`, `Decode`, `Encode`, `Handler`, `Respond`, `Extract`", "`Form`")
                    .replace("`AttributeValue`, `ToText`, ", "`AttributeValue`, ")
                    .replace("`Hash`, `Column`, `FieldAttribute`, `Attributes`, ", "`Hash`, "),
            ),
            x => x,
        }
    }
    walk(v)
}

/// A name that now has a close newer builtin (`url` and `Asset.url`, `key` and `Derived.key`) gets that builtin as
/// its help, where the corpus has the generic help. Everything else must match.
fn newer_help(got: &Value, want: &Value) -> bool {
    let newer = got["error"]["help"].as_array().is_some_and(|h| {
        !h.is_empty()
            && h.iter().all(|e| {
                e["edits"]
                    .as_array()
                    .is_some_and(|es| es.iter().all(|x| x["text"].as_str().is_some_and(|t| t.starts_with("Asset.") || t.starts_with("Derived."))))
            })
    });
    let (mut g, mut w) = (got.clone(), want.clone());
    if newer {
        g["error"]["help"] = Value::Null;
        w["error"]["help"] = Value::Null;
    }
    // Suggestions are capped at three: a newer builtin that took a place (and was then left out
    // of what is compared) pushed the last one off.
    let (gs, ws) = (g["error"]["suggestions"].as_array().cloned(), w["error"]["suggestions"].as_array().cloned());
    let pushed = matches!((&gs, &ws), (Some(gs), Some(ws)) if ws.len() == gs.len() + 1 && ws.starts_with(gs));
    if pushed {
        g["error"]["suggestions"] = w["error"]["suggestions"].clone();
    }
    (newer || pushed) && g == w
}

/// `\r` in text is a carriage return now; the corpus read it as `r`. A definition
/// whose text holds one prints and hashes differently on purpose, so it is left out of both sides.
fn without_cr_escapes(mut got: Value, mut want: Value) -> (Value, Value) {
    let cr: Vec<String> = got["printed"]
        .as_object()
        .map(|m| m.iter().filter(|(_, p)| p.as_str().is_some_and(|p| p.contains("\\r"))).map(|(n, _)| n.clone()).collect())
        .unwrap_or_default();
    for v in [&mut got, &mut want] {
        for k in ["printed", "changed"] {
            if let Some(m) = v[k].as_object_mut() {
                m.retain(|n, _| !cr.contains(n));
            }
        }
    }
    (got, want)
}

/// `want` with each `suggestions` list cut to `got`'s where `got`'s is a shorter start of it.
fn fit_suggestions(want: Value, got: &Value) -> Value {
    match (want, got) {
        (Value::Object(w), Value::Object(g)) => Value::Object(
            w.into_iter()
                .map(|(k, x)| {
                    let x = match (k.as_str(), x, g.get(&k)) {
                        ("suggestions", Value::Array(a), Some(Value::Array(b))) if b.len() < a.len() && a[..b.len()] == b[..] => Value::Array(b.clone()),
                        (_, x, Some(gx)) => fit_suggestions(x, gx),
                        (_, x, None) => x,
                    };
                    (k, x)
                })
                .collect(),
        ),
        (Value::Array(w), Value::Array(g)) => Value::Array(
            w.into_iter()
                .enumerate()
                .map(|(i, x)| match g.get(i) {
                    Some(gx) => fit_suggestions(x, gx),
                    None => x,
                })
                .collect(),
        ),
        (w, _) => w,
    }
}

/// Fix cases where a name was replaced by one that has little in common with it: `r` by `n`, `cbody`
/// by `Response.body`, `text.shout` by `Text.split`. They are left alone now.
const GUESSES: &[usize] = &[11, 49, 53, 57, 63, 65, 67, 71];

/// What is said about a name that nothing has, and about a value of the wrong type: what it is
/// called here, how it is converted, which names the module has. The corpus has less of that, and
/// worse guesses. The errors must be the same, of the same definitions and at the same places.
fn says_more(got: &Value, want: &Value) -> bool {
    const SAID: &[&str] = &["S0201", "S0202", "S0203", "S0301", "S0302", "S0303", "S0307", "S0312", "S0401", "S0402"];
    fn facts(v: &Value) -> Value {
        match v {
            Value::Object(m) if v["id"].is_string() => {
                // `m.entries` of a closed type, and `n` for a type that isn't declared.
                let id = match v["id"].as_str() {
                    Some("S0326") if v["label"].as_str().is_some_and(|l| l.contains("cannot read the fields of")) => "S0303",
                    Some("S0311") if v["label"] == "not declared" => "S0202",
                    Some(id) => id,
                    None => "",
                };
                let mut m = m.clone();
                m.insert("id".into(), json!(id));
                if SAID.contains(&id) {
                    m.retain(|k, _| !["message", "label", "help", "notes", "suggestions"].contains(&k.as_str()));
                }
                // What isn't declared in an effect set stands there, not where the function starts.
                let in_a_set = v["message"].as_str().is_some_and(|m| m.starts_with("unknown effect parameter"));
                if id == "S0320" || in_a_set {
                    m.retain(|k, _| !["pos", "span", "help"].contains(&k.as_str()));
                }
                Value::Object(m)
            }
            Value::Object(m) => Value::Object(m.iter().filter(|(k, _)| *k != "message").map(|(k, x)| (k.clone(), facts(x))).collect()),
            Value::Array(a) => Value::Array(a.iter().map(facts).collect()),
            v => v.clone(),
        }
    }
    want.get("error").is_some() && facts(got) == facts(want)
}

/// What is wrong with an effect in a set now stands at what it names there. The corpus has it at the
/// whole set, or at a place counted from where the effect begins, so on the first line. And an
/// unknown effect is said with the other unknown names, before all that is said of types.
fn effect_has_its_place(got: &Value, want: &Value, source: &str) -> bool {
    let errors = |v: &Value| v["error"]["errors"].as_array().cloned().unwrap_or_else(|| vec![v["error"].clone()]);
    let in_a_set = |e: &Value| {
        let at = |end: &str, what: &str| e["span"][end][what].as_u64().unwrap_or(1) as usize - 1;
        let line: Vec<char> = source.lines().nth(at("start", "line")).unwrap_or("").chars().collect();
        let (from, to) = (at("start", "col").min(line.len()), at("end", "col").min(line.len()));
        let text = |cs: &[char]| cs.iter().collect::<String>();
        text(&line[..from]).contains("/ {") && from < to && e["name"] == text(&line[from..to])
    };
    let (got, want) = (errors(got), errors(want));
    let same = |g: &Value, w: &Value| {
        let moved = in_a_set(g) && (g["name"] == w["name"] || g["message"] == w["message"]);
        g["def"] == w["def"] && (moved || says_more(&json!({ "error": g }), &json!({ "error": w })))
    };
    let before_types = |w: &Value| w["code"] != "resolve" && got.iter().any(|g| g["id"] == "S0402");
    got.iter().any(in_a_set) && got.iter().all(|g| want.iter().any(|w| same(g, w))) && want.iter().all(|w| before_types(w) || got.iter().any(|g| same(g, w)))
}

/// Bare `Pair` now means std's Pair where std is pinned and the branch has no Pair of its own,
/// which came after the corpus was written. Cases where it said `Pair` was
/// unknown (std's own sources loaded without their `type Pair`) now get past that: they must no
/// longer report it, and are not compared further.
fn pair_was_unknown(want: &Value) -> bool {
    let w = want.to_string();
    w.contains("type `Pair`") || w.contains("`Pair` takes 0 type arguments") || w.contains("similar name exists: `std.Pair`")
}

fn pair_is_known(got: &Value) -> bool {
    !pair_was_unknown(got)
}

/// The corpus says of an unknown type that it takes no type arguments, where it is written with
/// some: `Lis<Int>` says now that `Lis` is unknown, and that `List` is close. Such a case must say
/// so, or the same as it did, of each type whose arguments it counted, and is not compared further.
fn type_was_counted(got: &Value, want: &Value) -> bool {
    const COUNTED: &str = "` takes 0 type arguments";
    let (got, want) = (got.to_string(), want.to_string());
    let Some((before, _)) = want.rsplit_once(COUNTED) else { return false };
    let names: Vec<&str> = before.split(COUNTED).filter_map(|t| Some(t.rsplit_once('`')?.1)).collect();
    let unknown = |t: &&&str| got.contains(&format!("unknown type `{t}`"));
    names.iter().any(|t| unknown(&t)) && names.iter().all(|t| unknown(&t) || got.contains(&format!("`{t}{COUNTED}")))
}

/// Names of std that the corpus wrote without `std.` and reported as unknown.
const STD_NAMES: &[&str] = &["List.repeat", "List.take", "Text.isBlank", "Text.endsWith", "Result.withDefault", "Int.clamp", "Int.sign"];

/// `List.take` is now `std.List.take` where nothing else has the name, which came after the
/// corpus. Cases that reported such a name as unknown must no longer do so, and are not compared
/// further.
fn std_name_was_unknown(got: &Value, want: &Value) -> bool {
    let unknown = |v: &Value| STD_NAMES.iter().any(|n| v.to_string().contains(&format!("unknown name `{n}`")));
    unknown(want) && !unknown(got)
}

/// A handler may now wrap a granted effect that can be undone (`handle .. with Db { .. }`), which
/// also came after the corpus. Cases where the corpus refused that must no longer refuse it.
fn db_was_refused(want: &Value) -> bool {
    want.to_string().contains("`Db` is not a local effect")
}

/// Builtins removed since the corpus was recorded: `Bytes.sha256` (`std.Crypto.sha256` took its
/// place), `Http.get` and `Http.fetch` (`Http.read` took theirs). A case or fix that calls one
/// can't be replayed, so it is skipped, and the test counts them: exactly `REMOVED_CASES` are, so
/// nothing else slips past this way.
const REMOVED: &[&str] = &["Bytes.sha256(", "Http.get(", "Http.fetch("];
// 4 + 32 + 2 for Bytes.sha256 and the removed effects, 11 for Http.get and Http.fetch.
const REMOVED_CASES: usize = 4 + 32 + 2 + 11;

/// Effects removed since the corpus was recorded: `Email` and `Payments` (with `Email.send` and
/// `Payments.charge`) are libraries now, built on `Http.send`. A case or fix that names one is
/// skipped and counted with the removed builtins.
const REMOVED_EFFECTS: &[&str] = &["Email", "Payments"];

fn is_removed(source: &str) -> bool {
    let word = |w: &str| {
        source.match_indices(w).any(|(i, _)| {
            let before = source[..i].chars().next_back();
            let after = source[i + w.len()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_') && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
    };
    REMOVED.iter().any(|r| source.contains(r)) || REMOVED_EFFECTS.iter().any(|e| word(e))
}

/// The corpus's messages as they read with `Email` and `Payments` gone: the note on granted
/// effects names `Net` instead, and the list of effects leaves them out (and `Derive` and
/// `Stream` and `Receive`, newer than the corpus, which now come just before and after `Declassify`).
fn without_removed_effects(got: Value, want: Value) -> (Value, Value) {
    let got = serde_json::to_string(&got)
        .unwrap()
        .replace(", `Declassify`, `Stream` and `Receive`", " and `Declassify`")
        .replace("`Events`, `Derive` and `Declassify`", "`Events` and `Declassify`");
    let want = serde_json::to_string(&want)
        .unwrap()
        .replace("`Events`, `Email`, `Payments` and `Declassify`", "`Events` and `Declassify`")
        .replace("granted effects such as `Db` or `Email`", "granted effects such as `Db` or `Net`")
        .replace(
            r#"paths go in each call: `Http.fetch(stripe, \"/v1/charges\")`"#,
            r#"paths go in each request: `Http.read(stripe, Request.get(\"/v1/charges\"))`"#,
        );
    (serde_json::from_str(&got).unwrap(), serde_json::from_str(&want).unwrap())
}

/// A function value with too many effects (S0403) now names them as its signature does; the corpus
/// has the internal name of an effect parameter, `$0` for `e`.
fn with_named_effects(want: Value) -> Value {
    let s = serde_json::to_string(&want).unwrap();
    if s.contains("\"S0403\"") { serde_json::from_str(&s.replace("$0", "e")).unwrap() } else { want }
}

/// The corpus titles a refused edit "patch rejected: 1 definition(s) failed to check".
fn with_newer_title(want: Value) -> Value {
    let Some(old) = want["error"]["message"].as_str().and_then(|m| m.strip_prefix("patch rejected: ")) else { return want };
    let (title, rest) = old.split_once('\n').unwrap();
    let title = title.replace("(s)", if title.starts_with("1 ") { "" } else { "s" });
    let mut want = want.clone();
    want["error"]["message"] = format!("{title}; nothing was saved\n{rest}").into();
    want
}

/// The corpus prints these functions with a type parameter `msg` that their sources don't have: it is
/// what the bare `Html` that they give stands for.
fn with_bare_markup(mut want: Value) -> Value {
    for (name, code) in want.get_mut("printed").and_then(Value::as_object_mut).into_iter().flatten() {
        if ["book.list", "book.page", "site.home", "todo.list"].contains(&name.as_str()) {
            *code = code.as_str().unwrap().replacen("<msg>(", "(", 1).replacen("): Html<msg>", "): Html", 1).into();
        }
    }
    want
}

/// The corpus prints a function's parameters, a call and a condition on one line however long they
/// are, and an `if` always on several. Where the lines break is left out here, with the commas at the
/// end of a list on lines of its own. `reads_back.rs` in shadow-lang checks what they mean.
fn without_layout(mut v: Value) -> Value {
    let bare = |code: &str| code.split_whitespace().collect::<String>().replace(",)", ")").replace(",]", "]").replace(",}", "}");
    for (_, code) in v.get_mut("printed").and_then(Value::as_object_mut).into_iter().flatten() {
        let printed = bare(code.as_str().unwrap());
        *code = SAYS_SO.iter().fold(printed, |s, (old, new)| s.replace(&bare(new), &bare(old))).into();
    }
    v
}

/// A misspelt name whose closest builtin was one that is gone (`Emal.send` for `Email.send`,
/// `Htp.fetch` for `Http.fetch`) now has no builtin close enough, so it gets the general help
/// instead of that suggestion.
fn email_was_closest(got: &Value, want: &Value) -> bool {
    let (g, w) = (serde_json::to_string(got).unwrap(), serde_json::to_string(want).unwrap());
    ["Email.send", "Http.fetch", "Http.get"].iter().any(|b| w.contains(&format!("a builtin with a similar name exists: `{b}`")))
        && g.contains("define it in the same patch, or find it by type")
}

/// bench/bugboard.shd compares a password's hash with the one it keeps, which is `@Secret`. The
/// answer is Public only if the code says so by now, so the file does, and here the corpus's
/// sources do too. Results are compared without that.
const SAYS_SO: &[(&str, &str)] = &[
    (
        "if auth.hashPassword(u.salt, password) == u.passwordHash {",
        "if asPublic(auth.hashPassword(u.salt, password) == u.passwordHash, \"whoever signs in learns whether the password is right\") {",
    ),
    ("fn users.login(req: Request): Response / {Db, Log, Random} {", "fn users.login(req: Request): Response / {Db, Declassify, Log, Random} {"),
    (
        "fn t.login(email: Text, password: Text): Response / {Db, Log, Random} {",
        "fn t.login(email: Text, password: Text): Response / {Db, Declassify, Log, Random} {",
    ),
    ("fn t.session(email: Text, name: Text): Text / {Db, Log, Random} {", "fn t.session(email: Text, name: Text): Text / {Db, Declassify, Log, Random} {"),
];

fn saying_so(source: &str) -> String {
    SAYS_SO.iter().fold(source.to_string(), |s, (old, new)| s.replace(old, new))
}

fn without_saying_so(v: Value) -> Value {
    let text = |s: &str| serde_json::to_string(s).unwrap().trim_matches('"').to_string();
    let all = serde_json::to_string(&v).unwrap();
    serde_json::from_str(&SAYS_SO.iter().fold(all, |s, (old, new)| s.replace(&text(new), &text(old)))).unwrap()
}

/// The names that say so, or call one that does.
const LOGINS: &[&str] = &["users.login", "t.login", "t.session"];

/// The namespace as the corpus has it. In bench/bugboard.shd, `t.login` and `t.session` come before
/// `users.login`, which logs some of what it gets. Which of their parameters they pass on to it is
/// known now wherever they are written, and part of what they hash to; the corpus missed it. Without
/// that they must be the same, and so must the tests that use them.
fn without_newer_facts(cb: &Codebase, ns: NsMap) -> NsMap {
    let late = ["t.login", "t.session"];
    let logs = |n: &str| ns.get(n).is_some_and(|h| cb.def(h).as_term().is_some_and(|t| t.labels.as_ref().is_some_and(|l| l.sinks.is_some())));
    let late: &[&str] = if late.iter().all(|n| logs(n)) { &late } else { &[] };
    let mut out = ns.clone();
    let mut moved: HashMap<&String, String> = HashMap::new();
    for n in LOGINS.iter().copied().chain(ns.keys().map(|n| n.as_str()).filter(|n| !LOGINS.contains(n))) {
        let Some(h) = ns.get(n) else { continue };
        let mut def = (*cb.def(h)).clone();
        let (Def::Fn(t) | Def::Test(t)) = &mut def else { continue };
        let t = Arc::make_mut(t);
        if late.contains(&n) {
            t.labels = None;
        }
        let mut hit = late.contains(&n);
        if LOGINS.contains(&n)
            && let Type::Fn { eff, .. } = &mut t.sig
            && eff.contains(&"Declassify".to_string())
        {
            eff.retain(|e| e != "Declassify");
            hit = true;
        }
        t.body = map_expr(t.body.clone(), &mut |mut e| {
            if n == "users.login"
                && let ExprKind::Call { f, args, .. } = &e.k
                && matches!(&f.k, ExprKind::Builtin { name, .. } if name == "asPublic")
            {
                return args[0].clone();
            }
            if let ExprKind::Ref { h, .. } = &mut e.k
                && let Some(to) = moved.get(h)
            {
                *h = to.clone();
                hit = true;
            }
            e
        });
        if hit {
            moved.insert(h, def_hash(&def));
            out.insert(n.to_string(), moved[h].clone());
        }
    }
    out
}

fn open(dir: &Path) -> Codebase {
    Codebase::new(Arc::new(DirStore::open(dir).unwrap()))
}

/// What the namespace of these steps now also holds, beside the names the corpus knew: what a
/// definition calls code that two names hold (the tutorial's `Pair` is std's, letter for letter).
fn kept_names(step: &str) -> Value {
    match step {
        "examples/tutorial/09-types.shd" => json!({ "genericsWork": { "sh1_10b4ccc1b35a8eb266925be0aa9cd044": "swap" } }),
        "examples/tutorial/10-libraries.shd" => {
            json!({ "librariesWork": { "sh1_142e388ce10e520ac98108b5b7288588": "std.Pair" }, "topWords": { "sh1_142e388ce10e520ac98108b5b7288588": "std.Pair" } })
        }
        _ => json!({}),
    }
}

/// An edit as the corpus has it, when who may look inside an opaque type was part of its hash.
fn request(source: String) -> EditRequest {
    EditRequest { source: Some(source), author: "corpus".into(), intent: "corpus".into(), lists_in_types: true, ..Default::default() }
}

#[test]
fn edits_match_the_corpus() {
    shadow_core::hash::set_write_version("sh1").unwrap(); // fixtures recorded with sh1 hashes
    let text = std::fs::read_to_string(corpus().join("edits.json")).expect("rust/corpus/edits.json (a frozen fixture, see rust/corpus/README.md)");
    let corpus_json: Value = serde_json::from_str(&text).unwrap();
    let dir = std::env::temp_dir().join(format!("shadow-edits-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(&corpus().join("edits/store"), &dir);
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    let root = corpus().join("../..");
    let only: Option<usize> = std::env::var("EDITS_ONLY").ok().and_then(|s| s.parse().ok());

    let mut cb = open(&dir);
    let mut failures: Vec<Value> = vec![];
    if only.is_none() {
        for step in corpus_json["steps"].as_array().unwrap() {
            let source = std::fs::read_to_string(root.join(step["file"].as_str().unwrap())).unwrap();
            let got = rt.block_on(async {
                let base = cb.get_ns(step["base"].as_str().unwrap()).await?;
                let r = cb.compute_edit(&base, &request(source)).await?;
                let kept = json!(r.ns.written());
                assert_eq!(kept, kept_names(step["file"].as_str().unwrap()), "{}", step["file"]);
                let names = without_newer_facts(&cb, r.ns.into_iter().collect());
                Ok::<String, Box<shadow_core::error::ShadowError>>(cb.put_ns(&names))
            });
            match got {
                Ok(h) if h == step["result"].as_str().unwrap() => {}
                other => failures.push(json!({ "step": step["file"], "want": step["result"], "got": format!("{other:?}") })),
            }
        }
    }

    let cases = corpus_json["cases"].as_array().unwrap();
    let (mut ok, mut told, mut bad, mut panics, mut removed) = (0, 0, 0, 0, 0);
    for (i, c) in cases.iter().enumerate() {
        if only.is_some_and(|o| o != i) {
            continue;
        }
        let base_h = c["base"].as_str().unwrap().to_string();
        let source = saying_so(c["source"].as_str().unwrap());
        if is_removed(&source) {
            removed += 1;
            continue;
        }
        let run = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rt.block_on(async {
                let base: NsMap = cb.get_ns(&base_h).await.unwrap();
                let r = cb.compute_edit(&base, &request(source.clone())).await;
                match r {
                    Ok(r) => {
                        let recorded = without_newer_facts(&cb, r.ns.clone());
                        let names = cb.names(&r.ns);
                        let (mut changed, mut printed) = (Map::new(), Map::new());
                        for n in base.keys().chain(r.ns.keys()) {
                            if base.get(n) != recorded.get(n) {
                                changed.insert(n.clone(), recorded.get(n).map_or(Value::Null, |h| json!(h)));
                                if let Some(h) = r.ns.get(n) {
                                    printed.insert(n.clone(), json!(print_def(n, &cb.def(h), h, &names)));
                                }
                            }
                        }
                        json!({ "changed": changed, "todos": r.todos, "holes": r.holes, "warnings": clean_spans(&json!(r.warnings), ""), "printed": printed })
                    }
                    Err(e) => json!({ "error": clean_spans(&e.to_json(), "") }),
                }
            })
        }));
        let got = match run {
            Ok(v) => v,
            Err(p) => {
                panics += 1;
                cb = open(&dir);
                let msg = p.downcast_ref::<String>().cloned().or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
                json!({ "panic": msg })
            }
        };
        let got = without_saying_so(got);
        let got = without_opaque(without_import_help(without_rust_builtins(without_rust_effects(got))));
        // The corpus predates the Jobs effect: leave it out of the effect lists in today's
        // messages.
        let got: Value = serde_json::from_str(
            &serde_json::to_string(&got)
                .unwrap()
                .replace("`Workflows`, `Durable`, ", "")
                .replace("`Jobs`, ", "")
                .replace("`Derive`, ", "")
                .replace("`Http`, `Net`, ", "`Http`, "),
        )
        .unwrap();
        let want = if c.get("error").is_some() {
            json!({ "error": c["error"] })
        } else {
            json!({ "changed": c["changed"], "todos": c["todos"], "holes": c["holes"], "warnings": c["warnings"], "printed": c["printed"] })
        };
        let (got, want) = if source.contains("\\r") { without_cr_escapes(got, want) } else { (got, want) };
        let (got, want) = without_removed_effects(got, want);
        let want = with_bare_markup(with_newer_title(with_named_effects(want)));
        let (got, want) = (without_layout(got), without_layout(want));
        // A newer builtin can be among the three closest names (`Request.id` for `xid`); it is
        // left out above, so the corpus's list may name one more.
        let want = fit_suggestions(want, &got);
        // `Field.set` is now closer to `se` than `std` was, so the suggestion names it.
        // `Net.send` is now one of the three names closest to `spnd`, so `std` drops off the list,
        // and `Http.send` takes the place of `Email.send`, which is gone.
        let net_send = || {
            source.contains("spnd(")
                && got["error"]["suggestions"] == json!(["spend", "Http.send"])
                && want["error"]["suggestions"] == json!(["spend", "Email.send", "std"])
        };
        // `Table.ref` is now one of the three names closest to `Table.del`, so the third suggestion drops off.
        let table_ref =
            || serde_json::to_string(&got).unwrap().contains("unknown name `Table.del`") && got["error"]["suggestions"] == json!(["Table.get", "Table.put"]);
        let newer = || {
            table_ref()
                || (source.contains("else {se }") && serde_json::to_string(&got).unwrap().contains("a builtin with a similar name exists: `Field.set`"))
                // `Stream.event` came after the corpus and is now the builtin closest to `Even`.
                || (serde_json::to_string(&got).unwrap().contains("a builtin with a similar name exists: `Stream.event`")
                    && serde_json::to_string(&want).unwrap().contains("define it in the same patch, or find it by type"))
                || net_send()
        };
        if got == want
            || newer()
            || (pair_was_unknown(&want) && !source.contains("type Pair") && pair_is_known(&got))
            || (db_was_refused(&want) && !db_was_refused(&got))
            || newer_help(&got, &want)
            || std_name_now_unknown(&got, &want, &source)
            || std_name_was_unknown(&got, &want)
            || email_was_closest(&got, &want)
            || param_had_a_number(&got, &want)
            || trait_was_elsewhere(&got, &want)
            || type_was_counted(&got, &want)
            || constructor_was_small(&got, &source)
            || given_twice(&got["error"]["message"], &source)
        {
            ok += 1;
        } else if says_more(&got, &want) || effect_has_its_place(&got, &want, &source) {
            told += 1;
        } else {
            bad += 1;
            failures.push(json!({ "case": i, "source": source, "want": want, "got": got }));
        }
    }
    // `shadow fix`: the same fixes applied, the same source and diff, the same diagnostics left.
    for (i, f) in corpus_json["fixes"].as_array().unwrap().iter().enumerate() {
        if only.is_some() {
            break;
        }
        let source = f["source"].as_str().unwrap();
        if is_removed(source) {
            removed += 1;
            continue;
        }
        let opts = FixOptions { maybe: f["maybe"].as_bool().unwrap(), ..Default::default() };
        let mut got = rt.block_on(async {
            let base = cb.get_ns(f["base"].as_str().unwrap()).await.unwrap();
            cb.fix_source(&base, &saying_so(source), &opts).await.unwrap()
        });
        got.source = SAYS_SO.iter().fold(got.source, |s, (old, new)| s.replace(new, old));
        let mut got_json = serde_json::to_value(&got).unwrap();
        got_json["remaining"] = clean_spans(&got_json["remaining"], "");
        if GUESSES.contains(&i) && got.applied.is_empty() && f["result"]["applied"].as_array().is_some_and(|a| !a.is_empty()) {
            told += 1;
            continue;
        }
        let got_v = json!({ "result": got_json, "diff": line_diff(source, &got.source, "input.shd") });
        let want = json!({ "result": f["result"], "diff": f["diff"] });
        if got_v == want
            || (pair_was_unknown(&want) && !source.contains("type Pair") && pair_is_known(&got_v))
            || param_had_a_number(&got_v, &want)
            || type_was_counted(&got_v, &want)
            || given_twice(&got_v["result"]["remaining"][0]["message"], source)
        {
            ok += 1;
        } else if says_more(&json!({ "error": got_v }), &json!({ "error": want })) {
            told += 1;
        } else {
            bad += 1;
            failures.push(json!({ "fix": i, "source": source, "want": want, "got": got_v }));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    if let Ok(f) = std::env::var("EDITS_DIFF") {
        std::fs::write(f, serde_json::to_string_pretty(&failures).unwrap()).unwrap();
    }
    eprintln!(
        "edit corpus: {ok} cases match, {told} say something else about the same errors, {bad} differ ({panics} panics), {} failures in all",
        failures.len()
    );
    for f in failures.iter().take(3) {
        eprintln!("{}", serde_json::to_string(f).unwrap().chars().take(1500).collect::<String>());
    }
    assert!(failures.is_empty(), "{} edit corpus mismatches", failures.len());
    if only.is_none() {
        assert_eq!(removed, REMOVED_CASES, "cases and fixes skipped for calling a removed builtin");
    }
}

/// The lint for an unused effect named a type parameter as it is stored, `$0`; now as it is
/// written, `e`.
fn param_had_a_number(got: &Value, want: &Value) -> bool {
    let want = serde_json::to_string(want).unwrap();
    want.contains(" declares `$0`") && serde_json::from_str::<Value>(&want.replace("`$0`", "`e`")).unwrap() == *got
}

/// An unknown trait was pointed out, and fixed, at the start of its `impl` or of the parameter that
/// it bounds; now where its name is.
fn trait_was_elsewhere(got: &Value, want: &Value) -> bool {
    fn without_place(v: &Value) -> Value {
        match v {
            Value::Object(m) if v["id"] == "S0320" => {
                m.iter().filter(|(k, _)| !["pos", "span", "help"].contains(&k.as_str())).map(|(k, x)| (k.clone(), x.clone())).collect()
            }
            Value::Object(m) => m.iter().map(|(k, x)| (k.clone(), without_place(x))).collect(),
            Value::Array(xs) => xs.iter().map(without_place).collect(),
            Value::String(s) => {
                let line = |l: &str| l.split_once(": unknown trait `").map_or(l, |_| l.split(" (line").next().unwrap()).to_string();
                s.split('\n').map(line).collect::<Vec<_>>().join("\n").into()
            }
            v => v.clone(),
        }
    }
    without_place(got) == without_place(want)
}

/// A misspelt library name (`std.Validate.reqired`) was "#94f5305453 is a library, not a value"
/// in the corpus; now it is S0201 for the name as written, with the closest names. A
/// patch with two bad names now stops at the library one first.
fn std_name_now_unknown(got: &Value, want: &Value, source: &str) -> bool {
    let name = got["error"]["name"].as_str().unwrap_or_default();
    want.get("error").is_some() && got["error"]["id"] == "S0201" && name.starts_with("std.") && source.contains(name)
}

/// `type C = R | c`: a constructor could start with a small letter. Its type is refused now, before
/// anything that uses it is looked at.
fn constructor_was_small(got: &Value, source: &str) -> bool {
    let name = got["error"]["message"].as_str().and_then(|m| m.strip_prefix("the constructor `")?.strip_suffix("` needs a capital letter"));
    got["error"]["id"] == "S0206" && name.is_some_and(|n| n.starts_with(char::is_lowercase) && source.contains(n))
}

/// The corpus has a source in which a word is doubled, `<input placeholder placeholder=".." />`. The
/// second one counted for nothing, and is refused now.
fn given_twice(message: &Value, source: &str) -> bool {
    source.contains("placeholder placeholder=") && message == "`placeholder` is given twice"
}

/// The corpus printed `opaque type Token = { .. } for issue, spend` without `opaque` and the
/// names that may see inside.
fn without_opaque(mut v: Value) -> Value {
    for p in v.get_mut("printed").and_then(Value::as_object_mut).into_iter().flat_map(|o| o.values_mut()) {
        if let Some(t) = p.as_str().and_then(|s| s.strip_prefix("opaque ")) {
            *p = json!(t.rsplit_once(" for ").map_or(t, |(t, _)| t));
        }
    }
    v
}

/// Imports came after the corpus: an unknown name a library mounts gets one more help line,
/// "`std.List.take` exists: write it in full, or import it with `use std.List` ...".
fn without_import_help(mut v: Value) -> Value {
    fn walk(v: &mut Value) {
        match v {
            Value::Object(o) => {
                if let Some(Value::Array(h)) = o.get_mut("help") {
                    h.retain(|x| !x["message"].as_str().is_some_and(|m| m.contains("write it in full, or import it with `use ")));
                }
                for (_, x) in o.iter_mut() {
                    walk(x);
                }
            }
            Value::Array(a) => a.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut v);
    v
}
