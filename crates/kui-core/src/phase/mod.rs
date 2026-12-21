//! The phases of a window's frame: lanes, read edges and the phase runner
//! (ADR-048 §4-§6, design rules 1-9).
//!
//! A node's [`Body`] runs in six lanes: Build, Measure, Place, Paint,
//! Props and Semantics. Each call gets a reader, [`Rd`], whose tracked
//! reads record an edge (source, node, lane) at the read site, and the
//! lane's writer ([`BuildCx`] .. [`SemanticsCx`]). A source's change
//! re-runs exactly the (node, lane) pairs that read it. An unchanged read
//! set writes no edge (see `edges`).
//!
//! **The frame** ([`Phases::frame`]):
//! 1. the one drain ([`Rows::take`]): cell rows captured; an inbox's
//!    id queues its owner's ingest, a value cell's id joins the marks;
//! 2. ingest, within [`Config::ingest`], each frame starting past the
//!    inbox that went first in the last frame with two or more due (so
//!    saturated inboxes take turns); its local edits join the marks;
//! 3. propagation: each mark walks its readers and sets their lane bits
//!    and work lists;
//! 4. Build (shallowest first), Measure (deepest first), Place, Paint and
//!    Props, each followed by a boundary that applies the phase's queued
//!    writes and propagates them. A write that marks a lane already run
//!    is deferred to the next frame ([`Frame::deferred`]), and stops a
//!    debug build unless [`Config::strict_phase_writes`] is off; a later
//!    stage runs such a write in the same frame instead. Nodes that call
//!    the interim [`PropsCx::request_paint`] during Props run one targeted
//!    post-Props Paint pass (with `full = false`) before `paint.publish`,
//!    so settled animated controls return cleanly to ungrouped resting
//!    records in the same frame. A node builds
//!    once a round: a second Build mark in a round (a `BuildCx::dirty` of
//!    a node that built in it) is deferred the same way, so nodes that
//!    dirty each other end the frame. **Layout rounds** (F-132): while
//!    Measure committed new constraints to nodes whose Build read them
//!    ([`BuildCx::constraints`]), or a Measure asked for its own Build
//!    ([`MeasureCx::request_build`]), Build and Measure run again, each
//!    node building at most twice a frame, in up to [`MAX_ROUNDS`]
//!    rounds; a Build past either bound waits for the next frame, and a
//!    refused ask's Measure too, counted in [`Frame::deferred`], with no
//!    stop. Before Paint, the node table
//!    labels the frame's mounts and moves in draw order
//!    ([`NodeTable::label_pending`]);
//! 5. Semantics, while assistive technology is on
//!    ([`Phases::set_semantics`]); otherwise its marks drop.
//!
//! **Layout**: constraints go down, sizes come up. A parent measures
//! each child it shows once a run ([`MeasureCx::measure`]): the child's
//! committed entry answers when the child is clean and the constraints
//! are those of its last commit; otherwise its measure runs there, nested,
//! with its own log level. The Measure pass re-measures each listed node
//! in place under its committed constraints (every root under the
//! viewport's, [`Phases::set_viewport`]); a size change marks the parent
//! (the climb), an unchanged one stops there (the cutoff), so tight
//! constraints are a relayout boundary. A child its parent's run did not
//! measure is unmeasured: size 0 with its subtree. Sizes, constraints and
//! offsets are rounded to whole device pixels ([`crate::layout`]). At the
//! pass's end each node whose size changed since the frame began runs its
//! Place and Paint (Paint only on a node that declared a segment,
//! [`crate::node::MountSpec::segment`]), and its parent's Place
//! ([`Phases::resized`]); Place
//! sets each child's offset ([`PlaceCx::place`], [`Phases::moved`]). A
//! mount, an unmount, an order-changing move and new parent data
//! ([`BuildCx::set_parent_data`]) mark the parent's Measure and Place. A
//! frame that changes no size, constraint or tree runs no Measure and no
//! Place. A node may declare a baseline ([`MeasureCx::set_baseline`]),
//! which the cutoff compares too: a new one marks its parent's Measure in
//! place and its Place. A parent may also ask a child's size without
//! committing it ([`MeasureCx::size_of`], a dry query; see `measure`).
//! The containers are bodies in [`crate::layout`].
//!
//! **Covered** ([`Phases::ingest`]): a window that produces no frames
//! (occluded or minimized) still takes what its producers send, so they
//! never wait on it: the drain, every owned inbox and latest map drained
//! whole into its state, and the propagation of steps 1 to 3, with no
//! lane run. The work it marks waits for the next frame.
//!
//! **Outside the frame** a [`Lease`] edits the window: states, nodes,
//! queued-ingest inboxes and latest maps, and untracked reads (`get`). No
//! writer context holds one, so phase code cannot read a cell untracked.
//! Removing a state drops the inboxes and maps it owns: each is closed and
//! its id freed.
//!
//! **Demand** ([`Phases::pending_class`]): the class of the work waiting,
//! from the pending sources' lane summaries, for the scheduler's latch
//! (not yet wired: every write wakes as Paint).
//!
//! **Input** ([`Phases::dispatch`]): the frame's input, coalesced in an
//! [`crate::input::Pending`], is delivered at the produce point, before
//! the frame, to each target's [`Body::event`]; a handler's writes are a
//! lease's, so they show in the same frame. See `dispatch` for the hit
//! rule, bubbling, hover, capture and cancel, and `hit` for the index a
//! parent with many children keeps ([`Config::hit_index`]).
//!
//! **Reconcile** ([`BuildCx::children`]): a Build names its children by
//! key and props; an equal child is skipped whole, an unequal one re-runs
//! only the lanes that read its props ([`Rd::props`]). See `reconcile`.
//! **Actions** ([`Action`]): a reducer and its message as data, fired with
//! a lease ([`Lease::fire`]). **States** read in a phase are
//! [`crate::state!`] structs, whose fields are all cells (F-S0-2).
//!
//! **Memos** ([`Memo`]): values derived from cells, made with a state
//! ([`StateCx::memo`]) and read with [`Rd::memo`]. Propagation pushes
//! marks through them and computes nothing: a changed input makes a memo
//! stale and its readers check-dirty, a lane bit with a check flag beside
//! it. A check-dirty node, when popped, validates the memos it read in
//! that lane and runs only if one changed; a recompute equal to the last
//! value keeps it (backdating), so its readers do not run. Check dirt on a
//! lane already run is validated at the boundary, and deferred only if a
//! memo changed. See `memo`.
//!
//! Paint records into the painter, and the frame ends with its publish
//! into the delta: see [`crate::paint`].

mod action;
mod by_node;
mod commands;
mod controls;
mod cx;
mod dispatch;
mod edges;
mod figure;
mod focus_read;
mod hit;
mod host;
mod list;
mod locale;
mod measure;
mod memo;
mod overlay;
mod owners;
mod pool;
mod popups;
mod reconcile;
mod scope;
mod seat;
mod sleep;
mod state;
mod text;
mod wake;

use std::any::Any;
use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::time::{Duration, Instant};

use kui_records::{EmitterRec, FrameDelta, PaletteEntry, PaletteRangeError, SegmentId};
use kui_types::{CheckedBar, ImeSnapshotLocal};

#[cfg(feature = "mutants")]
pub use crate::paint::PaintMutant;
pub use action::{Action, ActionCx, Reducer};
pub use commands::{RememberBatch, RememberChange, RememberHandOff};
pub use cx::{BuildCx, Marks, MeasureCx, PaintCx, PinSet, PlaceCx, PropsCx, Rd, SemanticsCx};
pub use dispatch::{CursorCx, EventCx, LastInput, TextInputCx};
#[cfg(feature = "mutants")]
pub use edges::EdgeMutant;
pub use figure::FigureSize;
pub use hit::HitIndex;
#[cfg(feature = "mutants")]
pub use hit::HitMutant;
#[cfg(feature = "mutants")]
pub use measure::LayoutMutant;
pub use memo::Memo;
#[cfg(feature = "mutants")]
pub use memo::MemoMutant;
#[cfg(feature = "mutants")]
pub use overlay::PopupMutant;
pub use overlay::{InitCx, MAX_HEARD, MAX_KEY_HOMES, MAX_WINDOW_STATES};
#[cfg(feature = "mutants")]
pub use reconcile::ReconcileMutant;
pub use reconcile::{AlwaysRebuild, Kids, Named};
#[doc(hidden)]
pub use state::__state;
pub use state::{
    ErasedStateId, Frozen, Lens, LensAt, LensAtMut, MAX_OWNED, Plain, State, StateCx, StateId,
    Tracked, Untracked,
};
pub use text::{TextConfig, TextSize};
pub use wake::WakeStats;

use crate::anim::{Activity, AnimState, Curve, LoopSpec, MotionMode, Spring, SpringConfig, Track};
use crate::band::{Band, BandPlay, BandStats};
use cx::{AFTER_PAINT, AFTER_SCROLL, PropsFrame};

use crate::cells::{CellId, Changes, Feed, Rows};
use crate::inbox::{Budget, Inbox};
use crate::input::{CursorIcon, Event, Handled};
use crate::latest_map::{DenseKey, LatestMap};
use crate::layout::{BoxProps, Constraints, ParentData, Size, snap_size};
use crate::node::{
    LaneBits, MountSpec, NodeError, NodeFlags, NodeId, NodeKind, NodeRef, NodeTable, RecordReserve,
    SegmentSpec, Unmounted,
};
use crate::paint::{PaintStats, Painter, StoredSegment};
use crate::slots::At;
use crate::time::{FrameInstant, WALL_REANCHOR, WallAnchor, WallSource};
use crate::visits::Visits;
use cx::{Log, Queue};
use edges::{Edges, Fwd, LANES, OVERLAY_PAINT, OVERLAY_PROPS, Reader};
use hit::Change;
use measure::{Ask, Dry, Entry, Layout, MAX_NESTING, Nest, rect_size};
use memo::{CHECK, Env, Memos, STALE};
use state::{StateKey, States};

/// The lanes, as types: a reader's lane is its [`Rd`]'s.
pub mod lane {
    mod sealed {
        pub trait Sealed {}
    }

    /// A lane: its bit in [`crate::node::LaneBits`] and its name.
    pub trait Lane: sealed::Sealed + 'static {
        /// Its bit.
        const BIT: u8;
        /// Its name.
        const NAME: &'static str;
    }

    macro_rules! lanes {
        ($($(#[$doc:meta])* $name:ident = $bit:expr;)*) => {$(
            $(#[$doc])*
            #[derive(Debug)]
            pub enum $name {}
            impl sealed::Sealed for $name {}
            impl Lane for $name {
                const BIT: u8 = $bit;
                const NAME: &'static str = stringify!($name);
            }
        )*};
    }

    lanes! {
        /// What the node mounts and keeps.
        Build = 0;
        /// Its size.
        Measure = 1;
        /// Its children's places.
        Place = 2;
        /// Its records.
        Paint = 3;
        /// Its property rows.
        Props = 4;
        /// Its accessibility node.
        Semantics = 5;
        /// A memo's compute: its reads are its inputs, and no node runs it.
        Memo = 6;
    }

    /// The node lanes' names, by bit.
    pub const NAMES: [&str; 6] = ["Build", "Measure", "Place", "Paint", "Props", "Semantics"];
}

/// Build's bit.
pub const BUILD: u8 = 0;
/// Measure's bit.
pub const MEASURE: u8 = 1;
/// Place's bit.
pub const PLACE: u8 = 2;
/// Paint's bit.
pub const PAINT: u8 = 3;
/// Props' bit.
pub const PROPS: u8 = 4;
/// Semantics' bit.
pub const SEMANTICS: u8 = 5;

/// A window's settings.
#[derive(Debug, Clone)]
pub struct Config {
    /// Off-thread cells (and inboxes) the window's change set holds at
    /// once: its `Changes` capacity, which a full set's panic names.
    pub cells: usize,
    /// Nodes the table holds before it allocates.
    pub nodes: usize,
    /// Nodes expected awake in one frame (frame-list reserve). `None` uses
    /// `nodes`. Clamped to `nodes` at construction. Waking more nodes than
    /// any frame held awake gives the frame lists room for them in that
    /// frame, one reserve a list, before they are listed. Mounting them
    /// grows the lists the mount fills itself (the work lists, the origin
    /// rows) as it goes, as a mount allocates anyway, and the others before
    /// the frame's Measure.
    pub shown: Option<usize>,
    /// Property rows the table holds before it allocates.
    pub rows: usize,
    /// The events one frame's ingest applies, all inboxes and latest maps
    /// together (a map's dirty key counts as one event). A
    /// timed budget ([`Budget::until`]) reads the clock every 16 events and
    /// so overruns its deadline by up to 16; snapshot-page inboxes use
    /// [`Budget::events`].
    pub ingest: Budget,
    /// Stop a debug build at a phase write that marks a lane already run
    /// this frame, or at a second Build of a node in one frame. Either
    /// way, the mark is deferred to the next frame.
    pub strict_phase_writes: bool,
    /// When a parent indexes its children for hit tests.
    pub hit_index: HitIndex,
    /// Compute each clean memo again on each validation and stop at a
    /// result unequal to its value: an input changed unmarked, or a
    /// recompute was kept as equal when it was not (a test aid; each read
    /// of a memo costs its compute). The compare is `PartialEq`, so a
    /// value unequal to itself (a NaN) stops it too.
    pub recheck_memos: bool,
    /// The fonts and declared styles of the window's text engine, built
    /// and prewarmed in [`Phases::new`] ([`Phases::text`]); `None`, no
    /// engine.
    pub text: Option<TextConfig>,
    /// The app's menu bar, the process's: [`CheckedBar::STANDARD`] by
    /// default. kui-app's runner installs it as the host's menus, and its
    /// gated and checkable items place the bits the window keeps for them
    /// ([`Lease::set_command_enabled`]), so a headless window keeps the
    /// same bits with no menu built. A bar is checked when it is made:
    /// [`kui_types::assert_bar`] in a `const` fails the build on a bar that
    /// breaks a rule.
    pub menu_bar: &'static CheckedBar,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cells: 1024,
            nodes: 4096,
            shown: None,
            rows: 4096,
            ingest: Budget::events(4096),
            strict_phase_writes: true,
            hit_index: HitIndex::DEFAULT,
            recheck_memos: false,
            text: None,
            menu_bar: &CheckedBar::STANDARD,
        }
    }
}

impl Config {
    /// These settings with `shown` nodes reserved for frame lists (awake
    /// nodes at once). Values above `self.nodes` are clamped when the window
    /// is made.
    #[must_use]
    pub fn with_shown(self, shown: usize) -> Self {
        Self {
            shown: Some(shown),
            ..self
        }
    }

    /// The frame-list reserve: `shown` clamped to `nodes`, or `nodes` when
    /// `shown` is `None`.
    pub(crate) const fn shown_nodes(&self) -> usize {
        match self.shown {
            Some(shown) if shown < self.nodes => shown,
            _ => self.nodes,
        }
    }
}

/// The class of the work a window has waiting, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DemandClass {
    /// Nothing, or Semantics alone.
    None,
    /// Looping ambient animation (paced by visible perceptual change up to
    /// native refresh while visible and in view; zero work while occluded or
    /// culled; pauses under `Calm`/`Off` or an opt-in idle timeout).
    Ambient,
    /// Finite decorative one-shot animation (pauses/snaps under
    /// [`crate::anim::MotionMode::Off`]).
    Decorative,
    /// Purposeful essential animation.
    Essential,
    /// Paint or Props of overlay nodes only.
    Overlay,
    /// Props.
    Props,
    /// Paint.
    Paint,
    /// Build, Measure or Place.
    Structural,
}

impl DemandClass {
    /// The class of a source summary's (or lane set's) bits.
    const fn of(bits: u8) -> Self {
        if bits & 0b111 != 0 {
            Self::Structural
        } else if bits & (1 << PAINT) != 0 {
            Self::Paint
        } else if bits & (1 << PROPS) != 0 {
            Self::Props
        } else if bits & (OVERLAY_PAINT | OVERLAY_PROPS) != 0 {
            Self::Overlay
        } else {
            Self::None
        }
    }
}

/// What only kui-core can name: the argument of [`Body`]'s hidden
/// methods, so no other crate implements them.
mod seal {
    /// The argument.
    pub struct Hidden(pub(super) ());
}

/// What a node does in each lane. Each method's default does nothing, but
/// Measure's and Place's: the stack rule ([`MeasureCx::stack`]) and every
/// child at the node's origin.
#[allow(unused_variables)]
pub trait Body: Any + Send + 'static {
    /// Build: read what the node shows, mount and keep its children.
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {}
    /// Measure: its size under [`MeasureCx::constraints`], from the sizes
    /// of the children it measures. The runner clamps the size to the
    /// constraints and rounds it to the device grid. It takes `&self`:
    /// layout state kept in a body is deliberate (a `Cell`).
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        cx.stack()
    }
    /// Place: its children's offsets from its origin, from its size and
    /// theirs ([`PlaceCx::place`]).
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let mut child = cx.first_child();
        while let Some(at) = child {
            cx.place(at, 0.0, 0.0);
            child = cx.next_sibling(at);
        }
    }
    /// Paint: its records. It runs only on a node that declared a segment
    /// ([`crate::node::MountSpec::segment`]): one with none draws nothing,
    /// so its Paint never runs. Paint keeps no other effect a body relies
    /// on: what it must know of its layout it learns in Measure or Place.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {}
    /// Props: its property rows.
    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {}
    /// Semantics: its accessibility node.
    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, cx: &mut SemanticsCx) {}
    /// Input: `event`, at the produce point, before the frame. A node gets
    /// pointer events only with [`NodeFlags::POINTER`], and key events
    /// when it has the focus or, with [`NodeFlags::KEYS`], first when it
    /// holds the pointer's capture, then when it is on the focus's path, or
    /// while nothing has the focus, when it is the key home that may hear
    /// ([`Lease::set_key_home`]), and after it the last root with `KEYS`. An
    /// unhandled event bubbles to the next ancestor that takes it; the
    /// writes are a lease's ([`EventCx::update`]), so they show in this
    /// frame. A reconcile's child reads its props with [`EventCx::props`].
    fn event(&mut self, cx: &mut EventCx<'_>, event: &Event<'_>) -> Handled {
        Handled::No
    }
    /// The cursor over the node, from what `cx` gives: its size, the
    /// pointer in its own coordinates and its props; `None` leaves it to
    /// the next ancestor on the hover chain. Only a node with
    /// [`NodeFlags::CURSOR`] is asked, so a body that answers sets it: the
    /// captor, then the hover chain's `POINTER` nodes from the target up,
    /// after each dispatch that delivered input, each hover re-test, and
    /// the re-test after a frame that rebound a `CURSOR` node to unequal
    /// props, while the pointer is in the window, with
    /// [`CursorIcon::Default`] when none answers. An answer that changes
    /// with no input, re-test or rebind waits for the next one, and so
    /// does a node's own answer when its handler sets `CURSOR` on it (the
    /// flag's change re-tests the chain at the next hover re-test).
    fn cursor(&self, cx: &CursorCx<'_>) -> Option<CursorIcon> {
        None
    }
    /// The node's text, selection and composition for the host's text
    /// system, in its own coordinates, while it has the key focus and
    /// [`NodeFlags::TEXT_INPUT`]: the host's text client answers the
    /// input method from it. `None` gives the host no text to answer
    /// from. It is asked when an input reached the node, after a frame in
    /// which a pass other than Semantics ran it or it or an ancestor
    /// moved, after a lease took its body to change ([`Lease::body_mut`]),
    /// when it gains the text focus, and, while it has marked text, before
    /// each text input; never on a frame that touched none of it.
    /// An answer that changes with none of those waits for the next one.
    /// The core compares each answer with what the host's own text inputs
    /// predict, so a change they did not make (a command, a click, a
    /// program's edit) tells the host its ranges are stale; the answer's
    /// edit count ([`ImeSnapshotLocal::revision`]) catches one that keeps
    /// the length and the selection. A field
    /// applies a text input in its event handler, so the next answer shows
    /// it; one applied later, in a pass, counts as a change the host did
    /// not make.
    fn text_input(&self, cx: &TextInputCx<'_>) -> Option<ImeSnapshotLocal> {
        None
    }
    /// Make the states the node owns, once, at its first Build (before
    /// the Build runs), when it was mounted with
    /// [`crate::node::MountSpec::init`] ([`InitCx::state`]): a popup
    /// button's open flag, a list's highlight. The core keeps their ids
    /// for the node, and a body keeps the ones it wants; they are freed at
    /// the node's unmount, in that frame, where each state's `Drop` runs
    /// (keep it short). An event that reaches the node before its first
    /// frame finds no state made yet. A window's root is never mounted with
    /// `init`, so its `init` never runs.
    fn init(&mut self, cx: &mut InitCx<'_>) {}
    /// A reconcile's child's own body, which `body` and `body_mut` see
    /// through to. Not for implementing (its argument is unnameable).
    #[doc(hidden)]
    fn bound_body(&self, _: seal::Hidden) -> Option<&dyn Any> {
        None
    }
    /// See [`Self::bound_body`].
    #[doc(hidden)]
    fn bound_body_mut(&mut self, _: seal::Hidden) -> Option<&mut dyn Any> {
        None
    }
}

/// A body that does nothing.
impl Body for () {}

/// What a frame did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frame {
    /// The frame was FULL or its delta changes something: it shows
    /// something new. A Paint whose records equal the stored ones shows
    /// nothing.
    pub shown: bool,
    /// Lane marks deferred to the next frame: writes into lanes already
    /// run, second Builds of nodes in a round, Builds past F-132's
    /// bounds (two a node a frame, [`MAX_ROUNDS`] rounds), and the Measures
    /// of nodes whose [`MeasureCx::request_build`] was refused.
    pub deferred: usize,
}

/// The lanes' work lists: a lane's bit is set on a node exactly while the
/// node is in its list. A listed lane with its check flag set is
/// check-dirty: only memos it read were flagged. Beside them, each node's
/// `dry_used` bit: a dry run measured it, so a Measure mark on it marks
/// its parent too, a check-dirty one once a memo it read changes.
///
/// A node unmounted while listed leaves a stale entry, which a pop skips.
/// A full list drops its stale entries before it grows, if a node was
/// unmounted since its last drop, and an unmount drops every list's once
/// they may be half of what the lists hold ([`Work::unmounted`]). So,
/// however much room they have, the lists hold under twice the entries
/// still listed in them, all told, or under [`MIN_DROP`], as each unmount
/// returns: what the nodes listed bound, not the mounts and unmounts
/// between two frames (F-185).
/// A push compares a list's length with its room, as it does to grow, and
/// pays nothing more.
///
/// A node is in a lane's list at most once, and only an awake node is
/// listed, so the lists have room for the nodes expected awake
/// (`Config::shown`) from the start, and for the awake high-water from the
/// frame that raises it ([`Phases::fit_awake_room`]): a later frame that
/// lists every awake node (a resize, a crossing) grows none, however the
/// window was built. The per-slot check flags have room for every slot of
/// the node table from the end of a frame that mounted. The frame that
/// mounts may grow them, as it allocates anyway (F-746).
#[derive(Debug, Default)]
struct Work {
    build: BinaryHeap<Reverse<(u16, NodeId)>>,
    measure: BinaryHeap<(u16, NodeId)>,
    place: BinaryHeap<Reverse<(u16, NodeId)>>,
    flat: [Vec<NodeId>; 3],
    dry_used: Vec<bool>,
    /// [`LayoutMutant::NoDryWalk`] is planted.
    #[cfg(feature = "mutants")]
    no_dry_walk: bool,
    /// Each node's check flags, by index, a bit per lane.
    check: Vec<u8>,
    /// The check-dirty Measure lanes an upgrade walk made definite on
    /// nodes a dry run measured: rule 2's walks they owe.
    dry_walks: Vec<NodeId>,
    /// The lanes whose lists may hold stale entries, a bit per lane: an
    /// unmount sets them all, a list's drop clears its own.
    stale: u8,
    /// A node was mounted since the last frame's end: that frame fits the
    /// kept lists to the table and refreshes awake room ([`Phases::fit_room`]).
    mounted: bool,
    /// Awake high-water passed the fitted awake room since the frame lists
    /// last got room ([`Phases::fit_awake_room`]): packed in the padding
    /// beside `mounted` (0 B growth to `Work`).
    awake_grew: bool,
    /// The nodes unmounted since every list's last drop
    /// ([`Self::unmounted`]).
    unmounts: u32,
}

/// The fewest entries the work lists hold, all told, before an unmount
/// drops their stale ones ([`Work::unmounted`]).
const MIN_DROP: usize = 16;

/// Room in `list` for `len` entries: a reserve that grows it doubles it.
pub(crate) fn reserve_to<T>(list: &mut Vec<T>, len: usize) {
    list.reserve(len.saturating_sub(list.len()));
}

impl Work {
    /// List `node` in `lane`, whose bit `table` has just set on it; a
    /// full list first makes room ([`Self::make_room`]).
    /// Always inline: [`mark`] and [`check_mark`] both list through it,
    /// and an out-of-line call costs a mark more than its work.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn push(&mut self, table: &NodeTable, lane: u8, depth: u16, node: NodeId) {
        match lane {
            BUILD => {
                if self.build.len() == self.build.capacity() {
                    self.make_room(table, lane);
                }
                self.build.push(Reverse((depth, node)));
            }
            MEASURE => {
                if self.measure.len() == self.measure.capacity() {
                    self.make_room(table, lane);
                }
                self.measure.push((depth, node));
            }
            PLACE => {
                if self.place.len() == self.place.capacity() {
                    self.make_room(table, lane);
                }
                self.place.push(Reverse((depth, node)));
            }
            _ => {
                let list = &mut self.flat[(lane - PAINT) as usize];
                if list.len() == list.capacity() {
                    self.make_room(table, lane);
                }
                self.flat[(lane - PAINT) as usize].push(node);
            }
        }
    }

    /// The length and capacity of each list [`Self::fit_kept`] and
    /// [`Self::fit_awake`] give room, in
    /// order: Build, Measure, Place, the three flat lanes, the check flags
    /// and rule 2's walks (F-746's growth test).
    #[cfg(test)]
    fn room(&self) -> [(usize, usize); 8] {
        let [a, b, c] = &self.flat;
        [
            (self.build.len(), self.build.capacity()),
            (self.measure.len(), self.measure.capacity()),
            (self.place.len(), self.place.capacity()),
            (a.len(), a.capacity()),
            (b.len(), b.capacity()),
            (c.len(), c.capacity()),
            (self.check.len(), self.check.capacity()),
            (self.dry_walks.len(), self.dry_walks.capacity()),
        ]
    }

    /// `count` nodes unmounted: every list may hold their entries, a node's
    /// at most once a list. Once those may be half of what the lists hold,
    /// all told, and the lists hold [`MIN_DROP`] or more, every list drops
    /// them ([`Self::drop_stale`]). A drop reads what the lists hold, at
    /// most twice the entries the unmounts since the last one may have
    /// left (six a node), so it costs O(1) an unmount, amortized, and a
    /// push pays nothing for it. A full list's drop ([`Self::make_room`])
    /// keeps the count: it only brings the next drop of every list sooner.
    /// So the lists' length follows the nodes listed in them, not the room
    /// reserved ahead (F-185 with F-746's room).
    fn unmounted(&mut self, table: &NodeTable, count: u32) {
        self.stale = u8::MAX;
        self.unmounts = self.unmounts.saturating_add(count);
        let held = self.held();
        if held >= MIN_DROP && (self.unmounts as usize).saturating_mul(edges::LANES) >= held / 2 {
            self.drop_stale(table);
        }
    }

    /// Every list drops the entries of nodes no longer listed in it
    /// ([`Self::drop_lane`]). Cold and out of line: an unmount calls it
    /// only once the stale entries may be half of the lists.
    #[cold]
    #[inline(never)]
    fn drop_stale(&mut self, table: &NodeTable) {
        for lane in 0..edges::LANES as u8 {
            let _ = self.drop_lane(table, lane);
        }
        self.unmounts = 0;
    }

    /// What the lists hold, all told.
    fn held(&self) -> usize {
        let [a, b, c] = &self.flat;
        self.build.len() + self.measure.len() + self.place.len() + a.len() + b.len() + c.len()
    }

    /// Room in the per-slot check flags (`node.index()`-indexed) for the
    /// table's `slots`, at the end of a frame that mounted (F-746): they
    /// are kept for sleeping nodes too. A reserve that grows them doubles
    /// them.
    fn fit_kept(&mut self, slots: usize) {
        reserve_to(&mut self.check, slots);
    }

    /// Room in the dense awake frame lists (`build`, `measure`, `place`,
    /// `flat[0..3]`, `dry_walks`). An unmount still drops stale entries
    /// ([`Self::unmounted`]): room is not a reason to keep them.
    fn fit_awake(&mut self, awake: usize) {
        self.build.reserve(awake.saturating_sub(self.build.len()));
        self.measure
            .reserve(awake.saturating_sub(self.measure.len()));
        self.place.reserve(awake.saturating_sub(self.place.len()));
        for list in &mut self.flat {
            reserve_to(list, awake);
        }
        reserve_to(&mut self.dry_walks, awake);
    }

    /// `lane`'s list is full. Drop its stale entries ([`Self::drop_lane`]);
    /// then grow it only when more than half of it is still listed, so the
    /// drops cost O(1) a push, amortized. Cold and out of line: a list is
    /// full only when it would grow.
    #[cold]
    #[inline(never)]
    fn make_room(&mut self, table: &NodeTable, lane: u8) {
        let (len, capacity) = self.drop_lane(table, lane);
        if len > capacity / 2 {
            match lane {
                BUILD => self.build.reserve(capacity),
                MEASURE => self.measure.reserve(capacity),
                PLACE => self.place.reserve(capacity),
                _ => self.flat[(lane - PAINT) as usize].reserve(capacity),
            }
        }
    }

    /// If a node was unmounted or put to sleep since `lane`'s list's last
    /// drop, drop the entries of nodes no longer listed there; return the
    /// list's length and capacity. A heap pops in its keys' order, and the
    /// keys are distinct, so its order is unchanged; a flat list keeps the
    /// order of what stays.
    fn drop_lane(&mut self, table: &NodeTable, lane: u8) -> (usize, usize) {
        let stale = self.stale & (1 << lane) != 0;
        self.stale &= !(1 << lane);
        let bit = LaneBits::from_bits(1 << lane);
        let listed = |id: NodeId| {
            table.node(id).is_some_and(|node| {
                let lanes = node.lanes();
                lanes.contains(bit) && !lanes.contains(sleep::ASLEEP)
            })
        };
        match lane {
            BUILD => {
                if stale {
                    self.build.retain(|&Reverse((_, id))| listed(id));
                }
                (self.build.len(), self.build.capacity())
            }
            MEASURE => {
                if stale {
                    self.measure.retain(|&(_, id)| listed(id));
                }
                (self.measure.len(), self.measure.capacity())
            }
            PLACE => {
                if stale {
                    self.place.retain(|&Reverse((_, id))| listed(id));
                }
                (self.place.len(), self.place.capacity())
            }
            _ => {
                let list = &mut self.flat[(lane - PAINT) as usize];
                if stale {
                    list.retain(|&id| listed(id));
                }
                (list.len(), list.capacity())
            }
        }
    }

    fn pop(&mut self, lane: u8) -> Option<NodeId> {
        match lane {
            BUILD => self.build.pop().map(|Reverse((_, node))| node),
            MEASURE => self.measure.pop().map(|(_, node)| node),
            PLACE => self.place.pop().map(|Reverse((_, node))| node),
            _ => self.flat[(lane - PAINT) as usize].pop(),
        }
    }

    fn is_empty(&self, lane: u8) -> bool {
        match lane {
            BUILD => self.build.is_empty(),
            MEASURE => self.measure.is_empty(),
            PLACE => self.place.is_empty(),
            _ => self.flat[(lane - PAINT) as usize].is_empty(),
        }
    }

    /// Whether `node`'s `lane` is check-dirty (when listed).
    fn checked(&self, node: NodeId, lane: u8) -> bool {
        self.check
            .get(node.index() as usize)
            .is_some_and(|&bits| bits & (1 << lane) != 0)
    }

    fn set_check(&mut self, node: NodeId, lane: u8) {
        let at = node.index() as usize;
        if self.check.len() <= at {
            self.check.resize(at + 1, 0);
        }
        self.check[at] |= 1 << lane;
    }

    /// A memo `node` read in `lane` changed: the lane is definite, and a
    /// check-dirty Measure lane on a node a dry run measured owes rule 2's
    /// walk, which its check mark put off ([`check_mark`]).
    fn upgrade(&mut self, node: NodeId, lane: u8) {
        if lane == MEASURE
            && self.checked(node, MEASURE)
            && self.dry_used.get(node.index() as usize) == Some(&true)
            && !walks_no_further(self)
        {
            self.dry_walks.push(node);
        }
        self.clear_check(node, lane);
    }

    /// `node`'s `lane` is definite: it runs when popped.
    fn clear_check(&mut self, node: NodeId, lane: u8) {
        if let Some(bits) = self.check.get_mut(node.index() as usize) {
            *bits &= !(1 << lane);
        }
    }

    /// `node` goes to sleep ([`sleep`]), with every lane's bit set: the
    /// check flags of the ones that were clean, `clean`, are set, and no dry
    /// run used it, as no mark of it may climb to a parent.
    fn park(&mut self, node: NodeId, clean: u8) {
        let at = node.index() as usize;
        if self.check.len() <= at {
            self.check.resize(at + 1, 0);
        }
        self.check[at] |= clean;
        if let Some(used) = self.dry_used.get_mut(at) {
            *used = false;
        }
    }

    /// `node` wakes: its check flags, which are cleared.
    fn unpark(&mut self, node: NodeId) -> u8 {
        self.check
            .get_mut(node.index() as usize)
            .map_or(0, std::mem::take)
    }

    /// Call `f` for each node `lane`'s list names.
    #[cfg(debug_assertions)]
    fn each(&self, lane: u8, f: impl Fn(NodeId)) {
        match lane {
            BUILD => self.build.iter().for_each(|&Reverse((_, node))| f(node)),
            MEASURE => self.measure.iter().for_each(|&(_, node)| f(node)),
            PLACE => self.place.iter().for_each(|&Reverse((_, node))| f(node)),
            _ => self.flat[(lane - PAINT) as usize]
                .iter()
                .for_each(|&node| f(node)),
        }
    }

    /// A node mounts in the slot: no flag of the last one's stays.
    fn reset_check(&mut self, node: NodeId) {
        if let Some(bits) = self.check.get_mut(node.index() as usize) {
            *bits = 0;
        }
    }
}

