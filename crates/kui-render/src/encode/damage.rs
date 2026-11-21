//! Damage: what changed since the last drawn frame, as at most a few
//! device-pixel rects, and the draws that redraw only those.
//!
//! **Sources.** Only explicit notes damage anything, never a key's value:
//! - the drawn runs the store noted gone (removed, replaced by runs of
//!   another shape, moved in painter's order): each at its old box, its
//!   bounds under its row as the last drawn frame read it (the old map and
//!   the old clip);
//! - the segments the store noted written: each of their runs at its new
//!   box (a same-shape tick damages one box);
//! - the rows whose resolved bytes changed:
//!   - a Scroll row with a viewport: its old and its new clip box, which
//!     hold every pixel it and the rows below it can draw;
//!   - a container row without one (a pan, a zoom, an opacity) whose
//!     groups hold more than [`HULL_ENTRIES`] entries: each group's
//!     footprints' union under the old and the new map, two boxes a group;
//!   - any other: each of its runs (the row reverse index) under the old
//!     and the new row. A row is skipped when viewport boxes hold its old
//!     and its new clip box, or a hulled container above it carried it as
//!     it was: no row between them (the container aside) had its local row
//!     written, so the hull, in the container's units, holds its runs both
//!     then and now. A row that moved into or within the container has its
//!     runs damaged one by one.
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
//! more than half the target, a box that is not finite, or a list past its
//! reservation (the notes, the hits, the damage area), each counted.
//!
//! **The redraw.** Each rect's hits ([`Layering::hits`]: every run whose
//! footprint meets it) are sorted into painter's order, their layers
//! renumbered densely per epoch (so a tick does not pay for the scene's
//! layer count), and built into order lists by a second, reserved
//! [`Lists`] into a damage area of the order ring ([`DAMAGE_AREAS`] areas of
//! [`DAMAGE_SLOTS`] after the list regions, each tagged with the last
//! submission that reads it). The frame's first pass loads the target and,
//! per rect, sets its scissor, fills it with the clear colour and draws its
//! first epoch; each later epoch's pass draws its own. The cached full
//! lists are still brought up to date on such a frame, so the next full
//! frame finds them current.
//!
//! [`Layering::hits`]: super::layers::Layering::hits

use kui_records::RowResolved;

use super::lists::{Item, Lists};
use super::{Encoder, RING_REGIONS, RingWrite};
use crate::bounds_tree::{self, Bounds};
use crate::kinds::slot;
use crate::store::{BARRIER, PRun, Rows, Store, map_box, viewport};
use crate::upload::{Fence, Sink};

/// A device-pixel rect `x0, y0, x1, y1`, half open.
pub(crate) type Rect = [u32; 4];

/// The rects a frame keeps by default. Measured at 8, 16 and 32 by the
/// bench's damage family (`acceptance --family=damage`): 8 redraws the
/// 30-cell quote board whole every frame, 32 costs the scattered line
/// tick about 140 µs of CPU a frame for no GPU time saved, and 16 keeps
/// the board in rects at under half 8's GPU time within the CPU bar.
pub(crate) const DEFAULT_RECTS: usize = 16;
/// The most rects a cap set by `Window::set_damage_rects` allows.
pub(crate) const MOST_RECTS: usize = 64;
/// Boxes a frame takes before it is full damage.
pub(crate) const MOST_BOXES: u32 = 256;
/// Slots of a damage area of the order ring.
pub(crate) const DAMAGE_SLOTS: u32 = 1 << 16;
/// Damage areas of the order ring, after its list regions.
pub(crate) const DAMAGE_AREAS: usize = 3;
/// Runs a rect's redraw finds before the frame is full damage.
const MOST_HITS: usize = 1 << 14;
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
    /// notes, [`MOST_BOXES`] boxes, a rect's hits, the damage area.
    pub overflows: u64,
    /// Of those, the frames whose rects covered more than half the target.
    pub large: u64,
}

