//! The window's text engine: built from [`Config::text`] and prewarmed in
//! [`Phases::new`], on the thread that makes the window, before any frame.
//!
//! Every window registers the app's declared styles first and in order
//! ([`TextEngine::prepared`]), so a [`StyleId`](kui_text::StyleId) that
//! [`DeclaredStyles::declare`] returned names one style in every window.
//! The engine belongs to the thread that makes the window, which may use
//! it (the app's setup, the glyph prewarm), until
//! [`Phases::release_text`] hands it on as the window moves to the thread
//! that runs its frames. That thread owns it from its first use, and a
//! debug build stops at a use from any other.
//!
//! **Measure's text** ([`MeasureCx::text`](super::MeasureCx::text)) is
//! the engine's shape at the node's max width in whole device pixels, its
//! baselines the rows its glyphs are drawn on. Empty text takes the
//! style's line box (its height and baseline), and a shape whose shown
//! lines draw no glyph keeps its size and takes the line box's baseline,
//! instead of the half line height cosmic gives an empty line. A known
//! limit: text whose first shown line is blank and whose later lines draw
//! (`"\nfoo"`) keeps that half line as its first baseline, so it sits
//! higher than a label of the same style that starts with text.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use kui_text::{
    DeclaredStyles, FontLibrary, GlyphKey, GlyphPlace, GlyphRasterizer, NUMERIC_CODES, NumericFace,
    NumericStatus, PrewarmReport, RasterImage, ShapeHandle, ShapedText, StyleId, TextDecoration,
    TextEngine, TextOverflow, TextShaping, TextStyle,
};

use super::{Config, Lease, MeasureCx, PaintCx, Phases};
use crate::cells::Changes;
use crate::layout::Size;
use crate::node::NodeId;
use crate::numeric::MAX_NUM_BYTES;
use crate::paint::SlotStats;
use crate::paint::slots::LocalSlots;

/// The text a window shapes ([`Config::text`]): the fonts, and the styles
/// the app declares.
#[derive(Debug, Clone)]
pub struct TextConfig {
    /// The fonts each window's engine is built from.
    pub fonts: Arc<FontLibrary>,
    /// The styles each window registers before any other, in order.
    pub styles: Arc<DeclaredStyles>,
}

impl TextConfig {
    /// Text in `fonts`, with `styles` declared.
    #[must_use]
    pub fn new(fonts: Arc<FontLibrary>, styles: DeclaredStyles) -> Self {
        Self {
            fonts,
            styles: Arc::new(styles),
        }
    }
}

/// Cached measured raster ink envelope for one numeric `(StyleId, scale)` pair.
#[derive(Clone, Copy)]
pub(super) struct NumericInkEntry {
    style: StyleId,
    scale_bits: u32,
    envelope: Option<[i32; 4]>,
}

/// Cap on cached `(StyleId, scale)` numeric ink envelopes per window so
/// repeated scale transitions never grow unboundedly.
const MAX_NUMERIC_INK_ENTRIES: usize = 64;

/// Scale threshold below which numeric glyphs snap to whole-pixel pitch
/// (matching F-305's hinting cutoff: hinted 1x/1.25x up to 24 device px).
const SNAP_PITCH_BELOW_SCALE: f32 = 1.5;

/// Device-pixel font-size ceiling for 1x integer digit pitch (matching F-305).
const SNAP_PITCH_MAX_PX: f32 = 24.0;

/// Inline retained [`ShapeHandle`] slots stored per node.
///
/// Covers single-text labels (slot `0`) and dual-text nodes such as title +
/// subtitle or label + value (slots `0` and `1`) keyed by per-node call
/// ordinal (reset at the start of each Measure and Paint run). Calls past
/// `INLINE_NODE_SHAPES` bypass directly to [`TextEngine::shape`] without
/// thrashing the inline slots.
pub(super) const INLINE_NODE_SHAPES: usize = 2;

/// Consecutive handle misses on an inline text slot before bypassing directly
/// to [`TextEngine::shape`].
///
/// Triggered only by slots whose input changes on every call without an
/// intervening handle hit (such as measure-only ticking labels in
/// `core/layout_text_1k`, or nodes whose Measure and Paint request incompatible
/// widths). A ticking painter that measures and paints the same string resets
/// its counter inline on Paint's hit (`0 -> 1 -> 0`) and stays on the retained
/// handle path with zero cold calls. Once bypassed, committing calls wrap the
/// `u8` counter naturally back to `0` every `256` calls (`252` bypassed calls)
/// so a node that stops ticking automatically re-seeds its [`ShapeHandle`].
pub(super) const VOLATILE_SHAPE_THRESHOLD: u8 = 4;

/// Per-node retained [`ShapeHandle`] hints for up to [`INLINE_NODE_SHAPES`]
/// text calls per node (`20` bytes: two 8-byte niche-packed
/// `Option<ShapeHandle>` slots + two 1-byte per-slot miss/bypass counters,
/// 4-byte aligned).
#[derive(Clone, Copy, Default)]
pub(crate) struct NodeShape {
    pub(crate) handles: [Option<ShapeHandle>; INLINE_NODE_SHAPES],
    pub(crate) misses: [u8; INLINE_NODE_SHAPES],
}

const _: () = assert!(
    size_of::<NodeShape>() == 20,
    "NodeShape holds two Option<ShapeHandle> slots plus two u8 miss counters (20 bytes)"
);

/// How [`shape_for_node`] updates a node's retained [`ShapeHandle`] slot.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum HandlePolicy {
    /// Normal committing Measure or Paint: store whenever the handle changed.
    Commit,
    /// Dry Measure query: seed an empty slot only, never overwriting a
    /// committed handle.
    DrySeed,
    /// Read-only Paint recheck (`recheck_paint`): never write to `node_shapes`.
    ReadOnly,
}

/// Whether `style` is eligible for TL4's zero-shape [`NumericFace`] path:
/// single-line `TextShaping::Numeric` with zero letter spacing.
#[inline]
pub(super) fn is_numeric_eligible(style: &TextStyle) -> bool {
    style.shape.shaping == TextShaping::Numeric
        && style.shape.max_lines == 1
        && style.shape.letter_spacing == 0.0
}

/// A node's pinned shapes ([`MeasureCx::pin_set`]).
struct NodePins {
    node: NodeId,
    /// Its held set's signature (the caller's, mixed with the scale and
    /// the numeric generations): `None` unless every pin of the set held
    /// and it was finished, so the next Measure pins again.
    sig: Option<u64>,
    /// The held set's shapes, each once: one count of each one's pin in
    /// the engine.
    held: Vec<ShapeHandle>,
}

