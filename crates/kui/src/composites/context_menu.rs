//! Context menu composite component.
//!
//! [`ContextMenu`] wraps any view and shows a [`MenuView`] in the unified
//! overlay layer when activated. Activation is right-click on the wrapped
//! content, or pressing the platform context-menu key (`Shift+F10` /
//! `VK_APPS`) while the content is focused. The overlay layer owns
//! placement, flipping, click-outside dismissal, Esc dismissal, and
//! z-order — context menus stack with tooltips, popups, and modals
//! consistently.
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::{ContextMenu, MenuItem};
//!
//! ContextMenu::new(
//!     my_content_view,
//!     vec![
//!         MenuItem::new("copy", "Copy"),
//!         MenuItem::separator(),
//!         MenuItem::new("delete", "Delete").danger(),
//!     ],
//! )
//! .on_select(|id| match id {
//!     "copy" => copy_selection(),
//!     "delete" => delete_item(),
//!     _ => {}
//! })
//! ```

use std::sync::Arc;

use parking_lot::Mutex;

use crate::component::retained::RetainedRemovals;
use crate::component::{
    AnyView, BuildContext, DirtyFlags, Element, ElementNode, EventContext, EventHandler,
    EventOutcome, InputEvent, Lifecycle, OverlayProvider, View,
};
use crate::interaction::ElementId;
use crate::layout::{BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::lifecycle::{LifecycleContext, MountContext};
use crate::overlay::{
    BarrierBehavior, FocusScopeBehavior, OverlayKind, OverlayRequest, OverlayRequestKey, Placement,
};
use crate::reconciler::Reconciler;
use crate::render::RenderContext;
use crate::scheduler::RedrawSignal;

use super::menu::{MenuItem, MenuStyle, MenuView};

/// Callback type for menu item selection.
type SelectCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// A view that shows a context menu via the overlay layer when right-clicked
/// (or activated via the platform context-menu key).
///
/// The menu itself is built lazily by an `OverlayRequest` factory each time
/// it is shown, so the items list always reflects the latest call site.
pub struct ContextMenu<V> {
    /// The wrapped content view.
    content: V,
    /// Menu items to display.
    items: Vec<MenuItem>,
    /// Called when a menu item is selected.
    on_select: Option<SelectCallback>,
    /// Optional menu styling override.
    ///
    /// When `None`, the menu inherits its colors from the active
    /// [`KuiControlTheme`](crate::environment::KuiControlTheme) the same
    /// way every other themed control does. When `Some`, the supplied
    /// style fully overrides the theme — match the client-app contract
    /// of ".style(...)" meaning "I want exactly this".
    style: Option<MenuStyle>,
}

impl<V> ContextMenu<V> {
    /// Create a new context menu wrapping the given view.
    pub fn new(content: V, items: Vec<MenuItem>) -> Self {
        Self {
            content,
            items,
            on_select: None,
            style: None,
        }
    }

    /// Set the selection callback.
    #[must_use]
    pub fn on_select<F: Fn(&str) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_select = Some(Arc::new(f));
        self
    }

    /// Override the menu style. When unset, the active control theme's
    /// menu colors apply.
    #[must_use]
    pub fn style(mut self, style: MenuStyle) -> Self {
        self.style = Some(style);
        self
    }
}

/// What activated the context menu and how it should be positioned.
#[derive(Debug, Clone, Copy)]
pub enum MenuTrigger {
    /// Pointer activation (right-click or context-menu mouse). Anchors at
    /// the cursor position in window coordinates.
    Cursor(Point),
    /// Keyboard activation (`Shift+F10` / `VK_APPS`). Anchors at the
    /// content's bounds with `BottomStart` placement, matching the
    /// platform convention for keyboard-triggered context menus.
    AnchorBottom,
}

/// Internal state for the menu overlay.
#[derive(Debug, Clone, Copy)]
enum MenuState {
    /// Menu is hidden.
    Closed,
    /// Menu is currently shown via the overlay layer.
    Open { trigger: MenuTrigger },
}

