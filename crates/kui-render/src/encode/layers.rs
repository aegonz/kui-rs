//! Draw-order layers, cached between frames.
//!
//! **Containers.** Every Affine, Scroll or Clip row is a container; a row's
//! container is the nearest such row at or above it, or the root ([`ROOT`]:
//! device pixels). A run's **footprint** is its bounds mapped into its
//! container's units, grown by its device-pixel pad (in the container's
//! units at its smallest scale). A scroll or a pan of a container changes
//! its own local affine only, so no footprint inside it changes.
//!
//! **Groups.** The painter list is cut into groups: each maximal stretch of
//! runs that share a container is a group, nested in the group of the
//! container above it. A group's entries are its runs and its child groups,
//! in painter's order; each group keeps their footprints in a
//! [`BoundsTree`]. A child group's entry footprint is where its viewport
//! lets content draw when it has one (the viewport's device clip box mapped
//! back, so scrolling it moves nothing), else the union of its content
//! mapped into the parent's units. An effect barrier closes
//! every group and starts a new epoch: layering starts over after it.
//!
//! **Layers.** Within a group, an entry's layer offset is the most, over
//! earlier entries whose footprints overlap its own, of what each demands,
//! and at least 0. A run demands `layer(e) + [kind(e) != kind(r)]` of a
//! later run: runs of one kind that overlap share a layer, because the
//! order list keeps their order inside one draw. A child group is layered
//! on its own and placed at the least base offset that keeps every pair of
//! its runs and an earlier entry's runs in order, through per-kind profiles
//! (the highest and lowest layer of each kind inside it). A run's absolute
//! layer is its offset plus its groups' bases.
//!
//! **Exact runs.** Footprints are padded and closed, so rows that touch
//! overlap. A run of snapped plain quads on a row of whole quarter turns,
//! each record at least a device pixel across ([`exact_run`]), draws only
//! inside its bounds with each corner snapped to a whole pixel, and two
//! such runs of one row that share an edge compute it with the same
//! expression. So two exact runs of one row overlap for draw order only if
//! their bounds' interiors do (an open test); every other pair keeps the
//! padded test. A flush list then layers as one with gaps between its rows.
//! The passes read an entry's exactness with its slot, once, and a
//! candidate's only when the entry is exact.
//!
//! **Caching.** A run's footprint, exactness and layer offset live in its
//! `RunInfo` and are computed again only when the run is new, its shape
//! (bounds, row, pad, kind, run flags, one record or more) changed, it
//! moved in painter's order, its row's container geometry or device scales
//! changed (a turn off the axes zeroes them), or its group is not the one
//! its offset was computed in. Such runs are seeds: each is layered again,
//! and so is every later entry overlapping its old or new footprint, and
//! every entry overlapping a footprint that was vacated; an entry whose
//! offset changes sends its later overlapping entries round again in turn.
//! When a quarter of a group's entries are seeds the group is layered
//! whole.
//! Theme, scroll and tick frames compute nothing.
//!
//! **Cuts.** A structural change (runs added, removed or reordered, a
//! row's container, an effect barrier or a run's kind changed) cuts the
//! groups again. A child group found again under its key, or in its place
//! in a parent whose entries are the same, carries its offset, entry
//! footprint and profile from the last cut, so it seeds its parent only
//! when they changed (F-764 A1). A group whose entries are the last cut's
//! group's, by identity and in order, with its runs clean, its children
//! carried and its container's entry unchanged, is kept whole: it takes
//! that group's tree and offsets and is not layered, unless a child's
//! change seeds it, when it takes an incremental visit (F-764 A2). The
//! absolute layers move with the store's splices of the painter list, and
//! only the groups the cut changed are rebased; a cut whose list the store
//! walked, or whose barriers changed, computes them whole (F-771 step 3).
//! The cut itself, the epochs' highest layers and the encoder's lists
//! still walk every entry. A frame whose changes overflow the store's
//! lists, or vacate more than the layering checks one by one, layers every
//! group whole.
//!
//! **Frames without a structural change.** Any other frame
//! is driven by what changed, and walks only what that touches: its seeds
//! come from the runs the store reshaped in place, the
//! runs of rows whose container geometry changed (through a row-to-runs
//! index built with the groups) and the child groups whose entry
//! changed; only groups with a seed or a changed container entry are
//! visited, found through a work list (a container's groups through a
//! chain, built in one walk on the first such update after a cut); only
//! offsets that changed, and every seed's, go back
//! into the caches; a group's kind profile is walked whole only when an
//! entry that held a kind's highest or lowest offset left it; and absolute
//! layers are written only where an offset or a group's base changed, the
//! groups whose base may have moved found from their parents.
//! What stays in proportion to what changed when rows move: `Containers::update`
//! reads only `rows.geom_touched()` (only the dirty root(s) on pure container
//! translations, or the dirty subtree(s) on linear/structural changes).

use kui_records::{RowIndex, RowKind, RowLocal, Run};

use crate::bounds_tree::{self, Bounds, BoundsTree, EMPTY};
use crate::kinds::DRAWN;
use crate::store::{
    BARRIER, NO_CONTAINER, PRun, PainterChanges, Rows, RunInfo, Window, compose, map_box, viewport,
};

mod patch;

pub use patch::{CutFallback, CutFallbacks};

const S: usize = DRAWN.len();
/// The container of rows under no Affine, Scroll or Clip row: device pixels.
pub(crate) const ROOT: u32 = u32::MAX;
/// No group: a root group's parent.
const NO_GROUP: u32 = u32::MAX;
/// A group a cut may carry from the last ([`Layering::carry`]) until the
/// matching decides.
const CANDIDATE: u32 = u32::MAX - 1;
/// No painter entry: the end of a row's list ([`Layering::row_entries`]).
const NO_ENTRY: u32 = u32::MAX;
/// A painter entry on no row list ([`Layering::row_of`]).
const NO_ROW: u32 = u32::MAX;
/// Marks a group in an entry word.
const GROUP: u32 = 1 << 31;
/// A profile slot with no run of that kind.
const NO_TOP: i32 = i32::MIN;
const NO_BOT: i32 = i32::MAX;
/// The longest container chain followed (as the row resolver's depth).
const MAX_DEPTH: usize = 64;
/// The depth field of a run's identity ([`run_id`]): past every group's.
const RUN_DEPTH: usize = 0x7f;
const _: () = assert!(MAX_DEPTH < RUN_DEPTH);
/// Entries of one segment, or child groups in a row, layered together
/// against one shared query.
const STRETCH: usize = 16;
/// A box for footprints that are not numbers: it overlaps everything.
const EVERYWHERE: Bounds = [-1.0e30, -1.0e30, 1.0e30, 1.0e30];

type Affine = [[f32; 2]; 3];
const IDENTITY: Affine = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];

/// A row's place among the containers.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RowGeom {
    /// Its container row, or [`ROOT`].
    container: u32,
    /// Its local units into its container's.
    to_container: Affine,
    /// For a container row: the container above it, or [`ROOT`].
    parent: u32,
    /// For a container row: its units into the parent's.
    to_parent: Affine,
    /// For a container row with a viewport: where its content can draw, in
    /// the parent's units ([`viewport_foot`]), its entry's footprint.
    viewport: Option<Bounds>,
    /// For a container row: one device pixel in its units (its smallest
    /// scale's inverse).
    px: f32,
    /// The device pixels one local unit spans along each local axis, under
    /// the row's resolved map (the one its records are drawn with) when
    /// that map is a whole number of quarter turns ([`on_axes`]); 0 when it
    /// is not, or is not finite. Only a row with both above 0 can hold
    /// exact runs ([`exact_run`]).
    scales: [f32; 2],
}

impl RowGeom {
    const NONE: Self = Self {
        container: ROOT,
        to_container: IDENTITY,
        parent: ROOT,
        to_parent: IDENTITY,
        viewport: None,
        px: 1.0,
        scales: [1.0, 1.0],
    };
}

/// Whether an affine's linear part is a whole number of quarter turns with
/// scales: exact zeros off its diagonal, or on it. Each output axis then
/// follows one input axis alone, through the same f32 expression for every
/// point, so its value is a monotone function of that input coordinate.
fn on_axes(affine: &Affine) -> bool {
    let [[a, b], [c, d], _] = *affine;
    (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0)
}

/// [`RowGeom::scales`] of a row drawn with `resolved`: on the axes, each
/// local axis's image is one device axis, so its length is the sum of its
/// entries' sizes.
fn device_scales(resolved: &Affine) -> [f32; 2] {
    let [[a, b], [c, d], _] = *resolved;
    let scales = [a.abs() + b.abs(), c.abs() + d.abs()];
    if on_axes(resolved) && scales.iter().all(|s| s.is_finite()) {
        scales
    } else {
        [0.0, 0.0]
    }
}

/// The device pixels each record of an exact run spans on each axis, at
/// least: past one pixel with a 64th of margin, so the quad shader never
/// takes its hairline branch (a quad that snaps to nothing keeps the pixel
/// its centre lies in, which can lie outside its snapped box). The margin
/// covers the f32 rounding of each corner's device position while that is
/// under a 128th of a pixel: at a scale that is not a power of two, up to
/// about 2^15 device pixels from the origin of the row's resolved map.
/// Past that, a record just over a pixel across can still snap to nothing,
/// and then share a pixel with the run beside it.
const EXACT_SPAN: f32 = 1.0 + 1.0 / 64.0;

/// Whether a run is exact: its records are snapped plain quads (the
/// recorder's [`Run::SNAPPED_PLAIN`]), its row's resolved map is on the
/// axes ([`RowGeom::scales`] above 0), and each record spans at least
/// [`EXACT_SPAN`] device pixels on each axis. Such a run's pixels lie
/// inside its bounds with each corner snapped to whole device pixels
/// (`quad.wgsl`'s snap), so two exact runs of one row whose bounds share
/// no interior point share no pixel: each edge they share is computed by
/// the same expression of the same f32 value, and snaps to the same pixel
/// edge.
///
/// The spans are [`Run::WIDE_SPAN`] on each axis for a [`Run::WIDE`] run
/// of any count, or the record's for a run of one record that is not
/// wide, times the row's device scales. So a wide run's exactness does
/// not read its count (a segment that draws its quad once, then twice,
/// keeps its cache), and a wide run is exact from about half a device
/// pixel a unit. Neither depends on a translation, so a scroll keeps every
/// run's exactness.
///
/// A run whose bounds are NaN or infinite is not exact, as the shader's
/// snap of such a quad is not defined. A run of one record whose bounds
/// are out of order fails the span test; a wide run's are in order, as
/// each of its records spans [`Run::WIDE_SPAN`] on each axis.
///
/// [`Run::SNAPPED_PLAIN`]: kui_records::Run::SNAPPED_PLAIN
/// [`Run::WIDE`]: kui_records::Run::WIDE
/// [`Run::WIDE_SPAN`]: kui_records::Run::WIDE_SPAN
#[inline]
fn exact_run(run: &RunInfo, geom: &RowGeom) -> bool {
    if run.flags & Run::SNAPPED_PLAIN == 0 {
        return false;
    }
    let [x0, y0, x1, y1] = run.bounds;
    let (dx, dy) = (x1 - x0, y1 - y0);
    // Not finite when a bound is NaN or infinite (or the box spans past
    // f32's range).
    if !(dx + dy).is_finite() {
        return false;
    }
    let (w, h) = if run.flags & Run::WIDE != 0 {
        (Run::WIDE_SPAN, Run::WIDE_SPAN)
    } else if run.count == 1 {
        (dx, dy)
    } else {
        return false;
    };
    let [sx, sy] = geom.scales;
    w * sx >= EXACT_SPAN && h * sy >= EXACT_SPAN
}

/// Whether two boxes share no interior point: on some axis one lies on a
/// side of the other, touching it at most. A NaN bound separates nothing,
/// so boxes only a NaN would separate keep their order.
fn apart(a: &Bounds, b: &Bounds) -> bool {
    b[2] <= a[0] || a[2] <= b[0] || b[3] <= a[1] || a[3] <= b[1]
}

fn is_container(row: &RowLocal) -> bool {
    matches!(
        row.row_kind(),
        Some(RowKind::Affine | RowKind::Scroll | RowKind::Clip)
    )
}

/// The smallest scale of an affine's linear part: its smallest singular
/// value, as the determinant over the largest, in f64. The difference of
/// the two eigenvalues' sum and root would cancel catastrophically on a
/// row that scales one axis thousands of times more than the other (a
/// zoomed chart's time axis).
pub(crate) fn smallest_scale(affine: &Affine) -> f32 {
    let [a, b] = affine[0].map(f64::from);
    let [c, d] = affine[1].map(f64::from);
    let sum = a * a + b * b + c * c + d * d;
    let det = (a * d - b * c).abs();
    let root = (sum * sum - 4.0 * det * det).max(0.0).sqrt();
    let largest = ((sum + root) * 0.5).sqrt();
    if largest > 0.0 {
        ((det / largest) as f32).max(0.0)
    } else {
        0.0
    }
}

/// From `start` upward: the nearest container row, and the map from
/// `start`'s units into it.
fn walk(rows: &Rows, start: Option<RowIndex>) -> (u32, Affine) {
    let mut map = IDENTITY;
    let mut at = start;
    let mut depth = 0;
    while let Some(row) = at {
        depth += 1;
        if depth > MAX_DEPTH {
            break;
        }
        let Some(local) = rows.local(row.get()) else {
            break;
        };
        if is_container(local) {
            return (row.get(), map);
        }
        map = compose(local.affine, map);
        at = local.parent();
    }
    (ROOT, map)
}

/// Where a viewport's content can draw, in the parent container's units:
/// the shaders clip to the device box of the viewport (`view`, in the
/// viewport row's parent's units, which `chain` maps into the container's),
/// and let a pixel of anti-aliasing past it. That box grown by a device
/// pixel and a 64th, mapped back through `world`, the parent container's
/// world affine. Only its linear part counts, so a scroll or pan above
/// moves nothing; with no turn it is the viewport's own box, grown.
fn viewport_foot(world: &Affine, chain: &Affine, view: &Bounds) -> Bounds {
    let [[a, b], [c, d], _] = *world;
    let linear = [[a, b], [c, d], [0.0, 0.0]];
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1.0e-12 {
        return EVERYWHERE;
    }
    let inverse = [[d / det, -b / det], [-c / det, a / det], [0.0, 0.0]];
    let [x0, y0, x1, y1] = map_box(&compose(linear, *chain), view);
    let grow = 1.0 + 1.0 / 64.0;
    let foot = map_box(&inverse, &[x0 - grow, y0 - grow, x1 + grow, y1 + grow]);
    if foot.iter().all(|v| v.is_finite()) {
        foot
    } else {
        EVERYWHERE
    }
}

/// The box of device box `rect` in the units `affine` maps to device
/// pixels: its corners under the inverse. Everywhere when the map has no
/// inverse.
fn into_units(affine: &Affine, rect: &Bounds) -> Bounds {
    let [[a, b], [c, d], [tx, ty]] = *affine;
    let det = a * d - b * c;
    if !det.is_finite() || det.abs() < 1.0e-12 {
        return EVERYWHERE;
    }
    let inverse = [
        [d / det, -b / det],
        [-c / det, a / det],
        [(c * ty - d * tx) / det, (b * tx - a * ty) / det],
    ];
    let mapped = map_box(&inverse, rect);
    if mapped.iter().all(|v| v.is_finite()) {
        mapped
    } else {
        EVERYWHERE
    }
}

fn geom(rows: &Rows, index: u32) -> RowGeom {
    let Some(local) = rows.local(index) else {
        return RowGeom::NONE;
    };
    let (above, chain) = walk(rows, local.parent());
    // The map the row's records are drawn with, as the resolver composed it.
    let resolved = rows.resolved(index).map_or(IDENTITY, |row| row.affine);
    if is_container(local) {
        let world = if above == ROOT {
            IDENTITY
        } else {
            rows.resolved(above).map_or(IDENTITY, |row| row.affine)
        };
        RowGeom {
            container: index,
            to_container: IDENTITY,
            parent: above,
            // A scroll's offset as the resolver drew it: rounded to whole
            // device pixels where its parent's map is a scale.
            to_parent: compose(chain, rows.drawn_affine(index, local)),
            viewport: viewport(local).map(|view| viewport_foot(&world, &chain, &view)),
            px: 1.0 / smallest_scale(&resolved).max(1.0e-6),
            scales: device_scales(&resolved),
        }
    } else {
        RowGeom {
            container: above,
            to_container: compose(chain, local.affine),
            scales: device_scales(&resolved),
            ..RowGeom::NONE
        }
    }
}

/// Every row's container geometry, and what changed at the last update.
#[derive(Debug, Default)]
struct Containers {
    rows: Vec<RowGeom>,
    /// Rows whose runs' footprints must be computed again.
    row_dirty: Vec<bool>,
    /// Container rows whose entry (parent, map, viewport or pixel) changed.
    entry_dirty: Vec<bool>,
    /// Container rows whose pixel changed (always all-false between updates).
    px_dirty: Vec<bool>,
    /// The rows `row_dirty` and `entry_dirty` mark, each once: the flags
    /// are cleared through them, and the layering seeds from them.
    dirty_rows: Vec<u32>,
    dirty_entries: Vec<u32>,
    /// A row's container, or a container's parent, changed: the groups
    /// must be cut again.
    regroup: bool,
    version: Option<u64>,
    #[cfg(any(test, feature = "testing"))]
    geom_calls: u64,
}

impl Containers {
    #[inline]
    fn update_one(
        &mut self,
        rows: &Rows,
        index: usize,
        any: &mut bool,
        regroup: &mut bool,
        px_moved: &mut bool,
    ) {
        #[cfg(any(test, feature = "testing"))]
        {
            self.geom_calls += 1;
        }
        let new = geom(rows, index as u32);
        let old = std::mem::replace(&mut self.rows[index], new);
        // A row whose device scales change (a turn off the axes zeroes
        // them) changes its runs' exactness, if not their footprints:
        // an ancestor's turn moves no footprint in its container's
        // units.
        let row_dirty = old.container != new.container
            || old.to_container != new.to_container
            || old.scales != new.scales;
        let px_dirty = old.px != new.px;
        let entry_dirty = old.parent != new.parent
            || old.viewport != new.viewport
            || (new.viewport.is_none() && old.to_parent != new.to_parent)
            || px_dirty;
        *regroup |= old.container != new.container
            || (new.container == index as u32 && old.parent != new.parent);
        if row_dirty {
            self.row_dirty[index] = true;
            self.dirty_rows.push(index as u32);
        }
        if entry_dirty {
            self.entry_dirty[index] = true;
            self.dirty_entries.push(index as u32);
        }
        if px_dirty {
            self.px_dirty[index] = true;
            *px_moved = true;
        }
        *any |= row_dirty || entry_dirty;
    }

