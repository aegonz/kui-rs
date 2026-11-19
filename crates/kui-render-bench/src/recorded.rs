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

use crate::measure::clock::ClockLabel;
use crate::report::RunReport;
use crate::scenes::{quads, quads_timed};

/// The scene the bars read: the recorded row's scene, drawn by the new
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
    row_gpu_p50_ms(
        &serde_json::from_str(OLD_RENDERER_ROUNDED_QUADS_145K).ok()?,
        pace,
    )
}

fn row_gpu_p50_ms(row: &Value, pace: &str) -> Option<f64> {
    row["summary"][format!("rounded-quads-145k {pace}")]["all"]["gpu_frame_ms_p50"]["median"]
        .as_f64()
}

/// The exit code of a run whose bar check refused it.
pub const EXIT_BAR_REFUSED: u8 = 5;

/// A bar check's line, and why it refused the session, if it did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    pub line: String,
    pub refused: Option<String>,
}

impl Bar {
    /// 0, or [`EXIT_BAR_REFUSED`].
    pub const fn exit_code(&self) -> u8 {
        if self.refused.is_some() {
            EXIT_BAR_REFUSED
        } else {
            0
        }
    }
}

/// What a scene is, as both sides of the bar state it: the recorded row's
/// `scene` object, and the bench's scene definition with the run's target.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneLabel {
    pub grid: [u64; 2],
    pub corner_radius_pt: f64,
    pub scale: f64,
    pub target_px: [u64; 2],
    pub format: String,
}

impl std::fmt::Display for SceneLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}x{} quads r={}pt @{}x {}x{} px {}",
            self.grid[0],
            self.grid[1],
            self.corner_radius_pt,
            self.scale,
            self.target_px[0],
            self.target_px[1],
            self.format
        )
    }
}

/// The recorded row's scene label.
pub fn row_scene(row: &Value) -> Option<SceneLabel> {
    let scene = &row["scene"];
    let pair = |v: &Value| Some([v[0].as_u64()?, v[1].as_u64()?]);
    Some(SceneLabel {
        grid: pair(&scene["grid"])?,
        corner_radius_pt: scene["corner_radius_pt"].as_f64()?,
        scale: scene["scale"].as_f64()?,
        target_px: pair(&scene["target_px"])?,
        format: scene["format"].as_str()?.to_owned(),
    })
}

/// A [`BAR_SCENE`] run's scene label: the grid, corner and scale the scene
/// is built from (the same constants), and the target the run drew into.
pub fn run_scene(run: &RunReport) -> SceneLabel {
    let (w, h) = quads_timed::ROUNDED_GRID.dims();
    SceneLabel {
        grid: [w.into(), h.into()],
        corner_radius_pt: f64::from(quads::ROUNDED_RADIUS_PT),
        scale: f64::from(quads::SCALE),
        target_px: [run.retained[0].into(), run.retained[1].into()],
        format: run.format.clone(),
    }
}

/// The two bars over a session's runs of [`BAR_SCENE`], or `None` when the
/// session ran no such run.
///
/// The numbers are advisory; the check refuses (a nonzero exit,
/// [`EXIT_BAR_REFUSED`], and the reason) a session with an INVALID run of
/// the scene, a run whose clock label is `unknown`, or a scene label that
/// differs from the recorded row's.
///
/// The row is the median over its three rounds, so the bar takes the median
/// of the session's runs too: name the scene three times, as the row's
/// three rounds were.
/// - GPU: the back-to-back runs' GPU frame p50 median against
///   [`GPU_BAR_RATIO`] × the row's back-to-back median. The row's clock
///   labels were all `inconclusive`, so the line prints the session's
///   labels for the reader to match.
/// - CPU: the paced runs' `encode+submit` p50 median against
///   [`ENCODE_BAR_US`].
pub fn bar_check(runs: &[RunReport]) -> Option<Bar> {
    bar_check_against(runs, OLD_RENDERER_ROUNDED_QUADS_145K)
}

