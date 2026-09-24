//! `FlexItemStyle`-backed grow/shrink (Pass 2a): only flex-item
//! children absorb deficit/surplus while rigid siblings stay at
//! natural; `min_width` clamp; and the Visible-overflow recompute-skip
//! invariant.

use super::support::*;

/// Element that reports a `FlexItemStyle` and reports `proposal.width`-bounded
/// width so it shrinks to whatever the Stack pass re-proposes. Models the
/// shape of a `single_line` TextView wrapped in `.flex(...)`.
struct FlexItemBackedElement {
    natural_main: f32,
    style: FlexItemStyle,
    id: ElementId,
}

impl Element for FlexItemBackedElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        // Take the bound when proposed, otherwise the natural size.
        let width = match width_proposal {
            SizeConstraint::Exact(v) => v,
            SizeConstraint::AtMost(v) => v.min(self.natural_main),
            SizeConstraint::Unconstrained => self.natural_main,
        };
        Size::new(width, 30.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn flex_item_style(&self, _ctx: &StyleContext) -> Option<FlexItemStyle> {
        Some(self.style)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn make_flex_item_element(natural_main: f32, style: FlexItemStyle) -> ElementNode {
    ElementNode::new(FlexItemBackedElement {
        natural_main,
        style,
        id: ElementId::new(),
    })
}

#[test]
fn hstack_shrinks_flex_item_child_when_over_allocated() {
    // Three children, only middle has shrink > 0 via FlexItemStyle.
    // Total natural width 800 > parent 300. Pass 2a should shrink the
    // middle child to absorb the 500px deficit; siblings stay at natural.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_flex_item_element(700.0, FlexItemStyle::new(1.0, 1.0, Length::Px(0.0))),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(300.0, 40.0)),
        &mut ctx,
    );

    let leading_w = stack.child_sizes[0].width;
    let middle_w = stack.child_sizes[1].width;
    let trailing_w = stack.child_sizes[2].width;

    assert!(
        (leading_w - 50.0).abs() < 0.5,
        "leading should stay at natural 50 (got {leading_w})"
    );
    assert!(
        (trailing_w - 50.0).abs() < 0.5,
        "trailing should stay at natural 50 (got {trailing_w})"
    );
    // The flex child should have been re-proposed Exact(200) (= 300 - 50 - 50)
    // so the row exactly fits.
    assert!(
        (middle_w - 200.0).abs() < 0.5,
        "middle flex child should shrink to ~200 to fit (got {middle_w})"
    );
}

#[test]
fn hstack_grows_flex_item_child_when_under_allocated() {
    // Three children, middle has grow > 0. Total natural width 200 in
    // 500px parent. Middle absorbs the 300px surplus.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_flex_item_element(100.0, FlexItemStyle::new(1.0, 1.0, Length::Px(0.0))),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(500.0, 40.0)),
        &mut ctx,
    );

    let leading_w = stack.child_sizes[0].width;
    let middle_w = stack.child_sizes[1].width;
    let trailing_w = stack.child_sizes[2].width;

    assert!((leading_w - 50.0).abs() < 0.5);
    assert!((trailing_w - 50.0).abs() < 0.5);
    assert!(
        (middle_w - 400.0).abs() < 0.5,
        "middle flex child should grow to ~400 to fill (got {middle_w})"
    );
}

#[test]
fn hstack_respects_flex_item_min_main_when_shrinking() {
    // Middle has shrink=1 but min_width=120. Even though the deficit
    // would otherwise push it to 50, it clamps at 120 and the row
    // overflows by the difference.
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let mut style = FlexItemStyle::new(0.0, 1.0, Length::Px(0.0));
    style.min_width = Some(120.0);
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_flex_item_element(700.0, style),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(200.0, 40.0)),
        &mut ctx,
    );
    let middle_w = stack.child_sizes[1].width;
    assert!(
        (middle_w - 120.0).abs() < 0.5,
        "middle should clamp to min_width=120 even when deficit demands more shrink (got {middle_w})"
    );
}

#[test]
fn hstack_does_not_shrink_rigid_siblings_of_flex_item_child() {
    // Regression: prior to Pass 2a, the only way to shrink was the
    // overflow=Shrink path which proportionally shrunk *every* child.
    // Now, with `.flex(...)` on the middle child, only the middle
    // shrinks even when the parent's overflow is `Visible` (default).
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);
    let children = vec![
        make_fixed_element(80.0, 30.0),
        make_flex_item_element(500.0, FlexItemStyle::new(1.0, 1.0, Length::Px(0.0))),
        make_fixed_element(80.0, 30.0),
    ];
    // Default overflow (Visible) — proves Pass 2a doesn't need opt-in.
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(300.0, 40.0)),
        &mut ctx,
    );

    assert!(
        (stack.child_sizes[0].width - 80.0).abs() < 0.5,
        "leading rigid sibling must not shrink"
    );
    assert!(
        (stack.child_sizes[2].width - 80.0).abs() < 0.5,
        "trailing rigid sibling must not shrink"
    );
    // Middle absorbs 300 - 80 - 80 = 140
    assert!(
        (stack.child_sizes[1].width - 140.0).abs() < 0.5,
        "middle flex child should be the only one shrinking"
    );
}

#[test]
fn visible_overflow_keeps_natural_child_sizes_when_reconstrained_narrower() {
    // layout-v2: the legacy two-phase split is gone — there is no
    // `layout_children` recompute to skip. The invariant the original test
    // guarded still holds in the single pass: under the default `Visible`
    // overflow, re-laying the stack under a *narrower* main-axis constraint
    // must NOT shrink rigid children — they keep their natural sizes and
    // overflow. We assert that by laying out wide (natural fits), then
    // re-laying narrow, and confirming `child_sizes` is unchanged.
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

    Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(500.0, 50.0)),
        &mut ctx,
    );
    let before = stack.child_sizes.clone();
    // Re-lay out under a narrower 200px bound. Visible overflow must keep the
    // natural 120px-wide children (they overflow), not squeeze them.
    Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(200.0, 50.0)),
        &mut ctx,
    );
    assert_eq!(
        stack.child_sizes, before,
        "Visible overflow should preserve natural child sizes across a narrower re-layout",
    );
}
