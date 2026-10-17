//! Test-only hooks for the incremental-against-fresh oracle (KUI v2 A5).
//!
//! The core design's §2 rule 8 asks for two oracles over the update rule: a
//! randomized test in which every incremental frame equals a fresh build of
//! the same state (GPUI's `randomized_element_tree_matches_full_render`), and
//! a recompute of every cache hit in debug builds (Masonry's
//! `resolve_len_def`), plus a counter of the nodes one write visits. This
//! module is the kui side of all three. kui-test drives them; see
//! `crates/kui-test/tests/a5_incremental_oracle.rs` and
//! `docs/superpowers/plans/2026-10-17-kui-v2-a5-oracle.md`.
//!
//! The whole module, and every call site that reads it, is compiled only
//! under the non-default `incremental-oracle` feature, so a default or
//! release build carries none of it. Both switches are thread-local and off
//! by default: kui-test's harness runs rebuild, layout and render on the
//! calling thread, so one test turning a switch on cannot change what a test
//! beside it under the parallel runner measures.
//!
//! - [`set_bypass_caches`]: every hooked cache misses without reading or
//!   writing an entry (the layout owner, the shape cache, `Memo<V>`'s equal
//!   skip, a repaint boundary's replay). A harness built and driven with it on
//!   produces the "fresh" frame the oracle compares against.
//! - [`set_recompute_on_hit`]: every hooked cache hit is recomputed with the
//!   caches bypassed and the result compared with what the cache returned; a
//!   difference panics at the hit, naming the element.
//! - [`visits`]: per-pass node visit counters for the T0 visit-count test.

use std::cell::Cell;

use crate::layout::Size;

thread_local! {
    static RECOMPUTE_ON_HIT: Cell<bool> = const { Cell::new(false) };
    static BYPASS_CACHES: Cell<bool> = const { Cell::new(false) };
    static VISITS: VisitCells = const { VisitCells::new() };
    static CHECKED: CheckedCells = const { CheckedCells::new() };
}

/// Turn the recompute-on-hit checks on or off for the calling thread.
pub fn set_recompute_on_hit(on: bool) {
    RECOMPUTE_ON_HIT.set(on);
}

/// Whether the recompute-on-hit checks are on for the calling thread.
#[inline]
#[must_use]
pub fn recompute_on_hit() -> bool {
    RECOMPUTE_ON_HIT.get()
}

/// Make every hooked cache miss on the calling thread, without reading or
/// writing an entry.
pub fn set_bypass_caches(on: bool) {
    BYPASS_CACHES.set(on);
}

/// Whether the hooked caches are bypassed on the calling thread.
#[inline]
#[must_use]
pub fn bypass_caches() -> bool {
    BYPASS_CACHES.get()
}

/// Bypasses the caches until dropped, then restores the previous setting. A
/// recompute runs under one, so the work it repeats is computed afresh all
/// the way down instead of from the entries it is checking.
pub(crate) struct BypassScope {
    previous: bool,
}

impl BypassScope {
    pub(crate) fn enter() -> Self {
        let previous = BYPASS_CACHES.replace(true);
        Self { previous }
    }
}

