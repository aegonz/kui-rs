//! Regression: scrollbar animator tickers must stop firing once their
//! curves complete.
//!
//! On 2026-05-13 a render spin was observed in client-app where opening
//! the search popup (which contains a scroll view) kept the binding
//! pinned at the throttled frame cadence indefinitely, even with the
//! window idle and the user not interacting. The cause was the
//! `ScrollViewElement` only calling `tick(now)` on
//! `scrollbar_track_alpha` inside `tick_scrollbar_fade`, leaving the
//! `scrollbar_opacity` and `scrollbar_strip_thickness` animators'
//! internal tickers (`min_interval=0`) registered with the binding
//! forever — each frame `next_due_at()` returned `frame_time`, so
//! `handle_post_frame_callbacks` re-armed the redraw channel every frame.
//!
//! This test stands up a real `ScrollView` inside the headless harness,
//! lets the scrollbar's initial show animation run to completion, then
//! advances animation time well past every fade/expand duration. The
//! binding must reach `has_scheduled_frame() == false`.

use std::time::Duration;

use kui::component::{AnyView, Empty};
use kui::composites::{ScrollView, ScrollbarVisibility};
use kui_test::Harness;

#[test]
fn scrollbar_idle_settles_binding_after_animations_complete() {
    // Always-visible scrollbar so the bar appears even without an
    // active hover/scroll input. The strip-expand + opacity animators
    // run their initial transitions immediately on mount.
    let mut h = Harness::new(|| -> Box<dyn AnyView> {
        Box::new(ScrollView::vertical(Empty).scrollbar_visibility(ScrollbarVisibility::Always))
    });
    h.pump_until_idle();

    // Advance well past every documented scrollbar animation duration
    // (fade-in, fade-out, strip-expand). 2 seconds is overkill for
    // sub-300ms curves and matches the SCROLLBAR_IDLE_DELAY of 700ms
    // plus the 250ms fade-out plus generous slack.
    for _ in 0..16 {
        h.advance_time(Duration::from_millis(128));
        h.pump_until_idle();
    }

    // With the bug present, `transient_callback_count()` would stay at
    // 2 (`scrollbar_opacity` + `scrollbar_strip_thickness` tickers
    // pinned) and `has_scheduled_frame()` would re-arm every frame.
    let scheduler = h.scheduler();
    assert_eq!(
        scheduler.transient_callback_count(),
        0,
        "scrollbar animator tickers must unregister once their curves complete; \
         leftover tickers indicate `tick_scrollbar_fade` is skipping a `tick(now)` call",
    );
    assert!(
        !scheduler.has_scheduled_frame(),
        "binding must idle once every scrollbar animation has settled",
    );
}
