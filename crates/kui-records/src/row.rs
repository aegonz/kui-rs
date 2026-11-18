//! Property rows: what a record's `row` field points at.
//!
//! The app thread sends **local rows** in the delta: each is relative to
//! its parent row. The drawing thread resolves them into **resolved rows**
//! (the world transform to device pixels, the opacity product and the
//! clip) and is the only writer of the resolved table the GPU reads. A
//! scroll or a pan is one local-row write and no record write.
//!
//! Affines are 2×3, stored as three columns `[a, b], [c, d], [tx, ty]`:
//! `x' = a·x + c·y + tx`, `y' = b·x + d·y + ty`, which is WGSL's
//! `mat3x2<f32>` times `vec3(x, y, 1.0)`.

use std::mem::offset_of;

use bytemuck::{Pod, Zeroable};

use crate::handles::RowIndex;

/// How a local row's `parent` word encodes "no parent".
pub const NO_PARENT: u32 = u32::MAX;

/// The identity affine.
const IDENTITY: [[f32; 2]; 3] = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

/// What a local row holds.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RowKind {
    /// A transform.
    Affine = 0,
    /// A scroll offset, as a translation.
    Scroll = 1,
    /// An opacity.
    Opacity = 2,
    /// A clip shape.
    Clip = 3,
    /// Parameters only.
    Params = 4,
    /// An anchor to another row.
    Anchor = 5,
}

/// A local property row, 64 bytes, as the app thread writes it.
///
/// It crosses in the delta and is read on the CPU by the drawing thread's
/// resolve; no shader reads it, so it has no WGSL declaration. Its
/// alignment is 8, which makes a [`crate::RowWrite`] 72 bytes.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `parent` | the parent row's `PropId` index, or [`NO_PARENT`] |
/// | 4 | `kind` | a [`RowKind`] |
/// | 8 | `affine` | 2×3 affine relative to the parent |
/// | 32 | `opacity` | multiplied into the parent's |
/// | 36 | `clip` | the clip shape's index, or [`RowLocal::NO_CLIP`] |
/// | 40 | `params` | four parameters |
/// | 56 | (reserved) | 8 bytes for a later animation curve; 0 |
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct RowLocal {
    /// The parent row's index, or [`NO_PARENT`]; set only from a
    /// [`RowIndex`], so it always fits in 24 bits or is `NO_PARENT`.
    pub(crate) parent: u32,
    /// The row's [`RowKind`] as a `u32`.
    pub kind: u32,
    /// The affine relative to the parent, as three columns.
    pub affine: [[f32; 2]; 3],
    /// The opacity, multiplied into the parent's.
    pub opacity: f32,
    /// The clip shape's index, or [`RowLocal::NO_CLIP`].
    pub clip: u32,
    /// Four parameters.
    pub params: [f32; 4],
    pub(crate) curve: [u32; 2],
}

impl RowLocal {
    /// `clip` when the row adds no clip.
    pub const NO_CLIP: u32 = u32::MAX;

    /// A row of `kind` under `parent` (`None`: a root) with the identity
    /// affine, opacity 1, no clip and zero parameters.
    pub const fn new(parent: Option<RowIndex>, kind: RowKind) -> Self {
        Self {
            parent: match parent {
                Some(row) => row.get(),
                None => NO_PARENT,
            },
            kind: kind as u32,
            affine: IDENTITY,
            opacity: 1.0,
            clip: Self::NO_CLIP,
            params: [0.0; 4],
            curve: [0; 2],
        }
    }

    /// The same row with `affine`.
    pub const fn with_affine(mut self, affine: [[f32; 2]; 3]) -> Self {
        self.affine = affine;
        self
    }

    /// The same row translated by `dx, dy` (replacing its translation).
    pub const fn with_translation(mut self, dx: f32, dy: f32) -> Self {
        self.affine[2] = [dx, dy];
        self
    }

