//! [`TextField`]: M1 Latin-only single-line text field (`W3a`).
//!
//! Built directly on [`kui_text::edit::EditBuffer`] (`single_line = true`) with
//! [`PlainLine`] and [`kui_text::edit::EditBehavior::NATIVE`], so `T2` adds IME
//! composition without rewriting the field (`s9-ime-note.md` §2,
//! `s9-t2-0-api.md`).
//!
//! # Architecture
//!
//! - **Window-scoped editing state ([`FieldState`] / [`FieldValue`]):** text,
//!   caret/selection (`EditBuffer`), and requested horizontal scroll offset
//!   (`scroll_x`) live in a [`kui_core::state!`] cell inside the app's state
//!   struct (or as its own `StateId<FieldState>`), so forms with multiple
//!   fields can read, validate, and clear them in submit actions and fresh
//!   builds match incremental builds byte-for-byte. Cross-lane layout and
//!   clamped scroll values (`Place -> Props` and `Paint -> Props`) travel
//!   through private tracked `Local` cells on [`FieldState`], keeping
//!   `Frame::deferred == 0`.
//! - **Size boundary:** [`TextFieldBody::measure`]
//!   depends only on constraints, `Part::SUNKEN` layout insets/min (a bare
//!   field's own insets, [`TextField::bare`]), optional preferred
//!   [`TextField::width`], and the declared style's single-line
//!   `line_box` height — never on the typed string's width. Typing or deleting
//!   never resizes the field or triggers parent relayout.
//! - **Segment root + clipped scroll row:** mounted with
//!   `SegmentSpec { root: true, overlay: false }` and `rows: 1` (giving an
//!   `origin_row` plus owned inner content row `0`). The recessed `Part::SUNKEN`
//!   chassis and the feel's [`Part::FIELD_RING`] focus ring (shown on both
//!   pointer and keyboard focus per `w-design.md` §6) paint on `origin_row`
//!   (neither in a bare field); selection highlight, text/placeholder glyphs, and
//!   non-blinking caret paint inside `PaintCx::group(inner_row, ...)` clipped
//!   to the field's inner content rect and horizontally scrolled by
//!   `RowKind::Scroll` (whole-device-pixel snapped).
//! - **Cached `O(n)` caret stops:** caret stops and UTF-8 byte offsets are
//!   computed in one linear pass via [`ShapedText::caret_stops`] and cached on
//!   [`TextFieldBody`] by `(Arc<ShapedText>, scale.to_bits())` (`Arc::ptr_eq`),
//!   so `Paint` reuses the event pass's stops and caret/focus/hover/drag moves
//!   compute zero stop passes.
//! - **Zero literal colours:** every quad and glyph resolves through
//!   [`crate::Look`] palette [`Token`]s.
//! - **Password fields ([`TextField::secure`]):** the field draws one bullet
//!   (U+2022) per grapheme of its text (a letter with its accents, a flag or
//!   an emoji sequence is one), from a buffer the body reuses, and
//!   shapes only the bullets, so the text never reaches the text engine. The
//!   caret stops are the bullets' with each byte offset replaced by the
//!   text's own at that bullet, so the caret, the selection and the clicks
//!   land on bullet edges while the selection stays in the text's bytes.
//!   Word moves and deletes cross the whole text, as if it were one word,
//!   so the caret never shows where the password's words end. It takes
//!   text from the host's text system ([`NodeFlags::TEXT_INPUT`]) and
//!   answers secure, with bullets in its window, so the host holds secure
//!   event input and limits the input sources.

// The timing check's `widgets/field_type_2k` frames (kui-render-bench).
// Not API.
#[cfg(any(test, feature = "testing"))]
pub mod ab;
mod undo;

use std::fmt;
use std::marker::PhantomData;
use std::sync::Arc;
#[cfg(debug_assertions)]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Instant;

use kui_core::cells::Local;
use kui_core::input::{
    Button as PointerButton, Command, CursorIcon, EditDirection, EditUnit, Event, FocusCause,
    Handled, ImeSnapshotLocal, Key, Modifiers, NamedKey, Point, TextCommand, TextEvent,
    text_command,
};
use kui_core::layout::{Align, Align2, EdgeInsets, Size, snap};
use kui_core::node::{LaneBits, MountSpec, NodeFlags, NodeId, RecordReserve, SegmentSpec};
#[cfg(debug_assertions)]
use kui_core::phase::Untracked;
use kui_core::phase::{
    Action, Body, CursorCx, EventCx, Lease, Lens, LensAtMut, Marks, MeasureCx, PAINT, PaintCx,
    PlaceCx, PropsCx, Rd, State as CoreState, StateCx, StateId, TextInputCx, lane,
};
use kui_core::undo::TextUndo;
use kui_records::{KindId, RowIndex, RowKind, RowLocal};
use kui_text::edit::{
    Applied, Composition, Edit, EditBuffer, PlainLine, Recording, Selection, TextHistory, UndoKind,
    grapheme_starts,
};
use kui_text::{ShapedText, StyleId, TextEngine};
use kui_types::Rect;

use crate::feel::{Finish, Part, PartDraw, State, paint_part};
use crate::kinds;
use crate::look::{Themed, WidgetInput, WidgetProps};
use crate::text::Text;
use crate::theme::Token;
use crate::widget::Widget;

pub(crate) use undo::Typing;
use undo::{Answer, History, Now, Who};

/// Paint's lane bit, to mark on transient hover/focus changes.
const PAINT_LANE: LaneBits = LaneBits::from_bits(1 << PAINT);

/// Default preferred logical width of a [`TextField`] under loose or unbounded
/// horizontal constraints.
pub const DEFAULT_FIELD_WIDTH: f32 = 200.0;

/// Minimum logical height of a [`TextField`] so single-line inputs match
/// control row heights (`Part::KEY` minimum height).
pub const MIN_FIELD_HEIGHT: f32 = 30.0;

/// Default glyph reserve for [`TextField`] text runs, sized so typical
/// single-line inputs (up to 256 bytes) paint with `over_reserve == 0` and
/// `chunk_moves == 0`.
pub const DEFAULT_FIELD_RESERVE: u32 = 256;

/// Default [`TextField::max_bytes`]: a paste may leave at most 2 KiB in a
/// field.
///
/// The rule for it: it is the largest power of two `L` that, on the
/// reference machine and with the field's script (Latin), keeps a Select
/// All and a paste of `L` bytes, timed as its dispatch plus the frame
/// after it, at most half the period of the fastest display in KUI's
/// native-refresh contract (165 Hz: 6.06 ms, so 3.03 ms) at its longest
/// step, in each of two runs. Then `L` bytes of CJK and emoji, shaped with
/// the host's fallback faces, take the same check; while their longest
/// step is over it, `L` halves. The field's cost grows with its whole
/// text: each edit copies and reshapes it, and each repaint emits every
/// glyph.
///
/// The numbers it came from, two runs of the ignored measurement
/// `a_paste_steps_against_the_frame_budget` (kui-widgets'
/// `field_allocations` tests): Latin pastes of 8 KiB took 1.81-1.86 ms at
/// their longest step and 16 KiB 3.56-3.75 ms, so the Latin rule gives
/// 8 KiB. CJK and emoji with the host's faces took 6.2-6.5 ms at the median
/// at 8 KiB, 3.3-3.5 ms at p90 at 4 KiB (4.2-4.4 ms at the longest step)
/// and 1.8-2.1 ms at the longest step at 2 KiB, so the bound halved twice,
/// to 2 KiB.
/// The cost is about linear to 1 MiB (100 kB: a 19-20 ms dispatch; 1 MiB:
/// 214-216 ms, plus a 14-18 ms frame). The measurement asserts the rule at
/// this value on the Latin row and on the curated CJK and emoji row.
///
/// Re-derive it when the field gains complex scripts, when a faster display
/// joins the contract, or when edit-bounded shaping (F-550) lands.
pub const DEFAULT_FIELD_MAX_BYTES: usize = 2 * 1024;

/// Caret thickness in logical points (`1 pt`, snapped to at least `1 px`).
const CARET_WIDTH_PT: f32 = 1.0;

/// What a password field draws for each grapheme of its text: the bullet
/// the core puts in a secure answer's window ([`ImeSnapshotLocal::BULLET`]).
const BULLET: char = '\u{2022}';
const _: () = assert!(BULLET as u32 == ImeSnapshotLocal::BULLET as u32);

/// The bullets a password field's buffers hold room for at first, so a
/// password of up to that many bytes never grows them.
const MASK_RESERVE: usize = 64;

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

impl<S: Send + 'static, M: Copy + PartialEq + Send + 'static> FieldAction for Action<S, M, ()> {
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
///
/// A password field's value is secure ([`Self::is_secure`]): it hands out no
/// selected text and its `Debug` hides the text, while [`Self::text`] still
/// reads the real text, which is what the app signs in with.
///
/// A clone is another value: put under a field, it ends the field's undo
/// history as any other value does.
pub struct FieldValue {
    buffer: EditBuffer,
    scroll_x: f32,
    /// A password field ([`TextField::secure`]) last laid this value out.
    secure: bool,
    /// Edits that changed the text, wrapping: the count a password field's
    /// answer to the host's text system starts its revision from.
    edits: u32,
    /// Which value this is: each new value takes the next number, a clone
    /// too ([`Self::mark`]).
    instance: u32,
}

/// A [`FieldValue`]'s mark: which value it is, and its count of edits. A
/// field's undo history keeps the mark of the last change it saw, and
/// another mark means the text changed behind it, or another value is
/// under the field (a swap, a row moved under an index lens, a value
/// replaced whole or by a clone), so it drops its groups rather than
/// splice at stale offsets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Mark {
    instance: u32,
    edits: u32,
}