impl MenuState {
    fn is_open(self) -> bool {
        matches!(self, Self::Open { .. })
    }

    fn trigger(self) -> Option<MenuTrigger> {
        if let Self::Open { trigger } = self {
            Some(trigger)
        } else {
            None
        }
    }
}

/// Element backing for [`ContextMenu`].
pub struct ContextMenuElement {
    /// Stable element id for hit-test and focus integrations.
    id: ElementId,
    /// Wrapped content subtree.
    child: ElementNode,
    /// Cached child bounds in local coordinates.
    child_bounds: Rect,
    /// Anchor bounds in window coordinates, captured during `layout_children`.
    anchor_bounds: Rect,
    /// Menu items rendered when the overlay is shown.
    items: Vec<MenuItem>,
    /// Selection callback wired through to `MenuView::on_select`.
    on_select: Option<SelectCallback>,
    /// Optional menu styling forwarded to `MenuView`. When `None`,
    /// `MenuView` resolves colors from the active control theme.
    style: Option<MenuStyle>,
    /// Shared open/closed state. Mutated from `on_event`, the menu's
    /// own `on_select` callback, and the overlay layer's `on_dismiss`
    /// callback so external state remains a single source of truth.
    state: Arc<Mutex<MenuState>>,
    /// Stable declarative request key for diffing overlay requests
    /// across frames.
    request_key: OverlayRequestKey,
    /// Content generation stamped onto emitted requests (audit C-019).
    /// Bumped on every provider rebuild — items / style / callbacks may
    /// have changed — so the overlay sync runs the full fresh-props
    /// reconcile only across a generation change.
    content_generation: u64,
    /// Handle used by callbacks to request a repaint when state changes.
    /// Captured in `on_mount`.
    redraw_signal: Option<RedrawSignal>,
    retained: RetainedRemovals,
    dirty: DirtyFlags,
}

impl ContextMenuElement {
    /// Returns whether the menu is currently shown.
    pub fn is_open(&self) -> bool {
        self.state.lock().is_open()
    }

    /// Returns the active trigger for the menu, if any.
    pub fn trigger(&self) -> Option<MenuTrigger> {
        self.state.lock().trigger()
    }

    fn open_at(&self, trigger: MenuTrigger) {
        {
            let mut state = self.state.lock();
            *state = MenuState::Open { trigger };
        }
        self.request_redraw();
    }

    fn request_redraw(&self) {
        if let Some(signal) = &self.redraw_signal {
            signal.notify(crate::frame::Lane::Rebuild);
        }
    }

    fn build_overlay_request(&self, trigger: MenuTrigger) -> OverlayRequest {
        let placement = match trigger {
            MenuTrigger::Cursor(point) => Placement::Point(point),
            MenuTrigger::AnchorBottom => Placement::BottomStart,
        };
        // Only a keyboard-triggered menu anchors to the trigger rect, so
        // only that path resolves the absolute anchor post-layout. A
        // pointer-triggered menu is positioned at the explicit cursor
        // `Point` (already in window coords); leaving `anchor_element`
        // as `None` preserves that pointer position.
        let anchor_element = match trigger {
            MenuTrigger::Cursor(_) => None,
            MenuTrigger::AnchorBottom => Some(self.id),
        };

        let items = self.items.clone();
        let style = self.style.clone();
        let user_select = self.on_select.clone();
        let state = Arc::clone(&self.state);
        let redraw_signal = self.redraw_signal.clone();

        let close_on_select = move |id: &str| {
            if let Some(ref f) = user_select {
                f(id);
            }
            *state.lock() = MenuState::Closed;
            if let Some(signal) = &redraw_signal {
                signal.notify(crate::frame::Lane::Rebuild);
            }
        };

        let close_on_select = Arc::new(close_on_select);
        let view_factory: crate::overlay::OverlayViewFactory = Arc::new(move || {
            let on_select = Arc::clone(&close_on_select);
            // Only forward an explicit style — `MenuView::style` flips
            // the "explicit" flag and bypasses theme resolution, so we
            // must not pass a default-constructed style or the menu
            // will ignore the active `KuiControlTheme`.
            let menu = MenuView::new(items.clone()).on_select(move |id| on_select(id));
            let menu = match style.clone() {
                Some(s) => menu.style(s),
                None => menu,
            };
            Box::new(menu) as Box<dyn AnyView>
        });

        let dismiss_state = Arc::clone(&self.state);
        let dismiss_signal = self.redraw_signal.clone();
        let on_dismiss: crate::overlay::OverlayDismissCallback = Arc::new(move || {
            *dismiss_state.lock() = MenuState::Closed;
            if let Some(signal) = &dismiss_signal {
                signal.notify(crate::frame::Lane::Rebuild);
            }
        });

        OverlayRequest {
            key: self.request_key,
            kind: OverlayKind::Popup {
                anchor: self.anchor_bounds,
                placement,
                width: crate::overlay::PopupWidth::Window,
                callout: None,
            },
            view_factory,
            barrier: BarrierBehavior::DismissOnOutsidePress,
            focus_scope: FocusScopeBehavior::Inherit,
            dismiss_on_outside_press: true,
            dismiss_on_escape: true,
            on_dismiss: Some(on_dismiss),
            on_pop_attempt: None,
            focus_region_of: None,
            anchor_element,
            content_generation: self.content_generation,
        }
    }

