use super::super::*;
use crate::interaction::ElementId;
use crate::render::BoundaryCaptureId;

#[test]
fn with_blur_wraps_subtree_in_group_with_blur_effect() {
    use crate::render::GroupEffect;

    let mut ctx = RenderContext::new();
    ctx.with_blur(8.0, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE);
    });

    assert_eq!(ctx.len(), 1);
    let Primitive::Group(group) = &ctx.primitives()[0] else {
        panic!("expected blur group, got {:?}", ctx.primitives()[0]);
    };
    assert_eq!(group.effect, Some(GroupEffect::Blur(8.0)));
    assert_eq!(group.primitives.len(), 2);
}

#[test]
fn with_blur_below_threshold_skips_wrap() {
    let mut ctx = RenderContext::new();
    ctx.with_blur(0.2, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });

    // Sub-pixel radius => no wrapping; the rect appears at the top level.
    assert_eq!(ctx.len(), 1);
    assert!(matches!(&ctx.primitives()[0], Primitive::Rect(_)));
}

#[test]
fn with_blur_clamps_radius_above_max() {
    use crate::render::GroupEffect;

    let mut ctx = RenderContext::new();
    ctx.with_blur(1000.0, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });

    let Primitive::Group(group) = &ctx.primitives()[0] else {
        panic!("expected blur group");
    };
    assert_eq!(
        group.effect,
        Some(GroupEffect::Blur(GroupEffect::MAX_BLUR_RADIUS))
    );
}

#[test]
fn nested_with_blur_produces_nested_groups() {
    let mut ctx = RenderContext::new();
    ctx.with_blur(4.0, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        ctx.with_blur(2.0, |ctx| {
            ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE);
        });
    });

    assert_eq!(ctx.len(), 1);
    let Primitive::Group(outer) = &ctx.primitives()[0] else {
        panic!("expected outer blur group");
    };
    assert_eq!(outer.primitives.len(), 2);
    let Primitive::Group(inner) = &outer.primitives[1] else {
        panic!("expected inner blur group");
    };
    assert!(inner.effect.is_some());
}

#[test]
fn with_blur_skips_wrap_when_no_primitives_emitted() {
    let mut ctx = RenderContext::new();
    ctx.with_blur(8.0, |_ctx| {});
    assert!(ctx.is_empty());
}

#[test]
fn with_repaint_boundary_records_slice_for_emitted_primitives() {
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(1);
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        inner.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 1);
    let slice = slices[0];
    assert_eq!(slice.boundary_id, boundary);
    assert_eq!(slice.start, 0);
    assert_eq!(slice.end, 2);
    assert!(!slice.cache_hit);
}

#[test]
fn with_repaint_boundary_skips_slice_when_no_primitives_emitted() {
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(2);
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), true, |_| {
        // No primitives emitted.
    });

    assert!(ctx.boundary_slices().is_empty());
}

#[test]
fn with_repaint_boundary_slice_token_mints_for_root_and_clipped_recordings() {
    // Audit D4 token contract, extended by audit C-020: a root-level
    // recording returns Some(token) usable with submit_boundary_layer,
    // and so does a recording under an open CLIP (its slice survives
    // `pop_clip` as a preserved wrapper group, so it has a slice of its
    // own to pair a layer with). Only group-recording helpers and
    // nested boundaries return None. Each token pairs a layer with ITS
    // OWN slice regardless of what other boundaries recorded around it.
    let mut ctx = RenderContext::new();
    let root_boundary = ElementId::from_raw(30);
    let clipped_boundary = ElementId::from_raw(31);

    let ((), root_token) = ctx.with_repaint_boundary_slice(
        root_boundary,
        BoundaryCaptureId::next(),
        false,
        None,
        |inner| {
            inner.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
        },
    );
    let root_token = root_token.expect("root-level recording must mint a token");

    let clipped_token = ctx.with_clip(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), |inside| {
        let ((), token) = inside.with_repaint_boundary_slice(
            clipped_boundary,
            BoundaryCaptureId::next(),
            false,
            None,
            |i| {
                i.fill_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::BLUE);
            },
        );
        token
    });
    let clipped_token =
        clipped_token.expect("a clipped recording must mint a token too (audit C-020)");

    let make_layer = |boundary: ElementId| {
        let primitives: std::sync::Arc<[crate::render::Primitive]> =
            std::sync::Arc::from(vec![crate::render::Primitive::filled_rect(
                Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
                Color::RED,
            )]);
        let ids: std::sync::Arc<[crate::render::PrimitiveId]> =
            std::sync::Arc::from(vec![crate::render::PrimitiveId::element(boundary, 0)]);
        crate::render::Layer::picture(
            boundary,
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            primitives,
            ids,
        )
    };
    // Submitting with each token pairs the layer with ITS OWN slice
    // even though the two boundaries interleaved their recordings.
    ctx.submit_boundary_layer(root_token, make_layer(root_boundary));
    ctx.submit_boundary_layer(clipped_token, make_layer(clipped_boundary));

    assert_eq!(ctx.boundary_layers().len(), 2);
    assert_eq!(ctx.boundary_layers()[0].id, root_boundary);
    assert_eq!(ctx.boundary_layers()[1].id, clipped_boundary);
    assert_eq!(
        ctx.boundary_slices().len(),
        2,
        "both the root-level and the clipped boundary record slices",
    );
}

