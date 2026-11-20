//! The incremental oracle: incremental equals fresh.
//!
//! A seeded run draws ops ([`Op`]) in batches of 1 to 8 and applies each
//! to two sides: the [`Reference`], a spec model of plain vectors, and a
//! live [`Harness`] window. The live window's structure ops (mounts,
//! moves, read lists, phase writes) are queued in a local its root node
//! reads in Build, so each is applied by a phase, through `BuildCx`; its
//! cell ops are off-thread stores, lease writes and inbox events. Each
//! batch is one step. After every step ([`Check`]):
//! - the step built a frame exactly when the batch woke the window, and
//!   presented one exactly when the model ran Paint or Props;
//! - the live table's projection (each node's parent, child order, depth,
//!   kind, flags, reserve and row count; the roots' order) equals the
//!   model's, and the batch's unmounts reported the model's subtrees,
//!   children first, in order;
//! - no id an unmount retired names a node, no live row has the id of a
//!   row freed earlier, every mounted node is reachable from the roots,
//!   row blocks are disjoint, and the reserve totals, live rows and node
//!   count match;
//! - the (node, lane) pairs that ran are the model's: the readers of what
//!   changed, the lanes a read list or phase write changed, a new node's
//!   Build to Props, and the Paint and Props readers of the phase locals
//!   those runs wrote (`Lanes`);
//! - the read edges agree in both directions, and each node's forward
//!   list is its read list with immediate repeats collapsed (`Edges`);
//! - a batch with no read-list change and no unmount wrote no edge and
//!   left the edges' fingerprint as it was (`EdgeWrites`, R6);
//! - every node's last reads saw the model's current values (`Outputs`).
//!
//! Every `fresh_every` steps a fresh window is built from the model, with
//! its values, and its projection and every node's reads must equal the
//! live ones.
//!
//! No planted bug is held to trip `RowsDisjoint`, `Refused`, `Frames` or
//! `Outputs` yet. The table's largest reserve and its retired ids and rows
//! are not compared.
//!
//! **Growing it.** A new op kind is a variant of [`Op`], a draw function
//! and a line in the draw table; the model applies it as a verb
//! ([`Verbs`]), the live side through its root's Build or a lease.
//!
//! **Replaying.** A run is its seed: a failure prints the seed, the step
//! and the batch, and `KUI_ORACLE_SEED` / `KUI_ORACLE_OPS` rerun it
//! ([`Run::from_env`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use kui_core::cells::{Latest, LatestTx, Local};
use kui_core::inbox::{Inbox, InboxTx, Overflow};
use kui_core::node::{
    LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, NodeTable, RecordReserve, ReserveTotals,
};
use kui_core::phase::lane::{self, Lane};
use kui_core::phase::{
    BUILD, Body, BuildCx, MEASURE, Marks, MeasureCx, PAINT, PLACE, PaintCx, Phases, PlaceCx,
    PropsCx, Rd, StateId,
};
use kui_core::slots::At;
use kui_records::{KindId, PropId};

use super::{Env, Harness, Step};

/// A node's name on both sides: dense, in mount order, never reused.
pub type Key = u32;

/// The key an unknown id maps to: a live report naming a node the live
/// side never mounted.
const UNKNOWN: Key = Key::MAX;

/// Retired node ids and freed row ids kept for the stale checks.
const RETIRED: usize = 512;
const FREED_ROWS: usize = 4096;

/// The world's off-thread cells, locals and phase locals.
pub const CELLS: usize = 8;
/// See [`CELLS`].
pub const LOCALS: usize = 8;
/// See [`CELLS`]. A phase local is written by a Build, Measure or Place
/// run and read only in Paint and Props.
pub const PHASE: usize = 4;
/// The most reads a read list names.
pub const READS: usize = 4;
/// The lanes the oracle's nodes run in: Build to Props.
const LANES: usize = 5;

/// A source a node reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Src {
    /// An off-thread `Latest` cell.
    Cell(u8),
    /// A local, written by lease or ingest.
    Local(u8),
    /// A phase local.
    Phase(u8),
}

/// Where a node goes among its siblings, by key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// First.
    Start,
    /// Last.
    End,
    /// Just before this sibling (itself: stays).
    Before(Key),
    /// Just after this sibling (itself: stays).
    After(Key),
}

/// One edit, the same on both sides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    /// Mount `key` under `parent` (a root when `None`) at `at`.
    Mount {
        /// The new node.
        key: Key,
        /// Its parent.
        parent: Option<Key>,
        /// Its place among its siblings.
        at: Place,
        /// What it is mounted with.
        spec: MountSpec,
    },
    /// Unmount `key` and its subtree.
    Unmount {
        /// The subtree's root.
        key: Key,
    },
    /// Move `key` among its siblings.
    Move {
        /// The node.
        key: Key,
        /// Its new place.
        at: Place,
    },
    /// Replace `key`'s flags.
    Flags {
        /// The node.
        key: Key,
        /// Its new flags.
        flags: NodeFlags,
    },
    /// Replace `key`'s record reserve.
    Reserve {
        /// The node.
        key: Key,
        /// Its new reserve.
        reserve: RecordReserve,
    },
    /// Give `key` a new block of `rows` rows.
    Rows {
        /// The node.
        key: Key,
        /// Its new row count.
        rows: u8,
    },
    /// Store `value` in cell `cell`, as a feed thread does (an equal value
    /// is no store).
    Store {
        /// The cell.
        cell: u8,
        /// Its value.
        value: u64,
    },
    /// Set local `local` to `value` through a lease (an equal value marks
    /// nothing).
    Set {
        /// The local.
        local: u8,
        /// Its value.
        value: u64,
    },
    /// Push an event that the next ingest applies: local `local` set to
    /// `value`.
    Push {
        /// The local.
        local: u8,
        /// Its value.
        value: u64,
    },
    /// From now on `key` reads `srcs[..len]` in lane `lane`, which runs.
    Reads {
        /// The node.
        key: Key,
        /// Its lane (Build to Props).
        lane: u8,
        /// The reads, in order.
        srcs: [Src; READS],
        /// How many.
        len: u8,
    },
    /// `key`'s runs in `lane` (Build, Measure or Place) set phase local
    /// `cell` to one more than the sum they read; the cell's earlier
    /// writer, and the cell `key` wrote before, are let go.
    PhaseWrite {
        /// The node.
        key: Key,
        /// Its lane.
        lane: u8,
        /// The phase local.
        cell: u8,
    },
}

impl Op {
    /// The op's kind, for counts.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Mount { .. } => "mount",
            Self::Unmount { .. } => "unmount",
            Self::Move { .. } => "move",
            Self::Flags { .. } => "flags",
            Self::Reserve { .. } => "reserve",
            Self::Rows { .. } => "rows",
            Self::Store { .. } => "store",
            Self::Set { .. } => "set",
            Self::Push { .. } => "push",
            Self::Reads { .. } => "reads",
            Self::PhaseWrite { .. } => "phase write",
        }
    }

    /// Apply the op to the model; an unmount appends the keys it removed
    /// to `removed`, children first.
    pub fn apply(&self, side: &mut impl Verbs, removed: &mut Vec<Key>) {
        match *self {
            Self::Mount {
                key,
                parent,
                at,
                spec,
            } => side.mount(key, parent, at, spec),
            Self::Unmount { key } => side.unmount(key, removed),
            Self::Move { key, at } => side.move_to(key, at),
            Self::Flags { key, flags } => side.set_flags(key, flags),
            Self::Reserve { key, reserve } => side.set_reserve(key, reserve),
            Self::Rows { key, rows } => side.set_rows(key, rows),
            Self::Store { cell, value } => side.store(cell, value),
            Self::Set { local, value } => side.set(local, value),
            Self::Push { local, value } => side.push(local, value),
            Self::Reads {
                key,
                lane,
                srcs,
                len,
            } => side.reads(key, lane, &srcs[..len as usize]),
            Self::PhaseWrite { key, lane, cell } => side.phase_write(key, lane, cell),
        }
    }
}

