//! User-facing view keys.
//!
//! A [`Key`] is a stable identifier attached to a view so the framework — and
//! tests — can identify it across rebuilds. The kui reconciler already
//! supports keyed identity for [`ForEach`](crate::component::data::for_each)
//! children; this module promotes that capability to a user-facing primitive
//! that can be attached to any view via
//! [`ViewExt::key`](crate::component::modifiers::ViewExt::key).
//!
//! The variants intentionally mirror Flutter's `LocalKey` family:
//!
//! | kui                | Flutter                  | Use case                              |
//! |--------------------|--------------------------|---------------------------------------|
//! | [`Key::Static`]    | `ValueKey<String>` (lit) | Hand-written constant labels          |
//! | [`Key::String`]    | `ValueKey<String>`       | Database row id rendered as text      |
//! | [`Key::Int`]       | `ValueKey<int>`          | Numeric ids                            |
//! | [`Key::Hashed`]    | `ValueKey<T>` general    | Pre-hashed compound keys              |
//! | [`Key::Unique`]    | `UniqueKey`              | Force teardown / fresh instance       |
//!
//! `GlobalKey` and `ObjectKey` are deliberately out of scope for v1.

use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicU64, Ordering};

/// Stable identifier for a view across rebuilds.
///
/// See the module docs for variant semantics. Two keys are equal iff they
/// are the same variant and carry the same payload, except for
/// [`Key::Unique`] which is **only equal to a clone of itself** — never to
/// any other [`Key`], including another `Key::unique()` constructed
/// independently.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Key {
    /// Static string key. Cheapest variant — no allocation, comparison is
    /// a pointer-equal-or-strcmp.
    Static(&'static str),
    /// Owned string key, for runtime-built identifiers (e.g. database row
    /// ids rendered as strings).
    String(String),
    /// 64-bit integer key. Use for stable numeric ids.
    Int(i64),
    /// Pre-hashed key for arbitrary user types that already produce a
    /// canonical `u64`. Hash collisions are theoretically possible but
    /// vanishingly unlikely for well-chosen hash functions.
    Hashed(u64),
    /// Key that is **never** equal to any other [`Key`] — including
    /// another `Unique` constructed independently. Use to force the
    /// reconciler to treat a subtree as fresh on every appearance (e.g.,
    /// "reset this form on submit"). Backed by a process-wide
    /// monotonically-increasing counter.
    Unique(u64),
}

impl Key {
    /// Construct a fresh [`Key::Unique`] guaranteed distinct from every
    /// other `Unique` key in the process.
    #[must_use]
    pub fn unique() -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(1);
        Self::Unique(COUNTER.fetch_add(1, Ordering::Relaxed))
    }

    /// Reduce the key to a stable `u64` hash, suitable for use as a
    /// reconciler identity. The hash is computed with the standard
    /// library default hasher so that:
    ///
    /// - Two equal keys hash to the same value.
    /// - Two unequal keys hash to different values with overwhelming
    ///   probability.
    /// - Two `Unique` keys with different counters always hash to
    ///   different values (the counter is part of the hashed payload).
    #[must_use]
    pub fn hash_to_u64(&self) -> u64 {
        let mut hasher = rustc_hash::FxHasher::default();
        // Tag bytes ensure variant disambiguation in the hash domain:
        // a `Static("42")` and an `Int(42)` must hash differently even
        // though their inner representations have nothing in common.
        match self {
            Self::Static(s) => {
                hasher.write_u8(1);
                s.hash(&mut hasher);
            }
            Self::String(s) => {
                hasher.write_u8(2);
                s.hash(&mut hasher);
            }
            Self::Int(i) => {
                hasher.write_u8(3);
                i.hash(&mut hasher);
            }
            Self::Hashed(h) => {
                hasher.write_u8(4);
                h.hash(&mut hasher);
            }
            Self::Unique(c) => {
                hasher.write_u8(5);
                c.hash(&mut hasher);
            }
        }
        hasher.finish()
    }

    /// Hash a borrowed string as both the [`Key::Static`] and
    /// [`Key::String`] variants would, returning `(static_hash, string_hash)`.
    ///
    /// A caller that only has a runtime `&str` (e.g. a devtools command
    /// carrying a key over the wire) cannot know whether the view authored
    /// the key as a `&'static str` literal (→ [`Key::Static`]) or an owned
    /// [`String`] (→ [`Key::String`]); those hash differently by design (the
    /// variant tag participates in the hash). This returns both candidate
    /// hashes so the caller can try each against an element index without
    /// guessing the variant. The two values are equal only by coincidence —
    /// callers should try both.
    #[must_use]
    pub fn string_key_hashes(s: &str) -> (u64, u64) {
        let static_hash = {
            let mut hasher = rustc_hash::FxHasher::default();
            hasher.write_u8(1);
            s.hash(&mut hasher);
            hasher.finish()
        };
        let string_hash = {
            let mut hasher = rustc_hash::FxHasher::default();
            hasher.write_u8(2);
            s.hash(&mut hasher);
            hasher.finish()
        };
        (static_hash, string_hash)
    }
}

