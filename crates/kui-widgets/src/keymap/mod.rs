//! Keymap sheet ([`Keymap`]) and inline legend strip ([`Legend`]) widgets.
//!
//! Both widgets take plain-data [`KeymapRow`] slices — carrying an inline
//! keycap (`InlineText<12>`), a label source, and a state source — keeping
//! `kui-widgets` completely independent of any hotkey or action-routing crate:
//!
//! - **Per-row repaint:** each row or legend segment mounts as its own leaf
//!   node reading only its own label and state cells, so an action state
//!   update repaints solely that row (`1` Paint, `0` Build, `0` Measure, `0`
//!   Place, `0` allocations). With [`Keymap::label_chars`] /
//!   [`Legend::label_chars`], live label cell updates likewise run `0` Measure
//!   and repaint solely that row; they allocate nothing for a value already in
//!   the shape cache, while a value drawn for the first time is shaped in
//!   Paint, which allocates (as any text does on a shaping miss).
//! - **Follows held modifiers in Paint:** [`Keymap::modifiers`] and
//!   [`Legend::modifiers`] accept a `Local<Modifiers>`, `Latest<Modifiers>`,
//!   `Shared<Modifiers>`, or `Memo<Modifiers>` cell read strictly in `Paint`
//!   (and only by modifier-sensitive rows), switching text on `Shift` (or
//!   other modifiers) with `0` Build, `0` Measure, `0` Place, and `0`
//!   allocations.
//! - **Theme-driven keycaps:** every keycap is drawn through [`Part::Hint`]
//!   (`State::Idle` when ready/active, `State::Disabled` when blocked or
//!   disabled), with label ink from [`Token`] / [`Tone`] and zero colour or
//!   geometry literals.
//! - **Overlay-ready:** mount [`Keymap`] directly inside a [`crate::Clip`] or
//!   [`crate::Surface::clipped`] `?` overlay; while unmounted (closed), none
//!   of its row cells or memos are read.

mod sources;

use std::cell::Cell;
use std::marker::PhantomData;
use std::sync::Arc;

use kui_core::cells::{ByPtr, Word};
use kui_core::input::Modifiers;
use kui_core::layout::{Align2, Constraints, Size, device_px, snap};
use kui_core::node::{MountSpec, NodeFlags, NodeKind};
use kui_core::numeric::MAX_NUM_BYTES;
use kui_core::phase::{Body, BuildCx, MeasureCx, PaintCx, PlaceCx, Rd, TextSize, lane};
use kui_text::StyleId;

use crate::control::chrome_px;
use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::label::{LabelSlot, mark_num};
use crate::look::WidgetProps;
use crate::non_negative;
use crate::segmented::zeros_num;
use crate::text::{InlineText, Text};
use crate::theme::{Token, Tone};
use crate::ui::{Lay, Ui};
use crate::widget::Widget;

pub use sources::{
    IntoKeycap, KeymapLabelCell, KeymapLabelSource, KeymapLabelValue, KeymapStateCell,
    KeymapStateSource, ModText, ModifiersSource,
};

/// Maximum UTF-8 byte length of a keycap label inside [`KeymapRow::key`].
pub const KEYCAP_CAP: usize = 12;

/// Maximum rows rendered by one [`Keymap`] or [`Legend`] widget.
pub const MAX_KEYMAP_ROWS: usize = 64;

/// Inline row storage capacity (`<= 8` rows allocate nothing on `Build`).
const INLINE_ROW_CAP: usize = 8;

/// Default vertical spacing (logical points) between [`Keymap`] rows.
const DEFAULT_ROW_GAP: f32 = 6.0;

/// Default horizontal spacing (logical points) between [`Legend`] items.
const DEFAULT_LEGEND_GAP: f32 = 12.0;

/// Default gap (logical points) between keycap and label in a [`Keymap`] row.
const DEFAULT_KEYMAP_KEY_GAP: f32 = 8.0;

/// Default gap (logical points) between keycap and label in a [`Legend`] item.
const DEFAULT_LEGEND_KEY_GAP: f32 = 5.0;

/// Child key offset for row / legend-item leaf nodes.
const ROW_KEY_BASE: u64 = 1;

/// Visual availability / status of one action row in [`Keymap`] or [`Legend`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum KeymapStatus {
    /// Action is enabled and ready to fire.
    #[default]
    Ready = 0,
    /// Action is active, latched, or staged.
    Active = 1,
    /// Action is blocked by an interlock or risk gate.
    Blocked = 2,
    /// Action is disabled / unavailable.
    Disabled = 3,
}

impl KeymapStatus {
    const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Active,
            2 => Self::Blocked,
            3 => Self::Disabled,
            _ => Self::Ready,
        }
    }
}

