//! End-to-end coverage for `GridItem` drag and resize through the
//! `ViewContainer` dispatch pipeline.
//!
//! These tests prove the migration to `PointerSession` keeps the public
//! contract: press on the edit overlay / SE resize handle, drag, release
//! — and the `on_move` / `on_resize` callbacks fire with the expected
//! cell-snapped rect.

use std::sync::{Arc, Mutex};

use kui::component::primitives::RectView;
use kui::component::{EventTimestamp, InputEvent};
use kui::input::{CursorStyle, Modifiers, MouseButton};
use kui::interaction::SessionRouting;
use kui::layout::Size;
use kui::{ViewContainer, ViewFactory};
use kui_dashboard::{GridConfig, GridItem, GridLayout, GridRect};

fn test_runtime_and_channel() -> (tokio::runtime::Handle, tokio::sync::mpsc::Sender<()>) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let handle = runtime.handle().clone();
    // Keep the runtime alive for the duration of the test by leaking it
    // — `ViewContainer` only needs the handle, and the runtime would
    // otherwise drop here and detach worker threads mid-test.
    Box::leak(Box::new(runtime));
    (handle, tx)
}

fn press(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: true,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

fn moved(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseMoved {
        x,
        y,
        timestamp: EventTimestamp::now(),
    }
}

fn release(x: f32, y: f32) -> InputEvent {
    InputEvent::MouseButton {
        button: MouseButton::Left,
        pressed: false,
        x,
        y,
        modifiers: Modifiers::default(),
        timestamp: EventTimestamp::now(),
    }
}

/// Press inside the edit overlay, drag one full cell east, release —
/// expect `on_move` to fire with the new grid position.
#[test]
fn drag_in_edit_mode_moves_widget_one_cell() {
    let (handle, tx) = test_runtime_and_channel();

    let captured: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
    let captured_clone = captured.clone();

    // Cell size = 400 / 4 = 100 px. Widget occupies cells (0,0)..(2,2).
    // Note: `GridItem::grid_config` must match the parent `GridLayout` so
    // the drag/resize math snaps to the same cell grid.
    let cfg = GridConfig::new(4, 4);
    let view_factory: ViewFactory = Box::new(move || {
        let captured_clone = captured_clone.clone();
        Box::new(
            GridLayout::new(cfg.columns, cfg.rows).children((GridItem::new(
                GridRect::new(0, 0, 2, 2),
                RectView::new(),
            )
            .edit_mode(true)
            .grid_config(cfg)
            .on_move(move |r| {
                *captured_clone.lock().unwrap() = Some(r);
            }),)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    // Press at (50, 50) — inside cell (0,0), well away from the close
    // button (top-right) and SE handle (bottom-right).
    container.handle_input(press(50.0, 50.0));
    let drag_session = container
        .interaction_state()
        .current_session()
        .expect("edit overlay press must start a session");
    let drag_session_id = drag_session.id;
    assert_eq!(drag_session.routing, SessionRouting::Exclusive);
    assert_eq!(drag_session.cursor_lock, Some(CursorStyle::Move));
    assert!(container.interaction_state().captured().is_none());
    // Drag east by 100 px (one cell).
    container.handle_input(moved(150.0, 50.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(drag_session_id),
    );
    container.handle_input(release(150.0, 50.0));

    let result = *captured.lock().unwrap();
    assert_eq!(
        result,
        Some(GridRect::new(1, 0, 2, 2)),
        "drag should move the widget one cell east"
    );
}

/// Press on the SE handle, drag one cell SE, release — expect
/// `on_resize` to fire with the larger grid rect.
#[test]
fn resize_handle_drag_grows_widget() {
    let (handle, tx) = test_runtime_and_channel();

    let captured: Arc<Mutex<Option<GridRect>>> = Arc::new(Mutex::new(None));
    let captured_clone = captured.clone();

    let cfg = GridConfig::new(4, 4);
    let view_factory: ViewFactory = Box::new(move || {
        let captured_clone = captured_clone.clone();
        Box::new(
            GridLayout::new(cfg.columns, cfg.rows).children((GridItem::new(
                GridRect::new(0, 0, 2, 2),
                RectView::new(),
            )
            .edit_mode(true)
            .grid_config(cfg)
            .on_resize(move |r| {
                *captured_clone.lock().unwrap() = Some(r);
            }),)),
        )
    });
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(Size::new(400.0, 400.0));
    container.rebuild();
    container.layout();

    // Widget bounds (0,0)..(200,200); SE handle sits inset by 4 px from
    // the corner with a 16 px square. Center: roughly (188, 188).
    container.handle_input(press(188.0, 188.0));
    let resize_session = container
        .interaction_state()
        .current_session()
        .expect("resize handle press must start a session");
    let resize_session_id = resize_session.id;
    assert_eq!(resize_session.routing, SessionRouting::Exclusive);
    assert_eq!(
        resize_session.cursor_lock,
        Some(CursorStyle::ResizeSouthEast),
    );
    assert!(container.interaction_state().captured().is_none());
    // Drag SE by 100 px on each axis (one cell each).
    container.handle_input(moved(288.0, 288.0));
    assert_eq!(
        container
            .interaction_state()
            .current_session()
            .map(|session| session.id),
        Some(resize_session_id),
    );
    container.handle_input(release(288.0, 288.0));

    let result = *captured.lock().unwrap();
    assert_eq!(
        result,
        Some(GridRect::new(0, 0, 3, 3)),
        "SE drag should grow the widget by one cell on each axis"
    );
}
