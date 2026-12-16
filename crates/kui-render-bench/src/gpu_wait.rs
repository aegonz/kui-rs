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
//! A wait's time is the time it was awake (F-513, as kui-host's): wall
//! time, each gap between two reads of its clock counted up to [`GAP`].
//! The train's quiet fence stops (`SIGSTOP`) every KUI build and test for a
//! window, and on 2026-11-28 a kui-host wait frozen through one failed
//! `not done after 346.0 s` on a frame that ran in milliseconds.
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

/// The most one gap between two reads of a wait's clock counts.
///
/// A wait reads it after every [`POLL`], so a longer gap is a freeze; load
/// that keeps the thread off the CPU longer counts this much, so a wait
/// under load runs longer before it fails, never shorter.
pub const GAP: Duration = Duration::from_millis(250);

/// The span of one wait on the submission in [`submission`].
///
/// Under [`GAP`], so a span that times out counts whole and a freeze in it
/// counts a [`GAP`].
pub const POLL: Duration = Duration::from_millis(100);

const _: () = assert!(POLL.as_nanos() < GAP.as_nanos());

/// A wait's time awake: wall time, each gap between reads up to [`GAP`].
///
/// A stop of the test run counts a [`GAP`]. The tests' waits for their own
/// conditions (rasters that land, a thread's value) count with it too.
pub struct Waited {
    read: Instant,
    total: Duration,
}

impl Waited {
    /// A wait that starts now.
    pub fn start() -> Self {
        Self {
            read: Instant::now(),
            total: Duration::ZERO,
        }
    }

    /// The wait's time so far, the gap since the last read counted.
    pub fn read(&mut self) -> Duration {
        let now = Instant::now();
        self.total = counted(self.total, now.saturating_duration_since(self.read));
        self.read = now;
        self.total
    }
}

/// `total` with one more `gap`, which counts up to [`GAP`].
fn counted(total: Duration, gap: Duration) -> Duration {
    total.saturating_add(gap.min(GAP))
}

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
/// It waits in spans of [`POLL`] ([`DeviceShared::wait`], which polls
/// without holding up other windows). `what` names the wait in its failure
/// and its stall line.
///
/// # Panics
///
/// Past [`STALL`], or past [`WAIT`] with strict controls, or on a poll
/// error other than a timeout (a lost device).
pub fn submission(shared: &DeviceShared, index: &wgpu::SubmissionIndex, what: &str) {
    let mut waited = Waited::start();
    loop {
        match shared.wait(index, POLL) {
            Ok(()) => break,
            Err(wgpu::PollError::Timeout) => check_bound(what, waited.read(), strict_controls),
            Err(error) => panic!("{what}: {error}"),
        }
    }
    if let Some(line) = stall_line(what, waited.read()) {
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
    /// no line: the bound is never reached. The wait runs on a thread of
    /// its own, timed here as it times itself ([`Waited`]), so a stop of
    /// the test run counts a [`GAP`], not its length.
    #[test]
    fn a_wait_returns_when_its_submission_is_done() {
        let shared = DeviceShared::new(&DeviceOptions::default())
            .unwrap_or_else(|error| panic!("{error}: the GPU tests need a Metal adapter"));
        let encoder = shared
            .device()
            .create_command_encoder(&wgpu::CommandEncoderDescriptor::default());
        let index = shared
            .submit(encoder.finish())
            .expect("a live device submits");
        let mut timed = Waited::start();
        let wait = std::thread::spawn(move || submission(&shared, &index, "an empty submission"));
        while !wait.is_finished() {
            assert!(timed.read() < WAIT, "the wait ran to its bound");
            std::thread::sleep(Duration::from_millis(1));
        }
        wait.join().expect("the wait returns");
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

    /// A gap between reads counts up to [`GAP`]: a freeze counts a gap.
    #[test]
    fn a_gap_counts_up_to_its_bound() {
        let ms = Duration::from_millis;
        assert_eq!(counted(Duration::ZERO, ms(10)), ms(10));
        assert_eq!(counted(Duration::ZERO, GAP), GAP);
        assert_eq!(counted(ms(1), Duration::from_secs(346)), ms(1) + GAP);
    }

    /// F-513: a lenient wait awake 4 s, then frozen for 346 s by a quiet
    /// fence, is still under its first bound once it goes on: it neither
    /// fails nor prints a stall line.
    #[test]
    fn a_wait_frozen_past_its_bounds_is_not_failed() {
        let mut waited = Duration::ZERO;
        for _ in 0..40 {
            waited = counted(waited, POLL);
        }
        waited = counted(waited, Duration::from_secs(346));
        assert!(waited < WAIT, "{waited:?}");
        check_bound("frozen", waited, || {
            unreachable!("read only past the first bound")
        });
        assert_eq!(stall_line("frozen", waited), None);
    }

    /// A wait's clock counts a gap since its last read up to [`GAP`]: read
    /// after a 30 s gap, it has counted a [`GAP`], and one more read adds
    /// a [`GAP`] at most.
    #[test]
    fn a_waits_clock_counts_a_long_gap_as_a_gap() {
        let mut waited = Waited::start();
        waited.read = Instant::now()
            .checked_sub(Duration::from_secs(30))
            .expect("the clock is past 30 s");
        assert_eq!(waited.read(), GAP);
        assert!(waited.read() <= GAP + GAP);
    }
}