/// A window's text engine, its per-window glyph slot cache, reusable format
/// scratch, per-node retained [`ShapeHandle`] table, compact pre-landing
/// numeric waiter bitset, cached numeric ink envelopes, and what preparing the
/// engine cost.
pub(crate) struct WindowText {
    /// The engine's number, no other window's: its [`StyleId`]s name its
    /// own styles ([`super::MeasureCx::styles_id`]).
    pub(crate) id: u64,
    pub(crate) engine: TextEngine,
    pub(crate) slots: LocalSlots,
    pub(crate) scratch: String,
    /// Per-node retained [`ShapeHandle`] hints indexed by `NodeId::index()`,
    /// pre-sized to `config.nodes` so steady frames allocate zero bytes.
    pub(crate) node_shapes: Vec<NodeShape>,
    /// Compact bitset indexed by `NodeId::index()` of nodes that measured or
    /// painted in a declared `Pending` numeric style before its [`NumericFace`]
    /// landed. Starts empty (`0` bytes when no node ever waits); cleared on
    /// unmount and drained in O(words) once a table lands at frame start.
    numeric_waiters: Vec<u64>,
    /// Number of set bits currently in [`Self::numeric_waiters`].
    numeric_waiter_count: u32,
    /// Last observed [`TextEngine::numeric_landed_count`] processed by
    /// [`Self::begin_frame`].
    seen_landed_count: u64,
    /// Last observed [`TextEngine::numeric_declared_gen`] processed by
    /// [`Self::begin_frame`].
    seen_declared_gen: u64,
    /// Paint's pre-filter bitmask for style indices `< 64`: bit `i` is `0`
    /// iff `i` is a known non-numeric, undecorated style (`1` for
    /// numeric-eligible, decorated, newly registered prior to refresh, or
    /// unknown ids), rejecting ordinary styles in ~2 insns: Paint draws a
    /// numeric style's figures and a decorated style's lines past it.
    numeric_mask: u64,
    /// Per-style bitmask for indices `>= 64` (empty when `styles_len <= 64`).
    high_numeric_mask: Vec<u64>,
    /// [`Self::numeric_mask`] without the decorated styles: what Measure
    /// tests, and what Paint tests once the first passed, so a decorated
    /// style that is not numeric tries no numeric table (F-738).
    numeric_only_mask: u64,
    /// Its bits for indices `>= 64`, word for word with `high_numeric_mask`.
    high_numeric_only_mask: Vec<u64>,
    /// Number of engine styles currently baked into the masks; refreshed at
    /// frame start whenever `styles_len` grows.
    mask_styles: usize,
    pub(super) fonts: Arc<FontLibrary>,
    pub(super) numeric_ink: Vec<NumericInkEntry>,
    prewarm: PrewarmReport,
    /// The nodes that pinned shapes in their Measure
    /// ([`MeasureCx::pin_set`]), one entry each. Empty until the first pin
    /// set.
    pin_sets: Vec<NodePins>,
    /// The open set's shapes, pinned as measured (a shape measured twice
    /// is pinned twice until the close keeps one). One set is open at a
    /// time: a [`PinSet`](super::PinSet) borrows its node's Measure.
    /// Reused.
    pin_open: Vec<ShapeHandle>,
    /// The open set's node released its held set early, at the set's
    /// first refused pin ([`Self::pin_for`]).
    pin_released: bool,
    /// Bitset indexed by `NodeId::index()` of the nodes with an entry in
    /// [`Self::pin_sets`]: a lookup or an unmount looks at the list only
    /// for a node whose bit is set. Empty until the first.
    pin_nodes: Vec<u64>,
    /// The gone nodes whose pins an unmount releases (reused).
    pin_gone: Vec<NodeId>,
}

/// The next window engine's number ([`WindowText::id`]); 0 is none.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

impl WindowText {
    /// The engine `config` describes, prepared on the calling thread, with
    /// per-node handle slots pre-sized for `nodes` nodes and the numeric proof
    /// worker wired to wake the window through `changes`.
    pub(super) fn new(config: &TextConfig, nodes: usize, changes: &Changes) -> Self {
        let (mut engine, prewarm) = TextEngine::prepared(&config.fonts, &config.styles);
        engine.set_numeric_waker(changes.wake_handle());
        let seen_landed_count = engine.numeric_landed_count();
        let seen_declared_gen = engine.numeric_declared_gen();
        let mut wt = Self {
            id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
            engine,
            slots: LocalSlots::new(),
            scratch: String::with_capacity(256),
            node_shapes: vec![NodeShape::default(); nodes],
            numeric_waiters: Vec::new(),
            numeric_waiter_count: 0,
            seen_landed_count,
            seen_declared_gen,
            numeric_mask: u64::MAX,
            high_numeric_mask: Vec::new(),
            numeric_only_mask: u64::MAX,
            high_numeric_only_mask: Vec::new(),
            mask_styles: 0,
            fonts: Arc::clone(&config.fonts),
            numeric_ink: Vec::new(),
            prewarm,
            pin_sets: Vec::new(),
            pin_open: Vec::new(),
            pin_released: false,
            pin_nodes: Vec::new(),
            pin_gone: Vec::new(),
        };
        wt.refresh_numeric_mask();
        wt
    }

    /// Measure's pre-filter: `false` for any known style that is not
    /// numeric-eligible, without touching `TextEngine::styles`; `true` for
    /// numeric-eligible, freshly registered (pre-refresh) or unknown
    /// `StyleId`s.
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(super) fn maybe_numeric(&self, id: StyleId) -> bool {
        let idx = id.index();
        if idx < 64 {
            (self.numeric_only_mask & (1_u64 << idx)) != 0
        } else {
            self.mask_high(&self.high_numeric_only_mask, idx)
        }
    }

    /// Paint's fast pre-filter: `None` for any known non-numeric,
    /// undecorated style (the plain path, one mask test), without touching
    /// `TextEngine::styles`; else the text is drawn apart from the plain
    /// path (numeric-eligible, decorated, freshly registered pre-refresh, or
    /// unknown), and `Some(numeric)` carries [`Self::maybe_numeric`]'s bit.
    /// A style id `>= 64` reads both bits in one cold call (F-738).
    #[allow(clippy::inline_always)]
    #[inline(always)]
    pub(super) fn apart(&self, id: StyleId) -> Option<bool> {
        let idx = id.index();
        if idx < 64 {
            let bit = 1_u64 << idx;
            if (self.numeric_mask & bit) == 0 {
                None
            } else {
                Some((self.numeric_only_mask & bit) != 0)
            }
        } else {
            self.apart_high(idx)
        }
    }

    /// [`Self::apart`] for a style id `>= 64`: one bounds check and one
    /// word index for both masks.
    #[cold]
    #[inline(never)]
    fn apart_high(&self, idx: usize) -> Option<bool> {
        if idx >= self.mask_styles {
            return Some(true);
        }
        let hi = idx - 64;
        let (word, bit) = (hi >> 6, 1_u64 << (hi & 63));
        let on = |high: &[u64]| high.get(word).is_none_or(|&w| (w & bit) != 0);
        on(&self.high_numeric_mask).then(|| on(&self.high_numeric_only_mask))
    }

    #[cold]
    #[inline(never)]
    fn mask_high(&self, high: &[u64], idx: usize) -> bool {
        if idx >= self.mask_styles {
            return true;
        }
        let hi = idx - 64;
        let word = hi >> 6;
        high.get(word)
            .is_none_or(|&w| (w & (1_u64 << (hi & 63))) != 0)
    }

    /// Update `numeric_mask` and `high_numeric_mask` for styles registered
    /// since the last refresh (including runtime `TextEngine::style` calls).
    #[cold]
    #[inline(never)]
    fn refresh_numeric_mask(&mut self) {
        fn set(low: &mut u64, high: &mut [u64], i: usize, on: bool) {
            let (word, bit) = if i < 64 {
                (low, 1_u64 << i)
            } else {
                let hi = i - 64;
                (&mut high[hi >> 6], 1_u64 << (hi & 63))
            };
            if on {
                *word |= bit;
            } else {
                *word &= !bit;
            }
        }
        let total = self.engine.styles_len();
        if total > 64 {
            let words = (total - 64).div_ceil(64);
            if self.high_numeric_mask.len() < words {
                self.high_numeric_mask.resize(words, u64::MAX);
                self.high_numeric_only_mask.resize(words, u64::MAX);
            }
        }
        for i in self.mask_styles..total {
            let style = self.engine.style_at(i);
            let numeric = style.is_none_or(is_numeric_eligible);
            let decorated = style.is_some_and(|style| style.decoration != TextDecoration::NONE);
            set(
                &mut self.numeric_mask,
                &mut self.high_numeric_mask,
                i,
                numeric || decorated,
            );
            set(
                &mut self.numeric_only_mask,
                &mut self.high_numeric_only_mask,
                i,
                numeric,
            );
        }
        self.mask_styles = total;
    }

