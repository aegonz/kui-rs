//! Rows recorded once and kept as data.
//!
//! Today's renderer cannot be run beside the new one (no `baseline-kui`
//! feature: the bench never depends on the old core), so it was recorded
//! once, while the old core existed, by a standalone program that drives
//! the old core's `UnifiedRenderer` and times it with this crate's
//! `measure` modules (renderer-spine, amendment of 2026-11-18 ~21:05). The
//! row names its commit, its method, the exact scene and the machine's
//! state. R2a's 1.10x bar reads it, on the same scene drawn by the new
//! renderer.

use serde_json::Value;

/// Today's renderer on the 145k rounded-quad scene: the JSON row.
pub const OLD_RENDERER_ROUNDED_QUADS_145K: &str =
    include_str!("../data/old-renderer-rounded-quads-145k.json");

/// The row's medians over its runs for `pace` (`paced` or `back-to-back`):
/// GPU frame p50 from timestamps, in milliseconds.
///
/// Every paced run of this row is INVALID: today's renderer spends about
/// 10 to 20 ms of CPU on each frame of this scene, so it cannot hold 120 Hz,
/// and only the all-runs median exists for `paced`.
pub fn old_renderer_gpu_p50_ms(pace: &str) -> Option<f64> {
    let row: Value = serde_json::from_str(OLD_RENDERER_ROUNDED_QUADS_145K).ok()?;
    row["summary"][format!("rounded-quads-145k {pace}")]["all"]["gpu_frame_ms_p50"]["median"]
        .as_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_renderer_row_is_whole() {
        let row: Value = serde_json::from_str(OLD_RENDERER_ROUNDED_QUADS_145K).expect("JSON");
        assert_eq!(row["row"], "old-renderer/rounded-quads-145k");
        assert_eq!(row["commit"].as_str().map(str::len), Some(40));
        assert_eq!(row["old_core_dirty"], false);
        let scene = &row["scene"];
        assert_eq!(scene["grid"], serde_json::json!([500, 290]));
        assert_eq!(scene["target_px"], serde_json::json!([3024, 1964]));
        assert_eq!(scene["corner_radius_pt"], 1.0);
        let runs = row["runs"].as_array().expect("runs");
        assert!(runs.len() >= 6);
        for run in runs {
            assert_eq!(run["ts_degenerate"], 0, "{run}");
            assert_eq!(run["ts_stale"], 0, "{run}");
            assert_eq!(run["frames_untimed"], 0, "{run}");
        }
        // The quads cost far more than the method's own floor.
        let b2b = old_renderer_gpu_p50_ms("back-to-back").expect("back-to-back");
        let floor = row["summary"]["empty back-to-back"]["all"]["gpu_frame_ms_p50"]["median"]
            .as_f64()
            .expect("floor");
        assert!(b2b > 10.0 * floor, "{b2b} ms against a floor of {floor} ms");
        assert!(old_renderer_gpu_p50_ms("paced").is_some());
    }
}