/// The next [`FieldValue::instance`]: one atomic add per value made, none
/// per edit.
fn next_instance() -> u32 {
    static NEXT: AtomicU32 = AtomicU32::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl Clone for FieldValue {
    /// The text, selection and scroll, as another value: a clone takes the
    /// next instance, so a field whose history saw the source drops it
    /// when the clone is put under it, though the text and the count of
    /// edits are the same.
    fn clone(&self) -> Self {
        Self {
            buffer: self.buffer.clone(),
            scroll_x: self.scroll_x,
            secure: self.secure,
            edits: self.edits,
            instance: next_instance(),
        }
    }
}

impl fmt::Debug for FieldValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut out = f.debug_struct("FieldValue");
        if self.secure {
            out.field("buffer", &format_args!("<hidden>"));
        } else {
            out.field("buffer", &self.buffer);
        }
        out.field("scroll_x", &self.scroll_x)
            .field("secure", &self.secure)
            .finish()
    }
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
            secure: false,
            edits: 0,
            instance: next_instance(),
        }
    }

    /// A single-line field value holding `text`, with the caret at its end.
    #[must_use]
    pub fn with_text(text: &str) -> Self {
        Self {
            buffer: EditBuffer::with_text(text, true),
            scroll_x: 0.0,
            secure: false,
            edits: 0,
            instance: next_instance(),
        }
    }

    /// An empty single-line field value whose backing text storage is
    /// pre-reserved for at least `capacity` UTF-8 bytes so steady typing up to
    /// `capacity` does not reallocate.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            buffer: EditBuffer::with_capacity(capacity, true),
            scroll_x: 0.0,
            secure: false,
            edits: 0,
            instance: next_instance(),
        }
    }

    /// The current UTF-8 text: the real text, a password field's too.
    #[must_use]
    pub fn text(&self) -> &str {
        self.buffer.text()
    }

    /// Whether a password field ([`TextField::secure`]) holds this value.
    /// The field writes it at each Place, which runs at mount and whenever
    /// its props change, so it is `false` until the field's first Place
    /// and follows the field's `secure` from its first frame on. The write
    /// marks no reader: a Build that shows something by `is_secure` is not
    /// run again when it changes, so a view reads its own flag, the one it
    /// passes to [`TextField::secure`]. A secure value hands out no
    /// selected text ([`Self::selected_text`]) and its `Debug` prints
    /// `<hidden>` for the text.
    #[must_use]
    pub const fn is_secure(&self) -> bool {
        self.secure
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
    ///
    /// Empty for a secure value ([`Self::is_secure`]), whatever is selected:
    /// a password's text is never handed out to be copied or cut. The Edit
    /// menu's Cut and Copy, and the clipboard's wiring, take the field's
    /// text from here and refuse a secure field outright (Cut deletes
    /// nothing either).
    #[must_use]
    pub fn selected_text(&self) -> &str {
        if self.secure {
            ""
        } else {
            self.buffer.selected_text()
        }
    }

    /// Requested horizontal scroll offset in logical points (`>= 0.0`).
    ///
    /// For the clamped offset last drawn onto the inner scroll row, see
    /// [`FieldState::shown_scroll`].
    #[must_use]
    pub const fn scroll_x(&self) -> f32 {
        self.scroll_x
    }

    /// Set the horizontal scroll offset (clamped to `>= 0.0`, finite). The
    /// next paint/props pass also clamps it to `[0, (text_w - inner_w).max(0)]`.
    pub const fn set_scroll_x(&mut self, scroll_x: f32) {
        self.scroll_x = canonical_scroll(scroll_x);
    }

    /// Read-only access to the underlying [`EditBuffer`], which holds the
    /// real text of a secure value too: clipboard code reads
    /// [`Self::selected_text`], never the buffer's.
    #[must_use]
    pub const fn buffer(&self) -> &EditBuffer {
        &self.buffer
    }

    /// Apply an [`Edit`] against [`PlainLine`].
    pub fn apply(&mut self, edit: Edit<'_>) -> Applied {
        let applied = self.buffer.apply(edit, &PlainLine);
        self.applied(applied)
    }

    /// [`Self::apply`] for the user's edit, kept in `into`'s history for
    /// its undo (the field's body, design 2.1 §3.3).
    pub(crate) fn apply_recorded(&mut self, edit: Edit<'_>, into: Recording<'_>) -> Applied {
        let applied = self.buffer.apply_recorded(edit, &PlainLine, into);
        self.applied(applied)
    }

    /// Undo `history`'s newest group into the text: `None` with nothing to
    /// undo, during a composition, or when the text no longer holds what
    /// the group did (the history is then cleared).
    pub(crate) fn undo(&mut self, history: &mut TextHistory) -> Option<Applied> {
        let applied = history.undo(&mut self.buffer)?;
        Some(self.applied(applied))
    }

    /// Redo `history`'s group undone last, as [`Self::undo`].
    pub(crate) fn redo(&mut self, history: &mut TextHistory) -> Option<Applied> {
        let applied = history.redo(&mut self.buffer)?;
        Some(self.applied(applied))
    }

    /// Which value this is and its count of edits ([`Mark`]).
    pub(crate) const fn mark(&self) -> Mark {
        Mark {
            instance: self.instance,
            edits: self.edits,
        }
    }

    /// Count an edit that changed the text, and scroll an empty text home.
    fn applied(&mut self, applied: Applied) -> Applied {
        if applied.text {
            self.edits = self.edits.wrapping_add(1);
        }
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

/// What `Place` last laid out for one [`TextField`]: committed box size,
/// device scale, and the field's node. Carried in a private tracked cell on
/// [`FieldState`]: `Props` reads the box and the scale, and a program's
/// write reads the node, untracked, to void the field's undo report.
#[derive(Debug, Clone, Copy, PartialEq)]
struct FieldPlacement {
    size: Size,
    scale: f32,
    node: Option<NodeId>,
}

impl Default for FieldPlacement {
    fn default() -> Self {
        Self {
            size: Size::ZERO,
            scale: 1.0,
            node: None,
        }
    }
}

/// Debug-only RAII guard held by [`TextFieldBody`] while mounted against a
/// [`FieldState`], clearing its liveness flag on unmount or rebind.
#[cfg(debug_assertions)]
struct MountGuard {
    key: usize,
    live: Arc<AtomicBool>,
}

#[cfg(debug_assertions)]
impl Drop for MountGuard {
    fn drop(&mut self) {
        self.live.store(false, Ordering::Release);
    }
}

#[cfg(debug_assertions)]
fn record_live_mount(field: &mut FieldState, live: Arc<AtomicBool>) {
    let slot = field.live_mount.get_mut();
    if let Some(existing) = slot.as_ref() {
        debug_assert!(
            !existing.load(Ordering::Acquire),
            "two live TextFields mounted against the same FieldState: \
             each mounted TextField must own its own FieldState"
        );
    }
    *slot = Some(live);
}

kui_core::state! {
    /// Window-scoped editing state for one [`TextField`].
    ///
    /// One [`FieldState`] belongs to one mounted [`TextField`]: mounting two
    /// fields against the same state overwrites each other's layout and scroll
    /// cells (enforced by a `debug_assert!` when a second live field places
    /// against the same state). Embed directly inside an app's `state!` struct
    /// (nested `state!` structs are `Tracked`) so multi-field forms can read,
    /// validate, and clear fields in actions, or insert standalone with
    /// `lease.insert_state(FieldState::new)`.
    pub struct FieldState {
        /// Text, selection, and requested horizontal scroll offset.
        pub value: Local<FieldValue>,
        /// What `Place` last laid out: the committed box size and device
        /// scale, which `Props` reads, and the field's node, which a
        /// program's write reads to void the field's undo report.
        placement: Local<FieldPlacement>,
        /// Effective clamped horizontal scroll offset written by `Paint` and
        /// read solely by `Props`.
        shown_scroll_x: Local<f32>,
        /// Debug-only liveness flag catching two simultaneously mounted
        /// `TextField`s sharing one `FieldState` (`Untracked` so debug and
        /// release record identical `Place` dependencies; `0` bytes in release).
        #[cfg(debug_assertions)]
        live_mount: kui_core::phase::Untracked<Option<Arc<std::sync::atomic::AtomicBool>>>,
    }
}

impl FieldState {
    /// Create an empty [`FieldState`] inside any [`StateCx`].
    #[must_use]
    pub fn new<S: Send + 'static>(cx: &mut StateCx<'_, S>) -> Self {
        Self {
            value: cx.local(FieldValue::new()),
            placement: cx.local(FieldPlacement::default()),
            shown_scroll_x: cx.local(0.0),
            #[cfg(debug_assertions)]
            live_mount: Untracked::new(None),
        }
    }

    /// Create a [`FieldState`] pre-populated with `text` (caret at end).
    #[must_use]
    pub fn with_text<S: Send + 'static>(cx: &mut StateCx<'_, S>, text: &str) -> Self {
        Self {
            value: cx.local(FieldValue::with_text(text)),
            placement: cx.local(FieldPlacement::default()),
            shown_scroll_x: cx.local(0.0),
            #[cfg(debug_assertions)]
            live_mount: Untracked::new(None),
        }
    }

    /// Create an empty [`FieldState`] with at least `capacity` UTF-8 bytes
    /// pre-reserved in its [`EditBuffer`].
    #[must_use]
    pub fn with_capacity<S: Send + 'static>(cx: &mut StateCx<'_, S>, capacity: usize) -> Self {
        Self {
            value: cx.local(FieldValue::with_capacity(capacity)),
            placement: cx.local(FieldPlacement::default()),
            shown_scroll_x: cx.local(0.0),
            #[cfg(debug_assertions)]
            live_mount: Untracked::new(None),
        }
    }

    /// Tracked read of the field's [`FieldValue`] in any phase.
    #[must_use]
    pub fn read<'f, L: lane::Lane>(&'f self, rd: &Rd<'f, L>) -> &'f FieldValue {
        rd.local(&self.value)
    }

    /// Tracked Build read of the field's [`FieldValue`] through [`crate::Ui`].
    #[must_use]
    pub fn read_ui<'c>(&'c self, ui: &crate::Ui<'_>) -> &'c FieldValue {
        ui.read(&self.value)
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

    /// The clamped horizontal scroll offset as last drawn onto the inner scroll
    /// row (zero before the first frame).
    #[must_use]
    pub const fn shown_scroll(&self, lease: &Lease<'_>) -> f32 {
        *self.shown_scroll_x.get(lease)
    }

    /// Programmatically replace the field's text via [`Edit::SetText`], marking
    /// readers only if text, selection, marked composition, or scroll changed.
    ///
    /// The program's change ends the field's undo history: the Edit menu
    /// stops naming its typing at once, and Undo in the field never
    /// reaches a group typed before it. So do [`Self::clear`] and an
    /// [`Self::edit`] that changes the text.
    pub fn set_text(&mut self, marks: &mut Marks, text: &str) -> Applied {
        let before = self.value.current().mark();
        let applied = self
            .value
            .edit_if(marks, |v| tracked(v, |v| v.set_text(text)));
        self.wrote(marks, before);
        applied
    }

    /// Programmatically clear the field's text, selection, and scroll offset,
    /// marking readers only if anything changed.
    pub fn clear(&mut self, marks: &mut Marks) -> Applied {
        let before = self.value.current().mark();
        let applied = self.value.edit_if(marks, |v| tracked(v, FieldValue::clear));
        self.wrote(marks, before);
        applied
    }

    /// Mutate the underlying [`FieldValue`] in place and mark readers.
    pub fn edit<R>(&mut self, marks: &mut Marks, f: impl FnOnce(&mut FieldValue) -> R) -> R {
        let value = self.value.current();
        let (before, secure) = (value.mark(), value.is_secure());
        let out = self.value.edit(marks, |value| {
            let out = f(value);
            // Whether the text is hidden is the field's to say, not the
            // value's: one put in another's place is as secret.
            value.secure = secure;
            if value.instance != before.instance {
                // Another value, maybe one the field's history saw before
                // (taken out and put back): the write counts as an edit, so
                // its mark is new to that history.
                value.edits = value.edits.wrapping_add(1);
            }
            out
        });
        self.wrote(marks, before);
        out
    }

    /// The program wrote the value, whose mark was `before`: if the text
    /// changed, or another value took its place, the window's undo report
    /// from the field this state was last placed in is voided, if it is for
    /// the value written over (`Marks::text_undo_void`: a field bound to
    /// another state since reports for that one's). The field drops its
    /// history when it next reads the value, as its mark moved. A password
    /// field's report is for no value, so it stays: the field keeps Undo
    /// for its typing until its editing ends, as its key does.
    fn wrote(&mut self, marks: &mut Marks, before: Mark) {
        if self.value.current().mark() != before
            && let Some(node) = self.placement.current().node
        {
            marks.text_undo_void(node, before.instance);
        }
    }
}

/// Apply `f` to `v` and return `(applied, changed)` for [`Local::edit_if`],
/// marking readers whenever text, selection, marked composition, or canonical
/// scroll changed.
fn tracked(v: &mut FieldValue, f: impl FnOnce(&mut FieldValue) -> Applied) -> (Applied, bool) {
    let before_scroll = canonical_scroll(v.scroll_x).to_bits();
    let applied = f(v);
    let changed = applied.text
        || applied.selection
        || applied.marked
        || canonical_scroll(v.scroll_x).to_bits() != before_scroll;
    (applied, changed)
}

/// What a user's edit did ([`TextFieldBody::tell`]).
#[derive(Debug, Clone, Copy, Default)]
struct Edited {
    /// The text changed.
    text: bool,
    /// It is typing, which an Undo would reverse ([`typed`]).
    typed: bool,
    /// A composition opened, changed or closed.
    marked: bool,
}

impl Edited {
    /// This edit and `next`, of one input.
    const fn then(self, next: Self) -> Self {
        Self {
            text: self.text || next.text,
            typed: self.typed || next.typed,
            marked: self.marked || next.marked,
        }
    }
}

/// Whether an edit that did `applied` is typing an Undo would reverse. A
/// composition is typing once it commits, not at its steps, and one that
/// was cancelled never was; but one that took the place of other text (a
/// selection, a range its step named: `lost`) has changed that, and no
/// cancel brings it back. `composing`: one is open now.
const fn typed(applied: &Applied, lost: bool, composing: bool) -> bool {
    lost || match applied.composition {
        Composition::None => applied.text && !composing,
        Composition::Started | Composition::Cancelled => false,
        // Committed or restarted elsewhere: some of it stays as typed.
        _ => true,
    }
}

/// The field's value as its history reads it ([`Now`]), from `source`.
fn now<Src: FieldSource>(lease: &Lease<'_>, source: Src) -> Option<Now> {
    source.get(lease).map(|state| Now::of(state.get(lease)))
}

/// The edit `edit` is in a field's history: a delete, or typing (an edit
/// that changes no text records nothing, whatever its kind).
const fn undo_kind(edit: &Edit<'_>) -> UndoKind {
    if matches!(edit, Edit::Delete { .. }) {
        UndoKind::Delete
    } else {
        UndoKind::Typing
    }
}

/// The bytes of `buffer`'s text outside its open composition.
fn settled_len(buffer: &EditBuffer) -> usize {
    buffer.text().len() - buffer.marked().map_or(0, |marked| marked.len())
}

mod sealed {
    #[cfg(debug_assertions)]
    use super::{Arc, AtomicBool, record_live_mount};
    use super::{
        CoreState, FieldPlacement, FieldState, Lens, LensAtMut, Marks, NodeId, PaintCx, PlaceCx,
        Size, StateId, TextUndo,
    };

    pub trait FieldSourceSealed {
        /// Write what Place laid out, and whether the field is a password
        /// field into its value ([`super::FieldValue::is_secure`]), in one
        /// queued write. `report`: Place changed what the field's history
        /// holds (it was bound to this state from another, or turned into
        /// a password field), so its report replaces the window's undo
        /// report from its node (`Marks::text_undo_replace`).
        fn set_placement(
            &self,
            cx: &mut PlaceCx<'_>,
            size: Size,
            scale: f32,
            secure: bool,
            report: Option<TextUndo>,
        );
        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32);
        /// The field's report, given from its Paint (`node`), which found
        /// the value changed behind its history: it replaces the window's
        /// report from `node` (`Marks::text_undo_replace`). Writes no
        /// state: the source names the state the write is queued against,
        /// and an index lens is never followed.
        fn report(&self, cx: &mut PaintCx<'_>, node: NodeId, report: TextUndo);
        /// Whether the field is a password field, into its value again,
        /// from its Paint: the value was replaced through its cell, and a
        /// new one says it is not secure.
        fn secure_again(&self, cx: &mut PaintCx<'_>, secure: bool);
        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>);
    }

    /// Set `field`'s value secure or not without marking its readers: no
    /// lane draws or lays out by it (the field draws by its own props), so
    /// a Build that reads the value is not run again, and Place defers
    /// nothing.
    fn set_secure(field: &mut FieldState, marks: &mut Marks, secure: bool) {
        field.value.edit_if(marks, |value| {
            value.secure = secure;
            ((), false)
        });
    }

    /// [`FieldSourceSealed::set_placement`]'s write: the placement (an
    /// equal one marks nothing), the secure flag, and the report Place
    /// gave (a rebind's void, a hidden field's Undo for its typing).
    fn placed(
        field: &mut FieldState,
        marks: &mut Marks,
        next: FieldPlacement,
        secure: bool,
        report: Option<TextUndo>,
    ) {
        field.placement.set(marks, next);
        set_secure(field, marks, secure);
        if let Some(report) = report
            && let Some(node) = next.node
        {
            marks.text_undo_replace(node, report);
        }
    }

    impl FieldSourceSealed for StateId<FieldState> {
        fn set_placement(
            &self,
            cx: &mut PlaceCx<'_>,
            size: Size,
            scale: f32,
            secure: bool,
            report: Option<TextUndo>,
        ) {
            let node = cx.node();
            let next = FieldPlacement {
                size,
                scale,
                node: Some(node),
            };
            cx.update(*self, move |field, marks| {
                placed(field, marks, next, secure, report);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            cx.update(*self, move |field, marks| {
                field.shown_scroll_x.set(marks, scroll_x);
            });
        }

        fn report(&self, cx: &mut PaintCx<'_>, node: NodeId, report: TextUndo) {
            cx.update(*self, move |_, marks| marks.text_undo_replace(node, report));
        }

        fn secure_again(&self, cx: &mut PaintCx<'_>, secure: bool) {
            cx.update(*self, move |field, marks| set_secure(field, marks, secure));
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            cx.update(*self, move |field, _marks| {
                record_live_mount(field, live);
            });
        }
    }

    impl<S: CoreState> FieldSourceSealed for Lens<S, FieldState> {
        fn set_placement(
            &self,
            cx: &mut PlaceCx<'_>,
            size: Size,
            scale: f32,
            secure: bool,
            report: Option<TextUndo>,
        ) {
            let node = cx.node();
            let next = FieldPlacement {
                size,
                scale,
                node: Some(node),
            };
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                placed(lens.get_mut(state), marks, next, secure, report);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).shown_scroll_x.set(marks, scroll_x);
            });
        }

        fn report(&self, cx: &mut PaintCx<'_>, node: NodeId, report: TextUndo) {
            cx.update(self.state(), move |_, marks| {
                marks.text_undo_replace(node, report)
            });
        }

        fn secure_again(&self, cx: &mut PaintCx<'_>, secure: bool) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                set_secure(lens.get_mut(state), marks, secure);
            });
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            let lens = *self;
            cx.update(lens.state(), move |state, _marks| {
                let read = std::ptr::from_ref(lens.get(state));
                claim_one(
                    read,
                    lens.get_mut(state),
                    live,
                    format_args!("a Lens's get and get_mut reach two fields ({lens:?})"),
                );
            });
        }
    }

    /// Record the mount on the field a lens reaches, once its `get` (whose
    /// result is `read`) and its `get_mut` (`write`) are found to reach one
    /// field: the field reads through `get` and writes through `get_mut`,
    /// so a pair that disagrees would show one field and edit the other
    /// (the rule of `Lens::new` and `LensAtMut::new`). `which` names the
    /// lens in the panic.
    #[cfg(debug_assertions)]
    fn claim_one(
        read: *const FieldState,
        write: &mut FieldState,
        live: Arc<AtomicBool>,
        which: std::fmt::Arguments<'_>,
    ) {
        debug_assert!(
            std::ptr::eq(read, &raw const *write),
            "{which}: a TextField would show one and edit the other"
        );
        record_live_mount(write, live);
    }

    impl<S: CoreState> FieldSourceSealed for LensAtMut<S, FieldState> {
        fn set_placement(
            &self,
            cx: &mut PlaceCx<'_>,
            size: Size,
            scale: f32,
            secure: bool,
            report: Option<TextUndo>,
        ) {
            let node = cx.node();
            let next = FieldPlacement {
                size,
                scale,
                node: Some(node),
            };
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                placed(lens.get_mut(state), marks, next, secure, report);
            });
        }

        fn set_shown_scroll(&self, cx: &mut PaintCx<'_>, scroll_x: f32) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                lens.get_mut(state).shown_scroll_x.set(marks, scroll_x);
            });
        }

        fn report(&self, cx: &mut PaintCx<'_>, node: NodeId, report: TextUndo) {
            cx.update(self.state(), move |_, marks| {
                marks.text_undo_replace(node, report)
            });
        }

        fn secure_again(&self, cx: &mut PaintCx<'_>, secure: bool) {
            let lens = *self;
            cx.update(lens.state(), move |state, marks| {
                set_secure(lens.get_mut(state), marks, secure);
            });
        }

        #[cfg(debug_assertions)]
        fn claim_mount(&self, cx: &mut PlaceCx<'_>, live: Arc<AtomicBool>) {
            let lens = *self;
            cx.update(lens.state(), move |state, _marks| {
                let read = std::ptr::from_ref(lens.get(state));
                claim_one(
                    read,
                    lens.get_mut(state),
                    live,
                    format_args!(
                        "a LensAtMut's get and get_mut reach two elements at {}",
                        lens.at()
                    ),
                );
            });
        }
    }
}

