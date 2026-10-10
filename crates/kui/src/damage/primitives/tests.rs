use super::*;
use crate::graphic::{GraphicDocument, GraphicIntent};
use crate::image::ImageDocument;
use crate::interaction::ElementId;
use crate::layout::{CornerRadii, Point};
use crate::render::{
    BackdropBlurPrimitive, BoundarySlice, GroupPrimitive, ImagePrimitive, LinePrimitive,
    PathCommand, PathPrimitive, PrimitiveId, PrimitiveScope, RecordedPrimitives, RectPrimitive,
    ShadowPrimitive, StaticGraphicPrimitive,
};
use crate::style::{Color, Shadow, Stroke};

#[test]
fn initial_primitives_mark_full_damage() {
    let mut tracker = PrimitiveDamageTracker::new();
    let damage = tracker.diff(
        &[Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )],
        Size::new(100.0, 80.0),
    );

    assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 100.0, 80.0)));
    assert!(
        damage
            .full_reasons()
            .contains(FullDamageReason::InitialFrame)
    );
}

#[test]
fn empty_initial_primitive_list_is_clean_and_addition_stays_sparse() {
    let mut tracker = PrimitiveDamageTracker::new();

    assert!(tracker.diff(&[], Size::new(100.0, 80.0)).is_empty());

    let damage = tracker.diff(
        &[Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 10.0, 10.0),
            Color::RED,
        )],
        Size::new(100.0, 80.0),
    );
    assert_eq!(damage.rects(), &[Rect::from_xywh(0.0, 0.0, 10.0, 10.0)]);
    assert!(!damage.is_full_damage());
}

#[test]
fn changed_bounded_primitive_marks_old_and_new_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(100.0, 80.0);
    let _ = tracker.diff(
        &[Primitive::filled_rect(
            Rect::from_xywh(10.0, 10.0, 10.0, 10.0),
            Color::RED,
        )],
        viewport,
    );

    let damage = tracker.diff(
        &[Primitive::filled_rect(
            Rect::from_xywh(15.0, 10.0, 10.0, 10.0),
            Color::GREEN,
        )],
        viewport,
    );

    assert_eq!(damage.rect(), Some(Rect::from_xywh(10.0, 10.0, 15.0, 10.0)));
    assert!(!damage.is_full_damage());
}

#[test]
fn changed_text_without_measurer_falls_back_to_full_damage() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(100.0, 80.0);
    let _ = tracker.diff(
        &[Primitive::text(
            "old",
            Point::ZERO,
            crate::style::TextStyle::default(),
        )],
        viewport,
    );

    let damage = tracker.diff(
        &[Primitive::text(
            "new",
            Point::ZERO,
            crate::style::TextStyle::default(),
        )],
        viewport,
    );

    assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 100.0, 80.0)));
    assert!(
        damage
            .full_reasons()
            .contains(FullDamageReason::TextChanged)
    );
}

#[test]
fn changed_text_with_measurer_marks_measured_old_and_new_bounds() {
    let measurer = crate::text::TextMeasurer::new();
    let mut tracker = PrimitiveDamageTracker::with_text_measurer(measurer.clone());
    let viewport = Size::new(240.0, 120.0);
    let style = crate::style::TextStyle::default()
        .font_size(12.0)
        .line_height(1.0);
    let first_text =
        crate::render::TextPrimitive::new("old", Point::new(40.0, 30.0)).style(style.clone());
    let second_text =
        crate::render::TextPrimitive::new("updated", Point::new(44.0, 30.0)).style(style.clone());

    let _ = tracker.diff(&[Primitive::Text(first_text.clone())], viewport);
    let damage = tracker.diff(&[Primitive::Text(second_text.clone())], viewport);

    let first_bounds = first_text
        .visual_bounds_for_size(measurer.measure("old", &style, None))
        .outset(EdgeInsets::all(text_damage_outset(&first_text)));
    let second_bounds = second_text
        .visual_bounds_for_size(measurer.measure("updated", &style, None))
        .outset(EdgeInsets::all(text_damage_outset(&second_text)));
    assert_eq!(damage.rect(), Some(first_bounds.union(&second_bounds)));
    assert!(!damage.is_full_damage());
}

#[test]
fn stroke_damage_expands_past_shape_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(100.0, 80.0);
    let first = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(20.0, 20.0, 20.0, 10.0))
            .stroke(Stroke::new(Color::RED, 6.0)),
    );
    let second = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(24.0, 20.0, 20.0, 10.0))
            .stroke(Stroke::new(Color::GREEN, 6.0)),
    );

    let _ = tracker.diff(&[first], viewport);
    let damage = tracker.diff(&[second], viewport);

    assert_eq!(damage.rect(), Some(Rect::from_xywh(17.0, 17.0, 30.0, 16.0)));
}

#[test]
fn rounded_rect_damage_expands_for_sdf_antialiasing() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(100.0, 80.0);
    let first = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(20.0, 20.0, 10.0, 10.0))
            .fill(Color::RED)
            .corner_radii(CornerRadii::all(4.0)),
    );
    let second = Primitive::Rect(
        RectPrimitive::new(Rect::from_xywh(22.0, 20.0, 10.0, 10.0))
            .fill(Color::GREEN)
            .corner_radii(CornerRadii::all(4.0)),
    );

    let _ = tracker.diff(&[first], viewport);
    let damage = tracker.diff(&[second], viewport);

    assert_eq!(damage.rect(), Some(Rect::from_xywh(19.0, 19.0, 14.0, 12.0)));
}

#[test]
fn shadow_damage_uses_visual_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(160.0, 120.0);
    let shadow_a = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(30.0, 30.0, 20.0, 20.0),
        CornerRadii::ZERO,
        Shadow::new(4.0, 6.0, 8.0, Color::rgba(0, 0, 0, 128)),
    ));
    let shadow_b = Primitive::Shadow(ShadowPrimitive::new(
        Rect::from_xywh(34.0, 30.0, 20.0, 20.0),
        CornerRadii::ZERO,
        Shadow::new(4.0, 6.0, 8.0, Color::rgba(0, 0, 0, 160)),
    ));

    let _ = tracker.diff(&[shadow_a], viewport);
    let damage = tracker.diff(&[shadow_b], viewport);

    assert_eq!(damage.rect(), Some(Rect::from_xywh(25.0, 27.0, 42.0, 38.0)));
}

#[test]
fn static_graphic_damage_uses_layout_bounds_with_sampling_padding() {
    let document = std::sync::Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="44" height="44" viewBox="0 0 44 44">
                <path d="M0 0H44V44H0Z" fill="#fff"/>
            </svg>"##,
            GraphicIntent::Logo,
        )
        .unwrap(),
    );
    let primitive = Primitive::StaticGraphic(StaticGraphicPrimitive::new(
        document,
        Rect::from_xywh(20.0, 30.0, 16.0, 16.0),
    ));

    assert!(primitive_requires_order_damage(&primitive));
    assert_eq!(
        primitive_damage_bounds(&primitive, None),
        PrimitiveDamageBounds::Bounds(Rect::from_xywh(19.0, 29.0, 18.0, 18.0))
    );
}

#[test]
fn backdrop_blur_dependency_expands_damage_to_full_sample_bounds() {
    // BackdropBlur reads from the retained framebuffer
    // (`copy_texture_to_texture` over the full padded source rect). When
    // any pixel inside `sample_bounds = blur.bounds.outset(blur.radius)`
    // is dirty, the entire sample region must be re-rendered this frame
    // — otherwise the source copy mixes fresh chart pixels with stale
    // pixels from the previous frame's blur output, and re-blurring that
    // mix amplifies the leaked output (visible as a wedge that grows
    // darker the longer the cursor moves nearby).
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 160.0);
    let background_a = Primitive::filled_rect(Rect::from_xywh(12.0, 12.0, 8.0, 8.0), Color::RED);
    let background_b = Primitive::filled_rect(Rect::from_xywh(12.0, 12.0, 8.0, 8.0), Color::GREEN);
    let blur = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(20.0, 20.0, 30.0, 30.0),
        CornerRadii::ZERO,
        12.0,
    ));

    let _ = tracker.diff(&[background_a, blur.clone()], viewport);
    let damage = tracker.diff(&[background_b, blur], viewport);

    // sample_bounds = blur.bounds (20,20 → 50,50) outset by blur.radius = 12
    // → (8,8 → 62,62). The expansion now marks the entire sample_bounds
    // (rather than just `output_bounds = blur.bounds + AA outset` as
    // before), so the union of (12,12, 8x8) and (8,8, 54x54) collapses
    // to a single rect equal to sample_bounds.
    assert_eq!(damage.rect(), Some(Rect::from_xywh(8.0, 8.0, 54.0, 54.0)));
}

