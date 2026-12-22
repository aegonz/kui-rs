//! The incremental oracle: incremental equals fresh.
//!
//! A seeded run draws ops ([`Op`]) in batches of 1 to 8 and applies each
//! to two sides: the [`Reference`], a spec model of plain vectors, and a
//! live [`Harness`] window. The live window's structure ops (mounts,
//! moves, read lists, phase writes, spins) are queued in a local its root
//! node reads in Build, so each is applied by a phase, through `BuildCx`;
//! its cell ops are off-thread stores, lease writes and inbox events.
//!
//! The model takes each structure op before the frame's Builds, as the
//! live root applies it before any leaf builds: the root is the first
//! node of depth 0 (index 0), and Build runs shallowest first, by id.
//!
//! The live window's world (`World`):
//! - eight off-thread cells: five one-window `Latest`s, a `Latest` made
//!   for three windows, a `Shared`, and a `Shared` made for three
//!   windows. Two peer windows take and drop slots of the several-window
//!   cells ([`Op::Peer`]), which must not change what the live window
//!   sees. A store equal to the cell's value is skipped by both kinds (a
//!   `Latest` compares words, a `Shared` `PartialEq`), so it wakes
//!   nothing and re-runs no reader;
//! - locals, phase locals, and an extra state behind a pointer local:
//!   [`Op::Swap`] removes it and inserts another, whose locals take the
//!   freed ids (in another order), and the pointer's mark re-runs its
//!   readers;
//! - two inboxes, ingested within a budget of [`INGEST`] events a frame,
//!   so a burst spills into later frames and the two take turns;
//! - phase writes in Build to Paint, read in any lane: a write into a
//!   lane already run is deferred to the next frame (the window is not
//!   strict);
//! - spinning nodes ([`Op::Spin`]), whose Build marks its own Build
//!   again: a node builds once a frame, so the mark waits for the next;
//! - nodes with and without the overlay flag;
//! - keyed parents (a kind 4 mod 5): the live root names their children
//!   through a keyed reconcile (`BuildCx::children_of`) after each op that
//!   changes the list, each child bound to `u64` props its lanes may read
//!   ([`Src::Props`], no edge). [`Op::Rebind`] binds new props: equal ones
//!   re-run nothing, unequal ones the lanes whose reads name them;
//!   [`Op::Reorder`] permutes the list, and a mount, unmount or move of a
//!   keyed child goes through the list too;
//! - [`Op::Fire`]: an `Action` fired through a lease, whose reducer sets a
//!   local;
//! - memos ([`Src::Memo`]): four of the world's, over two input locals
//!   ([`Op::MemoInput`], through a lease), a cell, each other (a chain) and
//!   phase local 0, and the extra state's, over its locals, freed with it
//!   on a swap. Each is coarse (a value mod 2 or 3), so an input's change
//!   often recomputes it equal: its readers then do not run. The world's
//!   memos take their inputs at the frame's start but the last, over
//!   phase local 0, so the model names a memo's runs from its value then
//!   and at each lane boundary. That holds while the last memo changes at
//!   most once a frame: its writer can run twice in a frame (a Measure
//!   writer in two layout rounds, a builder's two Builds), and if the memo
//!   went back to its first value, kui-core's readers would find it equal
//!   to what they last saw and skip what the model ran. In a step with a
//!   second change the model is not asked which lanes ran and what they
//!   drew, and the step is counted ([`Summary::past_premise`]); a run with
//!   more than [`MAX_PAST_PREMISE`] of them fails (`Premise`), as one that
//!   checks too little. The live window rechecks every memo it validates
//!   clean (`Config::recheck_memos`);
//! - layout: each root lays out as a `kui_core::layout::Flex` row, its
//!   cross alignment and gap from its kind, its main alignment from its
//!   Place reads, and each child's flex factor from the child's parent
//!   data ([`Op::Data`]; at mount, from its kind). Below the roots each
//!   leaf stacks its measured children in a column, under constraints
//!   its child's kind picks, and sizes itself from them and its Measure
//!   reads; it places them from its Place reads. A column never measures
//!   a child of kind 7 mod 8 (a row measures every child). A node of kind
//!   6 mod 8 below a root is a sidebar: it is as wide as the world's
//!   sidebar local, a Measure read besides its list, which
//!   [`Op::Sidebar`] sets to one of [`SIDEBARS`] (A5's 180 and 189 among
//!   them), so the flex children beside it are committed under A, B and A
//!   again (F-9 through flex). A node of kind 5 mod 8 below a root is a
//!   two-pass parent: before it commits a child it asks the child's size
//!   at the child's committed constraints (rule 4's case), then at its
//!   intrinsic width or at its commit's constraints, by its Measure
//!   reads, and it is as wide as the widest second answer. A node of kind
//!   0 mod 8 below a root, not keyed, is a virtual list: its Build reads its
//!   constraints and keeps the number of items they pick (none before its
//!   first commit), first among its children, and its other children are
//!   measured in the height the items leave, so a new width takes a
//!   second round, and a list in a list a third (F-132). Items are not
//!   model nodes: the projection and the lists leave them out, the unmount
//!   report counts them without keys, and the node count counts them. [`Op::Viewport`] resizes
//!   the window and changes its scale;
//! - text (F-211c): a node of kind 1, 2, 3, 9, 10 or 11 below a root is a
//!   text leaf. Below its children it shows `Words` of its kind and its
//!   Measure reads' sum (none, or 5 to 23 words, a quarter of them broken
//!   by a hard newline), in one of three styles by its kind: wrapping, one line cut
//!   by an ellipsis, or two lines tracked tighter, which can break
//!   otherwise at an unchanged size. The
//!   live leaf measures it through the window's engine
//!   (`MeasureCx::text_args`), the model through an engine of its own
//!   (`ModelText`), at the node's max width in whole device pixels, so the
//!   `Layout` check holds every text leaf's rect, and a painting one's
//!   width its last Paint drew at (`PaintCx::text_width_px`); the
//!   sidebar's A5 widths run with wrapping labels beside them;
//! - paint: a leaf mounted with a segment draws rects and a line from its
//!   Paint reads' sum and its size (`strokes`), now and then nothing; a
//!   leaf with none is never painted, so its Paint reads and writes never
//!   happen;
//!   [`Op::Palette`] sets palette slots through a lease, and [`Op::Full`]
//!   makes the next frame FULL, as a renderer's resync does. The window's
//!   deltas are applied to a drawing-side model (`drawn`), as kui-render
//!   would hold them.
//!
//! The model lays out by one set of rules in two ways. From scratch,
//! every frame (sizes from the values after the last round's Build
//! writes, offsets from those after Measure's), with flex of its own (its
//! shares by sorting), for the rects. And as a model of kui-core's runner
//! (`Runner`), for the runs: the nodes listed at the pass's start, each
//! in-place run's size change climbing to its parent, a commit under the
//! committed constraints answered without a run, a two-pass question
//! answered by the committed entry, the run's spare or a dry run charged
//! to the nearest commit run, a committed answer run again late when the
//! child is then committed under other constraints, a Measure mark
//! walking up past nodes a dry run measured, and a Build that read its
//! constraints asking another round when a commit changes them, at most
//! [`MAX_ROUNDS`] rounds a frame and two Builds a node. After each pass
//! the runner model's sizes must equal the fresh layout's. When a Measure
//! write in an earlier round left Measure readers deferred, the rects come
//! from the runner model, as the live window's do. A node whose size
//! changed (or every node measured, on a scale change) runs its Place and
//! Paint, and its parent's Place; a text leaf a run committed at another
//! max width than the commit before runs its Paint at an unchanged size
//! (kui-core's repaint flag); a mount, an unmount, an order-changing
//! move and new parent data run the parent's Measure and Place; a list's
//! new or resized item runs the list's Place. A node that moved and is no
//! segment root re-paints itself and the painting nodes below it down to
//! the first segment roots, whose origin rows carry the move; a row change
//! re-runs the node's Paint and Props.
//!
//! Each batch is one step. After every step ([`Check`]):
//! - the step built a frame exactly when the batch woke the window, or
//!   deferred work or spilled events waited, and presented one exactly
//!   when the model's drawing side changed: a segment root's origin row
//!   (its offset from the root above, in whole device pixels, or a table
//!   root's scale) was written with a new value, a new root's first, or
//!   the scale changed the window's own root's; a painting node's records
//!   changed, or it stopped drawing; or the palette was set. A delta's key
//!   edits may present a frame too: they follow label respreads, which the
//!   model does not, and the store check judges them;
//! - before it, the window's demand class was no lower than the class of
//!   the work the model was asked for (`Demand`);
//! - the live table's projection (each node's parent, child order, depth,
//!   kind, flags, reserve and row count; the roots' order) equals the
//!   model's, and the batch's unmounts reported the model's subtrees,
//!   children first, in order;
//! - no id an unmount retired names a node, no live row has the id of a
//!   row freed earlier, every mounted node is reachable from the roots,
//!   row blocks are disjoint, and the reserve totals, live rows and node
//!   count match;
//! - the draw-order labels given rise strictly along the table's tree
//!   order, none sits under an unlabelled parent, and after a step that
//!   built every node has one (`Order`);
//! - the (node, lane) pairs that ran are the model's: the readers of what
//!   changed (of a memo, when its value changed), the lanes a read list or
//!   phase write changed, a new node's Build to Props, a row change's Paint
//!   and Props, a move's re-paints, the lanes that read an unequal
//!   rebind's props, the runs and Builds deferred from the last frame, and
//!   the readers, in later lanes, of the phase locals those runs wrote; and
//!   the step's dry runs, rounds and capped rounds are the runner model's
//!   (`Lanes`);
//! - every node's rect (its offset from its parent and its size) is the
//!   model's, an unmeasured node's all 0, and the window's root is the
//!   viewport's size; a frame's resized and moved nodes are the model's,
//!   each once; the runner model's sizes equalled the fresh layout's
//!   (`Layout`);
//! - the read edges agree in both directions, and each node's forward
//!   list is its read list with immediate repeats collapsed (a two-pass
//!   parent's Measure list also what its last commit run's questions
//!   read), an unmeasured node's Measure list empty (`Edges`);
//! - a batch with no read-list change, no unmount and no change in what
//!   a two-pass parent's questions read wrote no edge and left the edges'
//!   fingerprint as it was (`EdgeWrites`);
//! - every node's last reads saw the model's current values, a memo's
//!   its function of them, but for the runs deferred to the next frame
//!   (`Outputs`);
//! - four probe points, two at random, one at a live node's centre and
//!   one on a live node's corner (its first point or the first past it),
//!   find the target the model's layout and flags give by the dispatch
//!   module's hit rule (`Hits`). The live window indexes every parent
//!   with more than two children, so the probes go through the hit index
//!   and its upkeep. `POINTER` is drawn for no node at or under a nested
//!   `OVERLAY` node, which the node table refuses.
//! - the drawing side holds a segment for exactly the painting nodes
//!   that draw, each with the model's records (what its last Paint drew,
//!   at its size now, offset from its root now by the accumulation rule),
//!   layer and root row; the model's origin rows; keys rising along the
//!   tree; the model's palette (`Records`);
//! - it holds each segment the store published as the store holds it,
//!   keyed by its node's label, and no other (`Store`);
//! - the step wrote exactly the segments whose model records changed and
//!   removed those that stopped drawing (`Writes`);
//! - a FULL replay applied to an empty drawing side gives the same
//!   segments, every live origin row as drawn, and the palette (`Replay`);
//! - every painting node that waits for no Paint, re-run now, draws what
//!   the store holds (`Recheck`).
//!
//! Every `fresh_every` steps a fresh window is built from the model, with
//! its values, props and viewport, and run until it wants no frame (up to
//! three more, for its lists' rounds); its projection, every node's reads
//! (by name: a swapped state's ids differ) and every rect must equal the
//! live ones. A two-pass parent's Measure reads are left out: which
//! questions a committed entry answers, reading nothing, follows the
//! window's past. A step with deferred runs waiting puts the comparison
//! off to the next. Spins are not rebuilt: a deferred Build reads what its
//! run read.
//!
//! No planted bug is held to trip `RowsDisjoint`, `Refused`, `Frames` or
//! `Demand` yet. The table's largest reserve and its retired
//! ids and rows are not compared. Text the oracle does not reach, which
//! kui-core's `tests/text_measure.rs` holds: an engine rebuild
//! (`Phases::relayout_all`), scale 1.75, a node unmeasured and committed
//! again in one frame, and baselines (no row aligns them).
//!
//! **Growing it.** A new op kind is a variant of [`Op`], a draw function
//! and a line in the draw table; the model applies it as a verb
//! ([`Verbs`]), the live side through its root's Build or a lease. A new
//! kind of cell is one more slot of the world's eight; an equal store
//! marks nothing, whatever its kind.
//!
//! **Replaying.** A run is its seed: a failure prints the seed, the step
//! and the batch, and `KUI_ORACLE_SEED` / `KUI_ORACLE_OPS` rerun it
//! ([`Run::from_env`]).

use std::cell::RefCell;
use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use kui_core::cells::{CellId, Changes, Latest, LatestTx, Local, Shared, SharedTx};
use kui_core::inbox::{Budget, Inbox, InboxTx, Never};
use kui_core::input::Point;
use kui_core::layout::{
    Align, Align2, AlignSelf, Constraints, Cross, Fit, Main, Size, StackFit, fit, snap, snap_size,
};
use kui_core::node::{
    LaneBits, MountSpec, NodeFlags, NodeId, NodeKind, NodeTable, RecordReserve, ReserveTotals,
    SegmentSpec, Unmounted,
};
use kui_core::phase::lane::{self, Lane};
use kui_core::phase::{
    Action, ActionCx, BUILD, Body, BuildCx, Config, DemandClass, HitIndex, MAX_ROUNDS, MEASURE,
    Marks, MeasureCx, Memo, PAINT, PLACE, PROPS, PaintCx, Phases, PlaceCx, PropsCx, Rd, StateCx,
    StateId, TextConfig,
};
use kui_core::slots::At;
use kui_core::visits::Visits;
use kui_records::{
    AA_PAD_PX, FrameDelta, GlyphKeyBits, GlyphRec, KindId, Layer, LineRec, Paint, Paint32,
    PaletteEntry, PropId, QuadRec, Record, RowIndex, RowKind, RowLocal, SNAP_PAD_PX, SegmentId,
    flags,
};
use kui_text::{DeclaredStyles, StyleId, TextEngine, TextStyle};

use super::drawn::{self, Drawn, Last, Rec, Tapped};
use super::{Env, Harness, Step};
use crate::Viewport;

/// A node's name on both sides: dense, in mount order, never reused.
pub type Key = u32;

/// The key an unknown id maps to: a live report naming a node the live
/// side never mounted.
const UNKNOWN: Key = Key::MAX;

/// Retired node ids and freed row ids kept for the stale checks.
const RETIRED: usize = 512;
/// The frames a fresh window may take past its first to settle.
const SETTLE: usize = 3;
/// The states a window holds besides the panes' own: the world and its
/// extra state.
const BASE_STATES: usize = 2;
const FREED_ROWS: usize = 4096;

/// The world's off-thread cells, locals and phase locals.
pub const CELLS: usize = 8;
/// See [`CELLS`].
pub const LOCALS: usize = 8;
/// See [`CELLS`]. A phase local is written by a Build to Paint run and
/// read in any lane.
pub const PHASE: usize = 4;
/// The extra state's locals ([`Op::Swap`]).
pub const EXTRA: usize = 2;
/// The memos' input locals ([`Op::MemoInput`]).
pub const INPUTS: usize = 2;
/// The world's memos ([`Src::Memo`]).
pub const MEMOS: usize = 4;
/// The most reads a read list names.
pub const READS: usize = 4;
/// The lanes the oracle's nodes run in: Build to Props.
const LANES: usize = 5;

/// The cell made for several windows that is a `Latest`.
pub const SEVERAL_LATEST: u8 = 5;
/// The cell that is a one-window `Shared`.
pub const SHARED: u8 = 6;
/// The cell made for several windows that is a `Shared`.
pub const SEVERAL_SHARED: u8 = 7;
/// The windows a several-window cell is made for: the live one and its
/// peers.
const WINDOWS: usize = 3;
/// The peer windows.
pub const PEERS: usize = 2;
/// The inboxes.
pub const INBOXES: usize = 2;
/// Each inbox's capacity.
const INBOX: usize = 64;
/// A push is not drawn into an inbox with fewer than this many places
/// left: the oracle pushes from the UI thread, where a full inbox would
/// wait for ever. A push is at most [`BURST`] events.
const INBOX_ROOM: usize = 16;
/// The most events one push brings.
pub const BURST: u8 = 8;
/// The events the live window ingests a frame, both inboxes together.
pub const INGEST: usize = 3;

/// Steps between FULL frames ([`Op::Full`]).
const FULL_EVERY: u64 = 29;
/// The values drawn: a small range, so equal stores and sets come up.
const VALUES: u64 = 4;
/// The live window's hit index: a parent with more than two children
/// keeps one, and drops it below two.
const HIT_INDEX: HitIndex = HitIndex { above: 2, below: 2 };

/// The events of a push of `count` from `local` and `value`: event `i`
/// sets local `local + i` to `value + i`, both wrapped to their ranges.
fn burst(local: u8, value: u64, count: u8) -> impl Iterator<Item = (u8, u64)> {
    (0..count).map(move |i| ((local + i) % LOCALS as u8, (value + u64::from(i)) % VALUES))
}

/// A window's size: device pixels, and the scale in halves (2 is scale 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Screen {
    /// Across, in device pixels.
    pub width: u32,
    /// Down, in device pixels.
    pub height: u32,
    /// Device pixels per logical unit, times 2.
    pub halves: u8,
}

impl Screen {
    /// [`Env::PANEL`]'s: 3024 by 1964 at scale 2.
    pub const PANEL: Self = Self {
        width: 3024,
        height: 1964,
        halves: 4,
    };

    /// Device pixels per logical unit.
    pub fn scale(self) -> f32 {
        f32::from(self.halves) / 2.0
    }

    /// Every root's constraints: tight to the logical size, on the grid
    /// (as `Phases::set_viewport` makes them).
    fn root(self) -> Constraints {
        let scale = self.scale();
        let size = Size::new(self.width as f32 / scale, self.height as f32 / scale);
        Constraints::tight(snap_size(size, scale))
    }

    const fn viewport(self) -> Viewport {
        Viewport {
            width: self.width,
            height: self.height,
            scale: self.halves as f32 / 2.0,
        }
    }
}

impl Default for Screen {
    fn default() -> Self {
        Self::PANEL
    }
}

/// The screens [`Op::Viewport`] draws: two at scale 1 a pixel apart, the
/// same logical size at 1.5 and 2, and the panel.
const SCREENS: [Screen; 5] = [
    Screen {
        width: 640,
        height: 480,
        halves: 2,
    },
    Screen {
        width: 642,
        height: 480,
        halves: 2,
    },
    Screen {
        width: 960,
        height: 720,
        halves: 3,
    },
    Screen {
        width: 1280,
        height: 960,
        halves: 4,
    },
    Screen::PANEL,
];

/// The widths [`Op::Sidebar`] draws, in logical units: A5's 180 and 189
/// (283.5 device pixels at scale 1.5, so 189.33 on the grid), and others.
pub const SIDEBARS: [u16; 5] = [0, 120, 180, 189, 240];

/// The text leaves' styles, as indexes into [`text_styles`]: wrapping,
/// cut to one line, and two lines tracked tighter.
const WRAP: usize = 0;
const CUT: usize = 1;
const TRACK: usize = 2;

/// The text leaves' styles ([`rules::text`]), in their declared order:
/// wrapping; one line cut by an ellipsis; at most two lines tracked
/// tighter, which cosmic breaks by untracked advances, so a new width can
/// break its lines otherwise at an unchanged size.
fn text_styles() -> [TextStyle; 3] {
    let base = TextStyle::default().font_size(13.0);
    [
        base,
        base.single_line(),
        base.letter_spacing(-0.6).max_lines(2),
    ]
}

/// Both sides' text: IBM Plex Sans alone, so it shapes the same on every
/// machine, with [`text_styles`] declared in order, and their ids.
fn oracle_text() -> &'static (TextConfig, [StyleId; 3]) {
    static TEXT: OnceLock<(TextConfig, [StyleId; 3])> = OnceLock::new();
    TEXT.get_or_init(|| {
        let mut styles = DeclaredStyles::new();
        let ids = text_styles().map(|style| styles.declare(&style));
        let fonts = Arc::new(kui_text::testing::plex_sans());
        (TextConfig::new(fonts, styles), ids)
    })
}

/// A text leaf's text, from its kind and its Measure reads' sum (a leaf
/// with no reads still shows text): none, or 5 to 23 words, a quarter of
/// them broken in the middle by a hard newline, so it is sometimes empty,
/// and at the oracle's widths it mostly wraps or is cut.
struct Words {
    kind: u16,
    sum: u64,
}

impl fmt::Display for Words {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Both `text_at_a_new_width_left_unpainted_is_caught_*` hunts in
        // `tests/incremental.rs` catch their mutant only when these words
        // break lines differently at the widths the seeds draw: a new list
        // must keep both hunts catching it.
        const WORDS: [&str; 8] = [
            "till", "sprout", "folder", "bit", "testing", "depot", "queen", "torch",
        ];
        let seed = self.sum.wrapping_add(u64::from(self.kind));
        let count = match seed % 8 {
            0 => 0,
            n => 3 * n + 2,
        };
        // A quarter of the texts (by other bits than the count's) take a
        // hard newline for their middle word.
        let newline = (seed / 8).is_multiple_of(4);
        for at in 0..count {
            if at > 0 {
                f.write_str(" ")?;
            }
            if newline && at == count / 2 {
                f.write_str("\n")?;
            } else {
                // A stride coprime to the eight words: a text cycles
                // through all of them.
                f.write_str(WORDS[(seed.wrapping_add(at * 3) % 8) as usize])?;
            }
        }
        Ok(())
    }
}

/// The model's own text engine, over [`oracle_text`]'s fonts and styles:
/// it measures a text leaf as the text verb's contract says, apart from
/// the live window's engine and its cache. A clone is a new engine, which
/// shapes the same.
struct ModelText(RefCell<TextEngine>);

impl ModelText {
    /// `text` in the style at `style` ([`text_styles`]) under `c` at
    /// `scale`: the shape at `c`'s max width in whole device pixels (no
    /// width when it is unbounded), over the scale; empty text is one line
    /// of the style high, and no width.
    fn size(&self, text: &str, style: usize, c: Constraints, scale: f32) -> Size {
        let id = oracle_text().1[style];
        let mut engine = self.0.borrow_mut();
        if text.is_empty() {
            let line = engine.line_box(id, scale).expect("a declared style");
            return Size::new(0.0, line.height / scale);
        }
        let px = Self::px(c.max.width, scale);
        let shape = engine.shape(text, id, px, scale).expect("a declared style");
        let size = shape.size();
        Size::new(size.width / scale, size.height / scale)
    }

    /// A max width's whole device pixels at `scale`, `None` when it is
    /// unbounded. The model's widths are on the grid (its constraints are
    /// snapped), so their pixels are whole: restated here, apart from
    /// kui-core's `text_px`.
    fn px(width: f32, scale: f32) -> Option<u32> {
        width.is_finite().then(|| {
            debug_assert_eq!(snap(width, scale), width, "a width on the grid");
            pixels(width, scale) as u32
        })
    }

    /// Whether `text` in the style at `style` under `c` at `scale` wraps:
    /// it is higher than its unbounded shape (a hard newline breaks both).
    fn wraps(&self, text: &str, style: usize, c: Constraints, scale: f32) -> bool {
        let free = Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY));
        self.size(text, style, c, scale).height > self.size(text, style, free, scale).height
    }

    /// Expected glyph records (by semantic [`GlyphKeyBits`], independent of raw
    /// slot indices) and run `(bounds, pad)` for `text` drawn at `[0.0, 0.0]`
    /// with `Align2::LEFT_TOP` at `base` (in root units) with `row` and `paint`.
    #[allow(clippy::too_many_arguments)]
    fn glyphs(
        &self,
        text: &str,
        style: usize,
        c: Constraints,
        scale: f32,
        base: [f32; 2],
        row: RowIndex,
        paint: Paint,
    ) -> (Vec<WantRec>, Option<([f32; 4], f32)>) {
        if text.is_empty() {
            return (Vec::new(), None);
        }
        let id = oracle_text().1[style];
        let px = Self::px(c.max.width, scale);
        let mut engine = self.0.borrow_mut();
        let shape = engine.shape(text, id, px, scale).expect("a declared style");
        let Some([left, top, right, bottom]) = shape.ink() else {
            return (Vec::new(), None);
        };
        let base_x = (base[0] * scale).round() as i32;
        let base_y = (base[1] * scale).round() as i32;
        let bounds = [
            (base_x + left) as f32 / scale,
            (base_y + top) as f32 / scale,
            (base_x + right) as f32 / scale,
            (base_y + bottom) as f32 / scale,
        ];
        let color = paint.word();
        let glyph_flags = paint.apply_flag(0, 0) | flags::SNAP;
        let row_u32 = row.get();
        let records = shape
            .displayed_runs()
            .iter()
            .flat_map(|run| run.located())
            .map(|(key, [gx, gy])| WantRec::Glyph {
                origin: [(base_x + gx) as f32 / scale, (base_y + gy) as f32 / scale],
                key: GlyphKeyBits::from_words(key.to_bits()),
                color,
                row: row_u32,
                flags: glyph_flags,
            })
            .collect();
        (records, Some((bounds, AA_PAD_PX + SNAP_PAD_PX)))
    }
}

impl Default for ModelText {
    fn default() -> Self {
        let (config, _) = oracle_text();
        Self(RefCell::new(
            TextEngine::prepared(&config.fonts, &config.styles).0,
        ))
    }
}

impl Clone for ModelText {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl fmt::Debug for ModelText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ModelText")
    }
}

pub mod portals;

/// The layout both sides follow: the live leaf in its Measure and Place,
/// the model from scratch. A root lays out as a flex row; any other leaf
/// stacks its measured children in a column.
mod rules {
    use kui_core::layout::{
        Align2, AlignSelf, BoxProps, Constraints, Cross, EdgeInsets, Flex, Main, ParentData, Size,
        Stack, StackFit, Wrap,
    };

    /// Whether a column never measures a child of `kind` (a row measures
    /// every child).
    pub(super) const fn hidden(kind: u16) -> bool {
        kind % 8 == 7
    }

    /// Whether a node of `kind` below a root is a sidebar: as wide as the
    /// world's sidebar local, which its Measure reads besides its list.
    pub(super) const fn sidebar(kind: u16) -> bool {
        kind % 8 == 6
    }

    /// Whether a node of `kind` below a root is a two-pass parent: before
    /// it commits a child it asks the child's size at its committed
    /// constraints (rule 4's case) and under [`ask`]'s, and it is as wide as
    /// the widest second answer.
    pub(super) const fn two_pass(kind: u16) -> bool {
        kind % 8 == 5
    }

    /// Whether a node of `kind` below a root is a virtual list: its Build
    /// keeps [`items`] items, first among its children, and its other
    /// children are measured in the [`room`] they leave. Never a [`keyed`]
    /// kind: a keyed parent's reconcile names all its children.
    pub(super) const fn builder(kind: u16) -> bool {
        kind.is_multiple_of(8) && !keyed(kind)
    }

    /// A virtual list item's kind: never drawn for a model node.
    pub(super) const ITEM_KIND: u16 = 1024;

    /// An item's height, and its width under an unbounded width.
    const ITEM: Size = Size::new(30.0, 9.5);

    /// The items a virtual list keeps under its committed constraints `c`:
    /// none before its first commit.
    pub(super) fn items(c: Option<Constraints>) -> u8 {
        c.map_or(0, |c| ((c.max.width / 23.0) as u64 % 5) as u8)
    }

    /// An item's size under `c`: the max width, any other is [`ITEM`]'s.
    pub(super) fn item(c: Constraints) -> Size {
        let width = if c.max.width.is_finite() {
            c.max.width
        } else {
            ITEM.width
        };
        Size::new(width, ITEM.height)
    }

    /// What `items` items leave of `c` for a virtual list's other
    /// children: its max, less their height.
    pub(super) fn room(c: Constraints, items: u8) -> Constraints {
        let height = (c.max.height - f32::from(items) * ITEM.height).max(0.0);
        Constraints::loose(Size::new(c.max.width, height))
    }

    /// A two-pass parent's second question, by its Measure reads' `sum`:
    /// the child's intrinsic width (any width, the parent's height) when
    /// even, its commit's constraints `inner` when odd.
    pub(super) fn ask(c: Constraints, sum: u64, inner: Constraints) -> Constraints {
        if sum.is_multiple_of(2) {
            Constraints::loose(Size::new(f32::INFINITY, c.max.height))
        } else {
            inner
        }
    }

    /// The parent data [`super::Op::Data`] sets, by index. Distinct, so a
    /// new index is new data. Indices `0..5` preserve `kind % 5` flex classes
    /// for wrapping/cut text kinds (`1`, `3`, `10`, `11`); `5..10` exercise
    /// per-child `SelfAlign` overrides (`Start`, `Center`, `End`, `Stretch`,
    /// and a flexing child overriding a stretching row); `10..14` exercise
    /// `F-430` (`shrink(1)`, `shrink(2)`, `BREAK`, and `POSITIONED`).
    pub(super) const DATA: [ParentData; 14] = [
        ParentData::NONE,
        ParentData::flex(1),
        ParentData::flex(2),
        ParentData::loose(1),
        ParentData::loose(3),
        ParentData::align_self(AlignSelf::Start),
        ParentData::align_self(AlignSelf::Center),
        ParentData::align_self(AlignSelf::End),
        ParentData::align_self(AlignSelf::Stretch),
        ParentData::flex(1).with_align_self(AlignSelf::Center),
        ParentData::shrink(1),
        ParentData::shrink(2),
        ParentData::line_break(),
        ParentData::positioned(),
    ];

    /// A node's parent data at mount, as an index into [`DATA`]: none for
    /// a sidebar, `POSITIONED` for `kind == 12` (ignored by `Flex`/`Wrap`,
    /// exercised on `Stack` roots), otherwise `kind % 10`.
    pub(super) const fn data(kind: u16) -> u8 {
        if sidebar(kind) {
            0
        } else if kind == 12 {
            13
        } else {
            (kind % 10) as u8
        }
    }

    /// The node-level [`BoxProps`] [`super::Op::Box`] sets, by index. Distinct,
    /// so a new index is a new box (`0` = `BoxProps::NONE`, removing the box).
    /// `0..8` cover size bounds and aspect ratio; `8..12` cover `F-430`
    /// positioned insets (single/negative/opposite, inset-only and combined with `min`).
    pub(super) const BOXES: [BoxProps; 12] = [
        BoxProps::NONE,
        BoxProps::width(110.0),
        BoxProps::width(240.0),
        BoxProps::height(44.0),
        BoxProps::fixed(Size::new(140.0, 36.0)),
        BoxProps::min_size(Size::new(60.0, 20.0)).with_max_size(Size::new(180.0, 90.0)),
        BoxProps::max_size(Size::new(95.5, 64.5)),
        BoxProps::aspect(2.0),
        BoxProps::NONE.with_left(12.0).with_top(8.0),
        BoxProps::NONE.with_right(-4.0).with_top(-4.0),
        BoxProps::NONE
            .with_left(14.0)
            .with_right(14.0)
            .with_bottom(6.0),
        BoxProps::min_size(Size::new(50.0, 20.0))
            .with_left(10.0)
            .with_right(10.0)
            .with_top(6.0)
            .with_bottom(6.0),
    ];

