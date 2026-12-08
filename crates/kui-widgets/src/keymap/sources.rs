//! Sealed cell and value source traits for [`super::Keymap`] and
//! [`super::Legend`].
//!
//! Every dynamic row label, row state, and held-modifier binding accepts
//! [`Lens`] and [`LensAt`] over [`Local`], [`Latest`], [`Shared`], and
//! [`Memo`] (matching [`crate::Label::of`] and `MT-D2 §3.9b`), so owner-window
//! cells and secondary-window mirror cells bind without widget changes.
//!
//! State and modifier reads are typed strictly against [`lane::Paint`], making
//! reads in `Build`, `Measure`, or `Place` a compile-time error.

use kui_core::cells::{Latest, Local, Shared, Words};
use kui_core::input::Modifiers;
use kui_core::layout::{Align2, Size};
use kui_core::phase::{Lens, LensAt, MeasureCx, Memo, PaintCx, Rd, State, TextSize, lane};
use kui_records::Paint;
use kui_text::StyleId;

use crate::label::{LabelSlot, LabelValue, paint_value_in};
use crate::segmented::CopyCell;
use crate::text::{InlineText, Text};

use super::{KEYCAP_CAP, KeymapState};

mod sealed {
    pub trait Sealed {}
}

/// Converts a string slice or [`InlineText<12>`] into a keycap buffer
/// (`<= 12` UTF-8 bytes, truncated on a character boundary if longer). Sealed.
pub trait IntoKeycap: sealed::Sealed {
    /// Produce the inline keycap text.
    #[must_use]
    fn into_keycap(self) -> InlineText<KEYCAP_CAP>;
}

impl sealed::Sealed for InlineText<KEYCAP_CAP> {}
impl IntoKeycap for InlineText<KEYCAP_CAP> {
    #[inline]
    fn into_keycap(self) -> InlineText<KEYCAP_CAP> {
        self
    }
}

impl sealed::Sealed for &str {}
impl IntoKeycap for &str {
    #[inline]
    fn into_keycap(self) -> InlineText<KEYCAP_CAP> {
        InlineText::<KEYCAP_CAP>::from_str_truncating(self)
    }
}

/// Inline modifier-variant text (`Copy + PartialEq`, zero heap allocations)
/// suitable for static rows or [`Memo<ModText<N>>`] / [`Local<ModText<N>>`] /
/// [`Shared<ModText<N>>`] action-text cells.
///
/// Selects its active variant inside `Paint` from the held [`Modifiers`]
/// without re-running `Build` or `Measure`. At `Measure`, its extent is the
/// bounding maximum across `base` and every non-empty modifier variant, so
/// holding a modifier never shifts row layout.
///
/// ```
/// use kui_core::input::Modifiers;
/// use kui_widgets::ModText;
///
/// let label = ModText::<32>::new("Buy @ Bid").shift("Buy @ Ask");
/// assert_eq!(label.select(Modifiers::NONE), "Buy @ Bid");
/// assert_eq!(label.select(Modifiers::SHIFT), "Buy @ Ask");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct ModText<const N: usize = 32> {
    /// Default label drawn when no matching modifier variant is set.
    pub base: InlineText<N>,
    /// Optional label drawn while [`Modifiers::SHIFT`] is held.
    pub shift: InlineText<N>,
    /// Optional label drawn while [`Modifiers::ALT`] is held.
    pub alt: InlineText<N>,
    /// Optional label drawn while [`Modifiers::CONTROL`] is held.
    pub ctrl: InlineText<N>,
    /// Optional label drawn while [`Modifiers::SUPER`] is held.
    pub super_key: InlineText<N>,
}

impl<const N: usize> ModText<N> {
    /// Create modifier-variant text with `base` as the unmodified label.
    #[must_use]
    pub fn new(base: &str) -> Self {
        Self {
            base: InlineText::<N>::from_str_truncating(base),
            shift: InlineText::new(),
            alt: InlineText::new(),
            ctrl: InlineText::new(),
            super_key: InlineText::new(),
        }
    }

