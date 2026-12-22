//! The phase contexts: a reader's [`Rd`] and each lane's writer.

use std::any::{Any, TypeId};
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::marker::PhantomData;
use std::time::{Duration, Instant};

use kui_records::{
    AA_PAD_PX, EmitterRec, FrameDelta, GivenBounds, GlyphRec, GradientAngle, LineRec, Paint,
    PropId, QuadRadii, QuadRec, RowIndex, Run, SNAP_PAD_PX, SeriesDrawRec, SlotRef, flags,
};
use kui_text::{GlyphPlace, StyleId, TextDecoration, TextOverflow};
use kui_types::{Align, Align2, CheckedBar};

use super::edges::Fwd;
use super::lane::{self, Lane};
use super::measure::{self, Charge, Entry, Nest};
use super::memo::{Env, Memo, Memos};
use super::state::{Lens, LensAt, State, States};
use super::text::{self, TextSize, WindowText};
use super::{Body, MEASURE, PAINT, PROPS, StateId, Tree};
use crate::anim::{AnimState, AnimTable, MotionMode};
use crate::band::{BandPlay, BandStats};
use crate::cells::{Latest, Local, Rows, Shared, Words};
use crate::layout::{BoxProps, Constraints, ParentData, ShrinkItem, Size, snap, text_px};
use crate::node::{
    LaneBits, MountSpec, NodeError, NodeFlags, NodeId, NodeRef, NodeRows, NodeTable, RecordReserve,
    Unmounted,
};
use crate::numeric::{MAX_NUM_BYTES, Num};
use crate::paint::slots::LocalSlots;
use crate::paint::{Border, Scratch, Shadow, Stroke};
use crate::range::{
    Area, Misuse, Owner, Plot, PlotMap, Points, RangeStats, RangeTable, column_reach,
};
use crate::slots::At;
use crate::time::FrameInstant;
use crate::visits::Visits;

use super::commands::CommandBits;

mod icon;

/// The sources written since the last propagation, on the UI thread: a
/// local's edit pushes its id here ([`Local::edit`]).
///
/// It also carries the window's menu words, so an ingest's apply can enable
/// and check the app's items ([`Self::set_command_enabled`]).
#[derive(Debug)]
pub struct Marks {
    srcs: Vec<u32>,
    /// Where the current run began: a repeat is dropped only within it
    /// (a `u32`, so it and the flags below share the word after `srcs`,
    /// and `Marks` is 72 bytes with the menu words).
    run: u32,
    /// The next frame runs every node's `Props` once
    /// ([`Self::request_props_pass`]).
    props_pass: bool,
    /// The frame running now runs the asked pass ([`PropsCx::whole_pass`]).
    passing: bool,
    /// A pin moved the window's locale since the app's locale handlers
    /// last heard ([`super::Lease::pin_locale`]). Kept here, in the word
    /// the frame reads anyway, so the window's check after each dispatch
    /// loads nothing more.
    locale_owed: bool,
    /// The window's menu words ([`super::Lease::set_command_enabled`]).
    pub(super) commands: CommandBits,
}

impl Default for Marks {
    fn default() -> Self {
        Self::new()
    }
}

impl Marks {
    /// No marks, with the standard bar's words.
    pub(crate) const fn new() -> Self {
        Self::with_bar(&CheckedBar::STANDARD)
    }

    /// No marks, with `bar`'s words: every item enabled, none checked.
    pub(crate) const fn with_bar(bar: &'static CheckedBar) -> Self {
        Self {
            srcs: Vec::new(),
            run: 0,
            props_pass: false,
            passing: false,
            locale_owed: false,
            commands: CommandBits::new(bar),
        }
    }

    /// These marks with room for `room` writes between two frames, so a
    /// burst of that many (a feel switch writes one per cell it changes)
    /// grows no list. The room is reserved when the window is made.
    pub(crate) fn with_room(mut self, room: usize) -> Self {
        self.srcs.reserve_exact(room);
        self
    }

    /// Ask the next frame to run every node's `Props` once, as a full frame
    /// does: for a write whose effect a `Props` run reads with no edge,
    /// such as a theme scope's ambient effect table, which each control's
    /// `Props` reads untracked (WFX2 review B1). In that frame
    /// [`PropsCx::whole_pass`] is true, so a body that keeps what it read
    /// untracked reads it again. A pass costs one `Props` run per node, so
    /// it is for rare writes; the window wants a frame until it runs.
    pub const fn request_props_pass(&mut self) {
        self.props_pass = true;
    }

    /// The asked pass, taken: the frame that takes it runs it.
    pub(crate) const fn take_props_pass(&mut self) -> bool {
        let asked = self.props_pass;
        self.props_pass = false;
        self.passing = asked;
        asked
    }

    /// Note that a pin moved the window's locale ([`Self::locale_owed`]).
    pub(crate) const fn owe_locale(&mut self) {
        self.locale_owed = true;
    }

    /// Whether a pin moved the window's locale since the last take.
    pub(crate) const fn locale_owed(&self) -> bool {
        self.locale_owed
    }

    /// The owed pin, taken.
    pub(crate) const fn take_locale_owed(&mut self) -> bool {
        let owed = self.locale_owed;
        self.locale_owed = false;
        owed
    }

    /// Whether the frame running now runs an asked pass.
    pub(crate) const fn passing(&self) -> bool {
        self.passing
    }

    /// Whether a `Props` pass is asked and not yet taken.
    pub(crate) const fn props_pass_asked(&self) -> bool {
        self.props_pass
    }

    /// Whether the marks wait for a frame: a write, or a `Props` pass.
    pub(crate) fn wait(&self) -> bool {
        !self.srcs.is_empty() || self.props_pass
    }

    /// Note `src` written; a repeat of the last one in this run is dropped
    /// (a burst of edits to one local stays one entry).
    pub(crate) fn push(&mut self, src: u32) {
        if self.srcs.len() == self.run as usize || self.srcs.last() != Some(&src) {
            self.srcs.push(src);
        }
    }

    /// Start a run, whose marks are `srcs()[returned..]` whole.
    pub(crate) fn begin(&mut self) -> usize {
        let from = self.srcs.len();
        self.run = from as u32;
        from
    }

    pub(crate) fn srcs(&self) -> &[u32] {
        &self.srcs
    }

    /// Whether `src` is among the marks waiting ([`Local::marked`]).
    ///
    /// [`Local::marked`]: crate::cells::Local::marked
    pub(crate) fn holds(&self, src: u32) -> bool {
        self.srcs.contains(&src)
    }

    pub(crate) fn clear(&mut self) {
        self.srcs.clear();
        self.run = 0;
    }
}

/// One reader call's record: the cursor into its previous reads, and the
/// reads past the first that differed.
#[derive(Debug)]
pub(crate) struct Log {
    pub(crate) cursor: Cell<u32>,
    last: Cell<u32>,
    pub(crate) diverged: Cell<bool>,
    pub(crate) tail: RefCell<Vec<u32>>,
}

impl Log {
    pub(crate) const fn new() -> Self {
        Self {
            cursor: Cell::new(0),
            last: Cell::new(u32::MAX),
            diverged: Cell::new(false),
            tail: RefCell::new(Vec::new()),
        }
    }

    pub(crate) fn reset(&self) {
        self.cursor.set(0);
        self.last.set(u32::MAX);
        self.diverged.set(false);
        self.tail.borrow_mut().clear();
    }

    /// A memo compute's log: every read joins `buffer` (a memo's list is
    /// compared whole when it commits).
    pub(crate) const fn for_memo(buffer: Vec<u32>) -> Self {
        Self {
            cursor: Cell::new(0),
            last: Cell::new(u32::MAX),
            diverged: Cell::new(true),
            tail: RefCell::new(buffer),
        }
    }

    /// The reads logged, as a buffer to keep.
    pub(crate) fn into_tail(self) -> Vec<u32> {
        self.tail.into_inner()
    }
}

/// A reader's view of the window in lane `L`, for one call.
///
/// Its tracked reads record an edge to the reader in `L` (the lane comes
/// from the `Rd`, never the caller). Only the phase runner makes one, so a
/// tracked read outside a phase does not compile:
///
/// ```compile_fail,E0624
/// # use kui_core::phase::{Rd, lane::Paint};
/// let make = Rd::<Paint>::new; // the phase runner's alone
/// ```
///
/// The twin that compiles, inside a body's phase method (a `paint` runs
/// only on a node mounted with a segment; see [`PaintCx`]):
///
/// ```
/// # use kui_core::cells::Latest;
/// # use kui_core::phase::{Body, PaintCx, Rd, lane::Paint};
/// struct Tag { price: Latest<f64>, shown: f64 }
/// impl Body for Tag {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.shown = rd.latest(&self.price);
///     }
/// }
/// ```
///
/// A `Shared` read lends its publication in place; it cannot be moved out
/// by value:
///
/// ```compile_fail,E0507
/// # use kui_core::cells::Shared;
/// # use kui_core::phase::{Body, PaintCx, Rd, lane::Paint};
/// struct Book { rows: Shared<Vec<u32>>, kept: Vec<u32> }
/// impl Body for Book {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.kept = *rd.shared(&self.rows);
///     }
/// }
/// ```
///
/// The twin reads it in place:
///
/// ```
/// # use kui_core::cells::Shared;
/// # use kui_core::phase::{Body, PaintCx, Rd, lane::Paint};
/// struct Book { rows: Shared<Vec<u32>>, len: usize }
/// impl Body for Book {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.len = rd.shared(&self.rows).len();
///     }
/// }
/// ```
///
/// And phase code holds no [`super::Lease`], so it cannot read a cell
/// untracked:
///
/// ```compile_fail,E0308
/// # use kui_core::cells::Latest;
/// # use kui_core::phase::{Body, PaintCx, Rd, lane::Paint};
/// struct Tag { price: Latest<f64>, shown: f64 }
/// impl Body for Tag {
///     fn paint(&mut self, _rd: &Rd<'_, Paint>, cx: &mut PaintCx<'_>) {
///         self.shown = self.price.get(cx);
///     }
/// }
/// ```
///
/// The twin reads it untracked outside the phases, with a lease:
///
/// ```
/// # use kui_core::cells::Latest;
/// # use kui_core::phase::{Config, Phases};
/// let mut phases = Phases::new(Config::default(), || {}, ());
/// let (price, _tx) = Latest::new(phases.changes(), 1.5_f64);
/// assert_eq!(price.get(&phases.lease()), 1.5);
/// ```
///
/// A state is read only when it is a [`crate::state!`] struct, whose
/// fields are all cells (F-S0-2), so a plain field cannot be read through
/// it untracked:
///
/// ```compile_fail,E0277
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, lane::Paint};
/// struct Plain { last: u64 }
/// struct Tag { st: StateId<Plain>, shown: u64 }
/// impl Body for Tag {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.shown = rd.state(self.st).last;
///     }
/// }
/// ```
///
/// The twin declares it with `state!` and reads its cell:
///
/// ```
/// # use kui_core::cells::Local;
/// # use kui_core::phase::{Body, PaintCx, Rd, StateId, lane::Paint};
/// kui_core::state! { struct Tracked { last: Local<u64> } }
/// struct Tag { st: StateId<Tracked>, shown: u64 }
/// impl Body for Tag {
///     fn paint(&mut self, rd: &Rd<'_, Paint>, _cx: &mut PaintCx<'_>) {
///         self.shown = *rd.local(&rd.state(self.st).last);
///     }
/// }
/// ```
pub struct Rd<'f, L: Lane> {
    rows: &'f Rows,
    states: &'f States,
    memos: &'f Memos,
    prev: &'f [Fwd],
    log: &'f Log,
    node: NodeId,
    /// A keyed child's props and the lanes that read them (`Bound`).
    props: Option<Props<'f>>,
    lane: PhantomData<fn() -> L>,
}

/// A keyed child's props, as its lanes read them: the value, and the mask
/// of the lanes whose last run read it.
#[derive(Clone, Copy)]
pub(crate) struct Props<'f> {
    value: &'f dyn Any,
    mask: &'f Cell<u8>,
}

impl<'f, L: Lane> Rd<'f, L> {
    pub(crate) fn new(
        rows: &'f Rows,
        states: &'f States,
        memos: &'f Memos,
        prev: &'f [Fwd],
        log: &'f Log,
        node: NodeId,
    ) -> Self {
        Self {
            rows,
            states,
            memos,
            prev,
            log,
            node,
            props: None,
            lane: PhantomData,
        }
    }

    /// What a memo read here computes in.
    const fn env(&self) -> Env<'f> {
        Env {
            rows: self.rows,
            states: self.states,
            memos: self.memos,
            node: self.node,
        }
    }

    /// This reader with a keyed child's props: its reads go to the same
    /// log, and [`Self::props`] reads `value` and sets this lane's bit in
    /// `mask`.
    pub(crate) fn with_props<'a>(&'a self, value: &'a dyn Any, mask: &'a Cell<u8>) -> Rd<'a, L> {
        Rd {
            rows: self.rows,
            states: self.states,
            memos: self.memos,
            prev: self.prev,
            log: self.log,
            node: self.node,
            props: Some(Props { value, mask }),
            lane: PhantomData,
        }
    }

    /// Record a read of `src`: an immediate repeat is dropped, a read equal
    /// to the previous call's at the cursor moves it on, and anything else
    /// joins the tail.
    #[inline]
    fn record(&self, src: u32) {
        let log = self.log;
        if log.last.replace(src) == src {
            return;
        }
        if !log.diverged.get() {
            let at = log.cursor.get();
            if self.prev.get(at as usize).is_some_and(|fwd| fwd.src == src) {
                log.cursor.set(at + 1);
                return;
            }
            log.diverged.set(true);
        }
        log.tail.borrow_mut().push(src);
    }

    /// `cell`'s value; its edits re-run this reader in `L`.
    #[must_use]
    pub fn local<'c, T>(&self, cell: &'c Local<T>) -> &'c T {
        self.record(cell.src());
        cell.value()
    }

    /// `cell`'s edits so far, wrapping ([`Local::revision`], tracked): its
    /// edits re-run this reader in `L`, as [`Self::local`]'s do. Two reads
    /// that see one count saw no edit between them, so a reader can tell a
    /// value written again, equal to the one it read, from that one. A
    /// `set` to an equal value is no edit, nor is an `edit_if` that reports
    /// no change. The count wraps at `u32::MAX`: compare two counts for
    /// equality, never for order.
    #[must_use]
    pub fn revision<T>(&self, cell: &Local<T>) -> u32 {
        self.record(cell.src());
        cell.edits()
    }

    /// `cell`'s value as of this frame's drain; its stores re-run this
    /// reader in `L`.
    ///
    /// # Panics
    ///
    /// If `cell` is another window's handle.
    #[must_use]
    pub fn latest<T: Words>(&self, cell: &Latest<T>) -> T {
        self.record(cell.id().index() as u32);
        self.rows.latest(cell)
    }

    /// `cell`'s publication as of this frame's drain, in place; its
    /// stores re-run this reader in `L`.
    ///
    /// # Panics
    ///
    /// If `cell` is another window's handle.
    #[must_use]
    pub fn shared<'c, T: Send + Sync + 'static>(&'c self, cell: &'c Shared<T>) -> &'c T {
        self.record(cell.id().index() as u32);
        self.rows.shared(cell)
    }

    /// The node's props: what its parent's reconcile bound it to
    /// ([`super::Kids::child`]). The read joins `L` to the node's props
    /// mask, so an unequal rebind re-runs this lane, and only the lanes
    /// whose last run read them; it records no edge.
    ///
    /// # Panics
    ///
    /// When the node was not made by a reconcile, or its props are not a
    /// `P`; in a memo's compute, which has none.
    #[must_use]
    pub fn props<P: 'static>(&self) -> &'f P {
        let Some(props) = self.props else {
            assert!(
                L::BIT != lane::Memo::BIT,
                "a memo's compute has no props: it is shared by its readers"
            );
            panic!(
                "{} read the props of {:?}, which a reconcile did not make",
                L::NAME,
                self.node
            );
        };
        props.mask.set(props.mask.get() | 1 << L::BIT);
        props.value.downcast_ref().unwrap_or_else(|| {
            panic!(
                "{} read the props of {:?} as {}, which they are not",
                L::NAME,
                self.node,
                std::any::type_name::<P>()
            )
        })
    }

    /// The state `id`, to read its cells through: no edge of its own. Only
    /// a [`crate::state!`] struct is read, so every field is a cell.
    ///
    /// # Panics
    ///
    /// When the state was removed.
    #[must_use]
    pub fn state<S: State>(&self, id: StateId<S>) -> &'f S {
        self.states
            .get(id)
            .unwrap_or_else(|| panic!("{} read state {id:?}, which was removed", L::NAME))
    }

    /// The window's states, for a lookup that reads no cell
    /// ([`super::Kids::owned`]).
    pub(super) const fn states(&self) -> &'f States {
        self.states
    }

    /// `lens`'s field of its state, to read its cells through: no edge of
    /// its own, as [`Self::state`] records none.
    ///
    /// # Panics
    ///
    /// When the lens's state was removed.
    #[must_use]
    pub fn field<S: State, T>(&self, lens: Lens<S, T>) -> &'f T {
        lens.get(self.state(lens.state()))
    }

    /// `lens`'s element of its state, to read its cells through: no edge
    /// of its own, as [`Self::field`] records none.
    ///
    /// # Panics
    ///
    /// When the lens's state was removed, or as the lens's `fn` does for an
    /// index past the field's length.
    #[must_use]
    pub fn field_at<S: State, C>(&self, lens: LensAt<S, C>) -> &'f C {
        lens.get(self.state(lens.state()))
    }

    /// `memo`'s value, validated here: computed if an input changed (a
    /// result equal to the last one keeps it, and its readers' runs), read
    /// as it is otherwise. Its changes re-run this reader in `L`.
    ///
    /// # Panics
    ///
    /// When the memo's state was removed, or the memo reads itself through
    /// its inputs (a cycle).
    #[must_use]
    pub fn memo<T: 'static>(&self, memo: &Memo<T>) -> &'f T {
        let key = memo.key();
        if !self.memos.frozen_read(key) {
            self.memos.validate(self.env(), key);
        }
        self.record(memo.src());
        self.memos
            .value(key)
            .expect("a validated memo holds its value")
    }

    /// The reader.
    ///
    /// # Panics
    ///
    /// In a memo's compute, which has no node of its own.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        assert!(
            L::BIT != lane::Memo::BIT,
            "a memo's compute has no node: it is shared by its readers"
        );
        self.node
    }
}

