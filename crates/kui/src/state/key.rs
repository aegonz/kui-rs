//! Exact state identity for element-private and reactive-scope state.

use std::any::{Any, TypeId};
use std::fmt;
use std::hash::{Hash, Hasher};
use std::sync::Arc;

use crate::interaction::ElementId;

/// Type-erased, exact identity for a keyed state slot.
///
/// The precomputed hash accelerates map lookup but never defines equality:
/// same-hash values are compared through their original concrete `Eq`
/// implementation, and `TypeId` keeps equal-looking keys of different types
/// distinct. The `Arc` makes cloning a state handle O(1) without truncating or
/// approximating key identity.
#[derive(Clone)]
pub struct KeyedStateSlot {
    type_id: TypeId,
    type_name: &'static str,
    hash: u64,
    value: Arc<dyn Any + Send + Sync>,
    equals: fn(&(dyn Any + Send + Sync), &(dyn Any + Send + Sync)) -> bool,
}

impl KeyedStateSlot {
    fn new<K>(key: K) -> Self
    where
        K: Hash + Eq + Send + Sync + 'static,
    {
        fn equals<K>(left: &(dyn Any + Send + Sync), right: &(dyn Any + Send + Sync)) -> bool
        where
            K: Eq + Send + Sync + 'static,
        {
            left.downcast_ref::<K>() == right.downcast_ref::<K>()
        }

        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hasher);
        Self {
            type_id: TypeId::of::<K>(),
            type_name: std::any::type_name::<K>(),
            hash: hasher.finish(),
            value: Arc::new(key),
            equals: equals::<K>,
        }
    }
}

impl fmt::Debug for KeyedStateSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyedStateSlot")
            .field("type_name", &self.type_name)
            .field("hash", &format_args!("{:#018x}", self.hash))
            .finish_non_exhaustive()
    }
}

impl PartialEq for KeyedStateSlot {
    fn eq(&self, other: &Self) -> bool {
        self.type_id == other.type_id
            && self.hash == other.hash
            && (Arc::ptr_eq(&self.value, &other.value)
                || (self.equals)(self.value.as_ref(), other.value.as_ref()))
    }
}

impl Eq for KeyedStateSlot {}

impl Hash for KeyedStateSlot {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.type_id.hash(state);
        self.hash.hash(state);
    }
}

/// Full-width state slot identity.
///
/// Positional slots retain the complete `usize`; keyed slots retain exact
/// typed equality and therefore cannot alias positional slots or collide
/// merely because their hash streams match.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StateSlot {
    /// Stable positional identity within one state owner.
    Positional(usize),
    /// Stable typed key identity within one state owner.
    Keyed(KeyedStateSlot),
}

impl StateSlot {
    /// Construct an exact keyed slot.
    pub fn keyed<K>(key: K) -> Self
    where
        K: Hash + Eq + Send + Sync + 'static,
    {
        Self::Keyed(KeyedStateSlot::new(key))
    }

    pub(crate) const fn positional_index(&self) -> Option<usize> {
        match self {
            Self::Positional(index) => Some(*index),
            Self::Keyed(_) => None,
        }
    }
}

/// Resolve a positional slot from the element's running counter.
///
/// A zero `slot_hint` takes the next counter value (compact call sites);
/// a nonzero hint is used as the stable slot and bumps the counter past it so
/// later zero-hint calls don't collide with it. No narrowing conversion or
/// framework-defined maximum is applied.
///
/// Keyed slots deliberately do not pass through this
/// function: they live in the disjoint keyed namespace and must not
/// perturb the positional counter — a conditionally-called keyed state
/// (its documented use case) used to shift every later positional slot
/// between branches, resetting or cross-wiring their state.
pub(crate) fn resolve_slot(current_slot: &mut usize, slot_hint: usize) -> StateSlot {
    let slot = if slot_hint == 0 {
        let slot = *current_slot;
        *current_slot = current_slot
            .checked_add(1)
            .expect("positional state slot identity space exhausted");
        slot
    } else {
        if let Some(after_hint) = slot_hint.checked_add(1) {
            *current_slot = (*current_slot).max(after_hint);
        }
        slot_hint
    };
    StateSlot::Positional(slot)
}

/// Construct a keyed slot without exposing the state-key module publicly.
pub(crate) fn keyed_slot<K>(key: K) -> StateSlot
where
    K: Hash + Eq + Send + Sync + 'static,
{
    StateSlot::keyed(key)
}

