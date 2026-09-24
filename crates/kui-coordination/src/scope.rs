//! Feature-instance identity.

use parking_lot::Mutex;
use rustc_hash::FxHashMap;

/// Identity of a feature *instance* within a feature kind.
///
/// `Copy`, cheap to hash/compare. Construct from a raw integer (`from_raw`) or by
/// interning a string (`intern`) when a stable human-readable scope is convenient.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ScopeKey(u64);

impl ScopeKey {
    /// Wrap a caller-provided integer scope (e.g. a chart-group id).
    ///
    /// Callers must keep `from_raw` values below 2^63; a `from_raw` value with bit
    /// 63 set may collide with an interned key (see [`ScopeKey::intern`]).
    #[inline]
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }

    /// The raw integer.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Intern a string into a stable `ScopeKey`.
    ///
    /// Equal strings always yield the same key; the mapping persists for the
    /// process lifetime. Interned keys occupy the high half of the space (bit 63
    /// set) so they never collide with `from_raw` values that fit in 63 bits.
    #[must_use]
    pub fn intern(name: &str) -> Self {
        static INTERNER: Mutex<Option<Interner>> = Mutex::new(None);
        let mut guard = INTERNER.lock();
        let interner = guard.get_or_insert_with(Interner::default);
        Self(interner.intern(name))
    }
}

#[derive(Default)]
struct Interner {
    map: FxHashMap<String, u64>,
    next: u64,
}

impl Interner {
    fn intern(&mut self, name: &str) -> u64 {
        if let Some(&id) = self.map.get(name) {
            return id;
        }
        let id = (1_u64 << 63) | self.next;
        self.next += 1;
        self.map.insert(name.to_owned(), id);
        id
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn from_raw_roundtrips() {
        assert_eq!(ScopeKey::from_raw(7).raw(), 7);
        assert_eq!(ScopeKey::from_raw(7), ScopeKey::from_raw(7));
        assert_ne!(ScopeKey::from_raw(7), ScopeKey::from_raw(8));
    }

    #[test]
    fn intern_is_stable_and_distinct() {
        let a = ScopeKey::intern("replay:group-1");
        let b = ScopeKey::intern("replay:group-1");
        let c = ScopeKey::intern("replay:group-2");
        assert_eq!(a, b, "equal strings intern to the same key");
        assert_ne!(a, c, "different strings intern to different keys");
    }

    #[test]
    fn interned_never_collides_with_small_raw() {
        let interned = ScopeKey::intern("x");
        assert_ne!(interned, ScopeKey::from_raw(0));
        assert_ne!(interned, ScopeKey::from_raw(1));
    }
}
