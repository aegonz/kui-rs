//! Grid layout types for positioning widgets on a cell-based grid.
//!
//! This module provides types for grid-based layouts where widgets are positioned
//! using cell coordinates rather than pixel coordinates.
//!
//! # Example
//!
//! ```
//! use kui_dashboard::{GridRect, GridConfig};
//! use kui::layout::Size;
//!
//! // Create a 24x16 grid
//! let config = GridConfig::new(24, 16);
//!
//! // Position a widget at column 2, row 1, spanning 4x3 cells
//! let rect = GridRect::new(2, 1, 4, 3);
//!
//! // Convert to pixel coordinates
//! let available = Size::new(1200.0, 800.0);
//! let pixel_rect = config.to_pixel_rect(&rect, available);
//! ```

use kui::layout::{Rect, Size};

/// Position and size on a grid in cell coordinates.
///
/// Grid cells are 0-indexed from the top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GridRect {
    /// Column position (0-indexed from left)
    pub col: u16,
    /// Row position (0-indexed from top)
    pub row: u16,
    /// Width in grid cells
    pub width: u16,
    /// Height in grid cells
    pub height: u16,
}

impl GridRect {
    /// Create a new grid rectangle.
    #[inline]
    pub const fn new(col: u16, row: u16, width: u16, height: u16) -> Self {
        Self {
            col,
            row,
            width,
            height,
        }
    }

    /// Create a 1x1 cell at the given position.
    #[inline]
    pub const fn cell(col: u16, row: u16) -> Self {
        Self::new(col, row, 1, 1)
    }

    /// Get the rightmost column (exclusive).
    #[inline]
    pub const fn right(&self) -> u16 {
        self.col + self.width
    }

    /// Get the bottom row (exclusive).
    #[inline]
    pub const fn bottom(&self) -> u16 {
        self.row + self.height
    }

    /// Check if this rectangle contains a cell position.
    #[inline]
    pub const fn contains_cell(&self, col: u16, row: u16) -> bool {
        col >= self.col && col < self.right() && row >= self.row && row < self.bottom()
    }

    /// Check if two grid rectangles overlap.
    pub const fn intersects(&self, other: &GridRect) -> bool {
        !(self.right() <= other.col
            || other.right() <= self.col
            || self.bottom() <= other.row
            || other.bottom() <= self.row)
    }
}

impl Default for GridRect {
    fn default() -> Self {
        Self::new(0, 0, 1, 1)
    }
}

/// Configuration for a grid layout.
///
/// Defines the number of rows and columns, plus spacing between cells.
#[derive(Debug, Clone, Copy)]
pub struct GridConfig {
    /// Number of columns in the grid
    pub columns: u16,
    /// Number of rows in the grid
    pub rows: u16,
    /// Gap between cells in pixels
    pub gap: f32,
    /// Padding around the grid edges in pixels
    pub padding: f32,
}

impl GridConfig {
    /// Create a new grid configuration with default gap and padding.
    #[inline]
    pub const fn new(columns: u16, rows: u16) -> Self {
        Self {
            columns,
            rows,
            gap: 8.0,
            padding: 8.0,
        }
    }

    /// Set the gap between cells.
    #[inline]
    pub const fn with_gap(mut self, gap: f32) -> Self {
        self.gap = gap;
        self
    }

    /// Set the padding around the grid edges.
    #[inline]
    pub const fn with_padding(mut self, padding: f32) -> Self {
        self.padding = padding;
        self
    }

    /// Calculate the size of a single cell given the available space.
    pub fn cell_size(&self, available: Size) -> Size {
        let horizontal_gap_total = (self.columns.saturating_sub(1)) as f32 * self.gap;
        let vertical_gap_total = (self.rows.saturating_sub(1)) as f32 * self.gap;

        let available_width =
            (available.width - 2.0 * self.padding - horizontal_gap_total).max(0.0);
        let available_height =
            (available.height - 2.0 * self.padding - vertical_gap_total).max(0.0);

        Size::new(
            available_width / self.columns.max(1) as f32,
            available_height / self.rows.max(1) as f32,
        )
    }

    /// Convert a grid rectangle to pixel coordinates.
    ///
    /// The returned rectangle is in pixel coordinates relative to the grid's origin.
    pub fn to_pixel_rect(&self, grid_rect: &GridRect, available: Size) -> Rect {
        let cell = self.cell_size(available);

        let x = self.padding + grid_rect.col as f32 * (cell.width + self.gap);
        let y = self.padding + grid_rect.row as f32 * (cell.height + self.gap);

        // Width spans cells + gaps between them
        let width = grid_rect.width as f32 * cell.width
            + grid_rect.width.saturating_sub(1) as f32 * self.gap;
        let height = grid_rect.height as f32 * cell.height
            + grid_rect.height.saturating_sub(1) as f32 * self.gap;

        Rect::from_xywh(x, y, width, height)
    }

