use super::*;
use crate::theme::DashboardTheme;
use kui::animation::Transaction;
use kui::component::primitives::RectView;
use kui::environment::Environment;
use kui::layout::LayoutOwner;
use kui::style::Color;
use std::sync::Arc;

struct TestDashboardTheme;

impl DashboardTheme for TestDashboardTheme {
    fn grid_item(&self) -> GridItemStyle {
        GridItemStyle {
            edit_border_color: Color::RED,
            ..GridItemStyle::default()
        }
    }
}

fn themed_environment() -> Environment {
    let mut env = Environment::new();
    env.insert(Arc::new(TestDashboardTheme) as Arc<dyn DashboardTheme>);
    env
}

#[test]
fn test_grid_item_new() {
    let rect = GridRect::new(2, 3, 4, 5);
    let item = GridItem::new(rect, RectView::new());

    assert_eq!(item.grid_rect(), &rect);
    assert!(item.show_close_button);
    assert!(!item.edit_mode);
}

#[test]
fn test_grid_item_edit_mode() {
    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()).edit_mode(true);

    assert!(item.edit_mode);
}

#[test]
fn test_grid_item_hide_close_button() {
    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()).hide_close_button();

    assert!(!item.show_close_button);
}

#[test]
fn test_grid_item_build() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new());
    let element = item.build(&mut ctx);

    assert!(element.show_close_button);
    assert!(!element.edit_mode);
}

#[test]
fn grid_item_uses_control_theme_defaults() {
    let env = themed_environment();
    let mut ctx = BuildContext::new(&env);

    let element = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new()).build(&mut ctx);

    assert_eq!(element.style.edit_border_color, Color::RED);
}

#[test]
fn explicit_grid_item_style_overrides_control_theme() {
    let env = themed_environment();
    let mut ctx = BuildContext::new(&env);
    let style = GridItemStyle {
        edit_border_color: Color::BLUE,
        ..GridItemStyle::default()
    };

    let element = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new())
        .style(style)
        .build(&mut ctx);

    assert_eq!(element.style.edit_border_color, Color::BLUE);
}

#[test]
fn test_grid_item_build_with_edit_mode() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new()).edit_mode(true);
    let element = item.build(&mut ctx);

    assert!(element.edit_mode);
}

#[test]
fn test_grid_item_layout() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let item = GridItem::new(
        GridRect::new(0, 0, 4, 3),
        RectView::new().size(100.0, 100.0),
    );
    let mut element = item.build(&mut build_ctx);

    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 150.0)),
        &mut layout_ctx,
    );

    assert_eq!(size.width, 200.0);
    assert_eq!(size.height, 150.0);
}

#[test]
fn test_grid_item_layout_children() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new());
    let mut element = item.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions children in LOCAL coords;
    // the old `layout_children` arrange step is folded in. Children sit at
    // local origin with the proposed (200x150) size.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 150.0)),
        &mut layout_ctx,
    );

    let bounds = Rect::from_xywh(10.0, 20.0, 200.0, 150.0);

    // Content fills the full widget area (no title bar)
    let content_bounds = element.child_bounds[GridItemElement::CONTENT_INDEX];
    assert_eq!(content_bounds.origin.x, 0.0);
    assert_eq!(content_bounds.origin.y, 0.0);
    assert_eq!(content_bounds.width(), bounds.width());
    assert_eq!(content_bounds.height(), bounds.height());
}

#[test]
fn test_grid_item_resize_handle_computed() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new()).edit_mode(true);
    let mut element = item.build(&mut build_ctx);

    // layout-v2: single-pass `layout` computes the SE handle bounds and lays
    // out children; the old `layout_children` arrange step is folded in.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 150.0)),
        &mut layout_ctx,
    );

    let bounds = Rect::from_xywh(10.0, 20.0, 200.0, 150.0);

    // Check that SE resize handle is computed (stored in child_bounds[1])
    let handle = element.child_bounds[GridItemElement::HANDLE_INDEX];
    assert!(handle.width() > 0.0);
    assert!(handle.height() > 0.0);
    // Handle should be inside the widget (offset by 4 from corner)
    // Handle bounds are in LOCAL coordinates (0,0 origin), widget size is bounds.size
    let widget_width = bounds.width();
    let widget_height = bounds.height();
    assert!(
        handle.right() <= widget_width,
        "Handle right {} should be <= widget width {}",
        handle.right(),
        widget_width
    );
    assert!(
        handle.bottom() <= widget_height,
        "Handle bottom {} should be <= widget height {}",
        handle.bottom(),
        widget_height
    );
}