    /// Which container a root of `kind` lays out as: `0..8` `Flex`, `8..10` `Wrap`, `10..12` `Stack`.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum RootKind {
        Flex,
        Wrap,
        Stack,
    }

    /// Root container kind by `kind % 5`: `0..3` `Flex` (10/16), `3` `Wrap` (3/16), `4` `Stack` (3/16).
    pub(super) const fn root_kind(kind: u16) -> RootKind {
        match kind % 5 {
            0..3 => RootKind::Flex,
            3 => RootKind::Wrap,
            _ => RootKind::Stack,
        }
    }

    /// A root of `kind`'s wrap container.
    pub(super) fn wrap(kind: u16) -> Wrap {
        let cross = [Cross::Start, Cross::End, Cross::Center, Cross::Start];
        let pads = [
            EdgeInsets::ZERO,
            EdgeInsets::symmetric(3.5, 2.0),
            EdgeInsets {
                left: 4.0,
                top: 1.5,
                right: 2.5,
                bottom: 3.0,
            },
        ];
        Wrap::row()
            .cross(cross[usize::from(kind % 4)])
            .gap([0.0, 1.3, 4.0][usize::from(kind % 3)])
            .line_gap([0.0, 2.5, 5.0][usize::from((kind / 3) % 3)])
            .padding(pads[usize::from((kind / 4) % 3)])
    }

    /// A root of `kind`'s stack container.
    pub(super) fn stack_box(kind: u16) -> Stack {
        let fits = [StackFit::Loose, StackFit::Expand];
        let pads = [
            EdgeInsets::ZERO,
            EdgeInsets::symmetric(3.5, 2.0),
            EdgeInsets {
                left: 4.0,
                top: 1.5,
                right: 2.5,
                bottom: 3.0,
            },
        ];
        Stack::new()
            .fit(fits[usize::from(kind % 2)])
            .padding(pads[usize::from((kind / 4) % 3)])
    }

    /// A stack root's default alignment, by its Place reads' `sum`.
    pub(super) const fn stack_align(sum: u64) -> Align2 {
        const ALIGNS: [Align2; 9] = [
            Align2::LEFT_TOP,
            Align2::CENTER_TOP,
            Align2::RIGHT_TOP,
            Align2::LEFT_CENTER,
            Align2::CENTER_CENTER,
            Align2::RIGHT_CENTER,
            Align2::LEFT_BOTTOM,
            Align2::CENTER_BOTTOM,
            Align2::RIGHT_BOTTOM,
        ];
        ALIGNS[(sum % 9) as usize]
    }

    /// A root of `kind`'s row: its cross alignment by `kind % 4`, its gap
    /// by `kind % 3`, and its padding by `(kind / 4) % 3` (off the grid at
    /// 1.5 and 2 on purpose).
    pub(super) fn row(kind: u16) -> Flex {
        let cross = [Cross::Start, Cross::End, Cross::Center, Cross::Stretch];
        let pads = [
            EdgeInsets::ZERO,
            EdgeInsets::symmetric(3.5, 2.0),
            EdgeInsets {
                left: 4.0,
                top: 1.5,
                right: 2.5,
                bottom: 3.0,
            },
        ];
        Flex::row()
            .cross(cross[usize::from(kind % 4)])
            .gap([0.0, 1.3, 4.0][usize::from(kind % 3)])
            .padding(pads[usize::from((kind / 4) % 3)])
    }

    /// Resolve a row child's effective cross alignment from `ParentData::align`.
    pub(super) const fn child_cross(container: Cross, data: ParentData) -> Cross {
        match data.align.y() {
            AlignSelf::Auto => container,
            AlignSelf::Start => Cross::Start,
            AlignSelf::Center => Cross::Center,
            AlignSelf::End => Cross::End,
            AlignSelf::Stretch => Cross::Stretch,
            AlignSelf::Baseline => Cross::Baseline,
        }
    }

    /// A row's main alignment, by its Place reads' `sum`.
    pub(super) const fn main(sum: u64) -> Main {
        const MAIN: [Main; 6] = [
            Main::Start,
            Main::End,
            Main::Center,
            Main::SpaceBetween,
            Main::SpaceAround,
            Main::SpaceEvenly,
        ];
        MAIN[(sum % 6) as usize]
    }

    /// The constraints a child of `kind` is measured under, in its
    /// parent's `c`, by `kind % 4`: the parent's max loosened; its width,
    /// any height; a little narrower; a tight row half as wide. Each
    /// depends on `c` alone. Under an unbounded width (a row's child that
    /// is not flex) the second is the loose max and the last 40 wide, so
    /// every min stays finite.
    pub(super) fn inner(kind: u16, c: Constraints) -> Constraints {
        let width = c.max.width;
        let finite = width.is_finite();
        match kind % 4 {
            0 => Constraints::loose(c.max),
            1 if finite => Constraints {
                min: Size::new(width, 0.0),
                max: Size::new(width, f32::INFINITY),
            },
            1 => Constraints::loose(c.max),
            2 => Constraints::loose(Size::new((width - 3.3).max(0.0), c.max.height)),
            _ => Constraints::tight(Size::new(if finite { width * 0.5 } else { 40.0 }, 12.25)),
        }
    }

    /// `children` with one more child of `size` stacked below.
    pub(super) fn stack(children: Size, size: Size) -> Size {
        Size::new(
            children.width.max(size.width),
            children.height + size.height,
        )
    }

    /// The size a node of `kind` measures under `c`, before the runner
    /// fits it: a sidebar is `sidebar` wide (the world's sidebar local), a
    /// kind 0 mod 3 fills the width, any other is as wide as its widest
    /// child or its Measure reads' `sum` asks; it is as tall as its
    /// children and a little more, by `sum`. Off the grid on purpose: the
    /// runner rounds it.
    pub(super) fn size(
        kind: u16,
        c: Constraints,
        sum: u64,
        sidebar: Option<u64>,
        children: Size,
    ) -> Size {
        let width = if let Some(width) = sidebar {
            width as f32
        } else if kind.is_multiple_of(3) && c.max.width.is_finite() {
            c.max.width
        } else {
            children.width.max((sum % 5) as f32 * 2.5 + 1.3)
        };
        Size::new(width, children.height + (sum % 7) as f32 * 1.25 + 0.4)
    }

    /// The style a node of `kind` below a root shows its text in, as an
    /// index into [`super::text_styles`], or none: kinds 1, 2, 3, 9, 10
    /// and 11 show text, each style where its effect reaches the rect.
    /// Wrapping on 1 and 3, both flex children of a root (so the width a
    /// sidebar leaves sets their lines), and 1 any height in a column; the
    /// cut on 10, loose in a column (a narrower width shows the cut), and
    /// 11 once `Op::Data` makes it a loose flex child of a root; the
    /// tracked two lines on 2, loose in a column, and 9, any
    /// height. The text is [`super::Words`] of the kind and the Measure
    /// reads' sum, measured under the node's constraints and stacked below
    /// its children.
    pub(super) const fn text(kind: u16) -> Option<usize> {
        match kind {
            1 | 3 => Some(super::WRAP),
            10 | 11 => Some(super::CUT),
            2 | 9 => Some(super::TRACK),
            _ => None,
        }
    }

    /// Whether a node of `kind` keeps its children by a keyed reconcile:
    /// the live root names them through `BuildCx::children_of`, each bound
    /// to props its lanes may read ([`super::Src::Props`]).
    pub(super) const fn keyed(kind: u16) -> bool {
        kind % 5 == 4
    }

    /// The first child's top, by the Place reads' `sum`.
    pub(super) fn top(sum: u64) -> f32 {
        (sum % 3) as f32 * 0.5
    }

    /// A child's left in a node `width` across: centred when the node's
    /// `kind` is odd, at 0 otherwise.
    pub(super) fn left(kind: u16, width: f32, child: f32) -> f32 {
        if kind % 2 == 1 {
            (width - child) * 0.5
        } else {
            0.0
        }
    }
}

/// The keys `due` lists in `lane`, taken out of it.
fn take_lane(due: &mut BTreeSet<(Key, u8)>, lane: u8) -> Vec<Key> {
    let keys = due
        .iter()
        .filter(|&&(_, at)| at == lane)
        .map(|&(key, _)| key)
        .collect();
    due.retain(|&(_, at)| at != lane);
    keys
}

/// The Builds a node may run in a frame: one a round, and one more when
/// its layout changed (kui-core's bound, F-132).
const BUILDS: u8 = 2;

/// The sum of `reads` in `values`, for a node bound to `props`, wrapping.
fn sum(reads: &[Src], values: &Values, props: u64) -> u64 {
    reads
        .iter()
        .fold(0_u64, |sum, &src| sum.wrapping_add(values.read(src, props)))
}

/// `list` reordered by `how` mod 4: reversed, rotated by one, its ends
/// swapped, or its middle moved to the front. Both sides reorder alike.
fn reorder<T>(list: &mut [T], how: u8) {
    let len = list.len();
    if len < 2 {
        return;
    }
    match how % 4 {
        0 => list.reverse(),
        1 => list.rotate_left(1),
        2 => list.swap(0, len - 1),
        _ => list[..=len / 2].rotate_right(1),
    }
}

/// The model's own split of `free` device pixels by `weights`: each slot
/// its share rounded down, then one more pixel each to the largest
/// remainders, ties to the earlier slot, by sorting (not
/// the product's `Shares`, which it judges).
fn split(free: u64, weights: &[u64]) -> Vec<u64> {
    let total: u64 = weights.iter().sum();
    if total == 0 {
        return vec![0; weights.len()];
    }
    let mut shares: Vec<u64> = weights
        .iter()
        .map(|&weight| free * weight / total)
        .collect();
    let extra = free - shares.iter().sum::<u64>();
    let mut order: Vec<usize> = (0..weights.len()).filter(|&at| weights[at] > 0).collect();
    order.sort_by_key(|&at| (Reverse(free * weights[at] % total), at));
    for &at in order.iter().take(extra as usize) {
        shares[at] += 1;
    }
    shares
}

/// `value`, on the grid of `scale`, in whole device pixels (the model's
/// lengths are finite and not negative).
fn pixels(value: f32, scale: f32) -> u64 {
    (value * scale).round() as u64
}

/// Signed whole device pixels for positioned insets.
fn signed_pixels(value: f32, scale: f32) -> i64 {
    (value * scale).round() as i64
}

/// Space before each of `count` items under `dist` with `free` spare pixels.
fn main_before(dist: Main, free: u64, count: usize) -> Vec<u64> {
    let mut before = vec![0; count];
    if count == 0 {
        return before;
    }
    match dist {
        Main::Start => {}
        Main::End => before[0] = free,
        Main::Center => before[0] = free - free / 2,
        Main::SpaceBetween => before[1..].copy_from_slice(&split(free, &vec![1; count - 1])),
        Main::SpaceAround => {
            let mut weights = vec![2; count + 1];
            (weights[0], weights[count]) = (1, 1);
            before.copy_from_slice(&split(free, &weights)[..count]);
        }
        Main::SpaceEvenly => before.copy_from_slice(&split(free, &vec![1; count + 1])[..count]),
    }
    before
}

const fn stack_lead(align: Align, free: u64) -> u64 {
    match align {
        Align::Min => 0,
        Align::Center => free - free / 2,
        Align::Max => free,
    }
}

const fn stack_resolve_align(default: Align, self_align: AlignSelf) -> Align {
    match self_align {
        AlignSelf::Auto => default,
        AlignSelf::Start | AlignSelf::Stretch | AlignSelf::Baseline => Align::Min,
        AlignSelf::Center => Align::Center,
        AlignSelf::End => Align::Max,
    }
}

const fn stack_stretches(fit: StackFit, self_align: AlignSelf) -> bool {
    match self_align {
        AlignSelf::Stretch => true,
        AlignSelf::Auto => matches!(fit, StackFit::Expand),
        AlignSelf::Start | AlignSelf::Center | AlignSelf::End | AlignSelf::Baseline => false,
    }
}

/// A source a node reads.
/// One thing a painting leaf draws, in its local points.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stroke {
    Rect([f32; 4], Paint),
    Line([f32; 2], [f32; 2], f32, Paint),
}

/// What a painting leaf draws from its Paint reads' sum and its size: as
/// many rects as `(sum + 1) % 4`, and a line when bit 2 of `sum` is set, in
/// palette slots `sum` picks. A sum of 3 mod 8 draws nothing, so the
/// segment is removed.
fn strokes(sum: u64, size: Size) -> impl Iterator<Item = Stroke> {
    let slot = ((sum >> 3) & 0xff) as u16;
    let (w, h) = (size.width.min(64.0), size.height.min(64.0));
    let rects = (0..sum.wrapping_add(1) % 4).map(move |k| {
        let paint = Paint::slot(slot + k as u16);
        let k = k as f32;
        Stroke::Rect([k, 0.5 * k, w + k, h + 1.0], paint)
    });
    let line = (sum & 4 != 0).then(|| Stroke::Line([0.0, 0.0], [w, h], 1.0, Paint::slot(slot)));
    rects.chain(line)
}

/// `strokes` as `PaintCx` records them at `base` (in the root's units)
/// with `row`: rects as snapped quads, lines as snapped lines.
fn records(strokes: &[Stroke], [x, y]: [f32; 2], row: RowIndex) -> Vec<Rec> {
    strokes
        .iter()
        .map(|&stroke| match stroke {
            Stroke::Rect([x0, y0, x1, y1], paint) => drawn::rec(
                &QuadRec::new([x0 + x, y0 + y, x1 + x, y1 + y], paint, row)
                    .with_common_flags(flags::SNAP),
            ),
            Stroke::Line(a, b, width, paint) => drawn::rec(
                &LineRec::new(
                    [a[0] + x, a[1] + y],
                    [b[0] + x, b[1] + y],
                    width,
                    paint,
                    row,
                )
                .with_common_flags(flags::SNAP),
            ),
        })
        .collect()
}

/// [`Op::Palette`]'s entries: `count` greys from `seed`.
fn palette_entries(count: u8, seed: u8) -> Vec<PaletteEntry> {
    (0..count)
        .map(|k| {
            let grey = f32::from(seed.wrapping_add(k)) / 255.0;
            PaletteEntry {
                rgba: [grey, grey, grey, 1.0],
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Src {
    /// An off-thread cell.
    Cell(u8),
    /// A local, written by lease or ingest.
    Local(u8),
    /// A phase local.
    Phase(u8),
    /// A local of the extra state, read through the pointer local.
    Extra(u8),
    /// The sidebar local ([`Op::Sidebar`]), which every sidebar's Measure
    /// reads before its list.
    Sidebar,
    /// The node's props, which only a keyed parent's child has: a read
    /// records no edge, and an unequal rebind re-runs the lanes that read
    /// them.
    Props,
    /// A memos' input local, written by [`Op::MemoInput`].
    Input(u8),
    /// One of the world's memos ([`Values::memo`]).
    Memo(u8),
    /// The extra state's memo, read through the pointer local: its locals'
    /// sum mod 2.
    ExtraMemo,
}

/// A read's name on both sides: a source, the extra state's pointer, or
/// an id the live window gave no source the world has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Name {
    /// A source.
    Src(Src),
    /// The local holding the extra state's id.
    Pointer,
    /// An id no source of the world has now.
    Unknown(u32),
}

impl Src {
    /// The names a read of this source records, in order: an extra local
    /// is read through the pointer, and the props record none.
    fn names(self) -> impl Iterator<Item = Name> {
        let pointer = matches!(self, Self::Extra(_) | Self::ExtraMemo).then_some(Name::Pointer);
        let own = (self != Self::Props).then_some(Name::Src(self));
        pointer.into_iter().chain(own)
    }
}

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
    /// Store `value` in cell `cell`, as a feed thread does (an equal value
    /// is no store).
    Store {
        /// The cell.
        cell: u8,
        /// Its value.
        value: u64,
    },
    /// Set local `local` to `value` through a lease (an equal value marks
    /// nothing).
    Set {
        /// The local.
        local: u8,
        /// Its value.
        value: u64,
    },
    /// Push into inbox `inbox` a burst of `count` events that ingests
    /// apply, within the budget: the first sets local `local` to `value`,
    /// each next one the next local to the next value.
    Push {
        /// The inbox.
        inbox: u8,
        /// The first event's local.
        local: u8,
        /// Its value.
        value: u64,
        /// The events, 1 to [`BURST`].
        count: u8,
    },
    /// Peer window `peer` takes a slot of several-window cell `cell`, or
    /// drops the one it holds. The live window sees nothing of it.
    Peer {
        /// The peer.
        peer: u8,
        /// The cell: [`SEVERAL_LATEST`] or [`SEVERAL_SHARED`].
        cell: u8,
    },
    /// Remove the extra state and insert another holding `values`, its
    /// locals taking the freed ids; the pointer local names the new one.
    Swap {
        /// The new state's locals' values.
        values: [u64; EXTRA],
    },
    /// From now on `key` reads `srcs[..len]` in lane `lane`, which runs.
    Reads {
        /// The node.
        key: Key,
        /// Its lane (Build to Props).
        lane: u8,
        /// The reads, in order.
        srcs: [Src; READS],
        /// How many.
        len: u8,
    },
    /// `key`'s runs in `lane` (Build to Paint) set phase local `cell` to
    /// one more than the sum they read; the cell's earlier writer, and the
    /// cell `key` wrote before, are let go.
    PhaseWrite {
        /// The node.
        key: Key,
        /// Its lane.
        lane: u8,
        /// The phase local.
        cell: u8,
    },
    /// `key`'s next `frames` Builds each mark its own Build again, which a
    /// node that built this frame defers to the next (F-153).
    Spin {
        /// The node.
        key: Key,
        /// The Builds that mark it again.
        frames: u8,
    },
    /// Lay the window out in `width` by `height` device pixels at
    /// `halves / 2` device pixels per logical unit, from the next frame.
    Viewport {
        /// Across, in device pixels.
        width: u32,
        /// Down, in device pixels.
        height: u32,
        /// The scale, times 2.
        halves: u8,
    },
    /// Set the sidebar local, through a lease, to `width` logical units
    /// (an equal value marks nothing).
    Sidebar {
        /// One of [`SIDEBARS`].
        width: u16,
    },
    /// Give `key` parent data `data` (an index into the rules' table):
    /// new data runs its parent's Measure and Place.
    Data {
        /// The node.
        key: Key,
        /// The data's index.
        data: u8,
    },
    /// Give `key` node-level [`kui_core::layout::BoxProps`] `boxp` (an index
    /// into `rules::BOXES`; `0` removes the box): a change runs `key`'s Measure.
    Box {
        /// The node.
        key: Key,
        /// The box's index.
        boxp: u8,
    },
    /// Bind keyed child `key` to `props`: its parent's reconcile names it
    /// again. Equal props re-run nothing; unequal ones re-run the lanes
    /// that read them.
    Rebind {
        /// The keyed parent's child.
        key: Key,
        /// Its new props.
        props: u64,
    },
    /// Reorder keyed parent `parent`'s children by `how` mod 4 (reversed,
    /// rotated by one, its ends swapped, or its middle moved to the
    /// front): its reconcile names them in the new order.
    Reorder {
        /// The keyed parent.
        parent: Key,
        /// How, mod 4.
        how: u8,
    },
    /// Fire an `Action` whose reducer sets local `local` to `value`,
    /// through a lease: what [`Op::Set`] does, by way of the action.
    Fire {
        /// The local.
        local: u8,
        /// Its value.
        value: u64,
    },
    /// Set memo input `input` to `value` through a lease (an equal value
    /// marks nothing): the memos over it are flagged, and their readers run
    /// only if a memo's value changed.
    MemoInput {
        /// The input local.
        input: u8,
        /// Its value.
        value: u64,
    },
    /// Make the next frame FULL, as a renderer's resync does: it replays
    /// the painter's store and writes every node's props again. Not drawn:
    /// every 29th step has one.
    Full,
    /// Set `count` palette slots from `first` through a lease, to greys
    /// from `seed`.
    Palette {
        /// The first slot.
        first: u16,
        /// The slots, 1 to 4.
        count: u8,
        /// The first grey.
        seed: u8,
    },
    /// Edit owner `owner`'s pop-up list ([`portals`]): its Build names the
    /// list again.
    Portal {
        /// The owner.
        owner: Key,
        /// The edit.
        edit: portals::Edit,
    },
    /// Write `value` into pane `pane`'s owned state through a lease, which
    /// wakes the window: a new value builds the pane, an equal one nothing.
    Owned {
        /// The pane.
        pane: Key,
        /// Its value.
        value: u8,
    },
}

impl Op {
    /// Whether the live side applies it in its root's Build (the rest are
    /// stores, lease writes, events, peers' and resizes, at once).
    pub const fn is_structure(&self) -> bool {
        !matches!(
            self,
            Self::Store { .. }
                | Self::Set { .. }
                | Self::Push { .. }
                | Self::Peer { .. }
                | Self::Swap { .. }
                | Self::Viewport { .. }
                | Self::Sidebar { .. }
                | Self::Fire { .. }
                | Self::MemoInput { .. }
                | Self::Palette { .. }
                | Self::Owned { .. }
                | Self::Full
        )
    }

    /// The op's kind, for counts.
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Mount { .. } => "mount",
            Self::Unmount { .. } => "unmount",
            Self::Move { .. } => "move",
            Self::Flags { .. } => "flags",
            Self::Reserve { .. } => "reserve",
            Self::Rows { .. } => "rows",
            Self::Store { .. } => "store",
            Self::Set { .. } => "set",
            Self::Push { .. } => "push",
            Self::Peer { .. } => "peer",
            Self::Swap { .. } => "swap",
            Self::Reads { .. } => "reads",
            Self::PhaseWrite { .. } => "phase write",
            Self::Spin { .. } => "spin",
            Self::Viewport { .. } => "viewport",
            Self::Sidebar { .. } => "sidebar",
            Self::Data { .. } => "data",
            Self::Box { .. } => "box",
            Self::Rebind { .. } => "rebind",
            Self::Reorder { .. } => "reorder",
            Self::Fire { .. } => "fire",
            Self::MemoInput { .. } => "memo input",
            Self::Palette { .. } => "palette",
            Self::Full => "full",
            Self::Portal { .. } => "portal",
            Self::Owned { .. } => "owned",
        }
    }

    /// Apply the op to the model; an unmount appends the keys it removed
    /// to `removed`, children first.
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
            Self::Store { cell, value } => side.store(cell, value),
            Self::Set { local, value } => side.set(local, value),
            Self::Push {
                inbox,
                local,
                value,
                count,
            } => {
                for (local, value) in burst(local, value, count) {
                    side.push(inbox, local, value);
                }
            }
            Self::Peer { peer, cell } => side.peer(peer, cell),
            Self::Swap { values } => side.swap(values),
            Self::Reads {
                key,
                lane,
                srcs,
                len,
            } => side.reads(key, lane, &srcs[..len as usize]),
            Self::PhaseWrite { key, lane, cell } => side.phase_write(key, lane, cell),
            Self::Spin { key, frames } => side.spin(key, frames),
            Self::Viewport {
                width,
                height,
                halves,
            } => side.viewport(Screen {
                width,
                height,
                halves,
            }),
            Self::Sidebar { width } => side.sidebar(width),
            Self::Data { key, data } => side.data(key, data),
            Self::Box { key, boxp } => side.box_props(key, boxp),
            Self::Rebind { key, props } => side.rebind(key, props),
            Self::Reorder { parent, how } => side.reorder(parent, how),
            Self::Fire { local, value } => side.fire(local, value),
            Self::MemoInput { input, value } => side.memo_input(input, value),
            Self::Palette { first, count, seed } => {
                side.palette(first, &palette_entries(count, seed));
            }
            Self::Full => side.full(),
            Self::Portal { owner, edit } => side.portal(owner, edit),
            Self::Owned { pane, value } => side.owned(pane, value),
        }
    }
}

/// What an op does to the model. A new kind of state is one more verb.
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
    /// Store `value` in cell `cell`.
    fn store(&mut self, cell: u8, value: u64);
    /// Set local `local` to `value`.
    fn set(&mut self, local: u8, value: u64);
    /// Queue in inbox `inbox` an event setting local `local` to `value`.
    fn push(&mut self, inbox: u8, local: u8, value: u64);
    /// Peer `peer` takes or drops its slot of cell `cell`.
    fn peer(&mut self, peer: u8, cell: u8);
    /// Replace the extra state with one holding `values`.
    fn swap(&mut self, values: [u64; EXTRA]);
    /// `key` reads `srcs` in `lane` from now on.
    fn reads(&mut self, key: Key, lane: u8, srcs: &[Src]);
    /// `key` writes phase local `cell` in `lane`.
    fn phase_write(&mut self, key: Key, lane: u8, cell: u8);
    /// `key`'s next `frames` Builds mark its Build again.
    fn spin(&mut self, key: Key, frames: u8);
    /// Lay out in `screen` from the next frame.
    fn viewport(&mut self, screen: Screen);
    /// Set the sidebar local to `width`.
    fn sidebar(&mut self, width: u16);
    /// Give `key` parent data `data`.
    fn data(&mut self, key: Key, data: u8);
    /// Give `key` node-level box props `boxp`.
    fn box_props(&mut self, key: Key, boxp: u8);
    /// Bind keyed child `key` to `props`.
    fn rebind(&mut self, key: Key, props: u64);
    /// Reorder keyed parent `parent`'s children by `how`.
    fn reorder(&mut self, parent: Key, how: u8);
    /// An action sets local `local` to `value`.
    fn fire(&mut self, local: u8, value: u64);
    /// Set memo input `input` to `value`.
    fn memo_input(&mut self, input: u8, value: u64);
    /// Set palette slots from `first`.
    fn palette(&mut self, first: u16, entries: &[PaletteEntry]);
    /// Make the next frame FULL.
    fn full(&mut self);
    /// Edit owner `owner`'s pop-up list.
    fn portal(&mut self, owner: Key, edit: portals::Edit);
    /// Write `value` into pane `pane`'s owned state.
    fn owned(&mut self, pane: Key, value: u8);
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
    /// Whether it holds an origin row.
    pub origin: bool,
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

/// The world's values: every cell, local, phase local and extra local.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Values {
    /// The cells'.
    pub cells: [u64; CELLS],
    /// The locals'.
    pub locals: [u64; LOCALS],
    /// The phase locals'.
    pub phase: [u64; PHASE],
    /// The extra state's locals'.
    pub extra: [u64; EXTRA],
    /// The sidebar local's.
    pub sidebar: u64,
    /// The memos' input locals'.
    pub inputs: [u64; INPUTS],
}

impl Values {
    /// `src`'s value, for a node bound to `props`.
    fn read(&self, src: Src, props: u64) -> u64 {
        match src {
            Src::Cell(k) => self.cells[k as usize],
            Src::Local(k) => self.locals[k as usize],
            Src::Phase(k) => self.phase[k as usize],
            Src::Extra(k) => self.extra[k as usize],
            Src::Sidebar => self.sidebar,
            Src::Props => props,
            Src::Input(k) => self.inputs[k as usize],
            Src::Memo(m) => self.memo(m),
            Src::ExtraMemo => self.extra_memo(),
        }
    }

    /// The world's memo `m`, as the live one computes it: input 0 mod 2;
    /// cell 1 and input 1 mod 3; memos 0 and 1 mod 2 (a chain); phase
    /// local 0 mod 3. Coarse, so an input's change often leaves it equal.
    pub const fn memo(&self, m: u8) -> u64 {
        match m {
            0 => self.inputs[0] % 2,
            1 => (self.cells[1] + self.inputs[1]) % 3,
            2 => (self.memo(0) + self.memo(1)) % 2,
            _ => self.phase[0] % 3,
        }
    }

    /// The extra state's memo: its locals' sum mod 2.
    pub const fn extra_memo(&self) -> u64 {
        (self.extra[0] + self.extra[1]) % 2
    }

    /// The world's `src`; the props are a node's, not the world's.
    fn get_mut(&mut self, src: Src) -> &mut u64 {
        match src {
            Src::Cell(k) => &mut self.cells[k as usize],
            Src::Local(k) => &mut self.locals[k as usize],
            Src::Phase(k) => &mut self.phase[k as usize],
            Src::Extra(k) => &mut self.extra[k as usize],
            Src::Sidebar => &mut self.sidebar,
            Src::Input(k) => &mut self.inputs[k as usize],
            Src::Props => panic!("the props are a node's"),
            Src::Memo(_) | Src::ExtraMemo => panic!("a memo's value is derived"),
        }
    }
}

/// A node of the spec model.
#[derive(Debug, Clone)]
struct Node {
    parent: Option<Key>,
    children: Vec<Key>,
    depth: u16,
    /// Its spec, with the flags as the mount fixes them (as
    /// [`Reference::mount_flags`] derives them).
    spec: MountSpec,
    /// Its read list in each lane.
    reads: [Vec<Src>; LANES],
    /// The lane and phase local it writes.
    write: Option<(u8, u8)>,
    /// Its Builds still to mark its Build again ([`Op::Spin`]).
    spin: u8,
    /// It or an ancestor below its root is of a kind its column parent
    /// never measures ([`rules::hidden`]): it is never measured.
    hidden: bool,
    /// Its parent is keyed ([`rules::keyed`]): it has props.
    keyed: bool,
    /// Its props: 0 from its mount until a rebind.
    props: u64,
    /// Its parent data, as an index into [`rules::DATA`].
    data: u8,
    /// Its node-level box props, as an index into [`rules::BOXES`] (`0`: none).
    boxp: u8,
    /// A virtual list's items, as its last Build kept them.
    items: u8,
    /// A two-pass parent's Measure reads as its last run logged them: its
    /// own, then those its dry queries charged to it, immediate repeats
    /// collapsed.
    charged: Vec<Name>,
}

impl Node {
    /// Whether its Measure reads the sidebar local: a measured sidebar
    /// below a root.
    const fn reads_sidebar(&self) -> bool {
        rules::sidebar(self.spec.kind.get()) && self.parent.is_some() && !self.hidden
    }

    /// Whether it is a two-pass parent ([`rules::two_pass`]).
    const fn two_pass(&self) -> bool {
        rules::two_pass(self.spec.kind.get()) && self.parent.is_some()
    }

    /// Whether it is a virtual list ([`rules::builder`]).
    const fn builder(&self) -> bool {
        rules::builder(self.spec.kind.get()) && self.parent.is_some()
    }

    /// The style its text shows in, if it is a text leaf below a root
    /// ([`rules::text`]).
    const fn text(&self) -> Option<usize> {
        match self.parent {
            Some(_) => rules::text(self.spec.kind.get()),
            None => None,
        }
    }
}

/// Whether `node` runs `lane`: every lane but Paint, and Paint only when
/// it declared a segment, as kui-core runs it (a node with none draws
/// nothing, so a mark of its Paint is dropped).
const fn paints_lane(node: &Node, lane: u8) -> bool {
    lane != PAINT || node.spec.flags.contains(NodeFlags::PAINTS)
}

/// What the layout lays out: a model node, or item `.1` of virtual list
/// `.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Id {
    Node(Key),
    Item(Key, u8),
}

/// The commit run a dry run's reads are charged to, and its log's level.
#[derive(Debug, Clone, Copy)]
struct Charge {
    node: Key,
    level: usize,
}

/// A layout entry in the runner's model, as kui-core keeps it.
#[derive(Debug, Clone, Copy, Default)]
struct Entry {
    committed: Option<Constraints>,
    /// Inner constraints of the last commit (after applying `BoxProps`).
    inner: Option<Constraints>,
    /// A box was removed since the last commit run while that commit ran
    /// under other inner constraints (kept across a re-add).
    rebox: bool,
    size: Size,
    /// The outermost run that last committed it.
    run: u32,
    /// A dry run measured it since a Measure mark last walked past it.
    dry_used: bool,
    /// A dry answer: its constraints and size, and the run and charge
    /// that asked.
    spare: Option<(Constraints, Size, u32, Key)>,
    /// A dry query its committed entry answered: the run and charge.
    stamp: Option<(u32, Charge)>,
    /// Its Build read its constraints since its last request (F-132).
    reads_c: bool,
}

/// The runner's model: kui-core's Measure runner and dry queries (design
/// §4 and §8) over the model's tree, by its rules, to name the runs, dry
/// runs and requests the live window makes. Its sizes must equal the
/// fresh layout's after each pass (`faults` otherwise).
#[derive(Debug, Clone, Default)]
struct Runner {
    entries: HashMap<Id, Entry>,
    /// The outermost run's number.
    run: u32,
    /// Each run level's log.
    logs: Vec<Vec<Name>>,
    /// This pass misses every hit (the first pass after a scale change).
    all_miss: bool,
    scale: f32,
    /// This frame's nodes committed by a run, with their size at its
    /// start (`None`: uncommitted).
    touched: BTreeMap<Id, Option<Size>>,
    /// This frame's text leaves a run committed at another max width than
    /// the commit before, or with none before: kui-core's repaint flag,
    /// taken with the resized marks, runs their Paint at an unchanged size.
    repaint: BTreeSet<Key>,
    /// This pass's commit runs and dry runs of model nodes.
    commits: Vec<Key>,
    dried: BTreeSet<Key>,
    /// Virtual lists committed under new constraints since their Build.
    requests: Vec<Key>,
    /// This pass's two-pass parents' logs, in run order (a parent that
    /// runs twice may write its edges twice).
    charged: Vec<(Key, Vec<Name>)>,
    /// This step's dry runs, late ones among them.
    dry_runs: u64,
    late: u64,
    faults: Vec<String>,
}

