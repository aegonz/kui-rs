//! Grid item component with edit mode support.
//!
//! GridItem wraps content in a container that:
//! - In **view mode**: content fills the full widget area with no chrome
//! - In **edit mode**: shows border, close button, and resize handle
//!   - Drag anywhere to move
//!   - Resize via SE corner handle
//!   - Close button in top-right corner
//!
//! Used with [`GridLayout`](super::GridLayout) for dashboard-style layouts.

use kui::component::ElementNode;
use std::sync::Arc;

use kui::component::{
    AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler, EventOutcome,
    InputEvent, Lifecycle, View,
};
use kui::input::{CursorStyle, MouseButton};
use kui::interaction::ElementId;
use kui::layout::{BoxConstraints, EdgeInsets, LayoutCtx, Point, Rect, Size};
use kui::lifecycle::{LifecycleContext, MountContext};
use kui::render::{BoxStyle, RenderContext};
use kui::style::{Color, Stroke};

use crate::cell::{GridConfig, GridRect};
use crate::theme::DashboardTheme;

mod chrome;
mod session;

use chrome::{CloseButtonElement, EditOverlayElement, ResizeHandleElement};

/// Type alias for position validation callback.
pub type ValidatePositionFn = Arc<dyn Fn(&GridRect) -> bool + Send + Sync>;

/// Style configuration for grid item edit mode chrome.
///
/// In view mode, the widget has no chrome - content fills the full area.
/// In edit mode, a border, close button, and resize handle are shown.
#[derive(Clone, Debug, PartialEq)]
pub struct GridItemStyle {
    /// Border color in edit mode.
    pub edit_border_color: Color,
    /// Border width in edit mode.
    pub edit_border_width: f32,
    /// Corner radius for the container.
    pub corner_radius: f32,
    /// Close button size (width and height).
    pub close_button_size: f32,
    /// Close button color.
    pub close_button_color: Color,
    /// Close button hover color.
    pub close_button_hover_color: Color,
    /// Resize handle size.
    pub resize_handle_size: f32,
    /// Valid placement preview color.
    pub valid_preview_color: Color,
    /// Invalid placement preview color.
    pub invalid_preview_color: Color,
    /// Optional surface fill painted behind content in view mode. When
    /// `Some`, the item paints a rounded rect of this color at its
    /// bounds (using `corner_radius`) before children. `None` preserves
    /// the legacy behavior where the wrapped widget owns its own background.
    pub surface_fill: Option<Color>,
    /// Optional 1px+ border stroked over the surface fill in view mode.
    /// Matches `corner_radius` so the outline follows the rounded shape.
    pub surface_border: Option<Stroke>,
}

impl Default for GridItemStyle {
    fn default() -> Self {
        Self {
            edit_border_color: Color::rgb(0x89, 0xb4, 0xfa), // Blue (Catppuccin)
            edit_border_width: 2.0,
            corner_radius: 8.0,
            close_button_size: 16.0,
            close_button_color: Color::rgb(0x6c, 0x70, 0x86),
            close_button_hover_color: Color::rgb(0xf3, 0x8b, 0xa8),
            resize_handle_size: 16.0,
            valid_preview_color: Color::rgba(0x89, 0xb4, 0xfa, 0x40),
            invalid_preview_color: Color::rgba(0xf3, 0x8b, 0xa8, 0x40),
            surface_fill: None,
            surface_border: None,
        }
    }
}

/// Which edge or corner is being resized.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResizeEdge {
    N,
    S,
    E,
    W,
    NE,
    NW,
    SE,
    SW,
}

impl ResizeEdge {
    /// Returns true if this edge affects the width.
    pub fn affects_width(&self) -> bool {
        matches!(
            self,
            Self::E | Self::W | Self::NE | Self::NW | Self::SE | Self::SW
        )
    }

    /// Returns true if this edge affects the height.
    pub fn affects_height(&self) -> bool {
        matches!(
            self,
            Self::N | Self::S | Self::NE | Self::NW | Self::SE | Self::SW
        )
    }

    /// Returns true if this edge affects the left side (col position).
    pub fn affects_left(&self) -> bool {
        matches!(self, Self::W | Self::NW | Self::SW)
    }

    /// Returns true if this edge affects the top side (row position).
    pub fn affects_top(&self) -> bool {
        matches!(self, Self::N | Self::NE | Self::NW)
    }

    /// Convert to the appropriate cursor style.
    pub fn to_cursor_style(self) -> CursorStyle {
        match self {
            Self::N => CursorStyle::ResizeNorth,
            Self::S => CursorStyle::ResizeSouth,
            Self::E => CursorStyle::ResizeEast,
            Self::W => CursorStyle::ResizeWest,
            Self::NE => CursorStyle::ResizeNorthEast,
            Self::NW => CursorStyle::ResizeNorthWest,
            Self::SE => CursorStyle::ResizeSouthEast,
            Self::SW => CursorStyle::ResizeSouthWest,
        }
    }
}

