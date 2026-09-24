//! Text buffer caching for avoiding repeated text shaping.
//!
//! This cache stores shaped text buffers keyed by content, style, max_width,
//! and the font-db version, allowing text that hasn't changed to skip the
//! expensive shaping step while never serving glyphs shaped against a
//! superseded font database (audit F3).

use std::hash::{Hash, Hasher};
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use cosmic_text::{CacheKey, LayoutGlyph};
use lru::LruCache;
use parking_lot::RwLock;
use rustc_hash::FxHasher;

use crate::layout::Size;
use crate::style::TextStyle;
use crate::text::TextBuffer;
use crate::text::shape_cache::max_width_key_lane;

/// Default cache capacity (number of unique text strings).
const DEFAULT_CAPACITY: usize = 10_000;

/// Pair each glyph of a layout run with its CLUSTER index, in the run's
/// EMISSION order.
///
/// Emission order is visual left-to-right for LTR-base lines but visual
/// RIGHT-TO-LEFT for RTL-base lines — cosmic-text walks RTL lines from
/// the right edge with x decreasing (audit F1/F4) — so cluster index 0
/// is the visually leftmost cluster only for LTR-base lines; on
/// RTL-base lines it is the visually RIGHTMOST. Consumers that need
/// visual positions must direction-flip via `LayoutRun::rtl` (see
/// [`ShapedText::from_buffer`]).
///
/// A cluster is a maximal run of consecutive glyphs sharing the same
/// source `start` byte: combining marks and multi-glyph decompositions
/// stay grouped with their base, so letter spacing (which is applied
/// per cluster, audit F1) never splits a grapheme apart. Glyphs of one
/// cluster are emitted contiguously in both directions. Both the
/// measure side ([`cluster_count`] via `measure_buffer`) and the render
/// side ([`ShapedText::from_buffer`]) derive tracking from this one
/// grouping so measured and painted geometry can never disagree.
pub(crate) fn cluster_indices(
    glyphs: &[LayoutGlyph],
) -> impl Iterator<Item = (usize, &LayoutGlyph)> {
    let mut previous_start: Option<usize> = None;
    let mut cluster = 0usize;
    glyphs.iter().map(move |glyph| {
        match previous_start {
            Some(start) if start != glyph.start => {
                cluster += 1;
                previous_start = Some(glyph.start);
            }
            None => previous_start = Some(glyph.start),
            Some(_) => {}
        }
        (cluster, glyph)
    })
}

/// Number of clusters in a layout run's glyphs (see [`cluster_indices`]).
pub(crate) fn cluster_count(glyphs: &[LayoutGlyph]) -> usize {
    cluster_indices(glyphs)
        .last()
        .map_or(0, |(index, _)| index + 1)
}

/// Shaped glyph metadata whose physical placement is resolved at render time.
#[derive(Debug, Clone)]
pub struct PositionedGlyph {
    /// Glyph metadata from text shaping.
    glyph: LayoutGlyph,
}

impl PositionedGlyph {
    /// Create from a cosmic-text LayoutGlyph shifted right by `x_offset`
    /// logical pixels — the per-cluster letter-spacing advance (audit F1;
    /// 0.0 for untracked text).
    ///
    /// The offset stays in f32 so sub-pixel tracking (e.g. 0.27px)
    /// accumulates exactly across clusters; rounding happens only when
    /// [`Self::physical`] resolves the final pixel position + subpixel
    /// bin, identical to untracked glyphs.
    pub(crate) fn from_layout_glyph_tracked(glyph: &LayoutGlyph, x_offset: f32) -> Self {
        let mut glyph = glyph.clone();
        glyph.x += x_offset;
        Self { glyph }
    }

    /// Convert this shaped glyph into a physical glyph for a final run origin.
    pub(crate) fn physical(&self, offset: (f32, f32)) -> PhysicalPositionedGlyph {
        let physical = self.glyph.physical(offset, 1.0);
        PhysicalPositionedGlyph {
            cache_key: physical.cache_key,
            x: physical.x,
            y: physical.y,
        }
    }
}

/// A shaped glyph resolved to a physical pixel position and raster cache key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PhysicalPositionedGlyph {
    /// Cache key for atlas/raster lookup.
    pub cache_key: CacheKey,
    /// Integer physical X position for glyph rendering.
    pub x: i32,
    /// Integer physical Y baseline position for glyph rendering.
    pub y: i32,
}

/// A run of glyphs with the same style on a single line.
#[derive(Debug, Clone)]
pub struct GlyphRun {
    /// Positioned glyphs in this run.
    pub glyphs: Vec<PositionedGlyph>,
    /// Line Y position (baseline offset from top).
    pub line_y: f32,
}

/// Shaped text ready for rendering.
///
/// Contains pre-computed glyph positions and metrics, avoiding
/// the need to re-shape text every frame.
#[derive(Debug, Clone)]
pub struct ShapedText {
    /// Glyph runs (one per line segment).
    pub glyph_runs: Vec<GlyphRun>,
    /// Total size of the shaped text.
    pub size: Size,
}

