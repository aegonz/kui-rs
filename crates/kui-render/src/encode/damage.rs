//! Damage: what changed since the last drawn frame, as at most a few
//! device-pixel rects, and the draws that redraw only those.
//!
//! **Sources.** Only explicit notes damage anything (an order key changed
//! by an order edit, or by a rekey that falls back to one, notes its runs
//! gone; a key set to its own value, or a rekey that keeps the order,
//! notes nothing):
//! - the drawn runs the store noted gone (removed, replaced by runs of
//!   another shape, moved in painter's order): each at its old box, its
//!   bounds under its row as the last drawn frame read it (the old map and
//!   the old clip);
//! - the segments the store noted written: each of their runs at its new
//!   box (a same-shape tick damages one box);
//! - the rows whose resolved bytes changed:
//!   - a Scroll row with a viewport: its old and its new clip box, which
//!     hold every pixel it and the rows below it can draw;
//!   - a container row without one (a pan, a zoom out, an opacity) whose
//!     groups hold more than [`HULL_ENTRIES`] entries: each group's
//!     footprints' union under the old and the new map, two boxes a group.
//!     Not a zoom in (its smallest scale grew): the footprints' pads are
//!     sized at the container's new pixel, smaller in its units than the
//!     old one, so the hull under the old map would fall short of the old
//!     picture's edge;
//!   - any other: each of its runs (the row reverse index) under the old
//!     and the new row. A row is skipped when viewport boxes hold its old
//!     and its new clip box, or a hulled container above it carried it as
//!     it was: no row between them (the container aside) had its local row
//!     written or its drawn scroll offset rounded anew, and no container
//!     between them zoomed in (a hull holds a nested container's
//!     footprints, padded at that container's pixel), so the hull, in the
//!     container's units, holds its runs both then and now. A row that
//!     moved into or within the container, or under a container that
//!     zoomed in, has its runs damaged one by one.
//!
//! **To device.** A box is mapped, grown by its pad and a 64th of a pixel,
//! cut to its row's clip box grown by a pixel and a 64th (the shaders reach
//! a pixel past the box), snapped outward to whole pixels and cut to the
//! target.
//!
//! **Coalescing.** Online into at most `cap` pairwise-disjoint rects
//! ([`Rects::add`]): a box joins every rect it overlaps, again until it
//! meets none; with every rect taken it joins the one that adds the least
//! area, and the join goes round again. Disjoint rects make each rect's
//! redraw independent: no pixel is filled or drawn twice.
//!
//! **Full damage** instead: more than [`MOST_BOXES`] boxes, rects covering
//! more than half the target (known as soon as a box makes them so: their
//! area only grows), a box that is not finite, or a list past its
//! reservation (the notes, the viewport boxes, more than [`MOST_EPOCHS`]
//! epochs, the frame's hits, a rect's buckets, the frame's
//! [`MOST_ITEMS`] draws, the damage area), each counted.
//!
//! **The redraw.** Every rect's hits ([`Layering::hits`]: every run whose
//! footprint meets it) are found first, at most [`MOST_HITS`] for the
//! frame, so a frame past them stops before any list is built. Each rect's
//! are then sorted into painter's order, their layers
//! renumbered densely per epoch (so a tick does not pay for the scene's
//! layer count), and built into order lists by a second, reserved
//! [`Lists`] into a damage area of the order ring ([`DAMAGE_AREAS`] areas of
//! [`DAMAGE_SLOTS`] after the list regions, each tagged with the last
//! submission that reads it). The frame's first pass loads the target,
//! fills every rect with the clear colour under its scissor, then draws
//! each rect's first epoch; each later epoch's pass, up to the last with a
//! draw, draws its own. The cached full
//! lists are still brought up to date on such a frame, so the next full
//! frame finds them current.
//!
//! [`Layering::hits`]: super::layers::Layering::hits

use kui_records::RowResolved;

use super::layers::smallest_scale;
use super::lists::{Item, Lists};
use super::{Encoder, RING_REGIONS, RingWrite};
use crate::bounds_tree::{self, Bounds};
use crate::kinds::{DRAWN, slot};
use crate::store::{BARRIER, PRun, Rows, Store, map_box, viewport};
use crate::upload::{Fence, Sink};

/// A device-pixel rect `x0, y0, x1, y1`, half open.
pub(crate) type Rect = [u32; 4];