impl Runner {
    fn get(&self, id: Id) -> Entry {
        self.entries.get(&id).copied().unwrap_or_default()
    }

    fn entry(&mut self, id: Id) -> &mut Entry {
        self.entries.entry(id).or_default()
    }

    /// Whether `id`'s committed entry may answer: no pass-wide miss, and
    /// committed (every node a run asks about is clean: deeper first).
    fn eligible(&self, id: Id) -> bool {
        !self.all_miss && self.get(id).committed.is_some()
    }

    /// A Measure mark on `key`, walking up while a dry run measured the
    /// node (rule 2).
    fn mark(&mut self, model: &Reference, key: Key, listed: &mut BTreeSet<(Reverse<u16>, Key)>) {
        let mut at = key;
        listed.insert((Reverse(model.node(at).depth), at));
        while let Some(entry) = self.entries.get_mut(&Id::Node(at))
            && std::mem::take(&mut entry.dry_used)
            && let Some(parent) = model.node(at).parent
        {
            listed.insert((Reverse(model.node(parent).depth), parent));
            at = parent;
        }
    }

    /// The Measure pass over `listed`: deepest first, each run in place
    /// under its committed constraints (a root under the viewport's), a
    /// never-committed node left to its parent and, missing every hit,
    /// every node but the roots; a new size marks the parent.
    fn pass(&mut self, model: &Reference, mut listed: BTreeSet<(Reverse<u16>, Key)>) {
        while let Some((_, key)) = listed.pop_first() {
            let parent = model.node(key).parent;
            let entry = self.get(Id::Node(key));
            let c = match (parent, entry.committed) {
                (None, _) => model.screen.root(),
                (Some(_), _) if self.all_miss => continue,
                (Some(_), Some(c)) => c,
                (Some(_), None) => continue,
            };
            self.run += 1;
            let size = self.run_node(model, 0, Id::Node(key), c);
            if let Some(parent) = parent
                && size != entry.size
            {
                self.mark(model, parent, &mut listed);
            }
        }
    }

    /// `child` committed under `c` by a run at level `level - 1`: a late
    /// run first if it answered a dry query of this run (rule 4), then
    /// its entry if it answers, a run otherwise.
    fn commit(&mut self, model: &Reference, level: usize, child: Id, c: Constraints) -> Size {
        let run = self.run;
        assert_ne!(
            self.get(child).run,
            run,
            "the model committed {child:?} twice in a run"
        );
        self.entry(child).run = run;
        self.late(model, child, c);
        let entry = self.get(child);
        if self.eligible(child) && entry.committed == Some(c) {
            return entry.size;
        }
        self.run_node(model, level, child, c)
    }

    /// `id` measured under `c` at `level`, and committed.
    fn run_node(&mut self, model: &Reference, level: usize, id: Id, c: Constraints) -> Size {
        let start = self.get(id);
        let inner = model.box_inner(id, c, self.scale);
        self.touched
            .entry(id)
            .or_insert(start.committed.map(|_| start.size));
        if self.logs.len() <= level {
            self.logs.resize(level + 1, Vec::new());
        }
        self.logs[level].clear();
        let raw = model.measure_node(
            id,
            inner,
            &mut Sim {
                runner: self,
                id,
                level,
                charge: None,
            },
        );
        let size = fit(raw, inner, self.scale);
        if let Id::Node(key) = id
            && model.node(key).text().is_some()
            && (start.rebox
                || start
                    .inner
                    .is_none_or(|before| before.max.width != inner.max.width))
        {
            self.repaint.insert(key);
        }
        let run = self.run;
        let entry = self.entry(id);
        let rebox = std::mem::take(&mut entry.rebox);
        let request = entry.reads_c && (rebox || entry.inner != Some(inner));
        entry.reads_c &= !request;
        (entry.committed, entry.inner, entry.size, entry.run) = (Some(c), Some(inner), size, run);
        if let Id::Node(key) = id {
            self.commits.push(key);
            if request {
                self.requests.push(key);
            }
            if model.charges(key) {
                let mut log = self.logs[level].clone();
                log.dedup();
                self.charged.push((key, log));
            }
        }
        size
    }

    /// A dry query of `child` under `c` for `charge`: the committed entry
    /// at its own constraints, stamped, unless another charge stamped it
    /// in this run (rule 4); this run and charge's spare (rule 3); else a
    /// dry run, kept as the spare.
    fn query(&mut self, model: &Reference, charge: Charge, child: Id, c: Constraints) -> Size {
        let (run, entry) = (self.run, self.get(child));
        let other = entry
            .stamp
            .is_some_and(|(at, by)| at == run && by.node != charge.node);
        if !other && self.eligible(child) && entry.committed == Some(c) {
            self.entry(child).stamp = Some((run, charge));
            return entry.size;
        }
        if let Some((at, size, by_run, by)) = entry.spare
            && at == c
            && by_run == run
            && by == charge.node
        {
            return size;
        }
        let size = self.dry_run(model, charge, child, c);
        self.entry(child).spare = Some((c, size, run, charge.node));
        size
    }

    /// Rule 4's late run, before `id` is committed under `c`: a dry query
    /// its entry answered in this run, at other constraints, runs for real.
    /// It gives the entry's size unless a Measure write this frame left a
    /// Measure reader for the next (`stale`), as kui-core asserts.
    fn late(&mut self, model: &Reference, id: Id, c: Constraints) {
        let entry = self.get(id);
        let (Some((run, charge)), Some(committed)) = (entry.stamp, entry.committed) else {
            return;
        };
        if run != self.run || committed == c {
            return;
        }
        self.entry(id).stamp = None;
        self.late += 1;
        let size = self.dry_run(model, charge, id, committed);
        if size != entry.size && !model.stale {
            self.faults.push(format!(
                "{id:?}'s late dry run under {committed:?} gave {size:?}, its entry {:?}",
                entry.size
            ));
        }
    }

    /// `id` measured in dry mode under `c`, its reads charged to `charge`.
    fn dry_run(&mut self, model: &Reference, charge: Charge, id: Id, c: Constraints) -> Size {
        let inner = model.box_inner(id, c, self.scale);
        self.dry_runs += 1;
        self.entry(id).dry_used = true;
        if let Id::Node(key) = id {
            self.dried.insert(key);
        }
        let raw = model.measure_node(
            id,
            inner,
            &mut Sim {
                runner: self,
                id,
                level: charge.level,
                charge: Some(charge),
            },
        );
        fit(raw, inner, self.scale)
    }
}

/// How a measure learns its children's sizes.
trait Measurer {
    /// `child` committed under `c`.
    fn commit(&mut self, model: &Reference, child: Id, c: Constraints) -> Size;
    /// `child`'s size under `c`, asked.
    fn ask(&mut self, model: &Reference, child: Id, c: Constraints) -> Size;
    /// `child`'s committed constraints.
    fn committed(&self, child: Id) -> Option<Constraints>;
    /// Names the measure read, in order.
    fn read(&mut self, names: &[Name]);
}

/// The fresh layout's measurer: every child measured again, each commit
/// kept but those within an answer.
#[derive(Default)]
struct Scratch {
    laid: Vec<(Id, Constraints, Constraints, Size)>,
    asking: u32,
}

impl Measurer for Scratch {
    fn commit(&mut self, model: &Reference, child: Id, c: Constraints) -> Size {
        let scale = model.screen.scale();
        let c = c.snap(scale);
        let inner = model.box_inner(child, c, scale);
        let size = fit(model.measure_node(child, inner, self), inner, scale);
        if self.asking == 0 {
            self.laid.push((child, c, inner, size));
        }
        size
    }

    fn ask(&mut self, model: &Reference, child: Id, c: Constraints) -> Size {
        self.asking += 1;
        let scale = model.screen.scale();
        let c = c.snap(scale);
        let inner = model.box_inner(child, c, scale);
        let size = fit(model.measure_node(child, inner, self), inner, scale);
        self.asking -= 1;
        size
    }

    /// None: a two-pass parent's first question does not size it.
    fn committed(&self, _child: Id) -> Option<Constraints> {
        None
    }

    fn read(&mut self, _names: &[Name]) {}
}

/// The runner model's measurer for a run at `level` (a commit run, or a
/// dry run charged to `charge`).
struct Sim<'r> {
    runner: &'r mut Runner,
    id: Id,
    level: usize,
    charge: Option<Charge>,
}

impl Measurer for Sim<'_> {
    fn commit(&mut self, model: &Reference, child: Id, c: Constraints) -> Size {
        let c = c.snap(self.runner.scale);
        match self.charge {
            Some(charge) => self.runner.query(model, charge, child, c),
            None => self.runner.commit(model, self.level + 1, child, c),
        }
    }

    fn ask(&mut self, model: &Reference, child: Id, c: Constraints) -> Size {
        let Id::Node(node) = self.id else {
            unreachable!("an item asks nothing");
        };
        let c = c.snap(self.runner.scale);
        let charge = self.charge.unwrap_or(Charge {
            node,
            level: self.level,
        });
        self.runner.query(model, charge, child, c)
    }

    fn committed(&self, child: Id) -> Option<Constraints> {
        self.runner.get(child).committed
    }

    fn read(&mut self, names: &[Name]) {
        let level = self.charge.map_or(self.level, |charge| charge.level);
        self.runner.logs[level].extend_from_slice(names);
    }
}

/// A measured node's layout in the model: the outer and inner constraints it
/// is committed under, and its rect (offset from its parent, and size).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Laid {
    c: Constraints,
    inner: Constraints,
    rect: [f32; 4],
}

impl Laid {
    const fn size(&self) -> Size {
        Size::new(self.rect[2], self.rect[3])
    }
}

/// The spec model, in plain vectors.
///
/// Each node's parent, children, spec, read lists and phase write, the
/// world's values, the viewport and the last frame's layout, and the work
/// the next frame does. Its tree follows kui-core's
/// `tests/node_table_churn.rs`.
#[derive(Debug, Clone, Default)]
pub struct Reference {
    nodes: Vec<Option<Node>>,
    roots: Vec<Key>,
    /// Live keys, in no order.
    live: Vec<Key>,
    values: Values,
    /// Each phase local's writer.
    writers: [Option<Key>; PHASE],
    /// (key, lane) pairs the next frame runs, besides the readers of
    /// `marked`.
    due: BTreeSet<(Key, u8)>,
    /// (key, lane) pairs a phase write into a lane already run deferred
    /// to the next frame.
    deferred: BTreeSet<(Key, u8)>,
    /// Keys whose Build marked itself again: they build next frame. Kept
    /// apart from `deferred`: the run that marked them saw every value.
    spun: BTreeSet<Key>,
    /// Sources changed since the last frame.
    marked: BTreeSet<Src>,
    /// Each world memo's value as its readers last saw it: a memo whose
    /// value differs from it now has its readers run.
    memo_seen: [u64; MEMOS],
    /// The last world memo's changes this frame: a second is past the
    /// model's premise ([`Summary::past_premise`]).
    last_memo_changes: u8,
    /// Each inbox's events, waiting for an ingest.
    events: [VecDeque<(u8, u64)>; INBOXES],
    /// The inbox that went first in the last ingest with both due.
    first: Option<usize>,
    /// The viewport now, and at the last frame.
    screen: Screen,
    framed: Screen,
    /// A viewport op changed the roots' constraints or the scale since
    /// the last frame: every root's Measure runs.
    roots_marked: bool,
    /// A viewport op changed the scale since the last frame: the next
    /// Measure pass commits every node again, and each counts as resized.
    rescale: bool,
    /// Each live segment root's origin row as last written: its
    /// translation's bits, or the scale's twice for a table root.
    origin_rows: BTreeMap<Key, [u32; 2]>,
    /// The last frame wrote an origin row with a new value, or removed a row.
    rows_written: bool,
    /// An unmount since the last frame freed a written origin row or owned
    /// property rows, queuing `delta.remove_row` at publish.
    rows_removed: bool,
    /// Every measured node's layout after the last frame, and before it.
    layout: BTreeMap<Key, Laid>,
    before: BTreeMap<Key, Laid>,
    /// The nodes the last frame resized, and those whose offset it moved.
    resized: BTreeSet<Key>,
    moved: BTreeSet<Key>,
    /// The sidebar local changed since the last frame.
    toggled: bool,
    /// Row children committed, in a step that changed the sidebar and not
    /// the viewport, under the constraints of the frame before last and
    /// not of the last (F-9's A, B, A through flex), over the run.
    returns: u64,
    /// The runner's model.
    runner: Runner,
    /// Each virtual list's items' size, in the last frame's layout.
    items: BTreeMap<Key, Size>,
    /// What the last frame did besides its runs: its layout rounds past
    /// the first, whether they reached the cap or a Build waited for the
    /// two-a-frame bound, and whether an item mounted or resized (its Paint
    /// ran) or a two-pass parent's log changed (an edge write).
    rounds: u64,
    capped: bool,
    bounded: bool,
    charges_changed: bool,
    /// A Measure write this frame left Measure readers for the next.
    stale: bool,
    /// Items the batch's unmounts freed with their lists.
    items_unmounted: usize,
    /// The text leaves' engine.
    text: ModelText,
    /// Paint runs of text leaves at an unchanged size that nothing else
    /// asked for, over the run.
    text_repaints: u64,
    /// Each painting node's Paint reads' sum at its last Paint.
    painted: BTreeMap<Key, u64>,
    /// The palette as set ([`Op::Palette`]), and whether a set waits for
    /// a frame.
    palette: Vec<PaletteEntry>,
    palette_set: bool,
    /// The next frame is FULL ([`Op::Full`]): every node's Props runs, and
    /// it presents.
    full: bool,
    /// The window's pop-up table ([`portals`]).
    pops: portals::Pops,
}

/// What the model says a painting node's segment holds after a frame.
#[derive(Debug, Clone, PartialEq)]
struct Expect {
    /// Its segment root: itself, for a root.
    root: Key,
    /// Its offset from its root, in the root's units, by the accumulation
    /// rule.
    base: [f32; 2],
    /// What it draws: [`strokes`] of its last Paint's sum and its size.
    strokes: Vec<Stroke>,
    /// Text drawn by a measured text leaf: `(style_idx, text, committed, paint)`.
    text: Option<(usize, String, Constraints, Paint)>,
    /// It is in the overlay band.
    overlay: bool,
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

    /// How many virtual list items are mounted.
    fn items_mounted(&self) -> usize {
        self.live
            .iter()
            .map(|&key| usize::from(self.node(key).items))
            .sum()
    }

    /// Whether `key` is a parent that may perform dry queries during Measure
    /// (a two-pass non-root parent, or a root `Flex` which dry-queries
    /// shrinkable children).
    fn charges(&self, key: Key) -> bool {
        self.nodes
            .get(key as usize)
            .and_then(Option::as_ref)
            .is_some_and(|node| {
                (node.parent.is_none()
                    && rules::root_kind(node.spec.kind.get()) == rules::RootKind::Flex)
                    || (node.two_pass() && !node.hidden)
            })
    }

    /// Whether no node is mounted.
    pub fn is_empty(&self) -> bool {
        self.live.is_empty()
    }

    /// The world's values.
    pub const fn values(&self) -> &Values {
        &self.values
    }

    /// `key`'s read list in `lane`.
    fn reads_of(&self, key: Key, lane: u8) -> &[Src] {
        &self.node(key).reads[lane as usize]
    }

    /// Whether `key` runs `lane` ([`paints_lane`]).
    fn runs_lane(&self, key: Key, lane: u8) -> bool {
        paints_lane(self.node(key), lane)
    }

    /// `key`'s read list in `lane` as its runs record it, if the model
    /// has `key`: an unmeasured node's Measure list, and the Paint list of
    /// a node with no segment, are empty, since those never run.
    fn reads_at(&self, key: Key, lane: u8) -> Option<&[Src]> {
        let node = self.nodes.get(key as usize)?.as_ref()?;
        Some(
            if (node.hidden && lane == MEASURE) || !paints_lane(node, lane) {
                &[]
            } else {
                &node.reads[lane as usize]
            },
        )
    }

    /// Whether `op`, applied now, wakes the window: every op does but a
    /// peer's, and a store of the value the cell holds.
    fn wakes(&self, op: &Op) -> bool {
        match *op {
            Op::Store { cell, value } => self.values.cells[cell as usize] != value,
            Op::Peer { .. } => false,
            _ => true,
        }
    }

    /// Whether work waits from earlier frames: deferred runs and Builds,
    /// or events the budget left.
    fn pending(&self) -> bool {
        !self.deferred.is_empty()
            || !self.spun.is_empty()
            || self.events.iter().any(|queue| !queue.is_empty())
            || self.pops.wants()
    }

    /// The events waiting in inbox `inbox`.
    fn backlog(&self, inbox: usize) -> usize {
        self.events[inbox].len()
    }

    /// The class of the work the next frame was asked for, before its
    /// ingest: the root's Build for a structure op, the deferred Builds,
    /// the roots' Measure on a resize, the due and deferred runs, and the
    /// readers of what changed, an overlay node's Paint and Props in their
    /// own bits.
    fn demand(&self, structure: bool) -> DemandClass {
        let mut bits: u8 = if structure || !self.spun.is_empty() {
            1 << BUILD
        } else {
            0
        };
        if self.roots_marked {
            bits |= 1 << MEASURE;
        }
        let mut add = |(key, lane): (Key, u8)| {
            if !self.runs_lane(key, lane) {
                return;
            }
            let overlay = self.node(key).spec.flags.contains(NodeFlags::OVERLAY);
            bits |= match (overlay, lane) {
                (true, PAINT) => 1 << 6,
                (true, PROPS) => 1 << 7,
                _ => 1 << lane,
            };
        };
        self.due
            .iter()
            .chain(&self.deferred)
            .copied()
            .for_each(&mut add);
        for &src in &self.marked {
            self.readers(src).into_iter().for_each(&mut add);
            // A memo's readers are its inputs' readers too: the window's
            // summaries push their lanes down.
            for &memo in memos_over(src) {
                self.readers(Src::Memo(memo)).into_iter().for_each(&mut add);
            }
        }
        if bits & 0b111 != 0 {
            DemandClass::Structural
        } else if bits & (1 << PAINT) != 0 {
            DemandClass::Paint
        } else if bits & (1 << PROPS) != 0 {
            DemandClass::Props
        } else if bits != 0 {
            DemandClass::Overlay
        } else {
            DemandClass::None
        }
    }

