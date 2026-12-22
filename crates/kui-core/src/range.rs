//! Series ranges on the app side: points a node's `Props` body writes
//! whole, held on the drawing thread and drawn under the node's plot row.
//!
//! A node draws a series inside a **plot row**: one of its own rows, a
//! clip row that holds the plot's box and the map from data to screen
//! ([`crate::phase::PropsCx::set_plot`]). Its points go up with
//! [`crate::phase::PropsCx::set_points`], which says what the range should
//! hold, not what to add: `Props` runs again on full frames and whole
//! passes, so a call with the revision already sent writes nothing, and
//! a full frame writes every range whole.
//!
//! kui-core keeps no copy of the points: the body still holds what it
//! last sent. The table keeps each range's id, revision and plot row, and
//! each plot row's base. A range is made on first use and freed when its
//! node unmounts.

use std::ops::Range;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_records::{
    FrameDelta, Paint, PropId, RANGE_MAX_POINTS, RangeId, RowIndex, RowKind, RowLocal,
    SeriesDrawRec,
};

use crate::node::{NodeId, NodeRows};
use crate::paint::{Painter, Stroke};

/// A revision of a series' points. Revisions come from one process-wide
/// counter, so two buffers never share one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Revision(u64);

impl Revision {
    /// No revision: what a range holds after a broken rule emptied it.
    /// [`Self::next`] never returns it.
    pub(crate) const NONE: Self = Self(0);

    /// A revision no earlier call returned.
    pub fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// The points a series hands to [`crate::phase::PropsCx::set_points`]: x
/// and y after the plot's base is taken off, the base, and their revision.
#[derive(Debug, Clone, Copy)]
pub struct Points<'a> {
    /// The points, in data units less the base.
    pub points: &'a [[f32; 2]],
    /// The base taken off them: the plot's ([`PlotMap::base`]).
    pub base: [f32; 2],
    /// Their revision: a new one each time the points change.
    pub revision: Revision,
}

/// A plot: its box in the node's units, the base its series' points are
/// taken off, and the data ranges the box shows. y grows upward.
#[derive(Debug, Clone, PartialEq)]
pub struct PlotMap {
    /// The plot's box, `[x0, y0, x1, y1]` in the node's units.
    pub rect: [f32; 4],
    /// The base, in data units: a value an `f32` holds exactly.
    pub base: [f32; 2],
    /// The data x at the box's left and right edges.
    pub x: Range<f64>,
    /// The data y at the box's bottom and top edges.
    pub y: Range<f64>,
}

impl PlotMap {
    /// The affine from points (data less the base) to the node's units,
    /// worked in `f64`; `None` when the box or a data range is empty.
    pub fn affine(&self) -> Option<[[f32; 2]; 3]> {
        let [x0, y0, x1, y1] = self.rect.map(f64::from);
        let (dx, dy) = (self.x.end - self.x.start, self.y.end - self.y.start);
        if !(x0 < x1 && y0 < y1 && dx > 0.0 && dy > 0.0) {
            return None;
        }
        let kx = (x1 - x0) / dx;
        let ky = (y1 - y0) / dy;
        let tx = x0 + (f64::from(self.base[0]) - self.x.start) * kx;
        let ty = y1 - (f64::from(self.base[1]) - self.y.start) * ky;
        let affine = [[kx as f32, 0.0], [0.0, -ky as f32], [tx as f32, ty as f32]];
        affine
            .iter()
            .flatten()
            .all(|v| v.is_finite())
            .then_some(affine)
    }

    /// The plot row: a clip row with the box and the affine under
    /// `parent`, or no area and opacity 0 when the plot is empty, so its
    /// series draw nothing.
    pub(crate) fn row(&self, parent: Option<RowIndex>) -> RowLocal {
        let row = RowLocal::new(parent, RowKind::Clip);
        match self.affine() {
            Some(affine) => {
                let mut row = row.with_affine(affine);
                row.params = self.rect;
                row
            }
            None => {
                let mut row = row;
                row.opacity = 0.0;
                row
            }
        }
    }
}

/// A plot as Paint draws its series: the node's row that
/// [`crate::phase::PropsCx::set_plot`] sets, and the plot's box, the map's
/// [`PlotMap::rect`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Plot {
    /// The node's row `row`, as `set_plot` takes it.
    pub row: usize,
    /// The plot's box, `[x0, y0, x1, y1]` in the node's units.
    pub rect: [f32; 4],
}

/// An area series: filled between its points and `baseline`, in `fill`,
/// with a line along the points on top or not (one record, one blend).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Area {
    /// The y the fill reaches, in data units.
    pub baseline: f32,
    /// The fill's colour.
    pub fill: Paint,
    /// The line drawn along the points, over the fill.
    pub line: Option<(Stroke, Paint)>,
}