#[test]
fn backdrop_blur_dependency_does_not_expand_when_damage_misses_sample_bounds() {
    // Sanity: damage entirely outside the blur's sample region must not
    // pull the blur into the redraw. Otherwise every unrelated dirty
    // pixel anywhere in the viewport would force the blur composite to
    // run.
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(400.0, 400.0);
    let background_a = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0), Color::RED);
    let background_b = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0), Color::GREEN);
    let blur = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(200.0, 200.0, 30.0, 30.0),
        CornerRadii::ZERO,
        12.0,
    ));

    let _ = tracker.diff(&[background_a, blur.clone()], viewport);
    let damage = tracker.diff(&[background_b, blur], viewport);

    assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 8.0, 8.0)));
}

#[test]
fn effect_expansion_no_op_is_allocation_free_at_steady_state() {
    // Audit I3: the fixpoint used to clone every damage rect into a
    // fresh Vec per iteration and collect the effect dependencies into
    // another fresh Vec per call. On the common no-expansion case
    // (damage misses every effect's sample bounds — most frames of an
    // idle dashboard with a parked blur panel) the warmed call must not
    // allocate at all: dependencies and the damage snapshot both land
    // in tracker-owned scratch buffers.
    let viewport = Size::new(400.0, 400.0);
    let background = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0), Color::RED);
    let blur = Primitive::BackdropBlur(BackdropBlurPrimitive::new(
        Rect::from_xywh(200.0, 200.0, 30.0, 30.0),
        CornerRadii::ZERO,
        12.0,
    ));
    let previous = [background.clone(), blur.clone()];
    let current = [background, blur];

    let mut scratch = EffectExpansionScratch::default();
    let mut damage = DamageRegion::new();
    damage.mark_rect(Rect::from_xywh(0.0, 0.0, 8.0, 8.0));

    // Warm the scratch buffers (first call may size them).
    expand_effect_dependencies(
        &mut damage,
        previous.iter(),
        current.iter(),
        viewport,
        None,
        &mut scratch,
    );
    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(0.0, 0.0, 8.0, 8.0)),
        "damage far from the sample bounds must not expand"
    );

    let before = crate::alloc_counter::AllocSnapshot::current_thread();
    expand_effect_dependencies(
        &mut damage,
        previous.iter(),
        current.iter(),
        viewport,
        None,
        &mut scratch,
    );
    let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);
    assert_eq!(
        delta.allocs, 0,
        "the no-expansion fixpoint must reuse scratch buffers; got {} allocations",
        delta.allocs
    );
    assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 8.0, 8.0)));
}

#[test]
fn clipped_group_damage_intersects_clip_before_effect_outset() {
    let primitive = Primitive::Group(
        GroupPrimitive::with_primitives(vec![Primitive::filled_rect(
            Rect::from_xywh(0.0, 0.0, 40.0, 40.0),
            Color::RED,
        )])
        .clip(Rect::from_xywh(10.0, 10.0, 10.0, 10.0))
        .effect(GroupEffect::Blur(4.0)),
    );

    assert_eq!(
        primitive_damage_bounds(&primitive, None),
        PrimitiveDamageBounds::Bounds(Rect::from_xywh(6.0, 6.0, 18.0, 18.0))
    );
}

#[test]
fn inserted_recorded_primitive_marks_only_new_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let first = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 10.0, 10.0), Color::GREEN),
    ];
    let first_ids = vec![PrimitiveId::root(1), PrimitiveId::root(2)];
    let second = vec![
        first[0].clone(),
        Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE),
        first[1].clone(),
    ];
    let second_ids = vec![
        PrimitiveId::root(1),
        PrimitiveId::root(9),
        PrimitiveId::root(2),
    ];

    let _ =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&first, &first_ids), viewport);
    let damage =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&second, &second_ids), viewport);

    assert_eq!(damage.rects(), &[Rect::from_xywh(20.0, 0.0, 10.0, 10.0)]);
    assert!(!damage.is_full_damage());
}

#[test]
fn removed_recorded_primitive_marks_old_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let first = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::BLUE),
        Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 10.0, 10.0), Color::GREEN),
    ];
    let first_ids = vec![
        PrimitiveId::root(1),
        PrimitiveId::root(9),
        PrimitiveId::root(2),
    ];
    let second = vec![first[0].clone(), first[2].clone()];
    let second_ids = vec![PrimitiveId::root(1), PrimitiveId::root(2)];

    let _ =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&first, &first_ids), viewport);
    let damage =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&second, &second_ids), viewport);

    assert_eq!(damage.rects(), &[Rect::from_xywh(20.0, 0.0, 10.0, 10.0)]);
    assert!(!damage.is_full_damage());
}

#[test]
fn disjoint_reorder_does_not_mark_damage() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let first = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(40.0, 0.0, 10.0, 10.0), Color::GREEN),
    ];
    let first_ids = vec![PrimitiveId::root(1), PrimitiveId::root(2)];
    let second = vec![first[1].clone(), first[0].clone()];
    let second_ids = vec![PrimitiveId::root(2), PrimitiveId::root(1)];

    let _ =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&first, &first_ids), viewport);
    let damage =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&second, &second_ids), viewport);

    assert!(damage.is_empty());
}

#[test]
fn overlapping_reorder_marks_affected_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let first = vec![
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 30.0, 30.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(20.0, 0.0, 30.0, 30.0), Color::GREEN),
    ];
    let first_ids = vec![PrimitiveId::root(1), PrimitiveId::root(2)];
    let second = vec![first[1].clone(), first[0].clone()];
    let second_ids = vec![PrimitiveId::root(2), PrimitiveId::root(1)];

    let _ =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&first, &first_ids), viewport);
    let damage =
        tracker.diff_recorded_and_replace(RecordedPrimitives::new(&second, &second_ids), viewport);

    assert_eq!(damage.rect(), Some(Rect::from_xywh(0.0, 0.0, 50.0, 30.0)));
    assert!(!damage.is_full_damage());
}

fn boundary_slice(
    boundary_id: ElementId,
    start: usize,
    end: usize,
    cache_hit: bool,
) -> BoundarySlice {
    BoundarySlice {
        boundary_id,
        capture_id: crate::render::BoundaryCaptureId::next(),
        start,
        end,
        cache_hit,
        replay_delta: None,
    }
}

#[test]
fn cache_hit_boundary_slice_produces_zero_damage_after_seed() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(7);
    let primitives = vec![
        Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(40.0, 10.0, 20.0, 20.0), Color::GREEN),
    ];
    let ids = vec![
        PrimitiveId::element(boundary_id, 0),
        PrimitiveId::element(boundary_id, 1),
    ];
    let slices = vec![boundary_slice(boundary_id, 0, 2, false)];

    let seed = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &slices),
        viewport,
    );
    assert!(
        seed.is_full_damage(),
        "first frame should mark initial full damage"
    );

    let slices = vec![boundary_slice(boundary_id, 0, 2, true)];
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &slices),
        viewport,
    );

    assert!(
        damage.is_empty(),
        "cache-hit slice must produce zero damage"
    );
}

#[test]
fn cache_miss_boundary_slice_diffs_only_its_primitives() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(11);
    let frame_one = vec![
        Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(40.0, 10.0, 20.0, 20.0), Color::GREEN),
    ];
    let ids = vec![
        PrimitiveId::element(boundary_id, 0),
        PrimitiveId::element(boundary_id, 1),
    ];
    let slices_one = vec![boundary_slice(boundary_id, 0, 2, false)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame_one, &ids, &slices_one),
        viewport,
    );

    let frame_two = vec![
        Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(50.0, 10.0, 20.0, 20.0), Color::GREEN),
    ];
    let slices_two = vec![boundary_slice(boundary_id, 0, 2, false)];
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame_two, &ids, &slices_two),
        viewport,
    );

    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(40.0, 10.0, 30.0, 20.0)),
        "cache-miss slice must diff its primitives; second rect moved 10px right"
    );
    assert!(!damage.is_full_damage());
}