/// What an op does to the model. A new kind of state is one more verb.
pub trait Verbs {
    /// Mount `key` under `parent` at `at`.
    fn mount(&mut self, key: Key, parent: Option<Key>, at: Place, spec: MountSpec);
    /// Unmount `key`'s subtree, appending its keys to `removed`, children
    /// before their parent.
    fn unmount(&mut self, key: Key, removed: &mut Vec<Key>);
    /// Move `key` among its siblings.
    fn move_to(&mut self, key: Key, at: Place);
    /// Replace `key`'s flags.
    fn set_flags(&mut self, key: Key, flags: NodeFlags);
    /// Replace `key`'s reserve.
    fn set_reserve(&mut self, key: Key, reserve: RecordReserve);
    /// Give `key` a new block of `rows` rows.
    fn set_rows(&mut self, key: Key, rows: u8);
    /// Store `value` in cell `cell`.
    fn store(&mut self, cell: u8, value: u64);
    /// Set local `local` to `value`.
    fn set(&mut self, local: u8, value: u64);
    /// Queue an event setting local `local` to `value`.
    fn push(&mut self, local: u8, value: u64);
    /// `key` reads `srcs` in `lane` from now on.
    fn reads(&mut self, key: Key, lane: u8, srcs: &[Src]);
    /// `key` writes phase local `cell` in `lane`.
    fn phase_write(&mut self, key: Key, lane: u8, cell: u8);
}

/// One node as both sides are compared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Projected {
    /// Its parent.
    pub parent: Option<Key>,
    /// Its children, in order.
    pub children: Vec<Key>,
    /// Its depth.
    pub depth: u16,
    /// Its kind.
    pub kind: NodeKind,
    /// Its flags.
    pub flags: NodeFlags,
    /// Its reserve.
    pub reserve: RecordReserve,
    /// Its row count.
    pub rows: usize,
}

/// A side's whole tree as compared: the roots in order and every node.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Projection {
    /// The roots, in order.
    pub roots: Vec<Key>,
    /// Every node, by key.
    pub nodes: BTreeMap<Key, Projected>,
}

impl Projection {
    /// The first difference from `other`, if any.
    fn first_difference(&self, other: &Self) -> Option<String> {
        if self.roots != other.roots {
            return Some(format!("roots {:?} against {:?}", self.roots, other.roots));
        }
        let keys: BTreeSet<Key> = self
            .nodes
            .keys()
            .chain(other.nodes.keys())
            .copied()
            .collect();
        keys.into_iter().find_map(|key| {
            let (mine, theirs) = (self.nodes.get(&key), other.nodes.get(&key));
            (mine != theirs).then(|| format!("node {key}: {mine:?} against {theirs:?}"))
        })
    }
}

/// The world's values: every cell, local and phase local.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Values {
    /// The cells'.
    pub cells: [u64; CELLS],
    /// The locals'.
    pub locals: [u64; LOCALS],
    /// The phase locals'.
    pub phase: [u64; PHASE],
}

impl Values {
    fn get(&self, src: Src) -> u64 {
        match src {
            Src::Cell(k) => self.cells[k as usize],
            Src::Local(k) => self.locals[k as usize],
            Src::Phase(k) => self.phase[k as usize],
        }
    }

    fn get_mut(&mut self, src: Src) -> &mut u64 {
        match src {
            Src::Cell(k) => &mut self.cells[k as usize],
            Src::Local(k) => &mut self.locals[k as usize],
            Src::Phase(k) => &mut self.phase[k as usize],
        }
    }
}

/// A node of the spec model.
#[derive(Debug, Clone)]
struct Node {
    parent: Option<Key>,
    children: Vec<Key>,
    depth: u16,
    spec: MountSpec,
    /// Its read list in each lane.
    reads: [Vec<Src>; LANES],
    /// The lane and phase local it writes.
    write: Option<(u8, u8)>,
}

/// The spec model, in plain vectors.
///
/// Each node's parent, children, spec, read lists and phase write, the
/// world's values, and the work the next frame does. Its tree follows
/// kui-core's `tests/node_table_churn.rs`.
#[derive(Debug, Clone, Default)]
pub struct Reference {
    nodes: Vec<Option<Node>>,
    roots: Vec<Key>,
    /// Live keys, in no order.
    live: Vec<Key>,
    values: Values,
    /// Each phase local's writer.
    writers: [Option<Key>; PHASE],
    /// (key, lane) pairs the next frame runs, besides the readers of
    /// `marked`.
    due: BTreeSet<(Key, u8)>,
    /// Sources changed since the last frame.
    marked: BTreeSet<Src>,
    /// Events the next ingest applies.
    events: Vec<(u8, u64)>,
}

impl Reference {
    /// The key the next mount takes.
    pub fn next_key(&self) -> Key {
        Key::try_from(self.nodes.len()).expect("fewer than 2^32 mounts")
    }

    /// How many nodes are mounted.
    pub fn len(&self) -> usize {
        self.live.len()
    }

    /// Whether no node is mounted.
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// The world's values.
    pub const fn values(&self) -> &Values {
        &self.values
    }

    /// `key`'s read list in `lane`.
    fn reads_of(&self, key: Key, lane: u8) -> &[Src] {
        &self.node(key).reads[lane as usize]
    }

    /// `key`'s read list in `lane`, if the model has `key`.
    fn reads_at(&self, key: Key, lane: u8) -> Option<&[Src]> {
        Some(&self.nodes.get(key as usize)?.as_ref()?.reads[lane as usize])
    }

    /// Whether `op`, applied now, wakes the window: every op does but a
    /// store of the value the cell holds.
    fn wakes(&self, op: &Op) -> bool {
        match *op {
            Op::Store { cell, value } => self.values.cells[cell as usize] != value,
            _ => true,
        }
    }

    /// Whether `op`, applied now, leaves every edge as it is: it unmounts
    /// nothing and changes no read list.
    fn keeps_edges(&self, op: &Op) -> bool {
        match *op {
            Op::Unmount { .. } => false,
            Op::Reads {
                key,
                lane,
                srcs,
                len,
            } => self.reads_of(key, lane) == &srcs[..len as usize],
            _ => true,
        }
    }

    fn node(&self, key: Key) -> &Node {
        self.nodes[key as usize]
            .as_ref()
            .expect("an op names a mounted key")
    }

    fn node_mut(&mut self, key: Key) -> &mut Node {
        self.nodes[key as usize]
            .as_mut()
            .expect("an op names a mounted key")
    }

    fn siblings(&self, parent: Option<Key>) -> &[Key] {
        parent.map_or(&self.roots, |parent| &self.node(parent).children)
    }

    fn siblings_mut(&mut self, parent: Option<Key>) -> &mut Vec<Key> {
        match parent {
            None => &mut self.roots,
            Some(parent) => &mut self.node_mut(parent).children,
        }
    }