impl Area {
    /// A flat fill down (or up) to `baseline`, with no line.
    #[must_use]
    pub const fn new(baseline: f32, fill: Paint) -> Self {
        Self {
            baseline,
            fill,
            line: None,
        }
    }

    /// The area with a line along its points in `stroke` and `paint`.
    #[must_use]
    pub const fn line(mut self, stroke: Stroke, paint: Paint) -> Self {
        self.line = Some((stroke, paint));
        self
    }
}

/// Counters of the range table.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RangeStats {
    /// Whole range writes sent.
    pub writes: u64,
    /// Point bytes sent.
    pub point_bytes: u64,
    /// Calls with a revision already sent: nothing written.
    pub unchanged: u64,
    /// Calls that broke a rule (no plot row, a second plot row, another
    /// base, a row the node does not own): nothing written. A debug build
    /// panics instead.
    pub misuse: u64,
    /// Ranges live now.
    pub live: u64,
    /// Frames that looked at the table: zero in a window that never held a
    /// range or plot row, as a frame with none pays one flag test.
    pub flushes: u64,
    /// Range lookups from Paint, one a series drawn: a window that draws
    /// no series makes none.
    pub paint_lookups: u64,
    /// Checks that found a series too dense for its pixel columns:
    /// [`SeriesDrawRec::COLUMN_SEGMENTS`] of its points in a row lie within
    /// one column's reach (the line's width plus 4 pixels, as its last
    /// Paint drew it), so a column may stop reading before the last
    /// segments it needs and draw without their ink (F-1300 is the fix).
    /// A new width, new points and a new x scale of its plot each ask for
    /// the check, which runs once the frame's Props are done, on what the
    /// frame shows: the points and the scale as they are then, and only a
    /// series its node's last Paint drew. So a series thinned again in the
    /// frame that zooms out is judged on its new points, and a hidden one
    /// not at all. A debug build panics instead.
    pub dense: u64,
}

/// A rule a call broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Misuse {
    /// The node has no such row.
    NoRow,
    /// The row was never set as a plot.
    NoPlot,
    /// The range was written under another plot row the node still has.
    OtherPlot,
    /// The points' base is not the plot's.
    OtherBase,
    /// Its points pass [`RANGE_MAX_POINTS`].
    TooLong,
}

/// The node a range call comes from.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Owner {
    pub(crate) node: NodeId,
    /// Its rows now.
    pub(crate) rows: NodeRows,
    /// Whether it is in the overlay band: its range writes mark the band
    /// changed on the drawing thread.
    pub(crate) in_band: bool,
}

/// No slot: the end of a node's chain, or a row with no plot.
const NONE: u32 = u32::MAX;

#[derive(Debug, Clone, Copy)]
struct PlotEntry {
    owner: NodeId,
    row: PropId,
    base: [f32; 2],
    /// The row last written, to write it only when it changes.
    written: RowLocal,
    /// [`RangeTable::fulls`] as of its last write.
    synced: u32,
    /// The owner's next plot, or [`NONE`].
    next: u32,
    /// The map's x scale: the node's units a data unit, 0 for an empty
    /// plot.
    kx: f32,
}

#[derive(Debug, Clone, Copy)]
struct Entry {
    owner: NodeId,
    slot: u8,
    id: RangeId,
    plot: PropId,
    revision: Revision,
    /// The base its points were last written with.
    base: [f32; 2],
    /// [`RangeTable::fulls`] as of its last write.
    synced: u32,
    /// The owner's next range, or [`NONE`].
    next: u32,
    /// A debug build's checksum of the points last sent, to catch a
    /// revision reused for other points.
    #[cfg(debug_assertions)]
    checksum: u64,
    /// The narrowest x extent, in data units, of
    /// [`SeriesDrawRec::COLUMN_SEGMENTS`] points in a row of the points
    /// last sent (infinite with fewer), worked out at each write.
    span: f32,
    /// The reach of one of the series' pixel columns, in the node's units,
    /// as the last Paint that drew it did: the line's width plus 4 pixels,
    /// over the window's scale. 0 before one, and once
    /// [`RangeTable::check_suspects`] found that the node no longer draws
    /// it. A Paint that stops drawing the series leaves it as it was, so
    /// that check asks the painter before it reports.
    reach: f32,
    /// What last left the series too dense by the three values above, this
    /// frame: its slot is then in [`RangeTable::suspects`], and the frame's
    /// flush judges it.
    suspect: Option<Cause>,
}