    /// Cached [`ShapeHandle`] hints stored for `node`'s inline slots.
    #[inline]
    pub(super) fn node_shapes_of(&self, node: NodeId) -> [Option<ShapeHandle>; INLINE_NODE_SHAPES] {
        self.node_shapes
            .get(node.index() as usize)
            .map_or([None; INLINE_NODE_SHAPES], |entry| entry.handles)
    }

    /// Clear retained handles and any pending numeric-waiter bits for
    /// unmounted nodes so recycled slots never inherit stale state.
    pub(super) fn on_unmount(&mut self, gone: &[NodeId]) {
        for &node in gone {
            let idx = node.index() as usize;
            if let Some(slot) = self.node_shapes.get_mut(idx) {
                *slot = NodeShape::default();
            }
            if self.numeric_waiter_count > 0 {
                self.clear_numeric_waiter_index(idx);
            }
        }
        if !self.pin_nodes.is_empty() {
            self.unmount_pins(gone);
        }
    }

    /// Whether `node` has an entry in [`Self::pin_sets`] (its bit).
    fn pin_bit(&self, node: NodeId) -> bool {
        let idx = node.index() as usize;
        self.pin_nodes
            .get(idx >> 6)
            .is_some_and(|word| (word & (1_u64 << (idx & 63))) != 0)
    }

    /// Set or clear `node`'s bit.
    fn set_pin_bit(&mut self, node: NodeId, on: bool) {
        let idx = node.index() as usize;
        let (word, bit) = (idx >> 6, 1_u64 << (idx & 63));
        if on {
            if word >= self.pin_nodes.len() {
                self.pin_nodes.resize(word + 1, 0);
            }
            self.pin_nodes[word] |= bit;
        } else if let Some(entry) = self.pin_nodes.get_mut(word) {
            *entry &= !bit;
        }
    }

    /// Release every pin and drop the signature of each gone node that
    /// holds any: one pass over the lists, only when one does.
    #[cold]
    #[inline(never)]
    fn unmount_pins(&mut self, gone: &[NodeId]) {
        self.pin_gone.clear();
        for &node in gone {
            if self.pin_bit(node) {
                self.set_pin_bit(node, false);
                self.pin_gone.push(node);
            }
        }
        if self.pin_gone.is_empty() {
            return;
        }
        let Self {
            engine,
            pin_sets,
            pin_gone,
            ..
        } = self;
        pin_sets.retain(|set| {
            let keep = !pin_gone.contains(&set.node);
            if !keep {
                for &handle in &set.held {
                    engine.unpin(handle);
                }
            }
            keep
        });
    }

    /// `node`'s entry in [`Self::pin_sets`].
    fn pin_set_at(&self, node: NodeId) -> Option<usize> {
        if !self.pin_bit(node) {
            return None;
        }
        self.pin_sets.iter().position(|set| set.node == node)
    }

    /// The signature `node`'s held pin set was stored with, if every pin
    /// of it held ([`MeasureCx::pin_set`]).
    pub(super) fn pin_sig(&self, node: NodeId) -> Option<u64> {
        self.pin_set_at(node).and_then(|at| self.pin_sets[at].sig)
    }

    /// Open a pin set ([`MeasureCx::pin_set`], a commit run).
    pub(super) fn open_pin_set(&mut self) {
        debug_assert!(self.pin_open.is_empty(), "one pin set open at a time");
        // Left only by a set that was never closed (`mem::forget`): its
        // pins are released, not lost.
        for handle in self.pin_open.drain(..) {
            self.engine.unpin(handle);
        }
        self.pin_released = false;
    }

    /// Pin `handle`'s shape for `node`'s open set. At the set's first
    /// refusal the node's held set is released at once and, if it held
    /// any, the pin tried again: a set that replaces another (a scale
    /// change keys every shape anew) needs room for itself, not for both.
    /// `false` when the engine refused it still.
    fn pin_for(&mut self, node: NodeId, handle: ShapeHandle) -> bool {
        let held = self.engine.pin(handle)
            || (!std::mem::replace(&mut self.pin_released, true)
                && self.release_held(node)
                && self.engine.pin(handle));
        if held {
            self.pin_open.push(handle);
        }
        held
    }

    /// Release `node`'s held set now, its signature with it: whether it
    /// held any shape.
    #[cold]
    fn release_held(&mut self, node: NodeId) -> bool {
        let Some(at) = self.pin_set_at(node) else {
            return false;
        };
        let set = &mut self.pin_sets[at];
        for &handle in &set.held {
            self.engine.unpin(handle);
        }
        let released = !set.held.is_empty();
        set.held.clear();
        set.sig = None;
        released
    }

    /// Close `node`'s open pin set: one pin a shape (a word that fits
    /// serves every width from one shape), then its held set released
    /// (after the new one is pinned, so no insert between drops a shape
    /// both hold), and `sig` stored when `held` (every pin held, and the
    /// set finished), else none: the next Measure pins again. A node left
    /// holding nothing is forgotten.
    pub(super) fn close_pin_set(&mut self, node: NodeId, sig: u64, held: bool) {
        let at = self.pin_set_at(node);
        let Self {
            engine,
            pin_sets,
            pin_open,
            ..
        } = self;
        pin_open.sort_unstable();
        pin_open.dedup_by(|later, kept| {
            let same = later == kept;
            if same {
                engine.unpin(*later);
            }
            same
        });
        let sig = held.then_some(sig);
        let holds = match at {
            Some(at) => {
                let set = &mut pin_sets[at];
                for &handle in &set.held {
                    engine.unpin(handle);
                }
                set.held.clear();
                std::mem::swap(&mut set.held, pin_open);
                set.sig = sig;
                if set.held.is_empty() && sig.is_none() {
                    pin_sets.swap_remove(at);
                    false
                } else {
                    true
                }
            }
            None if pin_open.is_empty() && sig.is_none() => false,
            None => {
                pin_sets.push(NodePins {
                    node,
                    sig,
                    held: std::mem::take(pin_open),
                });
                true
            }
        };
        self.set_pin_bit(node, holds);
    }

    /// The shapes pinned for `node` (for tests).
    pub(super) fn pins_of(&self, node: NodeId) -> usize {
        self.pin_set_at(node)
            .map_or(0, |at| self.pin_sets[at].held.len())
    }

    fn clear_numeric_waiter_index(&mut self, idx: usize) {
        let word = idx >> 6;
        let bit = 1_u64 << (idx & 63);
        if let Some(entry) = self.numeric_waiters.get_mut(word)
            && (*entry & bit) != 0
        {
            *entry &= !bit;
            self.numeric_waiter_count = self.numeric_waiter_count.saturating_sub(1);
        }
    }

    /// Record `node` in the O(1) waiter bitset while a declared numeric style's
    /// proof is still pending. Kept cold/out-of-line so landed frames carry no
    /// waiter-tracking code.
    #[cold]
    #[inline(never)]
    pub(super) fn record_numeric_waiter(&mut self, node: NodeId) {
        let idx = node.index() as usize;
        let word = idx >> 6;
        let bit = 1_u64 << (idx & 63);
        if word >= self.numeric_waiters.len() {
            self.numeric_waiters.resize(word + 1, 0);
        }
        if (self.numeric_waiters[word] & bit) == 0 {
            self.numeric_waiters[word] |= bit;
            self.numeric_waiter_count = self.numeric_waiter_count.saturating_add(1);
        }
    }

    /// Count of mounted nodes currently waiting on an unlanded declared
    /// numeric table.
    #[inline]
    pub(super) const fn numeric_waiter_count(&self) -> usize {
        self.numeric_waiter_count as usize
    }