#[test]
fn test_resize_edge_affects() {
    assert!(ResizeEdge::E.affects_width());
    assert!(ResizeEdge::W.affects_width());
    assert!(ResizeEdge::NE.affects_width());
    assert!(ResizeEdge::SE.affects_width());

    assert!(ResizeEdge::N.affects_height());
    assert!(ResizeEdge::S.affects_height());
    assert!(ResizeEdge::NE.affects_height());
    assert!(ResizeEdge::SW.affects_height());

    assert!(ResizeEdge::W.affects_left());
    assert!(ResizeEdge::NW.affects_left());
    assert!(ResizeEdge::SW.affects_left());

    assert!(ResizeEdge::N.affects_top());
    assert!(ResizeEdge::NW.affects_top());
    assert!(ResizeEdge::NE.affects_top());
}

#[test]
fn test_grid_item_style() {
    let style = GridItemStyle {
        edit_border_width: 4.0,
        corner_radius: 12.0,
        ..GridItemStyle::default()
    };

    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()).style(style);

    assert_eq!(item.style.edit_border_width, 4.0);
    assert_eq!(item.style.corner_radius, 12.0);
}

#[test]
fn surface_fill_emits_rounded_rect_before_content() {
    use kui::render::{Primitive, RenderContext};
    use kui::style::Stroke;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let style = GridItemStyle {
        surface_fill: Some(Color::rgb(0x10, 0x20, 0x30)),
        surface_border: Some(Stroke::new(Color::rgb(0x40, 0x50, 0x60), 1.0)),
        corner_radius: 8.0,
        ..GridItemStyle::default()
    };
    let item =
        GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new().size(50.0, 50.0)).style(style);
    let mut element = item.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions children; no separate
    // `layout_children` arrange step is needed before render.
    let size = Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(120.0, 80.0)),
        &mut layout_ctx,
    );

    let mut ctx = RenderContext::new();
    Element::render(&element, &mut ctx, size);
    let prims = ctx.primitives();

    // First emitted primitive is the rounded surface fill at bounds; the
    // second is the rounded border stroke. Children render afterwards.
    let first = prims.first().expect("expected surface fill");
    let Primitive::Rect(rect) = first else {
        panic!("expected first primitive to be a rect, got {first:?}");
    };
    assert!(rect.corner_radii.top_left > 0.0);
    assert!(rect.corner_radii.top_right > 0.0);
}

#[test]
fn surface_fill_none_does_not_emit_extra_primitives() {
    use kui::render::RenderContext;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let baseline_item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new().size(50.0, 50.0));
    let mut baseline = baseline_item.build(&mut build_ctx);
    // layout-v2: single-pass `layout` positions children; no separate
    // `layout_children` arrange step is needed before render.
    let size = Element::layout(
        &mut baseline,
        BoxConstraints::tight(Size::new(100.0, 100.0)),
        &mut layout_ctx,
    );
    let mut baseline_ctx = RenderContext::new();
    Element::render(&baseline, &mut baseline_ctx, size);
    let baseline_count = baseline_ctx.primitives().len();

    // GridItemStyle::default() has `surface_fill = None`; emitted
    // primitive count matches the legacy behavior.
    let baseline_style = GridItemStyle::default();
    assert!(baseline_style.surface_fill.is_none());
    assert!(baseline_style.surface_border.is_none());
    // Render output stays stable for the no-fill default (no extra rect
    // primitives leaked from the new code path).
    assert!(
        baseline_count <= 2,
        "unexpected primitive count {baseline_count}"
    );
}

#[test]
fn test_grid_item_element_id() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new());
    let element = item.build(&mut ctx);

    let _ = Element::element_id(&element);
}

