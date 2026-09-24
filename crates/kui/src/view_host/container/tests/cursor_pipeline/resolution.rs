//! Basic cursor resolution from element / modifier / spatial-index.

use super::support::*;

#[test]
fn main_tree_text_field_resolves_to_text_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .placeholder("Email")
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    // Cursor lands inside the text field's content area.
    container.handle_input(moved(20.0, 17.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
        "TextField in main tree should drive an I-beam cursor",
    );
}

#[test]
fn cursor_modifier_resolves_from_ancestor_of_hit_leaf() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .cursor(CursorStyle::Pointer),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 20.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "cursor modifiers should be inherited through the hit path",
    );
}

#[test]
fn child_cursor_overrides_cursor_modifier() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            DynView::new({
                let value = ctx.state(0, String::new);
                Box::new(
                    TextField::new(value.clone())
                        .cursor(CursorStyle::Pointer)
                        .frame_size(200.0, 34.0),
                )
            })
        }))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 17.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Text,
        "leaf cursor styles should win over ancestor modifiers",
    );
}

#[test]
fn cursor_at_modifier_resolves_through_spatial_index() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Padding::new(
            RectView::new()
                .size(120.0, 40.0)
                .cursor_at(|local, _bounds| {
                    if local.x < 10.0 {
                        Some(CursorStyle::ResizeEastWest)
                    } else {
                        Some(CursorStyle::Pointer)
                    }
                }),
            20.0,
        ))
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(25.0, 30.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::ResizeEastWest,
        "left edge should resolve a resize cursor through the production spatial index",
    );

    container.handle_input(moved(60.0, 30.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "body should resolve the cursor_at fallback region through the same path",
    );
}

#[test]
fn cursor_at_none_inherits_ancestor_cursor() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            RectView::new()
                .size(120.0, 40.0)
                .cursor_at(|local, _bounds| (local.x < 10.0).then_some(CursorStyle::ResizeEastWest))
                .cursor(CursorStyle::Pointer),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(5.0, 20.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::ResizeEastWest,
    );

    container.handle_input(moved(60.0, 20.0));
    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Pointer,
        "None from cursor_at should inherit the ancestor cursor",
    );
}

#[test]
fn cursor_modifier_makes_passive_text_a_spatial_cursor_target() {
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(|| Box::new(TextView::new("Hover").cursor(CursorStyle::ContextMenu)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(2.0, 2.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::ContextMenu,
        "cursor modifiers should create a spatial cursor region even when the child is passive",
    );
}

#[test]
fn help_cursor_resolves_over_non_interactive_content() {
    // A disabled date-picker cell is a non-interactive RectView wrapped in
    // `.cursor(CursorStyle::Help)`. The CursorArea participates in hit-testing,
    // so the help cursor must resolve even though the content takes no input.
    let (handle, tx) = test_runtime_and_channel();
    let view_factory: ViewFactory =
        Box::new(|| Box::new(RectView::new().size(120.0, 40.0).cursor(CursorStyle::Help)));
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(800.0, 600.0));
    container.rebuild();
    container.layout();

    container.handle_input(moved(20.0, 20.0));

    assert_eq!(
        container.interaction_state().current_cursor(),
        CursorStyle::Help,
        "help cursor must resolve over non-interactive content via CursorArea",
    );
}
