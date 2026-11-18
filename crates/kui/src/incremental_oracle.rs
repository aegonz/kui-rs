//! Test-only hooks for the incremental-against-fresh oracle (KUI v2 A5).
//!
//! The core design's §2 rule 8 asks for two oracles over the update rule: a
//! randomized test in which every incremental frame equals a fresh build of
//! the same state (GPUI's `randomized_element_tree_matches_full_render`), and
//! a recompute of every cache hit in debug builds (Masonry's
//! `resolve_len_def`), plus a counter of the nodes one write visits. This
//! module is the kui side of all three. kui-test drives them; see
//! `crates/kui-test/tests/incremental_frame_matches_fresh_build.rs` and
//! `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`.
//!
//! The whole module, and every call site that reads it, is compiled only
//! under the non-default `incremental-oracle` feature, so a build without it
//! carries none of it. Both switches are thread-local and off by default:
//! kui-test's harness runs rebuild, layout and render on the calling thread,
//! so one test turning a switch on cannot change what a test beside it under
//! the parallel runner measures.
//!
//! - [`set_bypass_caches`]: no hooked cache is read, so every one misses
//!   (the layout owner, the shared shaped-text cache `text::shape_cached`
//!   serves layout, damage and render from, a `TextElement`'s per-element
//!   metrics, `Memo<V>`'s equal skip, a repaint boundary's replay). What a
//!   miss writes is still written, except into the shared shaped-text
//!   cache, which a bypassed shape neither reads nor fills: the layout owner
//!   records each result, a `TextElement` keeps its per-element metrics, a
//!   `Memo` stores the view it rebuilt from, and a boundary captures what it
//!   recorded. Nothing reads those entries while the switch is on. A harness
//!   built and driven with it on produces the "fresh" frame the oracle
//!   compares against.
//! - [`set_recompute_on_hit`]: every hooked cache hit is recomputed with the
//!   caches bypassed and the result compared with what the cache returned; a
//!   difference panics at the hit, naming the element.
//! - [`visits`]: per-pass node visit counters for the T0 visit-count test,
//!   and, while [`set_record_visit_ids`] is on, the distinct elements the
//!   layout and rebuild passes reached ([`visited_ids`]).
//! - [`FrameDamage`]: the damage a window's compositor would scissor for each
//!   frame, computed headless, so the oracle can check it covers every
//!   change.

use std::cell::{Cell, RefCell};

use rustc_hash::FxHashSet;

use crate::damage::{DamageRegion, FullDamageReason, PrimitiveDamageTracker};
use crate::interaction::ElementId;
use crate::layout::{Rect, Size};
use crate::render::{LayerTreeDiffer, Primitive, RecordedPrimitives};
use crate::text::TextMeasurer;

thread_local! {
    static VISITS: VisitCells = const { VisitCells::new() };
    static RECORD_VISIT_IDS: Cell<bool> = const { Cell::new(false) };
    static VISIT_IDS: RefCell<VisitedIds> = RefCell::new(VisitedIds::default());
    static CHECKED: CheckedCells = const { CheckedCells::new() };
    static MEMO_DIRTY_INNER_IDS: RefCell<Vec<ElementId>> = const { RefCell::new(Vec::new()) };
    static MEMO_RECOMPUTE_DEPTH: Cell<u32> = const { Cell::new(0) };
}

/// Turn the recompute-on-hit checks on or off for the calling thread.
pub fn set_recompute_on_hit(on: bool) {
    kui_text::internal::oracle::set_recompute_on_hit(on);
}

/// Whether the recompute-on-hit checks are on for the calling thread.
#[inline]
#[must_use]
pub fn recompute_on_hit() -> bool {
    kui_text::internal::oracle::recompute_on_hit()
}

/// Make every hooked cache miss on the calling thread: no entry is read.
///
/// A miss still records what it computed (the layout owner, a
/// `TextElement`'s metrics, a `Memo`'s view, a boundary's capture), except
/// the shared shaped-text cache (`text::shape_cached`), which is neither
/// read nor written.
pub fn set_bypass_caches(on: bool) {
    kui_text::internal::oracle::set_bypass_caches(on);
}

/// Whether the hooked caches are bypassed on the calling thread.
#[inline]
#[must_use]
pub fn bypass_caches() -> bool {
    kui_text::internal::oracle::bypass_caches()
}

/// Bypasses the caches until dropped, then restores the previous setting. A
/// recompute runs under one, so the work it repeats is computed afresh all
/// the way down instead of from the entries it is checking.
pub(crate) struct BypassScope {
    previous: bool,
}

impl BypassScope {
    pub(crate) fn enter() -> Self {
        let previous = kui_text::internal::oracle::replace_bypass_caches(true);
        Self { previous }
    }
}

impl Drop for BypassScope {
    fn drop(&mut self) {
        kui_text::internal::oracle::set_bypass_caches(self.previous);
    }
}

