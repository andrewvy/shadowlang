//! Its own test binary: it switches the process's hash version.

/// KNOWN_STD is what a kept source builds to, in both hash versions: the list can't drift from
/// the releases it vouches for. Later releases can't be built here, since the checker has become
/// stricter than their source; `corpus/projects/` has what their own toolchain stored.
#[tokio::test]
async fn known_std_hashes_are_what_their_source_builds() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../corpus/std");
    for version in ["0.1.0"] {
        let dir = format!("{root}/{version}");
        let mut files: Vec<(String, String)> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == "shd"))
            .map(|p| (p.file_name().unwrap().to_str().unwrap().to_string(), std::fs::read_to_string(&p).unwrap()))
            .collect();
        files.sort();
        let sources: Vec<(&str, &str)> = files.iter().map(|(n, t)| (n.as_str(), t.as_str())).collect();
        for hv in ["sh1", "sh2"] {
            shadow_core::hash::set_write_version(hv).unwrap();
            let built = shadow_libs::build_std(&sources, version).await.unwrap();
            assert!(
                shadow_libs::KNOWN_STD.contains(&(version, built.hash.as_str())),
                "std {version} in {hv} builds to {}, which KNOWN_STD doesn't list",
                built.hash
            );
        }
    }
    shadow_core::hash::set_write_version("sh1").unwrap();
}
