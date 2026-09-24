//! Process-wide cache of cosmic_text shape results.
//!
//! samply profiling of the live `client-terminal` binary running SPY 1x
//! replay (May 2026) attributed ~41% of every render-thread frame to
//! `TextMeasurer::measure_with_metrics` (inclusive), with
//! `cosmic_text::font::fallback::FontFallbackIter::next` as the dominant
//! 17.6% SELF hot spot. Three call sites re-shape the SAME unchanged
//! strings every frame:
//!
//! - `kui::damage::primitives::primitive_damage_bounds` — 48.5%
//! - `<TextElement as Element>::layout` — 38.1%
//! - `kui::composites::stable_text_slot::compute_min_width` — 8.8%
//!
//! This module provides the missing piece: a process-wide LRU cache keyed
//! on `(font_id, size_quantized, scale_quantized, locale_script_hash,
//! content_hash, content_len)` that all three callers consult through
//! `TextMeasurer::measure_with_metrics`. Cache hits return cached
//! [`TextMetrics`](crate::text::TextMetrics) with zero new shaping work;
//! cache misses re-shape via cosmic_text and insert.
//!
//! Sizing/eviction: a [`lru::LruCache`] with a 4096-entry cap, sufficient
//! for a multi-chart dashboard (typical tick labels + OHLC values + chrome
//! strings total well under 1000 distinct strings). Entries are small
//! (`TextMetrics` is 24 bytes; an `Arc` adds 8), so ~100 KB worst-case —
//! small compared to the GPU-side glyph atlas already in cache.
//!
//! Quality preservation:
//!
//! - The quantized-size key uses 1/4-px granularity (`size_px * 4.0`).
//!   Subpixel-equivalent renders share the cache; subpixel positioning is
//!   recomputed at the use site from the cached metrics.
//! - Dynamic font fallback: if a font is loaded after the cache populated
//!   for a glyph that previously fell back, [`ShapeCache::clear`] is the
//!   coarse-grained reset signal. The current commit does not yet wire
//!   this to the `FontSystem` reload hook — see ADR-019.
//! - The `locale_script_hash` field stops cross-locale collisions.
//!
//! See ADR-019 for the full rationale and design alternatives.

use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lru::LruCache;
use parking_lot::Mutex;
use rustc_hash::FxHasher;

use crate::style::{TextOverflow, TextStyle};
use crate::text::TextMetrics;

/// Whether this style truncates its content from the exact max width
/// (ellipsis rewrite). Mirrors the `TextBuffer::new` ellipsization
/// arms: `Ellipsis` with a line cap of 1 (single-line) or >1
/// (multi-line); `max_lines == 0` never truncates.
pub(crate) fn ellipsis_truncates(style: &TextStyle) -> bool {
    style.overflow == TextOverflow::Ellipsis && style.max_lines > 0
}

/// F2: the ONE max-width quantization policy for the text pipeline.
///
/// Layout (the measure-side [`ShapeKey`]), paint (the render-side
/// `TextBufferCache::compute_key`), and the shaper itself
/// (`TextBuffer::new`) all derive their width handling from this pair
/// of functions, so the two caches can never disagree about which
/// widths share a slot, and every occupant of a slot saw the identical
/// wrap input:
///
/// - [`max_width_key_lane`] — the cache-key lane: 1px bins for
///   wrap/clip text, exact bits for ellipsis-truncated text, one
///   sentinel for unbounded (`None` or non-finite).
/// - [`shaping_max_width`] — the width actually handed to cosmic-text:
///   the SAME 1px-rounded value the key bins on, or the exact width
///   for ellipsis text (whose key carries exact bits).
///
/// Pre-F2 the measure cache binned at 1px while the render cache
/// binned at 8px, and both shaped with the FIRST caller's raw width:
/// a 1px-step resize re-measured every pixel but re-wrapped painted
/// glyphs only every 8px, so text could overflow or clip by up to 8px
/// and measured line counts could disagree with painted lines.
///
/// Returns `(quantized_px, exact_bits)`. `exact_bits` is `0` unless
/// the style ellipsis-truncates; the `overflow` discriminant already
/// in both keys keeps ellipsis and non-ellipsis styles from aliasing,
/// so the zero default cannot collide.
pub(crate) fn max_width_key_lane(style: &TextStyle, max_width: Option<f32>) -> (i32, u32) {
    match max_width {
        Some(width) if width.is_finite() => {
            let exact_bits = if ellipsis_truncates(style) {
                width.to_bits()
            } else {
                0
            };
            (width.round() as i32, exact_bits)
        }
        // None and non-finite widths both shape unbounded — one slot.
        _ => (i32::MIN, 0),
    }
}