    /// Check if a grid rect fits within the grid bounds.
    #[inline]
    pub const fn is_within_bounds(&self, rect: &GridRect) -> bool {
        rect.col + rect.width <= self.columns && rect.row + rect.height <= self.rows
    }

    /// Check if a rectangle can be placed without overlapping existing rectangles.
    ///
    /// Returns `false` if the rect is out of bounds or overlaps any existing rect.
    pub fn can_place(&self, rect: &GridRect, existing: &[GridRect]) -> bool {
        // Check bounds
        if !self.is_within_bounds(rect) {
            return false;
        }

        // Check overlaps
        for other in existing {
            if rect.intersects(other) {
                return false;
            }
        }
        true
    }

    /// Find the first available position for a widget of the given size.
    ///
    /// Scans left-to-right, top-to-bottom for a valid placement.
    /// Returns `None` if no position can fit the widget.
    pub fn find_available_position(
        &self,
        size: (u16, u16),
        existing: &[GridRect],
    ) -> Option<GridRect> {
        let (width, height) = size;

        // Can't fit if larger than grid
        if width > self.columns || height > self.rows {
            return None;
        }

        for row in 0..=self.rows.saturating_sub(height) {
            for col in 0..=self.columns.saturating_sub(width) {
                let rect = GridRect::new(col, row, width, height);
                if self.can_place(&rect, existing) {
                    return Some(rect);
                }
            }
        }
        None
    }
}

