//! Cell-based grid layout for dashboard-style widget arrangement.
//!
//! GridLayout divides its available space into a grid of cells and positions
//! children (typically [`GridItem`]s) based on their `GridRect` coordinates.
//!
//! Unlike kui's CSS-grid-style [`Grid`](kui::component::layout::Grid),
//! GridLayout uses simple cell coordinates (column, row, width, height) for
//! positioning, similar to dashboard widgets.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::layout::{GridLayout, GridItem};
//! use kui::layout::GridRect;
//!
//! GridLayout::new(24, 16)
//!     .gap(8.0)
//!     .padding(8.0)
//!     .child(GridItem::new(GridRect::new(0, 0, 6, 4), "Clock", ClockWidget::new()))
//!     .child(GridItem::new(GridRect::new(6, 0, 12, 8), "Chart", ChartWidget::new()))
//! ```

use kui::component::ElementNode;
use kui::component::{
    AnyElement, AnyView, BuildContext, DirtyFlags, Element, EventContext, EventHandler,
    EventOutcome, InputEvent, View,
};
use kui::interaction::ElementId;
use kui::layout::{Axis, BoxConstraints, Flexibility, LayoutCtx, Point, Rect, Size};
use kui::render::{BoxStyle, RenderContext};
use kui::style::{Color, Stroke};

use crate::cell::GridConfig;
use crate::grid_item::GridItemElement;

/// A cell-based grid layout for positioning widgets.
///
/// Children are positioned according to their `GridRect` coordinates.
/// The grid divides available space into equal-sized cells with gaps.
pub struct GridLayout<C> {
    /// Grid configuration (columns, rows, gap, padding).
    config: GridConfig,
    /// Children to layout.
    children: C,
    /// Whether edit mode is active (shows grid dots).
    edit_mode: bool,
}

impl GridLayout<()> {
    /// Create a new grid layout with the specified dimensions.
    ///
    /// # Arguments
    ///
    /// * `columns` - Number of columns in the grid
    /// * `rows` - Number of rows in the grid
    pub fn new(columns: u16, rows: u16) -> Self {
        Self {
            config: GridConfig::new(columns, rows),
            children: (),
            edit_mode: false,
        }
    }

    /// Set the gap between cells.
    pub fn gap(mut self, gap: f32) -> Self {
        self.config.gap = gap;
        self
    }

    /// Set the padding around the grid edges.
    pub fn padding(mut self, padding: f32) -> Self {
        self.config.padding = padding;
        self
    }
}

impl<C> GridLayout<C> {
    /// Set the children of this grid layout.
    pub fn children<NewC>(self, children: NewC) -> GridLayout<NewC> {
        GridLayout {
            config: self.config,
            children,
            edit_mode: self.edit_mode,
        }
    }

    /// Get the grid configuration.
    pub fn config(&self) -> &GridConfig {
        &self.config
    }

    /// Enable or disable edit mode (shows grid dots).
    pub fn edit_mode(mut self, enabled: bool) -> Self {
        self.edit_mode = enabled;
        self
    }
}

// Implementation for tuple of children (static children)
macro_rules! impl_grid_layout_for_tuple {
    ($($idx:tt => $T:ident),*) => {
        impl<$($T: View),*> View for GridLayout<($($T,)*)>
        where
            $($T::Element: HasGridRect,)*
        {
            type Element = GridLayoutElement;

            fn build(&self, ctx: &mut BuildContext) -> Self::Element {
                let children: Vec<ElementNode> = vec![
                    $(self.children.$idx.build_any(ctx),)*
                ];
                let child_count = children.len();

                GridLayoutElement {
                    id: ElementId::new(),
                    config: self.config,
                    edit_mode: self.edit_mode,
                    children,
                    child_bounds: vec![Rect::ZERO; child_count],
                    dirty: DirtyFlags::needs_rebuild(),
                }
            }

            fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
                element.config = self.config;
                element.edit_mode = self.edit_mode;

                let mut changed = false;

                // Rebuild each child
                $(
                    if $idx < element.children.len() {
                        if let Some(child) = element.children[$idx].as_any_mut().downcast_mut::<$T::Element>() {
                            changed |= self.children.$idx.rebuild(child, ctx);
                        }
                    }
                )*

                element.dirty.clear_rebuild();
                changed
            }
        }
    };
}

impl_grid_layout_for_tuple!(0 => T0);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2, 3 => T3);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6);
impl_grid_layout_for_tuple!(0 => T0, 1 => T1, 2 => T2, 3 => T3, 4 => T4, 5 => T5, 6 => T6, 7 => T7);

