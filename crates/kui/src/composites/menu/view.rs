//! Menu view component.
//!
//! [`MenuView`] renders a list of [`MenuItem`]s as an interactive menu panel
//! with hover highlighting, separators, sections, submenu chevrons, optional
//! leading icons, trailing shortcut hints, and check glyphs.

use std::sync::Arc;

use crate::accessibility::{
    AccessibilityAction, AccessibilityActionRequest, AccessibilityNode, AccessibilityRole,
    AccessibilityState,
};
use crate::component::{
    Accessible, BuildContext, Element, EventContext, EventHandler, EventOutcome, Focusable,
    InputEvent, RebuildOutcome, View,
};
use crate::environment::KuiControlTheme;
use crate::input::{Key, KeyboardEvent, NamedKey, Shortcut};
use crate::interaction::{ElementId, FocusBehavior};
use crate::layout::{Align2, BoxConstraints, LayoutCtx, Point, Rect, Size};
use crate::render::{BoxStyle, RenderContext};
use crate::style::{Stroke, TextStyle};

use super::types::{
    MenuColors, MenuItem, MenuItemKind, MenuItemStyle, MenuSizing, MenuStyle, MenuWidth,
    format_shortcut,
};

/// Callback type for menu item selection.
type SelectCallback = Arc<dyn Fn(&str) + Send + Sync>;

/// A view that renders a list of menu items as an interactive panel.
///
/// Supports action rows, separators, section headers (inline), submenu rows
/// (with trailing chevron), optional leading icons, right-aligned keyboard
/// shortcut hints, and trailing check glyphs. Roving keyboard focus skips
/// non-interactive rows (separators, section headers).
///
/// # Example
///
/// ```ignore
/// use kui::composites::menu::{MenuView, MenuItem};
///
/// MenuView::new(vec![
///     MenuItem::new("copy", "Copy"),
///     MenuItem::separator(),
///     MenuItem::new("delete", "Delete").danger(),
/// ])
/// .on_select(|id| println!("Selected: {id}"))
/// ```
pub struct MenuView {
    /// Menu items to display.
    items: Vec<MenuItem>,
    /// Called when an action item is selected.
    on_select: Option<SelectCallback>,
    /// Menu styling.
    style: MenuStyle,
}

impl MenuView {
    /// Create a new menu view with the given items.
    pub fn new(items: Vec<MenuItem>) -> Self {
        Self {
            items,
            on_select: None,
            style: MenuStyle::default(),
        }
    }

    /// Set the selection callback.
    #[must_use]
    pub fn on_select<F: Fn(&str) + Send + Sync + 'static>(mut self, f: F) -> Self {
        self.on_select = Some(Arc::new(f));
        self
    }

    /// Set the menu style.
    ///
    /// Fields the caller leaves at `MenuStyle::default()` baseline inherit
    /// from the active `KuiControlTheme`. Only fields the caller
    /// explicitly changes from baseline win over the theme.
    #[must_use]
    pub fn style(mut self, style: MenuStyle) -> Self {
        self.style = style;
        self
    }

    fn resolve_style(
        &self,
        control_theme: Option<&Arc<dyn KuiControlTheme>>,
        style_context: &crate::responsive::StyleContext,
    ) -> MenuStyle {
        let mut resolved = MenuStyle::default();
        if let Some(theme) = control_theme {
            resolved.colors = theme.menu_colors_with_context(style_context);
        }

        let baseline = MenuStyle::default();
        if self.style.sizing != baseline.sizing {
            resolved.sizing = self.style.sizing.clone();
        }
        if self.style.colors != baseline.colors {
            resolved.colors = self.style.colors.clone();
        }
        resolved
    }
}

/// Per-render snapshot of state for a single action-shaped row.
///
/// Used to bundle render-time inputs and avoid clippy's
/// `too_many_arguments` lint on the row painter.
struct ActionRowSpec<'a> {
    index: usize,
    y: f32,
    width: f32,
    label: &'a str,
    style: MenuItemStyle,
    enabled: bool,
    shortcut: Option<&'a Shortcut>,
    checked: bool,
    trailing_chevron: bool,
}

