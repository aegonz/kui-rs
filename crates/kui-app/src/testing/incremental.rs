//! The incremental oracle: incremental equals fresh.
//!
//! A seeded run draws ops ([`Op`]) in batches of 1 to 8 and applies each
//! to two sides: the [`Reference`], a spec model of plain vectors, and a
//! live [`Harness`] window's node table, edited between frames as ingest
//! does. Each batch is one step, which must build exactly one frame.
//! After every step ([`Check`]):
//! - the live table's projection (each node's parent, child order, depth,
//!   kind, flags, reserve and row count; the roots' order) equals the
//!   model's;
//! - each unmount reported the model's subtree, children first, in order;
//! - no id an unmount retired names a node, and no live row has the id of
//!   a row freed earlier;
//! - every mounted node is reachable from the roots, row blocks are
//!   disjoint, and the reserve totals, live rows and node count match.
//!
//! Every `fresh_every` steps a fresh window is built from the model and
//! its projection must equal the live one. Today that check adds no power
//! of its own: both sides are already held to the model every step, and
//! every projected field is one the model computes. It earns its place
//! when the phases add derived state the model does not hold.
//!
//! Three checks have no planted bug that trips them yet: `RowsDisjoint`,
//! `Refused` and `Frames`. The table's largest reserve, its retired ids
//! and rows, and the nodes' lanes are not compared.
//!
//! **Growing it.** A new op kind is a variant of [`Op`], a draw function
//! and a line in the draw table. A new kind of state is one verb in
//! [`Verbs`], implemented on both sides, and a field of the projection.
//!
//! **Replaying.** A run is its seed: a failure prints the seed, the step
//! and the batch, and `KUI_ORACLE_SEED` / `KUI_ORACLE_OPS` rerun it
//! ([`Run::from_env`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;

use kui_core::node::{
    MountSpec, NodeFlags, NodeId, NodeKind, NodeTable, RecordReserve, ReserveTotals,
};
use kui_core::slots::At;
use kui_records::{KindId, PropId};

use super::{Env, Harness};
use crate::{Build, Content};

/// A node's name on both sides: dense, in mount order, never reused.
pub type Key = u32;

/// The key an unknown id maps to: a live report naming a node the live
/// side never mounted.
const UNKNOWN: Key = Key::MAX;

/// Retired node ids and freed row ids kept for the stale checks.
const RETIRED: usize = 512;
const FREED_ROWS: usize = 4096;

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
        }
    }

    /// Apply the op to `side`; an unmount appends the keys it removed to
    /// `removed`, children first.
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
        }
    }
}

/// What an op does, on either side. A new kind of state is one more verb.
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

/// A node of the spec model.
#[derive(Debug, Clone)]
struct Node {
    parent: Option<Key>,
    children: Vec<Key>,
    depth: u16,
    spec: MountSpec,
}

/// The spec model: each node's parent, children and spec, in plain
/// vectors. It follows kui-core's `tests/node_table_churn.rs`.
#[derive(Debug, Clone, Default)]
pub struct Reference {
    nodes: Vec<Option<Node>>,
    roots: Vec<Key>,
    /// Live keys, in no order.
    live: Vec<Key>,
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

    /// Mounts that build this tree from nothing: each root, then each
    /// node's children in order, depth first, each placed last.
    pub fn rebuild(&self) -> Vec<Op> {
        let mut ops = Vec::with_capacity(self.live.len());
        let mut stack: Vec<Key> = self.roots.iter().rev().copied().collect();
        while let Some(key) = stack.pop() {
            let node = self.node(key);
            ops.push(Op::Mount {
                key,
                parent: node.parent,
                at: Place::End,
                spec: node.spec,
            });
            stack.extend(node.children.iter().rev());
        }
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
        });
        self.live.push(key);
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
}

/// The oracle's content: a frame shows something new exactly when the
/// window was edited since the last one.
#[derive(Debug, Clone, Copy, Default)]
pub struct Edited;

impl Content for Edited {
    fn build(&mut self, frame: &mut Build<'_>) -> bool {
        frame.edited()
    }
}

