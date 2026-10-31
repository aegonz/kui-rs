//! Frames with an anchored overlay shown away from the window origin.
//!
//! A popup or tooltip request carries its anchor element's LOCAL rect, the
//! one the provider captured at layout. The post-layout refresh resolves it
//! to window coordinates in the overlay layer's entry. A sync that compares
//! the request with that entry must compare like with like: an unchanged
//! request reports no change, so a frame with no dirt lays nothing out and
//! leaves the accessibility tree alone. A real move of the anchor must still
//! move the overlay on the frame that moves the anchor.

use super::*;
use crate::composites::{
    ContextMenu, MenuItem, ScrollOffset, ScrollViewElement, ScrollbarVisibility,
};
use crate::overlay::{Placement, PopupElement, TooltipElement};

/// No-dirt frames checked per scene, after the settle frames.
const FRAMES: usize = 4;

/// Frames produced after a scene is set up and before it is checked, so the
/// overlay's show, its first layout and its first accessibility emission are
/// behind it.
const SETTLE_FRAMES: usize = 4;

/// What one produced frame did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FrameFlags {
    /// `rebuild()` reported a tree or overlay change.
    rebuilt: bool,
    /// `rebuild()` left a layout pass to run.
    needs_layout: bool,
    /// The frame left the accessibility tree dirty.
    a11y_dirty: bool,
    /// The accessibility gate rebuilt and emitted the tree.
    a11y_emitted: bool,
}

const QUIET: FrameFlags = FrameFlags {
    rebuilt: false,
    needs_layout: false,
    a11y_dirty: false,
    a11y_emitted: false,
};

/// Produce one frame as the window's frame step does: rebuild, layout,
/// render, then the accessibility gate after publish, here unbounded.
fn produce_frame(container: &mut ViewContainer) -> FrameFlags {
    let rebuilt = container.rebuild();
    let needs_layout = container.needs_layout();
    container.layout();
    let a11y_dirty = container.a11y_dirty;
    let _ = container.render_recorded();
    let a11y_emitted = container
        .accessibility_update(rebuilt, crate::frame::WorkBudget::unbounded())
        .update
        .is_some();
    FrameFlags {
        rebuilt,
        needs_layout,
        a11y_dirty,
        a11y_emitted,
    }
}

fn settle(container: &mut ViewContainer) {
    for _ in 0..SETTLE_FRAMES {
        produce_frame(container);
    }
}

fn container_for(view_factory: ViewFactory, size: Size) -> ViewContainer {
    let (handle, tx) = test_runtime_and_channel();
    let mut container = ViewContainer::new(view_factory, handle, tx);
    container.resize(size);
    container
}

/// The id of the first element of type `T` in pre-order.
fn find_element_id<T: 'static>(node: &dyn AnyElement) -> Option<ElementId> {
    if node.as_any().is::<T>() {
        return Some(node.element_id());
    }
    node.children()
        .iter()
        .find_map(|child| find_element_id::<T>(child.as_ref()))
}

fn element_id_of<T: 'static>(container: &ViewContainer) -> ElementId {
    find_element_id::<T>(container.reconciler().root().expect("mounted tree"))
        .expect("the scene holds the anchored provider")
}

/// The anchor rect and placed bounds of the overlay at `index` in z-order.
fn overlay_geometry(container: &ViewContainer, index: usize) -> (Rect, Rect) {
    let entry = &container.overlay_layer().expect("overlay layer").entries()[index];
    let anchor = entry
        .kind
        .anchor()
        .unwrap_or_else(|| panic!("overlay {index} is a modal, not an anchored overlay"));
    (anchor, entry.bounds.expect("the overlay is laid out"))
}

/// Window bounds of `id` from the laid-out tree.
fn window_bounds(container: &ViewContainer, id: ElementId) -> Rect {
    container
        .element_bounds_current_geometry(id)
        .expect("the anchor element is laid out")
}

/// The placed bounds of the modal at the bottom of the overlay stack.
fn modal_bounds(container: &ViewContainer) -> Rect {
    container.overlay_layer().expect("layer").entries()[0]
        .bounds
        .expect("the modal is laid out")
}