impl From<&'static str> for Key {
    #[inline]
    fn from(s: &'static str) -> Self {
        Self::Static(s)
    }
}

impl From<String> for Key {
    #[inline]
    fn from(s: String) -> Self {
        Self::String(s)
    }
}

impl From<i64> for Key {
    #[inline]
    fn from(i: i64) -> Self {
        Self::Int(i)
    }
}

impl From<i32> for Key {
    #[inline]
    fn from(i: i32) -> Self {
        Self::Int(i64::from(i))
    }
}

impl From<u32> for Key {
    #[inline]
    fn from(i: u32) -> Self {
        Self::Int(i64::from(i))
    }
}

impl From<u64> for Key {
    #[inline]
    fn from(h: u64) -> Self {
        Self::Hashed(h)
    }
}

impl From<usize> for Key {
    #[inline]
    fn from(i: usize) -> Self {
        Self::Hashed(u64::try_from(i).unwrap_or(u64::MAX))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn static_keys_equal_when_strings_match() {
        let a = Key::Static("row");
        let b = Key::Static("row");
        assert_eq!(a, b);
        assert_eq!(a.hash_to_u64(), b.hash_to_u64());
    }

    #[test]
    fn variants_with_same_payload_hash_differently() {
        let s = Key::Static("42");
        let i = Key::Int(42);
        let h = Key::Hashed(42);
        assert_ne!(s.hash_to_u64(), i.hash_to_u64());
        assert_ne!(i.hash_to_u64(), h.hash_to_u64());
        assert_ne!(s.hash_to_u64(), h.hash_to_u64());
    }

    #[test]
    fn unique_keys_never_collide() {
        let k1 = Key::unique();
        let k2 = Key::unique();
        assert_ne!(k1, k2);
        assert_ne!(k1.hash_to_u64(), k2.hash_to_u64());
    }

    #[test]
    fn unique_clone_equals_itself() {
        let k = Key::unique();
        assert_eq!(k, k.clone());
        assert_eq!(k.hash_to_u64(), k.clone().hash_to_u64());
    }

    #[test]
    fn from_impls_pick_the_right_variant() {
        assert!(matches!(Key::from("x"), Key::Static("x")));
        assert!(matches!(Key::from(String::from("x")), Key::String(_)));
        assert!(matches!(Key::from(7_i64), Key::Int(7)));
        assert!(matches!(Key::from(7_i32), Key::Int(7)));
        assert!(matches!(Key::from(7_u32), Key::Int(7)));
        assert!(matches!(Key::from(7_u64), Key::Hashed(7)));
        assert!(matches!(Key::from(7_usize), Key::Hashed(7)));
    }

    #[test]
    fn string_keys_compare_by_content_not_identity() {
        let a = Key::String("hello".to_string());
        let b = Key::String("hello".to_string());
        assert_eq!(a, b);
        assert_eq!(a.hash_to_u64(), b.hash_to_u64());
    }

    #[test]
    fn string_key_hashes_match_the_static_and_string_variants() {
        // The helper must stay bit-identical to the per-variant `hash_to_u64`
        // path: a devtools key lookup relies on it matching a view authored
        // with either a `&'static str` literal or an owned `String`.
        let (static_hash, string_hash) = Key::string_key_hashes("press-btn");
        assert_eq!(static_hash, Key::Static("press-btn").hash_to_u64());
        assert_eq!(
            string_hash,
            Key::String("press-btn".to_string()).hash_to_u64()
        );
    }
}