impl<'f> Rd<'f, lane::Paint> {
    /// The state `id`, to read its cells through, or `None` when it was
    /// removed: for a state this reader does not own, whose owner may have
    /// unmounted.
    ///
    /// A removal marks no reader of the state's cells: a reader that read
    /// one sees `None` when it next runs for another reason. So nothing may
    /// depend on it alone to disappear. In Paint only: a state goes between
    /// a frame's Place and its Paint, and a memo would keep what it made of
    /// a state that is gone.
    #[must_use]
    pub fn try_state<S: State>(&self, id: StateId<S>) -> Option<&'f S> {
        self.states.get(id)
    }
}

impl<'f> Rd<'f, lane::Memo> {
    /// A memo compute's reader, logging to `log`, for the reader `env`
    /// names.
    pub(crate) const fn for_memo(env: Env<'f>, log: &'f Log) -> Self {
        Self {
            rows: env.rows,
            states: env.states,
            memos: env.memos,
            prev: &[],
            log,
            node: env.node,
            props: None,
            lane: PhantomData,
        }
    }
}

/// The phase writes waiting for a boundary: each call site's own typed
/// queue, and the order of every push across them.
#[derive(Default)]
pub(crate) struct Queue {
    kinds: Vec<(TypeId, Box<dyn Pending>)>,
    order: Vec<u16>,
}

/// `order`'s marker for a Props ask ([`PaintCx::request_props`]): no write
/// site has this index. The ask's node waits in the painter's scratch, so a
/// boundary with nothing queued still tests one length.
const PROPS_ASK: u16 = u16::MAX;

trait Pending: Any + Send {
    fn apply_next(&mut self, states: &mut States, marks: &mut Marks);
}

/// One call site's writes: its state type and its closure type.
struct Typed<S, F> {
    items: VecDeque<(StateId<S>, F)>,
}

impl<S, F> Pending for Typed<S, F>
where
    S: Send + 'static,
    F: FnOnce(&mut S, &mut Marks) + Send + 'static,
{
    fn apply_next(&mut self, states: &mut States, marks: &mut Marks) {
        if let Some((id, write)) = self.items.pop_front()
            && let Some(state) = states.get_mut(id)
        {
            write(state, marks);
        }
    }
}

impl Queue {
    /// A queue whose order holds `asks` entries before it grows: a window
    /// reserves one for each `Props` ask it reserves room for
    /// ([`crate::paint::props_asks`]), so a Paint that asks for many
    /// nodes' Props pushes into room it already has (F-519). The order
    /// also takes the phase's own writes, and a body may ask twice: a
    /// Paint whose asks and writes together pass the room grows it until
    /// they fit, and it keeps that room.
    pub(crate) fn with_capacity(asks: usize) -> Self {
        Self {
            kinds: Vec::new(),
            order: Vec::with_capacity(asks),
        }
    }

    /// Room in the order for `asks` entries, when the awake high-water
    /// passes the room it has (F-746, `Phases::fit_awake_room`): a window
    /// with more nodes awake than it declared grows it in the frame that
    /// shows them, not in its first resize.
    pub(crate) fn fit(&mut self, asks: usize) {
        super::reserve_to(&mut self.order, asks);
    }

    /// The order's length and capacity (F-746's growth test).
    #[cfg(test)]
    pub(crate) fn room(&self) -> (usize, usize) {
        (self.order.len(), self.order.capacity())
    }

    pub(crate) fn push<S, F>(&mut self, id: StateId<S>, write: F)
    where
        S: Send + 'static,
        F: FnOnce(&mut S, &mut Marks) + Send + 'static,
    {
        let key = TypeId::of::<Typed<S, F>>();
        let kind = match self.kinds.iter().position(|(kind, _)| *kind == key) {
            Some(kind) => kind,
            None => {
                self.kinds.push((
                    key,
                    Box::new(Typed::<S, F> {
                        items: VecDeque::new(),
                    }),
                ));
                self.kinds.len() - 1
            }
        };
        let pending: &mut dyn Any = &mut *self.kinds[kind].1;
        let typed = pending
            .downcast_mut::<Typed<S, F>>()
            .expect("a queue's type is its key");
        typed.items.push_back((id, write));
        let kind = u16::try_from(kind)
            .ok()
            .filter(|&kind| kind != PROPS_ASK)
            .expect("fewer than 65,535 write sites");
        self.order.push(kind);
    }

    /// Note a `Props` ask for this phase's boundary (its node waits in the
    /// painter's scratch).
    pub(crate) fn ask_props(&mut self) {
        self.order.push(PROPS_ASK);
    }

    /// Apply every queued write, in push order. Returns whether a `Props`
    /// ask was among them.
    pub(crate) fn apply(&mut self, states: &mut States, marks: &mut Marks) -> bool {
        let mut asked = false;
        for kind in self.order.drain(..) {
            if kind == PROPS_ASK {
                asked = true;
            } else {
                self.kinds[kind as usize].1.apply_next(states, marks);
            }
        }
        asked
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.order.is_empty()
    }
}

/// The phase-write half shared by Build, Measure, Place and Paint.
macro_rules! update {
    () => {
        /// Queue a write of state `id`, applied at this phase's boundary
        /// in push order. Its edits must mark only later phases' readers:
        /// a mark of a lane already run is deferred to the next frame (and
        /// stops a debug build unless `Config::strict_phase_writes` is
        /// off).
        pub fn update<S, F>(&mut self, id: StateId<S>, write: F)
        where
            S: Send + 'static,
            F: FnOnce(&mut S, &mut Marks) + Send + 'static,
        {
            self.queue.push(id, write);
        }

        /// The node this call runs for.
        pub const fn node(&self) -> NodeId {
            self.node
        }
    };
}

/// Build's writer: the node table's structure verbs, applied at once,
/// and queued writes.
pub struct BuildCx<'a> {
    pub(crate) node: NodeId,
    pub(crate) tree: &'a mut Tree,
    pub(crate) edges: &'a mut super::edges::Edges,
    pub(crate) queue: &'a mut Queue,
    pub(crate) visits: &'a mut Visits,
    pub(crate) gone: &'a mut Vec<NodeId>,
    pub(crate) text: Option<&'a mut WindowText>,
    /// For a wake: which reads are memos' ([`Self::set_child_awake`]).
    pub(crate) memos: &'a Memos,
    /// For a Build of a page that woke ([`Self::constraints`]).
    pub(crate) kept: &'a super::sleep::Kept,
}

impl BuildCx<'_> {
    update!();

    /// The node table.
    #[must_use]
    pub const fn nodes(&self) -> &NodeTable {
        &self.tree.table
    }

    /// The constraints of the node's last commit (`None` before its first
    /// and once unmeasured), for a build that depends on its layout (a
    /// virtual list, F-132). For a node with [`BoxProps`], these are the
    /// inner constraints its body was last measured under, not its
    /// parent's. Measure committing it
    /// under new ones builds it again in the same frame, in a layout round:
    /// at most once a round and twice a frame, in up to
    /// [`MAX_ROUNDS`](super::MAX_ROUNDS) rounds; a Build past that waits for
    /// the next frame. In a subtree that slept ([`Self::set_child_awake`]),
    /// until it is laid out again, the ones it had when it was hidden.
    pub fn constraints(&mut self) -> Option<Constraints> {
        let i = self.node.index() as usize;
        let entry = &mut self.tree.entries[i];
        entry.reads_constraints = true;
        if entry.committed.is_none() {
            return self.kept.get(self.node);
        }
        self.tree.boxes.committed_inner(i, entry.committed)
    }

    /// The first state of type `S` this node made at its init
    /// ([`Body::init`]). Records no edge, as [`Rd::state`] records none.
    /// `None` when it made none (or it was removed). The builders nested in
    /// this Build's reconcile ask [`super::Kids::owned`].
    #[must_use]
    pub fn owned<S: State>(&self, rd: &Rd<'_, lane::Build>) -> Option<StateId<S>> {
        self.tree.owned(self.node, rd)
    }

    /// The child of this node the key focus is in, for a Build that keeps
    /// the focused child (a list that keeps its focused row mounted while
    /// the row is scrolled out of view).
    ///
    /// The path is the focus's logical one: a focus inside a pop-up counts
    /// as inside the node that declared the pop-up, as a press inside it
    /// does for [`NodeFlags::BLUR_OUTSIDE`](crate::node::NodeFlags::BLUR_OUTSIDE).
    /// So a row whose pop-up (a menu it opened) holds the focus answers as
    /// the focused child, and a node whose own pop-up holds the focus
    /// answers that pop-up's root. So the answer is not always one of this
    /// node's children: a pop-up this node declares for one of its rows
    /// (not the row itself) counts inside this node, and answers its root,
    /// not the row. `None` with no focus, with the focus on this node itself
    /// or outside it, and with a focus that unmounted, until dispatch moves
    /// it on to a live node.
    ///
    /// Tracked: this Build runs again, next frame, when a focus move
    /// changes the answer, and only then: a move between nodes inside the
    /// same child runs nothing. A Build that never reads pays nothing; a
    /// window where none ever read pays one test a move.
    pub fn focused_child(&mut self) -> Option<NodeId> {
        self.tree.read_focus(self.node)
    }

    /// Ask for one [`Event::Deadline`](crate::input::Event::Deadline) to
    /// this node at the next dispatch, stamped with that dispatch's clock
    /// sample ([`super::EventCx::now`]), with no input needed: for a Build
    /// whose handler must act at the next dispatch, with no input to bring
    /// it (a menu's close handing the focus on, or a toast whose new end
    /// comes sooner than the deadline its handler armed: the clock itself
    /// starts in the Build, from [`Self::dispatched_at`]). A Build arms no
    /// deadline; its handler does ([`super::EventCx::arm_deadline`]). The
    /// window asks for that dispatch as for a pop-up's owed dismissal, in
    /// a window with no pop-up too.
    ///
    /// One call, however many asks before it. Only a Build asks, so a node
    /// hears again only when it builds again, and one that stops building
    /// stops hearing. A debug build stops when one node asks in more than
    /// 8 frames in a row: its window would never idle. False when
    /// [`super::MAX_HEARD`] other nodes wait (a debug build stops there).
    #[must_use = "a refused call never comes: show what needs no clock, or ask again"]
    pub fn hear_next(&mut self) -> bool {
        // This node builds now: its stamp is the frame's.
        let frame = self.tree.dry[self.node.index() as usize].built.frame();
        self.tree.hear(self.node, false, frame)
    }

    /// The clock sample of the last dispatch before this frame
    /// ([`super::EventCx::now`]'s at that dispatch; kui-app dispatches
    /// before every frame it builds). Before any dispatch, the real clock
    /// read when the window's painter was made: a headless run is
    /// deterministic only when it dispatches before the first frame whose
    /// Build reads it. [`super::Phases::rehover`] does not renew it.
    ///
    /// A snapshot: reading it marks nothing, and time passing builds
    /// nothing. Every Build of a frame reads one value: only a dispatch
    /// writes it, and a dispatch takes the `Phases` a frame holds, which a
    /// Build cannot reach. A Build run again in a later frame reads that
    /// frame's dispatch.
    ///
    /// For a stamp of something new a Build shows (a toast's clock starts
    /// at its first Build), and for that node's own
    /// [`Self::hear_next`] decision, never for what the Build names: no
    /// child, props, pop-up or state may depend on it, so a fresh window
    /// built from the same state names the same tree. What changes with
    /// time is Paint's ([`super::PaintCx::sample_time`],
    /// [`super::PaintCx::repaint_at`]) or a handler's
    /// ([`super::EventCx::arm_deadline`]).
    #[must_use]
    pub fn dispatched_at(&self) -> Instant {
        self.tree.paint.scratch.time.dispatched
    }

    /// The window's covers and shows, counted
    /// ([`super::Phases::covered_epoch`]), as it stands at this frame:
    /// the epoch a clock this Build starts was first shown under, for its
    /// handler to compare (for equality only) when its deadline fires. The
    /// same snapshot rule as [`Self::dispatched_at`]: a cover changes only
    /// between frames, and reading it marks nothing.
    ///
    /// The same output rule too: never for what the Build names. No child,
    /// props, pop-up or state may depend on it, because a cover or a show
    /// builds nothing, so what a Build named from it would stay stale.
    #[must_use]
    pub fn covered_epoch(&self) -> u32 {
        self.tree.anim.table.covered_epoch()
    }

    /// The window's one value of type `T`
    /// ([`super::Lease::window_state`]). Untracked: a change to it builds
    /// nothing.
    #[must_use]
    pub fn window_state<T: Send + 'static>(&self) -> Option<&T> {
        self.tree.window_value()
    }

    /// Keep `value` as the window's one value of type `T`
    /// ([`super::Lease::set_window_state`]): a host's Build sets the
    /// service the nodes of its window find by type.
    ///
    /// # Errors
    ///
    /// `value` itself, when the window keeps
    /// [`super::MAX_WINDOW_STATES`] other types.
    pub fn set_window_state<T: Send + 'static>(&mut self, value: T) -> Result<Option<T>, T> {
        self.tree.set_window_value(value)
    }

    /// Mount a node with `body` under `parent` (a root when `None`) at
    /// `at`. It runs Build to Props this frame, after this call (Paint only
    /// when `spec` declares a segment), and Semantics while it is on; the
    /// parent's Measure and Place run too.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::mount`].
    pub fn mount(
        &mut self,
        parent: Option<NodeId>,
        at: At,
        spec: MountSpec,
        body: impl Body,
    ) -> Result<NodeId, NodeError> {
        let body = self.tree.seat(body);
        self.tree.mount(parent, at, spec, body)
    }

    /// Unmount `node` and its subtree, reporting each removed node to
    /// `removed`, children first; their bodies and edges go with them. The
    /// parent's Measure and Place run this frame.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::unmount`].
    pub fn unmount(
        &mut self,
        node: NodeId,
        removed: impl FnMut(Unmounted),
    ) -> Result<u32, NodeError> {
        self.tree.unmount(
            self.edges,
            self.visits,
            self.gone,
            self.text.as_deref_mut(),
            node,
            removed,
        )
    }

    /// Move `node` among its siblings. A move that changes the order
    /// marks the parent's Measure and Place.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::move_to`].
    pub fn move_to(&mut self, node: NodeId, at: At) -> Result<(), NodeError> {
        self.tree.move_to(node, at, self.visits)
    }

    /// Replace `node`'s flags but the ones fixed at mount
    /// ([`NodeFlags::AT_MOUNT`]) and the core's own
    /// ([`NodeFlags::CORE_SET`]).
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_flags`].
    pub fn set_flags(&mut self, node: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        self.tree.set_flags(node, flags)
    }

    /// Replace `node`'s record reserve.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_reserve`].
    pub fn set_reserve(
        &mut self,
        node: NodeId,
        reserve: RecordReserve,
    ) -> Result<RecordReserve, NodeError> {
        self.tree.set_reserve(node, reserve)
    }

    /// Give `node` a new block of `rows` rows; returns the old block. Its
    /// Props run again, and its Paint if it declared a segment, since
    /// records and rows name the old block.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_rows`].
    pub fn set_rows(&mut self, node: NodeId, rows: u8) -> Result<NodeRows, NodeError> {
        let old = self.tree.table.set_rows(node, rows)?;
        self.tree
            .dirty_all(node, LaneBits::from_bits(1 << PAINT | 1 << PROPS));
        Ok(old)
    }

    /// Another node's body, if `node` is mounted with a `B`.
    pub fn body_mut<B: Body>(&mut self, node: NodeId) -> Option<&mut B> {
        self.tree.body_mut(node)
    }

    /// Mark `lanes` of `node` to run this frame. A node builds once a
    /// frame: a Build mark of a node that built this frame, this one
    /// included, is deferred to the next frame, and stops a debug build
    /// unless `Config::strict_phase_writes` is off. Two nodes that dirty
    /// each other's Build every run therefore build once a frame each, and
    /// ask for the next frame. A Paint mark of a node with no segment is
    /// dropped: such a node is never painted.
    pub fn dirty(&mut self, node: NodeId, lanes: LaneBits) {
        self.tree.dirty_all(node, lanes);
    }

    /// Give `node` `data` for its parent's layout (its flex factor); a
    /// change runs the parent's Measure and Place this frame. Returns the
    /// old data.
    ///
    /// # Errors
    ///
    /// [`NodeError::Stale`] when `node` is not mounted.
    pub fn set_parent_data(
        &mut self,
        node: NodeId,
        data: ParentData,
    ) -> Result<ParentData, NodeError> {
        self.tree.set_parent_data(node, data)
    }

    /// Give `node` node-level [`BoxProps`] applied by the Measure runner around
    /// its body's measure; a size/aspect change marks `node`'s Measure (and a
    /// positioned `inset` change marks its parent's Measure and Place). Passing
    /// [`BoxProps::NONE`] removes the box and recycles its slab slot. Returns
    /// the old box props.
    ///
    /// # Errors
    ///
    /// [`NodeError::Stale`] when `node` is not mounted.
    pub fn set_box_props(&mut self, node: NodeId, boxp: BoxProps) -> Result<BoxProps, NodeError> {
        self.tree.set_box_props(node, boxp)
    }
}

/// `$c` on the grid, once `$child` is checked to be the writer's node's
/// child, and whether its Measure bit is clear, read in the same lookup
/// (a hit needs no second); `$verb` names the call in the panic. A macro,
/// so the message is a literal and a commit's path builds nothing for it.
macro_rules! child_constraints {
    ($cx:expr, $child:expr, $c:expr, $verb:literal) => {{
        let (child, c) = ($child, $c);
        let at = $cx.nest.table.node(child);
        let parent = at.and_then(NodeRef::parent);
        let measure = LaneBits::from_bits(1 << MEASURE);
        let clean = at.is_some_and(|node| !node.lanes().contains(measure));
        assert!(
            parent == Some($cx.node),
            concat!("{:?} ", $verb, " {:?}, which is not its child"),
            $cx.node,
            child
        );
        debug_assert!(
            !at.is_some_and(|node| node.lanes().contains(super::sleep::ASLEEP)),
            concat!(
                "{:?} ",
                $verb,
                " {:?}, which sleeps (BuildCx::set_child_awake): it would show nothing"
            ),
            $cx.node,
            child
        );
        debug_assert!(
            c.is_valid(),
            concat!(
                "{:?} ",
                $verb,
                " {:?} under {:?}: a min must be finite and at most the max"
            ),
            $cx.node,
            child,
            c
        );
        (c.snap($cx.nest.layout.scale), clean)
    }};
}

