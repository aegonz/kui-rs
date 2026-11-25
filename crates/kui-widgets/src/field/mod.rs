//! [`TextField`]: M1 Latin-only single-line text field (`W3a`).
//!
//! Built directly on [`kui_text::edit::EditBuffer`] (`single_line = true`) with
//! [`PlainLine`] and [`EditBehavior::NATIVE`], so `T2` adds IME composition
//! without rewriting the field (`s9-ime-note.md` §2, `s9-t2-0-api.md`).
//!
//! # Architecture
//!
//! - **Window-scoped editing state ([`FieldState`] / [`FieldValue`]):** text,
//!   caret/selection (`EditBuffer`), and horizontal scroll offset (`scroll_x`)
//!   live in a [`kui_core::state!`] cell inside the app's state struct (or as
//!   its own `StateId<FieldState>`), so forms with multiple fields can read,
//!   validate, and clear them in submit actions and fresh builds match
//!   incremental builds byte-for-byte.
//! - **Size boundary (`soft-rubber-translation.md` §6):** [`TextFieldBody::measure`]
//!   depends only on constraints, `Part::Bay` layout insets/min, optional
//!   preferred [`TextField::width`], and the declared style's single-line
//!   `line_box` height — never on the typed string's width. Typing or deleting
//!   never resizes the field or triggers parent relayout.
//! - **Segment root + clipped scroll row:** mounted with
//!   `SegmentSpec { root: true, overlay: false }` and `rows: 1` (giving an
//!   `origin_row` plus owned inner content row `0`). The recessed `Part::Bay`
//!   chassis and the `2 pt` `Token::Accent` focus ring (`1..3 pt` outside the
//!   box, shown on both pointer and keyboard focus per `w-design.md` §6) paint
//!   on `origin_row`; selection highlight, text/placeholder glyphs, and
//!   non-blinking caret paint inside `PaintCx::group(inner_row, ...)` clipped
//!   to the field's inner content rect and horizontally scrolled by
//!   `RowKind::Scroll` (whole-device-pixel snapped).
//! - **Zero literal colours:** every quad and glyph resolves through
//!   [`crate::Look`] palette [`Token`]s.

use std::fmt;
use std::marker::PhantomData;

use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, CursorIcon, Event, Handled, Key, Modifiers, NamedKey, Point,
    text_command,
};
use kui_core::layout::{Align2, EdgeInsets, Size};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeKind, RecordReserve, SegmentSpec};
use kui_core::paint::CornerRadii;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, Marks, MeasureCx, PAINT, PaintCx, PlaceCx, PropsCx, Rd,
    State as CoreState, StateCx, StateId, lane,
};
use kui_records::{KindId, RowIndex, RowKind, RowLocal};
use kui_text::edit::{Applied, Edit, EditBehavior, EditBuffer, PlainLine, Selection};
use kui_text::{StyleId, TextEngine};
use kui_types::Utf16Range;

