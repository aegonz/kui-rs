//! `UNNotificationCategory` registry.
//!
//! A `UNNotificationCategory` ties a set of action buttons to a category id;
//! every `UNMutableNotificationContent` references a category id and inherits
//! its actions. Apple wants categories registered up front via
//! `setNotificationCategories:`, which **replaces** the full set on each call
//! (not appends).
//!
//! Strategy: hash the toast's action shape into a stable category id. When
//! we present a toast whose category has not been registered yet, build a new
//! category and re-emit the union of all live categories. An LRU prune
//! removes long-unused categories so the registered set stays bounded.
//!
//! All logic here is pure Rust; the actual `setNotificationCategories:` call
//! lives in [`backend`](super::backend) and consumes [`CategoryDescriptor`]s
//! produced by this module.

use std::time::{Duration, Instant};

use rustc_hash::{FxHashMap, FxHasher};

use crate::toast::ToastAction;

/// Category id Apple sees. Stable for a given action shape across restarts.
pub type CategoryId = String;

/// Pure description of a notification category. The macOS backend converts
/// each one into a `UNNotificationCategory` for `setNotificationCategories:`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryDescriptor {
    /// Stable category identifier (hash of the action shape).
    pub id: CategoryId,
    /// Actions in registration order.
    pub actions: Vec<ToastAction>,
}

/// LRU registry of currently registered categories.
pub struct CategoryRegistry {
    /// Map from category id to descriptor + last-touched instant.
    entries: FxHashMap<CategoryId, RegistryEntry>,
    /// Idle window after which an unused category is pruned.
    idle_ttl: Duration,
}

#[derive(Debug, Clone)]
struct RegistryEntry {
    descriptor: CategoryDescriptor,
    last_used: Instant,
}

impl CategoryRegistry {
    /// Build a new registry with the given idle TTL (e.g. 5 minutes).
    #[must_use]
    pub fn new(idle_ttl: Duration) -> Self {
        Self {
            entries: FxHashMap::default(),
            idle_ttl,
        }
    }

    /// Touch (or register) a category for the given action set. Returns
    /// `(category_id, dirty)` where `dirty` is `true` when the registered
    /// set changed and the macOS backend must re-emit
    /// `setNotificationCategories:`.
    pub fn touch(&mut self, actions: &[ToastAction], now: Instant) -> (CategoryId, bool) {
        let id = category_id_for(actions);
        let dirty = if let Some(entry) = self.entries.get_mut(&id) {
            entry.last_used = now;
            false
        } else {
            self.entries.insert(
                id.clone(),
                RegistryEntry {
                    descriptor: CategoryDescriptor {
                        id: id.clone(),
                        actions: actions.to_vec(),
                    },
                    last_used: now,
                },
            );
            true
        };
        (id, dirty)
    }

    /// Drop entries whose `last_used` is older than `idle_ttl`. Returns
    /// `true` if any entry was removed (so the backend re-emits the set).
    pub fn prune(&mut self, now: Instant) -> bool {
        let cutoff = now.checked_sub(self.idle_ttl).unwrap_or(now);
        let before = self.entries.len();
        self.entries.retain(|_, entry| entry.last_used >= cutoff);
        before != self.entries.len()
    }

    /// Iterate over the descriptors currently registered.
    pub fn descriptors(&self) -> impl Iterator<Item = &CategoryDescriptor> {
        self.entries.values().map(|e| &e.descriptor)
    }

    /// Number of currently registered categories.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether any categories are currently registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Compute a stable category id for the given action set.
///
/// Two action sets that differ only in title produce **different** category
/// ids — `UNNotificationCategory` actions are immutable post-registration,
/// so any change must spawn a new category.
#[must_use]
pub fn category_id_for(actions: &[ToastAction]) -> CategoryId {
    use std::hash::{Hash, Hasher};
    let mut hasher = FxHasher::default();
    actions.len().hash(&mut hasher);
    for action in actions {
        action.id.as_str().hash(&mut hasher);
        action.title.hash(&mut hasher);
        action.destructive.hash(&mut hasher);
        action.authentication_required.hash(&mut hasher);
    }
    let raw = hasher.finish();
    format!("kui-cat-{raw:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::toast::ActionId;

    fn act(id: &'static str, title: &str) -> ToastAction {
        ToastAction::primary(ActionId::from_static(id), title)
    }

    #[test]
    fn category_id_is_stable_for_same_actions() {
        let a = vec![act("undo", "Undo"), act("dismiss", "Dismiss")];
        let b = vec![act("undo", "Undo"), act("dismiss", "Dismiss")];
        assert_eq!(category_id_for(&a), category_id_for(&b));
    }

    #[test]
    fn category_id_differs_for_different_actions() {
        let a = vec![act("undo", "Undo")];
        let b = vec![act("undo", "Cancel")];
        assert_ne!(category_id_for(&a), category_id_for(&b));
    }

    #[test]
    fn category_id_differs_for_destructive_flag() {
        let mut a = act("delete", "Delete");
        a.destructive = false;
        let mut b = act("delete", "Delete");
        b.destructive = true;
        assert_ne!(category_id_for(&[a]), category_id_for(&[b]));
    }

    #[test]
    fn empty_action_set_produces_id() {
        assert!(category_id_for(&[]).starts_with("kui-cat-"));
    }

    #[test]
    fn touch_first_time_is_dirty() {
        let mut reg = CategoryRegistry::new(Duration::from_mins(1));
        let now = Instant::now();
        let (_, dirty) = reg.touch(&[act("a", "A")], now);
        assert!(dirty);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn touch_again_is_clean_and_updates_timestamp() {
        let mut reg = CategoryRegistry::new(Duration::from_mins(1));
        let t0 = Instant::now();
        let (_, _dirty) = reg.touch(&[act("a", "A")], t0);
        let t1 = t0 + Duration::from_secs(10);
        let (_, dirty) = reg.touch(&[act("a", "A")], t1);
        assert!(!dirty);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn prune_drops_idle_categories() {
        let mut reg = CategoryRegistry::new(Duration::from_mins(1));
        let t0 = Instant::now();
        reg.touch(&[act("a", "A")], t0);
        let later = t0 + Duration::from_hours(1);
        let pruned = reg.prune(later);
        assert!(pruned);
        assert!(reg.is_empty());
    }

    #[test]
    fn prune_keeps_recent_categories() {
        let mut reg = CategoryRegistry::new(Duration::from_mins(1));
        let t0 = Instant::now();
        reg.touch(&[act("a", "A")], t0);
        let later = t0 + Duration::from_secs(10);
        let pruned = reg.prune(later);
        assert!(!pruned);
        assert_eq!(reg.len(), 1);
    }

    #[test]
    fn descriptors_include_all_entries() {
        let mut reg = CategoryRegistry::new(Duration::from_mins(1));
        let now = Instant::now();
        reg.touch(&[act("a", "A")], now);
        reg.touch(&[act("b", "B")], now);
        let ids: Vec<_> = reg.descriptors().map(|d| d.id.clone()).collect();
        assert_eq!(ids.len(), 2);
    }

    #[test]
    fn category_id_format() {
        let id = category_id_for(&[act("x", "X")]);
        // `kui-cat-` + 16 hex digits = 24 chars total
        assert_eq!(id.len(), "kui-cat-".len() + 16);
        assert!(id.starts_with("kui-cat-"));
    }
}
