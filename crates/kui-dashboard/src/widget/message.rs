//! Type-erased message bus for widget communication.
//!
//! The message bus routes messages between widgets using [`TypeId`] for
//! subscription matching. kui core knows nothing about message content -
//! it only sees opaque `Box<dyn Any>` values and routes by type.
//!
//! # How It Works
//!
//! 1. Widgets declare subscriptions as `Vec<TypeId>`
//! 2. When a message is published, the bus looks up its `TypeId`
//! 3. All widgets subscribed to that `TypeId` receive the message
//! 4. Widgets downcast the `&dyn Any` to their expected type
//!
//! ```text
//! publish(MyMessage { data: 42 })
//!         │
//!         ▼
//! ┌───────────────────────────────┐
//! │ MessageBus                    │
//! │                               │
//! │ TypeId::of::<MyMessage>()     │
//! │         │                     │
//! │         ▼                     │
//! │ subscribers[TypeId] = [W1,W3] │
//! └───────────────────────────────┘
//!         │
//!    ┌────┴────┐
//!    ▼         ▼
//!   W1        W3  (receive &dyn Any, downcast to MyMessage)
//! ```

use rustc_hash::FxHashMap;
use std::any::{Any, TypeId};

use super::WidgetId;

/// A type-erased message that can be sent through the bus.
///
/// This is just a boxed `Any` - the bus doesn't know or care what's inside.
/// Widgets publish concrete types, and the bus wraps them.
pub type BoxedMessage = Box<dyn Any + Send + Sync>;

/// Type-erased message bus for inter-widget communication.
///
/// The `MessageBus` routes messages between widgets based solely on [`TypeId`].
/// It has no knowledge of what messages mean or contain - it's purely a
/// routing mechanism.
///
/// # Domain Agnostic
///
/// kui core defines no message types. All message types are defined by
/// widget plugins. The bus only sees:
///
/// - `TypeId` - for routing decisions
/// - `Box<dyn Any>` - opaque message payload
///
/// # Thread Safety
///
/// The message bus is designed to be used from a single thread (the async
/// runtime's control task). Messages are collected during widget updates
/// and dispatched afterward.
///
/// # Example
///
/// ```ignore
/// let mut bus = MessageBus::new();
///
/// // Widget subscribes to a type (kui doesn't know what MyMessage is)
/// bus.subscribe(widget_id, TypeId::of::<MyMessage>());
///
/// // Later, another widget publishes
/// bus.publish(Box::new(MyMessage { value: 42 }));
///
/// // Drain pending messages for delivery
/// for (type_id, message) in bus.drain() {
///     // Deliver to subscribers...
/// }
/// ```
pub struct MessageBus {
    /// Maps TypeId -> list of subscribed widget IDs.
    ///
    /// When a message of type T is published, all widgets in
    /// `subscribers[TypeId::of::<T>()]` will receive it.
    subscribers: FxHashMap<TypeId, Vec<WidgetId>>,

    /// Pending messages waiting to be delivered.
    ///
    /// Messages are queued during widget updates and delivered
    /// in a batch afterward to avoid reentrancy issues.
    pending: Vec<(TypeId, BoxedMessage)>,
}

impl MessageBus {
    /// Creates a new empty message bus.
    pub fn new() -> Self {
        Self {
            subscribers: FxHashMap::default(),
            pending: Vec::new(),
        }
    }

    /// Registers a widget's interest in a message type.
    ///
    /// After subscribing, the widget will receive all messages of the
    /// specified type via its `on_message` method.
    ///
    /// # Arguments
    ///
    /// * `widget_id` - The widget that wants to receive messages
    /// * `type_id` - The [`TypeId`] of the message type to subscribe to
    ///
    /// # Example
    ///
    /// ```ignore
    /// // Widget declares its subscriptions
    /// fn subscriptions(&self) -> Vec<TypeId> {
    ///     vec![TypeId::of::<PriceUpdate>()]
    /// }
    ///
    /// // Framework calls subscribe for each
    /// for type_id in widget.subscriptions() {
    ///     bus.subscribe(widget_id, type_id);
    /// }
    /// ```
    pub fn subscribe(&mut self, widget_id: WidgetId, type_id: TypeId) {
        self.subscribers.entry(type_id).or_default().push(widget_id);
    }