#[test]
fn clean_boundary_with_dirty_tail_marks_only_tail_change() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(400.0, 100.0);
    let boundary_id = ElementId::from_raw(21);

    let boundary_primitives = [
        Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 50.0, 50.0), Color::RED),
        Primitive::filled_rect(Rect::from_xywh(60.0, 0.0, 50.0, 50.0), Color::GREEN),
    ];
    let boundary_ids = [
        PrimitiveId::element(boundary_id, 0),
        PrimitiveId::element(boundary_id, 1),
    ];

    let tail_id_first = PrimitiveId::root(99);
    let tail_first = Primitive::filled_rect(Rect::from_xywh(200.0, 0.0, 10.0, 10.0), Color::BLUE);

    let mut primitives_one = boundary_primitives.to_vec();
    primitives_one.push(tail_first.clone());
    let mut ids_one = boundary_ids.to_vec();
    ids_one.push(tail_id_first);
    let slices = vec![boundary_slice(boundary_id, 0, 2, false)];

    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_one, &ids_one, &slices),
        viewport,
    );

    let tail_second = Primitive::filled_rect(Rect::from_xywh(210.0, 0.0, 10.0, 10.0), Color::BLUE);
    let mut primitives_two = boundary_primitives.to_vec();
    primitives_two.push(tail_second);
    let mut ids_two = boundary_ids.to_vec();
    ids_two.push(tail_id_first);
    let slices_two = vec![boundary_slice(boundary_id, 0, 2, true)];

    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_two, &ids_two, &slices_two),
        viewport,
    );

    // Tail moved from x=200 to x=210; union covers both old and new
    // rectangles. Boundary contributes nothing (cache hit).
    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(200.0, 0.0, 20.0, 10.0)),
        "cache-hit slice must contribute zero damage; only the tail change should be marked"
    );
}

#[test]
fn disappeared_boundary_marks_its_old_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(400.0, 100.0);
    let boundary_id = ElementId::from_raw(31);
    let boundary_primitives = vec![Primitive::filled_rect(
        Rect::from_xywh(20.0, 20.0, 60.0, 40.0),
        Color::RED,
    )];
    let boundary_ids = vec![PrimitiveId::element(boundary_id, 0)];
    let slices = vec![boundary_slice(boundary_id, 0, 1, false)];

    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&boundary_primitives, &boundary_ids, &slices),
        viewport,
    );

    // Frame two: boundary gone, tail empty.
    let empty: Vec<Primitive> = Vec::new();
    let empty_ids: Vec<PrimitiveId> = Vec::new();
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&empty, &empty_ids, &[]),
        viewport,
    );

    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(20.0, 20.0, 60.0, 40.0)),
        "disappeared boundary must mark its old footprint as damaged"
    );
}

#[test]
fn appeared_boundary_marks_its_new_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(400.0, 100.0);

    // Seed with an empty scene so the next frame is not "initial".
    let tail_id = PrimitiveId::root(42);
    let tail = vec![Primitive::filled_rect(
        Rect::from_xywh(300.0, 0.0, 5.0, 5.0),
        Color::BLUE,
    )];
    let tail_ids = vec![tail_id];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&tail, &tail_ids, &[]),
        viewport,
    );

    // Frame two: boundary appears.
    let boundary_id = ElementId::from_raw(41);
    let mut primitives = vec![Primitive::filled_rect(
        Rect::from_xywh(50.0, 30.0, 40.0, 40.0),
        Color::RED,
    )];
    let mut ids = vec![PrimitiveId::element(boundary_id, 0)];
    primitives.push(tail[0].clone());
    ids.push(tail_id);
    let slices = vec![boundary_slice(boundary_id, 0, 1, false)];

    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &slices),
        viewport,
    );

    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(50.0, 30.0, 40.0, 40.0)),
        "newly-appearing boundary must mark its primitives as appearance damage"
    );
}

#[test]
fn mixed_clean_and_dirty_boundary_emits_proportional_damage() {
    // One boundary with 100 stable primitives + one boundary with a
    // single primitive that animates. The clean boundary must
    // contribute zero damage; only the animated primitive's old+new
    // bounds should be marked.
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(1_000.0, 1_000.0);
    let clean_boundary = ElementId::from_raw(101);
    let dirty_boundary = ElementId::from_raw(102);

    let mut clean_primitives: Vec<Primitive> = Vec::with_capacity(100);
    let mut clean_ids: Vec<PrimitiveId> = Vec::with_capacity(100);
    for index in 0..100u64 {
        clean_primitives.push(Primitive::filled_rect(
            Rect::from_xywh(index as f32 * 3.0, 0.0, 2.0, 2.0),
            Color::RED,
        ));
        clean_ids.push(PrimitiveId::element(clean_boundary, index));
    }

    let dirty_id = PrimitiveId::element(dirty_boundary, 0);

    let mut frame_one = clean_primitives.clone();
    frame_one.push(Primitive::filled_rect(
        Rect::from_xywh(500.0, 0.0, 10.0, 10.0),
        Color::GREEN,
    ));
    let mut frame_one_ids = clean_ids.clone();
    frame_one_ids.push(dirty_id);
    let slices_one = vec![
        boundary_slice(clean_boundary, 0, 100, false),
        boundary_slice(dirty_boundary, 100, 101, false),
    ];

    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame_one, &frame_one_ids, &slices_one),
        viewport,
    );

    let mut frame_two = clean_primitives.clone();
    frame_two.push(Primitive::filled_rect(
        Rect::from_xywh(520.0, 0.0, 10.0, 10.0),
        Color::GREEN,
    ));
    let mut frame_two_ids = clean_ids.clone();
    frame_two_ids.push(dirty_id);
    let slices_two = vec![
        boundary_slice(clean_boundary, 0, 100, true),
        boundary_slice(dirty_boundary, 100, 101, false),
    ];

    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&frame_two, &frame_two_ids, &slices_two),
        viewport,
    );

    // Damage must be the union of the moved rect's old + new bounds.
    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(500.0, 0.0, 30.0, 10.0)),
        "only the dirty boundary's animated primitive should contribute damage"
    );
    assert!(!damage.is_full_damage());
}

#[test]
fn segmented_diff_skips_clean_slice_id_lookups() {
    // Stress-style: 5_000 primitives inside a clean boundary + 1
    // primitive inside a dirty boundary. Should run in well under a
    // millisecond because the clean slice is skipped.
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2_000.0, 2_000.0);
    let clean = ElementId::from_raw(201);
    let dirty = ElementId::from_raw(202);

    let mut prims: Vec<Primitive> = Vec::with_capacity(5_001);
    let mut ids: Vec<PrimitiveId> = Vec::with_capacity(5_001);
    for index in 0..5_000u64 {
        prims.push(Primitive::filled_rect(
            Rect::from_xywh((index as f32) % 1_900.0, (index as f32) % 1_900.0, 2.0, 2.0),
            Color::RED,
        ));
        ids.push(PrimitiveId::element(clean, index));
    }
    let dirty_id = PrimitiveId::element(dirty, 0);
    prims.push(Primitive::filled_rect(
        Rect::from_xywh(1_900.0, 1_900.0, 10.0, 10.0),
        Color::GREEN,
    ));
    ids.push(dirty_id);

    let slices_one = vec![
        boundary_slice(clean, 0, 5_000, false),
        boundary_slice(dirty, 5_000, 5_001, false),
    ];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&prims, &ids, &slices_one),
        viewport,
    );

    let mut prims_two = prims.clone();
    prims_two[5_000] =
        Primitive::filled_rect(Rect::from_xywh(1_910.0, 1_900.0, 10.0, 10.0), Color::GREEN);
    let slices_two = vec![
        boundary_slice(clean, 0, 5_000, true),
        boundary_slice(dirty, 5_000, 5_001, false),
    ];

    let start = std::time::Instant::now();
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&prims_two, &ids, &slices_two),
        viewport,
    );
    let elapsed = start.elapsed();

    // Clean slice contributed zero. Dirty slice contributed its
    // animated primitive's old+new bounds.
    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(1_900.0, 1_900.0, 20.0, 10.0)),
    );
    assert!(
        elapsed.as_micros() < 5_000,
        "segmented diff of 5k clean + 1 dirty primitives should be <5ms, took {elapsed:?}"
    );
}

