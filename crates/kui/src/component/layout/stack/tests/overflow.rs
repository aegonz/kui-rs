//! Overflow behavior (`StackOverflowBehavior::{Visible, Shrink}`):
//! proportional non-flexible shrink, `min_main_size` floor, cache
//! invalidation on policy change, and recompute on a narrower re-layout
//! (layout-v2 single pass; formerly bounds-driven via `layout_children`).

use super::support::*;

// ---------------------------------------------------------------------------
// Overflow behavior (Phase A2): `.overflow_shrink()` proportionally shrinks
// non-flexible children when their natural sum exceeds the available main
// axis. With `Visible` (default), children retain their natural widths and
// overflow.
// ---------------------------------------------------------------------------

#[test]
fn overflow_visible_lets_children_overflow_parent() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    // Total natural width = 360 > available 200 → overflow.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 50.0)),
        &mut ctx,
    );

    // With `Visible` (default), each child keeps its natural width.
    assert_eq!(stack.child_sizes[0].width, 120.0);
    assert_eq!(stack.child_sizes[1].width, 120.0);
    assert_eq!(stack.child_sizes[2].width, 120.0);
}

#[test]
fn overflow_shrink_squeezes_non_flexible_children_proportionally() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center)
            .with_overflow(StackOverflowBehavior::Shrink),
        children,
    );

    // Total natural width = 360; available = 200 → deficit = 160.
    // All children have equal shrink room (120 each), so each loses 160/3 ≈ 53.33.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 50.0)),
        &mut ctx,
    );

    let expected = 200.0 / 3.0;
    for (i, child) in stack.child_sizes.iter().enumerate() {
        assert!(
            (child.width - expected).abs() < 0.5,
            "child {i} should shrink to ~{expected:.1}, got {:.1}",
            child.width,
        );
    }
}

#[test]
fn overflow_shrink_no_op_when_children_fit() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(40.0, 30.0),
        make_fixed_element(40.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center)
            .with_overflow(StackOverflowBehavior::Shrink),
        children,
    );

    // Total natural width = 80; available = 200 → no shrink needed.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 50.0)),
        &mut ctx,
    );
    assert_eq!(stack.child_sizes[0].width, 40.0);
    assert_eq!(stack.child_sizes[1].width, 40.0);
}

#[test]
fn overflow_shrink_respects_min_main_size_floor() {
    // Element that reports a minimum main-axis size of 60.
    struct FloorElement {
        natural: f32,
        floor: f32,
        id: ElementId,
    }
    impl Element for FloorElement {
        fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
            let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
            let main = match width_proposal {
                SizeConstraint::Exact(v) => v.max(self.floor),
                SizeConstraint::AtMost(v) => v.min(self.natural).max(self.floor),
                SizeConstraint::Unconstrained => self.natural,
            };
            Size::new(main, 30.0)
        }
        fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
        fn element_id(&self) -> ElementId {
            self.id
        }
        fn min_main_size(&self, axis: Axis) -> Option<f32> {
            match axis {
                Axis::Horizontal => Some(self.floor),
                Axis::Vertical => None,
            }
        }
    }

    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children: Vec<ElementNode> = (0..3)
        .map(|_| {
            ElementNode::new(FloorElement {
                natural: 120.0,
                floor: 60.0,
                id: ElementId::new(),
            })
        })
        .collect();
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center)
            .with_overflow(StackOverflowBehavior::Shrink),
        children,
    );

    // Bound width = 100, well below 3 × 60 = 180. Every child shrinks to
    // its floor; the stack still overflows by 80px (visible overflow).
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(100.0, 50.0)),
        &mut ctx,
    );
    for child in &stack.child_sizes {
        assert!(
            (child.width - 60.0).abs() < 0.5,
            "every child should pin at its 60px floor, got {:.1}",
            child.width,
        );
    }
}

// ---------------------------------------------------------------------------
// Clip overflow (Task 8): `StackOverflowBehavior::Clip` wraps the children's
// render in a clip group bounded by the stack's own (clamped) size, so a
// child whose laid-out extent exceeds the container paints nothing outside
// it. Opt-in only — `Visible` (default) emits no clip group.
// ---------------------------------------------------------------------------

/// Walk the primitive stream and return the clip rect of the first
/// [`Primitive::Group`](crate::render::Primitive) that carries one.
fn first_clip_rect(primitives: &[crate::render::Primitive]) -> Option<Rect> {
    primitives.iter().find_map(|prim| match prim {
        crate::render::Primitive::Group(group) => group.clip,
        _ => None,
    })
}

/// Fixed-size child that actually paints a rect on `render`. `pop_clip`
/// only emits a `clipped_group` when the closure produced at least one
/// primitive, so the clip-introspection tests need painting children
/// (the bare `FixedSizeElement` renders nothing).
struct PaintingElement {
    size: Size,
    id: ElementId,
}