/// Measure's writer: the node's constraints, its children's commits and
/// dry queries, its baseline, and queued writes.
///
/// A parent learns a child's size by measuring it ([`Self::measure`]),
/// once a run, or by asking ([`Self::size_of`]), which commits nothing.
/// The default measure is [`Self::stack`].
///
/// **Dry mode.** A dry query runs the child's measure with a writer in
/// dry mode, which a body cannot tell apart but by
/// [`Self::request_build`], which it refuses: its measures are queries,
/// its queued writes are dropped (and counted: the commit run repeats
/// them), and its reads are charged to the run that asked.
pub struct MeasureCx<'a> {
    pub(crate) node: NodeId,
    pub(crate) constraints: Constraints,
    pub(crate) queue: &'a mut Queue,
    pub(crate) nest: Nest<'a>,
    /// The commit run this dry run is charged to (`None`: a commit run).
    charge: Option<Charge>,
    /// The baseline this run declared.
    baseline: Option<f32>,
    /// The child last asked about, and its baseline then.
    last: Option<(NodeId, Option<f32>)>,
    /// The run measured text ([`Self::text`]).
    shaped: bool,
    /// Per-node text-call ordinal within this Measure run (indexes inline
    /// retained [`ShapeHandle`](kui_text::ShapeHandle) slots).
    pub(super) text_call: u8,
}

/// A node's set of pinned texts in its Measure, from
/// [`MeasureCx::pin_set`].
pub struct PinSet<'c, 'a> {
    cx: &'c mut MeasureCx<'a>,
    /// The set's signature, mixed with the window's.
    sig: u64,
    /// Every pin so far held.
    held: bool,
    /// Finished (or dropped).
    closed: bool,
}

impl PinSet<'_, '_> {
    /// `text` in `style` within `max_width` logical points, measured as
    /// [`MeasureCx::text_within`] measures it (but with no text-call
    /// ordinal: the node's inline handles stay as they were), its shape
    /// pinned in a commit run. Text that draws no shape (empty, a numeric
    /// style's table figures) pins nothing.
    pub fn text_within(&mut self, text: &str, style: StyleId, max_width: f32) -> TextSize {
        let cx = &mut *self.cx;
        let bound = cx.constraints.max.width.min(max_width.max(0.0));
        let (width, scale, _) = cx.prepare_text_measure(bound);
        let (node, pin) = (cx.node, cx.charge.is_none());
        let Some(wt) = cx.nest.text.as_deref_mut() else {
            return cx.textless_measure();
        };
        let (size, held) = text::measure_pinned(wt, node, text, style, width, scale, pin);
        self.held &= held;
        let size = MeasureCx::finish_text_measure(node, size, style);
        #[cfg(any(test, feature = "counters"))]
        cx.check_text(size.size, width);
        size
    }

    /// Close the set: release the node's previous set and, if every pin
    /// held, store its signature. Whether every pin held (`true` in a dry
    /// run, which pins nothing).
    #[must_use = "whether every pin held; `false` means the next Measure pins again"]
    pub fn finish(mut self) -> bool {
        self.close(true);
        self.held
    }

    /// Close the set (once): its pins kept, the previous set released,
    /// and the signature stored only when `finished` and every pin held.
    fn close(&mut self, finished: bool) {
        if std::mem::replace(&mut self.closed, true) || self.cx.charge.is_some() {
            return;
        }
        let node = self.cx.node;
        if let Some(wt) = self.cx.nest.text.as_deref_mut() {
            wt.close_pin_set(node, self.sig, finished && self.held);
        }
    }
}

/// A set dropped unfinished (an early return) keeps what it pinned and
/// releases the previous set, but stores no signature: the next Measure
/// pins again.
impl Drop for PinSet<'_, '_> {
    fn drop(&mut self) {
        self.close(false);
    }
}

/// `sig` mixed with what else decides the shapes a pin set holds: the
/// window's scale (its shapes' key) and its numeric tables' generations
/// (a landed table draws a numeric style's figures with no shape).
fn pin_signature(sig: u64, scale: f32, engine: &kui_text::TextEngine) -> u64 {
    let words = [
        u64::from(scale.to_bits()),
        engine.numeric_landed_count(),
        engine.numeric_declared_gen(),
    ];
    words
        .into_iter()
        .fold(sig ^ 0x9e37_79b9_7f4a_7c15, |h, word| {
            (h ^ word)
                .wrapping_mul(0x0000_0100_0000_01b3)
                .rotate_left(29)
        })
}

impl<'a> MeasureCx<'a> {
    pub(crate) const fn new(
        node: NodeId,
        constraints: Constraints,
        queue: &'a mut Queue,
        nest: Nest<'a>,
        charge: Option<Charge>,
    ) -> Self {
        Self {
            node,
            constraints,
            queue,
            nest,
            charge,
            baseline: None,
            last: None,
            shaped: false,
            text_call: 0,
        }
    }

    /// The baseline the run declared.
    pub(crate) const fn declared(&self) -> Option<f32> {
        self.baseline
    }

    /// Whether the run measured text.
    pub(crate) const fn shaped(&self) -> bool {
        self.shaped
    }
}

impl<'a> MeasureCx<'a> {
    /// Queue a write of state `id`, applied at this phase's boundary in
    /// push order. Its edits must mark only later phases' readers: a mark
    /// of a lane already run is deferred to the next frame (and stops a
    /// debug build unless `Config::strict_phase_writes` is off). In dry
    /// mode the write is dropped.
    pub fn update<S, F>(&mut self, id: StateId<S>, write: F)
    where
        S: Send + 'static,
        F: FnOnce(&mut S, &mut Marks) + Send + 'static,
    {
        if self.charge.is_some() {
            self.nest.visits.dry_write();
        } else {
            self.queue.push(id, write);
        }
    }

    /// The node this call runs for.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }

    /// The constraints the node is measured under, on the device grid.
    #[must_use]
    pub const fn constraints(&self) -> Constraints {
        self.constraints
    }

    /// Device pixels per logical unit. Text is measured on the grid by
    /// [`Self::text`]; another leaf that must not clip rounds its size up
    /// to the grid itself.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.nest.layout.scale
    }

    /// The window's text styles, as a number no other window's has: a
    /// [`StyleId`] names one style under one number, and maybe another
    /// under another (each window declares and registers its own). A size
    /// kept across windows (a list shared by two windows' menus) keys on
    /// it with the style. Never used again in the process; 0 in a window
    /// with no text engine.
    #[must_use]
    pub fn styles_id(&self) -> u64 {
        self.nest.text.as_deref().map_or(0, |wt| wt.id)
    }

    /// Ask for the node's own Build to run again in this frame, in the next
    /// layout round (F-132), so a body can choose what it builds from the
    /// constraints it is measured under, without reading them in its
    /// Build: a container that shows another set of children at another
    /// size. True when that Build runs this frame, in the next round, and
    /// the node's Measure right after it, before Place and Paint, unless
    /// the node is unmounted or not measured by then (an ancestor's Build
    /// removes it, or its parent no longer commits it). The size this run
    /// returns stands until then: a body that is granted can skip the
    /// children it is about to replace and return any size its
    /// constraints allow.
    ///
    /// False, and no Build listed for this frame, in exactly these cases:
    /// - in dry mode ([`Self::size_of`] below): a query asks nothing, and
    ///   the commit run asks again;
    /// - in the frame's last round ([`MAX_ROUNDS`](super::MAX_ROUNDS)):
    ///   no round follows;
    /// - when the node built twice this frame already, the most a node
    ///   builds in one frame.
    ///
    /// On a refusal, measure the children as they are built now. On the
    /// last two the node's Measure runs again next frame, if it is still
    /// measured then, under its committed constraints, where it can ask
    /// again (counted in [`Frame::deferred`](super::Frame::deferred)): the
    /// change lands a frame later. Neither can happen in a frame's first
    /// round, so a commit run's ask there is always granted, and a node
    /// refused in a commit run is refused for the rest of the frame. The
    /// rounds still end: an ask lists a Build only before the last round,
    /// and the rounds stop there. A body that asks in every Measure,
    /// whatever its Build did, keeps the window producing frames; ask only
    /// when what the Build would name differs from what it named.
    ///
    /// A body that never asks pays nothing, in instructions or in memory
    /// (the Build stamp and the ask fit in the 64 bytes a node's dry-query
    /// state took before): this is the only path to it. Asks grow a
    /// window's request list until it holds the most asks of one round,
    /// and refusals its deferred list the same way; both keep their
    /// capacity.
    #[must_use = "false: no Build runs this frame, so measure the children as they are"]
    pub fn request_build(&mut self) -> bool {
        if self.charge.is_some() {
            return false;
        }
        measure::request_build(&mut self.nest, self.node)
    }

    /// The node table: a child's kind and flags.
    #[must_use]
    pub const fn nodes(&self) -> &NodeTable {
        self.nest.table
    }

    /// The node's first child.
    #[must_use]
    pub fn first_child(&self) -> Option<NodeId> {
        self.nest.table.children(self.node)?.first()
    }

    /// The sibling after `child`.
    #[must_use]
    pub fn next_sibling(&self, child: NodeId) -> Option<NodeId> {
        self.nest.table.node(child)?.next_sibling()
    }

    /// In a debug build, panics unless `child` is the node's child: a
    /// retired id would read the entry of the node mounted in its slot.
    fn debug_child(&self, child: NodeId, what: &str) {
        debug_assert!(
            self.nest.table.node(child).and_then(NodeRef::parent) == Some(self.node),
            "{:?} read the {what} of {child:?}, which is not its child",
            self.node
        );
    }

    /// What `child` tells the node's layout ([`BuildCx::set_parent_data`]).
    #[inline]
    #[must_use]
    pub fn parent_data(&self, child: NodeId) -> ParentData {
        self.debug_child(child, "parent data");
        self.nest.entries[child.index() as usize].data
    }

    /// `child`'s node-level [`BoxProps`] ([`BoxProps::NONE`] when unboxed).
    #[inline]
    #[must_use]
    pub fn box_props(&self, child: NodeId) -> BoxProps {
        self.debug_child(child, "box props");
        self.nest
            .boxes
            .as_deref()
            .map_or(BoxProps::NONE, |b| b.props(child.index() as usize))
    }

    /// An empty spill buffer for `Flex`'s shrink pass, taken from the
    /// window's kept ones: a new one only the first time a row spills at
    /// this nesting depth, and it grows only until it holds the widest row
    /// that takes it. Give it back with [`Self::keep_shrink_spill`].
    pub(crate) fn take_shrink_spill(&mut self) -> Vec<ShrinkItem> {
        self.nest.layout.scratch.shrink.pop().unwrap_or_default()
    }

    /// Give back a buffer from [`Self::take_shrink_spill`], cleared and with
    /// its capacity kept for the next pass.
    pub(crate) fn keep_shrink_spill(&mut self, mut spill: Vec<ShrinkItem>) {
        spill.clear();
        self.nest.layout.scratch.shrink.push(spill);
    }

    /// The constraints of `child`'s last commit: `None` before its first
    /// and once unmeasured.
    ///
    /// # Panics
    ///
    /// In a debug build, when `child` is not the node's child.
    #[must_use]
    pub fn committed(&self, child: NodeId) -> Option<Constraints> {
        self.debug_child(child, "committed constraints");
        self.nest.entries[child.index() as usize].committed
    }

    /// Commit `child` under `c`, rounded to the device grid, and return
    /// its size: the committed size when `child` is clean and was last
    /// committed under the same constraints, otherwise its measure runs
    /// here. A child this run does not measure is unmeasured: size 0,
    /// with its subtree. In dry mode, [`Self::size_of`].
    ///
    /// # Panics
    ///
    /// When `child` is not the node's child, or this run measured it
    /// already (a parent measures each child once a run); in a debug
    /// build, when `c`'s min is infinite or above its max.
    // Always inline into container `measure` loops alongside `measure::commit`
    // and `Nest::hit` (measured: an out-of-line call here costs the layout
    // workloads ~2.5–3 %).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn measure(&mut self, child: NodeId, c: Constraints) -> Size {
        let (c, clean) = child_constraints!(self, child, c, "measured");
        if self.charge.is_some() {
            return self.ask(child, c);
        }
        measure::commit(&mut self.nest, self.queue, child, c, clean)
    }

    /// `child`'s size under `c`, rounded to the device grid, without
    /// committing it: its committed entry answers at its committed
    /// constraints, a repeat in this run is answered from the spare, and
    /// otherwise its measure runs in dry mode, its reads charged to this
    /// run. Ask as often as needed, but each run of the node asks again,
    /// and a two-pass parent of a two-pass parent asks exponentially often:
    /// query one level deep.
    ///
    /// # Panics
    ///
    /// When `child` is not the node's child; in a debug build, when `c`'s
    /// min is infinite or above its max.
    pub fn size_of(&mut self, child: NodeId, c: Constraints) -> Size {
        let (c, _) = child_constraints!(self, child, c, "asked the size of");
        self.ask(child, c)
    }

    /// Declare the node's first baseline, `y` from its top (rounded to the
    /// device grid at commit): a parent aligning baselines reads it
    /// ([`Self::baseline`], [`PlaceCx::baseline`]).
    pub const fn set_baseline(&mut self, y: f32) {
        self.baseline = Some(y);
    }

    /// `child`'s baseline: its committed one once this run committed it;
    /// otherwise (and always in dry mode, which commits nothing) as its
    /// last answer here gave it when `child` is the child last asked
    /// about; its committed one otherwise.
    ///
    /// # Panics
    ///
    /// In a debug build, when `child` is not the node's child.
    #[must_use]
    pub fn baseline(&self, child: NodeId) -> Option<f32> {
        self.debug_child(child, "baseline");
        let entry = &self.nest.entries[child.index() as usize];
        match self.last {
            Some((last, baseline))
                if last == child
                    && (self.charge.is_some() || entry.run != self.nest.layout.run) =>
            {
                baseline
            }
            _ => measure::decode_baseline(entry.baseline),
        }
    }

    // Out of line: a commit's path stays as short as before dry queries.
    #[inline(never)]
    fn ask(&mut self, child: NodeId, c: Constraints) -> Size {
        let charge = self.charge.unwrap_or(Charge {
            node: self.node,
            level: self.nest.level - 1,
        });
        let (size, baseline) = measure::query(&mut self.nest, self.queue, charge, child, c);
        self.last = Some((child, baseline));
        size
    }

    /// `text` in the style `style`, shaped by the window's engine at the
    /// device scale and at the node's maximum width in whole device pixels
    /// ([`text_px`]): its size and baselines in logical units on the grid.
    /// Paint shapes at the same pixels
    /// ([`PaintCx::text_width_px`]), so the shape Measure made is the one it
    /// draws. The style decides what the width does: wrapping text breaks
    /// at it, a single line is cut to it and ends in an ellipsis (the
    /// default overflow), and a single line in
    /// [`TextOverflow::Visible`](kui_text::TextOverflow::Visible) ignores
    /// it.
    ///
    /// Empty text is one line high with the style's baseline, so a label
    /// that turns empty keeps its row. The verb declares no baseline: a
    /// one-string leaf writes
    /// `if let Some(y) = size.first_baseline { cx.set_baseline(y) }`.
    ///
    /// A hit allocates nothing; a new string, or a width not seen, shapes
    /// once (in dry mode too: a shape does not depend on what the cache
    /// holds). When the node's pixel width changes, its Paint runs even at
    /// an unchanged size (if it declared a segment, as a label that draws
    /// its text does), since its lines may break otherwise.
    ///
    /// An unknown style, or a window with no text engine, measures
    /// [`TextSize::NONE`] and is counted
    /// ([`TextEngine::unknown_styles`](kui_text::TextEngine::unknown_styles),
    /// [`Phases::textless_measures`](super::Phases::textless_measures)); a
    /// debug build stops at it.
    // Always inline: extra widget callers can tip thin LTO into out-of-lining
    // `MeasureCx::text` (+21 instr/label on `core/layout_text_resize_seen_1k`).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn text(&mut self, text: &str, style: StyleId) -> TextSize {
        self.measure_text_at(text, style, self.constraints.max.width)
    }

    /// Measure `text` in `style` within `max_width` logical points (clamped to
    /// `self.constraints.max.width` and non-negative), for controls whose label
    /// sits inside insets or beside chrome (such as a button or toggle).
    ///
    /// Pair with [`PaintCx::text_str_within`] using the same `max_width`
    /// derived from [`PaintCx::committed_max_width`] so Paint hits Measure's
    /// shape cache entry.
    #[inline]
    pub fn text_within(&mut self, text: &str, style: StyleId, max_width: f32) -> TextSize {
        let bound = self.constraints.max.width.min(max_width.max(0.0));
        self.measure_text_at(text, style, bound)
    }

    /// Start this node's set of pinned texts: shapes the window's cache
    /// keeps however full it gets, for text a widget shapes ahead of the
    /// frames that draw it (a table's column words at each column width),
    /// so a frame that draws one after a long while shapes nothing.
    ///
    /// `sig` names the set: the caller's signature of what it pins (its
    /// words and widths); the window mixes in its scale and its numeric
    /// tables' generations. `None` when the node's held set has this
    /// signature and every pin of it held: the set is current, and the
    /// caller skips pinning. Otherwise a [`PinSet`] whose
    /// [`PinSet::text_within`] measures as [`Self::text_within`] does and,
    /// in a commit run, pins the shape; [`PinSet::finish`] then releases
    /// the node's previous set and stores `sig` if every pin held, so a
    /// refused pin (the cache keeps pins in at most a sixteenth of its
    /// slots) makes the next Measure pin again. At the set's first refusal
    /// the previous set is released at once and the pin tried again, so a
    /// set that replaces another (a scale change) needs room for one of
    /// them, not both. A set dropped unfinished stores no signature. In a
    /// dry run (a parent's query) the set measures alone: it pins,
    /// releases and stores nothing. Unmounting the node releases its pins.
    /// One pin set a node a Measure: a second, under another signature,
    /// would release the first. `None` too in a window with no text
    /// engine.
    ///
    /// Pinning is cold work (a lookup and a pin a text, and a sort of the
    /// set's pins, on a changed signature only): a current set costs a mix
    /// of four words, one bit test and a look through the pinning nodes,
    /// and lookups and hits of every text pay nothing for pins.
    #[must_use = "a set pins only through its `text_within` and stores only at its `finish`"]
    pub fn pin_set(&mut self, sig: u64) -> Option<PinSet<'_, 'a>> {
        let scale = self.nest.layout.scale;
        let wt = self.nest.text.as_deref_mut()?;
        let sig = pin_signature(sig, scale, &wt.engine);
        if wt.pin_sig(self.node) == Some(sig) {
            return None;
        }
        if self.charge.is_none() {
            wt.open_pin_set();
        }
        Some(PinSet {
            cx: self,
            sig,
            held: true,
            closed: false,
        })
    }

    /// How this run keeps the text it shapes: a commit run commits it, a
    /// dry run seeds it.
    pub(super) const fn handle_policy(&self) -> text::HandlePolicy {
        if self.charge.is_none() {
            text::HandlePolicy::Commit
        } else {
            text::HandlePolicy::DrySeed
        }
    }

    /// Compute pixel width, scale, and handle policy shared by
    /// [`Self::measure_text_at`] and [`Self::text_args_fmt`].
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn prepare_text_measure(&mut self, bound: f32) -> (Option<u32>, f32, text::HandlePolicy) {
        self.shaped = true;
        let scale = self.nest.layout.scale;
        let width = text_px(bound, scale);
        #[cfg(feature = "mutants")]
        let width = width.filter(|_| {
            !self
                .nest
                .layout
                .planted(super::LayoutMutant::TextIgnoresWidth)
        });
        let policy = if self.charge.is_none() {
            text::HandlePolicy::Commit
        } else {
            text::HandlePolicy::DrySeed
        };
        (width, scale, policy)
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn measure_text_at(&mut self, text: &str, style: StyleId, bound: f32) -> TextSize {
        let (width, scale, policy) = self.prepare_text_measure(bound);
        debug_assert!(
            self.nest.text.is_some(),
            "{:?} measured text in a window with no text engine (Config::text)",
            self.node
        );
        let Some(wt) = self.nest.text.as_deref_mut() else {
            return self.textless_measure();
        };
        let size = Self::finish_text_measure(
            self.node,
            text::measure(
                wt,
                self.node,
                &mut self.text_call,
                policy,
                text,
                style,
                width,
                scale,
            ),
            style,
        );
        #[cfg(any(test, feature = "counters"))]
        self.check_text(size.size, width);
        size
    }

    /// Count text that measured `size` at `width` whole device pixels (none:
    /// unbounded) when it is wider than them, or taller than the node's
    /// finite maximum height, in whole device pixels: in a commit run only
    /// (a dry run is a query), and not for a node squeezed to no pixels on
    /// either side, whose children Place does not count either.
    #[cfg(any(test, feature = "counters"))]
    #[inline(never)]
    fn check_text(&mut self, size: Size, width: Option<u32>) {
        if self.charge.is_some() {
            return;
        }
        let scale = self.nest.layout.scale;
        let px = |v: f32| (v * scale).round();
        let max = self.constraints.max;
        if px(max.width) <= 0.0 || px(max.height) <= 0.0 {
            return;
        }
        let wide = width.is_some_and(|w| px(size.width) > w as f32);
        let tall = max.height.is_finite() && px(size.height) > px(max.height);
        if wide || tall {
            self.nest.visits.overflow(1);
            self.nest.layout.last_overflow = Some(crate::visits::Overflow {
                node: self.node,
                site: crate::visits::OverflowSite::Text,
            });
        }
    }

    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn finish_text_measure(node: NodeId, size: Option<TextSize>, style: StyleId) -> TextSize {
        debug_assert!(
            size.is_some(),
            "{node:?} measured text in {style:?}, which the window's engine does not know",
        );
        size.unwrap_or(TextSize::NONE)
    }

    #[cold]
    #[inline(never)]
    fn textless_measure(&mut self) -> TextSize {
        self.nest.layout.textless += 1;
        TextSize::NONE
    }

    /// [`Self::text`] of `args` formatted, into bytes the window keeps: a
    /// label grows them once. Formatted on every run, as paint formats it
    /// again.
    ///
    /// # Panics
    ///
    /// When a `Display` it formats returns an error, as `format!` does.
    // Always inline (matching `Self::text`): handle/numeric checks in
    // `text::measure` otherwise tip thin LTO into out-of-lining `text_args`,
    // costing ~+60 instr/label (+2.4% on `core/layout_text_1k`) from a
    // 12-register frame and lost dead-baseline elimination.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn text_args(&mut self, args: fmt::Arguments<'_>, style: StyleId) -> TextSize {
        let literal = args.as_str();
        if literal.is_none() {
            let scratch: &mut String = &mut self.nest.layout.scratch.text;
            scratch.clear();
            fmt::Write::write_fmt(scratch, args)
                .expect("a Display implementation returned an error");
        }
        let (width, scale, policy) = self.prepare_text_measure(self.constraints.max.width);
        debug_assert!(
            self.nest.text.is_some(),
            "{:?} measured text in a window with no text engine (Config::text)",
            self.node
        );
        let Some(wt) = self.nest.text.as_deref_mut() else {
            return self.textless_measure();
        };
        let text = literal.unwrap_or(self.nest.layout.scratch.text.as_str());
        let size = Self::finish_text_measure(
            self.node,
            text::measure(
                wt,
                self.node,
                &mut self.text_call,
                policy,
                text,
                style,
                width,
                scale,
            ),
            style,
        );
        #[cfg(any(test, feature = "counters"))]
        self.check_text(size.size, width);
        size
    }

    /// Measure `v` formatted as a numeric value in `style` at the window's
    /// scale: uses TL4's [`NumericFace`](kui_text::NumericFace) table (0
    /// shapes, 0 allocations, 0 atomics once landed, with 1x integer digit
    /// pitch when `scale < 1.5 && font_size * scale <= 24`) and falls back to
    /// unbounded shaping (`max_width = None`) before the table lands, for a
    /// non-numeric/wrapping style, or for a rejected byte — matching
    /// [`PaintCx::numeric`].
    ///
    /// An unknown style, or a window with no text engine, measures
    /// [`TextSize::NONE`] and is counted
    /// ([`TextEngine::unknown_styles`](kui_text::TextEngine::unknown_styles),
    /// [`Phases::textless_measures`](super::Phases::textless_measures)); a
    /// debug build stops at it.
    #[inline(never)]
    pub fn numeric(&mut self, v: Num, style: StyleId) -> TextSize {
        let scale = self.nest.layout.scale;
        let policy = if self.charge.is_none() {
            text::HandlePolicy::Commit
        } else {
            text::HandlePolicy::DrySeed
        };
        debug_assert!(
            self.nest.text.is_some(),
            "{:?} measured numeric text in a window with no text engine (Config::text)",
            self.node
        );
        let Some(wt) = self.nest.text.as_deref_mut() else {
            self.nest.layout.textless += 1;
            return TextSize::NONE;
        };
        let buf = v.format();
        let size = text::measure(
            wt,
            self.node,
            &mut self.text_call,
            policy,
            buf.as_str(),
            style,
            None,
            scale,
        );
        debug_assert!(
            size.is_some(),
            "{:?} measured numeric text in {style:?}, which the window's engine does not know",
            self.node
        );
        let size = size.unwrap_or(TextSize::NONE);
        // A number is shaped unbounded: it overflows when it is wider than
        // the node's own maximum width.
        #[cfg(any(test, feature = "counters"))]
        self.check_text(size.size, text_px(self.constraints.max.width, scale));
        size
    }

    /// The stack rule, every body's default measure: each child is
    /// measured under the loosened constraints, and the size is the
    /// largest child's on each side, constrained (`min` with no child).
    pub fn stack(&mut self) -> Size {
        let loose = self.constraints.loosen();
        let mut size = Size::ZERO;
        let mut child = self.first_child();
        while let Some(at) = child {
            let measured = self.measure(at, loose);
            size = Size::new(
                size.width.max(measured.width),
                size.height.max(measured.height),
            );
            child = self.next_sibling(at);
        }
        self.constraints.constrain(size)
    }
}