#[test]
fn transition_from_flat_to_segmented_remains_correct() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(303);

    // Frame 1: flat (no slice annotation). Primitives use element-
    // scoped ids that *will* match a future boundary slice.
    let primitives = vec![Primitive::filled_rect(
        Rect::from_xywh(10.0, 10.0, 30.0, 30.0),
        Color::RED,
    )];
    let ids = vec![PrimitiveId::element(boundary_id, 0)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &[]),
        viewport,
    );

    // Frame 2: same primitive, but now annotated as a cache-miss
    // boundary slice. The diff must still recognize the primitive as
    // unchanged via id matching.
    let slices = vec![boundary_slice(boundary_id, 0, 1, false)];
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives, &ids, &slices),
        viewport,
    );

    // Transition over-marks damage because the previous frame had
    // these primitives in the flat tail; the segmented path sees
    // them as "new in slice" and the tail diff sees them as
    // "disappeared from previous". Both produce the same rect, so
    // the marked damage matches the primitive's bounds.
    assert_eq!(damage.rect(), Some(Rect::from_xywh(10.0, 10.0, 30.0, 30.0)),);
}

#[test]
fn scope_membership_check_via_primitive_id() {
    // Sanity check that PrimitiveScope encodes the boundary id we
    // rely on for segmented diff bookkeeping.
    let boundary_id = ElementId::from_raw(7);
    let pid = PrimitiveId::element(boundary_id, 4);
    assert_eq!(pid.scope(), PrimitiveScope::Element(boundary_id));
    assert_eq!(pid.local_key(), 4);
}

#[test]
fn large_clean_primitive_list_with_one_dirty_leaf_stays_sparse() {
    let mut first = Vec::new();
    let mut second = Vec::new();
    for index in 0..1_000 {
        let y = index as f32 * 2.0;
        first.push(Primitive::filled_rect(
            Rect::from_xywh(10.0, y, 1.0, 1.0),
            Color::RED,
        ));
        second.push(Primitive::filled_rect(
            Rect::from_xywh(10.0, y, 1.0, 1.0),
            Color::RED,
        ));
    }
    second[777] = Primitive::filled_rect(Rect::from_xywh(20.0, 1_554.0, 1.0, 1.0), Color::GREEN);

    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2_000.0, 2_000.0);
    let _ = tracker.diff(&first, viewport);
    let damage = tracker.diff(&second, viewport);

    assert_eq!(
        damage.rect(),
        Some(Rect::from_xywh(10.0, 1_554.0, 11.0, 1.0))
    );
    assert!(!damage.is_full_damage());
}

// =============================================================================
// Local/world bounds migration contract — regression tests for the C1 Phase
// 1+2 split where `RectPrimitive` stores `bounds` (local) + `transform`
// separately.
//
// **What these tests pin**: the damage tracker MUST compute damage rects in
// world coordinates, applying each primitive's transform field. Reading the
// `bounds` field directly (without the transform) was the missed migration
// site that surfaced as the client-app scrub widget partial-paint bug on
// 2026-05-25 (commit `cd8230fa`).
//
// **Why each test is shaped this way**: the picker→idle dashboard transition
// changed only a fill color on a Rect with a non-trivial transform — local
// bounds (0, 0, W, H), transform = translate(64, 836.875). The pre-fix damage
// rect landed at local origin `(0, 0)` instead of `(64, 836.875)`, leaving
// part of the actual screen region unpainted. The tests below construct that
// exact shape (Rect with non-identity transform + per-primitive kind of
// change — appearance, disappearance, color change, position change, scale
// transform) and assert damage covers world coords.
//
// **Future primitive migrations**: today only `RectPrimitive` carries
// `bounds + transform`. As C1 Phase 5 migrates `Line`, `Path`, `Shadow`,
// `Text`, `Image`, `StaticGraphic`, `BackdropBlur`, `Shader` to the same
// shape, add an analogous regression test per type and audit
// `damage/primitives.rs::<kind>_damage_bounds` to use the world-space
// accessor. The current helpers read raw `.bounds` / `.start` / `.end` —
// safe today because those fields are still world coords, but the moment a
// transform field is introduced they need updating in lockstep.
// =============================================================================

use crate::layout::Transform2D;

/// **The client-app scrub widget regression test.**
///
/// Two `Primitive::Rect` with identical local bounds + identical translate
/// transform, differing only in fill color. Pre-fix this damaged
/// `(0, 0, W, H)` (local origin); post-fix it damages `(tx, ty, W, H)` (world
/// origin). The visual symptom was a partial repaint of the scrub widget
/// background on the picker→idle transition.
#[test]
fn rect_color_change_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(1512.0, 949.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 1440.0, 104.125);
    let transform = Transform2D::translate(64.0, 836.875);

    let old = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::rgba(18, 23, 34, 240)),
    );
    let new = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::rgba(60, 46, 18, 220)),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("color change must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "damage rect {rect:?} must contain the world-space bounds {world:?}; \
         a damage rect at local origin (0, 0) reproduces the C1 Phase 1+2 \
         migration bug that caused the client-app scrub widget to paint only \
         the left portion of its background on the picker→idle transition",
    );
}

/// Appearance damage path: a new transformed Rect appears against an empty
/// previous frame (or one without an id match). Damage must cover the world
/// position the new rect will render at, not the local origin.
#[test]
fn rect_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    // Seed with a different rect so we exercise the diff path (appearance
    // here is "id doesn't exist in previous frame"), not the initial-frame
    // full-damage path.
    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 120.0, 40.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::RED),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage.rect().expect("appearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

/// Disappearance damage path: a transformed Rect from the previous frame is
/// missing in the current frame. Damage must cover the world position it
/// occupied.
#[test]
fn rect_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 80.0, 30.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::BLUE),
    );
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage.rect().expect("disappearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

/// Scale transform: not just translate. Local (0, 0, 50, 50) with
/// `scale(2.0, 3.0)` and translate becomes a scaled+translated world rect.
/// Verifies the helper uses `transform_rect` (full 2D matrix application),
/// not a translate-only shortcut.
#[test]
fn rect_color_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    // Pick a viewport large enough to contain the world bounds.
    // `IDENTITY.then_scale(2,3).then_translate(200,300)` of (0, 0, 50, 50)
    // produces world rect (400, 900, 100, 150) — the translate amount
    // itself gets scaled. A small viewport would let
    // `normalize_for_viewport` cull the damage entirely (correct behavior,
    // but masks what this test is asserting).
    let viewport = Size::new(2000.0, 1500.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);
    let transform = Transform2D::IDENTITY
        .then_scale(2.0, 3.0)
        .then_translate(200.0, 300.0);

    let old = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::RED),
    );
    let new = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::GREEN),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let world = transform.transform_rect(local_bounds);
    let rect = damage.rect().unwrap_or_else(|| {
        panic!(
            "color change must produce damage; transform={transform:?} \
             local={local_bounds:?} world={world:?}"
        )
    });
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "damage {rect:?} must contain scaled+translated world bounds {world:?}; \
         a translate-only shortcut in the damage helper would fail this case",
    );
    // Belt-and-suspenders: damage rect must NOT be anchored at local origin.
    assert!(
        rect.left() > 0.0 || rect.top() > 0.0,
        "damage rect anchored at local (0, 0) reproduces the missed-migration bug",
    );
}

