//! The O1 activity policy (PERF-04, MR-18): ambient work at about 30 fps,
//! a 500 ms caret toggle, 0 when inactive or occluded; Essential work at
//! full rate whenever visible.

use std::time::{Duration, Instant};

use kui_frame::{Activity, ActivityPolicy, ActivityState, Admission};

const T: Duration = Duration::from_nanos(8_333_333);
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
    let period = Duration::from_nanos(1_000_000_000 / u64::from(hz));
    let start = Instant::now();
    let mut last = None;
    let mut fired = 0;
    for k in 0..hz {
        let now = start + period * k;
        if policy.admit(activity, state, last, now) == Admission::Now {
            fired += 1;
            last = Some(now);
        }
    }
    fired
}

/// Firings of one ambient registration whose host honours `Admission::At`,
/// as demand-api's `fire_cell` does: after `At(t)` it skips every slot
/// before `t` without asking again. Checks that each `At(t)` is the earliest
/// instant `admit` returns `Now`.
fn honoured_rate(hz: u32, state: &ActivityState) -> u32 {
    let policy = ActivityPolicy::o1();
    let period = Duration::from_nanos(1_000_000_000 / u64::from(hz));
    let start = Instant::now();
    let mut last = None;
    let mut next_at = None;
    let mut fired = 0;
    for k in 0..hz {
        let now = start + period * k;
        if next_at.is_some_and(|at| at > now) {
            continue;
        }
        match policy.admit(Activity::Ambient, state, last, now) {
            Admission::Now => {
                fired += 1;
                last = Some(now);
                next_at = None;
            }
            Admission::At(at) => {
                assert!(at > now, "{state:?}: At({at:?}) is not after {now:?}");
                assert_eq!(
                    policy.admit(Activity::Ambient, state, last, at),
                    Admission::Now,
                    "{state:?}: admit refuses the instant it reported"
                );
                assert_eq!(
                    policy.admit(Activity::Ambient, state, last, at - Duration::from_nanos(1)),
                    Admission::At(at),
                    "{state:?}: admit accepts an instant before the one it reported"
                );
                next_at = Some(at);
            }
            Admission::Paused => panic!("{state:?}: an active ambient registration paused"),
        }
    }
    fired
}

#[test]
fn essential_work_runs_every_slot_unless_occluded() {
    for hz in RATES_HZ {
        for s in [ActivityState::ACTIVE, INACTIVE, RESTRICTED] {
            assert_eq!(rate(hz, Activity::Essential, &s), hz, "{hz} Hz: {s:?}");
        }
    }
    let policy = ActivityPolicy::o1();
    assert_eq!(
        policy.admit(Activity::Essential, &OCCLUDED, None, Instant::now()),
        Admission::Paused
    );
}

#[test]
fn ambient_work_is_capped_at_30_fps() {
    for hz in RATES_HZ {
        assert_eq!(rate(hz, Activity::Ambient, &ActivityState::ACTIVE), 30);
    }
}

#[test]
fn ambient_work_halves_under_low_power() {
    for hz in RATES_HZ {
        assert_eq!(rate(hz, Activity::Ambient, &LOW_POWER), 15);
    }
}

#[test]
fn a_host_that_honours_at_keeps_the_same_rates() {
    for hz in RATES_HZ {
        assert_eq!(honoured_rate(hz, &ActivityState::ACTIVE), 30);
        assert_eq!(honoured_rate(hz, &LOW_POWER), 15);
    }
}

#[test]
fn ambient_work_pauses_when_inactive_occluded_or_reducing_motion() {
    assert_eq!(
        ActivityState::default(),
        INACTIVE,
        "the default is a visible window that is not key"
    );
    let policy = ActivityPolicy::o1();
    let now = Instant::now();
    for s in [INACTIVE, OCCLUDED, REDUCE_MOTION] {
        assert_eq!(
            policy.admit(Activity::Ambient, &s, None, now),
            Admission::Paused,
            "{s:?}"
        );
        for hz in RATES_HZ {
            assert_eq!(rate(hz, Activity::Ambient, &s), 0, "{hz} Hz: {s:?}");
        }
    }
}

#[test]
fn a_rate_capped_firing_reports_when_it_may_run() {
    let policy = ActivityPolicy::o1();
    assert_eq!(policy.admission_slack, Duration::from_millis(1));
    let last = Instant::now();
    let now = last + T;
    for (state, interval) in [
        (ActivityState::ACTIVE, ActivityPolicy::AMBIENT_INTERVAL),
        (LOW_POWER, ActivityPolicy::LOW_POWER_AMBIENT_INTERVAL),
    ] {
        let at = last + interval - policy.admission_slack;
        assert_eq!(
            policy.admit(Activity::Ambient, &state, Some(last), now),
            Admission::At(at),
            "{state:?}"
        );
        assert_eq!(
            policy.admit(Activity::Ambient, &state, Some(last), at),
            Admission::Now,
            "{state:?}"
        );
    }
}

#[test]
fn a_caret_on_its_500_ms_toggle_is_admitted_every_time_at_2_fps() {
    let policy = ActivityPolicy::o1();
    let start = Instant::now();
    let mut last = None;
    let mut toggles = 0;
    for i in 0..4 {
        let now = start + ActivityPolicy::CARET_TOGGLE * i;
        assert_eq!(
            policy.admit(Activity::Ambient, &ActivityState::ACTIVE, last, now),
            Admission::Now
        );
        last = Some(now);
        toggles += 1;
    }
    // 4 toggles in 2 s: 2 fps, under AT-10's caret ceiling of 4 fps.
    assert_eq!(toggles, 4);
}

#[test]
fn decorative_work_runs_at_full_rate_unless_occluded_or_reducing_motion() {
    let policy = ActivityPolicy::o1();
    let now = Instant::now();
    for hz in RATES_HZ {
        for s in [ActivityState::ACTIVE, INACTIVE, LOW_POWER] {
            assert_eq!(rate(hz, Activity::Decorative, &s), hz, "{hz} Hz: {s:?}");
        }
    }
    for s in [OCCLUDED, REDUCE_MOTION, RESTRICTED] {
        assert_eq!(
            policy.admit(Activity::Decorative, &s, None, now),
            Admission::Paused,
            "{s:?}"
        );
        for hz in RATES_HZ {
            assert_eq!(rate(hz, Activity::Decorative, &s), 0, "{hz} Hz: {s:?}");
        }
    }
}
