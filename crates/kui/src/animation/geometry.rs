use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

use crate::layout::Rect;

/// Namespace for matched-geometry animations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MatchedGeometryNamespace(u64);

impl MatchedGeometryNamespace {
    /// Create a new namespace.
    #[inline]
    pub fn new() -> Self {
        static NEXT_NAMESPACE: AtomicU64 = AtomicU64::new(1);
        Self(NEXT_NAMESPACE.fetch_add(1, Ordering::Relaxed))
    }

    /// Raw namespace value.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// Role of a matched-geometry record in a layout pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MatchedGeometryRole {
    /// Let the registry infer source/destination from layout order.
    Automatic,
    /// Stable source record for a movement pair.
    Source,
    /// Destination record for a movement pair.
    Destination,
}

/// Per-window matched-geometry layout registry.
#[derive(Debug, Clone, Default)]
pub struct MatchedGeometryRegistry {
    inner: std::sync::Arc<Mutex<MatchedGeometryState>>,
}

#[derive(Debug, Default)]
struct MatchedGeometryState {
    previous: FxHashMap<MatchedGeometryKey, Vec<MatchedGeometryRecord>>,
    current: FxHashMap<MatchedGeometryKey, Vec<MatchedGeometryRecord>>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct MatchedGeometryRecord {
    role: MatchedGeometryRole,
    rect: Rect,
    order: u32,
}

impl MatchedGeometryRegistry {
    /// Start a new layout collection pass.
    pub fn begin_layout(&self) {
        let mut state = self.inner.lock();
        state.previous = std::mem::take(&mut state.current);
    }

    /// Record the current frame rect for a matched key.
    pub fn record(&self, key: MatchedGeometryKey, rect: Rect) {
        self.record_with_role(key, rect, MatchedGeometryRole::Automatic);
    }

    /// Record the current frame rect with an explicit matched-geometry role.
    pub fn record_with_role(&self, key: MatchedGeometryKey, rect: Rect, role: MatchedGeometryRole) {
        let mut state = self.inner.lock();
        let order = state
            .current
            .get(&key)
            .map_or(0, |records| records.len().try_into().unwrap_or(u32::MAX));
        state
            .current
            .entry(key)
            .or_default()
            .push(MatchedGeometryRecord { role, rect, order });
    }

    /// Return the rect collected for this key in the previous layout pass.
    pub fn previous(&self, key: MatchedGeometryKey) -> Option<Rect> {
        Self::select_rect(self.inner.lock().previous.get(&key)?)
    }

    /// Return the previous rect paired with a destination role.
    pub fn previous_for_role(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        let state = self.inner.lock();
        let records = state.previous.get(&key)?;
        Self::select_rect_for_role(records, role, 0)
    }

    /// Return the previous rect paired with the next current record for `role`.
    ///
    /// Duplicate matched-geometry keys are paired by role occurrence instead of
    /// always using the first source/destination record. This gives repeated
    /// list rows and grids deterministic one-to-one pairing while still
    /// falling back to the legacy selection when no matching occurrence exists.
    pub fn previous_for_next_record(
        &self,
        key: MatchedGeometryKey,
        role: MatchedGeometryRole,
    ) -> Option<Rect> {
        let state = self.inner.lock();
        let occurrence = state.current.get(&key).map_or(0, |records| {
            records.iter().filter(|record| record.role == role).count()
        });
        let records = state.previous.get(&key)?;
        Self::select_rect_for_role(records, role, occurrence)
    }

    /// Number of current records.
    #[cfg(test)]
    pub fn current_len(&self) -> usize {
        self.inner.lock().current.values().map(Vec::len).sum()
    }

    fn select_rect(records: &[MatchedGeometryRecord]) -> Option<Rect> {
        records
            .iter()
            .find(|record| record.role == MatchedGeometryRole::Destination)
            .or_else(|| {
                records
                    .iter()
                    .find(|record| record.role == MatchedGeometryRole::Source)
            })
            .or_else(|| records.iter().max_by_key(|record| record.order))
            .map(|record| record.rect)
    }