/// Nodes visited per pass on the calling thread since the last
/// [`reset_visits`].
///
/// A visit is one call into the pass for one element, whether the pass then
/// skips it or does its work; a run is a visit that did the work. The
/// reconcile counters count the elements the reconciler entered below the
/// root (the root's own rebuild is the container's), the layout counters
/// `LayoutCtx::layout_child` calls and the element layouts they ran, and
/// `render_visits` the elements whose `render` was called. The three walk
/// counters count the nodes the container's whole-tree bookkeeping walks
/// visit: the routing-id census, the spatial-index collection and the
/// reconciler's dirty-path index. `focus_search_visits` counts the nodes the
/// container's search by id visits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Visits {
    /// `Reconciler::reconcile_any_with_outcome` calls, dirty skips included.
    pub reconcile_visits: u64,
    /// Reconciles that got past the dirty skip and ran the view's rebuild.
    pub rebuild_runs: u64,
    /// `LayoutCtx::layout_child*` calls, cache hits included.
    pub layout_visits: u64,
    /// Of those, layout-owner cache hits: the call returned the cached size
    /// and ran no layout.
    pub layout_hits: u64,
    /// Element `layout` executions: misses, plus recomputes when checking.
    pub layout_runs: u64,
    /// Element `render` calls. A replayed boundary's subtree is not called.
    pub render_visits: u64,
    /// Nodes the routing-id census visits (`collect_live_id_to_path`: the
    /// `refresh_id_to_path` walks after a rebuild and after layout, and the
    /// hidden subtrees the spatial walk hands to it).
    pub routing_walk_visits: u64,
    /// Nodes the spatial-index collection visits (`collect_spatial_entries`
    /// and `collect_passive_hover_entries`), when an indexed query makes the
    /// container rebuild the index.
    pub spatial_walk_visits: u64,
    /// Nodes the reconciler's dirty-path index collection visits, on a
    /// structural change.
    pub dirty_path_walk_visits: u64,
    /// Nodes the container's search by id visits (`ViewContainer::find_element`):
    /// the focused-element lookup behind the text-input query the host makes
    /// after every input and on every produced frame, and the rare liveness
    /// check of a layout boundary whose owner records are broken.
    pub focus_search_visits: u64,
}

struct VisitCells {
    reconcile_visits: Cell<u64>,
    rebuild_runs: Cell<u64>,
    layout_visits: Cell<u64>,
    layout_hits: Cell<u64>,
    layout_runs: Cell<u64>,
    render_visits: Cell<u64>,
    routing_walk_visits: Cell<u64>,
    spatial_walk_visits: Cell<u64>,
    dirty_path_walk_visits: Cell<u64>,
    focus_search_visits: Cell<u64>,
}

impl VisitCells {
    const fn new() -> Self {
        Self {
            reconcile_visits: Cell::new(0),
            rebuild_runs: Cell::new(0),
            layout_visits: Cell::new(0),
            layout_hits: Cell::new(0),
            layout_runs: Cell::new(0),
            render_visits: Cell::new(0),
            routing_walk_visits: Cell::new(0),
            spatial_walk_visits: Cell::new(0),
            dirty_path_walk_visits: Cell::new(0),
            focus_search_visits: Cell::new(0),
        }
    }
}

/// The calling thread's visit counters.
#[must_use]
pub fn visits() -> Visits {
    VISITS.with(|cells| Visits {
        reconcile_visits: cells.reconcile_visits.get(),
        rebuild_runs: cells.rebuild_runs.get(),
        layout_visits: cells.layout_visits.get(),
        layout_hits: cells.layout_hits.get(),
        layout_runs: cells.layout_runs.get(),
        render_visits: cells.render_visits.get(),
        routing_walk_visits: cells.routing_walk_visits.get(),
        spatial_walk_visits: cells.spatial_walk_visits.get(),
        dirty_path_walk_visits: cells.dirty_path_walk_visits.get(),
        focus_search_visits: cells.focus_search_visits.get(),
    })
}

/// Zero the calling thread's visit counters and empty its [`visited_ids`].
pub fn reset_visits() {
    VISITS.with(|cells| {
        cells.reconcile_visits.set(0);
        cells.rebuild_runs.set(0);
        cells.layout_visits.set(0);
        cells.layout_hits.set(0);
        cells.layout_runs.set(0);
        cells.render_visits.set(0);
        cells.routing_walk_visits.set(0);
        cells.spatial_walk_visits.set(0);
        cells.dirty_path_walk_visits.set(0);
        cells.focus_search_visits.set(0);
    });
    VISIT_IDS.with_borrow_mut(|ids| {
        ids.laid_out.clear();
        ids.rebuilt.clear();
    });
}

/// The distinct elements the layout and rebuild passes reached on the
/// calling thread since the last [`reset_visits`], recorded only while
/// [`set_record_visit_ids`] is on.
///
/// A count can be met by reaching some elements twice and others never (a
/// two-pass stack calls `layout_child` two or more times per child); these
/// sets name the elements reached, so a check can require every element of
/// a tree.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisitedIds {
    /// Elements `LayoutCtx::layout_child*` was called for
    /// ([`Visits::layout_visits`]), cache hits included.
    pub laid_out: FxHashSet<ElementId>,
    /// Elements whose view's rebuild the reconciler ran
    /// ([`Visits::rebuild_runs`]).
    pub rebuilt: FxHashSet<ElementId>,
}

/// Record the distinct elements the layout and rebuild passes reach on the
/// calling thread ([`visited_ids`]). Off by default.
pub fn set_record_visit_ids(on: bool) {
    RECORD_VISIT_IDS.set(on);
}

/// Whether [`visited_ids`] is being recorded on the calling thread.
#[must_use]
pub fn record_visit_ids() -> bool {
    RECORD_VISIT_IDS.get()
}

/// The calling thread's [`VisitedIds`].
#[must_use]
pub fn visited_ids() -> VisitedIds {
    VISIT_IDS.with_borrow(Clone::clone)
}