    /// Set the label shown while [`Modifiers::SHIFT`] is held.
    #[must_use]
    pub fn shift(mut self, text: &str) -> Self {
        self.shift = InlineText::<N>::from_str_truncating(text);
        self
    }

    /// Set the label shown while [`Modifiers::ALT`] is held.
    #[must_use]
    pub fn alt(mut self, text: &str) -> Self {
        self.alt = InlineText::<N>::from_str_truncating(text);
        self
    }

    /// Set the label shown while [`Modifiers::CONTROL`] is held.
    #[must_use]
    pub fn ctrl(mut self, text: &str) -> Self {
        self.ctrl = InlineText::<N>::from_str_truncating(text);
        self
    }

    /// Set the label shown while [`Modifiers::SUPER`] is held.
    #[must_use]
    pub fn super_key(mut self, text: &str) -> Self {
        self.super_key = InlineText::<N>::from_str_truncating(text);
        self
    }

    /// Choose the variant matching `mods`, falling back to [`Self::base`].
    #[must_use]
    pub fn select(&self, mods: Modifiers) -> &str {
        if !self.super_key.is_empty() && mods.contains(Modifiers::SUPER) {
            self.super_key.as_str()
        } else if !self.ctrl.is_empty() && mods.contains(Modifiers::CONTROL) {
            self.ctrl.as_str()
        } else if !self.alt.is_empty() && mods.contains(Modifiers::ALT) {
            self.alt.as_str()
        } else if !self.shift.is_empty() && mods.contains(Modifiers::SHIFT) {
            self.shift.as_str()
        } else {
            self.base.as_str()
        }
    }

    /// Maximum byte length across `base` and all configured variants.
    #[must_use]
    pub const fn max_len(&self) -> usize {
        let mut m = self.base.len();
        if self.shift.len() > m {
            m = self.shift.len();
        }
        if self.alt.len() > m {
            m = self.alt.len();
        }
        if self.ctrl.len() > m {
            m = self.ctrl.len();
        }
        if self.super_key.len() > m {
            m = self.super_key.len();
        }
        m
    }

    /// Whether any modifier-specific variant is populated.
    #[must_use]
    pub const fn has_variants(&self) -> bool {
        !self.shift.is_empty()
            || !self.alt.is_empty()
            || !self.ctrl.is_empty()
            || !self.super_key.is_empty()
    }
}

/// A value that can be measured and painted as a [`super::KeymapRow`] label.
///
/// Automatically implemented for every [`LabelValue`] (modifier-invariant) and
/// for [`ModText`] (modifier-sensitive in `Paint`).
pub trait KeymapLabelValue: 'static {
    /// Default glyph reserve count when neither the row nor container sets one.
    const DEFAULT_RESERVE: u32;
    /// Whether this value's painted text depends on held [`Modifiers`].
    const MOD_SENSITIVE: bool = false;

    /// Measure the label's bounding text size in `style`.
    fn measure_keymap(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize;

    /// Paint the label at `at` for held `mods`, aligned by `align` with
    /// `paint`: in `slot` when it has one (a row's `label_chars`), as a
    /// [`crate::Label::fixed_chars`] value draws, so a value that does not
    /// fit draws the slot's overflow mark instead of spilling past it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the paint call's own arguments plus modifiers and the slot"
    )]
    fn paint_keymap(
        &self,
        mods: Modifiers,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    );
}

impl<T: LabelValue> KeymapLabelValue for T {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;
    const MOD_SENSITIVE: bool = false;

    #[inline]
    fn measure_keymap(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        self.measure_value(cx, style)
    }

    #[inline]
    fn paint_keymap(
        &self,
        _mods: Modifiers,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        paint_value_in(self, cx, at, style, align, paint, slot);
    }
}

impl<const N: usize> KeymapLabelValue for ModText<N> {
    const DEFAULT_RESERVE: u32 = if N > u32::MAX as usize {
        u32::MAX
    } else {
        #[expect(clippy::cast_possible_truncation, reason = "bounded by u32::MAX")]
        {
            N as u32
        }
    };
    const MOD_SENSITIVE: bool = true;

