//! Activity admission policy tests:
//! - Occluded windows pause every class (zero frames, zero wakes).
//! - Visible non-key background windows keep animating for every class.
//! - No fixed 33 ms / 67 ms ambient wall-clock cap (Low Power does not impose a
//!   fixed 15 fps divisor; loops pace by visible change up to native refresh).
//! - Reduce Motion pauses `Ambient` while admitting `Decorative` so core
//!   `MotionMode::Off` snaps and retires one-shots instead of wedging them.

use kui_frame::{Activity, ActivityPolicy, ActivityState, Admission};

const RATES_HZ: [u32; 2] = [120, 240];

const INACTIVE: ActivityState = ActivityState {
    key: false,
    ..ActivityState::ACTIVE
};
const OCCLUDED: ActivityState = ActivityState {
    occluded: true,
    ..ActivityState::ACTIVE
};
const LOW_POWER: ActivityState = ActivityState {
    low_power: true,
    ..ActivityState::ACTIVE
};
const REDUCE_MOTION: ActivityState = ActivityState {
    reduce_motion: true,
    ..ActivityState::ACTIVE
};
const RESTRICTED: ActivityState = ActivityState {
    low_power: true,
    reduce_motion: true,
    ..ActivityState::ACTIVE
};

/// Firings per second of one registration checked at every native slot.
fn rate(hz: u32, activity: Activity, state: &ActivityState) -> u32 {
    let policy = ActivityPolicy::o1();
    let mut fired = 0;
    for _ in 0..hz {
        if policy.admit(activity, state) == Admission::Now {
            fired += 1;
        }
    }
    fired
}

#[test]
fn essential_work_runs_every_slot_unless_occluded() {
    for hz in RATES_HZ {
        for s in [ActivityState::ACTIVE, INACTIVE, LOW_POWER, RESTRICTED] {
            assert_eq!(rate(hz, Activity::Essential, &s), hz, "{hz} Hz: {s:?}");
        }
    }
    let policy = ActivityPolicy::o1();
    assert_eq!(
        policy.admit(Activity::Essential, &OCCLUDED),
        Admission::Paused
    );
}

#[test]
fn decorative_work_stays_admitted_while_visible_including_reduce_motion() {
    // Under Reduce Motion, core MotionMode::Off snaps and retires finite
    // one-shots in one pass; pausing Decorative in kui-frame would wedge them.
    let policy = ActivityPolicy::o1();
    for hz in RATES_HZ {
        for s in [
            ActivityState::ACTIVE,
            INACTIVE,
            LOW_POWER,
            REDUCE_MOTION,
            RESTRICTED,
        ] {
            assert_eq!(rate(hz, Activity::Decorative, &s), hz, "{hz} Hz: {s:?}");
        }
    }
    assert_eq!(
        policy.admit(Activity::Decorative, &OCCLUDED),
        Admission::Paused
    );
    for hz in RATES_HZ {
        assert_eq!(rate(hz, Activity::Decorative, &OCCLUDED), 0, "{hz} Hz");
    }
}

#[test]
fn ambient_keeps_animating_when_visible_non_key_and_has_no_fixed_cap() {
    assert_eq!(
        ActivityState::default(),
        INACTIVE,
        "the default is a visible window that is not key"
    );
    // Visible key, visible non-key background, and Low Power all admit up to
    // native refresh (looping animations pace themselves by visible change).
    for hz in RATES_HZ {
        for s in [ActivityState::ACTIVE, INACTIVE, LOW_POWER] {
            assert_eq!(rate(hz, Activity::Ambient, &s), hz, "{hz} Hz: {s:?}");
        }
    }
}

#[test]
fn ambient_pauses_only_when_occluded_or_reducing_motion() {
    let policy = ActivityPolicy::o1();
    for s in [OCCLUDED, REDUCE_MOTION, RESTRICTED] {
        assert_eq!(
            policy.admit(Activity::Ambient, &s),
            Admission::Paused,
            "{s:?}"
        );
        for hz in RATES_HZ {
            assert_eq!(rate(hz, Activity::Ambient, &s), 0, "{hz} Hz");
        }
    }
}

#[test]
fn a_caret_on_its_500_ms_toggle_is_admitted_every_time_at_2_fps() {
    let policy = ActivityPolicy::o1();
    assert_eq!(ActivityPolicy::CARET_TOGGLE.as_millis(), 500);
    let mut toggles = 0;
    for _ in 0..4 {
        assert_eq!(
            policy.admit(Activity::Ambient, &ActivityState::ACTIVE),
            Admission::Now
        );
        toggles += 1;
    }
    assert_eq!(toggles, 4);
}