/// What left a series too dense for its pixel columns. The flush reports it
/// after the call that did it has returned, so the message names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Cause {
    /// [`RangeTable::set_plot`], with no write after it.
    Rescaled,
    /// [`RangeTable::set_points`].
    Written,
    /// [`RangeTable::paint_id`].
    Painted,
}

impl Cause {
    const fn text(self) -> &'static str {
        match self {
            Self::Rescaled => {
                "its plot's x scale changed this frame, and its Props sent no new points for it"
            }
            Self::Written => "its Props sent these points this frame",
            Self::Painted => "its Paint drew it this frame",
        }
    }
}

/// Whether a series is too dense for its pixel columns: `span`, the
/// narrowest extent of [`SeriesDrawRec::COLUMN_SEGMENTS`] of its points in
/// a row, mapped by its plot's x scale `kx`, is under one column's `reach`.
/// Within a pixel of where the columns fall, it may say so of a series
/// whose columns all just fit; a series thinned to 4 points a pixel is far
/// from it.
#[inline]
fn too_dense(span: f32, kx: f32, reach: f32) -> bool {
    kx > 0.0 && reach > 0.0 && span * kx < reach
}

/// A node's first range and first plot, or [`NONE`].
#[derive(Debug, Clone, Copy)]
struct Heads {
    entries: u32,
    plots: u32,
}

const NO_HEADS: Heads = Heads {
    entries: NONE,
    plots: NONE,
};

/// Items at stable slots: a slot keeps its item until it is removed, and
/// a removed slot is reused.
#[derive(Debug)]
struct Slots<T> {
    items: Vec<Option<T>>,
    vacant: Vec<u32>,
    live: usize,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Self {
            items: Vec::new(),
            vacant: Vec::new(),
            live: 0,
        }
    }
}

impl<T> Slots<T> {
    fn insert(&mut self, item: T) -> u32 {
        self.live += 1;
        if let Some(at) = self.vacant.pop() {
            self.items[at as usize] = Some(item);
            at
        } else {
            self.items.push(Some(item));
            (self.items.len() - 1) as u32
        }
    }

    fn remove(&mut self, at: u32) -> T {
        let item = self.items[at as usize].take().expect("a live slot");
        self.vacant.push(at);
        self.live -= 1;
        item
    }

    fn get(&self, at: u32) -> &T {
        self.items[at as usize].as_ref().expect("a live slot")
    }

    fn get_mut(&mut self, at: u32) -> &mut T {
        self.items[at as usize].as_mut().expect("a live slot")
    }
}

/// Every live range and plot of a window. Each node's ranges and plots
/// are chained from its entry in a table by node index, and each plot is
/// found by its row's index, so a call finds its range and plot row in a
/// few steps whatever the window holds, and an unmount finds a node's in
/// one.
#[derive(Debug, Default)]
pub(crate) struct RangeTable {
    entries: Slots<Entry>,
    plots: Slots<PlotEntry>,
    /// By node index: the node's first range and plot.
    heads: Vec<Heads>,
    /// By row index: the plot's slot, or [`NONE`].
    plot_at: Vec<u32>,
    /// Range indexes free for reuse, with the generation last used.
    free: Vec<RangeId>,
    /// The next index never used.
    next_index: u32,
    /// Ranges freed by an unmount, owed to the next delta.
    owed: Vec<RangeId>,
    /// Full frames finished (wrapping). A full frame's drawing thread holds
    /// only what that frame wrote, so a range or plot row last written
    /// before the latest full frame (its `synced` behind) is gone there: its
    /// next call writes it again, though its revision or map is unchanged.
    /// A full frame pays one increment for it; an incremental frame no scan,
    /// only one compare in each call beside the revision's or map's.
    fulls: u32,
    /// Whether the table holds a range, a plot row or an owed free: set by
    /// each push, worked out again after the frees. Every frame hook tests
    /// this one flag, so a window with no chart pays one load and branch.
    occupied: bool,
    /// The slots of the ranges with an [`Entry::suspect`] this frame,
    /// emptied by the flush that judges them. An unmount may free a listed
    /// slot, and a new range take it and be listed too: a slot may be
    /// listed twice, and `suspect` decides. Its room is kept, so a frame
    /// that lists one pays no allocation past the first.
    suspects: Vec<u32>,
    stats: RangeStats,
}