/// A positioned widget container for grid layouts.
///
/// ```text
/// View mode:                    Edit mode:
/// ┌────────────────────────┐    ┌────────────────────[×]─┐
/// │                        │    │                        │
/// │      (content)         │    │      (content)         │
/// │                        │    │                        │
/// └────────────────────────┘    └────────────────────[↘]─┘
/// ```
///
/// In edit mode, widgets can be dragged anywhere and resized
/// using the SE corner handle.
///
/// Must be used as a child of [`GridLayout`](super::GridLayout).
pub struct GridItem<V: View> {
    /// Grid position and size (used by parent GridLayout).
    rect: GridRect,
    /// Child content view.
    child: V,
    /// Visual style for edit mode chrome.
    style: GridItemStyle,
    /// Whether to show the close button (only in edit mode).
    show_close_button: bool,
    /// Whether edit mode is active.
    edit_mode: bool,
    /// Grid configuration for coordinate conversion.
    grid_config: GridConfig,
    /// Callback when close button is clicked.
    on_close: Option<Arc<dyn Fn() + Send + Sync>>,
    /// Callback when widget is moved to a new position.
    on_move: Option<Arc<dyn Fn(GridRect) + Send + Sync>>,
    /// Callback when widget is resized.
    on_resize: Option<Arc<dyn Fn(GridRect) + Send + Sync>>,
    /// Callback to validate a proposed position (returns true if valid).
    validate_position: Option<ValidatePositionFn>,
}

impl<V: View> GridItem<V> {
    /// Create a new grid item.
    ///
    /// # Arguments
    ///
    /// * `rect` - Grid position and size in cells
    /// * `child` - Content view
    pub fn new(rect: GridRect, child: V) -> Self {
        Self {
            rect,
            child,
            style: GridItemStyle::default(),
            show_close_button: true,
            edit_mode: false,
            grid_config: GridConfig::default(),
            on_close: None,
            on_move: None,
            on_resize: None,
            validate_position: None,
        }
    }

    /// Set a callback for when the close button is clicked.
    pub fn on_close(mut self, f: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_close = Some(Arc::new(f));
        self
    }

    /// Set a callback for when the widget is moved.
    pub fn on_move(mut self, f: impl Fn(GridRect) + Send + Sync + 'static) -> Self {
        self.on_move = Some(Arc::new(f));
        self
    }

    /// Set a callback for when the widget is resized.
    pub fn on_resize(mut self, f: impl Fn(GridRect) + Send + Sync + 'static) -> Self {
        self.on_resize = Some(Arc::new(f));
        self
    }

    /// Set a callback to validate proposed positions.
    pub fn validate_position(
        mut self,
        f: impl Fn(&GridRect) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.validate_position = Some(Arc::new(f));
        self
    }

    /// Hide the close button.
    pub fn hide_close_button(mut self) -> Self {
        self.show_close_button = false;
        self
    }

    /// Enable or disable edit mode.
    pub fn edit_mode(mut self, enabled: bool) -> Self {
        self.edit_mode = enabled;
        self
    }

    /// Set the grid configuration (for coordinate conversion).
    pub fn grid_config(mut self, config: GridConfig) -> Self {
        self.grid_config = config;
        self
    }

    /// Set a custom style.
    ///
    /// Fields the caller leaves at `GridItemStyle::default()` baseline
    /// inherit from the active `DashboardTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    pub fn style(mut self, style: GridItemStyle) -> Self {
        self.style = style;
        self
    }

    /// Get the grid rect (for parent GridLayout).
    pub fn grid_rect(&self) -> &GridRect {
        &self.rect
    }

    fn resolve_style(&self, dashboard_theme: Option<&Arc<dyn DashboardTheme>>) -> GridItemStyle {
        let mut resolved = dashboard_theme
            .map(|theme| theme.grid_item())
            .unwrap_or_default();

        let baseline = GridItemStyle::default();
        if self.style.edit_border_color != baseline.edit_border_color {
            resolved.edit_border_color = self.style.edit_border_color;
        }
        if self.style.edit_border_width != baseline.edit_border_width {
            resolved.edit_border_width = self.style.edit_border_width;
        }
        if self.style.corner_radius != baseline.corner_radius {
            resolved.corner_radius = self.style.corner_radius;
        }
        if self.style.close_button_size != baseline.close_button_size {
            resolved.close_button_size = self.style.close_button_size;
        }
        if self.style.close_button_color != baseline.close_button_color {
            resolved.close_button_color = self.style.close_button_color;
        }
        if self.style.close_button_hover_color != baseline.close_button_hover_color {
            resolved.close_button_hover_color = self.style.close_button_hover_color;
        }
        if self.style.resize_handle_size != baseline.resize_handle_size {
            resolved.resize_handle_size = self.style.resize_handle_size;
        }
        if self.style.valid_preview_color != baseline.valid_preview_color {
            resolved.valid_preview_color = self.style.valid_preview_color;
        }
        if self.style.invalid_preview_color != baseline.invalid_preview_color {
            resolved.invalid_preview_color = self.style.invalid_preview_color;
        }
        if self.style.surface_fill != baseline.surface_fill {
            resolved.surface_fill = self.style.surface_fill;
        }
        if self.style.surface_border != baseline.surface_border {
            resolved.surface_border = self.style.surface_border;
        }
        resolved
    }
}