use crate::feel::{
    self, Finish, Layer, Layout, Part, PartDraw, Press, Recipe, State, StateLook, Transition,
    paint_part,
};
use crate::look::{WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

/// Paint's lane bit, to mark on transient hover/focus changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// The text field's node kind (`0..=5` are containers, Button, Divider,
/// Surface, Label, Toggle; `6` is reserved for Scroll).
const KIND: NodeKind = NodeKind::new(7);

/// Default preferred logical width of a [`TextField`] under loose or unbounded
/// horizontal constraints.
pub const DEFAULT_FIELD_WIDTH: f32 = 200.0;

/// Minimum logical height of a [`TextField`] so single-line inputs match
/// control row heights (`Part::Key` minimum height).
pub const MIN_FIELD_HEIGHT: f32 = 30.0;

/// Default glyph reserve for [`TextField`] text runs, sized so typical
/// single-line inputs (up to 256 bytes) paint with `over_reserve == 0` and
/// `chunk_moves == 0`.
pub const DEFAULT_FIELD_RESERVE: u32 = 256;

/// Caret thickness in logical points (`1 pt`, snapped to at least `1 px`).
const CARET_WIDTH_PT: f32 = 1.0;

/// Focus ring recipe for text fields (`soft-rubber-translation.md:115`):
/// a `2 pt` [`Token::Accent`] ring spanning `1..3 pt` outside the field box.
static RING_LAYOUT: Layout = Layout {
    insets: EdgeInsets::ZERO,
    min: Size::ZERO,
};

const FIELD_RING_LAYERS: &[Layer] = &[Layer::Ring {
    grow: 3.0,
    width: 2.0,
    token: Token::Accent,
}];

const FIELD_RING_LOOK: StateLook = StateLook {
    border: Token::Clear,
    ink: Token::Accent,
    layers: FIELD_RING_LAYERS,
};

static FIELD_FOCUS_RING: Recipe = Recipe {
    radius: CornerRadii::ZERO,
    border_w: 0.0,
    states: [FIELD_RING_LOOK; feel::STATES],
    layout: &RING_LAYOUT,
    press: Press::NONE,
    motion: [Transition::INSTANT; feel::MOTIONS],
};

/// An action callback for [`TextField::on_change`] or [`TextField::on_submit`]:
/// either an [`Action`] (with no argument), an `Option<A>`, or nothing (`()`).
pub trait FieldAction: Copy + PartialEq + Send + 'static {
    /// Whether an action is configured. For [`TextField::on_submit`], bare
    /// Enter is handled when configured and bubbles (`Handled::No`) when not.
    fn is_configured(&self) -> bool;

    /// Fire the action through `lease` in the input's frame.
    fn fire(&self, lease: &mut Lease<'_>);
}

impl FieldAction for () {
    fn is_configured(&self) -> bool {
        false
    }

    fn fire(&self, _lease: &mut Lease<'_>) {}
}

impl<S: 'static, M: Copy + PartialEq + Send + 'static> FieldAction for Action<S, M, ()> {
    fn is_configured(&self) -> bool {
        true
    }

    fn fire(&self, lease: &mut Lease<'_>) {
        lease.fire(self, ());
    }
}

impl<A: FieldAction> FieldAction for Option<A> {
    fn is_configured(&self) -> bool {
        self.as_ref().is_some_and(FieldAction::is_configured)
    }

    fn fire(&self, lease: &mut Lease<'_>) {
        if let Some(action) = self {
            action.fire(lease);
        }
    }
}

/// Editable value of one single-line [`TextField`]: its [`EditBuffer`] (always
/// `single_line = true`) plus its horizontal scroll offset in logical points.
///
/// Stored inside [`FieldState`] (`Local<FieldValue>`), so editing state lives
/// in window-scoped cells and fresh builds match incremental builds.
#[derive(Debug, Clone)]
pub struct FieldValue {
    buffer: EditBuffer,
    scroll_x: f32,
}

impl Default for FieldValue {
    fn default() -> Self {
        Self::new()
    }
}

impl PartialEq for FieldValue {
    fn eq(&self, other: &Self) -> bool {
        self.buffer.text() == other.buffer.text()
            && self.buffer.selection() == other.buffer.selection()
            && self.buffer.marked() == other.buffer.marked()
            && self.buffer.clauses() == other.buffer.clauses()
            && canonical_scroll(self.scroll_x).to_bits()
                == canonical_scroll(other.scroll_x).to_bits()
    }
}

impl Eq for FieldValue {}

impl FieldValue {
    /// An empty single-line field value with the caret at byte `0`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            buffer: EditBuffer::new(true),
            scroll_x: 0.0,
        }
    }

    /// A single-line field value holding `text`, with the caret at its end.
    #[must_use]
    pub fn with_text(text: &str) -> Self {
        Self {
            buffer: EditBuffer::with_text(text, true),
            scroll_x: 0.0,
        }
    }

    /// An empty single-line field value whose backing text storage is
    /// pre-reserved for at least `capacity` UTF-8 bytes so steady typing up to
    /// `capacity` does not reallocate.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let mut value = Self::new();
        if capacity > 0 {
            let pad = " ".repeat(capacity);
            let _ = value.buffer.apply(Edit::SetText(&pad), &PlainLine);
            let _ = value.buffer.apply(Edit::SetText(""), &PlainLine);
        }
        value
    }

    /// The current UTF-8 text.
    #[must_use]
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Whether the text is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.buffer.text().is_empty()
    }

    /// Length of the text in UTF-8 bytes.
    #[must_use]
    pub fn len(&self) -> usize {
        self.buffer.text().len()
    }

    /// Current caret / selection byte offsets (always on grapheme boundaries).
    #[must_use]
    pub const fn selection(&self) -> Selection {
        self.buffer.selection()
    }

    /// The currently selected slice (empty when the selection is a caret).
    #[must_use]
    pub fn selected_text(&self) -> &str {
        self.buffer.selected_text()
    }

    /// Current horizontal scroll offset in logical points (`>= 0.0`).
    #[must_use]
    pub const fn scroll_x(&self) -> f32 {
        self.scroll_x
    }

    /// Set the horizontal scroll offset (clamped to `>= 0.0`, finite). The
    /// next paint/props pass also clamps it to `[0, (text_w - inner_w).max(0)]`.
    pub const fn set_scroll_x(&mut self, scroll_x: f32) {
        self.scroll_x = canonical_scroll(scroll_x);
    }

    /// Read-only access to the underlying [`EditBuffer`].
    #[must_use]
    pub const fn buffer(&self) -> &EditBuffer {
        &self.buffer
    }

    /// Mutable access to the underlying [`EditBuffer`].
    pub const fn buffer_mut(&mut self) -> &mut EditBuffer {
        &mut self.buffer
    }

    /// Platform editing behaviour on the underlying [`EditBuffer`].
    #[must_use]
    pub const fn behavior(&self) -> EditBehavior {
        self.buffer.behavior()
    }

    /// Override the platform editing behaviour on the underlying [`EditBuffer`].
    pub const fn set_behavior(&mut self, behavior: EditBehavior) {
        self.buffer.set_behavior(behavior);
    }

    /// Apply an [`Edit`] against [`PlainLine`].
    pub fn apply(&mut self, edit: Edit<'_>) -> Applied {
        let applied = self.buffer.apply(edit, &PlainLine);
        if self.buffer.text().is_empty() {
            self.scroll_x = 0.0;
        }
        applied
    }

    /// Replace the entire text via [`Edit::SetText`], clamping selection onto
    /// grapheme boundaries (and resetting `scroll_x` to `0.0` when cleared;
    /// non-empty texts are clamped to `[0, (text_w - inner_w).max(0)]` on the
    /// next paint/props pass).
    pub fn set_text(&mut self, text: &str) -> Applied {
        self.apply(Edit::SetText(text))
    }

    /// Clear all text and reset selection and horizontal scroll to `0`.
    pub fn clear(&mut self) -> Applied {
        self.scroll_x = 0.0;
        self.apply(Edit::SetText(""))
    }
}

kui_core::state! {
    /// Window-scoped editing state for one [`TextField`].
    ///
    /// Embed directly inside an app's `state!` struct (nested `state!` structs
    /// are `Tracked`) so multi-field forms can read, validate, and clear fields
    /// in actions, or insert standalone with `lease.insert_state(FieldState::new)`.
    pub struct FieldState {
        /// Text, selection, and horizontal scroll offset.
        pub value: Local<FieldValue>,
        /// Private layout-sync tick written by `Place` only when the field's
        /// committed size or device scale changes, and read solely by `Props`,
        /// so resizing/rescaling updates the inner clip row in the same frame
        /// even when `Build` also reads `value`.
        row_sync: Local<u64>,
    }
}

impl FieldState {
    /// Create an empty [`FieldState`] inside any [`StateCx`].
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self {
            value: cx.local(FieldValue::new()),
            row_sync: cx.local(0),
        }
    }

    /// Create a [`FieldState`] pre-populated with `text` (caret at end).
    #[must_use]
    pub fn with_text<S: Send + 'static>(cx: &mut StateCx<'_, S>, text: &str) -> Self {
        Self {
            value: cx.local(FieldValue::with_text(text)),
            row_sync: cx.local(0),
        }
    }

    /// Create an empty [`FieldState`] with at least `capacity` UTF-8 bytes
    /// pre-reserved in its [`EditBuffer`].
    #[must_use]
    pub fn with_capacity<S: Send + 'static>(cx: &mut StateCx<'_, S>, capacity: usize) -> Self {
        Self {
            value: cx.local(FieldValue::with_capacity(capacity)),
            row_sync: cx.local(0),
        }
    }

    /// Tracked read of the field's [`FieldValue`] in any phase.
    #[must_use]
    pub fn read<'f, L: lane::Lane>(&'f self, rd: &Rd<'f, L>) -> &'f FieldValue {
        rd.local(&self.value)
    }

    /// Untracked read of the field's [`FieldValue`] outside the phases.
    #[must_use]
    pub const fn get<'a>(&'a self, lease: &Lease<'_>) -> &'a FieldValue {
        self.value.get(lease)
    }

    /// Untracked read of the field's current text outside the phases.
    #[must_use]
    pub fn text<'a>(&'a self, lease: &Lease<'_>) -> &'a str {
        self.value.get(lease).text()
    }

    /// Programmatically replace the field's text via [`Edit::SetText`], marking
    /// readers only if text, selection, or scroll changed.
    pub fn set_text(&mut self, marks: &mut Marks, text: &str) -> Applied {
        self.value.edit(marks, |v| v.set_text(text))
    }

    /// Programmatically clear the field's text, selection, and scroll offset.
    pub fn clear(&mut self, marks: &mut Marks) -> Applied {
        self.value.edit(marks, FieldValue::clear)
    }

    /// Mutate the underlying [`FieldValue`] in place and mark readers.
    pub fn edit<R>(&mut self, marks: &mut Marks, f: impl FnOnce(&mut FieldValue) -> R) -> R {
        self.value.edit(marks, f)
    }
}

