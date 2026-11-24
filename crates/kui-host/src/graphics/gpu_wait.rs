//! The GPU tests' waits (F-379).
//!
//! A kui-host test waits for the GPU to read what it ran; how long the GPU
//! takes is never what it tests. Under other processes' GPU work a wait
//! can still run long: on 2026-11-24 a floor step beside other lanes' GPU
//! suites waited past 5 s for one frame of the ring's allocation test,
//! which failed on that bound, not on an allocation. So a wait gives the
//! GPU [`WAIT`], then goes on, to [`STALL`]: the test still checks what it
//! is about, and the wait prints one line on the process's stderr, written
//! past the test harness's capture so that every floor step records it:
//! `GPU-STALL(kui-host): <what>: done after <s> s (bound 5 s)`.
//!
//! With [`CONTROLS_ENV`] set to `strict` (quiet slots and A/A batteries) a
//! wait past [`WAIT`] fails instead: on a quiet machine no wait takes that
//! long. A wait past [`STALL`] always fails: that is a hang, not load.

use std::io::Write as _;
use std::time::{Duration, Instant};

/// Set to `strict`, a GPU test fails where it would otherwise pass with a
/// line on stderr: a run no control vouched for (the ring's tests), or a
/// wait past [`WAIT`]. Unset or empty, the tests are lenient; any other
/// value fails them.
pub(crate) const CONTROLS_ENV: &str = "KUI_GPU_CONTROLS";

/// The longest a GPU wait takes on a quiet machine, with room to spare.
pub(crate) const WAIT: Duration = Duration::from_secs(5);

/// The longest a GPU wait goes on under load before it fails as a hang.
pub(crate) const STALL: Duration = Duration::from_mins(2);

/// Whether [`CONTROLS_ENV`] asks for strict controls.
///
/// # Panics
///
/// For a value other than `strict` or empty: a typo must not run the
/// lenient tests where strict ones were meant.
pub(crate) fn strict_controls() -> bool {
    match std::env::var(CONTROLS_ENV) {
        Ok(value) if value == "strict" => true,
        Ok(value) if value.is_empty() => false,
        Err(std::env::VarError::NotPresent) => false,
        other => panic!("{CONTROLS_ENV}={other:?}: only `strict` is known"),
    }
}

/// Wait until `done` holds, yielding between reads. `what` names the wait
/// in its failure and in its stall line.
///
/// # Panics
///
/// Past [`STALL`], or past [`WAIT`] with strict controls.
pub(crate) fn until(what: &str, mut done: impl FnMut() -> bool) {
    let start = Instant::now();
    while !done() {
        overdue(what, start);
        std::thread::yield_now();
    }
    note_stall(what, start);
}

/// Wait until every submission on `device` has completed, polling it in
/// spans of [`WAIT`]. `what` names the wait.
///
/// # Panics
///
/// Past [`STALL`], or past [`WAIT`] with strict controls, or on a poll
/// error other than a timeout.
pub(crate) fn device_idle(device: &wgpu::Device, what: &str) {
    let start = Instant::now();
    loop {
        match device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(WAIT),
        }) {
            Ok(_) => break,
            Err(wgpu::PollError::Timeout) => overdue(what, start),
            Err(error) => panic!("{what}: {error}"),
        }
    }
    note_stall(what, start);
}

/// Fail a wait begun at `start` once it is past its bound.
fn overdue(what: &str, start: Instant) {
    check_bound(what, start.elapsed(), strict_controls);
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

/// Print the stall line of a wait begun at `start`, if it has one.
fn note_stall(what: &str, start: Instant) {
    if let Some(line) = stall_line(what, start.elapsed()) {
        // Past the capture: libtest captures `eprintln!`, not the handle.
        let _ = writeln!(std::io::stderr().lock(), "{line}");
    }
}

/// The stall line of a wait that took `waited`: one for [`WAIT`] or more.
fn stall_line(what: &str, waited: Duration) -> Option<String> {
    (waited >= WAIT).then(|| {
        format!(
            "GPU-STALL(kui-host): {what}: done after {:.1} s (bound {} s)",
            waited.as_secs_f64(),
            WAIT.as_secs()
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A wait that holds at once returns at once, and one that holds after
    /// a few reads returns then: the bound is never reached.
    #[test]
    fn a_wait_returns_when_its_condition_holds() {
        until("at once", || true);
        let mut reads = 0;
        until("after three reads", || {
            reads += 1;
            reads == 3
        });
        assert_eq!(reads, 3);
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
            stall_line("the frames complete", WAIT + Duration::from_millis(250)).as_deref(),
            Some("GPU-STALL(kui-host): the frames complete: done after 5.2 s (bound 5 s)")
        );
    }

    /// The positive control, in real time (ignored: it takes 5.5 s): a
    /// condition that holds only after [`WAIT`] still ends the wait, which
    /// prints its line, where the old bound failed the test. With strict
    /// controls it fails, as the old bound did.
    #[test]
    #[ignore = "real time: 5.5 s"]
    fn a_wait_past_its_first_bound_goes_on_and_says_so() {
        let start = Instant::now();
        until("a condition 5.5 s away", || {
            start.elapsed() >= WAIT + Duration::from_millis(500)
        });
    }
}
