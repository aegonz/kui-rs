//! Accessibility audits and golden-snapshot tests against rendered primitives.

use super::*;

#[test]
fn audit_accessibility_clears_for_named_button() {
    use crate::accessibility::audit_accessibility;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Save")));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(160.0, 80.0));
    container.rebuild();
    container.layout();

    assert!(audit_accessibility(&container).is_empty());
}

#[test]
fn golden_snapshot_button_default_is_stable() {
    use crate::render::assert_primitives_snapshot;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| Box::new(Button::text("Save")));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(200.0, 80.0));
    container.rebuild();
    container.layout();

    let primitives = container.render();
    assert_primitives_snapshot("button_default", primitives);
}

#[test]
fn golden_snapshot_switch_default_is_stable() {
    use crate::render::assert_primitives_snapshot;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let binding = ctx.state(0, || false);
                Box::new(Switch::new(binding))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(80.0, 40.0));
    container.rebuild();
    container.layout();

    let primitives = container.render();
    assert_primitives_snapshot("switch_off_default", primitives);
}

#[test]
fn golden_snapshot_checkbox_default_is_stable() {
    use crate::render::assert_primitives_snapshot;
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let binding = ctx.state(0, || false);
                Box::new(Checkbox::new(binding))
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(40.0, 40.0));
    container.rebuild();
    container.layout();

    let primitives = container.render();
    assert_primitives_snapshot("checkbox_off_default", primitives);
}

#[test]
fn audit_accessibility_descends_into_stack_children() {
    use crate::accessibility::{A11yIssueKind, audit_accessibility};
    let (handle, tx) = test_runtime_and_channel();
    // Two named buttons inside a VStack — audit walks both, finds nothing.
    let view_factory: ViewFactory =
        Box::new(|| Box::new(VStack::new((Button::text("Save"), Button::text("Cancel")))));
    let mut container = ViewContainer::new(view_factory, handle, tx);

    container.resize(Size::new(200.0, 200.0));
    container.rebuild();
    container.layout();

    let issues = audit_accessibility(&container);
    assert!(
        issues
            .iter()
            .all(|i| !matches!(i.kind, A11yIssueKind::InteractiveMissingName)),
        "named buttons should not raise InteractiveMissingName: {issues:?}"
    );
}