    /// Whether a newly proved numeric table is ready to drain (or was already
    /// drained manually since the last frame) while waiting nodes or a late
    /// runtime `prewarm` still need a re-measure/repaint frame.
    ///
    /// Paid only while waiters exist or a late `prewarm` declared a new
    /// numeric style: steady windows with no waiters touch zero atomics.
    #[inline]
    pub(super) fn numeric_work_ready(&self) -> bool {
        // A late `prewarm` wants a frame on its own: a style whose face
        // already has a table turns Ready with no landing (batch 35 S2).
        if self.engine.numeric_declared_gen() != self.seen_declared_gen {
            return true;
        }
        if self.numeric_waiter_count == 0 {
            return false;
        }
        self.engine.numeric_landed_count() != self.seen_landed_count
            || self.engine.numeric_pending()
    }

    /// Start a frame for the engine's shape cache ([`TextEngine::begin_frame`]),
    /// refresh the non-numeric style pre-filter when new styles were registered
    /// at run time, drain newly proved numeric tables once at frame start, and
    /// mark `MEASURE | PAINT` on waiting nodes when a table lands.
    ///
    /// Returns whether [`TextEngine::drain_numeric`] landed any new table on
    /// this frame.
    pub(super) fn begin_frame(&mut self, tree: &mut super::Tree) -> bool {
        self.engine.begin_frame();
        if self.engine.styles_len() != self.mask_styles {
            self.refresh_numeric_mask();
        }
        let drained = self.engine.drain_numeric();
        let landed = drained || self.engine.numeric_landed_count() != self.seen_landed_count;
        // Checked on its own, not only inside a landing (batch 35 S2): a
        // run-time `prewarm` of a style whose face already has a table makes
        // it Ready with no landing, and nodes measured on the normal shaper
        // would keep that Measure while a later Paint takes the Ready branch.
        // Both are plain loads, so a steady frame still takes no atomic.
        let late_prewarm = self.engine.numeric_declared_gen() != self.seen_declared_gen;
        if landed || late_prewarm {
            self.numeric_frame_start(tree, late_prewarm);
        }
        drained
    }

    /// The landing / late-prewarm branch of [`Self::begin_frame`]: record
    /// what was seen and mark `MEASURE | PAINT` on the waiting nodes, or on
    /// every node after a late `prewarm` (nodes in a style that was not
    /// declared never registered as waiters).
    #[cold]
    #[inline(never)]
    fn numeric_frame_start(&mut self, tree: &mut super::Tree, late_prewarm: bool) {
        // A table that lands may be one a mark's proof replaced, with a
        // character more: each style's ink envelope is measured again.
        if self.engine.numeric_landed_count() != self.seen_landed_count {
            self.numeric_ink.clear();
        }
        self.seen_landed_count = self.engine.numeric_landed_count();
        if late_prewarm {
            self.seen_declared_gen = self.engine.numeric_declared_gen();
        }
        if self.numeric_waiter_count > 0 || late_prewarm {
            self.wake_numeric_waiters(tree, late_prewarm);
        }
    }

    #[cold]
    #[inline(never)]
    fn wake_numeric_waiters(&mut self, tree: &mut super::Tree, mark_all: bool) {
        let lanes = super::LaneBits::from_bits((1 << super::MEASURE) | (1 << super::PAINT));
        if mark_all {
            for word in &mut self.numeric_waiters {
                *word = 0;
            }
            self.numeric_waiter_count = 0;
            for index in 0..tree.table.slots() {
                if let Some(node) = tree.table.id_at(index) {
                    tree.dirty_all(node, lanes);
                }
            }
            return;
        }
        for (word_idx, word) in self.numeric_waiters.iter_mut().enumerate() {
            let mut bits = *word;
            if bits == 0 {
                continue;
            }
            *word = 0;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                let slot = (word_idx << 6) + bit;
                if let Ok(slot) = u32::try_from(slot)
                    && let Some(node) = tree.table.id_at(slot)
                {
                    tree.dirty_all(node, lanes);
                }
            }
        }
        self.numeric_waiter_count = 0;
    }

    /// Measured raster ink envelope `[left, top, right, bottom]` relative to a
    /// glyph's `(gx, gy)` across every accepted character of `table` and all
    /// four x subpixel bins at `(device_size, scale)`.
    ///
    /// Cached per `(style, scale)`: warm frames scan a tiny slice (0 allocs,
    /// 0 locks, 0 atomics, 0 hashes) and keep `bounds` invariant across
    /// equal-width digit changes (`same_shape`).
    #[inline]
    pub(super) fn numeric_ink_envelope_in(
        fonts: &FontLibrary,
        numeric_ink: &mut Vec<NumericInkEntry>,
        style: StyleId,
        table: &NumericFace,
        device_size: f32,
        scale: f32,
    ) -> Option<[i32; 4]> {
        let scale_bits = scale.to_bits();
        if let Some(entry) = numeric_ink
            .iter()
            .find(|entry| entry.style == style && entry.scale_bits == scale_bits)
        {
            return entry.envelope;
        }
        Self::measure_and_cache_numeric_ink(fonts, numeric_ink, style, table, device_size, scale)
    }

    #[cold]
    #[inline(never)]
    fn measure_and_cache_numeric_ink(
        fonts: &FontLibrary,
        numeric_ink: &mut Vec<NumericInkEntry>,
        style: StyleId,
        table: &NumericFace,
        device_size: f32,
        scale: f32,
    ) -> Option<[i32; 4]> {
        let envelope = measure_numeric_ink_envelope(fonts, table, device_size, scale);
        if numeric_ink.len() >= MAX_NUMERIC_INK_ENTRIES {
            numeric_ink.clear();
        }
        numeric_ink.push(NumericInkEntry {
            style,
            scale_bits: scale.to_bits(),
            envelope,
        });
        envelope
    }
}

/// Look up or shape `(text, style, max_px, scale)` for node slot `idx` at
/// per-node call `ordinal`, reusing its retained [`ShapeHandle`] (no hash, no
/// probe, one byte compare on a hit) for ordinals `< INLINE_NODE_SHAPES` and
/// bypassing directly to [`TextEngine::shape`] past that.
///
/// Shared by both Measure and Paint (borrowing only `engine` and `node_shapes`
/// so Paint retains disjoint access to `slots`). Kept apart from
/// [`shape_for_node_handle`] on purpose: one generic body for both cost the
/// plain path about 2,300 instructions a frame on
/// `core/layout_text_resize_seen_1k` (F-738's arm, 2026-12-10).
#[allow(clippy::inline_always, clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn shape_for_node<'a>(
    engine: &'a mut TextEngine,
    node_shapes: &mut Vec<NodeShape>,
    idx: usize,
    text_call: &mut u8,
    policy: HandlePolicy,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<&'a ShapedText> {
    let slot = usize::from(*text_call);
    if slot >= INLINE_NODE_SHAPES {
        return engine.shape(text, style, max_px, scale).map(Arc::as_ref);
    }
    *text_call += 1;
    if let Some(entry) = node_shapes.get_mut(idx) {
        let misses = &mut entry.misses[slot];
        if *misses >= VOLATILE_SHAPE_THRESHOLD {
            if policy == HandlePolicy::Commit {
                *misses = misses.wrapping_add(1);
            }
            return engine.shape(text, style, max_px, scale).map(Arc::as_ref);
        }
        let dst = &mut entry.handles[slot];
        let prev = *dst;
        let (handle, shaped) = engine.shape_with_handle(text, style, max_px, scale, prev)?;
        if prev == Some(handle) {
            if policy != HandlePolicy::ReadOnly && *misses != 0 {
                *misses = 0;
            }
        } else {
            match policy {
                HandlePolicy::Commit => {
                    let next = *misses + 1;
                    if next >= VOLATILE_SHAPE_THRESHOLD {
                        *dst = None;
                        *misses = VOLATILE_SHAPE_THRESHOLD;
                    } else {
                        *dst = Some(handle);
                        *misses = next;
                    }
                }
                HandlePolicy::DrySeed => {
                    if prev.is_none() {
                        *dst = Some(handle);
                    }
                }
                HandlePolicy::ReadOnly => {}
            }
        }
        return Some(shaped);
    }
    shape_for_node_grow(
        engine,
        node_shapes,
        idx,
        slot,
        policy,
        text,
        style,
        max_px,
        scale,
    )
}

