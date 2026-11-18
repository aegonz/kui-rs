//! CPU-side glyph rasterization cache.
//!
//! This cache stores rasterized glyph bitmaps on the CPU side, separate from the GPU atlas.
//! When a glyph is evicted from the GPU atlas (due to capacity constraints), it can be
//! quickly re-uploaded from this cache without the expensive swash rasterization step.
//!
//! This follows the Zed pattern of multi-tier caching:
//! 1. GPU Atlas (fastest, limited capacity)
//! 2. CPU Raster Cache (fast, larger capacity)
//! 3. Font rasterization (slow, on-demand)

use std::num::NonZeroUsize;
use std::sync::Arc;

use cosmic_text::{CacheKey, FontSystem, SwashCache, SwashContent, SwashImage};
use lru::LruCache;
use parking_lot::RwLock;

/// Default capacity for the raster cache (number of glyphs).
const DEFAULT_CAPACITY: usize = 50_000;

/// A rasterized glyph stored on the CPU side.
#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    /// Pixel data.
    /// - For monochrome glyphs: R8 grayscale (1 byte per pixel)
    /// - For color glyphs: RGBA (4 bytes per pixel)
    pub data: Vec<u8>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bearing X (offset from cursor position to left edge of glyph).
    pub bearing_x: i32,
    /// Bearing Y (offset from baseline to top edge of glyph).
    pub bearing_y: i32,
    /// Whether this is a color glyph (emoji).
    pub is_color: bool,
}

impl RasterizedGlyph {
    /// Check if the glyph has any pixels.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Get the size in bytes of the pixel data.
    pub fn data_size(&self) -> usize {
        self.data.len()
    }
}

/// Statistics about the raster cache.
#[derive(Debug, Clone, Default)]
pub struct RasterCacheStats {
    /// Number of cache hits.
    pub hits: u64,
    /// Number of cache misses.
    pub misses: u64,
    /// Number of rasterizations performed.
    pub rasterizations: u64,
}

impl RasterCacheStats {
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
        self.rasterizations = 0;
    }
}

/// Thread-safe CPU-side glyph rasterization cache.
///
/// This cache stores rasterized glyph bitmaps so that:
/// 1. Glyphs evicted from GPU atlas can be quickly re-uploaded
/// 2. Repeated rasterization of the same glyph is avoided
///
/// Uses `parking_lot::RwLock` for efficient read-heavy access patterns.
pub struct GlyphRasterCache {
    /// Swash cache for actual rasterization.
    swash_cache: RwLock<SwashCache>,
    /// LRU cache of rasterized glyphs.
    cache: RwLock<LruCache<CacheKey, Arc<RasterizedGlyph>>>,
    /// Statistics.
    stats: RwLock<RasterCacheStats>,
}

impl GlyphRasterCache {
    /// Create a new glyph raster cache with default capacity.
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_CAPACITY)
    }

    /// Create a new glyph raster cache with specified capacity.
    pub fn with_capacity(capacity: usize) -> Self {
        Self {
            swash_cache: RwLock::new(SwashCache::new()),
            cache: RwLock::new(LruCache::new(
                NonZeroUsize::new(capacity).expect("capacity must be > 0"),
            )),
            stats: RwLock::new(RasterCacheStats::default()),
        }
    }

    /// Get a rasterized glyph from the cache, or rasterize it on demand.
    ///
    /// CRITICAL: This checks the cache BEFORE rasterizing!
    ///
    /// Returns `None` if the glyph cannot be rasterized (e.g., whitespace).
    pub fn get_or_rasterize(
        &self,
        font_system: &mut FontSystem,
        cache_key: CacheKey,
    ) -> Option<Arc<RasterizedGlyph>> {
        // Check cache first (fast path)
        {
            let mut cache = self.cache.write();
            if let Some(glyph) = cache.get(&cache_key) {
                self.stats.write().hits += 1;
                return Some(glyph.clone());
            }
        }

        // Cache miss: rasterize
        self.stats.write().misses += 1;

        // Rasterize using swash
        let image = {
            let mut swash = self.swash_cache.write();
            swash.get_image_uncached(font_system, cache_key)?
        };

        self.stats.write().rasterizations += 1;

        // Convert to RasterizedGlyph
        let glyph = Arc::new(Self::convert_swash_image(&image));

        // Store in cache
        self.cache.write().put(cache_key, glyph.clone());

        Some(glyph)
    }

    /// Convert a SwashImage to a RasterizedGlyph.
    fn convert_swash_image(image: &SwashImage) -> RasterizedGlyph {
        let (data, is_color) = match image.content {
            SwashContent::Mask => {
                // Already grayscale alpha mask
                (image.data.clone(), false)
            }
            SwashContent::Color => {
                // Keep full RGBA for color emoji
                (image.data.clone(), true)
            }
            SwashContent::SubpixelMask => {
                // Convert subpixel mask to grayscale
                // Use luminance weights or just average
                let data = image
                    .data
                    .chunks(4)
                    .map(|pixel| {
                        // Use alpha channel or compute luminance
                        pixel.get(3).copied().unwrap_or(255)
                    })
                    .collect();
                (data, false)
            }
        };

        RasterizedGlyph {
            data,
            width: image.placement.width,
            height: image.placement.height,
            bearing_x: image.placement.left,
            bearing_y: image.placement.top,
            is_color,
        }
    }

    /// Get current cache statistics.
    pub fn stats(&self) -> RasterCacheStats {
        self.stats.read().clone()
    }

    /// Reset cache statistics.
    pub fn reset_stats(&self) {
        self.stats.write().reset();
    }

    /// Clear all cached glyphs.
    pub fn clear(&self) {
        self.cache.write().clear();
    }

    /// Get the number of cached glyphs.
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

    /// Estimate memory usage of the cache in bytes.
    pub fn memory_usage(&self) -> usize {
        let cache = self.cache.read();
        let mut total = 0;
        for (_, glyph) in cache.iter() {
            total += glyph.data_size();
            total += std::mem::size_of::<CacheKey>();
            total += std::mem::size_of::<Arc<RasterizedGlyph>>();
        }
        total
    }
}

