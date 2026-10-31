use super::super::*;
use crate::interaction::ElementId;
use crate::render::PrimitiveScope;

#[test]
fn test_render_context_fill_rect() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Color::RED);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn render_context_records_root_primitive_ids() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);

    let ids = ctx.primitive_ids();

    assert_eq!(ids.len(), 2);
    assert_eq!(ids[0].scope(), PrimitiveScope::Root);
    assert_eq!(ids[0].local_key(), 0);
    assert_eq!(ids[1].local_key(), 1);
}

#[test]
fn render_context_records_element_scoped_ids() {
    let mut ctx = RenderContext::new();
    let first = ElementId::new();
    let second = ElementId::new();

    ctx.with_element_scope(first, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });
    ctx.with_element_scope(second, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });

    let ids = ctx.primitive_ids();

    assert_eq!(ids[0].scope(), PrimitiveScope::Element(first));
    assert_eq!(ids[0].local_key(), 0);
    assert_eq!(ids[1].scope(), PrimitiveScope::Element(second));
    assert_eq!(ids[1].local_key(), 0);
}

#[test]
fn render_context_explicit_primitive_key_is_stable_across_position_changes() {
    let mut first = RenderContext::new();
    first.with_primitive_key(10, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });
    first.with_primitive_key(20, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });

    let mut second = RenderContext::new();
    second.with_primitive_key(20, |ctx| {
        ctx.fill_rect(Rect::from_xywh(20.0, 0.0, 10.0, 10.0), Color::GREEN);
    });
    second.with_primitive_key(10, |ctx| {
        ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    });

    assert_eq!(first.primitive_ids()[0], second.primitive_ids()[1]);
    assert_eq!(first.primitive_ids()[1], second.primitive_ids()[0]);
}

#[test]
fn test_render_context_multiplies_opacity_from_index() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::RED);
    let start = ctx.primitive_count();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0), Color::WHITE);

    ctx.multiply_opacity_from(start, 0.5);

    let [Primitive::Rect(first), Primitive::Rect(second)] = ctx.primitives() else {
        panic!("expected two rects");
    };
    assert_eq!(first.fill, Some(crate::style::Paint::Solid(Color::RED)));
    assert_eq!(
        second.fill,
        Some(crate::style::Paint::Solid(Color::rgba(255, 255, 255, 127)))
    );
}