impl<V: View> View for GridItem<V> {
    type Element = GridItemElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let style = self.resolve_style(ctx.theme::<Arc<dyn DashboardTheme>>());
        // Create element_id first so we can pass it to child elements
        let element_id = ElementId::new();

        // Children: [0] content, [1] edit overlay, [2] close button, [3] resize handle
        // z-order: content < overlay < close button < resize handle
        let content = self.child.build_any(ctx);
        let edit_overlay = ElementNode::new(EditOverlayElement::new(self.edit_mode, element_id));
        let mut close_btn = CloseButtonElement::new(&style, self.edit_mode, self.show_close_button);
        close_btn.set_on_close(self.on_close.clone());
        let close_button = ElementNode::new(close_btn);
        let resize_handle = ElementNode::new(ResizeHandleElement::new(
            &style,
            self.edit_mode,
            element_id, // parent_id — chrome elements hand this to the session as the holder
        ));

        GridItemElement {
            rect: GridItemElement::clamp_rect_to_grid(self.rect, &self.grid_config),
            children: vec![content, edit_overlay, close_button, resize_handle],
            style,
            show_close_button: self.show_close_button,
            edit_mode: self.edit_mode,
            grid_config: self.grid_config,
            on_move: self.on_move.clone(),
            on_resize: self.on_resize.clone(),
            validate_position: self.validate_position.clone(),
            container_size: Size::ZERO,
            pixel_bounds: Rect::ZERO,
            child_bounds: [Rect::ZERO; 4],
            drag_state: DragState::Idle,
            drag_start_mouse: Point::ZERO,
            drag_start_rect: GridRect::default(),
            drag_offset_px: Point::ZERO,
            resize_state: ResizeState::Idle,
            resize_start_mouse: Point::ZERO,
            resize_start_rect: GridRect::default(),
            resize_offset_px: Size::ZERO,
            preview_rect: None,
            element_id,
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let mut changed = false;
        let style = self.resolve_style(ctx.theme::<Arc<dyn DashboardTheme>>());

        let incoming_rect = GridItemElement::clamp_rect_to_grid(self.rect, &self.grid_config);
        if element.rect != incoming_rect {
            element.rect = incoming_rect;
            changed = true;
        }

        if element.edit_mode != self.edit_mode {
            element.edit_mode = self.edit_mode;
            // Update child elements' edit_mode
            element.update_edit_overlay_edit_mode(self.edit_mode);
            element.update_close_button_edit_mode(self.edit_mode);
            // Recalculate close button visibility since visible = show && edit_mode
            element.update_close_button_visible(self.show_close_button);
            element.update_resize_handle_edit_mode(self.edit_mode);
            changed = true;
        }

        if element.show_close_button != self.show_close_button {
            element.show_close_button = self.show_close_button;
            element.update_close_button_visible(self.show_close_button);
            changed = true;
        }

        // Update resize handle size if style changed
        if element.style.resize_handle_size != style.resize_handle_size {
            element.update_resize_handle_size(style.resize_handle_size);
            changed = true;
        }

        if element.style != style {
            changed = true;
        }
        element.style = style.clone();
        element.update_close_button_style(&style);
        element.update_resize_handle_style(&style);
        element.update_close_button_on_close(self.on_close.clone());
        element.grid_config = self.grid_config;
        element.on_move = self.on_move.clone();
        element.on_resize = self.on_resize.clone();
        element.validate_position = self.validate_position.clone();

        // Rebuild content child (index 0)
        let child_changed = self.child.rebuild(
            element.children[0].as_any_mut().downcast_mut().unwrap(),
            ctx,
        );
        changed |= child_changed;

        element.dirty.clear_rebuild();
        changed
    }
}

/// Drag state for GridItemElement.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum DragState {
    #[default]
    Idle,
    Dragging,
}

/// Resize state for GridItemElement.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum ResizeState {
    #[default]
    Idle,
    Resizing(ResizeEdge),
}

