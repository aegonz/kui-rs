//! The CPU oracle (`kui_test::oracle`) against kui's frames for the
//! asymmetric corpus.
//!
//! Every fixture renders in the oracle. On macOS, every fixture that lists
//! no known defect matches it within its tolerance class, and every one
//! that lists one does not: a fixed defect must be cleared from
//! `known_defects` in the PR that fixes it. Mirrored frames fail.
//!
//! macOS only where kui's frames are compared: the goldens are Metal
//! output.

#![cfg(feature = "pixels")]

use kui_test::golden_corpus::{
    GOLDEN_SCALES, GoldenFixture, asymmetric_corpus, golden_id, oracle_renderer,
};
use kui_test::oracle::OracleFrame;

fn oracle_frame(fixture: &GoldenFixture, scale: f32) -> OracleFrame {
    oracle_renderer()
        .render(&fixture.primitives, fixture.logical_size, scale)
        .unwrap_or_else(|error| panic!("{}: {error}", golden_id(fixture, scale)))
}

#[test]
fn every_corpus_fixture_renders_in_the_oracle() {
    for fixture in asymmetric_corpus() {
        for scale in GOLDEN_SCALES {
            let frame = oracle_frame(&fixture, scale);
            let size = |logical: f32| (logical * scale).round() as u32;
            assert_eq!(
                frame.image().dimensions(),
                (
                    size(fixture.logical_size.width),
                    size(fixture.logical_size.height)
                ),
                "{}",
                golden_id(&fixture, scale)
            );
            assert!(
                frame.image().pixels().any(|pixel| pixel.0[3] > 0),
                "{} draws nothing in the oracle",
                golden_id(&fixture, scale)
            );
        }
    }
}

#[cfg(target_os = "macos")]
mod against_kui {
    use image::imageops::{flip_horizontal, flip_vertical};
    use kui_test::golden_corpus::{golden_renderer, render_fixture};
    use kui_test::oracle::OracleTolerance;

    use super::*;

    fn kui_frame(fixture: &GoldenFixture, scale: f32) -> image::RgbaImage {
        render_fixture(&mut golden_renderer(), fixture, scale)
    }

    #[test]
    fn fixtures_without_known_defects_match_the_oracle() {
        let mut failures = Vec::new();
        for fixture in asymmetric_corpus()
            .into_iter()
            .filter(|fixture| fixture.known_defects.is_empty())
        {
            for scale in GOLDEN_SCALES {
                let report = oracle_frame(&fixture, scale)
                    .compare(&kui_frame(&fixture, scale), fixture.oracle);
                if !report.passed {
                    failures.push(format!("{}: {report}", golden_id(&fixture, scale)));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "kui differs from the oracle:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn fixtures_with_known_defects_fail_the_oracle() {
        for fixture in asymmetric_corpus()
            .into_iter()
            .filter(|fixture| !fixture.known_defects.is_empty())
        {
            for scale in GOLDEN_SCALES {
                let report = oracle_frame(&fixture, scale)
                    .compare(&kui_frame(&fixture, scale), fixture.oracle);
                assert!(
                    !report.passed,
                    "{} lists {:?} but matches the oracle: clear the id in the PR that fixed it",
                    golden_id(&fixture, scale),
                    fixture.known_defects
                );
            }
        }
    }

    #[test]
    fn a_vertically_mirrored_frame_fails_the_oracle() {
        let fixture = asymmetric_corpus()
            .into_iter()
            .find(|fixture| fixture.id == "flat")
            .expect("the corpus has the flat fixture");
        for scale in GOLDEN_SCALES {
            let mirrored = flip_vertical(&kui_frame(&fixture, scale));
            let report = oracle_frame(&fixture, scale).compare(&mirrored, fixture.oracle);
            assert!(!report.passed, "{}", golden_id(&fixture, scale));
            assert!(report.interior_failures > 0, "{report}");
        }
    }

    #[test]
    fn every_passing_frame_fails_when_flipped() {
        for fixture in asymmetric_corpus()
            .into_iter()
            .filter(|fixture| fixture.known_defects.is_empty())
        {
            for scale in GOLDEN_SCALES {
                let oracle = oracle_frame(&fixture, scale);
                let frame = kui_frame(&fixture, scale);
                for (flip, flipped) in [
                    ("vertically", flip_vertical(&frame)),
                    ("horizontally", flip_horizontal(&frame)),
                ] {
                    assert!(
                        !oracle.compare(&flipped, fixture.oracle).passed,
                        "{} flipped {flip} still matches the oracle",
                        golden_id(&fixture, scale)
                    );
                }
            }
        }
    }

    /// Calibration aid: each fixture's worst interior and edge difference
    /// from the oracle, from which the `OracleTolerance` classes are set.
    #[test]
    #[ignore = "calibration aid: prints each fixture's worst deltas against the oracle"]
    fn calibrate_oracle_tolerances() {
        for fixture in asymmetric_corpus() {
            for scale in GOLDEN_SCALES {
                let report = oracle_frame(&fixture, scale)
                    .compare(&kui_frame(&fixture, scale), OracleTolerance::EXACT);
                println!(
                    "{} {:?} {:?}: worst interior {}, worst edge {} ({} interior and {} edge pixels over EXACT)",
                    golden_id(&fixture, scale),
                    fixture.oracle,
                    fixture.known_defects,
                    report.worst_interior,
                    report.worst_edge,
                    report.interior_failures,
                    report.edge_failures,
                );
            }
        }
    }
}