/// The rects a frame keeps by default. Measured at 8, 16 and 32 by the
/// bench's damage family (`acceptance --family=damage`, 2026-11-21): 8
/// redraws the 30-cell board whole every frame; 32 draws it in
/// rects at 0.48 ms of GPU time against 16's 0.79, but costs the
/// scattered line tick about 180 µs more CPU a frame in `render` (0.33
/// against 0.15 ms) for no GPU time saved, past the +20 µs bar.
pub(crate) const DEFAULT_RECTS: usize = 16;
/// The most rects a cap set by `Window::set_damage_rects` allows.
pub(crate) const MOST_RECTS: usize = 64;
/// Boxes a frame takes before it is full damage.
pub(crate) const MOST_BOXES: u32 = 256;
/// Slots of a damage area of the order ring.
pub(crate) const DAMAGE_SLOTS: u32 = 1 << 16;
/// Damage areas of the order ring, after its list regions.
pub(crate) const DAMAGE_AREAS: usize = 3;
/// Runs a frame's redraw finds, over all its rects, before the frame is
/// full damage: it bounds what a frame that then runs out wastes.
const MOST_HITS: usize = 1 << 14;
/// Buckets (an epoch's dense layers times the drawn kinds, summed over
/// the epochs) a rect's lists are reserved for: 2,048 layers of every
/// drawn kind. Past them the frame is full damage.
const MOST_BUCKETS: usize = 2048 * DRAWN.len();
/// Epochs a frame drawn in rects may have; past them it is full damage.
const MOST_EPOCHS: usize = 256;
/// Draws the frame's rects' lists are reserved for.
const MOST_ITEMS: usize = 1 << 14;
/// A moved container whose groups hold more entries than this damages
/// their hulls, two boxes a group, rather than each run.
const HULL_ENTRIES: u32 = 16;
/// Viewport boxes a frame keeps for skipping the rows they hold.
const MOST_VIEWS: usize = 64;
/// The longest parent chain followed (as the layering's).
const MAX_DEPTH: usize = 64;
/// What a box grows by past its pad: a 64th of a pixel, as a footprint.
const GROW: f32 = 1.0 / 64.0;
/// What a clip box grows by: the shaders reach a pixel past it.
const CLIP_GROW: f32 = 1.0 + 1.0 / 64.0;

/// Cumulative damage counters of [`crate::WindowRenderer::render`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct DamageStats {
    /// Frames drawn in their damaged rects only.
    pub partial_frames: u64,
    /// Frames with nothing to draw: nothing submitted
    /// (`IdenticalComposite`).
    pub identical_frames: u64,
    /// Of those, the frames whose staged copies were submitted on their
    /// own.
    pub copies_alone: u64,
    /// Frames redrawn whole.
    pub full_frames: u64,
    /// Of those, the frames whose damage passed a reservation: the store's
    /// notes (1024 segments), 256 boxes, 64 viewport boxes, 256 epochs,
    /// the frame's hits (16 384 runs), a rect's buckets (2,048 layers of
    /// each drawn kind), the frame's draws (16 384), the damage area (64 Ki
    /// slots).
    pub overflows: u64,
    /// Of those, the frames whose rects covered more than half the target.
    pub large: u64,
}

/// The frame is full damage: a list ran out, the rects cover more than half
/// the target, or a box is not finite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Full {
    /// Past a reservation (counted `overflows`).
    Overflow,
    /// More than half the target (counted `large`).
    Large,
    /// A box that is not finite.
    Unbounded,
}

/// Whether two rects share a pixel.
const fn meets(a: &Rect, b: &Rect) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The smallest rect holding both.
fn hull(a: &Rect, b: &Rect) -> Rect {
    [
        a[0].min(b[0]),
        a[1].min(b[1]),
        a[2].max(b[2]),
        a[3].max(b[3]),
    ]
}

const fn area(a: &Rect) -> u64 {
    (a[2] - a[0]) as u64 * (a[3] - a[1]) as u64
}

/// At most `cap` pairwise-disjoint rects, joined online.
#[derive(Debug)]
pub(crate) struct Rects {
    pub(crate) rects: Vec<Rect>,
    cap: usize,
}

impl Rects {
    fn new(cap: usize) -> Self {
        Self {
            rects: Vec::with_capacity(MOST_RECTS),
            cap: cap.clamp(1, MOST_RECTS),
        }
    }

    /// Add `rect`: it joins every rect it overlaps, until it meets none;
    /// with every rect taken, it joins the one whose hull with it adds the
    /// least area, and goes round again.
    pub(crate) fn add(&mut self, mut rect: Rect) {
        loop {
            if let Some(at) = self.rects.iter().position(|r| meets(r, &rect)) {
                rect = hull(&rect, &self.rects.swap_remove(at));
                continue;
            }
            if self.rects.len() < self.cap {
                self.rects.push(rect);
                return;
            }
            let at = (0..self.rects.len())
                .min_by_key(|&at| area(&hull(&self.rects[at], &rect)) - area(&self.rects[at]))
                .expect("a rect is held");
            rect = hull(&rect, &self.rects.swap_remove(at));
        }
    }

    /// Pixels the rects cover.
    pub(crate) fn area(&self) -> u64 {
        self.rects.iter().map(area).sum()
    }
}

/// `b` grown by `by` on every side.
fn grown(b: &Bounds, by: f32) -> Bounds {
    [b[0] - by, b[1] - by, b[2] + by, b[3] + by]
}

/// Whether `outer` holds `inner`.
fn holds(outer: &Bounds, inner: &Bounds) -> bool {
    outer[0] <= inner[0] && outer[1] <= inner[1] && inner[2] <= outer[2] && inner[3] <= outer[3]
}