/// Wrapper for a single dynamic-children view inside a [`GridLayout`].
///
/// Use this when the children are produced by a runtime view such as
/// `DynForEach` or `ForEach` that emits multiple children from one view. The
/// newtype is required so that the `View` impl for `GridLayout<DynChildren<C>>`
/// does not overlap with the macro-generated tuple impls under a downstream
/// crate's coherence rules.
///
/// # Example
///
/// ```ignore
/// use kui_dashboard::{DynChildren, GridLayout};
///
/// GridLayout::new(24, 16).children(DynChildren(DynForEach::new(
///     widgets,
///     |w| w.id,
///     |w| Box::new(GridItem::new(w.rect, content)),
/// )))
/// ```
pub struct DynChildren<C>(pub C);

/// Implementation for GridLayout with a single dynamic-children view.
impl<C: View> View for GridLayout<DynChildren<C>> {
    type Element = GridLayoutElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let child_element = self.children.0.build(ctx);
        let children: Vec<ElementNode> = vec![ElementNode::new(child_element)];

        GridLayoutElement {
            id: ElementId::new(),
            config: self.config,
            edit_mode: self.edit_mode,
            children,
            child_bounds: vec![Rect::ZERO],
            dirty: DirtyFlags::needs_rebuild(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        element.config = self.config;
        element.edit_mode = self.edit_mode;

        let mut changed = false;

        if let Some(first) = element.children.first_mut()
            && let Some(child) = first.as_any_mut().downcast_mut::<C::Element>()
        {
            changed = self.children.0.rebuild(child, ctx);
        }

        element.dirty.clear_rebuild();
        changed
    }
}

/// Trait for elements that have a GridRect.
pub trait HasGridRect {
    /// Get the grid rect for this element.
    fn grid_rect(&self) -> crate::cell::GridRect;
}

impl HasGridRect for GridItemElement {
    fn grid_rect(&self) -> crate::cell::GridRect {
        *self.grid_rect()
    }
}

/// Element backing for [`GridLayout`].
pub struct GridLayoutElement {
    id: ElementId,
    /// Grid configuration.
    config: GridConfig,
    /// Whether edit mode is active (shows grid dots).
    edit_mode: bool,
    /// Child elements.
    children: Vec<ElementNode>,
    /// Computed bounds for each child.
    child_bounds: Vec<Rect>,
    /// Dirty flags.
    dirty: DirtyFlags,
}

impl GridLayoutElement {
    /// Get the grid configuration.
    pub fn config(&self) -> &GridConfig {
        &self.config
    }

    /// Render grid dots at cell corners (visible in edit mode).
    fn render_grid_dots(&self, ctx: &mut RenderContext, bounds: Rect) {
        if !self.edit_mode {
            return;
        }

        let config = &self.config;
        let cell = config.cell_size(bounds.size);
        let dot_radius = 1.5; // 3px diameter
        let dot_color = Color::rgba(0x6c, 0x70, 0x86, 0x66); // gray, 40% opacity

        // Dots at cell corners (interior intersections only)
        // For columns=24, rows=16, we have 23 × 15 = 345 interior intersection points
        for row in 1..config.rows {
            for col in 1..config.columns {
                // Position at the corner where 4 cells meet
                // This is at the end of cell (col-1, row-1), which is:
                // x = padding + col * cell_width + (col-1) * gap + gap/2
                // Simplified: x = padding + col * (cell_width + gap) - gap/2
                let x = bounds.origin.x + config.padding + col as f32 * (cell.width + config.gap)
                    - config.gap / 2.0;
                let y = bounds.origin.y + config.padding + row as f32 * (cell.height + config.gap)
                    - config.gap / 2.0;

                ctx.fill_circle(Point::new(x, y), dot_radius, dot_color);
            }
        }
    }

    /// Render ghost preview rectangles for widgets being dragged/resized.
    fn render_widget_previews(&self, ctx: &mut RenderContext, bounds: Rect) {
        // Render previews for all interacting widgets
        for child in &self.children {
            self.render_child_preview(child.as_ref(), ctx, bounds);
        }
    }

