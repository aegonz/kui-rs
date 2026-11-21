//! The Measure runner: each node's committed entry, the commit that hits
//! it or runs the child, nested runs on the log stack, and the edge
//! commits they defer.
//!
//! A commit of a child under constraints `c` skips the child's run if and
//! only if its Measure bit is clear and `c` equals its committed
//! constraints: only the committed entry answers a commit (F-9's fix). A
//! run is a nested call with its own log level, so `Rd::record` is the
//! same in every lane; its read list is committed after the outermost run
//! returns, from a deferred buffer, since every level borrows the edges.
//!
//! Nested runs take the calling thread's stack, so a thread that lays out
//! needs a stack sized for [`MAX_NESTING`] levels (F-169).

use super::cx::{Log, MeasureCx, Queue, Rd};
use super::edges::Edges;
use super::state::States;
use super::{Body, MEASURE};
use crate::cells::Rows;
use crate::layout::{Constraints, ParentData, Size, fit};
use crate::node::{LaneBits, NodeId, NodeTable};
use crate::visits::Visits;

/// Runs nest at most this deep, on the stack of the thread that lays out:
/// a level is a few native frames, measured at about 0.7 KB in a release
/// build and 2.4 KB in a dev build, so the cap takes about 0.7 MB and
/// 2.5 MB. A thread spawned with Rust's default 2 MB stack would overflow
/// in a dev build before the cap's panic, so every thread KUI spawns to
/// lay out is given an explicit 8 MB stack from a named constant (F-169).
pub(crate) const MAX_NESTING: usize = 1024;

/// A planted layout bug, for the incremental oracle's tests
/// ([`super::Phases::plant_layout`]).
#[cfg(feature = "mutants")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LayoutMutant {
    /// The commit before last is kept as a spare, and a commit under its
    /// constraints hits it, though the subtree was laid out since under
    /// others (F-9).
    CommitHitsPrevious,
    /// A clean committed child hits under any constraints.
    HitIgnoresConstraints,
    /// A size change does not mark the parent's Measure.
    NoClimb,
    /// A mount marks neither the parent's Measure nor its Place.
    NoParentMark,
    /// New parent data marks neither the parent's Measure nor its Place.
    NoDataMark,
    /// An unchanged size marks the parent's Measure too.
    CutoffNeverStops,
    /// No commit hits.
    NeverHits,
}

/// A node's layout entry.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Entry {
    /// The constraints of its last commit, under which its subtree was
    /// committed: `None` before its first commit, and once unmeasured. Its
    /// size is its rect's.
    pub(crate) committed: Option<Constraints>,
    /// The outermost run that last committed it: a second commit in one
    /// run panics.
    pub(crate) run: u32,
    /// The frame it was last touched in: its state at that frame's start
    /// is in [`Layout::touched`].
    pub(crate) touched: u32,
    /// The frame it last moved in: [`Layout::moved`] holds it once.
    pub(crate) moved: u32,
    /// What it tells its parent's layout (its flex factor).
    pub(crate) data: ParentData,
    /// The commit before last ([`LayoutMutant::CommitHitsPrevious`]).
    #[cfg(feature = "mutants")]
    pub(crate) spare: Option<(Constraints, Size)>,
}

impl Entry {
    /// Never committed.
    pub(crate) const NONE: Self = Self {
        committed: None,
        run: 0,
        touched: 0,
        moved: 0,
        data: ParentData::NONE,
        #[cfg(feature = "mutants")]
        spare: None,
    };
}

/// A read list waiting for the outermost run to return.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Deferred {
    pub(crate) node: NodeId,
    pub(crate) keep: u32,
    pub(crate) start: u32,
    pub(crate) len: u32,
}

/// The window's layout state beside its tree.
#[derive(Debug)]
pub(crate) struct Layout {
    /// Every root's constraints: tight to the viewport's logical size.
    pub(crate) root: Constraints,
    /// Device pixels per logical unit.
    pub(crate) scale: f32,
    /// The scale changed: the next Measure pass misses every hit.
    pub(crate) rescale: bool,
    /// This Measure pass misses every hit.
    pub(crate) all_miss: bool,
    /// The outermost run's number (0: never).
    pub(crate) run: u32,
    /// The frame's number.
    pub(crate) frame: u32,
    /// This frame's nodes whose entry a run or an unmeasure touched, each
    /// once, with its size at the frame's start (`None`: uncommitted).
    pub(crate) touched: Vec<(NodeId, Option<Size>)>,
    /// This frame's nodes whose size changed ([`super::Phases::resized`]).
    pub(crate) resized: Vec<NodeId>,
    /// This frame's nodes whose offset changed ([`super::Phases::moved`]).
    pub(crate) moved: Vec<NodeId>,
    /// Read lists the current outermost run's nested runs left.
    pub(crate) commits: Vec<Deferred>,
    /// Their tails, back to back.
    pub(crate) tails: Vec<u32>,
    #[cfg(feature = "mutants")]
    pub(crate) mutant: Option<LayoutMutant>,
}

