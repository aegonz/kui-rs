//! Tab bar component with Chrome-style tabs.
//!
//! This component renders a horizontal strip of clickable tabs with:
//! - Rounded top corners on the active tab
//! - Different backgrounds for active vs inactive tabs
//! - Click handling to switch between tabs
//!
//! Each tab is an individual element with its own hit-testing,
//! enabling responsive hover effects.
//!
//! # Example
//!
//! ```ignore
//! use kui::component::data::TabBar;
//!
//! TabBar::new(
//!     selected_tab,
//!     vec!["Main", "Charts", "Settings"],
//!     |new_idx| {
//!         selected_tab_state.set(new_idx);
//!     },
//! )
//! ```

use crate::component::ElementNode;
use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityNode, AccessibilityRole, AccessibilityState,
};
use crate::component::context::{BuildContext, LayoutCtx};
use crate::component::traits::{
    Accessible, Element, EventContext, EventHandler, EventOutcome, Focusable, InputEvent, View,
};
use crate::environment::KuiControlTheme;
use crate::input::{Key, KeyboardEvent, MouseButton, NamedKey};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{Align2, BoxConstraints, CheckLocalBounds as _, Rect, Size};
use crate::render::{BoxStyle, RenderContext};
use crate::style::{Color, TextStyle};

/// Style configuration for the tab bar.
#[derive(Clone, PartialEq)]
pub struct TabBarStyle {
    /// Background color of the active tab.
    pub active_background: Color,
    /// Background color of inactive tabs.
    pub inactive_background: Color,
    /// Background color of hovered inactive tabs.
    pub hover_background: Color,
    /// Text color for the active tab.
    pub active_text: Color,
    /// Text color for inactive tabs.
    pub inactive_text: Color,
    /// Text color for hovered inactive tabs.
    pub hover_text: Color,
    /// Corner radius for tabs.
    pub corner_radius: f32,
    /// Height of the tab bar.
    pub height: f32,
    /// Minimum width of each tab.
    pub min_tab_width: f32,
    /// Maximum width of each tab.
    pub max_tab_width: f32,
    /// Horizontal padding inside tabs.
    pub tab_padding_h: f32,
    /// Spacing between tabs.
    pub tab_spacing: f32,
}

impl Default for TabBarStyle {
    fn default() -> Self {
        Self {
            // Chrome-like colors (Catppuccin theme)
            active_background: Color::rgb(0x31, 0x32, 0x44), // Surface0
            inactive_background: Color::rgb(0x1e, 0x1e, 0x2e), // Base
            hover_background: Color::rgb(0x28, 0x28, 0x3a),  // Between Base and Surface0
            active_text: Color::WHITE,
            inactive_text: Color::rgb(0xa6, 0xad, 0xc8), // Subtext0
            hover_text: Color::rgb(0xcd, 0xd6, 0xf4),    // Text (brighter on hover)
            corner_radius: 8.0,
            height: 36.0,
            min_tab_width: 80.0,
            max_tab_width: 200.0,
            tab_padding_h: 16.0,
            tab_spacing: 2.0,
        }
    }
}

/// A horizontal tab bar with Chrome-style tabs.
///
/// The tab bar renders a row of clickable tabs. The active tab has
/// a distinct background and rounded top corners. Clicking a tab
/// triggers the `on_select` callback.
#[derive(Clone)]
pub struct TabBar<F> {
    /// Currently selected tab index.
    selected: usize,
    /// Tab labels.
    labels: Vec<String>,
    /// Callback when a tab is selected.
    on_select: F,
    /// Visual style.
    style: TabBarStyle,
}