/// How a [`TextField`] reaches its window-scoped [`FieldState`].
///
/// A standalone [`StateId<FieldState>`], the [`Lens`] of a [`FieldState`]
/// field inside a shared form state, or the [`LensAtMut`] of one element of
/// an array of them (a field in each row).
pub trait FieldSource: sealed::FieldSourceSealed + Copy + PartialEq + Send + 'static {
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
}

impl<S: CoreState> FieldSource for Lens<S, FieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f FieldState {
        rd.field(*self)
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a FieldState> {
        let lens = *self;
        lease.state(lens.state()).map(|state| lens.get(state))
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut FieldState, &mut Marks) -> R,
    ) -> Option<R> {
        let lens = *self;
        lease.update(lens.state(), |state, marks| {
            write(lens.get_mut(state), marks)
        })
    }
}

impl<S: CoreState> FieldSource for LensAtMut<S, FieldState> {
    fn read<'f, L: lane::Lane>(&self, rd: &Rd<'f, L>) -> &'f FieldState {
        rd.field_at(LensAtMut::read(*self))
    }

    fn get<'a>(&self, lease: &'a Lease<'_>) -> Option<&'a FieldState> {
        let lens = *self;
        lease.state(lens.state()).map(|state| lens.get(state))
    }

    fn update<R>(
        &self,
        lease: &mut Lease<'_>,
        write: impl FnOnce(&mut FieldState, &mut Marks) -> R,
    ) -> Option<R> {
        let lens = *self;
        lease.update(lens.state(), |state, marks| {
            write(lens.get_mut(state), marks)
        })
    }
}

/// A themed single-line Latin text input field (`W3a`).
///
/// Construct with [`TextField::new`] (standalone `StateId<FieldState>`) or
/// [`TextField::of`] (a [`FieldState`] field inside an app form's `state!`
/// struct). `style` is any declared [`StyleId`] of one line, a label's too
/// (`TextStyle::default().single_line()`): the field scrolls its line, so it
/// draws the text it edits whole, whatever the style does with a line too
/// long for its box. Its placeholder keeps the style's cut. A style that may
/// wrap is refused, in debug and release builds alike, when the field
/// measures.
///
/// ```
/// use kui_core::phase::{Config, Phases};
/// use kui_text::{DeclaredStyles, TextStyle};
/// use kui_widgets::{FieldState, TextField};
///
/// let mut declared = DeclaredStyles::new();
/// let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let field_st = phases.lease().insert_state(FieldState::new);
///
/// let field = TextField::new(field_st, style)
///     .placeholder("Name")
///     .width(180.0);
/// assert!(field.enabled);
/// assert_eq!(field.width, Some(180.0));
/// assert!(!field.secure);
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct TextField<Src = StateId<FieldState>, OnChg = (), OnSub = (), OnBlur = ()> {
    /// Window-scoped editing state handle or lens.
    pub source: Src,
    /// Declared text style of one line, as a label's.
    pub style: StyleId,
    /// Optional placeholder shown in [`Token::MutedDim`] when text is empty.
    pub placeholder: Option<Text>,
    /// Optional preferred logical width (defaults to [`DEFAULT_FIELD_WIDTH`]).
    pub width: Option<f32>,
    /// Whether the field accepts focus and editing input.
    pub enabled: bool,
    /// Glyph count reserved in the node's segment (`RecordReserve::glyph_run`).
    pub reserve_glyphs: u32,
    /// A password field: see [`TextField::secure`].
    pub secure: bool,
    /// The most bytes a paste may leave in the field: see
    /// [`TextField::max_bytes`].
    pub max_bytes: usize,
    /// Entry mode: see [`TextField::entry`].
    pub entry: bool,
    /// A bare field's insets, or `None` for the themed bay: see
    /// [`TextField::bare`].
    pub bare: Option<EdgeInsets>,
    /// Where a text narrower than the field sits across it: see
    /// [`TextField::align`].
    pub align: Align,
    /// Action fired whenever user input changes the field's text.
    pub on_change: OnChg,
    /// Action fired on bare Enter (`!repeat`); when unconfigured (`()`), Enter
    /// bubbles (`Handled::No`) unless [`Self::entry`] is set.
    pub on_submit: OnSub,
    /// Action fired whenever the field loses the focus: see
    /// [`TextField::on_blur`].
    pub on_blur: OnBlur,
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
            secure: false,
            max_bytes: DEFAULT_FIELD_MAX_BYTES,
            entry: false,
            bare: None,
            align: Align::Min,
            on_change: (),
            on_submit: (),
            on_blur: (),
        }
    }

    /// A single-line text field bound to a [`FieldState`] field inside an
    /// enclosing `state!` struct `S`, through the field's [`Lens`]
    /// (`Form::name(st)`, which `state!` makes), or to one element of an
    /// array of them through its [`LensAtMut`].
    #[must_use]
    pub const fn of<Src: FieldSource>(field: Src, style: StyleId) -> TextField<Src, (), ()> {
        TextField {
            source: field,
            style,
            placeholder: None,
            width: None,
            enabled: true,
            reserve_glyphs: DEFAULT_FIELD_RESERVE,
            secure: false,
            max_bytes: DEFAULT_FIELD_MAX_BYTES,
            entry: false,
            bare: None,
            align: Align::Min,
            on_change: (),
            on_submit: (),
            on_blur: (),
        }
    }
}

impl<Src, OnChg, OnSub, OnBlur> TextField<Src, OnChg, OnSub, OnBlur> {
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

    /// Make the field a password field (`true`), or a plain one again
    /// (`false`, a "show password" toggle).
    ///
    /// A password field:
    /// - draws one bullet (U+2022) per grapheme of its text (a letter with
    ///   its accents, a flag or an emoji sequence is one), never the text,
    ///   and shapes only the bullets; the caret, the selection and a click
    ///   land on the bullets' edges. The placeholder still shows as given;
    /// - moves and deletes by word (Option-Arrow, Option-Backspace) to the
    ///   text's edge, as if the password were one word, so the caret never
    ///   shows where its words end;
    /// - takes text from the host's text system ([`NodeFlags::TEXT_INPUT`])
    ///   and answers it secure, with bullets for its text (the answer's
    ///   window holds one bullet per UTF-16 unit, as the host's text system
    ///   counts, not one per grapheme), so on macOS the window holds secure
    ///   event input while the field has the focus, the input sources are
    ///   limited to the Roman ones, and the host answers the input method no
    ///   text;
    /// - marks its value secure ([`FieldValue::is_secure`]): the value hands
    ///   out no selected text, so Cut and Copy have nothing to take, and its
    ///   `Debug` hides the text. [`FieldValue::text`] still reads the real
    ///   text: it is what the app signs in with;
    /// - keeps no undo history, so no storage holds what was typed: while
    ///   its typing is the window's newest change it keeps Undo and Redo
    ///   and beeps, so an Undo meant for the typing never reverses the
    ///   app's edit behind it. A plain field that turns secure drops the
    ///   history it held in the frame that lays it out.
    ///
    /// ```
    /// use kui_core::phase::{Config, Phases};
    /// use kui_text::{DeclaredStyles, TextStyle};
    /// use kui_widgets::{FieldState, TextField};
    ///
    /// let mut declared = DeclaredStyles::new();
    /// let style = declared.declare(&TextStyle::default().font_size(14.0).single_line());
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let password = phases.lease().insert_state(FieldState::new);
    ///
    /// let field = TextField::new(password, style)
    ///     .placeholder("Password")
    ///     .secure(true);
    /// assert!(field.secure);
    /// ```
    #[must_use]
    pub const fn secure(mut self, secure: bool) -> Self {
        self.secure = secure;
        self
    }

    /// The most bytes a paste may leave in the field (default
    /// [`DEFAULT_FIELD_MAX_BYTES`]; `usize::MAX` lifts the bound). A paste
    /// whose text, with the field's text less the selection it replaces
    /// (none during a composition, which the paste lands after), comes to
    /// more is refused whole, before anything else: it changes nothing
    /// (text, selection, composition, scroll), fires no `on_change` and
    /// beeps (not for a held chord's repeat). It is never cut short. In a
    /// window the host commits a composition before it sends any Paste it
    /// read, so a refused paste there still ends the composition: the
    /// field leaves alone only what reached it. That commit keeps the input
    /// method's selection, as its prediction does (kui-types
    /// `ImeEdit::Unmark`), so a clause the input method had selected is the
    /// selection the paste replaces, and counts as one.
    ///
    /// It counts the UTF-8 bytes of the text as pasted, before a single
    /// line's breaks fold. It is a performance bound, not a validation
    /// rule: on the reference machine each edit costs about 0.2 ms per kB
    /// of field text, and each repaint about 15 µs per kB. It bounds pastes
    /// only: typed text, input-method text and the program's own
    /// [`FieldState::set_text`] are not checked (F-551), so a field can
    /// hold more, and then refuses any paste that does not replace enough
    /// of it.
    ///
    /// ```
    /// use kui_core::phase::{Config, Phases};
    /// use kui_text::{DeclaredStyles, TextStyle};
    /// use kui_widgets::{DEFAULT_FIELD_MAX_BYTES, FieldState, TextField};
    ///
    /// let mut declared = DeclaredStyles::new();
    /// let style = declared.declare(&TextStyle::default().max_lines(1));
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let note = phases.lease().insert_state(FieldState::new);
    ///
    /// assert_eq!(TextField::new(note, style).max_bytes, DEFAULT_FIELD_MAX_BYTES);
    /// let log = TextField::new(note, style).max_bytes(usize::MAX);
    /// assert_eq!(log.max_bytes, usize::MAX);
    /// ```
    #[must_use]
    pub const fn max_bytes(mut self, bytes: usize) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// Entry mode (for single-value fields such as a search or code box):
    ///
    /// - Gaining focus snapshots the field's text and selects all so typing
    ///   replaces it (a first click that focuses the field keeps that
    ///   select-all until a subsequent click positions the caret).
    /// - Bare Enter (`!repeat`) commits via `on_submit` (when configured) and
    ///   clears keyboard focus (`Lease::focus(None)`). Held-Enter repeats are
    ///   consumed without firing `on_submit` again.
    /// - Bare Escape (`!repeat`) restores the text snapshotted at focus gain
    ///   and clears keyboard focus (`Lease::focus(None)`).
    /// - Losing focus without committing (`Event::FocusLost`) restores the
    ///   snapshotted text.
    /// - **In an open sheet or alert** (its own modal pop-up), Enter with no
    ///   `on_submit` commits and passes the press on, so the same press
    ///   presses the default button with the text in; and Escape with
    ///   nothing to put back passes on, so it asks the sheet.
    ///
    /// Without `.entry(true)`, Escape stays [`Handled::No`] and focus neither
    /// selects all nor auto-reverts.
    #[must_use]
    pub const fn entry(mut self, entry: bool) -> Self {
        self.entry = entry;
        self
    }

    /// A bare field: no bay and no focus ring (it draws only its text, its
    /// selection and its caret), no minimum height, and `insets` between its
    /// edges and its text in place of the theme's bay insets. For a field
    /// set into something that draws its own ground and ring, such as a
    /// table cell's editor: the field is then as tall as its text style's
    /// line plus `insets`, or as its constraints make it, so it fits a
    /// table row, and with the cell's own insets its text starts where the
    /// cell's did. It reads no part of the theme's feel to lay itself out.
    ///
    /// ```
    /// use kui_core::layout::{Align, EdgeInsets};
    /// use kui_core::phase::{Config, Phases};
    /// use kui_text::{DeclaredStyles, TextStyle};
    /// use kui_widgets::{FieldState, TextField};
    ///
    /// let mut declared = DeclaredStyles::new();
    /// let style = declared.declare(&TextStyle::default().font_size(13.0).single_line());
    /// let mut phases = Phases::new(Config::default(), || {}, ());
    /// let cell = phases.lease().insert_state(FieldState::new);
    ///
    /// let insets = EdgeInsets::symmetric(6.0, 0.0);
    /// let editor = TextField::new(cell, style).bare(insets).align(Align::Max);
    /// assert_eq!(editor.bare, Some(insets));
    /// assert_eq!(editor.align, Align::Max);
    /// ```
    #[must_use]
    pub const fn bare(mut self, insets: EdgeInsets) -> Self {
        // Non-negative, as the bay's insets are (a NaN reads as 0).
        self.bare = Some(EdgeInsets {
            top: insets.top.max(0.0),
            right: insets.right.max(0.0),
            bottom: insets.bottom.max(0.0),
            left: insets.left.max(0.0),
        });
        self
    }

    /// Where a text narrower than the field sits across its inner box: at
    /// its left edge ([`Align::Min`], the default), its centre, or its
    /// right edge ([`Align::Max`], a column of amounts). The caret,
    /// the selection, a click and the placeholder go with it. A text as
    /// wide as the box or wider starts at the left edge and scrolls to keep
    /// the caret in view, whatever the alignment, as a Mac field does. The
    /// text is placed on whole device pixels, as a label anchored at the
    /// same point by the same alignment is. A placeholder is anchored by
    /// the alignment even when it is wider than the box, as a label is, so
    /// a long one is cut at its start or at both ends.
    #[must_use]
    pub const fn align(mut self, align: Align) -> Self {
        self.align = align;
        self
    }

    /// Fire `on_change` whenever user input modifies the text.
    #[must_use]
    pub fn on_change<C: FieldAction>(self, on_change: C) -> TextField<Src, C, OnSub, OnBlur> {
        TextField {
            source: self.source,
            style: self.style,
            placeholder: self.placeholder,
            width: self.width,
            enabled: self.enabled,
            reserve_glyphs: self.reserve_glyphs,
            secure: self.secure,
            max_bytes: self.max_bytes,
            entry: self.entry,
            bare: self.bare,
            align: self.align,
            on_change,
            on_submit: self.on_submit,
            on_blur: self.on_blur,
        }
    }

    /// Fire `on_submit` on bare Enter (`!repeat`) and consume the key. Without
    /// `on_submit`, Enter returns `Handled::No` and bubbles; with
    /// [`Self::entry`] it is kept, except in an open sheet or alert, where it
    /// commits and goes on to the default button.
    #[must_use]
    pub fn on_submit<Sub: FieldAction>(self, on_submit: Sub) -> TextField<Src, OnChg, Sub, OnBlur> {
        TextField {
            source: self.source,
            style: self.style,
            placeholder: self.placeholder,
            width: self.width,
            enabled: self.enabled,
            reserve_glyphs: self.reserve_glyphs,
            secure: self.secure,
            max_bytes: self.max_bytes,
            entry: self.entry,
            bare: self.bare,
            align: self.align,
            on_change: self.on_change,
            on_submit,
            on_blur: self.on_blur,
        }
    }

    /// Fire `on_blur` each time the field loses the focus, whatever moved
    /// it: a click elsewhere, Tab, the program's [`Lease::focus`], an entry
    /// field's Enter or Escape, or the field hiding while it has the focus.
    /// It fires once per loss, after the field has settled its own state
    /// (an entry field has put its text back, or kept its commit), so the
    /// action reads the text the field keeps. It does not fire while the
    /// window only stops being the key window (the focus stays), when the
    /// field turns disabled (it keeps the focus, so nothing fires until the
    /// focus moves), nor when the field unmounts with the focus (no focus
    /// event reaches a gone node).
    ///
    /// The field fires the action of its latest build at the moment the
    /// focus leaves, so an action that carries an edit's number names the
    /// edit the field was last built for. A focus moved from outside a
    /// handler leaves at the next input's dispatch or at the hover re-test
    /// after a frame, so a build may come between the program's move and
    /// the blur: a holder that ends one edit and begins the next in the
    /// same field, with the focus about to leave, must not rely on the
    /// number alone.
    ///
    /// The action runs inside the focus change, so it cannot move the focus
    /// (a focus event's lease asks nothing): it is for reading and writing
    /// state, such as committing what the field holds.
    #[must_use]
    pub fn on_blur<B: FieldAction>(self, on_blur: B) -> TextField<Src, OnChg, OnSub, B> {
        TextField {
            source: self.source,
            style: self.style,
            placeholder: self.placeholder,
            width: self.width,
            enabled: self.enabled,
            reserve_glyphs: self.reserve_glyphs,
            secure: self.secure,
            max_bytes: self.max_bytes,
            entry: self.entry,
            bare: self.bare,
            align: self.align,
            on_change: self.on_change,
            on_submit: self.on_submit,
            on_blur,
        }
    }
}