/// The damage of the frame being drawn, and its redraw's lists.
#[derive(Debug)]
pub(crate) struct Damage {
    pub(crate) rects: Rects,
    /// Boxes taken this frame.
    boxes: u32,
    /// The target's size.
    size: (u32, u32),
    /// Viewport boxes, grown: a moved row whose old and new clip boxes
    /// lie inside them is skipped.
    views: Vec<Bounds>,
    /// Per row: a moved container (1), whose groups' entries are counted
    /// in `entries`; one hulled (2); one zoomed in (3), which no hull
    /// holds.
    marks: Vec<u8>,
    entries: Vec<u32>,
    marked: Vec<u32>,
    /// Every rect's hits, back to back, and each rect's as a range of
    /// them; a group's scratch and the groups to visit.
    hits: Vec<u32>,
    rect_hits: Vec<(u32, u32)>,
    found: Vec<u32>,
    stack: Vec<u32>,
    /// A rect's runs in painter's order, with barriers between epochs, and
    /// their dense layers; each epoch's highest; the distinct layers of an
    /// epoch.
    painter: Vec<PRun>,
    layer: Vec<u32>,
    max_layer: Vec<u32>,
    distinct: Vec<u32>,
    lists: Lists,
    /// Every rect's order lists back to back (the damage area's slots),
    /// their draws, and each rect's draws as a range of them.
    pub(crate) order: Vec<u32>,
    items: Vec<Item>,
    rect_items: Vec<(u32, u32)>,
    /// A rect's next draw while recording.
    cursor: Vec<u32>,
    /// The slots a frame's damage lists may take: [`DAMAGE_SLOTS`], or
    /// fewer under [`Encoder::set_damage_room`].
    room: u32,
    /// Per damage area: the last submission that reads it (0: none).
    tags: [u64; DAMAGE_AREAS],
    area: usize,
    pad: [u32; 4],
    pub(crate) stats: DamageStats,
}

impl Damage {
    /// Damage for `max_rows` rows, reserved.
    pub(crate) fn new(max_rows: usize) -> Self {
        let entries = MOST_HITS + MOST_EPOCHS;
        let lists = Lists::without_spans(DAMAGE_SLOTS, MOST_EPOCHS, entries, MOST_BUCKETS);
        Self {
            rects: Rects::new(DEFAULT_RECTS),
            boxes: 0,
            size: (0, 0),
            views: Vec::with_capacity(MOST_VIEWS),
            marks: vec![0; max_rows],
            entries: vec![0; max_rows],
            marked: Vec::with_capacity(max_rows),
            hits: Vec::with_capacity(MOST_HITS),
            rect_hits: Vec::with_capacity(MOST_RECTS),
            found: Vec::with_capacity(MOST_HITS),
            stack: Vec::with_capacity(MOST_HITS),
            // A rect's hits and a barrier per epoch.
            painter: Vec::with_capacity(entries),
            layer: Vec::with_capacity(entries),
            max_layer: Vec::with_capacity(MOST_EPOCHS),
            distinct: Vec::with_capacity(MOST_HITS),
            lists,
            order: Vec::with_capacity(DAMAGE_SLOTS as usize),
            items: Vec::with_capacity(MOST_ITEMS),
            rect_items: Vec::with_capacity(MOST_RECTS),
            cursor: Vec::with_capacity(MOST_RECTS),
            room: DAMAGE_SLOTS,
            tags: [0; DAMAGE_AREAS],
            area: 0,
            pad: [0; 4],
            stats: DamageStats::default(),
        }
    }

    /// Split the damage lists' buckets between the slim and full pipelines
    /// by `split` from the next frame on.
    #[cfg(feature = "testing")]
    pub(crate) fn set_split(&mut self, split: super::Split) {
        self.lists.set_split(split);
    }

    /// The damage areas are in a new ring slab no submission reads.
    pub(crate) const fn ring_grown(&mut self) {
        self.tags = [0; DAMAGE_AREAS];
    }