    /// Whether `op`, applied now, leaves every edge as it is: it unmounts
    /// nothing, changes no read list, swaps no state and mounts no
    /// measured sidebar (whose first Measure reads the sidebar local).
    fn keeps_edges(&self, op: &Op) -> bool {
        match *op {
            Op::Unmount { .. } | Op::Swap { .. } => false,
            Op::Mount {
                parent: Some(parent),
                spec,
                ..
            } => !rules::sidebar(spec.kind.get()) || self.node(parent).hidden,
            Op::Reads {
                key,
                lane,
                srcs,
                len,
            } => self.reads_of(key, lane) == &srcs[..len as usize],
            _ => true,
        }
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

    /// The live keys whose parent is keyed ([`rules::keyed`]).
    fn keyed_children(&self) -> Vec<Key> {
        let keyed = |key: &Key| self.node(*key).keyed;
        self.live.iter().copied().filter(keyed).collect()
    }

    /// The live keyed parents with two children or more.
    fn keyed_parents(&self) -> Vec<Key> {
        let parent = |key: &Key| {
            let node = self.node(*key);
            rules::keyed(node.spec.kind.get()) && node.children.len() > 1
        };
        self.live.iter().copied().filter(parent).collect()
    }

    /// A child of `parent` came, went or moved: its Measure and Place run.
    fn mark_parent(&mut self, parent: Option<Key>) {
        if let Some(parent) = parent {
            self.due.insert((parent, MEASURE));
            self.due.insert((parent, PLACE));
        }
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
                    flags: node.spec.flags | self.pop_flags(key),
                    reserve: node.spec.reserve,
                    rows: usize::from(node.spec.rows),
                    origin: node.spec.flags.contains(NodeFlags::ORIGIN),
                };
                (key, projected)
            })
            .collect();
        let mut projection = Projection {
            roots: self.roots.clone(),
            nodes,
        };
        if self.pops.has_roots() {
            projection.roots = self.pops.order().to_vec();
            self.project_pops(&mut projection.nodes);
        }
        projection
    }

    /// What each live node's last run in each lane saw: its read list's
    /// current values (nothing, for an unmeasured node's Measure).
    fn outputs(&self) -> BTreeMap<(Key, u8), Vec<u64>> {
        let mut outputs = BTreeMap::new();
        for &key in &self.live {
            let props = self.node(key).props;
            for lane in 0..LANES as u8 {
                let reads = self.reads_at(key, lane).unwrap_or_default();
                let seen = reads
                    .iter()
                    .map(|&src| self.values.read(src, props))
                    .collect();
                outputs.insert((key, lane), seen);
            }
        }
        outputs
    }

    /// The live nodes that read `src`, and their lanes: an unmeasured
    /// node's Measure reads nothing, a sidebar's reads the sidebar local,
    /// and a two-pass parent's reads what its last run logged.
    fn readers(&self, src: Src) -> Vec<(Key, u8)> {
        let mut readers = Vec::new();
        for &key in &self.live {
            let node = self.node(key);
            for (lane, reads) in node.reads.iter().enumerate() {
                if !self.runs_lane(key, lane as u8) {
                    continue;
                }
                let reads = if lane != MEASURE as usize {
                    reads.contains(&src)
                } else if self.charges(key) {
                    node.charged.contains(&Name::Src(src))
                } else {
                    let sidebar = src == Src::Sidebar && node.reads_sidebar();
                    (sidebar || reads.contains(&src)) && !node.hidden
                };
                if reads {
                    readers.push((key, lane as u8));
                }
            }
        }
        readers
    }

    /// The names `key`'s Measure reads itself, in order: a sidebar reads
    /// the sidebar local first.
    fn measure_names(&self, key: Key) -> Vec<Name> {
        let node = self.node(key);
        node.reads_sidebar()
            .then_some(Name::Src(Src::Sidebar))
            .into_iter()
            .chain(
                node.reads[MEASURE as usize]
                    .iter()
                    .flat_map(|&src| src.names()),
            )
            .collect()
    }

    /// The names `key`'s runs in `lane` read, in order, with immediate
    /// repeats collapsed (its forward edge list), if the model has `key`:
    /// a two-pass parent's Measure, what its last run logged.
    fn forward(&self, key: Key, lane: u8) -> Option<Vec<Name>> {
        let reads = self.reads_at(key, lane)?;
        if lane == MEASURE && self.charges(key) {
            return Some(self.node(key).charged.clone());
        }
        let mut names: Vec<Name> = if lane == MEASURE && !self.node(key).hidden {
            self.measure_names(key)
        } else {
            reads.iter().flat_map(|&src| src.names()).collect()
        };
        names.dedup();
        Some(names)
    }

    /// The ingest: the inboxes with events, from the one past the inbox
    /// that went first in the last ingest with both due, within
    /// [`INGEST`] events together.
    fn ingest(&mut self) {
        let mut due: Vec<usize> = (0..INBOXES)
            .filter(|&inbox| !self.events[inbox].is_empty())
            .collect();
        if due.len() > 1 {
            let start = self.first.map_or(0, |first| {
                let past = due.partition_point(|&inbox| inbox <= first);
                if past == due.len() { 0 } else { past }
            });
            due.rotate_left(start);
            self.first = Some(due[0]);
        }
        let mut budget = INGEST;
        for inbox in due {
            let take = budget.min(self.events[inbox].len());
            budget -= take;
            for _ in 0..take {
                let (local, value) = self.events[inbox].pop_front().expect("counted");
                self.set(local, value);
            }
        }
    }

    /// The next frame: the deferred runs and Builds, the ingest's events,
    /// then Build and Measure, again in each layout round (F-132), the
    /// resized marks, then Place, Paint and Props. Each run's phase write
    /// applies at its lane's boundary; a write's readers in a lane already
    /// run wait for the next frame, as does a spinning node's Build. Place
    /// lays the offsets out first. Returns the (key, lane) pairs that ran.
    fn frame(&mut self) -> BTreeSet<(Key, u8)> {
        self.pops_begin();
        self.ingest();
        self.last_memo_changes = 0;
        // The window's own root, a table root, writes its origin row when
        // the scale changed since the last frame.
        let rescaled = self.screen.halves != self.framed.halves;
        let mut due = std::mem::take(&mut self.due);
        due.append(&mut self.deferred);
        due.extend(
            std::mem::take(&mut self.spun)
                .into_iter()
                .map(|key| (key, BUILD)),
        );
        if self.full {
            due.extend(self.live.iter().map(|&key| (key, PROPS)));
        }
        let marked = std::mem::take(&mut self.marked);
        self.toggled = marked.contains(&Src::Sidebar);
        for src in marked {
            due.extend(self.readers(src));
        }
        // A memo whose value changed runs its readers; one recomputed
        // equal (backdated) runs none.
        for (key, lane) in self.memos_changed() {
            due.insert((key, lane));
        }
        let mut ran = BTreeSet::new();
        let start = self.layout.clone();
        let mut runner = std::mem::take(&mut self.runner);
        runner.touched.clear();
        runner.repaint.clear();
        (runner.dry_runs, runner.late) = (0, 0);
        (self.rounds, self.capped, self.bounded) = (0, false, false);
        (self.charges_changed, self.stale) = (false, false);
        // Each node's last round and its Builds this frame.
        let mut built = BTreeMap::new();
        let mut builds = take_lane(&mut due, BUILD);
        let mut round = 1;
        loop {
            self.build(
                &builds,
                (round, &mut built),
                &mut due,
                &mut ran,
                &mut runner,
            );
            self.measure(round == 1, &mut due, &mut ran, &mut runner);
            builds = std::mem::take(&mut runner.requests);
            if builds.is_empty() {
                break;
            }
            if round == MAX_ROUNDS {
                self.deferred.extend(builds.iter().map(|&key| (key, BUILD)));
                self.capped = true;
                break;
            }
            round += 1;
            self.rounds += 1;
        }
        self.pops_measure();
        self.resize(start, &mut due, &runner);
        self.runner = runner;
        for lane in PLACE..LANES as u8 {
            if lane == PLACE {
                self.place();
            }
            if lane == PAINT {
                self.pops_place();
                self.repaint_moves(&mut due);
            }
            let runs = take_lane(&mut due, lane);
            self.runs(lane, &runs, &mut due, &mut ran);
        }
        self.pops_end();
        ran.extend(self.pops.ran().iter().copied());
        let rows_removed = std::mem::take(&mut self.rows_removed);
        self.rows_written =
            self.write_origin_rows() || rescaled || rows_removed || self.pops.wrote();
        ran
    }

    /// The Paint runs this frame's moves add, as the live window's: a
    /// moved segment root writes its origin row only; any other moved
    /// node re-paints itself and every painting node below it down to the
    /// first segment roots, whose subtrees keep their records.
    fn repaint_moves(&self, due: &mut BTreeSet<(Key, u8)>) {
        for &moved in &self.moved {
            if self.node(moved).spec.flags.contains(NodeFlags::ORIGIN) {
                continue;
            }
            let mut stack = vec![moved];
            while let Some(key) = stack.pop() {
                let node = self.node(key);
                if node.spec.flags.contains(NodeFlags::ORIGIN) {
                    continue;
                }
                if node.spec.flags.contains(NodeFlags::PAINTS) {
                    due.insert((key, PAINT));
                }
                stack.extend(&node.children);
            }
        }
    }

    /// Each live segment root's origin row from the layout after this
    /// frame: a table root's is the scale; another's is its offset from
    /// the segment root above, its own and those of the nodes between
    /// summed in whole device pixels and divided by the scale. Returns
    /// whether one differs from its last write (a new root's always
    /// does).
    fn write_origin_rows(&mut self) -> bool {
        let scale = self.screen.scale();
        let mut rows = BTreeMap::new();
        let mut wrote = false;
        for &key in &self.live {
            let node = self.node(key);
            if !node.spec.flags.contains(NodeFlags::ORIGIN) {
                continue;
            }
            let value = if node.parent.is_none() {
                [scale.to_bits(); 2]
            } else {
                let mut sum = [0.0f32; 2];
                let mut at = Some(key);
                while let Some(here) = at {
                    let node = self.node(here);
                    if here != key && node.spec.flags.contains(NodeFlags::ORIGIN) {
                        break;
                    }
                    let rect = self.rect(here);
                    sum[0] += (rect[0] * scale).round();
                    sum[1] += (rect[1] * scale).round();
                    at = node.parent;
                }
                [(sum[0] / scale).to_bits(), (sum[1] / scale).to_bits()]
            };
            wrote |= self.origin_rows.get(&key) != Some(&value);
            rows.insert(key, value);
        }
        self.origin_rows = rows;
        wrote
    }

    /// A Build pass over `keys`, in round `round`: a node builds once a
    /// round and twice a frame (`built`), the rest wait for the next
    /// frame; a virtual list keeps the items its committed constraints ask
    /// for, and a change marks its Measure and Place.
    fn build(
        &mut self,
        keys: &[Key],
        (round, built): (u8, &mut BTreeMap<Key, (u8, u8)>),
        due: &mut BTreeSet<(Key, u8)>,
        ran: &mut BTreeSet<(Key, u8)>,
        runner: &mut Runner,
    ) {
        let mut runs = Vec::with_capacity(keys.len());
        for &key in keys {
            let (last, count) = built.get(&key).copied().unwrap_or((0, 0));
            if last == round || count == BUILDS {
                self.deferred.insert((key, BUILD));
                self.bounded |= count == BUILDS;
                continue;
            }
            built.insert(key, (round, count + 1));
            runs.push(key);
        }
        for &key in &runs {
            if !self.node(key).builder() {
                continue;
            }
            let entry = runner.entry(Id::Node(key));
            entry.reads_c = true;
            let (want, have) = (
                rules::items(entry.inner.or(entry.committed)),
                self.node(key).items,
            );
            if want == have {
                continue;
            }
            for at in want..have {
                runner.entries.remove(&Id::Item(key, at));
                runner.touched.remove(&Id::Item(key, at));
            }
            self.node_mut(key).items = want;
            due.insert((key, MEASURE));
            due.insert((key, PLACE));
        }
        self.runs(BUILD, &runs, due, ran);
        self.pops_build(&runs);
    }

    /// A Measure pass: the runner's model over the nodes listed (and in
    /// the first pass every root after a resize, missing every hit after a
    /// scale change), each mark walking up past nodes a dry run measured;
    /// then the fresh layout under the values now, which it must match.
    /// Its commit runs and dry runs ran; only commit runs write.
    fn measure(
        &mut self,
        first: bool,
        due: &mut BTreeSet<(Key, u8)>,
        ran: &mut BTreeSet<(Key, u8)>,
        runner: &mut Runner,
    ) {
        let mut keys = take_lane(due, MEASURE);
        if first && self.roots_marked {
            keys.extend(&self.roots);
        }
        let mut listed = BTreeSet::new();
        for key in keys {
            runner.mark(self, key, &mut listed);
        }
        (runner.all_miss, runner.scale) = (first && self.rescale, self.screen.scale());
        runner.pass(self, listed);
        runner.all_miss = false;
        self.lay_out(runner);
        for (key, log) in std::mem::take(&mut runner.charged) {
            let node = self.node_mut(key);
            let changed = node.charged != log;
            node.charged = log;
            self.charges_changed |= changed;
        }
        ran.extend(runner.dried.iter().map(|&key| (key, MEASURE)));
        runner.dried.clear();
        let commits = std::mem::take(&mut runner.commits);
        self.runs(MEASURE, &commits, due, ran);
    }

    /// Lane `lane`'s runs `keys`: each noted in `ran` (a Build's spin
    /// counted down), then their phase writes at the lane's boundary: a
    /// reader in a later lane runs this frame, any other the next; so do
    /// the readers of a memo whose value those writes changed.
    fn runs(
        &mut self,
        lane: u8,
        keys: &[Key],
        due: &mut BTreeSet<(Key, u8)>,
        ran: &mut BTreeSet<(Key, u8)>,
    ) {
        let mut writes = Vec::new();
        for &key in keys {
            if !self.runs_lane(key, lane) {
                continue;
            }
            ran.insert((key, lane));
            if lane == BUILD {
                let node = self.node_mut(key);
                if node.spin > 0 {
                    node.spin -= 1;
                    self.spun.insert(key);
                }
            }
            let node = self.node(key);
            let read = sum(&node.reads[lane as usize], &self.values, node.props);
            if let Some((_, cell)) = node.write.filter(|w| w.0 == lane) {
                writes.push((cell, read.wrapping_add(1)));
            }
            if lane == PAINT && node.spec.flags.contains(NodeFlags::PAINTS) {
                self.painted.insert(key, read);
            }
        }
        for (cell, value) in writes {
            let old = self.values.get_mut(Src::Phase(cell));
            if *old != value {
                *old = value;
                for (key, reader) in self.readers(Src::Phase(cell)) {
                    if reader > lane {
                        due.insert((key, reader));
                    } else {
                        self.deferred.insert((key, reader));
                        self.stale |= lane == MEASURE && reader == MEASURE;
                    }
                }
            }
        }
        // The boundary: a memo over a phase local that changed runs its
        // readers in later lanes, and defers those in lanes run, only if
        // its value changed.
        for (key, reader) in self.memos_changed() {
            if reader > lane {
                due.insert((key, reader));
            } else {
                self.deferred.insert((key, reader));
                self.stale |= lane == MEASURE && reader == MEASURE;
            }
        }
    }

    /// The readers of each world memo whose value differs from the one
    /// its readers last saw, which it becomes.
    fn memos_changed(&mut self) -> Vec<(Key, u8)> {
        let mut readers = Vec::new();
        for memo in 0..MEMOS as u8 {
            let value = self.values.memo(memo);
            if std::mem::replace(&mut self.memo_seen[memo as usize], value) != value {
                readers.extend(self.readers(Src::Memo(memo)));
                if usize::from(memo) == MEMOS - 1 {
                    self.last_memo_changes = self.last_memo_changes.saturating_add(1);
                }
            }
        }
        readers
    }

    /// After the last round, against `start` (the frame's first layout):
    /// each node a run committed whose size changed (each, on a scale
    /// change) is resized, and its Place, Paint and parent's Place run; an
    /// item's runs its list's Place, and its own Paint.
    fn resize(
        &mut self,
        start: BTreeMap<Key, Laid>,
        due: &mut BTreeSet<(Key, u8)>,
        runner: &Runner,
    ) {
        // F-9 through flex: a row's child committed again, in a step that
        // changed the sidebar and not the viewport, under the constraints
        // of the frame before last (`self.before` until it is replaced
        // below).
        if self.toggled && !self.roots_marked {
            let returns = self
                .layout
                .iter()
                .filter(|&(&key, now)| {
                    let parent = self.node(key).parent;
                    parent.is_some_and(|parent| self.node(parent).parent.is_none())
                        && start.get(&key).is_some_and(|was| was.c != now.c)
                        && self.before.get(&key).is_some_and(|then| then.c == now.c)
                })
                .count();
            self.returns += returns as u64;
        }
        self.resized.clear();
        for (&id, &was) in &runner.touched {
            let now = match id {
                Id::Node(key) => self.layout.get(&key).map(Laid::size),
                Id::Item(..) => {
                    let entry = runner.get(id);
                    entry.committed.map(|_| entry.size)
                }
            };
            if was == now && !(self.rescale && now.is_some()) {
                // Text measured at a new width can break its lines
                // otherwise at the same size: its Paint runs.
                if let Id::Node(key) = id
                    && now.is_some()
                    && runner.repaint.contains(&key)
                    && self.runs_lane(key, PAINT)
                    && due.insert((key, PAINT))
                {
                    self.text_repaints += 1;
                }
                continue;
            }
            match id {
                Id::Node(key) => {
                    self.resized.insert(key);
                    due.insert((key, PLACE));
                    due.insert((key, PAINT));
                    if let Some(parent) = self.node(key).parent {
                        due.insert((parent, PLACE));
                    }
                }
                Id::Item(list, _) => {
                    due.insert((list, PLACE));
                }
            }
        }
        // A scale change re-rounds every record's base, and an unmeasured
        // node's size and offset change with no resize: each that holds
        // records re-paints, as the live window's resized marks have it.
        if self.rescale {
            for (&key, &sum) in &self.painted {
                let rect = self.rect(key);
                if !self.layout.contains_key(&key)
                    && strokes(sum, Size::new(rect[2], rect[3])).next().is_some()
                {
                    due.insert((key, PAINT));
                }
            }
        }
        self.framed = self.screen;
        self.roots_marked = false;
        self.rescale = false;
        self.before = start;
    }

    /// The fresh layout under the values now: each root under the
    /// viewport, each measured node's constraints and size, and each
    /// virtual list's items' size. The runner's model must hold the same.
    ///
    /// After a Measure write an earlier round made, whose Measure readers
    /// wait for the next frame, no fresh layout holds their old reads: the
    /// runner's model is the layout until then.
    fn lay_out(&mut self, runner: &mut Runner) {
        self.layout.clear();
        self.items.clear();
        if self.stale {
            for (&id, entry) in &runner.entries {
                let Some(c) = entry.committed else {
                    continue;
                };
                let inner = entry.inner.unwrap_or(c);
                match id {
                    Id::Node(key) => {
                        let rect = [0.0, 0.0, entry.size.width, entry.size.height];
                        self.layout.insert(key, Laid { c, inner, rect });
                    }
                    Id::Item(list, _) => {
                        self.items.insert(list, entry.size);
                    }
                }
            }
            return;
        }
        let mut scratch = Scratch::default();
        for &root in &self.roots {
            scratch.commit(self, Id::Node(root), self.screen.root());
        }
        for (id, c, inner, size) in scratch.laid {
            let entry = runner.get(id);
            if entry.committed != Some(c) || entry.inner != Some(inner) || entry.size != size {
                runner.faults.push(format!(
                    "the runner's model holds {id:?} at {:?} under {:?} (inner {:?}), the fresh \
                     layout {size:?} under {c:?} (inner {inner:?})",
                    entry.size, entry.committed, entry.inner
                ));
            }
            match id {
                Id::Node(key) => {
                    let rect = [0.0, 0.0, size.width, size.height];
                    self.layout.insert(key, Laid { c, inner, rect });
                }
                Id::Item(list, _) => {
                    self.items.insert(list, size);
                }
            }
        }
    }

    /// Inner constraints for `id` under outer `c` at `scale`, applying its
    /// [`rules::BOXES`] entry when non-zero.
    fn box_inner(&self, id: Id, c: Constraints, scale: f32) -> Constraints {
        match id {
            Id::Item(..) => c,
            Id::Node(key) => {
                let idx = self.node(key).boxp;
                if idx == 0 {
                    c
                } else {
                    rules::BOXES[usize::from(idx)].within(c).snap(scale)
                }
            }
        }
    }

    /// `id`'s measure under `c`, before the runner fits it, by the rules,
    /// its children's sizes learned through `m`: a root's row; an item's;
    /// any other node's measured children in a column (a virtual list's
    /// items first, a two-pass parent's children each asked about first),
    /// and its size from theirs and its Measure reads.
    fn measure_node(&self, id: Id, c: Constraints, m: &mut impl Measurer) -> Size {
        let key = match id {
            Id::Item(..) => return rules::item(c),
            Id::Node(key) => key,
        };
        let node = self.node(key);
        m.read(&self.measure_names(key));
        if node.parent.is_none() {
            return match rules::root_kind(node.spec.kind.get()) {
                rules::RootKind::Flex => self.row(key, c, m),
                rules::RootKind::Wrap => self.wrap(key, c, m),
                rules::RootKind::Stack => self.stack_box(key, c, m),
            };
        }
        let sum = sum(&node.reads[MEASURE as usize], &self.values, node.props);
        let mut children = Size::ZERO;
        let mut room = c;
        if node.builder() {
            let inner = rules::inner(rules::ITEM_KIND, c);
            for at in 0..node.items {
                children = rules::stack(children, m.commit(self, Id::Item(key, at), inner));
            }
            room = rules::room(c, node.items);
        }
        let mut widest = 0.0_f32;
        for &child in &node.children {
            let kind = self.node(child).spec.kind.get();
            if rules::hidden(kind) {
                continue;
            }
            let (child, inner) = (Id::Node(child), rules::inner(kind, room));
            if node.two_pass() {
                if let Some(at) = m.committed(child) {
                    m.ask(self, child, at);
                }
                widest = widest.max(m.ask(self, child, rules::ask(c, sum, inner)).width);
            }
            children = rules::stack(children, m.commit(self, child, inner));
        }
        if let Some(style) = node.text() {
            let kind = node.spec.kind.get();
            let text = Words { kind, sum }.to_string();
            let size = self.text.size(&text, style, c, self.screen.scale());
            children = rules::stack(children, size);
        }
        let sidebar = node.reads_sidebar().then_some(self.values.sidebar);
        let size = rules::size(node.spec.kind.get(), c, sum, sidebar, children);
        Size::new(size.width.max(widest), size.height)
    }

    /// A root's row measured under `c` (tight: the viewport), Flutter's
    /// way with per-child `SelfAlign`, CSS line stretch, `Flex::padding`,
    /// and `F-430` opt-in `shrink`, written out apart from `kui_core::layout::Flex`.
    fn row(&self, key: Key, c: Constraints, m: &mut impl Measurer) -> Size {
        let scale = self.screen.scale();
        let node = self.node(key);
        let flex = rules::row(node.spec.kind.get());
        let pad_x = pixels(flex.padding.left, scale) + pixels(flex.padding.right, scale);
        let pad_y = pixels(flex.padding.top, scale) + pixels(flex.padding.bottom, scale);
        let inner_w = pixels(c.max.width, scale).saturating_sub(pad_x);
        let inner_h = pixels(c.max.height, scale).saturating_sub(pad_y) as f32 / scale;
        let data = |child: Key| rules::DATA[usize::from(self.node(child).data)];
        let under = |min: f32, max: f32, stretch: bool| {
            let cross = if stretch {
                (inner_h, inner_h)
            } else {
                (0.0, inner_h)
            };
            Constraints {
                min: Size::new(min, cross.0),
                max: Size::new(max, cross.1),
            }
            .snap(scale)
        };
        let mut used = 0;
        let mut has_shrink = false;
        for &child in &node.children {
            let d = data(child);
            if d.flex == 0 {
                if d.shrink != 0 {
                    has_shrink = true;
                    continue;
                }
                let stretch = rules::child_cross(flex.cross, d) == Cross::Stretch;
                let size = m.commit(self, Id::Node(child), under(0.0, f32::INFINITY, stretch));
                used += pixels(size.width, scale);
            }
        }
        let gaps = pixels(flex.gap, scale) * (node.children.len() as u64).saturating_sub(1);
        if has_shrink {
            used += self.row_shrink(key, flex, inner_w, used, gaps, under, m);
        }
        let free = inner_w.saturating_sub(used + gaps);
        let weights: Vec<u64> = node
            .children
            .iter()
            .map(|&child| u64::from(data(child).flex))
            .collect();
        let shares = split(free, &weights);
        for (&child, share) in node.children.iter().zip(shares) {
            let d = data(child);
            if d.flex == 0 {
                continue;
            }
            let stretch = rules::child_cross(flex.cross, d) == Cross::Stretch;
            let extent = share as f32 / scale;
            let min = if d.fit == Fit::Tight { extent } else { 0.0 };
            m.commit(self, Id::Node(child), under(min, extent, stretch));
        }
        c.max
    }

    #[allow(clippy::too_many_arguments)]
    fn row_shrink(
        &self,
        key: Key,
        flex: kui_core::layout::Flex,
        inner_w: u64,
        used: u64,
        gaps: u64,
        under: impl Fn(f32, f32, bool) -> Constraints,
        m: &mut impl Measurer,
    ) -> u64 {
        let scale = self.screen.scale();
        let node = self.node(key);
        let mut shrink_kids = Vec::new();
        let mut total_nat = 0_u64;
        for &child in &node.children {
            let d = rules::DATA[usize::from(self.node(child).data)];
            if d.flex > 0 || d.shrink == 0 {
                continue;
            }
            let stretch = rules::child_cross(flex.cross, d) == Cross::Stretch;
            let dry = m.ask(self, Id::Node(child), under(0.0, f32::INFINITY, stretch));
            let nat = pixels(dry.width, scale);
            let bp = rules::BOXES[usize::from(self.node(child).boxp)];
            // An infinite minimum is no floor here, as `device_px` gives 0.
            let min = if bp.min.width.is_finite() {
                pixels(bp.min.width, scale).min(nat)
            } else {
                0
            };
            let weight = u64::from(d.shrink).saturating_mul(nat);
            total_nat = total_nat.saturating_add(nat);
            shrink_kids.push((child, d, stretch, nat, min, weight, nat, false));
        }
        let total_weight: u64 = shrink_kids.iter().map(|it| it.5).sum();
        let deficit = used
            .saturating_add(total_nat)
            .saturating_add(gaps)
            .saturating_sub(inner_w);
        let shrunk = deficit > 0 && total_weight > 0;
        if shrunk {
            let weights: Vec<u64> = shrink_kids.iter().map(|it| it.5).collect();
            let cuts = split(deficit, &weights);
            let mut clamped_any = false;
            let mut absorbed = 0_u64;
            for (it, cut) in shrink_kids.iter_mut().zip(cuts) {
                let room = it.3 - it.4;
                if cut > room {
                    it.6 = it.4;
                    it.7 = true;
                    clamped_any = true;
                    absorbed = absorbed.saturating_add(room);
                } else {
                    it.6 = it.3 - cut;
                }
            }
            let rem_weights: Vec<u64> = shrink_kids
                .iter()
                .map(|it| if it.7 { 0 } else { it.5 })
                .collect();
            if clamped_any && rem_weights.iter().sum::<u64>() > 0 {
                let rem_cuts = split(deficit.saturating_sub(absorbed), &rem_weights);
                for (it, cut) in shrink_kids.iter_mut().zip(rem_cuts) {
                    if !it.7 {
                        it.6 = it.3.saturating_sub(cut).max(it.4);
                    }
                }
            }
        }
        let mut added = 0_u64;
        for (child, d, stretch, _, _, _, target, _) in shrink_kids {
            let (min_w, max_w) = if !shrunk {
                (0.0, f32::INFINITY)
            } else {
                let extent = target as f32 / scale;
                match d.fit {
                    Fit::Tight => (extent, extent),
                    Fit::Loose => (0.0, extent),
                }
            };
            let size = m.commit(self, Id::Node(child), under(min_w, max_w, stretch));
            added += pixels(size.width, scale);
        }
        added
    }

    /// A root's `Wrap` measured under tight `c`: every child committed loose
    /// up to the inner padded bounds.
    fn wrap(&self, key: Key, c: Constraints, m: &mut impl Measurer) -> Size {
        let scale = self.screen.scale();
        let node = self.node(key);
        let wrap = rules::wrap(node.spec.kind.get());
        let pad_x = pixels(wrap.padding.left, scale) + pixels(wrap.padding.right, scale);
        let pad_y = pixels(wrap.padding.top, scale) + pixels(wrap.padding.bottom, scale);
        let inner_w = pixels(c.max.width, scale).saturating_sub(pad_x) as f32 / scale;
        let inner_h = pixels(c.max.height, scale).saturating_sub(pad_y) as f32 / scale;
        let child_c = Constraints::loose(Size::new(inner_w, inner_h)).snap(scale);
        for &child in &node.children {
            m.commit(self, Id::Node(child), child_c);
        }
        c.max
    }

    /// A root's `Stack` measured under tight `c`: flow children committed first,
    /// then `POSITIONED` children committed under their opposite-inset constraints.
    fn stack_box(&self, key: Key, c: Constraints, m: &mut impl Measurer) -> Size {
        let scale = self.screen.scale();
        let node = self.node(key);
        let stack = rules::stack_box(node.spec.kind.get());
        let pad_x = pixels(stack.padding.left, scale) + pixels(stack.padding.right, scale);
        let pad_y = pixels(stack.padding.top, scale) + pixels(stack.padding.bottom, scale);
        let px_width = pixels(c.max.width, scale).saturating_sub(pad_x);
        let px_height = pixels(c.max.height, scale).saturating_sub(pad_y);
        let inner_w = px_width as f32 / scale;
        let inner_h = px_height as f32 / scale;
        let mut has_positioned = false;
        for &child in &node.children {
            let d = rules::DATA[usize::from(self.node(child).data)];
            if d.is_positioned() {
                has_positioned = true;
                continue;
            }
            let sx = stack_stretches(stack.fit, d.align.x());
            let sy = stack_stretches(stack.fit, d.align.y());
            let child_c = Constraints {
                min: Size::new(
                    if sx { inner_w } else { 0.0 },
                    if sy { inner_h } else { 0.0 },
                ),
                max: Size::new(inner_w, inner_h),
            }
            .snap(scale);
            m.commit(self, Id::Node(child), child_c);
        }
        if has_positioned {
            for &child in &node.children {
                let d = rules::DATA[usize::from(self.node(child).data)];
                if !d.is_positioned() {
                    continue;
                }
                let bp = rules::BOXES[usize::from(self.node(child).boxp)];
                let (min_w, max_w) = if bp.has_left() && bp.has_right() {
                    let span = (px_width as i64)
                        .saturating_sub(signed_pixels(bp.inset[0], scale))
                        .saturating_sub(signed_pixels(bp.inset[2], scale))
                        .max(0) as f32
                        / scale;
                    (span, span)
                } else {
                    (0.0, f32::INFINITY)
                };
                let (min_h, max_h) = if bp.has_top() && bp.has_bottom() {
                    let span = (px_height as i64)
                        .saturating_sub(signed_pixels(bp.inset[1], scale))
                        .saturating_sub(signed_pixels(bp.inset[3], scale))
                        .max(0) as f32
                        / scale;
                    (span, span)
                } else {
                    (0.0, f32::INFINITY)
                };
                let child_c = Constraints {
                    min: Size::new(min_w, min_h),
                    max: Size::new(max_w, max_h),
                }
                .snap(scale);
                m.commit(self, Id::Node(child), child_c);
            }
        }
        c.max
    }

    /// The Place pass's offsets, from scratch: each measured child below
    /// its siblings, from its parent's Place reads in the values after
    /// the Measure lane's writes. A root's offset is 0. A node moved if
    /// its offset differs from the last frame's (a new node's was 0).
    fn place(&mut self) {
        let mut layout = std::mem::take(&mut self.layout);
        for &root in &self.roots {
            self.place_under(root, &mut layout);
        }
        let offset = |laid: &Laid| [laid.rect[0], laid.rect[1]];
        self.moved = layout
            .iter()
            .filter(|&(key, now)| self.before.get(key).map_or([0.0; 2], offset) != offset(now))
            .map(|(&key, _)| key)
            .collect();
        self.layout = layout;
    }

    fn place_under(&self, key: Key, layout: &mut BTreeMap<Key, Laid>) {
        let scale = self.screen.scale();
        let node = self.node(key);
        let kind = node.spec.kind.get();
        let sum = sum(&node.reads[PLACE as usize], &self.values, node.props);
        if node.parent.is_none() {
            match rules::root_kind(kind) {
                rules::RootKind::Flex => self.place_row(key, sum, layout),
                rules::RootKind::Wrap => self.place_wrap(key, sum, layout),
                rules::RootKind::Stack => self.place_stack_box(key, sum, layout),
            }
        } else {
            let width = layout[&key].rect[2];
            let mut y = rules::top(sum);
            // A virtual list's items come first.
            if node.builder() {
                let item = self.items.get(&key).copied().unwrap_or_default();
                for _ in 0..node.items {
                    y += item.height;
                }
            }
            for &child in &node.children {
                let Some(laid) = layout.get_mut(&child) else {
                    continue;
                };
                laid.rect[0] = snap(rules::left(kind, width, laid.rect[2]), scale);
                laid.rect[1] = snap(y, scale);
                y += laid.rect[3];
            }
        }
        for &child in &node.children {
            if layout.contains_key(&child) {
                self.place_under(child, layout);
            }
        }
    }

    /// A root's row placed, its main alignment by its Place reads' `sum`:
    /// inside `flex.padding`, the free width (none when the children overflow)
    /// before, between and after the children by the alignment, in whole device
    /// pixels, and each child across by its effective `SelfAlign` or `flex.cross`.
    fn place_row(&self, key: Key, sum: u64, layout: &mut BTreeMap<Key, Laid>) {
        let scale = self.screen.scale();
        let node = self.node(key);
        let flex = rules::row(node.spec.kind.get());
        let rect = layout[&key].rect;
        let count = node.children.len();
        if count == 0 {
            return;
        }
        let left = pixels(flex.padding.left, scale);
        let right = pixels(flex.padding.right, scale);
        let top = pixels(flex.padding.top, scale);
        let bottom = pixels(flex.padding.bottom, scale);
        let gap = pixels(flex.gap, scale);
        let width = |child: &Key| pixels(layout[child].rect[2], scale);
        let used: u64 = node.children.iter().map(width).sum();
        let inner_w = pixels(rect[2], scale).saturating_sub(left + right);
        let free = inner_w.saturating_sub(used + gap * (count as u64 - 1));
        // The space before each child: the lead, then the shares between.
        let before = main_before(rules::main(sum), free, count);
        let thickness = pixels(rect[3], scale).saturating_sub(top + bottom);
        let mut at = left;
        for (&child, lead) in node.children.iter().zip(before) {
            at += lead;
            let data = rules::DATA[usize::from(self.node(child).data)];
            let laid = layout.get_mut(&child).expect("a row measures every child");
            let room = thickness.saturating_sub(pixels(laid.rect[3], scale));
            let across = top
                + match rules::child_cross(flex.cross, data) {
                    Cross::Start | Cross::Stretch => 0,
                    Cross::End => room,
                    Cross::Center => room - room / 2,
                    Cross::Baseline => unreachable!("the oracle's rows align no baselines"),
                };
            laid.rect[0] = snap(at as f32 / scale, scale);
            laid.rect[1] = snap(across as f32 / scale, scale);
            at += pixels(laid.rect[2], scale) + gap;
        }
    }

    /// A root's `Wrap` placed from scratch using greedy line breaks, `main`,
    /// `align_content`, `gap`, `line_gap`, `padding`, and `BREAK`.
    fn place_wrap(&self, key: Key, sum: u64, layout: &mut BTreeMap<Key, Laid>) {
        let scale = self.screen.scale();
        let node = self.node(key);
        if node.children.is_empty() {
            return;
        }
        let wrap = rules::wrap(node.spec.kind.get());
        let rect = layout[&key].rect;
        let left = pixels(wrap.padding.left, scale);
        let right = pixels(wrap.padding.right, scale);
        let top = pixels(wrap.padding.top, scale);
        let bottom = pixels(wrap.padding.bottom, scale);
        let inner_w = pixels(rect[2], scale).saturating_sub(left + right);
        let inner_h = pixels(rect[3], scale).saturating_sub(top + bottom);
        let gap = pixels(wrap.gap, scale);
        let line_gap = pixels(wrap.line_gap, scale);

        let mut lines: Vec<(Vec<Key>, u64, u64)> = Vec::new();
        let mut cur_kids: Vec<Key> = Vec::new();
        let (mut cur_line_w, mut cur_used_w, mut cur_h) = (0_u64, 0_u64, 0_u64);
        for &child in &node.children {
            let d = rules::DATA[usize::from(self.node(child).data)];
            let cw = pixels(layout[&child].rect[2], scale);
            let ch = pixels(layout[&child].rect[3], scale);
            let breaks = !cur_kids.is_empty()
                && (d.is_break() || cur_line_w.saturating_add(gap).saturating_add(cw) > inner_w);
            if breaks {
                lines.push((std::mem::take(&mut cur_kids), cur_used_w, cur_h));
                (cur_line_w, cur_used_w, cur_h) = (0, 0, 0);
            }
            if !cur_kids.is_empty() {
                cur_line_w = cur_line_w.saturating_add(gap);
            }
            cur_line_w = cur_line_w.saturating_add(cw);
            cur_used_w = cur_used_w.saturating_add(cw);
            cur_h = cur_h.max(ch);
            cur_kids.push(child);
        }
        if !cur_kids.is_empty() {
            lines.push((cur_kids, cur_used_w, cur_h));
        }

        let total_cross: u64 = lines.iter().map(|l| l.2).sum::<u64>()
            + line_gap * (lines.len() as u64).saturating_sub(1);
        let free_cross = inner_h.saturating_sub(total_cross);
        let line_before = main_before(rules::main(sum / 6), free_cross, lines.len());

        let mut at_y = top;
        for ((kids, used_w, thickness), lead_y) in lines.into_iter().zip(line_before) {
            at_y += lead_y;
            let free_main =
                inner_w.saturating_sub(used_w + gap * (kids.len() as u64).saturating_sub(1));
            let child_before = main_before(rules::main(sum), free_main, kids.len());
            let mut at_x = left;
            for (child, lead_x) in kids.into_iter().zip(child_before) {
                at_x += lead_x;
                let data = rules::DATA[usize::from(self.node(child).data)];
                let laid = layout.get_mut(&child).expect("a wrap measures every child");
                let room = thickness.saturating_sub(pixels(laid.rect[3], scale));
                let across = at_y
                    + match rules::child_cross(wrap.cross, data) {
                        Cross::Start | Cross::Stretch | Cross::Baseline => 0,
                        Cross::End => room,
                        Cross::Center => room - room / 2,
                    };
                laid.rect[0] = snap(at_x as f32 / scale, scale);
                laid.rect[1] = snap(across as f32 / scale, scale);
                at_x += pixels(laid.rect[2], scale) + gap;
            }
            at_y += thickness + line_gap;
        }
    }

    /// A root's `Stack` placed from scratch with alignment, `SelfAlign`,
    /// `padding`, and `POSITIONED` children using signed device-pixel insets.
    fn place_stack_box(&self, key: Key, sum: u64, layout: &mut BTreeMap<Key, Laid>) {
        let scale = self.screen.scale();
        let node = self.node(key);
        let stack = rules::stack_box(node.spec.kind.get()).align(rules::stack_align(sum));
        let rect = layout[&key].rect;
        let left = pixels(stack.padding.left, scale);
        let right = pixels(stack.padding.right, scale);
        let top = pixels(stack.padding.top, scale);
        let bottom = pixels(stack.padding.bottom, scale);
        let width = pixels(rect[2], scale).saturating_sub(left + right);
        let height = pixels(rect[3], scale).saturating_sub(top + bottom);
        for &child in &node.children {
            let data = rules::DATA[usize::from(self.node(child).data)];
            let bp = rules::BOXES[usize::from(self.node(child).boxp)];
            let laid = layout
                .get_mut(&child)
                .expect("a stack measures every child");
            let cw = pixels(laid.rect[2], scale);
            let ch = pixels(laid.rect[3], scale);
            let ax = stack_resolve_align(stack.align.horizontal, data.align.x());
            let ay = stack_resolve_align(stack.align.vertical, data.align.y());
            let (x, y) = if !data.is_positioned() {
                (
                    (left + stack_lead(ax, width.saturating_sub(cw))) as i64,
                    (top + stack_lead(ay, height.saturating_sub(ch))) as i64,
                )
            } else {
                let x = if bp.has_left() {
                    (left as i64).saturating_add(signed_pixels(bp.inset[0], scale))
                } else if bp.has_right() {
                    (left as i64)
                        .saturating_add(width as i64)
                        .saturating_sub(signed_pixels(bp.inset[2], scale))
                        .saturating_sub(cw as i64)
                } else {
                    (left + stack_lead(ax, width.saturating_sub(cw))) as i64
                };
                let y = if bp.has_top() {
                    (top as i64).saturating_add(signed_pixels(bp.inset[1], scale))
                } else if bp.has_bottom() {
                    (top as i64)
                        .saturating_add(height as i64)
                        .saturating_sub(signed_pixels(bp.inset[3], scale))
                        .saturating_sub(ch as i64)
                } else {
                    (top + stack_lead(ay, height.saturating_sub(ch))) as i64
                };
                (x, y)
            };
            laid.rect[0] = snap(x as f32 / scale, scale);
            laid.rect[1] = snap(y as f32 / scale, scale);
        }
    }

    /// Whether the last frame laid out, with the sidebar 180 or 189 wide
    /// (A5's), a wrapping label soft-wrapped at a width the sidebar sets:
    /// under a flex child of a root with a sidebar child that keeps its
    /// width (not a flex child: the row splits what the sidebar leaves),
    /// with some width left to it, not under a sidebar, and its height
    /// strictly inside its
    /// constraints, so its lines show in its rect. A label whose Measure
    /// waits for the next frame is left out: its rect is from older reads.
    fn wraps_beside_sidebar(&self) -> bool {
        if !matches!(self.values.sidebar, 180 | 189) {
            return false;
        }
        // A laid-out node's root's child above it (or itself), and whether
        // a sidebar is on the way up, the root's child included.
        let top = |key: Key| {
            let (mut at, mut sidebar) = (key, false);
            loop {
                sidebar |= self.node(at).reads_sidebar();
                match self.node(at).parent {
                    Some(parent) if self.node(parent).parent.is_some() => at = parent,
                    _ => return (at, sidebar),
                }
            }
        };
        let roots: BTreeSet<Key> = self
            .layout
            .keys()
            .filter(|&&key| {
                let node = self.node(key);
                node.reads_sidebar()
                    && rules::DATA[usize::from(node.data)].flex == 0
                    && node.parent.is_some_and(|p| {
                        let parent = self.node(p);
                        parent.parent.is_none()
                            && rules::root_kind(parent.spec.kind.get()) == rules::RootKind::Flex
                    })
            })
            .filter_map(|&key| self.node(key).parent)
            .collect();
        let scale = self.screen.scale();
        self.layout.iter().any(|(&key, laid)| {
            let node = self.node(key);
            let height = laid.rect[3];
            if node.text() != Some(WRAP)
                || laid.inner.max.width <= 0.0
                || !(laid.inner.min.height < height && height < laid.inner.max.height)
                || self.deferred.contains(&(key, MEASURE))
            {
                return false;
            }
            let (child, sidebar) = top(key);
            let child = self.node(child);
            let flex = rules::DATA[usize::from(child.data)].flex > 0;
            let sum = sum(&node.reads[MEASURE as usize], &self.values, node.props);
            let kind = node.spec.kind.get();
            child.parent.is_some_and(|root| roots.contains(&root))
                && flex
                && !sidebar
                && self
                    .text
                    .wraps(&Words { kind, sum }.to_string(), WRAP, laid.inner, scale)
        })
    }

    /// Whether the last frame laid out a cut leaf cut in its rect: its
    /// shape narrower than its unbounded one, and its rect as wide as the
    /// cut shape and narrower than its max (no child and no clamp set
    /// it). A leaf whose Measure waits for the next frame is left out.
    fn cuts_in_view(&self) -> bool {
        let scale = self.screen.scale();
        let free = Constraints::loose(Size::new(f32::INFINITY, f32::INFINITY));
        self.layout.iter().any(|(&key, laid)| {
            let node = self.node(key);
            if node.text() != Some(CUT)
                || laid.rect[2] >= laid.inner.max.width
                || self.deferred.contains(&(key, MEASURE))
            {
                return false;
            }
            let sum = sum(&node.reads[MEASURE as usize], &self.values, node.props);
            let text = Words {
                kind: node.spec.kind.get(),
                sum,
            }
            .to_string();
            let cut = self.text.size(&text, CUT, laid.inner, scale).width;
            pixels(laid.rect[2], scale) == pixels(cut, scale)
                && cut < self.text.size(&text, CUT, free, scale).width
        })
    }

    /// `key`'s rect: its layout's, or all 0 while unmeasured.
    fn rect(&self, key: Key) -> [f32; 4] {
        self.layout.get(&key).map_or([0.0; 4], |laid| laid.rect)
    }

    /// The target a hit at `at` finds on the last frame's layout, by the
    /// dispatch module's rule: the `OVERLAY` roots, then the others, each
    /// last to first; a node takes hits only inside its rect, and so does
    /// its subtree; its children last to first; the deepest `POINTER`
    /// node. The window's own root takes none.
    fn hit(&self, at: Point) -> Option<Key> {
        let roots = if self.pops.has_roots() {
            self.pops.order()
        } else {
            &self.roots
        };
        for overlay in [true, false] {
            for &root in roots.iter().rev() {
                // A pop-up's root is an overlay root, skipped while inert.
                if self.pop_root(root) {
                    if overlay && let Some(hit) = self.pop_hit(root, at) {
                        return Some(hit);
                    }
                    continue;
                }
                if self.node(root).spec.flags.contains(NodeFlags::OVERLAY) == overlay
                    && let Some(target) = self.hit_under(root, Point::ZERO, at)
                {
                    return Some(target);
                }
            }
        }
        None
    }

    fn hit_under(&self, key: Key, base: Point, at: Point) -> Option<Key> {
        let [x, y, width, height] = self.rect(key);
        let origin = Point::new(base.x + x, base.y + y);
        let inside = at.x >= origin.x
            && at.x < origin.x + width
            && at.y >= origin.y
            && at.y < origin.y + height;
        if !inside {
            return None;
        }
        let node = self.node(key);
        node.children
            .iter()
            .rev()
            .find_map(|&child| self.hit_under(child, origin, at))
            .or_else(|| node.spec.flags.contains(NodeFlags::POINTER).then_some(key))
    }

    /// `key`'s top-left corner in the window, summed from its root down as
    /// the hit rule sums it; with `far`, its exclusive bottom-right one.
    fn corner(&self, key: Key, far: bool) -> Point {
        let mut path = vec![key];
        while let Some(parent) = path.last().and_then(|&key| self.node(key).parent) {
            path.push(parent);
        }
        let origin = path.iter().rev().fold(Point::ZERO, |base, &key| {
            let [x, y, ..] = self.rect(key);
            Point::new(base.x + x, base.y + y)
        });
        let [_, _, width, height] = self.rect(key);
        if far {
            Point::new(origin.x + width, origin.y + height)
        } else {
            origin
        }
    }

    /// `key`'s centre in the window.
    fn centre(&self, key: Key) -> Point {
        let [_, _, width, height] = self.rect(key);
        let mut centre = Point::new(width / 2.0, height / 2.0);
        let mut at = Some(key);
        while let Some(key) = at {
            let [x, y, ..] = self.rect(key);
            centre = Point::new(centre.x + x, centre.y + y);
            at = self.node(key).parent;
        }
        centre
    }

    /// Whether `parent` or an ancestor of it, short of its root, has
    /// `OVERLAY` under a plain root. Under an overlay root every level has
    /// it (it is inherited at mount) and all draw in its band, so none is
    /// nested.
    fn nested_overlay(&self, parent: Option<Key>) -> bool {
        let mut at = parent;
        let mut nested = false;
        while let Some(key) = at {
            let node = self.node(key);
            let overlay = node.spec.flags.contains(NodeFlags::OVERLAY);
            if node.parent.is_none() {
                return nested && !overlay;
            }
            nested |= overlay;
            at = node.parent;
        }
        nested
    }

    /// Whether `parent`'s root is an overlay root.
    fn under_overlay_root(&self, parent: Option<Key>) -> bool {
        let mut at = parent;
        while let Some(key) = at {
            let node = self.node(key);
            if node.parent.is_none() {
                return node.spec.flags.contains(NodeFlags::OVERLAY);
            }
            at = node.parent;
        }
        false
    }

    /// Whether a node below `key` has `POINTER`.
    fn pointer_below(&self, key: Key) -> bool {
        self.node(key).children.iter().any(|&child| {
            self.node(child).spec.flags.contains(NodeFlags::POINTER) || self.pointer_below(child)
        })
    }

    /// `flags` for a node under `parent`, kept to the hit rule: no
    /// `POINTER` node at or under a nested `OVERLAY` node (under a plain
    /// root). `below`: a node in its subtree has `POINTER`.
    fn hit_rule(&self, parent: Option<Key>, below: bool, mut flags: NodeFlags) -> NodeFlags {
        if self.nested_overlay(parent) {
            flags.remove(NodeFlags::POINTER);
        }
        if parent.is_some()
            && flags.contains(NodeFlags::OVERLAY)
            && !self.under_overlay_root(parent)
        {
            if below {
                flags.remove(NodeFlags::OVERLAY);
            } else {
                flags.remove(NodeFlags::POINTER);
            }
        }
        flags
    }

    /// The segment root at or above `key`: every model root is a table
    /// root, so one is always met.
    fn root_of(&self, key: Key) -> Key {
        let mut at = key;
        while !self.node(at).spec.flags.contains(NodeFlags::ORIGIN) {
            at = self
                .node(at)
                .parent
                .expect("every model root is a segment root");
        }
        at
    }

    /// Every painting node's segment after the last frame, as the painter
    /// records it: what its last Paint drew, at its offset from its root
    /// now (its own and those of the nodes between summed in whole device
    /// pixels, divided by the scale once), at its size now. A node that
    /// should have re-painted after a move or a resize shows here.
    fn expected(&self) -> BTreeMap<Key, Expect> {
        let scale = self.screen.scale();
        let mut expected = BTreeMap::new();
        for &key in &self.live {
            let node = self.node(key);
            let Some(&sum) = self.painted.get(&key) else {
                continue;
            };
            let root = self.root_of(key);
            let base = if root == key {
                [0.0; 2]
            } else {
                let mut sum = [0.0f32; 2];
                let mut at = key;
                while at != root {
                    let rect = self.rect(at);
                    sum[0] += (rect[0] * scale).round();
                    sum[1] += (rect[1] * scale).round();
                    at = self.node(at).parent.expect("below its root");
                }
                [sum[0] / scale, sum[1] / scale]
            };
            let rect = self.rect(key);
            let text = node.text().and_then(|style| {
                let laid = self.layout.get(&key)?;
                let words = Words {
                    kind: node.spec.kind.get(),
                    sum,
                };
                let paint = Paint::slot(((sum >> 3) & 0xff) as u16);
                Some((style, words.to_string(), laid.inner, paint))
            });
            expected.insert(
                key,
                Expect {
                    root,
                    base,
                    strokes: strokes(sum, Size::new(rect[2], rect[3])).collect(),
                    text,
                    overlay: node.spec.flags.contains(NodeFlags::OVERLAY),
                },
            );
        }
        expected
    }

    /// The live nodes' reserves, summed.
    fn totals(&self) -> ReserveTotals {
        let mut totals = ReserveTotals::default();
        for &key in &self.live {
            let reserve = self.node(key).spec.reserve;
            totals.record_bytes += u64::from(reserve.record_bytes());
            totals.runs += u64::from(reserve.runs());
            totals.glyphs += u64::from(reserve.glyphs());
            totals.given_runs += u64::from(reserve.given_runs());
        }
        totals
    }

    /// The live nodes' rows, origin rows included, summed.
    fn rows(&self) -> u32 {
        self.live
            .iter()
            .map(|&key| {
                let spec = self.node(key).spec;
                u32::from(spec.rows) + u32::from(spec.flags.contains(NodeFlags::ORIGIN))
            })
            .sum()
    }

    /// The flags a node mounted under `parent` with `spec` takes: the
    /// spec's own but ORIGIN and PAINTS; OVERLAY from the spec, its
    /// segment or the parent; ORIGIN for a root (every model root is a
    /// table root), a segment root or an overlay segment; PAINTS for a
    /// segment.
    fn mount_flags(&self, parent: Option<Key>, spec: MountSpec) -> NodeFlags {
        let mut flags = NodeFlags::from_bits(
            spec.flags.bits() & !(NodeFlags::ORIGIN.bits() | NodeFlags::PAINTS.bits()),
        );
        let segment = spec.segment;
        if parent.is_some_and(|parent| self.node(parent).spec.flags.contains(NodeFlags::OVERLAY))
            || segment.is_some_and(|segment| segment.overlay)
        {
            flags.insert(NodeFlags::OVERLAY);
        }
        if parent.is_none() || segment.is_some_and(|segment| segment.root || segment.overlay) {
            flags.insert(NodeFlags::ORIGIN);
        }
        if segment.is_some() {
            flags.insert(NodeFlags::PAINTS);
        }
        flags
    }

    /// Ops that build this tree from nothing: each root, then each node's
    /// children in order, depth first, each placed last; then each node's
    /// read lists, phase write, parent data (where not its kind's) and
    /// props.
    pub fn rebuild(&self) -> Vec<Op> {
        let mut ops = Vec::with_capacity(self.live.len());
        let mut stack: Vec<Key> = self.roots.iter().rev().copied().collect();
        let mut then = Vec::new();
        while let Some(key) = stack.pop() {
            let node = self.node(key);
            ops.push(Op::Mount {
                key,
                parent: node.parent,
                at: Place::End,
                spec: node.spec,
            });
            for (lane, reads) in node.reads.iter().enumerate() {
                if !reads.is_empty() {
                    let mut srcs = [Src::Cell(0); READS];
                    srcs[..reads.len()].copy_from_slice(reads);
                    then.push(Op::Reads {
                        key,
                        lane: lane as u8,
                        srcs,
                        len: reads.len() as u8,
                    });
                }
            }
            if let Some((lane, cell)) = node.write {
                then.push(Op::PhaseWrite { key, lane, cell });
            }
            if node.data != rules::data(node.spec.kind.get()) {
                then.push(Op::Data {
                    key,
                    data: node.data,
                });
            }
            if node.boxp != 0 {
                then.push(Op::Box {
                    key,
                    boxp: node.boxp,
                });
            }
            if node.props != 0 {
                then.push(Op::Rebind {
                    key,
                    props: node.props,
                });
            }
            stack.extend(node.children.iter().rev());
        }
        ops.extend(then);
        ops
    }
}

