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
//!    stage runs such a write in the same frame instead. A node builds
//!    once a frame: a second Build mark (a `BuildCx::dirty` of a node
//!    that built) is deferred the same way, so nodes that dirty each
//!    other end the frame. Before Paint, the node table labels the
//!    frame's mounts and moves in draw order
//!    ([`NodeTable::label_pending`]);
//! 5. Semantics, while assistive technology is on
//!    ([`Phases::set_semantics`]); otherwise its marks drop.
//!
//! **Outside the frame** a [`Lease`] edits the window: states, nodes,
//! queued-ingest inboxes, and untracked reads (`get`). No writer context
//! holds one, so phase code cannot read a cell untracked. Removing a state
//! drops the inboxes it owns: each is closed and its id freed.
//!
//! **Demand** ([`Phases::pending_class`]): the class of the work waiting,
//! from the pending sources' lane summaries, for the scheduler's latch
//! (not yet wired: every write wakes as Paint).
//!
//! Left to later stages: the equality skip, reconcile and memos,
//! measure and relayout boundaries, records, and publish.

mod cx;
mod edges;
mod state;

use std::any::Any;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use kui_records::FrameDelta;

pub use cx::{BuildCx, Marks, MeasureCx, PaintCx, PlaceCx, PropsCx, Rd, SemanticsCx};
#[cfg(feature = "mutants")]
pub use edges::EdgeMutant;
pub use state::{StateCx, StateId};

use crate::cells::{CellId, Changes, Rows};
use crate::inbox::{Budget, Inbox};
use crate::node::{
    LaneBits, MountSpec, NodeError, NodeFlags, NodeId, NodeKind, NodeTable, Unmounted,
};
use crate::slots::At;
use crate::visits::Visits;
use cx::{Log, Queue};
use edges::{Edges, Fwd, LANES, OVERLAY_PAINT, OVERLAY_PROPS};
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
        /// A memo's inputs (no node runs it; memos come later).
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
#[derive(Debug, Clone, Copy)]
pub struct Config {
    /// Off-thread cells (and inboxes) the window's change set holds at
    /// once: its `Changes` capacity, which a full set's panic names.
    pub cells: usize,
    /// Nodes the table holds before it allocates.
    pub nodes: usize,
    /// Property rows the table holds before it allocates.
    pub rows: usize,
    /// The events one frame's ingest applies, all inboxes together. A
    /// timed budget ([`Budget::until`]) reads the clock every 16 events and
    /// so overruns its deadline by up to 16; snapshot-page inboxes use
    /// [`Budget::events`].
    pub ingest: Budget,
    /// Stop a debug build at a phase write that marks a lane already run
    /// this frame, or at a second Build of a node in one frame. Either
    /// way, the mark is deferred to the next frame.
    pub strict_phase_writes: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            cells: 1024,
            nodes: 4096,
            rows: 4096,
            ingest: Budget::events(4096),
            strict_phase_writes: true,
        }
    }
}

/// The class of the work a window has waiting, lowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum DemandClass {
    /// Nothing, or Semantics alone.
    None,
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

/// What a node does in each lane. Each method's default does nothing.
#[allow(unused_variables)]
pub trait Body: Any + Send + 'static {
    /// Build: read what the node shows, mount and keep its children.
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {}
    /// Measure: its size.
    fn measure(&mut self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) {}
    /// Place: its rect.
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {}
    /// Paint: its records.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {}
    /// Props: its property rows.
    fn props(&mut self, rd: &Rd<'_, lane::Props>, cx: &mut PropsCx<'_>) {}
    /// Semantics: its accessibility node.
    fn semantics(&mut self, rd: &Rd<'_, lane::Semantics>, cx: &mut SemanticsCx) {}
}

/// A body that does nothing.
impl Body for () {}

/// What a frame did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Frame {
    /// Paint or Props ran, or the frame was FULL: it shows something new.
    pub shown: bool,
    /// Lane marks deferred to the next frame: writes into lanes already
    /// run, and second Builds of nodes that built this frame.
    pub deferred: usize,
}

/// The lanes' work lists: a lane's bit is set on a node exactly while the
/// node is in its list.
#[derive(Debug, Default)]
struct Work {
    build: BinaryHeap<Reverse<(u16, NodeId)>>,
    measure: BinaryHeap<(u16, NodeId)>,
    place: BinaryHeap<Reverse<(u16, NodeId)>>,
    flat: [Vec<NodeId>; 3],
}

