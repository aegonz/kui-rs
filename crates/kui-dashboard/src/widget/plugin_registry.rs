//! Widget registry for dynamic widget creation.
//!
//! The registry pattern allows widgets to be registered by type name and
//! created dynamically at runtime. This enables flexible layouts where
//! widget types are determined by configuration rather than compile-time types.
//!
//! # Example
//!
//! ```ignore
//! use kui_dashboard::{WidgetRegistry, WidgetFactory, WidgetId};
//!
//! struct ClockFactory;
//!
//! impl WidgetFactory for ClockFactory {
//!     fn type_name(&self) -> &'static str { "clock" }
//!     fn display_name(&self) -> &str { "Clock" }
//!     fn default_size(&self) -> (u16, u16) { (4, 3) }
//!     fn create(&self, id: WidgetId, config: Option<&serde_json::Value>) -> Box<dyn AnyView> {
//!         Box::new(ClockWidget::new())
//!     }
//! }
//!
//! let mut registry = WidgetRegistry::new();
//! registry.register(ClockFactory);
//!
//! // Later, create widgets dynamically
//! if let Some(view) = registry.create("clock", WidgetId::next(), None) {
//!     // Use the view
//! }
//! ```

use std::collections::HashMap;
use std::sync::Arc;

use kui::component::AnyView;

use super::WidgetId;

/// Factory trait for creating widget views.
///
/// Implement this trait for each widget type you want to register.
/// The factory provides metadata about the widget and creates instances.
pub trait WidgetFactory: Send + Sync + 'static {
    /// Unique type identifier (e.g., "clock", "chart").
    ///
    /// This is used as the key for registry lookup.
    fn type_name(&self) -> &'static str;

    /// Human-readable name for UI display.
    fn display_name(&self) -> &str;

    /// Default size in grid cells (width, height).
    fn default_size(&self) -> (u16, u16);

    /// Minimum allowed size in grid cells.
    fn min_size(&self) -> (u16, u16) {
        (1, 1)
    }

    /// Maximum allowed size in grid cells.
    fn max_size(&self) -> (u16, u16) {
        (24, 16)
    }

    /// Create a widget view instance.
    ///
    /// # Arguments
    ///
    /// * `id` - Unique identifier for this widget instance
    /// * `config` - Optional JSON configuration specific to this widget
    ///
    /// # Returns
    ///
    /// A boxed view that renders the widget content.
    fn create(&self, id: WidgetId, config: Option<&serde_json::Value>) -> Box<dyn AnyView>;
}

/// Information about a registered widget type.
#[derive(Debug, Clone)]
pub struct WidgetInfo {
    /// Unique type identifier.
    pub type_name: &'static str,
    /// Human-readable name.
    pub display_name: String,
    /// Default size in grid cells (width, height).
    pub default_size: (u16, u16),
    /// Minimum size in grid cells (width, height).
    pub min_size: (u16, u16),
    /// Maximum size in grid cells (width, height).
    pub max_size: (u16, u16),
}

/// Registry of available widget types.
///
/// The registry stores widget factories keyed by type name and provides
/// methods to create widget instances dynamically.
pub struct WidgetRegistry {
    factories: HashMap<&'static str, Arc<dyn WidgetFactory>>,
}

impl WidgetRegistry {
    /// Create a new empty registry.
    pub fn new() -> Self {
        Self {
            factories: HashMap::new(),
        }
    }

    /// Register a widget factory.
    ///
    /// If a factory with the same type name already exists, it will be replaced.
    pub fn register<F: WidgetFactory>(&mut self, factory: F) {
        self.factories
            .insert(factory.type_name(), Arc::new(factory));
    }

    /// Get a factory by type name.
    pub fn get(&self, type_name: &str) -> Option<&dyn WidgetFactory> {
        self.factories.get(type_name).map(|f| f.as_ref())
    }

    /// Check if a widget type is registered.
    pub fn contains(&self, type_name: &str) -> bool {
        self.factories.contains_key(type_name)
    }

    /// Create a widget view by type name.
    ///
    /// Returns `None` if the type is not registered.
    pub fn create(
        &self,
        type_name: &str,
        id: WidgetId,
        config: Option<&serde_json::Value>,
    ) -> Option<Box<dyn AnyView>> {
        self.factories.get(type_name).map(|f| f.create(id, config))
    }