    fn handle_pointer_open(&mut self, event: &InputEvent, bounds: Rect) -> Option<EventOutcome> {
        let InputEvent::MouseButton {
            button,
            pressed,
            modifiers,
            x,
            y,
            ..
        } = event
        else {
            return None;
        };
        if *pressed {
            return None;
        }

        // Right-click is the canonical pointer trigger on every platform.
        // On macOS, Ctrl+LeftClick is the platform-canonical secondary
        // click (Cocoa's "control-click") and must produce the same
        // result. We gate this to macOS so a Ctrl+LeftClick on Windows
        // and Linux remains a regular click.
        let is_secondary_click = *button == crate::input::MouseButton::Right
            || (cfg!(target_os = "macos")
                && *button == crate::input::MouseButton::Left
                && modifiers.control
                && !modifiers.shift
                && !modifiers.alt
                && !modifiers.super_key);
        if !is_secondary_click {
            return None;
        }
        let point = Point::new(*x, *y);
        if !bounds.contains(point) || self.items.is_empty() {
            return None;
        }
        self.open_at(MenuTrigger::Cursor(point));
        Some(EventOutcome::redraw())
    }

    fn handle_keyboard_open(&mut self, event: &InputEvent) -> Option<EventOutcome> {
        let InputEvent::Keyboard { event, .. } = event else {
            return None;
        };
        let crate::input::KeyboardEvent::Pressed {
            key,
            modifiers,
            repeat,
            ..
        } = event
        else {
            return None;
        };
        if *repeat || self.items.is_empty() {
            return None;
        }
        // Match the platform-canonical context-menu keys:
        // - `NamedKey::ContextMenu` (the dedicated PC menu key / VK_APPS)
        // - `Shift+F10` (traditional keyboard equivalent)
        //
        // Reaching this method via the bubble phase already implies the
        // wrapped subtree owns keyboard focus — that's the dispatch
        // contract for keyboard events, so no separate "contains focus"
        // query is needed.
        let is_context_menu_key =
            matches!(
                key,
                crate::input::Key::Named(crate::input::NamedKey::ContextMenu)
            ) || (matches!(key, crate::input::Key::Named(crate::input::NamedKey::F10))
                && modifiers.shift
                && !modifiers.control
                && !modifiers.alt
                && !modifiers.super_key);
        if !is_context_menu_key {
            return None;
        }
        self.open_at(MenuTrigger::AnchorBottom);
        Some(EventOutcome::redraw())
    }
}