/// Diff-segmented path: a transformed Rect lives outside any boundary slice
/// (i.e. in the "tail" of `diff_segmented`). The damage tracker's tail
/// diffing must also produce world-coord damage.
#[test]
fn rect_change_in_segmented_tail_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    // Boundary slice covers a single rect at the head; the transformed rect
    // sits in the tail and is what we're asserting on.
    let head_rect = Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::WHITE);
    let boundary_id = ElementId::from_raw(99);
    let slices = vec![BoundarySlice {
        boundary_id,
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: 1,
        cache_hit: false,
        replay_delta: None,
    }];

    let local_bounds = Rect::from_xywh(0.0, 0.0, 60.0, 30.0);
    let transform = Transform2D::translate(400.0, 500.0);

    let tail_old = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::RED),
    );
    let tail_new = Primitive::Rect(
        RectPrimitive::new(local_bounds)
            .transform(transform)
            .fill(Color::GREEN),
    );

    let primitives_old = [head_rect.clone(), tail_old];
    let primitives_new = [head_rect, tail_new];
    let ids: Vec<PrimitiveId> = (0..2).map(|i| PrimitiveId::root(i as u64)).collect();

    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_old, &ids, &slices),
        viewport,
    );
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_new, &ids, &slices),
        viewport,
    );

    let rect = damage.rect().expect("tail change must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "diff_segmented tail damage {rect:?} must contain world bounds {world:?}",
    );
}

/// Property-style assertion across a representative parameter sweep. The
/// damage rect's bounding box must always contain the new world-space
/// bounds. Failure points at the same class of bug.
#[test]
fn rect_color_change_damages_world_bounds_across_transform_sweep() {
    let viewport = Size::new(2000.0, 2000.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 40.0);
    let cases = [
        Transform2D::IDENTITY,
        Transform2D::translate(50.0, 100.0),
        Transform2D::translate(500.0, 800.0),
        Transform2D::IDENTITY
            .then_scale(1.5, 1.5)
            .then_translate(100.0, 200.0),
        Transform2D::IDENTITY
            .then_translate(300.0, 400.0)
            .then_scale(0.5, 0.5),
    ];

    for (i, transform) in cases.iter().enumerate() {
        let mut tracker = PrimitiveDamageTracker::new();
        let old = Primitive::Rect(
            RectPrimitive::new(local_bounds)
                .transform(*transform)
                .fill(Color::RED),
        );
        let new = Primitive::Rect(
            RectPrimitive::new(local_bounds)
                .transform(*transform)
                .fill(Color::GREEN),
        );
        let _ = tracker.diff(&[old], viewport);
        let damage = tracker.diff(&[new], viewport);
        let rect = damage
            .rect()
            .unwrap_or_else(|| panic!("case[{i}] transform={transform:?}: expected damage"));
        let world = transform.transform_rect(local_bounds);
        assert!(
            rect.contains(world.origin)
                && rect.right() >= world.right()
                && rect.bottom() >= world.bottom(),
            "case[{i}] transform={transform:?}: damage {rect:?} must contain world bounds {world:?}",
        );
    }
}

// =============================================================================
// C1 Phase 5(Line) — LinePrimitive carries `start` / `end` in local space + a
// `transform` field. The damage tracker MUST resolve to world coordinates via
// `world_start()` / `world_end()`. The block below mirrors the rect_*_transform_*
// regression suite: color change, appearance, disappearance, scale transform,
// and a property-style sweep across transform variants.
//
// If a future change makes `line_damage_bounds` read `line.start` / `line.end`
// directly (without the transform), these tests will fail with a damage rect
// at local origin — the same shape as the Rect bug that caused the client-app
// scrub widget partial-paint (commit `cd8230fa`).
// =============================================================================

#[test]
fn line_stroke_change_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(1000.0, 1000.0);
    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(100.0, 0.0);
    let transform = Transform2D::translate(300.0, 400.0);

    let old = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::RED, 2.0))
            .transform(transform),
    );
    let new = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::GREEN, 2.0))
            .transform(transform),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("color change must produce damage");
    let world_start = transform.transform_point(local_start);
    let world_end = transform.transform_point(local_end);
    let world = Rect::from_points(world_start, world_end);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "damage rect {rect:?} must contain the world-space line bounds {world:?}; \
         a damage rect at local origin reproduces the C1 Phase 5(Line) missed-migration bug",
    );
}

#[test]
fn line_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    // Seed so we exercise the diff path (appearance = new id in current frame).
    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(60.0, 40.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::RED, 3.0))
            .transform(transform),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage.rect().expect("appearance must produce damage");
    let world = Rect::from_points(
        transform.transform_point(local_start),
        transform.transform_point(local_end),
    );
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "line appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

#[test]
fn line_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(80.0, 0.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::BLUE, 2.0))
            .transform(transform),
    );
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage.rect().expect("disappearance must produce damage");
    let world = Rect::from_points(
        transform.transform_point(local_start),
        transform.transform_point(local_end),
    );
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "line disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

#[test]
fn line_stroke_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    // Pick a viewport large enough to contain the scaled+translated bounds.
    let viewport = Size::new(2000.0, 1500.0);
    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(50.0, 50.0);
    let transform = Transform2D::IDENTITY
        .then_scale(2.0, 3.0)
        .then_translate(200.0, 300.0);

    let old = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::RED, 2.0))
            .transform(transform),
    );
    let new = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::GREEN, 2.0))
            .transform(transform),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let world = Rect::from_points(
        transform.transform_point(local_start),
        transform.transform_point(local_end),
    );
    let rect = damage.rect().unwrap_or_else(|| {
        panic!(
            "color change must produce damage; transform={transform:?} \
             local=({local_start:?},{local_end:?}) world={world:?}"
        )
    });
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "damage {rect:?} must contain scaled+translated world line bounds {world:?}",
    );
    // Belt-and-suspenders: damage rect must NOT be anchored at local origin.
    assert!(
        rect.left() > 0.0 || rect.top() > 0.0,
        "damage rect anchored at local (0, 0) reproduces the missed-migration bug",
    );
}

#[test]
fn line_change_in_segmented_tail_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    // Boundary slice covers the head; the transformed line sits in the tail.
    let head_rect = Primitive::filled_rect(Rect::from_xywh(10.0, 10.0, 20.0, 20.0), Color::WHITE);
    let boundary_id = ElementId::from_raw(99);
    let slices = vec![BoundarySlice {
        boundary_id,
        capture_id: crate::render::BoundaryCaptureId::next(),
        start: 0,
        end: 1,
        cache_hit: false,
        replay_delta: None,
    }];

    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(60.0, 30.0);
    let transform = Transform2D::translate(400.0, 500.0);

    let tail_old = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::RED, 2.0))
            .transform(transform),
    );
    let tail_new = Primitive::Line(
        LinePrimitive::new(local_start, local_end, Stroke::new(Color::GREEN, 2.0))
            .transform(transform),
    );

    let primitives_old = [head_rect.clone(), tail_old];
    let primitives_new = [head_rect, tail_new];
    let ids: Vec<PrimitiveId> = (0..2).map(|i| PrimitiveId::root(i as u64)).collect();

    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_old, &ids, &slices),
        viewport,
    );
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&primitives_new, &ids, &slices),
        viewport,
    );

    let rect = damage.rect().expect("tail change must produce damage");
    let world = Rect::from_points(
        transform.transform_point(local_start),
        transform.transform_point(local_end),
    );
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "diff_segmented tail damage {rect:?} must contain world bounds {world:?}",
    );
}

// =============================================================================
// C1 Phase 5(Shadow) — ShadowPrimitive carries `bounds` in local space + a
// `transform` field. The damage tracker resolves to world coords via
// `visual_bounds()`, which now applies the transform. Tests mirror the
// rect/line transform regression blocks.
// =============================================================================

#[test]
fn shadow_inset_change_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(1000.0, 1000.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 100.0, 60.0);
    let transform = Transform2D::translate(300.0, 400.0);

    let old = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::all(4.0),
            Shadow::ring(2.0, Color::BLACK),
        )
        .transform(transform),
    );
    let new = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::all(4.0),
            Shadow::ring(2.0, Color::rgba(50, 50, 50, 255)),
        )
        .transform(transform),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("color change must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "shadow damage {rect:?} must contain world bounds {world:?}; \
         a damage rect at local origin reproduces the C1 Phase 5(Shadow) missed-migration bug",
    );
}