impl Element for PaintingElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(self.size)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        ctx.fill_rect(Rect::new(Point::ZERO, size), crate::style::Color::RED);
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn make_painting_element(width: f32, height: f32) -> ElementNode {
    ElementNode::new(PaintingElement {
        size: Size::new(width, height),
        id: ElementId::new(),
    })
}

#[test]
fn clip_overflow_wraps_children_in_clip_group() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    // Three 300px-wide children = 900px natural; the stack is clamped to a
    // 596px Exact main axis, so the children overflow and Clip must wrap.
    let children = vec![
        make_painting_element(300.0, 40.0),
        make_painting_element(300.0, 40.0),
        make_painting_element(300.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center)
            .with_overflow(StackOverflowBehavior::Clip),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Exact(596.0), SizeConstraint::Exact(40.0)),
        &mut ctx,
    );
    // layout-v2: single-pass `layout` already arranged the children; the old
    // `layout_children` placement step is gone. Render uses the cached positions.
    let mut rctx = RenderContext::new();
    Element::render(&stack, &mut rctx, size);

    let clip = first_clip_rect(rctx.primitives())
        .expect("Clip overflow must emit a clip group wrapping the children");
    assert_eq!(
        clip,
        Rect::new(Point::ZERO, size),
        "clip rect must equal the stack's clamped bounds",
    );
}

#[test]
fn visible_overflow_emits_no_clip_group() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    // Same overflowing geometry (painting children, so the absence of a
    // clip group is meaningful and not just empty output), but the default
    // `Visible` policy: children paint outside the bounds unclipped.
    let children = vec![
        make_painting_element(300.0, 40.0),
        make_painting_element(300.0, 40.0),
        make_painting_element(300.0, 40.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Exact(596.0), SizeConstraint::Exact(40.0)),
        &mut ctx,
    );
    // layout-v2: single-pass `layout` already arranged the children; the old
    // `layout_children` placement step is gone. Render uses the cached positions.
    let mut rctx = RenderContext::new();
    Element::render(&stack, &mut rctx, size);

    assert!(
        first_clip_rect(rctx.primitives()).is_none(),
        "Visible overflow must not wrap children in a clip group",
    );
}

#[test]
fn overflow_change_invalidates_layout_cache() {
    // Swap `overflow` between Visible and Shrink and confirm
    // `update_layout` reports a change so the layout cache rerolls.
    let mut layout = StackLayout::horizontal(0.0, VerticalAlignment::Center);
    let mut stack = StackElement::new(layout, vec![make_fixed_element(50.0, 30.0)]);
    assert!(!stack.update_layout(layout), "no-op update reports false");

    layout = layout.with_overflow(StackOverflowBehavior::Shrink);
    assert!(
        stack.update_layout(layout),
        "swapping overflow policy must report a change",
    );
}

// ---------------------------------------------------------------------------
// Reactive rebuild (Phase A3): when the parent re-lays the stack under a
// main-axis constraint that disagrees with the previous pass, the stack must
// re-run `compute_layout` against the new constraint rather than place
// children using stale natural sizes from a wider previous pass. This is what
// makes the `harness_tab_select_click_updates_window_selected_tab` flow_test
// pass.
//
// layout-v2: the legacy two-phase `layout_children(bounds)` recompute is gone;
// the single-pass `layout` re-runs the shrink squeeze on every fresh
// constraint. We re-lay the stack under a narrower Exact constraint to model
// the same reactive-rebuild shrink.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Default-shrinkable text: a plain `TextView` inside a *bounded* stack must
// be compressed to the remaining main-axis space (Pass 4) — wrapping,
// ellipsizing, or clipping per its own `TextStyle` — instead of keeping its
// natural single-line width and painting outside the container (the
// date-picker side-panel bug). The compression re-proposal must also leave
// the cross axis loose so wrapped text can grow taller.
// ---------------------------------------------------------------------------

/// Build a real `TextElement` (with environment defaults) as a stack child.
fn make_text_element(env: &Environment, content: &str) -> ElementNode {
    use crate::component::traits::View;
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(env);
    let element = crate::component::primitives::TextView::new(content)
        .font_size(11.0)
        .build(&mut build_ctx);
    ElementNode::new(element)
}

/// Environment carrying a real `TextMeasurer` so `TextElement::layout`
/// exercises true shaping (wrap + ellipsis) rather than the estimate path.
fn env_with_text_measurer() -> Environment {
    let mut env = Environment::new();
    env.insert(crate::text::TextMeasurer::new());
    env
}