/// [`bar_check`] against the row in `row_text`.
pub fn bar_check_against(runs: &[RunReport], row_text: &str) -> Option<Bar> {
    let ours = || runs.iter().filter(|r| r.scene == BAR_SCENE);
    ours().next()?;
    let row: Option<Value> = serde_json::from_str(row_text).ok();
    let theirs = row.as_ref().and_then(row_scene);
    let mut why = Vec::new();
    for (i, run) in ours().enumerate() {
        if !run.valid {
            why.push(format!(
                "run {i} ({}) INVALID at {:.1} Hz",
                run.pace, run.effective_hz
            ));
        }
        if run.clock.label == ClockLabel::Unknown.as_str() {
            why.push(format!(
                "run {i} ({}) clock unknown: probes {:?} before, {:?} after",
                run.pace, run.clock.probe_before_us, run.clock.probe_after_us
            ));
        }
        let mine = run_scene(run);
        match &theirs {
            Some(theirs) if *theirs == mine => {}
            Some(theirs) => why.push(format!(
                "run {i} ({}) scene label differs: {mine} against the recorded {theirs}",
                run.pace
            )),
            None => why.push("the recorded row has no scene label".to_owned()),
        }
    }
    if !why.is_empty() {
        why.dedup();
        let reason = why.join("; ");
        return Some(Bar {
            line: format!("bar {BAR_SCENE}: REFUSED: {reason}"),
            refused: Some(reason),
        });
    }
    let gpu: Vec<f64> = ours()
        .filter(|r| r.pace == "back-to-back")
        .filter_map(|r| r.gpu.as_ref()?.frame_ms.map(|s| s.p50))
        .collect();
    let labels: Vec<&str> = ours()
        .filter(|r| r.pace == "back-to-back")
        .map(|r| r.clock.label)
        .collect();
    let encode: Vec<f64> = ours()
        .filter(|r| r.pace == "paced")
        .filter_map(|r| r.cpu_us.get("encode+submit").map(|s| s.p50))
        .collect();
    let recorded = row
        .as_ref()
        .and_then(|row| row_gpu_p50_ms(row, "back-to-back"));
    Some(Bar {
        line: bar_verdict(&gpu, &labels, recorded, &encode),
        refused: None,
    })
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
    use crate::report::{self, planted};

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

    /// Three paced and three back-to-back runs of the bar scene, valid,
    /// with agreeing probes, labelled.
    fn session() -> Vec<RunReport> {
        let mut runs: Vec<RunReport> = (0..6)
            .map(|i| {
                let pace = if i % 2 == 0 { "paced" } else { "back-to-back" };
                planted::run(BAR_SCENE, pace, 5.0, (8.0, 8.3))
            })
            .collect();
        // One slow probe elsewhere gives the session its contrast.
        runs.push(planted::run("quads/1k/static", "paced", 0.4, (24.0, 25.0)));
        report::label_clocks(&mut runs);
        runs
    }

    #[test]
    fn a_clean_session_is_checked_not_refused() {
        let bar = bar_check(&session()).expect("the bar scene ran");
        assert_eq!(bar.refused, None, "{}", bar.line);
        assert_eq!(bar.exit_code(), 0);
        assert!(
            bar.line.contains("over 3 runs (clock high,high,high)"),
            "{}",
            bar.line
        );
        assert!(bar.line.contains("= 5.069 ms: PASS"), "{}", bar.line);
        assert!(bar_check(&session()[6..]).is_none(), "no bar scene, no bar");
    }

    #[test]
    fn the_bar_refuses_an_invalid_run() {
        let mut runs = session();
        runs[2].valid = false;
        runs[2].effective_hz = 61.0;
        let bar = bar_check(&runs).expect("bar");
        let why = bar.refused.as_deref().expect("refused");
        assert!(why.contains("run 2 (paced) INVALID at 61.0 Hz"), "{why}");
        assert_eq!(bar.exit_code(), EXIT_BAR_REFUSED);
        assert!(
            bar.line.starts_with("bar rrect/145k/static: REFUSED:") && !bar.line.contains("PASS")
        );
        // A back-to-back run's GPU p50 is read by the GPU bar: refused too.
        let mut runs = session();
        runs[1].valid = false;
        assert!(
            bar_check(&runs)
                .and_then(|b| b.refused)
                .is_some_and(|w| w.contains("run 1 (back-to-back) INVALID"))
        );
    }

    #[test]
    fn the_bar_refuses_a_scene_label_that_differs() {
        let row = |edit: &dyn Fn(&mut Value)| {
            let mut row: Value =
                serde_json::from_str(OLD_RENDERER_ROUNDED_QUADS_145K).expect("row");
            edit(&mut row);
            row.to_string()
        };
        let same = row(&|_| {});
        assert_eq!(
            bar_check_against(&session(), &same).and_then(|b| b.refused),
            None
        );
        for (field, value) in [
            ("format", serde_json::json!("Bgra8Unorm")),
            ("target_px", serde_json::json!([1512, 982])),
            ("corner_radius_pt", serde_json::json!(2.0)),
            ("grid", serde_json::json!([100, 10])),
        ] {
            let planted = row(&|r: &mut Value| r["scene"][field] = value.clone());
            let bar = bar_check_against(&session(), &planted).expect("bar");
            let why = bar
                .refused
                .as_deref()
                .unwrap_or_else(|| panic!("{field}: {}", bar.line));
            assert!(why.contains("scene label differs"), "{field}: {why}");
            assert_eq!(bar.exit_code(), EXIT_BAR_REFUSED);
        }
        // The run's own side: a different target.
        let mut runs = session();
        runs[3].retained = [1512, 982];
        let why = bar_check(&runs).and_then(|b| b.refused).expect("refused");
        assert!(
            why.contains(
                "run 3 (back-to-back) scene label differs: 500x290 quads r=1pt @2x 1512x982 px"
            ),
            "{why}"
        );
    }

    /// A planted probe that disagrees with its run's other probe
    /// makes that run `unknown`, and the bar refuses the session.
    #[test]
    fn the_bar_refuses_a_run_whose_probes_disagree() {
        let mut runs = session();
        runs[5].clock.probe_before_us = Some(30.0);
        report::label_clocks(&mut runs);
        assert_eq!(runs[5].clock.label, "unknown");
        let bar = bar_check(&runs).expect("bar");
        let why = bar.refused.as_deref().expect("refused");
        assert!(why.contains("run 5 (back-to-back) clock unknown"), "{why}");
        assert_eq!(bar.exit_code(), EXIT_BAR_REFUSED);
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
