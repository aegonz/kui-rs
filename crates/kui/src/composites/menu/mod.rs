//! Menu components for context menus and dropdowns.
//!
//! This module provides:
//! - [`MenuItem`] - Data model for menu items
//! - [`MenuView`] - Interactive menu panel component
//! - [`MenuStyle`] - Configurable styling
//!
//! # Example
//!
//! ```ignore
//! use kui::composites::menu::{MenuView, MenuItem};
//!
//! MenuView::new(vec![
//!     MenuItem::new("copy", "Copy"),
//!     MenuItem::separator(),
//!     MenuItem::new("delete", "Delete").danger(),
//! ])
//! .on_select(|id| println!("Selected: {id}"))
//! ```

mod edit_menu;
mod types;
mod view;

pub use edit_menu::{command_for_edit_menu_id, edit_menu_items};
pub use types::{
    MenuColors, MenuIcon, MenuItem, MenuItemKind, MenuItemStyle, MenuSizing, MenuStyle, MenuWidth,
    format_shortcut,
};
pub use view::{MenuView, MenuViewElement};
