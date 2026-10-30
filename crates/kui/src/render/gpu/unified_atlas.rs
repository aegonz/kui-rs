//! Unified texture atlas for the tessellation-based renderer.
//!
//! This atlas extends the glyph atlas concept to include a white pixel region
//! for rendering solid-colored geometry. It stores RGBA texels so monochrome
//! glyphs can use white-with-alpha coverage while color emoji keep their
//! original colors.

use std::num::NonZeroUsize;
use std::sync::Arc;

use wgpu::{
    BindGroup, BindGroupLayout, Device, Extent3d, Queue, Sampler, TexelCopyBufferLayout,
    TexelCopyTextureInfo, Texture, TextureDescriptor, TextureDimension, TextureFormat,
    TextureUsages, TextureView,
};

use cosmic_text::CacheKey;
use lru::LruCache;

/// A sprite representing a glyph in the atlas.
#[derive(Debug, Clone, Copy)]
pub struct GlyphSprite {
    /// U coordinate (left edge, 0.0-1.0).
    pub u0: f32,
    /// V coordinate (top edge, 0.0-1.0).
    pub v0: f32,
    /// U coordinate (right edge, 0.0-1.0).
    pub u1: f32,
    /// V coordinate (bottom edge, 0.0-1.0).
    pub v1: f32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bearing X (offset from cursor to left edge).
    pub bearing_x: i32,
    /// Bearing Y (offset from baseline to top edge).
    pub bearing_y: i32,
    /// Whether this sprite stores color glyph pixels.
    pub is_color: bool,
}

impl GlyphSprite {
    /// Check if this sprite has any size.
    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }
}

/// Raster data for a glyph that must be resident in the GPU atlas this frame.
pub struct AtlasGlyph<'a> {
    /// Glyph cache key.
    pub key: CacheKey,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Bearing X (offset from cursor to left edge).
    pub bearing_x: i32,
    /// Bearing Y (offset from baseline to top edge).
    pub bearing_y: i32,
    /// RGBA glyph data.
    pub data: &'a [u8],
    /// Whether this glyph stores color pixels.
    pub is_color: bool,
}

/// Raster data for a decoded static image that must be resident in the GPU atlas.
pub struct AtlasImage<'a> {
    /// Stable image variant key.
    pub key: u64,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// RGBA8 image data.
    pub data: &'a [u8],
}

/// Row-based allocation for the atlas.
struct AtlasRow {
    y: u32,
    height: u32,
    x_cursor: u32,
}

/// Unified texture atlas containing:
/// - White pixel region for solid colors (top-left corner)
/// - Font glyphs (allocated row by row)
///
/// The atlas uses `Rgba8UnormSrgb` format (audit E5) where:
/// - White pixels are `[255, 255, 255, 255]`
/// - Monochrome glyph pixels are white with alpha coverage
/// - Color glyph pixels keep their source (sRGB-encoded) RGBA data
/// - Decoded static images keep their source (sRGB-encoded) RGBA data
///
/// The renderer convention is linear-in-shader + hardware sRGB encode
/// on write (surface and scratch formats are `*Srgb`; vertex colors go
/// through `color_to_linear`). Image and color-emoji bytes are
/// sRGB-ENCODED, so the sRGB texture format is what makes sampling
/// return linear values; storing them in `Rgba8Unorm` (pre-E5) made
/// the sRGB render target re-encode the already-encoded values —
/// washed-out midtones for every image, color emoji, and SVG.
///
/// The format switch is safe for the other two occupant classes:
/// monochrome glyph COVERAGE lives in the alpha channel, which sRGB
/// formats never gamma-decode, and its RGB (plus the white region) is
/// all-255 — a fixed point of the sRGB transfer function.
pub struct UnifiedAtlas {
    device: Arc<Device>,
    queue: Arc<Queue>,
    texture: Texture,
    texture_view: TextureView,
    sampler: Sampler,
    bind_group_layout: BindGroupLayout,
    bind_group: BindGroup,
    width: u32,
    height: u32,
    /// UV coordinates for the center of the white pixel region.
    /// All solid-colored geometry uses this UV.
    white_uv: [f32; 2],
    rows: Vec<AtlasRow>,
    sprites: LruCache<CacheKey, GlyphSprite>,
    image_sprites: LruCache<u64, GlyphSprite>,
    /// Monotonic counter bumped whenever the atlas mutates in a way
    /// that changes the texel position (and therefore the UV
    /// coordinates) of already-cached sprites. Specifically:
    ///
    /// * [`Self::clear`] (also reached via `rebuild_with_glyphs` and
    ///   `defragment_with_glyphs`)
    /// * [`Self::try_grow`] successful resize (recomputes every UV)
    ///
    /// The renderer's per-`RepaintBoundary` geometry cache snapshots
    /// this value and treats any mismatch as a hard invalidation. New
    /// glyphs inserted into fresh texels do NOT bump the generation —
    /// they don't displace any previously-cached UV.
    generation: u64,
}

