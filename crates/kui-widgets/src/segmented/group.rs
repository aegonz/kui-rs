//! [`Segmented`] (`Variant::Group`), [`Seg`], and their internal focus-anchor
//! and segment bodies.

use std::cell::Cell;
use std::marker::PhantomData;

use kui_core::input::{CursorIcon, Event, Handled, Key, NamedKey};
use kui_core::layout::{Align2, Axis, Constraints, Size, device_px, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeId};
use kui_core::numeric::MAX_NUM_BYTES;
use kui_core::phase::{
    Body, BuildCx, CursorCx, EventCx, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, lane,
};
use kui_text::StyleId;

use crate::button::Interaction;
use crate::chassis::{self, ChassisMotion};
use crate::control::{chrome_px, control_cursor, press_dy};
use crate::feel::{Finish, Part, PartDraw, Position, Recipe, State, paint_part, paint_part_styled};
use crate::fx::FxOverride;
use crate::kinds;
use crate::label::{LabelCell, LabelLens, LabelSlot, LabelSource, LabelValue};
use crate::look::{Look, Mute, WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::ui::{Lay, Ui};
use crate::widget::Widget;

use super::hint::{Hint, zeros_num};
use super::sources::{
    BoolSource, CountSource, CustomSeg, HintList, IndexSource, MaskSource, OnSelect, SegmentedStore,
};
use super::strip::{
    StripDir, StripPageKey, ensure_pos_visible_in_event, resolve_strip_layout, resolve_strip_window,
};
use super::{
    CUSTOM_INDEX, CUSTOM_SLOT, FocusState, InlineList, MAX_SEGMENTS, SegmentedState, SlotLayout,
    StripWindow, Variant,
};

/// Horizontal gap in logical points between a segment's label and its inline
/// keycap [`Hint`] when hints are visible.
pub(crate) const HINT_GAP: f32 = 4.0;

/// Key assigned to the sole Tab-stop [`FocusAnchor`] child inside
/// [`SegmentedBody::build`].
const FOCUS_KEY: u64 = 0;

/// Base key for preset segment children (`SEG_KEY_BASE + i`).
const SEG_KEY_BASE: u64 = 1;

/// Key for the optional trailing custom segment child.
const CUSTOM_KEY: u64 = 100;

/// Base key for embedded [`Hint`] children (`HINT_KEY_BASE + i`).
const HINT_KEY_BASE: u64 = 200;

/// Keys for `Variant::Strip`'s `‹` / `›` [`Part::STRIP_KEY`] page keys.
const PREV_KEY: u64 = 300;
const NEXT_KEY: u64 = 301;

/// One segment descriptor passed in a slice to [`Segmented::of`] (or to
/// [`Segmented::custom`]).
///
/// Construct static segments with [`Seg::new`] and cell-backed segments with
/// [`Seg::of`], then refine with [`Seg::short`], [`Seg::finish`], or
/// [`Seg::reserve`].
///
/// ```
/// use kui_widgets::{Finish, Seg};
///
/// let seg = Seg::new("LIST").short("L").finish(Finish::Positive);
/// assert_eq!(seg.label.as_str(), "LIST");
/// assert_eq!(seg.short.as_ref().map(kui_widgets::Text::as_str), Some("L"));
/// assert_eq!(seg.finish, Finish::Positive);
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seg<L = Text> {
    /// Label source: static [`Text`], cell `Lens`/`LensAt`, or `Memo`.
    pub label: L,
    /// Optional abbreviated label used when the narrow tier hides hints and
    /// full labels still exceed the available width (e.g. `"C"` / `"P"`).
    pub short: Option<Text>,
    /// Per-segment finish (`Neutral` by default; `Positive`, `Negative`, or
    /// `Warning` for toned segments).
    pub finish: Finish,
    /// Glyph reserve count for this segment's label run.
    pub reserve_glyphs: u32,
}

impl Seg<Text> {
    /// A static-label segment in [`Finish::Neutral`].
    #[must_use]
    pub fn new(label: impl Into<Text>) -> Self {
        let label = label.into();
        let reserve_glyphs = u32::try_from(label.len()).unwrap_or(u32::MAX);
        Self {
            label,
            short: None,
            finish: Finish::Neutral,
            reserve_glyphs,
        }
    }

    /// A cell-backed segment reading `label` (`Lens` or `LensAt` over `Local`,
    /// `Latest`, `Shared`, or `Memo`) in [`Finish::Neutral`].
    #[must_use]
    pub const fn of<L: LabelLens>(label: L) -> Seg<L> {
        Seg {
            label,
            short: None,
            finish: Finish::Neutral,
            reserve_glyphs: L::Cell::DEFAULT_RESERVE,
        }
    }
}

impl<L> Seg<L> {
    /// Set the short fallback label drawn in the narrow tier once hints hide
    /// and full labels no longer fit.
    #[must_use]
    pub fn short(mut self, text: impl Into<Text>) -> Self {
        self.short = Some(text.into());
        self
    }

    /// Set the segment's [`Finish`] (`Neutral` by default).
    #[must_use]
    pub const fn finish(mut self, finish: Finish) -> Self {
        self.finish = finish;
        self
    }

    /// Override the glyph reserve count for this segment.
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }
}

/// A segmented choice (or momentary nudge) control themed through
/// [`Part::SEGMENT_GROUP`], [`Part::GROUP_SEGMENT`], [`Part::SEGMENT_RING`], and
/// [`Part::HINT`].
///
/// Construct with [`Segmented::of`] (bound to a selection index cell) or
/// [`Segmented::momentary_of`] (nudge pair with no kept selection), backed by
/// a window-scoped [`SegmentedState`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segmented<
    St = kui_core::phase::StateId<SegmentedState>,
    Sel = (),
    SegL = Text,
    Cust = (),
    Cnt = (),
    Blk = (),
    Dis = (),
    Hnt = (),
    Act = (),
> {
    store: St,
    selection: Sel,
    segments: InlineList<Seg<SegL>>,
    custom: Cust,
    count: Cnt,
    blocked: Blk,
    disabled: Dis,
    hints: Hnt,
    on_change: Act,
    /// Declared text style for segment labels.
    pub style: StyleId,
    /// Presentation variant ([`Variant::Group`] in `MT-19`).
    pub variant: Variant,
    /// Whole-control enabled flag (`true` by default).
    pub enabled: bool,
    /// Momentary mode: every press fires `on_change` and keeps no selection.
    pub momentary: bool,
    /// Fixed tabular character reservation per segment (`0` measures labels).
    pub chars: u8,
}

impl Segmented {
    /// A [`Variant::Group`] segmented control reading its active index from
    /// `selection` (`Lens` or `LensAt` over `Local<u8>`, `Latest<u8>`, or
    /// `Shared<u8>`) and displaying `segments` in `style`.
    ///
    /// At most [`MAX_SEGMENTS`] presets are kept (`<= 8` allocate nothing on
    /// Build).
    #[must_use]
    pub fn of<St, Sel, SegL>(
        state: St,
        selection: Sel,
        segments: &[Seg<SegL>],
        style: StyleId,
    ) -> Segmented<St, Sel, SegL>
    where
        St: SegmentedStore,
        Sel: IndexSource,
        SegL: LabelSource + Clone,
    {
        Segmented {
            store: state,
            selection,
            segments: InlineList::from_slice(segments, MAX_SEGMENTS),
            custom: (),
            count: (),
            blocked: (),
            disabled: (),
            hints: (),
            on_change: (),
            style,
            variant: Variant::Group,
            enabled: true,
            momentary: false,
            chars: 0,
        }
    }

    /// A momentary [`Variant::Group`] segmented control with no selection cell:
    /// every press fires `on_change` with the pressed index and keeps no
    /// segment selected.
    #[must_use]
    pub fn momentary_of<St, SegL>(
        state: St,
        segments: &[Seg<SegL>],
        style: StyleId,
    ) -> Segmented<St, (), SegL>
    where
        St: SegmentedStore,
        SegL: LabelSource + Clone,
    {
        Segmented {
            store: state,
            selection: (),
            segments: InlineList::from_slice(segments, MAX_SEGMENTS),
            custom: (),
            count: (),
            blocked: (),
            disabled: (),
            hints: (),
            on_change: (),
            style,
            variant: Variant::Group,
            enabled: true,
            momentary: true,
            chars: 0,
        }
    }
}