    /// Render preview for a single child element (handles nested elements).
    fn render_child_preview(
        &self,
        element: &dyn AnyElement,
        ctx: &mut RenderContext,
        bounds: Rect,
    ) {
        if let Some(grid_item) = element.as_any().downcast_ref::<GridItemElement>() {
            if let Some(preview_rect) = grid_item.preview_rect() {
                let is_valid = grid_item.is_position_valid(preview_rect);

                // Convert grid rect to pixel rect
                let mut pixel_rect = self.config.to_pixel_rect(preview_rect, bounds.size);
                pixel_rect.origin.x += bounds.origin.x;
                pixel_rect.origin.y += bounds.origin.y;

                // Ghost preview style
                let fill_color = if is_valid {
                    Color::rgba(0x89, 0xb4, 0xfa, 0x30) // Blue, 18% opacity
                } else {
                    Color::rgba(0xf3, 0x8b, 0xa8, 0x30) // Red, 18% opacity
                };

                let border_color = if is_valid {
                    Color::rgba(0x89, 0xb4, 0xfa, 0x80) // Blue, 50% opacity
                } else {
                    Color::rgba(0xf3, 0x8b, 0xa8, 0x80) // Red, 50% opacity
                };

                // Draw ghost rectangle with dashed border
                let box_style = BoxStyle::new()
                    .fill(fill_color)
                    .stroke(Stroke::new(border_color, 2.0))
                    .corner_radius(8.0);

                ctx.draw_rect(pixel_rect, &box_style);
            }
        } else {
            // Recurse into wrapper elements
            for child in element.children() {
                self.render_child_preview(child.as_ref(), ctx, bounds);
            }
        }
    }
}

/// Calculate the visual bounds for a widget during interaction.
/// Applies pixel offsets for smooth dragging/resizing.
fn interactive_pixel_rect(grid_item: &GridItemElement, base_rect: Rect) -> Rect {
    if grid_item.is_dragging() {
        let offset = grid_item.drag_offset_px();
        Rect::from_xywh(
            base_rect.origin.x + offset.x,
            base_rect.origin.y + offset.y,
            base_rect.width(),
            base_rect.height(),
        )
    } else if grid_item.is_resizing() {
        let offset = grid_item.resize_offset_px();
        let edge = grid_item.resize_edge();

        // Handle different resize edges
        let (x, width) = if edge.map(|e| e.affects_left()).unwrap_or(false) {
            // Left edge moves, width changes inversely
            (
                base_rect.origin.x + offset.width,
                (base_rect.width() - offset.width).max(40.0),
            )
        } else if edge.map(|e| e.affects_width()).unwrap_or(false) {
            // Right edge - width changes, origin stays
            (
                base_rect.origin.x,
                (base_rect.width() + offset.width).max(40.0),
            )
        } else {
            (base_rect.origin.x, base_rect.width())
        };

        let (y, height) = if edge.map(|e| e.affects_top()).unwrap_or(false) {
            // Top edge moves, height changes inversely
            (
                base_rect.origin.y + offset.height,
                (base_rect.height() - offset.height).max(40.0),
            )
        } else if edge.map(|e| e.affects_height()).unwrap_or(false) {
            // Bottom edge - height changes, origin stays
            (
                base_rect.origin.y,
                (base_rect.height() + offset.height).max(40.0),
            )
        } else {
            (base_rect.origin.y, base_rect.height())
        };

        Rect::from_xywh(x, y, width, height)
    } else {
        base_rect
    }
}

impl Element for GridLayoutElement {
    fn element_id(&self) -> ElementId {
        self.id
    }

    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // GridLayout has no natural size — its cell math is undefined on
        // an unbounded proposal. Collapse to zero so the bug fails loudly
        // rather than hiding behind a magic-number phantom; the
        // `wants_fill` and `flexibility` overrides below opt this element
        // into Stack pass 2/3 fill so well-behaved parents never propose
        // unbounded to us in the first place.
        let available = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                0.0
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                0.0
            },
        );

        let config = self.config;

        // Single-pass: measure + position children in one walk. Each child's
        // LOCAL pixel rect (its grid cell) is stored in `child_bounds` for
        // hit testing — exactly what the old `layout_children` arrange step
        // recorded. Children are laid out at their cell size via the owner.
        self.child_bounds.clear();

        for child in self.children.iter_mut() {
            // Check if this is a direct GridItem
            if let Some(grid_item) = child.as_any_mut().downcast_mut::<GridItemElement>() {
                // Set the container size for correct cell calculations during drag/resize
                grid_item.set_container_size(available);
                let grid_rect = *grid_item.grid_rect();
                // pixel_rect is LOCAL (relative to this GridLayout's origin)
                let pixel_rect = config.to_pixel_rect(&grid_rect, available);
                // Store the TRUE local bounds for hit testing
                self.child_bounds.push(pixel_rect);
                ctx.layout_child(child, BoxConstraints::tight(pixel_rect.size), true);
            } else {
                // This is a wrapper element (e.g., DynForEach) - give it full LOCAL bounds
                // so hit testing will traverse into it to find nested GridItems
                let local_bounds = Rect::new(Point::ZERO, available);
                self.child_bounds.push(local_bounds);
                // Layout its nested children with grid positioning
                layout_nested_children(&config, child.as_mut(), available, ctx);
            }
        }

        constraints.constrain(available)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        use kui::layout::Transform2D;
        let bounds = Rect::new(Point::ZERO, size);
        let config = &self.config;

        // 1. Render grid dots first (underneath widgets)
        self.render_grid_dots(ctx, bounds);

        // 2. Render both direct children and nested children from wrappers
        // First pass: render non-interacting widgets
        for child in self.children.iter() {
            if let Some(grid_item) = child.as_any().downcast_ref::<GridItemElement>() {
                if !grid_item.is_interacting() {
                    let grid_rect = grid_item.grid_rect();
                    let pixel_rect = config.to_pixel_rect(grid_rect, size);
                    ctx.push_transform(Transform2D::from_translation(pixel_rect.origin));
                    child.render_culled(ctx, pixel_rect.size);
                    ctx.pop_transform();
                }
            } else {
                // Wrapper element - render non-interacting nested children
                render_nested_children(config, child.as_ref(), ctx, bounds, false);
            }
        }

        // 3. Render ghost previews for interacting widgets (shows snap target)
        self.render_widget_previews(ctx, bounds);

        // 4. Render interacting widgets on top (so they appear above the preview)
        for child in self.children.iter() {
            if let Some(grid_item) = child.as_any().downcast_ref::<GridItemElement>() {
                if grid_item.is_interacting() {
                    let grid_rect = grid_item.grid_rect();
                    let pixel_rect = config.to_pixel_rect(grid_rect, size);
                    // Apply pixel offset for smooth movement
                    let visual_rect = interactive_pixel_rect(grid_item, pixel_rect);
                    ctx.push_transform(Transform2D::from_translation(visual_rect.origin));
                    child.render_culled(ctx, visual_rect.size);
                    ctx.pop_transform();
                }
            } else {
                // Wrapper element - render interacting nested children
                render_nested_children(config, child.as_ref(), ctx, bounds, true);
            }
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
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

    fn flexibility(&self) -> Flexibility {
        Flexibility::Expandable
    }

    fn wants_fill(&self, _axis: Axis) -> bool {
        true
    }
}

