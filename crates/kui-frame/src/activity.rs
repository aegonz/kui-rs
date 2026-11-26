//! The activity policy (PERF-04, MR-18; amended 2026-11-26): when a
//! registration may fire, given the window's OS activity state.
//!
//! - **Occluded** (minimized, hidden, another Space, or fully covered): every
//!   class returns [`Admission::Paused`] (zero frames, zero wakes).
//! - **Visible non-key** (`!key && !occluded`): keeps animating for every class.
//! - **Reduce Motion:** pauses [`Activity::Ambient`] loops; [`Activity::Decorative`]
//!   remains admitted so the core's `MotionMode::Off` cap can snap and retire
//!   finite one-shots in a single frame instead of wedging them.
//! - **Cadence:** no fixed 33 ms / 67 ms wall-clock cap; looping animations and
//!   effects pace their own frames by visible change up to native refresh.

use std::time::Duration;

use crate::demand::Activity;

/// The window's activity inputs, from the OS.
///
/// `Default` is all `false`: a visible window that is not key, with no power
/// or motion restriction. [`ActivityState::ACTIVE`] is the key window, and
/// kui's window task starts each window there. Low Power and Reduce Motion
/// are seeded from the host's last read of the OS flags when the window is
/// created, and focus, occlusion and later flag changes arrive as events.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct ActivityState {
    /// The window is the key window.
    pub key: bool,
    /// The window is fully occluded (or hidden, or minimised).
    pub occluded: bool,
    /// macOS Low Power Mode is on.
    pub low_power: bool,
    /// The OS Reduce Motion accessibility setting is on.
    pub reduce_motion: bool,
}

impl ActivityState {
    /// A visible key window with no power or motion restriction.
    pub const ACTIVE: Self = Self {
        key: true,
        occluded: false,
        low_power: false,
        reduce_motion: false,
    };
}

/// Whether a registration may fire now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Admission {
    /// Fire in this frame.
    Now,
    /// Paused: fire nothing and demand nothing until the activity changes.
    /// A paused ambient registration shows its rest state while visible, or
    /// produces zero frames while occluded.
    Paused,
}

/// Activity admission gates for [`Activity`] classes.
///
/// Under the 2026-11-26 looping and cadence rulings, there is no fixed 33 ms /
/// 67 ms ambient wall-clock cap and visible background windows keep animating.
/// Looping animations and effects pace their own wakes by visible change up to
/// the display's native refresh, and stop completely when the window is
/// occluded.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ActivityPolicy;

impl ActivityPolicy {
    /// Caret toggle period (500 ms; AT-10: caret ≤ 4 fps). Caret
    /// registrations wake at `last_toggle + CARET_TOGGLE`.
    pub const CARET_TOGGLE: Duration = Duration::from_millis(500);

    /// Default window activity policy.
    #[must_use]
    pub const fn o1() -> Self {
        Self
    }

    /// Whether a registration of class `activity` may fire under `state`.
    ///
    /// - **Occluded:** returns [`Admission::Paused`] for every class (zero
    ///   frames, zero wakes while minimized, hidden, or fully covered).
    /// - **Essential:** [`Admission::Now`] whenever visible (key or background).
    /// - **Decorative:** [`Admission::Now`] whenever visible (including under
    ///   Reduce Motion so core `MotionMode::Off` snaps and retires one-shots in
    ///   one frame instead of pausing them indefinitely).
    /// - **Ambient:** [`Admission::Paused`] when occluded or Reduce Motion is
    ///   on; [`Admission::Now`] whenever visible (including non-key windows and
    ///   Low Power Mode), leaving per-loop pacing to visible change.
    #[must_use]
    pub const fn admit(&self, activity: Activity, state: &ActivityState) -> Admission {
        if state.occluded {
            return Admission::Paused;
        }
        match activity {
            Activity::Essential | Activity::Decorative => Admission::Now,
            Activity::Ambient => {
                if state.reduce_motion {
                    Admission::Paused
                } else {
                    Admission::Now
                }
            }
        }
    }
}
