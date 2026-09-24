//! Scrollbar render output under various styles (was: mod scrollbar_style_render).

use super::support::*;

use crate::composites::ScrollbarStyle;
use crate::composites::scroll_view::scrollbar::{
    ScrollbarAxisMetrics, ScrollbarPendingAction, ScrollbarShared,
};
use crate::layout::{CornerRadii, EdgeInsets};
use crate::render::{Primitive, RenderContext};
use crate::style::{Paint, Stroke};

#[test]
fn normalized_thumb_metrics_do_not_require_global_content_pixels() {
    let metrics = ScrollbarAxisMetrics::new(true, 0.125, 0.75).unwrap();
    assert!(metrics.can_scroll());
    assert_eq!(metrics.visible_fraction(), 0.125);
    assert_eq!(metrics.position_fraction(), 0.75);
}

#[test]
fn normalized_thumb_metrics_clamp_finite_ratios() {
    let metrics = ScrollbarAxisMetrics::new(true, 2.0, -1.0).unwrap();
    assert_eq!(metrics.visible_fraction(), 1.0);
    assert_eq!(metrics.position_fraction(), 0.0);
    assert!(ScrollbarAxisMetrics::new(true, f64::NAN, 0.0).is_err());
}

#[test]
fn adjacent_drag_return_to_mirrored_position_keeps_final_fraction() {
    let mut shared = ScrollbarShared {
        vertical: ScrollbarAxisMetrics::new(true, 0.1, 0.0).unwrap(),
        ..ScrollbarShared::default()
    };

    assert!(shared.push_fraction_if_changed(Axis::Vertical, 0.75));
    assert!(shared.push_fraction_if_changed(Axis::Vertical, 0.0));

    let actions = shared.take_actions();
    assert_eq!(actions.len(), 1, "adjacent positions should coalesce");
    assert!(matches!(
        actions[0],
        ScrollbarPendingAction::SetFraction {
            axis: Axis::Vertical,
            fraction: 0.0,
        }
    ));
}

#[test]
fn fraction_suppression_requires_exact_current_or_adjacent_equality() {
    let mirrored = 0.5_f32;
    let next = f32::from_bits(mirrored.to_bits() + 1);
    assert!((next - mirrored).abs() < f32::EPSILON);
    let mirrored = f64::from(mirrored);
    let next = f64::from(next);
    let mut shared = ScrollbarShared {
        vertical: ScrollbarAxisMetrics::new(true, 0.1, mirrored).unwrap(),
        ..ScrollbarShared::default()
    };

    assert!(!shared.push_fraction_if_changed(Axis::Vertical, mirrored));
    assert!(shared.push_fraction_if_changed(Axis::Vertical, next));
    assert!(!shared.push_fraction_if_changed(Axis::Vertical, next));

    let actions = shared.take_actions();
    assert!(matches!(
        actions.as_slice(),
        [ScrollbarPendingAction::SetFraction {
            axis: Axis::Vertical,
            fraction,
        }] if *fraction == next
    ));
}

#[test]
fn action_barriers_prevent_fraction_suppression() {
    let barriers = [
        (
            "begin drag",
            ScrollbarPendingAction::BeginDrag {
                axis: Axis::Vertical,
            },
        ),
        (
            "page step",
            ScrollbarPendingAction::PageStep {
                axis: Axis::Vertical,
                direction: 1,
            },
        ),
        (
            "end drag",
            ScrollbarPendingAction::EndDrag {
                axis: Axis::Vertical,
            },
        ),
        (
            "other axis",
            ScrollbarPendingAction::SetFraction {
                axis: Axis::Horizontal,
                fraction: 0.75,
            },
        ),
    ];

    for (name, barrier) in barriers {
        let mut shared = ScrollbarShared {
            vertical: ScrollbarAxisMetrics::new(true, 0.1, 0.25).unwrap(),
            ..ScrollbarShared::default()
        };
        shared.push_action(barrier);

        assert!(
            shared.push_fraction_if_changed(Axis::Vertical, 0.25),
            "{name} must remain an ordering barrier",
        );
        assert!(matches!(
            shared.take_actions().as_slice(),
            [
                _,
                ScrollbarPendingAction::SetFraction {
                    axis: Axis::Vertical,
                    fraction: 0.25,
                }
            ]
        ));
    }
}