/// Plain-data visual state for one [`KeymapRow`]: status plus semantic [`Tone`].
///
/// Implements [`Word`], so it fits directly in [`kui_core::cells::Local`],
/// [`kui_core::cells::Latest`], [`kui_core::cells::Shared`], and
/// [`kui_core::phase::Memo`] cells.
///
/// ```
/// use kui_widgets::{KeymapState, KeymapStatus, Tone};
///
/// let st = KeymapState::READY.with_tone(Tone::Positive);
/// assert_eq!(st.status, KeymapStatus::Ready);
/// assert_eq!(st.tone, Tone::Positive);
/// assert_eq!(KeymapState::enabled(false), KeymapState::DISABLED);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct KeymapState {
    /// Whether the action is ready, active, blocked, or disabled.
    pub status: KeymapStatus,
    /// Semantic ink tone applied to the row's label.
    pub tone: Tone,
}

impl KeymapState {
    /// Enabled, neutral action row.
    pub const READY: Self = Self {
        status: KeymapStatus::Ready,
        tone: Tone::Plain,
    };

    /// Active / latched / staged action row (accent ink by default).
    pub const ACTIVE: Self = Self {
        status: KeymapStatus::Active,
        tone: Tone::Accent,
    };

    /// Blocked / interlocked action row (disabled keycap look, muted ink).
    pub const BLOCKED: Self = Self {
        status: KeymapStatus::Blocked,
        tone: Tone::Muted,
    };

    /// Disabled / unavailable action row (disabled keycap look, dimmed ink).
    pub const DISABLED: Self = Self {
        status: KeymapStatus::Disabled,
        tone: Tone::Muted,
    };

    /// Construct [`Self::READY`] when `enabled` is `true`, [`Self::DISABLED`]
    /// otherwise.
    #[must_use]
    pub const fn enabled(enabled: bool) -> Self {
        if enabled { Self::READY } else { Self::DISABLED }
    }

    /// Override the row's semantic [`Tone`].
    #[must_use]
    pub const fn with_tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    /// [`Part::Hint`] state for this row's keycap (`Idle` or `Disabled`).
    #[must_use]
    pub const fn hint_state(self) -> State {
        match self.status {
            KeymapStatus::Ready | KeymapStatus::Active => State::Idle,
            KeymapStatus::Blocked | KeymapStatus::Disabled => State::Disabled,
        }
    }

    /// Theme ink [`Token`] for this row's action label.
    #[must_use]
    pub const fn label_ink(self) -> Token {
        match self.status {
            KeymapStatus::Ready => self.tone.ink(),
            KeymapStatus::Active => match self.tone {
                Tone::Plain => Token::Accent,
                other => other.ink(),
            },
            KeymapStatus::Blocked => match self.tone {
                Tone::Warning => Token::Warning,
                _ => Token::Muted,
            },
            KeymapStatus::Disabled => Token::MutedDim,
        }
    }
}

const fn tone_from_u8(v: u8) -> Tone {
    match v {
        1 => Tone::Positive,
        2 => Tone::Negative,
        3 => Tone::Warning,
        4 => Tone::Muted,
        5 => Tone::Accent,
        _ => Tone::Plain,
    }
}

impl Word for KeymapState {
    fn to_word(self) -> u64 {
        u64::from(self.status as u8) | (u64::from(self.tone as u8) << 4)
    }

    fn from_word(word: u64) -> Self {
        let status = KeymapStatus::from_u8((word & 0x0f) as u8);
        let tone = tone_from_u8(((word >> 4) & 0x0f) as u8);
        Self { status, tone }
    }
}

/// Plain-data row descriptor shared by [`Keymap`] and [`Legend`].
///
/// Construct static rows with [`KeymapRow::text`] and cell/memo-backed rows
/// with [`KeymapRow::of`], then optionally add modifier-switched alternates
/// with [`Self::on_shift`], [`Self::on_shift_with_key`], or [`Self::on_mods`].
///
/// ```
/// use kui_widgets::{KeymapRow, KeymapState};
///
/// let row = KeymapRow::text("B", "Buy @ Bid")
///     .on_shift("Buy @ Ask".into())
///     .state(KeymapState::READY);
/// assert_eq!(row.key.as_str(), "B");
/// assert_eq!(row.label.as_str(), "Buy @ Bid");
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeymapRow<L = Text, St = KeymapState> {
    /// Keycap text (up to [`KEYCAP_CAP`] UTF-8 bytes, e.g. `"B"`, `"Esc"`).
    pub key: InlineText<KEYCAP_CAP>,
    /// Action label source: static [`Text`], [`ModText`], cell lens, or `Memo`.
    pub label: L,
    /// Action state source: static [`KeymapState`], cell lens, or `Memo`.
    pub state: St,
    /// Modifier mask activating [`Self::alt_key`] / [`Self::alt_label`]
    /// (`Modifiers::NONE` when unused).
    pub when_mods: Modifiers,
    /// Optional alternate keycap text shown while [`Self::when_mods`] is held.
    pub alt_key: Option<InlineText<KEYCAP_CAP>>,
    /// Optional alternate label source shown while [`Self::when_mods`] is held.
    pub alt_label: Option<L>,
    /// Explicit label glyph reserve (`0` derives reserve from `L` and
    /// `label_chars`).
    pub reserve_glyphs: u32,
}