/// Place's writer: the node's size, its children's committed sizes and
/// offsets, and queued writes.
pub struct PlaceCx<'a> {
    pub(crate) node: NodeId,
    pub(crate) queue: &'a mut Queue,
    pub(crate) table: &'a NodeTable,
    pub(crate) rects: &'a mut [[f32; 4]],
    pub(crate) entries: &'a mut [Entry],
    pub(crate) boxes: Option<&'a measure::BoxStore>,
    pub(crate) moved: &'a mut Vec<NodeId>,
    pub(crate) paint_moved: &'a mut Vec<NodeId>,
    pub(crate) visits: &'a mut Visits,
    pub(crate) scale: f32,
    pub(crate) frame: u32,
    /// Children this Place put outside the node's box, counted when it
    /// returns (`Visits::overflows`).
    #[cfg(any(test, feature = "counters"))]
    pub(crate) overflowed: u32,
    /// The node scrolls its children ([`Self::scrolls`]).
    #[cfg(any(test, feature = "counters"))]
    pub(crate) scrolls: bool,
}

impl PlaceCx<'_> {
    update!();

    /// Say that the node scrolls its children, so a child larger than it,
    /// or placed past its edge, is content to scroll to, not an overflow
    /// (`Visits::overflows`): its placements in this Place are not
    /// counted, whether it says so before or after it places them. A
    /// scroll port calls it; a node that only clips does not, since what a
    /// clip cuts did not fit. Without the `counters` feature it does
    /// nothing.
    #[inline]
    pub const fn scrolls(&mut self) {
        #[cfg(any(test, feature = "counters"))]
        {
            self.scrolls = true;
        }
    }

    /// Count `child` (at `index`, placed at `x`, `y` on the grid) when it
    /// has area and its box is not inside the node's, in whole device
    /// pixels: offsets and committed sizes are on the grid already, so a
    /// box that fits in device pixels never counts from rounding.
    #[cfg(any(test, feature = "counters"))]
    fn check_overflow(&mut self, index: usize, x: f32, y: f32) {
        let px = |v: f32| (v * self.scale).round();
        let [_, _, w, h] = self.rects[index];
        let (w, h) = (px(w), px(h));
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let [_, _, width, height] = self.rects[self.node.index() as usize];
        let (x, y) = (px(x), px(y));
        if x < 0.0 || y < 0.0 || x + w > px(width) || y + h > px(height) {
            self.overflowed += 1;
        }
    }

    /// The node's committed size.
    #[must_use]
    pub fn size(&self) -> Size {
        measure::rect_size(&self.rects[self.node.index() as usize])
    }

    /// `child`'s committed size (0 when unmeasured).
    ///
    /// # Panics
    ///
    /// When `child` is not the node's child.
    #[must_use]
    pub fn child_size(&self, child: NodeId) -> Size {
        self.check_child(child, "read the size of");
        measure::rect_size(&self.rects[child.index() as usize])
    }

    /// `child`'s committed baseline from its top (`None`: it declared
    /// none, or is unmeasured).
    ///
    /// # Panics
    ///
    /// When `child` is not the node's child.
    #[must_use]
    pub fn baseline(&self, child: NodeId) -> Option<f32> {
        self.check_child(child, "read the baseline of");
        measure::decode_baseline(self.entries[child.index() as usize].baseline)
    }

    /// Device pixels per logical unit.
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// What `child` tells the node's layout ([`BuildCx::set_parent_data`]).
    #[inline]
    pub fn parent_data(&self, child: NodeId) -> ParentData {
        debug_assert!(
            self.table.node(child).and_then(NodeRef::parent) == Some(self.node),
            "{:?} read the parent data of {child:?}, which is not its child",
            self.node
        );
        self.entries[child.index() as usize].data
    }

    /// `child`'s node-level [`BoxProps`] ([`BoxProps::NONE`] when unboxed).
    #[inline]
    #[must_use]
    pub fn box_props(&self, child: NodeId) -> BoxProps {
        debug_assert!(
            self.table.node(child).and_then(NodeRef::parent) == Some(self.node),
            "{:?} read the box props of {child:?}, which is not its child",
            self.node
        );
        self.boxes
            .map_or(BoxProps::NONE, |b| b.props(child.index() as usize))
    }

    /// The node's first child.
    #[must_use]
    pub fn first_child(&self) -> Option<NodeId> {
        self.table.children(self.node)?.first()
    }

    /// The sibling after `child`.
    #[must_use]
    pub fn next_sibling(&self, child: NodeId) -> Option<NodeId> {
        self.table.node(child)?.next_sibling()
    }

    /// Put `child`'s origin at (`x`, `y`) from the node's, rounded to the
    /// device grid. An offset change lists `child` in
    /// [`super::Phases::moved`] and marks nothing: paint is local. An
    /// unmeasured child is not placed: it keeps its rect.
    ///
    /// # Panics
    ///
    /// When `child` is not the node's child; in a debug build, when an
    /// offset is not finite (a release build takes 0).
    pub fn place(&mut self, child: NodeId, x: f32, y: f32) {
        self.check_child(child, "placed");
        let i = child.index() as usize;
        if self.entries[i].committed.is_none() {
            return;
        }
        debug_assert!(
            x.is_finite() && y.is_finite(),
            "{:?} placed {child:?} at ({x}, {y}): an offset must be finite",
            self.node
        );
        let finite = |v: f32| {
            if v.is_finite() {
                snap(v, self.scale)
            } else {
                0.0
            }
        };
        let (x, y) = (finite(x), finite(y));
        self.visits.placement();
        #[cfg(any(test, feature = "counters"))]
        self.check_overflow(i, x, y);
        let rect = &mut self.rects[i];
        if rect[0] != x || rect[1] != y {
            rect[0] = x;
            rect[1] = y;
            self.list_move(child);
        }
    }

    /// List `child`'s move, once a frame: in the frame's moves, and for
    /// Paint when it paints or holds a node that does. Out of line: an
    /// unmoved child, a layout's common case, keeps none of it live, so
    /// `place` saves fewer registers.
    #[inline(never)]
    fn list_move(&mut self, child: NodeId) {
        let entry = &mut self.entries[child.index() as usize];
        if entry.moved == self.frame {
            return;
        }
        entry.moved = self.frame;
        let paints = entry.paints;
        self.moved.push(child);
        if paints {
            self.paint_moved.push(child);
        }
    }

    fn check_child(&self, child: NodeId, verb: &str) {
        let parent = self.table.node(child).and_then(NodeRef::parent);
        assert!(
            parent == Some(self.node),
            "{:?} {verb} {child:?}, which is not its child",
            self.node
        );
    }
}

/// How a paint text verb bounds its text.
#[derive(Clone, Copy)]
enum Bound {
    /// A width in device pixels it is shaped at (`None`: unbounded); a
    /// table figure in a `Visible` style draws past it whole.
    Width(Option<u32>),
    /// Unbounded, in a slot of this room in points
    /// ([`PaintCx::text_str_in_slot`]).
    Slot(f32),
}

/// Paint's writer: the frame's records, and queued writes (cells only
/// Props reads).
///
/// Only a node that declared a segment
/// ([`crate::node::MountSpec::segment`]) is painted. A node mounted
/// without one never runs its `paint`: it records nothing, reads nothing
/// and queues nothing, and no message says so. A body that draws declares
/// a segment.
pub struct PaintCx<'a> {
    pub(crate) node: NodeId,
    pub(crate) queue: &'a mut Queue,
    pub(crate) scratch: &'a mut Scratch,
    pub(crate) size: Size,
    /// The node's offset in its root's units: added to every record.
    pub(crate) base: [f32; 2],
    /// The row records are drawn with: the root's origin row, or a group's.
    pub(crate) row: RowIndex,
    /// The node is a segment root.
    pub(crate) root: bool,
    /// The table, for the node's own rows: looked up only when the node
    /// asks for one (most Paints never do).
    pub(crate) table: &'a NodeTable,
    /// The call re-checks the store (`Phases::recheck_paint`).
    pub(crate) recheck: bool,
    /// Per-node text-call ordinal within this Paint run (indexes inline
    /// retained [`ShapeHandle`](kui_text::ShapeHandle) slots).
    pub(crate) text_call: u8,
    /// Every node's layout entry, for the node's committed constraints
    /// (`None`: unmeasured): looked up only when its text asks
    /// ([`Self::measured`], [`Self::text_width_px`]), so a Paint that
    /// draws no text pays nothing for it (F-335).
    pub(crate) entries: &'a [Entry],
    /// Node-level `BoxProps` storage, for inner constraints on boxed text nodes.
    pub(crate) boxes: &'a measure::BoxStore,
    pub(crate) scale: f32,
    /// The window's text engine, glyph slot cache and format scratch, bundled
    /// behind one pointer so non-text Paints pay nothing for it.
    pub(crate) text: Option<&'a mut WindowText>,
    /// The window's series ranges: looked up only when the node draws a
    /// series ([`Self::series_line`], [`Self::series_area`]).
    pub(crate) ranges: &'a mut RangeTable,
}

/// A series run's bounds: everywhere. Paint does not run when the data
/// changes, so an extent taken here would go stale; the plot row's clip
/// box is the true extent, and damage and layering cut to it.
const SERIES_BOUNDS: [f32; 4] = [-1e30, -1e30, 1e30, 1e30];

/// The widest plot box, in device pixels, a series records columns for:
/// the largest side of a texture KUI draws into on Apple GPUs (16,384;
/// other platforms may report 32,768). Any finite width gives at most
/// `ceil((16,384 + 1) / 16)` = 1,025 records, and a width that `as u32`
/// would saturate never reaches the scratch.
///
/// The series shader starts column 0 at the floor of the plot row's clip
/// box as its ancestors' clips cut it. So the cap loses nothing when the
/// box is at most 16,384 pixels wide, or when an ancestor's viewport (a
/// Scroll or a Clip) cuts it to at most that. A wider box under no such
/// ancestor is not cut, since the window root does not clip, and its
/// columns past the first 16,384 are not drawn: when its left edge is far
/// off the target, its visible part gets no chunks. The drawing thread
/// will count the chunks from the plot's resolved box, visible width and
/// an ancestor's scale included (F-1125, [`PaintCx::series_line`]).
const SERIES_MAX_PX: f32 = 16_384.0;