#[test]
fn test_grid_item_children() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new());
    let element = item.build(&mut ctx);

    // GridItem has 4 children: [0] content, [1] edit overlay, [2] close button, [3] resize handle
    assert_eq!(Element::children(&element).len(), 4);
}

#[test]
fn test_grid_item_callbacks() {
    use std::sync::atomic::{AtomicBool, Ordering};

    let moved = Arc::new(AtomicBool::new(false));
    let resized = Arc::new(AtomicBool::new(false));
    let closed = Arc::new(AtomicBool::new(false));

    let moved_clone = moved.clone();
    let resized_clone = resized.clone();
    let closed_clone = closed.clone();

    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new())
        .on_move(move |_| moved_clone.store(true, Ordering::SeqCst))
        .on_resize(move |_| resized_clone.store(true, Ordering::SeqCst))
        .on_close(move || closed_clone.store(true, Ordering::SeqCst));

    assert!(item.on_move.is_some());
    assert!(item.on_resize.is_some());
    assert!(item.on_close.is_some());
}

#[test]
fn test_grid_item_validate_position() {
    let item = GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new())
        .validate_position(|rect| rect.col < 10);

    assert!(item.validate_position.is_some());

    let validate = item.validate_position.as_ref().unwrap();
    assert!(validate(&GridRect::new(5, 0, 1, 1)));
    assert!(!validate(&GridRect::new(15, 0, 1, 1)));
}

#[test]
fn test_grid_item_is_interacting() {
    let env = Environment::new();
    let mut ctx = BuildContext::new(&env);

    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new()).edit_mode(true);
    let element = item.build(&mut ctx);

    assert!(!element.is_interacting());
}

// Drag/resize lifecycle is now driven by `PointerSession` handlers in
// `super::session`, so the old `handle_edit_mode_event`-style unit tests
// are gone — the session handler tests below cover the same contract
// through the public `SessionHandler` API.

/// `HolderResolver` stub that returns a direct mutable borrow of a
/// supplied element. Lets us exercise `DragSessionHandler` /
/// `ResizeSessionHandler` without spinning up a `ViewContainer`.
struct StubHolder<'a> {
    element: &'a mut dyn std::any::Any,
}

impl kui::interaction::HolderResolver for StubHolder<'_> {
    fn resolve_holder(
        &mut self,
        _id: kui::interaction::ElementId,
    ) -> Option<kui::interaction::HolderRef<'_>> {
        Some(kui::interaction::HolderRef {
            element: &mut *self.element,
            bounds: Rect::ZERO,
        })
    }
}

fn drive_session_move(
    handler: &mut dyn kui::interaction::SessionHandler,
    cursor: Point,
    element: &mut GridItemElement,
) {
    let holder_id = Element::element_id(element);
    let any: &mut dyn std::any::Any = element;
    let mut resolver = StubHolder { element: any };
    let mut ctx = kui::interaction::SessionCtx::new(cursor, holder_id).with_resolver(&mut resolver);
    handler.on_move(&mut ctx);
}

fn drive_session_end(
    handler: &mut dyn kui::interaction::SessionHandler,
    cursor: Point,
    element: &mut GridItemElement,
) {
    drive_session_end_with_reason(
        handler,
        cursor,
        element,
        kui::interaction::SessionEndReason::PointerUp,
    );
}

fn drive_session_end_with_reason(
    handler: &mut dyn kui::interaction::SessionHandler,
    cursor: Point,
    element: &mut GridItemElement,
    reason: kui::interaction::SessionEndReason,
) {
    let holder_id = Element::element_id(element);
    let any: &mut dyn std::any::Any = element;
    let mut resolver = StubHolder { element: any };
    let mut ctx = kui::interaction::SessionCtx::new(cursor, holder_id).with_resolver(&mut resolver);
    handler.on_end(&mut ctx, reason);
}

