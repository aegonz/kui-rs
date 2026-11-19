//! The dash table: what a line's dash id means.
//!
//! A [`crate::LineRec`] names a dash pattern by id in its flag bits 16-23;
//! id 0 is a solid line. The table has [`DashEntry::TABLE_LEN`] entries,
//! one per id, bound at [`crate::bindings::DASHES`]. Ids 1 to 3 are built
//! in ([`DashEntry::BUILT_IN`]); every other id is solid until the frame
//! delta carries dash writes (the record API leaves that to a later PR).

use bytemuck::{Pod, Zeroable};

/// One dash pattern, 16 bytes: up to two on and off pairs.
///
/// The lengths are in units of the line's width, so a pattern keeps its
/// look at any width and a pixel-fixed line's dashes are in device pixels
/// too. The pattern starts at the line's first end, `a`, with the first on
/// interval. Each dash gets the line's cap: a square cap grows a dash by
/// half the width at each end, a round cap rounds it.
///
/// A pattern whose lengths sum to 0 (or are not all finite and at least 0)
/// draws solid. A second pair of `0, 0` means a one-pair pattern.
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct DashEntry {
    /// On, off, on, off, in line widths.
    pub intervals: [f32; 4],
}

const _: () = {
    assert!(size_of::<DashEntry>() == 16);
    assert!(align_of::<DashEntry>() == 16);
};

impl DashEntry {
    /// Entries in the table: one per dash id.
    pub const TABLE_LEN: usize = 256;

    /// Solid: no dashes.
    pub const SOLID: Self = Self::pair(0.0, 0.0);

    /// Dash id 1: dashes four widths long, two widths apart.
    pub const DASHED: Self = Self::pair(4.0, 2.0);
    /// Dash id 2: dots one width long, one width apart.
    pub const DOTTED: Self = Self::pair(1.0, 1.0);
    /// Dash id 3: a dash, then a dot, two widths apart.
    pub const DASH_DOT: Self = Self {
        intervals: [4.0, 2.0, 1.0, 2.0],
    };

    /// The built-in patterns, by dash id: solid, then ids 1 to 3.
    pub const BUILT_IN: [Self; 4] = [Self::SOLID, Self::DASHED, Self::DOTTED, Self::DASH_DOT];

    /// A one-pair pattern: `on` widths drawn, `off` widths left.
    pub const fn pair(on: f32, off: f32) -> Self {
        Self {
            intervals: [on, off, 0.0, 0.0],
        }
    }

    /// Longest pattern drawn dashed, in line widths: one at least this
    /// long draws solid, as the line shader does.
    pub const MAX_PERIOD: f32 = 1.0e30;

    /// The pattern's length in line widths; 0 for a solid entry, which an
    /// entry with a negative or non-finite length, or a period of at least
    /// [`Self::MAX_PERIOD`], is too.
    pub fn period(&self) -> f32 {
        let valid = self.intervals.iter().all(|v| v.is_finite() && *v >= 0.0);
        let period: f32 = self.intervals.iter().sum();
        if valid && period < Self::MAX_PERIOD {
            period
        } else {
            0.0
        }
    }

    /// Whether the entry draws solid.
    pub fn is_solid(&self) -> bool {
        self.period() <= 0.0
    }

    /// The on and off lengths in line widths, without a trailing `0, 0`
    /// pair; empty for a solid entry.
    pub fn lengths(&self) -> &[f32] {
        if self.is_solid() {
            &[]
        } else if self.intervals[2] == 0.0 && self.intervals[3] == 0.0 {
            &self.intervals[..2]
        } else {
            &self.intervals
        }
    }

    /// The whole table as a window starts with it: the built-in patterns,
    /// and solid for every other id.
    pub fn default_table() -> [Self; Self::TABLE_LEN] {
        let mut table = [Self::SOLID; Self::TABLE_LEN];
        table[..Self::BUILT_IN.len()].copy_from_slice(&Self::BUILT_IN);
        table
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_patterns_and_the_solid_entries() {
        let table = DashEntry::default_table();
        assert!(table[0].is_solid() && table[4].is_solid() && table[255].is_solid());
        assert_eq!(table[1].lengths(), &[4.0, 2.0]);
        assert_eq!(table[2].lengths(), &[1.0, 1.0]);
        assert_eq!(table[3].lengths(), &[4.0, 2.0, 1.0, 2.0]);
        assert_eq!(table[3].period(), 9.0);
        let broken = DashEntry {
            intervals: [2.0, -1.0, 0.0, 0.0],
        };
        assert!(broken.is_solid(), "a negative length draws solid");
        assert!(DashEntry::pair(f32::NAN, 1.0).is_solid());
        // As the shader: a finite pattern of 1e30 or more draws solid.
        assert!(DashEntry::pair(1.0e30, 1.0).is_solid());
        assert!(
            DashEntry::pair(f32::MAX, f32::MAX).is_solid(),
            "the sum overflows"
        );
        assert!(!DashEntry::pair(1.0e29, 1.0).is_solid());
        assert_eq!(DashEntry::SOLID.lengths(), &[] as &[f32]);
    }
}