impl Verbs for Reference {
    fn mount(&mut self, key: Key, parent: Option<Key>, at: Place, mut spec: MountSpec) {
        spec.flags = self.mount_flags(parent, spec);
        let depth = parent.map_or(0, |parent| self.node(parent).depth + 1);
        // A row (a root) measures every child; a column skips some.
        let hidden = parent.is_some_and(|parent| {
            let parent = self.node(parent);
            parent.hidden || (parent.parent.is_some() && rules::hidden(spec.kind.get()))
        });
        self.mark_parent(parent);
        let siblings = self.siblings_mut(parent);
        let index = Self::index(siblings, at);
        siblings.insert(index, key);
        let slot = key as usize;
        if self.nodes.len() <= slot {
            self.nodes.resize(slot + 1, None);
        }
        let keyed = parent.is_some_and(|parent| rules::keyed(self.node(parent).spec.kind.get()));
        self.nodes[slot] = Some(Node {
            parent,
            children: Vec::new(),
            depth,
            spec,
            reads: Default::default(),
            write: None,
            spin: 0,
            hidden,
            data: rules::data(spec.kind.get()),
            boxp: 0,
            keyed,
            props: 0,
            items: 0,
            charged: Vec::new(),
        });
        self.live.push(key);
        self.due.extend((0..LANES as u8).map(|lane| (key, lane)));
        self.pops_mounted(key, parent, at, spec.kind.get());
    }

    fn unmount(&mut self, key: Key, removed: &mut Vec<Key>) {
        let parent = self.node(key).parent;
        self.mark_parent(parent);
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
            if self.origin_rows.remove(&gone).is_some() || self.node(gone).spec.rows > 0 {
                self.rows_removed = true;
            }
            let items = self.node(gone).items;
            self.items_unmounted += usize::from(items);
            for at in 0..items {
                self.runner.entries.remove(&Id::Item(gone, at));
            }
            self.runner.entries.remove(&Id::Node(gone));
            self.nodes[gone as usize] = None;
            self.painted.remove(&gone);
            self.due.retain(|&(key, _)| key != gone);
            self.deferred.retain(|&(key, _)| key != gone);
            self.spun.remove(&gone);
            for writer in &mut self.writers {
                if *writer == Some(gone) {
                    *writer = None;
                }
            }
        }
        let nodes = &self.nodes;
        self.live.retain(|&key| nodes[key as usize].is_some());
        let gone = removed[start..].to_vec();
        self.pops_unmounted(&gone);
    }

    fn move_to(&mut self, key: Key, at: Place) {
        if matches!(at, Place::Before(anchor) | Place::After(anchor) if anchor == key) {
            return;
        }
        let parent = self.node(key).parent;
        let siblings = self.siblings_mut(parent);
        let before = siblings.clone();
        siblings.retain(|&sibling| sibling != key);
        let index = Self::index(siblings, at);
        siblings.insert(index, key);
        if *siblings != before {
            self.mark_parent(parent);
        }
        if parent.is_none() {
            self.place_root(key, at);
        }
    }

    fn set_flags(&mut self, key: Key, flags: NodeFlags) {
        let spec = &mut self.node_mut(key).spec;
        let fixed = spec.flags.bits() & NodeFlags::AT_MOUNT.bits();
        spec.flags = NodeFlags::from_bits(fixed | (flags.bits() & !NodeFlags::AT_MOUNT.bits()));
    }

    fn set_reserve(&mut self, key: Key, reserve: RecordReserve) {
        self.node_mut(key).spec.reserve = reserve;
    }

    /// Paint and Props run again: records and rows name the old block.
    fn set_rows(&mut self, key: Key, rows: u8) {
        self.node_mut(key).spec.rows = rows;
        self.due.insert((key, PAINT));
        self.due.insert((key, PROPS));
    }

    fn store(&mut self, cell: u8, value: u64) {
        if std::mem::replace(&mut self.values.cells[cell as usize], value) != value {
            self.marked.insert(Src::Cell(cell));
        }
    }

    fn set(&mut self, local: u8, value: u64) {
        if std::mem::replace(&mut self.values.locals[local as usize], value) != value {
            self.marked.insert(Src::Local(local));
        }
    }

    fn push(&mut self, inbox: u8, local: u8, value: u64) {
        self.events[inbox as usize].push_back((local, value));
    }

    fn peer(&mut self, _peer: u8, _cell: u8) {}

    /// The pointer's mark re-runs every reader of an extra local, and of
    /// the extra memo.
    fn swap(&mut self, values: [u64; EXTRA]) {
        self.values.extra = values;
        self.marked.extend((0..EXTRA as u8).map(Src::Extra));
        self.marked.insert(Src::ExtraMemo);
    }

    fn reads(&mut self, key: Key, lane: u8, srcs: &[Src]) {
        self.node_mut(key).reads[lane as usize] = srcs.to_vec();
        self.due.insert((key, lane));
    }

    fn phase_write(&mut self, key: Key, lane: u8, cell: u8) {
        if let Some(old) = self.writers[cell as usize].replace(key)
            && old != key
        {
            self.node_mut(old).write = None;
        }
        if let Some((_, was)) = self.node_mut(key).write.replace((lane, cell))
            && was != cell
        {
            self.writers[was as usize] = None;
        }
        self.due.insert((key, lane));
    }

    fn spin(&mut self, key: Key, frames: u8) {
        self.node_mut(key).spin = frames;
    }

    /// As `Phases::set_viewport`: a new root size or scale marks every
    /// root's Measure, and a new scale every commit's miss.
    fn viewport(&mut self, screen: Screen) {
        let rescale = screen.halves != self.screen.halves;
        let changed = rescale || screen.root() != self.screen.root();
        if changed {
            self.roots_marked = true;
            self.rescale |= rescale;
        }
        self.screen = screen;
        // `Phases::set_viewport` owes the pop-ups that close on a resize
        // at once: the step's dispatch delivers them before its frame.
        if changed {
            self.pops_resized();
        }
    }

    fn sidebar(&mut self, width: u16) {
        if std::mem::replace(&mut self.values.sidebar, u64::from(width)) != u64::from(width) {
            self.marked.insert(Src::Sidebar);
        }
    }

    /// As `BuildCx::set_parent_data`: new data marks the parent.
    fn data(&mut self, key: Key, data: u8) {
        let node = self.node_mut(key);
        if std::mem::replace(&mut node.data, data) != data {
            let parent = node.parent;
            self.mark_parent(parent);
        }
    }

    /// As `BuildCx::set_box_props`: bounds changes mark `key`'s Measure,
    /// inset changes mark its parent's Measure and Place, and removing the
    /// box sets `rebox` for its next commit run when that commit ran under
    /// other inner constraints (a pending `rebox` stays set across a re-add).
    fn box_props(&mut self, key: Key, boxp: u8) {
        let old = std::mem::replace(&mut self.node_mut(key).boxp, boxp);
        if old == boxp {
            return;
        }
        let old_p = rules::BOXES[usize::from(old)];
        let new_p = rules::BOXES[usize::from(boxp)];
        let bounds_changed =
            old_p.min != new_p.min || old_p.max != new_p.max || old_p.aspect != new_p.aspect;
        let inset_changed = old_p.set != new_p.set || old_p.inset != new_p.inset;
        if bounds_changed {
            self.due.insert((key, MEASURE));
        }
        if inset_changed {
            self.mark_parent(self.node(key).parent);
        }
        let entry = self.runner.entry(Id::Node(key));
        if boxp == 0 && entry.committed.is_some() && entry.inner != entry.committed {
            entry.rebox = true;
        }
    }

    /// Unequal props re-run the lanes whose reads name them (an
    /// unmeasured node's Measure never ran, so it read none).
    fn rebind(&mut self, key: Key, props: u64) {
        let node = self.node_mut(key);
        if std::mem::replace(&mut node.props, props) == props {
            return;
        }
        let hidden = node.hidden;
        let lanes: Vec<u8> = (0..LANES as u8)
            .filter(|&lane| {
                node.reads[lane as usize].contains(&Src::Props) && !(hidden && lane == MEASURE)
            })
            .collect();
        self.due.extend(lanes.into_iter().map(|lane| (key, lane)));
    }

    fn reorder(&mut self, parent: Key, how: u8) {
        let children = &mut self.node_mut(parent).children;
        let before = children.clone();
        reorder(children, how);
        if *children != before {
            self.mark_parent(Some(parent));
        }
    }

    fn fire(&mut self, local: u8, value: u64) {
        self.set(local, value);
    }

    fn memo_input(&mut self, input: u8, value: u64) {
        if std::mem::replace(&mut self.values.inputs[input as usize], value) != value {
            self.marked.insert(Src::Input(input));
        }
    }

    fn palette(&mut self, first: u16, entries: &[PaletteEntry]) {
        let (start, end) = (usize::from(first), usize::from(first) + entries.len());
        let grew = self.palette.len() < end;
        let bits = |e: &PaletteEntry| e.rgba.map(f32::to_bits);
        if !grew
            && self.palette[start..end]
                .iter()
                .zip(entries)
                .all(|(a, b)| bits(a) == bits(b))
        {
            return;
        }
        if grew {
            self.palette.resize(end, PaletteEntry::default());
        }
        self.palette[start..end].copy_from_slice(entries);
        self.palette_set = true;
    }

    /// As `Phases::frame` with `full`: every mounted node's Props is
    /// marked at the frame's start.
    fn full(&mut self) {
        self.full = true;
    }

    fn portal(&mut self, owner: Key, edit: portals::Edit) {
        self.edit_portal(owner, edit);
    }

    fn owned(&mut self, pane: Key, value: u8) {
        self.write_owned(pane, value);
    }
}

/// The world's memos that read `src`, directly or through another memo.
const fn memos_over(src: Src) -> &'static [u8] {
    match src {
        Src::Input(0) => &[0, 2],
        Src::Input(_) | Src::Cell(1) => &[1, 2],
        Src::Phase(0) => &[3],
        _ => &[],
    }
}

/// One of the world's off-thread cells.
#[derive(Clone)]
enum Cell {
    Latest(Latest<u64>),
    Shared(Shared<u64>),
}

impl Cell {
    /// This cell in `changes`' window.
    fn subscribe(&self, changes: &Changes) -> Self {
        match self {
            Self::Latest(cell) => Self::Latest(cell.subscribe(changes).expect("a free slot")),
            Self::Shared(cell) => Self::Shared(cell.subscribe(changes).expect("a free slot")),
        }
    }
}

/// A cell's writer.
enum Tx {
    Latest(LatestTx<u64>),
    Shared(SharedTx<u64>),
}

impl Tx {
    fn store(&mut self, value: u64) {
        match self {
            Self::Latest(tx) => {
                tx.store(value);
            }
            Self::Shared(tx) => {
                tx.store(value);
            }
        }
    }

    /// This writer, if it is a `Shared`'s.
    const fn shared_mut(&mut self) -> Option<&mut SharedTx<u64>> {
        match self {
            Self::Shared(tx) => Some(tx),
            Self::Latest(_) => None,
        }
    }
}

/// The world's cell `k`, of its kind, holding `value`, and its writer.
fn cell(changes: &Changes, k: u8, value: u64) -> (Cell, Tx) {
    match k {
        SEVERAL_LATEST => {
            let (cell, tx) = Latest::with_windows(changes, WINDOWS, value);
            (Cell::Latest(cell), Tx::Latest(tx))
        }
        SHARED => {
            let (cell, tx) = Shared::new(changes, value);
            (Cell::Shared(cell), Tx::Shared(tx))
        }
        SEVERAL_SHARED => {
            let (cell, tx) = Shared::with_windows(changes, WINDOWS, value);
            (Cell::Shared(cell), Tx::Shared(tx))
        }
        _ => {
            let (cell, tx) = Latest::new(changes, value);
            (Cell::Latest(cell), Tx::Latest(tx))
        }
    }
}

kui_core::state! {
    /// The state [`Op::Swap`] replaces, and its memo
    /// ([`Values::extra_memo`]).
    struct Extra {
        locals: [Local<u64>; EXTRA],
        sum: Memo<u64>,
    }
}

impl Extra {
    /// A new extra state's fields, holding `values`.
    fn make(cx: &mut StateCx<'_, Self>, values: [u64; EXTRA]) -> Self {
        Self {
            locals: values.map(|value| cx.local(value)),
            sum: cx.memo(extra_memo),
        }
    }
}

/// The extra state's memo ([`Values::extra_memo`]).
fn extra_memo(rd: &Rd<'_, lane::Memo>, extra: StateId<Extra>) -> u64 {
    let locals = &rd.state(extra).locals;
    (*rd.local(&locals[0]) + *rd.local(&locals[1])) % 2
}

/// The world's memo `M` ([`Values::memo`]), over the world's sources.
fn world_memo<const M: u8>(rd: &Rd<'_, lane::Memo>, world: StateId<World>) -> u64 {
    let world = rd.state(world);
    match M {
        0 => world.read(rd, Src::Input(0)) % 2,
        1 => (world.read(rd, Src::Cell(1)) + world.read(rd, Src::Input(1))) % 3,
        2 => (world.read(rd, Src::Memo(0)) + world.read(rd, Src::Memo(1))) % 2,
        _ => world.read(rd, Src::Phase(0)) % 3,
    }
}

kui_core::state! {
    /// The live window's world: its cells (the `Latest`s, cells 0 to
    /// [`SEVERAL_LATEST`], then the `Shared`s), locals, phase locals and
    /// extra state, and the structure ops its root applies.
    struct World {
        latest: Box<[Latest<u64>]>,
        shared: Box<[Shared<u64>]>,
        locals: [Local<u64>; LOCALS],
        phase: [Local<u64>; PHASE],
        /// The extra state: a read of its locals reads this first.
        extra: Local<StateId<Extra>>,
        /// The sidebars' width, in logical units.
        sidebar: Local<u64>,
        /// The memos' inputs ([`Op::MemoInput`]).
        inputs: [Local<u64>; INPUTS],
        /// The world's memos ([`Values::memo`]).
        memos: [Memo<u64>; MEMOS],
        /// The step's number and its structure ops.
        ops: Local<(u64, Vec<Op>)>,
    }
}

/// The world's cells by kind: the `Latest`s, then the `Shared`s.
type Cells = (Box<[Latest<u64>]>, Box<[Shared<u64>]>);

impl World {
    /// The world's cells, from [`cell`]'s, by kind.
    fn cells(cells: Vec<Cell>) -> Cells {
        let (mut latest, mut shared) = (Vec::new(), Vec::new());
        for cell in cells {
            match cell {
                Cell::Latest(cell) => latest.push(cell),
                Cell::Shared(cell) => shared.push(cell),
            }
        }
        assert_eq!(latest.len(), usize::from(SHARED), "the Latests come first");
        (latest.into_boxed_slice(), shared.into_boxed_slice())
    }

    /// Cell `k`'s id.
    fn cell_id(&self, k: u8) -> CellId {
        match k.checked_sub(SHARED) {
            None => self.latest[k as usize].id(),
            Some(k) => self.shared[k as usize].id(),
        }
    }

    fn read<L: Lane>(&self, rd: &Rd<'_, L>, src: Src) -> u64 {
        match src {
            Src::Cell(k) => match k.checked_sub(SHARED) {
                None => rd.latest(&self.latest[k as usize]),
                Some(k) => *rd.shared(&self.shared[k as usize]),
            },
            Src::Local(k) => *rd.local(&self.locals[k as usize]),
            Src::Phase(k) => *rd.local(&self.phase[k as usize]),
            Src::Extra(k) => {
                let extra = *rd.local(&self.extra);
                *rd.local(&rd.state(extra).locals[k as usize])
            }
            Src::Sidebar => *rd.local(&self.sidebar),
            Src::Props => *rd.props::<u64>(),
            Src::Input(k) => *rd.local(&self.inputs[k as usize]),
            Src::Memo(m) => *rd.memo(&self.memos[m as usize]),
            Src::ExtraMemo => {
                let extra = *rd.local(&self.extra);
                *rd.memo(&rd.state(extra).sum)
            }
        }
    }
}

/// [`Op::Fire`]'s reducer: local `local` set to `value`.
fn set_local(cx: &mut ActionCx<'_>, world: StateId<World>, local: u8, value: u64) {
    cx.update(world, |world, marks| {
        world.locals[local as usize].set(marks, value);
    });
}

/// An inbox event: local `.0` set to `.1`.
fn apply_event(world: &mut World, marks: &mut Marks, event: &mut (u8, u64)) {
    world.locals[event.0 as usize].set(marks, event.1);
}

/// A phase write: phase local `cell` set to `value`.
fn phase_write(cell: u8, value: u64) -> impl FnOnce(&mut World, &mut Marks) + Send + 'static {
    move |world, marks| {
        world.phase[cell as usize].set(marks, value);
    }
}

/// A model node's live body: it reads its read list in each lane, keeps
/// what it saw, writes its phase local, lays its children out by the
/// [`rules`] (a root as a `Flex` row), draws its [`strokes`] when it has a
/// segment, and while it spins marks its own Build again. Measure takes
/// `&self`, so what a run keeps is in cells.
struct Leaf {
    world: StateId<World>,
    /// Its kind: the [`rules`] it lays out by.
    kind: u16,
    /// It is a root, so a row.
    root: bool,
    /// It was mounted with a segment: it draws.
    paints: bool,
    reads: [Vec<Src>; LANES],
    write: Option<(u8, u8)>,
    /// Builds still to mark its Build again ([`Op::Spin`]).
    spin: u8,
    /// The lanes run since the last check, as bits.
    ran: std::cell::Cell<u8>,
    seen: [RefCell<Vec<u64>>; LANES],
    /// The alternating control: every other run reads its list rotated
    /// (and keeps what it saw in list order).
    alternate: bool,
    turn: std::cell::Cell<bool>,
    /// A virtual list's items, first among its children.
    items: Vec<NodeId>,
    /// A painting text leaf's text width at its last Paint.
    painted: Painted,
    /// An owner's pop-up list ([`portals`]), what its last Build named
    /// open, and the refusals since the last look.
    decls: Vec<portals::LiveDecl>,
    opened: Vec<portals::Opened>,
    refused: RefCell<Vec<String>>,
}

/// A text leaf's text width at its last Paint (`PaintCx::text_width_px`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Painted {
    /// Its Paint has not run.
    Never,
    /// Its last Paint's width: `None` when it was unmeasured.
    At(Option<u32>),
}

impl Leaf {
    const fn new(
        world: StateId<World>,
        kind: u16,
        root: bool,
        alternate: bool,
        paints: bool,
    ) -> Self {
        Self {
            world,
            kind,
            root,
            items: Vec::new(),
            painted: Painted::Never,
            paints,
            reads: [const { Vec::new() }; LANES],
            write: None,
            spin: 0,
            ran: std::cell::Cell::new(0),
            seen: [const { RefCell::new(Vec::new()) }; LANES],
            alternate,
            turn: std::cell::Cell::new(false),
            decls: Vec::new(),
            opened: Vec::new(),
            refused: RefCell::new(Vec::new()),
        }
    }

    /// One run in `L`: returns the sum it read.
    fn run<L: Lane>(&self, rd: &Rd<'_, L>) -> u64 {
        let lane = L::BIT as usize;
        self.ran.set(self.ran.get() | 1 << lane);
        let world = rd.state(self.world);
        let reads = &self.reads[lane];
        let len = reads.len();
        let turn = self.turn.get();
        let shift = usize::from(self.alternate && turn && len > 1);
        self.turn.set(!turn);
        let mut seen = self.seen[lane].borrow_mut();
        seen.clear();
        seen.resize(len, 0);
        for at in 0..len {
            let at = (at + shift) % len;
            seen[at] = world.read(rd, reads[at]);
        }
        seen.iter().fold(0, |sum, &value| sum.wrapping_add(value))
    }

    /// The sum `L`'s reads see now, nothing kept (a recheck's run).
    fn sum<L: Lane>(&self, rd: &Rd<'_, L>) -> u64 {
        let world = rd.state(self.world);
        self.reads[L::BIT as usize]
            .iter()
            .fold(0, |sum, &src| sum.wrapping_add(world.read(rd, src)))
    }

    /// The phase local this lane writes, if any.
    fn writes(&self, lane: u8) -> Option<u8> {
        self.write.filter(|w| w.0 == lane).map(|w| w.1)
    }
}

impl Body for Leaf {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let sum = self.run(rd);
        if let Some(cell) = self.writes(BUILD) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
        if self.spin > 0 {
            self.spin -= 1;
            cx.dirty(rd.node(), LaneBits::from_bits(1 << BUILD));
        }
        if self.kind == portals::OWNER_KIND {
            let mut refused = Vec::new();
            portals::name_decls(cx, &self.decls, &mut self.opened, &mut refused);
            self.refused.get_mut().extend(refused);
        }
        if !self.root && rules::builder(self.kind) {
            let count = usize::from(rules::items(cx.constraints()));
            while self.items.len() > count {
                let item = self.items.pop().expect("counted");
                cx.unmount(item, |_| {}).expect("a list's item is mounted");
            }
            while self.items.len() < count {
                let at = self.items.last().map_or(At::Start, |&last| At::After(last));
                let spec = MountSpec::new(NodeKind::new(rules::ITEM_KIND));
                let item = cx
                    .mount(Some(rd.node()), at, spec, Item)
                    .expect("a list mounts its items");
                self.items.push(item);
            }
        }
    }

    /// A root: its row's. Any other: its measured children in a column
    /// under their kinds' constraints (a virtual list's items first, the
    /// rest in the room they leave; a two-pass parent's children each
    /// asked about at their committed constraints and under the rules'
    /// second question first), a text leaf's text below them through the
    /// window's engine, and its own size from theirs and its reads (a
    /// sidebar's width from the sidebar local, read first; a two-pass
    /// parent at least as wide as its widest second answer).
    fn measure(&self, rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        let sidebar = (!self.root && rules::sidebar(self.kind))
            .then(|| rd.state(self.world).read(rd, Src::Sidebar));
        let sum = self.run(rd);
        if let Some(cell) = self.writes(MEASURE) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
        if self.root {
            return match rules::root_kind(self.kind) {
                rules::RootKind::Flex => Body::measure(&rules::row(self.kind), rd, cx),
                rules::RootKind::Wrap => Body::measure(&rules::wrap(self.kind), rd, cx),
                rules::RootKind::Stack => Body::measure(&rules::stack_box(self.kind), rd, cx),
            };
        }
        let c = cx.constraints();
        let room = rules::room(c, self.items.len() as u8);
        let two_pass = rules::two_pass(self.kind);
        let (mut children, mut widest) = (Size::ZERO, 0.0_f32);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let kind = cx.nodes().node(child).map_or(0, |node| node.kind().get());
            if kind == rules::ITEM_KIND {
                let size = cx.measure(child, rules::inner(kind, c));
                children = rules::stack(children, size);
                continue;
            }
            if rules::hidden(kind) {
                continue;
            }
            let inner = rules::inner(kind, room);
            if two_pass {
                if let Some(at) = cx.committed(child) {
                    cx.size_of(child, at);
                }
                widest = widest.max(cx.size_of(child, rules::ask(c, sum, inner)).width);
            }
            let size = cx.measure(child, inner);
            children = rules::stack(children, size);
        }
        if let Some(style) = rules::text(self.kind) {
            let style = oracle_text().1[style];
            let words = Words {
                kind: self.kind,
                sum,
            };
            let text = cx.text_args(format_args!("{words}"), style);
            children = rules::stack(children, text.size);
        }
        let size = rules::size(self.kind, c, sum, sidebar, children);
        Size::new(size.width.max(widest), size.height)
    }

    /// A root: its row's, the main alignment from its reads. Any other:
    /// each child below the one before, from a top its reads pick.
    fn place(&mut self, rd: &Rd<'_, lane::Place>, cx: &mut PlaceCx<'_>) {
        let sum = self.run(rd);
        if let Some(cell) = self.writes(PLACE) {
            cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
        }
        if self.root {
            match rules::root_kind(self.kind) {
                rules::RootKind::Flex => {
                    let mut row = rules::row(self.kind).main(rules::main(sum));
                    row.place(rd, cx);
                }
                rules::RootKind::Wrap => {
                    let mut wrap = rules::wrap(self.kind)
                        .main(rules::main(sum))
                        .align_content(rules::main(sum / 6));
                    wrap.place(rd, cx);
                }
                rules::RootKind::Stack => {
                    let mut stack = rules::stack_box(self.kind).align(rules::stack_align(sum));
                    stack.place(rd, cx);
                }
            }
            return;
        }
        let width = cx.size().width;
        let mut y = rules::top(sum);
        let mut next = cx.first_child();
        while let Some(child) = next {
            next = cx.next_sibling(child);
            let size = cx.child_size(child);
            cx.place(child, rules::left(self.kind, width, size.width), y);
            y += size.height;
        }
    }

    /// Its strokes (only a leaf with a segment paints); a text leaf also
    /// keeps the width it draws its text at, which checks that a new width
    /// runs its Paint. A recheck draws the same and keeps and writes
    /// nothing.
    fn paint(&mut self, rd: &Rd<'_, lane::Paint>, cx: &mut PaintCx<'_>) {
        debug_assert!(self.paints, "a leaf with no segment is never painted");
        let sum = if cx.is_recheck() {
            self.sum(rd)
        } else {
            let sum = self.run(rd);
            if let Some(cell) = self.writes(PAINT) {
                cx.update(self.world, phase_write(cell, sum.wrapping_add(1)));
            }
            sum
        };
        if !cx.is_recheck() && !self.root && rules::text(self.kind).is_some() {
            self.painted = Painted::At(cx.text_width_px());
        }
        for stroke in strokes(sum, cx.size()) {
            match stroke {
                Stroke::Rect(rect, paint) => cx.fill_rect(rect, paint),
                Stroke::Line(a, b, width, paint) => cx.draw_line(a, b, width, paint),
            }
        }
        if !self.root
            && let Some(style) = rules::text(self.kind)
        {
            let style = oracle_text().1[style];
            let words = Words {
                kind: self.kind,
                sum,
            };
            let paint = Paint::slot(((sum >> 3) & 0xff) as u16);
            cx.text(
                [0.0, 0.0],
                format_args!("{words}"),
                style,
                Align2::LEFT_TOP,
                paint,
            );
        }
    }

    fn props(&mut self, rd: &Rd<'_, lane::Props>, _cx: &mut PropsCx<'_>) {
        self.run(rd);
    }
}

