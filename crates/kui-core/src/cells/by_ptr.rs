//! `ByPtr<Arc<T>>`: a shared payload compared by pointer (design.md §2
//! rule 4, Am-7, Am-8).
//!
//! `Arc<T>: PartialEq` compares the pointees, so a large payload in a
//! [`Shared`](super::Shared) store or in a child's props would be compared
//! whole, or would not compile without `T: PartialEq`. `ByPtr` compares the
//! pointer only: one compare, and two handles are equal exactly when they
//! share one allocation. A writer that builds a new payload publishes a new
//! pointer, so a changed payload is never taken for an equal one; an equal
//! payload in a new allocation counts as a change, which costs a spurious
//! re-run, never a stale read.
//!
//! [`ByPtr::share`] is the one sanctioned refcount bump (Am-7): `ByPtr` is
//! not `Clone`, so a payload passes by value through `share`, which a
//! search can count.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::sync::Arc;

/// A shared payload compared by pointer, not by pointee. See the module.
pub struct ByPtr<P>(P);

impl<T: ?Sized> ByPtr<Arc<T>> {
    /// `payload`, compared by its pointer from now on.
    #[must_use]
    pub const fn new(payload: Arc<T>) -> Self {
        Self(payload)
    }

    /// Another handle on the same payload, equal to this one: a refcount
    /// bump, the one sanctioned (Am-7).
    #[must_use]
    pub fn share(&self) -> Self {
        Self(Arc::clone(&self.0))
    }

    /// The payload's `Arc`, giving up the pointer compare.
    #[must_use]
    pub fn into_arc(self) -> Arc<T> {
        self.0
    }
}

impl<T: ?Sized> PartialEq for ByPtr<Arc<T>> {
    /// Whether both share one allocation (metadata is ignored, as
    /// `Arc::ptr_eq` does).
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl<T: ?Sized> Eq for ByPtr<Arc<T>> {}

impl<T: ?Sized> Hash for ByPtr<Arc<T>> {
    /// By address, as [`PartialEq`] compares.
    fn hash<H: Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).cast::<()>().hash(state);
    }
}

impl<T: ?Sized> Deref for ByPtr<Arc<T>> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> AsRef<T> for ByPtr<Arc<T>> {
    fn as_ref(&self) -> &T {
        &self.0
    }
}

impl<T: ?Sized> From<Arc<T>> for ByPtr<Arc<T>> {
    fn from(payload: Arc<T>) -> Self {
        Self(payload)
    }
}

impl<T: ?Sized> fmt::Debug for ByPtr<Arc<T>> {
    /// The address only: the pointee is not compared, so it is not shown.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ByPtr({:p})", Arc::as_ptr(&self.0).cast::<()>())
    }
}

#[cfg(test)]
mod tests {
    use std::collections::hash_map::DefaultHasher;

    use super::*;

    fn hash(value: &ByPtr<Arc<[u64]>>) -> u64 {
        let mut hasher = DefaultHasher::new();
        value.hash(&mut hasher);
        hasher.finish()
    }

    /// A shared handle is equal and hashes alike; an equal payload in
    /// another allocation is not equal (the positive control).
    #[test]
    fn equal_exactly_when_one_allocation_is_shared() {
        let one: ByPtr<Arc<[u64]>> = ByPtr::new(Arc::from(vec![7; 1_000]));
        let shared = one.share();
        let twin: ByPtr<Arc<[u64]>> = ByPtr::new(Arc::from(vec![7; 1_000]));
        assert!(one == shared);
        assert_eq!(hash(&one), hash(&shared));
        assert_eq!(*one, *twin, "the payloads are equal");
        assert!(one != twin, "but they are two allocations");
        assert_eq!(one.len(), 1_000);
        assert_eq!(Arc::strong_count(&shared.into_arc()), 2);
    }

    /// A type with no `PartialEq` still compares by pointer.
    #[test]
    fn a_payload_with_no_partial_eq_compares() {
        struct Opaque;
        let a = ByPtr::new(Arc::new(Opaque));
        let b = ByPtr::from(Arc::new(Opaque));
        assert!(a == a.share() && a != b);
        assert!(format!("{a:?}").starts_with("ByPtr(0x"));
    }
}
