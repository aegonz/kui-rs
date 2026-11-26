//! A font library's face table, which gives each face the index a
//! [`GlyphKey`](crate::GlyphKey) names it by, and the tag that tells one
//! table from every other in the process.

use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};

use rustc_hash::FxHashMap;

use crate::glyph_key::NO_FACE;

/// The most faces a table holds: indices `0..MAX_FACES`, below
/// [`NO_FACE`].
pub(crate) const MAX_FACES: usize = NO_FACE as usize;

/// The faces of one font library in index order, never changed once
/// made.
#[derive(Debug, Default)]
pub(crate) struct FaceTable {
    ids: Vec<fontdb::ID>,
    index: FxHashMap<fontdb::ID, u16>,
}

impl FaceTable {
    /// The table of `ids`, in that order.
    ///
    /// # Panics
    ///
    /// Past [`MAX_FACES`] faces.
    pub(crate) fn of(ids: impl IntoIterator<Item = fontdb::ID>) -> Self {
        let mut table = Self::default();
        table.extend(ids);
        table
    }

    fn extend(&mut self, ids: impl IntoIterator<Item = fontdb::ID>) {
        for id in ids {
            let index = u16::try_from(self.ids.len())
                .ok()
                .filter(|&index| index != NO_FACE)
                .unwrap_or_else(|| panic!("a font library holds at most {MAX_FACES} faces"));
            self.ids.push(id);
            self.index.insert(id, index);
        }
    }

    /// The index of the face whose font-database id is `id`.
    #[inline]
    pub(crate) fn index_of(&self, id: fontdb::ID) -> Option<u16> {
        self.index.get(&id).copied()
    }

    /// The font-database id of the face at `index`.
    #[inline]
    pub(crate) fn id_of(&self, index: u16) -> Option<fontdb::ID> {
        self.ids.get(usize::from(index)).copied()
    }

    /// How many faces it holds.
    pub(crate) fn len(&self) -> usize {
        self.ids.len()
    }
}

/// The next tag to hand out: tags start at 1, so 0 is never a key's.
static NEXT_TAG: AtomicU32 = AtomicU32::new(1);

/// A tag no table in the process has had.
///
/// # Panics
///
/// Once `u32::MAX` tags have been handed out, rather than reuse one.
pub(crate) fn next_tag() -> u32 {
    NEXT_TAG
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |tag| {
            tag.checked_add(1)
        })
        .expect("a process makes fewer than 4 billion face tables")
}

/// The next 16-bit tag to hand out to a [`crate::shape_cache::ShapeCache`].
static NEXT_CACHE_TAG: AtomicU16 = AtomicU16::new(1);

/// A 16-bit tag distinguishing live [`crate::shape_cache::ShapeCache`]
/// instances in the process, taken once at cache construction (never on a
/// frame or lookup).
pub(crate) fn next_cache_tag() -> u16 {
    NEXT_CACHE_TAG.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_indexes_in_order() {
        let mut db = fontdb::Database::new();
        db.load_font_data(crate::library::tests::TUFFY.to_vec());
        db.load_font_data(crate::library::tests::PLEX.to_vec());
        let ids: Vec<_> = db.faces().map(|face| face.id).collect();
        let both = FaceTable::of(ids.iter().copied());
        assert_eq!(both.len(), 2);
        assert_eq!(both.index_of(ids[0]), Some(0));
        assert_eq!(both.index_of(ids[1]), Some(1));
        assert_eq!(both.id_of(1), Some(ids[1]));
        assert_eq!(both.id_of(2), None);
    }

    #[test]
    fn a_table_holds_its_bound() {
        let mut db = fontdb::Database::new();
        db.load_font_data(crate::library::tests::TUFFY.to_vec());
        let id = db.faces().next().expect("Tuffy").id;
        assert_eq!(
            FaceTable::of(std::iter::repeat_n(id, MAX_FACES)).len(),
            MAX_FACES
        );
    }

    #[test]
    #[should_panic(expected = "a font library holds at most 65535 faces")]
    fn a_table_refuses_past_its_bound() {
        let mut db = fontdb::Database::new();
        db.load_font_data(crate::library::tests::TUFFY.to_vec());
        let id = db.faces().next().expect("Tuffy").id;
        let _ = FaceTable::of(std::iter::repeat_n(id, MAX_FACES + 1));
    }

    #[test]
    fn tags_are_never_zero_and_never_repeat() {
        let tags: Vec<u32> = (0..64).map(|_| next_tag()).collect();
        assert!(tags.iter().all(|&tag| tag != 0));
        assert!(tags.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