impl<F: Fn(usize) + Clone + Send + Sync + 'static> TabBar<F> {
    /// Create a new tab bar.
    ///
    /// # Arguments
    ///
    /// * `selected` - Index of the currently selected tab
    /// * `labels` - Labels for each tab
    /// * `on_select` - Callback invoked when a tab is clicked
    pub fn new<S: Into<String>>(selected: usize, labels: Vec<S>, on_select: F) -> Self {
        let labels: Vec<String> = labels.into_iter().map(Into::into).collect();
        let selected = if labels.is_empty() {
            0
        } else {
            selected.min(labels.len() - 1)
        };
        Self {
            selected,
            labels,
            on_select,
            style: TabBarStyle::default(),
        }
    }

    /// Set a custom style.
    ///
    /// Fields the caller leaves at `TabBarStyle::default()` baseline
    /// inherit from the active `KuiControlTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    pub fn style(mut self, style: TabBarStyle) -> Self {
        self.style = style;
        self
    }

    /// Set the active tab background color.
    pub fn active_background(mut self, color: Color) -> Self {
        self.style.active_background = color;
        self
    }

    /// Set the inactive tab background color.
    pub fn inactive_background(mut self, color: Color) -> Self {
        self.style.inactive_background = color;
        self
    }

    /// Set the tab bar height.
    pub fn height(mut self, height: f32) -> Self {
        self.style.height = height;
        self
    }

    fn resolve_style(
        &self,
        control_theme: Option<&Arc<dyn KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> TabBarStyle {
        let mut resolved = control_theme
            .map(|theme| theme.tab_bar_with_context(style_context))
            .unwrap_or_default();

        let baseline = TabBarStyle::default();
        if self.style.active_background != baseline.active_background {
            resolved.active_background = self.style.active_background;
        }
        if self.style.inactive_background != baseline.inactive_background {
            resolved.inactive_background = self.style.inactive_background;
        }
        if self.style.hover_background != baseline.hover_background {
            resolved.hover_background = self.style.hover_background;
        }
        if self.style.active_text != baseline.active_text {
            resolved.active_text = self.style.active_text;
        }
        if self.style.inactive_text != baseline.inactive_text {
            resolved.inactive_text = self.style.inactive_text;
        }
        if self.style.hover_text != baseline.hover_text {
            resolved.hover_text = self.style.hover_text;
        }
        if self.style.corner_radius != baseline.corner_radius {
            resolved.corner_radius = self.style.corner_radius;
        }
        if self.style.height != baseline.height {
            resolved.height = self.style.height;
        }
        if self.style.min_tab_width != baseline.min_tab_width {
            resolved.min_tab_width = self.style.min_tab_width;
        }
        if self.style.max_tab_width != baseline.max_tab_width {
            resolved.max_tab_width = self.style.max_tab_width;
        }
        if self.style.tab_padding_h != baseline.tab_padding_h {
            resolved.tab_padding_h = self.style.tab_padding_h;
        }
        if self.style.tab_spacing != baseline.tab_spacing {
            resolved.tab_spacing = self.style.tab_spacing;
        }
        resolved
    }
}

impl<F: Fn(usize) + Clone + Send + Sync + 'static> View for TabBar<F> {
    type Element = TabBarElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let on_select = Arc::new(self.on_select.clone());
        let tab_items: Vec<ElementNode> = self
            .labels
            .iter()
            .enumerate()
            .map(|(i, label)| {
                let on_select = on_select.clone();
                ElementNode::new(TabItemElement::new(
                    label.clone(),
                    i == self.selected,
                    style.clone(),
                    move || on_select(i),
                ))
            })
            .collect();

        TabBarElement {
            id: ElementId::new(),
            selected: self.selected,
            style,
            tab_items,
            child_bounds: Vec::new(),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        let style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let selected_changed = element.selected != self.selected;
        let tab_count_changed = element.tab_items.len() != self.labels.len();
        let style_changed = element.style != style;
        let mut changed = selected_changed || tab_count_changed || style_changed;

        element.selected = self.selected;
        element.style = style.clone();

        let on_select = Arc::new(self.on_select.clone());

        // Reconcile existing tab items by index (preserves hover/press state)
        for (i, label) in self.labels.iter().enumerate() {
            let is_active = i == self.selected;
            let on_select_clone = on_select.clone();
            let on_click: Arc<dyn Fn() + Send + Sync> = Arc::new(move || on_select_clone(i));

            if i < element.tab_items.len() {
                // Update existing tab item - downcast to TabItemElement
                if let Some(tab_item) = element.tab_items[i]
                    .as_any_mut()
                    .downcast_mut::<TabItemElement>()
                {
                    changed |= tab_item.update(label.clone(), is_active, style.clone(), on_click);
                }
            } else {
                // Add new tab item
                element.tab_items.push(ElementNode::new(TabItemElement::new(
                    label.clone(),
                    is_active,
                    style.clone(),
                    move || on_click(),
                )));
                changed = true;
            }
        }

        // Remove excess tabs
        while element.tab_items.len() > self.labels.len() {
            element.tab_items.pop();
            changed = true;
        }

        changed
    }
}