#[inline]
fn bump(cell: &Cell<u64>) {
    cell.set(cell.get() + 1);
}

#[inline]
pub(crate) fn count_reconcile_visit() {
    VISITS.with(|cells| bump(&cells.reconcile_visits));
}

#[inline]
pub(crate) fn count_rebuild_run(id: ElementId) {
    VISITS.with(|cells| bump(&cells.rebuild_runs));
    if RECORD_VISIT_IDS.get() {
        VISIT_IDS.with_borrow_mut(|ids| {
            ids.rebuilt.insert(id);
        });
    }
}

#[inline]
pub(crate) fn count_layout_visit(id: ElementId) {
    VISITS.with(|cells| bump(&cells.layout_visits));
    if RECORD_VISIT_IDS.get() {
        VISIT_IDS.with_borrow_mut(|ids| {
            ids.laid_out.insert(id);
        });
    }
}

#[inline]
pub(crate) fn count_layout_hit() {
    VISITS.with(|cells| bump(&cells.layout_hits));
}

#[inline]
pub(crate) fn count_layout_run() {
    VISITS.with(|cells| bump(&cells.layout_runs));
}

#[inline]
pub(crate) fn count_render_visit() {
    VISITS.with(|cells| bump(&cells.render_visits));
}

#[inline]
pub(crate) fn count_routing_walk_visit() {
    VISITS.with(|cells| bump(&cells.routing_walk_visits));
}

#[inline]
pub(crate) fn count_spatial_walk_visit() {
    VISITS.with(|cells| bump(&cells.spatial_walk_visits));
}

#[inline]
pub(crate) fn count_dirty_path_walk_visit() {
    VISITS.with(|cells| bump(&cells.dirty_path_walk_visits));
}

#[inline]
pub(crate) fn count_focus_search_visit() {
    VISITS.with(|cells| bump(&cells.focus_search_visits));
}

/// Cache hits the recompute-on-hit checks verified on the calling thread
/// since the last [`reset_checked_hits`]. An oracle run prints these so it
/// shows each check actually fired.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckedHits {
    /// Layout-owner hits re-laid out.
    pub layout: u64,
    /// Shape hits shaped again: hits in the shared shaped-text cache
    /// (`text::shape_cached`, at any scale) and `TextElement` per-element
    /// metrics hits.
    pub shape: u64,
    /// `Memo<V>` equal skips reconciled again, on either arm, those met
    /// inside another memo's recompute included.
    pub memo: u64,
    /// Of those, skips kui took with a dirty inner subtree (the arm a
    /// reactive write under an equal memo takes: the skip reconciled the
    /// dirty path and dirty-skipped the clean parts), counted only outside
    /// another memo's recompute, whose forced pass marks every nested
    /// memo's inner dirty.
    pub memo_dirty_inner: u64,
    /// Repaint-boundary replays recorded again (every kind below included).
    pub boundary_replay: u64,
    /// Of those, replays moved by a translate-only `replay_delta`.
    pub boundary_replay_moved: u64,
    /// Of those, replays under a clip narrower than the captured one. They
    /// are checked like every replay: one to one against a fresh record made
    /// under the clip the capture was recorded under, moved by the delta.
    /// What such a replay shows on screen is the frame comparison's job
    /// ([`visible_primitive`]).
    pub boundary_replay_clipped: u64,
}

struct CheckedCells {
    layout: Cell<u64>,
    memo: Cell<u64>,
    memo_dirty_inner: Cell<u64>,
    boundary_replay: Cell<u64>,
    boundary_replay_moved: Cell<u64>,
    boundary_replay_clipped: Cell<u64>,
}

impl CheckedCells {
    const fn new() -> Self {
        Self {
            layout: Cell::new(0),
            memo: Cell::new(0),
            memo_dirty_inner: Cell::new(0),
            boundary_replay: Cell::new(0),
            boundary_replay_moved: Cell::new(0),
            boundary_replay_clipped: Cell::new(0),
        }
    }
}

/// The calling thread's checked-hit counters.
#[must_use]
pub fn checked_hits() -> CheckedHits {
    CHECKED.with(|cells| CheckedHits {
        layout: cells.layout.get(),
        shape: kui_text::internal::oracle::checked_shape(),
        memo: cells.memo.get(),
        memo_dirty_inner: cells.memo_dirty_inner.get(),
        boundary_replay: cells.boundary_replay.get(),
        boundary_replay_moved: cells.boundary_replay_moved.get(),
        boundary_replay_clipped: cells.boundary_replay_clipped.get(),
    })
}

/// Zero the calling thread's checked-hit counters and empty its list of
/// [`take_checked_memo_dirty_inner_ids`].
pub fn reset_checked_hits() {
    CHECKED.with(|cells| {
        cells.layout.set(0);
        cells.memo.set(0);
        cells.memo_dirty_inner.set(0);
        cells.boundary_replay.set(0);
        cells.boundary_replay_moved.set(0);
        cells.boundary_replay_clipped.set(0);
    });
    kui_text::internal::oracle::reset_checked_shape();
    MEMO_DIRTY_INNER_IDS.with_borrow_mut(Vec::clear);
}

/// Take the `MemoElement`s whose dirty-inner skips the calling thread checked.
///
/// One entry per [`CheckedHits::memo_dirty_inner`] count, in order, since
/// the last call or [`reset_checked_hits`]; taking them empties the list.
#[must_use]
pub fn take_checked_memo_dirty_inner_ids() -> Vec<ElementId> {
    MEMO_DIRTY_INNER_IDS.with_borrow_mut(std::mem::take)
}