/// The live side: a harness window and its keys.
struct Live {
    harness: Harness<Edited>,
    ids: Vec<Option<NodeId>>,
    keys: HashMap<NodeId, Key>,
    /// Ids recent unmounts retired.
    retired: VecDeque<NodeId>,
    /// Row ids recent unmounts and row changes freed.
    freed_rows: VecDeque<PropId>,
    /// Ops the table refused, since the last check.
    refused: Vec<String>,
}

impl Live {
    fn new() -> Self {
        Self {
            harness: Harness::new(Env::PANEL, Edited),
            ids: Vec::new(),
            keys: HashMap::new(),
            retired: VecDeque::with_capacity(RETIRED),
            freed_rows: VecDeque::with_capacity(FREED_ROWS),
            refused: Vec::new(),
        }
    }

    fn nodes(&self) -> &NodeTable {
        self.harness.core().nodes()
    }

    /// `key`'s id, or a refusal noted.
    fn id(&mut self, key: Key, verb: &str) -> Option<NodeId> {
        let id = self.ids.get(key as usize).copied().flatten();
        if id.is_none() {
            self.refused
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

    fn key_of(&self, id: NodeId) -> Key {
        self.keys.get(&id).copied().unwrap_or(UNKNOWN)
    }

    fn free_rows(&mut self, rows: impl IntoIterator<Item = PropId>) {
        for row in rows {
            if self.freed_rows.len() == FREED_ROWS {
                self.freed_rows.pop_front();
            }
            self.freed_rows.push_back(row);
        }
    }

    /// The live table's projection.
    fn project(&self) -> Projection {
        let nodes = self.nodes();
        let projected = self
            .ids
            .iter()
            .enumerate()
            .filter_map(|(key, id)| {
                let node = nodes.node((*id)?)?;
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
                Some((key as Key, projected))
            })
            .collect();
        Projection {
            roots: nodes.roots().iter().map(|root| self.key_of(root)).collect(),
            nodes: projected,
        }
    }
}

impl Verbs for Live {
    fn mount(&mut self, key: Key, parent: Option<Key>, at: Place, spec: MountSpec) {
        let parent = match parent {
            None => None,
            Some(parent) => match self.id(parent, "mount") {
                Some(id) => Some(id),
                None => return,
            },
        };
        let Some(at) = self.at(at, "mount") else {
            return;
        };
        match self
            .harness
            .edit(|core| core.nodes_mut().mount(parent, at, spec))
        {
            Ok(id) => {
                let slot = key as usize;
                if self.ids.len() <= slot {
                    self.ids.resize(slot + 1, None);
                }
                self.ids[slot] = Some(id);
                self.keys.insert(id, key);
            }
            Err(error) => self.refused.push(format!("mount {key}: {error}")),
        }
    }

    fn unmount(&mut self, key: Key, removed: &mut Vec<Key>) {
        let Some(id) = self.id(key, "unmount") else {
            return;
        };
        let mut gone = Vec::new();
        if let Err(error) = self
            .harness
            .edit(|core| core.nodes_mut().unmount(id, |node| gone.push(node)))
        {
            self.refused.push(format!("unmount {key}: {error}"));
            return;
        }
        for node in gone {
            let key = self.keys.remove(&node.id).unwrap_or(UNKNOWN);
            if let Some(slot) = self.ids.get_mut(key as usize) {
                *slot = None;
            }
            removed.push(key);
            if self.retired.len() == RETIRED {
                self.retired.pop_front();
            }
            self.retired.push_back(node.id);
            self.free_rows(node.rows.iter());
        }
    }

    fn move_to(&mut self, key: Key, at: Place) {
        let (Some(id), Some(at)) = (self.id(key, "move"), self.at(at, "move")) else {
            return;
        };
        if let Err(error) = self.harness.edit(|core| core.nodes_mut().move_to(id, at)) {
            self.refused.push(format!("move {key}: {error}"));
        }
    }

    fn set_flags(&mut self, key: Key, flags: NodeFlags) {
        let Some(id) = self.id(key, "flags") else {
            return;
        };
        if let Err(error) = self
            .harness
            .edit(|core| core.nodes_mut().set_flags(id, flags))
        {
            self.refused.push(format!("flags {key}: {error}"));
        }
    }

    fn set_reserve(&mut self, key: Key, reserve: RecordReserve) {
        let Some(id) = self.id(key, "reserve") else {
            return;
        };
        if let Err(error) = self
            .harness
            .edit(|core| core.nodes_mut().set_reserve(id, reserve))
        {
            self.refused.push(format!("reserve {key}: {error}"));
        }
    }

    fn set_rows(&mut self, key: Key, rows: u8) {
        let Some(id) = self.id(key, "rows") else {
            return;
        };
        match self
            .harness
            .edit(|core| core.nodes_mut().set_rows(id, rows))
        {
            Ok(freed) => self.free_rows(freed.iter()),
            Err(error) => self.refused.push(format!("rows {key}: {error}")),
        }
    }
}

/// What the oracle checks. A failure names every check that failed at its
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Check {
    /// The live table refused an op the model took.
    Refused,
    /// A step's edits built other than one frame.
    Frames,
    /// The live projection differs from the model's.
    Structure,
    /// An unmount reported other nodes than the model's subtree, children
    /// first, or in another order.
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
    /// A fresh window built from the model projects otherwise.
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
}

impl Run {
    /// The suite's run: 2 × 10^4 ops.
    pub const SUITE: Self = Self {
        seed: 0x4b55_495f_4f52_4143,
        ops: 20_000,
        fresh_every: 32,
        population: 192,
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

/// Run `run` on an unplanted table.
pub fn check(run: &Run) -> Result<Summary, Failure> {
    check_with(run, |_| {})
}

/// Run `run`, with `plant` applied to the live table before the first op
/// (a mutant's tests plant one there; the fresh windows stay clean).
pub fn check_with(run: &Run, plant: impl FnOnce(&mut NodeTable)) -> Result<Summary, Failure> {
    let mut rng = Rng(run.seed);
    let mut reference = Reference::default();
    let mut live = Live::new();
    plant(live.harness.core_mut().nodes_mut());
    let mut summary = Summary::default();
    let mut batch = Vec::with_capacity(8);
    let (mut removed_model, mut removed_live) = (Vec::new(), Vec::new());
    let mut failures = Vec::new();
    while summary.ops < run.ops {
        batch.clear();
        let size = (1 + rng.below(8)).min(run.ops - summary.ops);
        for _ in 0..size {
            let op = draw(&mut rng, &reference, run);
            removed_model.clear();
            removed_live.clear();
            op.apply(&mut reference, &mut removed_model);
            op.apply(&mut live, &mut removed_live);
            if removed_model != removed_live {
                failures.push((
                    Check::UnmountReport,
                    format!("{op:?} removed {removed_live:?}, the model {removed_model:?}"),
                ));
            }
            *summary.by_kind.entry(op.name()).or_default() += 1;
            batch.push(op);
        }
        summary.peak = summary.peak.max(reference.len());
        let step = live.harness.step();
        summary.steps += 1;
        if step.builds != 1 || step.frames != 1 {
            failures.push((Check::Frames, format!("the batch's step: {step:?}")));
        }
        check_step(&reference, &mut live, &mut failures);
        if summary.steps % run.fresh_every == 0 {
            summary.fresh += 1;
            check_fresh(&reference, &live, &mut failures);
        }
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

/// The checks every step makes.
fn check_step(reference: &Reference, live: &mut Live, failures: &mut Vec<(Check, String)>) {
    for refused in live.refused.drain(..) {
        failures.push((Check::Refused, refused));
    }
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
    let model = (reference.totals(), reference.rows(), reference.len());
    let table = (nodes.reserve_totals(), nodes.live_rows(), nodes.len());
    if model != table {
        failures.push((Check::Totals, format!("table {table:?}, model {model:?}")));
    }
}

/// A fresh window built from the model projects as the live one does.
fn check_fresh(reference: &Reference, live: &Live, failures: &mut Vec<(Check, String)>) {
    let mut fresh = Live::new();
    let mut removed = Vec::new();
    for op in reference.rebuild() {
        op.apply(&mut fresh, &mut removed);
    }
    let step = fresh.harness.step();
    if step.builds != 1 {
        failures.push((Check::Fresh, format!("the fresh window's build: {step:?}")));
    }
    for refused in fresh.refused.drain(..) {
        failures.push((Check::Fresh, format!("the fresh window refused: {refused}")));
    }
    if let Some(difference) = fresh.project().first_difference(&live.project()) {
        failures.push((Check::Fresh, format!("fresh against live: {difference}")));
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