#[test]
fn shadow_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 60.0, 40.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::ZERO,
            Shadow::ring(3.0, Color::BLACK),
        )
        .transform(transform),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage
        .rect()
        .expect("shadow appearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "shadow appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

#[test]
fn shadow_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 80.0, 30.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::ZERO,
            Shadow::ring(2.0, Color::BLUE),
        )
        .transform(transform),
    );
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage
        .rect()
        .expect("shadow disappearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "shadow disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

#[test]
fn shadow_color_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2000.0, 1500.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 50.0, 50.0);
    let transform = Transform2D::IDENTITY
        .then_scale(2.0, 3.0)
        .then_translate(200.0, 300.0);

    let old = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::all(2.0),
            Shadow::ring(2.0, Color::RED),
        )
        .transform(transform),
    );
    let new = Primitive::Shadow(
        ShadowPrimitive::new(
            local_bounds,
            CornerRadii::all(2.0),
            Shadow::ring(2.0, Color::GREEN),
        )
        .transform(transform),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let world = transform.transform_rect(local_bounds);
    let rect = damage.rect().unwrap_or_else(|| {
        panic!(
            "color change must produce damage; transform={transform:?} \
             local={local_bounds:?} world={world:?}"
        )
    });
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "shadow damage {rect:?} must contain scaled+translated world bounds {world:?}",
    );
    // Belt-and-suspenders: damage rect must NOT be anchored at local origin.
    assert!(
        rect.left() > 0.0 || rect.top() > 0.0,
        "damage rect anchored at local (0, 0) reproduces the missed-migration bug",
    );
}

#[test]
fn shadow_change_damages_world_bounds_across_transform_sweep() {
    let viewport = Size::new(2000.0, 2000.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 80.0, 40.0);
    let cases = [
        Transform2D::IDENTITY,
        Transform2D::translate(50.0, 100.0),
        Transform2D::translate(500.0, 800.0),
        Transform2D::IDENTITY
            .then_scale(1.5, 1.5)
            .then_translate(100.0, 200.0),
        Transform2D::IDENTITY
            .then_translate(300.0, 400.0)
            .then_scale(0.5, 0.5),
    ];

    for (i, transform) in cases.iter().enumerate() {
        let mut tracker = PrimitiveDamageTracker::new();
        let old = Primitive::Shadow(
            ShadowPrimitive::new(
                local_bounds,
                CornerRadii::ZERO,
                Shadow::ring(2.0, Color::RED),
            )
            .transform(*transform),
        );
        let new = Primitive::Shadow(
            ShadowPrimitive::new(
                local_bounds,
                CornerRadii::ZERO,
                Shadow::ring(2.0, Color::GREEN),
            )
            .transform(*transform),
        );
        let _ = tracker.diff(&[old], viewport);
        let damage = tracker.diff(&[new], viewport);
        let rect = damage
            .rect()
            .unwrap_or_else(|| panic!("case[{i}] transform={transform:?}: expected damage"));
        let world = transform.transform_rect(local_bounds);
        assert!(
            rect.contains(world.origin)
                && rect.right() >= world.right()
                && rect.bottom() >= world.bottom(),
            "case[{i}] transform={transform:?}: shadow damage {rect:?} must contain world bounds {world:?}",
        );
    }
}

// =============================================================================
// C1 Phase 5(BackdropBlur) — BackdropBlurPrimitive carries `bounds` in local
// space + a `transform` field. The damage tracker resolves to world coords
// via `world_bounds()` inside `backdrop_dest_damage_bounds()` /
// `backdrop_sample_bounds()`. Tests mirror the rect/line/shadow blocks.
// =============================================================================

#[test]
fn backdrop_blur_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 60.0, 40.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::BackdropBlur(
        BackdropBlurPrimitive::new(local_bounds, CornerRadii::ZERO, 8.0).transform(transform),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage
        .rect()
        .expect("backdrop_blur appearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "backdrop_blur appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

#[test]
fn backdrop_blur_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 80.0, 30.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving = Primitive::BackdropBlur(
        BackdropBlurPrimitive::new(local_bounds, CornerRadii::ZERO, 6.0).transform(transform),
    );
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage
        .rect()
        .expect("backdrop_blur disappearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "backdrop_blur disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

#[test]
fn backdrop_blur_dependency_expansion_with_translate_transform_uses_world_sample_bounds() {
    // Mirror of `backdrop_blur_dependency_expands_damage_to_full_sample_bounds`
    // but with a non-identity transform. The dependency-expansion logic must
    // see WORLD sample bounds, not local — otherwise a backdrop blur over
    // dirty pixels at a transformed position would fail to expand damage to
    // the correct screen region, producing stale-pixel leakage at the
    // transformed location.
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_blur = Rect::from_xywh(0.0, 0.0, 100.0, 60.0);
    let transform = Transform2D::translate(200.0, 300.0);
    let world_blur = transform.transform_rect(local_blur);

    // Seed an opaque rect inside the world-space blur footprint AND the blur
    // itself, then change the rect's color. The blur sits AFTER the rect so
    // the dependency-expansion logic includes the dirtied source pixels.
    let inner_rect_old = Primitive::filled_rect(
        Rect::from_xywh(
            world_blur.left() + 10.0,
            world_blur.top() + 10.0,
            20.0,
            20.0,
        ),
        Color::RED,
    );
    let inner_rect_new = Primitive::filled_rect(
        Rect::from_xywh(
            world_blur.left() + 10.0,
            world_blur.top() + 10.0,
            20.0,
            20.0,
        ),
        Color::GREEN,
    );
    let blur = Primitive::BackdropBlur(
        BackdropBlurPrimitive::new(local_blur, CornerRadii::ZERO, 8.0).transform(transform),
    );

    let _ = tracker.diff(&[inner_rect_old, blur.clone()], viewport);
    let damage = tracker.diff(&[inner_rect_new, blur], viewport);

    let rect = damage
        .rect()
        .expect("inner rect change must produce damage");
    // Damage must reach at least to the world-space blur footprint
    // (sample_bounds includes the blur radius outset, so anywhere in the
    // outset region should be covered).
    assert!(
        rect.right() >= world_blur.right(),
        "damage right {} must reach the world-space blur right {} (sample_bounds expansion)",
        rect.right(),
        world_blur.right(),
    );
    assert!(
        rect.bottom() >= world_blur.bottom(),
        "damage bottom {} must reach the world-space blur bottom {} (sample_bounds expansion)",
        rect.bottom(),
        world_blur.bottom(),
    );
}

// =============================================================================
// C1 Phase 5(StaticGraphic) — StaticGraphicPrimitive carries `bounds` in local
// space + `transform`. `Primitive::bounds()` and the tessellator's
// `world_bounds()` path drive damage tracking and texture sizing. Tests mirror
// the rect/line/shadow/backdrop_blur regression blocks.
// =============================================================================

fn graphic_doc() -> std::sync::Arc<GraphicDocument> {
    std::sync::Arc::new(
        GraphicDocument::from_svg(
            r##"<svg width="44" height="44" viewBox="0 0 44 44">
                <path d="M0 0H44V44H0Z" fill="#fff"/>
            </svg>"##,
            GraphicIntent::Logo,
        )
        .unwrap(),
    )
}

#[test]
fn static_graphic_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::StaticGraphic(
        StaticGraphicPrimitive::new(graphic_doc(), local_bounds).transform(transform),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage
        .rect()
        .expect("static_graphic appearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "static_graphic appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

#[test]
fn static_graphic_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving = Primitive::StaticGraphic(
        StaticGraphicPrimitive::new(graphic_doc(), local_bounds).transform(transform),
    );
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage
        .rect()
        .expect("static_graphic disappearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "static_graphic disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

#[test]
fn static_graphic_position_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2000.0, 1500.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 30.0, 30.0);
    let old_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(200.0, 300.0);
    let new_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(400.0, 500.0);

    let old = Primitive::StaticGraphic(
        StaticGraphicPrimitive::new(graphic_doc(), local_bounds).transform(old_transform),
    );
    let new = Primitive::StaticGraphic(
        StaticGraphicPrimitive::new(graphic_doc(), local_bounds).transform(new_transform),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage
        .rect()
        .expect("static_graphic move must produce damage");
    let old_world = old_transform.transform_rect(local_bounds);
    let new_world = new_transform.transform_rect(local_bounds);
    // Damage must cover BOTH old and new world positions.
    let union = old_world.union(&new_world);
    assert!(
        rect.contains(union.origin)
            && rect.right() >= union.right()
            && rect.bottom() >= union.bottom(),
        "static_graphic move damage {rect:?} must contain union of old {old_world:?} \
         and new {new_world:?} world bounds (union={union:?})",
    );
}

// =============================================================================
// C1 Phase 5(Image) — ImagePrimitive carries `bounds` in local space +
// `transform`. The damage tracker resolves to world coords via
// `image.damage_bounds()` (which applies the transform and outsets by the
// sampling pad). Tests mirror the static_graphic_*_transform_* block.
// =============================================================================

fn image_doc() -> std::sync::Arc<ImageDocument> {
    std::sync::Arc::new(ImageDocument::from_bytes(16, 16, 1.0, vec![255; 16 * 16 * 4]).unwrap())
}

#[test]
fn image_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::Image(ImagePrimitive::new(image_doc(), local_bounds).transform(transform));

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage.rect().expect("image appearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "image appearance damage {rect:?} must contain world bounds {world:?}",
    );
}

#[test]
fn image_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let local_bounds = Rect::from_xywh(0.0, 0.0, 32.0, 32.0);
    let transform = Transform2D::translate(150.0, 250.0);
    let leaving =
        Primitive::Image(ImagePrimitive::new(image_doc(), local_bounds).transform(transform));
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage
        .rect()
        .expect("image disappearance must produce damage");
    let world = transform.transform_rect(local_bounds);
    assert!(
        rect.contains(world.origin)
            && rect.right() >= world.right()
            && rect.bottom() >= world.bottom(),
        "image disappearance damage {rect:?} must contain old world bounds {world:?}",
    );
}

#[test]
fn image_position_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2000.0, 1500.0);
    let local_bounds = Rect::from_xywh(0.0, 0.0, 30.0, 30.0);
    let old_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(200.0, 300.0);
    let new_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(400.0, 500.0);

    let old =
        Primitive::Image(ImagePrimitive::new(image_doc(), local_bounds).transform(old_transform));
    let new =
        Primitive::Image(ImagePrimitive::new(image_doc(), local_bounds).transform(new_transform));

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("image move must produce damage");
    let old_world = old_transform.transform_rect(local_bounds);
    let new_world = new_transform.transform_rect(local_bounds);
    let union = old_world.union(&new_world);
    assert!(
        rect.contains(union.origin)
            && rect.right() >= union.right()
            && rect.bottom() >= union.bottom(),
        "image move damage {rect:?} must contain union of old {old_world:?} \
         and new {new_world:?} world bounds (union={union:?})",
    );
}

// =============================================================================
// C1 Phase 5(Path) — PathPrimitive carries `commands` in local space +
// `transform`. The damage tracker calls `path.world_bounds()` and outsets by
// the stroke width. Tests mirror the rect/line/shadow/backdrop_blur blocks.
// =============================================================================

#[test]
fn path_appearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    // Local triangle path; translate transform places it in the world.
    let transform = Transform2D::translate(200.0, 350.0);
    let path = crate::render::PathPrimitive::closed(vec![
        Point::new(0.0, 0.0),
        Point::new(40.0, 0.0),
        Point::new(20.0, 30.0),
    ])
    .fill(Color::RED);
    let path = path.transform(transform);
    let new = Primitive::Path(path);

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage.rect().expect("path appearance must produce damage");
    let world_anchor = transform.transform_point(Point::new(0.0, 0.0));
    // Damage rect must extend at least to the world anchor.
    assert!(
        rect.left() <= world_anchor.x
            && rect.top() <= world_anchor.y
            && rect.right() >= world_anchor.x + 40.0
            && rect.bottom() >= world_anchor.y + 30.0,
        "path appearance damage {rect:?} must cover the transformed triangle",
    );
}