/// The frame is full damage: a list ran out, or a box is not finite.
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
    /// in `entries`; one hulled (2).
    marks: Vec<u8>,
    entries: Vec<u32>,
    marked: Vec<u32>,
    /// A rect's hits, a group's scratch and the groups to visit.
    hits: Vec<u32>,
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
        let mut lists = Lists::default();
        lists.reserve(DAMAGE_SLOTS);
        Self {
            rects: Rects::new(DEFAULT_RECTS),
            boxes: 0,
            size: (0, 0),
            views: Vec::with_capacity(MOST_VIEWS),
            marks: vec![0; max_rows],
            entries: vec![0; max_rows],
            marked: Vec::with_capacity(max_rows),
            hits: Vec::with_capacity(MOST_HITS),
            found: Vec::with_capacity(MOST_HITS),
            stack: Vec::with_capacity(MOST_HITS),
            painter: Vec::with_capacity(MOST_HITS),
            layer: Vec::with_capacity(MOST_HITS),
            max_layer: Vec::with_capacity(256),
            distinct: Vec::with_capacity(MOST_HITS),
            lists,
            order: Vec::with_capacity(DAMAGE_SLOTS as usize),
            items: Vec::with_capacity(4096),
            rect_items: Vec::with_capacity(MOST_RECTS),
            cursor: Vec::with_capacity(MOST_RECTS),
            room: DAMAGE_SLOTS,
            tags: [0; DAMAGE_AREAS],
            area: 0,
            pad: [0; 4],
            stats: DamageStats::default(),
        }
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
    /// rects.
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
                let row = damage.marked[at] as usize;
                if damage.entries[row] > HULL_ENTRIES {
                    damage.marks[row] = 2;
                }
            }
            for (container, _, total) in layering.group_hulls() {
                if damage.marks.get(container as usize) == Some(&2)
                    && !bounds_tree::is_empty(&total)
                {
                    // The footprints hold their pads already.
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
            for &p in layering.row_entries(row) {
                let Some(entry) = painter.get(p as usize) else {
                    continue;
                };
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
    /// its local row since the last drawn frame, so the hull, in the
    /// container's units, holds its runs then and now), or viewport boxes
    /// holding its old and its new clip box.
    fn held(damage: &Damage, rows: &Rows, row: u32) -> bool {
        let mut at = row;
        for _ in 0..MAX_DEPTH {
            if damage.marks.get(at as usize) == Some(&2) {
                return true;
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

    /// Each damaged rect's redraw: its hits sorted into painter's order,
    /// their layers renumbered densely per epoch, and built into the
    /// damage lists. Full damage when a rect's hits or the damage area
    /// run out.
    pub(crate) fn damage_lists(&mut self, painter: &[PRun], rows: &Rows) -> Result<(), Full> {
        let epochs = self.layering.epochs();
        let damage = &mut self.damage;
        damage.order.clear();
        damage.items.clear();
        damage.rect_items.clear();
        for at in 0..damage.rects.rects.len() {
            let [x0, y0, x1, y1] = damage.rects.rects[at];
            let rect = [x0 as f32, y0 as f32, x1 as f32, y1 as f32];
            damage.hits.clear();
            if !self.layering.hits(
                &rect,
                rows,
                &mut damage.found,
                &mut damage.stack,
                &mut damage.hits,
            ) {
                return Err(Full::Overflow);
            }
            damage.hits.sort_unstable();
            damage.painter.clear();
            damage.layer.clear();
            damage.max_layer.clear();
            let layers = &self.layering.layer;
            // The epoch the rect's painter list is in: each epoch before a
            // hit's ends with a barrier, an epoch with no hits (its highest
            // layer 0) as one with them.
            let (mut from, mut open) = (0, 0u32);
            while from < damage.hits.len() {
                let epoch = self.layering.epoch_of(damage.hits[from]);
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
                while to < damage.hits.len() && self.layering.epoch_of(damage.hits[to]) == epoch {
                    to += 1;
                }
                damage.distinct.clear();
                damage
                    .distinct
                    .extend(damage.hits[from..to].iter().map(|&p| layers[p as usize]));
                damage.distinct.sort_unstable();
                damage.distinct.dedup();
                for &p in &damage.hits[from..to] {
                    let dense = damage
                        .distinct
                        .binary_search(&layers[p as usize])
                        .unwrap_or(0);
                    damage.painter.push(painter[p as usize]);
                    damage.layer.push(dense as u32);
                }
                damage.max_layer.push(damage.distinct.len() as u32 - 1);
                from = to;
            }
            while damage.max_layer.len() < epochs {
                damage.max_layer.push(0);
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
                )
                .map_err(|_| Full::Overflow)?;
            let offset = damage.order.len() as u32;
            damage.order.extend_from_slice(&damage.lists.order);
            let start = damage.items.len() as u32;
            for item in &damage.lists.items {
                let mut item = *item;
                if item.ordered {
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
    /// `open`: one a epoch, loading the target; in the first, each rect's
    /// scissor, its fill and its first epoch's draws; in each later one,
    /// each rect's draws of that epoch. Fills count as draws.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record_damage(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        view: &wgpu::TextureView,
        kinds: &crate::kinds::Kinds,
        group: &wgpu::BindGroup,
        timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
        open: u64,
    ) -> super::Recorded {
        let base = self.damage_base(self.damage.area);
        let passes = self.layering.epochs();
        let damage = &mut self.damage;
        if !damage.order.is_empty() {
            damage.tags[damage.area] = open;
        }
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
            let mut bound = None;
            for (rect, &(_, end)) in damage.rect_items.iter().enumerate() {
                let from = damage.cursor[rect] as usize;
                let end = end as usize;
                let to = damage.items[from..end]
                    .iter()
                    .position(|item| item.slot == BARRIER)
                    .map_or(end, |at| from + at);
                damage.cursor[rect] = if to < end { to as u32 + 1 } else { end as u32 };
                if index > 0 && from == to {
                    continue;
                }
                pass.scissor(damage.rects.rects[rect]);
                if index == 0 {
                    pass.fill(&kinds.fill, group);
                    bound = Some(super::FILL_KEY);
                    recorded.draws += 1;
                }
                super::draw_items(
                    &mut pass,
                    &damage.items[from..to],
                    kinds,
                    group,
                    base,
                    &mut bound,
                    &mut recorded,
                );
            }
        }
        self.stats.effect_barriers += u64::from(recorded.barriers);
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
}