/// Element backing for [`TabBar`].
pub struct TabBarElement {
    id: ElementId,
    selected: usize,
    style: TabBarStyle,
    tab_items: Vec<ElementNode>,
    child_bounds: Vec<Rect>,
}

impl Element for TabBarElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        let height = self.style.height;
        let tab_count = self.tab_items.len();

        self.child_bounds.clear();
        if tab_count == 0 {
            return constraints.constrain(Size::new(0.0, height));
        }

        // Calculate tab width
        let tab_width = ((self.style.min_tab_width + self.style.max_tab_width) / 2.0)
            .clamp(self.style.min_tab_width, self.style.max_tab_width);

        // Total extent — the tab bar hugs its own content (the Chrome-style
        // bottom alignment resolves to y=0 within its own returned height).
        let total_spacing = self.style.tab_spacing * (tab_count.saturating_sub(1)) as f32;
        let content_width = tab_width * tab_count as f32 + total_spacing;
        let own = constraints.constrain(Size::new(content_width, height));

        // Single-pass: measure each tab under tight (tab_width, height)
        // constraints (the owner caches it) and store its LOCAL bounds.
        let tab_constraints = BoxConstraints::tight(Size::new(tab_width, height));
        let local_tab_y = own.height - self.style.height;
        for (i, tab_item) in self.tab_items.iter_mut().enumerate() {
            ctx.layout_child(tab_item, tab_constraints, true);

            // LOCAL position (relative to this tab bar)
            let local_x = (tab_width + self.style.tab_spacing) * i as f32;
            let local_bounds = Rect::from_xywh(local_x, local_tab_y, tab_width, self.style.height);

            // Report-only check: records a LayoutOverflowEvent if the local
            // origin sits outside the viewport-sensitive heuristic. No panic.
            local_bounds.check_local_bounds(own, "TabBar");

            self.child_bounds.push(local_bounds);
        }

        own
    }

    fn render(&self, ctx: &mut RenderContext, _size: Size) {
        use crate::layout::Transform2D;
        for (tab_item, local_bounds) in self.tab_items.iter().zip(&self.child_bounds) {
            // Push LOCAL position as transform
            ctx.push_transform(Transform2D::from_translation(local_bounds.origin));
            tab_item.render_culled(ctx, local_bounds.size);
            ctx.pop_transform();
        }
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn children(&self) -> &[ElementNode] {
        &self.tab_items
    }

    fn children_mut(&mut self) -> &mut [ElementNode] {
        &mut self.tab_items
    }

    fn cached_child_bounds(&self) -> &[Rect] {
        &self.child_bounds
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }
}

impl Accessible for TabBarElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(AccessibilityNode::new(AccessibilityRole::TabList))
    }
}

/// A single tab item element with its own hit-testing and hover state.
struct TabItemElement {
    id: ElementId,
    label: String,
    is_active: bool,
    style: TabBarStyle,
    on_click: Arc<dyn Fn() + Send + Sync>,
    hovered: bool,
    pressed: bool,
    focused: bool,
    focus_visible: bool,
}