/// Check `FRAMES` no-dirt frames with the scene's anchored overlay shown.
fn assert_no_dirt_frames_are_quiet(container: &mut ViewContainer, scene: &str) {
    let (anchor, bounds) = overlay_geometry(container, 0);
    assert!(
        anchor.origin.y > 0.0,
        "{scene}: precondition: the overlay is anchored away from the window origin, \
         its anchor is {anchor:?}"
    );
    let mut frames = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        assert!(
            !container.needs_rebuild()
                && !container.has_pending_dirty()
                && !container.needs_layout()
                && !container.overlay_sync_pending,
            "{scene}: frame {frame} must start with no dirt, so rebuild() takes the \
             catch-all overlay sync"
        );
        frames.push(produce_frame(container));
    }
    assert!(
        frames.iter().all(|flags| *flags == QUIET),
        "{scene}: an unchanged anchored overlay must leave a no-dirt frame quiet: \
         no reported change, no layout pass and no accessibility work; the frames \
         were {frames:?}"
    );
    assert_eq!(
        overlay_geometry(container, 0),
        (anchor, bounds),
        "{scene}: the overlay stays where it was"
    );
}

/// A text tooltip on the second child of a stack, hovered.
fn hovered_tooltip_scene() -> ViewContainer {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Toolbar"),
            RectView::new()
                .size(120.0, 40.0)
                .tooltip("Help")
                .delay(Duration::ZERO),
            TextView::new("status"),
        )))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    produce_frame(&mut container);
    let anchor = window_bounds(&container, element_id_of::<TooltipElement>(&container));
    container.handle_input(InputEvent::MouseMoved {
        x: anchor.left() + anchor.width() * 0.5,
        y: anchor.top() + anchor.height() * 0.5,
        timestamp: EventTimestamp::now(),
    });
    settle(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the tooltip is shown"
    );
    container
}

#[test]
fn a_no_dirt_frame_with_a_tooltip_away_from_the_origin_is_quiet() {
    let mut container = hovered_tooltip_scene();
    assert_no_dirt_frames_are_quiet(&mut container, "hovered tooltip");
}

#[test]
fn a_no_dirt_frame_with_a_popup_away_from_the_origin_is_quiet() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Toolbar"),
            RectView::new()
                .size(120.0, 40.0)
                .with_popup(true, || TextView::new("popup").frame_size(100.0, 30.0)),
            TextView::new("status"),
        )))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the popup is shown"
    );
    assert_no_dirt_frames_are_quiet(&mut container, "shown popup");
}

/// A context menu opened from the keyboard anchors below its content, which
/// sits away from the window origin, through the same anchor element path as
/// a popup; its no-dirt frames are quiet too. A menu opened at the pointer
/// names no anchor element and keeps its window point as it is.
#[test]
fn a_no_dirt_frame_with_a_keyboard_opened_context_menu_away_from_the_origin_is_quiet() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(VStack::new((
            TextView::new("Toolbar"),
            ContextMenu::new(Button::text("Actions"), vec![MenuItem::new("copy", "Copy")]),
            TextView::new("status"),
        )))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    produce_frame(&mut container);
    container.handle_input(InputEvent::WindowFocusGained {
        timestamp: EventTimestamp::now(),
    });
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::Tab),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));
    container.handle_input(keyboard_key_event(
        Key::Named(NamedKey::ContextMenu),
        PhysicalKey::Unidentified,
        Modifiers::empty(),
    ));
    settle(&mut container);
    let entries = container.overlay_layer().expect("layer").entries();
    assert_eq!(entries.len(), 1, "precondition: the context menu is shown");
    assert!(
        matches!(
            entries[0].kind,
            OverlayKind::Popup {
                placement: Placement::BottomStart,
                ..
            }
        ),
        "precondition: the menu opened from the keyboard, below its content"
    );
    assert_no_dirt_frames_are_quiet(&mut container, "keyboard-opened context menu");
}