impl<V: View> View for ContextMenu<V> {
    type Element = ContextMenuElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        ContextMenuElement {
            id: ElementId::new(),
            child: self.content.build_any(ctx),
            child_bounds: Rect::ZERO,
            anchor_bounds: Rect::ZERO,
            items: self.items.clone(),
            on_select: self.on_select.clone(),
            style: self.style.clone(),
            state: Arc::new(Mutex::new(MenuState::Closed)),
            request_key: OverlayRequestKey::new(),
            content_generation: 0,
            redraw_signal: None,
            retained: RetainedRemovals::default(),
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Wrapper delegation (audit G1 step 3): the anchored content's
    /// outcome passes through; menu-item config changes are
    /// content-level (the menu itself lives in the overlay tree).
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> crate::component::RebuildOutcome {
        use crate::component::RebuildOutcome;
        let (child_outcome, type_matched) =
            Reconciler::reconcile_any_with_outcome(&self.content, element.child.as_mut(), ctx);
        let child_outcome = if type_matched {
            child_outcome
        } else {
            let old = std::mem::replace(
                &mut element.child,
                Reconciler::build_settled(&self.content, ctx),
            );
            element.retained.retain_or_unmount(
                old,
                element.child_bounds,
                ctx.transaction(),
                &ctx.lifecycle_context(),
            );
            RebuildOutcome::StructureChanged
        };

        let items_changed = element.items.len() != self.items.len()
            || element
                .items
                .iter()
                .zip(self.items.iter())
                .any(|(a, b)| a.id != b.id || a.label() != b.label() || a.enabled != b.enabled);

        // Audit C-019: the re-emitted overlay factory captures the fresh
        // items / style / callbacks, so requests must cross the sync's
        // generation gate.
        element.content_generation = element.content_generation.wrapping_add(1);
        element.items = self.items.clone();
        element.on_select = self.on_select.clone();
        element.style = self.style.clone();
        element.dirty.clear_rebuild();

        let own = if items_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        };
        own.merge(child_outcome)
    }
}

impl Element for ContextMenuElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Transparent wrapper: forward our constraints to the child and adopt
        // its size for our own (so we don't change the parent's layout — an
        // `Empty` child stays 0x0).
        //
        // The anchor, however, is the FULL allocated AREA the wrapper was
        // offered (the bounded proposal), matching the old two-phase model
        // where `layout_children(bounds, ..)` captured the parent-assigned slot
        // — the `AnchorBottom` keyboard anchor and the popup `anchor` rect must
        // cover the whole content area, not collapse to a 0x0 `Empty` child.
        // It is still a LOCAL rect (origin ZERO): single-pass `layout` does not
        // know this element's window origin (the parent assigns it afterward
        // via cached_child_bounds), so the absolute offset is applied by the
        // event-time `bounds` in `on_event`. On an unbounded axis we fall back
        // to the child's measured extent.
        let child_size = ctx.layout_child(&mut self.child, constraints, true);
        let own = constraints.constrain(child_size);
        self.child_bounds = Rect::new(Point::ZERO, own);
        let anchor_size = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                own.width
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                own.height
            },
        );
        self.anchor_bounds = Rect::new(Point::ZERO, anchor_size);
        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        self.retained.render_untranslated(ctx, size);
        self.child.render_culled(ctx, size);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn as_overlay_provider(&self) -> Option<&dyn OverlayProvider> {
        Some(self)
    }

    fn as_overlay_provider_mut(&mut self) -> Option<&mut dyn OverlayProvider> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn children(&self) -> &[ElementNode] {
        std::slice::from_ref(&self.child)
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        std::slice::from_mut(&mut self.child)
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        std::slice::from_ref(&self.child_bounds)
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }
}

impl OverlayProvider for ContextMenuElement {
    /// Emit only the menu's own request. The wrapped content's providers
    /// are collected by the collection pass itself, which descends through
    /// this element; forwarding to the child here would emit its request a
    /// second time, and the overlay sync would build its content twice.
    fn collect_overlay_requests(&self, requests: &mut Vec<OverlayRequest>) {
        if let Some(trigger) = self.trigger() {
            requests.push(self.build_overlay_request(trigger));
        }
    }
}

