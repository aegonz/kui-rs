//! The row table: local rows from the deltas, resolved into the world rows
//! the GPU reads.
//!
//! The resolver is deliberately simple: when any local row changes, every
//! row up to the highest index written is resolved again by walking its
//! parents, and only rows whose resolved bytes changed are written. Rows
//! are few next to records. Resolving only dirty rows and their
//! descendants, and rounded clips, come later. A row index names the
//! `PropId` index of its local row; a row with no local row is the
//! identity.
//!
//! **Viewports (an interim rule until the row resolver defines them).** A
//! [`RowKind::Scroll`] row whose `params` hold a box `x0, y0, x1, y1` with
//! `x0 < x1` and `y0 < y1`, in its parent's units, clips itself and every
//! row below it to that box: each resolved row's `clip_box` is the device
//! box of every such viewport above it, intersected. A row under no
//! viewport keeps [`RowResolved::UNCLIPPED_BOX`]. The shaders clip every
//! instance to its row's box, so a clip never splits a draw.
//!
//! **Scroll offsets.** Where a Scroll row's parent maps to device pixels by
//! a scale alone (its world affine's linear part is `s` times the
//! identity, to the glyph shader's tolerance of 1e-5 of `s`), the row's
//! translation moves its content by whole device pixels: what it adds to
//! the world translation, its local translation mapped by that linear
//! part, is rounded to the nearest whole pixel (halves away from zero, as
//! layout snaps). A fractional offset would otherwise move each snapped
//! glyph by its own rounding, so the spacing between glyphs would wobble
//! by a pixel as text scrolls, and unsnapped glyphs would leave the
//! sub-pixel position they were drawn for. The local row keeps the precise
//! offset (the app's cell is not rounded); under a turn, a skew, a mirror
//! or a scale that differs by axis the offset is kept as written. The rows
//! below compose onto the rounded world, and their viewports with it.
//! Content inside the scroll that adds the precise offset back to stay
//! still (a pinned header) is drawn up to half a device pixel off: pin it
//! outside the Scroll row. Positions are
//! f32: a glyph at the centre of its sub-pixel bin keeps the bin while its
//! device origin stays under about 2^17 pixels (the f32 step there is
//! 1/64; one nearer a bin's edge can cross sooner), so content that
//! scrolls far keeps its local coordinates small, as a virtualized list
//! does. A glyph on a quarter tie that scrolls across device zero moves a
//! pixel of its own (`subpixel_split` rounds ties away from zero).

use kui_records::{FrameDelta, RowKind, RowLocal, RowResolved};

use crate::upload::Sink;

/// The deepest parent chain followed; deeper rows stop at this ancestor.
const MAX_DEPTH: u32 = 64;
const ROW_SIZE: u64 = size_of::<RowResolved>() as u64;

/// Life-cycle state of a row slot at its current [`Rows::generation`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SlotState {
    /// Never written or removed since creation / `FULL` reset.
    Empty = 0,
    /// Currently holds a live `RowLocal` at `generation[i]`.
    Live = 1,
    /// Explicitly removed at `generation[i]`; only a strictly newer
    /// generation (`> generation[i]`) may occupy this slot again.
    Removed = 2,
}

/// Local rows and the resolved mirror of the GPU's row table.
pub(crate) struct Rows {
    local: Vec<Option<RowLocal>>,
    resolved: Vec<RowResolved>,
    /// Highest `PropId` generation accepted at each slot (reset to 0 on
    /// `FULL`); writes/removals with strictly older generations are ignored.
    generation: Vec<u32>,
    /// Occupancy / removal state of each slot at `generation[i]`.
    slot_state: Vec<SlotState>,
    /// Rows below this may differ from the identity or hold non-default
    /// generation state.
    high: u32,
    /// The whole GPU table must be written (a new window: the slab starts
    /// zeroed, which is not the identity).
    whole: bool,
    pending: bool,
    /// The rows the last [`Self::resolve`] changed, for [`Self::write`];
    /// reserved at the table's size, so it never grows.
    changed: Vec<u32>,
    /// For damage, since the last drawn frame ([`Self::drawn`]): each row
    /// whose resolved bytes changed, once, with what they were then
    /// (`before`, valid where `noted`), and whether the table was resolved
    /// whole (every row new: full damage). Reserved at the table's size.
    moved: Vec<u32>,
    before: Vec<RowResolved>,
    noted: Vec<bool>,
    whole_since: bool,
    /// Since the last drawn frame: the rows whose local row was written or
    /// removed, or whose drawn scroll offset changed without a write (an
    /// ancestor's new map rounds it anew), each once, so damage knows which
    /// rows a moved container carried as they were. Reserved at the table's
    /// size.
    rewritten: Vec<u32>,
    rewritten_at: Vec<bool>,
    /// Each Scroll row's translation as the last resolve drew it, in its
    /// parent's units: the local one, or that rounded to whole device
    /// pixels ([`scroll_step`]). Read for Scroll rows only; reserved at the
    /// table's size.
    scroll_drawn: Vec<[f32; 2]>,
    /// `moved`, `before` and `rewritten` are kept only while there is a
    /// picture to damage ([`Self::set_noting`]): a window drawn whole pays
    /// nothing for them.
    noting: bool,
    pub(crate) out_of_range: u64,
    pub(crate) depth_exceeded: u64,
    pub(crate) stale_writes: u64,
    /// Bumped whenever a local row is written or dropped: the layering's
    /// containers are read again when it moves.
    pub(crate) version: u64,
}

