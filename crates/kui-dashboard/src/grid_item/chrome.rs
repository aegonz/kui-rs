use super::{
    Arc, BoxConstraints, Color, CursorStyle, DirtyFlags, EdgeInsets, Element, ElementId,
    ElementNode, EventContext, EventHandler, EventOutcome, GridItemStyle, InputEvent, LayoutCtx,
    MouseButton, Point, Rect, RenderContext, Size, Stroke,
};

// ============================================================================
// Resize Handle Element (lightweight child for hit testing)
// ============================================================================

/// Resize handle element that sits above content for hit testing.
///
/// This element HAS an ElementId so it appears in the spatial index and can
/// receive events directly. On press it submits a `PointerSession` whose
/// holder is the parent `GridItemElement`; the dispatcher then routes
/// move + release through the session handler in `super::session`.
pub(super) struct ResizeHandleElement {
    /// Element ID for spatial index hit testing.
    pub(super) element_id: ElementId,
    /// Parent element ID used as the session holder. The session handler
    /// resolves this via `holder_mut::<GridItemElement>()` each callback.
    pub(super) parent_id: ElementId,
    /// Cached bounds in LOCAL coordinates (relative to GridItem origin).
    pub(super) bounds: Rect,
    /// Handle size from style.
    pub(super) handle_size: f32,
    /// Normal background color.
    pub(super) background_color: Color,
    /// Active background color.
    pub(super) active_background_color: Color,
    /// Normal icon color.
    pub(super) icon_color: Color,
    /// Active icon color.
    pub(super) active_icon_color: Color,
    /// Whether edit mode is active (handle only visible/interactive in edit mode).
    pub(super) edit_mode: bool,
    /// Whether resize is currently active (for visual feedback).
    pub(super) is_resizing: bool,
    /// Dirty flags.
    pub(super) dirty: DirtyFlags,
}

impl ResizeHandleElement {
    /// Create a new resize handle element.
    ///
    /// # Arguments
    /// * `style` - Grid item style
    /// * `edit_mode` - Whether edit mode is active
    /// * `parent_id` - ElementId of the parent GridItemElement (for capture override)
    pub(super) fn new(style: &GridItemStyle, edit_mode: bool, parent_id: ElementId) -> Self {
        Self {
            element_id: ElementId::new(),
            parent_id,
            bounds: Rect::ZERO,
            handle_size: style.resize_handle_size,
            background_color: style.valid_preview_color,
            active_background_color: style.valid_preview_color,
            icon_color: style.edit_border_color,
            active_icon_color: style.edit_border_color,
            edit_mode,
            is_resizing: false,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    /// Update the handle bounds (called during layout).
    pub(super) fn set_bounds(&mut self, bounds: Rect) {
        self.bounds = bounds;
    }

    /// Update edit mode state.
    pub(super) fn set_edit_mode(&mut self, edit_mode: bool) {
        self.edit_mode = edit_mode;
    }

    /// Update handle size (called during rebuild when style changes).
    pub(super) fn set_handle_size(&mut self, handle_size: f32) {
        self.handle_size = handle_size;
    }

    /// Update visual style.
    pub(super) fn update_style(&mut self, style: &GridItemStyle) {
        self.handle_size = style.resize_handle_size;
        self.background_color = style.valid_preview_color;
        self.active_background_color = style.valid_preview_color;
        self.icon_color = style.edit_border_color;
        self.active_icon_color = style.edit_border_color;
    }

    /// Update resizing state (for visual feedback).
    pub(super) fn set_resizing(&mut self, is_resizing: bool) {
        self.is_resizing = is_resizing;
    }
}

impl Element for ResizeHandleElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Handle size is fixed
        constraints.constrain(Size::new(self.handle_size, self.handle_size))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        if !self.edit_mode {
            return;
        }

        // Render at origin (0,0) since we're already transformed to handle position
        let handle_rect = Rect::from_xywh(0.0, 0.0, self.handle_size, self.handle_size);

        // Determine handle color based on state
        let handle_bg_color = if self.is_resizing {
            self.active_background_color
        } else {
            self.background_color
        };

        let icon_color = if self.is_resizing {
            self.active_icon_color
        } else {
            self.icon_color
        };

        // Draw handle background
        ctx.fill_rect(handle_rect, handle_bg_color);

        // Draw diagonal arrow (↘) using lines
        let cx = handle_rect.center().x;
        let cy = handle_rect.center().y;
        let arrow_size = 6.0;

        // Main diagonal line
        ctx.draw_line(
            Point::new(cx - arrow_size / 2.0, cy - arrow_size / 2.0),
            Point::new(cx + arrow_size / 2.0, cy + arrow_size / 2.0),
            Stroke::new(icon_color, 1.5),
        );

        // Arrow head - horizontal line
        ctx.draw_line(
            Point::new(cx + arrow_size / 2.0, cy + arrow_size / 2.0),
            Point::new(cx, cy + arrow_size / 2.0),
            Stroke::new(icon_color, 1.5),
        );

        // Arrow head - vertical line
        ctx.draw_line(
            Point::new(cx + arrow_size / 2.0, cy + arrow_size / 2.0),
            Point::new(cx + arrow_size / 2.0, cy),
            Stroke::new(icon_color, 1.5),
        );
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }

    fn participates_in_hit_testing(&self) -> bool {
        // The handle appears in the spatial index and receives events directly.
        true
    }

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        if self.edit_mode {
            Some(CursorStyle::ResizeSouthEast)
        } else {
            None
        }
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        EdgeInsets::ZERO
    }
}

// ============================================================================
// Edit Overlay Element (transparent layer for drag hit testing)
// ============================================================================

/// Transparent overlay element that covers the full widget area in edit mode.
///
/// This element sits above content in the z-order so the spatial index finds
/// it instead of content children. On press it submits a drag
/// `PointerSession` whose holder is the parent `GridItemElement`; the
/// dispatcher then routes move + release to the session handler in
/// `super::session`.
pub(super) struct EditOverlayElement {
    /// Element ID for spatial index hit testing.
    element_id: ElementId,
    /// Parent element ID used as the session holder.
    parent_id: ElementId,
    /// Whether edit mode is active (overlay only interactive in edit mode).
    edit_mode: bool,
    /// Dirty flags.
    dirty: DirtyFlags,
}

impl EditOverlayElement {
    pub(super) fn new(edit_mode: bool, parent_id: ElementId) -> Self {
        Self {
            element_id: ElementId::new(),
            parent_id,
            edit_mode,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    pub(super) fn set_edit_mode(&mut self, edit_mode: bool) {
        self.edit_mode = edit_mode;
    }
}

impl Element for EditOverlayElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // Fill whatever size is proposed: `proposal.resolve(Size::ZERO)` maps to
        // `constrain(Size::ZERO)` — tight axes pin to their value, loose/unbounded
        // axes collapse to zero. Filling a tight box is the container's contract.
        constraints.constrain(Size::ZERO)
    }

    fn render(&self, _ctx: &mut RenderContext, _size: Size) {
        // Fully transparent — no rendering
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }

    fn participates_in_hit_testing(&self) -> bool {
        // Only appear in the spatial index when edit mode is active.
        self.edit_mode
    }

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        if self.edit_mode {
            Some(CursorStyle::Grab)
        } else {
            None
        }
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        EdgeInsets::ZERO
    }
}

// ============================================================================
// Close Button Element (interactive child for close hit testing)
// ============================================================================

/// Close button element that sits above the edit overlay.
///
/// This element HAS an ElementId so it appears in the spatial index above
/// the edit overlay, allowing clicks to reach it instead of starting a drag.
/// It handles its own hover/press state and rendering.
pub(super) struct CloseButtonElement {
    /// Element ID for spatial index hit testing.
    element_id: ElementId,
    /// Close callback.
    on_close: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Button size.
    button_size: f32,
    /// Normal color.
    color: Color,
    /// Hover color.
    hover_color: Color,
    /// Whether edit mode is active.
    edit_mode: bool,
    /// Whether the button is visible (show_close_button && edit_mode).
    visible: bool,
    /// Hover state.
    hovered: bool,
    /// Press state.
    pressed: bool,
    /// Dirty flags.
    dirty: DirtyFlags,
}