pub(crate) fn count_checked_layout() {
    CHECKED.with(|cells| bump(&cells.layout));
}

pub(crate) fn count_checked_shape() {
    kui_text::internal::oracle::count_checked_shape();
}

/// Count one checked `Memo` skip on the `MemoElement` `id`. `dirty_inner`:
/// kui took the skip with a dirty inner subtree, and `id` joins
/// [`take_checked_memo_dirty_inner_ids`]. Inside another memo's recompute (a
/// [`MemoRecomputeScope`] is open) the arm is the forced pass's doing, not
/// kui's, so only [`CheckedHits::memo`] counts it.
pub(crate) fn count_checked_memo(id: ElementId, dirty_inner: bool) {
    let nested = MEMO_RECOMPUTE_DEPTH.get() > 0;
    let kui_dirty_inner = dirty_inner && !nested;
    CHECKED.with(|cells| {
        bump(&cells.memo);
        if kui_dirty_inner {
            bump(&cells.memo_dirty_inner);
        }
    });
    if kui_dirty_inner {
        MEMO_DIRTY_INNER_IDS.with_borrow_mut(|ids| ids.push(id));
    }
}

/// Open while a `Memo` recompute forces its inner subtree through
/// reconcile, so the memos that pass meets count as nested.
pub(crate) struct MemoRecomputeScope(());

impl MemoRecomputeScope {
    pub(crate) fn enter() -> Self {
        MEMO_RECOMPUTE_DEPTH.set(MEMO_RECOMPUTE_DEPTH.get() + 1);
        Self(())
    }
}

impl Drop for MemoRecomputeScope {
    fn drop(&mut self) {
        MEMO_RECOMPUTE_DEPTH.set(MEMO_RECOMPUTE_DEPTH.get() - 1);
    }
}

pub(crate) fn count_checked_boundary_replay(moved: bool, clipped: bool) {
    CHECKED.with(|cells| {
        bump(&cells.boundary_replay);
        if moved {
            bump(&cells.boundary_replay_moved);
        }
        if clipped {
            bump(&cells.boundary_replay_clipped);
        }
    });
}

/// How far apart two coordinates of the same output may lie and still match,
/// in logical pixels.
///
/// The layout owner hits on constraints within `LAYOUT_EPSILON` (0.001) of
/// the cached ones, so a recompute under the incoming constraints can move a
/// size by that much; a replayed capture moved by its delta lands within
/// float rounding of a fresh record. A hundredth of a pixel is well above
/// both and well below anything visible.
pub const COORDINATE_TOLERANCE: f64 = 0.01;

/// Whether two sizes match within [`COORDINATE_TOLERANCE`].
#[must_use]
pub fn sizes_match(a: Size, b: Size) -> bool {
    f64::from((a.width - b.width).abs()) <= COORDINATE_TOLERANCE
        && f64::from((a.height - b.height).abs()) <= COORDINATE_TOLERANCE
}

/// `value`'s `Debug` text without the lazily filled bounds caches
/// (`cached_aabb: OnceLock(..)`): whether a primitive's bounds were asked
/// for yet is not part of what it draws, and asking fills the cache.
#[must_use]
pub fn canonical_debug(value: &impl std::fmt::Debug) -> String {
    strip_bounds_caches(&format!("{value:?}"))
}

