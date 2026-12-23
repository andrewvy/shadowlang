//! Several files that are read as one source.

use serde_json::Value;
use shadow_core::error::Pos;
use shadow_lang::{Sources, parse_file};

/// Files one below the other, and how many lines are above each.
fn below(files: &[&str]) -> (String, Vec<u32>) {
    let lines = |above: &mut u32, file: &&str| Some(std::mem::replace(above, *above + file.matches('\n').count() as u32 + 1));
    (files.join("\n"), files.iter().scan(0, lines).collect())
}

/// What a source says, or what is wrong with it.
fn said(src: &Sources) -> Result<Value, Value> {
    let f = src.parsed().map_err(|e| e.to_json())?;
    let imports: Vec<_> = f.imports.iter().map(|i| (&i.short, &i.full, i.pos)).collect();
    let docs: Vec<_> = f.docs.iter().map(|d| (format!("{:?}", d.target), &d.text, d.pos)).collect();
    let places: Vec<_> = f.places.iter().map(|(what, at)| (format!("{what:?}"), at)).collect();
    Ok(serde_json::json!({ "decls": f.decls, "imports": imports, "docs": docs, "public": f.public, "places": places }))
}

const NOTES: &str = "use std.{List, Map}\n\n/// A note.\ntype Note = { text: Text }\n\n/// All of them.\npub fn all(): List<Note> { [] }";
const PAGE: &str = "use notes.all\n\nfn page(): Html {\n  <ul>{List.map(all(), fn(n) => <li>{n.text}</li>)}</ul>\n}\n\n/// Pages.\ndoc page.intro\n";

#[test]
fn each_file_reads_as_it_does_below_as_many_empty_lines() {
    let (src, above) = below(&[NOTES, "", PAGE, "// nothing\n", NOTES]);
    assert_eq!(above, [0, 7, 8, 17, 19]);
    let alone = |(file, above): (&&str, &u32)| parse_file(&format!("{}{file}", "\n".repeat(*above as usize))).unwrap();
    let mut each = [NOTES, "", PAGE, "", NOTES].iter().zip(&above).map(alone);
    let mut all = each.next().unwrap();
    for f in each {
        all.decls.extend(f.decls);
        all.imports.extend(f.imports);
        all.docs.extend(f.docs);
        all.public.extend(f.public);
        all.places.extend(f.places);
    }
    let read = Sources::split(&src, above.iter().copied()).parsed().unwrap();
    assert_eq!(format!("{read:?}"), format!("{all:?}"));
    let imports: Vec<Pos> = read.imports.iter().map(|i| i.pos).collect();
    assert_eq!(imports, [Pos::new(1, 10), Pos::new(1, 16), Pos::new(9, 1), Pos::new(20, 10), Pos::new(20, 16)]);
}

/// Whatever is wrong with a file is wrong at the same place of it, and nothing of the others is.
#[test]
fn a_mistake_in_one_file_stays_in_it() {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/parse.json");
    let cases: Vec<Value> = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    let mut wrong = 0;
    for src in cases.iter().filter(|c| c.get("error").is_some()).filter_map(|c| c["src"].as_str()).step_by(7) {
        let (all, above) = below(&[NOTES, src, PAGE]);
        let together = said(&Sources::split(&all, above.iter().copied()));
        let alone = format!("{}{src}", "\n".repeat(above[1] as usize));
        if let Err(e) = said(&Sources::from(&*alone)) {
            assert_eq!(together, Err(e), "{src}");
            wrong += 1;
        }
    }
    assert!(wrong > 100, "{wrong}");
}

#[test]
fn docs_at_the_end_of_a_file_are_not_the_next_files() {
    let (src, above) = below(&["fn a(): Int { 1 }\n\n/// Of nothing.", "fn b(): Int { 2 }"]);
    let e = Sources::split(&src, above.iter().copied()).parsed().unwrap_err();
    assert_eq!((e.id.as_deref(), e.pos), (Some("S1001"), Some(Pos::new(3, 1))), "{e}");
    assert!(Sources::split(&src, above).declared().is_ok(), "only its docs are wrong");
}