    /// Keep at most `cap` rects from the next frame on.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn set_cap(&mut self, cap: usize) {
        self.rects.cap = cap.clamp(1, MOST_RECTS);
    }

    fn begin(&mut self, size: (u32, u32)) {
        self.rects.rects.clear();
        self.boxes = 0;
        self.size = size;
        self.views.clear();
    }

    /// The pixels of device box `b`, cut to the target; `None` when it
    /// holds none.
    fn pixels(&self, b: &Bounds) -> Option<Rect> {
        let (w, h) = (self.size.0 as f32, self.size.1 as f32);
        let x0 = b[0].floor().clamp(0.0, w) as u32;
        let y0 = b[1].floor().clamp(0.0, h) as u32;
        let x1 = b[2].ceil().clamp(0.0, w) as u32;
        let y1 = b[3].ceil().clamp(0.0, h) as u32;
        (x0 < x1 && y0 < y1).then_some([x0, y0, x1, y1])
    }

    /// Take device box `b`, already cut to its clip: its pixels join the
    /// rects. Full damage as soon as the rects cover more than half the
    /// target: joining only grows them.
    fn take(&mut self, b: &Bounds) -> Result<(), Full> {
        if !b.iter().all(|v| v.is_finite()) {
            return Err(Full::Unbounded);
        }
        if let Some(rect) = self.pixels(b) {
            self.boxes += 1;
            if self.boxes > MOST_BOXES {
                return Err(Full::Overflow);
            }
            self.rects.add(rect);
            if self.large() {
                return Err(Full::Large);
            }
        }
        Ok(())
    }

    /// Take the box of local `bounds` grown by `pad` device pixels under
    /// `row`: mapped, grown, cut to the row's clip box grown.
    fn run(&mut self, bounds: &[f32; 4], pad: f32, row: &RowResolved) -> Result<(), Full> {
        if !bounds.iter().all(|v| v.is_finite()) {
            return Err(Full::Unbounded);
        }
        let [x0, y0, x1, y1] = *bounds;
        let rect = [x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1)];
        let mapped = grown(&map_box(&row.affine, &rect), pad.max(0.0) + GROW);
        let clip = grown(&row.clip_box, CLIP_GROW);
        let cut = [
            mapped[0].max(clip[0]),
            mapped[1].max(clip[1]),
            mapped[2].min(clip[2]),
            mapped[3].min(clip[3]),
        ];
        if bounds_tree::is_empty(&cut) {
            return Ok(());
        }
        self.take(&cut)
    }

    /// Take viewport row clip box `clip`, grown: it holds every pixel the
    /// row and those below it draw. Kept for skipping those rows.
    fn view(&mut self, clip: &Bounds) -> Result<(), Full> {
        let view = grown(clip, CLIP_GROW);
        if self.views.len() == self.views.capacity() {
            return Err(Full::Overflow);
        }
        self.views.push(view);
        self.take(&view)
    }

    /// Whether the views hold a row's clip box `clip`, grown.
    fn viewed(&self, clip: &Bounds) -> bool {
        let clip = grown(clip, CLIP_GROW);
        self.views.iter().any(|view| holds(view, &clip))
    }

    /// Take a device-pixel box grown by an effect's source reach (`reach >= 0`,
    /// R2b blur seam: `r4-design.md:95`), clamped to the drawn extent `self.size`.
    #[cfg_attr(
        not(test),
        expect(dead_code, reason = "R2b blur-reach damage seam (r4-design.md:95)")
    )]
    pub(crate) fn take_with_reach(&mut self, box_px: &Bounds, reach: f32) -> Result<(), Full> {
        if !reach.is_finite() || reach < 0.0 {
            return Err(Full::Unbounded);
        }
        if reach == 0.0 {
            self.take(box_px)
        } else {
            let expanded = grown(box_px, reach);
            self.take(&expanded)
        }
    }

    /// The rects cover more than half the target.
    fn large(&self) -> bool {
        2 * self.rects.area() > u64::from(self.size.0) * u64::from(self.size.1)
    }
}

/// What [`Encoder::gather`] found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Gathered {
    /// Draw these rects ([`Encoder::damage_rects`]); none: nothing changed.
    Rects,
    /// Redraw everything.
    Full(Full),
}

impl Encoder {
    /// Keep at most `cap` damage rects from the next frame on.
    #[cfg(any(feature = "testing", feature = "metrics"))]
    pub(crate) fn set_damage_rects(&mut self, cap: usize) {
        self.damage.set_cap(cap);
    }

    /// Let a frame's damage lists take at most `slots` slots of their area
    /// (at most [`DAMAGE_SLOTS`]): past them the frame is full damage. For
    /// tests of that overflow.
    #[cfg(feature = "testing")]
    pub(crate) fn set_damage_room(&mut self, slots: u32) {
        self.damage.room = slots.min(DAMAGE_SLOTS);
    }

    /// The bytes the damage scratch holds room for. For tests that a
    /// damaged frame grows none of it.
    #[cfg(feature = "testing")]
    pub(crate) fn damage_capacity(&self) -> usize {
        fn bytes<T>(v: &Vec<T>) -> usize {
            v.capacity() * size_of::<T>()
        }
        let d = &self.damage;
        bytes(&d.rects.rects)
            + bytes(&d.views)
            + bytes(&d.marks)
            + bytes(&d.entries)
            + bytes(&d.marked)
            + bytes(&d.hits)
            + bytes(&d.rect_hits)
            + bytes(&d.found)
            + bytes(&d.stack)
            + bytes(&d.painter)
            + bytes(&d.layer)
            + bytes(&d.max_layer)
            + bytes(&d.distinct)
            + bytes(&d.order)
            + bytes(&d.items)
            + bytes(&d.rect_items)
            + bytes(&d.cursor)
            + d.lists.capacity()
    }

    /// The bytes the main lists' scratch holds room for. For tests that an
    /// address-only frame grows none of it.
    #[cfg(feature = "testing")]
    pub(crate) fn lists_capacity(&self) -> usize {
        self.lists.capacity()
    }

    /// The damaged rects [`Self::gather`] found.
    pub(crate) fn damage_rects(&self) -> &[Rect] {
        &self.damage.rects.rects
    }

    /// The pixels they cover.
    pub(crate) fn damage_pixels(&self) -> u64 {
        self.damage.rects.area()
    }

    /// The damage counters.
    pub(crate) const fn damage_stats(&self) -> DamageStats {
        self.damage.stats
    }

    /// Count a frame [`crate::WindowRenderer::render`] redrew whole, for
    /// `why` (none: no picture to damage, or a change that damages it all).
    pub(crate) fn count_full(&mut self, why: Option<Full>) {
        if why.is_none() {
            // Nothing was gathered: no earlier frame's rects stay reported.
            self.damage.rects.rects.clear();
        }
        let stats = &mut self.damage.stats;
        stats.full_frames += 1;
        match why {
            Some(Full::Overflow) => stats.overflows += 1,
            Some(Full::Large) => stats.large += 1,
            Some(Full::Unbounded) | None => {}
        }
    }

