//! A font library's face table, which gives each face the index a
//! [`GlyphKey`](crate::GlyphKey) names it by, and the tag that tells one
//! table from every other in the process.

use std::sync::atomic::{AtomicU32, Ordering};

use rustc_hash::FxHashMap;

use crate::glyph_key::NO_FACE;

/// The most faces a table holds: indices `0..MAX_FACES`, below
/// [`NO_FACE`].
pub(crate) const MAX_FACES: usize = NO_FACE as usize;

/// The faces of one font library in index order. A table is never
/// changed: a library that loads a font makes a new table holding this
/// one's faces first, at the same indices, under a new tag.
#[derive(Debug, Clone, Default)]
pub(crate) struct FaceTable {
    ids: Vec<fontdb::ID>,
    index: FxHashMap<fontdb::ID, u16>,
    /// The tags of the tables this one grew from, oldest first, with how
    /// many faces each holds: a prefix of this one's, at the same indices.
    ancestors: Vec<(u32, usize)>,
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

    /// This table, tagged `tag`, with `ids` after its own faces, or `None`
    /// when the table would pass [`MAX_FACES`] faces. The new table grew
    /// from this one and its ancestors ([`Self::grew_from`]).
    pub(crate) fn with(&self, tag: u32, ids: &[fontdb::ID]) -> Option<Self> {
        (self.ids.len() + ids.len() <= MAX_FACES).then(|| {
            let mut table = self.clone();
            table.extend(ids.iter().copied());
            table.ancestors.push((tag, self.ids.len()));
            table
        })
    }

    /// How many faces the table tagged `tag` holds, when this table grew
    /// from it ([`Self::with`]): a key of that tag whose index is below it
    /// names the same face here.
    pub(crate) fn grew_from(&self, tag: u32) -> Option<usize> {
        self.ancestors
            .iter()
            .find_map(|&(known, held)| (known == tag).then_some(held))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_table_appends_in_order_and_refuses_past_its_bound() {
        let mut db = fontdb::Database::new();
        db.load_font_data(crate::library::tests::TUFFY.to_vec());
        db.load_font_data(crate::library::tests::PLEX.to_vec());
        let ids: Vec<_> = db.faces().map(|face| face.id).collect();
        let first = FaceTable::of([ids[0]]);
        let both = first.with(7, &ids[1..]).expect("room");
        let third = both.with(9, &[]).expect("room");
        assert_eq!((both.grew_from(7), both.grew_from(9)), (Some(1), None));
        assert_eq!(first.grew_from(7), None);
        assert_eq!(
            (third.grew_from(7), third.grew_from(9)),
            (Some(1), Some(ids.len())),
            "every ancestor, with its faces"
        );
        assert_eq!(first.len(), 1);
        assert_eq!(both.index_of(ids[0]), Some(0));
        assert_eq!(both.index_of(ids[1]), Some(1));
        assert_eq!(both.id_of(1), Some(ids[1]));
        assert_eq!(both.id_of(2), None);
        assert_eq!(first.index_of(ids[1]), None, "the old table is unchanged");
        let full = FaceTable {
            ids: vec![ids[0]; MAX_FACES],
            ..FaceTable::default()
        };
        assert!(full.with(1, &[ids[1]]).is_none());
        assert!(full.with(1, &[]).is_some());
    }

    #[test]
    fn tags_are_never_zero_and_never_repeat() {
        let tags: Vec<u32> = (0..64).map(|_| next_tag()).collect();
        assert!(tags.iter().all(|&tag| tag != 0));
        assert!(tags.windows(2).all(|pair| pair[0] < pair[1]));
    }
}