impl KeymapRow<Text, KeymapState> {
    /// A static keymap row in [`KeymapState::READY`].
    #[must_use]
    pub fn text(key: impl IntoKeycap, label: impl Into<Text>) -> Self {
        let label = label.into();
        let reserve_glyphs = u32::try_from(label.len()).unwrap_or(u32::MAX);
        Self {
            key: key.into_keycap(),
            label,
            state: KeymapState::READY,
            when_mods: Modifiers::NONE,
            alt_key: None,
            alt_label: None,
            reserve_glyphs,
        }
    }

    /// A cell- or memo-backed keymap row reading `label` and `state` per row.
    #[must_use]
    pub fn of<L: KeymapLabelSource, St: KeymapStateSource>(
        key: impl IntoKeycap,
        label: L,
        state: St,
    ) -> KeymapRow<L, St> {
        let reserve_glyphs = label.reserve_hint();
        KeymapRow {
            key: key.into_keycap(),
            label,
            state,
            when_mods: Modifiers::NONE,
            alt_key: None,
            alt_label: None,
            reserve_glyphs,
        }
    }
}

impl<L: KeymapLabelSource, St> KeymapRow<L, St> {
    /// Bind the row's visual state to a static [`KeymapState`], cell lens, or
    /// `Memo<KeymapState>`.
    #[must_use]
    pub fn state<St2: KeymapStateSource>(self, state: St2) -> KeymapRow<L, St2> {
        KeymapRow {
            key: self.key,
            label: self.label,
            state,
            when_mods: self.when_mods,
            alt_key: self.alt_key,
            alt_label: self.alt_label,
            reserve_glyphs: self.reserve_glyphs,
        }
    }

    /// Switch this row's label to `alt_label` in `Paint` while
    /// [`Modifiers::SHIFT`] is held.
    #[must_use]
    pub fn on_shift(self, alt_label: L) -> Self {
        self.on_mods(Modifiers::SHIFT, alt_label)
    }

    /// Switch both keycap and label in `Paint` while [`Modifiers::SHIFT`] is
    /// held.
    #[must_use]
    pub fn on_shift_with_key(self, alt_key: impl IntoKeycap, alt_label: L) -> Self {
        self.on_mods_with_key(Modifiers::SHIFT, alt_key, alt_label)
    }

    /// Switch this row's label to `alt_label` in `Paint` while all bits of
    /// `mods` are held.
    #[must_use]
    pub fn on_mods(mut self, mods: Modifiers, alt_label: L) -> Self {
        let alt_reserve = alt_label.reserve_hint();
        if alt_reserve > self.reserve_glyphs {
            self.reserve_glyphs = alt_reserve;
        }
        self.when_mods = mods;
        self.alt_label = Some(alt_label);
        self
    }

    /// Switch both keycap and label in `Paint` while all bits of `mods` are
    /// held.
    #[must_use]
    pub fn on_mods_with_key(
        mut self,
        mods: Modifiers,
        alt_key: impl IntoKeycap,
        alt_label: L,
    ) -> Self {
        let alt_reserve = alt_label.reserve_hint();
        if alt_reserve > self.reserve_glyphs {
            self.reserve_glyphs = alt_reserve;
        }
        self.when_mods = mods;
        self.alt_key = Some(alt_key.into_keycap());
        self.alt_label = Some(alt_label);
        self
    }

    /// Override this row's label glyph reserve (`RecordReserve::glyph_run`).
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }

    /// Whether this row's `Paint` depends on held [`Modifiers`].
    #[must_use]
    const fn reads_modifiers(&self) -> bool {
        L::MOD_SENSITIVE
            || (!self.when_mods.is_empty() && (self.alt_label.is_some() || self.alt_key.is_some()))
    }
}

/// Row storage for [`Keymap`] and [`Legend`]: inline up to `8` rows (zero heap
/// allocations), boxed slice up to [`MAX_KEYMAP_ROWS`], or pointer-compared
/// shared slice (`ByPtr<Arc<[T]>>`) for zero-allocation warm builds of any
/// size.
#[derive(Debug, PartialEq, Eq)]
enum RowList<T> {
    Inline {
        items: [Option<T>; INLINE_ROW_CAP],
        len: u8,
    },
    Heap(Box<[T]>),
    Shared(ByPtr<Arc<[T]>>),
}