/// A virtual list's item ([`rules::item`]): it reads nothing.
struct Item;

impl Body for Item {
    fn measure(&self, _rd: &Rd<'_, lane::Measure>, cx: &mut MeasureCx<'_>) -> Size {
        rules::item(cx.constraints())
    }
}

/// Whether `id` is a virtual list's item, which no model node is.
fn is_item(nodes: &NodeTable, id: NodeId) -> bool {
    nodes
        .node(id)
        .is_some_and(|node| node.kind().get() == rules::ITEM_KIND)
}

/// What the root's Builds did since the last check.
#[derive(Default)]
struct Report {
    /// Keys the unmounts removed, children first, in op order.
    removed: Vec<Key>,
    /// Ids they retired.
    retired: Vec<NodeId>,
    /// Virtual list items among them (no model node, no key).
    items: usize,
    /// Row ids unmounts and row changes freed.
    freed_rows: Vec<PropId>,
    /// Ops the table refused.
    refused: Vec<String>,
}

/// The live window's root body: it reads the world's ops in Build and
/// applies each through `BuildCx`, keeping the keys' ids. A keyed
/// parent's children ([`rules::keyed`]) it keeps in a list of (key, props,
/// spec), and names them through `BuildCx::children_of` after each op that
/// changes the list or a props.
///
/// Its first Build stamps the clock it reads (`BuildCx::dispatched_at`,
/// `BuildCx::covered_epoch`), as a toast host starts a clock: the stamp
/// stays in the body, which nothing projects, and no op it applies may
/// depend on it, so a fresh window built from the model at another time
/// names the same tree (the fresh comparison holds it). The harness's
/// steps move its clock on by a refresh, so a later Build reads a later
/// value than the stamp ([`Summary::clock_moved`]).
#[derive(Default)]
struct Root {
    world: Option<StateId<World>>,
    /// The clock and covered epoch its first Build read.
    stamp: Option<(std::time::Instant, u32)>,
    /// A later Build read a later clock than the stamp.
    later: bool,
    /// The last step whose ops it applied.
    applied: u64,
    ids: Vec<Option<NodeId>>,
    keys: HashMap<NodeId, Key>,
    writers: [Option<Key>; PHASE],
    /// Each keyed parent's children, in order.
    lists: HashMap<Key, Vec<(Key, u64, MountSpec)>>,
    report: Report,
    /// New leaves alternate ([`plant_alternating`]).
    alternate: bool,
}

impl Root {
    /// `key`'s id, or a refusal noted.
    fn id(&mut self, key: Key, verb: &str) -> Option<NodeId> {
        let id = self.ids.get(key as usize).copied().flatten();
        if id.is_none() {
            self.report
                .refused
                .push(format!("{verb} {key}: the live side has no id for it"));
        }
        id
    }

    /// `at` among `parent`'s children: the start is past a virtual list's
    /// items.
    fn at(
        &mut self,
        cx: &mut BuildCx<'_>,
        parent: Option<NodeId>,
        at: Place,
        verb: &str,
    ) -> Option<At> {
        Some(match at {
            Place::Start => parent
                .and_then(|parent| cx.body_mut::<Leaf>(parent))
                .and_then(|list| list.items.last().copied())
                .map_or(At::Start, At::After),
            Place::End => At::End,
            Place::Before(anchor) => At::Before(self.id(anchor, verb)?),
            Place::After(anchor) => At::After(self.id(anchor, verb)?),
        })
    }

    fn leaf<'c>(&mut self, cx: &'c mut BuildCx<'_>, key: Key, verb: &str) -> Option<&'c mut Leaf> {
        let id = self.id(key, verb)?;
        let leaf = cx.body_mut::<Leaf>(id);
        if leaf.is_none() {
            self.report
                .refused
                .push(format!("{verb} {key}: {id:?} has no leaf"));
        }
        leaf
    }

    /// Mount `key`'s leaf under `parent` at `at`, with its kind's parent
    /// data.
    fn mount(
        &mut self,
        (key, parent, at, spec): (Key, Option<Key>, Place, MountSpec),
        world: StateId<World>,
        cx: &mut BuildCx<'_>,
    ) {
        let parent = match parent {
            None => None,
            Some(parent) => match self.id(parent, "mount") {
                Some(id) => Some((parent, id)),
                None => return,
            },
        };
        if let Some(parent) = parent.filter(|parent| Self::keyed(cx, parent.1)) {
            let list = self.lists.entry(parent.0).or_default();
            let keys: Vec<Key> = list.iter().map(|entry| entry.0).collect();
            list.insert(Reference::index(&keys, at), (key, 0, spec));
            self.reconcile(cx, world, parent);
            return;
        }
        let parent = parent.map(|parent| parent.1);
        let Some(at) = self.at(cx, parent, at, "mount") else {
            return;
        };
        let kind = spec.kind.get();
        let leaf = Leaf::new(
            world,
            kind,
            parent.is_none(),
            self.alternate,
            spec.segment.is_some(),
        );
        match cx.mount(parent, at, spec, leaf) {
            Ok(id) => {
                self.register(key, id);
                let data = rules::DATA[usize::from(rules::data(kind))];
                if let Err(error) = cx.set_parent_data(id, data) {
                    self.report
                        .refused
                        .push(format!("mount {key}'s data: {error}"));
                }
            }
            Err(error) => self.report.refused.push(format!("mount {key}: {error}")),
        }
    }

    /// Whether `id` is a keyed parent.
    fn keyed(cx: &BuildCx<'_>, id: NodeId) -> bool {
        cx.nodes()
            .node(id)
            .is_some_and(|node| rules::keyed(node.kind().get()))
    }

    /// `id`'s parent, by key and id, if it is keyed.
    fn keyed_parent(&self, cx: &BuildCx<'_>, id: NodeId) -> Option<(Key, NodeId)> {
        let parent = cx.nodes().node(id)?.parent()?;
        Self::keyed(cx, parent)
            .then(|| (self.keys.get(&parent).copied().unwrap_or(UNKNOWN), parent))
    }

    /// `key` is `id` from now on.
    fn register(&mut self, key: Key, id: NodeId) {
        let slot = key as usize;
        if self.ids.len() <= slot {
            self.ids.resize(slot + 1, None);
        }
        self.ids[slot] = Some(id);
        self.keys.insert(id, key);
    }

    /// `node` was unmounted: its key, phase write and list go, and the
    /// report notes it (a virtual list's item has no model node).
    fn forget(&mut self, node: &Unmounted) {
        self.report.retired.push(node.id);
        self.report.freed_rows.extend(node.rows.iter());
        self.report.freed_rows.extend(node.origin);
        if node.kind.get() == rules::ITEM_KIND {
            self.report.items += 1;
            return;
        }
        // A pop-up's node is no model node: its key goes, unreported.
        if matches!(node.kind.get(), portals::POP_ROOT_KIND | portals::PANE_KIND) {
            if let Some(key) = self.keys.remove(&node.id)
                && let Some(slot) = self.ids.get_mut(key as usize)
            {
                *slot = None;
            }
            return;
        }
        let key = self.keys.remove(&node.id).unwrap_or(UNKNOWN);
        if let Some(slot) = self.ids.get_mut(key as usize) {
            *slot = None;
        }
        for writer in &mut self.writers {
            if *writer == Some(key) {
                *writer = None;
            }
        }
        self.lists.remove(&key);
        self.report.removed.push(key);
    }

    /// Name keyed parent `parent`'s children from its list, through
    /// `BuildCx::children_of`; a new child gets its kind's parent data, as
    /// a mount does.
    fn reconcile(&mut self, cx: &mut BuildCx<'_>, world: StateId<World>, parent: (Key, NodeId)) {
        let list = self.lists.get(&parent.0).map_or(&[][..], Vec::as_slice);
        let alternate = self.alternate;
        let (mut gone, mut named, mut refused) = (Vec::new(), Vec::new(), Vec::new());
        cx.children_of(
            parent.1,
            |node| gone.push(node),
            |kids| {
                for &(key, props, spec) in list {
                    let paints = spec.segment.is_some();
                    let leaf = || Leaf::new(world, spec.kind.get(), false, alternate, paints);
                    match kids.child_with(u64::from(key), spec, props, leaf) {
                        Ok(id) => named.push((key, id, spec.kind.get())),
                        Err(error) => refused.push(format!("reconcile {key}: {error}")),
                    }
                }
            },
        );
        for node in &gone {
            self.forget(node);
        }
        for (key, id, kind) in named {
            let new = self.ids.get(key as usize).copied().flatten() != Some(id);
            self.register(key, id);
            if new {
                let data = rules::DATA[usize::from(rules::data(kind))];
                if let Err(error) = cx.set_parent_data(id, data) {
                    refused.push(format!("reconcile {key}'s data: {error}"));
                }
            }
        }
        self.report.refused.extend(refused);
    }

    /// `key`'s place in its keyed parent's list.
    fn listed(&mut self, parent: Key, key: Key) -> Option<&mut Vec<(Key, u64, MountSpec)>> {
        let list = self.lists.get_mut(&parent)?;
        list.iter().any(|entry| entry.0 == key).then_some(list)
    }

    /// [`Op::Portal`]: owner `owner`'s list edited, its Build marked.
    fn portal(&mut self, cx: &mut BuildCx<'_>, owner: Key, edit: portals::Edit) {
        let Some(leaf) = self.leaf(cx, owner, "portal") else {
            return;
        };
        if let Err(error) = portals::edit_list(&mut leaf.decls, edit, &self.ids) {
            self.report.refused.push(error);
        }
        let id = self.ids[owner as usize].expect("a leaf has an id");
        cx.dirty(id, LaneBits::from_bits(1 << BUILD));
    }

    fn apply(&mut self, op: Op, world: StateId<World>, cx: &mut BuildCx<'_>) {
        let verb = op.name();
        match op {
            Op::Mount {
                key,
                parent,
                at,
                spec,
            } => self.mount((key, parent, at, spec), world, cx),
            Op::Data { key, data } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_parent_data(id, rules::DATA[usize::from(data)]) {
                    self.report.refused.push(format!("data {key}: {error}"));
                }
            }
            Op::Box { key, boxp } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_box_props(id, rules::BOXES[usize::from(boxp)]) {
                    self.report.refused.push(format!("box {key}: {error}"));
                }
            }
            Op::Unmount { key } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Some(parent) = self.keyed_parent(cx, id) {
                    if let Some(list) = self.listed(parent.0, key) {
                        list.retain(|entry| entry.0 != key);
                    }
                    self.reconcile(cx, world, parent);
                    return;
                }
                let mut gone = Vec::new();
                if let Err(error) = cx.unmount(id, |node| gone.push(node)) {
                    self.report.refused.push(format!("unmount {key}: {error}"));
                    return;
                }
                for node in &gone {
                    self.forget(node);
                }
            }
            Op::Move { key, at } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Some(parent) = self.keyed_parent(cx, id) {
                    self.move_listed(cx, world, parent, key, at);
                    return;
                }
                let parent = cx.nodes().node(id).and_then(|node| node.parent());
                let Some(at) = self.at(cx, parent, at, verb) else {
                    return;
                };
                if let Err(error) = cx.move_to(id, at) {
                    self.report.refused.push(format!("move {key}: {error}"));
                }
            }
            Op::Rebind { key, props } => self.rebind(cx, world, key, props),
            Op::Reorder { parent, how } => self.reorder(cx, world, parent, how),
            Op::Flags { key, flags } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_flags(id, flags) {
                    self.report.refused.push(format!("flags {key}: {error}"));
                }
            }
            Op::Reserve { key, reserve } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                if let Err(error) = cx.set_reserve(id, reserve) {
                    self.report.refused.push(format!("reserve {key}: {error}"));
                }
            }
            Op::Rows { key, rows } => {
                let Some(id) = self.id(key, verb) else {
                    return;
                };
                match cx.set_rows(id, rows) {
                    Ok(freed) => self.report.freed_rows.extend(freed.iter()),
                    Err(error) => self.report.refused.push(format!("rows {key}: {error}")),
                }
            }
            Op::Reads {
                key,
                lane,
                srcs,
                len,
            } => self.reads(cx, key, lane, &srcs[..len as usize]),
            Op::PhaseWrite { key, lane, cell } => self.phase_write(cx, key, lane, cell),
            Op::Spin { key, frames } => {
                if let Some(leaf) = self.leaf(cx, key, verb) {
                    leaf.spin = frames;
                }
            }
            Op::Portal { owner, edit } => self.portal(cx, owner, edit),
            Op::Store { .. }
            | Op::Set { .. }
            | Op::Push { .. }
            | Op::Peer { .. }
            | Op::Swap { .. }
            | Op::Viewport { .. }
            | Op::Sidebar { .. }
            | Op::Fire { .. }
            | Op::MemoInput { .. }
            | Op::Palette { .. }
            | Op::Owned { .. }
            | Op::Full => {
                self.report
                    .refused
                    .push(format!("{op:?}: not a structure op"));
            }
        }
    }

    /// Move keyed child `key` in its parent's list, then reconcile.
    fn move_listed(
        &mut self,
        cx: &mut BuildCx<'_>,
        world: StateId<World>,
        parent: (Key, NodeId),
        key: Key,
        at: Place,
    ) {
        let stays = matches!(at, Place::Before(anchor) | Place::After(anchor) if anchor == key);
        if let Some(list) = self.listed(parent.0, key).filter(|_| !stays) {
            let from = list
                .iter()
                .position(|entry| entry.0 == key)
                .expect("listed");
            let entry = list.remove(from);
            let keys: Vec<Key> = list.iter().map(|entry| entry.0).collect();
            list.insert(Reference::index(&keys, at), entry);
        }
        self.reconcile(cx, world, parent);
    }

    /// Bind keyed child `key` to `props` in its parent's list, then
    /// reconcile.
    fn rebind(&mut self, cx: &mut BuildCx<'_>, world: StateId<World>, key: Key, props: u64) {
        let Some(id) = self.id(key, "rebind") else {
            return;
        };
        let Some(parent) = self.keyed_parent(cx, id) else {
            self.report
                .refused
                .push(format!("rebind {key}: its parent is not keyed"));
            return;
        };
        if let Some(list) = self.listed(parent.0, key) {
            for entry in list.iter_mut().filter(|entry| entry.0 == key) {
                entry.1 = props;
            }
        }
        self.reconcile(cx, world, parent);
    }

    /// Reorder keyed parent `parent`'s list by `how`, then reconcile.
    fn reorder(&mut self, cx: &mut BuildCx<'_>, world: StateId<World>, parent: Key, how: u8) {
        let Some(id) = self.id(parent, "reorder") else {
            return;
        };
        if !Self::keyed(cx, id) {
            self.report
                .refused
                .push(format!("reorder {parent}: not a keyed parent"));
            return;
        }
        if let Some(list) = self.lists.get_mut(&parent) {
            reorder(list, how);
        }
        self.reconcile(cx, world, (parent, id));
    }

    fn reads(&mut self, cx: &mut BuildCx<'_>, key: Key, lane: u8, srcs: &[Src]) {
        let Some(leaf) = self.leaf(cx, key, "reads") else {
            return;
        };
        leaf.reads[lane as usize] = srcs.to_vec();
        let id = self.ids[key as usize].expect("a leaf has an id");
        cx.dirty(id, LaneBits::from_bits(1 << lane));
    }

    fn phase_write(&mut self, cx: &mut BuildCx<'_>, key: Key, lane: u8, cell: u8) {
        let verb = "phase write";
        if self.leaf(cx, key, verb).is_none() {
            return;
        }
        if let Some(old) = self.writers[cell as usize].replace(key)
            && old != key
            && let Some(leaf) = self.leaf(cx, old, verb)
        {
            leaf.write = None;
        }
        let leaf = self.leaf(cx, key, verb).expect("checked above");
        if let Some((_, was)) = leaf.write.replace((lane, cell))
            && was != cell
        {
            self.writers[was as usize] = None;
        }
        let id = self.ids[key as usize].expect("a leaf has an id");
        cx.dirty(id, LaneBits::from_bits(1 << lane));
    }
}

impl Body for Root {
    fn build(&mut self, rd: &Rd<'_, lane::Build>, cx: &mut BuildCx<'_>) {
        let Some(world) = self.world else {
            return;
        };
        let (now, epoch) = (cx.dispatched_at(), cx.covered_epoch());
        let (first, _) = *self.stamp.get_or_insert((now, epoch));
        self.later |= now > first;
        let (step, ops) = rd.local(&rd.state(world).ops);
        if *step == self.applied {
            return;
        }
        self.applied = *step;
        for &op in ops {
            self.apply(op, world, cx);
        }
    }
}

/// Plant the alternating control on an oracle window: every leaf mounted
/// from then on reads its list rotated on every other run, so an
/// unchanged read set rewrites its edges (`EdgeWrites` must catch it).
///
/// # Panics
///
/// When `phases` is not an oracle window.
pub fn plant_alternating(phases: &mut Phases) {
    let mut lease = phases.lease();
    let root = lease.root();
    lease
        .body_mut::<Root>(root)
        .expect("an oracle window's root")
        .alternate = true;
}

/// The source ids the live window gave the world's sources now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Srcs {
    cells: [u32; CELLS],
    locals: [u32; LOCALS],
    phase: [u32; PHASE],
    extra: [u32; EXTRA],
    pointer: u32,
    sidebar: u32,
    inputs: [u32; INPUTS],
    memos: [u32; MEMOS],
    extra_memo: u32,
}

impl Srcs {
    /// The ids the world's sources have in `harness`'s window now.
    fn of(harness: &mut Harness, world: StateId<World>) -> Self {
        let lease = harness.core_mut().lease();
        let world = lease.state(world).expect("the world");
        let extra = lease
            .state(*world.extra.get(&lease))
            .expect("the extra state");
        Self {
            cells: std::array::from_fn(|k| world.cell_id(k as u8).index() as u32),
            locals: world.locals.each_ref().map(Local::src),
            phase: world.phase.each_ref().map(Local::src),
            extra: extra.locals.each_ref().map(Local::src),
            pointer: world.extra.src(),
            sidebar: world.sidebar.src(),
            inputs: world.inputs.each_ref().map(Local::src),
            memos: world.memos.map(|memo| memo.src()),
            extra_memo: extra.sum.src(),
        }
    }

    /// Each id's name.
    fn names(&self) -> HashMap<u32, Name> {
        let each = |ids: &[u32], src: fn(u8) -> Src| {
            ids.iter()
                .enumerate()
                .map(move |(k, &id)| (id, Name::Src(src(k as u8))))
                .collect::<Vec<_>>()
        };
        let mut names: HashMap<u32, Name> = each(&self.cells, Src::Cell)
            .into_iter()
            .chain(each(&self.locals, Src::Local))
            .chain(each(&self.phase, Src::Phase))
            .chain(each(&self.extra, Src::Extra))
            .chain(each(&self.inputs, Src::Input))
            .chain(each(&self.memos, Src::Memo))
            .collect();
        names.insert(self.pointer, Name::Pointer);
        names.insert(self.sidebar, Name::Src(Src::Sidebar));
        names.insert(self.extra_memo, Name::Src(Src::ExtraMemo));
        names
    }
}

/// What one live step did, read after it.
struct Seen {
    step: Step,
    /// The window's demand class just before it.
    class: DemandClass,
    /// The (key, lane) pairs that ran.
    ran: BTreeSet<(Key, u8)>,
    report: Report,
}

/// A peer window: its change set, and the slots it holds of the
/// several-window cells.
struct Peer {
    changes: Changes,
    held: [Option<Cell>; 2],
}

/// Where cell `cell`'s handles are kept among the several-window cells.
const fn several(cell: u8) -> usize {
    (cell == SEVERAL_SHARED) as usize
}

/// The live side: a harness window whose root applies the structure ops,
/// the cells' writers, the inboxes and the peers.
struct Live {
    harness: Harness,
    world: StateId<World>,
    txs: Vec<Tx>,
    inboxes: Vec<InboxTx<(u8, u64)>>,
    peers: Vec<Peer>,
    /// The live window's own handles of the several-window cells, which
    /// the peers subscribe from.
    several: [Cell; 2],
    srcs: Srcs,
    names: HashMap<u32, Name>,
    /// Structure ops for the next step's root Build.
    queued: Vec<Op>,
    steps: u64,
    /// Ids recent unmounts retired.
    retired: VecDeque<NodeId>,
    /// Row ids recent unmounts and row changes freed.
    freed_rows: VecDeque<PropId>,
    /// The drawing side its frames built, from the first.
    tapped: Arc<Mutex<Tapped>>,
    /// The pop-up nodes' keys registered ([`portals::sync`]).
    pop_keys: BTreeSet<Key>,
    /// Every pop-up node's id ever registered: the table may unmount one
    /// after the present that laid it out.
    pop_ids: BTreeSet<NodeId>,
    /// Ops the live side could not apply at once.
    refused: Vec<String>,
}

impl Live {
    /// A window of `screen` whose world holds `values`, its root's first
    /// Build run: not strict, and ingesting [`INGEST`] events a frame.
    fn new(values: &Values, screen: Screen) -> Self {
        let config = Config {
            ingest: Budget::events(INGEST),
            strict_phase_writes: false,
            hit_index: HIT_INDEX,
            recheck_memos: true,
            ..Config::default()
        }
        .with_text(oracle_text().0.clone());
        let env = Env::PANEL.with_viewport(screen.viewport());
        let tapped = Arc::new(Mutex::new(Tapped::default()));
        let mut harness = Harness::tapped(env, config, Root::default(), drawn::tap(&tapped));
        let root = harness.root();
        let changes = harness.core().changes().clone();
        let (cells, txs): (Vec<_>, Vec<_>) = (0..CELLS as u8)
            .map(|k| cell(&changes, k, values.cells[k as usize]))
            .unzip();
        let several = [
            cells[SEVERAL_LATEST as usize].clone(),
            cells[SEVERAL_SHARED as usize].clone(),
        ];
        let (inboxes, txs_in): (Vec<_>, Vec<_>) = (0..INBOXES)
            .map(|_| Inbox::new(&changes, INBOX, Never))
            .unzip();
        let world = harness.edit(|lease| {
            let extra = lease.insert_state(|cx| Extra::make(cx, values.extra));
            let (latest, shared) = World::cells(cells);
            let world = lease.insert_state(|cx| World {
                latest,
                shared,
                locals: values.locals.map(|value| cx.local(value)),
                phase: values.phase.map(|value| cx.local(value)),
                extra: cx.local(extra),
                sidebar: cx.local(values.sidebar),
                inputs: values.inputs.map(|value| cx.local(value)),
                memos: [
                    cx.memo(world_memo::<0>),
                    cx.memo(world_memo::<1>),
                    cx.memo(world_memo::<2>),
                    cx.memo(world_memo::<3>),
                ],
                ops: cx.local((0, Vec::new())),
            });
            for inbox in inboxes {
                lease.own_inbox(inbox, world, apply_event);
            }
            lease
                .body_mut::<Root>(root)
                .expect("the oracle's root")
                .world = Some(world);
            lease.dirty(root, LaneBits::from_bits(1 << BUILD));
            world
        });
        harness.step();
        let srcs = Srcs::of(&mut harness, world);
        let peers = (0..PEERS)
            .map(|_| Peer {
                changes: Changes::new(8, || {}),
                held: [None, None],
            })
            .collect();
        Self {
            harness,
            world,
            txs,
            inboxes: txs_in,
            peers,
            several,
            srcs,
            names: srcs.names(),
            queued: Vec::new(),
            steps: 0,
            retired: VecDeque::with_capacity(RETIRED),
            freed_rows: VecDeque::with_capacity(FREED_ROWS),
            tapped,
            pop_keys: BTreeSet::new(),
            pop_ids: BTreeSet::new(),
            refused: Vec::new(),
        }
    }

    /// The drawing side, and what each delta carried since the last take.
    fn tapped(&self) -> std::sync::MutexGuard<'_, Tapped> {
        self.tapped.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn phases(&self) -> &Phases {
        self.harness.core().phases()
    }

    fn nodes(&self) -> &NodeTable {
        self.harness.core().nodes()
    }

    fn root(&self) -> &Root {
        self.harness
            .body::<Root>(self.harness.root())
            .expect("the oracle's root")
    }

    /// Apply `op`: a cell op at once, a structure op at the next step.
    fn apply(&mut self, op: Op) {
        match op {
            Op::Store { cell, value } => {
                self.txs[cell as usize].store(value);
            }
            Op::Set { local, value } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    lease.update(world, |world, marks| {
                        world.locals[local as usize].set(marks, value)
                    })
                });
            }
            Op::Push {
                inbox,
                local,
                value,
                count,
            } => {
                for event in burst(local, value, count) {
                    self.inboxes[inbox as usize]
                        .push(event)
                        .expect("the window owns the inbox");
                }
            }
            Op::Peer { peer, cell } => {
                let at = several(cell);
                let peer = &mut self.peers[peer as usize];
                if peer.held[at].take().is_none() {
                    peer.held[at] = Some(self.several[at].subscribe(&peer.changes));
                }
            }
            Op::Swap { values } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    let old = *lease.state(world).expect("the world").extra.get(lease);
                    assert!(lease.remove_state(old), "the extra state was live");
                    let new = lease.insert_state(|cx| Extra::make(cx, values));
                    lease.update(world, |world, marks| world.extra.set(marks, new));
                });
            }
            Op::Viewport {
                width,
                height,
                halves,
            } => {
                let screen = Screen {
                    width,
                    height,
                    halves,
                };
                self.harness.core_mut().resize(screen.viewport());
                self.harness.edit(|_| {});
            }
            Op::Sidebar { width } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    lease.update(world, |world, marks| {
                        world.sidebar.set(marks, u64::from(width));
                    });
                });
            }
            Op::Fire { local, value } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    lease.fire(&Action::new(world, local, set_local), value);
                });
            }
            Op::MemoInput { input, value } => {
                let world = self.world;
                self.harness.edit(|lease| {
                    lease.update(world, |world, marks| {
                        world.inputs[input as usize].set(marks, value);
                    })
                });
            }
            Op::Palette { first, count, seed } => {
                self.harness.edit(|lease| {
                    lease
                        .set_palette(first, &palette_entries(count, seed))
                        .expect("the oracle's slots fit the palette");
                });
            }
            Op::Full => {
                self.harness.core_mut().ask_full();
                self.harness.edit(|_| {});
            }
            Op::Owned { pane, value } => {
                let wrote = self.id_of(pane).is_some_and(|id| {
                    self.harness
                        .edit(|lease| portals::write_owned(lease, id, value))
                });
                if !wrote {
                    self.refused
                        .push(format!("owned {pane}: no pane with a state"));
                }
            }
            _ => self.queued.push(op),
        }
    }

    /// One refresh, with the queued structure ops; then what it did.
    fn step(&mut self) -> Seen {
        if !self.queued.is_empty() {
            self.steps += 1;
            let (world, step, queued) = (self.world, self.steps, &self.queued);
            self.harness.edit(|lease| {
                lease.update(world, |world, marks| {
                    world.ops.edit(marks, |(at, ops)| {
                        *at = step;
                        ops.clear();
                        ops.extend_from_slice(queued);
                    });
                })
            });
            self.queued.clear();
        }
        let class = self.phases().pending_class();
        let step = self.harness.step();
        let srcs = Srcs::of(&mut self.harness, self.world);
        if srcs != self.srcs {
            self.srcs = srcs;
            self.names = srcs.names();
        }
        let (mut ran, refused) = portals::sync(self);
        let ids: Vec<(Key, NodeId)> = self.ids().collect();
        let mut lease = self.harness.core_mut().lease();
        let root = lease.root();
        let mut report = std::mem::take(
            &mut lease
                .body_mut::<Root>(root)
                .expect("the oracle's root")
                .report,
        );
        report.refused.extend(refused);
        report.refused.append(&mut self.refused);
        for (key, id) in ids {
            if let Some(leaf) = lease.body_mut::<Leaf>(id) {
                let bits = leaf.ran.replace(0);
                for lane in 0..LANES as u8 {
                    if bits & (1 << lane) != 0 {
                        ran.insert((key, lane));
                    }
                }
            }
        }
        for &id in &report.retired {
            if self.retired.len() == RETIRED {
                self.retired.pop_front();
            }
            self.retired.push_back(id);
        }
        for &row in &report.freed_rows {
            if self.freed_rows.len() == FREED_ROWS {
                self.freed_rows.pop_front();
            }
            self.freed_rows.push_back(row);
        }
        Seen {
            step,
            class,
            ran,
            report,
        }
    }

    /// Each live key and its id.
    fn ids(&self) -> impl Iterator<Item = (Key, NodeId)> + '_ {
        self.root()
            .ids
            .iter()
            .enumerate()
            .filter_map(|(key, id)| Some((key as Key, (*id)?)))
    }

    fn key_of(&self, id: NodeId) -> Key {
        self.root().keys.get(&id).copied().unwrap_or(UNKNOWN)
    }

    /// `key`'s id, when the live side has one.
    fn id_of(&self, key: Key) -> Option<NodeId> {
        self.root().ids.get(key as usize).copied().flatten()
    }

    /// `key`'s origin row's index, when its live node has one.
    fn origin_of(&self, key: Key) -> Option<RowIndex> {
        let origin = self.nodes().node(self.id_of(key)?)?.origin_row()?;
        RowIndex::new(origin.index()).ok()
    }

    /// The live table's projection, without the window's own root.
    fn project(&self) -> Projection {
        let nodes = self.nodes();
        let projected = self
            .ids()
            .filter_map(|(key, id)| {
                let node = nodes.node(id)?;
                let projected = Projected {
                    parent: node.parent().map(|parent| self.key_of(parent)),
                    children: node
                        .children()
                        .iter()
                        .filter(|&child| !is_item(nodes, child))
                        .map(|child| self.key_of(child))
                        .collect(),
                    depth: node.depth(),
                    kind: node.kind(),
                    flags: node.flags(),
                    reserve: node.reserve(),
                    rows: node.rows().len(),
                    origin: node.origin_row().is_some(),
                };
                Some((key, projected))
            })
            .collect();
        let root = self.harness.root();
        Projection {
            roots: nodes
                .roots()
                .iter()
                .filter(|&id| id != root)
                .map(|id| self.key_of(id))
                .collect(),
            nodes: projected,
        }
    }

    /// Each live node's forward lists, by name, and what its last runs
    /// saw, by (key, lane).
    fn reads(&self) -> BTreeMap<(Key, u8), (Vec<Name>, Vec<u64>)> {
        let phases = self.phases();
        let mut reads = BTreeMap::new();
        for (key, id) in self.ids() {
            let Some(leaf) = phases.body::<Leaf>(id) else {
                continue;
            };
            for lane in 0..LANES as u8 {
                let fwd = phases
                    .reads(id, lane)
                    .map(|id| self.names.get(&id).copied().unwrap_or(Name::Unknown(id)))
                    .collect();
                let seen = leaf.seen[lane as usize].borrow().clone();
                reads.insert((key, lane), (fwd, seen));
            }
        }
        reads
    }

    /// How the last frame's resized and moved nodes differ from the
    /// model's, if they do.
    fn lists_differ(&self, reference: &Reference) -> Option<String> {
        let (resized, moved) = self.lists();
        let want = |keys: &BTreeSet<Key>| keys.iter().copied().collect::<Vec<_>>();
        ((&resized, &moved) != (&want(&reference.resized), &want(&reference.moved))).then(|| {
            format!(
                "resized {resized:?} and moved {moved:?}, the model's {:?} and {:?}",
                reference.resized, reference.moved
            )
        })
    }

    /// The last frame's resized and moved nodes, by key and sorted, but
    /// the window's own root (each once, or a key shows twice).
    fn lists(&self) -> (Vec<Key>, Vec<Key>) {
        let root = self.harness.root();
        let keys = |ids: &[NodeId]| {
            let mut keys: Vec<Key> = ids
                .iter()
                .filter(|&&id| {
                    id != root
                        && !is_item(self.nodes(), id)
                        && !portals::is_pop(self.nodes(), id)
                        && !self.pop_ids.contains(&id)
                })
                .map(|&id| self.key_of(id))
                .collect();
            keys.sort_unstable();
            keys
        };
        let phases = self.phases();
        (keys(phases.resized()), keys(phases.moved()))
    }

    /// Each text leaf's text width at its last Paint, once it painted.
    fn painted(&self) -> Vec<(Key, Option<u32>)> {
        let phases = self.phases();
        self.ids()
            .filter_map(|(key, id)| match phases.body::<Leaf>(id)?.painted {
                Painted::Never => None,
                Painted::At(px) => Some((key, px)),
            })
            .collect()
    }

    /// Each live node's rect, by key.
    fn rects(&self) -> BTreeMap<Key, [f32; 4]> {
        let phases = self.phases();
        self.ids()
            .filter_map(|(key, id)| Some((key, phases.rect(id)?)))
            .collect()
    }
}

