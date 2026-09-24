//! Per-element memoization of the child-content `Environment`.
//!
//! Regression coverage for the cache that backs
//! [`ButtonElement::content_environment`]. `button_content_style` +
//! `control_content_environment` allocate a fresh `Environment` (Arc +
//! HashMap + value Arcs) on every render/layout call. dhat-heap attributed
//! ~933 allocs/frame to those two helpers on the
//! `chart_replay_spy_baseline` workload before the cache landed — the
//! single largest in-scope allocation hot site.
//!
//! These tests pin two contracts:
//!
//! 1. **Identity reuse.** When the resolved [`ButtonStyle`] and the
//!    parent environment's content fingerprint are unchanged, repeated
//!    `Element::layout` passes return the same `Arc<Environment>`
//!    (`Arc::ptr_eq` succeeds on the cached pointer).
//! 2. **No system allocations.** Between two identical layouts, the
//!    thread-local `AllocSnapshot` delta is zero. kui's lib-test binary
//!    installs the counting allocator (`lib.rs`, audit E7), so a
//!    regression that reintroduces per-frame `Environment` construction
//!    fails this assertion on every `cargo test` run.

use super::support::*;

use crate::alloc_counter::AllocSnapshot;
use std::sync::Arc;

/// Drive `Element::layout` twice with the same inputs and confirm the
/// cached `Arc<Environment>` is returned identity-equal on the second
/// call. Asserts the system allocation delta is zero between calls.
#[test]
fn layout_reuses_cached_environment_arc_when_inputs_unchanged() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let button = Button::text("Hi");
    let mut element = button.build(&mut build_ctx);

    // First layout warms the cache. We don't measure allocations here
    // because the first layout legitimately allocates the cached env;
    // the steady-state contract starts on the second pass.
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    let first = element.content_environment(&env);

    // Second layout must use the cache. Snapshot allocs immediately
    // before so the delta covers exactly the work between snapshots.
    let before = AllocSnapshot::current_thread();
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    let second = element.content_environment(&env);
    let after = AllocSnapshot::current_thread();
    let delta = after.delta_since(before);

    assert!(
        Arc::ptr_eq(&first, &second),
        "second content_environment call must return the cached Arc when \
         neither style nor parent env changed; got distinct Arcs"
    );

    // Live regression guard: the lib-test counting allocator + the
    // thread-local delta make this bite on every `cargo test` run — a
    // future refactor that reintroduces per-call allocation trips it
    // immediately.
    assert_eq!(
        delta.allocs, 0,
        "steady-state layout must not allocate; got {} alloc(s) between calls",
        delta.allocs,
    );
}

/// Cache must invalidate when the resolved style changes. The same
/// element rebuilt with a different style returns a new
/// `Arc<Environment>` whose identity differs from the prior cached one.
#[test]
fn rebuild_with_changed_style_invalidates_cached_environment() {
    let env = themed_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let mut element = Button::text("A").build(&mut build_ctx);
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);
    let before = element.content_environment(&env);

    // Rebuild with the same view content but a primary variant — that
    // resolves to a different `ButtonStyle`, which should bump the
    // cache key.
    let _ = <Button<TextView> as View>::rebuild(
        &Button::text("A").primary(),
        &mut element,
        &mut build_ctx,
    );

    let after = element.content_environment(&env);
    assert!(
        !Arc::ptr_eq(&before, &after),
        "changing the resolved button style must invalidate the cached \
         Arc<Environment>; got the same Arc back"
    );
}

/// Layout under a different parent environment (different content
/// fingerprint) must miss the cache and allocate a fresh
/// `Arc<Environment>`.
#[test]
fn layout_under_different_parent_env_invalidates_cache() {
    let env_a = themed_environment();
    let env_b = slim_sizing_environment();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env_a);
    let transaction = Transaction::default();
    // layout-v2: each env gets its own `LayoutOwner` so the second pass
    // genuinely re-runs the button's `layout` under `env_b` rather than
    // returning the first owner's `(id, UNCONSTRAINED)` cache hit.
    let mut owner_a = LayoutOwner::new();
    let mut layout_ctx_a = LayoutCtx::for_test(&mut owner_a, &env_a, &transaction);
    let mut element = Button::text("Hi").build(&mut build_ctx);
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx_a);
    let in_a = element.content_environment(&env_a);

    let mut owner_b = LayoutOwner::new();
    let mut layout_ctx_b = LayoutCtx::for_test(&mut owner_b, &env_b, &transaction);
    let _ = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx_b);
    let in_b = element.content_environment(&env_b);

    assert!(
        !Arc::ptr_eq(&in_a, &in_b),
        "switching to an env with a different content fingerprint must \
         invalidate the cache; got the same Arc back"
    );
}