impl<Src: FieldSource, OnChg: FieldAction, OnSub: FieldAction, OnBlur: FieldAction> Widget
    for TextField<Src, OnChg, OnSub, OnBlur>
{
    type Body = TextFieldBody<Src, OnChg, OnSub, OnBlur>;

    fn spec(&self) -> MountSpec {
        // A password field takes text from the host's text system, so its
        // answer (secure) reaches the host; a plain one takes keys only,
        // for now: it does not take text from the host's text system yet.
        // Both set `TEXT_ENTRY` while enabled so key routers know plain keys
        // type into the field, and `CLICK_FOCUS` so a click focuses it. An
        // entry field also sets `BLUR_OUTSIDE`: a primary press outside it
        // that focuses nothing leaves it, and its focus loss restores the
        // text.
        let mut flags = match (self.enabled, self.secure) {
            (true, true) => {
                NodeFlags::POINTER
                    | NodeFlags::CURSOR
                    | NodeFlags::FOCUSABLE
                    | NodeFlags::CLICK_FOCUS
                    | NodeFlags::TEXT_INPUT
                    | NodeFlags::TEXT_ENTRY
            }
            (true, false) => {
                NodeFlags::POINTER
                    | NodeFlags::CURSOR
                    | NodeFlags::FOCUSABLE
                    | NodeFlags::CLICK_FOCUS
                    | NodeFlags::TEXT_ENTRY
            }
            (false, _) => NodeFlags::POINTER | NodeFlags::CURSOR,
        };
        if self.enabled && self.entry {
            flags |= NodeFlags::BLUR_OUTSIDE;
        }
        let placeholder_len = self
            .placeholder
            .as_ref()
            .map_or(0, |p| u32::try_from(p.len()).unwrap_or(u32::MAX));
        let glyphs = self.reserve_glyphs.max(placeholder_len);
        // Reserve chassis quads (from `Part::SUNKEN.chassis()`) + focus ring,
        // inner selection quad, inner glyph run, and inner caret quad so
        // focus/selection/typing transitions stay within reserve with
        // over_reserve == 0 and chunk_moves == 0. A bare field draws no
        // chassis and no ring. Its rows and segment stay the bay's, which
        // are fixed at mount, so `bare` may change without a remount.
        let chassis = Part::SUNKEN.chassis();
        let outer = if self.bare.is_some() {
            RecordReserve::NONE
        } else {
            chassis.with_extra_quads(Part::FIELD_RING.cap())
        };
        let reserve = outer
            .records(KindId::Quad, 1)
            .glyph_run(glyphs)
            .records(KindId::Quad, 1);
        MountSpec {
            flags,
            reserve,
            rows: chassis.rows + 1,
            ..MountSpec::new(kinds::TEXT_FIELD).segment(SegmentSpec {
                root: true,
                ..chassis.segment
            })
        }
    }

    fn make() -> Self::Body {
        TextFieldBody {
            over: false,
            dragging: false,
            focused: false,
            taken: false,
            secure: false,
            align: Align::Min,
            focus_press: None,
            first_click_hold: false,
            has_entry_snapshot: false,
            entry_committed: false,
            typing: Typing::default(),
            history: History::default(),
            bound: None,
            entry_snapshot: String::new(),
            stops_cache: CaretStopCache::new(),
            scratch_text: String::new(),
            bullets: String::new(),
            bounds: Vec::new(),
            answer: None,
            host_noops: 0,
            #[cfg(debug_assertions)]
            mount_guard: None,
            marker: PhantomData,
        }
    }
}

type FieldMarker<Src, OnChg, OnSub, OnBlur> = PhantomData<fn() -> (Src, OnChg, OnSub, OnBlur)>;

/// Per-body cache of `(stop_px, byte_offset)` pairs keyed by
/// `(Arc<ShapedText>, scale.to_bits())` via [`Arc::ptr_eq`], reusing `Vec`
/// capacity across shapes so `Paint` reuses `event`'s stops and unchanged-text
/// interactions perform `0` stop passes and `0` `Arc::clone`s.
struct CaretStopCache {
    of: Option<(Arc<ShapedText>, u32)>,
    text_w: f32,
    line_h: f32,
    monotone: bool,
    /// `bytes` were last remapped from a password field's bullets to its
    /// text's offsets ([`Self::remap`]): only a masked ensure may reuse them.
    masked: bool,
    stops: Vec<f32>,
    bytes: Vec<u32>,
    #[cfg(test)]
    recomputes: u64,
}

impl CaretStopCache {
    const fn new() -> Self {
        Self {
            of: None,
            text_w: 0.0,
            line_h: 0.0,
            monotone: true,
            masked: false,
            stops: Vec::new(),
            bytes: Vec::new(),
            #[cfg(test)]
            recomputes: 0,
        }
    }

    fn reset_empty(&mut self) {
        self.of = None;
        self.text_w = 0.0;
        self.monotone = true;
        self.stops.clear();
        self.stops.push(0.0);
        self.bytes.clear();
        self.bytes.push(0);
    }

    /// Ensure `stops` and `bytes` hold the caret stops for `(text, style, scale)`,
    /// returning `(text_width_pt, line_height_pt)`. Skips recomputation (and
    /// skips `Arc::clone`) whenever `engine.shape` returns the cached shape at
    /// the same scale, and the cache was last `masked` as this call is: a
    /// password field (`masked`) remaps `bytes` after every call
    /// ([`Self::remap`]), so a plain field never reuses its offsets.
    fn ensure(
        &mut self,
        engine: &mut TextEngine,
        text: &str,
        style: StyleId,
        scale: f32,
        masked: bool,
    ) -> (f32, f32) {
        if text.is_empty() {
            let line_h = engine
                .line_box(style, scale)
                .map_or(0.0, |line| line.height / scale);
            if self.of.is_some() || self.stops.len() != 1 || self.bytes.len() != 1 {
                self.reset_empty();
            }
            self.line_h = line_h;
            return (0.0, line_h);
        }

        let scale_bits = scale.to_bits();
        let Some(shaped) = engine.shape(text, style, None, scale) else {
            let line_h = engine
                .line_box(style, scale)
                .map_or(0.0, |line| line.height / scale);
            self.reset_empty();
            self.line_h = line_h;
            return (0.0, line_h);
        };

        if let Some((cached, cached_scale)) = &self.of
            && *cached_scale == scale_bits
            && self.masked == masked
            && Arc::ptr_eq(cached, shaped)
        {
            return (self.text_w, self.line_h);
        }

        if self.stops.capacity() <= text.len() {
            let target = (text.len() + 1)
                .next_power_of_two()
                .max(DEFAULT_FIELD_RESERVE as usize + 1);
            self.stops.reserve(target - self.stops.len());
            self.bytes.reserve(target - self.bytes.len());
        }
        shaped.caret_stops(text, &mut self.stops, &mut self.bytes);
        if self.stops.is_empty() || self.bytes.len() != self.stops.len() {
            self.stops.clear();
            self.stops.push(0.0);
            self.bytes.clear();
            self.bytes.push(0);
        }
        let last_stop = self.stops.last().copied().unwrap_or(0.0);
        let text_w = shaped.size().width.max(last_stop) / scale;
        let shaped_arc = Arc::clone(shaped);
        let line_h = engine
            .line_box(style, scale)
            .map_or(0.0, |line| line.height / scale);

        self.monotone = self.stops.windows(2).all(|w| w[0] <= w[1]);
        self.text_w = text_w;
        self.line_h = line_h;
        self.masked = masked;
        self.of = Some((shaped_arc, scale_bits));
        #[cfg(test)]
        {
            self.recomputes = self.recomputes.wrapping_add(1);
        }
        (text_w, line_h)
    }

    /// Replace the stops' byte offsets, the bullets' own after a masked
    /// [`Self::ensure`], by the text's (`bounds`, from [`mask`]): one stop
    /// per bullet edge, each the text's offset at that bullet. `O(n)`, no
    /// allocation. A shape that did not give one stop per bullet edge (no
    /// text engine) maps stop `k` to bullet edge `k`, clamped.
    fn remap(&mut self, bounds: &[u32]) {
        if self.bytes.len() == bounds.len() {
            self.bytes.copy_from_slice(bounds);
        } else {
            let last = bounds.len().saturating_sub(1);
            for (k, byte) in self.bytes.iter_mut().enumerate() {
                *byte = bounds.get(k.min(last)).copied().unwrap_or(0);
            }
        }
        self.masked = true;
    }

    /// Device-pixel x coordinate of UTF-8 byte offset `target_byte`: `O(1)` for
    /// pure-ASCII text, `O(log n)` binary search for multi-byte UTF-8.
    fn stop_px_for_byte(&self, target_byte: usize) -> f32 {
        if self.stops.is_empty() || self.bytes.is_empty() {
            return 0.0;
        }
        let target = u32::try_from(target_byte).unwrap_or(u32::MAX);
        let idx = if self.bytes.last().copied().unwrap_or(0) as usize + 1 == self.bytes.len() {
            (target as usize).min(self.stops.len() - 1)
        } else {
            match self.bytes.binary_search(&target) {
                Ok(i) => i,
                Err(i) => i.saturating_sub(1),
            }
        };
        self.stops
            .get(idx)
            .or_else(|| self.stops.last())
            .copied()
            .unwrap_or(0.0)
    }

    /// Nearest extended-grapheme byte offset to `target_px` (device pixels):
    /// `O(log n)` binary search on monotone LTR lines.
    fn byte_for_stop_px(&self, target_px: f32) -> usize {
        if self.stops.is_empty() || self.bytes.is_empty() {
            return 0;
        }
        let best_idx = if self.monotone {
            let hi = self.stops.partition_point(|&x| x < target_px);
            if hi == 0 {
                0
            } else if hi >= self.stops.len() {
                self.stops.len() - 1
            } else if (target_px - self.stops[hi - 1]).abs() <= (self.stops[hi] - target_px).abs() {
                let mut i = hi - 1;
                while i > 0 && self.stops[i - 1].to_bits() == self.stops[i].to_bits() {
                    i -= 1;
                }
                i
            } else {
                hi
            }
        } else {
            let mut best = 0usize;
            let mut best_dist = f32::INFINITY;
            for (idx, &x) in self.stops.iter().enumerate() {
                let dist = (x - target_px).abs();
                if dist < best_dist {
                    best_dist = dist;
                    best = idx;
                }
            }
            best
        };
        self.bytes
            .get(best_idx)
            .or_else(|| self.bytes.last())
            .copied()
            .unwrap_or(0) as usize
    }
}