impl Default for GridConfig {
    fn default() -> Self {
        Self::new(24, 16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_grid_rect_new() {
        let rect = GridRect::new(2, 3, 4, 5);
        assert_eq!(rect.col, 2);
        assert_eq!(rect.row, 3);
        assert_eq!(rect.width, 4);
        assert_eq!(rect.height, 5);
    }

    #[test]
    fn test_grid_rect_cell() {
        let rect = GridRect::cell(5, 7);
        assert_eq!(rect.col, 5);
        assert_eq!(rect.row, 7);
        assert_eq!(rect.width, 1);
        assert_eq!(rect.height, 1);
    }

    #[test]
    fn test_grid_rect_right_bottom() {
        let rect = GridRect::new(2, 3, 4, 5);
        assert_eq!(rect.right(), 6);
        assert_eq!(rect.bottom(), 8);
    }

    #[test]
    fn test_grid_rect_contains_cell() {
        let rect = GridRect::new(2, 3, 4, 5);

        // Inside
        assert!(rect.contains_cell(2, 3)); // top-left
        assert!(rect.contains_cell(5, 7)); // bottom-right (inclusive)
        assert!(rect.contains_cell(4, 5)); // middle

        // Outside
        assert!(!rect.contains_cell(1, 3)); // left of
        assert!(!rect.contains_cell(6, 3)); // right of
        assert!(!rect.contains_cell(2, 2)); // above
        assert!(!rect.contains_cell(2, 8)); // below
    }

    #[test]
    fn test_grid_rect_intersects() {
        let a = GridRect::new(2, 2, 4, 4);

        // Overlapping
        assert!(a.intersects(&GridRect::new(4, 4, 4, 4))); // corner overlap
        assert!(a.intersects(&GridRect::new(3, 3, 2, 2))); // contained
        assert!(a.intersects(&GridRect::new(0, 0, 10, 10))); // container

        // Non-overlapping
        assert!(!a.intersects(&GridRect::new(6, 2, 2, 2))); // right of
        assert!(!a.intersects(&GridRect::new(0, 2, 2, 2))); // left of
        assert!(!a.intersects(&GridRect::new(2, 0, 2, 2))); // above
        assert!(!a.intersects(&GridRect::new(2, 6, 2, 2))); // below

        // Adjacent (not overlapping)
        assert!(!a.intersects(&GridRect::new(6, 2, 2, 4))); // touching right edge
        assert!(!a.intersects(&GridRect::new(2, 6, 4, 2))); // touching bottom edge
    }

    #[test]
    fn test_grid_config_new() {
        let config = GridConfig::new(24, 16);
        assert_eq!(config.columns, 24);
        assert_eq!(config.rows, 16);
        assert_eq!(config.gap, 8.0);
        assert_eq!(config.padding, 8.0);
    }

    #[test]
    fn test_grid_config_with_gap_padding() {
        let config = GridConfig::new(24, 16).with_gap(4.0).with_padding(12.0);
        assert_eq!(config.gap, 4.0);
        assert_eq!(config.padding, 12.0);
    }

    #[test]
    fn test_grid_config_cell_size() {
        // 24 columns, 16 rows, 8px gap, 8px padding
        // Available: 1000 x 600
        // Horizontal: 1000 - 16 (padding) - 23*8 (gaps) = 1000 - 16 - 184 = 800
        // Cell width: 800 / 24 = 33.33...
        // Vertical: 600 - 16 (padding) - 15*8 (gaps) = 600 - 16 - 120 = 464
        // Cell height: 464 / 16 = 29

        let config = GridConfig::new(24, 16);
        let available = Size::new(1000.0, 600.0);
        let cell = config.cell_size(available);

        assert!((cell.width - 33.333).abs() < 0.01);
        assert_eq!(cell.height, 29.0);
    }

    #[test]
    fn test_grid_config_to_pixel_rect() {
        let config = GridConfig::new(10, 10).with_gap(10.0).with_padding(10.0);
        // Available: 300 x 300
        // Horizontal: 300 - 20 (padding) - 9*10 (gaps) = 300 - 20 - 90 = 190
        // Cell width: 190 / 10 = 19
        // Same for vertical

        let available = Size::new(300.0, 300.0);
        let cell = config.cell_size(available);
        assert_eq!(cell.width, 19.0);
        assert_eq!(cell.height, 19.0);

        // Widget at (1, 1) with size (2, 2)
        // x = 10 (padding) + 1 * (19 + 10) = 10 + 29 = 39
        // y = 10 (padding) + 1 * (19 + 10) = 10 + 29 = 39
        // width = 2 * 19 + 1 * 10 = 38 + 10 = 48
        // height = 2 * 19 + 1 * 10 = 38 + 10 = 48

        let rect = GridRect::new(1, 1, 2, 2);
        let pixel = config.to_pixel_rect(&rect, available);

        assert_eq!(pixel.origin.x, 39.0);
        assert_eq!(pixel.origin.y, 39.0);
        assert_eq!(pixel.width(), 48.0);
        assert_eq!(pixel.height(), 48.0);
    }

    #[test]
    fn test_grid_config_is_within_bounds() {
        let config = GridConfig::new(24, 16);

        assert!(config.is_within_bounds(&GridRect::new(0, 0, 1, 1)));
        assert!(config.is_within_bounds(&GridRect::new(0, 0, 24, 16)));
        assert!(config.is_within_bounds(&GridRect::new(20, 12, 4, 4)));

        assert!(!config.is_within_bounds(&GridRect::new(0, 0, 25, 16))); // too wide
        assert!(!config.is_within_bounds(&GridRect::new(0, 0, 24, 17))); // too tall
        assert!(!config.is_within_bounds(&GridRect::new(21, 0, 4, 1))); // extends past right
        assert!(!config.is_within_bounds(&GridRect::new(0, 13, 1, 4))); // extends past bottom
    }

    #[test]
    fn test_grid_config_can_place() {
        let config = GridConfig::new(10, 10);
        let existing = vec![GridRect::new(2, 2, 3, 3), GridRect::new(7, 0, 2, 2)];

        // Valid placements
        assert!(config.can_place(&GridRect::new(0, 0, 2, 2), &existing));
        assert!(config.can_place(&GridRect::new(5, 2, 2, 3), &existing));
        assert!(config.can_place(&GridRect::new(0, 5, 10, 5), &existing));

        // Invalid: overlaps existing
        assert!(!config.can_place(&GridRect::new(1, 1, 3, 3), &existing)); // overlaps first
        assert!(!config.can_place(&GridRect::new(6, 0, 2, 2), &existing)); // overlaps second

        // Invalid: out of bounds
        assert!(!config.can_place(&GridRect::new(9, 0, 2, 1), &existing));
    }

    #[test]
    fn test_grid_config_find_available_position() {
        let config = GridConfig::new(10, 10);

        // Empty grid
        let pos = config.find_available_position((3, 3), &[]);
        assert_eq!(pos, Some(GridRect::new(0, 0, 3, 3)));

        // With existing widgets
        let existing = vec![GridRect::new(0, 0, 5, 5)];
        let pos = config.find_available_position((3, 3), &existing);
        assert_eq!(pos, Some(GridRect::new(5, 0, 3, 3))); // First available is right of existing

        // No space available
        let existing = vec![GridRect::new(0, 0, 10, 10)];
        let pos = config.find_available_position((1, 1), &existing);
        assert_eq!(pos, None);

        // Widget too large
        let pos = config.find_available_position((11, 11), &[]);
        assert_eq!(pos, None);
    }

    #[test]
    fn test_grid_config_cell_size_edge_cases() {
        // Zero size available
        let config = GridConfig::new(24, 16);
        let cell = config.cell_size(Size::ZERO);
        assert_eq!(cell.width, 0.0);
        assert_eq!(cell.height, 0.0);

        // Very small available (less than padding)
        let cell = config.cell_size(Size::new(10.0, 10.0));
        assert_eq!(cell.width, 0.0);
        assert_eq!(cell.height, 0.0);

        // Single cell grid
        let config = GridConfig::new(1, 1).with_gap(0.0).with_padding(0.0);
        let cell = config.cell_size(Size::new(100.0, 100.0));
        assert_eq!(cell.width, 100.0);
        assert_eq!(cell.height, 100.0);
    }
}