/// A pointer move that stays inside a tooltip's trigger changes no request,
/// so its frame lays nothing out either.
#[test]
fn a_pointer_move_inside_a_tooltip_trigger_lays_nothing_out() {
    let mut container = hovered_tooltip_scene();
    let anchor = window_bounds(&container, element_id_of::<TooltipElement>(&container));
    let before = overlay_geometry(&container, 0);
    container.handle_input(InputEvent::MouseMoved {
        x: anchor.left() + 4.0,
        y: anchor.top() + 4.0,
        timestamp: EventTimestamp::now(),
    });
    let flags = produce_frame(&mut container);
    assert!(
        !flags.rebuilt && !flags.needs_layout,
        "a move inside the trigger must not lay the window out, the frame was {flags:?}"
    );
    assert_eq!(overlay_geometry(&container, 0), before);
}

/// The popup's trigger moves down when the header above it grows: the frame
/// that lays out the new header also moves the popup.
#[test]
fn a_trigger_moved_by_layout_moves_its_popup_on_the_same_frame() {
    let header = Observable::new(20.0_f32);
    let view_header = header.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let view_header = view_header.clone();
        Box::new(Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
            VStack::new((
                RectView::new().size(120.0, ctx.read(&view_header)),
                RectView::new()
                    .size(120.0, 40.0)
                    .with_popup(true, || TextView::new("popup").frame_size(100.0, 30.0)),
            ))
            .spacing(0.0)
        }))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    let popup_id = element_id_of::<PopupElement>(&container);
    let (anchor_before, bounds_before) = overlay_geometry(&container, 0);
    assert_eq!(
        anchor_before.origin,
        window_bounds(&container, popup_id).origin,
        "precondition: the popup is anchored at its trigger's window origin"
    );

    header.set(50.0);
    let flags = produce_frame(&mut container);
    assert!(flags.rebuilt, "the header change rebuilds the tree");

    let trigger = window_bounds(&container, popup_id);
    let (anchor, bounds) = overlay_geometry(&container, 0);
    assert_eq!(
        trigger.origin.y,
        anchor_before.origin.y + 30.0,
        "the trigger moved down by the header's growth"
    );
    assert_eq!(
        anchor,
        Rect::new(trigger.origin, anchor_before.size),
        "the popup's anchor follows its trigger on the same frame"
    );
    assert_eq!(
        bounds.origin.y,
        bounds_before.origin.y + 30.0,
        "the popup is placed against the moved anchor on the same frame"
    );
    assert!(
        flags.a11y_dirty,
        "the moved overlay's bounds reach the accessibility tree"
    );
}

/// A shown popup whose trigger sits 80 px down a vertical scroll view.
fn scrolled_popup_scene() -> ViewContainer {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            ScrollView::vertical(
                VStack::new((
                    RectView::new().size(200.0, 80.0),
                    RectView::new()
                        .size(120.0, 40.0)
                        .with_popup(true, || TextView::new("popup").frame_size(100.0, 30.0))
                        .dismiss_on_outside_click(false),
                    RectView::new().size(200.0, 400.0),
                ))
                .spacing(0.0),
            )
            .scrollbar_visibility(ScrollbarVisibility::Hidden)
            .frame_size(200.0, 200.0),
        )
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    container
}

/// The popup's trigger sits in a scroll view. A wheel scroll moves the
/// trigger in window space without changing its local rect; the frame after
/// the scroll moves the popup with it.
#[test]
fn a_scrolled_parent_moves_the_popup_on_the_next_frame() {
    let mut container = scrolled_popup_scene();
    let popup_id = element_id_of::<PopupElement>(&container);
    let trigger_before = window_bounds(&container, popup_id);
    let (anchor_before, bounds_before) = overlay_geometry(&container, 0);
    assert_eq!(
        anchor_before.origin, trigger_before.origin,
        "precondition: the popup is anchored at its trigger's window origin"
    );

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -30.0 },
        x: 40.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    let trigger = window_bounds(&container, popup_id);
    assert!(
        trigger.origin.y < trigger_before.origin.y,
        "precondition: the scroll moved the trigger up, from {trigger_before:?} to {trigger:?}"
    );
    let flags = produce_frame(&mut container);

    let (anchor, bounds) = overlay_geometry(&container, 0);
    let moved = trigger.origin.y - trigger_before.origin.y;
    assert_eq!(
        anchor,
        Rect::new(trigger.origin, anchor_before.size),
        "the popup's anchor follows the scrolled trigger on the frame after the scroll"
    );
    assert_eq!(
        bounds.origin.y,
        bounds_before.origin.y + moved,
        "the popup is placed against the scrolled anchor on the same frame"
    );
    assert!(
        flags.a11y_dirty,
        "the moved overlay's bounds reach the accessibility tree"
    );
}