impl CloseButtonElement {
    pub(super) fn new(style: &GridItemStyle, edit_mode: bool, visible: bool) -> Self {
        Self {
            element_id: ElementId::new(),
            on_close: None,
            button_size: style.close_button_size,
            color: style.close_button_color,
            hover_color: style.close_button_hover_color,
            edit_mode,
            visible: visible && edit_mode,
            hovered: false,
            pressed: false,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    pub(super) fn set_on_close(&mut self, on_close: Option<Arc<dyn Fn() + Send + Sync>>) {
        self.on_close = on_close;
    }

    pub(super) fn set_edit_mode(&mut self, edit_mode: bool) {
        self.edit_mode = edit_mode;
        if !edit_mode {
            self.hovered = false;
            self.pressed = false;
        }
    }

    pub(super) fn set_visible(&mut self, visible: bool) {
        self.visible = visible && self.edit_mode;
        if !self.visible {
            self.hovered = false;
            self.pressed = false;
        }
    }

    pub(super) fn update_style(&mut self, style: &GridItemStyle) {
        self.button_size = style.close_button_size;
        self.color = style.close_button_color;
        self.hover_color = style.close_button_hover_color;
    }
}

impl Element for CloseButtonElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        constraints.constrain(Size::new(self.button_size, self.button_size))
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        if !self.visible {
            return;
        }

        let btn_color = if self.hovered {
            self.hover_color
        } else {
            self.color
        };

        // Draw X using two lines within the button area
        let margin = 4.0;
        let x1 = margin;
        let y1 = margin;
        let x2 = self.button_size - margin;
        let y2 = self.button_size - margin;

        ctx.draw_line(
            Point::new(x1, y1),
            Point::new(x2, y2),
            Stroke::new(btn_color, 1.5),
        );
        ctx.draw_line(
            Point::new(x2, y1),
            Point::new(x1, y2),
            Stroke::new(btn_color, 1.5),
        );
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &[]
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut []
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &[]
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }

    fn participates_in_hit_testing(&self) -> bool {
        // Only appear in the spatial index when visible (edit mode + show_close_button).
        self.visible
    }

    fn cursor_style_at(&self, _local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        if self.visible {
            Some(CursorStyle::Pointer)
        } else {
            None
        }
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        EdgeInsets::ZERO
    }
}

impl EventHandler for ResizeHandleElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if !self.edit_mode {
            return EventOutcome::ignored();
        }

        // Mouse press on the handle starts a resize session whose holder
        // is the parent `GridItemElement`. The session handler in
        // `super::session` mutates the parent each move and commits on
        // pointer-up; this element gets out of the way.
        if let InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            ..
        } = event
        {
            let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
            let handle_local = Rect::from_xywh(0.0, 0.0, self.handle_size, self.handle_size);

            if handle_local.contains(local_pos) {
                let start = Point::new(*x, *y);
                if !ctx.request_session(super::session::resize_session(
                    self.parent_id,
                    start,
                    super::ResizeEdge::SE,
                )) {
                    return EventOutcome::ignored();
                }
                return EventOutcome::handled();
            }
        }

        EventOutcome::ignored()
    }
}

impl EventHandler for EditOverlayElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if !self.edit_mode {
            return EventOutcome::ignored();
        }

        // Press on the overlay starts a drag session whose holder is the
        // parent `GridItemElement`. The session handler in `super::session`
        // owns subsequent move + release dispatch.
        if let InputEvent::MouseButton {
            button: MouseButton::Left,
            pressed: true,
            x,
            y,
            ..
        } = event
        {
            let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
            let local_rect = Rect::from_xywh(0.0, 0.0, bounds.width(), bounds.height());

            if local_rect.contains(local_pos) {
                let start = Point::new(*x, *y);
                if !ctx.request_session(super::session::drag_session(self.parent_id, start)) {
                    return EventOutcome::ignored();
                }
                return EventOutcome::handled();
            }
        }

        EventOutcome::ignored()
    }
}

impl EventHandler for CloseButtonElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        if !self.visible {
            return EventOutcome::ignored();
        }

        match event {
            InputEvent::MouseMoved { x, y, .. } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                let hit = Rect::from_xywh(0.0, 0.0, self.button_size, self.button_size);
                let was_hovered = self.hovered;
                self.hovered = hit.contains(local_pos);
                if was_hovered != self.hovered {
                    EventOutcome::redraw()
                } else {
                    EventOutcome::ignored()
                }
            }
            InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed,
                x,
                y,
                ..
            } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);
                let hit = Rect::from_xywh(0.0, 0.0, self.button_size, self.button_size);

                if *pressed && hit.contains(local_pos) {
                    self.pressed = true;
                    EventOutcome::capture_current(ctx)
                } else if !*pressed && self.pressed {
                    self.pressed = false;
                    if hit.contains(local_pos)
                        && let Some(ref on_close) = self.on_close
                    {
                        on_close();
                    }
                    EventOutcome::release()
                } else {
                    EventOutcome::ignored()
                }
            }
            InputEvent::MouseLeft { .. } => {
                if self.hovered || self.pressed {
                    self.hovered = false;
                    self.pressed = false;
                    EventOutcome::redraw()
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }
}
