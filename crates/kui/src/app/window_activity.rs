//! The OS half of a window's `ActivityState` (V1-D17).
//!
//! The window task keeps `key` (focus) and `occluded`; Low Power
//! and Reduce Motion arrive through the host's shared `OsActivityCell`,
//! read at the top of every loop iteration (DLH-i).

use kui_frame::ActivityState;

/// `state` with the OS flags applied, or `None` when they are unchanged.
pub(crate) fn os_flags_after(
    state: ActivityState,
    low_power: bool,
    reduce_motion: bool,
) -> Option<ActivityState> {
    let next = ActivityState {
        low_power,
        reduce_motion,
        ..state
    };
    (next != state).then_some(next)
}

#[cfg(test)]
mod tests {
    use kui_frame::ActivityState;

    use super::os_flags_after;

    const BACKGROUND: ActivityState = ActivityState {
        key: false,
        occluded: true,
        low_power: false,
        reduce_motion: false,
    };

    #[test]
    fn the_os_flags_are_copied_and_the_window_flags_kept() {
        let next = os_flags_after(BACKGROUND, true, true).expect("the flags changed");
        assert_eq!(
            next,
            ActivityState {
                key: false,
                occluded: true,
                low_power: true,
                reduce_motion: true,
            }
        );
    }

    #[test]
    fn unchanged_flags_are_not_a_change() {
        assert_eq!(os_flags_after(ActivityState::ACTIVE, false, false), None);
        let low_power = ActivityState {
            low_power: true,
            ..ActivityState::ACTIVE
        };
        assert_eq!(os_flags_after(low_power, true, false), None);
    }
}