impl PaintCx<'_> {
    update!();

    /// The frame's sample time: when it is expected on the glass. In a
    /// frame run with no sample time (`Phases::frame`: tests and benches),
    /// the last sampled frame's (the window's base before any), and no
    /// wake fires there.
    #[must_use]
    pub fn sample_time(&self) -> FrameInstant {
        FrameInstant::from_input(self.scratch.time.sample)
    }

    /// Paint this node again in the first frame that samples at or after
    /// `at` (a past `at`: the next frame). The node declared
    /// [`NodeFlags::WAKES`] at mount; an ask from any other stops a debug
    /// build, and a release build drops it.
    ///
    /// One wake per node: the earliest ask of its latest Paint. A Paint
    /// that asks nothing clears it, so each Paint restates what it still
    /// waits for. A recheck's ask is dropped. The wake fires whatever the
    /// motion settings; a covered window, a lost device or the node out of
    /// view (hidden by its parent's Measure included) asks for no frame
    /// for it.
    #[inline]
    pub fn repaint_at(&mut self, at: FrameInstant) {
        let ns = self.scratch.time.ns(at.instant());
        self.ask(ns);
    }

    /// Paint this node again next frame: [`Self::repaint_at`] this frame's
    /// sample time.
    #[inline]
    pub fn repaint_next_frame(&mut self) {
        let ns = self.scratch.time.sample_ns();
        self.ask(ns);
    }

    /// Keep the earliest ask, `ns` from the base, for this node's store
    /// after its Paint: only a `WAKES` node's (it holds a wake entry), and
    /// none from a recheck. One table read per ask; a Paint that asks
    /// nothing pays nothing.
    fn ask(&mut self, ns: i64) {
        if self.recheck {
            return;
        }
        let wakes = self
            .table
            .node(self.node)
            .is_some_and(|node| node.flags().contains(NodeFlags::WAKES));
        if wakes {
            self.scratch.ask = self.scratch.ask.min(ns);
        } else {
            self.drop_ask();
        }
    }

    #[cold]
    #[inline(never)]
    fn drop_ask(&mut self) {
        debug_assert!(
            false,
            "{:?} asked for a Paint wake but was mounted without NodeFlags::WAKES",
            self.node
        );
        self.scratch.dropped_asks += 1;
    }

    /// UTC nanoseconds at this frame's sample, derived from the window's wall
    /// anchor (MT-D4 A5). `None` without [`NodeFlags::WALL`] (a debug build
    /// stops), with no anchor, or on an unsampled frame (Am-1).
    #[must_use]
    pub fn wall_ns(&self) -> Option<i64> {
        let wall = self
            .table
            .node(self.node)
            .is_some_and(|node| node.flags().contains(NodeFlags::WALL));
        if !wall {
            self.bad_wall_read();
            return None;
        }
        self.scratch.time.wall_ns
    }

    /// The [`FrameInstant`] the window's anchor maps `utc_ns` to; `Some`
    /// whenever [`Self::wall_ns`] is. A past target saturates to
    /// [`Self::sample_time`]. Stops a debug build without [`NodeFlags::WALL`].
    #[must_use]
    pub fn at_wall(&self, utc_ns: i64) -> Option<FrameInstant> {
        let wall = self
            .table
            .node(self.node)
            .is_some_and(|node| node.flags().contains(NodeFlags::WALL));
        if !wall {
            self.bad_wall_read();
            return None;
        }
        self.scratch.time.at_wall(utc_ns)
    }

    /// Bumped by each zone-changed fact ([`super::Phases::zone_changed`]).
    #[must_use]
    pub const fn zone_epoch(&self) -> u32 {
        self.scratch.time.zone_epoch
    }

    #[cold]
    #[inline(never)]
    fn bad_wall_read(&self) {
        debug_assert!(
            false,
            "{:?} read wall time but was mounted without NodeFlags::WALL",
            self.node
        );
    }

    /// The node's committed size, in points: its local box is from the
    /// origin to this size.
    #[must_use]
    pub const fn size(&self) -> Size {
        self.size
    }

    /// Whether this call only re-checks the node's stored records against
    /// what it paints now (a test's `recheck_paint`): it must draw as it
    /// would, and change nothing.
    #[must_use]
    pub const fn is_recheck(&self) -> bool {
        self.recheck
    }

    /// Ask for this node's `Props` to run after this Paint: in this frame
    /// when Props has not run yet, else in the next. For a body whose
    /// `Props` output follows what Paint learns, such as an overlay-band
    /// loop anchored to the node's size (`WFX2` S3): a resize re-runs
    /// Measure and Paint, not Props. A recheck's ask is dropped. The ask
    /// costs one push; a frame with none pays nothing for the hook.
    pub fn request_props(&mut self) {
        if !self.recheck {
            self.scratch.props_asks.push(self.node);
            self.queue.ask_props();
        }
    }

    /// The node's row `k`, when it has that many: a segment root draws a
    /// group with it ([`Self::group`]).
    #[must_use]
    pub fn row(&self, k: usize) -> Option<PropId> {
        self.own().get(k)
    }

    /// The node's own rows.
    fn own(&self) -> NodeRows {
        self.table
            .node(self.node)
            .map(NodeRef::rows)
            .unwrap_or_default()
    }

    fn at(&self, [x0, y0, x1, y1]: [f32; 4]) -> [f32; 4] {
        let [x, y] = self.base;
        [x0 + x, y0 + y, x1 + x, y1 + y]
    }

    /// Fill `rect` (x0, y0, x1, y1 in the node's local points) with
    /// `paint`, its edges snapped to device pixels.
    // Always inline: the hottest verb. With the scratch's record write
    // inlined into it, a plain hint left it out of line, a call per rect
    // (+17 instructions, measured with the copy-in push `Scratch::slot`
    // replaced).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub fn fill_rect(&mut self, rect: [f32; 4], paint: Paint) {
        let (rect, row) = (self.at(rect), self.row);
        let quad = self.scratch.slot();
        *quad = QuadRec::new(rect, paint, row).with_common_flags(flags::SNAP);
    }

    /// Fill `rect` with `paint`, its corners rounded by `radii`, in points
    /// ([`kui_types::CornerRadii::all`] for one radius, or a [`QuadRadii`] packed
    /// once, at compile time for a static look). Its edges snap to device
    /// pixels as [`Self::fill_rect`]'s do, so a rim or a neighbour's edge
    /// meets it on the pixel grid. A shape that moves or
    /// scales smoothly (a thumb, a knob, a dot) draws with
    /// [`Self::fill_rrect_soft`]: a snapped one steps in whole pixels, and
    /// at a fractional scale its size can change by one as it moves.
    #[inline]
    pub fn fill_rrect(&mut self, rect: [f32; 4], radii: impl Into<QuadRadii>, paint: Paint) {
        let quad = QuadRec::new(self.at(rect), paint, self.row)
            .with_quad_radii(radii.into())
            .with_common_flags(flags::SNAP);
        self.scratch.push(&quad);
    }

    /// [`Self::fill_rrect`] unsnapped: its edges stay where they fall and
    /// are anti-aliased, so it moves and scales by fractions of a pixel.
    #[inline]
    pub fn fill_rrect_soft(&mut self, rect: [f32; 4], radii: impl Into<QuadRadii>, paint: Paint) {
        let quad = QuadRec::new(self.at(rect), paint, self.row).with_quad_radii(radii.into());
        self.scratch.push(&quad);
    }

    /// [`Self::fill_rrect`] with `border` drawn inside its edge, in one
    /// record: the edges snap, and under a row of whole quarter turns the
    /// renderer rounds the border's width to whole device pixels, at least
    /// 1 (so a width animated up from 0 appears at 1 px). A translucent
    /// border shows the fill under it. A border whose width is not above 0
    /// is left out, so the record is [`Self::fill_rrect`]'s.
    #[inline]
    pub fn fill_rrect_bordered(
        &mut self,
        rect: [f32; 4],
        radii: impl Into<QuadRadii>,
        fill: Paint,
        border: Border,
    ) {
        let quad = QuadRec::new(self.at(rect), fill, self.row)
            .with_quad_radii(radii.into())
            .with_common_flags(flags::SNAP);
        let quad = if border.width > 0.0 {
            quad.with_border(border.paint, border.width)
        } else {
            quad
        };
        self.scratch.push(&quad);
    }

    /// Fill `rect` (rounded by `radii`) with a CSS linear gradient from `from`
    /// to `to` at `angle` (`0` pointing up, clockwise; a [`GradientAngle`]
    /// encodes degrees once, at compile time for a static look). The stops
    /// are mixed in linear light, as premultiplied linear colours: CSS and
    /// most design tools mix sRGB-encoded values, so a mid-gradient colour
    /// can differ slightly from theirs. Edges snap as [`Self::fill_rrect`]'s
    /// do, and square snapped gradient strips stay on the renderer's
    /// exact-run path.
    #[inline]
    pub fn fill_rrect_gradient(
        &mut self,
        rect: [f32; 4],
        radii: impl Into<QuadRadii>,
        from: Paint,
        to: Paint,
        angle: GradientAngle,
    ) {
        let quad = QuadRec::new(self.at(rect), from, self.row)
            .with_quad_radii(radii.into())
            .with_gradient_angle(to, angle)
            .with_common_flags(flags::SNAP);
        self.scratch.push(&quad);
    }

    /// [`Self::fill_rrect_gradient`] with an inset `border`, in one record. A
    /// border whose width is not above 0 is left out, matching
    /// [`Self::fill_rrect_bordered`].
    #[inline]
    pub fn fill_rrect_gradient_bordered(
        &mut self,
        rect: [f32; 4],
        radii: impl Into<QuadRadii>,
        from: Paint,
        to: Paint,
        angle: GradientAngle,
        border: Border,
    ) {
        let quad = QuadRec::new(self.at(rect), from, self.row)
            .with_quad_radii(radii.into())
            .with_gradient_angle(to, angle)
            .with_common_flags(flags::SNAP);
        let quad = if border.width > 0.0 {
            quad.with_border(border.paint, border.width)
        } else {
            quad
        };
        self.scratch.push(&quad);
    }

    /// Draw only `border`, inside the edge of `rect` rounded by `radii`:
    /// one record, a bordered fill whose fill is [`Paint::CLEAR`], snapped
    /// as [`Self::fill_rrect_bordered`]'s. A border whose width is not
    /// above 0 (NaN included) draws nothing and records nothing.
    ///
    /// A hollow ring such as a focus ring takes its gap and its width from
    /// `rect`, since the border grows inward. Soft Rubber's standalone
    /// ring, 2 pt wide and 2 pt outside a control of radius `r`, is the
    /// control's rect grown by 4 (gap plus width) with radius `r + 4`, so
    /// its inner edge has radius `r + 2`; a ring flush inside a segment is
    /// the segment's own rect and radius.
    ///
    /// A growth (gap plus width) that is not a whole number of device
    /// pixels can snap to one pixel more on some sides than on others (the
    /// 4 pt growth is whole at every quarter-step scale; a field's 3 pt
    /// growth is not). Record a ring outside a face before
    /// the face, so the face covers any overlap, and a ring inside a
    /// segment after the segment's face. The renderer shades the ring's
    /// whole rect until it has a hollow early-out, so outline a control
    /// with it, not a large panel.
    #[inline]
    pub fn stroke_rrect(&mut self, rect: [f32; 4], radii: impl Into<QuadRadii>, border: Border) {
        if border.width > 0.0 {
            self.fill_rrect_bordered(rect, radii, Paint::CLEAR, border);
        }
    }

    /// Cast `shadow` from `rect`, rounded by `radii` (in points): the box
    /// moved by its offset, grown by its spread and blurred by its sigma
    /// (one not above 0, NaN included, records 0: a hard edge), all packed
    /// in its [`kui_records::ShadowShape`]. It draws where it is recorded, so a face
    /// records its shadows first.
    /// It does not snap: a blur has no edge to put on the grid, and it can
    /// sit up to half a pixel off a snapped face, which no blur of a
    /// pixel or more shows. A ring is a bordered fill, not a hard shadow,
    /// which would not snap.
    #[inline]
    pub fn outer_shadow(&mut self, rect: [f32; 4], radii: impl Into<QuadRadii>, shadow: Shadow) {
        let [dx, dy] = shadow.shape.offset();
        let [x0, y0, x1, y1] = self.at(rect);
        let quad = QuadRec::shadow_of(
            [x0 + dx, y0 + dy, x1 + dx, y1 + dy],
            shadow.paint,
            &shadow.shape,
            self.row,
        )
        .with_quad_radii(radii.into());
        self.scratch.push(&quad);
    }

    /// Cast an inset `shadow` strictly inside `rect`, rounded by `radii` (in
    /// points): shifted by its offset, thickened inward by its spread, and
    /// blurred by its sigma (`<= 0` or NaN records `0`, drawing a crisp
    /// directional bevel catchlight). Its outer clip rect snaps to device
    /// pixels like [`Self::fill_rrect`] so it aligns cleanly inside a
    /// snapped face without half-pixel seams.
    #[inline]
    pub fn inset_shadow(&mut self, rect: [f32; 4], radii: impl Into<QuadRadii>, shadow: Shadow) {
        let quad = QuadRec::inset_shadow_of(self.at(rect), shadow.paint, &shadow.shape, self.row)
            .with_quad_radii(radii.into())
            .with_common_flags(flags::SNAP);
        self.scratch.push(&quad);
    }

    /// Cast a mirrored pair of inset shadows inside `rect` in one record:
    /// `shadow` as [`Self::inset_shadow`] casts it, and over it a second in
    /// `mirror` at the negated offset with the same sigma and spread. It
    /// draws what `inset_shadow(rect, radii, shadow)` followed by the same
    /// call at the negated offset in `mirror` draws (a neumorphic face's
    /// lift and shade), in one record and one blend.
    ///
    /// At a pixel a clip edge covers in part, the two calls' result differs
    /// slightly: each scales its shadow by the clip's coverage before its
    /// blend, while the pair scales the composite once, which is the exact
    /// coverage of the two drawn as one group.
    #[inline]
    pub fn inset_shadow_pair(
        &mut self,
        rect: [f32; 4],
        radii: impl Into<QuadRadii>,
        shadow: Shadow,
        mirror: Paint,
    ) {
        let quad = QuadRec::inset_shadow_pair_of(
            self.at(rect),
            shadow.paint,
            mirror,
            &shadow.shape,
            self.row,
        )
        .with_quad_radii(radii.into())
        .with_common_flags(flags::SNAP);
        self.scratch.push(&quad);
    }

    /// Append `record`, a kind whose extent paint gives (a glyph, a series
    /// draw), drawing within `bounds` in its row's units, grown by `pad`
    /// device pixels. The caller builds the record with the row and in the
    /// units it draws in. `pad` is the whole pad, floored at
    /// [`kui_records::AA_PAD_PX`] (the fringe), not added to it: a run of
    /// snapped records passes at least `AA_PAD_PX + SNAP_PAD_PX`, the half
    /// pixel snapping can move it included ([`kui_records::SNAP_PAD_PX`]).
    ///
    /// # Panics
    ///
    /// In a debug build, when `bounds` is not finite and ordered (x0 <= x1,
    /// y0 <= y1) or `pad` is not finite: the delta takes only such bounds,
    /// so the fault is named here rather than at publish.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "text and series draws are its callers to come")
    )]
    pub(crate) fn push_given<R: GivenBounds>(&mut self, record: &R, bounds: [f32; 4], pad: f32) {
        debug_assert!(
            bounds.iter().all(|v| v.is_finite())
                && bounds[0] <= bounds[2]
                && bounds[1] <= bounds[3]
                && pad.is_finite(),
            "{:?} drew a {:?} run within {bounds:?} padded by {pad}: the bounds must be \
             finite and ordered and the pad finite",
            self.node,
            R::KIND
        );
        self.scratch.push_given(record, bounds, pad);
    }

    /// Draw the node's series range `slot` as a line along its points,
    /// inside `plot` and mapped by it, with `stroke` (its width in points;
    /// its cap and snap do not apply) and `paint`. The points come from
    /// Props ([`PropsCx::set_points`] with the same `slot`, under the plot's
    /// row); until Props writes them the series draws nothing. The series
    /// is one run of its own: one record per 16 device-pixel columns of the
    /// plot's box, re-recorded only when the box, the scale or the style
    /// changes, never when the data does.
    ///
    /// Not yet right under a scaling ancestor; the fix (F-1125) moves the
    /// record count to the drawing thread before charts are complete.
    /// Until then the record count and the line's width follow the box at
    /// the window's scale, not an ancestor's: an ancestor row that scales
    /// the plot (a zoom container) moves and stretches its points, but its
    /// line keeps its unscaled width, and its records cover the box's
    /// first `16 * ceil((w + 1) / 16)` device columns, `w` the box's width
    /// at the window's scale. Scaled up by `s`, the series stops short of
    /// the box's right edge, by about `(s - 1) * w` columns, once `s * w`
    /// passes that count: from `s` = 1.04 for a 400-column box, and below
    /// 1 + 16 / `w` for any box. Scaled down, the extra records draw
    /// nothing.
    ///
    /// # Panics
    ///
    /// In a debug build, when the node has no row `plot.row`, or when the
    /// range `slot` was made under another plot row the node still has (by
    /// Props or by an earlier Paint): one range draws under one plot row. A
    /// release build draws nothing and counts it ([`RangeStats::misuse`]).
    /// Also in a debug build, at the end of the frame
    /// ([`super::Phases::frame`]) and not in this call, when the points are
    /// too dense for the plot's pixel columns: when
    /// [`kui_records::SeriesDrawRec::COLUMN_SEGMENTS`] points in a row lie
    /// within one column's reach (the line's width plus 4 pixels), a column
    /// may stop reading before the segments it needs. The series is judged
    /// as the frame shows it: by the widest line Paint draws of it, by the
    /// points and the plot's x scale the frame's Props leave, and only
    /// while Paint draws it. A
    /// release build counts it ([`RangeStats::dense`]) and draws the ink
    /// of the segments each column reads (F-1300 is the fix). A series
    /// thinned to 4 points a pixel is far from it.
    pub fn series_line(&mut self, plot: Plot, slot: u8, stroke: Stroke, paint: Paint) {
        let width = stroke.width * self.scale;
        let Some((range, row, chunks)) = self.series_at(plot, slot, width) else {
            return;
        };
        let draw = SeriesDrawRec::line(range, 0, paint, width, row).with_dash(stroke.dash.id());
        self.scratch
            .push_series(&draw, chunks, SERIES_BOUNDS, draw.width * 0.5);
    }

    /// Draw the node's series range `slot` as an area: filled between its
    /// points and `area`'s baseline, with its line on top when it has one,
    /// in one record and one blend. Otherwise as [`Self::series_line`],
    /// its limits under a scaling ancestor too.
    ///
    /// # Panics
    ///
    /// As [`Self::series_line`]'s; with no line, a column's reach is 4
    /// pixels.
    pub fn series_area(&mut self, plot: Plot, slot: u8, area: Area) {
        let width = area
            .line
            .map_or(0.0, |(stroke, _)| stroke.width * self.scale);
        let Some((range, row, chunks)) = self.series_at(plot, slot, width) else {
            return;
        };
        let mut draw = SeriesDrawRec::area(range, 0, area.fill, area.baseline, row);
        if let Some((_, paint)) = area.line {
            draw = draw.with_line(paint, width);
        }
        self.scratch
            .push_series(&draw, chunks, SERIES_BOUNDS, draw.width * 0.5);
    }

    /// A series' range index, plot row and chunk count: `ceil((w + 1) /
    /// 16)` for a box `w` device pixels wide (its first column is the
    /// floor of its left edge, so a fractional box reaches one column
    /// more), `w` at most [`SERIES_MAX_PX`]. `None` when the node has no
    /// such row (counted), when the range was made under another plot row
    /// the node still has (counted), or when the box is empty or not
    /// finite. `width`: the line's width in device pixels (0 with none),
    /// for the density check ([`RangeStats::dense`]).
    fn series_at(&mut self, plot: Plot, slot: u8, width: f32) -> Option<(u32, RowIndex, u32)> {
        let own = self.own();
        let Some(id) = own.get(plot.row) else {
            if !self.recheck {
                self.ranges.misuse(self.node, Misuse::NoRow);
            }
            return None;
        };
        let columns = (plot.rect[2] - plot.rect[0]) * self.scale;
        if !(columns > 0.0 && columns.is_finite()) {
            return None;
        }
        let chunks = ((columns.min(SERIES_MAX_PX) + 1.0) / 16.0).ceil() as u32;
        let reach = column_reach(width, self.scale);
        let range = self
            .ranges
            .paint_id(self.node, own, slot, id, !self.recheck, reach)?;
        let row = RowIndex::new(id.index()).expect("row indices are below 2^24");
        Some((range.index(), row, chunks))
    }

    /// Draw a line from `a` to `b` (local points), `width` points wide.
    /// Under a row of whole quarter turns, a line horizontal or vertical
    /// on the device snaps: its width rounds to whole pixels (at least 1,
    /// so a width animated up from 0 appears at 1 px), its ends go to
    /// pixel edges, and its centre goes to the centre of the pixel that
    /// holds it (an odd width) or to the nearest pixel edge (an even one).
    /// So when a node's bottom edge is on a pixel edge, a line at `y` = its
    /// height draws its lower half below the node (an odd width half a
    /// pixel more), and a divider at `height - width / 2` sits flush
    /// inside. Other lines are not moved.
    #[inline]
    pub fn draw_line(&mut self, a: [f32; 2], b: [f32; 2], width: f32, paint: Paint) {
        let line = self.line(a, b, width, paint).with_common_flags(flags::SNAP);
        *self.scratch.slot() = line;
    }

    /// Draw a line from `a` to `b` (local points) one device pixel wide at
    /// every scale, for dividers and grid lines; it snaps as
    /// [`Self::draw_line`]'s lines do, so it covers the pixel row (or
    /// column) that holds its coordinate. When a node's bottom edge is on
    /// a pixel edge, a hairline at `y` = its height draws the row below
    /// the node, and a divider at `height - 0.25` draws the edge's last
    /// pixel row at every scale up to 4.
    #[inline]
    pub fn draw_hairline(&mut self, a: [f32; 2], b: [f32; 2], paint: Paint) {
        let line = self
            .line(a, b, 1.0, paint)
            .with_common_flags(flags::SNAP | flags::PIXEL_FIXED);
        *self.scratch.slot() = line;
    }

    /// Draw a line from `a` to `b` (local points) with `stroke`: its
    /// width, its caps (on each dash too), a built-in dash pattern, and
    /// whether it snaps as [`Self::draw_line`]'s lines do. A line with
    /// `a == b` draws its cap's shape: nothing with butt caps, a square or
    /// a disc otherwise. [`Stroke::new`]'s line is [`Self::draw_line`]'s.
    #[inline]
    pub fn stroke_line(&mut self, a: [f32; 2], b: [f32; 2], stroke: Stroke, paint: Paint) {
        let line = self
            .line(a, b, stroke.width, paint)
            .with_cap(stroke.cap)
            .with_dash(stroke.dash.id())
            .with_common_flags(stroke.flags());
        *self.scratch.slot() = line;
    }

    fn line(&self, a: [f32; 2], b: [f32; 2], width: f32, paint: Paint) -> LineRec {
        let [x, y] = self.base;
        LineRec::new(
            [a[0] + x, a[1] + y],
            [b[0] + x, b[1] + y],
            width,
            paint,
            self.row,
        )
    }

    /// Draw `f`'s records with `row`, one of the node's own rows, in that
    /// row's units: Props gives the row its transform, parented to the
    /// node's origin row ([`PropsCx::origin_row`]). Only a segment root
    /// has an origin row, so only a root draws groups. A release build
    /// draws a group off a root or with another's row as the node's other
    /// records, and counts it ([`crate::paint::PaintStats::bad_groups`]).
    ///
    /// # Panics
    ///
    /// In a debug build, when the node is no segment root or `row` is not
    /// one of its rows.
    pub fn group(&mut self, row: PropId, f: impl FnOnce(&mut Self)) {
        debug_assert!(
            self.root,
            "{:?} draws a group but is no segment root: mount it with \
             `SegmentSpec {{ root: true, .. }}`",
            self.node
        );
        let mine = self.own().iter().any(|own| own == row);
        debug_assert!(
            mine,
            "{:?} draws a group with {row:?}, which is not one of its rows",
            self.node
        );
        if !(self.root && mine) {
            if !self.recheck {
                self.scratch.bad_groups += 1;
            }
            f(self);
            return;
        }
        let (base, outer) = (self.base, self.row);
        self.base = [0.0; 2];
        self.row = RowIndex::new(row.index()).expect("row indices are below 2^24");
        f(self);
        self.base = base;
        self.row = outer;
    }

    /// Draw `args` formatted in `style`, anchored at `at` (local points) by
    /// `align` and tinted with `paint`.
    ///
    /// Formats into the window's reusable scratch buffer (zero allocations on
    /// steady frames when the text is cached), shapes at the node's committed
    /// max width in whole device pixels ([`Self::text_width_px`]) so it hits
    /// Measure's shape, assigns each displayed glyph a window slot, and pushes
    /// one snapped glyph run with [`ShapedText::ink`](kui_text::ShapedText::ink)
    /// bounds padded by [`AA_PAD_PX`] + [`SNAP_PAD_PX`].
    ///
    /// A style's `decoration` is drawn in `paint` and the text's row, per
    /// displayed line: for an underline one line record per piece between
    /// the ink cuts of descenders
    /// ([`TextEngine::decorated`](kui_text::TextEngine::decorated)), its
    /// cuts keeping it off their ink, then one for a strikethrough, both
    /// pushed before the glyphs. The style's
    /// [`DecorationGeometry`](kui_text::DecorationGeometry) places both from
    /// the line's whole-pixel baseline. A figure drawn from its numeric
    /// table draws them alike, its underline cut where the same text shaped
    /// cuts it
    /// ([`TextEngine::numeric_underline_cuts`](kui_text::TextEngine::numeric_underline_cuts)).
    ///
    /// Unmeasured nodes, empty strings, and blank text with no inked glyphs
    /// draw nothing, decorations included. `TextStyle::color` and `align` are
    /// ignored: tint comes from `paint`, anchor alignment from `align`. An
    /// unknown style or a window with no text engine
    /// draws nothing and counts
    /// ([`TextEngine::unknown_styles`](kui_text::TextEngine::unknown_styles),
    /// [`Phases::textless_paints`](super::Phases::textless_paints)); a debug
    /// build stops at it.
    ///
    /// # Panics
    ///
    /// When a `Display` implementation returns an error (as `format!` does), or
    /// in a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    pub fn text(
        &mut self,
        at: [f32; 2],
        args: fmt::Arguments<'_>,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        if !self.measured() {
            return;
        }
        if let Some(s) = args.as_str() {
            self.text_str(at, s, style, align, paint);
            return;
        }
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return;
        };
        let mut scratch = std::mem::take(&mut wt.scratch);
        scratch.clear();
        fmt::Write::write_fmt(&mut scratch, args)
            .expect("a Display implementation returned an error");
        self.text_str(at, &scratch, style, align, paint);
        if let Some(wt) = self.text.as_deref_mut() {
            if scratch.capacity() > 4096 {
                scratch = String::with_capacity(256);
            }
            wt.scratch = scratch;
        }
    }

    /// [`Self::text`] for a string slice (no formatting).
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    pub fn text_str(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        self.text_str_within(at, text, style, f32::INFINITY, align, paint);
    }

    /// [`Self::text_str`] bounded to `max_width` logical points (clamped to
    /// [`Self::committed_max_width`] and non-negative), matching
    /// [`MeasureCx::text_within`] so Paint hits Measure's shape cache entry
    /// (and routes eligible single-line numeric styles through TL4's landed
    /// [`NumericFace`](kui_text::NumericFace) table with zero shapes when the
    /// placed figure fits within `max_width`, or draws past it whole: a
    /// [`TextOverflow::Visible`] style).
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    pub fn text_str_within(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        max_width: f32,
        align: Align2,
        paint: Paint,
    ) {
        if !self.measured() || text.is_empty() {
            return;
        }
        debug_assert!(
            at[0].is_finite() && at[1].is_finite(),
            "{:?} drew text at {at:?}: coordinates must be finite",
            self.node
        );
        let bound = self.committed_max_width().min(max_width.max(0.0));
        let max_px = text_px(bound, self.scale);
        self.text_str_with_width(at, text, style, Bound::Width(max_px), align, paint);
    }

    /// [`Self::text_str`] with no width bound, as [`Self::numeric`] draws:
    /// never cut or wrapped for width (an ellipsizing style does not cut
    /// it, a wrapping one keeps it on its lines), whatever the parent's
    /// width, so a text wider than its box draws past it whole. For a text
    /// whose room the layout already holds (a `Label::fixed_chars` slot's
    /// overflow mark; its values draw through [`Self::text_str_in_slot`]);
    /// an eligible single-line numeric style places it from the
    /// [`NumericFace`](kui_text::NumericFace) table with zero shapes,
    /// however narrow the box. Its Measure counterpart is
    /// [`MeasureCx::numeric`], unbounded too, for an ASCII text of up to
    /// [`MAX_NUM_BYTES`] bytes (a [`Num`]): a text it shapes is the shape
    /// this draws. A text measured with [`MeasureCx::text`] under a width
    /// bound is another shape-cache entry, shaped again on first draw.
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    pub fn text_str_unbounded(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        align: Align2,
        paint: Paint,
    ) {
        if !self.measured() || text.is_empty() {
            return;
        }
        debug_assert!(
            at[0].is_finite() && at[1].is_finite(),
            "{:?} drew text at {at:?}: coordinates must be finite",
            self.node
        );
        self.text_str_with_width(at, text, style, Bound::Width(None), align, paint);
    }

    /// [`Self::text_str_unbounded`] for a value in one slot `room` points
    /// wide (a `Label::fixed_chars` or `Label::fixed_like` slot), fitted by
    /// its width when the [`NumericFace`](kui_text::NumericFace) table
    /// places it: a value placed wider than `room` draws nothing and returns
    /// `false`, so its caller draws its overflow mark instead of a figure
    /// that spills past the slot. Every other text draws, unbounded, and
    /// returns `true`: a value within `room` (whole even past a narrower
    /// box), and a text the table does not place (a letter, a wrapping
    /// style, a table not landed yet), whose width needs a shape, so its
    /// caller's count of characters decides its fit.
    ///
    /// `room` is one slot's, not the node's: the width the caller's Measure
    /// reserved for the slot (`Label` passes the wider of its box and the
    /// width it reserved: its template's, placed from the table as this
    /// verb places the value, or its overflow mark's when wider). The
    /// node's box plays no part, so a node that draws several slots passes
    /// each its own room. The room comes back from points to whole device
    /// pixels (rounded, as the table's widths are whole pixels), so a room
    /// Measure made from a placement holds that placement. A negative or NaN
    /// room is `0`.
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    #[must_use = "`false` drew nothing: the caller draws its overflow mark"]
    pub fn text_str_in_slot(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        room: f32,
        align: Align2,
        paint: Paint,
    ) -> bool {
        if !self.measured() || text.is_empty() {
            return true;
        }
        debug_assert!(
            at[0].is_finite() && at[1].is_finite(),
            "{:?} drew text at {at:?}: coordinates must be finite",
            self.node
        );
        self.text_str_with_width(at, text, style, Bound::Slot(room.max(0.0)), align, paint)
    }

    /// Draw `v` formatted in `style`, anchored at `at` (local points) by
    /// `align` and tinted with `paint`.
    ///
    /// Formats into a fixed-capacity stack buffer (zero heap allocations) and,
    /// once `style`'s TL4 [`NumericFace`](kui_text::NumericFace) table has
    /// landed, places glyphs directly from the table with zero shapes, zero
    /// allocations, zero locks, zero clocks, and zero atomics per changed
    /// value. At `scale < 1.5 && font_size * scale <= 24`, glyph advances snap
    /// to whole device pixels for uniform 1x digit pitch and a single raster
    /// per digit; at `1.5x` and above (or above 24 px), placement matches
    /// unbounded [`Self::text_str`] bit-for-bit.
    ///
    /// Run bounds use the measured raster ink envelope across the numeric
    /// face's accepted alphabet so equal-width digit ticks keep identical
    /// bounds (`same_shape`). Before the table lands, for non-numeric or
    /// wrapping styles, or for a rejected byte, falls back to unbounded
    /// shaping (`max_width = None`), matching [`MeasureCx::numeric`].
    ///
    /// # Panics
    ///
    /// In a debug build when `at` is non-finite, the window has no text engine,
    /// or `style` is unknown.
    #[inline(never)]
    pub fn numeric(&mut self, at: [f32; 2], v: Num, style: StyleId, align: Align2, paint: Paint) {
        if !self.measured() {
            return;
        }
        debug_assert!(
            at[0].is_finite() && at[1].is_finite(),
            "{:?} drew numeric text at {at:?}: coordinates must be finite",
            self.node
        );
        let buf = v.format();
        if buf.is_empty() {
            return;
        }
        self.text_str_with_width(at, buf.as_str(), style, Bound::Width(None), align, paint);
    }

    /// Emit `bytes` directly from `style`'s landed numeric table when eligible
    /// and within `bound` (a width: a `Visible` style draws past it from the
    /// table, and only an ellipsizing one falls back; a slot: a figure wider
    /// than its room is `Handled(false)`, drawn nothing).
    /// Records `(self.node, style)` in `WindowText::numeric_waiters` (when
    /// not rechecking) if an eligible style's table has not yet landed.
    ///
    /// A decorated style's figures are drawn by the `DECORATED` copy,
    /// reached through [`Self::try_emit_numeric_decorated`], with their
    /// lines around their glyph run: the plain copy only tests the style's
    /// decoration, so figures pay nothing for lines they do not draw.
    #[inline(never)]
    fn try_emit_numeric<const DECORATED: bool>(
        &mut self,
        at: [f32; 2],
        bytes: &[u8],
        style: StyleId,
        bound: Bound,
        align: Align2,
        paint: Paint,
    ) -> text::NumericOutcome<bool> {
        let scale = self.scale;
        let base = self.base;
        let row = self.row;
        let recheck = self.recheck;
        let node = self.node;
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return text::NumericOutcome::Handled(true);
        };
        let (text_style, table) = match text::resolve_numeric(&wt.engine, style) {
            text::NumericStyle::Unknown => return text::NumericOutcome::UnknownStyle,
            text::NumericStyle::Ineligible => return text::NumericOutcome::Fallback,
            text::NumericStyle::Pending => {
                if !recheck {
                    wt.record_numeric_waiter(node);
                }
                return text::NumericOutcome::Fallback;
            }
            text::NumericStyle::Ready(text_style, table) => (text_style, table),
        };
        if !DECORATED && text_style.decoration != TextDecoration::NONE {
            return self.try_emit_numeric_decorated(at, bytes, style, bound, align, paint);
        }
        if table.accepted == 0 || bytes.len() > MAX_NUM_BYTES {
            return text::NumericOutcome::Fallback;
        }
        if bytes.is_empty() {
            return text::NumericOutcome::Handled(true);
        }
        let mut placed = [GlyphPlace::default(); MAX_NUM_BYTES];
        let Some(info) = text::place_numeric(table, bytes, text_style, scale, &mut placed) else {
            return text::NumericOutcome::Fallback;
        };
        let decoration = text_style.decoration;
        match bound {
            // A `Visible` figure draws whole past its box, from the table;
            // only an ellipsizing one too wide for it falls back to be cut.
            Bound::Width(limit_px) => {
                if text_style.shape.overflow == TextOverflow::Ellipsis
                    && limit_px.is_some_and(|limit| info.width_px > limit as f32)
                {
                    return text::NumericOutcome::Fallback;
                }
            }
            // A figure wider than its slot's room would spill into its
            // neighbour, so its slot's mark draws instead. The room is whole
            // pixels, as the table's widths are: it came back from points,
            // where a pixel width can pick up a rounding error.
            Bound::Slot(room) => {
                if info.width_px > (room * scale).round() {
                    return text::NumericOutcome::Handled(false);
                }
            }
        }
        // Blanks draw nothing: spaces and the no-break spaces' codes.
        if (bytes.iter())
            .all(|&b| matches!(b, b' ' | kui_locale::codes::NBSP | kui_locale::codes::NNBSP))
        {
            return text::NumericOutcome::Handled(true);
        }
        let Some(envelope) = WindowText::numeric_ink_envelope_in(
            &wt.fonts,
            &mut wt.numeric_ink,
            style,
            table,
            info.device_size,
            scale,
        ) else {
            return text::NumericOutcome::Handled(true);
        };
        let origin_px = anchor_origin_px(base, at, [info.width_px, info.height_px], align, scale);
        let mut positions = [[0_i32; 2]; MAX_NUM_BYTES];
        let mut assigned = [SlotRef::NULL; MAX_NUM_BYTES];
        let mut span = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
        let slots = &mut wt.slots;
        for ((place, pos_out), slot_out) in placed[..info.len]
            .iter()
            .zip(&mut positions[..info.len])
            .zip(&mut assigned[..info.len])
        {
            let (key, [gx, gy]) = table.locate(place, info.device_size, scale, info.line_y);
            *slot_out = if recheck {
                slots.lookup_readonly(key)
            } else {
                slots.slot(key)
            };
            *pos_out = [gx, gy];
            span[0] = span[0].min(gx);
            span[1] = span[1].min(gy);
            span[2] = span[2].max(gx);
            span[3] = span[3].max(gy);
        }
        let bounds = [
            (origin_px[0] + span[0] + envelope[0]) as f32 / scale,
            (origin_px[1] + span[1] + envelope[1]) as f32 / scale,
            (origin_px[0] + span[2] + envelope[2]) as f32 / scale,
            (origin_px[1] + span[3] + envelope[3]) as f32 / scale,
        ];
        let glyphs =
            positions[..info.len]
                .iter()
                .zip(&assigned[..info.len])
                .map(|(&[gx, gy], &slot)| {
                    let origin = [
                        (origin_px[0] + gx) as f32 / scale,
                        (origin_px[1] + gy) as f32 / scale,
                    ];
                    GlyphRec::new(origin, slot, paint, row).with_common_flags(flags::SNAP)
                });
        // The lines go before the glyphs, as a shaped run's do, so stacked
        // decorated figures keep to the layers their glyphs take.
        let line_y = info.line_y as i32;
        if DECORATED && decoration.underline {
            let figure = (bytes, &placed[..info.len], info.device_size, info.line_y);
            self.decorate_numeric(style, Some(figure), origin_px, info.right_px, line_y, paint);
        }
        if DECORATED && decoration.strikethrough {
            self.decorate_numeric(style, None, origin_px, info.right_px, line_y, paint);
        }
        // Digits never come from a colour face: the plain glyph pipeline.
        self.scratch.push_glyph_run(
            row,
            bounds,
            AA_PAD_PX + SNAP_PAD_PX,
            info.len,
            glyphs,
            Run::SLIM,
        );
        text::NumericOutcome::Handled(true)
    }

    /// [`Self::try_emit_numeric`] for a decorated style.
    #[cold]
    #[inline(never)]
    fn try_emit_numeric_decorated(
        &mut self,
        at: [f32; 2],
        bytes: &[u8],
        style: StyleId,
        bound: Bound,
        align: Align2,
        paint: Paint,
    ) -> text::NumericOutcome<bool> {
        self.try_emit_numeric::<true>(at, bytes, style, bound, align, paint)
    }

    /// Draw `text` within `bound`: `false` only for a table figure too wide
    /// for its slot, which draws nothing.
    fn text_str_with_width(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        bound: Bound,
        align: Align2,
        paint: Paint,
    ) -> bool {
        if let Some(numeric) = self.text.as_deref().and_then(|wt| wt.apart(style)) {
            // The pre-filter passes numeric and decorated styles; the
            // numeric bit tells them apart, so a decorated style that is
            // not numeric goes straight to its lines (F-738 R2).
            if numeric {
                match self.try_emit_numeric::<false>(
                    at,
                    text.as_bytes(),
                    style,
                    bound,
                    align,
                    paint,
                ) {
                    text::NumericOutcome::Handled(drawn) => return drawn,
                    text::NumericOutcome::UnknownStyle => {
                        debug_assert!(
                            false,
                            "{:?} drew text in {style:?}, which the window's engine does not know",
                            self.node
                        );
                        return true;
                    }
                    text::NumericOutcome::Fallback => {}
                }
            }
            // A numeric style the table did not draw may be decorated too:
            // its lines go around its shape.
            if !numeric || self.decorated(style) {
                self.text_decorated(at, text, style, bound, align, paint);
                return true;
            }
        }
        let max_px = match bound {
            Bound::Width(max_px) => max_px,
            Bound::Slot(_) => None,
        };
        let scale = self.scale;
        let base = self.base;
        let row = self.row;
        let recheck = self.recheck;
        let node = self.node;
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return true;
        };
        let WindowText {
            engine,
            slots,
            node_shapes,
            ..
        } = wt;
        let policy = if recheck {
            text::HandlePolicy::ReadOnly
        } else {
            text::HandlePolicy::Commit
        };
        let Some(shaped) = text::shape_for_node(
            engine,
            node_shapes,
            node.index() as usize,
            &mut self.text_call,
            policy,
            text,
            style,
            max_px,
            scale,
        ) else {
            debug_assert!(
                false,
                "{node:?} drew text in {style:?}, which the window's engine does not know"
            );
            return true;
        };
        let Some(ink) = shaped.ink() else {
            return true;
        };
        let size = shaped.size();
        let origin_px = anchor_origin_px(base, at, [size.width, size.height], align, scale);
        let place = GlyphPush {
            origin_px,
            ink,
            scale,
            paint,
            row,
            recheck,
        };
        place.push(self.scratch, slots, shaped);
        true
    }

    /// Whether `style` draws a decoration: asked only when the numeric
    /// table did not draw a numeric style.
    #[cold]
    #[inline(never)]
    fn decorated(&self, style: StyleId) -> bool {
        (self.text.as_deref())
            .and_then(|wt| wt.engine.text_style(style))
            .is_some_and(|s| s.decoration != TextDecoration::NONE)
    }

    /// [`Self::text_str_with_width`]'s shaped text in a decorated style:
    /// its underline's pieces and its strikethrough, per displayed line,
    /// then its glyph run, all in `paint` and the text's row. Both lines go
    /// under the glyphs: one paint composites to the same picture in either
    /// order, and drawn first they take no layer after the glyphs, so
    /// stacked rows do not chain their layers (design note 1.13b §3.2 item
    /// 6's check). Pushed after the glyphs, a strike and the next text's
    /// underline in one node are adjacent line records of one row, which
    /// the recorder joins into one run spanning both rows, so the rows
    /// chained. Over a colour glyph a line drawn under it is hidden, where
    /// native strokes over it (F-729).
    #[cold]
    #[inline(never)]
    fn text_decorated(
        &mut self,
        at: [f32; 2],
        text: &str,
        style: StyleId,
        bound: Bound,
        align: Align2,
        paint: Paint,
    ) {
        let max_px = match bound {
            Bound::Width(max_px) => max_px,
            Bound::Slot(_) => None,
        };
        let (scale, base, row, recheck, node) =
            (self.scale, self.base, self.row, self.recheck, self.node);
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return;
        };
        let WindowText {
            engine,
            slots,
            node_shapes,
            ..
        } = wt;
        let policy = if recheck {
            text::HandlePolicy::ReadOnly
        } else {
            text::HandlePolicy::Commit
        };
        // The shape with the handle the cache just vouched for, so the
        // engine checks no text again (F-738 R1).
        let Some((handle, shaped)) = text::shape_for_node_handle(
            engine,
            node_shapes,
            node.index() as usize,
            &mut self.text_call,
            policy,
            text,
            style,
            max_px,
            scale,
        ) else {
            debug_assert!(
                false,
                "{node:?} drew text in {style:?}, which the window's engine does not know"
            );
            return;
        };
        let Some(ink) = shaped.ink() else {
            return;
        };
        let size = shaped.size();
        let origin_px = anchor_origin_px(base, at, [size.width, size.height], align, scale);
        let place = GlyphPush {
            origin_px,
            ink,
            scale,
            paint,
            row,
            recheck,
        };
        let Some(lines) = engine.decorated_shape(handle, style, scale) else {
            // Never for a style found decorated whose text just shaped; if
            // it were, the glyphs still draw, with no lines.
            debug_assert!(false, "{node:?}: {style:?} drew no decoration");
            if let Some((_, shaped)) =
                engine.shape_with_handle(text, style, max_px, scale, Some(handle))
            {
                place.push(self.scratch, slots, shaped);
            }
            return;
        };
        let local = |px: f32| px / scale;
        let x = |px: f32| local(origin_px[0] as f32 + px);
        // The glyphs' own baseline, in the units their origins take.
        let baseline = |run: &kui_text::GlyphRun| local((origin_px[1] + run.baseline()) as f32);
        let runs = lines.shaped.displayed_runs();
        if let Some(pieces) = lines.underline {
            for (run, pieces) in runs.iter().zip(pieces.runs()) {
                for &[x0, x1] in pieces {
                    *self.scratch.slot() = decoration_record(
                        lines.geometry.underline,
                        [x(x0), x(x1)],
                        baseline(run),
                        paint,
                        row,
                    );
                }
            }
        }
        if lines.decoration.strikethrough {
            for (run, extent) in runs.iter().zip(lines.shaped.extents()) {
                let Some([x0, x1]) = extent else {
                    continue;
                };
                *self.scratch.slot() = decoration_record(
                    lines.geometry.strike,
                    [x(x0), x(x1)],
                    baseline(run),
                    paint,
                    row,
                );
            }
        }
        place.push(self.scratch, slots, lines.shaped);
    }

    /// Draw a numeric figure's underline, or its strike when `underline`
    /// is `None`, across `right` device pixels from `origin` (whole device
    /// pixels from the node's origin row) on the glyphs' `line_y` row.
    ///
    /// `right` is the right edge the figure's furthest glyph reaches,
    /// unrounded (`place_numeric` keeps it), so both lines span the
    /// glyphs' advances, from the first's pen position, as a shaped run's
    /// lines do ([`kui_text::GlyphRun::extent`]): not the figure's box,
    /// whose width is that edge rounded up. The underline skips ink as a
    /// shaped run's does: `underline` is the figure's characters and placed
    /// glyphs with the device size and line they were placed at, and each
    /// glyph whose outline reaches the underline's band cuts it
    /// ([`kui_text::TextEngine::numeric_underline_cuts`]), so it draws one
    /// piece between each two cuts. The cuts go in a list on the stack: a
    /// paint whose extents are held allocates nothing. The strike is drawn
    /// whole. Both hang from the line's baseline row, as a shaped run's
    /// do.
    #[cold]
    #[inline(never)]
    fn decorate_numeric(
        &mut self,
        style: StyleId,
        underline: Option<(&[u8], &[GlyphPlace], f32, f32)>,
        origin: [i32; 2],
        right: f32,
        line_y: i32,
        paint: Paint,
    ) {
        let left = origin[0] as f32;
        let (scale, row) = (self.scale, self.row);
        let baseline = (origin[1] + line_y) as f32 / scale;
        let Some(wt) = self.text.as_deref_mut() else {
            return;
        };
        let Some(geometry) = wt.engine.decoration_geometry(style) else {
            return;
        };
        let Some((bytes, placed, size, at_y)) = underline else {
            let x = [left / scale, (left + right) / scale];
            *self.scratch.slot() = decoration_record(geometry.strike, x, baseline, paint, row);
            return;
        };
        let mut list = [[0.0_f32; 2]; MAX_NUM_BYTES];
        let cuts =
            (wt.engine).numeric_underline_cuts(style, bytes, placed, size, scale, at_y, &mut list);
        for [x0, x1] in kui_text::underline_pieces([0.0, right], cuts) {
            let x = [(left + x0) / scale, (left + x1) / scale];
            *self.scratch.slot() = decoration_record(geometry.underline, x, baseline, paint, row);
        }
    }

    /// Draw one decoration `line` of `style` across `x` (local points), hung
    /// from the text baseline at `baseline`, in `paint`: for text the caller
    /// places itself, such as an input method's clauses (one call each,
    /// [`DecorationWeight::Thick`](kui_text::DecorationWeight::Thick) for
    /// the selected one). It is drawn solid where the ink is, never cut.
    ///
    /// The line is where the style's own text draws it
    /// ([`DecorationGeometry`](kui_text::DecorationGeometry)): a snapped
    /// stroke on whole points below the baseline, or a hairline at its
    /// exact width and distance. `x` and `baseline` snap to whole device
    /// pixels by the rule a text verb's run origin takes at the top left
    /// (the node's offset and the point each rounded, then added; a point
    /// that is not finite counts as 0), so a `baseline` of a text's `at`
    /// plus its first line's whole-pixel baseline lands on its glyphs'
    /// row. At a scale that is not whole, float error can put that sum a
    /// device pixel off the row when the text's `at` sits exactly on a half
    /// device pixel. A window with no text engine, or an unknown style,
    /// draws nothing (a debug build stops at it).
    pub fn decoration(
        &mut self,
        x: [f32; 2],
        baseline: f32,
        style: StyleId,
        line: kui_text::DecorationLine,
        paint: Paint,
    ) {
        let Some(wt) = self.text.as_deref_mut() else {
            self.note_textless();
            return;
        };
        let Some(geometry) = wt.engine.decoration_geometry(style) else {
            debug_assert!(
                false,
                "{:?} drew a decoration in {style:?}, which the window's engine does not know",
                self.node
            );
            return;
        };
        // The built-in dash ids (`DashEntry::BUILT_IN`).
        let dash = match line.dash {
            kui_text::DecorationDash::Solid => 0,
            kui_text::DecorationDash::Dashed => 1,
            kui_text::DecorationDash::Dotted => 2,
        };
        // On whole device pixels by a text verb's own rule
        // (`anchor_origin_px`, top left): the base and the point each
        // rounded, then added, so the baseline lands on the glyphs' row.
        let (scale, base) = (self.scale, self.base);
        let left = anchor_origin_px(base, [x[0], baseline], [0.0; 2], Align2::LEFT_TOP, scale);
        let right = anchor_origin_px(base, [x[1], baseline], [0.0; 2], Align2::LEFT_TOP, scale);
        let to_points = |px: i32| px as f32 / scale;
        *self.scratch.slot() = decoration_record(
            line.stroke(&geometry),
            [to_points(left[0]), to_points(right[0])],
            to_points(left[1]),
            paint,
            self.row,
        )
        .with_dash(dash);
    }

    #[cold]
    pub(super) fn note_textless(&mut self) {
        debug_assert!(
            false,
            "{:?} drew text in a window with no text engine (Config::text)",
            self.node
        );
        if !self.recheck {
            self.scratch.textless += 1;
        }
    }

    /// Whether the node is measured. An unmeasured node's size is 0, and
    /// it draws no text.
    #[must_use]
    pub const fn measured(&self) -> bool {
        let index = self.node.index() as usize;
        index < self.entries.len() && self.entries[index].committed.is_some()
    }

    /// The width, in whole device pixels, the node's text was measured at
    /// ([`MeasureCx::text`]): shaped at it, its text is the shape Measure
    /// made, a hit. `None` for no width, or for a node not measured
    /// ([`Self::measured`]).
    ///
    /// It is the width of the node's last commit (its inner constraints when
    /// boxed), so it is Measure's text width only for a node whose last
    /// Measure run measured its text: a body that draws text it did not
    /// measure has no Paint mark when its width changes at an unchanged size.
    #[must_use]
    pub fn text_width_px(&self) -> Option<u32> {
        self.committed()
            .and_then(|c| text_px(c.max.width, self.scale))
    }

    /// The committed `constraints.max.width` in logical points (the inner
    /// constraints when boxed), or `f32::INFINITY` when unbounded or
    /// unmeasured.
    ///
    /// Take a control's chrome away from it in whole device pixels, as
    /// `Padding` takes its insets, and pass the rest to
    /// [`Self::text_str_within`], so Paint shapes at the exact pixel width
    /// [`MeasureCx::text_within`] was given: a width less unrounded insets
    /// can fall off the grid, and [`text_px`](crate::layout::text_px) floors
    /// it a pixel short.
    #[must_use]
    pub fn committed_max_width(&self) -> f32 {
        match self.committed() {
            Some(c) => c.max.width,
            None => f32::INFINITY,
        }
    }

    /// The node's committed inner constraints; `None` when it is unmeasured.
    fn committed(&self) -> Option<Constraints> {
        let index = self.node.index() as usize;
        if index < self.entries.len() {
            self.boxes
                .committed_inner(index, self.entries[index].committed)
        } else {
            None
        }
    }
}

