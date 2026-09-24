//! Widget descriptor for defining widget instances.
//!
//! A descriptor contains all the information needed to create and position
//! a widget on the grid: its unique ID, grid position, type, and configuration.
//!
//! # Example
//!
//! ```ignore
//! use kui_dashboard::{WidgetDescriptor, WidgetId, GridRect};
//!
//! let descriptor = WidgetDescriptor::new(
//!     WidgetId::next(),
//!     "chart",
//!     GridRect::new(0, 0, 8, 6),
//! ).with_config(serde_json::json!({
//!     "symbol": "BTC/USD",
//!     "timeframe": "1h",
//! }));
//! ```

use crate::cell::GridRect;

use super::WidgetId;

/// Describes a widget instance's placement and configuration.
///
/// This is a lightweight descriptor that can be stored in application state
/// and used to create widgets dynamically via the registry.
#[derive(Debug, Clone)]
pub struct WidgetDescriptor {
    /// Unique identifier for this widget instance.
    pub id: WidgetId,
    /// Position and size on the grid.
    pub rect: GridRect,
    /// Widget type (must match a registered factory).
    pub widget_type: &'static str,
    /// Optional widget-specific configuration.
    pub config: Option<serde_json::Value>,
    /// Display title for the widget (shown in title bar).
    pub title: Option<String>,
}

impl WidgetDescriptor {
    /// Create a new widget descriptor.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for this widget instance
    /// * `widget_type` - Type name matching a registered factory
    /// * `rect` - Grid position and size
    pub fn new(id: WidgetId, widget_type: &'static str, rect: GridRect) -> Self {
        Self {
            id,
            rect,
            widget_type,
            config: None,
            title: None,
        }
    }

    /// Create a descriptor with auto-generated ID.
    pub fn auto(widget_type: &'static str, rect: GridRect) -> Self {
        Self::new(WidgetId::next(), widget_type, rect)
    }

    /// Set the widget configuration.
    pub fn with_config(mut self, config: serde_json::Value) -> Self {
        self.config = Some(config);
        self
    }

    /// Set the display title.
    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = Some(title.into());
        self
    }

    /// Get the display title, falling back to widget type if not set.
    pub fn display_title(&self) -> &str {
        self.title.as_deref().unwrap_or(self.widget_type)
    }

    /// Move the widget to a new grid position.
    pub fn move_to(&mut self, col: u16, row: u16) {
        self.rect.col = col;
        self.rect.row = row;
    }

    /// Resize the widget.
    pub fn resize(&mut self, width: u16, height: u16) {
        self.rect.width = width;
        self.rect.height = height;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_descriptor_new() {
        let id = WidgetId::next();
        let rect = GridRect::new(2, 3, 4, 5);
        let desc = WidgetDescriptor::new(id, "test", rect);

        assert_eq!(desc.id, id);
        assert_eq!(desc.widget_type, "test");
        assert_eq!(desc.rect, rect);
        assert!(desc.config.is_none());
        assert!(desc.title.is_none());
    }

    #[test]
    fn test_descriptor_auto() {
        let desc1 = WidgetDescriptor::auto("test", GridRect::new(0, 0, 1, 1));
        let desc2 = WidgetDescriptor::auto("test", GridRect::new(0, 0, 1, 1));

        // Auto-generated IDs should be unique
        assert_ne!(desc1.id, desc2.id);
    }

    #[test]
    fn test_descriptor_with_config() {
        let desc = WidgetDescriptor::auto("chart", GridRect::new(0, 0, 8, 6)).with_config(
            serde_json::json!({
                "symbol": "BTC/USD",
                "timeframe": "1h",
            }),
        );

        assert!(desc.config.is_some());
        let config = desc.config.as_ref().unwrap();
        assert_eq!(config["symbol"], "BTC/USD");
        assert_eq!(config["timeframe"], "1h");
    }

    #[test]
    fn test_descriptor_with_title() {
        let desc =
            WidgetDescriptor::auto("chart", GridRect::new(0, 0, 8, 6)).with_title("BTC/USD Chart");

        assert_eq!(desc.title, Some("BTC/USD Chart".to_string()));
        assert_eq!(desc.display_title(), "BTC/USD Chart");
    }

    #[test]
    fn test_descriptor_display_title_fallback() {
        let desc = WidgetDescriptor::auto("chart", GridRect::new(0, 0, 8, 6));

        // Without explicit title, falls back to widget type
        assert_eq!(desc.display_title(), "chart");
    }

    #[test]
    fn test_descriptor_move_to() {
        let mut desc = WidgetDescriptor::auto("test", GridRect::new(0, 0, 4, 3));

        desc.move_to(5, 7);

        assert_eq!(desc.rect.col, 5);
        assert_eq!(desc.rect.row, 7);
        assert_eq!(desc.rect.width, 4); // Size unchanged
        assert_eq!(desc.rect.height, 3);
    }

    #[test]
    fn test_descriptor_resize() {
        let mut desc = WidgetDescriptor::auto("test", GridRect::new(2, 3, 4, 5));

        desc.resize(8, 6);

        assert_eq!(desc.rect.col, 2); // Position unchanged
        assert_eq!(desc.rect.row, 3);
        assert_eq!(desc.rect.width, 8);
        assert_eq!(desc.rect.height, 6);
    }
}
