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
//!
//! A wait's time is the time it was awake (F-513): wall time, each gap
//! between two reads of its clock counted up to [`GAP`]. The train's quiet
//! fence stops (`SIGSTOP`) every KUI build and test for a window, and on
//! 2026-11-28 a lenient wait frozen through one failed `not done after
//! 346.0 s` on a frame that ran in milliseconds once the process went on.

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

/// The most one gap between two reads of a wait's clock counts. A wait
/// reads it at every yield and after every [`POLL`], so a longer gap is a
/// freeze; load that keeps the thread off the CPU longer counts this much,
/// so a wait under load runs longer before it fails, never shorter.
const GAP: Duration = Duration::from_millis(250);

/// The span of one device poll in [`device_idle`]: under [`GAP`], so a
/// poll that times out counts whole and a freeze in it counts a [`GAP`].
const POLL: Duration = Duration::from_millis(100);

const _: () = assert!(POLL.as_nanos() < GAP.as_nanos());

/// A wait's time awake: wall time, each gap between reads up to [`GAP`].
struct Waited {
    read: Instant,
    total: Duration,
}

impl Waited {
    fn start() -> Self {
        Self {
            read: Instant::now(),
            total: Duration::ZERO,
        }
    }

    /// The wait's time so far, the gap since the last read counted.
    fn read(&mut self) -> Duration {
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
    let mut waited = Waited::start();
    while !done() {
        overdue(what, waited.read());
        std::thread::yield_now();
    }
    note_stall(what, waited.read());
}

/// The machine's GPU section for the calling test, named for its thread
/// (libtest names it for the test): its frames never run beside another
/// process's GPU-heavy test (F-1029). The section is shared by the
/// process's own sections, so inside the process [`super::METAL_DEVICE`]
/// keeps them apart: the caller holds it, from before this call to the
/// run's end, and this checks that someone does.
#[cfg(target_os = "macos")]
pub(crate) fn gpu_section() -> kui_test_support::gpu_lock::GpuSection {
    assert!(
        matches!(
            super::METAL_DEVICE.try_lock(),
            Err(std::sync::TryLockError::WouldBlock)
        ),
        "take METAL_DEVICE before the GPU section"
    );
    let test = std::thread::current();
    kui_test_support::gpu_lock::hold(test.name().unwrap_or("a kui-host GPU test"))
}

/// A Metal command buffer's failure, for a GPU test's message (F-1029):
/// when it was read (Unix seconds, to find it in the system log), and its
/// error's domain, code and description. The description names the
/// kernel's cause: a hang this buffer caused
/// (`kIOGPUCommandBufferCallbackErrorHang`), or a buffer discarded as an
/// innocent victim of another's (`...InnocentVictim`).
#[cfg(target_os = "macos")]
pub(crate) fn buffer_error(
    buffer: &objc2_06::runtime::ProtocolObject<dyn objc2_metal_03::MTLCommandBuffer>,
) -> String {
    use objc2_metal_03::MTLCommandBuffer as _;

    let at = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |since| since.as_secs_f64());
    let Some(error) = buffer.error() else {
        return format!(
            "at unix {at:.3}: status {:?}, no error object",
            buffer.status()
        );
    };
    let text = |string: &objc2_foundation_03::NSString| {
        crate::ns_string::utf8_of(string, str::to_owned).unwrap_or_default()
    };
    format!(
        "at unix {at:.3}: {} code {}: {}",
        text(&error.domain()),
        error.code(),
        text(&error.localizedDescription())
    )
}

/// Wait until every submission on `device` has completed, polling it in
/// spans of [`POLL`]. `what` names the wait.
///
/// # Panics
///
/// Past [`STALL`], or past [`WAIT`] with strict controls, or on a poll
/// error other than a timeout.
pub(crate) fn device_idle(device: &wgpu::Device, what: &str) {
    let mut waited = Waited::start();
    loop {
        match device.poll(wgpu::PollType::Wait {
            submission_index: None,
            timeout: Some(POLL),
        }) {
            Ok(_) => break,
            Err(wgpu::PollError::Timeout) => overdue(what, waited.read()),
            Err(error) => panic!("{what}: {error}"),
        }
    }
    note_stall(what, waited.read());
}

/// Fail a wait that has been awake `waited` once it is past its bound.
fn overdue(what: &str, waited: Duration) {
    check_bound(what, waited, strict_controls);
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

/// Print the stall line of a wait awake `waited`, if it has one.
fn note_stall(what: &str, waited: Duration) {
    if let Some(line) = stall_line(what, waited) {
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
        for _ in 0..4_000 {
            waited = counted(waited, Duration::from_millis(1));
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
