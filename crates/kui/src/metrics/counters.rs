//! Cold-path counters: pipeline compiles and font-match scans, by the class
//! of thread they ran on.
//!
//! ADR-047 rule 5 forbids pipeline compiles on the frame path after the
//! first present and font-match scans on the UI thread. These counters say
//! where each one ran:
//!
//! - A **frame-path** thread is a window's UI thread or render thread. Each
//!   marks itself for its whole life with [`FramePath::mark_current_thread`].
//!   A harness that runs both halves of a frame on one thread marks each
//!   half with [`FramePath::enter`].
//! - Every other thread is a **worker**: the pipeline prewarm worker and its
//!   builder threads, the main thread while it opens a window, test threads.
//!
//! A shader module counts as a compile, like a render pipeline: both run
//! the shader compiler, and rule 5 forbids both. A full engine build for one
//! target format is 24 compiles (6 modules and 18 pipelines; computed from
//! the builders).
//!
//! Always compiled, with no feature gate. A compile costs 2-433 ms and a
//! scan 5-9 ms (measured, PERF-37 and MR-09), so a thread-local add and a
//! relaxed atomic add per event cost nothing measurable. Each count is kept
//! per process ([`PipelineCompiles::process`]) and per thread
//! ([`PipelineCompiles::this_thread`]): a test reads its own thread's work
//! exactly while other tests run on other threads.

use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

pub use kui_text::FontMatchScans;
pub use kui_types::{FramePath, FramePathScope};

thread_local! {
    static THREAD_COMPILES: Cell<PipelineCompiles> = const { Cell::new(PipelineCompiles::ZERO) };
}

static FRAME_PATH_COMPILES: AtomicU64 = AtomicU64::new(0);
static WORKER_COMPILES: AtomicU64 = AtomicU64::new(0);

/// Shader modules and render pipelines compiled, by thread class.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PipelineCompiles {
    /// Compiled on a UI or render thread. Rule 5 reads 0 after the first
    /// present.
    pub frame_path: u64,
    /// Compiled on any other thread.
    pub worker: u64,
}

impl PipelineCompiles {
    /// No compiles.
    pub const ZERO: Self = Self {
        frame_path: 0,
        worker: 0,
    };

    /// This process's totals.
    #[must_use]
    pub fn process() -> Self {
        Self {
            frame_path: FRAME_PATH_COMPILES.load(Ordering::Relaxed),
            worker: WORKER_COMPILES.load(Ordering::Relaxed),
        }
    }

    /// The calling thread's totals since it started.
    #[must_use]
    pub fn this_thread() -> Self {
        THREAD_COMPILES.with(Cell::get)
    }

    /// The compiles between `earlier` and `self`, saturating at zero.
    #[must_use]
    pub const fn since(self, earlier: Self) -> Self {
        Self {
            frame_path: self.frame_path.saturating_sub(earlier.frame_path),
            worker: self.worker.saturating_sub(earlier.worker),
        }
    }

    /// Every compile, whatever the thread.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.frame_path.saturating_add(self.worker)
    }
}

