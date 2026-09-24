//! Cross-axis fill pass (Pass 3): children that opt into `wants_fill`
//! on the stack's cross axis stretch to the discovered max cross size,
//! while preserving Pass 2's main-axis allocation.

use super::support::*;

// `View::build` lives off the `View` trait, which the `stack::*` glob does
// not re-export; bring it in so the real-`Button` regression below can build
// its views into elements.
use crate::component::View;

/// Reports an intrinsic size on Unconstrained, opts into cross-axis
/// fill on a chosen axis, and stretches when re-proposed Exact.
struct WantsFillElement {
    intrinsic: Size,
    fill_axis: Axis,
    id: ElementId,
}

impl Element for WantsFillElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        let height_proposal = axis_constraint(constraints.min.height, constraints.max.height);
        let width = match width_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => self.intrinsic.width,
        };
        let height = match height_proposal {
            SizeConstraint::Exact(v) | SizeConstraint::AtMost(v) => v,
            SizeConstraint::Unconstrained => self.intrinsic.height,
        };
        Size::new(width, height)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn wants_fill(&self, axis: Axis) -> bool {
        axis == self.fill_axis
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn make_wants_fill_element(intrinsic: Size, fill_axis: Axis) -> ElementNode {
    ElementNode::new(WantsFillElement {
        intrinsic,
        fill_axis,
        id: ElementId::new(),
    })
}

/// Counts how many times `Element::layout` is called. Used to assert
/// the fill pass doesn't fire when nobody opts in.
struct CountingElement {
    size: Size,
    layout_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    id: ElementId,
}

impl Element for CountingElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        self.layout_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        constraints.constrain(self.size)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn make_counting_element(
    size: Size,
    counter: std::sync::Arc<std::sync::atomic::AtomicUsize>,
) -> ElementNode {
    ElementNode::new(CountingElement {
        size,
        layout_calls: counter,
        id: ElementId::new(),
    })
}

/// VStack with a `fill_width`-style child (50w intrinsic) and a
/// fixed-180 sibling. Proposed Unconstrained on width — mirrors what
/// `.fixed_size_horizontal()` propagates. The opted-in child should
/// stretch to the discovered max cross size (180).
#[test]
fn vstack_cross_fill_resizes_opted_in_child_to_max_cross() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(180.0, 20.0),
        make_wants_fill_element(Size::new(50.0, 30.0), Axis::Horizontal),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(
            SizeConstraint::Unconstrained,
            SizeConstraint::AtMost(2000.0),
        ),
        &mut ctx,
    );

    assert_eq!(
        size.width, 180.0,
        "stack hugs widest sibling under unconstrained width proposal",
    );
    let cached = stack.child_sizes.clone();
    assert_eq!(
        cached[0].width, 180.0,
        "fixed sibling keeps its intrinsic 180px",
    );
    assert_eq!(
        cached[1].width, 180.0,
        "fill-opted-in sibling stretches from intrinsic 50 to discovered 180",
    );
}

/// Symmetric case: HStack with a `fill_height`-style child should
/// stretch to the height of its tallest sibling.
#[test]
fn hstack_cross_fill_resizes_opted_in_child_to_max_cross() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(40.0, 80.0),
        make_wants_fill_element(Size::new(40.0, 20.0), Axis::Vertical),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Top),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(
            SizeConstraint::AtMost(2000.0),
            SizeConstraint::Unconstrained,
        ),
        &mut ctx,
    );

    assert_eq!(
        size.height, 80.0,
        "stack hugs tallest sibling under unconstrained height proposal",
    );
    assert_eq!(
        stack.child_sizes[1].height, 80.0,
        "fill-opted-in sibling stretches from intrinsic 20 to discovered 80",
    );
}