/// What the oracle checks. A failure names every check that failed at its
/// step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Check {
    /// The live table refused an op the model took.
    Refused,
    /// A step built other than one frame when the batch woke the window
    /// (none otherwise), or presented other than when the model's drawing
    /// side changed.
    Frames,
    /// The live projection differs from the model's.
    Structure,
    /// The batch's unmounts reported other nodes than the model's
    /// subtrees, children first, or in another order, or another number
    /// of their lists' items.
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
    /// A draw-order label is not past the one before it in tree order, a
    /// labelled node has an unlabelled parent, or a node is unlabelled
    /// after a step that built.
    Order,
    /// The window's demand class before a step was below the class of
    /// the work the model was asked for: that work would be scheduled
    /// late.
    Demand,
    /// The (node, lane) pairs that ran differ from the model's.
    Lanes,
    /// A node's rect differs from the model's, the window's root is not
    /// the viewport's size, or a frame's resized or moved nodes differ
    /// from the model's.
    Layout,
    /// The edges disagree between directions, or a forward list is not
    /// its read list with immediate repeats collapsed.
    Edges,
    /// A batch that changed no read list and unmounted nothing wrote an
    /// edge.
    EdgeWrites,
    /// A node's last reads saw other values than the model's (but for
    /// runs deferred to the next frame).
    Outputs,
    /// A fresh window built from the model projects, reads or sees
    /// otherwise.
    Fresh,
    /// A probe point's hit target differs from the model's.
    Hits,
    /// The model's premise broke in more than [`MAX_PAST_PREMISE`] steps:
    /// the last world memo changed twice in a frame, which its memo boundary
    /// does not follow (a limit of the model, not a fault of kui-core).
    Premise,
    /// The drawing side differs from the model's: a painting node's
    /// segment (drawn exactly when it records something; its records, in
    /// its root's units, its layer and its root's origin row), a segment
    /// root's origin row, the drawing order along the tree, or the
    /// palette.
    Records,
    /// The drawing side differs from the painter's store: a published
    /// segment's id, key (its node's label), layer, root row or records,
    /// or a drawn segment the store holds no published one for.
    Store,
    /// The segments a step wrote or removed are not those whose model
    /// records changed.
    Writes,
    /// A FULL replay applied to an empty drawing side differs from the
    /// one the frames built.
    Replay,
    /// A painting node that waits for no Paint draws, re-run now, other
    /// records than the painter holds (F-163).
    Recheck,
    /// The window's pop-up counts (`Phases::popups`) are not the model's
    /// table's ([`portals`]).
    Popups,
    /// The window's states are not the model's: their count, or a pane's
    /// owned value.
    States,
    /// The window's focus is not the model's: an arm's pop-up root or none
    /// ([`portals::Arm`]).
    Focus,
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
    /// Checks not made (a control that trips one check on purpose
    /// ignores the others it trips).
    pub ignore: &'static [Check],
    /// Pop-ups are drawn ([`portals`]).
    pub portals: bool,
}

impl Run {
    /// The suite's run: 2 × 10^4 ops.
    pub const SUITE: Self = Self {
        seed: 0x4b55_495f_4f52_4143,
        ops: 20_000,
        fresh_every: 32,
        population: 192,
        ignore: &[],
        portals: false,
    };