/// The width cosmic-text should wrap at for a given caller `max_width`
/// (see [`max_width_key_lane`] — the two MUST stay in lockstep).
/// `None` means unbounded.
pub(crate) fn shaping_max_width(style: &TextStyle, max_width: Option<f32>) -> Option<f32> {
    match max_width {
        Some(width) if width.is_finite() => {
            if ellipsis_truncates(style) {
                // Exact-keyed: truncation reads the exact width, and the
                // rewritten text must wrap at the width the truncation
                // predicate used.
                Some(width)
            } else {
                // Quantize wrap input to the key bin so every slot
                // occupant wraps identically.
                Some(width.round())
            }
        }
        _ => None,
    }
}

/// LRU cap. Holds the working set for a multi-chart dashboard with
/// room for transient strings (drag overlays, hover tooltips, etc.).
/// Increase only if profiling shows the cache thrashes — entries are
/// small but every additional entry holds an `Arc<TextMetrics>` and
/// a `ShapeKey` (~48 bytes total).
const SHAPE_CACHE_CAPACITY: usize = 4096;

/// Hash key for a single shape result.
///
/// Captures every input that affects the shaped output: the resolved
/// font face, the quantized pixel size, the per-display scale factor,
/// the locale/script hint, the content hash, and the content length.
/// All `Hash + Eq` so the key can drive an `LruCache<ShapeKey, _>`.
///
/// The hashed `content_hash` + `content_len` pair guards against the
/// vanishingly rare 64-bit `FxHasher` collision: two strings would have
/// to hash to the same value AND share a length to false-positive.
///
/// `content` itself is NOT retained — the cache only needs to compare
/// keys, and holding every shaped string would balloon memory for
/// log-style scenes (a million unique tick labels would otherwise pin
/// a million `String`s).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShapeKey {
    /// Resolved font face id. Today this is derived from the
    /// `TextStyle::font_family` (or `None` for the default), the
    /// numeric weight, and the italic flag — all the components that
    /// `TextSystem::create_buffer` feeds to cosmic_text's `Attrs`. It
    /// is NOT a `cosmic_text::FontSystem` font id today because the
    /// resolved face is computed inside cosmic_text per-glyph and we
    /// don't pre-resolve at the kui layer. The hash is stable across
    /// frames as long as the style stays the same.
    font_id: u64,
    /// Pixel size in 1/4-px units (`font_size_px * 4` rounded to
    /// `i32`). Quantization gives us cache reuse across subpixel-
    /// equivalent renders while preserving subpixel positioning at
    /// the use site.
    size_quantized: i32,
    /// Per-display scale factor (1.0 / 2.0 / 3.0 etc.) quantized to
    /// 1/8. The current `TextMeasurer` does not yet thread a scale
    /// factor through — see ADR-019 — so this is fixed at 8 (== 1.0)
    /// for the initial commit. Wiring the real scale is a TODO.
    scale_quantized: i32,
    /// Locale + script hint hash. Hashed at construction; the
    /// underlying locale string is not retained.
    locale_script_hash: u64,
    /// Content hash via [`FxHasher`]. Fast, deterministic, non-
    /// cryptographic — exactly what we want for a shape cache.
    content_hash: u64,
    /// Content length in bytes. Cheap defense against the rare
    /// 64-bit `FxHasher` collision.
    content_len: u32,
    /// Optional max_width constraint, quantized to 1px bins by
    /// [`max_width_key_lane`] (F2: the same lane the render-side
    /// `compute_key` hashes) so close-but-not-equal container widths
    /// reuse the cache. cosmic_text re-wraps on max_width change, so
    /// wrap-affecting differences MUST land in distinct cache slots —
    /// guaranteed because the shaper wraps at the SAME quantized width
    /// (see [`shaping_max_width`]). For the bulk of UI text (no wrap)
    /// the caller passes `None` here.
    max_width_quantized: i32,
    /// Exact `max_width` bits when the style ellipsis-truncates
    /// ([`ellipsis_truncates`]), `0` otherwise. Truncation rewrites the
    /// display string from the EXACT width — a sub-pixel difference can
    /// keep or drop a grapheme — so ellipsis text never shares a
    /// quantized slot across widths.
    max_width_exact_bits: u32,
    /// `style.max_lines` (0 = unlimited). Affects measured height for
    /// multi-line clamps.
    max_lines: u32,
    /// Overflow policy. `Ellipsis` rewrites the content string at
    /// shape time, so an ellipsis-bound style with the same content
    /// must NOT collide with a non-ellipsis style.
    overflow: u8,
    /// Line-height multiplier as raw bits — exact equality matters
    /// for measured height.
    line_height_bits: u32,
    /// Letter spacing (tracking) as raw bits. Applied post-shape per
    /// cluster (audit F1), it widens every measured line by
    /// `letter_spacing x (clusters - 1)`, so tracked and untracked
    /// variants of one string must land in distinct slots. Raw bits:
    /// sub-pixel values (client-app tracks 9px labels at 0.27px) need
    /// exact separation.
    letter_spacing_bits: u32,
    /// Shaping mode (`Advanced` vs `Basic`). Different shaper outputs.
    shaping: u8,
}