/// Fill-like element: adopts whatever bounded main extent it is given
/// (like `Frame::Fill` wrapping shrink-to-fit content), but reports a wide
/// natural size when measured unconstrained. Models the date-picker's
/// `.fill_width()` right column whose inner text is naturally wider than
/// the popover.
struct WideContentFillElement {
    natural: Size,
    id: ElementId,
}

impl Element for WideContentFillElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width = match axis_constraint(constraints.min.width, constraints.max.width) {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => self.natural.width,
        };
        Size::new(width, self.natural.height)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn flexibility(&self) -> Flexibility {
        Flexibility::Expandable
    }

    fn wants_fill(&self, axis: Axis) -> bool {
        axis == Axis::Horizontal
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

#[test]
fn bounded_hstack_caps_expandable_allocation_to_remaining_space() {
    // [fixed 318 | fill with 548-wide natural content] in a 560 bound —
    // the date-picker popover shape. The fill child claims the REMAINING
    // 242px; its over-wide natural content must not inflate the claim
    // past the bound (that dragged the whole right column 307px out of
    // the popover).
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(318.0, 274.0),
        ElementNode::new(WideContentFillElement {
            natural: Size::new(548.0, 274.0),
            id: ElementId::new(),
        }),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Top),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(SizeConstraint::Exact(560.0), SizeConstraint::AtMost(400.0)),
        &mut ctx,
    );

    assert!(
        (stack.child_sizes[1].width - 242.0).abs() < 0.5,
        "fill child should be capped to the remaining 242px, got {}",
        stack.child_sizes[1].width,
    );
    assert!(size.width <= 560.5);
    let total: f32 = stack.child_sizes.iter().map(|s| s.width).sum();
    assert!(total <= 560.5, "children must fit the bound, got {total}");
}

#[test]
fn bounded_hstack_compresses_default_text_to_fit() {
    let env = env_with_text_measurer();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // 8px chip + 6px spacing + long text, like a date-picker event row.
    let children = vec![
        make_fixed_element(8.0, 8.0),
        make_text_element(&env, "U.S. International Trade in Goods and Services"),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(6.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(180.0, 400.0)),
        &mut ctx,
    );

    // The text child is re-proposed the remaining main-axis space instead
    // of keeping its natural (much wider) single-line width...
    let remaining = 180.0 - 8.0 - 6.0;
    assert!(
        stack.child_sizes[1].width <= remaining + 0.5,
        "text should compress to the remaining {remaining}px, got {}",
        stack.child_sizes[1].width,
    );
    // ...so the laid-out row extends past neither its own bounds nor the bound.
    assert!(size.width <= 180.5);
}

#[test]
fn compressed_text_wraps_taller_instead_of_clamping_cross() {
    let env = env_with_text_measurer();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(8.0, 8.0),
        make_text_element(&env, "U.S. International Trade in Goods and Services"),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(6.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(180.0, 400.0)),
        &mut ctx,
    );

    // Default style has unlimited max_lines: compressed to ~166px the text
    // must WRAP (cross re-proposal stays loose), not get pinned to its
    // pre-compression single-line height.
    let single_line_height = 11.0 * 1.4;
    assert!(
        stack.child_sizes[1].height > single_line_height + 1.0,
        "compressed text should wrap taller than one line, got {}",
        stack.child_sizes[1].height,
    );
    // The stack's cross size follows the wrapped text.
    assert!(size.height >= stack.child_sizes[1].height - 0.5);
}

// ---------------------------------------------------------------------------
// Pass-4 compression (`compress_overflow`, audit H2): every child whose
// cached size the compression loop patched must receive a FINAL
// `layout_child` call at `Exact(new_main)` — including children that hit
// their min-size floor and leave the shrinkables list mid-loop. And the
// shrink-priority contract must survive the loop's mid-iteration resorts:
// the higher-`shrink_priority` child (which yields first) reaches its
// floor before any lower-priority child shrinks at all.
// ---------------------------------------------------------------------------

/// Shrinkable element that records every `BoxConstraints` its `layout`
/// receives, so tests can assert which proposals actually reached the
/// element (the owner cache sits between the stack and the element, so
/// `child_sizes` alone cannot prove the element re-laid its content).
struct InstrumentedShrinkable {
    natural: Size,
    min_main: f32,
    priority: u8,
    id: ElementId,
    layout_log: ShrinkLog,
}

impl Element for InstrumentedShrinkable {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layout_log.lock().unwrap().push(constraints);
        constraints.constrain(self.natural)
    }
    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}
    fn flexibility(&self) -> Flexibility {
        Flexibility::shrinkable_with_priority(self.min_main, self.priority)
    }
    fn element_id(&self) -> ElementId {
        self.id
    }
}

type ShrinkLog = std::sync::Arc<std::sync::Mutex<Vec<BoxConstraints>>>;