/// Lens addressing one [`FieldState`] field inside an enclosing `state!`
/// struct `S`, compared by state handle and function-pointer address
/// ([`std::ptr::fn_addr_eq`]).
pub struct FieldLens<S> {
    state: StateId<S>,
    get: fn(&S) -> &FieldState,
    get_mut: fn(&mut S) -> &mut FieldState,
}

impl<S> FieldLens<S> {
    /// Create a lens into `state` using immutable and mutable field accessors.
    #[must_use]
    pub const fn new(
        state: StateId<S>,
        get: fn(&S) -> &FieldState,
        get_mut: fn(&mut S) -> &mut FieldState,
    ) -> Self {
        Self {
            state,
            get,
            get_mut,
        }
    }

    /// The enclosing state handle.
    #[must_use]
    pub const fn state(&self) -> StateId<S> {
        self.state
    }
}

impl<S> Clone for FieldLens<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for FieldLens<S> {}

impl<S> PartialEq for FieldLens<S> {
    fn eq(&self, other: &Self) -> bool {
        self.state == other.state
            && std::ptr::fn_addr_eq(self.get, other.get)
            && std::ptr::fn_addr_eq(self.get_mut, other.get_mut)
    }
}

impl<S> Eq for FieldLens<S> {}

impl<S> fmt::Debug for FieldLens<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FieldLens")
            .field("state", &self.state)
            .field("get", &(self.get as *const ()))
            .field("get_mut", &(self.get_mut as *const ()))
            .finish()
    }
}

/// How a [`TextField`] reaches its window-scoped [`FieldState`]: either a
/// standalone [`StateId<FieldState>`] or a [`FieldLens<S>`] inside a shared
/// form state.
pub trait FieldSource: Copy + PartialEq + Send + 'static {
    /// Tracked read of the field's [`FieldState`] in lane `L`.
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f FieldState;

    /// Untracked read of the field's [`FieldState`] outside the phases.
    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a FieldState>;

    /// Mutate the field's [`FieldState`] through `lease`.
    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut FieldState, &mut Marks) -> R,
    ) -> Option<R>;

    /// Queue a layout-sync bump from `Place` so `Props` refreshes the inner
    /// clip row in the same frame after a resize or scale change.
    fn bump_row_sync(&self, cx: &mut PlaceCx<'_>);
}

impl FieldSource for StateId<FieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f FieldState {
        rd.state(*self)
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a FieldState> {
        lease.state(*self)
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut FieldState, &mut Marks) -> R,
    ) -> Option<R> {
        lease.update(*self, write)
    }

    fn bump_row_sync(&self, cx: &mut PlaceCx<'_>) {
        cx.update(*self, |field, marks| {
            field.row_sync.edit(marks, |n| *n = n.wrapping_add(1));
        });
    }
}

impl<S: CoreState> FieldSource for FieldLens<S> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f FieldState {
        (self.get)(rd.state(self.state))
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a FieldState> {
        lease.state(self.state).map(self.get)
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut FieldState, &mut Marks) -> R,
    ) -> Option<R> {
        let get_mut = self.get_mut;
        lease.update(self.state, |state, marks| write(get_mut(state), marks))
    }

    fn bump_row_sync(&self, cx: &mut PlaceCx<'_>) {
        let get_mut = self.get_mut;
        cx.update(self.state, move |state, marks| {
            get_mut(state)
                .row_sync
                .edit(marks, |n| *n = n.wrapping_add(1));
        });
    }
}

/// A themed single-line Latin text input field (`W3a`).
///
/// Construct with [`TextField::new`] (standalone `StateId<FieldState>`) or
/// [`TextField::of`] (a [`FieldState`] field inside an app form's `state!`
/// struct). `style` must be a single-line, non-ellipsized declared [`StyleId`]
/// (`TextStyle::default().max_lines(1)`, keeping the default
/// [`kui_text::TextOverflow::Clip`] rather than `.single_line()` which enables
/// ellipsis truncation).
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{FieldState, TextField};
///
/// let mut declared = DeclaredStyles::new();
/// let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let field_st = phases.lease().insert_state(FieldState::new);
///
/// let field = TextField::new(field_st, style)
///     .placeholder("Ticker")
///     .width(180.0);
/// assert!(field.enabled);
/// assert_eq!(field.width, Some(180.0));
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct TextField<Src = StateId<FieldState>, OnChg = (), OnSub = ()> {
    /// Window-scoped editing state handle or lens.
    pub source: Src,
    /// Declared single-line non-ellipsized text style.
    pub style: StyleId,
    /// Optional placeholder shown in [`Token::MutedDim`] when text is empty.
    pub placeholder: Option<Text>,
    /// Optional preferred logical width (defaults to [`DEFAULT_FIELD_WIDTH`]).
    pub width: Option<f32>,
    /// Whether the field accepts focus and editing input.
    pub enabled: bool,
    /// Glyph count reserved in the node's segment (`RecordReserve::glyph_run`).
    pub reserve_glyphs: u32,
    /// Action fired whenever user input changes the field's text.
    pub on_change: OnChg,
    /// Action fired on bare Enter (`!repeat`); when unconfigured (`()`), Enter
    /// bubbles (`Handled::No`).
    pub on_submit: OnSub,
}

impl TextField<StateId<FieldState>, (), ()> {
    /// A single-line text field bound to a standalone `StateId<FieldState>`.
    #[must_use]
    pub const fn new(state: StateId<FieldState>, style: StyleId) -> Self {
        Self {
            source: state,
            style,
            placeholder: None,
            width: None,
            enabled: true,
            reserve_glyphs: DEFAULT_FIELD_RESERVE,
            on_change: (),
            on_submit: (),
        }
    }

    /// A single-line text field bound to a [`FieldState`] field inside an
    /// enclosing `state!` struct `S`.
    #[must_use]
    pub const fn of<S: CoreState>(
        state: StateId<S>,
        get: fn(&S) -> &FieldState,
        get_mut: fn(&mut S) -> &mut FieldState,
        style: StyleId,
    ) -> TextField<FieldLens<S>, (), ()> {
        TextField {
            source: FieldLens::new(state, get, get_mut),
            style,
            placeholder: None,
            width: None,
            enabled: true,
            reserve_glyphs: DEFAULT_FIELD_RESERVE,
            on_change: (),
            on_submit: (),
        }
    }
}

impl<Src, OnChg, OnSub> TextField<Src, OnChg, OnSub> {
    /// Show `text` in [`Token::MutedDim`] while the field is empty.
    #[must_use]
    pub fn placeholder(mut self, text: impl Into<Text>) -> Self {
        self.placeholder = Some(text.into());
        self
    }

