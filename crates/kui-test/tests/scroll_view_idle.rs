//! Regression: scrollbar animator registrations must stop firing once their
//! curves complete.
//!
//! On 2026-05-13 a render spin was observed in client-app where opening
//! the search popup (which contains a scroll view) kept the binding
//! pinned at the throttled frame cadence indefinitely, even with the
//! window idle and the user not interacting. The cause was the
//! `ScrollViewElement` only calling `tick(now)` on
//! `scrollbar_track_alpha` inside `tick_scrollbar_fade`, leaving the
//! `scrollbar_opacity` and `scrollbar_strip_thickness` animators'
//! internal every-frame V0 tickers registered with the binding forever —
//! each frame the binding reported work due at `frame_time`, so the
//! post-frame re-arm woke the redraw channel every frame.
//!
//! This test stands up a real `ScrollView` inside the headless harness,
//! lets the scrollbar's initial show animation run to completion, then
//! advances animation time well past every fade/expand duration. The
//! binding must reach `next_wake().is_none()`.

use std::time::Duration;

use kui::component::{AnyView, Empty};
use kui::composites::{ScrollView, ScrollbarVisibility};
use kui_test::Harness;

#[test]
fn scrollbar_idle_settles_binding_after_animations_complete() {
    // Always-visible scrollbar so the bar appears even without an
    // active hover/scroll input. The strip-thickness + opacity animators
    // run their initial transitions immediately on mount.
    let mut h = Harness::legacy(|| -> Box<dyn AnyView> {
        Box::new(ScrollView::vertical(Empty).scrollbar_visibility(ScrollbarVisibility::Always))
    });
    h.pump_until_idle();

    // Advance well past every documented scrollbar animation duration
    // (fade-in, fade-out, strip-collapse). 2 seconds is overkill for
    // sub-300ms curves and matches the SCROLLBAR_IDLE_DELAY of 700ms
    // plus the 250ms fade-out plus generous slack.
    for _ in 0..16 {
        h.advance_time(Duration::from_millis(128));
        h.pump_until_idle();
    }

    // With the bug present, `registration_stats().firing()` would stay at
    // 2 (`scrollbar_opacity` + `scrollbar_strip_thickness` registrations
    // pinned) and `next_wake()` would stay due every frame.
    let scheduler = h.scheduler();
    assert_eq!(
        scheduler.registration_stats().firing(),
        0,
        "scrollbar animator registrations must stop firing once their curves complete; \
         leftover registrations indicate `tick_scrollbar_fade` is skipping a `tick(now)` call",
    );
    assert!(
        scheduler.next_wake().is_none(),
        "binding must idle once every scrollbar animation has settled",
    );
}
