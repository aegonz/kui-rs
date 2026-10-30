//! The device's shared bind-group and pipeline layouts.
//!
//! [`SharedLayouts::new`] builds every layout the engine pipelines and the
//! renderers' bind groups use, once per device, when the device's
//! `PipelineSet` is created. A layout is not a compile (the counted compile
//! door does not see it), so the set builds them eagerly. The entry
//! constants here are the one place a layout's bindings are stated: a
//! uniform that takes dynamic offsets, or a new atlas binding, changes them
//! and no builder.

use wgpu::{
    BindGroupLayout, BindGroupLayoutDescriptor, BindGroupLayoutEntry, BindingType,
    BufferBindingType, Device, PipelineLayout, PipelineLayoutDescriptor, SamplerBindingType,
    ShaderStages, TextureSampleType, TextureViewDimension,
};

use crate::render::gpu::unified_atlas::UnifiedAtlas;

/// One uniform buffer at binding 0, read by the vertex and fragment stages.
const fn uniform_entries() -> [BindGroupLayoutEntry; 1] {
    [BindGroupLayoutEntry {
        binding: 0,
        visibility: ShaderStages::VERTEX_FRAGMENT,
        ty: BindingType::Buffer {
            ty: BufferBindingType::Uniform,
            has_dynamic_offset: false,
            min_binding_size: None,
        },
        count: None,
    }]
}

/// A filterable float texture at binding 0 and a filtering sampler at
/// binding 1, read by the fragment stage.
const fn texture_sampler_entries(
    view_dimension: TextureViewDimension,
) -> [BindGroupLayoutEntry; 2] {
    [
        BindGroupLayoutEntry {
            binding: 0,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Texture {
                sample_type: TextureSampleType::Float { filterable: true },
                view_dimension,
                multisampled: false,
            },
            count: None,
        },
        BindGroupLayoutEntry {
            binding: 1,
            visibility: ShaderStages::FRAGMENT,
            ty: BindingType::Sampler(SamplerBindingType::Filtering),
            count: None,
        },
    ]
}

/// `Uniforms`, group 0 of the unified, rounded-rect and path-AA pipelines.
pub(crate) const UNIFIED_UNIFORM_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// `LineAAUniforms`, group 0 of the line-AA pipeline.
pub(crate) const LINE_AA_UNIFORM_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// `BlurUniforms`, group 0 of the blur pass and the blur composite.
pub(crate) const BLUR_UNIFORM_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// `StaticGraphicUniforms`, group 0 of the static-graphic pipeline.
pub(crate) const STATIC_GRAPHIC_UNIFORM_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// `ShaderEngineUniforms`, group 0 of every user shader.
pub(crate) const SHADER_ENGINE_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// A user shader's own uniforms, group 1; their size varies per shader.
pub(crate) const SHADER_USER_ENTRIES: [BindGroupLayoutEntry; 1] = uniform_entries();
/// A 2D texture and its sampler: the blur and static-graphic sources
/// (group 1) and an effect shader's subtree (group 2).
pub(crate) const TEXTURE_SAMPLER_ENTRIES: [BindGroupLayoutEntry; 2] =
    texture_sampler_entries(TextureViewDimension::D2);
/// The line-AA 1-D coverage LUT and its sampler, group 1.
pub(crate) const LINE_AA_LUT_ENTRIES: [BindGroupLayoutEntry; 2] =
    texture_sampler_entries(TextureViewDimension::D1);

/// Every bind-group layout and pipeline layout on one device.
pub(crate) struct SharedLayouts {
    pub(crate) unified_uniform: BindGroupLayout,
    pub(crate) atlas: BindGroupLayout,
    pub(crate) line_aa_uniform: BindGroupLayout,
    pub(crate) line_aa_lut: BindGroupLayout,
    pub(crate) blur_uniform: BindGroupLayout,
    pub(crate) blur_texture: BindGroupLayout,
    pub(crate) static_graphic_uniform: BindGroupLayout,
    pub(crate) static_graphic_texture: BindGroupLayout,
    pub(crate) shader_engine: BindGroupLayout,
    pub(crate) shader_user: BindGroupLayout,
    /// Uniforms (group 0) and the atlas (group 1).
    pub(crate) unified: PipelineLayout,
    pub(crate) rounded_rect: PipelineLayout,
    pub(crate) path_aa: PipelineLayout,
    pub(crate) line_aa: PipelineLayout,
    /// The blur pass and the blur composite.
    pub(crate) blur: PipelineLayout,
    pub(crate) static_graphic: PipelineLayout,
    pub(crate) shader_paint: PipelineLayout,
    pub(crate) shader_effect: PipelineLayout,
}

impl SharedLayouts {
    /// The six uniform layouts as (label, entries), in a fixed order.
    /// [`Self::new`] builds the six from this table, so what it says is what
    /// the device binds.
    pub(crate) const UNIFORM_LAYOUTS: [(&'static str, &'static [BindGroupLayoutEntry]); 6] = [
        ("kui_unified_uniform_layout", &UNIFIED_UNIFORM_ENTRIES),
        ("kui_line_aa_uniform_layout", &LINE_AA_UNIFORM_ENTRIES),
        ("kui_blur_uniform_layout", &BLUR_UNIFORM_ENTRIES),
        (
            "kui_static_graphic_uniform_layout",
            &STATIC_GRAPHIC_UNIFORM_ENTRIES,
        ),
        ("kui_shader_engine_uniform_layout", &SHADER_ENGINE_ENTRIES),
        ("kui_shader_user_uniform_layout", &SHADER_USER_ENTRIES),
    ];

