//! The frame-path class of a thread (ADR-047 rule 5).
//!
//! A **frame-path** thread is a window's UI thread or render thread. Each
//! marks itself for its whole life with [`FramePath::mark_current_thread`].
//! A harness that runs both halves of a frame on one thread marks each
//! half with [`FramePath::enter`]. Every other thread is a worker. kui's
//! pipeline-compile counter and kui-text's font-match scan counter read the
//! mark to say where each event ran; it lives here, in the leaf crate, so
//! both can.

use std::cell::Cell;
use std::marker::PhantomData;

/// The frame-path class of a thread (ADR-047 rule 5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FramePath {
    /// A window's UI thread: rebuild, layout and primitive emission.
    Ui,
    /// A window's render thread: encode, submit and present.
    Render,
}

thread_local! {
    static MARK: Cell<Option<FramePath>> = const { Cell::new(None) };
}

impl FramePath {
    /// Mark the calling thread as this class for the rest of its life.
    /// The render thread and the window's UI thread call it first.
    pub fn mark_current_thread(self) {
        MARK.with(|mark| mark.set(Some(self)));
    }

    /// Mark the calling thread as this class until the returned scope
    /// drops; the previous mark then comes back. For a harness that runs a
    /// frame's UI half and render half on one thread.
    pub fn enter(self) -> FramePathScope {
        let previous = MARK.with(|mark| mark.replace(Some(self)));
        FramePathScope {
            previous,
            _same_thread: PhantomData,
        }
    }

    /// The calling thread's class, or `None` on a worker.
    #[must_use]
    pub fn current() -> Option<Self> {
        MARK.with(Cell::get)
    }
}

/// A [`FramePath::enter`] mark. It restores the previous mark on drop, on
/// the thread that made it (the type is neither `Send` nor `Sync`).
#[must_use = "the mark lasts only while the scope is alive"]
#[derive(Debug)]
pub struct FramePathScope {
    previous: Option<FramePath>,
    _same_thread: PhantomData<*const ()>,
}

impl Drop for FramePathScope {
    fn drop(&mut self) {
        MARK.with(|mark| mark.set(self.previous));
    }
}