impl Lifecycle for ContextMenuElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        self.redraw_signal = Some(ctx.redraw().clone());
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        self.retained.unmount_all();
        self.redraw_signal = None;
        // Ensure no stale overlay request lingers after unmount; the
        // overlay layer prunes any active request keyed by `request_key`
        // once we stop emitting it.
        *self.state.lock() = MenuState::Closed;
    }

    fn prune_completed_removals(&mut self, ctx: &LifecycleContext) -> bool {
        self.retained.prune_completed(ctx)
    }
}

impl EventHandler for ContextMenuElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if let Some(outcome) = self.handle_pointer_open(event, bounds) {
            return outcome;
        }
        if let Some(outcome) = self.handle_keyboard_open(event) {
            return outcome;
        }
        let child_bounds = Rect::new(
            Point::new(
                bounds.origin.x + self.child_bounds.origin.x,
                bounds.origin.y + self.child_bounds.origin.y,
            ),
            self.child_bounds.size,
        );
        self.child.on_event(event, ctx, child_bounds)
    }

    fn on_bubble(
        &mut self,
        event: &InputEvent,
        _ctx: &crate::component::EventContext,
        bounds: Rect,
    ) -> EventOutcome {
        // Right-click typically lands on an interactive descendant (the
        // wrapped content's clickable / background). The descendant is
        // the dispatch target for `on_event`; we receive the event here
        // during the bubble phase and open the menu before the parent
        // sees it.
        //
        // Keyboard activation (`NamedKey::ContextMenu`, `Shift+F10`)
        // also routes via the bubble phase because the focused
        // descendant is the dispatch target — the keyboard event reaches
        // us as it bubbles back up to the root.
        if let Some(outcome) = self.handle_pointer_open(event, bounds) {
            return outcome;
        }
        self.handle_keyboard_open(event)
            .unwrap_or_else(EventOutcome::ignored)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{Empty, EventTimestamp};
    use crate::environment::Environment;
    use crate::input::{Key, KeyboardEvent, Modifiers, NamedKey, PhysicalKey};

    fn make_items() -> Vec<MenuItem> {
        vec![
            MenuItem::new("copy", "Copy"),
            MenuItem::new("paste", "Paste"),
            MenuItem::separator(),
            MenuItem::new("delete", "Delete").danger(),
        ]
    }

    #[test]
    fn build_starts_closed_with_no_overlay() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let element = view.build(&mut ctx);

        assert_eq!(element.items.len(), 4);
        assert!(!element.is_open());

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        assert!(requests.is_empty());
    }

    #[test]
    fn right_click_inside_bounds_opens_at_cursor() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);
        // Mirror real layout so anchor_bounds is populated.
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        // Single-pass `layout` measures + positions. A pointer-triggered
        // menu anchors at the explicit cursor `Point` (already in window
        // coords), so it does NOT resolve `anchor_element` — `anchor_bounds`
        // is irrelevant for the Cursor path.
        element.layout(
            BoxConstraints::loose(Size::new(400.0, 300.0)),
            &mut layout_ctx,
        );

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 200.0,
                y: 150.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.needs_redraw());
        assert!(element.is_open());
        match element.trigger().unwrap() {
            MenuTrigger::Cursor(p) => assert_eq!(p, Point::new(200.0, 150.0)),
            other => panic!("expected cursor trigger, got {other:?}"),
        }

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        assert_eq!(requests.len(), 1);
        match &requests[0].kind {
            OverlayKind::Popup { placement, .. } => {
                assert!(matches!(placement, Placement::Point(p) if *p == Point::new(200.0, 150.0)));
            }
            other => panic!("expected Popup overlay kind, got {other:?}"),
        }
        // A pointer-triggered menu preserves the cursor position; it must
        // NOT resolve to an element anchor.
        assert_eq!(requests[0].anchor_element, None);
    }

    #[test]
    fn right_click_outside_bounds_is_ignored() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 500.0,
                y: 150.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_ignored());
        assert!(!element.is_open());
    }

    #[test]
    fn right_click_press_does_not_open() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: true,
                x: 200.0,
                y: 150.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_ignored());
        assert!(!element.is_open());
    }

    #[test]
    fn empty_items_do_not_open_on_right_click() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, vec![]);
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 200.0,
                y: 150.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert!(result.is_ignored());
        assert!(!element.is_open());

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        assert!(requests.is_empty());
    }

    #[test]
    fn selecting_item_closes_menu_and_invokes_callback() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let selected = Arc::new(parking_lot::Mutex::new(String::new()));
        let selected_clone = selected.clone();

        let view = ContextMenu::new(Empty, make_items()).on_select(move |id| {
            *selected_clone.lock() = id.to_string();
        });
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        // Single-pass `layout` measures + positions. This test opens at the
        // cursor (`Cursor` trigger), which anchors at the event point in
        // window coords — `anchor_bounds` is not consulted for that path.
        element.layout(
            BoxConstraints::loose(Size::new(400.0, 300.0)),
            &mut layout_ctx,
        );

        // Open via right-click.
        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 200.0,
                y: 150.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_open());

        // Build the overlay's MenuView from the request factory and dispatch
        // a left-click to it directly. This simulates the overlay layer
        // routing the click to the menu element.
        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        let request = requests.pop().unwrap();
        let menu_view = request.build_view();
        let mut menu_element = menu_view.build_any(&mut ctx);
        let mut menu_owner = crate::layout::LayoutOwner::new();
        let menu_transaction = crate::animation::Transaction::default();
        let mut menu_layout_ctx =
            crate::component::LayoutCtx::for_test(&mut menu_owner, &env, &menu_transaction);
        let menu_size = menu_element.layout(BoxConstraints::unbounded(), &mut menu_layout_ctx);
        let menu_bounds = Rect::from_xywh(200.0, 150.0, menu_size.width, menu_size.height);
        let click_y = 150.0 + 4.0 + 28.0 / 2.0; // Padding + half item
        menu_element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Left,
                pressed: false,
                x: 250.0,
                y: click_y,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            menu_bounds,
        );

        assert_eq!(*selected.lock(), "copy");
        assert!(!element.is_open());
    }

    #[test]
    fn second_right_click_repositions_menu() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 400.0, 300.0);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        // Single-pass `layout` measures + positions. Both right-clicks open
        // at the cursor (`Cursor` trigger), anchoring at the event point in
        // window coords — `anchor_bounds` is not consulted for that path.
        element.layout(
            BoxConstraints::loose(Size::new(400.0, 300.0)),
            &mut layout_ctx,
        );

        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 100.0,
                y: 100.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 250.0,
                y: 200.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        match element.trigger().unwrap() {
            MenuTrigger::Cursor(p) => assert_eq!(p, Point::new(250.0, 200.0)),
            other => panic!("expected cursor trigger, got {other:?}"),
        }

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        assert_eq!(requests.len(), 1);
        match &requests[0].kind {
            OverlayKind::Popup { placement, .. } => {
                assert!(matches!(placement, Placement::Point(p) if *p == Point::new(250.0, 200.0)));
            }
            other => panic!("expected Popup overlay kind, got {other:?}"),
        }
    }

    #[test]
    fn rebuild_propagates_item_changes() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view1 = ContextMenu::new(Empty, vec![MenuItem::new("a", "Alpha")]);
        let mut element = view1.build(&mut ctx);

        let view2 = ContextMenu::new(
            Empty,
            vec![MenuItem::new("a", "Alpha"), MenuItem::new("b", "Beta")],
        );
        let changed = view2.rebuild(&mut element, &mut ctx);

        assert!(changed);
        assert_eq!(element.items.len(), 2);
    }

    #[test]
    fn rebuild_with_no_change_returns_false() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let items = vec![MenuItem::new("a", "Alpha")];
        let view = ContextMenu::new(Empty, items.clone());
        let mut element = view.build(&mut ctx);

        let view2 = ContextMenu::new(Empty, items);
        let changed = view2.rebuild(&mut element, &mut ctx);
        assert!(!changed);
    }

    #[test]
    fn element_has_stable_id() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let element = view.build(&mut ctx);
        let _ = element.element_id();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ctrl_left_click_acts_as_secondary_click_on_macos() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);
        // layout-v2: single-pass `layout` measures + positions; the old
        // explicit `layout_children` pass is gone. anchor_bounds holds the
        // child's LOCAL rect (origin ZERO) — bounds here is at the window
        // origin, so anchor still equals bounds.
        element.layout(
            BoxConstraints::loose(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Left,
                pressed: false,
                modifiers: Modifiers {
                    shift: false,
                    control: true,
                    alt: false,
                    super_key: false,
                },
                x: 50.0,
                y: 20.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(result.needs_redraw());
        assert!(element.is_open());
        assert!(matches!(element.trigger(), Some(MenuTrigger::Cursor(_))));
    }

    #[test]
    fn plain_left_click_does_not_open_context_menu() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);

        let result = element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Left,
                pressed: false,
                modifiers: Modifiers::default(),
                x: 50.0,
                y: 20.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        // Returns whatever the child does; importantly the menu does NOT open.
        let _ = result;
        assert!(!element.is_open());
    }

    #[test]
    fn context_menu_key_opens_at_anchor_bottom() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);
        // layout-v2: single-pass `layout` measures + positions; the old
        // explicit `layout_children` pass is gone. anchor_bounds holds the
        // child's LOCAL rect (origin ZERO) — bounds here is at the window
        // origin, so anchor still equals bounds.
        element.layout(
            BoxConstraints::loose(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );

        let key_event = InputEvent::Keyboard {
            event: KeyboardEvent::Pressed {
                key: Key::Named(NamedKey::ContextMenu),
                physical_key: PhysicalKey::Unidentified,
                modifiers: Modifiers::default(),
                repeat: false,
                text: None,
            },
            timestamp: EventTimestamp::now(),
        };

        let result = element.on_event(&key_event, &EventContext::test_default(), bounds);
        assert!(result.needs_redraw());
        assert!(element.is_open());
        match element.trigger().unwrap() {
            MenuTrigger::AnchorBottom => {}
            other => panic!("expected AnchorBottom trigger, got {other:?}"),
        }

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        match &requests[0].kind {
            OverlayKind::Popup {
                placement, anchor, ..
            } => {
                assert!(matches!(placement, Placement::BottomStart));
                // `Element::layout` (no container) captures the LOCAL anchor
                // rect — here `bounds` is at the window origin, so the local
                // rect equals it. The absolute origin is resolved post-layout
                // via `anchor_element` (asserted below).
                assert_eq!(*anchor, bounds);
            }
            other => panic!("expected Popup, got {other:?}"),
        }
        // A keyboard-triggered menu anchors to the trigger rect, so it tags
        // the request with its element id for absolute-anchor resolution.
        assert_eq!(requests[0].anchor_element, Some(element.id));
    }

    #[test]
    fn shift_f10_opens_at_anchor_bottom() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);
        // layout-v2: single-pass `layout` measures + positions; the old
        // explicit `layout_children` pass is gone. anchor_bounds holds the
        // child's LOCAL rect (origin ZERO) — bounds here is at the window
        // origin, so anchor still equals bounds.
        element.layout(
            BoxConstraints::loose(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );

        let result = element.on_event(
            &InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::F10),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers {
                        shift: true,
                        control: false,
                        alt: false,
                        super_key: false,
                    },
                    repeat: false,
                    text: None,
                },
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(result.needs_redraw());
        assert!(element.is_open());
        assert!(matches!(element.trigger(), Some(MenuTrigger::AnchorBottom)));
    }

    #[test]
    fn plain_f10_does_not_open() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);

        let result = element.on_event(
            &InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::F10),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::default(),
                    repeat: false,
                    text: None,
                },
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(result.is_ignored());
        assert!(!element.is_open());
    }

    #[test]
    fn pointer_open_request_positions_at_cursor_point_not_anchor() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);

        // Single-pass `layout` only sees `constraints`: the element's window
        // origin is assigned by its parent afterward, so `anchor_bounds`
        // holds the LOCAL full-area rect (origin ZERO + bounded proposal).
        element.layout(
            BoxConstraints::loose(Size::new(120.0, 40.0)),
            &mut layout_ctx,
        );
        let bounds = Rect::from_xywh(50.0, 100.0, 120.0, 40.0);

        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 90.0,
                y: 120.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        let request = requests.pop().unwrap();
        match request.kind {
            OverlayKind::Popup {
                anchor, placement, ..
            } => {
                // A pointer-triggered menu is positioned by its `Placement::Point`
                // (the cursor in window coords), NOT by the anchor rect — so the
                // anchor stays the LOCAL rect and `anchor_element` is None,
                // preserving the cursor position end-to-end.
                assert!(matches!(placement, Placement::Point(p) if p == Point::new(90.0, 120.0)));
                assert_eq!(anchor, Rect::from_xywh(0.0, 0.0, 120.0, 40.0));
            }
            other => panic!("expected popup, got {other:?}"),
        }
        assert_eq!(
            request.anchor_element, None,
            "pointer-triggered menus keep the cursor Point; no element anchor",
        );
        assert_eq!(request.barrier, BarrierBehavior::DismissOnOutsidePress);
        assert!(request.dismiss_on_outside_press);
        assert!(request.dismiss_on_escape);
    }

    #[test]
    fn escape_keypress_alone_does_not_close_menu_locally() {
        // Esc dismissal is the overlay layer's responsibility once the
        // overlay request is shown — ContextMenu itself does not consume
        // Esc events because that would race with whichever element
        // currently owns keyboard focus.
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);
        // layout-v2: single-pass `layout` measures + positions; the old
        // explicit `layout_children` pass is gone. anchor_bounds holds the
        // child's LOCAL rect (origin ZERO) — bounds here is at the window
        // origin, so anchor still equals bounds.
        element.layout(
            BoxConstraints::loose(Size::new(200.0, 40.0)),
            &mut layout_ctx,
        );

        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 50.0,
                y: 20.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_open());

        // Forwarding Esc to the child is fine; the overlay layer's
        // dismiss_on_escape handles the actual close once the overlay
        // is registered. Here we just verify no spurious close.
        let _ = element.on_event(
            &InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::Escape),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::default(),
                    repeat: false,
                    text: None,
                },
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        let mut requests = Vec::new();
        element.collect_overlay_requests(&mut requests);
        let request = requests.pop().unwrap();
        assert!(request.dismiss_on_escape);
    }

    #[test]
    fn unmount_clears_open_state() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let view = ContextMenu::new(Empty, make_items());
        let mut element = view.build(&mut ctx);
        let bounds = Rect::from_xywh(0.0, 0.0, 200.0, 40.0);

        element.on_event(
            &InputEvent::MouseButton {
                button: crate::input::MouseButton::Right,
                pressed: false,
                x: 50.0,
                y: 20.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert!(element.is_open());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let mut mount_ctx =
            MountContext::new(runtime.handle().clone(), Arc::clone(&_harness.scheduler));
        element.on_mount(&mut mount_ctx);
        assert!(
            element.redraw_signal.is_some(),
            "precondition: mount captures the live redraw signal"
        );
        let lifecycle_ctx = crate::lifecycle::LifecycleContext::new(
            std::time::Instant::now(),
            crate::lifecycle::RuntimeContext::new(runtime.handle().clone()),
        );
        element.on_unmount(&lifecycle_ctx);
        assert!(!element.is_open());
        assert!(
            element.redraw_signal.is_none(),
            "unmount must release the redraw signal captured by the prior mount"
        );
    }
}