impl<T> RowList<T> {
    fn from_slice(slice: &[T]) -> Self
    where
        T: Clone,
    {
        let n = slice.len().min(MAX_KEYMAP_ROWS);
        if n <= INLINE_ROW_CAP {
            let mut items = [const { None }; INLINE_ROW_CAP];
            for (slot, src) in items.iter_mut().zip(slice.iter().take(n)) {
                *slot = Some(src.clone());
            }
            #[expect(clippy::cast_possible_truncation, reason = "n <= INLINE_ROW_CAP (8)")]
            Self::Inline {
                items,
                len: n as u8,
            }
        } else {
            Self::Heap(slice[..n].to_vec().into_boxed_slice())
        }
    }

    const fn shared(rows: ByPtr<Arc<[T]>>) -> Self {
        Self::Shared(rows)
    }

    fn len(&self) -> usize {
        match self {
            Self::Inline { len, .. } => usize::from(*len),
            Self::Heap(slice) => slice.len(),
            Self::Shared(arc) => arc.len().min(MAX_KEYMAP_ROWS),
        }
    }

    fn get(&self, index: usize) -> Option<&T> {
        match self {
            Self::Inline { items, len } => {
                if index < usize::from(*len) {
                    items[index].as_ref()
                } else {
                    None
                }
            }
            Self::Heap(slice) => slice.get(index),
            Self::Shared(arc) => {
                if index < MAX_KEYMAP_ROWS {
                    arc.get(index)
                } else {
                    None
                }
            }
        }
    }
}

const fn clamp_chars(chars: u8) -> u8 {
    #[expect(clippy::cast_possible_truncation, reason = "MAX_NUM_BYTES is 48")]
    if chars as usize > MAX_NUM_BYTES {
        MAX_NUM_BYTES as u8
    } else {
        chars
    }
}

/// Vertical keymap sheet widget (`?` overlay or side-panel content).
///
/// Renders each [`KeymapRow`] as an independent keyed leaf node with a
/// [`Part::Hint`] keycap on the left and its action label beside it.
///
/// ```
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{Keymap, KeymapRow};
///
/// let mut styles = DeclaredStyles::new();
/// let key_style = styles.declare(&TextStyle::default().font_size(11.0));
/// let label_style = styles.declare(&TextStyle::default().font_size(13.0));
///
/// let rows = [
///     KeymapRow::text("B", "Buy @ Bid"),
///     KeymapRow::text("S", "Sell @ Ask"),
/// ];
/// let sheet = Keymap::new(&rows, key_style, label_style).gap(8.0);
/// assert_eq!(sheet.row_count(), 2);
/// ```
#[derive(Debug, PartialEq)]
pub struct Keymap<L = Text, St = KeymapState, Mods = ()> {
    rows: RowList<KeymapRow<L, St>>,
    key_style: StyleId,
    label_style: StyleId,
    modifiers: Mods,
    gap: f32,
    key_gap: f32,
    key_chars: u8,
    label_chars: u8,
    key_min_width: f32,
}

impl<L: KeymapLabelSource, St: KeymapStateSource> Keymap<L, St, ()> {
    /// Construct a vertical keymap sheet from `rows` (up to [`MAX_KEYMAP_ROWS`]).
    #[must_use]
    pub fn new(rows: &[KeymapRow<L, St>], key_style: StyleId, label_style: StyleId) -> Self {
        Self {
            rows: RowList::from_slice(rows),
            key_style,
            label_style,
            modifiers: (),
            gap: DEFAULT_ROW_GAP,
            key_gap: DEFAULT_KEYMAP_KEY_GAP,
            key_chars: 0,
            label_chars: 0,
            key_min_width: 0.0,
        }
    }

    /// Construct a keymap sheet backed by a pointer-compared shared row slice
    /// (`0` heap allocations on warm `Build` regardless of row count).
    #[must_use]
    pub const fn shared(
        rows: ByPtr<Arc<[KeymapRow<L, St>]>>,
        key_style: StyleId,
        label_style: StyleId,
    ) -> Self {
        Self {
            rows: RowList::shared(rows),
            key_style,
            label_style,
            modifiers: (),
            gap: DEFAULT_ROW_GAP,
            key_gap: DEFAULT_KEYMAP_KEY_GAP,
            key_chars: 0,
            label_chars: 0,
            key_min_width: 0.0,
        }
    }
}

impl<L, St, Mods> Keymap<L, St, Mods> {
    /// Bind a held-modifier source (`Local<Modifiers>`, `Latest<Modifiers>`,
    /// `Shared<Modifiers>`, `Memo<Modifiers>`, or static `Modifiers`), read in
    /// `Paint` only by modifier-sensitive rows.
    #[must_use]
    pub fn modifiers<M: ModifiersSource>(self, modifiers: M) -> Keymap<L, St, M> {
        Keymap {
            rows: self.rows,
            key_style: self.key_style,
            label_style: self.label_style,
            modifiers,
            gap: self.gap,
            key_gap: self.key_gap,
            key_chars: self.key_chars,
            label_chars: self.label_chars,
            key_min_width: self.key_min_width,
        }
    }