/// Element backing for [`GridItem`].
pub struct GridItemElement {
    /// Grid position and size.
    rect: GridRect,
    /// Children: [0] content, [1] edit overlay, [2] close button, [3] resize handle.
    children: Vec<ElementNode>,
    /// Visual style for edit mode.
    style: GridItemStyle,
    /// Whether to show close button (only in edit mode).
    show_close_button: bool,
    /// Whether edit mode is active.
    edit_mode: bool,
    /// Grid configuration.
    grid_config: GridConfig,
    /// Move callback.
    on_move: Option<Arc<dyn Fn(GridRect) + Send + Sync>>,
    /// Resize callback.
    on_resize: Option<Arc<dyn Fn(GridRect) + Send + Sync>>,
    /// Position validation callback.
    validate_position: Option<ValidatePositionFn>,
    /// Container size (the full grid container, for cell size calculations).
    container_size: Size,
    /// Pixel bounds (set by parent GridLayout).
    pixel_bounds: Rect,
    /// Child bounds: [0] content, [1] edit overlay, [2] close button, [3] resize handle.
    child_bounds: [Rect; 4],
    /// Drag state.
    drag_state: DragState,
    /// Mouse position when drag started.
    drag_start_mouse: Point,
    /// Grid rect when drag started.
    drag_start_rect: GridRect,
    /// Pixel offset during active drag (for smooth visual movement).
    drag_offset_px: Point,
    /// Resize state.
    resize_state: ResizeState,
    /// Mouse position when resize started.
    resize_start_mouse: Point,
    /// Grid rect when resize started.
    resize_start_rect: GridRect,
    /// Pixel offset during active resize (for smooth visual sizing).
    resize_offset_px: Size,
    /// Preview rect during drag/resize (for snapping preview).
    preview_rect: Option<GridRect>,
    /// Element ID for hit testing.
    element_id: ElementId,
    /// Dirty flags.
    dirty: DirtyFlags,
}

impl GridItemElement {
    /// Index of content child in children array.
    const CONTENT_INDEX: usize = 0;
    /// Index of edit overlay child in children array.
    const OVERLAY_INDEX: usize = 1;
    /// Index of close button child in children array.
    const CLOSE_INDEX: usize = 2;
    /// Index of resize handle child in children array.
    const HANDLE_INDEX: usize = 3;

    /// Get the grid rect.
    pub fn grid_rect(&self) -> &GridRect {
        &self.rect
    }

    /// Set the container size (called by GridLayout during layout).
    ///
    /// Also clamps the stored rect into the current grid: a rect
    /// persisted from a larger layout must not survive outside a
    /// shrunk grid, where the drag/resize clamp math would otherwise
    /// underflow (audit J7b).
    pub fn set_container_size(&mut self, size: Size) {
        self.container_size = size;
        self.rect = Self::clamp_rect_to_grid(self.rect, &self.grid_config);
    }

    /// Clamp `rect` so it lies fully inside `config`'s grid, shrinking
    /// it to the grid dimensions first if it is outright larger. Keeps
    /// a minimum 1x1 footprint so degenerate configs stay renderable.
    fn clamp_rect_to_grid(rect: GridRect, config: &GridConfig) -> GridRect {
        let columns = config.columns.max(1);
        let rows = config.rows.max(1);
        let width = rect.width.clamp(1, columns);
        let height = rect.height.clamp(1, rows);
        let col = rect.col.min(columns - width);
        let row = rect.row.min(rows - height);
        GridRect::new(col, row, width, height)
    }

    /// Check if a position is valid (using the validation callback).
    fn is_valid_position(&self, rect: &GridRect) -> bool {
        self.validate_position
            .as_ref()
            .map(|v| v(rect))
            .unwrap_or(true)
    }

    /// Get the resize handle bounds (convenience accessor).
    fn resize_handle_bounds(&self) -> Rect {
        self.child_bounds[Self::HANDLE_INDEX]
    }

    /// Compute SE resize handle bounds (in LOCAL coordinates).
    fn compute_resize_handle_bounds(&self) -> Rect {
        if !self.edit_mode {
            return Rect::ZERO;
        }
        let s = self.style.resize_handle_size;
        // Position inside the widget, inset by 4px from the corner
        Rect::from_xywh(
            self.pixel_bounds.width() - s - 4.0,
            self.pixel_bounds.height() - s - 4.0,
            s,
            s,
        )
    }

    /// Update the edit overlay element's edit_mode state.
    fn update_edit_overlay_edit_mode(&mut self, edit_mode: bool) {
        if let Some(overlay) = self.children[Self::OVERLAY_INDEX]
            .as_any_mut()
            .downcast_mut::<EditOverlayElement>()
        {
            overlay.set_edit_mode(edit_mode);
        }
    }

    /// Update the close button element's edit_mode state.
    fn update_close_button_edit_mode(&mut self, edit_mode: bool) {
        if let Some(btn) = self.children[Self::CLOSE_INDEX]
            .as_any_mut()
            .downcast_mut::<CloseButtonElement>()
        {
            btn.set_edit_mode(edit_mode);
        }
    }

    /// Update the close button element's visibility.
    fn update_close_button_visible(&mut self, visible: bool) {
        if let Some(btn) = self.children[Self::CLOSE_INDEX]
            .as_any_mut()
            .downcast_mut::<CloseButtonElement>()
        {
            btn.set_visible(visible);
        }
    }

    /// Update the close button element's style.
    fn update_close_button_style(&mut self, style: &GridItemStyle) {
        if let Some(btn) = self.children[Self::CLOSE_INDEX]
            .as_any_mut()
            .downcast_mut::<CloseButtonElement>()
        {
            btn.update_style(style);
        }
    }

    /// Update the close button element's on_close callback.
    fn update_close_button_on_close(&mut self, on_close: Option<Arc<dyn Fn() + Send + Sync>>) {
        if let Some(btn) = self.children[Self::CLOSE_INDEX]
            .as_any_mut()
            .downcast_mut::<CloseButtonElement>()
        {
            btn.set_on_close(on_close);
        }
    }