    fn measure_keymap(&self, cx: &mut MeasureCx<'_>, style: StyleId) -> TextSize {
        let mut best = cx.text(self.base.as_str(), style);
        for alt in [
            self.shift.as_str(),
            self.alt.as_str(),
            self.ctrl.as_str(),
            self.super_key.as_str(),
        ] {
            if !alt.is_empty() {
                let m = cx.text(alt, style);
                best.size = Size::new(
                    best.size.width.max(m.size.width),
                    best.size.height.max(m.size.height),
                );
                if best.first_baseline.is_none() {
                    best.first_baseline = m.first_baseline;
                }
            }
        }
        best
    }

    fn paint_keymap(
        &self,
        mods: Modifiers,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        let s = self.select(mods);
        if !s.is_empty() {
            if slot.chars == 0 {
                cx.text_str(at, s, style, align, paint);
            } else {
                slot.paint_text(cx, at, s, style, align, paint);
            }
        }
    }
}

/// A cell field inside a [`State`] struct readable as a keymap row label:
/// [`Local`], [`Latest`], [`Shared`], or [`Memo`]. Sealed.
pub trait KeymapLabelCell: sealed::Sealed + 'static {
    /// Default glyph reserve for this cell's value type.
    const DEFAULT_RESERVE: u32;
    /// Whether this cell's value varies with held [`Modifiers`].
    const MOD_SENSITIVE: bool;

    /// Measure the cell's value in `Measure`.
    #[doc(hidden)]
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the cell's value in `Paint`, in `slot` when it has one.
    #[doc(hidden)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the paint call's own arguments plus modifiers and read handle"
    )]
    fn paint_cell(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    );
}

impl<T: KeymapLabelValue> sealed::Sealed for Local<T> {}
impl<T: KeymapLabelValue> KeymapLabelCell for Local<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;
    const MOD_SENSITIVE: bool = T::MOD_SENSITIVE;

    #[inline]
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.local(self).measure_keymap(cx, style)
    }

    #[inline]
    fn paint_cell(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.local(self)
            .paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

impl<T: KeymapLabelValue + Words> sealed::Sealed for Latest<T> {}
impl<T: KeymapLabelValue + Words> KeymapLabelCell for Latest<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;
    const MOD_SENSITIVE: bool = T::MOD_SENSITIVE;

    #[inline]
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.latest(self).measure_keymap(cx, style)
    }

    #[inline]
    fn paint_cell(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.latest(self)
            .paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

impl<T: KeymapLabelValue + Send + Sync> sealed::Sealed for Shared<T> {}
impl<T: KeymapLabelValue + Send + Sync> KeymapLabelCell for Shared<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;
    const MOD_SENSITIVE: bool = T::MOD_SENSITIVE;

    #[inline]
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.shared(self).measure_keymap(cx, style)
    }

    #[inline]
    fn paint_cell(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.shared(self)
            .paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

impl<T: KeymapLabelValue> sealed::Sealed for Memo<T> {}
impl<T: KeymapLabelValue> KeymapLabelCell for Memo<T> {
    const DEFAULT_RESERVE: u32 = T::DEFAULT_RESERVE;
    const MOD_SENSITIVE: bool = T::MOD_SENSITIVE;

    #[inline]
    fn measure_cell(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.memo(self).measure_keymap(cx, style)
    }

    #[inline]
    fn paint_cell(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.memo(self)
            .paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

/// Where a [`super::KeymapRow`] obtains its label in `Measure` and `Paint`.
///
/// Accepts static [`Text`], static [`ModText`], a cell [`Lens`] or [`LensAt`]
/// over [`Local`]/[`Latest`]/[`Shared`]/[`Memo`], or a bare [`Memo`]. Sealed.
pub trait KeymapLabelSource: sealed::Sealed + Clone + PartialEq + Send + Sync + 'static {
    /// Whether this source reads held [`Modifiers`] during `Paint`.
    const MOD_SENSITIVE: bool;

    /// Suggested glyph reserve for this source.
    #[doc(hidden)]
    fn reserve_hint(&self) -> u32;

    /// Measure the source's text in `style`.
    #[doc(hidden)]
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize;

    /// Paint the source's text in `style` for held `mods`, in `slot` when it
    /// has one.
    #[doc(hidden)]
    #[expect(
        clippy::too_many_arguments,
        reason = "the paint call's own arguments plus modifiers and read handle"
    )]
    fn paint_source(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    );
}

