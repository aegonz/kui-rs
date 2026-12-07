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
use crate::ui::Ui;
use crate::widget::Widget;

use super::hint::{Hint, zeros_num};
use super::sources::{
    BoolSource, CountSource, CustomSeg, HintList, IndexSource, MaskSource, OnSelect, SegmentedStore,
};
use super::{
    CUSTOM_INDEX, CUSTOM_SLOT, FocusState, InlineList, MAX_SEGMENTS, SegmentedState, SlotLayout,
    Variant,
};

/// Horizontal gap in logical points between a segment's label and its inline
/// keycap [`Hint`] when hints are visible.
const HINT_GAP: f32 = 4.0;

/// Key assigned to the sole Tab-stop [`FocusAnchor`] child inside
/// [`SegmentedBody::build`].
const FOCUS_KEY: u64 = 0;

/// Base key for preset segment children (`SEG_KEY_BASE + i`).
const SEG_KEY_BASE: u64 = 1;

/// Key for the optional trailing custom segment child.
const CUSTOM_KEY: u64 = 100;

/// Base key for embedded [`Hint`] children (`HINT_KEY_BASE + i`).
const HINT_KEY_BASE: u64 = 200;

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
/// let seg = Seg::new("CALL").short("C").finish(Finish::Positive);
/// assert_eq!(seg.label.as_str(), "CALL");
/// assert_eq!(seg.short.as_ref().map(kui_widgets::Text::as_str), Some("C"));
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
/// [`Part::SegmentGroup`], [`Part::GroupSegment`], [`Part::SegmentRing`], and
/// [`Part::Hint`].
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
    /// Set the visual [`Variant`] (`Variant::Group` is implemented in `MT-19`;
    /// `Variant::Strip` windowing lands in `MT-20`).
    #[must_use]
    pub const fn variant(mut self, variant: Variant) -> Self {
        self.variant = variant;
        self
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
        let chassis = Part::SegmentGroup.chassis();
        MountSpec {
            // POINTER absorbs clicks on cushion insets without taking focus
            // (no FOCUSABLE: the sole Tab stop is FocusAnchor).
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
            no_hints_total_w: Cell::new(0.0),
            any_short: Cell::new(false),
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
/// [`Part::SegmentGroup`] cushion shell.
pub struct SegmentedBody<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act> {
    focus_node: Option<NodeId>,
    seg_nodes: [Option<NodeId>; MAX_SEGMENTS],
    seg_len: usize,
    custom_node: Option<NodeId>,
    hint_nodes: [Option<NodeId>; MAX_SEGMENTS],
    hint_len: usize,
    /// Constraint-independent width required by full labels without hints,
    /// computed in `Measure` and read in `Place` to detect `Tier::Short`
    /// cleanly even after dry queries.
    no_hints_total_w: Cell<f32>,
    /// Whether any currently active segment provides a `.short(...)` fallback.
    any_short: Cell<bool>,
    #[expect(
        clippy::type_complexity,
        reason = "mirrors Segmented's zero-overhead monomorphized source parameters"
    )]
    marker: Marker<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>,
}