fn strip_bounds_caches(text: &str) -> String {
    const FIELD: &str = ", cached_aabb: OnceLock(";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find(FIELD) {
        out.push_str(&rest[..start]);
        let after = &rest[start + FIELD.len()..];
        // Skip to the parenthesis that closes `OnceLock(`.
        let mut depth = 1_usize;
        let mut end = after.len();
        for (index, byte) in after.bytes().enumerate() {
            match byte {
                b'(' => depth += 1,
                b')' => {
                    depth -= 1;
                    if depth == 0 {
                        end = index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

/// The `Debug` field names whose numbers are logical-pixel coordinates or
/// sizes, compared within the tolerance by [`debug_text_matches`].
const COORDINATE_FIELDS: &[&str] = &[
    "x",
    "y",
    "width",
    "height",
    "top",
    "left",
    "bottom",
    "right",
    "top_left",
    "top_right",
    "bottom_left",
    "bottom_right",
    "max_width",
    "bounds_height",
    "font_size",
    "letter_spacing",
    "radius",
];

/// Whether a number under `field` (the `index`-th element when the field is
/// an array) is a coordinate or size. A `Transform2D`'s `elements` are
/// `[a, b, c, d, tx, ty]`: the translation terms are coordinates, the linear
/// terms are not.
fn is_coordinate(field: Option<&str>, index: Option<usize>) -> bool {
    match (field, index) {
        (Some("elements"), Some(index)) => index >= 4,
        (Some(field), _) => COORDINATE_FIELDS.contains(&field),
        (None, _) => false,
    }
}

/// Tracks which `Debug` field the next number belongs to.
#[derive(Default)]
struct FieldTracker<'a> {
    field: Option<&'a str>,
    /// The index of the next number inside an array opened right after
    /// `field`.
    index: Option<usize>,
}

impl<'a> FieldTracker<'a> {
    fn on_text(&mut self, text: &'a str) {
        // A string literal is content: a `:` or `]` inside it is not
        // structure.
        if text.starts_with('"') {
            return;
        }
        if text.contains(']') {
            self.index = None;
        }
        if let Some((field, after)) = last_field(text) {
            self.field = Some(field);
            self.index = after.contains('[').then_some(0);
        }
    }

    /// The class of the number just read, and advance an array index.
    fn on_number(&mut self) -> bool {
        let coordinate = is_coordinate(self.field, self.index);
        if let Some(index) = &mut self.index {
            *index += 1;
        }
        coordinate
    }
}

/// The last `name: ` in `text`, and the text after it.
fn last_field(text: &str) -> Option<(&str, &str)> {
    let bytes = text.as_bytes();
    let mut search = text.len();
    while let Some(colon) = text[..search].rfind(':') {
        search = colon;
        let followed_by_space = bytes.get(colon + 1) == Some(&b' ');
        let start = text[..colon]
            .rfind(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .map_or(0, |index| index + 1);
        if followed_by_space && start < colon && !text[..start].ends_with(':') {
            return Some((&text[start..colon], &text[colon + 1..]));
        }
    }
    None
}

/// Whether two `Debug` renderings describe the same value.
///
/// Both strings are split into number tokens and the text between them; the
/// text must be equal. A number under a coordinate or size field (`x`, `y`,
/// `width`, `height`, corner radii, `max_width`, `font_size`, a
/// `Transform2D`'s translation terms; see `COORDINATE_FIELDS`) may differ
/// by `tolerance`; every other number, a `Transform2D`'s linear terms, a
/// colour channel or a `line_height` included, must be equal. A number
/// starts at a digit, or at a `-` before a digit, that does not continue an
/// identifier, so `x0` and `u8` stay text. A string literal (`"..."`) is one
/// text token, so the digits of a label such as a price compare exactly.
/// This compares any `Debug` value, every `Primitive` variant included,
/// without a comparator per type.
#[must_use]
pub fn debug_text_matches(a: &str, b: &str, tolerance: f64) -> bool {
    let mut left = DebugTokens::new(a);
    let mut right = DebugTokens::new(b);
    let mut fields = FieldTracker::default();
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(DebugToken::Text(x)), Some(DebugToken::Text(y))) if x == y => {
                fields.on_text(x);
            }
            (Some(DebugToken::Number(x, xs)), Some(DebugToken::Number(y, ys))) => {
                let coordinate = fields.on_number();
                if xs != ys && !(coordinate && (x - y).abs() <= tolerance) {
                    return false;
                }
            }
            _ => return false,
        }
    }
}

enum DebugToken<'a> {
    Text(&'a str),
    /// The parsed value and its source text (equal text always matches, so
    /// `NaN` and `inf` compare equal to themselves).
    Number(f64, &'a str),
}

struct DebugTokens<'a> {
    source: &'a str,
    position: usize,
}

impl<'a> DebugTokens<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            source,
            position: 0,
        }
    }

    fn number_starts_at(bytes: &[u8], index: usize) -> bool {
        let continues_identifier = index > 0
            && (bytes[index - 1].is_ascii_alphanumeric()
                || bytes[index - 1] == b'_'
                || bytes[index - 1] == b'.');
        if continues_identifier {
            return false;
        }
        match bytes[index] {
            b'0'..=b'9' => true,
            b'-' => bytes.get(index + 1).is_some_and(u8::is_ascii_digit),
            _ => false,
        }
    }

    /// The index just past the string literal that opens at `start`,
    /// skipping escaped quotes; the end of input if it never closes.
    fn string_end(bytes: &[u8], start: usize) -> usize {
        let mut end = start + 1;
        while end < bytes.len() {
            match bytes[end] {
                b'\\' => end += 2,
                b'"' => return end + 1,
                _ => end += 1,
            }
        }
        bytes.len()
    }

    fn number_end(bytes: &[u8], start: usize) -> usize {
        let mut end = start + 1;
        while end < bytes.len() {
            let byte = bytes[end];
            let exponent_sign =
                (byte == b'-' || byte == b'+') && matches!(bytes[end - 1], b'e' | b'E');
            let exponent = (byte == b'e' || byte == b'E')
                && bytes
                    .get(end + 1)
                    .is_some_and(|next| next.is_ascii_digit() || *next == b'-' || *next == b'+');
            if byte.is_ascii_digit() || byte == b'.' || exponent || exponent_sign {
                end += 1;
            } else {
                break;
            }
        }
        end
    }
}

impl<'a> Iterator for DebugTokens<'a> {
    type Item = DebugToken<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let bytes = self.source.as_bytes();
        let start = self.position;
        if start >= bytes.len() {
            return None;
        }
        if bytes[start] == b'"' {
            let end = Self::string_end(bytes, start).min(bytes.len());
            self.position = end;
            return Some(DebugToken::Text(&self.source[start..end]));
        }
        if Self::number_starts_at(bytes, start) {
            let end = Self::number_end(bytes, start);
            self.position = end;
            let text = &self.source[start..end];
            let value = text.parse::<f64>().unwrap_or(f64::NAN);
            return Some(DebugToken::Number(value, text));
        }
        let mut end = start + 1;
        while end < bytes.len() && bytes[end] != b'"' && !Self::number_starts_at(bytes, end) {
            end += 1;
        }
        self.position = end;
        Some(DebugToken::Text(&self.source[start..end]))
    }
}

// ---------------------------------------------------------------------------
// Damage