impl RangeTable {
    /// Whether the table holds nothing: no range, plot row or owed free.
    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        debug_assert_eq!(
            self.occupied,
            !(self.entries.live == 0 && self.plots.live == 0 && self.owed.is_empty()),
            "the occupied flag follows the lists"
        );
        !self.occupied
    }

    /// The counters, with the gauges read now.
    pub(crate) fn stats(&self) -> RangeStats {
        RangeStats {
            live: self.entries.live as u64,
            ..self.stats
        }
    }

    /// List the range at slot `at` for the flush's density check: its span,
    /// its plot's x scale and its reach, as `cause` just left them, are
    /// [`too_dense`]. Each of the three has one writer, and each writer
    /// tests all three after it writes, so a range the frame leaves too
    /// dense is always listed.
    #[cold]
    #[inline(never)]
    fn suspect(&mut self, at: u32, cause: Cause) {
        if self.entries.get_mut(at).suspect.replace(cause).is_none() {
            self.suspects.push(at);
        }
    }

    /// Count `entry`'s range as too dense for its pixel columns; a debug
    /// build panics. `extent`: its [`Entry::span`] in the node's units.
    fn report_dense(&mut self, entry: &Entry, cause: Cause, extent: f32) {
        self.stats.dense += 1;
        #[allow(
            clippy::manual_assert,
            reason = "it panics only in a debug build; a release build counts"
        )]
        if cfg!(debug_assertions) {
            let Entry {
                owner, slot, reach, ..
            } = *entry;
            panic!(
                "{owner:?}'s series range {slot} is too dense for its pixel columns ({}): \
                 {} of its points in a row lie within {extent:.3} of the node's units, under \
                 the {reach:.3} one column reaches, so a column may stop reading before the \
                 segments it needs; thin the points (to 4 a pixel, say)",
                cause.text(),
                SeriesDrawRec::COLUMN_SEGMENTS
            );
        }
    }

    /// Count a broken rule: a debug build panics.
    pub(crate) fn misuse(&mut self, node: NodeId, misuse: Misuse) {
        self.stats.misuse += 1;
        #[allow(
            clippy::manual_assert,
            reason = "it panics only in a debug build; a release build counts"
        )]
        if cfg!(debug_assertions) {
            panic!("{node:?} breaks a series range rule: {misuse:?}");
        }
    }

    fn heads(&self, node: NodeId) -> Heads {
        self.heads
            .get(node.index() as usize)
            .copied()
            .unwrap_or(NO_HEADS)
    }

    fn heads_mut(&mut self, node: NodeId) -> &mut Heads {
        let i = node.index() as usize;
        if i >= self.heads.len() {
            self.heads.resize(i + 1, NO_HEADS);
        }
        &mut self.heads[i]
    }

    /// The slot of `owner`'s range `slot`.
    fn find_entry(&self, owner: NodeId, slot: u8) -> Option<u32> {
        let mut at = self.heads(owner).entries;
        while at != NONE {
            let entry = self.entries.get(at);
            if entry.owner == owner && entry.slot == slot {
                return Some(at);
            }
            at = entry.next;
        }
        None
    }

    /// The slot of the plot at `row`, whoever owns it. The whole id is
    /// compared, not only its index: a node given its own row block back
    /// at a newer generation (rows 2 -> 3 -> 2 while its Props skipped the
    /// plot) still has its old plot under that index, and must make a new
    /// one.
    fn find_plot(&self, row: PropId) -> Option<u32> {
        let at = self
            .plot_at
            .get(row.index() as usize)
            .copied()
            .unwrap_or(NONE);
        (at != NONE && self.plots.get(at).row == row).then_some(at)
    }

    /// Add `plot` to its owner's chain and to the row table.
    fn add_plot(&mut self, plot: PlotEntry) {
        let (owner, row) = (plot.owner, plot.row);
        let at = self.plots.insert(PlotEntry {
            next: self.heads(owner).plots,
            ..plot
        });
        self.heads_mut(owner).plots = at;
        self.occupied = true;
        let i = row.index() as usize;
        if i >= self.plot_at.len() {
            self.plot_at.resize(i + 1, NONE);
        }
        self.plot_at[i] = at;
    }

    /// Take the plot at slot `at` off the row table, unless the row's
    /// index already names a newer plot (a row id of a later generation,
    /// set while an older plot under the same index was still kept).
    fn unmap_plot(&mut self, row: PropId, at: u32) {
        let i = row.index() as usize;
        if self.plot_at[i] == at {
            self.plot_at[i] = NONE;
        }
    }

    /// Drop the plots of `owner` that `keep` refuses, from its chain and
    /// the row table.
    fn drop_plots(&mut self, owner: NodeId, keep: impl Fn(&PlotEntry) -> bool) {
        let mut prev = NONE;
        let mut at = self.heads(owner).plots;
        while at != NONE {
            let plot = *self.plots.get(at);
            if keep(&plot) {
                prev = at;
            } else {
                if prev == NONE {
                    self.heads_mut(owner).plots = plot.next;
                } else {
                    self.plots.get_mut(prev).next = plot.next;
                }
                self.plots.remove(at);
                self.unmap_plot(plot.row, at);
            }
            at = plot.next;
        }
    }

    /// Note `owner`'s plot row `row` with `map`; returns the row and
    /// whether it changed since the last call (or is new). `own` is the
    /// node's rows now: a plot row it no longer has (a new block) is
    /// forgotten. `full`: the call is in a full frame.
    pub(crate) fn set_plot(
        &mut self,
        owner: NodeId,
        own: NodeRows,
        row: PropId,
        map: &PlotMap,
        parent: Option<RowIndex>,
        full: bool,
    ) -> (RowLocal, bool) {
        let local = map.row(parent);
        let (fulls, synced) = (self.fulls, self.fulls.wrapping_add(u32::from(full)));
        let kx = map.affine().map_or(0.0, |affine| affine[0][0]);
        let fresh = PlotEntry {
            owner,
            row,
            base: map.base,
            written: local,
            synced,
            next: NONE,
            kx,
        };
        // Whether the x scale changed (or the plot is new): its series'
        // density is tested again.
        let mut rescaled = true;
        let changed = match self.find_plot(row) {
            Some(at) if self.plots.get(at).owner == owner => {
                let plot = self.plots.get_mut(at);
                plot.base = map.base;
                rescaled = plot.kx.to_bits() != kx.to_bits();
                plot.kx = kx;
                let changed = plot.synced != fulls || plot.written != local;
                plot.written = local;
                plot.synced = synced;
                changed
            }
            Some(at) => {
                // Cannot be reached: one row id (its index and generation)
                // is never owned by two nodes, as a reused index takes a
                // new generation and an unmount forgets its owner's plots.
                // Were it reached, the id would be another node's: a new
                // plot in a release build.
                let old = self.plots.get(at).owner;
                debug_assert_eq!(old, owner, "plot row {row:?} has two owners");
                self.drop_plots(old, |plot| plot.row != row);
                self.add_plot(fresh);
                true
            }
            None => {
                self.drop_plots(owner, |plot| own.iter().any(|id| id == plot.row));
                self.add_plot(fresh);
                true
            }
        };
        if rescaled {
            // Listed, not reported: the same Props run may still send the
            // plot's series new points, thinned for the new scale
            // ([`Self::set_points`] comes after `set_plot`, and reads the
            // scale from it), and the old points under the new scale are
            // then never drawn.
            let mut at = self.heads(owner).entries;
            while at != NONE {
                let entry = self.entries.get(at);
                let next = entry.next;
                if entry.plot == row && too_dense(entry.span, kx, entry.reach) {
                    self.suspect(at, Cause::Rescaled);
                }
                at = next;
            }
        }
        (local, changed)
    }

    /// Write `owner`'s range `slot` under the plot row `plot`: whole when
    /// its revision or base is new, its plot row moved (the node's rows
    /// were given a new block) or `full`, else nothing. The plot row is
    /// written again first when a full frame left it behind. Returns
    /// whether it wrote, or the rule broken.
    pub(crate) fn set_points(
        &mut self,
        delta: &mut FrameDelta,
        owner: Owner,
        plot: PropId,
        slot: u8,
        points: &Points<'_>,
        full: bool,
    ) -> Result<bool, Misuse> {
        let Owner {
            node: owner,
            rows: own,
            in_band,
        } = owner;
        let synced = self.fulls.wrapping_add(u32::from(full));
        let Some(plot_at) = self
            .find_plot(plot)
            .filter(|&at| self.plots.get(at).owner == owner)
        else {
            return Err(Misuse::NoPlot);
        };
        let plot_entry = self.plots.get_mut(plot_at);
        if plot_entry.synced != synced {
            // A full frame the node skipped left its plot row behind, and a
            // body that writes the row only on a full frame or a new map
            // would not write it again: the range, or the empty range a
            // broken rule writes, would name a row the drawing thread no
            // longer holds.
            delta.write_row(plot_entry.row, plot_entry.written);
            plot_entry.synced = synced;
        }
        if plot_entry.base != points.base {
            return Err(Misuse::OtherBase);
        }
        let base_y = plot_entry.base[1];
        let kx = plot_entry.kx;
        if points.points.len() > RANGE_MAX_POINTS as usize {
            return Err(Misuse::TooLong);
        }
        let at = match self.find_entry(owner, slot) {
            Some(at) => {
                let entry = *self.entries.get(at);
                let moved = entry.plot != plot;
                if moved && own.iter().any(|id| id == entry.plot) {
                    return Err(Misuse::OtherPlot);
                }
                // Written since the latest full frame: still on the drawing
                // thread.
                let held = entry.synced == self.fulls;
                let same = entry.revision == points.revision && entry.base == points.base;
                if !(full || moved) && held && same {
                    #[cfg(debug_assertions)]
                    assert_eq!(
                        entry.checksum,
                        checksum(points.points),
                        "{owner:?} sends other points under revision {:?}",
                        points.revision
                    );
                    self.stats.unchanged += 1;
                    return Ok(false);
                }
                at
            }
            None => {
                let id = self.make_id();
                let at = self.entries.insert(Entry {
                    owner,
                    slot,
                    id,
                    plot,
                    revision: points.revision,
                    base: points.base,
                    synced: self.fulls,
                    next: self.heads(owner).entries,
                    #[cfg(debug_assertions)]
                    checksum: 0,
                    span: f32::INFINITY,
                    reach: 0.0,
                    suspect: None,
                });
                self.heads_mut(owner).entries = at;
                self.occupied = true;
                at
            }
        };
        debug_assert!(
            points
                .points
                .windows(2)
                .all(|w| w[1][0] >= w[0][0] || w[0][0].is_nan() || w[1][0].is_nan()),
            "{owner:?} sends series points whose x goes backwards"
        );
        let entry = self.entries.get_mut(at);
        delta
            .write_range(entry.id, plot, base_y, points.points, in_band)
            .expect("a count within RANGE_MAX_POINTS");
        entry.plot = plot;
        entry.revision = points.revision;
        entry.base = points.base;
        entry.synced = synced;
        entry.span = narrowest(points.points);
        #[cfg(debug_assertions)]
        {
            entry.checksum = checksum(points.points);
        }
        if too_dense(entry.span, kx, entry.reach) {
            self.suspect(at, Cause::Written);
        }
        self.stats.writes += 1;
        self.stats.point_bytes += size_of_val(points.points) as u64;
        Ok(true)
    }

    /// Empty `owner`'s range `slot`, if it has one, after a broken rule: it
    /// is written with no points, and its revision forgotten, so the next
    /// call that keeps the rules writes it whole.
    pub(crate) fn blank(&mut self, delta: &mut FrameDelta, owner: Owner, slot: u8) {
        let Some(at) = self.find_entry(owner.node, slot) else {
            return;
        };
        let entry = self.entries.get_mut(at);
        if entry.revision == Revision::NONE {
            return;
        }
        delta
            .write_range(entry.id, entry.plot, 0.0, &[], owner.in_band)
            .expect("no points fit");
        entry.revision = Revision::NONE;
        entry.span = f32::INFINITY;
        self.stats.writes += 1;
    }

    /// The id of `owner`'s range `slot`, for a series Paint draws under
    /// the plot row `plot`: made now when Props has not made it yet (a
    /// chart's first frame paints before its Props), with no points, so it
    /// draws nothing until [`Self::set_points`] writes it. `own` is the
    /// node's rows now. `None`, counted as [`Misuse::OtherPlot`], when the
    /// range was made under another plot row the node still has: one range
    /// draws under one plot row, whichever of Paint and Props made it. A
    /// row the node no longer has (its rows were given a new block, and
    /// Paint runs before Props writes the range again) breaks no rule.
    /// `counted`: not a test's re-check, which counts nothing. A re-check
    /// still makes the range when it is missing. `reach`: one of the
    /// series' pixel columns' reach as this Paint draws it, in the node's
    /// units (the line's width plus 4 pixels, over the window's scale),
    /// kept for the density check ([`RangeStats::dense`]). Paint runs
    /// before Props, which may send points thinned for a wider line, or
    /// for a series shown again, so points too dense for it are listed
    /// here and judged by the frame's flush.
    pub(crate) fn paint_id(
        &mut self,
        owner: NodeId,
        own: NodeRows,
        slot: u8,
        plot: PropId,
        counted: bool,
        reach: f32,
    ) -> Option<RangeId> {
        if counted {
            self.stats.paint_lookups += 1;
        }
        if let Some(at) = self.find_entry(owner, slot) {
            let entry = self.entries.get_mut(at);
            if entry.plot != plot && own.iter().any(|id| id == entry.plot) {
                if counted {
                    self.misuse(owner, Misuse::OtherPlot);
                }
                return None;
            }
            let (id, span) = (entry.id, entry.span);
            if counted {
                entry.reach = reach;
                if span.is_finite() {
                    let kx = self.find_plot(plot).map_or(0.0, |at| self.plots.get(at).kx);
                    if too_dense(span, kx, reach) {
                        self.suspect(at, Cause::Painted);
                    }
                }
            }
            return Some(id);
        }
        let id = self.make_id();
        let at = self.entries.insert(Entry {
            owner,
            slot,
            id,
            plot,
            revision: Revision::NONE,
            base: [f32::NAN; 2],
            synced: self.fulls,
            next: self.heads(owner).entries,
            #[cfg(debug_assertions)]
            checksum: 0,
            span: f32::INFINITY,
            reach,
            suspect: None,
        });
        self.heads_mut(owner).entries = at;
        self.occupied = true;
        Some(id)
    }

    /// A range id never live before: a freed index at its next generation,
    /// else a new index.
    fn make_id(&mut self) -> RangeId {
        while let Some(old) = self.free.pop() {
            // An index whose generation reached `u32::MAX` is retired.
            if let Some(id) = old.reused() {
                return id;
            }
        }
        let index = self.next_index;
        self.next_index += 1;
        RangeId::new(index, 1).expect("fewer than 2^24 live ranges")
    }

    /// Forget the ranges and plots chained at `node`'s index: its ranges'
    /// frees are owed to the next delta, their indexes freed.
    fn forget(&mut self, node: NodeId) {
        let Some(heads) = self.heads.get_mut(node.index() as usize) else {
            return;
        };
        let Heads { entries, plots } = std::mem::replace(heads, NO_HEADS);
        let mut at = entries;
        while at != NONE {
            let entry = self.entries.remove(at);
            debug_assert_eq!(entry.owner.index(), node.index());
            self.owed.push(entry.id);
            self.free.push(entry.id);
            at = entry.next;
        }
        let mut at = plots;
        while at != NONE {
            let plot = self.plots.remove(at);
            debug_assert_eq!(plot.owner.index(), node.index());
            self.unmap_plot(plot.row, at);
            at = plot.next;
        }
    }

    /// Judge the density of the ranges in [`Self::suspects`] by what the
    /// frame shows ([`RangeStats::dense`]): the points and the plot's scale
    /// as they are after the frame's last Props, and whether `paint` holds
    /// a series run of the range from its node's last Paint. A node that
    /// stopped drawing the series keeps the range, its points and its
    /// reach, and no column reads it. The painter's records are read only
    /// for a range about to be reported.
    #[cold]
    #[inline(never)]
    fn check_suspects(&mut self, paint: &Painter) {
        let mut listed = std::mem::take(&mut self.suspects);
        for &at in &listed {
            // A slot freed by an unmount since, or judged already: nothing.
            let Some(entry) = self.entries.items[at as usize].as_mut() else {
                continue;
            };
            let Some(cause) = entry.suspect.take() else {
                continue;
            };
            let entry = *entry;
            let kx = self
                .find_plot(entry.plot)
                .map(|at| self.plots.get(at))
                .filter(|plot| plot.owner == entry.owner)
                .map_or(0.0, |plot| plot.kx);
            if !too_dense(entry.span, kx, entry.reach) {
                continue;
            }
            if paint.draws_range(entry.owner, entry.id.index()) {
                self.report_dense(&entry, cause, entry.span * kx);
            } else {
                // Until a Paint draws it again: a hidden series on a live
                // feed is not listed at every write.
                self.entries.get_mut(at).reach = 0.0;
            }
        }
        listed.clear();
        self.suspects = listed;
    }

    /// The ranges and plots of the nodes in `gone`, just unmounted: their
    /// ranges' frees are owed to the next delta, their indexes freed. One
    /// load for each node with none.
    pub(crate) fn unmounted(&mut self, gone: &[NodeId]) {
        for &node in gone {
            self.forget(node);
        }
        self.occupied = !(self.entries.live == 0 && self.plots.live == 0 && self.owed.is_empty());
    }

    /// Write the owed frees into `delta`; returns whether it wrote any. A
    /// full frame drops every range on the drawing thread, so they are only
    /// forgotten then, and what it did not write falls behind
    /// ([`Self::fulls`]). Called on every frame while the table holds
    /// anything, it also takes the delta's range room
    /// ([`FrameDelta::take_range_room`]: one compare once taken), so a
    /// delta of a frame that writes no range can still fold a later one's.
    /// It first judges the density of the ranges this frame's Paint and
    /// Props listed ([`Self::check_suspects`]): a debug build panics on a
    /// drawn one that is too dense. So it is called after the frame's last
    /// Props and last Paint, with the painter that holds their records.
    pub(crate) fn flush(&mut self, delta: &mut FrameDelta, full: bool, paint: &Painter) -> bool {
        self.stats.flushes += 1;
        if !self.suspects.is_empty() {
            self.check_suspects(paint);
        }
        delta.take_range_room();
        if full {
            self.fulls = self.fulls.wrapping_add(1);
        }
        let wrote = !full && !self.owed.is_empty();
        if wrote {
            for &id in &self.owed {
                delta.free_range(id);
            }
        }
        self.owed.clear();
        self.occupied = !(self.entries.live == 0 && self.plots.live == 0);
        wrote
    }
}