    /// Read the rows again if `rows.version` advanced (only `rows.geom_touched()`
    /// on incremental updates, or `0..high` after creation / `FULL` / loss);
    /// returns whether any geometry changed.
    fn update(&mut self, rows: &Rows, max_rows: usize) -> bool {
        if self.rows.len() != max_rows {
            // Once per window: the table is its row table's size.
            self.rows = vec![RowGeom::NONE; max_rows];
            self.row_dirty = vec![false; max_rows];
            self.entry_dirty = vec![false; max_rows];
            self.px_dirty = vec![false; max_rows];
            self.dirty_rows = Vec::with_capacity(max_rows);
            self.dirty_entries = Vec::with_capacity(max_rows);
            self.version = None;
        }
        self.regroup = false;
        for &row in &self.dirty_rows {
            self.row_dirty[row as usize] = false;
        }
        for &row in &self.dirty_entries {
            self.entry_dirty[row as usize] = false;
        }
        self.dirty_rows.clear();
        self.dirty_entries.clear();
        if self.version == Some(rows.version) {
            return false;
        }
        let full_scan = self.version.is_none() || rows.whole_geom();
        self.version = Some(rows.version);
        // Rows at or past `high` were never written: the identity, as they
        // were at the last update (`high` only grows).
        let high = (rows.high() as usize).min(max_rows);
        let (mut any, mut regroup, mut px_moved) = (false, false, false);
        if full_scan {
            for index in 0..high {
                self.update_one(rows, index, &mut any, &mut regroup, &mut px_moved);
            }
            if px_moved {
                // A container's pixel sizes its runs' pads.
                for index in 0..high {
                    let geom = self.rows[index];
                    if geom.container != ROOT
                        && self.px_dirty[geom.container as usize]
                        && !self.row_dirty[index]
                    {
                        self.row_dirty[index] = true;
                        self.dirty_rows.push(index as u32);
                    }
                }
                for index in 0..high {
                    self.px_dirty[index] = false;
                }
            }
        } else {
            let touched = rows.geom_touched();
            for &row in touched {
                let index = row as usize;
                if index < max_rows {
                    self.update_one(rows, index, &mut any, &mut regroup, &mut px_moved);
                }
            }
            if px_moved {
                // Any container whose pixel changed was in a dirty subtree in
                // `Rows::resolve`, so every descendant of it is also in
                // `touched`.
                for &row in touched {
                    let index = row as usize;
                    if index < max_rows {
                        let geom = self.rows[index];
                        if geom.container != ROOT
                            && self.px_dirty[geom.container as usize]
                            && !self.row_dirty[index]
                        {
                            self.row_dirty[index] = true;
                            self.dirty_rows.push(index as u32);
                        }
                    }
                }
                for &row in touched {
                    let index = row as usize;
                    if index < max_rows {
                        self.px_dirty[index] = false;
                    }
                }
            }
        }
        self.regroup = regroup;
        any
    }

    fn get(&self, row: u32) -> RowGeom {
        *self.at(row)
    }

    /// As [`Self::get`], without the copy.
    fn at(&self, row: u32) -> &RowGeom {
        self.rows.get(row as usize).unwrap_or(&RowGeom::NONE)
    }

    fn px(&self, container: u32) -> f32 {
        if container == ROOT {
            1.0
        } else {
            self.rows[container as usize].px
        }
    }

    fn row_dirty(&self, row: u32) -> bool {
        self.row_dirty.get(row as usize).copied().unwrap_or(false)
    }

    fn entry_dirty(&self, container: u32) -> bool {
        container != ROOT && self.entry_dirty[container as usize]
    }

    fn parent_of(&self, container: u32) -> u32 {
        if container == ROOT {
            ROOT
        } else {
            self.rows[container as usize].parent
        }
    }
}

/// A run's footprint in its container's units: its bounds under `map`,
/// grown by its pad at `px` units a device pixel and a 64th of a pixel.
/// Inlined into the footprint walks, as an outlined call costs them.
#[inline]
fn footprint(run: &RunInfo, map: &Affine, px: f32) -> Bounds {
    if !run.bounds.iter().all(|v| v.is_finite()) {
        return EVERYWHERE;
    }
    let [x0, y0, x1, y1] = run.bounds;
    let rect = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
    let [[a, b], [c, d], [tx, ty]] = *map;
    let [p0, q0, p1, q1] = if b == 0.0 && c == 0.0 {
        // Scale and translation: two corners.
        let (u0, u1) = (a * rect[0] + tx, a * rect[2] + tx);
        let (v0, v1) = (d * rect[1] + ty, d * rect[3] + ty);
        [u0.min(u1), v0.min(v1), u0.max(u1), v0.max(v1)]
    } else {
        map_box(map, &rect)
    };
    let grow = run.pad.max(0.0) * px + px / 64.0;
    let foot = [p0 - grow, q0 - grow, p1 + grow, q1 + grow];
    if foot.iter().all(|v| v.is_finite()) && foot[0] <= foot[2] && foot[1] <= foot[3] {
        foot
    } else {
        EVERYWHERE
    }
}

/// One container group.
#[derive(Debug, Clone, Copy)]
struct Group {
    container: u32,
    /// The group it is an entry of, or [`NO_GROUP`] for an epoch's root.
    parent: u32,
    /// Its identity across frames ([`group_key`]): a run's cached offset
    /// holds only in the group it was computed in.
    key: u64,
    /// Its entries' positions.
    first: u32,
    end: u32,
    /// Its entry's position in its parent's entries.
    at: u32,
    /// Per kind, the highest and lowest layer offset inside it.
    top: [i32; S],
    bot: [i32; S],
    /// Its entry's footprint in the parent's units.
    foot: Bounds,
    /// Its absolute base layer.
    base: i32,
    /// Its epoch: barriers before it.
    epoch: u32,
    /// The update that last changed its profile.
    profile_at: u64,
}

/// A group's key: the segment its first run is in, that run's place among
/// the segment's runs, and the group's depth in the container chain. One
/// run opens at most one group a depth, so no two groups of a frame share
/// a key. A group whose first run changes takes a new key, and its runs
/// are layered again; a group that keeps it keeps their offsets, which
/// stay valid while its entries before each run stay as they were (any
/// change to them is a seed or a vacated footprint). A run whose container
/// changed is a seed whatever the key.
fn group_key(seg: u32, offset: usize, depth: usize) -> u64 {
    debug_assert!(offset < 1 << 25, "a segment's place past the key's 25 bits");
    (u64::from(seg) << 32) | ((offset as u64 & 0x1ff_ffff) << 7) | (depth as u64 & 0x7f)
}

/// A run entry's identity across cuts (F-764 A2): its segment and its
/// place among the segment's runs, as a group's key names them, with a
/// depth no group has, so no run shares a child group's identity.
fn run_id(seg: u32, offset: usize) -> u64 {
    group_key(seg, offset, RUN_DEPTH)
}

/// What one layering update did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LayerReport {
    /// An absolute layer changed, or the groups were cut again: the lists
    /// are stale.
    pub(crate) changed: bool,
    /// Footprints computed (runs and group entries).
    pub(crate) footprints: u32,
    /// Layer offsets computed (runs and group entries).
    pub(crate) layers: u32,
    /// Entries walked in passes over a whole group or the painter list.
    pub(crate) walked: u32,
    /// Queries of a group's bounds tree for the earlier entries an entry
    /// may sit above: at most one a stretch in a full pass (none for a
    /// stretch that misses every earlier entry), one an entry in a marked
    /// pass.
    pub(crate) queries: u32,
    /// Group visits: each group layered or checked for work (on a cut, every
    /// group not kept whole), each group whose base and absolute layers were
    /// computed, and each group the container chain was built over.
    pub(crate) groups: u32,
    /// Child-group entries a cut carried from the last ([`Layering::carry`]);
    /// 0 on an update that layered every group whole.
    pub(crate) carried: u32,
    /// Groups a cut kept whole from the last and did not visit (F-764 A2,
    /// [`Layering::keep`]): no child of theirs changed its entry.
    pub(crate) kept: u32,
    /// Of [`Self::groups`], the visits for the bases and absolute layers:
    /// every group on an update that computes them whole, else the groups
    /// whose base may have moved (F-771 step 3).
    pub(crate) rebased: u32,
    /// Fallbacks to layering whole (F-764 A1's tail): an update with every
    /// group layered whole (a reset, the first, or more footprints vacated
    /// or groups left than it checks one by one), a non-structural update
    /// without the store's list of reshaped runs, and, on other updates,
    /// each group of more than 64 entries layered whole (a quarter of its
    /// entries seeded or vacated, a run left it on a cut, or a marked pass
    /// past a quarter of its entries).
    pub(crate) fallbacks: u32,
    /// A structural update patched the last cut in its windows instead of
    /// cutting the painter list again (F-771 step 4a).
    pub(crate) patched: bool,
    /// A structural update that cut the painter list again: why it did not
    /// patch the last cut.
    pub(crate) fallback: Option<CutFallback>,
    /// Groups a patched cut moved to another index or whose entries it
    /// moved (between windows whose shifts do not cancel), each fixed in
    /// place.
    pub(crate) moved: u32,
}

/// What the layering reads from the store.
pub(crate) struct LayerInput<'a> {
    pub(crate) changes: PainterChanges,
    /// A run's shape changed or a footprint was vacated.
    pub(crate) geometry: bool,
    pub(crate) painter: &'a [PRun],
    pub(crate) runs: &'a mut [RunInfo],
    /// Footprints runs no longer have, as (container, footprint); `None`
    /// when more were vacated than the store keeps.
    pub(crate) vacated: Option<&'a [(u32, Bounds)]>,
    /// The painter entries, as ranges (one a segment), of runs whose
    /// shape changed in place; `None` when more segments did than the
    /// store keeps.
    pub(crate) reshaped: Option<&'a [(u32, u32)]>,
    /// The store's splices of the painter list since the last update, in
    /// painter's order; `None` when it walked the list.
    pub(crate) windows: Option<&'a [Window]>,
}

/// The painter entries of one row: in painter order after a cut, as a set
/// after a patched cut ([`Layering::row_entries`]).
#[derive(Debug, Clone)]
pub(crate) struct RowEntries<'a> {
    next: &'a [u32],
    at: u32,
}

impl Iterator for RowEntries<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        let p = self.at;
        if p == NO_ENTRY {
            return None;
        }
        self.at = self.next[p as usize];
        Some(p)
    }
}

impl std::iter::FusedIterator for RowEntries<'_> {}

/// The layering's state, kept between frames.
#[derive(Debug, Default)]
pub(crate) struct Layering {
    containers: Containers,
    groups: Vec<Group>,
    trees: Vec<BoundsTree>,
    /// Each epoch's root group, in order: damage queries start there.
    roots: Vec<u32>,
    /// Per entry position: a painter index, or [`GROUP`] | group.
    entries: Vec<u32>,
    /// Per entry: its layer offset in its group.
    off: Vec<i32>,
    /// Per entry: its footprint before this update (seeds only).
    prev: Vec<Bounds>,
    /// Per painter index: its group and entry position.
    group_of: Vec<u32>,
    pos_of: Vec<u32>,
    marks: Vec<u64>,
    seeds: Vec<u64>,
    /// The painter entries by row, as lists written on structural frames
    /// ([`Self::index_rows`]): row `r`'s first entry is `row_head[r]`
    /// ([`NO_ENTRY`] for none), and entry `p`'s next on its row
    /// `row_next[p]` (its previous `row_prev[p]`), in painter order after a
    /// cut; a patched cut puts an entry it moves at its new row's head, as
    /// nothing reads a row's entries in order. `rows_used` holds the rows
    /// with an entry, the only heads the next index resets (and, after a
    /// patched cut, rows it emptied).
    row_head: Vec<u32>,
    row_next: Vec<u32>,
    row_prev: Vec<u32>,
    rows_used: Vec<u32>,
    /// Per painter index: the row its list holds it on ([`NO_ROW`]: on
    /// none), so a patched cut can take an entry off the list of a row its
    /// run left (the store rewrites the run in place, F-771 step 4a); and,
    /// by row, as bits, the rows `rows_used` holds, so a row a patch fills
    /// again is pushed once. `row_of`, `row_prev` and the bits are filled
    /// from the lists by the first patch after a cut
    /// ([`Self::link_rows`], `rows_linked`), not by the cut: a frame that
    /// cuts again pays nothing for them.
    row_of: Vec<u32>,
    row_listed: Vec<u64>,
    rows_linked: bool,
    /// An incremental update's work, per group: seeds, the range of
    /// `touched` its pass filled, and whether it was layered whole.
    seed_count: Vec<u32>,
    touched_at: Vec<(u32, u32)>,
    whole: Vec<bool>,
    /// Entries a pass layered that are seeds or changed offset, with the
    /// offset each had before.
    touched: Vec<(u32, i32)>,
    /// An incremental update's work lists, as bits by group, all clear
    /// between updates: `work` the groups with a seed or a changed
    /// container entry (taken from the last group down, so a parent seeded
    /// by its child is still ahead);
    /// `rebase` the groups whose base or absolute layers may have changed
    /// (taken from the first group up, so a parent's base is final before
    /// its children's).
    work: Vec<u64>,
    rebase: Vec<u64>,
    /// Each container's groups, as a chain: `chain_head` by
    /// [`chain_slot`], `chain_next` by group (in cut order; a patched cut
    /// puts the groups it opens at their chain's head, as nothing reads a
    /// chain in order). Built on the first incremental update after a cut
    /// that needs it (`chained`), and cleared at the next cut through
    /// `chain_used`, the slots it set.
    chain_head: Vec<u32>,
    chain_next: Vec<u32>,
    chain_used: Vec<u32>,
    chained: bool,
    /// Each group's previous one in its container's chain, so a patched
    /// cut takes a group off its chain in O(1); and, by slot, as bits, the
    /// slots `chain_used` holds (F-771 step 4a). Filled from the chains by
    /// the first patch after they are built ([`Self::link_chains`],
    /// `chains_linked`), not by the chaining: a frame that cuts again pays
    /// nothing for them.
    chain_prev: Vec<u32>,
    chain_listed: Vec<u64>,
    chains_linked: bool,
    /// A patched cut's scratch (F-771 step 4a, [`patch`]).
    patch: patch::Patch,
    /// Updates so far.
    now: u64,
    /// The update in progress is incremental.
    stepwise: bool,
    /// Scratch: (group, entry) pairs, footprints, candidates, a stack, a
    /// chain, the vacated footprints by container.
    pairs: Vec<(u32, u32)>,
    boxes: Vec<Bounds>,
    cands: Vec<u32>,
    stack: Vec<u32>,
    chain: Vec<u32>,
    vacated: Vec<(u32, Bounds)>,
    /// Painter indices of effect barriers (`entry.slot == BARRIER`), filled
    /// on structural frames so non-incremental updates refresh their cached
    /// footprints without scanning the whole painter list.
    barriers: Vec<u32>,
    /// Each barrier's identity ([`run_id`]), in painter's order, and the
    /// last cut's: a cut whose barriers kept theirs keeps its epochs, and
    /// each barrier's place holds a barrier (F-771 step 3).
    barrier_ids: Vec<u64>,
    old_barrier_ids: Vec<u64>,
    /// The last cut's groups and entry offsets, kept to the next cut
    /// (F-764 A1). There a child group found under its key, with the same
    /// container, the same parent (key and container) and an opening run
    /// that kept its place and its group, or a child in its place in a
    /// parent whose entries are the last cut's (F-764 A2,
    /// [`Self::keep_whole`]), carries its entry: its offset in its parent,
    /// and its entry footprint and profile as what a change is measured
    /// against, so it is a seed only when one of them changed, and then
    /// with its old footprint as `prev`.
    old_groups: Vec<Group>,
    old_off: Vec<i32>,
    /// Per group: the last cut's group it carries, or [`NO_GROUP`]. After a
    /// patched cut, only its window groups' hold (nothing reads the others'
    /// before the next cut writes them).
    carry: Vec<u32>,
    /// Per segment: the stretch of the last cut's groups whose keys are in
    /// it, as (first, end) (a segment's groups are cut one after another,
    /// their keys rising), reset through `seg_used`.
    seg_groups: Vec<(u32, u32)>,
    seg_used: Vec<u32>,
    /// Per group of the last cut: whether one of this cut carries it.
    taken: Vec<u64>,
    /// Footprints a cut vacates past the store's (F-789), as (container,
    /// footprint): each child of the last cut no group carries, in its old
    /// parent's container (it left, moved, was renewed or reparented), and
    /// each run whose container changed through the rows alone, in the old
    /// one. `departed_over`: more than it holds (every group is then
    /// layered whole).
    departed: Vec<(u32, Bounds)>,
    departed_over: bool,
    /// The keys of the groups clean runs left on a cut (a run neither
    /// stale nor of another container, now in a group of another key: its
    /// group was split by order edits around it), sorted: a group of this
    /// cut that still holds one is layered whole, as its later entries'
    /// offsets counted the run (F-764 A1's council). Bounded as
    /// `departed`.
    left_keys: Vec<u64>,
    /// Per entry position: its identity, a run's ([`run_id`]) or a child
    /// group's key; `pair_ids` holds the cut's in `pairs`' order. The last
    /// cut's identities and entries are kept to the next cut (F-764 A2).
    ids: Vec<u64>,
    pair_ids: Vec<u64>,
    old_ids: Vec<u64>,
    old_entries: Vec<u32>,
    /// The last cut's trees, kept to the next cut: a group kept whole takes
    /// its old group's, and a group built whole the larger of its old
    /// group's and the one at its place (F-813, [`Self::take_tree`]).
    old_trees: Vec<BoundsTree>,
    /// The groups of the cut that carry none of the last cut's, in order
    /// ([`Self::reuse_trees`]).
    uncarried: Vec<u32>,
    /// Per group of the cut: each of its run entries is clean, as the cut
    /// reads it: on a row whose geometry held, and not stale, of the group's
    /// container and cached under the group's key (the last three one test
    /// in effect: the store resets the cache of a run it marks stale, and a
    /// clean run of another group's key changes this group's identities).
    /// After a patched cut, only its window groups' hold.
    clean: Vec<bool>,
    /// Per group, as bits: kept whole from the last cut (F-764 A2). A group
    /// whose last-cut group (found as [`Self::carry`] finds a child, or a
    /// root by its key) held the same entries, by identity and in order,
    /// with every run entry clean, every child carried and its container's
    /// entry unchanged, keeps that
    /// group's tree, offsets, profile and entry footprint, and is not
    /// visited: provisionally, as a child's change is known only when the
    /// child is done. A child whose entry footprint or profile changes
    /// seeds it as an incremental update does ([`Self::settle`]), and the
    /// group then takes an incremental visit (its entries identical and its
    /// runs clean, the visit's footing holds). A patched cut keeps every
    /// group but its window groups so (F-771 step 4a): those it layers, or
    /// keeps whole as a cut would.
    keep: Vec<u64>,
    /// Per group of the cut, as bits: it has a child group entry. After a
    /// patched cut, only its window groups' hold.
    parents: Vec<u64>,
    /// The structural update in progress keeps groups ([`Self::keep`]).
    cutting: bool,
    /// The cut in progress brings the bases and absolute layers up to date
    /// from the groups it changes ([`Self::can_rebase`], F-771 step 3): the
    /// groups it layers are rebased whole, the kept ones it visits by the
    /// entries they wrote.
    rebasing: bool,
    /// Child-group entries the last cut carried ([`LayerReport::carried`]).
    cut_carried: u32,
    /// Per painter index: its absolute layer (barriers: 0).
    pub(crate) layer: Vec<u32>,
    /// Per epoch: its highest absolute layer, or higher while `max_rough`.
    pub(crate) max_layer: Vec<u32>,
    /// An update from the changed groups only raised `max_layer`: the lists'
    /// next build computes it exactly first ([`Self::exact_max`]).
    max_rough: bool,
    /// Per group, as bits: the last cut, or an update since, rebased it.
    /// For tests ([`Self::kept_based`]).
    #[cfg(feature = "testing")]
    visited: Vec<u64>,
    /// The window groups the last patched cut kept whole (a test's
    /// positive control, F-771 step 4a).
    #[cfg(feature = "testing")]
    window_kept: u32,
    /// Of those, the top groups (their parent outside the windows) whose
    /// carried base is not 0 and that hold a child group.
    #[cfg(feature = "testing")]
    window_tops_based: u32,
    /// The old child groups the last patched cut carried nowhere whose
    /// entry footprints it vacated in their old parents' containers.
    #[cfg(feature = "testing")]
    window_departed: u32,
    /// Every structural update cuts the painter list again, none patches
    /// the last cut (F-771 step 4a). For tests: a window that only cuts is
    /// what a patching one must equal.
    #[cfg(feature = "testing")]
    pub(crate) cuts_only: bool,
    built: bool,
    /// Earlier entries of their stretch the full pass checked an entry
    /// against ([`Self::layer_stretch`]): a cost the layers do not show,
    /// so a gate on the wrong kind of stretch still layers right (F-848).
    #[cfg(test)]
    stretch_checks: u64,
}