/// Hint-attached [`Segmented`] return type alias.
type SegmentedWithHints<St, Sel, SegL, Cust, Cnt, Blk, Dis, HS, HD, Act> =
    Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, InlineList<Hint<HS, HD>>, Act>;

impl<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
    Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
{
    /// Set the visual [`Variant`] ([`Variant::Group`] cushion or
    /// [`Variant::Strip`] windowed flat strip).
    #[must_use]
    pub const fn variant(mut self, variant: Variant) -> Self {
        self.variant = variant;
        self
    }

    #[inline]
    const fn container_part(&self) -> Part {
        match self.variant {
            Variant::Group => Part::SEGMENT_GROUP,
            Variant::Strip => Part::STRIP,
        }
    }

    #[inline]
    const fn segment_part(&self) -> Part {
        match self.variant {
            Variant::Group => Part::GROUP_SEGMENT,
            Variant::Strip => Part::STRIP_SEGMENT,
        }
    }

    /// Bind a per-segment blocked bitmask (`u32`, `Lens`, or `LensAt` over a
    /// `u32` cell), read in Paint and input handlers only (never Measure).
    ///
    /// Bit `i` marks segment `i` as [`State::Blocked`]: clicking or arrowing
    /// onto it still fires `on_change(i)` while keeping the prior selection.
    #[must_use]
    pub fn blocked<B: MaskSource>(
        self,
        mask: B,
    ) -> Segmented<St, Sel, SegL, Cust, Cnt, B, Dis, Hnt, Act> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: self.custom,
            count: self.count,
            blocked: mask,
            disabled: self.disabled,
            hints: self.hints,
            on_change: self.on_change,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Bind a per-segment disabled bitmask (`u32`, `Lens`, or `LensAt` over a
    /// `u32` cell), read in Paint and input handlers only (never Measure).
    ///
    /// Bit `i` marks segment `i` as [`State::Disabled`]: clicks do not fire
    /// `on_change` and keyboard arrows skip it.
    #[must_use]
    pub fn disabled<D: MaskSource>(
        self,
        mask: D,
    ) -> Segmented<St, Sel, SegL, Cust, Cnt, Blk, D, Hnt, Act> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: self.custom,
            count: self.count,
            blocked: self.blocked,
            disabled: mask,
            hints: self.hints,
            on_change: self.on_change,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Enable or disable the entire control (`true` by default).
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Toggle momentary mode: when `true`, presses fire `on_change` without
    /// drawing any segment as [`State::Selected`].
    #[must_use]
    pub const fn momentary(mut self, momentary: bool) -> Self {
        self.momentary = momentary;
        self
    }

    /// Attach keycap [`Hint`]s positionally to segments `0..hints.len()`.
    ///
    /// In the narrow tier, hints hide first before labels shorten to
    /// [`Seg::short`].
    #[must_use]
    pub fn hints<HS: LabelSource + Clone, HD: BoolSource>(
        self,
        hints: &[Hint<HS, HD>],
    ) -> SegmentedWithHints<St, Sel, SegL, Cust, Cnt, Blk, Dis, HS, HD, Act> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: self.custom,
            count: self.count,
            blocked: self.blocked,
            disabled: self.disabled,
            hints: InlineList::from_slice(hints, MAX_SEGMENTS),
            on_change: self.on_change,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Action fired with the activated segment index (`0..count`, or
    /// [`CUSTOM_INDEX`] for the custom segment).
    #[must_use]
    pub fn on_change<A: OnSelect>(
        self,
        action: A,
    ) -> Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, A> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: self.custom,
            count: self.count,
            blocked: self.blocked,
            disabled: self.disabled,
            hints: self.hints,
            on_change: action,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Bind a dynamic preset-count cell (`Lens` or `LensAt` over `u8`), clamped
    /// to the segment slice's length. Count changes run `0` Build and one
    /// `Place`, updating per-segment positions via
    /// [`PlaceCx::update`](kui_core::phase::PlaceCx::update).
    #[must_use]
    pub fn count_of<C: CountSource>(
        self,
        count: C,
    ) -> Segmented<St, Sel, SegL, Cust, C, Blk, Dis, Hnt, Act> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: self.custom,
            count,
            blocked: self.blocked,
            disabled: self.disabled,
            hints: self.hints,
            on_change: self.on_change,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Attach a trailing custom segment shown (and selected) only while the
    /// selection cell equals [`CUSTOM_INDEX`].
    #[must_use]
    pub fn custom<CL: LabelSource + Clone>(
        self,
        seg: Seg<CL>,
    ) -> Segmented<St, Sel, SegL, Seg<CL>, Cnt, Blk, Dis, Hnt, Act> {
        Segmented {
            store: self.store,
            selection: self.selection,
            segments: self.segments,
            custom: seg,
            count: self.count,
            blocked: self.blocked,
            disabled: self.disabled,
            hints: self.hints,
            on_change: self.on_change,
            style: self.style,
            variant: self.variant,
            enabled: self.enabled,
            momentary: self.momentary,
            chars: self.chars,
        }
    }

    /// Reserve width for `chars` tabular characters per segment at Measure so
    /// live label cell changes run `0` Measure and repaint only that segment.
    #[must_use]
    pub const fn chars(mut self, chars: u8) -> Self {
        #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
        let clamped = if chars as usize > MAX_NUM_BYTES {
            MAX_NUM_BYTES as u8
        } else {
            chars
        };
        self.chars = clamped;
        self
    }
}

impl<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act> Widget
    for Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
where
    St: SegmentedStore,
    Sel: IndexSource,
    SegL: LabelSource + Clone,
    Cust: CustomSeg,
    Cnt: CountSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Hnt: HintList,
    Act: OnSelect,
{
    type Body = SegmentedBody<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>;

    fn spec(&self) -> MountSpec {
        let chassis = self.container_part().chassis();
        MountSpec {
            // POINTER absorbs clicks on cushion insets without taking focus
            // (no FOCUSABLE: the sole Tab stop is FocusAnchor; wheel returns
            // Handled::No so parent scroll containers never lose wheel input).
            flags: NodeFlags::POINTER,
            reserve: chassis.reserve,
            rows: chassis.rows,
            ..MountSpec::new(kinds::SEGMENTED).segment(chassis.segment)
        }
    }

    fn make() -> Self::Body {
        SegmentedBody {
            focus_node: None,
            seg_nodes: [None; MAX_SEGMENTS],
            seg_len: 0,
            custom_node: None,
            hint_nodes: [None; MAX_SEGMENTS],
            hint_len: 0,
            prev_key: None,
            next_key: None,
            no_hints_total_w: Cell::new(0.0),
            any_short: Cell::new(false),
            strip_total: Cell::new(0),
            last_win_start: Cell::new(0),
            seen_anchor_rev: Cell::new(0),
            pending_anchor_rev: Cell::new(0),
            marker: PhantomData,
        }
    }
}

/// Invariant marker helper keeping body structs `Send + Sync` without
/// repetitive nested `PhantomData<fn() -> ...>` signatures.
type Marker<T> = PhantomData<fn() -> T>;

/// [`Segmented`]'s parent body.
///
/// Mounts the Tab-stop anchor, segment children, and hint children, computes
/// equal segment widths and narrow-tier transitions in `Measure`, commits
/// per-slot layout cells via `PlaceCx::update` in `Place`, and paints the
/// [`Part::SEGMENT_GROUP`] cushion shell.
pub struct SegmentedBody<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act> {
    focus_node: Option<NodeId>,
    seg_nodes: [Option<NodeId>; MAX_SEGMENTS],
    seg_len: usize,
    custom_node: Option<NodeId>,
    hint_nodes: [Option<NodeId>; MAX_SEGMENTS],
    hint_len: usize,
    prev_key: Option<NodeId>,
    next_key: Option<NodeId>,
    /// Constraint-independent width required by full labels without hints,
    /// computed in `Measure` and read in `Place` to detect `Tier::Short`
    /// cleanly even after dry queries.
    no_hints_total_w: Cell<f32>,
    /// Whether any currently active segment provides a `.short(...)` fallback.
    any_short: Cell<bool>,
    /// Constraint-independent total logical segment count (`preset_count +
    /// show_custom`), set in `Measure` and read in `Place` for `StripWindow`.
    strip_total: Cell<u8>,
    last_win_start: Cell<u8>,
    seen_anchor_rev: Cell<u32>,
    pending_anchor_rev: Cell<u32>,
    #[expect(
        clippy::type_complexity,
        reason = "mirrors Segmented's zero-overhead monomorphized source parameters"
    )]
    marker: Marker<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>,
}