    /// Count a frame drawn in its damaged rects only.
    pub(crate) const fn count_partial(&mut self) {
        self.damage.stats.partial_frames += 1;
    }

    /// Count a frame with nothing to draw; `alone`: its staged copies were
    /// submitted on their own.
    pub(crate) fn count_identical(&mut self, alone: bool) {
        self.damage.stats.identical_frames += 1;
        self.damage.stats.copies_alone += u64::from(alone);
    }

    /// The damage since the last drawn frame, from the store's notes and
    /// the moved rows, after [`Self::prepare`], into a target of `size`.
    pub(crate) fn gather(&mut self, store: &Store, rows: &Rows, size: (u32, u32)) -> Gathered {
        self.damage.begin(size);
        match self.gather_boxes(store, rows) {
            Ok(()) if self.damage.large() => Gathered::Full(Full::Large),
            Ok(()) => Gathered::Rects,
            Err(full) => Gathered::Full(full),
        }
    }

    fn gather_boxes(&mut self, store: &Store, rows: &Rows) -> Result<(), Full> {
        let Some((gone, written)) = store.damage_notes() else {
            return Err(Full::Overflow);
        };
        let damage = &mut self.damage;
        for run in gone {
            damage.run(&run.bounds, run.pad, rows.before(run.row))?;
        }
        for &segment in written {
            for run in store.live_runs(segment) {
                if slot(run.kind).is_some() {
                    damage.run(&run.bounds, run.pad, rows.now(run.row))?;
                }
            }
        }
        // A range written or freed damages its plot row's box: as the row
        // is now, or as the last drawn frame read it for a range gone. A
        // window that holds no chart pays the one test.
        if store.chart() {
            let Some(plots) = store.range_damage() else {
                return Err(Full::Overflow);
            };
            for &(row, before) in plots {
                let row = if before {
                    rows.before(row)
                } else {
                    rows.now(row)
                };
                // A hidden plot row (opacity 0 up its tree, or an empty plot,
                // which has no box of its own and so takes its parent's) draws
                // nothing, and its ranges damage nothing: a chart in a
                // collapsed panel that still gets data redraws no box. A row
                // hidden since the last drawn frame is in `rows.moved()`,
                // which damages what it drew.
                if row.opacity <= 0.0 {
                    continue;
                }
                // Many ranges under one plot row damage one box once.
                if !damage.viewed(&row.clip_box) {
                    damage.view(&row.clip_box)?;
                }
            }
        }
        if rows.moved().is_empty() {
            return Ok(());
        }
        let result = self.moved_rows(store, rows);
        // The marks start over whatever the frame found.
        let damage = &mut self.damage;
        for &row in &damage.marked {
            damage.marks[row as usize] = 0;
            damage.entries[row as usize] = 0;
        }
        damage.marked.clear();
        result
    }

    /// The moved rows' damage: viewports by their clip boxes, large moved
    /// containers by their groups' hulls, every other row by its runs.
    fn moved_rows(&mut self, store: &Store, rows: &Rows) -> Result<(), Full> {
        let (layering, damage) = (&self.layering, &mut self.damage);
        let moved = rows.moved();
        // Proof of soundness for the band-only early return: every retained
        // run reads only its own resolved row `kui_rows[run.row]`. Whenever a
        // moved ancestor (including an entry-less `Scroll`/`Clip` viewport)
        // changes any retained descendant's resolved affine, opacity, or
        // clip_box, `Rows::resolve` includes that descendant in `moved` too
        // with an entry in `layering.row_entries(desc)`. Conversely, if no row
        // in `moved` owns a retained entry, no retained run's resolved row
        // changed (e.g. an overlay-only clip/affine row moved), so the
        // retained target is pixel-identical and skips `group_hulls()` work.
        if store.has_band_segments()
            && !moved
                .iter()
                .any(|&row| layering.row_entries(row).next().is_some())
        {
            return Ok(());
        }
        for &row in moved {
            if rows.local(row).and_then(viewport).is_some() {
                damage.view(&rows.before(row).clip_box)?;
                damage.view(&rows.now(row).clip_box)?;
            } else if layering.container_of(row) == row
                && let Some(mark) = damage.marks.get_mut(row as usize)
            {
                *mark = 1;
                damage.marked.push(row);
            }
        }
        if !damage.marked.is_empty() {
            for (container, entries, _) in layering.group_hulls() {
                if damage.marks.get(container as usize) == Some(&1) {
                    damage.entries[container as usize] += entries;
                }
            }
            for at in 0..damage.marked.len() {
                let row = damage.marked[at];
                // Not zoomed in: its footprints' pads, sized at its pixel
                // now, reach as far as they did under the old map. Zoomed
                // in, no hull holds its runs, not even one above it: a
                // hull holds a nested container's footprints, at the
                // nested container's pixel, through its entry box.
                let kept = smallest_scale(&rows.now(row).affine)
                    <= smallest_scale(&rows.before(row).affine);
                if !kept {
                    damage.marks[row as usize] = 3;
                } else if damage.entries[row as usize] > HULL_ENTRIES {
                    damage.marks[row as usize] = 2;
                }
            }
            for (container, _, total) in layering.group_hulls() {
                if damage.marks.get(container as usize) == Some(&2)
                    && !bounds_tree::is_empty(&total)
                {
                    // The footprints hold their pads already, at a pixel no
                    // smaller than the old one.
                    damage.run(&total, 0.0, rows.before(container))?;
                    damage.run(&total, 0.0, rows.now(container))?;
                }
            }
        }
        let (painter, runs) = (store.painter(), store.runs());
        for &row in moved {
            if Self::held(damage, rows, row) {
                continue;
            }
            for p in layering.row_entries(row) {
                let Some(entry) = painter.get(p as usize) else {
                    continue;
                };
                if entry.slot == BARRIER {
                    continue;
                }
                let run = &runs[entry.run as usize];
                damage.run(&run.bounds, run.pad, rows.before(row))?;
                damage.run(&run.bounds, run.pad, rows.now(row))?;
            }
        }
        Ok(())
    }

