//! The row table: local rows from the deltas, resolved into the world rows
//! the GPU reads.
//!
//! **Unified top-down composition & `O(|dirty subtree|)` resolve.** Every row
//! composes top-down from its parent's resolved [`RowResolved`] (matching the
//! oracle resolver in `tests/common/mod.rs` across all chains, scrolled or
//! not). Parent-to-child links are maintained in a pre-allocated doubly-linked
//! intrusive list (`O(1)` link, unlink, and reparent). An incremental
//! [`Rows::resolve`] collects only the union of dirty subtrees via an
//! iterative DFS and resolves each touched row at most once (`O(|dirty
//! subtree|)`), while a whole-table or post-`FULL` resolve visits each row at
//! most once (`O(high)` / `O(max_rows)`). Cycles and chains deeper than
//! [`MAX_DEPTH`] resolve canonically to [`RowResolved::IDENTITY`] regardless
//! of traversal order and increment `depth_exceeded`.
//!
//! **Viewports and axis-aligned clips.** A [`RowKind::Scroll`] or
//! [`RowKind::Clip`] row whose `params` hold a box `x0, y0, x1, y1` with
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
//!
//! **Container-geometry handoff & sub-pixel version skip.** `Rows::version`
//! advances inside [`Rows::resolve`] only when a structural/non-translation
//! change occurred, at least one resolved row changed, or a Scroll row's
//! drawn offset changed. A sub-pixel scroll that stays on the same whole
//! device pixel leaves `version` unchanged so `Containers::update` exits in
//! `O(1)` with zero `geom()` calls. When every dirty root is a pure
//! translation on an existing container (`Affine`, `Scroll`, or `Clip`), no
//! strict descendant's `RowGeom` can change (their `container`, `to_container`,
//! `scales`, `px`, nested `viewport_foot`, and nested `scroll_step` depend
//! only on ancestors' 2×2 linear part), so `Rows` hands `Containers::update`
//! only the dirty root(s) rather than their descendants (`F-416` Step A).
//! Otherwise `Rows` accumulates every touched row in `geom_touched` (or marks
//! `whole_geom` after `reset`/`lose`) until `Containers::update` consumes them
//! via [`Rows::clear_geom_touched`].
//!
//! **Contiguous ascending row uploads.** [`Rows::resolve`] marks changed rows
//! in a pre-allocated bitset (`changed_bits`) bounded by `[changed_min_word,
//! changed_max_word]`. [`Rows::write`] scans only that word span and emits one
//! contiguous `sink.write` slice per run of set bits across word boundaries,
//! so recycled out-of-DFS-order rows still coalesce into minimal mapped copies
//! and staged `copy_buffer_to_buffer` commands (`F-416` Step B).

use kui_records::{FrameDelta, RowIndex, RowKind, RowLocal, RowResolved};

use crate::upload::Sink;