impl UnifiedAtlas {
    /// Initial atlas size.
    const INITIAL_SIZE: u32 = 1024;
    /// Maximum atlas size before rebuild.
    const MAX_SIZE: u32 = 4096;
    /// Padding between glyphs.
    const PADDING: u32 = 1;
    /// Size of the white pixel region (including padding for safety).
    const WHITE_REGION_SIZE: u32 = 4;
    /// Maximum number of glyph sprite records tracked for LRU eviction.
    const SPRITE_CACHE_CAPACITY: usize = 65_536;
    /// Maximum number of static image sprite records tracked for LRU eviction.
    const IMAGE_SPRITE_CACHE_CAPACITY: usize = 8_192;

    /// The atlas bind group's layout entries: a filterable 2D texture at
    /// binding 0 and a filtering sampler at binding 1, read by the fragment
    /// stage. The device's `SharedLayouts` builds the one layout every atlas
    /// on the device binds with.
    pub(crate) const LAYOUT_ENTRIES: [wgpu::BindGroupLayoutEntry; 2] = [
        wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        },
        wgpu::BindGroupLayoutEntry {
            binding: 1,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
            count: None,
        },
    ];

    /// Create a new unified atlas whose bind groups use `bind_group_layout`,
    /// built from [`Self::LAYOUT_ENTRIES`] (the device's shared one).
    pub fn new(device: Arc<Device>, queue: Arc<Queue>, bind_group_layout: BindGroupLayout) -> Self {
        let width = Self::INITIAL_SIZE;
        let height = Self::INITIAL_SIZE;

        let texture = Self::create_texture(&device, width, height);
        let texture_view = texture.create_view(&Default::default());

        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kui_unified_sampler"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });

        let bind_group =
            Self::create_bind_group(&device, &bind_group_layout, &texture_view, &sampler);

        // Initialize white pixel region at top-left
        let white_pixels =
            vec![255u8; (Self::WHITE_REGION_SIZE * Self::WHITE_REGION_SIZE * 4) as usize];
        queue.write_texture(
            TexelCopyTextureInfo {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &white_pixels,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(Self::WHITE_REGION_SIZE * 4),
                rows_per_image: Some(Self::WHITE_REGION_SIZE),
            },
            Extent3d {
                width: Self::WHITE_REGION_SIZE,
                height: Self::WHITE_REGION_SIZE,
                depth_or_array_layers: 1,
            },
        );

        // White UV is center of white region (with half-pixel offset for sampling)
        let white_uv = [
            (Self::WHITE_REGION_SIZE as f32 / 2.0) / width as f32,
            (Self::WHITE_REGION_SIZE as f32 / 2.0) / height as f32,
        ];

        // Initialize rows starting after the white region
        let initial_row = AtlasRow {
            y: Self::WHITE_REGION_SIZE + Self::PADDING,
            height: 0,
            x_cursor: 0,
        };

        Self {
            device,
            queue,
            texture,
            texture_view,
            sampler,
            bind_group_layout,
            bind_group,
            width,
            height,
            white_uv,
            rows: vec![initial_row],
            sprites: Self::new_sprite_cache(),
            image_sprites: Self::new_image_sprite_cache(),
            generation: 0,
        }
    }

    /// Atlas mutation counter; see the [`Self::generation`] field doc.
    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    fn new_sprite_cache() -> LruCache<CacheKey, GlyphSprite> {
        LruCache::new(
            NonZeroUsize::new(Self::SPRITE_CACHE_CAPACITY)
                .expect("sprite cache capacity must be non-zero"),
        )
    }

    fn new_image_sprite_cache() -> LruCache<u64, GlyphSprite> {
        LruCache::new(
            NonZeroUsize::new(Self::IMAGE_SPRITE_CACHE_CAPACITY)
                .expect("image sprite cache capacity must be non-zero"),
        )
    }

    /// Get UV coordinates for solid-colored geometry.
    /// This points to the center of the white pixel region.
    #[inline]
    pub fn white_uv(&self) -> [f32; 2] {
        self.white_uv
    }

    /// Get a cached glyph sprite by cache key.
    ///
    /// Returns `None` if the glyph is not in the atlas.
    /// This should be called BEFORE rasterizing to avoid unnecessary CPU work.
    #[inline]
    pub fn get(&mut self, key: &CacheKey) -> Option<GlyphSprite> {
        self.sprites.get(key).copied()
    }

    /// Get a cached static image sprite by image variant key.
    #[inline]
    pub fn get_image(&mut self, key: u64) -> Option<GlyphSprite> {
        self.image_sprites.get(&key).copied()
    }

    /// Get the bind group for the atlas texture.
    pub fn bind_group(&self) -> &BindGroup {
        &self.bind_group
    }

    /// Insert a rasterized glyph into the atlas, or return existing sprite if cached.
    ///
    /// Returns the sprite if successful, or None if the atlas is full.
    pub fn insert(&mut self, glyph: AtlasGlyph<'_>) -> Option<GlyphSprite> {
        // Check if already cached
        if let Some(sprite) = self.sprites.get(&glyph.key).copied() {
            return Some(sprite);
        }

        // Handle empty glyphs (whitespace)
        if glyph.width == 0 || glyph.height == 0 {
            let sprite = GlyphSprite {
                u0: 0.0,
                v0: 0.0,
                u1: 0.0,
                v1: 0.0,
                width: 0,
                height: 0,
                bearing_x: glyph.bearing_x,
                bearing_y: glyph.bearing_y,
                is_color: glyph.is_color,
            };
            self.sprites.put(glyph.key, sprite);
            return Some(sprite);
        }

        // Try to allocate space
        let (x, y) = self.allocate(glyph.width, glyph.height)?;

        // Upload pixel data to GPU
        self.upload_rgba(x, y, glyph.width, glyph.height, glyph.data);

        // Calculate UV coordinates
        let u0 = x as f32 / self.width as f32;
        let v0 = y as f32 / self.height as f32;
        let u1 = (x + glyph.width) as f32 / self.width as f32;
        let v1 = (y + glyph.height) as f32 / self.height as f32;

        let sprite = GlyphSprite {
            u0,
            v0,
            u1,
            v1,
            width: glyph.width,
            height: glyph.height,
            bearing_x: glyph.bearing_x,
            bearing_y: glyph.bearing_y,
            is_color: glyph.is_color,
        };

        self.sprites.put(glyph.key, sprite);
        Some(sprite)
    }

    /// Insert a decoded static image into the atlas, or return an existing
    /// sprite if this image variant is already resident.
    pub fn insert_image(&mut self, image: AtlasImage<'_>) -> Option<GlyphSprite> {
        if let Some(sprite) = self.image_sprites.get(&image.key).copied() {
            return Some(sprite);
        }
        if image.width == 0 || image.height == 0 {
            return None;
        }

        let (x, y) = self.allocate(image.width, image.height)?;
        self.upload_rgba(x, y, image.width, image.height, image.data);

        let sprite = GlyphSprite {
            u0: x as f32 / self.width as f32,
            v0: y as f32 / self.height as f32,
            u1: (x + image.width) as f32 / self.width as f32,
            v1: (y + image.height) as f32 / self.height as f32,
            width: image.width,
            height: image.height,
            bearing_x: 0,
            bearing_y: 0,
            is_color: true,
        };

        self.image_sprites.put(image.key, sprite);
        Some(sprite)
    }

    /// Rebuild the atlas from the glyphs required by the current frame.
    ///
    /// Returns `true` when every supplied glyph was reinserted. A `false` result
    /// means the live set itself exceeds the maximum atlas capacity or contains
    /// an oversized glyph; callers can still render the successfully inserted
    /// glyphs and skip only the ones that cannot fit.
    pub fn rebuild_with_glyphs<'a>(
        &mut self,
        glyphs: impl IntoIterator<Item = AtlasGlyph<'a>>,
    ) -> bool {
        self.clear();
        let mut all_inserted = true;

        for glyph in glyphs {
            if self.insert(glyph).is_none() {
                all_inserted = false;
            }
        }

        all_inserted
    }

    /// Defragment the atlas by repacking the live glyph set with height-sorted
    /// allocation order.
    ///
    /// Row-based packing produces internal waste when small glyphs are inserted
    /// after a row was already opened by a tall glyph (the row's height is
    /// fixed by the first occupant). Defrag clears the rows and re-inserts
    /// glyphs sorted by height-descending, which groups same-height glyphs
    /// into the same rows and minimises the wasted rectangle above each glyph.
    ///
    /// Use this in preference to [`Self::rebuild_with_glyphs`] when you want
    /// to *recover* space without dropping cache entries — both paths take the
    /// same live-set iterator, but defrag is cheaper than growing the atlas
    /// or evicting glyphs.
    ///
    /// Returns `true` when every supplied glyph was reinserted.
    pub fn defragment_with_glyphs<'a>(
        &mut self,
        glyphs: impl IntoIterator<Item = AtlasGlyph<'a>>,
    ) -> bool {
        let mut sorted: Vec<AtlasGlyph<'a>> = glyphs.into_iter().collect();
        // Tallest first so each opened row's height is set by the largest
        // occupant; subsequent fits land in remaining x-cursor space without
        // wasting vertical band.
        sorted.sort_by(|a, b| b.height.cmp(&a.height).then(b.width.cmp(&a.width)));
        self.rebuild_with_glyphs(sorted)
    }

    /// Heuristic for whether the atlas would benefit from defragmentation.
    ///
    /// Returns `true` when the atlas is at least 70% full but the rows it has
    /// allocated would, with perfect packing, hold more glyphs than they
    /// currently do. The check is conservative: it only fires when there is
    /// real internal waste to reclaim, so callers can use it as a free hint
    /// without paying for defrag on every frame.
    pub fn should_defragment(&self) -> bool {
        let row_band_pixels: u64 = self
            .rows
            .iter()
            .map(|r| u64::from(r.height) * u64::from(self.width))
            .sum();
        let glyph_pixels: u64 = self
            .sprites
            .iter()
            .map(|(_, sprite)| u64::from(sprite.width) * u64::from(sprite.height))
            .sum();

        Self::defrag_heuristic(self.utilization(), row_band_pixels, glyph_pixels)
    }

    /// Pure-function form of [`Self::should_defragment`] for testing.
    ///
    /// `utilization` is the atlas fill ratio (0.0–1.0).
    /// `row_band_pixels` is the total area covered by allocated row bands
    /// (each band's height times the atlas width).
    /// `glyph_pixels` is the total area of glyph rectangles inside those
    /// bands; the difference is internal waste a defrag could reclaim.
    fn defrag_heuristic(utilization: f32, row_band_pixels: u64, glyph_pixels: u64) -> bool {
        // 70% utilisation threshold — below this, growth or normal eviction is
        // the right answer.
        if utilization < 0.70 {
            return false;
        }
        if row_band_pixels == 0 {
            return false;
        }
        // 30% slack — a tiny gap is normal, but if more than 30% of the row
        // bands are unused vertical space defrag can plausibly help.
        glyph_pixels * 10 < row_band_pixels * 7
    }

    /// Try to allocate space for a glyph.
    fn allocate(&mut self, width: u32, height: u32) -> Option<(u32, u32)> {
        let padded_width = width + Self::PADDING;
        let padded_height = height + Self::PADDING;

        // The atlas never grows horizontally (`try_grow` doubles height
        // only), so a request wider than the atlas can never succeed.
        // Without this guard the new-row branch below — which checks only
        // height — hands out a bogus `(0, y)` allocation and the upload
        // writes past the texture edge: a wgpu validation error whose
        // default uncaptured-error handler aborts the process.
        if padded_width > self.width {
            return None;
        }

        // Try to fit in existing rows
        for row in &mut self.rows {
            if row.height >= padded_height && row.x_cursor + padded_width <= self.width {
                let x = row.x_cursor;
                row.x_cursor += padded_width;
                return Some((x, row.y));
            }
        }

        // Try to create a new row
        let new_row_y = self.rows.last().map(|r| r.y + r.height).unwrap_or(0);

        if new_row_y + padded_height <= self.height {
            let row = AtlasRow {
                y: new_row_y,
                height: padded_height,
                x_cursor: padded_width,
            };
            let x = 0;
            let y = row.y;
            self.rows.push(row);
            return Some((x, y));
        }

        // Try to grow the atlas
        if self.try_grow() {
            // Retry allocation after growing
            return self.allocate(width, height);
        }

        // Atlas is full
        None
    }

    /// Try to grow the atlas.
    fn try_grow(&mut self) -> bool {
        let new_height = (self.height * 2).min(Self::MAX_SIZE);
        if new_height == self.height {
            return false; // Already at max size
        }

        // Create new larger texture
        let new_texture = Self::create_texture(&self.device, self.width, new_height);
        let new_view = new_texture.create_view(&Default::default());

        // Copy old texture to new one
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("kui_atlas_grow_encoder"),
            });

        encoder.copy_texture_to_texture(
            TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            TexelCopyTextureInfo {
                texture: &new_texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            Extent3d {
                width: self.width,
                height: self.height,
                depth_or_array_layers: 1,
            },
        );

        self.queue.submit(std::iter::once(encoder.finish()));

        // Update atlas
        self.texture = new_texture;
        self.texture_view = new_view;
        let old_height = self.height;
        self.height = new_height;
        self.bind_group = Self::create_bind_group(
            &self.device,
            &self.bind_group_layout,
            &self.texture_view,
            &self.sampler,
        );

        // Recalculate UV coordinates for all sprites and white_uv
        let scale = old_height as f32 / new_height as f32;
        for (_, sprite) in self.sprites.iter_mut() {
            if !sprite.is_empty() {
                sprite.v0 *= scale;
                sprite.v1 *= scale;
            }
        }
        for (_, sprite) in self.image_sprites.iter_mut() {
            if !sprite.is_empty() {
                sprite.v0 *= scale;
                sprite.v1 *= scale;
            }
        }
        self.white_uv[1] *= scale;

        // Every UV in the live sprite/image set has been rescaled;
        // anyone caching pre-grow UVs (white_uv included) must drop
        // their snapshot.
        self.generation = self.generation.wrapping_add(1);

        true
    }

    /// Upload RGBA pixel data to the GPU texture.
    fn upload_rgba(&self, x: u32, y: u32, width: u32, height: u32, data: &[u8]) {
        self.queue.write_texture(
            TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x, y, z: 0 },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
    }

    /// Texture format for the atlas (audit E5). sRGB so sampling
    /// hardware-decodes the sRGB-encoded image / color-emoji bytes to
    /// linear; see the struct doc for why monochrome glyph coverage
    /// and the white region are unaffected. The `try_grow` path's
    /// `copy_texture_to_texture` copies raw texels between two
    /// textures of this same format, so growth never re-encodes.
    pub(crate) const TEXTURE_FORMAT: TextureFormat = TextureFormat::Rgba8UnormSrgb;

    /// Create the atlas texture.
    fn create_texture(device: &Device, width: u32, height: u32) -> Texture {
        device.create_texture(&TextureDescriptor {
            label: Some("kui_unified_atlas"),
            size: Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: TextureDimension::D2,
            format: Self::TEXTURE_FORMAT,
            usage: TextureUsages::TEXTURE_BINDING
                | TextureUsages::COPY_DST
                | TextureUsages::COPY_SRC,
            view_formats: &[],
        })
    }

    /// Create the bind group for texture sampling.
    fn create_bind_group(
        device: &Device,
        layout: &BindGroupLayout,
        texture_view: &TextureView,
        sampler: &Sampler,
    ) -> BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("kui_unified_bind_group"),
            layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(texture_view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(sampler),
                },
            ],
        })
    }

    /// Clear the atlas and all cached sprites.
    /// The white pixel region is preserved.
    pub fn clear(&mut self) {
        // Reset rows to start after white region
        self.rows.clear();
        self.rows.push(AtlasRow {
            y: Self::WHITE_REGION_SIZE + Self::PADDING,
            height: 0,
            x_cursor: 0,
        });
        self.sprites.clear();
        self.image_sprites.clear();
        // Every previously-cached UV is now stale — the texel
        // positions are about to be reassigned by the caller's
        // re-insert loop. Bump the generation so the renderer's
        // per-boundary geometry cache drops anything that referenced
        // these UVs.
        self.generation = self.generation.wrapping_add(1);
    }

    /// Get the current atlas utilization (0.0 - 1.0).
    pub fn utilization(&self) -> f32 {
        let used_height = self.rows.last().map(|r| r.y + r.height).unwrap_or(0);
        used_height as f32 / self.height as f32
    }

    /// Get the number of cached glyphs.
    pub fn glyph_count(&self) -> usize {
        self.sprites.len()
    }

    /// Get the atlas dimensions.
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const _: () = {
        // Ensure white region is large enough to avoid sampling artifacts.
        assert!(UnifiedAtlas::WHITE_REGION_SIZE >= 2);
    };

    #[test]
    fn test_white_region_size() {
        // Compile-time assertion above validates this invariant.
    }

    #[test]
    fn test_initial_size() {
        // Ensure initial size is a power of 2
        assert!(UnifiedAtlas::INITIAL_SIZE.is_power_of_two());
        assert!(UnifiedAtlas::MAX_SIZE.is_power_of_two());
    }

    /// Audit E5 pin: the atlas must be an sRGB format. Image and
    /// color-emoji bytes are sRGB-encoded; a non-sRGB atlas hands the
    /// encoded values to the shader uninterpreted and the sRGB render
    /// target re-encodes them — washed-out midtones (regression pixel
    /// test:
    /// `kui-test/tests/pixels.rs::image_mid_gray_round_trips_through_the_atlas`).
    /// Monochrome glyph coverage is immune: it lives in the alpha
    /// channel (never gamma-decoded) under all-255 RGB (an sRGB fixed
    /// point).
    #[test]
    fn atlas_texture_format_is_srgb() {
        assert!(
            UnifiedAtlas::TEXTURE_FORMAT.is_srgb(),
            "unified atlas must store sRGB-encoded texels in an sRGB format, \
             got {:?}",
            UnifiedAtlas::TEXTURE_FORMAT
        );
    }

    #[test]
    fn test_defrag_heuristic_skips_below_seventy_percent_full() {
        // Even severe internal waste shouldn't trigger defrag while there's
        // room to grow.
        assert!(!UnifiedAtlas::defrag_heuristic(0.50, 10_000_000, 1_000_000));
    }

    #[test]
    fn test_defrag_heuristic_fires_when_utilized_and_fragmented() {
        // 80% full, glyphs occupy only 40% of allocated row bands → defrag
        // should win.
        assert!(UnifiedAtlas::defrag_heuristic(0.80, 100_000, 40_000));
    }

    #[test]
    fn test_defrag_heuristic_skips_when_packing_is_already_dense() {
        // 80% full but glyphs already cover 90% of row bands — defrag has
        // nothing to reclaim, so don't run it.
        assert!(!UnifiedAtlas::defrag_heuristic(0.80, 100_000, 90_000));
    }

    #[test]
    fn test_defrag_heuristic_handles_empty_atlas() {
        // Edge case: no rows allocated yet.
        assert!(!UnifiedAtlas::defrag_heuristic(0.90, 0, 0));
    }

    /// Audit C-001 pin: allocation requests wider than the atlas must be
    /// rejected outright. The new-row branch used to check only height,
    /// handing out a bogus `(0, y)` allocation for over-wide images;
    /// `upload_rgba` then issued an out-of-bounds `write_texture`, which
    /// wgpu 30 rejects through the uncaptured-error channel (default
    /// handler panics — process abort under `panic = "abort"`). The atlas
    /// width never grows (`try_grow` doubles height only), so an
    /// over-wide request must also not trigger pointless height growth
    /// on its way to failing.
    #[test]
    fn allocate_rejects_requests_wider_than_the_atlas() {
        let Some(fixture) =
            crate::render::gpu::unified::test_gpu_fixture::TestGpuFixture::try_new()
        else {
            return; // no adapter available (CI) — skip
        };
        let layout = fixture
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kui_unified_atlas_test_layout"),
                entries: &UnifiedAtlas::LAYOUT_ENTRIES,
            });
        let mut atlas = UnifiedAtlas::new(fixture.device.clone(), fixture.queue.clone(), layout);
        let (width, height) = atlas.dimensions();

        assert!(
            atlas.allocate(width + 1, 16).is_none(),
            "an allocation wider than the atlas must fail cleanly"
        );
        assert_eq!(
            atlas.dimensions(),
            (width, height),
            "a doomed over-wide request must not grow the atlas"
        );
    }
}
