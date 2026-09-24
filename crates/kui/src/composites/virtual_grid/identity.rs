use core::any::{Any, TypeId};
use core::fmt;
use core::hash::{Hash, Hasher};
use std::sync::{Arc, OnceLock};

use rustc_hash::FxHasher;

use crate::component::AnyView;

use super::element::CellVicinity;

/// Concrete keys accepted by [`GridCellIdentity`].
pub trait GridIdentityKey: Clone + fmt::Debug + Eq + Hash + Send + Sync + 'static {}

impl<T> GridIdentityKey for T where T: Clone + fmt::Debug + Eq + Hash + Send + Sync + 'static {}

trait DynGridIdentity: Send + Sync {
    fn concrete_type_id(&self) -> TypeId;
    fn eq_dyn(&self, other: &dyn DynGridIdentity) -> bool;
    fn as_any(&self) -> &dyn Any;
    fn debug_label(&self) -> &str;
}

struct StoredGridIdentity<Key> {
    key: Key,
    debug_label: OnceLock<String>,
}

impl<Key: GridIdentityKey> DynGridIdentity for StoredGridIdentity<Key> {
    fn concrete_type_id(&self) -> TypeId {
        TypeId::of::<Key>()
    }

    fn eq_dyn(&self, other: &dyn DynGridIdentity) -> bool {
        other
            .as_any()
            .downcast_ref::<Self>()
            .is_some_and(|other| self.key == other.key)
    }

    fn as_any(&self) -> &dyn Any {
        self
    }

    fn debug_label(&self) -> &str {
        self.debug_label
            .get_or_init(|| identity_debug_label(&self.key))
    }
}

/// Collision-safe, type-aware stable identity for one logical grid cell.
#[derive(Clone)]
pub struct GridCellIdentity {
    hash: u64,
    value: Arc<dyn DynGridIdentity>,
}

impl GridCellIdentity {
    #[must_use]
    pub fn new<Key: GridIdentityKey>(key: Key) -> Self {
        let mut hasher = FxHasher::default();
        key.hash(&mut hasher);
        Self {
            hash: hasher.finish(),
            value: Arc::new(StoredGridIdentity {
                key,
                debug_label: OnceLock::new(),
            }),
        }
    }

    #[must_use]
    pub(crate) fn duplicate_fallback(
        original: &Self,
        revision: u64,
        coordinate: CellVicinity,
        ordinal: u32,
    ) -> Self {
        Self::new(DuplicateFallbackIdentity {
            original_type: original.value.concrete_type_id(),
            original_hash: original.hash,
            revision,
            coordinate,
            ordinal,
        })
    }

    #[cfg(any(test, feature = "test-introspection", feature = "bench-internals"))]
    #[must_use]
    pub fn debug_label(&self) -> &str {
        self.value.debug_label()
    }
}

impl fmt::Debug for GridCellIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GridCellIdentity")
            .field("type_id", &self.value.concrete_type_id())
            .field("hash", &self.hash)
            .field("label", &self.value.debug_label())
            .finish()
    }
}

impl PartialEq for GridCellIdentity {
    fn eq(&self, other: &Self) -> bool {
        self.value.concrete_type_id() == other.value.concrete_type_id()
            && self.value.eq_dyn(other.value.as_ref())
    }
}

impl Eq for GridCellIdentity {}

impl Hash for GridCellIdentity {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.value.concrete_type_id().hash(state);
        self.hash.hash(state);
    }
}

fn identity_debug_label<Key: GridIdentityKey>(key: &Key) -> String {
    let any = key as &dyn Any;
    if let Some(value) = any.downcast_ref::<String>() {
        return value.clone();
    }
    if let Some(value) = any.downcast_ref::<&'static str>() {
        return (*value).to_owned();
    }
    format!("{key:?}")
}

#[derive(Clone, Debug, Eq, Hash, PartialEq)]
struct DuplicateFallbackIdentity {
    original_type: TypeId,
    original_hash: u64,
    revision: u64,
    coordinate: CellVicinity,
    ordinal: u32,
}

/// Identity error observed while resolving one desired retained window.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum GridIdentityError {
    /// The same equal identity was returned for more than one coordinate.
    Duplicate {
        identity: GridCellIdentity,
        first: CellVicinity,
        duplicate: CellVicinity,
        revision: u64,
    },
}

impl fmt::Display for GridIdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Duplicate {
                identity,
                first,
                duplicate,
                revision,
            } => write!(
                f,
                "duplicate grid identity {identity:?} at {duplicate:?}; first seen at {first:?} in revision {revision}",
            ),
        }
    }
}

impl std::error::Error for GridIdentityError {}

/// Builder result pairing stable logical identity with retained view content.
pub struct GridCell {
    pub identity: GridCellIdentity,
    pub view: Box<dyn AnyView>,
    measure_column_intrinsic: bool,
}

impl GridCell {
    #[must_use]
    pub fn new(identity: GridCellIdentity, view: Box<dyn AnyView>) -> Self {
        Self {
            identity,
            view,
            measure_column_intrinsic: false,
        }
    }