    /// `at`'s index among `siblings`.
    fn index(siblings: &[Key], at: Place) -> usize {
        let of = |anchor| {
            siblings
                .iter()
                .position(|&key| key == anchor)
                .expect("an anchor is a sibling")
        };
        match at {
            Place::Start => 0,
            Place::End => siblings.len(),
            Place::Before(anchor) => of(anchor),
            Place::After(anchor) => of(anchor) + 1,
        }
    }

    /// The model's projection.
    pub fn project(&self) -> Projection {
        let nodes = self
            .live
            .iter()
            .map(|&key| {
                let node = self.node(key);
                let projected = Projected {
                    parent: node.parent,
                    children: node.children.clone(),
                    depth: node.depth,
                    kind: node.spec.kind,
                    flags: node.spec.flags,
                    reserve: node.spec.reserve,
                    rows: usize::from(node.spec.rows),
                };
                (key, projected)
            })
            .collect();
        Projection {
            roots: self.roots.clone(),
            nodes,
        }
    }

    /// What each live node's last run in each lane saw: its read list's
    /// current values.
    fn outputs(&self) -> BTreeMap<(Key, u8), Vec<u64>> {
        let mut outputs = BTreeMap::new();
        for &key in &self.live {
            for (lane, reads) in self.node(key).reads.iter().enumerate() {
                let seen = reads.iter().map(|&src| self.values.get(src)).collect();
                outputs.insert((key, lane as u8), seen);
            }
        }
        outputs
    }

    /// The live nodes that read `src`, and their lanes.
    fn readers(&self, src: Src) -> Vec<(Key, u8)> {
        let mut readers = Vec::new();
        for &key in &self.live {
            for (lane, reads) in self.node(key).reads.iter().enumerate() {
                if reads.contains(&src) {
                    readers.push((key, lane as u8));
                }
            }
        }
        readers
    }

    /// The next frame: the ingest's events, then each lane in order, each
    /// run's phase write applied at its lane's boundary. Returns the
    /// (key, lane) pairs that ran.
    fn frame(&mut self) -> BTreeSet<(Key, u8)> {
        for (local, value) in std::mem::take(&mut self.events) {
            self.set(local, value);
        }
        let mut due = std::mem::take(&mut self.due);
        for src in std::mem::take(&mut self.marked) {
            due.extend(self.readers(src));
        }
        let mut ran = BTreeSet::new();
        for lane in 0..LANES as u8 {
            let mut writes = Vec::new();
            for &(key, _) in due.iter().filter(|(_, l)| *l == lane) {
                ran.insert((key, lane));
                let node = self.node(key);
                if let Some((_, cell)) = node.write.filter(|w| w.0 == lane) {
                    let sum = node.reads[lane as usize]
                        .iter()
                        .fold(0_u64, |sum, &src| sum.wrapping_add(self.values.get(src)));
                    writes.push((cell, sum.wrapping_add(1)));
                }
            }
            for (cell, value) in writes {
                let old = self.values.get_mut(Src::Phase(cell));
                if *old != value {
                    *old = value;
                    due.extend(self.readers(Src::Phase(cell)));
                }
            }
        }
        ran
    }

    /// The live nodes' reserves, summed.
    fn totals(&self) -> ReserveTotals {
        let mut totals = ReserveTotals::default();
        for &key in &self.live {
            let reserve = self.node(key).spec.reserve;
            totals.record_bytes += u64::from(reserve.record_bytes());
            totals.runs += u64::from(reserve.runs());
            totals.glyphs += u64::from(reserve.glyphs());
        }
        totals
    }

    /// The live nodes' rows, summed.
    fn rows(&self) -> u32 {
        self.live
            .iter()
            .map(|&key| u32::from(self.node(key).spec.rows))
            .sum()
    }

    /// Ops that build this tree from nothing: each root, then each node's
    /// children in order, depth first, each placed last; then each node's
    /// read lists and phase write.
    pub fn rebuild(&self) -> Vec<Op> {
        let mut ops = Vec::with_capacity(self.live.len());
        let mut stack: Vec<Key> = self.roots.iter().rev().copied().collect();
        let mut then = Vec::new();
        while let Some(key) = stack.pop() {
            let node = self.node(key);
            ops.push(Op::Mount {
                key,
                parent: node.parent,
                at: Place::End,
                spec: node.spec,
            });
            for (lane, reads) in node.reads.iter().enumerate() {
                if !reads.is_empty() {
                    let mut srcs = [Src::Cell(0); READS];
                    srcs[..reads.len()].copy_from_slice(reads);
                    then.push(Op::Reads {
                        key,
                        lane: lane as u8,
                        srcs,
                        len: reads.len() as u8,
                    });
                }
            }
            if let Some((lane, cell)) = node.write {
                then.push(Op::PhaseWrite { key, lane, cell });
            }
            stack.extend(node.children.iter().rev());
        }
        ops.extend(then);
        ops
    }
}

impl Verbs for Reference {
    fn mount(&mut self, key: Key, parent: Option<Key>, at: Place, spec: MountSpec) {
        let depth = parent.map_or(0, |parent| self.node(parent).depth + 1);
        let siblings = self.siblings_mut(parent);
        let index = Self::index(siblings, at);
        siblings.insert(index, key);
        let slot = key as usize;
        if self.nodes.len() <= slot {
            self.nodes.resize(slot + 1, None);
        }
        self.nodes[slot] = Some(Node {
            parent,
            children: Vec::new(),
            depth,
            spec,
            reads: Default::default(),
            write: None,
        });
        self.live.push(key);
        self.due.extend((0..LANES as u8).map(|lane| (key, lane)));
    }

    fn unmount(&mut self, key: Key, removed: &mut Vec<Key>) {
        let parent = self.node(key).parent;
        self.siblings_mut(parent).retain(|&sibling| sibling != key);
        // Post-order: each node after its children, children in order.
        let start = removed.len();
        let mut stack = vec![(key, false)];
        while let Some((at, expanded)) = stack.pop() {
            if expanded {
                removed.push(at);
                continue;
            }
            stack.push((at, true));
            stack.extend(
                self.node(at)
                    .children
                    .iter()
                    .rev()
                    .map(|&child| (child, false)),
            );
        }
        for &gone in &removed[start..] {
            self.nodes[gone as usize] = None;
            self.due.retain(|&(key, _)| key != gone);
            for writer in &mut self.writers {
                if *writer == Some(gone) {
                    *writer = None;
                }
            }
        }
        let nodes = &self.nodes;
        self.live.retain(|&key| nodes[key as usize].is_some());
    }

    fn move_to(&mut self, key: Key, at: Place) {
        if matches!(at, Place::Before(anchor) | Place::After(anchor) if anchor == key) {
            return;
        }
        let parent = self.node(key).parent;
        let siblings = self.siblings_mut(parent);
        siblings.retain(|&sibling| sibling != key);
        let index = Self::index(siblings, at);
        siblings.insert(index, key);
    }

    fn set_flags(&mut self, key: Key, flags: NodeFlags) {
        self.node_mut(key).spec.flags = flags;
    }

    fn set_reserve(&mut self, key: Key, reserve: RecordReserve) {
        self.node_mut(key).spec.reserve = reserve;
    }

    fn set_rows(&mut self, key: Key, rows: u8) {
        self.node_mut(key).spec.rows = rows;
    }

    fn store(&mut self, cell: u8, value: u64) {
        if std::mem::replace(&mut self.values.cells[cell as usize], value) != value {
            self.marked.insert(Src::Cell(cell));
        }
    }