/// Loop-invariant per-frame animation context shared across all `Props` runs
/// in a single `PROPS` pass, built once before its loop (review P3).
pub(crate) struct PropsFrame {
    pub(crate) sample_time: Option<Instant>,
    pub(crate) scale: f32,
    pub(crate) motion_mode: MotionMode,
    pub(crate) occluded: bool,
    pub(crate) has_anim: bool,
}

/// [`PropsCx::after`]: the node's Paint runs after Props
/// ([`PropsCx::request_paint`]).
pub(crate) const AFTER_PAINT: u8 = 1;
/// [`PropsCx::after`]: the node's child offset changed
/// ([`PropsCx::set_child_offset`]): only the views of wakes below it moved
/// (F-630).
pub(crate) const AFTER_SCROLL: u8 = 2;

/// Props' writer: the frame's records, planned animation sample time,
/// per-node animation sampling, and overlay-band emitter controls. No queued
/// writes: nothing runs after Props that could read them.
pub struct PropsCx<'a> {
    pub(crate) node: NodeId,
    pub(crate) delta: &'a mut FrameDelta,
    pub(crate) full: bool,
    /// `full`, or the frame runs an asked pass ([`Self::whole_pass`]).
    pub(crate) whole: bool,
    pub(crate) own: NodeRows,
    pub(crate) origin: Option<PropId>,
    pub(crate) child_offset: &'a mut [f32; 2],
    pub(crate) offset_epoch: &'a mut u64,
    pub(crate) frame: &'a PropsFrame,
    /// The node table (an emitter's segment) and the window's animation
    /// tables: the one-shot reads and the overlay band's plays and retires
    /// (which record their own touch: review P3).
    pub(crate) table: &'a mut NodeTable,
    pub(crate) anim: &'a mut AnimState,
    /// What the Props pass does after the call, one byte read once a
    /// call: [`AFTER_PAINT`], set by [`Self::request_paint`], marks the
    /// node's Paint, which the frame's post-Props Paint pass runs;
    /// [`AFTER_SCROLL`], set by [`Self::set_child_offset`], logs the node
    /// for the wakes' re-cull (F-630).
    pub(crate) after: u8,
    /// The window's menu words ([`Self::set_command_enabled`]).
    pub(crate) commands: &'a mut CommandBits,
}