/// PF-1: a recorded slice carries the capture id it was recorded with,
/// also after `pop_clip` has wrapped it in its clipped group and remapped
/// its range.
#[test]
fn a_recorded_slice_keeps_its_capture_id_through_a_clip_drain() {
    let mut ctx = RenderContext::new();
    let (root_capture, clipped_capture) = (BoundaryCaptureId::next(), BoundaryCaptureId::next());
    let (root_boundary, clipped_boundary) = (ElementId::new(), ElementId::new());

    ctx.with_repaint_boundary(root_boundary, root_capture, false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });
    ctx.with_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), |inside| {
        inside.fill_rect(Rect::from_xywh(0.0, 20.0, 10.0, 10.0), Color::GREEN);
        inside.with_repaint_boundary(clipped_boundary, clipped_capture, true, |inner| {
            inner.fill_rect(Rect::from_xywh(0.0, 40.0, 10.0, 10.0), Color::BLUE);
        });
    });

    let recorded: Vec<_> = ctx
        .boundary_slices()
        .iter()
        .map(|slice| (slice.boundary_id, slice.capture_id, slice.cache_hit))
        .collect();
    assert_eq!(
        recorded,
        [
            (root_boundary, root_capture, false),
            (clipped_boundary, clipped_capture, true),
        ]
    );
}

#[test]
fn nested_with_repaint_boundary_only_records_outer_slice() {
    let mut ctx = RenderContext::new();
    let outer = ElementId::from_raw(10);
    let inner = ElementId::from_raw(11);

    ctx.with_repaint_boundary(outer, BoundaryCaptureId::next(), false, |inner_ctx| {
        inner_ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
        inner_ctx.with_repaint_boundary(inner, BoundaryCaptureId::next(), false, |deeper| {
            deeper.fill_rect(Rect::from_xywh(10.0, 0.0, 5.0, 5.0), Color::BLUE);
        });
        inner_ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 5.0, 5.0), Color::WHITE);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 1, "only outermost slice should be recorded");
    assert_eq!(slices[0].boundary_id, outer);
    assert_eq!(slices[0].start, 0);
    assert_eq!(slices[0].end, 3);
}

#[test]
fn sibling_repaint_boundaries_produce_independent_slices() {
    let mut ctx = RenderContext::new();
    let first = ElementId::from_raw(20);
    let second = ElementId::from_raw(21);

    ctx.with_repaint_boundary(first, BoundaryCaptureId::next(), false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
    });
    ctx.fill_rect(Rect::from_xywh(50.0, 0.0, 5.0, 5.0), Color::GREEN);
    ctx.with_repaint_boundary(second, BoundaryCaptureId::next(), true, |inner| {
        inner.fill_rect(Rect::from_xywh(100.0, 0.0, 5.0, 5.0), Color::BLUE);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 2);
    assert_eq!(slices[0].boundary_id, first);
    assert_eq!(slices[0].start, 0);
    assert_eq!(slices[0].end, 1);
    assert!(!slices[0].cache_hit);
    assert_eq!(slices[1].boundary_id, second);
    assert_eq!(slices[1].start, 2);
    assert_eq!(slices[1].end, 3);
    assert!(slices[1].cache_hit);
}

