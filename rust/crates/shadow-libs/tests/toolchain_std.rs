//! Its own test binary: it switches the process's hash version.

/// TOOLCHAIN_STD is what STD_SOURCES builds to in each hash version, so checking a pin against
/// it needs no build of std.
#[tokio::test]
async fn toolchain_std_hashes_are_what_std_builds() {
    for (hv, want) in shadow_libs::TOOLCHAIN_STD {
        shadow_core::hash::set_write_version(hv).unwrap();
        let built = shadow_libs::build_std(shadow_libs::STD_SOURCES, shadow_libs::STD_VERSION).await.unwrap();
        assert_eq!(
            &built.hash,
            want,
            "std {} in {hv} builds to {}: update TOOLCHAIN_STD (a std change is a new std release)",
            shadow_libs::STD_VERSION,
            built.hash
        );
    }
    shadow_core::hash::set_write_version("sh1").unwrap();
}