    /// Update the resize handle element's edit_mode state.
    fn update_resize_handle_edit_mode(&mut self, edit_mode: bool) {
        if let Some(handle) = self.children[Self::HANDLE_INDEX]
            .as_any_mut()
            .downcast_mut::<ResizeHandleElement>()
        {
            handle.set_edit_mode(edit_mode);
        }
    }

    /// Update the resize handle element's resizing state.
    fn update_resize_handle_resizing(&mut self, is_resizing: bool) {
        if let Some(handle) = self.children[Self::HANDLE_INDEX]
            .as_any_mut()
            .downcast_mut::<ResizeHandleElement>()
        {
            handle.set_resizing(is_resizing);
        }
    }

    /// Update the resize handle element's size (when style changes).
    fn update_resize_handle_size(&mut self, handle_size: f32) {
        if let Some(handle) = self.children[Self::HANDLE_INDEX]
            .as_any_mut()
            .downcast_mut::<ResizeHandleElement>()
        {
            handle.set_handle_size(handle_size);
        }
    }

    /// Update the resize handle element's style.
    fn update_resize_handle_style(&mut self, style: &GridItemStyle) {
        if let Some(handle) = self.children[Self::HANDLE_INDEX]
            .as_any_mut()
            .downcast_mut::<ResizeHandleElement>()
        {
            handle.update_style(style);
        }
    }

    /// Snapshot start-of-drag state. Called from the drag session
    /// handler's first `on_move`, since the chrome element submitting
    /// the session cannot borrow the holder synchronously.
    pub(super) fn begin_drag(&mut self, start_mouse: Point) {
        self.drag_state = DragState::Dragging;
        self.drag_start_mouse = start_mouse;
        self.drag_start_rect = self.rect;
        self.preview_rect = Some(self.rect);
    }

    /// Snapshot start-of-resize state for `edge`. Counterpart to
    /// [`Self::begin_drag`] for the resize session handler.
    pub(super) fn begin_resize(&mut self, edge: ResizeEdge, start_mouse: Point) {
        self.resize_state = ResizeState::Resizing(edge);
        self.resize_start_mouse = start_mouse;
        self.resize_start_rect = self.rect;
        self.preview_rect = Some(self.rect);
        self.update_resize_handle_resizing(true);
    }

    /// Read-only accessor for session handlers to detect first-move
    /// initialization.
    pub(super) fn drag_state(&self) -> DragState {
        self.drag_state
    }

    /// Read-only accessor for session handlers to detect first-move
    /// initialization.
    pub(super) fn resize_state(&self) -> ResizeState {
        self.resize_state
    }

    /// Apply a drag delta from the live cursor. Returns `true` if the
    /// preview rect or pixel offset changed (so the host can request paint).
    pub(super) fn apply_drag_move(&mut self, cursor: Point) -> bool {
        if self.drag_state != DragState::Dragging {
            return false;
        }
        let delta = cursor - self.drag_start_mouse;
        let prev_offset = self.drag_offset_px;
        let prev_preview = self.preview_rect;

        self.drag_offset_px = delta;

        let (col_delta, row_delta) = self.pixel_to_cell_delta(delta, self.container_size);
        // `saturating_sub`: a persisted rect can exceed a shrunk grid
        // (audit J7b) - plain `-` underflows u16 and panics in debug.
        let max_col = self.grid_config.columns.saturating_sub(self.rect.width) as i16;
        let max_row = self.grid_config.rows.saturating_sub(self.rect.height) as i16;
        let new_col = (self.drag_start_rect.col as i16 + col_delta).clamp(0, max_col) as u16;
        let new_row = (self.drag_start_rect.row as i16 + row_delta).clamp(0, max_row) as u16;
        self.preview_rect = Some(GridRect::new(
            new_col,
            new_row,
            self.rect.width,
            self.rect.height,
        ));

        prev_offset != self.drag_offset_px || prev_preview != self.preview_rect
    }

    /// Commit the drag: fire `on_move` if the preview is valid and
    /// different from the current rect, then clear gesture state.
    pub(super) fn commit_drag(&mut self) {
        self.drag_state = DragState::Idle;
        self.drag_offset_px = Point::ZERO;
        if let Some(new_rect) = self.preview_rect.take()
            && self.is_valid_position(&new_rect)
            && new_rect != self.rect
            && let Some(ref on_move) = self.on_move
        {
            on_move(new_rect);
        }
    }

    /// Abandon the drag without firing callbacks: drop the preview and
    /// reset gesture state. Used when the session ends for any reason
    /// other than a deliberate finish (cancel, blur, deactivate, Esc) -
    /// committing on those would teleport the widget (audit J7c).
    pub(super) fn revert_drag(&mut self) {
        self.drag_state = DragState::Idle;
        self.drag_offset_px = Point::ZERO;
        self.preview_rect = None;
    }