fn make_instrumented_shrinkable(
    natural: Size,
    min_main: f32,
    priority: u8,
) -> (ElementNode, ShrinkLog) {
    let log: ShrinkLog = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let node = ElementNode::new(InstrumentedShrinkable {
        natural,
        min_main,
        priority,
        id: ElementId::new(),
        layout_log: log.clone(),
    });
    (node, log)
}

/// `true` iff `constraints` proposes exactly `main` on the horizontal
/// (main) axis — the tight `Exact(main)` re-proposal compression issues.
fn is_exact_width(constraints: &BoxConstraints, main: f32) -> bool {
    (constraints.min.width - main).abs() < 0.5 && (constraints.max.width - main).abs() < 0.5
}

#[test]
fn compression_floored_child_is_relaid_at_its_floor() {
    // [shrinkable natural 100 min 40 | fixed 100] under AtMost(120):
    // overflow 80 exceeds the shrinkable's 60px room, so the loop floors
    // it at 40 and drops it from the shrinkables list. The child's
    // ELEMENT must still be re-laid at `Exact(40)` — otherwise the parent
    // records the squeezed size while the child keeps its 100px-wide
    // internal layout (misrendered content, misaligned hit-tests).
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let (shrinkable, log) = make_instrumented_shrinkable(Size::new(100.0, 30.0), 40.0, 128);
    let children = vec![shrinkable, make_fixed_element(100.0, 30.0)];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(120.0, 50.0)),
        &mut ctx,
    );

    // The parent-recorded size is floored either way (the loop patches
    // `child_sizes` directly)…
    assert!(
        (stack.child_sizes[0].width - 40.0).abs() < 0.5,
        "shrinkable should be floored at 40, got {}",
        stack.child_sizes[0].width,
    );
    // …but the element itself must have RECEIVED that size: its last
    // layout call must be the tight `Exact(40)` re-proposal.
    let log = log.lock().unwrap();
    let last = log.last().expect("child was laid out at least once");
    assert!(
        is_exact_width(last, 40.0),
        "floored child must get a final layout at Exact(40); last constraints {last:?}",
    );
}

#[test]
fn compression_exhausts_higher_shrink_priority_before_lower() {
    // A (priority 200) yields first; B (priority 50) must not shrink at
    // all until A sits at its floor. Natural 100+100 under AtMost(130):
    // overflow 70 → A absorbs 60 (to its 40 floor), B gives the last 10.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let (first, first_log) = make_instrumented_shrinkable(Size::new(100.0, 30.0), 40.0, 200);
    let (second, second_log) = make_instrumented_shrinkable(Size::new(100.0, 30.0), 20.0, 50);
    let children = vec![first, second];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(130.0, 50.0)),
        &mut ctx,
    );

    assert!(
        (stack.child_sizes[0].width - 40.0).abs() < 0.5,
        "higher-priority child must reach its 40px floor first, got {}",
        stack.child_sizes[0].width,
    );
    assert!(
        (stack.child_sizes[1].width - 90.0).abs() < 0.5,
        "lower-priority child must only give the remaining 10px, got {}",
        stack.child_sizes[1].width,
    );
    // Both children were compressed, so both elements must have been
    // re-laid at their final tight sizes.
    let first_log = first_log.lock().unwrap();
    assert!(
        is_exact_width(first_log.last().unwrap(), 40.0),
        "priority-200 child must be re-laid at Exact(40); got {:?}",
        first_log.last(),
    );
    let second_log = second_log.lock().unwrap();
    assert!(
        is_exact_width(second_log.last().unwrap(), 90.0),
        "priority-50 child must be re-laid at Exact(90); got {:?}",
        second_log.last(),
    );
}

#[test]
fn narrower_relayout_recomputes_shrink_sizes() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
        make_fixed_element(120.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center)
            .with_overflow(StackOverflowBehavior::Shrink),
        children,
    );

    // First pass: layout with a wide 500px proposal — natural fits, no shrink.
    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(500.0, 50.0)),
        &mut ctx,
    );
    assert_eq!(stack.child_sizes[0].width, 120.0);

    // Now re-lay out under a *narrower* 200px constraint (simulating a reactive
    // rebuild where the parent now tells us to fit smaller).
    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(200.0, 50.0)),
        &mut ctx,
    );

    // child_sizes should have been recomputed to match the 200px constraint
    // under the shrink policy. Each shrinks proportionally.
    let expected = 200.0 / 3.0;
    for (i, child) in stack.child_sizes.iter().enumerate() {
        assert!(
            (child.width - expected).abs() < 0.5,
            "after bounds shrink to 200, child {i} should be ~{expected:.1}, got {:.1}",
            child.width,
        );
    }
}