/// A popup declared inside a modal's content is anchored to an element that
/// the overlay layer places. When a resize re-centres the modal, the frame
/// of the resize also moves the inner popup with it.
#[test]
fn a_popup_inside_a_modal_follows_the_modal_on_the_same_frame() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(Empty.with_modal(true, || {
            VStack::new((
                TextView::new("title"),
                RectView::new()
                    .size(80.0, 30.0)
                    .with_popup(true, || TextView::new("inner").frame_size(60.0, 20.0))
                    .dismiss_on_outside_click(false),
            ))
        }))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        2,
        "precondition: the modal and the popup inside it are shown"
    );
    let popup_id = element_id_of::<PopupElement>(&container);
    let (anchor_before, _) = overlay_geometry(&container, 1);
    assert_eq!(
        anchor_before.origin,
        window_bounds(&container, popup_id).origin,
        "precondition: the inner popup is anchored at its trigger's window origin"
    );

    container.resize(Size::new(360.0, 280.0));
    produce_frame(&mut container);

    let trigger = window_bounds(&container, popup_id);
    assert_ne!(
        trigger.origin, anchor_before.origin,
        "precondition: re-centring the modal moved the inner trigger"
    );
    let (anchor, _) = overlay_geometry(&container, 1);
    assert_eq!(
        anchor,
        Rect::new(trigger.origin, anchor_before.size),
        "the inner popup's anchor follows the re-centred modal on the frame of the resize"
    );
}

/// A trigger inside a modal grows without moving the modal. The layer lays
/// the modal's content out after the first anchor refresh, which therefore
/// still resolves the old local rect. Laying that content out again arms the
/// refresh round after the overlay placement, which collects the request
/// with the trigger's new local rect and resolves it, so the popup's anchor
/// takes the trigger's new rect on the frame of the growth and keeps it on
/// the frame after.
#[test]
fn a_trigger_resized_inside_a_modal_resizes_its_popup_anchor_on_the_same_frame() {
    let width = Observable::new(80.0_f32);
    let view_width = width.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let view_width = view_width.clone();
        Box::new(Empty.with_modal(true, move || {
            let view_width = view_width.clone();
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                VStack::new((
                    RectView::new().size(200.0, 20.0),
                    RectView::new()
                        .size(ctx.read(&view_width), 30.0)
                        .with_popup(true, || TextView::new("inner").frame_size(60.0, 20.0))
                        .dismiss_on_outside_click(false),
                ))
            })
        }))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    let modal_before = modal_bounds(&container);
    let popup_id = element_id_of::<PopupElement>(&container);
    assert_eq!(
        overlay_geometry(&container, 1).0,
        window_bounds(&container, popup_id),
        "precondition: the inner popup is anchored at its trigger's window rect"
    );

    width.set(120.0);
    produce_frame(&mut container);

    assert_eq!(
        modal_bounds(&container),
        modal_before,
        "precondition: the wider trigger fits the modal, which does not move"
    );
    let trigger = window_bounds(&container, popup_id);
    assert_eq!(trigger.size.width, 120.0, "precondition: the trigger grew");
    assert_eq!(
        overlay_geometry(&container, 1).0,
        trigger,
        "the inner popup's anchor takes the trigger's new rect on the frame of the growth"
    );

    produce_frame(&mut container);
    assert_eq!(
        overlay_geometry(&container, 1).0,
        trigger,
        "the inner popup's anchor keeps the trigger's new rect on the frame after"
    );
}