    /// Override the preferred logical width under loose/unbounded constraints.
    #[must_use]
    pub const fn width(mut self, width: f32) -> Self {
        self.width = Some(width);
        self
    }

    /// Enable or disable the field.
    #[must_use]
    pub const fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }

    /// Override the glyph reserve count (`RecordReserve::glyph_run`).
    #[must_use]
    pub const fn reserve(mut self, glyphs: u32) -> Self {
        self.reserve_glyphs = glyphs;
        self
    }

    /// Fire `on_change` whenever user input modifies the text.
    #[must_use]
    pub fn on_change<C: FieldAction>(self, on_change: C) -> TextField<Src, C, OnSub> {
        TextField {
            source: self.source,
            style: self.style,
            placeholder: self.placeholder,
            width: self.width,
            enabled: self.enabled,
            reserve_glyphs: self.reserve_glyphs,
            on_change,
            on_submit: self.on_submit,
        }
    }

    /// Fire `on_submit` on bare Enter (`!repeat`) and consume the key. Without
    /// `on_submit`, Enter returns `Handled::No` and bubbles.
    #[must_use]
    pub fn on_submit<Sub: FieldAction>(self, on_submit: Sub) -> TextField<Src, OnChg, Sub> {
        TextField {
            source: self.source,
            style: self.style,
            placeholder: self.placeholder,
            width: self.width,
            enabled: self.enabled,
            reserve_glyphs: self.reserve_glyphs,
            on_change: self.on_change,
            on_submit,
        }
    }
}

impl<Src: FieldSource, OnChg: FieldAction, OnSub: FieldAction> Widget
    for TextField<Src, OnChg, OnSub>
{
    type Body = TextFieldBody<Src, OnChg, OnSub>;

    fn spec(&self) -> MountSpec {
        let flags = if self.enabled {
            NodeFlags::POINTER | NodeFlags::CURSOR | NodeFlags::FOCUSABLE
        } else {
            NodeFlags::POINTER | NodeFlags::CURSOR
        };
        let placeholder_len = self
            .placeholder
            .as_ref()
            .map_or(0, |p| u32::try_from(p.len()).unwrap_or(u32::MAX));
        let glyphs = self.reserve_glyphs.max(placeholder_len);
        // Reserve 3 quad runs (origin chassis + focus ring; inner selection;
        // inner caret reopening Quad after Glyph) + 1 inner glyph run so
        // focus/selection/typing transitions stay within reserve with
        // over_reserve == 0 and chunk_moves == 0.
        let reserve = RecordReserve::NONE
            .records(KindId::Quad, Part::Bay.cap() + Part::FocusRing.cap())
            .records(KindId::Quad, 1)
            .glyph_run(glyphs)
            .records(KindId::Quad, 1);
        MountSpec {
            flags,
            reserve,
            rows: 1,
            ..MountSpec::new(KIND).segment(SegmentSpec {
                overlay: false,
                root: true,
            })
        }
    }

    fn make() -> Self::Body {
        TextFieldBody {
            over: false,
            dragging: false,
            focused: false,
            taken: false,
            has_placed: false,
            placed_size: Size::ZERO,
            placed_scale: 1.0,
            resolved_scroll_x: 0.0,
            stops: Vec::new(),
            scratch_text: String::new(),
            marker: PhantomData,
        }
    }
}

type FieldMarker<Src, OnChg, OnSub> = PhantomData<fn() -> (Src, OnChg, OnSub)>;

/// [`TextField`]'s body: transient pointer/focus state, last placed box/scale
/// for `Props` row emission, and reusable caret-stop scratch (`0` steady allocs).
pub struct TextFieldBody<Src, OnChg = (), OnSub = ()> {
    over: bool,
    dragging: bool,
    focused: bool,
    /// Disabled, it took a primary down and swallows the matching up.
    taken: bool,
    has_placed: bool,
    placed_size: Size,
    placed_scale: f32,
    /// Effective clamped scroll offset computed in `Paint` (or `event`) for
    /// `Props` to emit onto `inner_row`.
    resolved_scroll_x: f32,
    /// Reusable device-pixel caret stops scratch (`TextEngine::caret_stops`).
    stops: Vec<f32>,
    /// Reusable text scratch for disjoint borrow of state & `TextEngine` in
    /// `event` (allocates at most on growth, `0` allocs on steady frames).
    scratch_text: String,
    marker: FieldMarker<Src, OnChg, OnSub>,
}

impl<Src, OnChg, OnSub> TextFieldBody<Src, OnChg, OnSub> {
    /// Whether this field currently has keyboard focus.
    #[must_use]
    pub const fn is_focused(&self) -> bool {
        self.focused
    }

    /// Whether the pointer is currently over this field.
    #[must_use]
    pub const fn is_over(&self) -> bool {
        self.over
    }

    /// Whether a pointer drag-selection is in progress.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// The resolved horizontal scroll offset written to the inner scroll row.
    #[must_use]
    pub const fn scroll_x(&self) -> f32 {
        self.resolved_scroll_x
    }

    const fn visual_state(&self, enabled: bool) -> State {
        if !enabled {
            State::Disabled
        } else if self.over {
            State::Hover
        } else {
            State::Idle
        }
    }

    /// Fill `self.stops` with device-pixel caret stops for `text` in `style`
    /// at `scale`, returning `(text_width_pt, line_height_pt)`.
    fn measure_stops(
        &mut self,
        engine: &mut TextEngine,
        text: &str,
        style: StyleId,
        scale: f32,
    ) -> (f32, f32) {
        self.stops.clear();
        let line_h = engine
            .line_box(style, scale)
            .map_or(0.0, |line| line.height / scale);
        if text.is_empty() {
            self.stops.push(0.0);
            return (0.0, line_h);
        }
        let Some(shaped) = engine.shape(text, style, None, scale).cloned() else {
            self.stops.push(0.0);
            return (0.0, line_h);
        };
        engine.caret_stops(&shaped, text, &mut self.stops);
        if self.stops.is_empty() {
            self.stops.push(0.0);
        }
        let last_stop = self.stops.last().copied().unwrap_or(0.0);
        let text_w = shaped.size().width.max(last_stop) / scale;
        (text_w, line_h)
    }

    /// Apply `edit` to `source`, recompute horizontal auto-scroll against the
    /// live text engine, and return `Applied`. Skips marking the cell when a
    /// known boundary no-op changes nothing.
    fn apply_edit_and_scroll(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        edit: Edit<'_>,
    ) -> Applied
    where
        Src: FieldSource,
    {
        // Fast no-op checks so boundary moves/deletes at ends avoid dirtying
        // Paint/Props unnecessarily.
        {
            let lease = cx.lease();
            if let Some(state) = source.get(lease)
                && is_known_noop(state.get(lease).buffer(), edit)
            {
                return Applied::default();
            }
        }
        let size = cx.size();
        let scale = cx.lease().scale();
        let [clip_x0, _, clip_x1, _] = inner_clip_rect(size, insets, scale);
        let inner_w = (clip_x1 - clip_x0).max(0.0);

        let applied = source
            .update(cx.lease(), |field, marks| {
                field.value.edit(marks, |v| v.apply(edit))
            })
            .unwrap_or_default();

        if applied.text || applied.selection || applied.marked {
            self.sync_scroll_after_event(cx.lease(), source, style, inner_w, scale);
        }
        applied
    }