/// Out-of-line fallback when the tree grew past `Config::nodes` and
/// `node_shapes` needs resizing before storing a handle.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn shape_for_node_grow<'a>(
    engine: &'a mut TextEngine,
    node_shapes: &mut Vec<NodeShape>,
    idx: usize,
    slot: usize,
    policy: HandlePolicy,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<&'a ShapedText> {
    let (handle, shaped) = engine.shape_with_handle(text, style, max_px, scale, None)?;
    if policy != HandlePolicy::ReadOnly {
        node_shapes.resize(idx + 1, NodeShape::default());
        node_shapes[idx].handles[slot] = Some(handle);
    }
    Some(shaped)
}

/// [`shape_for_node`], with the handle of the shape it returns, which the
/// cache has just vouched for: a decorated paint hands it to
/// [`TextEngine::decorated_shape`], which then checks no text again. The
/// calls that keep no handle (past the inline slots, a volatile slot) still
/// take one from [`TextEngine::shape_with_handle`], so every shape comes
/// with its handle.
#[allow(clippy::inline_always, clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn shape_for_node_handle<'a>(
    engine: &'a mut TextEngine,
    node_shapes: &mut Vec<NodeShape>,
    idx: usize,
    text_call: &mut u8,
    policy: HandlePolicy,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<(ShapeHandle, &'a ShapedText)> {
    let unkept = |engine: &'a mut TextEngine| {
        engine
            .shape_with_handle(text, style, max_px, scale, None)
            .map(|(handle, shaped)| (handle, shaped.as_ref()))
    };
    let slot = usize::from(*text_call);
    if slot >= INLINE_NODE_SHAPES {
        return unkept(engine);
    }
    *text_call += 1;
    if let Some(entry) = node_shapes.get_mut(idx) {
        let misses = &mut entry.misses[slot];
        if *misses >= VOLATILE_SHAPE_THRESHOLD {
            if policy == HandlePolicy::Commit {
                *misses = misses.wrapping_add(1);
            }
            return unkept(engine);
        }
        let dst = &mut entry.handles[slot];
        let prev = *dst;
        let (handle, shaped) = engine.shape_with_handle(text, style, max_px, scale, prev)?;
        if prev == Some(handle) {
            if policy != HandlePolicy::ReadOnly && *misses != 0 {
                *misses = 0;
            }
        } else {
            match policy {
                HandlePolicy::Commit => {
                    let next = *misses + 1;
                    if next >= VOLATILE_SHAPE_THRESHOLD {
                        *dst = None;
                        *misses = VOLATILE_SHAPE_THRESHOLD;
                    } else {
                        *dst = Some(handle);
                        *misses = next;
                    }
                }
                HandlePolicy::DrySeed => {
                    if prev.is_none() {
                        *dst = Some(handle);
                    }
                }
                HandlePolicy::ReadOnly => {}
            }
        }
        return Some((handle, shaped.as_ref()));
    }
    let (handle, shaped) = engine.shape_with_handle(text, style, max_px, scale, None)?;
    if policy != HandlePolicy::ReadOnly {
        node_shapes.resize(idx + 1, NodeShape::default());
        node_shapes[idx].handles[slot] = Some(handle);
    }
    Some((handle, shaped.as_ref()))
}

/// Measure the exact rasterized ink envelope `[left, top, right, bottom]`
/// across every accepted character of `table` and all four x subpixel bins.
fn measure_numeric_ink_envelope(
    fonts: &FontLibrary,
    table: &NumericFace,
    device_size: f32,
    scale: f32,
) -> Option<[i32; 4]> {
    let mut faces = fonts.raster_faces();
    let mut raster = GlyphRasterizer::new();
    let mut img = RasterImage::new();
    let mut placed = [GlyphPlace::default(); 1];
    let mut envelope: Option<[i32; 4]> = None;
    for byte in NUMERIC_CODES {
        if !table.accepts(byte) {
            continue;
        }
        if table.place(&[byte], device_size, &mut placed).is_none() {
            continue;
        }
        for bin in 0..4_u8 {
            let mut shifted = placed[0];
            shifted.x = f32::from(bin) * 0.25;
            let (key, _) = table.locate(&shifted, device_size, scale, 0.0);
            let Ok(true) = faces.rasterize(key, &mut raster, &mut img) else {
                continue;
            };
            let [w, h] = img.size();
            if w == 0 || h == 0 {
                continue;
            }
            let [off_x, off_y] = img.offset();
            let box_px = [
                off_x,
                off_y,
                off_x.saturating_add(i32::try_from(w).unwrap_or(i32::MAX)),
                off_y.saturating_add(i32::try_from(h).unwrap_or(i32::MAX)),
            ];
            envelope = Some(match envelope {
                None => box_px,
                Some(cur) => [
                    cur[0].min(box_px[0]),
                    cur[1].min(box_px[1]),
                    cur[2].max(box_px[2]),
                    cur[3].max(box_px[3]),
                ],
            });
        }
    }
    envelope
}

/// Whether numeric placement snaps advances to whole device pixels at
/// `(scale, device_size)` (1x/1.25x hinted regime up to 24 px, matching F-305).
#[inline]
pub(super) fn snaps_digit_pitch(scale: f32, device_size: f32) -> bool {
    scale < SNAP_PITCH_BELOW_SCALE && device_size <= SNAP_PITCH_MAX_PX
}

/// Metrics produced by [`place_numeric`].
#[derive(Clone, Copy)]
pub(super) struct PlacedNumeric {
    pub(super) len: usize,
    /// The right edge the furthest glyph reaches, unrounded (on the 1x
    /// digit pitch, from the snapped advances): where the figure's
    /// underline and strike end, as a shaped run's lines do.
    pub(super) right_px: f32,
    /// [`Self::right_px`] rounded up: the figure's box.
    pub(super) width_px: f32,
    pub(super) height_px: f32,
    pub(super) line_y: f32,
    pub(super) device_size: f32,
}

/// Place `bytes` on `table` for `style` at `scale` into `out`, applying 1x
/// integer digit pitch when [`snaps_digit_pitch`] holds.
#[inline]
pub(super) fn place_numeric(
    table: &NumericFace,
    bytes: &[u8],
    style: &TextStyle,
    scale: f32,
    out: &mut [GlyphPlace; MAX_NUM_BYTES],
) -> Option<PlacedNumeric> {
    let device_size = style.font_size * scale;
    let right = table.place(bytes, device_size, out)?;
    let len = bytes.len();
    let right_px = if snaps_digit_pitch(scale, device_size) {
        let mut x = 0.0_f32;
        let mut max_right = 0.0_f32;
        for glyph in &mut out[..len] {
            let w = snapped_pitch(glyph.w);
            glyph.x = x;
            glyph.w = w;
            max_right = max_right.max(x + w);
            x += w;
        }
        max_right
    } else {
        right
    };
    let line_height_px = device_size * style.shape.line_height;
    let line_y = table.baseline(device_size, line_height_px);
    Some(PlacedNumeric {
        len,
        right_px,
        width_px: right_px.ceil(),
        height_px: line_height_px.ceil(),
        line_y,
        device_size,
    })
}