    /// Apply a resize delta from the live cursor. Returns `true` if the
    /// preview rect or pixel offset changed.
    pub(super) fn apply_resize_move(&mut self, cursor: Point) -> bool {
        let ResizeState::Resizing(edge) = self.resize_state else {
            return false;
        };
        let delta = cursor - self.resize_start_mouse;
        let prev_offset = self.resize_offset_px;
        let prev_preview = self.preview_rect;

        self.resize_offset_px = Size::new(
            if edge.affects_width() { delta.x } else { 0.0 },
            if edge.affects_height() { delta.y } else { 0.0 },
        );

        let (col_delta, row_delta) = self.pixel_to_cell_delta(delta, self.container_size);
        let mut new_rect = self.resize_start_rect;
        if edge.affects_left() {
            let new_col = (new_rect.col as i16 + col_delta).max(0) as u16;
            let col_change = new_rect.col as i16 - new_col as i16;
            new_rect.col = new_col;
            new_rect.width = (new_rect.width as i16 + col_change).max(1) as u16;
        } else if edge.affects_width() {
            new_rect.width = (new_rect.width as i16 + col_delta).max(1) as u16;
        }
        if edge.affects_top() {
            let new_row = (new_rect.row as i16 + row_delta).max(0) as u16;
            let row_change = new_rect.row as i16 - new_row as i16;
            new_rect.row = new_row;
            new_rect.height = (new_rect.height as i16 + row_change).max(1) as u16;
        } else if edge.affects_height() {
            new_rect.height = (new_rect.height as i16 + row_delta).max(1) as u16;
        }
        // Saturate: `new_rect.col` can sit at/past the edge when the
        // start rect exceeded a shrunk grid (audit J7b).
        new_rect.width = new_rect
            .width
            .min(self.grid_config.columns.saturating_sub(new_rect.col))
            .max(1);
        new_rect.height = new_rect
            .height
            .min(self.grid_config.rows.saturating_sub(new_rect.row))
            .max(1);
        self.preview_rect = Some(new_rect);

        prev_offset != self.resize_offset_px || prev_preview != self.preview_rect
    }

    /// Commit the resize: fire `on_resize` if the preview is valid and
    /// different from the current rect, then clear gesture state.
    pub(super) fn commit_resize(&mut self) {
        self.resize_state = ResizeState::Idle;
        self.resize_offset_px = Size::ZERO;
        self.update_resize_handle_resizing(false);
        if let Some(new_rect) = self.preview_rect.take()
            && self.is_valid_position(&new_rect)
            && new_rect != self.rect
            && let Some(ref on_resize) = self.on_resize
        {
            on_resize(new_rect);
        }
    }

    /// Abandon the resize without firing callbacks. Counterpart to
    /// [`Self::revert_drag`] (audit J7c).
    pub(super) fn revert_resize(&mut self) {
        self.resize_state = ResizeState::Idle;
        self.resize_offset_px = Size::ZERO;
        self.update_resize_handle_resizing(false);
        self.preview_rect = None;
    }

    /// Convert pixel delta to grid cell delta.
    fn pixel_to_cell_delta(&self, pixel_delta: Point, container_size: Size) -> (i16, i16) {
        let cell_size = self.grid_config.cell_size(container_size);
        let cell_with_gap_w = cell_size.width + self.grid_config.gap;
        let cell_with_gap_h = cell_size.height + self.grid_config.gap;

        let col_delta = (pixel_delta.x / cell_with_gap_w).round() as i16;
        let row_delta = (pixel_delta.y / cell_with_gap_h).round() as i16;

        (col_delta, row_delta)
    }
    // Note: render_resize_handle is no longer needed - ResizeHandleElement renders itself.
}

