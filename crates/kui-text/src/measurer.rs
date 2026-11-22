//! Text measurement service for layout.
//!
//! `TextMeasurer` measures through the shaped-text cache its `TextSystem`
//! owns (`text::shape_cached`), the cache and key scheme the renderer uses
//! too: a hit takes no text lock (only the cache's short map lock) and
//! shapes nothing, and a string layout shaped is a render hit at scale 1.

use std::sync::{Arc, Mutex};

use crate::style::TextStyle;
use kui_types::Size;

use super::counters::lock_text_system;
use super::{ShapedText, ShapedTextCache, TextSystem, shape_cached};

/// Text measurement results including baseline information.
///
/// Contains size and optional text baseline metrics for alignment.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextMetrics {
    /// The size of the measured text.
    pub size: Size,
    /// Y offset of the first text baseline from the top.
    /// `None` if there is no text content.
    pub first_baseline: Option<f32>,
    /// Y offset of the last text baseline from the top.
    /// `None` if there is no text content.
    pub last_baseline: Option<f32>,
}

impl TextMetrics {
    /// Create new text metrics.
    pub fn new(size: Size, first_baseline: Option<f32>, last_baseline: Option<f32>) -> Self {
        Self {
            size,
            first_baseline,
            last_baseline,
        }
    }

    /// Create metrics for empty text with the given line height.
    pub fn empty(line_height: f32) -> Self {
        Self {
            size: Size::new(0.0, line_height),
            first_baseline: None,
            last_baseline: None,
        }
    }
}

/// A thread-safe text measurement service.
///
/// Clones share one `TextSystem` and its shaped-text cache, so every call
/// site (`TextElement` layout, the damage tracker, `stable_text_slot`)
/// sees the others' shapes.
///
/// # Example
///
/// ```ignore
/// let measurer = TextMeasurer::new();
/// let size = measurer.measure("Hello, World!", &style, None);
/// ```
#[derive(Clone)]
pub struct TextMeasurer {
    inner: Arc<Mutex<TextSystem>>,
    /// The system's shaped-text cache, held so a hit never locks.
    shaped_text_cache: Arc<ShapedTextCache>,
}

impl TextMeasurer {
    /// Create a new text measurer with a fresh TextSystem.
    pub fn new() -> Self {
        Self::from_system(TextSystem::new())
    }

    /// Create a text measurer from an existing TextSystem.
    pub fn from_system(system: TextSystem) -> Self {
        let shaped_text_cache = system.shaped_text_cache();
        Self {
            inner: Arc::new(Mutex::new(system)),
            shaped_text_cache,
        }
    }

    /// Create a text measurer from an existing `Arc<Mutex<TextSystem>>`;
    /// it shares that system's shaped-text cache.
    pub fn from_shared(inner: Arc<Mutex<TextSystem>>) -> Self {
        let shaped_text_cache = lock_text_system(&inner).shaped_text_cache();
        Self {
            inner,
            shaped_text_cache,
        }
    }

    /// Get the shared inner reference for use by the renderer.
    pub fn shared(&self) -> Arc<Mutex<TextSystem>> {
        self.inner.clone()
    }

    /// The shaped-text cache behind this measurer. Tests read its hit and
    /// miss counts without the `metrics` feature.
    #[must_use]
    pub fn shaped_text_cache(&self) -> Arc<ShapedTextCache> {
        Arc::clone(&self.shaped_text_cache)
    }

    /// Measure text and return its size.
    ///
    /// # Arguments
    ///
    /// * `text` - The text to measure
    /// * `style` - The text style (font size, weight, etc.)
    /// * `max_width` - Optional maximum width for text wrapping
    ///
    /// # Returns
    ///
    /// The size of the text when rendered with the given style.
    pub fn measure(&self, text: &str, style: &TextStyle, max_width: Option<f32>) -> Size {
        self.measure_with_metrics(text, style, max_width).size
    }

    /// Return caret x offsets for each grapheme boundary in the shaped text.
    ///
    /// This uses the same shaping backend as rendering, so the offsets account
    /// for font fallback, kerning, ligatures, and other shaping behavior.
    pub fn caret_offsets(&self, text: &str, style: &TextStyle, max_width: Option<f32>) -> Vec<f32> {
        if text.is_empty() {
            return vec![0.0];
        }

        let mut system = lock_text_system(&self.inner);
        let buffer = system.create_buffer(text, style, max_width);
        buffer.caret_offsets(text)
    }

