//! Text measurement service for layout.
//!
//! Provides thread-safe text measurement using interior mutability.
//!
//! Cache layer (ADR-019): every `TextMeasurer` carries an
//! `Arc<ShapeCache>` shared via the underlying [`TextSystem`].
//! `measure_with_metrics` consults the cache first and only locks
//! `TextSystem` when re-shape is actually needed. Cache hits skip the
//! `Mutex<TextSystem>` lock entirely — important for the damage-tracker
//! call path that runs on the render thread alongside layout.

use std::sync::{Arc, Mutex};

use crate::layout::Size;
use crate::style::TextStyle;
use crate::text::shape_cache::{ShapeCache, ShapeKey};

use super::TextSystem;
use super::counters::lock_text_system;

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
/// This wrapper allows text measurement during layout without requiring
/// mutable access to the underlying TextSystem. It uses interior mutability
/// via `Mutex` to provide safe concurrent access.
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
    /// Process-wide shape cache shared across every measurer that
    /// wraps the same `TextSystem`. Cloning a `TextMeasurer` shares
    /// the same `Arc<ShapeCache>` (cheap), so distinct call sites
    /// (`TextElement::layout`, damage tracker, `stable_text_slot`) all
    /// observe each other's inserts and hit-rate ramps to ~100% on
    /// steady-state frames. See ADR-019.
    shape_cache: Arc<ShapeCache>,
    /// Process-wide shaped-TEXT cache shared with the render side
    /// (audit C8; lives on the `TextSystem`, like `shape_cache`). The
    /// measure miss path publishes the buffer it just shaped here so
    /// the render thread's tessellation lookup hits instead of
    /// re-shaping the same fresh string under the `Mutex<TextSystem>`.
    shaped_text_cache: Arc<crate::text::TextBufferCache>,
}

impl TextMeasurer {
    /// Create a new text measurer with a fresh TextSystem.
    pub fn new() -> Self {
        let system = TextSystem::new();
        let shape_cache = system.shape_cache();
        let shaped_text_cache = system.shaped_text_cache();
        Self {
            inner: Arc::new(Mutex::new(system)),
            shape_cache,
            shaped_text_cache,
        }
    }

    /// Create a text measurer from an existing TextSystem.
    pub fn from_system(system: TextSystem) -> Self {
        let shape_cache = system.shape_cache();
        let shaped_text_cache = system.shaped_text_cache();
        Self {
            inner: Arc::new(Mutex::new(system)),
            shape_cache,
            shaped_text_cache,
        }
    }

    /// Create a text measurer from an existing `Arc<Mutex<TextSystem>>`.
    ///
    /// All measurers built from the same shared `TextSystem` observe
    /// the same [`ShapeCache`]: the cache lives on `TextSystem`, and
    /// the measurer just clones the `Arc` once at construction.
    pub fn from_shared(inner: Arc<Mutex<TextSystem>>) -> Self {
        let (shape_cache, shaped_text_cache) = {
            let system = lock_text_system(&inner);
            (system.shape_cache(), system.shaped_text_cache())
        };
        Self {
            inner,
            shape_cache,
            shaped_text_cache,
        }
    }

    /// Get the shared inner reference for use by the renderer.
    pub fn shared(&self) -> Arc<Mutex<TextSystem>> {
        self.inner.clone()
    }

