//! Pixel goldens: PNG snapshots of rendered frames, compared with a tolerance.
//!
//! [`assert_pixel_golden`] compares an [`image::RgbaImage`] with
//! `<CARGO_MANIFEST_DIR>/tests/golden_pixels/<id>.png`.
//!
//! - A missing golden is written and the assertion still fails, so every new
//!   golden is reviewed before it is trusted.
//! - Set `KUI_UPDATE_GOLDEN=1`, the same switch as
//!   `kui::render::assert_primitives_snapshot`, to write or refresh goldens.
//!   Update mode rewrites a golden only when it is missing, unreadable, a
//!   different size, or beyond the tolerance. A golden within tolerance stays
//!   byte-identical, so a re-baseline touches exactly the goldens that drifted.
//! - [`assert_pixel_golden_gated`] asks a gate before it writes a golden,
//!   missing or refreshed. A gate that refuses fails the assertion and leaves
//!   the golden as it was. The corpus gates on the CPU oracle
//!   ([`crate::golden_corpus::assert_corpus_golden`]).
//! - On drift or a size change the live frame is written to
//!   `<temp_dir>/kui-pixel-golden-failures-<pid>/<id>.actual.png`, one
//!   directory per test process so concurrent worktrees and sessions never
//!   overwrite each other's artifacts. `<pid>` is the test binary's process
//!   id. The panic message names the file, or says why it could not be
//!   written.

use std::path::{Path, PathBuf};

use image::RgbaImage;

/// Environment variable that switches golden assertions to write mode.
pub const UPDATE_GOLDEN_ENV: &str = "KUI_UPDATE_GOLDEN";

/// How far a rendered frame may drift from its golden and still match.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelTolerance {
    /// Largest per-channel absolute difference that still counts as equal.
    pub channel: u8,
    /// Number of pixels allowed to exceed `channel`.
    pub max_differing_pixels: u32,
}

impl PixelTolerance {
    /// Bit-exact comparison.
    pub const EXACT: Self = Self {
        channel: 0,
        max_differing_pixels: 0,
    };

    /// Default for GPU output.
    ///
    /// Absorbs last-bit rounding differences between Apple GPUs while staying
    /// far below the change a mirrored or missing composite makes.
    pub const GPU: Self = Self {
        channel: 3,
        max_differing_pixels: 8,
    };
}

/// Result of comparing two same-sized images.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PixelDiff {
    /// Pixels where at least one channel differs by more than the tolerance.
    pub differing_pixels: u32,
    /// Largest per-channel absolute difference anywhere in the image.
    pub max_channel_delta: u8,
    /// First pixel beyond the tolerance in row-major order, as `(x, y)`.
    pub first_difference: Option<(u32, u32)>,
}

/// Compare two images pixel by pixel.
///
/// # Panics
///
/// Panics when the images differ in size.
#[must_use]
pub fn diff_images(expected: &RgbaImage, actual: &RgbaImage, channel_tolerance: u8) -> PixelDiff {
    assert_eq!(
        expected.dimensions(),
        actual.dimensions(),
        "pixel diff needs same-sized images",
    );
    let mut diff = PixelDiff::default();
    for (x, y, want) in expected.enumerate_pixels() {
        let got = actual.get_pixel(x, y);
        let delta = want
            .0
            .iter()
            .zip(got.0.iter())
            .map(|(a, b)| a.abs_diff(*b))
            .max()
            .unwrap_or(0);
        diff.max_channel_delta = diff.max_channel_delta.max(delta);
        if delta > channel_tolerance {
            diff.differing_pixels += 1;
            if diff.first_difference.is_none() {
                diff.first_difference = Some((x, y));
            }
        }
    }
    diff
}

/// Path of the golden PNG for `id` in the calling crate's `tests/golden_pixels/`.
#[must_use]
pub fn pixel_golden_path(id: &str) -> PathBuf {
    golden_dir().join(format!("{id}.png"))
}

fn golden_dir() -> PathBuf {
    std::env::var_os("CARGO_MANIFEST_DIR")
        .map_or_else(|| PathBuf::from("crates/kui-test"), PathBuf::from)
        .join("tests")
        .join("golden_pixels")
}

/// Assert that `actual` matches the golden `id` within `tolerance`.
///
/// When `KUI_UPDATE_GOLDEN` is set, rewrites the golden instead of failing,
/// but only when it is missing, unreadable, a different size, or beyond
/// `tolerance`.
#[track_caller]
pub fn assert_pixel_golden(id: &str, actual: &RgbaImage, tolerance: PixelTolerance) {
    let update = std::env::var_os(UPDATE_GOLDEN_ENV).is_some();
    assert_pixel_golden_in(&golden_dir(), id, actual, tolerance, update);
}