    fn set(&mut self, local: u8, value: u64) {
        if std::mem::replace(&mut self.values.locals[local as usize], value) != value {
            self.marked.insert(Src::Local(local));
        }
    }

    fn push(&mut self, local: u8, value: u64) {
        self.events.push((local, value));
    }

    fn reads(&mut self, key: Key, lane: u8, srcs: &[Src]) {
        self.node_mut(key).reads[lane as usize] = srcs.to_vec();
        self.due.insert((key, lane));
    }

    fn phase_write(&mut self, key: Key, lane: u8, cell: u8) {
        if let Some(old) = self.writers[cell as usize].replace(key)
            && old != key
        {
            self.node_mut(old).write = None;
        }
        if let Some((_, was)) = self.node_mut(key).write.replace((lane, cell))
            && was != cell
        {
            self.writers[was as usize] = None;
        }
        self.due.insert((key, lane));
    }
}

/// The live window's world: its cells, locals and phase locals, and the
/// structure ops its root applies.
struct World {
    cells: Vec<Latest<u64>>,
    locals: [Local<u64>; LOCALS],
    phase: [Local<u64>; PHASE],
    /// The step's number and its structure ops.
    ops: Local<(u64, Vec<Op>)>,
}

impl World {
    fn read<L: Lane>(&self, rd: &Rd<'_, L>, src: Src) -> u64 {
        match src {
            Src::Cell(k) => rd.latest(&self.cells[k as usize]),
            Src::Local(k) => *rd.local(&self.locals[k as usize]),
            Src::Phase(k) => *rd.local(&self.phase[k as usize]),
        }
    }
}

/// An inbox event: local `.0` set to `.1`.
fn apply_event(world: &mut World, marks: &mut Marks, event: &mut (u8, u64)) {
    world.locals[event.0 as usize].set(marks, event.1);
}

/// A phase write: phase local `cell` set to `value`.
fn phase_write(cell: u8, value: u64) -> impl FnOnce(&mut World, &mut Marks) + Send + 'static {
    move |world, marks| {
        world.phase[cell as usize].set(marks, value);
    }
}

/// A model node's live body: it reads its read list in each lane, keeps
/// what it saw, and writes its phase local.
struct Leaf {
    world: StateId<World>,
    reads: [Vec<Src>; LANES],
    write: Option<(u8, u8)>,
    /// The lanes run since the last check, as bits.
    ran: u8,
    seen: [Vec<u64>; LANES],
    /// The alternating control: every other run reads its list rotated
    /// (and keeps what it saw in list order).
    alternate: bool,
    turn: bool,
}

impl Leaf {
    const fn new(world: StateId<World>, alternate: bool) -> Self {
        Self {
            world,
            reads: [const { Vec::new() }; LANES],
            write: None,
            ran: 0,
            seen: [const { Vec::new() }; LANES],
            alternate,
            turn: false,
        }
    }

    /// One run in `L`: returns the sum it read.
    fn run<L: Lane>(&mut self, rd: &Rd<'_, L>) -> u64 {
        let lane = L::BIT as usize;
        self.ran |= 1 << lane;
        let world = rd.state(self.world);
        let reads = &self.reads[lane];
        let len = reads.len();
        let shift = usize::from(self.alternate && self.turn && len > 1);
        self.turn = !self.turn;
        let seen = &mut self.seen[lane];
        seen.clear();
        seen.resize(len, 0);
        for at in 0..len {
            let at = (at + shift) % len;
            seen[at] = world.read(rd, reads[at]);
        }
        seen.iter().fold(0, |sum, &value| sum.wrapping_add(value))
    }

    /// The phase local this lane writes, if any.
    fn writes(&self, lane: u8) -> Option<u8> {
        self.write.filter(|w| w.0 == lane).map(|w| w.1)
    }
}

impl Body for Leaf {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let sum = self.run(rd);
        if let Some(cell) = self.writes(BUILD) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
    }

    fn measure(&mut self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) {
        let sum = self.run(rd);
        if let Some(cell) = self.writes(MEASURE) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
    }

    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let sum = self.run(rd);
        if let Some(cell) = self.writes(PLACE) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
    }

    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, _cx: &mut PaintCx<'_>) {
        self.run(rd);
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.run(rd);
    }
}

/// What the root's Builds did since the last check.
#[derive(Default)]
struct Report {
    /// Keys the unmounts removed, children first, in op order.
    removed: Vec<Key>,
    /// Ids they retired.
    retired: Vec<NodeId>,
    /// Row ids unmounts and row changes freed.
    freed_rows: Vec<PropId>,
    /// Ops the table refused.
    refused: Vec<String>,
}

/// The live window's root body: it reads the world's ops in Build and
/// applies each through `BuildCx`, keeping the keys' ids.
#[derive(Default)]
struct Root {
    world: Option<StateId<World>>,
    /// The last step whose ops it applied.
    applied: u64,
    ids: Vec<Option<NodeId>>,
    keys: HashMap<NodeId, Key>,
    writers: [Option<Key>; PHASE],
    report: Report,
    /// New leaves alternate ([`plant_alternating`]).
    alternate: bool,
}

impl Root {
    /// `key`'s id, or a refusal noted.
    fn id(&mut self, key: Key, verb: &str) -> Option<NodeId> {
        let id = self.ids.get(key as usize).copied().flatten();
        if id.is_none() {
            self.report
                .refused
                .push(format!("{verb} {key}: the live side has no id for it"));
        }
        id
    }

    fn at(&mut self, at: Place, verb: &str) -> Option<At> {
        Some(match at {
            Place::Start => At::Start,
            Place::End => At::End,
            Place::Before(anchor) => At::Before(self.id(anchor, verb)?),
            Place::After(anchor) => At::After(self.id(anchor, verb)?),
        })
    }

    fn leaf<'c>(&mut self, cx: &'c mut BuildCx<'_>, key: Key, verb: &str) -> Option<&'c mut Leaf> {
        let id = self.id(key, verb)?;
        let leaf = cx.body_mut::<Leaf>(id);
        if leaf.is_none() {
            self.report
                .refused
                .push(format!("{verb} {key}: {id:?} has no leaf"));
        }
        leaf
    }