/// Ceil `v` up to a whole device pixel at `scale` (minimum `0.0`).
#[inline]
pub(crate) fn ceil_px(v: f32, scale: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    if !scale.is_finite() || scale <= 0.0 {
        return v;
    }
    (v * scale).ceil() / scale
}

/// Floor `v` down to a whole device pixel at `scale` (minimum `0.0`).
#[inline]
pub(crate) fn floor_px(v: f32, scale: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        return 0.0;
    }
    if !scale.is_finite() || scale <= 0.0 {
        return v;
    }
    (v * scale).floor() / scale
}

/// Compute a segment's [`Position`] inside a run of `total` visible segments.
#[inline]
const fn run_position(visible_index: usize, total: usize) -> Position {
    if total <= 1 {
        Position::Only
    } else if visible_index == 0 {
        Position::First
    } else if visible_index + 1 == total {
        Position::Last
    } else {
        Position::Middle
    }
}

/// Test bit `index` of a 32-bit segment mask (`CUSTOM_INDEX` is never masked).
#[inline]
const fn mask_bit(mask: u32, index: u8) -> bool {
    if (index as usize) >= MAX_SEGMENTS {
        false
    } else {
        (mask & (1u32 << index)) != 0
    }
}

/// Visual [`State`] for one [`GroupSegment`].
///
/// Precedence: `Disabled` > `Blocked` > `Selected` > transient [`Interaction`].
#[inline]
const fn segment_state(
    interaction: Interaction,
    disabled: bool,
    blocked: bool,
    selected: bool,
) -> State {
    if disabled {
        State::Disabled
    } else if blocked {
        State::Blocked
    } else if selected {
        State::Selected
    } else {
        interaction.state(true)
    }
}

/// Narrow-tier presentation state selected by [`SegmentedBody::measure`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Tier {
    Full,
    NoHints,
    Short,
}

impl<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act> Body
    for SegmentedBody<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
where
    St: SegmentedStore,
    Sel: IndexSource,
    SegL: LabelSource + Clone,
    Cust: CustomSeg,
    Cnt: CountSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Hnt: HintList,
    Act: OnSelect,
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let seg = &themed.widget;
        let mut ui = Ui::new(cx.kids(), rd, themed.look);

        #[expect(
            clippy::cast_possible_truncation,
            reason = "segments.len() <= MAX_SEGMENTS (32)"
        )]
        let preset_cap = seg.segments.len() as u8;

        self.focus_node = ui.add(
            FocusAnchor {
                store: seg.store,
                selection: seg.selection,
                count: seg.count,
                blocked: seg.blocked,
                disabled: seg.disabled,
                on_change: seg.on_change,
                preset_cap,
                variant: seg.variant,
                has_custom: Cust::PRESENT,
                momentary: seg.momentary,
                enabled: seg.enabled,
            }
            .key(FOCUS_KEY),
        );

        let seg_part = seg.segment_part();
        self.seg_nodes = [None; MAX_SEGMENTS];
        self.seg_len = seg.segments.len();
        for i in 0..self.seg_len {
            let Some(item) = seg.segments.get(i) else {
                continue;
            };
            #[expect(clippy::cast_possible_truncation, reason = "i < MAX_SEGMENTS (32)")]
            let idx = i as u8;
            self.seg_nodes[i] = ui.add(
                GroupSegment {
                    store: seg.store,
                    selection: seg.selection,
                    blocked: seg.blocked,
                    disabled: seg.disabled,
                    on_change: seg.on_change,
                    label: item.label.clone(),
                    short: item.short.clone(),
                    style: seg.style,
                    part: seg_part,
                    finish: item.finish,
                    reserve_glyphs: item.reserve_glyphs,
                    chars: seg.chars,
                    index: idx,
                    slot: idx,
                    preset_cap,
                    has_custom: Cust::PRESENT,
                    momentary: seg.momentary,
                    group_enabled: seg.enabled,
                }
                .key(SEG_KEY_BASE + i as u64),
            );
        }

        self.custom_node = seg.custom.as_seg().and_then(|item| {
            #[expect(clippy::cast_possible_truncation, reason = "CUSTOM_SLOT == 32")]
            let slot = CUSTOM_SLOT as u8;
            ui.add(
                GroupSegment {
                    store: seg.store,
                    selection: seg.selection,
                    blocked: seg.blocked,
                    disabled: seg.disabled,
                    on_change: seg.on_change,
                    label: item.label.clone(),
                    short: item.short.clone(),
                    style: seg.style,
                    part: seg_part,
                    finish: item.finish,
                    reserve_glyphs: item.reserve_glyphs,
                    chars: seg.chars,
                    index: CUSTOM_INDEX,
                    slot,
                    preset_cap,
                    has_custom: Cust::PRESENT,
                    momentary: seg.momentary,
                    group_enabled: seg.enabled,
                }
                .key(CUSTOM_KEY),
            )
        });

        self.hint_nodes = [None; MAX_SEGMENTS];
        self.hint_len = seg.hints.len().min(MAX_SEGMENTS);
        for i in 0..self.hint_len {
            let Some(hint) = seg.hints.get(i) else {
                continue;
            };
            self.hint_nodes[i] = ui.add(hint.clone().key(HINT_KEY_BASE + i as u64));
        }

        if seg.variant == Variant::Strip {
            self.prev_key = ui.add(
                StripPageKey {
                    store: seg.store,
                    selection: seg.selection,
                    style: seg.style,
                    dir: StripDir::Prev,
                    momentary: seg.momentary,
                    group_enabled: seg.enabled,
                }
                .key(PREV_KEY),
            );
            self.next_key = ui.add(
                StripPageKey {
                    store: seg.store,
                    selection: seg.selection,
                    style: seg.style,
                    dir: StripDir::Next,
                    momentary: seg.momentary,
                    group_enabled: seg.enabled,
                }
                .key(NEXT_KEY),
            );
        } else {
            self.prev_key = None;
            self.next_key = None;
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let seg = &themed.widget;
        let container_layout = themed.look.layout(rd, seg.container_part());
        let seg_layout = themed.look.layout(rd, seg.segment_part());

        let preset_count = seg
            .count
            .read_count(rd)
            .map_or(self.seg_len, usize::from)
            .min(self.seg_len);

        // Read selection in Measure ONLY when a `.custom(...)` segment is
        // attached (or inside `measure_strip` when `Variant::Strip` overflows)
        // so standard toggles and fitting strips never run Measure on a flip.
        let show_custom = Cust::PRESENT
            && !seg.momentary
            && self.custom_node.is_some()
            && seg.selection.read_index(rd) == Some(CUSTOM_INDEX);

        let total_visible = preset_count + usize::from(show_custom);
        #[expect(
            clippy::cast_possible_truncation,
            reason = "total_visible <= MAX_SEGMENTS + 1 (33)"
        )]
        self.strip_total.set(total_visible as u8);
        if total_visible == 0 {
            self.no_hints_total_w.set(0.0);
            self.any_short.set(false);
            return cx.constraints().constrain(Size::ZERO);
        }

        let scale = cx.scale();
        let (max_full_w, mut max_label_h, mut first_baseline, max_short_w, any_short) =
            measure_labels(rd, cx, seg, preset_count, show_custom);

        let hint_limit = preset_count.min(self.hint_len);
        let loose = Constraints::loose(cx.constraints().max);
        let (any_hint, max_hint_w, max_hint_h) = self.dry_measure_hints(cx, hint_limit, loose);
        let measure_in = GroupMeasureIn {
            max_full_w,
            max_short_w,
            max_label_h,
            max_hint_w,
            max_hint_h,
            any_hint,
            any_short,
        };

        if seg.variant == Variant::Strip {
            return self.measure_strip(
                rd,
                cx,
                seg,
                container_layout,
                seg_layout,
                preset_count,
                show_custom,
                hint_limit,
                loose,
                measure_in,
                first_baseline,
            );
        }

        let (tier, total_size, seg_w, inner_h) = resolve_group_layout(
            cx.constraints(),
            container_layout,
            seg_layout,
            total_visible,
            scale,
            measure_in,
            &self.no_hints_total_w,
            &self.any_short,
        );
        let show_hints = tier == Tier::Full;
        if show_hints {
            max_label_h = max_label_h.max(max_hint_h);
        }
        self.measure_all_visible(
            cx,
            seg_layout,
            preset_count,
            show_custom,
            show_hints,
            hint_limit,
            total_size,
            seg_w,
            inner_h,
        );
        if let Some(base) = first_baseline.take() {
            let group_insets = container_layout.insets;
            let seg_insets = seg_layout.insets;
            let center_y = group_insets.top
                + seg_insets.top
                + 0.5 * (inner_h - seg_insets.top - seg_insets.bottom).max(0.0);
            cx.set_baseline((center_y - 0.5 * max_label_h + base).max(0.0));
        }

        total_size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let seg = &themed.widget;
        let container_layout = themed.look.layout(rd, seg.container_part());
        let seg_layout = themed.look.layout(rd, seg.segment_part());
        let is_strip = seg.variant == Variant::Strip;

        // Subscribe Strip Place to dynamic preset count so an append/removal
        // that keeps the same window slice still updates StripWindow.total
        // (enabling/disabling ›).
        let logical_presets = if is_strip {
            seg.count
                .read_count(rd)
                .map_or(self.seg_len, usize::from)
                .min(self.seg_len)
        } else {
            self.seg_len
        };

        if let Some(focus) = self.focus_node {
            cx.place(focus, 0.0, 0.0);
        }

        let prev_shown = self
            .prev_key
            .is_some_and(|node| cx.child_size(node).width > 0.0);
        let next_shown = self
            .next_key
            .is_some_and(|node| cx.child_size(node).width > 0.0);
        let overflow = prev_shown || next_shown;

        let (first_preset, end_preset) = self.measured_preset_span(cx);
        let custom_shown = self
            .custom_node
            .is_some_and(|node| cx.child_size(node).width > 0.0);
        let preset_run_start = first_preset.unwrap_or(0);
        let preset_run_len = first_preset.map_or(0, |start| end_preset - start);
        let run_len = preset_run_len + usize::from(custom_shown);
        if run_len == 0 {
            if is_strip {
                self.last_win_start.set(0);
                self.seen_anchor_rev.set(self.pending_anchor_rev.get());
                seg.store.write_in_place(cx, move |st, marks| {
                    st.strip_window.set(marks, StripWindow::default());
                });
            }
            return;
        }

        let (hints_shown, hint_widths) = self.collect_hint_widths(cx, end_preset, overflow);
        let scale = cx.scale();
        let short = self.any_short.get()
            && !hints_shown
            && device_px(self.no_hints_total_w.get(), scale) > device_px(cx.size().width, scale);

        self.place_run(
            cx,
            PlaceRun {
                container_insets: container_layout.insets,
                seg_insets: seg_layout.insets,
                prev_shown,
                next_shown,
                preset_run_start,
                end_preset,
                custom_shown,
                hints_shown,
            },
        );

        let clamp_presets = if is_strip {
            logical_presets
        } else {
            end_preset
        };
        #[expect(
            clippy::cast_possible_truncation,
            reason = "preset counts and run lengths are <= MAX_SEGMENTS + 1 (33)"
        )]
        let (clamp_presets_u8, win_start_u8, run_len_u8) = (
            clamp_presets as u8,
            first_preset.unwrap_or(clamp_presets) as u8,
            run_len as u8,
        );
        let strip_total_u8 = self.strip_total.get().max(run_len_u8);
        let clamp_has_custom = if is_strip {
            strip_total_u8 > clamp_presets_u8
        } else {
            custom_shown
        };

        if is_strip {
            self.last_win_start.set(win_start_u8);
            self.seen_anchor_rev.set(self.pending_anchor_rev.get());
        }
        seg.store.write_in_place(cx, move |st, marks| {
            for vis_ord in 0..preset_run_len {
                let slot_idx = preset_run_start + vis_ord;
                let layout = SlotLayout {
                    position: run_position(vis_ord, run_len),
                    axis: Axis::Row,
                    short,
                    hint_w: hint_widths[slot_idx],
                };
                st.slots[slot_idx].set(marks, layout);
            }
            if custom_shown {
                st.slots[CUSTOM_SLOT].set(
                    marks,
                    SlotLayout {
                        position: run_position(run_len - 1, run_len),
                        axis: Axis::Row,
                        short,
                        hint_w: 0.0,
                    },
                );
            }
            st.focus.edit_if(marks, |f| {
                ((), clamp_focus_slot(f, clamp_presets_u8, clamp_has_custom))
            });
            if is_strip {
                st.strip_window.set(
                    marks,
                    StripWindow {
                        start: win_start_u8,
                        len: run_len_u8,
                        total: strip_total_u8,
                        overflow,
                    },
                );
            }
        });
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let look = themed.look;
        let recipe = look.recipe(rd, themed.widget.container_part(), Finish::Neutral);
        let state = if themed.widget.enabled {
            State::Idle
        } else {
            State::Disabled
        };
        let _ = paint_part(
            cx,
            look,
            PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]),
        );
    }

    fn event(&mut self, _cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        // Absorb primary pointer clicks on cushion padding so ancestors never
        // treat them as outside clicks, without taking keyboard focus.
        match *event {
            Event::Down {
                button: kui_core::input::Button::Primary,
                ..
            }
            | Event::Click {
                button: kui_core::input::Button::Primary,
                ..
            } => Handled::Yes,
            _ => Handled::No,
        }
    }
}