#[test]
fn path_disappearance_with_translate_transform_damages_world_position() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(800.0, 600.0);

    let transform = Transform2D::translate(150.0, 250.0);
    let path = crate::render::PathPrimitive::closed(vec![
        Point::new(0.0, 0.0),
        Point::new(60.0, 0.0),
        Point::new(30.0, 50.0),
    ])
    .fill(Color::BLUE)
    .transform(transform);
    let leaving = Primitive::Path(path);
    let keeper = Primitive::filled_rect(Rect::from_xywh(5.0, 5.0, 10.0, 10.0), Color::WHITE);

    let _ = tracker.diff(&[leaving, keeper.clone()], viewport);
    let damage = tracker.diff(&[keeper], viewport);

    let rect = damage
        .rect()
        .expect("path disappearance must produce damage");
    let world_anchor = transform.transform_point(Point::new(0.0, 0.0));
    assert!(
        rect.left() <= world_anchor.x
            && rect.top() <= world_anchor.y
            && rect.right() >= world_anchor.x + 60.0
            && rect.bottom() >= world_anchor.y + 50.0,
        "path disappearance damage {rect:?} must cover old world bounds",
    );
}

#[test]
fn path_position_change_with_scale_transform_damages_world_bounds() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(2000.0, 1500.0);
    let local_points = vec![
        Point::new(0.0, 0.0),
        Point::new(50.0, 0.0),
        Point::new(25.0, 50.0),
    ];
    let old_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(200.0, 300.0);
    let new_transform = Transform2D::IDENTITY
        .then_scale(2.0, 2.0)
        .then_translate(400.0, 500.0);

    let old_path = crate::render::PathPrimitive::closed(local_points.clone())
        .fill(Color::RED)
        .transform(old_transform);
    let new_path = crate::render::PathPrimitive::closed(local_points)
        .fill(Color::RED)
        .transform(new_transform);
    let old = Primitive::Path(old_path);
    let new = Primitive::Path(new_path);

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("path move must produce damage");
    let old_world_anchor = old_transform.transform_point(Point::new(0.0, 0.0));
    let new_world_anchor = new_transform.transform_point(Point::new(0.0, 0.0));
    // The damage rect must cover both old and new world positions.
    let union_left = old_world_anchor.x.min(new_world_anchor.x);
    let union_top = old_world_anchor.y.min(new_world_anchor.y);
    assert!(
        rect.left() <= union_left && rect.top() <= union_top,
        "path move damage {rect:?} must reach old {old_world_anchor:?} and new {new_world_anchor:?} positions",
    );
}

// =============================================================================
// C1 Phase 5(Text) — TextPrimitive carries `position`, `style`, `max_width`,
// `bounds_height` in local CSS points + `transform`. The damage tracker calls
// `text.world_visual_bounds_for_size(measured)` which applies the transform,
// and scales the outset by `transform.scale_factor()`. Tests use a real
// `TextMeasurer` so the measure path runs.
// =============================================================================

#[test]
fn text_change_with_translate_transform_damages_world_position() {
    let measurer = crate::text::TextMeasurer::new();
    let mut tracker = PrimitiveDamageTracker::with_text_measurer(measurer.clone());
    let viewport = Size::new(1000.0, 1000.0);
    let style = crate::style::TextStyle::default()
        .font_size(14.0)
        .line_height(1.0);
    let local_position = Point::new(0.0, 0.0);
    let transform = Transform2D::translate(300.0, 400.0);

    let old = Primitive::Text(
        crate::render::TextPrimitive::new("hello", local_position)
            .transform(transform)
            .style(style.clone()),
    );
    let new = Primitive::Text(
        crate::render::TextPrimitive::new("world", local_position)
            .transform(transform)
            .style(style.clone()),
    );

    let _ = tracker.diff(&[old], viewport);
    let damage = tracker.diff(&[new], viewport);

    let rect = damage.rect().expect("text change must produce damage");
    let world_anchor = transform.transform_point(local_position);
    // Damage rect must include the world-space position (within the outset).
    assert!(
        rect.left() <= world_anchor.x
            && rect.top() <= world_anchor.y
            && rect.right() >= world_anchor.x
            && rect.bottom() >= world_anchor.y,
        "text damage {rect:?} must contain world anchor {world_anchor:?}",
    );
    // Belt-and-suspenders: damage rect must NOT be anchored at local origin.
    assert!(
        rect.right() > 0.0 && rect.bottom() > 0.0,
        "damage rect must be downstream of local origin",
    );
}