impl Element for GridItemElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Single-pass: own size is the (bounded) area handed down by the
        // parent GridLayout, falling back to 100px on an unbounded axis to
        // match the legacy `to_finite(100.0)` behavior. Children are measured
        // and positioned in one pass; the old `layout_children` arrange step
        // is folded in below.
        let content_width = if constraints.has_bounded_width() {
            constraints.max.width
        } else {
            100.0
        };
        let content_height = if constraints.has_bounded_height() {
            constraints.max.height
        } else {
            100.0
        };
        let own = constraints.constrain(Size::new(content_width, content_height));

        // Store LOCAL pixel bounds (origin at 0,0)
        self.pixel_bounds = Rect::new(Point::ZERO, own);

        // Content + edit overlay fill the full widget area (LOCAL coords).
        self.child_bounds[Self::CONTENT_INDEX] = Rect::new(Point::ZERO, own);
        self.child_bounds[Self::OVERLAY_INDEX] = Rect::new(Point::ZERO, own);

        // Close button in top-right corner (LOCAL coordinates).
        if self.show_close_button && self.edit_mode {
            let btn_margin = 4.0;
            let s = self.style.close_button_size;
            self.child_bounds[Self::CLOSE_INDEX] =
                Rect::from_xywh(own.width - s - btn_margin, btn_margin, s, s);
        } else {
            self.child_bounds[Self::CLOSE_INDEX] = Rect::ZERO;
        }

        // SE resize handle (LOCAL coordinates).
        self.child_bounds[Self::HANDLE_INDEX] = self.compute_resize_handle_bounds();

        // Update the resize handle element's bounds.
        if let Some(handle) = self.children[Self::HANDLE_INDEX]
            .as_any_mut()
            .downcast_mut::<ResizeHandleElement>()
        {
            handle.set_bounds(self.child_bounds[Self::HANDLE_INDEX]);
        }

        // Lay out every child at its computed local size (the owner caches
        // each subtree). Content + overlay get the full area; the fixed-size
        // chrome elements get their computed handle/button bounds.
        for idx in 0..4 {
            let cb = self.child_bounds[idx];
            ctx.layout_child(
                &mut self.children[idx],
                BoxConstraints::tight(cb.size),
                true,
            );
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        use kui::layout::Transform2D;
        let bounds = Rect::new(Point::ZERO, size);

        // View-mode surface chrome: rounded fill + 1px outline. Painted
        // before content so children draw on top. In edit mode this is
        // hidden behind the edit border / shadow; same paint order works
        // because the surface color sits underneath.
        if let Some(fill) = self.style.surface_fill {
            ctx.fill_rounded_rect(bounds, self.style.corner_radius, fill);
        }
        if let Some(border) = self.style.surface_border {
            let box_style = BoxStyle::new()
                .stroke(border)
                .corner_radius(self.style.corner_radius);
            ctx.draw_rect(bounds, &box_style);
        }

        // Edit mode: draw border and shadow
        if self.edit_mode {
            let is_interacting = self.is_interacting();

            // Draw shadow/glow effect if dragging/resizing
            if is_interacting {
                let shadow_expand = 4.0;
                let shadow_color = Color::rgba(0x00, 0x00, 0x00, 0x25);
                let shadow_rect = Rect::from_xywh(
                    -shadow_expand / 2.0,
                    -shadow_expand / 2.0 + 2.0,
                    size.width + shadow_expand,
                    size.height + shadow_expand,
                );
                let shadow_style = BoxStyle::new()
                    .fill(shadow_color)
                    .corner_radius(self.style.corner_radius + shadow_expand / 2.0);
                ctx.draw_rect(shadow_rect, &shadow_style);
            }

            let border_color = if self.is_resizing() {
                Color::rgb(0xa6, 0xe3, 0xa1) // Green for resize
            } else {
                self.style.edit_border_color
            };

            let border_width = if is_interacting {
                self.style.edit_border_width + 1.0
            } else {
                self.style.edit_border_width
            };

            let box_style = BoxStyle::new()
                .stroke(Stroke::new(border_color, border_width))
                .corner_radius(self.style.corner_radius);
            ctx.draw_rect(bounds, &box_style);
        }

        // Clip all child content to widget bounds so nothing leaks outside
        ctx.push_clip(bounds);

        // Render content (fills full widget area)
        let content_bounds = self.child_bounds[Self::CONTENT_INDEX];
        ctx.push_transform(Transform2D::from_translation(content_bounds.origin));
        self.children[Self::CONTENT_INDEX].render_culled(ctx, content_bounds.size);
        ctx.pop_transform();

        // Edit overlay is transparent — no rendering needed

        // Render close button (only in edit mode, renders itself)
        let close_bounds = self.child_bounds[Self::CLOSE_INDEX];
        if self.edit_mode && close_bounds.width() > 0.0 {
            ctx.push_transform(Transform2D::from_translation(close_bounds.origin));
            self.children[Self::CLOSE_INDEX].render_culled(ctx, close_bounds.size);
            ctx.pop_transform();
        }

        // Render resize handle on top (only in edit mode)
        let handle_bounds = self.child_bounds[Self::HANDLE_INDEX];
        if self.edit_mode && handle_bounds.width() > 0.0 {
            ctx.push_transform(Transform2D::from_translation(handle_bounds.origin));
            self.children[Self::HANDLE_INDEX].render_culled(ctx, handle_bounds.size);
            ctx.pop_transform();
        }

        ctx.pop_clip();
    }

    /// `render` clips all child content to the widget bounds
    /// (`push_clip` above), so hit testing clamps descendant hit
    /// regions the same way (audit C-013). Chrome children (close
    /// button, resize handle) sit inside the widget rect with zero
    /// hit-test margins, so the own-bounds clamp never cuts them.
    fn clips_content(&self) -> bool {
        true
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.element_id
    }

    fn children(&self) -> &[ElementNode] {
        &self.children
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.children
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn dirty_flags(&self) -> DirtyFlags {
        self.dirty
    }

    fn dirty_flags_mut(&mut self) -> Option<&mut DirtyFlags> {
        Some(&mut self.dirty)
    }

    fn as_lifecycle(&self) -> Option<&dyn Lifecycle> {
        Some(self)
    }

    fn as_lifecycle_mut(&mut self) -> Option<&mut dyn Lifecycle> {
        Some(self)
    }

    fn cursor_style_at(&self, local_pos: Point, _bounds: Rect) -> Option<CursorStyle> {
        // Only show cursor changes in edit mode
        if !self.edit_mode {
            return None;
        }

        // During active resize, always show that edge's cursor
        if let ResizeState::Resizing(edge) = self.resize_state {
            return Some(edge.to_cursor_style());
        }

        // During active drag, show move cursor
        if self.drag_state == DragState::Dragging {
            return Some(CursorStyle::Move);
        }

        // Check SE resize handle (has priority - it's on top)
        if self.resize_handle_bounds().contains(local_pos) {
            return Some(CursorStyle::ResizeSouthEast);
        }

        // Note: Close button has its own ElementId and cursor_style_at returning Pointer.
        // The spatial index routes cursor queries directly to it.

        // Anywhere else in the widget shows grab cursor (for dragging)
        Some(CursorStyle::Grab)
    }

    fn hit_test_margin(&self) -> EdgeInsets {
        // Handle is fully inside widget bounds, no spatial index expansion needed
        EdgeInsets::ZERO
    }
}

