//! Text is Unicode-aware: a character is what a person sees as one (a grapheme cluster), so
//! emoji, flags and accents are never split, and every Text is in NFC, so "é" typed two ways is
//! the same Text, the same Map key and, in source, the same hash.

use shadow_codebase::{Codebase, EditRequest};
use shadow_runtime::handlers::{FrozenDefs, TestHandler};
use shadow_runtime::{Defs, Runtime, RuntimeOptions, Value};
use shadow_store::MemoryStore;
use std::sync::Arc;

const SRC: &str = r#"
fn ut.length(t: Text): Int { Text.length(t) }
fn ut.chars(t: Text): List<Text> { Text.split(t, "") }
fn ut.sub(t: Text, a: Int, b: Int): Text { Text.substring(t, a, b) }
fn ut.has(t: Text, n: Text): Bool { Text.contains(t, n) }
fn ut.starts(t: Text, n: Text): Bool { Text.startsWith(t, n) }
fn ut.cut(t: Text, sep: Text): List<Text> { Text.split(t, sep) }
fn ut.join(a: Text, b: Text): Text { a ++ b }
fn ut.same(a: Text, b: Text): Bool { a == b }
fn ut.trim(t: Text): Text { Text.trim(t) }
fn ut.points(t: Text): List<Int> { Text.codePoints(t) }
fn ut.fromPoints(xs: List<Int>): Option<Text> { Text.fromCodePoints(xs) }
fn ut.upper(t: Text): Text { Text.upper(t) }
fn ut.escapes(): List<Text> { ["\r", "\u{1F44D}\u{1F3FD}", "\u00e9", "\uD83D\uDE00", "caf\u{65}\u{301}"] }
fn ut.composed(): Text { "café" }
fn ut.decomposed(): Text { "DECOMPOSED" }
"#;

fn t(s: &str) -> Value {
    Value::text(s)
}

fn texts(v: &Value) -> Vec<String> {
    v.as_list().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn text_counts_and_cuts_characters() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    // The same word with its accent as a separate combining code point.
    let src = SRC.replace("DECOMPOSED", "cafe\u{301}");
    assert!(src.contains("cafe\u{301}"));
    cb.edit("main", &EditRequest { source: Some(src), author: "agent:test".into(), intent: "test".into(), ..Default::default() }).await.unwrap();
    let ns = cb.get_ns(&cb.ns_hash_of("main").await.unwrap()).await.unwrap();
    for h in ns.values() {
        cb.get_def(h).await.unwrap();
    }
    let defs = FrozenDefs::of(&cb);
    let rt = Runtime::new(defs as Arc<dyn Defs>, RuntimeOptions { handler: Arc::new(TestHandler::new(None)), granted: None, fuel: Some(1_000_000) });
    let call = |name: &str, args: Vec<Value>| rt.call(&ns[name], args).map_err(|e| e.text.clone()).unwrap();
    let int = |name: &str, args: Vec<Value>| call(name, args).as_int().unwrap();
    let text = |name: &str, args: Vec<Value>| call(name, args).as_str().unwrap().to_string();
    let yes = |name: &str, args: Vec<Value>| call(name, args).truthy();

    for (s, n) in [("👍🏽", 1), ("🇳🇴🇸🇪", 2), ("👩‍👩‍👧", 1), ("e\u{301}", 1), ("한국어", 3), ("hello", 5), ("a\r\nb", 4)] {
        assert_eq!(int("ut.length", vec![t(s)]), n, "{s:?}");
    }
    assert_eq!(texts(&call("ut.chars", vec![t("a👍🏽🇳🇴")])), ["a", "👍🏽", "🇳🇴"]);
    assert_eq!(text("ut.sub", vec![t("👍🏽👍🏽!"), Value::Int(1), Value::Int(3)]), "👍🏽!");
    assert!(!yes("ut.has", vec![t("👍🏽"), t("👍")]));
    assert!(!yes("ut.has", vec![t("🇳🇴🇸🇪"), t("🇴🇸")]));
    assert!(yes("ut.has", vec![t("🇳🇴🇸🇪"), t("🇸🇪")]));
    assert!(!yes("ut.starts", vec![t("👍🏽 yes"), t("👍")]));
    assert_eq!(texts(&call("ut.cut", vec![t("a👍🏽b👍c"), t("👍")])), ["a👍🏽b", "c"]);
    assert_eq!(texts(&call("ut.cut", vec![t("a\r\nb"), t("\n")])), ["a\r", "b"]);

    // NFC: joining "e" and a combining accent makes "é", one character, equal to the composed form.
    let joined = text("ut.join", vec![t("caf"), t("e\u{301}")]);
    assert_eq!(joined, "café");
    assert_eq!(joined.chars().count(), 4, "composed to U+00E9");
    let joined = text("ut.join", vec![t("cafe"), t("\u{301}")]);
    assert_eq!(joined, "café");
    assert!(yes("ut.same", vec![t("cafe\u{301}"), t("café")]));
    assert_eq!(text("ut.composed", vec![]), text("ut.decomposed", vec![]));
    assert_eq!(ns["ut.composed"], ns["ut.decomposed"], "source written either way hashes the same");

    // A space carrying a combining mark is not whitespace, so trim keeps it whole.
    assert_eq!(text("ut.trim", vec![t("  hi \u{301}")]), "hi \u{301}");
    assert_eq!(text("ut.trim", vec![t("\u{3000}hé\t")]), "hé");

    assert_eq!(call("ut.points", vec![t("é👍")]).as_list().unwrap().iter().map(|v| v.as_int().unwrap()).collect::<Vec<_>>(), [0xE9, 0x1F44D]);
    let from = |xs: &[i64]| format!("{:?}", call("ut.fromPoints", vec![Value::list(xs.iter().map(|&n| Value::Int(n)).collect())]));
    assert!(from(&[0x65, 0x301]).contains("\"é\""), "{}", from(&[0x65, 0x301]));
    for bad in [-1, 0xD800, 0x110000] {
        assert!(from(&[0x41, bad]).contains("None"), "{bad:#x}: {}", from(&[0x41, bad]));
    }
    assert_eq!(text("ut.upper", vec![t("straße")]), "STRASSE");

    assert_eq!(texts(&call("ut.escapes", vec![])), ["\r", "👍🏽", "é", "😀", "café"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_bad_unicode_escape_is_refused() {
    let mut cb = Codebase::new(Arc::new(MemoryStore::new()));
    cb.init().await.unwrap();
    for src in
        [r#"fn ut.bad(): Text { "\u{D800}" }"#, r#"fn ut.bad(): Text { "\u{110000}" }"#, r#"fn ut.bad(): Text { "\u{}" }"#, r#"fn ut.bad(): Text { "\u12" }"#]
    {
        let e = cb
            .edit("main", &EditRequest { source: Some(src.into()), author: "agent:test".into(), intent: "test".into(), ..Default::default() })
            .await
            .unwrap_err();
        assert_eq!(e.to_json()["id"], "S0108", "{src}: {}", e.to_json());
    }
}
