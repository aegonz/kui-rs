//! Dashboard widget runtime: identifiers, descriptors, and registry.

pub mod descriptor;
pub mod id;
pub mod plugin_registry;

pub use descriptor::WidgetDescriptor;
pub use id::WidgetId;
pub use plugin_registry::{WidgetFactory, WidgetInfo, WidgetRegistry};