impl TabItemElement {
    fn new(
        label: String,
        is_active: bool,
        style: TabBarStyle,
        on_click: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            id: ElementId::new(),
            label,
            is_active,
            style,
            on_click: Arc::new(on_click),
            hovered: false,
            pressed: false,
            focused: false,
            focus_visible: false,
        }
    }

    /// Update the tab item's properties without losing hover/press state.
    fn update(
        &mut self,
        label: String,
        is_active: bool,
        style: TabBarStyle,
        on_click: Arc<dyn Fn() + Send + Sync>,
    ) -> bool {
        let changed = self.label != label || self.is_active != is_active;
        self.label = label;
        self.is_active = is_active;
        self.style = style;
        self.on_click = on_click;

        // Clear hover/press state when becoming active (consistent with event handling)
        if is_active {
            self.hovered = false;
            self.pressed = false;
        }

        changed
    }
}

impl Element for TabItemElement {
    fn layout(&mut self, constraints: BoxConstraints, _ctx: &mut LayoutCtx) -> Size {
        // `to_finite(default)` → the bounded/exact value on a bounded axis,
        // otherwise the default.
        let desired = Size::new(
            if constraints.has_bounded_width() {
                constraints.max.width
            } else {
                self.style.min_tab_width
            },
            if constraints.has_bounded_height() {
                constraints.max.height
            } else {
                self.style.height
            },
        );
        constraints.constrain(desired)
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        use crate::layout::Point;
        let bounds = Rect::new(Point::ZERO, size);

        // Determine colors based on state
        let (bg_color, text_color, corner_radius) = if self.is_active {
            (
                self.style.active_background,
                self.style.active_text,
                self.style.corner_radius,
            )
        } else if self.hovered {
            (
                self.style.hover_background,
                self.style.hover_text,
                self.style.corner_radius * 0.5,
            )
        } else {
            (
                self.style.inactive_background,
                self.style.inactive_text,
                0.0,
            )
        };

        // Draw background
        if corner_radius > 0.0 {
            let box_style =
                BoxStyle::new()
                    .fill(bg_color)
                    .corner_radii(crate::layout::CornerRadii {
                        top_left: corner_radius,
                        top_right: corner_radius,
                        bottom_left: 0.0,
                        bottom_right: 0.0,
                    });
            ctx.draw_rect(bounds, &box_style);
        } else {
            ctx.fill_rect(bounds, bg_color);
        }

        if self.focus_visible {
            ctx.draw_rect(
                bounds.inset(crate::layout::EdgeInsets::all(2.0)),
                &BoxStyle::new()
                    .stroke(crate::style::Stroke::new(Color::rgb(0x89, 0xb4, 0xfa), 2.0))
                    .corner_radius(self.style.corner_radius.max(2.0)),
            );
        }

        // Draw label
        let text_style = TextStyle::new()
            .color(text_color)
            .font_size(14.0)
            .align(Align2::CENTER_CENTER);
        ctx.draw_text_in_rect(&self.label, bounds, &text_style);
    }

    fn as_event_handler(&self) -> Option<&dyn EventHandler> {
        Some(self)
    }

    fn as_event_handler_mut(&mut self) -> Option<&mut dyn EventHandler> {
        Some(self)
    }

    fn element_id(&self) -> ElementId {
        self.id
    }

    fn participates_in_hit_testing(&self) -> bool {
        true
    }

    fn as_focusable(&self) -> Option<&dyn Focusable> {
        Some(self)
    }

    fn as_focusable_mut(&mut self) -> Option<&mut dyn Focusable> {
        Some(self)
    }

    fn as_accessible(&self) -> Option<&dyn Accessible> {
        Some(self)
    }

    fn as_accessible_mut(&mut self) -> Option<&mut dyn Accessible> {
        Some(self)
    }
}

impl Accessible for TabItemElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::Tab)
                .element_id(self.id)
                .name(self.label.clone())
                .state(AccessibilityState {
                    focused: self.focused,
                    selected: self.is_active,
                    toggled: None,
                    expanded: None,
                    multiselectable: false,
                    disabled: false,
                })
                .action(AccessibilityAction::Focus)
                .action(AccessibilityAction::Press),
        )
    }
}