/// The Builds a node may run in one frame: one a round (F-153), and one
/// more for F-132's re-entry when its layout changed.
pub(crate) const BUILDS_PER_FRAME: u8 = 2;

/// The layout rounds a frame runs at most (F-132): Build and Measure the
/// first time, and again while Measure requests Builds.
pub const MAX_ROUNDS: u8 = 8;

/// When a node last built: the frame's number (0: never since its mount),
/// the round, and its entry in that frame, from 1; and its Measure's ask
/// and whether it built before the frame count wrapped, in the stamp's
/// padding. Kept beside the node's layout entry
/// ([`measure::Dry::built`]), where Measure's
/// [`MeasureCx::request_build`] reads it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Built {
    pub(crate) frame: u32,
    pub(crate) round: u8,
    pub(crate) entry: u8,
    /// Its ask, while listed or retried this frame.
    pub(crate) ask: Ask,
    /// It built before the frame count last wrapped, which forgot its
    /// stamp ([`Self::since_mount`]).
    wrapped: bool,
}

impl Built {
    /// Its Builds in frame `frame`.
    pub(crate) const fn entries(&self, frame: u32) -> u8 {
        if self.frame == frame { self.entry } else { 0 }
    }

    /// The frame it last built in: the current one while it builds.
    pub(crate) const fn frame(&self) -> u32 {
        self.frame
    }

    /// Whether it has built since its mount, which resets the stamp. A
    /// mount marks the node's Build, and a frame builds before it
    /// measures, so this is whether a frame has laid it out, or passed it
    /// over (its parent's run did not measure it): input reads it to tell
    /// a node awaiting its first layout from a hidden one (see
    /// `dispatch`'s module doc). The frame is never 0 once built: the
    /// count skips 0 when it wraps.
    pub(crate) const fn since_mount(&self) -> bool {
        self.frame != 0 || self.wrapped
    }

    /// Forget the frame's stamp (the frame count wrapped), keeping the
    /// ask, which counts rounds, and whether it built since its mount.
    pub(crate) const fn forget_frames(&mut self) {
        self.wrapped |= self.frame != 0;
        self.frame = 0;
        self.round = 0;
        self.entry = 0;
    }
}

/// Packed bits in `Tree::anim_state` (2 bytes inside `Tree`'s existing padding):
/// - bit 0: `!anim.table.is_empty()` (`ANIM_HAS_ANY`)
/// - bit 1: `anim.has_ambient()` (`ANIM_HAS_AMBIENT`)
/// - bit 2: currently inside `Phases::frame_sampled` (`ANIM_SAMPLED_BIT`)
/// - bits 3..4: effective `MotionMode` (`Full=0`, `Calm=1`, `Off=2`)
/// - bit 5: `anim.band.has_entries_or_published()` (`ANIM_HAS_BAND`)
/// - bit 6: window occluded (`ANIM_OCCLUDED`)
/// - bit 7: `anim.needs_frame_pass()` (`ANIM_NEEDS_FRAME`)
/// - bit 8: some Paint wake is pending (`WAKES_PENDING`): only then does a
///   frame do wake work (the view tests, the boundary's fire, [`wake`])
/// - bit 9: some `NodeFlags::WALL` node is mounted (`WALL_READERS`): only
///   then does a frame check or maintain the window's wall anchor (MT-7b)
const ANIM_HAS_ANY: u16 = 1 << 0;
const ANIM_HAS_AMBIENT: u16 = 1 << 1;
const ANIM_SAMPLED_BIT: u16 = 1 << 2;
const ANIM_MODE_SHIFT: u16 = 3;
const ANIM_MODE_MASK: u16 = 0b11 << ANIM_MODE_SHIFT;
const ANIM_HAS_BAND: u16 = 1 << 5;
const ANIM_OCCLUDED: u16 = 1 << 6;
const ANIM_NEEDS_FRAME: u16 = 1 << 7;
const WAKES_PENDING: u16 = 1 << 8;
const WALL_READERS: u16 = 1 << 9;

/// The node table, each node's body, rect and layout state (its Build
/// stamp in it), the work lists, and the painter.
pub(crate) struct Tree {
    table: NodeTable,
    /// Boxed: inline, its ~640 bytes (the store's free lists, the stats)
    /// pushed what follows `Phases` in the timing tool's frame loop, which
    /// keeps its workload on the stack, past 4 KiB of that stack frame,
    /// where each address takes two instructions instead of one. A window
    /// keeps `Phases` on the heap; the box costs it one pointer load.
    paint: Box<Painter>,
    bodies: Vec<Option<Box<dyn Body>>>,
    /// The boxes of the bodies that left, for the next ones ([`pool`]).
    spare_bodies: Box<seat::Bodies>,
    /// Each node's offset from its parent's origin and committed size.
    rects: Vec<[f32; 4]>,
    /// Per-node descendant hit-test translation set in `Props` (e.g.
    /// `(-scroll_x, -scroll_y)` for a scroll container's `child_row`).
    child_offsets: Vec<[f32; 2]>,
    /// Bumped whenever any node's `child_offsets` entry changes so
    /// [`Phases::rehover`] re-tests hover at a stationary pointer, and the
    /// loops' and wakes' culling is tested again (the wakes', below the
    /// node alone: the wake table logs it, F-630).
    offset_epoch: u64,
    entries: Vec<Entry>,
    /// Each node's layout state off the commit path: its dry-query state,
    /// its Build stamp and its ask ([`measure::Dry`]).
    dry: Vec<Dry>,
    /// Cold node-level [`BoxProps`] index column and free-list slab (boxed to
    /// hold `size_of::<Phases>()` flat).
    boxes: Box<measure::BoxStore>,
    /// The deepest depth mounted so far: the log stack's size.
    deepest: u16,
    /// Mounts, unmounts, order-changing moves and `POINTER` or `CURSOR`
    /// changes so far: the hover chain is re-tested after a change.
    restructures: u64,
    /// A `CURSOR` node was rebound to unequal props since the last hover
    /// re-test, which asks for the cursor again.
    cursor_rebound: bool,
    /// Inline mirror of animation presence, ambient presence, sampled-frame
    /// flag, `MotionMode` and pending Paint wakes, so non-animating frames
    /// and dispatches never dereference `Box<AnimTable>`.
    anim_state: u16,
    /// The Paint wake table ([`wake`]), each `WAKES` node's slot in it;
    /// the frame's time is in the painter's scratch.
    wakes: Box<wake::Wakes>,
    work: Work,
    /// Per-window closed-form animation, looping, and overlay-band state
    /// (boxed to keep `Tree` lean on the stack).
    pub(crate) anim: Box<AnimState>,
    /// The hit indexes, kept from the rects and the restructures.
    hits: hit::Hits,
    /// The reconcile's keys and scratch index.
    keyed: reconcile::Keyed,
    /// The cold pop-up and owned-state side ([`overlay::Overlay`]), made at
    /// its first use.
    overlay: Option<Box<overlay::Overlay>>,
    /// The node with key focus. Dispatch moves it, in one place
    /// (`Phases::set_focus`); a Build reads where it is
    /// ([`BuildCx::focused_child`]).
    focus: Option<NodeId>,
    /// A Build read the focused child once in this window, so each focus
    /// move checks the readers. Never cleared: a window with no reader
    /// pays one test a move.
    reads_focus: bool,
    /// Semantics runs each frame ([`Phases::set_semantics`]), so a mount
    /// marks it too.
    semantics: bool,
    /// Some node may lack a Semantics mark it is owed: the last frame ran
    /// without Semantics (and dropped its marks), or a node was mounted
    /// with Semantics off since. Turned on, every node's runs.
    semantics_stale: bool,
    /// [`LayoutMutant::NoParentMark`] is planted.
    #[cfg(feature = "mutants")]
    no_parent_mark: bool,
    /// [`LayoutMutant::NoDataMark`] is planted.
    #[cfg(feature = "mutants")]
    no_data_mark: bool,
}

/// Whether a non-root between `node` and its segment root moved in frame
/// `frame`: its move walk covers `node`'s subtree.
fn moved_above(table: &NodeTable, entries: &[Entry], frame: u32, node: NodeRef<'_>) -> bool {
    let mut parent = node.parent();
    while let Some(id) = parent {
        let Some(up) = table.node(id) else {
            return false;
        };
        if up.flags().contains(NodeFlags::ORIGIN) {
            return false;
        }
        if entries[id.index() as usize].moved == frame {
            return true;
        }
        parent = up.parent();
    }
    false
}

/// The listed nodes per pending wake (moved nodes that paint, and
/// resized ones) past which the boundary re-tests every pending wake
/// instead of reading the lists (F-621). Measured on a temporary sweep of
/// `core/paint_wake_move_all` (256 and 1,024 listed nodes beside 128
/// pending wakes one or two levels below the root, the scoped pass forced
/// against the whole one): a listed node costs about 21 instructions (3.5
/// cycles), a view test about 189 (24 cycles), so the two cross at 9
/// listed nodes a wake (6.5 by cycles). Set at a quarter of that. A
/// deeper wake's test climbs further and costs more, so both bounds err
/// toward the whole pass. The worst frame reads the lists at the bound,
/// spends the walks' budget testing up to half the pending wakes, then
/// takes the whole pass: under two whole passes.
const RECULL_LIST_PER_WAKE: usize = 2;

/// The nodes the scoped re-cull's walks may visit per view test it spares
/// against the whole pass (F-621). Measured on the same sweep (a moved
/// group of 256 and 1,024 nodes holding one of 128 pending wakes): a visit
/// costs about 49 instructions (7.4 cycles), so a walk and the tests it
/// spares cross at 3.8 visits a test (3.2 by cycles). Set at a quarter.
const RECULL_WALK_PER_SPARED: usize = 1;

/// The geometry a view test reads: the node table, the layout entries,
/// rects and child offsets.
type Geometry<'a> = (&'a NodeTable, &'a [Entry], &'a [[f32; 4]], &'a [[f32; 2]]);

/// Re-test the view of each pending wake in `root`'s subtree (F-621). The
/// walk steps over a subtree with no entry ([`wake::Wakes::below`]) and
/// over a node below `root` that moved this frame: its own listing walks
/// it. Returns false once it has visited `budget` nodes.
fn retest_below(
    (table, entries, rects, child_offsets): Geometry<'_>,
    wakes: &mut wake::Wakes,
    frame: u32,
    root: NodeId,
    budget: &mut usize,
) -> bool {
    if wakes.below(root) == 0 {
        return true;
    }
    let Some(mut nodes) = table.preorder(root) else {
        return true;
    };
    while let Some(id) = nodes.next() {
        let Some(left) = budget.checked_sub(1) else {
            return false;
        };
        *budget = left;
        if wakes.below(id) == 0 || (id != root && entries[id.index() as usize].moved == frame) {
            nodes.skip_children();
            continue;
        }
        if let Some(slot) = wakes.pending_slot(id) {
            let viewport = wakes.viewport;
            let in_view = Phases::node_in_view(table, entries, rects, child_offsets, viewport, id);
            wakes.retest(slot, in_view);
        }
    }
    true
}

/// The wakes a scroll's walk brings back into view due, by slot, which
/// [`Phases::recull_after_scroll`] marks after the walk (F-630): at most
/// [`OWED`], on the stack. A scroll brings in a row or two a frame; a
/// jump that brings in more takes the whole re-cull.
struct Owed {
    slots: [u32; OWED],
    len: usize,
}

/// The wakes an [`Owed`] holds.
const OWED: usize = 16;

/// The writes between two frames a window holds room for when it is made
/// (`Marks::with_room`). A feel switch writes one mark per theme cell it
/// changes: a switch between two shipped feels changes about 250 (each
/// part's five recipes and its room, in catalog 0 and the panels catalog),
/// and a part a feel leaves to its fallback follows it. 512 marks are
/// 2 KiB, so the first switch grows no list. A first-burst room, not a
/// cap: a larger burst grows the list once, as before.
const MARKS_ROOM: usize = 512;

impl Owed {
    const fn new() -> Self {
        Self {
            slots: [0; OWED],
            len: 0,
        }
    }

    /// List `slot`; false when full.
    fn push(&mut self, slot: u32) -> bool {
        let Some(at) = self.slots.get_mut(self.len) else {
            return false;
        };
        *at = slot;
        self.len += 1;
        true
    }

    fn slots(&self) -> &[u32] {
        &self.slots[..self.len]
    }
}

/// Re-test the view of each pending wake below `port`, a node whose child
/// offset changed in this frame's Props (F-630): no other wake's view
/// changed, nor the port's own. The walk steps over a subtree with no
/// entry ([`wake::Wakes::below`]) but, unlike [`retest_below`], not over a
/// node that moved this frame: the boundary tested its wakes before the
/// scroll. It tests the own entry of another of the listed `ports` below
/// `port` and steps over its subtree, which that port's own walk tests:
/// each wake is tested once, and listed in `owed` once, with nested ports.
/// A wake back in view whose wake is due at `due` (a sampled frame's
/// sample) stays culled and is listed in `owed`, whose caller marks it: a
/// mark writes the table the walk reads. Returns false once it has visited
/// `budget` nodes, or with `owed` full.
fn retest_scrolled(
    (table, entries, rects, child_offsets): Geometry<'_>,
    wakes: &mut wake::Wakes,
    port: NodeId,
    ports: &[u32; wake::SCROLL_LOG],
    due: Option<i64>,
    budget: &mut usize,
    owed: &mut Owed,
) -> bool {
    let Some(mut nodes) = table.preorder(port) else {
        return true;
    };
    while let Some(id) = nodes.next() {
        let Some(left) = budget.checked_sub(1) else {
            return false;
        };
        *budget = left;
        if wakes.below(id) == 0 {
            nodes.skip_children();
            continue;
        }
        if id == port {
            continue;
        }
        if let Some(slot) = wakes.pending_slot(id) {
            let viewport = wakes.viewport;
            let in_view = Phases::node_in_view(table, entries, rects, child_offsets, viewport, id);
            if wakes.retest_owing(slot, in_view, due) && !owed.push(slot) {
                return false;
            }
        }
        if ports.contains(&id.index()) {
            nodes.skip_children();
        }
    }
    true
}

/// Re-test the visibility of each ambient or overlay-band loop in `root`'s
/// subtree (F-631). The walk steps over subtrees holding no loops
/// ([`crate::anim::LoopIndex::below`]) and over moved descendants below `root`
/// (whose own listing in `layout.moved` walks them). Returns `false` once it
/// has visited `budget` nodes; caller falls back to a whole sync while keeping
/// any `(anim_changed, band_changed)` already recorded.
fn retest_loops_below(
    (table, entries, rects, child_offsets): Geometry<'_>,
    anim: &mut crate::anim::AnimState,
    viewport: Size,
    frame: u32,
    root: NodeId,
    budget: &mut usize,
    changed: &mut (bool, bool),
) -> bool {
    if anim.loops.below(root) == 0 {
        return true;
    }
    let Some(mut nodes) = table.preorder(root) else {
        return true;
    };
    while let Some(id) = nodes.next() {
        let Some(left) = budget.checked_sub(1) else {
            return false;
        };
        *budget = left;
        if anim.loops.below(id) == 0 || (id != root && entries[id.index() as usize].moved == frame)
        {
            nodes.skip_children();
            continue;
        }
        if anim.loops.owns_any(id) {
            #[cfg(test)]
            {
                anim.loops.vis_climbs += 1;
            }
            let in_view = Phases::node_in_view(table, entries, rects, child_offsets, viewport, id);
            let (a, b) = anim.retest_loop_node(id, in_view);
            changed.0 |= a;
            changed.1 |= b;
        }
    }
    true
}

/// Re-test the visibility of each ambient or overlay-band loop strictly below
/// `port`, a node whose child offset changed (F-631, reusing F-630's scroll
/// log). Skips `port` itself (its own view does not depend on its child
/// offset), subtrees holding no loops, and children of another listed port
/// (which that port's own walk tests). Returns `false` once `budget` nodes
/// have been visited.
fn retest_loops_scrolled(
    (table, entries, rects, child_offsets): Geometry<'_>,
    anim: &mut crate::anim::AnimState,
    viewport: Size,
    port: NodeId,
    ports: &[u32; wake::SCROLL_LOG],
    budget: &mut usize,
    changed: &mut (bool, bool),
) -> bool {
    let Some(mut nodes) = table.preorder(port) else {
        return true;
    };
    while let Some(id) = nodes.next() {
        let Some(left) = budget.checked_sub(1) else {
            return false;
        };
        *budget = left;
        if anim.loops.below(id) == 0 {
            nodes.skip_children();
            continue;
        }
        if id == port {
            continue;
        }
        if anim.loops.owns_any(id) {
            #[cfg(test)]
            {
                anim.loops.vis_climbs += 1;
            }
            let in_view = Phases::node_in_view(table, entries, rects, child_offsets, viewport, id);
            let (a, b) = anim.retest_loop_node(id, in_view);
            changed.0 |= a;
            changed.1 |= b;
        }
        if ports.contains(&id.index()) {
            nodes.skip_children();
        }
    }
    true
}

/// Whether a flags change from `old` to `new` changes what a hit test
/// finds: `POINTER` takes hits, and the chain it finds asks its `CURSOR`
/// nodes. (`OVERLAY`, which orders the roots, is fixed at mount.)
const fn hit_flags_changed(old: NodeFlags, new: NodeFlags) -> bool {
    let hit = NodeFlags::POINTER.bits() | NodeFlags::CURSOR.bits();
    (old.bits() ^ new.bits()) & hit != 0
}

/// Set `lane`'s bit on `node` and list it, unless it is set; either way
/// the lane is definite (its check flag cleared). A Measure mark on a node
/// a dry run measured walks up: each such node's bit is cleared and its
/// parent's Measure marked, while the bit is set (dry query rule 2). A
/// retired id marks nothing and walks nothing: its slot's bit belongs to
/// the node mounted there since.
fn dirty(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) {
    dirty_as::<false>(table, work, node, lane);
}

/// [`dirty`] of a read edge's reader, whose edge's lane it marks (a write
/// it read). Only a node that runs Paint records a Paint edge, and
/// [`NodeFlags::PAINTS`] is fixed at mount, so its mark needs no filter
/// ([`paints_lane`]): every cell write's mark of a painting reader skips a
/// flags load (F-335).
fn dirty_read(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) {
    dirty_as::<true>(table, work, node, lane);
}

#[allow(clippy::inline_always)]
#[inline(always)]
fn dirty_as<const READ: bool>(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) {
    if mark::<READ>(table, work, node, lane)
        && lane == MEASURE
        && work.dry_used.get(node.index() as usize) == Some(&true)
        && !walks_no_further(work)
    {
        walk_dry(table, work, node);
    }
}

/// Rule 2's walk from `node`, whose `dry_used` bit is set: out of line,
/// so a mark with no dry run below pays one bit test.
#[inline(never)]
fn walk_dry(table: &mut NodeTable, work: &mut Work, node: NodeId) {
    let mut at = node;
    while let Some(used) = work.dry_used.get_mut(at.index() as usize)
        && std::mem::take(used)
        && let Some(parent) = table.node(at).and_then(NodeRef::parent)
    {
        mark::<false>(table, work, parent, MEASURE);
        at = parent;
    }
}

/// Set `lane`'s bit on `node` and list it, unless it is set, and make the
/// lane definite (its check flag cleared); returns whether `node` is
/// mounted. A Paint mark of a node that declared no segment sets nothing
/// ([`paints_lane`]); `READ`: a read edge's mark, whose reader runs its
/// lane ([`dirty_read`]), so only a debug build checks it. Always inline:
/// a mark makes no call it did not make before the rule 2 walk.
#[allow(clippy::inline_always)]
#[inline(always)]
fn mark<const READ: bool>(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) -> bool {
    let Some(node_ref) = table.node(node) else {
        return false;
    };
    if READ {
        // A planted table's stale id (`Mutant::GenerationStays`) can name
        // the plain node now in its slot: its mark is dropped, as a
        // filtered one is.
        #[cfg(feature = "mutants")]
        if table.planted() && !paints_lane(node_ref.flags(), lane) {
            return true;
        }
        debug_assert!(
            paints_lane(node_ref.flags(), lane),
            "{node:?} has a Paint read edge but declared no segment"
        );
    } else if lane == PAINT && !node_ref.flags().contains(NodeFlags::PAINTS) {
        // The flags are loaded for a Paint mark only.
        return true;
    }
    let depth = node_ref.depth();
    let bit = LaneBits::from_bits(1 << lane);
    let lanes = table.lanes_mut(node).expect("a mounted node");
    if lanes.contains(bit) {
        // Only a listed lane can carry a check flag, as each pop clears it,
        // or a sleeping node's ([`sleep`]): there the mark is remembered.
        work.clear_check(node, lane);
    } else {
        debug_assert!(!work.checked(node, lane), "an unlisted lane is check-dirty");
        lanes.insert(bit);
        work.push(table, lane, depth, node);
    }
    true
}

#[cfg(feature = "mutants")]
const fn walks_no_further(work: &Work) -> bool {
    work.no_dry_walk
}

#[cfg(not(feature = "mutants"))]
const fn walks_no_further(_work: &Work) -> bool {
    false
}

/// Whether a node with `flags` runs `lane`: every lane but Paint, and
/// Paint only on a node that declared a segment
/// ([`NodeFlags::PAINTS`]). A node with no segment draws nothing, so its
/// Paint has nothing to do, and Paint has no other effect: a mark of it is
/// dropped, and the node never paints.
#[allow(clippy::inline_always)]
#[inline(always)]
const fn paints_lane(flags: NodeFlags, lane: u8) -> bool {
    lane != PAINT || flags.contains(NodeFlags::PAINTS)
}

/// Make `node`'s `lane` check-dirty: set its bit, list it and set its
/// check flag, unless the lane is listed already (definite or checked). On
/// a node a dry run measured, a check-dirty Measure lane walks up as
/// [`dirty`]'s does only once a memo it read changes (the upgrade walk's,
/// [`Work::upgrade`]): a memo that stays equal changes no answer.
///
/// It comes only from a read edge, and a node with no segment never runs
/// Paint, so it records no Paint edge: no filter ([`paints_lane`]) is
/// needed here. Always inlined: [`Phases::propagate`]'s marks pay no call
/// now that the wake walk calls it too.
#[allow(clippy::inline_always)]
#[inline(always)]
fn check_mark(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) {
    let Some(node_ref) = table.node(node) else {
        return;
    };
    debug_assert!(
        paints_lane(node_ref.flags(), lane),
        "{node:?} has a Paint read edge but declared no segment"
    );
    let depth = node_ref.depth();
    let bit = LaneBits::from_bits(1 << lane);
    let lanes = table.lanes_mut(node).expect("a mounted node");
    if !lanes.contains(bit) {
        lanes.insert(bit);
        work.push(table, lane, depth, node);
        work.set_check(node, lane);
    }
}

impl Tree {
    fn mount(
        &mut self,
        parent: Option<NodeId>,
        at: At,
        spec: MountSpec,
        body: Box<dyn Body>,
    ) -> Result<NodeId, NodeError> {
        match self.table.mount(parent, at, spec) {
            Ok(node) => Ok(self.mounted(node, parent, spec, body)),
            Err(why) => Err(self.refuse(body, why)),
        }
    }

    /// A mount the table refused: its body goes, and its box stays.
    #[cold]
    #[inline(never)]
    fn refuse(&mut self, body: Box<dyn Body>, why: NodeError) -> NodeError {
        self.unseat(body);
        why
    }

    /// A pop-up's root at build depth `depth` ([`Kids::portal`]), as
    /// [`Self::mount`] mounts a root otherwise.
    fn mount_popup_root(
        &mut self,
        depth: u16,
        at: At,
        spec: MountSpec,
        body: Box<dyn Body>,
    ) -> Result<NodeId, NodeError> {
        match self.table.mount_popup_root(depth, at, spec) {
            Ok(node) => Ok(self.mounted(node, None, spec, body)),
            Err(why) => Err(self.refuse(body, why)),
        }
    }

