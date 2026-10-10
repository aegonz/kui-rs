//! Pool of size-quantised offscreen textures used by blur (and any future
//! post-process effects) for ping-pong rendering.
//!
//! Acquisitions are pulled from a per-key free list (LRU). Release returns
//! the texture to its key bucket. The pool quantises sizes to 64-pixel
//! multiples on each axis so a series of similar-but-not-identical blurred
//! subtrees re-use the same texture.

use std::sync::{Arc, OnceLock};

use wgpu::{Device, Texture, TextureFormat, TextureView};

/// Quantisation factor (in pixels) for scratch texture sizes.
const QUANTISE: u32 = 64;

/// Cap to prevent runaway allocations for absurd radii. Texture
/// dimensions exceeding this are clamped (the resulting blur will sample
/// clamped UVs, which is acceptable for the rare oversized case).
const MAX_DIMENSION: u32 = 4096;

/// Per-frame budget, in megabytes, before the pool starts shrinking
/// aggressively.
const SOFT_BUDGET_MB: u64 = 64;

/// Key into the scratch texture pool. Two requests with the same key
/// share the same physical texture.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(super) struct ScratchTextureKey {
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) format: TextureFormat,
}

impl ScratchTextureKey {
    /// Quantise pixel dimensions into a key.
    pub(super) fn quantise(width: u32, height: u32, format: TextureFormat) -> Self {
        let qw = quantise(width);
        let qh = quantise(height);
        Self {
            width: qw,
            height: qh,
            format,
        }
    }
}

fn quantise(value: u32) -> u32 {
    let value = value.clamp(1, MAX_DIMENSION);
    let rem = value % QUANTISE;
    if rem == 0 {
        value
    } else {
        (value + (QUANTISE - rem)).min(MAX_DIMENSION)
    }
}

/// One entry in the pool: a texture, its bound view, and the key that
/// produced it.
#[derive(Clone)]
pub(super) struct ScratchTexture {
    /// Held to keep the GPU resource alive for the lifetime of the
    /// view. Backdrop blur uses `texture` directly as a copy
    /// destination; other consumers bind through `view`.
    pub(super) texture: Arc<Texture>,
    pub(super) view: Arc<TextureView>,
    pub(super) key: ScratchTextureKey,
    /// Memoized `(blur_texture_bind_group_layout, view, blur_sampler)`
    /// bind group, created at most once per texture lifetime (audit
    /// E9). Every blur-family pass (H/V Gaussian, group-blur
    /// composite, shader-effect input, backdrop composite) binds the
    /// scratch view through the renderer's single blur texture layout
    /// and sampler — creating a fresh `BindGroup` per pass per frame
    /// was pure churn. Travels with the texture through pool
    /// release/acquire cycles, so steady-state frames create zero blur
    /// texture bind groups.
    blur_texture_bg: OnceLock<Arc<wgpu::BindGroup>>,
}

impl ScratchTexture {
    fn create(device: &Device, key: ScratchTextureKey) -> Self {
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("kui_scratch_texture"),
            size: wgpu::Extent3d {
                width: key.width,
                height: key.height,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: key.format,
            // COPY_DST lets backdrop blur copy the framebuffer here.
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        Self {
            texture: Arc::new(texture),
            view: Arc::new(view),
            key,
            blur_texture_bg: OnceLock::new(),
        }
    }

    /// The `(texture view, sampler)` bind group for the blur-family
    /// shaders, created on first use and reused for the lifetime of
    /// this texture (audit E9).
    ///
    /// Contract: every caller passes the renderer's
    /// `blur_texture_bind_group_layout` + `blur_sampler` — the memo is
    /// keyed by texture identity only, so a second layout/sampler
    /// combination would silently receive the first one's bind group.
    /// The pool and those resources share the renderer's lifetime, so
    /// the cached group can never outlive its layout.
    pub(super) fn blur_texture_bind_group(
        &self,
        device: &Device,
        layout: &wgpu::BindGroupLayout,
        sampler: &wgpu::Sampler,
    ) -> Arc<wgpu::BindGroup> {
        Arc::clone(self.blur_texture_bg.get_or_init(|| {
            Arc::new(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("kui_scratch_blur_texture_bg"),
                layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&self.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::Sampler(sampler),
                    },
                ],
            }))
        }))
    }

    /// Bytes consumed by this texture (RGBA8 = 4 bytes/px).
    fn byte_size(&self) -> u64 {
        let bpp: u64 = match self.key.format {
            TextureFormat::Rgba8Unorm
            | TextureFormat::Rgba8UnormSrgb
            | TextureFormat::Bgra8Unorm
            | TextureFormat::Bgra8UnormSrgb => 4,
            // Fallback assumption for any other format we might use later.
            _ => 4,
        };
        u64::from(self.key.width) * u64::from(self.key.height) * bpp
    }
}