/// Flat row model derived from the recursive [`MenuItem`] tree.
///
/// Sections expand inline (header + children); submenus stay as a single
/// row (their items live in a child popup opened separately).
#[derive(Debug, Clone)]
enum DisplayRow {
    Action {
        id: String,
        label: String,
        style: MenuItemStyle,
        enabled: bool,
        shortcut: Option<Shortcut>,
        checked: bool,
        has_icon: bool,
    },
    Separator,
    SectionHeader {
        label: String,
    },
    Submenu {
        id: String,
        label: String,
        enabled: bool,
        has_icon: bool,
    },
}

impl DisplayRow {
    fn interactive(&self) -> bool {
        match self {
            Self::Action { enabled, .. } | Self::Submenu { enabled, .. } => *enabled,
            Self::Separator | Self::SectionHeader { .. } => false,
        }
    }

    fn height(&self, sizing: &MenuSizing) -> f32 {
        match self {
            Self::Separator => sizing.separator_height,
            Self::SectionHeader { .. } => sizing.section_header_height,
            Self::Action { .. } | Self::Submenu { .. } => sizing.item_height,
        }
    }

    fn id(&self) -> Option<&str> {
        match self {
            Self::Action { id, .. } | Self::Submenu { id, .. } => Some(id),
            _ => None,
        }
    }
}

/// Walk the recursive menu items and emit a flat display order.
///
/// Sections expand inline; submenus stay as a single row.
fn flatten_rows(items: &[MenuItem]) -> Vec<DisplayRow> {
    let mut rows = Vec::with_capacity(items.len());
    push_rows(items, &mut rows);
    rows
}

fn push_rows(items: &[MenuItem], rows: &mut Vec<DisplayRow>) {
    for item in items {
        match &item.kind {
            MenuItemKind::Action {
                label,
                icon,
                shortcut,
                checked,
                style,
            } => rows.push(DisplayRow::Action {
                id: item.id.clone(),
                label: label.clone(),
                style: *style,
                enabled: item.enabled,
                shortcut: shortcut.clone(),
                checked: *checked,
                has_icon: icon.is_some(),
            }),
            MenuItemKind::Separator => rows.push(DisplayRow::Separator),
            MenuItemKind::Section { label, items } => {
                rows.push(DisplayRow::SectionHeader {
                    label: label.clone(),
                });
                push_rows(items, rows);
            }
            MenuItemKind::Submenu {
                label,
                icon,
                items: _,
            } => {
                rows.push(DisplayRow::Submenu {
                    id: item.id.clone(),
                    label: label.clone(),
                    enabled: item.enabled,
                    has_icon: icon.is_some(),
                });
            }
        }
    }
}

/// Element backing for [`MenuView`].
pub struct MenuViewElement {
    /// Unique element ID for interaction tracking.
    id: ElementId,
    /// Source items.
    items: Vec<MenuItem>,
    /// Flattened display rows derived from `items`.
    rows: Vec<DisplayRow>,
    /// Whether any row reserves an icon column.
    any_row_has_icon: bool,
    /// Selection callback.
    on_select: Option<SelectCallback>,
    /// Sizing configuration.
    sizing: MenuSizing,
    /// Color scheme.
    colors: MenuColors,
    /// Currently hovered row index.
    hovered_index: Option<usize>,
    /// Currently pressed row index (while left mouse is down).
    pressed_index: Option<usize>,
    /// Whether the menu itself has keyboard focus.
    focused: bool,
    /// Whether roving focus should be visibly highlighted.
    focus_visible: bool,
    /// Roving keyboard focus row index.
    focused_index: Option<usize>,
    /// Cached total height.
    total_height: f32,
    /// Cached text style for action labels.
    text_style: TextStyle,
}

impl View for MenuView {
    type Element = MenuViewElement;