pub(crate) struct GroupMeasureIn {
    pub(crate) max_full_w: f32,
    pub(crate) max_short_w: f32,
    pub(crate) max_label_h: f32,
    pub(crate) max_hint_w: f32,
    pub(crate) max_hint_h: f32,
    pub(crate) any_hint: bool,
    pub(crate) any_short: bool,
}

#[expect(
    clippy::too_many_arguments,
    reason = "layout solver helper outlined from SegmentedBody::measure"
)]
fn resolve_group_layout(
    constraints: Constraints,
    group_layout: &crate::feel::Layout,
    seg_layout: &crate::feel::Layout,
    total_visible: usize,
    scale: f32,
    input: GroupMeasureIn,
    no_hints_cell: &Cell<f32>,
    any_short_cell: &Cell<bool>,
) -> (Tier, Size, f32, f32) {
    let seg_insets = seg_layout.insets;
    let group_insets = group_layout.insets;
    let seg_chrome_no_hint = chrome_px(seg_insets, 0.0, scale) as f32 / scale;
    let seg_chrome_with_hint =
        chrome_px(seg_insets, HINT_GAP + input.max_hint_w, scale) as f32 / scale;

    let full_seg_w = ceil_px(
        (input.max_full_w
            + if input.any_hint {
                seg_chrome_with_hint
            } else {
                seg_chrome_no_hint
            })
        .max(seg_layout.min.width),
        scale,
    );
    let no_hints_seg_w = ceil_px(
        (input.max_full_w + seg_chrome_no_hint).max(seg_layout.min.width),
        scale,
    );
    let short_seg_w = ceil_px(
        (input.max_short_w + seg_chrome_no_hint).max(seg_layout.min.width),
        scale,
    );

    let group_insets_h = snap(group_insets.left + group_insets.right, scale);
    let visible_f = total_visible as f32;
    let full_total_w = group_insets_h + visible_f * full_seg_w;
    let no_hints_total_w = group_insets_h + visible_f * no_hints_seg_w;
    let short_total_w = group_insets_h + visible_f * short_seg_w;

    no_hints_cell.set(no_hints_total_w);
    any_short_cell.set(input.any_short);

    let max_w = constraints.max.width;
    let fits = |w: f32| !max_w.is_finite() || device_px(w, scale) <= device_px(max_w, scale);
    let tier = if input.any_hint && fits(full_total_w) {
        Tier::Full
    } else if !input.any_short || fits(no_hints_total_w) {
        Tier::NoHints
    } else {
        Tier::Short
    };

    let content_h = if tier == Tier::Full {
        input.max_label_h.max(input.max_hint_h)
    } else {
        input.max_label_h
    };
    let chosen_total_w = match tier {
        Tier::Full => full_total_w,
        Tier::NoHints => no_hints_total_w,
        Tier::Short => short_total_w,
    };
    let seg_h = ceil_px(
        (content_h + seg_insets.top + seg_insets.bottom).max(seg_layout.min.height),
        scale,
    );
    let raw_total = Size::new(
        chosen_total_w.max(group_layout.min.width),
        (seg_h + group_insets.top + group_insets.bottom).max(group_layout.min.height),
    );
    let total_size = constraints.constrain(raw_total);
    let inner_w = (total_size.width - group_insets.left - group_insets.right).max(0.0);
    let inner_h = (total_size.height - group_insets.top - group_insets.bottom).max(0.0);
    let seg_w = floor_px(inner_w / visible_f, scale);
    (tier, total_size, seg_w, inner_h)
}