/// A Scroll or Clip row's axis-aligned viewport/clip rect, in its parent's
/// units, if it has one (`x0 < x1` and `y0 < y1`).
pub(crate) fn viewport(row: &RowLocal) -> Option<[f32; 4]> {
    let [x0, y0, x1, y1] = row.params;
    (matches!(row.row_kind(), Some(RowKind::Scroll | RowKind::Clip)) && x0 < x1 && y0 < y1)
        .then_some(row.params)
}

/// The device box of `rect` under `affine`.
pub(crate) fn map_box(affine: &[[f32; 2]; 3], rect: &[f32; 4]) -> [f32; 4] {
    let [x0, y0, x1, y1] = *rect;
    let mut out = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
    for (x, y) in [(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
        let px = affine[0][0] * x + affine[1][0] * y + affine[2][0];
        let py = affine[0][1] * x + affine[1][1] * y + affine[2][1];
        out = [
            out[0].min(px),
            out[1].min(py),
            out[2].max(px),
            out[3].max(py),
        ];
    }
    out
}

impl Rows {
    pub(crate) fn new(max_rows: u32) -> Self {
        let rows = max_rows as usize;
        Self {
            local: vec![None; rows],
            resolved: vec![RowResolved::IDENTITY; rows],
            generation: vec![0; rows],
            slot_state: vec![SlotState::Empty; rows],
            high: 0,
            whole: true,
            pending: true,
            changed: Vec::with_capacity(rows),
            moved: Vec::with_capacity(rows),
            before: vec![RowResolved::IDENTITY; rows],
            noted: vec![false; rows],
            whole_since: true,
            rewritten: Vec::with_capacity(rows),
            rewritten_at: vec![false; rows],
            scroll_drawn: vec![[0.0; 2]; rows],
            noting: false,
            out_of_range: 0,
            depth_exceeded: 0,
            stale_writes: 0,
            version: 0,
        }
    }

    /// Rows that may differ from the identity: those below this index.
    pub(crate) const fn high(&self) -> u32 {
        self.high
    }

    /// The local row at `index`, if one was written.
    pub(crate) fn local(&self, index: u32) -> Option<&RowLocal> {
        self.local.get(index as usize)?.as_ref()
    }

    /// The resolved row at `index` as the last resolve left it.
    pub(crate) fn resolved(&self, index: u32) -> Option<&RowResolved> {
        self.resolved.get(index as usize)
    }

    /// The map from `local`'s units (the local row at `index`) into its
    /// parent's, as the last resolve drew it: a Scroll row's translation
    /// rounded as the module doc says, any other row's affine as written.
    pub(crate) fn drawn_affine(&self, index: u32, local: &RowLocal) -> [[f32; 2]; 3] {
        match self.scroll_drawn.get(index as usize) {
            Some(&moved) if is_scroll(local) => [local.affine[0], local.affine[1], moved],
            _ => local.affine,
        }
    }

    /// Forget every local row and reset generation tracking: a FULL delta.
    pub(crate) fn reset(&mut self) {
        let end = self.high as usize;
        for row in &mut self.local[..end] {
            *row = None;
        }
        self.generation[..end].fill(0);
        self.slot_state[..end].fill(SlotState::Empty);
        self.scroll_drawn[..end].fill([0.0; 2]);
        self.pending = true;
        self.version += 1;
    }

    /// The GPU's table was lost: the next resolve writes every row.
    pub(crate) const fn lose(&mut self) {
        self.whole = true;
        self.pending = true;
    }

    /// Take a delta's row removals (first) and local row writes, validating
    /// `PropId` generations.
    pub(crate) fn apply(&mut self, delta: &FrameDelta) {
        for &id in delta.removed_rows() {
            let index = id.index();
            let at = index as usize;
            if at >= self.local.len() {
                self.out_of_range += 1;
                continue;
            }
            if id.generation() < self.generation[at] {
                self.stale_writes += 1;
                continue;
            }
            self.generation[at] = id.generation();
            self.slot_state[at] = SlotState::Removed;
            self.high = self.high.max(index + 1);
            if self.local[at].take().is_some() {
                self.scroll_drawn[at] = [0.0; 2];
                if self.noting && !self.rewritten_at[at] {
                    self.rewritten_at[at] = true;
                    self.rewritten.push(index);
                }
                self.pending = true;
                self.version += 1;
            }
        }
        for write in delta.rows() {
            let index = write.id.index();
            let at = index as usize;
            if at >= self.local.len() {
                self.out_of_range += 1;
                continue;
            }
            let cur_gen = self.generation[at];
            let next_gen = write.id.generation();
            if next_gen < cur_gen
                || (next_gen == cur_gen && self.slot_state[at] == SlotState::Removed)
            {
                self.stale_writes += 1;
                continue;
            }
            let replaced = self.slot_state[at] != SlotState::Live || next_gen > cur_gen;
            self.generation[at] = next_gen;
            self.slot_state[at] = SlotState::Live;
            self.local[at] = Some(write.row);
            if replaced {
                self.scroll_drawn[at] = write.row.affine[2];
            }
            if self.noting && !self.rewritten_at[at] {
                // Once per row between drawn frames: within the reservation.
                self.rewritten_at[at] = true;
                self.rewritten.push(index);
            }
            self.high = self.high.max(index + 1);
            self.pending = true;
            self.version += 1;
        }
    }

    /// The most bytes [`Self::resolve`] can write after `delta` is applied.
    pub(crate) fn write_bound(&self, delta: &FrameDelta, full: bool) -> u64 {
        if self.whole {
            return self.local.len() as u64 * ROW_SIZE;
        }
        let mut high = self.high;
        for write in delta.rows() {
            high = high.max(write.id.index() + 1);
        }
        for &id in delta.removed_rows() {
            high = high.max(id.index() + 1);
        }
        let changes =
            self.pending || full || !delta.rows().is_empty() || !delta.removed_rows().is_empty();
        if changes {
            u64::from(high.min(self.local.len() as u32)) * ROW_SIZE
        } else {
            0
        }
    }

    /// Whether [`Self::resolve`] has work.
    pub(crate) const fn is_pending(&self) -> bool {
        self.pending
    }

    /// Resolve the table, noting every row whose bytes changed; returns the
    /// bytes [`Self::write`] then writes. Resolving first lets a frame with
    /// nothing to write open no batch (a staged one would take a region).
    pub(crate) fn resolve(&mut self) -> u64 {
        self.pending = false;
        self.changed.clear();
        let end = if self.whole {
            self.local.len()
        } else {
            self.high as usize
        };
        for index in 0..end {
            let row = self.resolve_one(index);
            if self.whole || row != self.resolved[index] {
                if self.noting && !self.noted[index] {
                    // At most once per row between drawn frames: within the
                    // reservation.
                    self.noted[index] = true;
                    self.before[index] = self.resolved[index];
                    self.moved.push(index as u32);
                }
                self.resolved[index] = row;
                // At most one per row: within the reservation.
                self.changed.push(index as u32);
            }
        }
        self.whole_since |= self.whole;
        self.whole = false;
        self.changed.len() as u64 * ROW_SIZE
    }

    /// The rows whose resolved bytes changed since the last drawn frame,
    /// each once.
    pub(crate) fn moved(&self) -> &[u32] {
        &self.moved
    }

    /// Row `index` as the last drawn frame read it: before its first change
    /// since, else as it is.
    pub(crate) fn before(&self, index: u32) -> &RowResolved {
        let at = index as usize;
        match self.noted.get(at) {
            Some(true) => &self.before[at],
            _ => self.resolved.get(at).unwrap_or(&RowResolved::IDENTITY),
        }
    }

    /// Row `index` as it is now (the identity past the table).
    pub(crate) fn now(&self, index: u32) -> &RowResolved {
        self.resolved
            .get(index as usize)
            .unwrap_or(&RowResolved::IDENTITY)
    }

    /// Whether row `index`'s local row was written, or its drawn scroll
    /// offset changed, since the last drawn frame.
    pub(crate) fn rewritten(&self, index: u32) -> bool {
        self.rewritten_at.get(index as usize) == Some(&true)
    }

    /// Whether the table was resolved whole since the last drawn frame: a
    /// new window, or a loss.
    pub(crate) const fn whole_since(&self) -> bool {
        self.whole_since
    }

    /// Keep the changes damage reads from the next change on (`on`), or
    /// not: set after each drawn frame, on while it left a picture to
    /// damage. Off, the next frame is redrawn whole and reads none of them.
    pub(crate) const fn set_noting(&mut self, on: bool) {
        self.noting = on;
    }

    /// A frame drew the rows as they are: the changes since start over.
    pub(crate) fn drawn(&mut self) {
        for &index in &self.moved {
            self.noted[index as usize] = false;
        }
        self.moved.clear();
        for &index in &self.rewritten {
            self.rewritten_at[index as usize] = false;
        }
        self.rewritten.clear();
        self.whole_since = false;
    }

    /// Write the rows the last [`Self::resolve`] changed; returns the bytes.
    pub(crate) fn write(&mut self, sink: &mut dyn Sink) -> u64 {
        for &index in &self.changed {
            let row = &self.resolved[index as usize];
            sink.write(u64::from(index) * ROW_SIZE, bytemuck::bytes_of(row));
        }
        let bytes = self.changed.len() as u64 * ROW_SIZE;
        self.changed.clear();
        bytes
    }

    fn resolve_one(&mut self, index: usize) -> RowResolved {
        let Some(row) = self.local[index] else {
            return RowResolved::IDENTITY;
        };
        let mut affine = row.affine;
        let mut opacity = row.opacity;
        let mut parent = row.parent();
        let mut depth = 0;
        // The rows followed, the row first, and whether any has a viewport.
        let mut chain = [0u32; MAX_DEPTH as usize + 1];
        chain[0] = index as u32;
        let mut len = 1;
        let mut clipped = viewport(&row).is_some();
        let mut scrolled = is_scroll(&row);
        while let Some(up) = parent {
            depth += 1;
            if depth > MAX_DEPTH {
                self.depth_exceeded += 1;
                break;
            }
            let Some(up_row) = self.local.get(up.get() as usize).copied().flatten() else {
                break;
            };
            affine = compose(up_row.affine, affine);
            opacity *= up_row.opacity;
            parent = up_row.parent();
            chain[len] = up.get();
            len += 1;
            clipped |= viewport(&up_row).is_some();
            scrolled |= is_scroll(&up_row);
        }
        // A Scroll row's offset as drawn: as written unless it rounds below.
        let mut drawn = row.affine[2];
        let mut clip_box = RowResolved::UNCLIPPED_BOX;
        if clipped || scrolled {
            // Top down: each viewport in its parent's world units, and each
            // scroll's offset rounded under its parent's world. A chain with
            // a scroll takes this product whether or not an offset rounds,
            // so its rows' bytes do not change when an offset turns whole
            // (the two products can differ in the last bit); a chain with
            // viewports alone keeps the bottom-up one.
            let mut world = [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0]];
            for &at in chain[..len].iter().rev() {
                let Some(local) = self.local[at as usize] else {
                    continue;
                };
                if let Some(view) = viewport(&local) {
                    let [x0, y0, x1, y1] = map_box(&world, &view);
                    clip_box = [
                        clip_box[0].max(x0),
                        clip_box[1].max(y0),
                        clip_box[2].min(x1),
                        clip_box[3].min(y1),
                    ];
                }
                world = match scroll_step(&world, &local) {
                    Some((stepped, moved)) => {
                        if at as usize == index {
                            drawn = moved;
                        }
                        stepped
                    }
                    None => {
                        if at as usize == index {
                            drawn = local.affine[2];
                        }
                        compose(world, local.affine)
                    }
                };
            }
            if scrolled {
                affine = world;
            }
            if !(clip_box[0] <= clip_box[2] && clip_box[1] <= clip_box[3]) {
                // Nothing shows: an empty box at the first corner.
                clip_box = [clip_box[0], clip_box[1], clip_box[0], clip_box[1]];
            }
        }
        if is_scroll(&row) {
            let was = std::mem::replace(&mut self.scroll_drawn[index], drawn);
            if self.noting
                && !self.rewritten_at[index]
                && was.map(f32::to_bits) != drawn.map(f32::to_bits)
            {
                // A scroll whose offset an ancestor's new map rounds anew
                // moved its content inside its container though its local
                // row was kept: a hull over it no longer holds its old
                // picture. At most once per row between drawn frames:
                // within the reservation.
                self.rewritten_at[index] = true;
                self.rewritten.push(index as u32);
            }
        }
        RowResolved::new(affine, opacity, RowLocal::NO_CLIP, clip_box)
    }
}