/// [`assert_pixel_golden`] with an explicit golden directory and update mode.
#[track_caller]
pub fn assert_pixel_golden_in(
    dir: &Path,
    id: &str,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
    update: bool,
) {
    check_pixel_golden(dir, &failure_dir(), id, actual, tolerance, update);
}

/// A check a frame must pass before it is written as a golden: `Ok(())`
/// to write it, `Err(reason)` to refuse.
type Gate<'a> = &'a dyn Fn(&RgbaImage) -> Result<(), String>;

/// [`assert_pixel_golden`], asking `gate` before any golden is written.
///
/// A golden is written when it is missing, and under `KUI_UPDATE_GOLDEN`
/// when the frame does not match it. Before either write, `gate(actual)`
/// must return `Ok(())`. On `Err(reason)` the assertion fails with the
/// reason and the golden is left as it was. A frame that matches its golden
/// never asks the gate.
#[track_caller]
pub fn assert_pixel_golden_gated(
    id: &str,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
    gate: &dyn Fn(&RgbaImage) -> Result<(), String>,
) {
    let update = std::env::var_os(UPDATE_GOLDEN_ENV).is_some();
    assert_pixel_golden_gated_in(&golden_dir(), id, actual, tolerance, update, gate);
}

/// [`assert_pixel_golden_gated`] with an explicit golden directory and
/// update mode.
#[track_caller]
pub fn assert_pixel_golden_gated_in(
    dir: &Path,
    id: &str,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
    update: bool,
    gate: &dyn Fn(&RgbaImage) -> Result<(), String>,
) {
    check_pixel_golden_gated(dir, &failure_dir(), id, actual, tolerance, update, gate);
}

/// `<temp_dir>/kui-pixel-golden-failures-<pid>`: per test process, so
/// concurrent worktrees and sessions keep their own failure artifacts.
fn failure_dir() -> PathBuf {
    std::env::temp_dir().join(format!("kui-pixel-golden-failures-{}", std::process::id()))
}

/// Why a frame does not match its golden.
enum Mismatch {
    Unreadable(image::ImageError),
    Size { golden: (u32, u32) },
    Drift(PixelDiff),
}

fn compare_with_golden(
    path: &Path,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
) -> Option<Mismatch> {
    let expected = match image::open(path) {
        Ok(expected) => expected.to_rgba8(),
        Err(err) => return Some(Mismatch::Unreadable(err)),
    };
    if expected.dimensions() != actual.dimensions() {
        return Some(Mismatch::Size {
            golden: expected.dimensions(),
        });
    }
    let diff = diff_images(&expected, actual, tolerance.channel);
    (diff.differing_pixels > tolerance.max_differing_pixels).then_some(Mismatch::Drift(diff))
}

#[track_caller]
fn check_pixel_golden(
    dir: &Path,
    failure_dir: &Path,
    id: &str,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
    update: bool,
) {
    check_pixel_golden_gated(dir, failure_dir, id, actual, tolerance, update, &|_| Ok(()));
}

#[track_caller]
fn check_pixel_golden_gated(
    dir: &Path,
    failure_dir: &Path,
    id: &str,
    actual: &RgbaImage,
    tolerance: PixelTolerance,
    update: bool,
    gate: Gate<'_>,
) {
    let path = dir.join(format!("{id}.png"));
    if !path.exists() {
        refuse_unless_gated(id, actual, gate);
        write_golden(dir, &path, actual);
        assert!(
            update,
            "Wrote new pixel golden at {}; review it, then re-run the test",
            path.display(),
        );
        return;
    }
    let Some(mismatch) = compare_with_golden(&path, actual, tolerance) else {
        return;
    };
    if update {
        refuse_unless_gated(id, actual, gate);
        write_golden(dir, &path, actual);
        return;
    }
    match mismatch {
        Mismatch::Unreadable(err) => panic!("read pixel golden {}: {err}", path.display()),
        Mismatch::Size {
            golden: (golden_width, golden_height),
        } => {
            let (width, height) = actual.dimensions();
            let failure = write_failure_image(failure_dir, id, actual);
            panic!(
                "Pixel golden `{id}` changed size: golden {golden_width}x{golden_height}, \
                 actual {width}x{height}.\nGolden: {}\nActual: {failure}\n\
                 Run with `{UPDATE_GOLDEN_ENV}=1` to refresh after review.",
                path.display(),
            );
        }
        Mismatch::Drift(diff) => {
            let failure = write_failure_image(failure_dir, id, actual);
            panic!(
                "Pixel golden drift for `{id}`: {} pixels differ by more than {} (allowed {}), \
                 max channel delta {}, first at {:?}.\nGolden: {}\nActual: {failure}\n\
                 Run with `{UPDATE_GOLDEN_ENV}=1` to refresh after review.",
                diff.differing_pixels,
                tolerance.channel,
                tolerance.max_differing_pixels,
                diff.max_channel_delta,
                diff.first_difference,
                path.display(),
            );
        }
    }
}

