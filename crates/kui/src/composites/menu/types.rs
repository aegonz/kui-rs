//! Menu data model types.
//!
//! Provides reusable types for building menus (context menus, dropdowns, etc.):
//! - [`MenuItem`] — a single item: action, separator, section header, or submenu.
//! - [`MenuItemKind`] — the algebraic shape of a menu item.
//! - [`MenuItemStyle`] — visual style for action items (`Normal` or `Danger`).
//! - [`MenuIcon`] — optional leading icon factory for action and submenu rows.
//! - [`MenuStyle`] — sizing and color configuration for menu rendering.
//!
//! Keyboard shortcuts displayed on action rows reuse [`crate::input::Shortcut`]
//! and are rendered via [`format_shortcut`].

use std::fmt;
use std::sync::Arc;

use crate::component::AnyView;
use crate::input::{Key, NamedKey, Shortcut, ShortcutKey};
use crate::style::Color;

/// Visual style for action menu items.
///
/// Only meaningful for `Action` items; sections and submenus render with
/// the default text color.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MenuItemStyle {
    /// Normal action item.
    #[default]
    Normal,
    /// Destructive action (rendered in danger color).
    Danger,
}

/// A factory that produces a leading icon view for an action or submenu row.
///
/// Wraps `Arc<dyn Fn() -> Box<dyn AnyView>>` so any view type can be used as
/// an icon. The factory is invoked when the menu row is built.
#[derive(Clone)]
pub struct MenuIcon(pub Arc<dyn Fn() -> Box<dyn AnyView> + Send + Sync>);

impl MenuIcon {
    /// Create a new icon from a closure.
    pub fn new<F, V>(factory: F) -> Self
    where
        F: Fn() -> V + Send + Sync + 'static,
        V: crate::component::View + 'static,
    {
        Self(Arc::new(move || Box::new(factory()) as Box<dyn AnyView>))
    }

    /// Build the icon view.
    pub fn build(&self) -> Box<dyn AnyView> {
        (self.0)()
    }
}

impl fmt::Debug for MenuIcon {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MenuIcon(<factory>)")
    }
}

/// Shape of a menu item.
///
/// Covers actions, separators, in-line section headers, and nested submenus
/// — matching the SwiftUI / macOS / web context-menu data model.
#[derive(Debug, Clone)]
pub enum MenuItemKind {
    /// A clickable action.
    Action {
        /// Display label.
        label: String,
        /// Optional leading icon.
        icon: Option<MenuIcon>,
        /// Optional keyboard-shortcut hint shown right-aligned.
        ///
        /// Display-only — selecting the item still fires `on_select`. Wiring
        /// the actual shortcut to fire the action is the caller's concern,
        /// typically via the command system in `crate::input::CommandBinding`.
        shortcut: Option<Shortcut>,
        /// Whether the row renders a check glyph at the trailing edge.
        checked: bool,
        /// Visual style.
        style: MenuItemStyle,
    },
    /// A horizontal divider line between groups.
    Separator,
    /// A labeled section header followed by inline items.
    ///
    /// Section headers are non-interactive and are skipped by roving focus.
    Section {
        /// Display label rendered as a small all-caps header.
        label: String,
        /// Items rendered inline below the header.
        items: Vec<MenuItem>,
    },
    /// A row that opens a nested submenu when activated.
    Submenu {
        /// Display label.
        label: String,
        /// Optional leading icon.
        icon: Option<MenuIcon>,
        /// Items shown in the nested submenu.
        items: Vec<MenuItem>,
    },
}