impl ShapeKey {
    /// Construct a key from the inputs to
    /// [`crate::text::TextMeasurer::measure_with_metrics`].
    ///
    /// `style` and `max_width` come from the caller; this function
    /// computes the content + locale hashes internally.
    #[inline]
    #[must_use]
    pub fn new(content: &str, style: &TextStyle, max_width: Option<f32>) -> Self {
        let mut content_hasher = FxHasher::default();
        content.hash(&mut content_hasher);
        let content_hash = content_hasher.finish();

        // Locale + script: TextStyle does not yet carry a locale field
        // — cosmic_text resolves locale from the system. Until the
        // measurer threads a locale through, hash the font family as a
        // proxy for the resolved script bucket (different fonts often
        // ship different scripts). When real locale wiring lands, this
        // becomes a hash of `(locale, script)` instead.
        let mut locale_hasher = FxHasher::default();
        style
            .font_family
            .as_deref()
            .unwrap_or("")
            .hash(&mut locale_hasher);
        let locale_script_hash = locale_hasher.finish();

        // font_id approximation: combine family + weight + italic flag
        // so styled variants of the same family map to distinct cache
        // entries. This is intentionally NOT the resolved cosmic_text
        // font id — that would require pre-resolving in the kui layer.
        let mut font_id_hasher = FxHasher::default();
        style
            .font_family
            .as_deref()
            .unwrap_or("")
            .hash(&mut font_id_hasher);
        style.weight.to_numeric().hash(&mut font_id_hasher);
        (style.style as u8).hash(&mut font_id_hasher);
        let font_id = font_id_hasher.finish();

        // F2: one quantization policy shared with the render-side
        // compute_key AND the shaper's wrap input.
        let (max_width_quantized, max_width_exact_bits) = max_width_key_lane(style, max_width);

        Self {
            font_id,
            size_quantized: (style.font_size * 4.0).round() as i32,
            // No scale plumbing yet — fixed at 1.0 == 8/8. Tracked in
            // ADR-019 follow-up. Mismatched HiDPI rasters would only
            // matter if we cached glyph positions (we don't — we cache
            // metrics).
            scale_quantized: 8,
            locale_script_hash,
            content_hash,
            content_len: content.len() as u32,
            max_width_quantized,
            max_width_exact_bits,
            max_lines: style.max_lines,
            overflow: style.overflow as u8,
            line_height_bits: style.line_height.to_bits(),
            letter_spacing_bits: style.letter_spacing.to_bits(),
            shaping: style.shaping as u8,
        }
    }
}