/// The damage a window's compositor scissors for each frame, computed
/// headless from the frames a harness renders.
///
/// It runs the compositor's own per-frame update
/// (`graphics::compositor::update_damage_for_frame`: the layer-tree differ
/// for boundary-owned content plus the primitive tracker for the tail, or the
/// flat primitive diff on a frame without boundaries), seeds full damage on
/// the first frame and on a viewport change as `Compositor::new` and
/// `Compositor::resize` do, and clears the damage after each frame as a
/// presented frame does. Feed it every frame the harness renders, in order.
pub struct FrameDamage {
    damage: DamageRegion,
    layer_damage: LayerTreeDiffer,
    primitive_damage: PrimitiveDamageTracker,
    viewport: Option<Size>,
}

impl FrameDamage {
    /// A tracker that measures text with `text_measurer`, as the window's
    /// compositor measures with the window's.
    #[must_use]
    pub fn new(text_measurer: TextMeasurer) -> Self {
        Self {
            damage: DamageRegion::new(),
            layer_damage: LayerTreeDiffer::new(),
            primitive_damage: PrimitiveDamageTracker::with_text_measurer(text_measurer),
            viewport: None,
        }
    }

    /// The damage for `recorded`, the next frame, drawn into `viewport`.
    pub fn diff(&mut self, recorded: RecordedPrimitives<'_>, viewport: Size) -> DamageRegion {
        if self.viewport != Some(viewport) {
            let reason = if self.viewport.is_none() {
                FullDamageReason::InitialFrame
            } else {
                FullDamageReason::Resize
            };
            self.damage.mark_full_with_reason(viewport, reason);
            self.viewport = Some(viewport);
        }
        crate::graphics::update_damage_for_frame(
            &mut self.damage,
            &mut self.layer_damage,
            &mut self.primitive_damage,
            viewport,
            recorded,
        );
        std::mem::take(&mut self.damage)
    }
}

/// What a primitive damages when it appears, disappears or changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PrimitiveDamage {
    /// Nothing visible (empty, transparent or zero-sized).
    Nothing,
    /// This window-space rect.
    Rect(Rect),
    /// The whole viewport (bounds the tracker cannot prove).
    Full,
}

/// What `primitive` damages, by the damage tracker's own bounds.
///
/// Those bounds include stroke, anti-aliasing and text outsets. The oracle
/// checks which primitives a frame damages, not these bounds: geometry is
/// the pixel oracle's.
#[must_use]
pub fn primitive_damage(primitive: &Primitive, measurer: Option<&TextMeasurer>) -> PrimitiveDamage {
    crate::damage::oracle_primitive_damage(primitive, measurer)
}

/// How far, in px, a primitive the clip cuts must reach into its effective
/// clip on both axes to count as shown in [`visible_primitive`].
pub const VISIBLE_EDGE: f32 = 1.0;

/// The form of `primitive` that reaches the screen under the clip `clip`.
///
/// `clip` is the effective clip around it (`None`: unclipped). Each plain or
/// clipped group gets the clip around it intersected into its own. A
/// primitive whose damage bounds lie wholly inside its effective clip
/// (within [`COORDINATE_TOLERANCE`]) is kept, however thin; one the clip
/// cuts is dropped when it reaches no more than [`VISIBLE_EDGE`] px into the
/// clip on either axis, and a group left empty is dropped. `None` when
/// nothing shows.
///
/// Two frames can draw the same pixels through different clip nesting: a
/// repaint boundary replayed under a narrower clip than it was captured under
/// keeps the nested clips intersected with the old clip and the primitives
/// the old clip showed, while a fresh record intersects the nested clips with
/// the new clip and culls what it hides. Their visible forms are equal. Text
/// needs `measurer` for its bounds; without one it is never dropped. An
/// effect group is kept or dropped whole, by its own bounds. A primitive the
/// clip cuts down to at most [`VISIBLE_EDGE`] px is invisible to the
/// comparison; a 1 px separator or caret wholly inside its clip is not.
#[must_use]
pub fn visible_primitive(
    primitive: &Primitive,
    clip: Option<Rect>,
    measurer: Option<&TextMeasurer>,
) -> Option<Primitive> {
    if let Primitive::Group(group) = primitive
        && group.effect.is_none()
    {
        let effective = match (clip, group.clip) {
            (Some(outer), Some(own)) => Some(outer.intersection(&own).unwrap_or(Rect::ZERO)),
            (outer, own) => own.or(outer),
        };
        let primitives: Vec<Primitive> = group
            .primitives
            .iter()
            .filter_map(|child| visible_primitive(child, effective, measurer))
            .collect();
        if primitives.is_empty() {
            return None;
        }
        return Some(Primitive::Group(crate::render::GroupPrimitive {
            primitives,
            clip: group.clip.and(effective),
            effect: None,
            cached_aabb: std::sync::OnceLock::new(),
        }));
    }
    let Some(clip) = clip else {
        return Some(primitive.clone());
    };
    match primitive_damage(primitive, measurer) {
        PrimitiveDamage::Rect(bounds) => {
            // Nothing clipped: the primitive shows whole, however thin.
            let slack = COORDINATE_TOLERANCE as f32;
            let unclipped = bounds.origin.x >= clip.origin.x - slack
                && bounds.origin.y >= clip.origin.y - slack
                && bounds.max_x() <= clip.max_x() + slack
                && bounds.max_y() <= clip.max_y() + slack;
            if unclipped {
                return Some(primitive.clone());
            }
            let width = bounds.max_x().min(clip.max_x()) - bounds.origin.x.max(clip.origin.x);
            let height = bounds.max_y().min(clip.max_y()) - bounds.origin.y.max(clip.origin.y);
            (width > VISIBLE_EDGE && height > VISIBLE_EDGE).then(|| primitive.clone())
        }
        PrimitiveDamage::Nothing | PrimitiveDamage::Full => Some(primitive.clone()),
    }
}

