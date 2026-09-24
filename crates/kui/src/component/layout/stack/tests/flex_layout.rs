//! Flex distribution: spacer-like expandable children, priority-based
//! grow, multi-spacer balancing, and spacing interaction.

use super::support::*;

struct FlexibleElement {
    natural_width: f32,
    priority: u8,
    id: ElementId,
}

impl Element for FlexibleElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        let width_proposal = axis_constraint(constraints.min.width, constraints.max.width);
        Size::new(width_proposal.to_finite(self.natural_width), 30.0)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {}

    fn flexibility(&self) -> Flexibility {
        Flexibility::flexible_with_priority(self.priority)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

fn make_flexible_element(natural_width: f32, priority: u8) -> ElementNode {
    ElementNode::new(FlexibleElement {
        natural_width,
        priority,
        id: ElementId::new(),
    })
}

#[test]
fn test_stack_flex_layout_with_spacer() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // HStack with [Fixed(50), Spacer, Fixed(50)] in 300px width
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_expandable_element(0.0), // Spacer-like
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(300.0, 40.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 300.0);

    // layout-v2: single-pass `layout` already arranged children; read their
    // local positions directly from the cache (no `layout_children` step).
    let bounds = Element::cached_child_bounds(&stack);
    assert_eq!(bounds.len(), 3);

    // First fixed element at left edge
    assert_eq!(bounds[0].origin.x, 0.0);
    assert_eq!(bounds[0].width(), 50.0);

    // Spacer fills middle (300 - 50 - 50 = 200)
    assert_eq!(bounds[1].origin.x, 50.0);
    assert_eq!(bounds[1].width(), 200.0);

    // Second fixed element at right edge
    assert_eq!(bounds[2].origin.x, 250.0);
    assert_eq!(bounds[2].width(), 50.0);
}

#[test]
fn test_stack_flex_layout_multiple_spacers() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // HStack with [Fixed(50), Spacer, Fixed(50), Spacer, Fixed(50)] in 350px width
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_expandable_element(0.0),
        make_fixed_element(50.0, 30.0),
        make_expandable_element(0.0),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(350.0, 40.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 350.0);

    let bounds = Element::cached_child_bounds(&stack);
    assert_eq!(bounds.len(), 5);

    // Fixed: 3 * 50 = 150, Remaining: 350 - 150 = 200, Per spacer: 100
    assert_eq!(bounds[0].width(), 50.0); // Fixed
    assert_eq!(bounds[1].width(), 100.0); // Spacer
    assert_eq!(bounds[2].width(), 50.0); // Fixed
    assert_eq!(bounds[3].width(), 100.0); // Spacer
    assert_eq!(bounds[4].width(), 50.0); // Fixed
}

#[test]
fn test_stack_flexible_children_grow_by_priority() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let children = vec![
        make_fixed_element(100.0, 30.0),
        make_flexible_element(50.0, 1),
        make_flexible_element(50.0, 3),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(400.0, 40.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 400.0);

    let bounds = Element::cached_child_bounds(&stack);
    assert_eq!(bounds[0].width(), 100.0);
    assert_eq!(bounds[1].width(), 100.0);
    assert_eq!(bounds[2].width(), 200.0);
    assert_eq!(bounds[2].origin.x, 200.0);
}

#[test]
fn test_stack_flex_layout_no_spacers() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // HStack with all fixed elements should work normally
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_fixed_element(60.0, 30.0),
        make_fixed_element(70.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(0.0, VerticalAlignment::Center),
        children,
    );

    // layout-v2: content-hugging is observed under a LOOSE (`at_most`) main
    // constraint, matching every other content-hugging stack test in `basic`.
    // The old "proposal-as-hint" model let a stack report its natural 180 even
    // under a tight `exact(300)`; the single-pass model treats `Exact` as a
    // hard contract (the owner asserts `constrain(returned) == returned`), so a
    // tight 300 main now correctly yields a 300-wide stack. Switching to
    // `at_most(300)` preserves what this test actually checks — that with no
    // flexible children there is no expansion beyond the natural sum.
    let size = Element::layout(
        &mut stack,
        BoxConstraints::loose(Size::new(300.0, 40.0)),
        &mut ctx,
    );

    // Total width is sum of fixed elements (no expansion)
    assert_eq!(size.width, 180.0);
}

#[test]
fn test_stack_flex_layout_with_spacing() {
    let env = Environment::new();
    let mut owner = crate::layout::LayoutOwner::new();
    let transaction = crate::animation::Transaction::default();
    let mut ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // HStack with [Fixed(50), Spacer, Fixed(50)] with 10px spacing in 320px width
    let children = vec![
        make_fixed_element(50.0, 30.0),
        make_expandable_element(0.0),
        make_fixed_element(50.0, 30.0),
    ];
    let mut stack = StackElement::new(
        StackLayout::horizontal(10.0, VerticalAlignment::Center), // 10px spacing
        children,
    );

    let size = Element::layout(
        &mut stack,
        BoxConstraints::tight(Size::new(320.0, 40.0)),
        &mut ctx,
    );
    assert_eq!(size.width, 320.0);

    let bounds = Element::cached_child_bounds(&stack);

    // Total spacing: 2 * 10 = 20
    // Fixed: 50 + 50 = 100
    // Remaining for spacer: 320 - 100 - 20 = 200

    assert_eq!(bounds[0].origin.x, 0.0);
    assert_eq!(bounds[0].width(), 50.0);

    // Spacer starts after first + spacing
    assert_eq!(bounds[1].origin.x, 60.0);
    assert_eq!(bounds[1].width(), 200.0);

    // Second fixed starts after spacer + spacing
    assert_eq!(bounds[2].origin.x, 270.0);
    assert_eq!(bounds[2].width(), 50.0);
}