/// First `on_move` should initialize the gesture, subsequent moves
/// should update the preview rect, and `on_end` should fire the
/// `on_move` callback when the preview is valid and changed.
#[test]
fn drag_session_initializes_state_and_commits_on_end() {
    use std::sync::Mutex;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let moved: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
    let moved_clone = moved.clone();

    let item = GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new())
        .edit_mode(true)
        .grid_config(GridConfig {
            columns: 4,
            rows: 4,
            gap: 0.0,
            padding: 0.0,
        })
        .on_move(move |r| {
            *moved_clone.lock().unwrap() = Some(r);
        });
    let mut element = item.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions children; the gesture math
    // below keys off `set_container_size`, not the old `layout_children` step.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 400.0)),
        &mut layout_ctx,
    );
    element.set_container_size(Size::new(400.0, 400.0));

    let start = Point::new(50.0, 50.0);
    let mut handler = super::session::DragSessionHandler { start_mouse: start };

    // First move at cell (1,0) center should initialize and update preview.
    drive_session_move(&mut handler, Point::new(150.0, 50.0), &mut element);
    assert!(
        element.is_dragging(),
        "first on_move initializes drag state"
    );
    assert_eq!(
        element.preview_rect().copied(),
        Some(GridRect::new(1, 0, 2, 2))
    );

    drive_session_end(&mut handler, Point::new(150.0, 50.0), &mut element);
    assert!(!element.is_dragging(), "commit clears drag state");
    assert_eq!(
        *moved.lock().unwrap(),
        Some(GridRect::new(1, 0, 2, 2)),
        "on_move callback fires with the committed rect",
    );
}

/// Same contract for resize: first `on_move` snapshots state, subsequent
/// moves update the preview, `on_end` commits via `on_resize`.
#[test]
fn resize_session_initializes_state_and_commits_on_end() {
    use std::sync::Mutex;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let resized: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
    let resized_clone = resized.clone();

    let item = GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new())
        .edit_mode(true)
        .grid_config(GridConfig {
            columns: 4,
            rows: 4,
            gap: 0.0,
            padding: 0.0,
        })
        .on_resize(move |r| {
            *resized_clone.lock().unwrap() = Some(r);
        });
    let mut element = item.build(&mut build_ctx);

    // layout-v2: single-pass `layout` positions children; the gesture math
    // below keys off `set_container_size`, not the old `layout_children` step.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 400.0)),
        &mut layout_ctx,
    );
    element.set_container_size(Size::new(400.0, 400.0));

    let start = Point::new(190.0, 190.0); // near SE corner of the 2x2 cell rect
    let mut handler = super::session::ResizeSessionHandler {
        start_mouse: start,
        edge: ResizeEdge::SE,
    };

    // Drag SE handle east+south by 100 px (one cell each axis).
    drive_session_move(&mut handler, Point::new(290.0, 290.0), &mut element);
    assert!(
        element.is_resizing(),
        "first on_move initializes resize state"
    );
    assert_eq!(
        element.preview_rect().copied(),
        Some(GridRect::new(0, 0, 3, 3))
    );

    drive_session_end(&mut handler, Point::new(290.0, 290.0), &mut element);
    assert!(!element.is_resizing(), "commit clears resize state");
    assert_eq!(
        *resized.lock().unwrap(),
        Some(GridRect::new(0, 0, 3, 3)),
        "on_resize callback fires with the committed rect",
    );
}

#[test]
fn test_resize_handle_ignores_when_not_in_edit_mode() {
    use kui::component::EventTimestamp;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Create item NOT in edit mode
    let item = GridItem::new(GridRect::new(0, 0, 4, 3), RectView::new()).edit_mode(false);
    let mut element = item.build(&mut build_ctx);

    // Layout — layout-v2 single-pass positions children; no separate
    // `layout_children` arrange step.
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(200.0, 150.0)),
        &mut layout_ctx,
    );

    // Get mutable reference to resize handle
    let handle_mut = element.children[GridItemElement::HANDLE_INDEX]
        .as_any_mut()
        .downcast_mut::<ResizeHandleElement>()
        .expect("Should be ResizeHandleElement");

    // Handle is NOT in edit mode
    assert!(!handle_mut.edit_mode, "Handle should not be in edit mode");

    // Create a mouse press
    let mouse_down = InputEvent::MouseButton {
        button: MouseButton::Left,
        modifiers: Default::default(),
        pressed: true,
        x: 5.0,
        y: 5.0,
        timestamp: EventTimestamp::now(),
    };

    let handle_bounds = Rect::from_xywh(0.0, 0.0, 16.0, 16.0);
    let result = kui::component::AnyElement::on_event(
        handle_mut,
        &mouse_down,
        &EventContext::test_default(),
        handle_bounds,
    );

    // Should be ignored when not in edit mode
    assert!(
        result.is_ignored(),
        "Resize handle should ignore events when not in edit mode"
    );
}