/// LRU pool of scratch textures keyed on quantised size + format.
pub(super) struct ScratchTexturePool {
    device: Arc<Device>,
    /// Free textures, oldest-first within each key bucket.
    free: Vec<ScratchTexture>,
    /// Soft byte budget; when exceeded, releases drop the oldest free
    /// entries until back under budget.
    budget_bytes: u64,
    /// See [`Self::max_dimension`].
    max_dimension: u32,
}

impl ScratchTexturePool {
    pub(super) fn new(device: Arc<Device>) -> Self {
        let max_dimension = MAX_DIMENSION.min(device.limits().max_texture_dimension_2d);
        Self {
            device,
            free: Vec::new(),
            budget_bytes: SOFT_BUDGET_MB * 1024 * 1024,
            max_dimension,
        }
    }

    /// The largest side, in pixels, of a texture this pool can hold what
    /// it was asked for in: the cap [`ScratchTextureKey::quantise`] clamps
    /// a request to, or the device's own limit when that is lower. A
    /// consumer that cannot use a texture smaller than its request (a
    /// boundary's raster snapshot) asks here before it acquires one.
    pub(super) fn max_dimension(&self) -> u32 {
        self.max_dimension
    }

    /// Acquire a texture matching `key` from the pool, allocating a new
    /// one if no free entry exists.
    pub(super) fn acquire(&mut self, key: ScratchTextureKey) -> ScratchTexture {
        // Find the most-recently-released entry with a matching key.
        if let Some(idx) = self.free.iter().rposition(|tex| tex.key == key) {
            return self.free.swap_remove(idx);
        }
        ScratchTexture::create(&self.device, key)
    }

    /// Return a texture to the pool. May be evicted under budget pressure.
    pub(super) fn release(&mut self, texture: ScratchTexture) {
        self.free.push(texture);
        self.enforce_budget();
    }

    fn enforce_budget(&mut self) {
        let mut total: u64 = self.free.iter().map(ScratchTexture::byte_size).sum();
        // Drop oldest entries first (front of vec) when over budget.
        while total > self.budget_bytes && !self.free.is_empty() {
            let removed = self.free.remove(0);
            total -= removed.byte_size();
        }
    }

    /// Number of textures currently sitting in the free list. Used by
    /// renderer tests + future debug overlays; not in the hot path.
    #[allow(dead_code)]
    pub(super) fn free_count(&self) -> usize {
        self.free.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Audit E9(b): the blur texture bind group is created once per
    /// texture lifetime and reused — across repeated passes in one
    /// frame AND across pool release/acquire cycles. Pre-E9 every
    /// blur-family pass called `device.create_bind_group` per call
    /// per frame (N blurred panels ⇒ N+ creations each frame).
    #[test]
    fn blur_texture_bind_group_is_memoized_per_texture_lifetime() {
        let Some(fx) = super::super::test_gpu_fixture::TestGpuFixture::try_new() else {
            return;
        };
        let layout = fx
            .device
            .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("kui scratch test blur bgl"),
                entries: &[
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
                ],
            });
        let sampler = fx.device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("kui scratch test blur sampler"),
            ..Default::default()
        });

        let mut pool = ScratchTexturePool::new(Arc::clone(&fx.device));
        let key = ScratchTextureKey::quantise(100, 100, TextureFormat::Rgba8Unorm);

        let tex = pool.acquire(key);
        let first = tex.blur_texture_bind_group(&fx.device, &layout, &sampler);
        let second = tex.blur_texture_bind_group(&fx.device, &layout, &sampler);
        assert!(
            Arc::ptr_eq(&first, &second),
            "repeated calls in one frame must return the same bind group"
        );

        // Round-trip through the pool: the memo travels with the
        // texture, so the next frame's acquire reuses it too.
        pool.release(tex);
        let tex_again = pool.acquire(key);
        let third = tex_again.blur_texture_bind_group(&fx.device, &layout, &sampler);
        assert!(
            Arc::ptr_eq(&first, &third),
            "pool release/acquire must preserve the memoized bind group"
        );
    }

    #[test]
    fn quantise_rounds_up_to_nearest_64() {
        assert_eq!(quantise(1), 64);
        assert_eq!(quantise(63), 64);
        assert_eq!(quantise(64), 64);
        assert_eq!(quantise(65), 128);
        assert_eq!(quantise(127), 128);
        assert_eq!(quantise(128), 128);
    }

    #[test]
    fn quantise_clamps_to_max_dimension() {
        assert_eq!(quantise(99_999), MAX_DIMENSION);
    }

    #[test]
    fn quantise_handles_zero_input() {
        // Zero should never reach the renderer, but we should still
        // return at least one quantum so the buffer descriptor is valid.
        assert_eq!(quantise(0), QUANTISE);
    }

    #[test]
    fn key_quantises_via_constructor() {
        let key = ScratchTextureKey::quantise(100, 200, TextureFormat::Rgba8Unorm);
        assert_eq!(key.width, 128);
        assert_eq!(key.height, 256);
        assert_eq!(key.format, TextureFormat::Rgba8Unorm);
    }
}