    fn apply(&mut self, op: Op, world: StateId<World>, cx: &mut BuildCx<'_>) {
        let verb = op.name();
        match op {
            Op::Mount {
                key,
                parent,
                at,
                spec,
            } => {
                let parent = match parent {
                    None => None,
                    Some(parent) => match self.id(parent, verb) {
                        Some(id) => Some(id),
                        None => return,
                    },
                };
                let Some(at) = self.at(at, verb) else {
                    return;
                };
                match cx.mount(parent, at, spec, Leaf::new(world, self.alternate)) {
                    Ok(id) => {
                        let slot = key as usize;
                        if self.ids.len() <= slot {
                            self.ids.resize(slot + 1, None);
                        }
                        self.ids[slot] = Some(id);
                        self.keys.insert(id, key);
                    }
                    Err(error) => self.report.refused.push(format!("mount {key}: {error}")),
                }
            }
            Op::Unmount { key } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                let mut gone = Vec::new();
                if let Err(error) = cx.unmount(id, |node| gone.push(node)) {
                    self.report.refused.push(format!("unmount {key}: {error}"));
                    return;
                }
                for node in gone {
                    let key = self.keys.remove(&node.id).unwrap_or(UNKNOWN);
                    if let Some(slot) = self.ids.get_mut(key as usize) {
                        *slot = None;
                    }
                    for writer in &mut self.writers {
                        if *writer == Some(key) {
                            *writer = None;
                        }
                    }
                    self.report.removed.push(key);
                    self.report.retired.push(node.id);
                    self.report.freed_rows.extend(node.rows.iter());
                }
            }
            Op::Move { key, at } => {
                let (Some(id), Some(at)) = (self.id(key, verb), self.at(at, verb)) else {
                    return;
                };
                if let Err(error) = cx.move_to(id, at) {
                    self.report.refused.push(format!("move {key}: {error}"));
                }
            }
            Op::Flags { key, flags } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_flags(id, flags) {
                    self.report.refused.push(format!("flags {key}: {error}"));
                }
            }
            Op::Reserve { key, reserve } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_reserve(id, reserve) {
                    self.report.refused.push(format!("reserve {key}: {error}"));
                }
            }
            Op::Rows { key, rows } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                match cx.set_rows(id, rows) {
                    Ok(freed) => self.report.freed_rows.extend(freed.iter()),
                    Err(error) => self.report.refused.push(format!("rows {key}: {error}")),
                }
            }
            Op::Reads {
                key,
                lane,
                srcs,
                len,
            } => self.reads(cx, key, lane, &srcs[..len as usize]),
            Op::PhaseWrite { key, lane, cell } => self.phase_write(cx, key, lane, cell),
            Op::Store { .. } | Op::Set { .. } | Op::Push { .. } => {
                self.report
                    .refused
                    .push(format!("{op:?}: not a structure op"));
            }
        }
    }

    fn reads(&mut self, cx: &mut BuildCx<'_>, key: Key, lane: u8, srcs: &[Src]) {
        let Some(leaf) = self.leaf(cx, key, "reads") else {
            return;
        };
        leaf.reads[lane as usize] = srcs.to_vec();
        let id = self.ids[key as usize].expect("a leaf has an id");
        cx.dirty(id, LaneBits::from_bits(1 << lane));
    }

    fn phase_write(&mut self, cx: &mut BuildCx<'_>, key: Key, lane: u8, cell: u8) {
        let verb = "phase write";
        if self.leaf(cx, key, verb).is_none() {
            return;
        }
        if let Some(old) = self.writers[cell as usize].replace(key)
            && old != key
            && let Some(leaf) = self.leaf(cx, old, verb)
        {
            leaf.write = None;
        }
        let leaf = self.leaf(cx, key, verb).expect("checked above");
        if let Some((_, was)) = leaf.write.replace((lane, cell))
            && was != cell
        {
            self.writers[was as usize] = None;
        }
        let id = self.ids[key as usize].expect("a leaf has an id");
        cx.dirty(id, LaneBits::from_bits(1 << lane));
    }
}

impl Body for Root {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(world) = self.world else {
            return;
        };
        let (step, ops) = rd.local(&rd.state(world).ops);
        if *step == self.applied {
            return;
        }
        self.applied = *step;
        for &op in ops {
            self.apply(op, world, cx);
        }
    }
}

/// Plant the alternating control on an oracle window: every leaf mounted
/// from then on reads its list rotated on every other run, so an
/// unchanged read set rewrites its edges (`EdgeWrites` must catch it).
///
/// # Panics
///
/// When `phases` is not an oracle window.
pub fn plant_alternating(phases: &mut Phases) {
    let mut lease = phases.lease();
    let root = lease.root();
    lease
        .body_mut::<Root>(root)
        .expect("an oracle window's root")
        .alternate = true;
}

/// The source ids the live window gave the world's sources.
#[derive(Debug, Clone, Copy)]
struct Srcs {
    cells: [u32; CELLS],
    locals: [u32; LOCALS],
    phase: [u32; PHASE],
}

impl Srcs {
    const fn of(&self, src: Src) -> u32 {
        match src {
            Src::Cell(k) => self.cells[k as usize],
            Src::Local(k) => self.locals[k as usize],
            Src::Phase(k) => self.phase[k as usize],
        }
    }
}

/// What one live step did, read after it.
struct Seen {
    step: Step,
    /// The (key, lane) pairs that ran.
    ran: BTreeSet<(Key, u8)>,
    report: Report,
}

/// The live side: a harness window whose root applies the structure ops,
/// the cells' writers and the inbox.
struct Live {
    harness: Harness,
    world: StateId<World>,
    txs: Vec<LatestTx<u64>>,
    inbox: InboxTx<(u8, u64)>,
    srcs: Srcs,
    /// Structure ops for the next step's root Build.
    queued: Vec<Op>,
    steps: u64,
    /// Ids recent unmounts retired.
    retired: VecDeque<NodeId>,
    /// Row ids recent unmounts and row changes freed.
    freed_rows: VecDeque<PropId>,
}

impl Live {
    /// A window whose world holds `values`, its root's first Build run.
    fn new(values: &Values) -> Self {
        let mut harness = Harness::new(Env::PANEL, Root::default());
        let root = harness.root();
        let (cells, txs): (Vec<_>, Vec<_>) = values
            .cells
            .iter()
            .map(|&value| harness.latest(value))
            .unzip();
        let (inbox, tx) = Inbox::new(harness.core().changes(), 64, Overflow::Block);
        let world = harness.edit(|lease| {
            let world = lease.insert_state(|cx| World {
                cells,
                locals: values.locals.map(|value| cx.local(value)),
                phase: values.phase.map(|value| cx.local(value)),
                ops: cx.local((0, Vec::new())),
            });
            lease.own_inbox(inbox, world, apply_event);
            lease
                .body_mut::<Root>(root)
                .expect("the oracle's root")
                .world = Some(world);
            lease.dirty(root, LaneBits::from_bits(1 << BUILD));
            world
        });
        harness.step();
        let state = harness
            .core_mut()
            .lease()
            .state(world)
            .map(|world| Srcs {
                cells: std::array::from_fn(|k| world.cells[k].id().index() as u32),
                locals: world.locals.each_ref().map(Local::src),
                phase: world.phase.each_ref().map(Local::src),
            })
            .expect("the world");
        Self {
            harness,
            world,
            txs,
            inbox: tx,
            srcs: state,
            queued: Vec::new(),
            steps: 0,
            retired: VecDeque::with_capacity(RETIRED),
            freed_rows: VecDeque::with_capacity(FREED_ROWS),
        }
    }

    fn phases(&self) -> &Phases {
        self.harness.core().phases()
    }

    fn nodes(&self) -> &NodeTable {
        self.harness.core().nodes()
    }

    fn root(&self) -> &Root {
        self.harness
            .body::<Root>(self.harness.root())
            .expect("the oracle's root")
    }