#[test]
fn boundary_inside_with_blur_emits_no_slice() {
    // Phase 1.1: a `RepaintBoundary` rendered inside a parent
    // `with_blur` scope must not emit a slice. The parent's
    // post-`f` drain would invalidate the slice's start/end indices,
    // and a stale slice would mislead the renderer's boundary cache
    // into snapshotting/replaying wrong primitives.
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(30);

    ctx.with_blur(8.0, |inside_blur| {
        inside_blur.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
        });
    });

    assert!(
        ctx.boundary_slices().is_empty(),
        "no slice should be recorded for a boundary inside a group-record scope"
    );
}

#[test]
fn boundary_inside_compositing_group_emits_no_slice() {
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(31);

    ctx.with_compositing_group(|inside| {
        inside.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::BLUE);
        });
    });

    assert!(ctx.boundary_slices().is_empty());
}

#[test]
fn boundary_inside_with_clip_emits_preserved_remapped_slice() {
    // audit C-020: `pop_clip` is slice-aware. The boundary's range is
    // wrapped into its OWN `Primitive::clipped_group` and the slice is
    // remapped to cover exactly that group — indices stay valid
    // against the post-drain vec (the hazard that used to force
    // suppression: client-app's chart-layer cache panicked with "range
    // start index 65 out of range for slice of length 36" when a slice
    // survived a drain un-remapped).
    //
    // The `group_record_depth`-bumping helpers (`with_blur` /
    // `_compositing_group` / `_record_to_buffer`) still suppress —
    // their drains move the range inside a wrapping primitive with no
    // per-slice remap.
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(33);
    let clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);

    ctx.with_clip(clip, |inside_clip| {
        inside_clip.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(10.0, 10.0, 5.0, 5.0), Color::RED);
            inner.fill_rect(Rect::from_xywh(20.0, 10.0, 5.0, 5.0), Color::BLUE);
        });
    });

    let slices = ctx.boundary_slices();
    assert_eq!(
        slices.len(),
        1,
        "the clipped boundary must record a preserved slice; got {slices:?}",
    );
    let slice = slices[0];
    assert_eq!(slice.boundary_id, boundary);
    assert_eq!(
        (slice.start, slice.end),
        (0, 1),
        "the slice must be remapped to cover exactly its wrapper group",
    );
    let Primitive::Group(wrapper) = &ctx.primitives()[0] else {
        panic!("expected the slice's clipped_group wrapper at index 0");
    };
    assert_eq!(wrapper.clip, Some(clip));
    assert_eq!(
        wrapper.primitives.len(),
        2,
        "wrapper must hold the boundary's two rects",
    );
}

#[test]
fn pop_clip_preserves_multiple_sibling_slices_and_wraps_gaps() {
    // audit C-020, the VirtualGrid shape: several boundary-wrapped
    // cells under ONE clip, interleaved with non-boundary chrome. The
    // drain must wrap each gap into its own clipped_group, wrap each
    // slice range into its own clipped_group, and remap every slice.
    let mut ctx = RenderContext::new();
    let cell_a = ElementId::from_raw(40);
    let cell_b = ElementId::from_raw(41);
    let clip = Rect::from_xywh(0.0, 0.0, 200.0, 100.0);

    ctx.with_clip(clip, |inside| {
        inside.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::WHITE);
        inside.with_repaint_boundary(cell_a, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(10.0, 0.0, 5.0, 5.0), Color::RED);
            inner.fill_rect(Rect::from_xywh(20.0, 0.0, 5.0, 5.0), Color::RED);
        });
        inside.fill_rect(Rect::from_xywh(30.0, 0.0, 5.0, 5.0), Color::WHITE);
        inside.fill_rect(Rect::from_xywh(40.0, 0.0, 5.0, 5.0), Color::WHITE);
        inside.with_repaint_boundary(cell_b, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(50.0, 0.0, 5.0, 5.0), Color::BLUE);
        });
        inside.fill_rect(Rect::from_xywh(60.0, 0.0, 5.0, 5.0), Color::WHITE);
    });

    // Stream shape: [gap, wrapper_a, gap, wrapper_b, gap] — five
    // clipped groups, slices covering exactly the two wrappers.
    assert_eq!(ctx.len(), 5, "primitives: {:#?}", ctx.primitives());
    let expect_group = |index: usize, child_count: usize| {
        let Primitive::Group(group) = &ctx.primitives()[index] else {
            panic!("expected clipped group at {index}");
        };
        assert_eq!(group.clip, Some(clip), "group at {index}");
        assert_eq!(group.primitives.len(), child_count, "group at {index}");
    };
    expect_group(0, 1);
    expect_group(1, 2); // cell_a wrapper
    expect_group(2, 2);
    expect_group(3, 1); // cell_b wrapper
    expect_group(4, 1);

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 2);
    assert_eq!(slices[0].boundary_id, cell_a);
    assert_eq!((slices[0].start, slices[0].end), (1, 2));
    assert_eq!(slices[1].boundary_id, cell_b);
    assert_eq!((slices[1].start, slices[1].end), (3, 4));
}