    /// Whether moved row `row`'s runs are held by boxes already taken: a
    /// hulled container at or above it that carried it as it was (every
    /// row from it up to the container's, the container's own aside, kept
    /// its local row and its drawn scroll offset since the last drawn
    /// frame ([`Rows::rewritten`]), and no container between them zoomed
    /// in, so the hull, in the container's units, holds its runs then and
    /// now), or viewport boxes holding its old and its new clip box.
    fn held(damage: &Damage, rows: &Rows, row: u32) -> bool {
        let mut at = row;
        for _ in 0..MAX_DEPTH {
            match damage.marks.get(at as usize) {
                Some(&2) => return true,
                Some(&3) => break,
                _ => {}
            }
            if rows.rewritten(at) {
                break;
            }
            match rows.local(at).and_then(|local| local.parent()) {
                Some(parent) => at = parent.get(),
                None => break,
            }
        }
        !damage.views.is_empty()
            && damage.viewed(&rows.before(row).clip_box)
            && damage.viewed(&rows.now(row).clip_box)
    }

    /// Each damaged rect's redraw: every rect's hits found first (at most
    /// [`MOST_HITS`] for the frame), then each rect's sorted into painter's
    /// order, their layers renumbered densely per epoch, and built into
    /// the damage lists. Full damage when the frame's hits, a rect's
    /// buckets, the draws or the damage area run out.
    pub(crate) fn damage_lists(&mut self, painter: &[PRun], rows: &Rows) -> Result<(), Full> {
        let epochs = self.layering.epochs();
        let damage = &mut self.damage;
        if epochs > MOST_EPOCHS {
            return Err(Full::Overflow);
        }
        damage.order.clear();
        damage.items.clear();
        damage.rect_items.clear();
        damage.hits.clear();
        damage.rect_hits.clear();
        for at in 0..damage.rects.rects.len() {
            let [x0, y0, x1, y1] = damage.rects.rects[at];
            let rect = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
            let start = damage.hits.len();
            if !self.layering.hits(
                &rect,
                rows,
                &mut damage.found,
                &mut damage.stack,
                &mut damage.hits,
            ) {
                return Err(Full::Overflow);
            }
            damage.hits[start..].sort_unstable();
            damage
                .rect_hits
                .push((start as u32, damage.hits.len() as u32));
        }
        let layers = &self.layering.layer;
        for at in 0..damage.rect_hits.len() {
            let (start, end) = damage.rect_hits[at];
            let hits = &damage.hits[start as usize..end as usize];
            damage.painter.clear();
            damage.layer.clear();
            damage.max_layer.clear();
            // The epoch the rect's painter list is in: each epoch before a
            // hit's ends with a barrier, an epoch with no hits (its highest
            // layer 0) as one with them.
            let (mut from, mut open) = (0, 0u32);
            // The rect's lists hold a full entry: the build does class work.
            let mut any_full = false;
            while from < hits.len() {
                let epoch = self.layering.epoch_of(hits[from]);
                while open < epoch {
                    if damage.max_layer.len() as u32 == open {
                        damage.max_layer.push(0);
                    }
                    damage.painter.push(PRun {
                        slot: BARRIER,
                        ..PRun::default()
                    });
                    damage.layer.push(0);
                    open += 1;
                }
                let mut to = from + 1;
                while to < hits.len() && self.layering.epoch_of(hits[to]) == epoch {
                    to += 1;
                }
                damage.distinct.clear();
                damage
                    .distinct
                    .extend(hits[from..to].iter().map(|&p| layers[p as usize]));
                damage.distinct.sort_unstable();
                damage.distinct.dedup();
                for &p in &hits[from..to] {
                    let dense = damage
                        .distinct
                        .binary_search(&layers[p as usize])
                        .unwrap_or(0);
                    let entry = painter[p as usize];
                    any_full |= entry.is_full();
                    damage.painter.push(entry);
                    damage.layer.push(dense as u32);
                }
                damage.max_layer.push(damage.distinct.len() as u32 - 1);
                from = to;
            }
            while damage.max_layer.len() < epochs {
                damage.max_layer.push(0);
            }
            if Lists::buckets(&damage.max_layer) > MOST_BUCKETS {
                return Err(Full::Overflow);
            }
            let room = damage.room - damage.order.len() as u32;
            damage
                .lists
                .build(
                    &damage.painter,
                    &damage.layer,
                    &damage.max_layer,
                    self.direct_min,
                    room,
                    false,
                    any_full,
                    self.series,
                )
                .map_err(|_| Full::Overflow)?;
            if damage.items.len() + damage.lists.items.len() > damage.items.capacity() {
                return Err(Full::Overflow);
            }
            let offset = damage.order.len() as u32;
            damage.order.extend_from_slice(&damage.lists.order);
            let start = damage.items.len() as u32;
            for item in &damage.lists.items {
                let mut item = *item;
                if item.is_ordered() {
                    item.first += offset;
                }
                damage.items.push(item);
            }
            damage.rect_items.push((start, damage.items.len() as u32));
        }
        Ok(())
    }