/// A single menu item.
///
/// Items are constructed via the convenience builders ([`MenuItem::new`],
/// [`MenuItem::separator`], [`MenuItem::section`], [`MenuItem::submenu`])
/// and decorated with chained modifiers ([`MenuItem::danger`],
/// [`MenuItem::icon`], [`MenuItem::shortcut`], [`MenuItem::checked`],
/// [`MenuItem::enabled`]).
///
/// # Example
///
/// ```ignore
/// use kui::composites::menu::{MenuItem, MenuIcon};
/// use kui::input::Shortcut;
///
/// let items = vec![
///     MenuItem::section("Edit", vec![
///         MenuItem::new("copy", "Copy").shortcut(Shortcut::cmd('c')),
///         MenuItem::new("paste", "Paste").shortcut(Shortcut::cmd('v')),
///     ]),
///     MenuItem::separator(),
///     MenuItem::submenu("move", "Move To", vec![
///         MenuItem::new("left", "Left"),
///         MenuItem::new("right", "Right"),
///     ]),
///     MenuItem::new("delete", "Delete").danger(),
/// ];
/// ```
#[derive(Debug, Clone)]
pub struct MenuItem {
    /// Stable identifier used by `on_select` callbacks.
    ///
    /// Empty for separators; for sections the id is unused but required
    /// for symmetry. For actions and submenus the id should be unique
    /// within the menu.
    pub id: String,
    /// Whether the row is interactive.
    pub enabled: bool,
    /// The kind of menu item.
    pub kind: MenuItemKind,
}

impl MenuItem {
    /// Create a new action menu item.
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            enabled: true,
            kind: MenuItemKind::Action {
                label: label.into(),
                icon: None,
                shortcut: None,
                checked: false,
                style: MenuItemStyle::Normal,
            },
        }
    }

    /// Create a separator item.
    pub fn separator() -> Self {
        Self {
            id: String::new(),
            enabled: false,
            kind: MenuItemKind::Separator,
        }
    }

    /// Create a labeled section header containing inline items.
    pub fn section(label: impl Into<String>, items: Vec<MenuItem>) -> Self {
        Self {
            id: String::new(),
            enabled: false,
            kind: MenuItemKind::Section {
                label: label.into(),
                items,
            },
        }
    }

    /// Create a submenu item that opens a nested menu when activated.
    pub fn submenu(id: impl Into<String>, label: impl Into<String>, items: Vec<MenuItem>) -> Self {
        Self {
            id: id.into(),
            enabled: true,
            kind: MenuItemKind::Submenu {
                label: label.into(),
                icon: None,
                items,
            },
        }
    }

    /// Mark an action item as destructive.
    ///
    /// No-op for non-action kinds.
    #[must_use]
    pub fn danger(mut self) -> Self {
        if let MenuItemKind::Action { style, .. } = &mut self.kind {
            *style = MenuItemStyle::Danger;
        }
        self
    }

    /// Set whether the item is interactive.
    #[must_use]
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Attach a leading icon factory to an action or submenu row.
    ///
    /// No-op for separators and section headers.
    #[must_use]
    pub fn icon(mut self, icon: MenuIcon) -> Self {
        match &mut self.kind {
            MenuItemKind::Action { icon: slot, .. } | MenuItemKind::Submenu { icon: slot, .. } => {
                *slot = Some(icon);
            }
            _ => {}
        }
        self
    }

    /// Attach a keyboard-shortcut hint to an action row (display-only).
    ///
    /// No-op for non-action kinds.
    #[must_use]
    pub fn shortcut(mut self, shortcut: Shortcut) -> Self {
        if let MenuItemKind::Action { shortcut: slot, .. } = &mut self.kind {
            *slot = Some(shortcut);
        }
        self
    }

    /// Mark an action row as checked (renders a trailing check glyph).
    ///
    /// No-op for non-action kinds.
    #[must_use]
    pub fn checked(mut self, checked: bool) -> Self {
        if let MenuItemKind::Action { checked: slot, .. } = &mut self.kind {
            *slot = checked;
        }
        self
    }

    /// Returns the display label for this item, or an empty string for
    /// separators.
    #[inline]
    pub fn label(&self) -> &str {
        match &self.kind {
            MenuItemKind::Action { label, .. }
            | MenuItemKind::Section { label, .. }
            | MenuItemKind::Submenu { label, .. } => label,
            MenuItemKind::Separator => "",
        }
    }

    /// Returns the action style for action rows; `Normal` otherwise.
    #[inline]
    pub fn action_style(&self) -> MenuItemStyle {
        if let MenuItemKind::Action { style, .. } = &self.kind {
            *style
        } else {
            MenuItemStyle::Normal
        }
    }

    /// Returns the leading icon for action and submenu rows.
    #[inline]
    pub fn leading_icon(&self) -> Option<&MenuIcon> {
        match &self.kind {
            MenuItemKind::Action { icon, .. } | MenuItemKind::Submenu { icon, .. } => icon.as_ref(),
            _ => None,
        }
    }

    /// Returns the keyboard-shortcut hint for action rows.
    #[inline]
    pub fn shortcut_hint(&self) -> Option<&Shortcut> {
        if let MenuItemKind::Action { shortcut, .. } = &self.kind {
            shortcut.as_ref()
        } else {
            None
        }
    }

    /// Returns the checked state for action rows.
    #[inline]
    pub fn is_checked(&self) -> bool {
        matches!(&self.kind, MenuItemKind::Action { checked: true, .. })
    }

    /// Returns true for separator items.
    #[inline]
    pub fn is_separator(&self) -> bool {
        matches!(self.kind, MenuItemKind::Separator)
    }

    /// Returns true for action items.
    #[inline]
    pub fn is_action(&self) -> bool {
        matches!(self.kind, MenuItemKind::Action { .. })
    }

    /// Returns true for section headers.
    #[inline]
    pub fn is_section(&self) -> bool {
        matches!(self.kind, MenuItemKind::Section { .. })
    }

    /// Returns true for submenu rows.
    #[inline]
    pub fn is_submenu(&self) -> bool {
        matches!(self.kind, MenuItemKind::Submenu { .. })
    }

    /// Returns the inline items contained in a section header, if any.
    #[inline]
    pub fn section_items(&self) -> Option<&[MenuItem]> {
        if let MenuItemKind::Section { items, .. } = &self.kind {
            Some(items)
        } else {
            None
        }
    }

    /// Returns the items contained in a submenu row, if any.
    #[inline]
    pub fn submenu_items(&self) -> Option<&[MenuItem]> {
        if let MenuItemKind::Submenu { items, .. } = &self.kind {
            Some(items)
        } else {
            None
        }
    }
}