/// `u32` of a length or an offset, saturating (text past 4 GiB).
fn to_u32(n: usize) -> u32 {
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// A password field's drawn text: one [`BULLET`] per grapheme of `text`
/// ([`grapheme_starts`]) into `bullets`, and the byte offset in `text` of
/// each bullet edge into `bounds` (`graphemes + 1` of them, `0` to
/// `text.len()`): the grapheme boundaries the caret sits on. A head inside
/// marked text, between two of them, draws at its grapheme's start edge.
/// `O(n)`; both are reused, and grow (to at least [`MASK_RESERVE`] bullets)
/// only when the text outgrows them, so a steady frame allocates nothing.
fn mask(text: &str, bullets: &mut String, bounds: &mut Vec<u32>) {
    bounds.clear();
    // `text.len() + 1` bounds the edges whatever the characters' widths.
    let edges = text.len() + 1;
    if bounds.capacity() < edges {
        bounds.reserve(edges.next_power_of_two().max(MASK_RESERVE + 1));
    }
    bounds.extend(grapheme_starts(text).map(to_u32));
    bounds.push(to_u32(text.len()));
    let want = (bounds.len() - 1) * BULLET.len_utf8();
    if bullets.len() > want {
        bullets.truncate(want);
    } else if bullets.len() < want {
        if bullets.capacity() < want {
            let target = want
                .next_power_of_two()
                .max(MASK_RESERVE * BULLET.len_utf8());
            bullets.reserve(target - bullets.len());
        }
        while bullets.len() < want {
            bullets.push(BULLET);
        }
    }
}

/// A password field's edit: a move or a delete by word goes to the line's
/// edge, the whole text's in a single-line field, as if the password were
/// one word, so the caret never shows where its words end. Any other edit
/// is unchanged.
const fn one_word(edit: Edit<'_>) -> Edit<'_> {
    match edit {
        Edit::Move {
            dir,
            unit: EditUnit::Word,
            extend,
        } => Edit::Move {
            dir,
            unit: EditUnit::Line,
            extend,
        },
        Edit::Delete {
            dir,
            unit: EditUnit::Word,
        } => Edit::Delete {
            dir,
            unit: EditUnit::Line,
        },
        edit => edit,
    }
}

/// Let go of `scratch`, the copy of its text a plain field made for its
/// caret stops: a password field keeps none (after a "hide password"
/// toggle the copy would outlive its use). One compare when there is none.
fn let_go(scratch: &mut String) {
    if scratch.capacity() != 0 {
        *scratch = String::new();
    }
}

/// A password field's answer before it has painted: secure, empty, with
/// bullets in its window.
fn empty_answer() -> ImeSnapshotLocal {
    ImeSnapshotLocal {
        window: [ImeSnapshotLocal::BULLET; ImeSnapshotLocal::WINDOW],
        secure: true,
        ..ImeSnapshotLocal::empty(Rect::ZERO)
    }
}

/// A password field's answer's text part, from `value`: the length, the
/// selection and the marked text in UTF-16 units, and the revision, the
/// value's edits that changed its text plus the host's inserts and marks
/// that changed nothing (`host_noops`), so each insert and mark the host
/// sends counts one, as the core predicts.
fn answer_text(answer: &mut ImeSnapshotLocal, value: &FieldValue, host_noops: u32) {
    let buffer = value.buffer();
    answer.utf16_len = to_u32(buffer.utf16_len());
    answer.selected = buffer.utf16_range(buffer.selection().range());
    answer.marked = buffer.marked().map(|marked| buffer.utf16_range(marked));
    answer.revision = value.edits.wrapping_add(host_noops);
    answer.secure = true;
}

/// Where Paint laid a password field's text out, in the field's own
/// coordinates (logical points).
#[derive(Clone, Copy)]
struct AnswerGeometry {
    /// The inner content rect: left, top, right, bottom.
    inner: [f32; 4],
    /// The text band's top and bottom.
    band: [f32; 2],
    /// How far right of the inner box's left edge the text starts
    /// ([`align_shift`]).
    shift: f32,
    /// The scroll drawn onto the inner row.
    scroll: f32,
    /// Device pixels per point.
    scale: f32,
    /// The caret's left edge and width, as painted.
    caret: [f32; 2],
    /// The style's font size.
    font_size: f32,
}

/// A password field's answer's geometry, after [`answer_text`]: the caret,
/// the selection's start and visible union, the visible part, and the
/// window around the marked text's start, else the selection's start, with
/// a bullet for each of its UTF-16 units (the host's text system counts
/// units, not graphemes) and the x of each unit boundary, the drawn
/// bullets' edges: a unit inside a grapheme takes its grapheme's start.
/// `stops` holds the bullets' stops with the text's byte offsets
/// ([`CaretStopCache::remap`]).
fn answer_geometry(
    answer: &mut ImeSnapshotLocal,
    value: &FieldValue,
    stops: &CaretStopCache,
    geo: AnswerGeometry,
) {
    let [left, top, right, bottom] = geo.inner;
    let [band_top, band_bottom] = geo.band;
    let band_h = (band_bottom - band_top).max(0.0);
    let x_of =
        |byte: usize| left + geo.shift + stops.stop_px_for_byte(byte) / geo.scale - geo.scroll;
    let [caret_x, caret_w] = geo.caret;
    let caret = Rect::from_xywh(caret_x, band_top, caret_w, band_h);
    let range = value.selection().range();
    answer.caret = caret;
    answer.selection_start = Rect::from_xywh(
        x_of(range.start).clamp(left, right.max(left)),
        band_top,
        caret_w,
        band_h,
    );
    answer.selection_union = if range.is_empty() {
        caret
    } else {
        let (a, b) = (x_of(range.start), x_of(range.end));
        let lo = a.min(b).clamp(left, right.max(left));
        let hi = a.max(b).clamp(lo, right.max(lo));
        Rect::from_xywh(lo, band_top, hi - lo, band_h)
    };
    answer.visible = Rect::from_xywh(left, top, (right - left).max(0.0), (bottom - top).max(0.0));
    answer.font_size = geo.font_size;

    let cap = ImeSnapshotLocal::WINDOW as u32;
    let anchor = answer
        .marked
        .map_or(answer.selected.start, |marked| marked.start);
    let start = anchor.saturating_sub(cap / 2);
    let end = start.saturating_add(cap).min(answer.utf16_len);
    let start = end.saturating_sub(cap).min(start);
    answer.window_start = start;
    answer.window_len = u8::try_from(end - start).unwrap_or(u8::MAX);
    answer.window = [ImeSnapshotLocal::BULLET; ImeSnapshotLocal::WINDOW];

    let buffer = value.buffer();
    let text = buffer.text();
    let mut byte = buffer.byte_offset(start as usize);
    let mut unit = to_u32(buffer.utf16_offset(byte));
    for c in text[byte..].chars() {
        if unit > end {
            break;
        }
        let x = x_of(byte);
        let units = to_u32(c.len_utf16());
        for at in unit.max(start)..unit.saturating_add(units).min(end + 1) {
            answer.advances[(at - start) as usize] = x;
        }
        unit = unit.saturating_add(units);
        byte += c.len_utf8();
    }
    if (start..=end).contains(&unit) {
        answer.advances[(unit - start) as usize] = x_of(byte);
    }
}

/// [`TextField`]'s body: transient pointer/focus state and cached caret stops
/// (`0` steady allocations; cross-lane layout and scroll values live in
/// [`FieldState`]).
pub struct TextFieldBody<Src, OnChg = (), OnSub = (), OnBlur = ()> {
    over: bool,
    dragging: bool,
    focused: bool,
    /// Disabled, it took a primary down and swallows the matching up.
    taken: bool,
    /// The props' [`TextField::secure`], as Place or the handler in
    /// progress last read it.
    secure: bool,
    /// The props' [`TextField::align`], as the handler in progress read it.
    align: Align,
    /// The stamp of the pointer press that gave the focus in entry mode: that
    /// press's own primary `Down` (same stamp) keeps the select-all instead of
    /// placing the caret. A right click's focus never matches a later left
    /// click, and the next primary `Down` takes it either way.
    focus_press: Option<Instant>,
    /// Holding the pointer down from the click that gained focus in entry mode,
    /// so its matching `Up` is consumed cleanly without dragging.
    first_click_hold: bool,
    /// Whether `entry_snapshot` holds a valid focus-gain text snapshot to
    /// restore on Escape or uncommitted `FocusLost`.
    has_entry_snapshot: bool,
    /// Set on bare Enter commit in entry mode so the subsequent `FocusLost`
    /// does not revert the committed text.
    entry_committed: bool,
    /// A password field's typing since it took the focus, for Undo: it
    /// keeps no history (design 2.1 D21).
    typing: Typing,
    /// A plain field's edit history since it took the focus.
    history: History,
    /// The state the field was last placed with: another one is a rebind,
    /// which drops the history.
    bound: Option<Src>,
    /// Reusable buffer storing the field's text at focus gain in entry mode.
    entry_snapshot: String,
    stops_cache: CaretStopCache,
    /// Reusable text scratch for disjoint borrow of state & `TextEngine` in
    /// `event` (allocates at most on growth, `0` allocs on steady frames). A
    /// password field never copies its text here.
    scratch_text: String,
    /// A password field's drawn text, its bullets ([`mask`]).
    bullets: String,
    /// The text's byte offset at each bullet edge ([`mask`]).
    bounds: Vec<u32>,
    /// A password field's answer to the host's text system: its text part
    /// refreshed after each edit, its geometry in Paint. Boxed (about half a
    /// kilobyte) and made the first time the field paints or edits as a
    /// password field.
    answer: Option<Box<ImeSnapshotLocal>>,
    /// The host's inserts and marks that changed no text ([`answer_text`]).
    host_noops: u32,
    /// Debug-only guard claiming exclusive mount ownership of the bound
    /// [`FieldState`], released on unmount or rebind (`0` bytes in release).
    #[cfg(debug_assertions)]
    mount_guard: Option<MountGuard>,
    marker: FieldMarker<Src, OnChg, OnSub, OnBlur>,
}

impl<Src, OnChg, OnSub, OnBlur> TextFieldBody<Src, OnChg, OnSub, OnBlur> {
    /// Whether this field currently has keyboard focus.
    #[must_use]
    pub const fn is_focused(&self) -> bool {
        self.focused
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

    /// The field turned into a password field: a fresh history takes the
    /// place of the one whose storage held what was typed, the last Cut or
    /// Copy's buffer goes too, and a focused field keeps Undo for the
    /// typing it held (D21). The report a focused field gives the window
    /// then; `None` for a field without the focus, whose history held
    /// nothing.
    fn hide(&mut self) -> Option<TextUndo> {
        let stamp = self.history.hide();
        let_go(&mut self.scratch_text);
        self.secure = true;
        self.focused.then(|| self.typing.hidden(stamp))
    }

    /// Paint's part in a change nothing told the field of, as Paint reads
    /// the value and Place does not (none in a re-test's run, which changes
    /// nothing).
    fn follow_value(
        &mut self,
        cx: &mut PaintCx<'_>,
        node: NodeId,
        source: Src,
        secure: bool,
        value: &FieldValue,
    ) where
        Src: FieldSource,
    {
        if cx.is_recheck() {
            return;
        }
        // A value that changed behind the history (a write to its cell, a
        // marked swap) ends it, so the Edit menu stops naming the typing
        // with no key (design 2.1 §3.3).
        if let Some(report) = self.history.behind(Now::of(value)) {
            source.report(cx, node, report);
        }
        // One put in another's place through its cell is not marked secure:
        // Place marks it, and does not run for a value.
        if value.is_secure() != secure {
            source.secure_again(cx, secure);
        }
    }

    /// Paint the bay and, while `focused`, its ring; the insets the text
    /// sits in. A bare field draws neither (its holder draws them) and
    /// pads by its own insets.
    fn paint_bay(
        &self,
        field: &Themed<TextField<Src, OnChg, OnSub, OnBlur>>,
        rd: &Rd<'_, lane::Paint>,
        cx: &mut PaintCx<'_>,
        focused: bool,
    ) -> EdgeInsets {
        if let Some(insets) = field.bare {
            return insets;
        }
        let (look, size) = (field.look, cx.size());
        let recipe = look.recipe(rd, Part::SUNKEN, Finish::Neutral);
        let state = self.visual_state(field.enabled);
        let ring = focused.then(|| look.recipe(rd, Part::FIELD_RING, Finish::Neutral));
        let part = PartDraw::new(recipe, state, [0.0, 0.0, size.width, size.height]).ring(ring);
        let _ink = paint_part(cx, look, part);
        recipe.layout.insets
    }

    /// Apply `edit` to `source`, marking `FieldState::value` only if the buffer
    /// actually changed, and recompute horizontal auto-scroll against the live
    /// text engine. `host`: the edit is an insert or a mark the host's text
    /// system sent, which counts one in a password field's answer even when
    /// it changed nothing. A user's edit is told on with [`Self::tell`].
    /// A plain field keeps it in its history as a `kind` edit; a password
    /// field keeps none (design 2.1 D21).
    #[expect(
        clippy::too_many_arguments,
        reason = "the edit, its kind and the widget's own props, as the handlers pass them"
    )]
    fn apply_edit_and_scroll(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        edit: Edit<'_>,
        kind: UndoKind,
        host: bool,
    ) -> Edited
    where
        Src: FieldSource,
    {
        let size = cx.size();
        let scale = cx.lease().scale();
        let [clip_x0, _, clip_x1, _] = inner_clip_rect(size, insets, scale);
        let inner_w = (clip_x1 - clip_x0).max(0.0);
        let secure = self.secure;
        let edit = if secure { one_word(edit) } else { edit };
        // The window's newest stamp before the edit: the history's open
        // group takes it only while its own stamp is still this one.
        let newest = if secure { 0 } else { cx.undo_mark().newest };
        let history = &mut self.history;
        let mut dropped = false;

        let (applied, typed) = source
            .update(cx.lease(), |field, marks| {
                field.value.edit_if(marks, |v| {
                    let before = settled_len(v.buffer());
                    let (applied, changed) = if secure {
                        tracked(v, |v| v.apply(edit))
                    } else {
                        dropped = history.check(v.mark());
                        let (applied, changed) = tracked(v, |v| {
                            v.apply_recorded(edit, history.recording(kind, newest))
                        });
                        history.saw(v.mark());
                        (applied, changed)
                    };
                    let lost = settled_len(v.buffer()) < before;
                    let composing = v.buffer().marked().is_some();
                    ((applied, typed(&applied, lost, composing)), changed)
                })
            })
            .unwrap_or_default();
        if dropped {
            let now = now(cx.lease(), source);
            self.history.dropped(cx, now);
        }
        if host && !applied.text {
            self.host_noops = self.host_noops.wrapping_add(1);
        }

        if applied.text || applied.selection || applied.marked {
            self.sync_scroll_after_event(cx.lease(), source, style, inner_w, scale);
        }
        if self.secure {
            // The text part of the answer now, so a take with no frame
            // between (a covered window) still sees this edit.
            let lease: &Lease<'_> = cx.lease();
            if let Some(field) = source.get(lease) {
                self.refresh_answer(field.get(lease));
            }
        }
        Edited {
            text: applied.text,
            typed,
            marked: applied.marked,
        }
    }

    /// Tell the app of a user's edit (`on_change`, when the text changed),
    /// and give the typing its place in the window's undo order: a plain
    /// field's history group takes its stamp after the app was told, unless
    /// the app recorded the change (design 2.1 §3.3).
    fn tell(&mut self, cx: &mut EventCx<'_>, source: Src, on_change: OnChg, edited: Edited)
    where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        if !self.secure {
            if edited.text || edited.typed || edited.marked {
                let fire = (edited.text && on_change.is_configured())
                    .then_some(|lease: &mut Lease<'_>| on_change.fire(lease));
                self.history
                    .told(cx, true, fire, |lease| now(lease, source));
            }
            return;
        }
        if edited.text && on_change.is_configured() {
            self.typing
                .told(cx, edited.typed, |lease| on_change.fire(lease));
        } else if edited.text {
            self.typing.untold(cx, edited.typed);
        } else if edited.typed {
            self.typing.kept(cx);
        }
        // Every edit, not only a composition's step: a program's write
        // ends a composition too, and the menu greys only while one is
        // open.
        let composing = now(cx.lease(), source).is_some_and(|now| now.composing);
        self.typing.compose(cx, composing);
    }

    /// Undo or Redo (`command`) at a plain field (design 2.1 §3.3): its
    /// own group when its history answers, else the command passes on. A
    /// field disabled while it has the focus keeps it, and its history: the
    /// Edit menu still names the typing, and the key beeps and changes
    /// nothing, as the menu's item does.
    #[expect(
        clippy::too_many_arguments,
        reason = "the command arm passes the widget's own fields, as the key-down arm does"
    )]
    fn undo_command(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
        command: Command,
        repeat: bool,
        enabled: bool,
    ) -> Handled
    where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        let Some(value) = now(cx.lease(), source) else {
            return Handled::No;
        };
        if !enabled {
            if !value.composing && self.history.answers(cx, command, value) == Who::Other {
                return Handled::No;
            }
            if !repeat && !value.composing {
                cx.lease().beep();
            }
            return Handled::Yes;
        }
        let undo = command == Command::Undo;
        let answer = self.history.command(cx, command, value, |cx, history| {
            source
                .update(cx.lease(), |field, marks| {
                    field.value.edit_if(marks, |v| {
                        let applied = if undo {
                            v.undo(history)
                        } else {
                            v.redo(history)
                        };
                        let mark = v.mark();
                        (applied.map(|applied| (applied, mark)), applied.is_some())
                    })
                })
                .flatten()
        });
        match answer {
            Answer::Kept => Handled::Yes,
            Answer::Passed => Handled::No,
            Answer::Refused => {
                if !repeat {
                    cx.lease().beep();
                }
                Handled::Yes
            }
            Answer::Applied(applied) => {
                let scale = cx.lease().scale();
                let [clip_x0, _, clip_x1, _] = inner_clip_rect(cx.size(), insets, scale);
                let inner_w = (clip_x1 - clip_x0).max(0.0);
                self.sync_scroll_after_event(cx.lease(), source, style, inner_w, scale);
                let fire = (applied.text && on_change.is_configured())
                    .then_some(|lease: &mut Lease<'_>| on_change.fire(lease));
                self.history
                    .told(cx, false, fire, |lease| now(lease, source));
                Handled::Yes
            }
        }
    }

    /// A password field's answer's text part, from `value` now ([`answer_text`]);
    /// the answer is made the first time.
    fn refresh_answer(&mut self, value: &FieldValue) {
        let answer = self.answer.get_or_insert_with(|| Box::new(empty_answer()));
        answer_text(answer, value, self.host_noops);
    }

    /// Paint's caret stops: shape what the field draws, its `text` or (a
    /// password field, `secure`) its bullets, and remap a password field's
    /// stops to its text's bytes. Returns `(text_width_pt, line_height_pt,
    /// font_size)`, the font size (for the answer) only for a password field;
    /// `inner_h` is the line height with no text engine.
    fn paint_stops(
        &mut self,
        engine: Option<&mut TextEngine>,
        text: &str,
        style: StyleId,
        scale: f32,
        secure: bool,
        inner_h: f32,
    ) -> (f32, f32, f32) {
        if secure {
            let_go(&mut self.scratch_text);
            mask(text, &mut self.bullets, &mut self.bounds);
        }
        let mut font_size = 0.0;
        let (text_w, line_h) = match engine {
            Some(engine) if secure => {
                font_size = engine
                    .text_style(style)
                    .map_or(0.0, |style| style.font_size);
                self.stops_cache
                    .ensure(engine, &self.bullets, style, scale, true)
            }
            Some(engine) => self.stops_cache.ensure(engine, text, style, scale, false),
            None => {
                self.stops_cache.reset_empty();
                (0.0, inner_h)
            }
        };
        if secure {
            self.stops_cache.remap(&self.bounds);
        }
        (text_w, line_h, font_size)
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
        let Some((text_w, sel, old_scroll)) =
            self.ensure_stops_from_lease(lease, source, style, scale)
        else {
            return;
        };
        let caret_x = self.stops_cache.stop_px_for_byte(sel.head) / scale;
        let new_scroll = keep_caret_visible(old_scroll, caret_x, text_w, inner_w);
        if old_scroll.to_bits() != new_scroll.to_bits() {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| v.set_scroll_x(new_scroll));
            });
        }
    }

    /// Refresh `self.stops_cache` from `source`'s current text via `lease`'s
    /// text engine (copying bytes into reusable `self.scratch_text` so state
    /// and engine borrows stay disjoint with `0` warm allocations; a password
    /// field copies nothing: it masks the text into its bullets and edges
    /// first, and shapes the bullets). Returns
    /// `(text_width_pt, selection, scroll_x)`.
    fn ensure_stops_from_lease(
        &mut self,
        lease: &mut Lease<'_>,
        source: Src,
        style: StyleId,
        scale: f32,
    ) -> Option<(f32, Selection, f32)>
    where
        Src: FieldSource,
    {
        let secure = self.secure;
        let (sel, old_scroll) = {
            let state = source.get(lease)?;
            let val = state.get(lease);
            let text = val.text();
            if secure {
                let_go(&mut self.scratch_text);
                mask(text, &mut self.bullets, &mut self.bounds);
            } else {
                self.scratch_text.clear();
                if self.scratch_text.capacity() < text.len() {
                    let target = text
                        .len()
                        .next_power_of_two()
                        .max(DEFAULT_FIELD_RESERVE as usize);
                    self.scratch_text.reserve(target);
                }
                self.scratch_text.push_str(text);
            }
            (val.selection(), val.scroll_x())
        };
        let drawn = if secure {
            &self.bullets
        } else {
            &self.scratch_text
        };
        let text_w = match lease.text_mut() {
            Some(engine) => {
                self.stops_cache
                    .ensure(engine, drawn, style, scale, secure)
                    .0
            }
            None => {
                self.stops_cache.reset_empty();
                0.0
            }
        };
        if secure {
            self.stops_cache.remap(&self.bounds);
        }
        Some((text_w, sel, old_scroll))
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
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        size: Size,
        insets: EdgeInsets,
        at_x: f32,
        extend: bool,
    ) where
        Src: FieldSource,
    {
        let lease = cx.lease();
        let scale = lease.scale();
        let [clip_x0, _, clip_x1, _] = inner_clip_rect(size, insets, scale);
        let inner_w = (clip_x1 - clip_x0).max(0.0);
        let Some((text_w, sel, old_scroll)) =
            self.ensure_stops_from_lease(lease, source, style, scale)
        else {
            return;
        };
        let cur_caret_x = self.stops_cache.stop_px_for_byte(sel.head) / scale;
        let eff_scroll = keep_caret_visible(old_scroll, cur_caret_x, text_w, inner_w);
        let shift = align_shift(self.align, inner_w, text_w, scale);
        let local_x = (at_x - clip_x0 - shift + eff_scroll).max(0.0);
        let byte = self.stops_cache.byte_for_stop_px(local_x * scale);
        let (anchor, head) = if extend {
            (sel.anchor, byte)
        } else {
            (byte, byte)
        };
        let new_sel = Selection { anchor, head };
        if !self.secure && new_sel != sel {
            // A caret the pointer moved closes the typing's group, as an
            // arrow key's does: the history does not see this selection.
            self.history.seal();
        }
        let new_caret_x = self.stops_cache.stop_px_for_byte(head) / scale;
        let new_scroll = keep_caret_visible(eff_scroll, new_caret_x, text_w, inner_w);
        // A password field composes (it alone takes text from the host's
        // text system), and so may one that has just shown its text: a
        // click ends the composition even on the caret's own place, where
        // it moves nothing.
        let marked = {
            let lease: &Lease<'_> = lease;
            source
                .get(lease)
                .is_some_and(|field| field.get(lease).buffer().marked().is_some())
        };
        if marked || new_sel != sel || new_scroll.to_bits() != old_scroll.to_bits() {
            let _ = source.update(lease, |field, marks| {
                field.value.edit(marks, |v| {
                    let _ = v.apply(Edit::SetSelection {
                        anchor: new_sel.anchor,
                        head: new_sel.head,
                    });
                    v.set_scroll_x(new_scroll);
                });
            });
            if self.secure {
                // The selection ends any composition: the answer says so
                // now, so a composition's continuation later in this
                // dispatch is dropped, as `apply_edit_and_scroll` does.
                let lease: &Lease<'_> = lease;
                if let Some(field) = source.get(lease) {
                    self.refresh_answer(field.get(lease));
                }
            }
        }
        if marked {
            // The composition the click ended stays in the text, as typed,
            // and the Edit menu's titles come back.
            if self.secure {
                self.typing.kept(cx);
                self.typing.compose(cx, false);
            } else {
                let untold = None::<fn(&mut Lease<'_>)>;
                self.history
                    .told(cx, false, untold, |lease| now(lease, source));
            }
        }
    }

    /// Whether an entry field's text differs from what it had when it took
    /// the focus: what Escape puts back.
    fn entry_edited(&self, cx: &mut EventCx<'_>, source: Src) -> bool
    where
        Src: FieldSource,
    {
        self.has_entry_snapshot && {
            let lease = cx.lease();
            source
                .get(lease)
                .is_some_and(|state| state.get(lease).text() != self.entry_snapshot)
        }
    }

    /// Restore the entry-mode focus-gain snapshot into `source` (reusing
    /// `self.entry_snapshot`'s capacity for non-secure fields, and dropping its
    /// buffer immediately on secure fields).
    fn restore_entry_snapshot(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
    ) where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        if !self.has_entry_snapshot {
            return;
        }
        self.has_entry_snapshot = false;
        let mut snap = std::mem::take(&mut self.entry_snapshot);
        // The user's change, one of its own (design 2.1 §3.3's table). The
        // blur that follows clears it, as a Mac text field's undo ends with
        // its editing.
        self.history.seal();
        let restore = Edit::SetText(&snap);
        let applied =
            self.apply_edit_and_scroll(cx, source, style, insets, restore, UndoKind::Typing, false);
        if self.secure {
            let_go(&mut snap);
        } else {
            snap.clear();
            self.entry_snapshot = snap;
        }
        if self.secure {
            if applied.text {
                on_change.fire(cx.lease());
            }
        } else if applied.text {
            let fire = on_change
                .is_configured()
                .then_some(|lease: &mut Lease<'_>| on_change.fire(lease));
            // No stamp: the blur that follows every restore clears the
            // group, so it must void no redo list of the app's.
            self.history
                .told(cx, false, fire, |lease| now(lease, source));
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
        entry: bool,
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
        self.focus_press = None;
        if entry && key == Key::Named(NamedKey::Escape) && modifiers.is_empty() {
            // In a sheet or alert, an Escape with nothing to put back is the
            // modal's: it asks it, as at a field not in entry mode.
            if crate::popup::in_open_modal(cx) && !self.entry_edited(cx, source) {
                return Handled::No;
            }
            if !repeat {
                self.entry_committed = false;
                self.restore_entry_snapshot(cx, source, style, insets, on_change);
                cx.lease().focus(None);
            }
            return Handled::Yes;
        }
        if let Some(edit) = resolve_command_edit(key, modifiers, command) {
            let kind = undo_kind(&edit);
            let edited = self.apply_edit_and_scroll(cx, source, style, insets, edit, kind, false);
            self.tell(cx, source, on_change, edited);
            Handled::Yes
        } else if key == Key::Named(NamedKey::Enter) && modifiers.is_empty() {
            if entry {
                // In a sheet or alert, a commit with no action of its own
                // passes the press on: the same Enter presses the default
                // button, the text in.
                let passes =
                    !repeat && !on_submit.is_configured() && crate::popup::in_open_modal(cx);
                if !repeat {
                    self.entry_committed = true;
                    self.has_entry_snapshot = false;
                    if self.secure {
                        let_go(&mut self.entry_snapshot);
                    } else {
                        self.entry_snapshot.clear();
                    }
                    if on_submit.is_configured() {
                        on_submit.fire(cx.lease());
                    }
                    cx.lease().focus(None);
                }
                if passes { Handled::No } else { Handled::Yes }
            } else if on_submit.is_configured() {
                if !repeat && self.secure {
                    self.typing.told(cx, false, |lease| on_submit.fire(lease));
                } else if !repeat {
                    // A submit the app records owns the text's history.
                    let fire = Some(|lease: &mut Lease<'_>| on_submit.fire(lease));
                    self.history
                        .told(cx, false, fire, |lease| now(lease, source));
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
            let edited = self.apply_edit_and_scroll(
                cx,
                source,
                style,
                insets,
                Edit::Insert {
                    text,
                    replace: None,
                },
                UndoKind::Typing,
                false,
            );
            self.tell(cx, source, on_change, edited);
            Handled::Yes
        } else {
            Handled::No
        }
    }

    /// Handle a menu's command while the field is enabled: Select All as
    /// its Command-A key, and Cut, Copy and Paste on the pasteboard
    /// ([`Self::handle_clipboard`]); Undo and Redo are the field's history's
    /// (a password field's [`Typing`]'s), as the field's `event` takes
    /// them. A plain field has no `TEXT_INPUT`, so Select All comes as this
    /// command; a password field has it and gets the text command instead
    /// ([`Self::handle_text`]), and one it does not handle goes on to its
    /// ancestors as this command, as its Command-A key would. `repeat`: a
    /// held chord's repeat raised it; `max_bytes`: the field's paste bound
    /// ([`TextField::max_bytes`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "the command arm passes the widget's own fields, as the key-down arm does"
    )]
    fn handle_command(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
        command: Command,
        text: &str,
        repeat: bool,
        max_bytes: usize,
    ) -> Handled
    where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        match command {
            Command::SelectAll => {
                if let Some(edit) = Edit::from_command(TextCommand::SelectAll) {
                    let edited = self.apply_edit_and_scroll(
                        cx,
                        source,
                        style,
                        insets,
                        edit,
                        UndoKind::Typing,
                        false,
                    );
                    // It ends a composition the field held as it showed its
                    // text, which the Edit menu then no longer greys for.
                    self.tell(cx, source, on_change, edited);
                }
                Handled::Yes
            }
            Command::Cut | Command::Copy | Command::Paste => {
                self.handle_clipboard(
                    cx, source, style, insets, on_change, command, text, repeat, max_bytes,
                );
                Handled::Yes
            }
            // An app's item, or a command added after this field.
            _ => Handled::No,
        }
    }

    /// Apply a text input from the host's text system, which reaches only a
    /// field that takes text ([`NodeFlags::TEXT_INPUT`]: a password field):
    /// an insert, a composition step (a dead key's accent), its end, or a
    /// command. A command this field does not know is not handled.
    fn handle_text(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
        input: &TextEvent<'_>,
    ) -> Handled
    where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        let (edit, host) = match *input {
            TextEvent::Insert { text, replace } => (Some(Edit::Insert { text, replace }), true),
            TextEvent::Mark {
                text,
                selected,
                replace,
            } => (
                Some(Edit::SetMarked {
                    text,
                    selected,
                    clauses: &[],
                    replace,
                }),
                true,
            ),
            TextEvent::Unmark => (Some(Edit::Unmark), false),
            TextEvent::Command(command) => (Edit::from_command(command), false),
        };
        let Some(edit) = edit else {
            return Handled::No;
        };
        let kind = undo_kind(&edit);
        let edited = self.apply_edit_and_scroll(cx, source, style, insets, edit, kind, host);
        self.tell(cx, source, on_change, edited);
        Handled::Yes
    }

    /// Cut, Copy and Paste, which the field answers whatever happens, so
    /// none reaches an ancestor:
    /// - Copy puts the selection on the pasteboard
    ///   (`Lease::write_clipboard`) and leaves a composition alone.
    /// - Cut commits a composition first (an input method's marked text
    ///   stays as typed, and the caret goes to its end: a clause the input
    ///   method selected in it is not cut), then copies the selection and
    ///   deletes it.
    /// - Paste commits a composition first, the same way, then puts `text`
    ///   (the pasteboard's, which the host read on the main thread) in
    ///   place of the selection, so during a composition after it; a
    ///   single-line field turns its line breaks into spaces.
    ///
    /// With nothing to paste, or a paste that would leave more than
    /// `max_bytes` in the field ([`TextField::max_bytes`]: the field's text
    /// less the selection the paste replaces, plus the text as pasted), the
    /// field beeps (`Lease::beep`) and changes nothing, the composition
    /// included: the check reads two lengths and comes before anything
    /// else, so a refused paste is never folded, copied or shaped. In a
    /// window the host commits a composition before it sends any Paste it
    /// read, so a refused paste there still ends the composition: the
    /// field leaves alone only what reached it. That commit keeps the input
    /// method's selection, as its prediction does (kui-types
    /// `ImeEdit::Unmark`), so in a window a clause the input method had
    /// selected is still what a Paste replaces and a Cut cuts: the field's
    /// own commit, in the list above, applies only to a composition that
    /// reaches it marked. With nothing to copy (an empty selection, or a
    /// password's, which shows none) it beeps and keeps the text. None of
    /// the three beeps sounds for a held chord's `repeat`: the press beeped.
    /// The selection is copied into the field's reused buffer first, so the
    /// copy allocates only the text it hands the host.
    #[expect(
        clippy::too_many_arguments,
        reason = "the command arm passes the widget's own fields, as the key-down arm does"
    )]
    fn handle_clipboard(
        &mut self,
        cx: &mut EventCx<'_>,
        source: Src,
        style: StyleId,
        insets: EdgeInsets,
        on_change: OnChg,
        command: Command,
        text: &str,
        repeat: bool,
        max_bytes: usize,
    ) where
        Src: FieldSource,
        OnChg: FieldAction,
    {
        if command == Command::Paste {
            let refused = text.is_empty() || {
                let lease = cx.lease();
                source.get(lease).is_some_and(|state| {
                    let value = state.get(lease);
                    // During a composition the paste lands after it (below)
                    // and replaces nothing.
                    let replaced = if value.buffer().marked().is_some() {
                        0
                    } else {
                        value.selection().range().len()
                    };
                    // Summed, never `max - (len - sel)`: a field over its
                    // bound (the program's own text) cannot underflow it.
                    (value.text().len() - replaced).saturating_add(text.len()) > max_bytes
                })
            };
            if refused {
                if !repeat {
                    cx.lease().beep();
                }
                return;
            }
        }
        let mut edited = Edited::default();
        if command != Command::Copy {
            // A composition commits as typed, with the caret at its end:
            // the input method's selection inside it (a clause it was
            // converting) goes, so the paste lands, and the cut looks,
            // after it. `Edit::SetSelection` unmarks first.
            let end = {
                let lease = cx.lease();
                source
                    .get(lease)
                    .and_then(|state| state.get(lease).buffer().marked())
                    .map(|marked| marked.end)
            };
            let commit = end.map_or(Edit::Unmark, |end| Edit::SetSelection {
                anchor: end,
                head: end,
            });
            edited = self.apply_edit_and_scroll(
                cx,
                source,
                style,
                insets,
                commit,
                UndoKind::Typing,
                false,
            );
        }
        if command == Command::Paste {
            let paste = Edit::Insert {
                text,
                replace: None,
            };
            let pasted = self.apply_edit_and_scroll(
                cx,
                source,
                style,
                insets,
                paste,
                UndoKind::Paste,
                false,
            );
            edited = edited.then(pasted);
        } else {
            self.scratch_text.clear();
            {
                let lease = cx.lease();
                // By the field's own rule too: a value written into its cell
                // is not marked secure until Place has laid the field out.
                if !self.secure
                    && let Some(state) = source.get(lease)
                {
                    self.scratch_text.push_str(state.get(lease).selected_text());
                }
            }
            if self.scratch_text.is_empty() {
                if !repeat {
                    cx.lease().beep();
                }
            } else {
                cx.lease().write_clipboard(&self.scratch_text);
                if command == Command::Cut {
                    let delete = Edit::Delete {
                        dir: EditDirection::Backward,
                        unit: EditUnit::Grapheme,
                    };
                    let cut = self.apply_edit_and_scroll(
                        cx,
                        source,
                        style,
                        insets,
                        delete,
                        UndoKind::Cut,
                        false,
                    );
                    edited = edited.then(cut);
                }
            }
        }
        self.tell(cx, source, on_change, edited);
    }
}