/// Process-wide LRU cache of `TextMetrics` keyed by [`ShapeKey`].
///
/// Wrapped in a [`parking_lot::Mutex`] for safe concurrent access; the
/// `parking_lot` Mutex is cheap and the lock is released during the
/// `compute` closure so concurrent misses on different keys do not
/// serialize.
///
/// Hits and misses are reported through [`crate::metrics::metrics`] AND
/// through internal atomic counters so tests can read totals via
/// [`Self::hit_count`] / [`Self::miss_count`] independently of the
/// optional `metrics` feature.
pub struct ShapeCache {
    map: Mutex<LruCache<ShapeKey, Arc<TextMetrics>>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ShapeCache {
    /// Construct a new cache with the default 4096-entry LRU cap.
    #[must_use]
    pub fn new() -> Self {
        Self::with_capacity(SHAPE_CACHE_CAPACITY)
    }

    /// Construct a new cache with `capacity` entries.
    #[must_use]
    pub fn with_capacity(capacity: usize) -> Self {
        let cap = NonZeroUsize::new(capacity.max(1)).expect("capacity > 0");
        Self {
            map: Mutex::new(LruCache::new(cap)),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Return the cached `TextMetrics` for `key` if present, otherwise
    /// call `compute` and insert + return the result.
    ///
    /// The lock is released across the `compute` call so concurrent
    /// misses on different keys can proceed in parallel. A small race
    /// is possible (two threads compute the same key) — at worst we
    /// run shaping twice and insert twice (the second `put` replaces
    /// the first); the hit/miss counters stay consistent.
    #[inline]
    pub fn get_or_insert_with<F>(&self, key: ShapeKey, compute: F) -> Arc<TextMetrics>
    where
        F: FnOnce() -> TextMetrics,
    {
        // Fast path: cache hit. Lock briefly, clone the Arc, release.
        {
            let mut guard = self.map.lock();
            if let Some(existing) = guard.get(&key) {
                self.hits.fetch_add(1, Ordering::Relaxed);
                #[cfg(feature = "metrics")]
                crate::metrics::metrics().inc_shape_cache_hit();
                return existing.clone();
            }
        }

        // Miss: compute outside the lock so a concurrent miss on a
        // different key isn't serialized.
        let computed = Arc::new(compute());

        // Re-acquire and insert. If another thread inserted the same
        // key in the meantime, `put` evicts the older entry — slight
        // wasted work, but no correctness issue.
        {
            let mut guard = self.map.lock();
            guard.put(key, computed.clone());
        }
        self.misses.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "metrics")]
        crate::metrics::metrics().inc_shape_cache_miss();
        computed
    }

    /// Cumulative hit count since construction (or last `clear_stats`).
    #[inline]
    #[must_use]
    pub fn hit_count(&self) -> u64 {
        self.hits.load(Ordering::Relaxed)
    }

    /// Cumulative miss count since construction (or last `clear_stats`).
    #[inline]
    #[must_use]
    pub fn miss_count(&self) -> u64 {
        self.misses.load(Ordering::Relaxed)
    }

    /// Drop every cached entry. Intended for use when the underlying
    /// `FontSystem` reloads fonts (which can change the resolved face
    /// for the same `font_family` string and thus invalidate every
    /// `font_id` we hashed).
    pub fn clear(&self) {
        self.map.lock().clear();
    }

    /// Reset the in-memory hit/miss counters to zero. The cached
    /// entries themselves are NOT cleared; use [`Self::clear`] for
    /// that. Useful in tests that want to assert about a delta.
    pub fn clear_stats(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    /// Number of entries currently in the cache.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.map.lock().len()
    }

    /// Whether the cache is empty.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.map.lock().is_empty()
    }
}

impl Default for ShapeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for ShapeCache {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShapeCache")
            .field("capacity", &SHAPE_CACHE_CAPACITY)
            .field("len", &self.len())
            .field("hits", &self.hit_count())
            .field("misses", &self.miss_count())
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Size;

    fn metrics_for(width: f32) -> TextMetrics {
        TextMetrics::new(Size::new(width, 20.0), Some(15.0), Some(15.0))
    }

    #[test]
    fn key_stable_for_equal_inputs() {
        let style = TextStyle::default();
        let k1 = ShapeKey::new("hello", &style, None);
        let k2 = ShapeKey::new("hello", &style, None);
        assert_eq!(k1, k2);
    }

    #[test]
    fn key_differs_for_different_content() {
        let style = TextStyle::default();
        assert_ne!(
            ShapeKey::new("hello", &style, None),
            ShapeKey::new("world", &style, None),
        );
    }

    #[test]
    fn key_differs_for_different_font_size() {
        let mut style = TextStyle {
            font_size: 12.0,
            ..Default::default()
        };
        let k1 = ShapeKey::new("hello", &style, None);
        style.font_size = 14.0;
        let k2 = ShapeKey::new("hello", &style, None);
        assert_ne!(k1, k2);
    }

    #[test]
    fn quarter_pixel_quantization_groups_close_sizes() {
        // Sizes 12.0 and 12.10 quantize to (48, 48) — same slot.
        // Sizes 12.0 and 12.30 quantize to (48, 49) — different slots.
        let mut style = TextStyle {
            font_size: 12.0,
            ..Default::default()
        };
        let a = ShapeKey::new("hi", &style, None);
        style.font_size = 12.10;
        let b = ShapeKey::new("hi", &style, None);
        style.font_size = 12.30;
        let c = ShapeKey::new("hi", &style, None);
        assert_eq!(a, b, "12.0 and 12.10 should share a quantized slot");
        assert_ne!(a, c, "12.0 and 12.30 should NOT share a quantized slot");
    }