/// How the menu sizes itself horizontally.
///
/// Composes with `MenuSizing::min_width` / `max_width`: the base mode picks
/// the starting width, then min/max clamp it. Mirrors `FrameSize`'s split of
/// "base intent" vs. "constraint range," keeping the menu's API symmetric
/// with the rest of the framework.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum MenuWidth {
    /// Hug the widest content row. The natural intrinsic mode.
    #[default]
    Auto,
    /// Pin to this exact width regardless of content. Long labels overflow
    /// or clip; pair with `max_width` is redundant here. Use when a
    /// design pins the menu width independently of its rows (the original
    /// pre-`Auto` behavior).
    Fixed(f32),
}

/// Sizing constants for menu rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuSizing {
    /// Base horizontal sizing mode (Auto or Fixed).
    pub width: MenuWidth,
    /// Optional minimum width. Applied after the base mode resolves; useful
    /// for "hug content but never narrower than this" layouts.
    pub min_width: Option<f32>,
    /// Optional maximum width. Applied after the base mode resolves; useful
    /// for "hug content but cap at this" layouts.
    pub max_width: Option<f32>,
    /// Normal item height in pixels.
    pub item_height: f32,
    /// Separator height in pixels.
    pub separator_height: f32,
    /// Section header height in pixels.
    pub section_header_height: f32,
    /// Padding inside the menu panel.
    pub padding: f32,
    /// Horizontal padding inside each item.
    pub item_padding_h: f32,
    /// Width reserved for the leading icon column when any sibling row
    /// has an icon.
    pub icon_column_width: f32,
    /// Spacing between the icon column and the label.
    pub icon_label_gap: f32,
    /// Width reserved for the trailing accessory (shortcut hint, check glyph,
    /// submenu chevron).
    pub trailing_column_width: f32,
    /// Spacing between the label and the trailing column.
    pub label_trailing_gap: f32,
    /// Corner radius for the menu panel.
    pub corner_radius: f32,
}