impl Default for GlyphRasterCache {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn create_mock_glyph() -> RasterizedGlyph {
        RasterizedGlyph {
            data: vec![255; 100],
            width: 10,
            height: 10,
            bearing_x: 0,
            bearing_y: 10,
            is_color: false,
        }
    }

    fn mock_cache_key(font_size: f32) -> cosmic_text::CacheKey {
        cosmic_text::CacheKey {
            font_id: cosmic_text::fontdb::ID::dummy(),
            glyph_id: 65,
            font_size_bits: font_size.to_bits(),
            font_weight: cosmic_text::Weight(400),
            x_bin: cosmic_text::SubpixelBin::Zero,
            y_bin: cosmic_text::SubpixelBin::Zero,
            flags: cosmic_text::CacheKeyFlags::empty(),
        }
    }

    #[test]
    fn test_rasterized_glyph_empty() {
        let empty = RasterizedGlyph {
            data: vec![],
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            is_color: false,
        };
        assert!(empty.is_empty());

        let non_empty = create_mock_glyph();
        assert!(!non_empty.is_empty());
    }

    #[test]
    fn test_rasterized_glyph_data_size() {
        let glyph = create_mock_glyph();
        assert_eq!(glyph.data_size(), 100);
    }

    #[test]
    fn test_cache_creation() {
        let cache = GlyphRasterCache::new();
        assert_eq!(cache.capacity(), DEFAULT_CAPACITY);
        assert!(cache.is_empty());
    }

    #[test]
    fn test_cache_with_capacity() {
        let cache = GlyphRasterCache::with_capacity(1000);
        assert_eq!(cache.capacity(), 1000);
    }

    #[test]
    fn raster_cache_key_differs_by_display_density_scaled_font_size() {
        let one_x = mock_cache_key(14.0);
        let two_x = mock_cache_key(28.0);

        assert_ne!(one_x, two_x);
    }

    #[test]
    fn test_stats_hit_rate() {
        let mut stats = RasterCacheStats::default();
        assert_eq!(stats.hit_rate(), 0.0);

        stats.hits = 8;
        stats.misses = 2;
        assert!((stats.hit_rate() - 0.8).abs() < 0.001);
    }

    #[test]
    fn test_stats_reset() {
        let mut stats = RasterCacheStats {
            hits: 10,
            misses: 5,
            rasterizations: 5,
        };
        stats.reset();
        assert_eq!(stats.hits, 0);
        assert_eq!(stats.misses, 0);
        assert_eq!(stats.rasterizations, 0);
    }

    #[test]
    fn test_cache_clear() {
        let cache = GlyphRasterCache::new();
        // Cache starts empty
        assert!(cache.is_empty());

        // Clear on empty cache should work
        cache.clear();
        assert!(cache.is_empty());
    }

    // Note: Tests for convert_swash_image require the swash crate which is
    // an indirect dependency through cosmic-text. The conversion is tested
    // indirectly through integration tests that use actual font rasterization.
    //
    // The conversion logic handles three SwashContent types:
    // - Mask: grayscale alpha (1 byte per pixel) - used for most glyphs
    // - Color: RGBA (4 bytes per pixel) - used for color emoji
    // - SubpixelMask: RGBA converted to grayscale via alpha channel

    #[test]
    fn test_memory_usage_empty() {
        let cache = GlyphRasterCache::new();
        assert_eq!(cache.memory_usage(), 0);
    }
}