impl ShapedText {
    /// Build shaped text from a [`TextBuffer`], applying the buffer's
    /// letter spacing as post-shape per-CLUSTER x advances (audit F1).
    ///
    /// This is the single construction point for every render-side
    /// consumer (`tessellate_text` and the atlas glyph collector), so
    /// painted glyph positions always match the tracking that
    /// `measure_buffer` folded into the buffer's measured size: each
    /// cluster shifts right by `letter_spacing x visual_index`, where
    /// the VISUAL index counts clusters from the line's visual LEFT
    /// edge. [`cluster_indices`] yields clusters in emission order —
    /// visual left-to-right for LTR-base lines, visual right-to-left
    /// for RTL-base lines — so RTL-base lines (`LayoutRun::rtl`) flip
    /// the index. In both directions the visually-leftmost cluster
    /// stays anchored, every visually-adjacent gap widens by exactly
    /// `letter_spacing`, and the visually-rightmost cluster's shift
    /// (`letter_spacing x (cluster_count - 1)`) is exactly the width
    /// increment the measure side reports — measure == paint for LTR,
    /// RTL, and mixed-bidi lines alike. (Within one line, BOTH bidi
    /// segments shift per the line's base direction because emission
    /// order is line-wide visual order; there is no per-segment
    /// residual.)
    ///
    /// Glyphs are grouped into clusters by their source `start` byte —
    /// combining marks share their base's cluster and therefore its
    /// shift — and offsets accumulate in f32 (no per-glyph rounding) so
    /// sub-pixel tracking values stay exact until quad emission.
    pub(crate) fn from_buffer(buffer: &TextBuffer) -> Self {
        let letter_spacing = buffer.letter_spacing();
        let mut glyph_runs = Vec::new();

        for run in buffer.buffer().layout_runs() {
            let cluster_count = cluster_count(run.glyphs);
            let glyphs: Vec<PositionedGlyph> = cluster_indices(run.glyphs)
                .map(|(cluster, glyph)| {
                    // Visual cluster index, counted from the line's
                    // visual left edge (audit F1): RTL-base lines are
                    // emitted right-to-left, so their emission index
                    // counts from the visual RIGHT and must flip.
                    let visual_index = if run.rtl {
                        cluster_count - 1 - cluster
                    } else {
                        cluster
                    };
                    PositionedGlyph::from_layout_glyph_tracked(
                        glyph,
                        letter_spacing * visual_index as f32,
                    )
                })
                .collect();

            glyph_runs.push(GlyphRun {
                glyphs,
                line_y: run.line_y,
            });
        }

        Self {
            glyph_runs,
            size: buffer.size(),
        }
    }

    /// Get the width of the shaped text.
    pub fn width(&self) -> f32 {
        self.size.width
    }

    /// Get the height of the shaped text.
    pub fn height(&self) -> f32 {
        self.size.height
    }

    /// Check if this shaped text is empty (no glyphs).
    pub fn is_empty(&self) -> bool {
        self.glyph_runs.is_empty() || self.glyph_runs.iter().all(|run| run.glyphs.is_empty())
    }
}

/// Statistics about the text buffer cache.
#[derive(Debug, Clone, Default)]
pub struct CacheStats {
    /// Number of cache hits.
    pub hits: u64,
    /// Number of cache misses.
    pub misses: u64,
}

impl CacheStats {
    /// Calculate the hit rate (0.0 - 1.0).
    pub fn hit_rate(&self) -> f64 {
        let total = self.hits + self.misses;
        if total == 0 {
            0.0
        } else {
            self.hits as f64 / total as f64
        }
    }

    /// Reset statistics.
    pub fn reset(&mut self) {
        self.hits = 0;
        self.misses = 0;
    }
}

/// Thread-safe cache for shaped text buffers.
///
/// Locking truth: `lru::LruCache::get` takes `&mut self` (every hit
/// moves the entry to the MRU position), so hits and misses BOTH take
/// the `write()` lock — the `RwLock` is effectively an exclusive mutex
/// on the `get`/`insert` paths, and the read/write split buys nothing
/// there. Measured during the C8 cross-thread unification: contention
/// on this lock is below noise at current thread counts (one producer
/// thread + one render thread), so a sharded or lock-free redesign is
/// not warranted.
pub struct TextBufferCache {
    /// LRU cache. The lock is exclusive in practice (see type docs).
    cache: RwLock<LruCache<u64, Arc<ShapedText>>>,
    /// Cache-hit count. Atomic (not folded into the `cache` lock's
    /// critical section as a locked struct) so a hit costs exactly one
    /// lock acquisition — the LRU's — plus a relaxed increment.
    hits: AtomicU64,
    /// Cache-miss count. See `hits`.
    misses: AtomicU64,
}

