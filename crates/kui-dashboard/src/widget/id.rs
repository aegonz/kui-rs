//! Unique identifier for widget instances.
//!
//! Each widget instance in the application has a unique [`WidgetId`] that
//! identifies it for message routing and lookup purposes.

use std::sync::atomic::{AtomicU64, Ordering};

/// Global counter for generating unique widget IDs.
static NEXT_WIDGET_ID: AtomicU64 = AtomicU64::new(1);

/// Unique identifier for a widget instance.
///
/// `WidgetId` uniquely identifies a widget instance within the application.
/// IDs are generated sequentially and never reused during a single run.
///
/// # Uniqueness
///
/// IDs are unique per application run but not persistent across restarts.
/// ID 0 is reserved and never assigned.
///
/// # Thread Safety
///
/// ID generation is thread-safe using atomic operations.
///
/// # Example
///
/// ```ignore
/// let id1 = WidgetId::next();
/// let id2 = WidgetId::next();
/// assert_ne!(id1, id2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WidgetId(u64);

impl WidgetId {
    /// Generates the next unique widget ID.
    ///
    /// Each call returns a new, unique ID. IDs are sequential starting from 1.
    ///
    /// # Thread Safety
    ///
    /// This method is safe to call from multiple threads simultaneously.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let id = WidgetId::next();
    /// println!("Created widget with ID: {:?}", id);
    /// ```
    pub fn next() -> Self {
        Self(NEXT_WIDGET_ID.fetch_add(1, Ordering::Relaxed))
    }

    /// Returns the raw numeric value of this ID.
    ///
    /// Useful for logging and debugging.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let id = WidgetId::next();
    /// println!("Widget ID: {}", id.as_u64());
    /// ```
    pub fn as_u64(self) -> u64 {
        self.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn widget_ids_are_unique() {
        let id1 = WidgetId::next();
        let id2 = WidgetId::next();
        let id3 = WidgetId::next();

        assert_ne!(id1, id2);
        assert_ne!(id2, id3);
        assert_ne!(id1, id3);
    }

    #[test]
    fn widget_ids_increase_monotonically() {
        let id1 = WidgetId::next();
        let id2 = WidgetId::next();

        assert!(id2.as_u64() > id1.as_u64());
    }

    #[test]
    fn widget_id_equality() {
        let id = WidgetId::next();
        let same = id;

        assert_eq!(id, same);
    }

    #[test]
    fn widget_id_hash() {
        use std::collections::HashSet;

        let mut set = HashSet::new();
        let id1 = WidgetId::next();
        let id2 = WidgetId::next();

        set.insert(id1);
        set.insert(id2);

        assert!(set.contains(&id1));
        assert!(set.contains(&id2));
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn widget_id_debug() {
        let id = WidgetId::next();
        let debug_str = format!("{:?}", id);
        assert!(debug_str.contains("WidgetId"));
    }

    #[test]
    fn widget_id_copy() {
        let id = WidgetId::next();
        let copied = id;
        assert_eq!(id, copied);
        // Both still valid after copy
        assert_eq!(id.as_u64(), copied.as_u64());
    }
}