/// A trigger inside a modal moves when the content above it grows and the
/// content below it shrinks by as much. The modal keeps its bounds and the
/// trigger keeps its size, so neither the overlay placement nor the
/// request's local rect changes; only the reflow of the modal's content,
/// which the layer lays out after the anchor refresh, moves the trigger. The
/// frame of that reflow still moves the inner popup, and the popup stays
/// there on the frame after.
#[test]
fn a_trigger_moved_by_a_reflow_inside_a_modal_moves_its_popup_on_the_same_frame() {
    let header = Observable::new(20.0_f32);
    let view_header = header.clone();
    let view_factory: ViewFactory = Box::new(move || {
        let view_header = view_header.clone();
        Box::new(Empty.with_modal(true, move || {
            let view_header = view_header.clone();
            Reactive::scope(move |ctx: &mut ReactiveContext<'_>| {
                let header = ctx.read(&view_header);
                VStack::new((
                    RectView::new().size(200.0, header),
                    RectView::new()
                        .size(80.0, 30.0)
                        .with_popup(true, || TextView::new("inner").frame_size(60.0, 20.0))
                        .dismiss_on_outside_click(false),
                    RectView::new().size(200.0, 70.0 - header),
                ))
                .spacing(0.0)
            })
        }))
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    let modal_before = modal_bounds(&container);
    let popup_id = element_id_of::<PopupElement>(&container);
    let trigger_before = window_bounds(&container, popup_id);
    assert_eq!(
        overlay_geometry(&container, 1).0,
        trigger_before,
        "precondition: the inner popup is anchored at its trigger's window rect"
    );

    header.set(50.0);
    let flags = produce_frame(&mut container);

    assert!(
        flags.rebuilt,
        "the header change rebuilds the modal's content"
    );
    assert_eq!(
        modal_bounds(&container),
        modal_before,
        "precondition: the content keeps its height, so the modal does not move"
    );
    let trigger = window_bounds(&container, popup_id);
    assert_eq!(
        trigger,
        Rect::new(
            Point::new(trigger_before.origin.x, trigger_before.origin.y + 30.0),
            trigger_before.size
        ),
        "precondition: the reflow moved the trigger down by 30 and kept its size"
    );
    assert_eq!(
        overlay_geometry(&container, 1).0,
        trigger,
        "the inner popup's anchor follows the reflowed trigger on the frame of the reflow"
    );
    assert!(
        flags.a11y_dirty,
        "the moved popup's bounds reach the accessibility tree"
    );

    produce_frame(&mut container);
    assert_eq!(
        overlay_geometry(&container, 1).0,
        trigger,
        "the inner popup stays at its trigger on the frame after the reflow"
    );
}

/// Scroll the scene's scroll view down by 30 through
/// `ScrollViewElement::set_scroll_offset`, which moves the content's bounds
/// with no layout pass and reports nothing itself, then report the move
/// with `outcome` as the calling handler would. Check that the popup follows
/// its scrolled trigger on the next frame.
fn programmatic_scroll_moves_the_popup_on_the_next_frame(outcome: &EventOutcome, report: &str) {
    let mut container = scrolled_popup_scene();
    let popup_id = element_id_of::<PopupElement>(&container);
    let scroll_id = element_id_of::<ScrollViewElement>(&container);
    let trigger_before = window_bounds(&container, popup_id);
    let (anchor_before, _) = overlay_geometry(&container, 0);

    let root = container.reconciler.root_mut().expect("mounted tree");
    ViewContainer::find_element_mut(root, scroll_id)
        .and_then(|element| element.as_any_mut().downcast_mut::<ScrollViewElement>())
        .expect("the scene's scroll view")
        .set_scroll_offset(ScrollOffset::new(0.0, 30.0));
    container.apply_event_result(outcome);
    let trigger = window_bounds(&container, popup_id);
    assert_eq!(
        trigger.origin.y,
        trigger_before.origin.y - 30.0,
        "{report}: precondition: the scroll moved the trigger up by 30"
    );

    produce_frame(&mut container);
    assert_eq!(
        overlay_geometry(&container, 0).0,
        Rect::new(trigger.origin, anchor_before.size),
        "{report}: the popup's anchor follows the programmatically scrolled trigger on the \
         next frame"
    );
}

/// A caller that reports a programmatic scroll with a hit-test invalidation
/// beside the repaint, as the scroll methods' docs ask, has the popup follow
/// its scrolled trigger on the next frame.
#[test]
fn a_programmatic_scroll_reported_as_a_hit_test_moves_the_popup_on_the_next_frame() {
    programmatic_scroll_moves_the_popup_on_the_next_frame(
        &EventOutcome::redraw().or(EventOutcome::hit_test()),
        "hit test",
    );
}

/// A rebuild request beside the hit-test invalidation also moves the popup,
/// though the rebuild here reconciles to no change: an outcome's REBUILD
/// implies LAYOUT, so it schedules the layout pass the anchor refresh needs.
#[test]
fn a_programmatic_scroll_reported_beside_a_rebuild_moves_the_popup_on_the_next_frame() {
    programmatic_scroll_moves_the_popup_on_the_next_frame(
        &EventOutcome::redraw()
            .or(EventOutcome::hit_test())
            .or(EventOutcome::rebuild()),
        "hit test beside a rebuild",
    );
}

/// The id of the content child that the scene's scroll view moves when it
/// scrolls.
fn scroll_content_id(container: &ViewContainer) -> ElementId {
    fn find(node: &dyn AnyElement) -> Option<ElementId> {
        if node.as_any().is::<ScrollViewElement>() {
            return node.children().first().map(|child| child.element_id());
        }
        node.children()
            .iter()
            .find_map(|child| find(child.as_ref()))
    }
    find(container.reconciler().root().expect("mounted tree"))
        .expect("the scene holds a scroll view")
}

/// A wheel scroll of a scroll view whose content does not hold the popup's
/// trigger moves no anchor, so it schedules no layout pass: the frame after
/// the scroll lays nothing out and the popup stays where it was.
#[test]
fn a_scroll_that_moves_no_anchor_lays_nothing_out() {
    let view_factory: ViewFactory = Box::new(|| {
        Box::new(
            VStack::new((
                ScrollView::vertical(
                    VStack::new((
                        RectView::new().size(200.0, 80.0),
                        RectView::new().size(200.0, 400.0),
                    ))
                    .spacing(0.0),
                )
                .scrollbar_visibility(ScrollbarVisibility::Hidden)
                .frame_size(200.0, 100.0),
                RectView::new()
                    .size(120.0, 40.0)
                    .with_popup(true, || TextView::new("popup").frame_size(100.0, 30.0))
                    .dismiss_on_outside_click(false),
            ))
            .spacing(0.0),
        )
    });
    let mut container = container_for(view_factory, Size::new(320.0, 240.0));
    settle(&mut container);
    assert_eq!(
        container.overlay_layer().expect("layer").len(),
        1,
        "precondition: the popup is shown"
    );
    let content_id = scroll_content_id(&container);
    let content_before = window_bounds(&container, content_id);
    let before = overlay_geometry(&container, 0);
    assert!(
        !container.needs_layout(),
        "precondition: the scene is settled"
    );

    container.handle_pointer_signal_input(PointerSignalEvent::Scroll {
        delta: crate::input::ScrollDelta::Pixels { x: 0.0, y: -30.0 },
        x: 40.0,
        y: 20.0,
        timestamp: EventTimestamp::now(),
    });
    assert_eq!(
        window_bounds(&container, content_id).origin.y,
        content_before.origin.y - 30.0,
        "precondition: the scroll moved the scroll view's content up by 30"
    );
    assert!(
        !container.needs_layout(),
        "a scroll that moves no anchor must not schedule a layout pass"
    );

    let flags = produce_frame(&mut container);
    assert!(
        !flags.rebuilt && !flags.needs_layout,
        "the frame after a scroll that moves no anchor lays nothing out, it was {flags:?}"
    );
    assert_eq!(
        overlay_geometry(&container, 0),
        before,
        "the popup stays where it was"
    );
}
