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

use crate::report::RunReport;

/// The scene R2a's bars read: the recorded row's scene, drawn by the new
/// renderer.
pub const BAR_SCENE: &str = "rrect/145k/static";
/// The GPU bar: back-to-back GPU p50 within this many times the row's.
pub const GPU_BAR_RATIO: f64 = 1.10;
/// The CPU bar: the paced `encode+submit` phase p50, microseconds.
pub const ENCODE_BAR_US: f64 = 150.0;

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

/// R2a's two bars over a session's runs of [`BAR_SCENE`], one line, or
/// `None` when the session ran no such run. Advisory: printed, never gated.
///
/// The row is the median over its three rounds, so the bar takes the median
/// of the session's runs too: name the scene three times, as the row's
/// three rounds were.
/// - GPU: the back-to-back runs' GPU frame p50 median against
///   [`GPU_BAR_RATIO`] × the row's back-to-back median. The row's clock
///   labels were all `inconclusive`, so the line prints the session's
///   labels for the reader to match.
/// - CPU: the valid paced runs' `encode+submit` p50 median against
///   [`ENCODE_BAR_US`].
pub fn bar_line(runs: &[RunReport]) -> Option<String> {
    let ours = || runs.iter().filter(|r| r.scene == BAR_SCENE);
    ours().next()?;
    let gpu: Vec<f64> = ours()
        .filter(|r| r.pace == "back-to-back")
        .filter_map(|r| r.gpu.as_ref()?.frame_ms.map(|s| s.p50))
        .collect();
    let labels: Vec<&str> = ours()
        .filter(|r| r.pace == "back-to-back")
        .map(|r| r.clock.label)
        .collect();
    let encode: Vec<f64> = ours()
        .filter(|r| r.pace == "paced" && r.valid)
        .filter_map(|r| r.cpu_us.get("encode+submit").map(|s| s.p50))
        .collect();
    let recorded = old_renderer_gpu_p50_ms("back-to-back");
    Some(bar_verdict(&gpu, &labels, recorded, &encode))
}

fn median(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) * 0.5),
    }
}

fn verdict(value: Option<f64>, bar: Option<f64>) -> &'static str {
    match value.zip(bar) {
        Some((value, bar)) if value <= bar => "PASS",
        Some(_) => "FAIL",
        None => "UNMEASURED",
    }
}

fn bar_verdict(gpu: &[f64], labels: &[&str], recorded: Option<f64>, encode: &[f64]) -> String {
    let (ours, bar) = (median(gpu), recorded.map(|r| r * GPU_BAR_RATIO));
    let shown = |v: Option<f64>, digits: usize| {
        v.map_or_else(|| "-".to_owned(), |v| format!("{v:.digits$}"))
    };
    let encode_p50 = median(encode);
    format!(
        "bar {BAR_SCENE}: gpu back-to-back p50 median {} ms over {} runs (clock {}) vs \
         {GPU_BAR_RATIO:.2} x recorded {} = {} ms: {} | encode+submit paced p50 median {} us \
         over {} valid runs vs {ENCODE_BAR_US:.0} us: {}",
        shown(ours, 3),
        gpu.len(),
        if labels.is_empty() {
            "-".to_owned()
        } else {
            labels.join(",")
        },
        shown(recorded, 4),
        shown(bar, 3),
        verdict(ours, bar),
        shown(encode_p50, 1),
        encode.len(),
        verdict(encode_p50, Some(ENCODE_BAR_US)),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bars_take_medians_against_the_row() {
        let recorded = old_renderer_gpu_p50_ms("back-to-back").expect("the row");
        // 1.10 x 4.6085 = 5.069 ms.
        assert!(
            (recorded * GPU_BAR_RATIO - 5.069).abs() < 1e-3,
            "{recorded}"
        );
        let line = bar_verdict(
            &[5.2, 4.9, 5.0],
            &["sustained"; 3],
            Some(recorded),
            &[160.0, 90.0, 100.0],
        );
        assert!(line.contains("median 5.000 ms over 3 runs"), "{line}");
        assert!(line.contains("= 5.069 ms: PASS"), "{line}");
        assert!(
            line.contains("median 100.0 us over 3 valid runs vs 150 us: PASS"),
            "{line}"
        );
        let line = bar_verdict(&[5.1, 5.2], &[], Some(recorded), &[151.0]);
        assert!(
            line.contains("median 5.150 ms over 2 runs (clock -)"),
            "{line}"
        );
        assert!(line.contains("5.069 ms: FAIL"), "{line}");
        assert!(line.contains("vs 150 us: FAIL"), "{line}");
        let line = bar_verdict(&[], &[], Some(recorded), &[]);
        assert_eq!(line.matches("UNMEASURED").count(), 2, "{line}");
    }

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