/// A glyph's advance on the 1x integer digit pitch ([`snaps_digit_pitch`]):
/// a whole pixel or more, and `0` for no advance.
#[inline]
fn snapped_pitch(w: f32) -> f32 {
    if w > 0.0 { w.round().max(1.0) } else { 0.0 }
}

/// Style resolution result for TL4's [`NumericFace`] path without draining
/// mid-frame (tables drain once at frame start in [`WindowText::begin_frame`]).
pub(super) enum NumericStyle<'a> {
    /// `id` is past the engine's style table (already counted in
    /// `TextEngine::unknown_styles`).
    Unknown,
    /// `id` is known, but not eligible for `NumericFace` (non-numeric,
    /// wrapping, or non-zero letter spacing).
    Ineligible,
    /// `id` is eligible, and its background proof has not yet landed.
    Pending,
    /// `id` is eligible and its landed table is ready (may still carry
    /// `accepted == 0` for a face rejected whole, such as `morx`).
    Ready(&'a TextStyle, &'a NumericFace),
}

/// Outcome of attempting TL4's zero-shape [`NumericFace`] fast path from
/// Measure (`16` bytes so ARM64 returns it in registers without an
/// address-taken stack slot blocking `TextSize` SROA in callers).
pub(super) enum NumericMeasure {
    /// Handled directly via [`NumericFace`] with zero shapes and zero allocs;
    /// single-line numerics share `baseline` as both first and last baseline.
    Handled {
        width: f32,
        height: f32,
        baseline: f32,
    },
    /// Fall back to the general shaper.
    Fallback,
    /// `style` is past the engine's style table (already counted in
    /// `TextEngine::unknown_styles`); callers must not invoke the shaper again.
    UnknownStyle,
}

const _: () = assert!(
    size_of::<NumericMeasure>() <= 16,
    "NumericMeasure stays within two registers so MeasureCx callers SROA TextSize"
);

/// Outcome of attempting TL4's zero-shape [`NumericFace`] fast path from
/// Paint.
pub(super) enum NumericOutcome<T> {
    /// Handled directly via [`NumericFace`] with zero shapes and zero allocs.
    Handled(T),
    /// Fall back to the general shaper (non-numeric/wrapping style, unlanded
    /// table, rejected face/byte, length past `MAX_NUM_BYTES`, or an
    /// ellipsizing style wider than its width bound: a `Visible` one draws
    /// past it).
    Fallback,
    /// `style` is past the engine's style table (already counted in
    /// `TextEngine::unknown_styles`); callers must not invoke the shaper again.
    UnknownStyle,
}

/// Look up `id`'s style and its three-state numeric-table status
/// (`Unavailable`, `Pending`, or `Ready`) in one bounds check, with zero atomic
/// loads and zero mid-frame draining.
#[inline]
pub(super) fn resolve_numeric(engine: &TextEngine, id: StyleId) -> NumericStyle<'_> {
    let Some((style, status)) = engine.numeric_status(id) else {
        return NumericStyle::Unknown;
    };
    match status {
        NumericStatus::Unavailable => NumericStyle::Ineligible,
        NumericStatus::Pending => NumericStyle::Pending,
        NumericStatus::Ready(table) => NumericStyle::Ready(style, table),
    }
}

/// Try to measure non-empty `text` directly through TL4's landed
/// [`NumericFace`] table within `max_px` (`None` = unbounded; a `Visible`
/// style measures past it from the table, only an ellipsizing one falls
/// back).
///
/// When `style` has a declared `Pending` background proof, sets `node`'s bit
/// in `wt.numeric_waiters` (in dry queries too, since `dirty_all` walks
/// `dry_used` up to any dry-querying parent) so the node re-measures and
/// repaints once the table lands at a future frame start. Kept out of line so
/// `[GlyphPlace; MAX_NUM_BYTES]` never bloats recursive `Measure` stack frames
/// or `MeasureCx::text_args_fmt`.
#[inline(never)]
pub(super) fn try_measure_numeric(
    wt: &mut WindowText,
    node: NodeId,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> NumericMeasure {
    let (text_style, table) = match resolve_numeric(&wt.engine, style) {
        NumericStyle::Unknown => return NumericMeasure::UnknownStyle,
        NumericStyle::Ineligible => return NumericMeasure::Fallback,
        NumericStyle::Pending => {
            wt.record_numeric_waiter(node);
            return NumericMeasure::Fallback;
        }
        NumericStyle::Ready(text_style, table) => (text_style, table),
    };
    if table.accepted == 0 || text.len() > MAX_NUM_BYTES {
        return NumericMeasure::Fallback;
    }
    let mut placed = [GlyphPlace::default(); MAX_NUM_BYTES];
    let Some(info) = place_numeric(table, text.as_bytes(), text_style, scale, &mut placed) else {
        return NumericMeasure::Fallback;
    };
    // A `Visible` figure draws whole past its box, from the table; only an
    // ellipsizing one too wide for it falls back to be cut.
    if text_style.shape.overflow == TextOverflow::Ellipsis
        && max_px.is_some_and(|limit| info.width_px > limit as f32)
    {
        return NumericMeasure::Fallback;
    }
    NumericMeasure::Handled {
        width: info.width_px / scale,
        height: info.height_px / scale,
        baseline: info.line_y.trunc() / scale,
    }
}

/// A text's size and baselines as Measure's text verbs report them
/// ([`MeasureCx::text`](super::MeasureCx::text)), in logical units on the
/// device grid.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSize {
    /// The shape's size over the scale: whole device pixels, its advance
    /// box (ink can pass it). It is kui-types' [`Size`], the one a body's
    /// measure returns and kui-text's shapes report, so it is handed on
    /// as it is.
    pub size: Size,
    /// The row its first line's glyphs are drawn on, from its top: the
    /// baseline a leaf declares ([`MeasureCx::set_baseline`]).
    ///
    /// [`MeasureCx::set_baseline`]: super::MeasureCx::set_baseline
    pub first_baseline: Option<f32>,
    /// The row its last shown line's glyphs are drawn on.
    pub last_baseline: Option<f32>,
}

impl TextSize {
    /// No size and no baseline: text in an unknown style, or in a window
    /// with no text engine.
    pub const NONE: Self = Self {
        size: Size::ZERO,
        first_baseline: None,
        last_baseline: None,
    };
}

/// `text` in the style registered as `style`, at `max_px` device pixels
/// (`None`: no width) and `scale`, as [`TextSize`]; `None` for a style
/// past the engine's table, which the engine counts (`shape` and
/// `line_box` check it).
///
/// Empty text shapes nothing: it is one line of the style with no width,
/// and so is the baseline of a shape whose shown lines draw no glyph
/// (ellipsis text cut to nothing, a newline alone, a blank first line with
/// the rest past `max_lines`), in place of the half line height cosmic
/// gives an empty line, so a label that turns empty keeps its row.
#[allow(clippy::inline_always, clippy::too_many_arguments)]
#[inline(always)]
pub(super) fn measure(
    wt: &mut WindowText,
    node: NodeId,
    text_call: &mut u8,
    policy: HandlePolicy,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
) -> Option<TextSize> {
    if text.is_empty() {
        return measure_empty(&mut wt.engine, style, scale);
    }
    if wt.maybe_numeric(style) {
        match try_measure_numeric(wt, node, text, style, max_px, scale) {
            NumericMeasure::Handled {
                width,
                height,
                baseline,
            } => {
                return Some(TextSize {
                    size: Size::new(width, height),
                    first_baseline: Some(baseline),
                    last_baseline: Some(baseline),
                });
            }
            NumericMeasure::UnknownStyle => return None,
            NumericMeasure::Fallback => {}
        }
    }
    let WindowText {
        engine,
        node_shapes,
        ..
    } = wt;
    let shape = shape_for_node(
        engine,
        node_shapes,
        node.index() as usize,
        text_call,
        policy,
        text,
        style,
        max_px,
        scale,
    )?;
    let size = shape.size();
    let (width, height) = (size.width, size.height);
    let (first, last) = (shape.first_baseline(), shape.last_baseline());
    // Lines past `max_lines` are not drawn: only the shown ones count.
    let glyphless = shape
        .displayed_runs()
        .iter()
        .all(|run| run.located().len() == 0);
    if glyphless {
        return measure_glyphless(engine, style, scale, width, height, first, last);
    }
    // Glyphs are drawn on the baseline's whole pixel, truncated.
    let row = |y: f32| y.trunc() / scale;
    Some(TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: first.map(row),
        last_baseline: last.map(row),
    })
}