impl<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
    SegmentedBody<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>
{
    fn dry_measure_hints(
        &self,
        cx: &mut MeasureCx<'_>,
        hint_limit: usize,
        loose: Constraints,
    ) -> (bool, f32, f32) {
        let mut max_hint_w = 0.0_f32;
        let mut max_hint_h = 0.0_f32;
        let mut any_hint = false;
        for hint_node in self.hint_nodes.iter().take(hint_limit).flatten() {
            let h_size = cx.size_of(*hint_node, loose);
            max_hint_w = max_hint_w.max(h_size.width);
            max_hint_h = max_hint_h.max(h_size.height);
            any_hint = true;
        }
        (any_hint, max_hint_w, max_hint_h)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "shared measure commit helper for non-overflowing runs"
    )]
    fn measure_all_visible(
        &self,
        cx: &mut MeasureCx<'_>,
        seg_layout: &crate::feel::Layout,
        preset_count: usize,
        show_custom: bool,
        show_hints: bool,
        hint_limit: usize,
        total_size: Size,
        seg_w: f32,
        inner_h: f32,
    ) {
        let seg_constraints = Constraints::tight(Size::new(seg_w, inner_h));
        if let Some(focus) = self.focus_node {
            let _ = cx.measure(focus, Constraints::tight(total_size));
        }
        for i in 0..preset_count {
            if let Some(node) = self.seg_nodes[i] {
                let _ = cx.measure(node, seg_constraints);
            }
        }
        if show_custom && let Some(custom_node) = self.custom_node {
            let _ = cx.measure(custom_node, seg_constraints);
        }
        if show_hints {
            let seg_insets = seg_layout.insets;
            let hint_c = Constraints::loose(Size::new(
                (seg_w - seg_insets.left - seg_insets.right).max(0.0),
                (inner_h - seg_insets.top - seg_insets.bottom).max(0.0),
            ));
            for i in 0..hint_limit {
                if let Some(hint_node) = self.hint_nodes[i] {
                    let _ = cx.measure(hint_node, hint_c);
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "strip measure path outlined from SegmentedBody::measure"
    )]
    fn measure_strip(
        &self,
        rd: &Rd<'_, lane::Measure>,
        cx: &mut MeasureCx<'_>,
        seg: &Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>,
        container_layout: &crate::feel::Layout,
        seg_layout: &crate::feel::Layout,
        preset_count: usize,
        show_custom: bool,
        hint_limit: usize,
        loose: Constraints,
        measure_in: GroupMeasureIn,
        mut first_baseline: Option<f32>,
    ) -> Size
    where
        St: SegmentedStore,
        Sel: IndexSource,
    {
        let total_visible = preset_count + usize::from(show_custom);
        let prev_size = self
            .prev_key
            .map_or(Size::ZERO, |node| cx.size_of(node, loose));
        let next_size = self
            .next_key
            .map_or(Size::ZERO, |node| cx.size_of(node, loose));
        let mut max_label_h = measure_in.max_label_h;
        let max_hint_h = measure_in.max_hint_h;
        let strip = resolve_strip_layout(
            cx.constraints(),
            container_layout,
            seg_layout,
            total_visible,
            cx.scale(),
            measure_in,
            prev_size,
            next_size,
            &self.no_hints_total_w,
            &self.any_short,
        );
        let show_hints = strip.tier == Tier::Full && !strip.overflow;
        if show_hints {
            max_label_h = max_label_h.max(max_hint_h);
        }
        if strip.overflow {
            if let Some(focus) = self.focus_node {
                let _ = cx.measure(focus, Constraints::tight(strip.total_size));
            }
            let seg_constraints = Constraints::tight(Size::new(strip.seg_w, strip.inner_h));
            #[expect(
                clippy::cast_possible_truncation,
                reason = "preset_count <= MAX_SEGMENTS (32)"
            )]
            let (all, all_len) = visible_indices(preset_count as u8, show_custom);
            let anchor = seg.store.read_strip_anchor(rd);
            let base_start = if anchor.rev == self.seen_anchor_rev.get() {
                self.last_win_start.get()
            } else {
                anchor.start
            };
            self.pending_anchor_rev.set(anchor.rev);
            let sel = if seg.momentary {
                None
            } else {
                seg.selection.read_index(rd)
            };
            let sel_pos = sel.and_then(|s| all[..all_len].iter().position(|&idx| idx == s));
            let win_start =
                resolve_strip_window(anchor, base_start, strip.win_len, all_len, sel, sel_pos);
            let win_end = (win_start + strip.win_len).min(all_len);
            if let Some(prev) = self.prev_key {
                let _ = cx.measure(
                    prev,
                    Constraints::tight(Size::new(strip.prev_w, strip.inner_h)),
                );
            }
            for &idx in &all[win_start..win_end] {
                if idx == CUSTOM_INDEX {
                    if let Some(custom_node) = self.custom_node {
                        let _ = cx.measure(custom_node, seg_constraints);
                    }
                } else if let Some(node) = self.seg_nodes[usize::from(idx)] {
                    let _ = cx.measure(node, seg_constraints);
                }
            }
            if let Some(next) = self.next_key {
                let _ = cx.measure(
                    next,
                    Constraints::tight(Size::new(strip.next_w, strip.inner_h)),
                );
            }
        } else {
            self.measure_all_visible(
                cx,
                seg_layout,
                preset_count,
                show_custom,
                show_hints,
                hint_limit,
                strip.total_size,
                strip.seg_w,
                strip.inner_h,
            );
        }
        if let Some(base) = first_baseline.take() {
            let c_insets = container_layout.insets;
            let s_insets = seg_layout.insets;
            let center_y = c_insets.top
                + s_insets.top
                + 0.5 * (strip.inner_h - s_insets.top - s_insets.bottom).max(0.0);
            cx.set_baseline((center_y - 0.5 * max_label_h + base).max(0.0));
        }
        strip.total_size
    }

    fn measured_preset_span(&self, cx: &PlaceCx<'_>) -> (Option<usize>, usize) {
        let mut first: Option<usize> = None;
        let mut end = 0usize;
        for i in 0..self.seg_len {
            if let Some(node) = self.seg_nodes[i]
                && cx.child_size(node).width > 0.0
            {
                if first.is_none() {
                    first = Some(i);
                }
                end = i + 1;
            }
        }
        (first, end)
    }

    fn collect_hint_widths(
        &self,
        cx: &PlaceCx<'_>,
        end_preset: usize,
        overflow: bool,
    ) -> (bool, [f32; MAX_SEGMENTS]) {
        let mut shown = false;
        let mut widths = [0.0_f32; MAX_SEGMENTS];
        if overflow {
            return (false, widths);
        }
        let hint_limit = end_preset.min(self.hint_len);
        for (width_slot, hint_node) in widths
            .iter_mut()
            .zip(self.hint_nodes.iter())
            .take(hint_limit)
        {
            if let Some(hint_node) = *hint_node {
                let h_size = cx.child_size(hint_node);
                if h_size.width > 0.0 && h_size.height > 0.0 {
                    shown = true;
                    *width_slot = h_size.width;
                }
            }
        }
        (shown, widths)
    }

    fn place_run(&self, cx: &mut PlaceCx<'_>, run: PlaceRun) {
        let mut cursor_x = run.container_insets.left;
        let top_y = run.container_insets.top;
        if run.prev_shown
            && let Some(prev) = self.prev_key
        {
            let p_size = cx.child_size(prev);
            cx.place(prev, cursor_x, top_y);
            cursor_x += p_size.width;
        }
        for i in run.preset_run_start..run.end_preset {
            let Some(node) = self.seg_nodes[i] else {
                continue;
            };
            let s_size = cx.child_size(node);
            cx.place(node, cursor_x, top_y);
            if run.hints_shown
                && i < self.hint_len
                && let Some(hint_node) = self.hint_nodes[i]
            {
                let h_size = cx.child_size(hint_node);
                if h_size.width > 0.0 && h_size.height > 0.0 {
                    let hx = (cursor_x + s_size.width - run.seg_insets.right - h_size.width)
                        .max(cursor_x);
                    let inner_h =
                        (s_size.height - run.seg_insets.top - run.seg_insets.bottom).max(0.0);
                    let hy = top_y + run.seg_insets.top + 0.5 * (inner_h - h_size.height).max(0.0);
                    cx.place(hint_node, hx, hy);
                }
            }
            cursor_x += s_size.width;
        }
        if run.custom_shown
            && let Some(custom_node) = self.custom_node
        {
            let c_size = cx.child_size(custom_node);
            cx.place(custom_node, cursor_x, top_y);
            cursor_x += c_size.width;
        }
        if run.next_shown
            && let Some(next) = self.next_key
        {
            cx.place(next, cursor_x, top_y);
        }
    }
}