impl Focusable for TabItemElement {
    fn focus_behavior(&self) -> FocusBehavior {
        FocusBehavior::focusable()
    }
}

impl TabItemElement {
    fn handle_keyboard(&self, event: &KeyboardEvent) -> EventOutcome {
        if !self.focused || self.is_active {
            return EventOutcome::ignored();
        }

        let KeyboardEvent::Pressed {
            key,
            modifiers,
            repeat,
            ..
        } = event
        else {
            return EventOutcome::ignored();
        };

        if *repeat || !modifiers.is_empty() {
            return EventOutcome::ignored();
        }

        if matches!(key, Key::Named(NamedKey::Enter | NamedKey::Space)) {
            (self.on_click)();
            return EventOutcome::handled();
        }

        EventOutcome::ignored()
    }
}

impl EventHandler for TabBarElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        // Convert screen coords to local for hit testing
        let local_pos = match event {
            InputEvent::MouseMoved { x, y, .. } | InputEvent::MouseButton { x, y, .. } => {
                Some((*x - bounds.origin.x, *y - bounds.origin.y))
            }
            _ => None,
        };

        // Route to children
        for (tab_item, local_bounds) in self.tab_items.iter_mut().zip(&self.child_bounds).rev() {
            let in_bounds = match local_pos {
                Some((lx, ly)) => local_bounds.contains((lx, ly).into()),
                None => true, // Non-positional events go to all
            };

            if in_bounds {
                // Pass ABSOLUTE bounds to child
                let absolute_bounds = Rect::from_xywh(
                    bounds.origin.x + local_bounds.origin.x,
                    bounds.origin.y + local_bounds.origin.y,
                    local_bounds.size.width,
                    local_bounds.size.height,
                );
                let result = tab_item.on_event(event, ctx, absolute_bounds);
                if result.is_handled() {
                    return result;
                }
            }
        }

        EventOutcome::ignored()
    }
}