    /// Set vertical spacing (logical points) between rows (default `6.0`).
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.gap = non_negative(gap);
        self
    }

    /// Set horizontal spacing (logical points) between each keycap and its
    /// label (default `8.0`).
    #[must_use]
    pub const fn key_gap(mut self, gap: f32) -> Self {
        self.key_gap = non_negative(gap);
        self
    }

    /// Reserve a uniform tabular character width for every row's keycap column
    /// so action labels align vertically.
    #[must_use]
    pub const fn key_chars(mut self, chars: u8) -> Self {
        self.key_chars = clamp_chars(chars);
        self
    }

    /// Reserve a slot of `chars` tabular zeros (or the overflow mark, when
    /// wider) for every row's label at `Measure`, skipping cell reads in
    /// `Measure` so live label ticks run `0` Measure and repaint solely the
    /// changed row.
    ///
    /// Paint draws each label into its slot as [`crate::Label::fixed_chars`]
    /// does: a value of more than `chars` characters (or, placed from the
    /// numeric table, wider than the slot) draws the overflow mark `####` in
    /// the warning ink instead of spilling past the row. A value of at most
    /// `chars` characters draws whole, so a proportional label with letters
    /// wider than a zero draws past the slot by the difference. A live value
    /// allocates nothing once it is in the shape cache; its first draw shapes
    /// it.
    #[must_use]
    pub const fn label_chars(mut self, chars: u8) -> Self {
        self.label_chars = clamp_chars(chars);
        self
    }

    /// Set a minimum keycap column width (logical points) for column alignment.
    #[must_use]
    pub const fn key_min_width(mut self, width: f32) -> Self {
        self.key_min_width = non_negative(width);
        self
    }

    /// Number of rows rendered by this keymap sheet.
    #[must_use]
    pub fn row_count(&self) -> usize {
        self.rows.len()
    }
}

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Widget
    for Keymap<L, St, Mods>
{
    type Body = KeymapBody<L, St, Mods>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::KEYMAP)
    }

    fn make() -> KeymapBody<L, St, Mods> {
        KeymapBody(PhantomData)
    }
}

/// Phantom variance marker shared by keymap and legend bodies.
type BodyMarker<L, St, Mods> = PhantomData<fn() -> (L, St, Mods)>;

/// [`Keymap`]'s body: mounts one keyed leaf node per row and stacks them
/// vertically.
pub struct KeymapBody<L = Text, St = KeymapState, Mods = ()>(BodyMarker<L, St, Mods>);

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Body
    for KeymapBody<L, St, Mods>
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let km = rd.widget::<Keymap<L, St, Mods>>();
        let look = km.look;
        let mut ui = Ui::new(cx.kids(), rd, look);
        for i in 0..km.rows.len() {
            let Some(row) = km.rows.get(i) else {
                continue;
            };
            ui.add(
                RowEntry {
                    kind: kinds::KEYMAP_ROW,
                    row: row.clone(),
                    key_style: km.key_style,
                    label_style: km.label_style,
                    modifiers: km.modifiers,
                    key_gap: km.key_gap,
                    key_chars: km.key_chars,
                    label_chars: km.label_chars,
                    key_min_width: km.key_min_width,
                }
                .key(ROW_KEY_BASE + i as u64),
            );
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let km = rd.widget::<Keymap<L, St, Mods>>();
        let c = cx.constraints();
        let child_c = Constraints::loose(Size::new(c.max.width, f32::INFINITY));
        let mut max_w = 0.0_f32;
        let mut total_h = 0.0_f32;
        let mut count = 0_u32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let sz = cx.measure(child, child_c);
            max_w = max_w.max(sz.width);
            if count > 0 {
                total_h += km.gap;
            }
            total_h += sz.height;
            count += 1;
        }
        c.constrain(Size::new(max_w, total_h))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let km = rd.widget::<Keymap<L, St, Mods>>();
        let scale = cx.scale();
        let mut y = 0.0_f32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let ch = cx.child_size(child);
            cx.place(child, 0.0, snap(y, scale));
            y += ch.height + km.gap;
        }
    }
}

/// Horizontal inline legend strip widget (`HT §2.3`).
///
/// Renders each [`KeymapRow`] as an independent keyed segment along a single
/// horizontal line so an action state update or quote tick repaints solely the
/// segment whose cell changed, and holding `Shift` (or another modifier)
/// switches text in `Paint` with `0` Build.
///
/// ```
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{KeymapRow, Legend};
///
/// let mut styles = DeclaredStyles::new();
/// let key_style = styles.declare(&TextStyle::default().font_size(11.0));
/// let label_style = styles.declare(&TextStyle::default().font_size(12.0));
///
/// let items = [
///     KeymapRow::text("B", "Buy"),
///     KeymapRow::text("S", "Sell"),
/// ];
/// let legend = Legend::new(&items, key_style, label_style).gap(14.0);
/// assert_eq!(legend.item_count(), 2);
/// ```
#[derive(Debug, PartialEq)]
pub struct Legend<L = Text, St = KeymapState, Mods = ()> {
    rows: RowList<KeymapRow<L, St>>,
    key_style: StyleId,
    label_style: StyleId,
    modifiers: Mods,
    gap: f32,
    key_gap: f32,
    key_chars: u8,
    label_chars: u8,
}

