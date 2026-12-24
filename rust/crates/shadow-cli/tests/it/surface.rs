//! What 1.x keeps (docs/compatibility.md): each built-in with its type, each export of std, each
//! command with its flags, the ids of errors and lints, and the words that can be names.
//! `corpus/surface/<version>.txt` lists them for a version, one on a line, and every later build
//! has to have each line. SHADOW_WRITE_SURFACE=1 writes the list of this version.

use shadow_codebase::Codebase;
use shadow_core::ast::Def;
use shadow_core::short_hash;
use shadow_lang::core::{tables, written_builtins};
use shadow_lang::print::{NoNames, print_def, print_sig, print_type};
use std::collections::BTreeSet;
use std::path::Path;

const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Words with a meaning somewhere, or that a language like this one may want to give a meaning.
/// Where one can be a name today, code may have it.
const WORDS: &str = "allow alias and annotation any as asset assert async atomic await base become borrow box break by case catch channel class \
    clone component const constraint continue copy data declare default defer delete deny derive do doc down drop dyn each effect enum except \
    export extends extern final finally for forall forbid foreign friend from function get given global goto handle has has_many hole if_let impl \
    implements import in index infix inline input instance interface internal into invariant is join key lambda law lazy lib lint loop macro map \
    match_all migrate mod module move mut namespace new not null of on opaque open operator option or origin over override package param pass \
    perform pipe policy pre print private proc property protected protocol pub public pure query raise random read rec recipe record ref references \
    region register requires reserve reset result resume return route row rule schedule scope sealed secret select self send set signal single \
    spawn state static step struct super switch sync synchronized table tag task template test_all then this throw to trait transaction transform \
    trust try typealias typeof unchecked union unique unless unsafe until up update use using val validate var variant version view virtual void \
    volatile wait warn when where while with within workflow write yield";

fn one_line(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

async fn today() -> BTreeSet<String> {
    let mut out: Vec<String> = vec![];
    let t = tables();
    out.extend(written_builtins().map(|(n, b)| format!("built-in {n} : {}", print_type(&b.sig, &NoNames, None, &[]))));
    out.extend(t.builtin_types.iter().map(|n| format!("built-in type {n}")));
    out.extend(t.typedefs.iter().map(|(n, d)| format!("built-in {}", one_line(&print_def(n, &Def::Type(d.clone()), "", &NoNames)))));
    out.extend(t.effects.iter().map(|(n, e)| format!("built-in effect {n}, which can{} be undone", if e.reversible { "" } else { "not" })));

    // A row or a definition with one of std's types holds the type's hash, so a type can't change.
    let std = shadow_libs::std_release().await.unwrap();
    let mut cb = Codebase::new(std.store.clone());
    let ns = cb.get_ns(std.release.ns()).await.unwrap();
    cb.load_ns(&ns).await.unwrap();
    let names = cb.names(&ns);
    for (n, h) in std.release.exports() {
        out.push(match &*cb.def(&h) {
            Def::Type(d) if d.opaque.is_some() => format!("std opaque type {n} {}", short_hash(&h)),
            d @ Def::Type(_) => format!("std {} {}", one_line(&print_def(&n, d, &h, &names)), short_hash(&h)),
            Def::Fn(f) => format!("std {n} : {}", print_sig(f, &names)),
            d => panic!("std exports {n}: {}", print_def(&n, d, &h, &names)),
        });
    }
    // From 1.0.0 on, a number of std stands for one code.
    let known = shadow_libs::KNOWN_STD.iter().copied().chain([(shadow_libs::STD_VERSION, std.hash.as_str())]);
    out.extend(known.filter(|(v, _)| !v.starts_with("0.")).map(|(v, h)| format!("std {v} is {h}")));

    let help = std::process::Command::new(env!("CARGO_BIN_EXE_shadow")).args(["help", "all", "--json"]).output().unwrap();
    let help: serde_json::Value = serde_json::from_slice(&help.stdout).unwrap();
    let texts = |v: &serde_json::Value| v.as_array().unwrap().iter().map(|x| x.as_str().unwrap().to_string()).collect::<Vec<_>>();
    out.extend(texts(&help["flags"]).iter().map(|f| format!("every command --{f}")));
    for c in help["commands"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        out.push(format!("shadow {name}"));
        out.extend(texts(&c["subcommands"]).iter().map(|s| format!("shadow {name} {s}")));
        for l in c["lines"].as_array().unwrap() {
            let name = l["name"].as_str().unwrap();
            out.push(format!("shadow {name}"));
            out.extend(texts(&l["flags"]).iter().map(|f| format!("shadow {name} --{f}")));
        }
    }

    let index = shadow_lang::diagnostics::index();
    out.extend(index.errors.iter().map(|(id, _)| format!("error {id}")));
    out.extend(shadow_lang::lint::LINTS.iter().map(|(n, group, _)| format!("lint {n} ({group})")));
    // One more of these would refuse code that was fine.
    let refuse: Vec<&str> = shadow_lang::lint::LINTS.iter().filter(|l| l.1 == "correctness").map(|l| l.0).collect();
    out.push(format!("lints that refuse code: {}", refuse.join(", ")));
    let can_be_a_name = |w: &&str| shadow_lang::parse_program(&format!("fn {w}({w}: Int): Int {{ let x = {w}; x + {w} }}")).is_ok();
    out.extend(WORDS.split_whitespace().filter(can_be_a_name).map(|w| format!("a name can be {w}")));
    out.into_iter().collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn what_a_version_had_is_still_there() {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/surface");
    let today = today().await;
    let mine = dir.join(format!("{VERSION}.txt"));
    if std::env::var_os("SHADOW_WRITE_SURFACE").is_some() {
        std::fs::write(&mine, today.iter().map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    }
    assert!(mine.exists(), "the list of {VERSION} is missing: run this test with SHADOW_WRITE_SURFACE=1");
    for list in std::fs::read_dir(&dir).unwrap() {
        let list = list.unwrap().path();
        let text = std::fs::read_to_string(&list).unwrap();
        let gone: Vec<&str> = text.lines().filter(|l| !today.contains(*l)).collect();
        assert!(
            gone.is_empty(),
            "{} has what this build lacks:\n  {}\nFrom 1.0.0 on, that breaks what docs/compatibility.md promises. Until then, a change that means to take it away takes the line out of the list too.",
            list.display(),
            gone.join("\n  ")
        );
    }
}
