//! Stable, process-unique toast identifiers.

use std::sync::atomic::{AtomicU64, Ordering};

/// Process-unique identifier for an active toast.
///
/// Assigned by [`ToastCenter`](crate::ToastCenter) before the toast is handed
/// to a backend. Backends use this id when reporting lifecycle events back
/// through the [`BackendEvent`](crate::BackendEvent) channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ToastId(u64);

impl ToastId {
    /// Build a [`ToastId`] from a raw integer.
    ///
    /// Intended for tests and round-tripping through OS-side request
    /// identifiers (e.g. macOS `UNNotificationRequest.identifier`).
    #[inline]
    #[must_use]
    pub const fn from_raw(value: u64) -> Self {
        Self(value)
    }

    /// Raw integer representation.
    #[inline]
    #[must_use]
    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl std::fmt::Display for ToastId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

/// Generator for fresh [`ToastId`] values.
///
/// Each [`ToastCenter`](crate::ToastCenter) owns one of these. Atomic so
/// presents from multiple threads stay race-free.
#[derive(Debug, Default)]
pub struct ToastIdGenerator {
    next: AtomicU64,
}

impl ToastIdGenerator {
    /// Construct a generator that starts handing out ids from `1`.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next: AtomicU64::new(1),
        }
    }

    /// Allocate a fresh [`ToastId`].
    pub fn next(&self) -> ToastId {
        let raw = self.next.fetch_add(1, Ordering::Relaxed);
        ToastId::from_raw(raw)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_raw_round_trip() {
        let id = ToastId::from_raw(42);
        assert_eq!(id.as_u64(), 42);
    }

    #[test]
    fn display_matches_raw() {
        let id = ToastId::from_raw(7);
        assert_eq!(format!("{id}"), "7");
    }

    #[test]
    fn generator_starts_at_one() {
        let idgen = ToastIdGenerator::new();
        assert_eq!(idgen.next().as_u64(), 1);
        assert_eq!(idgen.next().as_u64(), 2);
    }

    #[test]
    fn generator_is_monotonic_across_threads() {
        use std::sync::Arc;
        use std::thread;

        let idgen = Arc::new(ToastIdGenerator::new());
        let mut handles = Vec::new();
        for _ in 0..8 {
            let idgen = idgen.clone();
            handles.push(thread::spawn(move || {
                let mut ids = Vec::with_capacity(64);
                for _ in 0..64 {
                    ids.push(idgen.next());
                }
                ids
            }));
        }
        let mut all: Vec<_> = handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect();
        all.sort();
        all.dedup();
        assert_eq!(all.len(), 8 * 64, "ids must be unique across threads");
    }

    #[test]
    fn ord_matches_raw() {
        assert!(ToastId::from_raw(1) < ToastId::from_raw(2));
    }
}
