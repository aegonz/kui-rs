//! Interned font family names.
//!
//! A [`FontFamily`] is a 4-byte id for a family name, so a text style that
//! names a family is `Copy`, copying it allocates nothing, and comparing or
//! hashing it reads the id, never the name.
//!
//! The name table is process-wide on purpose. Styles are built in app code
//! on any thread before any text engine exists, and they are compared
//! across threads, so a family's identity cannot depend on a font database.
//! Which faces a family resolves to does, and the text system decides that
//! when it shapes.
//!
//! Interning takes the table's read lock, and its write lock only for a
//! name it has not seen, which it leaks so [`FontFamily::name`] can hand out
//! `&'static str` without a lock. The table holds at most
//! [`FontFamily::CAPACITY`] names of at most [`FontFamily::MAX_NAME_LEN`]
//! bytes, so the leak is bounded. Past the cap, or for a longer name,
//! [`FontFamily::intern`] returns [`FontFamily::OVERFLOW`], which resolves
//! like a family no font provides, counts the refusal and warns once: a
//! field that interns what a user types must not be able to take the
//! process down. [`FontFamily::lookup`] finds a name without interning it:
//! a font picker calls it while the user types and interns only the name
//! the user commits.
//!
//! Code that names a fixed family on every rebuild uses [`font_family!`],
//! which interns once per call site and then costs one atomic load.
//!
//! [`font_family!`]: crate::font_family

use std::fmt;
use std::num::NonZeroU32;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use parking_lot::RwLock;
use rustc_hash::{FxBuildHasher, FxHashMap};

/// Names the process table holds before [`FontFamily::intern`] overflows.
const CAPACITY: usize = 1024;

/// The longest name, in bytes, [`FontFamily::intern`] adds to a table.
const MAX_NAME_LEN: usize = 256;

/// The name [`FontFamily::OVERFLOW`] gives the shaper. No font names
/// itself this, so the shaper falls back as it does for any missing family.
const OVERFLOW_NAME: &str = "\u{0}kui: family table full";

/// An interned font family name, such as `"Inter"` or
/// `"JetBrainsMono Nerd Font"`.
///
/// Two families are equal exactly when their names are equal. The name
/// should match a font installed on the system or loaded through the text
/// system; one that matches none shapes in the fallback font.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct FontFamily(NonZeroU32);

impl FontFamily {
    /// The number of distinct names the process table holds.
    pub const CAPACITY: usize = CAPACITY;

    /// The longest name, in bytes, [`Self::intern`] adds. A longer name
    /// gets [`Self::OVERFLOW`]; no installed family has such a name.
    pub const MAX_NAME_LEN: usize = MAX_NAME_LEN;

    /// The family [`Self::intern`] returns once the table is full, or for a
    /// name longer than [`Self::MAX_NAME_LEN`]. It resolves like a family no
    /// font provides.
    pub const OVERFLOW: Self = Self(NonZeroU32::new(CAPACITY as u32 + 1).unwrap());

    /// The family named `name`, added to the process table if it is new.
    ///
    /// A name seen before costs a hash of the name under a read lock. Code
    /// that names a family on every rebuild uses [`font_family!`] instead,
    /// which pays this once per call site.
    ///
    /// [`font_family!`]: crate::font_family
    pub fn intern(name: &str) -> Self {
        TABLE.intern(name)
    }

    /// The family named `name` if it has been interned, without adding it:
    /// for a picker that tries names a user types.
    pub fn lookup(name: &str) -> Option<Self> {
        TABLE.lookup(name)
    }

    /// This family's id: never 0, so a key can store "no family" as 0.
    pub(crate) const fn id(self) -> u32 {
        self.0.get()
    }

    /// This family's name. Lock-free.
    pub fn name(self) -> &'static str {
        TABLE.name(self)
    }

    /// How many [`Self::intern`] calls the table has refused (because it was
    /// full or the name was too long) and answered with [`Self::OVERFLOW`].
    pub fn overflow_count() -> u64 {
        TABLE.overflows.load(Ordering::Relaxed)
    }
}

impl fmt::Debug for FontFamily {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_tuple("FontFamily")
            .field(&self.name())
            .finish()
    }
}

impl From<&str> for FontFamily {
    fn from(name: &str) -> Self {
        Self::intern(name)
    }
}

impl From<String> for FontFamily {
    fn from(name: String) -> Self {
        Self::intern(&name)
    }
}

impl From<&String> for FontFamily {
    fn from(name: &String) -> Self {
        Self::intern(name)
    }
}