impl GridItemElement {
    /// Get the current preview rect (if any) for rendering by GridLayout.
    pub fn preview_rect(&self) -> Option<&GridRect> {
        self.preview_rect.as_ref()
    }

    /// Check if this item is currently being dragged or resized.
    pub fn is_interacting(&self) -> bool {
        self.drag_state == DragState::Dragging || self.resize_state != ResizeState::Idle
    }

    /// Get current drag pixel offset (for smooth rendering).
    pub fn drag_offset_px(&self) -> Point {
        self.drag_offset_px
    }

    /// Get current resize pixel offset (for smooth rendering).
    pub fn resize_offset_px(&self) -> Size {
        self.resize_offset_px
    }

    /// Check if currently being dragged.
    pub fn is_dragging(&self) -> bool {
        self.drag_state == DragState::Dragging
    }

    /// Check if currently being resized.
    pub fn is_resizing(&self) -> bool {
        self.resize_state != ResizeState::Idle
    }

    /// Get the resize edge if resizing.
    pub fn resize_edge(&self) -> Option<ResizeEdge> {
        match self.resize_state {
            ResizeState::Resizing(edge) => Some(edge),
            _ => None,
        }
    }

    /// Check if a position is valid (public for GridLayout to use).
    pub fn is_position_valid(&self, rect: &GridRect) -> bool {
        self.is_valid_position(rect)
    }
}

impl Lifecycle for GridItemElement {
    fn on_mount(&mut self, ctx: &mut MountContext) {
        for child in &mut self.children {
            child.on_mount(ctx);
        }
    }

    fn on_unmount(&mut self, _ctx: &LifecycleContext) {
        for child in &mut self.children {
            child.on_unmount(_ctx);
        }
    }
}

impl EventHandler for GridItemElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Drag/resize gestures are owned by `PointerSession` handlers in
        // `super::session`. The session writes through `holder_mut` so
        // this element receives no pointer-move events while a gesture is
        // active — we only fall through to non-edit-mode forwarding here.
        let _ = self.edit_mode;

        // Helper to compute absolute content bounds
        let content_bounds = self.child_bounds[Self::CONTENT_INDEX];
        let absolute_content_bounds = Rect::new(
            Point::new(
                bounds.origin.x + content_bounds.origin.x,
                bounds.origin.y + content_bounds.origin.y,
            ),
            content_bounds.size,
        );

        // Note: Resize handle has its own ElementId, so clicks on it are routed directly
        // by the spatial index. We don't need to compute handle bounds here for forwarding.

        // Non-edit mode / fallback event handling
        // Note: Close button and resize handle are child elements with their own ElementIds.
        // They handle their own events via the spatial index. We only need to forward
        // events to the content child here.
        match event {
            InputEvent::MouseMoved { x, y, .. } => {
                let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);

                // Forward to content child if in content area
                if content_bounds.contains(local_pos) {
                    return self.children[Self::CONTENT_INDEX].on_event(
                        event,
                        ctx,
                        absolute_content_bounds,
                    );
                }

                EventOutcome::ignored()
            }

            InputEvent::PointerEntered { .. } => EventOutcome::ignored(),

            InputEvent::MouseLeft { .. } => {
                // Forward to content child
                self.children[Self::CONTENT_INDEX].on_event(event, ctx, absolute_content_bounds)
            }

            InputEvent::MouseButton { button, x, y, .. } => {
                if *button == MouseButton::Left {
                    let local_pos = Point::new(*x - bounds.origin.x, *y - bounds.origin.y);

                    // Forward to content child if in content area
                    if content_bounds.contains(local_pos) {
                        return self.children[Self::CONTENT_INDEX].on_event(
                            event,
                            ctx,
                            absolute_content_bounds,
                        );
                    }
                }

                EventOutcome::ignored()
            }

            _ => {
                // Forward other events to content child
                self.children[Self::CONTENT_INDEX].on_event(event, ctx, absolute_content_bounds)
            }
        }
    }
}
#[cfg(test)]
mod tests;
