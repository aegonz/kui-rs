//! The composite: a window's retained target put on its drawable by one
//! render pass, with no copy, so the drawable needs no usage but
//! `RENDER_ATTACHMENT` (a `CAMetalLayer` keeps `framebufferOnly` on).
//!
//! - The pass clears the drawable to the window's clear colour. One
//!   triangle over the drawable, scissored to the part the target covers
//!   (the smaller of the two on each axis, from the top left), gives each
//!   pixel its texel by `textureLoad` at the pixel's own integer
//!   coordinates: no sampler, no filtering, no blend. A drawable larger
//!   than the target shows the clear colour past it, a smaller one crops
//!   it, and no texel outside the target is read. The tiling of ring
//!   containers (each with its own whole-pixel texel offset) adds draws
//!   to this pass when they land; until then it has one tile.
//! - The clear, not a don't-care load: on a tile GPU neither reads the
//!   drawable's memory, and the clear writes the colour where the
//!   triangle does not reach, with no fill pipeline and no `unsafe`.
//! - The pass takes an ordered list of layers, bottom first, each drawn
//!   by one triangle under its own scissor: today one, the window's
//!   retained target. A later layer (a second retained "float" layer for
//!   frosted surfaces, whose blur an effect pass writes from a layer's
//!   texture before this pass) draws over the ones before it, blended,
//!   in the same pass.
//! - Nothing else: the frame's GPU end comes from its own command buffers
//!   (ADR-051), so the pass writes no sync word.

use kui_records::bindings::composite;
use kui_records::wgsl::COMPOSITE_WGSL;

use crate::encode::Item;
use crate::gpu::{self, Pass};
use crate::kinds::{Groups, Kinds, TARGET_FORMAT};
use crate::regions::AllocRegion;

/// The composite's shader.
const SHADER: &str = include_str!("shaders/composite.wgsl");

/// The composite's pipelines, built once per device.
pub(crate) struct Pipelines {
    /// The one bind group layout: a layer's texture.
    pub(crate) layout: wgpu::BindGroupLayout,
    /// Each pixel its texel, no blend: the bottom layer.
    composite: wgpu::RenderPipeline,
}

impl Pipelines {
    pub(crate) fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("kui composite"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: composite::SOURCE,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let mut source = String::with_capacity(COMPOSITE_WGSL.len() + SHADER.len());
        source.push_str(COMPOSITE_WGSL);
        source.push_str(SHADER);
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("kui composite"),
            source: wgpu::ShaderSource::Wgsl(source.into()),
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("kui composite"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let composite = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("kui composite"),
            layout: Some(&pipeline_layout),
            vertex: wgpu::VertexState {
                module: &module,
                entry_point: Some("vs_composite"),
                buffers: &[],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &module,
                entry_point: Some("fs_composite"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: TARGET_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: wgpu::PipelineCompilationOptions::default(),
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });
        Self { layout, composite }
    }
}

/// One layer of a composite: the bind group over its texture, and the
/// texture's size.
#[derive(Clone, Copy)]
pub(crate) struct Layer<'a> {
    pub(crate) group: &'a wgpu::BindGroup,
    pub(crate) size: (u32, u32),
}

/// Overlay-band draws encoded into the composite pass directly after the
/// retained layers, using the window's slabs and `Kinds` pipelines.
pub(crate) struct Band<'a> {
    pub(crate) items: &'a [Item],
    pub(crate) kinds: &'a Kinds,
    pub(crate) groups: &'a Groups,
    /// The `FrameGlobals` viewport extent `(width, height)` the shaders'
    /// `kui_to_clip` projects against, if already uploaded.
    pub(crate) globals_extent: Option<(u32, u32)>,
}

/// The part of the drawable the target covers, from the top left: the
/// smaller of the two on each axis.
pub(crate) const fn covered(target: (u32, u32), drawable: (u32, u32)) -> [u32; 4] {
    let width = if target.0 < drawable.0 {
        target.0
    } else {
        drawable.0
    };
    let height = if target.1 < drawable.1 {
        target.1
    } else {
        drawable.1
    };
    [0, 0, width, height]
}

/// Record the composite of `layers` (bottom first; one today, the
/// retained target) onto `drawable` into `encoder`: the clear, then one
/// triangle a layer, scissored to the part of the drawable it covers,
/// followed by any active overlay-band draws in the same render pass.
///
/// Only the bottom layer's pipeline is built (no blend), so a second
/// layer is refused until the float layer's blended draw lands (one
/// compare a frame).
pub(crate) fn encode(
    encoder: &mut wgpu::CommandEncoder,
    pipelines: &Pipelines,
    layers: &[Layer<'_>],
    drawable: &wgpu::Texture,
    clear: wgpu::Color,
    timestamps: Option<wgpu::RenderPassTimestampWrites<'_>>,
    band: Option<Band<'_>>,
) {
    assert_eq!(layers.len(), 1, "one layer: the retained target");
    assert_eq!(
        drawable.format(),
        TARGET_FORMAT,
        "a drawable in the retained target's format"
    );
    let view = gpu::view(drawable);
    let mut pass = Pass::begin(
        encoder,
        &wgpu::RenderPassDescriptor {
            label: Some("kui composite"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: timestamps,
            occlusion_query_set: None,
            multiview_mask: None,
        },
    );
    let size = (drawable.width(), drawable.height());
    for layer in layers {
        pass.bind_at(&pipelines.composite, composite::GROUP, layer.group);
        pass.scissor(covered(layer.size, size));
        pass.triangle();
    }
    if let Some(band) = band
        && !band.items.is_empty()
    {
        // Reset scissor from the composite layer's covered rect. Whenever
        // `FrameGlobals.viewport` differs from the drawable size (shrinking,
        // growing, or mixed), set the pass viewport to `ext` so band geometry
        // projects at 1:1 device pixels matching the retained target, and clip
        // to `covered(ext, size)` (wgpu only bounds viewport by
        // `max_texture_dimension_2d`, not attachment size).
        let clip = match band.globals_extent {
            Some(ext) if ext != size && ext.0 > 0 && ext.1 > 0 => {
                pass.viewport(ext);
                covered(ext, size)
            }
            _ => [0, 0, size.0, size.1],
        };
        pass.scissor(clip);
        crate::encode::draw_band(&mut pass, band.items, band.kinds, band.groups);
    }
    // The pass, made after the view, ends first; then the view, its free
    // in wgpu's region (`gpu::View`), not in the caller's (F-333). Both drop
    // where they lie: a move of either would copy it (the pass is 1 KB).
}

/// A layer's bind group over its texture's `view`: made with the texture
/// (each layer's own), so no frame makes one.
pub(crate) fn group(
    device: &wgpu::Device,
    pipelines: &Pipelines,
    view: &wgpu::TextureView,
) -> wgpu::BindGroup {
    let _wgpu = AllocRegion::Wgpu.enter();
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("kui composite"),
        layout: &pipelines.layout,
        entries: &[wgpu::BindGroupEntry {
            binding: composite::SOURCE,
            resource: wgpu::BindingResource::TextureView(view),
        }],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_covered_part_is_the_smaller_on_each_axis() {
        assert_eq!(covered((100, 80), (100, 80)), [0, 0, 100, 80]);
        assert_eq!(covered((100, 80), (120, 60)), [0, 0, 100, 60]);
        assert_eq!(covered((100, 80), (90, 200)), [0, 0, 90, 80]);
        assert_eq!(covered((1, 1), (3024, 1964)), [0, 0, 1, 1]);
    }
}