impl Default for MenuSizing {
    fn default() -> Self {
        Self {
            // Default preserves the historical "min 200, can grow with content"
            // behavior: the field used to be `width: 200.0` interpreted as a
            // floor by `MenuView::layout`. Express that intent explicitly now.
            width: MenuWidth::Auto,
            min_width: Some(200.0),
            max_width: None,
            item_height: 28.0,
            separator_height: 9.0,
            section_header_height: 22.0,
            padding: 4.0,
            item_padding_h: 12.0,
            icon_column_width: 18.0,
            icon_label_gap: 8.0,
            trailing_column_width: 56.0,
            label_trailing_gap: 12.0,
            corner_radius: 8.0,
        }
    }
}

/// Color scheme for menu rendering.
#[derive(Debug, Clone, PartialEq)]
pub struct MenuColors {
    /// Menu panel background.
    pub background: Color,
    /// Menu panel border.
    pub border: Color,
    /// Hovered item background.
    pub item_hover: Color,
    /// Pressed/active item background.
    pub item_pressed: Color,
    /// Normal text color.
    pub text: Color,
    /// Disabled text color.
    pub text_disabled: Color,
    /// Danger/destructive text color.
    pub text_danger: Color,
    /// Accessory text color (shortcut hint, chevron) on normal rows.
    pub accessory: Color,
    /// Section header text color.
    pub section_header: Color,
    /// Separator line color.
    pub separator: Color,
}

impl Default for MenuColors {
    fn default() -> Self {
        // Catppuccin Mocha palette
        Self {
            background: Color::rgba(0x1e, 0x1e, 0x2e, 0xf0), // Base with slight transparency
            border: Color::rgb(0x45, 0x47, 0x5a),            // Surface1
            item_hover: Color::rgb(0x31, 0x32, 0x44),        // Surface0
            item_pressed: Color::rgb(0x45, 0x47, 0x5a),      // Surface1 (deeper than hover)
            text: Color::rgb(0xcd, 0xd6, 0xf4),              // Text
            text_disabled: Color::rgb(0x6c, 0x70, 0x86),     // Overlay0
            text_danger: Color::rgb(0xf3, 0x8b, 0xa8),       // Red
            accessory: Color::rgb(0x9c, 0xa0, 0xb0),         // Overlay2
            section_header: Color::rgb(0x9c, 0xa0, 0xb0),    // Overlay2
            separator: Color::rgb(0x31, 0x32, 0x44),         // Surface0
        }
    }
}

/// Overall menu style configuration.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MenuStyle {
    /// Sizing configuration.
    pub sizing: MenuSizing,
    /// Color scheme.
    pub colors: MenuColors,
}

impl MenuStyle {
    /// Create a new menu style with defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the base horizontal sizing mode.
    ///
    /// `MenuWidth::Auto` (the default) hugs the widest content row;
    /// `MenuWidth::Fixed(w)` pins the menu to `w` regardless of content.
    /// Both compose with `min_width` / `max_width` (the constraint range
    /// is applied after the base mode resolves).
    #[must_use]
    pub fn width(mut self, width: MenuWidth) -> Self {
        self.sizing.width = width;
        self
    }

    /// Set a minimum width. Composes with the base sizing mode: e.g.
    /// `Auto` plus `min_width(200)` means "hug content but never narrower
    /// than 200." Defaults to `Some(200.0)` for backwards compatibility
    /// with the original menu width.
    #[must_use]
    pub fn min_width(mut self, min_width: f32) -> Self {
        self.sizing.min_width = Some(min_width);
        self
    }

    /// Set a maximum width. Composes with the base sizing mode: e.g.
    /// `Auto` plus `max_width(400)` means "hug content but cap at 400."
    #[must_use]
    pub fn max_width(mut self, max_width: f32) -> Self {
        self.sizing.max_width = Some(max_width);
        self
    }