    fn build(&self, ctx: &mut BuildContext) -> Self::Element {
        let style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let rows = flatten_rows(&self.items);
        let any_row_has_icon = rows.iter().any(|row| match row {
            DisplayRow::Action { has_icon, .. } | DisplayRow::Submenu { has_icon, .. } => *has_icon,
            _ => false,
        });
        let total_height = total_height_for_rows(&rows, &style.sizing);

        MenuViewElement {
            id: ElementId::new(),
            items: self.items.clone(),
            rows,
            any_row_has_icon,
            on_select: self.on_select.clone(),
            sizing: style.sizing.clone(),
            colors: style.colors.clone(),
            hovered_index: None,
            pressed_index: None,
            focused: false,
            focus_visible: false,
            focused_index: None,
            total_height,
            text_style: TextStyle::default().align(Align2::LEFT_CENTER),
        }
    }

    fn rebuild(&self, element: &mut Self::Element, ctx: &mut BuildContext) -> bool {
        self.rebuild_outcome(element, ctx).any_change()
    }

    /// Rows, style and the columns are content: the menu has no children,
    /// so a change of the icon column or of a shortcut hint is a new width
    /// for the menu itself.
    fn rebuild_outcome(
        &self,
        element: &mut Self::Element,
        ctx: &mut BuildContext,
    ) -> RebuildOutcome {
        let style = self.resolve_style(ctx.control_theme(), &ctx.style_context());
        let new_rows = flatten_rows(&self.items);
        let rows_changed = !rows_equivalent(&element.rows, &new_rows);
        let style_changed = element.sizing != style.sizing || element.colors != style.colors;

        let any_icon = new_rows.iter().any(|row| match row {
            DisplayRow::Action { has_icon, .. } | DisplayRow::Submenu { has_icon, .. } => *has_icon,
            _ => false,
        });
        // Equivalent rows can still differ in their hints: the hint is not
        // part of what identifies a row for hover and focus.
        let hints_changed =
            !rows_changed && !shortcut_hints(&element.rows).eq(shortcut_hints(&new_rows));
        let columns_changed = element.any_row_has_icon != any_icon || hints_changed;

        element.items = self.items.clone();
        element.rows = new_rows;
        element.any_row_has_icon = any_icon;
        element.on_select = self.on_select.clone();
        element.sizing = style.sizing.clone();
        element.colors = style.colors.clone();
        element.total_height = total_height_for_rows(&element.rows, &element.sizing);
        // Only invalidate interaction state when the row set actually
        // changed. Idle rebuilds (e.g. parent state ticks, overlay-layer
        // factory re-emits) must preserve `hovered_index`,
        // `pressed_index`, and `focused_index` so hover highlight and
        // press feedback don't flicker out from under the user.
        if rows_changed {
            element.hovered_index = None;
            element.pressed_index = None;
            element.focused_index = element.first_interactive_index();
        }

        if rows_changed || style_changed || columns_changed {
            RebuildOutcome::ContentChanged
        } else {
            RebuildOutcome::NoChange
        }
    }
}

/// The shortcut hint of each row, in row order.
fn shortcut_hints(rows: &[DisplayRow]) -> impl Iterator<Item = Option<&Shortcut>> {
    rows.iter().map(|row| match row {
        DisplayRow::Action { shortcut, .. } => shortcut.as_ref(),
        _ => None,
    })
}

fn total_height_for_rows(rows: &[DisplayRow], sizing: &MenuSizing) -> f32 {
    rows.iter().map(|row| row.height(sizing)).sum::<f32>() + sizing.padding * 2.0
}

fn rows_equivalent(a: &[DisplayRow], b: &[DisplayRow]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b.iter()).all(|(x, y)| match (x, y) {
        (
            DisplayRow::Action {
                id: id_a,
                label: la,
                enabled: ea,
                checked: ca,
                style: sa,
                ..
            },
            DisplayRow::Action {
                id: id_b,
                label: lb,
                enabled: eb,
                checked: cb,
                style: sb,
                ..
            },
        ) => id_a == id_b && la == lb && ea == eb && ca == cb && sa == sb,
        (DisplayRow::Separator, DisplayRow::Separator) => true,
        (DisplayRow::SectionHeader { label: la }, DisplayRow::SectionHeader { label: lb }) => {
            la == lb
        }
        (
            DisplayRow::Submenu {
                id: id_a,
                label: la,
                enabled: ea,
                ..
            },
            DisplayRow::Submenu {
                id: id_b,
                label: lb,
                enabled: eb,
                ..
            },
        ) => id_a == id_b && la == lb && ea == eb,
        _ => false,
    })
}