fn is_scroll(row: &RowLocal) -> bool {
    row.row_kind() == Some(RowKind::Scroll)
}

/// How far a world's linear part may sit from a positive scale times the
/// identity and still count as one, relative to that scale: the glyph
/// shader's `GLYPH_SCALE_EPSILON`. The shader holds each diagonal within
/// it of the window's scale, so its two diagonals may differ by twice it;
/// [`scroll_step`] takes the off-diagonals within it of the larger
/// diagonal and the diagonals within twice it of each other, with 2 % to
/// spare for f32, so every part on the shader's whole-pixel path rounds
/// (a zoomed parent, whose glyphs take the transformed path, rounds too).
const SCALE_EPSILON: f32 = 1.0e-5;

/// Scroll row `local` composed onto `world`, its parent's world affine,
/// with its offset rounded to whole device pixels (the module doc): the
/// row's world affine and its translation as drawn, in its parent's units.
/// None when `local` is no Scroll row, `world`'s linear part is not within
/// [`SCALE_EPSILON`] of a positive scale times the identity, the offset
/// already moves by whole pixels, or its drawn offset is not finite;
/// [`compose`] stands then.
fn scroll_step(world: &[[f32; 2]; 3], local: &RowLocal) -> Option<([[f32; 2]; 3], [f32; 2])> {
    if !is_scroll(local) {
        return None;
    }
    // Columns: where the x axis goes, then where the y axis goes.
    let [[x_x, x_y], [y_x, y_y], [tx, ty]] = *world;
    let near = 1.02 * SCALE_EPSILON * x_x.max(y_y);
    let is_scale = x_x > 0.0
        && y_y > 0.0
        && x_y.abs() <= near
        && y_x.abs() <= near
        && (y_y - x_x).abs() <= 2.0 * near;
    if !is_scale {
        return None;
    }
    // The offset in device pixels, as `compose` maps it.
    let apply = |[u, v]: [f32; 2]| [x_x * u + y_x * v, x_y * u + y_y * v];
    let device = apply(local.affine[2]);
    let whole = device.map(f32::round);
    if whole == device || !whole.iter().all(|v| v.is_finite()) {
        return None;
    }
    let [col_x, col_y, _] = local.affine;
    let stepped = [apply(col_x), apply(col_y), [tx + whole[0], ty + whole[1]]];
    // The offset that maps to `whole`: the linear part's inverse applied.
    let drawn = if x_y == 0.0 && y_x == 0.0 {
        [whole[0] / x_x, whole[1] / y_y]
    } else {
        // In f64: the determinant, a scale squared, would overflow f32
        // past a scale near 1.8e19 and lose its digits to a subnormal
        // below one near 1e-19.
        let [a, b, c, d] = [x_x, x_y, y_x, y_y].map(f64::from);
        let [wx, wy] = whole.map(f64::from);
        let det = a * d - b * c;
        [
            ((d * wx - c * wy) / det) as f32,
            ((a * wy - b * wx) / det) as f32,
        ]
    };
    // Under a subnormal scale the inverse overflows f32: the offset is
    // drawn as written there.
    if !drawn.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some((stepped, drawn))
}

