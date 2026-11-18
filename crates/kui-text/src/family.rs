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
//! [`FontFamily::CAPACITY`] names. Past that, [`FontFamily::intern`] returns
//! [`FontFamily::OVERFLOW`], which resolves like a family no font provides,
//! counts the refusal and warns once: a field that interns what a user types
//! must not be able to take the process down. [`FontFamily::lookup`] finds a
//! name without interning it, for a font picker that tries names.
//!
//! Code that names a family on every rebuild uses [`font_family!`], which
//! interns once per call site and then costs one atomic load.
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

    /// The family [`Self::intern`] returns once the table is full. It
    /// resolves like a family no font provides.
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

    /// This family's name. Lock-free.
    pub fn name(self) -> &'static str {
        TABLE.name(self)
    }

    /// How many [`Self::intern`] calls the full table has refused and
    /// answered with [`Self::OVERFLOW`].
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

/// The [`FontFamily`] named by a string expression, interned the first
/// time this call site runs and read from a per-site static after that
/// (one atomic load, no hash, no lock).
///
/// ```
/// use kui_text::{FontFamily, font_family};
///
/// let mono: FontFamily = font_family!("JetBrainsMono Nerd Font");
/// assert_eq!(mono.name(), "JetBrainsMono Nerd Font");
/// ```
///
/// The name is read once per call site: a call site whose expression
/// yields different names on different runs keeps the first.
#[macro_export]
macro_rules! font_family {
    ($name:expr) => {{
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
            tracing::warn!(
                capacity = N,
                refused,
                name,
                "the font family table is full: this family and every later new one \
                 shape in the fallback font"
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
    }

    pub(super) fn note_intern() {
        INTERNS.with(|count| count.set(count.get() + 1));
    }

    fn interns() -> u64 {
        INTERNS.with(Cell::get)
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
    fn the_overflow_family_names_no_font() {
        assert_eq!(FontFamily::OVERFLOW.name(), OVERFLOW_NAME);
        assert_eq!(FontFamily::lookup(OVERFLOW_NAME), None);
    }
}