/// The parts of `rect` that no rect of `damage` covers, ignoring slivers
/// thinner than [`COORDINATE_TOLERANCE`].
#[must_use]
pub fn uncovered(rect: Rect, damage: &DamageRegion) -> Vec<Rect> {
    let mut remaining = vec![rect];
    for covered in damage.rects() {
        remaining = remaining
            .into_iter()
            .flat_map(|part| part.subtract(*covered))
            .collect();
        if remaining.is_empty() {
            break;
        }
    }
    let sliver = COORDINATE_TOLERANCE as f32;
    remaining.retain(|part| part.width() > sliver && part.height() > sliver);
    remaining
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_replay_under_a_narrower_clip_has_the_visible_form_of_a_fresh_record() {
        use crate::layout::Point;
        use crate::style::Color;

        let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(Point::new(x, y), Size::new(w, h));
        let fill = |bounds: Rect| {
            let mut ctx = crate::render::RenderContext::new();
            ctx.fill_rect(bounds, Color::RED);
            ctx.into_primitives().remove(0)
        };
        // Captured under a 100 px tall clip: a label clipped to itself, and
        // a rect the clip showed whole.
        let replayed = Primitive::clipped_group(
            vec![
                Primitive::clipped_group(
                    vec![fill(rect(0.0, 80.0, 40.0, 20.0))],
                    rect(0.0, 80.0, 40.0, 20.0),
                ),
                fill(rect(0.0, 90.0, 40.0, 10.0)),
            ],
            rect(0.0, 0.0, 200.0, 85.0),
        );
        // A fresh record under the 85 px clip intersects the label's clip
        // and culls the rect the new clip hides.
        let fresh = Primitive::clipped_group(
            vec![Primitive::clipped_group(
                vec![fill(rect(0.0, 80.0, 40.0, 20.0))],
                rect(0.0, 80.0, 40.0, 5.0),
            )],
            rect(0.0, 0.0, 200.0, 85.0),
        );
        assert_ne!(canonical_debug(&replayed), canonical_debug(&fresh));
        let visible = |primitive: &Primitive| {
            canonical_debug(&visible_primitive(primitive, None, None).expect("it shows"))
        };
        assert_eq!(visible(&replayed), visible(&fresh));
        assert!(
            visible_primitive(
                &fill(rect(0.0, 90.0, 40.0, 10.0)),
                Some(rect(0.0, 0.0, 200.0, 85.0)),
                None
            )
            .is_none(),
            "a primitive wholly outside its clip does not show"
        );
    }

    #[test]
    fn a_hairline_wholly_inside_its_clip_shows_and_a_cut_sliver_does_not() {
        use crate::layout::Point;
        use crate::style::Color;

        let rect = |x: f32, y: f32, w: f32, h: f32| Rect::new(Point::new(x, y), Size::new(w, h));
        let fill = |bounds: Rect| {
            let mut ctx = crate::render::RenderContext::new();
            ctx.fill_rect(bounds, Color::RED);
            ctx.into_primitives().remove(0)
        };
        let clip = rect(0.0, 0.0, 200.0, 85.0);
        // A 1 px separator inside a scroll view: the clip cuts nothing.
        let separator = fill(rect(10.0, 40.0, 180.0, 1.0));
        assert_eq!(
            primitive_damage(&separator, None),
            PrimitiveDamage::Rect(rect(10.0, 40.0, 180.0, 1.0)),
            "a plain fill's damage bounds are its rect, with no outset"
        );
        assert!(
            visible_primitive(&separator, Some(clip), None).is_some(),
            "a 1 px primitive wholly inside its clip shows"
        );
        let in_group = Primitive::clipped_group(vec![separator], clip);
        let visible = visible_primitive(&in_group, None, None).expect("the group shows");
        assert_eq!(canonical_debug(&visible), canonical_debug(&in_group));
        // A rect the clip's bottom edge cuts to its top 0.5 px.
        let sliver = fill(rect(10.0, 84.5, 180.0, 10.0));
        assert!(
            visible_primitive(&sliver, Some(clip), None).is_none(),
            "a primitive the clip cuts to half a pixel does not show"
        );
    }

    #[test]
    fn debug_text_matches_coordinates_within_tolerance_and_text_exactly() {
        assert!(debug_text_matches(
            "Rect { x: 1.0, y: -2.5 }",
            "Rect { x: 1.004, y: -2.5 }",
            0.01
        ));
        assert!(!debug_text_matches(
            "Rect { x: 1.0, y: -2.5 }",
            "Rect { x: 1.02, y: -2.5 }",
            0.01
        ));
        assert!(!debug_text_matches(
            "Rect { x: 1.0 }",
            "Line { x: 1.0 }",
            0.01
        ));
        assert!(!debug_text_matches("[1.0, 2.0]", "[1.0, 2.0, 3.0]", 0.01));
    }

    #[test]
    fn debug_text_compares_dimensionless_numbers_exactly() {
        // A transform's linear terms are a scale or a rotation: 0.004 of
        // them is 1.6 px across a 400 px element, so they must be equal.
        assert!(!debug_text_matches(
            "Transform2D { elements: [1.0, 0.0, 0.0, 1.0, 5.0, 5.0] }",
            "Transform2D { elements: [1.004, 0.0, 0.0, 1.0, 5.0, 5.0] }",
            0.01
        ));
        // Its translation terms are coordinates.
        assert!(debug_text_matches(
            "Transform2D { elements: [1.0, 0.0, 0.0, 1.0, 5.0, 5.0] }",
            "Transform2D { elements: [1.0, 0.0, 0.0, 1.0, 5.004, 4.996] }",
            0.01
        ));
        // The array index resets for the next array and after it closes.
        assert!(!debug_text_matches(
            "elements: [1.0, 0.0, 0.0, 1.0, 5.0, 5.0], line_height: 1.4",
            "elements: [1.0, 0.0, 0.0, 1.0, 5.0, 5.0], line_height: 1.404",
            0.01
        ));
        assert!(!debug_text_matches("opacity: 0.5", "opacity: 0.505", 0.01));
        assert!(!debug_text_matches("n: 2", "n: 2.001", 0.01));
        // A number with no field is not a coordinate either.
        assert!(!debug_text_matches("Some(1.0)", "Some(1.004)", 0.01));
        // A field reached through a tuple variant keeps its name.
        assert!(debug_text_matches(
            "max_width: Some(80.0)",
            "max_width: Some(80.004)",
            0.01
        ));
    }

    #[test]
    fn debug_text_keeps_identifier_digits_as_text() {
        // `u8` and `x0` are identifiers, not numbers, so a change in them is
        // a text difference however small the digits.
        assert!(!debug_text_matches("u8", "u9", 1.0));
        assert!(!debug_text_matches("x0: 1.0", "x1: 1.0", 1.0));
        assert!(debug_text_matches("x: 1e-7", "x: 0.0", 0.01));
        assert!(debug_text_matches("NaN", "NaN", 0.01));
        assert!(!debug_text_matches("x: NaN", "x: 1.0", 0.01));
    }

    #[test]
    fn debug_text_compares_string_literals_exactly() {
        // A label's digits are content: one cent is a different price.
        assert!(!debug_text_matches(
            r#"Text { content: "179.11", x: 1.0 }"#,
            r#"Text { content: "179.12", x: 1.0 }"#,
            0.01
        ));
        assert!(debug_text_matches(
            r#"Text { content: "179.11", x: 1.0 }"#,
            r#"Text { content: "179.11", x: 1.004 }"#,
            0.01
        ));
        // An escaped quote does not end the literal.
        assert!(!debug_text_matches(
            r#"s: "a\"1", x: 2"#,
            r#"s: "a\"2", x: 2"#,
            0.01
        ));
        assert!(debug_text_matches(
            r#"s: "a\"1", x: 2"#,
            r#"s: "a\"1", x: 2.001"#,
            0.01
        ));
    }

    #[test]
    fn canonical_debug_drops_the_bounds_caches() {
        assert_eq!(
            strip_bounds_caches(
                "Rect(R { a: 1, cached_aabb: OnceLock(Rect { o: P(1) }) }), \
                 Rect(R { a: 1, cached_aabb: OnceLock(<uninit>) })"
            ),
            "Rect(R { a: 1 }), Rect(R { a: 1 })"
        );
    }

    #[test]
    fn uncovered_reports_what_the_damage_misses() {
        let mut damage = DamageRegion::new();
        damage.mark_rect(Rect::from_xywh(0.0, 0.0, 10.0, 10.0));
        assert!(uncovered(Rect::from_xywh(2.0, 2.0, 5.0, 5.0), &damage).is_empty());
        let missed = uncovered(Rect::from_xywh(5.0, 0.0, 10.0, 10.0), &damage);
        assert_eq!(missed, vec![Rect::from_xywh(10.0, 0.0, 5.0, 10.0)]);
        assert_eq!(
            uncovered(Rect::from_xywh(20.0, 0.0, 1.0, 1.0), &DamageRegion::new()),
            vec![Rect::from_xywh(20.0, 0.0, 1.0, 1.0)]
        );
    }

    #[test]
    fn visit_ids_are_recorded_only_while_switched_on() {
        let (a, b) = (ElementId::new(), ElementId::new());
        reset_visits();
        count_layout_visit(a);
        assert!(
            visited_ids().laid_out.is_empty(),
            "off by default: the visit is counted, not recorded"
        );
        set_record_visit_ids(true);
        count_layout_visit(a);
        count_layout_visit(a);
        count_rebuild_run(b);
        set_record_visit_ids(false);
        let ids = visited_ids();
        assert_eq!(visits().layout_visits, 3);
        assert_eq!(
            ids.laid_out.len(),
            1,
            "an element laid out twice is one element"
        );
        assert!(ids.laid_out.contains(&a) && ids.rebuilt.contains(&b));
        reset_visits();
        assert_eq!(visited_ids(), VisitedIds::default());
    }

    #[test]
    fn switches_are_thread_local_and_scoped() {
        assert!(!bypass_caches());
        {
            let _scope = BypassScope::enter();
            assert!(bypass_caches());
            std::thread::spawn(|| assert!(!bypass_caches()))
                .join()
                .expect("probe thread");
        }
        assert!(!bypass_caches(), "the scope restores the previous setting");
    }
}
