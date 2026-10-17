//! Per-thread text counters: shape requests and text-lock acquisitions.
//!
//! Always on, with no feature gate, so tests read them without the
//! `metrics` feature. Counted per thread, so a test's reading holds only
//! its own work while other tests shape on other runner threads (a
//! process-wide counter made `reactive_text.rs` flaky until `4ec01eca`).
//! With `metrics`, the same events also sum per frame into
//! `FrameMetrics::text`.

use std::cell::Cell;
use std::sync::{Mutex, MutexGuard, PoisonError};

use super::TextSystem;

thread_local! {
    static SHAPE_INVOCATIONS: Cell<u64> = const { Cell::new(0) };
    static TEXT_LOCK_ACQUISITIONS: Cell<u64> = const { Cell::new(0) };
}

/// Text work done by one thread ([`Self::this_thread`]) or in one frame
/// (`FrameMetrics::text`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TextCounters {
    /// Shape requests: one per `TextBuffer` built. Text is shaped on a
    /// cache miss when layout or damage measures it or the renderer draws
    /// it, and on every caret-offset query. The ellipsis search runs
    /// several cosmic-text passes inside one request (PERF-24, V7).
    pub shape_invocations: u64,
    /// Acquisitions of the shared `Mutex<TextSystem>`.
    pub text_lock_acquisitions: u64,
}

impl TextCounters {
    /// The calling thread's totals since the thread started.
    #[must_use]
    pub fn this_thread() -> Self {
        Self {
            shape_invocations: SHAPE_INVOCATIONS.with(Cell::get),
            text_lock_acquisitions: TEXT_LOCK_ACQUISITIONS.with(Cell::get),
        }
    }

    /// The work done between `earlier` and `self`, saturating at zero.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Self {
        Self {
            shape_invocations: self
                .shape_invocations
                .saturating_sub(earlier.shape_invocations),
            text_lock_acquisitions: self
                .text_lock_acquisitions
                .saturating_sub(earlier.text_lock_acquisitions),
        }
    }
}

/// Count one shape request on the calling thread. `TextBuffer::new` calls
/// it; nothing else shapes.
pub(crate) fn note_shape() {
    SHAPE_INVOCATIONS.with(|count| count.set(count.get() + 1));
    crate::metrics::metrics().inc_shape_invocation();
}

/// Lock the shared text system, counting the acquisition. Every
/// acquisition of a `Mutex<TextSystem>` in the crate's non-test code goes
/// through here; tests that probe a shared text system lock it directly,
/// and those acquisitions are not counted.
///
/// A poisoned lock is recovered rather than unwrapped: the panic that
/// poisoned it already failed its own thread, and recovering keeps every
/// other window rendering instead of cascading `PoisonError` panics (the
/// audit's dev and test hygiene for GPU-17). Release builds abort on any
/// panic, so this changes debug and test builds only.
pub(crate) fn lock_text_system(system: &Mutex<TextSystem>) -> MutexGuard<'_, TextSystem> {
    TEXT_LOCK_ACQUISITIONS.with(|count| count.set(count.get() + 1));
    crate::metrics::metrics().inc_text_lock_acquisition();
    system.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::style::TextStyle;
    use crate::text::TextMeasurer;

    fn counted(work: impl FnOnce()) -> TextCounters {
        let before = TextCounters::this_thread();
        work();
        TextCounters::this_thread().since(before)
    }

    #[test]
    fn a_measure_miss_shapes_once_under_one_lock_and_a_hit_does_neither() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let miss = counted(|| {
            let _ = measurer.measure("counters: miss then hit", &style, None);
        });
        assert_eq!(
            miss,
            TextCounters {
                shape_invocations: 1,
                text_lock_acquisitions: 1
            }
        );
        let hit = counted(|| {
            let _ = measurer.measure("counters: miss then hit", &style, None);
        });
        assert_eq!(hit, TextCounters::default());
    }

    #[test]
    fn an_ellipsis_search_is_one_shape_request() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default().single_line();
        let mut width = f32::NAN;
        let work = counted(|| {
            width = measurer
                .measure("a label far too long for its slot", &style, Some(40.0))
                .width;
        });
        assert!(
            width <= 40.0,
            "the label is truncated, so the ellipsis search ran: width {width}"
        );
        assert_eq!(work.shape_invocations, 1);
    }

    #[test]
    fn caret_offsets_shape_once_per_call() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let work = counted(|| {
            let _ = measurer.caret_offsets("caret", &style, None);
        });
        assert_eq!(
            work,
            TextCounters {
                shape_invocations: 1,
                text_lock_acquisitions: 1
            }
        );
    }

    #[test]
    fn another_threads_work_is_not_counted_here() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let here = counted(|| {
            let other = measurer.clone();
            let style = style.clone();
            std::thread::spawn(move || {
                let _ = other.measure("counters: another thread", &style, None);
            })
            .join()
            .expect("the other thread measures");
        });
        assert_eq!(here, TextCounters::default());
    }

    #[test]
    #[cfg(feature = "metrics")]
    fn a_measure_miss_also_counts_into_the_frame_collector() {
        // The frame collector is process-wide and other tests reset it, so a
        // reading proves the bump only when no reset lands between its two
        // reads. A few attempts find such a window; without the bump no
        // attempt can see either count move.
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let bumped = (0..64).any(|attempt| {
            let before = crate::metrics::collect_metrics().text;
            let content = format!("counters: frame collector {attempt}");
            let _ = measurer.measure(&content, &style, None);
            let after = crate::metrics::collect_metrics().text;
            after.shape_invocations > before.shape_invocations
                && after.text_lock_acquisitions > before.text_lock_acquisitions
        });
        assert!(bumped, "a measure miss feeds FrameMetrics::text");
    }

    #[test]
    fn a_poisoned_text_lock_is_recovered() {
        let system = Arc::new(Mutex::new(TextSystem::new()));
        let poisoner = Arc::clone(&system);
        let _ = std::thread::spawn(move || {
            let _guard = poisoner.lock().unwrap_or_else(PoisonError::into_inner);
            panic!("poison the text lock on purpose");
        })
        .join();
        assert!(system.is_poisoned());
        assert_eq!(lock_text_system(&system).version(), 0);
    }

    #[test]
    fn since_saturates() {
        let later = TextCounters {
            shape_invocations: 1,
            text_lock_acquisitions: 1,
        };
        let earlier = TextCounters {
            shape_invocations: 3,
            text_lock_acquisitions: 0,
        };
        assert_eq!(
            later.since(earlier),
            TextCounters {
                shape_invocations: 0,
                text_lock_acquisitions: 1
            }
        );
    }
}