    /// Measure text and return full metrics including baseline information.
    ///
    /// A hit in the shaped-text cache takes no text lock (only the cache's
    /// short map lock) and shapes nothing; a miss shapes once and stores
    /// the result for layout, damage and render alike.
    pub fn measure_with_metrics(
        &self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> TextMetrics {
        if text.is_empty() {
            // Empty text still has line height but no baselines; it never
            // reaches the cache.
            return TextMetrics::empty(style.font_size * style.shape.line_height);
        }
        self.shape(text, style, max_width, 1.0).metrics()
    }

    /// The shaped text for `content` in `style` at `max_width`, shaped at
    /// `scale`, through this measurer's system and that system's own
    /// shaped-text cache. Reached from outside the crate through
    /// `internal::shape_cached`.
    #[inline]
    pub(crate) fn shape(
        &self,
        content: &str,
        style: &TextStyle,
        max_width: Option<f32>,
        scale: f32,
    ) -> Arc<ShapedText> {
        shape_cached(
            &self.inner,
            &self.shaped_text_cache,
            content,
            style,
            max_width,
            scale,
        )
    }

    /// Load a font from bytes.
    ///
    /// Returns the number of fonts loaded from the data.
    pub fn load_font(&self, data: &[u8]) -> usize {
        let mut system = lock_text_system(&self.inner);
        system.load_font(data)
    }

    /// Load a font from a file path.
    pub fn load_font_file(&self, path: &std::path::Path) -> std::io::Result<usize> {
        let mut system = lock_text_system(&self.inner);
        system.load_font_file(path)
    }

    /// The font-db version (the shaped-text cache's generation). Takes no
    /// lock.
    pub fn version(&self) -> u64 {
        self.shaped_text_cache.generation()
    }
}

impl Default for TextMeasurer {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_measurer_new() {
        let measurer = TextMeasurer::new();
        assert_eq!(measurer.version(), 0);
    }

    #[test]
    fn test_measurer_measure_empty() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let size = measurer.measure("", &style, None);

        assert_eq!(size.width, 0.0);
        assert!(size.height > 0.0); // Has line height
    }