/// The [`FontFamily`] named by a string literal, interned the first time
/// this call site runs and read from a per-site static after that (one
/// atomic load, no hash, no lock).
///
/// ```
/// use kui_text::{FontFamily, font_family};
///
/// let mono: FontFamily = font_family!("JetBrainsMono Nerd Font");
/// assert_eq!(mono.name(), "JetBrainsMono Nerd Font");
/// ```
///
/// Only a literal is accepted. The static keeps the first name a call site
/// interns, so an expression (a theme's family, a loop's name) would
/// silently keep its first value; a name computed at run time goes through
/// [`FontFamily::intern`]:
///
/// ```compile_fail
/// use kui_text::font_family;
///
/// let name = "Inter";
/// let _ = font_family!(name);
/// ```
#[macro_export]
macro_rules! font_family {
    ($name:literal) => {{
        static FAMILY: ::std::sync::OnceLock<$crate::FontFamily> = ::std::sync::OnceLock::new();
        *FAMILY.get_or_init(|| $crate::FontFamily::intern($name))
    }};
}

static TABLE: FamilyTable<CAPACITY> = FamilyTable::new();

/// A name table holding up to `N` names. The process has one; tests build
/// small ones to reach the cap.
struct FamilyTable<const N: usize> {
    ids: RwLock<FxHashMap<&'static str, FontFamily>>,
    /// `names[id - 1]`, written once under the write lock before the id is
    /// published.
    names: [OnceLock<&'static str>; N],
    overflows: AtomicU64,
    warned: AtomicBool,
}

impl<const N: usize> FamilyTable<N> {
    const fn new() -> Self {
        Self {
            ids: RwLock::new(FxHashMap::with_hasher(FxBuildHasher)),
            names: [const { OnceLock::new() }; N],
            overflows: AtomicU64::new(0),
            warned: AtomicBool::new(false),
        }
    }

    fn lookup(&self, name: &str) -> Option<FontFamily> {
        self.ids.read().get(name).copied()
    }

    fn intern(&self, name: &str) -> FontFamily {
        #[cfg(test)]
        tests::note_intern();
        if name.len() > MAX_NAME_LEN {
            return self.overflow(name);
        }
        if let Some(family) = self.lookup(name) {
            return family;
        }
        let mut ids = self.ids.write();
        if let Some(family) = ids.get(name) {
            return *family;
        }
        let index = ids.len();
        if index >= N {
            drop(ids);
            return self.overflow(name);
        }
        let name: &'static str = Box::leak(name.into());
        // The slot is empty: ids are handed out in order under this lock.
        let _ = self.names[index].set(name);
        let family = FontFamily(
            NonZeroU32::new(u32::try_from(index + 1).expect("N fits u32")).expect("index + 1 > 0"),
        );
        ids.insert(name, family);
        family
    }

    #[cold]
    fn overflow(&self, name: &str) -> FontFamily {
        let refused = self.overflows.fetch_add(1, Ordering::Relaxed) + 1;
        if !self.warned.swap(true, Ordering::Relaxed) {
            #[cfg(test)]
            tests::note_warning();
            // A refused name can be arbitrarily long; log its length, not it.
            tracing::warn!(
                capacity = N,
                max_name_len = MAX_NAME_LEN,
                refused,
                name_len = name.len(),
                "a font family was refused (the table is full or the name is too long): \
                 it shapes in the fallback font; later refusals are counted, not logged"
            );
        }
        FontFamily::OVERFLOW
    }

    fn name(&self, family: FontFamily) -> &'static str {
        let index = family.0.get() as usize - 1;
        self.names
            .get(index)
            .and_then(OnceLock::get)
            .copied()
            .unwrap_or(OVERFLOW_NAME)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;

    use super::*;

    thread_local! {
        static INTERNS: Cell<u64> = const { Cell::new(0) };
        static WARNINGS: Cell<u64> = const { Cell::new(0) };
    }

    pub(super) fn note_intern() {
        INTERNS.with(|count| count.set(count.get() + 1));
    }

    pub(super) fn note_warning() {
        WARNINGS.with(|count| count.set(count.get() + 1));
    }

    fn interns() -> u64 {
        INTERNS.with(Cell::get)
    }

    fn warnings() -> u64 {
        WARNINGS.with(Cell::get)
    }