    /// Recompute `scroll_x` from the live text engine after a key edit and
    /// store it in `FieldValue` so drag/click/fresh-build see the exact value.
    fn sync_scroll_after_event(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        inner_w: f32,
        scale: f32,
    ) where
        Src: FieldSource,
    {
        let Some(new_scroll) = self.compute_scroll_from_lease(lease, source, style, inner_w, scale)
        else {
            return;
        };
        self.resolved_scroll_x = new_scroll;
        let current = source.get(lease).map(|s| s.get(lease).scroll_x);
        if current.is_some_and(|old| old.to_bits() != new_scroll.to_bits()) {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| v.set_scroll_x(new_scroll));
            });
        }
    }

    /// Populate `self.stops` from `source`'s current text via `lease`'s text
    /// engine (copying bytes into reusable `self.scratch_text` so state and
    /// engine borrows stay disjoint with `0` warm allocations). Returns
    /// `(text_width_pt, old_selection, old_scroll_x)`.
    fn measure_stops_from_lease(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        scale: f32,
    ) -> Option<(f32, Selection, f32)>
    where
        Src: FieldSource,
    {
        let (sel, old_scroll) = {
            let state = source.get(lease)?;
            let val = state.get(lease);
            self.scratch_text.clear();
            self.scratch_text.push_str(val.text());
            (val.selection(), val.scroll_x())
        };
        if self.scratch_text.is_empty() {
            self.stops.clear();
            self.stops.push(0.0);
            return Some((0.0, sel, old_scroll));
        }
        let text_w = match lease.text_mut() {
            Some(engine) => {
                self.stops.clear();
                let Some(shaped) = engine
                    .shape(&self.scratch_text, style, None, scale)
                    .cloned()
                else {
                    self.stops.push(0.0);
                    return Some((0.0, sel, old_scroll));
                };
                engine.caret_stops(&shaped, &self.scratch_text, &mut self.stops);
                if self.stops.is_empty() {
                    self.stops.push(0.0);
                }
                let last_stop = self.stops.last().copied().unwrap_or(0.0);
                shaped.size().width.max(last_stop) / scale
            }
            None => {
                self.stops.clear();
                self.stops.push(0.0);
                0.0
            }
        };
        Some((text_w, sel, old_scroll))
    }

    /// Compute the clamped auto-scrolled `scroll_x` using `lease`'s text
    /// engine without mutating state.
    fn compute_scroll_from_lease(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        inner_w: f32,
        scale: f32,
    ) -> Option<f32>
    where
        Src: FieldSource,
    {
        let (text_w, sel, old_scroll) =
            self.measure_stops_from_lease(lease, source, style, scale)?;
        let caret_x = {
            let state = source.get(lease)?;
            let val = state.get(lease);
            stop_px_for_byte(val.buffer(), &self.stops, sel.head) / scale
        };
        Some(keep_caret_visible(old_scroll, caret_x, text_w, inner_w))
    }

    /// Map pointer x coordinate `at_x` (field-local logical points) to the
    /// nearest grapheme boundary, update selection (extending when `extend` is
    /// true), and auto-scroll if dragging past the inner viewport edges.
    #[expect(
        clippy::too_many_arguments,
        reason = "pointer hit-test reads widget props, layout box, insets, and event x without bundling"
    )]
    fn pointer_select(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        size: Size,
        insets: EdgeInsets,
        at_x: f32,
        extend: bool,
    ) where
        Src: FieldSource,
    {
        let scale = lease.scale();
        let [clip_x0, _, clip_x1, _] = inner_clip_rect(size, insets, scale);
        let inner_w = (clip_x1 - clip_x0).max(0.0);
        let Some((text_w, sel, old_scroll)) =
            self.measure_stops_from_lease(lease, source, style, scale)
        else {
            return;
        };
        let Some((new_sel, new_scroll)) = source.get(lease).map(|state| {
            let val = state.get(lease);
            let cur_caret_x = stop_px_for_byte(val.buffer(), &self.stops, sel.head) / scale;
            let eff_scroll = keep_caret_visible(old_scroll, cur_caret_x, text_w, inner_w);
            let local_x = (at_x - clip_x0 + eff_scroll).max(0.0);
            let byte = byte_for_stop_px(val.buffer(), &self.stops, local_x * scale);
            let (anchor, head) = if extend {
                (sel.anchor, byte)
            } else {
                (byte, byte)
            };
            let new_caret_x = stop_px_for_byte(val.buffer(), &self.stops, head) / scale;
            let new_scroll = keep_caret_visible(eff_scroll, new_caret_x, text_w, inner_w);
            (Selection { anchor, head }, new_scroll)
        }) else {
            return;
        };
        self.resolved_scroll_x = new_scroll;
        if new_sel != sel || new_scroll.to_bits() != old_scroll.to_bits() {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| {
                    let _ = v.apply(Edit::SetSelection {
                        anchor: new_sel.anchor,
                        head: new_sel.head,
                    });
                    v.set_scroll_x(new_scroll);
                });
            });
        }
    }

    /// Handle a key-down press while the field is enabled.
    #[expect(
        clippy::too_many_arguments,
        reason = "key-down dispatch passes event fields and widget actions directly"
    )]
    fn handle_key_down(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
        on_submit: OnSub,
        key: Key,
        repeat: bool,
        modifiers: Modifiers,
        text: &str,
        command: Option<kui_core::input::TextCommand>,
    ) -> Handled
    where
        Src: FieldSource,
        OnChg: FieldAction,
        OnSub: FieldAction,
    {
        if let Some(edit) = resolve_command_edit(key, modifiers, command) {
            let applied = self.apply_edit_and_scroll(cx, source, style, insets, edit);
            if applied.text {
                on_change.fire(cx.lease());
            }
            Handled::Yes
        } else if key == Key::Named(NamedKey::Enter) && modifiers.is_empty() {
            if on_submit.is_configured() {
                if !repeat {
                    on_submit.fire(cx.lease());
                }
                Handled::Yes
            } else {
                Handled::No
            }
        } else if !text.is_empty()
            && !modifiers.contains(Modifiers::SUPER)
            && !modifiers.contains(Modifiers::CONTROL)
            && text.chars().all(|c| !c.is_control())
        {
            let applied = self.apply_edit_and_scroll(
                cx,
                source,
                style,
                insets,
                Edit::Insert {
                    text,
                    replace: None,
                },
            );
            if applied.text {
                on_change.fire(cx.lease());
            }
            Handled::Yes
        } else {
            Handled::No
        }
    }
}