    /// A5: the shaped-text cache's hit check must fail on a stale entry. The
    /// entry planted under "Hello"'s key holds the shape of a longer string,
    /// metrics no shaping of the key produces.
    #[cfg(feature = "incremental-oracle")]
    #[test]
    #[should_panic(expected = "stale shape-cache hit")]
    fn oracle_recompute_reports_a_stale_shape_cache_entry() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let cache = measurer.shaped_text_cache();
        let wrong = crate::ShapedText::from_buffer(
            &lock_text_system(&measurer.shared()).create_buffer("Hello, wider", &style, None),
        );
        cache.insert(
            crate::TextKey::new("Hello", &style, None),
            "Hello",
            &style,
            Arc::new(wrong),
            cache.generation(),
        );
        crate::oracle::set_recompute_on_hit(true);
        let _ = measurer.measure_with_metrics("Hello", &style, None);
    }

    /// The same check passes, and counts, on an entry shaping filled.
    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_recompute_accepts_a_shape_cache_entry_shaping_filled() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let first = measurer.measure_with_metrics("Hello", &style, None);
        crate::oracle::set_recompute_on_hit(true);
        let before = crate::oracle::checked_shape();
        let hit = measurer.measure_with_metrics("Hello", &style, None);
        let checked = crate::oracle::checked_shape() - before;
        crate::oracle::set_recompute_on_hit(false);
        assert_eq!(hit, first);
        assert_eq!(checked, 1);
    }

    /// With the bypass on, a measure neither reads nor fills the shared
    /// cache: no lookup is counted and no entry is stored.
    #[cfg(feature = "incremental-oracle")]
    #[test]
    fn oracle_bypass_neither_reads_nor_fills_the_shaped_text_cache() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let cache = measurer.shaped_text_cache();
        let cached = measurer.measure_with_metrics("Hello", &style, None);
        let (hits, misses) = (cache.hit_count(), cache.miss_count());
        crate::oracle::set_bypass_caches(true);
        let fresh = measurer.measure_with_metrics("Hello", &style, None);
        let other = measurer.measure_with_metrics("not cached", &style, None);
        crate::oracle::set_bypass_caches(false);
        assert_eq!(fresh, cached);
        assert!(other.size.width > 0.0);
        assert_eq!((cache.hit_count(), cache.miss_count()), (hits, misses));
        assert_eq!(cache.len(), 1);
    }

    #[test]
    fn test_measurer_measure_text() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let size = measurer.measure("Hello", &style, None);

        assert!(size.width > 0.0);
        assert!(size.height > 0.0);
    }

    #[test]
    fn test_measurer_caret_offsets_match_measured_width() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let size = measurer.measure("abc", &style, None);
        let offsets = measurer.caret_offsets("abc", &style, None);

        assert_eq!(offsets.len(), 4);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
        assert!((offsets[3] - size.width).abs() < 1.0);
    }

    #[test]
    fn test_measurer_caret_offsets_follow_grapheme_boundaries() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let offsets = measurer.caret_offsets("e\u{301}b", &style, None);

        assert_eq!(offsets.len(), 3);
        assert_eq!(offsets[0], 0.0);
        assert!(offsets.windows(2).all(|pair| pair[0] <= pair[1]));
    }

    #[test]
    fn test_measurer_caret_offsets_empty_text() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();

        assert_eq!(measurer.caret_offsets("", &style, None), vec![0.0]);
    }

    #[test]
    fn test_measurer_clone() {
        let measurer1 = TextMeasurer::new();
        let measurer2 = measurer1.clone();

        // Both should share the same underlying TextSystem
        let style = TextStyle::default();
        let size1 = measurer1.measure("Test", &style, None);
        let size2 = measurer2.measure("Test", &style, None);

        assert_eq!(size1, size2);
    }

    #[test]
    fn test_measurer_shared() {
        let measurer = TextMeasurer::new();
        let shared = measurer.shared();

        // Should be able to lock the shared reference
        let _guard = shared.lock().unwrap();
    }

    #[test]
    fn test_measurer_different_sizes() {
        let measurer = TextMeasurer::new();

        let small_style = TextStyle {
            font_size: 12.0,
            ..Default::default()
        };

        let large_style = TextStyle {
            font_size: 24.0,
            ..Default::default()
        };

        let small_size = measurer.measure("Test", &small_style, None);
        let large_size = measurer.measure("Test", &large_style, None);

        assert!(large_size.width > small_size.width);
        assert!(large_size.height > small_size.height);
    }

    #[test]
    fn test_measurer_wrapping() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();

        let no_wrap = measurer.measure("Hello World This Is Long", &style, None);
        let wrapped = measurer.measure("Hello World This Is Long", &style, Some(50.0));

        // Wrapped should be narrower but taller
        assert!(wrapped.width <= 60.0); // Allow some tolerance
        assert!(wrapped.height >= no_wrap.height);
    }

    #[test]
    fn test_text_metrics_new() {
        let metrics = TextMetrics::new(Size::new(100.0, 20.0), Some(15.0), Some(15.0));
        assert_eq!(metrics.size.width, 100.0);
        assert_eq!(metrics.size.height, 20.0);
        assert_eq!(metrics.first_baseline, Some(15.0));
        assert_eq!(metrics.last_baseline, Some(15.0));
    }

    #[test]
    fn test_text_metrics_empty() {
        let metrics = TextMetrics::empty(24.0);
        assert_eq!(metrics.size.width, 0.0);
        assert_eq!(metrics.size.height, 24.0);
        assert_eq!(metrics.first_baseline, None);
        assert_eq!(metrics.last_baseline, None);
    }

    #[test]
    fn test_measure_with_metrics_empty() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let metrics = measurer.measure_with_metrics("", &style, None);

        assert_eq!(metrics.size.width, 0.0);
        assert!(metrics.size.height > 0.0);
        assert_eq!(metrics.first_baseline, None);
        assert_eq!(metrics.last_baseline, None);
    }

    #[test]
    fn test_measure_with_metrics_text() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let metrics = measurer.measure_with_metrics("Hello", &style, None);

        assert!(metrics.size.width > 0.0);
        assert!(metrics.size.height > 0.0);
        assert!(metrics.first_baseline.is_some());
        assert!(metrics.last_baseline.is_some());

        // Single line: first and last baseline should be equal
        assert_eq!(metrics.first_baseline, metrics.last_baseline);
    }

    #[test]
    fn test_measure_with_metrics_multiline() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let metrics = measurer.measure_with_metrics("Hello\nWorld", &style, None);

        assert!(metrics.first_baseline.is_some());
        assert!(metrics.last_baseline.is_some());

        // Multiline: last baseline should be below first
        assert!(metrics.last_baseline.unwrap() > metrics.first_baseline.unwrap());
    }

    #[test]
    fn test_measure_with_metrics_matches_measure() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();

        let size = measurer.measure("Test text", &style, None);
        let metrics = measurer.measure_with_metrics("Test text", &style, None);

        // Size from measure should match size from measure_with_metrics
        assert_eq!(size, metrics.size);
    }
}