impl sealed::Sealed for Text {}
impl KeymapLabelSource for Text {
    const MOD_SENSITIVE: bool = false;

    #[inline]
    fn reserve_hint(&self) -> u32 {
        u32::try_from(self.len()).unwrap_or(u32::MAX)
    }

    #[inline]
    fn measure_source(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        self.measure_keymap(cx, style)
    }

    #[inline]
    fn paint_source(
        &self,
        mods: Modifiers,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

impl<const N: usize> sealed::Sealed for ModText<N> {}
impl<const N: usize> KeymapLabelSource for ModText<N> {
    const MOD_SENSITIVE: bool = true;

    #[inline]
    fn reserve_hint(&self) -> u32 {
        u32::try_from(self.max_len()).unwrap_or(u32::MAX)
    }

    #[inline]
    fn measure_source(
        &self,
        _rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        self.measure_keymap(cx, style)
    }

    #[inline]
    fn paint_source(
        &self,
        mods: Modifiers,
        _rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.paint_keymap(mods, cx, at, style, align, paint, slot);
    }
}

impl<S, C> sealed::Sealed for Lens<S, C> {}
impl<S, C> sealed::Sealed for LensAt<S, C> {}

impl<S: State, C: KeymapLabelCell> KeymapLabelSource for Lens<S, C> {
    const MOD_SENSITIVE: bool = C::MOD_SENSITIVE;

    #[inline]
    fn reserve_hint(&self) -> u32 {
        C::DEFAULT_RESERVE
    }

    #[inline]
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.field(*self).measure_cell(rd, cx, style)
    }

    #[inline]
    fn paint_source(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.field(*self)
            .paint_cell(mods, rd, cx, at, style, align, paint, slot);
    }
}

impl<S: State, C: KeymapLabelCell> KeymapLabelSource for LensAt<S, C> {
    const MOD_SENSITIVE: bool = C::MOD_SENSITIVE;

    #[inline]
    fn reserve_hint(&self) -> u32 {
        C::DEFAULT_RESERVE
    }

    #[inline]
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        rd.field_at(*self).measure_cell(rd, cx, style)
    }

    #[inline]
    fn paint_source(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        rd.field_at(*self)
            .paint_cell(mods, rd, cx, at, style, align, paint, slot);
    }
}

impl<T: KeymapLabelValue> KeymapLabelSource for Memo<T> {
    const MOD_SENSITIVE: bool = T::MOD_SENSITIVE;

    #[inline]
    fn reserve_hint(&self) -> u32 {
        T::DEFAULT_RESERVE
    }

    #[inline]
    fn measure_source(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        style: StyleId,
    ) -> TextSize {
        self.measure_cell(rd, cx, style)
    }

    #[inline]
    fn paint_source(
        &self,
        mods: Modifiers,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        at: [f32; 2],
        style: StyleId,
        align: Align2,
        paint: Paint,
        slot: LabelSlot,
    ) {
        self.paint_cell(mods, rd, cx, at, style, align, paint, slot);
    }
}

/// A cell field carrying [`KeymapState`]: [`Local`], [`Latest`], [`Shared`], or
/// [`Memo`]. Sealed.
pub trait KeymapStateCell: sealed::Sealed + 'static {
    /// Tracked read in `Paint` only.
    #[doc(hidden)]
    fn read_state_cell(&self, rd: &Rd<'_, lane::Paint>) -> KeymapState;
}

impl KeymapStateCell for Local<KeymapState> {
    #[inline]
    fn read_state_cell(&self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        *rd.local(self)
    }
}

