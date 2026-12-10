//! The package's SemVer version in the Info.plist's two forms: the short
//! version is `major.minor.patch`, and the derived build is one to three
//! integers that sort as SemVer does, pre-releases included.

use kui_bundle::version::{SemVer, is_bundle_version};

/// The short version and the derived build of `text`.
fn forms(text: &str) -> (String, String) {
    let version = SemVer::parse(text).unwrap_or_else(|| panic!("{text} parses"));
    let build = version
        .build()
        .unwrap_or_else(|why| panic!("{text} has a build: {why}"));
    (version.short(), build)
}

/// The build's integers, compared as LaunchServices and an updater compare
/// them: integer by integer.
fn integers(build: &str) -> Vec<u64> {
    build
        .split('.')
        .map(|part| part.parse().unwrap_or_else(|_| panic!("{build}")))
        .collect()
}

#[test]
fn each_stage_maps_to_apples_integers() {
    for (version, short, build) in [
        ("1.0.0-alpha.1", "1.0.0", "1.0.10001"),
        ("1.0.0-beta.2", "1.0.0", "1.0.20002"),
        ("1.0.0-rc.10", "1.0.0", "1.0.30010"),
        ("1.0.0", "1.0.0", "1.0.90000"),
        ("0.32.1", "0.32.1", "0.32.190000"),
        ("1.0.0-alpha.0", "1.0.0", "1.0.10000"),
        ("1.0.0-alpha.9999", "1.0.0", "1.0.19999"),
        ("2.13.7-rc.3", "2.13.7", "2.13.730003"),
        // SemVer gives build metadata no order: both forms leave it out.
        ("1.0.0-rc.1+abc.5", "1.0.0", "1.0.30001"),
        ("2.3.4+20261210", "2.3.4", "2.3.490000"),
        // The largest patch a derived build holds: 32 signed bits.
        ("1.0.21473", "1.0.21473", "1.0.2147390000"),
        ("1.0.21473-alpha.1", "1.0.21473", "1.0.2147310001"),
    ] {
        let (got_short, got_build) = forms(version);
        assert_eq!(
            (got_short.as_str(), got_build.as_str()),
            (short, build),
            "{version}"
        );
        assert!(
            is_bundle_version(&got_short) && is_bundle_version(&got_build),
            "{version}: both forms are Apple's"
        );
    }
}

/// Each version in SemVer order gets a greater build than the one before
/// it: numbers compare as numbers (rc.9 before rc.10), stages in order,
/// and a release after its own pre-releases.
#[test]
fn builds_sort_as_semver_does() {
    let ordered = [
        "0.32.1",
        "0.32.2-alpha.1",
        "0.32.2",
        "0.33.0-rc.1",
        "0.33.0",
        "1.0.0-alpha.0",
        "1.0.0-alpha.1",
        "1.0.0-alpha.2",
        "1.0.0-alpha.9",
        "1.0.0-alpha.10",
        "1.0.0-alpha.9999",
        "1.0.0-beta.1",
        "1.0.0-beta.2",
        "1.0.0-beta.11",
        "1.0.0-rc.1",
        "1.0.0-rc.9",
        "1.0.0-rc.10",
        "1.0.0",
        "1.0.1-alpha.1",
        "1.0.1",
        "1.0.10-alpha.1",
        "1.0.10",
        "1.1.0-alpha.1",
        "1.1.0",
        "2.0.0-alpha.1",
    ];
    for pair in ordered.windows(2) {
        let (earlier, later) = (forms(pair[0]).1, forms(pair[1]).1);
        assert!(
            integers(&earlier) < integers(&later),
            "{} gave {earlier}, {} gave {later}",
            pair[0],
            pair[1]
        );
    }
}

/// Only `alpha.N`, `beta.N` and `rc.N` are encoded; any other pre-release,
/// a number over 9999, or a patch over 21473 has no derived build. The
/// short version is still there.
#[test]
fn other_pre_releases_have_no_derived_build() {
    for (version, short, why) in [
        ("1.0.0-dev", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha.1.2", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha.x", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha.01", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-Alpha.1", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-pre.1", "1.0.0", "alpha.N, beta.N or rc.N"),
        ("1.0.0-alpha.10000", "1.0.0", "at most 9999"),
        ("1.0.21474", "1.0.21474", "2147483647"),
        ("1.0.21474-alpha.1", "1.0.21474", "2147483647"),
        ("1.0.99999999999-rc.1", "1.0.99999999999", "2147483647"),
    ] {
        let parsed = SemVer::parse(version).unwrap_or_else(|| panic!("{version} parses"));
        assert_eq!(parsed.short(), short, "{version}");
        let why_not = parsed.build().expect_err(version);
        assert!(why_not.contains(why), "{version}: {why_not}");
    }
}

/// A text whose `major.minor.patch` is not SemVer's is not a version.
#[test]
fn a_text_that_is_not_semver_is_not_parsed() {
    for text in [
        "", "1", "1.0", "1.0.0.0", "01.0.0", "1.00.0", "1.0.-1", "a.b.c", "1..0", "1.0.0-",
        "1.0.0+", " 1.0.0", "1.0.0 ",
    ] {
        assert_eq!(SemVer::parse(text), None, "{text:?}");
    }
    assert_eq!(
        SemVer::parse("0.0.0"),
        Some(SemVer {
            major: 0,
            minor: 0,
            patch: 0,
            pre: ""
        }),
        "the control: zeros are SemVer"
    );
}

/// The patch limit keeps every derived third integer within `i32::MAX`.
#[test]
fn the_patch_limit_fits_32_signed_bits() {
    use kui_bundle::version::{MAX_NUMBER, MAX_PATCH, RELEASE_STAGE};
    let largest = MAX_PATCH * 100_000 + RELEASE_STAGE * 10_000 + MAX_NUMBER;
    assert!(i32::try_from(largest).is_ok(), "{largest}");
    assert!(
        i32::try_from((MAX_PATCH + 1) * 100_000 + RELEASE_STAGE * 10_000).is_err(),
        "the control: one more patch's release would pass it"
    );
}

/// Apple's form: one to three integers of ASCII digits joined by `.`.
#[test]
fn a_bundle_version_is_one_to_three_integers() {
    for text in ["0", "42", "007", "1.2", "1.0.10001"] {
        assert!(is_bundle_version(text), "{text}");
    }
    for text in [
        "",
        "1.2.3.4",
        "1.0.0-alpha.1",
        "4a",
        "1..2",
        ".1",
        "1.",
        " 1",
        "-1",
        "١",
    ] {
        assert!(!is_bundle_version(text), "{text:?}");
    }
}
