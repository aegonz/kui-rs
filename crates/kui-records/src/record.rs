//! Kind ids and the trait every record kind implements.

use bytemuck::Pod;

/// Which record kind a run holds. Each kind is one storage array on the
/// GPU and one pipeline. Ids are fixed and never reused; 8 to 15 are
/// reserved for kinds not yet designed.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum KindId {
    /// [`crate::QuadRec`]: rounded, bordered and shadowed rects.
    Quad = 0,
    /// [`crate::LineRec`]: anti-aliased segments with caps and dashes.
    Line = 1,
    /// [`crate::GlyphRec`]: atlas glyphs.
    Glyph = 2,
    /// [`crate::SpriteRec`]: mask or RGBA icons.
    Sprite = 3,
    /// [`crate::ImageRec`]: images with a source rect.
    Image = 4,
    /// [`crate::EffectRec`]: blur and backdrop markers.
    Effect = 5,
    /// [`crate::SeriesDrawRec`]: sixteen device columns of a series range.
    SeriesDraw = 6,
    /// [`crate::EmitterRec`]: closed-form overlay-band burst or ring emitter.
    Emitter = 7,
}

impl KindId {
    /// How many kind ids exist, the reserved ones included. Tables indexed
    /// by kind can be this long.
    pub const CAPACITY: usize = 16;

    /// Every kind defined so far, in id order.
    pub const ALL: [Self; 8] = [
        Self::Quad,
        Self::Line,
        Self::Glyph,
        Self::Sprite,
        Self::Image,
        Self::Effect,
        Self::SeriesDraw,
        Self::Emitter,
    ];

    /// The size in bytes of one record of this kind.
    #[inline]
    pub const fn record_size(self) -> usize {
        match self {
            Self::Quad | Self::Image | Self::SeriesDraw => 48,
            Self::Emitter => 64,
            Self::Line | Self::Glyph | Self::Sprite | Self::Effect => 32,
        }
    }
}

mod sealed {
    pub trait Sealed {}
}

/// A record kind: plain data in the GPU's layout, a multiple of 16 bytes
/// with alignment 16, ending in `row: u32, flags: u32`.
///
/// Sealed: the kinds are the table in [`KindId`], and the delta's arena
/// relies on every record being 16-aligned and a multiple of 16 bytes.
pub trait Record: Pod + sealed::Sealed {
    /// The record's kind.
    const KIND: KindId;
    /// `size_of::<Self>()`, also the `min_binding_size` of the kind's
    /// storage binding.
    const SIZE: usize = Self::KIND.record_size();

    /// The resolved-row index the record is drawn with.
    fn row(&self) -> u32;
}

macro_rules! record_kind {
    ($ty:ty, $kind:ident) => {
        impl sealed::Sealed for $ty {}
        impl Record for $ty {
            const KIND: KindId = KindId::$kind;

            fn row(&self) -> u32 {
                self.row
            }
        }
        const _: () = {
            assert!(size_of::<$ty>() == KindId::$kind.record_size());
            assert!(align_of::<$ty>() == 16);
            assert!(size_of::<$ty>() % 16 == 0);
            assert!(std::mem::offset_of!($ty, row) == size_of::<$ty>() - 8);
            assert!(std::mem::offset_of!($ty, flags) == size_of::<$ty>() - 4);
        };
    };
}

record_kind!(crate::QuadRec, Quad);
record_kind!(crate::LineRec, Line);
record_kind!(crate::GlyphRec, Glyph);
record_kind!(crate::SpriteRec, Sprite);
record_kind!(crate::ImageRec, Image);
record_kind!(crate::EffectRec, Effect);
record_kind!(crate::SeriesDrawRec, SeriesDraw);
record_kind!(crate::EmitterRec, Emitter);