    /// Shared handle to the [`ShapeCache`] backing this measurer.
    ///
    /// Tests use this to observe hit/miss counts without going through
    /// the optional `metrics` feature. Production code does not call
    /// this directly — the cache is consulted internally by
    /// [`Self::measure_with_metrics`].
    #[must_use]
    pub fn shape_cache(&self) -> Arc<ShapeCache> {
        self.shape_cache.clone()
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
    /// This is useful for text baseline alignment in stacks.
    ///
    /// The implementation consults the process-wide [`ShapeCache`]
    /// first; cache hits skip the `Mutex<TextSystem>` lock and the
    /// cosmic_text shape pass entirely. See ADR-019.
    ///
    /// # Arguments
    ///
    /// * `text` - The text to measure
    /// * `style` - The text style (font size, weight, etc.)
    /// * `max_width` - Optional maximum width for text wrapping
    ///
    /// # Returns
    ///
    /// Text metrics including size and baseline offsets.
    pub fn measure_with_metrics(
        &self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> TextMetrics {
        if text.is_empty() {
            // Empty text still has line height but no baselines. The
            // cache deliberately skips the empty-string fast path so
            // hit/miss counters track only the heavyweight shape path.
            return TextMetrics::empty(style.font_size * style.line_height);
        }

        let key = ShapeKey::new(text, style, max_width);
        let cached = self.shape_cache.get_or_insert_with(key, || {
            self.compute_metrics_uncached(text, style, max_width)
        });
        // CachedShape stores TextMetrics directly (24 bytes — cheap to
        // copy on every hit); we own a Copy of the wrapped value.
        *cached
    }

    /// Run the uncached cosmic_text shape pass. Extracted from the
    /// pre-cache body of [`Self::measure_with_metrics`] so the cache
    /// wrapper is the only entry point that locks `TextSystem`.
    ///
    /// This is the slow path: locks the `Mutex<TextSystem>`, creates a
    /// fresh `cosmic_text::Buffer`, runs the shaper + fallback iterator,
    /// and reads back size + baselines. It is invoked only on cache
    /// misses and is expected to dominate frame work the first time
    /// each unique string appears.
    fn compute_metrics_uncached(
        &self,
        text: &str,
        style: &TextStyle,
        max_width: Option<f32>,
    ) -> TextMetrics {
        let (buffer, font_db_version) = {
            let mut system = lock_text_system(&self.inner);
            let buffer = system.create_buffer(text, style, max_width);
            // Version read under the SAME lock that shaped, so the
            // published entry's key matches the font db it was shaped
            // against (F3). The guard drops here: everything below is
            // reads of the owned buffer — keeping the critical section
            // to genuine font-system access is the C8 contract.
            (buffer, system.version())
        };

        // Publish the shaped result for the render side (audit C8): the
        // buffer was fully shaped above, so tessellation of the same
        // (content, style, width) — any identity-scale text — becomes a
        // cache hit instead of a second cosmic-text shape under the
        // `Mutex<TextSystem>`. At non-1.0 effective scales the render
        // side keys on the scaled style and misses here, correctly: its
        // glyphs must be shaped at physical size.
        let key =
            crate::text::TextBufferCache::compute_key(text, style, max_width, font_db_version);
        self.shaped_text_cache
            .insert(key, Arc::new(crate::text::ShapedText::from_buffer(&buffer)));

        TextMetrics::new(
            buffer.size(),
            buffer.first_baseline(),
            buffer.last_baseline(),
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

    /// Get the current font system version.
    pub fn version(&self) -> u64 {
        let system = lock_text_system(&self.inner);
        system.version()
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
    use super::*;
    use std::time::{Duration, Instant};

    use crate::text::TextBufferCache;

    /// Audit C8: a string shaped during layout (measure-miss) must be a
    /// HIT during tessellation: the measurer's miss path publishes its
    /// shaped result into the process-wide shaped-text cache under the
    /// exact key the render side computes (F2 unified the width lane;
    /// the font-db version is read under the same lock that shaped).
    #[test]
    fn measure_miss_populates_the_shared_shaped_text_cache_for_render() {
        let measurer = TextMeasurer::new();
        let style = TextStyle::default();
        let text = "AAPL 187.42";
        let max_width = Some(200.0);
        let _ = measurer.measure(text, &style, max_width);

        let system = measurer.shared();
        let mut system = system.lock().unwrap();
        let shaped_text_cache = system.shaped_text_cache();
        // The render side keys on (content, scaled style, scaled width,
        // version); at effective scale 1.0 those are the measure inputs.
        let key = TextBufferCache::compute_key(text, &style, max_width, system.version());
        let cached = shaped_text_cache
            .get(key)
            .expect("measure-miss must publish its shaped result for the render side");

        // The published ShapedText must be EXACTLY what the render-side
        // miss path would have produced itself.
        let buffer = system.create_buffer(text, &style, max_width);
        let reference = crate::text::ShapedText::from_buffer(&buffer);
        assert_eq!(cached.size, reference.size, "shared shaped size");
        assert_eq!(
            cached.glyph_runs.len(),
            reference.glyph_runs.len(),
            "shared shaped run count"
        );
        for (run, reference_run) in cached.glyph_runs.iter().zip(&reference.glyph_runs) {
            assert_eq!(run.glyphs.len(), reference_run.glyphs.len());
            assert_eq!(run.line_y, reference_run.line_y);
        }
    }

    /// The render-side renderer pulls the SAME cache instance off the
    /// `TextSystem` it shares with the measurer — one process-wide
    /// shaped-text cache (audit C8).
    #[test]
    fn shaped_text_cache_is_shared_across_handles() {
        let measurer = TextMeasurer::new();
        let system = measurer.shared();
        let a = system.lock().unwrap().shaped_text_cache();
        let b = system.lock().unwrap().shaped_text_cache();
        assert!(
            std::sync::Arc::ptr_eq(&a, &b),
            "shaped_text_cache must hand out one shared instance"
        );
    }

    /// Audit C8 fixture + regression: 300 fresh strings per "frame"
    /// (the client-app tick shape). The producer measures them; the
    /// render side then tessellation-shapes the same strings at
    /// effective scale 1.0. The shared cache must serve every one —
    /// ZERO render-side cosmic shapes, zero render-side TextSystem
    /// locks — and the probe prints both sides' lock-wait for the
    /// before/after record.
    #[test]
    fn c8_contention_baseline() {
        let measurer = TextMeasurer::new();
        let system = measurer.shared();
        let style = TextStyle::default();
        let strings: Vec<String> = (0..300)
            .map(|i| format!("PX {:.3}", i as f64 * 0.37))
            .collect();

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

        // Render-side stand-in: the shape_or_get_cached_text path at
        // effective scale 1.0 — shared-cache lookup first, lock + shape
        // only on miss.
        let render_system = system.clone();
        let shaped_text_cache = system.lock().unwrap().shaped_text_cache();
        let version = system.lock().unwrap().version();
        let render_strings = strings.clone();
        let render_style = style.clone();
        let render_barrier = barrier.clone();
        let render = std::thread::spawn(move || {
            render_barrier.wait();
            let t0 = Instant::now();
            let mut lock_wait = Duration::ZERO;
            let mut shapes = 0u32;
            for s in &render_strings {
                let key = TextBufferCache::compute_key(s, &render_style, Some(200.0), version);
                if shaped_text_cache.get(key).is_some() {
                    continue;
                }
                let w = Instant::now();
                let mut sys = render_system.lock().unwrap();
                lock_wait += w.elapsed();
                let buffer = sys.create_buffer(s, &render_style, Some(200.0));
                drop(sys);
                let shaped_result =
                    std::sync::Arc::new(crate::text::ShapedText::from_buffer(&buffer));
                shaped_text_cache.insert(key, shaped_result);
                shapes += 1;
            }
            (t0.elapsed(), lock_wait, shapes)
        });

        // Producer side: measure-miss per string. Runs FIRST — layout
        // precedes tessellation for any given frame's strings — so the
        // barrier that releases the render thread sits after the
        // measuring loop.
        let t0 = Instant::now();
        for s in &strings {
            let _ = measurer.measure(s, &style, Some(200.0));
        }
        let producer_total = t0.elapsed();
        barrier.wait();

        let (render_total, render_lock_wait, render_shapes) = render.join().unwrap();
        println!(
            "C8: producer {producer_total:?}; render total {render_total:?}, lock-wait {render_lock_wait:?}, shapes {render_shapes}"
        );
        assert_eq!(
            render_shapes,
            0,
            "every layout-shaped string must be a tessellation HIT — the \
             render side re-shaped {render_shapes} of {} strings",
            strings.len(),
        );
    }
}