/// `outer ∘ inner` for 2×3 affines stored as columns `[a, b], [c, d], [tx, ty]`.
pub(crate) fn compose(outer: [[f32; 2]; 3], inner: [[f32; 2]; 3]) -> [[f32; 2]; 3] {
    let apply = |v: [f32; 2]| {
        [
            outer[0][0] * v[0] + outer[1][0] * v[1],
            outer[0][1] * v[0] + outer[1][1] * v[1],
        ]
    };
    let [a, b] = apply(inner[0]);
    let [c, d] = apply(inner[1]);
    let [tx, ty] = apply(inner[2]);
    [[a, b], [c, d], [tx + outer[2][0], ty + outer[2][1]]]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compose_applies_inner_first() {
        let scale2 = [[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]];
        let shift = [[1.0, 0.0], [0.0, 1.0], [3.0, 4.0]];
        // Scale after shifting: (x + 3, y + 4) * 2.
        assert_eq!(compose(scale2, shift), [[2.0, 0.0], [0.0, 2.0], [6.0, 8.0]]);
        // Shift after scaling: 2x + 3.
        assert_eq!(compose(shift, scale2), [[2.0, 0.0], [0.0, 2.0], [3.0, 4.0]]);
    }

    #[test]
    fn a_viewport_clips_its_row_and_every_row_below() {
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        let id = |i| kui_records::PropId::new(i, 0).expect("small");
        let root =
            RowLocal::new(None, RowKind::Affine).with_affine([[2.0, 0.0], [0.0, 2.0], [10.0, 0.0]]);
        let mut scroll = RowLocal::new(Some(kui_records::RowIndex::ZERO), RowKind::Scroll)
            .with_translation(0.0, -50.0);
        scroll.params = [5.0, 20.0, 105.0, 70.0];
        let item = RowLocal::new(
            Some(kui_records::RowIndex::new(1).expect("small")),
            RowKind::Opacity,
        );
        delta.write_row(id(0), root);
        delta.write_row(id(1), scroll);
        delta.write_row(id(2), item);
        let before = rows.version;
        rows.apply(&delta);
        assert!(rows.version > before);
        rows.resolve();
        // In the root's units, scaled by 2 and moved 10 px right.
        let clip = [20.0, 40.0, 220.0, 140.0];
        assert_eq!(rows.resolved[0].clip_box, RowResolved::UNCLIPPED_BOX);
        assert_eq!(rows.resolved[1].clip_box, clip);
        assert_eq!(rows.resolved[2].clip_box, clip, "inherited");
        assert_eq!(rows.resolved[3], RowResolved::IDENTITY);
        // Scrolling moves the content, never its viewport.
        let mut delta = FrameDelta::new();
        delta.write_row(id(1), scroll.with_translation(0.0, -80.0));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(rows.resolved[2].clip_box, clip);
        assert_eq!(rows.resolved[2].affine[2], [10.0, -160.0]);
    }

    fn id(index: u32) -> kui_records::PropId {
        kui_records::PropId::new(index, 0).expect("small")
    }

    fn at(index: u32) -> kui_records::RowIndex {
        kui_records::RowIndex::new(index).expect("small")
    }

    /// Rows 0 (`root`), 1 (a Scroll row under it, moved by `offset`, its
    /// viewport `view`) and 2 (a row under the scroll), resolved.
    fn scrolled(root: [[f32; 2]; 3], offset: [f32; 2], view: [f32; 4]) -> Rows {
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        let mut scroll =
            RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(offset[0], offset[1]);
        scroll.params = view;
        delta.write_row(
            id(0),
            RowLocal::new(None, RowKind::Affine).with_affine(root),
        );
        delta.write_row(id(1), scroll);
        delta.write_row(id(2), RowLocal::new(Some(at(1)), RowKind::Opacity));
        rows.apply(&delta);
        rows.resolve();
        rows
    }

    #[test]
    fn a_scroll_moves_its_content_by_whole_device_pixels_under_a_scale() {
        for scale in [1.0f32, 2.0, 1.5] {
            for part in [0.25f32, 0.5, 0.75] {
                let offset = [-(3.0 + part), 7.0 + part];
                let root = [[scale, 0.0], [0.0, scale], [10.3, 0.0]];
                let rows = scrolled(root, offset, [0.0; 4]);
                let whole = offset.map(|v| (scale * v).round());
                let name = format!("{part} at {scale}x");
                assert_eq!(
                    rows.resolved[1].affine,
                    [[scale, 0.0], [0.0, scale], [10.3 + whole[0], whole[1]]],
                    "{name}"
                );
                assert_eq!(
                    rows.resolved[2].affine, rows.resolved[1].affine,
                    "{name}: below it"
                );
                let local = rows.local(1).expect("written");
                assert_eq!(
                    local.affine[2], offset,
                    "{name}: the local row keeps the offset"
                );
                assert_eq!(
                    rows.drawn_affine(1, local)[2],
                    whole.map(|v| v / scale),
                    "{name}"
                );
            }
        }
        // Halves round away from zero, as layout snaps.
        let rows = scrolled([[1.0, 0.0], [0.0, 1.0], [0.0; 2]], [-3.5, 7.5], [0.0; 4]);
        assert_eq!(rows.resolved[2].affine[2], [-4.0, 8.0]);
    }

    #[test]
    fn a_scroll_under_a_turn_or_by_whole_pixels_keeps_the_composed_affine() {
        let (sin, cos) = 30f32.to_radians().sin_cos();
        let item = RowLocal::new(Some(at(1)), RowKind::Opacity).affine;
        for (root, offset) in [
            ([[cos, sin], [-sin, cos], [40.0, 3.0]], [0.25, -7.5]),
            ([[1.5, 0.0], [0.0, 1.5], [0.3, 0.0]], [2.0, -4.0]),
            ([[2.0, 0.0], [0.0, 1.0], [0.0, 0.0]], [0.25, 0.25]),
        ] {
            let rows = scrolled(root, offset, [0.0; 4]);
            let scroll = rows.local(1).expect("written");
            let composed = compose(root, scroll.affine);
            assert_eq!(rows.resolved[1].affine, composed);
            // From the root down, as every row under a scroll.
            assert_eq!(rows.resolved[2].affine, compose(composed, item));
            assert_eq!(rows.drawn_affine(1, scroll), scroll.affine);
        }
    }

    #[test]
    fn a_scroll_rounds_under_a_scale_within_the_glyph_shaders_tolerance() {
        // A stretch composed with its inverse lands a last bit off uniform
        // (1.7 times 1/1.7 is 0.99999994 in f32), where the glyph shader
        // still places glyphs one by one.
        let stretch = [[1.1, 0.0], [0.0, 1.7], [0.0; 2]];
        let undo = [[1.0 / 1.1, 0.0], [0.0, 1.0 / 1.7], [0.0; 2]];
        let undone = compose([[2.0, 0.0], [0.0, 2.0], [0.5, 0.0]], compose(stretch, undo));
        assert_ne!(undone[0][0], undone[1][1], "not uniform to the bit");
        // Tilted by 7.5e-6 of a scale of 2 (inside the tolerance only
        // relative to the scale), and of a scale of 0.5 by 1.5e-5 of it
        // (outside, though under 1e-5 absolute).
        let tilt = 1.5e-5;
        let offset = [-3.3, 1000.6];
        for (root, rounds) in [
            (undone, true),
            ([[2.0, tilt], [-tilt, 2.0], [0.5, 0.0]], true),
            // Each diagonal 0.8e-5 of 2 from 2, on opposite sides: the
            // glyph shader's whole-pixel path at a window scale of 2.
            (
                [
                    [2.0 * (1.0 - 0.8e-5), 0.0],
                    [0.0, 2.0 * (1.0 + 0.8e-5)],
                    [0.5, 0.0],
                ],
                true,
            ),
            ([[2.0, 0.0], [0.0, 2.0 * (1.0 + 1.0e-4)], [0.5, 0.0]], false),
            ([[2.0, 20.0 * tilt], [0.0, 2.0], [0.5, 0.0]], false),
            ([[0.5, tilt / 2.0], [0.0, 0.5], [0.5, 0.0]], false),
        ] {
            let rows = scrolled(root, offset, [0.0; 4]);
            let scroll = rows.local(1).expect("written");
            let composed = compose(root, scroll.affine);
            let world = rows.resolved[1].affine;
            let drawn = rows.drawn_affine(1, scroll);
            if !rounds {
                assert_eq!(world, composed, "{root:?}");
                assert_eq!(drawn, scroll.affine, "{root:?}");
                continue;
            }
            let linear = [root[0], root[1], [0.0; 2]];
            let whole = compose(linear, scroll.affine)[2].map(f32::round);
            assert_eq!(
                world[..2],
                composed[..2],
                "{root:?}: linear part as composed"
            );
            assert_eq!(world[2], [0.5 + whole[0], whole[1]], "{root:?}");
            // The drawn offset maps back to the whole pixels it was drawn
            // at (the inverse, not the diagonal, under a tilt).
            let back = compose(linear, drawn)[2];
            for axis in 0..2 {
                let miss = (back[axis] - whole[axis]).abs();
                assert!(miss < 1.0e-3, "{root:?}: {back:?} is not {whole:?}");
            }
        }
        // Under a subnormal scale the drawn offset would overflow f32: the
        // offset is drawn as written.
        let tiny = [[2.0e-39, 0.0], [0.0, 2.0e-39], [0.0; 2]];
        let rows = scrolled(tiny, [3.0e38, 0.0], [0.0; 4]);
        let scroll = rows.local(1).expect("written");
        assert_eq!(rows.drawn_affine(1, scroll), scroll.affine);
        assert_eq!(rows.resolved[1].affine, compose(tiny, scroll.affine));
        // Tilted scales whose determinant f32 would overflow (2e19) or
        // round to a subnormal (3e-23): the drawn offset still maps back to
        // the whole pixels it was drawn at.
        for (root, offset) in [
            (
                [[2.0e19, 1.0e13], [0.0, 2.0e19], [0.0; 2]],
                [5.0e-18, 0.3e-19],
            ),
            (
                [[3.0e-23, 1.0e-29], [0.0, 3.0e-23], [0.0; 2]],
                [3.333_333_3e24, 2.0e22],
            ),
        ] {
            let rows = scrolled(root, offset, [0.0; 4]);
            let scroll = rows.local(1).expect("written");
            let linear = [root[0], root[1], [0.0; 2]];
            let whole = compose(linear, scroll.affine)[2].map(f32::round);
            assert_ne!(whole, compose(linear, scroll.affine)[2], "{root:?}: rounds");
            let back = compose(linear, rows.drawn_affine(1, scroll))[2];
            for axis in 0..2 {
                let miss = (back[axis] - whole[axis]).abs();
                assert!(miss < 1.0e-3, "{root:?}: {back:?} is not {whole:?}");
            }
        }
    }

    #[test]
    fn a_viewport_below_a_rounded_scroll_moves_with_its_content() {
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        let mut outer = RowLocal::new(None, RowKind::Scroll).with_translation(0.0, -10.25);
        outer.params = [0.0, 0.0, 100.0, 100.0];
        let mut inner = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.4, 0.0);
        inner.params = [0.0, 20.0, 50.0, 40.0];
        // A second inner scroll whose own offset is whole.
        let whole = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(3.0, 0.0);
        delta.write_row(id(0), outer);
        delta.write_row(id(1), inner);
        delta.write_row(id(2), RowLocal::new(Some(at(1)), RowKind::Opacity));
        delta.write_row(id(3), whole);
        rows.apply(&delta);
        rows.resolve();
        // The outer offset drawn as -10, the inner as 0: the inner box is
        // its own box moved up 10 pixels.
        assert_eq!(rows.resolved[2].affine[2], [0.0, -10.0]);
        assert_eq!(rows.resolved[2].clip_box, [0.0, 10.0, 50.0, 30.0]);
        // Each scroll records its own drawn offset, not its ancestors'.
        assert_eq!(rows.drawn_affine(0, &outer)[2], [0.0, -10.0]);
        assert_eq!(rows.drawn_affine(1, &inner)[2], [0.0, 0.0]);
        assert_eq!(rows.drawn_affine(3, &whole)[2], [3.0, 0.0]);
        assert_eq!(rows.resolved[3].affine[2], [3.0, -10.0]);
    }

    #[test]
    fn a_scroll_that_moves_no_whole_pixel_writes_no_row() {
        let mut rows = scrolled([[1.0, 0.0], [0.0, 1.0], [0.0; 2]], [0.0, -10.25], [0.0; 4]);
        let mut delta = FrameDelta::new();
        let scroll = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.0, -10.4);
        delta.write_row(id(1), scroll);
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 0, "-10.25 and -10.4 both draw at -10");
        let mut delta = FrameDelta::new();
        delta.write_row(id(1), scroll.with_translation(0.0, -10.6));
        rows.apply(&delta);
        assert_eq!(
            rows.resolve(),
            2 * ROW_SIZE,
            "-10.6 draws at -11: the scroll and its row"
        );
    }

    #[test]
    fn a_scroll_rounded_anew_without_a_write_counts_as_rewritten() {
        let mut rows = Rows::new(4);
        rows.set_noting(true);
        let container = |scale: f32, x: f32| {
            RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [x, 0.0]])
        };
        let scroll = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.0, 0.5);
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(1.0, 0.0));
        delta.write_row(id(1), scroll);
        delta.write_row(id(2), RowLocal::new(Some(at(1)), RowKind::Opacity));
        rows.apply(&delta);
        rows.resolve();
        rows.drawn();
        let flagged = |rows: &Rows| (0..3).map(|at| rows.rewritten(at)).collect::<Vec<_>>();
        // A pan keeps the scroll's drawn offset: only the written row.
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(1.0, 7.0));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(flagged(&rows), [true, false, false], "a pan");
        rows.drawn();
        assert_eq!(flagged(&rows), [false; 3], "cleared once drawn");
        // Zoomed out a little: half a point now rounds to none. The scroll
        // counts as rewritten; the row under it does not.
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(0.999, 7.0));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(flagged(&rows), [true, true, false], "zoomed out");
        rows.drawn();
        // Written and rounded anew in one frame: noted once.
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(1.0, 7.0));
        delta.write_row(id(1), scroll.with_translation(0.0, 0.6));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(flagged(&rows), [true, true, false], "written and rounded");
        assert_eq!(rows.rewritten.iter().filter(|&&at| at == 1).count(), 1);
    }

    #[test]
    fn a_whole_offset_turning_fractional_without_moving_writes_no_row() {
        // At 1.5x an item at a fraction of a point under a scroll: -10
        // points is -15 pixels exactly, and -10.2 is drawn there too. Were
        // the item composed from the row up while the offset is whole and
        // from the root down once it rounds, the two would differ in the
        // last bit (0.71 under -10 and under -10.2 here) and the item be
        // rewritten though nothing moved.
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        let root = [[1.5, 0.0], [0.0, 1.5], [0.0; 2]];
        let scroll = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.0, -10.0);
        let item = RowLocal::new(Some(at(1)), RowKind::Affine).with_translation(0.37, 0.71);
        delta.write_row(
            id(0),
            RowLocal::new(None, RowKind::Affine).with_affine(root),
        );
        delta.write_row(id(1), scroll);
        delta.write_row(id(2), item);
        rows.apply(&delta);
        rows.resolve();
        let mut delta = FrameDelta::new();
        delta.write_row(id(1), scroll.with_translation(0.0, -10.2));
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 0, "-10 and -10.2 both draw at -15 pixels");
    }

    fn prop(index: u32, generation: u32) -> kui_records::PropId {
        kui_records::PropId::new(index, generation).expect("small")
    }

    #[test]
    fn stale_generation_writes_and_removals_are_ignored_and_counted() {
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        delta.write_row(
            prop(1, 2),
            RowLocal::new(None, RowKind::Affine).with_translation(10.0, 20.0),
        );
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(rows.stale_writes, 0);
        assert_eq!(rows.resolved[1].affine[2], [10.0, 20.0]);

        // Stale write (gen 1 < 2) and stale remove (gen 0 < 2) are dropped.
        let mut stale = FrameDelta::new();
        stale.write_row(
            prop(1, 1),
            RowLocal::new(None, RowKind::Affine).with_translation(99.0, 99.0),
        );
        rows.apply(&stale);
        assert_eq!(rows.stale_writes, 1);
        assert_eq!(rows.local(1).unwrap().affine[2], [10.0, 20.0]);

        let mut stale_rm = FrameDelta::new();
        stale_rm.remove_row(prop(1, 0));
        rows.apply(&stale_rm);
        assert_eq!(rows.stale_writes, 2);
        assert!(rows.local(1).is_some());

        // Same generation write (gen 2) succeeds while Live.
        let mut live = FrameDelta::new();
        live.write_row(
            prop(1, 2),
            RowLocal::new(None, RowKind::Affine).with_translation(30.0, 40.0),
        );
        rows.apply(&live);
        rows.resolve();
        assert_eq!(rows.stale_writes, 2);
        assert_eq!(rows.resolved[1].affine[2], [30.0, 40.0]);

        // Remove at gen 2 clears the slot; a subsequent write at gen 2 is stale.
        let mut rm = FrameDelta::new();
        rm.remove_row(prop(1, 2));
        rows.apply(&rm);
        rows.resolve();
        assert!(rows.local(1).is_none());
        assert_eq!(rows.resolved[1], RowResolved::IDENTITY);

        let mut after_rm = FrameDelta::new();
        after_rm.write_row(
            prop(1, 2),
            RowLocal::new(None, RowKind::Affine).with_translation(55.0, 66.0),
        );
        rows.apply(&after_rm);
        assert_eq!(rows.stale_writes, 3);
        assert!(rows.local(1).is_none());

        // Strictly newer generation (gen 3) re-occupies the slot.
        let mut next = FrameDelta::new();
        next.write_row(
            prop(1, 3),
            RowLocal::new(None, RowKind::Affine).with_translation(7.0, 8.0),
        );
        rows.apply(&next);
        rows.resolve();
        assert_eq!(rows.stale_writes, 3);
        assert_eq!(rows.resolved[1].affine[2], [7.0, 8.0]);

        // FULL reset clears generation tracking so gen 0 is accepted again.
        rows.reset();
        let mut fresh = FrameDelta::new();
        fresh.write_row(
            prop(1, 0),
            RowLocal::new(None, RowKind::Affine).with_translation(1.0, 2.0),
        );
        rows.apply(&fresh);
        rows.resolve();
        assert_eq!(rows.stale_writes, 3);
        assert_eq!(rows.resolved[1].affine[2], [1.0, 2.0]);
    }

    #[test]
    fn occupant_replacement_resets_scroll_drawn_and_marks_rewritten() {
        let mut rows = Rows::new(4);
        rows.set_noting(true);
        let mut delta = FrameDelta::new();
        delta.write_row(
            prop(0, 1),
            RowLocal::new(None, RowKind::Affine).with_affine([[1.0, 0.0], [0.0, 1.0], [0.0; 2]]),
        );
        delta.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.0, -10.25),
        );
        rows.apply(&delta);
        rows.resolve();
        rows.drawn();
        assert_eq!(rows.scroll_drawn[1], [0.0, -10.0]);

        // New occupant (gen 2) at the same index takes a Scroll with a whole
        // offset at a turned parent (no scroll rounding) -> scroll_drawn is
        // reset to the new occupant's translation and row is marked rewritten.
        let mut replace = FrameDelta::new();
        replace.write_row(
            prop(1, 2),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(5.0, 6.0),
        );
        rows.apply(&replace);
        rows.resolve();
        assert_eq!(rows.scroll_drawn[1], [5.0, 6.0]);
        assert!(rows.rewritten(1));
        assert_eq!(rows.resolved[1].affine[2], [5.0, 6.0]);
    }

    #[test]
    fn remove_row_resets_row_and_orphaned_descendants_and_writes_bound() {
        let mut rows = Rows::new(4);
        rows.set_noting(true);
        let mut setup = FrameDelta::new();
        let mut clip = RowLocal::new(None, RowKind::Scroll).with_translation(10.0, 20.0);
        clip.params = [0.0, 0.0, 50.0, 40.0];
        setup.write_row(prop(1, 1), clip);
        setup.write_row(
            prop(2, 1),
            RowLocal::new(Some(at(1)), RowKind::Affine).with_translation(3.0, 4.0),
        );
        rows.apply(&setup);
        rows.resolve();
        rows.drawn();
        assert_eq!(rows.resolved[2].affine[2], [13.0, 24.0]);
        assert_eq!(rows.resolved[2].clip_box, [0.0, 0.0, 50.0, 40.0]);

        let mut rm = FrameDelta::new();
        rm.remove_row(prop(1, 1));
        assert!(
            rows.write_bound(&rm, false) >= 3 * ROW_SIZE,
            "remove-only delta must reserve row upload bytes"
        );
        rows.apply(&rm);
        let written = rows.resolve();
        assert_eq!(written, 2 * ROW_SIZE, "removed row and child both changed");
        assert_eq!(rows.resolved[1], RowResolved::IDENTITY);
        assert_eq!(rows.resolved[2].affine[2], [3.0, 4.0]);
        assert_eq!(rows.resolved[2].clip_box, RowResolved::UNCLIPPED_BOX);
        assert!(rows.rewritten(1));
    }

    #[test]
    fn clip_row_clips_descendants_without_scroll_rounding() {
        let mut rows = Rows::new(4);
        let mut delta = FrameDelta::new();
        let root =
            RowLocal::new(None, RowKind::Affine).with_affine([[2.0, 0.0], [0.0, 2.0], [10.0, 0.0]]);
        let mut clip = RowLocal::new(Some(at(0)), RowKind::Clip).with_translation(0.25, -10.3);
        clip.params = [5.0, 20.0, 105.0, 70.0];
        let child = RowLocal::new(Some(at(1)), RowKind::Opacity);
        delta.write_row(id(0), root);
        delta.write_row(id(1), clip);
        delta.write_row(id(2), child);
        rows.apply(&delta);
        rows.resolve();

        let expected_box = [20.0, 40.0, 220.0, 140.0];
        assert_eq!(rows.resolved[0].clip_box, RowResolved::UNCLIPPED_BOX);
        assert_eq!(rows.resolved[1].clip_box, expected_box);
        assert_eq!(rows.resolved[2].clip_box, expected_box);
        // Unlike RowKind::Scroll, RowKind::Clip keeps its fractional translation exact.
        assert_eq!(rows.resolved[1].affine[2], [10.5, -20.6]);
        assert_eq!(rows.resolved[2].affine[2], [10.5, -20.6]);
    }
}