#[inline]
const fn clamp_focus_slot(f: &mut FocusState, presets: u8, has_custom: bool) -> bool {
    let visible = (f.slot < presets) || (has_custom && f.slot == CUSTOM_INDEX);
    if visible {
        return false;
    }
    let next_slot = if presets > 0 {
        presets - 1
    } else if has_custom {
        CUSTOM_INDEX
    } else {
        return false;
    };
    let changed = f.slot != next_slot;
    f.slot = next_slot;
    changed
}

#[expect(
    clippy::struct_excessive_bools,
    reason = "internal placement parameter bundle"
)]
struct PlaceRun {
    container_insets: crate::feel::EdgeInsets,
    seg_insets: crate::feel::EdgeInsets,
    prev_shown: bool,
    next_shown: bool,
    preset_run_start: usize,
    end_preset: usize,
    custom_shown: bool,
    hints_shown: bool,
}

/// Measure full and short label widths for [`SegmentedBody::measure`].
///
/// When `seg.chars > 0`, full width comes from `seg.chars` tabular zeros and
/// no segment label cell is read (so live label edits run `0` Measure).
fn measure_labels<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>(
    rd: &Rd<'_, lane::Measure>,
    cx: &mut MeasureCx<'_>,
    seg: &Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>,
    preset_count: usize,
    show_custom: bool,
) -> (f32, f32, Option<f32>, f32, bool)
where
    SegL: LabelSource + Clone,
    Cust: CustomSeg,
{
    let mut max_full_w = 0.0_f32;
    let mut max_h = 0.0_f32;
    let mut baseline: Option<f32> = None;
    let mut any_short = false;
    let mut max_short_w = 0.0_f32;

    if seg.chars > 0 {
        let fixed = cx.numeric(zeros_num(seg.chars), seg.style);
        max_full_w = fixed.size.width;
        max_h = fixed.size.height;
        baseline = fixed.first_baseline;
        for i in 0..preset_count {
            if let Some(item) = seg.segments.get(i) {
                if let Some(ref short) = item.short {
                    any_short = true;
                    let m = short.measure_value(cx, seg.style);
                    max_short_w = max_short_w.max(m.size.width);
                } else {
                    max_short_w = max_short_w.max(max_full_w);
                }
            }
        }
        if show_custom && let Some(item) = seg.custom.as_seg() {
            if let Some(ref short) = item.short {
                any_short = true;
                let m = short.measure_value(cx, seg.style);
                max_short_w = max_short_w.max(m.size.width);
            } else {
                max_short_w = max_short_w.max(max_full_w);
            }
        }
        return (max_full_w, max_h, baseline, max_short_w, any_short);
    }

    for i in 0..preset_count {
        let Some(item) = seg.segments.get(i) else {
            continue;
        };
        let m = item.label.measure_source(rd, cx, seg.style);
        max_full_w = max_full_w.max(m.size.width);
        max_h = max_h.max(m.size.height);
        if baseline.is_none() {
            baseline = m.first_baseline;
        }
        if let Some(ref short) = item.short {
            any_short = true;
            let sm = short.measure_value(cx, seg.style);
            max_short_w = max_short_w.max(sm.size.width);
        } else {
            max_short_w = max_short_w.max(m.size.width);
        }
    }
    if show_custom && let Some(item) = seg.custom.as_seg() {
        let m = item.label.measure_source(rd, cx, seg.style);
        max_full_w = max_full_w.max(m.size.width);
        max_h = max_h.max(m.size.height);
        if baseline.is_none() {
            baseline = m.first_baseline;
        }
        if let Some(ref short) = item.short {
            any_short = true;
            let sm = short.measure_value(cx, seg.style);
            max_short_w = max_short_w.max(sm.size.width);
        } else {
            max_short_w = max_short_w.max(m.size.width);
        }
    }
    (max_full_w, max_h, baseline, max_short_w, any_short)
}

// ---------------------------------------------------------------------------
// FocusAnchor: sole Tab stop (no POINTER, no render segment)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
struct FocusAnchor<St, Sel, Cnt, Blk, Dis, Act> {
    store: St,
    selection: Sel,
    count: Cnt,
    blocked: Blk,
    disabled: Dis,
    on_change: Act,
    preset_cap: u8,
    variant: Variant,
    has_custom: bool,
    momentary: bool,
    enabled: bool,
}

impl<St, Sel, Cnt, Blk, Dis, Act> Widget for FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>
where
    St: SegmentedStore,
    Sel: IndexSource,
    Cnt: CountSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Act: OnSelect,
{
    type Body = FocusAnchorBody<St, Sel, Cnt, Blk, Dis, Act>;

    fn spec(&self) -> MountSpec {
        let flags = if self.enabled && (self.preset_cap > 0 || self.has_custom) {
            NodeFlags::FOCUSABLE | NodeFlags::TAB_CONTROL
        } else {
            NodeFlags::NONE
        };
        MountSpec {
            flags,
            ..MountSpec::new(kinds::SEGMENTED_FOCUS)
        }
    }

    fn make() -> Self::Body {
        FocusAnchorBody {
            space_down: false,
            marker: PhantomData,
        }
    }
}

struct FocusAnchorBody<St, Sel, Cnt, Blk, Dis, Act> {
    space_down: bool,
    marker: Marker<FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>>,
}

/// Build the ordered list of currently visible segment logical indices
/// (`0..preset_count`, plus optional [`CUSTOM_INDEX`]) on the stack.
fn visible_indices(preset_count: u8, show_custom: bool) -> ([u8; MAX_SEGMENTS + 1], usize) {
    let mut out = [0u8; MAX_SEGMENTS + 1];
    let n = usize::from(preset_count).min(MAX_SEGMENTS);
    for (i, slot) in out.iter_mut().enumerate().take(n) {
        #[expect(clippy::cast_possible_truncation, reason = "i < MAX_SEGMENTS (32)")]
        {
            *slot = i as u8;
        }
    }
    let len = if show_custom {
        out[n] = CUSTOM_INDEX;
        n + 1
    } else {
        n
    };
    (out, len)
}

