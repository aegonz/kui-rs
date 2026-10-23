//! The CPU oracle (`kui_test::oracle`) against kui's frames for the
//! asymmetric corpus.
//!
//! Every fixture renders in the oracle. On macOS, every fixture that lists
//! no known defect matches it within its tolerance class, and every one
//! that lists one does not: a fixed defect must be cleared from
//! `known_defects` in the PR that fixes it. Mirrored frames fail.
//!
//! A golden re-baseline writes no frame the oracle rejects, unless the
//! fixture lists a known defect. The tests of that rule draw no GPU frame,
//! so they run on every platform.
//!
//! macOS only where kui's frames are compared: the goldens are Metal
//! output.

#![cfg(feature = "pixels")]

use std::path::{Path, PathBuf};

use image::RgbaImage;
use image::imageops::flip_vertical;
use kui::layout::{Rect, Size};
use kui::render::Primitive;
use kui::style::Color;
use kui_test::golden_corpus::{
    GOLDEN_SCALES, GoldenFixture, assert_corpus_golden_in, asymmetric_corpus, golden_id,
    oracle_renderer,
};
use kui_test::oracle::{OracleFrame, OracleTolerance};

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

/// A scratch golden directory of this test process, emptied first.
fn scratch_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kui-oracle-gate-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Run `f`, which must panic, and return its panic message.
fn panic_message(f: impl FnOnce()) -> String {
    let payload =
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)).expect_err("expected a panic");
    payload
        .downcast_ref::<String>()
        .cloned()
        .or_else(|| {
            payload
                .downcast_ref::<&str>()
                .map(|text| (*text).to_owned())
        })
        .unwrap_or_default()
}

fn read_png(path: &Path) -> RgbaImage {
    image::open(path)
        .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
        .to_rgba8()
}

fn flat_fixture() -> GoldenFixture {
    asymmetric_corpus()
        .into_iter()
        .find(|fixture| fixture.id == "flat")
        .expect("the corpus has the flat fixture")
}

/// A re-baseline writes no golden the oracle rejects. The flat fixture's
/// golden is written from the oracle's own frame; a vertically mirrored
/// frame is refused and leaves that golden as it was.
#[test]
fn a_refresh_refuses_a_frame_the_oracle_rejects() {
    let fixture = flat_fixture();
    let dir = scratch_dir("refresh");
    let good = oracle_frame(&fixture, 1.0).image().clone();
    assert_corpus_golden_in(&dir, &fixture, 1.0, &good, true);
    let mirrored = flip_vertical(&good);
    let message = panic_message(|| assert_corpus_golden_in(&dir, &fixture, 1.0, &mirrored, true));
    assert!(
        message.contains("Refusing to write pixel golden `flat@1x`"),
        "{message}"
    );
    assert!(message.contains("differs from the CPU oracle"), "{message}");
    assert_eq!(read_png(&dir.join("flat@1x.png")), good);
}

/// Nor is a missing golden written from a frame the oracle rejects, with or
/// without update mode.
#[test]
fn a_missing_golden_is_not_written_from_a_frame_the_oracle_rejects() {
    let fixture = flat_fixture();
    let dir = scratch_dir("missing");
    let mirrored = flip_vertical(oracle_frame(&fixture, 1.0).image());
    for update in [false, true] {
        let message =
            panic_message(|| assert_corpus_golden_in(&dir, &fixture, 1.0, &mirrored, update));
        assert!(
            message.contains("Refusing to write pixel golden `flat@1x`"),
            "{message}"
        );
        assert!(!dir.join("flat@1x.png").exists(), "update {update}");
    }
}

/// A fixture that lists a known defect encodes it on purpose, so its golden
/// is refreshed without the oracle. Once the id is cleared, a frame the
/// oracle rejects is refused.
#[test]
fn clearing_a_known_defect_takes_an_oracle_pass() {
    let fixture = GoldenFixture {
        id: "oracle_gate_known_defect",
        logical_size: Size::new(8.0, 8.0),
        frames: 1,
        primitives: vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 8.0, 4.0),
            Color::RED,
        )],
        boundary_slices: Vec::new(),
        oracle: OracleTolerance::EXACT,
        known_defects: &["GATE-TEST"],
    };
    let dir = scratch_dir("known-defect");
    let golden = dir.join("oracle_gate_known_defect@1x.png");
    let mirrored = flip_vertical(oracle_frame(&fixture, 1.0).image());
    assert_corpus_golden_in(&dir, &fixture, 1.0, &mirrored, true);
    assert_eq!(read_png(&golden), mirrored, "written without the oracle");

    let cleared = GoldenFixture {
        known_defects: &[],
        ..fixture
    };
    let blank = RgbaImage::new(8, 8);
    let message = panic_message(|| assert_corpus_golden_in(&dir, &cleared, 1.0, &blank, true));
    assert!(
        message.contains("Refusing to write pixel golden `oracle_gate_known_defect@1x`"),
        "{message}"
    );
    assert_eq!(read_png(&golden), mirrored, "the golden is left as it was");
}

/// A frame that is not the oracle frame's size is refused as one the oracle
/// rejects is, and the refusal names both sizes.
#[test]
fn a_frame_of_another_size_is_refused_with_both_sizes() {
    let fixture = flat_fixture();
    let dir = scratch_dir("size");
    let (width, height) = oracle_frame(&fixture, 1.0).image().dimensions();
    let narrow = RgbaImage::new(width - 1, height);
    for update in [false, true] {
        let message =
            panic_message(|| assert_corpus_golden_in(&dir, &fixture, 1.0, &narrow, update));
        assert!(
            message.contains("Refusing to write pixel golden `flat@1x`"),
            "{message}"
        );
        assert!(
            message.contains(&format!("{}x{height}", width - 1)),
            "{message}"
        );
        assert!(message.contains(&format!("{width}x{height}")), "{message}");
        assert!(!dir.join("flat@1x.png").exists(), "update {update}");
    }
}

#[cfg(target_os = "macos")]
mod against_kui {
    use image::imageops::flip_horizontal;
    use kui_test::golden_corpus::{golden_renderer, render_fixture};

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