impl PropsCx<'_> {
    fn anim(&self) -> Option<&AnimTable> {
        self.frame.has_anim.then_some(&self.anim.table)
    }

    /// The node's row `k`, when it has that many.
    #[must_use]
    pub fn row(&self, k: usize) -> Option<PropId> {
        self.own.get(k)
    }

    /// The node's origin row, when it is a segment root: its group rows
    /// are parented to it.
    #[must_use]
    pub const fn origin_row(&self) -> Option<PropId> {
        self.origin
    }

    /// The frame's planned animation sample time (supplied via
    /// [`super::Phases::frame_sampled`]), or `None` when the frame ran via
    /// [`super::Phases::frame`] without a planned sample time.
    ///
    /// Animations always sample against this planned time, never
    /// `Instant::now()`.
    #[must_use]
    pub const fn sample_time(&self) -> Option<Instant> {
        self.frame.sample_time
    }

    /// Device scale factor for this window (used by spring settle thresholds
    /// `1.0 / scale`).
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.frame.scale
    }

    /// Current effective window [`MotionMode`] (`min(os_cap, app_mode)`).
    #[must_use]
    pub const fn motion_mode(&self) -> MotionMode {
        self.frame.motion_mode
    }

    /// Sample the active one-shot [`crate::anim::Track`] or
    /// [`crate::anim::Spring`] registered on `(self.node(), channel)` at this
    /// frame's planned [`Self::sample_time`]. Returns `None` if no one-shot is
    /// registered on `channel`.
    #[must_use]
    pub fn anim_value(&self, channel: u16) -> Option<f32> {
        self.anim()?
            .sample(self.node, channel, self.frame.scale)
            .map(|(v, _)| v)
    }

    /// Sample the velocity (in logical points/second) of the active one-shot
    /// animation registered on `(self.node(), channel)` at this frame's planned
    /// [`Self::sample_time`]. Tracks and settled springs return `0.0`.
    #[must_use]
    pub fn anim_velocity(&self, channel: u16) -> Option<f32> {
        self.anim()?
            .sample(self.node, channel, self.frame.scale)
            .map(|(_, vel)| vel)
    }

    /// Whether the one-shot animation registered on `(self.node(), channel)`
    /// has settled at this frame's planned [`Self::sample_time`] (or no
    /// one-shot is registered on `channel`).
    #[must_use]
    pub fn anim_settled(&self, channel: u16) -> bool {
        self.anim()
            .is_none_or(|anim| anim.is_settled(self.node, channel, self.frame.scale))
    }

    /// Elapsed duration since `phase_origin` for an active looping
    /// [`crate::anim::Activity::Ambient`] animation registered on
    /// `(self.node(), channel)`, or `None` when paused/occluded so the body
    /// writes its rest state.
    #[must_use]
    pub fn ambient_elapsed(&self, channel: u16) -> Option<Duration> {
        self.anim()?.ambient_elapsed(self.node, channel)
    }

    /// Normalized phase in `[0.0, 1.0)` modulo `period` computed in exact
    /// integer nanoseconds before narrowing to `f32` (zero precision loss over
    /// long uptimes), or `None` when paused/occluded or `period` is zero.
    #[must_use]
    pub fn ambient_phase(&self, channel: u16, period: Duration) -> Option<f32> {
        self.anim()?.ambient_phase(self.node, channel, period)
    }

    /// Sample the quantized closed-form [`crate::anim::LoopSpec`] value
    /// registered via [`super::Lease::register_loop`] on `(self.node(),
    /// channel)`, or `None` when paused, occluded, culled, or absent.
    #[must_use]
    pub fn loop_value(&self, channel: u16) -> Option<f32> {
        self.anim()?
            .loop_value(self.node, channel, self.frame.scale)
    }

    /// Play or restart an overlay-band emitter owned by `self.node()` at
    /// `slot`, matching [`crate::band::Band::play`].
    ///
    /// Both finite one-shots (`life_ms <= MAX_ONESHOT_LIFE_MS`) and looping
    /// emitters ([`EmitterRec::looping`]) are supported. Any caller `start_ns` on `rec`
    /// is ignored and stamped by `kui-core` from `delta.target.host_ns` when
    /// published in this frame. A finite one-shot on a node hidden by an
    /// ancestor's Measure is dropped before it is drawn (F-622).
    pub fn play_band(&mut self, slot: u8, rec: EmitterRec) -> bool {
        let node = self.node;
        if !self.table.contains(node) {
            return false;
        }
        let play = {
            let (table, band) = (&mut *self.table, &mut self.anim.band);
            band.play(
                node,
                slot,
                rec,
                self.frame.motion_mode,
                self.frame.occluded,
                self.frame.scale,
                || table.reserve_band_segment(),
            )
        };
        match play {
            BandPlay::Accepted {
                is_ambient,
                ambient_delta,
            } => {
                if ambient_delta != 0 {
                    self.anim
                        .update_band_loop_counts(self.table, node, i64::from(ambient_delta));
                }
                if is_ambient {
                    self.anim.note_loop_dirty(node);
                }
                self.anim.band.note_props_touch(is_ambient);
                true
            }
            BandPlay::Refused => false,
        }
    }

    /// Retire the overlay-band emitter on `(self.node(), slot)`.
    pub fn retire_band(&mut self, slot: u8) -> bool {
        let Some(was_ambient) = self.anim.band.retire(self.node, slot) else {
            return false;
        };
        if was_ambient {
            self.anim.update_band_loop_counts(self.table, self.node, -1);
        }
        self.anim.band.note_props_touch(false);
        true
    }

    /// Retire every overlay-band emitter owned by `self.node()`.
    pub fn retire_own_band(&mut self) -> usize {
        let (removed, ambient) = self.anim.band.retire_owner(self.node);
        if ambient > 0 {
            self.anim.update_band_loop_counts(
                self.table,
                self.node,
                -i64::try_from(ambient).unwrap_or(0),
            );
        }
        if removed > 0 {
            self.anim.band.note_props_touch(false);
        }
        removed
    }

    /// Whether an overlay-band emitter is currently registered on
    /// `(self.node(), slot)`.
    #[must_use]
    pub fn has_band(&self, slot: u8) -> bool {
        self.anim.band.contains(self.node, slot)
    }

    /// Current window overlay-band occupancy and budget counters.
    #[must_use]
    pub const fn band_stats(&self) -> BandStats {
        self.anim.band.stats()
    }

    /// Set the node's row `row` as a plot: one clip row that holds the
    /// plot's box and the map from data to the node's units, under the
    /// node's origin row. Its series ([`Self::set_points`]) draw inside the
    /// box, mapped by it. The row is written when the map changes, and on
    /// a full frame. An empty box or data range hides the series. Only a
    /// segment root has an origin row; on another node the box and map
    /// are in the window's units. Call it on every Props run, before the
    /// plot's series. A body that calls it only when its map changes must
    /// call it again after it gives the node new rows
    /// ([`BuildCx::set_rows`]): the row's id is then new, even when its
    /// index is the old one.
    ///
    /// Returns whether the node has row `row`.
    ///
    /// # Panics
    ///
    /// In a debug build, when the node has no row `row`. A release build
    /// counts it ([`RangeStats::misuse`]). Also in a debug build, at the
    /// end of the frame and not in this call, when the new map leaves a
    /// drawn series of the plot too dense for its pixel columns
    /// ([`PaintCx::series_line`]): points thinned for the new map and sent
    /// in the same Props run, after this call, are the ones judged. A
    /// release build counts it ([`RangeStats::dense`]).
    pub fn set_plot(&mut self, row: usize, map: &PlotMap) -> bool {
        let Some(id) = self.row(row) else {
            self.anim.ranges.misuse(self.node, Misuse::NoRow);
            return false;
        };
        let parent = self
            .origin
            .and_then(|origin| RowIndex::new(origin.index()).ok());
        let (local, changed) = self
            .anim
            .ranges
            .set_plot(self.node, self.own, id, map, parent, self.full);
        if changed || self.full {
            self.delta.write_row(id, local);
        }
        true
    }

    /// Say what the node's series range `slot` holds: `points`, drawn
    /// under the plot row `row` ([`Self::set_plot`]). A new revision or
    /// base, or a full frame, writes the range whole; the revision already
    /// sent writes nothing, so a body that runs again changes nothing. The
    /// range is made on first use and freed when the node unmounts. Call
    /// it on every Props run, after the plot's [`Self::set_plot`]; a plot
    /// row a skipped full frame left behind is written again here.
    ///
    /// Returns whether the points were written.
    ///
    /// # Panics
    ///
    /// In a debug build, when a rule is broken: `row` is no plot row of the
    /// node, the range was written under another plot row, the points'
    /// base is not the plot's, or they pass
    /// [`kui_records::RANGE_MAX_POINTS`]; or when a revision already sent
    /// brings other points; or when the points written have x going
    /// backwards; or, at the end of the frame and not in this call, when
    /// they are too dense for the plot's pixel columns and the node's Paint
    /// draws the series ([`PaintCx::series_line`]): a series the node does
    /// not draw holds points of any density. A release build counts a
    /// broken rule ([`RangeStats::misuse`]) and empties the range, so the
    /// series draws nothing until a call keeps the rules; it writes points
    /// too dense, and counts them ([`RangeStats::dense`]).
    pub fn set_points(&mut self, row: usize, slot: u8, points: &Points<'_>) -> bool {
        let node = self.node;
        let owner = Owner {
            node,
            rows: self.own,
            in_band: self
                .table
                .node(node)
                .is_some_and(|n| n.flags().contains(NodeFlags::OVERLAY)),
        };
        let result = match self.row(row) {
            Some(plot) => self
                .anim
                .ranges
                .set_points(self.delta, owner, plot, slot, points, self.full),
            None => Err(Misuse::NoRow),
        };
        match result {
            Ok(wrote) => wrote,
            Err(misuse) => {
                self.anim.ranges.misuse(node, misuse);
                self.anim.ranges.blank(self.delta, owner, slot);
                false
            }
        }
    }

    /// The window's series range counters.
    #[must_use]
    pub fn range_stats(&self) -> RangeStats {
        self.anim.ranges.stats()
    }

    /// Set the coordinate translation applied to this node's descendants
    /// during hit-testing and event coordinate conversion (for example,
    /// `(-scroll_x, -scroll_y)` matching a [`kui_records::RowKind::Scroll`]
    /// child row).
    ///
    /// A change bumps the tree's offset epoch so [`super::Phases::rehover`]
    /// re-tests the hover chain and cursor at the stationary pointer without
    /// rebuilding layout or hit indexes, and the Paint wakes' culling is
    /// tested again below this node alone (F-630).
    pub fn set_child_offset(&mut self, dx: f32, dy: f32) {
        debug_assert!(
            dx.is_finite() && dy.is_finite(),
            "{:?} set non-finite child offset ({dx}, {dy})",
            self.node
        );
        let next = [
            if dx.is_finite() { dx } else { 0.0 },
            if dy.is_finite() { dy } else { 0.0 },
        ];
        if *self.child_offset != next {
            *self.child_offset = next;
            *self.offset_epoch += 1;
            self.after |= AFTER_SCROLL;
        }
    }

    /// Request a same-frame post-`Props` `Paint` pass for this node before
    /// `FrameDelta` publication (for example, returning a settled animated
    /// control to its ungrouped resting records so incremental matches fresh).
    ///
    /// Interim `WM1` hook — hidden from public docs so external widgets do not
    /// depend on it before `AC5` (`bind_row` `on_end: Some(PAINT)`) replaces it.
    #[doc(hidden)]
    pub fn request_paint(&mut self) {
        self.after |= AFTER_PAINT;
    }

    /// Read an [`super::Untracked`] state field during `Props` for terminal
    /// side-effect lookups (such as reading a theme's effect table when playing
    /// a `cue_on` overlay-band emitter) without recording a cell dependency.
    ///
    /// The read holds no edge: the caller must hold another edge that
    /// covers the value (a cell written whenever the field changes in a way
    /// its `Props` output depends on, or a [`Marks::request_props_pass`] on
    /// such a change, as a theme scope asks when its feel's ambient table
    /// changes), or its output goes stale (review B1, M2). Hidden for that
    /// reason.
    #[doc(hidden)]
    #[must_use]
    pub const fn untracked<'u, T>(&self, field: &'u super::Untracked<T>) -> &'u T {
        field.get_ref()
    }

    /// The frame's records.
    pub const fn delta(&mut self) -> &mut FrameDelta {
        self.delta
    }

    /// Whether this frame writes everything.
    #[must_use]
    pub const fn full(&self) -> bool {
        self.full
    }

    /// Whether every node's `Props` runs in this frame: a FULL frame, or the
    /// pass a write asked ([`Marks::request_props_pass`]). A body that keeps
    /// what it read untracked (a control's feel flags) reads it again then;
    /// [`Self::full`] alone says whether the rows must all be written.
    #[must_use]
    pub const fn whole_pass(&self) -> bool {
        self.whole
    }

    /// The node this call runs for.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }
}