/// An entry as the passes read it ([`Layering::entry`]): its run's slot
/// in [`DRAWN`], and its run's row and bounds when the run is exact.
#[derive(Clone, Copy)]
struct Entry {
    slot: Option<u8>,
    tight: Option<(u32, Bounds)>,
}

fn bit(bits: &[u64], at: usize) -> bool {
    bits[at / 64] & (1 << (at % 64)) != 0
}

fn set_bit(bits: &mut [u64], at: usize) {
    bits[at / 64] |= 1 << (at % 64);
}

/// Clear the bits in `from..to`, a word at a time.
fn clear_bits(bits: &mut [u64], from: usize, to: usize) {
    let mut at = from;
    while at < to {
        let word = at / 64;
        let low = at % 64;
        let high = (to - word * 64).min(64);
        let span = if high - low == 64 {
            u64::MAX
        } else {
            ((1u64 << (high - low)) - 1) << low
        };
        bits[word] &= !span;
        at = (word + 1) * 64;
    }
}

/// The first set bit in `from..to`, cleared.
fn take_next(bits: &mut [u64], from: usize, to: usize) -> Option<usize> {
    let mut at = from;
    while at < to {
        let word = bits[at / 64] >> (at % 64);
        if word == 0 {
            at = (at / 64 + 1) * 64;
            continue;
        }
        let found = at + word.trailing_zeros() as usize;
        if found >= to {
            return None;
        }
        bits[found / 64] &= !(1 << (found % 64));
        return Some(found);
    }
    None
}

/// The last set bit in `from..to`, cleared.
fn take_last(bits: &mut [u64], from: usize, to: usize) -> Option<usize> {
    let mut end = to;
    while end > from {
        let word = (end - 1) / 64;
        let high = end - word * 64;
        let span = if high == 64 {
            u64::MAX
        } else {
            (1u64 << high) - 1
        };
        let held = bits[word] & span;
        if held == 0 {
            end = word * 64;
            continue;
        }
        let found = word * 64 + 63 - held.leading_zeros() as usize;
        if found < from {
            return None;
        }
        bits[word] &= !(1 << (found % 64));
        return Some(found);
    }
    None
}

/// A container's place in [`Layering::chain_head`]: [`ROOT`] first.
fn chain_slot(container: u32) -> usize {
    container.wrapping_add(1) as usize
}

/// Move a kind's highest offset in a profile from an entry's `old`
/// contribution to its `new` one; whether the entry held it and left it,
/// so the profile must be walked again.
fn moved_top(top: &mut i32, old: i32, new: i32) -> bool {
    if new >= *top {
        *top = new;
        false
    } else {
        old == *top
    }
}

/// As [`moved_top`], for the lowest offset.
fn moved_bot(bot: &mut i32, old: i32, new: i32) -> bool {
    if new <= *bot {
        *bot = new;
        false
    } else {
        old == *bot
    }
}

impl Layering {
    /// Bring the layers up to date with the store's painter list and the
    /// rows. `max_rows` sizes the container table.
    pub(crate) fn update(
        &mut self,
        input: LayerInput<'_>,
        rows: &Rows,
        max_rows: usize,
    ) -> LayerReport {
        let LayerInput {
            changes,
            geometry,
            painter,
            runs,
            vacated,
            reshaped,
            windows,
        } = input;
        let rows_moved = self.containers.update(rows, max_rows);
        let mut report = LayerReport::default();
        let structure =
            changes.structure || changes.reset || !self.built || self.containers.regroup;
        if !structure && !geometry && !rows_moved {
            return report;
        }
        self.now += 1;
        self.departed.clear();
        self.departed_over = false;
        if structure {
            // The last cut patched in the store's windows when they allow
            // it (F-771 step 4a), else cut again.
            if changes.reset || !self.built {
                report.fallback = Some(CutFallback::Reset);
            } else if !self.cuts_only() {
                match self.patch_cut(painter, runs, vacated, reshaped, windows, &mut report) {
                    Ok(()) => return report,
                    Err(why) => report.fallback = Some(why),
                }
            }
            self.build_groups(painter, runs, max_rows);
        }
        // Layer every group whole after a reset, or when the vacated
        // footprints (the store's and the cut's) or the left groups' keys
        // are too many to check one by one.
        let mut full = changes.reset || !self.built || self.departed_over;
        self.vacated.clear();
        match vacated {
            Some(list)
                if !full
                    && (list.len() + self.departed.len() + self.left_keys.len()) * 4
                        <= self.entries.len() =>
            {
                self.vacated.extend_from_slice(list);
                self.vacated.extend_from_slice(&self.departed);
                self.vacated
                    .sort_unstable_by_key(|&(container, _)| container);
            }
            _ => full = true,
        }
        report.fallbacks += u32::from(full);
        self.built = true;
        let words = self.entries.len().div_ceil(64);
        if self.marks.len() != words || structure || full {
            self.marks.clear();
            self.marks.resize(words, 0);
            self.seeds.clear();
            self.seeds.resize(words, 0);
        }
        self.stepwise = false;
        match reshaped {
            Some(reshaped) if !structure && !full => {
                self.stepwise = true;
                self.incremental(painter, runs, reshaped, &mut report);
                self.stepwise = false;
            }
            _ => {
                report.fallbacks += u32::from(!structure && !full);
                // A cut keeps groups whole unless it layers every group
                // whole (F-764 A2).
                self.cutting = structure && !full;
                self.rebasing = self.cutting && self.can_rebase(windows, painter.len());
                if self.cutting {
                    report.carried = self.cut_carried;
                    self.confirm_keep();
                }
                self.touched.clear();
                if self.cutting {
                    self.layer_cut(painter, runs, &mut report);
                } else {
                    // Children before their parents: a child is cut after
                    // its parent.
                    for g in (0..self.groups.len()).rev() {
                        report.groups += 1;
                        self.layer_group(g, painter, runs, full, structure, &mut report);
                    }
                }
                self.cutting = false;
                debug_assert!(self.work.iter().all(|&bits| bits == 0), "work left");
                for &p in &self.barriers {
                    self.barrier_footprint(p as usize, painter, runs, false, &mut report);
                }
                if self.rebasing {
                    self.rebasing = false;
                    #[cfg(feature = "testing")]
                    {
                        self.visited.clear();
                        self.visited.resize(self.groups.len().div_ceil(64), 0);
                    }
                    self.splice_layers(windows.unwrap_or_default(), painter.len());
                    let before = report.groups;
                    report.changed = self.absolute_incremental(&mut report) || structure;
                    report.rebased = report.groups - before;
                    // A window that shrank may have dropped an epoch's
                    // highest entry without a layer changing, which the
                    // rebase above, marking it rough when one did, misses.
                    self.max_rough = true;
                } else {
                    report.groups += self.groups.len() as u32;
                    report.walked += painter.len() as u32;
                    report.rebased = self.groups.len() as u32;
                    report.changed = self.absolute(painter) || structure;
                }
                debug_assert!(self.rebase.iter().all(|&bits| bits == 0), "bases left");
                debug_assert!(
                    self.seed_count.iter().all(|&n| n == 0)
                        && self.whole.iter().all(|&whole| !whole)
                        && self.touched_at.iter().all(|&range| range == (0, 0)),
                    "per-group state left"
                );
                debug_assert!(self.absolute_holds(painter), "absolute layers differ");
            }
        }
        report
    }

    /// Whether the cut in progress can bring the bases and absolute layers
    /// up to date from the groups it changes (F-771 step 3), or computes
    /// them whole: the store spliced its painter list (a walk leaves no
    /// entry's index related to the last list's, so no layer can move with
    /// it), and every barrier kept its identity (the epochs, and with them
    /// `max_layer`'s length, stay; no barrier's place held a run). The
    /// splices must explain the list: the windows in painter's order,
    /// apart, each where the shift before it puts it, ending in the last
    /// list, and the new length their sum. A list they do not explain is a
    /// bug in the store: a debug build panics on it, and only a release
    /// build falls back to computing the layers whole.
    fn can_rebase(&self, windows: Option<&[Window]>, len: usize) -> bool {
        let Some(windows) = windows else {
            return false;
        };
        let (mut shift, mut end) = (0i64, 0u64);
        let mut fits = true;
        for window in windows {
            let (start, old_len) = (u64::from(window.old_start), u64::from(window.old_len));
            fits &= start >= end && i64::from(window.new_start) == start as i64 + shift;
            end = start + old_len;
            shift += i64::from(window.new_len) - i64::from(window.old_len);
        }
        fits &= end <= self.layer.len() as u64 && self.layer.len() as i64 + shift == len as i64;
        debug_assert!(fits, "a painter list the splices do not explain");
        fits && self.barrier_ids == self.old_barrier_ids
    }

    /// The absolute layers moved with the store's splices of the painter
    /// list into a list of `len` entries (F-771 step 3): each stretch
    /// between windows, with the next window's first entries up to its old
    /// count, keeps the layers of the entries in its places, moved by the
    /// shift the windows before it make. A run's identity is its segment
    /// and its place there ([`run_id`]), so a group kept whole finds each
    /// of its runs' layers where it left them. A window's entries past its
    /// old count start at 0: their runs are new to their groups, which the
    /// cut layers and rebases whole. Moved in place, and only the stretches
    /// whose shift is not 0 (a hover's two windows a few keys apart move
    /// the entries between them): downward front to back, upward back to
    /// front, so no stretch is written over before it moves. The windows
    /// are in order and agree with the list ([`Self::can_rebase`]).
    fn splice_layers(&mut self, windows: &[Window], len: usize) {
        let old = self.layer.len();
        if len > old {
            self.layer.resize(len, 0);
        }
        let layer = &mut self.layer;
        let kept = |window: &Window| window.old_len.min(window.new_len) as usize;
        // A stretch: the entries from `from` to `to`, moved by `shift`.
        let mut move_by = |from: usize, to: usize, shift: i64| {
            if shift != 0 && to > from {
                layer.copy_within(from..to, (from as i64 + shift) as usize);
            }
        };
        let (mut from, mut shift) = (0, 0i64);
        for window in windows {
            let to = window.old_start as usize + kept(window);
            if shift < 0 {
                move_by(from, to, shift);
            }
            from = (window.old_start + window.old_len) as usize;
            shift += i64::from(window.new_len) - i64::from(window.old_len);
        }
        // The list's tail: the last downward stretch, or the first upward.
        move_by(from, old, shift);
        for (at, window) in windows.iter().enumerate().rev() {
            shift -= i64::from(window.new_len) - i64::from(window.old_len);
            let from = at.checked_sub(1).map_or(0, |before| {
                (windows[before].old_start + windows[before].old_len) as usize
            });
            if shift > 0 {
                move_by(from, window.old_start as usize + kept(window), shift);
            }
        }
        for window in windows {
            let start = window.new_start as usize + kept(window);
            self.layer[start..(window.new_start + window.new_len) as usize].fill(0);
        }
        self.layer.truncate(len);
    }

    /// Whether every structural update cuts again ([`Self::cuts_only`]).
    const fn cuts_only(&self) -> bool {
        #[cfg(feature = "testing")]
        {
            self.cuts_only
        }
        #[cfg(not(feature = "testing"))]
        {
            false
        }
    }

    /// Each epoch's highest absolute layer, computed exactly when an update
    /// from the changed groups only raised it (F-771 step 3): the lists'
    /// build reads it. One pass over the layers, an epoch's entries at a
    /// time between the barriers (a barrier's layer is 0); the barriers'
    /// indices are the last cut's, and only a cut moves an entry.
    pub(crate) fn exact_max(&mut self) {
        if !self.max_rough {
            return;
        }
        self.max_rough = false;
        debug_assert_eq!(self.max_layer.len(), self.barriers.len() + 1);
        let mut from = 0;
        for (epoch, &barrier) in self.barriers.iter().enumerate() {
            let to = barrier as usize;
            self.max_layer[epoch] = self.layer[from..to].iter().copied().max().unwrap_or(0);
            from = to + 1;
        }
        let last = self.barriers.len();
        self.max_layer[last] = self.layer[from..].iter().copied().max().unwrap_or(0);
    }