    #[test]
    fn one_name_is_one_family() {
        let inter = FontFamily::intern("Inter");
        assert_eq!(FontFamily::intern("Inter"), inter);
        assert_eq!(FontFamily::from(String::from("Inter")), inter);
        assert_ne!(FontFamily::intern("Inter Display"), inter);
        assert_eq!(inter.name(), "Inter");
        assert_eq!(format!("{inter:?}"), r#"FontFamily("Inter")"#);
    }

    #[test]
    fn font_family_macro_interns_once() {
        let before = interns();
        let families: Vec<FontFamily> = (0..100)
            .map(|_| crate::font_family!("Macro Family"))
            .collect();
        assert_eq!(
            interns() - before,
            1,
            "one intern for 100 calls of one site"
        );
        assert!(
            families
                .iter()
                .all(|family| family.name() == "Macro Family")
        );
        assert_eq!(families[0], FontFamily::intern("Macro Family"));
    }

    #[test]
    fn lookup_does_not_intern() {
        let table = FamilyTable::<4>::new();
        assert_eq!(table.lookup("Picker Candidate"), None);
        assert_eq!(table.lookup("Picker Candidate"), None, "still not interned");
        let family = table.intern("Picker Candidate");
        assert_eq!(table.lookup("Picker Candidate"), Some(family));
    }

    #[test]
    fn intern_at_the_cap_returns_the_overflow_family() {
        let table = FamilyTable::<2>::new();
        let first = table.intern("First");
        let second = table.intern("Second");
        assert_ne!(first, second);
        assert_eq!(table.intern("Third"), FontFamily::OVERFLOW);
        assert_eq!(table.intern("Fourth"), FontFamily::OVERFLOW);
        assert_eq!(table.overflows.load(Ordering::Relaxed), 2);
        assert_eq!(
            table.intern("First"),
            first,
            "names already held still intern"
        );
        assert_eq!(table.name(first), "First");
        assert_eq!(table.name(FontFamily::OVERFLOW), OVERFLOW_NAME);
        assert_eq!(table.lookup("Third"), None);
    }

    #[test]
    fn a_name_past_the_length_cap_overflows_and_is_counted() {
        let table = FamilyTable::<4>::new();
        let longest = "x".repeat(MAX_NAME_LEN);
        let too_long = "x".repeat(MAX_NAME_LEN + 1);
        let held = table.intern(&longest);
        assert_ne!(held, FontFamily::OVERFLOW);
        assert_eq!(table.name(held), longest);
        assert_eq!(table.intern(&too_long), FontFamily::OVERFLOW);
        assert_eq!(table.overflows.load(Ordering::Relaxed), 1);
        assert_eq!(table.lookup(&too_long), None, "a refused name is not held");
        assert_eq!(table.ids.read().len(), 1);
    }

    #[test]
    fn the_overflow_warning_fires_once_per_table() {
        let table = FamilyTable::<1>::new();
        let before = warnings();
        table.intern("Held");
        assert_eq!(warnings(), before, "no warning below the cap");
        for name in ["A", "B", "C"] {
            assert_eq!(table.intern(name), FontFamily::OVERFLOW);
        }
        table.intern(&"y".repeat(MAX_NAME_LEN + 1));
        assert_eq!(warnings() - before, 1, "four refusals, one warning");
        assert_eq!(table.overflows.load(Ordering::Relaxed), 4);
    }

    #[test]
    fn concurrent_interning_agrees_on_every_id() {
        const THREADS: usize = 8;
        const NAMES: usize = 64;
        let table = FamilyTable::<{ NAMES * 2 }>::new();
        let shared: Vec<String> = (0..NAMES).map(|i| format!("Shared {i}")).collect();
        let barrier = std::sync::Barrier::new(THREADS);
        let per_thread: Vec<Vec<(String, FontFamily)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|thread| {
                    let (table, shared, barrier) = (&table, &shared, &barrier);
                    scope.spawn(move || {
                        barrier.wait();
                        let mut seen = Vec::new();
                        // Each thread walks the shared names from its own
                        // offset, so first interns race on every name.
                        for step in 0..NAMES {
                            let name = &shared[(step + thread * 7) % NAMES];
                            let family = table.intern(name);
                            assert_eq!(table.name(family), name.as_str());
                            seen.push((name.clone(), family));
                        }
                        seen
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().expect("interning thread"))
                .collect()
        });
        let mut ids = std::collections::HashMap::new();
        for (name, family) in per_thread.into_iter().flatten() {
            assert_ne!(family, FontFamily::OVERFLOW);
            assert_eq!(
                *ids.entry(name).or_insert(family),
                family,
                "one id per name"
            );
        }
        assert_eq!(ids.len(), NAMES);
        let distinct: std::collections::HashSet<_> = ids.values().copied().collect();
        assert_eq!(distinct.len(), NAMES, "one name per id");
        assert_eq!(table.ids.read().len(), NAMES);
        assert_eq!(table.overflows.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn concurrent_interning_past_the_cap_overflows_without_panicking() {
        const THREADS: usize = 8;
        let table = FamilyTable::<4>::new();
        let barrier = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let (table, barrier) = (&table, &barrier);
                scope.spawn(move || {
                    barrier.wait();
                    for i in 0..4 {
                        let family = table.intern(&format!("Thread {thread} name {i}"));
                        if family != FontFamily::OVERFLOW {
                            assert_eq!(table.name(family), format!("Thread {thread} name {i}"));
                        }
                    }
                });
            }
        });
        assert_eq!(table.ids.read().len(), 4, "exactly the cap is held");
        assert_eq!(
            table.overflows.load(Ordering::Relaxed),
            u64::try_from(THREADS * 4 - 4).expect("small"),
            "every other intern is counted"
        );
    }

    #[test]
    fn the_overflow_family_names_no_font() {
        assert_eq!(FontFamily::OVERFLOW.name(), OVERFLOW_NAME);
        assert_eq!(FontFamily::lookup(OVERFLOW_NAME), None);
    }
}