/// [`measure`] for a node's pin set ([`MeasureCx::pin_set`]): the same
/// size, from a lookup with no handle slot of the node's (its text-call
/// ordinals and inline handles stay as they were, in a dry run too), and,
/// when `pin` (a commit run), the shape pinned for `node`. Text that
/// draws no shape pins nothing and counts as held: empty text, a numeric
/// style's figures drawn from its table, an unknown style. The second
/// value is `false` only when the engine refused the pin.
#[cold]
#[inline(never)]
pub(super) fn measure_pinned(
    wt: &mut WindowText,
    node: NodeId,
    text: &str,
    style: StyleId,
    max_px: Option<u32>,
    scale: f32,
    pin: bool,
) -> (Option<TextSize>, bool) {
    if text.is_empty() {
        return (measure_empty(&mut wt.engine, style, scale), true);
    }
    if wt.maybe_numeric(style) {
        match try_measure_numeric(wt, node, text, style, max_px, scale) {
            NumericMeasure::Handled {
                width,
                height,
                baseline,
            } => {
                let size = TextSize {
                    size: Size::new(width, height),
                    first_baseline: Some(baseline),
                    last_baseline: Some(baseline),
                };
                return (Some(size), true);
            }
            NumericMeasure::UnknownStyle => return (None, true),
            NumericMeasure::Fallback => {}
        }
    }
    let Some((handle, shape)) = wt
        .engine
        .shape_with_handle(text, style, max_px, scale, None)
    else {
        return (None, true);
    };
    // As `measure`'s tail.
    let size = shape.size();
    let (width, height) = (size.width, size.height);
    let (first, last) = (shape.first_baseline(), shape.last_baseline());
    let glyphless = shape
        .displayed_runs()
        .iter()
        .all(|run| run.located().len() == 0);
    let held = !pin || wt.pin_for(node, handle);
    if glyphless {
        let size = measure_glyphless(&mut wt.engine, style, scale, width, height, first, last);
        return (size, held);
    }
    let row = |y: f32| y.trunc() / scale;
    let size = TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: first.map(row),
        last_baseline: last.map(row),
    };
    (Some(size), held)
}

#[cold]
#[inline(never)]
fn measure_empty(engine: &mut TextEngine, style: StyleId, scale: f32) -> Option<TextSize> {
    let line = engine.line_box(style, scale)?;
    let row = line.baseline.trunc() / scale;
    Some(TextSize {
        size: Size::new(0.0, line.height / scale),
        first_baseline: Some(row),
        last_baseline: Some(row),
    })
}

#[cold]
#[inline(never)]
fn measure_glyphless(
    engine: &mut TextEngine,
    style: StyleId,
    scale: f32,
    width: f32,
    height: f32,
    first: Option<f32>,
    last: Option<f32>,
) -> Option<TextSize> {
    let line = engine.line_box(style, scale)?;
    // One line is the line box's exactly (no round trip through
    // the shift); more keep their distance below the first.
    let last = match (first, last) {
        (Some(first), Some(last)) if last != first => last + (line.baseline - first),
        _ => line.baseline,
    };
    let row = |y: f32| y.trunc() / scale;
    Some(TextSize {
        size: Size::new(width / scale, height / scale),
        first_baseline: Some(row(line.baseline)),
        last_baseline: Some(row(last)),
    })
}

impl Phases {
    /// Text verb calls that measured nothing because the window has no
    /// text engine ([`Config::text`]); a debug build stops at the first.
    /// Unknown styles are the engine's count
    /// ([`TextEngine::unknown_styles`]).
    pub const fn textless_measures(&self) -> u64 {
        self.layout.textless
    }

    /// Text and icon verb calls in Paint that drew nothing because the
    /// window has no text engine ([`Config::text`]), or no icon set of the
    /// icon's ([`PaintCx::icon`]); a debug build stops at the first.
    /// Unknown styles are the engine's count
    /// ([`TextEngine::unknown_styles`]).
    pub fn textless_paints(&self) -> u64 {
        self.tree.paint.textless_paints()
    }

    /// What the window's glyph slot cache did since the window was made, when
    /// [`Config::text`] is set.
    pub fn slot_stats(&self) -> Option<SlotStats> {
        self.text.as_deref().map(|text| text.slots.stats())
    }

    /// Replace the glyph slot cache with a smaller table for full-table tests.
    #[cfg(test)]
    pub(crate) fn set_glyph_slot_capacity(&mut self, capacity: usize) {
        if let Some(text) = &mut self.text {
            text.slots = LocalSlots::with_capacity(capacity);
        }
    }

    /// The window's text engine, when its [`Config::text`] is set.
    ///
    /// Use it on the thread that makes the window until
    /// [`Self::release_text`], and on the thread that runs the window's
    /// frames after it.
    pub fn text(&self) -> Option<&TextEngine> {
        self.text.as_ref().map(|text| &text.engine)
    }

    /// The window's text engine, mutable: see [`Self::text`].
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.text.as_mut().map(|text| &mut text.engine)
    }

    /// First retained [`ShapeHandle`] hint stored for `node`'s slot after
    /// Measure or Paint, when [`Config::text`] is set and `node` is mounted.
    #[doc(hidden)]
    #[must_use]
    pub fn node_shape_handle(&self, node: NodeId) -> Option<ShapeHandle> {
        self.node_shape_handles(node)[0]
    }

    /// Both inline retained [`ShapeHandle`] hints stored for `node` after
    /// Measure or Paint, when [`Config::text`] is set and `node` is mounted.
    #[doc(hidden)]
    #[must_use]
    pub fn node_shape_handles(&self, node: NodeId) -> [Option<ShapeHandle>; 2] {
        if !self.tree.table.contains(node) {
            return [None; 2];
        }
        self.text
            .as_deref()
            .map_or([None; 2], |wt| wt.node_shapes_of(node))
    }

    /// Number of mounted nodes currently waiting on an unlanded declared
    /// [`NumericFace`] table (for landing and unmount pruning tests).
    #[doc(hidden)]
    #[must_use]
    pub fn numeric_waiter_count(&self) -> usize {
        self.text
            .as_deref()
            .map_or(0, WindowText::numeric_waiter_count)
    }

    /// The shapes `node` holds pinned ([`MeasureCx::pin_set`]) (for tests).
    #[doc(hidden)]
    #[must_use]
    pub fn node_pins(&self, node: NodeId) -> usize {
        self.text.as_deref().map_or(0, |wt| wt.pins_of(node))
    }

    /// Whether `style` passes `WindowText::maybe_numeric` (for style-mask
    /// regression tests).
    #[doc(hidden)]
    #[must_use]
    pub fn style_maybe_numeric(&self, style: StyleId) -> bool {
        self.text
            .as_deref()
            .is_some_and(|wt| wt.maybe_numeric(style))
    }

    /// Paint's pre-filter for `style`, `WindowText::apart`: `None` on the
    /// plain path, else `Some(numeric)` (for style-mask regression tests).
    #[doc(hidden)]
    #[must_use]
    pub fn style_apart(&self, style: StyleId) -> Option<bool> {
        self.text.as_deref().and_then(|wt| wt.apart(style))
    }

    /// What prewarming the window's engine cost, in [`Phases::new`].
    pub fn prewarm_report(&self) -> Option<&PrewarmReport> {
        self.text.as_ref().map(|text| &text.prewarm)
    }

    /// Append to `out` the glyph keys of the printable ASCII characters
    /// and the ellipsis in each declared style at `scale`, in each x
    /// subpixel bin, and of each declared icon, each key once
    /// ([`TextEngine::prewarm_glyphs`]): what a glyph cache rasters before
    /// the first frame. Start-up work: on the thread that makes the window
    /// before [`Self::release_text`], or on the thread that runs the
    /// frames off a frame. A window with no text, or neither style nor icon
    /// declared, appends nothing.
    pub fn prewarm_glyphs(&mut self, scale: f32, out: &mut Vec<GlyphKey>) {
        if let Some(text) = &mut self.text {
            text.engine.prewarm_glyphs(scale, out);
        }
    }

    /// Hand the window's text engine to the thread that runs its frames:
    /// the next thread to use it owns it ([`TextEngine::release`]). The
    /// runner calls it once, after the app's setup, as the window moves to
    /// its UI thread; the thread that made the window does not use the
    /// engine again. Nothing to do for a window with no text.
    pub fn release_text(&mut self) {
        if let Some(text) = &mut self.text {
            text.engine.release();
        }
    }
}