impl MenuViewElement {
    /// Hit-test: find which row index is at the given local y coordinate.
    /// Returns None if the row is non-interactive.
    fn hit_test_y(&self, local_y: f32) -> Option<usize> {
        let mut y = self.sizing.padding;
        for (i, row) in self.rows.iter().enumerate() {
            let h = row.height(&self.sizing);
            if local_y >= y && local_y < y + h {
                return row.interactive().then_some(i);
            }
            y += h;
        }
        None
    }

    fn first_interactive_index(&self) -> Option<usize> {
        self.rows.iter().position(DisplayRow::interactive)
    }

    fn last_interactive_index(&self) -> Option<usize> {
        self.rows.iter().rposition(DisplayRow::interactive)
    }

    fn next_interactive_index(&self, from: Option<usize>, direction: i32) -> Option<usize> {
        let interactive: Vec<usize> = self
            .rows
            .iter()
            .enumerate()
            .filter_map(|(index, row)| row.interactive().then_some(index))
            .collect();

        if interactive.is_empty() {
            return None;
        }

        let current = from
            .and_then(|index| interactive.iter().position(|i| *i == index))
            .unwrap_or(if direction < 0 {
                0
            } else {
                interactive.len() - 1
            });

        let next = if direction > 0 {
            (current + 1) % interactive.len()
        } else if current == 0 {
            interactive.len() - 1
        } else {
            current - 1
        };

        interactive.get(next).copied()
    }

    fn select_index(&self, index: usize) {
        let Some(row) = self.rows.get(index) else {
            return;
        };
        let Some(id) = row.id() else { return };
        if let Some(ref on_select) = self.on_select {
            on_select(id);
        }
    }

