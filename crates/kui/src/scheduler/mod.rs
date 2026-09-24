//! Frame scheduling and ticker primitives.
//!
//! `SchedulerBinding` owns the per-window frame clock and the ticker registry.
//! It is the single source of truth for "is another frame needed" — both the
//! production frame loop (`window_task::render_frame`) and the test harness
//! (`Harness::pump`) consult [`SchedulerBinding::has_scheduled_frame`] to
//! decide whether to keep producing frames.
//!
//! Tickers are the only animation primitive. A `Ticker` is created through a
//! [`TickerProvider`] (typically obtained from a `MountContext`), registered
//! with the binding when `start()` is called, and unregistered when it is
//! `stop()`ed or dropped. On each `handle_begin_frame`, the binding fires every
//! active ticker's callback with the elapsed `Duration` since the ticker
//! started.
//!
//! Higher-level abstractions (`AnimationController`, typed `Animation<T>`
//! adapters, and implicit animations) are layered on top in
//! `crate::animation` — this module owns only the scheduling contract.
//!
//! This module is part of the Flutter-style scheduler restructuring; see
//! `~/.local-dev/plans/i-want-to-introduce-hazy-pike.md` for the broader plan.

mod binding;
mod redraw_signal;
mod ticker;
mod timer_task;

pub use binding::{PersistentHandle, SchedulerBinding, SchedulerPhase};
pub use redraw_signal::RedrawSignal;
pub use ticker::{Ticker, TickerBuilder, TickerProvider};
pub use timer_task::TimerTask;