impl<St, Sel, Cnt, Blk, Dis, Act> FocusAnchorBody<St, Sel, Cnt, Blk, Dis, Act>
where
    St: SegmentedStore,
    Sel: IndexSource,
    Cnt: CountSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Act: OnSelect,
{
    fn handle_focus_gained(
        cx: &mut EventCx<'_>,
        a: FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>,
        visible: bool,
    ) {
        let lease = cx.lease();
        let preset_count = a
            .count
            .peek_count(lease)
            .unwrap_or(a.preset_cap)
            .min(a.preset_cap);
        let sel = if a.momentary {
            None
        } else {
            a.selection.peek_index(lease)
        };
        let show_custom = a.has_custom && !a.momentary && sel == Some(CUSTOM_INDEX);
        let dis_mask = a.disabled.peek_mask(lease);
        let prev_focus = a.store.peek_focus(lease);
        let (indices, len) = visible_indices(preset_count, show_custom);

        let candidate = if a.momentary {
            Some(prev_focus.slot)
        } else {
            sel
        };
        let slot = candidate
            .filter(|&c| indices[..len].contains(&c) && !mask_bit(dis_mask, c))
            .or_else(|| {
                indices[..len]
                    .iter()
                    .copied()
                    .find(|&idx| !mask_bit(dis_mask, idx))
            })
            .unwrap_or(0);
        a.store.write_in_event(cx, |st, marks| {
            st.focus.set(marks, FocusState { visible, slot });
        });
        if a.variant == Variant::Strip
            && let Some(pos) = indices[..len].iter().position(|&idx| idx == slot)
        {
            ensure_pos_visible_in_event(cx, a.store, pos, sel);
        }
    }

    fn handle_nav_key(
        cx: &mut EventCx<'_>,
        a: FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>,
        key: NamedKey,
    ) {
        let lease = cx.lease();
        let preset_count = a
            .count
            .peek_count(lease)
            .unwrap_or(a.preset_cap)
            .min(a.preset_cap);
        let sel = if a.momentary {
            None
        } else {
            a.selection.peek_index(lease)
        };
        let show_custom = a.has_custom && !a.momentary && sel == Some(CUSTOM_INDEX);
        let dis_mask = a.disabled.peek_mask(lease);
        let blk_mask = a.blocked.peek_mask(lease);
        let cur_focus = a.store.peek_focus(lease);
        let (indices, len) = visible_indices(preset_count, show_custom);
        if len == 0 {
            return;
        }
        let active = if a.momentary {
            cur_focus.slot
        } else {
            sel.unwrap_or(cur_focus.slot)
        };
        let cur_pos = indices[..len]
            .iter()
            .position(|&idx| idx == active)
            .unwrap_or(0);
        let target = match key {
            NamedKey::ArrowLeft => (0..cur_pos)
                .rev()
                .map(|p| indices[p])
                .find(|&idx| !mask_bit(dis_mask, idx)),
            NamedKey::ArrowRight => ((cur_pos + 1)..len)
                .map(|p| indices[p])
                .find(|&idx| !mask_bit(dis_mask, idx)),
            NamedKey::Home => indices[..len]
                .iter()
                .copied()
                .find(|&idx| !mask_bit(dis_mask, idx)),
            NamedKey::End => indices[..len]
                .iter()
                .rev()
                .copied()
                .find(|&idx| !mask_bit(dis_mask, idx)),
            _ => None,
        };
        let Some(next_idx) = target else {
            return;
        };
        if a.momentary {
            a.store.write_in_event(cx, |st, marks| {
                st.focus.set(
                    marks,
                    FocusState {
                        visible: true,
                        slot: next_idx,
                    },
                );
            });
            if a.variant == Variant::Strip
                && let Some(next_pos) = indices[..len].iter().position(|&idx| idx == next_idx)
            {
                ensure_pos_visible_in_event(cx, a.store, next_pos, None);
            }
            return;
        }
        if next_idx != active || mask_bit(blk_mask, next_idx) {
            a.on_change.select(cx.lease(), next_idx);
        }
        if !mask_bit(blk_mask, next_idx) {
            a.store.write_in_event(cx, |st, marks| {
                st.focus.set(
                    marks,
                    FocusState {
                        visible: true,
                        slot: next_idx,
                    },
                );
            });
            if a.variant == Variant::Strip
                && let Some(next_pos) = indices[..len].iter().position(|&idx| idx == next_idx)
            {
                let cur_sel = a.selection.peek_index(cx.lease());
                ensure_pos_visible_in_event(cx, a.store, next_pos, cur_sel);
            }
        }
    }

    fn activate_focused(cx: &mut EventCx<'_>, a: FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>) {
        let lease = cx.lease();
        let preset_count = a
            .count
            .peek_count(lease)
            .unwrap_or(a.preset_cap)
            .min(a.preset_cap);
        let sel = if a.momentary {
            None
        } else {
            a.selection.peek_index(lease)
        };
        let show_custom = a.has_custom && !a.momentary && sel == Some(CUSTOM_INDEX);
        let (indices, len) = visible_indices(preset_count, show_custom);
        if len == 0 {
            return;
        }
        let dis_mask = a.disabled.peek_mask(lease);
        let cur_focus = a.store.peek_focus(lease);
        let slot = if a.momentary {
            Some(cur_focus.slot).filter(|s| indices[..len].contains(s))
        } else {
            sel.filter(|s| indices[..len].contains(s))
                .or_else(|| Some(cur_focus.slot).filter(|s| indices[..len].contains(s)))
        };
        if let Some(slot) = slot
            && !mask_bit(dis_mask, slot)
        {
            a.on_change.select(cx.lease(), slot);
        }
    }
}

impl<St, Sel, Cnt, Blk, Dis, Act> Body for FocusAnchorBody<St, Sel, Cnt, Blk, Dis, Act>
where
    St: SegmentedStore,
    Sel: IndexSource,
    Cnt: CountSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Act: OnSelect,
{
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::ZERO)
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(themed) = cx.widget::<FocusAnchor<St, Sel, Cnt, Blk, Dis, Act>>() else {
            return Handled::No;
        };
        let a = themed.widget;
        if matches!(*event, Event::FocusLost | Event::Cancel) {
            self.space_down = false;
            a.store.write_in_event(cx, |st, marks| {
                st.focus.edit_if(marks, |f| {
                    let changed = f.visible;
                    f.visible = false;
                    ((), changed)
                });
            });
            return Handled::No;
        }
        if !a.enabled {
            self.space_down = false;
            return Handled::No;
        }

        match *event {
            Event::FocusGained { visible, .. } => {
                Self::handle_focus_gained(cx, a, visible);
                Handled::No
            }
            Event::Key {
                key: Key::Named(key),
                pressed,
                repeat,
                modifiers,
                ..
            } if modifiers.is_empty() => match (key, pressed) {
                (
                    NamedKey::ArrowLeft | NamedKey::ArrowRight | NamedKey::Home | NamedKey::End,
                    true,
                ) => {
                    Self::handle_nav_key(cx, a, key);
                    Handled::Yes
                }
                (
                    NamedKey::ArrowLeft
                    | NamedKey::ArrowRight
                    | NamedKey::Home
                    | NamedKey::End
                    | NamedKey::Enter,
                    false,
                ) => Handled::Yes,
                (NamedKey::Enter, true) => {
                    if !repeat {
                        Self::activate_focused(cx, a);
                    }
                    Handled::Yes
                }
                (NamedKey::Space, true) if self.space_down || !repeat => {
                    self.space_down = true;
                    Handled::Yes
                }
                (NamedKey::Space, false) if self.space_down => {
                    self.space_down = false;
                    Self::activate_focused(cx, a);
                    Handled::Yes
                }
                _ => Handled::No,
            },
            _ => Handled::No,
        }
    }
}

// ---------------------------------------------------------------------------
// GroupSegment: individual segment child node
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
struct GroupSegment<St, Sel, Blk, Dis, Act, L> {
    store: St,
    selection: Sel,
    blocked: Blk,
    disabled: Dis,
    on_change: Act,
    label: L,
    short: Option<Text>,
    style: StyleId,
    part: Part,
    finish: Finish,
    reserve_glyphs: u32,
    chars: u8,
    index: u8,
    slot: u8,
    preset_cap: u8,
    has_custom: bool,
    momentary: bool,
    group_enabled: bool,
}

impl<St, Sel, Blk, Dis, Act, L> Widget for GroupSegment<St, Sel, Blk, Dis, Act, L>
where
    St: SegmentedStore,
    Sel: IndexSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Act: OnSelect,
    L: LabelSource,
{
    type Body = GroupSegmentBody<St, Sel, Blk, Dis, Act, L>;

    fn spec(&self) -> MountSpec {
        let chassis = self.part.chassis();
        let short_len = self
            .short
            .as_ref()
            .map_or(0, |s| u32::try_from(s.len()).unwrap_or(u32::MAX));
        let glyphs = self
            .reserve_glyphs
            .max(short_len)
            .max(u32::from(self.chars));
        MountSpec {
            // POINTER + CURSOR only (NO FOCUSABLE: clicking selects without
            // stealing focus; Tab visits FocusAnchor once for the whole group).
            flags: NodeFlags::POINTER | NodeFlags::CURSOR,
            reserve: chassis.reserve.glyph_run(glyphs).glyph_run(glyphs),
            rows: chassis.rows,
            ..MountSpec::new(kinds::SEGMENTED_ITEM).segment(chassis.segment)
        }
    }

    fn make() -> Self::Body {
        GroupSegmentBody {
            interaction: Interaction::default(),
            motion: ChassisMotion::new(),
            last_disabled: false,
            marker: PhantomData,
        }
    }
}