/// Exact key for one state value.
///
/// Uniquely identifies a piece of state by:
/// - `element_id`: The element that owns this state (8 bytes)
/// - `slot`: full positional or exact typed keyed identity
/// - `generation`: monotonic lifecycle token for this storage
///
/// `StateStorage::remove_element` drops the owner's current generation entry.
/// If the same `ElementId` is later allocated again, it receives a fresh,
/// never-reused token, so handles and in-flight reservations from the prior
/// lifecycle remain stale without retaining per-owner tombstones.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct StateKey {
    /// The element that owns this state
    element_id: ElementId,
    /// Slot identity within the element.
    slot: StateSlot,
    /// Monotonic lifecycle token allocated by the owning state storage.
    generation: u64,
}

impl StateKey {
    /// Create a new state key.
    #[inline]
    pub fn new(element_id: ElementId, slot: StateSlot, generation: u64) -> Self {
        Self {
            element_id,
            slot,
            generation,
        }
    }

    /// Get the element ID this state belongs to.
    #[inline]
    pub fn element_id(&self) -> ElementId {
        self.element_id
    }

    /// Get the slot index.
    #[inline]
    pub fn slot(&self) -> StateSlot {
        self.slot.clone()
    }

    /// Get the generation.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }
}

#[cfg(test)]
mod tests {
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CollisionKeyA(u8);

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct CollisionKeyB(u8);

    #[derive(Clone, Debug)]
    struct EqualityProbe {
        value: u8,
        comparisons: Arc<AtomicUsize>,
    }

    impl PartialEq for EqualityProbe {
        fn eq(&self, other: &Self) -> bool {
            self.comparisons.fetch_add(1, Ordering::Relaxed);
            self.value == other.value
        }
    }

    impl Eq for EqualityProbe {}

    impl Hash for EqualityProbe {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.value.hash(state);
        }
    }

    impl Hash for CollisionKeyA {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0x5eed_cafe_u64.hash(state);
        }
    }

    impl Hash for CollisionKeyB {
        fn hash<H: Hasher>(&self, state: &mut H) {
            0x5eed_cafe_u64.hash(state);
        }
    }

    #[test]
    fn test_state_key_clone() {
        let id = ElementId::new();
        let key = StateKey::new(id, StateSlot::Positional(0), 0);
        let key2 = key.clone();
        assert_eq!(key, key2);
    }

    #[test]
    fn test_state_key_hash() {
        use std::collections::HashSet;

        let id = ElementId::new();
        let key1 = StateKey::new(id, StateSlot::Positional(0), 0);
        let key2 = StateKey::new(id, StateSlot::Positional(1), 0);
        let key3 = StateKey::new(id, StateSlot::Positional(0), 1);

        let mut set = HashSet::new();
        set.insert(key1);
        set.insert(key2);
        set.insert(key3);

        assert_eq!(set.len(), 3);
    }

    #[test]
    fn test_state_key_accessors() {
        let id = ElementId::new();
        let key = StateKey::new(id, StateSlot::Positional(5), 10);

        assert_eq!(key.element_id(), id);
        assert_eq!(key.slot(), StateSlot::Positional(5));
        assert_eq!(key.generation(), 10);
    }

    #[test]
    fn positional_state_slots_accept_usize_without_narrowing() {
        let id = ElementId::new();
        let key = StateKey::new(id, StateSlot::Positional(usize::MAX), 0);

        assert!(matches!(key.slot(), StateSlot::Positional(usize::MAX)));
    }

    #[test]
    fn keyed_state_identity_does_not_share_the_positional_namespace() {
        let keyed = StateSlot::keyed(CollisionKeyA(1));
        let keyed_again = StateSlot::keyed(CollisionKeyA(1));
        let same_type_collision = StateSlot::keyed(CollisionKeyA(2));
        let different_type_collision = StateSlot::keyed(CollisionKeyB(1));

        assert!(matches!(keyed, StateSlot::Keyed(_)));
        assert_eq!(keyed, keyed_again);
        assert_ne!(
            keyed, same_type_collision,
            "Eq identity must survive a same-type hash collision"
        );
        assert_ne!(
            keyed, different_type_collision,
            "TypeId is part of identity even when hash streams are identical"
        );
        assert_ne!(keyed, StateSlot::Positional(0));
        assert_ne!(keyed, StateSlot::Positional(usize::MAX));
    }

    #[test]
    fn cloned_keyed_slots_do_not_recheck_user_equality() {
        let comparisons = Arc::new(AtomicUsize::new(0));
        let slot = StateSlot::keyed(EqualityProbe {
            value: 7,
            comparisons: Arc::clone(&comparisons),
        });
        let clone = slot.clone();

        assert_eq!(slot, clone);
        assert_eq!(comparisons.load(Ordering::Relaxed), 0);
    }
}