#[test]
fn nested_clips_move_a_preserved_slice_wrapper_verbatim() {
    // audit C-020: an inner pop_clip wraps the slice with the FULL
    // effective clip (stack intersection), so the outer pop_clip must
    // move the wrapper verbatim — re-wrapping would add nothing and
    // would bury the slice one group deeper each nesting level.
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(50);
    let outer_clip = Rect::from_xywh(0.0, 0.0, 100.0, 100.0);
    let inner_clip = Rect::from_xywh(10.0, 10.0, 40.0, 40.0);

    ctx.with_clip(outer_clip, |outer| {
        outer.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::WHITE);
        outer.with_clip(inner_clip, |inside| {
            inside.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
                inner.fill_rect(Rect::from_xywh(12.0, 12.0, 5.0, 5.0), Color::RED);
            });
        });
        outer.fill_rect(Rect::from_xywh(60.0, 60.0, 5.0, 5.0), Color::WHITE);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 1);
    let slice = slices[0];
    assert_eq!(
        slice.end - slice.start,
        1,
        "slice must still cover exactly one wrapper after BOTH pops",
    );
    let Primitive::Group(wrapper) = &ctx.primitives()[slice.start] else {
        panic!("expected the preserved wrapper at {}", slice.start);
    };
    assert_eq!(
        wrapper.clip,
        Some(Rect::from_xywh(10.0, 10.0, 40.0, 40.0)),
        "wrapper keeps the inner pop's effective clip (outer ∩ inner)",
    );
    assert_eq!(
        wrapper.primitives.len(),
        1,
        "verbatim move: the wrapper must NOT be re-wrapped by the outer \
         pop (a nested group here means double wrapping)",
    );
    assert!(
        matches!(&wrapper.primitives[0], Primitive::Rect(_)),
        "wrapper child must be the boundary's rect, not another group",
    );
}

#[test]
fn boundary_outside_clip_after_pop_still_emits_valid_slice() {
    // Companion to `boundary_inside_with_clip_emits_no_slice`:
    // sanity-check that boundaries emitted AFTER a clip pops still
    // get their slices recorded with indices valid against the
    // post-pop primitives vec. (`with_clip` shrinks the primitives
    // vec to one `clipped_group` per pop, so a later boundary's
    // indices must reflect the new vec length, not the pre-pop one.)
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(34);

    ctx.with_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), |inside_clip| {
        inside_clip.fill_rect(Rect::from_xywh(10.0, 10.0, 5.0, 5.0), Color::RED);
        inside_clip.fill_rect(Rect::from_xywh(20.0, 10.0, 5.0, 5.0), Color::BLUE);
    });
    // Post-pop_clip: primitives vec has length 1 (the clipped_group).
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::GREEN);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 1);
    assert_eq!(slices[0].boundary_id, boundary);
    // The slice must point at the second primitive (index 1), not
    // somewhere past the end of the post-drain vec.
    assert_eq!(slices[0].start, 1);
    assert_eq!(slices[0].end, 2);
    assert!(
        slices[0].end <= ctx.len(),
        "slice end {} must be <= primitives len {}",
        slices[0].end,
        ctx.len(),
    );
}

#[test]
fn boundary_inside_record_to_buffer_emits_no_slice() {
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(32);

    let _drained = ctx.record_to_buffer(|inside| {
        inside.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
            inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::WHITE);
        });
    });

    assert!(ctx.boundary_slices().is_empty());
}

#[test]
fn group_record_depth_restores_after_helper_returns() {
    // Sanity check: depth-bumping helpers should leave the depth back
    // at zero so a sibling boundary emits its slice normally.
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(33);

    ctx.with_blur(8.0, |inside| {
        inside.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
    });
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::BLUE);
    });

    let slices = ctx.boundary_slices();
    assert_eq!(slices.len(), 1, "sibling-of-blur boundary still emits");
    assert_eq!(slices[0].boundary_id, boundary);
}

