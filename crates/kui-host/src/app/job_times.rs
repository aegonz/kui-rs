//! The main thread's job times, for a window check's record (F-760): one
//! table behind kui-host's `metrics`, which kui-proofs' window checks turn
//! on (through kui-app's). The debug log has the same times, but a release
//! build compiles its debug events out, so a release check reads them here.
//! Without `metrics` this module is not compiled, and no job reads a clock
//! for it.
//!
//! Two kinds of time are kept. The process executor's pass times each main
//! job it runs (a panel's show, an open URL, a reveal, an activate, a
//! cancel that closes a panel); a job no one wants any more drops untimed,
//! and one that panics is not timed either. And a panel's show times its
//! make and show, the process's first apart: AppKit loads the panel
//! service for it, rule 3's named exception (host-seam note §3.1). Each
//! record is a few relaxed atomics, on the main thread, once per job: off
//! every frame path.
//!
//! Host calls (a pasteboard write or read, a beep) are not jobs and are not
//! kept here; their times are in the debug log only.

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
    /// The main jobs run (a panel's show is one).
    pub jobs: u64,
    /// Their main-thread time, all together.
    pub jobs_total_us: u64,
    /// The longest one.
    pub job_max_us: u64,
    /// The latest one.
    pub job_latest_us: u64,
}

/// The table: one per process ([`TABLE`]); a test makes its own.
struct Table {
    first_panel_us: AtomicU64,
    latest_panel_us: AtomicU64,
    jobs: AtomicU64,
    jobs_total_us: AtomicU64,
    job_max_us: AtomicU64,
    job_latest_us: AtomicU64,
}

/// The process's table.
static TABLE: Table = Table::new();

impl Table {
    const fn new() -> Self {
        Self {
            first_panel_us: AtomicU64::new(0),
            latest_panel_us: AtomicU64::new(0),
            jobs: AtomicU64::new(0),
            jobs_total_us: AtomicU64::new(0),
            job_max_us: AtomicU64::new(0),
            job_latest_us: AtomicU64::new(0),
        }
    }

    fn read(&self) -> MainJobTimes {
        MainJobTimes {
            first_panel_us: self.first_panel_us.load(Ordering::Relaxed),
            latest_panel_us: self.latest_panel_us.load(Ordering::Relaxed),
            jobs: self.jobs.load(Ordering::Relaxed),
            jobs_total_us: self.jobs_total_us.load(Ordering::Relaxed),
            job_max_us: self.job_max_us.load(Ordering::Relaxed),
            job_latest_us: self.job_latest_us.load(Ordering::Relaxed),
        }
    }

    fn keep_panel(&self, micros: u64) -> bool {
        let micros = micros.max(1);
        let first = self
            .first_panel_us
            .compare_exchange(0, micros, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok();
        self.latest_panel_us.store(micros, Ordering::Relaxed);
        first
    }

    fn keep_job(&self, micros: u64) {
        let micros = micros.max(1);
        self.jobs.fetch_add(1, Ordering::Relaxed);
        self.jobs_total_us.fetch_add(micros, Ordering::Relaxed);
        self.job_max_us.fetch_max(micros, Ordering::Relaxed);
        self.job_latest_us.store(micros, Ordering::Relaxed);
    }
}

/// The main thread's job times so far ([`MainJobTimes`]): relaxed loads,
/// from any thread. The fields are read one by one, not as one snapshot: a
/// read while a job is kept can see its count without its time.
#[must_use]
pub fn main_job_times() -> MainJobTimes {
    TABLE.read()
}

/// Keep a panel's make-and-show time, the process's first apart. Returns
/// whether it was the first.
pub(crate) fn keep_panel(micros: u64) -> bool {
    TABLE.keep_panel(micros)
}

/// Keep a main job's run time.
pub(crate) fn keep_job(micros: u64) {
    TABLE.keep_job(micros);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A job adds one to the count and its time to the total, is the
    /// latest, and raises the longest only when it is longer; a 0 is kept
    /// as 1, so 0 stays "none yet".
    #[test]
    fn a_job_adds_to_the_counts_and_the_longest_only_grows() {
        let table = Table::new();
        assert_eq!(table.read(), MainJobTimes::default());
        table.keep_job(0);
        table.keep_job(40);
        table.keep_job(3);
        assert_eq!(
            table.read(),
            MainJobTimes {
                jobs: 3,
                jobs_total_us: 44,
                job_max_us: 40,
                job_latest_us: 3,
                ..MainJobTimes::default()
            }
        );
    }

    /// The first panel's time is kept once; the latest follows each panel.
    #[test]
    fn the_first_panel_is_kept_once() {
        let table = Table::new();
        assert!(table.keep_panel(0), "the first");
        assert!(!table.keep_panel(7), "only one first");
        assert!(!table.keep_panel(5));
        assert_eq!(
            table.read(),
            MainJobTimes {
                first_panel_us: 1,
                latest_panel_us: 5,
                ..MainJobTimes::default()
            }
        );
    }
}