// ============================================================================
// Audit J7b: persisted rects larger than a shrunk grid must not underflow.
// ============================================================================

/// A persisted 6x6 rect on a 4x4 grid used to underflow
/// `grid_config.columns - rect.width` (u16) inside `apply_drag_move`,
/// panicking in debug builds. The clamp math must saturate, and the
/// stored rect itself must be clamped into the grid when the container
/// size is set.
#[test]
fn drag_with_rect_larger_than_grid_does_not_underflow() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    // Rect persisted from a 8x8 layout, now loaded into a 4x4 grid.
    let item = GridItem::new(GridRect::new(0, 0, 6, 6), RectView::new())
        .edit_mode(true)
        .grid_config(GridConfig {
            columns: 4,
            rows: 4,
            gap: 0.0,
            padding: 0.0,
        });
    let mut element = item.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 400.0)),
        &mut layout_ctx,
    );
    element.set_container_size(Size::new(400.0, 400.0));

    // The stored rect is clamped into the shrunk grid.
    assert_eq!(
        element.grid_rect(),
        &GridRect::new(0, 0, 4, 4),
        "set_container_size must clamp a persisted rect into the grid"
    );

    let start = Point::new(50.0, 50.0);
    let mut handler = super::session::DragSessionHandler { start_mouse: start };

    // Used to panic (u16 underflow) before reaching any assertion.
    drive_session_move(&mut handler, Point::new(250.0, 50.0), &mut element);
    let preview = element.preview_rect().copied().expect("preview exists");
    assert!(
        preview.col + preview.width <= 4 && preview.row + preview.height <= 4,
        "preview must stay inside the grid, got {preview:?}"
    );
}

/// The same protection for the resize path: width/height clamping must
/// saturate when the start rect exceeds the grid.
#[test]
fn resize_with_rect_larger_than_grid_does_not_underflow() {
    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let item = GridItem::new(GridRect::new(3, 3, 5, 5), RectView::new())
        .edit_mode(true)
        .grid_config(GridConfig {
            columns: 4,
            rows: 4,
            gap: 0.0,
            padding: 0.0,
        });
    let mut element = item.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 400.0)),
        &mut layout_ctx,
    );
    element.set_container_size(Size::new(400.0, 400.0));

    let rect = *element.grid_rect();
    assert!(
        rect.col + rect.width <= 4 && rect.row + rect.height <= 4,
        "rect must be clamped into the grid, got {rect:?}"
    );

    let start = Point::new(390.0, 390.0);
    let mut handler = super::session::ResizeSessionHandler {
        start_mouse: start,
        edge: ResizeEdge::SE,
    };
    // Must not underflow even when the cursor runs far past the grid.
    drive_session_move(&mut handler, Point::new(800.0, 800.0), &mut element);
    let preview = element.preview_rect().copied().expect("preview exists");
    assert!(
        preview.col + preview.width <= 4 && preview.row + preview.height <= 4,
        "preview must stay inside the grid, got {preview:?}"
    );
}

// ============================================================================
// Audit J7c: session end reason decides commit vs revert.
// ============================================================================

fn drag_item_with_probe() -> (
    GridItemElement,
    std::sync::Arc<std::sync::Mutex<Option<GridRect>>>,
) {
    use std::sync::Mutex;

    let env = Environment::new();
    let mut build_ctx = BuildContext::new(&env);
    let mut owner = LayoutOwner::new();
    let transaction = Transaction::default();
    let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

    let moved: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
    let moved_clone = moved.clone();

    let item = GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new())
        .edit_mode(true)
        .grid_config(GridConfig {
            columns: 4,
            rows: 4,
            gap: 0.0,
            padding: 0.0,
        })
        .on_move(move |r| {
            *moved_clone.lock().unwrap() = Some(r);
        });
    let mut element = item.build(&mut build_ctx);
    Element::layout(
        &mut element,
        BoxConstraints::tight(Size::new(400.0, 400.0)),
        &mut layout_ctx,
    );
    element.set_container_size(Size::new(400.0, 400.0));
    (element, moved)
}

