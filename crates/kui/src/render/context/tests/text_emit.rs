use super::super::*;
use crate::environment::Environment;
use crate::layout::{Align2, Size};
use crate::style::TextStyle;
use crate::text::TextMeasurer;

/// Build a context whose environment carries a `TextMeasurer`, mirroring
/// how `window_task` injects one for real renders.
fn ctx_with_measurer() -> (RenderContext, TextMeasurer) {
    let measurer = TextMeasurer::new();
    let mut env = Environment::new();
    env.insert(measurer.clone());
    let mut ctx = RenderContext::new();
    ctx.set_environment(&env);
    (ctx, measurer)
}

#[test]
fn measure_text_without_measurer_returns_zero() {
    // A bare context's environment carries no `TextMeasurer`, so the
    // documented fallback applies: `measure_text` reports `Size::ZERO`.
    let ctx = RenderContext::new();
    assert_eq!(
        ctx.measure_text("Hello", &TextStyle::default(), None),
        Size::ZERO
    );
}

#[test]
fn test_render_context_draw_text() {
    let mut ctx = RenderContext::new();
    ctx.draw_text("Hello", Point::new(10.0, 20.0), &TextStyle::default());
    assert_eq!(ctx.len(), 1);
}

#[test]
fn measure_text_matches_text_measurer() {
    let (ctx, measurer) = ctx_with_measurer();
    let style = TextStyle::default();

    let actual = ctx.measure_text("Hello", &style, None);
    let expected = measurer.measure("Hello", &style, None);

    assert_eq!(actual, expected);
}

#[test]
fn measure_text_longer_string_is_wider() {
    let (ctx, _measurer) = ctx_with_measurer();
    let style = TextStyle::default();

    let short = ctx.measure_text("Hi", &style, None);
    let long = ctx.measure_text("Hello, World!", &style, None);

    assert!(long.width > short.width);
}

#[test]
fn draw_text_runs_emits_one_primitive_per_run() {
    let (mut ctx, _measurer) = ctx_with_measurer();
    let runs = vec![
        ("12:34:56".to_string(), TextStyle::default()),
        (" 100.25".to_string(), TextStyle::default().font_size(18.0)),
    ];

    ctx.draw_text_runs(&runs, Point::new(10.0, 20.0));

    assert_eq!(ctx.len(), 2);
    assert!(
        ctx.primitives()
            .iter()
            .all(|p| matches!(p, Primitive::Text(_)))
    );
}

#[test]
fn draw_text_runs_advances_x_by_first_run_width() {
    let (mut ctx, _measurer) = ctx_with_measurer();
    let first_style = TextStyle::default();
    let second_style = TextStyle::default().font_size(18.0);
    let runs = vec![
        ("12:34:56".to_string(), first_style.clone()),
        (" 100.25".to_string(), second_style),
    ];
    let origin = Point::new(10.0, 20.0);

    let first_width = ctx.measure_text("12:34:56", &first_style, None).width;
    ctx.draw_text_runs(&runs, origin);

    let Primitive::Text(first) = &ctx.primitives()[0] else {
        panic!("expected first text primitive");
    };
    let Primitive::Text(second) = &ctx.primitives()[1] else {
        panic!("expected second text primitive");
    };

    // First run starts at the origin; the two share the origin baseline.
    assert_eq!(first.position, origin);
    assert_eq!(second.position.y, origin.y);
    // Second run's x-origin is advanced by the first run's measured width.
    assert!(
        (second.position.x - (origin.x + first_width)).abs() < 0.01,
        "second.x = {}, expected {}",
        second.position.x,
        origin.x + first_width,
    );
}

#[test]
fn draw_text_runs_preserves_per_run_style_and_left_anchors() {
    let (mut ctx, _measurer) = ctx_with_measurer();
    let runs = vec![
        ("ns".to_string(), TextStyle::default().font_size(11.0)),
        ("px".to_string(), TextStyle::default().font_size(22.0)),
    ];

    ctx.draw_text_runs(&runs, Point::new(0.0, 0.0));

    let Primitive::Text(first) = &ctx.primitives()[0] else {
        panic!("expected first text primitive");
    };
    let Primitive::Text(second) = &ctx.primitives()[1] else {
        panic!("expected second text primitive");
    };
    // Each run keeps its own font size.
    assert_eq!(first.style.font_size, 11.0);
    assert_eq!(second.style.font_size, 22.0);
    // Runs are left-anchored horizontally so x-origins chain by width.
    assert_eq!(first.style.align.horizontal, crate::layout::Align::Min);
    assert_eq!(second.style.align.horizontal, crate::layout::Align::Min);
}