/// Read the active feel's `Part::SUNKEN` insets untracked for event hit-testing.
fn bay_insets(lease: &Lease<'_>, look: crate::Look) -> EdgeInsets {
    look.feel_untracked(lease)
        .map_or(EdgeInsets::ZERO, |feel| feel.layout(Part::SUNKEN).insets)
}

/// Inner content clip rect `[x0, y0, x1, y1]` in node-local logical points,
/// snapped to whole device pixels so clip edges match painted geometry at `1x`
/// and `2x`.
fn inner_clip_rect(size: Size, insets: EdgeInsets, scale: f32) -> [f32; 4] {
    let left = snap(insets.left.max(0.0), scale);
    let top = snap(insets.top.max(0.0), scale);
    let right = snap((size.width - insets.right.max(0.0)).max(left), scale);
    let bottom = snap((size.height - insets.bottom.max(0.0)).max(top), scale);
    [left, top, right, bottom]
}

/// The text's line in the inner box `top`..`bottom`: its middle, and the
/// top and bottom of the band a caret and a selection fill, on device
/// pixels at `scale`. A line taller than the box (or none, `line_h` 0)
/// fills the box.
fn text_band(top: f32, bottom: f32, line_h: f32, scale: f32) -> (f32, f32, f32) {
    let inner_h = (bottom - top).max(0.0);
    let center_y = top + 0.5 * inner_h;
    let band_h = if line_h > 0.0 {
        line_h.min(inner_h)
    } else {
        inner_h
    };
    let band_top = snap(center_y - 0.5 * band_h, scale).max(top);
    let band_bottom = snap(band_top + band_h, scale).min(bottom);
    (center_y, band_top, band_bottom)
}