    /// Build every layout on `device`. Compiles nothing.
    pub(crate) fn new(device: &Device) -> Self {
        let group = |label: &str, entries: &[BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&BindGroupLayoutDescriptor {
                label: Some(label),
                entries,
            })
        };
        let [
            unified_uniform,
            line_aa_uniform,
            blur_uniform,
            static_graphic_uniform,
            shader_engine,
            shader_user,
        ] = Self::UNIFORM_LAYOUTS.map(|(label, entries)| group(label, entries));
        let atlas = group(
            "kui_unified_bind_group_layout",
            &UnifiedAtlas::LAYOUT_ENTRIES,
        );
        let line_aa_lut = group("kui_line_aa_lut_layout", &LINE_AA_LUT_ENTRIES);
        let blur_texture = group("kui_blur_texture_layout", &TEXTURE_SAMPLER_ENTRIES);
        let static_graphic_texture = group(
            "kui_static_graphic_texture_layout",
            &TEXTURE_SAMPLER_ENTRIES,
        );

        let pipeline = |label: &str, bind_group_layouts: &[Option<&BindGroupLayout>]| {
            device.create_pipeline_layout(&PipelineLayoutDescriptor {
                label: Some(label),
                bind_group_layouts,
                immediate_size: 0,
            })
        };
        let unified = pipeline(
            "kui_unified_pipeline_layout",
            &[Some(&unified_uniform), Some(&atlas)],
        );
        let rounded_rect = pipeline(
            "kui_rounded_rect_pipeline_layout",
            &[Some(&unified_uniform)],
        );
        let path_aa = pipeline("kui_path_aa_pipeline_layout", &[Some(&unified_uniform)]);
        let line_aa = pipeline(
            "kui_line_aa_pipeline_layout",
            &[Some(&line_aa_uniform), Some(&line_aa_lut)],
        );
        let blur = pipeline(
            "kui_blur_pipeline_layout",
            &[Some(&blur_uniform), Some(&blur_texture)],
        );
        let static_graphic = pipeline(
            "kui_static_graphic_pipeline_layout",
            &[Some(&static_graphic_uniform), Some(&static_graphic_texture)],
        );
        let shader_paint = pipeline(
            "kui_shader_paint_pipeline_layout",
            &[Some(&shader_engine), Some(&shader_user)],
        );
        // An effect shader's subtree texture has the blur source's shape.
        let shader_effect = pipeline(
            "kui_shader_effect_pipeline_layout",
            &[
                Some(&shader_engine),
                Some(&shader_user),
                Some(&blur_texture),
            ],
        );

        Self {
            unified_uniform,
            atlas,
            line_aa_uniform,
            line_aa_lut,
            blur_uniform,
            blur_texture,
            static_graphic_uniform,
            static_graphic_texture,
            shader_engine,
            shader_user,
            unified,
            rounded_rect,
            path_aa,
            line_aa,
            blur,
            static_graphic,
            shader_paint,
            shader_effect,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The table names the six uniform layouts the device builds. Each is
    /// one uniform buffer at binding 0, read by both stages.
    #[test]
    fn the_uniform_layout_table_names_six_uniform_buffers() {
        let labels: Vec<&str> = SharedLayouts::UNIFORM_LAYOUTS
            .iter()
            .map(|(label, _)| *label)
            .collect();
        assert_eq!(
            labels,
            [
                "kui_unified_uniform_layout",
                "kui_line_aa_uniform_layout",
                "kui_blur_uniform_layout",
                "kui_static_graphic_uniform_layout",
                "kui_shader_engine_uniform_layout",
                "kui_shader_user_uniform_layout",
            ]
        );
        for (label, entries) in SharedLayouts::UNIFORM_LAYOUTS {
            assert_eq!(entries.len(), 1, "{label}");
            assert_eq!(entries[0].binding, 0, "{label}");
            assert_eq!(
                entries[0].visibility,
                ShaderStages::VERTEX_FRAGMENT,
                "{label}"
            );
            assert!(
                matches!(
                    entries[0].ty,
                    BindingType::Buffer {
                        ty: BufferBindingType::Uniform,
                        ..
                    }
                ),
                "{label}"
            );
        }
    }

    #[test]
    fn texture_layouts_sample_a_filterable_texture_with_a_filtering_sampler() {
        for (name, entries, dimension) in [
            ("texture", TEXTURE_SAMPLER_ENTRIES, TextureViewDimension::D2),
            ("line_aa_lut", LINE_AA_LUT_ENTRIES, TextureViewDimension::D1),
            (
                "atlas",
                UnifiedAtlas::LAYOUT_ENTRIES,
                TextureViewDimension::D2,
            ),
        ] {
            assert!(
                matches!(
                    entries[0].ty,
                    BindingType::Texture {
                        sample_type: TextureSampleType::Float { filterable: true },
                        view_dimension,
                        multisampled: false,
                    } if view_dimension == dimension
                ),
                "{name}"
            );
            assert_eq!(
                entries[1].ty,
                BindingType::Sampler(SamplerBindingType::Filtering),
                "{name}"
            );
        }
    }

    /// A layout is not a compile, so the set builds every layout eagerly.
    #[test]
    fn building_the_layouts_compiles_nothing() {
        let Some(fixture) =
            crate::render::gpu::unified::test_gpu_fixture::TestGpuFixture::try_new()
        else {
            eprintln!("skipping: no wgpu adapter (fallback or otherwise) available");
            return;
        };
        let before = crate::metrics::counters::PipelineCompiles::this_thread();
        let layouts = SharedLayouts::new(&fixture.device);
        let compiled = crate::metrics::counters::PipelineCompiles::this_thread().since(before);
        drop(layouts);
        assert_eq!(compiled.total(), 0);
    }
}
