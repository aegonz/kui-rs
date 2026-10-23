//! The `text_lock_churn` scene's per-frame text work (PERF-23, MR-08):
//! 300 labels whose text changes every frame.
//!
//! One test function on purpose: `FrameMetrics` is process-wide and the
//! offscreen driver resets it every frame, so two scenes run in parallel
//! would read each other's counts.

use std::sync::Arc;

use kui_perf_harness::run_offscreen;
use kui_perf_harness::scenes::text_lock_churn::{LABELS, TextLockChurnScene};

const FRAMES: u64 = 5;

#[test]
fn text_lock_churn_shapes_each_changed_label_once_per_scale() {
    // 1x: layout shapes each new label once; render hits its entry.
    // 2x: render shapes again at physical size until it shapes at logical
    // size. Sequential in one test: FrameMetrics is process-wide.
    for (scene, expected) in [
        (TextLockChurnScene::one_x(), LABELS as u64),
        (TextLockChurnScene::two_x(), 2 * LABELS as u64),
    ] {
        let samples = run_offscreen(Arc::new(scene), FRAMES);
        assert_eq!(samples.len(), FRAMES as usize);
        for sample in &samples {
            assert_eq!(
                sample.shape_invocations, expected,
                "frame {}: shapes",
                sample.frame
            );
            // Atlas preparation's glyph raster loop takes the text lock
            // once per text primitive.
            assert!(
                sample.text_lock_acquisitions >= LABELS as u64,
                "frame {}: {} text locks",
                sample.frame,
                sample.text_lock_acquisitions
            );
        }
    }
}