impl Lease<'_> {
    /// Device pixels per logical unit (the window's current scale).
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.phases.layout.scale
    }

    /// The window's text engine, when [`Config::text`] is set.
    #[must_use]
    pub fn text(&self) -> Option<&TextEngine> {
        self.phases.text()
    }

    /// The window's text engine, mutable: see [`Self::text`].
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.phases.text_mut()
    }
}

impl MeasureCx<'_> {
    /// The declared [`TextStyle`] registered under `id`, when [`Config::text`]
    /// is set and `id` is known.
    #[must_use]
    pub fn text_style(&self, id: StyleId) -> Option<&TextStyle> {
        self.nest.text.as_deref()?.engine.text_style(id)
    }
}

impl PaintCx<'_> {
    /// Device pixels per logical unit (the window's current scale).
    #[must_use]
    pub const fn scale(&self) -> f32 {
        self.scale
    }

    /// The window's text engine, when [`Config::text`] is set, for querying
    /// cached shapes and caret stops during Paint without re-shaping.
    pub fn text_mut(&mut self) -> Option<&mut TextEngine> {
        self.text.as_deref_mut().map(|wt| &mut wt.engine)
    }
}

impl Config {
    /// These settings with `text`.
    #[must_use]
    pub fn with_text(self, text: TextConfig) -> Self {
        Self {
            text: Some(text),
            ..self
        }
    }
}

#[cfg(all(test, not(loom)))]
mod tests {
    use std::sync::Arc;

    use kui_records::FrameDelta;
    use kui_text::{DeclaredStyles, TextStyle};

    use super::*;
    use crate::layout::Size;
    use crate::node::{MountSpec, NodeKind, SegmentSpec};
    use crate::phase::{Body, BuildCx, MeasureCx, PaintCx, Rd, lane};
    use crate::slots::At;

    struct PaintTextProbe {
        style: StyleId,
        saw_scale: f32,
        saw_stops: usize,
    }

    impl Body for PaintTextProbe {
        fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
            assert_eq!(
                cx.text_style(self.style).map(|s| s.shape.max_lines),
                Some(1)
            );
            cx.text("hi", self.style).size
        }

        fn paint(&mut self, _rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
            self.saw_scale = cx.scale();
            if let Some(engine) = cx.text_mut()
                && let Some(shaped) = engine.shape("hi", self.style, None, self.saw_scale)
            {
                let mut stops = Vec::new();
                let mut bytes = Vec::new();
                shaped.caret_stops("hi", &mut stops, &mut bytes);
                self.saw_stops = stops.len();
            }
        }
    }

    struct RootProbe {
        style: StyleId,
        child: Option<crate::node::NodeId>,
    }

    impl Body for RootProbe {
        fn build(&mut self, _rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
            if self.child.is_none() {
                let spec = MountSpec::new(NodeKind::new(1)).segment(SegmentSpec::default());
                self.child = cx
                    .mount(
                        Some(cx.node()),
                        At::End,
                        spec,
                        PaintTextProbe {
                            style: self.style,
                            saw_scale: 0.0,
                            saw_stops: 0,
                        },
                    )
                    .ok();
            }
        }
    }

    #[test]
    fn lease_and_paint_cx_expose_scale_and_text_engine() {
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut declared = DeclaredStyles::new();
        let style = declared.declare(&TextStyle::default().font_size(14.0).max_lines(1));
        let cfg = Config::default().with_text(TextConfig::new(fonts, declared));
        let mut phases = Phases::new(cfg, || {}, RootProbe { style, child: None });
        phases.set_viewport(300, 120, 2.0);
        {
            let mut lease = phases.lease();
            assert_eq!(lease.scale(), 2.0);
            assert!(lease.text().is_some());
            assert!(lease.text_mut().unwrap().line_box(style, 2.0).is_some());
        }
        let mut delta = FrameDelta::new();
        phases.frame(true, &mut delta);
        let root = phases.root();
        let child = phases.body::<RootProbe>(root).unwrap().child.unwrap();
        let probe = phases.body::<PaintTextProbe>(child).unwrap();
        assert_eq!(probe.saw_scale, 2.0);
        assert_eq!(probe.saw_stops, 3);
    }

    /// A table that lands may be one a mark's proof replaced, with a
    /// character more: the frame that drains it drops each style's ink
    /// envelope, so the next figure measures it over the new table. A frame
    /// with no landing keeps it.
    #[test]
    fn a_mark_landing_drops_the_ink_envelopes() {
        const NNBSP: u8 = 0x81;
        let fonts = Arc::new(kui_text::testing::plex_sans());
        let mut declared = DeclaredStyles::new();
        // A single-line numeric style: the one a table serves.
        let numeric = TextStyle::default().font_size(13.0).numeric().max_lines(1);
        let style = declared.declare(&numeric);
        let cfg = Config::default().with_text(TextConfig::new(Arc::clone(&fonts), declared));
        let mut phases = Phases::new(cfg, || {}, ());
        let wt = phases.text.as_deref_mut().expect("a text window");
        let tree = &mut phases.tree;
        kui_text::testing::wait_for_numeric_worker(
            &fonts,
            || {
                wt.engine.drain_numeric();
                wt.engine.numeric(style).map(|_| ())
            },
            "the style's table did not land",
        );
        wt.begin_frame(tree);
        let planted = NumericInkEntry {
            style,
            scale_bits: 1.0_f32.to_bits(),
            envelope: Some([0; 4]),
        };
        wt.numeric_ink.push(planted);
        wt.begin_frame(tree);
        assert_eq!(wt.numeric_ink.len(), 1, "a frame with no landing keeps it");
        assert_eq!(
            wt.engine.numeric_mark(style, NNBSP),
            Some(kui_text::MarkStatus::Pending)
        );
        kui_text::testing::wait_for_numeric_worker(
            &fonts,
            || {
                wt.engine.drain_numeric();
                (wt.engine.numeric_mark(style, NNBSP) != Some(kui_text::MarkStatus::Pending))
                    .then_some(())
            },
            "the mark's proof did not land",
        );
        wt.begin_frame(tree);
        assert!(wt.numeric_ink.is_empty(), "the landing drops it");
    }
}