    /// Clear the default `min_width`. Useful when you want a strictly
    /// content-sized menu without the historical 200pt floor.
    #[must_use]
    pub fn no_min_width(mut self) -> Self {
        self.sizing.min_width = None;
        self
    }

    /// Calculate the total height for a list of items, including section
    /// headers and inline section items but excluding submenus (which open
    /// in a separate popup).
    pub fn total_height(&self, items: &[MenuItem]) -> f32 {
        items.iter().map(|item| self.item_height(item)).sum::<f32>() + self.sizing.padding * 2.0
    }

    /// Returns the rendered height contributed by a single top-level item,
    /// including any inline section content.
    pub fn item_height(&self, item: &MenuItem) -> f32 {
        match &item.kind {
            MenuItemKind::Separator => self.sizing.separator_height,
            MenuItemKind::Section { items, .. } => {
                self.sizing.section_header_height
                    + items
                        .iter()
                        .map(|child| self.item_height(child))
                        .sum::<f32>()
            }
            MenuItemKind::Action { .. } | MenuItemKind::Submenu { .. } => self.sizing.item_height,
        }
    }
}

/// Format a [`Shortcut`] as a platform-appropriate display string.
///
/// On macOS this renders compact glyphs (`⇧⌘C`); on other platforms it renders
/// the textual form (`Shift+Ctrl+C`).
///
/// Modifiers are emitted in canonical order (Control, Option/Alt, Shift,
/// Command/Super on macOS; Ctrl, Alt, Shift, Win elsewhere) to match the
/// platform conventions.
#[must_use]
pub fn format_shortcut(shortcut: &Shortcut) -> String {
    if cfg!(target_os = "macos") {
        format_shortcut_macos(shortcut)
    } else {
        format_shortcut_pc(shortcut)
    }
}

fn format_shortcut_macos(shortcut: &Shortcut) -> String {
    let mut out = String::new();
    if shortcut.modifiers.control {
        out.push('\u{2303}'); // ⌃
    }
    if shortcut.modifiers.alt {
        out.push('\u{2325}'); // ⌥
    }
    if shortcut.modifiers.shift {
        out.push('\u{21E7}'); // ⇧
    }
    if shortcut.modifiers.super_key {
        out.push('\u{2318}'); // ⌘
    }
    out.push_str(&format_shortcut_key(&shortcut.key));
    out
}

fn format_shortcut_pc(shortcut: &Shortcut) -> String {
    let mut parts: Vec<&str> = Vec::with_capacity(4);
    if shortcut.modifiers.control {
        parts.push("Ctrl");
    }
    if shortcut.modifiers.alt {
        parts.push("Alt");
    }
    if shortcut.modifiers.shift {
        parts.push("Shift");
    }
    if shortcut.modifiers.super_key {
        parts.push("Win");
    }
    let key_text = format_shortcut_key(&shortcut.key);
    if parts.is_empty() {
        key_text
    } else {
        format!("{}+{}", parts.join("+"), key_text)
    }
}

fn format_shortcut_key(key: &ShortcutKey) -> String {
    match key {
        ShortcutKey::Logical(Key::Character(c)) => c.to_uppercase().collect(),
        ShortcutKey::Logical(Key::Named(named)) => format_named_key(*named).to_string(),
        ShortcutKey::Logical(Key::Unidentified) => "?".to_string(),
        ShortcutKey::Physical(_) => "?".to_string(),
    }
}