impl TextBufferCache {
    /// Create a new text buffer cache with default capacity.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    /// Create a new text buffer cache with specified capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            cache: RwLock::new(LruCache::new(
                NonZeroUsize::new(capacity).expect("capacity must be > 0"),
            )),
            hits: AtomicU64::new(0),
            misses: AtomicU64::new(0),
        }
    }

    /// Compute a cache key from text properties.
    ///
    /// The key is a hash of:
    /// - Text content
    /// - Font size (as bits for exact comparison)
    /// - Letter spacing (as bits — tracking shifts every painted cluster,
    ///   so tracked/untracked variants of one string must not alias)
    /// - Font weight
    /// - Font family
    /// - Font style
    /// - Shaping mode (advanced vs basic produces different glyph runs)
    /// - Overflow and max-line policy
    /// - Max width, through the pipeline-wide quantization policy
    ///   ([`max_width_key_lane`]: 1px bins; exact bits for ellipsis
    ///   text; one sentinel for unbounded). F2: this is the SAME lane
    ///   the measure-side `ShapeKey` carries, and `TextBuffer::new`
    ///   wraps at the SAME quantized width, so layout and paint can
    ///   never disagree about line breaks within a slot.
    /// - The font-db version (`TextSystem::version`), F3: loading a
    ///   font can change which fallback face resolves for an
    ///   already-shaped string, so every entry shaped under an older
    ///   font db becomes unreachable the moment the version bumps —
    ///   the measure-side `ShapeCache` is cleared eagerly by
    ///   `TextSystem::load_font`, and this keying is the render-side
    ///   equivalent (the renderer snapshots the version once per
    ///   frame; stale entries age out of the LRU).
    #[inline]
    pub fn compute_key(
        content: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        font_db_version: u64,
    ) -> u64 {
        let mut hasher = FxHasher::default();
        content.hash(&mut hasher);
        font_db_version.hash(&mut hasher);
        style.font_size.to_bits().hash(&mut hasher);
        style.letter_spacing.to_bits().hash(&mut hasher);
        style.line_height.to_bits().hash(&mut hasher);
        style.weight.to_numeric().hash(&mut hasher);
        style.style.hash(&mut hasher);
        style.shaping.hash(&mut hasher);
        style.overflow.hash(&mut hasher);
        style.max_lines.hash(&mut hasher);
        if let Some(family) = &style.font_family {
            family.hash(&mut hasher);
        }
        let (quantized, exact_bits) = max_width_key_lane(style, max_width);
        quantized.hash(&mut hasher);
        exact_bits.hash(&mut hasher);
        hasher.finish()
    }

    /// Try to get a cached shaped text.
    ///
    /// Returns `Some(Arc<ShapedText>)` on cache hit, `None` on miss.
    pub fn get(&self, key: u64) -> Option<Arc<ShapedText>> {
        // A genuine write lock, not a read: `LruCache::get` is
        // `&mut self` (it reorders the recency list on every hit).
        let mut cache = self.cache.write();
        if let Some(value) = cache.get(&key) {
            self.hits.fetch_add(1, Ordering::Relaxed);
            Some(value.clone())
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
            None
        }
    }

    /// Insert a shaped text into the cache.
    pub fn insert(&self, key: u64, value: Arc<ShapedText>) {
        let mut cache = self.cache.write();
        cache.put(key, value);
    }

    /// Get current cache statistics (a relaxed snapshot — the two
    /// counters are loaded independently, so a concurrent lookup can
    /// land between the loads).
    pub fn stats(&self) -> CacheStats {
        CacheStats {
            hits: self.hits.load(Ordering::Relaxed),
            misses: self.misses.load(Ordering::Relaxed),
        }
    }

    /// Reset cache statistics.
    pub fn reset_stats(&self) {
        self.hits.store(0, Ordering::Relaxed);
        self.misses.store(0, Ordering::Relaxed);
    }

    /// Clear all cached entries.
    pub fn clear(&self) {
        self.cache.write().clear();
    }

    /// Get the number of cached entries.
    pub fn len(&self) -> usize {
        self.cache.read().len()
    }

    /// Check if the cache is empty.
    pub fn is_empty(&self) -> bool {
        self.cache.read().is_empty()
    }

    /// Get the cache capacity.
    pub fn capacity(&self) -> usize {
        self.cache.read().cap().get()
    }
}