/// The deepest parent chain followed; deeper rows resolve to identity and
/// increment `depth_exceeded`.
const MAX_DEPTH: u32 = 64;
const ROW_SIZE: u64 = size_of::<RowResolved>() as u64;
/// Sentinel for empty intrusive-list links.
const NONE: u32 = u32::MAX;
/// Sentinel stored in `resolve_epoch` while a row is on the active walk stack.
const IN_PROGRESS: u32 = u32::MAX;
/// Sentinel depth stored for cyclic or over-depth rows.
const INVALID_DEPTH: u8 = u8::MAX;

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
    /// Pre-allocated doubly-linked intrusive child list (`NONE` = empty).
    prev_parent: Vec<u32>,
    first_child: Vec<u32>,
    prev_sibling: Vec<u32>,
    next_sibling: Vec<u32>,
    /// Rows below this may differ from the identity or hold non-default
    /// generation state.
    high: u32,
    /// The whole GPU table must be written (a new window or lost table: the
    /// slab starts zeroed/garbage, which is not the identity).
    whole: bool,
    /// A `FULL` reset cleared `0..high`; the next resolve scans `0..high`
    /// without forcing unchanged `IDENTITY` rows past `high` onto the GPU.
    reset_pending: bool,
    pending: bool,
    /// Pre-allocated dirty-root queue for incremental resolves.
    dirty_roots: Vec<u32>,
    in_dirty: Vec<bool>,
    /// Pre-allocated scratch for iterative dirty-subtree collection & memoized
    /// top-down resolution.
    subtree_dirty: Vec<bool>,
    touched: Vec<u32>,
    dfs_stack: Vec<u32>,
    walk_stack: Vec<u32>,
    resolve_epoch: Vec<u32>,
    epoch: u32,
    chain_depth: Vec<u8>,
    /// Whether an apply since the last resolve touched row structure, a
    /// non-Scroll row, or a Scroll row field other than its translation.
    /// Keeps sub-pixel Scroll no-ops from bumping `version`, while ensuring
    /// Affine/Clip translations still bump `version` even under degenerate
    /// zero-scale or cyclic ancestors.
    version_dirty: bool,
    /// Whether an apply since the last resolve touched row structure, a
    /// non-container row, or a container field other than its translation.
    /// When `false`, pure container translations cannot change any strict
    /// descendant's `RowGeom`, so `geom_touched` receives only `dirty_roots`.
    descendant_geom_dirty: bool,
    /// Set during [`Self::resolve`] if any Scroll row's `scroll_drawn` bits
    /// changed.
    drawn_changed: bool,
    /// Rows touched since the last [`Self::clear_geom_touched`], handed to
    /// `Containers::update` (skipped when `whole_geom` is set).
    geom_touched: Vec<u32>,
    in_geom_touched: Vec<bool>,
    whole_geom: bool,
    /// Bitset of rows the last [`Self::resolve`] changed, for ascending
    /// contiguous-run uploads in [`Self::write`]; pre-allocated at
    /// `max_rows.div_ceil(64)` words so steady frames allocate nothing.
    changed_bits: Vec<u64>,
    /// Number of set bits currently in `changed_bits`.
    changed_count: u32,
    /// Inclusive bounds of non-zero words in `changed_bits` (valid when
    /// `changed_count > 0`).
    changed_min_word: usize,
    changed_max_word: usize,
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
    /// Bumped in [`Self::resolve`] whenever geometry, resolved rows, or a
    /// Scroll row's drawn offset changed: `Containers::update` exits in `O(1)`
    /// while it stays equal.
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
            prev_parent: vec![NONE; rows],
            first_child: vec![NONE; rows],
            prev_sibling: vec![NONE; rows],
            next_sibling: vec![NONE; rows],
            high: 0,
            whole: true,
            reset_pending: false,
            pending: true,
            dirty_roots: Vec::with_capacity(rows),
            in_dirty: vec![false; rows],
            subtree_dirty: vec![false; rows],
            touched: Vec::with_capacity(rows),
            dfs_stack: Vec::with_capacity(rows),
            walk_stack: Vec::with_capacity(rows),
            resolve_epoch: vec![0; rows],
            epoch: 0,
            chain_depth: vec![0; rows],
            version_dirty: true,
            descendant_geom_dirty: true,
            drawn_changed: false,
            geom_touched: Vec::with_capacity(rows),
            in_geom_touched: vec![false; rows],
            whole_geom: true,
            changed_bits: vec![0; rows.div_ceil(64)],
            changed_count: 0,
            changed_min_word: usize::MAX,
            changed_max_word: 0,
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

    /// Whether `Containers::update` must scan `0..high` whole (new window,
    /// `FULL` reset, or table loss) rather than only [`Self::geom_touched`].
    pub(crate) const fn whole_geom(&self) -> bool {
        self.whole_geom
    }

    /// Deduplicated rows touched since the last [`Self::clear_geom_touched`],
    /// valid when [`Self::whole_geom`] is `false`.
    pub(crate) fn geom_touched(&self) -> &[u32] {
        &self.geom_touched
    }

    /// Mark container geometry synchronized with the current resolved table.
    pub(crate) fn clear_geom_touched(&mut self) {
        self.whole_geom = false;
        for &row in &self.geom_touched {
            self.in_geom_touched[row as usize] = false;
        }
        self.geom_touched.clear();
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

    /// Unlink `child` from its current parent's intrusive child list in `O(1)`.
    #[inline]
    fn unlink(&mut self, child: usize) {
        let parent = self.prev_parent[child];
        if parent == NONE {
            return;
        }
        let prev = self.prev_sibling[child];
        let next = self.next_sibling[child];
        if prev != NONE {
            self.next_sibling[prev as usize] = next;
        } else {
            self.first_child[parent as usize] = next;
        }
        if next != NONE {
            self.prev_sibling[next as usize] = prev;
        }
        self.prev_parent[child] = NONE;
        self.prev_sibling[child] = NONE;
        self.next_sibling[child] = NONE;
    }

    /// Link `child` at the head of `parent`'s intrusive child list in `O(1)`.
    #[inline]
    fn link(&mut self, parent: u32, child: usize) {
        let p = parent as usize;
        if p >= self.local.len() || p == child {
            return;
        }
        debug_assert_eq!(self.prev_parent[child], NONE);
        let head = self.first_child[p];
        self.prev_parent[child] = parent;
        self.prev_sibling[child] = NONE;
        self.next_sibling[child] = head;
        if head != NONE {
            self.prev_sibling[head as usize] = child as u32;
        }
        self.first_child[p] = child as u32;
    }

    #[inline]
    fn mark_dirty(&mut self, index: u32) {
        let at = index as usize;
        if !self.in_dirty[at] {
            self.in_dirty[at] = true;
            self.dirty_roots.push(index);
        }
    }

    fn clear_dirty_roots(&mut self) {
        for &u in &self.dirty_roots {
            self.in_dirty[u as usize] = false;
        }
        self.dirty_roots.clear();
    }

    fn clear_geom_touched_list(&mut self) {
        for &u in &self.geom_touched {
            self.in_geom_touched[u as usize] = false;
        }
        self.geom_touched.clear();
    }

    fn bump_epoch(&mut self) {
        if self.epoch >= IN_PROGRESS - 2 {
            self.resolve_epoch.fill(0);
            self.epoch = 1;
        } else {
            self.epoch += 1;
        }
    }

    fn clear_changed(&mut self) {
        if self.changed_count > 0 {
            self.changed_bits[self.changed_min_word..=self.changed_max_word].fill(0);
            self.changed_count = 0;
            self.changed_min_word = usize::MAX;
            self.changed_max_word = 0;
        }
    }

    /// Forget every local row and reset generation tracking: a FULL delta.
    pub(crate) fn reset(&mut self) {
        let end = self.high as usize;
        for i in 0..end {
            self.unlink(i);
            self.local[i] = None;
        }
        self.generation[..end].fill(0);
        self.slot_state[..end].fill(SlotState::Empty);
        self.scroll_drawn[..end].fill([0.0; 2]);
        self.clear_dirty_roots();
        self.clear_geom_touched_list();
        self.whole_geom = true;
        self.version_dirty = true;
        self.descendant_geom_dirty = true;
        self.reset_pending = true;
        self.pending = true;
    }

    /// The GPU's table was lost: the next resolve writes every row.
    pub(crate) const fn lose(&mut self) {
        self.whole = true;
        self.whole_geom = true;
        self.version_dirty = true;
        self.descendant_geom_dirty = true;
        self.pending = true;
    }

    /// Take a delta's row removals (first) and local row writes, validating
    /// `PropId` generations and maintaining the intrusive child list in `O(1)`.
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
                self.unlink(at);
                self.scroll_drawn[at] = [0.0; 2];
                if self.noting && !self.rewritten_at[at] {
                    self.rewritten_at[at] = true;
                    self.rewritten.push(index);
                }
                self.mark_dirty(index);
                self.version_dirty = true;
                self.descendant_geom_dirty = true;
                self.pending = true;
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
            let old = self.local[at];
            if !replaced
                && old.is_some_and(|o| bytemuck::bytes_of(&o) == bytemuck::bytes_of(&write.row))
            {
                continue;
            }
            self.generation[at] = next_gen;
            self.slot_state[at] = SlotState::Live;
            let container_translation_only = !replaced
                && is_container(&write.row)
                && old.is_some_and(|o| {
                    o.row_kind() == write.row.row_kind()
                        && o.parent() == write.row.parent()
                        && bytemuck::bytes_of(&o.params) == bytemuck::bytes_of(&write.row.params)
                        && o.clip == write.row.clip
                        && bytemuck::bytes_of(&o.affine[0])
                            == bytemuck::bytes_of(&write.row.affine[0])
                        && bytemuck::bytes_of(&o.affine[1])
                            == bytemuck::bytes_of(&write.row.affine[1])
                });
            if !(container_translation_only && is_scroll(&write.row)) {
                self.version_dirty = true;
            }
            if !container_translation_only {
                self.descendant_geom_dirty = true;
            }
            let new_parent = write.row.parent().map_or(NONE, RowIndex::get);
            if self.prev_parent[at] != new_parent {
                self.unlink(at);
                if new_parent != NONE {
                    self.link(new_parent, at);
                }
            }
            self.local[at] = Some(write.row);
            if replaced {
                self.scroll_drawn[at] = write.row.affine[2];
            }
            if self.noting && !self.rewritten_at[at] {
                // Once per row between drawn frames: within the reservation.
                self.rewritten_at[at] = true;
                self.rewritten.push(index);
            }
            self.mark_dirty(index);
            self.high = self.high.max(index + 1);
            self.pending = true;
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

    /// Collect the union of dirty subtrees into `self.touched` in
    /// `O(|dirty subtree|)` using an iterative DFS (cycle-safe, zero allocs).
    /// Leaves `self.dirty_roots` intact until [`Self::resolve`] finishes
    /// updating `geom_touched`.
    fn collect_touched(&mut self) {
        self.touched.clear();
        self.dfs_stack.clear();
        for &root in &self.dirty_roots {
            self.dfs_stack.push(root);
        }
        while let Some(u) = self.dfs_stack.pop() {
            let at = u as usize;
            if self.subtree_dirty[at] {
                continue;
            }
            self.subtree_dirty[at] = true;
            self.touched.push(u);
            let mut child = self.first_child[at];
            while child != NONE {
                if !self.subtree_dirty[child as usize] {
                    self.dfs_stack.push(child);
                }
                child = self.next_sibling[child as usize];
            }
        }
    }

    /// Resolve the table, noting every row whose bytes changed; returns the
    /// bytes [`Self::write`] then writes. Resolving first lets a frame with
    /// nothing to write open no batch (a staged one would take a region).
    pub(crate) fn resolve(&mut self) -> u64 {
        self.pending = false;
        self.clear_changed();
        self.drawn_changed = false;
        let full_table = self.whole;
        let scan_all = full_table || self.reset_pending;
        self.bump_epoch();
        if scan_all {
            self.clear_dirty_roots();
            let end = if full_table {
                self.local.len()
            } else {
                self.high as usize
            };
            for u in 0..end {
                if self.resolve_epoch[u] != self.epoch {
                    self.resolve_chain(u as u32, full_table, false);
                }
            }
            self.whole_since |= full_table;
            self.whole = false;
            self.reset_pending = false;
            self.version_dirty = false;
            self.descendant_geom_dirty = false;
            self.version += 1;
            self.whole_geom = true;
            self.clear_geom_touched_list();
        } else {
            self.collect_touched();
            for i in 0..self.touched.len() {
                let u = self.touched[i];
                if self.resolve_epoch[u as usize] != self.epoch {
                    self.resolve_chain(u, false, true);
                }
            }
            for &u in &self.touched {
                self.subtree_dirty[u as usize] = false;
            }
            let geom_changed = self.version_dirty || self.changed_count > 0 || self.drawn_changed;
            let descendants_dirty = self.descendant_geom_dirty;
            self.version_dirty = false;
            self.descendant_geom_dirty = false;
            if geom_changed {
                self.version += 1;
                if !self.whole_geom {
                    let rows_to_check = if descendants_dirty {
                        self.touched.as_slice()
                    } else {
                        self.dirty_roots.as_slice()
                    };
                    for &u in rows_to_check {
                        let at = u as usize;
                        if !self.in_geom_touched[at] {
                            self.in_geom_touched[at] = true;
                            self.geom_touched.push(u);
                        }
                    }
                }
            }
            self.clear_dirty_roots();
        }
        u64::from(self.changed_count) * ROW_SIZE
    }

    /// Walk upward from `start` until an already-resolved ancestor, root, or
    /// cycle is reached, then unwind top-down resolving each row once.
    fn resolve_chain(&mut self, start: u32, force_write: bool, incremental: bool) {
        self.walk_stack.clear();
        let mut cur = start;
        let mut cycle = false;
        let mut stop_parent: Option<u32> = None;
        loop {
            let at = cur as usize;
            self.resolve_epoch[at] = IN_PROGRESS;
            self.walk_stack.push(cur);
            let Some(local) = self.local[at] else {
                break;
            };
            let Some(parent_idx) = local.parent() else {
                break;
            };
            let p = parent_idx.get();
            let pat = p as usize;
            if pat >= self.local.len() || self.local[pat].is_none() {
                break;
            }
            let p_epoch = self.resolve_epoch[pat];
            if p_epoch == IN_PROGRESS {
                cycle = true;
                break;
            }
            if p_epoch == self.epoch || (incremental && !self.subtree_dirty[pat]) {
                stop_parent = Some(p);
                break;
            }
            cur = p;
        }

        if cycle {
            while let Some(v) = self.walk_stack.pop() {
                let vat = v as usize;
                self.depth_exceeded += 1;
                self.chain_depth[vat] = INVALID_DEPTH;
                self.resolve_epoch[vat] = self.epoch;
                if let Some(local) = self.local[vat]
                    && is_scroll(&local)
                {
                    self.record_scroll_drawn(vat, local.affine[2]);
                }
                self.commit_resolved(vat, RowResolved::IDENTITY, force_write);
            }
            return;
        }

        let (mut parent_resolved, mut parent_depth) = match stop_parent {
            Some(p) => (
                self.resolved[p as usize],
                Some(self.chain_depth[p as usize]),
            ),
            None => (RowResolved::IDENTITY, None),
        };

        while let Some(v) = self.walk_stack.pop() {
            let vat = v as usize;
            let Some(local) = self.local[vat] else {
                self.chain_depth[vat] = 0;
                self.resolve_epoch[vat] = self.epoch;
                self.commit_resolved(vat, RowResolved::IDENTITY, force_write);
                parent_resolved = RowResolved::IDENTITY;
                parent_depth = None;
                continue;
            };

            let over_depth = parent_depth.is_some_and(|d| d >= MAX_DEPTH as u8);
            let (resolved, depth) = if over_depth {
                self.depth_exceeded += 1;
                if is_scroll(&local) {
                    self.record_scroll_drawn(vat, local.affine[2]);
                }
                (RowResolved::IDENTITY, INVALID_DEPTH)
            } else {
                let depth = match parent_depth {
                    None => 0,
                    Some(d) => d + 1,
                };
                let resolved = self.compose_from_parent(vat, &local, &parent_resolved);
                (resolved, depth)
            };

            self.chain_depth[vat] = depth;
            self.resolve_epoch[vat] = self.epoch;
            self.commit_resolved(vat, resolved, force_write);
            parent_resolved = resolved;
            parent_depth = Some(depth);
        }
    }

    #[inline]
    fn compose_from_parent(
        &mut self,
        vat: usize,
        local: &RowLocal,
        parent: &RowResolved,
    ) -> RowResolved {
        let mut clip_box = parent.clip_box;
        if let Some(view) = viewport(local) {
            let [x0, y0, x1, y1] = map_box(&parent.affine, &view);
            clip_box = [
                clip_box[0].max(x0),
                clip_box[1].max(y0),
                clip_box[2].min(x1),
                clip_box[3].min(y1),
            ];
            if !(clip_box[0] <= clip_box[2] && clip_box[1] <= clip_box[3]) {
                clip_box = [clip_box[0], clip_box[1], clip_box[0], clip_box[1]];
            }
        }
        let affine = if is_scroll(local) {
            match scroll_step(&parent.affine, local) {
                Some((stepped, moved)) => {
                    self.record_scroll_drawn(vat, moved);
                    stepped
                }
                None => {
                    self.record_scroll_drawn(vat, local.affine[2]);
                    compose(parent.affine, local.affine)
                }
            }
        } else {
            compose(parent.affine, local.affine)
        };
        RowResolved::new(
            affine,
            parent.opacity * local.opacity,
            RowLocal::NO_CLIP,
            clip_box,
        )
    }

    #[inline]
    fn record_scroll_drawn(&mut self, vat: usize, drawn: [f32; 2]) {
        let was = std::mem::replace(&mut self.scroll_drawn[vat], drawn);
        if was.map(f32::to_bits) != drawn.map(f32::to_bits) {
            self.drawn_changed = true;
            if self.noting && !self.rewritten_at[vat] {
                // A scroll whose offset an ancestor's new map rounds anew
                // moved its content inside its container though its local
                // row was kept: a hull over it no longer holds its old
                // picture. At most once per row between drawn frames:
                // within the reservation.
                self.rewritten_at[vat] = true;
                self.rewritten.push(vat as u32);
            }
        }
    }

    #[inline]
    fn commit_resolved(&mut self, vat: usize, row: RowResolved, force_write: bool) {
        if force_write || row != self.resolved[vat] {
            if self.noting && !self.noted[vat] {
                // At most once per row between drawn frames: within the
                // reservation.
                self.noted[vat] = true;
                self.before[vat] = self.resolved[vat];
                self.moved.push(vat as u32);
            }
            self.resolved[vat] = row;
            let word = vat >> 6;
            let mask = 1u64 << (vat & 63);
            debug_assert_eq!(self.changed_bits[word] & mask, 0);
            self.changed_bits[word] |= mask;
            self.changed_count += 1;
            self.changed_min_word = self.changed_min_word.min(word);
            self.changed_max_word = self.changed_max_word.max(word);
        }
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

    /// Whether row `index`'s resolved bytes changed since the last drawn
    /// frame (tracked while damage noting is enabled).
    pub(crate) fn was_moved(&self, index: u32) -> bool {
        self.noted.get(index as usize) == Some(&true)
    }

    /// Whether row `index`'s local row was written or removed, or its drawn
    /// scroll offset changed, since the last drawn frame.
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

    /// Write the rows the last [`Self::resolve`] changed in ascending
    /// contiguous runs; returns the bytes written.
    pub(crate) fn write(&mut self, sink: &mut dyn Sink) -> u64 {
        let count = self.changed_count;
        if count == 0 {
            return 0;
        }
        let mut run_start: Option<usize> = None;
        let min_w = self.changed_min_word;
        let max_w = self.changed_max_word;
        for w in min_w..=max_w {
            let mut bits = self.changed_bits[w];
            self.changed_bits[w] = 0;
            if bits == 0 {
                if let Some(start) = run_start.take() {
                    let end = w << 6;
                    sink.write(
                        start as u64 * ROW_SIZE,
                        bytemuck::cast_slice(&self.resolved[start..end]),
                    );
                }
                continue;
            }
            if bits == u64::MAX {
                if run_start.is_none() {
                    run_start = Some(w << 6);
                }
                continue;
            }
            let base = w << 6;
            if let Some(start) = run_start {
                let lead_ones = bits.trailing_ones() as usize;
                let end = base + lead_ones;
                sink.write(
                    start as u64 * ROW_SIZE,
                    bytemuck::cast_slice(&self.resolved[start..end]),
                );
                run_start = None;
                bits &= !((1u64 << lead_ones) - 1);
            }
            while bits != 0 {
                let lo = bits.trailing_zeros() as usize;
                let len = (bits >> lo).trailing_ones() as usize;
                let seg_start = base + lo;
                if lo + len == 64 {
                    run_start = Some(seg_start);
                    break;
                }
                let seg_end = seg_start + len;
                sink.write(
                    seg_start as u64 * ROW_SIZE,
                    bytemuck::cast_slice(&self.resolved[seg_start..seg_end]),
                );
                bits &= !((1u64 << (lo + len)) - 1);
            }
        }
        if let Some(start) = run_start {
            let end = ((max_w + 1) << 6).min(self.resolved.len());
            sink.write(
                start as u64 * ROW_SIZE,
                bytemuck::cast_slice(&self.resolved[start..end]),
            );
        }
        self.changed_count = 0;
        self.changed_min_word = usize::MAX;
        self.changed_max_word = 0;
        u64::from(count) * ROW_SIZE
    }
}

fn is_container(row: &RowLocal) -> bool {
    matches!(
        row.row_kind(),
        Some(RowKind::Affine | RowKind::Scroll | RowKind::Clip)
    )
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
        rows.resolve();
        assert!(rows.version > before);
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
        let stretch = [[1.1, 0.0], [0.0, 1.7], [0.0; 2]];
        let undo = [[1.0 / 1.1, 0.0], [0.0, 1.0 / 1.7], [0.0; 2]];
        let undone = compose([[2.0, 0.0], [0.0, 2.0], [0.5, 0.0]], compose(stretch, undo));
        assert_ne!(undone[0][0], undone[1][1], "not uniform to the bit");
        let tilt = 1.5e-5;
        let offset = [-3.3, 1000.6];
        for (root, rounds) in [
            (undone, true),
            ([[2.0, tilt], [-tilt, 2.0], [0.5, 0.0]], true),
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
            let back = compose(linear, drawn)[2];
            for axis in 0..2 {
                let miss = (back[axis] - whole[axis]).abs();
                assert!(miss < 1.0e-3, "{root:?}: {back:?} is not {whole:?}");
            }
        }
        let tiny = [[2.0e-39, 0.0], [0.0, 2.0e-39], [0.0; 2]];
        let rows = scrolled(tiny, [3.0e38, 0.0], [0.0; 4]);
        let scroll = rows.local(1).expect("written");
        assert_eq!(rows.drawn_affine(1, scroll), scroll.affine);
        assert_eq!(rows.resolved[1].affine, compose(tiny, scroll.affine));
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
        let whole = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(3.0, 0.0);
        delta.write_row(id(0), outer);
        delta.write_row(id(1), inner);
        delta.write_row(id(2), RowLocal::new(Some(at(1)), RowKind::Opacity));
        delta.write_row(id(3), whole);
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(rows.resolved[2].affine[2], [0.0, -10.0]);
        assert_eq!(rows.resolved[2].clip_box, [0.0, 10.0, 50.0, 30.0]);
        assert_eq!(rows.drawn_affine(0, &outer)[2], [0.0, -10.0]);
        assert_eq!(rows.drawn_affine(1, &inner)[2], [0.0, 0.0]);
        assert_eq!(rows.drawn_affine(3, &whole)[2], [3.0, 0.0]);
        assert_eq!(rows.resolved[3].affine[2], [3.0, -10.0]);
    }

    #[test]
    fn a_scroll_that_moves_no_whole_pixel_writes_no_row_and_skips_version_bump() {
        let mut rows = scrolled([[1.0, 0.0], [0.0, 1.0], [0.0; 2]], [0.0, -10.25], [0.0; 4]);
        rows.clear_geom_touched();
        let version_before = rows.version;
        let mut delta = FrameDelta::new();
        let scroll = RowLocal::new(Some(at(0)), RowKind::Scroll).with_translation(0.0, -10.4);
        delta.write_row(id(1), scroll);
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 0, "-10.25 and -10.4 both draw at -10");
        assert_eq!(
            rows.version, version_before,
            "unchanged sub-pixel scroll must not bump version"
        );
        assert!(
            rows.geom_touched().is_empty(),
            "unchanged sub-pixel scroll must not touch container geometry"
        );
        let mut delta = FrameDelta::new();
        delta.write_row(id(1), scroll.with_translation(0.0, -10.6));
        rows.apply(&delta);
        assert_eq!(
            rows.resolve(),
            2 * ROW_SIZE,
            "-10.6 draws at -11: the scroll and its row"
        );
        assert!(rows.version > version_before);
        // Pure Scroll translation hands only the dirty root to `Containers::update` (F-416 Step A).
        assert_eq!(rows.geom_touched(), &[1]);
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
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(1.0, 7.0));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(flagged(&rows), [true, false, false], "a pan");
        rows.drawn();
        assert_eq!(flagged(&rows), [false; 3], "cleared once drawn");
        let mut delta = FrameDelta::new();
        delta.write_row(id(0), container(0.999, 7.0));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(flagged(&rows), [true, true, false], "zoomed out");
        rows.drawn();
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

        let mut live = FrameDelta::new();
        live.write_row(
            prop(1, 2),
            RowLocal::new(None, RowKind::Affine).with_translation(30.0, 40.0),
        );
        rows.apply(&live);
        rows.resolve();
        assert_eq!(rows.stale_writes, 2);
        assert_eq!(rows.resolved[1].affine[2], [30.0, 40.0]);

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

        let mut next = FrameDelta::new();
        next.write_row(
            prop(1, 3),
            RowLocal::new(None, RowKind::Affine).with_translation(7.0, 8.0),
        );
        rows.apply(&next);
        rows.resolve();
        assert_eq!(rows.stale_writes, 3);
        assert_eq!(rows.resolved[1].affine[2], [7.0, 8.0]);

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

    /// A plot row: a clip row whose own affine scales and flips its
    /// content (data to the node's units) while its box stays in its
    /// parent's units, unmapped by that affine.
    #[test]
    fn a_clip_row_s_box_is_in_its_parent_s_units_and_its_own_map_scales_and_flips() {
        let mut rows = Rows::new(2);
        let mut delta = FrameDelta::new();
        let map = [[2.0, 0.0], [0.0, -1.0], [10.0, 70.0]];
        let mut plot = RowLocal::new(None, RowKind::Clip).with_affine(map);
        plot.params = [10.0, 20.0, 210.0, 120.0];
        delta.write_row(id(0), plot);
        delta.write_row(id(1), RowLocal::new(Some(at(0)), RowKind::Opacity));
        rows.apply(&delta);
        rows.resolve();
        assert_eq!(rows.resolved[0].clip_box, [10.0, 20.0, 210.0, 120.0]);
        assert_eq!(rows.resolved[0].affine, map);
        assert_eq!(rows.resolved[1].affine, map);
        assert_eq!(rows.resolved[1].clip_box, [10.0, 20.0, 210.0, 120.0]);
    }

    /// A plot row under a parent that scales and moves: its box is mapped
    /// by the parent's affine (`[10, 20, 210, 120]` × 2 + `[5, 7]`), and
    /// its affine is the parent's after its own map, by value; a child
    /// reads both.
    #[test]
    fn a_clip_row_with_a_map_under_a_parent_takes_the_parent_s_affine_then_its_own() {
        let mut rows = Rows::new(3);
        let mut delta = FrameDelta::new();
        let parent = [[2.0, 0.0], [0.0, 2.0], [5.0, 7.0]];
        let map = [[2.0, 0.0], [0.0, -1.0], [10.0, 70.0]];
        let mut plot = RowLocal::new(Some(at(0)), RowKind::Clip).with_affine(map);
        plot.params = [10.0, 20.0, 210.0, 120.0];
        delta.write_row(
            id(0),
            RowLocal::new(None, RowKind::Affine).with_affine(parent),
        );
        delta.write_row(id(1), plot);
        delta.write_row(id(2), RowLocal::new(Some(at(1)), RowKind::Opacity));
        rows.apply(&delta);
        rows.resolve();
        let boxed = [25.0, 47.0, 425.0, 247.0];
        // (x, y) -> map -> (2x + 10, 70 - y) -> parent -> (4x + 25, 147 - 2y).
        let composed = [[4.0, 0.0], [0.0, -2.0], [25.0, 147.0]];
        assert_eq!(rows.resolved[1].clip_box, boxed);
        assert_eq!(rows.resolved[1].affine, composed);
        assert_eq!(rows.resolved[2].clip_box, boxed);
        assert_eq!(rows.resolved[2].affine, composed);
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
        assert_eq!(rows.resolved[1].affine[2], [10.5, -20.6]);
        assert_eq!(rows.resolved[2].affine[2], [10.5, -20.6]);
    }

    /// Reference fresh top-down resolver over `locals`, independent of
    /// intrusive child lists or dirty tracking, for randomized oracle checks.
    fn fresh_resolve(locals: &[Option<RowLocal>]) -> (Vec<RowResolved>, Vec<[f32; 2]>) {
        let n = locals.len();
        let mut out = vec![RowResolved::IDENTITY; n];
        let mut drawn = vec![[0.0; 2]; n];
        for i in 0..n {
            let Some(local) = locals[i] else {
                continue;
            };
            // Walk ancestors detecting cycles and depth > MAX_DEPTH.
            let mut chain = Vec::new();
            let mut cur = i;
            let mut cyclic = false;
            loop {
                if chain.contains(&cur) {
                    cyclic = true;
                    break;
                }
                chain.push(cur);
                let Some(row) = locals[cur] else {
                    break;
                };
                let Some(p) = row.parent() else {
                    break;
                };
                let pat = p.get() as usize;
                if pat >= n || locals[pat].is_none() {
                    break;
                }
                cur = pat;
            }
            if cyclic || chain.len() - 1 > MAX_DEPTH as usize {
                out[i] = RowResolved::IDENTITY;
                if is_scroll(&local) {
                    drawn[i] = local.affine[2];
                }
                continue;
            }
            let mut resolved = RowResolved::IDENTITY;
            let mut d = local.affine[2];
            for &node in chain.iter().rev() {
                let r = locals[node].expect("in chain");
                let mut clip_box = resolved.clip_box;
                if let Some(view) = viewport(&r) {
                    let [x0, y0, x1, y1] = map_box(&resolved.affine, &view);
                    clip_box = [
                        clip_box[0].max(x0),
                        clip_box[1].max(y0),
                        clip_box[2].min(x1),
                        clip_box[3].min(y1),
                    ];
                    if !(clip_box[0] <= clip_box[2] && clip_box[1] <= clip_box[3]) {
                        clip_box = [clip_box[0], clip_box[1], clip_box[0], clip_box[1]];
                    }
                }
                let affine = if is_scroll(&r) {
                    match scroll_step(&resolved.affine, &r) {
                        Some((stepped, moved)) => {
                            if node == i {
                                d = moved;
                            }
                            stepped
                        }
                        None => {
                            if node == i {
                                d = r.affine[2];
                            }
                            compose(resolved.affine, r.affine)
                        }
                    }
                } else {
                    compose(resolved.affine, r.affine)
                };
                resolved = RowResolved::new(
                    affine,
                    resolved.opacity * r.opacity,
                    RowLocal::NO_CLIP,
                    clip_box,
                );
            }
            out[i] = resolved;
            if is_scroll(&local) {
                drawn[i] = d;
            }
        }
        (out, drawn)
    }

    struct TestRng(u64);

    impl TestRng {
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

    /// 10,000 random tree operations (mount, write, remove, generation reuse,
    /// reparent, scroll, sub-pixel scroll, zoom, turn, cycles, depth > 64,
    /// and FULL resets) asserting bit-for-bit equality against a fresh
    /// top-down resolve on every step.
    #[test]
    #[allow(clippy::too_many_lines, reason = "10k-op randomized oracle test")]
    fn resolved_rows_equal_fresh_resolve() {
        const N: usize = 80;
        let mut rng = TestRng(0x5EED_CAFE_1234_5678);
        let mut rows = Rows::new(N as u32);
        rows.set_noting(true);
        let mut gen_counter = vec![1u32; N];
        let mut live_gen: Vec<Option<u32>> = vec![None; N];

        // First test an explicit chain of depth 70 (> MAX_DEPTH = 64) + cycle.
        {
            let mut delta = FrameDelta::new();
            for i in 0..72u32 {
                let parent = (i > 0).then(|| at(i - 1));
                let local = RowLocal::new(parent, RowKind::Affine).with_translation(1.0, 2.0);
                delta.write_row(prop(i, 1), local);
                live_gen[i as usize] = Some(1);
                gen_counter[i as usize] = 2;
            }
            rows.apply(&delta);
            rows.resolve();
            let (want, _) = fresh_resolve(&rows.local);
            assert_eq!(rows.resolved, want, "depth > 64 initial chain");
            assert!(rows.depth_exceeded > 0, "depth > 64 must be counted");
            assert_eq!(rows.resolved[64].affine[2], [65.0, 130.0]);
            assert_eq!(rows.resolved[65], RowResolved::IDENTITY);

            // Break the deep chain at node 60: 60..72 become valid again!
            let mut break_delta = FrameDelta::new();
            break_delta.write_row(
                prop(60, 1),
                RowLocal::new(None, RowKind::Affine).with_translation(5.0, 6.0),
            );
            rows.apply(&break_delta);
            rows.resolve();
            let (want, _) = fresh_resolve(&rows.local);
            assert_eq!(rows.resolved, want, "after breaking depth > 64 chain");
            assert_eq!(rows.resolved[65].affine[2], [10.0, 16.0]);

            // Create a 3-cycle 10 -> 11 -> 12 -> 10 with child 13 -> 12.
            let mut cyc = FrameDelta::new();
            cyc.write_row(
                prop(10, 1),
                RowLocal::new(Some(at(12)), RowKind::Affine).with_translation(3.0, 3.0),
            );
            rows.apply(&cyc);
            rows.resolve();
            let (want, _) = fresh_resolve(&rows.local);
            assert_eq!(rows.resolved, want, "3-cycle + descendants");
            assert_eq!(rows.resolved[10], RowResolved::IDENTITY);
            assert_eq!(rows.resolved[11], RowResolved::IDENTITY);
            assert_eq!(rows.resolved[12], RowResolved::IDENTITY);
            assert_eq!(rows.resolved[13], RowResolved::IDENTITY);
        }

        // Now run 10,000 random ops!
        let mut delta = FrameDelta::new();
        for step in 0..10_000u32 {
            delta.reset();
            let op = rng.below(100);
            if op == 0 {
                // FULL reset
                rows.reset();
                live_gen.fill(None);
                gen_counter.fill(1);
                rows.resolve();
            } else {
                let batch = 1 + rng.below(3);
                for _ in 0..batch {
                    let idx = rng.below(N as u32);
                    let u = idx as usize;
                    match rng.below(10) {
                        0 => {
                            // Remove row (live or stale).
                            if let Some(g) = live_gen[u].take() {
                                delta.remove_row(prop(idx, g));
                            } else if gen_counter[u] > 1 {
                                delta.remove_row(prop(idx, gen_counter[u] - 1));
                            }
                        }
                        1 => {
                            // Sub-pixel scroll tweak on existing Scroll row if live.
                            if let (Some(g), Some(mut cur)) = (live_gen[u], rows.local[u])
                                && is_scroll(&cur)
                            {
                                let frac = if rng.below(2) == 0 { -10.1 } else { -10.2 };
                                cur.affine[2] = [0.0, frac];
                                delta.write_row(prop(idx, g), cur);
                            }
                        }
                        2 => {
                            // Stale generation write (must be ignored).
                            if gen_counter[u] > 2 {
                                let stale_g = rng.below(gen_counter[u] - 1);
                                delta.write_row(
                                    prop(idx, stale_g),
                                    RowLocal::new(None, RowKind::Affine)
                                        .with_translation(999.0, 999.0),
                                );
                            }
                        }
                        3 => {
                            // Generation bump occupant replacement.
                            let g = gen_counter[u];
                            gen_counter[u] += 1;
                            live_gen[u] = Some(g);
                            let local = random_row(&mut rng, N as u32);
                            delta.write_row(prop(idx, g), local);
                        }
                        _ => {
                            // Mount or update live row (reparent, zoom, turn, scroll, clip, cycle).
                            let g = match live_gen[u] {
                                Some(g) => g,
                                None => {
                                    let g = gen_counter[u];
                                    gen_counter[u] += 1;
                                    live_gen[u] = Some(g);
                                    g
                                }
                            };
                            let local = random_row(&mut rng, N as u32);
                            delta.write_row(prop(idx, g), local);
                        }
                    }
                }
                rows.apply(&delta);
                if rows.is_pending() {
                    rows.resolve();
                }
            }
            if step % 7 == 0 {
                rows.drawn();
            }
            if step % 3 == 0 {
                rows.clear_geom_touched();
            }

            let (want_resolved, want_drawn) = fresh_resolve(&rows.local);
            for i in 0..N {
                assert_eq!(
                    bytemuck::bytes_of(&rows.resolved[i]),
                    bytemuck::bytes_of(&want_resolved[i]),
                    "step {step}, row {i}: resolved mismatch\n  got:  {:?}\n  want: {:?}",
                    rows.resolved[i],
                    want_resolved[i]
                );
                if let Some(local) = rows.local[i]
                    && is_scroll(&local)
                {
                    assert_eq!(
                        rows.drawn_affine(i as u32, &local)
                            .map(|c| c.map(f32::to_bits)),
                        [local.affine[0], local.affine[1], want_drawn[i]]
                            .map(|c| c.map(f32::to_bits)),
                        "step {step}, row {i}: scroll_drawn mismatch"
                    );
                }
            }
        }
    }

    fn random_row(rng: &mut TestRng, n: u32) -> RowLocal {
        let parent = if rng.below(5) == 0 {
            None
        } else {
            Some(at(rng.below(n)))
        };
        let kind = match rng.below(5) {
            0 => RowKind::Affine,
            1 => RowKind::Scroll,
            2 => RowKind::Opacity,
            3 => RowKind::Clip,
            _ => RowKind::Params,
        };
        let mut row = RowLocal::new(parent, kind);
        match rng.below(5) {
            0 => {
                // Uniform scale + translation (triggers scroll rounding).
                let s = [1.0, 1.5, 2.0][rng.below(3) as usize];
                let tx = (rng.below(40) as f32 - 20.0) * 0.25;
                let ty = (rng.below(40) as f32 - 20.0) * 0.25;
                row = row.with_affine([[s, 0.0], [0.0, s], [tx, ty]]);
            }
            1 => {
                // Rotation.
                let deg = (rng.below(12) as f32) * 30.0;
                let (sin, cos) = deg.to_radians().sin_cos();
                row = row.with_affine([[cos, sin], [-sin, cos], [2.5, -1.5]]);
            }
            2 => {
                // Non-uniform scale.
                row = row.with_affine([[1.5, 0.0], [0.0, 2.0], [1.25, -3.75]]);
            }
            _ => {
                // Pure translation (including sub-pixel offsets).
                let tx = (rng.below(20) as f32 - 10.0) * 0.1;
                let ty = (rng.below(20) as f32 - 10.0) * 0.1;
                row = row.with_translation(tx, ty);
            }
        }
        row.opacity = [1.0, 0.75, 0.5][rng.below(3) as usize];
        if matches!(kind, RowKind::Scroll | RowKind::Clip) && rng.below(3) != 0 {
            let x0 = rng.below(40) as f32;
            let y0 = rng.below(40) as f32;
            let x1 = x0 + 10.0 + rng.below(60) as f32;
            let y1 = y0 + 10.0 + rng.below(60) as f32;
            row.params = [x0, y0, x1, y1];
        }
        row
    }

    /// Measure `Rows::resolve` p50 latency per dirty row on a 4,093-row depth-5
    /// tree panning a 31-row pane (bar: <= 0.1 us = 100 ns per dirty row p50
    /// in release builds).
    #[test]
    fn dirty_resolve_p50_under_100ns_per_dirty_row() {
        let mut rows = Rows::new(4096);
        let mut full = FrameDelta::new();
        full.write_row(
            prop(0, 1),
            RowLocal::new(None, RowKind::Affine).with_affine([[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]]),
        );
        for pane in 0..132u32 {
            let base = 1 + pane * 31;
            full.write_row(
                prop(base, 1),
                RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(4.0, 4.0),
            );
            let mut scroll =
                RowLocal::new(Some(at(base)), RowKind::Scroll).with_translation(0.0, -10.1);
            scroll.params = [0.0, 0.0, 120.0, 82.0];
            full.write_row(prop(base + 1, 1), scroll);
            full.write_row(
                prop(base + 2, 1),
                RowLocal::new(Some(at(base + 1)), RowKind::Affine).with_translation(2.0, 2.0),
            );
            for g in 0..4u32 {
                let mut op = RowLocal::new(Some(at(base + 2)), RowKind::Opacity);
                op.opacity = 0.95;
                full.write_row(prop(base + 3 + g, 1), op);
                for item in 0..6u32 {
                    let leaf_idx = base + 7 + g * 6 + item;
                    full.write_row(
                        prop(leaf_idx, 1),
                        RowLocal::new(Some(at(base + 3 + g)), RowKind::Affine)
                            .with_translation(item as f32 * 10.0, g as f32 * 10.0),
                    );
                }
            }
        }
        rows.apply(&full);
        rows.resolve();
        rows.clear_geom_touched();

        let mut delta = FrameDelta::new();
        let mut samples = Vec::with_capacity(500);
        for i in 0..600u32 {
            delta.reset();
            let x = if i % 2 == 0 { 5.0 } else { 4.0 };
            delta.write_row(
                prop(1, 1),
                RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(x, 4.0),
            );
            rows.apply(&delta);
            let t0 = std::time::Instant::now();
            let bytes = rows.resolve();
            let dt_ns = t0.elapsed().as_nanos() as f64;
            assert_eq!(bytes, 31 * ROW_SIZE);
            rows.clear_geom_touched();
            if i >= 100 {
                samples.push(dt_ns / 31.0);
            }
        }
        samples.sort_by(f64::total_cmp);
        let p50 = samples[samples.len() / 2];
        let p99 = samples[(samples.len() * 99) / 100];
        println!("dirty_resolve_p50_ns_per_row={p50:.2} p99={p99:.2} (31 dirty rows / 4093 total)");
        #[cfg(not(debug_assertions))]
        assert!(
            p50 <= 100.0,
            "resolve latency {p50:.2} ns/dirty row exceeded 100 ns (0.1 us) p50 bar"
        );
    }

    #[test]
    fn pure_container_translation_skips_descendant_geom_and_mixed_child_change_keeps_it() {
        let mut rows = Rows::new(16);
        let mut full = FrameDelta::new();
        full.write_row(
            prop(0, 1),
            RowLocal::new(None, RowKind::Affine).with_affine([[2.0, 0.0], [0.0, 2.0], [0.0, 0.0]]),
        );
        // Nested container hierarchy: Affine(1) -> Clip(2) -> Scroll(3) -> Opacity(4) -> Affine(5).
        full.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(4.0, 5.0),
        );
        let mut clip = RowLocal::new(Some(at(1)), RowKind::Clip).with_translation(1.0, 2.0);
        clip.params = [0.0, 0.0, 100.0, 80.0];
        full.write_row(prop(2, 1), clip);
        let mut scroll = RowLocal::new(Some(at(2)), RowKind::Scroll).with_translation(0.0, -10.0);
        scroll.params = [0.0, 0.0, 90.0, 70.0];
        full.write_row(prop(3, 1), scroll);
        full.write_row(prop(4, 1), RowLocal::new(Some(at(3)), RowKind::Opacity));
        full.write_row(
            prop(5, 1),
            RowLocal::new(Some(at(4)), RowKind::Affine).with_translation(3.0, 4.0),
        );
        rows.apply(&full);
        rows.resolve();
        rows.clear_geom_touched();

        // Pure Affine translation: hands only root 1 to geom_touched, even though all 5 rows resolve.
        let mut delta = FrameDelta::new();
        delta.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(9.0, 5.0),
        );
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 5 * ROW_SIZE);
        assert_eq!(rows.geom_touched(), &[1]);
        rows.clear_geom_touched();

        // Pure Clip translation: hands only root 2.
        delta.reset();
        delta.write_row(prop(2, 1), clip.with_translation(6.0, 2.0));
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 4 * ROW_SIZE);
        assert_eq!(rows.geom_touched(), &[2]);
        rows.clear_geom_touched();

        // Pure Scroll translation crossing whole device pixel: hands only root 3.
        delta.reset();
        delta.write_row(prop(3, 1), scroll.with_translation(0.0, -15.0));
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 3 * ROW_SIZE);
        assert_eq!(rows.geom_touched(), &[3]);
        rows.clear_geom_touched();

        // Mixed container translation + descendant Opacity local change in the same frame:
        // must include the descendant and its children in geom_touched.
        delta.reset();
        delta.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_translation(12.0, 5.0),
        );
        delta.write_row(
            prop(4, 1),
            RowLocal::new(Some(at(3)), RowKind::Opacity).with_translation(2.0, 0.0),
        );
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 5 * ROW_SIZE);
        let mut touched = rows.geom_touched().to_vec();
        touched.sort_unstable();
        assert_eq!(touched, vec![1, 2, 3, 4, 5]);
        rows.clear_geom_touched();

        // Container non-translation (scale) change must include the whole subtree.
        delta.reset();
        delta.write_row(
            prop(1, 1),
            RowLocal::new(Some(at(0)), RowKind::Affine).with_affine([
                [1.5, 0.0],
                [0.0, 1.5],
                [12.0, 5.0],
            ]),
        );
        rows.apply(&delta);
        assert_eq!(rows.resolve(), 5 * ROW_SIZE);
        let mut touched = rows.geom_touched().to_vec();
        touched.sort_unstable();
        assert_eq!(touched, vec![1, 2, 3, 4, 5]);
    }

    #[test]
    fn write_emits_ascending_contiguous_runs_across_word_boundaries_and_out_of_dfs_order() {
        struct RecordingSink {
            spans: Vec<(u64, Vec<u8>)>,
        }
        impl Sink for RecordingSink {
            fn write(&mut self, offset: u64, bytes: &[u8]) {
                self.spans.push((offset, bytes.to_vec()));
            }
        }

        // Build a tree with recycled / out-of-DFS-order child indices spanning
        // 64-bit word boundaries (63->64 and 127->128).
        let mut rows = Rows::new(260);
        let mut setup = FrameDelta::new();
        setup.write_row(prop(70, 1), RowLocal::new(None, RowKind::Affine));
        // Link children in scrambled order so DFS visits them out of index order.
        let children = [64u32, 128, 1, 63, 129, 65, 0, 127, 62];
        for &c in &children {
            setup.write_row(
                prop(c, 1),
                RowLocal::new(Some(at(70)), RowKind::Affine).with_translation(c as f32, 0.0),
            );
        }
        rows.apply(&setup);
        let initial_bytes = rows.resolve();
        assert_eq!(initial_bytes, 260 * ROW_SIZE);
        let mut init_sink = RecordingSink { spans: Vec::new() };
        assert_eq!(rows.write(&mut init_sink), 260 * ROW_SIZE);
        // Full table 0..260 spans 4 full 64-bit words + partial 5th word -> 1 single write!
        assert_eq!(init_sink.spans.len(), 1);
        assert_eq!(init_sink.spans[0].0, 0);
        assert_eq!(init_sink.spans[0].1.len(), 260 * ROW_SIZE as usize);
        assert_eq!(
            init_sink.spans[0].1.as_slice(),
            bytemuck::cast_slice(&rows.resolved[..260])
        );

        // Pan parent row 70: 10 rows change in scrambled DFS order, which must
        // coalesce into exactly 4 strictly ascending contiguous runs:
        // [0..2), [62..66), [70..71), [127..130).
        let mut pan = FrameDelta::new();
        pan.write_row(
            prop(70, 1),
            RowLocal::new(None, RowKind::Affine).with_translation(11.0, 22.0),
        );
        rows.apply(&pan);
        assert_eq!(rows.resolve(), 10 * ROW_SIZE);
        let mut sink = RecordingSink { spans: Vec::new() };
        assert_eq!(rows.write(&mut sink), 10 * ROW_SIZE);
        let ranges: Vec<(u64, usize)> = sink
            .spans
            .iter()
            .map(|(off, b)| (*off / ROW_SIZE, b.len() / ROW_SIZE as usize))
            .collect();
        assert_eq!(ranges, vec![(0, 2), (62, 4), (70, 1), (127, 3)]);
        for (off, bytes) in &sink.spans {
            let start = (*off / ROW_SIZE) as usize;
            let len = bytes.len() / ROW_SIZE as usize;
            assert_eq!(
                bytes.as_slice(),
                bytemuck::cast_slice(&rows.resolved[start..start + len])
            );
        }
        // Second write with no resolve emits nothing.
        let mut empty = RecordingSink { spans: Vec::new() };
        assert_eq!(rows.write(&mut empty), 0);
        assert!(empty.spans.is_empty());

        // Single contiguous multi-word run (rows 1..=135) with scrambled DFS order
        // coalesces into 1 single sink.write spanning words 0, 1, and 2.
        let mut rows2 = Rows::new(200);
        let mut setup2 = FrameDelta::new();
        setup2.write_row(prop(1, 1), RowLocal::new(None, RowKind::Affine));
        for step in 0..134u32 {
            // Permute 2..=135 via coprime stride so DFS order is heavily scrambled.
            let idx = 2 + ((step * 37) % 134);
            setup2.write_row(prop(idx, 1), RowLocal::new(Some(at(1)), RowKind::Affine));
        }
        rows2.apply(&setup2);
        rows2.resolve();
        let mut drain = RecordingSink { spans: Vec::new() };
        rows2.write(&mut drain);

        let mut pan2 = FrameDelta::new();
        pan2.write_row(
            prop(1, 1),
            RowLocal::new(None, RowKind::Affine).with_translation(3.0, 4.0),
        );
        rows2.apply(&pan2);
        assert_eq!(rows2.resolve(), 135 * ROW_SIZE);
        let mut sink2 = RecordingSink { spans: Vec::new() };
        assert_eq!(rows2.write(&mut sink2), 135 * ROW_SIZE);
        assert_eq!(
            sink2.spans.len(),
            1,
            "135 scrambled contiguous rows across 3 words must coalesce into 1 write"
        );
        assert_eq!(sink2.spans[0].0, ROW_SIZE);
        assert_eq!(sink2.spans[0].1.len(), 135 * ROW_SIZE as usize);
        assert_eq!(
            sink2.spans[0].1.as_slice(),
            bytemuck::cast_slice(&rows2.resolved[1..=135])
        );
    }
}