impl Layout {
    pub(crate) const fn new() -> Self {
        Self {
            root: Constraints::tight(Size::ZERO),
            scale: 1.0,
            rescale: false,
            all_miss: false,
            run: 0,
            frame: 0,
            touched: Vec::new(),
            resized: Vec::new(),
            moved: Vec::new(),
            commits: Vec::new(),
            tails: Vec::new(),
            #[cfg(feature = "mutants")]
            mutant: None,
        }
    }

    /// Whether `mutant` is planted.
    #[cfg(feature = "mutants")]
    pub(crate) fn planted(&self, mutant: LayoutMutant) -> bool {
        self.mutant == Some(mutant)
    }

    /// Note `node`'s state at the frame's start, once a frame.
    fn touch(&mut self, entries: &mut [Entry], rects: &[[f32; 4]], node: NodeId) {
        let i = node.index() as usize;
        if entries[i].touched != self.frame {
            entries[i].touched = self.frame;
            let start = entries[i].committed.map(|_| rect_size(&rects[i]));
            self.touched.push((node, start));
        }
    }

    fn defer(&mut self, node: NodeId, keep: u32, tail: &[u32]) {
        let start = u32::try_from(self.tails.len()).expect("fewer than 2^32 deferred reads");
        self.tails.extend_from_slice(tail);
        self.commits.push(Deferred {
            node,
            keep,
            start,
            len: tail.len() as u32,
        });
    }
}

/// A rect's size.
pub(crate) const fn rect_size(rect: &[f32; 4]) -> Size {
    Size::new(rect[2], rect[3])
}

/// What a Measure run borrows: the window shared, and the layout columns
/// and counts mutably. Its level is the log level the runs it makes use.
pub(crate) struct Nest<'a> {
    pub(crate) rows: &'a Rows,
    pub(crate) states: &'a States,
    pub(crate) edges: &'a Edges,
    pub(crate) table: &'a NodeTable,
    pub(crate) bodies: &'a [Option<Box<dyn Body>>],
    pub(crate) levels: &'a [Log],
    pub(crate) rects: &'a mut [[f32; 4]],
    pub(crate) entries: &'a mut [Entry],
    pub(crate) layout: &'a mut Layout,
    pub(crate) visits: &'a mut Visits,
    pub(crate) level: usize,
}

impl Nest<'_> {
    /// The borrow a run's own children are committed through: one level
    /// deeper.
    fn deeper(&mut self) -> Nest<'_> {
        Nest {
            rows: self.rows,
            states: self.states,
            edges: self.edges,
            table: self.table,
            bodies: self.bodies,
            levels: self.levels,
            rects: self.rects,
            entries: self.entries,
            layout: self.layout,
            visits: self.visits,
            level: self.level + 1,
        }
    }

    /// The committed size, when `child`'s entry answers a commit under
    /// `c`: its Measure bit is clear and `c` is its committed constraints.
    fn hit(&mut self, child: NodeId, c: Constraints) -> Option<Size> {
        if self.layout.all_miss || self.planted_never_hits() {
            return None;
        }
        let measure = LaneBits::from_bits(1 << MEASURE);
        let clean = self
            .table
            .node(child)
            .is_some_and(|node| !node.lanes().contains(measure));
        if !clean {
            return None;
        }
        let i = child.index() as usize;
        let committed = self.entries[i].committed?;
        if committed == c || self.planted_ignores_constraints() {
            return Some(rect_size(&self.rects[i]));
        }
        self.spare_hit(i, c)
    }

    #[cfg(feature = "mutants")]
    fn planted_never_hits(&self) -> bool {
        self.layout.planted(LayoutMutant::NeverHits)
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_never_hits(&self) -> bool {
        false
    }

    #[cfg(feature = "mutants")]
    fn planted_ignores_constraints(&self) -> bool {
        self.layout.planted(LayoutMutant::HitIgnoresConstraints)
    }

    #[cfg(not(feature = "mutants"))]
    const fn planted_ignores_constraints(&self) -> bool {
        false
    }

    /// [`LayoutMutant::CommitHitsPrevious`]: the spare answers a commit
    /// under its constraints, and takes the committed entry's place.
    #[cfg(feature = "mutants")]
    fn spare_hit(&mut self, i: usize, c: Constraints) -> Option<Size> {
        if !self.layout.planted(LayoutMutant::CommitHitsPrevious) {
            return None;
        }
        let (spare, size) = self.entries[i].spare.filter(|(spare, _)| *spare == c)?;
        let entry = &mut self.entries[i];
        entry.spare = entry.committed.map(|c| (c, rect_size(&self.rects[i])));
        entry.committed = Some(spare);
        self.rects[i][2] = size.width;
        self.rects[i][3] = size.height;
        Some(size)
    }

    #[cfg(not(feature = "mutants"))]
    #[allow(clippy::unnecessary_wraps)]
    fn spare_hit(&mut self, _i: usize, _c: Constraints) -> Option<Size> {
        None
    }

    /// Keep the commit being replaced as the spare
    /// ([`LayoutMutant::CommitHitsPrevious`]).
    #[cfg(feature = "mutants")]
    fn keep_spare(&mut self, i: usize) {
        if self.layout.planted(LayoutMutant::CommitHitsPrevious) {
            let entry = &mut self.entries[i];
            entry.spare = entry.committed.map(|c| (c, rect_size(&self.rects[i])));
        }
    }

    #[cfg(not(feature = "mutants"))]
    fn keep_spare(&mut self, _i: usize) {}
}