    #[must_use]
    pub fn coordinate(cell: CellVicinity, view: Box<dyn AnyView>) -> Self {
        Self::new(GridCellIdentity::new(cell), view)
    }

    /// Opt this realized cell into reporting its natural column width during
    /// ordinary grid layout. Reports are collected by the parent; the grid does
    /// not publish column metrics itself.
    #[must_use]
    pub fn with_column_intrinsic_measurement(mut self) -> Self {
        self.measure_column_intrinsic = true;
        self
    }

    pub(super) const fn measures_column_intrinsic(&self) -> bool {
        self.measure_column_intrinsic
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[derive(Clone, Debug, Eq, PartialEq)]
    struct Colliding(&'static str);

    impl Hash for Colliding {
        fn hash<H: Hasher>(&self, state: &mut H) {
            7_u8.hash(state);
        }
    }

    #[derive(Clone)]
    struct ObservedDebugKey {
        value: u64,
        debug_calls: Arc<AtomicUsize>,
    }

    impl fmt::Debug for ObservedDebugKey {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            self.debug_calls.fetch_add(1, Ordering::Relaxed);
            write!(f, "ObservedDebugKey({})", self.value)
        }
    }

    impl PartialEq for ObservedDebugKey {
        fn eq(&self, other: &Self) -> bool {
            self.value == other.value
        }
    }

    impl Eq for ObservedDebugKey {}

    impl Hash for ObservedDebugKey {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.value.hash(state);
        }
    }

    #[test]
    fn equal_hash_unequal_keys_never_alias() {
        let left = GridCellIdentity::new(Colliding("left"));
        let right = GridCellIdentity::new(Colliding("right"));
        assert_eq!(left.hash, right.hash);
        assert_ne!(left, right);
    }

    #[test]
    fn string_debug_labels_are_human_keys_without_debug_quotes() {
        assert_eq!(GridCellIdentity::new("A").debug_label(), "A");
        assert_eq!(GridCellIdentity::new(String::from("B")).debug_label(), "B");
    }

    #[test]
    fn construction_defers_debug_label_formatting_until_diagnostics_request_it() {
        let debug_calls = Arc::new(AtomicUsize::new(0));
        let identity = GridCellIdentity::new(ObservedDebugKey {
            value: 7,
            debug_calls: Arc::clone(&debug_calls),
        });

        assert_eq!(
            debug_calls.load(Ordering::Relaxed),
            0,
            "normal identity construction must not format a diagnostic label",
        );
        assert_eq!(identity.debug_label(), "ObservedDebugKey(7)");
        assert_eq!(identity.debug_label(), "ObservedDebugKey(7)");
        assert_eq!(
            debug_calls.load(Ordering::Relaxed),
            1,
            "the exact diagnostic label should be computed once and retained",
        );
    }

    #[test]
    fn construction_allocates_only_the_collision_safe_erased_storage() {
        let _warm_thread_counter = crate::alloc_counter::AllocSnapshot::current_thread();
        let before = crate::alloc_counter::AllocSnapshot::current_thread();
        let identity = std::hint::black_box(GridCellIdentity::new(std::hint::black_box((
            17_u64, 29_u64,
        ))));
        let delta = crate::alloc_counter::AllocSnapshot::current_thread().delta_since(before);

        assert_eq!(
            delta.allocs, 1,
            "construction should allocate only Arc<StoredGridIdentity>; got {delta:?}",
        );
        assert_eq!(
            delta.deallocs, 0,
            "construction should not allocate and discard formatting scratch; got {delta:?}",
        );
        std::hint::black_box(identity);
    }

    #[test]
    fn lazy_label_preserves_exact_identity_and_duplicate_error_diagnostics() {
        let identity = GridCellIdentity::new("A");
        let expected_identity = format!(
            "GridCellIdentity {{ type_id: {:?}, hash: {}, label: \"A\" }}",
            TypeId::of::<&'static str>(),
            identity.hash,
        );
        assert_eq!(format!("{identity:?}"), expected_identity);

        let first = CellVicinity::from_u64(1, 2);
        let duplicate = CellVicinity::from_u64(3, 4);
        let error = GridIdentityError::Duplicate {
            identity,
            first,
            duplicate,
            revision: 9,
        };
        assert_eq!(
            error.to_string(),
            format!(
                "duplicate grid identity {expected_identity} at {duplicate:?}; \
                 first seen at {first:?} in revision 9",
            ),
        );
    }

    #[test]
    fn column_intrinsic_measurement_is_explicitly_opt_in() {
        let ordinary = GridCell::coordinate(
            CellVicinity::from_u64(0, 0),
            Box::new(crate::component::primitives::RectView::new()),
        );
        let intrinsic = GridCell::coordinate(
            CellVicinity::from_u64(0, 1),
            Box::new(crate::component::primitives::RectView::new()),
        )
        .with_column_intrinsic_measurement();

        assert!(!ordinary.measure_column_intrinsic);
        assert!(intrinsic.measure_column_intrinsic);
    }
}