fn format_named_key(key: NamedKey) -> &'static str {
    match key {
        NamedKey::Enter => "Return",
        NamedKey::Escape => "Esc",
        NamedKey::Tab => "Tab",
        NamedKey::Space => "Space",
        NamedKey::Backspace => "Delete",
        NamedKey::Delete => "Del",
        NamedKey::ArrowUp => "\u{2191}",    // ↑
        NamedKey::ArrowDown => "\u{2193}",  // ↓
        NamedKey::ArrowLeft => "\u{2190}",  // ←
        NamedKey::ArrowRight => "\u{2192}", // →
        NamedKey::Home => "Home",
        NamedKey::End => "End",
        NamedKey::PageUp => "PgUp",
        NamedKey::PageDown => "PgDn",
        NamedKey::F1 => "F1",
        NamedKey::F2 => "F2",
        NamedKey::F3 => "F3",
        NamedKey::F4 => "F4",
        NamedKey::F5 => "F5",
        NamedKey::F6 => "F6",
        NamedKey::F7 => "F7",
        NamedKey::F8 => "F8",
        NamedKey::F9 => "F9",
        NamedKey::F10 => "F10",
        NamedKey::F11 => "F11",
        NamedKey::F12 => "F12",
        _ => "?",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::Modifiers;

    #[test]
    fn menu_item_action_constructor() {
        let item = MenuItem::new("copy", "Copy");
        assert_eq!(item.id, "copy");
        assert_eq!(item.label(), "Copy");
        assert!(item.enabled);
        assert!(item.is_action());
        assert!(!item.is_separator());
        assert_eq!(item.action_style(), MenuItemStyle::Normal);
    }

    #[test]
    fn menu_item_separator_constructor() {
        let item = MenuItem::separator();
        assert!(item.is_separator());
        assert!(!item.enabled);
        assert_eq!(item.label(), "");
    }

    #[test]
    fn menu_item_section_constructor() {
        let item = MenuItem::section("Edit", vec![MenuItem::new("copy", "Copy")]);
        assert!(item.is_section());
        assert_eq!(item.label(), "Edit");
        assert_eq!(item.section_items().map(<[_]>::len), Some(1));
    }

    #[test]
    fn menu_item_submenu_constructor() {
        let item = MenuItem::submenu("move", "Move To", vec![MenuItem::new("left", "Left")]);
        assert!(item.is_submenu());
        assert_eq!(item.label(), "Move To");
        assert_eq!(item.submenu_items().map(<[_]>::len), Some(1));
    }

    #[test]
    fn menu_item_danger_only_affects_action() {
        let action = MenuItem::new("delete", "Delete").danger();
        assert_eq!(action.action_style(), MenuItemStyle::Danger);

        // Sections silently ignore .danger() — they have no style.
        let section = MenuItem::section("Edit", Vec::new()).danger();
        assert_eq!(section.action_style(), MenuItemStyle::Normal);
    }

    #[test]
    fn menu_item_disabled_is_independent_of_kind() {
        let item = MenuItem::new("paste", "Paste").enabled(false);
        assert!(!item.enabled);
        assert!(item.is_action());
    }

    #[test]
    fn menu_item_shortcut_only_attaches_to_action() {
        let shortcut = Shortcut::logical(Key::Character('c'), Modifiers::default());
        let action = MenuItem::new("copy", "Copy").shortcut(shortcut.clone());
        assert!(action.shortcut_hint().is_some());

        let submenu = MenuItem::submenu("m", "M", Vec::new()).shortcut(shortcut);
        assert!(submenu.shortcut_hint().is_none());
    }

    #[test]
    fn menu_item_checked_only_attaches_to_action() {
        let action = MenuItem::new("wrap", "Word Wrap").checked(true);
        assert!(action.is_checked());

        let submenu = MenuItem::submenu("m", "M", Vec::new()).checked(true);
        assert!(!submenu.is_checked());
    }

    #[test]
    fn menu_item_icon_attaches_to_action_or_submenu() {
        let icon = MenuIcon::new(|| crate::component::Empty);

        let action = MenuItem::new("copy", "Copy").icon(icon.clone());
        assert!(action.leading_icon().is_some());

        let submenu = MenuItem::submenu("m", "M", Vec::new()).icon(icon.clone());
        assert!(submenu.leading_icon().is_some());

        let separator = MenuItem::separator().icon(icon);
        assert!(separator.leading_icon().is_none());
    }

    #[test]
    fn total_height_walks_sections_inline() {
        let style = MenuStyle::new();
        let items = vec![
            MenuItem::section(
                "Edit",
                vec![
                    MenuItem::new("copy", "Copy"),
                    MenuItem::new("paste", "Paste"),
                ],
            ),
            MenuItem::separator(),
            MenuItem::new("delete", "Delete").danger(),
        ];

        // section header (22) + 2 actions (28*2) + separator (9) + 1 action (28) + padding (4*2)
        let expected = 22.0 + 28.0 * 2.0 + 9.0 + 28.0 + 4.0 * 2.0;
        assert_eq!(style.total_height(&items), expected);
    }

    #[test]
    fn total_height_treats_submenu_as_single_row() {
        let style = MenuStyle::new();
        let items = vec![MenuItem::submenu(
            "move",
            "Move To",
            vec![
                MenuItem::new("a", "A"),
                MenuItem::new("b", "B"),
                MenuItem::new("c", "C"),
            ],
        )];

        // One row + padding — nested items live in a separate popup.
        let expected = 28.0 + 4.0 * 2.0;
        assert_eq!(style.total_height(&items), expected);
    }

    #[test]
    fn total_height_empty() {
        let style = MenuStyle::new();
        let items: Vec<MenuItem> = vec![];
        assert_eq!(style.total_height(&items), 8.0); // Just padding
    }

    #[test]
    fn menu_sizing_default() {
        let sizing = MenuSizing::default();
        assert_eq!(sizing.width, MenuWidth::Auto);
        assert_eq!(sizing.min_width, Some(200.0));
        assert_eq!(sizing.max_width, None);
        assert_eq!(sizing.item_height, 28.0);
        assert_eq!(sizing.separator_height, 9.0);
        assert_eq!(sizing.section_header_height, 22.0);
    }

    #[test]
    fn menu_style_width_sets_fixed_mode() {
        let style = MenuStyle::new().width(MenuWidth::Fixed(250.0));
        assert_eq!(style.sizing.width, MenuWidth::Fixed(250.0));
    }

    #[test]
    fn menu_style_width_auto_is_default() {
        let style = MenuStyle::new();
        assert_eq!(style.sizing.width, MenuWidth::Auto);
    }

    #[test]
    fn menu_style_min_width_overrides_default() {
        let style = MenuStyle::new().min_width(150.0);
        assert_eq!(style.sizing.min_width, Some(150.0));
    }

    #[test]
    fn menu_style_max_width_sets_constraint() {
        let style = MenuStyle::new().max_width(400.0);
        assert_eq!(style.sizing.max_width, Some(400.0));
    }

    #[test]
    fn menu_style_no_min_width_clears_default() {
        let style = MenuStyle::new().no_min_width();
        assert_eq!(style.sizing.min_width, None);
    }

    #[test]
    fn format_shortcut_macos_renders_glyphs() {
        let shortcut = Shortcut::logical(
            Key::Character('c'),
            Modifiers {
                shift: false,
                control: false,
                alt: false,
                super_key: true,
            },
        );
        // ⌘C
        assert_eq!(format_shortcut_macos(&shortcut), "\u{2318}C");
    }

    #[test]
    fn format_shortcut_pc_renders_text() {
        let shortcut = Shortcut::logical(
            Key::Character('c'),
            Modifiers {
                shift: false,
                control: true,
                alt: false,
                super_key: false,
            },
        );
        assert_eq!(format_shortcut_pc(&shortcut), "Ctrl+C");
    }

    #[test]
    fn format_shortcut_named_key() {
        let shortcut = Shortcut::logical(
            Key::Named(NamedKey::Enter),
            Modifiers {
                shift: true,
                control: false,
                alt: false,
                super_key: true,
            },
        );
        assert_eq!(format_shortcut_macos(&shortcut), "\u{21E7}\u{2318}Return");
        assert_eq!(format_shortcut_pc(&shortcut), "Shift+Win+Return");
    }
}
