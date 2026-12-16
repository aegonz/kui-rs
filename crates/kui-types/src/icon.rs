//! Icon sets: outline fonts whose glyphs are icons, named by index.
//!
//! An [`IconSet`] is a font in up to three weights ([`IconWeight`]) plus
//! the code point of each icon, the same in every weight, and the set's
//! licence text. An [`IconId`] names one icon: its set's catalog id
//! ([`CatalogId`]) and its index in the set's code table. The data is
//! plain, so a crate of icons depends on this crate alone.

use core::fmt;

use crate::catalog::CatalogId;

/// One icon: its set's catalog id and its index in the set. Four bytes.
///
/// An index is the icon's place in its set as built: a set that gains or
/// loses icons may renumber them. Name icons by the set's constants in
/// code, and never store an index in saved state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconId {
    /// The catalog id of the [`IconSet`] the icon is in.
    pub set: CatalogId,
    /// The icon's index in the set's [`IconSet::codes`].
    pub index: u16,
}

const _: () = assert!(size_of::<IconId>() == 4);

/// The stroke weight an icon is drawn in: which of its set's faces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum IconWeight {
    /// The regular stroke.
    #[default]
    Regular,
    /// The bold stroke.
    Bold,
    /// The filled shape.
    Fill,
}

impl IconWeight {
    /// The weights an icon is drawn in, in order, where its set lacks the
    /// one asked for: a set may hold only the weights its theme names.
    /// Paint, the check of a theme's roles and the glyph prewarm all take
    /// this order, so what is prewarmed is what is drawn.
    pub const NEAREST: [Self; 3] = [Self::Regular, Self::Bold, Self::Fill];
}

/// The weights icons are drawn in: one, and another for the smallest.
///
/// A stroke drawn for 16 pixels is thinner than a pixel in 12. Small is
/// counted in device pixels ([`Self::SMALL_EM`]), so a 12 point icon is
/// small on a 1x display and not on a 2x one, and a window moved between
/// them draws each as it should.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IconWeights {
    /// From [`Self::SMALL_EM`] device pixels up.
    pub regular: IconWeight,
    /// Below it.
    pub small: IconWeight,
}

impl IconWeights {
    /// The em, in device pixels, from which an icon is no longer small.
    pub const SMALL_EM: u16 = 16;

    /// The weight of an icon whose em is `em_px` device pixels.
    #[inline]
    #[must_use]
    pub const fn at(self, em_px: u16) -> IconWeight {
        if em_px < Self::SMALL_EM {
            self.small
        } else {
            self.regular
        }
    }
}

impl From<IconWeight> for IconWeights {
    /// `weight` at every size.
    fn from(weight: IconWeight) -> Self {
        Self {
            regular: weight,
            small: weight,
        }
    }
}

/// An outline font whose glyphs are icons, in up to three weights.
///
/// Declare a set as `static`: a set is its address, and a `const` set has
/// a different address at each use.
pub struct IconSet {
    /// The set's catalog id: an icon names its set by it ([`IconId::set`]).
    pub id: CatalogId,
    /// The set's name, for diagnostics and licence notices.
    pub name: &'static str,
    /// Each weight's TrueType or OpenType face, by [`IconWeight`]: outlines
    /// only, with no colour tables.
    pub faces: [Option<&'static [u8]>; 3],
    /// Each icon's code point, by [`IconId::index`]: the same in every face.
    pub codes: &'static [u32],
    /// The licence text the faces ship under, which an app shows or ships
    /// with itself.
    pub licence: &'static str,
}

impl IconSet {
    /// The face of `weight`, if the set has one.
    #[must_use]
    pub const fn face(&self, weight: IconWeight) -> Option<&'static [u8]> {
        self.faces[weight as usize]
    }
}

impl fmt::Debug for IconSet {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IconSet")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("face_bytes", &self.faces.map(|face| face.map(<[u8]>::len)))
            .field("icons", &self.codes.len())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::{IconId, IconSet, IconWeight};
    use crate::catalog::CatalogId;

    static SET: IconSet = IconSet {
        id: CatalogId::TEST,
        name: "test",
        faces: [Some(b"regular"), None, Some(b"fill")],
        codes: &[0xE000, 0xE001],
        licence: "none",
    };

    /// A weight reads its own face, and a weight the set lacks reads none.
    #[test]
    fn a_weight_reads_its_own_face() {
        assert_eq!(SET.face(IconWeight::Regular), Some(&b"regular"[..]));
        assert_eq!(SET.face(IconWeight::Bold), None);
        assert_eq!(SET.face(IconWeight::Fill), Some(&b"fill"[..]));
        assert_eq!(IconWeight::default(), IconWeight::Regular);
    }

    /// The debug form names the set and counts its bytes and icons, not
    /// the bytes themselves.
    #[test]
    fn the_debug_form_counts_bytes_and_icons() {
        assert_eq!(
            format!("{SET:?}"),
            "IconSet { id: CatalogId(255), name: \"test\", \
             face_bytes: [Some(7), None, Some(4)], icons: 2 }"
        );
        let id = IconId {
            set: CatalogId::ICONS,
            index: 3,
        };
        assert_eq!(format!("{id:?}"), "IconId { set: CatalogId(5), index: 3 }");
    }
}
