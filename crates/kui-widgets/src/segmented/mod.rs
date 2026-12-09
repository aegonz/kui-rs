//! Segmented controls ([`Segmented`]) and keycap hints ([`Hint`]).
//!
//! [`Segmented`] presents a compact row of mutually exclusive (or momentary)
//! choices backed by window-scoped state cells (`Local`, `Latest`, or `Shared`,
//! bound through a [`Lens`](kui_core::phase::Lens) or
//! [`LensAt`](kui_core::phase::LensAt)) and themed exclusively through
//! [`Part::SEGMENT_GROUP`], [`Part::GROUP_SEGMENT`], [`Part::SEGMENT_RING`],
//! [`Part::HINT`], [`Part::STRIP`], [`Part::STRIP_SEGMENT`], and
//! [`Part::STRIP_KEY`]:
//!
//! - **Live updates in Paint only:** selection index, blocked mask, and
//!   disabled mask cells are read in Paint (never Build, Measure, or Place), so
//!   a toggle flip repaints one control with `0` Build, `0` Measure, `0` Place,
//!   and `0` allocations.
//! - **Cell-backed labels and count:** [`Seg::of`] reads label cells in Paint;
//!   with [`Segmented::chars`], every segment reserves `n` tabular characters
//!   at mount so live label changes run `0` Measure and repaint only that
//!   segment. [`Segmented::count_of`] adds or removes preset segments in one
//!   Place and `0` Build; [`Segmented::custom`] shows an extra trailing segment
//!   only while the selection equals [`CUSTOM_INDEX`].
//! - **Tracked per-segment position (`MT-D6 §5`):** each segment reads its
//!   `(Position, Axis)` and narrow-tier layout facts from its own slot cell in
//!   [`SegmentedState`], written via [`kui_core::phase::PlaceCx::update`] in
//!   Place. Appending or removing the last segment repaints only the segments
//!   whose position changed plus the appended one.
//! - **Keyboard & pointer input:** one Tab stop per control; clicking a segment
//!   selects it without stealing keyboard focus; `←`/`→` and `Home`/`End` move
//!   selection when focused and draw [`Part::SEGMENT_RING`] flush on the focused
//!   segment (never an outer ring on the group); a blocked segment still takes
//!   a press and fires `on_change` with its index while keeping the prior
//!   selection.
//! - **Standalone & embedded keycap hints:** [`Hint`] draws [`Part::HINT`] (in
//!   [`State::Disabled`](crate::State::Disabled) when its action is disabled),
//!   and cell updates repaint only the hint.

mod group;
mod hint;
mod sources;
mod strip;

use kui_core::cells::Local;
use kui_core::layout::Axis;
use kui_core::phase::StateCx;

use crate::feel::Position;

pub(crate) use group::HINT_GAP;
pub use group::{GroupSegmentBody, Seg, Segmented, SegmentedBody};
pub(crate) use hint::zeros_num;
pub use hint::{Hint, HintBody};
pub use sources::{
    BoolSource, CopyCell, CountSource, CustomSeg, HintList, IndexSource, MaskSource, OnSelect,
    SegmentedStore,
};
pub use strip::StripPageKeyBody;

/// Maximum number of preset segments supported by one [`Segmented`] control
/// (matching the 32-bit [`Segmented::blocked`] and [`Segmented::disabled`]
/// masks; `Variant::Group` typically uses 2–8).
pub const MAX_SEGMENTS: usize = 32;

/// Selection sentinel indicating that the app holds a typed/custom value rather
/// than one of the preset indices (`0..count`).
///
/// When [`Segmented::custom`] is configured, the custom segment is shown and
/// drawn in [`State::Selected`](crate::State::Selected) only while the
/// selection cell equals `CUSTOM_INDEX`.
pub const CUSTOM_INDEX: u8 = u8::MAX;

/// Slot index inside [`SegmentedState::slots`] reserved for the optional
/// trailing custom segment.
pub(crate) const CUSTOM_SLOT: usize = MAX_SEGMENTS;

/// Total tracked slot cells inside [`SegmentedState`] (`0..MAX_SEGMENTS` for
/// presets plus [`CUSTOM_SLOT`]).
pub(crate) const MAX_SLOTS: usize = MAX_SEGMENTS + 1;

/// Visual presentation variant of [`Segmented`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Variant {
    /// Raised cushion shell ([`Part::SEGMENT_GROUP`](crate::Part::SEGMENT_GROUP)
    /// + [`Part::GROUP_SEGMENT`](crate::Part::GROUP_SEGMENT)).
    #[default]
    Group,
    /// Flat windowed strip ([`Part::STRIP`](crate::Part::STRIP) +
    /// [`Part::STRIP_SEGMENT`](crate::Part::STRIP_SEGMENT) +
    /// [`Part::STRIP_KEY`](crate::Part::STRIP_KEY)) that overflows by windowing
    /// with `‹`/`›` page keys and never captures the scroll wheel.
    Strip,
}