    /// List all registered widget types.
    pub fn available(&self) -> Vec<WidgetInfo> {
        self.factories
            .values()
            .map(|f| WidgetInfo {
                type_name: f.type_name(),
                display_name: f.display_name().to_string(),
                default_size: f.default_size(),
                min_size: f.min_size(),
                max_size: f.max_size(),
            })
            .collect()
    }

    /// Get the number of registered widget types.
    pub fn len(&self) -> usize {
        self.factories.len()
    }

    /// Check if the registry is empty.
    pub fn is_empty(&self) -> bool {
        self.factories.is_empty()
    }
}

impl Default for WidgetRegistry {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kui::component::Empty;

    struct TestFactory {
        type_name: &'static str,
        display_name: &'static str,
        default_size: (u16, u16),
    }

    impl WidgetFactory for TestFactory {
        fn type_name(&self) -> &'static str {
            self.type_name
        }

        fn display_name(&self) -> &str {
            self.display_name
        }

        fn default_size(&self) -> (u16, u16) {
            self.default_size
        }

        fn create(&self, _id: WidgetId, _config: Option<&serde_json::Value>) -> Box<dyn AnyView> {
            Box::new(Empty)
        }
    }

    #[test]
    fn test_registry_new() {
        let registry = WidgetRegistry::new();
        assert!(registry.is_empty());
        assert_eq!(registry.len(), 0);
    }

    #[test]
    fn test_registry_register() {
        let mut registry = WidgetRegistry::new();

        registry.register(TestFactory {
            type_name: "test",
            display_name: "Test Widget",
            default_size: (4, 3),
        });

        assert!(!registry.is_empty());
        assert_eq!(registry.len(), 1);
        assert!(registry.contains("test"));
    }

    #[test]
    fn test_registry_get() {
        let mut registry = WidgetRegistry::new();

        registry.register(TestFactory {
            type_name: "test",
            display_name: "Test Widget",
            default_size: (4, 3),
        });

        let factory = registry.get("test").unwrap();
        assert_eq!(factory.type_name(), "test");
        assert_eq!(factory.display_name(), "Test Widget");
        assert_eq!(factory.default_size(), (4, 3));

        assert!(registry.get("nonexistent").is_none());
    }

    #[test]
    fn test_registry_create() {
        let mut registry = WidgetRegistry::new();

        registry.register(TestFactory {
            type_name: "test",
            display_name: "Test Widget",
            default_size: (4, 3),
        });

        let id = WidgetId::next();
        let view = registry.create("test", id, None);
        assert!(view.is_some());

        let view = registry.create("nonexistent", id, None);
        assert!(view.is_none());
    }

    #[test]
    fn test_registry_available() {
        let mut registry = WidgetRegistry::new();

        registry.register(TestFactory {
            type_name: "clock",
            display_name: "Clock",
            default_size: (4, 3),
        });

        registry.register(TestFactory {
            type_name: "chart",
            display_name: "Chart",
            default_size: (8, 6),
        });

        let available = registry.available();
        assert_eq!(available.len(), 2);

        let names: Vec<_> = available.iter().map(|i| i.type_name).collect();
        assert!(names.contains(&"clock"));
        assert!(names.contains(&"chart"));
    }

    #[test]
    fn test_factory_default_constraints() {
        let factory = TestFactory {
            type_name: "test",
            display_name: "Test",
            default_size: (4, 3),
        };

        assert_eq!(factory.min_size(), (1, 1));
        assert_eq!(factory.max_size(), (24, 16));
    }

    #[test]
    fn test_registry_replace() {
        let mut registry = WidgetRegistry::new();

        registry.register(TestFactory {
            type_name: "test",
            display_name: "Original",
            default_size: (4, 3),
        });

        assert_eq!(registry.get("test").unwrap().display_name(), "Original");

        registry.register(TestFactory {
            type_name: "test",
            display_name: "Replaced",
            default_size: (6, 4),
        });

        assert_eq!(registry.len(), 1);
        assert_eq!(registry.get("test").unwrap().display_name(), "Replaced");
    }
}
