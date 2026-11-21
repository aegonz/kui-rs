//! Cursor style definitions.
//!
//! This module defines the cursor styles that elements can request
//! and provides conversion to winit's cursor icons.
//!
//! # Usage
//!
//! Elements implement `cursor_style()` or `cursor_style_at()` to declare
//! what cursor should be displayed when hovered:
//!
//! ```ignore
//! impl Element for ButtonElement {
//!     fn cursor_style(&self) -> Option<CursorStyle> {
//!         Some(CursorStyle::Pointer)
//!     }
//! }
//! ```
//!
//! For position-dependent cursors (like resize handles):
//!
//! ```ignore
//! impl Element for ResizableElement {
//!     fn cursor_style_at(&self, local_pos: Point, bounds: Rect) -> Option<CursorStyle> {
//!         if self.is_near_right_edge(local_pos, bounds) {
//!             Some(CursorStyle::ResizeEast)
//!         } else {
//!             None
//!         }
//!     }
//! }
//! ```

use winit::window::CursorIcon;

/// Cursor styles that elements can request.
///
/// Elements return these from `cursor_style()` or `cursor_style_at()` to
/// indicate what cursor should be displayed when the mouse is over them.
///
/// # Priority
///
/// When resolving which cursor to display:
/// 1. Captured element's cursor (during drag operations)
/// 2. Hovered element's cursor (from leaf to root, first non-None wins)
/// 3. Default cursor
///
/// # Platform Support
///
/// All standard cursors are supported on macOS, Windows, and Linux.
/// Some cursors may fall back to similar alternatives on specific platforms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum CursorStyle {
    /// Default arrow cursor.
    #[default]
    Default,

    /// Pointer/hand for clickable elements (buttons, links).
    Pointer,

    /// Text cursor (I-beam) for text input areas.
    Text,

    /// Text cursor for vertical text.
    VerticalText,

    /// Crosshair for precision selection.
    Crosshair,

    /// Move cursor for draggable elements.
    Move,

    /// Not allowed / forbidden cursor.
    NotAllowed,

    /// Drag/drop target does not accept the dragged item.
    NoDrop,

    /// Wait/loading cursor (spinner or hourglass).
    Wait,

    /// Progress cursor (arrow with spinner).
    Progress,

    // ========================================================================
    // Resize cursors - edges
    // ========================================================================
    /// Resize north (top edge).
    ResizeNorth,

    /// Resize south (bottom edge).
    ResizeSouth,

    /// Resize east (right edge).
    ResizeEast,

    /// Resize west (left edge).
    ResizeWest,

    // ========================================================================
    // Resize cursors - corners
    // ========================================================================
    /// Resize north-east (top-right corner).
    ResizeNorthEast,

    /// Resize north-west (top-left corner).
    ResizeNorthWest,

    /// Resize south-east (bottom-right corner).
    ResizeSouthEast,

    /// Resize south-west (bottom-left corner).
    ResizeSouthWest,

    // ========================================================================
    // Resize cursors - bidirectional
    // ========================================================================
    /// Resize column (horizontal resize, typically for column borders).
    ResizeColumn,

    /// Resize row (vertical resize, typically for row borders).
    ResizeRow,

    /// Resize north-south (vertical bidirectional).
    ResizeNorthSouth,

    /// Resize east-west (horizontal bidirectional).
    ResizeEastWest,

    /// Resize north-east/south-west (diagonal bidirectional).
    ResizeNorthEastSouthWest,

    /// Resize north-west/south-east (diagonal bidirectional).
    ResizeNorthWestSouthEast,

    // ========================================================================
    // Grab cursors
    // ========================================================================
    /// Grab cursor (open hand) for draggable items before drag starts.
    Grab,

    /// Grabbing cursor (closed hand) during active drag.
    Grabbing,

    // ========================================================================
    // Other cursors
    // ========================================================================
    /// Zoom in cursor.
    ZoomIn,

    /// Zoom out cursor.
    ZoomOut,

    /// Cell cursor for spreadsheet-like selection.
    Cell,

    /// Scroll in any direction.
    AllScroll,

    /// Move or resize in any direction.
    AllResize,

    /// Copy cursor (arrow with plus sign).
    Copy,

    /// Alias cursor (arrow with shortcut/link indicator).
    Alias,

    /// Context menu cursor.
    ContextMenu,

    /// Help cursor (arrow with question mark).
    Help,
}

impl CursorStyle {
    /// Convert to winit's `CursorIcon`.
    ///
    /// The host calls this on the main thread to apply a cursor change to
    /// the OS window.
    #[inline]
    pub fn to_winit(self) -> CursorIcon {
        match self {
            Self::Default => CursorIcon::Default,
            Self::Pointer => CursorIcon::Pointer,
            Self::Text => CursorIcon::Text,
            Self::VerticalText => CursorIcon::VerticalText,
            Self::Crosshair => CursorIcon::Crosshair,
            Self::Move => CursorIcon::Move,
            Self::NotAllowed => CursorIcon::NotAllowed,
            Self::NoDrop => CursorIcon::NoDrop,
            Self::Wait => CursorIcon::Wait,
            Self::Progress => CursorIcon::Progress,
            Self::ResizeNorth => CursorIcon::NResize,
            Self::ResizeSouth => CursorIcon::SResize,
            Self::ResizeEast => CursorIcon::EResize,
            Self::ResizeWest => CursorIcon::WResize,
            Self::ResizeNorthEast => CursorIcon::NeResize,
            Self::ResizeNorthWest => CursorIcon::NwResize,
            Self::ResizeSouthEast => CursorIcon::SeResize,
            Self::ResizeSouthWest => CursorIcon::SwResize,
            Self::ResizeColumn => CursorIcon::ColResize,
            Self::ResizeRow => CursorIcon::RowResize,
            Self::ResizeNorthSouth => CursorIcon::NsResize,
            Self::ResizeEastWest => CursorIcon::EwResize,
            Self::ResizeNorthEastSouthWest => CursorIcon::NeswResize,
            Self::ResizeNorthWestSouthEast => CursorIcon::NwseResize,
            Self::Grab => CursorIcon::Grab,
            Self::Grabbing => CursorIcon::Grabbing,
            Self::ZoomIn => CursorIcon::ZoomIn,
            Self::ZoomOut => CursorIcon::ZoomOut,
            Self::Cell => CursorIcon::Cell,
            Self::AllScroll => CursorIcon::AllScroll,
            Self::AllResize => CursorIcon::AllResize,
            Self::Copy => CursorIcon::Copy,
            Self::Alias => CursorIcon::Alias,
            Self::ContextMenu => CursorIcon::ContextMenu,
            Self::Help => CursorIcon::Help,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extended_cursor_styles_map_to_winit_icons() {
        assert_eq!(
            CursorStyle::VerticalText.to_winit(),
            CursorIcon::VerticalText
        );
        assert_eq!(CursorStyle::NoDrop.to_winit(), CursorIcon::NoDrop);
        assert_eq!(CursorStyle::AllScroll.to_winit(), CursorIcon::AllScroll);
        assert_eq!(CursorStyle::AllResize.to_winit(), CursorIcon::AllResize);
        assert_eq!(
            CursorStyle::ResizeNorthEastSouthWest.to_winit(),
            CursorIcon::NeswResize
        );
        assert_eq!(
            CursorStyle::ResizeNorthWestSouthEast.to_winit(),
            CursorIcon::NwseResize
        );
    }
}