impl<L: KeymapLabelSource, St: KeymapStateSource> Legend<L, St, ()> {
    /// Construct a horizontal legend strip from `items` (up to
    /// [`MAX_KEYMAP_ROWS`]).
    #[must_use]
    pub fn new(items: &[KeymapRow<L, St>], key_style: StyleId, label_style: StyleId) -> Self {
        Self {
            rows: RowList::from_slice(items),
            key_style,
            label_style,
            modifiers: (),
            gap: DEFAULT_LEGEND_GAP,
            key_gap: DEFAULT_LEGEND_KEY_GAP,
            key_chars: 0,
            label_chars: 0,
        }
    }

    /// Construct a legend strip backed by a pointer-compared shared slice (`0`
    /// heap allocations on warm `Build` regardless of item count).
    #[must_use]
    pub const fn shared(
        items: ByPtr<Arc<[KeymapRow<L, St>]>>,
        key_style: StyleId,
        label_style: StyleId,
    ) -> Self {
        Self {
            rows: RowList::shared(items),
            key_style,
            label_style,
            modifiers: (),
            gap: DEFAULT_LEGEND_GAP,
            key_gap: DEFAULT_LEGEND_KEY_GAP,
            key_chars: 0,
            label_chars: 0,
        }
    }
}

impl<L, St, Mods> Legend<L, St, Mods> {
    /// Bind a held-modifier source (`Local<Modifiers>`, `Latest<Modifiers>`,
    /// `Shared<Modifiers>`, `Memo<Modifiers>`, or static `Modifiers`), read in
    /// `Paint` only by modifier-sensitive items.
    #[must_use]
    pub fn modifiers<M: ModifiersSource>(self, modifiers: M) -> Legend<L, St, M> {
        Legend {
            rows: self.rows,
            key_style: self.key_style,
            label_style: self.label_style,
            modifiers,
            gap: self.gap,
            key_gap: self.key_gap,
            key_chars: self.key_chars,
            label_chars: self.label_chars,
        }
    }

    /// Set horizontal spacing (logical points) between legend items (default
    /// `12.0`).
    #[must_use]
    pub const fn gap(mut self, gap: f32) -> Self {
        self.gap = non_negative(gap);
        self
    }

    /// Set horizontal spacing (logical points) between each keycap and its
    /// label (default `5.0`).
    #[must_use]
    pub const fn key_gap(mut self, gap: f32) -> Self {
        self.key_gap = non_negative(gap);
        self
    }

    /// Reserve a fixed tabular character width for each item's keycap.
    #[must_use]
    pub const fn key_chars(mut self, chars: u8) -> Self {
        self.key_chars = clamp_chars(chars);
        self
    }

    /// Reserve a slot of `chars` tabular zeros (or the overflow mark, when
    /// wider) for each item's label at `Measure`, skipping cell reads in
    /// `Measure` so live label updates run `0` Measure and repaint solely that
    /// segment.
    ///
    /// Paint draws each label into its slot as [`crate::Label::fixed_chars`]
    /// does: a value of more than `chars` characters (or, placed from the
    /// numeric table, wider than the slot) draws the overflow mark `####` in
    /// the warning ink instead of spilling over the next item's keycap. A
    /// value of at most `chars` characters draws whole, so a proportional
    /// label with letters wider than a zero draws past the slot by the
    /// difference. A live value allocates nothing once it is in the shape
    /// cache; its first draw shapes it.
    #[must_use]
    pub const fn label_chars(mut self, chars: u8) -> Self {
        self.label_chars = clamp_chars(chars);
        self
    }

    /// Number of items rendered by this legend strip.
    #[must_use]
    pub fn item_count(&self) -> usize {
        self.rows.len()
    }
}

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Widget
    for Legend<L, St, Mods>
{
    type Body = LegendBody<L, St, Mods>;

    fn spec(&self) -> MountSpec {
        MountSpec::new(kinds::LEGEND)
    }

    fn make() -> LegendBody<L, St, Mods> {
        LegendBody(PhantomData)
    }
}

