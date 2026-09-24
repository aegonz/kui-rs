use super::super::*;

#[test]
fn test_render_context_clip() {
    let mut ctx = RenderContext::new();

    // No clip initially
    assert!(ctx.current_clip().is_none());

    // Push a clip
    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
    assert!(ctx.current_clip().is_some());

    // Pop the clip
    ctx.pop_clip();
    assert!(ctx.current_clip().is_none());
}

#[test]
fn clip_stack_updates_property_tree_refs() {
    use crate::render::PropertyNodeRefs;

    let mut ctx = RenderContext::new();
    let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

    ctx.push_clip(clip);
    let refs = ctx.current_property_refs();

    assert_ne!(refs.clip, PropertyNodeRefs::ROOT.clip);
    assert_eq!(ctx.property_trees().clip_world(refs.clip), Some(clip));

    ctx.pop_clip();
    assert_eq!(ctx.current_property_refs(), PropertyNodeRefs::ROOT);
}

#[test]
fn test_render_context_clip_intersection() {
    let mut ctx = RenderContext::new();

    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0));
    ctx.push_clip(Rect::from_xywh(50.0, 50.0, 100.0, 100.0));

    let clip = ctx.current_clip().unwrap();
    assert_eq!(clip.left(), 50.0);
    assert_eq!(clip.top(), 50.0);
    assert_eq!(clip.right(), 100.0);
    assert_eq!(clip.bottom(), 100.0);
}

#[test]
fn test_render_context_clip_no_intersection() {
    let mut ctx = RenderContext::new();

    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));
    ctx.push_clip(Rect::from_xywh(100.0, 100.0, 50.0, 50.0));

    // Non-intersecting clips result in zero rect
    let clip = ctx.current_clip().unwrap();
    assert_eq!(clip, Rect::ZERO);
}

#[test]
fn test_render_context_with_clip() {
    let mut ctx = RenderContext::new();
    let clip_rect = Rect::from_xywh(10.0, 10.0, 80.0, 80.0);

    ctx.with_clip(clip_rect, |ctx| {
        assert_eq!(ctx.current_clip(), Some(clip_rect));
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);
    });

    assert!(ctx.current_clip().is_none());
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_clip_culls_outside() {
    let mut ctx = RenderContext::new();
    ctx.push_clip(Rect::from_xywh(0.0, 0.0, 50.0, 50.0));

    // Draw outside the clip - should be culled
    ctx.fill_rect(Rect::from_xywh(100.0, 100.0, 20.0, 20.0), Color::RED);
    assert!(ctx.is_empty());
}

// === Clip Grouping Tests ===

#[test]
fn test_clip_groups_batches_primitives() {
    let mut ctx = RenderContext::new();
    let clip = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);

    ctx.push_clip(clip);
    ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 30.0, 30.0), Color::RED);
    ctx.fill_rect(Rect::from_xywh(50.0, 50.0, 30.0, 30.0), Color::BLUE);
    ctx.pop_clip();

    // Should produce one Group with two Rect children, not two individual groups
    assert_eq!(ctx.len(), 1);
    if let Primitive::Group(g) = &ctx.primitives()[0] {
        assert!(g.clip.is_some());
        assert_eq!(g.len(), 2);
    } else {
        panic!("Expected Group primitive");
    }
}

#[test]
fn test_clip_groups_nested_clips() {
    let mut ctx = RenderContext::new();
    let outer = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    let inner = Rect::from_xywh(50.0, 50.0, 100.0, 100.0);

    ctx.push_clip(outer);
    ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 30.0, 30.0), Color::RED);

    ctx.push_clip(inner);
    ctx.fill_rect(Rect::from_xywh(60.0, 60.0, 20.0, 20.0), Color::GREEN);
    ctx.pop_clip();

    ctx.fill_rect(Rect::from_xywh(10.0, 150.0, 30.0, 30.0), Color::BLUE);
    ctx.pop_clip();

    // Outer group: [Rect(red), Group(inner with green), Rect(blue)]
    assert_eq!(ctx.len(), 1);
    if let Primitive::Group(outer_g) = &ctx.primitives()[0] {
        assert!(outer_g.clip.is_some());
        assert_eq!(outer_g.len(), 3);
        // Inner group should be the second child
        if let Primitive::Group(inner_g) = &outer_g.primitives[1] {
            assert!(inner_g.clip.is_some());
            assert_eq!(inner_g.len(), 1);
        } else {
            panic!("Expected inner Group");
        }
    } else {
        panic!("Expected outer Group");
    }
}