    /// Map a virtual accessibility-child index (the position in
    /// `accessibility_virtual_children` emission order, which skips
    /// separators and section headers) back to its display-row index.
    /// Must mirror the emission loop exactly — pinned by the container
    /// test that activates a row past a separator (audit C-041).
    fn row_index_for_virtual_child(&self, virtual_index: usize) -> Option<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                matches!(row, DisplayRow::Action { .. } | DisplayRow::Submenu { .. })
            })
            .nth(virtual_index)
            .map(|(row_index, _)| row_index)
    }

    fn handle_keyboard(&mut self, event: &KeyboardEvent) -> EventOutcome {
        if !self.focused {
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

        if *repeat || modifiers.command_or_control() || modifiers.alt || modifiers.super_key {
            return EventOutcome::ignored();
        }

        match key {
            Key::Named(NamedKey::ArrowDown) => {
                self.focused_index = self.next_interactive_index(self.focused_index, 1);
                EventOutcome::redraw()
            }
            Key::Named(NamedKey::ArrowUp) => {
                self.focused_index = self.next_interactive_index(self.focused_index, -1);
                EventOutcome::redraw()
            }
            Key::Named(NamedKey::Home) => {
                self.focused_index = self.first_interactive_index();
                EventOutcome::redraw()
            }
            Key::Named(NamedKey::End) => {
                self.focused_index = self.last_interactive_index();
                EventOutcome::redraw()
            }
            Key::Named(NamedKey::Enter | NamedKey::Space) => {
                if let Some(index) = self.focused_index {
                    self.select_index(index);
                    EventOutcome::handled()
                } else {
                    EventOutcome::ignored()
                }
            }
            _ => EventOutcome::ignored(),
        }
    }

    fn render_row(
        &self,
        ctx: &mut RenderContext,
        row: &DisplayRow,
        index: usize,
        y: f32,
        width: f32,
    ) {
        match row {
            DisplayRow::Separator => {
                let line_y = y + self.sizing.separator_height / 2.0;
                let sep_style = BoxStyle::new().fill(self.colors.separator);
                let sep_rect = Rect::from_xywh(
                    self.sizing.item_padding_h,
                    line_y - 0.5,
                    width - self.sizing.item_padding_h * 2.0,
                    1.0,
                );
                ctx.draw_rect(sep_rect, &sep_style);
            }
            DisplayRow::SectionHeader { label } => {
                let header_rect = Rect::from_xywh(
                    self.sizing.item_padding_h,
                    y,
                    width - self.sizing.item_padding_h * 2.0,
                    self.sizing.section_header_height,
                );
                let header_style = self
                    .text_style
                    .clone()
                    .color(self.colors.section_header)
                    .font_size(11.0);
                ctx.draw_text_in_rect(label, header_rect, &header_style);
            }
            DisplayRow::Action {
                label,
                style,
                enabled,
                shortcut,
                checked,
                ..
            } => {
                self.render_action_row(
                    ctx,
                    ActionRowSpec {
                        index,
                        y,
                        width,
                        label,
                        style: *style,
                        enabled: *enabled,
                        shortcut: shortcut.as_ref(),
                        checked: *checked,
                        trailing_chevron: false,
                    },
                );
            }
            DisplayRow::Submenu { label, enabled, .. } => {
                self.render_action_row(
                    ctx,
                    ActionRowSpec {
                        index,
                        y,
                        width,
                        label,
                        style: MenuItemStyle::Normal,
                        enabled: *enabled,
                        shortcut: None,
                        checked: false,
                        trailing_chevron: true,
                    },
                );
            }
        }
    }

    fn render_action_row(&self, ctx: &mut RenderContext, spec: ActionRowSpec<'_>) {
        let ActionRowSpec {
            index,
            y,
            width,
            label,
            style,
            enabled,
            shortcut,
            checked,
            trailing_chevron,
        } = spec;
        let is_hovered = self.hovered_index == Some(index)
            || (self.focus_visible && self.focused_index == Some(index));
        let is_pressed = self.pressed_index == Some(index);

        let item_bg = if is_pressed {
            Some(self.colors.item_pressed)
        } else if is_hovered {
            Some(self.colors.item_hover)
        } else {
            None
        };
        if let Some(bg_color) = item_bg {
            let hover_rect = Rect::from_xywh(
                self.sizing.padding,
                y,
                width - self.sizing.padding * 2.0,
                self.sizing.item_height,
            );
            let hover_style = BoxStyle::new().fill(bg_color).corner_radius(4.0);
            ctx.draw_rect(hover_rect, &hover_style);
        }

        let text_color = if !enabled {
            self.colors.text_disabled
        } else if matches!(style, MenuItemStyle::Danger) {
            self.colors.text_danger
        } else {
            self.colors.text
        };

        let icon_left = self.sizing.item_padding_h;
        let icon_width = if self.any_row_has_icon {
            self.sizing.icon_column_width + self.sizing.icon_label_gap
        } else {
            0.0
        };
        let label_left = icon_left + icon_width;
        let trailing_right = self.sizing.item_padding_h;
        let trailing_width = self.sizing.trailing_column_width;
        let trailing_left = width - trailing_right - trailing_width;
        let label_right = if shortcut.is_some() || checked || trailing_chevron {
            (trailing_left - self.sizing.label_trailing_gap).max(label_left)
        } else {
            width - trailing_right
        };

        let label_rect = Rect::from_xywh(
            label_left,
            y,
            (label_right - label_left).max(0.0),
            self.sizing.item_height,
        );
        let label_style = self.text_style.clone().color(text_color);
        ctx.draw_text_in_rect(label, label_rect, &label_style);

        if let Some(shortcut) = shortcut {
            let shortcut_rect =
                Rect::from_xywh(trailing_left, y, trailing_width, self.sizing.item_height);
            let shortcut_style = TextStyle::default()
                .align(Align2::RIGHT_CENTER)
                .color(self.colors.accessory);
            ctx.draw_text_in_rect(&format_shortcut(shortcut), shortcut_rect, &shortcut_style);
        } else if checked {
            let trailing_rect =
                Rect::from_xywh(trailing_left, y, trailing_width, self.sizing.item_height);
            let check_style = TextStyle::default()
                .align(Align2::RIGHT_CENTER)
                .color(text_color);
            ctx.draw_text_in_rect("\u{2713}", trailing_rect, &check_style);
        } else if trailing_chevron {
            let chevron_rect =
                Rect::from_xywh(trailing_left, y, trailing_width, self.sizing.item_height);
            let chevron_style = TextStyle::default()
                .align(Align2::RIGHT_CENTER)
                .color(self.colors.accessory);
            ctx.draw_text_in_rect("\u{25B8}", chevron_rect, &chevron_style);
        }
    }
}