/// Spacer is BOTH `Flexible` (Pass 2 grow) AND `wants_fill(_)` (Pass 3
/// cross-fill). The cross-fill pass must preserve Pass 2's main-axis
/// allocation — otherwise Spacer would lose its grown width when
/// re-proposed for cross-fill.
#[test]
fn cross_fill_does_not_clobber_pass2_grow() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // ExpandableElement uses Flexibility::Expandable AND fills both
    // axes when proposed Exact/AtMost. In an HStack, Pass 2 grows it
    // along the main axis (width); Pass 3 must keep that growth even
    // as it re-proposes the cross axis (height).
    let children = vec![
        make_fixed_element(50.0, 80.0),
        make_expandable_element(0.0),
        make_fixed_element(50.0, 80.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Top),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(300.0, 80.0)),
        &mut ctx,
    );

    assert_eq!(size.width, 300.0);
    // Spacer = 300 - 50 - 50 = 200 wide. If Pass 3 had clobbered
    // Pass 2's grow with a fresh main-axis Unconstrained, the
    // ExpandableElement would have collapsed back to 0 / min_size.
    assert_eq!(
        stack.child_sizes[1].width, 200.0,
        "Pass 2 main-axis grow must survive the Pass 3 cross-axis re-proposal",
    );
}

/// When no child opts into cross-fill, Pass 3's new branch must not
/// trigger a redundant re-measure. We instrument with a layout-call
/// counter and assert each child is laid out exactly once.
#[test]
fn no_extra_measurement_when_no_child_wants_fill() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let counter_a = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter_b = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let children = vec![
        make_counting_element(Size::new(40.0, 20.0), counter_a.clone()),
        make_counting_element(Size::new(60.0, 20.0), counter_b.clone()),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    let _ = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 200.0)),
        &mut ctx,
    );

    assert_eq!(
        counter_a.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "child without wants_fill or text-rewrap must be laid out exactly once",
    );
    assert_eq!(
        counter_b.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "child without wants_fill or text-rewrap must be laid out exactly once",
    );
}

/// Integration: a VStack proposed `Unconstrained` on width — the
/// regime that `.fixed_size_horizontal()` produces — should still
/// stretch every fill-opted-in child to the widest sibling's
/// intrinsic. This is the picker-row scenario distilled to fixtures.
#[test]
fn vstack_cross_fill_inside_fixed_size_horizontal_regime() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Sticky header is widest; rows are narrower until cross-fill stretches them.
    let children = vec![
        make_fixed_element(200.0, 24.0),
        make_wants_fill_element(Size::new(60.0, 24.0), Axis::Horizontal),
        make_wants_fill_element(Size::new(80.0, 24.0), Axis::Horizontal),
    ];
    let mut stack = StackElement::new(
        StackLayout::vertical(2.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(
            SizeConstraint::Unconstrained,
            SizeConstraint::AtMost(1200.0),
        ),
        &mut ctx,
    );

    assert_eq!(size.width, 200.0, "stack width tracks widest sibling");
    for row in &stack.child_sizes[1..] {
        assert!(
            (row.width - 200.0).abs() < 0.5,
            "every fill-opted-in row stretches to 200, got {}",
            row.width,
        );
    }
}

/// Build a real `Button` view into its `ButtonElement` and wrap it as an
/// `ElementNode` for direct insertion into a `StackElement`. Mirrors the
/// button test module's build harness (`test_redraw_harness().build_context`).
fn make_button_node(button: crate::composites::Button) -> ElementNode {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    ElementNode::new(button.build(&mut build_ctx))
}

/// Lay a single `Button` out unconstrained to learn its natural (content)
/// width — the width the hugging stack should adopt for its widest child.
fn natural_button_width(button: crate::composites::Button) -> f32 {
    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut element = button.build(&mut build_ctx);
    Element::layout(&mut element, BoxConstraints::unbounded(), &mut ctx).width
}