/// [`Legend`]'s body: mounts one keyed leaf node per segment and lays them out
/// horizontally.
pub struct LegendBody<L = Text, St = KeymapState, Mods = ()>(BodyMarker<L, St, Mods>);

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Body
    for LegendBody<L, St, Mods>
{
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let leg = rd.widget::<Legend<L, St, Mods>>();
        let look = leg.look;
        let mut ui = Ui::new(cx.kids(), rd, look);
        for i in 0..leg.rows.len() {
            let Some(row) = leg.rows.get(i) else {
                continue;
            };
            ui.add(
                RowEntry {
                    kind: kinds::LEGEND_ITEM,
                    row: row.clone(),
                    key_style: leg.key_style,
                    label_style: leg.label_style,
                    modifiers: leg.modifiers,
                    key_gap: leg.key_gap,
                    key_chars: leg.key_chars,
                    label_chars: leg.label_chars,
                    key_min_width: 0.0,
                }
                .key(ROW_KEY_BASE + i as u64),
            );
        }
    }

    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let leg = rd.widget::<Legend<L, St, Mods>>();
        let c = cx.constraints();
        let child_c = Constraints::loose(Size::new(f32::INFINITY, c.max.height));
        let mut total_w = 0.0_f32;
        let mut max_h = 0.0_f32;
        let mut count = 0_u32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let sz = cx.measure(child, child_c);
            if count > 0 {
                total_w += leg.gap;
            }
            total_w += sz.width;
            max_h = max_h.max(sz.height);
            count += 1;
        }
        c.constrain(Size::new(total_w, max_h))
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let leg = rd.widget::<Legend<L, St, Mods>>();
        let size = cx.size();
        let scale = cx.scale();
        let mut x = 0.0_f32;
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let ch = cx.child_size(child);
            let y = snap((0.5 * (size.height - ch.height)).max(0.0), scale);
            cx.place(child, snap(x, scale), y);
            x += ch.width + leg.gap;
        }
    }
}

/// Internal per-row / per-segment leaf widget mounted by [`KeymapBody`] and
/// [`LegendBody`]. Each node owns its own [`Part::Hint`] keycap and label
/// paint segment so updates stay strictly local to the affected row.
#[derive(Debug, Clone, PartialEq)]
struct RowEntry<L, St, Mods> {
    kind: NodeKind,
    row: KeymapRow<L, St>,
    key_style: StyleId,
    label_style: StyleId,
    modifiers: Mods,
    key_gap: f32,
    key_chars: u8,
    label_chars: u8,
    key_min_width: f32,
}

impl<L: KeymapLabelSource, St, Mods> RowEntry<L, St, Mods> {
    fn effective_label_reserve(&self) -> u32 {
        let base = if self.row.reserve_glyphs > 0 {
            self.row.reserve_glyphs
        } else {
            let alt = self
                .row
                .alt_label
                .as_ref()
                .map_or(0, KeymapLabelSource::reserve_hint);
            self.row.label.reserve_hint().max(alt)
        };
        base.max(u32::from(self.label_chars))
    }
}

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Widget
    for RowEntry<L, St, Mods>
{
    type Body = RowEntryBody<L, St, Mods>;

    fn spec(&self) -> MountSpec {
        let chassis = Part::Hint.chassis();
        #[expect(clippy::cast_possible_truncation, reason = "KEYCAP_CAP is 12")]
        let key_reserve = KEYCAP_CAP as u32;
        let label_reserve = self.effective_label_reserve();
        MountSpec {
            flags: NodeFlags::NONE,
            reserve: chassis
                .reserve
                .glyph_run(key_reserve)
                .glyph_run(label_reserve),
            rows: chassis.rows,
            ..MountSpec::new(self.kind).segment(chassis.segment)
        }
    }

    fn make() -> RowEntryBody<L, St, Mods> {
        RowEntryBody {
            key_box: Cell::new(Size::ZERO),
            label_room: Cell::new(0.0),
            _marker: PhantomData,
        }
    }
}

/// Body for one [`Keymap`] row or [`Legend`] segment leaf.
struct RowEntryBody<L, St, Mods> {
    /// Keycap box computed at `Measure` (independent of constraints; re-computed
    /// on any feel, scale, or prop change).
    key_box: Cell<Size>,
    /// The label slot's room for Paint ([`LabelSlot::room`]): the wider of
    /// `label_chars` zeros and the overflow mark, as Measure placed them; `0`
    /// with no slot.
    label_room: Cell<f32>,
    _marker: BodyMarker<L, St, Mods>,
}