/// Panic, writing nothing, unless `gate` accepts `actual` as golden `id`.
#[track_caller]
fn refuse_unless_gated(id: &str, actual: &RgbaImage, gate: Gate<'_>) {
    if let Err(reason) = gate(actual) {
        panic!("Refusing to write pixel golden `{id}`: {reason}");
    }
}

fn write_golden(dir: &Path, path: &Path, actual: &RgbaImage) {
    std::fs::create_dir_all(dir)
        .unwrap_or_else(|err| panic!("create pixel golden dir {}: {err}", dir.display()));
    actual
        .save(path)
        .unwrap_or_else(|err| panic!("write pixel golden {}: {err}", path.display()));
}

/// Save `actual` as `<dir>/<id>.actual.png`. Returns the text a failure
/// message shows after `Actual:`: the file's path, or why it is missing.
fn write_failure_image(dir: &Path, id: &str, actual: &RgbaImage) -> String {
    let path = dir.join(format!("{id}.actual.png"));
    let written = std::fs::create_dir_all(dir)
        .map_err(image::ImageError::IoError)
        .and_then(|()| actual.save(&path));
    match written {
        Ok(()) => path.display().to_string(),
        Err(err) => format!("{} could not be written: {err}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    fn solid(width: u32, height: u32, rgba: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixel(width, height, Rgba(rgba))
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kui-goldens-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// `golden` with its top half painted red: far beyond any tolerance.
    fn top_half_red(golden: &RgbaImage) -> RgbaImage {
        let mut mirrored = golden.clone();
        for x in 0..golden.width() {
            for y in 0..golden.height() / 2 {
                mirrored.put_pixel(x, y, Rgba([255, 0, 0, 255]));
            }
        }
        mirrored
    }

    fn read_png(path: &Path) -> RgbaImage {
        image::open(path)
            .unwrap_or_else(|err| panic!("read {}: {err}", path.display()))
            .to_rgba8()
    }

    /// Run `f`, which must panic, and return its panic message.
    fn panic_message(f: impl FnOnce()) -> String {
        let payload = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
            .expect_err("expected a panic");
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

    #[test]
    fn identical_images_have_no_difference() {
        let image = solid(4, 3, [10, 20, 30, 255]);
        assert_eq!(diff_images(&image, &image, 0), PixelDiff::default());
    }

    #[test]
    fn differences_within_the_channel_tolerance_are_ignored() {
        let expected = solid(4, 4, [100, 100, 100, 255]);
        let mut actual = expected.clone();
        actual.put_pixel(1, 2, Rgba([102, 100, 99, 255]));
        let diff = diff_images(&expected, &actual, 2);
        assert_eq!(diff.differing_pixels, 0);
        assert_eq!(diff.max_channel_delta, 2);
        assert_eq!(diff.first_difference, None);
    }

    #[test]
    fn differences_beyond_the_channel_tolerance_are_counted_in_row_major_order() {
        let expected = solid(4, 4, [0, 0, 0, 255]);
        let mut actual = expected.clone();
        actual.put_pixel(3, 1, Rgba([0, 0, 9, 255]));
        actual.put_pixel(0, 2, Rgba([255, 0, 0, 255]));
        let diff = diff_images(&expected, &actual, 2);
        assert_eq!(diff.differing_pixels, 2);
        assert_eq!(diff.max_channel_delta, 255);
        assert_eq!(diff.first_difference, Some((3, 1)));
    }

    #[test]
    #[should_panic(expected = "same-sized images")]
    fn diff_rejects_mismatched_sizes() {
        let _ = diff_images(&solid(2, 2, [0; 4]), &solid(3, 2, [0; 4]), 0);
    }

    #[test]
    fn update_mode_writes_then_compare_mode_accepts_the_same_frame() {
        let dir = scratch_dir("roundtrip");
        let frame = solid(5, 5, [1, 2, 3, 255]);
        assert_pixel_golden_in(&dir, "roundtrip", &frame, PixelTolerance::EXACT, true);
        assert!(dir.join("roundtrip.png").exists());
        assert_pixel_golden_in(&dir, "roundtrip", &frame, PixelTolerance::EXACT, false);
    }

    #[test]
    #[should_panic(expected = "Wrote new pixel golden")]
    fn a_missing_golden_is_written_and_fails_until_reviewed() {
        let dir = scratch_dir("missing");
        assert_pixel_golden_in(
            &dir,
            "missing",
            &solid(2, 2, [9; 4]),
            PixelTolerance::EXACT,
            false,
        );
    }

    #[test]
    #[should_panic(expected = "Pixel golden drift for `drift`")]
    fn drift_beyond_tolerance_fails() {
        let dir = scratch_dir("drift");
        let failures = scratch_dir("drift-failures");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "drift", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        check_pixel_golden(
            &dir,
            &failures,
            "drift",
            &mirrored,
            PixelTolerance::GPU,
            false,
        );
    }

    #[test]
    fn drift_writes_the_actual_frame_and_names_it() {
        let dir = scratch_dir("drift-artifact");
        let failures = scratch_dir("drift-artifact-failures");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "drifted", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        let message = panic_message(|| {
            check_pixel_golden(
                &dir,
                &failures,
                "drifted",
                &mirrored,
                PixelTolerance::GPU,
                false,
            );
        });
        let artifact = failures.join("drifted.actual.png");
        assert!(
            message.contains(&format!("Actual: {}", artifact.display())),
            "{message}"
        );
        assert_eq!(read_png(&artifact), mirrored);
    }

    #[test]
    fn update_mode_leaves_an_in_tolerance_golden_byte_identical() {
        let dir = scratch_dir("in-tolerance");
        let golden = solid(8, 8, [40, 80, 120, 255]);
        assert_pixel_golden_in(&dir, "steady", &golden, PixelTolerance::GPU, true);
        let path = dir.join("steady.png");
        let before = std::fs::read(&path).expect("read golden bytes");
        // Last-bit GPU drift: one pixel within the channel tolerance and one
        // beyond it, well under `max_differing_pixels`.
        let mut drifted = golden.clone();
        drifted.put_pixel(0, 0, Rgba([42, 79, 121, 255]));
        drifted.put_pixel(7, 7, Rgba([60, 80, 120, 255]));
        assert_pixel_golden_in(&dir, "steady", &drifted, PixelTolerance::GPU, true);
        assert_eq!(
            std::fs::read(&path).expect("re-read golden bytes"),
            before,
            "update mode rewrote a golden that was within tolerance",
        );
    }

    #[test]
    fn update_mode_rewrites_a_golden_that_drifted_beyond_tolerance() {
        let dir = scratch_dir("rebaseline");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "moved", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        assert_pixel_golden_in(&dir, "moved", &mirrored, PixelTolerance::GPU, true);
        assert_eq!(read_png(&dir.join("moved.png")), mirrored);
    }

    #[test]
    fn update_mode_rewrites_a_golden_that_changed_size() {
        let dir = scratch_dir("regrown");
        assert_pixel_golden_in(
            &dir,
            "regrown",
            &solid(4, 4, [7; 4]),
            PixelTolerance::GPU,
            true,
        );
        let larger = solid(6, 5, [7; 4]);
        assert_pixel_golden_in(&dir, "regrown", &larger, PixelTolerance::GPU, true);
        assert_eq!(read_png(&dir.join("regrown.png")), larger);
    }

    #[test]
    fn update_mode_rewrites_an_unreadable_golden() {
        let dir = scratch_dir("corrupt");
        std::fs::create_dir_all(&dir).expect("create scratch dir");
        std::fs::write(dir.join("corrupt.png"), b"not a png").expect("write corrupt golden");
        let frame = solid(3, 3, [5, 6, 7, 255]);
        assert_pixel_golden_in(&dir, "corrupt", &frame, PixelTolerance::EXACT, true);
        assert_eq!(read_png(&dir.join("corrupt.png")), frame);
    }

    #[test]
    fn a_size_change_writes_the_actual_frame_and_names_it() {
        let dir = scratch_dir("resized");
        let failures = scratch_dir("resized-failures");
        assert_pixel_golden_in(
            &dir,
            "resized",
            &solid(4, 4, [1; 4]),
            PixelTolerance::EXACT,
            true,
        );
        let actual = solid(6, 5, [1; 4]);
        let message = panic_message(|| {
            check_pixel_golden(
                &dir,
                &failures,
                "resized",
                &actual,
                PixelTolerance::EXACT,
                false,
            );
        });
        let artifact = failures.join("resized.actual.png");
        assert!(message.contains("changed size"), "{message}");
        assert!(
            message.contains(&format!("Actual: {}", artifact.display())),
            "{message}"
        );
        assert_eq!(read_png(&artifact), actual);
    }

    #[test]
    fn an_unwritable_failure_artifact_is_reported_in_the_panic() {
        let dir = scratch_dir("unwritable-artifact");
        // A regular file where the failure directory should be.
        let blocker = scratch_dir("unwritable-artifact-blocker");
        let _ = std::fs::remove_file(&blocker);
        std::fs::write(&blocker, b"not a directory").expect("write blocker file");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "lost", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        let message = panic_message(|| {
            check_pixel_golden(
                &dir,
                &blocker,
                "lost",
                &mirrored,
                PixelTolerance::GPU,
                false,
            );
        });
        assert!(message.contains("Pixel golden drift"), "{message}");
        assert!(message.contains("could not be written"), "{message}");
        assert!(!blocker.join("lost.actual.png").exists());
    }

    #[test]
    fn failure_artifacts_are_namespaced_per_process() {
        assert_eq!(
            failure_dir(),
            std::env::temp_dir().join(format!("kui-pixel-golden-failures-{}", std::process::id())),
        );
    }

    #[test]
    fn a_failed_golden_write_names_the_path() {
        let dir = scratch_dir("unwritable-golden");
        let message = panic_message(|| {
            assert_pixel_golden_in(
                &dir,
                "missing_parent/golden",
                &solid(2, 2, [1; 4]),
                PixelTolerance::EXACT,
                true,
            );
        });
        let path = dir.join("missing_parent/golden.png");
        assert!(message.contains("write pixel golden"), "{message}");
        assert!(message.contains(&path.display().to_string()), "{message}");
    }

    /// A gate that refuses every frame, and says why.
    fn refuse(_: &RgbaImage) -> Result<(), String> {
        Err("the oracle rejects it".to_owned())
    }

    #[test]
    fn a_refusing_gate_keeps_a_drifted_golden() {
        let dir = scratch_dir("gate-drift");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "gated", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        let message = panic_message(|| {
            assert_pixel_golden_gated_in(
                &dir,
                "gated",
                &mirrored,
                PixelTolerance::GPU,
                true,
                &refuse,
            );
        });
        assert!(
            message.contains("Refusing to write pixel golden `gated`: the oracle rejects it"),
            "{message}"
        );
        assert_eq!(read_png(&dir.join("gated.png")), golden);
    }

    #[test]
    fn a_refusing_gate_writes_no_missing_golden() {
        let dir = scratch_dir("gate-missing");
        let frame = solid(4, 4, [9, 9, 9, 255]);
        for update in [false, true] {
            let message = panic_message(|| {
                assert_pixel_golden_gated_in(
                    &dir,
                    "unborn",
                    &frame,
                    PixelTolerance::GPU,
                    update,
                    &refuse,
                );
            });
            assert!(
                message.contains("Refusing to write pixel golden `unborn`"),
                "{message}"
            );
            assert!(!dir.join("unborn.png").exists(), "update {update}");
        }
    }

    #[test]
    fn a_frame_that_matches_its_golden_never_asks_the_gate() {
        let dir = scratch_dir("gate-match");
        let golden = solid(6, 6, [1, 2, 3, 255]);
        assert_pixel_golden_in(&dir, "steady", &golden, PixelTolerance::EXACT, true);
        let asked = std::cell::Cell::new(0_u32);
        let gate = |_: &RgbaImage| {
            asked.set(asked.get() + 1);
            Err("asked".to_owned())
        };
        for update in [false, true] {
            assert_pixel_golden_gated_in(
                &dir,
                "steady",
                &golden,
                PixelTolerance::EXACT,
                update,
                &gate,
            );
        }
        assert_eq!(asked.get(), 0);
    }

    #[test]
    fn an_accepting_gate_lets_update_mode_rewrite_a_drifted_golden() {
        let dir = scratch_dir("gate-accept");
        let golden = solid(8, 8, [0, 0, 255, 255]);
        assert_pixel_golden_in(&dir, "accepted", &golden, PixelTolerance::GPU, true);
        let mirrored = top_half_red(&golden);
        assert_pixel_golden_gated_in(
            &dir,
            "accepted",
            &mirrored,
            PixelTolerance::GPU,
            true,
            &|_| Ok(()),
        );
        assert_eq!(read_png(&dir.join("accepted.png")), mirrored);
    }
}