/// Body of an individual segment inside [`Segmented`].
///
/// Holds transient pointer [`Interaction`] and chassis motion state, paints
/// [`Part::GROUP_SEGMENT`] with positioned radii/seams and flush
/// [`Part::SEGMENT_RING`], and handles pointer clicks without stealing keyboard
/// focus.
pub struct GroupSegmentBody<St, Sel, Blk, Dis, Act, L> {
    interaction: Interaction,
    motion: ChassisMotion,
    last_disabled: bool,
    marker: Marker<GroupSegment<St, Sel, Blk, Dis, Act, L>>,
}

impl<St, Sel, Blk, Dis, Act, L> GroupSegmentBody<St, Sel, Blk, Dis, Act, L>
where
    L: LabelSource,
{
    #[expect(
        clippy::too_many_arguments,
        reason = "label paint helper shared by fast and styled paths"
    )]
    fn paint_label(
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        seg: &GroupSegment<St, Sel, Blk, Dis, Act, L>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        slot: SlotLayout,
        ink: Token,
    ) {
        if ink == Token::Clear {
            return;
        }
        let insets = recipe.layout.insets;
        let inner_w = (size.width - insets.left - insets.right).max(0.0);
        let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
        let label_area_w = if slot.hint_w > 0.0 {
            (inner_w - slot.hint_w - HINT_GAP).max(0.0)
        } else {
            inner_w
        };
        let center_x = insets.left + 0.5 * label_area_w;
        let center_y = insets.top + 0.5 * inner_h + press_dy(recipe, state);
        let paint = look.paint(ink);
        if slot.short
            && let Some(ref short) = seg.short
        {
            cx.text_str_within(
                [center_x, center_y],
                short.as_str(),
                seg.style,
                label_area_w,
                Align2::CENTER_CENTER,
                paint,
            );
        } else {
            seg.label.paint_source(
                rd,
                cx,
                [center_x, center_y],
                seg.style,
                Align2::CENTER_CENTER,
                paint,
                LabelSlot::NONE,
            );
        }
    }

    #[cold]
    #[inline(never)]
    #[expect(
        clippy::too_many_arguments,
        reason = "cold styled paint path outlined from GroupSegmentBody::paint"
    )]
    fn paint_cold(
        &mut self,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        seg: &GroupSegment<St, Sel, Blk, Dis, Act, L>,
        look: Look,
        recipe: &Recipe,
        state: State,
        size: Size,
        slot: SlotLayout,
        ring: Option<&Recipe>,
    ) {
        let tracks_size = self.motion.tracks_size();
        let chassis_row = tracks_size.then(|| self.motion.chassis_row(cx)).flatten();
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height])
            .run(slot.position, slot.axis)
            .ring(ring);
        let muted = look.muted().contains(Mute::MOTION);
        let fade_mask = if muted { 0 } else { self.motion.fade_mask() };
        let ring_fade = !muted && self.motion.ring_fade();
        let fade_row = cx.row(1);
        let ink = paint_part_styled(cx, look, part, chassis_row, fade_row, fade_mask, ring_fade);
        if let Some(row) = chassis_row {
            cx.group(row, |cx| {
                Self::paint_label(rd, cx, seg, look, recipe, state, size, slot, ink);
            });
        } else {
            Self::paint_label(rd, cx, seg, look, recipe, state, size, slot, ink);
        }
    }
}

impl<St, Sel, Blk, Dis, Act, L> Body for GroupSegmentBody<St, Sel, Blk, Dis, Act, L>
where
    St: SegmentedStore,
    Sel: IndexSource,
    Blk: MaskSource,
    Dis: MaskSource,
    Act: OnSelect,
    L: LabelSource,
{
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.constraints().constrain(Size::ZERO)
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            if !cx.is_recheck() {
                self.interaction.release();
            }
            return;
        }
        let themed = rd.widget::<GroupSegment<St, Sel, Blk, Dis, Act, L>>();
        let seg = &themed.widget;
        let look = themed.look;
        let recipe = look.recipe(rd, seg.part, seg.finish);
        let slot = seg.store.read_slot(rd, usize::from(seg.slot));
        let focus = seg.store.read_focus(rd);
        let sel = if seg.momentary {
            None
        } else {
            seg.selection.read_index(rd)
        };
        let blocked_mask = seg.blocked.read_mask(rd);
        let disabled_mask = seg.disabled.read_mask(rd);

        let disabled = !seg.group_enabled || mask_bit(disabled_mask, seg.index);
        let blocked = !disabled && mask_bit(blocked_mask, seg.index);
        let selected = !seg.momentary && sel == Some(seg.index);

        if !cx.is_recheck() {
            self.last_disabled = disabled;
            if disabled {
                self.interaction.release();
            }
            self.motion.note_size(cx, size);
        }

        let state = segment_state(self.interaction, disabled, blocked, selected);
        let ring = if focus.visible && !disabled {
            let ring_target = if seg.momentary {
                focus.slot == seg.index
            } else if let Some(s) = sel
                && ((s == CUSTOM_INDEX && seg.has_custom) || s < seg.preset_cap)
                && !mask_bit(disabled_mask, s)
            {
                s == seg.index
            } else {
                focus.slot == seg.index
            };
            if ring_target {
                seg.part.ring().map(|r| look.recipe(rd, r, seg.finish))
            } else {
                None
            }
        } else {
            None
        };

        if !self.motion.is_active() {
            let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height])
                .run(slot.position, slot.axis)
                .ring(ring);
            let ink = paint_part(cx, look, part);
            Self::paint_label(rd, cx, seg, look, recipe, state, size, slot, ink);
            return;
        }

        self.paint_cold(rd, cx, seg, look, recipe, state, size, slot, ring);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let themed = rd.widget::<GroupSegment<St, Sel, Blk, Dis, Act, L>>();
        self.motion
            .write_props(cx, themed.look, themed.widget.group_enabled);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(themed) = cx.widget::<GroupSegment<St, Sel, Blk, Dis, Act, L>>() else {
            return Handled::No;
        };
        let (
            look,
            store,
            selection,
            blk,
            dis,
            on_change,
            part,
            finish,
            index,
            momentary,
            group_enabled,
        ) = (
            themed.look,
            themed.widget.store,
            themed.widget.selection,
            themed.widget.blocked,
            themed.widget.disabled,
            themed.widget.on_change,
            themed.widget.part,
            themed.widget.finish,
            themed.widget.index,
            themed.widget.momentary,
            themed.widget.group_enabled,
        );

        let lease = cx.lease();
        let disabled = !group_enabled || mask_bit(dis.peek_mask(lease), index);
        self.last_disabled = disabled;
        let blocked = !disabled && mask_bit(blk.peek_mask(lease), index);
        let selected =
            !disabled && !blocked && !momentary && selection.peek_index(lease) == Some(index);

        if matches!(
            event,
            Event::Down {
                button: kui_core::input::Button::Primary,
                ..
            }
        ) {
            store.write_in_event(cx, |st, marks| {
                st.focus.edit_if(marks, |f| {
                    let changed = f.visible;
                    f.visible = false;
                    ((), changed)
                });
            });
        }

        let out = chassis::react_with(
            cx,
            &mut self.interaction,
            &mut self.motion,
            event,
            chassis::ReactSpec {
                target: chassis::ControlTarget::new(look, part, finish, !disabled),
                pinned: None,
                checked: (!momentary).then_some(selected),
                fx: FxOverride::Theme,
            },
            |i| segment_state(i, disabled, blocked, selected),
        );
        if out.activate && !disabled {
            on_change.select(cx.lease(), index);
        }
        out.handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let themed = cx.widget::<GroupSegment<St, Sel, Blk, Dis, Act, L>>()?;
        let enabled = themed.widget.group_enabled && !self.last_disabled;
        Some(control_cursor(enabled))
    }
}