/// How far right of its inner box's left edge a field draws a text `text_w`
/// points wide that `align` places in a box `inner_w` wide
/// ([`TextField::align`]): whole device pixels at `scale`, rounded as
/// `PaintCx::text_str` rounds a text anchored at `align`'s point of the box,
/// so the field's text lands where a label's would. `0` for a text as wide
/// as the box or wider, which scrolls instead, and for [`Align::Min`].
fn align_shift(align: Align, inner_w: f32, text_w: f32, scale: f32) -> f32 {
    let room = inner_w - text_w;
    if align == Align::Min || room.is_nan() || room <= 0.0 || scale.is_nan() || scale <= 0.0 {
        return 0.0;
    }
    (align.to_factor() * room * scale + 0.5).floor().max(0.0) / scale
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

impl<Src: FieldSource, OnChg: FieldAction, OnSub: FieldAction, OnBlur: FieldAction> Body
    for TextFieldBody<Src, OnChg, OnSub, OnBlur>
{
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let field = rd.widget::<TextField<Src, OnChg, OnSub, OnBlur>>();
        assert!(
            cx.text_style(field.style)
                .is_none_or(|s| s.shape.max_lines == 1),
            "TextField takes a text style of one line \
             (`TextStyle::default().single_line()`)"
        );
        // A bare field has its own insets and no minimum, and reads no part.
        let (insets, min) = match field.bare {
            Some(insets) => (insets, Size::ZERO),
            None => {
                let layout = field.look.layout(rd, Part::SUNKEN);
                let min_h = layout.min.height.max(MIN_FIELD_HEIGHT);
                (layout.insets, Size::new(layout.min.width, min_h))
            }
        };
        // Size boundary: measure only the style's empty single-line box —
        // never read `FieldState::value` so typing/editing cannot resize the
        // field or trigger parent relayout.
        let line = cx.text("", field.style);
        let preferred_w = field
            .width
            .unwrap_or(DEFAULT_FIELD_WIDTH)
            .max(min.width)
            .max(insets.left + insets.right);
        let preferred_h = (line.size.height + insets.top + insets.bottom).max(min.height);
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
        let field = rd.widget::<TextField<Src, OnChg, OnSub, OnBlur>>();
        #[cfg(debug_assertions)]
        {
            let key = std::ptr::from_ref(field.source.read(rd)) as usize;
            if self
                .mount_guard
                .as_ref()
                .is_none_or(|guard| guard.key != key)
            {
                // Release any previous FieldState before claiming the new one (rebind).
                self.mount_guard = None;
                let live = Arc::new(AtomicBool::new(true));
                field.source.claim_mount(cx, Arc::clone(&live));
                self.mount_guard = Some(MountGuard { key, live });
            }
        }
        // Another state is a rebind: the history held the other text's.
        // The other state's placement still names this node, but a write
        // to it voids only a report for its value (`FieldState::wrote`),
        // and this field reports for the value it shows: nothing is
        // written through the source it left, which an index lens may no
        // longer reach.
        let rebound = self.bound.is_some_and(|bound| bound != field.source);
        let mut report = None;
        if rebound {
            self.history.rebound();
            self.typing.rebound();
            report = Some(TextUndo::default());
            // An entry field's copy of its text at focus is the other
            // state's too: Escape or a blur must not write it over this
            // one's.
            self.has_entry_snapshot = false;
            let_go(&mut self.entry_snapshot);
        }
        // A field that turns into a password field drops its history here,
        // as it is laid out, not at its next event: a show-password button
        // leaves it focused and sends it none, and the history's storage
        // holds what was typed. Its event keeps the rule for a field Place
        // has not seen since.
        if field.secure && !self.secure {
            report = self.hide().or(report);
        }
        self.bound = Some(field.source);
        field
            .source
            .set_placement(cx, cx.size(), cx.scale(), field.secure, report);
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        let field = rd.widget::<TextField<Src, OnChg, OnSub, OnBlur>>();
        let look = field.look;
        let value = field.source.read(rd).read(rd);
        self.follow_value(cx, rd.node(), field.source, field.secure, value);

        if !field.enabled && !cx.is_recheck() {
            self.dragging = false;
            self.taken = false;
        }

        let size = cx.size();
        let scale = cx.scale();
        let focused = self.focused && field.enabled;
        let insets = self.paint_bay(field, rd, cx, focused);
        let [left, top, right, bottom] = inner_clip_rect(size, insets, scale);
        let inner_w = (right - left).max(0.0);
        let inner_h = (bottom - top).max(0.0);
        let secure = field.secure;
        if secure {
            // Here too, for a field with no area, where `paint_stops` does not run.
            let_go(&mut self.scratch_text);
            self.refresh_answer(value);
        }
        if inner_w <= 0.0 || inner_h <= 0.0 {
            if !cx.is_recheck() {
                field.source.set_shown_scroll(cx, 0.0);
            }
            return;
        }

        let text = value.text();
        let selection = value.selection();
        let (text_w, line_h, font_size) =
            self.paint_stops(cx.text_mut(), text, field.style, scale, secure, inner_h);

        let caret_dev = self.stops_cache.stop_px_for_byte(selection.head);
        let caret_pt = caret_dev / scale;
        let eff_scroll_x = keep_caret_visible(value.scroll_x(), caret_pt, text_w, inner_w);
        if !cx.is_recheck() {
            field.source.set_shown_scroll(cx, eff_scroll_x);
        }

        // A text narrower than the box sits where `align` puts it (it does
        // not scroll then: `eff_scroll_x` is 0).
        let shift = align_shift(field.align, inner_w, text_w, scale);
        let (center_y, band_top, band_bottom) = text_band(top, bottom, line_h, scale);

        let sel_rect = if focused && !selection.is_caret() && !text.is_empty() {
            let range = selection.range();
            let sx0 = self.stops_cache.stop_px_for_byte(range.start) / scale;
            let sx1 = self.stops_cache.stop_px_for_byte(range.end) / scale;
            let (lo, hi) = if sx0 <= sx1 { (sx0, sx1) } else { (sx1, sx0) };
            let x0 = left + shift;
            (hi > lo).then_some([x0 + lo, band_top, x0 + hi, band_bottom])
        } else {
            None
        };

        let caret_w_px = (CARET_WIDTH_PT * scale).round().max(1.0);
        let scroll_px = (eff_scroll_x * scale).round();
        let inner_w_px = (inner_w * scale).round();
        let max_caret_px = (scroll_px + inner_w_px - caret_w_px).max(scroll_px);
        let caret_left_px = (caret_dev + shift * scale)
            .round()
            .clamp(scroll_px, max_caret_px);
        let caret_rect = focused.then(|| {
            [
                left + caret_left_px / scale,
                band_top,
                left + (caret_left_px + caret_w_px) / scale,
                band_bottom,
            ]
        });

        if secure && let Some(answer) = self.answer.as_deref_mut() {
            // The caret as painted, moved from the scrolled inner row into
            // the field's own coordinates.
            let geometry = AnswerGeometry {
                inner: [left, top, right, bottom],
                band: [band_top, band_bottom],
                shift,
                scroll: eff_scroll_x,
                scale,
                caret: [
                    left + caret_left_px / scale - eff_scroll_x,
                    caret_w_px / scale,
                ],
                font_size,
            };
            answer_geometry(answer, value, &self.stops_cache, geometry);
        }

        let Some(inner_row) = cx.row(0) else {
            return;
        };
        // A password field draws its bullets, never its text.
        let drawn: &str = if secure { &self.bullets } else { text };
        cx.group(inner_row, |cx| {
            if let Some(rect) = sel_rect {
                cx.fill_rect(rect, look.paint(Token::AccentSoft));
            }
            if !drawn.is_empty() {
                let ink = if field.enabled {
                    Token::TextStrong
                } else {
                    Token::MutedDim
                };
                // Whole, whatever the style cuts at a width: the row clips
                // it, and the caret's stops are the whole line's.
                cx.text_str_unbounded(
                    [left + shift, center_y],
                    drawn,
                    field.style,
                    Align2::LEFT_CENTER,
                    look.paint(ink),
                );
            } else if let Some(ref placeholder) = field.placeholder
                && !placeholder.is_empty()
            {
                // Anchored by the alignment and cut as the style says, as a
                // label is: it has no stops and does not scroll. Cut at the
                // row that clips it, not at the parent's width, so the
                // ellipsis shows.
                let x = left + field.align.to_factor() * inner_w;
                cx.text_str_within(
                    [x, center_y],
                    placeholder.as_str(),
                    field.style,
                    inner_w_px / scale,
                    Align2::new(field.align, Align::Center),
                    look.paint(Token::MutedDim),
                );
            }
            if let Some(rect) = caret_rect {
                cx.fill_rect(rect, look.paint(Token::Accent));
            }
        });
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {
        let field = rd.widget::<TextField<Src, OnChg, OnSub, OnBlur>>();
        let state = field.source.read(rd);
        let placement = *rd.local(&state.placement);
        let shown_scroll = *rd.local(&state.shown_scroll_x);
        let insets = field
            .bare
            .unwrap_or_else(|| field.look.layout(rd, Part::SUNKEN).insets);
        let Some(inner_row) = cx.row(0) else {
            return;
        };
        let parent = cx.origin_row().and_then(|p| RowIndex::new(p.index()).ok());
        let mut row = RowLocal::new(parent, RowKind::Scroll).with_translation(-shown_scroll, 0.0);
        row.params = inner_clip_rect(placement.size, insets, placement.scale);
        cx.delta().write_row(inner_row, row);
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one match arm per event kind, each a short dispatch to a helper"
    )]
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        let Some(field) = cx.widget::<TextField<Src, OnChg, OnSub, OnBlur>>() else {
            return Handled::No;
        };
        let (source, style, enabled, entry, on_change, on_submit, look, max_bytes) = (
            field.source,
            field.style,
            field.enabled,
            field.entry,
            field.on_change,
            field.on_submit,
            field.look,
            field.max_bytes,
        );
        let (bare, on_blur, secure) = (field.bare, field.on_blur, field.secure);
        self.align = field.align;
        if secure != self.secure {
            // A field that turns into a password field keeps no history.
            // Place, which reads the props, drops it first in the frame
            // that brings them (`Self::hide`), so this arm is a backstop
            // for an event that reads props Place has not laid out. Either
            // way the typing the field held stays its to keep Undo for
            // (D21), carried by the other rule.
            if secure {
                if let Some(report) = self.hide() {
                    cx.set_text_undo(report);
                }
            } else {
                let stamp = self.typing.take();
                if self.focused
                    && let Some(now) = now(cx.lease(), source)
                {
                    self.history.carry(cx, stamp, now);
                }
            }
            self.secure = secure;
        }
        let size = cx.size();
        let insets = bare.unwrap_or_else(|| bay_insets(cx.lease(), look));

        let before_state = self.visual_state(enabled);
        let before_focused = self.focused && enabled;
        if !enabled {
            self.dragging = false;
            self.first_click_hold = false;
            self.focus_press = None;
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
            Event::FocusGained { by, .. } => {
                debug_assert!(self.typing.is_empty(), "the blur settled it");
                debug_assert!(self.history.is_empty(), "the blur cleared it");
                if !self.secure
                    && let Some(now) = now(cx.lease(), source)
                {
                    self.history.focused(now);
                }
                self.focused = true;
                self.entry_committed = false;
                if enabled && entry {
                    self.entry_snapshot.clear();
                    {
                        let lease = cx.lease();
                        if let Some(state) = source.get(lease) {
                            self.entry_snapshot.push_str(state.get(lease).text());
                        }
                    }
                    self.has_entry_snapshot = true;
                    let _ = self.apply_edit_and_scroll(
                        cx,
                        source,
                        style,
                        insets,
                        Edit::SelectAll,
                        UndoKind::Typing,
                        false,
                    );
                    self.focus_press = (by == FocusCause::Pointer).then(|| cx.stamp().os);
                } else {
                    self.has_entry_snapshot = false;
                    self.focus_press = None;
                }
                Handled::No
            }
            Event::FocusLost => {
                self.focused = false;
                self.dragging = false;
                self.first_click_hold = false;
                self.focus_press = None;
                if entry && self.has_entry_snapshot && !self.entry_committed {
                    self.restore_entry_snapshot(cx, source, style, insets, on_change);
                } else {
                    self.has_entry_snapshot = false;
                    if self.secure {
                        let_go(&mut self.entry_snapshot);
                    } else {
                        self.entry_snapshot.clear();
                    }
                }
                self.entry_committed = false;
                // A composition the field leaves is no longer its to grey
                // the menu for.
                self.typing.compose(cx, false);
                self.typing.settled(cx);
                self.history.blurred(cx);
                // Last, so the app reads the text the field keeps.
                on_blur.fire(cx.lease());
                Handled::No
            }
            Event::Cancel => {
                self.dragging = false;
                self.taken = false;
                self.first_click_hold = false;
                self.focus_press = None;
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
                    self.first_click_hold = false;
                } else if self.focus_press.take() == Some(cx.stamp().os) {
                    cx.capture();
                    self.dragging = false;
                    self.first_click_hold = true;
                } else {
                    cx.capture();
                    self.dragging = true;
                    self.first_click_hold = false;
                    self.pointer_select(
                        cx,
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
                    self.pointer_select(cx, source, style, size, insets, at.x, true);
                    Handled::Yes
                } else {
                    Handled::No
                }
            }
            Event::Up { button, at, .. } => {
                self.over = inside(at, size);
                if button == PointerButton::Primary
                    && (self.dragging || self.taken || self.first_click_hold)
                {
                    self.dragging = false;
                    self.taken = false;
                    self.first_click_hold = false;
                    self.focus_press = None;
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
                cx, source, style, insets, entry, on_change, on_submit, key, repeat, modifiers,
                text, command,
            ),
            // A field disabled while it has the focus keeps it, and what was
            // typed: the Edit menu still names the typing.
            Event::Command {
                command: command @ (Command::Undo | Command::Redo),
                repeat,
                ..
            } => {
                if self.secure {
                    let lease = cx.lease();
                    let composing = source
                        .get(lease)
                        .is_some_and(|state| state.get(lease).buffer().marked().is_some());
                    // A program's write may have ended a composition.
                    self.typing.compose(cx, composing);
                    self.typing.command(cx, command, repeat, composing)
                } else {
                    self.undo_command(
                        cx, source, style, insets, on_change, command, repeat, enabled,
                    )
                }
            }
            Event::Command {
                command,
                text,
                repeat,
            } if enabled => self.handle_command(
                cx, source, style, insets, on_change, command, text, repeat, max_bytes,
            ),
            Event::Text(input) if enabled => {
                self.focus_press = None;
                self.handle_text(cx, source, style, insets, on_change, input)
            }
            _ => Handled::No,
        };

        let after_state = self.visual_state(enabled);
        let after_focused = self.focused && enabled;
        // A bare field draws no bay, so a hover changes none of its pixels.
        if (bare.is_none() && after_state != before_state) || after_focused != before_focused {
            let node = cx.node();
            cx.lease().dirty(node, PAINT_LANE);
        }
        handled
    }

    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        let field = cx.widget::<TextField<Src, OnChg, OnSub, OnBlur>>()?;
        field.enabled.then_some(CursorIcon::Text)
    }

    /// A password field's answer: secure, with a bullet for each UTF-16
    /// unit of its window and the bullets' edges for its boundaries, so the
    /// host takes its keys as a password's ([`kui_types::ImeMode::Password`])
    /// and its text never leaves the field (the core hides any secure
    /// answer again, [`ImeSnapshotLocal::hide`]). It answers whenever it is
    /// asked, painted or not: a secure field that answered nothing would
    /// turn the host's secure input off. A plain field takes no text
    /// ([`NodeFlags::TEXT_INPUT`] is a password field's), so it answers
    /// nothing.
    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        let field = cx.widget::<TextField<Src, OnChg, OnSub, OnBlur>>()?;
        if !field.secure {
            return None;
        }
        let mut answer = self.answer.as_deref().copied().unwrap_or_else(empty_answer);
        answer.secure = true;
        Some(answer)
    }
}