    /// Apply `op`: a cell op at once, a structure op at the next step.
    fn apply(&mut self, op: Op) {
        match op {
            Op::Store { cell, value } => {
                self.txs[cell as usize].store(value);
            }
            Op::Set { local, value } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    lease.update(world, |world, marks| {
                        world.locals[local as usize].set(marks, value)
                    })
                });
            }
            Op::Push { local, value } => {
                self.inbox
                    .push((local, value))
                    .expect("the window owns the inbox");
            }
            _ => self.queued.push(op),
        }
    }

    /// One refresh, with the queued structure ops; then what it did.
    fn step(&mut self) -> Seen {
        if !self.queued.is_empty() {
            self.steps += 1;
            let (world, step, queued) = (self.world, self.steps, &self.queued);
            self.harness.edit(|lease| {
                lease.update(world, |world, marks| {
                    world.ops.edit(marks, |(at, ops)| {
                        *at = step;
                        ops.clear();
                        ops.extend_from_slice(queued);
                    });
                })
            });
            self.queued.clear();
        }
        let step = self.harness.step();
        let ids: Vec<(Key, NodeId)> = self.ids().collect();
        let mut lease = self.harness.core_mut().lease();
        let root = lease.root();
        let report = std::mem::take(
            &mut lease
                .body_mut::<Root>(root)
                .expect("the oracle's root")
                .report,
        );
        let mut ran = BTreeSet::new();
        for (key, id) in ids {
            if let Some(leaf) = lease.body_mut::<Leaf>(id) {
                for lane in 0..LANES as u8 {
                    if leaf.ran & (1 << lane) != 0 {
                        ran.insert((key, lane));
                    }
                }
                leaf.ran = 0;
            }
        }
        for &id in &report.retired {
            if self.retired.len() == RETIRED {
                self.retired.pop_front();
            }
            self.retired.push_back(id);
        }
        for &row in &report.freed_rows {
            if self.freed_rows.len() == FREED_ROWS {
                self.freed_rows.pop_front();
            }
            self.freed_rows.push_back(row);
        }
        Seen { step, ran, report }
    }

    /// Each live key and its id.
    fn ids(&self) -> impl Iterator<Item = (Key, NodeId)> + '_ {
        self.root()
            .ids
            .iter()
            .enumerate()
            .filter_map(|(key, id)| Some((key as Key, (*id)?)))
    }

    fn key_of(&self, id: NodeId) -> Key {
        self.root().keys.get(&id).copied().unwrap_or(UNKNOWN)
    }

    /// The live table's projection, without the window's own root.
    fn project(&self) -> Projection {
        let nodes = self.nodes();
        let projected = self
            .ids()
            .filter_map(|(key, id)| {
                let node = nodes.node(id)?;
                let projected = Projected {
                    parent: node.parent().map(|parent| self.key_of(parent)),
                    children: node
                        .children()
                        .iter()
                        .map(|child| self.key_of(child))
                        .collect(),
                    depth: node.depth(),
                    kind: node.kind(),
                    flags: node.flags(),
                    reserve: node.reserve(),
                    rows: node.rows().len(),
                };
                Some((key, projected))
            })
            .collect();
        let root = self.harness.root();
        Projection {
            roots: nodes
                .roots()
                .iter()
                .filter(|&id| id != root)
                .map(|id| self.key_of(id))
                .collect(),
            nodes: projected,
        }
    }

    /// Each live node's forward lists and what its last runs saw, by
    /// (key, lane).
    fn reads(&self) -> BTreeMap<(Key, u8), (Vec<u32>, Vec<u64>)> {
        let phases = self.phases();
        let mut reads = BTreeMap::new();
        for (key, id) in self.ids() {
            let Some(leaf) = phases.body::<Leaf>(id) else {
                continue;
            };
            for lane in 0..LANES as u8 {
                let fwd = phases.reads(id, lane).collect();
                reads.insert((key, lane), (fwd, leaf.seen[lane as usize].clone()));
            }
        }
        reads
    }
}

/// What the oracle checks. A failure names every check that failed at its
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Check {
    /// The live table refused an op the model took.
    Refused,
    /// A step built other than one frame when the batch woke the window
    /// (none otherwise), or presented other than when the model ran Paint
    /// or Props.
    Frames,
    /// The live projection differs from the model's.
    Structure,
    /// The batch's unmounts reported other nodes than the model's
    /// subtrees, children first, or in another order.
    UnmountReport,
    /// An id an unmount retired names a node.
    StaleIds,
    /// A live row has the id of a row freed earlier.
    StaleRows,
    /// A mounted node is not reachable from the roots, or the walk from
    /// the roots meets one that is not mounted.
    Reachable,
    /// Two live row blocks overlap, or one lies past the row space.
    RowsDisjoint,
    /// The reserve totals, live rows or node count differ from the model's.
    Totals,
    /// The (node, lane) pairs that ran differ from the model's.
    Lanes,
    /// The edges disagree between directions, or a forward list is not
    /// its read list with immediate repeats collapsed.
    Edges,
    /// A batch that changed no read list and unmounted nothing wrote an
    /// edge (R6).
    EdgeWrites,
    /// A node's last reads saw other values than the model's.
    Outputs,
    /// A fresh window built from the model projects, reads or sees
    /// otherwise.
    Fresh,
}

/// A run's shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// The generator's seed.
    pub seed: u64,
    /// Ops to apply.
    pub ops: usize,
    /// Steps between fresh comparisons (1: every step).
    pub fresh_every: u64,
    /// Mounted nodes past which a mount is not drawn.
    pub population: usize,
    /// Checks not made (a control that trips one check on purpose
    /// ignores the others it trips).
    pub ignore: &'static [Check],
}

impl Run {
    /// The suite's run: 2 × 10^4 ops.
    pub const SUITE: Self = Self {
        seed: 0x4b55_495f_4f52_4143,
        ops: 20_000,
        fresh_every: 32,
        population: 192,
        ignore: &[],
    };

    /// The long run: 10^5 ops (an ignored test).
    pub const LONG: Self = Self {
        ops: 100_000,
        ..Self::SUITE
    };

    /// A mutant hunt: a fresh comparison every step, so the first step a
    /// planted bug shows in fails.
    pub const HUNT: Self = Self {
        ops: 4_000,
        fresh_every: 1,
        ..Self::SUITE
    };

    /// This run with `KUI_ORACLE_SEED` (decimal or 0x hex) and
    /// `KUI_ORACLE_OPS` in place of its seed and op count, when set.
    ///
    /// # Panics
    ///
    /// When either is set but not a number.
    #[must_use]
    pub fn from_env(self) -> Self {
        let read = |name: &str| {
            std::env::var(name).ok().map(|text| {
                let text = text.trim();
                let parsed = text
                    .strip_prefix("0x")
                    .map_or_else(|| text.parse(), |hex| u64::from_str_radix(hex, 16));
                parsed.unwrap_or_else(|_| panic!("{name}={text} is not a number"))
            })
        };
        Self {
            seed: read("KUI_ORACLE_SEED").unwrap_or(self.seed),
            ops: read("KUI_ORACLE_OPS").map_or(self.ops, |ops| ops as usize),
            ..self
        }
    }
}

/// A run that passed.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    /// Ops applied.
    pub ops: usize,
    /// Steps (frames) run.
    pub steps: u64,
    /// Fresh comparisons made.
    pub fresh: u64,
    /// Ops applied, by kind.
    pub by_kind: BTreeMap<&'static str, u64>,
    /// The most nodes mounted at once.
    pub peak: usize,
}

/// A run that failed: where, which checks, and the batch that made it.
#[derive(Debug, Clone)]
pub struct Failure {
    /// The run's seed.
    pub seed: u64,
    /// The failing step (1 for the first).
    pub step: u64,
    /// Ops applied before the failing batch.
    pub ops: usize,
    /// The checks that failed, each once.
    pub checks: Vec<Check>,
    /// What each failure saw.
    pub details: Vec<String>,
    /// The failing batch.
    pub batch: Vec<Op>,
}