/// Commit `child` under `c` (on the grid) in its parent's run: its
/// committed size when its entry answers, a run otherwise.
///
/// # Panics
///
/// When this outermost run committed `child` already: a parent measures
/// each child once a run.
pub(crate) fn commit(
    nest: &mut Nest<'_>,
    queue: &mut Queue,
    child: NodeId,
    c: Constraints,
) -> Size {
    let i = child.index() as usize;
    let run = nest.layout.run;
    assert!(
        nest.entries[i].run != run,
        "{child:?} was measured twice in one run of its parent: a parent measures each child \
         once a run, since a second commit could truncate the first one's reads"
    );
    nest.entries[i].run = run;
    if let Some(size) = nest.hit(child, c) {
        nest.visits.layout_hit();
        return size;
    }
    self::run(nest, queue, child, c)
}

/// Run `node`'s measure under `c` at `nest`'s level and commit it: the
/// entry, the size (clamped and rounded), the unmeasured children, and the
/// read list (deferred).
///
/// # Panics
///
/// Past [`MAX_NESTING`] levels.
pub(crate) fn run(nest: &mut Nest<'_>, queue: &mut Queue, node: NodeId, c: Constraints) -> Size {
    let level = nest.level;
    assert!(
        level < MAX_NESTING,
        "layout nests {level} runs deep at {node:?}, past the cap of {MAX_NESTING} levels: a \
         tree this deep cannot lay out"
    );
    let i = node.index() as usize;
    nest.layout.touch(nest.entries, nest.rects, node);
    let (rows, states, edges, levels, bodies) =
        (nest.rows, nest.states, nest.edges, nest.levels, nest.bodies);
    let log = &levels[level];
    log.reset();
    let prev = edges.fwd(node, MEASURE);
    let body = bodies[i].as_deref().expect("a mounted node has its body");
    nest.visits.node(MEASURE);
    let raw = body.measure(
        &Rd::new(rows, states, prev, log, node),
        &mut MeasureCx {
            node,
            constraints: c,
            queue,
            nest: nest.deeper(),
        },
    );
    unmeasure_unvisited(nest, node);
    debug_assert!(
        !raw.width.is_nan() && !raw.height.is_nan() && c.constrain(raw).is_finite(),
        "{node:?} measured {raw:?} under {c:?}: a size must be finite (a release build takes \
         the constraints' min)"
    );
    let size = fit(raw, c, nest.layout.scale);
    nest.keep_spare(i);
    nest.entries[i].committed = Some(c);
    nest.entries[i].run = nest.layout.run;
    nest.rects[i][2] = size.width;
    nest.rects[i][3] = size.height;
    let keep = log.cursor.get();
    if log.diverged.get() || keep as usize != prev.len() {
        nest.layout.defer(node, keep, &log.tail.borrow());
    }
    size
}

/// After `parent`'s run: each child it did not commit, and was committed,
/// is unmeasured with its subtree (entry cleared, size 0), so the subtree
/// paints nothing and never climbs. Offsets stay: Place leaves an
/// unmeasured child where it was, so showing it again moves nothing that
/// did not move. O(the children), and the subtree once.
fn unmeasure_unvisited(nest: &mut Nest<'_>, parent: NodeId) {
    let table = nest.table;
    let Some(children) = table.children(parent) else {
        return;
    };
    let run = nest.layout.run;
    for child in children {
        let entry = nest.entries[child.index() as usize];
        if entry.run == run || entry.committed.is_none() {
            continue;
        }
        for node in table.preorder(child).into_iter().flatten() {
            let i = node.index() as usize;
            if nest.entries[i].committed.is_none() {
                continue;
            }
            nest.layout.touch(nest.entries, nest.rects, node);
            nest.entries[i].committed = None;
            nest.rects[i][2] = 0.0;
            nest.rects[i][3] = 0.0;
        }
    }
}
