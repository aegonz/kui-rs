//! KUI's new core in a window (ADR-048, ADR-049).
//!
//! [`CoreWindow`] is the UI core a kui-host window loop drives for a
//! kui-core window: it owns the window's phases (`kui_core::phase`: its
//! node table and bodies, change set and cell rows, read edges, states and
//! visit counts), the frame's records, and, when it draws, a kui-render
//! window and its retained target. A frame runs the phases (the drain,
//! ingest, then Build to Props, laid out in the window's viewport, which a
//! resize or a scale change sets), and applies and renders the records
//! Paint and Props wrote, all on the window's one UI thread; the encode
//! composites the retained target onto the drawable. It reads no clock.
//! The cursor its bodies ask for goes to the host through kui-host's
//! `HostCallCell`, once per change.
//!
//! [`run`] opens a `CoreWindow` on screen: winit on the main thread, which
//! makes the window's host calls, and the window loop on the window's own
//! UI thread. [`run_scoped`] adds an app scope, made before the window,
//! and an exit hook that gets it as the run ends ([`LaunchCx`],
//! [`ExitCx`]). The OS's app events (a link with one of the app's URL
//! schemes, files to open) reach the window's handlers
//! ([`SetupCx::on_app_event`], [`AppEvent`]), a launch's included. The
//! app's identity ([`AppIdentity`]: its id, its name, its data folder)
//! comes from [`LaunchCx::identity`].
//!
//! With the `session` feature, every kui-persist store in the process is
//! flushed at the end of a run, on every quit route KUI sees, after the
//! window's close handlers and the exit hook and within
//! `PERSIST_FLUSH_BOUND` (500 ms); its pending saves start at once when the
//! app resigns active or hides, or the window is covered. An app opens its
//! stores in its scope or later. Without the feature kui-app reaches no
//! kui-persist, and an app that keeps stores of its own calls
//! `kui_persist::flush_all` itself before it exits.
//!
//! With the `testing` feature, the `testing` module steps a `CoreWindow`
//! headless through kui-host's real window loop on a scripted clock, at
//! production scale, with a deterministic font: the floors and the
//! incremental oracle run on it.
//!
//! With the `metrics` feature, `WindowCounts` reads a window's loop wakes,
//! builds, frames, ingest steps and pacer replans from another thread while
//! it runs on screen (the `covered_feed` example), and
//! `SetupCx::attach_timings` plus `SetupCx::set_frame_probe` expose
//! per-frame `WindowTimings` and UI-thread build/present hooks (the
//! `theme_switch` proof binary in `kui-proofs`).
//!
//! kui-core and kui-host name no part of this crate
//! (kui-core's `tests/dependency_gate.rs`).

// The lib tests' allocation checks count each thread's allocations.
#[cfg(all(test, feature = "testing"))]
#[global_allocator]
static TEST_ALLOCATOR: kui_counters::alloc::Counting = kui_counters::alloc::Counting::untagged();

/// A placement probe line (`probe-placement`, [`probe`]): its arguments
/// are evaluated only when lines are written. Without the feature it
/// expands to nothing.
#[cfg(feature = "probe-placement")]
macro_rules! probe {
    ($($text:tt)*) => {
        if $crate::probe::on() {
            $crate::probe::line(format_args!($($text)*))
        }
    };
}

/// A probe sub-span's end (`probe-placement`): `lap!(laps, "name")` on a
/// [`probe::Laps`]. Without the feature it expands to nothing.
#[cfg(feature = "probe-placement")]
macro_rules! lap {
    ($laps:expr, $name:literal) => {
        $laps.lap($name)
    };
}

/// Without the feature, a sub-span's end is nothing. Only the session's
/// placement has sub-spans.
#[cfg(all(feature = "session", not(feature = "probe-placement")))]
macro_rules! lap {
    ($($text:tt)*) => {
        ()
    };
}

/// A placement probe line (`probe-placement`); without the feature it
/// expands to nothing, and its arguments are not evaluated.
#[cfg(not(feature = "probe-placement"))]
macro_rules! probe {
    ($($text:tt)*) => {
        ()
    };
}

/// Without the feature, a probe line's arguments are not evaluated: no
/// clock read, no format, nothing. The compiler guards it too: some probe
/// lines' arguments name the probe module, or values that exist only with
/// the feature, so a macro that evaluated its arguments would not build.
#[cfg(all(test, not(feature = "probe-placement")))]
mod probe_off {
    #[test]
    fn a_probe_line_evaluates_nothing() {
        let evaluated = std::cell::Cell::new(false);
        probe!("{}", {
            evaluated.set(true);
            0
        });
        assert!(!evaluated.get());
    }
}

mod drawing;
mod glyphs;
mod persist;
#[cfg(feature = "probe-placement")]
pub mod probe;
mod runner;
mod scope;
mod session;
#[cfg(test)]
mod test_time;
mod wall;
mod window;

pub use drawing::{Drawable, Drawing};
pub use kui_core::anim::MotionMode;
pub use kui_frame::GpuPrewarm;
pub use kui_host::app::app_events::AppEvent;
pub use kui_host::app::host_calls::ProcessActivity;
pub use kui_host::app::identity::AppIdentity;
#[cfg(feature = "metrics")]
pub use kui_host::metrics::window_timings::WindowTimings;
pub use kui_host::window::{SystemAppearance, SystemColorScheme};
#[cfg(feature = "session")]
pub use persist::PERSIST_FLUSH_BOUND;
pub use runner::{OpenError, RendererCapacity, RunError, WindowOptions, run, run_scoped};
pub use scope::{ExitCx, ExitReason, LaunchCx};
pub use session::{LastLaunch, SessionOptions};
pub use wall::SystemWall;
#[cfg(feature = "metrics")]
pub use window::{
    AfterBuildFn, AfterPresentFn, BeforeBuildFn, FrameProbe, FrameRecordFn, PacedFn, WindowCounts,
};
pub use window::{
    AppEventCx, AppearanceCx, CoreWindow, LocaleCx, RESYNC_ASKS, SetupCx, Viewport, delta_capacity,
    renderer_config,
};

#[cfg(feature = "testing")]
pub mod testing;

/// Whether `kui-app` was built with its `metrics` feature.
pub const METRICS_ENABLED: bool = cfg!(feature = "metrics");

/// Whether `kui-app` was built with its test-only `testing` feature.
pub const TESTING_ENABLED: bool = cfg!(feature = "testing");