#[test]
fn draw_text_runs_empty_emits_nothing() {
    let (mut ctx, _measurer) = ctx_with_measurer();
    ctx.draw_text_runs(&[], Point::new(5.0, 5.0));
    assert!(ctx.is_empty());
}

#[test]
fn transformed_draw_text_scales_style_metrics() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    let style = TextStyle::default().font_size(12.0).letter_spacing(1.25);

    ctx.with_transform(Transform2D::scale_uniform(2.0), |ctx| {
        ctx.draw_text("Hello", Point::new(10.0, 20.0), &style);
    });

    let Primitive::Text(text) = &ctx.primitives()[0] else {
        panic!("expected text primitive");
    };
    // C1 Phase 5(Text): position + style stored in LOCAL CSS points;
    // transform carries the scale, applied at consumption time.
    assert_eq!(text.position, Point::new(10.0, 20.0));
    assert_eq!(text.style.font_size, 12.0);
    assert_eq!(text.style.letter_spacing, 1.25);
    assert_eq!(text.transform, Transform2D::scale_uniform(2.0));
    assert_eq!(text.world_position(), Point::new(20.0, 40.0));
}

#[test]
fn test_render_context_text_empty_culled() {
    let mut ctx = RenderContext::new();
    ctx.draw_text("", Point::ZERO, &TextStyle::default());
    assert!(ctx.is_empty());
}

#[test]
fn test_render_context_draw_text_in_rect() {
    let mut ctx = RenderContext::new();
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
    let style = TextStyle::new().align(Align2::CENTER_CENTER);
    ctx.draw_text_in_rect("Hello", bounds, &style);
    assert_eq!(ctx.len(), 1);
}

#[test]
fn transformed_draw_text_in_rect_scales_style_and_bounds() {
    use crate::layout::Transform2D;

    let mut ctx = RenderContext::new();
    let bounds = Rect::from_xywh(4.0, 8.0, 100.0, 50.0);
    let style = TextStyle::default()
        .font_size(13.0)
        .letter_spacing(0.5)
        .overflow(crate::style::TextOverflow::Visible);

    ctx.with_transform(Transform2D::scale_uniform(2.0), |ctx| {
        ctx.draw_text_in_rect("Hello", bounds, &style);
    });

    let Primitive::Text(text) = &ctx.primitives()[0] else {
        panic!("expected text primitive");
    };
    // C1 Phase 5(Text): position + style + max_width + bounds_height stored
    // in LOCAL CSS points; transform carries the scale. World-equivalent
    // values are derived at consumption time by combining the transform.
    assert_eq!(text.position, Point::new(4.0, 8.0));
    assert_eq!(text.style.font_size, 13.0);
    assert_eq!(text.style.letter_spacing, 0.5);
    assert_eq!(text.max_width, Some(100.0));
    assert_eq!(text.bounds_height, Some(50.0));
    assert_eq!(text.transform, Transform2D::scale_uniform(2.0));
    assert_eq!(text.world_position(), Point::new(8.0, 16.0));
}

#[test]
fn text_in_rect_clips_by_default() {
    let mut ctx = RenderContext::new();
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);

    ctx.draw_text_in_rect("Hello", bounds, &TextStyle::default());
    let primitives = ctx.into_primitives();

    let Primitive::Group(group) = &primitives[0] else {
        panic!("clipped text should be wrapped in a group");
    };
    assert_eq!(group.clip, Some(bounds));
    assert!(matches!(group.primitives.as_slice(), [Primitive::Text(_)]));
}

