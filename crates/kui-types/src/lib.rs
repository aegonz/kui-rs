//! KUI's plain value types, shared by the core, the records, the renderer
//! and its pixel oracle, the text engine, the host and the app.
//!
//! The crate holds geometry (`Point`, `Size`, `Rect`, insets, radii and
//! alignment) and `Color` with its colour-space arithmetic, all values
//! with no behaviour beyond their own arithmetic, plus `FramePath`, the
//! thread mark that says which half of a frame the calling thread runs and
//! that the cold-path counters read, the subpixel rule a glyph's raster
//! key and its draw share ([`subpixel_split`]), text editing's
//! vocabulary: an editing key's command and the UTF-16 ranges the host's
//! text system counts in, the keys with a name ([`NamedKey`]), which key
//! events and shortcuts share, and the menu bar's: the commands a menu
//! sends and the bar an app declares ([`Menu`], [`check_bar`]), the fixed
//! words such constants hold ([`Phrase`]) and KUI's own words
//! (`own_words`, hidden from the docs), the catalogs that namespace node
//! kinds ([`catalog`]), the remembered values a window keeps across runs
//! ([`Remembered`]), icon sets, the fonts of icons named by index
//! ([`icon`]), and the retained scroll layer's ring
//! ([`SCROLL_LAYER_RING_PT`]). It also holds `wake_defer`, the UI thread's
//! held task wakes (the host's loop and kui-tokio only; hidden from the
//! docs). Layout policy is the core's (`kui-core`), not this crate's. It
//! never depends on another KUI crate, winit or wgpu; kui-core's
//! `tests/dependency_gate.rs` checks that and holds its direct
//! dependencies to a reviewed list.

pub mod catalog;
mod color;
pub mod files;
mod frame_path;
mod geometry;
pub mod host;
pub mod icon;
mod ime;
mod key;
mod menu;
#[doc(hidden)]
pub mod own_words;
mod phrase;
mod remember;
pub mod sound;
mod srgb8;
mod subpixel;
mod text_edit;
#[doc(hidden)]
pub mod wake_defer;

pub use color::{Color, linear_to_srgb_u8, srgb_to_linear};
pub use frame_path::{FramePath, FramePathScope};
pub use geometry::{Align, Align2, CornerRadii, EdgeInsets, Point, Rect, Size};
pub use ime::{
    ImeEdit, ImeMode, ImePrediction, ImeReplace, ImeSnapshot, ImeSnapshotLocal, TextEntry,
};
pub use key::{KeyCode, NamedKey};
pub use menu::{
    CheckedBar, Command, CommandId, CommandIndex, Item, Menu, MenuError, MenuRule, MenuText,
    Modifiers, PASTE_CEILING, RESERVED_CHORDS, STANDARD_BAR, Shortcut, ShortcutKey, assert_bar,
    check_bar,
};
pub use phrase::{Phrase, plain};
pub use remember::{RememberKey, Remembered, Slot};
pub use sound::{Clip, Sound, SoundBank, Source};
pub use srgb8::srgb8_to_linear;
pub use subpixel::{SUBPIXEL_BINS, subpixel_split};
pub use text_edit::{EditDirection, EditUnit, MarkedClause, TextCommand, Utf16Range};

/// How far past each edge of its viewport, in points, the retained scroll
/// layer keeps content drawn.
///
/// A scroll can show any of that ring before the next frame builds, so a
/// list keeps its rows realized at least this far past the viewport. It is
/// 0 while the renderer keeps no such layer; the change that adds one
/// raises it.
pub const SCROLL_LAYER_RING_PT: f32 = 0.0;