#[cfg(test)]
mod c8_probe {
    use std::sync::Barrier;

    use super::*;
    use crate::counters::lock_text_system;
    use crate::{ShapedText, TextCounters, shape_cached};

    /// Audit C8, by construction: layout and render look up one cache
    /// with one key scheme, so a string layout shaped is a render hit at
    /// scale 1, even though render passes the laid-out width rather than
    /// layout's constraint.
    #[test]
    fn a_measured_string_is_a_render_hit_at_scale_one() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let text = "AAPL 187.42";
        let laid_out = measurer.measure(text, &style, Some(200.0));
        let system = measurer.shared();
        let cache = measurer.shaped_text_cache();

        let before = TextCounters::this_thread();
        let served = shape_cached(&system, &cache, text, &style, Some(laid_out.width), 1.0);
        assert_eq!(
            TextCounters::this_thread().since(before),
            TextCounters::default()
        );

        let reference =
            ShapedText::from_buffer(&lock_text_system(&system).create_buffer(text, &style, None));
        assert_eq!(served.size, reference.size);
        assert_eq!(served.glyph_runs.len(), reference.glyph_runs.len());
    }

    /// Every handle over one `TextSystem` shares one cache instance.
    #[test]
    fn every_handle_shares_one_cache() {
        let measurer = TextMeasurer::new();
        let system = measurer.shared();
        let from_system = lock_text_system(&system).shaped_text_cache();
        let from_clone = measurer.clone().shaped_text_cache();
        assert!(Arc::ptr_eq(&from_system, &from_clone));
        let rebuilt = TextMeasurer::from_shared(Arc::clone(&system));
        assert!(Arc::ptr_eq(&from_system, &rebuilt.shaped_text_cache()));
    }

    /// The C8 fixture: 300 fresh strings per "frame" (the client-app tick).
    /// The producer measures them; a render thread then looks each one up
    /// at scale 1 with its laid-out width. The render thread shapes
    /// nothing and takes no text lock.
    #[test]
    fn c8_contention_baseline() {
        let measurer = TextMeasurer::new();
        let system = measurer.shared();
        let cache = measurer.shaped_text_cache();
        let style = TextStyle::default();
        let strings: Vec<String> = (0..300)
            .map(|i| format!("PX {:.3}", i as f64 * 0.37))
            .collect();
        let barrier = Arc::new(Barrier::new(2));

        let render_barrier = Arc::clone(&barrier);
        let render_style = style;
        let render_strings = strings.clone();
        let render_system = Arc::clone(&system);
        let render_cache = Arc::clone(&cache);
        let widths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let render_widths = Arc::clone(&widths);
        let render = std::thread::spawn(move || {
            render_barrier.wait();
            let widths = render_widths.lock().expect("widths").clone();
            let before = TextCounters::this_thread();
            for (text, width) in render_strings.iter().zip(widths) {
                let _ = shape_cached(
                    &render_system,
                    &render_cache,
                    text,
                    &render_style,
                    Some(width),
                    1.0,
                );
            }
            TextCounters::this_thread().since(before)
        });

        // Layout runs first for any given frame's strings.
        let laid_out_widths: Vec<f32> = strings
            .iter()
            .map(|text| measurer.measure(text, &style, Some(200.0)).width)
            .collect();
        *widths.lock().expect("widths") = laid_out_widths;
        barrier.wait();

        let render_work = render.join().expect("render thread");
        assert_eq!(
            render_work,
            TextCounters::default(),
            "every layout-shaped string must be a render hit with no text lock"
        );
    }
}
