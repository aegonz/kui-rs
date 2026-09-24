//! `RedrawSignal` — the single, type-safe "request a frame" capability.
//!
//! Holds an `Arc<SchedulerBinding>` (not a raw `mpsc::Sender<()>`) and exposes
//! exactly one operation: [`RedrawSignal::notify`]. The narrowing is
//! deliberate — see [[adr-008-unify-request-a-frame]]. Before this type,
//! consumers received a `tokio::sync::mpsc::Sender<()>` whose surface
//! includes `.send().await`, an `.await` point that blocks the frame loop
//! once the bounded channel fills. Client-app's `run_replay_feed`
//! reproduced that foot-gun on 2026-05-22 — "the in-flight bar stops
//! animating after the first frame" — and the wiki had warned against it
//! in prose for months, but the type system permitted it unconditionally.
//!
//! `RedrawSignal` lifts the contract into the type system: there is no
//! `.send().await` method, only `.notify()`. The notify call routes
//! through [`SchedulerBinding::schedule_frame`], which is idempotent
//! within a frame (`has_scheduled_frame` swap) — so a flurry of dirty
//! marks, animation ticks, and external task pings collapse to at most
//! one `try_send` syscall per frame regardless of who calls it.
//!
//! ## Where it comes from
//!
//! Derive a signal from a per-window scheduler:
//!
//! ```ignore
//! let signal = RedrawSignal::from_scheduler(scheduler.clone());
//! // Hand `signal` to anything that needs to ask for a redraw —
//! // background tasks, dirty registries, theme controllers, overlays.
//! signal.notify();
//! ```
//!
//! `SchedulerBinding::redraw_signal()` is the canonical accessor when a
//! binding is already in hand.

use std::sync::Arc;

use super::SchedulerBinding;

/// A clonable, lightweight handle for asking the per-window frame loop to
/// produce another frame. Wraps a shared `SchedulerBinding`.
///
/// See the module-level docs for the contract and motivation.
#[derive(Clone)]
pub struct RedrawSignal {
    scheduler: Arc<SchedulerBinding>,
}

impl RedrawSignal {
    /// Derive a redraw signal from the per-window scheduler binding.
    #[inline]
    pub fn from_scheduler(scheduler: Arc<SchedulerBinding>) -> Self {
        Self { scheduler }
    }

    /// Request another frame. Idempotent within a frame via
    /// `SchedulerBinding::schedule_frame`'s `has_scheduled_frame` swap —
    /// the first caller in a frame pays a `try_send` syscall, subsequent
    /// callers skip even that. Safe to call from any thread, including
    /// inside `tokio::spawn`ed tasks.
    #[inline]
    pub fn notify(&self) {
        self.scheduler.schedule_frame();
    }
}

impl std::fmt::Debug for RedrawSignal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RedrawSignal").finish_non_exhaustive()
    }
}