// Helper functions for nested children (to avoid borrow checker issues)

fn layout_nested_children(
    config: &GridConfig,
    wrapper: &mut dyn AnyElement,
    available: Size,
    ctx: &mut LayoutCtx,
) {
    // First pass: compute each nested child's LOCAL pixel rect (its grid
    // cell). Done up front via immutable downcast so the mutable layout pass
    // below doesn't fight the borrow checker. `None` marks a non-GridItem
    // wrapper we recurse into.
    let local_rects: Vec<Option<Rect>> = wrapper
        .children()
        .iter()
        .map(|child| {
            child
                .as_any()
                .downcast_ref::<GridItemElement>()
                .map(|grid_item| config.to_pixel_rect(grid_item.grid_rect(), available))
        })
        .collect();

    // Second pass: lay out children at their cell size (the owner caches each
    // subtree) and recurse into deeper wrappers. Folds the old measure +
    // arrange passes into one.
    for (index, child) in wrapper.children_mut().iter_mut().enumerate() {
        if let Some(local_rect) = local_rects[index] {
            // Set container size for correct cell calculations during drag/resize
            if let Some(grid_item) = child.as_any_mut().downcast_mut::<GridItemElement>() {
                grid_item.set_container_size(available);
            }
            ctx.layout_child(child, BoxConstraints::tight(local_rect.size), true);
        } else {
            // Recursively handle deeper nesting
            layout_nested_children(config, child.as_mut(), available, ctx);
        }
    }

    // Update wrapper's cached child bounds with LOCAL bounds for
    // transform-based hit testing (the old `layout_children` arrange step).
    for (index, local_rect) in local_rects.iter().enumerate() {
        if let Some(local_rect) = local_rect {
            wrapper.set_child_bound(index, *local_rect);
        }
    }
}

fn render_nested_children(
    config: &GridConfig,
    wrapper: &dyn AnyElement,
    ctx: &mut RenderContext,
    bounds: Rect,
    interacting_only: bool,
) {
    use kui::layout::Transform2D;
    for child in wrapper.children() {
        if let Some(grid_item) = child.as_any().downcast_ref::<GridItemElement>() {
            let is_interacting = grid_item.is_interacting();

            // Skip based on filter
            if interacting_only != is_interacting {
                continue;
            }

            let grid_rect = grid_item.grid_rect();
            let pixel_rect = config.to_pixel_rect(grid_rect, bounds.size);

            // Apply pixel offset for smooth movement when interacting
            let visual_rect = if is_interacting {
                interactive_pixel_rect(grid_item, pixel_rect)
            } else {
                pixel_rect
            };

            ctx.push_transform(Transform2D::from_translation(visual_rect.origin));
            child.render_culled(ctx, visual_rect.size);
            ctx.pop_transform();
        } else {
            // Recursively handle deeper nesting
            render_nested_children(config, child.as_ref(), ctx, bounds, interacting_only);
        }
    }
}

