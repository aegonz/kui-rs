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
fn text_lock_churn_shapes_and_locks_every_frame() {
    let samples = run_offscreen(Arc::new(TextLockChurnScene::one_x()), FRAMES);
    assert_eq!(samples.len(), FRAMES as usize);
    for sample in &samples {
        // A reproduction: layout shapes every new label, and the render
        // side shapes most of them again under its own key. With one key
        // and one cache shared by layout and render, this is exactly
        // LABELS.
        assert!(
            sample.shape_invocations >= LABELS as u64,
            "frame {}: {} shapes",
            sample.frame,
            sample.shape_invocations
        );
        assert!(
            sample.text_lock_acquisitions >= LABELS as u64,
            "frame {}: {} text locks",
            sample.frame,
            sample.text_lock_acquisitions
        );
    }
}
