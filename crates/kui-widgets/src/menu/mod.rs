//! Menus (design 1.4 §5): a list of rows in a pop-up, picked by pointer or
//! keys.
//!
//! [`MenuItems`] is the list, plain data made once and shared; which rows
//! can be picked now and which carry a check travel beside it as two
//! [`RowMask`]s. [`MenuList`] shows one in a menu pop-up's content, three
//! nodes in a [`crate::Scroll`]:
//!
//! - the rows' node draws every label and separator once, and is the one
//!   node with input and focus;
//! - the highlight, under it, draws one `MENU_ITEM` face that a row write
//!   moves;
//! - the scroll is the existing one, its bar on and its keys off (the
//!   list's keys move the highlight).
//!
//! **The highlight follows what is visible.** The list stores who is in
//! charge ([`InCharge`]): the pointer with its place in the scroll's port,
//! or the keys with a row. The highlighted row is one function of that and
//! the offset the port draws, called by the highlight's Props and by Enter
//! and a release, so a wheel under a resting pointer moves the highlight
//! to the row now under it and Enter picks the row the user sees. A
//! pointer step that stays in its row marks nothing; one that changes row
//! costs the highlight's Props and one row write.
//!
//! Row heights are constants ([`ITEM_HEIGHT`], [`SEPARATOR_HEIGHT`],
//! [`HEADING_HEIGHT`]), so row to position is a running sum made once per
//! list, which starts and ends with [`END_PADDING`].

// The timing check's `widgets/menu_hover_*` frames (kui-render-bench). Not
// API.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub mod ab;
mod button;
mod highlight;
mod items;
mod layout;
mod list;
mod mask;
mod rows;
mod shortcut;
#[cfg(test)]
mod tests;
mod typeahead;

pub use button::{MenuButton, MenuButtonState};
pub use items::{MenuItem, MenuItems, RowKind};
pub use layout::{END_PADDING, HEADING_HEIGHT, ITEM_HEIGHT, SEPARATOR_HEIGHT, row_height};
pub use list::{InCharge, MenuList, MenuState};
pub use mask::RowMask;
pub use shortcut::{KeyRules, ShortcutText, shortcut_text};
pub use typeahead::TYPE_AHEAD_GAP;

/// The most rows a menu holds: past it a debug build stops and a release
/// build leaves the rest out, counted ([`MenuItems::cut`]).
pub const MAX_ROWS: usize = 256;

/// The space between the panel's side edges and the highlight, in points.
pub const INSET: f32 = 5.0;

/// The column a check sits in, before the labels, in points: a menu's text
/// starts [`INSET`] plus this from the panel's left edge.
pub const CHECK_COLUMN: f32 = 16.0;

/// The space after the widest label, or the shortcuts' column, before the
/// highlight's right edge, in points.
pub const TRAIL: f32 = 12.0;

/// The least space between the widest label and the shortcuts' column, in
/// points: a list with a shortcut is this and the widest shortcut wider.
pub const SHORTCUT_GAP: f32 = 24.0;