impl Failure {
    /// Whether `check` failed.
    pub fn failed(&self, check: Check) -> bool {
        self.checks.contains(&check)
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(
            f,
            "incremental oracle: seed {:#x}, step {}, ops {}..{}: {:?}",
            self.seed,
            self.step,
            self.ops,
            self.ops + self.batch.len(),
            self.checks
        )?;
        for detail in &self.details {
            writeln!(f, "  {detail}")?;
        }
        for op in &self.batch {
            writeln!(f, "  op {op:?}")?;
        }
        write!(
            f,
            "  replay: KUI_ORACLE_SEED={:#x} KUI_ORACLE_OPS={}",
            self.seed,
            self.ops + self.batch.len()
        )
    }
}

impl std::error::Error for Failure {}

/// Run `run` on an unplanted window.
pub fn check(run: &Run) -> Result<Summary, Failure> {
    check_with(run, |_| {})
}

/// Run `run`, with `plant` applied to the live window's phases before the
/// first op (a mutant's tests plant one there; the fresh windows stay
/// clean).
pub fn check_with(run: &Run, plant: impl FnOnce(&mut Phases)) -> Result<Summary, Failure> {
    let mut rng = Rng(run.seed);
    let mut reference = Reference::default();
    let mut live = Live::new(reference.values());
    plant(live.harness.core_mut().phases_mut());
    let mut summary = Summary::default();
    let mut batch = Vec::with_capacity(8);
    let mut removed = Vec::new();
    let mut failures = Vec::new();
    while summary.ops < run.ops {
        batch.clear();
        removed.clear();
        let (mut woke, mut quiet) = (false, true);
        let size = (1 + rng.below(8)).min(run.ops - summary.ops);
        for _ in 0..size {
            let op = draw(&mut rng, &reference, run);
            woke |= reference.wakes(&op);
            quiet &= reference.keeps_edges(&op);
            op.apply(&mut reference, &mut removed);
            live.apply(op);
            *summary.by_kind.entry(op.name()).or_default() += 1;
            batch.push(op);
        }
        summary.peak = summary.peak.max(reference.len());
        let fingerprint = live.phases().edge_fingerprint();
        let seen = live.step();
        let ran = reference.frame();
        summary.steps += 1;
        let shown = ran.iter().any(|&(_, lane)| lane >= PAINT);
        let want = (u64::from(woke), u64::from(woke && shown));
        if (seen.step.builds, seen.step.frames) != want {
            failures.push((
                Check::Frames,
                format!(
                    "the step {:?}; the model's (builds, frames) {want:?}",
                    seen.step
                ),
            ));
        }
        if seen.report.removed != removed {
            failures.push((
                Check::UnmountReport,
                format!(
                    "the batch removed {:?}, the model {removed:?}",
                    seen.report.removed
                ),
            ));
        }
        for refused in &seen.report.refused {
            failures.push((Check::Refused, refused.clone()));
        }
        if seen.ran != ran {
            let extra: Vec<_> = seen.ran.difference(&ran).collect();
            let missing: Vec<_> = ran.difference(&seen.ran).collect();
            failures.push((
                Check::Lanes,
                format!("(key, lane) ran but not in the model {extra:?}; missing {missing:?}"),
            ));
        }
        let writes = seen.step.visits.edge_writes();
        let rewritten = live.phases().edge_fingerprint() != fingerprint;
        if quiet && (writes != 0 || rewritten) {
            failures.push((
                Check::EdgeWrites,
                format!(
                    "a batch with no read-list change wrote {writes} edges (fingerprint \
                     changed: {rewritten})"
                ),
            ));
        }
        check_step(&reference, &live, &mut failures);
        if summary.steps % run.fresh_every == 0 {
            summary.fresh += 1;
            check_fresh(&reference, &live, &mut failures);
        }
        failures.retain(|(check, _)| !run.ignore.contains(check));
        if !failures.is_empty() {
            let checks: BTreeSet<Check> = failures.iter().map(|(check, _)| *check).collect();
            return Err(Failure {
                seed: run.seed,
                step: summary.steps,
                ops: summary.ops,
                checks: checks.into_iter().collect(),
                details: failures
                    .into_iter()
                    .map(|(check, detail)| format!("{check:?}: {detail}"))
                    .collect(),
                batch,
            });
        }
        summary.ops += batch.len();
    }
    Ok(summary)
}

/// The checks every step makes on the window as it stands.
fn check_step(reference: &Reference, live: &Live, failures: &mut Vec<(Check, String)>) {
    if let Some(difference) = live.project().first_difference(&reference.project()) {
        failures.push((Check::Structure, difference));
    }
    let nodes = live.nodes();
    if let Some(id) = live.retired.iter().find(|&&id| nodes.contains(id)) {
        failures.push((Check::StaleIds, format!("retired {id:?} names a node")));
    }
    // Every slot's occupant, and every node the walk from the roots meets.
    let scanned: Vec<NodeId> = (0..nodes.slots())
        .filter_map(|index| nodes.id_at(index))
        .collect();
    let mut walked = HashSet::with_capacity(scanned.len());
    for root in nodes.roots() {
        walked.extend(nodes.preorder(root).into_iter().flatten());
    }
    let unreachable: Vec<_> = scanned.iter().filter(|id| !walked.contains(id)).collect();
    if !unreachable.is_empty() || walked.len() != scanned.len() || scanned.len() != nodes.len() {
        failures.push((
            Check::Reachable,
            format!(
                "{} mounted, {} in slots, {} walked from the roots; unreachable {unreachable:?}",
                nodes.len(),
                scanned.len(),
                walked.len()
            ),
        ));
    }
    let mut blocks = Vec::with_capacity(scanned.len());
    let mut live_rows = HashSet::new();
    for &id in &scanned {
        let rows = nodes.node(id).expect("a scanned id is mounted").rows();
        if let Some(first) = rows.get(0) {
            blocks.push((first.index(), rows.len() as u32, id));
        }
        live_rows.extend(rows.iter());
    }
    if let Some(row) = live.freed_rows.iter().find(|row| live_rows.contains(row)) {
        failures.push((Check::StaleRows, format!("freed row {row:?} is live")));
    }
    blocks.sort_unstable();
    let overlap = blocks
        .windows(2)
        .find(|pair| pair[0].0 + pair[0].1 > pair[1].0)
        .map(|pair| format!("{:?} overlaps {:?}", pair[0], pair[1]));
    let past = blocks
        .last()
        .filter(|last| last.0 + last.1 > nodes.row_slots())
        .map(|last| format!("{last:?} lies past {} rows", nodes.row_slots()));
    if let Some(detail) = overlap.or(past) {
        failures.push((Check::RowsDisjoint, detail));
    }
    // The window's own root is no model node.
    let model = (reference.totals(), reference.rows(), reference.len());
    let table = (nodes.reserve_totals(), nodes.live_rows(), nodes.len() - 1);
    if model != table {
        failures.push((Check::Totals, format!("table {table:?}, model {model:?}")));
    }
    if let Err(error) = live.phases().check_edges() {
        failures.push((Check::Edges, error));
    }
    let outputs = reference.outputs();
    for ((key, lane), (fwd, seen)) in live.reads() {
        // A node the model lacks is the structure check's.
        let Some(reads) = reference.reads_at(key, lane) else {
            continue;
        };
        let mut want: Vec<u32> = reads.iter().map(|&src| live.srcs.of(src)).collect();
        want.dedup();
        if fwd != want {
            failures.push((
                Check::Edges,
                format!("node {key} lane {lane} reads {fwd:?}; its list {reads:?} is {want:?}"),
            ));
        }
        let model = outputs.get(&(key, lane)).map_or(&[][..], Vec::as_slice);
        if seen != model {
            failures.push((
                Check::Outputs,
                format!("node {key} lane {lane} saw {seen:?}, the model {model:?}"),
            ));
        }
    }
}