    /// Removes all subscriptions for a widget.
    ///
    /// Called when a widget is destroyed to clean up.
    ///
    /// # Arguments
    ///
    /// * `widget_id` - The widget to unsubscribe
    pub fn unsubscribe_all(&mut self, widget_id: WidgetId) {
        for subscribers in self.subscribers.values_mut() {
            subscribers.retain(|&id| id != widget_id);
        }
    }

    /// Queues a message for delivery.
    ///
    /// The message is added to the pending queue and will be delivered
    /// when [`drain`](Self::drain) is called. This deferred delivery
    /// prevents reentrancy issues during widget updates.
    ///
    /// # Arguments
    ///
    /// * `message` - The boxed message to publish
    ///
    /// # Type Extraction
    ///
    /// The `TypeId` is extracted from the message using `Any::type_id()`.
    /// This is how the bus knows which subscribers should receive it.
    pub fn publish(&mut self, message: BoxedMessage) {
        let type_id = (*message).type_id();
        self.pending.push((type_id, message));
    }

    /// Queues a typed message for delivery.
    ///
    /// Convenience method that boxes the message automatically.
    ///
    /// # Type Parameters
    ///
    /// * `M` - Any type that is `Send + Sync + 'static`
    ///
    /// # Example
    ///
    /// ```ignore
    /// bus.publish_typed(MyMessage { value: 42 });
    /// ```
    pub fn publish_typed<M: Any + Send + Sync>(&mut self, message: M) {
        self.publish(Box::new(message));
    }

    /// Returns the widget IDs subscribed to a message type.
    ///
    /// Used during message delivery to find recipients.
    ///
    /// # Arguments
    ///
    /// * `type_id` - The message type to look up
    ///
    /// # Returns
    ///
    /// Slice of subscribed widget IDs, or empty slice if none.
    pub fn subscribers_for(&self, type_id: TypeId) -> &[WidgetId] {
        self.subscribers.get(&type_id).map_or(&[], |v| v.as_slice())
    }

    /// Drains all pending messages for delivery.
    ///
    /// Returns an iterator over `(TypeId, BoxedMessage)` pairs. After
    /// draining, the pending queue is empty.
    ///
    /// # Message Delivery Pattern
    ///
    /// ```ignore
    /// // After all widget updates complete
    /// for (type_id, message) in bus.drain() {
    ///     for &widget_id in bus.subscribers_for(type_id) {
    ///         if let Some(widget) = widgets.get_mut(widget_id) {
    ///             widget.on_message(message.as_ref(), ctx);
    ///         }
    ///     }
    /// }
    /// ```
    pub fn drain(&mut self) -> impl Iterator<Item = (TypeId, BoxedMessage)> + '_ {
        self.pending.drain(..)
    }

    /// Returns the number of pending messages.
    pub fn pending_count(&self) -> usize {
        self.pending.len()
    }

    /// Returns true if there are no pending messages.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Returns the number of unique message types with subscribers.
    pub fn subscription_count(&self) -> usize {
        self.subscribers.len()
    }
}

impl Default for MessageBus {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Test message types - these would normally be in widget plugins
    #[derive(Clone, Debug, PartialEq)]
    struct TestMessageA {
        value: i32,
    }

    #[derive(Clone, Debug, PartialEq)]
    struct TestMessageB {
        text: String,
    }

    #[test]
    fn new_bus_is_empty() {
        let bus = MessageBus::new();
        assert!(bus.is_empty());
        assert_eq!(bus.pending_count(), 0);
        assert_eq!(bus.subscription_count(), 0);
    }