/// Cancel-style end reasons must revert the drag: no `on_move`
/// callback, no preview left behind, gesture state back to idle.
#[test]
fn drag_session_reverts_on_cancel_style_end_reasons() {
    use kui::interaction::SessionEndReason;

    for reason in [
        SessionEndReason::PointerUpClaimed,
        SessionEndReason::WindowBlur,
        SessionEndReason::ExternalCancel,
    ] {
        let (mut element, moved) = drag_item_with_probe();
        let start = Point::new(50.0, 50.0);
        let mut handler = super::session::DragSessionHandler { start_mouse: start };

        drive_session_move(&mut handler, Point::new(150.0, 50.0), &mut element);
        assert!(element.is_dragging(), "{reason:?}: drag is live");

        drive_session_end_with_reason(&mut handler, Point::new(150.0, 50.0), &mut element, reason);

        assert!(!element.is_dragging(), "{reason:?}: revert clears state");
        assert_eq!(
            element.preview_rect(),
            None,
            "{reason:?}: revert drops the preview"
        );
        assert_eq!(
            *moved.lock().unwrap(),
            None,
            "{reason:?}: revert must NOT fire on_move"
        );
        assert_eq!(
            element.grid_rect(),
            &GridRect::new(0, 0, 2, 2),
            "{reason:?}: rect unchanged after revert"
        );
    }
}

/// `HandlerRequested` is a deliberate end (the handler itself asked to
/// finish) — it commits like a pointer-up.
#[test]
fn drag_session_commits_on_handler_requested_end() {
    use kui::interaction::SessionEndReason;

    let (mut element, moved) = drag_item_with_probe();
    let start = Point::new(50.0, 50.0);
    let mut handler = super::session::DragSessionHandler { start_mouse: start };

    drive_session_move(&mut handler, Point::new(150.0, 50.0), &mut element);
    drive_session_end_with_reason(
        &mut handler,
        Point::new(150.0, 50.0),
        &mut element,
        SessionEndReason::HandlerRequested,
    );

    assert!(!element.is_dragging());
    assert_eq!(
        *moved.lock().unwrap(),
        Some(GridRect::new(1, 0, 2, 2)),
        "HandlerRequested ends commit like pointer-up"
    );
}

/// Cancel-style end reasons must revert the resize as well.
#[test]
fn resize_session_reverts_on_cancel_style_end_reasons() {
    use kui::interaction::SessionEndReason;
    use std::sync::Mutex;

    for reason in [
        SessionEndReason::PointerUpClaimed,
        SessionEndReason::WindowBlur,
        SessionEndReason::ExternalCancel,
    ] {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let resized: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
        let resized_clone = resized.clone();
        let item = GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new())
            .edit_mode(true)
            .grid_config(GridConfig {
                columns: 4,
                rows: 4,
                gap: 0.0,
                padding: 0.0,
            })
            .on_resize(move |r| {
                *resized_clone.lock().unwrap() = Some(r);
            });
        let mut element = item.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(400.0, 400.0)),
            &mut layout_ctx,
        );
        element.set_container_size(Size::new(400.0, 400.0));

        let start = Point::new(190.0, 190.0);
        let mut handler = super::session::ResizeSessionHandler {
            start_mouse: start,
            edge: ResizeEdge::SE,
        };
        drive_session_move(&mut handler, Point::new(290.0, 290.0), &mut element);
        assert!(element.is_resizing(), "{reason:?}: resize is live");

        drive_session_end_with_reason(&mut handler, Point::new(290.0, 290.0), &mut element, reason);

        assert!(!element.is_resizing(), "{reason:?}: revert clears state");
        assert_eq!(
            element.preview_rect(),
            None,
            "{reason:?}: revert drops the preview"
        );
        assert_eq!(
            *resized.lock().unwrap(),
            None,
            "{reason:?}: revert must NOT fire on_resize"
        );
    }
}