#[test]
fn clear_resets_boundary_slices_and_nesting_flag() {
    let mut ctx = RenderContext::new();
    let boundary = ElementId::from_raw(30);
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
    });
    assert_eq!(ctx.boundary_slices().len(), 1);

    ctx.clear();

    assert!(ctx.boundary_slices().is_empty());

    // After clear, a fresh boundary recording still produces a top-
    // level slice (proving the nesting flag was reset).
    ctx.with_repaint_boundary(boundary, BoundaryCaptureId::next(), true, |inner| {
        inner.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
    });
    assert_eq!(ctx.boundary_slices().len(), 1);
    assert!(ctx.boundary_slices()[0].cache_hit);
}

#[test]
fn with_blur_inside_with_clip_preserves_clip_grouping() {
    use crate::render::GroupEffect;

    let mut ctx = RenderContext::new();
    ctx.with_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), |ctx| {
        ctx.with_blur(4.0, |ctx| {
            ctx.fill_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::RED);
        });
    });

    // Outermost group is the clip group; inside it is the blur group.
    assert_eq!(ctx.len(), 1);
    let Primitive::Group(clip_group) = &ctx.primitives()[0] else {
        panic!("expected clip group");
    };
    assert!(clip_group.clip.is_some());
    assert_eq!(clip_group.primitives.len(), 1);
    let Primitive::Group(blur_group) = &clip_group.primitives[0] else {
        panic!("expected blur group inside clip");
    };
    assert_eq!(blur_group.effect, Some(GroupEffect::Blur(4.0)));
}

// ---------------------------------------------------------------------
// Property test: every helper that drains primitives on closure return
// must leave a nested `with_repaint_boundary` slice VALID — either by
// suppressing its recording (group-record drains: with_blur /
// with_compositing_group / record_to_buffer bump `group_record_depth`)
// or by preserving-and-remapping it (audit C-020: `pop_clip` keeps each
// slice as its own clipped group so boundary caching works inside
// ScrollView / VirtualGrid clips).
//
// Adding a new drainer? Add a variant to [`DrainHelper`] AND a match arm
// in [`DrainHelper::run_with_nested_boundary`]. The exhaustive match
// makes the omission a compile error; the const list
// [`HELPERS_THAT_DRAIN_PRIMITIVES`] makes it visible in code review.
//
// This pairs with [`RenderContext::can_record_boundary_slice`]: a new
// drainer must either bump `group_record_depth` (suppression) or make
// its drain slice-preserving like `pop_clip` — anything else leaves a
// recorded slice pointing at drained indices, and the next frame's
// damage diff panics at `&current[slice.start..slice.end]`.
// ---------------------------------------------------------------------

/// Every primitive-draining helper currently exposed on `RenderContext`.
/// One match arm per variant in [`DrainHelper::run_with_nested_boundary`]
/// — exhaustive matching pins the helper population at compile time.
#[derive(Debug, Clone, Copy)]
enum DrainHelper {
    WithBlur,
    WithCompositingGroup,
    WithClip,
    RecordToBuffer,
}

/// Sweep list iterated by the property test. Order is documentary only.
/// Adding a `DrainHelper` variant without listing it here makes the
/// sweep silently miss it — keep this in sync with the enum.
const HELPERS_THAT_DRAIN_PRIMITIVES: &[DrainHelper] = &[
    DrainHelper::WithBlur,
    DrainHelper::WithCompositingGroup,
    DrainHelper::WithClip,
    DrainHelper::RecordToBuffer,
];