    #[test]
    fn subscribe_adds_to_subscribers() {
        let mut bus = MessageBus::new();
        let widget_id = WidgetId::next();
        let type_id = TypeId::of::<TestMessageA>();

        bus.subscribe(widget_id, type_id);

        let subscribers = bus.subscribers_for(type_id);
        assert_eq!(subscribers.len(), 1);
        assert_eq!(subscribers[0], widget_id);
    }

    #[test]
    fn multiple_subscribers_for_same_type() {
        let mut bus = MessageBus::new();
        let widget1 = WidgetId::next();
        let widget2 = WidgetId::next();
        let widget3 = WidgetId::next();
        let type_id = TypeId::of::<TestMessageA>();

        bus.subscribe(widget1, type_id);
        bus.subscribe(widget2, type_id);
        bus.subscribe(widget3, type_id);

        let subscribers = bus.subscribers_for(type_id);
        assert_eq!(subscribers.len(), 3);
    }

    #[test]
    fn subscribers_for_unknown_type_returns_empty() {
        let bus = MessageBus::new();
        let type_id = TypeId::of::<TestMessageA>();

        let subscribers = bus.subscribers_for(type_id);
        assert!(subscribers.is_empty());
    }

    #[test]
    fn publish_adds_to_pending() {
        let mut bus = MessageBus::new();

        bus.publish_typed(TestMessageA { value: 42 });

        assert_eq!(bus.pending_count(), 1);
        assert!(!bus.is_empty());
    }

    #[test]
    fn publish_multiple_messages() {
        let mut bus = MessageBus::new();

        bus.publish_typed(TestMessageA { value: 1 });
        bus.publish_typed(TestMessageB {
            text: "hello".into(),
        });
        bus.publish_typed(TestMessageA { value: 2 });

        assert_eq!(bus.pending_count(), 3);
    }

    #[test]
    fn drain_returns_all_pending_messages() {
        let mut bus = MessageBus::new();

        bus.publish_typed(TestMessageA { value: 42 });
        bus.publish_typed(TestMessageB {
            text: "test".into(),
        });

        let messages: Vec<_> = bus.drain().collect();
        assert_eq!(messages.len(), 2);

        // After drain, bus is empty
        assert!(bus.is_empty());
        assert_eq!(bus.pending_count(), 0);
    }

    #[test]
    fn drain_messages_have_correct_type_id() {
        let mut bus = MessageBus::new();

        bus.publish_typed(TestMessageA { value: 42 });

        let messages: Vec<_> = bus.drain().collect();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].0, TypeId::of::<TestMessageA>());
    }

    #[test]
    fn drain_messages_can_be_downcast() {
        let mut bus = MessageBus::new();

        bus.publish_typed(TestMessageA { value: 42 });

        let messages: Vec<_> = bus.drain().collect();
        let (_, boxed) = &messages[0];

        let downcasted = boxed.downcast_ref::<TestMessageA>();
        assert!(downcasted.is_some());
        assert_eq!(downcasted.unwrap().value, 42);
    }

    #[test]
    fn unsubscribe_all_removes_widget() {
        let mut bus = MessageBus::new();
        let widget1 = WidgetId::next();
        let widget2 = WidgetId::next();
        let type_a = TypeId::of::<TestMessageA>();
        let type_b = TypeId::of::<TestMessageB>();

        bus.subscribe(widget1, type_a);
        bus.subscribe(widget1, type_b);
        bus.subscribe(widget2, type_a);

        bus.unsubscribe_all(widget1);

        // widget1 should be gone from both
        assert!(!bus.subscribers_for(type_a).contains(&widget1));
        assert!(!bus.subscribers_for(type_b).contains(&widget1));

        // widget2 should still be subscribed
        assert!(bus.subscribers_for(type_a).contains(&widget2));
    }

    #[test]
    fn default_creates_empty_bus() {
        let bus = MessageBus::default();
        assert!(bus.is_empty());
    }
}