#[test]
fn test_render_context_transparent_culled() {
    let mut ctx = RenderContext::new();
    ctx.fill_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_stroke_rect() {
    let mut ctx = RenderContext::new();
    ctx.stroke_rect(
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        Stroke::new(Color::WHITE, 2.0),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_stroke_none_culled() {
    let mut ctx = RenderContext::new();
    ctx.stroke_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), Stroke::NONE);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_draw_rect() {
    let mut ctx = RenderContext::new();
    ctx.draw_rect(
        Rect::from_xywh(0.0, 0.0, 100.0, 50.0),
        &BoxStyle::new().fill(Color::RED),
    );
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_draw_rect_invisible() {
    let mut ctx = RenderContext::new();
    ctx.draw_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), &BoxStyle::new());
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_rounded_rect() {
    let mut ctx = RenderContext::new();
    ctx.fill_rounded_rect(Rect::from_xywh(0.0, 0.0, 100.0, 50.0), 8.0, Color::BLUE);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_circle() {
    let mut ctx = RenderContext::new();
    ctx.fill_circle(Point::new(50.0, 50.0), 25.0, Color::GREEN);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_circle_transparent() {
    let mut ctx = RenderContext::new();
    ctx.fill_circle(Point::new(50.0, 50.0), 25.0, Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_stroke_circle() {
    let mut ctx = RenderContext::new();
    ctx.stroke_circle(Point::new(50.0, 50.0), 25.0, Stroke::new(Color::WHITE, 1.0));
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_stroke_circle_none() {
    let mut ctx = RenderContext::new();
    ctx.stroke_circle(Point::new(50.0, 50.0), 25.0, Stroke::NONE);
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_fill_ellipse() {
    let mut ctx = RenderContext::new();
    ctx.fill_ellipse(Point::new(50.0, 50.0), 30.0, 20.0, Color::YELLOW);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn test_render_context_fill_ellipse_transparent() {
    let mut ctx = RenderContext::new();
    ctx.fill_ellipse(Point::new(50.0, 50.0), 30.0, 20.0, Color::TRANSPARENT);
    assert!(ctx.is_empty());
}

// === Blurred outset shadow: pooled child buffer ===

/// A panel box with a blurred drop shadow, the shape a tooltip or a popup
/// draws on every frame it is shown.
fn blurred_shadow_box_style() -> BoxStyle {
    BoxStyle::new()
        .fill(Color::WHITE)
        .corner_radius(6.0)
        .shadow(Shadow::drop(0.0, 4.0, 12.0, Color::rgba(0, 0, 0, 90)).with_spread(2.0))
}

/// Steady-state allocation guard for a box with a blurred outset shadow.
///
/// The shadow's blur group takes its one-child buffer from
/// `clip_scratch_pool` and `clear` hands it back, so once the pool is warm
/// a frame that draws the box allocates nothing. A fresh `vec![inner]` per
/// render cost one allocation per blurred shadow per frame, and since
/// `clear` reclaims every group's buffer, the pool also grew by one buffer
/// per frame until it reached `CLIP_SCRATCH_POOL_CAP`.
#[test]
fn blurred_outset_shadow_steady_frames_allocate_nothing() {
    use crate::alloc_counter::AllocSnapshot;

    const FRAMES: usize = 128;
    let bounds = Rect::from_xywh(40.0, 30.0, 120.0, 40.0);
    let style = blurred_shadow_box_style();
    let mut ctx = RenderContext::new();

    // Warm-up: the first frame allocates the primitive buffers, the
    // shadow's child buffer and the pool's own storage.
    for _ in 0..4 {
        ctx.draw_rect(bounds, &style);
        ctx.clear();
    }
    let pool_len = ctx.clip_scratch_pool.len();

    let before = AllocSnapshot::current_thread();
    for _ in 0..FRAMES {
        ctx.draw_rect(bounds, &style);
        ctx.clear();
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "{FRAMES} warm frames of a box with a blurred shadow must not \
         allocate; got {delta:?}. The shadow's blur group must take its \
         child buffer from the scratch pool."
    );
    assert_eq!(
        ctx.clip_scratch_pool.len(),
        pool_len,
        "the scratch pool must not grow while the frames are steady"
    );
}

/// A shadowed box outside the clip is culled on every frame. Its blur group
/// never reaches the primitive list, so `clear` cannot reclaim its buffer;
/// the emitter hands it back to the pool itself. Without that, the culled
/// shadow would take one pooled buffer per frame and the clip group drawn
/// after it would allocate a fresh one.
#[test]
fn culled_blurred_outset_shadow_keeps_the_pool_and_allocates_nothing() {
    use crate::alloc_counter::AllocSnapshot;

    const FRAMES: usize = 128;
    let viewport = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);
    let visible = Rect::from_xywh(10.0, 10.0, 50.0, 20.0);
    let off_screen = Rect::from_xywh(1000.0, 1000.0, 120.0, 40.0);
    let style = blurred_shadow_box_style();
    let frame = |ctx: &mut RenderContext| {
        ctx.push_clip(viewport);
        ctx.draw_rect(off_screen, &style);
        ctx.fill_rect(visible, Color::RED);
        ctx.pop_clip();
        assert_eq!(ctx.len(), 1, "only the clip group survives the cull");
        ctx.clear();
    };
    let mut ctx = RenderContext::new();

    for _ in 0..4 {
        frame(&mut ctx);
    }
    let pool_len = ctx.clip_scratch_pool.len();

    let before = AllocSnapshot::current_thread();
    for _ in 0..FRAMES {
        frame(&mut ctx);
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    assert_eq!(
        delta.allocs, 0,
        "{FRAMES} warm frames with a culled blurred shadow must not \
         allocate; got {delta:?}. A culled shadow must return its pooled \
         buffer."
    );
    assert_eq!(
        ctx.clip_scratch_pool.len(),
        pool_len,
        "a culled shadow must not drain the scratch pool"
    );
}

/// The pooled child buffer changes where the blur group's children live,
/// not what is drawn. Every frame emits the blur group a fresh
/// `vec![inner]` produced: one inner rect at the shadow's world-space
/// outset bounds with the spread-inflated radii. That holds for a new
/// buffer (cold pool), a recycled one (warm pool) and one a culled shadow
/// handed back earlier in the same frame.
#[test]
fn blurred_outset_shadow_emits_the_same_blur_group_from_a_pooled_buffer() {
    let bounds = Rect::from_xywh(10.0, 20.0, 100.0, 40.0);
    let style = blurred_shadow_box_style();
    let transform = Transform2D::translate(5.0, 7.0);
    // The box lands at (15, 27, 100, 40) in world space; the shadow moves
    // it by its (0, 4) offset and grows it by its 2 px spread on every
    // side, and the 6 px corner radius grows by the spread too.
    let expected = Primitive::blur_group(
        vec![Primitive::Rect(
            crate::render::RectPrimitive::new(Rect::from_xywh(13.0, 29.0, 104.0, 44.0))
                .fill(Color::rgba(0, 0, 0, 90))
                .corner_radii(CornerRadii::all(8.0)),
        )],
        12.0,
    );
    let viewport = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);
    let off_screen = Rect::from_xywh(1000.0, 1000.0, 100.0, 40.0);
    let mut ctx = RenderContext::new();

    for frame in 0..4 {
        ctx.push_clip(viewport);
        // From frame 2 on, a box outside the clip is drawn first: its
        // shadow is culled and the visible shadow below reuses its buffer.
        if frame >= 2 {
            ctx.draw_rect(off_screen, &style);
        }
        ctx.with_transform(transform, |ctx| ctx.draw_rect(bounds, &style));
        ctx.pop_clip();

        let [Primitive::Group(clip_group)] = ctx.primitives() else {
            panic!(
                "frame {frame}: expected one clip group, got {:?}",
                ctx.primitives()
            );
        };
        let [shadow, Primitive::Rect(_)] = clip_group.primitives.as_slice() else {
            panic!(
                "frame {frame}: expected the shadow then the box, got {:?}",
                clip_group.primitives
            );
        };
        assert_eq!(
            shadow, &expected,
            "frame {frame}: the blurred shadow must emit the same blur group \
             around the same single inner rect"
        );
        ctx.clear();
    }
}
