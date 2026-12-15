//! The main thread's job times, for a window check's record (F-760): one
//! table behind kui-host's `metrics`, which kui-proofs' window checks turn
//! on (through kui-app's). The debug log has the same times, but a release
//! build compiles its debug events out, so a release check reads them here.
//! Without `metrics` this module is not compiled, and no job reads a clock
//! for it.
//!
//! The process executor times each main job it runs (a panel's show, an
//! open URL, a reveal, an activate, a cancel that closes a panel), and the
//! panels' table each panel's make and show, the process's first apart:
//! AppKit loads the panel service for it, rule 3's named exception
//! (host-seam note §3.1). Each record is a few relaxed atomics, on the main
//! thread, once per job: off every frame path.

use std::sync::atomic::{AtomicU64, Ordering};

/// The main thread's job times so far, in microseconds ([`main_job_times`]);
/// 0 where nothing was timed yet. Each time is at least 1, so 0 stays "none
/// yet".
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MainJobTimes {
    /// The process's first panel: its make and show (AppKit loads the panel
    /// service for it).
    pub first_panel_us: u64,
    /// The latest panel's make and show.
    pub latest_panel_us: u64,
    /// The main jobs run.
    pub jobs: u64,
    /// Their main-thread time, all together.
    pub jobs_total_us: u64,
    /// The longest one.
    pub job_max_us: u64,
    /// The latest one.
    pub job_latest_us: u64,
}

static FIRST_PANEL_US: AtomicU64 = AtomicU64::new(0);
static LATEST_PANEL_US: AtomicU64 = AtomicU64::new(0);
static JOBS: AtomicU64 = AtomicU64::new(0);
static JOBS_TOTAL_US: AtomicU64 = AtomicU64::new(0);
static JOB_MAX_US: AtomicU64 = AtomicU64::new(0);
static JOB_LATEST_US: AtomicU64 = AtomicU64::new(0);

/// The main thread's job times so far ([`MainJobTimes`]): relaxed loads,
/// from any thread.
#[must_use]
pub fn main_job_times() -> MainJobTimes {
    MainJobTimes {
        first_panel_us: FIRST_PANEL_US.load(Ordering::Relaxed),
        latest_panel_us: LATEST_PANEL_US.load(Ordering::Relaxed),
        jobs: JOBS.load(Ordering::Relaxed),
        jobs_total_us: JOBS_TOTAL_US.load(Ordering::Relaxed),
        job_max_us: JOB_MAX_US.load(Ordering::Relaxed),
        job_latest_us: JOB_LATEST_US.load(Ordering::Relaxed),
    }
}

/// Keep a panel's make-and-show time, the process's first apart. Returns
/// whether it was the first.
pub(crate) fn keep_panel(micros: u64) -> bool {
    let micros = micros.max(1);
    let first = FIRST_PANEL_US
        .compare_exchange(0, micros, Ordering::Relaxed, Ordering::Relaxed)
        .is_ok();
    LATEST_PANEL_US.store(micros, Ordering::Relaxed);
    first
}

/// Keep a main job's run time.
pub(crate) fn keep_job(micros: u64) {
    let micros = micros.max(1);
    JOBS.fetch_add(1, Ordering::Relaxed);
    JOBS_TOTAL_US.fetch_add(micros, Ordering::Relaxed);
    JOB_MAX_US.fetch_max(micros, Ordering::Relaxed);
    JOB_LATEST_US.store(micros, Ordering::Relaxed);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job adds to the count and the total, raises the longest only when
    /// it is longer, and a 0 is kept as 1. The counts are process-wide and
    /// other tests may run jobs meanwhile, so only lower bounds are read.
    #[test]
    fn a_job_adds_to_the_counts_and_the_longest_only_grows() {
        let before = main_job_times();
        keep_job(0);
        let after = main_job_times();
        assert!(after.jobs > before.jobs);
        assert!(
            after.jobs_total_us > before.jobs_total_us,
            "a 0 counts as 1"
        );
        let longest = 1 << 40;
        keep_job(longest);
        keep_job(3);
        let after = main_job_times();
        assert!(after.job_max_us >= longest, "the longest stays");
        assert!(after.jobs_total_us >= before.jobs_total_us + longest + 4);
    }

    /// The first panel's time is kept once; the latest follows each panel.
    #[test]
    fn the_first_panel_is_kept_once() {
        keep_panel(0);
        let first = main_job_times().first_panel_us;
        assert_ne!(first, 0, "a 0 is kept as 1");
        assert!(!keep_panel(7), "only one first");
        let times = main_job_times();
        assert_eq!(times.first_panel_us, first, "the first stays");
        assert_ne!(times.latest_panel_us, 0);
    }
}