    /// The tree's side of a mount the table made. Always inlined, so a
    /// plain mount's code is what it was.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn mounted(
        &mut self,
        node: NodeId,
        parent: Option<NodeId>,
        spec: MountSpec,
        body: Box<dyn Body>,
    ) -> NodeId {
        let asleep = Tree::asleep(&self.table, node);
        self.paint.mount(node, &self.table, asleep);
        self.work.mounted = true;
        if !asleep && self.paint.note_awake_added(1) {
            self.work.awake_grew = true;
        }
        let index = node.index() as usize;
        if self.bodies.len() <= index {
            self.bodies.resize_with(index + 1, || None);
            self.rects.resize(index + 1, [0.0; 4]);
            self.child_offsets.resize(index + 1, [0.0; 2]);
            self.entries.resize(index + 1, Entry::NONE);
            self.dry.resize(index + 1, Dry::default());
            self.work.dry_used.resize(index + 1, false);
            // Grown here, so a loop registered in a frame's Props never
            // grows them (F-631).
            self.anim.loops.grow_to(index + 1);
        }
        self.bodies[index] = Some(body);
        self.rects[index] = [0.0; 4];
        self.child_offsets[index] = [0.0; 2];
        // A new node in a reused slot has not built, nor been measured.
        self.entries[index] = Entry::NONE;
        self.entries[index].init_owed = spec.init;
        debug_assert_eq!(
            self.anim.loops.below(node),
            0,
            "{node:?} mounted in a slot with stale loop_below"
        );
        debug_assert!(
            !self.anim.loops.owns_any(node),
            "{node:?} mounted in a slot with stale own loops"
        );
        self.dry[index] = Dry::default();
        self.boxes.on_mount(index);
        self.work.dry_used[index] = false;
        if spec.flags.contains(NodeFlags::FOCUS_SCOPE) {
            self.made_scope(node);
        }
        if self
            .table
            .node(node)
            .is_some_and(|node| node.flags().contains(NodeFlags::PAINTS))
        {
            // It and its ancestors, up to the first one marked: their moves
            // are listed for Paint.
            let mut at = Some(node);
            while let Some(id) = at {
                let entry = &mut self.entries[id.index() as usize];
                if entry.paints {
                    break;
                }
                entry.paints = true;
                at = self.table.node(id).and_then(NodeRef::parent);
            }
        }
        let flags = self.table.node(node).map(NodeRef::flags);
        if flags.is_some_and(|flags| flags.contains(NodeFlags::WAKES)) {
            let paints = flags.is_some_and(|flags| flags.contains(NodeFlags::PAINTS));
            debug_assert!(
                paints,
                "{node:?} declared WAKES without a segment: it never paints"
            );
            // Reserved here, so an ask never allocates. A node without a
            // segment never paints, so it holds no entry.
            if paints {
                self.wakes.add(node);
                // It and each ancestor hold one more entry below: a move
                // of one, or a resize of one that clips, re-tests it
                // (F-621).
                for id in self.table.ancestors(node) {
                    self.wakes.add_below(id, 1);
                }
                if flags.is_some_and(|flags| flags.contains(NodeFlags::WALL)) {
                    self.wakes.add_wall(node);
                    self.anim_state |= WALL_READERS;
                }
            }
        }
        let depth = self.table.node(node).map_or(0, NodeRef::depth);
        self.deepest = self.deepest.max(depth);
        self.restructures += 1;
        // Under a sleeping parent the table gave it every lane's bit, so
        // these marks are owed, each to run when it wakes.
        self.work.reset_check(node);
        // Build to Props, and Semantics while it runs (F-230); while it is
        // off the mark is owed, and turned on it runs every node's.
        let lanes = 0b1_1111 | u8::from(self.semantics) << SEMANTICS;
        self.semantics_stale |= !self.semantics;
        self.dirty_all(node, LaneBits::from_bits(lanes));
        if !self.planted_no_parent_mark() {
            let last = self
                .table
                .node(node)
                .and_then(NodeRef::next_sibling)
                .is_none();
            let change = if last { Change::Append } else { Change::Other };
            self.mark_parent(parent, change);
        }
        node
    }

    /// A child of `parent` came, went or moved (`change`): its Measure and
    /// Place run, and its hit index is queued for upkeep.
    fn mark_parent(&mut self, parent: Option<NodeId>, change: Change) {
        if let Some(parent) = parent {
            dirty(&mut self.table, &mut self.work, parent, MEASURE);
            dirty(&mut self.table, &mut self.work, parent, PLACE);
            let children = self
                .table
                .children(parent)
                .map_or(0, |children| children.len());
            self.hits.restructure(parent, children, change);
        }
    }

    #[cfg(feature = "mutants")]
    const fn planted_no_parent_mark(&self) -> bool {
        self.no_parent_mark
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_no_parent_mark(&self) -> bool {
        false
    }

    #[cfg(feature = "mutants")]
    const fn planted_no_data_mark(&self) -> bool {
        self.no_data_mark
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_no_data_mark(&self) -> bool {
        false
    }

    /// Move `node` among its siblings; a new order marks the parent, and
    /// its hit index shifts in place or is queued. The order is unchanged
    /// exactly when the next sibling is.
    fn move_to(&mut self, node: NodeId, at: At, visits: &mut Visits) -> Result<(), NodeError> {
        let before = self.table.node(node).map(NodeRef::next_sibling);
        self.table.move_to(node, at)?;
        let after = self.table.node(node).map(NodeRef::next_sibling);
        if before != after {
            self.restructures += 1;
            let parent = self.table.node(node).and_then(NodeRef::parent);
            match parent {
                Some(parent) if self.hits.shift(parent, node, &self.table, visits) => {
                    dirty(&mut self.table, &mut self.work, parent, MEASURE);
                    dirty(&mut self.table, &mut self.work, parent, PLACE);
                }
                _ => self.mark_parent(parent, Change::Other),
            }
        }
        Ok(())
    }

    /// Give `node` `data` for its parent's layout; a change runs the
    /// parent's Measure and Place. Returns the old data.
    fn set_parent_data(&mut self, node: NodeId, data: ParentData) -> Result<ParentData, NodeError> {
        let parent = self.table.node(node).ok_or(NodeError::Stale)?.parent();
        Ok(self.give_data(node, parent, data))
    }

    /// [`Self::set_parent_data`] for a mounted `node` whose parent the
    /// caller knows: a reconcile's naming call, which holds the child it
    /// named, so the write looks nothing up (F-369). Returns the old data.
    #[inline]
    fn give_data(&mut self, node: NodeId, parent: Option<NodeId>, data: ParentData) -> ParentData {
        debug_assert_eq!(
            self.table.node(node).map(NodeRef::parent),
            Some(parent),
            "the data's node is mounted under the parent given"
        );
        let old = std::mem::replace(&mut self.entries[node.index() as usize].data, data);
        if old != data
            && !self.planted_no_data_mark()
            && let Some(parent) = parent
        {
            // Not `mark_parent`, which marks a change to the parent's
            // children (a mount, an unmount or a move); new data is not one.
            dirty(&mut self.table, &mut self.work, parent, MEASURE);
            dirty(&mut self.table, &mut self.work, parent, PLACE);
        }
        old
    }

    /// Give `node` node-level [`BoxProps`]; passing [`BoxProps::NONE`] clears
    /// the box and recycles its slab slot. Returns the old box props.
    fn set_box_props(&mut self, node: NodeId, boxp: BoxProps) -> Result<BoxProps, NodeError> {
        let parent = self.table.node(node).ok_or(NodeError::Stale)?.parent();
        Ok(self.give_box(node, parent, true, boxp))
    }

    /// Write `node`'s box record when `parent` is already known (reconcile's
    /// `child_named_hints` and `set_box_props`). The common unboxed path
    /// (`!has_box` and `slot == 0`) tests one byte and one `u32`.
    #[inline]
    fn give_box(
        &mut self,
        node: NodeId,
        parent: Option<NodeId>,
        has_box: bool,
        boxp: BoxProps,
    ) -> BoxProps {
        let i = node.index() as usize;
        let raw = self.boxes.index[i];
        let old_slot = raw & measure::BOX_SLOT_MASK;
        if !has_box && old_slot == 0 {
            return BoxProps::NONE;
        }
        self.give_box_slow(node, parent, i, raw, old_slot, has_box, boxp)
    }

    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn give_box_slow(
        &mut self,
        node: NodeId,
        parent: Option<NodeId>,
        i: usize,
        old_raw: u32,
        old_slot: u32,
        has_box: bool,
        boxp: BoxProps,
    ) -> BoxProps {
        debug_assert_eq!(
            self.table.node(node).map(NodeRef::parent),
            Some(parent),
            "the box's node is mounted under the parent given"
        );
        let boxp = if has_box {
            boxp.sanitized()
        } else {
            BoxProps::NONE
        };
        let want_box = has_box && !boxp.is_none();
        #[cfg(feature = "mutants")]
        let skip_mark = self.boxes.no_box_mark;
        #[cfg(not(feature = "mutants"))]
        let skip_mark = false;

        match (old_slot, want_box) {
            (0, false) => BoxProps::NONE,
            (0, true) => {
                let bounds_changed = boxp.has_bounds();
                // Box added. With no rebox pending, the last commit ran
                // unboxed, under its outer constraints: they seed the slot's
                // inner, so `BuildCx::constraints()` sees what that commit ran
                // under and the next commit run compares against them
                // exactly (a box that does not bind asks no second round). A
                // rebox pending from a box removed since the last commit is
                // kept: the slot's inner is then not what that commit ran
                // under, so the next run must fire both compares.
                let slot = self.boxes.alloc(boxp, self.entries[i].committed);
                self.boxes.index[i] = slot | (old_raw & measure::BOX_REBOX);
                if old_raw == 0 {
                    self.boxes.active_or_rebox += 1;
                }
                if !skip_mark {
                    if bounds_changed {
                        dirty(&mut self.table, &mut self.work, node, MEASURE);
                    }
                    if boxp.set != 0
                        && let Some(parent) = parent
                    {
                        dirty(&mut self.table, &mut self.work, parent, MEASURE);
                        dirty(&mut self.table, &mut self.work, parent, PLACE);
                    }
                }
                BoxProps::NONE
            }
            (slot, false) => {
                // Box removed: recycle the slab slot. The next commit runs
                // unboxed and compares against the outer constraints, so on a
                // committed node whose last commit ran under other inner
                // constraints (the box bound it, or a rebox is pending) leave
                // `BOX_REBOX` set: `reads_constraints` and text repaint both
                // fire once. Otherwise clear `index[i]` now, so
                // `boxes.is_empty()` stays exact.
                let removed = self.boxes.slots[(slot - 1) as usize];
                let old = removed.props;
                let bounds_changed = old.has_bounds();
                let committed = self.entries[i].committed;
                let rebox = committed.is_some()
                    && ((old_raw & measure::BOX_REBOX) != 0 || removed.inner != committed);
                self.boxes.free.push(slot);
                if rebox {
                    self.boxes.index[i] = measure::BOX_REBOX;
                } else {
                    self.boxes.index[i] = 0;
                    debug_assert!(self.boxes.active_or_rebox > 0);
                    self.boxes.active_or_rebox -= 1;
                }
                if !skip_mark {
                    if bounds_changed || rebox {
                        dirty(&mut self.table, &mut self.work, node, MEASURE);
                    }
                    if old.set != 0
                        && let Some(parent) = parent
                    {
                        dirty(&mut self.table, &mut self.work, parent, MEASURE);
                        dirty(&mut self.table, &mut self.work, parent, PLACE);
                    }
                }
                old
            }
            (slot, true) => {
                let slot_ref = &mut self.boxes.slots[(slot - 1) as usize];
                if slot_ref.props == boxp {
                    return boxp;
                }
                let old = std::mem::replace(&mut slot_ref.props, boxp);
                let bounds_changed =
                    old.min != boxp.min || old.max != boxp.max || old.aspect != boxp.aspect;
                let inset_changed = old.set != boxp.set || old.inset != boxp.inset;
                if !skip_mark {
                    if bounds_changed {
                        dirty(&mut self.table, &mut self.work, node, MEASURE);
                    }
                    if inset_changed && let Some(parent) = parent {
                        dirty(&mut self.table, &mut self.work, parent, MEASURE);
                        dirty(&mut self.table, &mut self.work, parent, PLACE);
                    }
                }
                old
            }
        }
    }

    /// Replace `node`'s flags but the ones fixed at mount and the core's
    /// own ([`NodeFlags::AT_MOUNT`], `OVERLAY` among them, so the overlay
    /// edges keep their order): a change to what a hit test finds is a
    /// restructure.
    fn set_flags(&mut self, node: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        let old = self.table.set_flags(node, flags)?;
        // Compare with what the node holds now, its fixed flags kept.
        let new = self.table.node(node).map_or(old, |node| node.flags());
        if hit_flags_changed(old, new) {
            self.restructures += 1;
        }
        Ok(old)
    }

    /// Replace `node`'s record reserve, and size its paint chunk to the new
    /// reserve now, in Build, before its Paint. Returns the old reserve.
    fn set_reserve(
        &mut self,
        node: NodeId,
        reserve: RecordReserve,
    ) -> Result<RecordReserve, NodeError> {
        let old = self.table.set_reserve(node, reserve)?;
        let Self { table, paint, .. } = self;
        let asleep = Tree::asleep(table, node);
        paint.set_reserve(node, reserve, table, asleep);
        Ok(old)
    }

    fn dirty_all(&mut self, node: NodeId, lanes: LaneBits) {
        for lane in 0..LANES as u8 {
            if lanes.contains(LaneBits::from_bits(1 << lane)) {
                dirty(&mut self.table, &mut self.work, node, lane);
            }
        }
    }

    fn unmount(
        &mut self,
        edges: &mut Edges,
        visits: &mut Visits,
        gone: &mut Vec<NodeId>,
        mut text: Option<&mut text::WindowText>,
        node: NodeId,
        mut removed: impl FnMut(Unmounted),
    ) -> Result<u32, NodeError> {
        gone.clear();
        let parent = self.table.node(node).and_then(NodeRef::parent);
        // Its subtree's wake entries leave its ancestors' counts (F-621).
        let below = self.wakes.below(node);
        if below > 0
            && let Some(parent) = parent
        {
            for id in self.table.ancestors(parent) {
                self.wakes.add_below(id, -i64::from(below));
            }
        }
        let had_wall = self.has_wall_readers();
        // Its subtree's ambient and band loops leave its ancestors' counts
        // (F-631). The flag is current here: it goes stale only inside
        // Props (`PropsCx::play_band` until `finish_props_band`), where
        // nothing unmounts.
        let loop_below = if self.has_ambient() {
            let n = self.anim.loops.below(node);
            if n > 0
                && let Some(parent) = parent
            {
                for id in self.table.ancestors(parent) {
                    self.anim.loops.add_below(id, -i64::from(n));
                }
            }
            n
        } else {
            0
        };
        let Self {
            table,
            paint,
            wakes,
            anim_state,
            bodies,
            overlay,
            ..
        } = self;
        let count = table.unmount_with_lanes(node, |node, lanes| {
            if !lanes.contains(sleep::ASLEEP) {
                paint.note_awake_removed(1);
            }
            gone.push(node.id);
            Self::gone_hooks(overlay, bodies, node.flags, node.id);
            if paint.unmount(&node) {
                unmount_wake(wakes, anim_state, node.id);
            }
            removed(node);
        })?;
        if had_wall && !self.has_wall_readers() {
            self.paint.scratch.time.wall_ns = None;
        }
        for &node in gone.iter() {
            edges.unmount(&self.table, node, visits);
            // A node mounted in its slot holds no entry below (F-621, F-631).
            self.wakes.forget_below(node);
            if loop_below > 0 {
                self.anim.loops.forget_node(node);
            } else {
                debug_assert_eq!(self.anim.loops.below(node), 0);
                debug_assert!(!self.anim.loops.owns_any(node));
            }
            if let Some(body) = self.bodies[node.index() as usize].take() {
                self.unseat(body);
            }
            self.child_offsets[node.index() as usize] = [0.0; 2];
            self.boxes.release(node.index() as usize);
            self.hits.gone(node);
        }
        if let Some(text) = text.as_deref_mut() {
            text.on_unmount(gone);
        }
        if self.has_anim_or_band() {
            self.unmount_anim(gone, loop_below);
        } else {
            debug_assert_eq!(loop_below, 0, "unmounted loops without anim or band flags");
        }
        if !self.anim.ranges.is_empty() {
            self.anim.ranges.unmounted(gone);
        }
        self.work.unmounted(&self.table, count);
        self.restructures += 1;
        self.mark_parent(parent, Change::Other);
        // A pop-up's root unmounted by hand (a lease, its own handler): its
        // entry goes with it. A close the core makes dropped it first.
        if parent.is_none() && self.overlay.is_some() {
            self.forget_popup(node);
        }
        // Its walk met a pop-up's owner or anchor: their pop-ups close or
        // are dismissed now, with the walk done.
        if self.owes_popup_settle() {
            self.settle_popups(edges, visits, gone, text);
        }
        Ok(count)
    }

    #[inline]
    pub(crate) const fn has_anim(&self) -> bool {
        self.anim_state & ANIM_HAS_ANY != 0
    }

    #[inline]
    pub(crate) const fn has_band(&self) -> bool {
        self.anim_state & ANIM_HAS_BAND != 0
    }

    #[inline]
    pub(crate) const fn has_anim_or_band(&self) -> bool {
        self.anim_state & (ANIM_HAS_ANY | ANIM_HAS_BAND) != 0
    }

    #[inline]
    pub(crate) const fn has_ambient(&self) -> bool {
        self.anim_state & ANIM_HAS_AMBIENT != 0
    }

    #[inline]
    const fn is_sampled_frame(&self) -> bool {
        self.anim_state & ANIM_SAMPLED_BIT != 0
    }

    #[inline]
    const fn is_occluded(&self) -> bool {
        self.anim_state & ANIM_OCCLUDED != 0
    }

    #[inline]
    const fn needs_anim_frame(&self) -> bool {
        self.anim_state & ANIM_NEEDS_FRAME != 0
    }

    #[inline]
    pub(crate) fn sync_anim_flags(&mut self) {
        let mut bits = self.anim_state
            & !(ANIM_HAS_ANY | ANIM_HAS_AMBIENT | ANIM_HAS_BAND | ANIM_OCCLUDED | ANIM_NEEDS_FRAME);
        if !self.anim.table.is_empty() {
            bits |= ANIM_HAS_ANY;
        }
        if self.anim.has_ambient() {
            bits |= ANIM_HAS_AMBIENT;
        }
        if self.anim.band.has_entries_or_published() {
            bits |= ANIM_HAS_BAND;
        }
        if self.anim.table.is_occluded() {
            bits |= ANIM_OCCLUDED;
        }
        if self.anim.needs_frame_pass() {
            bits |= ANIM_NEEDS_FRAME;
        }
        self.anim_state = bits;
    }

    #[inline]
    const fn motion_mode(&self) -> MotionMode {
        match (self.anim_state & ANIM_MODE_MASK) >> ANIM_MODE_SHIFT {
            1 => MotionMode::Calm,
            2 => MotionMode::Off,
            _ => MotionMode::Full,
        }
    }

    #[inline]
    fn set_motion_mode_inline(&mut self, mode: MotionMode) {
        self.paint.scratch.time.motion = mode;
        let bits = match mode {
            MotionMode::Full => 0,
            MotionMode::Calm => 1,
            MotionMode::Off => 2,
        } << ANIM_MODE_SHIFT;
        self.anim_state = (self.anim_state & !ANIM_MODE_MASK) | bits;
    }

    #[inline]
    const fn set_sampled_frame(&mut self, on: bool) {
        if on {
            self.anim_state |= ANIM_SAMPLED_BIT;
        } else {
            self.anim_state &= !ANIM_SAMPLED_BIT;
        }
    }

    /// Some Paint wake is pending.
    #[inline]
    const fn wakes_pending(&self) -> bool {
        self.anim_state & WAKES_PENDING != 0
    }

    /// Some `NodeFlags::WALL` node is mounted (MT-7b).
    #[inline]
    const fn has_wall_readers(&self) -> bool {
        self.anim_state & WALL_READERS != 0
    }

    /// Store the Paint wake that `node`'s Paint just asked (the earliest,
    /// held in the painter's scratch, or [`wake::NONE`]) into its entry,
    /// `slot`, and take the scratch's ask back to none. Called after each
    /// Paint of a `WAKES` node, out of line. A wake turning pending tests
    /// the node's view once (its rect is final in Paint).
    #[inline(never)]
    fn store_wake(&mut self, node: NodeId, slot: u32) {
        let Self {
            table,
            entries,
            rects,
            child_offsets,
            offset_epoch,
            paint,
            wakes,
            anim_state,
            ..
        } = self;
        let ask = std::mem::replace(&mut paint.scratch.ask, wake::NONE);
        wakes.stats.stores += 1;
        debug_assert_eq!(wakes.nodes[slot as usize], node);
        let turn = wakes.store(slot, ask);
        if turn != 0 {
            if turn > 0 {
                let in_view = Phases::node_in_view(
                    table,
                    entries,
                    rects,
                    child_offsets,
                    wakes.viewport,
                    node,
                );
                wakes.cull_pending(slot, in_view);
                // The first pending entry was tested at this scroll and
                // this viewport: the next frame's sync owes it nothing
                // (while one is pending, every sync keeps the epoch and the
                // viewport).
                if wakes.pending == 1 {
                    wakes.seen_epoch = *offset_epoch;
                    wakes.tested_viewport = wakes.viewport;
                }
            }
            *anim_state = wake_bits(*anim_state, wakes);
        }
    }

    /// Debug builds, after a scoped re-cull: each pending wake's culling
    /// (its live wake none) is a fresh view test's (F-621), and, with
    /// `exact` (no Paint marked: a marked wake's store makes it exact,
    /// F-630), the earliest is exact unless owed.
    #[cfg(debug_assertions)]
    fn debug_assert_culls_fresh(&self, exact: bool) {
        let wakes = &self.wakes;
        for (slot, &node) in wakes.nodes.iter().enumerate() {
            if wakes.at[slot] == wake::NONE {
                continue;
            }
            let in_view = Phases::node_in_view(
                &self.table,
                &self.entries,
                &self.rects,
                &self.child_offsets,
                wakes.viewport,
                node,
            );
            debug_assert_eq!(
                wakes.is_culled(slot),
                !in_view,
                "{node:?}'s culling is stale after the scoped re-cull"
            );
        }
        debug_assert!(
            !exact || wakes.stale || wakes.earliest == wakes.min(),
            "the earliest wake is not exact after the scoped re-cull"
        );
        if exact {
            wakes.debug_assert_blocks();
        }
    }

    /// Cold slow path: drop animation, looping, and overlay-band emitter
    /// registrations for unmounted nodes (`O(channels)` per node + single
    /// `O(band)` pass over live emitters).
    #[cold]
    #[inline(never)]
    fn unmount_anim(&mut self, gone: &[NodeId], expected_loops: u32) {
        let mut removed_loops = 0usize;
        if self.has_anim() {
            // A `min` the batch took is rebuilt once, at the next frame
            // (review S1).
            for &node in gone {
                let (_, ambient) = self.anim.table.unmount_tracked(node);
                removed_loops += ambient;
            }
        }
        if self.has_band() {
            let (_, ambient) = self.anim.band.retire_unmounted(&self.table);
            removed_loops += ambient;
        }
        debug_assert_eq!(
            removed_loops, expected_loops as usize,
            "unmounted loop count drifted from LoopIndex::below"
        );
        if !self.anim.has_ambient() {
            self.anim.loops.clear_dirty();
        }
        self.sync_anim_flags();
    }

    /// Debug builds: verify `LoopIndex` subtree and own counts match the exact
    /// set of live ambient and overlay-band loops with zero heap allocation
    /// (F-631). Proved by structural induction: every live loop's owner has
    /// exact `own_*`, every mounted node satisfies `below(id) == own_total(id)
    /// + sum(below(child))`, and every unmounted slot holds 0.
    #[cfg(debug_assertions)]
    fn debug_assert_loop_counts(&self) {
        let len = self.entries.len().max(self.anim.loops.debug_below_len());
        self.anim.table.for_each_ambient_node(|node| {
            debug_assert!(
                self.table.contains(node),
                "ambient loop on unmounted {node:?}"
            );
            debug_assert!(
                self.anim.loops.own_anim_at(node.index()) > 0,
                "LoopIndex::own_anim missing live ambient loop on {node:?}"
            );
        });
        self.anim.band.for_each_ambient_owner(|node| {
            debug_assert!(self.table.contains(node), "band loop on unmounted {node:?}");
            debug_assert!(
                self.anim.loops.own_band_at(node.index()) > 0,
                "LoopIndex::own_band missing live band loop on {node:?}"
            );
        });
        for idx in 0..len {
            let idx_u32 = idx as u32;
            let own_anim = self.anim.loops.own_anim_at(idx_u32);
            if own_anim > 0 {
                let mut exact = 0u32;
                self.anim.table.for_each_ambient_node(|node| {
                    if node.index() == idx_u32 {
                        exact += 1;
                    }
                });
                debug_assert_eq!(own_anim, exact, "LoopIndex::own_anim drifted at slot {idx}");
            }
            let own_band = self.anim.loops.own_band_at(idx_u32);
            if own_band > 0 {
                let mut exact = 0u32;
                self.anim.band.for_each_ambient_owner(|node| {
                    if node.index() == idx_u32 {
                        exact += 1;
                    }
                });
                debug_assert_eq!(own_band, exact, "LoopIndex::own_band drifted at slot {idx}");
            }
            if let Some(id) = self.table.id_at(idx_u32) {
                let mut expected_below = own_anim + own_band;
                if let Some(children) = self.table.children(id) {
                    for child in children.iter() {
                        expected_below += self.anim.loops.below(child);
                    }
                }
                debug_assert_eq!(
                    self.anim.loops.below_at(idx_u32),
                    expected_below,
                    "LoopIndex::below drifted at {id:?} (slot {idx})"
                );
            } else {
                debug_assert_eq!(
                    self.anim.loops.below_at(idx_u32),
                    0,
                    "unmounted slot {idx} kept non-zero LoopIndex::below"
                );
                debug_assert!(
                    !self.anim.loops.owns_any_at(idx_u32),
                    "unmounted slot {idx} kept non-zero LoopIndex::own"
                );
            }
        }
    }

    /// Debug builds: after a scoped visibility sync, verify every ambient and
    /// band loop matches a fresh `node_in_view` test and all counts are exact
    /// (F-631).
    #[cfg(debug_assertions)]
    fn debug_assert_loop_vis_fresh(&self, viewport: Size) {
        self.debug_assert_loop_counts();
        let is_vis = |node: NodeId| {
            Phases::node_in_view(
                &self.table,
                &self.entries,
                &self.rects,
                &self.child_offsets,
                viewport,
                node,
            )
        };
        self.anim.table.debug_assert_visibility_fresh(is_vis);
        self.anim.band.debug_assert_visibility_fresh(is_vis);
    }

    /// `node`'s body if it is a `B`, a reconcile's child's seen through.
    fn body_mut<B: Body>(&mut self, node: NodeId) -> Option<&mut B> {
        if !self.table.contains(node) {
            return None;
        }
        let body: &mut dyn Body = self.bodies[node.index() as usize].as_deref_mut()?;
        if seat::seated::<B>(body).is_some() {
            return seat::seated_mut(body);
        }
        body.bound_body_mut(seal::Hidden(()))?.downcast_mut()
    }

    /// `node`'s body if it is a `B`, a reconcile's child's seen through.
    fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        if !self.table.contains(node) {
            return None;
        }
        let body: &dyn Body = self.bodies[node.index() as usize].as_deref()?;
        match seat::seated(body) {
            Some(body) => Some(body),
            None => body.bound_body(seal::Hidden(()))?.downcast_ref(),
        }
    }
}

/// An inbox a state owns: drained by the frame's ingest into the state.
trait Ingest: Send {
    fn drain(&mut self, budget: Budget, states: &mut States, marks: &mut Marks) -> usize;
    /// The state that owns it.
    fn owner(&self) -> StateKey;
    /// Its id in the window's change set.
    fn id(&self) -> CellId;
}

struct OwnedInbox<E, S> {
    inbox: Inbox<E>,
    state: StateId<S>,
    apply: fn(&mut S, &mut Marks, &mut E),
}

impl<E: Send + 'static, S: Send + 'static> Ingest for OwnedInbox<E, S> {
    fn drain(&mut self, budget: Budget, states: &mut States, marks: &mut Marks) -> usize {
        let apply = self.apply;
        match states.get_mut(self.state) {
            Some(state) => {
                self.inbox
                    .drain(budget, |event| apply(state, marks, event))
                    .applied
            }
            // Not reached: removing a state drops its inboxes, and a
            // removed state owns none (`Lease::own_inbox`).
            None => self.inbox.drain(budget, |_| {}).applied,
        }
    }

    fn owner(&self) -> StateKey {
        self.state.key()
    }

    fn id(&self) -> CellId {
        self.inbox.id()
    }
}

/// A latest map a state owns: drained by the frame's ingest into the
/// state, as an inbox is.
struct OwnedMap<K, V, S> {
    map: LatestMap<K, V>,
    state: StateId<S>,
    apply: fn(&mut S, &mut Marks, K, V),
}

impl<K: DenseKey + 'static, V: Copy + Send + 'static, S: Send + 'static> Ingest
    for OwnedMap<K, V, S>
{
    fn drain(&mut self, budget: Budget, states: &mut States, marks: &mut Marks) -> usize {
        let apply = self.apply;
        match states.get_mut(self.state) {
            Some(state) => {
                self.map
                    .drain(budget, |key, value| apply(state, marks, key, value))
                    .applied
            }
            // Not reached, as for an inbox.
            None => self.map.drain(budget, |_, _| {}).applied,
        }
    }

    fn owner(&self) -> StateKey {
        self.state.key()
    }

    fn id(&self) -> CellId {
        self.map.id()
    }
}

/// The inboxes states own, by slot: a removed state's slots are empty
/// until an inbox takes them again.
#[derive(Default)]
struct Inboxes {
    owned: Vec<Option<Box<dyn Ingest>>>,
    /// The empty slots.
    free: Vec<u32>,
    /// Each inbox's demand: the summaries of the sources its ingests have
    /// marked, gathered (`None`, read as Structural, until one marks a
    /// source someone reads).
    class: Vec<Option<u8>>,
    /// A cell id's inbox, or `u32::MAX`.
    by_id: Vec<u32>,
    /// Inboxes with events this frame.
    due: Vec<u32>,
    /// The inbox that went first in the last frame with two or more due:
    /// the next such frame starts past it.
    first: Option<u32>,
}

impl Inboxes {
    fn of(&self, id: CellId) -> Option<usize> {
        let at = *self.by_id.get(id.index())?;
        (at != u32::MAX).then_some(at as usize)
    }

    /// Order `due` for this frame's ingest: sorted, then turned to start
    /// past the inbox that went first in the last frame with two or more
    /// due, so inboxes the budget cannot all serve take turns at going
    /// first (F-151). A frame with one due leaves the turn as it was.
    fn order_due(&mut self) {
        self.due.sort_unstable();
        if self.due.len() < 2 {
            return;
        }
        let start = self.first.map_or(0, |first| {
            let past = self.due.partition_point(|&inbox| inbox <= first);
            if past == self.due.len() { 0 } else { past }
        });
        self.due.rotate_left(start);
        self.first = Some(self.due[0]);
    }

    /// Give `inbox` a slot, an empty one first, and note in `states` that
    /// its state owns one: only such a state's removal scans the inboxes,
    /// so every owned inbox, latest map and row table comes in here.
    fn insert(&mut self, states: &mut States, inbox: Box<dyn Ingest>) {
        states.note_inbox(inbox.owner());
        let id = inbox.id().index();
        let slot = match self.free.pop() {
            Some(slot) => {
                self.owned[slot as usize] = Some(inbox);
                self.class[slot as usize] = None;
                slot
            }
            None => {
                self.owned.push(Some(inbox));
                self.class.push(None);
                // So that no removal grows it, inside a frame or out.
                self.free.reserve(self.owned.len());
                u32::try_from(self.owned.len() - 1).expect("fewer than 2^32 inboxes")
            }
        };
        self.by_id[id] = slot;
    }

    /// Drop the inboxes `owner` owns: each is closed, so its producers get
    /// their events back, and its id is freed. O(inboxes).
    fn remove(&mut self, owner: StateKey) {
        for (slot, entry) in self.owned.iter_mut().enumerate() {
            if entry.as_ref().is_some_and(|inbox| inbox.owner() == owner)
                && let Some(inbox) = entry.take()
            {
                // Unrouted before the id is freed: a cell may take the id
                // as soon as it is.
                self.by_id[inbox.id().index()] = u32::MAX;
                self.class[slot] = None;
                self.free.push(slot as u32);
                drop(inbox);
            }
        }
    }
}

/// A window's phases: its node table and bodies, cell rows, edges,
/// states, work lists, queued writes and visit counts. See the module
/// doc.
pub struct Phases {
    config: Config,
    rows: Rows,
    tree: Tree,
    edges: Edges,
    states: States,
    memos: Memos,
    /// Boxed (like `Tree::paint` and `Tree::anim`): keeps `Phases` and the
    /// timing tool's stack-held `HitLoad` comfortably below ARM64's 4 KiB
    /// immediate stack-offset limit; `take_with` skips it whenever nothing
    /// changed off-thread.
    inboxes: Box<Inboxes>,
    queue: Queue,
    marks: Marks,
    /// The read logs: level 0 for every lane's run, and one more for each
    /// nested Measure run, sized before the Measure pass to the deepest
    /// depth plus one.
    levels: Vec<Log>,
    layout: Layout,
    /// Build's copy of a reader's previous reads (its writer may change
    /// other nodes' edges).
    prev: Vec<Fwd>,
    gone: Vec<NodeId>,
    /// The subtree a moved non-root re-paints, listed before it is marked.
    walk: Vec<NodeId>,
    changed: Vec<CellId>,
    deferred: Vec<(NodeId, u8)>,
    /// The propagation's number, for the edges' walk-once stamps (0:
    /// never walked).
    pass: u32,
    /// The frame's number, for the Build stamps (0: never built).
    number: u32,
    visits: Visits,
    root: NodeId,
    input: dispatch::InputState,
    /// The text engine, when [`Config::text`] is set: boxed, as an engine
    /// is large and `Phases` moves whole.
    text: Option<Box<text::WindowText>>,
    /// The window's host outbox, which every `HostCall` also holds
    /// ([`crate::host`], host-seam note B1a); it closes as `Phases` drop.
    host: crate::host::WindowOutbox,
}