/// Semantics' writer (empty for now).
pub struct SemanticsCx {
    pub(crate) node: NodeId,
}

impl SemanticsCx {
    /// The node this call runs for.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }
}

/// Where a shaped text's glyph run goes: its whole-pixel origin and ink
/// box (device pixels), the window's scale, its paint and row, and
/// whether the call re-checks the store (slots looked up, not taken).
#[derive(Clone, Copy)]
struct GlyphPush {
    origin_px: [i32; 2],
    ink: [i32; 4],
    scale: f32,
    paint: Paint,
    row: RowIndex,
    recheck: bool,
}

impl GlyphPush {
    /// Push `shaped`'s displayed glyphs as one run into `scratch`.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn push(self, scratch: &mut Scratch, slots: &mut LocalSlots, shaped: &kui_text::ShapedText) {
        let Self {
            origin_px,
            ink: [left, top, right, bottom],
            scale,
            paint,
            row,
            recheck,
        } = self;
        let bounds = [
            (origin_px[0] + left) as f32 / scale,
            (origin_px[1] + top) as f32 / scale,
            (origin_px[0] + right) as f32 / scale,
            (origin_px[1] + bottom) as f32 / scale,
        ];
        let displayed = shaped.displayed_runs();
        let count: usize = displayed.iter().map(|run| run.located().len()).sum();
        let glyphs = displayed
            .iter()
            .flat_map(|run| run.located())
            .map(|(key, [gx, gy])| {
                let slot = if recheck {
                    slots.lookup_readonly(key)
                } else {
                    slots.slot(key)
                };
                let origin = [
                    (origin_px[0] + gx) as f32 / scale,
                    (origin_px[1] + gy) as f32 / scale,
                ];
                GlyphRec::new(origin, slot, paint, row).with_common_flags(flags::SNAP)
            });
        // A shape with a glyph from a colour face may raster RGBA: its run
        // draws on the colour glyph pipeline. Any other is slim, on the
        // plain one, so plain text pays the colour pipeline's cost only
        // inside an emoji's layer.
        let class = if shaped.has_color_faces() {
            0
        } else {
            Run::SLIM
        };
        scratch.push_glyph_run(row, bounds, AA_PAD_PX + SNAP_PAD_PX, count, glyphs, class);
    }
}

/// The line record of decoration `stroke` (points) across `x`, hung from
/// `baseline` (both in the text's local units, points): butt-capped, in
/// `paint` and `row`, snapping only where its glyphs snap
/// (`LINE_SNAP_ON_SCALE`). A snapped stroke is centred `offset + thickness
/// / 2` below the baseline, on whole points. A hairline is hung from the
/// baseline (`LINE_BASELINE`): `a` on the baseline, `b` at its centre, so
/// the renderer snaps the baseline as a glyph origin and keeps the
/// hairline's exact distance and width.
pub(super) fn decoration_record(
    stroke: kui_text::Stroke,
    x: [f32; 2],
    baseline: f32,
    paint: Paint,
    row: RowIndex,
) -> LineRec {
    if stroke.hairline {
        LineRec::new(
            [x[0], baseline],
            [x[1], baseline + stroke.offset],
            stroke.thickness,
            paint,
            row,
        )
        .with_common_flags(flags::SNAP)
        .with_line_flags(flags::LINE_SNAP_ON_SCALE | flags::LINE_BASELINE)
    } else {
        let centre = baseline + stroke.offset + stroke.thickness * 0.5;
        LineRec::new([x[0], centre], [x[1], centre], stroke.thickness, paint, row)
            .with_common_flags(flags::SNAP)
            .with_line_flags(flags::LINE_SNAP_ON_SCALE)
    }
}

/// Whole-device-pixel run origin for `at` (local points) anchored by `align`
/// against `extent_px` (device pixels), offset by `base` (segment-root points).
#[inline]
pub(super) fn anchor_origin_px(
    base: [f32; 2],
    at: [f32; 2],
    extent_px: [f32; 2],
    align: Align2,
    scale: f32,
) -> [i32; 2] {
    let align_axis = |coord: f32, extent: f32, axis: Align| -> i32 {
        let p = if coord.is_finite() {
            coord * scale
        } else {
            0.0
        };
        let shift = match axis {
            Align::Min => 0.0,
            Align::Center => extent * 0.5,
            Align::Max => extent,
        };
        (p - shift + 0.5).floor() as i32
    };
    let base_x = (base[0] * scale).round() as i32;
    let base_y = (base[1] * scale).round() as i32;
    [
        base_x + align_axis(at[0], extent_px[0], align.horizontal),
        base_y + align_axis(at[1], extent_px[1], align.vertical),
    ]
}