#[test]
fn text_appearance_with_translate_transform_damages_world_position() {
    let measurer = crate::text::TextMeasurer::new();
    let mut tracker = PrimitiveDamageTracker::with_text_measurer(measurer.clone());
    let viewport = Size::new(800.0, 600.0);

    let seed = Primitive::filled_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);
    let _ = tracker.diff(std::slice::from_ref(&seed), viewport);

    let style = crate::style::TextStyle::default()
        .font_size(16.0)
        .line_height(1.0);
    let transform = Transform2D::translate(200.0, 350.0);
    let new = Primitive::Text(
        crate::render::TextPrimitive::new("greetings", Point::ZERO)
            .transform(transform)
            .style(style),
    );

    let damage = tracker.diff(&[seed, new], viewport);
    let rect = damage.rect().expect("text appearance must produce damage");
    let world_anchor = transform.transform_point(Point::ZERO);
    assert!(
        rect.left() <= world_anchor.x
            && rect.top() <= world_anchor.y
            && rect.right() >= world_anchor.x
            && rect.bottom() >= world_anchor.y,
        "text appearance damage {rect:?} must contain world anchor {world_anchor:?}",
    );
}

#[test]
fn line_stroke_change_damages_world_bounds_across_transform_sweep() {
    let viewport = Size::new(2000.0, 2000.0);
    let local_start = Point::new(0.0, 0.0);
    let local_end = Point::new(100.0, 40.0);
    let cases = [
        Transform2D::IDENTITY,
        Transform2D::translate(50.0, 100.0),
        Transform2D::translate(500.0, 800.0),
        Transform2D::IDENTITY
            .then_scale(1.5, 1.5)
            .then_translate(100.0, 200.0),
        Transform2D::IDENTITY
            .then_translate(300.0, 400.0)
            .then_scale(0.5, 0.5),
    ];

    for (i, transform) in cases.iter().enumerate() {
        let mut tracker = PrimitiveDamageTracker::new();
        let old = Primitive::Line(
            LinePrimitive::new(local_start, local_end, Stroke::new(Color::RED, 2.0))
                .transform(*transform),
        );
        let new = Primitive::Line(
            LinePrimitive::new(local_start, local_end, Stroke::new(Color::GREEN, 2.0))
                .transform(*transform),
        );
        let _ = tracker.diff(&[old], viewport);
        let damage = tracker.diff(&[new], viewport);
        let rect = damage
            .rect()
            .unwrap_or_else(|| panic!("case[{i}] transform={transform:?}: expected damage"));
        let world = Rect::from_points(
            transform.transform_point(local_start),
            transform.transform_point(local_end),
        );
        assert!(
            rect.contains(world.origin)
                && rect.right() >= world.right()
                && rect.bottom() >= world.bottom(),
            "case[{i}] transform={transform:?}: damage {rect:?} must contain world bounds {world:?}",
        );
    }
}

// --- replace_tracked cache-hit reuse (audit C-017) ---

/// A primitive with heap-backed content (`PathPrimitive::commands`) whose
/// allocation identity observably distinguishes a moved retained primitive
/// from a fresh deep clone.
fn heap_path(offset: f32, color: Color) -> Primitive {
    Primitive::Path(
        PathPrimitive::new(vec![
            PathCommand::MoveTo(Point::new(offset, 10.0)),
            PathCommand::LineTo(Point::new(offset + 20.0, 10.0)),
            PathCommand::LineTo(Point::new(offset + 20.0, 30.0)),
            PathCommand::Close,
        ])
        .fill(color),
    )
}

fn retained_path_commands_ptr(
    tracker: &PrimitiveDamageTracker,
    index: usize,
) -> *const PathCommand {
    match &tracker.previous[index].primitive {
        Primitive::Path(path) => path.commands.as_ptr(),
        other => panic!("expected retained Path at index {index}, got {other:?}"),
    }
}

#[test]
fn cache_hit_slice_replacement_reuses_retained_primitives_without_cloning() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(31);
    let ids = vec![PrimitiveId::element(boundary_id, 0)];

    let miss_frame = vec![heap_path(10.0, Color::RED)];
    let miss_slices = vec![boundary_slice(boundary_id, 0, 1, false)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&miss_frame, &ids, &miss_slices),
        viewport,
    );
    let retained_after_miss = retained_path_commands_ptr(&tracker, 0);

    // A replay frame clones the boundary cache into the stream, so the
    // stream's heap allocations are fresh; only the retained history can
    // provide byte-identical primitives without allocating.
    let hit_frame = vec![heap_path(10.0, Color::RED)];
    let hit_slices = vec![boundary_slice(boundary_id, 0, 1, true)];
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&hit_frame, &ids, &hit_slices),
        viewport,
    );

    assert!(damage.is_empty(), "cache-hit slice must stay zero-damage");
    assert_eq!(
        retained_path_commands_ptr(&tracker, 0),
        retained_after_miss,
        "cache-hit slice replacement must move the retained primitive \
         instead of deep-cloning the current stream"
    );
}

#[test]
fn cache_hit_slice_with_diverged_bytes_falls_back_to_tracking_current() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(32);
    let ids = vec![PrimitiveId::element(boundary_id, 0)];

    let miss_frame = vec![heap_path(10.0, Color::RED)];
    let miss_slices = vec![boundary_slice(boundary_id, 0, 1, false)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&miss_frame, &ids, &miss_slices),
        viewport,
    );

    // A cache-hit annotation whose bytes drifted from the retained slice
    // (scale-replay arm, or a re-capture hidden by a dropped frame): the
    // retained history must track the actual stream, never the stale copy.
    let drifted_frame = vec![heap_path(50.0, Color::RED)];
    let hit_slices = vec![boundary_slice(boundary_id, 0, 1, true)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&drifted_frame, &ids, &hit_slices),
        viewport,
    );

    assert_eq!(
        tracker.previous[0].primitive, drifted_frame[0],
        "diverged cache-hit slice must fall back to tracking the current stream"
    );
}

#[test]
fn cache_hit_slice_with_length_mismatch_falls_back_to_tracking_current() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(200.0, 100.0);
    let boundary_id = ElementId::from_raw(33);

    let miss_frame = vec![heap_path(10.0, Color::RED), heap_path(60.0, Color::GREEN)];
    let miss_ids = vec![
        PrimitiveId::element(boundary_id, 0),
        PrimitiveId::element(boundary_id, 1),
    ];
    let miss_slices = vec![boundary_slice(boundary_id, 0, 2, false)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&miss_frame, &miss_ids, &miss_slices),
        viewport,
    );

    let shrunk_frame = vec![heap_path(10.0, Color::RED)];
    let shrunk_ids = vec![PrimitiveId::element(boundary_id, 0)];
    let hit_slices = vec![boundary_slice(boundary_id, 0, 1, true)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&shrunk_frame, &shrunk_ids, &hit_slices),
        viewport,
    );

    assert_eq!(tracker.previous.len(), 1);
    assert_eq!(
        tracker.previous[0].primitive, shrunk_frame[0],
        "length-mismatched cache-hit slice must fall back to tracking the current stream"
    );
}

#[test]
fn reused_history_still_diffs_correctly_on_later_cache_miss() {
    let mut tracker = PrimitiveDamageTracker::new();
    let viewport = Size::new(400.0, 100.0);
    let boundary_id = ElementId::from_raw(34);
    let ids = vec![PrimitiveId::element(boundary_id, 0)];

    let base = vec![heap_path(10.0, Color::RED)];
    let miss_slices = vec![boundary_slice(boundary_id, 0, 1, false)];
    let hit_slices = vec![boundary_slice(boundary_id, 0, 1, true)];
    let _ = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&base, &ids, &miss_slices),
        viewport,
    );
    // Two consecutive replay frames so the reuse path (not the initial
    // clone) produced the retained history being diffed against below.
    for _ in 0..2 {
        let hit_frame = vec![heap_path(10.0, Color::RED)];
        let damage = tracker.diff_recorded_and_replace(
            RecordedPrimitives::with_boundaries(&hit_frame, &ids, &hit_slices),
            viewport,
        );
        assert!(damage.is_empty());
    }

    let moved = vec![heap_path(200.0, Color::RED)];
    let damage = tracker.diff_recorded_and_replace(
        RecordedPrimitives::with_boundaries(&moved, &ids, &miss_slices),
        viewport,
    );

    let rect = damage.rect().expect("moved path must produce damage");
    assert!(
        rect.origin.x <= 10.0 && rect.right() >= 220.0,
        "damage {rect:?} must cover both the old (x=10..30) and new (x=200..220) positions"
    );
    assert!(!damage.is_full_damage());
}