// The size a release build runs with, which lays out the frame's loads.
// The tests' pin (`tests/support/phases_size.rs`) counts each id's debug
// tag, so a growth that only a release build has stops here. The crate's
// own tests are left out: their build carries the overflow counters too.
#[cfg(not(any(test, debug_assertions, feature = "mutants", feature = "counters")))]
const _: () = assert!(size_of::<Phases>() == 3648);

/// Zero-sized placeholder mounted at the root node by [`Phases::unrooted`]
/// until [`Unrooted::root`] installs the real body.
struct NoRoot;

impl Body for NoRoot {}

/// A window with no root body yet: its states, palette and root node exist,
/// and no frame can run ([`Phases::unrooted`]).
///
/// ```compile_fail,E0599
/// use kui_core::phase::{Config, Phases};
/// use kui_records::FrameDelta;
///
/// let mut unrooted = Phases::unrooted(Config::default(), || {}, |_| {});
/// let mut delta = FrameDelta::new();
/// unrooted.frame(true, &mut delta);
/// ```
#[derive(Debug)]
pub struct Unrooted(Phases);

impl Unrooted {
    /// Edit the window outside a frame before giving the root node its body:
    /// insert states, set palette entries, attach inboxes and latest maps,
    /// mount overlays, or set flags on [`Lease::root`].
    pub const fn lease(&mut self) -> Lease<'_> {
        self.0.lease()
    }

    /// Lay out in a viewport of `width` by `height` device pixels at `scale`
    /// device pixels per logical unit ([`Phases::set_viewport`]).
    ///
    /// # Panics
    ///
    /// When `scale` is not finite and positive.
    pub fn set_viewport(&mut self, width: u32, height: u32, scale: f32) {
        self.0.set_viewport(width, height, scale);
    }

    /// Set the OS [`MotionMode`] cap before setup runs
    /// ([`Phases::set_motion_cap`]), so the setup's lease already reads the
    /// effective mode and no app call made in it can lift the cap.
    pub fn set_motion_cap(&mut self, cap: MotionMode) {
        self.0.set_motion_cap(cap);
    }

    /// Give the root node its body: the window is whole.
    #[must_use]
    pub fn root(mut self, body: impl Body) -> Phases {
        let index = self.0.root.index() as usize;
        self.0.tree.bodies[index] = Some(self.0.tree.seat(body));
        self.0
    }
}

impl Phases {
    /// A window with `config`, whose off-thread writes call `wake`, and one
    /// root node showing `root`. The first frame runs it in Build to Props.
    ///
    /// # Panics
    ///
    /// If `config.cells` is 0 or past `u32::MAX`.
    pub fn new(config: Config, wake: impl Fn() + Send + Sync + 'static, root: impl Body) -> Self {
        Self::with_feed(config, wake, |_| {}, root)
    }

    /// [`Self::new`], with the window's `feed` waker, which its inboxes
    /// and latest maps call when data waits and when an inbox fills up
    /// ([`Changes::with_feed`]): a covered window ingests on it
    /// ([`Self::ingest`]).
    ///
    /// # Panics
    ///
    /// If `config.cells` is 0 or past `u32::MAX`.
    pub fn with_feed(
        config: Config,
        wake: impl Fn() + Send + Sync + 'static,
        feed: impl Fn(Feed) + Send + Sync + 'static,
        root: impl Body,
    ) -> Self {
        Self::unrooted(config, wake, feed).root(root)
    }

    /// A window whose root body is given after its states and initial viewport
    /// are set up ([`Unrooted::root`]).
    ///
    /// # Panics
    ///
    /// If `config.cells` is 0 or past `u32::MAX`.
    pub fn unrooted(
        config: Config,
        wake: impl Fn() + Send + Sync + 'static,
        feed: impl Fn(Feed) + Send + Sync + 'static,
    ) -> Unrooted {
        let changes = Changes::with_feed(config.cells, "Config::cells", wake, feed);
        // The set rounds its capacity up: cell ids run to it, and the
        // locals' ids start past it.
        let capacity = changes.capacity();
        let cells = u32::try_from(capacity).expect("Config::cells fits a u32");
        let shown = config.shown_nodes();
        let mut tree = Tree {
            table: NodeTable::with_capacity(config.nodes, config.rows),
            paint: Box::new(Painter::new(config.nodes, shown)),
            bodies: Vec::with_capacity(config.nodes),
            spare_bodies: Box::default(),
            rects: Vec::with_capacity(config.nodes),
            child_offsets: Vec::with_capacity(config.nodes),
            offset_epoch: 0,
            entries: Vec::with_capacity(config.nodes),
            dry: Vec::with_capacity(config.nodes),
            boxes: Box::new(measure::BoxStore::with_capacity(config.nodes)),
            deepest: 0,
            restructures: 0,
            cursor_rebound: false,
            anim_state: 0,
            wakes: Box::new(wake::Wakes::new(config.nodes)),
            work: {
                let mut work = Work {
                    dry_used: Vec::with_capacity(config.nodes),
                    ..Work::default()
                };
                work.fit_kept(config.nodes);
                work.fit_awake(shown);
                work
            },
            anim: Box::new(AnimState::new(config.nodes)),
            hits: hit::Hits::new(config.hit_index),
            keyed: reconcile::Keyed::default(),
            overlay: None,
            focus: None,
            reads_focus: false,
            semantics: false,
            semantics_stale: true,
            #[cfg(feature = "mutants")]
            no_parent_mark: false,
            #[cfg(feature = "mutants")]
            no_data_mark: false,
        };
        // The window's root is a segment root: it may paint the window's
        // background. Mount a zero-sized placeholder until `Unrooted::root`.
        let root = tree
            .mount(
                None,
                At::End,
                MountSpec::new(NodeKind::new(0)).segment(SegmentSpec {
                    overlay: false,
                    root: true,
                }),
                Box::new(NoRoot),
            )
            .expect("an empty table mounts a root");
        let text = config
            .text
            .as_ref()
            .map(|text| Box::new(text::WindowText::new(text, config.nodes, &changes)));
        // The states first: the locale facts' locals take the first source
        // ids past the cells', and the read edges' columns are sized past
        // them, so the first frame that reads one grows none.
        let states = States::new(cells);
        Unrooted(Self {
            rows: Rows::new(&changes),
            tree,
            edges: Edges::new(config.nodes, states.sources_end() as usize),
            states,
            memos: Memos::new(config.recheck_memos),
            inboxes: Box::new(Inboxes {
                by_id: vec![u32::MAX; capacity],
                ..Inboxes::default()
            }),
            queue: Queue::with_capacity(crate::paint::props_asks(shown)),
            marks: Marks::with_bar(config.menu_bar).with_room(MARKS_ROOM),
            levels: vec![Log::new()],
            layout: Layout::new(config.nodes, shown),
            prev: Vec::new(),
            gone: Vec::new(),
            walk: Vec::with_capacity(shown),
            changed: Vec::with_capacity(capacity),
            deferred: Vec::new(),
            pass: 0,
            number: 0,
            visits: Visits::ZERO,
            root,
            input: dispatch::InputState::new(),
            text,
            host: crate::host::WindowOutbox::default(),
            config,
        })
    }

    /// The window's change set: its off-thread cells are made against it.
    pub fn changes(&self) -> &Changes {
        self.rows.changes()
    }

    /// The root node.
    pub const fn root(&self) -> NodeId {
        self.root
    }

    /// The node table.
    pub const fn nodes(&self) -> &NodeTable {
        &self.tree.table
    }

    /// The visit counts since the window was made.
    pub const fn visits(&self) -> Visits {
        self.visits
    }

    /// The last overflow the window counted ([`Visits::overflows`]): the
    /// node and the site, so a test that expected none can name it. Only
    /// with the `counters` feature (and in kui-core's own tests).
    #[cfg(any(test, feature = "counters"))]
    #[must_use]
    pub const fn last_overflow(&self) -> Option<crate::visits::Overflow> {
        self.layout.last_overflow
    }