/// Read `Part::Bay`'s layout insets from the active feel via `lease`.
fn bay_insets(lease: &Lease<'_>, look: crate::Look) -> EdgeInsets {
    lease.state(look.scope()).map_or(EdgeInsets::ZERO, |scope| {
        scope
            .feel(lease)
            .recipe(Part::Bay, Finish::Neutral)
            .layout
            .insets
    })
}

/// Inner content clip rect `[x0, y0, x1, y1]` in field-local logical points,
/// snapped to whole device pixels so `RowKind::Scroll` clipping is exact at
/// `1x`, `1.5x`, and `2x`.
fn inner_clip_rect(size: Size, insets: EdgeInsets, scale: f32) -> [f32; 4] {
    let x0 = snap(insets.left, scale);
    let y0 = snap(insets.top, scale);
    let x1 = snap((size.width - insets.right).max(insets.left), scale).max(x0);
    let y1 = snap((size.height - insets.bottom).max(insets.top), scale).max(y0);
    [x0, y0, x1, y1]
}

/// Round `v` to the nearest whole device pixel (`kui_core::layout::snap`).
#[inline]
fn snap(v: f32, scale: f32) -> f32 {
    if scale > 0.0 && v.is_finite() {
        (v * scale).round() / scale
    } else {
        0.0
    }
}

/// Canonicalize a scroll offset: finite, `>= 0.0`, and `-0.0` normalized to `+0.0`.
#[inline]
const fn canonical_scroll(x: f32) -> f32 {
    if !x.is_finite() || x <= 0.0 { 0.0 } else { x }
}

/// Clamp `scroll_x` into `[0.0, (text_w - inner_w).max(0.0)]` and adjust it
/// minimally so `caret_x` stays inside `[scroll_x, scroll_x + inner_w]`.
#[must_use]
fn keep_caret_visible(scroll_x: f32, caret_x: f32, text_w: f32, inner_w: f32) -> f32 {
    let max_scroll = (text_w - inner_w).max(0.0);
    let mut s = canonical_scroll(scroll_x).min(max_scroll);
    let cx = if caret_x.is_finite() {
        caret_x.max(0.0)
    } else {
        0.0
    };
    if cx < s {
        s = cx;
    } else if cx > s + inner_w {
        s = cx - inner_w;
    }
    canonical_scroll(s).min(max_scroll)
}

/// Whether `at` lies inside `[0, 0, size.width, size.height]`.
fn inside(at: Point, size: Size) -> bool {
    at.x >= 0.0 && at.y >= 0.0 && at.x < size.width && at.y < size.height
}

/// Resolve a key press's editing command, preferring the host's explicit
/// `command` (`T2` IME/AppKit bindings) over the default `text_command` table.
fn resolve_command_edit(
    key: Key,
    modifiers: Modifiers,
    command: Option<kui_core::input::TextCommand>,
) -> Option<Edit<'static>> {
    command
        .or_else(|| text_command(key, modifiers))
        .and_then(Edit::from_command)
}

/// Whether `edit` is provably a no-op on `buffer` without mutating it.
fn is_known_noop(buffer: &EditBuffer, edit: Edit<'_>) -> bool {
    let text = buffer.text();
    let sel = buffer.selection();
    match edit {
        Edit::SelectAll => sel.anchor == 0 && sel.head == text.len() && buffer.marked().is_none(),
        Edit::Delete { dir, .. } => {
            if !sel.is_caret() || buffer.marked().is_some() {
                return false;
            }
            if text.is_empty() {
                return true;
            }
            match dir {
                kui_core::input::EditDirection::Backward | kui_core::input::EditDirection::Left => {
                    sel.head == 0
                }
                kui_core::input::EditDirection::Forward | kui_core::input::EditDirection::Right => {
                    sel.head == text.len()
                }
            }
        }
        Edit::Move { dir, extend, .. } => {
            if buffer.marked().is_some() {
                return false;
            }
            if !sel.is_caret() && !extend {
                return false;
            }
            match dir {
                kui_core::input::EditDirection::Backward | kui_core::input::EditDirection::Left => {
                    sel.head == 0 && (extend || sel.anchor == 0)
                }
                kui_core::input::EditDirection::Forward | kui_core::input::EditDirection::Right => {
                    sel.head == text.len() && (extend || sel.anchor == text.len())
                }
            }
        }
        Edit::Insert { text: ins, replace } => {
            ins.is_empty() && replace.is_none() && sel.is_caret() && buffer.marked().is_none()
        }
        _ => false,
    }
}

/// Walk extended grapheme boundaries of `buffer`, calling `visit(stop_idx, byte)`
/// in exact 1-to-1 correspondence with `TextEngine::caret_stops`.
fn for_each_grapheme_boundary(buffer: &EditBuffer, mut visit: impl FnMut(usize, usize)) {
    let text = buffer.text();
    let total_utf16 = buffer.utf16_len();
    visit(0, 0);
    let mut stop = 1usize;
    let mut byte = 0usize;
    let mut utf16 = 0usize;
    while byte < text.len() {
        let cur_u = u32::try_from(utf16).unwrap_or(u32::MAX);
        let next_u = u32::try_from(utf16.saturating_add(1).min(total_utf16)).unwrap_or(u32::MAX);
        let range = buffer.byte_range(Utf16Range::new(cur_u, next_u));
        let next_byte = range.end.max(byte + 1).min(text.len());
        utf16 += text[byte..next_byte]
            .chars()
            .map(char::len_utf16)
            .sum::<usize>();
        byte = next_byte;
        visit(stop, byte);
        stop += 1;
    }
}

/// Device-pixel x coordinate of UTF-8 byte offset `target_byte` in `stops`.
fn stop_px_for_byte(buffer: &EditBuffer, stops: &[f32], target_byte: usize) -> f32 {
    let text = buffer.text();
    if stops.is_empty() || text.is_empty() {
        return 0.0;
    }
    let target = target_byte.min(text.len());
    if text.is_ascii() && !text.as_bytes().contains(&b'\r') {
        return stops
            .get(target)
            .or_else(|| stops.last())
            .copied()
            .unwrap_or(0.0);
    }
    let mut best_idx = 0usize;
    for_each_grapheme_boundary(buffer, |idx, byte| {
        if byte <= target {
            best_idx = idx;
        }
    });
    stops
        .get(best_idx)
        .or_else(|| stops.last())
        .copied()
        .unwrap_or(0.0)
}