#[test]
fn test_clip_groups_empty_clip_region() {
    let mut ctx = RenderContext::new();
    let clip = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);

    ctx.push_clip(clip);
    // Add nothing
    ctx.pop_clip();

    // No group should be created for empty clip region
    assert!(ctx.is_empty());
}

#[test]
fn test_clip_groups_preserves_unclipped_primitives() {
    let mut ctx = RenderContext::new();

    // Unclipped rect
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED);

    // Clipped region
    let clip = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    ctx.push_clip(clip);
    ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 30.0, 30.0), Color::BLUE);
    ctx.pop_clip();

    // Should have: [Rect(unclipped), Group(clipped)]
    assert_eq!(ctx.len(), 2);
    assert!(matches!(&ctx.primitives()[0], Primitive::Rect(_)));
    assert!(matches!(&ctx.primitives()[1], Primitive::Group(_)));
}

// === Allocation regression for `pop_clip` ===

/// Steady-state regression guard for [`RenderContext::pop_clip`].
///
/// `pop_clip` previously drained its captured range into a freshly
/// allocated `Vec<Primitive>` on every call (~277 allocs/30 frames in the
/// dhat-heap baseline for `chart_replay_spy_baseline`). The pool added in
/// the matching commit lets steady-state frames reuse the same scratch
/// buffer across calls, so the same `Vec` storage shows up frame after
/// frame.
///
/// The test pushes a clip + 50 primitives, pops it, captures the
/// wrapping `GroupPrimitive`'s children pointer, clears the context, and
/// repeats — asserting the second cycle's children buffer reuses the
/// first cycle's allocation (same `Vec::as_ptr()`). A regression that
/// reintroduces the per-call allocation will fail this immediately: each
/// fresh drain produces a Vec with a different backing pointer.
///
/// The supplementary `AllocSnapshot` check encodes the per-frame budget
/// as a hard upper bound (≤ 1 alloc for 100 consecutive `pop_clip`
/// cycles). Live guard (audit E7): the lib-test counting allocator +
/// thread-local delta enforce it on every `cargo test` run.
#[test]
fn pop_clip_reuses_pooled_scratch_vec_across_frames() {
    use crate::alloc_counter::AllocSnapshot;

    const PRIMITIVES_PER_CLIP: usize = 50;
    let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    let rect = Rect::from_xywh(0.0, 0.0, 1.0, 1.0);

    let mut ctx = RenderContext::new();

    // First cycle: warms the pool. The drain into the scratch Vec is the
    // single alloc we expect to pay across the whole lifetime (after the
    // pool reclaims the Vec on clear, future cycles reuse the buffer).
    ctx.push_clip(clip);
    for _ in 0..PRIMITIVES_PER_CLIP {
        ctx.fill_rect(rect, Color::RED);
    }
    ctx.pop_clip();
    let first_ptr = match &ctx.primitives()[0] {
        Primitive::Group(group) => group.primitives.as_ptr(),
        other => panic!("expected Primitive::Group, got {other:?}"),
    };
    ctx.clear();

    // Steady state: 100 consecutive pop_clips. With pool reuse the
    // children buffer pointer matches the first cycle on every iteration
    // and the allocation delta stays at zero. Without the pool, each
    // pop_clip drains into a fresh Vec — the pointers wander and the
    // counting allocator records ≥ 100 allocs.
    let before = AllocSnapshot::current_thread();
    for _ in 0..100 {
        ctx.push_clip(clip);
        for _ in 0..PRIMITIVES_PER_CLIP {
            ctx.fill_rect(rect, Color::RED);
        }
        ctx.pop_clip();
        let ptr = match &ctx.primitives()[0] {
            Primitive::Group(group) => group.primitives.as_ptr(),
            other => panic!("expected Primitive::Group, got {other:?}"),
        };
        assert_eq!(
            ptr, first_ptr,
            "pop_clip must reuse the pooled scratch Vec (same backing ptr) \
             across frames; regression: fresh Vec per call"
        );
        ctx.clear();
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    // Hard cap: 100 pop_clip cycles must produce no allocations once the
    // pool is warm. Under the counting allocator a regression that
    // restores the per-call drain-collect trips this immediately.
    assert!(
        delta.allocs <= 1,
        "expected ≤ 1 alloc across 100 warm pop_clip cycles (the pool is \
         warm by cycle 2); got {} alloc(s). Steady-state pop_clip must be \
         zero-alloc.",
        delta.allocs,
    );
}