#[test]
fn visible_text_in_rect_does_not_clip() {
    let mut ctx = RenderContext::new();
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
    let style = TextStyle::default().overflow(crate::style::TextOverflow::Visible);

    ctx.draw_text_in_rect("Hello", bounds, &style);
    let primitives = ctx.into_primitives();

    assert!(matches!(primitives.as_slice(), [Primitive::Text(_)]));
}

#[test]
fn test_render_context_draw_text_in_rect_empty() {
    let mut ctx = RenderContext::new();
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
    ctx.draw_text_in_rect("", bounds, &TextStyle::default());
    assert!(ctx.is_empty());
}

/// Per-frame allocation budget for `draw_text_in_rect` on a repeating
/// `&str` + `&TextStyle` pair.
///
/// The original implementation built `TextPrimitive::content: String` via
/// `content.into()` and deep-cloned `TextPrimitive::style: TextStyle` (which
/// owns an inner `font_family: Option<String>`) on every call. For repeat
/// callers — axis ticks, scrub labels, status text — the pair is
/// process-stable but allocated freshly each frame. dhat-heap attributed
/// this site as #4 hot in the sub-ms-followup baseline.
///
/// The fix switches `content` to `Arc<str>` and `style` to `Arc<TextStyle>`.
/// Repeat callers pay, per call:
///
/// 1. one `Arc::from(&str)` for the content (the `&str → Arc<str>`
///    dedupe is a follow-up — would need an LRU cache at the emitter);
/// 2. one clip-group children `Vec` — the default style clips
///    (`TextOverflow::Clip`), so every call wraps its primitive via
///    `pop_clip`, and all 100 groups are alive simultaneously in this
///    single frame, beyond what the scratch pool (refilled only at
///    `clear`, capped at `CLIP_SCRATCH_POOL_CAP`) can cover.
///
/// `style.clone()` contributes nothing per call: the emitter's
/// single-entry style memo collapses it to an equality check +
/// refcount bump, and `TextPrimitive::new` shares a static default
/// style instead of allocating one to throw away.
///
/// Live guard (audit E7): kui's lib-test binary installs the counting
/// allocator and the delta is thread-local. Measured baseline is 219
/// allocs (2/call + amortized buffer growth). Known regression
/// signatures clear the budget by a wide margin: restoring the
/// per-call deep `TextStyle` clone (`font_family: String` +
/// `Arc::new`) adds +2/call (≈ 419); restoring the discarded
/// default-style `Arc::new` in `TextPrimitive::new` adds +1/call
/// (≈ 319).
#[test]
fn draw_text_in_rect_steady_state_alloc_budget() {
    use crate::alloc_counter::AllocSnapshot;

    const CALLS: usize = 100;
    let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 50.0);
    // Use a font_family-bearing style so the deep clone has work to do
    // pre-fix; post-fix the work is a single `Arc::clone` refcount bump.
    let style = TextStyle::default()
        .font_family("JetBrainsMono Nerd Font")
        .font_size(12.0);

    let mut ctx = RenderContext::new();
    // Warm one call so the primitive vec capacity grows before the
    // measured loop; the per-call ask is just the text-primitive work.
    ctx.draw_text_in_rect("12:34:56", bounds, &style);
    ctx.clear();

    let before = AllocSnapshot::current_thread();
    for _ in 0..CALLS {
        ctx.draw_text_in_rect("12:34:56", bounds, &style);
    }
    let delta = AllocSnapshot::current_thread().delta_since(before);

    // Budget: one Arc::from(&str) + one clip-group children Vec per
    // call (see the doc comment's breakdown; measured baseline 219),
    // plus amortized buffer-doubling overhead. The nearest regression
    // signature — restoring TextPrimitive::new's discarded default
    // Arc — lands at ≈ 319, well past the budget.
    let budget = 2 * CALLS + 40;
    assert!(
        delta.allocs <= budget,
        "{CALLS} repeat draw_text_in_rect calls must allocate at most \
         {budget} times (one Arc<str> + one clip-group children Vec per \
         call + small overhead); got {}. A regression that restores the \
         per-call deep TextStyle clone (font_family: String), the \
         discarded default-style Arc, or per-call String content will \
         push this past the budget.",
        delta.allocs,
    );
}
