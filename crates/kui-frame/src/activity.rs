//! The activity policy (PERF-04, MR-18; ADR-047 O1): when a registration
//! may fire, given the window's activity.

use std::time::{Duration, Instant};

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
    /// Rate-capped: the earliest instant at which `admit`, given the same
    /// `last_fire` and state, returns `Now`. Fire in the first frame at or
    /// after it.
    At(Instant),
    /// Paused: fire nothing and demand nothing until the activity changes.
    /// A paused ambient registration must show its rest state (the caret
    /// drawn, the pulse at its authored peak opacity).
    Paused,
}

/// Ambient caps and pauses. `o1()` holds O1's owner-approved values,
/// including the Low Power interval and the Reduce Motion pause that
/// ADR-046 decision 20(b) ratified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActivityPolicy {
    /// Minimum interval between ambient firings (O1: the pulse at about
    /// 30 fps).
    pub ambient_interval: Duration,
    /// Minimum ambient interval under Low Power Mode.
    pub low_power_ambient_interval: Duration,
    /// How early a firing may be admitted, so slot quantisation does not
    /// push an N-slot interval to N + 1 (4 slots at 120 Hz, 8 at 240 Hz).
    /// [`Admission::At`] reports the instant with the slack already taken off.
    pub admission_slack: Duration,
}

impl ActivityPolicy {
    /// O1: pulse at about 30 fps.
    pub const AMBIENT_INTERVAL: Duration = Duration::from_nanos(33_333_333);

    /// O1: the caret toggles every 500 ms (AT-10: caret ≤ 4 fps). Caret
    /// registrations return `ControlFlow::WaitUntil(last_toggle + CARET_TOGGLE)`.
    pub const CARET_TOGGLE: Duration = Duration::from_millis(500);

    /// O1: Low Power halves the ambient rate (about 15 fps). Ratified by
    /// ADR-046 decision 20(b).
    pub const LOW_POWER_AMBIENT_INTERVAL: Duration = Duration::from_nanos(66_666_667);

    /// The ADR-047 O1 policy.
    pub const fn o1() -> Self {
        Self {
            ambient_interval: Self::AMBIENT_INTERVAL,
            low_power_ambient_interval: Self::LOW_POWER_AMBIENT_INTERVAL,
            admission_slack: Duration::from_millis(1),
        }
    }

    /// Whether a registration of class `activity`, last fired at
    /// `last_fire`, may fire at `now`.
    ///
    /// - Essential: paused only while occluded (nothing is visible).
    /// - Decorative: runs at full refresh while visible unless Reduce Motion is
    ///   on (or the window is occluded), in which case it pauses.
    /// - Ambient: paused when the window is not key, is occluded, or Reduce
    ///   Motion is on (the Reduce Motion pause is ratified by ADR-046
    ///   decision 20(b)); otherwise capped to one firing per
    ///   `ambient_interval`, or per `low_power_ambient_interval` under Low
    ///   Power. Until `last_fire + interval − admission_slack` it answers
    ///   `At` that instant, and `Now` from then on.
    pub fn admit(
        &self,
        activity: Activity,
        state: &ActivityState,
        last_fire: Option<Instant>,
        now: Instant,
    ) -> Admission {
        if state.occluded {
            return Admission::Paused;
        }
        match activity {
            Activity::Essential => Admission::Now,
            Activity::Decorative => {
                if state.reduce_motion {
                    Admission::Paused
                } else {
                    Admission::Now
                }
            }
            Activity::Ambient => {
                if !state.key || state.reduce_motion {
                    return Admission::Paused;
                }
                let interval = if state.low_power {
                    self.low_power_ambient_interval
                } else {
                    self.ambient_interval
                };
                // An earliest instant `Instant` cannot hold (a nonsensical
                // `last_fire`) admits, and the firing re-anchors `last_fire`.
                let earliest = last_fire.and_then(|last| {
                    last.checked_add(interval.saturating_sub(self.admission_slack))
                });
                match earliest {
                    Some(earliest) if now < earliest => Admission::At(earliest),
                    _ => Admission::Now,
                }
            }
        }
    }
}
