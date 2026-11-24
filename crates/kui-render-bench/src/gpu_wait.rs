//! The GPU tests' waits for their own submissions (F-386, as kui-host's
//! F-379).
//!
//! A test waits for the GPU to finish what it submitted so it can read the
//! result; how long the GPU takes is never what the test checks. Beside
//! other lanes' GPU suites a wait can still run long: on 2026-11-24 a floor
//! step waited past kui-host's 5 s bound and failed on it, not on what the
//! test was about. So a wait gives the GPU [`WAIT`], then goes on, to
//! [`STALL`], and a wait that took [`WAIT`] or more prints one line on the
//! process's stderr, past the test harness's capture so that every floor
//! step records it:
//! `GPU-STALL(kui-render-bench): <what>: done after <s> s (bound 5 s)`.
//!
//! With [`CONTROLS_ENV`] set to `strict` (quiet slots and A/A batteries) a
//! wait past [`WAIT`] fails instead: on a quiet machine no wait takes that
//! long. A wait past [`STALL`] always fails: that is a hang, not load.
//!
//! Only waits go through here. A timing check that load makes unfit to
//! judge keeps its `INCONCLUSIVE` result (`tests/harness_gpu.rs`), and the
//! timing workloads' own waits (`scenes::composite`, the harness) are not
//! tests' and keep their bounds.

use std::io::Write as _;
use std::time::{Duration, Instant};

use kui_render::DeviceShared;

/// The variable that makes the GPU tests strict.
///
/// Set to `strict`, a GPU test fails where it would otherwise pass with a
/// line on stderr: a run no control vouched for (`tests/harness_gpu.rs`),
/// or a wait past [`WAIT`]. Unset or empty, the tests are lenient, except
/// that `tests/harness_gpu.rs` fails a run no control vouched for on a quiet
/// machine too (F-357); any other value fails them. kui-host's GPU tests
/// read the same variable.
pub const CONTROLS_ENV: &str = "KUI_GPU_CONTROLS";

/// The longest a test's GPU wait takes on a quiet machine, with room to
/// spare.
pub const WAIT: Duration = Duration::from_secs(5);

/// The longest a test's GPU wait goes on under load before it fails as a
/// hang.
pub const STALL: Duration = Duration::from_mins(2);

/// Whether [`CONTROLS_ENV`] asks for strict controls.
///
/// # Panics
///
/// For a value other than `strict` or empty: a typo must not run the
/// lenient tests where strict ones were meant.
#[must_use]
pub fn strict_controls() -> bool {
    match std::env::var(CONTROLS_ENV) {
        Ok(value) if value == "strict" => true,
        Ok(value) if value.is_empty() => false,
        Err(std::env::VarError::NotPresent) => false,
        other => panic!("{CONTROLS_ENV}={other:?}: only `strict` is known"),
    }
}

/// Wait until submission `index` on `shared` is done.
///
/// It waits in spans of [`WAIT`] ([`DeviceShared::wait`], which polls
/// without holding up other windows). `what` names the wait in its failure
/// and its stall line.
///
/// # Panics
///
/// Past [`STALL`], or past [`WAIT`] with strict controls, or on a poll
/// error other than a timeout (a lost device).
pub fn submission(shared: &DeviceShared, index: &wgpu::SubmissionIndex, what: &str) {
    let start = Instant::now();
    loop {
        match shared.wait(index, WAIT) {
            Ok(()) => break,
            Err(wgpu::PollError::Timeout) => check_bound(what, start.elapsed(), strict_controls),
            Err(error) => panic!("{what}: {error}"),
        }
    }
    if let Some(line) = stall_line(what, start.elapsed()) {
        // Past the capture: libtest captures `eprintln!`, not the handle.
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    }
}

/// Fail a wait that has taken `waited` once it is past its bound:
/// [`STALL`], or [`WAIT`] when `strict` says so (asked only past
/// [`WAIT`]).
fn check_bound(what: &str, waited: Duration, strict: impl FnOnce() -> bool) {
    if waited < WAIT {
        return;
    }
    let (bound, why) = if strict() {
        (WAIT, " (KUI_GPU_CONTROLS=strict)")
    } else {
        (STALL, "")
    };
    assert!(
        waited < bound,
        "{what}: not done after {:.1} s{why}",
        waited.as_secs_f64()
    );
}

/// The stall line of a wait that took `waited`: one for [`WAIT`] or more.
fn stall_line(what: &str, waited: Duration) -> Option<String> {
    (waited >= WAIT).then(|| {
        format!(
            "GPU-STALL(kui-render-bench): {what}: done after {:.1} s (bound {} s)",
            waited.as_secs_f64(),
            WAIT.as_secs()
        )
    })
}

#[cfg(test)]
mod tests {
    use kui_render::DeviceOptions;

    use super::*;

    /// A submission the GPU finishes at once ends the wait at once, with
    /// no line: the bound is never reached.
    #[test]
    fn a_wait_returns_when_its_submission_is_done() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let index = shared.submit(encoder.finish());
        let start = Instant::now();
        submission(&shared, &index, "an empty submission");
        assert!(start.elapsed() < WAIT);
    }

    /// Under [`WAIT`], no wait fails, and the controls are not read.
    #[test]
    fn a_wait_under_its_first_bound_goes_on() {
        check_bound("young", WAIT - Duration::from_millis(1), || {
            unreachable!("read only past the first bound")
        });
    }

    /// Between [`WAIT`] and [`STALL`], a lenient wait goes on.
    #[test]
    fn a_lenient_wait_between_the_bounds_goes_on() {
        check_bound("a slow GPU", STALL - Duration::from_secs(1), || false);
    }

    /// Past [`WAIT`], a strict wait fails.
    #[test]
    #[should_panic(expected = "a slow GPU: not done after 5.0 s (KUI_GPU_CONTROLS=strict)")]
    fn a_strict_wait_past_its_first_bound_fails() {
        check_bound("a slow GPU", WAIT, || true);
    }

    /// Past [`STALL`], a lenient wait fails: a hang.
    #[test]
    #[should_panic(expected = "a hang: not done after 120.0 s")]
    fn a_lenient_wait_past_the_stall_bound_fails() {
        check_bound("a hang", STALL, || false);
    }

    /// A wait of [`WAIT`] or more has its line; a shorter one has none.
    #[test]
    fn a_wait_from_its_first_bound_has_a_stall_line() {
        assert_eq!(stall_line("quick", WAIT - Duration::from_millis(1)), None);
        assert!(stall_line("at the bound", WAIT).is_some());
        assert_eq!(
            stall_line("the copy completes", WAIT + Duration::from_millis(250)).as_deref(),
            Some("GPU-STALL(kui-render-bench): the copy completes: done after 5.2 s (bound 5 s)")
        );
    }
}