/// Per-segment layout facts written by [`SegmentedBody`]'s `Place` and read
/// by that segment's `Paint`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SlotLayout {
    pub(crate) position: Position,
    pub(crate) axis: Axis,
    pub(crate) short: bool,
    pub(crate) hint_w: f32,
}

impl Default for SlotLayout {
    fn default() -> Self {
        Self {
            position: Position::Only,
            axis: Axis::Row,
            short: false,
            hint_w: 0.0,
        }
    }
}

/// Keyboard focus state of a [`Segmented`] control.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FocusState {
    /// Whether the keyboard focus ring ([`Part::SEGMENT_RING`](crate::Part::SEGMENT_RING))
    /// is currently visible.
    pub(crate) visible: bool,
    /// Active focused segment index (`0..count` or [`CUSTOM_INDEX`]), used in
    /// momentary mode and as fallback when the selection is out of range.
    pub(crate) slot: u8,
}

/// Requested window start written by `‹`/`›` page keys and keyboard navigation
/// in `Event`, and read by [`SegmentedBody`]'s `Measure`.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StripAnchor {
    /// Requested first visible segment ordinal (`0..total`).
    pub(crate) start: u8,
    /// When `true`, `start` was explicitly paged via `‹`/`›` while selection
    /// equaled `pinned_sel`; once selection changes, follow-selection resumes.
    pub(crate) paged: bool,
    pub(crate) pinned_sel: Option<u8>,
    /// Monotonic revision bumped on every `Event` write so `Measure` knows
    /// whether `start` is a fresh event request vs retaining the last placed window.
    pub(crate) rev: u32,
}

/// Committed window geometry written by [`SegmentedBody`]'s `Place` and read
/// by [`StripPageKeyBody`]'s `Paint` (and peeked untracked in `Event`).
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StripWindow {
    pub(crate) start: u8,
    pub(crate) len: u8,
    pub(crate) total: u8,
    pub(crate) overflow: bool,
}

kui_core::state! {
    /// Window-scoped layout, focus, and strip-windowing cells for one
    /// [`Segmented`] control.
    ///
    /// Insert once at setup (`lease.insert_state(SegmentedState::new)`) or
    /// embed as a field inside an app `state!` struct and pass its
    /// [`Lens`](kui_core::phase::Lens) (or
    /// [`LensAtMut`](kui_core::phase::LensAtMut)) to [`Segmented::of`].
    ///
    /// Its cells follow the strict phase DAG so Build/Measure/Place never
    /// trigger deferred writes: `Event` writes `strip_anchor` (`Measure` reads
    /// it), `Place` writes `slots`/`focus`/`strip_window` via
    /// [`kui_core::phase::PlaceCx::update`], and `Paint` reads them in the
    /// same frame with `0` deferred writes.
    pub struct SegmentedState {
        pub(crate) slots: [Local<SlotLayout>; MAX_SLOTS],
        pub(crate) focus: Local<FocusState>,
        pub(crate) strip_anchor: Local<StripAnchor>,
        pub(crate) strip_window: Local<StripWindow>,
    }
}

impl SegmentedState {
    /// Create a fresh [`SegmentedState`] inside any [`StateCx`].
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self {
            slots: std::array::from_fn(|_| cx.local(SlotLayout::default())),
            focus: cx.local(FocusState::default()),
            strip_anchor: cx.local(StripAnchor::default()),
            strip_window: cx.local(StripWindow::default()),
        }
    }
}

/// Inline capacity of [`InlineList`]: covers every `Variant::Group` choice
/// (up to 8 presets) with zero heap allocations on Build.
const INLINE_CAP: usize = 8;

/// Small inline prop list (`<= 8` items allocate nothing; spills to a boxed
/// slice up to [`MAX_SEGMENTS`]).
#[doc(hidden)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InlineList<T> {
    Inline {
        items: [Option<T>; INLINE_CAP],
        len: u8,
    },
    Heap(Box<[T]>),
}

impl<T> InlineList<T> {
    /// Copy up to `max_len` items from `slice` (`<= INLINE_CAP` allocates
    /// nothing).
    pub(crate) fn from_slice(slice: &[T], max_len: usize) -> Self
    where
        T: Clone,
    {
        let n = slice.len().min(max_len);
        if n <= INLINE_CAP {
            let mut items = [const { None }; INLINE_CAP];
            for (slot, src) in items.iter_mut().zip(slice.iter().take(n)) {
                *slot = Some(src.clone());
            }
            #[expect(clippy::cast_possible_truncation, reason = "n <= INLINE_CAP (8)")]
            Self::Inline {
                items,
                len: n as u8,
            }
        } else {
            Self::Heap(slice[..n].to_vec().into_boxed_slice())
        }
    }

    /// Number of stored items.
    #[must_use]
    pub(crate) const fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => *len as usize,
            Self::Heap(slice) => slice.len(),
        }
    }

    /// Item at `index`, if present.
    #[must_use]
    pub(crate) fn get(&self, index: usize) -> Option<&T> {
        match self {
            Self::Inline { items, len } => {
                if index < usize::from(*len) {
                    items[index].as_ref()
                } else {
                    None
                }
            }
            Self::Heap(slice) => slice.get(index),
        }
    }
}