/// Build a vertical scroll view 200x200 over 300x2000 content
/// (always-visible scrollbar) with the given style, layout it, and
/// return the element ready for further introspection.
fn build_and_layout(style: ScrollbarStyle) -> (Environment, ScrollViewElement) {
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 2000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always)
        .scrollbar_style(style);
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` both measures the view and positions
    // its children, so the scrollbar slot receives its track-strip bounds
    // here (in `cached_child_bounds[slot]`, which `render` reads to know
    // where to translate before recursing into the scrollbar). The old
    // explicit `layout_children` pass is gone.
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );
    (env, element)
}

/// Top-level rect primitives only (the scroll view's clip-group for
/// content wraps everything content-side into a single
/// `Primitive::Group`, so the remaining flat rects are the
/// scrollbar's track + thumb).
fn top_level_rects(ctx: &RenderContext) -> Vec<&crate::render::RectPrimitive> {
    ctx.primitives()
        .iter()
        .filter_map(|p| match p {
            Primitive::Rect(r) => Some(r),
            _ => None,
        })
        .collect()
}

fn solid_fill(rect: &crate::render::RectPrimitive) -> Option<Color> {
    match rect.fill.as_ref()? {
        Paint::Solid(c) => Some(*c),
        _ => None,
    }
}

#[test]
fn default_style_emits_only_the_thumb_at_rest() {
    // Modern default: track is transparent at rest, so the
    // renderer's `is_visible()` guard filters its primitive out and
    // only the thumb reaches the GPU — exactly the "thumb-only at
    // rest" macOS overlay look.
    let style = ScrollbarStyle::default();
    let expected_thumb = style.thumb_color;

    let (_env, element) = build_and_layout(style);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let rects = top_level_rects(&ctx);
    assert_eq!(
        rects.len(),
        1,
        "expected only the thumb at rest under the modern default, got {rects:?}",
    );
    let fill = solid_fill(rects[0]).expect("thumb fill solid");
    assert_eq!(fill, expected_thumb);
}

#[test]
fn default_style_paints_track_when_active() {
    // Hover/drag brings the track in via the active wash color —
    // verify both primitives are emitted in that state. The render
    // path reads `strip_thickness` and `track_alpha` from the
    // shared mirror; in production those are driven by the parent
    // scroll view's animators, but the render-only test forces them
    // to their fully-hovered targets here.
    let style = ScrollbarStyle::default();
    let expected_track_active = style.track_color_active;
    let expected_thumb_active = style.thumb_color_active;

    let (_env, mut element) = build_and_layout(style.clone());
    element.shared.lock().drag_axis = Some(Axis::Vertical);
    // The animated visuals are driven through the animators — `render`
    // re-mirrors them into shared (paint-only fades, audit H9), so
    // forcing the mirror directly would be overwritten.
    element
        .scrollbar_strip_thickness
        .reset_to(style.thickness_expanded);
    element.scrollbar_track_alpha.reset_to(1.0);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let rects = top_level_rects(&ctx);
    assert_eq!(
        rects.len(),
        2,
        "expected track + thumb while dragging, got {rects:?}",
    );
    let colors: Vec<Color> = rects.iter().filter_map(|r| solid_fill(r)).collect();
    assert!(
        colors.contains(&expected_track_active),
        "active track color absent in {colors:?}",
    );
    assert!(
        colors.contains(&expected_thumb_active),
        "active thumb color absent in {colors:?}",
    );
}

#[test]
fn custom_thumb_color_propagates_to_render() {
    let style = ScrollbarStyle {
        thumb_color: Color::rgba(10, 200, 50, 255),
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let colors: Vec<Color> = top_level_rects(&ctx)
        .iter()
        .filter_map(|r| solid_fill(r))
        .collect();
    assert!(
        colors.contains(&Color::rgba(10, 200, 50, 255)),
        "custom thumb color missing from {colors:?}",
    );
}

#[test]
fn thumb_corner_radii_reach_the_primitive() {
    // Pick a thumb radius distinct from the default capsule track
    // radius so the find can only match the thumb's primitive.
    let style = ScrollbarStyle {
        thumb_corner_radii: CornerRadii::all(2.0),
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let rects = top_level_rects(&ctx);
    let with_radii = rects
        .iter()
        .find(|r| r.corner_radii == CornerRadii::all(2.0));
    assert!(
        with_radii.is_some(),
        "no top-level rect carried the thumb corner radii"
    );
}

#[test]
fn thumb_stroke_reaches_the_primitive() {
    let stroke = Stroke::new(Color::RED, 1.0);
    let style = ScrollbarStyle {
        thumb_stroke: Some(stroke),
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let rects = top_level_rects(&ctx);
    let with_stroke = rects.iter().find(|r| r.stroke == Some(stroke));
    assert!(
        with_stroke.is_some(),
        "no top-level rect carried the thumb stroke"
    );
}

#[test]
fn track_invisible_skips_track_primitive_but_keeps_thumb() {
    let style = ScrollbarStyle {
        track_visible: false,
        ..ScrollbarStyle::default()
    };
    let expected_thumb = style.thumb_color;

    let (_env, element) = build_and_layout(style);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    let rects = top_level_rects(&ctx);
    assert_eq!(rects.len(), 1, "expected only the thumb, got {rects:?}");
    let fill = solid_fill(rects[0]).expect("thumb fill solid");
    assert_eq!(fill, expected_thumb);
}

#[test]
fn thumb_inset_shrinks_drawn_thumb_rect_not_track_strip() {
    let inset = EdgeInsets::symmetric(2.0, 1.0);
    // Track only paints when hover or drag is active in the new
    // macOS-style scrollbar. Force the animated mirror to its
    // fully-hovered state so we observe both the track strip and
    // the inset thumb.
    let style = ScrollbarStyle {
        thumb_inset: inset,
        track_color_active: Color::rgba(0, 0, 0, 64),
        ..ScrollbarStyle::default()
    };
    let (_env, mut element) = build_and_layout(style.clone());
    element.shared.lock().hover_axis = Some(Axis::Vertical);
    // Animated visuals go through the animators — see
    // `default_style_paints_track_when_active`.
    element
        .scrollbar_strip_thickness
        .reset_to(style.thickness_expanded);
    element.scrollbar_track_alpha.reset_to(1.0);
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));

    // With strip_thickness pinned to thickness_expanded (12 px),
    // horizontal inset=2 shrinks the painted thumb to 12 - 2*2 = 8.
    // The track strip retains its full 12-px width.
    let rects = top_level_rects(&ctx);
    assert_eq!(rects.len(), 2);
    let strip_width = style.thickness_expanded;
    let track = rects
        .iter()
        .find(|r| (r.bounds.width() - strip_width).abs() < f32::EPSILON)
        .expect("track strip at full strip thickness");
    assert!((track.bounds.width() - strip_width).abs() < f32::EPSILON);
    let expected_thumb_width = strip_width - 2.0 * 2.0;
    let thumb = rects
        .iter()
        .find(|r| (r.bounds.width() - expected_thumb_width).abs() < f32::EPSILON)
        .expect("thumb shrunk by horizontal inset");
    assert!((thumb.bounds.width() - expected_thumb_width).abs() < f32::EPSILON);
}

#[test]
fn thumb_keeps_color_across_hover_transition() {
    // Hover should NOT change the thumb color. Only drag does.
    let style = ScrollbarStyle {
        thumb_color: Color::rgba(10, 10, 10, 255),
        thumb_color_active: Color::rgba(70, 70, 70, 255),
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);
    // Force the vertical axis into hover.
    element.shared.lock().hover_axis = Some(Axis::Vertical);

    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));
    let colors: Vec<Color> = top_level_rects(&ctx)
        .iter()
        .filter_map(|r| solid_fill(r))
        .collect();
    assert!(
        colors.contains(&Color::rgba(10, 10, 10, 255)),
        "rest thumb color should remain on hover, got {colors:?}"
    );
    assert!(
        !colors.contains(&Color::rgba(70, 70, 70, 255)),
        "drag color must not appear on hover, got {colors:?}"
    );
}

#[test]
fn drag_brightens_thumb_color() {
    let style = ScrollbarStyle {
        thumb_color: Color::rgba(10, 10, 10, 255),
        thumb_color_active: Color::rgba(70, 70, 70, 255),
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);
    {
        let mut shared = element.shared.lock();
        shared.hover_axis = Some(Axis::Vertical);
        shared.drag_axis = Some(Axis::Vertical);
    }
    let mut ctx = RenderContext::new();
    element.render(&mut ctx, Size::new(200.0, 200.0));
    let colors: Vec<Color> = top_level_rects(&ctx)
        .iter()
        .filter_map(|r| solid_fill(r))
        .collect();
    assert!(
        colors.contains(&Color::rgba(70, 70, 70, 255)),
        "active thumb color missing while dragging in {colors:?}"
    );
    assert!(
        !colors.contains(&Color::rgba(10, 10, 10, 255)),
        "rest color must not appear while dragging, got {colors:?}"
    );
}

#[test]
fn custom_thickness_propagates_to_track_bounds_and_hot_zone() {
    let style = ScrollbarStyle {
        thickness: 16.0,
        thickness_expanded: 20.0,
        ..ScrollbarStyle::default()
    };
    let (_env, element) = build_and_layout(style);

    // Track-bounds accessor now reports the hit-test hot-zone,
    // which always uses `thickness_expanded` so hover detection
    // stays stable across the strip animation.
    let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 200.0);
    let track = element.vertical_track_bounds(bounds).unwrap();
    assert!((track.width() - 20.0).abs() < f32::EPSILON);
    assert!((track.left() - 180.0).abs() < f32::EPSILON);

    // The hit-test hot-zone (the scrollbar slot's cached bounds)
    // also uses thickness_expanded — they must match the accessor.
    let slot = element.scrollbar_slot(Axis::Vertical).unwrap();
    let slot_bounds = element.cached_child_bounds()[slot];
    assert!((slot_bounds.width() - 20.0).abs() < f32::EPSILON);
}

#[test]
fn mid_drag_min_thumb_length_change_takes_effect_on_next_render() {
    // viewport=200, content=10000 → visible ratio = 0.02, so the
    // un-clamped thumb height is 200 * 0.02 = 4 px. The minimum
    // length floors it. We zero the inset and pin the track color
    // so the painted thumb height equals the conceptual thumb
    // height — this test is about `min_thumb_length`, not insets.
    let env = Environment::new();
    let _harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = _harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
    let view = ScrollView::new(RectView::new().fill(Color::BLACK).size(300.0, 10000.0))
        .scrollbar_visibility(ScrollbarVisibility::Always)
        .scrollbar_style(ScrollbarStyle {
            min_thumb_length: 20.0,
            thumb_inset: EdgeInsets::ZERO,
            track_color: Color::rgba(0, 0, 0, 64),
            ..ScrollbarStyle::default()
        });
    let mut element = view.build(&mut build_ctx);
    // layout-v2: single-pass `layout` positions the scrollbar slot too, so
    // `render` can read its cached bounds without a separate `layout_children`.
    Element::layout(
        &mut element,
        crate::layout::BoxConstraints::tight(Size::new(200.0, 200.0)),
        &mut layout_ctx,
    );

    // First render at min=20 → thumb height clamps to 20.
    let mut ctx1 = RenderContext::new();
    element.render(&mut ctx1, Size::new(200.0, 200.0));
    let thumb_h1 = top_level_rects(&ctx1)
        .iter()
        .map(|r| r.bounds.height())
        .find(|h| (h - 200.0).abs() > f32::EPSILON) // skip track
        .expect("thumb primitive");
    assert!(
        (thumb_h1 - 20.0).abs() < 1.0,
        "expected ~20 px thumb at min=20, got {thumb_h1}"
    );

    // Mutate shared.style mid-drag (simulating a theme swap) and
    // render again — the render path reads shared.style so it must
    // pick up the new floor.
    element.shared.lock().style.min_thumb_length = 80.0;
    let mut ctx2 = RenderContext::new();
    element.render(&mut ctx2, Size::new(200.0, 200.0));
    let thumb_h2 = top_level_rects(&ctx2)
        .iter()
        .map(|r| r.bounds.height())
        .find(|h| (h - 200.0).abs() > f32::EPSILON)
        .expect("thumb primitive after style change");
    assert!(
        (thumb_h2 - 80.0).abs() < 1.0,
        "render path did not pick up mid-drag min_thumb_length change: {thumb_h2}"
    );
}
