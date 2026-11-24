//! Shape requests counted per thread, in tests only.
//!
//! An engine counts its own shapes
//! ([`crate::TextEngine::shape_invocations`]). Tests also count every
//! `TextBuffer` built on their thread, so a test's reading holds only its
//! own work while other tests shape on other runner threads: a
//! process-wide counter would mix them. Built only in tests, so no shape
//! outside them pays the write.

use std::cell::Cell;

thread_local! {
    static SHAPE_INVOCATIONS: Cell<u64> = const { Cell::new(0) };
    static TEXTS_SHAPED: Cell<u64> = const { Cell::new(0) };
    static CUT_SEARCHES: Cell<u64> = const { Cell::new(0) };
}

/// Text work done by one thread ([`Self::this_thread`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextCounters {
    /// Shape requests: one per `TextBuffer` built. An engine shapes on a
    /// cache miss and when it prewarms. The ellipsis search runs several
    /// cosmic-text passes inside one request.
    pub(crate) shape_invocations: u64,
    /// Texts handed to cosmic-text to shape: one per shape request, plus
    /// one per probe of its ellipsis search the shape did not keep.
    pub(crate) texts_shaped: u64,
    /// Single-line ellipsis cuts found by the binary search over the
    /// prefixes, because the whole text's shape could not give them.
    pub(crate) cut_searches: u64,
}

impl TextCounters {
    /// The calling thread's totals since the thread started.
    #[must_use]
    pub(crate) fn this_thread() -> Self {
        Self {
            shape_invocations: SHAPE_INVOCATIONS.with(Cell::get),
            texts_shaped: TEXTS_SHAPED.with(Cell::get),
            cut_searches: CUT_SEARCHES.with(Cell::get),
        }
    }

    /// The work done between `earlier` and `self`, saturating at zero.
    #[must_use]
    pub(crate) const fn since(self, earlier: Self) -> Self {
        Self {
            shape_invocations: self
                .shape_invocations
                .saturating_sub(earlier.shape_invocations),
            texts_shaped: self.texts_shaped.saturating_sub(earlier.texts_shaped),
            cut_searches: self.cut_searches.saturating_sub(earlier.cut_searches),
        }
    }
}

/// Count one shape request on the calling thread. `TextBuffer::new_in`
/// calls it (and `TextBuffer::new` and `with_flags` through it); nothing
/// else shapes.
pub(crate) fn note_shape() {
    SHAPE_INVOCATIONS.with(|count| count.set(count.get() + 1));
}

/// Count one text handed to cosmic-text to shape on the calling thread.
/// `shape_into` calls it; nothing else shapes a buffer.
pub(crate) fn note_text_shaped() {
    TEXTS_SHAPED.with(|count| count.set(count.get() + 1));
}

/// Count one single-line ellipsis cut the binary search found, on the
/// calling thread.
pub(crate) fn note_cut_search() {
    CUT_SEARCHES.with(|count| count.set(count.get() + 1));
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::TextEngine;
    use crate::library::tests::tuffy;
    use crate::style::TextStyle;

    fn counted(work: impl FnOnce()) -> TextCounters {
        let before = TextCounters::this_thread();
        work();
        TextCounters::this_thread().since(before)
    }

    #[test]
    fn a_miss_shapes_once_and_a_hit_does_not() {
        let mut engine = TextEngine::new(&tuffy());
        let style = TextStyle::default();
        let miss = counted(|| {
            let _ = engine.shape_style("counters: miss then hit", &style, None, 1.0);
        });
        assert_eq!(miss.shape_invocations, 1);
        let hit = counted(|| {
            let _ = engine.shape_style("counters: miss then hit", &style, None, 1.0);
        });
        assert_eq!(hit, TextCounters::default());
    }

    #[test]
    fn an_ellipsis_search_is_one_shape_request() {
        let mut engine = TextEngine::new(&tuffy());
        let style = TextStyle::default().single_line();
        let mut shaped = None;
        let work = counted(|| {
            shaped = Some(Arc::clone(engine.shape_style(
                "a label far too long for its slot",
                &style,
                Some(40),
                1.0,
            )));
        });
        let shaped = shaped.expect("shaped");
        assert!(
            shaped.fit.truncated && shaped.size.width <= 40.0,
            "the label is cut, so the ellipsis search ran: {:?}",
            shaped.size
        );
        assert_eq!(work.shape_invocations, 1);
    }

    #[test]
    fn another_threads_work_is_not_counted_here() {
        let library = tuffy();
        let here = counted(|| {
            std::thread::spawn(move || {
                let mut engine = TextEngine::new(&library);
                let _ = engine.shape_style(
                    "counters: another thread",
                    &TextStyle::default(),
                    None,
                    1.0,
                );
                assert_eq!(engine.shape_invocations(), 1, "anchor: it shaped");
            })
            .join()
            .expect("the other thread shapes");
        });
        assert_eq!(here, TextCounters::default());
    }

    #[test]
    fn since_saturates() {
        let later = TextCounters {
            shape_invocations: 1,
            texts_shaped: 2,
            cut_searches: 5,
        };
        let earlier = TextCounters {
            shape_invocations: 3,
            texts_shaped: 4,
            cut_searches: 6,
        };
        assert_eq!(later.since(earlier), TextCounters::default());
    }
}
