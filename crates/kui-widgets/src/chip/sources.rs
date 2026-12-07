//! Sealed reactive value and tone source traits for [`super::Chip`] and
//! [`super::Led`].
//!
//! Every source reads exclusively in `Paint` (`0` Build, `0` Measure, `0`
//! Place) and accepts `Local` and `Shared` cells via [`Lens`] and [`LensAt`]
//! so owner and mirror windows bind without widget changes.

use kui_core::cells::{Local, Shared};
use kui_core::phase::{Lens, LensAt, Rd, State, lane};

use crate::theme::Tone;

mod sealed {
    pub trait Sealed {}
}

/// Live value of a status [`super::Chip`]: a static-word index and semantic
/// [`Tone`] (`RD:658`).
///
/// Stored in a state cell (`Local<ChipValue>` or `Shared<ChipValue>`) and read
/// strictly in `Paint` so status changes never trigger Build, Measure, or
/// Place.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct ChipValue {
    /// Index into the chip's static word slice.
    pub word: u8,
    /// Semantic tone selecting the face finish (`Tone::finish`) and ink.
    pub tone: Tone,
}

impl ChipValue {
    /// Construct a chip value from static-word index `word` and semantic `tone`.
    #[must_use]
    pub const fn new(word: u8, tone: Tone) -> Self {
        Self { word, tone }
    }
}

/// A cell holding a [`ChipValue`] (`Local<ChipValue>` or `Shared<ChipValue>`),
/// read in `Paint` only. Sealed.
pub trait ChipCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_chip_cell(&self, rd: &Rd<'_, lane::Paint>) -> ChipValue;
}

impl sealed::Sealed for Local<ChipValue> {}
impl ChipCell for Local<ChipValue> {
    #[inline]
    fn read_chip_cell(&self, rd: &Rd<'_, lane::Paint>) -> ChipValue {
        *rd.local(self)
    }
}

impl sealed::Sealed for Shared<ChipValue> {}
impl ChipCell for Shared<ChipValue> {
    #[inline]
    fn read_chip_cell(&self, rd: &Rd<'_, lane::Paint>) -> ChipValue {
        *rd.shared(self)
    }
}

/// A source for [`super::Chip`]: a static [`ChipValue`], or a [`Lens`] /
/// [`LensAt`] over `Local<ChipValue>` or `Shared<ChipValue>`. Sealed.
pub trait ChipSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_chip(self, rd: &Rd<'_, lane::Paint>) -> ChipValue;
}

impl sealed::Sealed for ChipValue {}
impl ChipSource for ChipValue {
    #[inline]
    fn read_chip(self, _rd: &Rd<'_, lane::Paint>) -> ChipValue {
        self
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S: State, C: ChipCell> ChipSource for Lens<S, C> {
    #[inline]
    fn read_chip(self, rd: &Rd<'_, lane::Paint>) -> ChipValue {
        rd.field(self).read_chip_cell(rd)
    }
}

impl<S, C> sealed::Sealed for LensAt<S, C> {}
impl<S: State, C: ChipCell> ChipSource for LensAt<S, C> {
    #[inline]
    fn read_chip(self, rd: &Rd<'_, lane::Paint>) -> ChipValue {
        rd.field_at(self).read_chip_cell(rd)
    }
}

/// A cell providing a semantic [`Tone`] (`Local`/`Shared` over [`Tone`] or
/// [`ChipValue`]), read in `Paint` only. Sealed.
pub trait ToneCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_tone_cell(&self, rd: &Rd<'_, lane::Paint>) -> Tone;
}

impl sealed::Sealed for Local<Tone> {}
impl ToneCell for Local<Tone> {
    #[inline]
    fn read_tone_cell(&self, rd: &Rd<'_, lane::Paint>) -> Tone {
        *rd.local(self)
    }
}

impl sealed::Sealed for Shared<Tone> {}
impl ToneCell for Shared<Tone> {
    #[inline]
    fn read_tone_cell(&self, rd: &Rd<'_, lane::Paint>) -> Tone {
        *rd.shared(self)
    }
}

impl ToneCell for Local<ChipValue> {
    #[inline]
    fn read_tone_cell(&self, rd: &Rd<'_, lane::Paint>) -> Tone {
        rd.local(self).tone
    }
}

impl ToneCell for Shared<ChipValue> {
    #[inline]
    fn read_tone_cell(&self, rd: &Rd<'_, lane::Paint>) -> Tone {
        rd.shared(self).tone
    }
}

/// A source for semantic [`Tone`] used by [`super::Led`] and
/// [`crate::Readout`]: a static [`Tone`], [`ChipValue`], or a [`Lens`] /
/// [`LensAt`] over `Local`/`Shared` of [`Tone`] or [`ChipValue`]. Sealed.
pub trait ToneSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Tracked read in `Paint`.
    #[doc(hidden)]
    fn read_tone(self, rd: &Rd<'_, lane::Paint>) -> Tone;
}

impl sealed::Sealed for Tone {}
impl ToneSource for Tone {
    #[inline]
    fn read_tone(self, _rd: &Rd<'_, lane::Paint>) -> Tone {
        self
    }
}

impl ToneSource for ChipValue {
    #[inline]
    fn read_tone(self, _rd: &Rd<'_, lane::Paint>) -> Tone {
        self.tone
    }
}

impl<S: State, C: ToneCell> ToneSource for Lens<S, C> {
    #[inline]
    fn read_tone(self, rd: &Rd<'_, lane::Paint>) -> Tone {
        rd.field(self).read_tone_cell(rd)
    }
}

impl<S: State, C: ToneCell> ToneSource for LensAt<S, C> {
    #[inline]
    fn read_tone(self, rd: &Rd<'_, lane::Paint>) -> Tone {
        rd.field_at(self).read_tone_cell(rd)
    }
}