    /// The damage area the frame's damage lists go to, with `fence`: one
    /// no running submission reads, else the oldest (staged). `None` when
    /// the lists hold no slot.
    pub(crate) fn damage_write(&mut self, fence: Fence) -> Option<RingWrite> {
        let damage = &mut self.damage;
        if damage.order.is_empty() {
            return None;
        }
        let area = (0..DAMAGE_AREAS)
            .find(|&a| damage.tags[a] <= fence.done)
            .or_else(|| (0..DAMAGE_AREAS).min_by_key(|&a| damage.tags[a]))
            .expect("three areas");
        let fresh = damage.tags[area] <= fence.done;
        if !fresh {
            self.stats.order_staged += 1;
        }
        damage.area = area;
        Some(RingWrite {
            offset: u64::from(self.damage_base(area)) * 4,
            fresh,
            ranges: false,
        })
    }

    /// Damage area `area`'s first slot in the ring slab.
    fn damage_base(&self, area: usize) -> u32 {
        RING_REGIONS as u32 * self.ring.region_instances + area as u32 * DAMAGE_SLOTS
    }

    /// The bytes [`Self::write_damage`] writes.
    pub(crate) fn damage_bound(&self) -> u64 {
        (self.damage.order.len().max(4) * 4) as u64
    }

    /// Write the damage lists at `write`'s area (padded to 16 bytes when
    /// shorter); the bytes written.
    pub(crate) fn write_damage(&mut self, write: RingWrite, sink: &mut dyn Sink) -> u64 {
        let damage = &mut self.damage;
        let order = &damage.order;
        let bytes: &[u8] = if order.len() < damage.pad.len() {
            damage.pad = [0; 4];
            damage.pad[..order.len()].copy_from_slice(order);
            bytemuck::cast_slice(&damage.pad)
        } else {
            bytemuck::cast_slice(order)
        };
        sink.write(write.offset, bytes);
        bytes.len() as u64
    }