fn dispatch_event_to_nested(
    config: &GridConfig,
    wrapper: &mut dyn AnyElement,
    event: &InputEvent,
    ctx: &EventContext,
    bounds: Rect,
    local_position: Option<Point>,
) -> EventOutcome {
    let available = bounds.size;

    for child in wrapper.children_mut() {
        // Check if this is a GridItemElement and get its properties
        let (local_rect, absolute_rect, is_interacting) =
            if let Some(grid_item) = child.as_any().downcast_ref::<GridItemElement>() {
                let grid_rect = grid_item.grid_rect();
                // LOCAL bounds for hit testing
                let local_rect = config.to_pixel_rect(grid_rect, available);
                // ABSOLUTE bounds for child's on_event
                let absolute_rect = Rect::new(
                    Point::new(
                        bounds.origin.x + local_rect.origin.x,
                        bounds.origin.y + local_rect.origin.y,
                    ),
                    local_rect.size,
                );
                (
                    Some(local_rect),
                    Some(absolute_rect),
                    grid_item.is_interacting(),
                )
            } else {
                (None, None, false)
            };

        if let (Some(local_rect), Some(absolute_rect)) = (local_rect, absolute_rect) {
            // This is a GridItemElement
            if let Some(local_pos) = local_position {
                // Hit test against LOCAL bounds (no expansion - handle is inside widget)
                if is_interacting || local_rect.contains(local_pos) {
                    let result = child.on_event(event, ctx, absolute_rect);
                    if result.is_handled() {
                        return result;
                    }
                }
            } else {
                let result = child.on_event(event, ctx, absolute_rect);
                if result.is_handled() {
                    return result;
                }
            }
        } else {
            // Recursively handle deeper nesting
            let result = dispatch_event_to_nested(
                config,
                child.as_mut(),
                event,
                ctx,
                bounds,
                local_position,
            );
            if result.is_handled() {
                return result;
            }
        }
    }

    EventOutcome::ignored()
}