impl KeymapStateCell for Latest<KeymapState> {
    #[inline]
    fn read_state_cell(&self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        rd.latest(self)
    }
}

impl KeymapStateCell for Shared<KeymapState> {
    #[inline]
    fn read_state_cell(&self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        *rd.shared(self)
    }
}

impl KeymapStateCell for Memo<KeymapState> {
    #[inline]
    fn read_state_cell(&self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        *rd.memo(self)
    }
}

impl sealed::Sealed for Local<KeymapState> {}
impl sealed::Sealed for Latest<KeymapState> {}
impl sealed::Sealed for Shared<KeymapState> {}
impl sealed::Sealed for Memo<KeymapState> {}

/// Where a [`super::KeymapRow`] reads its visual [`KeymapState`] in `Paint`.
///
/// Accepts a static [`KeymapState`], a [`Lens`] or [`LensAt`] over
/// [`Local`]/[`Latest`]/[`Shared`]/[`Memo`], or a bare [`Memo<KeymapState>`].
/// Sealed.
pub trait KeymapStateSource: sealed::Sealed + Copy + PartialEq + Send + Sync + 'static {
    /// Read the row's current state in `Paint`.
    #[doc(hidden)]
    fn read_state(self, rd: &Rd<'_, lane::Paint>) -> KeymapState;
}

impl sealed::Sealed for KeymapState {}
impl KeymapStateSource for KeymapState {
    #[inline]
    fn read_state(self, _rd: &Rd<'_, lane::Paint>) -> KeymapState {
        self
    }
}

impl<S: State, C: KeymapStateCell> KeymapStateSource for Lens<S, C> {
    #[inline]
    fn read_state(self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        rd.field(self).read_state_cell(rd)
    }
}

impl<S: State, C: KeymapStateCell> KeymapStateSource for LensAt<S, C> {
    #[inline]
    fn read_state(self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        rd.field_at(self).read_state_cell(rd)
    }
}

impl KeymapStateSource for Memo<KeymapState> {
    #[inline]
    fn read_state(self, rd: &Rd<'_, lane::Paint>) -> KeymapState {
        *rd.memo(&self)
    }
}

/// Where [`super::Keymap`] or [`super::Legend`] reads held [`Modifiers`] in
/// `Paint`.
///
/// Accepts `()` (none), static [`Modifiers`], a [`Lens`] or [`LensAt`] over
/// [`Local<Modifiers>`] / [`Latest<Modifiers>`] / [`Shared<Modifiers>`], or a
/// [`Memo<Modifiers>`]. Sealed.
pub trait ModifiersSource: sealed::Sealed + Copy + PartialEq + Send + 'static {
    /// Read the currently held modifiers in `Paint`.
    #[doc(hidden)]
    fn read_modifiers(self, rd: &Rd<'_, lane::Paint>) -> Modifiers;
}

impl sealed::Sealed for () {}
impl ModifiersSource for () {
    #[inline]
    fn read_modifiers(self, _rd: &Rd<'_, lane::Paint>) -> Modifiers {
        Modifiers::NONE
    }
}

impl sealed::Sealed for Modifiers {}
impl ModifiersSource for Modifiers {
    #[inline]
    fn read_modifiers(self, _rd: &Rd<'_, lane::Paint>) -> Modifiers {
        self
    }
}

impl<S: State, C: CopyCell<Modifiers>> ModifiersSource for Lens<S, C> {
    #[inline]
    fn read_modifiers(self, rd: &Rd<'_, lane::Paint>) -> Modifiers {
        rd.field(self).read(rd)
    }
}

impl<S: State, C: CopyCell<Modifiers>> ModifiersSource for LensAt<S, C> {
    #[inline]
    fn read_modifiers(self, rd: &Rd<'_, lane::Paint>) -> Modifiers {
        rd.field_at(self).read(rd)
    }
}

impl sealed::Sealed for Memo<Modifiers> {}
impl ModifiersSource for Memo<Modifiers> {
    #[inline]
    fn read_modifiers(self, rd: &Rd<'_, lane::Paint>) -> Modifiers {
        *rd.memo(&self)
    }
}