    /// The parent row, or `None` for a root.
    pub const fn parent(&self) -> Option<RowIndex> {
        if self.parent == NO_PARENT {
            None
        } else {
            Some(RowIndex::from_trusted(self.parent))
        }
    }

    /// The row's kind, or `None` for a value no kind has.
    pub const fn row_kind(&self) -> Option<RowKind> {
        Some(match self.kind {
            0 => RowKind::Affine,
            1 => RowKind::Scroll,
            2 => RowKind::Opacity,
            3 => RowKind::Clip,
            4 => RowKind::Params,
            5 => RowKind::Anchor,
            _ => return None,
        })
    }
}

/// A resolved row, 64 bytes, alignment 16, bound for every kind's shaders
/// and written only by the drawing thread. The first 48 bytes are fixed;
/// `flags` and the reserved tail may still be given meanings.
///
/// | Offset | Field | Meaning |
/// |---|---|---|
/// | 0 | `affine` | world affine to device pixels |
/// | 24 | `opacity` | the opacity product |
/// | 28 | `clip` | the clip table index |
/// | 32 | `clip_box` | device-space clip box x0, y0, x1, y1 |
/// | 48 | `flags` | not yet assigned; 0 |
/// | 52 | (reserved) | 12 bytes; 0 |
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Default, Pod, Zeroable)]
pub struct RowResolved {
    /// The world affine to device pixels, as three columns.
    pub affine: [[f32; 2]; 3],
    /// The product of the opacities up the row tree.
    pub opacity: f32,
    /// The clip table index.
    pub clip: u32,
    /// The device-space clip box x0, y0, x1, y1.
    pub clip_box: [f32; 4],
    /// Not yet assigned; 0.
    pub flags: u32,
    pub(crate) reserved: [u32; 3],
}

impl RowResolved {
    /// The resolved row for `affine`, `opacity`, `clip` and `clip_box`.
    pub const fn new(affine: [[f32; 2]; 3], opacity: f32, clip: u32, clip_box: [f32; 4]) -> Self {
        Self {
            affine,
            opacity,
            clip,
            clip_box,
            flags: 0,
            reserved: [0; 3],
        }
    }

    /// The clip box of a row with no clip: ±2^24 device pixels on each
    /// axis. GPU data holds no infinities (shaders may assume none), and
    /// 2^24 is far past any surface yet exactly representable in f32, so
    /// `x1 - x0` and products of it stay finite.
    pub const UNCLIPPED_BOX: [f32; 4] = [-16_777_216.0, -16_777_216.0, 16_777_216.0, 16_777_216.0];

    /// The identity row: no transform, opacity 1, no clip, and
    /// [`RowResolved::UNCLIPPED_BOX`].
    pub const IDENTITY: Self = Self::new(IDENTITY, 1.0, RowLocal::NO_CLIP, Self::UNCLIPPED_BOX);
}

const _: () = {
    assert!(size_of::<RowLocal>() == 64);
    assert!(size_of::<RowResolved>() == 64);
    assert!(align_of::<RowResolved>() == 16);
    // The fixed first 48 bytes of the resolved row.
    assert!(offset_of!(RowResolved, affine) == 0);
    assert!(offset_of!(RowResolved, opacity) == 24);
    assert!(offset_of!(RowResolved, clip) == 28);
    assert!(offset_of!(RowResolved, clip_box) == 32);
    assert!(offset_of!(RowResolved, flags) == 48);
    assert!(offset_of!(RowLocal, affine) == 8);
    assert!(offset_of!(RowLocal, params) == 40);
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identity_row_holds_only_finite_values() {
        let row = RowResolved::IDENTITY;
        let floats = row
            .affine
            .iter()
            .flatten()
            .chain(&row.clip_box)
            .chain([&row.opacity]);
        for value in floats {
            assert!(value.is_finite(), "{value}");
        }
        let [x0, y0, x1, y1] = row.clip_box;
        assert!(((x1 - x0) * (y1 - y0)).is_finite());
    }
}
