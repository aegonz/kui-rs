//! Font-match scans by the class of thread they ran on (ADR-047 rule 5
//! forbids them on the UI thread).
//!
//! Always compiled, with no feature gate: a scan costs 5-9 ms (measured,
//! MR-09), so a thread-local add and a relaxed atomic add per scan cost
//! nothing measurable. Each count is kept per process
//! ([`FontMatchScans::process`]) and per thread
//! ([`FontMatchScans::this_thread`]). The thread class is kui-types'
//! [`FramePath`] mark, which kui's pipeline-compile counter reads too.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_types::FramePath;

thread_local! {
    static THREAD_SCANS: Cell<FontMatchScans> = const { Cell::new(FontMatchScans::ZERO) };
}

static UI_SCANS: AtomicU64 = AtomicU64::new(0);
static RENDER_SCANS: AtomicU64 = AtomicU64::new(0);
static WORKER_SCANS: AtomicU64 = AtomicU64::new(0);

/// Font-match scans (cosmic-text's `get_font_matches` misses), by thread
/// class. A scan walks every face in the font database (889 on the
/// owner's Mac, measured) and costs 5-9 ms (measured, MR-09).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FontMatchScans {
    /// On a window's UI thread. Rule 5 reads 0.
    pub ui_thread: u64,
    /// On a window's render thread.
    pub render_thread: u64,
    /// On any other thread.
    pub worker: u64,
}

impl FontMatchScans {
    /// No scans.
    pub const ZERO: Self = Self {
        ui_thread: 0,
        render_thread: 0,
        worker: 0,
    };

    /// This process's totals.
    #[must_use]
    pub fn process() -> Self {
        Self {
            ui_thread: UI_SCANS.load(Ordering::Relaxed),
            render_thread: RENDER_SCANS.load(Ordering::Relaxed),
            worker: WORKER_SCANS.load(Ordering::Relaxed),
        }
    }

    /// The calling thread's totals since it started, split by the mark the
    /// thread carried at each scan.
    #[must_use]
    pub fn this_thread() -> Self {
        THREAD_SCANS.with(Cell::get)
    }

    /// The scans between `earlier` and `self`, saturating at zero.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Self {
        Self {
            ui_thread: self.ui_thread.saturating_sub(earlier.ui_thread),
            render_thread: self.render_thread.saturating_sub(earlier.render_thread),
            worker: self.worker.saturating_sub(earlier.worker),
        }
    }

    /// Every scan, whatever the thread.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.ui_thread
            .saturating_add(self.render_thread)
            .saturating_add(self.worker)
    }
}

/// Count one font-match scan on the calling thread. The text system's
/// `FontMatchLedger` calls it.
pub(crate) fn note_font_match_scan() {
    let path = FramePath::current();
    THREAD_SCANS.with(|cell| {
        let mut counts = cell.get();
        match path {
            Some(FramePath::Ui) => counts.ui_thread += 1,
            Some(FramePath::Render) => counts.render_thread += 1,
            None => counts.worker += 1,
        }
        cell.set(counts);
    });
    let total = match path {
        Some(FramePath::Ui) => &UI_SCANS,
        Some(FramePath::Render) => &RENDER_SCANS,
        None => &WORKER_SCANS,
    };
    total.fetch_add(1, Ordering::Relaxed);
}