impl Element for MenuViewElement {
    fn layout(&mut self, constraints: BoxConstraints, ctx: &mut LayoutCtx) -> Size {
        // Measure label widths to find optimal panel width.
        let mut max_text_width: f32 = 0.0;
        let mut max_shortcut_width: f32 = 0.0;
        let mut text_style = self.text_style.clone();

        if text_style.font_family.is_none()
            && let Some(default) = ctx.get::<crate::text::DefaultFontFamily>()
        {
            text_style.font_family = Some(default.name().to_string());
        }

        if let Some(measurer) = ctx.get::<crate::text::TextMeasurer>() {
            for row in &self.rows {
                match row {
                    DisplayRow::Action {
                        label, shortcut, ..
                    } => {
                        let measured = measurer.measure(label, &text_style, None);
                        max_text_width = max_text_width.max(measured.width);
                        if let Some(shortcut) = shortcut {
                            let s = format_shortcut(shortcut);
                            let m = measurer.measure(&s, &text_style, None);
                            max_shortcut_width = max_shortcut_width.max(m.width);
                        }
                    }
                    DisplayRow::Submenu { label, .. } => {
                        let measured = measurer.measure(label, &text_style, None);
                        max_text_width = max_text_width.max(measured.width);
                    }
                    DisplayRow::SectionHeader { label } => {
                        let measured = measurer.measure(label, &text_style, None);
                        max_text_width = max_text_width.max(measured.width);
                    }
                    DisplayRow::Separator => {}
                }
            }
        } else {
            // Fallback: estimate from character count.
            let char_width = text_style.font_size * 0.6;
            for row in &self.rows {
                match row {
                    DisplayRow::Action {
                        label, shortcut, ..
                    } => {
                        let w = label.len() as f32 * char_width;
                        max_text_width = max_text_width.max(w);
                        if let Some(shortcut) = shortcut {
                            let s = format_shortcut(shortcut);
                            let sw = s.chars().count() as f32 * char_width;
                            max_shortcut_width = max_shortcut_width.max(sw);
                        }
                    }
                    DisplayRow::Submenu { label, .. } | DisplayRow::SectionHeader { label } => {
                        let w = label.len() as f32 * char_width;
                        max_text_width = max_text_width.max(w);
                    }
                    DisplayRow::Separator => {}
                }
            }
        }

        self.text_style = text_style;

        // Width = icon column (if any) + label + trailing column (when non-empty)
        // + horizontal padding on both ends.
        let any_trailing = self.rows.iter().any(|row| match row {
            DisplayRow::Action {
                shortcut, checked, ..
            } => shortcut.is_some() || *checked,
            DisplayRow::Submenu { .. } => true,
            _ => false,
        });
        let icon_w = if self.any_row_has_icon {
            self.sizing.icon_column_width + self.sizing.icon_label_gap
        } else {
            0.0
        };
        let trailing_w = if any_trailing {
            self.sizing.trailing_column_width + self.sizing.label_trailing_gap
        } else {
            0.0
        };
        // Widen to fit shortcut text if it overflows the reserved column.
        let trailing_w = trailing_w.max(max_shortcut_width + self.sizing.label_trailing_gap);

        let content_width = self.sizing.item_padding_h * 2.0 + icon_w + max_text_width + trailing_w;
        // Three-mode sizing (Auto / Fixed) plus optional min/max constraints.
        // Mirrors `FrameSize`'s split: pick a base, then clamp by the range.
        let mut width = match self.sizing.width {
            MenuWidth::Auto => content_width,
            MenuWidth::Fixed(value) => value,
        };
        if let Some(min) = self.sizing.min_width {
            width = width.max(min);
        }
        if let Some(max) = self.sizing.max_width {
            width = width.min(max);
        }

        // Hug the content width, but never exceed the available width when the
        // axis is bounded. `to_finite(width).min(width)` on the legacy proposal:
        // bounded → `max.min(content)`, unbounded → the content width itself.
        let final_width = if constraints.has_bounded_width() {
            constraints.max.width.min(width)
        } else {
            width
        };
        let final_height = if constraints.has_bounded_height() {
            constraints.max.height.min(self.total_height)
        } else {
            self.total_height
        };

        constraints.constrain(Size::new(final_width, final_height))
    }