impl Drop for BypassScope {
    fn drop(&mut self) {
        BYPASS_CACHES.set(self.previous);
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
/// `render_visits` the elements whose `render` was called.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Visits {
    /// `Reconciler::reconcile_any_with_outcome` calls, dirty skips included.
    pub reconcile_visits: u64,
    /// Reconciles that got past the dirty skip and ran the view's rebuild.
    pub rebuild_runs: u64,
    /// `LayoutCtx::layout_child*` calls, cache hits included.
    pub layout_visits: u64,
    /// Element `layout` executions: misses, plus recomputes when checking.
    pub layout_runs: u64,
    /// Element `render` calls. A replayed boundary's subtree is not called.
    pub render_visits: u64,
}

struct VisitCells {
    reconcile_visits: Cell<u64>,
    rebuild_runs: Cell<u64>,
    layout_visits: Cell<u64>,
    layout_runs: Cell<u64>,
    render_visits: Cell<u64>,
}

impl VisitCells {
    const fn new() -> Self {
        Self {
            reconcile_visits: Cell::new(0),
            rebuild_runs: Cell::new(0),
            layout_visits: Cell::new(0),
            layout_runs: Cell::new(0),
            render_visits: Cell::new(0),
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
        layout_runs: cells.layout_runs.get(),
        render_visits: cells.render_visits.get(),
    })
}

/// Zero the calling thread's visit counters.
pub fn reset_visits() {
    VISITS.with(|cells| {
        cells.reconcile_visits.set(0);
        cells.rebuild_runs.set(0);
        cells.layout_visits.set(0);
        cells.layout_runs.set(0);
        cells.render_visits.set(0);
    });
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
pub(crate) fn count_rebuild_run() {
    VISITS.with(|cells| bump(&cells.rebuild_runs));
}

#[inline]
pub(crate) fn count_layout_visit() {
    VISITS.with(|cells| bump(&cells.layout_visits));
}

#[inline]
pub(crate) fn count_layout_run() {
    VISITS.with(|cells| bump(&cells.layout_runs));
}

#[inline]
pub(crate) fn count_render_visit() {
    VISITS.with(|cells| bump(&cells.render_visits));
}

/// Cache hits the recompute-on-hit checks verified on the calling thread
/// since the last [`reset_checked_hits`]. An oracle run prints these so it
/// shows each check actually fired.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CheckedHits {
    /// Layout-owner hits re-laid out.
    pub layout: u64,
    /// Shape-cache hits shaped again.
    pub shape: u64,
    /// `Memo<V>` equal skips reconciled again.
    pub memo: u64,
    /// Repaint-boundary replays recorded again.
    pub boundary_replay: u64,
}

struct CheckedCells {
    layout: Cell<u64>,
    shape: Cell<u64>,
    memo: Cell<u64>,
    boundary_replay: Cell<u64>,
}

impl CheckedCells {
    const fn new() -> Self {
        Self {
            layout: Cell::new(0),
            shape: Cell::new(0),
            memo: Cell::new(0),
            boundary_replay: Cell::new(0),
        }
    }
}

/// The calling thread's checked-hit counters.
#[must_use]
pub fn checked_hits() -> CheckedHits {
    CHECKED.with(|cells| CheckedHits {
        layout: cells.layout.get(),
        shape: cells.shape.get(),
        memo: cells.memo.get(),
        boundary_replay: cells.boundary_replay.get(),
    })
}

/// Zero the calling thread's checked-hit counters.
pub fn reset_checked_hits() {
    CHECKED.with(|cells| {
        cells.layout.set(0);
        cells.shape.set(0);
        cells.memo.set(0);
        cells.boundary_replay.set(0);
    });
}

pub(crate) fn count_checked_layout() {
    CHECKED.with(|cells| bump(&cells.layout));
}

pub(crate) fn count_checked_shape() {
    CHECKED.with(|cells| bump(&cells.shape));
}

pub(crate) fn count_checked_memo() {
    CHECKED.with(|cells| bump(&cells.memo));
}

pub(crate) fn count_checked_boundary_replay() {
    CHECKED.with(|cells| bump(&cells.boundary_replay));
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

/// Whether two `Debug` renderings describe the same value, with every number
/// allowed to differ by `tolerance`.
///
/// Both strings are split into number tokens and the text between them; the
/// text must be equal and each pair of numbers within `tolerance`. A number
/// starts at a digit, or at a `-` before a digit, that does not continue an
/// identifier, so `x0` and `u8` stay text. A string literal (`"..."`) is one
/// text token, so the digits of a label such as a price compare exactly.
/// This compares any `Debug` value, every `Primitive` variant included,
/// without a comparator per type.
#[must_use]
pub fn debug_text_matches(a: &str, b: &str, tolerance: f64) -> bool {
    let mut left = DebugTokens::new(a);
    let mut right = DebugTokens::new(b);
    loop {
        match (left.next(), right.next()) {
            (None, None) => return true,
            (Some(DebugToken::Text(x)), Some(DebugToken::Text(y))) if x == y => {}
            (Some(DebugToken::Number(x, xs)), Some(DebugToken::Number(y, ys)))
                if xs == ys || (x - y).abs() <= tolerance => {}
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_text_matches_numbers_within_tolerance_and_text_exactly() {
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
    fn debug_text_keeps_identifier_digits_as_text() {
        // `u8` and `x0` are identifiers, not numbers, so a change in them is
        // a text difference however small the digits.
        assert!(!debug_text_matches("u8", "u9", 1.0));
        assert!(!debug_text_matches("x0: 1.0", "x1: 1.0", 1.0));
        assert!(debug_text_matches("1e-7", "0.0", 0.01));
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
            r#"s: "a\"1", n: 2"#,
            r#"s: "a\"2", n: 2"#,
            0.01
        ));
        assert!(debug_text_matches(
            r#"s: "a\"1", n: 2"#,
            r#"s: "a\"1", n: 2.001"#,
            0.01
        ));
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