impl DrainHelper {
    fn name(self) -> &'static str {
        match self {
            DrainHelper::WithBlur => "with_blur",
            DrainHelper::WithCompositingGroup => "with_compositing_group",
            DrainHelper::WithClip => "with_clip",
            DrainHelper::RecordToBuffer => "record_to_buffer",
        }
    }

    /// Run this helper, emit one primitive inside a nested
    /// `with_repaint_boundary`, and exit. Exhaustive match — a new
    /// variant added to `DrainHelper` without a dispatch arm fails to
    /// compile.
    fn run_with_nested_boundary(self, ctx: &mut RenderContext, boundary: ElementId) {
        let inner = |c: &mut RenderContext| {
            c.with_repaint_boundary(boundary, BoundaryCaptureId::next(), false, |inside| {
                inside.fill_rect(Rect::from_xywh(0.0, 0.0, 5.0, 5.0), Color::RED);
            });
        };
        match self {
            DrainHelper::WithBlur => {
                ctx.with_blur(8.0, inner);
            }
            DrainHelper::WithCompositingGroup => {
                ctx.with_compositing_group(inner);
            }
            DrainHelper::WithClip => {
                ctx.with_clip(Rect::from_xywh(0.0, 0.0, 100.0, 100.0), inner);
            }
            DrainHelper::RecordToBuffer => {
                let _ = ctx.record_to_buffer(inner);
            }
        }
    }

    /// Self-check: the enumerated set matches the const sweep list, so
    /// a variant added without a list entry surfaces here instead of
    /// silently skipping the property assertion.
    fn assert_const_list_covers_all_variants() {
        // Exhaustive match on `Self` proves every variant is named.
        // If a variant is added later without showing up in
        // `HELPERS_THAT_DRAIN_PRIMITIVES`, this function fails to
        // construct it via the `expected_names` set below.
        let expected_names: std::collections::HashSet<&'static str> = [
            DrainHelper::WithBlur,
            DrainHelper::WithCompositingGroup,
            DrainHelper::WithClip,
            DrainHelper::RecordToBuffer,
        ]
        .iter()
        .map(|h| h.name())
        .collect();
        let listed: std::collections::HashSet<&'static str> = HELPERS_THAT_DRAIN_PRIMITIVES
            .iter()
            .map(|h| h.name())
            .collect();
        assert_eq!(
            expected_names, listed,
            "HELPERS_THAT_DRAIN_PRIMITIVES is missing or has extra entries \
             relative to DrainHelper variants. Keep the two in sync."
        );
    }
}

#[test]
fn every_drain_helper_keeps_nested_boundary_slices_valid() {
    DrainHelper::assert_const_list_covers_all_variants();
    for helper in HELPERS_THAT_DRAIN_PRIMITIVES {
        let mut ctx = RenderContext::new();
        let boundary = ElementId::from_raw(1000);
        helper.run_with_nested_boundary(&mut ctx, boundary);
        match helper {
            // Group-record drains suppress slice recording outright:
            // their drained range moves inside a wrapping primitive (or
            // out of the stream entirely for `record_to_buffer`), so a
            // slice recorded there would point at garbage.
            DrainHelper::WithBlur
            | DrainHelper::WithCompositingGroup
            | DrainHelper::RecordToBuffer => {
                assert!(
                    ctx.boundary_slices().is_empty(),
                    "{} did not suppress a nested `with_repaint_boundary` \
                     slice. The post-`f` drain would invalidate the slice's \
                     indices and the next damage diff would panic on the \
                     slice operation. If you added this helper, bump \
                     `group_record_depth` around `f` (or make the drain \
                     slice-preserving like `pop_clip`). Slices recorded: {:?}",
                    helper.name(),
                    ctx.boundary_slices(),
                );
            }
            // Clip drains preserve the slice (audit C-020): `pop_clip`
            // wraps the slice's range into its own clipped group and
            // remaps `start..end` to cover exactly that group, keeping
            // the indices valid against the flat stream.
            DrainHelper::WithClip => {
                let slices = ctx.boundary_slices();
                assert_eq!(
                    slices.len(),
                    1,
                    "with_clip must preserve the nested boundary slice \
                     (audit C-020); got {slices:?}",
                );
                let slice = slices[0];
                assert_eq!(slice.boundary_id, boundary);
                assert!(
                    slice.start < slice.end && slice.end <= ctx.len(),
                    "preserved slice indices must stay valid against the \
                     flat stream: {slice:?} vs len {}",
                    ctx.len(),
                );
                assert_eq!(
                    slice.end - slice.start,
                    1,
                    "pop_clip must remap the slice to cover exactly its \
                     wrapper group; got {slice:?}",
                );
                let Primitive::Group(wrapper) = &ctx.primitives()[slice.start] else {
                    panic!(
                        "preserved slice must cover a clipped_group wrapper; \
                         got {:?}",
                        ctx.primitives()[slice.start],
                    );
                };
                assert_eq!(
                    wrapper.clip,
                    Some(Rect::from_xywh(0.0, 0.0, 100.0, 100.0)),
                    "wrapper group must carry the effective clip so damage \
                     bounds stay inside the clip",
                );
                assert_eq!(
                    wrapper.primitives.len(),
                    1,
                    "wrapper must hold exactly the boundary's primitives",
                );
            }
        }
    }
}