impl Work {
    fn push(&mut self, lane: u8, depth: u16, node: NodeId) {
        match lane {
            BUILD => self.build.push(Reverse((depth, node))),
            MEASURE => self.measure.push((depth, node)),
            PLACE => self.place.push(Reverse((depth, node))),
            _ => self.flat[(lane - PAINT) as usize].push(node),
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
}

/// The Builds a node may run in one frame (F-153). F-132's one bounded
/// re-entry for layout-dependent builds would make it 2.
const BUILDS_PER_FRAME: u8 = 1;

/// When a node last built: the frame's number (0: never) and its entry in
/// that frame, from 1.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Built {
    frame: u32,
    entry: u8,
}

/// The node table, each node's body, rect and Build stamp, and the work
/// lists.
pub(crate) struct Tree {
    table: NodeTable,
    bodies: Vec<Option<Box<dyn Body>>>,
    rects: Vec<[f32; 4]>,
    built: Vec<Built>,
    work: Work,
}

/// Set `lane`'s bit on `node` and list it, unless it is set.
fn dirty(table: &mut NodeTable, work: &mut Work, node: NodeId, lane: u8) {
    let Some(depth) = table.node(node).map(|node| node.depth()) else {
        return;
    };
    let bit = LaneBits::from_bits(1 << lane);
    let lanes = table.lanes_mut(node).expect("a mounted node");
    if !lanes.contains(bit) {
        lanes.insert(bit);
        work.push(lane, depth, node);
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
        let node = self.table.mount(parent, at, spec)?;
        let index = node.index() as usize;
        if self.bodies.len() <= index {
            self.bodies.resize_with(index + 1, || None);
            self.rects.resize(index + 1, [0.0; 4]);
            self.built.resize(index + 1, Built::default());
        }
        self.bodies[index] = Some(body);
        self.rects[index] = [0.0; 4];
        // A new node in a reused slot has not built.
        self.built[index] = Built::default();
        self.dirty_all(node, LaneBits::from_bits(0b1_1111));
        Ok(node)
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
        node: NodeId,
        mut removed: impl FnMut(Unmounted),
    ) -> Result<u32, NodeError> {
        gone.clear();
        let count = self.table.unmount(node, |node| {
            gone.push(node.id);
            removed(node);
        })?;
        for &node in gone.iter() {
            edges.unmount(&self.table, node, visits);
            self.bodies[node.index() as usize] = None;
        }
        Ok(count)
    }

    fn body_mut<B: Body>(&mut self, node: NodeId) -> Option<&mut B> {
        if !self.table.contains(node) {
            return None;
        }
        let body: &mut dyn Any = self.bodies[node.index() as usize].as_deref_mut()?;
        body.downcast_mut()
    }

    fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        if !self.table.contains(node) {
            return None;
        }
        let body: &dyn Any = self.bodies[node.index() as usize].as_deref()?;
        body.downcast_ref()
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

struct Owned<E, S> {
    inbox: Inbox<E>,
    state: StateId<S>,
    apply: fn(&mut S, &mut Marks, &mut E),
}

impl<E: Send + 'static, S: Send + 'static> Ingest for Owned<E, S> {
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

    /// Give `inbox` a slot, an empty one first.
    fn insert(&mut self, inbox: Box<dyn Ingest>) {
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
    inboxes: Inboxes,
    queue: Queue,
    marks: Marks,
    log: Log,
    /// Build's copy of a reader's previous reads (its writer may change
    /// other nodes' edges).
    prev: Vec<Fwd>,
    gone: Vec<NodeId>,
    changed: Vec<CellId>,
    deferred: Vec<(NodeId, u8)>,
    /// The propagation's number, for the edges' walk-once stamps (0:
    /// never walked).
    pass: u32,
    /// The frame's number, for the Build stamps (0: never built).
    number: u32,
    visits: Visits,
    root: NodeId,
    semantics: bool,
}

impl Phases {
    /// A window with `config`, whose off-thread writes call `wake`, and one
    /// root node showing `root`. The first frame runs it in Build to Props.
    ///
    /// # Panics
    ///
    /// If `config.cells` is 0 or past `u32::MAX`.
    pub fn new(config: Config, wake: impl Fn() + Send + Sync + 'static, root: impl Body) -> Self {
        let changes = Changes::sized_by(config.cells, "Config::cells", wake);
        // The set rounds its capacity up: cell ids run to it, and the
        // locals' ids start past it.
        let capacity = changes.capacity();
        let cells = u32::try_from(capacity).expect("Config::cells fits a u32");
        let mut tree = Tree {
            table: NodeTable::with_capacity(config.nodes, config.rows),
            bodies: Vec::with_capacity(config.nodes),
            rects: Vec::with_capacity(config.nodes),
            built: Vec::with_capacity(config.nodes),
            work: Work::default(),
        };
        let root = tree
            .mount(
                None,
                At::End,
                MountSpec::new(NodeKind::new(0)),
                Box::new(root),
            )
            .expect("an empty table mounts a root");
        Self {
            rows: Rows::new(&changes),
            tree,
            edges: Edges::new(config.nodes, capacity),
            states: States::new(cells),
            inboxes: Inboxes {
                by_id: vec![u32::MAX; capacity],
                ..Inboxes::default()
            },
            queue: Queue::default(),
            marks: Marks::new(),
            log: Log::new(),
            prev: Vec::new(),
            gone: Vec::new(),
            changed: Vec::with_capacity(capacity),
            deferred: Vec::new(),
            pass: 0,
            number: 0,
            visits: Visits::ZERO,
            root,
            semantics: false,
            config,
        }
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

    /// Run Semantics each frame (assistive technology is on).
    pub const fn set_semantics(&mut self, on: bool) {
        self.semantics = on;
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

    /// Whether work waits that no wake will ask for: deferred lanes, a
    /// lease's marks or lane bits.
    pub fn wants_frame(&self) -> bool {
        !self.deferred.is_empty()
            || !self.marks.srcs().is_empty()
            || (0..LANES as u8).any(|lane| !self.tree.work.is_empty(lane))
    }

    /// The class of the work waiting: the pending sources' summaries, the
    /// marks, the deferred lanes and the work lists. Loads the changed
    /// bits without taking them; `None` at once when nothing waits.
    pub fn pending_class(&self) -> DemandClass {
        let mut bits = 0;
        for lane in 0..LANES as u8 {
            if !self.tree.work.is_empty(lane) {
                bits |= 1 << lane;
            }
        }
        for &(_, lane) in &self.deferred {
            bits |= 1 << lane;
        }
        for &src in self.marks.srcs() {
            bits |= self.edges.summary(src);
        }
        self.changes().peek(|id| {
            bits |= match self.inboxes.of(id) {
                Some(inbox) => self.inboxes.class[inbox].unwrap_or(0b111),
                None => self.edges.summary(id.index() as u32),
            };
        });
        DemandClass::of(bits)
    }

    /// One frame. See the module doc. `full`: every node paints and
    /// writes its props (a FULL delta).
    pub fn frame(&mut self, full: bool, delta: &mut FrameDelta) -> Frame {
        self.number = self.number.wrapping_add(1);
        if self.number == 0 {
            // Wrapped: no stamp may name a frame to come.
            self.tree.built.fill(Built::default());
            self.number = 1;
        }
        let Tree { table, work, .. } = &mut self.tree;
        for (node, lane) in self.deferred.drain(..) {
            dirty(table, work, node, lane);
        }
        self.take();
        self.propagate(None);
        if full {
            for index in 0..self.tree.table.slots() {
                if let Some(node) = self.tree.table.id_at(index) {
                    self.tree
                        .dirty_all(node, LaneBits::from_bits(1 << PAINT | 1 << PROPS));
                }
            }
        }
        let mut shown = full;
        for lane in BUILD..=PROPS {
            if lane == PAINT {
                // Paint is the first reader of draw-order labels; every
                // mount and move of the frame (a lease's, each Build's) is
                // labelled by now.
                self.tree.table.label_pending(|_, _, _| {});
            }
            let ran = self.pass(lane, full, delta);
            shown |= lane >= PAINT && ran;
            self.boundary(lane);
        }
        if self.semantics {
            self.pass(SEMANTICS, full, delta);
            self.boundary(SEMANTICS);
        } else {
            while let Some(node) = self.tree.work.pop(SEMANTICS) {
                if let Some(lanes) = self.tree.table.lanes_mut(node) {
                    lanes.remove(LaneBits::from_bits(1 << SEMANTICS));
                }
            }
        }
        Frame {
            shown,
            deferred: self.deferred.len(),
        }
    }

    /// The drain and the ingest.
    fn take(&mut self) {
        let Self {
            rows,
            changed,
            visits,
            inboxes,
            marks,
            states,
            edges,
            config,
            ..
        } = self;
        changed.clear();
        rows.take(|id| {
            visits.ingest();
            changed.push(id);
        });
        for &id in changed.iter() {
            match inboxes.of(id) {
                Some(inbox) => inboxes.due.push(inbox as u32),
                None => marks.push(id.index() as u32),
            }
        }
        inboxes.order_due();
        let mut budget = config.ingest;
        for &inbox in &inboxes.due {
            let Some(owned) = inboxes.owned[inbox as usize].as_mut() else {
                continue;
            };
            let from = marks.begin();
            let applied = owned.drain(budget, states, marks);
            budget = budget.after(applied);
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
    }

    /// Mark the readers of every marked source. During lane `current`'s
    /// boundary, a reader in a lane already run is deferred.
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
            visits,
            deferred,
            config,
            pass,
            ..
        } = self;
        let Tree { table, work, .. } = tree;
        for &src in marks.srcs() {
            edges.walk(table, src, *pass, visits, |table, node, lane| match current {
                Some(current) if lane <= current => {
                    assert!(
                        !(cfg!(debug_assertions) && config.strict_phase_writes),
                        "a {} write marked {} of {node:?}, whose pass is over this frame; it runs \
                         next frame (Config::strict_phase_writes)",
                        lane::NAMES[current as usize],
                        lane::NAMES[lane as usize],
                    );
                    deferred.push((node, lane));
                }
                _ => dirty(table, work, node, lane),
            });
        }
        marks.clear();
    }

    /// Apply lane `lane`'s queued writes and propagate them.
    fn boundary(&mut self, lane: u8) {
        if !self.queue.is_empty() {
            self.queue.apply(&mut self.states, &mut self.marks);
        }
        self.propagate(Some(lane));
    }

    /// Run every node listed in `lane`; returns whether any ran.
    fn pass(&mut self, lane: u8, full: bool, delta: &mut FrameDelta) -> bool {
        let bit = LaneBits::from_bits(1 << lane);
        let mut ran = false;
        while let Some(node) = self.tree.work.pop(lane) {
            let Some(lanes) = self.tree.table.lanes_mut(node) else {
                continue;
            };
            lanes.remove(bit);
            let index = node.index() as usize;
            if lane == BUILD && !self.enter_build(node) {
                continue;
            }
            let Some(mut body) = self.tree.bodies[index].take() else {
                continue;
            };
            self.visits.node(lane);
            ran = true;
            self.log.reset();
            self.run(lane, node, &mut *body, full, delta);
            if self.tree.table.contains(node) {
                self.commit(node, lane);
                self.tree.bodies[index] = Some(body);
            }
        }
        ran
    }

    /// Stamp `node`'s Build in this frame; false, and the mark deferred to
    /// the next frame, when it has run its Builds this frame already
    /// (F-153).
    fn enter_build(&mut self, node: NodeId) -> bool {
        let built = &mut self.tree.built[node.index() as usize];
        let entry = if built.frame == self.number {
            built.entry
        } else {
            0
        };
        if entry < BUILDS_PER_FRAME {
            *built = Built {
                frame: self.number,
                entry: entry + 1,
            };
            return true;
        }
        assert!(
            !(cfg!(debug_assertions) && self.config.strict_phase_writes),
            "Build of {node:?} was marked again after it built this frame; it builds next frame \
             (Config::strict_phase_writes)"
        );
        self.deferred.push((node, BUILD));
        false
    }

    /// One reader call.
    fn run(
        &mut self,
        lane: u8,
        node: NodeId,
        body: &mut dyn Body,
        full: bool,
        delta: &mut FrameDelta,
    ) {
        let Self {
            rows,
            states,
            edges,
            log,
            prev,
            tree,
            queue,
            visits,
            gone,
            ..
        } = self;
        let index = node.index() as usize;
        if lane == BUILD {
            prev.clear();
            prev.extend_from_slice(edges.fwd(node, lane));
            let rd = Rd::new(rows, states, prev, log, node);
            body.build(
                &rd,
                &mut BuildCx {
                    node,
                    tree,
                    edges,
                    queue,
                    visits,
                    gone,
                },
            );
            return;
        }
        let prev = edges.fwd(node, lane);
        let rect = &mut tree.rects[index];
        match lane {
            MEASURE => body.measure(
                &Rd::new(rows, states, prev, log, node),
                &mut MeasureCx { node, queue, rect },
            ),
            PLACE => body.place(
                &Rd::new(rows, states, prev, log, node),
                &mut PlaceCx { node, queue, rect },
            ),
            PAINT => body.paint(
                &Rd::new(rows, states, prev, log, node),
                &mut PaintCx {
                    node,
                    queue,
                    delta,
                    full,
                    rect: *rect,
                },
            ),
            PROPS => body.props(
                &Rd::new(rows, states, prev, log, node),
                &mut PropsCx { node, delta, full },
            ),
            _ => body.semantics(
                &Rd::new(rows, states, prev, log, node),
                &mut SemanticsCx { node },
            ),
        }
    }

    /// Commit a call's reads: nothing when they matched the last call's.
    fn commit(&mut self, node: NodeId, lane: u8) {
        let keep = self.log.cursor.get();
        if !self.log.diverged.get() && keep as usize == self.edges.fwd(node, lane).len() {
            return;
        }
        let tail = self.log.tail.borrow();
        self.edges
            .commit(&self.tree.table, node, lane, keep, &tail, &mut self.visits);
    }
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
    pub fn changes(&self) -> &Changes {
        self.phases.changes()
    }

    /// The root node.
    pub const fn root(&self) -> NodeId {
        self.phases.root
    }

    /// The node table.
    pub const fn nodes(&self) -> &NodeTable {
        &self.phases.tree.table
    }

    /// A new state, made by `make`, whose locals get the window's source
    /// ids.
    pub fn insert_state<S: Send + 'static>(
        &mut self,
        make: impl FnOnce(&mut StateCx<'_>) -> S,
    ) -> StateId<S> {
        self.phases.states.insert(make)
    }

    /// Remove a state and drop it, with the inboxes it owns; its locals'
    /// ids are free to reuse. Returns whether it existed. The inboxes go
    /// first (each closed, its id freed), so a state whose drop joins its
    /// feed thread finds that thread's pushes refused, not waiting on a
    /// full inbox. The state is dropped, not handed back, so no local
    /// whose id was freed can move into another state.
    #[must_use = "false: the state was removed already"]
    pub fn remove_state<S: Send + 'static>(&mut self, id: StateId<S>) -> bool {
        let phases = &mut *self.phases;
        if phases.states.get(id).is_none() {
            return false;
        }
        phases.inboxes.remove(id.key());
        phases.states.remove(id)
    }

    /// The state `id`.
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

    /// Mount a node with `body`; it runs Build to Props next frame.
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
        self.phases.tree.mount(parent, at, spec, Box::new(body))
    }

    /// Unmount `node` and its subtree; returns the count removed.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::unmount`].
    pub fn unmount(&mut self, node: NodeId) -> Result<u32, NodeError> {
        let phases = &mut *self.phases;
        phases.tree.unmount(
            &mut phases.edges,
            &mut phases.visits,
            &mut phases.gone,
            node,
            |_| {},
        )
    }

    /// Replace `node`'s flags.
    ///
    /// # Errors
    ///
    /// As [`NodeTable::set_flags`].
    pub fn set_flags(&mut self, node: NodeId, flags: NodeFlags) -> Result<NodeFlags, NodeError> {
        let phases = &mut *self.phases;
        let old = phases.tree.table.set_flags(node, flags)?;
        if old.contains(NodeFlags::OVERLAY) != flags.contains(NodeFlags::OVERLAY) {
            phases.edges.reflag(&phases.tree.table, node);
        }
        Ok(old)
    }

    /// Mark `lanes` of `node` to run next frame.
    pub fn dirty(&mut self, node: NodeId, lanes: LaneBits) {
        self.phases.tree.dirty_all(node, lanes);
    }

    /// `node`'s body, if it is a `B`.
    pub fn body<B: Body>(&self, node: NodeId) -> Option<&B> {
        self.phases.tree.body(node)
    }

    /// `node`'s body, to change outside a frame (mark what it changed with
    /// [`Self::dirty`]).
    pub fn body_mut<B: Body>(&mut self, node: NodeId) -> Option<&mut B> {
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
        self.phases.inboxes.insert(Box::new(Owned {
            inbox,
            state,
            apply,
        }));
    }
}

#[cfg(all(test, not(loom)))]
mod tests;