/// A fresh window built from the model, with its values, projects, reads
/// and sees as the live one does.
fn check_fresh(reference: &Reference, live: &Live, failures: &mut Vec<(Check, String)>) {
    let mut fresh = Live::new(reference.values());
    let ops = reference.rebuild();
    let want = u64::from(!ops.is_empty());
    for op in ops {
        fresh.apply(op);
    }
    let seen = fresh.step();
    if seen.step.builds != want {
        failures.push((
            Check::Fresh,
            format!("the fresh window's build: {:?}", seen.step),
        ));
    }
    for refused in seen.report.refused {
        failures.push((Check::Fresh, format!("the fresh window refused: {refused}")));
    }
    if let Some(difference) = fresh.project().first_difference(&live.project()) {
        failures.push((Check::Fresh, format!("fresh against live: {difference}")));
    }
    let (fresh, live) = (fresh.reads(), live.reads());
    if let Some(((key, lane), (fwd, seen))) =
        fresh.iter().find(|&(at, both)| live.get(at) != Some(both))
    {
        failures.push((
            Check::Fresh,
            format!(
                "node {key} lane {lane}: fresh reads {fwd:?} and saw {seen:?}, live {:?}",
                live.get(&(*key, *lane))
            ),
        ));
    } else if fresh.len() != live.len() {
        failures.push((
            Check::Fresh,
            format!(
                "fresh has {} (node, lane) pairs, live {}",
                fresh.len(),
                live.len()
            ),
        ));
    }
}

/// A draw: an op for the model as it stands, or `None` when its kind has
/// nothing to act on.
type Draw = fn(&mut Rng, &Reference, &Run) -> Option<Op>;

/// The draw table: each kind's weight. A new kind is one line.
const DRAWS: &[(u64, Draw)] = &[
    (34, draw_mount),
    (12, draw_unmount),
    (18, draw_move),
    (8, draw_flags),
    (8, draw_reserve),
    (10, draw_rows),
    (24, draw_store),
    (12, draw_set),
    (10, draw_push),
    (26, draw_reads),
    (8, draw_phase_write),
];

/// One op for the model as it stands.
fn draw(rng: &mut Rng, reference: &Reference, run: &Run) -> Op {
    let total: u64 = DRAWS.iter().map(|(weight, _)| weight).sum();
    loop {
        let mut pick = rng.next() % total;
        let (_, kind) = DRAWS
            .iter()
            .find(|(weight, _)| {
                let found = pick < *weight;
                pick = pick.saturating_sub(*weight);
                found
            })
            .expect("a pick below the total weight");
        if let Some(op) = kind(rng, reference, run) {
            return op;
        }
    }
}

fn draw_mount(rng: &mut Rng, reference: &Reference, run: &Run) -> Option<Op> {
    if reference.len() >= run.population {
        return None;
    }
    let newest = reference.next_key().checked_sub(1);
    let parent = if reference.is_empty() || rng.chance(10) {
        None
    } else if rng.chance(30) && newest.is_some_and(|key| reference.nodes[key as usize].is_some()) {
        // Chains: deep trees, as nested layouts make.
        newest
    } else {
        Some(any_live(rng, reference))
    };
    Some(Op::Mount {
        key: reference.next_key(),
        parent,
        at: place(rng, reference.siblings(parent)),
        spec: spec(rng),
    })
}

fn draw_unmount(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Unmount {
        key: any_live(rng, reference),
    })
}

fn draw_move(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    if reference.is_empty() {
        return None;
    }
    let key = any_live(rng, reference);
    let siblings = reference.siblings(reference.node(key).parent);
    Some(Op::Move {
        key,
        at: place(rng, siblings),
    })
}

fn draw_flags(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Flags {
        key: any_live(rng, reference),
        flags: flags(rng),
    })
}

fn draw_reserve(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Reserve {
        key: any_live(rng, reference),
        reserve: reserve(rng),
    })
}

fn draw_rows(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Rows {
        key: any_live(rng, reference),
        rows: rows(rng),
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_store(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Store {
        cell: rng.below(CELLS) as u8,
        value: value(rng),
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_set(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Set {
        local: rng.below(LOCALS) as u8,
        value: value(rng),
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_push(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Push {
        local: rng.below(LOCALS) as u8,
        value: value(rng),
    })
}

/// A read list: now and then the node's own again (no edge may change),
/// otherwise up to four sources, now and then an immediate repeat; phase
/// locals only in Paint and Props.
fn draw_reads(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    if reference.is_empty() {
        return None;
    }
    let key = any_live(rng, reference);
    let lane = rng.below(LANES) as u8;
    let mut srcs = [Src::Cell(0); READS];
    let own = reference.reads_of(key, lane);
    if rng.chance(20) {
        srcs[..own.len()].copy_from_slice(own);
        return Some(Op::Reads {
            key,
            lane,
            srcs,
            len: own.len() as u8,
        });
    }
    let len = rng.below(READS + 1);
    for at in 0..len {
        srcs[at] = if at > 0 && rng.chance(15) {
            srcs[at - 1]
        } else {
            match rng.below(if lane >= PAINT { 3 } else { 2 }) {
                0 => Src::Cell(rng.below(CELLS) as u8),
                1 => Src::Local(rng.below(LOCALS) as u8),
                _ => Src::Phase(rng.below(PHASE) as u8),
            }
        };
    }
    Some(Op::Reads {
        key,
        lane,
        srcs,
        len: len as u8,
    })
}

fn draw_phase_write(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::PhaseWrite {
        key: any_live(rng, reference),
        lane: rng.below(usize::from(PLACE) + 1) as u8,
        cell: rng.below(PHASE) as u8,
    })
}

/// A value from a small range, so equal stores and sets come up.
fn value(rng: &mut Rng) -> u64 {
    rng.below(4) as u64
}

fn any_live(rng: &mut Rng, reference: &Reference) -> Key {
    reference.live[rng.below(reference.live.len())]
}

/// A place among `siblings`: either end, or next to one of them.
fn place(rng: &mut Rng, siblings: &[Key]) -> Place {
    if siblings.is_empty() {
        return if rng.chance(50) {
            Place::Start
        } else {
            Place::End
        };
    }
    let anchor = siblings[rng.below(siblings.len())];
    match rng.below(4) {
        0 => Place::Start,
        1 => Place::End,
        2 => Place::Before(anchor),
        _ => Place::After(anchor),
    }
}

fn spec(rng: &mut Rng) -> MountSpec {
    MountSpec {
        kind: NodeKind::new(rng.below(16) as u16),
        flags: flags(rng),
        reserve: reserve(rng),
        rows: rows(rng),
    }
}

fn flags(rng: &mut Rng) -> NodeFlags {
    let mut flags = NodeFlags::NONE;
    if rng.chance(20) {
        flags |= NodeFlags::FOCUSABLE;
    }
    if rng.chance(20) {
        flags |= NodeFlags::KEYS;
    }
    flags
}

fn reserve(rng: &mut Rng) -> RecordReserve {
    RecordReserve::NONE
        .records(KindId::Quad, rng.below(8) as u32)
        .glyph_run(rng.below(32) as u32)
}

/// Mostly a few rows, now and then up to the most a node may own.
fn rows(rng: &mut Rng) -> u8 {
    if rng.chance(2) {
        rng.below(65) as u8
    } else {
        rng.below(4) as u8
    }
}

/// splitmix64.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.next() % 100 < percent
    }
}