/// Ceil `v` up to a whole device pixel at `scale` (minimum `0.0`).
#[inline]
fn ceil_px(v: f32, scale: f32) -> f32 {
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
fn floor_px(v: f32, scale: f32) -> f32 {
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
enum Tier {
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
        let mut ui = Ui::new(cx.kids(), themed.look);

        #[expect(
            clippy::cast_possible_truncation,
            reason = "segments.len() <= MAX_SEGMENTS (32)"
        )]
        let preset_cap = seg.segments.len() as u8;

        self.focus_node = ui.key(FOCUS_KEY).add(FocusAnchor {
            store: seg.store,
            selection: seg.selection,
            count: seg.count,
            blocked: seg.blocked,
            disabled: seg.disabled,
            on_change: seg.on_change,
            preset_cap,
            has_custom: Cust::PRESENT,
            momentary: seg.momentary,
            enabled: seg.enabled,
        });

        self.seg_nodes = [None; MAX_SEGMENTS];
        self.seg_len = seg.segments.len();
        for i in 0..self.seg_len {
            let Some(item) = seg.segments.get(i) else {
                continue;
            };
            #[expect(clippy::cast_possible_truncation, reason = "i < MAX_SEGMENTS (32)")]
            let idx = i as u8;
            self.seg_nodes[i] = ui.key(SEG_KEY_BASE + i as u64).add(GroupSegment {
                store: seg.store,
                selection: seg.selection,
                blocked: seg.blocked,
                disabled: seg.disabled,
                on_change: seg.on_change,
                label: item.label.clone(),
                short: item.short.clone(),
                style: seg.style,
                finish: item.finish,
                reserve_glyphs: item.reserve_glyphs,
                chars: seg.chars,
                index: idx,
                slot: idx,
                preset_cap,
                has_custom: Cust::PRESENT,
                momentary: seg.momentary,
                group_enabled: seg.enabled,
            });
        }

        self.custom_node = seg.custom.as_seg().and_then(|item| {
            #[expect(clippy::cast_possible_truncation, reason = "CUSTOM_SLOT == 32")]
            let slot = CUSTOM_SLOT as u8;
            ui.key(CUSTOM_KEY).add(GroupSegment {
                store: seg.store,
                selection: seg.selection,
                blocked: seg.blocked,
                disabled: seg.disabled,
                on_change: seg.on_change,
                label: item.label.clone(),
                short: item.short.clone(),
                style: seg.style,
                finish: item.finish,
                reserve_glyphs: item.reserve_glyphs,
                chars: seg.chars,
                index: CUSTOM_INDEX,
                slot,
                preset_cap,
                has_custom: Cust::PRESENT,
                momentary: seg.momentary,
                group_enabled: seg.enabled,
            })
        });

        self.hint_nodes = [None; MAX_SEGMENTS];
        self.hint_len = seg.hints.len().min(MAX_SEGMENTS);
        for i in 0..self.hint_len {
            let Some(hint) = seg.hints.get(i) else {
                continue;
            };
            self.hint_nodes[i] = ui.key(HINT_KEY_BASE + i as u64).add(hint.clone());
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let seg = &themed.widget;
        let group_layout = themed.look.layout(rd, Part::SegmentGroup);
        let seg_layout = themed.look.layout(rd, Part::GroupSegment);

        let preset_count = seg
            .count
            .read_count(rd)
            .map_or(self.seg_len, usize::from)
            .min(self.seg_len);

        // Read selection in Measure ONLY when a `.custom(...)` segment is
        // attached so standard toggles never run Measure on a flip.
        let show_custom = Cust::PRESENT
            && !seg.momentary
            && self.custom_node.is_some()
            && seg.selection.read_index(rd) == Some(CUSTOM_INDEX);

        let total_visible = preset_count + usize::from(show_custom);
        if total_visible == 0 {
            self.no_hints_total_w.set(0.0);
            self.any_short.set(false);
            return cx.constraints().constrain(Size::ZERO);
        }

        let scale = cx.scale();
        let (max_full_w, mut max_label_h, mut first_baseline, max_short_w, any_short) =
            measure_labels(rd, cx, seg, preset_count, show_custom);

        let hint_limit = preset_count.min(self.hint_len);
        let (any_hint, max_hint_w, max_hint_h) =
            self.dry_measure_hints(cx, hint_limit, Constraints::loose(cx.constraints().max));

        let (tier, total_size, seg_w, inner_h) = resolve_group_layout(
            cx.constraints(),
            group_layout,
            seg_layout,
            total_visible,
            scale,
            GroupMeasureIn {
                max_full_w,
                max_short_w,
                max_label_h,
                max_hint_w,
                max_hint_h,
                any_hint,
                any_short,
            },
            &self.no_hints_total_w,
            &self.any_short,
        );
        let show_hints = tier == Tier::Full;
        if show_hints {
            max_label_h = max_label_h.max(max_hint_h);
        }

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

        if let Some(base) = first_baseline.take() {
            let group_insets = group_layout.insets;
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
        let group_layout = themed.look.layout(rd, Part::SegmentGroup);
        let seg_layout = themed.look.layout(rd, Part::GroupSegment);
        let group_insets = group_layout.insets;
        let seg_insets = seg_layout.insets;

        if let Some(focus) = self.focus_node {
            cx.place(focus, 0.0, 0.0);
        }

        let mut active_presets = 0usize;
        for i in 0..self.seg_len {
            if let Some(node) = self.seg_nodes[i]
                && cx.child_size(node).width > 0.0
            {
                active_presets = i + 1;
            }
        }
        let show_custom = self
            .custom_node
            .is_some_and(|node| cx.child_size(node).width > 0.0);
        let total_visible = active_presets + usize::from(show_custom);
        if total_visible == 0 {
            return;
        }

        let mut hints_shown = false;
        let mut hint_widths = [0.0_f32; MAX_SEGMENTS];
        let hint_limit = active_presets.min(self.hint_len);
        for (width_slot, hint_node) in hint_widths
            .iter_mut()
            .zip(self.hint_nodes.iter())
            .take(hint_limit)
        {
            if let Some(hint_node) = *hint_node {
                let h_size = cx.child_size(hint_node);
                if h_size.width > 0.0 && h_size.height > 0.0 {
                    hints_shown = true;
                    *width_slot = h_size.width;
                }
            }
        }

        let scale = cx.scale();
        let short = self.any_short.get()
            && !hints_shown
            && device_px(self.no_hints_total_w.get(), scale) > device_px(cx.size().width, scale);

        let mut cursor_x = group_insets.left;
        let top_y = group_insets.top;
        for i in 0..active_presets {
            let Some(node) = self.seg_nodes[i] else {
                continue;
            };
            let s_size = cx.child_size(node);
            cx.place(node, cursor_x, top_y);
            if hints_shown
                && i < self.hint_len
                && let Some(hint_node) = self.hint_nodes[i]
            {
                let h_size = cx.child_size(hint_node);
                if h_size.width > 0.0 && h_size.height > 0.0 {
                    let hx =
                        (cursor_x + s_size.width - seg_insets.right - h_size.width).max(cursor_x);
                    let inner_h = (s_size.height - seg_insets.top - seg_insets.bottom).max(0.0);
                    let hy = top_y + seg_insets.top + 0.5 * (inner_h - h_size.height).max(0.0);
                    cx.place(hint_node, hx, hy);
                }
            }
            cursor_x += s_size.width;
        }
        if show_custom && let Some(custom_node) = self.custom_node {
            cx.place(custom_node, cursor_x, top_y);
        }

        #[expect(
            clippy::cast_possible_truncation,
            reason = "active_presets <= MAX_SEGMENTS (32)"
        )]
        let preset_count_u8 = active_presets as u8;
        seg.store.write_in_place(cx, move |st, marks| {
            let count = usize::from(preset_count_u8);
            let total = count + usize::from(show_custom);
            for (i, &hint_w) in hint_widths.iter().enumerate().take(count) {
                let layout = SlotLayout {
                    position: run_position(i, total),
                    axis: Axis::Row,
                    short,
                    hint_w,
                };
                st.slots[i].set(marks, layout);
            }
            if show_custom {
                let layout = SlotLayout {
                    position: run_position(count, total),
                    axis: Axis::Row,
                    short,
                    hint_w: 0.0,
                };
                st.slots[CUSTOM_SLOT].set(marks, layout);
            }
            st.focus.edit_if(marks, |f| {
                let visible = (f.slot < preset_count_u8) || (show_custom && f.slot == CUSTOM_INDEX);
                if visible {
                    return ((), false);
                }
                let next_slot = if preset_count_u8 > 0 {
                    preset_count_u8 - 1
                } else if show_custom {
                    CUSTOM_INDEX
                } else {
                    return ((), false);
                };
                let changed = f.slot != next_slot;
                f.slot = next_slot;
                ((), changed)
            });
        });
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let themed = rd.widget::<Segmented<St, Sel, SegL, Cust, Cnt, Blk, Dis, Hnt, Act>>();
        let look = themed.look;
        let recipe = look.recipe(rd, Part::SegmentGroup, Finish::Neutral);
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

struct GroupMeasureIn {
    max_full_w: f32,
    max_short_w: f32,
    max_label_h: f32,
    max_hint_w: f32,
    max_hint_h: f32,
    any_hint: bool,
    any_short: bool,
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
            NodeFlags::FOCUSABLE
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
        let chassis = Part::GroupSegment.chassis();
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
/// [`Part::GroupSegment`] with positioned radii/seams and flush
/// [`Part::SegmentRing`], and handles pointer clicks without stealing keyboard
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
            return;
        }
        let themed = rd.widget::<GroupSegment<St, Sel, Blk, Dis, Act, L>>();
        let seg = &themed.widget;
        let look = themed.look;
        let recipe = look.recipe(rd, Part::GroupSegment, seg.finish);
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
                Part::GroupSegment
                    .ring()
                    .map(|r| look.recipe(rd, r, seg.finish))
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
        let (look, store, selection, blk, dis, on_change, finish, index, momentary, group_enabled) = (
            themed.look,
            themed.widget.store,
            themed.widget.selection,
            themed.widget.blocked,
            themed.widget.disabled,
            themed.widget.on_change,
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
                target: chassis::ControlTarget::new(look, Part::GroupSegment, finish, !disabled),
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