impl Default for TextBufferCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::style::{FontWeight, TextShaping};
    use crate::text::{TextMeasurer, TextSystem};

    fn create_mock_shaped_text() -> ShapedText {
        ShapedText {
            glyph_runs: vec![GlyphRun {
                glyphs: vec![],
                line_y: 14.0,
            }],
            size: Size::new(100.0, 20.0),
        }
    }

    #[test]
    fn test_cache_creation() {
        let cache = TextBufferCache::new();
        assert_eq!(cache.capacity(), DEFAULT_CAPACITY);
        assert!(cache.is_empty());
    }

    #[test]
    fn test_cache_with_capacity() {
        let cache = TextBufferCache::with_capacity(100);
        assert_eq!(cache.capacity(), 100);
    }

    #[test]
    fn test_cache_hit() {
        let cache = TextBufferCache::new();
        let style = TextStyle::default();
        let key = TextBufferCache::compute_key("hello", &style, None, 0);

        let shaped = Arc::new(create_mock_shaped_text());
        cache.insert(key, shaped.clone());

        let result = cache.get(key);
        assert!(result.is_some());
        assert_eq!(result.unwrap().size.width, 100.0);

        let stats = cache.stats();
        assert_eq!(stats.hits, 1);
        assert_eq!(stats.misses, 0);
    }

    #[test]
    fn test_cache_miss() {
        let cache = TextBufferCache::new();
        let style = TextStyle::default();
        let key = TextBufferCache::compute_key("hello", &style, None, 0);

        let result = cache.get(key);
        assert!(result.is_none());

        let stats = cache.stats();
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 1);
    }

    #[test]
    fn test_cache_eviction() {
        let cache = TextBufferCache::with_capacity(2);
        let style = TextStyle::default();

        // Insert 3 items into capacity-2 cache
        let key1 = TextBufferCache::compute_key("one", &style, None, 0);
        let key2 = TextBufferCache::compute_key("two", &style, None, 0);
        let key3 = TextBufferCache::compute_key("three", &style, None, 0);

        cache.insert(key1, Arc::new(create_mock_shaped_text()));
        cache.insert(key2, Arc::new(create_mock_shaped_text()));
        cache.insert(key3, Arc::new(create_mock_shaped_text()));

        // key1 should be evicted (LRU)
        assert!(cache.get(key1).is_none());
        assert!(cache.get(key2).is_some());
        assert!(cache.get(key3).is_some());
    }

    #[test]
    fn test_key_differs_by_content() {
        let style = TextStyle::default();
        let key1 = TextBufferCache::compute_key("hello", &style, None, 0);
        let key2 = TextBufferCache::compute_key("world", &style, None, 0);
        assert_ne!(key1, key2);
    }

    #[test]
    fn test_key_differs_by_font_size() {
        let style1 = TextStyle {
            font_size: 14.0,
            ..Default::default()
        };
        let style2 = TextStyle {
            font_size: 16.0,
            ..Default::default()
        };
        let key1 = TextBufferCache::compute_key("hello", &style1, None, 0);
        let key2 = TextBufferCache::compute_key("hello", &style2, None, 0);
        assert_ne!(key1, key2);
    }

    #[test]
    fn cache_key_differs_by_display_density_scaled_style() {
        let logical_style = TextStyle {
            font_size: 14.0,
            letter_spacing: 0.5,
            ..Default::default()
        };
        let one_x = TextStyle {
            font_size: logical_style.font_size,
            letter_spacing: logical_style.letter_spacing,
            ..logical_style.clone()
        };
        let two_x = TextStyle {
            font_size: logical_style.font_size * 2.0,
            letter_spacing: logical_style.letter_spacing * 2.0,
            ..logical_style
        };

        let key_one_x = TextBufferCache::compute_key("hello", &one_x, Some(100.0), 0);
        let key_two_x = TextBufferCache::compute_key("hello", &two_x, Some(200.0), 0);

        assert_ne!(key_one_x, key_two_x);
    }

    #[test]
    fn compute_key_differs_by_letter_spacing() {
        // Letter spacing changes painted glyph positions (audit F1), so
        // tracked and untracked variants of one string must not alias in
        // the render-side cache. Sub-pixel values must separate too.
        let untracked = TextStyle::default();
        let tracked = TextStyle {
            letter_spacing: 0.27,
            ..Default::default()
        };
        let key_untracked = TextBufferCache::compute_key("PORTFOLIO", &untracked, None, 0);
        let key_tracked = TextBufferCache::compute_key("PORTFOLIO", &tracked, None, 0);
        assert_ne!(key_untracked, key_tracked);
    }

    /// Collect `(x, start)` for every glyph of every run in shaped text.
    fn glyph_x_and_cluster_starts(shaped: &ShapedText) -> Vec<(f32, usize)> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .map(|glyph| (glyph.glyph.x, glyph.glyph.start))
            .collect()
    }

    #[test]
    fn from_buffer_advances_each_cluster_by_letter_spacing() {
        let mut system = TextSystem::new();
        let spacing = 2.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle {
            letter_spacing: spacing,
            ..Default::default()
        };
        let text = "AVAX";

        let untracked =
            ShapedText::from_buffer(&system.create_buffer(text, &untracked_style, None));
        let tracked = ShapedText::from_buffer(&system.create_buffer(text, &tracked_style, None));

        let base = glyph_x_and_cluster_starts(&untracked);
        let spaced = glyph_x_and_cluster_starts(&tracked);
        assert_eq!(base.len(), spaced.len(), "same glyph count both ways");
        assert!(base.len() >= 2, "need at least two glyphs to observe gaps");

        // Re-derive the expected cluster index per glyph: a cluster is a
        // maximal run of consecutive glyphs sharing the same `start`.
        let mut cluster = 0usize;
        for (i, ((base_x, base_start), (spaced_x, spaced_start))) in
            base.iter().zip(spaced.iter()).enumerate()
        {
            assert_eq!(base_start, spaced_start, "glyph {i} cluster start");
            if i > 0 && base[i - 1].1 != *base_start {
                cluster += 1;
            }
            let expected = base_x + spacing * cluster as f32;
            assert!(
                (spaced_x - expected).abs() < 0.001,
                "glyph {i}: expected x {expected} (= {base_x} + {spacing} x cluster {cluster}), got {spaced_x}"
            );
        }
        assert!(cluster > 0, "test string must span multiple clusters");
    }

    #[test]
    fn from_buffer_does_not_split_combining_mark_clusters() {
        let mut system = TextSystem::new();
        let spacing = 3.0_f32;
        let tracked_style = TextStyle {
            letter_spacing: spacing,
            ..Default::default()
        };
        let untracked_style = TextStyle::default();
        // Two grapheme clusters; the combining mark shares the first.
        let text = "e\u{301}b";

        let untracked =
            ShapedText::from_buffer(&system.create_buffer(text, &untracked_style, None));
        let tracked = ShapedText::from_buffer(&system.create_buffer(text, &tracked_style, None));

        let base = glyph_x_and_cluster_starts(&untracked);
        let spaced = glyph_x_and_cluster_starts(&tracked);
        assert_eq!(base.len(), spaced.len());

        // Every glyph in the FIRST cluster keeps its untracked x (offset
        // 0 x spacing); the final cluster ("b") shifts by exactly one
        // spacing unit.
        let first_start = base[0].1;
        for (i, ((base_x, start), (spaced_x, _))) in base.iter().zip(spaced.iter()).enumerate() {
            let expected = if *start == first_start {
                *base_x
            } else {
                base_x + spacing
            };
            assert!(
                (spaced_x - expected).abs() < 0.001,
                "glyph {i}: expected {expected}, got {spaced_x}"
            );
        }
    }

    #[test]
    fn from_buffer_matches_buffer_size() {
        let mut system = TextSystem::new();
        let style = TextStyle {
            letter_spacing: 1.5,
            ..Default::default()
        };
        let buffer = system.create_buffer("Tracked Width", &style, None);
        let shaped = ShapedText::from_buffer(&buffer);
        assert_eq!(shaped.size, buffer.size());
    }

    /// Collect `(x, w)` for every glyph of every run in shaped text.
    fn glyph_extents(shaped: &ShapedText) -> Vec<(f32, f32)> {
        shaped
            .glyph_runs
            .iter()
            .flat_map(|run| run.glyphs.iter())
            .map(|glyph| (glyph.glyph.x, glyph.glyph.w))
            .collect()
    }

    /// Reduce per-glyph `(x, start)` pairs to one representative `x` per
    /// cluster (the first glyph of each maximal same-`start` group), in
    /// the glyphs' stored order.
    fn cluster_representative_xs(glyphs: &[(f32, usize)]) -> Vec<f32> {
        let mut representatives = Vec::new();
        let mut previous_start: Option<usize> = None;
        for &(x, start) in glyphs {
            if previous_start != Some(start) {
                representatives.push(x);
                previous_start = Some(start);
            }
        }
        representatives
    }

    /// F1 (RTL): cosmic-text emits RTL-base lines right-to-left — the
    /// first stored cluster is the visually RIGHTMOST and x DECREASES
    /// along the vec. Tracking must widen every visually-adjacent
    /// cluster gap by exactly `letter_spacing`, anchored at the line's
    /// visual LEFT edge (x = 0), exactly as LTR tracking anchors left
    /// and grows rightward. Indexing clusters by stored order shifted
    /// visually-LEFTWARD clusters further RIGHT — compressing and
    /// scrambling RTL text.
    #[test]
    fn from_buffer_tracks_rtl_clusters_in_their_visual_direction() {
        let mut system = TextSystem::new();
        let spacing = 2.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle {
            letter_spacing: spacing,
            ..Default::default()
        };
        // Hebrew "shalom" — pure RTL, four single-glyph letter clusters.
        let text = "\u{5e9}\u{5dc}\u{5d5}\u{5dd}";

        let untracked_buffer = system.create_buffer(text, &untracked_style, None);
        let tracked_buffer = system.create_buffer(text, &tracked_style, None);
        let untracked = ShapedText::from_buffer(&untracked_buffer);
        let tracked = ShapedText::from_buffer(&tracked_buffer);

        let base = cluster_representative_xs(&glyph_x_and_cluster_starts(&untracked));
        let spaced = cluster_representative_xs(&glyph_x_and_cluster_starts(&tracked));
        assert_eq!(base.len(), spaced.len(), "same cluster count both ways");
        let clusters = base.len();
        assert!(clusters >= 3, "need several clusters to observe gaps");

        // Visual order must be preserved: x strictly decreasing along
        // the stored (right-to-left) order, tracked and untracked alike.
        assert!(
            base.windows(2).all(|pair| pair[0] > pair[1]),
            "untracked RTL clusters must walk right-to-left: {base:?}"
        );
        assert!(
            spaced.windows(2).all(|pair| pair[0] > pair[1]),
            "tracked RTL clusters must stay right-to-left, got {spaced:?}"
        );

        // Each visually-adjacent pair's gap grows by exactly `spacing`.
        for k in 0..clusters - 1 {
            let base_gap = base[k] - base[k + 1];
            let tracked_gap = spaced[k] - spaced[k + 1];
            assert!(
                (tracked_gap - base_gap - spacing).abs() < 0.001,
                "gap {k}: expected to widen by {spacing}, went {base_gap} -> {tracked_gap}"
            );
        }

        // The visually-leftmost cluster anchors the line: unshifted.
        assert!(
            (spaced[clusters - 1] - base[clusters - 1]).abs() < 0.001,
            "leftmost cluster must stay anchored, moved {} -> {}",
            base[clusters - 1],
            spaced[clusters - 1]
        );

        // Measured width widens by spacing x (clusters - 1), exactly as
        // for LTR (direction-independent).
        let width_delta = tracked_buffer.width() - untracked_buffer.width();
        let expected = spacing * (clusters - 1) as f32;
        assert!(
            (width_delta - expected).abs() < 0.001,
            "expected +{expected}px measured widening, got {width_delta}"
        );

        // Painted glyphs stay inside [0, measured_width].
        for (i, &(x, w)) in glyph_extents(&tracked).iter().enumerate() {
            assert!(
                x >= -0.01 && x + w <= tracked_buffer.width() + 0.01,
                "tracked glyph {i} spans [{x}, {}], outside [0, {}]",
                x + w,
                tracked_buffer.width()
            );
        }
    }

    /// F1 (mixed bidi): an RTL-base line with an embedded LTR segment
    /// ("abc" island). The stored glyph order walks the WHOLE line
    /// visually right-to-left, so the line-level visual indexing must
    /// hold across both segments: every visually-adjacent cluster gap
    /// widens by exactly `letter_spacing` — inside the RTL segment,
    /// inside the LTR island, and across the boundary — and the painted
    /// extent matches the measured width.
    #[test]
    fn from_buffer_tracks_mixed_bidi_segments_outward() {
        let mut system = TextSystem::new();
        let spacing = 3.0_f32;
        let untracked_style = TextStyle::default();
        let tracked_style = TextStyle {
            letter_spacing: spacing,
            ..Default::default()
        };
        // First-strong character is Hebrew, so the paragraph base
        // direction is RTL; "abc" forms an embedded LTR island.
        let text = "\u{5d0}\u{5d1}\u{5d2} abc";

        let untracked_buffer = system.create_buffer(text, &untracked_style, None);
        let tracked_buffer = system.create_buffer(text, &tracked_style, None);

        // Sanity: one line carrying BOTH directions.
        let runs: Vec<_> = untracked_buffer.buffer().layout_runs().collect();
        assert_eq!(runs.len(), 1, "single unconstrained line expected");
        assert!(
            runs[0].glyphs.iter().any(|glyph| glyph.level.is_rtl())
                && runs[0].glyphs.iter().any(|glyph| !glyph.level.is_rtl()),
            "test line must contain both RTL and LTR glyphs"
        );

        let untracked = ShapedText::from_buffer(&untracked_buffer);
        let tracked = ShapedText::from_buffer(&tracked_buffer);

        let base = cluster_representative_xs(&glyph_x_and_cluster_starts(&untracked));
        let spaced = cluster_representative_xs(&glyph_x_and_cluster_starts(&tracked));
        assert_eq!(base.len(), spaced.len());
        let clusters = base.len();
        assert!(clusters >= 5, "expected several clusters across segments");

        // RTL-base line: stored order is visual right-to-left for BOTH
        // segments; every adjacent gap must widen by exactly `spacing`.
        for k in 0..clusters - 1 {
            let base_gap = base[k] - base[k + 1];
            let tracked_gap = spaced[k] - spaced[k + 1];
            assert!(
                base_gap > 0.0,
                "untracked clusters must walk right-to-left at {k}: {base:?}"
            );
            assert!(
                (tracked_gap - base_gap - spacing).abs() < 0.001,
                "gap {k}: expected to widen by {spacing}, went {base_gap} -> {tracked_gap}"
            );
        }

        // Total measured width matches the painted extent: glyphs span
        // [0, max_right] and the public width is its ceil.
        let extents = glyph_extents(&tracked);
        let min_x = extents.iter().map(|&(x, _)| x).fold(f32::MAX, f32::min);
        let max_right = extents.iter().map(|&(x, w)| x + w).fold(0.0_f32, f32::max);
        let measured = tracked_buffer.width();
        assert!(min_x >= -0.01, "painted text must not escape left: {min_x}");
        assert!(
            max_right <= measured + 0.01 && measured - max_right < 1.01,
            "measured {measured} must equal the painted extent {max_right} (mod ceil)"
        );
    }

    #[test]
    fn test_key_differs_by_shaping() {
        let style_advanced = TextStyle {
            shaping: TextShaping::Advanced,
            ..Default::default()
        };
        let style_basic = TextStyle {
            shaping: TextShaping::Basic,
            ..Default::default()
        };
        let key_advanced = TextBufferCache::compute_key("***", &style_advanced, None, 0);
        let key_basic = TextBufferCache::compute_key("***", &style_basic, None, 0);
        assert_ne!(key_advanced, key_basic);
    }

    #[test]
    fn test_key_differs_by_weight() {
        let style1 = TextStyle {
            weight: FontWeight::Normal,
            ..Default::default()
        };
        let style2 = TextStyle {
            weight: FontWeight::Bold,
            ..Default::default()
        };
        let key1 = TextBufferCache::compute_key("hello", &style1, None, 0);
        let key2 = TextBufferCache::compute_key("hello", &style2, None, 0);
        assert_ne!(key1, key2);
    }

    #[test]
    fn test_key_quantized_max_width() {
        // F2: the render-side key uses the SAME 1px width bins as the
        // measure-side ShapeKey. (Pre-F2 this binned to 8px: widths up
        // to 8px apart aliased to one shaped entry while measurement
        // re-wrapped every pixel, so painted text could overflow or
        // clip by up to 8px relative to its measured bounds.)
        let style = TextStyle::default();

        // Same pixel: shares a slot across sub-pixel jitter.
        let key1 = TextBufferCache::compute_key("hello", &style, Some(100.2), 0);
        let key2 = TextBufferCache::compute_key("hello", &style, Some(100.4), 0);
        assert_eq!(key1, key2);

        // Different pixels: distinct slots (these shared an 8px bin
        // before F2).
        let key3 = TextBufferCache::compute_key("hello", &style, Some(104.0), 0);
        assert_ne!(key1, key3);

        // Unbounded forms collapse to one sentinel slot.
        assert_eq!(
            TextBufferCache::compute_key("hello", &style, None, 0),
            TextBufferCache::compute_key("hello", &style, Some(f32::INFINITY), 0),
        );
        assert_ne!(TextBufferCache::compute_key("hello", &style, None, 0), key1);
    }

    #[test]
    fn font_db_version_separates_keys() {
        // F3: the font-db version is a key dimension — loading a font
        // can change which fallback face resolves for already-shaped
        // strings, so entries from an older font db must be unreachable.
        let style = TextStyle::default();
        assert_ne!(
            TextBufferCache::compute_key("hello", &style, None, 0),
            TextBufferCache::compute_key("hello", &style, None, 1),
        );
    }

    #[test]
    fn font_load_invalidates_render_cache_entries() {
        // F3 contract: shape a string through the cache, bump the
        // font-db version (as TextSystem::load_font does), and the next
        // lookup must MISS — the stale ShapedText (old fallback faces)
        // must never be served under the new font db.
        let cache = TextBufferCache::new();
        let style = TextStyle::default();

        let key_before_load = TextBufferCache::compute_key("hello", &style, None, 0);
        cache.insert(key_before_load, Arc::new(create_mock_shaped_text()));
        assert!(cache.get(key_before_load).is_some());

        let key_after_load = TextBufferCache::compute_key("hello", &style, None, 1);
        assert!(
            cache.get(key_after_load).is_none(),
            "lookup after a font load must miss and re-shape"
        );
    }

    #[test]
    fn ellipsis_widths_keep_exact_bits_on_the_render_side() {
        // Ellipsis truncation rewrites the display string from the EXACT
        // width, so ellipsis-bound styles must never share a quantized
        // slot across different widths (F2 keeps this on BOTH sides).
        let style = TextStyle::default().single_line();
        assert_ne!(
            TextBufferCache::compute_key("Retry Secure Storage", &style, Some(100.2), 0),
            TextBufferCache::compute_key("Retry Secure Storage", &style, Some(100.4), 0),
        );
    }

    /// Calibrate a wrap scenario whose single-line width sits strictly
    /// inside the open window `(lo, hi)`.
    ///
    /// Uses a tiny font size so each appended `i` advances the width by
    /// a fraction of a pixel, guaranteeing the threshold can land inside
    /// any sub-pixel window. Returns `(style, text)`.
    fn calibrated_wrap_text(system: &mut TextSystem, lo: f32, hi: f32) -> (TextStyle, String) {
        fn raw_single_line_width(system: &mut TextSystem, style: &TextStyle, text: &str) -> f32 {
            let buffer = system.create_buffer(text, style, None);
            let buffer = buffer.buffer();
            let run = buffer.layout_runs().next().expect("one layout run");
            run.glyphs.last().map_or(0.0, |glyph| glyph.x + glyph.w)
        }

        let mut style = TextStyle {
            font_size: 2.0,
            ..Default::default()
        };

        // Per-'i' advance; rescale the font so one step is well below
        // the window span (glyph advances are linear in font_size).
        let step = raw_single_line_width(system, &style, "ii")
            - raw_single_line_width(system, &style, "i");
        assert!(step > 0.0, "calibration glyph must advance");
        let max_step = (hi - lo) * 0.7;
        if step > max_step {
            style.font_size *= max_step / step;
        }

        let suffix = " end";
        let mut prefix = String::from("i");
        loop {
            let text = format!("{prefix}{suffix}");
            let total = raw_single_line_width(system, &style, &text);
            if total > lo {
                assert!(
                    total < hi,
                    "wrap threshold overshot the probe window: {total} not in ({lo}, {hi})"
                );
                return (style, text);
            }
            prefix.push('i');
            assert!(prefix.len() < 10_000, "calibration runaway");
        }
    }

    /// Visual line count ground truth for `text` wrapped at `max_width`,
    /// shaped fresh (no cache involved).
    fn ground_truth_line_count(
        system: &mut TextSystem,
        style: &TextStyle,
        text: &str,
        max_width: f32,
    ) -> usize {
        system
            .create_buffer(text, style, Some(max_width))
            .buffer()
            .layout_runs()
            .count()
    }

    /// F2 regression: rendered wrap must match each width's own
    /// measurement.
    ///
    /// Pre-F2 the render cache binned `max_width` to 8px AND shaped each
    /// bin with the FIRST caller's exact width; a later width in the
    /// same bin reused glyph runs wrapped for a different width, so the
    /// painted line breaks disagreed with that width's measured lines.
    /// The fix gives both caches 1px bins and shapes slot occupants at
    /// the QUANTIZED width, so key equality implies identical wrap
    /// input.
    #[test]
    fn render_cache_line_breaks_match_each_widths_own_measurement() {
        let mut system = TextSystem::new();
        // Wrap threshold strictly inside (101.65, 102.35): both probe
        // widths below sit in the pre-F2 8px bin 13 AND the post-F2 1px
        // bin 102, so the second lookup aliases the first under either
        // quantization — the assertion below is satisfiable only if the
        // slot occupant saw a wrap input consistent with BOTH widths'
        // own measurements.
        let (style, text) = calibrated_wrap_text(&mut system, 101.65, 102.35);

        // Anchors: unambiguously 2 lines at 101, 1 line at 103.
        assert_eq!(
            ground_truth_line_count(&mut system, &style, &text, 101.0),
            2
        );
        assert_eq!(
            ground_truth_line_count(&mut system, &style, &text, 103.0),
            1
        );

        let cache = TextBufferCache::new();
        let render_path_line_count = |system: &mut TextSystem, width: f32| -> usize {
            // Mirrors UnifiedRenderer::shape_or_get_cached_text /
            // collect_text_primitive_glyphs: compute_key -> get -> on
            // miss create_buffer + ShapedText::from_buffer + insert.
            let key = TextBufferCache::compute_key(&text, &style, Some(width), 0);
            let shaped = cache.get(key).unwrap_or_else(|| {
                let buffer = system.create_buffer(&text, &style, Some(width));
                let shaped = Arc::new(ShapedText::from_buffer(&buffer));
                cache.insert(key, shaped.clone());
                shaped
            });
            shaped.glyph_runs.len()
        };

        for width in [101.6_f32, 102.4] {
            let measured = ground_truth_line_count(&mut system, &style, &text, width);
            let painted = render_path_line_count(&mut system, width);
            assert_eq!(
                painted, measured,
                "painted line breaks at width {width} must match that width's own measurement"
            );
        }
    }

    /// F2: every occupant of a measure-cache slot must have been shaped
    /// at the slot's quantized width, never the first caller's raw
    /// width — otherwise two widths in one 1px bin measure differently
    /// depending on which arrived first.
    #[test]
    fn measure_cache_occupants_all_see_the_quantized_wrap_input() {
        let mut calibration_system = TextSystem::new();
        let (style, text) = calibrated_wrap_text(&mut calibration_system, 101.65, 102.35);

        let measurer_a = TextMeasurer::new();
        let a_lo = measurer_a.measure(&text, &style, Some(101.6));
        let a_hi = measurer_a.measure(&text, &style, Some(102.4));

        let measurer_b = TextMeasurer::new();
        let b_hi = measurer_b.measure(&text, &style, Some(102.4));
        let b_lo = measurer_b.measure(&text, &style, Some(101.6));

        assert_eq!(a_lo, b_lo, "width 101.6 must measure order-independently");
        assert_eq!(a_hi, b_hi, "width 102.4 must measure order-independently");
    }

    #[test]
    fn test_stats_hit_rate() {
        let mut stats = CacheStats::default();
        assert_eq!(stats.hit_rate(), 0.0);

        stats.hits = 3;
        stats.misses = 1;
        assert!((stats.hit_rate() - 0.75).abs() < 0.001);
    }

    #[test]
    fn test_stats_reset() {
        let cache = TextBufferCache::new();
        let style = TextStyle::default();

        // Generate some stats
        let _ = cache.get(TextBufferCache::compute_key("miss1", &style, None, 0));
        let _ = cache.get(TextBufferCache::compute_key("miss2", &style, None, 0));

        let stats = cache.stats();
        assert_eq!(stats.misses, 2);

        cache.reset_stats();
        let stats = cache.stats();
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 0);
    }

    #[test]
    fn test_cache_clear() {
        let cache = TextBufferCache::new();
        let style = TextStyle::default();
        let key = TextBufferCache::compute_key("hello", &style, None, 0);

        cache.insert(key, Arc::new(create_mock_shaped_text()));
        assert_eq!(cache.len(), 1);

        cache.clear();
        assert!(cache.is_empty());
        assert!(cache.get(key).is_none());
    }

    #[test]
    fn test_shaped_text_is_empty() {
        let empty = ShapedText {
            glyph_runs: vec![],
            size: Size::new(0.0, 0.0),
        };
        assert!(empty.is_empty());

        let empty_runs = ShapedText {
            glyph_runs: vec![GlyphRun {
                glyphs: vec![],
                line_y: 14.0,
            }],
            size: Size::new(0.0, 20.0),
        };
        assert!(empty_runs.is_empty());

        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("A", &style, None);
        let run = buffer
            .buffer()
            .layout_runs()
            .next()
            .expect("text should produce a layout run");
        let glyph = run.glyphs.first().expect("text should produce a glyph");

        let non_empty = ShapedText {
            glyph_runs: vec![GlyphRun {
                glyphs: vec![PositionedGlyph::from_layout_glyph_tracked(glyph, 0.0)],
                line_y: 14.0,
            }],
            size: Size::new(10.0, 20.0),
        };
        assert!(!non_empty.is_empty());
    }

    #[test]
    fn shaped_text_cache_key_is_position_independent() {
        let style = TextStyle::default();

        let origin_key = TextBufferCache::compute_key("hello", &style, Some(100.0), 0);
        let shifted_key = TextBufferCache::compute_key("hello", &style, Some(100.0), 0);

        assert_eq!(origin_key, shifted_key);
    }

    #[test]
    fn positioned_glyph_cache_key_uses_final_physical_base_position() {
        let mut system = TextSystem::new();
        let style = TextStyle::default();
        let buffer = system.create_buffer("A", &style, None);
        let run = buffer
            .buffer()
            .layout_runs()
            .next()
            .expect("text should produce a layout run");
        let glyph = PositionedGlyph::from_layout_glyph_tracked(
            run.glyphs.first().expect("text should produce a glyph"),
            0.0,
        );

        let origin = glyph.physical((0.0, run.line_y));
        let shifted = glyph.physical((0.5, run.line_y));

        assert_ne!(origin.cache_key, shifted.cache_key);
    }
}
