//! Regression: a content-only change (text rewrite) must NOT bump
//! `Reconciler::structural_version`, even though `content_version`
//! advances on the same frame.
//!
//! Phase 3 of the sub-ms frame budget plan (ADR-021) split the single
//! `tree_version` counter into a strict `structural_version`
//! (topology only) and a looser `content_version` (any rebuild). The
//! topology-keyed caches (hit-test, dirty-path) gate on
//! `structural_version`, so per-tick content rewrites — the in-flight
//! bar's price changing during SPY replay — no longer defeat them.
//!
//! This test pins the contract: mount a tree whose contents change
//! every frame (driven by an `Observable<String>` mutated from the
//! test), and assert that `content_version` strictly advances while
//! `structural_version` stays pinned.

use kui::component::layout::VStack;
use kui::component::primitives::TextView;
use kui::state::Observable;
use kui::{AnyView, Reactive, ReactiveContext};
use kui_test::Harness;

#[test]
fn text_content_change_does_not_bump_structural_version() {
    let label = Observable::new("Hello".to_string());
    let label_for_view = label.clone();

    let mut h = Harness::legacy(move || -> Box<dyn AnyView> {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            let text = ctx.read(&label_for_view);
            VStack::new((TextView::new(text),))
        }))
    });
    h.pump_until_idle();

    let s0 = h.structural_version();
    let c0 = h.content_version();
    assert!(
        s0 > 0,
        "structural_version must bump on initial mount (s0={s0})"
    );
    assert!(
        c0 > 0,
        "content_version must bump on initial mount (c0={c0})"
    );

    // Content-only mutation: the text changes but the tree shape
    // (a single TextView, leaf, no children) stays identical.
    label.set("Goodbye".to_string());
    h.pump_until_idle();

    let s1 = h.structural_version();
    let c1 = h.content_version();

    assert!(
        c1 > c0,
        "content_version must bump on text content change \
         (c0={c0}, c1={c1})"
    );
    assert_eq!(
        s1, s0,
        "structural_version must NOT bump on a text-only content \
         change (s0={s0}, s1={s1}, c0={c0}, c1={c1}). A bump here \
         means the per-tick text content path is being treated as a \
         topology mutation — the hit-test + dirty-path caches \
         (Phases 1.2/1.3 of the allocation-reduction plan) will be \
         defeated on every replay tick. See ADR-021."
    );

    // Repeat: each subsequent content rewrite should also leave
    // structural_version pinned.
    let s_before_burst = s1;
    let c_before_burst = c1;
    for i in 0..5 {
        label.set(format!("Tick {i}"));
        h.pump_until_idle();
    }
    let s2 = h.structural_version();
    let c2 = h.content_version();
    assert_eq!(
        s2, s_before_burst,
        "5 content-only ticks should leave structural_version pinned \
         (was {s_before_burst}, now {s2})"
    );
    assert!(
        c2 > c_before_burst,
        "content_version should advance across 5 content-only ticks \
         (was {c_before_burst}, now {c2})"
    );
}