    fn select_rect_for_role(
        records: &[MatchedGeometryRecord],
        role: MatchedGeometryRole,
        occurrence: usize,
    ) -> Option<Rect> {
        match role {
            MatchedGeometryRole::Destination => {
                Self::nth_role(records, MatchedGeometryRole::Source, occurrence)
                    .or_else(|| Self::nth_role(records, MatchedGeometryRole::Automatic, occurrence))
                    .or_else(|| Self::select_rect(records))
            }
            MatchedGeometryRole::Source => {
                Self::nth_role(records, MatchedGeometryRole::Destination, occurrence)
                    .or_else(|| Self::nth_role(records, MatchedGeometryRole::Automatic, occurrence))
                    .or_else(|| Self::select_rect(records))
            }
            MatchedGeometryRole::Automatic => {
                Self::nth_role(records, MatchedGeometryRole::Automatic, occurrence)
                    .or_else(|| Self::select_rect(records))
            }
        }
    }

    fn nth_role(
        records: &[MatchedGeometryRecord],
        role: MatchedGeometryRole,
        occurrence: usize,
    ) -> Option<Rect> {
        records
            .iter()
            .filter(|record| record.role == role)
            .nth(occurrence)
            .map(|record| record.rect)
    }
}

impl Default for MatchedGeometryNamespace {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

/// Stable matched-geometry key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MatchedGeometryKey {
    namespace: MatchedGeometryNamespace,
    id_hash: u64,
}

impl MatchedGeometryKey {
    /// Create a key from a namespace and hashable id.
    pub fn new(id: impl Hash, namespace: MatchedGeometryNamespace) -> Self {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        id.hash(&mut hasher);
        Self {
            namespace,
            id_hash: hasher.finish(),
        }
    }

    /// Namespace.
    #[inline]
    pub const fn namespace(self) -> MatchedGeometryNamespace {
        self.namespace
    }

    /// Stable id hash.
    #[inline]
    pub const fn id_hash(self) -> u64 {
        self.id_hash
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_stable_inside_namespace() {
        let namespace = MatchedGeometryNamespace::new();

        assert_eq!(
            MatchedGeometryKey::new("row-1", namespace),
            MatchedGeometryKey::new("row-1", namespace)
        );
        assert_ne!(
            MatchedGeometryKey::new("row-1", namespace),
            MatchedGeometryKey::new("row-2", namespace)
        );
    }

    #[test]
    fn registry_promotes_current_records_to_previous_on_next_layout() {
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let rect = Rect::from_xywh(1.0, 2.0, 3.0, 4.0);

        registry.begin_layout();
        registry.record(key, rect);
        assert_eq!(registry.current_len(), 1);
        assert_eq!(registry.previous(key), None);

        registry.begin_layout();
        assert_eq!(registry.previous(key), Some(rect));
    }

    #[test]
    fn registry_preserves_duplicate_role_records() {
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let source = Rect::from_xywh(1.0, 2.0, 3.0, 4.0);
        let destination = Rect::from_xywh(10.0, 20.0, 30.0, 40.0);

        registry.begin_layout();
        registry.record_with_role(key, source, MatchedGeometryRole::Source);
        registry.record_with_role(key, destination, MatchedGeometryRole::Destination);
        assert_eq!(registry.current_len(), 2);

        registry.begin_layout();
        assert_eq!(
            registry.previous_for_role(key, MatchedGeometryRole::Destination),
            Some(source)
        );
        assert_eq!(
            registry.previous_for_role(key, MatchedGeometryRole::Source),
            Some(destination)
        );
    }

    #[test]
    fn registry_pairs_duplicate_roles_by_occurrence() {
        let registry = MatchedGeometryRegistry::default();
        let namespace = MatchedGeometryNamespace::new();
        let key = MatchedGeometryKey::new("hero", namespace);
        let source_a = Rect::from_xywh(1.0, 2.0, 3.0, 4.0);
        let source_b = Rect::from_xywh(10.0, 20.0, 30.0, 40.0);

        registry.begin_layout();
        registry.record_with_role(key, source_a, MatchedGeometryRole::Source);
        registry.record_with_role(key, source_b, MatchedGeometryRole::Source);

        registry.begin_layout();
        assert_eq!(
            registry.previous_for_next_record(key, MatchedGeometryRole::Destination),
            Some(source_a)
        );
        registry.record_with_role(
            key,
            Rect::from_xywh(100.0, 0.0, 10.0, 10.0),
            MatchedGeometryRole::Destination,
        );
        assert_eq!(
            registry.previous_for_next_record(key, MatchedGeometryRole::Destination),
            Some(source_b)
        );
    }
}
