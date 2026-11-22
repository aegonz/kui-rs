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

use kui_records::{FrameDelta, RowKind, RowLocal, RowResolved};

use crate::upload::Sink;

/// The deepest parent chain followed; deeper rows stop at this ancestor.
const MAX_DEPTH: u32 = 64;
const ROW_SIZE: u64 = size_of::<RowResolved>() as u64;

/// Local rows and the resolved mirror of the GPU's row table.
pub(crate) struct Rows {
    local: Vec<Option<RowLocal>>,
    resolved: Vec<RowResolved>,
    /// Rows below this may differ from the identity.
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
    /// Since the last drawn frame: the rows whose local row was written
    /// (each once), so damage knows which rows a moved container carried
    /// as they were. Reserved at the table's size.
    rewritten: Vec<u32>,
    rewritten_at: Vec<bool>,
    /// `moved`, `before` and `rewritten` are kept only while there is a
    /// picture to damage ([`Self::set_noting`]): a window drawn whole pays
    /// nothing for them.
    noting: bool,
    pub(crate) out_of_range: u64,
    pub(crate) depth_exceeded: u64,
    /// Bumped whenever a local row is written or dropped: the layering's
    /// containers are read again when it moves.
    pub(crate) version: u64,
}

/// A Scroll row's viewport, in its parent's units, if it has one.
pub(crate) fn viewport(row: &RowLocal) -> Option<[f32; 4]> {
    let [x0, y0, x1, y1] = row.params;
    (row.row_kind() == Some(RowKind::Scroll) && x0 < x1 && y0 < y1).then_some(row.params)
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
            noting: false,
            out_of_range: 0,
            depth_exceeded: 0,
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

    /// Forget every local row: a FULL delta.
    pub(crate) fn reset(&mut self) {
        for row in &mut self.local[..self.high as usize] {
            *row = None;
        }
        self.pending = true;
        self.version += 1;
    }

    /// The GPU's table was lost: the next resolve writes every row.
    pub(crate) const fn lose(&mut self) {
        self.whole = true;
        self.pending = true;
    }

    /// Take a delta's local rows.
    pub(crate) fn apply(&mut self, delta: &FrameDelta) {
        for write in delta.rows() {
            let index = write.id.index();
            match self.local.get_mut(index as usize) {
                Some(slot) => {
                    *slot = Some(write.row);
                    let at = index as usize;
                    if self.noting && !self.rewritten_at[at] {
                        // Once per row between drawn frames: within the
                        // reservation.
                        self.rewritten_at[at] = true;
                        self.rewritten.push(index);
                    }
                    self.high = self.high.max(index + 1);
                    self.pending = true;
                    self.version += 1;
                }
                None => self.out_of_range += 1,
            }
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
        let changes = self.pending || full || !delta.rows().is_empty();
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

    /// Whether row `index`'s local row was written since the last drawn
    /// frame.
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
        }
        let mut clip_box = RowResolved::UNCLIPPED_BOX;
        if clipped {
            // Top down: each viewport in its parent's world units.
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
                world = compose(world, local.affine);
            }
            if !(clip_box[0] <= clip_box[2] && clip_box[1] <= clip_box[3]) {
                // Nothing shows: an empty box at the first corner.
                clip_box = [clip_box[0], clip_box[1], clip_box[0], clip_box[1]];
            }
        }
        RowResolved::new(affine, opacity, RowLocal::NO_CLIP, clip_box)
    }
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
}