    #[test]
    fn hit_returns_same_arc() {
        let cache = ShapeCache::new();
        let style = TextStyle::default();
        let key = ShapeKey::new("hello", &style, None);
        let first = cache.get_or_insert_with(key.clone(), || metrics_for(50.0));
        let second = cache.get_or_insert_with(key, || metrics_for(999.0));
        assert!(Arc::ptr_eq(&first, &second), "second call must hit cache");
        assert_eq!(cache.hit_count(), 1);
        assert_eq!(cache.miss_count(), 1);
    }

    #[test]
    fn miss_then_hit() {
        let cache = ShapeCache::new();
        let style = TextStyle::default();
        let key_a = ShapeKey::new("a", &style, None);
        let key_b = ShapeKey::new("b", &style, None);
        cache.get_or_insert_with(key_a.clone(), || metrics_for(10.0));
        cache.get_or_insert_with(key_b.clone(), || metrics_for(20.0));
        cache.get_or_insert_with(key_a, || metrics_for(99.0));
        cache.get_or_insert_with(key_b, || metrics_for(99.0));
        assert_eq!(cache.hit_count(), 2);
        assert_eq!(cache.miss_count(), 2);
    }

    #[test]
    fn clear_drops_entries() {
        let cache = ShapeCache::new();
        let style = TextStyle::default();
        let key = ShapeKey::new("hello", &style, None);
        cache.get_or_insert_with(key.clone(), || metrics_for(50.0));
        assert_eq!(cache.len(), 1);
        cache.clear();
        assert_eq!(cache.len(), 0);
        // Stats are NOT cleared by `clear()` — only by `clear_stats()`.
        assert_eq!(cache.miss_count(), 1);
    }

    #[test]
    fn default_constructor_matches_new() {
        let a = ShapeCache::default();
        let b = ShapeCache::new();
        assert_eq!(a.len(), b.len());
        assert!(a.is_empty());
    }

    #[test]
    fn max_width_change_separates_slots() {
        let style = TextStyle::default();
        let k_none = ShapeKey::new("hi", &style, None);
        let k_100 = ShapeKey::new("hi", &style, Some(100.0));
        let k_200 = ShapeKey::new("hi", &style, Some(200.0));
        assert_ne!(k_none, k_100);
        assert_ne!(k_100, k_200);
    }

    #[test]
    fn ellipsis_widths_use_exact_bits_not_pixel_bins() {
        // Ellipsis truncation rewrites the display string from the EXACT
        // width — a 0.2px difference can keep or drop a grapheme — so
        // ellipsis-bound styles must never share a quantized slot across
        // widths (F2: exact bits on BOTH cache sides).
        let single = TextStyle::default().single_line();
        assert_ne!(
            ShapeKey::new("Retry Secure Storage", &single, Some(100.2)),
            ShapeKey::new("Retry Secure Storage", &single, Some(100.4)),
        );

        let multi = TextStyle::default()
            .max_lines(2)
            .overflow(crate::style::TextOverflow::Ellipsis);
        assert_ne!(
            ShapeKey::new("words words words words", &multi, Some(100.2)),
            ShapeKey::new("words words words words", &multi, Some(100.4)),
        );

        // Non-truncating text keeps the shared 1px bins.
        let wrap = TextStyle::default();
        assert_eq!(
            ShapeKey::new("hello", &wrap, Some(100.2)),
            ShapeKey::new("hello", &wrap, Some(100.4)),
        );
    }

    #[test]
    fn letter_spacing_change_separates_slots() {
        // Letter spacing is applied post-shape (audit F1) and changes the
        // measured width, so tracked and untracked variants of the same
        // string must not alias to one cache slot. Sub-pixel values
        // (client-app uses 0.27px) must separate too.
        let style_untracked = TextStyle::default();
        let style_tracked = TextStyle::default().letter_spacing(0.27);
        assert_ne!(
            ShapeKey::new("PORTFOLIO", &style_untracked, None),
            ShapeKey::new("PORTFOLIO", &style_tracked, None),
        );
    }

    #[test]
    fn locale_or_family_change_separates_slots() {
        let mut style = TextStyle::default();
        let k_default = ShapeKey::new("hi", &style, None);
        style.font_family = Some("JetBrainsMono Nerd Font".into());
        let k_jetbrains = ShapeKey::new("hi", &style, None);
        assert_ne!(k_default, k_jetbrains);
    }
}