/// Nearest extended-grapheme byte offset to `target_px` (device pixels).
fn byte_for_stop_px(buffer: &EditBuffer, stops: &[f32], target_px: f32) -> usize {
    let text = buffer.text();
    if stops.is_empty() || text.is_empty() {
        return 0;
    }
    let mut best_idx = 0usize;
    let mut best_dist = f32::INFINITY;
    for (idx, &x) in stops.iter().enumerate() {
        let dist = (x - target_px).abs();
        if dist < best_dist {
            best_dist = dist;
            best_idx = idx;
        }
    }
    if text.is_ascii() && !text.as_bytes().contains(&b'\r') {
        return best_idx.min(text.len());
    }
    let mut found_byte = text.len();
    for_each_grapheme_boundary(buffer, |idx, byte| {
        if idx == best_idx {
            found_byte = byte;
        }
    });
    found_byte
}

impl<Src: FieldSource, OnChg: FieldAction, OnSub: FieldAction> Body
    for TextFieldBody<Src, OnChg, OnSub>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let field = rd.widget::<TextField<Src, OnChg, OnSub>>();
        let layout = field.look.read(rd).layout(rd, Part::Bay);
        let insets = layout.insets;
        // Size boundary: measure only the style's empty single-line box —
        // never read `FieldState::value` so typing/editing cannot resize the
        // field or trigger parent relayout.
        let line = cx.text("", field.style);
        let preferred_w = field
            .width
            .unwrap_or(DEFAULT_FIELD_WIDTH)
            .max(layout.min.width)
            .max(insets.left + insets.right);
        let preferred_h = (line.size.height + insets.top + insets.bottom)
            .max(layout.min.height)
            .max(MIN_FIELD_HEIGHT);
        let size = cx
            .constraints()
            .constrain(Size::new(preferred_w, preferred_h));
        if let Some(first_baseline) = line.first_baseline {
            let inner_h = (size.height - insets.top - insets.bottom).max(0.0);
            let center_y = insets.top + 0.5 * inner_h;
            cx.set_baseline((center_y - 0.5 * line.size.height + first_baseline).max(0.0));
        }
        size
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let field = rd.widget::<TextField<Src, OnChg, OnSub>>();
        let size = cx.size();
        let scale = cx.scale();
        let changed = self.has_placed
            && (self.placed_size != size || self.placed_scale.to_bits() != scale.to_bits());
        self.has_placed = true;
        self.placed_size = size;
        self.placed_scale = scale;
        if changed {
            field.source.bump_row_sync(cx);
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let field = rd.widget::<TextField<Src, OnChg, OnSub>>();
        let look = field.look;
        let scope = look.read(rd);
        let recipe = scope.recipe(rd, Part::Bay, Finish::Neutral);
        let value = field.source.read(rd).read(rd);

        if !field.enabled && !cx.is_recheck() {
            self.dragging = false;
            self.taken = false;
        }

        let size = cx.size();
        let scale = cx.scale();
        let state = self.visual_state(field.enabled);
        let focused = self.focused && field.enabled;
        let ring = focused.then_some(&FIELD_FOCUS_RING);
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        let _ink = paint_part(cx, look, part);

        let insets = recipe.layout.insets;
        let [left, top, right, bottom] = inner_clip_rect(size, insets, scale);
        let inner_w = (right - left).max(0.0);
        let inner_h = (bottom - top).max(0.0);
        if inner_w <= 0.0 || inner_h <= 0.0 {
            if !cx.is_recheck() {
                self.resolved_scroll_x = 0.0;
            }
            return;
        }

        let text = value.text();
        let selection = value.selection();
        let (text_w, line_h) = match cx.text_engine_mut() {
            Some(engine) => {
                debug_assert!(
                    engine.text_style(field.style).is_none_or(|s| {
                        s.shape.max_lines == 1
                            && s.shape.overflow != kui_text::TextOverflow::Ellipsis
                    }),
                    "TextField requires a single-line non-ellipsized StyleId \
                     (`TextStyle::default().max_lines(1)` with `TextOverflow::Clip`, not `.single_line()`)"
                );
                self.measure_stops(engine, text, field.style, scale)
            }
            None => {
                self.stops.clear();
                self.stops.push(0.0);
                (0.0, inner_h)
            }
        };

        let caret_dev = stop_px_for_byte(value.buffer(), &self.stops, selection.head);
        let caret_pt = caret_dev / scale;
        let eff_scroll_x = keep_caret_visible(value.scroll_x(), caret_pt, text_w, inner_w);
        if !cx.is_recheck() {
            self.resolved_scroll_x = eff_scroll_x;
        }

        let center_y = top + 0.5 * inner_h;
        let band_h = if line_h > 0.0 {
            line_h.min(inner_h)
        } else {
            inner_h
        };
        let band_top = snap(center_y - 0.5 * band_h, scale).max(top);
        let band_bottom = snap(band_top + band_h, scale).min(bottom);

        let sel_rect = if focused && !selection.is_caret() && !text.is_empty() {
            let range = selection.range();
            let sx0 = stop_px_for_byte(value.buffer(), &self.stops, range.start) / scale;
            let sx1 = stop_px_for_byte(value.buffer(), &self.stops, range.end) / scale;
            let (lo, hi) = if sx0 <= sx1 { (sx0, sx1) } else { (sx1, sx0) };
            (hi > lo).then_some([left + lo, band_top, left + hi, band_bottom])
        } else {
            None
        };

        let caret_rect = if focused {
            let caret_w_px = (CARET_WIDTH_PT * scale).round().max(1.0);
            let scroll_px = (eff_scroll_x * scale).round();
            let inner_w_px = (inner_w * scale).round();
            let max_caret_px = (scroll_px + inner_w_px - caret_w_px).max(scroll_px);
            let caret_left_px = caret_dev.round().clamp(scroll_px, max_caret_px);
            Some([
                left + caret_left_px / scale,
                band_top,
                left + (caret_left_px + caret_w_px) / scale,
                band_bottom,
            ])
        } else {
            None
        };

        let Some(inner_row) = cx.row(0) else {
            return;
        };
        cx.group(inner_row, |cx| {
            if let Some(rect) = sel_rect {
                cx.fill_rect(rect, look.paint(Token::AccentSoft));
            }
            if !text.is_empty() {
                let ink = if field.enabled {
                    Token::TextStrong
                } else {
                    Token::MutedDim
                };
                cx.text_str(
                    [left, center_y],
                    text,
                    field.style,
                    Align2::LEFT_CENTER,
                    look.paint(ink),
                );
            } else if let Some(ref placeholder) = field.placeholder
                && !placeholder.is_empty()
            {
                cx.text_str(
                    [left, center_y],
                    placeholder.as_str(),
                    field.style,
                    Align2::LEFT_CENTER,
                    look.paint(Token::MutedDim),
                );
            }
            if let Some(rect) = caret_rect {
                cx.fill_rect(rect, look.paint(Token::Accent));
            }
        });
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let field = rd.widget::<TextField<Src, OnChg, OnSub>>();
        let state = field.source.read(rd);
        let _ = state.read(rd);
        let _ = rd.local(&state.row_sync);
        let insets = field.look.read(rd).layout(rd, Part::Bay).insets;
        let Some(inner_row) = cx.row(0) else {
            return;
        };
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let mut row =
            RowLocal::new(parent, RowKind::Scroll).with_translation(-self.resolved_scroll_x, 0.0);
        row.params = inner_clip_rect(self.placed_size, insets, self.placed_scale);
        cx.delta().write_row(inner_row, row);
    }

    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(field) = cx.widget::<TextField<Src, OnChg, OnSub>>() else {
            return Handled::No;
        };
        let (source, style, enabled, on_change, on_submit, look) = (
            field.source,
            field.style,
            field.enabled,
            field.on_change,
            field.on_submit,
            field.look,
        );
        let size = cx.size();
        let insets = bay_insets(cx.lease(), look);

        let before_state = self.visual_state(enabled);
        let before_focused = self.focused && enabled;
        if !enabled {
            self.dragging = false;
        }

        let handled = match *event {
            Event::Enter => {
                self.over = true;
                Handled::No
            }
            Event::Leave => {
                self.over = false;
                self.taken = false;
                Handled::No
            }
            Event::FocusGained { .. } => {
                self.focused = true;
                Handled::No
            }
            Event::FocusLost => {
                self.focused = false;
                self.dragging = false;
                Handled::No
            }
            Event::Cancel => {
                self.dragging = false;
                self.taken = false;
                Handled::No
            }
            Event::Down {
                button: PointerButton::Primary,
                at,
                modifiers,
            } => {
                self.over = inside(at, size);
                if !enabled {
                    self.taken = true;
                    self.dragging = false;
                } else {
                    cx.focus();
                    cx.capture();
                    self.dragging = true;
                    self.pointer_select(
                        cx.lease(),
                        source,
                        style,
                        size,
                        insets,
                        at.x,
                        modifiers.contains(Modifiers::SHIFT),
                    );
                }
                Handled::Yes
            }
            Event::Down { at, .. } => {
                self.over = inside(at, size);
                Handled::No
            }
            Event::Move { at } => {
                self.over = inside(at, size);
                if self.dragging && enabled {
                    self.pointer_select(cx.lease(), source, style, size, insets, at.x, true);
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::Up { button, at, .. } => {
                self.over = inside(at, size);
                if button == PointerButton::Primary && (self.dragging || self.taken) {
                    self.dragging = false;
                    self.taken = false;
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::Click { button, .. }
            | Event::DragStart { button, .. }
            | Event::LongPress { button, .. }
                if button == PointerButton::Primary =>
            {
                Handled::Yes
            }
            Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                text,
                command,
            } if enabled => self.handle_key_down(
                cx, source, style, insets, on_change, on_submit, key, repeat, modifiers, text,
                command,
            ),
            _ => Handled::No,
        };

        let after_state = self.visual_state(enabled);
        let after_focused = self.focused && enabled;
        if after_state != before_state || after_focused != before_focused {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let field = cx.widget::<TextField<Src, OnChg, OnSub>>()?;
        field.enabled.then_some(CursorIcon::Text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_caret_visible_clamps_and_scrolls_minimally() {
        // Fits inside inner_w: always 0.
        assert_eq!(keep_caret_visible(40.0, 20.0, 80.0, 100.0), 0.0);
        // Caret already inside [50, 150]: scroll stays put.
        assert_eq!(keep_caret_visible(50.0, 120.0, 200.0, 100.0), 50.0);
        // Caret moves past right edge: scroll advances minimally.
        assert_eq!(keep_caret_visible(50.0, 175.0, 200.0, 100.0), 75.0);
        // Caret moves past left edge: scroll pulls back minimally.
        assert_eq!(keep_caret_visible(50.0, 30.0, 200.0, 100.0), 30.0);
        // Overscrolled after shrink/delete: clamps to max_scroll.
        assert_eq!(keep_caret_visible(180.0, 120.0, 130.0, 100.0), 30.0);
        // Negative/NaN scroll normalized to 0.
        assert_eq!(keep_caret_visible(-5.0, 0.0, 200.0, 100.0), 0.0);
        assert_eq!(keep_caret_visible(f32::NAN, 0.0, 200.0, 100.0), 0.0);
    }

    #[test]
    fn grapheme_boundaries_match_ascii_precomposed_and_combining_marks() {
        for (sample, expected) in [
            ("", vec![0]),
            ("abc", vec![0, 1, 2, 3]),
            ("café", vec![0, 1, 2, 3, 5]),
            ("über ß", vec![0, 2, 3, 4, 5, 6, 8]),
            ("e\u{301}x", vec![0, 3, 4]),
        ] {
            let buf = EditBuffer::with_text(sample, true);
            let mut got = Vec::new();
            for_each_grapheme_boundary(&buf, |idx, byte| {
                assert_eq!(idx, got.len());
                got.push(byte);
            });
            assert_eq!(got, expected, "sample={sample:?}");
        }
    }

    #[test]
    fn field_value_normalizes_newlines_and_clamps_on_set_text() {
        let mut val = FieldValue::with_text("hello world");
        assert_eq!(val.selection(), Selection::caret(11));
        let _ = val.apply(Edit::Insert {
            text: "\r\nfoo\nbar",
            replace: None,
        });
        assert_eq!(val.text(), "hello world foo bar");

        val.set_scroll_x(120.0);
        let _ = val.set_text("hi");
        assert_eq!(val.text(), "hi");
        assert_eq!(val.selection(), Selection::caret(2));

        let _ = val.clear();
        assert_eq!(val.text(), "");
        assert_eq!(val.selection(), Selection::caret(0));
        assert_eq!(val.scroll_x(), 0.0);
    }

    #[test]
    fn explicit_event_command_takes_precedence_over_text_command_table() {
        use kui_core::input::{EditDirection, EditUnit, TextCommand};

        let host_cmd = TextCommand::Move {
            dir: EditDirection::Backward,
            unit: EditUnit::Document,
            extend: false,
        };
        // Ctrl-A is unmapped by `text_command`, so explicit host `command` wins (T2 seam).
        assert_eq!(
            resolve_command_edit(Key::Character('a'), Modifiers::CONTROL, Some(host_cmd)),
            Edit::from_command(host_cmd)
        );
        // ArrowRight maps to Move(Right, Grapheme), but explicit host `command` still wins.
        assert_eq!(
            resolve_command_edit(
                Key::Named(NamedKey::ArrowRight),
                Modifiers::NONE,
                Some(host_cmd)
            ),
            Edit::from_command(host_cmd)
        );
        // Without explicit `command`, falls back to `text_command`.
        assert_eq!(
            resolve_command_edit(Key::Named(NamedKey::ArrowRight), Modifiers::NONE, None),
            Some(Edit::Move {
                dir: EditDirection::Right,
                unit: EditUnit::Grapheme,
                extend: false,
            })
        );
    }
}