    /// Encode the damaged frame's passes into `view` for the submission
    /// `open`: one an epoch up to the last any rect draws in, loading the
    /// target; in the first, every rect's fill with the clear colour under
    /// its scissor (the rects are disjoint, so the fills go first, under one
    /// bind), then each rect's first epoch's draws; in each later one, each
    /// rect's draws of that epoch. Fills count as draws.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_damage(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        extent: (u32, u32),
        texture_size: (u32, u32),
        kinds: &crate::kinds::Kinds,
        groups: &crate::kinds::Groups,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        open: u64,
    ) -> super::Recorded {
        let oversized = extent != texture_size;
        // The frame reads no full-list region, but a staged write into the
        // current one goes out with it.
        self.ring_carried(open);
        let base = self.damage_base(self.damage.area);
        let damage = &mut self.damage;
        if !damage.order.is_empty() {
            damage.tags[damage.area] = open;
        }
        // The last epoch with a draw: each barrier item before a rect's last
        // draw starts a later one.
        let mut last = 0;
        for &(start, end) in &damage.rect_items {
            let items = &damage.items[start as usize..end as usize];
            if let Some(at) = items.iter().rposition(|item| item.slot != BARRIER) {
                let epoch = items[..at]
                    .iter()
                    .filter(|item| item.slot == BARRIER)
                    .count();
                last = last.max(epoch);
            }
        }
        let passes = last + 1;
        damage.cursor.clear();
        damage
            .cursor
            .extend(damage.rect_items.iter().map(|&(start, _)| start));
        let mut recorded = super::Recorded {
            barriers: passes as u32 - 1,
            ..super::Recorded::default()
        };
        for index in 0..passes {
            let writes = timestamps
                .as_ref()
                .map(|writes| wgpu::RenderPassTimestampWrites {
                    query_set: writes.query_set,
                    beginning_of_pass_write_index: if index == 0 {
                        writes.beginning_of_pass_write_index
                    } else {
                        None
                    },
                    end_of_pass_write_index: if index + 1 == passes {
                        writes.end_of_pass_write_index
                    } else {
                        None
                    },
                });
            let mut pass = crate::gpu::Pass::begin(
                encoder,
                &wgpu::RenderPassDescriptor {
                    label: Some("kui damage"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: writes,
                    occlusion_query_set: None,
                    multiview_mask: None,
                },
            );
            if oversized {
                pass.viewport(extent);
            }
            let mut bound = super::Bound::default();
            if index == 0 {
                for (at, rect) in damage.rects.rects.iter().enumerate() {
                    pass.scissor(*rect);
                    if at == 0 {
                        pass.bind(&kinds.fill, &groups.main);
                    }
                    pass.triangle();
                    recorded.draws += 1;
                }
                bound.pipeline = Some(super::FILL_KEY);
                #[cfg(any(test, feature = "testing"))]
                {
                    bound.groups = kinds.groups_of(&kinds.fill);
                }
            }
            for (rect, &(_, end)) in damage.rect_items.iter().enumerate() {
                let from = damage.cursor[rect] as usize;
                let end = end as usize;
                let to = damage.items[from..end]
                    .iter()
                    .position(|item| item.slot == BARRIER)
                    .map_or(end, |at| from + at);
                damage.cursor[rect] = if to < end { to as u32 + 1 } else { end as u32 };
                if from == to {
                    continue;
                }
                pass.scissor(damage.rects.rects[rect]);
                super::draw_items(
                    &mut pass,
                    &damage.items[from..to],
                    kinds,
                    groups,
                    base,
                    &mut bound,
                    &mut recorded,
                );
            }
        }
        recorded.count(&mut self.stats);
        recorded
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn disjoint(rects: &[Rect]) -> bool {
        rects
            .iter()
            .enumerate()
            .all(|(i, a)| rects[i + 1..].iter().all(|b| !meets(a, b)))
    }

    #[test]
    fn rects_stay_disjoint_and_hold_every_box() {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut next = |below: u32| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % u64::from(below)) as u32
        };
        for cap in [1, 2, 8, 32] {
            for _ in 0..200 {
                let mut rects = Rects::new(cap);
                let mut boxes = Vec::new();
                for _ in 0..=next(40) {
                    let (x, y) = (next(500), next(400));
                    let rect = [x, y, x + 1 + next(60), y + 1 + next(60)];
                    boxes.push(rect);
                    rects.add(rect);
                    assert!(rects.rects.len() <= cap);
                    assert!(disjoint(&rects.rects), "{:?}", rects.rects);
                }
                for b in &boxes {
                    // Every pixel of every box lies in one rect.
                    for y in b[1]..b[3] {
                        for x in b[0]..b[2] {
                            let px = [x, y, x + 1, y + 1];
                            assert_eq!(rects.rects.iter().filter(|r| meets(r, &px)).count(), 1);
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn a_full_set_joins_the_rect_that_adds_least() {
        let mut rects = Rects::new(2);
        rects.add([0, 0, 10, 10]);
        rects.add([100, 100, 110, 110]);
        // Near the first: joins it, not the far one.
        rects.add([12, 0, 20, 10]);
        let mut held = rects.rects.clone();
        held.sort_unstable();
        assert_eq!(held, [[0, 0, 20, 10], [100, 100, 110, 110]]);
        // A box that meets both joins both.
        rects.add([5, 5, 105, 105]);
        assert_eq!(rects.rects, [[0, 0, 110, 110]]);
        // A join made for room that reaches another rect takes it too.
        let mut rects = Rects::new(2);
        rects.add([0, 0, 10, 10]);
        rects.add([30, 0, 40, 10]);
        rects.add([0, 30, 40, 40]);
        assert_eq!(rects.rects, [[0, 0, 40, 40]]);
    }

    #[test]
    fn touching_rects_stay_apart() {
        let mut rects = Rects::new(4);
        rects.add([0, 0, 10, 10]);
        rects.add([10, 0, 20, 10]);
        assert_eq!(rects.rects.len(), 2, "sharing an edge shares no pixel");
        assert_eq!(rects.area(), 200);
    }

    #[test]
    fn take_with_reach_grows_damage_clamped_to_extent() {
        let mut damage = Damage::new(4);
        damage.begin((200, 120));
        // Zero reach takes the box itself.
        damage
            .take_with_reach(&[20.0, 30.0, 40.0, 50.0], 0.0)
            .expect("zero reach");
        assert_eq!(damage.rects.rects, [[20, 30, 40, 50]]);

        // Positive reach grows on every side and clamps to [0, extent].
        damage.begin((200, 120));
        damage
            .take_with_reach(&[6.0, 5.0, 18.0, 22.0], 12.0)
            .expect("clamped at origin");
        assert_eq!(damage.rects.rects, [[0, 0, 30, 34]]);

        damage.begin((200, 120));
        damage
            .take_with_reach(&[192.0, 114.0, 198.0, 119.0], 12.0)
            .expect("clamped at drawn extent");
        assert_eq!(damage.rects.rects, [[180, 102, 200, 120]]);

        // Non-finite or negative reach rejects as unbounded.
        damage.begin((200, 120));
        assert_eq!(
            damage.take_with_reach(&[10.0, 10.0, 20.0, 20.0], -1.0),
            Err(Full::Unbounded)
        );
        assert_eq!(
            damage.take_with_reach(&[10.0, 10.0, 20.0, 20.0], f32::NAN),
            Err(Full::Unbounded)
        );
        assert_eq!(
            damage.take_with_reach(&[10.0, 10.0, 20.0, 20.0], f32::INFINITY),
            Err(Full::Unbounded)
        );
    }
}