/// End-to-end regression for the `fill_width` button cross-fill gap.
///
/// Two REAL `Button`s with `.fill_width()` and DIFFERENT natural widths
/// (short vs long label) sit in a content-sized `VStack` proposed
/// `Unconstrained` on width — exactly the regime `.fixed_size_horizontal()`
/// produces. `ButtonStyle::fill_width` documents that the button expands its
/// width to the parent proposal, so the stack should hug its widest button
/// and stretch the narrower one up to that width.
///
/// Before the `ButtonElement::wants_fill` override this FAILED: a button
/// inherited the `Element` default `wants_fill == false`, so the stack's Pass
/// 3 cross-fill skipped it and the narrow button kept its smaller natural
/// width. The synthetic `WantsFillElement` tests above always passed because
/// they hand-roll the opt-in; only a real `Button` exercises the gap.
#[test]
fn vstack_cross_fill_stretches_real_fill_width_buttons_to_widest() {
    let narrow = || crate::composites::Button::text("OK").fill_width();
    let wide = || crate::composites::Button::text("Cancel all changes").fill_width();

    // The widest button's standalone natural width is the target the stack
    // should hug to (and stretch the narrow button up to).
    let wide_natural = natural_button_width(wide());
    let narrow_natural = natural_button_width(narrow());
    assert!(
        wide_natural > narrow_natural + 1.0,
        "fixture sanity: the two labels must have distinct natural widths \
         (narrow {narrow_natural}, wide {wide_natural})",
    );

    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Order narrow-first so a passing result can't be an artifact of the
    // widest child simply happening to be measured last.
    let children = vec![make_button_node(narrow()), make_button_node(wide())];
    let mut stack = StackElement::new(
        StackLayout::vertical(0.0, HorizontalAlignment::Leading),
        children,
    );

    let size = Element::layout(
        &mut stack,
        bc_from_constraints(
            SizeConstraint::Unconstrained,
            SizeConstraint::AtMost(2000.0),
        ),
        &mut ctx,
    );

    // The stack hugs the widest button's natural width.
    assert!(
        (size.width - wide_natural).abs() < 0.5,
        "content-sized stack must hug the widest fill_width button \
         (expected {wide_natural}, got {})",
        size.width,
    );

    // Both buttons end at the SAME width, equal to the stack (widest) width:
    // the narrow button fills up from its natural width to the widest.
    let widths = [stack.child_sizes[0].width, stack.child_sizes[1].width];
    assert!(
        (widths[0] - size.width).abs() < 0.5,
        "narrow fill_width button must stretch to the stack width \
         (expected {}, got {}); it stayed at its natural {narrow_natural} \
         before the wants_fill override",
        size.width,
        widths[0],
    );
    assert!(
        (widths[1] - size.width).abs() < 0.5,
        "wide fill_width button must equal the stack width (expected {}, got {})",
        size.width,
        widths[1],
    );
    assert!(
        (widths[0] - widths[1]).abs() < 0.5,
        "both fill_width buttons must share one width, got {} and {}",
        widths[0],
        widths[1],
    );
}

/// Regression: a `.fill_width()` row that CONTAINS a `Spacer` is a CROSS-only
/// fill in a VStack — it fills width, and its inner Spacer fills the row's own
/// (horizontal) main axis. Such a row must NOT be treated as a MAIN-axis
/// (vertical) grow candidate by the VStack. Before the fix it was: under a
/// tall loose height the grow pass handed the row a large `AtMost` height,
/// which the inner Spacer then filled — ballooning the VStack to ~the
/// available height instead of hugging its rows. This is the exact shape of
/// the client-app speed-popover header balloon.
#[test]
fn vstack_does_not_grow_cross_only_fill_row_on_main_axis() {
    use crate::component::LayoutModifiers;
    use crate::component::layout::{HStack, Spacer, VStack};
    use crate::component::primitives::Empty;

    let env = Environment::new();
    let harness = crate::test_redraw::test_redraw_harness();
    let mut build_ctx = harness.build_context(&env);
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Row: a fixed 40×30 label + a Spacer, made `.fill_width()` (cross-only
    // fill in a VStack). Sibling: a fixed 40×20 box. Natural hug height = 50.
    let view = VStack::new((
        HStack::new((Empty.frame_size(40.0, 30.0), Spacer::new())).fill_width(),
        Empty.frame_size(40.0, 20.0),
    ));
    let mut element = view.build(&mut build_ctx);

    // Loose: AtMost(380) wide, AtMost(900) tall — the overlay/popup regime.
    let size = Element::layout(
        &mut element,
        bc_from_constraints(SizeConstraint::AtMost(380.0), SizeConstraint::AtMost(900.0)),
        &mut ctx,
    );

    assert!(
        (size.height - 50.0).abs() < 1.0,
        "VStack must hug its rows (30 + 20 = 50), got {} — a fill_width row was \
         grown on the main axis and its inner Spacer filled the available height",
        size.height,
    );
}
