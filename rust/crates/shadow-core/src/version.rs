//! What people call a version: two words that its hash picks, `keen-meadow`, so that everyone who
//! sees or says them means the same one. The digits beside them tell two versions with the same
//! words apart, of which a project with a thousand versions has some thirty.
//!
//! The words and the color say nothing that the six digits don't: the first two pick the one word,
//! the next two the other, and the last two the color. Whoever changes a list renames every
//! version there is.

/// How many colors a version may have. Which ones those are is up to who shows them.
pub const COLORS: usize = 4;

const FIRST: [&str; 128] = [
    "agile", "airy", "alpine", "ample", "arctic", "artful", "avid", "balmy", "bold", "brave", "breezy", "bright", "brisk", "bronze", "buoyant", "calm",
    "candid", "cheery", "civil", "clever", "cloudy", "coastal", "copper", "cordial", "cosmic", "crisp", "curious", "dapper", "daring", "dashing", "deft",
    "dewy", "dreamy", "eager", "earnest", "elegant", "fair", "fancy", "festive", "fleet", "floral", "fluent", "fond", "frosty", "gallant", "genial", "gentle",
    "gilded", "gliding", "glossy", "glowing", "grand", "grassy", "happy", "hardy", "hearty", "hilly", "honest", "humble", "humming", "icy", "jaunty", "jolly",
    "jovial", "joyful", "keen", "kind", "leafy", "lilting", "limber", "lively", "lofty", "loyal", "lucid", "lucky", "lunar", "lush", "mellow", "melodic",
    "merry", "mighty", "mild", "minty", "misty", "modest", "mossy", "neat", "nifty", "nimble", "noble", "patient", "pearly", "placid", "playful", "plucky",
    "plush", "polar", "polite", "proud", "quick", "quiet", "radiant", "rapid", "regal", "robust", "royal", "rustic", "sandy", "serene", "shiny", "silken",
    "silver", "sleek", "smooth", "snowy", "soaring", "solar", "spry", "starry", "stately", "steady", "stellar", "sunny", "swift", "tidy", "vivid", "warm",
    "witty",
];

const SECOND: [&str; 128] = [
    "acorn", "alder", "anchor", "aspen", "badger", "bamboo", "basin", "beacon", "beaver", "birch", "bison", "bluff", "brook", "canyon", "cedar", "cliff",
    "cloud", "clover", "comet", "condor", "coral", "cove", "crane", "creek", "cricket", "cypress", "daisy", "deer", "delta", "dolphin", "dove", "dune",
    "eagle", "elm", "ember", "falcon", "fern", "finch", "fjord", "forest", "fox", "geyser", "glacier", "glade", "grove", "gull", "harbor", "hare", "hawk",
    "heron", "hill", "horizon", "ibis", "inlet", "iris", "island", "ivy", "jasmine", "jasper", "jay", "juniper", "kestrel", "lagoon", "lake", "lantern",
    "lark", "laurel", "lilac", "lily", "linden", "lotus", "lynx", "magpie", "maple", "meadow", "mesa", "moon", "moose", "oak", "oasis", "ocean", "opal",
    "orbit", "orca", "orchard", "orchid", "osprey", "otter", "owl", "pebble", "petal", "pine", "planet", "plover", "pond", "poppy", "prairie", "puffin",
    "quail", "quarry", "quartz", "raven", "reef", "ridge", "river", "robin", "salmon", "shore", "sparrow", "spruce", "star", "summit", "swan", "thistle",
    "tiger", "timber", "topaz", "tulip", "tundra", "turtle", "valley", "walnut", "wave", "willow", "wolf", "wren", "yarrow", "zephyr",
];

/// The digits of a hash without what is before them: `sh2_`, or the `#` of a short one.
fn hex_of(hash: &str) -> &str {
    crate::hash::split_hash(hash).map_or(hash, |(_, hex)| hex).trim_start_matches('#')
}

/// The digits shown beside a version's name.
pub fn digits_of(hash: &str) -> &str {
    let hex = hex_of(hash);
    hex.get(..6).unwrap_or(hex)
}

fn byte(hash: &str, i: usize) -> Option<usize> {
    let two = hex_of(hash).get(2 * i..2 * i + 2)?;
    two.bytes().all(|b| b.is_ascii_hexdigit()).then(|| usize::from_str_radix(two, 16).ok())?
}

/// What a version is called. None for what is no hash.
pub fn name_of(hash: &str) -> Option<String> {
    Some(format!("{}-{}", FIRST[byte(hash, 0)? % FIRST.len()], SECOND[byte(hash, 1)? % SECOND.len()]))
}

/// The number of a version's color, below [`COLORS`].
pub fn color_of(hash: &str) -> Option<usize> {
    Some(byte(hash, 2)? % COLORS)
}

/// Whether this is what someone would call a version: `keen-meadow`.
pub fn is_name(said: &str) -> bool {
    said.split_once('-').is_some_and(|(a, b)| FIRST.contains(&a) && SECOND.contains(&b))
}

/// Whether someone means this version: by its whole hash, the first digits of it (with a `#` before
/// them or without) or its name.
pub fn is_meant(hash: &str, said: &str) -> bool {
    let digits = said.trim_start_matches('#');
    hash == said || (digits.len() >= 4 && hash != hex_of(hash) && hex_of(hash).starts_with(digits)) || name_of(hash).is_some_and(|n| n == said)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const SOME: &str = "sh2_29cf17ab0011223344556677889900aabbccddeeff00112233445566778899aa";

    #[test]
    fn a_name_is_the_first_digits_in_words() {
        assert_eq!(name_of(SOME).as_deref(), Some("fluent-oasis"));
        assert_eq!((digits_of(SOME), color_of(SOME)), ("29cf17", Some(3)));
        // The same from a short hash, and from its digits alone.
        for short in ["#29cf17ab00", "29cf17"] {
            assert_eq!((name_of(short), digits_of(short), color_of(short)), (name_of(SOME), "29cf17", Some(3)));
        }
        assert_eq!((name_of("sh2_00007f"), name_of("sh2_ffff00")), (Some("agile-acorn".into()), Some("witty-zephyr".into())));
        assert_eq!((name_of("main"), name_of(""), color_of("29cf")), (None, None, None));
    }

    #[test]
    fn a_version_is_meant_by_its_hash_its_digits_or_its_name() {
        for said in [SOME, "#29cf17ab00", "29cf17", "29cf", "fluent-oasis"] {
            assert!(is_meant(SOME, said), "{said}");
        }
        for said in ["29c", "29cf18", "fluent", "fluent-otter", "", "main"] {
            assert!(!is_meant(SOME, said), "{said}");
        }
        assert!(is_name("fluent-oasis") && !is_name("fix-oasis") && !is_name("fluent") && !is_name("fluent-oasis-2"));
    }

    #[test]
    fn no_word_is_there_twice_and_all_are_short() {
        let all: HashSet<&str> = FIRST.into_iter().chain(SECOND).collect();
        assert_eq!(all.len(), 256);
        assert!(all.iter().all(|w| (3..=7).contains(&w.len()) && w.bytes().all(|b| b.is_ascii_lowercase())));
    }
}
