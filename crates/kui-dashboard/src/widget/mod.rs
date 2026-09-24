//! Dashboard widget runtime: identifiers, descriptors, registry, and message bus.

pub mod descriptor;
pub mod id;
pub mod message;
pub mod plugin_registry;

pub use descriptor::WidgetDescriptor;
pub use id::WidgetId;
pub use message::{BoxedMessage, MessageBus};
pub use plugin_registry::{WidgetFactory, WidgetInfo, WidgetRegistry};