/// Count one shader module or render pipeline compile on the calling
/// thread. Only `render::gpu::unified::init::compile` calls it. A compile
/// on a frame path also logs a warning, once per compile: it is a rule 5
/// violation, and `warn!` survives release builds.
pub(crate) fn note_pipeline_compile() {
    let path = FramePath::current();
    THREAD_COMPILES.with(|cell| {
        let mut counts = cell.get();
        if path.is_some() {
            counts.frame_path += 1;
        } else {
            counts.worker += 1;
        }
        cell.set(counts);
    });
    if let Some(path) = path {
        FRAME_PATH_COMPILES.fetch_add(1, Ordering::Relaxed);
        tracing::warn!(
            ?path,
            "a shader compiled on the frame path (ADR-047 rule 5)"
        );
    } else {
        WORKER_COMPILES.fetch_add(1, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::TextStyle;
    use crate::text::TextSystem;

    /// The deterministic face kui-test bundles.
    const TUFFY: &[u8] = include_bytes!("../../../kui-test/fonts/Tuffy.ttf");

    /// Make one real font-match scan on the calling thread: a fresh text
    /// system's first buffer in the default style scans once.
    fn note_font_match_scan() {
        let mut system = TextSystem::with_bundled_fonts([TUFFY], "Tuffy");
        let before = FontMatchScans::this_thread();
        let _buffer = system.create_buffer("scan", &TextStyle::default(), None);
        assert_eq!(
            FontMatchScans::this_thread().since(before).total(),
            1,
            "a fresh text system's first buffer scans once",
        );
    }

    /// Run `work` on a fresh thread and return what that thread counted.
    fn on_thread(work: impl FnOnce() + Send + 'static) -> (PipelineCompiles, FontMatchScans) {
        std::thread::spawn(move || {
            work();
            (
                PipelineCompiles::this_thread(),
                FontMatchScans::this_thread(),
            )
        })
        .join()
        .expect("counter thread")
    }

    #[test]
    fn an_unmarked_thread_counts_as_a_worker() {
        let (compiles, scans) = on_thread(|| {
            assert_eq!(FramePath::current(), None);
            note_pipeline_compile();
            note_font_match_scan();
        });
        assert_eq!(
            compiles,
            PipelineCompiles {
                frame_path: 0,
                worker: 1
            }
        );
        assert_eq!(
            scans,
            FontMatchScans {
                ui_thread: 0,
                render_thread: 0,
                worker: 1
            }
        );
    }

    #[test]
    fn a_marked_thread_counts_on_the_frame_path() {
        let (compiles, scans) = on_thread(|| {
            FramePath::Render.mark_current_thread();
            note_pipeline_compile();
            note_font_match_scan();
        });
        assert_eq!(
            compiles,
            PipelineCompiles {
                frame_path: 1,
                worker: 0
            }
        );
        assert_eq!(
            scans,
            FontMatchScans {
                ui_thread: 0,
                render_thread: 1,
                worker: 0
            }
        );
    }

    #[test]
    fn a_scope_marks_its_half_and_restores_the_previous_mark() {
        let (_, scans) = on_thread(|| {
            FramePath::Ui.mark_current_thread();
            {
                let _render = FramePath::Render.enter();
                assert_eq!(FramePath::current(), Some(FramePath::Render));
                note_font_match_scan();
            }
            assert_eq!(FramePath::current(), Some(FramePath::Ui));
            note_font_match_scan();
            let worker = std::thread::spawn(FramePath::current)
                .join()
                .expect("child thread");
            assert_eq!(worker, None, "a mark is per thread");
        });
        assert_eq!(
            scans,
            FontMatchScans {
                ui_thread: 1,
                render_thread: 1,
                worker: 0
            }
        );
    }

    #[test]
    fn process_totals_see_every_thread() {
        let before = (PipelineCompiles::process(), FontMatchScans::process());
        on_thread(|| {
            FramePath::Ui.mark_current_thread();
            note_pipeline_compile();
            note_font_match_scan();
        });
        on_thread(|| {
            note_pipeline_compile();
            note_font_match_scan();
        });
        let compiles = PipelineCompiles::process().since(before.0);
        let scans = FontMatchScans::process().since(before.1);
        // Other tests count on other threads at the same time, so the
        // process delta is a lower bound here.
        assert!(
            compiles.frame_path >= 1 && compiles.worker >= 1,
            "{compiles:?}"
        );
        assert!(scans.ui_thread >= 1 && scans.worker >= 1, "{scans:?}");
    }

    #[test]
    fn since_saturates_and_total_adds_the_classes() {
        let later = PipelineCompiles {
            frame_path: 1,
            worker: 5,
        };
        let earlier = PipelineCompiles {
            frame_path: 3,
            worker: 2,
        };
        assert_eq!(
            later.since(earlier),
            PipelineCompiles {
                frame_path: 0,
                worker: 3
            }
        );
        assert_eq!(later.total(), 6);
        let scans = FontMatchScans {
            ui_thread: 2,
            render_thread: 1,
            worker: 4,
        };
        assert_eq!(scans.since(FontMatchScans::ZERO), scans);
        assert_eq!(scans.total(), 7);
    }
}