impl EventHandler for TabItemElement {
    fn on_event(&mut self, event: &InputEvent, ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::PointerEntered { .. } => {
                if !self.is_active {
                    self.hovered = true;
                    return EventOutcome::handled();
                }
                EventOutcome::ignored()
            }
            InputEvent::MouseLeft { .. } => {
                if self.hovered || self.pressed {
                    self.hovered = false;
                    self.pressed = false;
                    return EventOutcome::handled();
                }
                EventOutcome::ignored()
            }
            InputEvent::MouseMoved { x, y, .. } => {
                let point = crate::layout::Point::new(*x, *y);
                let in_bounds = bounds.contains(point);
                let was_hovered = self.hovered;
                self.hovered = in_bounds && !self.is_active;
                if was_hovered != self.hovered {
                    return EventOutcome::handled();
                }
                EventOutcome::ignored()
            }
            InputEvent::MouseButton {
                button,
                pressed,
                x,
                y,
                ..
            } => {
                if *button == MouseButton::Left {
                    let point = crate::layout::Point::new(*x, *y);
                    let in_bounds = bounds.contains(point);

                    if *pressed && in_bounds && !self.is_active {
                        self.pressed = true;
                        return EventOutcome::capture_current(ctx);
                    } else if !*pressed && self.pressed {
                        self.pressed = false;
                        if in_bounds && !self.is_active {
                            (self.on_click)();
                        }
                        return EventOutcome::release();
                    }
                }
                EventOutcome::ignored()
            }
            InputEvent::FocusGained { visible, .. } => {
                self.focused = true;
                self.focus_visible = *visible;
                EventOutcome::handled()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible = *visible;
                EventOutcome::handled()
            }
            InputEvent::FocusLost { .. } => {
                self.focused = false;
                self.focus_visible = false;
                EventOutcome::handled()
            }
            InputEvent::Keyboard { event, .. } => self.handle_keyboard(event),
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::traits::Element;
    use crate::component::{EventTimestamp, FocusReason};
    use crate::environment::{Environment, KuiControlTheme};
    use crate::input::{Modifiers, PhysicalKey};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestControlTheme;

    impl KuiControlTheme for TestControlTheme {
        fn button(&self) -> crate::composites::ButtonStyle {
            crate::composites::ButtonStyle::default()
        }

        fn primary_button(&self) -> crate::composites::ButtonStyle {
            crate::composites::ButtonStyle::primary()
        }

        fn destructive_button(&self) -> crate::composites::ButtonStyle {
            crate::composites::ButtonStyle::destructive()
        }

        fn text_field(&self) -> crate::component::primitives::TextFieldStyle {
            crate::component::primitives::TextFieldStyle::default()
        }

        fn menu_colors(&self) -> crate::composites::MenuColors {
            crate::composites::MenuColors::default()
        }

        fn tab_bar(&self) -> TabBarStyle {
            TabBarStyle {
                active_background: Color::RED,
                ..TabBarStyle::default()
            }
        }

        fn switch(&self) -> crate::composites::SwitchStyle {
            crate::composites::SwitchStyle::default()
        }
    }

    fn themed_environment() -> Environment {
        let mut env = Environment::new();
        env.insert(Arc::new(TestControlTheme) as Arc<dyn KuiControlTheme>);
        env
    }

    #[test]
    fn test_tab_bar_build() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let selected = Arc::new(AtomicUsize::new(0));
        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2", "Tab 3"], {
            let selected = selected.clone();
            move |idx| selected.store(idx, Ordering::SeqCst)
        });

        let element = tab_bar.build(&mut ctx);
        assert_eq!(element.selected, 0);
        assert_eq!(element.tab_items.len(), 3);
    }

    #[test]
    fn tab_bar_uses_control_theme_defaults() {
        let env = themed_environment();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let element = TabBar::new(0, vec!["Tab"], |_| {}).build(&mut ctx);

        assert_eq!(element.style.active_background, Color::RED);
    }

    #[test]
    fn explicit_tab_bar_style_overrides_control_theme() {
        let env = themed_environment();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);
        let style = TabBarStyle {
            active_background: Color::BLUE,
            ..TabBarStyle::default()
        };

        let element = TabBar::new(0, vec!["Tab"], |_| {})
            .style(style)
            .build(&mut ctx);

        assert_eq!(element.style.active_background, Color::BLUE);
    }

    #[test]
    fn test_tab_bar_clamp_selected() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tab_bar = TabBar::new(10, vec!["Tab 1", "Tab 2"], |_| {});
        let element = tab_bar.build(&mut ctx);

        // Should clamp to last valid index
        assert_eq!(element.selected, 1);
    }

    #[test]
    fn test_tab_bar_layout() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2"], |_| {});
        let mut element = tab_bar.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(400.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.height, 36.0); // Default height
        assert!(size.width > 0.0);
    }

    #[test]
    fn test_tab_bar_empty() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut build_ctx = _harness.build_context(&env);
        let mut owner = crate::layout::LayoutOwner::new();
        let transaction = crate::animation::Transaction::default();
        let mut layout_ctx = crate::component::LayoutCtx::for_test(&mut owner, &env, &transaction);

        let tab_bar: TabBar<_> = TabBar::new(0, Vec::<String>::new(), |_| {});
        let mut element = tab_bar.build(&mut build_ctx);

        let size = Element::layout(
            &mut element,
            BoxConstraints::loose(Size::new(400.0, 100.0)),
            &mut layout_ctx,
        );

        assert_eq!(size.height, 36.0);
        assert_eq!(size.width, 0.0);
    }

    #[test]
    fn test_tab_bar_style_builder() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tab_bar = TabBar::new(0, vec!["Tab"], |_| {})
            .active_background(Color::RED)
            .inactive_background(Color::BLUE);

        let element = tab_bar.build(&mut ctx);
        assert_eq!(element.style.active_background, Color::RED);
        assert_eq!(element.style.inactive_background, Color::BLUE);
    }

    #[test]
    fn test_tab_item_hover() {
        let clicked = Arc::new(AtomicUsize::new(0));
        let clicked_clone = clicked.clone();

        let mut tab = TabItemElement::new(
            "Tab".to_string(),
            false,
            TabBarStyle::default(),
            move || {
                clicked_clone.fetch_add(1, Ordering::SeqCst);
            },
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 36.0);

        // Initially not hovered
        assert!(!tab.hovered);

        // Mouse enters
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::PointerEntered {
                x: 50.0,
                y: 18.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(result, EventOutcome::handled());
        assert!(tab.hovered);

        // Mouse leaves
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::MouseLeft {
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(result, EventOutcome::handled());
        assert!(!tab.hovered);
    }

    #[test]
    fn test_tab_item_keyboard_activation_when_focused() {
        let clicked = Arc::new(AtomicUsize::new(0));
        let clicked_clone = clicked.clone();
        let mut tab = TabItemElement::new(
            "Tab".to_string(),
            false,
            TabBarStyle::default(),
            move || {
                clicked_clone.fetch_add(1, Ordering::SeqCst);
            },
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 36.0);

        crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::FocusGained {
                reason: FocusReason::Keyboard,
                visible: true,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::Keyboard {
                event: KeyboardEvent::Pressed {
                    key: Key::Named(NamedKey::Enter),
                    physical_key: PhysicalKey::Unidentified,
                    modifiers: Modifiers::empty(),
                    repeat: false,
                    text: None,
                },
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );

        assert_eq!(result, EventOutcome::handled());
        assert_eq!(clicked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_tab_item_click() {
        let clicked = Arc::new(AtomicUsize::new(0));
        let clicked_clone = clicked.clone();

        let mut tab = TabItemElement::new(
            "Tab".to_string(),
            false,
            TabBarStyle::default(),
            move || {
                clicked_clone.fetch_add(1, Ordering::SeqCst);
            },
        );
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 36.0);

        // Press inside
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: 50.0,
                y: 18.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(
            result,
            EventOutcome::capture_current(&EventContext::test_default())
        );
        assert!(tab.pressed);

        // Release inside triggers click
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: false,
                x: 50.0,
                y: 18.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(result, EventOutcome::release());
        assert!(!tab.pressed);
        assert_eq!(clicked.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn test_tab_item_active_ignores_hover() {
        let mut tab = TabItemElement::new("Tab".to_string(), true, TabBarStyle::default(), || {});
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 36.0);

        // Active tab ignores hover
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::PointerEntered {
                x: 50.0,
                y: 18.0,
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(result, EventOutcome::ignored());
        assert!(!tab.hovered);
    }

    #[test]
    fn test_tab_item_active_ignores_click() {
        let clicked = Arc::new(AtomicUsize::new(0));
        let clicked_clone = clicked.clone();

        let mut tab =
            TabItemElement::new("Tab".to_string(), true, TabBarStyle::default(), move || {
                clicked_clone.fetch_add(1, Ordering::SeqCst);
            });
        let bounds = Rect::from_xywh(0.0, 0.0, 100.0, 36.0);

        // Active tab ignores clicks
        let result = crate::component::AnyElement::on_event(
            &mut tab,
            &InputEvent::MouseButton {
                button: MouseButton::Left,
                pressed: true,
                x: 50.0,
                y: 18.0,
                modifiers: crate::input::Modifiers::default(),
                timestamp: EventTimestamp::now(),
            },
            &EventContext::test_default(),
            bounds,
        );
        assert_eq!(result, EventOutcome::ignored());
        assert_eq!(clicked.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn test_tab_bar_children() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2", "Tab 3"], |_| {});
        let element = tab_bar.build(&mut ctx);

        // TabBarElement should return its tab items as children
        assert_eq!(Element::children(&element).len(), 3);
    }

    #[test]
    fn test_tab_item_element_id() {
        let tab = TabItemElement::new("Tab".to_string(), false, TabBarStyle::default(), || {});

        // Each tab should have a unique element ID
        let _ = Element::element_id(&tab);
    }

    #[test]
    fn test_tab_bar_preserves_hover_state_on_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let selected = Arc::new(AtomicUsize::new(0));
        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2", "Tab 3"], {
            let selected = selected.clone();
            move |idx| selected.store(idx, Ordering::SeqCst)
        });

        let mut element = tab_bar.build(&mut ctx);

        // Simulate hover on the second tab (index 1)
        if let Some(tab_item) = element.tab_items[1]
            .as_any_mut()
            .downcast_mut::<TabItemElement>()
        {
            tab_item.hovered = true;
        }

        // Verify hover state is set
        let tab1_hovered = element.tab_items[1]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.hovered)
            .unwrap_or(false);
        assert!(tab1_hovered, "Tab 1 should be hovered before rebuild");

        // Rebuild with same labels (e.g., triggered by mouse move)
        let tab_bar2 = TabBar::new(0, vec!["Tab 1", "Tab 2", "Tab 3"], {
            let selected = selected.clone();
            move |idx| selected.store(idx, Ordering::SeqCst)
        });
        let changed = tab_bar2.rebuild(&mut element, &mut ctx);

        // Should report no change (same labels, same selection)
        assert!(!changed, "Rebuild with same data should report no change");

        // Hover state should be preserved
        let tab1_hovered_after = element.tab_items[1]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.hovered)
            .unwrap_or(false);
        assert!(
            tab1_hovered_after,
            "Tab 1 hover state should be preserved after rebuild"
        );
    }

    #[test]
    fn test_tab_bar_clears_hover_when_becomes_active() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let selected = Arc::new(AtomicUsize::new(0));
        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2"], {
            let selected = selected.clone();
            move |idx| selected.store(idx, Ordering::SeqCst)
        });

        let mut element = tab_bar.build(&mut ctx);

        // Simulate hover on tab 1 (inactive tab)
        if let Some(tab_item) = element.tab_items[1]
            .as_any_mut()
            .downcast_mut::<TabItemElement>()
        {
            tab_item.hovered = true;
        }

        // Now select tab 1 (making it active)
        let tab_bar2 = TabBar::new(1, vec!["Tab 1", "Tab 2"], {
            let selected = selected.clone();
            move |idx| selected.store(idx, Ordering::SeqCst)
        });
        tab_bar2.rebuild(&mut element, &mut ctx);

        // Hover state should be cleared since it's now active
        let tab1_hovered = element.tab_items[1]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.hovered)
            .unwrap_or(true);
        assert!(
            !tab1_hovered,
            "Hover state should be cleared when tab becomes active"
        );
    }

    #[test]
    fn test_tab_bar_preserves_element_ids_on_rebuild() {
        let env = Environment::new();
        let _harness = crate::test_redraw::test_redraw_harness();
        let mut ctx = _harness.build_context(&env);

        let tab_bar = TabBar::new(0, vec!["Tab 1", "Tab 2"], |_| {});
        let mut element = tab_bar.build(&mut ctx);

        // Get element IDs before rebuild
        let id_before_0 = element.tab_items[0]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.id);
        let id_before_1 = element.tab_items[1]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.id);

        // Rebuild with same labels
        let tab_bar2 = TabBar::new(0, vec!["Tab 1", "Tab 2"], |_| {});
        tab_bar2.rebuild(&mut element, &mut ctx);

        // Element IDs should be preserved
        let id_after_0 = element.tab_items[0]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.id);
        let id_after_1 = element.tab_items[1]
            .as_any()
            .downcast_ref::<TabItemElement>()
            .map(|t| t.id);

        assert_eq!(
            id_before_0, id_after_0,
            "Element ID should be preserved on rebuild"
        );
        assert_eq!(
            id_before_1, id_after_1,
            "Element ID should be preserved on rebuild"
        );
    }
}