    fn render(&self, ctx: &mut RenderContext, size: Size) {
        // Draw menu panel background.
        let panel_rect = Rect::new(Point::ZERO, size);
        let panel_style = BoxStyle::new()
            .fill(self.colors.background)
            .stroke(Stroke::new(self.colors.border, 1.0))
            .corner_radius(self.sizing.corner_radius);
        ctx.draw_rect(panel_rect, &panel_style);

        let mut y = self.sizing.padding;
        for (i, row) in self.rows.iter().enumerate() {
            self.render_row(ctx, row, i, y, size.width);
            y += row.height(&self.sizing);
        }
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

impl Accessible for MenuViewElement {
    fn accessibility(&self) -> Option<AccessibilityNode> {
        Some(
            AccessibilityNode::new(AccessibilityRole::Menu)
                .element_id(self.id)
                .state(AccessibilityState {
                    focused: self.focused,
                    selected: false,
                    toggled: None,
                    expanded: None,
                    multiselectable: false,
                    disabled: self.first_interactive_index().is_none(),
                })
                .action(AccessibilityAction::Focus),
        )
    }

    fn accessibility_virtual_children(&self, bounds: Rect) -> Vec<AccessibilityNode> {
        // Row layout mirrors `hit_test_y` and `render`: rows stack from
        // `sizing.padding` and span the full menu width. Publishing
        // per-row absolute bounds lets assistive tech (and the kui-test
        // harness) address each MenuItem directly instead of treating
        // the whole menu as one hit target.
        let mut y = bounds.origin.y + self.sizing.padding;
        let row_x = bounds.origin.x;
        let row_w = bounds.size.width;
        let mut nodes = Vec::with_capacity(self.rows.len());
        for (index, row) in self.rows.iter().enumerate() {
            let h = row.height(&self.sizing);
            let row_bounds = Rect::from_xywh(row_x, y, row_w, h);
            y += h;
            let node = match row {
                DisplayRow::Action {
                    label,
                    enabled,
                    checked,
                    ..
                } => AccessibilityNode::new(AccessibilityRole::MenuItem)
                    .name(label.clone())
                    .bounds(row_bounds)
                    .state(AccessibilityState {
                        focused: self.focused && self.focused_index == Some(index),
                        selected: false,
                        toggled: Some(*checked),
                        expanded: None,
                        multiselectable: false,
                        disabled: !enabled,
                    })
                    .action(AccessibilityAction::Press),
                DisplayRow::Submenu { label, enabled, .. } => {
                    AccessibilityNode::new(AccessibilityRole::MenuItem)
                        .name(label.clone())
                        .bounds(row_bounds)
                        .state(AccessibilityState {
                            focused: self.focused && self.focused_index == Some(index),
                            selected: false,
                            toggled: None,
                            expanded: None,
                            multiselectable: false,
                            disabled: !enabled,
                        })
                        .action(AccessibilityAction::Press)
                }
                DisplayRow::Separator | DisplayRow::SectionHeader { .. } => continue,
            };
            nodes.push(node);
        }
        nodes
    }

    fn perform_accessibility_action(
        &mut self,
        request: &AccessibilityActionRequest,
    ) -> EventOutcome {
        // Virtual menu-item activation (audit C-041): the container
        // resolved a Click on a synthesized row node back to this menu
        // with the row's emission index. Map it to the display-row index
        // (the emission loop skips separators/section headers) and fire
        // the same `select_index` a pointer click or Enter runs. Disabled
        // rows stay inert, matching hit-testing and keyboard navigation.
        let AccessibilityActionRequest::ActivateVirtualChild(virtual_index) = request else {
            return EventOutcome::ignored();
        };
        let Some(row_index) = self.row_index_for_virtual_child(*virtual_index) else {
            return EventOutcome::ignored();
        };
        if !self.rows[row_index].interactive() {
            return EventOutcome::ignored();
        }
        self.select_index(row_index);
        EventOutcome::handled()
    }
}

impl Focusable for MenuViewElement {
    fn focus_behavior(&self) -> FocusBehavior {
        if self.first_interactive_index().is_some() {
            FocusBehavior::focusable()
        } else {
            FocusBehavior::disabled()
        }
    }
}

impl EventHandler for MenuViewElement {
    fn on_event(&mut self, event: &InputEvent, _ctx: &EventContext, bounds: Rect) -> EventOutcome {
        match event {
            InputEvent::MouseMoved { x, y, .. } => {
                let point = Point::new(*x, *y);
                if bounds.contains(point) {
                    let local_y = *y - bounds.origin.y;
                    let old_hover = self.hovered_index;
                    self.hovered_index = self.hit_test_y(local_y);
                    if old_hover != self.hovered_index {
                        return EventOutcome::redraw();
                    }
                    return EventOutcome::handled();
                }
                let old_hover = self.hovered_index;
                self.hovered_index = None;
                if old_hover.is_some() {
                    return EventOutcome::redraw();
                }
                EventOutcome::ignored()
            }
            InputEvent::MouseLeft { .. } => {
                if self.hovered_index.is_some() || self.pressed_index.is_some() {
                    self.hovered_index = None;
                    self.pressed_index = None;
                    return EventOutcome::redraw();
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
                if *button != crate::input::MouseButton::Left {
                    return EventOutcome::ignored();
                }

                if *pressed {
                    let point = Point::new(*x, *y);
                    let old_pressed = self.pressed_index;
                    self.pressed_index = if bounds.contains(point) {
                        let local_y = *y - bounds.origin.y;
                        self.hit_test_y(local_y)
                    } else {
                        None
                    };

                    if old_pressed != self.pressed_index {
                        return EventOutcome::redraw();
                    }
                    return EventOutcome::handled();
                }

                let had_pressed = self.pressed_index.take().is_some();

                let point = Point::new(*x, *y);
                if !bounds.contains(point) {
                    if had_pressed {
                        return EventOutcome::redraw();
                    }
                    return EventOutcome::ignored();
                }

                let local_y = *y - bounds.origin.y;
                if let Some(index) = self.hit_test_y(local_y) {
                    self.select_index(index);
                    if had_pressed {
                        return EventOutcome::redraw();
                    }
                    return EventOutcome::handled();
                }
                if had_pressed {
                    return EventOutcome::redraw();
                }
                EventOutcome::ignored()
            }
            InputEvent::FocusGained { visible, .. } => {
                self.focused = true;
                self.focus_visible = *visible;
                if self.focused_index.is_none() {
                    self.focused_index = self.first_interactive_index();
                }
                EventOutcome::redraw()
            }
            InputEvent::FocusVisibilityChanged { visible, .. } => {
                self.focus_visible = *visible;
                EventOutcome::redraw()
            }
            InputEvent::FocusLost { .. } => {
                self.focused = false;
                self.focus_visible = false;
                EventOutcome::redraw()
            }
            InputEvent::Keyboard { event, .. } => self.handle_keyboard(event),
            _ => EventOutcome::ignored(),
        }
    }
}
#[cfg(test)]
mod tests;