    /// `node`'s body, if it is a `B`.
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.tree.body(node)
    }

    /// The settings.
    pub const fn config(&self) -> &Config {
        &self.config
    }

    /// Edit the window outside a frame.
    pub const fn lease(&mut self) -> Lease<'_> {
        Lease { phases: self }
    }

    /// Run Semantics each frame (assistive technology is on); a node
    /// mounted while it is on runs its Semantics in its first frame.
    /// Turned on after a frame that ran without it, or after a node was
    /// mounted while it was off, the next frame runs every node's
    /// Semantics, and [`Phases::wants_frame`] asks for that frame: the
    /// marks dropped or skipped while it was off are owed, a memo's check
    /// dirt among them (a memo left flagged marks its readers no more
    /// until one validates it). Turned off and on again between two
    /// frames that ran it, with no mount between, nothing is owed.
    pub const fn set_semantics(&mut self, on: bool) {
        self.tree.semantics = on;
    }

    /// Semantics is on and some node may lack a mark it is owed.
    const fn semantics_owed(&self) -> bool {
        self.tree.semantics && self.tree.semantics_stale
    }

    /// Turn [`Config::recheck_memos`] on or off.
    pub const fn set_recheck_memos(&mut self, on: bool) {
        self.config.recheck_memos = on;
        self.memos.set_recheck(on);
    }

    /// Memo `memo`'s reads, in order, as source ids (as [`Self::reads`]).
    pub fn memo_reads<T>(&self, memo: &Memo<T>) -> impl Iterator<Item = u32> + '_ {
        self.edges.memo_fwd(memo.key()).iter().map(|fwd| fwd.src)
    }

    /// `node`'s reads in lane `lane`, in order, as source ids: a cell's
    /// `CellId` index, or a local's [`crate::cells::Local::src`].
    pub fn reads(&self, node: NodeId, lane: u8) -> impl Iterator<Item = u32> + '_ {
        self.edges.fwd(node, lane).iter().map(|fwd| fwd.src)
    }

    /// Whether the edges agree in both directions (the oracle's check).
    ///
    /// # Errors
    ///
    /// The first disagreement found.
    pub fn check_edges(&self) -> Result<(), String> {
        self.edges.check(&self.tree.table)
    }

    /// A hash of every edge: equal while none is written.
    pub fn edge_fingerprint(&self) -> u64 {
        self.edges.fingerprint()
    }

    /// Plant `mutant` on the node table (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_table(&mut self, mutant: crate::node::Mutant) {
        self.tree.table.plant(mutant);
    }

    /// Plant `mutant` on the edges (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_edges(&mut self, mutant: EdgeMutant) {
        self.edges.plant(mutant);
    }

    /// Plant `mutant` on the memos (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_memos(&mut self, mutant: MemoMutant) {
        self.memos.plant(mutant);
    }

    /// Plant `mutant` on layout (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub fn plant_layout(&mut self, mutant: LayoutMutant) {
        self.layout.mutant = Some(mutant);
        self.tree.no_parent_mark = mutant == LayoutMutant::NoParentMark;
        self.tree.no_data_mark = mutant == LayoutMutant::NoDataMark;
        self.tree.boxes.no_box_mark = mutant == LayoutMutant::BoxNoMark;
        self.tree.work.no_dry_walk = mutant == LayoutMutant::NoDryWalk;
    }

    /// Plant `mutant` on the painter (the oracle's tests).
    #[cfg(feature = "mutants")]
    pub const fn plant_paint(&mut self, mutant: PaintMutant) {
        self.tree.paint.plant(mutant);
    }

    /// Lay out in a viewport of `width` by `height` device pixels at
    /// `scale` device pixels per logical unit: every root's constraints
    /// are tight to its logical size, on the device grid. A change marks
    /// every root's Measure; a scale change also turns every hit into a
    /// miss in the next Measure pass, and every node it measures counts
    /// as resized, so every offset is rounded on the new grid. The first
    /// viewport is 0 by 0 at scale 1.
    ///
    /// # Panics
    ///
    /// When `scale` is not finite and positive.
    pub fn set_viewport(&mut self, width: u32, height: u32, scale: f32) {
        assert!(
            scale.is_finite() && scale > 0.0,
            "a viewport's scale must be finite and positive, not {scale}"
        );
        let size = snap_size(
            Size::new(width as f32 / scale, height as f32 / scale),
            scale,
        );
        let root = Constraints::tight(size);
        let rescale = scale != self.layout.scale;
        if root == self.layout.root && !rescale {
            return;
        }
        self.layout.root = root;
        self.layout.scale = scale;
        self.layout.rescale |= rescale;
        // A logical viewport other than the one the pending wakes were
        // tested at owes them the whole re-cull (F-621); a new scale alone
        // lists every node it measures.
        self.tree.wakes.viewport = root.max;
        if self.tree.has_ambient() {
            self.tree.anim.table.mark_vis_dirty();
        }
        if rescale && (self.tree.has_ambient() || self.tree.has_band()) {
            self.tree.anim.on_scale_change(scale);
            self.tree.sync_anim_flags();
        }
        if self.popups_open() {
            self.resize_popups();
        }
        self.mark_roots();
    }

    /// Lay every node out again next frame, as a scale change does: each
    /// root's Measure runs and misses every commit below it, and every node
    /// measured is resized, so its Place runs, and its Paint if it declared
    /// a segment. For a change to
    /// every text's shape at an unchanged scale: the text engine rebuilt
    /// over a new font library.
    pub fn relayout_all(&mut self) {
        self.layout.rescale = true;
        if let Some(text) = self.text.as_deref_mut() {
            text.slots.mark_reset();
            text.affixes.clear();
        }
        self.mark_roots();
    }

    /// Mark every root's Measure.
    fn mark_roots(&mut self) {
        let Tree { table, work, .. } = &mut self.tree;
        let mut next = table.roots().first();
        while let Some(root) = next {
            next = table.node(root).and_then(NodeRef::next_sibling);
            dirty(table, work, root, MEASURE);
        }
    }

    /// The viewport's logical size: every root's size.
    pub const fn viewport(&self) -> Size {
        self.layout.root.max
    }

    /// Device pixels per logical unit.
    pub const fn scale(&self) -> f32 {
        self.layout.scale
    }

    /// `node`'s rect: its offset from its parent's origin (a root's is 0)
    /// and its committed size, on the device grid. An unmeasured node's
    /// size is 0, and its offset the last one placed (0 if never).
    pub fn rect(&self, node: NodeId) -> Option<[f32; 4]> {
        self.tree
            .table
            .contains(node)
            .then(|| self.tree.rects[node.index() as usize])
    }

    /// `node`'s layout rect from the window's origin: a walk up its parents
    /// (for tests). Excludes ancestor descendant hit-test translations set by
    /// [`PropsCx::set_child_offset`].
    pub fn abs_rect(&self, node: NodeId) -> Option<[f32; 4]> {
        let mut rect = self.rect(node)?;
        for parent in self.tree.table.ancestors(node).skip(1) {
            let origin = self.tree.rects[parent.index() as usize];
            rect[0] += origin[0];
            rect[1] += origin[1];
        }
        Some(rect)
    }

    /// `node`'s descendant hit-test offset set by [`PropsCx::set_child_offset`]
    /// as the last frame set it (`[0.0, 0.0]` when none or unmounted): the
    /// offset hit-testing used, which a handler reads through
    /// [`Lease::child_offset`].
    pub fn child_offset(&self, node: NodeId) -> [f32; 2] {
        if !self.tree.table.contains(node) {
            return [0.0, 0.0];
        }
        self.tree.child_offsets[node.index() as usize]
    }

    /// The constraints of `node`'s last commit: `None` before its first,
    /// once unmeasured, and when it is not mounted.
    pub fn constraints(&self, node: NodeId) -> Option<Constraints> {
        if !self.tree.table.contains(node) {
            return None;
        }
        self.tree.entries[node.index() as usize].committed
    }

    /// The inner constraints of `node`'s last commit (after applying any
    /// [`BoxProps`]): `None` before its first commit, once unmeasured, or when
    /// not mounted.
    #[must_use]
    pub fn inner_constraints(&self, node: NodeId) -> Option<Constraints> {
        if !self.tree.table.contains(node) {
            return None;
        }
        let i = node.index() as usize;
        self.tree
            .boxes
            .committed_inner(i, self.tree.entries[i].committed)
    }

    /// `node`'s current [`BoxProps`] ([`BoxProps::NONE`] when unboxed or not
    /// mounted).
    #[must_use]
    pub fn box_props(&self, node: NodeId) -> BoxProps {
        if !self.tree.table.contains(node) {
            return BoxProps::NONE;
        }
        self.tree.boxes.props(node.index() as usize)
    }

    /// `(total_slab_slots, free_slab_slots)` for box-slab reuse tests.
    #[cfg(test)]
    pub(crate) fn box_slab_counts(&self) -> (usize, usize) {
        (self.tree.boxes.slots.len(), self.tree.boxes.free.len())
    }

    /// The key homes named ([`Lease::set_key_home`]), the newest first,
    /// stale ids of unmounted ones included, for tests outside this module.
    #[cfg(test)]
    pub(crate) fn key_homes_named(&self) -> Vec<NodeId> {
        self.tree
            .key_homes()
            .map_or_else(Vec::new, |homes| homes.newest_first().collect())
    }

    /// Whether `node` sleeps ([`BuildCx::set_child_awake`]), for tests
    /// outside this module.
    #[cfg(test)]
    pub(crate) fn asleep(&self, node: NodeId) -> bool {
        Tree::asleep(&self.tree.table, node)
    }

    /// The nodes whose size changed in the last frame, each once: a new
    /// size, a first commit, an unmeasure, or any measure after a scale
    /// change or [`Self::relayout_all`].
    pub fn resized(&self) -> &[NodeId] {
        &self.layout.resized
    }

    /// The nodes whose offset changed in the frame running or last run,
    /// each once: complete from its Place→Paint boundary on (only Place
    /// places) until the next frame starts.
    pub fn moved(&self) -> &[NodeId] {
        &self.layout.moved
    }

    /// What the painter did since the window was made.
    pub fn paint_stats(&self) -> PaintStats {
        self.tree.paint.stats()
    }

    /// `node`'s segment as the painter holds it, when it declared one: for
    /// tests that compare it with the drawing side.
    pub fn stored_segment(&self, node: NodeId) -> Option<StoredSegment> {
        self.tree.paint.stored(node)
    }

    /// Write into `delta` what the painter holds: every recorded segment,
    /// every origin row from the last layout, live glyph slot assignments
    /// and the whole palette, the delta marked FULL. It changes nothing, so
    /// a test can apply it to an empty drawing side and compare that with
    /// the one the frames built.
    ///
    /// It is the reference, not the FULL publish: every segment is written
    /// from its stored records, never pushed as the runs the painter kept
    /// for it, so a kept run out of step with its records shows as a
    /// difference instead of looking right on both sides. A FULL frame
    /// ([`Self::frame`]) publishes the same bytes through the painter's
    /// keeping replay, which pushes kept runs and keeps new ones, so a
    /// timed loop over this measures the plain write, not that publish.
    ///
    /// Node-owned property rows ([`NodeRef::rows`], such as a scroll
    /// container's `RowKind::Scroll` row) have no CPU copy in the painter;
    /// on a real FULL / RESYNC frame they are re-emitted by
    /// [`Self::frame`]'s `Props` pass, which marks `PROPS` on every live
    /// node and runs it with [`PropsCx::full`] set.
    pub fn replay(&self, delta: &mut FrameDelta) {
        let Tree {
            table,
            rects,
            paint,
            ..
        } = &self.tree;
        let slots = self.text.as_deref().map(|text| &text.slots);
        paint.replay(delta, table, rects, self.layout.scale, slots);
        if self.tree.has_band() {
            self.replay_band(delta);
        }
    }

    #[cold]
    #[inline(never)]
    fn replay_band(&self, delta: &mut FrameDelta) {
        self.tree.anim.band.replay(delta);
    }

    /// Re-run the Paint of every painting node that waits for none
    /// (F-163), each into the scratch, and compare what it draws with what
    /// the painter holds: returns the nodes that differ, and those that
    /// read a memo that was not clean (a mark missed them). The calls are
    /// told they are rechecks ([`PaintCx::is_recheck`]); their writes are
    /// dropped, their reads not committed, no visit is counted, and the
    /// memos they read are validated nothing (see `Memos::frozen_read`).
    /// The one exception is a memo never computed, which has no value to
    /// read: it is computed, and its reader is reported. So a recheck that
    /// reports nothing changed nothing. For tests: a node that should have
    /// re-painted and did not shows here. Every painting non-root's kept
    /// base (its last Paint's, at this scale) is also compared with a
    /// fresh climb, a node waiting for its Paint included: a node whose
    /// kept base differs is returned too.
    pub fn recheck_paint(&mut self) -> Vec<NodeId> {
        let pending = LaneBits::from_bits(1 << PAINT);
        let mut differ = Vec::new();
        let mut queue = Queue::default();
        self.memos.freeze();
        for index in 0..self.tree.table.slots() {
            let Some(node) = self.tree.table.id_at(index) else {
                continue;
            };
            let Some(entry) = self.tree.table.node(node) else {
                continue;
            };
            if !entry.flags().contains(NodeFlags::PAINTS) {
                continue;
            }
            let Tree {
                table,
                rects,
                paint,
                ..
            } = &self.tree;
            let stale = paint.kept_base_differs(node, table, rects, self.layout.scale);
            if entry.lanes().contains(pending) || self.deferred.contains(&(node, PAINT)) {
                if stale {
                    differ.push(node);
                }
                continue;
            }
            let Some(mut body) = self.tree.bodies[index as usize].take() else {
                continue;
            };
            self.levels[0].reset();
            let Self {
                rows,
                states,
                memos,
                edges,
                levels,
                layout,
                tree,
                text,
                ..
            } = self;
            let rd = Rd::new(
                rows,
                states,
                memos,
                edges.fwd(node, PAINT),
                &levels[0],
                node,
            );
            let unclean = memos.unclean_reads();
            paint_call(
                tree,
                &rd,
                &mut queue,
                node,
                &mut *body,
                layout.scale,
                text.as_deref_mut(),
                true,
            );
            if !tree.paint.recheck(node) || memos.unclean_reads() != unclean || stale {
                differ.push(node);
            }
            self.tree.bodies[index as usize] = Some(body);
        }
        self.memos.thaw();
        self.levels[0].reset();
        differ
    }

    /// Whether work waits that no wake will ask for: deferred lanes, a
    /// lease's marks (or the `Props` pass a write asked), lane bits, active
    /// animations, every node's Semantics (owed when it is on and the last
    /// frame ran without it or a node was mounted while it was off), or what
    /// a lease left to publish alone (a palette write, a table root's
    /// unmount or move).
    ///
    /// Animation demand is evaluated at the *last* sample time (review N4):
    /// between frames it stays `false` after a loop's or a delayed one-shot's
    /// due time passes. A host that paces animation schedules from
    /// [`Self::next_anim_deadline`] (or asks [`Self::wants_frame_at`] with its
    /// planned time), never from this alone.
    pub fn wants_frame(&self) -> bool {
        self.wants_frame_base() || (self.tree.has_anim_or_band() && self.anim_wants_frame(None))
    }

    /// Like [`Self::wants_frame`], evaluating animation and overlay-band
    /// demand at planned time `at`.
    pub fn wants_frame_at(&self, at: Instant) -> bool {
        self.wants_frame_base() || (self.tree.has_anim_or_band() && self.anim_wants_frame(Some(at)))
    }

    /// Whether the overlay band alone asks for a frame at planned time
    /// `at`: a live one-shot, a loop due by `at`, or a change to publish.
    /// It is [`Self::wants_frame_at`]'s band share, with no other phase
    /// work and no other animation, so a host that draws a band-only frame
    /// (an empty delta at the frame's time) when it is true draws no
    /// emitter step on a frame that other work built and that shows
    /// nothing.
    #[inline]
    pub fn band_wants_frame_at(&self, at: Instant) -> bool {
        self.tree.has_band() && self.band_wants_frame(at)
    }

    #[cold]
    #[inline(never)]
    fn band_wants_frame(&self, at: Instant) -> bool {
        self.tree.anim.band_wants_frame(Some(at))
    }

    #[inline]
    fn wants_frame_base(&self) -> bool {
        self.semantics_owed()
            || self.popups_want_frame()
            || !self.deferred.is_empty()
            || self.marks.wait()
            || (0..LANES as u8).any(|lane| !self.tree.work.is_empty(lane))
            || self.publish_waits()
    }

    #[cold]
    #[inline(never)]
    fn anim_wants_frame(&self, at: Option<Instant>) -> bool {
        let at = at.or_else(|| self.tree.anim.table.last_sample_time());
        self.tree.anim.wants_frame(at)
    }

    /// Whether the painter, labels or glyph slot cache hold work for publish
    /// (or recovery) that no lane bit names: Paint-class work.
    fn publish_waits(&self) -> bool {
        self.tree.paint.has_pending()
            || self.tree.table.labels_pending()
            || self.text.as_deref().is_some_and(|text| {
                text.slots.has_pending() || text.slots.needs_recovery() || text.numeric_work_ready()
            })
    }

    /// The class of the work waiting: the pending sources' summaries, the
    /// marks, the deferred lanes, the work lists, active animations, and what
    /// waits for publish alone (Paint). Loads the changed bits without taking
    /// them; `None` at once when nothing waits.
    pub fn pending_class(&self) -> DemandClass {
        let base = self.pending_class_base();
        if self.tree.has_anim_or_band() {
            base.max(self.anim_pending_class(None))
        } else {
            base
        }
    }

    /// Like [`Self::pending_class`], evaluating animation and overlay-band
    /// demand at planned time `at`.
    pub fn pending_class_at(&self, at: Instant) -> DemandClass {
        let base = self.pending_class_base();
        if self.tree.has_anim_or_band() {
            base.max(self.anim_pending_class(Some(at)))
        } else {
            base
        }
    }

    #[inline]
    fn pending_class_base(&self) -> DemandClass {
        let mut bits = 0;
        for lane in 0..LANES as u8 {
            if !self.tree.work.is_empty(lane) {
                bits |= 1 << lane;
            }
        }
        if self.publish_waits() {
            bits |= 1 << PAINT;
        }
        for &(_, lane) in &self.deferred {
            bits |= 1 << lane;
        }
        for &src in self.marks.srcs() {
            bits |= self.edges.summary(src);
        }
        if self.marks.props_pass_asked() {
            bits |= 1 << PROPS;
        }
        self.changes().peek(|id| {
            bits |= match self.inboxes.of(id) {
                Some(inbox) => self.inboxes.class[inbox].unwrap_or(0b111),
                None => self.edges.summary(id.index() as u32),
            };
        });
        DemandClass::of(bits)
    }

    #[cold]
    #[inline(never)]
    fn anim_pending_class(&self, at: Option<Instant>) -> DemandClass {
        let at = at.or_else(|| self.tree.anim.table.last_sample_time());
        self.tree.anim.pending_class(at)
    }

    /// Next **present** instant at which an active animation or overlay-band
    /// emitter requires a frame, given current time `now`.
    ///
    /// - Hosts scheduling a wake timer should subtract their frame-build lead
    ///   time from this present deadline (`N4`).
    /// - When a looping overlay-band emitter is due, `Phases::frame_sampled`
    ///   advances only the renderer's planned-time uniform (emitting zero
    ///   `FrameDelta` bytes, so `Frame::shown == false`); hosts should still
    ///   present when this deadline fires while visible band work is active
    ///   (`N11`).
    /// - Returns `None` once all one-shots have settled/expired and all visible
    ///   loops are paused, occluded, culled out of view, or sub-perceptual
    ///   (with no opt-in idle timeout).
    pub fn next_anim_deadline(&self, now: Instant) -> Option<Instant> {
        if !self.tree.has_anim_or_band() {
            return None;
        }
        self.tree.anim.next_deadline(now)
    }

    /// The earliest pending Paint wake of a node in view
    /// ([`PaintCx::repaint_at`]): the first frame sampling at or after it
    /// paints that node again. A host folds it into its next wake with
    /// [`Self::next_anim_deadline`]: at or before the next frame's sample,
    /// every frame. `None` with no wake pending in view: with none pending
    /// at all, one bit. One load, unless a store since the last frame left
    /// the earliest owed.
    #[inline]
    pub fn next_paint_wake(&self) -> Option<Instant> {
        if !self.tree.wakes_pending() {
            return None;
        }
        let earliest = self.tree.wakes.earliest();
        (earliest != wake::NONE).then(|| self.tree.paint.scratch.time.at(earliest))
    }

    /// The one-shots' hidden checks run so far (the timing rows' tests
    /// read it).
    #[cfg(test)]
    pub(crate) const fn hidden_checks(&self) -> u32 {
        self.tree.anim.table.hidden_checks
    }

    /// Whole 64-entry wake blocks scanned by fire so far (the timing rows'
    /// tests read it; F-633).
    #[cfg(test)]
    pub(crate) const fn wake_blocks_scanned(&self) -> u64 {
        self.tree.wakes.blocks_scanned
    }

    /// Loop visibility sync counts `(climbs, walked, whole_syncs)` so far
    /// (tests read them; F-631).
    #[cfg(test)]
    pub(crate) const fn loop_vis_stats(&self) -> (u64, u64, u64) {
        let loops = &self.tree.anim.loops;
        (loops.vis_climbs, loops.vis_walked, loops.vis_whole_syncs)
    }

    /// Test hook (F-631): force whole loop visibility syncs instead of scoped
    /// layout/scroll/registration walks.
    #[cfg(test)]
    pub(crate) const fn set_force_whole_loop_vis(&mut self, force: bool) {
        self.tree.anim.loops.force_whole_vis_sync = force;
    }

    /// The Paint wake table's counts so far.
    #[must_use]
    pub fn wake_stats(&self) -> WakeStats {
        WakeStats {
            dropped: self.tree.paint.scratch.dropped_asks,
            ..self.tree.wakes.stats
        }
    }

    /// The nodes in view whose Paint wake is due within `period` (the
    /// display's refresh period) of the last sampled frame: those that ask
    /// for every frame, one asking a little after each sample included (an
    /// idle window's gate names them when it fails).
    #[must_use]
    pub fn every_frame_wakers(&self, period: Duration) -> Vec<NodeId> {
        // An unsampled frame keeps the last sampled frame's sample.
        let time = &self.tree.paint.scratch.time;
        let within = i64::try_from(period.as_nanos()).unwrap_or(i64::MAX);
        self.tree.wakes.due_nodes(time.ns(time.sample), within)
    }

    /// [`Self::recheck_paint`] with Paint's sample time at `sample`: a node
    /// whose records would differ at that time is returned. Between a
    /// Paint and its wake, a time-reading node must not be: its records
    /// must not change at any sample before the wake it asked for.
    pub fn recheck_paint_at(&mut self, sample: FrameInstant) -> Vec<NodeId> {
        let wall_ns = self
            .tree
            .wakes
            .wall_anchor()
            .map(|anchor| anchor.wall_ns_at(sample));
        let time = &mut self.tree.paint.scratch.time;
        let kept_sample = time.sample;
        let kept_wall = time.wall_ns;
        time.sample = sample.instant();
        time.wall_ns = wall_ns;
        let differ = self.recheck_paint();
        let time = &mut self.tree.paint.scratch.time;
        time.sample = kept_sample;
        time.wall_ns = kept_wall;
        differ
    }

    /// Install the window's [`WallSource`]: `kui-core` reads no wall clock of
    /// its own (MT-D4 §2.1). Drops any anchor held from a prior source.
    pub fn set_wall_source(&mut self, source: Box<dyn WallSource>) {
        self.tree.wakes.set_wall_source(source);
        self.tree.paint.scratch.time.wall_ns = None;
    }

    /// Read a fresh [`WallAnchor`] pair now, off the frame path (MT-D4 A3):
    /// replaces the held anchor on every call, and marks every mounted
    /// [`NodeFlags::WALL`] node's Paint only when the mapping moved past A4's
    /// bar (`WALL_JUMP + (new.at - old.at) / 2000`). Does nothing with no
    /// mounted wall reader (A1).
    pub fn reanchor_wall(&mut self) {
        if !self.tree.has_wall_readers() {
            return;
        }
        let Some(new) = self.tree.wakes.read_wall_pair() else {
            return;
        };
        let old = self.tree.wakes.replace_wall_anchor(new);
        if old.is_some_and(|old| new.moved_from(old)) {
            self.mark_wall_readers();
        }
    }

    /// Bump [`PaintCx::zone_epoch`] and mark every mounted [`NodeFlags::WALL`]
    /// node's Paint (MT-D4 §2.3).
    pub fn zone_changed(&mut self) {
        let time = &mut self.tree.paint.scratch.time;
        time.zone_epoch = time.zone_epoch.wrapping_add(1);
        if self.tree.has_wall_readers() {
            self.mark_wall_readers();
        }
    }

    /// The window's held [`WallAnchor`], or `None` when no [`NodeFlags::WALL`]
    /// reader is mounted (A1) or before the first anchor read.
    #[must_use]
    pub fn wall_anchor(&self) -> Option<WallAnchor> {
        self.tree.wakes.wall_anchor()
    }

    /// Mounted [`NodeFlags::WALL`] readers (with a segment).
    #[must_use]
    pub fn wall_readers(&self) -> u32 {
        self.tree.wakes.wall_readers()
    }

    /// Mark every mounted `WALL` node's Paint lane (A4 jump or zone change).
    fn mark_wall_readers(&mut self) {
        let Tree {
            table, work, wakes, ..
        } = &mut self.tree;
        for &node in wakes.wall_reader_nodes() {
            dirty(table, work, node, PAINT);
        }
    }

    /// Whether a palette cross-fade is live, so the next frame writes the
    /// palette again: false after the frame that wrote every fade's last
    /// value, and after a snap.
    #[inline]
    #[must_use]
    pub const fn palette_fading(&self) -> bool {
        self.tree.anim.table.has_palette_fades()
    }

    /// Current effective window [`MotionMode`] (`min(os_cap, app_mode)`).
    pub const fn motion_mode(&self) -> MotionMode {
        self.tree.motion_mode()
    }

    /// Current OS-imposed [`MotionMode`] cap set via [`Self::set_motion_cap`].
    pub fn motion_cap(&self) -> MotionMode {
        self.tree.anim.table.motion_cap()
    }

    /// Current app-requested [`MotionMode`] set via [`Self::set_motion_mode`].
    pub fn app_motion_mode(&self) -> MotionMode {
        self.tree.anim.table.app_motion_mode()
    }

    /// Request an app-level [`MotionMode`]; the effective mode is clamped
    /// against any stricter OS cap set via [`Self::set_motion_cap`].
    ///
    /// Entering effective [`MotionMode::Off`] snaps live one-shots to their
    /// exact end values (delivering one final `Props` pass) and pauses ambient
    /// motion at rest; entering [`MotionMode::Calm`] pauses ambient motion at
    /// rest while letting finite one-shots finish.
    pub fn set_motion_mode(&mut self, mode: MotionMode) {
        let effective = self.tree.anim.set_motion_mode(mode);
        self.apply_effective_motion_mode(effective);
    }

    /// Set the OS-imposed [`MotionMode`] cap: `MotionMode::Off` under
    /// Reduce Motion, else `MotionMode::Full`. Low Power Mode caps nothing:
    /// the OS may lower the display's own rate, and
    /// motion follows it.
    ///
    /// The window's effective mode is always `os_cap.stricter(app_mode)`, so
    /// app calls to [`Self::set_motion_mode`] or [`Lease::set_motion_mode`]
    /// can never override a stricter OS cap.
    pub fn set_motion_cap(&mut self, cap: MotionMode) {
        let effective = self.tree.anim.set_motion_cap(cap);
        self.apply_effective_motion_mode(effective);
    }

    /// Store the effective [`MotionMode`] inline and, when it is
    /// [`MotionMode::Off`], snap every palette cross-fade to its target and
    /// end every pop-up's enter and exit: the effective mode changes through
    /// both [`Self::set_motion_mode`] and [`Self::set_motion_cap`], so Reduce
    /// Motion stops a cross-fade too (WT2 port, review S4 item 3).
    fn apply_effective_motion_mode(&mut self, effective: MotionMode) {
        self.tree.set_motion_mode_inline(effective);
        if effective == MotionMode::Off && self.tree.anim.table.has_palette_fades() {
            let Tree { anim, paint, .. } = &mut self.tree;
            anim.table.snap_palette_fades(paint);
        }
        // Pop-up motions end too, their end rows owed to the next frame
        // (at the uncovering, in a covered window).
        if effective == MotionMode::Off && self.popups_moving() {
            self.end_motions();
            if !self.tree.is_occluded() {
                self.owe_end_rows();
            }
        }
        self.tree.sync_anim_flags();
    }

    /// Whether the window is currently marked occluded (minimized, hidden, on
    /// another Space, or fully covered).
    pub const fn is_occluded(&self) -> bool {
        self.tree.is_occluded()
    }

    /// Notify the core whether the window is occluded (minimized, hidden, on
    /// another Space, or fully covered).
    ///
    /// While `occluded` is `true`, all looping animations stop completely
    /// (zero frames, zero wakes), and no one-shot asks for a frame: a covered
    /// window cannot show one (review S3). Overlay-band one-shots not yet
    /// drawn are dropped and new ones refused, a staged S-anim one-shot lands
    /// on its end value, palette cross-fades snap to their targets, and
    /// pop-ups' enters and exits end. Clearing `occluded` to `false` resumes
    /// active loops cleanly on the next frame at the current planned time,
    /// S-anim one-shots still live ask for that one frame, in which those
    /// that ended meanwhile settle, and so does a pop-up whose row does not
    /// show its motion's end. Each change, either way, counts in
    /// [`Self::covered_epoch`].
    pub fn set_occluded(&mut self, occluded: bool) {
        if self.tree.anim.set_occluded(occluded) {
            if occluded && self.tree.anim.table.has_palette_fades() {
                let Tree { anim, paint, .. } = &mut self.tree;
                anim.table.snap_palette_fades(paint);
            }
            if occluded && self.popups_moving() {
                self.end_motions();
            }
            if !occluded && self.popup_gates() != 0 {
                self.owe_end_rows();
            }
            self.tree.sync_anim_flags();
        }
    }

    /// Configured opt-in ambient idle timeout (`None` by default — disabled
    /// unless an app opts in).
    pub fn ambient_idle_timeout(&self) -> Option<Duration> {
        self.tree.anim.table.ambient_idle_timeout()
    }

    /// Opt in to (or disable with `None`) an ambient inactivity timeout after
    /// which [`crate::anim::Activity::Ambient`] loops pause at their rest state.
    pub fn set_ambient_idle_timeout(&mut self, timeout: Option<Duration>) {
        self.tree.anim.set_ambient_idle_timeout(timeout);
        self.tree.sync_anim_flags();
    }

    /// Record non-synthetic user activity at `now`, resetting any opt-in
    /// ambient idle timer and waking idle-paused ambient animations under
    /// [`MotionMode::Full`].
    #[doc(hidden)]
    pub fn note_user_input(&mut self, now: Instant) {
        self.input.last_user_activity = Some(
            self.input
                .last_user_activity
                .map_or(now, |prev| prev.max(now)),
        );
        if self.tree.anim.note_user_input(now) {
            self.tree.sync_anim_flags();
        }
    }

    /// Timestamp of the last recorded non-synthetic user input, if any.
    #[doc(hidden)]
    pub fn last_user_input(&self) -> Option<Instant> {
        match (
            self.input.last_user_activity,
            self.tree.anim.table.last_user_input(),
        ) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }

    /// Number of currently registered animation, looping, and palette
    /// cross-fade entries.
    #[doc(hidden)]
    pub fn active_animations(&self) -> usize {
        if self.tree.has_anim() {
            self.tree.anim.table.len()
        } else {
            0
        }
    }

    /// `node`'s origin row when it is a segment root, or `None` otherwise.
    pub fn origin_row(&self, node: NodeId) -> Option<kui_records::PropId> {
        self.tree.table.node(node).and_then(NodeRef::origin_row)
    }

    /// Snapshot of the window's overlay-band emitter occupancy and budget
    /// counters (`WFX1a`).
    #[must_use]
    pub fn band_stats(&self) -> BandStats {
        self.tree.anim.band.stats()
    }

    /// The window's series range counters: writes, bytes, unchanged
    /// calls, broken rules and live ranges.
    #[must_use]
    pub fn range_stats(&self) -> crate::range::RangeStats {
        self.tree.anim.ranges.stats()
    }

    /// The window-owned overlay-band [`SegmentId`], if lazily allocated by an
    /// accepted [`Band::play`].
    #[must_use]
    pub fn band_segment_id(&self) -> Option<SegmentId> {
        self.tree.anim.band.segment_id()
    }

    pub(crate) fn band_play(&mut self, owner: NodeId, slot: u8, rec: EmitterRec) -> bool {
        if !self.tree.table.contains(owner) {
            return false;
        }
        // F-622: a finite one-shot on an owner with no layout is refused
        // when no frame is owed, as under a cover (review S3); with one owed
        // (it may show the owner), the hidden check after its layout drops
        // the play if the owner is still hidden.
        let unlaid_oneshot = self.tree.entries[owner.index() as usize]
            .committed
            .is_none()
            && !rec.is_looping();
        if unlaid_oneshot && !self.wants_frame_base() {
            return false;
        }
        let mode = self.tree.motion_mode();
        let occluded = self.tree.is_occluded();
        let scale = self.layout.scale;
        let last_activity = self.input.last_user_activity;
        let Tree { table, anim, .. } = &mut self.tree;
        match anim.band.play(owner, slot, rec, mode, occluded, scale, || {
            table.reserve_band_segment()
        }) {
            BandPlay::Accepted {
                is_ambient,
                ambient_delta,
            } => {
                if ambient_delta != 0 {
                    anim.update_band_loop_counts(table, owner, i64::from(ambient_delta));
                }
                if is_ambient {
                    anim.table.seed_ambient_user_input(last_activity);
                    anim.note_loop_dirty(owner);
                }
                if unlaid_oneshot {
                    anim.table.mark_hidden_dirty();
                }
                self.tree.sync_anim_flags();
                true
            }
            BandPlay::Refused => false,
        }
    }

    pub(crate) fn band_retire(&mut self, owner: NodeId, slot: u8) -> bool {
        let Some(was_ambient) = self.tree.anim.band.retire(owner, slot) else {
            return false;
        };
        if was_ambient {
            let Tree { table, anim, .. } = &mut self.tree;
            anim.update_band_loop_counts(table, owner, -1);
        }
        self.tree.sync_anim_flags();
        true
    }

    pub(crate) fn band_retire_owner(&mut self, owner: NodeId) -> usize {
        let (removed, ambient) = self.tree.anim.band.retire_owner(owner);
        if ambient > 0 {
            let Tree { table, anim, .. } = &mut self.tree;
            anim.update_band_loop_counts(table, owner, -i64::try_from(ambient).unwrap_or(0));
        }
        if removed > 0 {
            self.tree.sync_anim_flags();
        }
        removed
    }

    /// A covered window's step (the module doc's **Covered**): the drain,
    /// then every owned inbox and latest map drained whole into its state,
    /// whatever [`Config::ingest`] allows (no frame waits on it), and the
    /// readers of what changed marked. It runs no lane and writes no
    /// delta: the work it marks waits for the next frame, and
    /// [`Self::wants_frame`] reports it. Returns the events and dirty keys
    /// applied.
    pub fn ingest(&mut self) -> usize {
        let applied = self.take_with(Budget::UNLIMITED, true);
        self.propagate(None);
        applied
    }

    /// One frame. See the module doc. `full`: a FULL delta, which
    /// replays every recorded segment and origin row and the palette, and
    /// in which every node writes its props. `delta` must come in empty
    /// (reset it each frame): whether the frame was shown is read from it.
    ///
    /// # Unsampled animation contract
    ///
    /// Calling `frame` directly (rather than [`Self::frame_sampled`]) supplies
    /// no animation sample time: every live one-shot animation on a shown
    /// node is sampled at its exact target end value and retired in this
    /// same pass, and every finite overlay-band one-shot is retired when
    /// `delta.target.host_ns == 0`, so [`Self::wants_frame`] never wedges.
    /// A one-shot on a node hidden by an ancestor's Measure is neither
    /// sampled nor retired until the node is shown (F-627); it asks for no
    /// frame, so it cannot wedge either. No Paint wake fires, and
    /// Paint's sample time is the last sampled frame's (the window's base
    /// before any).
    ///
    /// # Panics
    ///
    /// Besides what the bodies it runs panic on: in a debug build, after
    /// the frame's Props, when a plot's x scale changed and one of its
    /// series, with the points it holds then, is too dense for its pixel
    /// columns ([`PropsCx::set_plot`]).
    pub fn frame(&mut self, full: bool, delta: &mut FrameDelta) -> Frame {
        debug_assert!(delta.is_empty(), "frame: the delta must come in empty");
        // The last frame's hit upkeep, if its present never came: its lists
        // clear next.
        self.keep_hits();
        self.begin(full);
        self.lay_out(full, delta);
        // Pop-ups opened or re-declared: placed with layout done, so their
        // first Paint and Props know their side, and before the loops' and
        // wakes' checks, which see their offsets. A row written here is
        // shown, as Props' are.
        let placed = self.popups_fresh() && self.place_opened(delta);
        if self.tree.has_ambient()
            && (!self.layout.moved.is_empty()
                || !self.layout.resized.is_empty()
                || self.tree.anim.table.needs_vis_sync(self.tree.offset_epoch))
        {
            self.sync_loop_visibility();
        } else if self.tree.has_anim_or_band() && self.hidden_check_owed() {
            // One-shots: their hidden state changes only on a hide or a
            // show (F-622), which the layout flags (F-621).
            self.sync_hidden();
        }
        #[cfg(debug_assertions)]
        self.debug_assert_hidden_fresh();
        // Pending Paint wakes' culling, and a sampled frame takes every
        // wake due by its sample. One bit in a window with no wake pending.
        if self.tree.wakes_pending() {
            self.wakes_at_boundary();
        }
        // Wall anchor refresh and per-frame UTC ns for mounted WALL readers
        // (MT-D4 A2, A5, Am-1). One bit in a window with no WALL reader.
        if self.tree.has_wall_readers() {
            self.wall_at_boundary();
        }
        // The Place→Paint boundary: every placement is made, so `moved()`
        // names this frame's moves, each once, for Paint's records.
        // N5: always run `lanes_with_anim` on `full` frames when any band
        // emitter exists so resyncs never omit or fail to clear the overlay band.
        let mut ran = if self.tree.needs_anim_frame() || (full && self.tree.has_band()) {
            self.lanes_with_anim(full, delta)
        } else {
            self.lanes(PAINT..=PROPS, full, delta)
        };
        ran |= placed;
        // The anchor pass: open pop-ups follow an anchor that a scroll in
        // this Props, or layout, moved, in this frame, before the loops'
        // and wakes' checks. Pop-ups owed a dismissal are hidden in the
        // frame that owes them, and moving ones take this frame's pose.
        // One load of the table's gate bits in a frame with none.
        if self.popup_gates() != 0 {
            if self.popups_open() {
                ran |= self.follow_popups(full, delta);
            }
            if self.popups_owed() {
                ran |= self.hide_owed(full, delta);
            }
            if self.popups_moving() {
                ran |= self.move_popups(full, delta);
            }
        }
        if self.tree.has_ambient() && self.tree.anim.table.needs_vis_sync(self.tree.offset_epoch) {
            ran |= self.sync_loop_visibility_after_props(delta);
        }
        // A scroll in Props: a pending wake back in view and due paints in
        // this frame. Every Paint so far has stored its wake.
        if self.tree.wakes_pending() {
            ran |= self.wakes_after_props();
        }
        // WM1's post-Props Paint pass: nodes whose Props asked for a repaint
        // (`PropsCx::request_paint`) paint before publish, after the loop
        // visibility sync, so a settled control returns to its resting
        // records in the same frame.
        if ran && !self.tree.work.is_empty(PAINT) {
            self.pass(PAINT, false, delta);
            self.boundary(PAINT);
            // Its stores too: the earliest is exact again. With none
            // pending it is not read, and the next `due` honours a stale
            // one.
            if self.tree.wakes_pending() {
                self.tree.wakes.settle();
            }
        }
        // A window's wake between frames reads the earliest without a scan.
        debug_assert!(
            !(self.tree.wakes_pending() && self.tree.wakes.stale),
            "the earliest Paint wake is owed after the frame's last store"
        );
        #[cfg(debug_assertions)]
        self.tree.wakes.debug_assert_blocks();
        // Series ranges freed by unmounts go out with this frame. After
        // the frame's last Props: the flush also checks the series whose
        // plot's x scale changed this frame against the points they hold
        // now (a debug build panics on one too dense).
        let freed = !self.tree.anim.ranges.is_empty() && self.tree.anim.ranges.flush(delta, full);
        let Tree {
            table,
            rects,
            paint,
            ..
        } = &mut self.tree;
        let slots = self.text.as_deref_mut().map(|text| &mut text.slots);
        let published = paint.publish(delta, full, table, rects, self.layout.scale, slots);
        // The lanes, the pop-ups' placement rows, the range frees and
        // publish are the frame's only writers into the delta, which comes
        // in empty (the window resets it each frame): when none wrote, it
        // changes nothing, and it is not asked.
        let shown = full || ((ran || published || freed) && !delta.is_empty());
        if self.tree.semantics {
            self.pass(SEMANTICS, full, delta);
            self.boundary(SEMANTICS);
        } else {
            while let Some(node) = self.tree.work.pop(SEMANTICS) {
                self.tree.work.clear_check(node, SEMANTICS);
                if let Some(lanes) = self.tree.table.lanes_mut(node) {
                    lanes.remove(LaneBits::from_bits(1 << SEMANTICS));
                }
            }
        }
        self.tree.semantics_stale = !self.tree.semantics;
        #[cfg(debug_assertions)]
        {
            self.tree.check_awake_bounds();
            self.tree.check_sleep();
        }
        self.text_after_frame();
        if self.tree.work.mounted || self.tree.work.awake_grew {
            self.fit_room();
        }
        debug_assert!(
            !self.owes_frees(),
            "an owner unmounted after the layout passes: its states wait a frame"
        );
        Frame {
            shown,
            deferred: self.deferred.len(),
        }
    }

    /// One frame sampled at planned animation time `sample_time`.
    ///
    /// Identical to [`Self::frame`], except `sample_time` is delivered to
    /// [`PropsCx::sample_time`] and drives all registered one-shot and ambient
    /// animations without ever reading `Instant::now()`.
    pub fn frame_sampled(
        &mut self,
        full: bool,
        sample_time: Instant,
        delta: &mut FrameDelta,
    ) -> Frame {
        #[cfg(debug_assertions)]
        self.tree.anim.table.check_host_ns(delta.target.host_ns);
        // Only the band and its renderer read it (review P1); a band first
        // played in this frame's Props derives it when it publishes.
        if self.tree.has_band() {
            self.tree.anim.table.derive_host_ns(sample_time, delta);
        }
        if self.tree.has_ambient() && self.tree.anim.is_unsampled_hidden() {
            self.tree.anim.resume_from_unsampled();
            self.tree.sync_anim_flags();
        }
        self.tree.anim.table.set_last_sample_time(sample_time);
        self.tree
            .anim
            .table
            .set_current_sample_time(Some(sample_time));
        self.tree.set_sampled_frame(true);
        // Paint's sample time (in nanoseconds at the boundary, for the
        // wakes).
        self.tree.paint.scratch.time.sample = sample_time;
        let frame = self.frame(full, delta);
        self.tree.set_sampled_frame(false);
        self.tree.anim.table.set_current_sample_time(None);
        frame
    }

    /// The end of a frame that mounted (in it or since the last frame), or
    /// whose awake high-water grew after its last Measure: the kept lists
    /// (the per-slot check flags, the painter's freed rows) get room for
    /// every slot of the node table (F-746), the read edges room past what
    /// they hold ([`edges::Edges::fit`]; a later frame whose reads need
    /// more still grows an arena), and the frame lists room for the awake
    /// high-water ([`Self::fit_awake_room`]). A frame that mounts allocates
    /// anyway; one that does not tests two flags. With room already, it
    /// compares capacities and allocates nothing.
    #[cold]
    #[inline(never)]
    fn fit_room(&mut self) {
        if std::mem::take(&mut self.tree.work.mounted) {
            let slots = self.tree.table.slots() as usize;
            self.tree.work.fit_kept(slots);
            self.tree.paint.fit_kept(slots);
            self.edges.fit(slots);
        }
        self.fit_awake_room();
    }

    /// Room in every frame list for the awake high-water, each node listed
    /// at most once a list: before the Measure after a Build that woke or
    /// mounted past it ([`Self::lanes`]), and at the end of a frame that
    /// mounted. A wake gives the lists it fills itself theirs first
    /// (`Tree::wake`), so the frame that first shows a page larger than any
    /// shown before grows each list by one reserve. The high-water is
    /// clamped to the table's slots, which bound what can be awake.
    #[cold]
    #[inline(never)]
    fn fit_awake_room(&mut self) {
        self.tree.work.awake_grew = false;
        let slots = self.tree.table.slots() as usize;
        let awake = (self.tree.paint.awake_high_water() as usize).min(slots);
        self.tree.work.fit_awake(awake);
        self.layout.fit(slots, awake);
        self.tree.paint.fit_awake(awake);
        self.queue.fit(crate::paint::props_asks(awake));
        reserve_to(&mut self.walk, awake);
    }

    /// The Place→Paint boundary's wake work, in a window with a wake
    /// pending: the pending wakes' culling on the loops' triggers (a move,
    /// a resize, a new scroll epoch), then, in a sampled frame, the Paint
    /// of every wake due by its sample marked.
    #[inline(never)]
    fn wakes_at_boundary(&mut self) {
        let sample = self.tree.paint.scratch.time.sample_ns();
        // A wake entry needs a segment, so only the moves of nodes that
        // paint or hold one (`paint_moved`) can move a wake (F-621).
        let relaid = !self.layout.paint_moved.is_empty()
            || !self.layout.resized.is_empty()
            || self.tree.wakes.seen_epoch != self.tree.offset_epoch;
        // A new viewport resizes the root, which is tight to it, so the
        // re-cull it owes runs (F-621).
        debug_assert!(
            relaid || !self.tree.wakes.view_stale(),
            "a new viewport with a wake pending and no resize"
        );
        if relaid {
            self.recull_after_layout(sample);
        }
        if self.tree.is_sampled_frame() && self.tree.wakes.due(sample) {
            self.fire_wakes(sample);
        }
    }

    /// The Place→Paint boundary's wall-time work, in a window with at least
    /// one mounted `WALL` reader (MT-D4 A2, A4, A5, Am-1). Out of line so
    /// frames without `WALL` readers and `wakes_at_boundary` pay nothing.
    #[inline(never)]
    fn wall_at_boundary(&mut self) {
        if !self.tree.is_sampled_frame() {
            self.tree.paint.scratch.time.wall_ns = None;
            return;
        }
        let sample = FrameInstant::from_input(self.tree.paint.scratch.time.sample);
        let need_read = self
            .tree
            .wakes
            .wall_anchor()
            .is_none_or(|anchor| sample - anchor.at >= WALL_REANCHOR);
        if need_read && let Some(new) = self.tree.wakes.read_wall_pair() {
            let old = self.tree.wakes.replace_wall_anchor(new);
            if old.is_some_and(|old| new.moved_from(old)) {
                self.mark_wall_readers();
            }
        }
        self.tree.paint.scratch.time.wall_ns = self
            .tree
            .wakes
            .wall_anchor()
            .map(|anchor| anchor.wall_ns_at(sample));
    }

    /// The wake work after Props, in a window with a wake pending: a
    /// scroll in Props re-tests the culling of the pending wakes below the
    /// nodes it scrolled ([`Self::recull_after_scroll`]), and marks the
    /// Paint of each one back in view and due; the earliest is made exact.
    /// Returns whether one was marked.
    #[inline(never)]
    fn wakes_after_props(&mut self) -> bool {
        let marked = self.tree.wakes.seen_epoch != self.tree.offset_epoch && {
            let sample = self.tree.paint.scratch.time.sample_ns();
            self.recull_after_scroll(sample)
        };
        self.tree.wakes.settle();
        marked
    }

    /// The pending wakes' culling after a scroll in Props (F-630). A
    /// node's child offset moves the views of its descendants alone, so
    /// only the wakes below the nodes whose offset changed since the last
    /// test ([`wake::Wakes::scrolled_since`]) are tested, and the Paint of
    /// each back in view with its wake due at this sampled frame's sample,
    /// `sample`, is marked. Every pending wake is tested
    /// ([`Self::recull_wakes`]) when more offsets changed than the log
    /// keeps, on a new viewport, when the entries below the scrolled nodes
    /// could be as many as those pending, when the walks pass their budget
    /// (`RECULL_WALK_PER_SPARED` visits a test spared, as F-621's), or when
    /// more wakes come back due than [`Owed`] holds; the whole pass is
    /// idempotent over the wakes already tested, and marks those the walk
    /// left owed. Returns whether a Paint was marked.
    #[cold]
    #[inline(never)]
    fn recull_after_scroll(&mut self, sample: i64) -> bool {
        #[cfg(test)]
        if self.tree.wakes.force_whole_recull {
            return self.recull_wakes(true, sample);
        }
        let epoch = self.tree.offset_epoch;
        let wakes = &self.tree.wakes;
        let pending = wakes.pending as usize;
        // A new viewport takes the whole pass at the boundary, before Props:
        // the check is defensive.
        let Some(ports) = wakes.scrolled_since(epoch).filter(|_| !wakes.view_stale()) else {
            return self.recull_wakes(true, sample);
        };
        // A port listed twice (two changes in one frame) is walked once. An
        // index whose node is gone holds no entry below (`forget_below`), so
        // it is never walked. A port below another listed one counts its
        // entries twice (its walk and the outer one's step over it): a
        // smaller budget, or the whole pass, never a missed test.
        let mut reach = 0usize;
        for (k, &port) in ports.iter().enumerate() {
            if !ports[..k].contains(&port) {
                reach = reach.saturating_add(wakes.below_at(port) as usize);
            }
        }
        if reach >= pending {
            return self.recull_wakes(true, sample);
        }
        let due = self.tree.is_sampled_frame().then_some(sample);
        let Tree {
            table,
            entries,
            rects,
            child_offsets,
            work,
            wakes,
            ..
        } = &mut self.tree;
        let mut owed = Owed::new();
        if reach != 0 {
            let geometry = (&*table, &**entries, &**rects, &**child_offsets);
            let start = (pending - reach).saturating_mul(RECULL_WALK_PER_SPARED);
            let mut budget = start;
            for (k, &port) in ports.iter().enumerate() {
                if ports[..k].contains(&port) || wakes.below_at(port) == 0 {
                    continue;
                }
                let Some(port) = table.id_at(port) else {
                    continue;
                };
                if !retest_scrolled(geometry, wakes, port, &ports, due, &mut budget, &mut owed) {
                    wakes.stats.walked += (start - budget) as u64;
                    return self.recull_wakes(true, sample);
                }
            }
            wakes.stats.walked += (start - budget) as u64;
        }
        wakes.seen_epoch = epoch;
        // The walks read the table; the marks write it.
        for &slot in owed.slots() {
            let node = wakes.nodes[slot as usize];
            wakes.take_back(slot);
            dirty(table, work, node, PAINT);
        }
        #[cfg(debug_assertions)]
        self.tree.debug_assert_culls_fresh(owed.slots().is_empty());
        !owed.slots().is_empty()
    }

    /// Mark the Paint of every wake due by this frame's sample, `sample`.
    fn fire_wakes(&mut self, sample: i64) {
        let Tree {
            table, work, wakes, ..
        } = &mut self.tree;
        wakes.fire(sample, |node| {
            dirty(table, work, node, PAINT);
        });
    }

    /// Test the pending wakes' culling again; with `due`, mark the Paint
    /// of each one back in view whose wake is due at this sampled frame's
    /// sample, `sample`. Returns whether one was marked.
    fn recull_wakes(&mut self, due: bool, sample: i64) -> bool {
        let due = due && self.tree.is_sampled_frame();
        let Tree {
            table,
            entries,
            rects,
            child_offsets,
            offset_epoch,
            work,
            wakes,
            ..
        } = &mut self.tree;
        let viewport = wakes.viewport;
        wakes.recull(*offset_epoch, due, sample, |node, mark| {
            if mark {
                dirty(table, work, node, PAINT);
                true
            } else {
                Self::node_in_view(table, entries, rects, child_offsets, viewport, node)
            }
        })
    }

    /// The pending wakes' culling after a layout that moved or resized
    /// nodes, or a new scroll epoch (F-621). Every pending wake is tested
    /// ([`Self::recull_wakes`]) after a new epoch or viewport, when the
    /// lists are long against the pending wakes, when the entries below
    /// what moved could be as many as those pending, or when the walk
    /// passes its budget (the whole pass is idempotent over the wakes
    /// already re-tested); otherwise only the wakes this layout can have
    /// moved are ([`Self::recull_moved`]). Out of line, as the whole
    /// re-cull was before: inlined, its loops widen the boundary's frame
    /// for every frame with a wake pending, a relaid one or not.
    #[inline(never)]
    fn recull_after_layout(&mut self, sample: i64) {
        #[cfg(test)]
        if self.tree.wakes.force_whole_recull {
            self.recull_wakes(false, sample);
            return;
        }
        let wakes = &self.tree.wakes;
        let pending = wakes.pending as usize;
        let listed = self.layout.paint_moved.len() + self.layout.resized.len();
        let whole = wakes.seen_epoch != self.tree.offset_epoch
            || wakes.view_stale()
            || listed > RECULL_LIST_PER_WAKE.saturating_mul(pending);
        let reach = if whole { pending } else { self.recull_reach() };
        if reach >= pending
            || !self.recull_moved((pending - reach).saturating_mul(RECULL_WALK_PER_SPARED))
        {
            self.recull_wakes(false, sample);
        }
    }

    /// The wake entries the scoped re-cull would test (F-621): those below
    /// each moved node that paints, a resized node's own, and those below a
    /// resized node that clips, did not move and is not hidden. A moved
    /// node's count includes a moved descendant's, so it errs high: toward
    /// the whole pass.
    fn recull_reach(&self) -> usize {
        let Tree {
            table,
            entries,
            wakes,
            ..
        } = &self.tree;
        let frame = self.layout.frame;
        let mut reach = 0usize;
        for &node in &self.layout.paint_moved {
            reach = reach.saturating_add(wakes.below(node) as usize);
        }
        for &node in &self.layout.resized {
            let below = wakes.below(node);
            if below == 0 {
                continue;
            }
            let walks = Self::walks_clip(table, &entries[node.index() as usize], frame, node);
            let own = usize::from(wakes.slot(node) != wake::NO_SLOT);
            reach = reach.saturating_add(if walks { below as usize } else { own });
        }
        reach
    }

    /// Test again the view of each pending wake this frame's layout can
    /// have moved (F-621): those under a moved node that paints, a resized
    /// node's own, and those under a resized node that clips, did not move
    /// and is not hidden (a hidden one lists each node it hid).
    /// `node_in_view` reads a node's rect and commit, its ancestors'
    /// offsets and child offsets, a clipping ancestor's size and the
    /// viewport. Place lists every new offset (in `paint_moved` for a node
    /// that paints or holds one, as every wake does), a run or an
    /// unmeasure every new size or commit (a hide or a show lists each
    /// node of the subtree), and the child offsets and the viewport take
    /// the whole re-cull; a clip is fixed at mount and a node keeps its
    /// parent for life. The walks step over subtrees with no entry
    /// ([`wake::Wakes::below`]) and over a moved node below their root,
    /// which its own listing walks. Returns false, with some wakes
    /// re-tested, once the walks visit `budget` nodes: the caller then
    /// re-tests them all. Debug builds check the result against a fresh
    /// test of every pending wake.
    #[cold]
    #[inline(never)]
    fn recull_moved(&mut self, mut budget: usize) -> bool {
        let Tree {
            table,
            entries,
            rects,
            child_offsets,
            wakes,
            ..
        } = &mut self.tree;
        let frame = self.layout.frame;
        let geometry = (&*table, &**entries, &**rects, &**child_offsets);
        let start = budget;
        for &node in &self.layout.paint_moved {
            if wakes.below(node) == 0 {
                continue;
            }
            if !retest_below(geometry, wakes, frame, node, &mut budget) {
                wakes.stats.walked += start as u64;
                return false;
            }
        }
        for &node in &self.layout.resized {
            if wakes.below(node) == 0 {
                continue;
            }
            let entry = &entries[node.index() as usize];
            if Self::walks_clip(table, entry, frame, node) {
                if !retest_below(geometry, wakes, frame, node, &mut budget) {
                    wakes.stats.walked += start as u64;
                    return false;
                }
            } else if entry.moved != frame
                && let Some(slot) = wakes.pending_slot(node)
            {
                let in_view =
                    Self::node_in_view(table, entries, rects, child_offsets, wakes.viewport, node);
                wakes.retest(slot, in_view);
            }
        }
        wakes.stats.walked += (start - budget) as u64;
        #[cfg(debug_assertions)]
        self.tree.debug_assert_culls_fresh(true);
        true
    }

    /// Whether the scoped re-cull walks resized `node`'s subtree (F-621):
    /// it clips (its size bounds its descendants' views), it did not move
    /// this frame (its listing in `paint_moved` walks it), and it is not
    /// hidden (a hide lists each node it hid, its wakes' own listings).
    #[inline]
    fn walks_clip(table: &NodeTable, entry: &Entry, frame: u32, node: NodeId) -> bool {
        entry.moved != frame
            && entry.committed.is_some()
            && table
                .node(node)
                .is_some_and(|node| node.child_row().is_some())
    }

    /// Whether `node` is measured and its layout rect intersects every
    /// ancestor clipping container (`child_row().is_some()`, such as a scroll
    /// viewport) and the window's logical `viewport` (`N6`: out-of-view loops
    /// request zero frames).
    ///
    /// A node its parent's run did not measure is hidden (unmeasured: no
    /// committed entry, size 0, its offset kept) and out of view wherever
    /// its kept origin lies: a hidden clock, every-frame waker or loop asks
    /// for no frame. Hiding and showing it again both list it as resized,
    /// which re-tests the culling.
    ///
    /// Unconfigured headless viewports (`viewport == 0x0` with no clipping
    /// ancestor) treat mounted, measured nodes as visible so layout-free unit
    /// tests keep running.
    fn node_in_view(
        table: &NodeTable,
        entries: &[Entry],
        rects: &[[f32; 4]],
        child_offsets: &[[f32; 2]],
        viewport: Size,
        node: NodeId,
    ) -> bool {
        if !table.contains(node) {
            return false;
        }
        let index = node.index() as usize;
        let self_rect = rects[index];
        let zero_area = self_rect[2] <= 0.0 || self_rect[3] <= 0.0;
        // An unmeasured node's size is 0 (unmeasure zeroes it with its
        // entry; Place writes offsets only): a sized one, such as a
        // scroll's pending wakes at each view test, pays one branch on a
        // flag it computed.
        debug_assert!(
            zero_area || entries[index].committed.is_some(),
            "{node:?} is unmeasured with a size"
        );
        if zero_area && entries[index].committed.is_none() {
            return false;
        }
        let mut x0 = 0.0_f32;
        let mut y0 = 0.0_f32;
        let mut x1 = self_rect[2];
        let mut y1 = self_rect[3];

        let mut cur = node;
        loop {
            let cr = rects[cur.index() as usize];
            x0 += cr[0];
            y0 += cr[1];
            x1 += cr[0];
            y1 += cr[1];
            let Some(parent) = table.node(cur).and_then(NodeRef::parent) else {
                break;
            };
            let off = child_offsets[parent.index() as usize];
            x0 += off[0];
            y0 += off[1];
            x1 += off[0];
            y1 += off[1];
            if let Some(p_ref) = table.node(parent)
                && p_ref.child_row().is_some()
            {
                let pr = rects[parent.index() as usize];
                let pw = pr[2];
                let ph = pr[3];
                if pw <= 0.0 || ph <= 0.0 {
                    return false;
                }
                if zero_area {
                    if x0 < 0.0 || y0 < 0.0 || x0 >= pw || y0 >= ph {
                        return false;
                    }
                } else {
                    if x1 <= 0.0 || y1 <= 0.0 || x0 >= pw || y0 >= ph {
                        return false;
                    }
                    x0 = x0.max(0.0);
                    y0 = y0.max(0.0);
                    x1 = x1.min(pw);
                    y1 = y1.min(ph);
                }
            }
            cur = parent;
        }

        if viewport.width > 0.0 && viewport.height > 0.0 {
            if zero_area {
                if x0 < 0.0 || y0 < 0.0 || x0 >= viewport.width || y0 >= viewport.height {
                    return false;
                }
            } else if x1 <= 0.0 || y1 <= 0.0 || x0 >= viewport.width || y0 >= viewport.height {
                return false;
            }
        }
        true
    }

    /// Cold slow path (`N6`, F-631): update out-of-view culling for looping
    /// animations and overlay-band loops whenever layout, viewport, scroll
    /// offsets (`offset_epoch`), or loop registrations change. Walks only the
    /// subtrees under moved nodes, resized clipping containers, scrolled ports
    /// (reusing F-630's scroll log), and newly registered loop nodes when they
    /// hold fewer loops than the total, falling back to a whole sync on
    /// viewport change, log overflow, long lists, or budget exhaustion.
    /// It also runs the one-shots' hidden check (F-622).
    #[cold]
    #[inline(never)]
    fn sync_loop_visibility(&mut self) {
        let viewport = self.layout.root.max;
        let owed = self.hidden_check_owed();
        let epoch = self.tree.offset_epoch;
        let last_epoch = self.tree.anim.table.last_vis_offset_epoch();
        let total = self.tree.anim.total_ambient_count();
        let (anim_changed, band_changed) = if total == 0 {
            self.tree.anim.loops.clear_dirty();
            self.tree.anim.table.mark_vis_synced(epoch);
            (false, false)
        } else {
            let ports = if epoch == last_epoch {
                Some([wake::NO_PORT; wake::SCROLL_LOG])
            } else {
                self.tree.wakes.scrolled_between(last_epoch, epoch)
            };
            let listed = self.layout.moved.len() + self.layout.resized.len();
            let force_whole = {
                #[cfg(test)]
                {
                    self.tree.anim.loops.force_whole_vis_sync
                }
                #[cfg(not(test))]
                {
                    false
                }
            };
            let whole = force_whole
                || self.tree.anim.loops.view_stale(viewport)
                || self.tree.anim.loops.dirty_overflow()
                || ports.is_none()
                || listed > RECULL_LIST_PER_WAKE.saturating_mul(total);
            if whole {
                self.sync_loops_whole(viewport, epoch, (false, false))
            } else {
                let ports = ports.expect("ports checked above");
                let reach = self.loop_layout_reach(ports);
                if reach >= total {
                    self.sync_loops_whole(viewport, epoch, (false, false))
                } else {
                    let budget = (total - reach).saturating_mul(RECULL_WALK_PER_SPARED);
                    self.sync_loops_layout_scoped(viewport, epoch, ports, reach, budget)
                }
            }
        };
        // One-shots' hidden state changes only on a hide or a show, which
        // the layout flags, or at a registration on a node with no layout
        // (F-621).
        if owed {
            let Tree { entries, anim, .. } = &mut self.tree;
            let hidden = |node: NodeId| Self::unlaid(entries, node);
            let _ = anim.table.update_hidden(hidden);
            let _ = anim.band.update_hidden(hidden);
        }
        if anim_changed || band_changed || owed {
            self.tree.sync_anim_flags();
        } else {
            #[cfg(debug_assertions)]
            {
                let before = self.tree.anim_state;
                self.tree.sync_anim_flags();
                debug_assert_eq!(
                    self.tree.anim_state, before,
                    "anim_state drifted when sync_loop_visibility changed nothing"
                );
            }
        }
    }

    /// Upper bound on how many loops a scoped layout + scroll + dirty-node
    /// visibility sync will test (F-631). Errs high (toward a whole sync).
    fn loop_layout_reach(&self, ports: [u32; wake::SCROLL_LOG]) -> usize {
        let Tree {
            table,
            entries,
            anim,
            ..
        } = &self.tree;
        let loops = &anim.loops;
        let frame = self.layout.frame;
        let mut reach = 0usize;
        for &node in &self.layout.moved {
            reach = reach.saturating_add(loops.below(node) as usize);
        }
        for &node in &self.layout.resized {
            let below = loops.below(node);
            if below == 0 {
                continue;
            }
            let walks = Self::walks_clip(table, &entries[node.index() as usize], frame, node);
            let own = loops.own_total(node) as usize;
            reach = reach.saturating_add(if walks { below as usize } else { own });
        }
        for (k, &port) in ports.iter().enumerate() {
            if !ports[..k].contains(&port) {
                reach = reach.saturating_add(loops.below_at(port) as usize);
            }
        }
        for &idx in loops.dirty_nodes() {
            reach = reach.saturating_add(loops.own_total_at(idx) as usize);
        }
        reach
    }

    /// Whole-table loop visibility sync (F-631): runs `anim.update_visibility`,
    /// preserving any `(anim_changed, band_changed)` already flipped by an
    /// aborted scoped walk so caches and band dirtiness stay exact.
    fn sync_loops_whole(
        &mut self,
        viewport: Size,
        epoch: u64,
        prev_changed: (bool, bool),
    ) -> (bool, bool) {
        let Tree {
            table,
            entries,
            rects,
            child_offsets,
            anim,
            ..
        } = &mut self.tree;
        #[cfg(test)]
        {
            anim.loops.vis_whole_syncs += 1;
        }
        #[cfg(test)]
        let mut climbs = 0u64;
        let (a, b) = anim.update_visibility(|node| {
            #[cfg(test)]
            {
                climbs += 1;
            }
            Self::node_in_view(table, entries, rects, child_offsets, viewport, node)
        });
        #[cfg(test)]
        {
            anim.loops.vis_climbs += climbs;
        }
        if prev_changed.0 && !a {
            anim.table.finish_visibility_sync();
        }
        if prev_changed.1 && !b {
            anim.band.finish_visibility_sync();
        }
        anim.loops.set_tested_viewport(viewport);
        anim.loops.clear_dirty();
        anim.table.mark_vis_synced(epoch);
        #[cfg(debug_assertions)]
        self.tree.debug_assert_loop_vis_fresh(viewport);
        (prev_changed.0 | a, prev_changed.1 | b)
    }

    /// Scoped loop visibility sync over moved nodes, resized nodes, scrolled
    /// ports, and newly registered loop nodes (F-631). Falls back to
    /// [`Self::sync_loops_whole`] if the walk budget is exhausted.
    fn sync_loops_layout_scoped(
        &mut self,
        viewport: Size,
        epoch: u64,
        ports: [u32; wake::SCROLL_LOG],
        reach: usize,
        start_budget: usize,
    ) -> (bool, bool) {
        let mut changed = (false, false);
        if reach != 0 {
            let (dirty_copy, dirty_len) = self.tree.anim.loops.dirty_log();
            let frame = self.layout.frame;
            let Tree {
                table,
                entries,
                rects,
                child_offsets,
                anim,
                ..
            } = &mut self.tree;
            let geometry = (&*table, &**entries, &**rects, &**child_offsets);
            let mut budget = start_budget;
            let mut within_budget = true;
            for &node in &self.layout.moved {
                if anim.loops.below(node) == 0 {
                    continue;
                }
                if !retest_loops_below(
                    geometry,
                    anim,
                    viewport,
                    frame,
                    node,
                    &mut budget,
                    &mut changed,
                ) {
                    within_budget = false;
                    break;
                }
            }
            if within_budget {
                within_budget = Self::retest_resized_loops(
                    geometry,
                    anim,
                    &self.layout.resized,
                    viewport,
                    frame,
                    &mut budget,
                    &mut changed,
                );
            }
            if within_budget {
                within_budget = Self::retest_scrolled_ports(
                    geometry,
                    anim,
                    viewport,
                    &ports,
                    &mut budget,
                    &mut changed,
                );
            }
            #[cfg(test)]
            {
                anim.loops.vis_walked += (start_budget - budget) as u64;
            }
            if !within_budget {
                return self.sync_loops_whole(viewport, epoch, changed);
            }
            Self::retest_dirty_loops_and_finish(
                geometry,
                anim,
                viewport,
                &dirty_copy[..dirty_len],
                &mut changed,
            );
        }
        self.tree.anim.loops.clear_dirty();
        self.tree.anim.table.mark_vis_synced(epoch);
        #[cfg(debug_assertions)]
        self.tree.debug_assert_loop_vis_fresh(viewport);
        changed
    }

    fn retest_resized_loops(
        geometry @ (table, entries, rects, child_offsets): Geometry<'_>,
        anim: &mut crate::anim::AnimState,
        resized: &[NodeId],
        viewport: Size,
        frame: u32,
        budget: &mut usize,
        changed: &mut (bool, bool),
    ) -> bool {
        for &node in resized {
            if anim.loops.below(node) == 0 {
                continue;
            }
            let entry = &entries[node.index() as usize];
            if Self::walks_clip(table, entry, frame, node) {
                if !retest_loops_below(geometry, anim, viewport, frame, node, budget, changed) {
                    return false;
                }
            } else if entry.moved != frame && anim.loops.owns_any(node) {
                #[cfg(test)]
                {
                    anim.loops.vis_climbs += 1;
                }
                let in_view =
                    Self::node_in_view(table, entries, rects, child_offsets, viewport, node);
                let (a, b) = anim.retest_loop_node(node, in_view);
                changed.0 |= a;
                changed.1 |= b;
            }
        }
        true
    }

    fn retest_scrolled_ports(
        geometry @ (table, _, _, _): Geometry<'_>,
        anim: &mut crate::anim::AnimState,
        viewport: Size,
        ports: &[u32; wake::SCROLL_LOG],
        budget: &mut usize,
        changed: &mut (bool, bool),
    ) -> bool {
        for (k, &port) in ports.iter().enumerate() {
            if ports[..k].contains(&port) || anim.loops.below_at(port) == 0 {
                continue;
            }
            let Some(port_id) = table.id_at(port) else {
                continue;
            };
            if !retest_loops_scrolled(geometry, anim, viewport, port_id, ports, budget, changed) {
                return false;
            }
        }
        true
    }

    fn retest_dirty_loops_and_finish(
        (table, entries, rects, child_offsets): Geometry<'_>,
        anim: &mut crate::anim::AnimState,
        viewport: Size,
        dirty: &[u32],
        changed: &mut (bool, bool),
    ) {
        for &idx in dirty {
            if anim.loops.owns_any_at(idx)
                && let Some(node) = table.id_at(idx)
            {
                #[cfg(test)]
                {
                    anim.loops.vis_climbs += 1;
                }
                let in_view =
                    Self::node_in_view(table, entries, rects, child_offsets, viewport, node);
                let (a, b) = anim.retest_loop_node(node, in_view);
                changed.0 |= a;
                changed.1 |= b;
            }
        }
        if changed.0 {
            anim.table.finish_visibility_sync();
        }
        if changed.1 {
            anim.band.finish_visibility_sync();
        }
    }

    /// Whether the one-shots' hidden check is owed (F-621): a one-shot's
    /// hidden state is whether its node has no layout, which changes only
    /// when this frame's layout hid a node, or showed one while a one-shot
    /// is hidden (a show of a node with none hidden changes nothing, every
    /// first layout included), or at a registration on a node with no
    /// layout, which waits for the check.
    fn hidden_check_owed(&self) -> bool {
        let anim = &self.tree.anim;
        self.layout.hides
            || anim.table.hidden_dirty()
            || (self.layout.shows
                && (anim.table.has_hidden_oneshots() || anim.band.has_hidden_oneshots()))
    }

    /// Debug builds, at the Place→Paint boundary, after the hidden check
    /// ran or was skipped: every one-shot's hidden state is its node's, so
    /// a skipped check would have changed nothing (F-621).
    #[cfg(debug_assertions)]
    fn debug_assert_hidden_fresh(&self) {
        let entries = &self.tree.entries;
        let hidden = |node: NodeId| Self::unlaid(entries, node);
        debug_assert!(
            self.tree.anim.table.hidden_is_fresh(hidden),
            "a one-shot's hidden state changed with no hide or show"
        );
        debug_assert!(
            self.tree.anim.band.hidden_is_fresh(hidden),
            "a band one-shot's hidden state changed with no hide or show"
        );
    }

    /// Whether `node` has no layout: a parent's Measure hid it (or one of
    /// its ancestors), or it awaits its first. After a frame's layout, it is
    /// hidden (F-622).
    #[inline]
    fn unlaid(entries: &[Entry], node: NodeId) -> bool {
        entries
            .get(node.index() as usize)
            .is_none_or(|e| e.committed.is_none())
    }

    /// A one-shot just registered on `(node, channel)` on a node with no
    /// layout (F-622): one load for a node with a layout.
    #[inline]
    fn hide_if_unlaid(&mut self, node: NodeId, channel: u16) {
        if self.tree.entries[node.index() as usize].committed.is_none() {
            self.hide_unlaid(node, channel);
        }
    }

    /// With no frame owed, nothing can show the node before the shot would
    /// play: it starts hidden, and a staged one snaps (it never plays late).
    /// With a frame owed (a pane shown in the same turn, a node awaiting
    /// its first layout), the hidden check after that frame's layout
    /// decides: shown, it plays; still hidden, it snaps.
    #[cold]
    #[inline(never)]
    fn hide_unlaid(&mut self, node: NodeId, channel: u16) {
        if self.wants_frame_base() {
            self.tree.anim.table.mark_hidden_dirty();
        } else {
            self.tree.anim.table.hide_new(node, channel);
        }
    }

    /// Cold slow path (F-622): the hidden check of one-shots alone, after a
    /// layout that hid a node, or showed one while a one-shot is hidden
    /// (F-621), or a registration on a node with no layout, in a frame
    /// whose loops need no visibility sync.
    #[cold]
    #[inline(never)]
    fn sync_hidden(&mut self) {
        let Tree { entries, anim, .. } = &mut self.tree;
        let hidden = |node: NodeId| Self::unlaid(entries, node);
        let _ = anim.table.update_hidden(hidden);
        let _ = anim.band.update_hidden(hidden);
        self.tree.sync_anim_flags();
    }

    /// Cold slow path (`N6`, F-631): after `Props` bumps `offset_epoch` (e.g.
    /// a scroll) or plays a new looping band emitter, re-check only the loops
    /// below the scrolled ports (reusing F-630's scroll log) and newly
    /// registered loop nodes, publishing any resulting band visibility delta in
    /// the same frame.
    #[cold]
    #[inline(never)]
    fn sync_loop_visibility_after_props(&mut self, delta: &mut FrameDelta) -> bool {
        let viewport = self.layout.root.max;
        let epoch = self.tree.offset_epoch;
        let last_epoch = self.tree.anim.table.last_vis_offset_epoch();
        let total = self.tree.anim.total_ambient_count();
        let (anim_changed, band_changed) = if total == 0 {
            self.tree.anim.loops.clear_dirty();
            self.tree.anim.table.mark_vis_synced(epoch);
            (false, false)
        } else {
            let ports = if epoch == last_epoch {
                Some([wake::NO_PORT; wake::SCROLL_LOG])
            } else {
                self.tree.wakes.scrolled_between(last_epoch, epoch)
            };
            let force_whole = {
                #[cfg(test)]
                {
                    self.tree.anim.loops.force_whole_vis_sync
                }
                #[cfg(not(test))]
                {
                    false
                }
            };
            let whole = force_whole
                || self.tree.anim.loops.view_stale(viewport)
                || self.tree.anim.loops.dirty_overflow()
                || ports.is_none();
            if whole {
                self.sync_loops_whole(viewport, epoch, (false, false))
            } else {
                let ports = ports.expect("ports checked above");
                let loops = &self.tree.anim.loops;
                let mut reach = 0usize;
                for (k, &port) in ports.iter().enumerate() {
                    if !ports[..k].contains(&port) {
                        reach = reach.saturating_add(loops.below_at(port) as usize);
                    }
                }
                for &idx in loops.dirty_nodes() {
                    reach = reach.saturating_add(loops.own_total_at(idx) as usize);
                }
                if reach >= total {
                    self.sync_loops_whole(viewport, epoch, (false, false))
                } else {
                    let budget = (total - reach).saturating_mul(RECULL_WALK_PER_SPARED);
                    self.sync_loops_props_scoped(viewport, epoch, ports, reach, budget)
                }
            }
        };
        let wrote_band = if band_changed && self.tree.has_band() {
            let sample_time = if self.tree.is_sampled_frame() {
                self.tree.anim.table.current_sample_time()
            } else {
                None
            };
            self.tree.anim.publish_band(false, sample_time, true, delta)
        } else {
            false
        };
        if anim_changed || band_changed {
            self.tree.sync_anim_flags();
        } else {
            #[cfg(debug_assertions)]
            {
                let before = self.tree.anim_state;
                self.tree.sync_anim_flags();
                debug_assert_eq!(
                    self.tree.anim_state, before,
                    "anim_state drifted when sync_loop_visibility_after_props changed nothing"
                );
            }
        }
        wrote_band
    }

    /// Scoped post-Props loop visibility sync over scrolled ports and newly
    /// registered loop nodes (F-631).
    fn sync_loops_props_scoped(
        &mut self,
        viewport: Size,
        epoch: u64,
        ports: [u32; wake::SCROLL_LOG],
        reach: usize,
        start_budget: usize,
    ) -> (bool, bool) {
        let mut changed = (false, false);
        if reach != 0 {
            let (dirty_copy, dirty_len) = self.tree.anim.loops.dirty_log();
            let Tree {
                table,
                entries,
                rects,
                child_offsets,
                anim,
                ..
            } = &mut self.tree;
            let geometry = (&*table, &**entries, &**rects, &**child_offsets);
            let mut budget = start_budget;
            let within_budget = Self::retest_scrolled_ports(
                geometry,
                anim,
                viewport,
                &ports,
                &mut budget,
                &mut changed,
            );
            #[cfg(test)]
            {
                anim.loops.vis_walked += (start_budget - budget) as u64;
            }
            if !within_budget {
                return self.sync_loops_whole(viewport, epoch, changed);
            }
            Self::retest_dirty_loops_and_finish(
                geometry,
                anim,
                viewport,
                &dirty_copy[..dirty_len],
                &mut changed,
            );
        }
        self.tree.anim.loops.clear_dirty();
        self.tree.anim.table.mark_vis_synced(epoch);
        #[cfg(debug_assertions)]
        self.tree.debug_assert_loop_vis_fresh(viewport);
        changed
    }

    #[cold]
    #[inline(never)]
    fn lanes_with_anim(&mut self, full: bool, delta: &mut FrameDelta) -> bool {
        let sample_time = if self.tree.is_sampled_frame() {
            self.tree.anim.table.current_sample_time()
        } else {
            None
        };
        let paint_had_work = !self.tree.work.is_empty(PAINT);
        let _ = self.lanes(PAINT..=PAINT, full, delta);
        // Only the band's publish reads it, so a frame with no band skips the
        // publish-wait probes. A band first played in this frame's `Props`
        // publishes through `ran_props` instead.
        let frame_drawing = self.tree.has_band()
            && (full
                || paint_had_work
                || !self.tree.work.is_empty(PROPS)
                || !delta.is_empty()
                || self.publish_waits());
        let scale = self.layout.scale;
        let run_anim = self.tree.has_anim();
        if run_anim {
            let Tree {
                table, work, anim, ..
            } = &mut self.tree;
            anim.table.prepare_props(sample_time, scale, |node| {
                dirty(table, work, node, PROPS);
            });
        }
        let ran_props = if self.tree.work.is_empty(PROPS) {
            false
        } else {
            let r = self.props_pass(full, delta, false);
            self.boundary(PROPS);
            r
        };
        // WT2: palette fades step between Props and `finish_props`, outside
        // `prepare_props`/`finish_props` (which return early with no entry).
        if self.tree.anim.table.has_palette_fades() {
            let Tree { anim, paint, .. } = &mut self.tree;
            anim.table.step_palette_fades(sample_time, paint);
        }
        if run_anim {
            self.tree.anim.table.finish_props(sample_time, scale);
        }
        let ran_band = if self.tree.has_band() {
            self.tree
                .anim
                .publish_band(full, sample_time, frame_drawing || ran_props, delta)
        } else {
            false
        };
        self.tree.sync_anim_flags();
        ran_props || ran_band
    }

    /// Stage an instant palette write, cancelling any overlapping active
    /// palette cross-fades so stale animation never overwrites explicit writes.
    pub(crate) fn set_palette_impl(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        self.tree.paint.set_palette(first, entries)?;
        if self.tree.has_anim() && !entries.is_empty() {
            self.cancel_palette_fades_cold(first, entries.len());
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    fn cancel_palette_fades_cold(&mut self, first: u16, len: usize) {
        self.tree.anim.table.cancel_palette_fades(first, len);
        self.tree.sync_anim_flags();
    }

    /// Start or C0-retarget a linear premultiplied palette-range cross-fade
    /// (`Activity::Decorative`) from the painter's live palette mirror to `to`.
    /// Snaps immediately to `to` when `duration` is zero, [`MotionMode::Off`]
    /// is active, or the window is occluded (review S3).
    #[cold]
    #[inline(never)]
    pub(crate) fn fade_palette_impl(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError> {
        let end = usize::from(first) + to.len();
        if end > 1 << 16 {
            return Err(PaletteRangeError {
                first,
                count: to.len(),
            });
        }
        if to.is_empty() {
            return Ok(());
        }
        if duration.is_zero()
            || self.tree.motion_mode() == MotionMode::Off
            || self.tree.is_occluded()
        {
            return self.set_palette_impl(first, to);
        }
        let Tree { anim, paint, .. } = &mut self.tree;
        let active = anim.table.fade_palette(first, to, duration, curve, paint);
        if !active && paint.palette_len() < end {
            paint.set_palette(first, to)?;
        }
        self.tree.sync_anim_flags();
        Ok(())
    }

    /// `lanes`' passes in order, each with its boundary; returns whether
    /// Props ran (Paint writes the painter's scratch, never the delta).
    fn lanes(
        &mut self,
        lanes: std::ops::RangeInclusive<u8>,
        full: bool,
        delta: &mut FrameDelta,
    ) -> bool {
        let mut ran = false;
        for lane in lanes {
            if lane == PAINT {
                // Paint is the first reader of draw-order labels; every
                // mount and move of the frame (a lease's, each Build's) is
                // labelled by now. A published segment's new label is sent
                // before any segment is written.
                let Tree {
                    table, paint, work, ..
                } = &mut self.tree;
                table.label_pending(|id, label, change| paint.relabel(id, label, change));
                if let Some(text) = self.text.as_deref_mut()
                    && text.slots.begin_paint(self.layout.scale)
                {
                    paint.for_each_glyph_node(table, |table, id| dirty(table, work, id, PAINT));
                }
                if !self.layout.paint_moved.is_empty() {
                    self.paint_moves();
                }
            }
            // A Build that woke or mounted past the awake high-water: the
            // lists this Measure, Place and Paint fill get room first, one
            // reserve each, not a doubling at a time as they list the nodes.
            if lane == MEASURE && self.tree.work.awake_grew {
                self.fit_awake_room();
            }
            let pass = self.pass(lane, full, delta);
            ran |= lane == PROPS && pass;
            self.boundary(lane);
        }
        ran
    }

    /// The Place→Paint boundary's moves: a moved segment root's origin row
    /// is queued; a moved non-root re-paints itself and its descendants
    /// down to the first roots below it, whose origin rows are queued. The
    /// walk steps over the roots' subtrees, over subtrees with no node
    /// that paints and over sleeping subtrees (their wake queues their
    /// roots' origin rows: `Tree::wake`), and a moved non-root under
    /// another one that moved walks nothing: the walk above covers it.
    /// Only moves of nodes that paint or hold one are listed
    /// ([`Entry::paints`]), so a frame that moves only plain nodes walks
    /// nothing. Out of line: the frame asks whether the list is empty
    /// first.
    #[inline(never)]
    fn paint_moves(&mut self) {
        let Self {
            tree, layout, walk, ..
        } = self;
        for &moved in &layout.paint_moved {
            tree.paint.count_move_listed();
            let Some(node) = tree.table.node(moved) else {
                continue;
            };
            if node.flags().contains(NodeFlags::ORIGIN) {
                tree.paint.queue_moved_origin(moved);
                continue;
            }
            if moved_above(&tree.table, &tree.entries, layout.frame, node) {
                continue;
            }
            walk.clear();
            let Some(mut nodes) = tree.table.preorder(moved) else {
                continue;
            };
            while let Some(id) = nodes.next() {
                let node = tree.table.node(id).expect("a preorder walks mounted nodes");
                if node.lanes().contains(sleep::ASLEEP) || !tree.entries[id.index() as usize].paints
                {
                    // Sleeping subtrees hold no records (their roots' origin
                    // rows are queued when they wake), and nothing below a
                    // non-painting node paints.
                    nodes.skip_children();
                    continue;
                }
                walk.push(id);
                if node.flags().contains(NodeFlags::ORIGIN) {
                    nodes.skip_children();
                }
            }
            tree.paint.count_move_walk(walk.len());
            for &id in walk.iter() {
                let node = tree.table.node(id).expect("listed just now");
                let flags = node.flags();
                if flags.contains(NodeFlags::ORIGIN) {
                    tree.paint.queue_moved_origin(id);
                } else if flags.contains(NodeFlags::PAINTS) {
                    // Its base moved with it: the Paint climbs again.
                    tree.paint.forget_base(id);
                    // A Paint listed only to check its memos runs only if
                    // one changed: the move makes it definite.
                    let paint = LaneBits::from_bits(1 << PAINT);
                    if !node.lanes().contains(paint) || tree.work.checked(id, PAINT) {
                        tree.paint.count_move_rerecord();
                        dirty(&mut tree.table, &mut tree.work, id, PAINT);
                    }
                }
            }
        }
    }

    /// Build, Measure and their rounds, the resized marks, and Place.
    fn lay_out(&mut self, full: bool, delta: &mut FrameDelta) {
        self.lanes(BUILD..=MEASURE, full, delta);
        if !self.layout.requests.is_empty() {
            self.rounds(full, delta);
        }
        self.mark_resized();
        self.pass(PLACE, full, delta);
        self.boundary(PLACE);
        // The states of the owners this frame's Builds unmounted: only a
        // Build unmounts inside a frame, and no reader is alive here, so
        // they go in the frame that unmounted them.
        if self.owes_frees() {
            self.free_owned();
        }
    }

    /// F-132's layout rounds, after the first Build and Measure, when
    /// Measure requested Builds (new constraints of nodes whose Build read
    /// them): Build, Measure and their boundaries run again while it does.
    /// Only requests can be in the Build list here: every other Build mark
    /// after Build's pass is deferred, so a frame with no request skips
    /// this. Past [`MAX_ROUNDS`] the requests are deferred to
    /// the next frame, and the cap is counted.
    ///
    /// A [`MeasureCx::request_build`] lists its node here too: granted,
    /// once a round, its Build and then its Measure; refused, once a
    /// frame, its Measure, deferred to the next frame, where it can ask
    /// again (an ask the last round refused counts the cap too, unless its
    /// node had built twice, which no ninth round would change). Only a
    /// round refuses one (it needs a node that built twice this frame, or
    /// the last round), so a frame with no request still skips this. The
    /// loop ends when no Build is listed, or at [`MAX_ROUNDS`], whoever
    /// lists the Builds: a frame runs at most that many rounds.
    fn rounds(&mut self, full: bool, delta: &mut FrameDelta) {
        let start = self.deferred.len();
        let mut capped = false;
        loop {
            let last = self.layout.round == MAX_ROUNDS;
            let Tree {
                table, work, dry, ..
            } = &mut self.tree;
            for node in self.layout.requests.drain(..) {
                let built = &mut dry[node.index() as usize].built;
                match built.ask {
                    // F-132's request, of a node that may have been refused.
                    Ask::None | Ask::Retried => dirty(table, work, node, BUILD),
                    Ask::Granted => {
                        built.ask = Ask::None;
                        dirty(table, work, node, BUILD);
                        dirty(table, work, node, MEASURE);
                    }
                    Ask::Refused => {
                        built.ask = Ask::Retried;
                        // The cap, when the round refused it, not its Builds.
                        capped |= last && built.entries(self.number) < BUILDS_PER_FRAME;
                        self.deferred.push((node, MEASURE));
                    }
                }
            }
            if last && !work.is_empty(BUILD) {
                capped = true;
                while let Some(node) = work.pop(BUILD) {
                    if let Some(lanes) = table.lanes_mut(node) {
                        lanes.remove(LaneBits::from_bits(1 << BUILD));
                        // Only definite requests are listed here; a pop
                        // clears the flag all the same, as every pop does.
                        work.clear_check(node, BUILD);
                        self.deferred.push((node, BUILD));
                    }
                }
            }
            if work.is_empty(BUILD) {
                if capped {
                    self.visits.round_cap();
                }
                // The refused asks may ask again next frame.
                for &(node, lane) in &self.deferred[start..] {
                    if lane == MEASURE
                        && let Some(dry) = dry.get_mut(node.index() as usize)
                    {
                        dry.built.ask = Ask::None;
                    }
                }
                return;
            }
            self.layout.round += 1;
            self.visits.round();
            self.lanes(BUILD..=MEASURE, full, delta);
        }
    }

    /// A frame's start: its number, the layout lists cleared, the deferred
    /// marks listed, the drain and ingest, a FULL frame's marks, and
    /// every node's Semantics when it is owed.
    fn begin(&mut self, full: bool) {
        self.layout.round = 1;
        self.number = self.number.wrapping_add(1);
        if self.number == 0 {
            // Wrapped: no stamp may name a frame to come.
            for entry in &mut self.tree.entries {
                entry.touched = 0;
                entry.moved = 0;
            }
            for dry in &mut self.tree.dry {
                dry.built.forget_frames();
            }
            self.tree.hits.wrapped();
            self.tree.popups_wrapped();
            self.number = 1;
        }
        self.layout.frame = self.number;
        if let Some(text) = &mut self.text {
            // The shape cache keeps this frame's texts over older ones, and
            // any newly landed numeric tables wake waiting nodes before
            // Measure runs so Measure and Paint agree on 1x snapped pitch.
            let _ = text.begin_frame(&mut self.tree);
        }
        self.layout.stale_sizes = false;
        self.layout.touched.clear();
        self.layout.resized.clear();
        self.layout.hides = false;
        self.layout.shows = false;
        self.layout.moved.clear();
        self.layout.paint_moved.clear();
        let Tree { table, work, .. } = &mut self.tree;
        for (node, lane) in self.deferred.drain(..) {
            dirty(table, work, node, lane);
        }
        self.take();
        self.propagate(None);
        let mut lanes = 0;
        // A write's Props pass (`Marks::request_props_pass`) lists every
        // node's Props, as FULL does.
        let props_pass = self.marks.take_props_pass();
        if full || props_pass {
            // FULL replays the painter's records; only props, which have
            // no CPU copy, are written again.
            lanes |= 1 << PROPS;
        }
        if self.semantics_owed() {
            lanes |= 1 << SEMANTICS;
        }
        if lanes != 0 {
            for index in 0..self.tree.table.slots() {
                if let Some(node) = self.tree.table.id_at(index) {
                    self.tree.dirty_all(node, LaneBits::from_bits(lanes));
                }
            }
        }
    }

    /// The drain and the ingest.
    fn take(&mut self) {
        self.take_with(self.config.ingest, false);
    }

    /// The drain, then the ingest within `budget`: of the inboxes and maps
    /// the drain reported, or of every one (`all`, a covered window's
    /// ingest, which leaves the frames' turn as it was). Returns the
    /// events and keys applied.
    fn take_with(&mut self, mut budget: Budget, all: bool) -> usize {
        let Self {
            rows,
            changed,
            visits,
            inboxes,
            marks,
            states,
            edges,
            ..
        } = self;
        changed.clear();
        rows.take(|id| {
            visits.ingest();
            changed.push(id);
        });
        if changed.is_empty() && !all {
            return 0;
        }
        for &id in changed.iter() {
            match inboxes.of(id) {
                Some(inbox) => inboxes.due.push(inbox as u32),
                None => marks.push(id.index() as u32),
            }
        }
        if all {
            // Every slot, a reported one or not: a covered window's marks
            // wake nothing, and the push that filled an inbox to half may
            // call the feed waker before the first push's mark lands.
            inboxes.due.clear();
            inboxes.due.extend(0..inboxes.owned.len() as u32);
        } else {
            inboxes.order_due();
        }
        let mut total = 0;
        for &inbox in &inboxes.due {
            let Some(owned) = inboxes.owned[inbox as usize].as_mut() else {
                continue;
            };
            let from = marks.begin();
            let applied = owned.drain(budget, states, marks);
            budget = budget.after(applied);
            total += applied;
            // The class predicts the next ingest's work, so it gathers
            // every ingest's lanes; one that marked nothing (no budget
            // left, or equal values) leaves it as it was.
            let bits = marks.srcs()[from..]
                .iter()
                .fold(0, |bits, &src| bits | edges.summary(src));
            if bits != 0 {
                let class = &mut inboxes.class[inbox as usize];
                *class = Some(class.map_or(bits, |class| class | bits));
            }
        }
        inboxes.due.clear();
        total
    }

    /// Mark the readers of every marked source: a node's lane dirty, a
    /// memo Stale; then each newly flagged memo's readers, a node's lane
    /// check-dirty and a memo Check, until none is new. During lane
    /// `current`'s boundary, a reader in a lane already run is deferred,
    /// and check dirt there is validated first, and deferred only if a
    /// memo it read changed.
    fn propagate(&mut self, current: Option<u8>) {
        if self.marks.srcs().is_empty() {
            return;
        }
        self.pass = self.pass.wrapping_add(1);
        if self.pass == 0 {
            self.edges.reset_walks();
            self.pass = 1;
        }
        let Self {
            marks,
            edges,
            tree,
            memos,
            visits,
            deferred,
            config,
            pass,
            layout,
            ..
        } = self;
        let strict = cfg!(debug_assertions) && config.strict_phase_writes;
        let Tree { table, work, .. } = tree;
        for &src in marks.srcs() {
            edges.walk(table, src, *pass, visits, |table, reader| match reader {
                Reader::Node(node, lane) => match current {
                    // A sleeping reader is marked below: remembered, it runs
                    // when it wakes, not next frame. One `dirty_read` call
                    // site, so it stays inlined here.
                    Some(current) if lane <= current && !Tree::asleep(table, node) => {
                        assert!(
                            !strict,
                            "a {} write marked {} of {node:?}, whose pass is over this frame; it \
                             runs next frame (Config::strict_phase_writes)",
                            lane::NAMES[current as usize],
                            lane::NAMES[lane as usize],
                        );
                        layout.stale_sizes |= lane == MEASURE;
                        deferred.push((node, lane));
                    }
                    _ => dirty_read(table, work, node, lane),
                },
                Reader::Memo(memo) => memos.flag(memo, STALE),
            });
        }
        marks.clear();
        while let Some(memo) = memos.flagged.pop() {
            let Some(src) = memos.src(memo) else {
                continue;
            };
            edges.walk(table, src, *pass, visits, |table, reader| match reader {
                Reader::Node(node, lane) => match current {
                    // A sleeping reader's check flag is set: the memo is
                    // validated when it wakes, not here.
                    Some(current) if lane <= current => {
                        if !Tree::asleep(table, node) {
                            memos.checks.push((node, lane));
                        }
                    }
                    _ => check_mark(table, work, node, lane),
                },
                Reader::Memo(memo) => memos.flag(memo, CHECK),
            });
        }
        if let Some(current) = current
            && !self.memos.checks.is_empty()
        {
            self.validate_checks(current);
        }
    }

    /// Lane `current`'s boundary flagged memos read in lanes already run:
    /// validate each such reader's memos, and defer it to the next frame
    /// (definite there) only if one changed.
    fn validate_checks(&mut self, current: u8) {
        let strict = cfg!(debug_assertions) && self.config.strict_phase_writes;
        let mut checks = std::mem::take(&mut self.memos.checks);
        // A reader of several flagged memos is listed once for each.
        checks.sort_unstable();
        checks.dedup();
        for &(node, lane) in &checks {
            if self.validate_reads(node, lane) {
                assert!(
                    !strict,
                    "a {} write changed a memo that {node:?} read in {}, whose pass is over \
                     this frame; it runs next frame (Config::strict_phase_writes)",
                    lane::NAMES[current as usize],
                    lane::NAMES[lane as usize],
                );
                self.layout.stale_sizes |= lane == MEASURE;
                self.deferred.push((node, lane));
            }
        }
        checks.clear();
        self.memos.checks = checks;
        self.memo_commits();
        self.memo_upgrades();
    }

    /// Validate the memos `node` read in `lane`, in read order, up to the
    /// first that changed; returns whether one did.
    fn validate_reads(&self, node: NodeId, lane: u8) -> bool {
        let env = Env {
            rows: &self.rows,
            states: &self.states,
            memos: &self.memos,
            node,
        };
        self.edges.fwd(node, lane).iter().any(|fwd| {
            self.memos
                .of(fwd.src)
                .is_some_and(|memo| self.memos.validate(env, memo))
        })
    }

    /// A check-dirty `node` popped from `lane`: validate the memos it read
    /// there and flush. Returns whether it runs: a memo changed, or an
    /// upgrade walk made the lane definite.
    fn check_pop(&mut self, node: NodeId, lane: u8) -> bool {
        let changed = self.validate_reads(node, lane);
        self.memo_commits();
        self.memo_upgrades();
        let run = changed || !self.tree.work.checked(node, lane);
        self.tree.work.clear_check(node, lane);
        if !run {
            self.visits.check_skip();
        }
        run
    }

    /// Commit the read lists the memos' recomputes logged, whatever became
    /// of the reader that ran them, before its own.
    fn memo_commits(&mut self) {
        self.memos
            .commit(&mut self.edges, &self.tree.table, &mut self.visits);
    }

    /// Each memo that changed: its node readers' lanes become definite
    /// (a check-dirty Measure lane on a node a dry run measured walks up,
    /// rule 2), and its flagged memo readers Stale.
    fn memo_upgrades(&mut self) {
        if !self.memos.has_upgrades() {
            return;
        }
        let list = self.memos.take_upgrades();
        let skips = self.memos.skips_checks();
        let Self {
            edges,
            tree,
            memos,
            visits,
            ..
        } = self;
        for &memo in &list {
            let Some(src) = memos.src(memo) else {
                continue;
            };
            edges.readers(&tree.table, src, visits, |reader| match reader {
                Reader::Node(node, lane) => {
                    if !skips {
                        tree.work.upgrade(node, lane);
                    }
                }
                Reader::Memo(reader) => memos.upgrade(reader),
            });
        }
        memos.walked(list);
        let Tree { table, work, .. } = tree;
        for at in 0..work.dry_walks.len() {
            let node = work.dry_walks[at];
            walk_dry(table, work, node);
        }
        work.dry_walks.clear();
    }

    /// Apply lane `lane`'s queued writes and propagate them.
    fn boundary(&mut self, lane: u8) {
        if !self.queue.is_empty() && self.queue.apply(&mut self.states, &mut self.marks) {
            self.props_asks();
        }
        self.propagate(Some(lane));
    }

    /// List the Props of each node whose Paint asked for it
    /// ([`PaintCx::request_props`]): it runs in this frame's Props pass,
    /// or in the next frame's when the pass is over (the post-Props Paint).
    #[cold]
    #[inline(never)]
    fn props_asks(&mut self) {
        let Tree {
            table, work, paint, ..
        } = &mut self.tree;
        for node in paint.scratch.props_asks.drain(..) {
            if table.contains(node) {
                dirty(table, work, node, PROPS);
            }
        }
    }

    /// Run every node listed in `lane`; returns whether any ran. Most of a
    /// frame's passes find nothing listed: this check is inlined, so they
    /// return before [`Self::pass_listed`]'s prologue. An empty Measure
    /// pass still runs after a scale change, which it takes into its
    /// miss-every-commit flags in the frame it was made in (a scale change
    /// lists every root's Measure, so only a window with no root has it
    /// empty).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    fn pass(&mut self, lane: u8, full: bool, delta: &mut FrameDelta) -> bool {
        if self.tree.work.is_empty(lane) && (lane != MEASURE || !self.layout.rescale) {
            return false;
        }
        self.pass_listed(lane, full, delta)
    }

    /// [`Self::pass`] when it has work: out of line, so the frame keeps
    /// none of it.
    #[inline(never)]
    fn pass_listed(&mut self, lane: u8, full: bool, delta: &mut FrameDelta) -> bool {
        if lane == MEASURE {
            return self.measure_pass();
        }
        if lane == PROPS {
            return self.props_pass(full, delta, true);
        }
        let bit = LaneBits::from_bits(1 << lane);
        let mut ran = false;
        // The text owner, loaded once a pass: a Place or a Paint that runs
        // it asks it at the next take. Build and Semantics share the loop
        // and compare each node against no owner: Build's stamp says when
        // the owner's Build ran (`text_after_frame`), and Semantics asks
        // nothing.
        let owner = if lane == PLACE || lane == PAINT {
            self.ime_owner()
        } else {
            None
        };
        while let Some(node) = self.tree.work.pop(lane) {
            let Some(lanes) = self.tree.table.lanes_mut(node) else {
                continue;
            };
            lanes.remove(bit);
            if self.tree.work.checked(node, lane) && !self.check_pop(node, lane) {
                continue;
            }
            let index = node.index() as usize;
            if lane == BUILD {
                if !self.enter_build(node) {
                    continue;
                }
                let entry = &mut self.tree.entries[index];
                entry.reads_constraints = false;
                if entry.init_owed {
                    self.init_node(node, index);
                }
            }
            let Some(mut body) = self.tree.bodies[index].take() else {
                continue;
            };
            self.visits.node(lane);
            ran = true;
            if owner == Some(node) {
                self.ask_owner();
            }
            self.levels[0].reset();
            self.run(lane, node, &mut *body);
            if lane == BUILD && self.tree.declares_popups() {
                self.after_owner_build(node);
            }
            let computed = self.memos.computed();
            if computed {
                self.memo_commits();
            }
            if self.tree.table.contains(node) {
                self.commit(node, lane);
                self.tree.bodies[index] = Some(body);
            } else {
                self.tree.drop_gone(node, body);
            }
            if computed {
                self.memo_upgrades();
            }
        }
        ran
    }

    /// Dedicated `PROPS` pass hoisting loop-invariant animation/frame fields
    /// out of the per-node loop (`S-anim R8`) and supporting `PropsCx`
    /// overlay-band plays/retires.
    fn props_pass(&mut self, full: bool, delta: &mut FrameDelta, publish_band_after: bool) -> bool {
        let bit = LaneBits::from_bits(1 << PROPS);
        let mut ran = false;
        let anim_time = self.tree.anim.table.current_sample_time();
        let sample_time = if self.tree.is_sampled_frame() {
            anim_time
        } else {
            None
        };
        let props_frame = PropsFrame {
            sample_time,
            scale: self.layout.scale,
            motion_mode: self.tree.motion_mode(),
            occluded: self.tree.is_occluded(),
            has_anim: self.tree.has_anim(),
        };
        let whole = full || self.marks.passing();
        // The text owner, loaded once a pass: a Props that runs it asks it.
        let owner = self.ime_owner();
        while let Some(node) = self.tree.work.pop(PROPS) {
            let Some(lanes) = self.tree.table.lanes_mut(node) else {
                continue;
            };
            lanes.remove(bit);
            if self.tree.work.checked(node, PROPS) && !self.check_pop(node, PROPS) {
                continue;
            }
            let index = node.index() as usize;
            let Some(mut body) = self.tree.bodies[index].take() else {
                continue;
            };
            self.visits.node(PROPS);
            ran = true;
            if owner == Some(node) {
                self.ask_owner();
            }
            self.levels[0].reset();
            let after;
            {
                let Self {
                    rows,
                    states,
                    memos,
                    edges,
                    levels,
                    tree,
                    marks,
                    ..
                } = self;
                let (own, origin) = tree
                    .table
                    .node(node)
                    .map(|n| (n.rows(), n.origin_row()))
                    .unwrap_or_default();
                let Tree {
                    table,
                    child_offsets,
                    offset_epoch,
                    anim,
                    ..
                } = &mut *tree;
                let mut cx = PropsCx {
                    node,
                    delta,
                    full,
                    whole,
                    own,
                    origin,
                    child_offset: &mut child_offsets[index],
                    offset_epoch,
                    frame: &props_frame,
                    table,
                    anim,
                    after: 0,
                    commands: &mut marks.commands,
                };
                body.props(
                    &Rd::new(
                        rows,
                        states,
                        memos,
                        edges.fwd(node, PROPS),
                        &levels[0],
                        node,
                    ),
                    &mut cx,
                );
                after = cx.after;
            }
            if after != 0 {
                // WM1's `PropsCx::request_paint`: the node's Paint runs in
                // the frame's post-Props Paint pass, before publish.
                if after & AFTER_PAINT != 0 {
                    dirty(&mut self.tree.table, &mut self.tree.work, node, PAINT);
                }
                // A scroll: the wakes below the node are tested again after
                // Props, and only they (F-630).
                if after & AFTER_SCROLL != 0 {
                    self.tree.wakes.note_scroll(node, self.tree.offset_epoch);
                }
            }
            let computed = self.memos.computed();
            if computed {
                self.memo_commits();
            }
            if self.tree.table.contains(node) {
                self.commit(node, PROPS);
                self.tree.bodies[index] = Some(body);
            } else {
                self.tree.drop_gone(node, body);
            }
            if computed {
                self.memo_upgrades();
            }
        }
        let (band_touched, band_accepted_ambient) = self.tree.anim.band.take_props_touch();
        if band_touched {
            ran |= self.finish_props_band(
                full,
                sample_time,
                band_accepted_ambient,
                publish_band_after,
                delta,
            );
        }
        ran
    }

    #[cold]
    #[inline(never)]
    fn finish_props_band(
        &mut self,
        full: bool,
        sample_time: Option<Instant>,
        accepted_ambient: bool,
        publish_band_after: bool,
        delta: &mut FrameDelta,
    ) -> bool {
        // F-622: a Props body's one-shot on a hidden node is dropped before
        // its first publish (Props has no layout to refuse it by).
        if self.tree.anim.band.has_unstamped() {
            let Tree { entries, anim, .. } = &mut self.tree;
            let _ = anim.band.update_hidden(|node| Self::unlaid(entries, node));
        }
        if accepted_ambient {
            self.tree
                .anim
                .table
                .seed_ambient_user_input(self.input.last_user_activity);
            self.tree.anim.table.mark_vis_dirty();
            self.tree.sync_anim_flags();
            if publish_band_after {
                self.sync_loop_visibility();
            }
        }
        let wrote = if publish_band_after {
            self.tree.anim.publish_band(full, sample_time, true, delta)
        } else {
            false
        };
        self.tree.sync_anim_flags();
        wrote
    }

    /// Stamp `node`'s Build in this round; false, and the mark deferred to
    /// the next frame, when it built in this round already (F-153, which
    /// stops a strict debug build) or twice this frame (F-132's bound: the
    /// program did nothing wrong, so no stop).
    fn enter_build(&mut self, node: NodeId) -> bool {
        let current = self.layout.round;
        let built = &mut self.tree.dry[node.index() as usize].built;
        let (round, entry) = if built.frame == self.number {
            (built.round, built.entry)
        } else {
            (0, 0)
        };
        if round != current && entry < BUILDS_PER_FRAME {
            built.frame = self.number;
            built.round = current;
            built.entry = entry + 1;
            return true;
        }
        assert!(
            !(round == current && cfg!(debug_assertions) && self.config.strict_phase_writes),
            "Build of {node:?} was marked again after it built in this round; it builds next \
             frame (Config::strict_phase_writes)"
        );
        self.deferred.push((node, BUILD));
        false
    }

    /// One reader call.
    fn run(&mut self, lane: u8, node: NodeId, body: &mut dyn Body) {
        let Self {
            rows,
            states,
            memos,
            edges,
            levels,
            layout,
            prev,
            tree,
            queue,
            visits,
            gone,
            text,
            ..
        } = self;
        let log = &levels[0];
        if lane == BUILD {
            prev.clear();
            prev.extend_from_slice(edges.fwd(node, lane));
            let rd = Rd::new(rows, states, memos, prev, log, node);
            body.build(
                &rd,
                &mut BuildCx {
                    node,
                    tree,
                    edges,
                    queue,
                    visits,
                    gone,
                    text: text.as_deref_mut(),
                    memos,
                    kept: &layout.scratch.kept,
                },
            );
            return;
        }
        if lane == PLACE {
            let Tree {
                table,
                rects,
                entries,
                boxes,
                ..
            } = &mut *tree;
            let mut cx = PlaceCx {
                node,
                queue,
                table,
                rects,
                entries,
                boxes: (!boxes.is_empty()).then_some(&**boxes),
                moved: &mut layout.moved,
                paint_moved: &mut layout.paint_moved,
                visits,
                scale: layout.scale,
                frame: layout.frame,
                #[cfg(any(test, feature = "counters"))]
                overflowed: 0,
                #[cfg(any(test, feature = "counters"))]
                scrolls: false,
            };
            body.place(
                &Rd::new(rows, states, memos, edges.fwd(node, lane), log, node),
                &mut cx,
            );
            // Counted once the Place is done, so a node may declare that it
            // scrolls its children before or after it places them.
            #[cfg(any(test, feature = "counters"))]
            if cx.overflowed > 0 && !cx.scrolls {
                cx.visits.overflow(u64::from(cx.overflowed));
                layout.last_overflow = Some(crate::visits::Overflow {
                    node,
                    site: crate::visits::OverflowSite::Place,
                });
            }
            return;
        }
        let prev = edges.fwd(node, lane);
        match lane {
            PAINT => {
                let rd = Rd::new(rows, states, memos, prev, log, node);
                paint_node(
                    tree,
                    &rd,
                    queue,
                    node,
                    body,
                    layout.scale,
                    text.as_deref_mut(),
                );
            }
            PROPS => unreachable!("PROPS runs via props_pass"),
            _ => body.semantics(
                &Rd::new(rows, states, memos, prev, log, node),
                &mut SemanticsCx { node },
            ),
        }
    }

    /// Commit a call's reads: nothing when they matched the last call's.
    fn commit(&mut self, node: NodeId, lane: u8) {
        let log = &self.levels[0];
        let keep = log.cursor.get();
        if !log.diverged.get() && keep as usize == self.edges.fwd(node, lane).len() {
            return;
        }
        let tail = log.tail.borrow();
        self.edges
            .commit(&self.tree.table, node, lane, keep, &tail, &mut self.visits);
    }

    /// The Measure pass: deepest first, each listed node measured
    /// in place under its committed constraints (a root under the
    /// viewport's); a never-committed one is left to its parent, which its
    /// mount marked, and after a scale change every node but the roots is.
    /// A size change marks the parent's Measure (the climb); an unchanged
    /// size stops it (the cutoff). Returns whether any ran.
    fn measure_pass(&mut self) -> bool {
        let need = (usize::from(self.tree.deepest) + 1).min(MAX_NESTING);
        if self.levels.len() < need {
            self.levels.resize_with(need, Log::new);
        }
        // A scale change misses every hit in the frame's first pass only.
        self.layout.all_miss = std::mem::take(&mut self.layout.rescale);
        self.layout.rescaled |= self.layout.all_miss;
        let bit = LaneBits::from_bits(1 << MEASURE);
        let mut ran = false;
        while let Some(node) = self.tree.work.pop(MEASURE) {
            let Some(lanes) = self.tree.table.lanes_mut(node) else {
                continue;
            };
            lanes.remove(bit);
            if self.tree.work.checked(node, MEASURE) && !self.check_pop(node, MEASURE) {
                continue;
            }
            let parent = self.tree.table.node(node).and_then(NodeRef::parent);
            let index = node.index() as usize;
            let c = match (parent, self.tree.entries[index].committed) {
                (None, _) => self.layout.root,
                // A scale change lists every root, and each root's run
                // misses every commit below it: run in place first, a
                // node would run its subtree once more.
                (Some(_), _) if self.layout.all_miss => continue,
                (Some(_), Some(c)) => c,
                (Some(_), None) => continue,
            };
            let before = rect_size(&self.tree.rects[index]);
            let baseline = self.tree.entries[index].baseline;
            self.next_run();
            ran = true;
            let size = self.measure_in_place(node, c);
            let computed = self.memos.computed();
            if computed {
                self.memo_commits();
            }
            self.commit_deferred();
            let changed = size != before
                || measure::baseline_changed(self.tree.entries[index].baseline, baseline);
            if computed {
                self.memo_upgrades();
            }
            if let Some(parent) = parent
                && (changed || self.planted_endless_climb())
                && !self.planted_no_climb()
            {
                dirty(&mut self.tree.table, &mut self.tree.work, parent, MEASURE);
            }
        }
        self.layout.all_miss = false;
        ran
    }

    /// [`LayoutMutant::CutoffNeverStops`] is planted.
    #[cfg(feature = "mutants")]
    fn planted_endless_climb(&self) -> bool {
        self.layout.planted(LayoutMutant::CutoffNeverStops)
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_endless_climb(&self) -> bool {
        false
    }

    /// [`LayoutMutant::NoClimb`] is planted.
    #[cfg(feature = "mutants")]
    fn planted_no_climb(&self) -> bool {
        self.layout.planted(LayoutMutant::NoClimb)
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_no_climb(&self) -> bool {
        false
    }

    /// Start an outermost run: a new stamp, every stamp forgotten when
    /// the count wraps.
    fn next_run(&mut self) {
        self.layout.run = self.layout.run.wrapping_add(1);
        if self.layout.run == 0 {
            // Wrapped: no stamp may name a run to come.
            for entry in &mut self.tree.entries {
                entry.run = 0;
            }
            for dry in &mut self.tree.dry {
                dry.forget_runs();
            }
            self.layout.asked = 0;
            self.layout.run = 1;
        }
    }

    /// Run `node`'s measure under `c` at level 0.
    fn measure_in_place(&mut self, node: NodeId, c: Constraints) -> Size {
        let Self {
            rows,
            states,
            memos,
            edges,
            levels,
            layout,
            tree,
            queue,
            visits,
            text,
            ..
        } = self;
        let Tree {
            table,
            bodies,
            rects,
            entries,
            dry,
            boxes,
            work,
            ..
        } = tree;
        let mut nest = Nest {
            rows,
            states,
            memos,
            edges,
            table,
            bodies,
            levels,
            rects,
            entries,
            dry,
            dry_used: &mut work.dry_used,
            boxes: (!boxes.is_empty()).then_some(&mut **boxes),
            layout,
            visits,
            text: text.as_deref_mut(),
            level: 0,
        };
        measure::run(&mut nest, queue, node, c)
    }

    /// Commit the read lists the outermost run left, in run order.
    fn commit_deferred(&mut self) {
        let Layout { commits, tails, .. } = &mut self.layout;
        for deferred in commits.drain(..) {
            let start = deferred.start as usize;
            let tail = &tails[start..start + deferred.len as usize];
            self.edges.commit(
                &self.tree.table,
                deferred.node,
                MEASURE,
                deferred.keep,
                tail,
                &mut self.visits,
            );
        }
        tails.clear();
    }

    /// After the last round, against the frame's start: each node still
    /// mounted whose size changed (a first commit and an unmeasure count,
    /// and on a scale change every node measured) is resized: its Place and
    /// Paint run, and its parent's Place. A new baseline alone runs the
    /// parent's Place; text measured at a new pixel width alone runs the
    /// node's Paint.
    fn mark_resized(&mut self) {
        let Layout {
            touched,
            resized,
            hides,
            shows,
            rescaled,
            ..
        } = &mut self.layout;
        let all = std::mem::take(rescaled);
        let Tree {
            table,
            work,
            rects,
            entries,
            paint,
            ..
        } = &mut self.tree;
        for start in touched.iter() {
            let (node, index) = (start.node, start.node.index() as usize);
            // A later round's Build unmounted it: no list names it. Its
            // slot's flag is left to a node mounted there (a mount resets
            // the entry), which has its own place in the list.
            let Some(parent) = table.node(node).map(NodeRef::parent) else {
                continue;
            };
            let repaint = std::mem::take(&mut entries[index].repaint);
            let end = entries[index].committed.map(|_| rect_size(&rects[index]));
            if start.size == end && !(all && end.is_some()) {
                if repaint && end.is_some() {
                    dirty(table, work, node, PAINT);
                }
                if measure::baseline_changed(start.baseline, entries[index].baseline)
                    && let Some(parent) = parent
                {
                    dirty(table, work, parent, PLACE);
                }
                continue;
            }
            resized.push(node);
            // A hide or a show (F-621).
            *hides |= end.is_none();
            *shows |= start.size.is_none();
            dirty(table, work, node, PLACE);
            dirty(table, work, node, PAINT);
            if let Some(parent) = parent {
                dirty(table, work, parent, PLACE);
            }
        }
        if all {
            // An unmeasured node keeps its offset and no Place moves it, so
            // no resize marks it, yet its records' base is rounded at the
            // scale too. O(the nodes), on a scale change only.
            for (index, entry) in entries.iter().enumerate() {
                if entry.committed.is_none()
                    && let Some(node) = table.id_at(index as u32)
                    && paint.has_records(node)
                {
                    dirty(table, work, node, PAINT);
                }
            }
        }
    }
}

/// A frame's Paint of `node`: its call, then its records cut off against
/// the store. Out of line: the pass that runs it runs every lane's
/// nodes, and the painter's work would crowd Measure's and Place's there.
///
/// Most Paints are of a node whose entry keeps its spot (a segment root,
/// or a base kept at the scale): those read the entry once, and only the
/// node's painter, its entry and its id live across the body's call, so
/// the frame saves three register pairs, not seven (F-335). The rest
/// climb, in [`paint_climbed`].
#[inline(never)]
fn paint_node(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    mut text: Option<&mut text::WindowText>,
) {
    // Only a planted table lists a node with no segment: a slot that keeps
    // its generation (`Mutant::GenerationStays`) passes a stale id on to
    // the plain node now in it. Its Paint is skipped, so the oracle's
    // checks report the stale id.
    #[cfg(feature = "mutants")]
    if tree.table.planted() && !node_paints(tree, node) {
        return;
    }
    debug_assert!(
        node_paints(tree, node),
        "{node:?} is listed for Paint but declared no segment"
    );
    if !paint_kept::<false>(tree, rd, queue, node, body, scale, text.as_deref_mut()) {
        paint_unkept(tree, rd, queue, node, body, scale, text);
    }
}

/// `node`'s Paint at the spot its entry keeps, when it keeps one and its
/// entry paints with `NodeFlags::WAKES` or not, as `WAKES` asks
/// ([`Painter::paint_kept`]): whether it ran.
#[allow(clippy::inline_always)]
#[inline(always)]
fn paint_kept<const WAKES: bool>(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    text: Option<&mut text::WindowText>,
) -> bool {
    let Tree {
        table,
        rects,
        paint,
        entries,
        boxes,
        anim,
        ..
    } = &mut *tree;
    let index = node.index() as usize;
    paint.paint_kept::<WAKES>(node, scale, |spot, scratch| {
        let rect = rects[index];
        body.paint(
            rd,
            &mut PaintCx {
                node,
                queue,
                scratch,
                size: Size::new(rect[2], rect[3]),
                base: spot.base,
                row: spot.row,
                root: spot.root,
                table,
                recheck: false,
                text_call: 0,
                entries,
                boxes,
                scale,
                text,
                ranges: &mut anim.ranges,
            },
        );
    })
}

/// A frame's Paint of `node` off the plain kept path: its entry paints
/// with `NodeFlags::WAKES` (asked of the painter's entry, a line the kept
/// test just read), or its spot is climbed. Small and out of line, so the
/// kept Paint carries none of it, and both calls are tail calls.
#[inline(never)]
fn paint_unkept(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    text: Option<&mut text::WindowText>,
) {
    if tree.paint.paints_wakes(node) {
        paint_waking(tree, rd, queue, node, body, scale, text);
    } else {
        paint_climbed(tree, rd, queue, node, body, scale, text);
    }
}

/// A frame's Paint of `node`, which paints with `NodeFlags::WAKES`: at its
/// kept spot or climbed, then its ask stored. Out of line, so a plain
/// Paint pays nothing for wakes.
#[inline(never)]
fn paint_waking(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    mut text: Option<&mut text::WindowText>,
) {
    if !paint_kept::<true>(tree, rd, queue, node, body, scale, text.as_deref_mut()) {
        paint_climbed(tree, rd, queue, node, body, scale, text);
    }
    let slot = tree.wakes.slot(node);
    if slot == wake::NO_SLOT {
        // An entry paints with `WAKES` only while its node holds a wake
        // entry: never here. The ask is dropped, not left for the next.
        debug_assert!(false, "{node:?} paints with WAKES but holds no wake entry");
        tree.paint.scratch.ask = wake::NONE;
        return;
    }
    tree.store_wake(node, slot);
}

/// The `anim_state` bits with `WAKES_PENDING` read again from `wakes`.
const fn wake_bits(anim_state: u16, wakes: &wake::Wakes) -> u16 {
    if wakes.pending > 0 {
        anim_state | WAKES_PENDING
    } else {
        anim_state & !WAKES_PENDING
    }
}

/// Unmounted `node`'s wake entry leaves the table; the entry moved into
/// its slot keeps its wake. If `node` was a `WALL` reader, remove it and
/// drop the anchor once none remain (A1).
#[cold]
#[inline(never)]
fn unmount_wake(wakes: &mut wake::Wakes, anim_state: &mut u16, node: NodeId) {
    wakes.remove(node);
    *anim_state = wake_bits(*anim_state, wakes);
    if !wakes.wall_reader_nodes().is_empty() && !wakes.remove_wall(node) {
        *anim_state &= !WALL_READERS;
    }
}

/// Whether `node` is mounted and declared a segment.
fn node_paints(tree: &Tree, node: NodeId) -> bool {
    tree.table
        .node(node)
        .is_some_and(|node| node.flags().contains(NodeFlags::PAINTS))
}

/// A frame's Paint of `node` when its entry keeps no spot: its base is
/// climbed (and kept), or a planted table's stale id has no entry. Out of
/// line, so the kept Paint's frame does not hold what the climb needs.
#[inline(never)]
fn paint_climbed(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    text: Option<&mut text::WindowText>,
) {
    paint_call(tree, rd, queue, node, body, scale, text, false);
    tree.paint.finish(node);
}

/// One Paint call of `node`'s `body`, recorded into the painter's
/// scratch at the node's spot; `recheck`: a test's re-check.
#[allow(clippy::inline_always)]
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn paint_call(
    tree: &mut Tree,
    rd: &Rd<'_, lane::Paint>,
    queue: &mut Queue,
    node: NodeId,
    body: &mut dyn Body,
    scale: f32,
    text: Option<&mut text::WindowText>,
    recheck: bool,
) {
    let Tree {
        table,
        rects,
        paint,
        entries,
        boxes,
        anim,
        ..
    } = tree;
    let spot = paint.spot(node, table, rects, scale, recheck);
    let index = node.index() as usize;
    let rect = rects[index];
    body.paint(
        rd,
        &mut PaintCx {
            node,
            queue,
            scratch: &mut paint.scratch,
            size: Size::new(rect[2], rect[3]),
            base: spot.base,
            row: spot.row,
            root: spot.root,
            table,
            recheck,
            text_call: 0,
            entries,
            boxes,
            scale,
            text,
            ranges: &mut anim.ranges,
        },
    );
}

impl std::fmt::Debug for Phases {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Phases")
            .field("nodes", &self.tree.table)
            .field("states", &self.states)
            .field("visits", &self.visits)
            .finish_non_exhaustive()
    }
}

/// The window, edited outside a frame ([`Phases::lease`]).
pub struct Lease<'p> {
    phases: &'p mut Phases,
}

impl Lease<'_> {
    pub(crate) fn rows(&self) -> &Rows {
        &self.phases.rows
    }

    /// The window's change set.
    #[must_use]
    pub fn changes(&self) -> &Changes {
        self.phases.changes()
    }

    /// The root node.
    #[must_use]
    pub const fn root(&self) -> NodeId {
        self.phases.root
    }

    /// The node table.
    #[must_use]
    pub const fn nodes(&self) -> &NodeTable {
        &self.phases.tree.table
    }

    /// A new state, made by `make`, whose locals and memos get the
    /// window's source ids. The read edges' per-source columns are sized
    /// for those ids here, so the frame that first reads one grows none.
    pub fn insert_state<S: Send + 'static>(
        &mut self,
        make: impl FnOnce(&mut StateCx<'_, S>) -> S,
    ) -> StateId<S> {
        let phases = &mut *self.phases;
        let id = phases.states.insert(&mut phases.memos, make);
        phases
            .edges
            .reserve(phases.states.sources_end(), phases.memos.slots_end());
        id
    }

    /// Remove a state and drop it, with the inboxes and memos it owns (a
    /// memo's edges with it); its locals' and memos' ids are free to
    /// reuse, and a read of one of its memos panics. Their edges go with
    /// them (F-370): a reader still mounted keeps its other reads, so a
    /// later state that takes the ids wakes none of the old readers, and a
    /// first write there is classed by its own readers alone. Returns
    /// whether it existed. The inboxes go first (each closed, its id
    /// freed), so a state whose drop joins its feed thread finds that
    /// thread's pushes refused, not waiting on a full inbox. The state is
    /// dropped, not handed back, so no local whose id was freed can move
    /// into another state.
    #[must_use = "false: the state was removed already"]
    pub fn remove_state<S: Send + 'static>(&mut self, id: StateId<S>) -> bool {
        if self.phases.states.get(id).is_none() {
            return false;
        }
        self.phases.drop_state(id.into())
    }

    /// The state `id`.
    #[must_use]
    pub fn state<S: Send + 'static>(&self, id: StateId<S>) -> Option<&S> {
        self.phases.states.get(id)
    }

    /// Write state `id`: its locals' edits mark their readers for the next
    /// frame.
    pub fn update<S: Send + 'static, R>(
        &mut self,
        id: StateId<S>,
        write: impl FnOnce(&mut S, &mut Marks) -> R,
    ) -> Option<R> {
        let phases = &mut *self.phases;
        let state = phases.states.get_mut(id)?;
        Some(write(state, &mut phases.marks))
    }

    /// Mount a node with `body`; it runs Build to Props next frame (Paint
    /// only when `spec` declares a segment), and Semantics while it is on
    /// ([`Phases::set_semantics`]).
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
        let body = self.phases.tree.seat(body);
        self.phases.tree.mount(parent, at, spec, body)
    }

    /// Move `node` among its siblings (a handler's bring to front); a new
    /// order runs its parent's Measure and Place next frame.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::move_to`].
    pub fn move_to(&mut self, node: NodeId, at: At) -> Result<(), NodeError> {
        let phases = &mut *self.phases;
        phases.tree.move_to(node, at, &mut phases.visits)
    }

    /// Unmount `node` and its subtree; returns the count removed.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::unmount`]. The states its nodes made at their init
    /// ([`Body::init`]) are removed before it returns, but those of the
    /// node whose handler calls it, which go once the handler returns.
    pub fn unmount(&mut self, node: NodeId) -> Result<u32, NodeError> {
        let phases = &mut *self.phases;
        let count = phases.tree.unmount(
            &mut phases.edges,
            &mut phases.visits,
            &mut phases.gone,
            phases.text.as_deref_mut(),
            node,
            |_| {},
        )?;
        // No reader is alive outside a frame's lanes: the states its nodes
        // owned go now.
        if phases.owes_frees() {
            phases.free_owned();
        }
        Ok(count)
    }

    /// Move the key focus to `to`, or clear it with `None`:
    /// [`Event::FocusLost`] goes to the node that had it, then
    /// [`Event::FocusGained`] to `to`. From a handler (through
    /// [`EventCx::lease`]) it lands once that input is delivered, as
    /// [`EventCx::focus`] does; from outside one, at the next dispatch or
    /// hover re-test, before any input not yet dispatched, input that
    /// arrived before the ask included. The last ask before it lands wins.
    /// A node that is not [`NodeFlags::FOCUSABLE`] or not mounted by then
    /// changes nothing, nor does a hidden one (a parent's run did not
    /// measure it) unless a frame is wanted, which may show it: then it
    /// lands on trust, and the hover re-test after that frame moves it on
    /// if the node is still hidden. A focus event's handler cannot ask, nor
    /// can an unmounted node's [`Event::Leave`] handler (see
    /// [`NodeFlags::HOVERED`]). It asks for no frame: the focus handlers' writes do. The focus it moves
    /// is the program's ([`crate::input::FocusCause::Program`]), from a
    /// handler or outside one.
    pub fn focus(&mut self, to: Option<NodeId>) {
        self.phases.ask_focus(to);
    }

    /// Name `node` a key home of the window when `on`, or drop it when not
    /// (F-932): a node a key goes to first while nothing has the focus,
    /// before the last root with [`NodeFlags::KEYS`], as macOS sends keys
    /// to a window's main scroll view. The window keeps the last
    /// [`MAX_KEY_HOMES`] named, the newest first: naming one again makes it
    /// the newest, and naming a fifth frees the places of the unmounted
    /// ones and, with all four still mounted, drops the oldest, which hears
    /// again only when it is named again. The order is the order of naming,
    /// not of roots.
    ///
    /// A key goes to the newest that may hear one: mounted with `KEYS`,
    /// shown (not hidden or asleep), in no closing (inert) root, and in no
    /// root below one that carries `KEYS` or [`NodeFlags::MODAL`] (a modal
    /// root, or a pop-up root that takes keys, hears first, as it does
    /// with no key home). So when the newest unmounts, sleeps or goes
    /// under a sheet, the one named before it takes the keys again. A
    /// newest that heard the key first as its captor passes it to the last
    /// root, not to an older one, so a press and its repeats name one node.
    ///
    /// It hears what the key route carries with no focus: a fresh press, a
    /// modifier's own key edge and a menu command, at its own origin, and
    /// the repeats of a press it took. What it does not handle goes on to
    /// the last root with `KEYS`, then to the last-stop hotkeys, as before;
    /// what it handles, they do not hear (a preempting hotkey still hears
    /// first). A focus anywhere takes the keys first, a pop-up root's own
    /// included (a sheet with no Tab stop focuses its root, so a key home
    /// in it hears nothing while it is open). An unmounted one hears
    /// nothing, and its place is freed at a naming that needs it, so an
    /// unmount pays nothing for it. A node not mounted is not named. A
    /// Build names one through [`Kids::set_key_home`], as a main scroll
    /// does each time it builds.
    pub fn set_key_home(&mut self, node: NodeId, on: bool) {
        self.phases.tree.name_key_home(node, on);
    }

    /// The key home a key would go to now if nothing had the focus
    /// ([`Self::set_key_home`]): the newest named that may hear one.
    #[must_use]
    pub fn key_home(&self) -> Option<NodeId> {
        self.phases.live_key_home(None)
    }

    /// Replace `node`'s flags but the ones fixed at mount
    /// ([`NodeFlags::AT_MOUNT`]) and the core's own
    /// ([`NodeFlags::CORE_SET`]).
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_flags`].
    pub fn set_flags(&mut self, node: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        let phases = &mut *self.phases;
        let old = phases.tree.set_flags(node, flags)?;
        if phases.focused() == Some(node) {
            phases.sync_focus_takes_text();
        }
        Ok(old)
    }

    /// Set palette slots from `first`; the next frame publishes them, and
    /// every FULL frame the whole palette. Cancels any active palette
    /// cross-fade overlapping `[first, first + entries.len())`.
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16.
    pub fn set_palette(
        &mut self,
        first: u16,
        entries: &[PaletteEntry],
    ) -> Result<(), PaletteRangeError> {
        self.phases.set_palette_impl(first, entries)
    }

    /// Cross-fade palette slots from `first` from the current on-screen palette
    /// mirror to `to` in linear premultiplied RGBA over `duration` using
    /// `curve` (`Activity::Decorative`, zero node visits, zero segment writes).
    ///
    /// Core-anchored (`AC1`): the start instant is stamped one nominal 120 Hz
    /// period (`8_333_333 ns`) before the first sampled frame so idle windows
    /// never snap on wakeup and frame 1 already shows progress. Re-triggering
    /// an active range preserves C0 continuity by copying the live mirror
    /// values as the new start colors. Snaps directly to exact `to` when
    /// `duration` is zero, under [`MotionMode::Off`], or on an unsampled
    /// [`Phases::frame`].
    ///
    /// # Errors
    ///
    /// When the slots run past the palette's 2^16; nothing is written.
    pub fn fade_palette(
        &mut self,
        first: u16,
        to: &[PaletteEntry],
        duration: Duration,
        curve: Curve,
    ) -> Result<(), PaletteRangeError> {
        self.phases.fade_palette_impl(first, to, duration, curve)
    }

    /// Register a closed-form one-shot [`Track`] on `(node, channel)` with
    /// `activity`. Does nothing if `node` is not mounted.
    ///
    /// The track keeps its own `start`: an explicit schedule. A start from
    /// an event belongs in [`Self::retarget_track`], which the core stamps at
    /// the frame (review N3).
    ///
    /// On a node hidden by an ancestor's Measure it asks for no frame and runs
    /// no `Props` while hidden (F-622, F-627): shown again it samples once at
    /// that frame's time (continuing mid-flight, never from its start, or
    /// landing on its end value and retiring if it already ended).
    pub fn register_track(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        track: Track,
    ) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let delta = self
            .phases
            .tree
            .anim
            .table
            .register_track(node, channel, activity, track);
        if delta != 0 {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        self.phases.hide_if_unlaid(node, channel);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Retarget a one-shot [`Track`] on `(node, channel)` to `to` over
    /// `duration`. The core stamps the start (review N3): the next sampled
    /// frame starts it at that frame's sample time, so the first frame shows
    /// its first step, never a jump one or two periods in. A live one-shot on
    /// the channel keeps C0 continuity (`from` is that motion sampled at the
    /// stamping time); otherwise it starts from `fallback_from`.
    ///
    /// On a node hidden by an ancestor's Measure it asks for no frame and runs
    /// no `Props` while hidden (F-622, F-627), landing on its end value when
    /// shown, never playing late, unless a frame is already owed, for any
    /// reason: then the hidden check after that frame's layout decides. To play
    /// it on show, show first, then stage.
    #[expect(
        clippy::too_many_arguments,
        reason = "one call per retarget; a builder would cost the hot funnel a struct"
    )]
    pub fn retarget_track(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_from: f32,
        to: f32,
        duration: Duration,
        curve: Curve,
    ) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let delta = self.phases.tree.anim.table.stage_track(
            node,
            channel,
            activity,
            fallback_from,
            to,
            duration,
            curve,
        );
        if delta != 0 {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        self.phases.hide_if_unlaid(node, channel);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Register a closed-form analytical [`Spring`] on `(node, channel)` with
    /// `activity`. Does nothing if `node` is not mounted.
    ///
    /// The spring keeps its own start: an explicit schedule. A start from an
    /// event belongs in [`Self::retarget_spring`], which the core stamps at
    /// the frame (review N3).
    ///
    /// On a node hidden by an ancestor's Measure it asks for no frame and runs
    /// no `Props` while hidden (F-622, F-627): shown again it samples once at
    /// that frame's time (continuing mid-flight, never from its start, or
    /// landing on its end value and retiring if it already ended).
    pub fn register_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        spring: Spring,
    ) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let delta = self
            .phases
            .tree
            .anim
            .table
            .register_spring(node, channel, activity, spring);
        if delta != 0 {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        self.phases.hide_if_unlaid(node, channel);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Retarget a [`Spring`] on `(node, channel)` to `to`. The core stamps
    /// the start at the next sampled frame (review N3), preserving both
    /// position and velocity of a live one-shot at that time, or starting from
    /// `(fallback_pos, 0)` otherwise.
    ///
    /// On a node hidden by an ancestor's Measure it asks for no frame and runs
    /// no `Props` while hidden (F-622, F-627), landing on its end value when
    /// shown, never playing late, unless a frame is already owed, for any
    /// reason: then the hidden check after that frame's layout decides. To play
    /// it on show, show first, then stage.
    pub fn retarget_spring(
        &mut self,
        node: NodeId,
        channel: u16,
        activity: Activity,
        fallback_pos: f32,
        to: f32,
        config: SpringConfig,
    ) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let delta = self.phases.tree.anim.table.stage_spring(
            node,
            channel,
            activity,
            fallback_pos,
            to,
            config,
        );
        if delta != 0 {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        self.phases.hide_if_unlaid(node, channel);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Register a looping [`Activity::Ambient`] animation on `(node, channel)`
    /// anchored at `phase_origin`. Dropped automatically when `node` unmounts.
    pub fn register_ambient(&mut self, node: NodeId, channel: u16, phase_origin: Instant) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let last_activity = self.phases.input.last_user_activity;
        let Tree { table, anim, .. } = &mut self.phases.tree;
        let delta = anim
            .table
            .register_ambient(node, channel, phase_origin, None, last_activity);
        if delta != 0 {
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        anim.note_loop_dirty(node);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Register a closed-form looping animation on `(node, channel)` anchored
    /// at `phase_origin` and paced by visible change via [`LoopSpec`]. Dropped
    /// automatically when `node` unmounts.
    ///
    /// Out-of-view culling (`N6`, review M1) follows `node`'s layout rect
    /// only, tested against its clipping ancestors and the viewport: a
    /// prop-row transform (a panel slid in by an animated origin row while
    /// its layout rect is off-screen) does not bring it into view, so its
    /// loop rests until the layout rect itself is visible.
    pub fn register_loop(
        &mut self,
        node: NodeId,
        channel: u16,
        phase_origin: Instant,
        spec: LoopSpec,
    ) -> bool {
        if !self.phases.tree.table.contains(node) {
            return false;
        }
        let last_activity = self.phases.input.last_user_activity;
        let Tree { table, anim, .. } = &mut self.phases.tree;
        let delta =
            anim.table
                .register_ambient(node, channel, phase_origin, Some(spec), last_activity);
        if delta != 0 {
            anim.update_anim_loop_counts(table, node, i64::from(delta));
        }
        anim.note_loop_dirty(node);
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Cancel a single animation registration on `(node, channel)`.
    pub fn cancel_animation(&mut self, node: NodeId, channel: u16) -> bool {
        let Some(was_ambient) = self.phases.tree.anim.table.cancel_tracked(node, channel) else {
            return false;
        };
        if was_ambient {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, -1);
        }
        self.phases.tree.sync_anim_flags();
        true
    }

    /// Cancel every animation registration owned by `node`. Does nothing
    /// and returns 0 if `node` is not mounted: a stale id whose slot a live
    /// node took again leaves that node's animations and the loop counts
    /// alone (F-642).
    pub fn cancel_node_animations(&mut self, node: NodeId) -> usize {
        if !self.phases.tree.table.contains(node) {
            return 0;
        }
        let (removed, ambient) = self.phases.tree.anim.table.unmount_tracked(node);
        if ambient > 0 {
            let Tree { table, anim, .. } = &mut self.phases.tree;
            anim.update_anim_loop_counts(table, node, -i64::try_from(ambient).unwrap_or(0));
        }
        if removed > 0 {
            self.phases.tree.sync_anim_flags();
        }
        removed
    }

    /// Set the window's [`MotionMode`].
    pub fn set_motion_mode(&mut self, mode: MotionMode) {
        self.phases.set_motion_mode(mode);
    }

    /// Current window [`MotionMode`].
    #[must_use]
    pub const fn motion_mode(&self) -> MotionMode {
        self.phases.motion_mode()
    }

    /// Opt in to (or disable with `None`) an ambient inactivity timeout.
    pub fn set_ambient_idle_timeout(&mut self, timeout: Option<Duration>) {
        self.phases.set_ambient_idle_timeout(timeout);
    }

    /// Configured ambient inactivity timeout (`None` by default).
    #[must_use]
    pub fn ambient_idle_timeout(&self) -> Option<Duration> {
        self.phases.ambient_idle_timeout()
    }

    /// Overlay-band emitter table handle (`play`, `retire`, `retire_owner`,
    /// `stats`).
    pub const fn band(&mut self) -> Band<'_> {
        Band::new(self.phases)
    }

    /// `node`'s origin row when it is a segment root, or `None` otherwise.
    #[must_use]
    pub fn origin_row(&self, node: NodeId) -> Option<kui_records::PropId> {
        self.phases.origin_row(node)
    }

    /// `node`'s descendant hit-test offset ([`PropsCx::set_child_offset`])
    /// as the last frame set it: `[0.0, 0.0]` when none or unmounted. An
    /// input's place under a scroll was hit-tested with it, so a handler
    /// adds its port's offset to turn its `at` into the port's points,
    /// right even after a wheel earlier in the same batch moved the scroll
    /// (which moves this offset only at the next Props).
    #[must_use]
    pub fn child_offset(&self, node: NodeId) -> [f32; 2] {
        self.phases.child_offset(node)
    }

    /// Mark `lanes` of `node` to run next frame. A Paint mark of a node
    /// with no segment is dropped: such a node is never painted.
    pub fn dirty(&mut self, node: NodeId, lanes: LaneBits) {
        self.phases.tree.dirty_all(node, lanes);
    }

    /// Give `node` `data` for its parent's layout (its flex factor); a
    /// change runs the parent's Measure and Place next frame. Returns the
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
        self.phases.tree.set_parent_data(node, data)
    }

    /// Give `node` node-level [`BoxProps`] applied by the Measure runner around
    /// its body's measure; a size/aspect change runs `node`'s Measure next
    /// frame (and an `inset` change runs its parent's Measure and Place).
    /// Passing [`BoxProps::NONE`] removes the box and recycles its slab slot.
    /// Returns the old box props.
    ///
    /// # Errors
    ///
    /// [`NodeError::Stale`] when `node` is not mounted.
    pub fn set_box_props(&mut self, node: NodeId, boxp: BoxProps) -> Result<BoxProps, NodeError> {
        self.phases.tree.set_box_props(node, boxp)
    }

    /// `node`'s body, if it is a `B`.
    #[must_use]
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.phases.tree.body(node)
    }

    /// `node`'s body, to change outside a frame (mark what it changed with
    /// [`Self::dirty`]). When it is the text owner's, the owner is asked
    /// for its text answer at the next take, so a program's edit reaches
    /// the host's text client with no frame.
    pub fn body_mut<B: Body>(&mut self, node: NodeId) -> Option<&mut B> {
        self.phases.text_leased(node);
        self.phases.tree.body_mut(node)
    }

    /// Give state `state` the inbox `inbox`: each frame's ingest drains it
    /// into the state through `apply`, whose local edits mark their
    /// readers. Removing the state drops the inbox.
    ///
    /// # Panics
    ///
    /// If `inbox` is another window's, or `state` was removed (no later
    /// removal could close the inbox).
    pub fn own_inbox<E: Send + 'static, S: Send + 'static>(
        &mut self,
        inbox: Inbox<E>,
        state: StateId<S>,
        apply: fn(&mut S, &mut Marks, &mut E),
    ) {
        assert!(
            inbox.is_in(self.phases.changes()),
            "a window owns only its own inboxes"
        );
        assert!(
            self.phases.states.get(state).is_some(),
            "own_inbox for {state:?}, which was removed"
        );
        let phases = &mut *self.phases;
        phases.inboxes.insert(
            &mut phases.states,
            Box::new(OwnedInbox {
                inbox,
                state,
                apply,
            }),
        );
    }

    /// Give state `state` the latest map `map`: each frame's ingest drains
    /// its dirty keys into the state through `apply`, within the window's
    /// budget, as an owned inbox's events. Removing the state drops the
    /// map.
    ///
    /// # Panics
    ///
    /// If `map` is another window's, or `state` was removed.
    pub fn own_latest_map<K: DenseKey + 'static, V: Copy + Send + 'static, S: Send + 'static>(
        &mut self,
        map: LatestMap<K, V>,
        state: StateId<S>,
        apply: fn(&mut S, &mut Marks, K, V),
    ) {
        assert!(
            map.is_in(self.phases.changes()),
            "a window owns only its own latest maps"
        );
        assert!(
            self.phases.states.get(state).is_some(),
            "own_latest_map for {state:?}, which was removed"
        );
        let phases = &mut *self.phases;
        phases
            .inboxes
            .insert(&mut phases.states, Box::new(OwnedMap { map, state, apply }));
    }
}

#[cfg(all(test, not(loom)))]
mod command_tests;
#[cfg(all(test, not(loom)))]
mod commands_tests;
#[cfg(all(test, not(loom)))]
mod cursor_tests;
#[cfg(all(test, not(loom)))]
mod deadline_tests;
#[cfg(all(test, not(loom)))]
mod dispatch_tests;
#[cfg(all(test, not(loom)))]
mod dry_tests;
#[cfg(all(test, not(loom)))]
mod focus_read_tests;
#[cfg(all(test, not(loom)))]
mod focus_tests;
#[cfg(all(test, not(loom)))]
mod gesture_tests;
#[cfg(all(test, not(loom)))]
mod hit_tests;
#[cfg(all(test, not(loom)))]
mod hooks_tests;
#[cfg(all(test, not(loom)))]
mod hotkey_tests;
#[cfg(all(test, not(loom)))]
mod ime_tests;
#[cfg(all(test, not(loom)))]
mod layout_tests;
#[cfg(all(test, not(loom)))]
mod loop_tests;
#[cfg(all(test, not(loom)))]
mod memo_tests;
#[cfg(all(test, not(loom)))]
mod overflow_tests;
#[cfg(all(test, not(loom)))]
mod owned_tests;
#[cfg(all(test, not(loom)))]
mod popup_tests;
#[cfg(all(test, not(loom)))]
mod scope_tests;
#[cfg(all(test, not(loom)))]
mod seat_tests;
#[cfg(all(test, not(loom)))]
mod sleep_tests;
#[cfg(all(test, not(loom)))]
mod tests;
#[cfg(all(test, not(loom)))]
mod wake_tests;