impl EventHandler for GridLayoutElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        let config = self.config;

        // Convert screen coordinates to local coordinates for hit testing
        let local_position = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some(Point::new(*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        // Handle events for children
        for child in self.children.iter_mut() {
            if let Some(grid_item) = child.as_any().downcast_ref::<GridItemElement>() {
                // Direct GridItem - compute LOCAL bounds
                let grid_rect = grid_item.grid_rect();
                let local_rect = config.to_pixel_rect(grid_rect, bounds.size);
                // Compute ABSOLUTE bounds for passing to child's on_event
                let absolute_rect = Rect::new(
                    Point::new(
                        bounds.origin.x + local_rect.origin.x,
                        bounds.origin.y + local_rect.origin.y,
                    ),
                    local_rect.size,
                );

                if let Some(local_pos) = local_position {
                    // Hit test against LOCAL bounds (no expansion - handle is inside widget)
                    if local_rect.contains(local_pos) || grid_item.is_interacting() {
                        let result = child.on_event(event, ctx, absolute_rect);
                        if result.is_handled() {
                            return result;
                        }
                    }
                } else {
                    let result = child.on_event(event, ctx, absolute_rect);
                    if result.is_handled() {
                        return result;
                    }
                }
            } else {
                // Wrapper element - dispatch to nested children
                let result = dispatch_event_to_nested(
                    &config,
                    child.as_mut(),
                    event,
                    ctx,
                    bounds,
                    local_position,
                );
                if result.is_handled() {
                    return result;
                }
            }
        }

        EventOutcome::ignored()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::cell::GridRect;
    use crate::grid_item::GridItem;
    use kui::LayoutModifiers;
    use kui::animation::Transaction;
    use kui::component::layout::VStack;
    use kui::component::primitives::RectView;
    use kui::environment::Environment;
    use kui::layout::LayoutOwner;

    #[test]
    fn test_grid_layout_new() {
        let layout: GridLayout<()> = GridLayout::new(24, 16);
        assert_eq!(layout.config.columns, 24);
        assert_eq!(layout.config.rows, 16);
    }

    #[test]
    fn test_grid_layout_gap_padding() {
        let layout: GridLayout<()> = GridLayout::new(24, 16).gap(4.0).padding(12.0);
        assert_eq!(layout.config.gap, 4.0);
        assert_eq!(layout.config.padding, 12.0);
    }

    #[test]
    fn test_grid_layout_build_single_child() {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let layout = GridLayout::new(24, 16)
            .children((GridItem::new(GridRect::new(0, 0, 6, 4), RectView::new()),));

        let element = layout.build(&mut ctx);
        assert_eq!(element.children.len(), 1);
    }

    #[test]
    fn test_grid_layout_build_multiple_children() {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let layout = GridLayout::new(24, 16).children((
            GridItem::new(GridRect::new(0, 0, 6, 4), RectView::new()),
            GridItem::new(GridRect::new(6, 0, 8, 6), RectView::new()),
            GridItem::new(GridRect::new(0, 4, 6, 8), RectView::new()),
        ));

        let element = layout.build(&mut ctx);
        assert_eq!(element.children.len(), 3);
    }

    #[test]
    fn test_grid_layout_layout() {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(24, 16)
            .children((GridItem::new(GridRect::new(0, 0, 6, 4), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(1200.0, 800.0)),
            &mut layout_ctx,
        );

        // GridLayout fills available space
        assert_eq!(size.width, 1200.0);
        assert_eq!(size.height, 800.0);
    }

    #[test]
    fn test_grid_layout_child_bounds_include_padding_and_gaps() {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(4, 2)
            .gap(10.0)
            .padding(5.0)
            .children((GridItem::new(GridRect::new(1, 0, 2, 1), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(430.0, 210.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already populated cached_child_bounds
        // with LOCAL cell rects; no separate `layout_children` arrange step.

        let child_bounds = Element::cached_child_bounds(&element)[0];
        assert!((child_bounds.origin.x - 112.5).abs() < 0.01);
        assert!((child_bounds.origin.y - 5.0).abs() < 0.01);
        assert!((child_bounds.width() - 205.0).abs() < 0.01);
        assert!((child_bounds.height() - 95.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_positions_nested_grid_items() {
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let nested = VStack::new((
            GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),
            GridItem::new(GridRect::new(2, 1, 2, 1), RectView::new()),
        ));
        let layout = GridLayout::new(4, 2)
            .gap(10.0)
            .padding(5.0)
            .children(DynChildren(nested));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(430.0, 210.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` positions nested GridItems in LOCAL
        // coords inside the wrapper; the old absolute-bounds `layout_children`
        // arrange step is folded in (assertions read wrapper-local bounds).

        let wrapper = element.children[0].as_ref();
        let nested_bounds = wrapper.cached_child_bounds();
        assert_eq!(nested_bounds.len(), 2);

        let first = nested_bounds[0];
        assert!((first.origin.x - 5.0).abs() < 0.01);
        assert!((first.origin.y - 5.0).abs() < 0.01);
        assert!((first.width() - 97.5).abs() < 0.01);
        assert!((first.height() - 95.0).abs() < 0.01);

        let second = nested_bounds[1];
        assert!((second.origin.x - 220.0).abs() < 0.01);
        assert!((second.origin.y - 110.0).abs() < 0.01);
        assert!((second.width() - 205.0).abs() < 0.01);
        assert!((second.height() - 95.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_children() {
        let env = Environment::new();
        let mut ctx = BuildContext::new(&env);

        let layout = GridLayout::new(24, 16).children((
            GridItem::new(GridRect::new(0, 0, 6, 4), RectView::new()),
            GridItem::new(GridRect::new(6, 0, 6, 4), RectView::new()),
        ));

        let element = layout.build(&mut ctx);
        assert_eq!(Element::children(&element).len(), 2);
    }

    // ====================================================================
    // Parity / edge-case suite (Phase 4.5 of the audit remediation plan).
    //
    // GridLayout is a *cell-coordinate* grid (each child names a (col, row,
    // width_cells, height_cells) rectangle), not a SwiftUI LazyVGrid clone.
    // The plan's "GridItem::flexible/fixed/adaptive" probes don't translate
    // — those are CSS-grid track sizing, which this layout doesn't support
    // by design. The tests below cover the semantics this layout *does*
    // promise: padding, gaps, full-grid coverage, origin/last-cell
    // placement, and cell-size computation under both even and uneven
    // divisions of the available space.
    // ====================================================================

    #[test]
    fn test_grid_layout_single_cell_at_origin() {
        // A 1×1 cell at (0,0) should sit flush in the top-left corner of
        // the content area (after padding) with a single cell's dimensions.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(4, 4)
            .gap(0.0)
            .padding(0.0)
            .children((GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(400.0, 400.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element)[0];
        // 4 cells across 400px with 0 gap and 0 padding → 100px per cell.
        assert!(bounds.origin.x.abs() < 0.01);
        assert!(bounds.origin.y.abs() < 0.01);
        assert!((bounds.width() - 100.0).abs() < 0.01);
        assert!((bounds.height() - 100.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_full_coverage_item() {
        // An item spanning the entire grid (cols × rows) should fill the
        // content rectangle minus padding.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(3, 2)
            .gap(0.0)
            .padding(10.0)
            .children((GridItem::new(GridRect::new(0, 0, 3, 2), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(620.0, 220.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element)[0];
        assert!((bounds.origin.x - 10.0).abs() < 0.01);
        assert!((bounds.origin.y - 10.0).abs() < 0.01);
        assert!((bounds.width() - 600.0).abs() < 0.01);
        assert!((bounds.height() - 200.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_last_cell_placement() {
        // An item placed at (cols - 1, rows - 1) should land at the bottom-
        // right of the grid, exactly one cell's worth of pixels.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(2, 2)
            .gap(0.0)
            .padding(0.0)
            .children((GridItem::new(GridRect::new(1, 1, 1, 1), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element)[0];
        // Bottom-right cell: x=100, y=100, 100×100.
        assert!((bounds.origin.x - 100.0).abs() < 0.01);
        assert!((bounds.origin.y - 100.0).abs() < 0.01);
        assert!((bounds.width() - 100.0).abs() < 0.01);
        assert!((bounds.height() - 100.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_zero_gap_packs_cells_flush() {
        // gap=0 must produce flush cell boundaries — adjacent cells share an
        // edge with no gap pixels between them.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(2, 1).gap(0.0).padding(0.0).children((
            GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),
            GridItem::new(GridRect::new(1, 0, 1, 1), RectView::new()),
        ));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(200.0, 100.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let left = Element::cached_child_bounds(&element)[0];
        let right = Element::cached_child_bounds(&element)[1];

        assert!((left.right() - right.origin.x).abs() < 0.01);
        assert!((left.width() - 100.0).abs() < 0.01);
        assert!((right.width() - 100.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_gap_inserts_pixels_between_cells() {
        // gap>0 must subtract from cell widths, not append to overall size.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(2, 1).gap(20.0).padding(0.0).children((
            GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),
            GridItem::new(GridRect::new(1, 0, 1, 1), RectView::new()),
        ));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(220.0, 100.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let left = Element::cached_child_bounds(&element)[0];
        let right = Element::cached_child_bounds(&element)[1];

        // Available 220 minus 1 gap of 20 = 200 / 2 cells = 100 each.
        assert!((left.width() - 100.0).abs() < 0.01);
        assert!((right.width() - 100.0).abs() < 0.01);
        assert!((right.origin.x - left.right() - 20.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_uneven_division_distributes_remainder() {
        // 3 cells across 100 pixels with 0 gap/padding → 33.33... per cell.
        // Sum of cells must equal the available width (no rounding loss).
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(3, 1).gap(0.0).padding(0.0).children((
            GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),
            GridItem::new(GridRect::new(1, 0, 1, 1), RectView::new()),
            GridItem::new(GridRect::new(2, 0, 1, 1), RectView::new()),
        ));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(100.0, 30.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element);
        let total: f32 = bounds.iter().map(|b| b.width()).sum();
        // The cell sum should reach the full content width within fp slack;
        // the rightmost edge of the last cell should fall exactly on 100.0.
        assert!((total - 100.0).abs() < 0.5);
        assert!((bounds[2].right() - 100.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_padding_shrinks_content_area_symmetrically() {
        // Padding is applied on all four sides — content rect should be
        // (proposal - 2 * padding) per axis.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(1, 1)
            .gap(0.0)
            .padding(15.0)
            .children((GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(200.0, 200.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element)[0];
        assert!((bounds.origin.x - 15.0).abs() < 0.01);
        assert!((bounds.origin.y - 15.0).abs() < 0.01);
        assert!((bounds.width() - 170.0).abs() < 0.01);
        assert!((bounds.height() - 170.0).abs() < 0.01);
    }

    #[test]
    fn test_grid_layout_multi_cell_span() {
        // A 3-wide span should occupy exactly 3 cells worth of width plus
        // the 2 internal gaps that fall *inside* the span.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(4, 1)
            .gap(10.0)
            .padding(0.0)
            .children((GridItem::new(GridRect::new(0, 0, 3, 1), RectView::new()),));

        let mut element = layout.build(&mut build_ctx);
        Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(430.0, 100.0)),
            &mut layout_ctx,
        );
        // layout-v2: single-pass `layout` already positioned children locally.

        let bounds = Element::cached_child_bounds(&element)[0];
        // 4 cells, 3 internal gaps of 10 → cell = (430 - 30) / 4 = 100.
        // 3-cell span + 2 internal gaps = 300 + 20 = 320.
        assert!((bounds.width() - 320.0).abs() < 0.01);
    }

    #[test]
    fn grid_layout_collapses_to_zero_when_proposed_unconstrained() {
        // GridLayout has no natural size. An unbounded proposal used to
        // be patched up with a magic 800×600 fallback that masked
        // misplacement bugs at smaller viewports; the new contract is to
        // collapse to zero and rely on the `wants_fill` / `flexibility`
        // overrides to negotiate a bounded size with the parent Stack.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let layout = GridLayout::new(8, 4)
            .children((GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new()),));
        let mut element = layout.build(&mut build_ctx);

        let size = Element::layout(&mut element, BoxConstraints::unbounded(), &mut layout_ctx);

        assert_eq!(size, Size::new(0.0, 0.0));
    }

    #[test]
    fn grid_layout_advertises_fill_protocol() {
        // Sanity check on the Element overrides that replaced the magic
        // fallback: GridLayout is a fill container on both axes and
        // grows as an expandable flex child.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);

        let layout = GridLayout::new(8, 4)
            .children((GridItem::new(GridRect::new(0, 0, 2, 2), RectView::new()),));
        let element = layout.build(&mut build_ctx);

        assert!(Element::wants_fill(&element, Axis::Horizontal));
        assert!(Element::wants_fill(&element, Axis::Vertical));
        assert_eq!(Element::flexibility(&element), Flexibility::Expandable);
    }

    #[test]
    fn vstack_frame_fill_grid_layout_negotiates_full_inner_size() {
        // End-to-end integration test for the fill protocol the two
        // overrides above participate in. Mirrors the production wiring
        // (client-app `dashboard.rs:297-298`: `.fill_width().fill_height()`
        // wrapping the dashboard's GridLayout) without taking a
        // cross-crate dependency:
        //
        //     VStack { Fixed 44 px top_bar, Frame::Fill { GridLayout } }
        //
        // At a 1024×700 viewport the GridLayout must end up sized
        // 1024×656 through Stack pass-2 main-axis grow (driven by
        // `flexibility = Expandable`) + pass-3 cross-axis fill (driven
        // by `wants_fill = true`). If either override regresses, or if
        // an upstream Stack change breaks the negotiation, the cell
        // pixel rect collapses and this test fails.
        let env = Environment::new();
        let mut build_ctx = BuildContext::new(&env);
        let mut owner = LayoutOwner::new();
        let transaction = Transaction::default();
        let mut layout_ctx = LayoutCtx::for_test(&mut owner, &env, &transaction);

        let view = VStack::new((
            RectView::new().frame_height(44.0),
            GridLayout::new(4, 2)
                .padding(0.0)
                .gap(0.0)
                .children((GridItem::new(GridRect::new(0, 0, 1, 1), RectView::new()),))
                .fill_width()
                .fill_height(),
        ));

        let mut element = view.build(&mut build_ctx);
        let size = Element::layout(
            &mut element,
            BoxConstraints::tight(Size::new(1024.0, 700.0)),
            &mut layout_ctx,
        );
        assert_eq!(size, Size::new(1024.0, 700.0));

        // layout-v2: single-pass `layout` recursed through VStack -> Frame ->
        // GridLayout, populating each level's cached_child_bounds; no separate
        // `layout_children` arrange step.

        // VStack[1] is the Frame; Frame[0] is the GridLayout; its
        // cached_child_bounds[0] is the (0,0,1,1) GridItem in local
        // coords. 4 cols × 2 rows in a 1024×656 grid, padding=0, gap=0
        // → cells are 256 × 328.
        let vstack_children = Element::children(&element);
        assert_eq!(vstack_children.len(), 2);
        let frame_node = &vstack_children[1];
        let grid_node = &frame_node.children()[0];
        let cell_bounds = grid_node.cached_child_bounds();
        assert_eq!(cell_bounds.len(), 1);

        let cell = cell_bounds[0];
        assert!(
            cell.origin.x.abs() < 0.01,
            "cell.x should be 0, got {cell:?}"
        );
        assert!(
            cell.origin.y.abs() < 0.01,
            "cell.y should be 0, got {cell:?}"
        );
        assert!(
            (cell.width() - 256.0).abs() < 0.01,
            "expected cell width 1024/4 = 256, got {cell:?}",
        );
        assert!(
            (cell.height() - 328.0).abs() < 0.01,
            "expected cell height 656/2 = 328, got {cell:?}",
        );
    }
}
