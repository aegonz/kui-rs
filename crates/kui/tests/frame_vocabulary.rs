//! `kui::frame` names kui-frame's demand vocabulary (KUI v2 V1, demand-api).

use kui::frame::{ActivityState, FOREGROUND, FrameDemand, Lane};

#[test]
fn foreground_is_a_key_unoccluded_window() {
    // `FOREGROUND` is a `const`, so its fields are checked at compile time.
    const { assert!(FOREGROUND.key) };
    const { assert!(!FOREGROUND.occluded) };
    const { assert!(!FOREGROUND.low_power) };
    const { assert!(!FOREGROUND.reduce_motion) };
    assert_eq!(
        FOREGROUND,
        ActivityState::ACTIVE,
        "one definition, in kui-frame"
    );
}

#[test]
fn frame_demand_is_reachable_through_kui() {
    let mut demand = FrameDemand::EMPTY;
    assert!(demand.is_empty());
    demand.insert(Lane::Layout);
    assert!(demand.contains(Lane::Layout));
    assert!(!demand.contains(Lane::Paint));
}
