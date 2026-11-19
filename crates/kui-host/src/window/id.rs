//! Window identifier generation and management.
//!
//! This module provides a unique identifier type for windows that is used
//! throughout the kui framework to track and reference individual windows.

use uuid::Uuid;

/// A unique identifier for a window within the application.
///
/// `WindowId` wraps a UUIDv7 which provides:
/// - Globally unique identifiers
/// - Time-ordered generation (sortable by creation time)
/// - Thread-safe generation without coordination
///
/// # Thread Safety
///
/// `WindowId` generation is thread-safe. Multiple threads can safely call
/// [`WindowId::next()`] concurrently without risk of duplicate IDs.
///
/// # Example
///
/// ```ignore
/// let id1 = WindowId::next();
/// let id2 = WindowId::next();
/// assert_ne!(id1, id2);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WindowId(Uuid);

impl WindowId {
    /// Generates the next unique window ID.
    ///
    /// This function is thread-safe and will never return the same ID twice.
    /// IDs are generated using UUIDv7 which provides time-ordered uniqueness.
    ///
    /// # Returns
    ///
    /// A new unique `WindowId` that has not been used before.
    ///
    /// # Example
    ///
    /// ```ignore
    /// let window_id = WindowId::next();
    /// println!("Created window with ID: {:?}", window_id);
    /// ```
    pub fn next() -> Self {
        Self(Uuid::now_v7())
    }
}