/// A debug build's checksum of points: FNV-1a over one 64-bit word a
/// point, so a hover that runs a chart's body again stays cheap. Each step
/// is a bijection, so two lists of the same count that differ in one point
/// never match.
#[cfg(debug_assertions)]
fn checksum(points: &[[f32; 2]]) -> u64 {
    points.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &[x, y]| {
        let word = u64::from(x.to_bits()) | (u64::from(y.to_bits()) << 32);
        (hash ^ word).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The narrowest x extent of [`SeriesDrawRec::COLUMN_SEGMENTS`] points in
/// a row of `points` (a NaN x counts as no extent), or infinity with fewer.
/// One pass over the points from the cap's on, on 8 lanes the compiler can
/// keep in vector registers: a NaN compares false and is skipped, as
/// [`f32::min`] would skip it.
fn narrowest(points: &[[f32; 2]]) -> f32 {
    let k = SeriesDrawRec::COLUMN_SEGMENTS as usize;
    if points.len() < k {
        return f32::INFINITY;
    }
    let (first, last) = (&points[..=points.len() - k], &points[k - 1..]);
    let mut lanes = [f32::INFINITY; 8];
    let (firsts, lasts) = (first.chunks_exact(8), last.chunks_exact(8));
    let (first_rest, last_rest) = (firsts.remainder(), lasts.remainder());
    for (a, e) in firsts.zip(lasts) {
        for lane in 0..8 {
            let d = e[lane][0] - a[lane][0];
            if d < lanes[lane] {
                lanes[lane] = d;
            }
        }
    }
    for (a, e) in first_rest.iter().zip(last_rest) {
        let d = e[0] - a[0];
        if d < lanes[0] {
            lanes[0] = d;
        }
    }
    lanes.into_iter().fold(f32::INFINITY, f32::min)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The narrowest extent by a plain scan, with [`f32::min`] skipping NaN.
    fn plain(points: &[[f32; 2]]) -> f32 {
        let k = SeriesDrawRec::COLUMN_SEGMENTS as usize;
        points
            .windows(k)
            .map(|run| run[k - 1][0] - run[0][0])
            .fold(f32::INFINITY, f32::min)
    }

    /// Uneven points, `n` of them, their tightest run of the cap's count
    /// ending at point `tight` (or none tighter than the rest).
    fn uneven(n: usize, seed: u64, tight: Option<usize>) -> Vec<[f32; 2]> {
        let mut state = seed;
        let mut x = 0.0f32;
        (0..n)
            .map(|i| {
                state = state
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let k = SeriesDrawRec::COLUMN_SEGMENTS as usize;
                let close = tight.is_some_and(|end| i + k > end && i <= end);
                x += if close {
                    0.0001
                } else {
                    0.5 + (state >> 40) as f32 / (1u64 << 24) as f32
                };
                [x, 0.0]
            })
            .collect()
    }

    /// Every lane, the remainder and each end against the plain scan, at
    /// counts around the cap and past it, with the tightest run at the
    /// start, the end, inside the last eight, or nowhere in particular.
    #[test]
    fn narrowest_finds_the_tightest_run() {
        let k = SeriesDrawRec::COLUMN_SEGMENTS as usize;
        assert_eq!(narrowest(&uneven(k - 1, 1, None)), f32::INFINITY);
        for n in [k, k + 1, k + 7, k + 8, k + 9, k + 100, 3 * k + 5] {
            for (seed, tight) in [
                (2, None),
                (3, Some(k - 1)),
                (4, Some(n - 1)),
                (5, Some(n - 4)),
                (6, Some(n / 2)),
            ] {
                let points = uneven(n, seed + n as u64, tight.filter(|&end| end >= k - 1));
                assert_eq!(
                    narrowest(&points).to_bits(),
                    plain(&points).to_bits(),
                    "{n} points, tightest run ending at {tight:?}"
                );
            }
        }
        // A NaN x is no extent, as f32::min takes it.
        let mut points = uneven(k + 20, 7, Some(k + 10));
        points[k + 3][0] = f32::NAN;
        assert_eq!(narrowest(&points).to_bits(), plain(&points).to_bits());
    }
}