    /// The window groups the last patched cut kept whole. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_kept(&self) -> u32 {
        self.window_kept
    }

    /// Of [`Self::window_kept`], the top groups with a base and a child.
    /// For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_tops_based(&self) -> u32 {
        self.window_tops_based
    }

    /// The old child groups the last patched cut vacated. For tests.
    #[cfg(feature = "testing")]
    pub(crate) const fn window_departed(&self) -> u32 {
        self.window_departed
    }

    /// Groups the last cut kept whole, not rebased by it or by an update
    /// since, whose base is not 0. For tests: F-771 step 3's positive
    /// control (such a group holds the base it carried; one not carried
    /// reads 0).
    #[cfg(feature = "testing")]
    pub(crate) fn kept_based(&self) -> u32 {
        let set = |bits: &[u64], g: usize| g / 64 < bits.len() && bit(bits, g);
        (0..self.groups.len())
            .filter(|&g| set(&self.keep, g) && !set(&self.visited, g))
            .filter(|&g| self.groups[g].base != 0)
            .count() as u32
    }

    /// The bases and absolute layers hold what [`Self::absolute`] computes
    /// from the offsets, and each epoch's highest layer is its entries'
    /// highest, or at least that while marked rough (a debug check, F-771
    /// step 3). Parents come before their children, so each base is checked
    /// against its parent's, checked already. Allocates nothing: the
    /// allocation tests run with it.
    fn absolute_holds(&self, painter: &[PRun]) -> bool {
        let bases = self.groups.iter().all(|group| {
            let base = if group.parent == NO_GROUP {
                0
            } else {
                self.groups[group.parent as usize].base + self.off[group.at as usize]
            };
            group.base == base
        });
        let top_holds = |epoch: usize, top: u32| {
            let most = self.max_layer[epoch];
            most == top || (self.max_rough && most > top)
        };
        // The epoch the walk is in, and its highest layer so far.
        let (mut epoch, mut top) = (0, 0);
        bases
            && self.layer.len() == painter.len()
            && self.max_layer.len() == self.barriers.len() + 1
            && painter.iter().enumerate().all(|(p, entry)| {
                if entry.slot == BARRIER {
                    let holds = self.layer[p] == 0 && top_holds(epoch, top);
                    (epoch, top) = (epoch + 1, 0);
                    return holds;
                }
                let group = &self.groups[self.group_of[p] as usize];
                let layer = (group.base + self.off[self.pos_of[p] as usize]).max(0) as u32;
                top = top.max(layer);
                self.layer[p] == layer && group.epoch as usize == epoch
            })
            && top_holds(epoch, top)
    }

    /// Drop from [`Self::keep`] each group whose container changed its
    /// entry: its close is what computes its entry footprint again.
    ///
    /// A footprint vacated in a kept group's container needs no test: the
    /// store vacates a run's footprint only when it marks the run stale (and
    /// resets its cache), which a kept group's runs are not, and a run that
    /// left the group or a child that left it changes its entries, which a
    /// kept group's are not; a footprint another group of the container
    /// vacated changes nothing in this one, whose offsets read only its own
    /// entries (it reaches their parent through that group's close).
    fn confirm_keep(&mut self) {
        if self.containers.dirty_entries.is_empty() {
            return;
        }
        for word in 0..self.keep.len() {
            let mut bits = self.keep[word];
            while bits != 0 {
                let g = word * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if self.containers.entry_dirty(self.groups[g].container) {
                    self.keep[word] &= !(1 << (g % 64));
                }
            }
        }
    }

    /// The groups of a cut that keeps groups whole (F-764 A2), children
    /// before their parents: a kept group is skipped, or visited as
    /// [`Self::layer_kept`] when a child seeded it; every other group is
    /// layered on the structural path. Its own function, not inlined, so the
    /// loop that layers every group whole holds no test of the cut's: with
    /// the cut's branch in that loop, `render/list_2k_resize`, whose frames
    /// run it, retired 0.75 % more instructions than before A2.
    #[inline(never)]
    fn layer_cut(&mut self, painter: &[PRun], runs: &mut [RunInfo], report: &mut LayerReport) {
        for g in (0..self.groups.len()).rev() {
            if bit(&self.keep, g) {
                if bit(&self.work, g) {
                    self.work[g / 64] &= !(1 << (g % 64));
                    report.groups += 1;
                    self.layer_kept(g, painter, runs, report);
                } else {
                    debug_assert!(
                        self.kept_holds(g, painter, runs),
                        "kept group {g} differs from its entries"
                    );
                    report.kept += 1;
                }
                continue;
            }
            report.groups += 1;
            self.layer_group(g, painter, runs, false, true, report);
            if self.rebasing {
                // Every entry's offset written (F-771 step 3): a fresh
                // group whose base equals its stored one still has its
                // layers to write.
                self.whole[g] = true;
                set_bit(&mut self.rebase, g);
            }
        }
    }

    /// Kept group `g`, not visited, holds what a fresh build would (a debug
    /// check, F-764 A2's council): each leaf of its tree is its entry's
    /// footprint (a run's cached one, a child's after its close), and each
    /// run's cached layer is its offset, computed under the group's key.
    fn kept_holds(&self, g: usize, painter: &[PRun], runs: &[RunInfo]) -> bool {
        let group = &self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        (lo..hi).all(|e| {
            let entry = self.entries[e];
            let foot = if entry & GROUP == 0 {
                let info = &runs[painter[entry as usize].run as usize];
                if info.layer != self.off[e] || info.group != group.key {
                    return false;
                }
                info.foot
            } else {
                self.groups[(entry & !GROUP) as usize].foot
            };
            self.trees[g].get(e - lo) == foot
        })
    }

    /// A kept group a child seeded on a cut ([`Self::settle`]): visited as
    /// in an incremental update, its tree, offsets and profile the last
    /// cut's, its seeds the children whose entry changed. A rebasing cut
    /// rebases it by the entries it wrote ([`Self::absolute_incremental`]
    /// clears its per-group state); otherwise its state is cleared here, as
    /// the whole absolute pass does not.
    fn layer_kept(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        report: &mut LayerReport,
    ) {
        self.stepwise = true;
        self.layer_group_incremental(g, painter, runs, report);
        self.stepwise = false;
        if self.rebasing {
            set_bit(&mut self.rebase, g);
            return;
        }
        self.seed_count[g] = 0;
        self.touched_at[g] = (0, 0);
        self.whole[g] = false;
    }

    /// An update with no structural change, driven by what changed: the
    /// runs reshaped in place and the runs of rows whose container
    /// geometry changed are seeds, and so is a child group whose entry
    /// changed; only groups with a seed or a changed container entry are
    /// visited, and only offsets that changed are written back. A group
    /// with a quarter of its entries seeded is layered whole. The visits
    /// come from the work lists; no pass goes over every group but the
    /// container chain's, once after a cut. The per-group state
    /// (`seed_count`, `touched_at`, `whole`) is cleared at the groups that
    /// set it.
    fn incremental(
        &mut self,
        painter: &[PRun],
        runs: &mut [RunInfo],
        reshaped: &[(u32, u32)],
        report: &mut LayerReport,
    ) {
        self.touched.clear();
        for &(start, end) in reshaped {
            for p in start..end {
                self.seed_run(p as usize, painter, runs, report);
            }
        }
        for at in 0..self.containers.dirty_rows.len() {
            let row = self.containers.dirty_rows[at] as usize;
            // The row's list by hand, not `row_entries`: `seed_run` takes
            // `self` mutably, so no borrow of `row_next` may be held.
            let mut p = self.row_head.get(row).copied().unwrap_or(NO_ENTRY);
            while p != NO_ENTRY {
                self.seed_run(p as usize, painter, runs, report);
                p = self.row_next[p as usize];
            }
        }
        // Without a structural change a footprint is vacated only by a run
        // reshaped in place, a stale seed of its own group (whose visit
        // queries the vacated list there: the seed's `prev` is empty, so
        // that query is what reaches the old footprint), or by an effect
        // barrier, in no group. No other group holds an offset that
        // depends on it, so a vacated footprint puts no group on the list.
        #[cfg(debug_assertions)]
        for &(container, _) in &self.vacated {
            let reshaped_there = reshaped.iter().any(|&(start, end)| {
                (start as usize..end as usize).any(|p| {
                    if painter[p].slot == BARRIER {
                        runs[painter[p].run as usize].container == container
                    } else {
                        self.groups[self.group_of[p] as usize].container == container
                    }
                })
            });
            debug_assert!(
                reshaped_there,
                "a footprint vacated without a structural change is a reshaped run's"
            );
        }
        // The groups of each container whose entry changed: their entry
        // footprints in their parents are computed again.
        if !self.containers.dirty_entries.is_empty() {
            self.chain_groups(report);
            for at in 0..self.containers.dirty_entries.len() {
                self.mark_groups_of(self.containers.dirty_entries[at]);
            }
        }
        // Children before their parents, from the last group down: a
        // child's `settle` marks its parent, which is cut before it.
        let mut below = self.groups.len();
        while let Some(g) = take_last(&mut self.work, 0, below) {
            below = g;
            report.groups += 1;
            set_bit(&mut self.rebase, g);
            self.layer_group_incremental(g, painter, runs, report);
        }
        debug_assert!(self.work.iter().all(|&bits| bits == 0), "work left");
        let before = report.groups;
        report.changed = self.absolute_incremental(report);
        report.rebased = report.groups - before;
        debug_assert!(self.rebase.iter().all(|&bits| bits == 0), "bases left");
        debug_assert!(self.absolute_holds(painter), "absolute layers differ");
        debug_assert!(
            self.seed_count.iter().all(|&n| n == 0)
                && self.whole.iter().all(|&whole| !whole)
                && self.touched_at.iter().all(|&range| range == (0, 0)),
            "per-group state left"
        );
    }

    /// Chain each container's groups, once after a cut: a walk over every
    /// group, counted as visits.
    fn chain_groups(&mut self, report: &mut LayerReport) {
        if self.chained {
            return;
        }
        self.chained = true;
        report.groups += self.groups.len() as u32;
        self.chain_next.resize(self.groups.len(), NO_GROUP);
        for g in (0..self.groups.len()).rev() {
            let slot = chain_slot(self.groups[g].container);
            let head = &mut self.chain_head[slot];
            if *head == NO_GROUP {
                self.chain_used.push(slot as u32);
            }
            self.chain_next[g] = *head;
            *head = g as u32;
        }
    }

    /// Put every group of `container` on the work list.
    fn mark_groups_of(&mut self, container: u32) {
        let mut g = self
            .chain_head
            .get(chain_slot(container))
            .copied()
            .unwrap_or(NO_GROUP);
        while g != NO_GROUP {
            set_bit(&mut self.work, g as usize);
            g = self.chain_next[g as usize];
        }
    }

    /// Compute and cache the footprint of effect-barrier entry `p` in its
    /// container's units without inserting it into any drawn-kind group.
    fn barrier_footprint(
        &self,
        p: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        force: bool,
        report: &mut LayerReport,
    ) {
        let entry = painter[p];
        let info = &mut runs[entry.run as usize];
        let geom = self.containers.at(info.row);
        if force
            || info.stale
            || info.container != geom.container
            || self.containers.row_dirty(info.row)
        {
            let px = self.containers.px(geom.container);
            info.foot = footprint(info, &geom.to_container, px);
            info.exact = exact_run(info, geom);
            info.container = geom.container;
            info.stale = false;
            report.footprints += 1;
        }
    }

    /// The run at painter entry `p`: its footprint computed again, and a
    /// seed (its tree leaf set) when it moved or the run is stale.
    fn seed_run(
        &mut self,
        p: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        report: &mut LayerReport,
    ) {
        let entry = painter[p];
        if entry.slot == BARRIER {
            self.barrier_footprint(p, painter, runs, true, report);
            return;
        }
        let e = self.pos_of[p] as usize;
        if bit(&self.seeds, e) {
            return;
        }
        let g = self.group_of[p] as usize;
        let group = self.groups[g];
        let info = &mut runs[entry.run as usize];
        let same = info.container == group.container;
        let was = if same { info.foot } else { EMPTY };
        let geom = self.containers.at(info.row);
        let px = self.containers.px(group.container);
        let foot = footprint(info, &geom.to_container, px);
        let exact = exact_run(info, geom);
        report.footprints += 1;
        let seed = info.stale || foot != was || exact != info.exact || info.group != group.key;
        info.foot = foot;
        info.exact = exact;
        info.container = group.container;
        info.stale = false;
        if seed {
            self.prev[e] = was;
            set_bit(&mut self.seeds, e);
            set_bit(&mut self.marks, e);
            self.seed_count[g] += 1;
            set_bit(&mut self.work, g);
            self.trees[g].set(e - group.first as usize, foot);
        }
    }

    /// Group `g` in an incremental update, its children done.
    fn layer_group_incremental(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        report: &mut LayerReport,
    ) {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        let from = self.vacated.partition_point(|&(c, _)| c < group.container);
        let to = self.vacated.partition_point(|&(c, _)| c <= group.container);
        let seeds = self.seed_count[g] as usize;
        let entry_dirty = self.containers.entry_dirty(group.container);
        if seeds == 0 && from == to && !entry_dirty {
            return;
        }
        if (seeds + to - from) * 4 > hi - lo {
            // Every footprint is current: the tree built again, every
            // entry layered and the group closed whole.
            self.boxes.clear();
            report.walked += (hi - lo) as u32;
            for e in lo..hi {
                let entry = self.entries[e];
                let foot = if entry & GROUP == 0 {
                    runs[painter[entry as usize].run as usize].foot
                } else {
                    self.groups[(entry & !GROUP) as usize].foot
                };
                self.boxes.push(foot);
            }
            self.trees[g].build(self.boxes.iter().copied());
            self.full_pass(g, painter, runs, report);
            report.fallbacks += u32::from(hi - lo > 64);
            clear_bits(&mut self.seeds, lo, hi);
            self.whole[g] = true;
            self.close_group(g, painter, runs, report);
            return;
        }
        let tree = &self.trees[g];
        for &(_, foot) in &self.vacated[from..to] {
            tree.query(0, hi - lo, &foot, |at| set_bit(&mut self.marks, lo + at));
        }
        let start = self.touched.len() as u32;
        let (processed, whole) = self.marked_pass(g, painter, runs, report);
        let end = self.touched.len() as u32;
        self.touched_at[g] = (start, end);
        if whole {
            // Gone whole past a quarter: its offsets past the cursor were
            // not noted as touched, so it is closed and rebased whole.
            clear_bits(&mut self.seeds, lo, hi);
            self.whole[g] = true;
            self.close_group(g, painter, runs, report);
            return;
        }
        for at in start..end {
            let e = self.touched[at as usize].0 as usize;
            self.seeds[e / 64] &= !(1 << (e % 64));
        }
        if processed || entry_dirty {
            self.close_incremental(g, painter, runs, report);
        }
    }

    /// Group `g`'s changed offsets back into its runs' caches, its profile
    /// moved by them, and its entry footprint; a change to either makes it
    /// a seed in its parent. The profile is walked whole only when an
    /// entry that held a kind's highest or lowest offset left it, or a
    /// child's profile changed.
    fn close_incremental(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        report: &mut LayerReport,
    ) {
        let group = self.groups[g];
        let (mut top, mut bot) = (group.top, group.bot);
        let mut walk = false;
        let (start, end) = self.touched_at[g];
        for at in start..end {
            let (e, old) = self.touched[at as usize];
            let e = e as usize;
            let entry = self.entries[e];
            let off = self.off[e];
            if entry & GROUP == 0 {
                let p = &painter[entry as usize];
                let info = &mut runs[p.run as usize];
                info.layer = off;
                info.group = group.key;
                // A run that changes kind is a structural change: its slot
                // is the one the profile counted it in.
                let slot = p.slot as usize;
                walk |= moved_top(&mut top[slot], old, off) | moved_bot(&mut bot[slot], old, off);
            } else {
                let child = &self.groups[(entry & !GROUP) as usize];
                if child.profile_at == self.now {
                    walk = true;
                    continue;
                }
                for k in 0..S {
                    if child.top[k] != NO_TOP {
                        walk |= moved_top(&mut top[k], old + child.top[k], off + child.top[k])
                            | moved_bot(&mut bot[k], old + child.bot[k], off + child.bot[k]);
                    }
                }
            }
        }
        if walk {
            self.close_group(g, painter, runs, report);
            return;
        }
        let foot = self.entry_foot(g);
        self.settle(g, foot, top, bot, report);
    }

    /// The painter entries of the runs on row `row` as of the last
    /// structural update (none past the row index): in painter order after
    /// a cut; after a patched cut an entry it moved is at the head, so
    /// callers read the list as a set.
    pub(crate) fn row_entries(&self, row: u32) -> RowEntries<'_> {
        RowEntries {
            next: &self.row_next,
            at: self.row_head.get(row as usize).copied().unwrap_or(NO_ENTRY),
        }
    }

    /// Total `geom()` evaluations performed by `Containers::update` (for
    /// verifying `O(|dirty subtree|)` updates and zero calls on sub-pixel
    /// scroll no-ops).
    #[cfg(any(test, feature = "testing"))]
    pub(crate) const fn geom_calls(&self) -> u64 {
        self.containers.geom_calls
    }

    /// Row `row`'s container: itself for a container row, else the nearest
    /// one above it, or [`ROOT`].
    pub(crate) fn container_of(&self, row: u32) -> u32 {
        self.containers.at(row).container
    }

    /// Each group as its container, its entries and the union of their
    /// footprints in the container's units.
    pub(crate) fn group_hulls(&self) -> impl Iterator<Item = (u32, u32, Bounds)> + '_ {
        self.groups
            .iter()
            .zip(&self.trees)
            .map(|(group, tree)| (group.container, group.end - group.first, tree.total()))
    }

    /// The epochs: one more than the effect barriers.
    pub(crate) fn epochs(&self) -> usize {
        self.max_layer.len().max(1)
    }

    /// Painter entry `p`'s epoch (a run's; a barrier's is not asked).
    pub(crate) fn epoch_of(&self, p: u32) -> u32 {
        self.group_of
            .get(p as usize)
            .and_then(|&g| self.groups.get(g as usize))
            .map_or(0, |group| group.epoch)
    }

    /// The painter entries of the runs whose footprints meet the device box
    /// `rect`, unsorted, into `hits`: each epoch's root group queried with
    /// it, and each child group it meets with it mapped into the child's
    /// container units (the container row's resolved map inverted). A run
    /// draws only inside its footprint, so every run that can draw a pixel
    /// of `rect` is found. False when more are found than `hits` or `found`
    /// (a group's scratch) has room for: nothing grows.
    pub(crate) fn hits(
        &self,
        rect: &Bounds,
        rows: &Rows,
        found: &mut Vec<u32>,
        stack: &mut Vec<u32>,
        hits: &mut Vec<u32>,
    ) -> bool {
        stack.clear();
        stack.extend(self.roots.iter().rev());
        while let Some(g) = stack.pop() {
            let group = &self.groups[g as usize];
            let query = if group.container == ROOT {
                *rect
            } else {
                into_units(&rows.now(group.container).affine, rect)
            };
            found.clear();
            let mut room = true;
            self.trees[g as usize].query(0, (group.end - group.first) as usize, &query, |at| {
                if found.len() < found.capacity() {
                    found.push(at as u32);
                } else {
                    room = false;
                }
            });
            if !room {
                return false;
            }
            for &at in found.iter() {
                let entry = self.entries[(group.first + at) as usize];
                if entry & GROUP != 0 {
                    if stack.len() == stack.capacity() {
                        return false;
                    }
                    stack.push(entry & !GROUP);
                } else if hits.len() < hits.capacity() {
                    hits.push(entry);
                } else {
                    return false;
                }
            }
        }
        true
    }

    /// Cut the painter list into groups, and index its entries by row.
    fn build_groups(&mut self, painter: &[PRun], runs: &[RunInfo], max_rows: usize) {
        // The last cut's groups and offsets, for the carry (F-764 A1), and
        // its entries, their identities and its trees, for the groups kept
        // whole (F-764 A2).
        std::mem::swap(&mut self.groups, &mut self.old_groups);
        std::mem::swap(&mut self.off, &mut self.old_off);
        std::mem::swap(&mut self.entries, &mut self.old_entries);
        std::mem::swap(&mut self.ids, &mut self.old_ids);
        std::mem::swap(&mut self.trees, &mut self.old_trees);
        std::mem::swap(&mut self.barrier_ids, &mut self.old_barrier_ids);
        self.barrier_ids.clear();
        self.groups.clear();
        self.carry.clear();
        self.clean.clear();
        self.pair_ids.clear();
        self.left_keys.clear();
        self.roots.clear();
        self.pairs.clear();
        self.stack.clear();
        self.barriers.clear();
        self.group_of.clear();
        self.group_of.resize(painter.len(), NO_GROUP);
        self.pos_of.clear();
        self.pos_of.resize(painter.len(), 0);
        // Where the current segment's entries start.
        let mut seg_first = 0;
        let mut epoch = 0;
        for (p, entry) in painter.iter().enumerate() {
            if p == 0 || painter[p - 1].seg != entry.seg {
                seg_first = p;
            }
            if entry.slot == BARRIER {
                self.barriers.push(p as u32);
                self.barrier_ids.push(run_id(entry.seg, p - seg_first));
                self.stack.clear();
                epoch += 1;
                continue;
            }
            let info = &runs[entry.run as usize];
            let container = self.containers.get(info.row).container;
            // A run whose container changed through the rows alone (the
            // store vacates only the runs it rewrites) leaves its footprint
            // in the old one (F-789).
            if info.container != container && info.container != NO_CONTAINER {
                self.depart(info.container, info.foot);
            }
            let top = self
                .stack
                .last()
                .map(|&g| self.groups[g as usize].container);
            if top != Some(container) {
                // The container's chain, the root first.
                self.chain.clear();
                let mut at = container;
                while at != ROOT && self.chain.len() < MAX_DEPTH {
                    self.chain.push(at);
                    at = self.containers.parent_of(at);
                }
                self.chain.push(ROOT);
                self.chain.reverse();
                let mut common = 0;
                while common < self.stack.len()
                    && common < self.chain.len()
                    && self.groups[self.stack[common] as usize].container == self.chain[common]
                {
                    common += 1;
                }
                self.stack.truncate(common);
                // The groups this run opens may carry the last cut's under
                // their keys only if it kept its place and its group: a
                // stale run is new, rewritten, moved in painter's order or
                // of a reused segment index (F-764 A1). The key half is a
                // guard the stale half already covers (the store resets a
                // run it vacates): no case is known that it alone catches.
                let kept = !info.stale
                    && info.group == group_key(entry.seg, p - seg_first, self.chain.len() - 1);
                for depth in common..self.chain.len() {
                    let container = self.chain[depth];
                    let g = self.groups.len() as u32;
                    let parent = self.stack.last().copied().unwrap_or(NO_GROUP);
                    self.groups.push(Group {
                        container,
                        parent,
                        key: group_key(entry.seg, p - seg_first, depth),
                        first: 0,
                        end: 0,
                        at: 0,
                        top: [NO_TOP; S],
                        bot: [NO_BOT; S],
                        foot: EMPTY,
                        base: 0,
                        epoch,
                        profile_at: 0,
                    });
                    self.carry.push(if kept { CANDIDATE } else { NO_GROUP });
                    self.clean.push(true);
                    if parent == NO_GROUP {
                        self.roots.push(g);
                    } else {
                        self.pairs.push((parent, GROUP | g));
                        self.pair_ids
                            .push(group_key(entry.seg, p - seg_first, depth));
                    }
                    self.stack.push(g);
                }
            }
            let g = *self.stack.last().expect("a group is open");
            self.pairs.push((g, p as u32));
            self.pair_ids.push(run_id(entry.seg, p - seg_first));
            self.group_of[p] = g;
            let key = self.groups[g as usize].key;
            if !info.stale && info.container == container {
                self.note_left(info.group, key);
            }
            if info.stale
                || info.container != container
                || info.group != key
                || self.containers.row_dirty(info.row)
            {
                self.clean[g as usize] = false;
            }
        }
        self.left_keys.sort_unstable();
        self.left_keys.dedup();
        let entries = self.place_entries();
        if self.trees.len() < self.groups.len() {
            self.trees
                .resize_with(self.groups.len(), BoundsTree::default);
        }
        self.size_for_cut(entries, max_rows);
        self.carry_children();
        self.index_rows(painter, runs, max_rows);
    }

    /// A clean run cached under group key `was` sits in a group of key
    /// `now`: when they differ, the group it was in was split around it,
    /// and `was` is noted ([`Self::left_keys`]; consecutive runs share
    /// one), while the reserve holds.
    fn note_left(&mut self, was: u64, now: u64) {
        if was == now || self.left_keys.last() == Some(&was) {
            return;
        }
        if self.left_keys.len() < self.left_keys.capacity() {
            self.left_keys.push(was);
        } else {
            self.departed_over = true;
        }
    }

    /// The cut's entries by group, in painter's order within each (a
    /// stable counting sort of `pairs`), and their identities, with each
    /// group's range, each child's place in its parent and each run's
    /// position; how many.
    fn place_entries(&mut self) -> usize {
        for &(g, _) in &self.pairs {
            self.groups[g as usize].end += 1;
        }
        let mut at = 0;
        for group in &mut self.groups {
            let len = group.end;
            group.first = at;
            group.end = at;
            at += len;
        }
        self.entries.clear();
        self.entries.resize(at as usize, 0);
        self.ids.clear();
        self.ids.resize(at as usize, 0);
        self.off.clear();
        self.off.resize(at as usize, 0);
        self.prev.clear();
        self.prev.resize(at as usize, EMPTY);
        self.parents.clear();
        self.parents.resize(self.groups.len().div_ceil(64), 0);
        for (&(g, entry), &id) in self.pairs.iter().zip(&self.pair_ids) {
            let group = &mut self.groups[g as usize];
            let pos = group.end;
            group.end += 1;
            self.entries[pos as usize] = entry;
            self.ids[pos as usize] = id;
            if entry & GROUP != 0 {
                self.groups[(entry & !GROUP) as usize].at = pos;
                set_bit(&mut self.parents, g as usize);
            } else {
                self.pos_of[entry as usize] = pos;
            }
        }
        at as usize
    }

    /// A footprint the cut vacates ([`Self::departed`]), while it holds.
    fn depart(&mut self, container: u32, foot: Bounds) {
        if self.departed.len() < self.departed.capacity() {
            self.departed.push((container, foot));
        } else {
            self.departed_over = true;
        }
    }

    /// Match this cut's groups to the last cut's (F-764 A1): a candidate
    /// ([`CANDIDATE`]) found under its key, with the same container and,
    /// for a child, the same parent (key and container), or a root found
    /// as a root, carries the old group's entry footprint and profile, so
    /// its close settles against them and marks it a seed in its parent
    /// only on a change; a child's offset is read back in
    /// [`Self::layer_group`]. A group whose entries are the old group's, by
    /// identity and in order, carries each child in its place that kept its
    /// container, whatever that child's opening run (F-764 A2: one place in
    /// one unchanged list), and is kept whole when it also passes
    /// [`Self::keep`]'s other tests. Each child of the last cut that nothing
    /// carries leaves its entry footprint in its old parent's container
    /// ([`Self::departed`]): one that left, moved in painter's order, was
    /// renewed or went to another parent (F-789). The groups are found
    /// through their segment's stretch, with the group after the last match
    /// tried first (a cut that changes little keeps the order).
    fn carry_children(&mut self) {
        for &seg in &self.seg_used {
            self.seg_groups[seg as usize] = (NO_GROUP, NO_GROUP);
        }
        self.seg_used.clear();
        for (o, old) in self.old_groups.iter().enumerate() {
            let seg = (old.key >> 32) as usize;
            if seg >= self.seg_groups.len() {
                self.seg_groups.resize(seg + 1, (NO_GROUP, NO_GROUP));
            }
            let stretch = &mut self.seg_groups[seg];
            if stretch.0 == NO_GROUP {
                *stretch = (o as u32, o as u32 + 1);
                self.seg_used.push(seg as u32);
            } else if stretch.1 == o as u32 {
                stretch.1 += 1;
            }
            // A segment's groups out of one stretch: those past it are not
            // found, so not carried (their entries are vacated).
        }
        self.taken.clear();
        self.taken.resize(self.old_groups.len().div_ceil(64), 0);
        self.keep.clear();
        self.keep.resize(self.groups.len().div_ceil(64), 0);
        self.cut_carried = 0;
        let mut next = 0;
        for g in 0..self.groups.len() {
            let o = match self.carry[g] {
                CANDIDATE => self.find_old(g, &mut next),
                // None, or a child its parent carried in its place.
                o => o,
            };
            self.carry[g] = o;
            if o == NO_GROUP {
                self.uncarried.push(g as u32);
                continue;
            }
            next = o as usize + 1;
            let o = o as usize;
            set_bit(&mut self.taken, o);
            let (foot, top, bot, profile_at, base) = {
                let old = &self.old_groups[o];
                (old.foot, old.top, old.bot, old.profile_at, old.base)
            };
            let group = &mut self.groups[g];
            group.foot = foot;
            group.top = top;
            group.bot = bot;
            group.profile_at = profile_at;
            // A group kept whole and not rebased keeps its base (F-771
            // step 3); one layered is rebased whole whatever it holds.
            group.base = base;
            self.cut_carried += u32::from(group.parent != NO_GROUP);
            if !self.keep_whole(g, o) {
                self.take_tree(g, o);
            }
        }
        // The last cut's children nothing took, by the clear bits of
        // `taken` (a cut that changes little takes nearly every one).
        let olds = self.old_groups.len();
        for word in 0..self.taken.len() {
            let mut free = !self.taken[word];
            while free != 0 {
                let o = word * 64 + free.trailing_zeros() as usize;
                free &= free - 1;
                if o >= olds {
                    break;
                }
                let old = &self.old_groups[o];
                if old.parent != NO_GROUP && !bounds_tree::is_empty(&old.foot) {
                    let (container, foot) =
                        (self.old_groups[old.parent as usize].container, old.foot);
                    self.depart(container, foot);
                }
            }
        }
        // After the departures: it marks the old groups whose trees it
        // takes as taken.
        self.reuse_trees();
    }

    /// Group `g`, built whole on this cut, takes the last cut's tree `o`
    /// when it holds more nodes than the tree at `g`'s place (F-813): only
    /// its buffer is used (the build overwrites it), so `g` builds into the
    /// larger of the two buffers.
    fn take_tree(&mut self, g: usize, o: usize) {
        if self.old_trees[o].capacity() > self.trees[g].capacity() {
            std::mem::swap(&mut self.trees[g], &mut self.old_trees[o]);
        }
    }

    /// The groups of the cut that carry none of the last cut's
    /// ([`Self::uncarried`]) take the trees of the last cut's groups that
    /// nothing took (F-813): the one under the group's own key first (a
    /// group whose opening run was rewritten is not carried, but its old
    /// group's tree fits it), found as [`Self::find_old`] finds one, then
    /// the others in order, each through [`Self::take_tree`]. Without
    /// this, and without the carried groups built whole taking their old
    /// group's tree, the tree at a group's place is whatever a kept group
    /// left there, which moves a place at each cut that adds or removes a
    /// group before it (a key board's fades do, on most cuts).
    fn reuse_trees(&mut self) {
        let (mut left, mut next) = (0, 0);
        for at in 0..self.uncarried.len() {
            let g = self.uncarried[at] as usize;
            let key = self.groups[g].key;
            let found = if self.old_groups.get(next).is_some_and(|old| old.key == key) {
                Some(next)
            } else {
                self.old_by_key(key)
            };
            if let Some(o) = found {
                next = o + 1;
            }
            match found {
                Some(o) if !bit(&self.taken, o) => {
                    set_bit(&mut self.taken, o);
                    self.take_tree(g, o);
                }
                _ => {
                    self.uncarried[left] = g as u32;
                    left += 1;
                }
            }
        }
        let olds = self.old_groups.len();
        let (mut word, mut free) = (0, 0u64);
        for at in 0..left {
            while free == 0 {
                let Some(&taken) = self.taken.get(word) else {
                    return;
                };
                free = !taken;
                word += 1;
            }
            let o = (word - 1) * 64 + free.trailing_zeros() as usize;
            if o >= olds {
                return;
            }
            free &= free - 1;
            self.take_tree(self.uncarried[at] as usize, o);
        }
    }

    /// The last cut's group under `key`, through its segment's stretch.
    fn old_by_key(&self, key: u64) -> Option<usize> {
        let (first, end) = self
            .seg_groups
            .get((key >> 32) as usize)
            .copied()
            .unwrap_or((NO_GROUP, NO_GROUP));
        if first == NO_GROUP {
            return None;
        }
        let stretch = &self.old_groups[first as usize..end as usize];
        let at = stretch.partition_point(|old| old.key < key);
        (stretch.get(at).is_some_and(|old| old.key == key)).then_some(first as usize + at)
    }

    /// The last cut's group candidate `g` carries ([`Self::carry_children`]),
    /// or [`NO_GROUP`]: found under its key (the group after the last match
    /// first, `next`), with the same container, and either both roots or
    /// both children of parents of one key and container.
    ///
    /// Inlined in both callers, a cut's group loop and a patch's: called
    /// from two places, it was no longer inlined in the cut's loop, which
    /// cost every hovered key's cut a call per group (F-771 step 4a).
    #[expect(
        clippy::inline_always,
        reason = "called by the cut's group loop and the patch: outlined, it read on every hover's cut"
    )]
    #[inline(always)]
    fn find_old(&self, g: usize, next: &mut usize) -> u32 {
        let (key, parent, container) = {
            let group = &self.groups[g];
            (group.key, group.parent, group.container)
        };
        let found = if self.old_groups.get(*next).is_some_and(|old| old.key == key) {
            Some(*next)
        } else {
            self.old_by_key(key)
        };
        let Some(o) = found else {
            return NO_GROUP;
        };
        *next = o + 1;
        let old = &self.old_groups[o];
        if old.container != container || (old.parent == NO_GROUP) != (parent == NO_GROUP) {
            return NO_GROUP;
        }
        if parent != NO_GROUP {
            let (now, was) = (
                &self.groups[parent as usize],
                &self.old_groups[old.parent as usize],
            );
            if now.key != was.key || now.container != was.container {
                return NO_GROUP;
            }
        }
        o as u32
    }

    /// Group `g`, carrying the last cut's group `o`: when its entries are
    /// `o`'s, by identity and in order, each child in its place that kept
    /// its container carries the old one there, and `g` is kept whole
    /// ([`Self::keep`]) when every child did, its run entries are clean
    /// ([`Self::clean`]) and no run left it: it takes `o`'s tree and
    /// offsets. Its container's entry is tested once the cut is done
    /// ([`Self::confirm_keep`]). Whether `g` is kept.
    ///
    /// Of these tests, the clean runs' row and the children's carry are
    /// what a cut needs; the others are guards that no case is known to
    /// need: a run's identity given clean runs (a clean run kept its
    /// segment's place and its group), a child's key at its place (another
    /// child there would be measured against the old one, as soundly) and
    /// the left keys (a run that left changes the identities). The epoch
    /// is not tested: a barrier added or removed before a group moves its
    /// base, never its offsets, so an effect window that opens keeps the
    /// groups past it; such a cut computes the bases and absolute layers
    /// whole ([`Self::can_rebase`]).
    ///
    /// Inlined in both callers, as [`Self::find_old`] is.
    #[expect(
        clippy::inline_always,
        reason = "called by the cut's group loop and the patch: outlined, it read on every hover's cut"
    )]
    #[inline(always)]
    fn keep_whole(&mut self, g: usize, o: usize) -> bool {
        let (group, old) = (self.groups[g], self.old_groups[o]);
        let (lo, hi) = (group.first as usize, group.end as usize);
        let (old_lo, old_hi) = (old.first as usize, old.end as usize);
        if hi - lo != old_hi - old_lo || self.ids[lo..hi] != self.old_ids[old_lo..old_hi] {
            return false;
        }
        let mut keep = self.clean[g] && self.left_keys.binary_search(&group.key).is_err();
        // Only a parent's entries hold children to carry (a board's root
        // of runs is walked no further).
        if bit(&self.parents, g) {
            for at in 0..hi - lo {
                let entry = self.entries[lo + at];
                if entry & GROUP == 0 {
                    continue;
                }
                // One identity: a child group there too, of the same key.
                let (child, was) = (
                    (entry & !GROUP) as usize,
                    self.old_entries[old_lo + at] & !GROUP,
                );
                debug_assert_eq!(self.old_entries[old_lo + at] & GROUP, GROUP);
                if self.groups[child].container == self.old_groups[was as usize].container {
                    self.carry[child] = was;
                } else {
                    keep = false;
                }
            }
        }
        if !keep {
            return false;
        }
        set_bit(&mut self.keep, g);
        std::mem::swap(&mut self.trees[g], &mut self.old_trees[o]);
        self.off[lo..hi].copy_from_slice(&self.old_off[old_lo..old_hi]);
        true
    }

    /// Sized at a cut of `entries` entries, so a frame without a structural
    /// change allocates nothing: each group's seed count, touched range and
    /// whole flag (clear between updates: an incremental update clears what
    /// it set), the work lists (clear too), the container chain, the groups
    /// that carry none of the last cut's, the entries a frame touches (each
    /// at most once) or a query finds, and the vacated footprints it checks
    /// (at most a quarter of the entries, past which it layers every group
    /// whole).
    fn size_for_cut(&mut self, entries: usize, max_rows: usize) {
        let groups = self.groups.len();
        self.seed_count.resize(groups, 0);
        self.touched_at.resize(groups, (0, 0));
        self.whole.resize(groups, false);
        self.work.resize(groups.div_ceil(64), 0);
        self.rebase.resize(groups.div_ceil(64), 0);
        // The last cut's chain, cleared through the heads it set (and the
        // bits a patch's links set, [`Self::link_chains`]).
        for &slot in &self.chain_used {
            self.chain_head[slot as usize] = NO_GROUP;
        }
        if self.chains_linked {
            for &slot in &self.chain_used {
                self.chain_listed[slot as usize / 64] = 0;
            }
        }
        self.chains_linked = false;
        self.chain_used.clear();
        if self.chain_head.len() != max_rows + 1 {
            self.chain_head.clear();
            self.chain_head.resize(max_rows + 1, NO_GROUP);
            self.chain_listed.clear();
            self.chain_listed.resize((max_rows + 1).div_ceil(64), 0);
        }
        self.chain_next.clear();
        self.chain_next.reserve(groups);
        self.chain_used.reserve(groups);
        // Headroom for the patched cuts until the next cut (F-771 4a): a
        // patch that would pass a capacity falls back to a cut instead.
        self.headroom(groups, entries);
        self.uncarried.clear();
        self.uncarried.reserve(groups);
        self.chained = false;
        self.touched.clear();
        self.touched.reserve(entries);
        self.cands.clear();
        self.cands.reserve(entries);
        self.vacated.clear();
        self.vacated.reserve(entries / 4);
        // The next cut's departed footprints or left keys past a quarter of
        // its entries layer it whole: room for that many, so none
        // allocates.
        let room = entries / 4 + 1;
        self.departed
            .reserve(room.saturating_sub(self.departed.len()));
        self.left_keys
            .reserve(room.saturating_sub(self.left_keys.len()));
    }

    /// The painter entries by row, as one list a row ([`Self::row_entries`]),
    /// keeping `BARRIER` entries so moving an effect's row reaches its
    /// barrier in O(1) without scanning the painter list. One pass from the
    /// last entry back puts each entry at its row's head, so every list
    /// reads in painter order; only the heads the last index set are reset
    /// first, so nothing here walks the rows the table holds (F-764 C: the
    /// counting sort's pass over them was most of its cost at 10,000 keys).
    fn index_rows(&mut self, painter: &[PRun], runs: &[RunInfo], max_rows: usize) {
        // A painter index is below `GROUP` (1 << 31), so `NO_ENTRY` can end
        // a list.
        debug_assert!(painter.len() < NO_ENTRY as usize);
        if self.row_head.len() == max_rows {
            for &row in &self.rows_used {
                self.row_head[row as usize] = NO_ENTRY;
            }
            // The bits a patch's links set ([`Self::link_rows`]).
            if self.rows_linked {
                for &row in &self.rows_used {
                    self.row_listed[row as usize / 64] = 0;
                }
            }
        } else {
            // The first index, or a new row capacity (fixed per window).
            self.row_head.clear();
            self.row_head.resize(max_rows, NO_ENTRY);
            self.row_listed.clear();
            self.row_listed.resize(max_rows.div_ceil(64), 0);
        }
        self.rows_used.clear();
        // Room for the rows a patched cut's entries move onto (F-771 4a).
        self.rows_used
            .reserve(painter.len().min(max_rows) + painter.len() / 8 + 64);
        // An entry whose row is past the table is on no list, so its slot
        // is never read: only growth is filled.
        if self.row_next.len() < painter.len() {
            self.row_next.resize(painter.len(), NO_ENTRY);
        }
        // Room for the links the first patch fills, by painter entry.
        for list in [&mut self.row_of, &mut self.row_prev] {
            list.reserve(painter.len().saturating_sub(list.len()));
        }
        for (p, entry) in painter.iter().enumerate().rev() {
            let row = runs[entry.run as usize].row;
            if let Some(head) = self.row_head.get_mut(row as usize) {
                if *head == NO_ENTRY {
                    self.rows_used.push(row);
                }
                self.row_next[p] = *head;
                *head = p as u32;
            }
        }
        self.rows_linked = false;
        // What the next index's reset relies on: every head set is a row
        // used (a full walk, in debug builds only).
        debug_assert_eq!(
            self.row_head
                .iter()
                .filter(|&&head| head != NO_ENTRY)
                .count(),
            self.rows_used.len(),
        );
    }

    /// Entry `e` as the passes read it, once per entry: its run's slot,
    /// and its run's row and bounds when the run is exact ([`exact_run`],
    /// cached in `RunInfo::exact`); neither for a group.
    #[inline]
    fn entry(&self, e: usize, painter: &[PRun], runs: &[RunInfo]) -> Entry {
        let entry = self.entries[e];
        if entry & GROUP != 0 {
            return Entry {
                slot: None,
                tight: None,
            };
        }
        let p = &painter[entry as usize];
        let info = &runs[p.run as usize];
        Entry {
            slot: Some(p.slot),
            tight: info.exact.then_some((info.row, info.bounds)),
        }
    }

    /// The least offset entry `e` (read as `me`) may take after entry `j`,
    /// whose footprint overlaps it: none when both are exact runs of one row
    /// whose bounds share no interior point, as their pixels never meet;
    /// else [`Self::contrib`]'s, a run's after a run's without its call.
    #[expect(
        clippy::inline_always,
        reason = "outlined, it took list_2k_resize to 4.7 % more instructions"
    )]
    #[inline(always)]
    fn after(&self, j: usize, e: usize, me: &Entry, painter: &[PRun], runs: &[RunInfo]) -> i32 {
        let entry = self.entries[j];
        if entry & GROUP == 0 {
            let p = &painter[entry as usize];
            if let Some((row, bounds)) = me.tight {
                let info = &runs[p.run as usize];
                if info.exact && info.row == row && apart(&info.bounds, &bounds) {
                    return i32::MIN;
                }
            }
            if let Some(slot) = me.slot {
                return self.off[j] + i32::from(p.slot != slot);
            }
        }
        self.contrib(j, e, painter)
    }

    /// The slot of the run at entry `e`, or `None` for a group.
    fn slot_of(&self, e: usize, painter: &[PRun]) -> Option<usize> {
        let entry = self.entries[e];
        (entry & GROUP == 0).then(|| painter[entry as usize].slot as usize)
    }

    /// The least offset entry `e` may take after entry `j`, which overlaps
    /// it: every run in `e` at least its own kind's step above every run
    /// in `j`.
    fn contrib(&self, j: usize, e: usize, painter: &[PRun]) -> i32 {
        let (a, b) = (self.slot_of(j, painter), self.slot_of(e, painter));
        if let (Some(a), Some(b)) = (a, b) {
            return self.off[j] + i32::from(a != b);
        }
        let profile = |at: usize, kind: Option<usize>| match kind {
            Some(slot) => {
                let mut top = [NO_TOP; S];
                let mut bot = [NO_BOT; S];
                top[slot] = 0;
                bot[slot] = 0;
                (top, bot)
            }
            None => {
                let group = &self.groups[(self.entries[at] & !GROUP) as usize];
                (group.top, group.bot)
            }
        };
        let (top, _) = profile(j, a);
        let (_, bot) = profile(e, b);
        let mut best = 0;
        for (m, &high) in top.iter().enumerate() {
            if high == NO_TOP {
                continue;
            }
            for (k, &low) in bot.iter().enumerate() {
                if low != NO_BOT {
                    best = best.max(self.off[j] + high + i32::from(m != k) - low);
                }
            }
        }
        best
    }

    /// Footprints, then layers, then the profile and entry footprint of
    /// group `g`, whose children are done.
    fn layer_group(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        full: bool,
        structure: bool,
        report: &mut LayerReport,
    ) {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        let seeds = self.entry_footprints(g, painter, runs, structure, report);
        if structure || seeds * 4 > hi - lo {
            // Built whole in one pass: cheaper than setting a quarter of the
            // leaves one by one, each with its path to the root.
            self.trees[g].build(self.boxes.iter().copied());
        }
        if structure {
            // Runs that keep their group keep their cached offset, and
            // carried children theirs (F-764 A1).
            for e in lo..hi {
                let entry = self.entries[e];
                self.off[e] = if entry & GROUP == 0 {
                    runs[painter[entry as usize].run as usize].layer
                } else {
                    match self.carry[(entry & !GROUP) as usize] {
                        NO_GROUP => 0,
                        o => self.old_off[self.old_groups[o as usize].at as usize],
                    }
                };
            }
        } else if seeds * 4 <= hi - lo {
            for e in lo..hi {
                if bit(&self.seeds, e) {
                    self.trees[g].set(e - lo, self.boxes[e - lo]);
                }
            }
        }
        // The footprints vacated in this group's container.
        let from = self.vacated.partition_point(|&(c, _)| c < group.container);
        let to = self.vacated.partition_point(|&(c, _)| c <= group.container);
        // A group a clean run left on this cut ([`Self::left_keys`]).
        let left = structure && self.left_keys.binary_search(&group.key).is_ok();
        let processed = if full || left || (seeds + to - from) * 4 > hi - lo {
            self.full_pass(g, painter, runs, report);
            report.fallbacks += u32::from(!full && hi - lo > 64);
            true
        } else {
            let tree = &self.trees[g];
            for &(_, foot) in &self.vacated[from..to] {
                tree.query(0, hi - lo, &foot, |at| set_bit(&mut self.marks, lo + at));
            }
            self.marked_pass(g, painter, runs, report).0
        };
        // This group's seed bits are spent.
        clear_bits(&mut self.seeds, lo, hi);
        if processed || structure || self.containers.entry_dirty(group.container) {
            self.close_group(g, painter, runs, report);
        }
    }

    /// The entry footprints of group `g` into `boxes` (computed again for
    /// runs whose cache is stale or whose container geometry changed),
    /// their old ones into `prev`, and the seeds marked; how many seeds.
    fn entry_footprints(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        structure: bool,
        report: &mut LayerReport,
    ) -> usize {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        let px = self.containers.px(group.container);
        let mut seeds = 0usize;
        report.walked += (hi - lo) as u32;
        self.boxes.clear();
        for e in lo..hi {
            let entry = self.entries[e];
            let (foot, seed) = if entry & GROUP == 0 {
                let info = &mut runs[painter[entry as usize].run as usize];
                let same = info.container == group.container;
                let was = if same { info.foot } else { EMPTY };
                self.prev[e] = was;
                if info.stale || !same || self.containers.row_dirty(info.row) {
                    let geom = self.containers.at(info.row);
                    let foot = footprint(info, &geom.to_container, px);
                    let exact = exact_run(info, geom);
                    report.footprints += 1;
                    let seed =
                        info.stale || foot != was || exact != info.exact || info.group != group.key;
                    info.foot = foot;
                    info.exact = exact;
                    info.container = group.container;
                    info.stale = false;
                    (foot, seed)
                } else {
                    (info.foot, info.group != group.key)
                }
            } else {
                let c = (entry & !GROUP) as usize;
                let child = &self.groups[c];
                // A child new to the cut is a seed. One carried from the last
                // (F-764 A1) or kept since it is a seed only when its entry
                // footprint or profile changed (its settle set the bit), with
                // the old footprint as `prev`, so the pass reaches what it
                // left (F-789).
                let (old, fresh) = if !structure {
                    (self.trees[g].get(e - lo), false)
                } else if self.carry[c] == NO_GROUP {
                    (EMPTY, true)
                } else {
                    (self.old_groups[self.carry[c] as usize].foot, false)
                };
                self.prev[e] = old;
                (
                    child.foot,
                    fresh || child.foot != old || bit(&self.seeds, e),
                )
            };
            if seed {
                set_bit(&mut self.seeds, e);
                set_bit(&mut self.marks, e);
                seeds += 1;
            }
            self.boxes.push(foot);
        }
        seeds
    }

    /// Group `g`'s offsets back into its runs' caches, then its profile and
    /// entry footprint; a change to either makes it a seed in its parent.
    fn close_group(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &mut [RunInfo],
        report: &mut LayerReport,
    ) {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        let mut top = [NO_TOP; S];
        let mut bot = [NO_BOT; S];
        report.walked += (hi - lo) as u32;
        for e in lo..hi {
            let entry = self.entries[e];
            let off = self.off[e];
            if entry & GROUP == 0 {
                let p = &painter[entry as usize];
                let info = &mut runs[p.run as usize];
                info.layer = off;
                info.group = group.key;
                let slot = p.slot as usize;
                top[slot] = top[slot].max(off);
                bot[slot] = bot[slot].min(off);
            } else {
                let child = &self.groups[(entry & !GROUP) as usize];
                for k in 0..S {
                    if child.top[k] != NO_TOP {
                        top[k] = top[k].max(off + child.top[k]);
                        bot[k] = bot[k].min(off + child.bot[k]);
                    }
                }
            }
        }
        let foot = self.entry_foot(g);
        self.settle(g, foot, top, bot, report);
    }

    /// Group `g`'s entry footprint in its parent's units: its viewport's
    /// where it has one, else its content's union mapped up.
    fn entry_foot(&self, g: usize) -> Bounds {
        let group = &self.groups[g];
        if group.parent == NO_GROUP {
            return EMPTY;
        }
        let geom = self.containers.get(group.container);
        match geom.viewport {
            Some(foot) => foot,
            None => {
                let total = self.trees[g].total();
                if bounds_tree::is_empty(&total) {
                    EMPTY
                } else {
                    map_box(&geom.to_parent, &total)
                }
            }
        }
    }

    /// Give group `g` its entry footprint and profile; a change to either
    /// makes it a seed in its parent (in an incremental update, or on a cut
    /// whose parent is kept whole, with its parent's tree leaf set, as the
    /// parent is not walked).
    fn settle(
        &mut self,
        g: usize,
        foot: Bounds,
        top: [i32; S],
        bot: [i32; S],
        report: &mut LayerReport,
    ) {
        let now = self.now;
        let group = &mut self.groups[g];
        let profile = group.top != top || group.bot != bot;
        if group.foot == foot && !profile {
            return;
        }
        report.footprints += u32::from(group.foot != foot);
        group.foot = foot;
        group.top = top;
        group.bot = bot;
        if profile {
            group.profile_at = now;
        }
        let (parent, at) = (group.parent, group.at as usize);
        if parent == NO_GROUP {
            return;
        }
        // On a cut, a kept parent is not walked either (F-764 A2).
        let stepwise = if self.cutting {
            bit(&self.keep, parent as usize)
        } else {
            self.stepwise
        };
        if stepwise && !bit(&self.seeds, at) {
            let parent = parent as usize;
            let lo = self.groups[parent].first as usize;
            self.prev[at] = self.trees[parent].get(at - lo);
            self.trees[parent].set(at - lo, foot);
            set_bit(&mut self.marks, at);
            self.seed_count[parent] += 1;
            set_bit(&mut self.work, parent);
        }
        // A seed in its parent.
        set_bit(&mut self.seeds, at);
    }

    /// Layer the marked entries of group `g` in order; an entry whose
    /// offset changes, or a seed, marks the later entries it overlaps (at
    /// its old or new footprint). Whether any entry was marked, and whether
    /// the pass went whole: once it has layered a quarter of the entries of
    /// a group of more than 64 (a change that cascades down a chain of
    /// overlapping entries, as a key's profile through a board of
    /// overlapping keys), the rest is layered by [`Self::full_pass_from`],
    /// which makes at most one query a stretch where this pass makes two
    /// an entry:
    /// the worst cascade costs about a full pass and a quarter of this one,
    /// not this one whole (about twice a full pass). The offsets before the
    /// cursor are final either way; on an incremental update the caller
    /// then treats the group as layered whole. A group of 64 or fewer is
    /// never cut short: its pass is short either way.
    fn marked_pass(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        report: &mut LayerReport,
    ) -> (bool, bool) {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        let mut cursor = lo;
        let mut any = false;
        let mut layered = 0;
        while let Some(e) = take_next(&mut self.marks, cursor, hi) {
            if hi - lo > 64 && layered * 4 > hi - lo {
                self.full_pass_from(g, e, painter, runs, report);
                report.fallbacks += 1;
                return (true, true);
            }
            layered += 1;
            cursor = e + 1;
            any = true;
            let foot = self.trees[g].get(e - lo);
            self.cands.clear();
            let cands = &mut self.cands;
            self.trees[g].query(0, e - lo, &foot, |j| cands.push((lo + j) as u32));
            report.queries += 1;
            let mut best = 0;
            if !self.cands.is_empty() {
                let me = self.entry(e, painter, runs);
                for at in 0..self.cands.len() {
                    let j = self.cands[at] as usize;
                    best = best.max(self.after(j, e, &me, painter, runs));
                }
            }
            report.layers += 1;
            let old = self.off[e];
            let changed = best != old;
            self.off[e] = best;
            let seed = bit(&self.seeds, e);
            if self.stepwise && (changed || seed) {
                self.touched.push((e as u32, old));
            }
            if changed || seed {
                // A seed also reaches what its old footprint overlapped.
                let reach = if seed {
                    bounds_tree::union(&foot, &self.prev[e])
                } else {
                    foot
                };
                let marks = &mut self.marks;
                self.trees[g].query(e - lo + 1, hi - lo, &reach, |at| set_bit(marks, lo + at));
            }
        }
        (any, false)
    }

    /// Layer every entry of group `g` in order ([`Self::full_pass_from`]).
    fn full_pass(
        &mut self,
        g: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        report: &mut LayerReport,
    ) {
        let lo = self.groups[g].first as usize;
        self.full_pass_from(g, lo, painter, runs, report);
    }

    /// Layer the entries of group `g` from `from` on in order, those
    /// before it final: each stretch of one segment's entries, or of child
    /// groups in a row (a board's keys, laid out in painter's order, F-770),
    /// shares one query for the earlier entries, skipped when the stretch
    /// misses the union of every earlier entry (a list's rows, stacked in
    /// painter's order). Exact for any stretch: the query covers every
    /// earlier entry the stretch's union meets, and each entry still keeps
    /// only the candidates and the stretch's earlier entries its own
    /// footprint meets. Clears the group's marks.
    fn full_pass_from(
        &mut self,
        g: usize,
        from: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        report: &mut LayerReport,
    ) {
        let group = self.groups[g];
        let (lo, hi) = (group.first as usize, group.end as usize);
        // A run's segment, `None` for a child group.
        let seg_of = |layering: &Self, e: usize| {
            let entry = layering.entries[e];
            (entry & GROUP == 0).then(|| painter[entry as usize].seg)
        };
        let mut e = from;
        let mut earlier = EMPTY;
        for at in lo..from {
            earlier = bounds_tree::union(&earlier, &self.trees[g].get(at - lo));
        }
        report.walked += (hi - lo) as u32;
        while e < hi {
            let mut end = e + 1;
            // One segment's runs, or child groups in a row (gated below).
            let gated = if let Some(seg) = seg_of(self, e) {
                while end < hi && end - e < STRETCH && seg_of(self, end) == Some(seg) {
                    end += 1;
                }
                false
            } else {
                while end < hi && end - e < STRETCH && self.entries[end] & GROUP != 0 {
                    end += 1;
                }
                true
            };
            let tree = &self.trees[g];
            let mut reach = EMPTY;
            for at in e..end {
                reach = bounds_tree::union(&reach, &tree.get(at - lo));
            }
            self.cands.clear();
            if bounds_tree::overlaps(&earlier, &reach) {
                let cands = &mut self.cands;
                tree.query(0, e - lo, &reach, |j| cands.push((lo + j) as u32));
                report.queries += 1;
            }
            earlier = bounds_tree::union(&earlier, &reach);
            if gated {
                self.layer_stretch::<true>(g, e, end, painter, runs, report);
            } else {
                self.layer_stretch::<false>(g, e, end, painter, runs, report);
            }
            e = end;
        }
        // Every mark of this group is spent.
        clear_bits(&mut self.marks, lo, hi);
    }

    /// Layer the entries `e..end` of one stretch of group `g`, the shared
    /// query's candidates in `self.cands`: each entry keeps only the
    /// candidates and the stretch's earlier entries its own footprint
    /// meets.
    ///
    /// A stretch of child groups (`GATED`, F-770) checks the stretch's
    /// earlier entries only when the entry's footprint meets their union so
    /// far, so a column of keys that overlap nothing skips the loop. One
    /// segment's runs (a row's background, lines and border) usually overlap
    /// one another, so the union would rarely skip and its upkeep costs more
    /// than it saves: they check every earlier run of their stretch, with no
    /// union kept. Two copies of one loop (F-813): with the gate on every
    /// run, a 2k list's resize took about 1.9 % more instructions. Measured
    /// `#[inline]`: `#[inline(always)]` read 0.4 % and 0.7 % more on the two
    /// list resize rows. Part of the copies' gain rests on how the compiler
    /// inlines them into the pass, so a toolchain update may move the list
    /// rows by 0.5 to 1 % with no change here.
    #[inline]
    fn layer_stretch<const GATED: bool>(
        &mut self,
        g: usize,
        e: usize,
        end: usize,
        painter: &[PRun],
        runs: &[RunInfo],
        report: &mut LayerReport,
    ) {
        let lo = self.groups[g].first as usize;
        // The union of the stretch's entries before `at` (groups only): an
        // entry that misses it overlaps none of them.
        let mut before = EMPTY;
        for at in e..end {
            let tree = &self.trees[g];
            let foot = tree.get(at - lo);
            let mut best = 0;
            // The stretch's first entry has no candidate when the earlier
            // entries were not queried.
            if at > e || !self.cands.is_empty() {
                let me = self.entry(at, painter, runs);
                for c in 0..self.cands.len() {
                    let j = self.cands[c] as usize;
                    if bounds_tree::overlaps(&tree.get(j - lo), &foot) {
                        best = best.max(self.after(j, at, &me, painter, runs));
                    }
                }
                if !GATED || bounds_tree::overlaps(&before, &foot) {
                    #[cfg(test)]
                    {
                        self.stretch_checks += (at - e) as u64;
                    }
                    for j in e..at {
                        if bounds_tree::overlaps(&tree.get(j - lo), &foot) {
                            best = best.max(self.after(j, at, &me, painter, runs));
                        }
                    }
                }
            }
            if GATED {
                before = bounds_tree::union(&before, &foot);
            }
            self.off[at] = best;
            report.layers += 1;
        }
    }

    /// After an incremental update, or a cut that rebases from the groups
    /// it changed (F-771 step 3): the bases of groups whose offset in their
    /// parent changed, and the absolute layers of the runs whose offset or
    /// group base changed; whether any run's changed. An epoch's highest
    /// layer only rises here, and the lists' next build computes it exactly
    /// first ([`Self::exact_max`]). Visits the
    /// groups the update visited and, from the first up, each child whose
    /// entry its parent wrote (a touched entry, or every entry of a group
    /// layered whole or whose base changed): a base moves only with its
    /// parent's base or its entry's offset. Clears each visited group's
    /// per-group state.
    fn absolute_incremental(&mut self, report: &mut LayerReport) -> bool {
        let mut changed = false;
        let groups = self.groups.len();
        let mut from = 0;
        while let Some(g) = take_next(&mut self.rebase, from, groups) {
            from = g + 1;
            report.groups += 1;
            #[cfg(feature = "testing")]
            set_bit(&mut self.visited, g);
            let group = self.groups[g];
            let base = if group.parent == NO_GROUP {
                0
            } else {
                self.groups[group.parent as usize].base + self.off[group.at as usize]
            };
            let all = base != group.base || self.whole[g];
            self.groups[g].base = base;
            let epoch = group.epoch as usize;
            let mut set = |layering: &mut Self, e: usize| {
                let entry = layering.entries[e];
                if entry & GROUP != 0 {
                    // Its base is this group's plus this entry's offset.
                    let child = (entry & !GROUP) as usize;
                    debug_assert!(child > g, "a child is cut after its parent");
                    set_bit(&mut layering.rebase, child);
                    return;
                }
                let layer = (base + layering.off[e]).max(0) as u32;
                let p = entry as usize;
                changed |= layering.layer[p] != layer;
                layering.layer[p] = layer;
                let most = &mut layering.max_layer[epoch];
                *most = (*most).max(layer);
            };
            if all {
                report.walked += group.end - group.first;
                for e in group.first as usize..group.end as usize {
                    set(self, e);
                }
            } else {
                let (start, end) = self.touched_at[g];
                for at in start..end {
                    let e = self.touched[at as usize].0 as usize;
                    set(self, e);
                }
            }
            self.seed_count[g] = 0;
            self.touched_at[g] = (0, 0);
            self.whole[g] = false;
        }
        // A layer that fell may have been its epoch's highest. A cut marks
        // it whatever changed here: an entry it dropped may have been too.
        self.max_rough |= changed;
        changed
    }

    /// Each group's base and each run's absolute layer; whether any run's
    /// changed.
    fn absolute(&mut self, painter: &[PRun]) -> bool {
        #[cfg(feature = "testing")]
        {
            self.visited.clear();
            self.visited
                .resize(self.groups.len().div_ceil(64), u64::MAX);
        }
        for g in 0..self.groups.len() {
            let group = self.groups[g];
            self.groups[g].base = if group.parent == NO_GROUP {
                0
            } else {
                self.groups[group.parent as usize].base + self.off[group.at as usize]
            };
        }
        let mut changed = self.layer.len() != painter.len();
        self.layer.resize(painter.len(), 0);
        self.max_layer.clear();
        self.max_layer.push(0);
        self.max_rough = false;
        for (p, entry) in painter.iter().enumerate() {
            if entry.slot == BARRIER {
                // A barrier's layer is 0: a structural frame can put it in
                // a place a run held, whose layer it would otherwise keep
                // (F-782).
                changed |= self.layer[p] != 0;
                self.layer[p] = 0;
                self.max_layer.push(0);
                continue;
            }
            let g = self.group_of[p] as usize;
            let layer = (self.groups[g].base + self.off[self.pos_of[p] as usize]).max(0) as u32;
            changed |= self.layer[p] != layer;
            self.layer[p] = layer;
            let last = self.max_layer.last_mut().expect("an epoch");
            *last = (*last).max(layer);
        }
        changed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_scale_is_the_smaller_singular_value() {
        let scale = [[2.0, 0.0], [0.0, 3.0], [5.0, 5.0]];
        assert!((smallest_scale(&scale) - 2.0).abs() < 1e-5);
        let turn = [[0.0, 4.0], [-4.0, 0.0], [0.0, 0.0]];
        assert!((smallest_scale(&turn) - 4.0).abs() < 1e-4);
        // A row stretched thousands of times more on one axis: in f32 the
        // eigenvalues' difference cancelled to 0.707 and 1.414.
        for (wide, narrow) in [(4096.0f32, 0.62f32), (8192.0, 1.23), (1.0e5, 0.01)] {
            let stretched = [[wide, 0.0], [0.0, narrow], [0.0, 0.0]];
            let found = smallest_scale(&stretched);
            assert!(
                (found - narrow).abs() <= narrow * 1e-6,
                "{wide} x {narrow}: {found}"
            );
            if wide > 1.0e4 {
                continue;
            }
            // Turned, its f32 entries no longer hold `narrow` exactly: the
            // reference is the textbook form in f64, whose cancellation
            // costs about 1e-16 times the squared stretch (1e-9 here).
            let (sin, cos) = 0.3f32.sin_cos();
            let turned = [
                [wide * cos, wide * sin],
                [-narrow * sin, narrow * cos],
                [0.0, 0.0],
            ];
            let [[a, b], [c, d]] = [turned[0].map(f64::from), turned[1].map(f64::from)];
            let sum = a * a + b * b + c * c + d * d;
            let det = a * d - b * c;
            let root = (sum * sum - 4.0 * det * det).sqrt();
            let reference = ((sum - root) * 0.5).sqrt() as f32;
            let found = smallest_scale(&turned);
            assert!(
                (found - reference).abs() <= reference * 1e-5,
                "turned {wide} x {narrow}: {found} against {reference}"
            );
        }
        assert_eq!(smallest_scale(&[[0.0; 2]; 3]), 0.0);
        assert_eq!(
            smallest_scale(&[[f32::NAN, 0.0], [0.0, 1.0], [0.0, 0.0]]),
            0.0
        );
    }

    /// The list `windows` make of `old`, copied stretch by stretch into a
    /// new one: the reference [`Layering::splice_layers`] moves in place.
    fn spliced(old: &[u32], windows: &[Window]) -> Vec<u32> {
        let (mut out, mut from) = (Vec::new(), 0);
        for window in windows {
            let kept = window.old_len.min(window.new_len);
            out.extend(&old[from..(window.old_start + kept) as usize]);
            out.resize(out.len() + (window.new_len - kept) as usize, 0);
            from = (window.old_start + window.old_len) as usize;
        }
        out.extend(&old[from..]);
        out
    }

    /// F-771 step 3: random windows, empty ones, adjacent ones, ones at
    /// either end of the list, growing and shrinking in any mix, move the
    /// layers in place as a copy into a new list does. The mixes must hold
    /// stretches that move down and up in one splice, next to another of
    /// their own sign, under a net shift of either sign: an order chosen by
    /// the net shift writes one of those over before it moves.
    #[test]
    fn a_splice_in_place_equals_a_copy_into_a_new_list() {
        let mut state = 0x0771_0007_u64;
        let mut below = |n: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state % n) as u32
        };
        // Stretches that move up beside another that does, in a list that
        // gets no longer, and down beside another in one that gets no
        // shorter.
        let (mut up_in_shorter, mut down_in_longer) = (0u32, 0u32);
        for case in 0..4_000 {
            let mut layering = Layering::default();
            let mut windows = Vec::new();
            let (mut old_at, mut new_at) = (0u32, 0u32);
            let mut shifts = Vec::new();
            for seg in 0..below(8) {
                // Entries no window holds: none a third of the time.
                let gap = below(3) * (1 + below(4));
                (old_at, new_at) = (old_at + gap, new_at + gap);
                let (old_len, new_len) = (below(5), below(5));
                windows.push(Window {
                    seg,
                    old_start: old_at,
                    old_len,
                    new_start: new_at,
                    new_len,
                });
                (old_at, new_at) = (old_at + old_len, new_at + new_len);
                shifts.push(i64::from(new_at) - i64::from(old_at));
            }
            let tail = below(3) * below(6);
            let (old_len, new_len) = (old_at + tail, new_at + tail);
            let net = shifts.last().copied().unwrap_or(0);
            up_in_shorter +=
                u32::from(net <= 0 && shifts.windows(2).any(|pair| pair[0] > 0 && pair[1] > 0));
            down_in_longer +=
                u32::from(net >= 0 && shifts.windows(2).any(|pair| pair[0] < 0 && pair[1] < 0));
            // No layer is 0 or repeats, so an entry lost or left shows.
            layering.layer = (1..=old_len).collect();
            let copied = spliced(&layering.layer, &windows);
            assert_eq!(copied.len(), new_len as usize, "case {case}");
            layering.splice_layers(&windows, new_len as usize);
            assert_eq!(layering.layer, copied, "case {case}: {windows:?}");
        }
        assert!(
            up_in_shorter > 100 && down_in_longer > 100,
            "too few mixed splices: {up_in_shorter} and {down_in_longer}"
        );
    }

    #[test]
    fn marks_are_taken_in_order_once() {
        let mut bits = vec![0u64; 3];
        for at in [3, 64, 130, 131] {
            set_bit(&mut bits, at);
        }
        assert_eq!(take_next(&mut bits, 0, 192), Some(3));
        assert_eq!(take_next(&mut bits, 4, 131), Some(64));
        assert_eq!(take_next(&mut bits, 65, 131), Some(130));
        assert_eq!(
            take_next(&mut bits, 131, 131),
            None,
            "131 is past the range"
        );
        assert_eq!(take_next(&mut bits, 0, 192), Some(131));
        assert_eq!(take_next(&mut bits, 0, 192), None);
    }

    /// The work list's walk down: the last set bit below `to` and at or
    /// above `from`, across words and at their edges, each taken once.
    #[test]
    fn marks_are_taken_from_the_last_down_once() {
        let mut bits = vec![0u64; 3];
        for at in [0, 3, 63, 64, 127, 130] {
            set_bit(&mut bits, at);
        }
        assert_eq!(take_last(&mut bits, 0, 192), Some(130));
        assert_eq!(take_last(&mut bits, 0, 130), Some(127));
        assert_eq!(take_last(&mut bits, 0, 127), Some(64));
        assert_eq!(take_last(&mut bits, 64, 64), None, "an empty range");
        assert_eq!(take_last(&mut bits, 4, 64), Some(63));
        assert_eq!(take_last(&mut bits, 4, 63), None, "3 is below the range");
        assert_eq!(take_last(&mut bits, 0, 192), Some(3));
        assert_eq!(take_last(&mut bits, 0, 1), Some(0));
        assert_eq!(take_last(&mut bits, 0, 192), None);
        assert!(bits.iter().all(|&word| word == 0));
    }

    /// A container's slot in the chain heads: the root first, then each
    /// container row one up.
    #[test]
    fn the_root_chains_first() {
        assert_eq!(chain_slot(ROOT), 0);
        assert_eq!(chain_slot(0), 1);
        assert_eq!(chain_slot(41), 42);
    }

    #[test]
    fn a_range_of_bits_clears_and_nothing_else() {
        for (from, to) in [
            (0, 0),
            (3, 4),
            (5, 64),
            (0, 64),
            (60, 130),
            (64, 192),
            (1, 191),
        ] {
            let mut bits = vec![u64::MAX; 3];
            clear_bits(&mut bits, from, to);
            for at in 0..192 {
                assert_eq!(
                    bit(&bits, at),
                    !(from..to).contains(&at),
                    "{from}..{to} at {at}"
                );
            }
        }
    }

    #[test]
    fn a_run_is_exact_when_snapped_plain_on_the_axes_and_a_pixel_across() {
        // A row drawn with `resolved`, its map to device pixels.
        let geom = |resolved: Affine| RowGeom {
            scales: device_scales(&resolved),
            ..RowGeom::NONE
        };
        let run = |bounds, count, flags| RunInfo {
            bounds,
            count,
            flags,
            ..RunInfo::default()
        };
        let plain = Run::SNAPPED_PLAIN;
        let unit = geom(IDENTITY);
        let twice = geom([[2.0, 0.0], [0.0, 2.0], [0.3, 0.7]]);
        let one = run([0.0, 0.0, 10.0, 2.0], 1, plain);
        assert!(exact_run(&one, &unit));
        // A pixel and a 64th at the least, on each axis.
        assert!(!exact_run(&run([0.0, 0.0, 10.0, 1.0], 1, plain), &unit));
        assert!(!exact_run(&run([0.0, 0.0, 1.0, 10.0], 1, plain), &unit));
        assert!(exact_run(&run([0.0, 0.0, 10.0, 0.51], 1, plain), &twice));
        assert!(!exact_run(&run([0.0, 0.0, 10.0, 0.5], 1, plain), &twice));
        // Each local axis at its own scale: 2 units across at 0.5 px a unit
        // is not enough, 10 units at 0.5 is.
        let squeezed = geom([[4.0, 0.0], [0.0, 0.5], [0.0, 0.0]]);
        assert!(!exact_run(&one, &squeezed));
        assert!(exact_run(&run([0.0, 0.0, 1.0, 10.0], 1, plain), &squeezed));
        // A quarter turn is on the axes, its local x along the device's y;
        // a slight turn is not, nor an unflagged run.
        let turn = geom([[0.0, 3.0], [-0.5, 0.0], [0.0, 0.0]]);
        assert!(!exact_run(&one, &turn), "2 units at 0.5 px");
        assert!(exact_run(&run([0.0, 0.0, 1.0, 10.0], 1, plain), &turn));
        let tilted = geom([[1.0, 1.0e-7], [0.0, 1.0], [0.0, 0.0]]);
        assert_eq!(tilted.scales, [0.0, 0.0]);
        assert!(!exact_run(&one, &tilted));
        assert!(!exact_run(&run([0.0, 0.0, 10.0, 2.0], 1, 0), &unit));
        // A map that is not finite.
        assert!(!exact_run(
            &one,
            &geom([[f32::INFINITY, 0.0], [0.0, 1.0], [0.0; 2]])
        ));
        // More records than one: only a wide run, whose records span 2
        // units each.
        let many = run([0.0, 0.0, 10.0, 10.0], 3, plain);
        assert!(!exact_run(&many, &twice));
        let wide = run([0.0, 0.0, 10.0, 10.0], 3, plain | Run::WIDE);
        assert!(exact_run(&wide, &unit));
        assert!(!exact_run(
            &wide,
            &geom([[0.5, 0.0], [0.0, 0.5], [0.0, 0.0]])
        ));
        // A wide run of one record is held to the same 2 units: its
        // exactness does not read its count.
        let (small, half) = (
            geom([[0.4, 0.0], [0.0, 0.4], [0.0, 0.0]]),
            geom([[0.6, 0.0], [0.0, 0.6], [0.0, 0.0]]),
        );
        let wide_one = run([0.0, 0.0, 10.0, 10.0], 1, plain | Run::WIDE);
        assert!(!exact_run(&wide_one, &small));
        assert!(exact_run(&wide_one, &half));
        assert!(exact_run(
            &RunInfo {
                count: 2,
                ..wide_one
            },
            &half
        ));
        // Bounds that are not numbers, infinite, or out of order, for a
        // run of one record and a wide run.
        assert!(!exact_run(
            &run([f32::NAN, 0.0, 10.0, 2.0], 1, plain),
            &unit
        ));
        assert!(!exact_run(&run([10.0, 0.0, 0.0, 2.0], 1, plain), &unit));
        let inf = f32::INFINITY;
        assert!(!exact_run(&run([0.0, 0.0, inf, 1.5], 1, plain), &unit));
        assert!(!exact_run(&run([0.0, -inf, 10.0, 2.0], 1, plain), &unit));
        assert!(!exact_run(
            &run([0.0, 0.0, inf, 10.0], 1, plain | Run::WIDE),
            &unit
        ));
        assert!(!exact_run(
            &run([0.0, 0.0, 10.0, f32::NAN], 3, plain | Run::WIDE),
            &unit
        ));
    }

    #[test]
    fn rows_on_the_axes_have_exact_zeros() {
        assert!(on_axes(&IDENTITY));
        assert!(on_axes(&[[-2.0, 0.0], [0.0, 3.0], [5.5, 1.25]]));
        assert!(on_axes(&[[0.0, -1.0], [1.0, 0.0], [0.0, 0.0]]));
        assert!(!on_axes(&[[1.0, -0.0001], [0.0, 1.0], [0.0, 0.0]]));
        assert!(!on_axes(&[[0.7, 0.7], [-0.7, 0.7], [0.0, 0.0]]));
    }

    #[test]
    fn touching_boxes_share_no_interior() {
        let a = [0.0, 0.0, 1.0, 1.0];
        assert!(apart(&a, &[1.0, 0.0, 2.0, 1.0]));
        assert!(apart(&a, &[0.0, 1.0, 1.0, 2.0]));
        assert!(apart(&a, &[1.0, 1.0, 2.0, 2.0]));
        assert!(apart(&[1.0, 0.0, 2.0, 1.0], &a));
        assert!(apart(&[0.0, -1.0, 1.0, 0.0], &a));
        assert!(!apart(&a, &[0.999, 0.0, 2.0, 1.0]));
        assert!(!apart(&a, &[0.25, 0.25, 0.5, 0.5]));
        // A bound that is not a number separates nothing.
        assert!(!apart(&a, &[f32::NAN, 0.0, 2.0, 1.0]));
        assert!(!apart(&[0.5, f32::NAN, 2.0, 1.0], &a));
    }

    #[test]
    fn a_footprint_maps_its_bounds_and_grows_by_its_pad() {
        let run = RunInfo {
            bounds: [10.0, 4.0, 0.0, 0.0],
            pad: 1.0,
            ..RunInfo::default()
        };
        let scale = [[2.0, 0.0], [0.0, 2.0], [1.0, 0.0]];
        let grow = 0.5 + 0.5 / 64.0;
        assert_eq!(
            footprint(&run, &scale, 0.5),
            [1.0 - grow, -grow, 21.0 + grow, 8.0 + grow]
        );
        let turn = [[0.0, 1.0], [-1.0, 0.0], [0.0, 0.0]];
        let grow = 1.0 / 64.0 + 1.0;
        assert_eq!(
            footprint(&run, &turn, 1.0),
            [-4.0 - grow, -grow, grow, 10.0 + grow]
        );
        let nan = RunInfo {
            bounds: [f32::NAN, 0.0, 1.0, 1.0],
            ..RunInfo::default()
        };
        assert_eq!(footprint(&nan, &IDENTITY, 1.0), EVERYWHERE);
    }

    #[test]
    fn a_scroll_containers_map_up_moves_by_the_offset_the_resolver_drew() {
        // A Scroll row with no viewport under a root of each scale: its
        // content's union maps into the root's units by the offset drawn,
        // whole device pixels, not the fractional offset written.
        use kui_records::{FrameDelta, PropId, RowIndex, RowKind, RowLocal};
        for (scale, drawn) in [(1.0, [0.0, -11.0]), (2.0, [0.5, -11.0])] {
            let mut rows = Rows::new(3);
            let mut delta = FrameDelta::new();
            let root = RowLocal::new(None, RowKind::Affine).with_affine([
                [scale, 0.0],
                [0.0, scale],
                [0.0, 0.0],
            ]);
            let scroll =
                RowLocal::new(Some(RowIndex::ZERO), RowKind::Scroll).with_translation(0.25, -10.75);
            delta.write_row(PropId::new(0, 0).expect("small"), root);
            delta.write_row(PropId::new(1, 0).expect("small"), scroll);
            rows.apply(&delta);
            rows.resolve();
            let geom = geom(&rows, 1);
            assert_eq!(geom.parent, 0, "{scale}x");
            assert_eq!(geom.to_parent, [[1.0, 0.0], [0.0, 1.0], drawn], "{scale}x");
        }
    }

    /// 10,000 random tree operations (mount, write, remove, generation reuse,
    /// reparent, scroll, sub-pixel scroll, zoom, turn, clip, cycle, FULL
    /// reset, and batched applies) verifying incremental `Containers::update`
    /// matches a fresh `0..high` full scan in `rows`, `dirty_rows`,
    /// `dirty_entries`, `regroup`, and return value on every step.
    #[test]
    #[allow(clippy::too_many_lines, reason = "10k-op randomized oracle test")]
    fn incremental_containers_equal_full_scan() {
        use kui_records::{FrameDelta, PropId, RowIndex, RowKind, RowLocal};

        struct Rng(u64);
        impl Rng {
            fn next(&mut self) -> u64 {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                self.0
            }
            fn below(&mut self, n: u32) -> u32 {
                (self.next() % u64::from(n)) as u32
            }
        }

        const N: usize = 64;
        let mut rng = Rng(0xC0FF_EE42_9E37_79B9);
        let mut rows = Rows::new(N as u32);
        let mut inc = Containers::default();
        let mut full = Containers::default();

        // Initial resolve + full sync on both.
        rows.resolve();
        assert_eq!(inc.update(&rows, N), full.update(&rows, N));
        rows.clear_geom_touched();

        let mut gen_counter = vec![1u32; N];
        let mut live_gen: Vec<Option<u32>> = vec![None; N];
        let mut delta = FrameDelta::new();

        for step in 0..10_000u32 {
            // 1 or 2 applies before `Containers::update` to test multi-apply accumulation.
            let applies = if rng.below(5) == 0 { 2 } else { 1 };
            for _ in 0..applies {
                delta.reset();
                if rng.below(100) == 0 {
                    rows.reset();
                    live_gen.fill(None);
                    gen_counter.fill(1);
                    rows.resolve();
                    continue;
                }
                let ops = 1 + rng.below(3);
                for _ in 0..ops {
                    let idx = rng.below(N as u32);
                    let u = idx as usize;
                    match rng.below(10) {
                        0 => {
                            if let Some(g) = live_gen[u].take() {
                                delta.remove_row(PropId::new(idx, g).expect("id"));
                            }
                        }
                        1 => {
                            if let (Some(g), Some(mut cur)) =
                                (live_gen[u], rows.local(idx).copied())
                                && cur.row_kind() == Some(RowKind::Scroll)
                            {
                                let frac = if rng.below(2) == 0 { -10.1 } else { -10.2 };
                                cur.affine[2] = [0.0, frac];
                                delta.write_row(PropId::new(idx, g).expect("id"), cur);
                            }
                        }
                        2 | 3 => {
                            // Pure container translation (Affine, Scroll, or Clip)
                            // to hammer F-416 Step A against a full 0..high scan.
                            if let (Some(g), Some(mut cur)) =
                                (live_gen[u], rows.local(idx).copied())
                                && is_container(&cur)
                            {
                                let tx = (rng.below(40) as f32 - 20.0) * 0.5;
                                let ty = (rng.below(40) as f32 - 20.0) * 0.5;
                                cur.affine[2] = [tx, ty];
                                delta.write_row(PropId::new(idx, g).expect("id"), cur);
                            }
                        }
                        _ => {
                            let g = if rng.below(5) == 0 || live_gen[u].is_none() {
                                let g = gen_counter[u];
                                gen_counter[u] += 1;
                                live_gen[u] = Some(g);
                                g
                            } else {
                                live_gen[u].unwrap()
                            };
                            let parent = (rng.below(4) != 0)
                                .then(|| RowIndex::new(rng.below(N as u32)).expect("row"));
                            let kind = match rng.below(5) {
                                0 => RowKind::Affine,
                                1 => RowKind::Scroll,
                                2 => RowKind::Opacity,
                                3 => RowKind::Clip,
                                _ => RowKind::Params,
                            };
                            let mut local = RowLocal::new(parent, kind);
                            match rng.below(4) {
                                0 => {
                                    let s = [0.5, 1.0, 2.0, 3.0][rng.below(4) as usize];
                                    local = local.with_affine([[s, 0.0], [0.0, s], [1.5, -2.5]]);
                                }
                                1 => {
                                    let deg = (rng.below(6) as f32) * 30.0;
                                    let (sin, cos) = deg.to_radians().sin_cos();
                                    local =
                                        local.with_affine([[cos, sin], [-sin, cos], [3.0, -4.0]]);
                                }
                                _ => {
                                    let tx = (rng.below(16) as f32 - 8.0) * 0.25;
                                    let ty = (rng.below(16) as f32 - 8.0) * 0.25;
                                    local = local.with_translation(tx, ty);
                                }
                            }
                            if matches!(kind, RowKind::Scroll | RowKind::Clip) && rng.below(2) == 0
                            {
                                local.params = [1.0, 2.0, 50.0, 40.0];
                            }
                            delta.write_row(PropId::new(idx, g).expect("id"), local);
                        }
                    }
                }
                rows.apply(&delta);
                if rows.is_pending() {
                    rows.resolve();
                }
            }

            // Force `full` to scan `0..high` by snapshot-checking against a
            // reference full scan that sees the same `rows.version`.
            let inc_any = inc.update(&rows, N);
            let full_any = {
                // Temporarily emulate a full 0..high scan on `full` whenever
                // `full.version != Some(rows.version)`.
                full.regroup = false;
                for &r in &full.dirty_rows {
                    full.row_dirty[r as usize] = false;
                }
                for &r in &full.dirty_entries {
                    full.entry_dirty[r as usize] = false;
                }
                full.dirty_rows.clear();
                full.dirty_entries.clear();
                let mut any = false;
                let mut regroup = false;
                let mut px_moved = false;
                let high = (rows.high() as usize).min(N);
                for index in 0..high {
                    full.update_one(&rows, index, &mut any, &mut regroup, &mut px_moved);
                }
                if px_moved {
                    for index in 0..high {
                        let g = full.rows[index];
                        if g.container != ROOT
                            && full.px_dirty[g.container as usize]
                            && !full.row_dirty[index]
                        {
                            full.row_dirty[index] = true;
                            full.dirty_rows.push(index as u32);
                        }
                    }
                    for index in 0..high {
                        full.px_dirty[index] = false;
                    }
                }
                full.regroup = regroup;
                full.version = Some(rows.version);
                any
            };
            rows.clear_geom_touched();

            assert_eq!(inc_any, full_any, "step {step}: any mismatch");
            assert_eq!(inc.regroup, full.regroup, "step {step}: regroup mismatch");
            assert_eq!(inc.rows, full.rows, "step {step}: rows mismatch");
            let mut inc_rows = inc.dirty_rows.clone();
            let mut full_rows = full.dirty_rows.clone();
            inc_rows.sort_unstable();
            full_rows.sort_unstable();
            assert_eq!(inc_rows, full_rows, "step {step}: dirty_rows mismatch");
            let mut inc_entries = inc.dirty_entries.clone();
            let mut full_entries = full.dirty_entries.clone();
            inc_entries.sort_unstable();
            full_entries.sort_unstable();
            assert_eq!(
                inc_entries, full_entries,
                "step {step}: dirty_entries mismatch"
            );
        }
    }

    /// F-764 C: the row index kept across cuts (only the heads the last
    /// cut set are reset) equals a fresh one after every cut: the painter
    /// shrinking (the rows it left read empty, not stale), growing with an
    /// entry past the table (on no list), and the row capacity shrinking and
    /// growing; each list in painter order.
    #[test]
    fn a_row_index_reused_across_cuts_equals_a_fresh_one() {
        use kui_records::KindId;

        let run = |row| RunInfo {
            kind: KindId::Quad,
            row,
            bounds: [0.0; 4],
            pad: 0.0,
            flags: 0,
            count: 1,
            foot: EMPTY,
            layer: 0,
            group: 0,
            container: u32::MAX,
            stale: true,
            exact: false,
        };
        let mut layering = Layering::default();
        for (max_rows, rows) in [
            (8, &[3, 0, 3, 5, 3][..]),
            (8, &[5, 1]),
            (8, &[1, 9, 1, 7, 0, 0]),
            (4, &[3, 2, 3]),
            (8, &[6]),
        ] {
            let runs: Vec<RunInfo> = rows.iter().map(|&row| run(row)).collect();
            let painter: Vec<PRun> = (0..rows.len() as u32)
                .map(|p| PRun {
                    seg: 0,
                    run: p,
                    slot: 0,
                    first: p,
                    count: 1,
                    pipe: 0,
                    slim: true,
                    inset: false,
                })
                .collect();
            layering.index_rows(&painter, &runs, max_rows);
            for row in 0..max_rows as u32 + 2 {
                let fresh: Vec<u32> = (0..rows.len() as u32)
                    .filter(|&p| (row as usize) < max_rows && rows[p as usize] == row)
                    .collect();
                assert_eq!(
                    layering.row_entries(row).collect::<Vec<_>>(),
                    fresh,
                    "{max_rows} rows, painter rows {rows:?}, row {row}"
                );
            }
            assert_eq!(layering.row_entries(u32::MAX).next(), None);
        }
    }

    /// R5-3 (`r5-design.md:8`, F-264 ruling 6): effect-barrier entries stay
    /// indexed in `row_entries(row)` and have their cached `RunInfo.foot`
    /// computed on structural builds and refreshed on incremental row moves,
    /// without entering drawn-kind groups or altering drawn layers.
    #[test]
    fn barrier_is_indexed_by_row_and_refreshes_footprint_on_row_move() {
        use kui_records::{FrameDelta, KindId, PropId, RowKind, RowLocal};

        const N: usize = 8;
        let make_run = |kind, row, bounds, pad| RunInfo {
            kind,
            row,
            bounds,
            pad,
            flags: 0,
            count: 1,
            foot: EMPTY,
            layer: 0,
            group: 0,
            container: u32::MAX,
            stale: true,
            exact: false,
        };
        let painter_entry = |seg, run, slot, first| PRun {
            seg,
            run,
            slot,
            first,
            count: 1,
            pipe: 0,
            slim: true,
            inset: false,
        };
        let mut rows = Rows::new(N as u32);
        let mut delta = FrameDelta::new();
        delta.write_row(
            PropId::new(0, 0).expect("row 0"),
            RowLocal::new(None, RowKind::Affine),
        );
        delta.write_row(
            PropId::new(1, 0).expect("row 1"),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Opacity).with_translation(10.0, 20.0),
        );
        rows.apply(&delta);
        rows.resolve();

        let painter = [
            painter_entry(0, 0, 0, 0),
            painter_entry(1, 1, BARRIER, 0),
            painter_entry(2, 2, 0, 1),
        ];
        let mut runs = [
            make_run(KindId::Quad, 0, [0.0, 0.0, 20.0, 20.0], 1.0),
            make_run(KindId::Effect, 1, [5.0, 6.0, 25.0, 36.0], 2.0),
            make_run(KindId::Quad, 0, [0.0, 0.0, 20.0, 20.0], 1.0),
        ];

        let mut layering = Layering::default();
        let initial = layering.update(
            LayerInput {
                changes: PainterChanges {
                    structure: true,
                    addresses: false,
                    reset: true,
                },
                geometry: true,
                painter: &painter,
                runs: &mut runs,
                vacated: None,
                reshaped: None,
                windows: None,
            },
            &rows,
            N,
        );
        rows.clear_geom_touched();

        assert_eq!(layering.epochs(), 2, "barrier splits epochs");
        assert_eq!(
            layering.row_entries(1).collect::<Vec<_>>(),
            [1],
            "barrier in row_entries(1)"
        );
        assert!(!runs[1].stale, "barrier footprint computed structurally");
        let pad = 2.0 + 1.0 / 64.0;
        assert_eq!(
            runs[1].foot,
            [15.0 - pad, 26.0 - pad, 35.0 + pad, 56.0 + pad]
        );
        assert_eq!(layering.layer[1], 0);
        assert!(initial.footprints >= 3);

        delta.reset();
        delta.write_row(
            PropId::new(1, 0).expect("row 1"),
            RowLocal::new(Some(RowIndex::ZERO), RowKind::Opacity).with_translation(40.0, 60.0),
        );
        rows.apply(&delta);
        rows.resolve();

        let moved = layering.update(
            LayerInput {
                changes: PainterChanges {
                    structure: false,
                    addresses: false,
                    reset: false,
                },
                geometry: false,
                painter: &painter,
                runs: &mut runs,
                vacated: Some(&[]),
                reshaped: Some(&[]),
                windows: None,
            },
            &rows,
            N,
        );
        rows.clear_geom_touched();

        assert_eq!(
            runs[1].foot,
            [45.0 - pad, 66.0 - pad, 65.0 + pad, 96.0 + pad]
        );
        assert!(!runs[1].stale);
        assert_eq!(moved.footprints, 1);
        assert!(!moved.changed);
        assert_eq!(layering.layer[1], 0);
    }

    /// A structural frame that puts a barrier where a run of layer 1 was
    /// leaves the barrier's layer 0, as a layering from nothing does
    /// (F-782: the run's layer stayed).
    #[test]
    fn a_barrier_in_a_run_s_old_place_has_layer_0() {
        use kui_records::KindId;

        const N: usize = 4;
        let run = |kind| RunInfo {
            kind,
            row: 0,
            bounds: [0.0, 0.0, 20.0, 20.0],
            pad: 1.0,
            flags: 0,
            count: 1,
            foot: EMPTY,
            layer: 0,
            group: 0,
            container: u32::MAX,
            stale: true,
            exact: false,
        };
        let entry = |seg, run, slot| PRun {
            seg,
            run,
            slot,
            first: 0,
            count: 1,
            pipe: 0,
            slim: true,
            inset: false,
        };
        let structural = |reset| LayerInput {
            changes: PainterChanges {
                structure: true,
                addresses: false,
                reset,
            },
            geometry: true,
            painter: &[],
            runs: &mut [],
            vacated: None,
            reshaped: None,
            windows: None,
        };
        let mut rows = Rows::new(N as u32);
        rows.resolve();
        // A quad, then a line over it (layer 1), then a quad.
        let mut runs = [run(KindId::Quad), run(KindId::Line), run(KindId::Quad)];
        let painter = [entry(0, 0, 0), entry(1, 1, 1), entry(2, 2, 0)];
        let mut layering = Layering::default();
        layering.update(
            LayerInput {
                painter: &painter,
                runs: &mut runs,
                ..structural(true)
            },
            &rows,
            N,
        );
        assert_eq!(layering.layer, [0, 1, 2], "anchor: the line is above");
        // The line's segment re-sorted away, an effect's in its place.
        runs[1] = run(KindId::Effect);
        let painter = [entry(0, 0, 0), entry(3, 1, BARRIER), entry(2, 2, 0)];
        layering.update(
            LayerInput {
                painter: &painter,
                runs: &mut runs,
                ..structural(false)
            },
            &rows,
            N,
        );
        assert_eq!(layering.epochs(), 2, "anchor: the barrier splits");
        assert_eq!(layering.layer, [0, 0, 0]);
    }

    /// Only a stretch of child groups is gated (F-770, F-813): the full
    /// pass checks each run of one segment against every earlier run of
    /// its stretch, and a child group against the earlier ones only when
    /// it meets their union (F-848). Five runs of one segment side by side
    /// and eight child groups in a column, none overlapping another: the
    /// runs take the 10 checks of five entries, the groups none. Every
    /// entry is layered at 0 however the gate is set; the gate swapped
    /// checks 28 times (the groups' 28, the runs' none), no gate 38.
    #[test]
    fn only_a_stretch_of_child_groups_is_gated() {
        use kui_records::{FrameDelta, KindId, PropId, RowKind, RowLocal};

        const RUNS: u32 = 5;
        const CHILDREN: u32 = 8;
        const N: usize = CHILDREN as usize + 1;
        let run = |row, bounds| RunInfo {
            kind: KindId::Quad,
            row,
            bounds,
            pad: 0.0,
            flags: 0,
            count: 1,
            foot: EMPTY,
            layer: 0,
            group: 0,
            container: u32::MAX,
            stale: true,
            exact: false,
        };
        // Row 0 the root container; rows 1 to 8 containers in it, a
        // column 30 units apart.
        let mut rows = Rows::new(N as u32);
        let mut delta = FrameDelta::new();
        delta.write_row(
            PropId::new(0, 0).expect("row 0"),
            RowLocal::new(None, RowKind::Affine),
        );
        for row in 1..=CHILDREN {
            delta.write_row(
                PropId::new(row, 0).expect("a small row"),
                RowLocal::new(Some(RowIndex::ZERO), RowKind::Affine)
                    .with_translation(0.0, 30.0 * row as f32),
            );
        }
        rows.apply(&delta);
        rows.resolve();
        // Segment 0: five quads on row 0, 30 units apart, right of the
        // column. Segments 1 to 8: a quad on each child row.
        let mut runs: Vec<RunInfo> = (0..RUNS)
            .map(|at| {
                let left = 100.0 + 30.0 * at as f32;
                run(0, [left, 0.0, left + 20.0, 20.0])
            })
            .chain((1..=CHILDREN).map(|row| run(row, [0.0, 0.0, 20.0, 20.0])))
            .collect();
        let painter: Vec<PRun> = (0..RUNS + CHILDREN)
            .map(|p| PRun {
                seg: p.saturating_sub(RUNS - 1),
                run: p,
                slot: 0,
                first: p,
                count: 1,
                pipe: 0,
                slim: true,
                inset: false,
            })
            .collect();
        let mut layering = Layering::default();
        layering.update(
            LayerInput {
                changes: PainterChanges {
                    structure: true,
                    addresses: false,
                    reset: true,
                },
                geometry: true,
                painter: &painter,
                runs: &mut runs,
                vacated: None,
                reshaped: None,
                windows: None,
            },
            &rows,
            N,
        );
        assert_eq!(
            layering.entries.iter().filter(|&&e| e & GROUP != 0).count(),
            CHILDREN as usize + 1,
            "anchor: row 0's group in the root's, and a group a child row"
        );
        assert!(
            layering.layer.iter().all(|&layer| layer == 0),
            "nothing overlaps"
        );
        assert_eq!(
            layering.stretch_checks,
            u64::from(RUNS * (RUNS - 1) / 2),
            "the segment's runs each checked against the earlier ones, the groups gated"
        );
    }
}