impl<L: KeymapLabelSource, St: KeymapStateSource, Mods: ModifiersSource> Body
    for RowEntryBody<L, St, Mods>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let entry = rd.widget::<RowEntry<L, St, Mods>>();
        let layout = entry.look.layout(rd, Part::Hint);
        let scale = cx.scale();

        let key_measured = if entry.key_chars > 0 {
            cx.numeric(zeros_num(entry.key_chars), entry.key_style)
        } else {
            let mut m = cx.text(entry.row.key.as_str(), entry.key_style);
            if let Some(alt_key) = entry.row.alt_key {
                let a = cx.text(alt_key.as_str(), entry.key_style);
                m.size = Size::new(
                    m.size.width.max(a.size.width),
                    m.size.height.max(a.size.height),
                );
            }
            m
        };

        let insets = layout.insets;
        let key_content_w = (device_px(key_measured.size.width, scale)
            + chrome_px(insets, 0.0, scale)) as f32
            / scale;
        let key_w = key_content_w.max(layout.min.width).max(entry.key_min_width);
        let key_h = (key_measured.size.height + insets.top + insets.bottom).max(layout.min.height);
        self.key_box.set(Size::new(key_w, key_h));

        let label_measured = if entry.label_chars > 0 {
            // The slot, not the value, as `Label::fixed_chars` measures it:
            // zeros, widened to the overflow mark (shaped now, so the frame
            // that first draws it finds it in the shape cache).
            let zeros = cx.numeric(zeros_num(entry.label_chars), entry.label_style);
            let mark = cx.numeric(mark_num(entry.label_chars), entry.label_style);
            let room = zeros.size.width.max(mark.size.width);
            self.label_room.set(room);
            TextSize {
                size: Size::new(room, zeros.size.height),
                ..zeros
            }
        } else {
            let mut m = entry.row.label.measure_source(rd, cx, entry.label_style);
            if let Some(ref alt) = entry.row.alt_label {
                let a = alt.measure_source(rd, cx, entry.label_style);
                m.size = Size::new(
                    m.size.width.max(a.size.width),
                    m.size.height.max(a.size.height),
                );
                if m.first_baseline.is_none() {
                    m.first_baseline = a.first_baseline;
                }
            }
            m
        };

        let has_label = label_measured.size.width > 0.0 || entry.label_chars > 0;
        let gap = if has_label { entry.key_gap } else { 0.0 };
        let raw = Size::new(
            key_w + gap + label_measured.size.width,
            key_h.max(label_measured.size.height),
        );
        let size = cx.constraints().constrain(raw);
        if let Some(first_baseline) = label_measured.first_baseline {
            let y0 = 0.5 * (size.height - label_measured.size.height);
            cx.set_baseline((y0 + first_baseline).max(0.0));
        }
        size
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let size = cx.size();
        if size.width <= 0.0 || size.height <= 0.0 {
            return;
        }
        let entry = rd.widget::<RowEntry<L, St, Mods>>();
        let look = entry.look;
        let state = entry.row.state.read_state(rd);
        let mods = if entry.row.reads_modifiers() {
            entry.modifiers.read_modifiers(rd)
        } else {
            Modifiers::NONE
        };
        let use_alt = !entry.row.when_mods.is_empty() && mods.contains(entry.row.when_mods);

        let scale = cx.scale();
        let key_box = self.key_box.get();
        let key_w = key_box.width.min(size.width);
        let key_h = key_box.height.min(size.height);
        let key_y0 = snap((0.5 * (size.height - key_h)).max(0.0), scale);
        let key_y1 = (key_y0 + key_h).min(size.height);
        let key_rect = [0.0, key_y0, key_w, key_y1];

        let hint_recipe = look.recipe(rd, Part::Hint, Finish::Neutral);
        if key_w > 0.0 && key_y1 > key_y0 {
            let hint_ink = paint_part(
                cx,
                look,
                PartDraw::new(hint_recipe, state.hint_state(), key_rect),
            );
            if hint_ink != Token::Clear {
                let key_str = if use_alt {
                    entry
                        .row
                        .alt_key
                        .as_ref()
                        .unwrap_or(&entry.row.key)
                        .as_str()
                } else {
                    entry.row.key.as_str()
                };
                if !key_str.is_empty() {
                    let insets = hint_recipe.layout.insets;
                    let center_x = key_rect[0]
                        + insets.left
                        + 0.5 * (key_w - insets.left - insets.right).max(0.0);
                    let center_y = key_rect[1]
                        + insets.top
                        + 0.5 * ((key_y1 - key_y0) - insets.top - insets.bottom).max(0.0);
                    cx.text_str(
                        [center_x, center_y],
                        key_str,
                        entry.key_style,
                        Align2::CENTER_CENTER,
                        look.paint(hint_ink),
                    );
                }
            }
        }

        let label_ink = state.label_ink();
        let label_x = snap(key_w + entry.key_gap, scale);
        if label_ink != Token::Clear && label_x < size.width {
            let label_at = [label_x, 0.5 * size.height];
            let paint = look.paint(label_ink);
            let slot = if entry.label_chars == 0 {
                LabelSlot::NONE
            } else {
                LabelSlot {
                    chars: entry.label_chars,
                    mark: look.paint(Token::Warning),
                    // A row narrower than its Measure keeps the reservation.
                    room: self.label_room.get().max(size.width - label_x),
                }
            };
            if use_alt && let Some(ref alt) = entry.row.alt_label {
                alt.paint_source(
                    mods,
                    rd,
                    cx,
                    label_at,
                    entry.label_style,
                    Align2::LEFT_CENTER,
                    paint,
                    slot,
                );
            } else {
                entry.row.label.paint_source(
                    mods,
                    rd,
                    cx,
                    label_at,
                    entry.label_style,
                    Align2::LEFT_CENTER,
                    paint,
                    slot,
                );
            }
        }
    }
}