#[cfg(test)]
mod tests {
    use kui_text::TextOverflow;

    use super::*;

    /// The shift lands on whole device pixels, rounded half up as an
    /// aligned label is; it is 0 at the start, for a text as wide as the
    /// box or wider, and for a box or a scale that is not a number.
    #[test]
    fn align_shift_rounds_to_whole_device_pixels() {
        // Room 59.75 points: 119.5 pixels at 2x.
        assert_eq!(align_shift(Align::Max, 100.0, 40.25, 2.0), 60.0);
        assert_eq!(align_shift(Align::Center, 100.0, 40.25, 2.0), 30.0);
        assert_eq!(align_shift(Align::Center, 100.0, 40.25, 1.0), 30.0);
        assert_eq!(align_shift(Align::Max, 100.0, 40.25, 1.0), 60.0);
        assert_eq!(align_shift(Align::Max, 100.0, 99.6, 1.0), 0.0);
        assert_eq!(align_shift(Align::Max, 100.0, 99.4, 1.0), 1.0);
        assert_eq!(align_shift(Align::Min, 100.0, 40.25, 2.0), 0.0);
        for (inner_w, text_w, scale) in [
            (100.0, 100.0, 2.0),
            (100.0, 140.0, 2.0),
            (f32::NAN, 40.0, 2.0),
            (100.0, f32::NAN, 2.0),
            (100.0, 40.0, 0.0),
            (100.0, 40.0, f32::NAN),
        ] {
            for align in [Align::Center, Align::Max] {
                let shift = align_shift(align, inner_w, text_w, scale);
                assert_eq!(shift, 0.0, "{align:?} {inner_w} {text_w} {scale}");
            }
        }
    }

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
    fn caret_stop_cache_maps_ascii_and_utf8_in_log_time() {
        let mut cache = CaretStopCache::new();
        // Pure ASCII: "abc" -> bytes [0, 1, 2, 3]
        cache.stops = vec![0.0, 10.0, 22.0, 34.0];
        cache.bytes = vec![0, 1, 2, 3];
        cache.monotone = true;
        assert_eq!(cache.stop_px_for_byte(0), 0.0);
        assert_eq!(cache.stop_px_for_byte(2), 22.0);
        assert_eq!(cache.stop_px_for_byte(3), 34.0);
        assert_eq!(cache.byte_for_stop_px(17.0), 2);
        assert_eq!(cache.byte_for_stop_px(15.0), 1);

        // Multi-byte Latin + combining mark: "café e\u{301}x"
        // bytes: c(0) a(1) f(2) é(3..5) ' '(5) e\u{301}(6..9) x(9..10)
        cache.stops = vec![0.0, 8.0, 16.0, 22.0, 30.0, 35.0, 44.0, 52.0];
        cache.bytes = vec![0, 1, 2, 3, 5, 6, 9, 10];
        assert_eq!(cache.stop_px_for_byte(3), 22.0);
        assert_eq!(cache.stop_px_for_byte(5), 30.0);
        assert_eq!(cache.stop_px_for_byte(6), 35.0);
        assert_eq!(cache.stop_px_for_byte(9), 44.0);
        assert_eq!(cache.stop_px_for_byte(10), 52.0);
        // Byte inside a multi-byte grapheme floors to the grapheme's start.
        assert_eq!(cache.stop_px_for_byte(4), 22.0);
        assert_eq!(cache.stop_px_for_byte(7), 35.0);
        // Pixel hits map back to exact UTF-8 byte offsets.
        assert_eq!(cache.byte_for_stop_px(29.0), 5);
        assert_eq!(cache.byte_for_stop_px(43.5), 9);
        assert_eq!(cache.byte_for_stop_px(99.0), 10);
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

    #[test]
    fn caret_stop_cache_reuses_cached_shape_and_recomputes_on_text_or_scale_change() {
        let library = kui_text::testing::plex_sans();
        let mut declared = kui_text::DeclaredStyles::new();
        let style = declared.declare(
            &kui_text::TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let mut cache = CaretStopCache::new();

        let text = "café über ß e\u{301}x";
        let (w1, h1) = cache.ensure(&mut engine, text, style, 2.0, false);
        assert!(w1 > 0.0 && h1 > 0.0);
        assert_eq!(
            cache.recomputes, 1,
            "initial non-empty ensure computes stops once"
        );

        // Repeated ensures on the exact same text and scale hit Arc::ptr_eq.
        let (w2, h2) = cache.ensure(&mut engine, text, style, 2.0, false);
        assert_eq!((w2, h2), (w1, h1));
        assert_eq!(
            cache.recomputes, 1,
            "unchanged text and scale must reuse cached stops without recomputing"
        );

        // Editing text invalidates cache once, then subsequent ensures reuse it.
        let edited = "café über ß e\u{301}x!";
        let (w3, _) = cache.ensure(&mut engine, edited, style, 2.0, false);
        assert!(w3 > w1);
        assert_eq!(cache.recomputes, 2, "edited text recomputes stops once");
        let _ = cache.ensure(&mut engine, edited, style, 2.0, false);
        assert_eq!(
            cache.recomputes, 2,
            "subsequent ensure on edited text reuses cached stops"
        );

        // Scale change invalidates cache once.
        let _ = cache.ensure(&mut engine, edited, style, 1.0, false);
        assert_eq!(cache.recomputes, 3, "scale change recomputes stops once");
        let _ = cache.ensure(&mut engine, edited, style, 1.0, false);
        assert_eq!(cache.recomputes, 3);

        // Clearing to empty resets stops without counting as a shaped pass.
        let (w_empty, _) = cache.ensure(&mut engine, "", style, 1.0, false);
        assert_eq!(w_empty, 0.0);
        assert_eq!(cache.recomputes, 3);
        assert_eq!(cache.stops, vec![0.0]);
        assert_eq!(cache.bytes, vec![0]);
    }

    /// One bullet per grapheme, and the text's byte offset at each bullet
    /// edge: a letter and its combining accent, a flag (two regional
    /// indicators) and an emoji joined by zero-width joiners are one bullet
    /// each. A shorter text reuses both buffers without growing them.
    #[test]
    fn mask_puts_a_bullet_per_grapheme_and_keeps_the_texts_edges() {
        let (mut bullets, mut bounds) = (String::new(), Vec::new());
        mask("a\u{e9}\u{1f600}b", &mut bullets, &mut bounds);
        assert_eq!(bullets, "\u{2022}\u{2022}\u{2022}\u{2022}");
        assert_eq!(bounds, [0, 1, 3, 7, 8]);
        let caps = (bullets.capacity(), bounds.capacity());
        assert!(caps.0 >= MASK_RESERVE * 3 && caps.1 > MASK_RESERVE);

        mask("e\u{301}x", &mut bullets, &mut bounds);
        assert_eq!(bullets, "\u{2022}\u{2022}", "e and its accent, then x");
        assert_eq!(bounds, [0, 3, 4]);
        mask("\u{1f1fa}\u{1f1f8}!", &mut bullets, &mut bounds);
        assert_eq!(bullets, "\u{2022}\u{2022}", "a flag, then !");
        assert_eq!(bounds, [0, 8, 9]);
        mask(
            "\u{1f469}\u{200d}\u{1f469}\u{200d}\u{1f467}",
            &mut bullets,
            &mut bounds,
        );
        assert_eq!(bullets, "\u{2022}", "a family, one emoji sequence");
        assert_eq!(bounds, [0, 18]);
        mask("", &mut bullets, &mut bounds);
        assert_eq!((bullets.as_str(), bounds.as_slice()), ("", &[0][..]));
        assert_eq!((bullets.capacity(), bounds.capacity()), caps);
    }

    /// A password's stops are its bullets' with the text's byte offsets: a
    /// caret at a byte sits on its bullet's edge and a hit on an edge gives
    /// the text's byte. A text of as many graphemes reuses the shape and only
    /// remaps; a plain ensure of the same bullets never reuses the remapped
    /// offsets (positive control: it reads the bullets' own).
    #[test]
    fn masked_stops_carry_the_texts_bytes_and_a_plain_ensure_never_reuses_them() {
        let library = kui_text::testing::plex_sans();
        let mut declared = kui_text::DeclaredStyles::new();
        let style = declared.declare(
            &kui_text::TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let mut cache = CaretStopCache::new();
        let (mut bullets, mut bounds) = (String::new(), Vec::new());

        mask("a\u{e9}\u{1f600}b", &mut bullets, &mut bounds);
        let _ = cache.ensure(&mut engine, &bullets, style, 2.0, true);
        cache.remap(&bounds);
        assert_eq!(cache.recomputes, 1);
        assert_eq!(cache.bytes, [0, 1, 3, 7, 8]);
        assert_eq!(cache.stops.len(), 5);
        assert!(
            cache.stops.windows(2).all(|w| w[0] < w[1]),
            "{:?}",
            cache.stops
        );
        let stops = cache.stops.clone();
        for (k, &byte) in bounds.iter().enumerate() {
            assert_eq!(cache.stop_px_for_byte(byte as usize), stops[k], "edge {k}");
            assert_eq!(cache.byte_for_stop_px(stops[k]), byte as usize, "edge {k}");
        }

        // As many graphemes, other widths: the bullets' shape is reused.
        mask("abcd", &mut bullets, &mut bounds);
        let _ = cache.ensure(&mut engine, &bullets, style, 2.0, true);
        cache.remap(&bounds);
        assert_eq!(cache.recomputes, 1, "same bullets: no stop pass");
        assert_eq!(cache.bytes, [0, 1, 2, 3, 4]);
        assert_eq!(cache.stops, stops);

        // A plain field drawing the same four bullets reads their offsets.
        let _ = cache.ensure(&mut engine, &bullets, style, 2.0, false);
        assert_eq!(cache.recomputes, 2);
        assert_eq!(cache.bytes, [0, 3, 6, 9, 12]);
        // And back: masked again recomputes, then remaps.
        let _ = cache.ensure(&mut engine, &bullets, style, 2.0, true);
        cache.remap(&bounds);
        assert_eq!(cache.recomputes, 3);
        assert_eq!(cache.bytes, [0, 1, 2, 3, 4]);
    }

    /// A password's caret never lands inside a grapheme: a click inside a
    /// bullet gives one of its grapheme's two edges in the text, and a byte
    /// inside a grapheme (the accent after its letter, a flag's second
    /// indicator) draws at its grapheme's start edge.
    #[test]
    fn a_password_caret_never_lands_inside_a_grapheme() {
        let library = kui_text::testing::plex_sans();
        let mut declared = kui_text::DeclaredStyles::new();
        let style = declared.declare(
            &kui_text::TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let (mut engine, _) = TextEngine::prepared(&library, &declared);
        let mut cache = CaretStopCache::new();
        let (mut bullets, mut bounds) = (String::new(), Vec::new());
        let text = "e\u{301}\u{1f1fa}\u{1f1f8}x";

        mask(text, &mut bullets, &mut bounds);
        let _ = cache.ensure(&mut engine, &bullets, style, 2.0, true);
        cache.remap(&bounds);
        let edges: [u32; 4] = [0, 3, 11, 12];
        assert_eq!(cache.bytes, edges);
        assert_eq!(cache.stops.len(), 4, "three bullets' edges");
        // A click a quarter into a bullet lands on its grapheme's start, and
        // a quarter short of its end on the next one's: never inside it.
        for (i, pair) in cache.stops.windows(2).enumerate() {
            let quarter = (pair[1] - pair[0]) / 4.0;
            assert!(quarter > 0.0, "bullet {i} has a width");
            let start = cache.byte_for_stop_px(pair[0] + quarter);
            assert_eq!(to_u32(start), edges[i], "a quarter into bullet {i}");
            let end = cache.byte_for_stop_px(pair[1] - quarter);
            assert_eq!(
                to_u32(end),
                edges[i + 1],
                "a quarter short of bullet {i}'s end"
            );
        }
        assert_eq!(cache.stop_px_for_byte(1), cache.stops[0], "the accent");
        assert_eq!(
            cache.stop_px_for_byte(7),
            cache.stops[1],
            "the flag's second half"
        );
    }

    /// A password field's paint lets go of the copy of its text that a
    /// plain field's event left in the scratch (a "hide password" toggle),
    /// and draws bullets; a plain paint keeps the scratch (positive
    /// control).
    ///
    /// `one_word` turns a word move or delete into a line one and leaves a
    /// grapheme one alone.
    #[test]
    fn a_password_field_keeps_no_copy_of_its_text_and_moves_by_one_word() {
        use kui_core::input::EditDirection;

        let mut declared = kui_text::DeclaredStyles::new();
        let style = declared.declare(
            &kui_text::TextStyle::default()
                .font_size(14.0)
                .max_lines(1)
                .overflow(TextOverflow::Visible),
        );
        let mut body = <TextField<StateId<FieldState>> as Widget>::make();
        body.scratch_text.push_str("hunter2");
        let _ = body.paint_stops(None, "hunter2", style, 2.0, false, 10.0);
        assert_eq!(body.scratch_text, "hunter2", "positive control");
        let _ = body.paint_stops(None, "hunter2", style, 2.0, true, 10.0);
        assert_eq!(body.scratch_text.capacity(), 0);
        assert_eq!(body.bullets, "\u{2022}".repeat(7));

        let dir = EditDirection::Left;
        let word = Edit::Move {
            dir,
            unit: EditUnit::Word,
            extend: true,
        };
        let line = Edit::Move {
            dir,
            unit: EditUnit::Line,
            extend: true,
        };
        assert_eq!(one_word(word), line);
        let delete = |unit| Edit::Delete { dir, unit };
        assert_eq!(one_word(delete(EditUnit::Word)), delete(EditUnit::Line));
        let grapheme = delete(EditUnit::Grapheme);
        assert_eq!(one_word(grapheme), grapheme, "a grapheme stays one");
    }

    /// A secure value hands out no selected text and hides its text from
    /// `Debug`; the plain value does both (positive control). Its text is
    /// the real one either way, and each edit that changed the text counts.
    #[test]
    fn a_secure_value_refuses_its_selection_and_hides_from_debug() {
        let mut value = FieldValue::with_text("hunter2");
        let _ = value.apply(Edit::SelectAll);
        assert_eq!(value.selected_text(), "hunter2");
        assert!(format!("{value:?}").contains("hunter2"));

        value.secure = true;
        assert!(value.is_secure());
        assert_eq!(value.selected_text(), "");
        assert_eq!(value.text(), "hunter2");
        assert_eq!(value.selection().range(), 0..7);
        let shown = format!("{value:?}");
        assert!(
            !shown.contains("hunter2") && shown.contains("<hidden>"),
            "{shown}"
        );

        let before = value.edits;
        let _ = value.apply(Edit::Move {
            dir: kui_core::input::EditDirection::Right,
            unit: kui_core::input::EditUnit::Grapheme,
            extend: false,
        });
        assert_eq!(value.edits, before, "a move changes no text");
        let _ = value.set_text("hunter3");
        assert_eq!(value.edits, before.wrapping_add(1));
    }
}