    /// The long run: 10^5 ops (an ignored test), from a seed of its own.
    pub const LONG: Self = Self {
        seed: 0x4b55_495f_4c4f_4e47,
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

    /// The pop-ups' run: the suite's draws with pop-ups among them, from
    /// a seed of its own, a fresh comparison every eighth step.
    pub const PORTALS: Self = Self {
        seed: 0x4b55_495f_504f_5055,
        fresh_every: 8,
        portals: true,
        ..Self::SUITE
    };

    /// A pop-up hunt: a fresh comparison every step.
    pub const PORTAL_HUNT: Self = Self {
        ops: 4_000,
        fresh_every: 1,
        ..Self::PORTALS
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
    /// Frames that deferred a run to the next frame.
    pub deferred: u64,
    /// Frames that left events for a later ingest.
    pub spilled: u64,
    /// Frames that deferred a spinning node's second Build.
    pub spun: u64,
    /// Stores equal to the cell's value (skipped), into the one-window and
    /// the several-window `Shared`.
    pub shared_equal: [u64; 2],
    /// Stores of a new value into each `Shared`.
    pub shared_unequal: [u64; 2],
    /// Row children committed, in a step that changed the sidebar and not
    /// the viewport, under the constraints of the frame before last and
    /// not of the last (F-9's A, B, A through flex).
    pub returns: u64,
    /// Steps that ended with a parent indexed for hit tests.
    pub indexed: u64,
    /// Probe points that found a target.
    pub probe_hits: u64,
    /// Rebinds to equal props (skipped), and to unequal ones.
    pub rebinds: [u64; 2],
    /// Unequal rebinds of a child with a lane that reads its props.
    pub rebinds_read: u64,
    /// Dry runs, and the late ones among them (rule 4).
    pub dry_runs: u64,
    /// See [`Self::dry_runs`].
    pub late_runs: u64,
    /// Frames with a second layout round, and with a third (a nested
    /// pair).
    pub rounds: [u64; 2],
    /// Frames that deferred a Build past two a frame.
    pub bounded: u64,
    /// Frames whose layout check held the runner's model, not a fresh
    /// layout: a Measure write left Measure readers for the next frame.
    pub stale: u64,
    /// Memo input changes that left every memo over the input as it was
    /// (each recomputes equal: a backdate), and those that changed one.
    pub memo_inputs: [u64; 2],
    /// Steps past the model's premise, not judged by their lanes
    /// (`Premise`).
    pub past_premise: u64,
    /// Paint runs of text leaves at an unchanged size that only text
    /// measured at a new width asked for.
    pub text_repaints: u64,
    /// Steps that ended with the sidebar 180 or 189 wide (A5's) and a
    /// wrapping label beside it soft-wrapped in its rect: under a flex
    /// child of a root whose sidebar child keeps its width, not under a
    /// sidebar, its height strictly inside its constraints; then those of
    /// them at scale 1.5 with 189 (283.5 device pixels).
    pub wrapped_beside: [u64; 2],
    /// Steps that ended with a cut leaf cut in its rect: as wide as its
    /// cut shape, narrower than its max and than its unbounded shape.
    pub cut_seen: u64,
    /// The most segments drawn at once.
    pub peak_segments: usize,
    /// Segments written, but by FULL frames.
    pub segment_writes: u64,
    /// Segments removed.
    pub segment_removals: u64,
    /// Steps ending with a live `Wrap` root that had children (`F-430`).
    pub wrap_steps: u64,
    /// Steps ending with a live `Flex` root that had a `shrink > 0` child (`F-430`).
    pub shrink_steps: u64,
    /// Steps ending with a live `Stack` root that had a `POSITIONED` child (`F-430`).
    pub positioned_steps: u64,
    /// What the pop-ups covered ([`Run::portals`]).
    pub portals: portals::Cover,
    /// The live root's Builds read a later clock than its stamp: the stamp
    /// stayed in its body while the clock it could have leaked moved.
    pub clock_moved: bool,
}

impl Summary {
    /// Count `op`, before it applies, if it is a `Shared` store, a rebind
    /// or a memo input's change.
    fn tally(&mut self, reference: &Reference, op: &Op) {
        match *op {
            Op::Store { cell, .. } if cell >= SHARED => {
                let shared = usize::from(cell - SHARED);
                if reference.wakes(op) {
                    self.shared_unequal[shared] += 1;
                } else {
                    self.shared_equal[shared] += 1;
                }
            }
            Op::Rebind { key, props } => {
                let node = reference.node(key);
                let unequal = node.props != props;
                self.rebinds[usize::from(unequal)] += 1;
                let read = node.reads.iter().any(|reads| reads.contains(&Src::Props));
                self.rebinds_read += u64::from(unequal && read);
            }
            Op::MemoInput { input, value } if reference.values.inputs[input as usize] != value => {
                let before = reference.values;
                let mut after = before;
                after.inputs[input as usize] = value;
                let changed = memos_over(Src::Input(input))
                    .iter()
                    .any(|&memo| after.memo(memo) != before.memo(memo));
                self.memo_inputs[usize::from(changed)] += 1;
            }
            _ => {}
        }
    }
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

    /// `run`'s failure at `summary`'s step: each check in `failures` once,
    /// what each saw, and the batch that made it.
    fn new(run: &Run, summary: &Summary, failures: Vec<(Check, String)>, batch: Vec<Op>) -> Self {
        let checks: BTreeSet<Check> = failures.iter().map(|(check, _)| *check).collect();
        Self {
            seed: run.seed,
            step: summary.steps,
            ops: summary.ops,
            checks: checks.into_iter().collect(),
            details: failures
                .into_iter()
                .map(|(check, detail)| format!("{check:?}: {detail}"))
                .collect(),
            batch,
        }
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

/// Run `run` on an unplanted window.
pub fn check(run: &Run) -> Result<Summary, Failure> {
    check_with(run, |_| {})
}

/// Run `run`, with `plant` applied to the live window's phases before the
/// first op (a mutant's tests plant one there; the fresh windows stay
/// clean).
pub fn check_with(run: &Run, plant: impl FnOnce(&mut Phases)) -> Result<Summary, Failure> {
    check_planted(run, |live| plant(live.harness.core_mut().phases_mut()))
}

/// Run `run`, with `plant` applied to each of the live world's `Shared`
/// writers before the first op (a store mutant's tests plant one there).
pub fn check_with_shared(
    run: &Run,
    mut plant: impl FnMut(&mut SharedTx<u64>),
) -> Result<Summary, Failure> {
    check_planted(run, |live| {
        live.txs
            .iter_mut()
            .filter_map(Tx::shared_mut)
            .for_each(&mut plant);
    })
}

/// The step's dry runs, rounds and capped rounds against the runner
/// model's (`Lanes`), its faults (`Layout`), and their tallies.
fn check_runner(
    reference: &mut Reference,
    visits: Visits,
    summary: &mut Summary,
    failures: &mut Vec<(Check, String)>,
) {
    let counts = (visits.dry_runs(), visits.rounds(), visits.round_caps());
    let model = (
        reference.runner.dry_runs,
        reference.rounds,
        u64::from(reference.capped),
    );
    if counts != model {
        failures.push((
            Check::Lanes,
            format!("(dry runs, rounds, caps) {counts:?}, the model's {model:?}"),
        ));
    }
    for fault in reference.runner.faults.drain(..) {
        failures.push((Check::Layout, fault));
    }
    summary.dry_runs += reference.runner.dry_runs;
    summary.late_runs += reference.runner.late;
    summary.rounds[0] += u64::from(reference.rounds >= 1);
    summary.rounds[1] += u64::from(reference.rounds >= 2);
    summary.bounded += u64::from(reference.bounded);
    summary.stale += u64::from(reference.stale);
}

/// The step's batch, drawn and applied to both sides: up to 8 ops, and
/// every [`FULL_EVERY`]-th step a FULL too. Returns whether it wakes the
/// window, keeps every read list, and changes the structure.
fn next_batch(
    rng: &mut Rng,
    run: &Run,
    reference: &mut Reference,
    live: &mut Live,
    summary: &mut Summary,
    batch: &mut Vec<Op>,
    removed: &mut Vec<Key>,
) -> (bool, bool, bool) {
    batch.clear();
    removed.clear();
    // Deferred runs and spilled events make a frame of their own.
    let (mut woke, mut quiet, mut structure) = (reference.pending(), true, false);
    let size = (1 + rng.below(8)).min(run.ops - summary.ops);
    for _ in 0..size {
        let op = draw(rng, reference, run);
        summary.tally(reference, &op);
        woke |= reference.wakes(&op);
        quiet &= reference.keeps_edges(&op);
        structure |= op.is_structure();
        op.apply(reference, removed);
        live.apply(op);
        *summary.by_kind.entry(op.name()).or_default() += 1;
        batch.push(op);
    }
    // Every FULL_EVERY-th step is FULL too, with its batch. It is not
    // drawn, so the draws stay as they were without it.
    if (summary.steps + 1).is_multiple_of(FULL_EVERY) && summary.ops + batch.len() < run.ops {
        let op = Op::Full;
        woke |= reference.wakes(&op);
        op.apply(reference, removed);
        live.apply(op);
        *summary.by_kind.entry(op.name()).or_default() += 1;
        batch.push(op);
    }
    (woke, quiet, structure)
}

/// Count one step in `summary`, and the model's state after its frame
/// that the summary tallies: deferred work, spilled events, spins, text
/// wrapping beside the sidebar and cuts in view.
fn count_step(reference: &Reference, summary: &mut Summary) {
    summary.steps += 1;
    summary.deferred += u64::from(!reference.deferred.is_empty());
    summary.spilled += u64::from(reference.events.iter().any(|queue| !queue.is_empty()));
    summary.spun += u64::from(!reference.spun.is_empty());
    let wrapped = reference.wraps_beside_sidebar();
    summary.wrapped_beside[0] += u64::from(wrapped);
    summary.wrapped_beside[1] +=
        u64::from(wrapped && reference.values.sidebar == 189 && reference.screen.halves == 3);
    summary.cut_seen += u64::from(reference.cuts_in_view());
    let (mut has_wrap, mut has_shrink, mut has_pos) = (false, false, false);
    for &root in &reference.roots {
        let node = reference.node(root);
        if node.children.is_empty() {
            continue;
        }
        match rules::root_kind(node.spec.kind.get()) {
            rules::RootKind::Wrap => has_wrap = true,
            rules::RootKind::Flex => {
                has_shrink |= node
                    .children
                    .iter()
                    .any(|&c| rules::DATA[usize::from(reference.node(c).data)].shrink > 0);
            }
            rules::RootKind::Stack => {
                has_pos |= node
                    .children
                    .iter()
                    .any(|&c| rules::DATA[usize::from(reference.node(c).data)].is_positioned());
            }
        }
    }
    summary.wrap_steps += u64::from(has_wrap);
    summary.shrink_steps += u64::from(has_shrink);
    summary.positioned_steps += u64::from(has_pos);
}

/// The most steps of a run whose lanes the model may have nothing to say of
/// (the module doc's memos). The runs here meet one in some 50,000 ops.
pub const MAX_PAST_PREMISE: u64 = 4;

/// Run `run`, with `plant` applied to the live side before the first op.
fn check_planted(run: &Run, plant: impl FnOnce(&mut Live)) -> Result<Summary, Failure> {
    let mut rng = Rng(run.seed);
    // The probes draw apart, so they leave the ops as they were.
    let mut probes = Rng(run.seed ^ 0x5052_4f42_4553_0000);
    let mut reference = Reference::default();
    let mut live = Live::new(reference.values(), reference.screen);
    plant(&mut live);
    // The first frame's FULL delta is drawn; what it carried is not a
    // step's.
    live.tapped().take();
    let mut before = BTreeMap::new();
    let mut summary = Summary::default();
    let mut batch = Vec::with_capacity(8);
    let mut removed = Vec::new();
    let mut failures = Vec::new();
    let mut fresh_owed = None;
    while summary.ops < run.ops {
        let (woke, quiet, structure) = next_batch(
            &mut rng,
            run,
            &mut reference,
            &mut live,
            &mut summary,
            &mut batch,
            &mut removed,
        );
        summary.peak = summary.peak.max(reference.len());
        let fingerprint = live.phases().edge_fingerprint();
        let demand = reference.demand(structure);
        let seen = live.step();
        let lasts = live.tapped().take();
        if seen.class < demand {
            failures.push((
                Check::Demand,
                format!(
                    "the window's class {:?}, the model's {demand:?}",
                    seen.class
                ),
            ));
        }
        let ran = reference.frame_after(&live);
        let quiet = quiet && !reference.charges_changed && !reference.pops.touched();
        check_runner(
            &mut reference,
            seen.step.visits,
            &mut summary,
            &mut failures,
        );
        count_step(&reference, &mut summary);
        let expected = reference.expected();
        let want_drawn = wanted(&reference, &expected, &live);
        check_frames(
            &mut reference,
            &seen.step,
            woke,
            want_drawn != before,
            &lasts,
            &mut failures,
        );
        check_report(&mut reference, &seen, &removed, &ran, &mut failures);
        let writes = seen.step.visits.edge_writes();
        let rewritten = live.phases().edge_fingerprint() != fingerprint;
        if quiet && (writes != 0 || rewritten) {
            failures.push((
                Check::EdgeWrites,
                format!(
                    "a batch with no read-list change wrote {writes} edges (fingerprint \
                     changed: {rewritten})"
                ),
            ));
        }
        check_step(&reference, &live, seen.step.builds != 0, &mut failures);
        if run.portals {
            check_pops(&reference, &mut live, &mut failures);
            check_focus(&reference, &live, &mut failures);
        }
        check_hits(
            &reference,
            &mut live,
            &mut probes,
            &mut summary,
            &mut failures,
        );
        check_drawing(
            &reference,
            &mut live,
            &before,
            &want_drawn,
            &lasts,
            &mut failures,
        );
        summary.peak_segments = summary.peak_segments.max(want_drawn.len());
        for last in lasts.iter().filter(|last| !last.full) {
            summary.segment_writes += last.written.len() as u64;
            summary.segment_removals += last.removed.len() as u64;
        }
        before = want_drawn;
        fresh_owed = fresh_step(
            run,
            &mut reference,
            &live,
            &mut summary,
            &mut failures,
            fresh_owed,
        );
        check_premise(&reference, &mut summary, &mut failures);
        failures.retain(|(check, _)| !run.ignore.contains(check));
        if !failures.is_empty() {
            return Err(Failure::new(run, &summary, failures, batch));
        }
        summary.ops += batch.len();
    }
    summary.returns = reference.returns;
    summary.text_repaints = reference.text_repaints;
    summary.portals = reference.pops.cover();
    summary.clock_moved = live.root().later;
    Ok(summary)
}

/// A step past the model's premise: the model can have run the last memo's
/// readers once more than kui-core, in a lane after the second change. So
/// what it says of the lanes that ran, and of what those runs saw and drew,
/// is void; every other check of the step stands.
fn check_premise(
    reference: &Reference,
    summary: &mut Summary,
    failures: &mut Vec<(Check, String)>,
) {
    if reference.last_memo_changes < 2 {
        return;
    }
    failures.retain(|(check, _)| {
        !matches!(
            check,
            Check::Lanes | Check::Outputs | Check::Frames | Check::Records | Check::Writes
        )
    });
    summary.past_premise += 1;
    if summary.past_premise > MAX_PAST_PREMISE {
        let steps = summary.past_premise;
        let why = format!("{steps} steps in which one memo changed twice in a frame");
        failures.push((Check::Premise, why));
    }
}

/// The step's own report: it unmounted what the model removed (and as
/// many items), the table refused nothing, and the lanes that ran are the
/// model's.
fn check_report(
    reference: &mut Reference,
    seen: &Seen,
    removed: &[Key],
    ran: &BTreeSet<(Key, u8)>,
    failures: &mut Vec<(Check, String)>,
) {
    let items = std::mem::take(&mut reference.items_unmounted);
    if seen.report.removed != removed || seen.report.items != items {
        failures.push((
            Check::UnmountReport,
            format!(
                "the batch removed {:?} and {} items, the model {removed:?} and {items}",
                seen.report.removed, seen.report.items
            ),
        ));
    }
    for refused in &seen.report.refused {
        failures.push((Check::Refused, refused.clone()));
    }
    if seen.ran != *ran {
        let extra: Vec<_> = seen.ran.difference(ran).collect();
        let missing: Vec<_> = ran.difference(&seen.ran).collect();
        failures.push((
            Check::Lanes,
            format!("(key, lane) ran but not in the model {extra:?}; missing {missing:?}"),
        ));
    }
}

/// A step built once if it woke, and presented if it also changed what is
/// drawn (an origin row, a segment's records or the palette) or was FULL.
/// Key edits come with respreads the model does not follow: a step may
/// present them, and the store and records checks judge them.
fn check_frames(
    reference: &mut Reference,
    step: &Step,
    woke: bool,
    records_changed: bool,
    lasts: &[Last],
    failures: &mut Vec<(Check, String)>,
) {
    let why = (
        reference.rows_written,
        records_changed,
        std::mem::take(&mut reference.palette_set),
        lasts.iter().any(|last| last.key_edits > 0),
        std::mem::take(&mut reference.full),
    );
    let shown = why.0 || why.1 || why.2 || why.3 || why.4;
    let want = (u64::from(woke), u64::from(woke && shown));
    if (step.builds, step.frames) != want {
        failures.push((
            Check::Frames,
            format!(
                "the step {step:?}; the model's (builds, frames) {want:?}, as (origin rows, \
                 records, palette, key edits, FULL) changed: {why:?}"
            ),
        ));
    }
}

/// The drawing side after a step, against the model's segments before and
/// after it: the records, the store, the writes and the replay, then the
/// F-163 recheck.
fn check_drawing(
    reference: &Reference,
    live: &mut Live,
    before: &BTreeMap<Key, Want>,
    want: &BTreeMap<Key, Want>,
    lasts: &[Last],
    failures: &mut Vec<(Check, String)>,
) {
    {
        let tapped = live.tapped();
        check_records(reference, live, want, &tapped.drawn, failures);
        check_store(live, &tapped.drawn, failures);
        check_writes(before, want, lasts, failures);
        check_replay(live, &tapped.drawn, failures);
    }
    check_recheck(live, failures);
}

/// The first fault in the draw-order labels along the table's tree order
/// (see [`Check::Order`]); with `built`, an unlabelled node is one.
fn order_fault(nodes: &NodeTable, built: bool) -> Option<String> {
    let mut last = None;
    for root in nodes.roots() {
        for id in nodes.preorder(root).into_iter().flatten() {
            let node = nodes.node(id).expect("a walked id is mounted");
            let Some(label) = node.label() else {
                if built {
                    return Some(format!("{id:?} is unlabelled after a frame"));
                }
                continue;
            };
            if let Some((before, at)) = last
                && label <= at
            {
                return Some(format!(
                    "{id:?}'s label {label} is not past {before:?}'s {at}"
                ));
            }
            if let Some(parent) = node.parent()
                && nodes.node(parent).and_then(|p| p.label()).is_none()
            {
                return Some(format!("{id:?} is labelled under unlabelled {parent:?}"));
            }
            last = Some((id, label));
        }
    }
    None
}

/// A text leaf whose last Paint saw another width than its commit's.
/// A leaf draws at the width its last commit measured at: a new width runs
/// its Paint, so its last Paint saw the width it has now.
fn painted_off_width(reference: &Reference, live: &Live) -> Option<String> {
    let scale = reference.screen.scale();
    // A node the model does not hold is the Structure check's.
    let (key, px) = live.painted().into_iter().find(|&(key, px)| {
        let want = reference.layout.get(&key);
        reference
            .nodes
            .get(key as usize)
            .is_some_and(Option::is_some)
            && px != want.and_then(|laid| ModelText::px(laid.inner.max.width, scale))
    })?;
    Some(format!(
        "text leaf {key} painted at {px:?} px, under inner {:?} (outer {:?})",
        reference.layout.get(&key).map(|laid| laid.inner),
        reference.layout.get(&key).map(|laid| laid.c)
    ))
}

/// The checks every step makes on the window as it stands; `built`: the
/// step built a frame.
/// Every live node's row block and origin row: none freed and still
/// live, none overlapping another, none past the row space.
fn check_rows(
    nodes: &NodeTable,
    scanned: &[NodeId],
    live: &Live,
    failures: &mut Vec<(Check, String)>,
) {
    let mut blocks = Vec::with_capacity(scanned.len());
    let mut live_rows = HashSet::new();
    for &id in scanned {
        let node = nodes.node(id).expect("a scanned id is mounted");
        let rows = node.rows();
        if let Some(first) = rows.get(0) {
            blocks.push((first.index(), rows.len() as u32, id));
        }
        live_rows.extend(rows.iter());
        if let Some(origin) = node.origin_row() {
            blocks.push((origin.index(), 1, id));
            live_rows.insert(origin);
        }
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
}

fn check_step(
    reference: &Reference,
    live: &Live,
    built: bool,
    failures: &mut Vec<(Check, String)>,
) {
    // A frame's lists last until the next frame: a step that built none
    // shows the one before.
    if built && let Some(failure) = live.lists_differ(reference) {
        failures.push((Check::Layout, failure));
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
    if let Some(detail) = order_fault(nodes, built) {
        failures.push((Check::Order, detail));
    }
    check_rows(nodes, &scanned, live, failures);
    // The window's own root is no model node: its rows and origin row are
    // not the model's. An item has no reserve.
    let (pop_nodes, pop_rows) = reference.pops.count();
    let model = (
        reference.totals(),
        reference.rows() + pop_rows,
        reference.len() + reference.items_mounted() + pop_nodes,
    );
    let own = nodes.node(live.harness.root()).map_or(0, |root| {
        root.rows().len() as u32 + u32::from(root.origin_row().is_some())
    });
    let table = (
        nodes.reserve_totals(),
        nodes.live_rows() - own,
        nodes.len() - 1,
    );
    if model != table {
        failures.push((Check::Totals, format!("table {table:?}, model {model:?}")));
    }
    if let Err(error) = live.phases().check_edges() {
        failures.push((Check::Edges, error));
    }
    let window = live.phases().rect(live.harness.root());
    let viewport = reference.screen.root().max;
    if window != Some([0.0, 0.0, viewport.width, viewport.height]) {
        failures.push((
            Check::Layout,
            format!("the window's root is {window:?}, the viewport {viewport:?}"),
        ));
    }
    if let Some(failure) = painted_off_width(reference, live) {
        failures.push((Check::Layout, failure));
    }
    if let Some((key, rect)) = live.rects().into_iter().find(|&(key, rect)| {
        reference
            .nodes
            .get(key as usize)
            .is_some_and(Option::is_some)
            && rect != reference.rect(key)
    }) {
        failures.push((
            Check::Layout,
            format!(
                "node {key}'s rect {rect:?}, the model's {:?} (under {:?})",
                reference.rect(key),
                reference.layout.get(&key).map(|laid| laid.c)
            ),
        ));
    }
    if let Some(failure) = reference.pop_rects_differ(&live.rects()) {
        failures.push((Check::Layout, failure));
    }
    let outputs = reference.outputs();
    for ((key, lane), (fwd, seen)) in live.reads() {
        // A node the model lacks is the structure check's.
        let (Some(reads), Some(want)) =
            (reference.reads_at(key, lane), reference.forward(key, lane))
        else {
            continue;
        };
        if fwd != want {
            failures.push((
                Check::Edges,
                format!("node {key} lane {lane} reads {fwd:?}; its list {reads:?} is {want:?}"),
            ));
        }
        // A deferred run has not seen the write that deferred it yet.
        if reference.deferred.contains(&(key, lane)) {
            continue;
        }
        let model = outputs.get(&(key, lane)).map_or(&[][..], Vec::as_slice);
        if seen != model {
            failures.push((
                Check::Outputs,
                format!("node {key} lane {lane} saw {seen:?}, the model {model:?}"),
            ));
        }
    }
}

/// Four probe points find the model's targets (see [`Check::Hits`]): two
/// at random in the viewport, one at a live node's centre and one on a
/// live node's corner, its top-left (inside it) or its bottom-right (the
/// first point past it).
fn check_hits(
    reference: &Reference,
    live: &mut Live,
    rng: &mut Rng,
    summary: &mut Summary,
    failures: &mut Vec<(Check, String)>,
) {
    let viewport = reference.screen.root().max;
    let fraction = |rng: &mut Rng| rng.below(1 << 16) as f32 / 65_536.0;
    for probe in 0..4 {
        let at = if probe == 2 && !reference.is_empty() {
            reference.centre(any_live(rng, reference))
        } else if probe == 3 && !reference.is_empty() {
            let key = any_live(rng, reference);
            reference.corner(key, rng.chance(50))
        } else {
            Point::new(
                fraction(rng) * viewport.width,
                fraction(rng) * viewport.height,
            )
        };
        let want = reference.hit(at);
        let found = live.harness.core_mut().phases_mut().hit(at);
        let got = found.map(|id| live.key_of(id));
        summary.probe_hits += u64::from(want.is_some());
        if got != want {
            failures.push((
                Check::Hits,
                format!(
                    "a hit at {} {} found {got:?}, the model's {want:?}",
                    at.x, at.y
                ),
            ));
            break;
        }
    }
    summary.indexed += u64::from(live.phases().hit_indexes() > 0);
}

/// The fresh comparison owed every `run.fresh_every` steps (`owed`: none,
/// or whether it was put off), made at the first step with nothing
/// deferred (a fresh window runs what the live one deferred) and no
/// pop-up owed or fading (a fresh window declares the open ones only).
/// A replay that would close a popover the live window keeps open puts it
/// off too, counted once ([`Reference::fresh_refocuses`]): the pop-ups'
/// runs hold a floor on the share made at once, and a comparison put off
/// must differ, or the skip hid nothing and fails. Returns `owed` after
/// the step.
fn fresh_step(
    run: &Run,
    reference: &mut Reference,
    live: &Live,
    summary: &mut Summary,
    failures: &mut Vec<(Check, String)>,
    owed: Option<bool>,
) -> Option<bool> {
    let due = summary.steps.is_multiple_of(run.fresh_every);
    let owed = owed.or(due.then_some(false));
    let put_off = owed?;
    if !reference.deferred.is_empty() || !reference.pops.settled() {
        return owed;
    }
    if run.portals && reference.fresh_refocuses() {
        if !put_off {
            reference.skip_fresh();
        }
        let mut seen = Vec::new();
        check_fresh(reference, live, &mut seen);
        if seen.is_empty() {
            let detail = "a fresh check put off for the focus found the windows equal";
            failures.push((Check::Fresh, detail.to_owned()));
        }
        return Some(true);
    }
    summary.fresh += 1;
    let sets = check_fresh(reference, live, failures);
    reference.pops.count_fresh(sets);
    None
}

/// A fresh window rebuilt from the model's ops, against the live one.
/// Returns whether its pop-up roots were compared as a set (their opening
/// order could not be replayed).
fn check_fresh(reference: &Reference, live: &Live, failures: &mut Vec<(Check, String)>) -> bool {
    let mut fresh = Live::new(reference.values(), reference.screen);
    let ops = reference.rebuild();
    let want = u64::from(!ops.is_empty());
    for op in ops {
        fresh.apply(op);
    }
    let seen = fresh.step();
    if seen.step.builds != want {
        failures.push((
            Check::Fresh,
            format!("the fresh window's build: {:?}", seen.step),
        ));
    }
    let mut refusals = seen.report.refused;
    // The open pop-ups open again, one a step, so each names its root in
    // a frame of its own.
    let (pops, faithful) = reference.replay_pops();
    for op in pops {
        fresh.apply(op);
        refusals.extend(fresh.step().report.refused);
    }
    for refused in refusals {
        failures.push((Check::Fresh, format!("the fresh window refused: {refused}")));
    }
    // Builds past F-132's bounds wait for the next frame: a fresh nested
    // pair settles in a second.
    for _ in 0..SETTLE {
        if !fresh.phases().wants_frame() {
            break;
        }
        fresh.step();
    }
    check_fresh_pops(reference, &mut fresh, failures);
    let (mut mine, mut theirs) = (fresh.project(), live.project());
    // A fresh window declares the open pop-ups only: an owner of latched
    // ones holds no flag there.
    for owner in reference.stale_owners() {
        if let Some(node) = theirs.nodes.get_mut(&owner) {
            node.flags.remove(NodeFlags::POPUP_OWNER);
        }
    }
    // A fresh window opens its pop-ups after every model root: the two
    // kinds of root are compared apart, each in its order (the pop-ups'
    // as a set when their opening order could not be replayed).
    for projection in [&mut mine, &mut theirs] {
        let (mut pops, base): (Vec<Key>, Vec<Key>) = projection
            .roots
            .iter()
            .partition(|&&root| reference.holds_pop(root));
        if !faithful {
            pops.sort_unstable();
        }
        projection.roots = base.into_iter().chain(pops).collect();
    }
    if let Some(difference) = mine.first_difference(&theirs) {
        failures.push((Check::Fresh, format!("fresh against live: {difference}")));
    }
    let (fresh_rects, live_rects) = (fresh.rects(), live.rects());
    if let Some((key, rect)) = fresh_rects
        .iter()
        .find(|&(key, rect)| live_rects.get(key) != Some(rect))
    {
        failures.push((
            Check::Fresh,
            format!(
                "node {key}: fresh rect {rect:?}, live {:?}",
                live_rects.get(key)
            ),
        ));
    }
    let (mut fresh, mut live) = (fresh.reads(), live.reads());
    // A two-pass parent's log follows its history: a fresh one asked no
    // question at a committed constraint yet.
    for (&(key, lane), both) in fresh.iter_mut().chain(live.iter_mut()) {
        if lane == MEASURE && reference.charges(key) {
            both.0.clear();
        }
    }
    if let Some(((key, lane), (fwd, seen))) =
        fresh.iter().find(|&(at, both)| live.get(at) != Some(both))
    {
        failures.push((
            Check::Fresh,
            format!(
                "node {key} lane {lane}: fresh reads {fwd:?} and saw {seen:?}, live {:?}",
                live.get(&(*key, *lane))
            ),
        ));
    } else if fresh.len() != live.len() {
        failures.push((
            Check::Fresh,
            format!(
                "fresh has {} (node, lane) pairs, live {}",
                fresh.len(),
                live.len()
            ),
        ));
    }
    !faithful
}

/// The window's focus against the model's.
fn check_focus(reference: &Reference, live: &Live, failures: &mut Vec<(Check, String)>) {
    let seen = live.phases().focused().map(|id| live.key_of(id));
    let want = reference.pops.focus();
    if seen != want {
        failures.push((
            Check::Focus,
            format!(
                "the window's focus {seen:?}; the model's {want:?}: {}",
                reference.pops.focus_story()
            ),
        ));
    }
}

/// The window's pop-up table against the model's: its counts, and the
/// states, each pane's owned value among them.
fn check_pops(reference: &Reference, live: &mut Live, failures: &mut Vec<(Check, String)>) {
    let stats = live.phases().popups();
    let seen = (
        stats.open,
        stats.owed,
        stats.latched,
        stats.closing,
        stats.latched_names,
    );
    let want = reference.pops.stats();
    if seen != want || stats.refused != 0 {
        failures.push((
            Check::Popups,
            format!("the window's pop-ups {stats:?}; the model's {want:?}"),
        ));
    }
    check_states(reference, live, "the window", failures);
}

/// A fresh window's pop-up table: the model's open pop-ups only, with no
/// name latched, and its states.
fn check_fresh_pops(reference: &Reference, fresh: &mut Live, failures: &mut Vec<(Check, String)>) {
    let stats = fresh.phases().popups();
    let seen = (
        stats.open,
        stats.owed,
        stats.latched,
        stats.closing,
        stats.latched_names,
    );
    let open = reference.pops.stats().0;
    if seen != (open, 0, 0, 0, 0) || stats.refused != 0 {
        failures.push((
            Check::Fresh,
            format!("the fresh window's pop-ups {stats:?}; the model's open {open}"),
        ));
    }
    check_states(reference, fresh, "the fresh window", failures);
}

/// `live`'s state count, and each pane's owned value, against the model's.
fn check_states(
    reference: &Reference,
    live: &mut Live,
    side: &str,
    failures: &mut Vec<(Check, String)>,
) {
    let values = portals::owned_values(live);
    let want: BTreeMap<Key, u64> = reference
        .pops
        .values()
        .iter()
        .map(|(&pane, &value)| (pane, u64::from(value)))
        .collect();
    let count = live.phases().state_count();
    if values != want || count != BASE_STATES + want.len() {
        failures.push((
            Check::States,
            format!("{side}: {count} states, owned {values:?}; the model's owned {want:?}"),
        ));
    }
}

/// One expected record: raw bytes for quads/lines, or a semantic glyph keyed by
/// [`GlyphKeyBits`] (verified up to the live slot-to-key bijection).
#[derive(Debug, Clone, PartialEq)]
enum WantRec {
    Raw(Rec),
    Glyph {
        origin: [f32; 2],
        key: GlyphKeyBits,
        color: Paint32,
        row: u32,
        flags: u32,
    },
}

/// A painting node's segment as the model says the drawing side holds it.
#[derive(Debug, Clone, PartialEq)]
struct Want {
    id: SegmentId,
    layer: Layer,
    root_row: RowIndex,
    records: Vec<WantRec>,
    bounds: Vec<([f32; 4], f32)>,
}

/// The segment id a node's segment takes.
fn segment_of(id: NodeId) -> SegmentId {
    SegmentId::new(id.index(), id.generation()).expect("node indices are below 2^24")
}

/// The model's segments after a frame, by key: each painting node that
/// records something, with its live id and drawn with its root's live
/// origin row (a node the live side lacks is the structure check's).
fn wanted(
    reference: &Reference,
    expected: &BTreeMap<Key, Expect>,
    live: &Live,
) -> BTreeMap<Key, Want> {
    let scale = reference.screen.scale();
    expected
        .iter()
        .filter_map(|(&key, expect)| {
            let id = live.id_of(key)?;
            let root_row = live.origin_of(expect.root)?;
            let layer = if expect.overlay {
                Layer::Overlay
            } else {
                Layer::Base
            };
            let mut recs: Vec<WantRec> = records(&expect.strokes, expect.base, root_row)
                .into_iter()
                .map(WantRec::Raw)
                .collect();
            let mut bounds = Vec::new();
            if let Some((style, text, c, paint)) = &expect.text {
                let (glyphs, run_bounds) =
                    reference
                        .text
                        .glyphs(text, *style, *c, scale, expect.base, root_row, *paint);
                recs.extend(glyphs);
                bounds.extend(run_bounds);
            }
            if recs.is_empty() {
                return None;
            }
            Some((
                key,
                Want {
                    id: segment_of(id),
                    layer,
                    root_row,
                    records: recs,
                    bounds,
                },
            ))
        })
        .collect()
}

/// The table root's origin row at `scale`.
fn scale_row(scale: f32) -> RowLocal {
    RowLocal::new(None, RowKind::Affine).with_affine([[scale, 0.0], [0.0, scale], [0.0, 0.0]])
}

/// Part of the records check: the window's origin row is the scale, and
/// each segment root's is its offset under its parent root's row.
fn check_origin_rows(
    reference: &Reference,
    live: &Live,
    drawn: &Drawn,
    failures: &mut Vec<(Check, String)>,
) {
    let scale = reference.screen.scale();
    let window = live
        .nodes()
        .node(live.harness.root())
        .and_then(|root| root.origin_row());
    if let Some(row) = window
        && drawn.rows.get(&row.index()) != Some(&scale_row(scale))
    {
        failures.push((
            Check::Records,
            format!(
                "the window's origin row is {:?} at scale {scale}",
                drawn.rows.get(&row.index())
            ),
        ));
    }
    for (&key, &[dx, dy]) in &reference.origin_rows {
        let Some(row) = live.origin_of(key) else {
            continue;
        };
        let want = match reference.node(key).parent {
            None => scale_row(scale),
            Some(parent) => {
                let Some(above) = live.origin_of(reference.root_of(parent)) else {
                    continue;
                };
                RowLocal::new(Some(above), RowKind::Affine)
                    .with_translation(f32::from_bits(dx), f32::from_bits(dy))
            }
        };
        let held = drawn.rows.get(&row.get());
        if held != Some(&want) {
            failures.push((
                Check::Records,
                format!("node {key}'s origin row {row:?} is {held:?}; the model's {want:?}"),
            ));
        }
    }
}

/// Whether a drawn record matches the model's `want` record, resolving glyph
/// slots through `slots`.
fn record_matches(
    drawn_rec: &Rec,
    want_rec: &WantRec,
    slots: &BTreeMap<u32, (u8, GlyphKeyBits)>,
) -> bool {
    match want_rec {
        WantRec::Raw(raw) => drawn_rec == raw,
        WantRec::Glyph {
            origin,
            key,
            color,
            row,
            flags,
        } => {
            if drawn_rec.0 != KindId::Glyph || drawn_rec.1.len() != GlyphRec::SIZE {
                return false;
            }
            let glyph: GlyphRec = *bytemuck::from_bytes(&drawn_rec.1);
            let Some(&(generation, mapped)) = slots.get(&glyph.slot.index()) else {
                return false;
            };
            generation != 0
                && generation == glyph.slot.generation()
                && mapped == *key
                && glyph.origin == *origin
                && glyph.color() == *color
                && glyph.row() == *row
                && glyph.flags() == *flags
        }
    }
}

/// The records check: the drawing side holds the model's segments and no
/// other, its origin rows, its order along the tree, its palette, and a
/// 1-to-1 live glyph slot table matching every glyph record's key.
fn check_records(
    reference: &Reference,
    live: &Live,
    want: &BTreeMap<Key, Want>,
    drawn: &Drawn,
    failures: &mut Vec<(Check, String)>,
) {
    // Bijection check: every live slot index maps to a distinct GlyphKeyBits.
    let mut seen_keys = HashSet::with_capacity(drawn.slots.len());
    for (&index, &(generation, key)) in &drawn.slots {
        if generation == 0 || !seen_keys.insert(key) {
            failures.push((
                Check::Records,
                format!(
                    "slot table bijection broken at slot {index} (gen {generation}, key {key:?})"
                ),
            ));
            break;
        }
    }
    for (key, want) in want {
        match drawn.segments.get(&want.id.index()) {
            Some(seg) if seg.id == want.id => {
                if (seg.layer, seg.root_row) != (want.layer, want.root_row) {
                    failures.push((
                        Check::Records,
                        format!(
                            "node {key}'s segment is in {:?} with row {:?}; the model's in {:?} \
                             with {:?}",
                            seg.layer, seg.root_row, want.layer, want.root_row
                        ),
                    ));
                }
                if seg.bounds != want.bounds {
                    failures.push((
                        Check::Records,
                        format!(
                            "node {key}'s run bounds {:?}; the model's {:?}",
                            seg.bounds, want.bounds
                        ),
                    ));
                }
                if seg.records.len() != want.records.len()
                    || seg
                        .records
                        .iter()
                        .zip(&want.records)
                        .any(|(d, w)| !record_matches(d, w, &drawn.slots))
                {
                    let at = seg
                        .records
                        .iter()
                        .zip(&want.records)
                        .position(|(d, w)| !record_matches(d, w, &drawn.slots));
                    failures.push((
                        Check::Records,
                        format!(
                            "node {key} draws {} records, the model {}; first difference at \
                             {at:?}",
                            seg.records.len(),
                            want.records.len()
                        ),
                    ));
                }
            }
            held => failures.push((
                Check::Records,
                format!(
                    "node {key}'s segment {:?} is not drawn (its slot holds {:?})",
                    want.id,
                    held.map(|seg| seg.id)
                ),
            )),
        }
    }
    let ids: HashSet<SegmentId> = want.values().map(|want| want.id).collect();
    if let Some(seg) = drawn.segments.values().find(|seg| !ids.contains(&seg.id)) {
        let key = live
            .nodes()
            .id_at(seg.id.index())
            .filter(|&id| segment_of(id) == seg.id)
            .map(|id| live.key_of(id));
        failures.push((
            Check::Records,
            format!(
                "segment {:?} (node {key:?}) is drawn; the model draws nothing there",
                seg.id
            ),
        ));
    }
    check_origin_rows(reference, live, drawn, failures);
    // Painter's order: the drawn keys rise along the tree.
    let mut last: Option<(Key, u64)> = None;
    let mut stack: Vec<Key> = reference.roots.iter().rev().copied().collect();
    while let Some(key) = stack.pop() {
        if let Some(want) = want.get(&key)
            && let Some(seg) = drawn
                .segments
                .get(&want.id.index())
                .filter(|seg| seg.id == want.id)
        {
            if let Some((before, at)) = last
                && seg.key <= at
            {
                failures.push((
                    Check::Records,
                    format!(
                        "node {key}'s key {} is not past node {before}'s {at}",
                        seg.key
                    ),
                ));
                break;
            }
            last = Some((key, seg.key));
        }
        stack.extend(reference.node(key).children.iter().rev());
    }
    if drawn.palette != reference.palette {
        failures.push((
            Check::Records,
            format!(
                "the drawn palette ({} slots) is not the model's ({} slots)",
                drawn.palette.len(),
                reference.palette.len()
            ),
        ));
    }
}

/// The store check: the drawing side holds each published segment as the
/// store does, keyed by its node's label, and nothing the store has not
/// published.
fn check_store(live: &Live, drawn: &Drawn, failures: &mut Vec<(Check, String)>) {
    let (nodes, phases) = (live.nodes(), live.phases());
    for index in 0..nodes.slots() {
        let Some(id) = nodes.id_at(index) else {
            continue;
        };
        let Some(stored) = phases.stored_segment(id) else {
            continue;
        };
        let key = live.key_of(id);
        if stored.published == stored.records.is_empty() {
            failures.push((
                Check::Store,
                format!(
                    "node {key}: published {} with {} records",
                    stored.published,
                    stored.records.len()
                ),
            ));
        }
        if let Some(label) = nodes.node(id).and_then(|node| node.label())
            && stored.key != label
        {
            failures.push((
                Check::Store,
                format!(
                    "node {key}'s stored key {} is not its label {label}",
                    stored.key
                ),
            ));
        }
        let seg = drawn
            .segments
            .get(&index)
            .filter(|seg| seg.id == segment_of(id));
        match (stored.published, seg) {
            (true, Some(seg)) => {
                let held = (seg.key, seg.layer, seg.root_row);
                let store = (stored.key, stored.layer, stored.root_row);
                if held != store {
                    failures.push((
                        Check::Store,
                        format!("node {key}'s drawn (key, layer, row) {held:?}, stored {store:?}"),
                    ));
                }
                if seg.records != stored.records {
                    failures.push((
                        Check::Store,
                        format!(
                            "node {key} draws {} records, the store holds {}, or others",
                            seg.records.len(),
                            stored.records.len()
                        ),
                    ));
                }
                if seg.bounds != stored.bounds {
                    failures.push((
                        Check::Store,
                        format!(
                            "node {key} draws bounds {:?}, the store holds {:?}",
                            seg.bounds, stored.bounds
                        ),
                    ));
                }
            }
            (true, None) => failures.push((
                Check::Store,
                format!("node {key}'s published segment is not drawn"),
            )),
            (false, Some(seg)) => failures.push((
                Check::Store,
                format!("node {key}'s segment {:?} is drawn, not published", seg.id),
            )),
            (false, None) => {}
        }
    }
    if let Some(seg) = drawn.segments.values().find(|seg| {
        !nodes
            .id_at(seg.id.index())
            .filter(|&id| segment_of(id) == seg.id)
            .and_then(|id| phases.stored_segment(id))
            .is_some_and(|stored| stored.published)
    }) {
        failures.push((
            Check::Store,
            format!(
                "segment {:?} is drawn; the store holds no published one",
                seg.id
            ),
        ));
    }
}

/// The writes check: a step wrote exactly the segments whose model records
/// changed and removed exactly those that stopped drawing (but on a FULL
/// step).
fn check_writes(
    before: &BTreeMap<Key, Want>,
    want: &BTreeMap<Key, Want>,
    lasts: &[Last],
    failures: &mut Vec<(Check, String)>,
) {
    if lasts.iter().any(|last| last.full) {
        return;
    }
    let written: BTreeSet<SegmentId> = lasts.iter().flat_map(|last| last.written.clone()).collect();
    let removed: BTreeSet<SegmentId> = lasts.iter().flat_map(|last| last.removed.clone()).collect();
    let want_written: BTreeSet<SegmentId> = want
        .iter()
        .filter(|&(key, want)| before.get(key) != Some(want))
        .map(|(_, want)| want.id)
        .collect();
    let want_removed: BTreeSet<SegmentId> = before
        .iter()
        .filter(|&(key, _)| !want.contains_key(key))
        .map(|(_, was)| was.id)
        .collect();
    for (verb, done, model) in [
        ("wrote", &written, &want_written),
        ("removed", &removed, &want_removed),
    ] {
        if done != model {
            let extra: Vec<_> = done.difference(model).collect();
            let missing: Vec<_> = model.difference(done).collect();
            failures.push((
                Check::Writes,
                format!("the step {verb} {extra:?} the model did not, and not {missing:?}"),
            ));
        }
    }
}

/// The replay check: what a FULL frame would publish now, applied to an empty
/// drawing side, is the drawing side the frames built: its segments, its
/// origin rows (every live one; the frames' side keeps the rows of nodes
/// since gone) and its palette.
fn check_replay(live: &Live, drawn: &Drawn, failures: &mut Vec<(Check, String)>) {
    let mut delta = FrameDelta::new();
    live.phases().replay(&mut delta);
    let mut fresh = Drawn::default();
    fresh.apply(&delta);
    let nodes = live.nodes();
    let origins: BTreeSet<u32> = (0..nodes.slots())
        .filter_map(|index| nodes.node(nodes.id_at(index)?)?.origin_row())
        .map(|row| row.index())
        .collect();
    let replayed: BTreeSet<u32> = fresh.rows.keys().copied().collect();
    if replayed != origins {
        failures.push((
            Check::Replay,
            format!(
                "the replay writes rows {:?} past the origin rows, and not {:?}",
                replayed.difference(&origins).collect::<Vec<_>>(),
                origins.difference(&replayed).collect::<Vec<_>>()
            ),
        ));
    }
    let indices: BTreeSet<u32> = fresh
        .segments
        .keys()
        .chain(drawn.segments.keys())
        .copied()
        .collect();
    let brief = |seg: Option<&drawn::Seg>| {
        seg.map(|seg| (seg.id, seg.key, seg.layer, seg.root_row, seg.records.len()))
    };
    if let Some(index) = indices
        .into_iter()
        .find(|index| fresh.segments.get(index) != drawn.segments.get(index))
    {
        failures.push((
            Check::Replay,
            format!(
                "segment slot {index}: replayed {:?}, drawn {:?}",
                brief(fresh.segments.get(&index)),
                brief(drawn.segments.get(&index))
            ),
        ));
    }
    if let Some((index, row)) = fresh
        .rows
        .iter()
        .find(|&(index, row)| drawn.rows.get(index) != Some(row))
    {
        failures.push((
            Check::Replay,
            format!(
                "row {index}: replayed {row:?}, drawn {:?}",
                drawn.rows.get(index)
            ),
        ));
    }
    if fresh.palette != drawn.palette {
        failures.push((
            Check::Replay,
            format!(
                "the replayed palette ({} slots) is not the drawn one ({} slots)",
                fresh.palette.len(),
                drawn.palette.len()
            ),
        ));
    }
    if fresh.slots != drawn.slots {
        failures.push((
            Check::Replay,
            format!(
                "the replayed glyph slots ({} entries) differ from the drawn ones ({} entries)",
                fresh.slots.len(),
                drawn.slots.len()
            ),
        ));
    }
}

/// F-163: every painting node that waits for no Paint draws, re-run now,
/// what the painter holds.
fn check_recheck(live: &mut Live, failures: &mut Vec<(Check, String)>) {
    let differ = live.harness.core_mut().phases_mut().recheck_paint();
    if !differ.is_empty() {
        let keys: Vec<Key> = differ.iter().map(|&id| live.key_of(id)).collect();
        failures.push((
            Check::Recheck,
            format!("nodes {keys:?}, re-run now, draw other records than the store holds"),
        ));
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
    (24, draw_store),
    (12, draw_set),
    (10, draw_push),
    (6, draw_peer),
    (4, draw_swap),
    (26, draw_reads),
    (8, draw_phase_write),
    (3, draw_spin),
    (4, draw_viewport),
    (6, draw_sidebar),
    (5, draw_data),
    (14, draw_rebind),
    (4, draw_reorder),
    (4, draw_fire),
    (4, draw_palette),
];

/// One op for the model as it stands.
fn draw(rng: &mut Rng, reference: &Reference, run: &Run) -> Op {
    let total: u64 = DRAWS.iter().map(|(weight, _)| weight).sum();
    loop {
        if run.portals
            && rng.chance(17)
            && let Some(op) = portals::draw(rng, reference, run)
        {
            return op;
        }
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
    // An owner names its pop-ups as its only children.
    if parent.is_some_and(|parent| reference.pops.owns(parent)) {
        return None;
    }
    let at = place(rng, reference.siblings(parent));
    let mut spec = spec(rng);
    // The rule sees the flags the node takes at mount (OVERLAY from its
    // parent or its segment too); for a new node it only drops `POINTER`.
    if !reference
        .hit_rule(parent, false, reference.mount_flags(parent, spec))
        .contains(NodeFlags::POINTER)
    {
        spec.flags.remove(NodeFlags::POINTER);
    }
    Some(Op::Mount {
        key: reference.next_key(),
        parent,
        at,
        spec,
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
    if reference.is_empty() {
        return None;
    }
    let key = any_live(rng, reference);
    let node = reference.node(key);
    let below = reference.pointer_below(key);
    // The flags fixed at mount stay whatever the op says: the rule sees
    // the node's own.
    let fixed = NodeFlags::from_bits(node.spec.flags.bits() & NodeFlags::AT_MOUNT.bits());
    Some(Op::Flags {
        key,
        flags: reference.hit_rule(node.parent, below, free_flags(rng) | fixed),
    })
}

fn draw_reserve(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Reserve {
        key: any_live(rng, reference),
        reserve: reserve(rng),
    })
}

/// Half of them on a segment root, whose records and descendants keep
/// its origin row.
fn draw_rows(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    if reference.is_empty() {
        return None;
    }
    let roots: Vec<Key> = reference
        .live
        .iter()
        .copied()
        .filter(|&key| reference.node(key).spec.flags.contains(NodeFlags::ORIGIN))
        .collect();
    let key = if !roots.is_empty() && rng.chance(50) {
        roots[rng.below(roots.len())]
    } else {
        any_live(rng, reference)
    };
    Some(Op::Rows {
        key,
        rows: rows(rng),
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_store(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Store {
        cell: rng.below(CELLS) as u8,
        value: value(rng),
    })
}

/// A set of a local, or now and then of a memo input instead: picked
/// from a copy of the stream at another state, which leaves the stream
/// where it was, so the ops drawn after are the ones drawn before memos
/// came (each hunt fails where it failed before).
// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_set(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    let local = rng.below(LOCALS) as u8;
    let value = value(rng);
    let mut side = Rng(rng.0 ^ 0x4d45_4d4f_494e_5055);
    Some(if side.chance(40) {
        Op::MemoInput {
            input: side.below(INPUTS) as u8,
            value,
        }
    } else {
        Op::Set { local, value }
    })
}

/// A push into either inbox, short of its capacity: a push from the UI
/// thread into a full inbox would wait for ever. Mostly one event, now
/// and then a burst past the frame's budget.
fn draw_push(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    let inbox = rng.below(INBOXES);
    (reference.backlog(inbox) < INBOX - INBOX_ROOM).then(|| Op::Push {
        inbox: inbox as u8,
        local: rng.below(LOCALS) as u8,
        value: value(rng),
        count: if rng.chance(60) {
            1
        } else {
            2 + rng.below(usize::from(BURST) - 1) as u8
        },
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_peer(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Peer {
        peer: rng.below(PEERS) as u8,
        cell: if rng.chance(50) {
            SEVERAL_LATEST
        } else {
            SEVERAL_SHARED
        },
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_swap(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Swap {
        values: [value(rng), value(rng)],
    })
}

/// A read list: now and then the node's own again (no edge may change),
/// otherwise up to four sources of every kind, phase locals in any lane,
/// a keyed parent's child's props often, now and then an immediate
/// repeat. A memo or a memo input takes a source's place now and then,
/// picked from a copy of the stream (see [`draw_set`]).
fn draw_reads(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    if reference.is_empty() {
        return None;
    }
    let key = any_live(rng, reference);
    let lane = rng.below(LANES) as u8;
    let mut srcs = [Src::Cell(0); READS];
    let own = reference.reads_of(key, lane);
    if rng.chance(20) {
        srcs[..own.len()].copy_from_slice(own);
        return Some(Op::Reads {
            key,
            lane,
            srcs,
            len: own.len() as u8,
        });
    }
    let len = rng.below(READS + 1);
    let keyed = reference.node(key).keyed;
    for at in 0..len {
        srcs[at] = if at > 0 && rng.chance(15) {
            srcs[at - 1]
        } else {
            match rng.below(if keyed { 9 } else { 7 }) {
                0 | 1 => Src::Cell(rng.below(CELLS) as u8),
                2 | 3 => Src::Local(rng.below(LOCALS) as u8),
                4 | 5 => Src::Phase(rng.below(PHASE) as u8),
                6 => Src::Extra(rng.below(EXTRA) as u8),
                _ => Src::Props,
            }
        };
        let mut side = Rng(rng.0 ^ 0x4d45_4d4f_5245_4144 ^ at as u64);
        if side.chance(30) {
            srcs[at] = match side.below(8) {
                0..=4 => Src::Memo(side.below(MEMOS) as u8),
                5 | 6 => Src::Input(side.below(INPUTS) as u8),
                _ => Src::ExtraMemo,
            };
        }
    }
    Some(Op::Reads {
        key,
        lane,
        srcs,
        len: len as u8,
    })
}

fn draw_phase_write(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::PhaseWrite {
        key: any_live(rng, reference),
        lane: rng.below(usize::from(PAINT) + 1) as u8,
        cell: rng.below(PHASE) as u8,
    })
}

/// A spin of one to three Builds: short, so most steps still have a
/// quiet window to check that nothing wakes it.
fn draw_spin(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    (!reference.is_empty()).then(|| Op::Spin {
        key: any_live(rng, reference),
        frames: 1 + rng.below(3) as u8,
    })
}

/// New props for a keyed parent's child, from the small range: equal
/// ones come up.
fn draw_rebind(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    let keyed = reference.keyed_children();
    (!keyed.is_empty()).then(|| Op::Rebind {
        key: keyed[rng.below(keyed.len())],
        props: value(rng),
    })
}

/// A reorder of a keyed parent with two children or more.
fn draw_reorder(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    let parents = reference.keyed_parents();
    (!parents.is_empty()).then(|| Op::Reorder {
        parent: parents[rng.below(parents.len())],
        how: rng.below(4) as u8,
    })
}

// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_fire(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Fire {
        local: rng.below(LOCALS) as u8,
        value: value(rng),
    })
}

/// One of the [`SCREENS`]: now and then the one the window has.
// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_viewport(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    let screen = SCREENS[rng.below(SCREENS.len())];
    Some(Op::Viewport {
        width: screen.width,
        height: screen.height,
        halves: screen.halves,
    })
}

/// Mostly A5's toggle, 180 to 189 and back (so a flex child beside a
/// sidebar is committed under A, B and A), otherwise any of
/// [`SIDEBARS`], the one it has among them.
// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_sidebar(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    let width = if rng.chance(60) {
        if reference.values.sidebar == 180 {
            189
        } else {
            180
        }
    } else {
        SIDEBARS[rng.below(SIDEBARS.len())]
    };
    Some(Op::Sidebar { width })
}

/// Any node's parent data, or now and then its node-level box props (picked
/// from a copy of the stream at another state, as [`draw_set`] does, so the
/// main op stream stays aligned with existing mutant hunts).
fn draw_data(rng: &mut Rng, reference: &Reference, _run: &Run) -> Option<Op> {
    if reference.is_empty() {
        return None;
    }
    let key = any_live(rng, reference);
    let data = rng.below(10) as u8;
    let mut side = Rng(rng.0 ^ 0x424f_5850_524f_5053);
    Some(if side.chance(50) {
        let boxp = if side.chance(30) {
            0
        } else {
            side.below(rules::BOXES.len()) as u8
        };
        Op::Box { key, boxp }
    } else {
        let data = if side.chance(40) {
            10 + side.below(rules::DATA.len() - 10) as u8
        } else {
            data
        };
        Op::Data { key, data }
    })
}

/// A few palette slots near the start.
// A draw table entry: every draw returns an `Option`.
#[allow(clippy::unnecessary_wraps)]
fn draw_palette(rng: &mut Rng, _reference: &Reference, _run: &Run) -> Option<Op> {
    Some(Op::Palette {
        first: rng.below(64) as u16,
        count: 1 + rng.below(4) as u8,
        seed: rng.below(256) as u8,
    })
}

/// A value from a small range, so equal stores and sets come up.
fn value(rng: &mut Rng) -> u64 {
    rng.below(VALUES as usize) as u64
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
        segment: segment(rng),
        child_row: None,
        hotkeys_preempt: false,
        init: false,
    }
}

/// A mount's flags: the free ones, and now and then the overlay band.
fn flags(rng: &mut Rng) -> NodeFlags {
    let mut flags = free_flags(rng);
    if rng.chance(15) {
        flags |= NodeFlags::OVERLAY;
    }
    flags
}

/// The flags [`Op::Flags`] draws: none fixed at mount.
fn free_flags(rng: &mut Rng) -> NodeFlags {
    let mut flags = NodeFlags::NONE;
    if rng.chance(20) {
        flags |= NodeFlags::FOCUSABLE;
    }
    if rng.chance(20) {
        flags |= NodeFlags::KEYS;
    }
    // Drawn from a copy of the stream at another state, which leaves the
    // stream where it was: the ops are the ones drawn before `POINTER`
    // joined the flags.
    if Rng(rng.0 ^ 0x504f_494e_5445_5200).chance(35) {
        flags |= NodeFlags::POINTER;
    }
    flags
}

/// A segment for two mounts in five: a root for about one in three of
/// them, an overlay now and then.
fn segment(rng: &mut Rng) -> Option<SegmentSpec> {
    rng.chance(40).then(|| SegmentSpec {
        overlay: rng.chance(5),
        root: rng.chance(30),
    })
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
